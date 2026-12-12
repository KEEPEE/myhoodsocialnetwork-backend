#![cfg(feature = "module-finance")]
//! **WI 372 (časť b, rozhodnutie riaditeľa #5771 C):** PDF faktúry tlačí
//! daňové údaje (IČO, DIČ, IČ DPH, IBAN) v **oboch** blokoch — pod
//! DODÁVATEĽ údaje dodávateľa, pod ODBERATEĽ údaje odberateľa. Ktorá strana
//! je kto, rozhoduje `kind` (`issued`: kniha dodávateľ, protistrana
//! odberateľ; `received`: naopak) — tou istou výmenou ako mená v
//! `rest_invoices.rs`, nie novým rozhodovaním.
//!
//! Zdroj hodnôt je **snímka na faktúre** (`fin_invoice.book_*` a
//! `fin_invoice.counterparty_*`, V26 z časti (a)), nie živé hodnoty
//! (#5772: vystavená faktúra je právny doklad a neskoršia zmena adresára
//! ju nesmie prepísať).
//!
//! Čo tento súbor dokazuje (každé tvrdenie je merané na tejto binárke):
//! - `issued`: hodnoty oboch strán sú v PDF a sú **správne priradené** —
//!   knižná hodnota leží medzi „DODÁVATEĽ“ a „ODBERATEĽ“, protistranná za
//!   „ODBERATEĽ“. Test meria **pozíciou v texte**, nie `contains`: prehodené
//!   bloky by `contains` prešlo, pozícia nie;
//! - `received`: bloky sú prehodené (protistrana pod DODÁVATEĽ, kniha pod
//!   ODBERATEĽ);
//! - prázdny údaj sa **netlačí s hodnotou** a nikdy sa **nedopĺňa údajom
//!   druhej strany** (#5771 C): faktúra bez daňových údajov nemá žiadny
//!   riadok `IČO: <hodnota>`; faktúra s údajmi len na strane protistrany
//!   nesmie mať knižný slot vyplnený protistrannou hodnotou;
//! - popisk sa tlačí **len s hodnotou** (rozhodnutie riaditeľa **#5800**,
//!   ktoré mení #4328 (2): „prázdny údaj sa netlačí“ = celý riadok):
//!   faktúra bez daňových údajov neobsahuje ani jeden z piatich popiskov,
//!   a to **pod žiadnou stranou** — merané počtom výskytov v bloku
//!   DODÁVATEĽ a v bloku ODBERATEĽ, nie `contains`;
//! - s vyplnenými údajmi je každý popisk v bloku danej strany **práve
//!   raz** (`wi372_pdf_s_udajmi_sa_popisek_tlaci_prave_raz_na_stranu`);
//! - `Dátum dodania:` tlačí hodnotu `delivery_date`, ak ju faktúra má; pri
//!   NULL sa riadok netlačí vôbec (#5800).
//!
//! Vzor harnessu: `wi340_invoice_pdf.rs` (pomôcky zámerne identické — each
//! súbor musí ísť sám, lebo CI menuje binárky menom, D-74).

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
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi372b-test-media")),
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

/// Surová PDF odpoveď — extraktor potrebuje bajty.
async fn call_pdf(
    app: &axum::Router,
    path: &str,
    token: Option<&str>,
) -> (StatusCode, Vec<u8>) {
    let mut builder = Request::builder().method(Method::GET).uri(path);
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    let resp = app.clone().oneshot(builder.body(Body::empty()).unwrap()).await.unwrap();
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

/// Príjemca s ľubovoľným telom (WI 372 (a): `ico|dic|ic_dph|iban` prijíma).
async fn make_payee(app: &axum::Router, token: &str, book_id: &str, body: Value) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/payees"),
        Some(token),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "príjemca: {body}");
    body["payee_id"].as_str().expect("payee_id").to_string()
}

/// Vlastné údaje knihy: kľúče `book.*` cez book-settings REST (časť (a)).
async fn set_book_tax(app: &axum::Router, token: &str, book_id: &str, tax: [(&str, &str); 4]) {
    let url = format!("/m/finance/books/{book_id}/book-settings");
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

/// Telo faktúry s jednou položkou = `amount_minor` (invariant WI 262);
/// `delivery_date` voliteľné (stĺpec z časti (a)).
fn invoice_body(kind: &str, number: &str, payee_id: &str, amount_minor: i64, delivery_date: Option<&str>) -> Value {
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

/// Extrakcia textu **cudzím parserom** (lopdf) — rovnaká ako WI 340.
fn extract_text(bytes: &[u8]) -> String {
    let doc = Document::load_mem(bytes).expect("PDF sa musí dať parsenúť (lopdf)");
    let pages: Vec<u32> = doc.get_pages().keys().copied().collect();
    assert!(!pages.is_empty(), "PDF musí mať aspoň jednu stránku");
    doc.extract_text(&pages).expect("text musí byť strojovo extrahovateľný")
}

// ---------------------------------------------------------------------------
// 1) `issued`: oba bloky vyplnené, priradenie merané POZÍCIOU v texte.
//    Kniha = dodávateľ, protistrana = odberateľ (#5771 C).
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi372_pdf_tlac_danove_udaje_oboch_stran() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi372b-issued").await;
    // Údaje knihy (`book.*`) — hodnoty sú navzájom rozlíšiteľné od
    // protistranných, aby pozícia v texte nerozlišovala len náhoda.
    set_book_tax(
        &app,
        &token,
        &book_id,
        [
            ("book.ico", "44047771"),
            ("book.dic", "2020440477"),
            ("book.ic_dph", "SK2020440477"),
            ("book.iban", "SK5711000000099700000007"),
        ],
    )
    .await;
    let payee = make_payee(
        &app,
        &token,
        &book_id,
        json!({
            "name": "Acme s.r.o.",
            "ico": "11223344",
            "dic": "1122334411",
            "ic_dph": "SK1122334411",
            "iban": "SK0312000000088700000003",
        }),
    )
    .await;
    let inv = make_invoice(&app, &token, &book_id, invoice_body("issued", "2026-0201", &payee, 123_456, Some("2026-03-18"))).await;

    let (status, bytes) = call_pdf(&app, &pdf_url(&book_id, &inv), Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    let text = extract_text(&bytes);

    // Priradenie blokov merané indexom: `contains` by prešlo aj keby
    // template zamienil strany — pozícia nie.
    let dod = text.find("DODÁVATEĽ").expect("DODÁVATEĽ");
    let odb = text.find("ODBERATEĽ").expect("ODBERATEĽ");
    assert!(dod < odb, "poradie blokov v texte: {text:?}");

    // Kniha je pri `issued` dodávateľ (#5771 C): jej hodnoty ležia medzi
    // DODÁVATEĽ a ODBERATEĽ.
    for value in [
        "IČO: 44047771",
        "DIČ: 2020440477",
        "IČ DPH: SK2020440477",
        "IBAN: SK5711000000099700000007",
    ] {
        let at = text
            .find(value)
            .unwrap_or_else(|| panic!("knižná hodnota chýba v PDF: {value} v {text:?}"));
        assert!(dod < at && at < odb, "knižná hodnota `{value}` musí byť pod DODÁVATEĽ: {text:?}");
    }
    // Protistrana je odberateľ: jej hodnoty ležia za ODBERATEĽ.
    for value in [
        "IČO: 11223344",
        "DIČ: 1122334411",
        "IČ DPH: SK1122334411",
        "IBAN: SK0312000000088700000003",
    ] {
        let at = text
            .find(value)
            .unwrap_or_else(|| panic!("protistranná hodnota chýba v PDF: {value} v {text:?}"));
        assert!(odb < at, "protistranná hodnota `{value}` musí byť pod ODBERATEĽ: {text:?}");
    }
    // Dátum dodania tlačí hodnotu `delivery_date` (stĺpec z časti (a)).
    assert!(text.contains("Dátum dodania: 2026-03-18"), "dátum dodania: {text:?}");
}

// ---------------------------------------------------------------------------
// 2) `received`: bloky prehodené — protistrana pod DODÁVATEĽ, kniha pod
//    ODBERATEĽ (tá istá výmena ako mená strán, rest_invoices.rs).
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi372_pdf_pri_received_su_bloky_prehodene() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi372b-received").await;
    set_book_tax(
        &app,
        &token,
        &book_id,
        [
            ("book.ico", "44047771"),
            ("book.dic", "2020440477"),
            ("book.ic_dph", "SK2020440477"),
            ("book.iban", "SK5711000000099700000007"),
        ],
    )
    .await;
    let payee = make_payee(
        &app,
        &token,
        &book_id,
        json!({
            "name": "Beta s.r.o.",
            "ico": "11223344",
            "dic": "1122334411",
            "ic_dph": "SK1122334411",
            "iban": "SK0312000000088700000003",
        }),
    )
    .await;
    let inv = make_invoice(&app, &token, &book_id, invoice_body("received", "2026-0202", &payee, 123_456, None)).await;

    let (status, bytes) = call_pdf(&app, &pdf_url(&book_id, &inv), Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    let text = extract_text(&bytes);

    let dod = text.find("DODÁVATEĽ").expect("DODÁVATEĽ");
    let odb = text.find("ODBERATEĽ").expect("ODBERATEĽ");
    assert!(dod < odb, "poradie blokov v texte: {text:?}");

    // `received` (záväzok): protistrana je dodávateľ — jej hodnoty patria
    // medzi DODÁVATEĽ a ODBERATEĽ.
    for value in [
        "IČO: 11223344",
        "DIČ: 1122334411",
        "IČ DPH: SK1122334411",
        "IBAN: SK0312000000088700000003",
    ] {
        let at = text
            .find(value)
            .unwrap_or_else(|| panic!("protistranná hodnota chýba v PDF: {value} v {text:?}"));
        assert!(dod < at && at < odb, "pri `received` musí byť protistrana pod DODÁVATEĽ: {value} v {text:?}");
    }
    // Kniha je odberateľ: jej hodnoty patria za ODBERATEĽ.
    for value in [
        "IČO: 44047771",
        "DIČ: 2020440477",
        "IČ DPH: SK2020440477",
        "IBAN: SK5711000000099700000007",
    ] {
        let at = text
            .find(value)
            .unwrap_or_else(|| panic!("knižná hodnota chýba v PDF: {value} v {text:?}"));
        assert!(odb < at, "pri `received` musí byť kniha pod ODBERATEĽ: {value} v {text:?}");
    }
}

// ---------------------------------------------------------------------------
// 3) prázdne údaje: netlačí sa **celý riadok** — hodnotu ani popisk — a to
//    v **oboch** blokoch (#5800, ktoré mení #4328 (2)). Merané počtom
//    výskytov, nie `contains`, a po blokoch: celý dokument by nerozlíšil,
//    pod ktorou stranou by popisok visel.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi372_pdf_prazdne_danove_udaje_sa_netlacia() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi372b-prazdne").await;
    let payee = make_payee(&app, &token, &book_id, json!({"name": "Gamma s.r.o."})).await;
    let inv = make_invoice(&app, &token, &book_id, invoice_body("issued", "2026-0203", &payee, 123_456, None)).await;

    let (status, bytes) = call_pdf(&app, &pdf_url(&book_id, &inv), Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    let text = extract_text(&bytes);
    let riadky: Vec<&str> = text.lines().map(str::trim).collect();

    // Bloky podľa indexu v texte — `issued`: kniha dodávateľ, protistrana
    // odberateľ (#5771 C).
    let dod = text.find("DODÁVATEĽ").expect("DODÁVATEĽ");
    let odb = text.find("ODBERATEĽ").expect("ODBERATEĽ");
    let blok_dodavatel = &text[dod..odb];
    let blok_odberatel = &text[odb..];

    for slot in ["IČO:", "DIČ:", "IČ DPH:", "IBAN:"] {
        // (a) žiadny riadok neniesie hodnotu — `popisk + medzera` by bola
        //     vytlačená `IČO: <hodnota>`.
        let siena = format!("{slot} ");
        let s_hodnotou = riadky.iter().filter(|l| l.starts_with(&siena)).count();
        assert_eq!(s_hodnotou, 0, "prázdny údaj sa nesmie tlačiť s hodnotou — {slot}: {riadky:?}");
        // (b) žiadny holý popisk — počítané v každom bloku zvlášť (#5800).
        let v_dod = blok_dodavatel.matches(slot).count();
        let v_odb = blok_odberatel.matches(slot).count();
        assert_eq!(v_dod, 0, "popisk {slot} sa nesmie tlačiť pod DODÁVATEĽ bez hodnoty: {blok_dodavatel:?}");
        assert_eq!(v_odb, 0, "popisk {slot} sa nesmie tlačiť pod ODBERATEĽ bez hodnoty: {blok_odberatel:?}");
    }
    // `Dátum dodania:` pri NULL: riadok vôbec nie je (celý dokument, lebo
    // slot nepatrí do ani jedného bloku).
    assert_eq!(text.matches("Dátum dodania:").count(), 0, "dátum dodania pri NULL sa netlačí: {riadky:?}");

    // Test nesmie prejsť len preto, že template nevytlačil nič: obe strany
    // a VS na doklade sú.
    assert!(blok_dodavatel.contains("wi372b-prazdne"), "meno dodávateľa (kniha): {blok_dodavatel:?}");
    assert!(blok_odberatel.contains("Gamma s.r.o."), "meno odberateľa (protistrana): {blok_odberatel:?}");
    assert!(text.contains("Číslo: 2026-0203"), "VS: {riadky:?}");
}

// ---------------------------------------------------------------------------
// 4) údaj len na strane protistrany: knižný slot sa nesmie vyplniť
//    protistrannou hodnotou (#5771 C: „nikdy sa nevypĺňa údajom druhej
//    strany“). Merané na blokoch: pod DODÁVATEĽ sa `IČO:`/`IBAN:` neobjavia
//    vôbec (ani holý popisk — #5800), protistranná hodnota leží jedine pod
//    ODBERATEĽ.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi372_pdf_prazdny_slot_sa_nedoplni_udajom_druhej_strany() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi372b-poloprazdne").await;
    let payee = make_payee(
        &app,
        &token,
        &book_id,
        json!({"name": "Delta s.r.o.", "ico": "11223344", "iban": "SK0312000000088700000003"}),
    )
    .await;
    let inv = make_invoice(&app, &token, &book_id, invoice_body("issued", "2026-0204", &payee, 123_456, None)).await;

    let (status, bytes) = call_pdf(&app, &pdf_url(&book_id, &inv), Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    let text = extract_text(&bytes);

    let dod = text.find("DODÁVATEĽ").expect("DODÁVATEĽ");
    let odb = text.find("ODBERATEĽ").expect("ODBERATEĽ");
    let blok_dodavatel = &text[dod..odb];
    let blok_odberatel = &text[odb..];

    // Knižné IČO/IBAN nenastavené → pod DODÁVATEĽ nesmie stáť žiadna
    // hodnota, najmä nie hodnota protistrany.
    assert!(
        !blok_dodavatel.contains("IČO: 11223344") && !blok_dodavatel.contains("IBAN: SK0312000000088700000003"),
        "knižný slot sa nesmie doplniť údajom druhej strany: {blok_dodavatel:?}"
    );
    // Popisky pod DODÁVATEĽ sa pri prázdnnej snímke neobjavia vôbec (#5800
    // mení #4328 (2)) — holý `IČO:` by bol návrat pôvodnej chyby.
    assert_eq!(blok_dodavatel.matches("IČO:").count(), 0, "holý popisk pod DODÁVATEĽ: {blok_dodavatel:?}");
    assert_eq!(blok_dodavatel.matches("IBAN:").count(), 0, "holý popisk pod DODÁVATEĽ: {blok_dodavatel:?}");
    // Protistranné hodnoty sú pod ODBERATEĽ — jedine tam.
    assert!(blok_odberatel.contains("IČO: 11223344"), "protistranné IČO: {blok_odberatel:?}");
    assert!(blok_odberatel.contains("IBAN: SK0312000000088700000003"), "protistranné IBAN: {blok_odberatel:?}");
    // DIČ/IČ DPH protistrany neboli nastavené → pod ODBERATEĽ sa netlačia
    // vôbec (ani popisk bez hodnoty — #5800 platí pre obe strany).
    assert!(!blok_odberatel.contains("DIČ:"), "prázdny údaj sa netlačí: {blok_odberatel:?}");
    assert!(!blok_odberatel.contains("IČ DPH:"), "prázdny údaj sa netlačí: {blok_odberatel:?}");
}

// ---------------------------------------------------------------------------
// 5) vyplnené údaje: každý popisk sa v bloku svojej strany objaví **práve
//    raz** (#5800). Merané počtom výskytov v bloku, nie `contains`: keby sa
//    popisok tlačil aj bez hodnoty, v bloku by boli dva (`IČO: <hodnota>` a
//    `IČO:`); keby sa blok vynechal celý, bol by nula.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi372_pdf_s_udajmi_sa_popisek_tlaci_prave_raz_na_stranu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi372b-popisky").await;
    set_book_tax(
        &app,
        &token,
        &book_id,
        [
            ("book.ico", "44047771"),
            ("book.dic", "2020440477"),
            ("book.ic_dph", "SK2020440477"),
            ("book.iban", "SK5711000000099700000007"),
        ],
    )
    .await;
    let payee = make_payee(
        &app,
        &token,
        &book_id,
        json!({
            "name": "Epsilon s.r.o.",
            "ico": "11223344",
            "dic": "1122334411",
            "ic_dph": "SK1122334411",
            "iban": "SK0312000000088700000003",
        }),
    )
    .await;
    let inv = make_invoice(&app, &token, &book_id, invoice_body("issued", "2026-0205", &payee, 123_456, Some("2026-03-18"))).await;

    let (status, bytes) = call_pdf(&app, &pdf_url(&book_id, &inv), Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    let text = extract_text(&bytes);
    let dod = text.find("DODÁVATEĽ").expect("DODÁVATEĽ");
    let odb = text.find("ODBERATEĽ").expect("ODBERATEĽ");
    let blok_dodavatel = &text[dod..odb];
    let blok_odberatel = &text[odb..];

    for slot in ["IČO:", "DIČ:", "IČ DPH:", "IBAN:"] {
        assert_eq!(blok_dodavatel.matches(slot).count(), 1, "popisk {slot} práve raz pod DODÁVATEĽ: {blok_dodavatel:?}");
        assert_eq!(blok_odberatel.matches(slot).count(), 1, "popisk {slot} práve raz pod ODBERATEĽ: {blok_odberatel:?}");
    }
    // V celom dokumente sú preto štyri popisky dvakrát (raz na stranu) —
    // počítané, nie `contains`, aby to neodhalilo len „niečo tam je“.
    for slot in ["IČO:", "DIČ:", "IČ DPH:", "IBAN:"] {
        assert_eq!(text.matches(slot).count(), 2, "popisk {slot} raz na stranu: {text:?}");
    }
    // Popisk nikdy sám: žiadny riadok nekončí pri popisku.
    let riadky: Vec<&str> = text.lines().map(str::trim).collect();
    for slot in ["IČO:", "DIČ:", "IČ DPH:", "IBAN:", "Dátum dodania:"] {
        let holy = riadky.iter().copied().filter(|l| *l == slot).count();
        assert_eq!(holy, 0, "holý popisk {slot}: {riadky:?}");
    }
    // `Dátum dodania:` s hodnotou práve raz.
    assert_eq!(text.matches("Dátum dodania:").count(), 1, "dátum dodania práve raz: {riadky:?}");
}
