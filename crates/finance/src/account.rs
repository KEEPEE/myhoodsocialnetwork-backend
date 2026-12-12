//! `Account` — účet, jeho polia a ich platita (MYHSN-78 / F18c).
//!
//! Doména je **čistá a bez I/O**: žiadny `now()`, žiadna náhoda. Dátum
//! vzniku aj poslednej zmeny prichádza **s operáciou**
//! ([`crate::OpEnvelope::at`]), nie zo systémových hodín.
//!
//! # Prístupové údaje
//! Pole `credentials` je **súkromné** a číta sa jedinou branou
//! [`Account::credentials_for`], ktorá vyžaduje rolu Vlastník alebo Správca.
//! `Debug` impl údaj rediguje, takže sa nedostane do logu ani do výpisu
//! chyby. Ukladáme **iba šifrový text** — deklarovaný plaintext doména
//! odmietne ([`AccountError::CredentialsMustBeEncrypted`]).
//!
//! Varovanie: [`CREDENTIALS_WARNING`].

use core::fmt;

use rust_decimal::Decimal;

use crate::account_type::AccountType;
use crate::currency::Currency;
use crate::error::AccountError;
use crate::ids::{AccountId, BookId};
use crate::money::Money;
use crate::rate::Date;

// --- limity polí -------------------------------------------------------------

pub const MAX_NAME_CHARS: usize = 200;
pub const MAX_NUMBER_CHARS: usize = 64;
pub const MAX_NOTES_CHARS: usize = 2000;
pub const MAX_INSTITUTION_CHARS: usize = 200;
pub const MAX_WEBSITE_CHARS: usize = 500;
pub const MAX_CONTACT_CHARS: usize = 200;
pub const MAX_ICON_CHARS: usize = 100;
pub const MAX_CREDENTIAL_CIPHERTEXT_CHARS: usize = 8192;

/// Strop úrokovej sadzby v percentách. Nie je to finančné tvrdenie — je to
/// hranica proti smetiam v dátach (sadzba s 5+ rádmi je prepis chyby, nie
/// produkt). Držíme ju explicitne, aby bola testovateľná.
pub const MAX_INTEREST_RATE_PERCENT: u32 = 1000;

/// Varovanie pri prístupových údajoch. Je to **súčasť chyby**, nie len
/// komentár: doména odmietne plaintext a hlásenie niesie toto znenie.
pub const CREDENTIALS_WARNING: &str = "Varovanie: neukladaj heslá — ukladaný je iba šifrový text, \
                                       šifrovanie a kľúče patria vrstve F18a, nie doméne.";

// --- stav a rola -------------------------------------------------------------

/// Stav účtu. Zatvorený účet zostáva v knihe (história), len sa nepoužíva
/// pri nových transakciách a voliteľne sa skrýva v navigátore.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AccountStatus {
    Open,
    Closed,
}

impl AccountStatus {
    pub fn is_open(self) -> bool {
        self == AccountStatus::Open
    }
}

impl fmt::Display for AccountStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AccountStatus::Open => write!(f, "Otvorený"),
            AccountStatus::Closed => write!(f, "Zatvorený"),
        }
    }
}

/// Rola volajúceho vo vzťahu k účtu. Doména ju nepočítava a nikde
/// nerezoluuje — je to vstup pravidla prístupu, ktorý prichádza s operáciou.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AccountRole {
    /// Vlastník knihy/účtu.
    Owner,
    /// Správca.
    Admin,
    /// Editor — píše bežné polia, nevidí prístupové údaje.
    Editor,
    /// Náhľad — nevidí prístupové údaje.
    Viewer,
}

impl fmt::Display for AccountRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AccountRole::Owner => write!(f, "Owner"),
            AccountRole::Admin => write!(f, "Admin"),
            AccountRole::Editor => write!(f, "Editor"),
            AccountRole::Viewer => write!(f, "Viewer"),
        }
    }
}

// --- prístupové údaje ---------------------------------------------------------

/// Prístupové údaje k účtu (bankové prihlásenie, API kľúč…). V doméne je to
/// **nepriehľadný šifrový blob** — doména ho neparsovala, neshodnotila by
/// ho a neukladá heslá.
///
/// `ciphertext` je súkromné zámerne: jediná cesta k nemu vedie cez
/// [`Account::credentials_for`], ktoré je brané rolou.
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    ciphertext: String,
    /// Dátum nastavenia — opäť ho nesie operácia, nie uzol.
    pub set_at: Date,
}

/// `Debug` zámerne **nereprodukuje šifrový text** — inak by sa citlivý blob
/// objavil v logoch, panic message aj v testovacích výpisoch.
impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("ciphertext", &format_args!("[redacted:{} chars]", self.ciphertext.len()))
            .field("set_at", &self.set_at)
            .finish()
    }
}

/// Vstup pre nastavenie prístupových údajov. Existencia variantu
/// `Plaintext` je past, nie podpora: doména ho odmietne chybou, aby
/// nikto omylom neuložil heslo v jasnom tvare.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialsInput {
    /// Šifrový text vyprodukovaný vrstvou F18a (base64, blob, hociko).
    Ciphertext(String),
    /// **Odmietnuté.** Nechajte tu heslo a doména vám to vráti do tváre.
    Plaintext(String),
}

impl Credentials {
    /// Z vstupu. `Plaintext` → [`AccountError::CredentialsMustBeEncrypted`],
    /// prázdny alebo príliš dlhý šifrový text → [`AccountError::CredentialsEmpty`]
    /// resp. [`AccountError::FieldTooLong`].
    pub fn from_input(input: CredentialsInput, at: Date) -> Result<Self, AccountError> {
        let text = match input {
            CredentialsInput::Plaintext(_) => {
                return Err(AccountError::CredentialsMustBeEncrypted)
            }
            CredentialsInput::Ciphertext(text) => text,
        };
        let text = text.trim();
        if text.is_empty() {
            return Err(AccountError::CredentialsEmpty);
        }
        if text.chars().count() > MAX_CREDENTIAL_CIPHERTEXT_CHARS {
            return Err(AccountError::FieldTooLong {
                field: "credentials",
                got: text.chars().count(),
                max: MAX_CREDENTIAL_CIPHERTEXT_CHARS,
            });
        }
        Ok(Credentials {
            ciphertext: text.to_string(),
            set_at: at,
        })
    }

    /// Prístup k šifrovému textu. K `&Credentials` sa navonok dá dostať
    /// **iba** branou [`Account::credentials_for`], takže toto nie je
    /// zadné vrátenie — je to to, čo F18a potrebuje na uloženie a dešifrovanie.
    pub fn ciphertext(&self) -> &str {
        &self.ciphertext
    }

    /// Skrátený náhled pre UI (posledné 4 znaky šifrového texta). Nikdy
    /// nevracia obsah — len to, že údaje existujú.
    pub fn preview(&self) -> String {
        let chars: Vec<char> = self.ciphertext.chars().collect();
        if chars.len() <= 4 {
            "••••".to_string()
        } else {
            let tail: String = chars[chars.len() - 4..].iter().collect();
            format!("••••{tail}")
        }
    }
}

// --- kreditný rámec a uzamknutie výpisu ---------------------------------------

/// Kreditný limit, minimálny zostatok, úrok, dátum splatnosti a minimálna
/// splátka. Položky sú voliteľné; peniaze musia mať menu účtu.
///
/// `minimum_balance` **môže byť záporný** — na kreditnej karte je
/// minimálny povolený zostatok zvyčajne záporný (strop prečerpania).
/// `limit` a `minimum_payment` záporné byť nesmú.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CreditLine {
    /// Kreditný limit (v mene účtu). `None` = účet nemá limit.
    pub limit: Option<Money>,
    /// Výstraha, klesne-zostatok pod túto hranicu.
    pub minimum_balance: Option<Money>,
    /// Úroková sadzba v percentách, kanonicky `Decimal` (D-35: nikdy f64).
    pub interest_rate: Option<Decimal>,
    /// Dátum splatnosti (výpovede / radu úveru).
    pub due_date: Option<Date>,
    /// Minimálna splátka.
    pub minimum_payment: Option<Money>,
}

impl CreditLine {
    /// Skontroluje menu a znamienka voči mene účtu.
    fn validate(&self, account: AccountId, currency: &Currency) -> Result<(), AccountError> {
        for (field, money) in [
            ("credit_limit", &self.limit),
            ("minimum_balance", &self.minimum_balance),
            ("minimum_payment", &self.minimum_payment),
        ] {
            if let Some(m) = money {
                if !m.currency.is_same(currency) {
                    return Err(AccountError::FieldCurrencyMismatch {
                        account,
                        field,
                        expected: currency.code.clone(),
                        got: m.currency.code.clone(),
                    });
                }
            }
        }
        for (field, money) in [("credit_limit", &self.limit), ("minimum_payment", &self.minimum_payment)] {
            if let Some(m) = money {
                if m.amount_minor < 0 {
                    return Err(AccountError::NegativeField {
                        account,
                        field,
                        amount_minor: m.amount_minor,
                    });
                }
            }
        }
        if let Some(rate) = self.interest_rate {
            if rate.is_sign_negative() || rate > Decimal::from(MAX_INTEREST_RATE_PERCENT) {
                return Err(AccountError::InterestRateOutOfRange { value: rate });
            }
        }
        Ok(())
    }
}

/// Uzamknutie výpisu (rozhodnutie directora **D-43**, doc 1018 §2.4): zámok
/// zamyká **minulosť** — dátumy `<= from` (deň zámku vrátane) sú needitovateľné,
/// dátumy za dňom zámku voľné. Pole `from` **nemením** (je súčasťou dátového
/// modelu operácií `SetStatementLock`); jeho význam je **dátum zámku**, teda
/// posledný zamknutý deň. Write-path transakcií (F18d) musí rešpektovať
/// predikát [`Account::is_statement_locked_on`] / `AccountBook::ensure_postings_writable`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatementLock {
    pub from: Date,
}

// --- trojstavový patch --------------------------------------------------------

/// Rozlíšenie „nemeniť“ / „nastaviť“ / „vymazať“. Bez toho by `None`
/// v patchi znamenal naraz dve veci a doména by sa nedala použiť na korektný
/// update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Field<T> {
    Keep,
    Set(T),
    Clear,
}

/// Ručne, nie derive: derive by vyžadoval `T: Default`, čo `StatementLock`
/// nemá a nepotrebuje — predvolený patch predsa nič nemení.
impl<T> Default for Field<T> {
    fn default() -> Self {
        Field::Keep
    }
}

// --- účet ----------------------------------------------------------------------

/// Účet. Polia, ktoré nemajú bezpečnostný význam, sú verejné pre jednoduché
/// čítanie; **typ a prístupové údaje sú súkromné**, lebo obe majú invariant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub id: AccountId,
    pub book: BookId,
    /// Unikátny v rámci knihy — vynucuje [`crate::AccountBook`]
    /// ([`AccountError::DuplicateName`]).
    pub name: String,
    /// Číslo účtu (IBAN, číslo kartičky…), voliteľné.
    pub number: Option<String>,
    pub status: AccountStatus,
    pub favorite: bool,
    pub currency: Currency,
    /// Počiatočný zostatok + dátum. Zúčastňuje sa projekcie zostatkov.
    pub initial_balance: Money,
    pub initial_balance_date: Date,
    pub notes: Option<String>,
    pub institution: Option<String>,
    pub website: Option<String>,
    pub contact: Option<String>,
    pub icon: Option<String>,
    pub credit: CreditLine,
    pub statement_lock: Option<StatementLock>,
    /// Dátum vzniku — priniesla ho operácia, nikdy `now()`.
    pub created_at: Date,
    /// Dátum poslednej zmeny — opäť z operácie.
    pub updated_at: Date,
    /// **Nemenný po založení.** Žiadny setter; zmena = chyba.
    account_type: AccountType,
    /// **Len Vlastník/Správca.** Súkromné, čítané branou `credentials_for`.
    credentials: Option<Credentials>,
}

impl Account {
    pub fn account_type(&self) -> &AccountType {
        &self.account_type
    }

    pub fn has_credentials(&self) -> bool {
        self.credentials.is_some()
    }

    /// Právo na čítanie prístupových údajov: **len Vlastník a Správca**.
    pub fn credentials_visible_to(role: AccountRole) -> bool {
        matches!(role, AccountRole::Owner | AccountRole::Admin)
    }

    /// Jediná brana k prístupovým údajom. Rola bez práva → chyba, nie
    /// `None` (rozdiel medzi „nemám právo“ a „údaj neexistuje“ musí byť
    /// rozlíšiteľný, inak by únik prebehol ticho).
    pub fn credentials_for(
        &self,
        role: AccountRole,
    ) -> Result<Option<&Credentials>, AccountError> {
        if !Self::credentials_visible_to(role) {
            return Err(AccountError::CredentialsForbidden {
                account: self.id,
                role,
            });
        }
        Ok(self.credentials.as_ref())
    }

    /// Uzamknutie výpisu: platí pre všetky dátumy `<= from` (minulosť vrátane
    /// dňa zámku — D-43). Dátum bezprostredne za dňom zámku je voľný.
    pub fn is_statement_locked_on(&self, date: Date) -> bool {
        self.statement_lock.is_some_and(|lock| date <= lock.from)
    }

    pub fn is_open(&self) -> bool {
        self.status.is_open()
    }

    pub fn is_closed(&self) -> bool {
        self.status == AccountStatus::Closed
    }

    // --- mutácie len zvnútra crate (cez operácie v `book.rs`) ---------------

    pub(crate) fn apply_patch(&mut self, patch: &AccountPatch, at: Date) -> Result<(), AccountError> {
        if let Some(requested) = &patch.account_type {
            // Invariant: typ sa nemení. Rovnaký typ je no-op, iný = chyba.
            if requested != &self.account_type {
                return Err(AccountError::TypeImmutable {
                    account: self.id,
                    current: self.account_type.key(),
                    requested: requested.key(),
                });
            }
        }
        if let Field::Set(name) = &patch.name {
            self.name = validate_name(name)?;
        }
        if let Field::Set(number) = &patch.number {
            self.number = Some(clean_text("number", number, MAX_NUMBER_CHARS)?);
        } else if patch.number == Field::Clear {
            self.number = None;
        }
        if let Some(status) = patch.status {
            self.status = status;
        }
        if let Some(favorite) = patch.favorite {
            self.favorite = favorite;
        }
        if let Some(initial) = &patch.initial_balance {
            if !initial.currency.is_same(&self.currency) {
                return Err(AccountError::FieldCurrencyMismatch {
                    account: self.id,
                    field: "initial_balance",
                    expected: self.currency.code.clone(),
                    got: initial.currency.code.clone(),
                });
            }
            self.initial_balance = initial.clone();
        }
        if let Some(date) = patch.initial_balance_date {
            self.initial_balance_date = date;
        }
        if let Field::Set(notes) = &patch.notes {
            self.notes = Some(clean_text("notes", notes, MAX_NOTES_CHARS)?);
        } else if patch.notes == Field::Clear {
            self.notes = None;
        }
        if let Field::Set(institution) = &patch.institution {
            self.institution = Some(clean_text("institution", institution, MAX_INSTITUTION_CHARS)?);
        } else if patch.institution == Field::Clear {
            self.institution = None;
        }
        if let Field::Set(website) = &patch.website {
            self.website = validate_website(website).map(|v| (!v.is_empty()).then_some(v))?;
        } else if patch.website == Field::Clear {
            self.website = None;
        }
        if let Field::Set(contact) = &patch.contact {
            self.contact = Some(clean_text("contact", contact, MAX_CONTACT_CHARS)?);
        } else if patch.contact == Field::Clear {
            self.contact = None;
        }
        if let Field::Set(icon) = &patch.icon {
            self.icon = Some(clean_text("icon", icon, MAX_ICON_CHARS)?);
        } else if patch.icon == Field::Clear {
            self.icon = None;
        }
        if let Some(credit) = &patch.credit {
            credit.validate(self.id, &self.currency)?;
            self.credit = credit.clone();
        }
        match &patch.statement_lock {
            Field::Set(lock) => self.statement_lock = Some(*lock),
            Field::Clear => self.statement_lock = None,
            Field::Keep => {}
        }
        self.updated_at = at;
        Ok(())
    }

    pub(crate) fn set_credentials(&mut self, credentials: Credentials, at: Date) {
        self.credentials = Some(credentials);
        self.updated_at = at;
    }

    pub(crate) fn clear_credentials(&mut self, at: Date) {
        self.credentials = None;
        self.updated_at = at;
    }
}

// --- konštrukcia a patch -------------------------------------------------------

/// Údaje pre založenie účtu. `account_type` je jediné miesto, kde sa typ
/// nastavuje — po založení už nie. Historické typy (`Shares`) cez bežné
/// [`AccountDraft::build`] neprejdu; import ich posiela cez
/// [`crate::AccountOpKind::ImportAccount`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountDraft {
    pub name: String,
    pub account_type: AccountType,
    pub currency: Currency,
    pub number: Option<String>,
    pub status: AccountStatus,
    pub favorite: bool,
    pub initial_balance: Money,
    pub initial_balance_date: Date,
    pub notes: Option<String>,
    pub institution: Option<String>,
    pub website: Option<String>,
    pub contact: Option<String>,
    pub icon: Option<String>,
    pub credit: CreditLine,
    /// Prístupové údaje — iba šifrový text.
    pub credentials: Option<CredentialsInput>,
    /// Uzamknutie výpisu od dátumu.
    pub statement_lock: Option<StatementLock>,
}

impl AccountDraft {
    /// Minimálny konštrukt: názov, typ, mena, počiatočný zostatok + dátum.
    pub fn new(
        name: &str,
        account_type: AccountType,
        currency: Currency,
        initial_balance: Money,
        initial_balance_date: Date,
    ) -> Self {
        AccountDraft {
            name: name.to_string(),
            account_type,
            currency,
            number: None,
            status: AccountStatus::Open,
            favorite: false,
            initial_balance,
            initial_balance_date,
            notes: None,
            institution: None,
            website: None,
            contact: None,
            icon: None,
            credit: CreditLine::default(),
            credentials: None,
            statement_lock: None,
        }
    }

    /// Postaví `Account` a overí všetky polia. Mena počiatočného zostatku
    /// musí byť mena účtu — inak by projektovaný zostatok mieril inými
    /// jednotkami.
    ///
    /// **Brána historických typov** (doc 1018 §2.3): bežné založenie
    /// nesmie vzniknúť s historickým typom (`Shares`) — vráti
    /// [`AccountError::HistoricalTypeNotAllowed`]. Dátá starších verzií,
    /// ktoré taký typ už majú, vstupujú do knihy výhradne operáciou
    /// [`crate::AccountOpKind::ImportAccount`] →
    /// [`AccountDraft::build_for_import`]. Hranica je zámerne na jedinom
    /// mieste: kto neprešiel bránou, ten historický účet do knihy nedostane
    /// (typ je súkromné pole a `insert_account` je crate-súkromné).
    pub fn build(
        self,
        id: AccountId,
        book: BookId,
        at: Date,
    ) -> Result<Account, AccountError> {
        if self.account_type.is_historical() {
            return Err(AccountError::HistoricalTypeNotAllowed {
                account_type: self.account_type.key(),
            });
        }
        self.build_validated(id, book, at)
    }

    /// Cesta **importu starých dát**: prijíma aj historické typy, inak je
    /// validácia úplne identická s [`AccountDraft::build`] — import nie je
    /// zadné vrátenokvality, len iný pôvod dát. Volá ju len
    /// [`crate::AccountOpKind::ImportAccount`], ktorý zostáva v logu
    /// operácií, takže prehratie logu dáva ten istý výsledok (determinizmus).
    pub(crate) fn build_for_import(
        self,
        id: AccountId,
        book: BookId,
        at: Date,
    ) -> Result<Account, AccountError> {
        self.build_validated(id, book, at)
    }

    /// Spoločné telo oboch ciest — všetky validácie okolo historicity typu.
    fn build_validated(
        self,
        id: AccountId,
        book: BookId,
        at: Date,
    ) -> Result<Account, AccountError> {
        let name = validate_name(&self.name)?;
        if !self.initial_balance.currency.is_same(&self.currency) {
            return Err(AccountError::FieldCurrencyMismatch {
                account: id,
                field: "initial_balance",
                expected: self.currency.code.clone(),
                got: self.initial_balance.currency.code.clone(),
            });
        }
        let number = self
            .number
            .as_deref()
            .map(|v| clean_text("number", v, MAX_NUMBER_CHARS))
            .transpose()?
            .filter(|v| !v.is_empty());
        let notes = self
            .notes
            .as_deref()
            .map(|v| clean_text("notes", v, MAX_NOTES_CHARS))
            .transpose()?
            .filter(|v| !v.is_empty());
        let institution = self
            .institution
            .as_deref()
            .map(|v| clean_text("institution", v, MAX_INSTITUTION_CHARS))
            .transpose()?
            .filter(|v| !v.is_empty());
        let website = self
            .website
            .as_deref()
            .map(validate_website)
            .transpose()?
            .filter(|v| !v.is_empty());
        let contact = self
            .contact
            .as_deref()
            .map(|v| clean_text("contact", v, MAX_CONTACT_CHARS))
            .transpose()?
            .filter(|v| !v.is_empty());
        let icon = self
            .icon
            .as_deref()
            .map(|v| clean_text("icon", v, MAX_ICON_CHARS))
            .transpose()?
            .filter(|v| !v.is_empty());
        self.credit.validate(id, &self.currency)?;
        let credentials = self
            .credentials
            .map(|input| Credentials::from_input(input, at))
            .transpose()?;
        Ok(Account {
            id,
            book,
            name,
            number,
            status: self.status,
            favorite: self.favorite,
            currency: self.currency,
            initial_balance: self.initial_balance,
            initial_balance_date: self.initial_balance_date,
            notes,
            institution,
            website,
            contact,
            icon,
            credit: self.credit,
            statement_lock: self.statement_lock,
            created_at: at,
            updated_at: at,
            account_type: self.account_type,
            credentials,
        })
    }
}

/// Zmena účtu. `account_type` tu síce je, ale **nikdy nie ako zmena**:
/// rovnaká hodnota je no-op, iná vráti [`AccountError::TypeImmutable`].
/// Je to zámerne — M1 pošle celý účet späť a dostane jasnú chybu, nie
/// tiché zahodenie poľa.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AccountPatch {
    pub name: Field<String>,
    pub number: Field<String>,
    pub status: Option<AccountStatus>,
    pub favorite: Option<bool>,
    pub initial_balance: Option<Money>,
    pub initial_balance_date: Option<Date>,
    pub notes: Field<String>,
    pub institution: Field<String>,
    pub website: Field<String>,
    pub contact: Field<String>,
    pub icon: Field<String>,
    pub credit: Option<CreditLine>,
    pub statement_lock: Field<StatementLock>,
    pub account_type: Option<AccountType>,
}

// --- validácia polí -------------------------------------------------------------

/// Názov účtu: povinný, bez riadiacych znakov, do [`MAX_NAME_CHARS`].
/// Biele znaky na okrajoch sa orežú a vnútorné sa združia — názov sa
/// ukladá normalizovaný, aby „Beta “ a „Beta“ neboli dva účty.
pub(crate) fn validate_name(name: &str) -> Result<String, AccountError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(AccountError::EmptyName);
    }
    if trimmed.chars().any(char::is_control) {
        return Err(AccountError::NameControlChars);
    }
    let collapsed = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() > MAX_NAME_CHARS {
        return Err(AccountError::NameTooLong {
            got: collapsed.chars().count(),
            max: MAX_NAME_CHARS,
        });
    }
    Ok(collapsed)
}

/// Normalizovaný kľúč pre index unikátnosti: orezať, združiť biele znaky,
/// lowercase. „Beta“ a „  bEtA “ zdieľajú kľúč.
pub(crate) fn name_key(name: &str) -> String {
    name.split_whitespace()
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn clean_text(field: &'static str, value: &str, max: usize) -> Result<String, AccountError> {
    let trimmed = value.trim();
    if trimmed.chars().any(char::is_control) {
        return Err(AccountError::FieldControlChars { field });
    }
    if trimmed.chars().count() > max {
        return Err(AccountError::FieldTooLong {
            field,
            got: trimmed.chars().count(),
            max,
        });
    }
    Ok(trimmed.to_string())
}

fn validate_website(value: &str) -> Result<String, AccountError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.chars().any(char::is_control) || trimmed.chars().any(char::is_whitespace) {
        return Err(AccountError::InvalidWebsite {
            value: trimmed.to_string(),
        });
    }
    if trimmed.chars().count() > MAX_WEBSITE_CHARS {
        return Err(AccountError::FieldTooLong {
            field: "website",
            got: trimmed.chars().count(),
            max: MAX_WEBSITE_CHARS,
        });
    }
    let lower = trimmed.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err(AccountError::InvalidWebsite {
            value: trimmed.to_string(),
        });
    }
    Ok(trimmed.to_string())
}
