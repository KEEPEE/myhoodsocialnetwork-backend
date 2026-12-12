#![cfg(feature = "module-finance")]
//! **WI 375 (nadväzuje na 340, rozhodnutie riaditeľa na #4416, variant C):**
//! PDF faktúry **v koši** sa vraca ďalej (200, parita s detailom — D-37), ale
//! dokument o koši musí hovoriť. Poslať PDF z koša bez stopy znamená poslať
//! doklad, ktorý vyzerá ako platný.
//!
//! Čo tento súbor dokazuje:
//! 1. faktúra v koši → extrahovaný text obsahuje marker **„ZMAZANÁ FAKTÚRA“**
//!    a riadok v hlavičke s **dátumom zmazania** (formát masky knihy);
//! 2. živá faktúra → marker **nie je** (test by prešiel aj keby sa marker
//!    kreslil vždy — preto je tento test nevyhnutný, nie ozdobný);
//! 3. marker je na **každej** strane (viacstranový doklad: počet výskytov sa
//!    rovná počtu strán, merané lopdf, nie tvrdením);
//! 4. doklad ostáva **platným dokladom** čo do náležitostí: 200,
//!    `application/pdf`, `Spolu`/`Zostatok`/VS stále prítomné — marker nič
//!    z templateu neuberá;
//! 5. generovanie je **stále čisté** (D-09): dva dopyty = zhodné bajty,
//!    `fin_applied_op` sa nepohne.
//!
//! Vzor harnessu: `wi340_invoice_pdf.rs` (pomôcky zámerne identické, D-37
//! platí pre produkciu; v testoch sa kópiu neodstraňuje — each súbor musí
//! ísť sám, lebo CI menuje binárky menom, D-74).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use lopdf::Document;
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `wi340_invoice_pdf.rs`) ------------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi375-test-media")),
        node::calls::CallsState::off(shared.clone()),
        &node::cors::HttpConfig::default(),
        std::sync::Arc::new(node::roles::AuthConfig::default()),
        node::modules::ModulesConfig::default(),
        std::sync::Arc::new(node::caps::CreateGate::new(
            node::caps::ChannelsConfig::default(),
        )),
    )
}

const DUMMY_PHC: &str = "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHRzYWx0c2ExMg$c2lnbmlnLXNpZ25pZ2wtc2lnbmlnbC1zaWduaWdsLXNpZ25pZ2w";

fn now() -> u64 {
    std::time::UNIX_EPOCH
        .elapsed()
        .expect("system clock")
        .as_secs()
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
    s.put_session(&node::auth::hash_session_token(&token), &acc.id, now(), 3600)
        .unwrap();
    (acc.id, to_hex(&token))
}

async fn call(
    app: &axum::Router,
    method: Method,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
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
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 22).await.unwrap();
    let json: Value = if bytes.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(e) => panic!("nie JSON pre {path} (status {status}): {e}"),
        }
    };
    (status, json)
}

/// Surová PDF odpoveď + content-type — PDF nie je JSON a test potrebuje obe.
async fn call_pdf(
    app: &axum::Router,
    path: &str,
    token: Option<&str>,
) -> (StatusCode, Option<String>, Vec<u8>) {
    let mut builder = Request::builder().method(Method::GET).uri(path);
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    let resp = app.clone().oneshot(builder.body(Body::empty()).unwrap()).await.unwrap();
    let status = resp.status();
    let ctype = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 22).await.unwrap();
    (status, ctype, bytes.to_vec())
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

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, p, |r| r.get(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
}

// --- doménové pomôcky -------------------------------------------------------

/// `(book_id, token)` — Vlastník; default maska dátumu je `YYYY-MM-DD`
/// (rovnaké meranie má WI 340).
async fn book(app: &axum::Router, shared: &SharedStore, name: &str) -> (String, String) {
    let seed = seed_for(&format!("book-{name}"));
    let (_owner_id, token) = make_session(shared, &format!("owner-{name}"), &[&seed]);
    let (status, resp) = call(
        app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        Some(json!({"name": name, "template": "empty"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha sa má vytvoriť: {resp}");
    (resp["book"]["book_id"].as_str().unwrap().to_string(), token)
}

async fn make_payee(app: &axum::Router, token: &str, book_id: &str, name: &str) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/payees"),
        Some(token),
        Some(json!({"name": name})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "príjemca {name}: {body}");
    body["payee_id"].as_str().expect("payee_id").to_string()
}

/// Faktúra `issued` (EUR) s `n_items` položkami, ktorých súčet je presne
/// `amount_minor` (invariant WI 262: súčet nôh = suma). Zvyšok po delení ide
/// na poslednú nohu, aby súčet sedel bez zaokrúhľovacej chyby.
async fn make_invoice(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    payee_id: &str,
    number: &str,
    n_items: i64,
    amount_minor: i64,
) -> String {
    assert!(n_items >= 1 && amount_minor >= n_items, "pomôcka: nohy po 1 cente");
    let base = amount_minor / n_items;
    let mut sum = 0i64;
    let items: Vec<Value> = (1..=n_items)
        .map(|i| {
            let price = if i == n_items { amount_minor - sum } else { base };
            sum += price;
            json!({"seq": i, "description": format!("Položka {i:03}"), "qty_x1000": 1_000,
                   "unit_price_minor": price})
        })
        .collect();
    assert_eq!(sum, amount_minor, "nohy musia súhlasiť so sumou (WI 262)");
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/invoices"),
        Some(token),
        Some(json!({
            "kind": "issued",
            "number": number,
            "date": "2026-01-05",
            "due_date": "2026-02-15",
            "counterparty_id": payee_id,
            "amount_minor": amount_minor,
            "currency": "EUR",
            "items": items,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "faktúra {number}: {body}");
    body["invoice_id"].as_str().expect("invoice_id").to_string()
}

/// **Koš F18c** ide dverami, ktoré má FE/operátor: `invoice_update` s
/// `trashed_on` = dátum (nie `DELETE`, D-09). Test preto netvrdí nič o
/// priamom UPDATE — mieri na skutočnú cestu.
fn pdf_url(book_id: &str, invoice_id: &str) -> String {
    format!("/m/finance/books/{book_id}/invoices/{invoice_id}/pdf")
}

/// Text extrahuje **cudzím parserom** (lopdf), nie tým, čo PDF zostavil —
/// inak by test potvrdzoval vlastný výstup (rovnaké meranie ako WI 340).
fn extract_text(bytes: &[u8]) -> String {
    let doc = Document::load_mem(bytes).expect("PDF sa musí dať parsenúť (lopdf)");
    let pages: Vec<u32> = doc.get_pages().keys().copied().collect();
    assert!(!pages.is_empty(), "PDF musí mať aspoň jednu stránku");
    doc.extract_text(&pages).expect("text musí byť strojovo extrahovateľný")
}

fn page_count(bytes: &[u8]) -> usize {
    Document::load_mem(bytes).expect("parsenie").get_pages().len()
}

// ---------------------------------------------------------------------------
// 1) faktúra v koši: marker + riadok v hlavičke s dátumom zmazania
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi375_pdf_trashed_obsahuje_marker_a_datum_zmazania() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi375-kos").await;
    let payee = make_payee(&app, &token, &book_id, "Acme s.r.o.").await;
    let inv = make_invoice(&app, &token, &book_id, &payee, "2026-0101", 3, 300).await;

    // koš dverami, ktoré má FE/operátor: `invoice_update` s `trashed_on`
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/invoices/{inv}"),
        Some(&token),
        Some(json!({"trashed_on": "2026-11-30"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "kos faktúry: {body}");
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_invoice WHERE book_id = ?1 AND invoice_id = ?2 \
             AND trashed_on = '2026-11-30'",
            &[&book_id.as_str(), &inv.as_str()]
        ),
        1,
        "faktúra musí byť skutočne v koši, inak test testuje nič"
    );

    let (status, ctype, bytes) = call_pdf(&app, &pdf_url(&book_id, &inv), Some(&token)).await;
    // **200** — parita s detailom (rozhodnutie #4416, variant C): koš
    // neznamená 404 ani 409, doklad sa poslať dá. Len musí byť označený.
    assert_eq!(status, StatusCode::OK, "PDF z koša sa vráti 200");
    assert_eq!(ctype.as_deref(), Some("application/pdf"), "content-type");
    let text = extract_text(&bytes);
    assert!(
        text.contains("ZMAZANÁ FAKTÚRA"),
        "marker chýba v extrahovanom texte: {text:?}"
    );
    // Riadok v hlavičke s dátumom zmazania — maska knihy (YYYY-MM-DD),
    // teda tá istá konvencia ako dátum vystavenia (D-37).
    assert!(
        text.contains("DOKLAD ZMAZANÝ 2026-11-30"),
        "riadok s dátumom zmazania chýba: {text:?}"
    );
}

// ---------------------------------------------------------------------------
// 2) živá faktúra: marker NIE (bez tohto testu by kreslil marker vždy)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi375_pdf_ziva_faktura_marker_neobsahuje() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi375-ziva").await;
    let payee = make_payee(&app, &token, &book_id, "Beta s.r.o.").await;
    let inv = make_invoice(&app, &token, &book_id, &payee, "2026-0102", 3, 300).await;

    let (status, _, bytes) = call_pdf(&app, &pdf_url(&book_id, &inv), Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    let text = extract_text(&bytes);
    assert!(
        !text.contains("ZMAZANÁ FAKTÚRA"),
        "živá faktúra nesmie mať marker: {text:?}"
    );
    assert!(
        !text.contains("DOKLAD ZMAZANÝ"),
        "živá faktúra nesmie mať riadok o koši: {text:?}"
    );
    // a zároveň je to stále doklad — test nesmie prejsť preto, že PDF je prázdny
    assert!(text.contains("FAKTÚRA") && text.contains("Číslo: 2026-0102"), "{text:?}");
}

// ---------------------------------------------------------------------------
// 3) marker je na KAŽDEJ strane (počet výskytov = počet strán, merané)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi375_pdf_marker_na_kazdej_strane() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi375-strany").await;
    let payee = make_payee(&app, &token, &book_id, "Delta s.r.o.").await;
    // 60 položiek po 1 cente: template sa nezmestí na jednu A4
    let inv = make_invoice(&app, &token, &book_id, &payee, "2026-0103", 60, 60).await;

    let (status, _, bytes) = call_pdf(&app, &pdf_url(&book_id, &inv), Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    let pages = page_count(&bytes);
    assert!(pages >= 2, "viacstranový doklad má aspoň 2 strany, je ich {pages}");

    let (status2, _, bytes_trashed) = {
        let (s, b) = call(
            &app,
            Method::PUT,
            &format!("/m/finance/books/{book_id}/invoices/{inv}"),
            Some(&token),
            Some(json!({"trashed_on": "2026-12-01"})),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "kos: {b}");
        call_pdf(&app, &pdf_url(&book_id, &inv), Some(&token)).await
    };
    assert_eq!(status2, StatusCode::OK);
    assert_eq!(page_count(&bytes_trashed), pages, "koš nesmie meniť stránkovanie");

    let text = extract_text(&bytes_trashed);
    let hits = text.matches("ZMAZANÁ FAKTÚRA").count();
    assert_eq!(hits, pages, "marker musí byť na každej strane ({pages}): {text:?}");
}

// ---------------------------------------------------------------------------
// 4) marker nič neuberá: doklad v koši má stále náležitosti (D-179)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi375_pdf_kos_neberie_nalezitosti() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi375-nalezitosti").await;
    let payee = make_payee(&app, &token, &book_id, "Epsilon s.r.o.").await;
    let inv = make_invoice(&app, &token, &book_id, &payee, "2026-0104", 1, 123_456).await;
    let (s, b) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/invoices/{inv}"),
        Some(&token),
        Some(json!({"trashed_on": "2026-11-30"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "kos: {b}");

    let (status, _, bytes) = call_pdf(&app, &pdf_url(&book_id, &inv), Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    let text = extract_text(&bytes);
    assert!(text.contains("Číslo: 2026-0104"), "VS: {text:?}");
    assert!(text.contains("Spolu: 1234,56 EUR"), "suma: {text:?}");
    assert!(text.contains("Zostatok: 1234,56 EUR"), "zostatok: {text:?}");
    assert!(text.contains("Dátum vystavenia: 2026-01-05"), "vystavenie: {text:?}");
    // (Bývalý assert `contains("IČO:") && contains("IBAN:")` skúmal holé
    // popisky slotov z rozhodnutia #4328 (2). Rozhodnutie **#5800** mení
    // #4328 (2): pri prázdnnych daňových údajoch sa riadok netlačí vôbec,
    // a tento test neskúma daňové údaje — skúma, že marker koša z templateu
    // nič neberie. Tvrdí preto hlavičky blokov a meno odberateľa (D-179) a
    // riadok o koši v hlavičke.)
    assert!(
        text.contains("DODÁVATEĽ") && text.contains("ODBERATEĽ") && text.contains("Epsilon s.r.o."),
        "hlavičky blokov a meno odberateľa (D-179): {text:?}"
    );
    assert!(text.contains("DOKLAD ZMAZANÝ 2026-11-30"), "riadok o koši v hlavičke: {text:?}");
    assert!(text.contains("ZMAZANÁ FAKTÚRA"), "marker: {text:?}");
}

// ---------------------------------------------------------------------------
// 5) D-09: generovanie je stále čisté a deterministické (ani koš nepridá clock)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi375_pdf_kos_generuje_cisto_a_zhodne() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi375-ciste").await;
    let payee = make_payee(&app, &token, &book_id, "Fiota s.r.o.").await;
    let inv = make_invoice(&app, &token, &book_id, &payee, "2026-0105", 1, 500).await;
    let (s, b) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/invoices/{inv}"),
        Some(&token),
        Some(json!({"trashed_on": "2026-11-30"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "kos: {b}");

    let ops_before = q_i64(&shared, "SELECT COUNT(*) FROM fin_applied_op", &[]);
    let (_, _, first) = call_pdf(&app, &pdf_url(&book_id, &inv), Some(&token)).await;
    let (_, _, second) = call_pdf(&app, &pdf_url(&book_id, &inv), Some(&token)).await;
    assert_eq!(
        first, second,
        "dva rovnaké dopyty musia dať zhodné bajty (žiadny clock, D-09)"
    );
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_applied_op", &[]),
        ops_before,
        "generovanie PDF nesmie aplikovať operáciu (D-09)"
    );
}
