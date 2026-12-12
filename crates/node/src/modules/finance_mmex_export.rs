//! **WI 226 (F19f SPIKE):** export do `.mmb` — generovanie platnej MMEX
//! schémy v19 (doc 1019 §3 + §5). Clean-room D-104: **kód MMEX som nečítal**,
//! DDL píšeme sami z tabuliek v doc 1019 §3 (dokument to výslovne káže:
//! „DDL píšeme sami z tabuliek vyššie — nekopírujeme `tables.sql`“).
//!
//! # Čo tento rez JE a ČO NIE JE (spike, PRÍSNY režim)
//!
//! - **JE:** kostra generátora schémy + writer nad syntetickými dátami +
//!   testy, ktoré dokazujú, že výstup je platný SQLite s verziou v19
//!   (`PRAGMA user_version` **aj** riadok `DATAVERSION` v `INFOTABLE_V1`)
//!   a že writer rešpektuje viazané pravidlá (mierka meny, koš cez
//!   `DELETEDTIME`, skratky `STATUS`, sentinel `-1`, report ako neaktívny
//!   archív, varovanie pri prílohách bez ZIP).
//! - **NIE JE:** produkčná REST route ani zápis na disk uzla. Tlačiť dáta
//!   z `fin_*` tabulí do writeru a otvoriť route rozhoduje až M2/owner po
//!   prečítaní ⚠ zoznamu tohto spike. Karta to zakazuje: „Produkčná REST
//!   route ani zápis na disk uzla v tejto karte nevzniká.“
//!
//! # Viazané pravidlá, ktoré writer drží (doslovne z karty / doc 1019)
//!
//! - Peniaze: `i64` minor units → MMEX `numeric` s mierkou **zo vstupných
//!   dát** (`scale` na mene), **nikdy tichá predvoľba `2`** (WI 222 za to
//!   dostalo blocker). Export je presný desatinný posun — zaokrúhlenie
//!   `round_half_away_from_zero` je doména importu (crate `finance`, D-35);
//!   na exportnej strane detegujeme, či `f64` (MMEX `numeric` je float)
//!   nevie hodnotu vrátiť presne, a každú takto zistenú stratu **zapíšeme
//!   do reportu exportu** (nikdy ticho).
//! - Koš (D-09): exportujeme cez `DELETEDTIME`, nikdy hard delete.
//! - `STATUS` skratky: `""` / `R` / `V` / `F` / `D` (doc 1019 §3.2).
//! - Dátumy: `YYYY-MM-DD`, od 1.8 aj `YYYY-MM-DDTHH:MM:SS` (doc 1019 §3).
//! - `-1` = nevyplnené: `TOACCOUNTID`/`PAYEEID` pri prevode, `CATEGID`
//!   pri splite, `PARENTID` pri koreni kategórie (doc 1019 §3).
//! - `fin_report` → `REPORT_V1`: exportuje sa **vždy ako neaktívny archív**
//!   (`ACTIVE=0`), „nikdy nespúšťať“ (doc 1019 §3.17).
//! - Vlastné polia a regex sa **neexportujú**, kým nie je rozhodnutie
//!   (licenčná brána) — ak ich dáta obsahujú, writer hlási varovanie.
//! - Prílohy: DB obsahuje `ATTACHMENT_V1` záznamy, súbory (ZIP priečinka)
//!   writer nedodáva → export je neúplný a writer to **musí hlásiť ako
//!   varovanie**, nie ticho preskočiť (karta WI 226).
//! - **Write-once:** „nikdy neprepíšeme existujúci súbor používateľa“
//!   (doc 1019 §5). Cieľová cesta sa vytvára `create_new` (exkluzívne);
//!   existujúci súbor = menovitá chyba `TargetExists`, nikdy prepísanie.
//!   Prípona `.emb` sa na zápise odmieta menovito
//!   (`EncryptedOutputUnsupported`) — symetria so strážou
//!   `EncryptedNotSupported` vo WI 217; `.emb` nevyrábame.
//! - Súbor pomenúvame podľa knihy + dátum ([`mmb_file_name`], doc 1019 §5).
//!
//! # ⚠ Veci, ktoré NEMOŽNO overiť bez MMEX fixtúry (WI 216: 8 DOSLOVNÝCH
//! slotov, 0 binárnych súborov) — spike ich implementuje podľa doc 1019 a
//! označuje ich v kóde `⚠ FIXTÚRA`:
//!
//! 1. **Mená stĺpcov `INFOTABLE_V1`** (`INFID`/`DATANAME`/`DATAVALUE`) —
//!    doc 1019 §3.8 ich neuvádza („⚠ overiť presné kľúče“); tvar je náš.
//! 2. **Primárne kľúče a presné SQL typy** ostatných tabuliek — doc 1019
//!    uvádza stĺpce, nie DDL; `INTEGER PRIMARY KEY` je naša konvencia.
//! 3. **`FAVORITEACCT` `TRUE/FALSE`** (doc 1019 §3.1 ⚠) — ukladáme text.
//! 4. **`COLOR` default** `0` vs `-1` (doc 1019 §3.2 ⚠) — píšeme `0`.
//! 5. **`REPEATS` kódy + `+100/+200` režimy** (doc 1019 §3.9 ⚠ každý kód).
//! 6. **`BUDGETYEARNAME` `"2026"` / `"2026-03"`** (doc 1019 §3.10 ⚠).
//! 7. **Znamienko `BUDGETTABLE.AMOUNT`** (príjem kladný, výdavok záporný ⚠).
//! 8. **`TAGLINK.REFTYPE` presné reťazce** (doc 1019 §3.6 ⚠).
//! 9. **`CUSTOMFIELDDATA_V1.FIELDATADID`** — doc 1019 píše `FIELDATADID`
//!    (vyzerá ako preklep v MMEX); držíme DOSLOVNE znenie docu.
//! 10. **`SETTING_V1`/`USAGE_V1`** pri exporte nevyrábame (doc §3.8:
//!    neimportujú sa); či ich MMEX 1.9.4 pri otvorení vyžaduje, nevieme ⚠.
//! 11. **Akceptačné kritérium §5 („MMEX 1.9.4 otvorí bez upgradu/chyby“)**
//!    sa dá dokázať len na win-build VM s MMEX — tento spike dokazuje
//!    platnosť SQLite + verziu + pravidlá, nie otvorenie v MMEX.
//!
//! Clean-room D-104: kód MMEX som nečítal. Názvy tabuliek/stĺpcov pochádzajú
//! z doc 1019 (opis formátu, nie kód). Cesta modulu obsahuje „mmex“ —
//! konvencia stráže `clean-room`.

use rusqlite::{Connection, OpenFlags};
use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};

/// Verzia schémy, ktorú generujeme (doc 1019 §2/§5: cieľ exportu je **v19**).
pub const MMEX_DB_VERSION_V19: i64 = 19;

/// Sentinel „nevyplnené“ (doc 1019 §3: `-1` = žiadny príjemca / žiadna
/// kategória / koreň stromu).
pub const UNSET_ID: i64 = -1;

// ---------------------------------------------------------------------------
// DDL schémy v19 — písané DOSLOVNE z tabuliek doc 1019 §3 (clean-room D-104:
// `tables.sql` sme nečítali). ⚠ FIXTÚRA: mená primárnych kľúčov a presné
// SQL typy doc 1019 nešpecifikuje; `INTEGER PRIMARY KEY` je naša konvencia.
// ---------------------------------------------------------------------------

/// DDL všetkých tabuliek schémy v19 podľa doc 1019 §3. Vrátane tabuliek,
/// ktoré writer v tomto spike ešte neplní (STOCK/SHAREINFO/TRANSLINK/
/// CUSTOMFIELD/… — DDL-only, mapovanie §4 existuje, writer je ďalšia karta).
pub fn schema_ddl_v19() -> Vec<&'static str> {
    vec![
        // §3.1 Účty
        r"CREATE TABLE ACCOUNTLIST_V1 (
            ACCOUNTID INTEGER PRIMARY KEY,
            ACCOUNTNAME TEXT NOT NULL UNIQUE,
            ACCOUNTTYPE TEXT NOT NULL,
            ACCOUNTNUM TEXT,
            STATUS TEXT NOT NULL,
            NOTES TEXT,
            HELDAT TEXT,
            WEBSITE TEXT,
            CONTACTINFO TEXT,
            ACCESSINFO TEXT,
            INITIALBAL NUMERIC,
            INITIALDATE TEXT,
            FAVORITEACCT TEXT,
            CURRENCYID INTEGER NOT NULL,
            STATEMENTLOCKED INTEGER,
            STATEMENTDATE TEXT,
            MINIMUMBALANCE NUMERIC,
            CREDITLIMIT NUMERIC,
            INTERESTRATE NUMERIC,
            PAYMENTDUEDATE TEXT,
            MINIMUMPAYMENT NUMERIC
        )",
        // §3.2 Transakcie
        r"CREATE TABLE CHECKINGACCOUNT_V1 (
            TRANSID INTEGER PRIMARY KEY,
            ACCOUNTID INTEGER NOT NULL,
            TOACCOUNTID INTEGER NOT NULL,
            PAYEEID INTEGER NOT NULL,
            TRANSCODE TEXT NOT NULL,
            TRANSAMOUNT NUMERIC NOT NULL,
            TOTRANSAMOUNT NUMERIC NOT NULL,
            STATUS TEXT,
            TRANSACTIONNUMBER TEXT,
            NOTES TEXT,
            CATEGID INTEGER,
            TRANSDATE TEXT,
            LASTUPDATEDTIME TEXT,
            DELETEDTIME TEXT,
            FOLLOWUPID INTEGER,
            COLOR INTEGER
        )",
        // §3.3 Riadky rozdelenia
        r"CREATE TABLE SPLITTRANSACTIONS_V1 (
            SPLITTRANSID INTEGER PRIMARY KEY,
            TRANSID INTEGER NOT NULL,
            CATEGID INTEGER,
            SPLITTRANSAMOUNT NUMERIC,
            NOTES TEXT
        )",
        // §3.4 Príjemcovia
        r"CREATE TABLE PAYEE_V1 (
            PAYEEID INTEGER PRIMARY KEY,
            PAYEENAME TEXT NOT NULL UNIQUE,
            CATEGID INTEGER,
            NUMBER TEXT,
            WEBSITE TEXT,
            NOTES TEXT,
            ACTIVE INTEGER,
            PATTERN TEXT
        )",
        // §3.5 Kategórie (vnorené cez PARENTID; staršiu SUBCATEGORY_V1 pri
        // exporte v19 nevyrábame — exportujeme len vnorený tvar)
        r"CREATE TABLE CATEGORY_V1 (
            CATEGID INTEGER PRIMARY KEY,
            CATEGNAME TEXT NOT NULL UNIQUE,
            ACTIVE INTEGER,
            PARENTID INTEGER
        )",
        // §3.6 Tagy
        r"CREATE TABLE TAG_V1 (
            TAGID INTEGER PRIMARY KEY,
            TAGNAME TEXT NOT NULL UNIQUE,
            ACTIVE INTEGER
        )",
        r"CREATE TABLE TAGLINK_V1 (
            TAGLINKID INTEGER PRIMARY KEY,
            REFTYPE TEXT NOT NULL,
            REFID INTEGER NOT NULL,
            TAGID INTEGER NOT NULL
        )",
        // §3.7 Meny
        r"CREATE TABLE CURRENCYFORMATS_V1 (
            CURRENCYID INTEGER PRIMARY KEY,
            CURRENCYNAME TEXT NOT NULL,
            PFX_SYMBOL TEXT,
            SFX_SYMBOL TEXT,
            DECIMAL_POINT TEXT,
            GROUP_SEPARATOR TEXT,
            UNIT_NAME TEXT,
            CENT_NAME TEXT,
            SCALE INTEGER,
            BASECONVRATE NUMERIC,
            CURRENCY_SYMBOL TEXT NOT NULL UNIQUE,
            CURRENCY_TYPE TEXT NOT NULL
        )",
        r"CREATE TABLE CURRENCYHISTORY_V1 (
            CURRHISTID INTEGER PRIMARY KEY,
            CURRENCYID INTEGER NOT NULL,
            CURRDATE TEXT NOT NULL,
            CURRVALUE NUMERIC NOT NULL,
            CURRUPDTYPE INTEGER
        )",
        // §3.8 Informačná tabuľka. ⚠ FIXTÚRA: mená stĺpcov doc 1019 neuvádza
        // (§2/§3.8: „⚠ overiť presné kľúče“) — tvar kľúč/hodnota je náš.
        r"CREATE TABLE INFOTABLE_V1 (
            INFID INTEGER PRIMARY KEY,
            DATANAME TEXT NOT NULL UNIQUE,
            DATAVALUE TEXT
        )",
        // §3.9 Plánované transakcie + ich splity
        r"CREATE TABLE BILLSDEPOSITS_V1 (
            BDID INTEGER PRIMARY KEY,
            ACCOUNTID INTEGER NOT NULL,
            TOACCOUNTID INTEGER NOT NULL,
            PAYEEID INTEGER NOT NULL,
            TRANSCODE TEXT NOT NULL,
            TRANSAMOUNT NUMERIC NOT NULL,
            TOTRANSAMOUNT NUMERIC NOT NULL,
            STATUS TEXT,
            TRANSACTIONNUMBER TEXT,
            NOTES TEXT,
            CATEGID INTEGER,
            TRANSDATE TEXT,
            FOLLOWUPID INTEGER,
            REPEATS INTEGER,
            NEXTOCCURRENCEDATE TEXT,
            NUMOCCURRENCES INTEGER,
            COLOR INTEGER
        )",
        r"CREATE TABLE BUDGETSPLITTRANSACTIONS_V1 (
            SPLITTRANSID INTEGER PRIMARY KEY,
            TRANSID INTEGER NOT NULL,
            CATEGID INTEGER,
            SPLITTRANSAMOUNT NUMERIC,
            NOTES TEXT
        )",
        // §3.10 Rozpočty
        r"CREATE TABLE BUDGETYEAR_V1 (
            BUDGETYEARID INTEGER PRIMARY KEY,
            BUDGETYEARNAME TEXT NOT NULL UNIQUE
        )",
        r"CREATE TABLE BUDGETTABLE_V1 (
            BUDGETENTRYID INTEGER PRIMARY KEY,
            BUDGETYEARID INTEGER NOT NULL,
            CATEGID INTEGER,
            PERIOD TEXT NOT NULL,
            AMOUNT NUMERIC NOT NULL,
            NOTES TEXT,
            ACTIVE INTEGER
        )",
        // §3.11 Majetok
        r"CREATE TABLE ASSETS_V1 (
            ASSETID INTEGER PRIMARY KEY,
            STARTDATE TEXT NOT NULL,
            ASSETNAME TEXT NOT NULL,
            ASSETSTATUS TEXT NOT NULL,
            CURRENCYID INTEGER NOT NULL,
            VALUECHANGEMODE TEXT,
            VALUE NUMERIC NOT NULL,
            VALUECHANGE TEXT,
            NOTES TEXT,
            VALUECHANGERATE NUMERIC,
            ASSETTYPE TEXT
        )",
        // §3.12 Akcie (writer v tomto spike neplní — DDL-only)
        r"CREATE TABLE STOCK_V1 (
            STOCKID INTEGER PRIMARY KEY,
            HELDAT INTEGER NOT NULL,
            PURCHASEDATE TEXT NOT NULL,
            STOCKNAME TEXT,
            SYMBOL TEXT,
            NUMSHARES NUMERIC,
            PURCHASEPRICE NUMERIC,
            NOTES TEXT,
            CURRENTPRICE NUMERIC,
            VALUE NUMERIC,
            COMMISSION NUMERIC
        )",
        r"CREATE TABLE STOCKHISTORY_V1 (
            HISTID INTEGER PRIMARY KEY,
            SYMBOL TEXT NOT NULL,
            DATE TEXT NOT NULL,
            VALUE NUMERIC NOT NULL,
            UPDTYPE INTEGER
        )",
        r"CREATE TABLE SHAREINFO_V1 (
            SHAREINFOID INTEGER PRIMARY KEY,
            CHECKINGACCOUNTID INTEGER NOT NULL,
            SHARENUMBER NUMERIC,
            SHAREPRICE NUMERIC,
            SHARECOMMISSION NUMERIC,
            SHARELOT TEXT
        )",
        // §3.14 Prepojenia (writer DDL-only)
        r"CREATE TABLE TRANSLINK_V1 (
            TRANSLINKID INTEGER PRIMARY KEY,
            CHECKINGACCOUNTID INTEGER NOT NULL,
            LINKTYPE TEXT NOT NULL,
            LINKRECORDID INTEGER NOT NULL
        )",
        // §3.15 Vlastné polia — NEEXPORTUJÚ sa (licenčná brána, karta WI 226);
        // DDL vytvárame, tabuľky zostávajú prázdne, writer hlási varovanie.
        // ⚠ FIXTÚRA: `FIELDATADID` je DOSLOVNE z doc 1019 §3.15.
        r"CREATE TABLE CUSTOMFIELD_V1 (
            FIELDID INTEGER PRIMARY KEY,
            REFTYPE TEXT NOT NULL,
            DESCRIPTION TEXT NOT NULL,
            TYPE TEXT NOT NULL,
            PROPERTIES TEXT
        )",
        r"CREATE TABLE CUSTOMFIELDDATA_V1 (
            FIELDATADID INTEGER PRIMARY KEY,
            FIELDID INTEGER NOT NULL,
            REFID INTEGER NOT NULL,
            CONTENT TEXT
        )",
        // §3.16 Prílohy — DB záznamy áno, ZIP súborov nie → varovanie
        r"CREATE TABLE ATTACHMENT_V1 (
            ATTACHMENTID INTEGER PRIMARY KEY,
            REFTYPE TEXT NOT NULL,
            REFID INTEGER NOT NULL,
            DESCRIPTION TEXT,
            FILENAME TEXT NOT NULL
        )",
        // §3.17 Vlastné reporty — export ako neaktívny archív (ACTIVE=0)
        r"CREATE TABLE REPORT_V1 (
            REPORTID INTEGER PRIMARY KEY,
            REPORTNAME TEXT NOT NULL,
            GROUPNAME TEXT NOT NULL,
            ACTIVE INTEGER NOT NULL,
            SQLCONTENT TEXT,
            LUACONTENT TEXT,
            TEMPLATECONTENT TEXT,
            DESCRIPTION TEXT
        )",
    ]
}

// ---------------------------------------------------------------------------
// Menovité chyby (D-64: kódy sú mená, nie číselné fallbacky)
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum MmbExportError {
    /// Cieľový súbor už existuje — export **nikdy** neprepisuje cudzí súbor
    /// (doc 1019 §5). Menovitá chyba, nie prepísanie.
    TargetExists { path: String },
    /// `.emb` na zápise odmietame — šifrovaný export nerozhodol F19b spike
    /// (symetria so strážou `EncryptedNotSupported` vo WI 217).
    EncryptedOutputUnsupported { path: String },
    /// Miera meny mimo rozsahu, ktorý MMEX `SCALE` zvláda (doc 1019 §3.7:
    /// `SCALE` je násobok, 100 = 2 miesta). Mierka sa **nikdy** nedopĺňa
    /// ticho — bez nej nie je prevod definovaný (WI 222).
    MissingCurrencyScale { currency_id: i64 },
    /// Neznámy stav transakcie — mapujeme len našich 5 tokenov na skratky.
    UnknownTxnStatus { value: String },
    /// Neznámy TRANSCODE — MMEX pripúšťa len `Withdrawal|Deposit|Transfer`.
    UnknownTransCode { value: String },
    /// Dátum nezodpovedá `YYYY-MM-DD` ani `YYYY-MM-DDTHH:MM:SS` (doc 1019 §3).
    InvalidDate { value: String },
    /// I/O pri vytváraní súboru.
    Io { path: String, message: String },
    /// SQLite zlyhanie pri generovaní.
    Sqlite { path: String, message: String },
}

impl std::fmt::Display for MmbExportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TargetExists { path } => write!(
                f,
                "{path}: súbor už existuje — export nikdy neprepisuje existujúci súbor používateľa (doc 1019 §5); zvoľ nové meno (kniha + dátum)"
            ),
            Self::EncryptedOutputUnsupported { path } => write!(
                f,
                "{path}: .emb nevieme vygenerovať — šifrovaný export čaká na F19b spike (doc 1019 §1)"
            ),
            Self::MissingCurrencyScale { currency_id } => write!(
                f,
                "mena {currency_id}: bez mierky `scale` nie je prevod sumy definovaný — tichá predvoľba 2 je zakázaná (WI 222)"
            ),
            Self::UnknownTxnStatus { value } => write!(
                f,
                "stav transakcie '{value}' nepoznáme; mapujeme len unreconciled|reconciled|void|followup|duplicate na \"\"|R|V|F|D"
            ),
            Self::UnknownTransCode { value } => write!(
                f,
                "TRANSCODE '{value}' je mimo MMEX abecedy Withdrawal|Deposit|Transfer"
            ),
            Self::InvalidDate { value } => write!(
                f,
                "dátum '{value}' nie je YYYY-MM-DD ani YYYY-MM-DDTHH:MM:SS (doc 1019 §3)"
            ),
            Self::Io { path, message } => write!(f, "{path}: I/O chyba: {message}"),
            Self::Sqlite { path, message } => write!(f, "{path}: SQLite chyba: {message}"),
        }
    }
}

impl std::error::Error for MmbExportError {}

// ---------------------------------------------------------------------------
// Report exportu: každá strata presnosti > 0 a každé vynechanie ide do
// reportu, nikdy ticho (karta WI 226, doc 1019 §3).
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct MmbExportReport {
    /// Varovania, ktoré MUSÍ vidieť používateľ (prílohy bez ZIP, vlastné
    /// polia preskočené, nesúhlas súčtu splitov, reporty ako archív…).
    pub warnings: Vec<String>,
    /// Sumy, ktoré MMEX `numeric` (float) nevie vrátiť presne — každá
    /// položka je strata presnosti > 0 (analogia „každé zaokrúhlenie > 0
    /// do reportu“ z doc 1019 §3).
    pub precision_losses: Vec<String>,
}

/// Výsledok zápisu — cesty a počty, nie tichý OK.
#[derive(Debug)]
pub struct MmbExportOutcome {
    pub path: PathBuf,
    pub rows_written: BTreeMap<&'static str, usize>,
    pub report: MmbExportReport,
}

// ---------------------------------------------------------------------------
// Vstupný model (skeleton). Produkčný mapovač `fin_*` → tieto štruktúry
// rozhoduje až karta po spike; tu ich plnia syntetické testy.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ExportCurrency {
    pub id: i64,
    pub name: String,
    pub symbol: String,
    /// Mierka meny v desatinných miestach (doc 1019 §3.7: `SCALE` = násobok,
    /// 100 = 2 miesta). Uchovávame ako počet miest; MMEX `SCALE` zapisujeme
    /// ako `10^scale`. **Povinná** — žiadne tiché `2`.
    pub scale: u8,
    /// Fiat | Crypto
    pub currency_type: String,
}

#[derive(Debug, Clone)]
pub struct ExportAccount {
    pub id: i64,
    pub name: String,
    /// MMEX abeceda: Cash|Checking|Term|Investment|Credit Card|Loan|Asset|Shares
    pub account_type: String,
    /// Open | Closed
    pub status: String,
    pub currency_id: i64,
    /// minor units; mierka sa berie z meny účtu
    pub initial_bal_minor: i64,
    pub initial_date: Option<String>,
    pub favorite: bool,
    pub notes: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ExportSplit {
    pub id: i64,
    pub category_id: i64,
    /// minor units; môže byť záporné (opačný smer v rámci celku, doc 1019 §3.3)
    pub amount_minor: i64,
    pub notes: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ExportTxn {
    pub id: i64,
    pub account_id: i64,
    /// `None` = nevyplnené → sentinel `-1` (doc 1019 §3)
    pub to_account_id: Option<i64>,
    pub payee_id: Option<i64>,
    /// Withdrawal | Deposit | Transfer
    pub trans_code: String,
    /// minor units, kladná (doc 1019 §3.2)
    pub amount_minor: i64,
    pub to_amount_minor: i64,
    /// náš token: unreconciled|reconciled|void|followup|duplicate
    pub status: String,
    /// `None` pri splite → `-1` (doc 1019 §3.2)
    pub category_id: Option<i64>,
    pub date: String,
    /// neprázdne = kôš (D-09): export cez `DELETEDTIME`, nikdy hard delete
    pub deleted_time: Option<String>,
    pub notes: Option<String>,
    pub splits: Vec<ExportSplit>,
}

#[derive(Debug, Clone)]
pub struct ExportCategory {
    pub id: i64,
    pub name: String,
    pub active: bool,
    /// `None` = koreň → `PARENTID = -1`
    pub parent_id: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct ExportPayee {
    pub id: i64,
    pub name: String,
    pub active: bool,
    pub category_id: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct ExportTag {
    pub id: i64,
    pub name: String,
    pub active: bool,
}

#[derive(Debug, Clone)]
pub struct ExportTagLink {
    pub id: i64,
    /// ⚠ FIXTÚRA: presné reťazce REFTYPE v TAGLINK_V1 doc 1019 §3.6 neuvádza
    pub ref_type: String,
    pub ref_id: i64,
    pub tag_id: i64,
}

#[derive(Debug, Clone)]
pub struct ExportSchedule {
    pub id: i64,
    pub account_id: i64,
    pub to_account_id: Option<i64>,
    pub payee_id: Option<i64>,
    pub trans_code: String,
    pub amount_minor: i64,
    pub to_amount_minor: i64,
    pub status: String,
    pub category_id: Option<i64>,
    pub date: String,
    /// ⚠ FIXTÚRA: kódy opakovania doc 1019 §3.9 („⚠ overiť každý kód“)
    pub repeats: i64,
    pub next_occurrence_date: String,
    pub num_occurrences: i64,
}

#[derive(Debug, Clone)]
pub struct ExportBudgetPeriod {
    pub id: i64,
    /// "2026" ročný, "2026-03" mesačný (⚠ FIXTÚRA, doc 1019 §3.10)
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct ExportBudgetEntry {
    pub id: i64,
    pub period_id: i64,
    pub category_id: i64,
    /// None|Weekly|Bi-Weekly|Monthly|Bi-Monthly|Quarterly|Half-Yearly|Yearly|Daily
    pub period: String,
    /// minor units; znamienko: príjem kladný, výdavok záporný (⚠ FIXTÚRA)
    pub amount_minor: i64,
    pub active: bool,
}

#[derive(Debug, Clone)]
pub struct ExportAsset {
    pub id: i64,
    pub start_date: String,
    pub name: String,
    /// Open | Closed
    pub status: String,
    pub currency_id: i64,
    /// minor units
    pub value_minor: i64,
    pub asset_type: String,
}

#[derive(Debug, Clone)]
pub struct ExportReportRow {
    pub id: i64,
    pub name: String,
    pub group: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ExportAttachment {
    pub id: i64,
    pub ref_type: String,
    pub ref_id: i64,
    pub description: Option<String>,
    pub filename: String,
}

#[derive(Debug, Default)]
pub struct MmbExportData {
    pub book_name: String,
    pub base_currency_id: Option<i64>,
    pub currencies: Vec<ExportCurrency>,
    pub accounts: Vec<ExportAccount>,
    pub categories: Vec<ExportCategory>,
    pub payees: Vec<ExportPayee>,
    pub txns: Vec<ExportTxn>,
    pub tags: Vec<ExportTag>,
    pub tag_links: Vec<ExportTagLink>,
    pub schedules: Vec<ExportSchedule>,
    pub budget_periods: Vec<ExportBudgetPeriod>,
    pub budget_entries: Vec<ExportBudgetEntry>,
    pub assets: Vec<ExportAsset>,
    pub reports: Vec<ExportReportRow>,
    pub attachments: Vec<ExportAttachment>,
    /// true = kniha obsahuje vlastné polia (`fin_custom_field`/`fin_custom_value`)
    /// — neexportujeme (licenčná brána), writer hlási varovanie.
    pub has_custom_fields: bool,
}

// ---------------------------------------------------------------------------
// Prevod peňazí: i64 minor units → MMEX numeric (float). Mierka Z VSTUPNÝCH
// DÁT, nikdy tichá `2`. Export je presný desatinný posun; stratu presnosti
// `f64` detegujeme round-tripom a hlásime ju do reportu.
// ---------------------------------------------------------------------------

/// Presný desatinný text minor units pri mierke `scale` (bez floatu).
pub fn decimal_text(minor: i64, scale: u8) -> String {
    let digits = (minor as i128).unsigned_abs().to_string();
    let s = usize::from(scale);
    let text = if s == 0 {
        digits
    } else {
        let padded = format!("{digits:0>width$}", width = s + 1);
        let split = padded.len() - s;
        format!("{}.{}", &padded[..split], &padded[split..])
    };
    if minor < 0 {
        format!("-{text}")
    } else {
        text
    }
}

/// MMEX `SCALE` = násobok (doc 1019 §3.7: 100 = 2 miesta).
pub fn mmex_scale(scale: u8) -> i64 {
    10i64.pow(u32::from(scale))
}

/// minor → `f64` pre MMEX `numeric` + hlásenie straty presnosti.
/// Vracia `(hodnota, Option<strata>)`; strata je hlásená presne vtedy,
/// keď `f64` nevie desatinnú hodnotu vrátiť späť na `scale` miest.
pub fn mmex_amount(minor: i64, scale: u8) -> (f64, Option<String>) {
    let exact = decimal_text(minor, scale);
    let value: f64 = exact.parse().unwrap_or(f64::NAN);
    let back = format!("{value:.scale$}", scale = usize::from(scale));
    if back == exact || value.is_nan() {
        (value, None)
    } else {
        (
            value,
            Some(format!(
                "sumu {exact} nevie MMEX numeric (float) vrátiť presne; zápis ~{back}"
            )),
        )
    }
}

/// Náš token stavu → MMEX skratka (doc 1019 §3.2: `""`/`R`/`V`/`F`/`D`).
pub fn mmex_status(our: &str) -> Result<&'static str, MmbExportError> {
    match our {
        "unreconciled" => Ok(""),
        "reconciled" => Ok("R"),
        "void" => Ok("V"),
        "followup" => Ok("F"),
        "duplicate" => Ok("D"),
        other => Err(MmbExportError::UnknownTxnStatus {
            value: other.to_string(),
        }),
    }
}

/// Validácia dátumu podľa doc 1019 §3: `YYYY-MM-DD` alebo
/// `YYYY-MM-DDTHH:MM:SS`.
pub fn valid_mmex_date(s: &str) -> bool {
    let b = s.as_bytes();
    let digits = |r: &[u8]| r.len() == 2 && r.iter().all(u8::is_ascii_digit);
    let num = |i: usize| -> u32 {
        if !digits(&b[i..i + 2]) {
            return 99;
        }
        std::str::from_utf8(&b[i..i + 2])
            .ok()
            .and_then(|t| t.parse().ok())
            .unwrap_or(99)
    };
    let date_ok = b.len() >= 10
        && digits(&b[0..2])
        && digits(&b[2..4])
        && b[4] == b'-'
        && (1..=12).contains(&num(5))
        && b[7] == b'-'
        && (1..=31).contains(&num(8));
    if !date_ok {
        return false;
    }
    if b.len() == 10 {
        return true;
    }
    b.len() == 19
        && b[10] == b'T'
        && (0..=23).contains(&num(11))
        && b[13] == b':'
        && (0..=59).contains(&num(14))
        && b[16] == b':'
        && (0..=59).contains(&num(17))
}

/// Meno súboru podľa knihy + dátum (doc 1019 §5). Sanitizácia: odstráni
/// separátory a riadiace znaky, zkráti na 120 znakov.
pub fn mmb_file_name(book_name: &str, date: &str) -> String {
    let cleaned: String = book_name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let cleaned = cleaned.trim().trim_matches('.').trim();
    let cleaned = if cleaned.is_empty() { "book" } else { cleaned };
    let cleaned: String = cleaned.chars().take(120).collect();
    let date_tag = if valid_mmex_date(date) {
        date[..10].to_string()
    } else {
        "export".to_string()
    };
    format!("{cleaned}_{date_tag}.mmb")
}

// ---------------------------------------------------------------------------
// Writer: write-once generovanie .mmb
// ---------------------------------------------------------------------------

/// Vygeneruj `.mmb` (schéma v19) do `path`. **Write-once:** existujúci súbor
/// je menovitá chyba `TargetExists` — nikdy ho neprepíšeme (doc 1019 §5).
/// Pri zlyhaní uprostred odstránime nedokončený súbor, aby retry neblokoval.
pub fn write_mmb_v19(
    path: &Path,
    data: &MmbExportData,
) -> Result<MmbExportOutcome, MmbExportError> {
    let shown = path.display().to_string();

    // `.emb` nevyrábame — šifrovanie rozhoduje až F19b spike (stráž WI 217).
    if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("emb"))
    {
        return Err(MmbExportError::EncryptedOutputUnsupported { path: shown });
    }

    // Write-once: exkluzívne vytvorenie. `create_new` je atomické —
    // TOCTOU medzi test-and-set nemôže prepísať cudzí súbor.
    {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        match opts.open(path) {
            Ok(mut f) => {
                // prázdny súbor: SQLite ho pri otvorení bez schémy nepokladá
                // za DB; hlavičku napíše až naše pripojenie.
                let _ = f.flush();
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(MmbExportError::TargetExists { path: shown });
            }
            Err(e) => {
                return Err(MmbExportError::Io {
                    path: shown,
                    message: e.to_string(),
                })
            }
        }
    }

    match fill_mmb(path, data) {
        Ok(outcome) => Ok(outcome),
        Err(e) => {
            // nedokončený súbor nenechávame stáť — write-once by inak
            // zablokoval opravný pokus (a polovičný .mmb je horší ako žiadny)
            let _ = std::fs::remove_file(path);
            Err(e)
        }
    }
}

fn sqlite_err(path: &str, e: rusqlite::Error) -> MmbExportError {
    MmbExportError::Sqlite {
        path: path.to_string(),
        message: e.to_string(),
    }
}

fn fill_mmb(path: &Path, data: &MmbExportData) -> Result<MmbExportOutcome, MmbExportError> {
    let shown = path.display().to_string();
    let mut conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
    )
    .map_err(|e| sqlite_err(&shown, e))?;

    let mut report = MmbExportReport::default();
    let mut rows: BTreeMap<&'static str, usize> = BTreeMap::new();

    // Verzia: PRAGMA user_version aj INFOTABLE DATAVERSION (doc 1019 §2:
    // smerodajnosť ⚠ — píšeme OBOJE zhodne, aby nezhoda nemohla byť
    // prekvapením; rozhodnutie WI 217: smerodajný DATAVERSION).
    conn.pragma_update(None, "user_version", MMEX_DB_VERSION_V19)
        .map_err(|e| sqlite_err(&shown, e))?;

    let tx = conn.transaction().map_err(|e| sqlite_err(&shown, e))?;

    for ddl in schema_ddl_v19() {
        tx.execute(ddl, []).map_err(|e| sqlite_err(&shown, e))?;
    }

    // INFOTABLE_V1: DATAVERSION + BASECURRENCYID (kľúče ⚠ FIXTÚRA, doc 1019
    // §3.8 „⚠ overiť presné kľúče“).
    {
        let mut ins = tx
            .prepare("INSERT INTO INFOTABLE_V1 (DATANAME, DATAVALUE) VALUES (?1, ?2)")
            .map_err(|e| sqlite_err(&shown, e))?;
        ins.execute(rusqlite::params![
            "DATAVERSION",
            MMEX_DB_VERSION_V19.to_string()
        ])
        .map_err(|e| sqlite_err(&shown, e))?;
        let mut n_info = 1usize;
        if let Some(cid) = data.base_currency_id {
            ins.execute(rusqlite::params!["BASECURRENCYID", cid.to_string()])
                .map_err(|e| sqlite_err(&shown, e))?;
            n_info += 1;
        }
        rows.insert("INFOTABLE_V1", n_info);
    }

    // mapovanie currency_id → scale (povinná; tichá `2` je zakázaná, WI 222)
    let mut scales: BTreeMap<i64, u8> = BTreeMap::new();
    {
        let mut ins = tx
            .prepare(
                r"INSERT INTO CURRENCYFORMATS_V1 (CURRENCYID, CURRENCYNAME, DECIMAL_POINT,
                    GROUP_SEPARATOR, SCALE, BASECONVRATE, CURRENCY_SYMBOL, CURRENCY_TYPE)
                 VALUES (?1, ?2, '.', ',', ?3, 1, ?4, ?5)",
            )
            .map_err(|e| sqlite_err(&shown, e))?;
        for c in &data.currencies {
            scales.insert(c.id, c.scale);
            ins.execute(rusqlite::params![
                c.id,
                c.name,
                mmex_scale(c.scale),
                c.symbol,
                c.currency_type
            ])
            .map_err(|e| sqlite_err(&shown, e))?;
        }
        rows.insert("CURRENCYFORMATS_V1", data.currencies.len());
    }
    let scale_of = |cid: i64| -> Result<u8, MmbExportError> {
        scales
            .get(&cid)
            .copied()
            .ok_or(MmbExportError::MissingCurrencyScale { currency_id: cid })
    };
    let account_scale = |aid: i64| -> Result<u8, MmbExportError> {
        let acc = data
            .accounts
            .iter()
            .find(|a| a.id == aid)
            .ok_or(MmbExportError::MissingCurrencyScale { currency_id: aid })?;
        scale_of(acc.currency_id)
    };
    let note_loss = |loss: Option<String>, what: String, report: &mut MmbExportReport| {
        if let Some(l) = loss {
            report.precision_losses.push(format!("{what}: {l}"));
        }
    };

    // Účty (§3.1)
    {
        let mut ins = tx
            .prepare(
                r"INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS,
                    INITIALBAL, INITIALDATE, FAVORITEACCT, CURRENCYID, NOTES, STATEMENTLOCKED)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0)",
            )
            .map_err(|e| sqlite_err(&shown, e))?;
        for a in &data.accounts {
            let s = scale_of(a.currency_id)?;
            let (bal, loss) = mmex_amount(a.initial_bal_minor, s);
            note_loss(loss, format!("ACCOUNTLIST_V1#{} INITIALBAL", a.id), &mut report);
            ins.execute(rusqlite::params![
                a.id,
                a.name,
                a.account_type,
                a.status,
                bal,
                a.initial_date,
                // ⚠ FIXTÚRA: TRUE/FALSE text (doc 1019 §3.1)
                if a.favorite { "TRUE" } else { "FALSE" },
                a.currency_id,
                a.notes
            ])
            .map_err(|e| sqlite_err(&shown, e))?;
        }
        rows.insert("ACCOUNTLIST_V1", data.accounts.len());
    }

    // Kategórie (§3.5): koreň PARENTID=-1
    {
        let mut ins = tx
            .prepare("INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE, PARENTID) VALUES (?1, ?2, ?3, ?4)")
            .map_err(|e| sqlite_err(&shown, e))?;
        for c in &data.categories {
            ins.execute(rusqlite::params![
                c.id,
                c.name,
                i64::from(c.active),
                c.parent_id.unwrap_or(UNSET_ID)
            ])
            .map_err(|e| sqlite_err(&shown, e))?;
        }
        rows.insert("CATEGORY_V1", data.categories.len());
    }

    // Príjemcovia (§3.4)
    {
        let mut ins = tx
            .prepare("INSERT INTO PAYEE_V1 (PAYEEID, PAYEENAME, ACTIVE, CATEGID) VALUES (?1, ?2, ?3, ?4)")
            .map_err(|e| sqlite_err(&shown, e))?;
        for p in &data.payees {
            ins.execute(rusqlite::params![
                p.id,
                p.name,
                i64::from(p.active),
                p.category_id.unwrap_or(UNSET_ID)
            ])
            .map_err(|e| sqlite_err(&shown, e))?;
        }
        rows.insert("PAYEE_V1", data.payees.len());
    }

    // Transakcie (§3.2) + splity (§3.3)
    {
        let mut ins = tx
            .prepare(
                r"INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID,
                    TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, NOTES, CATEGID, TRANSDATE,
                    LASTUPDATEDTIME, DELETEDTIME, COLOR)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11, ?12, 0)",
            )
            .map_err(|e| sqlite_err(&shown, e))?;
        let mut ins_split = tx
            .prepare(
                r"INSERT INTO SPLITTRANSACTIONS_V1 (SPLITTRANSID, TRANSID, CATEGID, SPLITTRANSAMOUNT, NOTES)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )
            .map_err(|e| sqlite_err(&shown, e))?;
        let mut n_splits = 0usize;
        for t in &data.txns {
            if !valid_mmex_date(&t.date) {
                return Err(MmbExportError::InvalidDate { value: t.date.clone() });
            }
            if let Some(dt) = &t.deleted_time {
                if !valid_mmex_date(dt) {
                    return Err(MmbExportError::InvalidDate { value: dt.clone() });
                }
            }
            let code = match t.trans_code.as_str() {
                "Withdrawal" | "Deposit" | "Transfer" => t.trans_code.as_str(),
                other => {
                    return Err(MmbExportError::UnknownTransCode {
                        value: other.to_string(),
                    })
                }
            };
            let status = mmex_status(&t.status)?;
            let s = account_scale(t.account_id)?;
            let (amt, l1) = mmex_amount(t.amount_minor, s);
            note_loss(l1, format!("CHECKINGACCOUNT_V1#{} TRANSAMOUNT", t.id), &mut report);
            let (tamt, l2) = mmex_amount(t.to_amount_minor, s);
            note_loss(l2, format!("CHECKINGACCOUNT_V1#{} TOTRANSAMOUNT", t.id), &mut report);
            // sentinely §3: prevod → PAYEEID -1; split → CATEGID -1
            let payee = if code == "Transfer" { UNSET_ID } else { t.payee_id.unwrap_or(UNSET_ID) };
            let to_acc = if code == "Transfer" { t.to_account_id.unwrap_or(UNSET_ID) } else { UNSET_ID };
            let cat = if t.splits.is_empty() { t.category_id.unwrap_or(UNSET_ID) } else { UNSET_ID };
            ins.execute(rusqlite::params![
                t.id,
                t.account_id,
                to_acc,
                payee,
                code,
                amt,
                tamt,
                status,
                t.notes,
                cat,
                t.date,
                t.deleted_time
            ])
            .map_err(|e| sqlite_err(&shown, e))?;
            // súčet splitov = TRANSAMOUNT (doc 1019 §3.3: inak varovanie)
            if !t.splits.is_empty() {
                let sum: i64 = t.splits.iter().map(|sp| sp.amount_minor).sum();
                if sum != t.amount_minor {
                    report.warnings.push(format!(
                        "CHECKINGACCOUNT_V1#{}: súčet splitov {sum} != TRANSAMOUNT {} (doc 1019 §3.3)",
                        t.id, t.amount_minor
                    ));
                }
                for sp in &t.splits {
                    let (sa, l3) = mmex_amount(sp.amount_minor, s);
                    note_loss(l3, format!("SPLITTRANSACTIONS_V1#{}", sp.id), &mut report);
                    ins_split
                        .execute(rusqlite::params![sp.id, t.id, sp.category_id, sa, sp.notes])
                        .map_err(|e| sqlite_err(&shown, e))?;
                    n_splits += 1;
                }
            }
        }
        rows.insert("CHECKINGACCOUNT_V1", data.txns.len());
        rows.insert("SPLITTRANSACTIONS_V1", n_splits);
    }

    // Tagy (§3.6)
    {
        let mut ins = tx
            .prepare("INSERT INTO TAG_V1 (TAGID, TAGNAME, ACTIVE) VALUES (?1, ?2, ?3)")
            .map_err(|e| sqlite_err(&shown, e))?;
        for t in &data.tags {
            ins.execute(rusqlite::params![t.id, t.name, i64::from(t.active)])
                .map_err(|e| sqlite_err(&shown, e))?;
        }
        let mut insl = tx
            .prepare("INSERT INTO TAGLINK_V1 (TAGLINKID, REFTYPE, REFID, TAGID) VALUES (?1, ?2, ?3, ?4)")
            .map_err(|e| sqlite_err(&shown, e))?;
        for l in &data.tag_links {
            insl.execute(rusqlite::params![l.id, l.ref_type, l.ref_id, l.tag_id])
                .map_err(|e| sqlite_err(&shown, e))?;
        }
        rows.insert("TAG_V1", data.tags.len());
        rows.insert("TAGLINK_V1", data.tag_links.len());
    }

    // Plány (§3.9)
    {
        let mut ins = tx
            .prepare(
                r"INSERT INTO BILLSDEPOSITS_V1 (BDID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE,
                    TRANSAMOUNT, TOTRANSAMOUNT, STATUS, NOTES, CATEGID, TRANSDATE, REPEATS,
                    NEXTOCCURRENCEDATE, NUMOCCURRENCES, COLOR)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, ?9, ?10, ?11, ?12, ?13, 0)",
            )
            .map_err(|e| sqlite_err(&shown, e))?;
        for sc in &data.schedules {
            if !valid_mmex_date(&sc.date) || !valid_mmex_date(&sc.next_occurrence_date) {
                return Err(MmbExportError::InvalidDate {
                    value: sc.next_occurrence_date.clone(),
                });
            }
            let code = match sc.trans_code.as_str() {
                "Withdrawal" | "Deposit" | "Transfer" => sc.trans_code.as_str(),
                other => {
                    return Err(MmbExportError::UnknownTransCode {
                        value: other.to_string(),
                    })
                }
            };
            let status = mmex_status(&sc.status)?;
            let s = account_scale(sc.account_id)?;
            let (amt, l1) = mmex_amount(sc.amount_minor, s);
            note_loss(l1, format!("BILLSDEPOSITS_V1#{}", sc.id), &mut report);
            let (tamt, l2) = mmex_amount(sc.to_amount_minor, s);
            note_loss(l2, format!("BILLSDEPOSITS_V1#{} TOTRANSAMOUNT", sc.id), &mut report);
            ins.execute(rusqlite::params![
                sc.id,
                sc.account_id,
                sc.to_account_id.unwrap_or(UNSET_ID),
                if code == "Transfer" { UNSET_ID } else { sc.payee_id.unwrap_or(UNSET_ID) },
                code,
                amt,
                tamt,
                status,
                sc.category_id.unwrap_or(UNSET_ID),
                sc.date,
                sc.repeats,
                sc.next_occurrence_date,
                sc.num_occurrences
            ])
            .map_err(|e| sqlite_err(&shown, e))?;
        }
        rows.insert("BILLSDEPOSITS_V1", data.schedules.len());
    }

    // Rozpočty (§3.10)
    {
        let mut ins = tx
            .prepare("INSERT INTO BUDGETYEAR_V1 (BUDGETYEARID, BUDGETYEARNAME) VALUES (?1, ?2)")
            .map_err(|e| sqlite_err(&shown, e))?;
        for p in &data.budget_periods {
            ins.execute(rusqlite::params![p.id, p.name])
                .map_err(|e| sqlite_err(&shown, e))?;
        }
        let mut inse = tx
            .prepare("INSERT INTO BUDGETTABLE_V1 (BUDGETENTRYID, BUDGETYEARID, CATEGID, PERIOD, AMOUNT, ACTIVE) VALUES (?1, ?2, ?3, ?4, ?5, ?6)")
            .map_err(|e| sqlite_err(&shown, e))?;
        for e_ in &data.budget_entries {
            // rozpočet nemá mierku v našom modeli → berieme základnú menu
            // knihy; CHÝBA = menovitá chyba, nikdy tichá 2 (WI 222).
            let base = data
                .base_currency_id
                .ok_or(MmbExportError::MissingCurrencyScale { currency_id: 0 })?;
            let s = scale_of(base)?;
            let (amt, l) = mmex_amount(e_.amount_minor, s);
            note_loss(l, format!("BUDGETTABLE_V1#{}", e_.id), &mut report);
            inse.execute(rusqlite::params![
                e_.id,
                e_.period_id,
                e_.category_id,
                e_.period,
                amt,
                i64::from(e_.active)
            ])
            .map_err(|ex| sqlite_err(&shown, ex))?;
        }
        rows.insert("BUDGETYEAR_V1", data.budget_periods.len());
        rows.insert("BUDGETTABLE_V1", data.budget_entries.len());
    }

    // Majetok (§3.11)
    {
        let mut ins = tx
            .prepare(
                r"INSERT INTO ASSETS_V1 (ASSETID, STARTDATE, ASSETNAME, ASSETSTATUS, CURRENCYID,
                    VALUE, ASSETTYPE)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )
            .map_err(|e| sqlite_err(&shown, e))?;
        for a in &data.assets {
            if !valid_mmex_date(&a.start_date) {
                return Err(MmbExportError::InvalidDate {
                    value: a.start_date.clone(),
                });
            }
            let s = scale_of(a.currency_id)?;
            let (v, l) = mmex_amount(a.value_minor, s);
            note_loss(l, format!("ASSETS_V1#{}", a.id), &mut report);
            ins.execute(rusqlite::params![
                a.id,
                a.start_date,
                a.name,
                a.status,
                a.currency_id,
                v,
                a.asset_type
            ])
            .map_err(|e| sqlite_err(&shown, e))?;
        }
        rows.insert("ASSETS_V1", data.assets.len());
    }

    // Reporty (§3.17): VŽDY neaktívny archív — „nikdy nespúšťať“
    {
        let mut ins = tx
            .prepare("INSERT INTO REPORT_V1 (REPORTID, REPORTNAME, GROUPNAME, ACTIVE, DESCRIPTION) VALUES (?1, ?2, ?3, 0, ?4)")
            .map_err(|e| sqlite_err(&shown, e))?;
        for r in &data.reports {
            ins.execute(rusqlite::params![r.id, r.name, r.group, r.description])
                .map_err(|e| sqlite_err(&shown, e))?;
        }
        rows.insert("REPORT_V1", data.reports.len());
        if !data.reports.is_empty() {
            report.warnings.push(format!(
                "REPORT_V1: {} vlastných reportov exportovaných ako NEAKTÍVNY archív — v MMEX ich treba prerobiť (doc 1019 §3.17)",
                data.reports.len()
            ));
        }
    }

    // Prílohy (§3.16): DB záznamy hej, ZIP priečinka writer nedodáva →
    // export je neúplný a MUSÍ to hlásiť (karta WI 226), nie ticho preskočiť.
    {
        let mut ins = tx
            .prepare("INSERT INTO ATTACHMENT_V1 (ATTACHMENTID, REFTYPE, REFID, DESCRIPTION, FILENAME) VALUES (?1, ?2, ?3, ?4, ?5)")
            .map_err(|e| sqlite_err(&shown, e))?;
        for a in &data.attachments {
            ins.execute(rusqlite::params![
                a.id,
                a.ref_type,
                a.ref_id,
                a.description,
                a.filename
            ])
            .map_err(|e| sqlite_err(&shown, e))?;
        }
        rows.insert("ATTACHMENT_V1", data.attachments.len());
        if !data.attachments.is_empty() {
            report.warnings.push(format!(
                "ATTACHMENT_V1: {} záznamov príloh, ale ZIP priečinka súborov export neobsahuje — export je bez ZIP neúplný (doc 1019 §1/§3.16)",
                data.attachments.len()
            ));
        }
    }

    // Vlastné polia (§3.15): licenčná brána — nezapisujeme CUSTOMFIELD_V1 /
    // CUSTOMFIELDDATA_V1 (tabuľky existujú, prázdne), ale TIEŽ nie ticho.
    if data.has_custom_fields {
        report.warnings.push(
            "CUSTOMFIELD_V1/CUSTOMFIELDDATA_V1: kniha obsahuje vlastné polia, ktoré sa neexportujú (licenčná brána, rozhodnutie M2/owner) — export je zámerně neúplný".to_string(),
        );
    }

    tx.commit().map_err(|e| sqlite_err(&shown, e))?;

    // vlastná DB musí projť integrity_check (rovnaká latka ako čítačka WI 217)
    let check: String = conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .map_err(|e| sqlite_err(&shown, e))?;
    if check != "ok" {
        return Err(MmbExportError::Sqlite {
            path: shown,
            message: format!("integrity_check: {check}"),
        });
    }

    Ok(MmbExportOutcome {
        path: path.to_path_buf(),
        rows_written: rows,
        report,
    })
}

// ---------------------------------------------------------------------------
// Testy (syntetické dáta — žiadne MMEX fixtúry, WI 216 má 8 DOSLOVNÝCH
// slotov a 0 binárnych súborov; nič sme nefalšovali)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_path(tag: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let mut p = std::env::temp_dir();
        p.push(format!("wi226_{tag}_{pid}_{n}.mmb"));
        let _ = std::fs::remove_file(&p);
        p
    }

    fn synthetic() -> MmbExportData {
        MmbExportData {
            book_name: "MyHood kniha".into(),
            base_currency_id: Some(1),
            currencies: vec![
                ExportCurrency { id: 1, name: "Euro".into(), symbol: "EUR".into(), scale: 2, currency_type: "Fiat".into() },
                ExportCurrency { id: 2, name: "Yen".into(), symbol: "JPY".into(), scale: 0, currency_type: "Fiat".into() },
                ExportCurrency { id: 3, name: "Dinár BH".into(), symbol: "BHD".into(), scale: 3, currency_type: "Fiat".into() },
            ],
            accounts: vec![
                ExportAccount { id: 10, name: "Bežný".into(), account_type: "Checking".into(), status: "Open".into(), currency_id: 1, initial_bal_minor: 100_050, initial_date: Some("2026-01-01".into()), favorite: true, notes: None },
                ExportAccount { id: 11, name: "Mena".into(), account_type: "Cash".into(), status: "Open".into(), currency_id: 2, initial_bal_minor: 5_000, initial_date: None, favorite: false, notes: None },
            ],
            categories: vec![
                ExportCategory { id: 20, name: "Jedlo".into(), active: true, parent_id: None },
                ExportCategory { id: 21, name: "Restaurant".into(), active: true, parent_id: Some(20) },
            ],
            payees: vec![ExportPayee { id: 30, name: "Pekáreň".into(), active: true, category_id: Some(20) }],
            txns: vec![
                ExportTxn { id: 100, account_id: 10, to_account_id: None, payee_id: Some(30), trans_code: "Withdrawal".into(), amount_minor: 1_299, to_amount_minor: 1_299, status: "reconciled".into(), category_id: Some(21), date: "2026-02-03".into(), deleted_time: None, notes: None, splits: vec![] },
                ExportTxn { id: 101, account_id: 10, to_account_id: Some(11), payee_id: None, trans_code: "Transfer".into(), amount_minor: 10_000, to_amount_minor: 10_000, status: "unreconciled".into(), category_id: Some(20), date: "2026-02-04T10:30:00".into(), deleted_time: None, notes: None, splits: vec![] },
                ExportTxn { id: 102, account_id: 10, to_account_id: None, payee_id: Some(30), trans_code: "Withdrawal".into(), amount_minor: 3_000, to_amount_minor: 3_000, status: "void".into(), category_id: None, date: "2026-02-05".into(), deleted_time: Some("2026-02-06T12:00:00".into()), notes: None, splits: vec![
                    ExportSplit { id: 200, category_id: 20, amount_minor: 1_000, notes: None },
                    ExportSplit { id: 201, category_id: 21, amount_minor: 2_000, notes: None },
                ] },
            ],
            tags: vec![ExportTag { id: 40, name: "dane".into(), active: true }],
            tag_links: vec![ExportTagLink { id: 50, ref_type: "CHECKING".into(), ref_id: 100, tag_id: 40 }],
            schedules: vec![ExportSchedule { id: 60, account_id: 10, to_account_id: None, payee_id: Some(30), trans_code: "Withdrawal".into(), amount_minor: 4_900, to_amount_minor: 4_900, status: "unreconciled".into(), category_id: Some(20), date: "2026-03-01".into(), repeats: 3, next_occurrence_date: "2026-03-01".into(), num_occurrences: -1 }],
            budget_periods: vec![ExportBudgetPeriod { id: 70, name: "2026".into() }],
            budget_entries: vec![ExportBudgetEntry { id: 80, period_id: 70, category_id: 20, period: "Monthly".into(), amount_minor: -30_000, active: true }],
            assets: vec![ExportAsset { id: 90, start_date: "2025-05-01".into(), name: "Auto".into(), status: "Open".into(), currency_id: 1, value_minor: 1_500_000, asset_type: "Automobile".into() }],
            reports: vec![ExportReportRow { id: 95, name: "Mesačné".into(), group: "MyHood".into(), description: None }],
            attachments: vec![ExportAttachment { id: 96, ref_type: "Transaction".into(), ref_id: 100, description: None, filename: "uctenka.pdf".into() }],
            has_custom_fields: true,
        }
    }

    /// (c) výstup je platný SQLite: otvoriteľný WI 217 čítačkou (magic,
    /// READ_ONLY, integrity_check) s verziou v19 z oboch zdrojov.
    #[test]
    fn spike_output_is_valid_sqlite_v19_for_wi217_reader() {
        let path = temp_path("valid");
        let out = write_mmb_v19(&path, &synthetic()).expect("export prebehne");
        let mmb = crate::modules::finance_mmex::open_mmb_readonly(&path, 64 * 1024 * 1024)
            .expect("výstup otvorí čítačka WI 217");
        assert_eq!(mmb.probe.db_version, 19);
        assert_eq!(mmb.probe.user_version, 19);
        assert_eq!(mmb.probe.dataversion, Some(19));
        assert_eq!(
            mmb.probe.version_source,
            crate::modules::finance_mmex::VersionSource::Both
        );
        assert!(mmb.probe.warnings.is_empty());
        assert_eq!(mmb.account_ids().unwrap(), vec![10, 11]);
        assert!(out.rows_written.contains_key("CHECKINGACCOUNT_V1"));
        let _ = std::fs::remove_file(&path);
    }

    /// (c) write-once: NIKDY neprepíšeme existujúci súbor — menovitá chyba.
    #[test]
    fn write_once_never_overwrites_existing_file() {
        let path = temp_path("once");
        write_mmb_v19(&path, &synthetic()).expect("prvý export");
        let before = std::fs::read(&path).unwrap();
        let err = write_mmb_v19(&path, &synthetic()).expect_err("druhý musí zlyhať");
        assert!(
            matches!(err, MmbExportError::TargetExists { .. }),
            "menovitá chyba: {err}"
        );
        let after = std::fs::read(&path).unwrap();
        assert_eq!(before, after, "pôvodný súbor nesmie byť ani siahnutý");
        let _ = std::fs::remove_file(&path);
    }

    /// `.emb` na zápise = menovité odmietnutie (stráž WI 217 na druhej strane).
    #[test]
    fn refuses_to_write_emb() {
        let mut p = temp_path("emb");
        p.set_extension("emb");
        let err = write_mmb_v19(&p, &synthetic()).expect_err(".emb sa nevyrába");
        assert!(matches!(err, MmbExportError::EncryptedOutputUnsupported { .. }));
        assert!(!p.exists());
    }

    /// (c) hlavičky verzie: PRAGMA user_version = 19 a DATAVERSION = 19.
    #[test]
    fn version_headers_are_v19_in_both_sources() {
        let path = temp_path("ver");
        write_mmb_v19(&path, &synthetic()).expect("export");
        let conn = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let uv: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(uv, 19);
        let dv: String = conn
            .query_row(
                "SELECT DATAVALUE FROM INFOTABLE_V1 WHERE DATANAME='DATAVERSION'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(dv, "19");
        drop(conn);
        let _ = std::fs::remove_file(&path);
    }

    /// Mierka sa berie z dát: scale 0 (JPY) a scale 3 (BHD) — nikdy tichá 2.
    #[test]
    fn currency_scale_comes_from_data_never_silent_two() {
        assert_eq!(mmex_scale(0), 1);
        assert_eq!(mmex_scale(2), 100);
        assert_eq!(mmex_scale(3), 1000);
        assert_eq!(decimal_text(5_000, 0), "5000");
        assert_eq!(decimal_text(100_050, 2), "1000.50");
        assert_eq!(decimal_text(1_234, 3), "1.234");
        assert_eq!(decimal_text(-25, 2), "-0.25");
        let (v, loss) = mmex_amount(1_234, 3);
        assert_eq!(v, 1.234_f64);
        assert!(loss.is_none(), "presná hodnota nesmie hlásiť stratu");
    }

    /// Každá strata presnosti floatu ide do reportu, nikdy ticho.
    #[test]
    fn float_precision_loss_is_reported_not_silent() {
        // 1.23e15 pri mierke 2: f64 má pri 1e15 ulp 0.125 → .78 sa nevráti
        let (v, loss) = mmex_amount(123_456_789_012_345_678, 2);
        assert!(v.is_finite());
        let loss = loss.expect("strata presnosti musí byť nahlásená");
        assert!(loss.contains("numeric"), "report musí povedať, prečo: {loss}");
        // bežná hodnota v rozsahu presnosti f64 stratu nehlasí
        let (_, loss_ok) = mmex_amount(1_234_567_890, 2);
        assert!(loss_ok.is_none());
    }

    /// `STATUS` skratky doslovne ""/R/V/F/D; neznámy token = menovitá chyba.
    #[test]
    fn status_abbreviations_exact() {
        assert_eq!(mmex_status("unreconciled").unwrap(), "");
        assert_eq!(mmex_status("reconciled").unwrap(), "R");
        assert_eq!(mmex_status("void").unwrap(), "V");
        assert_eq!(mmex_status("followup").unwrap(), "F");
        assert_eq!(mmex_status("duplicate").unwrap(), "D");
        assert!(matches!(
            mmex_status("hotovo"),
            Err(MmbExportError::UnknownTxnStatus { .. })
        ));
    }

    /// Sentinely: prevod PAYEEID=-1, split CATEGID=-1, koreň PARENTID=-1.
    #[test]
    fn sentinels_minus_one_per_doc1019() {
        let path = temp_path("sent");
        write_mmb_v19(&path, &synthetic()).expect("export");
        let conn = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let (payee, to_acc): (i64, i64) = conn
            .query_row(
                "SELECT PAYEEID, TOACCOUNTID FROM CHECKINGACCOUNT_V1 WHERE TRANSID=101",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(payee, -1, "prevod: PAYEEID = -1");
        assert_eq!(to_acc, 11, "prevod: TOACCOUNTID = cieľový účet");
        let cat: i64 = conn
            .query_row(
                "SELECT CATEGID FROM CHECKINGACCOUNT_V1 WHERE TRANSID=102",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cat, -1, "split: CATEGID = -1");
        let n_splits: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM SPLITTRANSACTIONS_V1 WHERE TRANSID=102",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n_splits, 2);
        let parent: i64 = conn
            .query_row(
                "SELECT PARENTID FROM CATEGORY_V1 WHERE CATEGID=20",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(parent, -1, "koreň kategórie: PARENTID = -1");
        drop(conn);
        let _ = std::fs::remove_file(&path);
    }

    /// Koš (D-09): export cez DELETEDTIME, nikdy hard delete.
    #[test]
    fn trash_exported_via_deletedtime_never_hard_deleted() {
        let path = temp_path("trash");
        write_mmb_v19(&path, &synthetic()).expect("export");
        let conn = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let dt: Option<String> = conn
            .query_row(
                "SELECT DELETEDTIME FROM CHECKINGACCOUNT_V1 WHERE TRANSID=102",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(dt.as_deref(), Some("2026-02-06T12:00:00"));
        let n_live: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM CHECKINGACCOUNT_V1 WHERE DELETEDTIME IS NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n_live, 2, "žijúcich transakcií: 3 - 1 v koši");
        drop(conn);
        let _ = std::fs::remove_file(&path);
    }

    /// REPORT_V1: export ako neaktívny archív (ACTIVE=0), s varovaním.
    #[test]
    fn reports_exported_inactive_with_warning() {
        let path = temp_path("rep");
        let out = write_mmb_v19(&path, &synthetic()).expect("export");
        let conn = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let active: i64 = conn
            .query_row("SELECT ACTIVE FROM REPORT_V1 WHERE REPORTID=95", [], |r| r.get(0))
            .unwrap();
        assert_eq!(active, 0, "report sa exportuje ako neaktívny archív");
        drop(conn);
        assert!(out.report.warnings.iter().any(|w| w.contains("REPORT_V1")));
        let _ = std::fs::remove_file(&path);
    }

    /// Prílohy bez ZIP = varovanie (nikdy ticho); vlastné polia = varovanie.
    #[test]
    fn attachments_without_zip_and_custom_fields_warn() {
        let path = temp_path("att");
        let out = write_mmb_v19(&path, &synthetic()).expect("export");
        assert!(
            out.report.warnings.iter().any(|w| w.contains("ZIP")),
            "prílohy musia hlásiť neúplnosť"
        );
        assert!(
            out.report
                .warnings
                .iter()
                .any(|w| w.contains("CUSTOMFIELD")),
            "vlastné polia musia hlásiť vynechanie"
        );
        let conn = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let n_att: i64 = conn
            .query_row("SELECT COUNT(*) FROM ATTACHMENT_V1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n_att, 1, "DB záznamy príloh sa exportujú");
        let n_cf: i64 = conn
            .query_row("SELECT COUNT(*) FROM CUSTOMFIELD_V1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n_cf, 0, "vlastné polia sa neexportujú (licenčná brána)");
        drop(conn);
        let _ = std::fs::remove_file(&path);
    }

    /// Nesúhlas súčtu splitov → varovanie do reportu (doc 1019 §3.3).
    #[test]
    fn split_sum_mismatch_warns() {
        let mut data = synthetic();
        data.txns
            .iter_mut()
            .find(|t| t.id == 102)
            .unwrap()
            .splits
            .get_mut(1)
            .unwrap()
            .amount_minor = 1_500;
        let path = temp_path("split");
        let out = write_mmb_v19(&path, &data).expect("export");
        assert!(out.report.warnings.iter().any(|w| w.contains("súčet splitov")));
        let _ = std::fs::remove_file(&path);
    }

    /// Dátum mimo tvaru = menovitá chyba, nie tichý zápis.
    #[test]
    fn invalid_date_is_named_error() {
        let mut data = synthetic();
        data.txns[0].date = "3.2.2026".into();
        let path = temp_path("date");
        let err = write_mmb_v19(&path, &data).expect_err("špatný dátum musí padnúť");
        assert!(matches!(err, MmbExportError::InvalidDate { .. }));
        assert!(!path.exists(), "neúspešný pokus nenechá polovičný súbor");
    }

    /// Miera chýbajúca na mene účtu = menovitá chyba (WI 222: nikdy tichá 2).
    #[test]
    fn missing_currency_scale_is_named_error() {
        let mut data = synthetic();
        data.currencies.retain(|c| c.id != 1); // účet 10 ukazuje na nenahlásenú menu
        let path = temp_path("scale");
        let err = write_mmb_v19(&path, &data).expect_err("bez mierky nie je prevod definovaný");
        assert!(matches!(err, MmbExportError::MissingCurrencyScale { .. }));
        assert!(!path.exists());
    }

    /// Meno súboru podľa knihy + dátum (doc 1019 §5), sanitizované.
    #[test]
    fn file_name_follows_book_and_date() {
        assert_eq!(
            mmb_file_name("MyHood kniha", "2026-02-06"),
            "MyHood kniha_2026-02-06.mmb"
        );
        assert_eq!(
            mmb_file_name("../../evil/../x", "2026-02-06"),
            "_.._evil_.._x_2026-02-06.mmb"
        );
        assert_eq!(mmb_file_name("Kniha", "zle"), "Kniha_export.mmb");
    }
}
