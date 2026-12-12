//! `AccountBook` — stav knihy a operácie nad ňou (MYHSN-78 / F18c).
//!
//! # Deterministická doména: `(stav, operácia) → stav`
//! [`AccountBook::apply`] je čistá funkcia: vezme existujúcu knihu a
//! operáciu a **vráti novú knihu**; žiadna mutácia zdieľaného stavu, žiadny
//! systémový čas, žiadna náhoda, žiadne poradie odvodené z hash-mapy.
//! Dva nezávislé prechody toho istého logu ([`AccountBook::apply_all`])
//! dajú identický výsledok — test `two_passes_over_same_log_are_identical`
//! to meria priamo.
//!
//! **Čas aj ID nesie operácia** ([`OpEnvelope`]): doména nič
//! negeneruje. `op_id` musí byť ostro stúpajúce, aby prehratie logu nemohlo
//! závisieť od toho, v akom poradí ho niekoho napadlo poslať.
//!
//! # Unikátnosť názvu
//! Index názvov je per-kniha (`BTreeMap`, teda deterministicky zoradený).
//! Kľúč je normalizovaný ([`crate::account::name_key`]). Duplicita v tej
//! istej knihe = [`AccountError::DuplicateName`]; rovnaký názov v inej
//! knihe je povolený, lebo index patrí knihe.
//!
//! # Mazanie
//! Účet možno zmazať **len bez transakcií**. Dôkaz o transakciách prináša
//! operácia ako čítací pohľad ([`crate::Posting`]) — F18c nečíta DB.
//! Položky void a odložené do koša počítajú ako transakcie tiež: zrušenie
//! neznamená, že transakcia nikdy nebola.

use core::fmt;

use std::collections::BTreeMap;

use crate::account::{
    name_key, validate_name, Account, AccountDraft, AccountPatch, AccountRole, Credentials,
    CredentialsInput, StatementLock,
};
use crate::account_type::AccountType;
use crate::balance::Posting;
use crate::currency::Currency;
use crate::error::{AccountError, ApplyError};
use crate::ids::{AccountId, BookId};
use crate::navigator::NavigatorSettings;
use crate::rate::Date;

/// Obálka operácie: **čas a ID nesie operácia, nie uzol.**
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpEnvelope {
    pub op_id: u64,
    pub at: Date,
    pub book: BookId,
}

impl OpEnvelope {
    pub fn new(op_id: u64, at: Date, book: BookId) -> Self {
        OpEnvelope { op_id, at, book }
    }
}

/// Čo operácia robí.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountOpKind {
    /// Založenie účtu. ID aj dátum vzniku prináša operácia.
    /// **Historické typy odmieta** ([`AccountError::HistoricalTypeNotAllowed`],
    /// doc 1018 §2.3) — na ne existuje [`AccountOpKind::ImportAccount`].
    CreateAccount {
        account: AccountId,
        draft: AccountDraft,
    },
    /// **Import starých dát** (doc 1018 §2.3: historický typ „Shares“ len
    /// pre import). Jediná cesta, ako do knihy dostať účet s historickým
    /// typom; bežný `CreateAccount` taký typ odmietne. Iné validácie
    /// (názov, mena, limity, …) sú identické — import mení pôvod dát,
    /// nie ich kvalitu. Operácia zostáva v logu, takže determinizmus
    /// prehratia platí aj pre importované účty.
    ImportAccount {
        account: AccountId,
        draft: AccountDraft,
    },
    /// Zmena poľami. `AccountPatch::account_type` nemôže typ zmeniť —
    /// vráti [`AccountError::TypeImmutable`].
    UpdateAccount {
        account: AccountId,
        patch: AccountPatch,
    },
    /// Operácia existuje preto, aby zmena typu dostala **chybu**, nie tiché
    /// zahodenie. Rovnaký typ je no-op, iný typ = `TypeImmutable`.
    ChangeAccountType {
        account: AccountId,
        to: AccountType,
    },
    CloseAccount {
        account: AccountId,
    },
    ReopenAccount {
        account: AccountId,
    },
    /// Mazanie. `postings` je čítací pohľad (F18d ho dodá); akýkoľvek
    /// neprázdny pohľad mazanie zamietne.
    DeleteAccount {
        account: AccountId,
        postings: Vec<Posting>,
    },
    /// Prístupové údaje: nastaviť len šifrový text, čítať len Owner/Admin.
    SetCredentials {
        account: AccountId,
        input: CredentialsInput,
        actor: AccountRole,
    },
    ClearCredentials {
        account: AccountId,
        actor: AccountRole,
    },
    SetStatementLock {
        account: AccountId,
        lock: StatementLock,
    },
    ClearStatementLock {
        account: AccountId,
    },
    /// Nastavenie navigátora (filter, zbalenie, vlastné poradie).
    SetNavigator {
        settings: NavigatorSettings,
    },
}

/// Operácia = obálka + zámer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountOp {
    pub envelope: OpEnvelope,
    pub kind: AccountOpKind,
}

impl AccountOp {
    pub fn new(envelope: OpEnvelope, kind: AccountOpKind) -> Self {
        AccountOp { envelope, kind }
    }
}

/// Kniha účtov.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountBook {
    pub id: BookId,
    /// Základná mena knihy — v nej sa počítajú skupinové súčty navigátora.
    pub base_currency: Currency,
    /// Poradie vkladania je deterministické (Vec); vyhľadávanie ide cez
    /// index, nie cez prehľadávanie.
    accounts: Vec<Account>,
    /// Normalizovaný názov → id. Per-kniha, `BTreeMap` (žiadna hash-mapa).
    names: BTreeMap<String, AccountId>,
    pub navigator: NavigatorSettings,
    last_op_id: Option<u64>,
}

impl AccountBook {
    pub fn new(id: BookId, base_currency: Currency) -> Self {
        AccountBook {
            id,
            base_currency,
            accounts: Vec::new(),
            names: BTreeMap::new(),
            navigator: NavigatorSettings::default(),
            last_op_id: None,
        }
    }

    pub fn accounts(&self) -> &[Account] {
        &self.accounts
    }

    pub fn account(&self, account: AccountId) -> Option<&Account> {
        self.accounts.iter().find(|a| a.id == account)
    }

    /// Nájdi účet podľa názvu (normalizovane).
    pub fn find_by_name(&self, name: &str) -> Option<&Account> {
        self.names
            .get(&name_key(name))
            .and_then(|id| self.account(*id))
    }

    pub fn account_count(&self) -> usize {
        self.accounts.len()
    }

    pub fn last_op_id(&self) -> Option<u64> {
        self.last_op_id
    }

    /// **Čistá funkcia:** `(kniha, operácia) → nová kniha`.
    pub fn apply(&self, op: &AccountOp) -> Result<AccountBook, AccountError> {
        let mut next = self.clone();
        next.apply_mut(op)?;
        Ok(next)
    }

    /// Prehrať log. Zlyhanie hlási index a `op_id` ([`ApplyError`]).
    pub fn apply_all(&self, ops: &[AccountOp]) -> Result<AccountBook, ApplyError> {
        let mut next = self.clone();
        for (index, op) in ops.iter().enumerate() {
            next.apply_mut(op).map_err(|error| ApplyError {
                index,
                op_id: op.envelope.op_id,
                error,
            })?;
        }
        Ok(next)
    }

    /// F18d (write-path transakcií) **musí** volať pred akoukoľvek zmenou
    /// transakcie k dátumu `on`. Doména F18c tu len drží invariant —
    /// transakcie sama nepíše. Smer (D-43): zamknuté sú dátumy `<= from`,
    /// teda minulosť vrátane dňa zámku.
    pub fn ensure_postings_writable(
        &self,
        account: AccountId,
        on: Date,
    ) -> Result<(), AccountError> {
        let acc = self.account(account).ok_or(AccountError::UnknownAccount {
            book: self.id,
            account,
        })?;
        if let Some(lock) = acc.statement_lock {
            if on <= lock.from {
                return Err(AccountError::StatementLocked {
                    account,
                    on,
                    lock_date: lock.from,
                });
            }
        }
        Ok(())
    }

    // --- implementácia -------------------------------------------------------

    fn apply_mut(&mut self, op: &AccountOp) -> Result<(), AccountError> {
        if op.envelope.book != self.id {
            return Err(AccountError::BookMismatch {
                expected: self.id,
                got: op.envelope.book,
            });
        }
        // Log musí mať ostro stúpajúce id — inak by výsledok závisel od
        // poradie, v akom operácie prišli.
        if let Some(previous) = self.last_op_id {
            if op.envelope.op_id <= previous {
                return Err(AccountError::NonMonotonicOp {
                    previous,
                    got: op.envelope.op_id,
                });
            }
        }
        let at = op.envelope.at;

        match &op.kind {
            AccountOpKind::CreateAccount { account, draft } => {
                self.assert_account_id_free(*account)?;
                let built = draft.clone().build(*account, self.id, at)?;
                self.insert_account(built)?;
            }
            AccountOpKind::ImportAccount { account, draft } => {
                // Rovnaký write-path ako CreateAccount — líši sa len tým,
                // že prijal draft s historickým typom (build_for_import).
                self.assert_account_id_free(*account)?;
                let built = draft.clone().build_for_import(*account, self.id, at)?;
                self.insert_account(built)?;
            }
            AccountOpKind::UpdateAccount { account, patch } => {
                let index = self.index_of(*account)?;
                // Pre meno platí unikátnosť — kontrolujeme pred mutáciou,
                // aby čiastočná zmena nemohla prežiť chybu.
                if let Some(candidate) = patch_name(patch) {
                    self.assert_name_free(candidate, *account)?;
                }
                self.accounts[index].apply_patch(patch, at)?;
            }
            AccountOpKind::ChangeAccountType { account, to } => {
                let index = self.index_of(*account)?;
                let current = self.accounts[index].account_type().clone();
                if &current != to {
                    return Err(AccountError::TypeImmutable {
                        account: *account,
                        current: current.key(),
                        requested: to.key(),
                    });
                }
                // Rovnaký typ: no-op, ale dátum zmeny sa aktualizuje.
                self.accounts[index].updated_at = at;
            }
            AccountOpKind::CloseAccount { account } => {
                let index = self.index_of(*account)?;
                self.accounts[index].status = crate::account::AccountStatus::Closed;
                self.accounts[index].updated_at = at;
            }
            AccountOpKind::ReopenAccount { account } => {
                let index = self.index_of(*account)?;
                self.accounts[index].status = crate::account::AccountStatus::Open;
                self.accounts[index].updated_at = at;
            }
            AccountOpKind::DeleteAccount {
                account,
                postings,
            } => {
                let index = self.index_of(*account)?;
                if !postings.is_empty() {
                    return Err(AccountError::NotEmpty {
                        account: *account,
                        postings: postings.len(),
                    });
                }
                let removed = self.accounts.remove(index);
                self.names.remove(&name_key(&removed.name));
            }
            AccountOpKind::SetCredentials {
                account,
                input,
                actor,
            } => {
                let index = self.index_of(*account)?;
                // Prístupové údaje mení len rola s právom ich vidieť.
                if !Account::credentials_visible_to(*actor) {
                    return Err(AccountError::CredentialsForbidden {
                        account: *account,
                        role: *actor,
                    });
                }
                let credentials = Credentials::from_input(input.clone(), at)?;
                self.accounts[index].set_credentials(credentials, at);
            }
            AccountOpKind::ClearCredentials { account, actor } => {
                let index = self.index_of(*account)?;
                if !Account::credentials_visible_to(*actor) {
                    return Err(AccountError::CredentialsForbidden {
                        account: *account,
                        role: *actor,
                    });
                }
                self.accounts[index].clear_credentials(at);
            }
            AccountOpKind::SetStatementLock { account, lock } => {
                let index = self.index_of(*account)?;
                self.accounts[index].statement_lock = Some(*lock);
                self.accounts[index].updated_at = at;
            }
            AccountOpKind::ClearStatementLock { account } => {
                let index = self.index_of(*account)?;
                self.accounts[index].statement_lock = None;
                self.accounts[index].updated_at = at;
            }
            AccountOpKind::SetNavigator { settings } => {
                // Validácia na write-path: nastavenie s chybným vlastným
                // názvom sekcie sa nesmie dostať do knihy ani do logu.
                // Labely sa ukladajú orezané (trim), aby read-back aj
                // zobrazenie boli deterministické.
                self.navigator = settings.normalized()?;
            }
        }
        self.last_op_id = Some(op.envelope.op_id);
        Ok(())
    }

    fn index_of(&self, account: AccountId) -> Result<usize, AccountError> {
        self.accounts
            .iter()
            .position(|a| a.id == account)
            .ok_or(AccountError::UnknownAccount {
                book: self.id,
                account,
            })
    }

    /// `AccountId` je v knihe unikátny a **nesie ho operácia** — doména ho
    /// nenahradzuje. Spoločná brána pre `CreateAccount` aj `ImportAccount`.
    fn assert_account_id_free(&self, account: AccountId) -> Result<(), AccountError> {
        if self.account(account).is_some() {
            return Err(AccountError::AccountIdTaken {
                book: self.id,
                account,
            });
        }
        Ok(())
    }

    fn insert_account(&mut self, account: Account) -> Result<(), AccountError> {
        self.assert_name_free(&account.name, account.id)?;
        self.names.insert(name_key(&account.name), account.id);
        self.accounts.push(account);
        Ok(())
    }

    /// Unikátnosť názvu **v rámci knihy**. `self_id` je účet, ktorý meníme
    /// — ten si sám nesmie prekážať.
    fn assert_name_free(&self, name: &str, self_id: AccountId) -> Result<(), AccountError> {
        let normalized = validate_name(name)?;
        let key = name_key(&normalized);
        if let Some(existing) = self.names.get(&key) {
            if *existing != self_id {
                return Err(AccountError::DuplicateName {
                    book: self.id,
                    name: normalized,
                    existing: *existing,
                });
            }
        }
        Ok(())
    }
}

impl fmt::Display for AccountBook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "kniha {} ({} účtov, základná mena {})",
            self.id,
            self.accounts.len(),
            self.base_currency.code
        )
    }
}

// Pomocníci na čítanie mena z patcha — bez nich by `apply_mut` siahal na
// pole priamo a ľahko by obišiel kontrolu unikátnosti.
fn patch_name(patch: &AccountPatch) -> Option<&String> {
    match &patch.name {
        crate::account::Field::Set(name) => Some(name),
        _ => None,
    }
}
