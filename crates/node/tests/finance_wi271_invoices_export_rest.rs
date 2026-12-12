#![cfg(feature = "module-finance")]
//! **WI 271 (F20.4, D-36):** `GET /m/finance/books/{b}/export?format=invoices`
//! — export **faktúr** do CSV cez existujúcu rutu WI 252.
//!
//! Strážime tu šesť vecí:
//! (a) formát `invoices` je v uzavretej množine a vracia **200 + CSV** s
//!     faktúrami (hlavička generátora WI 271, `Druh` strojovo
//!     `Issued`/`Received`, `Protistrana` ako **meno** z `fin_payee`);
//! (b) **kôš sa neexportuje** (`trashed_on IS NULL`) — zhoda s
//!     rozhodnutím modulu z WI 252, doklad v koši existuje a REST ho s
//!     `include_trashed=1` ukáže, len export ho vynechá;
//! (c) neznámy formát = 400 `export_format_unknown` a správa **menuje aj
//!     `invoices`** (D-64: zoznam v správe je ten istý array, čo route
//!     akceptuje — nesmie zaostať);
//! (d) práva ostávajú **manager** ( accountant/member/reader 403
//!     `not_manager`, nečlen 404 `book_not_found`) — export je správa
//!     knihy (rozhodnutie WI 252), nie bežné čítanie;
//! (e) export **nič** nenapíše do úložne, počítadlá `fin_invoice` /
//!     `fin_invoice_item` / `fin_applied_op` sedia pred aj po;
//! (f) `invoices` je **iná množina údajov**: transakcie v ňom nie sú a
//!     doklady nie sú v `csv`.
//!
//! Dáta sú syntetické (WI 216). Vzor harnessu: `finance_wi252_mmex_export.rs`
//! a `finance_wi262_invoices.rs` — pomôcky sú zámerne identické.
//!
//! **WI 282 (F20.5):** formát `invoices` dostal dve aditívne stĺpce
//! navyše (`Uhradené`, `Zostatok`). Byte-pin prázdnej hlavičky bol
//! aktualizovaný na 9-stĺpcový tvar; `SUPPORTED_FORMATS` sa **nepohlo**
//! (rozhodnutie A — žiadny nový formát). Žiadne tvrdenie sme neoslabili:
//! indexy stĺpcov 0..=6 majú rovnaký význam ako predtým.

use axum::body::Body;
use axum::http::{header, HeaderMap, Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use node::api::SharedStore;
use node::modules::finance_book_export::SUPPORTED_FORMATS;
use node::modules::finance_invoice_export::HEADERS;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (vzor `finance_wi252_mmex_export.rs`) --------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi271-test-media")),
        node::calls::CallsState::off(shared.clone()),
        &node::cors::HttpConfig::default(),
        std::sync::Arc::new(node::roles::AuthConfig::default()),
        node::modules::ModulesConfig::default(),
        std::sync::Arc::new(node::caps::CreateGate::new(node::caps::ChannelsConfig::default())),
    )
}

const DUMMY_PHC: &str = "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHRzYWx0c2ExMg$c2lnbmlnLXNpZ25pZ2wtc2lnbmlnbC1zaWduaWdsLXNpZ25pZ2w";

fn now() -> u64 {
    std::time::UNIX_EPOCH
        .elapsed()
        .unwrap()
        .as_secs()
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
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 22).await.unwrap();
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
    body["payee_id"].as_str().unwrap().to_string()
}

/// Telo faktúry. **Položky sú povinné** — invariant súčtu (M1 nález #3237)
/// žiada `subtotal + tax_minor == amount_minor` a bez položiek je subtotal
/// 0, čo je v sporre s kladnou sumou (`invoice_sum_mismatch`). Test preto
/// posiela jednu položku s čistou sumou `amount - tax` (`qty_x1000 = 1000`
/// ⇒ subtotal = unit_price, presne, bez zaokrúhľovania).
///
/// Pre **export** sú položky irelevantné: generátor WI 271 číta hlavičku
/// dokladu a položky vedome neexportuje (jeden riadok na doklad).
fn invoice_body(
    kind: &str,
    number: &str,
    date: &str,
    currency: &str,
    amount_minor: i64,
    tax_minor: Option<i64>,
) -> Value {
    let net = amount_minor - tax_minor.unwrap_or(0);
    let mut body = json!({
        "kind": kind,
        "number": number,
        "date": date,
        "amount_minor": amount_minor,
        "currency": currency,
        "items": [{
            "seq": 1,
            "description": "Polozka exportneho dokladu",
            "qty_x1000": 1000,
            "unit_price_minor": net,
        }],
    });
    if let Some(tax) = tax_minor {
        body["tax_minor"] = json!(tax);
    }
    body
}

/// Pošle faktúru; `counterparty` doplní alebo nechá absentný. Brána vyžaduje
/// protistranu len pre `received` (`invoice_counterparty_required`) — vydaná
/// ju mať nemusí a export z toho má prázdnu bunku.
async fn make_invoice(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    mut body: Value,
    counterparty: Option<&str>,
) -> String {
    if let Some(cp) = counterparty {
        body["counterparty_id"] = json!(cp);
    }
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

/// Export na CSV text (formát je textový, žiadny binárny súbor).
async fn export_csv_text(
    app: &axum::Router,
    path: &str,
    token: &str,
) -> (StatusCode, HeaderMap, String) {
    let (status, headers, bytes) = call_raw(app, Method::GET, path, Some(token), None).await;
    (status, headers, String::from_utf8_lossy(&bytes).into_owned())
}

/// Riadky CSV rozdelené podľa čiarky (testové hodnoty neobsahujú čiarku,
/// preto stačí plain split — escaping testuje generátor v unit súbore).
fn rows(csv: &str) -> Vec<Vec<String>> {
    csv.lines().map(|l| l.split(',').map(str::to_string).collect()).collect()
}

/// Nájdi riadok s daným číslom dokladu (stĺpec `Číslo`).
fn row_with_number(csv: &str, number: &str) -> Vec<String> {
    rows(csv)
        .into_iter()
        .find(|r| r.get(2).map(String::as_str) == Some(number))
        .unwrap_or_else(|| panic!("riadok s číslom {number} chýba v:\n{csv}"))
}

fn q_i64(shared: &SharedStore, sql: &str) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, [], |r| r.get(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
}

/// Počty strážia (e): export je čítacia cesta. `fin_invoice` a
/// `fin_invoice_item` pridáva tento rez po prvýkrát do stráže — práve one
/// by sa zmenili, keby export niečo zapisoval.
fn table_counts(shared: &SharedStore) -> Vec<i64> {
    [
        "fin_book",
        "fin_member",
        "fin_account",
        "fin_transaction",
        "fin_payee",
        "fin_invoice",
        "fin_invoice_item",
        "fin_applied_op",
        "fin_projection_meta",
    ]
    .iter()
    .map(|t| q_i64(shared, &format!("SELECT COUNT(*) FROM {t}")))
    .collect()
}

// ---------------------------------------------------------------------------
// (a) formát `invoices` = 200 + CSV faktúr
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi271_format_invoices_vrati_csv_faktur() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book, owner) = create_book_as(&app, &shared, "wi271-happy").await;

    let acme = make_payee(&app, &owner, &book, "ACME s.r.o.").await;
    // vydaná EUR s daňou (1210.00 hrubá, 200.00 daň — invariant M1 #3237)
    make_invoice(
        &app,
        &owner,
        &book,
        invoice_body("issued", "FA-2026-0001", "2026-01-15", "EUR", 121_000, Some(20_000)),
        Some(&acme),
    )
    .await;
    // prijatá JPY bez dane — miera meny **riadku** (register: JPY scale 0)
    make_invoice(
        &app,
        &owner,
        &book,
        invoice_body("received", "2026-0002", "2026-01-20", "JPY", 121_000, None),
        Some(&acme),
    )
    .await;
    // vydaná bez protistrany a bez dane → prázdne bunky `Protistrana`, `Daň`
    make_invoice(
        &app,
        &owner,
        &book,
        invoice_body("issued", "FA-2026-0003", "2026-02-01", "EUR", 10_000, None),
        None,
    )
    .await;

    let (status, headers, csv) = export_csv_text(
        &app,
        &format!("/m/finance/books/{book}/export?format=invoices"),
        &owner,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "export faktúr: {csv}");
    assert_eq!(
        headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some("text/csv; charset=utf-8"),
        "výstup je CSV"
    );
    let disp = headers
        .get(header::CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert!(
        disp.contains("-invoices.csv\""),
        "prípona je skutočná prípona súboru (CSV), nie token formátu: {disp}"
    );

    // hlavička = kontrakt generátora WI 271
    let parsed = rows(&csv);
    assert_eq!(
        parsed[0],
        HEADERS.iter().map(|h| h.to_string()).collect::<Vec<_>>(),
        "slovenská hlavička generátora"
    );
    assert_eq!(parsed.len(), 4, "tri doklady + hlavička:\n{csv}");

    let issued = row_with_number(&csv, "FA-2026-0001");
    assert_eq!(issued[0], "2026-01-15", "dátum knihy (maska Ymd)");
    assert_eq!(issued[1], "Issued", "strojový token, nepreložený");
    assert_eq!(issued[3], "ACME s.r.o.", "Protistrana = MENO z fin_payee, nie UUID");
    assert_eq!(issued[4], "EUR");
    assert_eq!(issued[5], "200.00", "Daň = tax_minor");
    assert_eq!(issued[6], "1210.00", "Suma = hrubá suma vrátane dane (M1 #3237)");
    assert!(!csv.contains(&acme), "UUID protistrany sa v podklade neobjaví");

    let received = row_with_number(&csv, "2026-0002");
    assert_eq!(received[1], "Received");
    assert_eq!(received[4], "JPY");
    assert_eq!(received[5], "", "bez dane = prázdna bunka, nie 0");
    assert_eq!(received[6], "121000", "JPY má v registri mieru 0 — bez desatín");

    let bare = row_with_number(&csv, "FA-2026-0003");
    assert_eq!(bare[3], "", "doklad bez protistrany je platný stav");
    assert_eq!(bare[5], "");

    // zoradenie date ASC (zhodné s SQL `ORDER BY date, invoice_id`)
    let dates: Vec<String> = parsed[1..].iter().map(|r| r[0].clone()).collect();
    let mut sorted = dates.clone();
    sorted.sort();
    assert_eq!(dates, sorted, "doklady idú podľa dátumu:\n{csv}");
}

/// Mena mimo registra: doklad **nespadne** a suma ide v surových minor
/// units — mierka sa nedomýšľa na 2 (D-75). `XAU` je v registri zámerne
/// neprítomný (registry.rs:25) a brána faktúry kontroluje len tvar kódu.
#[tokio::test]
async fn wi271_mena_mimo_registra_export_nezlyha() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book, owner) = create_book_as(&app, &shared, "wi271-xau").await;

    make_invoice(
        &app,
        &owner,
        &book,
        invoice_body("issued", "ZL-1", "2026-03-01", "XAU", 12_345, None),
        None,
    )
    .await;

    let (status, _, csv) = export_csv_text(
        &app,
        &format!("/m/finance/books/{book}/export?format=invoices"),
        &owner,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "exotická mena nesmie zrušiť export: {csv}");
    let row = row_with_number(&csv, "ZL-1");
    assert_eq!(row[6], "12345", "surové minor units");
    assert_ne!(row[6], "123.45", "mierka 2 je vynájdený údaj (D-75)");
}

// ---------------------------------------------------------------------------
// (b) kôš sa neexportuje
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi271_kos_neexportuje() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book, owner) = create_book_as(&app, &shared, "wi271-trash").await;

    let keep = make_invoice(
        &app,
        &owner,
        &book,
        invoice_body("issued", "FA-KEEP", "2026-01-10", "EUR", 1_000, None),
        None,
    )
    .await;
    let gone = make_invoice(
        &app,
        &owner,
        &book,
        invoice_body("issued", "FA-TRASH", "2026-01-11", "EUR", 2_000, None),
        None,
    )
    .await;

    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book}/invoices/{gone}"),
        Some(&owner),
        Some(json!({"trashed_on": "2026-01-12"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "vyhodenie dokladu: {resp}");

    // doklad v koši **existuje** — REST ho s `include_trashed=1` ukáže
    let (status, resp) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book}/invoices?include_trashed=1"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "výpis s košom: {resp}");
    assert_eq!(q_i64(&shared, "SELECT COUNT(*) FROM fin_invoice"), 2);

    let (_, _, csv) = export_csv_text(
        &app,
        &format!("/m/finance/books/{book}/export?format=invoices"),
        &owner,
    )
    .await;
    assert!(csv.contains("FA-KEEP"), "nevyhodený doklad exportovaný je");
    assert!(
        !csv.contains("FA-TRASH"),
        "kôš sa neexportuje (rozhodnutie WI 252, žiadny formát kôš nepozná):\n{csv}"
    );
    assert_eq!(rows(&csv).len(), 2, "hlavička + jeden doklad");
    let _ = keep;
}

// ---------------------------------------------------------------------------
// (c) neznámy formát: 400 a správa menuje aj `invoices`
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi271_neznamy_format_spomina_invoices() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book, owner) = create_book_as(&app, &shared, "wi271-format").await;

    // uzavretá množina rastie: sedem formátov. **WI 352** pridáva `xlsx` —
    // XLSX má vlastný rozsah (transakcie **a** faktúry, dva listy), nie je
    // to ďalšia varianta `invoices`, preto `invoices` ostáva CSV so svojimi
    // 9 hlavičkami a príponou `.csv`.
    assert_eq!(
        SUPPORTED_FORMATS,
        ["csv", "qif", "ofx", "xml", "mmb", "invoices", "xlsx"],
        "zoznam, ktorý tlačí aj chyba, je jedna pravda s tým, čo route akceptuje"
    );

    // **WI 352:** `xlsx` je podporovaný token (200, nie 400); prísnosť
    // parsovania strážime tokenom mimo zoznamu.
    for query in ["format=pdf", "format=Invoices", ""] {
        let path = if query.is_empty() {
            format!("/m/finance/books/{book}/export")
        } else {
            format!("/m/finance/books/{book}/export?{query}")
        };
        let (status, body) = call(&app, Method::GET, &path, Some(&owner), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {body}");
        assert_eq!(
            body["code"].as_str(),
            Some("export_format_unknown"),
            "menovitý kód pre {path}: {body}"
        );
        let msg = body["error"].as_str().unwrap_or_default().to_string();
        for f in SUPPORTED_FORMATS {
            assert!(msg.contains(f), "správa nespomína `{f}`: {msg}");
        }
    }
}

// ---------------------------------------------------------------------------
// (d) práva: manager áno, accountant/member/reader 403, nečlen 404
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi271_invoices_vyzaduje_manager() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book, owner) = create_book_as(&app, &shared, "wi271-roles").await;
    make_invoice(
        &app,
        &owner,
        &book,
        invoice_body("issued", "FA-R", "2026-01-10", "EUR", 1_000, None),
        None,
    )
    .await;
    let path = format!("/m/finance/books/{book}/export?format=invoices");

    // Vlastník 200
    let (status, _, _) = call_raw(&app, Method::GET, &path, Some(&owner), None).await;
    assert_eq!(status, StatusCode::OK, "vlastník exportuje faktúry");

    // Správca 200
    let manager = add_member(&app, &shared, &owner, &book, "wi271-manager", "manager").await;
    let (status, _, _) = call_raw(&app, Method::GET, &path, Some(&manager), None).await;
    assert_eq!(status, StatusCode::OK, "správca exportuje faktúry");

    // accountant, member, reader: 403 `not_manager` — export je správa
    // knihy (rozhodnutie WI 252), accountant síce **zapisuje** faktúry
    // (F20.1), ale celú knihu dokladov nevydá
    for role in ["accountant", "member", "reader"] {
        let user = format!("wi271-{role}");
        let token = add_member(&app, &shared, &owner, &book, &user, role).await;
        let (status, body) = call(&app, Method::GET, &path, Some(&token), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{role}: {body}");
        assert_eq!(body["code"].as_str(), Some("not_manager"), "{role}: {body}");
    }

    // nečlen: 404 `book_not_found`
    let (_acc, stranger) = make_session(&shared, "wi271-stranger", &[&seed_for("wi271-stranger")]);
    let (status, body) = call(&app, Method::GET, &path, Some(&stranger), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "nečlen: {body}");
    assert_eq!(body["code"].as_str(), Some("book_not_found"), "nečlen: {body}");
}

// ---------------------------------------------------------------------------
// (e) export nič nenapíše do úložne
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi271_export_nezapise_do_ulozne() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book, owner) = create_book_as(&app, &shared, "wi271-nowrite").await;
    let cp = make_payee(&app, &owner, &book, "ACME").await;
    make_invoice(
        &app,
        &owner,
        &book,
        invoice_body("received", "PRI-1", "2026-01-10", "EUR", 5_000, None),
        Some(&cp),
    )
    .await;

    let before = table_counts(&shared);
    assert!(
        before.iter().any(|c| *c > 0),
        "kniha musí mať dáta, inak test nič nestrážia: {before:?}"
    );
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_invoice"),
        1,
        "jeden doklad pred exportom"
    );

    for fmt in ["invoices", "csv"] {
        let (status, _, bytes) =
            call_raw(&app, Method::GET, &format!("/m/finance/books/{book}/export?format={fmt}"), Some(&owner), None)
                .await;
        assert_eq!(status, StatusCode::OK, "{fmt}: export zlyhal");
        assert!(!bytes.is_empty(), "{fmt}: prázdna odpoveď");
    }

    let after = table_counts(&shared);
    assert_eq!(before, after, "read-only cesta nezapíše nič (žiadny fin.op, žiadny INSERT)");
}

// ---------------------------------------------------------------------------
// (f) `invoices` nie je `csv`: iná množina údajov
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi271_invoices_obsahuju_doklady_a_nie_pohyby() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book, owner) = create_book_as(&app, &shared, "wi271-mix").await;

    // doklad
    make_invoice(
        &app,
        &owner,
        &book,
        invoice_body("issued", "FA-MIX", "2026-01-10", "EUR", 1_000, None),
        None,
    )
    .await;
    // pohyb (transakcia v hotovosti) — rovnaké cesty ako WI 252
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book}/accounts"),
        Some(&owner),
        Some(json!({
            "name": "Hotovosť",
            "type": "cash",
            "currency": "EUR",
            "initial_balance": "100.00",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "účet: {resp}");
    let account = resp["account_id"].as_str().unwrap().to_string();
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book}/transactions"),
        Some(&owner),
        Some(json!({
            "account_id": account,
            "date": "2026-01-11",
            "amount": "-50.00",
            "note": "pohyb-kontrola",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "transakcia: {resp}");

    let (_, _, invoices_csv) = export_csv_text(
        &app,
        &format!("/m/finance/books/{book}/export?format=invoices"),
        &owner,
    )
    .await;
    assert!(invoices_csv.contains("FA-MIX"), "doklad v exporte dokladov je");
    assert!(
        !invoices_csv.contains("pohyb-kontrola"),
        "transakcia nepatrí do exportu dokladov:\n{invoices_csv}"
    );
    assert!(
        !invoices_csv.contains("Withdrawal") && !invoices_csv.contains("Deposit"),
        "`invoices` nemá stĺpec `Typ` — smer dokladu hovorí `Druh`:\n{invoices_csv}"
    );

    let (_, _, tx_csv) = export_csv_text(
        &app,
        &format!("/m/finance/books/{book}/export?format=csv"),
        &owner,
    )
    .await;
    assert!(tx_csv.contains("pohyb-kontrola"), "transakcie idú do `csv`");
    assert!(
        !tx_csv.contains("FA-MIX"),
        "doklady nie sú v exporte transakcií (päť formátov WI 252 sa nemení):\n{tx_csv}"
    );
}

/// Prázdna kniha dokladov: 200 a **len hlavička** (WI 216 — generátor
/// neodmieta prázdny vstup).
#[tokio::test]
async fn wi271_prazdna_kniha_len_hlavicka() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book, owner) = create_book_as(&app, &shared, "wi271-empty").await;

    let (status, _, csv) = export_csv_text(
        &app,
        &format!("/m/finance/books/{book}/export?format=invoices"),
        &owner,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "prázdna kniha: {csv}");
    assert_eq!(
        csv,
        "Dátum,Druh,Číslo,Protistrana,Mena,Daň,Suma,Uhradené,Zostatok\n",
        "prázdny zoznam dokladov = hlavička, nie prázdne telo; WI 282 \
         pridala aditívne `Uhradené`/`Zostatok` na koniec (rozhodnutie A)"
    );
}
