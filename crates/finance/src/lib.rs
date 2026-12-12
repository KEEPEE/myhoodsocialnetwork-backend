//! # finance — meny a kurzy (MYHSN-77 / F18b) + doména účtov (MYHSN-78 / F18c)
//!
//! Čistý deterministický číselný model podľa rozhodnutia **D-35**
//! (bod 3 interného registra rozhodnutí projektu). Rozhodnutie k číslam,
//! zhrnuté:
//!
//! - sumy = **i64 v najmenších jednotkách** (minor units), škála podľa
//!   ISO 4217; vlastné a krypto meny **max. 8 desatinných miest**. Strop je
//!   súčasť rozhodnutia: (2⁶³−1)/10⁸ = 9,22·10¹⁰ jednotiek, čo stačí;
//!   18 miest ako wei by pri i64 pretieklo.
//! - kurzy, ceny akcií, kusy = **`rust_decimal`**; v SQLite sa ukladá ako
//!   **kanonický TEXT, nikdy REAL** (round-trip strata REAL je presne to,
//!   čomu sa vyhnúť — tu je kanonický TEXT jediná cesta, ako to strážť).
//! - **jediná zaokrúhľovacia funkcia: half-away-from-zero** na škálu
//!   cieľovej meny ([`round_half_away_from_zero`]). Nie je to nová dohoda —
//!   platí už dnes pre import MMEX (doc 1019 §3: prevod podľa `SCALE`
//!   s „half away from zero“, každé zaokrúhlenie > 0 sa píše do reportu
//!   importu). Toto je zjednotenie, nie zmena.
//! - **prepočet mena→mena sa zaokrúhli raz pri zápise** a výsledok je
//!   súčasť operácie; nikdy sa nedopočítava spätne inými kurzami
//!   ([`convert`] zaokrúhli presne raz, volajúci už nesmie zaokrúhliť znova).
//!
//! Vlastná i128 aritmetika sa v D-35 zamietla ako zdroj chýb — preto
//! `rust_decimal`, nie ručné mantisy.
//!
//! # Doména účtov (MYHSN-78 / F18c)
//!
//! F18c je **prípravná čisto doménová vrstva**: účty, ich typy, polia,
//! zostatky, kreditný limit a navigátor. Žiadny I/O, žiadna serializácia,
//! žiadny write-path transakcií.
//!
//! - [`AccountBook::apply`] je čistá funkcia `(stav, operácia) → stav`.
//!   **Čas aj ID nesie operácia** ([`OpEnvelope`]), nie uzol — preto sú
//!   dva nezávislé prechody toho istého logu identické.
//! - [`AccountType`] je po založení **nemenný**; zmena vráti
//!   [`AccountError::TypeImmutable`].
//! - Historický typ **Shares** (doc 1018 §2.3) nesmie vzniknút bežným
//!   `CreateAccount` — odmieta ho [`AccountError::HistoricalTypeNotAllowed`]
//!   a prijíma ho len operácia [`AccountOpKind::ImportAccount`].
//! - Navigátor má **vlastné názvy sekcií** ([`NavigatorSettings::section_labels`]);
//!   efektívny titul nesie [`NavigatorGroup::title`], poradie skupín sa
//!   názvami nemení a validáciu vynucuje write-path `SetNavigator`.
//! - Názov účtu je **unikátny v rámci knihy** ([`AccountError::DuplicateName`]);
//!   v inej knihe sa opakovať smie.
//! - Zostatok počíta **projekcia** ([`balances`], [`balance_as_of`]), nikdy
//!   klient. [`Posting`] je len **čítací pohľad** — F18d (MYHSN-79) ho dodá,
//!   F18c s ním nezapisuje.
//! - Skupinové súčty v navigátore sa prevádzajú do základnej meny knihy a
//!   zaokrúhľujú sa **raz na konci** ([`NavigatorGroup::total_base`]);
//!   súčet riadkových prevodov ([`NavigatorGroup::sum_of_rounded_conversions`])
//!   je iné číslo a model to priznáva otvorene.
//!
//! # Čo zámerne NIE je súčasť tohto crate
//! - žiadne REST/WS endpointy, žiadne `fin_*` tabuľky, žiadne `fin_projection_meta`
//!   / `fin_applied_op`, žiadne napojenie na uzol — to je F18a (item 52);
//! - žiadna serializácia (serde) — F18a si ju pridá sám nad týmto rozhraním.
//!
//! # Clean-room
//! Kód Money Manager Ex sme nečítali. Model je odvodený z doc 1019 a D-35.
//!
//! # Prísne pravidlá crate
//! `f32`/`f64` sa v celom crate nepoužívajú — ani ako medzivýpočet.
//! Jediné zaokrúhlenie je [`round_half_away_from_zero`]; `.round()`,
//! `round_dp`, `as i64` casty a float prevody sú zakázané (kód je bez nich).

#![forbid(unsafe_code)]

mod account;
mod account_type;
mod asset;
mod balance;
mod book;
mod budget;
mod category;
mod currency;
mod ecb;
mod error;
mod ids;
mod limits;
mod money;
mod navigator;
mod payee;
mod portfolio;
mod price;
mod rate;
mod registry;
mod rounding;
mod schedule;
mod split;
mod stock;
mod valuation;

pub use account::{
    Account, AccountDraft, AccountPatch, AccountRole, AccountStatus, CreditLine, Credentials,
    CredentialsInput, Field, StatementLock, MAX_CONTACT_CHARS, MAX_CREDENTIAL_CIPHERTEXT_CHARS,
    MAX_ICON_CHARS, MAX_INSTITUTION_CHARS, MAX_INTEREST_RATE_PERCENT, MAX_NAME_CHARS,
    MAX_NOTES_CHARS, MAX_NUMBER_CHARS, MAX_WEBSITE_CHARS,
};
pub use asset::{
    Asset, AssetBook, AssetDraft, AssetLink, AssetOp, AssetOpKind, AssetStatus, AssetType,
    ApplyAssetsError, AssetValueError, LinkKind, NetWorth, MAX_ASSET_NAME_CHARS,
    MAX_ASSET_NOTES_CHARS,
};
pub use category::{
    ApplyCategoriesError, Category, CategoryDraft, CategoryKind, CategoryOp,
    CategoryOpKind, CategoryTree, MAX_DEPTH, cat_op,
};

pub use payee::{
    ApplyPayeesError, Cursor, Payee, PayeeBook, PayeeDraft, PayeeOp, PayeeOpKind, PayeePage,
    Pattern, MAX_PAGE_SIZE, MAX_PATTERN_CHARS, payee_op,
};pub use account_type::{
    AccountType, CustomAccountType, GroupKey, MAX_CUSTOM_TYPE_NAME_CHARS, MAX_SECTION_NAME_CHARS,
};
pub use balance::{
    balance_as_of, balances, project, BalanceBasis, BalanceQuery, Balances, Posting,
    PostingCounts, PostingState,
};
pub use book::{AccountBook, AccountOp, AccountOpKind, OpEnvelope};
pub use budget::{
    budget_period_sums, budget_progress_percent, period_of, BudgetCategoryRow, BudgetEntry,
    BudgetEntryKind, BudgetPeriod, BudgetPeriodRow, BudgetReport, BudgetTotals,
};
pub use currency::{
    iso4217_scale, Currency, CurrencyError, CurrencyKind, MAX_CUSTOM_SCALE, MAX_ISO_SCALE,
};
pub use ecb::{parse_ecb_reference, EcbParseError};
pub use registry::{
    iso_entry, iso_only_entry, CurrencyRef, CUSTOM_DEFAULTS, ISO4217,
};
pub use error::{
    AccountError, ApplyError, AssetError, CategoryError, InvestmentError, NavigatorError, PayeeError,
};
pub use ids::{
    AccountId, AssetId, BookId, CategoryId, LinkId, LotId, PayeeId, StockId, TradeId, TxId,
};
pub use limits::{balance_alerts, utilization, BalanceAlerts, Overage, Shortfall, Utilization};
pub use money::{FinanceError, Money};
pub use navigator::{
    build_navigator, rate_for, AccountPostings, Navigator, NavigatorGroup, NavigatorItem,
    NavigatorQuery, NavigatorSettings, RatePolicy,
};
pub use rate::{
    convert, convert_group_to_base, rate_from_text, rate_to_text, CurrencyPair, Date, DateError,
    RateParseError, RateRecord,
};
pub use rounding::round_half_away_from_zero;
/// **WI 389 MR2:** `Decimal` je už dnes súčasť verejného rozhrania tohto
/// crate — [`rate_from_text`] ho vracia a [`Money::to_decimal`] ho tiež
/// vracia. Volajúci (uzol) ho preto musí byť schopný **pomenovať**, inak
/// nedokáže zostaviť pole čiastok pre [`convert_group_to_base`]
/// (kde identita base meny je presne `Decimal::ONE`). Re-export je teda
/// len sprístupnenie typu, ktorý crate už teraz prepúšťa cez signature —
/// nie nová závislosť ani širší povrch (`rust_decimal` je v grafe od
/// MYHSN-77; licenčný graph sa nemení).
pub use rust_decimal::Decimal;
pub use schedule::{
    add_days, next_occurrences, weekday_of, Frequency, ScheduleError, Weekday, MAX_OCCURRENCES,
};
pub use portfolio::{
    avg_cost_text, cash_total, portfolio, realized_in_period, require_price, valuation_text,
    valuations_equal, Portfolio, StockValuation,
};
pub use price::{
    check_price, check_units, latest_price_on_or_before, price_from_text, PriceRecord,
    PriceSource, MAX_PRICE_SCALE, MAX_SYMBOL_CHARS, MAX_UNITS_SCALE,
};
pub use split::{validate_split_closure, SplitError};
pub use stock::{
    money_from_units_price, CashEffect, InvestmentBook, InvestmentOp, InvestmentOpKind, Lot,
    Position, RealizedGain, Stock, MAX_STOCK_NAME_CHARS,
};
pub use valuation::{
    completed_years, project_value, RevaluationMethod, RevaluationMode, RevaluationPolicy,
    Valuation, ValuationError, MAX_REVALUATION_RATE_PERCENT, MAX_REVALUATION_YEARS,
};
