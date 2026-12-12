#![cfg(feature = "module-finance")]
//! **WI 534:** `GET /m/finance/books/{b}/export/accountant-package?month=YYYY-MM`
//! — mesačný balík pre účtovníka (ZIP).
//!
//! Strážime akceptačné kritériá karty 534:
//! (a) mesiac validovaný hlasno — zlý formát aj **budúcnosť** sú 400
//!     `export_month_invalid` (jeden menovitý kód pre oba prípady);
//! (b) prázdny mesiac nie je chyba — ZIP s hlavičkami generátorov;
//! (c) **round-trip bajty**: `transactions.csv` / `invoices.csv` /
//!     `invoices.xlsx` v ZIP-e sú bajtovo identické s priamym exportom
//!     (`?format=csv|invoices|xlsx`) tej istej množiny riadkov — balík
//!     volá ten istý `render`, nedáva druhý parser (D-37);
//! (d) prílohy: len živé (`trashed_on IS NULL`, D-09) a len doklady
//!     **žiadaného mesiaca** (dátum dokladu, nie created_at prílohy);
//!     vetva faktúr vedie cez živé nohy `fin_payment_link`;
//! (e) safe names: meno prílohy s `/` alebo `..` sa sanitizuje (žiadne
//!     zakázané znaky v basename, prípona zachovaná), kolízie rieši
//!     prefix ID;
//! (f) práva = tie isté dvere ako `/export` (owner 200,
//!     accountant/reader 403 `not_manager`, nečlen 404 `book_not_found`);
//! (g) čítacia cesta — počty tabuliek pred a po sú rovnaké;
//! (h) hybridné sumy (#5748) prechádzajú existujúcim writerom: v XLSX je
//!     suma ≤ 15 platných cifier numerická, > 15 textová (calamine).
//!
//! Dáta sú syntetické (WI 216). Vzor harnessu:
//! `finance_wi271_invoices_export_rest.rs` a `finance_f18g_attachments.rs`.

use axum::body::Body;
use axum::http::{header, HeaderMap, Method, Request, StatusCode};
use calamine::{open_workbook_from_rs, Data, Reader, Xlsx};
use myhsn_core::identity::DevicePublicKey;
use node::api::SharedStore;
use node::store::Store;
use serde_json::{json, Value};
use std::io::Cursor;
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (vzor `finance_wi271_invoices_export_rest.rs`) ----------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi534-test-media")),
        node::calls::CallsState::off(shared.clone()),
        &node::cors::HttpConfig::default(),
        std::sync::Arc::new(node::roles::AuthConfig::default()),
        node::modules::ModulesConfig::default(),
        std::sync::Arc::new(node::caps::CreateGate::new(node::caps::ChannelsConfig::default())),
    )
}

const DUMMY_PHC: &str = "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHRzYWx0c2ExMg$c2lnbmlnLXNpZ25pZ2wtc2lnbmlnbC1zaWduaWdsLXNpZ25pZ2w";

fn now() -> u64 {
    std::time::UNIX_EPOCH.elapsed().unwrap().as_secs()
}

fn to_hex_local(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn seed_for(name: &str) -> [u8; 32] {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in name.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        h ^= (i as u64).wrapping_add(0x9e37_79b9_7f4a_7c15);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
        *slot = (h >> 24) as u8;
    }
    out
}

fn make_session(shared: &SharedStore, username: &str, seeds: &[&[u8; 32]]) -> ([u8; 32], String) {
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let acc = s.create_account(username, DUMMY_PHC, now()).unwrap();
    for (i, seed) in seeds.iter().enumerate() {
        s.attest_device_key(
            &acc.id,
            &DevicePublicKey::from_seed(seed),
            &format!("zariadenie-{i}"),
            now(),
        )
        .unwrap();
    }
    let token = node::auth::new_session_token();
    s.put_session(
        &node::auth::hash_session_token(&token),
        &acc.id,
        now(),
        3600,
    )
    .unwrap();
    (acc.id, to_hex_local(&token))
}

async fn call_raw(
    app: &axum::Router,
    method: Method,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut builder = Request::builder().method(method.clone()).uri(path);
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    let req = match body {
        Some(b) => {
            builder = builder.header("content-type", "application/json");
            builder.body(Body::from(b.to_string())).unwrap()
        }
        None => builder.body(Body::empty()).unwrap(),
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 24).await.unwrap();
    (status, headers, bytes.to_vec())
}

async fn call(
    app: &axum::Router,
    method: Method,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (status, _headers, bytes) = call_raw(app, method.clone(), path, token, body).await;
    let json = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|e| panic!("nie JSON pre {method} {path}: {e}"))
    };
    (status, json)
}

async fn create_book_as(
    app: &axum::Router,
    shared: &SharedStore,
    username: &str,
) -> (String, String) {
    let (_acc, token) = make_session(shared, username, &[&seed_for(username)]);
    let (status, resp) = call(
        app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        Some(json!({"name": format!("Kniha {username}"), "template": "empty"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha: {resp}");
    (
        resp["book"]["book_id"].as_str().unwrap().to_string(),
        token,
    )
}

async fn add_member(
    app: &axum::Router,
    shared: &SharedStore,
    owner_token: &str,
    book_id: &str,
    username: &str,
    role: &str,
) -> String {
    let (_id, token) = make_session(shared, username, &[&seed_for(username)]);
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(owner_token),
        Some(json!({"account": username, "role": role})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "člen {role}: {body}");
    token
}

async fn make_account(app: &axum::Router, token: &str, book_id: &str, name: &str) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(token),
        Some(json!({"name": name, "type": "checking", "currency": "EUR"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "účet {name}: {body}");
    body["account_id"].as_str().unwrap().to_string()
}

async fn make_txn(
    app: &axum::Router,
    book: &str,
    token: &str,
    account: &str,
    date: &str,
    amount: &str,
    note: &str,
) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book}/transactions"),
        Some(token),
        Some(json!({"account_id": account, "date": date, "amount": amount, "note": note})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "transakcia {date} {amount}: {body}");
    body["tx_id"].as_str().unwrap().to_string()
}

/// Telo faktúry — rovnaký vzor ako `finance_wi271_invoices_export_rest.rs`
/// (položky sú povinné, invariant súčtu M1 #3237).
fn invoice_body(kind: &str, number: &str, date: &str, currency: &str, amount_minor: i64) -> Value {
    json!({
        "kind": kind,
        "number": number,
        "date": date,
        "amount_minor": amount_minor,
        "currency": currency,
        "items": [{
            "seq": 1,
            "description": "Polozka balika",
            "qty_x1000": 1000,
            "unit_price_minor": amount_minor,
        }],
    })
}

async fn make_invoice(app: &axum::Router, token: &str, book_id: &str, body: Value) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/invoices"),
        Some(token),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "faktúra: {resp}");
    resp["invoice_id"].as_str().unwrap().to_string()
}

/// Upload blobu existujúcim `POST /media` (D-24/D-25 — žiadny nový
/// upload mechanizmus) a viazanie na transakciu (WI 58).
async fn post_media(app: &axum::Router, token: &str, payload: &[u8]) -> String {
    let req = Request::builder()
        .method(Method::POST)
        .uri("/media")
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/octet-stream")
        .body(Body::from(payload.to_vec()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED, "upload media");
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    v["id"].as_str().unwrap().to_string()
}

async fn attach(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    tx_id: &str,
    bytes: &[u8],
    name: &str,
) {
    let media_id = post_media(app, token, bytes).await;
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions/{tx_id}/attachments"),
        Some(token),
        Some(json!({"media_id": media_id, "name": name, "mime": "application/pdf"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "attachment_add {name}: {body}");
}

/// `attachment_id` prílohy s daným menom z projekcie.
fn attachment_id_by_name(shared: &SharedStore, book_id: &str, name: &str) -> String {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(
            "SELECT attachment_id FROM fin_attachment WHERE book_id = ?1 AND name = ?2",
            rusqlite::params![book_id, name],
            |r| r.get::<_, String>(0),
        )
        .unwrap_or_else(|e| panic!("príloha {name}: {e}"))
}

/// ZIP rozbalí do pamäte; vráti `(name, bytes)` v poradí záznamov.
fn zip_entries(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes.to_vec())).expect("zip archive");
    (0..archive.len())
        .map(|i| {
            let mut f = archive.by_index(i).unwrap();
            let name = f.name().to_string();
            let mut buf = Vec::new();
            std::io::Read::read_to_end(&mut f, &mut buf).unwrap();
            (name, buf)
        })
        .collect()
}

fn entry<'a>(entries: &'a [(String, Vec<u8>)], name: &str) -> &'a [u8] {
    entries
        .iter()
        .find(|(n, _)| n == name)
        .unwrap_or_else(|| {
            panic!(
                "položka {name} v ZIP-e chýba; je tam: {:?}",
                entries.iter().map(|(n, _)| n).collect::<Vec<_>>()
            )
        })
        .1
        .as_slice()
}

/// Balík pre mesiac; vráti (status, headers, bajty ZIP-u).
async fn package(
    app: &axum::Router,
    book_id: &str,
    month: &str,
    token: &str,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    call_raw(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/export/accountant-package?month={month}"),
        Some(token),
        None,
    )
    .await
}

/// Aktuálny UTC mesiac `YYYY-MM` — nezávislý výpočet (civil_from_days,
/// Hinnant), referenciou brány sú `now_secs` + `iso_from_secs`.
fn current_utc_month() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let days = secs.div_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}")
}

fn q_i64(shared: &SharedStore, sql: &str) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, [], |r| r.get(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
}

/// Počty strážia (g): balík je čítacia cesta.
fn table_counts(shared: &SharedStore) -> Vec<i64> {
    [
        "fin_book",
        "fin_member",
        "fin_account",
        "fin_transaction",
        "fin_payee",
        "fin_invoice",
        "fin_invoice_item",
        "fin_attachment",
        "fin_payment_link",
        "fin_applied_op",
        "fin_projection_meta",
        "media",
    ]
    .iter()
    .map(|t| q_i64(shared, &format!("SELECT COUNT(*) FROM {t}")))
    .collect()
}

// ---------------------------------------------------------------------------
// (a) mesiac: zlý formát aj budúcnosť = 400 `export_month_invalid`
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi534_month_zly_format_400() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book, owner) = create_book_as(&app, &shared, "wi534-badmonth").await;
    for bad in [
        "2026-3", "26-03", "2026-13", "2026-00", "abcd-ef", "202603", "2026-033", "2026-0X",
    ] {
        let (status, _h, bytes) = package(&app, &book, bad, &owner).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "month={bad}");
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            v["code"].as_str(),
            Some("export_month_invalid"),
            "month={bad}: {v}"
        );
    }
    // Absentný parameter nie je tichý východzí mesiac — je to chyba.
    let (status, _h, bytes) = call_raw(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book}/export/accountant-package"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["code"].as_str(), Some("export_month_invalid"), "{v}");
}

#[tokio::test]
async fn wi534_month_buducnost_400_sucasnost_200() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book, owner) = create_book_as(&app, &shared, "wi534-future").await;
    // Budúcnosť: rovnaký menovitý kód ako zlý formát (karta 534).
    let (status, _h, bytes) = package(&app, &book, "2999-01", &owner).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["code"].as_str(), Some("export_month_invalid"));
    assert!(
        v["error"].as_str().unwrap_or_default().contains("budúcnosti"),
        "správa menuje budúcnosť: {v}"
    );
    // Aktuálny mesiac je platný (prázdny mesiac nie je chyba — AC1).
    let this_month = current_utc_month();
    let (status, _h, bytes) = package(&app, &book, &this_month, &owner).await;
    assert_eq!(status, StatusCode::OK, "aktuálny mesiac {this_month}");
    assert_eq!(&bytes[0..2], b"PK", "ZIP magic");
}

// ---------------------------------------------------------------------------
// (b) prázdny mesiac = ZIP s hlavičkami, nie chyba
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi534_przdny_mesiac_zip_s_hlavickami() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book, owner) = create_book_as(&app, &shared, "wi534-empty").await;
    let acc = make_account(&app, &owner, &book, "Bežný").await;
    make_txn(&app, &book, &owner, &acc, "2026-03-05", "10.00", "marec").await;
    make_invoice(
        &app,
        &owner,
        &book,
        invoice_body("issued", "2026-001", "2026-03-10", "EUR", 5000),
    )
    .await;
    // 2020-01: vždy v minulosti, vždy prázdny.
    let (status, _h, bytes) = package(&app, &book, "2020-01", &owner).await;
    assert_eq!(status, StatusCode::OK);
    let entries = zip_entries(&bytes);
    let names: Vec<&str> = entries.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        vec!["transactions.csv", "invoices.csv", "invoices.xlsx"],
        "prázdny mesiac: tri súbory generátorov, žiadne attachments/"
    );
    // Hlavička je tá istá ako priamy export (prvý riadok), dáta nulové.
    let (_s, _h, direct_csv) = call_raw(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book}/export?format=csv"),
        Some(&owner),
        None,
    )
    .await;
    let direct_csv = String::from_utf8_lossy(&direct_csv).into_owned();
    let tx_csv = String::from_utf8_lossy(entry(&entries, "transactions.csv")).into_owned();
    assert_eq!(tx_csv.lines().count(), 1, "prázdny mesiac: len hlavička");
    assert_eq!(tx_csv.lines().next().unwrap(), direct_csv.lines().next().unwrap());
    let (_s, _h, direct_inv) = call_raw(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book}/export?format=invoices"),
        Some(&owner),
        None,
    )
    .await;
    let direct_inv = String::from_utf8_lossy(&direct_inv).into_owned();
    let inv_csv = String::from_utf8_lossy(entry(&entries, "invoices.csv")).into_owned();
    assert_eq!(inv_csv.lines().count(), 1);
    assert_eq!(
        inv_csv.lines().next().unwrap(),
        direct_inv.lines().next().unwrap()
    );
    assert_eq!(&entry(&entries, "invoices.xlsx")[0..2], b"PK");
}

// ---------------------------------------------------------------------------
// (c) round-trip: bajty v ZIP-e == bajty priameho exportu
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi534_roundtrip_bajty_s_priamym_exportom() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book, owner) = create_book_as(&app, &shared, "wi534-roundtrip").await;
    let acc = make_account(&app, &owner, &book, "Bežný").await;
    make_txn(&app, &book, &owner, &acc, "2026-03-05", "10.00", "kawica").await;
    make_txn(&app, &book, &owner, &acc, "2026-03-20", "-250.75", "uctenka").await;
    make_invoice(
        &app,
        &owner,
        &book,
        invoice_body("issued", "2026-001", "2026-03-10", "EUR", 125050),
    )
    .await;
    let (status, headers, bytes) = package(&app, &book, "2026-03", &owner).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get(header::CONTENT_TYPE).unwrap().to_str().unwrap(),
        "application/zip"
    );
    // Meno súboru podľa zvyklosti exportov `book-<id8>-…` (WI 252).
    let id8: String = book.chars().take(8).collect();
    assert_eq!(
        headers.get(header::CONTENT_DISPOSITION).unwrap().to_str().unwrap(),
        format!("attachment; filename=\"book-{id8}-2026-03.zip\"")
    );
    let entries = zip_entries(&bytes);
    for (format, name) in [
        ("csv", "transactions.csv"),
        ("invoices", "invoices.csv"),
        ("xlsx", "invoices.xlsx"),
    ] {
        let (_s, _h, direct) = call_raw(
            &app,
            Method::GET,
            &format!("/m/finance/books/{book}/export?format={format}"),
            Some(&owner),
            None,
        )
        .await;
        assert_eq!(
            entry(&entries, name),
            direct.as_slice(),
            "{name} v ZIP-e sa musí rovnať priamemu exportu bajt po bajtu"
        );
    }
    // Obsah sedí aj vecne: obe transakcie aj faktúra sú v súboroch.
    let tx_csv = String::from_utf8_lossy(entry(&entries, "transactions.csv")).into_owned();
    assert!(tx_csv.contains("kawica") && tx_csv.contains("uctenka"));
    let inv_csv = String::from_utf8_lossy(entry(&entries, "invoices.csv")).into_owned();
    assert!(inv_csv.contains("2026-001"));
}

// ---------------------------------------------------------------------------
// (d) prílohy: len živé, len mesiac dokladu (transakcia aj faktúra)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi534_prilohy_len_live_a_len_mesiaca() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book, owner) = create_book_as(&app, &shared, "wi534-attachments").await;
    let acc = make_account(&app, &owner, &book, "Bežný").await;
    // A: transakcia marca + príloha → DÔLEŽITÁ
    let tx_a = make_txn(&app, &book, &owner, &acc, "2026-03-05", "10.00", "marcová").await;
    attach(&app, &owner, &book, &tx_a, b"MAREC-BLOB", "receipt.pdf").await;
    // B: transakcia februára + príloha → MIMO (iný mesiac dokladu)
    let tx_b = make_txn(&app, &book, &owner, &acc, "2026-02-15", "20.00", "febrová").await;
    attach(&app, &owner, &book, &tx_b, b"FEB-BLOB", "february.pdf").await;
    // C: transakcia marca + príloha, potom kôš → MIMO (D-09)
    let tx_c = make_txn(&app, &book, &owner, &acc, "2026-03-06", "5.00", "mazaná").await;
    attach(&app, &owner, &book, &tx_c, b"TRASH-BLOB", "trashed.pdf").await;
    let trashed_id = attachment_id_by_name(&shared, &book, "trashed.pdf");
    let (status, _b) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book}/attachments/{trashed_id}"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "kôš prílohy (D-09)");
    // D: transakcia februára viazaná na **marcovú faktúru** platobným
    //    linkom + príloha → DÔLEŽITÁ cez vetvu faktúr (dátum dokladu).
    let inv = make_invoice(
        &app,
        &owner,
        &book,
        invoice_body("issued", "2026-002", "2026-03-11", "EUR", 7000),
    )
    .await;
    let tx_d =
        make_txn(&app, &book, &owner, &acc, "2026-02-20", "70.00", "úhrada z februára").await;
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book}/payment-links"),
        Some(&owner),
        Some(json!({"tx_id": tx_d, "invoice_id": inv, "amount_minor": 7000, "currency": "EUR"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "payment link: {body}");
    attach(&app, &owner, &book, &tx_d, b"VIA-BLOB", "via.pdf").await;

    let (status, _h, bytes) = package(&app, &book, "2026-03", &owner).await;
    assert_eq!(status, StatusCode::OK);
    let entries = zip_entries(&bytes);
    let mut att_names: Vec<String> = entries
        .iter()
        .map(|(n, _)| n.clone())
        .filter(|n| n.starts_with("attachments/"))
        .collect();
    // Poradie v ZIP-e je podľa `attachment_id` (UUID → náhoda), preto sa
    // množina porovnáva triedene, nie ako poradie záznamov.
    att_names.sort();
    assert_eq!(
        att_names,
        vec!["attachments/receipt.pdf", "attachments/via.pdf"],
        "živé prílohy mesiacových dokladov; february.pdf (iný mesiac) \
         a trashed.pdf (kôš) sú von"
    );
    assert_eq!(entry(&entries, "attachments/receipt.pdf"), b"MAREC-BLOB");
    assert_eq!(entry(&entries, "attachments/via.pdf"), b"VIA-BLOB");
}

// ---------------------------------------------------------------------------
// (e) safe names: `/` a `..` v mene prílohy, kolízie prefixom ID
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi534_safe_names_a_kolizie() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book, owner) = create_book_as(&app, &shared, "wi534-safenames").await;
    let acc = make_account(&app, &owner, &book, "Bežný").await;
    let tx = make_txn(&app, &book, &owner, &acc, "2026-03-05", "1.00", "mená").await;
    // Cesta von z adresára (`../..`) a dvojitá bodka v mene.
    attach(&app, &owner, &book, &tx, b"1", "../../etc/passwd").await;
    attach(&app, &owner, &book, &tx, b"2", "report..final.pdf").await;
    // Kolízia: dva rôzne bloby s **identickým** menom — druhé meno
    // musí dostať prefix ID, nesmie prepísať prvé.
    attach(&app, &owner, &book, &tx, b"3", "stary.pdf").await;
    attach(&app, &owner, &book, &tx, b"4", "stary.pdf").await;
    let (status, _h, bytes) = package(&app, &book, "2026-03", &owner).await;
    assert_eq!(status, StatusCode::OK);
    let entries = zip_entries(&bytes);
    let att: Vec<(String, Vec<u8>)> = entries
        .into_iter()
        .filter(|(n, _)| n.starts_with("attachments/"))
        .collect();
    assert_eq!(att.len(), 4, "štyri prílohy, žiadna sa nespája: {att:?}");
    for (name, _) in &att {
        let base = name.strip_prefix("attachments/").unwrap();
        assert!(!base.is_empty());
        assert!(!base.contains(".."), "'..' v basename: {name}");
        assert!(
            !base.contains('/') && !base.contains('\\'),
            "lomitko v basename: {name}"
        );
        assert!(
            base
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.'),
            "nebezpečný znak v basename: {name}"
        );
        // najviac jedna bodka — oddeľovač prípony
        assert!(base.matches('.').count() <= 1, "dve bodky v basename: {name}");
    }
    // Prípona sa zachovala.
    assert!(att.iter().any(|(n, _)| n.ends_with(".pdf")));
    // Kolízu rieši prefix ID: druhá "stary.pdf" má basename začínajúci
    // 8 hex znakmi + '-' (prefix attachment_id).
    let prefixed = att.iter().any(|(n, _)| {
        let base = n.strip_prefix("attachments/").unwrap();
        base.len() > 9
            && &base[8..9] == "-"
            && base[..8].chars().all(|c| c.is_ascii_hexdigit())
    });
    assert!(prefixed, "kolíziu rieši prefix ID: {att:?}");
}

// ---------------------------------------------------------------------------
// (f) práva: tie isté dvere ako `/export`
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi534_prava_rovnake_dvere_ako_export() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book, owner) = create_book_as(&app, &shared, "wi534-rights").await;
    let reader = add_member(&app, &shared, &owner, &book, "wi534-reader", "reader").await;
    let accountant =
        add_member(&app, &shared, &owner, &book, "wi534-accountant", "accountant").await;
    let (_id, outsider) =
        make_session(&shared, "wi534-outsider", &[&seed_for("wi534-outsider")]);
    // Nečlen: 404 `book_not_found` — ten istý kód ako na všetkých
    // dátových cestách modulu (D-64: druhý názov tej istej pravdy
    // nepovolený).
    let (status, _h, bytes) = package(&app, &book, "2026-03", &outsider).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["code"].as_str(), Some("book_not_found"), "{v}");
    // Člen bez práva `export`: 403 `not_manager` — rovnaké ako priamy
    // export (rozhodnutie WI 252: export je správa knihy).
    for token in [&reader, &accountant] {
        let (status, _h, bytes) = package(&app, &book, "2026-03", token).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["code"].as_str(), Some("not_manager"), "{v}");
    }
    // Vlastník: 200.
    let (status, _h, _b) = package(&app, &book, "2026-03", &owner).await;
    assert_eq!(status, StatusCode::OK);
}

// ---------------------------------------------------------------------------
// (g) čítacia cesta: počty pred a po
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi534_citacia_cesta_nic_nezapisuje() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book, owner) = create_book_as(&app, &shared, "wi534-readonly").await;
    let acc = make_account(&app, &owner, &book, "Bežný").await;
    let tx = make_txn(&app, &book, &owner, &acc, "2026-03-05", "10.00", "x").await;
    attach(&app, &owner, &book, &tx, b"BLOB", "receipt.pdf").await;
    let before = table_counts(&shared);
    let (status, _h, _b) = package(&app, &book, "2026-03", &owner).await;
    assert_eq!(status, StatusCode::OK);
    let after = table_counts(&shared);
    assert_eq!(before, after, "balík je čítacia cesta — počty sa hýbu");
}

// ---------------------------------------------------------------------------
// (h) hybridné sumy (#5748) cez existujúci XLSX writer
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi534_hybridne_sumy_v_xlsx() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book, owner) = create_book_as(&app, &shared, "wi534-hybrid").await;
    let acc = make_account(&app, &owner, &book, "Bežný").await;
    // 6 platných cifier → numerická bunka; 16 cifier → textová bunka
    // (rozhodnutie #5748, hranica 15 — definícia žije vo WI 352, tu sa
    // len overuje, že balík používa ten istý writer).
    make_txn(&app, &book, &owner, &acc, "2026-03-05", "1250.50", "male").await;
    make_txn(&app, &book, &owner, &acc, "2026-03-06", "90071992547409.93", "obri").await;
    let (status, _h, bytes) = package(&app, &book, "2026-03", &owner).await;
    assert_eq!(status, StatusCode::OK);
    let entries = zip_entries(&bytes);
    let mut workbook: Xlsx<_> =
        open_workbook_from_rs(Cursor::new(entry(&entries, "invoices.xlsx"))).unwrap();
    let cells: Vec<Data> = workbook
        .worksheet_range("Transakcie")
        .expect("list Transakcie")
        .rows()
        .flatten()
        .cloned()
        .collect();
    let has_string = cells
        .iter()
        .any(|c| matches!(c, Data::String(s) if s == "90071992547409.93"));
    let has_number = cells.iter().any(|c| match c {
        Data::Float(f) => (*f - 1250.5).abs() < 1e-9,
        _ => false,
    });
    assert!(
        has_string,
        "suma s 16 platnými ciframi musí byť textová bunka (#5748)"
    );
    assert!(
        has_number,
        "suma s ≤ 15 platnými ciframi musí byť numerická bunka (#5748)"
    );
}