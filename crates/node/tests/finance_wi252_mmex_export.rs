#![cfg(feature = "module-finance")]
//! **WI 252 (F19, D-64):** `GET /m/finance/books/{b}/export?format=csv|qif|ofx|xml|mmb`.
//!
//! Karta žiada sedem vecí; tento súbor ich strážime všetky:
//!
//! (a) **routa je v `ROUTES` + `REST_RIGHTS`** — bez záznamu by ju stráž
//!     `m131_route_table_and_declared_rights_match_exactly` a
//!     `wi203_router_and_routes_table_match_exactly_finance` zamietli, ale
//!     test menuje kontrakt explicitne (právo `Authenticated`, nie `Public`).
//! (b) **CSV 200** + `Content-Type` + `Content-Disposition` a **hlavička
//!     súboru sedí s exportérom** — výstup nerobím sám, porovnávam ho s
//!     `export_csv` pri rovnakom nastavení, ktoré route používa.
//! (c) **QIF 200**, (d) **`.mmb` 200 a je to SQLite** (magic
//!     `SQLite format 3\0` + tabuľky MMEX v `sqlite_master`),
//! (e) **neznámy formát = menovitá 400 `export_format_unknown`** a správa
//!     menuje podporované formáty;
//! (f) **role:** Čitateľ 403 `not_manager`, nečlen 404 `book_not_found`,
//!     Vlastník aj Správca 200;
//! (g) **export nič nenapíše** — počty riadkov všetkých `fin_*` tabuliek aj
//!     počítadlo aplikovaných operácií sú pred exportom a po ňom zhodné.
//!
//! Dáta sú **syntetické** (WI 216: manifest má 8 prázdnych slotov, žiadne
//! binárne fixtúry MMEX neexistujú) — preto `.mmb` test neoveruje round-trip
//! do MMEX, ale že výstup je skutočná SQLite databáza MMEX schémy.

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::modules::{declared_right, RestRight};
use node::api::SharedStore;
use node::modules::finance_csv_export::{export_csv, ExportSettings};
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

/// Magic hlavička SQLite (MMEX `.mmb` je SQLite súbor, doc 1019 §1).
const SQLITE_MAGIC: &[u8] = b"SQLite format 3\0";

/// Tabuľky, ktorých počty strážia (g). `fin_applied_op` je počítadlo
/// aplikovaných operácií — nová operácia by zmenilo práve ono.
const GUARDED_TABLES: [&str; 13] = [
    "fin_book",
    "fin_member",
    "fin_category",
    "fin_applied_op",
    "fin_projection_meta",
    "fin_account",
    "fin_transaction",
    "fin_tag",
    "fin_tx_tag",
    "fin_payee",
    "fin_tx_split",
    "fin_field_def",
    "fin_field_value",
];

// --- helpery (vzor `finance_wi210_d130_rights.rs`) --------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi252-test-media")),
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

/// Export vracia **súbor**, nie JSON (a `.mmb` je binárny) — preto verzia,
/// ktorá vráti hlavičky a surové bajty.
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

async fn create_book_as(app: &axum::Router, shared: &SharedStore, username: &str) -> (String, String) {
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
    assert_eq!(status, StatusCode::CREATED, "member {username} ({role}): {body}");
    token
}

// --- syntetické knižné dáta (WI 216: žiadne MMEX fixtúry) ------------------

async fn make_account(app: &axum::Router, book: &str, token: &str, name: &str, kind: &str) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book}/accounts"),
        Some(token),
        Some(json!({
            "name": name,
            "type": kind,
            "currency": "EUR",
            "initial_balance": "100.00"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "účet {name}: {body}");
    body["account_id"].as_str().unwrap().to_string()
}

async fn make_category(
    app: &axum::Router,
    book: &str,
    token: &str,
    name: &str,
) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book}/categories"),
        Some(token),
        Some(json!({"name": name, "kind": "expense"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kategória {name}: {body}");
    body["category_id"].as_str().unwrap().to_string()
}

async fn make_payee(app: &axum::Router, book: &str, token: &str, name: &str) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book}/payees"),
        Some(token),
        Some(json!({"name": name})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "príjemca {name}: {body}");
    body["payee_id"].as_str().unwrap().to_string()
}

async fn make_tag(app: &axum::Router, book: &str, token: &str, name: &str) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book}/tags"),
        Some(token),
        Some(json!({"name": name})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "štítok {name}: {body}");
    body["tag_id"].as_str().unwrap().to_string()
}

#[allow(clippy::too_many_arguments)]
async fn make_txn(
    app: &axum::Router,
    book: &str,
    token: &str,
    account: &str,
    date: &str,
    amount: &str,
    category: Option<&str>,
    payee: Option<&str>,
    note: &str,
) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book}/transactions"),
        Some(token),
        Some(json!({
            "account_id": account,
            "date": date,
            "amount": amount,
            "category_id": category,
            "payee_id": payee,
            "note": note,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "transakcia {date} {amount}: {body}");
    body["tx_id"].as_str().unwrap().to_string()
}

/// Kniha s účtmi, kategóriami (parent + child), príjemcom, štítkom,
/// rozdelenou transakciou a vyrovnanou položkou — aby každý formát mal čo
/// emitovať a mapovanie sa nedalo splniť prázdnych vstupom.
async fn seed_book(app: &axum::Router, shared: &SharedStore, who: &str) -> (String, String) {
    let (book, token) = create_book_as(app, shared, who).await;
    let checking = make_account(app, &book, &token, "Bežný účet", "checking").await;
    let cash = make_account(app, &book, &token, "Hotovosť", "cash").await;
    let parent = make_category(app, &book, &token, "Potraviny").await;
    let child = make_category(app, &book, &token, "Ovocie").await;
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book}/categories/{child}/move"),
        Some(&token),
        Some(json!({"parent_id": parent})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "presun kategórie: {body}");
    let payee = make_payee(app, &book, &token, "Albert").await;
    let tag = make_tag(app, &book, &token, "dovoz").await;

    let t1 = make_txn(
        app,
        &book,
        &token,
        &checking,
        "2026-03-01",
        "-12.50",
        Some(&child),
        Some(&payee),
        "nákup",
    )
    .await;
    let t2 = make_txn(app, &book, &token, &checking, "2026-03-05", "100.00", None, None, "výplata").await;
    make_txn(app, &book, &token, &cash, "2026-02-20", "-3.00", None, None, "káva").await;
    // rozdelená transakcia: dva riadky, súčet = suma
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book}/transactions"),
        Some(&token),
        Some(json!({
            "account_id": checking,
            "date": "2026-03-10",
            "amount": "10.00",
            "note": "nákup s rozdelením",
            "splits": [
                {"amount": "6.00", "category_id": child, "note": "jedlo"},
                {"amount": "4.00", "note": "doprava"}
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "split: {body}");

    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book}/transactions/{t1}/tags"),
        Some(&token),
        Some(json!({"tag_id": tag})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "štítok: {body}");
    let (status, body) = call(
        app,
        Method::PUT,
        &format!("/m/finance/books/{book}/transactions/{t2}"),
        Some(&token),
        Some(json!({"status": "reconciled"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "status: {body}");
    (book, token)
}

/// Počty strážených tabuliek. Index je pozícia v [`GUARDED_TABLES`], aby
/// správa o zmene povedala **ktorá** tabuľka sa zmenila.
fn table_counts(shared: &SharedStore) -> Vec<i64> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    GUARDED_TABLES
        .iter()
        .map(|t| {
            s.read_conn()
                .query_row(&format!("SELECT COUNT(1) FROM {t}"), [], |r| r.get::<_, i64>(0))
                .unwrap_or_else(|e| panic!("count {t}: {e}"))
        })
        .collect()
}

fn assert_same_counts(before: &[i64], after: &[i64], context: &str) {
    for (i, (b, a)) in before.iter().zip(after).enumerate() {
        assert_eq!(
            b,
            a,
            "{context}: tabuľka {} sa zmenila ({b} → {a}) — export je čítacia cesta",
            GUARDED_TABLES[i]
        );
    }
}

// ---------------------------------------------------------------------------
// (a) routa je deklarovaná: ROUTES + REST_RIGHTS (Authenticated)
// ---------------------------------------------------------------------------

#[test]
fn wi252_export_route_deklarovana_get_authenticated() {
    const PATH: &str = "/m/finance/books/{b}/export";
    assert!(
        node::modules::finance::ROUTES
            .iter()
            .any(|(p, m)| *p == PATH && *m == axum::http::Method::GET),
        "routa {PATH} musí byť v ROUTES (GET)"
    );
    let right = declared_right(node::modules::finance::REST_RIGHTS, PATH, "GET")
        .unwrap_or_else(|| panic!("routa {PATH} musí mať záznam v REST_RIGHTS"));
    assert_eq!(
        right,
        RestRight::Authenticated,
        "{PATH}: abeceda práv knihy — uzol overí reláciu, rolu stráži matica"
    );
}

// ---------------------------------------------------------------------------
// (b) CSV: 200 + Content-Type + Content-Disposition + hlavička z exportéra
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi252_csv_ok_content_headers_a_hlavicka_sedi_s_exporterom() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book, token) = seed_book(&app, &shared, "wi252-csv").await;

    let (status, headers, bytes) = call_raw(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book}/export?format=csv"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "csv export: {}", String::from_utf8_lossy(&bytes));
    assert_eq!(
        headers.get(axum::http::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some("text/csv; charset=utf-8"),
        "CSV musí byť text/csv"
    );
    let id8: String = book.chars().take(8).collect();
    assert_eq!(
        headers
            .get(axum::http::header::CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok()),
        Some(format!("attachment; filename=\"book-{id8}-csv.csv\"").as_str()),
        "príloha s menom book-<id8>-csv.csv"
    );

    // **Hlavička súboru pochádza z exportéra**, nie z mojej kópie: rovnaké
    // nastavenie, aké používa route (miera knihy EUR = 2, formát dátumu
    // `YYYY-MM-DD` → `Ymd`, stĺpec Tagy zapnutý, vlastné polia vypnuté).
    let settings = ExportSettings {
        currency_scale: 2,
        include_tags: true,
        include_udf: false,
        ..Default::default()
    };
    let reference = export_csv(&[], &settings).expect("exportér s prázdnych vstupom");
    let body = String::from_utf8(bytes).expect("UTF-8");
    let got_header = body.lines().next().unwrap_or_default();
    let want_header = reference.csv.lines().next().unwrap_or_default();
    assert_eq!(got_header, want_header, "hlavička CSV sa nezhoduje s exportérom");
    assert!(
        body.lines().count() >= 5,
        "transakcií (aj rozdelené čiary) je v súbore málo:\n{body}"
    );
    // kladná `Suma` + `Typ` slovom (WI 240) je vec exportéra; tu strážim,
    // že sa napojením nestratili dáta: príjemca, **menová** cesta kategórie
    // (exportér ju rozkladá na stĺpce `Kategória`/`Podkategória` po `:`) a
    // stĺpec `Tagy`, ktorý route vypína len pre vlastné polia.
    assert!(body.contains("Albert"), "príjemca chýba:\n{body}");
    assert!(
        body.contains(",Potraviny,Ovocie,"),
        "menová cesta kategórie (Potraviny → Ovocie) chýba:\n{body}"
    );
    assert!(body.contains("dovoz"), "štítok chýba:\n{body}");
}

// ---------------------------------------------------------------------------
// (c) QIF: 200 a `!Type:` hlavička
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi252_qif_ok() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book, token) = seed_book(&app, &shared, "wi252-qif").await;

    let (status, headers, bytes) = call_raw(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book}/export?format=qif"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "qif export: {}", String::from_utf8_lossy(&bytes));
    assert_eq!(
        headers.get(axum::http::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some("text/plain; charset=utf-8"),
        "QIF nie je registrovaný typ — text/plain"
    );
    let id8: String = book.chars().take(8).collect();
    assert_eq!(
        headers
            .get(axum::http::header::CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok()),
        Some(format!("attachment; filename=\"book-{id8}-qif.qif\"").as_str())
    );
    let body = String::from_utf8(bytes).expect("UTF-8");
    assert!(body.starts_with("!Type:"), "QIF musí začať `!Type:`:\n{body}");
    assert!(body.contains("^"), "záznamy QIF oddeluje ^:\n{body}");
}

// ---------------------------------------------------------------------------
// (d) OFX a XML: 200 a správny typ
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi252_ofx_a_xml_ok() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book, token) = seed_book(&app, &shared, "wi252-ofxxml").await;
    let id8: String = book.chars().take(8).collect();

    for (fmt, ctype) in [("ofx", "text/plain; charset=utf-8"), ("xml", "text/xml; charset=utf-8")] {
        let (status, headers, bytes) = call_raw(
            &app,
            Method::GET,
            &format!("/m/finance/books/{book}/export?format={fmt}"),
            Some(&token),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{fmt} export: {}", String::from_utf8_lossy(&bytes));
        assert_eq!(
            headers.get(axum::http::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()),
            Some(ctype),
            "{fmt}: Content-Type"
        );
        assert_eq!(
            headers
                .get(axum::http::header::CONTENT_DISPOSITION)
                .and_then(|v| v.to_str().ok()),
            Some(format!("attachment; filename=\"book-{id8}-{fmt}.{fmt}\"").as_str()),
            "{fmt}: Content-Disposition"
        );
        assert!(!bytes.is_empty(), "{fmt}: prázdny súbor");
    }
}

// ---------------------------------------------------------------------------
// (d) `.mmb`: 200, binárny SQLite súbor MMEX schémy
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi252_mmb_ok_binary_sqlite() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book, token) = seed_book(&app, &shared, "wi252-mmb").await;

    let (status, headers, bytes) = call_raw(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book}/export?format=mmb"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "mmb export");
    assert_eq!(
        headers.get(axum::http::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some("application/vnd.sqlite3"),
        ".mmb je SQLite, nie text"
    );
    let id8: String = book.chars().take(8).collect();
    assert_eq!(
        headers
            .get(axum::http::header::CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok()),
        Some(format!("attachment; filename=\"book-{id8}-mmb.mmb\"").as_str())
    );
    assert!(
        bytes.starts_with(SQLITE_MAGIC),
        "prvých 16 bajtov nie je magic SQLite (dostalo sa {} bajtov)",
        bytes.len()
    );
    // `sqlite_master` uchováva `CREATE TABLE` ako text — dôkaz, že ide o
    // MMEX schému (WI 226), nie o hocijakú SQLite databázu.
    let as_text = String::from_utf8_lossy(&bytes);
    for table in ["ACCOUNTLIST_V1", "CHECKINGACCOUNT_V1", "CURRENCYFORMATS_V1"] {
        assert!(as_text.contains(table), ".mmb neobsahuje tabuľku {table}");
    }
}

// ---------------------------------------------------------------------------
// (e) neznámy / chýbajúci formát = menovitá 400
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi252_neznamy_format_400_export_format_unknown() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book, token) = seed_book(&app, &shared, "wi252-format").await;

    // **WI 352:** `xlsx` už nie je neznámy formát — je to podporovaný token
    // (stráha ho `wi352_rest_xlsx_200_a_magic_header_nie_400` ako 200).
    // Prísnosť parsovania preto strážime tokenom, ktorý v zozname nie je
    // nikdy: `pdf` je formát faktúry (WI 340), nie exportu knihy.
    for query in ["format=pdf", "format=CSV", ""] {
        let path = if query.is_empty() {
            format!("/m/finance/books/{book}/export")
        } else {
            format!("/m/finance/books/{book}/export?{query}")
        };
        let (status, body) = call(&app, Method::GET, &path, Some(&token), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {body}");
        assert_eq!(
            body["code"].as_str(),
            Some("export_format_unknown"),
            "menovitý kód pre {path}: {body}"
        );
        // správa menuje to, čo route reálne vie (D-64: chyba, ktorá nepomenuje
        // podporované hodnoty, nutí klienta skúšať)
        let msg = body["error"].as_str().unwrap_or_default().to_string();
        for f in ["csv", "qif", "ofx", "xml", "mmb", "xlsx"] {
            assert!(msg.contains(f), "správa nespomína {f}: {msg}");
        }
    }
}

// ---------------------------------------------------------------------------
// (f) role: owner + Správca áno, accountant/member/reader 403, nečlen 404
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi252_export_vyzaduje_manager_a_neclen_je_404() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book, owner) = seed_book(&app, &shared, "wi252-roles").await;

    // Vlastník 200
    let (status, _, _) = call_raw(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book}/export?format=csv"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "vlastník exportuje");

    // Správca 200
    let manager = add_member(&app, &shared, &owner, &book, "wi252-manager", "manager").await;
    let (status, _, _) = call_raw(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book}/export?format=csv"),
        Some(&manager),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "správca exportuje");

    // accountant, member aj reader: 403 `not_manager` (matica `export`)
    for role in ["accountant", "member", "reader"] {
        let user = format!("wi252-{role}");
        let token = add_member(&app, &shared, &owner, &book, &user, role).await;
        let (status, body) = call(
            &app,
            Method::GET,
            &format!("/m/finance/books/{book}/export?format=csv"),
            Some(&token),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{role}: {body}");
        assert_eq!(body["code"].as_str(), Some("not_manager"), "{role}: {body}");
    }

    // nečlen: 404 `book_not_found` — kniha pre neho neexistuje
    let (_acc, stranger) = make_session(&shared, "wi252-stranger", &[&seed_for("wi252-stranger")]);
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book}/export?format=csv"),
        Some(&stranger),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "nečlen: {body}");
    assert_eq!(body["code"].as_str(), Some("book_not_found"), "nečlen: {body}");
}

// ---------------------------------------------------------------------------
// (g) export **nič** nezapíše do úložne (žiadny `fin.op`, žiadny INSERT)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi252_export_nezapise_do_ulozne() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book, token) = seed_book(&app, &shared, "wi252-nowrite").await;

    let before = table_counts(&shared);
    assert!(
        before.iter().any(|c| *c > 0),
        "kniha musí mať dáta, inak test nič nestrážia: {before:?}"
    );

    // **WI 352:** `xlsx` je podporovaný formát a je to tiež **čítacia**
    // cesta — generuje sa do bufferu, nie na disk.
    for fmt in ["csv", "qif", "ofx", "xml", "mmb", "xlsx"] {
        let (status, _, bytes) = call_raw(
            &app,
            Method::GET,
            &format!("/m/finance/books/{book}/export?format={fmt}"),
            Some(&token),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{fmt}: export zlyhal");
        assert!(!bytes.is_empty(), "{fmt}: prázdna odpoveď");
        assert_same_counts(&before, &table_counts(&shared), &format!("po {fmt}"));
    }

    // aj neúspešné požiadavky (400, 403) nič nenapíšu. **WI 352:** token
    // `xlsx` už nie je neznámy, neznámy je `pdf`.
    let (status, _) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book}/export?format=pdf"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_same_counts(&before, &table_counts(&shared), "po 400");
}

// ---------------------------------------------------------------------------
// prázdna kniha: exportér neodmieta prázdny vstup (WI 216) → 200 pre všetkých
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi252_prazdna_kniha_exportuje_vsetky_formaty() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book, token) = create_book_as(&app, &shared, "wi252-empty").await;

    // **WI 352:** XLSX je formát navyše; prázdna kniha nesmie zlyhať ani on
    // (WI 216 — generátor neodmieta prázdny vstup).
    for fmt in ["csv", "qif", "ofx", "xml", "mmb", "xlsx"] {
        let (status, _, bytes) = call_raw(
            &app,
            Method::GET,
            &format!("/m/finance/books/{book}/export?format={fmt}"),
            Some(&token),
            None,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "prázdna kniha, {fmt}: {}",
            String::from_utf8_lossy(&bytes)
        );
        assert!(!bytes.is_empty(), "prázdna kniha, {fmt}: prázdna odpoveď");
    }
}
