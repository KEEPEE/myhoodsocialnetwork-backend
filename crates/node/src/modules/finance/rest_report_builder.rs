//! REST vrstva **report buildera** (F18o **WI 66**, MYHSN-90).
//!
//! # Čo karta zakazuje a čo tento súbor robí
//! Karta: *„žiadne užívateľské SQL ani Lua (rozhodnutie MF-6), builder
//! zostavuje dotaz z obmedzeného počtu stavebných blokov, ktoré mieri
//! rovnaká brána výkonu ako reporty."* Builder preto **neprijíma** žiadny
//! reťazec, ktorý by sa dostal do SQL: každý parameter je token z uzavretej
//! tabuľky a token sa mapuje na vopred napísaný fragment. Neznámy token má
//! kód (D-64: uzol si nesmie ticho vybrať blok), nie tichý preklad.
//!
//! # Vrstva, nie paralelný svet
//! Builder **neprepisuje** report z WI 65. Zdieľa s ním obe kľúčové časti:
//! - rozmerová tabuľka: `rest_accounts::report_dim` (mesiac, kategória,
//!   účet — a WI 66 k nej aditívne pridáva `year` a `payee`);
//! - predikáty: `rest_accounts::txn_filter_sql` — **tento istý zdroj
//!   pravdy** ako zoznam aj report, takže builder, report aj zoznam vyberajú
//!   tú istú množinu a kódy chýb filtra sa nemôžu rozísť.
//!
//!   **Jedna vedome dovolená výnimka (WI 469 bod 1, rozhodnutie riaditeľa
//!   #5421):** report aj builder vylučujú nohu prevodu s **živou** väzbou
//!   `fin_transfer_link` (`transfer_link::EXCLUDE_LIVE_TRANSFER_LEGS`,
//!   D-37), zoznam (`GET …/transactions`) a zostatok účtu ju **nezvražujú** —
//!   register a zostatok sú pohyby peňazí na účte, kde noha patrí (podmienka
//!   2 #5421). Kódy chýb filtra sa teda rozísť nemôžu naďalej; líši sa len
//!   množina, o ktorej to rozhodol riaditeľ, nie kódia.
//! Nové sú len **metriky** a **zoradenie**: uzavretá metrická tabuľka
//! (`report_metric`) a `order_by` z tokenov `key` / názov metriky so
//! smerom. SQL stavia `builder_sql` — verejne preto, lebo stráž brány
//! výkonu (`tests/finance_wi66_report_builder.rs`) meria **tú istú** SQL
//! ako handler; vlastná kópia reťazca v teste by merala niečo iné, než
//! čo reálne beží (choroba, ktorú WI 184 popsala pri benchi).
//!
//! # Prečo v1 viaže na jeden rozmer
//! Karta sľubuje *rovnakú bránu výkonu* ako reporty. Report WI 65 má na
//! každý rozmer kryjúci index (`fin_tx_cover`, `fin_tx_cat`) a rezu 3
//! meral, že kombinácia bez krycia stáča riadky z tabuľky (1 399 ms).
//! Kombinácia dvoch rozmerov (mesiac × kategória) nemá v schéme V1..V15
//! kryjúci index a **migrácie sú bez D-100 zakázané** — builder preto v1
//! zostavuje jeden rozmer × N metriky × filter × zoradenie. Viac rozmerov
//! je vecou ďalšieho rezu s indexom, nie tichého porušenia brány.
//!
//! # Peniaze (D-35/D-68) a kôš (D-09)
//! Metriky sú agregáty nad `t.amount` v **i64 minor units**; na drôt idú
//! reťazcom, nikdy JSON číslo; mierku nesie `currency_scale` účtu, nikdy
//! tichá `2`. Groupa je vždy `(rozmer, mena, scale)` — minor units rôznych
//! mierok sa nesčítavajú do jedného čísla. Kôš: `trashed_on IS NULL` v
//! agregáte, kým klient nepovie `include_trashed=1` (rovnaké ako report).
//!
//! # Strop a determinizmus
//! Report **nepáginuje** (žiadne `OFFSET`) — agreguje celú množinu a strop
//! počtu skupín (`STROP_SKUPIN` = 200, rovnaká konštanta ako report WI 65)
//! je súčasť odpovede: pri orezaní `truncated: true` hovorí, že súčet
//! skupín NIE JE súčtom množiny. Zoradenie je úplne deterministické:
//! tokeny `order_by`, potom viazané tie-breaky `(kľúč, mena, scale)`.
//!
//! # WI 499: `format=xlsx` — ten istý report, iný renderer
//!
//! Karta žiada XLSX výstup buildera. Pravidlo, ktoré z toho robí jednu
//! funkciu a nie dve: **dotaz, väzby aj riadky sú jedno čítanie**. Handler
//! zostaví `GroupRow` (raz, z `builder_sql`) a z tej istej štruktúry
//! vznikne JSON odpoveď aj bunky workbooku — `tx_sheet` by bol druhý zdroj
//! riadkov a druhá pravda o množine (D-37).
//!
//! `format` je **aditívny parameter**: bez neho je odpoveď JSON a je
//! **bajtovo tá istá** ako pred WI 499 (meria test `wi499_*` na pair D-69).
//! Neznáma hodnota má menovitý kód `report_format_unknown` a **vlastnú**
//! množinu podporovaných formátov — nie `export_format_unknown` z cesty
//! `…/export`, ktorej správa menuje `csv, qif, ofx, xml, mmb, invoices,
//! xlsx`. Report builder tie formáty nevie; zdieľaný kód by sem priniesol
//! tvrdiť, že vie niečo, čo nevie, a jeden kód by niesol dve pravdy (D-127:
//! klient vetví podľa kódu, text mu musí hovoriť pravdu o **tejto** ceste).
//!
//! XLSX renderer nie je vlastný: `finance_xlsx_export::export_report_xlsx`
//! (WI 352) je jediné miesto, kde z `Cell` vznikne bunka. Sumy preto
//! prechádzajú hybridným pravidlom #5748 (≤ 15 platných cifier numericky,
//! inak textová bunka s presným reťazcom) a masku dostáva **každá groupa
//! podľa svojho `currency_scale`**, nie celá odpoveď podľa mierky knihy.

use super::error_envelope::LIMIT_MUSI_BYT_CISLO;
use super::rest_accounts::{report_dim, report_metric, truthy, txn_filter_sql, FilterParams};
use super::{caller, db_err, lock, ApiError, ModuleRouterState};
use crate::modules::finance_amount::format_amount_i64;
use crate::modules::finance_csv_export::Cell;
use crate::modules::finance_xlsx_export::{export_report_xlsx, XlsxExportError, XLSX_CONTENT_TYPE};
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

/// Strop skupín — **rovnaká konštanta** ako report WI 65. Builder mieri
/// rovnakú bránu výkonu, takže aj rovnaký strop; dve rôzne čísla by
/// znamenali dve rôzne brány.
const STROP_SKUPIN: i64 = 200;

/// Dopyt buildera. Predikáty sú **tieto isté** ako pri zozname i reporte —
/// stavia ich `txn_filter_sql`. Pribúdajú len stavebné bloky: `metrics` a
/// `order_by`. `limit` je `Option<String>`, nie `Option<u32>`: axum by pre
/// „abc“ vrátil plain-text 400 bez kódu a klient by nevedel, čo pokazil
/// (rovnaké odôvodnenie ako pri `include_trashed`).
#[derive(Debug, Deserialize)]
pub struct BuilderQuery {
    /// Rozmer agregácie: `month` | `year` | `category` | `account` | `payee`.
    /// **Práve jeden** — viac rozmerov naraz builder odmieta (`bad_group_by`):
    /// kombinácia bez kryjúceho indexa porušuje bránu výkonu a index bez
    /// D-100 pridať nemôžeme (pozri modulový dokument).
    #[serde(default)]
    pub group_by: Option<String>,
    /// Metriky: `sum_amount` | `count` | `min_amount` | `max_amount`,
    /// čiarkou. Výchozí je `sum_amount,count` — rovnaký tvar ako odpoveď
    /// reportu WI 65, aby prechod na buildera nezlomil klienta.
    #[serde(default)]
    pub metrics: Option<String>,
    /// Zoradenie: tokeny `key` (rozmerový kľúč) alebo názov metriky,
    /// voliteľný `-` prefix = zostupne. Výchozí je `key` vzostupne —
    /// deterministické poradie reportu WI 65.
    #[serde(default)]
    pub order_by: Option<String>,
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default)]
    pub include_trashed: Option<String>,
    #[serde(default)]
    pub tags: Option<String>,
    #[serde(default)]
    pub fields: Option<String>,
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default)]
    pub category_id: Option<String>,
    /// Strop počtu skupín, 1..=`STROP_SKUPIN`; mimo rozsah sa **prerezáva**
    /// (rovnaké pravidlo ako `limit` zoznamu), nečíselná hodnota má kód
    /// `invalid_limit` (fixtúra `error_invalid_limit.json` už existuje).
    #[serde(default)]
    pub limit: Option<String>,
    /// **WI 499:** formát odpovede. `json` (výchozí, aj pri absencii) alebo
    /// `xlsx`. Absencia znamená JSON, takže existujúci klient, existujúce
    /// testy aj FE pair odpovede vidia nezmenené — parameter je aditívny.
    /// Neznáma hodnota **nie je** ticho ignorovaná: `BuilderQuery` nemá
    /// `deny_unknown_fields`, takže pred WI 499 parameter `format` vôbec
    /// neexistoval a akákoľvek jeho hodnota sa zahodila (merané na
    /// základni). Od WI 499 je `format` známy parameter a neznámy token má
    /// kód (D-64: uzol si nesmie ticho vybrať formát).
    #[serde(default)]
    pub format: Option<String>,
}

/// Formáty, ktoré **táto** route reálne vie. Zoznam je tento array: správa
/// `report_format_unknown` ho tlačí priamo, takže sa nemôže rozísť s tým,
/// čo route akceptuje (rovnaký vzor ako `SUPPORTED_FORMATS` cesty `…/export`
/// — **iná množina**, lebo iná route).
const SUPPORTED_REPORT_FORMATS: [&str; 2] = ["json", "xlsx"];

/// Odpoveď buildera: JSON (výchozí) alebo XLSX (WI 499).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReportFormat {
    Json,
    Xlsx,
}

impl ReportFormat {
    /// Menovité parsovanie bez normalizácie: `XLSX` nie je `xlsx` — tá
    /// istá prísnosť tokenov ako `ExportFormat::parse` (WI 252/352) a ako
    /// zvyšok API (tokeny sú tokeny, nie voľný text).
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "json" => Some(Self::Json),
            "xlsx" => Some(Self::Xlsx),
            _ => None,
        }
    }
}

/// Neznámy `format` — 400 s menovitým kódom a zoznamom toho, čo vie
/// **táto** cesta. Text je vedome vedľajší produkt `SUPPORTED_REPORT_FORMATS`:
/// znenie, ktoré menuje qif/ofx/xml/mmb, by o tejto route klamalo.
fn report_format_unknown(raw: &str) -> ApiError {
    ApiError::coded(
        StatusCode::BAD_REQUEST,
        format!(
            "format '{raw}' nie je podporovaný formát; podporované: {}",
            SUPPORTED_REPORT_FORMATS.join(", ")
        ),
        "report_format_unknown",
    )
}

/// Zlyhanie generátora (nevyšiel zápis OOXML kontajnera, nepoužiteľná
/// mierka groupy). **Kód je `export_failed`** — tá istá výpoveď ako pri
/// knižnom exporte („generovanie súboru zlyhalo“); D-75/D-126 zakazujú
/// druhý kód pre tú istú vec. Líši sa len text, ktorý menuje túto cestu.
fn report_failed(detail: impl Into<String>) -> ApiError {
    ApiError::coded(
        StatusCode::INTERNAL_SERVER_ERROR,
        format!("report zlyhal: {}", detail.into()),
        "export_failed",
    )
}

/// Binárna odpoveď WI 499 — tá istá konvencia ako knižný export (WI 252):
/// `Content-Type` z konštanty generátora a `Content-Disposition` s príponou
/// formátu. Meno súboru `report-<id8>-<rozmer>.xlsx`: `book_id` je UUID
/// overené `require_member` a `dim` je token z uzavretej tabuľky
/// `report_dim`, teda ASCII bez úvodzoviek ani separátorov — hlavičku
/// nemožno vystrihnúť ani podstrčiť (rovnaký dôkaz ako WI 252).
///
/// Volá sa **len** pre `format=xlsx`; JSON vetva vracia handler priamo
/// `Json(...).into_response()`. Preto tu nie je parameter `format` —
/// funkcia by inak mohla deklarovať OOXML typ pre JSON telo.
fn xlsx_response(book_id: &str, dim: &str, body: Vec<u8>) -> Response {
    let id8: String = book_id.chars().take(8).collect();
    let name = format!("report-{id8}-{dim}.xlsx");
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, XLSX_CONTENT_TYPE)
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{name}\""),
        )
        .body(Body::from(body))
        // `Response::builder` zlyhá len na neplatnej hlavičke; obe naše sú
        // zostavené z overených tokenov. Kód `export_failed` je aj tu
        // úniková cesta generátora, nie nové tvrdenie o dopyte.
        .unwrap_or_else(|e| report_failed(format!("hlavička odpovede: {e}")).into_response())
}

/// Kľúč groupy môže byť NULL (kategória/príjemca bez zadania) — zoradenie
/// to musí ošetriť, inak NULL mení poradie medzi ASC a DESC (SQLite: NULL
/// je prvé pri ASC, posledné pri DESC). Rozmerová tabuľka je uzavretá,
/// takže nullabilitu poznáme z tokenu, nie z dát.
fn dim_nullable(dim: &str) -> bool {
    matches!(dim, "category" | "payee")
}

/// Riadok výsledku — **jeden zdroj pre JSON aj XLSX** (WI 499, D-37).
/// Vzniká raz, z jedného `query_map`, a z tej istej štruktúry sa stavia
/// JSON groupa aj bunky workbooku. Druhé čítanie tej istej množiny by bolo
/// druhým reportom: dve odpovede, ktoré sa môžu rozísť, a žiadny test,
/// ktorý by to chytil.
struct GroupRow {
    /// kľúč groupy: `YYYY-MM` | `YYYY` | category_id | account_id |
    /// payee_id; `None` = „bez kategórie/príjemcu“ (JSON `null`)
    key: Option<String>,
    currency: String,
    scale: i64,
    /// metriky **v poradí, v akom ich klient poslal**: (alias, je-peniaze,
    /// i64 minor units alebo počet). Poradie je súčasť kontraktu — XLSX má
    /// stĺpce v ňom a JSON ich má v kľúčoch.
    values: Vec<(&'static str, bool, i64)>,
}

impl GroupRow {
    /// JSON groupa — **tá istá obálka ako pred WI 499**: kľúče `key`,
    /// `currency`, `currency_scale` a aliasy metrík; peniaze idú na drôt
    /// reťazcom minor units (D-68), `count` číslom.
    fn json(&self) -> Value {
        let mut obj = serde_json::Map::new();
        obj.insert("key".into(), json!(self.key));
        obj.insert("currency".into(), json!(self.currency));
        obj.insert("currency_scale".into(), json!(self.scale));
        for (alias, money, value) in &self.values {
            obj.insert(
                (*alias).into(),
                if *money {
                    json!(value.to_string())
                } else {
                    json!(*value)
                },
            );
        }
        Value::Object(obj)
    }

    /// Bunky workbooku — ten istý riadok, iný formát. Rozhodnutie o bunke
    /// **nerobí toto miesto**: `Cell` odovzdá writeru z 352 a ten aplikuje
    /// hybrid #5748 (≤ 15 platných cifier numericky, inak text s presným
    /// reťazcom) a masku `number_format_for_scale` **mierky tejto groupy**.
    ///
    /// Dimenzia je textová bunka vždy, aj pri rozmeroch `month` a `year`.
    /// Writer z 352 píše dátumovú bunku (sekvenčný deň) len vtedy, keď má
    /// celý dátum `(year, month, day)` — groupa mesiaca deň **nemá** a
    /// domýšľať 1. deň by bol klam v účtovnom podklade (D-35). Text navyše
    /// zachováva poradie, ktoré sľubuje SQL: `substr(date, 1, 7)` sa radí
    /// lexikograficky = chronologicky.
    fn cells(&self, scale: usize) -> Vec<Cell> {
        let mut cells = Vec::with_capacity(3 + self.values.len());
        cells.push(Cell::Text(self.key.clone().unwrap_or_default()));
        cells.push(Cell::Text(self.currency.clone()));
        cells.push(whole_number(self.scale));
        for (_alias, money, value) in &self.values {
            cells.push(if *money {
                Cell::Amount {
                    minor: *value,
                    scale,
                    text: format_amount_i64(*value, '.', scale),
                }
            } else {
                whole_number(*value)
            });
        }
        cells
    }
}

/// Celočíselná bunka (`tx_count`, `currency_scale`). `Cell` z WI 225/352 má
/// tri tváre — text / suma / dátum — a žiadna z nich nie je „celé číslo“.
/// Jediná, ktorú writer z 352 vykreslí ako **číslo**, je `Cell::Amount` s
/// mierkou 0: `number_format_for_scale(0)` je `#` (celočíselná maska) a
/// hybrid #5748 necháva počty vždy numerické. Textová bunka by sa v
/// tabuľke nedala sčítať, a to by bol horší výstup než meno variantu.
fn whole_number(value: i64) -> Cell {
    Cell::Amount {
        minor: value,
        scale: 0,
        text: value.to_string(),
    }
}

/// Mierka groupy pripravená pre renderer. Cez API je to 0..=8
/// (`resolve_currency_scale` vracia `u8`), ale stĺpec `currency_scale` je
/// `INTEGER` bez `CHECK` a záporná hodnota by v `format_amount_i64`
/// počítala `repeat` nad obrom — read-cesta nesmie na domýšľanej hodnote
/// panicnúť. Odmietnutie prichádza skôr, než workbook obsahuje hocijakú
/// bunku, takže odpoveď nie je polovičná.
fn cell_scale(scale: i64) -> Option<usize> {
    usize::try_from(scale).ok()
}

/// SQL buildera. **Verejné** preto, lebo stráž brány výkonu meria presne
/// toto — rovnaké puto ako `report_sql` (WI 65 rezu 3). Zmeniť SQL tu
/// znamená zmeniť meraný čas.
///
/// **WI 469 bod 1 (rozhodnutie riaditeľa #5421):** builder zdieľa s reportom
/// nielen predikáty filtra, ale aj vylúčenie nohy prevodu — `{nohy}` je
/// **týn istý** fragment `transfer_link::EXCLUDE_LIVE_TRANSFER_LEGS`
/// (D-37: jedna definícia, šiesty volajúci, žiadna kópia textu). Bez neho by
/// builder počítal príjem/výdavok inak ako dashboard, agregáciu kategórie aj
/// rebríček. Hranica podmienky 2 platí aj tu: `?2` (účet) je filter množiny,
/// nie register — pohyby na účte a zostatky nohy zahŕňajú naďalej.
pub fn builder_sql(
    expr: &str,
    metrics: &[(&'static str, &'static str)],
    order: &str,
    frag: &str,
    lim: usize,
) -> String {
    let msel = metrics
        .iter()
        .map(|(e, a)| format!("{e} AS {a}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "SELECT {expr} AS gk, a.currency, a.currency_scale, {msel} \
         FROM fin_transaction t \
         JOIN fin_account a ON a.book_id = t.book_id AND a.account_id = t.account_id \
         WHERE t.book_id = ?1 \
           AND (?2 = '' OR t.account_id = ?2) \
           AND (?3 = 1 OR t.trashed_on IS NULL) \
           {nohy} \
           {frag} \
         GROUP BY gk, a.currency, a.currency_scale \
         ORDER BY {order} \
         LIMIT ?{lim}",
        lim = lim,
        nohy = super::transfer_link::EXCLUDE_LIVE_TRANSFER_LEGS
    )
}

/// `GET /m/finance/books/{b}/transactions/report/build` — WI 66 (F18o):
/// report zostavený z uzavretých stavebných blokov. Užívateľské SQL ani
/// Lua sa k SQL nedostanú (MF-6): každý token prechádza tabuľkou, neznámy
/// má kód.
///
/// **WI 499:** `?format=xlsx` je tá istá zostavená funkcia, len vykreslená
/// do OOXML workbooku. Návratový typ preto nie je `Json<Value>` ale
/// `Response` — JSON vetva vracia `Json(...).into_response()`, čo je tá
/// istá obálka, ten istý `Content-Type` aj to isté telo (meria pair test
/// D-69).
pub async fn report_build(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Query(q): Query<BuilderQuery>,
) -> Result<Response, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    super::require_member(&store, &book_id, &who.account)?;

    // --- blok formát (WI 499) ---------------------------------------------
    // Absencia = JSON, teda existujúci klient nedostal novú chybu. Známy
    // parameter s neznámym tokenom má kód; neignoruje sa (D-64). Kontrola
    // je pred rozmerom aj pred čítaním — rovnako ako `(2) Formát` na
    // knižnom exporte (WI 252), aby dopyt, ktorému nerozumieme, nespotreboval
    // prácu s úložňou.
    let fmt = match q.format.as_deref() {
        None => ReportFormat::Json,
        Some(raw) => ReportFormat::parse(raw).ok_or_else(|| report_format_unknown(raw))?,
    };

    // --- blok rozmer (uzavretá tabuľka WI 65 + aditívne year/payee) ------
    let dim = q.group_by.clone().unwrap_or_default();
    let (expr, _default_order) = match report_dim(dim.as_str()) {
        Some(pair) => pair,
        None => {
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                "`group_by` musí byť month | year | category | account | payee (práve jeden rozmer)",
                "bad_group_by",
            ))
        }
    };

    // --- blok metriky ------------------------------------------------------
    let metrics_spec = q
        .metrics
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "sum_amount,count".to_string());
    let mut metrics: Vec<(&'static str, &'static str, bool)> = Vec::new();
    for tok in metrics_spec.split(',').map(str::trim) {
        let Some(m) = report_metric(tok) else {
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                "`metrics` musí byť sum_amount | count | min_amount | max_amount",
                "bad_metric",
            ))
        };
        if metrics.iter().any(|(_, a, _)| *a == m.1) {
            // duplicita bloku sa nededuplikuje ticho: builder s dvoma
            // rovnakými blokmi je chyba dopytu, nie výsledok navyše
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                format!("metrika `{tok}` je duplicita"),
                "bad_metric",
            ));
        }
        metrics.push(m);
    }

    // --- blok zoradenie ----------------------------------------------------
    let order_spec = q
        .order_by
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "key".to_string());
    let mut order_tokens: Vec<(bool, String)> = Vec::new();
    for tok in order_spec.split(',').map(str::trim) {
        let (desc, name) = match tok.strip_prefix('-') {
            Some(rest) => (true, rest.to_string()),
            None => (false, tok.to_string()),
        };
        let known = name == "key" || report_metric(name.as_str()).is_some();
        if !known {
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                "`order_by` musí byť key alebo názov metriky (sum_amount | count | min_amount | max_amount), voliteľne s `-`",
                "bad_order_by",
            ));
        }
        if order_tokens.iter().any(|(_, t)| *t == name) {
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                format!("token `{name}` je v `order_by` duplicita"),
                "bad_order_by",
            ));
        }
        // **WI 221 (N1 z review #2658):** známa metrika, ktorú volajúci
        // **nevolil** v `metrics`, nemá v SELECT alias — SQLite by zlyhal
        // na `prepare` (`no such column`) a `db_err` by vrátil 500 so
        // surovou správou bez kódu. Je to chyba dopytu rovnako ako
        // duplicita: zoradiť sa dá len po tom, čo je vo výstupe.
        if name != "key" {
            let alias = report_metric(name.as_str())
                .map(|(_, a, _)| a)
                .expect("token overený vyššie");
            if !metrics.iter().any(|(_, a, _)| *a == alias) {
                return Err(ApiError::coded(
                    StatusCode::BAD_REQUEST,
                    format!(
                        "token `{name}` nie je v `metrics` — zoradenie len po zvolených metrikách (alebo key)"
                    ),
                    "bad_order_by",
                ));
            }
        }
        order_tokens.push((desc, name));
    }
    // NULL kľúč (kategória/príjemca bez zadania) patrí naposledy v oboch
    // smeroch — podmienka ide pred smer; voliteľnosť poznáme z rozmeru.
    let nullable = dim_nullable(dim.as_str());
    let mut order_parts: Vec<String> = Vec::new();
    for (desc, tok) in &order_tokens {
        let dir = if *desc { "DESC" } else { "ASC" };
        if tok == "key" {
            if nullable {
                order_parts.push("(gk IS NULL) ASC".into());
            }
            order_parts.push(format!("gk {dir}"));
        } else {
            let (_, alias, _) = report_metric(tok).expect("token overený vyššie");
            order_parts.push(format!("{alias} {dir}"));
        }
    }
    if !order_tokens.iter().any(|(_, t)| t == "key") {
        // úplný determinizmus aj pri zoradení podľa metriky: kľúč ako
        // tie-break (NULL naposledy), potom mena a mierka
        if nullable {
            order_parts.push("(gk IS NULL) ASC".into());
        }
        order_parts.push("gk ASC".into());
    }
    order_parts.push("a.currency ASC".into());
    order_parts.push("a.currency_scale ASC".into());
    let order = order_parts.join(", ");

    // --- limit (prerezáva, nečíselný má kód) -------------------------------
    let limit: i64 = match q.limit.as_deref().map(str::trim) {
        None | Some("") => STROP_SKUPIN,
        Some(s) => match s.parse::<i64>() {
            Ok(v) => v.clamp(1, STROP_SKUPIN),
            Err(_) => {
                return Err(ApiError::coded(
                    StatusCode::BAD_REQUEST,
                    LIMIT_MUSI_BYT_CISLO,
                    "invalid_limit",
                ))
            }
        },
    };

    // --- predikáty: TENTO ISTÝ zdroj pravdy ako zoznam a report -----------
    // Statické väzby tejto cesty zaberajú 1..=3 (kniha, účet, trash),
    // dynamické začínajú na 4 — rovnako ako report WI 65.
    let (frag, filter_vals) = txn_filter_sql(&store, &book_id, &FilterParams::from(&q), 4)?;
    let account = q.account_id.unwrap_or_default();
    let trashed_i = truthy(&q.include_trashed) as i64;
    // `filter_vals` zaberajú ?4..?{3+n}; LIMIT je ďalšia voľná pozícia.
    let lim = 4 + filter_vals.len();
    let fetch = limit + 1; // plus jedna = horný odhad pre `truncated` bez COUNT()
    let sql = builder_sql(
        expr,
        &metrics.iter().map(|m| (m.0, m.1)).collect::<Vec<_>>(),
        &order,
        &frag,
        lim,
    );
    let mut stmt = store.read_conn().prepare(&sql).map_err(db_err)?;
    let mut bound: Vec<&dyn rusqlite::ToSql> = vec![&book_id, &account, &trashed_i];
    for v in &filter_vals {
        bound.push(v);
    }
    bound.push(&fetch);
    // riadok: 0 gk, 1 mena, 2 scale, 3.. metriky v poradí `metrics`
    let metrics_for_row = metrics.clone();
    let rows = stmt
        .query_map(bound.as_slice(), |r| {
            let mut values: Vec<(&'static str, bool, i64)> =
                Vec::with_capacity(metrics_for_row.len());
            for (i, (_name, alias, money)) in metrics_for_row.iter().enumerate() {
                values.push((*alias, *money, r.get::<_, i64>(3 + i)?));
            }
            Ok(GroupRow {
                key: r.get::<_, Option<String>>(0)?,
                currency: r.get::<_, String>(1)?,
                scale: r.get::<_, i64>(2)?,
                values,
            })
        })
        .map_err(db_err)?;
    let mut groups: Vec<GroupRow> = rows.collect::<Result<_, _>>().map_err(db_err)?;
    let truncated = groups.len() as i64 > limit;
    if truncated {
        groups.truncate(limit as usize);
    }
    if fmt == ReportFormat::Json {
        return Ok(Json(json!({
            "group_by": dim,
            // echo hovorí, čo sa skutočne zostavilo (výchozí bloky nie sú
            // šepot): klient vidí aliasy, ktoré nájde v `groups`
            "metrics": metrics.iter().map(|(_, a, _)| json!(a)).collect::<Vec<_>>(),
            "order_by": order_tokens
                .iter()
                .map(|(d, t)| json!(if *d { format!("-{t}") } else { t.clone() }))
                .collect::<Vec<_>>(),
            "groups": groups.iter().map(GroupRow::json).collect::<Vec<_>>(),
            "count": groups.len(),
            // strop je súčasť odpovede, nie šepot v dokumentácii (WI 65):
            // `truncated: true` = súčet skupín NIE JE súčtom celej množiny
            "limit": limit,
            "truncated": truncated,
        }))
        .into_response());
    }

    // --- XLSX (WI 499): ten istý riadok, iný renderer ----------------------
    // Hlavička je dynamická: stĺpce groupy (`key`, `currency`,
    // `currency_scale`) a **aliasy metrík** v poradí, v akom ich klient
    // poslal. Nie CSV hlavičky transakcií — builder žiadne CSV nevydáva
    // (zmerané #5744) a mená stĺpcov sú mená, ktoré klient vidí v JSON.
    let mut header_row: Vec<String> =
        vec!["key".into(), "currency".into(), "currency_scale".into()];
    header_row.extend(metrics.iter().map(|(_, alias, _)| (*alias).to_string()));

    let mut cells: Vec<Vec<Cell>> = Vec::with_capacity(groups.len());
    for row in &groups {
        let scale = cell_scale(row.scale).ok_or_else(|| {
            report_failed(format!(
                "groupa má mierku {}, ktorú renderer XLSX nedokáže použiť",
                row.scale
            ))
        })?;
        cells.push(row.cells(scale));
    }
    let body = export_report_xlsx(&header_row, &cells)
        .map_err(|e: XlsxExportError| report_failed(e.to_string()))?;
    Ok(xlsx_response(&book_id, &dim, body))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `cell_scale` je jediné miesto, kde mierka groupy prechádza z `i64`
    /// (stĺpec `INTEGER`) na `usize` renderera. Cez API je to 0..=8
    /// (`resolve_currency_scale` vracia `u8`), ale stĺpec `CHECK` nemá a
    /// záporná hodnota by v `format_amount_i64` počítala `repeat` nad obrom
    /// — read-cesta nesmie na domýšľanej hodnote panicnúť.
    #[test]
    fn wi499_cell_scale_odmieta_zapornu_mierku() {
        assert_eq!(cell_scale(0), Some(0));
        assert_eq!(cell_scale(8), Some(8));
        assert_eq!(cell_scale(-1), None, "záporná mierka nesmie dostať usize");
    }

    /// **Jeden riadok, dve vykreslenia.** JSON groupa a bunky workbooku
    /// vznikajú z tej istej `GroupRow`: peniaze idú do JSON ako reťazec
    /// minor units (D-68) a do workbooku ako `Cell::Amount` s textom na
    /// mierku groupy; počet je v JSON číslo a v workbooku celočíselná
    /// bunka s mierkou 0. Integrný test to isté meria cez `calamine` —
    /// tento drží invariant aj bez HTTP a bez úložne.
    #[test]
    fn wi499_jeden_riadok_dve_vykreslenia_sedia() {
        let row = GroupRow {
            key: Some("2026-01".into()),
            currency: "EUR".into(),
            scale: 2,
            values: vec![("sum_amount_minor", true, 1234), ("tx_count", false, 3)],
        };
        let j = row.json();
        assert_eq!(j["key"].as_str(), Some("2026-01"));
        assert_eq!(j["currency_scale"].as_i64(), Some(2));
        assert_eq!(
            j["sum_amount_minor"].as_str(),
            Some("1234"),
            "D-68: minor units reťazcom, nikdy JSON číslo"
        );
        assert_eq!(j["tx_count"].as_i64(), Some(3));

        let cells = row.cells(2);
        assert_eq!(cells.len(), 5, "dimenzia + mena + mierka + 2 metriky");
        assert!(matches!(&cells[0], Cell::Text(t) if t == "2026-01"));
        match &cells[3] {
            Cell::Amount { minor, scale, text } => {
                assert_eq!((*minor, *scale, text.as_str()), (1234, 2, "12.34"));
            }
            other => panic!("na stĺpci sumy nie je suma: {other:?}"),
        }
        match &cells[4] {
            Cell::Amount { minor, scale, text } => {
                assert_eq!(
                    (*minor, *scale, text.as_str()),
                    (3, 0, "3"),
                    "počet = celočíselná bunka"
                );
            }
            other => panic!("na stĺpci počtu nie je číslo: {other:?}"),
        }
    }
}
