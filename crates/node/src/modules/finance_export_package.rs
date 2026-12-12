//! **WI 534:** REST `GET /m/finance/books/{b}/export/accountant-package?month=YYYY-MM`
//! — **mesačný balík pre účtovníka** ako ZIP:
//!
//! * `transactions.csv` — cez existujúci writer WI 225 (`render(Csv)`),
//! * `invoices.csv` — cez existujúci writer WI 271/282 (`render(Invoices)`),
//! * `invoices.xlsx` — cez existujúci writer WI 352 (`render(Xlsx)`); ten
//!   píše **dva listy** (Transakcie + Faktúry) — rezanie listov by bola
//!   nová logika (D-37), meno položky drží kartu 534 a obsah listov je
//!   vlastnosť generátora,
//! * `attachments/<safe_name>` — média **triedy 3** viazané na doklady
//!   žiadaného mesiaca, živé (nie kôš).
//!
//! # Žiadny druhý parser, žiadne druhé pravidlá (D-37)
//! Súbory v ZIP-e vznikajú **tým istým `render`**, čo volá priamy
//! `?format=…` — bajtovo identicky pre tú istú množinu riadkov (round-trip
//! test 534 to porovnáva). Hybridné sumy (rozhodnutie #5748: ≤ 15 platných
//! cifier numericky, inak text) žijú v writeroch a druhú definíciu tu
//! nedávame; `f64` mimo neho nevzniká. Práva sú **tie isté dvere**:
//! `require_manager(…, "export")` = Vlastník + Správca, nečlen 404
//! `book_not_found`, ostatní 403 `not_manager` (rozhodnutie WI 252: export
//! je správa knihy).
//!
//! # Prílohy mesiaca: podľa DÁTUMU dokladu, nie created_at prílohy
//! Karta 534 ponecháva voľbu; voľba je **dátum dokladu** (`fin_transaction.
//! date` / `fin_invoice.date` v žiadanom mesiaci), pretože balík je
//! **účtovné obdobie**: doklad patrí obdobiu, v ktorú sa stal, aj keď sa
//! príloha nahrala neskôr (pokladový doklad skenovaný v ďalší mesiac).
//! Filter podľa `fin_attachment.created_at` by dostal do balíka prílohy k
//! dokladom, ktoré v `transactions.csv`/`invoices.csv` **nie sú** —
//! konzistencia balíka by rozpadla. Podmienky: príloha živá
//! (`trashed_on IS NULL`, D-09) aj doklad živý; vetva faktúr vedie cez
//! živé nohy `fin_payment_link` (faktúra nemá priamu prílohu — väzba
//! `fin_attachment` existuje len na transakciu, WI 58). Chýbajúci blob na
//! disku je preskočený s `tracing::warn` (jednorazová porucha nesmie
//! účtovníkovi odobrať celý balík; priamy `GET /media/{id}` hlási tú istú
//! pravdu 404).
//!
//! # Mesiac
//! `month=YYYY-MM` je **parameter** — obsah balíka závisí len od neho, nie
//! od hodiny na uzle. Hodiny brána vidí jedine na to, aby **budúcnosť**
//! odmietla: zlý formát aj budúci mesiac sú 400 `export_month_invalid`
//! (karta 534 chce jeden menovitý kód pre oba prípady). Referenciou
//! budúcnosti je aktuálny **UTC** mesiac (`now_secs` + `iso_from_secs` —
//! rovnaký zdroj ako reminders, žiadny chrono).
//!
//! # Mená položiek v ZIP
//! Mená príloh pochádzajú z `fin_attachment.name` — voľný text od klienta.
//! Položka v ZIP smie v basename mať len `[A-Za-z0-9._-]`: ostatné znaky
//! (vrátane `/` a control chars) idú na `_`, `..` vzniknúť nemôže (bodka
//! je najviac jedna, ako oddeľovač prípony), prípona sa zachová
//! (≤ 16 znakov), stem ≤ 80 znakov. Kolízie mien rieši prefix
//! `attachment_id` (najprv 8 znakov, potom celé id — UUID je unikátne,
//! takže tretí kandidát nastane vždy).
//!
//! # Čítacia cesta
//! Žiadny `INSERT`, žiadny `fin.op`, žiadna migrácia, žiadny bump verzií —
//! route len číta projekciu a bloby z média vrstvy (rovnaká cesta k
//! `<media_dir>/<id>.bin` ako v `finance_att_backup`). ZIP píše `zip`
//! 2.x s features `deflate` — tá istá závislosť, čo už používa
//! `calls/manager.rs`; WI 534 ju len presúva do zdieľaných závislostí a
//! **nepridáva žiadnu novú** (licenčná brána F16).

use std::collections::BTreeSet;
use std::io::{Cursor, Write as _};

use axum::body::Body;
use axum::extract::{Path as AxPath, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use rusqlite::params;
use serde::Deserialize;

use crate::api::ApiError;

use super::finance;
use super::finance_book_export::{export_failed, read_snapshot, render, ExportFormat};
use super::ModuleRouterState;

// ---------------------------------------------------------------------------
// routa
// ---------------------------------------------------------------------------

pub fn router() -> Router<ModuleRouterState> {
    Router::new().route(
        "/m/finance/books/{b}/export/accountant-package",
        get(accountant_package),
    )
}

#[derive(Debug, Deserialize)]
struct PackageQuery {
    /// `YYYY-MM` — povinný parameter; absentný mesiac nie je tichý
    /// východzí stav, je to tá istá chyba ako zlý formát.
    month: Option<String>,
}

async fn accountant_package(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    AxPath(book_id): AxPath<String>,
    Query(q): Query<PackageQuery>,
) -> Result<Response, ApiError> {
    // (1) **Práva skôr než práca** — rovnaké dvere ako `/export`
    //     (WI 252): nečlen 404 `book_not_found`, rola bez práva
    //     403 `not_manager`.
    {
        let store = crate::api::lock(&st.store);
        let who = finance::caller(&store, &headers)?;
        finance::require_manager(&store, &book_id, &who.account, "export")?;
    }
    // (2) Mesiac: formát + budúcnosť, hlasne jedným kódom.
    let (year, month, month_s) = parse_month(q.month.as_deref())?;
    // (3) Čítanie: jediná práca s úložňou je SELECT (rovnaký vzor ako
    //     `/export` — zámok držíme len počas neho).
    let mut snap = {
        let store = crate::api::lock(&st.store);
        read_snapshot(store.read_conn(), &book_id)?
    };
    snap.retain_month(year, month);
    // (4) Súbory cez existujúce editory — bajtovo identické s priamym
    //     exportom tej istej množiny riadkov.
    let transactions = render(ExportFormat::Csv, &snap)?;
    let invoices_csv = render(ExportFormat::Invoices, &snap)?;
    let invoices_xlsx = render(ExportFormat::Xlsx, &snap)?;
    // (5) Prílohy mesiaca: projekcia + bloby z média vrstvy.
    let attachments = {
        let store = crate::api::lock(&st.store);
        read_attachments(store.read_conn(), &book_id, &month_s)?
    };
    let (body, attachment_count) = build_zip(
        transactions,
        invoices_csv,
        invoices_xlsx,
        &st,
        &attachments,
    )?;
    let (txns, invoices) = snap.counts();
    tracing::info!(
        book_id = %book_id,
        month = %month_s,
        txns = txns,
        invoices = invoices,
        attachments = attachment_count,
        "mesačný balík pre účtovníka vygenerovaný (WI 534 — čítacia cesta)"
    );
    // Meno súboru podľa zvyklosti exportov `book-<id8>-…` (WI 252):
    // `book_id` je UUID overené bránou, hlavičku nemožno vystrihnúť.
    let id8: String = book_id.chars().take(8).collect();
    let name = format!("book-{id8}-{month_s}.zip");
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/zip")
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{name}\""),
        )
        .body(Body::from(body))
        .map_err(|e| export_failed(format!("hlavička odpovede: {e}")))
}

// ---------------------------------------------------------------------------
// mesiac
// ---------------------------------------------------------------------------

fn month_invalid(detail: &str) -> ApiError {
    ApiError::coded(
        StatusCode::BAD_REQUEST,
        format!("month {detail} — očakávaný tvar YYYY-MM (mesiac 01..12)"),
        "export_month_invalid",
    )
}

/// Parsuj `month=YYYY-MM`: presne 7 znakov, číslice, mesiac 01..12, nie
/// v budúcnosti. Zlý formát aj budúcnosť = 400 `export_month_invalid`
/// (karta 534: rovnaký menovitý kód pre oba prípady).
fn parse_month(raw: Option<&str>) -> Result<(i64, u32, String), ApiError> {
    let Some(raw) = raw else {
        return Err(month_invalid("chýba"));
    };
    let b = raw.as_bytes();
    let digits = |r: &[u8]| r.iter().all(u8::is_ascii_digit);
    if b.len() != 7 || b[4] != b'-' || !(digits(&b[0..4]) && digits(&b[5..7])) {
        return Err(month_invalid(&format!("'{raw}'")));
    }
    let year: i64 = raw[..4].parse().map_err(|_| month_invalid(&format!("'{raw}'")))?;
    let month: u32 = raw[5..7].parse().map_err(|_| month_invalid(&format!("'{raw}'")))?;
    if !(1..=12).contains(&month) {
        return Err(month_invalid(&format!("'{raw}'")));
    }
    // Budúcnosť: referenciou je aktuálny UTC mesiac. Obsah balíka pritom
    // určuje len parameter — hodiny slúžia odmietnutiu, nie výberu.
    let today = finance::rest_accounts::iso_from_secs(crate::api::now_secs() as i64);
    if raw > &today[..7] {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            format!("month '{raw}' je v budúcnosti (referencia: aktuálny mesiac)"),
            "export_month_invalid",
        ));
    }
    Ok((year, month, raw.to_string()))
}

// ---------------------------------------------------------------------------
// prílohy mesiaca
// ---------------------------------------------------------------------------

/// Živé prílohy (trieda 3, kôš von podľa D-09) viazané na živé doklady
/// žiadaného mesiaca — transakcie priamo, faktúry cez živé nohy
/// `fin_payment_link`. Poradie `attachment_id` = deterministický ZIP aj
/// bez ohľadu na poradie riadkov z indexu.
const SQL_PACKAGE_ATTACHMENTS: &str = "SELECT a.attachment_id, a.name, a.media_id \
     FROM fin_attachment a \
     WHERE a.book_id = ?1 AND a.trashed_on IS NULL \
       AND (EXISTS (SELECT 1 FROM fin_transaction t \
                    WHERE t.book_id = a.book_id AND t.tx_id = a.tx_id \
                      AND t.trashed_on IS NULL AND substr(t.date, 1, 7) = ?2) \
            OR EXISTS (SELECT 1 FROM fin_payment_link l \
                       JOIN fin_invoice i \
                         ON i.book_id = l.book_id AND i.invoice_id = l.invoice_id \
                       WHERE l.book_id = a.book_id AND l.tx_id = a.tx_id \
                         AND l.trashed_on IS NULL AND i.trashed_on IS NULL \
                         AND substr(i.date, 1, 7) = ?2)) \
     ORDER BY a.attachment_id";

struct AttachmentRow {
    id: String,
    name: String,
    media_id: String,
}

fn read_attachments(
    conn: &rusqlite::Connection,
    book_id: &str,
    month: &str,
) -> Result<Vec<AttachmentRow>, ApiError> {
    let mut stmt = conn
        .prepare(SQL_PACKAGE_ATTACHMENTS)
        .map_err(|e| export_failed(format!("dotaz príloh: {e}")))?;
    let rows = stmt
        .query_map(params![book_id, month], |r| {
            Ok(AttachmentRow {
                id: r.get(0)?,
                name: r.get(1)?,
                media_id: r.get(2)?,
            })
        })
        .map_err(|e| export_failed(format!("dotaz príloh: {e}")))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| export_failed(format!("dotaz príloh: {e}")))
}

/// Bezpečný basename položky v ZIP: len `[A-Za-z0-9._-]`, najviac jedna
/// bodka (oddeľovač prípony), takže `/`, `..` ani control chars nemôžu
/// vzniknúť; prípona sa zachová (≤ 16 znakov), stem ≤ 80 znakov.
fn sanitize_name(raw: &str) -> String {
    let (stem, ext) = match raw.rfind('.') {
        Some(i) if i > 0 => (&raw[..i], Some(&raw[i + 1..])),
        _ => (raw, None),
    };
    let keep = |s: &str| -> String {
        s.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    };
    let mut out: String = keep(stem).chars().take(80).collect();
    if let Some(e) = ext {
        let e: String = keep(e).chars().take(16).collect();
        if !e.is_empty() {
            out.push('.');
            out.push_str(&e);
        }
    }
    if out.is_empty() {
        return "priloha".to_string();
    }
    out
}

/// Meno položky `attachments/` bez kolízií: keď sanizované meno zaberie,
/// prefixuje sa `attachment_id` (karta 534: kolízie rieši prefix ID).
/// UUID je unikátne, takže tretí kandidát nastane vždy.
fn unique_entry_name(raw: &str, attachment_id: &str, used: &mut BTreeSet<String>) -> String {
    let base = sanitize_name(raw);
    let id8: String = attachment_id.chars().take(8).collect();
    for candidate in [base.clone(), format!("{id8}-{base}"), format!("{attachment_id}-{base}")] {
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
    base
}

// ---------------------------------------------------------------------------
// ZIP
// ---------------------------------------------------------------------------

/// Zloží ZIP do pamäte. Poradie položiek je deterministické:
/// `transactions.csv`, `invoices.csv`, `invoices.xlsx`, potom prílohy
/// podľa `attachment_id`. Chýbajúci blob na disku je preskočený s warnom
/// (hlavička modulu). Vracia `(bajty, počet pridaných príloh)`.
fn build_zip(
    transactions: Vec<u8>,
    invoices_csv: Vec<u8>,
    invoices_xlsx: Vec<u8>,
    st: &ModuleRouterState,
    attachments: &[AttachmentRow],
) -> Result<(Vec<u8>, usize), ApiError> {
    let mut buf = Cursor::new(Vec::new());
    let mut written = 0usize;
    {
        let mut zw = zip::ZipWriter::new(&mut buf);
        // Deterministický záznam: bez feature `time` má zip 2.x pevný
        // `last_modified` (1980-01-01), takže balík tej istej datasety je
        // opakovateľný bajt po bajte.
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        let mut used: BTreeSet<String> = BTreeSet::new();
        for (name, bytes) in [
            ("transactions.csv", transactions),
            ("invoices.csv", invoices_csv),
            ("invoices.xlsx", invoices_xlsx),
        ] {
            zw.start_file(name, opts)
                .map_err(|e| export_failed(format!("ZIP {name}: {e}")))?;
            zw.write_all(&bytes)
                .map_err(|e| export_failed(format!("ZIP {name}: {e}")))?;
        }
        for att in attachments {
            // Bloby žijú v média vrstve ako `<dir>/<media_id>.bin`
            // (rovnaká cesta ako `finance_att_backup::att_blob_path`).
            let path = st.media_rt.dir.join(format!("{}.bin", att.media_id));
            let bytes = match std::fs::read(&path) {
                Ok(b) => b,
                Err(e) => {
                    tracing::warn!(
                        attachment_id = %att.id,
                        media_id = %att.media_id,
                        "príloha mesiaca chýba na disku — preskočená ({e})"
                    );
                    continue;
                }
            };
            let entry =
                format!("attachments/{}", unique_entry_name(&att.name, &att.id, &mut used));
            zw.start_file(&entry, opts)
                .map_err(|e| export_failed(format!("ZIP {entry}: {e}")))?;
            zw.write_all(&bytes)
                .map_err(|e| export_failed(format!("ZIP {entry}: {e}")))?;
            written += 1;
        }
        zw.finish()
            .map_err(|e| export_failed(format!("ZIP finish: {e}")))?;
    }
    Ok((buf.into_inner(), written))
}