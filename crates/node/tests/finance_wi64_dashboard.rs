#![cfg(feature = "module-finance")]
//! **WI 64 (MYHSN-88 F18m rez 1):** dashboard číta **iba projekcie** —
//! `GET /m/finance/books/{b}/dashboard?month=YYYY-MM`.
//!
//! Čo tento súbor dokazuje (DoD rezu 1):
//! - **`month` je povinný a tvarovaný**: 400 `month_required` / 400
//!   `month_bad` — uzol si nesmie ticho vybrať mesiac (D-64),
//! - **súčet mesiaca nesmie klamať oproti zoznamu**: trash (DELETE),
//!   void (`status: void`) a mimomesačné transakcie do neho nepatria —
//!   ten istý predikát ako zostatok (`status <> 'void'`, D-09 trash),
//! - **meny sa nesčítavajú do jednej zmetky**: EUR (scale 2) a JPY
//!   (scale 0) majú vlastnú groupu, suma je reťazec minor units (D-68),
//! - **top kategórie**: poradie od najväčšieho výdavku, príjmová
//!   kategória a „bez kategórie" v nich nie sú, strop 5 + `truncated`,
//! - **recent**: strop 5, zoradenie date DESC, `truncated: true`,
//! - **zostatky účtov** idú cez `balance_sql(Basis::All)` — súčet
//!   `initial_balance + Σ amount` vrátane budúcnosti, trashnutý účet
//!   v zozname nie je,
//! - **rozsah je polotvorený**: `[YYYY-MM-01, ďalší-01)` — december
//!   ukazuje `2026-12-01 … 2027-01-01`,
//! - **cudzinec nedostane ani 403** — 404 `book_not_found` (kniha pre
//!   neho neexistuje, D-36),
//! - **prázdny mesiac je 200 s prázdnymi polami**, nie chyba.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use node::api::SharedStore;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (vzor finance_wi65_report.rs) ----------------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi64-dash-test-media")),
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
    (acc.id, to_hex_local(&token))
}

fn to_hex_local(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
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
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    let json = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|e| {
            panic!(
                "nie JSON pre {method} {path} (status {status}): {e}\ntelo: {}",
                String::from_utf8_lossy(&bytes[..bytes.len().min(400)])
            )
        })
    };
    (status, json)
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
    (
        resp["book"]["book_id"].as_str().unwrap().to_string(),
        token,
    )
}

async fn account(
    app: &axum::Router,
    book_id: &str,
    token: &str,
    name: &str,
    currency: &str,
    initial: Option<&str>,
) -> String {
    let mut body = json!({"name": name, "type": "checking", "currency": currency});
    if let Some(i) = initial {
        body["initial_balance"] = json!(i);
    }
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(token),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "účet: {resp}");
    resp["account_id"].as_str().unwrap().to_string()
}

async fn category(app: &axum::Router, book_id: &str, token: &str, name: &str) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/categories"),
        Some(token),
        Some(json!({"name": name, "kind": "expense"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kategória: {resp}");
    resp["category_id"].as_str().unwrap().to_string()
}

#[allow(clippy::too_many_arguments)]
async fn txn(
    app: &axum::Router,
    book_id: &str,
    token: &str,
    account_id: &str,
    date: &str,
    amount: &str,
    category_id: Option<&str>,
    note: &str,
    status: Option<&str>,
) -> String {
    let mut body = json!({"account_id": account_id, "date": date, "amount": amount, "note": note});
    if let Some(c) = category_id {
        body["category_id"] = json!(c);
    }
    if let Some(s) = status {
        body["status"] = json!(s);
    }
    let (st, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(token),
        Some(body),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "txn {date} {amount}: {resp}");
    resp["tx_id"].as_str().unwrap().to_string()
}

async fn dash(app: &axum::Router, book_id: &str, token: &str, query: &str) -> (StatusCode, Value) {
    call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/dashboard{query}"),
        Some(token),
        None,
    )
    .await
}

// --- 1) `month` je povinný a tvarovaný --------------------------------------

#[tokio::test]
async fn wi64_month_povinny_a_tvarovany() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, tok) = book(&app, &shared, "WI64 month").await;

    let (s, r) = dash(&app, &b, &tok, "").await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "bez month: {r}");
    assert_eq!(r["code"].as_str(), Some("month_required"), "{r}");

    for bad in ["2026-13", "202611", "2026-1", "2026-00", "abcd-ef", "2026-11-01"] {
        let (s, r) = dash(&app, &b, &tok, &format!("?month={bad}")).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "month `{bad}`: {r}");
        assert_eq!(r["code"].as_str(), Some("month_bad"), "month `{bad}`: {r}");
    }

    let (s, r) = dash(&app, &b, &tok, "?month=2026-11").await;
    assert_eq!(s, StatusCode::OK, "platný month: {r}");
    assert_eq!(r["month"], json!("2026-11"));
    assert_eq!(r["range"]["from"], json!("2026-11-01"));
    assert_eq!(r["range"]["to_exclusive"], json!("2026-12-01"));
}

// --- 2) december: rozsah prechádza do budúceho roka --------------------------

#[tokio::test]
async fn wi64_decembrovy_rozsah_prekrocí_rok() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, tok) = book(&app, &shared, "WI64 dec").await;
    let (s, r) = dash(&app, &b, &tok, "?month=2026-12").await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["range"]["to_exclusive"], json!("2027-01-01"));
}

// --- 3) súčet mesiaca: trash, void a mimomesiac von --------------------------

#[tokio::test]
async fn wi64_sucet_mesiaca_vyluci_trash_void_a_mimomesiac() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, tok) = book(&app, &shared, "WI64 sucet").await;
    let a = account(&app, &b, &tok, "Hotovosť", "EUR", None).await;

    // v mesiaci: príjem +1500.00, výdavok -200.00
    txn(&app, &b, &tok, &a, "2026-11-05", "1500.00", None, "výplata", None).await;
    txn(&app, &b, &tok, &a, "2026-11-10", "-200.00", None, "nájom", None).await;
    // mimo mesiaca: október a december (hranica to_exclusive je otvorená)
    txn(&app, &b, &tok, &a, "2026-10-20", "-50.00", None, "október", None).await;
    txn(&app, &b, &tok, &a, "2026-12-01", "-60.00", None, "december", None).await;
    // void: status void sa nepočíta ani do príjmov, ani do výdavkov
    txn(&app, &b, &tok, &a, "2026-11-11", "-99.00", None, "zrusene", Some("void")).await;
    // trash: DELETE a pred mesiacom — v mesiaci bol, dnes v ňom nie je
    let t6 = txn(&app, &b, &tok, &a, "2026-11-12", "-77.00", None, "do košíka", None).await;
    let (s, r) = call(&app, Method::DELETE, &format!("/m/finance/books/{b}/transactions/{t6}"), Some(&tok), None).await;
    assert_eq!(s, StatusCode::OK, "trash: {r}");

    let (s, r) = dash(&app, &b, &tok, "?month=2026-11").await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let totals = r["totals"].as_array().unwrap();
    assert_eq!(totals.len(), 1, "jedna mena, jedna grupa: {r}");
    let t = &totals[0];
    assert_eq!(t["currency"], json!("EUR"));
    assert_eq!(t["currency_scale"], json!(2));
    // minor units ako reťazce (D-68): 1500.00 → 150000, -200.00 → -20000
    assert_eq!(t["income_minor"], json!("150000"), "{r}");
    assert_eq!(t["expense_minor"], json!("-20000"), "{r}");
    assert_eq!(t["tx_count"], json!(2), "void/trash/mimomesiac von: {r}");
}

// --- 4) meny sa nesčítavajú do jednej zmetky ---------------------------------

#[tokio::test]
async fn wi64_merky_maju_vlastnu_groupu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, tok) = book(&app, &shared, "WI64 meny").await;
    let eur = account(&app, &b, &tok, "EUR účet", "EUR", None).await;
    let jpy = account(&app, &b, &tok, "JPY účet", "JPY", None).await;

    txn(&app, &b, &tok, &eur, "2026-11-05", "10.00", None, "prijem", None).await;
    txn(&app, &b, &tok, &jpy, "2026-11-06", "1500", None, "prijem jpy", None).await;

    let (s, r) = dash(&app, &b, &tok, "?month=2026-11").await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let totals = r["totals"].as_array().unwrap();
    assert_eq!(totals.len(), 2, "EUR a JPY samostatne: {r}");
    let j = totals.iter().find(|g| g["currency"] == json!("JPY")).unwrap();
    assert_eq!(j["currency_scale"], json!(0), "mierka z účtu, nie tichá 2: {r}");
    assert_eq!(j["income_minor"], json!("1500"), "minor units JPY: {r}");
    let e = totals.iter().find(|g| g["currency"] == json!("EUR")).unwrap();
    assert_eq!(e["income_minor"], json!("1000"), "minor units EUR: {r}");
}

// --- 5) top kategórie: poradie, vylúčenia, strop -----------------------------

#[tokio::test]
async fn wi64_top_kategorie_poradie_vylucenia_a_strop() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, tok) = book(&app, &shared, "WI64 top").await;
    let a = account(&app, &b, &tok, "Účet", "EUR", None).await;
    let jedlo = category(&app, &b, &tok, "Jedlo").await;
    let doprava = category(&app, &b, &tok, "Doprava").await;
    let nabtok = category(&app, &b, &tok, "Nábytok").await;

    // výdavky: Doprava -500, Jedlo -300, Nábytok -100
    txn(&app, &b, &tok, &a, "2026-11-02", "-500.00", Some(&doprava), "vlak", None).await;
    txn(&app, &b, &tok, &a, "2026-11-03", "-300.00", Some(&jedlo), "nakup", None).await;
    txn(&app, &b, &tok, &a, "2026-11-04", "-100.00", Some(&nabtok), "stol", None).await;
    // bez kategórie — NIE je to kategória, nesmie sa tváriť ako grupa
    txn(&app, &b, &tok, &a, "2026-11-05", "-400.00", None, "bez kat", None).await;
    // príjmová kategória do rebríčka výdavkov nepatrí
    let prijem = category(&app, &b, &tok, "Príjem").await;
    txn(&app, &b, &tok, &a, "2026-11-06", "50.00", Some(&prijem), "prijem v kat", None).await;

    let (s, r) = dash(&app, &b, &tok, "?month=2026-11").await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let top = r["top_categories"].as_array().unwrap();
    assert_eq!(top.len(), 3, "tri kategorizované výdavky: {r}");
    assert_eq!(top[0]["name"], json!("Doprava"), "najväčší výdavok prvý: {r}");
    assert_eq!(top[0]["sum_minor"], json!("-50000"));
    assert_eq!(top[1]["name"], json!("Jedlo"));
    assert_eq!(top[2]["name"], json!("Nábytok"));
    let ids: Vec<&str> = top.iter().map(|g| g["category_id"].as_str().unwrap()).collect();
    assert!(!ids.contains(&prijem.as_str()), "príjmová kategória von: {r}");
    assert_eq!(r["top_categories_truncated"], json!(false));

    // strop 5: pridaj štvrtú a piatu a šiestu — vráti sa 5 a truncated
    for i in 0..3 {
        let c = category(&app, &b, &tok, &format!("Kat{i}")).await;
        txn(&app, &b, &tok, &a, "2026-11-07", "-10.00", Some(&c), &format!("drobnot{i}"), None).await;
    }
    let (s, r) = dash(&app, &b, &tok, "?month=2026-11").await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["top_categories"].as_array().unwrap().len(), 5, "strop 5: {r}");
    assert_eq!(r["top_categories_truncated"], json!(true), "orezanie povie sama: {r}");
}

// --- 6) recent: strop a poradie ----------------------------------------------

#[tokio::test]
async fn wi64_recent_strop_a_poradie() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, tok) = book(&app, &shared, "WI64 recent").await;
    let a = account(&app, &b, &tok, "Účet", "EUR", None).await;
    for d in 1..=7 {
        txn(&app, &b, &tok, &a, &format!("2026-11-{d:02}"), "-1.00", None, &format!("t{d}"), None).await;
    }
    let (s, r) = dash(&app, &b, &tok, "?month=2026-11").await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let recent = r["recent"].as_array().unwrap();
    assert_eq!(recent.len(), 5, "strop 5: {r}");
    assert_eq!(r["recent_truncated"], json!(true));
    let dates: Vec<&str> = recent.iter().map(|t| t["date"].as_str().unwrap()).collect();
    assert_eq!(dates, vec!["2026-11-07", "2026-11-06", "2026-11-05", "2026-11-04", "2026-11-03"]);
    assert_eq!(recent[0]["amount_minor"], json!("-100"), "minor units reťazec: {r}");
}

// --- 7) zostatky: initial + suma, trashnutý účet von -------------------------

#[tokio::test]
async fn wi64_zostatky_uctov_a_trashnuty_ucet() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, tok) = book(&app, &shared, "WI64 zodstatky").await;
    let a = account(&app, &b, &tok, "S základom", "EUR", Some("100.00")).await;
    let t = account(&app, &b, &tok, "Do koša", "EUR", Some("50.00")).await;

    txn(&app, &b, &tok, &a, "2026-11-05", "-30.00", None, "vydaj", None).await;
    txn(&app, &b, &tok, &a, "2027-03-01", "-5.00", None, "buduca", None).await;
    let (s, r) = call(&app, Method::DELETE, &format!("/m/finance/books/{b}/accounts/{t}"), Some(&tok), None).await;
    assert_eq!(s, StatusCode::OK, "trash účtu: {r}");

    let (s, r) = dash(&app, &b, &tok, "?month=2026-11").await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let accs = r["accounts"].as_array().unwrap();
    assert_eq!(accs.len(), 1, "trashnutý účet v dashboardu nie je: {r}");
    assert_eq!(accs[0]["account_id"], json!(a));
    // zostatok = základ + Σ (vrátane budúcej transakcie — zhodné s
    // balance_sql(Basis::All) viazaným na ALL_TIMES)
    assert_eq!(accs[0]["balance_minor"], json!("6500"), "100.00 - 30.00 - 5.00: {r}");
}

// --- 8) cudzinec: 404, nie 403 -----------------------------------------------

#[tokio::test]
async fn wi64_cudzinec_dostane_404_book_not_found() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, _tok) = book(&app, &shared, "WI64 cudzinec").await;
    let (_uid, outsider) = make_session(&shared, "cudzinec-wi64", &[&seed_for("outsider-wi64")]);
    let (s, r) = dash(&app, &b, &outsider, "?month=2026-11").await;
    assert_eq!(s, StatusCode::NOT_FOUND, "kniha pre neho neexistuje: {r}");
    assert_eq!(r["code"].as_str(), Some("book_not_found"), "{r}");
}

// --- 9) prázdny mesiac: 200 s prázdnymi poľami, nie chyba --------------------

#[tokio::test]
async fn wi64_prazdny_mesiac_je_200() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, tok) = book(&app, &shared, "WI64 prazdny").await;
    let (s, r) = dash(&app, &b, &tok, "?month=2020-01").await;
    assert_eq!(s, StatusCode::OK, "prázdny mesiac nie je chyba: {r}");
    assert_eq!(r["totals"].as_array().unwrap().len(), 0);
    assert_eq!(r["top_categories"].as_array().unwrap().len(), 0);
    assert_eq!(r["recent"].as_array().unwrap().len(), 0);
    // D-35: rozpočty nie sú projekcia — rez 1 ich v dashboarde zámerne nemá
    assert!(r["budgets"].is_null(), "rozpočty von z rezu 1: {r}");
    assert!(r["budgets_note"].is_string());
}

// --- 10) WI 443 (časť B): noha prevodu nie je príjem ani výdavok -------------
//
// Dashboard vylučuje nohy s **živou** väzbou z `fin_transfer_link` — oba
// mechanizmy prevodu (cross-book `txn_transfer` aj pár z importu
// `txn_create` + `transfer_link`). Predikát má jedinú definíciu
// (`transfer_link::EXCLUDE_LIVE_TRANSFER_LEGS`, D-37); tu sa meria jej
// účinok. `COUNT(*)` stojí v tom istom dopyte ako `SUM()` — testy čítajú
// obe čísla naraz, aby počet nemohol sedieť k sume a nesedieť k zoznamu.

/// tx_id nohy podľa sumy — import neodpovedá id, suma je vo fixtúre
/// unikátna. Jednoriadkový lookup, žiadne poradie, žiadne uuid: flaky
/// pasca (pevne napísaný `Vec` proti `ORDER BY uuid`) sa tu nevytvára.
fn q_txid(shared: &SharedStore, book_id: &str, amount: i64) -> String {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(
            "SELECT tx_id FROM fin_transaction WHERE book_id = ?1 AND amount = ?2",
            rusqlite::params![book_id, amount],
            |r| r.get::<_, String>(0),
        )
        .unwrap_or_else(|e| panic!("noha {amount} v knihe {book_id}: {e}"))
}

/// Druhá kniha **toho istého** ownera — cross-book prevod potrebuje právo
/// zápisu v zdrojovej aj cieľovej knihe (`create_transfer`, invariant 1).
async fn second_book(app: &axum::Router, token: &str, name: &str) -> String {
    let (s, r) = call(
        app,
        Method::POST,
        "/m/finance/books",
        Some(token),
        Some(json!({"name": name, "template": "empty"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "druhá kniha: {r}");
    r["book"]["book_id"].as_str().unwrap().to_string()
}

/// **Mechanizmus cross-book (`txn_transfer`):** prevod 500 € z A do B nesmie
/// v A zvýšiť výdavok ani v B príjem. Zdrojová noha stojí pod knihou A,
/// cieľová pod B (časť A) — vylúčenie musí platiť na oboch stranách.
#[tokio::test]
async fn wi443_dashboard_prevod_cross_book_vyluci_obidve_nohy() {
    let shared = store();
    let app = router_with(shared.clone());
    let (a, tok) = book(&app, &shared, "WI443 cross").await;
    let b = second_book(&app, &tok, "WI443 cross B").await;
    let acc_a = account(&app, &a, &tok, "Účet A", "EUR", None).await;
    let acc_b = account(&app, &b, &tok, "Účet B", "EUR", None).await;

    // bežné pohyby v A: príjem +1500, výdavok −200
    txn(&app, &a, &tok, &acc_a, "2026-11-05", "1500.00", None, "výplata", None).await;
    txn(&app, &a, &tok, &acc_a, "2026-11-10", "-200.00", None, "nájom", None).await;

    let (s, r) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{a}/transfers"),
        Some(&tok),
        Some(json!({
            "account_id": acc_a,
            "to_book_id": b,
            "to_account_id": acc_b,
            "date": "2026-11-07",
            "amount": "500.00",
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "prevod: {r}");

    // kniha A: prevod nie je výdavok — suma sedí k bežným pohybom a
    // `tx_count` (2) sedí k `SUM`, nie k trom riadkom v tabuľke
    let (s, r) = dash(&app, &a, &tok, "?month=2026-11").await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let totals = r["totals"].as_array().unwrap();
    assert_eq!(totals.len(), 1, "jedna mena, jedna grupa: {r}");
    assert_eq!(totals[0]["income_minor"], json!("150000"), "{r}");
    assert_eq!(totals[0]["expense_minor"], json!("-20000"), "noha −500 nie je výdavok: {r}");
    assert_eq!(totals[0]["tx_count"], json!(2), "COUNT vylučuje tie isté riadky ako SUM: {r}");

    // kniha B: jediná transakcia mesiaca je cieľová noha → **žiadna grupa**,
    // nie grupa s nulami: riadok je vylúčený celý
    let (s, r) = dash(&app, &b, &tok, "?month=2026-11").await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["totals"].as_array().unwrap().len(), 0, "cieľová noha +500 sa nepočíta: {r}");
}

/// **Mechanizmus import (`txn_create` + `transfer_link`, jedna kniha):** QIF
/// prevod `L[Termínovaný]` vytvorí dva legy tej istej knihy s väzbou. Ani
/// jeden nesmie vstúpiť do príjmov/výdavkov mesiaca.
#[tokio::test]
async fn wi443_dashboard_importny_par_z_qif_vyluci_obidve_nohy() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, tok) = book(&app, &shared, "WI443 qif").await;
    let bezny = account(&app, &b, &tok, "Bežný", "EUR", None).await;
    account(&app, &b, &tok, "Termínovaný", "EUR", None).await;

    txn(&app, &b, &tok, &bezny, "2026-11-05", "1500.00", None, "výplata", None).await;
    txn(&app, &b, &tok, &bezny, "2026-11-10", "-200.00", None, "nájom", None).await;

    let qif = "!Type:Bank\nD11/07/2026\nT-500.00\nL[Termínovaný]\n^\n";
    let (s, r) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{b}/import/commit"),
        Some(&tok),
        Some(json!({"file": to_hex_local(qif.as_bytes()), "account_id": bezny})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "QIF commit: {r}");
    assert_eq!(r["transfers"], json!(1), "prevod z importu: {r}");
    assert_eq!(r["per_table"]["fin_transfer_link"], json!(2), "väzba oboch nôh: {r}");

    let (s, r) = dash(&app, &b, &tok, "?month=2026-11").await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let totals = r["totals"].as_array().unwrap();
    assert_eq!(totals.len(), 1, "jedna mena, jedna grupa: {r}");
    assert_eq!(totals[0]["income_minor"], json!("150000"), "noha +500 z importu nie je príjem: {r}");
    assert_eq!(totals[0]["expense_minor"], json!("-20000"), "noha −500 z importu nie je výdavok: {r}");
    assert_eq!(totals[0]["tx_count"], json!(2), "COUNT vylučuje tie isté riadky ako SUM: {r}");
}

/// **Kôš a obnova, mechanizmus cross-book (`txn_transfer`):** kôš jednej
/// nohy sadá `trashed_on` na **oba väzbové riadky** naraz (časť A) a od
/// **WI 470** aj na **obe nohy** naraz — kôš aj obnova cross-book páru sú
/// **jedna operácia cez dve knihy** (rozhodnutie riaditeľa, voľba A;
/// `submit_pair_delete` píše dva `txn_delete`, jeden v kanáli každej knihy).
///
/// **WI 470 mení starú vetvu (vedomé prepísanie pinovania):** tento test sa
/// volal `wi443_dashboard_kos_prevodu_cross_book_pocita_zivu_nohu` a pinoval,
/// že po koši jednej nohy sa partnerova noha v druhej knihe „počíta normálne"
/// (`income_minor 50000`, `tx_count 1`). To je presne fantóm, ktorému karta
/// 470 zavrela dvere: väzba je v koši, takže `EXCLUDE_LIVE_TRANSFER_LEGS`
/// nohu nepovažuje za nohu prevodu a kniha B ukazuje príjem, ktorý nikto
/// nesplatil. Rovnaké prepísanie urobila WI 441 pre pár v tej istej knihe
/// (`wi441_dashboard_kos_importneho_paru_zmaze_obe_nohy` nižšie).
///
/// Veta zadania, obe vetvy po WI 470:
/// - noha v koši (`t.trashed_on IS NOT NULL`) — vylúčená existujúcou
///   podmienkou dopytu (nie väzbou),
/// - kôš páru sadá na **obe** nohy: v oboch knihách sa nepočíta nič a
///   obnova vracia pár do vylúčenia (živá väzba).
#[tokio::test]
async fn wi470_dashboard_kos_prevodu_cross_book_zmaze_obe_nohy() {
    let shared = store();
    let app = router_with(shared.clone());
    let (a, tok) = book(&app, &shared, "WI443 cross kos").await;
    let b = second_book(&app, &tok, "WI443 cross kos B").await;
    let acc_a = account(&app, &a, &tok, "Účet A", "EUR", None).await;
    let acc_b = account(&app, &b, &tok, "Účet B", "EUR", None).await;

    let (s, r) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{a}/transfers"),
        Some(&tok),
        Some(json!({
            "account_id": acc_a,
            "to_book_id": b,
            "to_account_id": acc_b,
            "date": "2026-11-07",
            "amount": "500.00",
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "prevod: {r}");
    let tx_from = r["tx_id_from"].as_str().unwrap().to_string();
    let tx_to = r["tx_id_to"].as_str().unwrap().to_string();

    // živá väzba: cieľová noha sa nepočíta
    let (s, r) = dash(&app, &b, &tok, "?month=2026-11").await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["totals"].as_array().unwrap().len(), 0, "živá väzba vylučuje nohu: {r}");

    // kôš zdrojovej nohy → v koši sú obe väzby **aj obe nohy** (WI 470)
    let (s, r) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{a}/transactions/{tx_from}"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "kôš nohy: {r}");
    assert_eq!(
        q_trashed_on(&shared, &a, &tx_from).as_deref(),
        Some("2026-11-07"),
        "zdrojová noha v koši"
    );
    assert_eq!(
        q_trashed_on(&shared, &b, &tx_to).as_deref(),
        Some("2026-11-07"),
        "WI 470: partnerova noha v druhej knihe MUSÍ byť v koši naraz"
    );

    // vetva 1: noha A je v koši → vylúčená (existujúcou podmienkou dopytu)
    let (s, r) = dash(&app, &a, &tok, "?month=2026-11").await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["totals"].as_array().unwrap().len(), 0, "noha v koši sa nepočíta: {r}");

    // **bývalá veta „väzba v koši, noha žije → počíta sa normálne":** po
    // WI 470 tu nie je žiadna grupa. Pred kartou tu stála `income_minor
    // 50000`, `tx_count 1` — fantómny príjem v knihe B (merané na karte).
    let (s, r) = dash(&app, &b, &tok, "?month=2026-11").await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(
        r["totals"].as_array().unwrap().len(),
        0,
        "kôš páru vylúči nohu aj v druhej knihe — žiadny fantómny príjem: {r}"
    );

    // obnova nohy A obnovuje pár inverzne (obe nohy, obe väzby) → nohy sú
    // opäť živé s živou väzbou, čiže opäť vylúčené
    let (s, r) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{a}/transactions/{tx_from}/restore"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "návrat z koša: {r}");
    assert_eq!(q_trashed_on(&shared, &a, &tx_from), None, "noha A živá");
    assert_eq!(q_trashed_on(&shared, &b, &tx_to), None, "noha B živá");
    let (s, r) = dash(&app, &b, &tok, "?month=2026-11").await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["totals"].as_array().unwrap().len(), 0, "obnova páru vylúči nohu znova: {r}");
}

/// **Kôš a obnova, mechanizmus import (`txn_create` + `transfer_link`):**
/// pár **jednej knihy** — kôš jednej nohy sadá na obe väzby **aj na obe
/// nohy** (`fin_transaction`), živá noha sa **nepočíta** a obnova vracia
/// pár do vylúčenia.
///
/// **WI 441 (rez 2, prekážka 3) mení starú vetu:** tento test pinoval,
/// že po koši jednej nohy sa partnerova noha tej istej knihy „počíta
/// normálne“ (+500 príjem). Karta 441 to označuje za chybné — kôš nohy
/// prevodu tej istej knihy musí zrušiť **obe** nohy (inak je partnerova
/// noha fantómny príjem: väzba je v koši, takže predikát
/// `EXCLUDE_LIVE_TRANSFER_LEGS` ju nepovažuje za nohu prevodu). **WI 470**
/// rovnakú vetu zavrela aj pre cross-book pár — kôš je jedna operácia cez
/// dve knihy a sadá na obe nohy (test vyššie,
/// `wi470_dashboard_kos_prevodu_cross_book_zmaze_obe_nohy`).
#[tokio::test]
async fn wi441_dashboard_kos_importneho_paru_zmaze_obe_nohy() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, tok) = book(&app, &shared, "WI443 qif kos").await;
    let bezny = account(&app, &b, &tok, "Bežný", "EUR", None).await;
    account(&app, &b, &tok, "Termínovaný", "EUR", None).await;

    let qif = "!Type:Bank\nD11/07/2026\nT-500.00\nL[Termínovaný]\n^\n";
    let (s, r) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{b}/import/commit"),
        Some(&tok),
        Some(json!({"file": to_hex_local(qif.as_bytes()), "account_id": bezny})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "QIF commit: {r}");

    // živá väzba: ani jedna noha sa nepočíta
    let (s, r) = dash(&app, &b, &tok, "?month=2026-11").await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["totals"].as_array().unwrap().len(), 0, "pár z importu sa nepočíta: {r}");

    // kôš zdrojovej nohy (−500) → v koši sú obe väzby **aj obe nohy**
    let neg = q_txid(&shared, &b, -50000);
    let pos = q_txid(&shared, &b, 50000);
    let (s, r) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{b}/transactions/{neg}"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "kôš nohy: {r}");
    assert_eq!(
        q_trashed_on(&shared, &b, &neg).as_deref(),
        Some("2026-11-07"),
        "cielená noha v koši"
    );
    assert_eq!(
        q_trashed_on(&shared, &b, &pos).as_deref(),
        Some("2026-11-07"),
        "partnerova noha tej istej knihy je v koši naraz (WI 441 prekážka 3)"
    );

    // žiadny fantóm: partnerova noha nie je živá → mesačný náhľad je prázdny
    let (s, r) = dash(&app, &b, &tok, "?month=2026-11").await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(
        r["totals"].as_array().unwrap().len(),
        0,
        "kôš páru nesmie v náhľade zanechať fantómnych +500: {r}"
    );

    // obnova obnovuje pár inverzne: obe nohy živé, obe opäť vylúčené
    let (s, r) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{b}/transactions/{neg}/restore"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "návrat z koša: {r}");
    assert_eq!(q_trashed_on(&shared, &b, &neg), None, "noha A obnovená");
    assert_eq!(q_trashed_on(&shared, &b, &pos), None, "noha B obnovená naraz");
    let (s, r) = dash(&app, &b, &tok, "?month=2026-11").await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["totals"].as_array().unwrap().len(), 0, "obnova páru vylúči nohy znova: {r}");
}

/// `trashed_on` nohy: `None` = živá, `Some(deň)` = kôš.
fn q_trashed_on(shared: &SharedStore, book_id: &str, tx_id: &str) -> Option<String> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(
            "SELECT trashed_on FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
            rusqlite::params![book_id, tx_id],
            |r| r.get::<_, Option<String>>(0),
        )
        .unwrap_or_else(|e| panic!("noha {tx_id}: {e}"))
}

/// **Nález časti B — regressia (bug existoval pred ňou, merané na base):**
/// živý účet **bez živých pohybov** (jediná transakcia v koši) dal v
/// sekcii 1 `SUM(amount) = NULL` a dashboard padol na 500 — čítanie
/// duplicovalo `balance_total_on` a zabudlo `Option` (repro bolo červené
/// aj so stiahnutými zmenami časti B). Práve tento stav vzniká, keď je
/// noha prevodu v koši, takže ho veta „kôš nohy sa nepočíta“ neobíde.
#[tokio::test]
async fn wi443_dashboard_ucet_bez_zivych_pohybov_dava_200() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, tok) = book(&app, &shared, "WI443 null sum").await;
    let a = account(&app, &b, &tok, "Účet", "EUR", None).await;
    let tx = txn(&app, &b, &tok, &a, "2026-11-05", "-10.00", None, "jediná", None).await;
    let (s, r) = call(&app, Method::DELETE, &format!("/m/finance/books/{b}/transactions/{tx}"), Some(&tok), None).await;
    assert_eq!(s, StatusCode::OK, "kôš: {r}");
    let (s, r) = dash(&app, &b, &tok, "?month=2026-11").await;
    assert_eq!(s, StatusCode::OK, "živý účet bez živých pohybov — dashboard musí odpovedať: {r}");
    let accs = r["accounts"].as_array().unwrap();
    assert_eq!(accs.len(), 1, "účet žije, je v zozname: {r}");
    assert_eq!(accs[0]["balance_minor"], json!("0"), "NULL súčet je 0, nie chyba: {r}");
}

// --- 12) WI 448 (#5237): rebríček kategórií vylúči kategorizovanú nohu -------
//
// Rozhodnutie riaditeľa #5237: nohy so živou väzbou `fin_transfer_link`
// vylúčiť aj z `top_sql` (rebríček kategórií). Dôvod (#5097): prevod nekazí
// rozpočty, a súčet kategórie je rozpočet — kategorizovaná noha z importu
// alebo z WS by inak čerpala rozpočet. Predikát nie je prepísaný: rebríček
// dostáva `transfer_link::EXCLUDE_LIVE_TRANSFER_LEGS` (D-37) a alias
// transakcie v ňom už je `t`. `SUM` aj `COUNT(*)` stoja v tom istom dopyte.
//
// Mechanizmus fixtúry: pár z importu (`txn_create` + `transfer_link`, jedna
// kniha — QIF commit) a kategória na oboch nohách cez `txn_update`. QIF aj
// OFX píšu na nohy prevodu `category_id: null` (finance_qif_import.rs /
// finance_ofx_import.rs), `.mmb` import prináša kategóriu na zdrojovej nohe
// priamo (`cat_id` v `txn_create`, mmex_import.rs) — projekcia je v oboch
// prípadoch ten istý stav: noha s kategóriou a živou väzbou. `txn_update`
// je tou istou write-cestou, akou kategóriu na nohe píše WS klient.

#[tokio::test]
async fn wi448_top_rebrickok_vyluci_kategorizovanu_nohu_importneho_paru() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, tok) = book(&app, &shared, "WI448 top").await;
    let bezny = account(&app, &b, &tok, "Bežný", "EUR", None).await;
    account(&app, &b, &tok, "Termínovaný", "EUR", None).await;
    let jedlo = category(&app, &b, &tok, "Jedlo").await;

    // regresný základ: skutočný výdavok s kategóriou — rebríček ho pozná
    txn(&app, &b, &tok, &bezny, "2026-11-10", "-200.00", Some(&jedlo), "dusené", None).await;
    let (s, r) = dash(&app, &b, &tok, "?month=2026-11").await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let baseline = r["top_categories"].clone();
    let rows = baseline.as_array().unwrap();
    assert_eq!(rows.len(), 1, "základ: jedna kategória: {r}");
    assert_eq!(rows[0]["sum_minor"], json!("-20000"), "{r}");
    assert_eq!(rows[0]["tx_count"], json!(1), "{r}");

    // importný pár (`txn_create` + `transfer_link`) a kategória na oboch
    // nohách — presne ten stav, pred ktorým #5237 chráni rozpočet
    let qif = "!Type:Bank\nD11/07/2026\nT-500.00\nL[Termínovaný]\n^\n";
    let (s, r) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{b}/import/commit"),
        Some(&tok),
        Some(json!({"file": to_hex_local(qif.as_bytes()), "account_id": bezny})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "QIF commit: {r}");
    assert_eq!(r["per_table"]["fin_transfer_link"], json!(2), "väzba oboch nôh: {r}");
    let neg = q_txid(&shared, &b, -50000);
    let pos = q_txid(&shared, &b, 50000);
    for tx in [&neg, &pos] {
        let (s, r) = call(
            &app,
            Method::PUT,
            &format!("/m/finance/books/{b}/transactions/{tx}"),
            Some(&tok),
            Some(json!({"category_id": jedlo})),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "kategória na nohe {tx}: {r}");
    }

    // stráž fixtúry: nohy SKUTOČNE majú kategóriu aj živú väzbu — inak by
    // test dokazoval len to, že v knihe nič kategorizovaného nie je
    {
        let st = shared.lock().unwrap_or_else(|p| p.into_inner());
        for tx in [&neg, &pos] {
            let cat: Option<String> = st
                .read_conn()
                .query_row(
                    "SELECT category_id FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
                    rusqlite::params![&b, tx],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(cat.as_deref(), Some(jedlo.as_str()), "noha {tx} MUSÍ mať kategóriu");
            let links: i64 = st
                .read_conn()
                .query_row(
                    "SELECT COUNT(*) FROM fin_transfer_link \
                     WHERE book_id = ?1 AND tx_id = ?2 AND trashed_on IS NULL",
                    rusqlite::params![&b, tx],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(links, 1, "noha {tx} MUSÍ mať živú väzbu");
            // WI 469: stráž dátumu — noha MUSÍ spadnúť do pýtaneho mesiaca
            // 2026-11. QifSettings::default() je DateFormat::Mdy
            // (finance_qif.rs), teda `D11/07/2026` = 2026-11-07; keby sa
            // predvolený formát zmenil, noha by padla do júla a test by
            // prešiel vakuentne (vylučoval by riadok, ktorý tam nie je).
            let date: String = st
                .read_conn()
                .query_row(
                    "SELECT date FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
                    rusqlite::params![&b, tx],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(date, "2026-11-07", "stráž: noha {tx} musí spadnúť do pýtaneho mesiaca 2026-11");
        }
    }

    // rebríček sa **nezmenil**: pole riadkov je identické s baseline
    // (jedna kategória → žiadne poradie, žiadne uuid — flaky pasca nevstáva)
    let (s, r) = dash(&app, &b, &tok, "?month=2026-11").await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(
        r["top_categories"], baseline,
        "pár s kategóriou na nohe nesmie zmeniť rebríček kategórií"
    );
    // regresia: skutočný výdavok sa počíta rovnako ako predtým
    let rows = r["top_categories"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "žiadny riadok navyše: {r}");
    assert_eq!(rows[0]["category_id"], json!(jedlo), "{r}");
    assert_eq!(rows[0]["sum_minor"], json!("-20000"), "výdavok −200 sa počíta rovnako: {r}");
    assert_eq!(rows[0]["tx_count"], json!(1), "COUNT vylučuje tie isté riadky ako SUM: {r}");
}

/// Počet riadkov nohy `tx_id` v koši (`trashed = true`) alebo živých
/// (`trashed = false`) — nad `fin_transaction` aj `fin_transfer_link`.
/// Kôš páru (WI 441) musí dať `1` na oboch tabuľkách pre obe nohy naraz.
fn kos_count(
    shared: &SharedStore,
    table: &str,
    book_id: &str,
    tx_id: &str,
    trashed: bool,
) -> i64 {
    let cond = if trashed { "IS NOT NULL" } else { "IS NULL" };
    let sql = format!(
        "SELECT COUNT(*) FROM {table} WHERE book_id = ?1 AND tx_id = ?2 AND trashed_on {cond}"
    );
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(&sql, rusqlite::params![book_id, tx_id], |r| r.get(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
}

/// **Kôš nohy prevodu je kôš celého páru aj v rebríčku (WI 469 + WI 441):**
/// predchádzajúca verzia tohto testu pinovala **starú polovičnú semantiku** —
/// kôš partnerovej nohy sadol len na väzbové riadky, kategorizovaná noha
/// zostala živá a `top_sql` ju započítal späť (fantóm −700 € v súčte). To
/// bola **chyba**: rozhodnutie riaditeľa **#5373** („Prevod je pre používateľa
/// jedna vec“, „taký fantóm je chyba a nesmie sa z neho stať pinované
/// správanie“) a karta **441** (MR 130!260) ju rušia — REST
/// `delete_txn`/`restore_txn` posiela partnerovej nohe tej istej knihy
/// vlastný `txn_delete`/restore cez `submit_pair_delete`
/// (`rest_accounts.rs`), kôš aj obnova páru sú **jedna transakcia**. Tento
/// test pínuje nové tvrdenie: kôš jednej nohy zmazne **obe** nohy aj **obe**
/// väzbové riadky a rebríček `top_categories` drží baseline (−200 € =
/// `sum_minor −20000`, `tx_count 1`) v každom kroku — **nikdy** −50000 ani
/// −70000. Kategorizovaná noha nie je v rebríčku ani pred košom (živá väzba →
/// `EXCLUDE_LIVE_TRANSFER_LEGS`), ani po ňom (noha je v koši). Cross-book
/// vetva (partnerova noha žije v druhej knihe, WI 90) zostáva otvorená na
/// karte **470** — tam fantóm doteraz zrušený nie je.
#[tokio::test]
async fn wi469_top_rebrickok_kos_nohe_prevodu_zmaze_aj_partnera_a_rebrickok_drzi_baseline() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, tok) = book(&app, &shared, "WI469 top kos").await;
    let bezny = account(&app, &b, &tok, "Bežný", "EUR", None).await;
    account(&app, &b, &tok, "Termínovaný", "EUR", None).await;
    let jedlo = category(&app, &b, &tok, "Jedlo").await;

    // regresný základ: skutočný výdavok −200 s kategóriou
    txn(&app, &b, &tok, &bezny, "2026-11-10", "-200.00", Some(&jedlo), "dusené", None).await;

    // importný pár, kategória len na **zápornej zdrojovej** nohe — stav
    // produkčného `.mmb` importu (cieľová noha kategóriu nemá)
    let qif = "!Type:Bank\nD11/07/2026\nT-500.00\nL[Termínovaný]\n^\n";
    let (s, r) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{b}/import/commit"),
        Some(&tok),
        Some(json!({"file": to_hex_local(qif.as_bytes()), "account_id": bezny})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "QIF commit: {r}");
    assert_eq!(r["per_table"]["fin_transfer_link"], json!(2), "väzba oboch nôh: {r}");
    let neg = q_txid(&shared, &b, -50000);
    let pos = q_txid(&shared, &b, 50000);
    let (s, r) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{b}/transactions/{neg}"),
        Some(&tok),
        Some(json!({"category_id": jedlo})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "kategória na nohe {neg}: {r}");

    // stráž fixtúry: noha má kategóriu, živú väzbu a dátum v pýtanom mesiaci
    // (QifSettings::default = Mdy, `D11/07/2026` = 2026-11-07; bez stráže by
    // zmena predvoleného formátu nechala test prejsť vakuentne)
    {
        let st = shared.lock().unwrap_or_else(|p| p.into_inner());
        let (cat, date): (Option<String>, String) = st
            .read_conn()
            .query_row(
                "SELECT category_id, date FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
                rusqlite::params![&b, &neg],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(cat.as_deref(), Some(jedlo.as_str()), "noha {neg} MUSÍ mať kategóriu");
        assert_eq!(date, "2026-11-07", "stráž: noha {neg} musí spadnúť do mesiaca 2026-11");
    }
    assert_eq!(kos_count(&shared, "fin_transfer_link", &b, &neg, false), 1, "noha {neg} MUSÍ mať živú väzbu");
    assert_eq!(kos_count(&shared, "fin_transfer_link", &b, &pos, false), 1, "noha {pos} MUSÍ mať živú väzbu");

    // 1) živá väzba: rebríček drží len baseline −200
    let (s, r) = dash(&app, &b, &tok, "?month=2026-11").await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let rows = r["top_categories"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "jedna kategória: {r}");
    assert_eq!(rows[0]["sum_minor"], json!("-20000"), "živá väzba vylučuje nohu: {r}");
    assert_eq!(rows[0]["tx_count"], json!(1), "{r}");

    // 2) kôš PARTNEROVEJ nohy (+500) → WI 441: v koši sú OBE nohy aj OBE
    //    väzbové riadky (`submit_pair_delete` = dva `txn_delete`, jedna
    //    SQLite transakcia). Rebríček drží baseline — noha je v koši.
    let (s, r) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{b}/transactions/{pos}"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "kôš partnerovej nohy: {r}");
    for (tx, label) in [(&neg, "kategorizovaná"), (&pos, "partnerova")] {
        assert_eq!(
            kos_count(&shared, "fin_transaction", &b, tx, true),
            1,
            "WI 441: {label} noha {tx} MUSÍ byť v koši (kôš nohy = kôš páru)"
        );
        assert_eq!(
            kos_count(&shared, "fin_transfer_link", &b, tx, true),
            1,
            "väzbový riadok nohy {tx} MUSÍ byť v koši"
        );
    }
    let (s, r) = dash(&app, &b, &tok, "?month=2026-11").await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let rows = r["top_categories"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "rovnaká kategória, žiadny riadok navyše: {r}");
    assert_eq!(rows[0]["sum_minor"], json!("-20000"), "žiadny fantóm −50000, ani −70000: {r}");
    assert_eq!(rows[0]["tx_count"], json!(1), "COUNT počíta tú istú nohu ako SUM: {r}");

    // 3) návrat partnera z koša → WI 441: vracia sa OBE nohy aj OBE väzby;
    //    noha je opäť živá s živou väzbou, čiže stále vylúčená
    let (s, r) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{b}/transactions/{pos}/restore"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "návrat z koša: {r}");
    for tx in [&neg, &pos] {
        assert_eq!(
            kos_count(&shared, "fin_transaction", &b, tx, false),
            1,
            "noha {tx} MUSÍ byť po obnove živá (obnova páru, nie nohy)"
        );
    }
    assert_eq!(kos_count(&shared, "fin_transfer_link", &b, &neg, false), 1, "väzba nohy {neg} obnovená");
    assert_eq!(kos_count(&shared, "fin_transfer_link", &b, &pos, false), 1, "väzba nohy {pos} obnovená");
    let (s, r) = dash(&app, &b, &tok, "?month=2026-11").await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let rows = r["top_categories"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{r}");
    assert_eq!(rows[0]["sum_minor"], json!("-20000"), "obnova väzby vylúči nohu znova: {r}");
    assert_eq!(rows[0]["tx_count"], json!(1), "{r}");
}
