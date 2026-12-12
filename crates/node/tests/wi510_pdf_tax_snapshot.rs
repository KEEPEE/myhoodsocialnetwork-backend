#![cfg(feature = "module-finance")]
//! **WI 510 (karta `kind:test-gap`, rozhodnutie riaditeľa #5772):** PDF
//! faktúry musí **dokazovať**, že tlačí daňovú **snímku z časa vystavenia**,
//! nie živé údaje príjemcu.
//!
//! ## Prečo tento súbor existuje
//! Kód tlačí snímku správne: `INVOICE_SELECT` číta `i.book_* /
//! i.counterparty_*` (`crates/node/src/modules/finance/rest_invoices.rs`) a
//! stĺpce sa vypĺňajú pri `invoice_create`
//! (`crates/node/src/modules/finance/invoices.rs`). **Práve preto nič nie je
//! dokázané:** existujúce PDF testy (`wi340_invoice_pdf`,
//! `wi372_pdf_tax_blocks`, `wi375_pdf_trashed_marker`) nikdy **nezmenia**
//! príjemcu po vystavení, takže ich živá hodnota = snímka a test prejde aj
//! keby renderer siahol po živých údajoch.
//!
//! Zmerané v review 130!279 (mutácia **M6**: PDF veta čítala `p.ico / p.dic
//! / p.ic_dph / p.iban` namiesto `i.counterparty_*`): z PDF binárok nepadla
//! **ani jedna** — `wi340_invoice_pdf` 12/12, `wi372_pdf_tax_blocks` 5/5,
//! `wi375_pdf_trashed_marker` 5/5. Padol jediný test a nebol o PDF:
//! `wi372_snimka_sa_pri_zmene_stran_nemeni`
//! (`crates/node/tests/finance_wi372_payee_tax_data.rs`), ktorý meria JSON
//! detail. Tvrdenie #5772 bolo teda chránené na inom doklade, než si
//! faktúra tlačí na papier.
//!
//! ## Čo dokazuje tento súbor
//! Každý test postaví faktúru k príjemcovi s daňovými údajmi **A**, **potom**
//! zmení príjemcu (alebo nastavenie knihy) na údaje **B**, a tvrdí o PDF
//! oboje: obsahuje **A** a **neobsahuje B** — nie „niečo tam je“. Anti-vakuum:
//! každý test overí, že **živý** zdroj (výpis príjemcov / book-settings) už
//! ukazuje **B**, teda že zmena prebehla a test nemohol prejsť len preto, že
//! by PUT bol no-op.
//!
//! - `wi510_pdf_tlaci_snimku_prijemcu_z_casu_vystavenia_po_zmene_na_inu_hodnotu`
//!   — `issued`: pod ODBERATEĽ ležia A, B nie sú v dokumente vôbec;
//! - `wi510_pdf_tlaci_snimku_knihy_z_casu_vystavenia_po_zmene_nastavenia_knihy`
//!   — book strana: `fin_setting` menené po vystavení, PDF tlačí A;
//! - `wi510_pdf_pri_received_tlaci_snimku_prijemcu_pod_dodavatelom_po_zmene`
//!   — `received`: tá istá snímka patrí pod DODÁVATEĽ (výmena strán #5771 C);
//! - `wi510_pdf_nedoplni_dany_udaj_ky_pri_vystaveni_nebol`
//!   — údaj doplnený až po vystavení sa na doklade neobjaví ani raz (#5771:
//!   „prázdny údaj sa netlačí“, #5800: ani popisk);
//! - `wi510_pdf_nemaze_snimku_ked_prijemca_o_udaj_prichod`
//!   — vymazanie údaje u príjemcu nemaže to, čo faktúra vie z časa vystavenia;
//! - `wi510_pdf_snimka_plati_per_faktura_stara_tlaci_a_nova_tlaci_zmenu`
//!   — snímka je čas vystavenia **tej ktorej** faktúry: stará tlačí A, nová
//!   (vystavená po zmene) tlačí B. Bez tohto testu by prešiel aj renderer,
//!   ktorý by snímku zamrzol natrvalo;
//! - `wi510_pdf_snimka_sa_tyka_danovych_udajov_meno_strany_zive_ostava`
//!   — vymedzuje rozsah #5772: snímka sú **daňové** údaje; meno strany sa
//!   číta živé (`p.name` v `INVOICE_SELECT`) a test to pinuje, aby „oprava“
//!   nesiahla ďalej, než rozhodnutie hovorí.
//!
//! Vzor harnessu: `wi372_pdf_tax_blocks.rs` (pomôcky zámerne identické —
//! each súbor musí ísť sám, lebo CI menuje binárky menom, D-74). Tento súbor
//! **nepíše fixtúru** (`contracts/`), preto nie je riadkom v jobe `contracts`
//! a beží v bráne `cargo test --workspace --locked`.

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

// --- helpery (zhodné s `wi372_pdf_tax_blocks.rs`) ------------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi510-test-media")),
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
    s.put_session(
        &node::auth::hash_session_token(&token),
        &acc.id,
        now(),
        3600,
    )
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
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 22)
        .await
        .unwrap();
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

/// Surová PDF odpoveď — extraktor potrebuje bajty.
async fn call_pdf(app: &axum::Router, path: &str, token: Option<&str>) -> (StatusCode, Vec<u8>) {
    let mut builder = Request::builder().method(Method::GET).uri(path);
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    let resp = app
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 22)
        .await
        .unwrap();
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

// --- doménové pomôcky -------------------------------------------------------

/// `(book_id, token)` — Vlastník; `template: empty`.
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

fn payees_url(book_id: &str) -> String {
    format!("/m/finance/books/{book_id}/payees")
}

fn settings_url(book_id: &str) -> String {
    format!("/m/finance/books/{book_id}/book-settings")
}

/// Príjemca z priamo podaného tela (`ico|dic|ic_dph|iban` prijíma, WI 372 (a)).
async fn make_payee(app: &axum::Router, token: &str, book_id: &str, body: Value) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        &payees_url(book_id),
        Some(token),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "príjemca: {body}");
    body["payee_id"].as_str().expect("payee_id").to_string()
}

/// **Zmena príjemcu PO vystavení** — presne tá operácia, ktorú existujúce
/// PDF testy nerobia. `PUT …/payees/{p}` (trojstav: kľúč vynechaný = no-op,
/// `null` = vymazať, hodnota = prepísať).
async fn update_payee(app: &axum::Router, token: &str, book_id: &str, payee_id: &str, body: Value) {
    let (status, resp) = call(
        app,
        Method::PUT,
        &format!("{}/{}", payees_url(book_id), payee_id),
        Some(token),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "zmena príjemcu: {resp}");
}

/// Živý záznam príjemcu z výpisu — anti-vakuum: dokazuje, že `B` je naozaj
/// súčasný stav, teda že PDF **nemohol** A dostať z živého zdroja.
async fn live_payee(app: &axum::Router, token: &str, book_id: &str, payee_id: &str) -> Value {
    let (status, resp) = call(app, Method::GET, &payees_url(book_id), Some(token), None).await;
    assert_eq!(status, StatusCode::OK, "výpis príjemcov: {resp}");
    resp["items"]
        .as_array()
        .unwrap_or_else(|| panic!("items: {resp}"))
        .iter()
        .find(|i| i["payee_id"].as_str() == Some(payee_id))
        .cloned()
        .unwrap_or_else(|| panic!("príjemca {payee_id} vo výpise chýba: {resp}"))
}

/// Vlastné údaje knihy: kľúče `book.*` cez book-settings REST.
async fn set_book_tax(app: &axum::Router, token: &str, book_id: &str, tax: [(&str, &str); 4]) {
    let url = settings_url(book_id);
    for (key, value) in tax {
        let (status, resp) = call(
            app,
            Method::PUT,
            &url,
            Some(token),
            Some(json!({"key": key, "value": value})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "zápis {key}: {resp}");
    }
}

/// Efektívna hodnota kľúča `book.*` — anti-vakuum pre knižnú stranu.
async fn live_book_setting(app: &axum::Router, token: &str, book_id: &str, key: &str) -> Value {
    let (status, resp) = call(app, Method::GET, &settings_url(book_id), Some(token), None).await;
    assert_eq!(status, StatusCode::OK, "book-settings: {resp}");
    resp["settings"]
        .as_array()
        .unwrap_or_else(|| panic!("settings: {resp}"))
        .iter()
        .find(|s| s["key"].as_str() == Some(key))
        .cloned()
        .unwrap_or_else(|| panic!("kľúč {key} v slovníku chýba: {resp}"))["effective"]
        .clone()
}

/// Faktúra z priamo podaného tela (rovnaký tvar pomôcky ako časť (a)).
async fn make_invoice(app: &axum::Router, token: &str, book_id: &str, body: Value) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/invoices"),
        Some(token),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "faktúra: {body}");
    body["invoice_id"].as_str().expect("invoice_id").to_string()
}

/// Telo faktúry s jednou položkou = `amount_minor` (invariant WI 262).
fn invoice_body(
    kind: &str,
    number: &str,
    payee_id: &str,
    amount_minor: i64,
    delivery_date: Option<&str>,
) -> Value {
    let mut body = json!({
        "kind": kind,
        "number": number,
        "date": "2026-01-05",
        "due_date": "2026-02-15",
        "counterparty_id": payee_id,
        "amount_minor": amount_minor,
        "currency": "EUR",
        "items": [
            {"seq": 1, "description": "Stavebné práce", "qty_x1000": 1_000, "unit_price_minor": amount_minor},
        ],
    });
    if let Some(d) = delivery_date {
        body["delivery_date"] = json!(d);
    }
    body
}

fn pdf_url(book_id: &str, invoice_id: &str) -> String {
    format!("/m/finance/books/{book_id}/invoices/{invoice_id}/pdf")
}

/// Extrakcia textu **cudzím parserom** (lopdf) — rovnaký mechanizmus ako
/// `wi340_invoice_pdf.rs` a `wi372_pdf_tax_blocks.rs`.
fn extract_text(bytes: &[u8]) -> String {
    let doc = Document::load_mem(bytes).expect("PDF sa musí dať parsenúť (lopdf)");
    let pages: Vec<u32> = doc.get_pages().keys().copied().collect();
    assert!(!pages.is_empty(), "PDF musí mať aspoň jednu stránku");
    doc.extract_text(&pages)
        .expect("text musí byť strojovo extrahovateľný")
}

// --- hodnoty dvoch časov -----------------------------------------------------

/// Štyri sloty v poradí, v akom ich tlačí `finance_invoice_pdf::tax_slots`
/// (`IČO`, `DIČ`, `IČ DPH`, `IBAN`).
const LABELS: [&str; 4] = ["IČO:", "DIČ:", "IČ DPH:", "IBAN:"];

/// Údaje príjemca **v čase vystavenia** — toto je snímka, ktorú musí PDF
/// tlačiť aj potom, čo príjemca prepíšeme na `CP_B`.
const CP_A: [&str; 4] = [
    "11110001",
    "1111000111",
    "SK1111000111",
    "SK4611000000099700000011",
];
/// Údaje príjemca **po** vystavení — živý stav. Na doklade nesmú byť.
const CP_B: [&str; 4] = [
    "22220002",
    "2222000222",
    "SK2222000222",
    "SK7212000000088700000022",
];
/// Údaje knihy pred vystavením / po ňom — rovnaký pár pre knižnú stranu.
const BOOK_A: [&str; 4] = [
    "33330003",
    "3333000333",
    "SK3333000333",
    "SK3411000000099700000033",
];
const BOOK_B: [&str; 4] = [
    "99990009",
    "9999000999",
    "SK9999000999",
    "SK4109990000011100000044",
];

/// Telo `POST …/payees` z hodnôt slotu.
fn payee_body(name: &str, values: [&str; 4]) -> Value {
    json!({
        "name": name,
        "ico": values[0],
        "dic": values[1],
        "ic_dph": values[2],
        "iban": values[3],
    })
}

/// Kľúče `fin_setting` pre knižnú stranu (poradie = `BOOK_TAX_KEYS`).
const BOOK_KEYS: [&str; 4] = ["book.ico", "book.dic", "book.ic_dph", "book.iban"];

/// (Žiadna explicitná `'a`: `clippy::needless_lifetimes` by ju pri `-D warnings`
/// zamietol — výstupný život je život argumentu, elízia ho odvodí sama.)
fn book_tax_pairs(values: [&str; 4]) -> [(&'static str, &str); 4] {
    [
        (BOOK_KEYS[0], values[0]),
        (BOOK_KEYS[1], values[1]),
        (BOOK_KEYS[2], values[2]),
        (BOOK_KEYS[3], values[3]),
    ]
}

/// Ako má slot vyzerať v extrahovanom texte: `popisk + medzera + hodnota`.
fn tax_lines(values: [&str; 4]) -> [String; 4] {
    std::array::from_fn(|i| format!("{} {}", LABELS[i], values[i]))
}

/// Blok ODBERATEĽ = text od jeho popisku po koniec dokumentu; blok
/// DODÁVATEĽ = medzi popiskami. Merané indexom, nie `contains` — aby test
/// rozlíšil, **pod ktorou stranou** hodnota leží.
fn bloky(text: &str) -> (String, String) {
    let dod = text.find("DODÁVATEĽ").expect("DODÁVATEĽ");
    let odb = text.find("ODBERATEĽ").expect("ODBERATEĽ");
    assert!(dod < odb, "poradie blokov v texte: {text:?}");
    (text[dod..odb].to_string(), text[odb..].to_string())
}

// ---------------------------------------------------------------------------
// 1) `issued`: príjemca sa PO vystavení zmení na iné hodnoty.
//    PDF musí obsahovať A a nesmie obsahovať B.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi510_pdf_tlaci_snimku_prijemcu_z_casu_vystavenia_po_zmene_na_inu_hodnotu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi510-issued").await;
    set_book_tax(&app, &token, &book_id, book_tax_pairs(BOOK_A)).await;
    let payee = make_payee(&app, &token, &book_id, payee_body("Acme s.r.o.", CP_A)).await;
    let inv = make_invoice(
        &app,
        &token,
        &book_id,
        invoice_body("issued", "2026-0510", &payee, 123_456, Some("2026-03-18")),
    )
    .await;

    // Zmena PRÍJEMCU po vystavení — všetky štyri daňové údaje naraz.
    update_payee(
        &app,
        &token,
        &book_id,
        &payee,
        json!({"ico": CP_B[0], "dic": CP_B[1], "ic_dph": CP_B[2], "iban": CP_B[3]}),
    )
    .await;
    // Anti-vakuum: živý príjemca už ukazuje B. Ak by toto zlyhalo, test 1 by
    // nemohol nič dokázať — PDF by tlačil A aj bez snímky.
    let zivy = live_payee(&app, &token, &book_id, &payee).await;
    assert_eq!(zivy["ico"].as_str(), Some(CP_B[0]), "{zivy}");
    assert_eq!(zivy["dic"].as_str(), Some(CP_B[1]), "{zivy}");
    assert_eq!(zivy["ic_dph"].as_str(), Some(CP_B[2]), "{zivy}");
    assert_eq!(zivy["iban"].as_str(), Some(CP_B[3]), "{zivy}");

    let (status, bytes) = call_pdf(&app, &pdf_url(&book_id, &inv), Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    let text = extract_text(&bytes);
    let (_dodavatel, odberatel) = bloky(&text);

    // (a) snímka A je pod ODBERATEĽ — všetky štyri riadky.
    for line in tax_lines(CP_A) {
        assert!(
            odberatel.contains(&line),
            "snímka z časa vystavenia musí byť v bloku ODBERATEĽ: chýba `{line}`\n{odberatel:?}"
        );
    }
    // (b) živé B nie sú v bloku — ani ako riadok, ani ako hodnota nikde v
    //     dokumente. Toto je tá polovica, ktorú `contains(A)` sama nespĺňa.
    for line in tax_lines(CP_B) {
        assert!(
            !odberatel.contains(&line),
            "živá hodnota sa nesmie tlačiť pod ODBERATEĽ: `{line}`\n{odberatel:?}"
        );
    }
    for value in CP_B {
        assert!(
            !text.contains(value),
            "živá hodnota `{value}` sa nesmie objaviť v PDF nikde: {text:?}"
        );
    }
    // (c) žiadny slot nie je zdvojený (A aj B): každý popisk práve raz v bloku.
    for slot in LABELS {
        assert_eq!(
            odberatel.matches(slot).count(),
            1,
            "popisk {slot} práve raz pod ODBERATEĽ: {odberatel:?}"
        );
    }
    // Anti-vakuum na druhej strane: doklad nie je prázdny.
    assert!(text.contains("Číslo: 2026-0510"), "VS: {text:?}");
    assert!(
        odberatel.contains("Acme s.r.o."),
        "meno odberateľa: {odberatel:?}"
    );
}

// ---------------------------------------------------------------------------
// 2) Knižná strana: `fin_setting` menené PO vystavení. Snímka `i.book_*`
//    musí prežiť; PDF nesmie siahnuť po živom nastavení knihy.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi510_pdf_tlaci_snimku_knihy_z_casu_vystavenia_po_zmene_nastavenia_knihy() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi510-knihy").await;
    set_book_tax(&app, &token, &book_id, book_tax_pairs(BOOK_A)).await;
    let payee = make_payee(&app, &token, &book_id, payee_body("Beta s.r.o.", CP_A)).await;
    let inv = make_invoice(
        &app,
        &token,
        &book_id,
        invoice_body("issued", "2026-0511", &payee, 123_456, None),
    )
    .await;

    for (key, value) in book_tax_pairs(BOOK_B) {
        let (status, resp) = call(
            &app,
            Method::PUT,
            &settings_url(&book_id),
            Some(&token),
            Some(json!({"key": key, "value": value})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "zápis {key}: {resp}");
    }
    // Anti-vakuum: živé nastavenie knihy je B.
    assert_eq!(
        live_book_setting(&app, &token, &book_id, "book.ico").await,
        json!(BOOK_B[0]),
        "book.ico po zmene"
    );

    let (status, bytes) = call_pdf(&app, &pdf_url(&book_id, &inv), Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    let text = extract_text(&bytes);
    let (dodavatel, _odberatel) = bloky(&text);

    for line in tax_lines(BOOK_A) {
        assert!(
            dodavatel.contains(&line),
            "knižná snímka z časa vystavenia musí byť pod DODÁVATEĽ: chýba `{line}`\n{dodavatel:?}"
        );
    }
    for value in BOOK_B {
        assert!(
            !text.contains(value),
            "živá knižná hodnota `{value}` sa nesmie objaviť v PDF: {text:?}"
        );
    }
    for slot in LABELS {
        assert_eq!(
            dodavatel.matches(slot).count(),
            1,
            "popisk {slot} práve raz pod DODÁVATEĽ: {dodavatel:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// 3) `received`: protistrana je dodávateľ (#5771 C) — snímka patrí pod
//    DODÁVATEĽ a ani tam ju zmena príjemcu nesmie prepísať.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi510_pdf_pri_received_tlaci_snimku_prijemcu_pod_dodavatelom_po_zmene() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi510-received").await;
    set_book_tax(&app, &token, &book_id, book_tax_pairs(BOOK_A)).await;
    let payee = make_payee(&app, &token, &book_id, payee_body("Gamma s.r.o.", CP_A)).await;
    let inv = make_invoice(
        &app,
        &token,
        &book_id,
        invoice_body("received", "2026-0512", &payee, 123_456, None),
    )
    .await;

    update_payee(
        &app,
        &token,
        &book_id,
        &payee,
        json!({"ico": CP_B[0], "iban": CP_B[3]}),
    )
    .await;
    let zivy = live_payee(&app, &token, &book_id, &payee).await;
    assert_eq!(zivy["ico"].as_str(), Some(CP_B[0]), "{zivy}");
    assert_eq!(zivy["iban"].as_str(), Some(CP_B[3]), "{zivy}");

    let (status, bytes) = call_pdf(&app, &pdf_url(&book_id, &inv), Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    let text = extract_text(&bytes);
    let (dodavatel, odberatel) = bloky(&text);

    for line in tax_lines(CP_A) {
        assert!(
            dodavatel.contains(&line),
            "pri `received` je protistrana dodávateľ — snímka A musí byť pod DODÁVATEĽ: chýba `{line}`\n{dodavatel:?}"
        );
    }
    for value in [CP_B[0], CP_B[3]] {
        assert!(
            !text.contains(value),
            "živá hodnota `{value}` nesmie byť v PDF: {text:?}"
        );
    }
    // Knižná strana (odberateľ) tlačí svoju snímku, nie B.
    for line in tax_lines(BOOK_A) {
        assert!(
            odberatel.contains(&line),
            "knižná snímka pod ODBERATEĽ: chýba `{line}`\n{odberatel:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// 4) Údaj, ktorý pri vystavení **nebol**, sa nesmie doplniť spätne (#5771:
//    „prázdny údaj sa netlačí“, #5800: ani popisk).
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi510_pdf_nedoplni_dany_udaj_ky_pri_vystaveni_nebol() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi510-neskor").await;
    // Príjemca bez daňových údajov, kniha tiež bez nich.
    let payee = make_payee(&app, &token, &book_id, json!({"name": "Delta s.r.o."})).await;
    let inv = make_invoice(
        &app,
        &token,
        &book_id,
        invoice_body("issued", "2026-0513", &payee, 123_456, None),
    )
    .await;

    // Až PO vystavení dostane príjemca údaje.
    update_payee(
        &app,
        &token,
        &book_id,
        &payee,
        json!({"ico": CP_B[0], "dic": CP_B[1], "ic_dph": CP_B[2], "iban": CP_B[3]}),
    )
    .await;
    let zivy = live_payee(&app, &token, &book_id, &payee).await;
    assert_eq!(zivy["ico"].as_str(), Some(CP_B[0]), "{zivy}");

    let (status, bytes) = call_pdf(&app, &pdf_url(&book_id, &inv), Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    let text = extract_text(&bytes);
    let (dodavatel, odberatel) = bloky(&text);

    // Žiadny daňový riadok, žiadny holý popisk — v oboch blokoch.
    for slot in LABELS {
        assert_eq!(
            odberatel.matches(slot).count(),
            0,
            "popisk {slot} sa nesmie tlačiť, keď údaj pri vystavení nebol: {odberatel:?}"
        );
        assert_eq!(
            dodavatel.matches(slot).count(),
            0,
            "popisk {slot} sa nesmie tlačiť pod DODÁVATEĽ bez hodnoty: {dodavatel:?}"
        );
    }
    for value in CP_B {
        assert!(
            !text.contains(value),
            "údaj doplnený až po vystavení `{value}` nesmie byť na doklade: {text:?}"
        );
    }
    // Doklad nie je prázdny — inak by test prešiel len preto, že PDF nevytlačil blok.
    assert!(
        odberatel.contains("Delta s.r.o."),
        "meno odberateľa: {odberatel:?}"
    );
    assert!(text.contains("Číslo: 2026-0513"), "VS: {text:?}");
}

// ---------------------------------------------------------------------------
// 5) Vymazanie údaje u príjemcu po vystavení nesmie zmazať to, čo faktúra
//    vie z časa vystavenia (parita s `wi372_snimka_sa_pri_zmene_stran_nemeni`,
//    ktoré meria `PUT {"iban": null}` — tu na doklade).
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi510_pdf_nemaze_snimku_ked_prijemca_o_udaj_prichod() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi510-vymaz").await;
    let payee = make_payee(&app, &token, &book_id, payee_body("Epsilon s.r.o.", CP_A)).await;
    let inv = make_invoice(
        &app,
        &token,
        &book_id,
        invoice_body("issued", "2026-0514", &payee, 123_456, None),
    )
    .await;

    update_payee(
        &app,
        &token,
        &book_id,
        &payee,
        json!({"ico": null, "dic": null, "ic_dph": null, "iban": null}),
    )
    .await;
    let zivy = live_payee(&app, &token, &book_id, &payee).await;
    for field in ["ico", "dic", "ic_dph", "iban"] {
        assert_eq!(zivy[field], Value::Null, "vymazané u príjemcu: {zivy}");
    }

    let (status, bytes) = call_pdf(&app, &pdf_url(&book_id, &inv), Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    let text = extract_text(&bytes);
    let (_dodavatel, odberatel) = bloky(&text);

    for line in tax_lines(CP_A) {
        assert!(
            odberatel.contains(&line),
            "snímka nesmie zmiznúť, keď príjemca o údaj prišiel: chýba `{line}`\n{odberatel:?}"
        );
    }
    for slot in LABELS {
        assert_eq!(
            odberatel.matches(slot).count(),
            1,
            "popisk {slot} práve raz pod ODBERATEĽ: {odberatel:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// 6) Snímka platí per faktúra: stará tlačí A, nová (vystavená po zmene) B.
//    Bez tohto testu by prešiel aj renderer, ktorý by si „snímku“ pamätal
//    globálne, a aj ten, kto by A vytlačil naslepo.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi510_pdf_snimka_plati_per_faktura_stara_tlaci_a_nova_tlaci_zmenu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi510-perfakturu").await;
    let payee = make_payee(&app, &token, &book_id, payee_body("Zeta s.r.o.", CP_A)).await;
    let stara = make_invoice(
        &app,
        &token,
        &book_id,
        invoice_body("issued", "2026-0515", &payee, 123_456, None),
    )
    .await;

    update_payee(&app, &token, &book_id, &payee, json!({"ico": CP_B[0]})).await;

    let nova = make_invoice(
        &app,
        &token,
        &book_id,
        invoice_body("issued", "2026-0516", &payee, 123_456, None),
    )
    .await;

    let (status, bytes_stara) = call_pdf(&app, &pdf_url(&book_id, &stara), Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    let stara_text = extract_text(&bytes_stara);
    let (_d, odberatel_stara) = bloky(&stara_text);
    assert!(
        odberatel_stara.contains(&format!("IČO: {}", CP_A[0])),
        "stará faktúra tlačí IČO zo svojho času vystavenia: {odberatel_stara:?}"
    );
    assert!(
        !stara_text.contains(CP_B[0]),
        "stará faktúra nesmie tlačiť IČO, ktoré platilo až pre novú: {stara_text:?}"
    );

    let (status, bytes_nova) = call_pdf(&app, &pdf_url(&book_id, &nova), Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    let nova_text = extract_text(&bytes_nova);
    let (_d, odberatel_nova) = bloky(&nova_text);
    assert!(
        odberatel_nova.contains(&format!("IČO: {}", CP_B[0])),
        "nová faktúra tlačí IČO, ktoré platilo pri jej vystavení: {odberatel_nova:?}"
    );
    // Merané **riadkom**, nie holou hodnotou: nová faktúra má DIČ stále A
    // (`1111000111`), ktoré staré IČO `11110001` obsahuje ako podreťazec.
    assert!(
        !nova_text.contains(&format!("IČO: {}", CP_A[0])),
        "nová faktúra nesmie tlačiť staré IČO: {nova_text:?}"
    );
}

// ---------------------------------------------------------------------------
// 7) Rozsah rozhodnutia #5772: snímka sa týka **daňových** údajov. Meno
//    strany sa číta živé (`p.name` v `INVOICE_SELECT`) a táto stráž pinuje,
//    že „oprava“ nesmie siahnuť ďalej, než rozhodnutie hovorí.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi510_pdf_snimka_sa_tyka_danovych_udajov_meno_strany_zive_ostava() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi510-meno").await;
    let payee = make_payee(&app, &token, &book_id, payee_body("Povodna s.r.o.", CP_A)).await;
    let inv = make_invoice(
        &app,
        &token,
        &book_id,
        invoice_body("issued", "2026-0517", &payee, 123_456, None),
    )
    .await;

    update_payee(
        &app,
        &token,
        &book_id,
        &payee,
        json!({"name": "Premenovana s.r.o."}),
    )
    .await;

    let (status, bytes) = call_pdf(&app, &pdf_url(&book_id, &inv), Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    let text = extract_text(&bytes);
    let (_dodavatel, odberatel) = bloky(&text);

    assert!(
        odberatel.contains("Premenovana s.r.o."),
        "meno strany sa číta živé (`p.name`): {odberatel:?}"
    );
    assert!(
        !odberatel.contains("Povodna s.r.o."),
        "staré meno na doklade nie je: {odberatel:?}"
    );
    // Daňové údaje ostávajú snímka — meno ich neprepíše.
    for line in tax_lines(CP_A) {
        assert!(
            odberatel.contains(&line),
            "snímka A: chýba `{line}`\n{odberatel:?}"
        );
    }
}
