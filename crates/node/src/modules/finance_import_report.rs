#![cfg(feature = "module-finance")]
//! **WI 567 (MYHSN-101, bod 1):** REST `GET /m/finance/books/{b}/import/report/{batch_id}`
//! — report zhody importnej dávky + export `?format=csv|pdf`. Handler je
//! **tenká brána** nad knižnicou [`super::finance::mmex_import::import_report`]
//! (zrkadlo `finance_import_commit`/`finance_import_undo`: **žiadna nová
//! business logika** — rola → derivácia → formát → odpoveď).
//!
//! # Prečo derivácia a nie tabuľka (D-100, audit #7126)
//!
//! Report je **čistá projekcia logu knihy** (`records` kanála — ten istý
//! log, čo čítajú `undo_import` aj `rebuild_projection`), kde každá
//! importová operácia nesie `data.batch_id` (`BATCH_ID_KEY`). Batch-scoped
//! dáta (počty per tabuľka, súčty, vytvorené entity) sú po zápise nemenné →
//! derivácia ≡ snapshot pre ne; snapshot tabuľka by bola migrácia (strict
//! lane) a druhá kópia pravdy. Žiadna nová tabuľka, žiadna migrácia — preto
//! fast lane (D-47). Kompenzované operácie (po `undo_import`) sa do reportu
//! **počítajú meno** — vyčlenia sa cez `undo_of` (rovnaká disciplína ako
//! WI 396 v `undo_import`); plne vrátená dávka vracia nulové počty (200),
//! dávka mimo knihy je 404 `import_batch_not_found`.
//!
//! # Formáty
//!
//! * bez `format` (alebo `json`) — JSON odpoveď (kontrakt
//!   `contracts/finance/import_report.json`, D-69); sumy idú na drôt ako
//!   **reťazce minor units** (D-68, vzor `report_transactions`);
//! * `csv` — dlhý formát `section,key,value` (LF, RFC-style escaping cez
//!   [`super::finance_csv_export::push_row`], oddeľovač `,`); zložené
//!   hodnoty nesú `;` oddelené páry — rozloženie je viazané testom
//!   `wi567_report_csv_export_parses`;
//! * `pdf` — SIMPLE layout cez [`super::finance_invoice_pdf::render_pdf_lines`]
//!   (tá istá mechanika ako PDF faktúry: vložkový Roboto asset, A4, čistá
//!   generácia D-09; sumy cez `format_amount_client`, nikdy f64 — D-35).
//!   Pečiatka `generated_at` vo všetkých troch formátoch je tá istá hodnota
//!   (handler číta hodiny RAZ — generátory sú čisté, D-09).
//!
//! # Rolová matica (fail-closed)
//!
//! `finance::require_manager(&store, &book_id, &who.account, "import_report")`:
//! nečlen / neznáma kniha → 404 `book_not_found`, member/reader/accountant
//! → 403 `not_manager` (owner + Správca). **Tá istá abeceda ako
//! `import_preview`/`import_commit`/`import_undo`/`export`** — report vydáva
//! per-dávku obsah importu, rovnaká dôveryhosť ako náhľad a export; žiadny
//! nový slovník pre práva (práva skôr než práca s telom, vzor WI 251/255).
//!
//! # Kódy (D-127, aditívne — REJECT_CODES sa netýka)
//!
//! Rovnaká abeceda ako undo: `import_batch_invalid` (400, batch_id nie je
//! UUID), `import_batch_not_found` (404, dávka v logu knihy nie je),
//! `book_not_found` (404 za rolovou bránou), `export_format_unknown` (400,
//! neznámy `format` — kód WI 252, ten istý zmysel: neznáma voľba exportu).
//! Interná nekonzistentnosť logu → 500 `import_report_derive_failed` /
//! `import_report_pdf_failed` — **interný text knižnice na drôt nevystupuje**
//! (D-127), klient dostáva menovitý kód a verejnú vetu.
//!
//! Clean-room D-104: kód MMEX čítaný nebol; report derivuje z operácií
//! našej write-knižnice importu, nie z formátu `.mmb`.

use axum::extract::{Path as AxPath, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::api::ApiError;
use crate::modules::finance_amount::format_amount_client;
use crate::modules::finance_csv_export::push_row;
use crate::modules::finance_invoice_pdf::{render_pdf_lines, PdfLine};

use super::finance;
use super::finance::mmex_import::ImportReport;
use super::ModuleRouterState;

/// Okraj stránky PDF reportu — rovnakých 50 bodov ako faktúra
/// (`finance_invoice_pdf::MARGIN` je súkromný; geometria nie je zdieľaný
/// stav, konštanta modulu).
const REPORT_MARGIN: i64 = 50;

/// Routa modulu — napojená do `finance::router()` rovnakým vzorom ako
/// commit/undo. Telo requestu nie je (GET), transportný strop routy netreba.
pub fn router() -> Router<ModuleRouterState> {
    Router::new().route(
        "/m/finance/books/{b}/import/report/{batch_id}",
        get(import_report_route),
    )
}

/// Voľby `?format=` — uzavretá tabuľka (D-64: uzol si ticho nevyberá).
enum ReportFormat {
    Json,
    Csv,
    Pdf,
}

fn parse_format(raw: Option<&str>) -> Result<ReportFormat, ApiError> {
    match raw {
        None | Some("json") => Ok(ReportFormat::Json),
        Some("csv") => Ok(ReportFormat::Csv),
        Some("pdf") => Ok(ReportFormat::Pdf),
        Some(v) => Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            format!("parameter `format` '{v}' — povolené: json | csv | pdf"),
            "export_format_unknown",
        )),
    }
}

/// Menovitý preklad knižnicovej chyby (rovnaká abeceda ako
/// `finance_import_undo::undo_error`, D-127). Interné detaily derivácie
/// (`import_report_derive_failed`) na drôt nevystupujú — verejná veta +
/// menovitý kód; interný text je na logoch uzla.
fn report_error(e: finance::mmex_import::ImportError) -> ApiError {
    let status = match e.code {
        "book_not_found" | "import_batch_not_found" => StatusCode::NOT_FOUND,
        "import_batch_invalid" => StatusCode::BAD_REQUEST,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    if e.code == finance::mmex_import::ERR_REPORT_DERIVE {
        return ApiError::coded(
            status,
            "report sa nepodarilo zderivovať (interná nekonzistentnosť logu)",
            e.code,
        );
    }
    ApiError::coded(status, e.detail, e.code)
}

/// Pečiatka `generated_at` — ISO 8601 UTC (`YYYY-MM-DDTHH:MM:SSZ`).
/// DOMÁCI formatter (uzol nemá datetime závislosť — rovnaký dôvod ako
/// `iso_from_secs`); dátumová polovica je tá istá funkcia čo zvyšok modulu.
fn report_generated_at(secs: i64) -> String {
    let date = finance::rest_accounts::iso_from_secs(secs);
    let rem = secs.rem_euclid(86_400);
    format!(
        "{date}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// JSON odpoveď — kontrakt `contracts/finance/import_report.json` (D-69:
/// aditívny, fixtúru píše živý handler). Sumy ako reťazce minor units
/// (D-68); `currency_scale` je počet miest (konvencia `fin_account` /
/// `report_transactions`), nie `10^scale`.
fn report_json(r: &ImportReport, generated_at: &str) -> Value {
    let counts: Map<String, Value> = r
        .counts
        .iter()
        .map(|(k, v)| (k.clone(), json!(v)))
        .collect();
    let log_ops: Map<String, Value> = r
        .log_ops
        .iter()
        .map(|(k, v)| (k.clone(), json!(v)))
        .collect();
    let by_year: Vec<Value> = r
        .tx_by_year
        .iter()
        .map(|y| {
            json!({
                "year": y.year,
                "currency": y.currency,
                "currency_scale": y.currency_scale,
                "count": y.count,
                "sum_amount_minor": y.sum_amount_minor.to_string(),
            })
        })
        .collect();
    let accounts: Vec<Value> = r
        .created_accounts
        .iter()
        .map(|a| {
            json!({
                "account_id": a.account_id,
                "name": a.name,
                "type": a.account_type,
                "currency": a.currency,
                "currency_scale": a.currency_scale,
            })
        })
        .collect();
    let categories: Vec<Value> = r
        .created_categories
        .iter()
        .map(|c| {
            json!({
                "category_id": c.category_id,
                "name": c.name,
                "parent_id": c.parent_id,
            })
        })
        .collect();
    let payees: Vec<Value> = r
        .created_payees
        .iter()
        .map(|p| json!({ "payee_id": p.payee_id, "name": p.name }))
        .collect();
    json!({
        "batch_id": r.batch_id,
        "book_id": r.book_id,
        "generated_at": generated_at,
        "counts": counts,
        "log_ops": log_ops,
        "transactions": {
            "count": r.tx_count,
            "by_year": by_year,
        },
        "created": {
            "accounts": accounts,
            "categories": categories,
            "payees": payees,
        },
    })
}

/// CSV export — dlhý formát `section,key,value` (LF, `,`, escaping
/// [`push_row`]). Rozloženie riadkov:
///
/// ```text
/// batch,batch_id,<uuid>
/// batch,book_id,<uuid>
/// meta,generated_at,<iso>
/// count,<tabuľka alebo log-op>,<n>
/// tx_year,<rok>|<mena>,sum_minor=<n>;count=<n>;currency_scale=<d>
/// created_account,<account_id>,<name>;<type>;<mena>;<scale>
/// created_category,<category_id>,<name>;<parent_id alebo ->
/// created_payee,<payee_id>,<name>
/// ```
///
/// Poriadok je deterministický (derivácia vie všetko zoradené, D-09).
fn report_csv(r: &ImportReport, generated_at: &str) -> String {
    let mut out = String::new();
    push_row(&mut out, &["section", "key", "value"], ',');
    push_row(&mut out, &["batch", "batch_id", r.batch_id.as_str()], ',');
    push_row(&mut out, &["batch", "book_id", r.book_id.as_str()], ',');
    push_row(&mut out, &["meta", "generated_at", generated_at], ',');
    for (table, n) in &r.counts {
        let n = n.to_string();
        push_row(&mut out, &["count", table.as_str(), n.as_str()], ',');
    }
    for (op, n) in &r.log_ops {
        let n = n.to_string();
        push_row(&mut out, &["count", op.as_str(), n.as_str()], ',');
    }
    for y in &r.tx_by_year {
        let key = format!("{}|{}", y.year, y.currency);
        let value = format!(
            "sum_minor={};count={};currency_scale={}",
            y.sum_amount_minor, y.count, y.currency_scale
        );
        push_row(&mut out, &["tx_year", key.as_str(), value.as_str()], ',');
    }
    push_row(&mut out, &["transactions", "count", &r.tx_count.to_string()], ',');
    for a in &r.created_accounts {
        let value = format!(
            "{};{};{};{}",
            a.name, a.account_type, a.currency, a.currency_scale
        );
        push_row(
            &mut out,
            &["created_account", a.account_id.as_str(), value.as_str()],
            ',',
        );
    }
    for c in &r.created_categories {
        let value = format!("{};{}", c.name, c.parent_id.as_deref().unwrap_or("-"));
        push_row(
            &mut out,
            &["created_category", c.category_id.as_str(), value.as_str()],
            ',',
        );
    }
    for p in &r.created_payees {
        push_row(&mut out, &["created_payee", p.payee_id.as_str(), p.name.as_str()], ',');
    }
    out
}

/// PDF export — SIMPLE layout nad [`render_pdf_lines`] (tá istá mechanika
/// ako PDF faktúry: vložkový Roboto, A4, čistá generácia D-09). Sumy cez
/// `format_amount_client` (i64 minor units → klientské znenie, D-35),
/// nikdy f64. Poradie blokov je deterministické (derivácia vie všetko
/// zoradené). Prázdny zoznam entity je riadok „(žiadne)“ — holý nadpis by
/// vyzeral ako chyba dokladu (rovnaká logika ako #5800 pri daniach).
fn render_report_pdf(r: &ImportReport, generated_at: &str) -> Result<Vec<u8>, ApiError> {
    let mut lines: Vec<PdfLine> = Vec::new();
    let mut add = |text: String, size: i64, x: i64| lines.push((text, size, x));
    add("REPORT ZHODY IMPORTU".into(), 22, REPORT_MARGIN);
    add(format!("Dávka: {}", r.batch_id), 12, REPORT_MARGIN);
    add(format!("Kniha: {}", r.book_id), 12, REPORT_MARGIN);
    add(format!("Vygenerované: {generated_at}"), 12, REPORT_MARGIN);
    add(String::new(), 12, REPORT_MARGIN);
    add("POČTY APLIKOVANÝCH OPERÁCIÍ".into(), 12, REPORT_MARGIN);
    if r.counts.is_empty() && r.log_ops.is_empty() {
        add("(žiadne — dávka bola celá vrátená)".into(), 11, REPORT_MARGIN + 12);
    }
    for (table, n) in &r.counts {
        add(format!("{table}: {n}"), 11, REPORT_MARGIN + 12);
    }
    for (op, n) in &r.log_ops {
        add(format!("{op} (log): {n}"), 11, REPORT_MARGIN + 12);
    }
    add(String::new(), 12, REPORT_MARGIN);
    add("TRANSAKCIE".into(), 12, REPORT_MARGIN);
    add(format!("Počet: {}", r.tx_count), 11, REPORT_MARGIN + 12);
    for y in &r.tx_by_year {
        // D-35: suma je i64 minor units, klientské znenie dáva
        // `format_amount_client` (nikdy f64).
        let money = format_amount_client(y.sum_amount_minor, y.currency_scale as usize, Some(&y.currency));
        add(
            format!("{} {}: {} × · suma {}", y.year, y.currency, y.count, money),
            11,
            REPORT_MARGIN + 12,
        );
    }
    add(String::new(), 12, REPORT_MARGIN);
    add("VYTVORENÉ ÚČTY".into(), 12, REPORT_MARGIN);
    if r.created_accounts.is_empty() {
        add("(žiadne)".into(), 11, REPORT_MARGIN + 12);
    }
    for a in &r.created_accounts {
        add(
            format!("{} ({}, {})", a.name, a.account_type, a.currency),
            11,
            REPORT_MARGIN + 12,
        );
    }
    add(String::new(), 12, REPORT_MARGIN);
    add("VYTVORENÉ KATEGÓRIE".into(), 12, REPORT_MARGIN);
    if r.created_categories.is_empty() {
        add("(žiadne)".into(), 11, REPORT_MARGIN + 12);
    }
    for c in &r.created_categories {
        add(format!("{} (rodič: {})", c.name, c.parent_id.as_deref().unwrap_or("-")), 11, REPORT_MARGIN + 12);
    }
    add(String::new(), 12, REPORT_MARGIN);
    add("VYTVORENÍ PRÍJEMCOVIA".into(), 12, REPORT_MARGIN);
    if r.created_payees.is_empty() {
        add("(žiadne)".into(), 11, REPORT_MARGIN + 12);
    }
    for p in &r.created_payees {
        add(p.name.clone(), 11, REPORT_MARGIN + 12);
    }
    // Interný kód/správa PDF chyby navonok nevystupuje (D-127) — klient
    // dostáva menovitý kód reportu a verejnú vetu; detail je na logoch uzla.
    render_pdf_lines(&lines, None).map_err(|_e| {
        ApiError::coded(
            StatusCode::INTERNAL_SERVER_ERROR,
            "PDF report sa nepodarilo zložiť",
            "import_report_pdf_failed",
        )
    })
}

/// `GET /m/finance/books/{b}/import/report/{batch_id}?format=json|csv|pdf`.
///
/// Poradie krokov nie je kozmetika: **práva skôr než práca** (vzor WI 255),
/// aby neoprávnený volajúci nespúšťal čítanie logu knihy.
async fn import_report_route(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    // axum 0.8 dovoľuje JEDEN `Path` extracter na handler — dva segmenty
    // `(book_id, batch_id)` idú ako tuple (inak 500 „Wrong number of path
    // arguments", merané na live routeri).
    AxPath((book_id, batch_id)): AxPath<(String, String)>,
    Query(q): Query<ReportQuery>,
) -> Result<Response, ApiError> {
    // (1) Kniha + rola (fail-closed) — v samostatnom bloku, zámok úložne
    //     sa uvoľní skôr, než ho knižnica pre deriváciu vezme.
    {
        let store = crate::api::lock(&st.store);
        let who = finance::caller(&store, &headers)?;
        finance::require_manager(&store, &book_id, &who.account, "import_report")?;
    }

    // (2) Formát skôr než derivácia: neznámy `format` je chyba dopytu a
    //     nedožime sa zbytočne čítania logu kvôli nej.
    let format = parse_format(q.format.as_deref())?;

    // (3) DERIVÁCIA — celá business logika je v knižnici WI 567.
    let report =
        finance::mmex_import::import_report(&st.store, &book_id, &batch_id).map_err(report_error)?;

    // (4) Pečiatka RAZ pre všetky formáty (generátory sú čisté — D-09).
    let generated_at = report_generated_at(crate::api::now_secs() as i64);

    // Názov súboru exportu — vzor WI 252 (`book-<id8>-<format>.<ext>`);
    // id sú UUID overené bránou/knižnicou, teda ASCII bez úvodzoviek.
    let disposition = |ext: &str| {
        format!(
            "attachment; filename=\"import-report-{}-{}.{}\"",
            &book_id[..8.min(book_id.len())],
            &batch_id[..8.min(batch_id.len())],
            ext
        )
    };

    match format {
        ReportFormat::Json => Ok(Json(report_json(&report, &generated_at)).into_response()),
        ReportFormat::Csv => {
            let csv = report_csv(&report, &generated_at);
            let disp = disposition("csv");
            Ok((
                [
                    (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
                    (header::CONTENT_DISPOSITION, disp.as_str()),
                ],
                csv,
            )
                .into_response())
        }
        ReportFormat::Pdf => {
            let bytes = render_report_pdf(&report, &generated_at)?;
            let disp = disposition("pdf");
            Ok((
                [
                    (header::CONTENT_TYPE, "application/pdf"),
                    (header::CONTENT_DISPOSITION, disp.as_str()),
                ],
                bytes,
            )
                .into_response())
        }
    }
}

#[derive(Debug, Deserialize)]
struct ReportQuery {
    #[serde(default)]
    format: Option<String>,
}