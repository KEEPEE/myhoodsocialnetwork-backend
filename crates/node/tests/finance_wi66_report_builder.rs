#![cfg(feature = "module-finance")]
//! **WI 66 (MYHSN-90 F18o):** report builder — dotaz z uzavretých
//! stavebných blokov, žiadne užívateľské SQL ani Lua (MF-6).
//!
//! Čo tento súbor dokazuje (DoD karty):
//! - **zhoda s reportom a zoznamom**: builder agreguje tú istú množinu
//!   ako `txn_filter_sql` — súčet mesiaca sa rovná súčtu riadkov zoznamu
//!   (merané z `items[].amount_minor`, nie z hardcodovaných čísel),
//! - **uzavreté bloky**: neznámy token rozmeru/metriky/poradia má kód
//!   (`bad_group_by`, `bad_metric`, `bad_order_by`), nie tichý preklad
//!   (D-64); duplicita bloku je chyba dopytu, nie tichá deduplikácia;
//! - **peniaze (D-35/D-68)**: sumy i64 minor units ako reťazec, mierka z
//!   `currency_scale` (JPY scale 0 vlastná groupa), nikdy `f64`;
//! - **kôš (D-09)**: trash do agregácie nepatrí, `include_trashed=1`
//!   ich vráti — rovnaká semantika ako report WI 65;
//! - **metriky**: `sum_amount | count | min_amount | max_amount` s
//!   doslovnými očakávanými hodnotami;
//! - **zoradenie**: `order_by=-sum_amount` klesajúco, deterministický
//!   tie-break (kľúč, mena, mierka); NULL kľúč naposledy v oboch smeroch;
//! - **strop**: `limit` sa prerezáva na 200, nečíselný má kód
//!   `invalid_limit`; pri orezaní `truncated: true`;
//! - **brána výkonu (rovnaká ako reporty):** plán SQL z `builder_sql`
//!   (tej istej, čo púšťa handler — WI 184 puto) nesmie obsahovať
//!   dopĺňanie riadkov z tabuľky: mesiac ide cez `fin_tx_cover`,
//!   kategória cez `fin_tx_cat`;
//! - **zmluvy (D-81):** fixtúry `report_builder.json` a
//!   `error_bad_metric.json` **generuje tento test** (`UPDATE_CONTRACTS=1`),
//!   nie ruka — fixtúra je merané správanie, nie zámer.
//!
//! Clean-room: kód MMEX som nečítal.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use node::api::SharedStore;
use node::modules::finance::rest_accounts::{report_dim, report_metric};
use node::modules::finance::rest_report_builder::builder_sql;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (vzor `finance_wi65_report.rs`) --------------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi66b-test-media")),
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
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|e| panic!("nie JSON pre {method} {path}: {e}"))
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
) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(token),
        Some(json!({"name": name, "type": "checking", "currency": currency})),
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

async fn payee(app: &axum::Router, book_id: &str, token: &str, name: &str) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/payees"),
        Some(token),
        Some(json!({"name": name})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "príjemca: {resp}");
    resp["payee_id"].as_str().unwrap().to_string()
}

#[allow(clippy::too_many_arguments)]
async fn txn_full(
    app: &axum::Router,
    book_id: &str,
    token: &str,
    account_id: &str,
    date: &str,
    amount: &str,
    category_id: Option<&str>,
    payee_id: Option<&str>,
    note: &str,
) -> String {
    let mut body = json!({"account_id": account_id, "date": date, "amount": amount, "note": note});
    if let Some(c) = category_id {
        body["category_id"] = json!(c);
    }
    if let Some(p) = payee_id {
        body["payee_id"] = json!(p);
    }
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(token),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "txn {date} {amount}: {resp}");
    resp["tx_id"].as_str().unwrap().to_string()
}

#[allow(clippy::too_many_arguments)] // vzor finance_wi65_report.rs:187
async fn txn(
    app: &axum::Router,
    book_id: &str,
    token: &str,
    account_id: &str,
    date: &str,
    amount: &str,
    category_id: Option<&str>,
    note: &str,
) -> String {
    txn_full(app, book_id, token, account_id, date, amount, category_id, None, note).await
}

const BUILD: &str = "/m/finance/books/{b}/transactions/report/build";

fn build_path(book_id: &str, query: &str) -> String {
    BUILD.replace("{b}", book_id) + query
}

async fn build(app: &axum::Router, book_id: &str, token: &str, query: &str) -> (StatusCode, Value) {
    call(app, Method::GET, &build_path(book_id, query), Some(token), None).await
}

async fn build_ok(app: &axum::Router, book_id: &str, token: &str, query: &str) -> Value {
    let (status, resp) = build(app, book_id, token, query).await;
    assert_eq!(status, StatusCode::OK, "build `{query}`: {resp}");
    resp
}

/// `(kľúč groupy, reťazec minor units)` — peniaze musia byť reťazec
/// (D-68); test to trvá explicitne, aby sa nedali prepočiť na číslo.
fn group_amount(resp: &Value, field: &str) -> Vec<(Value, String)> {
    resp["groups"]
        .as_array()
        .expect("groups je pole")
        .iter()
        .map(|g| {
            let s = g[field]
                .as_str()
                .unwrap_or_else(|| panic!("{field} musí byť reťazec minor units: {g}"));
            (g["key"].clone(), s.to_string())
        })
        .collect()
}

// --- kôš (D-09): helper na soft-delete -------------------------------------

async fn trash_txn(app: &axum::Router, book_id: &str, token: &str, tx_id: &str) {
    let (status, resp) = call(
        app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/transactions/{tx_id}"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "trash txn: {resp}");
}

// --- testy ------------------------------------------------------------------

/// **Zhoda so zoznamom a reporte:** súčet po mesiacoch z buildera =
/// súčet riadkov zoznamu tej istej množiny; EUR a JPY groupy sú
/// separátne (mierka sa nesmie miešať), sumy idú reťazcom.
#[tokio::test]
async fn wi66_builder_mesiac_zhoda_so_zoznamom_a_mierkou() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi66-zhoda").await;
    let eur = account(&app, &book_id, &token, "EUR bežný", "EUR").await;
    let jpy = account(&app, &book_id, &token, "JPY hotovosť", "JPY").await;
    txn(&app, &book_id, &token, &eur, "2026-01-05", "100.50", None, "a").await;
    txn(&app, &book_id, &token, &eur, "2026-01-20", "-40.25", None, "b").await;
    txn(&app, &book_id, &token, &jpy, "2026-01-10", "9000", None, "c").await;
    txn(&app, &book_id, &token, &eur, "2026-02-01", "7.00", None, "d").await;

    let resp = build_ok(&app, &book_id, &token, "?group_by=month").await;
    assert_eq!(resp["group_by"], json!("month"));
    assert_eq!(resp["metrics"], json!(["sum_amount_minor", "tx_count"]));
    assert_eq!(resp["order_by"], json!(["key"]));
    // doslovné hodnoty: EUR 2026-01 = 10050 + (-4025) = 6025 minor;
    // JPY (scale 0) = 9000; EUR 2026-02 = 700
    let pairs = group_amount(&resp, "sum_amount_minor");
    assert_eq!(
        pairs,
        vec![
            (json!("2026-01"), "6025".to_string()),
            (json!("2026-01"), "9000".to_string()),
            (json!("2026-02"), "700".to_string()),
        ],
        "groupy (kľúč, sum): {pairs:?}"
    );
    // mierka: JPY groupa nesie scale 0, nikdy tichá 2
    let jpy_group = resp["groups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["currency"] == json!("JPY"))
        .expect("JPY groupa");
    assert_eq!(jpy_group["currency_scale"], json!(0));
    assert_eq!(jpy_group["tx_count"], json!(1));
    // zhoda so zoznamom: súčet riadkov = súčet group (nielen hardcode)
    let (lstatus, list) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(lstatus, StatusCode::OK);
    let list_sum: i64 = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["amount_minor"].as_str().unwrap().parse::<i64>().unwrap())
        .sum();
    let group_sum: i64 = resp["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["sum_amount_minor"].as_str().unwrap().parse::<i64>().unwrap())
        .sum();
    assert_eq!(list_sum, group_sum, "report klame oproti zoznamu");
    assert_eq!(resp["truncated"], json!(false));
    assert_eq!(resp["limit"], json!(200));
}

/// **Metriky s doslovnými hodnotami:** min/max/count/sum nad kategóriou.
#[tokio::test]
async fn wi66_builder_metriky_doslovne_hodnoty() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi66-metriky").await;
    let acc = account(&app, &book_id, &token, "EUR", "EUR").await;
    let food = category(&app, &book_id, &token, "Jedlo").await;
    // 12.34 EUR = 1234, 5.00 = 500, -3.00 = -300
    txn(&app, &book_id, &token, &acc, "2026-03-01", "12.34", Some(&food), "x").await;
    txn(&app, &book_id, &token, &acc, "2026-03-02", "5.00", Some(&food), "y").await;
    txn(&app, &book_id, &token, &acc, "2026-03-03", "-3.00", Some(&food), "z").await;

    let resp = build_ok(
        &app,
        &book_id,
        &token,
        "?group_by=category&metrics=sum_amount,count,min_amount,max_amount",
    )
    .await;
    assert_eq!(
        resp["metrics"],
        json!(["sum_amount_minor", "tx_count", "min_amount_minor", "max_amount_minor"])
    );
    let g = &resp["groups"].as_array().unwrap()[0];
    assert_eq!(g["key"], json!(food));
    assert_eq!(g["sum_amount_minor"], json!("1434"));
    assert_eq!(g["tx_count"], json!(3));
    assert_eq!(g["min_amount_minor"], json!("-300"));
    assert_eq!(g["max_amount_minor"], json!("1234"));
    // peniaze reťazcom, count číslom (D-68)
    assert!(g["min_amount_minor"].is_string());
    assert!(g["tx_count"].is_number());
}

/// **Zoradenie podľa metriky:** `-sum_amount` klesajúco; kľúč je viazaný
/// tie-break, takže poradie je úplne deterministické aj pri rovnakých
/// sumách. NULL kľúč patrí naposledy pri **kľúčovom** zoradení (pri
/// metrovom oň rozhoduje hodnota metriky, nie nullabilita).
#[tokio::test]
async fn wi66_builder_order_by_metrika_deterministicky_tiebreak() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi66-order").await;
    let acc = account(&app, &book_id, &token, "EUR", "EUR").await;
    let big = category(&app, &book_id, &token, "Velke").await;
    let small = category(&app, &book_id, &token, "Male").await;
    txn(&app, &book_id, &token, &acc, "2026-04-01", "500.00", Some(&big), "B").await;
    txn(&app, &book_id, &token, &acc, "2026-04-02", "10.00", Some(&small), "S").await;
    txn(&app, &book_id, &token, &acc, "2026-04-03", "50.00", None, "bez kat").await;

    let resp = build_ok(&app, &book_id, &token, "?group_by=category&order_by=-sum_amount").await;
    let keys: Vec<Value> = resp["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["key"].clone())
        .collect();
    assert_eq!(keys, vec![json!(big), json!(null), json!(small)], "poradie: {keys:?}");
    // echo order_by vrátane smeru
    assert_eq!(resp["order_by"], json!(["-sum_amount"]));
}

/// **Uzavreté bloky (MF-6/D-64):** neznámy token a duplicita majú kód.
#[tokio::test]
async fn wi66_builder_zname_tokenu_maju_kod() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi66-kody").await;

    let (status, resp) = build(&app, &book_id, &token, "?group_by=dennne").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(resp["code"], json!("bad_group_by"), "{resp}");

    // viac rozmerov naraz = zamietnuté (brána výkonu, nie paralelný svet)
    let (status, resp) = build(&app, &book_id, &token, "?group_by=month,category").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(resp["code"], json!("bad_group_by"), "{resp}");

    // chýbajúci rozmer: report bez rozmeru neexistuje
    let (status, resp) = build(&app, &book_id, &token, "").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(resp["code"], json!("bad_group_by"), "{resp}");

    let (status, resp) = build(
        &app,
        &book_id,
        &token,
        "?group_by=month&metrics=avg_amount",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(resp["code"], json!("bad_metric"), "{resp}");

    let (status, resp) = build(
        &app,
        &book_id,
        &token,
        "?group_by=month&metrics=count,count",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(resp["code"], json!("bad_metric"), "duplicita metriky: {resp}");

    let (status, resp) = build(
        &app,
        &book_id,
        &token,
        "?group_by=month&order_by=amount",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(resp["code"], json!("bad_order_by"), "{resp}");

    let (status, resp) = build(
        &app,
        &book_id,
        &token,
        "?group_by=month&order_by=key,-key",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(resp["code"], json!("bad_order_by"), "duplicita kľúča: {resp}");

    // **WI 221 (N1 z review #2658):** `order_by` na známej metrike, ktorú
    // volajúci **nevolil** v `metrics` — pred fixom SQLite zlyhal na
    // `prepare` (`no such column: sum_amount_minor`) → 500 so surovou
    // správou bez kódu. Správne: 400 `bad_order_by` (chyba dopytu).
    let (status, resp) = build(
        &app,
        &book_id,
        &token,
        "?group_by=month&metrics=count&order_by=sum_amount",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(resp["code"], json!("bad_order_by"), "metrika mimo metrics: {resp}");

    // aditívna kontrola, že fix neprezradil platnú kombináciu: zoradenie
    // po metrike, ktorá v `metrics` JE, musí byť 200
    let resp = build_ok(
        &app,
        &book_id,
        &token,
        "?group_by=month&metrics=count&order_by=-count",
    )
    .await;
    assert_eq!(resp["order_by"], json!(["-count"]));

    let (status, resp) = build(&app, &book_id, &token, "?group_by=month&limit=abc").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(resp["code"], json!("invalid_limit"), "{resp}");
}

/// **D-09:** kôš sa do agregácie nedostane, `include_trashed=1` ho vráti.
#[tokio::test]
async fn wi66_builder_kos_nehrany_a_vrateny() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi66-kos").await;
    let acc = account(&app, &book_id, &token, "EUR", "EUR").await;
    let keep = txn(&app, &book_id, &token, &acc, "2026-05-01", "100.00", None, "k").await;
    let gone = txn(&app, &book_id, &token, &acc, "2026-05-02", "55.00", None, "g").await;
    trash_txn(&app, &book_id, &token, &gone).await;

    let resp = build_ok(&app, &book_id, &token, "?group_by=month").await;
    assert_eq!(resp["groups"].as_array().unwrap().len(), 1);
    assert_eq!(resp["groups"][0]["sum_amount_minor"], json!("10000"));
    assert_eq!(resp["groups"][0]["tx_count"], json!(1));

    let resp2 = build_ok(&app, &book_id, &token, "?group_by=month&include_trashed=1").await;
    assert_eq!(resp2["groups"][0]["sum_amount_minor"], json!("15500"));
    assert_eq!(resp2["groups"][0]["tx_count"], json!(2));
    // obidve položky stále existujú (soft delete, D-09: nikdy hard delete)
    let _ = keep;
    let (status, _) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions/{gone}?include_trashed=1"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "položka v koši musí existovať");
}

/// **Rozmery `year` a `payee`** (aditívne obohatenie uzavretej tabuľky):
/// rok groupuje `YYYY`, príjemca má NULL groupu („bez príjemcu“).
#[tokio::test]
async fn wi66_builder_rozmery_year_a_payee() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi66-rozmery").await;
    let acc = account(&app, &book_id, &token, "EUR", "EUR").await;
    let alza = payee(&app, &book_id, &token, "Alza").await;
    txn_full(&app, &book_id, &token, &acc, "2025-06-01", "10.00", None, Some(&alza), "2025").await;
    txn_full(&app, &book_id, &token, &acc, "2026-06-01", "20.00", None, Some(&alza), "2026").await;
    txn(&app, &book_id, &token, &acc, "2026-07-01", "30.00", None, "bez payee").await;

    let resp = build_ok(&app, &book_id, &token, "?group_by=year").await;
    let pairs = group_amount(&resp, "sum_amount_minor");
    assert_eq!(
        pairs,
        vec![
            (json!("2025"), "1000".to_string()),
            (json!("2026"), "5000".to_string()),
        ],
        "year groupy: {pairs:?}"
    );

    let resp = build_ok(&app, &book_id, &token, "?group_by=payee").await;
    let pairs = group_amount(&resp, "sum_amount_minor");
    // NULL groupa („bez príjemcu“) je viditeľná a ide naposledy
    assert_eq!(
        pairs,
        vec![
            (json!(alza), "3000".to_string()),
            (json!(null), "3000".to_string()),
        ],
        "payee groupy: {pairs:?}"
    );
}

/// **Strop a `truncated`:** `limit` sa prerezáva na 200; pri orezaní
/// odpoved povie, že súčet group NIE JE súčtom množiny.
#[tokio::test]
async fn wi66_builder_strop_limit_a_truncated() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi66-strop").await;
    let acc = account(&app, &book_id, &token, "EUR", "EUR").await;
    txn(&app, &book_id, &token, &acc, "2026-01-01", "1.00", None, "jan").await;
    txn(&app, &book_id, &token, &acc, "2026-02-01", "2.00", None, "feb").await;

    let resp = build_ok(&app, &book_id, &token, "?group_by=month&limit=1").await;
    assert_eq!(resp["limit"], json!(1));
    assert_eq!(resp["count"], json!(1));
    assert_eq!(resp["truncated"], json!(true));
    assert_eq!(resp["groups"].as_array().unwrap().len(), 1);
    // prerezanie mimo rozsah: 999 → 200 (rovnaké pravidlo ako limit zoznamu)
    let resp = build_ok(&app, &book_id, &token, "?group_by=month&limit=999").await;
    assert_eq!(resp["limit"], json!(200));
    assert_eq!(resp["truncated"], json!(false));
}

/// **Skutočné orezanie stropu (200):** 201 group > strop → `truncated:
/// true`, `count: 200` a súčet group **nie je** súčtom množiny — presne
/// túto neslúčiteľnosť meral WI 65; builder dedí ten istý strop.
#[tokio::test]
async fn wi66_builder_strop_201_group_truncated() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi66-strop201").await;
    let acc = account(&app, &book_id, &token, "EUR", "EUR").await;
    // 201 mesiacov = 201 groupa > strop 200 (rovnaká technika ako WI 65)
    let mut dates: Vec<String> = Vec::new();
    for y in 2000..=2016 {
        for m in 1..=12 {
            dates.push(format!("{y:04}-{m:02}-15"));
        }
    }
    dates.truncate(201);
    for d in &dates {
        txn(&app, &book_id, &token, &acc, d, "1.00", None, "mesac").await;
    }

    let resp = build_ok(&app, &book_id, &token, "?group_by=month").await;
    assert_eq!(resp["limit"], json!(200), "strop je súčasť odpovede: {resp}");
    assert_eq!(resp["count"], json!(200), "strop orezal: {resp}");
    assert_eq!(resp["truncated"], json!(true), "truncated musí byť true: {resp}");
    // súčet orezaných group (200 × 100) NIE JE súčet množiny (201 × 100)
    let group_sum: i64 = resp["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["sum_amount_minor"].as_str().unwrap().parse::<i64>().unwrap())
        .sum();
    assert_eq!(group_sum, 200 * 100, "orezaný súčet: {group_sum}");
}

/// **Predikáty zdieľané s reportom:** filter mesiaca (`from`/`to`) a
/// `account_id` menia agregáciu presne; zlý filter má ten istý kód ako
/// report (`bad_date_filter`, `inverted_date_range`).
#[tokio::test]
async fn wi66_builder_predikaty_zhoda_kodov_s_reportom() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi66-pred").await;
    let acc = account(&app, &book_id, &token, "EUR", "EUR").await;
    txn(&app, &book_id, &token, &acc, "2026-01-01", "10.00", None, "jan").await;
    txn(&app, &book_id, &token, &acc, "2026-02-01", "20.00", None, "feb").await;

    let resp = build_ok(
        &app,
        &book_id,
        &token,
        "?group_by=month&from=2026-02-01&to=2026-02-28",
    )
    .await;
    assert_eq!(resp["groups"].as_array().unwrap().len(), 1);
    assert_eq!(resp["groups"][0]["key"], json!("2026-02"));
    assert_eq!(resp["groups"][0]["sum_amount_minor"], json!("2000"));

    let (status, resp) = build(&app, &book_id, &token, "?group_by=month&from=26-02-01").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(resp["code"], json!("bad_date_filter"), "{resp}");

    let (status, resp) = build(
        &app,
        &book_id,
        &token,
        "?group_by=month&from=2026-03-01&to=2026-01-01",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(resp["code"], json!("inverted_date_range"), "{resp}");

    let (status, resp) = build(
        &app,
        &book_id,
        &token,
        "?group_by=month&category_id=neexistuje",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(resp["code"], json!("category_not_found"), "{resp}");
}

/// **Brána identity:** routa je pod `module_auth` (výchozí
/// `Authenticated`, lebo `REST_RIGHTS` ju ešte neobsahuje — dopĺňa M2),
/// takže bez tokena je 401 `auth_required`, nie priechod k handleru.
/// Test stráži, že nová routa **nemôže obísť** vrstvu auth.
#[tokio::test]
async fn wi66_builder_bez_tokena_je_401_auth_required() {
    let shared = store();
    let app = router_with(shared.clone());
    let (status, resp) = call(
        &app,
        Method::GET,
        "/m/finance/books/akebook/transactions/report/build?group_by=month",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{resp}");
    assert_eq!(resp["code"], json!("auth_required"), "{resp}");
}

// --- brána výkonu: plán SQL z `builder_sql` (WI 184 puto) -------------------

fn q_plan(shared: &SharedStore, sql: &str) -> String {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let mut stmt = s
        .read_conn()
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .unwrap_or_else(|e| panic!("prepare: {e}"));
    let book = String::new();
    let account = String::new();
    let trashed_i: i64 = 0;
    let fetch: i64 = 201;
    let bound: Vec<&dyn rusqlite::ToSql> = vec![&book, &account, &trashed_i, &fetch];
    let lines: Vec<String> = stmt
        .query_map(bound.as_slice(), |r| r.get::<_, String>(3))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    for l in &lines {
        println!("WI66-PLAN {l}");
    }
    lines.join(" | ")
}

/// Builder mieri **rovnakú bránu výkonu** ako reporty: SQL berieme z
/// `builder_sql` — tej istej, čo púšťa handler — a plán nesmie obsahovať
/// triedu chyby, ktorú meral WI 65 rezu 3: dopĺňanie riadkov z tabuľky.
/// Mesiac ide cez kryjúci `fin_tx_cover`, kategória cez `fin_tx_cat`.
#[test]
fn wi66_builder_plan_pouziva_kryuce_indexy() {
    let shared = store();
    let _app = router_with(shared.clone()); // viaže modulové migrácie (fin_* tabuľky)

    let metrics: Vec<(&'static str, &'static str)> = ["sum_amount", "count"]
        .into_iter()
        .filter_map(report_metric)
        .map(|(e, a, _)| (e, a))
        .collect();

    // mesiac: (book_id, account_id, date, amount, trashed_on, status) kryje
    // všetky stĺpce, ktoré agregácia potrebuje z `t` — plán musí ísť po
    // kryjúcom indexe, nie po `fin_tx_list` s dopĺňaním riadkov (choroba
    // pred V14, meraná WI 65 rezu 3)
    let (m_expr, _) = report_dim("month").expect("month");
    let sql_month = builder_sql(m_expr, &metrics, "gk ASC, a.currency ASC, a.currency_scale ASC", "", 4);
    let plan = q_plan(&shared, &sql_month);
    assert!(
        plan.contains("fin_tx_cover"),
        "mesiac musí ísť cez kryjúci fin_tx_cover: {plan}"
    );
    assert!(
        !plan.contains("SCAN t"),
        "plán nesmie obsahovať plný scan transakcií: {plan}"
    );

    // kategória: kryjúci index z migrácie V14 (rovnaké meranie ako WI 184)
    let (c_expr, _) = report_dim("category").expect("category");
    let sql_cat = builder_sql(
        c_expr,
        &metrics,
        "(gk IS NULL) ASC, gk ASC, a.currency ASC, a.currency_scale ASC",
        "",
        4,
    );
    let plan = q_plan(&shared, &sql_cat);
    assert!(
        plan.contains("fin_tx_cat"),
        "kategória musí ísť cez kryjúci fin_tx_cat (V14): {plan}"
    );
    assert!(
        !plan.contains("SCAN t"),
        "plán nesmie obsahovať plný scan transakcií: {plan}"
    );
}

// --- zmluvy (D-81/D-69): fixtúru generuje test, nie ruka ---------------------

fn contracts_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/finance")
}

/// Vzor `write_or_compare` z `finance_f18d_rest.rs`: fixtúru generuje test
/// z živého handlera (`UPDATE_CONTRACTS=1`), bez neho porovnáva.
fn write_or_compare(name: &str, got: &Value) {
    let path = contracts_dir().join(name);
    let want = serde_json::to_string_pretty(got).expect("pretty json") + "\n";
    if std::env::var("UPDATE_CONTRACTS").is_ok() {
        std::fs::write(&path, &want).expect("zapis fixture");
        return;
    }
    let old = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("chýba kontraktový fixture {} — spusti UPDATE_CONTRACTS=1", path.display()));
    assert_eq!(old, want, "kontrakt {} sa líši od fixtureu (ak je zmena zámer, prepíš fixtures a zosynchronizuj FE kópiu, D-81)", name);
}

/// **WI 430 (D-35/D-37):** normalizácia valued fixtúry — každé id, ktoré sa
/// v odpovedi objaví, musí mať alias, inak je fixtura nedeterministická
/// (drift job by červenal bez zmeny kontraktu). Presný vzor
/// `finance_f18c_accounts.rs`.
fn normalize_json(v: &Value, ids: &[(&str, &str)]) -> Value {
    let s = serde_json::to_string_pretty(v).expect("serializacia");
    let mut s = s;
    for (real, alias) in ids {
        s = s.replace(real, alias);
    }
    serde_json::from_str(&s).expect("normalizovany json je platny")
}

/// **Zmluva buildera (D-81):** skutočnú odpoveď generuje test —
/// `report_builder.json` (**WI 430: valued formát** — hodnoty aj typy,
/// `sum_amount_minor` ako reťazec podľa D-35; name-only zoznam kľúčov
/// by typ peňazí netvrdil) a `error_bad_metric.json` (chybová obálka
/// uzavretého bloku).
#[tokio::test]
async fn wi66_zmluva_buildera_d81() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi66-zmluva").await;
    let acc = account(&app, &book_id, &token, "EUR", "EUR").await;
    txn(&app, &book_id, &token, &acc, "2026-01-01", "10.00", None, "z").await;

    let resp = build_ok(&app, &book_id, &token, "?group_by=month").await;
    // **WI 430 (D-35/D-37): valued fixtúra** — generované id (kniha, účet)
    // aliasujeme; agregačné hodnoty groupy (`key` mesiaca, `sum_amount_minor`
    // reťazec, `tx_count`) sú deterministické a fixtúra ich pinuje v reálnej
    // hodnote. Ak by id v odpovedi nebolo, náhrada je no-op a fixtura ostáva
    // deterministická.
    let ids: &[(&str, &str)] = &[
        (book_id.as_str(), "<book_id>"),
        (acc.as_str(), "<account_id>"),
    ];
    write_or_compare("report_builder.json", &normalize_json(&resp, ids));

    let (status, err) = build(&app, &book_id, &token, "?group_by=month&metrics=avg_amount").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    write_or_compare("error_bad_metric.json", &err);
}

// ---------------------------------------------------------------------------
// WI 469 bod 1 (rozhodnutie riaditeľa #5421): builder vylúči nohu prevodu
// ---------------------------------------------------------------------------
//
// Builder zdieľa s reportom **tú istú** množinu aj predikáty — a od WI 469
// aj **tú istú vylučovaciu nohu**: `builder_sql` dostáva
// `transfer_link::EXCLUDE_LIVE_TRANSFER_LEGS` (D-37: jedna definícia, žiadna
// kópia textu). Bez tohto fragmentu by builder počítal príjem/výdavok inak
// ako dashboard, agregáciu kategórie aj rebríček — štyria volajúci predikátu
// by sa rozšli.
//
// Fixtúra je tá istá ako v `finance_wi65_report.rs`: pár z QIF importu
// (`txn_create` + `transfer_link`), kategória len na **zápornej zdrojovej**
// nohe — produkčný `.mmb` import (`mmex_import.rs`: `category_id` na
// zdrojovej, `Null` na cieľovej). Metriky `min_amount`/`max_amount` sú tu
// preto, aby peniaze hryzli aj na okrajoch groupy, nie len na súčte.

// --- stráže fixtúry (rovnaké ako finance_wi65_report.rs) -------------------

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, p, |r| r.get(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
}

fn q_text(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> Option<String> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    match s
        .read_conn()
        .query_row(sql, p, |r| r.get::<_, Option<String>>(0))
    {
        Ok(v) => v,
        Err(rusqlite::Error::QueryReturnedNoRows) => None,
        Err(e) => panic!("dotaz {sql}: {e}"),
    }
}

fn q_txid(shared: &SharedStore, book_id: &str, amount: i64) -> String {
    q_text(
        shared,
        "SELECT tx_id FROM fin_transaction WHERE book_id = ?1 AND amount = ?2",
        &[&book_id.to_string(), &amount],
    )
    .unwrap_or_else(|| panic!("noha {amount} v knihe {book_id} neexistuje"))
}

fn assert_live_link(shared: &SharedStore, book_id: &str, tx: &str) {
    assert_eq!(
        q_i64(
            shared,
            "SELECT COUNT(*) FROM fin_transfer_link WHERE book_id = ?1 AND tx_id = ?2 AND trashed_on IS NULL",
            &[&book_id.to_string(), &tx.to_string()],
        ),
        1,
        "noha {tx} MUSÍ mať živú väzbu"
    );
}

async fn qif_transfer_pair(
    app: &axum::Router,
    book_id: &str,
    token: &str,
    account_id: &str,
    amount: &str,
) -> Value {
    let qif = format!("!Type:Bank\nD02/02/2026\nT{amount}\nL[Termínovaný]\n^\n");
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(token),
        Some(json!({"file": to_hex_local(qif.as_bytes()), "account_id": account_id})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "QIF commit: {body}");
    body
}

/// `(kľúč groupy, sum_amount_minor, tx_count, min_amount_minor, max_amount_minor)`
/// — merané čísla pre stopu testu.
fn builder_rows(resp: &Value) -> Vec<(String, String, i64, String, String)> {
    resp["groups"]
        .as_array()
        .expect("groups je pole")
        .iter()
        .map(|g| {
            (
                g["key"].as_str().unwrap_or("<null>").to_string(),
                g["sum_amount_minor"].as_str().unwrap_or("?").to_string(),
                g["tx_count"].as_i64().unwrap_or(-1),
                g["min_amount_minor"].as_str().unwrap_or("?").to_string(),
                g["max_amount_minor"].as_str().unwrap_or("?").to_string(),
            )
        })
        .collect()
}

const WI469_METRIKY: &str = "&metrics=sum_amount,count,min_amount,max_amount";

/// **Meraný red proof (WI 469 bod 1, builder):** `…/report/build` sa po
/// importe prevodu s kategorizovanou **zápornou zdrojovou** nohou nesmie
/// zmeniť — žiadna metrika (suma, počet, minimum, maximum). Bez `{nohy}`
/// v `builder_sql`: mesiac `2026-02` získa groupu `sum 0 / count 2 /
/// min −50000 / max 50000` a kategória `Dovoz` `sum −80000 / count 2 /
/// min −50000`.
#[tokio::test]
async fn wi469_builder_vyluci_kategorizovanu_nohu_importneho_paru() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, token) = book(&app, &shared, "wi469-build-par").await;
    let a = account(&app, &b, &token, "Účet A", "EUR").await;
    let _term = account(&app, &b, &token, "Termínovaný", "EUR").await;
    let dovoz = category(&app, &b, &token, "Dovoz").await;
    txn(&app, &b, &token, &a, "2026-03-01", "-300.00", Some(&dovoz), "dovoz").await;

    let base_month = build_ok(&app, &b, &token, &format!("?group_by=month{WI469_METRIKY}")).await;
    let base_cat = build_ok(&app, &b, &token, &format!("?group_by=category{WI469_METRIKY}")).await;
    println!("WI469-BASE-BUILD month={:?} category={:?}", builder_rows(&base_month), builder_rows(&base_cat));
    assert_eq!(
        builder_rows(&base_month),
        vec![("2026-03".into(), "-30000".into(), 1, "-30000".into(), "-30000".into())],
        "základ mesiaca"
    );

    let pair = qif_transfer_pair(&app, &b, &token, &a, "-500.00").await;
    assert_eq!(pair["per_table"]["fin_transfer_link"], json!(2), "väzba oboch nôh: {pair}");
    let neg = q_txid(&shared, &b, -50000);
    let pos = q_txid(&shared, &b, 50000);
    assert_live_link(&shared, &b, &neg);
    assert_live_link(&shared, &b, &pos);
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{b}/transactions/{neg}"),
        Some(&token),
        Some(json!({"category_id": dovoz})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "kategória na nohe {neg}: {resp}");
    assert_eq!(
        q_text(&shared, "SELECT category_id FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2", &[&b, &neg]).as_deref(),
        Some(dovoz.as_str()),
        "stráž: zdrojová noha {neg} MUSÍ mať kategóriu"
    );
    assert_eq!(
        q_text(&shared, "SELECT category_id FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2", &[&b, &pos]).as_deref(),
        None,
        "stráž: cieľová noha {pos} NESMIE mať kategóriu (zrkadlí .mmb import)"
    );

    let after_month = build_ok(&app, &b, &token, &format!("?group_by=month{WI469_METRIKY}")).await;
    let after_cat = build_ok(&app, &b, &token, &format!("?group_by=category{WI469_METRIKY}")).await;
    println!("WI469-AFTER-BUILD month={:?} category={:?}", builder_rows(&after_month), builder_rows(&after_cat));
    assert_eq!(after_month, base_month, "builder mesiaca sa nesmie zmeniť: {after_month}");
    assert_eq!(after_cat, base_cat, "builder kategórie sa nesmie zmeniť: {after_cat}");
    assert_eq!(
        builder_rows(&after_cat),
        vec![(dovoz.clone(), "-30000".into(), 1, "-30000".into(), "-30000".into())],
        "kategorizovaná noha prevodu nesmie zmeniť metriky kategórie: {after_cat}"
    );

    // podmienka 2 (hranica): builder vie filter `account_id`, ale nie je to
    // register — agregát príjmov/výdavkov jedného účtu vylučuje nohy tiež.
    let acc_month = build_ok(&app, &b, &token, &format!("?group_by=month&account_id={a}{WI469_METRIKY}")).await;
    println!("WI469-AFTER-BUILD-UCET month={:?}", builder_rows(&acc_month));
    assert_eq!(acc_month, base_month, "builder jedného účtu nesmie započítať nohu prevodu: {acc_month}");
}

/// **Negatívna kontrola po koši partnera (WI 469 + WI 441):** v merged stave
/// (vetva `wi441-rez3-atomic`) je kôš jednej nohy košom celého páru, preto sa
/// kategorizovaná noha nesmie objaviť ani v builderi. Na tejto vetve je test
/// ČERVENÝ zámerne — bez 441 žije noha s mŕtvou väzbou a bez predikátu ju
/// builder započíta (fantóm −500 €). Green nad merge, overené v worktree.
#[tokio::test]
async fn wi469_builder_kos_partnerovej_nohe_nesmie_vratit_nohu_do_buildu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, token) = book(&app, &shared, "wi469-build-kos").await;
    let a = account(&app, &b, &token, "Účet A", "EUR").await;
    let _term = account(&app, &b, &token, "Termínovaný", "EUR").await;
    let dovoz = category(&app, &b, &token, "Dovoz").await;
    txn(&app, &b, &token, &a, "2026-03-01", "-300.00", Some(&dovoz), "dovoz").await;

    let base_cat = build_ok(&app, &b, &token, &format!("?group_by=category{WI469_METRIKY}")).await;
    assert_eq!(builder_rows(&base_cat), vec![(dovoz.clone(), "-30000".into(), 1, "-30000".into(), "-30000".into())], "základ");

    let pair = qif_transfer_pair(&app, &b, &token, &a, "-500.00").await;
    assert_eq!(pair["per_table"]["fin_transfer_link"], json!(2), "väzba oboch nôh: {pair}");
    let neg = q_txid(&shared, &b, -50000);
    let pos = q_txid(&shared, &b, 50000);
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{b}/transactions/{neg}"),
        Some(&token),
        Some(json!({"category_id": dovoz})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "kategória na nohe {neg}: {resp}");
    assert_eq!(
        build_ok(&app, &b, &token, &format!("?group_by=category{WI469_METRIKY}")).await,
        base_cat,
        "živá väzba: noha nie je v builderi"
    );

    trash_txn(&app, &b, &token, &pos).await;
    let po_kosi = build_ok(&app, &b, &token, &format!("?group_by=category{WI469_METRIKY}")).await;
    println!(
        "WI469-PO-KOSI-BUILD category={:?} neg_trashed={:?} pos_trashed={:?} neg_zive_vazby={}",
        builder_rows(&po_kosi),
        q_text(&shared, "SELECT trashed_on FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2", &[&b, &neg]),
        q_text(&shared, "SELECT trashed_on FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2", &[&b, &pos]),
        q_i64(&shared, "SELECT COUNT(*) FROM fin_transfer_link WHERE book_id = ?1 AND tx_id = ?2 AND trashed_on IS NULL", &[&b, &neg]),
    );
    assert_eq!(
        builder_rows(&po_kosi),
        vec![(dovoz.clone(), "-30000".into(), 1, "-30000".into(), "-30000".into())],
        "po koši partnerovej nohy sa kategorizovaná noha NESMIE objaviť v builderi: {po_kosi}"
    );
    assert_eq!(po_kosi, base_cat, "builder po koši páru sa nesmie zmeniť: {po_kosi}");
}
