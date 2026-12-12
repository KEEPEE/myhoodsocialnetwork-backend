//! **WI 252 (F19, D-64):** REST `GET /m/finance/books/{b}/export?format=…`
//! — export knihy do **CSV / QIF / OFX / XML / `.mmb`** cez existujúce
//! exportéry. Route je **čítacia**: do úložne sa nezapisuje nič (žiadny
//! `fin.op`, žiadny `INSERT`); jediný zápis, ktorý `.mmb` formát urobí, je
//! do dočasného súboru **mimo úložne** (writer WI 226 je write-once a píše
//! novovytvorenú SQLite databázu). Súbor sa prečíta do odpovede a odstráni
//! `Drop` — route na disku nenecháva odpad.
//!
//! # Prečo tento modul existuje
//! Exportéry WI 225 (CSV), WI 229 (QIF), WI 236 (OFX), WI 234 (XML) a
//! WI 226 (`.mmb` v19) sú na `main` **knižnice**: berú vstupné štruktúry
//! (`ExportTx`, `QifExportTx`, `OfxExportTx`, `XmlExportTx`,
//! `MmbExportData`) a vracajú text/biny. Nikto ich nenapojil na projekciu
//! knihy — chýbala jediná vrstva, **preklad riadkov z `fin_*` tabuliek na
//! vstup exportéra**. Tento modul je tá vrstva. Žiadna nová logika:
//! formátovanie mien, escaping, zoradenie, kladná `Suma` + `Typ` slovom
//! (WI 225 / WI 240), MMEX schéma v19 (WI 226 / D-104) a validáciu dátumov
//! robia exportéry samy; modul nič z toho neopakuje ani neprepisuje.
//!
//! # Formáty sú uzavretá množina
//! `csv | qif | ofx | xml | mmb | invoices` — každý z nich má hotový
//! generátor. `invoices` je **WI 271 (F20.4)**: CSV **faktúr**
//! (`finance_invoice_export`), nie ďalší formát transakcií. Žiadny ďalší
//! formát tu nie je a route nič nenahrádza. Neznámy (alebo chýbajúci)
//! `format` je menovitá 400 `export_format_unknown` a správa menuje to, čo
//! route reálne vie (D-64: kódy sú mená, nie číselné fallbacky) — preto
//! zoznam v správe rastie spolu s množinou, nie vedľa nej.
//!
//! # `invoices` je iná množina údajov, nie iný formát tej istej množiny
//! Prvých päť formátov exportuje **transakcie**. `invoices` exportuje
//! **doklady** (`fin_invoice`) a transakcie neobsahuje vôbec — účetník
//! dostane dva súbory, nie jeden zmiešaný, lebo zmiešať doklady a pohyby
//! do jednej tabuľky by znamenalo stĺpce, ktoré pre polovicu riadkov
//! nedávajú zmysel. Práva sú **tá istá matica** (`export` =
//! `require_manager`, rozhodnutie WI 252: export je správa knihy).
//!
//! Kôš je von aj tu (`trashed_on IS NULL`) — zhoda s existujúcim
//! rozhodnutím modulu, nie nová voľba. **Položky faktúry**
//! (`fin_invoice_item`) sa neexportujú: podkladom je doklad, jeden riadok
//! na doklad (hlavička generátora WI 271 to zdôvodňuje); vedome vynechané
//! a nahlásené, nie ticho stratené. `due_date` a `note` faktúry v stĺpcoch
//! tiež nie sú — karta WI 271 menuvala sedem stĺpcov a rozšírenie hlavičky
//! je zmena kontraktu, nie detail (WI 282 pridala aditívne `Uhradené` a
//! `Zostatok` vedome a nahlásene — pozri ďalšiu sekciu; `due_date`/`note`
//! v nej stále nie sú).
//!
//! # **WI 282 (F20.5):** `invoices` ukazuje aj skutočnú úhradu
//! Formát `invoices` od WI 282 nesie dve aditívne stĺpce navyše
//! (`Uhradené`, `Zostatok` — zdôvodnenie možnosti A v
//! `finance_invoice_export`). Ruta k nim prináša **jedinú vec**: čítanie
//! živých nôh `fin_payment_link` (V20, `trashed_on IS NULL` — unlink
//! zasiahne všetky riadky `link_id`, D-09) a ich sčítanie cez
//! `payment_pairing::sum_paid_minor` (i128 akumulátor, hlasný
//! `pairing_amount_overflow`). Nohy sa čítajú ako **jednotlivé riadky**,
//! nie ako SQL `SUM(...)`: sčítanie má jednu definíciu (doménu), SQL SUM
//! by bola druhá, tichá (D-35). `invoice_id` sa od WI 282 číta do
//! `InvoiceRow` ako **spojovací kľúč** nôh — stále nie je stĺpcom súboru.
//! Status sa nikam neukladá ani nedaruje do stĺpca: je to derivácia
//! (WI 262 bod 4, WI 270), tu ju nesú čísla.
//!
//! # Práva
//! `require_manager(…, "export")` = Vlastník + Správca; accountant / member /
//! reader dostanú 403 `not_manager`, nečlen 404 `book_not_found`. Existujúca
//! abeceda modulu (rovnaká ako `backup` / `backup_download` / `restore` a
//! WI 251 `import_preview`) — export je **správa knihy**, nie bežné čítanie:
//! vydáva celú knihu naraz v cudzom formáte. `book_not_found` je ten istý
//! kód ako na všetkých ostatných dátových cestách; `export_book_not_found`
//! by bol druhý názov tej istej pravdy a D-64 to nedovoľuje (rovnaké
//! rozhodnutie ako v WI 251).
//!
//! # Čo sa neexportuje (vedomé, nie tiché)
//! * **Kôš** (`trashed_on IS NOT NULL`, D-09): žiadny z piatich formátov
//!   kôš nepozná. `.mmb` má `DELETEDTIME`, ale mapovať kôš len v jednom
//!   formáte by znamenalo, že päť formátov vydáva rôznu množinu údajov.
//!   Mapovanie nechávame na samostatnú kartu.
//! * **Vlastné polia** (`fin_field_def` / `fin_field_value`): `.mmb`
//!   exportér neexportuje vlastné polia vôbec (licenčná brána, writer hlási
//!   varovanie) a textové exporty by vyžadovali mapovanie druhov poľa na
//!   stĺpce. `include_udf = false`; `has_custom_fields` sa len nahlási.
//! * **Prevody** (`transfer_to` / `L[…]` / `Transfer`): projekcia uchováva
//!   obe nohy ako dve samostatné `fin_transaction` a **neuchováva väzbu**
//!   medzi nimi, preto export nemôže prevod poznať. Nohy idú do súboru ako
//!   bežné položky so znamienkom. (Väzba je v logu `txn_transfer`, nie
//!   v projekcii — čítať log by bola nová logika, nie napojenie.)
//! * **Miera meny:** textové exportéry transakcií majú **jednu** mierku na
//!   súbor (`currency_scale` v nastavení). Používa sa miera **knihy**; kniha
//!   s účtom inej mierky sa v jednom súbore nedá vystihnúť. Sumy sa
//!   formátujú mierou knihy — zdokumentované obmedzenie napojenia, nie tichá
//!   domnienka. Formát `invoices` (WI 271) toto obmedzenie **nemá**: každý
//!   doklad nesie vlastnú menu a jeho miera sa číta z registra `fin_currency`
//!   per riadok; mena mimo registra varuje a suma ide v surových minor
//!   units (D-75 — mierka sa nedomýšľa na 2).
//! * **`Číslo` / `Number`:** projekcia nemá pole číslo transakcie; stĺpec
//!   zostáva prázdny (exportér prázdnu hodnotu berie ako platnú).
//! * **Plány, rozpočty, majetok, reporty, prílohy** (`.mmb`): projekcia
//!   ich nemá v tabuľkách (plány a rozpočty žijú v op-logu), preto sú v
//!   `.mmb` prázdne množiny. Exportér to berie — `rows_written` to ukáže.

use std::collections::BTreeMap;
use std::path::PathBuf;

use axum::body::Body;
use axum::extract::{Path as AxPath, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use rusqlite::{params, OptionalExtension, Row};
use serde::Deserialize;

use crate::api::ApiError;

use super::finance;
use super::finance_csv::DateFormat;
use super::finance_csv_export::{export_csv, ExportSettings, ExportTx};
use super::finance::payment_pairing::{sum_paid_minor, PairedLeg};
use super::finance_invoice_export::{export_invoices, ExportInvoice, InvoiceExportSettings};
use super::finance_xlsx_export::{export_xlsx, XLSX_CONTENT_TYPE};
use super::finance_mmex_export::{
    write_mmb_v19, ExportAccount, ExportCategory, ExportCurrency, ExportPayee, ExportSplit,
    ExportTag, ExportTagLink, ExportTxn, MmbExportData, UNSET_ID,
};
use super::finance_ofx_export::{export_ofx, OfxExportSettings, OfxExportTx};
use super::finance_qif_export::{export_qif, QifExportSettings, QifExportSplit, QifExportTx};
use super::finance_xml_export::{export_xml, XmlExportSettings, XmlExportTx};
use super::ModuleRouterState;

// ---------------------------------------------------------------------------
// formát (uzavretá množina) a menovité kódy
// ---------------------------------------------------------------------------

/// Formáty, ktoré táto route **reálne** vie: každý má hotový generátor
/// (WI 225/229/236/234/226 a WI 271 pre `invoices`). Nie je to dekoratívny
/// zoznam — formát bez generátora by znamenal tichú náhradu iným formátom.
/// Zoznam je **tento** array: správa `export_format_unknown` ho tlačí
/// priamo, takže sa nemôže rozísť s tým, čo route akceptuje.
pub const SUPPORTED_FORMATS: [&str; 7] = ["csv", "qif", "ofx", "xml", "mmb", "invoices", "xlsx"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
// **WI 534:** `pub(crate)` pre `finance_export_package` — balík volá ten
// istý `render`, aby súbor v ZIP-e bol **bajtovo identický** s priamym
// exportom tej istej množiny riadkov (round-trip AC6 karty 534).
pub(crate) enum ExportFormat {
    Csv,
    Qif,
    Ofx,
    Xml,
    Mmb,
    /// **WI 271 (F20.4):** CSV **faktúr** (hlavičková úroveň dokladov).
    Invoices,
    /// **WI 352:** XLSX — dva listy, transakcie aj faktúry. Nie tretí
    /// rozsah: každý list má rozsah a hlavičku svojho generátora.
    Xlsx,
}

impl ExportFormat {
    /// Menovité parsovanie bez normalizácie: `CSV` nie je `csv`. Rovnaká
    /// prísnosť ako zvyšok API — tokeny sú tokeny, nie voľný text.
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "csv" => Some(Self::Csv),
            "qif" => Some(Self::Qif),
            "ofx" => Some(Self::Ofx),
            "xml" => Some(Self::Xml),
            "mmb" => Some(Self::Mmb),
            "invoices" => Some(Self::Invoices),
            "xlsx" => Some(Self::Xlsx),
            _ => None,
        }
    }

    fn token(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Qif => "qif",
            Self::Ofx => "ofx",
            Self::Xml => "xml",
            Self::Mmb => "mmb",
            Self::Invoices => "invoices",
            Self::Xlsx => "xlsx",
        }
    }

    /// Prípona súboru je token formátu. Test `.mmb` kontroluje magic
    /// `SQLite format 3\0` — nie len príponu.
    ///
    /// `invoices` je výnimka a nie je omyl: súbor **je** CSV (generátor
    /// WI 271 produkuje RFC 4180 text), len obsahuje inú množinu údajov.
    /// Prípona `.invoices` by klientovi nahovárala neznámy formát, ktorý
    /// nedokáže otvoriť; `book-<id8>-invoices.csv` hovorí presne to, čo
    /// v ňom je. Token (`?format=invoices`) a prípona sa preto líšia —
    /// vedome a na jednom mieste.
    fn extension(self) -> &'static str {
        match self {
            Self::Invoices => "csv",
            _ => self.token(),
        }
    }

    /// `text/*` pre textové formáty, registrovaný typ pre SQLite súbor.
    /// QIF ani OFX nemajú registrovaný typ (OFX 1.x je SGML, nie XML),
    /// preto `text/plain` — `application/xml` by sľuboval niečo, čím
    /// výstup nie je. XLSX má registrovaný typ IANA (OOXML workbook).
    fn content_type(self) -> &'static str {
        match self {
            Self::Csv | Self::Invoices => "text/csv; charset=utf-8",
            Self::Qif | Self::Ofx => "text/plain; charset=utf-8",
            Self::Xml => "text/xml; charset=utf-8",
            Self::Mmb => "application/vnd.sqlite3",
            // WI 499: reťazec nie je literal tejto cesty — je to konštanta
            // generátora XLSX (WI 352), ktorú od WI 499 používa aj report
            // builder. Dva binárne výstupy toho istého kontajnera si nemôžu
            // deklarovať dva rôzne typy (D-37).
            Self::Xlsx => XLSX_CONTENT_TYPE,
        }
    }
}

/// Chýbajúci alebo neznámy `format` — 400 s menovitým kódom a zoznamom
/// toho, čo route vie (karta WI 252: „neznámy formát = menovitá 400“).
fn export_format_unknown(raw: Option<&str>) -> ApiError {
    let got = match raw {
        None => "parameter `format` chýba".to_string(),
        Some(v) => format!("format '{v}'"),
    };
    ApiError::coded(
        StatusCode::BAD_REQUEST,
        format!(
            "{got} nie je podporovaný formát; podporované: {}",
            SUPPORTED_FORMATS.join(", ")
        ),
        "export_format_unknown",
    )
}

/// Zlyhanie exportéra (nastavenie mimo rozsahu, I/O, SQLite pri generovaní
/// `.mmb`). Príčina je v správe exportéra — tá je súčasťou odpovede, klient
/// vie prečo, nielen že.
///
/// **WI 534:** `pub(crate)` — balík pre účtovníka zlyhanie generátora hlási
/// tým istým kódom a znením (jedna definícia chyby exportéra, D-37).
pub(crate) fn export_failed(detail: impl Into<String>) -> ApiError {
    ApiError::coded(
        StatusCode::INTERNAL_SERVER_ERROR,
        format!("export zlyhal: {}", detail.into()),
        "export_failed",
    )
}

/// Priamy rusqlite error z `prepare`/`query` cez `read_conn` — bez kódu,
/// lebo nejde o rozhodnutie modulu, ale o poruchu úložne (rovnaký pohľad
/// ako `finance::store_err`).
fn db_err(e: rusqlite::Error) -> ApiError {
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

// ---------------------------------------------------------------------------
// routa
// ---------------------------------------------------------------------------

pub fn router() -> Router<ModuleRouterState> {
    Router::new().route("/m/finance/books/{b}/export", get(export_book))
}

#[derive(Debug, Deserialize, Default)]
struct ExportQuery {
    /// Formát súboru; uzavretá množina [`SUPPORTED_FORMATS`]. Absencia nie
    /// je tichý východzí formát — je to tá istá chyba ako neznáma hodnota.
    format: Option<String>,
}

async fn export_book(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    AxPath(book_id): AxPath<String>,
    Query(q): Query<ExportQuery>,
) -> Result<Response, ApiError> {
    // (1) **Práva skôr než práca** (vzor WI 251): nečlen 404
    //     `book_not_found`, rola bez práva 403 `not_manager`. Zámok držíme
    //     len počas overovania.
    {
        let store = crate::api::lock(&st.store);
        let who = finance::caller(&store, &headers)?;
        finance::require_manager(&store, &book_id, &who.account, "export")?;
    }
    // (2) Formát: uzavretá množina, inak menovitá 400.
    let fmt = q
        .format
        .as_deref()
        .and_then(ExportFormat::parse)
        .ok_or_else(|| export_format_unknown(q.format.as_deref()))?;
    // (3) **Čítanie:** jediná práca s úložňou je SELECT. Zámok držíme len
    //     počas neho — generovanie súboru (a dočasný súbor `.mmb`) beží bez
    //     neho, aby dlhý export nestrákal ostatných čitateľov.
    let snapshot = {
        let store = crate::api::lock(&st.store);
        read_snapshot(store.read_conn(), &book_id)?
    };
    let body = render(fmt, &snapshot)?;
    tracing::info!(
        book_id = %book_id,
        format = fmt.token(),
        rows = snapshot.txns.len(),
        invoices = snapshot.invoices.len(),
        "export knihy vygenerovaný (WI 252 — čítacia cesta, do úložne sa nezapísalo nič)"
    );
    file_response(fmt, &book_id, body)
}

/// Meno súboru `book-<id8>-<format>.<ext>` (karta WI 252). `book_id` je
/// UUID overené bránou `require_member`, teda ASCII bez úvodzoviek ani
/// separátorov — hlavičku nemožno vystrihnúť ani podstrčiť.
fn file_response(fmt: ExportFormat, book_id: &str, body: Vec<u8>) -> Result<Response, ApiError> {
    let id8: String = book_id.chars().take(8).collect();
    let name = format!("book-{id8}-{}.{}", fmt.token(), fmt.extension());
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, fmt.content_type())
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{name}\""),
        )
        .body(Body::from(body))
        .map_err(|e| export_failed(format!("hlavička odpovede: {e}")))
}

// ---------------------------------------------------------------------------
// čítanie projekcie — LEN SELECT, žiadny INSERT, žiadny `fin.op`
// ---------------------------------------------------------------------------

const SQL_BOOK: &str = "SELECT name, currency, currency_scale, date_format \
                        FROM fin_book WHERE book_id = ?1";
// `currency_scale` sa nečíta: textové exportéry majú jednu mierku na súbor
// a tou je miera knihy (hlavička modulu — obmedzenie napojenia).
const SQL_ACCOUNTS: &str = "SELECT account_id, name, type, status, currency, \
                            initial_balance, initial_date, favorite \
                     FROM fin_account WHERE book_id = ?1 AND trashed_on IS NULL \
                     ORDER BY account_id";
const SQL_CATEGORIES: &str = "SELECT category_id, name, parent_id, trashed_on \
                       FROM fin_category WHERE book_id = ?1 ORDER BY category_id";
const SQL_PAYEES: &str = "SELECT payee_id, name, active FROM fin_payee \
                   WHERE book_id = ?1 ORDER BY payee_id";
const SQL_TAGS: &str = "SELECT tag_id, name, active FROM fin_tag \
                 WHERE book_id = ?1 ORDER BY tag_id";
const SQL_TXNS: &str = "SELECT tx_id, account_id, date, amount, category_id, payee_id, note, status \
                 FROM fin_transaction WHERE book_id = ?1 AND trashed_on IS NULL \
                 ORDER BY date, tx_id";
const SQL_SPLITS: &str = "SELECT tx_id, split_id, amount, category_id, note \
                   FROM fin_tx_split WHERE book_id = ?1 ORDER BY tx_id, seq";
const SQL_TAG_LINKS: &str = "SELECT tx_id, tag_id FROM fin_tx_tag WHERE book_id = ?1 \
                      ORDER BY tx_id, tag_id";
const SQL_CURRENCY: &str = "SELECT name, scale, kind FROM fin_currency WHERE code = ?1";
const SQL_HAS_FIELDS: &str = "SELECT EXISTS(SELECT 1 FROM fin_field_def WHERE book_id = ?1)";
/// **WI 271 (F20.4):** doklady, nie pohyby. Kôš je von (`trashed_on IS
/// NULL`) — zhoda s rozhodnutím modulu vyššie, žiadny formát kôš nepozná.
/// Zoradenie `date, invoice_id` je to isté kľúčové poradie, akým idú
/// transakcie, a generátor ho ešte zopakuje, takže výstup je deterministický
/// aj bez ohľadu na to, ako sa vektor poskladá. `invoice_id` sa od WI 282
/// číta: je to **spojovací kľúč** nôh `fin_payment_link`, stále nie stĺpec
/// súboru.
const SQL_INVOICES: &str = "SELECT invoice_id, kind, number, date, counterparty_id, currency, \
                     amount_minor, tax_minor FROM fin_invoice \
                     WHERE book_id = ?1 AND trashed_on IS NULL \
                     ORDER BY date, invoice_id";
/// **WI 282 (F20.5):** živé nohy (platba, faktúra) z `fin_payment_link`
/// (V20). `trashed_on IS NULL` — unlink prepíše `trashed_on` na všetkých
/// riadkoch `link_id` naraz (D-09), čiastočné úhrady a jedna platba na
/// viac faktúr sedia v trojsĺpcovom PK (decree #3365). Riadky idú
/// **jednotlivo**, nie ako SQL `SUM(...)`: sčítanie má jednu definíciu —
/// `payment_pairing::sum_paid_minor` (i128 akumulátor, hlasný
/// `pairing_amount_overflow`); SQL SUM by bola druhá, tichá (D-35).
const SQL_PAYMENT_LEGS: &str = "SELECT invoice_id, tx_id, link_id, amount_minor \
                         FROM fin_payment_link WHERE book_id = ?1 AND trashed_on IS NULL \
                         ORDER BY invoice_id, tx_id";
/// Miera meny podľa kódu (register). Globálna tabuľka (~155 riadkov, seed
/// migrácie V9), preto jeden `SELECT` bez parametra namiesto N lookupov.
const SQL_CURRENCY_SCALES: &str = "SELECT code, scale FROM fin_currency";

#[derive(Debug)]
struct CurrencyRow {
    code: String,
    name: String,
    scale: u8,
    kind: String,
}

#[derive(Debug)]
struct AccountRow {
    id: String,
    name: String,
    acct_type: String,
    status: String,
    currency: String,
    initial_balance: i64,
    initial_date: Option<String>,
    favorite: bool,
}

#[derive(Debug)]
struct CategoryRow {
    id: String,
    name: String,
    parent_id: Option<String>,
    active: bool,
}

#[derive(Debug)]
struct PayeeRow {
    id: String,
    name: String,
    active: bool,
}

#[derive(Debug)]
struct TagRow {
    id: String,
    name: String,
    active: bool,
}

#[derive(Debug)]
struct SplitRow {
    id: String,
    amount: i64,
    category_id: Option<String>,
    note: String,
}

#[derive(Debug)]
struct TxRow {
    id: String,
    account_id: String,
    year: i64,
    month: u32,
    day: u32,
    amount: i64,
    category_id: Option<String>,
    payee_id: Option<String>,
    note: String,
    status: String,
    splits: Vec<SplitRow>,
    tag_ids: Vec<String>,
}

/// **WI 271 (F20.4):** jeden riadok `fin_invoice` (hlavička dokladu).
/// `id` sa od WI 282 číta — je to **spojovací kľúč** živých nôh
/// (`payment_legs`), nie stĺpec súboru; stopa pôvodu pre chyby a
/// varovania sa skladá z poradia čítania (pozri [`invoice_rows`]).
#[derive(Debug)]
struct InvoiceRow {
    id: String,
    kind: String,
    number: String,
    year: i64,
    month: u32,
    day: u32,
    counterparty_id: Option<String>,
    currency: String,
    amount_minor: i64,
    tax_minor: Option<i64>,
}

/// Knižná projekcia v tvare, z ktorého skladáme vstup exportérov
/// transakcií aj generátor faktúr (WI 271). Vlastní dáta, preto zámok
/// úložne môže pustiť skôr, než sa začne generovať súbor.
///
/// **WI 534:** `pub(crate)` — mesačný balík pre účtovníka
/// (`finance_export_package`) číta tú istú projekciu a zúžuje ju
/// [`Snapshot::retain_month`], aby súbory v ZIP-ešli bajt po bajte s
/// priamym exportom.
#[derive(Debug)]
pub(crate) struct Snapshot {
    name: String,
    currency: String,
    scale: u8,
    date_format: DateFormat,
    currencies: Vec<CurrencyRow>,
    accounts: Vec<AccountRow>,
    categories: Vec<CategoryRow>,
    payees: Vec<PayeeRow>,
    tags: Vec<TagRow>,
    txns: Vec<TxRow>,
    /// Doklady `fin_invoice` bez koša — vstup formátu `invoices` (WI 271).
    invoices: Vec<InvoiceRow>,
    /// **WI 282:** `invoice_id →` živé nohy (platba, faktúra) z
    /// `fin_payment_link` (`trashed_on IS NULL`, D-09). Sčítáva ich
    /// `sum_paid_minor` v `invoice_rows` — tu sú len riadky, nie súčet.
    payment_legs: BTreeMap<String, Vec<PairedLeg>>,
    /// `code → scale` z registra `fin_currency`; miera **meny riadka**
    /// (WI 271), nie mierka súboru.
    currency_scales: BTreeMap<String, usize>,
    has_custom_fields: bool,
    /// `category_id` → `(meno, parent_id)`; menová cesta sa skladá až pri
    /// výstupe, exportér dostáva hotovú `Parent:Child`.
    category_index: BTreeMap<String, (String, Option<String>)>,
    payee_index: BTreeMap<String, String>,
    tag_index: BTreeMap<String, String>,
}

impl Snapshot {
    /// **WI 534:** zúži projekciu na jeden mesiac — transakcie aj doklady
    /// podľa ich **dátumu** (`date`), nie podľa created_at záznamu.
    /// Rozhodnutie karty 534: balík je účtovné obdobie, pohyb patrí
    /// obdobiu, v ktorú sa stal. Doklad so sentinelom `(0, 0, 0)`
    /// (neplatný dátum, defensive-vetva `read_snapshot`) do žiadneho
    /// mesiaca nevstúpi — generátor ho aj tak pomenuje, ak sa k nemu
    /// niekto dostane cez priamy export.
    pub(crate) fn retain_month(&mut self, year: i64, month: u32) {
        self.txns.retain(|t| t.year == year && t.month == month);
        self.invoices.retain(|i| i.year == year && i.month == month);
    }

    /// **WI 534:** počty pre log balíka — polia zostávajú súkromné,
    /// cudzí moduly ich len počítajú (žiadna nová verejná plocha bez
    /// potreby).
    pub(crate) fn counts(&self) -> (usize, usize) {
        (self.txns.len(), self.invoices.len())
    }

    /// `Parent:Child` menová cesta. Separator `:` je daný exportérom
    /// (`split_category` v CSV, `S<kategória>` v QIF) — knižný
    /// `category_separator` ním neprepíšeme, lebo by ho exportér nevedel
    /// prečítať. `path` v `fin_category` je cesta **id**, nie mien, preto
    /// sa menová cesta skladá z `parent_id` reťazca.
    fn category_path(&self, id: Option<&str>) -> String {
        let Some(start) = id else {
            return String::new();
        };
        let mut names: Vec<&str> = Vec::new();
        let mut cursor = start;
        // Hĺbkový strop: brána zakazuje cyklus v reťazci kategórií, ale
        // nekonečná slučka v read-only ceste by bola horšia chyba než
        // skrátená cesta — obrana je lacná.
        for _ in 0..16 {
            match self.category_index.get(cursor) {
                Some((name, parent)) => {
                    names.push(name.as_str());
                    match parent.as_deref() {
                        Some(next) => cursor = next,
                        None => break,
                    }
                }
                None => break,
            }
        }
        names.reverse();
        names.join(":")
    }

    fn payee_name(&self, id: Option<&str>) -> String {
        id.and_then(|k| self.payee_index.get(k))
            .cloned()
            .unwrap_or_default()
    }

    fn tag_names(&self, ids: &[String]) -> Vec<String> {
        ids.iter()
            .filter_map(|k| self.tag_index.get(k))
            .cloned()
            .collect()
    }
}

/// `YYYY-MM-DD` → `(rok, mesiac, deň)`. Projekcia obsahuje dátumy overené
/// bránou (`is_iso_date`), takže neplatný tvar je defensive-vetva; druhú
/// pravdu o platnosti kalendára tu nedávame — exportér si dátum overuje
/// sám a spätne vlastným parserom.
fn date_parts(s: &str) -> Option<(i64, u32, u32)> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let digits = |r: &[u8]| r.iter().all(u8::is_ascii_digit);
    if !(digits(&b[0..4]) && digits(&b[5..7]) && digits(&b[8..10])) {
        return None;
    }
    Some((
        s[0..4].parse().ok()?,
        s[5..7].parse().ok()?,
        s[8..10].parse().ok()?,
    ))
}

/// Knižný `date_format` → uzavretá trojica exportérov (zdieľaná s
/// importom). `DD/MM/YYYY` v trojici nie je (`Dmy` má pevne masku
/// `DD.MM.YYYY`); pre takú knihu volíme `YYYY-MM-DD`, teda masku, ktorú
/// vlastný parser exportéra prečíta presne tak, ako je mienená. Tichá
/// zámena dňa a mesiaca by bola horšia ako iná maska.
fn book_date_format(raw: &str) -> DateFormat {
    match raw {
        "DD.MM.YYYY" => DateFormat::Dmy,
        "MM/DD/YYYY" => DateFormat::Mdy,
        _ => DateFormat::Ymd,
    }
}

/// Jedno telo pre všetky `SELECT` s jedným viazaným parametrom (`book_id`).
fn query_all<T>(
    conn: &rusqlite::Connection,
    sql: &str,
    book_id: &str,
    map: fn(&Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>, ApiError> {
    let mut stmt = conn.prepare(sql).map_err(db_err)?;
    let out = stmt
        .query_map(params![book_id], map)
        .map_err(db_err)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(db_err)?;
    Ok(out)
}

/// Meny, ktoré kniha reálne používa (základná mena knihy + meny účtov),
/// prečítané z registra `fin_currency`. Kód mimo registra je hlasná chyba,
/// nie tichá domnienka o miere (D-135: mierka sa nedopĺňa ticho).
fn read_currencies(
    conn: &rusqlite::Connection,
    book_currency: &str,
    accounts: &[AccountRow],
) -> Result<Vec<CurrencyRow>, ApiError> {
    let mut codes: Vec<String> = vec![book_currency.to_string()];
    for a in accounts {
        if !codes.iter().any(|c| c == &a.currency) {
            codes.push(a.currency.clone());
        }
    }
    codes.sort();
    let mut out = Vec::with_capacity(codes.len());
    for code in codes {
        let row = conn
            .query_row(SQL_CURRENCY, params![code], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?))
            })
            .optional()
            .map_err(db_err)?;
        let (name, scale, kind) = row
            .ok_or_else(|| export_failed(format!("mena '{code}' nie je v registri fin_currency")))?;
        out.push(CurrencyRow {
            code,
            name,
            scale: scale as u8,
            kind,
        });
    }
    Ok(out)
}

/// Miera meny **podľa kódu** pre formát `invoices` (WI 271): register
/// `fin_currency` ako mapa. Register je globálna tabuľka (nie per-kniha),
/// preto SELECT bez parametra.
///
/// Na rozdiel od [`read_currencies`] tu **chýbajúca mena nie je chyba**:
/// `.mmb` píše meny do vlastnej tabuľky a bez miery by bol súbor chybný,
/// preto tam je kód mimo registra hlasná 500. Faktúra v mene mimo registra
/// je naproti toho **platný stav** — brána faktúry kontroluje tvar kódu
/// (`is_currency`), nie jeho existenciu v registri — a generátor z neho
/// robí varovanie a surové minor units. Prevod takého dokladu na 500 by
/// znamenal, že účetník nedostane celú knihu preto, že jeden doklad má
/// egzotickú menu (D-75: mierka sa nedomýšľa, ale doklad sa nestratí).
fn read_currency_scales(conn: &rusqlite::Connection) -> Result<BTreeMap<String, usize>, ApiError> {
    let mut stmt = conn.prepare(SQL_CURRENCY_SCALES).map_err(db_err)?;
    let rows = stmt
        .query_map(params![], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as usize)))
        .map_err(db_err)?;
    rows.collect::<Result<BTreeMap<_, _>, _>>().map_err(db_err)
}

/// Všetky SELECT-y exportu. **Nič tu nezapisuje** — žiadny `INSERT`,
/// žiadny `fin.op`, žiadny `execute`. Test WI 252 meria `COUNT(*)` nad
/// `fin_*` tabuľkami pred exportom a po ňom.
///
/// **WI 534:** `pub(crate)` — mesačný balík volá tú istú čítaciu vrstvu
/// (jediný parser projekcie, D-37) a mesiac zúži `retain_month`.
pub(crate) fn read_snapshot(conn: &rusqlite::Connection, book_id: &str) -> Result<Snapshot, ApiError> {
    let book = conn
        .query_row(SQL_BOOK, params![book_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
            ))
        })
        .optional()
        .map_err(db_err)?;
    // Kniha tu musí byť: `require_manager` overil členstvo a členstvo má iba
    // člen existujúcej knihy. Neexistujúca kniha je tá istá 404
    // `book_not_found` ako na ostatných dátových cestách modulu.
    let (name, currency, scale_raw, date_format) = match book {
        Some(v) => v,
        None => {
            return Err(ApiError::coded(
                StatusCode::NOT_FOUND,
                "kniha neexistuje",
                "book_not_found",
            ))
        }
    };

    let accounts = query_all(conn, SQL_ACCOUNTS, book_id, |r| {
        Ok(AccountRow {
            id: r.get(0)?,
            name: r.get(1)?,
            acct_type: r.get(2)?,
            status: r.get(3)?,
            currency: r.get(4)?,
            initial_balance: r.get(5)?,
            initial_date: r.get(6)?,
            favorite: r.get::<_, i64>(7)? != 0,
        })
    })?;

    let categories = query_all(conn, SQL_CATEGORIES, book_id, |r| {
        let trashed: Option<String> = r.get(3)?;
        Ok(CategoryRow {
            id: r.get(0)?,
            name: r.get(1)?,
            parent_id: r.get(2)?,
            active: trashed.is_none(),
        })
    })?;
    let payees = query_all(conn, SQL_PAYEES, book_id, |r| {
        Ok(PayeeRow {
            id: r.get(0)?,
            name: r.get(1)?,
            active: r.get::<_, i64>(2)? != 0,
        })
    })?;
    let tags = query_all(conn, SQL_TAGS, book_id, |r| {
        Ok(TagRow {
            id: r.get(0)?,
            name: r.get(1)?,
            active: r.get::<_, i64>(2)? != 0,
        })
    })?;

    let splits = query_all(conn, SQL_SPLITS, book_id, |r| {
        Ok((
            r.get::<_, String>(0)?,
            SplitRow {
                id: r.get(1)?,
                amount: r.get(2)?,
                category_id: r.get(3)?,
                note: r.get(4)?,
            },
        ))
    })?;
    let tag_links = query_all(conn, SQL_TAG_LINKS, book_id, |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    let raw_txns = query_all(conn, SQL_TXNS, book_id, |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, Option<String>>(5)?,
            r.get::<_, String>(6)?,
            r.get::<_, String>(7)?,
        ))
    })?;

    let mut split_index: BTreeMap<String, Vec<SplitRow>> = BTreeMap::new();
    for (tx_id, split) in splits {
        split_index.entry(tx_id).or_default().push(split);
    }
    let mut link_index: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (tx_id, tag_id) in tag_links {
        link_index.entry(tx_id).or_default().push(tag_id);
    }

    let mut txns: Vec<TxRow> = Vec::with_capacity(raw_txns.len());
    for (id, account_id, date, amount, category_id, payee_id, note, status) in raw_txns {
        let Some((year, month, day)) = date_parts(&date) else {
            continue;
        };
        let splits = split_index.remove(&id).unwrap_or_default();
        let tag_ids = link_index.remove(&id).unwrap_or_default();
        txns.push(TxRow {
            id,
            account_id,
            year,
            month,
            day,
            amount,
            category_id,
            payee_id,
            note,
            status,
            splits,
            tag_ids,
        });
    }

    let raw_invoices = query_all(conn, SQL_INVOICES, book_id, |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, i64>(6)?,
            r.get::<_, Option<i64>>(7)?,
        ))
    })?;
    let mut invoices: Vec<InvoiceRow> = Vec::with_capacity(raw_invoices.len());
    for (id, kind, number, date, counterparty_id, currency, amount_minor, tax_minor) in raw_invoices
    {
        // Neplatný dátum je defensive-vetva (brána ukladá len `is_iso_date`)
        // a tu sa **nerozhoduje ticho**: doklad ide do generátora so
        // sentinelom `(0, 0, 0)`, ktorý ho označí `invoice_export_bad_date`.
        // Pri transakciách route riadok so zlým dátumom vynechá — pri
        // dokladoch je tiché zmiznutie účtovného podkladu horšia chyba než
        // riadok, ktorý generátor odmietne a pomenuje.
        let (year, month, day) = date_parts(&date).unwrap_or((0, 0, 0));
        invoices.push(InvoiceRow {
            id,
            kind,
            number,
            year,
            month,
            day,
            counterparty_id,
            currency,
            amount_minor,
            tax_minor,
        });
    }

    // **WI 282:** nohy (platba, faktúra) — len živé (`trashed_on IS
    // NULL`, D-09). Grouping je `BTreeMap`, aby bol snapshot deterministický
    // aj bez ohľadu na poradie riadkov z indexu.
    let raw_legs = query_all(conn, SQL_PAYMENT_LEGS, book_id, |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, i64>(3)?,
        ))
    })?;
    let mut payment_legs: BTreeMap<String, Vec<PairedLeg>> = BTreeMap::new();
    for (invoice_id, tx_id, link_id, amount_minor) in raw_legs {
        payment_legs
            .entry(invoice_id)
            .or_default()
            .push(PairedLeg {
                tx_id,
                link_id,
                amount_minor,
            });
    }

    let currencies = read_currencies(conn, &currency, &accounts)?;
    let currency_scales = read_currency_scales(conn)?;
    let has_custom_fields: bool = conn
        .query_row(SQL_HAS_FIELDS, params![book_id], |r| r.get::<_, i64>(0))
        .map_err(db_err)?
        != 0;

    let category_index: BTreeMap<String, (String, Option<String>)> = categories
        .iter()
        .map(|c| (c.id.clone(), (c.name.clone(), c.parent_id.clone())))
        .collect();
    let payee_index: BTreeMap<String, String> = payees
        .iter()
        .map(|p| (p.id.clone(), p.name.clone()))
        .collect();
    let tag_index: BTreeMap<String, String> = tags
        .iter()
        .map(|t| (t.id.clone(), t.name.clone()))
        .collect();

    Ok(Snapshot {
        name,
        currency,
        scale: scale_raw as u8,
        date_format: book_date_format(&date_format),
        currencies,
        accounts,
        categories,
        payees,
        tags,
        txns,
        invoices,
        payment_legs,
        currency_scales,
        has_custom_fields,
        category_index,
        payee_index,
        tag_index,
    })
}

// ---------------------------------------------------------------------------
// generovanie: napojenie na exportéry (žiadna nová logika)
// ---------------------------------------------------------------------------

/// `source_id` je stopa pôvodu, nie stĺpec súboru (hlavička WI 225):
/// riadky dostávajú 1..=n v poradí čítania a čiary rozdelenia jednej
/// transakcie ho zdieľajú.
fn source_ids(snap: &Snapshot) -> BTreeMap<String, i64> {
    snap.txns
        .iter()
        .enumerate()
        .map(|(i, t)| (t.id.clone(), i as i64 + 1))
        .collect()
}

/// **WI 534:** `pub(crate)` — balík pre účtovníka volá ten istý generátor
/// (`Csv`, `Invoices`, `Xlsx`), aby obsah ZIP-e bol bajtovo identický s
/// priamym exportom; hybridné sumy (#5748) tak majú jediné miesto.
pub(crate) fn render(fmt: ExportFormat, snap: &Snapshot) -> Result<Vec<u8>, ApiError> {
    match fmt {
        ExportFormat::Csv => {
            let settings = ExportSettings {
                currency_scale: snap.scale as usize,
                date_format: snap.date_format,
                // `Tagy` sú v knihe — export ich vydá. Vlastné polia nie
                // (hlavička modulu: licenčná brána exportéra).
                include_tags: true,
                include_udf: false,
                ..Default::default()
            };
            let report = export_csv(&csv_rows(snap), &settings)
                .map_err(|e| export_failed(e.to_string()))?;
            Ok(report.csv.into_bytes())
        }
        ExportFormat::Qif => {
            let settings = QifExportSettings {
                currency_scale: snap.scale as usize,
                date_format: snap.date_format,
                ..Default::default()
            };
            let report = export_qif(&qif_rows(snap), &settings)
                .map_err(|e| export_failed(e.to_string()))?;
            Ok(report.qif.into_bytes())
        }
        ExportFormat::Ofx => {
            let settings = OfxExportSettings {
                currency_scale: snap.scale as usize,
                currency: snap.currency.clone(),
                ..Default::default()
            };
            let report = export_ofx(&ofx_rows(snap), &settings)
                .map_err(|e| export_failed(e.to_string()))?;
            Ok(report.ofx.into_bytes())
        }
        ExportFormat::Xml => {
            // `sheet_name` ostáva východzí `Sheet1`: meno knihy môže
            // obsahovať znak, ktorý exportér odmieta (`nesmie byť
            // viacriadkový`) a jeho prečistenie by bola nová logika.
            let settings = XmlExportSettings {
                currency_scale: snap.scale as usize,
                date_format: snap.date_format,
                ..Default::default()
            };
            let report = export_xml(&xml_rows(snap), &settings)
                .map_err(|e| export_failed(e.to_string()))?;
            Ok(report.xml.into_bytes())
        }
        ExportFormat::Mmb => render_mmb(snap),
        // **WI 271 (F20.4):** doklady, nie pohyby. Nastavenie je rovnaké
        // ako CSV transakcií (oddeľovač, bodka, maska knihy) plus mapa mier
        // z registra — generátor si mierku berie per riadok, tu sa len
        // podáva register. Žiadna ďalšia logika: preklad riadkov je
        // `invoice_rows`, zvyšok vie generátor.
        ExportFormat::Invoices => {
            let settings = InvoiceExportSettings {
                date_format: snap.date_format,
                currency_scales: snap.currency_scales.clone(),
                ..Default::default()
            };
            let report = export_invoices(&invoice_rows(snap)?, &settings)
                .map_err(|e| export_failed(e.to_string()))?;
            Ok(report.csv.into_bytes())
        }
        // **WI 352:** XLSX **transakcií a faktúr** — dva listy workbooku,
        // každý s rozsahom a hlavičkou svojho generátora. Nastavenia sú
        // zhodné s vetvou `csv` (transakcie) a `invoices` (faktúry): XLSX
        // nemienia výber ani stĺpce, len typ bunky. `invoice_rows` sa
        // počítá znova, nie sa zdieľa s vetvou `invoices` — táto vetva beží
        // sama o sebe a dedenie by viazalo dve formátové vetvy na seba.
        //
        // Chyba nastavenia (napr. mierka knihy mimo `MAX_CURRENCY_SCALE`)
        // prichádza z `export_xlsx` ako ten istý `ExportError` ako z
        // `export_csv` a mapuje sa tou istou cestou → rovnaký status,
        // rovnaký kód, rovnaká správa. `snap.scale` sa sem dostáva z knihy
        // a register mien povoľuje 0..=8, takže tento prípad nie je
        // teoretický.
        ExportFormat::Xlsx => {
            let tx_settings = ExportSettings {
                currency_scale: snap.scale as usize,
                date_format: snap.date_format,
                include_tags: true,
                include_udf: false,
                ..Default::default()
            };
            let invoice_settings = InvoiceExportSettings {
                date_format: snap.date_format,
                currency_scales: snap.currency_scales.clone(),
                ..Default::default()
            };
            let bytes = export_xlsx(
                &csv_rows(snap),
                &tx_settings,
                &invoice_rows(snap)?,
                &invoice_settings,
            )
            .map_err(|e| export_failed(e.to_string()))?;
            Ok(bytes)
        }
    }
}

/// Faktúry na vstup generátora (WI 271). `source_id` je stopa pôvodu
/// 1..=n v poradí čítania — a poradie čítania je `date, invoice_id`, teda
/// to isté, čo zoradenie generátora.
///
/// `Protistrana` je **meno** z `fin_payee`, nie UUID (rovnaké rozhodnutie
/// ako detail faktúry na REST ceste: účetník potrebuje meno). Index
/// `payee_index` číta príjemcov **bez filtra koša**, takže meno dokladu sa
/// neztratí ani keď bola protistrana vyhodená — koš dokladu (`trashed_on`
/// na `fin_invoice`) sa rieši v `SQL_INVOICES`, koš príjemca nie.
///
/// **WI 282:** `paid_minor` je súčet magnitúd živých nôh dokladu —
/// počítá ho `payment_pairing::sum_paid_minor` (i128 akumulátor).
/// Prekročenie i64 je hlasné: export padne na `export_failed` so
/// správou `pairing_amount_overflow`, nikdy sa nesekne potichu (D-35).
/// Faktúra bez nôh má `paid_minor = 0` — fakt, nie absencia.
fn invoice_rows(snap: &Snapshot) -> Result<Vec<ExportInvoice>, ApiError> {
    let mut out = Vec::with_capacity(snap.invoices.len());
    for (i, inv) in snap.invoices.iter().enumerate() {
        let empty: Vec<PairedLeg> = Vec::new();
        let legs = snap.payment_legs.get(&inv.id).unwrap_or(&empty);
        let paid_minor = sum_paid_minor(legs)
            .map_err(|e| export_failed(format!("{}: {}", e.code, e.message)))?;
        out.push(ExportInvoice {
            source_id: i as i64 + 1,
            year: inv.year,
            month: inv.month,
            day: inv.day,
            kind: inv.kind.clone(),
            number: inv.number.clone(),
            counterparty: snap.payee_name(inv.counterparty_id.as_deref()),
            currency: inv.currency.clone(),
            tax_minor: inv.tax_minor,
            amount_minor: inv.amount_minor,
            paid_minor,
        });
    }
    Ok(out)
}

fn csv_rows(snap: &Snapshot) -> Vec<ExportTx> {
    let ids = source_ids(snap);
    let mut out: Vec<ExportTx> = Vec::with_capacity(snap.txns.len());
    for t in &snap.txns {
        let source_id = ids[&t.id];
        let base = ExportTx {
            source_id,
            year: t.year,
            month: t.month,
            day: t.day,
            payee: snap.payee_name(t.payee_id.as_deref()),
            // projekcia neuchováva väzbu prevodu → `transfer_to` nevieme
            transfer_to: None,
            amount_i64: t.amount,
            category_path: snap.category_path(t.category_id.as_deref()),
            notes: t.note.clone(),
            number: String::new(),
            tags: snap.tag_names(&t.tag_ids),
            udf: Vec::new(),
        };
        if t.splits.is_empty() {
            out.push(base);
        } else {
            // Rozdelená transakcia: exportér očakáva N riadkov so
            // **zhodným** `source_id` (hlavička WI 225). Súčet čiar je
            // suma transakcie, preto sa parent riadok neopakuje.
            for s in &t.splits {
                out.push(ExportTx {
                    category_path: snap.category_path(s.category_id.as_deref()),
                    notes: s.note.clone(),
                    amount_i64: s.amount,
                    ..base.clone()
                });
            }
        }
    }
    out
}

fn qif_rows(snap: &Snapshot) -> Vec<QifExportTx> {
    let ids = source_ids(snap);
    snap.txns
        .iter()
        .map(|t| QifExportTx {
            source_id: ids[&t.id],
            year: t.year,
            month: t.month,
            day: t.day,
            amount_i64: t.amount,
            payee: snap.payee_name(t.payee_id.as_deref()),
            memo: t.note.clone(),
            number: String::new(),
            // `None` = bez kategórie; exportér to líši od `Some("")`,
            // ktoré by bola kategória, ktorú QIF nevie vyjadriť.
            category_path: t
                .category_id
                .as_deref()
                .map(|id| snap.category_path(Some(id))),
            transfer_to: None,
            splits: t
                .splits
                .iter()
                .map(|s| QifExportSplit {
                    category_path: snap.category_path(s.category_id.as_deref()),
                    amount_i64: s.amount,
                })
                .collect(),
        })
        .collect()
}

fn ofx_rows(snap: &Snapshot) -> Vec<OfxExportTx> {
    let ids = source_ids(snap);
    snap.txns
        .iter()
        .map(|t| {
            let payee = snap.payee_name(t.payee_id.as_deref());
            OfxExportTx {
                source_id: ids[&t.id],
                year: t.year,
                month: t.month,
                day: t.day,
                amount_i64: t.amount,
                // `NAME` je popis položky: kniha má meno príjemcu, inak
                // poznámku. Nič sa nevymýšľa — berie sa to, čo v knihe je.
                name: if payee.is_empty() {
                    t.note.clone()
                } else {
                    payee
                },
                memo: t.note.clone(),
            }
        })
        .collect()
}

fn xml_rows(snap: &Snapshot) -> Vec<XmlExportTx> {
    let ids = source_ids(snap);
    snap.txns
        .iter()
        .map(|t| XmlExportTx {
            source_id: ids[&t.id],
            year: t.year,
            month: t.month,
            day: t.day,
            amount_i64: t.amount,
            payee: snap.payee_name(t.payee_id.as_deref()),
            category_path: snap.category_path(t.category_id.as_deref()),
            memo: t.note.clone(),
            number: String::new(),
        })
        .collect()
}

/// `.mmb` sa píše do **novovytvoreného** súboru mimo úložne (writer WI 226
/// je write-once: `create_new`, existujúci súbor je menovitá `TargetExists`).
/// `Drop` odstráni súbor aj pri panike, teda route nezanecháva odpady.
struct TempMmb {
    path: PathBuf,
}

impl TempMmb {
    fn new() -> Self {
        Self {
            path: std::env::temp_dir().join(format!("myhsn-export-{}.mmb", finance::uuid_v4())),
        }
    }
}

impl Drop for TempMmb {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn render_mmb(snap: &Snapshot) -> Result<Vec<u8>, ApiError> {
    let data = mmb_data(snap)?;
    let tmp = TempMmb::new();
    write_mmb_v19(&tmp.path, &data).map_err(|e| export_failed(e.to_string()))?;
    std::fs::read(&tmp.path).map_err(|e| export_failed(format!("čítanie súboru: {e}")))
}

/// Deterministické i64 ID pre `.mmb`: UUID zoradené lexikograficky dostáva
/// 1..=n. MMEX `*ID` sú celé čísla, naša projekcia má UUID — mapovanie
/// vzniká na čas exportu a **nikam sa neukladá** (`.mmb` je odvoditeľný
/// výstup, zdroj pravdy je log `fin.op`).
fn id_map<'a, I: Iterator<Item = &'a str>>(keys: I) -> BTreeMap<String, i64> {
    let mut sorted: Vec<String> = keys.map(str::to_string).collect();
    sorted.sort();
    sorted
        .into_iter()
        .enumerate()
        .map(|(i, k)| (k, i as i64 + 1))
        .collect()
}

/// Náš typ účtu → slovník MMEX stĺpca ACCOUNTTYPE v tabuľke účtov (doc 1019
/// §3.1). `Shares` je starý akciový typ, ktorý naša abeceda nemá; opačný
/// smer mapuje `finance_mmex_map::account_type_name`. Neznámy typ je hlasná
/// chyba — tichý predvolený typ by bol nová pravda o knihe (D-64).
fn mmex_account_type(our: &str) -> Result<&'static str, ApiError> {
    match our {
        "cash" => Ok("Cash"),
        "checking" => Ok("Checking"),
        "credit_card" => Ok("Credit Card"),
        "loan" => Ok("Loan"),
        "term_deposit" => Ok("Term"),
        "investment" => Ok("Investment"),
        "asset" => Ok("Asset"),
        other => Err(export_failed(format!(
            "typ účtu '{other}' nie je v abecede uzla ani v slovníku doc 1019 §3.1"
        ))),
    }
}

fn mmex_account_status(our: &str) -> Result<&'static str, ApiError> {
    match our {
        "open" => Ok("Open"),
        "closed" => Ok("Closed"),
        other => Err(export_failed(format!(
            "stav účtu '{other}' nie je open|closed — stĺpec STATUS v tabuľke účtov má len Open|Closed"
        ))),
    }
}

fn mmb_data(snap: &Snapshot) -> Result<MmbExportData, ApiError> {
    let acc_ids = id_map(snap.accounts.iter().map(|a| a.id.as_str()));
    let cat_ids = id_map(snap.categories.iter().map(|c| c.id.as_str()));
    let pay_ids = id_map(snap.payees.iter().map(|p| p.id.as_str()));
    let tag_ids = id_map(snap.tags.iter().map(|t| t.id.as_str()));
    let tx_ids = id_map(snap.txns.iter().map(|t| t.id.as_str()));
    // `SPLITTRANSID` odvodzujeme od nášho `split_id` (nie od počítadla),
    // aby `.mmb` nevytváral vlastné identity — id mapy žijú len počas exportu.
    let split_ids = id_map(
        snap.txns
            .iter()
            .flat_map(|t| t.splits.iter().map(|s| s.id.as_str())),
    );

    // --- meny: id podľa utriedeného kódu; register je zdroj mierky -------
    let mut currencies = Vec::with_capacity(snap.currencies.len());
    let mut cur_ids: BTreeMap<String, i64> = BTreeMap::new();
    for (i, c) in snap.currencies.iter().enumerate() {
        let id = i as i64 + 1;
        cur_ids.insert(c.code.clone(), id);
        currencies.push(ExportCurrency {
            id,
            name: c.name.clone(),
            symbol: c.code.clone(),
            scale: c.scale,
            // ⚠ PREDPOKLAD (WI 226 ⚠ FIXTÚRA, WI 216: 8 slotov manifestu
            // prázdnych): register rozlišuje `iso`/`custom`, MMEX
            // `CURRENCYTYPE` len `Fiat`/`Crypto`. Jediný `custom` v registri
            // je BTC, preto vlastnú menu mapujeme na `Crypto`. Import
            // (WI 247) `CURRENCYTYPE` nečíta — nie je to round-trip pravda,
            // je to menovitý predpoklad, nie tichá domnienka.
            currency_type: if c.kind == "iso" { "Fiat" } else { "Crypto" }.to_string(),
        });
    }
    let base_currency_id = cur_ids.get(&snap.currency).copied().ok_or_else(|| {
        export_failed(format!(
            "základná mena '{}' nie je v exporte mien",
            snap.currency
        ))
    })?;

    let accounts = snap
        .accounts
        .iter()
        .map(|a| {
            let currency_id = cur_ids.get(&a.currency).copied().ok_or_else(|| {
                export_failed(format!(
                    "účet '{}' používa menu '{}' mimo exportu mien",
                    a.name, a.currency
                ))
            })?;
            Ok(ExportAccount {
                id: acc_ids[&a.id],
                name: a.name.clone(),
                account_type: mmex_account_type(&a.acct_type)?.to_string(),
                status: mmex_account_status(&a.status)?.to_string(),
                currency_id,
                initial_bal_minor: a.initial_balance,
                initial_date: a.initial_date.clone(),
                favorite: a.favorite,
                notes: None,
            })
        })
        .collect::<Result<Vec<ExportAccount>, ApiError>>()?;

    let categories = snap
        .categories
        .iter()
        .map(|c| ExportCategory {
            id: cat_ids[&c.id],
            name: c.name.clone(),
            active: c.active,
            parent_id: c.parent_id.as_deref().map(|p| cat_ids[p]),
        })
        .collect();

    let payees = snap
        .payees
        .iter()
        .map(|p| ExportPayee {
            id: pay_ids[&p.id],
            name: p.name.clone(),
            active: p.active,
            category_id: None,
        })
        .collect();

    let tags = snap
        .tags
        .iter()
        .map(|t| ExportTag {
            id: tag_ids[&t.id],
            name: t.name.clone(),
            active: t.active,
        })
        .collect();

    let mut txns: Vec<ExportTxn> = Vec::with_capacity(snap.txns.len());
    let mut tag_links: Vec<ExportTagLink> = Vec::new();
    let mut next_link_id = 1_i64;
    for t in &snap.txns {
        let id = tx_ids[&t.id];
        // `TRANSCODE`: projekcia má znamienko, nie typ. Prevod poznať
        // nemôžeme (väzba nôh nie je v projekcii), preto `Transfer`
        // nevyrábame — `Withdrawal`/`Deposit` podľa znamienka je to, čo
        // kniha skutočne tvrdí.
        let trans_code = if t.amount < 0 { "Withdrawal" } else { "Deposit" };
        let amount_minor = t
            .amount
            .checked_abs()
            .ok_or_else(|| export_failed(format!("suma transakcie {} je mimo rozsah", t.id)))?;
        let splits = t
            .splits
            .iter()
            .map(|s| ExportSplit {
                id: split_ids[&s.id],
                category_id: s
                    .category_id
                    .as_deref()
                    .map(|c| cat_ids[c])
                    .unwrap_or(UNSET_ID),
                amount_minor: s.amount,
                notes: if s.note.is_empty() {
                    None
                } else {
                    Some(s.note.clone())
                },
            })
            .collect();
        for tag_id in &t.tag_ids {
            tag_links.push(ExportTagLink {
                id: next_link_id,
                // ⚠ FIXTÚRA (WI 226, doc 1019 §3.6): presné reťazce
                // `REFTYPE` v tabuľke štítkových väzieb doc neuvádza a MMEX fixtúra chýba.
                // Používame `CHECKING` — hodnotu, ktorú používa vlastná
                // ukážka exportéra (test WI 226).
                ref_type: "CHECKING".to_string(),
                ref_id: id,
                tag_id: tag_ids[tag_id],
            });
            next_link_id += 1;
        }
        txns.push(ExportTxn {
            id,
            account_id: acc_ids[&t.account_id],
            to_account_id: None,
            payee_id: t.payee_id.as_deref().map(|p| pay_ids[p]),
            trans_code: trans_code.to_string(),
            amount_minor,
            to_amount_minor: 0,
            status: t.status.clone(),
            category_id: t.category_id.as_deref().map(|c| cat_ids[c]),
            date: format!("{:04}-{:02}-{:02}", t.year, t.month, t.day),
            deleted_time: None,
            notes: if t.note.is_empty() {
                None
            } else {
                Some(t.note.clone())
            },
            splits,
        });
    }

    Ok(MmbExportData {
        book_name: snap.name.clone(),
        base_currency_id: Some(base_currency_id),
        currencies,
        accounts,
        categories,
        payees,
        txns,
        tags,
        tag_links,
        // Plány, rozpočty, majetok, reporty a prílohy projekcia v tabuľkách
        // nemá (plány a rozpočty žijú v op-logu) → prázdne množiny.
        schedules: Vec::new(),
        budget_periods: Vec::new(),
        budget_entries: Vec::new(),
        assets: Vec::new(),
        reports: Vec::new(),
        attachments: Vec::new(),
        has_custom_fields: snap.has_custom_fields,
    })
}
