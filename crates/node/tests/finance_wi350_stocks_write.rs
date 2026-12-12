#![cfg(feature = "module-finance")]
//! **WI 350 (F18l MR b, zápis):** päť POST routy nad investičnými tabuľami —
//! `POST …/stocks` (`stock_create`), `POST …/stocks/{s}/close`
//! (`stock_close`), `POST …/stocks/{s}/reopen` (`stock_reopen`),
//! `POST …/stocks/{s}/trades` (`trade_buy`/`trade_sell`/dividend),
//! `POST …/stocks/{s}/prices` (`price_set`).
//!
//! # Prečo samostatný súbor a nie rozšírenie `finance_wi350_stocks_read.rs`
//! Read test **nesmie** sem: jeho fixtúry sú generované zo seba a karta
//! žiada, aby čítanie ostalo nedotknuté (9/0). Druhý dôvod je technický —
//! read test si zakladá dáta **cez opy** (`submit` → `gate_op` → `apply_op`),
//! lebo write dvere v tom čase neexistovali; write test ich zakladá **cez
//! HTTP**, teda inou výstrojou a inými menami účtov (každá kniha má vlastné
//! UUID). Zmiešaním jedného súboru by sa fixtúry čítania začali aliasovať
//! hodnotami zo zápisu. Trebí to aj CI: job `contracts` púšťa each súbor
//! samostatným filtrom (`-- wi350r_`, `-- wi350w_`).
//!
//! # Čo karta žiada meriať (a tu sa meria)
//! - **každý kód aspoň raz:** 409 `price_exists` (kľúč `(stock_id, date)`),
//!   409 `expected_version` (zlá verzia pri `close`), 404
//!   `stock_not_found` (na všetkých štyroch dverách s `{s}`), 404
//!   `book_not_found` (nečlen), 403 `not_manager` (**každý** z siedmich
//!   investičných write opov pre rolu, ktorá nie je Vlastník/Správca —
//!   rozhodnutie riaditeľa pre WI 350, #5037, MR 130!250; `not_member`
//!   tu už nevzniká), 400
//!   `expected_version_required`, 400 `trade_type`, 422 tvarové;
//! - **`expected_version`:** pri `close`/`reopen` **povinný** (400 bez neho,
//!   409 pri konflikte), pri `buy` **nesmie byť potrebný** (201 bez neho) a
//!   jeho poslanie je 422 `unknown_field`;
//! - **roly:** všetkých sedem write opov (`stock_create`, `stock_close`,
//!   `stock_reopen`, `trade_buy`, `trade_sell`, `trade_cash`, `price_set`)
//!   zapisuje len Vlastník/Správca; Účtovník, Člen aj Čitateľ dostanú 403
//!   `not_manager` — **jeden riadok matice** (rozhodnutie riaditeľa pre
//!   WI 350, #5037, MR 130!250). Pôvodné rozdelenie (zápisy do účtu aj pre
//!   Účtovníka/Člena s kódom `not_member`, matica #4768) #5037 zrušilo;
//!   platí už len pre bežné transakcie, nie pre investície. Čítacie routy
//!   ostávajú pre ľubovoľnú rolu člena. REST kód sa **rovná WS kódu**
//!   (`wi350w_not_manager_na_reste_sa_rovná_ws` meria `gate_op` priamo);
//! - **D-68/D-64 na vstupe:** minor sumy sú reťazce (JSON číslo je 422) a
//!   chýbajúca povinná suma **nemá tichú výchoziu** (doména ju odmietne);
//! - **id menuje uzol:** `stock_id`/`trade_id`/`lot_id` sú v `ack`, klient
//!   ich neposiela.
//!
//! # Pozor na bázu (prečo je časť očakávaní červených)
//! Roľové očakávania tu sú písané pre bránu **po** zlúčení **MR 130!250**
//! (`role-allows-invest-manager`, WI 432, rozhodnutie #5037). Báza tejto
//! vetvy (`origin/main` = 77e35d76a) zmenu `role_allows` ešte **neobsahuje**
//! — na nej `trade_*`/`price_set` Účtovníkovi aj Členovi prechádzajú a
//! Čitateľ dostáva `not_member`. Testy `wi350w_matica_siedmi_write_opov_*`
//! a `wi350w_účtovník_ani_člen_*` preto musia byť na tejto báze **červené**:
//! červená je očakávaný stav, nie chyba testu. (Bránu `role_allows` ani
//! výber kódu v `investments.rs` tento MR **nemění** — to je obsah 130!250.)
//!
//! Kontraktové fixtúry (D-69) generuje `wi350w_fixtury_stocks_write_d69` z
//! živého handlera (`UPDATE_CONTRACTS=1` prepisuje, bez neho porovnáva bajt
//! od bajtu); je vymenovaný v jobe `contracts` v `.gitlab-ci.yml`.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::modules::ModuleLimits;
use myhsn_core::record::{to_hex, RecordHash};
use node::api::SharedStore;
use node::modules::finance;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (vzor `finance_wi350_stocks_read.rs`) -------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi350w-test-media")),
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
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    let json: Value = if bytes.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(e) => panic!("nie JSON pre {method} {path} (status {status}): {e}"),
        }
    };
    (status, json)
}

/// **Surové** telo: testuje odpovede, ktoré **nie sú** JSON (axum odmietne
/// typ poľa plain-textom 422). `call` by na nich panikol a tváril by sa,
/// že odpoved nebola.
async fn call_raw(
    app: &axum::Router,
    path: &str,
    token: &str,
    body: &str,
) -> (StatusCode, String) {
    let req = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

/// `(book_id, token, owner_hex)` — Vlastník knihy.
async fn book_rest(app: &axum::Router, shared: &SharedStore, name: &str) -> (String, String, String) {
    let seed = seed_for(&format!("book-{name}"));
    let (owner_id, token) = make_session(shared, &format!("owner-{name}"), &[&seed]);
    let (status, resp) = call(
        app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        Some(json!({"name": name, "template": "empty"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha {name}: {resp}");
    (
        resp["book"]["book_id"].as_str().unwrap().to_string(),
        token,
        to_hex(&owner_id),
    )
}

async fn make_account(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    name: &str,
    kind: &str,
    currency: &str,
) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(token),
        Some(json!({"name": name, "type": kind, "currency": currency})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "účet {name}: {body}");
    body["account_id"].as_str().unwrap().to_string()
}

/// Pridá člena a vráti **(token, hex)** — hex potrebuje test, ktorý porovná
/// REST kód s kódom WS brány (`gate_op` berie autora ako hex).
async fn add_member(
    app: &axum::Router,
    shared: &SharedStore,
    owner_token: &str,
    book_id: &str,
    username: &str,
    role: &str,
) -> (String, String) {
    let seed = seed_for(&format!("member-{book_id}-{username}"));
    let (id, token) = make_session(shared, username, &[&seed]);
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(owner_token),
        Some(json!({"account": username, "role": role})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "člen {username}: {resp}");
    (token, to_hex(&id))
}

// --- fixná výstroj ----------------------------------------------------------

/// Neexistujúca akcia (fixné UUID → 404 bez toho, aby test niečo malko).
const FAKE_STOCK: &str = "00000000-0000-4000-8000-0000000000ee";

/// Kniha + investičný účet + **akcia vytvorená RESTom** (id generuje uzol).
/// Vráti `(book_id, token, owner_hex, account_id, stock_id)`.
async fn book_with_stock(
    app: &axum::Router,
    shared: &SharedStore,
    name: &str,
) -> (String, String, String, String, String) {
    let (book_id, token, owner_hex) = book_rest(app, shared, name).await;
    let ucet = make_account(app, &token, &book_id, "Brokerka", "investment", "EUR").await;
    let (status, ack) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks"),
        Some(&token),
        Some(json!({
            "name": "ACME Industries",
            "account_id": ucet,
            "symbol": "ACME",
            "opened_on": "2026-01-05",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "akcia {name}: {ack}");
    let stock_id = ack["stock_id"].as_str().expect("ack nesie stock_id").to_string();
    (book_id, token, owner_hex, ucet, stock_id)
}

/// `POST …/stocks/{s}/trades` — skratka, aby testy neopisovali telo.
async fn trade(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    stock_id: &str,
    body: Value,
) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks/{stock_id}/trades"),
        Some(token),
        Some(body),
    )
    .await
}

/// `version` akcie tak, ako ju vidí GET detail — jediná stopa uzavretia.
async fn version_of(app: &axum::Router, token: &str, book_id: &str, stock_id: &str) -> i64 {
    let (status, d) = call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/stocks/{stock_id}"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "detail {stock_id}: {d}");
    d["version"].as_i64().expect("version je číslo")
}

// =============================================================================
// 1) `stock_create` — 201 a `stock_id` v ack (id menuje uzol)
// =============================================================================

#[tokio::test]
async fn wi350w_create_stock_201_a_ack_nesie_stock_id() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _owner, ucet) = {
        let (b, t, o, a, _s) = book_with_stock(&app, &shared, "wi350w-create").await;
        (b, t, o, a)
    };

    // Druhý zápis = druhá akcia: klient **nedostal šancu** menovať id,
    // preto sa `stock_exists` cez tieto dvere vyvolať nedá (hlavička
    // modulu `rest_stocks`) a kolízia nemôže vzniknúť ani náhodou.
    let (status, ack) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks"),
        Some(&token),
        Some(json!({"name": "Porsche AG", "account_id": ucet, "opened_on": "2026-01-06"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "druhá akcia: {ack}");
    let id2 = ack["stock_id"].as_str().unwrap().to_string();
    assert_eq!(id2.len(), 36, "UUID: {ack}");
    assert!(ack["op_id"].is_string(), "ack nesie op_id: {ack}");
    assert!(ack["seq"].is_number(), "ack nesie seq: {ack}");
    assert_eq!(
        ack["record_hash"].as_str().unwrap().len(),
        64,
        "ack nesie record_hash: {ack}"
    );

    let (status, list) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/stocks"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "list: {list}");
    assert_eq!(list["count"], 2, "dve akcie: {list}");
    let porsche = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["stock_id"] == id2.as_str())
        .unwrap_or_else(|| panic!("akcia {id2} nie je v zozname: {list}"));
    assert_eq!(porsche["name"], "Porsche AG", "{porsche}");
    assert_eq!(porsche["version"], 1, "nová akcia je verzie 1: {porsche}");
    assert_eq!(porsche["account_id"], ucet.as_str(), "{porsche}");
}

// =============================================================================
// 2) `trade_buy` — 201 **bez** `expected_version`, `trade_id`+`lot_id` v ack
// =============================================================================

#[tokio::test]
async fn wi350w_buy_201_bez_expected_version_a_v_ack_trade_id_lot_id() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _o, _a, stock) = book_with_stock(&app, &shared, "wi350w-buy").await;

    let (status, ack) = trade(
        &app,
        &token,
        &book_id,
        &stock,
        json!({"trade_type": "buy", "date": "2026-02-01", "units": "100.0", "unit_price": "10.50", "commission_minor": "500"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "nákup: {ack}");
    let trade_id = ack["trade_id"].as_str().expect("trade_id v ack").to_string();
    let lot_id = ack["lot_id"].as_str().expect("lot_id v ack (nákup má LOT)").to_string();

    // Nákup **nepotrebuje** verziu — `fin_trade` `version` nemá (#4840).
    // Karta: "expected_version required only for close/reopen".
    let (status, e) = trade(
        &app,
        &token,
        &book_id,
        &stock,
        json!({"trade_type": "buy", "date": "2026-02-02", "units": "1", "unit_price": "1", "commission_minor": "0", "expected_version": 1}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "verzia pri nákupe: {e}");
    assert_eq!(e["code"], "unknown_field", "klient neposiela kľúč, ktorý nik neporovnáva: {e}");

    // D-68: doména normalizuje TEXT a čítacie dvere ho vracajú reťazcom.
    let (status, t) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/stocks/{stock}/trades"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "trades: {t}");
    let item = &t["items"][0];
    assert_eq!(item["trade_id"], trade_id.as_str(), "{item}");
    assert_eq!(item["lot_id"], lot_id.as_str(), "{item}");
    assert_eq!(item["trade_type"], "buy", "{item}");
    assert_eq!(item["units"], "100", "normalizovaný TEXT: {item}");
    assert_eq!(item["unit_price"], "10.5", "normalizovaný TEXT: {item}");
    assert_eq!(item["gross_minor"], "105000", "gross počíta doména: {item}");
    assert_eq!(item["commission_minor"], "500", "{item}");
    for k in ["units", "unit_price", "gross_minor", "commission_minor"] {
        assert!(item[k].is_string(), "{k} je reťazec, nie JSON číslo (D-68): {item}");
    }

    let (status, d) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/stocks/{stock}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "detail: {d}");
    assert_eq!(d["units"], "100", "poloha po nákupe: {d}");
}

// =============================================================================
// 3) `trade_sell` a dividend — LOT len pri nákupe, `amount_minor` pri dividende
// =============================================================================

#[tokio::test]
async fn wi350w_sell_a_dividend_201_a_lot_len_nakup() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _o, _a, stock) = book_with_stock(&app, &shared, "wi350w-sell").await;

    let (s, buy) = trade(
        &app,
        &token,
        &book_id,
        &stock,
        json!({"trade_type": "buy", "date": "2026-02-01", "units": "100.0", "unit_price": "10.50", "commission_minor": "500"}),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "nákup: {buy}");

    let (s, sell) = trade(
        &app,
        &token,
        &book_id,
        &stock,
        json!({"trade_type": "sell", "date": "2026-03-01", "units": "40", "unit_price": "12", "commission_minor": "300"}),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "predaj: {sell}");
    assert!(sell["trade_id"].is_string(), "trade_id v ack: {sell}");
    assert!(sell.get("lot_id").is_none(), "predaj LOT nenesie (SELL_KEYS): {sell}");

    // **`trade_dividend` neexistuje** — dividend je `trade_cash` s `effect`,
    // uzol ho menuje z `trade_type` (brána `code_of(data,"effect",…)`).
    let (s, div) = trade(
        &app,
        &token,
        &book_id,
        &stock,
        json!({"trade_type": "dividend", "date": "2026-04-01", "amount_minor": "12345"}),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "dividend: {div}");
    assert!(div["trade_id"].is_string(), "trade_id v ack: {div}");
    assert!(div.get("lot_id").is_none(), "peňažná vetva LOT nenesie: {div}");

    let (status, t) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/stocks/{stock}/trades"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "trades: {t}");
    assert_eq!(t["count"], 3, "nákup + predaj + dividend: {t}");
    let dividend = t["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["trade_type"] == "dividend")
        .unwrap_or_else(|| panic!("dividend nie v obchodoch: {t}"));
    assert_eq!(dividend["amount_minor"], "12345", "minor reťazcom (D-68): {dividend}");
    assert!(dividend["amount_minor"].is_string(), "{dividend}");
    assert_eq!(dividend["units"], Value::Null, "kusy pri dividende nie sú: {dividend}");
    assert_eq!(dividend["lot_id"], Value::Null, "{dividend}");

    let (status, d) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/stocks/{stock}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "detail: {d}");
    assert_eq!(d["units"], "60", "100 − 40: {d}");
}

// =============================================================================
// 4) `price_set` — 201 a druhý bod rovnakého dňa je 409 `price_exists`
// =============================================================================

#[tokio::test]
async fn wi350w_price_201_a_druhy_bod_409_price_exists() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _o, _a, stock) = book_with_stock(&app, &shared, "wi350w-price").await;

    let telo = json!({"date": "2026-03-01", "price": "12.34", "source": "manual"});
    let (status, ack) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks/{stock}/prices"),
        Some(&token),
        Some(telo.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "cena: {ack}");
    assert!(ack.get("price_id").is_none(), "cenový bod nemá id: {ack}");

    // Kľúč je `(stock_id, date)` — bod sa **neprepisuje** (brána :639).
    let (status, e) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks/{stock}/prices"),
        Some(&token),
        Some(telo),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "druhý bod: {e}");
    assert_eq!(e["code"], "price_exists", "kód kolízie kľúča (D-127): {e}");
    assert_eq!(
        e["error"],
        "price_exists: cena k tomuto datumu uz existuje (bod sa neprepisuje)",
        "veta brány ostáva doslovná (N5): {e}"
    );

    let (status, p) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/stocks/{stock}/prices"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "prices: {p}");
    assert_eq!(p["count"], 1, "odmietnutý bod nevznikol: {p}");
    assert_eq!(p["items"][0]["price"], "12.34", "{p}");
    assert!(p["items"][0]["price"].is_string(), "cena reťazcom (D-35): {p}");
}

// =============================================================================
// 5) `close` — 409 `expected_version` pri zlej verzii, potom 200
// =============================================================================

#[tokio::test]
async fn wi350w_close_409_expected_version_a_potom_200() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _o, _a, stock) = book_with_stock(&app, &shared, "wi350w-close").await;
    assert_eq!(version_of(&app, &token, &book_id, &stock).await, 1);

    let (status, e) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks/{stock}/close"),
        Some(&token),
        Some(json!({"expected_version": 7})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "zlá verzia: {e}");
    assert_eq!(e["code"], "expected_version", "konflikt verzie (D-126): {e}");
    assert!(
        e["error"].as_str().unwrap().contains("riadok je na verzii 1"),
        "obálka povie skutočnú verziu: {e}"
    );
    assert_eq!(
        version_of(&app, &token, &book_id, &stock).await,
        1,
        "odmietnuté uzavretie neposunulo verziu (append+brána v jednom tx, D-35)"
    );

    let (status, ack) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks/{stock}/close"),
        Some(&token),
        Some(json!({"expected_version": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "close: {ack}");
    assert!(ack["op_id"].is_string() && ack["record_hash"].is_string(), "{ack}");
    assert_eq!(version_of(&app, &token, &book_id, &stock).await, 2, "verzia stúpla");
}

// =============================================================================
// 6) `close`/`reopen` bez verzie — 400 `expected_version_required` (N3)
// =============================================================================

#[tokio::test]
async fn wi350w_close_a_reopen_bez_verzie_400_expected_version_required() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _o, _a, stock) = book_with_stock(&app, &shared, "wi350w-noverzie").await;

    for action in ["close", "reopen"] {
        let (status, e) = call(
            &app,
            Method::POST,
            &format!("/m/finance/books/{book_id}/stocks/{stock}/{action}"),
            Some(&token),
            Some(json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{action} bez verzie: {e}");
        assert_eq!(e["code"], "expected_version_required", "{action}: {e}");
        assert!(
            e["error"].as_str().unwrap().contains(action),
            "veta menuje operáciu: {e}"
        );
        assert_eq!(
            version_of(&app, &token, &book_id, &stock).await,
            1,
            "{action} bez verzie nezmazal nič"
        );
    }
}

// =============================================================================
// 7) `reopen` — 200 a verzia stúpa ďalej (uzavretie je len `version`, #4840)
// =============================================================================

#[tokio::test]
async fn wi350w_reopen_200_a_version_stupa() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _o, _a, stock) = book_with_stock(&app, &shared, "wi350w-reopen").await;

    let (s, ack) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks/{stock}/close"),
        Some(&token),
        Some(json!({"expected_version": 1})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "close: {ack}");

    let (s, ack) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks/{stock}/reopen"),
        Some(&token),
        Some(json!({"expected_version": 2})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "reopen: {ack}");
    assert_eq!(version_of(&app, &token, &book_id, &stock).await, 3);

    // Zlá verzia po reopen: zámok platí aj pre otvorenie.
    let (s, e) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks/{stock}/reopen"),
        Some(&token),
        Some(json!({"expected_version": 2})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "reopen so starou verziou: {e}");
    assert_eq!(e["code"], "expected_version", "{e}");
}

// =============================================================================
// 8) Rola: REST kód sa ROVNÁ WS kódu (D-37) — merané na `gate_op`
// =============================================================================

#[tokio::test]
async fn wi350w_not_manager_na_reste_sa_rovná_ws() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner_token, _o, ucet, stock) = book_with_stock(&app, &shared, "wi350w-rola").await;
    let (member_token, member_hex) =
        add_member(&app, &shared, &owner_token, &book_id, "wi350w-member", "member").await;

    // --- REST ---
    let (status, e) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks"),
        Some(&member_token),
        Some(json!({"name": "Len Vlastník", "account_id": ucet, "opened_on": "2026-01-05"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "člen zakladá akciu: {e}");
    assert_eq!(e["code"], "not_manager", "inventúrny záznam spravuje manažér: {e}");

    let (status, e) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks/{stock}/close"),
        Some(&member_token),
        Some(json!({"expected_version": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "člen uzavrie akciu: {e}");
    assert_eq!(e["code"], "not_manager", "{e}");

    // --- WS (tá istá brána, tá istá rola) ---
    let op = json!({
        "op_id": "a1a1a001-0000-4000-8000-000000000001",
        "type": "stock_create",
        "book_id": book_id.clone(),
        "ts": 1_767_225_600,
        "by": member_hex.clone(),
        "data": {"stock_id": "a1a1a001-0000-4000-8000-0000000000aa", "account_id": ucet, "name": "Len Vlastník", "opened_on": "2026-01-05"},
    })
    .to_string();
    let parsed = finance::parse_op(&op).expect("tvar operácie");
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let err = finance::gate_op(s.read_conn(), &parsed, &member_hex, true, &ModuleLimits::default())
        .expect_err("WS musí člena odmietnuť");
    let ws_kod = err.reason.split(':').next().unwrap().to_string();
    drop(s);

    assert_eq!(
        e["code"].as_str().unwrap(),
        ws_kod,
        "REST a WS hlásia rôzne kódy na tej istej role (D-37): REST {e}, WS {}",
        err.reason
    );
}

// =============================================================================
// 9) ROĽOVÁ MATICA — **rozhodnutie riaditeľa pre WI 350** (WI 432, #5037),
//    viazané na **MR 130!250** (`role-allows-invest-manager`):
//    všetkých **sedem** investičných write operáciou — `stock_create`,
//    `stock_close`, `stock_reopen`, `trade_buy`, `trade_sell`, `trade_cash`,
//    `price_set` — smú vykonať len role **`owner`** a **`manager`**.
//    `accountant` aj `member` dostanú 403 s kódom **`not_manager`**
//    (nie `not_member`): riadok je jeden a klient rozlišuje podľa KÓDU,
//    nie podľa textu, preto je jednotný kód správny.
//    Čítacie routy (`GET …/stocks`, `/stocks/{s}`, `/prices`, `/trades`)
//    ostávajú pre ľubovoľnú rolu člena — meria ich
//    `finance_wi350_stocks_read.rs`, nie tento súbor.
//
//    Na báze tohto MR (pred 130!250) je test červený pre `accountant`
//    a `member`: `role_allows` tam `trade_*`/`price_set` ešte povoľuje.
//    To je očakávaný stav — opravou nie je zmena brány tu, ale zlúčenie
//    130!250.
// =============================================================================

/// Strojový kód z chybovej obálky; pri 2xx v obálke kód nie je → "".
fn kod(v: &Value) -> String {
    v["code"].as_str().unwrap_or("").to_string()
}

/// **Sedem** write operáciou za jednu rolu, v poradí, ktoré menuje
/// rozhodnutie. Vrátí `[(op, status, kod)]`. Tela sú platné (verziu
/// `close`/`reopen` čítame z GET detailu), takže jediný dôvod odmietnutia
/// je **rola** — 403 sa nesmie zamieňať s 409 alebo 422.
///
/// `cudzia_akcia` je akcia Vlastníka: rola, ktorej `stock_create` neprešiel,
/// nad ňou meria zvyšných šesť dverí (vlastnú akciu nemá).
async fn sedem_write_opov(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    ucet: &str,
    cudzia_akcia: &str,
) -> Vec<(&'static str, StatusCode, String)> {
    let mut vysledky: Vec<(&'static str, StatusCode, String)> = Vec::new();

    // 1) `stock_create` — POST …/stocks
    let (s, ack) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks"),
        Some(token),
        Some(json!({"name": "Matica ACME", "account_id": ucet, "symbol": "MAT", "opened_on": "2026-01-05"})),
    )
    .await;
    vysledky.push(("stock_create", s, kod(&ack)));
    let stock = ack["stock_id"].as_str().unwrap_or(cudzia_akcia).to_string();

    // 2) `trade_buy` — POST …/trades, `trade_type: buy`
    let (s, e) = trade(
        app,
        token,
        book_id,
        &stock,
        json!({"trade_type": "buy", "date": "2026-02-01", "units": "100.0", "unit_price": "10.50", "commission_minor": "500"}),
    )
    .await;
    vysledky.push(("trade_buy", s, kod(&e)));

    // 3) `trade_sell` — predaj kusov, ktoré práve tento nákup pridal
    let (s, e) = trade(
        app,
        token,
        book_id,
        &stock,
        json!({"trade_type": "sell", "date": "2026-03-01", "units": "40", "unit_price": "12", "commission_minor": "300"}),
    )
    .await;
    vysledky.push(("trade_sell", s, kod(&e)));

    // 4) `trade_cash` — REST ho menuje `dividend` (abecedu diktuje doména,
    //    `effect` dosadzuje uzol)
    let (s, e) = trade(
        app,
        token,
        book_id,
        &stock,
        json!({"trade_type": "dividend", "date": "2026-04-01", "amount_minor": "1234"}),
    )
    .await;
    vysledky.push(("trade_cash", s, kod(&e)));

    // 5) `price_set` — POST …/prices
    let (s, e) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks/{stock}/prices"),
        Some(token),
        Some(json!({"date": "2026-05-01", "price": "12.34", "source": "manual"})),
    )
    .await;
    vysledky.push(("price_set", s, kod(&e)));

    // 6) `stock_close` + 7) `stock_reopen` — verzia z detailu, teda telá
    //    sedia aj role, ktorá bola odmietnutá už branou.
    let v = version_of(app, token, book_id, &stock).await;
    let (s, e) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks/{stock}/close"),
        Some(token),
        Some(json!({"expected_version": v})),
    )
    .await;
    vysledky.push(("stock_close", s, kod(&e)));
    let (s, e) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks/{stock}/reopen"),
        Some(token),
        Some(json!({"expected_version": v + 1})),
    )
    .await;
    vysledky.push(("stock_reopen", s, kod(&e)));

    vysledky
}

#[tokio::test]
async fn wi350w_matica_siedmi_write_opov_owner_a_manager_2xx_ucetnik_a_clen_not_manager() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner_token, _o, ucet, stock) =
        book_with_stock(&app, &shared, "wi350w-matica7").await;
    let (manager_token, _h) =
        add_member(&app, &shared, &owner_token, &book_id, "wi350w-matica7-manazer", "manager").await;
    let (ucetnik_token, _h) =
        add_member(&app, &shared, &owner_token, &book_id, "wi350w-matica7-ucetnik", "accountant").await;
    let (clen_token, _h) =
        add_member(&app, &shared, &owner_token, &book_id, "wi350w-matica7-clen", "member").await;

    // Sedem opov, ktoré menuje rozhodnutie riaditeľa — presne toľko, koľko
    // ich drží `investments::INVESTMENT_OP_TYPES`.
    const OPY: [&str; 7] = [
        "stock_create",
        "trade_buy",
        "trade_sell",
        "trade_cash",
        "price_set",
        "stock_close",
        "stock_reopen",
    ];

    for (role, token, smie_zapisovat) in [
        ("owner", &owner_token, true),
        ("manager", &manager_token, true),
        ("accountant", &ucetnik_token, false),
        ("member", &clen_token, false),
    ] {
        let vysledky = sedem_write_opov(&app, token, &book_id, &ucet, &stock).await;
        assert_eq!(vysledky.len(), 7, "{role}: matica meria sedem opov");
        for (i, (op, status, code)) in vysledky.iter().enumerate() {
            assert_eq!(*op, OPY[i], "{role}: poradie opov matice");
            if smie_zapisovat {
                // 2xx: 201 zakladá záznam, 200 je `close`/`reopen`. Presné
                // kódy pinujú testy 1)–7), tu sa meria roľový verdikt.
                assert!(
                    status.is_success(),
                    "{role} · {op}: matica zápis dovoľuje, prišlo {status} {code}"
                );
            } else {
                assert_eq!(
                    *status,
                    StatusCode::FORBIDDEN,
                    "{role} · {op}: rozhodnutie riaditeľa pre WI 350 (#5037, \
                     MR 130!250) → 403, prišlo {status} {code}"
                );
                assert_eq!(
                    *code, "not_manager",
                    "{role} · {op}: jeden riadok matice = jeden kód \
                     (#5037, MR 130!250), prišlo {code}"
                );
            }
        }
    }
}

// =============================================================================
// 9b) Rola: Účtovník, Člen ani Čitateľ nesmú zapisovať — všetci `not_manager`
//     (rozhodnutie riaditeľa pre WI 350, #5037, MR 130!250; Čitateľ bol
//     odmietnutý aj v starej matici, no od #5037 už nie s kódom `not_member`)
// =============================================================================

#[tokio::test]
async fn wi350w_účtovník_ani_člen_nezapisujú_obchod_všetci_403_not_manager() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner_token, _o, ucet, stock) = book_with_stock(&app, &shared, "wi350w-matica").await;
    let (ucetnik, _h) =
        add_member(&app, &shared, &owner_token, &book_id, "wi350w-ucetnik", "accountant").await;
    let (citatel, _h) =
        add_member(&app, &shared, &owner_token, &book_id, "wi350w-citatel", "reader").await;

    // **Rozhodnutie riaditeľa pre WI 350 (#5037, MR 130!250):** Účtovník
    // už nezapisuje obchod ani cenu — stará matica #4768 to dovoľovala,
    // od 130!250 je riadok jeden a kód `not_manager`.
    let (s, e) = trade(
        &app,
        &ucetnik,
        &book_id,
        &stock,
        json!({"trade_type": "buy", "date": "2026-02-01", "units": "5", "unit_price": "20", "commission_minor": "0"}),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "účtovník nakúpi: {e}");
    assert_eq!(e["code"], "not_manager", "účtovník nesmie investičný zápis: {e}");

    let (s, e) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks/{stock}/prices"),
        Some(&ucetnik),
        Some(json!({"date": "2026-02-02", "price": "21.00", "source": "manual"})),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "účtovník nastaví cenu: {e}");
    assert_eq!(e["code"], "not_manager", "cena menuje imanie knihy: {e}");

    // Čitateľ bol odmietnutý aj v starej matici — od #5037 však rovnakým
    // kódom ako zvyšné role (nie `not_member`).
    let (s, e) = trade(
        &app,
        &citatel,
        &book_id,
        &stock,
        json!({"trade_type": "buy", "date": "2026-02-03", "units": "1", "unit_price": "1", "commission_minor": "0"}),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "čitateľ nakúpi: {e}");
    assert_eq!(e["code"], "not_manager", "jeden riadok matice, jeden kód: {e}");

    let (s, e) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks/{stock}/prices"),
        Some(&citatel),
        Some(json!({"date": "2026-02-04", "price": "1", "source": "manual"})),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "čitateľ nastaví cenu: {e}");
    assert_eq!(e["code"], "not_manager", "{e}");

    let (s, e) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks"),
        Some(&citatel),
        Some(json!({"name": "Nie", "account_id": ucet, "opened_on": "2026-01-05"})),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "čitateľ založí akciu: {e}");
    assert_eq!(e["code"], "not_manager", "inventúrny záznam: {e}");
}

// =============================================================================
// 9c) PARITA KÓDU REST ↔ WS (D-37, D-127): všetkých **sedem** investičných
//     write opov od Čitateľa = 403 s kódom `not_manager`.
//
// **Prečo Čitateľ a nie Účtovník/Člen** (kľúčové — inak je test zlý):
// rolová matica `role_allows` (`finance.rs:3120-3123`) **ešte povoľuje**
// `accountant`ovi aj `memberovi` `trade_*` a `price_set` na báze tohto MR
// (`origin/main` = 77e35d76a); ten riadok matice mení až **MR 130!250**
// (`role-allows-invest-manager`, WI 432, #5037). Tvrdiť tu 403 za
// Účtovníka by bolo červené z **nesprávneho dôvodu** (chýbajúca matica,
// nie rozdielny kód) a maskovalo by to, čo test skutočne meria — **voľbu
// kódu**. Čitateľa odmieta matica už dnes pri všetkých siedmich opoch,
// takže jediným predmetom tvrdenia zostáva kód.
//
// **Čo test pinuje:**
// (a) REST: 7/7 dverí → 403 a `code == "not_manager"`. To je presne
//     obsah tohto MR: `rest_stocks::is_investment_write_op` pokrýva
//     všetkých sedem opov (pred ním len `stock_*`, takže `trade_*` a
//     `price_set` vracali `not_member`);
// (b) WS: `gate_op` odmietne Čitateľa pri všetkých siedmich opoch —
//     verdikt sa na oboch stranách zhoduje, žiadny op nesmie na jednej
//     strane prejsť a na druhej padnúť;
// (c) KÓD sa porovnáva s **živou WS bránou** tam, kde to táto báza už
//     drží: pri `stock_*` (`investments::gate:560-561` volí `not_manager`
//     pre akciu začínajúcu `stock_`).
//
// **Kde sa na tejto báze strany vedome nezhodujú:** pri `trade_*` a
// `price_set` volí WS brána dôvod stále podľa `starts_with("stock_")`,
// teda `not_member`. To je druhá polovica, ktorú prináša **130!250**
// (voľba dôvodu v `investments.rs`) — a tento MR do nej nesmie siahnuť.
// Tvrdenie (a) preto pinuje REST stranu dopredu: po zlúčení 130!250 je
// kód zhodný 7/7 a držia ho (a) + (b) spolu s testom z 130!250.
// =============================================================================

#[tokio::test]
async fn wi350w_parity_not_manager_vsetkych_sedem_opov_sa_rovná_ws() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner_token, _o, ucet, stock) =
        book_with_stock(&app, &shared, "wi350w-parita").await;
    // Rola, ktorú matica odmieta pri všetkých siedmich opoch už dnes.
    let (citatel_token, citatel_hex) = add_member(
        &app,
        &shared,
        &owner_token,
        &book_id,
        "wi350w-parita-citatel",
        "reader",
    )
    .await;

    // --- (a) REST: sedem dverí, jedno tvrdenie ---------------------------
    // `sedem_write_opov` posiela **platné** telá (verziu `close`/`reopen`
    // číta z GET detailu), takže 403 nepochádza z tvaru ani zo verzie —
    // rozhoduje výlučne rola a voľba kódu.
    let rest = sedem_write_opov(&app, &citatel_token, &book_id, &ucet, &stock).await;
    assert_eq!(rest.len(), 7, "parita meria sedem opov");

    // Mená opov musia sedieť na doménovú rodinu — inak by test pínol
    // sedem mien, ktoré s `INVESTMENT_OP_TYPES` nesúvisia.
    let mut namerane: Vec<&str> = rest.iter().map(|(op, _, _)| *op).collect();
    let mut rodina: Vec<&str> = finance::investments::INVESTMENT_OP_TYPES.to_vec();
    namerane.sort_unstable();
    rodina.sort_unstable();
    assert_eq!(
        namerane, rodina,
        "parita meria presne rodinu investičných write opov"
    );

    for (op, status, code) in &rest {
        assert_eq!(*status, StatusCode::FORBIDDEN, "čitateľ · {op}: {code}");
        assert_eq!(
            code.as_str(),
            "not_manager",
            "čitateľ · {op}: investičný write op nesie na RESTe ten istý kód \
             ako WS (D-37, #5037), prišlo {code}"
        );
    }

    // --- (b) + (c) WS: tá istá brána, tá istá rola -----------------------
    // Dáta sú platné (`parse_op` overí tvar tou istou funkciou ako REST),
    // brána ale kontroluje rolu **skôr** než dáta — test preto nepoužíva
    // deformované operácie, aby odmietnutie nemalo inú príčinu. Na WS
    // drôže sú `*_minor` **čísla** (i64); reťazec je len REST drôt a
    // prevádza ho `rest_stocks::minor_value` (D-68).
    let ws_opy: Vec<(&'static str, Value)> = vec![
        (
            "stock_create",
            json!({"stock_id": "a1a1a002-0000-4000-8000-0000000000a1",
                   "account_id": ucet, "name": "Parita ACME", "opened_on": "2026-01-05"}),
        ),
        ("stock_close", json!({"stock_id": stock})),
        ("stock_reopen", json!({"stock_id": stock})),
        (
            "trade_buy",
            json!({"trade_id": "a1a1a002-0000-4000-8000-0000000000b1",
                   "lot_id": "a1a1a002-0000-4000-8000-0000000000c1",
                   "stock_id": stock, "date": "2026-02-01",
                   "units": "1", "unit_price": "1", "commission_minor": 0}),
        ),
        (
            "trade_sell",
            json!({"trade_id": "a1a1a002-0000-4000-8000-0000000000b2",
                   "stock_id": stock, "date": "2026-02-02",
                   "units": "1", "unit_price": "1", "commission_minor": 0}),
        ),
        (
            "trade_cash",
            json!({"trade_id": "a1a1a002-0000-4000-8000-0000000000b3",
                   "stock_id": stock, "effect": "dividend",
                   "date": "2026-02-03", "amount_minor": 1}),
        ),
        (
            "price_set",
            json!({"stock_id": stock, "date": "2026-02-04", "price": "1", "source": "manual"}),
        ),
    ];

    let mut ws_kody: Vec<(&'static str, String)> = Vec::new();
    {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        for (i, (op_type, data)) in ws_opy.iter().enumerate() {
            let op = json!({
                "op_id": format!("a1a1a002-0000-4000-8000-0000000000e{i:01x}"),
                "type": op_type,
                "book_id": book_id.clone(),
                "ts": 1_767_225_600,
                "by": citatel_hex.clone(),
                "data": data.clone(),
            })
            .to_string();
            let parsed = finance::parse_op(&op)
                .unwrap_or_else(|e| panic!("{op_type}: neplatný tvar operácie: {}", e.reason));
            let err = finance::gate_op(
                s.read_conn(),
                &parsed,
                &citatel_hex,
                true,
                &ModuleLimits::default(),
            )
            .expect_err("WS musí odmietnuť čitateľa pri každom write opze");
            ws_kody.push((
                *op_type,
                err.reason.split(':').next().unwrap_or("").to_string(),
            ));
        }
    }
    assert_eq!(ws_kody.len(), 7, "WS strana meria sedem opov");

    // (c) priama parita kódu tam, kde ju táto báza už drží (`stock_*`).
    for (op, _status, rest_code) in &rest {
        let ws_code = ws_kody
            .iter()
            .find(|(t, _)| *t == *op)
            .map(|(_, c)| c.clone())
            .unwrap_or_else(|| panic!("WS strana nevrátila kód pre {op}"));
        if op.starts_with("stock_") {
            assert_eq!(
                rest_code, &ws_code,
                "REST a WS hlásia rôzne kódy pri {op} (D-37): \
                 REST {rest_code}, WS {ws_code}"
            );
        }
    }
}

// =============================================================================
// 10) Neexistujúca akcia — 404 `stock_not_found` na všetkých dverách s `{s}`
// =============================================================================

#[tokio::test]
async fn wi350w_neexistujúca_akcia_404_stock_not_found_na_všetkých_dverách() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _o, _a, _stock) = book_with_stock(&app, &shared, "wi350w-404").await;

    let dvere: Vec<(Method, String, Option<Value>)> = vec![
        (Method::POST, format!("/m/finance/books/{book_id}/stocks/{FAKE_STOCK}/close"), Some(json!({"expected_version": 1}))),
        (Method::POST, format!("/m/finance/books/{book_id}/stocks/{FAKE_STOCK}/reopen"), Some(json!({"expected_version": 1}))),
        (Method::POST, format!("/m/finance/books/{book_id}/stocks/{FAKE_STOCK}/trades"), Some(json!({"trade_type": "buy", "date": "2026-02-01", "units": "1", "unit_price": "1", "commission_minor": "0"}))),
        (Method::POST, format!("/m/finance/books/{book_id}/stocks/{FAKE_STOCK}/prices"), Some(json!({"date": "2026-02-01", "price": "1", "source": "manual"}))),
    ];
    for (method, path, body) in dvere {
        let (status, e) = call(&app, method.clone(), &path, Some(&token), body).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}: {e}");
        assert_eq!(e["code"], "stock_not_found", "404 po kóde (D-127): {e}");
        assert_eq!(
            e["error"],
            "stock_not_found: akcia neexistuje",
            "hlavička kódu je transport (N5), nie duplicita: {e}"
        );
    }
}

// =============================================================================
// 11) Nečlen — 404 `book_not_found` (existencia cudzej knihy sa netvrdí)
// =============================================================================

#[tokio::test]
async fn wi350w_nečlen_404_book_not_found() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _owner, _o, ucet, stock) = book_with_stock(&app, &shared, "wi350w-neclen").await;
    let seed = seed_for("cudzia-osoba-wi350w");
    let (_id, cudzin_token) = make_session(&shared, "cudzina-wi350w", &[&seed]);

    for (path, body) in [
        (format!("/m/finance/books/{book_id}/stocks"), json!({"name": "Cuzia", "account_id": ucet, "opened_on": "2026-01-05"})),
        (format!("/m/finance/books/{book_id}/stocks/{stock}/close"), json!({"expected_version": 1})),
        (format!("/m/finance/books/{book_id}/stocks/{stock}/trades"), json!({"trade_type": "dividend", "date": "2026-02-01", "amount_minor": "1"})),
        (format!("/m/finance/books/{book_id}/stocks/{stock}/prices"), json!({"date": "2026-02-01", "price": "1", "source": "manual"})),
    ] {
        let (status, e) = call(&app, Method::POST, &path, Some(&cudzin_token), Some(body)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {e}");
        assert_eq!(e["code"], "book_not_found", "404 nie 403 (D-127): {e}");
    }
}

// =============================================================================
// 12) D-68 na vstupe a D-64 bez tichých východzích hodnôt
// =============================================================================

#[tokio::test]
async fn wi350w_číslo_v_tele_je_422_a_chýbajúci_poplatok_nemá_výchoziu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _o, _a, stock) = book_with_stock(&app, &shared, "wi350w-d68").await;
    let path = format!("/m/finance/books/{book_id}/stocks/{stock}/trades");

    // D-68: minor suma je na drôte **reťazec**. JSON číslo odmietne serde
    // plain-textom 422 — nie tichá konverzia, nie iný typ na drôte.
    let (status, text) = call_raw(
        &app,
        &path,
        &token,
        r#"{"trade_type":"buy","date":"2026-02-01","units":"1","unit_price":"1","commission_minor":500}"#,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "minor ako číslo: {text}");
    assert!(text.contains("invalid type"), "serde povie, čo čakal: {text}");

    // Kusy a cena sú tiež reťazce (kanonický desatinný TEXT, D-35).
    let (status, text) = call_raw(
        &app,
        &path,
        &token,
        r#"{"trade_type":"buy","date":"2026-02-01","units":1,"unit_price":"1","commission_minor":"0"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "units ako číslo: {text}");

    // D-64: chýbajúca povinná suma **nemá** tichú výchoziu 0 — odmietne ju
    // doménový validátor (D-37: REST si nevymýšľa druhú definíciu tvaru).
    let (status, e) = trade(
        &app,
        &token,
        &book_id,
        &stock,
        json!({"trade_type": "buy", "date": "2026-02-01", "units": "1", "unit_price": "1"}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "bez poplatku: {e}");
    assert!(
        e["error"].as_str().unwrap().contains("commission_minor"),
        "chyba menuje chýbajúce pole: {e}"
    );

    // Neplatný reťazec minor sumy: prepustíme ho doméne, neodmietame ho tu.
    let (status, e) = trade(
        &app,
        &token,
        &book_id,
        &stock,
        json!({"trade_type": "buy", "date": "2026-02-01", "units": "1", "unit_price": "1", "commission_minor": "15.5"}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "minor nie celé číslo: {e}");
    assert!(e["error"].as_str().unwrap().contains("commission_minor"), "{e}");
}

// =============================================================================
// 13) `trade_type` mimo abecedy — 400 `trade_type`
// =============================================================================

#[tokio::test]
async fn wi350w_zlý_trade_type_je_400() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _o, _a, stock) = book_with_stock(&app, &shared, "wi350w-typ").await;

    let (status, e) = trade(
        &app,
        &token,
        &book_id,
        &stock,
        json!({"trade_type": "short", "date": "2026-02-01", "units": "1", "unit_price": "1", "commission_minor": "0"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "neznámy typ: {e}");
    assert_eq!(e["code"], "trade_type", "kód menuje pole (D-64): {e}");
    assert!(e["error"].as_str().unwrap().contains("short"), "veta povie, čo prišlo: {e}");
}

// =============================================================================
// 14) **WI 428 — uzavretá akcia:** brána odmietne obchod, peňažný pohyb aj
//     cenový bod. `fin_stock` nemá príznak uzavretia (#4840); stopou je
//     **parita `version`**, pravidlo píše `apply_stock_state` a pinuje ho
//     `wi350w_parity_version_pinuje_uzavretie_a_idempotenciu`.
//
//     **Od WI 491 má `stock_closed:` menovitý kód a 409** (rozhodnutie
//     riaditeľa #5653, D-127): hlavička je v `GATE_HTTP` (`rest_stocks.rs`)
//     a unit test
//     `odmietnutie_stock_closed_a_stock_account_closed_su_409_s_vlastnym_kodom`
//     ju tam vyžaduje — pôvodná stráž z MR 130!272, ktorá mapovanie
//     zakazovala, bola v tej istej karte otočená. Tu sa meria
//     výsledok na dverách a to, že odmietnutie **nič nenapíše** (brána
//     beží v tom istom tx ako append, D-37).
// =============================================================================

/// Počet riadkov `fin_trade` knihy — dôkaz, že odmietnutý zápis **nič**
/// nenapísal. (Cez HTTP sa to zistiť nedá: odmietnutá operácia nevznikla,
/// takže v logu ani v projekcii nie je stopa, ktorú by routa vrátila.)
fn pocet_obchodov(shared: &SharedStore, book_id: &str) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(
            "SELECT COUNT(*) FROM fin_trade WHERE book_id = ?1",
            rusqlite::params![book_id],
            |r| r.get(0),
        )
        .unwrap_or_else(|e| panic!("count fin_trade: {e}"))
}

/// Počet cenových bodov — rovnaký dôkaz pre `price_set`.
fn pocet_cen(shared: &SharedStore, book_id: &str) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(
            "SELECT COUNT(*) FROM fin_price WHERE book_id = ?1",
            rusqlite::params![book_id],
            |r| r.get(0),
        )
        .unwrap_or_else(|e| panic!("count fin_price: {e}"))
}

/// Dôvod odmietnutia **priamo z brány** (`gate_op`), teda strojové meno
/// skôr, než z neho REST urobí status. Je to tá istá funkcia, ktorou
/// prechádza WS `pre_append_check` aj REST `submit` (D-37).
fn brana_reason(shared: &SharedStore, op: &Value, author_hex: &str) -> String {
    let parsed = finance::parse_op(&op.to_string()).expect("tvar operácie musí platiť (Live parse)");
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    finance::gate_op(s.read_conn(), &parsed, author_hex, true, &ModuleLimits::default())
        .map(|_| String::new())
        .unwrap_err()
        .reason
}

/// Operácia s **tým istým `op_id`**, aký už leží v logu, ale s iným
/// `record_hash`. `apply_op` ju má zadržať (`fin_applied_op.op_id` je
/// PRIMARY KEY, `INSERT OR IGNORE`) — teda druhá aplikácia tej istej
/// operácie nesmie posunúť `version` a tým ani paritu.
fn druhy_apply(shared: &SharedStore, op: &Value, record_byte: u8) {
    let parsed = finance::parse_op(&op.to_string()).expect("tvar operácie musí platiť (Live parse)");
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    finance::apply_op(s.read_conn(), &parsed, &RecordHash([record_byte; 32]))
        .expect("druhý apply tej istej op_id musí prejsť ako no-op");
}

/// **Setup uzavretého účtu (WI 491):** REST DTO `AccountUpdate` kľúč `status`
/// neexponuje (len `closed_on`), doménová operácia `account_update` áno
/// (`ACCOUNT_UPDATE_KEYS`, `accounts.rs:841`). Účet uzatváram tou istou
/// `apply_op`, akou ide ledger kanál — bez toho by fixtúra
/// `stock_account_closed` nemala živý podklad.
fn aplikuj_op(shared: &SharedStore, op: &Value) {
    let parsed =
        finance::parse_op(&op.to_string()).expect("tvar operácie musí platiť (Live parse)");
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    finance::apply_op(s.read_conn(), &parsed, &RecordHash([0x49; 32]))
        .expect("account_update(status=closed) musí prejsť");
}

/// `POST …/close` s aktuálnou verziou — 200.
async fn close_stock(app: &axum::Router, token: &str, book_id: &str, stock_id: &str, verzia: i64) {
    let (status, ack) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks/{stock_id}/close"),
        Some(token),
        Some(json!({"expected_version": verzia})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "close {stock_id}: {ack}");
}

/// Odmietnutie uzavretej akcie na REST dverách: **409** s kódom
/// `stock_closed` (WI 491, rozhodnutie #5653) a strojové meno je **hlavička**
/// vety (D-127), v obálke práve raz.
fn assert_stock_closed_obalka(e: &Value, status: StatusCode, dvere: &str) {
    assert_eq!(status, StatusCode::CONFLICT, "{dvere}: {e}");
    assert_eq!(
        kod(e),
        "stock_closed",
        "{dvere}: uzavretá akcia má od WI 491 menovitý kód, nie fallback \
         `rejected` (rozhodnutie #5653): {e}"
    );
    let veta = e["error"].as_str().unwrap_or_else(|| panic!("obálka nemá error: {e}"));
    assert!(
        veta.starts_with("stock_closed: "),
        "{dvere}: strojové meno musí byť hlavička (D-127): {e}"
    );
    assert_eq!(
        veta.matches("stock_closed").count(),
        1,
        "{dvere}: kód sa v obálke nesmie opakovať (D-127): {e}"
    );
    assert!(
        veta.contains("ACME Industries"),
        "{dvere}: veta menuje akciu menom, vzor `stock_account_closed:`: {e}"
    );
}

#[tokio::test]
async fn wi350w_predaj_po_uzavreti_odmieta_stock_closed_a_nic_nepribudne() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, owner_hex, _a, stock) = book_with_stock(&app, &shared, "wi428-sell").await;

    // Nákup, kým je akcia otvorená (`version` 1 = nepárna).
    let (s, buy) = trade(
        &app,
        &token,
        &book_id,
        &stock,
        json!({"trade_type": "buy", "date": "2026-02-01", "units": "100.0", "unit_price": "10.50", "commission_minor": "500"}),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "nákup: {buy}");
    assert_eq!(pocet_obchodov(&shared, &book_id), 1, "nákup je v fin_trade");

    // Uzavretie: 1 → 2 (párna).
    close_stock(&app, &token, &book_id, &stock, 1).await;
    assert_eq!(version_of(&app, &token, &book_id, &stock).await, 2);

    // --- predaj na uzavretej akcii ---
    let (status, e) = trade(
        &app,
        &token,
        &book_id,
        &stock,
        json!({"trade_type": "sell", "date": "2026-03-01", "units": "10", "unit_price": "12", "commission_minor": "0"}),
    )
    .await;
    assert_stock_closed_obalka(&e, status, "trade_sell po close");

    // --- odmietnutie nič nenapísalo ---
    assert_eq!(
        pocet_obchodov(&shared, &book_id),
        1,
        "odmietnutý predaj nenapísal `fin_trade` (brána pred appendom, D-37)"
    );
    assert_eq!(
        version_of(&app, &token, &book_id, &stock).await,
        2,
        "odmietnutý predaj neposunul verziu"
    );

    // --- WS brána (tá istá funkcia) hlási to isté strojové meno ---
    // `commission_minor` je tu **číslo**, nie reťazec: D-68 viaže reťazec
    // na REST *telo*; v *payloade operácie* je minor i64 (REST ho prevádza
    // `minor_value`, `rest_stocks.rs`).
    let op = json!({
        "op_id": "b1b1b101-0000-4000-8000-000000000001",
        "type": "trade_sell",
        "book_id": book_id.clone(),
        "ts": 1_767_225_600,
        "by": owner_hex.clone(),
        "data": {"trade_id": "b1b1b101-0000-4000-8000-0000000000a1", "stock_id": stock, "date": "2026-03-02", "units": "5", "unit_price": "12", "commission_minor": 0},
    });
    let veta = brana_reason(&shared, &op, &owner_hex);
    assert!(
        veta.starts_with("stock_closed: "),
        "WS brána musí odmietnuť tým istým menom ako REST (D-37): {veta}"
    );
    assert_eq!(pocet_obchodov(&shared, &book_id), 1, "ani WS brána nič nenapísala");
}

#[tokio::test]
async fn wi350w_reopen_povoli_predaj_a_cenu_po_uzavreti() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _o, _a, stock) = book_with_stock(&app, &shared, "wi428-reopen").await;

    let (s, buy) = trade(
        &app,
        &token,
        &book_id,
        &stock,
        json!({"trade_type": "buy", "date": "2026-02-01", "units": "100.0", "unit_price": "10.50", "commission_minor": "500"}),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "nákup: {buy}");

    close_stock(&app, &token, &book_id, &stock, 1).await;
    let (status, e) = trade(
        &app,
        &token,
        &book_id,
        &stock,
        json!({"trade_type": "sell", "date": "2026-03-01", "units": "10", "unit_price": "12", "commission_minor": "0"}),
    )
    .await;
    assert_stock_closed_obalka(&e, status, "trade_sell po close");

    // Reopen: 2 → 3 (nepárna) — akcia je zasa otvorená a obchod prejde.
    let (s, ack) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks/{stock}/reopen"),
        Some(&token),
        Some(json!({"expected_version": 2})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "reopen: {ack}");
    assert_eq!(version_of(&app, &token, &book_id, &stock).await, 3);

    let (s, sell) = trade(
        &app,
        &token,
        &book_id,
        &stock,
        json!({"trade_type": "sell", "date": "2026-03-01", "units": "10", "unit_price": "12", "commission_minor": "0"}),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "predaj po reopen: {sell}");
    assert_eq!(pocet_obchodov(&shared, &book_id), 2, "nákup + predaj po reopeni");
}

#[tokio::test]
async fn wi350w_price_set_po_uzavreti_prejde_ako_v_domene() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _o, _a, stock) = book_with_stock(&app, &shared, "wi428-price").await;

    close_stock(&app, &token, &book_id, &stock, 1).await;

    let (status, ack) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks/{stock}/prices"),
        Some(&token),
        Some(json!({"date": "2026-03-01", "price": "12.34", "source": "manual"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "cena k uzavretej akcii: {ack}");
    assert_eq!(pocet_cen(&shared, &book_id), 1, "cenový bod je zapísaný");

    // **Prečo tento test existuje, keď karta 428 chcela opak.** Doména
    // `SetPrice` uzavretie nerieši (`crates/finance/src/stock.rs:762-784` —
    // len existencia a kolízia dátumu), takže uzol doméne **neodporuje**:
    // žiadna divergencia, ktorú by brána opravovala, tu nie je. Pridať
    // kontrolu by znamenalo zmeniť produktové pravidlo („uzavretá akcia sa
    // nedotvára“), a to nie je rozhodnutie pre tento rez — hlásené
    // directorovi. Test pinuje **súčasné** správanie, aby sa menilo vedome
    // (test + brána naraz), nie ticho.
    //
    // Uzavretie zároveň **nesmie zmetieť kolíziu kľúča**: PK
    // `(book_id, stock_id, date)` a doménový `DuplicatePriceDate` platia aj
    // pri uzavretej akcii.
    let (s, e) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks/{stock}/prices"),
        Some(&token),
        Some(json!({"date": "2026-03-01", "price": "13.00", "source": "manual"})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "druhý bod toho istého dňa: {e}");
    assert_eq!(
        kod(&e),
        "price_exists",
        "kolízia kľúča platí aj pri uzavretej akcii: {e}"
    );
    assert_eq!(pocet_cen(&shared, &book_id), 1, "kolízia nepridala druhý bod");
}

#[tokio::test]
async fn wi350w_dividenda_po_uzavreti_prejde_ako_v_domene() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _o, _a, stock) = book_with_stock(&app, &shared, "wi428-cash").await;

    close_stock(&app, &token, &book_id, &stock, 1).await;

    let (status, e) = trade(
        &app,
        &token,
        &book_id,
        &stock,
        json!({"trade_type": "dividend", "date": "2026-04-01", "amount_minor": "12345"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "trade_cash po close: {e}");
    assert_eq!(
        pocet_obchodov(&shared, &book_id),
        1,
        "dividenda po uzavretej akcii je zapísaná v `fin_trade`"
    );

    // **Prečo tento test existuje, keď karta 428 chcela opak.** Doména je tu
    // miernejšia než buy/sell — `Cash` vyžaduje existenciu akcie a
    // zapisovateľný účet, jej otvorenosť **nie**
    // (`crates/finance/src/stock.rs:799-801`: „dividendu alebo vyrovnanie
    // môže prísť aj po stiahnutí emisie"). Uzol teda doméne neodporuje a
    // brána nemá čo opraviť — divergencia uzol↔doména, pre ktorú WI 428
    // existuje, tu nevzniká. Test pinuje **súčasné** správanie: ak sa
    // rozhodne, že peňažný pohyb cez uzavretú akciu prechádzať nemá, mení sa
    // táto asercia **aj** vetva v `gate` naraz, nie ticho.
}

#[tokio::test]
async fn wi350w_parity_version_pinuje_uzavretie_a_idempotenciu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, owner_hex, _a, stock) = book_with_stock(&app, &shared, "wi428-parity").await;

    // `stock_create` vkladá `version = 1` → nepárna = otvorená.
    let v1 = version_of(&app, &token, &book_id, &stock).await;
    assert_eq!(v1, 1, "nová akcia má verziu 1");
    assert_eq!(v1 % 2, 1, "nepárna verzia = otvorená");

    // close → párna (uzavretá).
    close_stock(&app, &token, &book_id, &stock, v1).await;
    let v2 = version_of(&app, &token, &book_id, &stock).await;
    assert_eq!(v2, 2, "close pridá presne 1");
    assert_eq!(v2 % 2, 0, "párna verzia = uzavretá");

    // reopen → nepárna (otvorená).
    let (s, ack) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks/{stock}/reopen"),
        Some(&token),
        Some(json!({"expected_version": v2})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "reopen: {ack}");
    let v3 = version_of(&app, &token, &book_id, &stock).await;
    assert_eq!(v3, 3, "reopen pridá presne 1");
    assert_eq!(v3 % 2, 1, "nepárna verzia = otvorená");

    // Druhý close: 3 → 4 (párna). `op_id` si poznačime, lebo druhá
    // aplikácia tej istej operácie nesmie paritu posunúť znova.
    let (s, ack) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks/{stock}/close"),
        Some(&token),
        Some(json!({"expected_version": v3})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "druhý close: {ack}");
    let op_id = ack["op_id"].as_str().expect("ack nesie op_id").to_string();
    let v4 = version_of(&app, &token, &book_id, &stock).await;
    assert_eq!(v4, 4, "close pridá presne 1");
    assert_eq!(v4 % 2, 0, "párna verzia = uzavretá");

    // **Idempotencia:** druhá aplikácia tej istej `op_id` (iný
    // `record_hash`) je no-op — `fin_applied_op.op_id` je PRIMARY KEY.
    // Keby sa aplikovala znova, verzia by skočila na 5 a akcia by bola
    // opäť „otvorená“, hoci v logu je len jeden `stock_close`.
    let close_op = json!({
        "op_id": op_id,
        "type": "stock_close",
        "book_id": book_id.clone(),
        "ts": 1_767_225_600,
        "by": owner_hex,
        "data": {"stock_id": stock},
    });
    druhy_apply(&shared, &close_op, 0x42);
    let po_druhom = version_of(&app, &token, &book_id, &stock).await;
    assert_eq!(po_druhom, v4, "druhý apply tej istej op_id neposunul verziu");
    assert_eq!(po_druhom % 2, 0, "…a teda ani nezmenil paritu (uzavretá)");

    // Brána to vidí stále rovnako: akcia je uzavretá aj po druhom apply.
    let (s, e) = trade(
        &app,
        &token,
        &book_id,
        &stock,
        json!({"trade_type": "sell", "date": "2026-03-01", "units": "1", "unit_price": "1", "commission_minor": "0"}),
    )
    .await;
    assert_stock_closed_obalka(&e, s, "trade_sell po druhom apply close");
}

// =============================================================================
// 15) kontraktové fixtúry (D-69) — generuje ich tento test
// =============================================================================

fn contracts_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../contracts/finance")
        .canonicalize()
        .unwrap_or_else(|_| {
            let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/finance");
            std::fs::create_dir_all(&p).expect("create contracts/finance");
            p
        })
}

/// Aliasuje len **nestále** hodnoty (UUID, ktoré generuje uzol, `op_id`,
/// `record_hash`, hex autora). Mená kľúčov, TYPY (minor sumy reťazcom) a
/// strojové kódy aliasované nie sú — presne tie kontrakt strážia
/// (D-68/D-127).
fn normalize_json(v: &Value, ids: &[(&str, &str)]) -> Value {
    let s = serde_json::to_string_pretty(v).expect("serializacia");
    let mut s = s;
    for (real, alias) in ids {
        s = s.replace(real, alias);
    }
    serde_json::from_str(&s).expect("normalizovany json je platny")
}

fn write_or_compare(name: &str, got: &Value) {
    let path = contracts_dir().join(name);
    let want = serde_json::to_string_pretty(got).expect("pretty json") + "\n";
    if std::env::var("UPDATE_CONTRACTS").is_ok() {
        std::fs::write(&path, &want).expect("zapis fixture");
        return;
    }
    let old = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("chýba kontraktový fixture {} — spusti UPDATE_CONTRACTS=1", path.display()));
    assert_eq!(old, want, "kontrakt {} sa líši od fixtureu (ak je zmena zámer, prepíš fixtures)", name);
}

fn alias_refs(pairs: &[(String, String)]) -> Vec<(&str, &str)> {
    pairs.iter().map(|(real, alias)| (real.as_str(), alias.as_str())).collect()
}

/// Nájdi v ack nestále hodnoty a priprav aliasy. `seq` aliasovaný **nie** je:
/// je to deterministický čítač kanála knihy a kontrakt ho strážia.
fn alias_ack(ack: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for key in ["op_id", "record_hash", "stock_id", "trade_id", "lot_id"] {
        if let Some(v) = ack.get(key).and_then(Value::as_str) {
            out.push((v.to_string(), format!("<{key}>")));
        }
    }
    out
}

/// Fixtúry tvoria **živé odpovede** handlerov (celý router, oneshot), nie
/// rukopis (D-69/D-74). Chybové obálky majú prefix `error_` (stráž
/// `wi310_straz_nazvy_error_fixtur_drzia_prefix_error`) a doktrínu D-127
/// strážia `wi316_straz_d127_všetky_fixtúrne_obálky`.
#[tokio::test]
async fn wi350w_fixtury_stocks_write_d69() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _owner, ucet, stock) = book_with_stock(&app, &shared, "wi350w-fixtury").await;

    // --- 201: `stock_create` ---
    let (status, ack) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks"),
        Some(&token),
        Some(json!({"name": "Fixtúrová akcia", "account_id": ucet, "symbol": "FIX", "opened_on": "2026-01-05"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create fixture: {ack}");
    write_or_compare(
        "stock_created.json",
        &normalize_json(&ack, &alias_refs(&alias_ack(&ack))),
    );

    // --- 201: `trade_buy` ---
    let (status, ack) = trade(
        &app,
        &token,
        &book_id,
        &stock,
        json!({"trade_type": "buy", "date": "2026-02-01", "units": "100.0", "unit_price": "10.50", "commission_minor": "500"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "buy fixture: {ack}");
    write_or_compare(
        "stock_trade_created.json",
        &normalize_json(&ack, &alias_refs(&alias_ack(&ack))),
    );

    // --- 409: kolízia cenového bodu ---
    let telo = json!({"date": "2026-03-01", "price": "12.34", "source": "manual"});
    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks/{stock}/prices"),
        Some(&token),
        Some(telo.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "price fixture: {status}");
    let (status, e) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks/{stock}/prices"),
        Some(&token),
        Some(telo),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "price_exists fixture: {e}");
    write_or_compare("error_price_exists.json", &e);

    // --- 409: konflikt verzie pri uzavretí ---
    let (status, e) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks/{stock}/close"),
        Some(&token),
        Some(json!({"expected_version": 7})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "version fixture: {e}");
    write_or_compare("error_expected_version_close.json", &e);

    // --- 400: verzia chýba ---
    let (status, e) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks/{stock}/reopen"),
        Some(&token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "required fixture: {e}");
    write_or_compare("error_expected_version_required.json", &e);

    // --- 404: akcia neexistuje (zápisová dvere — iná obálka ako čítacie) ---
    let (status, e) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks/{FAKE_STOCK}/close"),
        Some(&token),
        Some(json!({"expected_version": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "404 fixture: {e}");
    write_or_compare("error_stock_not_found_write.json", &e);

    // --- 403: rola nesmie inventúrny záznam ---
    let (member_token, _h) =
        add_member(&app, &shared, &token, &book_id, "wi350w-fixtura-member", "member").await;
    let (status, e) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks/{stock}/close"),
        Some(&member_token),
        Some(json!({"expected_version": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "403 fixture: {e}");
    write_or_compare("error_not_manager_write.json", &e);

    // --- 400: `trade_type` mimo abecedy ---
    // Dverový kód, ktorý NIE JE v `REJECT_CODES` (vzniká pri mapovaní
    // `trade_type` → operácia, `rest_stocks.rs:645-656`). FE ho preto musí
    // poznať z fixtúry, nie z odhadu — rovnaký dôvod, prečo ju má
    // `expected_version_required` (WI 447).
    let (status, e) = trade(
        &app,
        &token,
        &book_id,
        &stock,
        json!({"trade_type": "short", "date": "2026-02-01", "units": "1", "unit_price": "1", "commission_minor": "0"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "trade_type fixture: {e}");
    assert_eq!(e["code"], "trade_type", "kód menuje pole (D-64): {e}");
    write_or_compare("error_trade_type.json", &e);
}

/// **WI 491 — fixtúry menovitých kódov investičnej brány (D-69/D-74).**
/// Rozhodnutie riaditeľa #5653 (D-127) priradilo štyrom vetám brány menovitý
/// HTTP: `stock_closed` **409**, `stock_account_closed` **409**,
/// `stock_account_type` **400**, `stock_account_not_found` **404**. Fixtúry
/// generuje živý handler, nie rukopis. Pred WI 491 padla referencia na
/// neexistujúci účet na `account_not_found` (podslovu v `REJECT_CODES`) a
/// zvyšné tri vety na 422 `rejected` — odpovede tu teda nie sú opravou testu,
/// ale **menou abecedy pre klienta** (D-126/D-127). To, že `GATE_HTTP`
/// rozhoduje až po `reject()`, meria mutácia poradia popísaná v karte; tu
/// drží výsledok na dverách.
#[tokio::test]
async fn wi491_fixtury_gate_kodov_d69() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, owner_hex, ucet, stock) =
        book_with_stock(&app, &shared, "wi491-fixtury").await;

    // --- 404: `stock_account_not_found` — účet v knihe neexistuje ---
    let (status, e) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks"),
        Some(&token),
        Some(json!({
            "name": "WI491 chybajuci ucet",
            "account_id": "d149d149-0000-4000-8000-000000000491",
            "opened_on": "2026-01-05",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "404 fixtúra: {e}");
    assert_eq!(
        e["code"], "stock_account_not_found",
        "menovitý kód (#5653): {e}"
    );
    write_or_compare("error_stock_account_not_found.json", &e);

    // --- 400: `stock_account_type` — referencia na neinvestičný účet ---
    let bezny = make_account(
        &app,
        &token,
        &book_id,
        "WI491 bezny ucet",
        "checking",
        "EUR",
    )
    .await;
    let (status, e) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks"),
        Some(&token),
        Some(
            json!({"name": "WI491 zla referencia", "account_id": bezny, "opened_on": "2026-01-05"}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "400 fixtúra: {e}");
    assert_eq!(e["code"], "stock_account_type", "menovitý kód (#5653): {e}");
    write_or_compare("error_stock_account_type.json", &e);

    // --- 409: `stock_closed` — nákup do uzavretej akcie ---
    close_stock(&app, &token, &book_id, &stock, 1).await;
    let (status, e) = trade(
        &app,
        &token,
        &book_id,
        &stock,
        json!({"trade_type": "buy", "date": "2026-02-01", "units": "1", "unit_price": "1", "commission_minor": "0"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "409 akcia: {e}");
    assert_eq!(e["code"], "stock_closed", "menovitý kód (#5653): {e}");
    write_or_compare("error_stock_closed.json", &e);

    // --- 409: `stock_account_closed` — akcia nad uzavretým účtom ---
    // `status` exponuje len WS operácia (REST DTO nie) — účet uzatváram
    // `aplikuj_op`, inak by táto veta nemala živý podklad.
    let ucet_update = json!({
        "op_id": "d149d149-0000-4000-8000-000000000492",
        "type": "account_update",
        "book_id": book_id.clone(),
        "ts": 1_767_225_600,
        "by": owner_hex,
        "data": {"account_id": ucet, "status": "closed", "closed_on": "2026-01-31"},
    });
    aplikuj_op(&shared, &ucet_update);
    let (status, e) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks"),
        Some(&token),
        Some(json!({"name": "WI491 uzavrety ucet", "account_id": ucet, "opened_on": "2026-02-01"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "409 účet: {e}");
    assert_eq!(
        e["code"], "stock_account_closed",
        "menovitý kód (#5653): {e}"
    );
    write_or_compare("error_stock_account_closed.json", &e);
}

/// **WI 491 follow-up — druhá varieta vety `stock_account_not_found`.**
/// Brána dvíha tú istú hlavičku v dvoch vetách: `investments.rs:521`
/// („v knihe neexistuje") a `:526` („je v koši"). Prvú meria
/// `wi491_fixtury_gate_kodov_d69` a fixtúra; tento test meria košovú
/// variantu živými dverami: investičný účet vytvorím, vyhodím
/// (REST `DELETE …/accounts/{a}?on=` → `account_trash`) a akciu sa
/// pokúsim založiť nad jeho id. Pinuje 404, `code ==
/// stock_account_not_found` a slovo „koši" vo vete — teda že jedna
/// hlavička v `GATE_HTTP` kryje **obe** varianty (D-37), nie len tá,
/// ktorú píše fixtúra. Merané pred písaním: `check_stock_account`
/// (`investments.rs:613`) je prvý a jediný read účtu v gate
/// `stock_create` a gate `account_trash` (`accounts.rs:1814`) nesmie
/// odmietnuť investičný účet bez operácií — koš teda dorazí až k
/// vete `:526`, nie skôr. Test **nepíše fixtúru**: kód je v kontraktoch
/// už zastúpený obálkou z `:521` a mena vety kontrakt nemení, preto
/// nezasahuje do jobu `contracts` (D-74).
#[tokio::test]
async fn wi491_stock_account_not_found_kos_pinuje_tu_istu_hlavicku() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _owner) = book_rest(&app, &shared, "wi491-kos").await;
    let ucet = make_account(
        &app,
        &token,
        &book_id,
        "WI491 kosovy ucet",
        "investment",
        "EUR",
    )
    .await;

    let (status, ack) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/accounts/{ucet}?on=2026-01-30"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "vyhadzov účtu: {ack}");

    let (status, e) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/stocks"),
        Some(&token),
        Some(json!({"name": "WI491 kosova akcia", "account_id": ucet, "opened_on": "2026-02-01"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "404 koš: {e}");
    assert_eq!(
        kod(&e),
        "stock_account_not_found",
        "hlavička GATE_HTTP musí kryť aj košovú vetu: {e}"
    );
    let veta = e["error"]
        .as_str()
        .unwrap_or_else(|| panic!("obálka nemá error: {e}"));
    assert!(
        veta.contains("koši"),
        "veta menuje koš (investments.rs:526): {e}"
    );
    assert_eq!(
        veta.matches("stock_account_not_found").count(),
        1,
        "kód sa v obálke nesmie opakovať (D-127): {e}"
    );
}
