//! Chybové typy doménovej vrstvy účtov (MYHSN-78 / F18c).
//!
//! Každá invarianta domény sa ohlasuje **chybou**, nie panikom a nie
//! komentárom. To je rozdiel oproti „dohode“: napr. nemennosť typu účtu
//! ([`AccountError::TypeImmutable`]) a unikátnosť názvu v knihe
//! ([`AccountError::DuplicateName`]) sú vynútené typom návratovej hodnoty,
//! takže ich volajúci nedá prehliadnuť.
//!
//! Chyby sú `Clone + PartialEq + Eq`, aby sa dali porovnávať v testoch
//! doslova (vrátane presného znenia kľúčov).

use core::fmt;

use rust_decimal::Decimal;

use crate::account::AccountRole;
use crate::asset::LinkKind;
use crate::category::CategoryKind;
use crate::currency::Currency;
use crate::ids::{AccountId, AssetId, BookId, CategoryId, LinkId, LotId, PayeeId, StockId, TradeId};
use crate::money::Money;
use crate::rate::Date;

/// Chyba domény účtov.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountError {
    // --- názov -------------------------------------------------------------
    /// Názov účtu je povinný (po orezaní nesmie byť prázdny).
    EmptyName,
    /// Názov presahuje [`crate::account::MAX_NAME_CHARS`].
    NameTooLong { got: usize, max: usize },
    /// Názov obsahuje riadiace znaky (novel, tab, kontrolné kódy).
    NameControlChars,
    /// **Názov je unikátny v rámci knihy.** Kľúč je normalizovaný
    /// (orezanie, združené biele znaky na jednu medzeru, lowercase), takže
    /// „Beta“ a „  beta “ sú tá istá unikátnosť. V inej knihe je rovnaký
    /// názov povolený — index je per-kniha.
    DuplicateName {
        book: BookId,
        name: String,
        existing: AccountId,
    },
    // --- účet / kniha ------------------------------------------------------
    UnknownAccount { book: BookId, account: AccountId },
    /// `AccountId` už v knihe je — ID nesie operácia, doména ho
    /// negeneruje a nenahradzuje.
    AccountIdTaken { book: BookId, account: AccountId },
    /// Operácia mieri do inej knihy, než je tá, na ktorej volám.
    BookMismatch { expected: BookId, got: BookId },
    // --- invarianty účtu ---------------------------------------------------
    /// **Typ účtu je po založení nemenný.** Chyba, nie komentár.
    /// `current` / `requested` sú kanonické kľúče typu
    /// ([`crate::AccountType::key`]), aby boli porovnateľné doslova.
    TypeImmutable {
        account: AccountId,
        current: String,
        requested: String,
    },
    /// **Historický typ účtu nemožno použiť pri bežnom založení**
    /// (doc 1018 §2.3: historický typ „Shares“ je len pre import starých
    /// dát). `account_type` je kanonický kľúč typu
    /// ([`crate::AccountType::key`]). Prijíma ho výhradne operácia
    /// [`crate::AccountOpKind::ImportAccount`].
    HistoricalTypeNotAllowed { account_type: String },
    /// Účet je zatvorený a operácia si vyžaduje otvorený.
    ClosedAccount { account: AccountId },
    /// **Účet možno zmazať len bez transakcií.** `postings` je počet
    /// položiek čítacieho pohľadu vrátane void a odložených do koša —
    /// tie transakciu nezrušia, len ju označujú.
    NotEmpty { account: AccountId, postings: usize },
    /// Výpis účtu je uzamknutý **do** dátumu `lock_date` (D-43: zámok zamyká
    /// minulosť) a zmena k dátumu `on` spadá podň — `on <= lock_date`.
    StatementLocked {
        account: AccountId,
        on: Date,
        lock_date: Date,
    },
    // --- polia ------------------------------------------------------------
    /// Údaj je v inej mene, než je mena účtu. Žiadna tichá konverzia —
    /// D-35 konvertuje explicitne a raz pri zápise.
    FieldCurrencyMismatch {
        account: AccountId,
        field: &'static str,
        expected: String,
        got: String,
    },
    /// Záporná hodnota tam, kde nedáva zmysel (kreditný limit, minimálna
    /// splátka).
    NegativeField {
        account: AccountId,
        field: &'static str,
        amount_minor: i64,
    },
    /// Úroková sadzba mimo rozsahu `0..=MAX_INTEREST_RATE_PERCENT` percent.
    InterestRateOutOfRange { value: Decimal },
    /// Vlastný typ účtu bez povinných údajov (názov / sekcia).
    CustomTypeIncomplete { missing: &'static str },
    /// Hodnota textového poľa presahuje limit (pole je v hlásení).
    FieldTooLong { field: &'static str, got: usize, max: usize },
    /// Textové pole obsahuje riadiace znaky.
    FieldControlChars { field: &'static str },
    /// Web musí byť absolute URL s `http://` alebo `https://`.
    InvalidWebsite { value: String },
    // --- vlastné názvy sekcií navigátora (doc 1018 §2.3) ----------------------
    /// **Vlastný názov sekcie nesmie byť po orezaní prázdny.** `group` je
    /// kľúč skupiny v tvare [`crate::GroupKey::to_text`]. Prázdny label by
    /// zmazol identitu sekcie — rovnaká logika ako pri názve vlastného typu
    /// ([`AccountError::CustomTypeIncomplete`]): žiadny tichý fallback.
    SectionLabelEmpty { group: String },
    /// Kľúč skupiny v nastavení nedokáže prečítať [`crate::GroupKey::from_text`]
    /// (mimo tvarov `builtin:` / `section:`). Taký záznam by nemohol patriť
    /// žiadnej sekcii — ticho ho zahodiť by znamenalo ticho zahodiť želanie
    /// používateľa, preto chyba.
    UnknownGroupKey { text: String },
    // --- prístupové údaje ---------------------------------------------------
    /// **Varovanie: neukladaj heslá.** Doména odmietne uložiť čokoľvek, čo
    /// je deklarované ako plaintext — prijíma iba šifrový text. Šifrovanie i
    /// klúče sú náležitosť F18a/uzla, doména s blobom manipuluje nepriehľadne.
    CredentialsMustBeEncrypted,
    /// Prázdny šifrový text nie je údaj, ale zmätok — odmietame.
    CredentialsEmpty,
    /// **Prístupové údaje číta len Vlastník alebo Správca.** Pole je
    /// súkromné a existuje jediná brána ([`crate::Account::credentials_for`]);
    /// rola bez práva dostane túto chybu, nie hodnotu.
    CredentialsForbidden { account: AccountId, role: AccountRole },
    // --- replay / determinizmus ---------------------------------------------
    /// Operácie tvoria log. `op_id` musí byť ostro stúpajúce — inak by
    /// prehratie logu záviselo od poradie, v akom ho niekoho napadlo poslať.
    NonMonotonicOp { previous: u64, got: u64 },
    /// i64 minor units by pretiekli (dedené od `Money`, D-35).
    Overflow,
}

impl fmt::Display for AccountError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AccountError::EmptyName => write!(f, "názov účtu je povinný"),
            AccountError::NameTooLong { got, max } => {
                write!(f, "názov účtu je príliš dlhý: {got} znakov, maximum {max}")
            }
            AccountError::NameControlChars => {
                write!(f, "názov účtu obsahuje riadiace znaky")
            }
            AccountError::DuplicateName {
                book,
                name,
                existing,
            } => write!(
                f,
                "názov účtu {name:?} už v knihe {book} má účet {existing} \
                 (názov je unikátny v rámci knihy)"
            ),
            AccountError::UnknownAccount { book, account } => {
                write!(f, "účet {account} nie je v knihe {book}")
            }
            AccountError::AccountIdTaken { book, account } => {
                write!(f, "id účtu {account} už v knihe {book} existuje")
            }
            AccountError::BookMismatch { expected, got } => {
                write!(f, "operácia mieri do knihy {got}, ale pracujem s knihou {expected}")
            }
            AccountError::TypeImmutable {
                account,
                current,
                requested,
            } => write!(
                f,
                "typ účtu {account} je po založení nemenný: {current} → {requested} \
                 (účet treba zmazať alebo zatvoriť a založiť nový)"
            ),
            AccountError::HistoricalTypeNotAllowed { account_type } => write!(
                f,
                "historický typ účtu {account_type} sa nedá použiť pri bežnom založení — \
                 existuje len pre import starých dát (operácia ImportAccount)"
            ),
            AccountError::ClosedAccount { account } => write!(f, "účet {account} je zatvorený"),
            AccountError::NotEmpty { account, postings } => write!(
                f,
                "účet {account} má {postings} transakcií a nemôže sa zmazať — \
                 nechaj ho zatvoriť"
            ),
            AccountError::StatementLocked {
                account,
                on,
                lock_date,
            } => write!(
                f,
                "výpis účtu {account} je uzamknutý do {lock_date}, zmena k dátumu {on} nie je prípustná"
            ),
            AccountError::FieldCurrencyMismatch {
                account,
                field,
                expected,
                got,
            } => write!(
                f,
                "pole {field} účtu {account} je v mene {got}, účet je v mene {expected}"
            ),
            AccountError::NegativeField {
                account,
                field,
                amount_minor,
            } => write!(
                f,
                "pole {field} účtu {account} nesmie byť záporné (minor units {amount_minor})"
            ),
            AccountError::InterestRateOutOfRange { value } => write!(
                f,
                "úroková sadzba {value} je mimo rozsahu 0..={} percent",
                crate::account::MAX_INTEREST_RATE_PERCENT
            ),
            AccountError::CustomTypeIncomplete { missing } => {
                write!(f, "vlastný typ účtu nemá vyplnené pole: {missing}")
            }
            AccountError::FieldTooLong { field, got, max } => {
                write!(f, "pole {field} je príliš dlhé: {got} znakov, maximum {max}")
            }
            AccountError::FieldControlChars { field } => {
                write!(f, "pole {field} obsahuje riadiace znaky")
            }
            AccountError::InvalidWebsite { value } => {
                write!(f, "neplatná adresa webu: {value:?} (vyžadujem http:// alebo https://)")
            }
            AccountError::SectionLabelEmpty { group } => {
                write!(f, "vlastný názov sekcie {group} je prázdny")
            }
            AccountError::UnknownGroupKey { text } => write!(
                f,
                "neznámy kľúč skupiny {text:?} (očakávam tvar builtin:<typ> alebo section:<názov>)"
            ),
            AccountError::CredentialsMustBeEncrypted => write!(
                f,
                "{}",
                crate::account::CREDENTIALS_WARNING
            ),
            AccountError::CredentialsEmpty => write!(f, "prístupové údaje sú prázdne"),
            AccountError::CredentialsForbidden { account, role } => write!(
                f,
                "prístupové údaje účtu {account} nesmie čítať rola {role} \
                 (povolené: Owner, Admin)"
            ),
            AccountError::NonMonotonicOp { previous, got } => write!(
                f,
                "op_id {got} nadväzuje na predchádzajúci {previous} — operácie musia mať ostro stúpajúce id"
            ),
            AccountError::Overflow => write!(f, "pretíženie i64 (D-35: i64 minor units)"),
        }
    }
}

impl std::error::Error for AccountError {}

/// Chyba projekcie navigátora (zoskupenie a súčty v základnej mene).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NavigatorError {
    /// Pre pár `pair` neexistuje kurz k dátumu `as_of` a politika je
    /// [`crate::RatePolicy::Strict`].
    MissingRate {
        account: AccountId,
        pair: String,
        as_of: Date,
    },
    /// K tomu istému dátumu je pre pár viacero rôznych kurzov — nedá sa
    /// deterministicky vybrať, odmietame namiesto tichého výberu.
    AmbiguousRate { pair: String, on: Date },
    /// Čítací pohľad odkazuje na účet, ktorý v knihe nie je.
    UnknownAccount { account: AccountId },
    /// Násobenie / sčítanie v Decimal by pretieklo 96-bit mantisu.
    DecimalOverflow,
    /// Mena transakcie nezodpovedá mene účtu.
    PostingCurrencyMismatch {
        account: AccountId,
        expected: String,
        got: String,
    },
    /// Projekcia zostatku zlyhala inak (prepína [`AccountError`], aby sa
    /// stratil aj dôvod — napr. `Overflow`).
    Projection(AccountError),
    /// Nastavenie navigátora je neplatné (vlastné názvy sekcií). Write-path
    /// ([`crate::AccountOpKind::SetNavigator`]) validuje pred uložením;
    /// tento variant kryje nastavenia podávané projekcii priamo, mimo knihy
    /// — chybný label sa nesmie dostať do zobrazenia ticho.
    InvalidSettings(AccountError),
}

impl fmt::Display for NavigatorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NavigatorError::MissingRate {
                account,
                pair,
                as_of,
            } => write!(f, "chýba kurz {pair} k dátumu {as_of} (účet {account})"),
            NavigatorError::AmbiguousRate { pair, on } => {
                write!(f, "kurz {pair} k dátumu {on} je nejednoznačný")
            }
            NavigatorError::UnknownAccount { account } => {
                write!(f, "čítací pohľad odkazuje na neznámy účet {account}")
            }
            NavigatorError::DecimalOverflow => {
                write!(f, "pretíženie Decimal pri prevode skupinového súčtu")
            }
            NavigatorError::PostingCurrencyMismatch {
                account,
                expected,
                got,
            } => write!(
                f,
                "transakcia účtu {account} je v mene {got}, účet je v mene {expected}"
            ),
            NavigatorError::Projection(e) => write!(f, "projekcia zostatku zlyhala: {e}"),
            NavigatorError::InvalidSettings(e) => {
                write!(f, "nastavenie navigátora je neplatné: {e}")
            }
        }
    }
}

impl std::error::Error for NavigatorError {}

/// Chyba pri prehrávaní logu operácií — hovorí, **ktorá** operácia zlyhala,
/// aby sa log dal opraviť bez hádania.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyError {
    /// Poradie operácie v logu (0-based).
    pub index: usize,
    /// `op_id` operácie, ktorá zlyhala.
    pub op_id: u64,
    pub error: AccountError,
}

impl fmt::Display for ApplyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "operácia #{} (op_id {}) zlyhala: {}",
            self.index, self.op_id, self.error
        )
    }
}

impl std::error::Error for ApplyError {}

/// Chyba domény investícií (MYHSN-87 / F18l).
///
/// Rovnaká disciplína ako [`AccountError`]: každá invarianta sa ohlasuje
/// chybou, nie komentárom. Zvlášť tu platí, prečo: investície sú miesto,
/// kde sa dá nebadane dostať chyba do **kusov** a **ceny** — a tam sa
/// nebadane nedá ani opraviť, lebo historická hodnota portfólia už bola
/// zverejnená v reportoch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InvestmentError {
    // --- identifikátory a kniha -------------------------------------------
    /// Akcia v knihe neexistuje.
    UnknownStock { book: BookId, stock: StockId },
    /// ID akcie už v knihe je — ID prináša operácia, doména ho nesmie
    /// prideliť sama (D-35: »„čas aj ID nesie operácia“«).
    StockIdTaken { book: BookId, stock: StockId },
    /// LOT neexistuje.
    UnknownLot { book: BookId, lot: LotId },
    /// ID LOTu už v knihe je.
    LotIdTaken { book: BookId, lot: LotId },
    /// ID obchodu už v knihe je — idempotencia sa tu drží na úrovni domény,
    /// nie až v `fin_applied_op` (to je F18a).
    TradeIdTaken { book: BookId, trade: TradeId },
    /// Operácia patrí do inej knihy, než na ktorej sa aplikuje.
    BookMismatch { expected: BookId, got: BookId },
    /// `op_id` musí byť ostro stúpajúce — inak by výsledok závisel od
    /// poradia, v akom operácie prišli.
    NonMonotonicOp { previous: u64, got: u64 },

    // --- účet, pod ktorý investícia patrí ---------------------------------
    /// Investičný účet v knihe nie je.
    UnknownAccount { book: BookId, account: AccountId },
    /// Účet existuje, ale nie je investičný. Typ účtu je po založení
    /// nemenný ([`AccountError::TypeImmutable`]), takže toto nie je
    /// dočasný stav, ktorý by sa dal „prepísať“: operácia sa odmietne.
    NotInvestmentAccount {
        account: AccountId,
        account_type: String,
    },
    /// Účet je zatvorený — ďalší obchod k nemu by zmenil minulosť.
    AccountClosed { account: AccountId },
    /// Účet je uzamknutý výpisom **do** dátumu `lock_date` (rozhodnutie
    /// directora **D-43**: zámok zamyká minulosť) a obchod k dátumu `on`
    /// spadá podň — `on <= lock_date`. Deň po dátume zámku je voľný.
    StatementLocked {
        account: AccountId,
        on: Date,
        lock_date: Date,
    },

    // --- polia ------------------------------------------------------------
    /// Názov akcie je povinný.
    EmptyName,
    /// Názov akcie je príliš dlhý.
    NameTooLong { got: usize, max: usize },
    /// Obchodný symbol je príliš dlhý.
    SymbolTooLong { got: usize, max: usize },
    /// Riadiace znaky v poli — zvyčajne pokus o injekciu do textového
    /// pole v databáze alebo do reportu.
    FieldControlChars { field: &'static str },

    // --- kusy, ceny, provízie ---------------------------------------------
    /// Kusy nemôžu byť záporné; predaj má vlastnú operáciu.
    NegativeUnits { value: Decimal },
    /// Nulový nákup nic nehovorí a len nafukuje log.
    ZeroUnits,
    /// Príliš veľa desatinných miest kusov (strop je rozhodnutie, nie
    /// obmedzenie knižnice — pozri [`crate::price::MAX_UNITS_SCALE`]).
    UnitsScaleExceeded {
        value: Decimal,
        scale: u32,
        max: u32,
    },
    /// Cena nemôže byť záporná.
    NegativePrice { value: Decimal },
    /// Príliš veľa desatinných miest ceny.
    PriceScaleExceeded {
        value: Decimal,
        scale: u32,
        max: u32,
    },
    /// Cena v nekanonickej textovej podobe (dedené od parsera kurzov).
    InvalidPriceText { text: String, reason: String },
    /// Záporná provízia by bola dotácia od brokera; peniaze navyše majú
    /// vlastnú operáciu.
    NegativeCommission { value: Money },
    /// Pre dvojicu `(akcia, dátum)` už cena existuje — cena je datumovaný
    /// záznam, nie prepisovaný „aktuálny kurz“.
    DuplicatePriceDate { stock: StockId, date: Date },
    /// K dátumu nie je žiadna cena — bez nej sa hodnota nedá vypočítať a
    /// vymyslieť ju znamená zatajiť neistotu.
    PriceNotFound { stock: StockId, on: Date },

    // --- obchody ----------------------------------------------------------
    /// Predaj viac kusov, než akcia drží.
    OverSold {
        stock: StockId,
        requested: Decimal,
        held: Decimal,
    },
    /// Prevod do tej istej akcie nie je prevod.
    TransferSameStock { stock: StockId },
    /// Akcia je zatvorená.
    StockClosed { stock: StockId },
    /// Akcia má históriu (LOTy, peňažné pohyby, realizované zisky) —
    /// zmazať ju by znamenalo vytrhnúť časť logu, nie vrátiť stav pred
    /// operáciu. Doc 1018 §1.1 M4: vypnutie ani zmazanie **nemazí dáta**.
    StockHasHistory { stock: StockId, records: usize },
    /// Mena operácie nesedí s menou účtu — miešanie mien je chyba, nie
    /// automatická konverzia (D-35, C3 v checkliste).
    CurrencyMismatch { expected: String, got: String },

    // --- prepočty ---------------------------------------------------------
    /// Pretečenie i64 minor units pri prevode na peniaze.
    Overflow,
    /// Pretečenie `Decimal` pri súčinoch (kusy × cena).
    DecimalOverflow,
}

impl fmt::Display for InvestmentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InvestmentError::UnknownStock { book, stock } => {
                write!(f, "akcia {stock} nie je v knihe {book}")
            }
            InvestmentError::StockIdTaken { book, stock } => {
                write!(f, "id akcie {stock} už v knihe {book} je")
            }
            InvestmentError::UnknownLot { book, lot } => {
                write!(f, "lot {lot} nie je v knihe {book}")
            }
            InvestmentError::LotIdTaken { book, lot } => {
                write!(f, "id lotu {lot} už v knihe {book} je")
            }
            InvestmentError::TradeIdTaken { book, trade } => {
                write!(f, "id obchodu {trade} už v knihe {book} je")
            }
            InvestmentError::BookMismatch { expected, got } => {
                write!(f, "operacia patri do knihy {got}, aplikuje sa na {expected}")
            }
            InvestmentError::NonMonotonicOp { previous, got } => {
                write!(
                    f,
                    "op_id musi byt ostupajuce: predosle {previous}, dostane {got}"
                )
            }
            InvestmentError::UnknownAccount { book, account } => {
                write!(f, "ucet {account} nie je v knihe {book}")
            }
            InvestmentError::NotInvestmentAccount {
                account,
                account_type,
            } => {
                write!(
                    f,
                    "ucet {account} nie je investicny (typ {account_type}); typ sa po zalozeni neda menit"
                )
            }
            InvestmentError::AccountClosed { account } => {
                write!(f, "ucet {account} je zatvoreny")
            }
            InvestmentError::StatementLocked {
                account,
                on,
                lock_date,
            } => {
                write!(
                    f,
                    "ucet {account} je uzamknuty vypisom do {lock_date}, obchod ku dnu {on} sa nedá zapisat"
                )
            }
            InvestmentError::EmptyName => f.write_str("nazov akcie je povinny"),
            InvestmentError::NameTooLong { got, max } => {
                write!(f, "nazov akcie ma {got} znakov, maximum je {max}")
            }
            InvestmentError::SymbolTooLong { got, max } => {
                write!(f, "symbol ma {got} znakov, maximum je {max}")
            }
            InvestmentError::FieldControlChars { field } => {
                write!(f, "pole {field} obsahuje riadiace znaky")
            }
            InvestmentError::NegativeUnits { value } => {
                write!(f, "kusy nesmu byt zaporne: {value}")
            }
            InvestmentError::ZeroUnits => f.write_str("kusy nesmu byt nula"),
            InvestmentError::UnitsScaleExceeded { value, scale, max } => {
                write!(f, "kusy {value} maju {scale} desatinných miest, maximum je {max}")
            }
            InvestmentError::NegativePrice { value } => {
                write!(f, "cena nesmie byt zaporna: {value}")
            }
            InvestmentError::PriceScaleExceeded { value, scale, max } => {
                write!(f, "cena {value} ma {scale} desatinných miest, maximum je {max}")
            }
            InvestmentError::InvalidPriceText { text, reason } => {
                write!(f, "nekanonicka textova podoba ceny {text:?}: {reason}")
            }
            InvestmentError::NegativeCommission { value } => {
                write!(f, "provizia nesmie byt zaporna: {value}")
            }
            InvestmentError::DuplicatePriceDate { stock, date } => {
                write!(f, "cena akcie {stock} na {date} uz existuje")
            }
            InvestmentError::PriceNotFound { stock, on } => {
                write!(f, "k akcii {stock} nie je cena do {on} — hodnotu nepovymyslam")
            }
            InvestmentError::OverSold {
                stock,
                requested,
                held,
            } => {
                write!(
                    f,
                    "predaj {requested} kusov akcie {stock}, drzane {held}"
                )
            }
            InvestmentError::TransferSameStock { stock } => {
                write!(f, "prevod akcie {stock} do tej istej akcie nie je prevod")
            }
            InvestmentError::StockClosed { stock } => {
                write!(f, "akcia {stock} je zatvorena")
            }
            InvestmentError::StockHasHistory { stock, records } => {
                write!(
                    f,
                    "akcia {stock} ma {records} zaznamov v historii — zmazanim by sa vytrhla cast logu"
                )
            }
            InvestmentError::CurrencyMismatch { expected, got } => {
                write!(f, "mena operacie {got} nesedi s menou uctu {expected}")
            }
            InvestmentError::Overflow => f.write_str("pretecenie i64 minor units"),
            InvestmentError::DecimalOverflow => {
                f.write_str("pretecenie decimal pri sucine kusy x cena")
            }
        }
    }
}

impl std::error::Error for InvestmentError {}

// =============================================================================
// Majetok (MYHSN-86 / F18k)
// =============================================================================

/// Chyba domény majetku. Rovnaká disciplína ako [`AccountError`]: invarianta
/// sa ohlasuje chybou, nie komentárom, a všetky varianty sú `PartialEq`, aby
/// sa dali porovnávať v testoch doslova.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssetError {
    // --- identita a poradie --------------------------------------------------
    /// Operácia patrí do inej knihy. Knihy sa nezlučujú ani nepretečú.
    BookMismatch {
        expected: BookId,
        got: BookId,
    },
    /// `op_id` musí ostro stúpať — inak nie je log zoraditeľný a rebuild
    /// nie je deterministický (D-35).
    NonMonotonicOp { previous: u64, got: u64 },
    /// Majetok neexistuje.
    UnknownAsset { book: BookId, asset: AssetId },
    /// ID majetku je obsadené. ID prináša operácia, doména negeneruje.
    AssetIdTaken { book: BookId, asset: AssetId },
    // --- názov ---------------------------------------------------------------
    /// Názov majetku je unikátny v rámci knihy (rovnaké pravidlo ako u účtov).
    DuplicateName {
        book: BookId,
        name: String,
        taken_by: AssetId,
    },
    /// Neznámy typ majetku — enum je pevný (rozhodnutie 2 v `asset`).
    UnknownAssetType { value: String },
    /// Chyba textového poľa prenesená z F18c kontroly (prázdny názov,
    /// dĺžka, riadiace znaky).
    AccountField(AccountError),
    // --- väzba na účet -------------------------------------------------------
    /// Účet neexistuje.
    UnknownAccount { book: BookId, account: AccountId },
    /// Účet existuje, ale nie je **majetkový** (§2.3 „Majetkový (Asset)“).
    NotAssetAccount { account: AccountId },
    /// Mena majetku a mena jeho účtu sa nezhodujú (rozhodnutie 3).
    AccountCurrencyMismatch {
        asset: AssetId,
        account: AccountId,
        asset_currency: Currency,
        account_currency: Currency,
    },
    /// Mena majetku a mena hodnoty sa nezhodujú.
    CurrencyMismatch {
        asset: AssetId,
        asset_currency: Currency,
        value_currency: Currency,
    },
    /// Účet nie je zapisovateľný (uzamknutý výpis) k dátumu precenenia.
    AccountNotWritable { asset: AssetId },
    // --- dátumy a stav -------------------------------------------------------
    /// Politika precenenia má sadzbu mimo rozsahu.
    PolicyRateOutOfRange { value: Decimal },
    /// Precenenie po dátume zatvorenia.
    AssetClosed {
        asset: AssetId,
        closed_on: Date,
    },
    /// Dátum je pred začiatkom majetku.
    DateBeforeOpen {
        asset: AssetId,
        opened: Date,
        on: Date,
    },
    /// Majetok je už zatvorený.
    AlreadyClosed { asset: AssetId },
    /// Majetok je už otvorený.
    AlreadyOpen { asset: AssetId },
    /// Majetok s väzbami na transakcie sa zmazať nedá (D-30 kôš rieši F18a).
    AssetHasHistory { asset: AssetId, links: usize },
    // --- väzby na transakcie -------------------------------------------------
    /// ID väzby je obsadené.
    DuplicateLink { link: LinkId },
    /// Väzba neexistuje.
    UnknownLink { link: LinkId },
    /// Nákup aj predaj nastávajú v životnom cykle práve raz.
    DuplicateLifecycleLink { asset: AssetId, kind: LinkKind },
}

impl fmt::Display for AssetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AssetError::BookMismatch { expected, got } => {
                write!(f, "operácia patrí do knihy {got}, táto je {expected}")
            }
            AssetError::NonMonotonicOp { previous, got } => {
                write!(f, "op_id {got} nie je väčší ako predchádzajúce {previous}")
            }
            AssetError::UnknownAsset { book, asset } => {
                write!(f, "majetok {asset} v knihe {book} neexistuje")
            }
            AssetError::AssetIdTaken { book, asset } => {
                write!(f, "majetok {asset} v knihe {book} už existuje")
            }
            AssetError::DuplicateName {
                book,
                name,
                taken_by,
            } => write!(
                f,
                "názov \"{name}\" má v knihe {book} majetok {taken_by}"
            ),
            AssetError::UnknownAssetType { value } => {
                write!(f, "neznámy typ majetku \"{value}\"")
            }
            AssetError::AccountField(e) => write!(f, "{e}"),
            AssetError::UnknownAccount { book, account } => {
                write!(f, "účet {account} v knihe {book} neexistuje")
            }
            AssetError::NotAssetAccount { account } => {
                write!(f, "účet {account} nie je majetkový účet")
            }
            AssetError::AccountCurrencyMismatch {
                asset,
                account,
                asset_currency,
                account_currency,
            } => write!(
                f,
                "majetok {asset} je v mene {asset_currency}, účet {account} je v mene {account_currency}"
            ),
            AssetError::CurrencyMismatch {
                asset,
                asset_currency,
                value_currency,
            } => write!(
                f,
                "majetok {asset} je v mene {asset_currency}, hodnota je v mene {value_currency}"
            ),
            AssetError::AccountNotWritable { asset } => {
                write!(f, "účet majetku {asset} nie je zapisovateľný")
            }
            AssetError::PolicyRateOutOfRange { value } => {
                write!(f, "ročná sadzba {value} % je mimo rozsahu")
            }
            AssetError::AssetClosed { asset, closed_on } => {
                write!(f, "majetok {asset} je zatvorený od {}", closed_on.to_iso())
            }
            AssetError::DateBeforeOpen { asset, opened, on } => write!(
                f,
                "dátum {} je pred začiatkom majetku {} ({})",
                on.to_iso(),
                asset,
                opened.to_iso()
            ),
            AssetError::AlreadyClosed { asset } => write!(f, "majetok {asset} je už zatvorený"),
            AssetError::AlreadyOpen { asset } => write!(f, "majetok {asset} je už otvorený"),
            AssetError::AssetHasHistory { asset, links } => write!(
                f,
                "majetok {asset} má {links} väzieb na transakcie a nemôže sa zmazať"
            ),
            AssetError::DuplicateLink { link } => write!(f, "väzba {link} už existuje"),
            AssetError::UnknownLink { link } => write!(f, "väzba {link} neexistuje"),
            AssetError::DuplicateLifecycleLink { asset, kind } => write!(
                f,
                "majetok {asset} už má väzbu typu {}",
                kind.as_str()
            ),
        }
    }
}

impl std::error::Error for AssetError {}

/// Textové chyby F18c (názov, poznámka) sa prenášajú bez straty informácie.
impl From<AccountError> for AssetError {
    fn from(e: AccountError) -> Self {
        AssetError::AccountField(e)
    }
}

// =============================================================================
// Kategórie (MYHSN-80 / F18e)
// =============================================================================

/// Chyba domény kategórií. Rovnaká disciplína ako [`AccountError`] a
/// [`AssetError`]: invarianta sa ohlasuje chybou, nie komentárom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CategoryError {
    // --- identita a poradie --------------------------------------------------
    /// Operácia patrí do inej knihy. Knihy sa nezlučujú (D-35).
    BookMismatch { expected: BookId, got: BookId },
    /// `op_id` nesmie klesnúť ani sa zopakovať — inak by prepis histórie
    /// nebol rozlíšiteľný od nového zápisu.
    NonMonotonicOp { previous: u64, got: u64 },
    /// ID kategórie už existuje. ID nesie operácia, doména nič nerezgeneruje.
    CategoryIdTaken { category: CategoryId, book: BookId },
    /// Kategória v knihe nie je.
    UnknownCategory { category: CategoryId, book: BookId },
    // --- názov ---------------------------------------------------------------
    /// Prázdny názov po orezaní.
    EmptyName,
    /// Riadiace znaky v názve.
    NameControlChars,
    /// Názov presahuje 200 znakov.
    NameTooLong { got: usize, max: usize },
    /// Rovnaký názov už má súrodenec (ten istý rodič). V inej vetve sa
    /// ten istý názov povolí.
    DuplicateName { parent: Option<CategoryId>, name: String },
    // --- štruktúra stromu ----------------------------------------------------
    /// Presun pod vlastného potomka by vytvoril cyklus a materializovaná
    /// cesta by prestala končiť.
    CycleProhibited {
        category: CategoryId,
        new_parent: CategoryId,
    },
    /// Strop hĺbky ([`crate::category::MAX_DEPTH`]) — overuje sa pre celý
    /// podstrom, nie len pre presúvaný uzol.
    MaxDepthExceeded { depth: usize, max: usize },
    /// Rodič s deťmi sa mazáť nesmie: transakcie by ostali visieť na
    /// vymazanej kategórii bez hlásenia.
    HasChildren { category: CategoryId, children: usize },
    /// Druh podradenej kategórie sa nezhoduje s druhom rodiča.
    KindMismatch {
        category: CategoryId,
        parent: CategoryId,
        parent_kind: CategoryKind,
        kind: CategoryKind,
    },
}

impl fmt::Display for CategoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BookMismatch { expected, got } => {
                write!(f, "operácia patrí knihe {got}, strom je {expected}")
            }
            Self::NonMonotonicOp { previous, got } => {
                write!(f, "op_id {got} nemôže nasledovať za {previous}")
            }
            Self::CategoryIdTaken { category, book } => {
                write!(f, "kategória {category} už v knihe {book} existuje")
            }
            Self::UnknownCategory { category, book } => {
                write!(f, "kategória {category} v knihe {book} nie je")
            }
            Self::EmptyName => write!(f, "názov kategórie je povinný"),
            Self::NameControlChars => write!(f, "názov kategórie obsahuje riadiace znaky"),
            Self::NameTooLong { got, max } => {
                write!(f, "názov kategórie má {got} znakov, maximum je {max}")
            }
            Self::DuplicateName { parent, name } => match parent {
                Some(p) => write!(f, "pod kategóriou {p} už existuje názov „{name}“"),
                None => write!(f, "na vrchnej úrovni už existuje názov „{name}“"),
            },
            Self::CycleProhibited {
                category,
                new_parent,
            } => write!(
                f,
                "kategóriu {category} nemožno presunúť pod jej vlastného potomka {new_parent}"
            ),
            Self::MaxDepthExceeded { depth, max } => {
                write!(f, "hĺbka {depth} presahuje maximum {max}")
            }
            Self::HasChildren { category, children } => write!(
                f,
                "kategória {category} má {children} podkategórii, najprv presuň alebo zmaž ne"
            ),
            Self::KindMismatch {
                category,
                parent,
                parent_kind,
                kind,
            } => write!(
                f,
                "kategória {category} je druhu {kind}, ale jej rodič {parent} je druhu {parent_kind}"
            ),
        }
    }
}

impl std::error::Error for CategoryError {}

// =============================================================================
// Príjemcovia (MYHSN-80 / F18e, rez 2a)
// =============================================================================

/// Chyba domény príjemcov. Rovnaká disciplína ako [`CategoryError`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PayeeError {
    // --- identita a poradie --------------------------------------------------
    BookMismatch { expected: BookId, got: BookId },
    NonMonotonicOp { previous: u64, got: u64 },
    /// ID príjemcu už existuje. ID nesie operácia, doména ho neprezgeneruje.
    PayeeIdTaken { payee: PayeeId, book: BookId },
    /// Príjemca v knihe nie je.
    UnknownPayee { payee: PayeeId, book: BookId },
    // --- názov ---------------------------------------------------------------
    EmptyName,
    NameControlChars,
    NameTooLong { got: usize, max: usize },
    /// Rovnaký názov (normalizovane) už v knihe je. MMEX zlučuje rovnakých
    /// príjemcov, duplicity by boli tichá entropia.
    DuplicateName { name: String },
    // --- hľadanie ------------------------------------------------------------
    /// Vzor je prázdny na stranovanie: strana musí mať aspoň jeden záznam.
    LimitZero,
    /// Strana je príliš veľká — stránkovanie nemá zmysel, ak caller chce
    /// naraz celú kolekciu.
    LimitTooLarge { got: usize, max: usize },
    /// Vzor presahuje [`crate::payee::MAX_PATTERN_CHARS`].
    PatternTooLong { got: usize, max: usize },
    /// Escape `\` na konci vzoru nemá čo escapovať — nie je to „prázdny
    /// vzor“, je to preklep, ktorý by inak hľadal literál bez významu.
    PatternDanglingEscape { at: usize },
}

impl fmt::Display for PayeeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BookMismatch { expected, got } => {
                write!(f, "operácia patrí knihe {got}, kniha príjemcov je {expected}")
            }
            Self::NonMonotonicOp { previous, got } => {
                write!(f, "op_id {got} nemôže nasledovať za {previous}")
            }
            Self::PayeeIdTaken { payee, book } => {
                write!(f, "príjemca {payee} už v knihe {book} existuje")
            }
            Self::UnknownPayee { payee, book } => {
                write!(f, "príjemca {payee} v knihe {book} nie je")
            }
            Self::EmptyName => write!(f, "názov príjemcu je povinný"),
            Self::NameControlChars => write!(f, "názov príjemcu obsahuje riadiace znaky"),
            Self::NameTooLong { got, max } => {
                write!(f, "názov príjemcu má {got} znakov, maximum je {max}")
            }
            Self::DuplicateName { name } => {
                write!(f, "príjemca s názvom „{name}“ už v knihe existuje")
            }
            Self::LimitZero => write!(f, "veľkosť strany musí byť aspoň 1"),
            Self::LimitTooLarge { got, max } => {
                write!(f, "veľkosť strany {got} presahuje maximum {max}")
            }
            Self::PatternTooLong { got, max } => {
                write!(f, "vzor má {got} znakov, maximum je {max}")
            }
            Self::PatternDanglingEscape { at } => {
                write!(f, "vzor končí escapovacím znakom na pozícii {at}")
            }
        }
    }
}

impl std::error::Error for PayeeError {}
