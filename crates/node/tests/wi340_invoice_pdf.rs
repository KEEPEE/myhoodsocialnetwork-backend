#![cfg(feature = "module-finance")]
//! **WI 340 (F20.6, D-179):** PDF faktúry — `GET /m/finance/books/{b}/invoices/{id}/pdf`.
//!
//! Karta: jeden slovenský A4 template; odpoveď `application/pdf`; práva čítania
//! faktúry (**tá istá dvere ako detail** — `require_member`, číta aj Čitateľ);
//! sumy z **i64 minor units** s mierou meny (D-74/D-75), **žiadne f64**;
//! zostatok z `fin_payment_link` — **rovnaký zdroj ako export WI 282**, nie
//! druhé počítanie (D-37).
//!
//! Čo tento súbor dokazuje:
//! 1. `application/pdf` + magic `%PDF-`;
//! 2. PDF je **parseovateľný cudzím parserom** (lopdf) a text je strojovo
//!    extrahovateľný (Type0/Identity-H + `ToUnicode`; presne to starý
//!    printpdf/genpdf nevedeli — ich CMap extraktor nedekóduje);
//! 3. extrahovaný text obsahuje **VS (číslo dokladu), sumu a dátum
//!    splatnosti**;
//! 4. diakritika (`Ľubošom Žlútka Ťarká Ďábel`) prežije extrakciu **po znaku**
//!    — nie `?` ani rozbité bajty (vložený font, nie WinAnsi);
//! 5. nečlen 404 `book_not_found`, neexistujúca faktúra 404 `invoice_not_found`
//!    (menovité kódy, D-126);
//! 6. matica rolí: Účtovník, Člen aj Čitateľ **čítajú** (200) — overené
//!    testom, nie predpokladom;
//! 7. `Uhradené`/`Zostatok` v PDF sa **rovnajú hodnotám exportu WI 282**
//!    (porovnanie s CSV stĺpcom, nie s vlastným výpočtom — budúcnosť D-37);
//! 8. generovanie **nezapisuje**: `fin_applied_op` ani `fin_payment_link`
//!    sa nepohnú (D-09);
//! 9. dva rovnaké dopyty = **zhodné bajty** (žiadny clock, D-09 determinizmus).
//!
//! Vzor harnessu: `finance_wi262_invoices.rs` / `finance_wi282_export_payments.rs`
//! (pomôcky zámerne identické).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use lopdf::Document;
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi262_invoices.rs`) -------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi340-test-media")),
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
    let (status, bytes) = call_raw(app, method, path, token, body).await;
    let json: Value = if bytes.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(e) => {
                let text = String::from_utf8_lossy(&bytes).to_string();
                panic!("nie JSON pre {path} (status {status}): {e} :: {text}");
            }
        }
    };
    (status, json)
}

/// Surová odpoveď + content-type — PDF nie je JSON a test potrebuje obe.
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

async fn call_raw(
    app: &axum::Router,
    method: Method,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Vec<u8>) {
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
    (status, bytes.to_vec())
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

/// `(book_id, token)` — Vlastník; `template: empty` (faktúra nepotrebuje účet).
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

/// Príjemca s daňovými údajmi (úložisko z WI 372 časť (a)) — treba pre
/// fixtúru, v ktorej sa hodnoty tlačia (**#5800**).
async fn make_payee_tax(app: &axum::Router, token: &str, book_id: &str, name: &str, tax: [(&str, &str); 4]) -> String {
    let mut body = json!({"name": name});
    for (key, value) in tax {
        body[key] = json!(value);
    }
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/payees"),
        Some(token),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "príjemca s údajmi {name}: {resp}");
    resp["payee_id"].as_str().expect("payee_id").to_string()
}

/// Vlastné údaje knihy: kľúče `book.*` cez book-settings REST (časť (a)).
async fn set_book_tax(app: &axum::Router, token: &str, book_id: &str, tax: [(&str, &str); 4]) {
    for (key, value) in tax {
        let (status, resp) = call(
            app,
            Method::PUT,
            &format!("/m/finance/books/{book_id}/book-settings"),
            Some(token),
            Some(json!({"key": key, "value": value})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "zápis {key}: {resp}");
    }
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
    body["account_id"].as_str().expect("account_id").to_string()
}

/// Faktúra `issued` (EUR): jedna položka `qty_x1000 = 1000` ⇒ subtotal =
/// `amount_minor` bez dane (invariant WI 262). `due_date` pevné.
async fn make_invoice(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    payee_id: &str,
    number: &str,
    amount_minor: i64,
) -> String {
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
            "items": [
                {"seq": 1, "description": "Stavebné práce", "qty_x1000": 1_000, "unit_price_minor": amount_minor},
            ],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "faktúra {number}: {body}");
    body["invoice_id"].as_str().expect("invoice_id").to_string()
}

fn pdf_url(book_id: &str, invoice_id: &str) -> String {
    format!("/m/finance/books/{book_id}/invoices/{invoice_id}/pdf")
}

/// Nahradiť surové PDF za extrahovaný text — **cudzím parserom** (lopdf),
/// nie tým, čo PDF vygeneroval. To je zmysel testu: template môže byť
/// akýkoľvek, extraktor musí vidieť Unicode.
fn extract_text(bytes: &[u8]) -> String {
    let doc = Document::load_mem(bytes).expect("PDF sa musí dať parsenúť (lopdf)");
    let pages: Vec<u32> = doc.get_pages().keys().copied().collect();
    assert!(!pages.is_empty(), "PDF musí mať aspoň jednu stránku");
    doc.extract_text(&pages).expect("text musí byť strojovo extrahovateľný")
}

// ---------------------------------------------------------------------------
// 1) `application/pdf` + magic
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi340_pdf_content_type_a_magic() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi340-magic").await;
    let payee = make_payee(&app, &token, &book_id, "Acme s.r.o.").await;
    let inv = make_invoice(&app, &token, &book_id, &payee, "2026-0042", 123_456).await;

    let (status, ctype, bytes) = call_pdf(&app, &pdf_url(&book_id, &inv), Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ctype.as_deref(), Some("application/pdf"), "karta: application/pdf");
    assert!(bytes.starts_with(b"%PDF-"), "magic %PDF-: {:?}", &bytes[..8.min(bytes.len())]);
    // Content-Disposition s bezpečným filename (žiadne úvodzovky v čísle).
    assert!(bytes.len() > 10_000, "vložený font ⇒ PDF musí mať telo: {} B", bytes.len());
}

// ---------------------------------------------------------------------------
// 2) + 3) parseovateľnosť, extrakcia, VS / suma / dátum splatnosti
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi340_pdf_parseovatelny_a_obsahuje_vs_sumu_splatnost() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi340-obsah").await;
    let payee = make_payee(&app, &token, &book_id, "Acme s.r.o.").await;
    let inv = make_invoice(&app, &token, &book_id, &payee, "2026-0042", 123_456).await;

    let (status, _, bytes) = call_pdf(&app, &pdf_url(&book_id, &inv), Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    let text = extract_text(&bytes);

    // VS = číslo dokladu; suma cez `format_amount_client` (i64 minor units,
    // miera 2 z registra, žiadne f64); dátum v maske knihy (default YYYY-MM-DD).
    assert!(text.contains("Číslo: 2026-0042"), "VS chýba v: {text:?}");
    assert!(text.contains("Spolu: 1234,56 EUR"), "suma chýba v: {text:?}");
    assert!(text.contains("Dátum splatnosti: 2026-02-15"), "splatnosť chýba v: {text:?}");
    assert!(text.contains("Stavebné práce"), "položka chýba v: {text:?}");
    assert!(text.contains("DODÁVATEĽ") && text.contains("ODBERATEĽ"), "D-179 hlavičky: {text:?}");
}

// ---------------------------------------------------------------------------
// 4) diakritika prežije extrakciu po znaku (vložený font, nie WinAnsi)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi340_pdf_diakritika_prezije_extrakciu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi340-diakritika").await;
    // Veta karty: všetky kritické slovenské znaky (ľ ĺ ŕ ť ň Ď Ž…).
    let payee = make_payee(&app, &token, &book_id, "Ľubošom Žlútka Ťarká Ďábel").await;
    let inv = make_invoice(&app, &token, &book_id, &payee, "2026-0043", 50_000).await;

    let (status, _, bytes) = call_pdf(&app, &pdf_url(&book_id, &inv), Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    let text = extract_text(&bytes);
    assert!(
        text.contains("Ľubošom Žlútka Ťarká Ďábel"),
        "diakritika sa nevráti po znaku — extrahované: {text:?}"
    );
    // Titulok sám obsahuje Ú — aj ním overujeme, že nejde o náhodu v mene.
    assert!(text.contains("FAKTÚRA"), "FAKTÚRA s Ú chýba: {text:?}");
}

// ---------------------------------------------------------------------------
// 4b) rozhodnutie riaditeľa **#5800** (mení #4328 (2)): riadok daňového
//     údaje sa tlačí **práve raz, ak je hodnota neprázdna, a vôbec, ak je
//     prázdna** — pre DODÁVATEĽA aj ODBERATEĽA; `Dátum dodania:` pri NULL
//     sa netlačí. Pôvodný pin #4328 (2) žiadal holý štítok; riaditeľ ho
//     mení vedome, lebo doklad dostane cudzí človek a päť prázdnych `IČO:`
//     vyzerá ako chyba v doklade. Bez tohto testu by sa dal riadok potichu
//     vymazať aj pri vyplnenej hodnote, alebo naopak zaplniť hodnotou,
//     ktorú kniha neuchováva (D-100). Úložné pole rieši karta 372, nie 340.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi340_pdf_riadky_danovych_udajov_podla_rozhodnutia_5800() {
    let shared = store();
    let app = router_with(shared.clone());

    // (a) fixtúra **bez** daňových údajov: len meno príjemcu, žiadne
    //     `book.*`, žiadny `delivery_date` → ani jeden z piatich popiskov
    //     sa neobjaví ani raz (pod DODÁVATEĽ ani pod ODBERATEĽ).
    let (book_id, token) = book(&app, &shared, "wi340-sloty").await;
    let payee = make_payee(&app, &token, &book_id, "Acme s.r.o.").await;
    let inv = make_invoice(&app, &token, &book_id, &payee, "2026-0050", 12_345).await;

    let (status, _, bytes) = call_pdf(&app, &pdf_url(&book_id, &inv), Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    let text = extract_text(&bytes);
    for slot in ["IČO:", "DIČ:", "IČ DPH:", "IBAN:", "Dátum dodania:"] {
        assert_eq!(
            text.matches(slot).count(),
            0,
            "prázdny údaj sa netlačí ani s popiskom ({slot}, #5800): {text:?}"
        );
    }
    // Prázdne ≠ prázdny doklad: D-179 menuje náležitosti a test nesmie
    // prejsť len preto, že template nevytlačil vôbec nič.
    assert!(text.contains("DODÁVATEĽ") && text.contains("ODBERATEĽ"), "hlavičky D-179: {text:?}");
    assert!(text.contains("Číslo: 2026-0050"), "VS: {text:?}");
    assert!(text.contains("Acme s.r.o."), "meno odberateľa: {text:?}");

    // (b) fixtúra **s** daňovými údajmi oboch strán: každý popisk práve raz
    //     v bloku svojej strany — merané indexom medzi „DODÁVATEĽ“ a
    //     „ODBERATEĽ“, nie `contains` cez celý dokument.
    let (book2, token2) = book(&app, &shared, "wi340-sloty-plne").await;
    set_book_tax(
        &app,
        &token2,
        &book2,
        [
            ("book.ico", "44047771"),
            ("book.dic", "2020440477"),
            ("book.ic_dph", "SK2020440477"),
            ("book.iban", "SK5711000000099700000007"),
        ],
    )
    .await;
    let payee2 = make_payee_tax(
        &app,
        &token2,
        &book2,
        "Beta s.r.o.",
        [
            ("ico", "11223344"),
            ("dic", "1122334411"),
            ("ic_dph", "SK1122334411"),
            ("iban", "SK0312000000088700000003"),
        ],
    )
    .await;
    let (status2, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book2}/invoices"),
        Some(&token2),
        Some(json!({
            "kind": "issued",
            "number": "2026-0051",
            "date": "2026-01-05",
            "due_date": "2026-02-15",
            "delivery_date": "2026-03-18",
            "counterparty_id": payee2,
            "amount_minor": 12_345,
            "currency": "EUR",
            "items": [
                {"seq": 1, "description": "Stavebné práce", "qty_x1000": 1_000, "unit_price_minor": 12_345},
            ],
        })),
    )
    .await;
    assert_eq!(status2, StatusCode::CREATED, "faktúra s daňovými údajmi: {resp}");
    let inv2 = resp["invoice_id"].as_str().expect("invoice_id").to_string();

    let (status3, _, bytes2) = call_pdf(&app, &pdf_url(&book2, &inv2), Some(&token2)).await;
    assert_eq!(status3, StatusCode::OK);
    let text2 = extract_text(&bytes2);
    let dod = text2.find("DODÁVATEĽ").expect("DODÁVATEĽ");
    let odb = text2.find("ODBERATEĽ").expect("ODBERATEĽ");
    let blok_dodavatel = &text2[dod..odb];
    let blok_odberatel = &text2[odb..];
    for slot in ["IČO:", "DIČ:", "IČ DPH:", "IBAN:"] {
        assert_eq!(blok_dodavatel.matches(slot).count(), 1, "popisk {slot} práve raz pod DODÁVATEĽ: {blok_dodavatel:?}");
        assert_eq!(blok_odberatel.matches(slot).count(), 1, "popisk {slot} práve raz pod ODBERATEĽ: {blok_odberatel:?}");
    }
    assert_eq!(text2.matches("Dátum dodania:").count(), 1, "dátum dodania práve raz: {text2:?}");
}

// ---------------------------------------------------------------------------
// 5) nečlen 404 `book_not_found`; neexistujúca faktúra 404 `invoice_not_found`
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi340_pdf_cudzia_kniha_404_book_not_found() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi340-cudzia").await;
    let payee = make_payee(&app, &token, &book_id, "Acme s.r.o.").await;
    let inv = make_invoice(&app, &token, &book_id, &payee, "2026-0044", 10_000).await;

    let (_sid, outsider) = make_session(&shared, "wi340-outsider", &[]);
    let (status, body) = call(&app, Method::GET, &pdf_url(&book_id, &inv), Some(&outsider), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "nečlen: {body}");
    assert_eq!(body["code"].as_str(), Some("book_not_found"), "{body}");
}

#[tokio::test]
async fn wi340_pdf_neexistujuca_faktura_404_invoice_not_found() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi340-neto").await;
    let (status, body) = call(
        &app,
        Method::GET,
        &pdf_url(&book_id, "00000000-0000-4000-8000-000000000000"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "faktúra neexistuje: {body}");
    assert_eq!(body["code"].as_str(), Some("invoice_not_found"), "{body}");
}

// ---------------------------------------------------------------------------
// 6) matica rolí: Účtovník, Člen, Čitateľ čítajú (200) — testom, nie vierou
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi340_pdf_matica_rol_citaju_vsetci_clenovia() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi340-roly").await;
    let payee = make_payee(&app, &token, &book_id, "Acme s.r.o.").await;
    let inv = make_invoice(&app, &token, &book_id, &payee, "2026-0045", 70_000).await;

    for role in ["accountant", "member", "reader"] {
        let user = format!("wi340-{role}");
        let (_sid, tok) = make_session(&shared, &user, &[]);
        let (status, body) = call(
            &app,
            Method::POST,
            &format!("/m/finance/books/{book_id}/members"),
            Some(&token),
            Some(json!({"account": user, "role": role})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{role}: {body}");

        let (status, ctype, bytes) = call_pdf(&app, &pdf_url(&book_id, &inv), Some(&tok)).await;
        assert_eq!(status, StatusCode::OK, "{role} smie čítať PDF (rovnaké dvere ako detail)");
        assert_eq!(ctype.as_deref(), Some("application/pdf"), "{role}");
        assert!(bytes.starts_with(b"%PDF-"), "{role}");
    }
}

// ---------------------------------------------------------------------------
// 7) Uhradené/Zostatok v PDF = hodnoty exportu WI 282 (D-37: jeden zdroj)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi340_pdf_zostatok_rovna_sa_exportu_wi282() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi340-zostatok").await;
    let payee = make_payee(&app, &token, &book_id, "Acme s.r.o.").await;
    let inv = make_invoice(&app, &token, &book_id, &payee, "2026-0046", 123_456).await;

    // Čiastočná úhrada 1000,00 — cez skutočný write path (WI 276).
    let account = make_account(&app, &token, &book_id, "Pokladňa").await;
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({"account_id": account, "date": "2026-01-10", "amount": "1000.00"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "príjem: {body}");
    let tx_id = body["tx_id"].as_str().expect("tx_id").to_string();
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/payment-links"),
        Some(&token),
        Some(json!({"tx_id": tx_id, "invoice_id": inv, "amount_minor": 100_000, "currency": "EUR"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "noha: {body}");

    // Export WI 282: stĺpce `Suma`, `Uhradené`, `Zostatok` (čiarkou, hlavička).
    let (status, csv_bytes) = call_raw(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/export?format=invoices"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "export: {}", String::from_utf8_lossy(&csv_bytes));
    let csv = String::from_utf8(csv_bytes).expect("CSV je UTF-8");
    let rows: Vec<Vec<String>> = csv.lines().map(|l| l.split(',').map(str::to_string).collect()).collect();
    let header = &rows[0];
    let col = |name: &str| header.iter().position(|h| h.as_str() == name).expect(name);
    let row = rows
        .iter()
        .find(|r| r.get(col("Číslo")).map(String::as_str) == Some("2026-0046"))
        .expect("riadok dokladu v exporte");
    let (export_suma, export_paid, export_remaining) = (
        row[col("Suma")].clone(),
        row[col("Uhradené")].clone(),
        row[col("Zostatok")].clone(),
    );
    // CSV je **strojový** (`decimal_sep = '.'`, WI 225), PDF je **slovenský**
    // (`format_amount_client`, ','). D-37 porovnáva **číslo**, nie masku:
    // desatinnú oddelovač preložíme, číslice nesmú nikdy rozísť.
    let export_suma = export_suma.replace('.', ",");
    let export_paid = export_paid.replace('.', ",");
    let export_remaining = export_remaining.replace('.', ",");

    // PDF: porovnávame s **exportom**, nie s vlastným výpočtom — ak WI 282
    // raz zmení definíciu uhradeného, toto sa zmení s ním (D-37 do budúcna).
    let (status, _, bytes) = call_pdf(&app, &pdf_url(&book_id, &inv), Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    let text = extract_text(&bytes);
    assert!(
        text.contains(&format!("Spolu: {export_suma} EUR")),
        "Suma ({export_suma}) chýba v: {text:?}"
    );
    assert!(
        text.contains(&format!("Uhradené: {export_paid} EUR")),
        "Uhradené ({export_paid}) chýba v: {text:?}"
    );
    assert!(
        text.contains(&format!("Zostatok: {export_remaining} EUR")),
        "Zostatok ({export_remaining}) chýba v: {text:?}"
    );
    // Sanity: export sám si sedí (1234,56 − 1000,00 = 234,56).
    assert_eq!((export_suma.as_str(), export_paid.as_str(), export_remaining.as_str()),
        ("1234,56", "1000,00", "234,56"));
}

// ---------------------------------------------------------------------------
// 8) generovanie nezapisuje (D-09)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi340_pdf_generovanie_nezapise() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi340-zapis").await;
    let payee = make_payee(&app, &token, &book_id, "Acme s.r.o.").await;
    let inv = make_invoice(&app, &token, &book_id, &payee, "2026-0047", 90_000).await;

    let ops_before = q_i64(&shared, "SELECT COUNT(*) FROM fin_applied_op", &[]);
    let links_before = q_i64(&shared, "SELECT COUNT(*) FROM fin_payment_link", &[]);
    let items_before = q_i64(&shared, "SELECT COUNT(*) FROM fin_invoice_item", &[]);

    for _ in 0..3 {
        let (status, _, _) = call_pdf(&app, &pdf_url(&book_id, &inv), Some(&token)).await;
        assert_eq!(status, StatusCode::OK);
    }

    assert_eq!(q_i64(&shared, "SELECT COUNT(*) FROM fin_applied_op", &[]), ops_before, "log sa nesmie pohnúť");
    assert_eq!(q_i64(&shared, "SELECT COUNT(*) FROM fin_payment_link", &[]), links_before, "nohy sa nesmú pohnúť");
    assert_eq!(q_i64(&shared, "SELECT COUNT(*) FROM fin_invoice_item", &[]), items_before, "položky sa nesmú pohnúť");
}

// ---------------------------------------------------------------------------
// 9) determinizmus: dva dopyty = zhodné bajty (žiadny clock, D-09)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi340_pdf_dva_dopyty_zhodne_bajty() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi340-determinizmus").await;
    let payee = make_payee(&app, &token, &book_id, "Acme s.r.o.").await;
    let inv = make_invoice(&app, &token, &book_id, &payee, "2026-0048", 55_000).await;

    let (_, _, a) = call_pdf(&app, &pdf_url(&book_id, &inv), Some(&token)).await;
    let (_, _, b) = call_pdf(&app, &pdf_url(&book_id, &inv), Some(&token)).await;
    assert_eq!(a, b, "PDF je deterministická funkcia vstupov — žiadny now()");
}

// ---------------------------------------------------------------------------
// 10) DPH: `Suma bez DPH` + `DPH` len keď daň je (nezadaná ≠ nulová)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi340_pdf_dph_len_ked_daň_je() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi340-dph").await;
    let payee = make_payee(&app, &token, &book_id, "Acme s.r.o.").await;

    // Faktúra s daňou: položka 1000,00 + daň 234,56 = suma 1234,56 (invariant).
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/invoices"),
        Some(&token),
        Some(json!({
            "kind": "issued",
            "number": "2026-0049",
            "date": "2026-01-05",
            "due_date": "2026-02-15",
            "counterparty_id": payee,
            "amount_minor": 123_456,
            "tax_minor": 23_456,
            "currency": "EUR",
            "items": [
                {"seq": 1, "description": "Materiál", "qty_x1000": 1_000, "unit_price_minor": 100_000},
            ],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "faktúra s daňou: {body}");
    let inv_tax = body["invoice_id"].as_str().unwrap().to_string();

    let (_, _, bytes) = call_pdf(&app, &pdf_url(&book_id, &inv_tax), Some(&token)).await;
    let text = extract_text(&bytes);
    assert!(text.contains("Suma bez DPH: 1000,00 EUR"), "bez DPH chýba: {text:?}");
    assert!(text.contains("DPH: 234,56 EUR"), "DPH chýba: {text:?}");
    assert!(text.contains("Spolu: 1234,56 EUR"), "spolu chýba: {text:?}");

    // Bez dane: riadok `DPH:` sa neobjaví vôbec (None ≠ 0).
    let inv_plain = make_invoice(&app, &token, &book_id, &payee, "2026-0050", 123_456).await;
    let (_, _, bytes) = call_pdf(&app, &pdf_url(&book_id, &inv_plain), Some(&token)).await;
    let text = extract_text(&bytes);
    let riadky: Vec<&str> = text.lines().map(str::trim).collect();
    assert!(!riadky.iter().any(|l| l.starts_with("Suma bez DPH")), "bez dane nesmie byť riadok: {text:?}");
    // **Záraz, nie kozmetika:** stráž bola pôvodne `!text.contains("DPH:")`.
    // Popisky `IČ DPH:` (a `Suma bez DPH:`) obsahujú `DPH:` ako podslovu,
    // takže by stráž zapálil cudzí riadok — červená by bola na niečo správne
    // a stráž by prestala rozlišovať «chýba suma» od «existuje iný riadok».
    // Preto je kotvená na začiatok riadku, nie na podslovu.
    assert!(
        !riadky.iter().any(|l| l.starts_with("DPH:")),
        "bez dane nesmie byť riadok DPH: {text:?}"
    );
    // A zároveň: doklad stále tlačí náležitosti, inak by predchádzajúci
    // assert bol pravdivý len preto, že som zmazal celý template. Kotvené na
    // riadku, ktorý sa tlačí vždy — od **#5800** už neexistuje holý popisk
    // `IČ DPH:`, ktorý by tu slúžil ako svedok.
    assert!(
        riadky.iter().any(|l| l.starts_with("Dátum vystavenia:")),
        "riadok Dátum vystavenia musí ostať prítomný: {text:?}"
    );
    assert!(
        text.contains("DODÁVATEĽ") && text.contains("ODBERATEĽ"),
        "hlavičky blokov D-179 musia ostať prítomné: {text:?}"
    );
}

// --- deklarácia ROUTES/REST_RIGHTS (WI 340 časť) ----------------------------

/// Cesta PDF je deklarovaná v `ROUTES` aj `REST_RIGHTS` (právo `Authenticated`,
/// rolu stráži handler). Presný súpis strážia `wi203`/`m131` + wi262.
#[test]
fn wi340_routa_pdf_deklarovaná() {
    assert!(
        finance::ROUTES
            .iter()
            .any(|(p, m)| *p == "/m/finance/books/{b}/invoices/{id}/pdf" && format!("{m:?}") == "GET"),
        "ROUTES musí obsahovať GET …/invoices/<id>/pdf"
    );
    assert!(
        finance::REST_RIGHTS
            .iter()
            .any(|s| s.path == "/m/finance/books/{b}/invoices/{id}/pdf" && s.method == "GET"),
        "REST_RIGHTS musí deklarovať PDF cestu"
    );
}
