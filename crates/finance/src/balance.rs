//! Zostatky: čítací pohľad na transakcie a ich projekcia (MYHSN-78 / F18c).
//!
//! # Dôležité: hranica voči F18d
//! [`Posting`] je **čítací pohľad pre projekciu zostatkov, nie F18d
//! operácia.** Write-path transakcií (zakladanie, zmena, zmazanie,
//! recurring, split) je až MYHSN-79 / F18d. F18c potrebuje vedieť spočítať
//! zostatky a brániť zmazanie účtu s transakciami — preto definuje
//! *minimálny vstupný typ*, ktorý F18d (a F18a pri obnove z DB) dodá.
//! Doména F18c s ním **nikdy nezapisuje**.
//!
//! # Kto počíta zostatok
//! Zostatok počíta **projekcia, nikdy klient**. Klient dostane číslo,
//! nie predpis, ako ho spočítať.
//!
//! # Rozdiel medzi void, košom a budúcou transakciou
//! - [`PostingState::Void`] — transakcia bola zrušená. **Nikdy** nevstúpi
//!   do žiadneho zostatku, ale stále je to transakcia (bráni zmazaniu účtu).
//! - [`PostingState::Trashed`] — transakcia je v koši, teda **zrušiteľne
//!   odstránená od dátumu `trashed_on`**. Do aktuálneho zostatku nevstúpi,
//!   ale historický zostok k dátumu *pred* `trashed_on` ju stále obsahuje.
//!   Presne tým sa koš líši od void — a test to tvrdí otvorene.
//! - `future` — plánovaná/budúca transakcia. Zahŕňa sa len vtedy, ak sa
//!   projekcia pýta „s budúcimi“. Budúca je aj tá, ktorej dátum je za
//!   hranicou `as_of`.

use core::fmt;

use crate::account::Account;
use crate::error::AccountError;
use crate::ids::TxId;
use crate::money::Money;
use crate::rate::Date;

/// Stav transakcie v čítacom pohľade.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostingState {
    /// Bežná, platná transakcia.
    Active,
    /// Zrušená (void) — nevstúpi do žiadneho zostatku, ale existuje.
    Void,
    /// Odložená do koša od dátumu `trashed_on` — do zostatku k dátumu
    /// `as_of` vstúpi práve vtedy, keď `as_of < trashed_on`.
    Trashed { trashed_on: Date },
}

/// **Čítací pohľad** na jednu transakciu (pozri hlavičku modulu).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Posting {
    pub tx: TxId,
    pub date: Date,
    /// Kladná = príspevok, záporná = odber. V mene účtu — iná mena je chyba.
    pub amount: Money,
    pub state: PostingState,
    /// Explicitný príznak „budúca“ zo zdroja (plánovaná / recurring ešte
    /// nezaúčtovaná). Okrem neho sa za budúcu považuje aj položka s dátumom
    /// za hranicou `as_of`.
    pub future: bool,
    /// Odsúhlasená (reconciled / cleared) bankovým výpisom.
    pub reconciled: bool,
}

impl Posting {
    /// Pohľad na aktívnu transakciu — najčastejší tvar v testoch.
    pub fn active(tx: TxId, date: Date, amount: Money) -> Self {
        Posting {
            tx,
            date,
            amount,
            state: PostingState::Active,
            future: false,
            reconciled: false,
        }
    }
}

/// Základ projekcie: všetky ne-zrušené položky, alebo len odsúhlasené.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BalanceBasis {
    All,
    ReconciledOnly,
}

/// Dotaz na zostatok. Všetky tri rozmery nesie **volajúci** — doména sa
/// nikde nepýta na čas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BalanceQuery {
    /// Kalendárna hranica. `None` = „aktuálny" pohľad bez orezania dátumom
    /// (potom sú odložené do koša vždy mimo).
    pub as_of: Option<Date>,
    /// Zahrať aj budúce transakcie.
    pub include_future: bool,
    pub basis: BalanceBasis,
}

impl BalanceQuery {
    /// Aktuálny zostatok: bez orezania, bez budúcich, všetky ne-zrušené.
    pub fn current() -> Self {
        BalanceQuery {
            as_of: None,
            include_future: false,
            basis: BalanceBasis::All,
        }
    }

    /// Odsúhlasený zostatok.
    pub fn reconciled() -> Self {
        BalanceQuery {
            as_of: None,
            include_future: false,
            basis: BalanceBasis::ReconciledOnly,
        }
    }

    /// Aktuálny zostatok vrátane budúcich transakcií.
    pub fn with_future() -> Self {
        BalanceQuery {
            as_of: None,
            include_future: true,
            basis: BalanceBasis::All,
        }
    }

    /// Zostatok k dátumu (bez budúcich).
    pub fn as_of(date: Date) -> Self {
        BalanceQuery {
            as_of: Some(date),
            include_future: false,
            basis: BalanceBasis::All,
        }
    }
}

/// Počty položiek v pohľade — aby UI vedelo rozlíšiť „prázdny účet“ od
/// „účtu, kde sú len zrušené transakcie“.
///
/// Pozor na sémantiku: počty sú **sčítaním celého pohľadu**, nezávisia od
/// `as_of` ani `include_future` a `reconciled` počíta surový príznak —
/// teda aj zrušenú (void) položku, ktorá do zostatku nevstúpila. Počty
/// teda nie sú „počet položiek, ktoré tvorili zobrazený zostatok“.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PostingCounts {
    /// Všetky položky pohľadu vrátane void a koša.
    pub total: usize,
    pub active: usize,
    pub void: usize,
    pub trashed: usize,
    /// Počet položiek s explicitným príznakom „budúca“.
    pub future: usize,
    pub reconciled: usize,
}

/// Vyrovnaný zostatok naraz vo všetkých variantoch, ktoré F18c potrebuje.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Balances {
    /// Aktuálny (bez budúcich, bez orezania dátumom).
    pub current: Money,
    /// Odsúhlasený.
    pub reconciled: Money,
    /// Rozdiel `current − reconciled` (presné i64, D-35).
    pub unreconciled: Money,
    /// Aktuálny vrátane budúcich transakcií.
    pub with_future: Money,
    /// Aktuálny bez budúcich transakcií (= `current`).
    pub without_future: Money,
    /// Zostatok k dátumu z dotazu; `None` ak dotaz dátum nemal.
    pub as_of: Option<Money>,
    pub counts: PostingCounts,
}

/// Spočítaj jednu projekciu.
pub fn project(
    account: &Account,
    postings: &[Posting],
    query: BalanceQuery,
) -> Result<Money, AccountError> {
    sum_for(account, postings, query)
}

/// Všetky varianty naraz. Volajúci (F18a) dostane hotové čísla — klient
/// nič nepočíta.
pub fn balances(
    account: &Account,
    postings: &[Posting],
    as_of: Option<Date>,
) -> Result<Balances, AccountError> {
    let counts = count_postings(account, postings)?;
    let current = sum_for(
        account,
        postings,
        BalanceQuery {
            as_of: None,
            include_future: false,
            basis: BalanceBasis::All,
        },
    )?;
    let reconciled = sum_for(
        account,
        postings,
        BalanceQuery {
            as_of: None,
            include_future: false,
            basis: BalanceBasis::ReconciledOnly,
        },
    )?;
    let with_future = sum_for(
        account,
        postings,
        BalanceQuery {
            as_of: None,
            include_future: true,
            basis: BalanceBasis::All,
        },
    )?;
    let unreconciled = current
        .checked_sub(&reconciled)
        .map_err(|_| AccountError::Overflow)?;
    let as_of_balance = match as_of {
        Some(date) => Some(sum_for(
            account,
            postings,
            BalanceQuery {
                as_of: Some(date),
                include_future: false,
                basis: BalanceBasis::All,
            },
        )?),
        None => None,
    };
    Ok(Balances {
        current: current.clone(),
        reconciled,
        unreconciled,
        with_future,
        without_future: current,
        as_of: as_of_balance,
        counts,
    })
}

/// Zostatok k dátumu — samostatná funkcia, lebo F18a ho potrebuje často
/// bez toho, aby počítal zvyšok.
pub fn balance_as_of(
    account: &Account,
    postings: &[Posting],
    date: Date,
) -> Result<Money, AccountError> {
    sum_for(account, postings, BalanceQuery::as_of(date))
}

/// Vstúpi položka do zostatku? Pravidlá sú v hlavičke modulu.
fn counts_in(posting: &Posting, as_of: Option<Date>, include_future: bool) -> bool {
    match posting.state {
        // void nikdy
        PostingState::Void => false,
        // kôš: historicky áno pred dátumom odloženia, aktuálne nie
        PostingState::Trashed { trashed_on } => match as_of {
            Some(date) => date < trashed_on,
            None => false,
        },
        PostingState::Active => {
            let future = posting.future || as_of.is_some_and(|date| posting.date > date);
            !future || include_future
        }
    }
}

fn sum_for(
    account: &Account,
    postings: &[Posting],
    query: BalanceQuery,
) -> Result<Money, AccountError> {
    // Mena sa kontroluje pre každú položku, aj tú, ktorá do súčtu nevstúpi —
    // inak by zlá dáta zostala skrytá, kým sa nezmění dotaz.
    let mut acc = if query
        .as_of
        .is_none_or(|date| account.initial_balance_date <= date)
    {
        account.initial_balance.clone()
    } else {
        Money::zero(account.currency.clone())
    };
    for posting in postings {
        if !posting.amount.currency.is_same(&account.currency) {
            return Err(AccountError::FieldCurrencyMismatch {
                account: account.id,
                field: "posting_amount",
                expected: account.currency.code.clone(),
                got: posting.amount.currency.code.clone(),
            });
        }
        if !counts_in(posting, query.as_of, query.include_future) {
            continue;
        }
        if query.basis == BalanceBasis::ReconciledOnly && !posting.reconciled {
            continue;
        }
        // Mena tejto položky už bola overená vyššie, preto z aritmetiky
        // `Money` môže prísť jedine `Overflow`.
        acc = acc.checked_add(&posting.amount).map_err(|_| AccountError::Overflow)?;
    }
    Ok(acc)
}

fn count_postings(account: &Account, postings: &[Posting]) -> Result<PostingCounts, AccountError> {
    let mut counts = PostingCounts::default();
    for posting in postings {
        if !posting.amount.currency.is_same(&account.currency) {
            return Err(AccountError::FieldCurrencyMismatch {
                account: account.id,
                field: "posting_amount",
                expected: account.currency.code.clone(),
                got: posting.amount.currency.code.clone(),
            });
        }
        counts.total += 1;
        match posting.state {
            PostingState::Active => counts.active += 1,
            PostingState::Void => counts.void += 1,
            PostingState::Trashed { .. } => counts.trashed += 1,
        }
        if posting.future {
            counts.future += 1;
        }
        if posting.reconciled {
            counts.reconciled += 1;
        }
    }
    Ok(counts)
}

impl fmt::Display for Posting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {} @ {}", self.tx, self.amount, self.date)
    }
}
