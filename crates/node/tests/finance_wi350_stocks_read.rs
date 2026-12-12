#![cfg(feature = "module-finance")]
//! **WI 350 (F18l MR b, čítanie):** štyri GET routy nad investičnými
//! tabuľami — `GET …/stocks`, `GET …/stocks/{s}`, `GET …/stocks/{s}/prices`,
//! `GET …/stocks/{s}/trades`. Dáta do tabúľ nedávajú REST zápisy (write
//! dvere tento rez nedelá): idú **cez opy** tou istou produkčnou
//! postupnosťou `parse_op → gate_op → apply_op` ako
//! `finance_wi350_investments_ops.rs` (MR 130!244), teda cez tú istú
//! bránu ako WS (D-37).
//!
//! Karta žiada tvrdé čísla, nie ilustrácie:
//! - **mená kľúčov a hodnoty** (kusy, ceny, kódy) sú pinované presne:
//!   `units` `"100"`/`"30"`, `unit_price` `"10.5"` (normalizovaný TEXT,
//!   nie `"10.50"`), `gross_minor` `"105000"` (počíta **doména**:
//!   `100 × 10.5 = 1050.00 EUR`), druhý nákup `30 × 7 = 210.00 → 21000`;
//! - **peniaze a kusy sú reťazce, nie JSON čísla** (D-35/D-68) — typ
//!   pinujeme `is_string()`, nie len hodnotou;
//! - **poloha**: `units` `"130"` = súčet oboch nákupov; `cost_total`
//!   v odpovedi **nie je** (z LOTov sa FIFO základ nákladu nesčíta —
//!   handler ho nevymýšľa, test to pinuje);
//! - **404 rozlišuje kód**: nečlen → `book_not_found`, cudzia/
//!   neexistujúca akcia → `stock_not_found` (D-127; akcia z inej knihy
//!   je 404, nie 500);
//! - **Čitateľ číta** (čítanie = `require_member`, nie rola manager);
//! - **zoznam neobsahuje derivované `closed`** — párnosť `version`
//!   nie je z DDL istiteľná, handler ju netvrdí.
//!
//! Kontraktové fixtúry (D-69) generuje `wi350r_fixtury_stocks_read_d69`
//! z živého handlera (`UPDATE_CONTRACTS=1` prepisuje, bez neho porovnáva
//! bajt od bajtu); je vymenovaný v jobe `contracts` v `.gitlab-ci.yml`.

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

// --- helpery (vzor `finance_wi350_investments_ops.rs`) ---------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi350r-test-media")),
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

/// Pridá člena a **vráti jeho token** — čítacie testy potrebujú prihlásenie
/// tej ktorej role (na rozdiel od `add_member` v ops teste, ktoré token hodí).
async fn add_member_with_token(
    app: &axum::Router,
    shared: &SharedStore,
    owner_token: &str,
    book_id: &str,
    username: &str,
    role: &str,
) -> String {
    let seed = seed_for(&format!("member-{book_id}-{username}"));
    let (_id, token) = make_session(shared, username, &[&seed]);
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(owner_token),
        Some(json!({"account": username, "role": role})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "člen {username}: {resp}");
    token
}

// --- opy (produkčná postupnosť, pevný `ts`, D-35) --------------------------

const TS: i64 = 1_767_225_600;

fn op_json(op_id: &str, kind: &str, book_id: &str, by: &str, data: Value) -> String {
    json!({
        "op_id": op_id,
        "type": kind,
        "book_id": book_id,
        "ts": TS,
        "by": by,
        "data": data,
    })
    .to_string()
}

/// **Produkčná postupnosť** bez HTTP: tvar → brána → aplikácia
/// (vzor ops test; log sa tým appendne cez `apply_op` a projekcia sedí).
fn submit(shared: &SharedStore, op: &str, author_hex: &str, record_byte: u8) {
    let parsed = finance::parse_op(op).expect("tvar operácie musí platiť");
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let limits = ModuleLimits::default();
    finance::gate_op(s.read_conn(), &parsed, author_hex, true, &limits)
        .unwrap_or_else(|e| panic!("brána zamietla {op}: {}", e.reason));
    finance::apply_op(s.read_conn(), &parsed, &RecordHash([record_byte; 32]))
        .unwrap_or_else(|e| panic!("apply zlyhal pre {op}: {e}"));
}

// --- fixná výstroj testu ----------------------------------------------------
//
// `stock_id`/`trade_id`/`lot_id` nosí operácia (na rozdiel od majetkov,
// kde id generuje uzol) — preto sú fixné UUID a čísla v testoch aj
// fixtúrach sú stabilné bez aliasovania.

const STOCK: &str = "f0f0f001-0000-4000-8000-000000000001";
const TRADE1: &str = "f0f0f001-0000-4000-8000-000000000011";
const LOT1: &str = "f0f0f001-0000-4000-8000-000000000021";
const TRADE2: &str = "f0f0f001-0000-4000-8000-000000000012";
const LOT2: &str = "f0f0f001-0000-4000-8000-000000000022";
const FAKE_STOCK: &str = "00000000-0000-4000-8000-0000000000ee";

/// Kniha + investičný účet + akcia + **dva nákupy** + **jedna cena**,
/// všetko cez opy. Vráti `(book_id, token, owner_hex, account_id)`.
async fn seeded_book(app: &axum::Router, shared: &SharedStore, name: &str) -> (String, String, String, String) {
    let (book_id, token, owner_hex) = book_rest(app, shared, name).await;
    let ucet = make_account(app, &token, &book_id, "Brokerka", "investment", "EUR").await;

    submit(
        shared,
        &op_json(
            "e1e1e001-0000-4000-8000-000000000001",
            "stock_create",
            &book_id,
            &owner_hex,
            json!({"stock_id": STOCK, "account_id": ucet, "name": "ACME Industries", "symbol": "ACME", "opened_on": "2026-01-05"}),
        ),
        &owner_hex,
        1,
    );
    submit(
        shared,
        &op_json(
            "e1e1e002-0000-4000-8000-000000000002",
            "trade_buy",
            &book_id,
            &owner_hex,
            json!({"trade_id": TRADE1, "lot_id": LOT1, "stock_id": STOCK, "date": "2026-02-01", "units": "100.0", "unit_price": "10.50", "commission_minor": 500}),
        ),
        &owner_hex,
        2,
    );
    submit(
        shared,
        &op_json(
            "e1e1e003-0000-4000-8000-000000000003",
            "trade_buy",
            &book_id,
            &owner_hex,
            json!({"trade_id": TRADE2, "lot_id": LOT2, "stock_id": STOCK, "date": "2026-02-03", "units": "30", "unit_price": "7", "commission_minor": 0}),
        ),
        &owner_hex,
        3,
    );
    submit(
        shared,
        &op_json(
            "e1e1e004-0000-4000-8000-000000000004",
            "price_set",
            &book_id,
            &owner_hex,
            json!({"stock_id": STOCK, "date": "2026-05-01", "price": "11.250", "source": "manual"}),
        ),
        &owner_hex,
        4,
    );
    (book_id, token, owner_hex, ucet)
}

// =============================================================================
// 1) zoznam: mená kľúčov a hodnoty presne
// =============================================================================

#[tokio::test]
async fn wi350r_list_sedí_a_nederivuje_closed() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, owner_hex, ucet) = seeded_book(&app, &shared, "wi350r-list").await;

    let (status, body) = call(&app, Method::GET, &format!("/m/finance/books/{book_id}/stocks"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "zoznam: {body}");
    assert_eq!(body["count"], 1, "jediná akcia: {body}");
    let item = &body["items"][0];
    assert_eq!(item["stock_id"], STOCK);
    assert_eq!(item["name"], "ACME Industries");
    assert_eq!(item["symbol"], "ACME");
    assert_eq!(item["account_id"], ucet);
    assert_eq!(item["note"], "", "DDL default '' ide na drôt ako prázdny reťazec");
    assert_eq!(item["opened_on"], "2026-01-05");
    assert_eq!(item["created_at"], TS, "created_at berie operácia, nie hodiny (D-35)");
    assert_eq!(item["created_by"], owner_hex);
    assert_eq!(item["version"], 1, "nová akcia má version 1");
    // uzavretie NEDERIVUJEME: párnosť `version` nie je z DDL istiteľná
    // (žiadny CHECK, brána `stock_close` nekontroluje stav) — handler
    // posiela surové `version` a žiadne `closed` pole.
    assert!(item.get("closed").is_none(), "closed netvrdíme: {item}");
}

// =============================================================================
// 2) detail: poloha `units` áno, `cost_total` vynechaný
// =============================================================================

#[tokio::test]
async fn wi350r_detail_vracia_units_a_vynechava_cost_total() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _owner, _ucet) = seeded_book(&app, &shared, "wi350r-detail").await;

    let (status, body) = call(&app, Method::GET, &format!("/m/finance/books/{book_id}/stocks/{STOCK}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "detail: {body}");
    assert_eq!(body["name"], "ACME Industries");
    // `units` = 100 + 30, sčítané rust_decimal; kanonický text je "130"
    assert_eq!(body["units"], "130", "poloha: {body}");
    assert!(body["units"].is_string(), "kusy sú desatinný reťazec, nie číslo (D-35)");
    // `cost_total` z LOTov spoľahlivo nesčítať (FIFO #4840) — kľúč tam
    // nesmie byť, lebo vymyslené číslo by bola druhá pravda o náklade.
    assert!(body.get("cost_total").is_none(), "cost_total nevymýšľame: {body}");
}

// =============================================================================
// 3) obchody: dva nákupy, hodnoty počítané doménou, peniaze reťazcom
// =============================================================================

#[tokio::test]
async fn wi350r_trades_dva_nákupy_s_doménou_počítanými_hodnotami() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _owner, _ucet) = seeded_book(&app, &shared, "wi350r-trades").await;

    let (status, body) = call(&app, Method::GET, &format!("/m/finance/books/{book_id}/stocks/{STOCK}/trades"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "obchody: {body}");
    assert_eq!(body["count"], 2, "dva nákupy: {body}");
    let t1 = &body["items"][0];
    let t2 = &body["items"][1];
    // poradie (date, trade_id)
    assert_eq!(t1["trade_id"], TRADE1);
    assert_eq!(t1["date"], "2026-02-01");
    assert_eq!(t1["trade_type"], "buy");
    assert_eq!(t1["lot_id"], LOT1, "nákup nesie LOT");
    assert_eq!(t1["to_stock_id"], Value::Null, "buy vetva CHECK: to_stock_id NULL");
    // normalizovaný TEXT: "100.0" → "100", "10.50" → "10.5" (D-35)
    assert_eq!(t1["units"], "100");
    assert_eq!(t1["unit_price"], "10.5");
    // gross počíta DOMÉNA: 100 × 10.5 = 1050.00 EUR → 105000 minor
    assert_eq!(t1["gross_minor"], "105000");
    assert_eq!(t1["commission_minor"], "500");
    assert_eq!(t1["amount_minor"], Value::Null, "buy vetva CHECK: amount_minor NULL");
    assert_eq!(t1["created_at"], TS);
    // D-68: peniaze na drôte reťazec, nikdy JSON číslo
    assert!(t1["gross_minor"].is_string(), "gross je reťazec: {t1}");
    assert!(t1["commission_minor"].is_string(), "commission je reťazec: {t1}");
    assert!(t1["unit_price"].is_string(), "cena je reťazec: {t1}");

    assert_eq!(t2["trade_id"], TRADE2);
    assert_eq!(t2["units"], "30");
    assert_eq!(t2["unit_price"], "7");
    assert_eq!(t2["gross_minor"], "21000", "30 × 7 = 210.00 EUR → 21000 minor");
    assert_eq!(t2["commission_minor"], "0");
    assert_eq!(t2["lot_id"], LOT2);
}

// =============================================================================
// 4) história cien
// =============================================================================

#[tokio::test]
async fn wi350r_prices_držia_kanonický_text() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _owner, _ucet) = seeded_book(&app, &shared, "wi350r-prices").await;

    let (status, body) = call(&app, Method::GET, &format!("/m/finance/books/{book_id}/stocks/{STOCK}/prices"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "ceny: {body}");
    assert_eq!(body["count"], 1, "jedna cena: {body}");
    let p = &body["items"][0];
    assert_eq!(p["date"], "2026-05-01");
    // "11.250" sa ukladá normalizované → "11.25" a na drôt ide TEXT
    assert_eq!(p["price"], "11.25");
    assert!(p["price"].is_string(), "cena je reťazec, nie číslo (D-35)");
    assert_eq!(p["source"], "manual");
    assert_eq!(p["provider"], Value::Null, "manual cena nesmie mať provider");
    assert_eq!(p["created_at"], TS);
}

// =============================================================================
// 5) 404: kód rozhoduje (D-127), nie veta
// =============================================================================

#[tokio::test]
async fn wi350r_nečlen_404_book_not_found_na_všetkých_štyroch() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _token, _owner, _ucet) = seeded_book(&app, &shared, "wi350r-out").await;
    let (cudzí_id, cudzí_token) = make_session(&shared, "wi350r-cudzinec", &[&seed_for("wi350r-cudzinec")]);
    let _ = cudzí_id;

    for path in [
        format!("/m/finance/books/{book_id}/stocks"),
        format!("/m/finance/books/{book_id}/stocks/{STOCK}"),
        format!("/m/finance/books/{book_id}/stocks/{STOCK}/prices"),
        format!("/m/finance/books/{book_id}/stocks/{STOCK}/trades"),
    ] {
        let (status, body) = call(&app, Method::GET, &path, Some(&cudzí_token), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "nečlen {path}: {body}");
        assert_eq!(body["code"], "book_not_found", "kód pre {path}: {body}");
    }
}

#[tokio::test]
async fn wi350r_neexistujúca_akcia_404_stock_not_found() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _owner, _ucet) = seeded_book(&app, &shared, "wi350r-fake").await;

    for path in [
        format!("/m/finance/books/{book_id}/stocks/{FAKE_STOCK}"),
        format!("/m/finance/books/{book_id}/stocks/{FAKE_STOCK}/prices"),
        format!("/m/finance/books/{book_id}/stocks/{FAKE_STOCK}/trades"),
    ] {
        let (status, body) = call(&app, Method::GET, &path, Some(&token), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "fake {path}: {body}");
        assert_eq!(body["code"], "stock_not_found", "kód pre {path}: {body}");
    }
}

#[tokio::test]
async fn wi350r_akcia_z_inej_knihy_je_404_a_nie_500() {
    let shared = store();
    let app = router_with(shared.clone());
    // Kniha A: plne osadená (akcia STOCK). `op_id` je globálne unikátny
    // (`fin_applied_op`), preto kniha B nevzniká druhým `seeded_book`
    // s tými istými id — staviam ju ručne s vlastnými id.
    let (book_a, token_a, _owner_a, _ucet_a) = seeded_book(&app, &shared, "wi350r-kniznica-a").await;
    let (book_b, token_b, owner_b) = book_rest(&app, &shared, "wi350r-kniznica-b").await;
    let ucet_b = make_account(&app, &token_b, &book_b, "Brokerka B", "investment", "EUR").await;
    let stock_b = "f0f0f002-0000-4000-8000-000000000001";
    submit(
        &shared,
        &op_json(
            "e2e2e001-0000-4000-8000-000000000001",
            "stock_create",
            &book_b,
            &owner_b,
            json!({"stock_id": stock_b, "account_id": ucet_b, "name": "Beta Corp", "opened_on": "2026-01-06"}),
        ),
        &owner_b,
        9,
    );
    // vlastná akcia v A je 200 (membership sedí) — kontrola, že 404 nižšie
    // nepochádza z rozbitnej cesty
    let (status, body) = call(&app, Method::GET, &format!("/m/finance/books/{book_a}/stocks/{STOCK}"), Some(&token_a), None).await;
    assert_eq!(status, StatusCode::OK, "vlastná akcia v A: {body}");
    // akcia z B (jej UUID) v ceste A: A je moja kniha (membership sedí),
    // akcia tam nepatrí → 404 `stock_not_found`, nie 500 a nie 403.
    for path in [
        format!("/m/finance/books/{book_a}/stocks/{stock_b}"),
        format!("/m/finance/books/{book_a}/stocks/{stock_b}/prices"),
        format!("/m/finance/books/{book_a}/stocks/{stock_b}/trades"),
    ] {
        let (status, body) = call(&app, Method::GET, &path, Some(&token_a), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "cudzia akcia {path}: {body}");
        assert_eq!(body["code"], "stock_not_found", "kód pre {path}: {body}");
    }
}

// =============================================================================
// 6) Čitateľ číta (čítanie = require_member, nie rola)
// =============================================================================

#[tokio::test]
async fn wi350r_čitateľ_číta_všetky_štyri_cesty() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner_token, _owner, _ucet) = seeded_book(&app, &shared, "wi350r-reader").await;
    let citatel = add_member_with_token(&app, &shared, &owner_token, &book_id, "wi350r-citatel", "reader").await;

    for path in [
        format!("/m/finance/books/{book_id}/stocks"),
        format!("/m/finance/books/{book_id}/stocks/{STOCK}"),
        format!("/m/finance/books/{book_id}/stocks/{STOCK}/prices"),
        format!("/m/finance/books/{book_id}/stocks/{STOCK}/trades"),
    ] {
        let (status, body) = call(&app, Method::GET, &path, Some(&citatel), None).await;
        assert_eq!(status, StatusCode::OK, "čitateľ {path}: {body}");
    }
}

// =============================================================================
// 7) kontraktové fixtúry (D-69) — generuje ich tento test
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

/// Aliasuje len nestále hodnoty (UUID účtu, hex autora). Mená kľúčov,
/// TYPY (peniaze/kusy reťazcom) a strojové kódy aliasované nie sú —
/// presne tie kontrakt strážia (D-68/D-127).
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

/// Fixtúry tvoria **živé odpovede** handlerov (celý router, oneshot), nie
/// rukopis. `created_at` je pevné `TS` (operácia, nie hodiny), `stock_id`/
/// `trade_id`/`lot_id` nosí operácia → fixné; aliasujú sa len uzlom
/// generované hodnoty (`account_id`, `created_by`).
#[tokio::test]
async fn wi350r_fixtury_stocks_read_d69() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, owner_hex, ucet) = seeded_book(&app, &shared, "wi350r-fixtury").await;
    let pairs: Vec<(String, String)> = vec![
        (ucet.clone(), "<account_id>".into()),
        (owner_hex.clone(), "<created_by>".into()),
    ];

    let (status, list) = call(&app, Method::GET, &format!("/m/finance/books/{book_id}/stocks"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "list fixture: {list}");
    write_or_compare("stocks_list.json", &normalize_json(&list, &alias_refs(&pairs)));

    let (status, detail) = call(&app, Method::GET, &format!("/m/finance/books/{book_id}/stocks/{STOCK}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "detail fixture: {detail}");
    assert!(detail["units"].is_string(), "kusy reťazcom (D-35): {detail}");
    write_or_compare("stock_detail.json", &normalize_json(&detail, &alias_refs(&pairs)));

    let (status, prices) = call(&app, Method::GET, &format!("/m/finance/books/{book_id}/stocks/{STOCK}/prices"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "prices fixture: {prices}");
    write_or_compare("stock_prices.json", &normalize_json(&prices, &alias_refs(&pairs)));

    let (status, trades) = call(&app, Method::GET, &format!("/m/finance/books/{book_id}/stocks/{STOCK}/trades"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "trades fixture: {trades}");
    assert!(trades["items"][0]["gross_minor"].is_string(), "peniaze reťazcom (D-68): {trades}");
    write_or_compare("stock_trades.json", &normalize_json(&trades, &alias_refs(&pairs)));

    // 404 obálka: pevné UUID → deterministická bez aliasovania;
    // prefix `error_` drží konvenciu (stráž wi310), kód `stock_not_found`
    // je to, podľa čoho sa klient rozhoduje (D-127).
    let (status, e) = call(&app, Method::GET, &format!("/m/finance/books/{book_id}/stocks/{FAKE_STOCK}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "fake fixture: {e}");
    assert_eq!(e["code"], "stock_not_found", "strojový kód: {e}");
    write_or_compare("error_stock_not_found.json", &e);
}

// =============================================================================
// 8) **WI 431 N2:** chyba DB pri zozname je 500, nie zoznam s markerom
// =============================================================================

/// `call`, ale telo vracia **surové** — nekódovaná 500 ide na drôt ako
/// plain-text (`api.rs:365`) a `call` by na nej panikáril na „nie JSON“.
async fn call_raw(
    app: &axum::Router,
    method: Method,
    path: &str,
    token: Option<&str>,
) -> (StatusCode, String) {
    let mut builder = Request::builder().method(method.clone()).uri(path);
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    let req = builder.body(Body::empty()).unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// Unit test `stock_read_rozlisi_chybu_db_od_chybajuceho_riadku`
/// (`rest_stocks.rs`) hrá tu istú scénu na spojení bez schémy. Cez HTTP je
/// jej ekvivalentom fault injection: knižnica aj membership sú živé (brána
/// `require_member` prejde), ale `fin_stock` už nie je — listový dopyt
/// preto reálne zlyhá na `no such table`, nič sa nepredstiera. Pôvodný
/// 1 + N kód by tu mohol ticho vrátiť zoznam s markerom bez mena; po WI 431
/// N2 je to jeden dopyt, ktorý pri chybe schémy padne na 500.
#[tokio::test]
async fn wi350r_list_s_chybou_db_vrati_500_a_nie_marek_bez_mena() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _owner, _ucet) = seeded_book(&app, &shared, "wi350r-dberr").await;

    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute("DROP TABLE fin_stock", [])
            .expect("drop fin_stock (fault injection)");
    }

    let (status, text) = call_raw(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/stocks"),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "chyba DB pri zozname: {text}");
    // nekódovaná 500 (konvencia, `db_err` → `ApiError::new`): žiadny
    // strojový kód — D-127 stráž prechádza len kódované obálky — a žiadny
    // zoznam: `items` by tvrdilo, že kniha má akcie, o ktorých uzol nevie
    assert!(!text.contains("\"code\""), "nekódovaná 500 nesmie niesť strojový kód: {text}");
    assert!(!text.contains("\"items\""), "zoznam s markerom bez mena je klamstvo: {text}");
    assert!(text.contains("no such table"), "500 musí niesť skutočnú chybu DB: {text}");
}
