#![cfg(feature = "module-finance")]
//! **WI 187 / D-126 (#2232):** poradie kontrol v bráne je zmluva, nie
//! náhoda. Triedy chýb a ich statusy (záväzné pre všetky operácie):
//!
//! 1. **tvar požiadavky** — 400 (formulárová) alebo 422 (sémantický tvar,
//!    napr. XOR polí `category_and_split`);
//! 2. **existencia referencie** — 404 `*_not_found`;
//! 3. **použiteľnosť referencie** — 422 (`category_trashed`,
//!    `payee_inactive`, `plan_currency`);
//! 4. **konflikt so stavom knihy** — 409 (verzia, zámok obdobia, duplicita).
//!
//! **Prvá zlyhaná kontrola vyhráva** — chyba z neskoršej vrstvy nesmie
//! zakryť skoršiu. Request naraz tvarovo aj referenčne zlý → **tvarová**
//! chyba, nie 404. Toto uzamkol už 130!109 (WI 186) pre
//! `category_and_split` vs. neexistujúcu kategóriu; tento súbor robí
//! pravidlo menovite testovaným (WI 187) a pridáva ďalšie dvojice:
//! tvar vs. neznámy príjemca, existencia vs. použiteľnosť.
//!
//! Účtovný knižničný detail: `account_row` sa číta skôr než tvar sumy,
//! lebo škála `amount` je definovaná menou účtu — ide o údajovú závislosť,
//! nie o porušenie pravidla (pravidlo platí pre kontroly nezávislé od
//! načítaného riadka).
//!
//! Harness je zhodný s `finance_wi188_error_fixtures.rs` /
//! `finance_wi186_category_exists.rs`, aby sa diff čítal ako diff.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi188_error_fixtures.rs`) -----------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi187-order-test-media")),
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

fn seed_for(label: &str) -> [u8; 32] {
    let mut s = [0u8; 32];
    for (i, b) in label.bytes().enumerate() {
        s[i % 32] ^= b;
    }
    s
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
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    let v: Value = serde_json::from_slice(&bytes).unwrap_or_else(|_| {
        panic!("neplatná JSON odpoveď na {method} {path}: {}", String::from_utf8_lossy(&bytes))
    });
    (status, v)
}

async fn book(app: &axum::Router, shared: &SharedStore, name: &str) -> (String, [u8; 32], String) {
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
    assert_eq!(status, StatusCode::CREATED, "kniha sa má vytvoriť: {resp}");
    (
        resp["book"]["book_id"].as_str().unwrap().to_string(),
        owner_id,
        token,
    )
}

async fn book_with_account(
    app: &axum::Router,
    shared: &SharedStore,
    name: &str,
) -> (String, String, String, String, String) {
    let (book_id, _owner, token) = book(app, shared, name).await;
    let txns = format!("/m/finance/books/{book_id}/transactions");
    let cats = format!("/m/finance/books/{book_id}/categories");
    let (_s, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(&token),
        Some(json!({"name": "Účet", "type": "checking", "currency": "EUR"})),
    )
    .await;
    let acc = body["account_id"].as_str().unwrap().to_string();
    (book_id, token, acc, txns, cats)
}

fn uid(i: u32) -> String {
    format!("{:08x}-0e84-41d4-a716-446655{:06x}", i, i)
}

async fn make_category(
    app: &axum::Router,
    token: &str,
    cats: &str,
    name: &str,
    parent_id: Option<&str>,
) -> String {
    let mut body = json!({"name": name, "kind": "expense"});
    if let Some(p) = parent_id {
        body["parent_id"] = json!(p);
    }
    let (status, resp) = call(app, Method::POST, cats, Some(token), Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "kategoria {name}: {resp}");
    resp["category_id"].as_str().unwrap().to_string()
}

// --- (1) tvar porazí NEEXISTUJÚCU referenciu (D-126, nadväzuje na 130!109)

/// `txn_create`: request naraz **tvarovo zlý** (top-level `category_id` +
/// nenulové `splits` = XOR) aj **referenčne zlý** (neexistujúca kategória).
/// Vyhráva **tvar** — 400 `category_and_split`, nie 404 `category_not_found`.
/// Bez tohto by neznáma kategória zatajila chybný tvar: klient by dostal 404
/// na request, ktorý by bol zamietnutý aj s existujúcou kategóriou.
#[tokio::test]
async fn wi187_d126_tvar_porazi_neexistujucu_referenciu_txn_create() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_book_id, token, acc, txns, _cats) = book_with_account(&app, &shared, "wi187-o1").await;

    let (status, body) = call(
        &app,
        Method::POST,
        &txns,
        Some(&token),
        Some(json!({
            "account_id": acc,
            "date": "2026-10-01",
            "amount": "10.00",
            "category_id": uid(0x1871), // NEEXISTUJE — keby referencia rozhodla prv, bolo by 404
            "splits": [{"amount": "6.00"}, {"amount": "4.00"}],
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "tvar (XOR) musí vyhrať pred 404 neexistujúcej kategórie: {body}"
    );
    assert_eq!(body["code"].as_str(), Some("category_and_split"), "{body}");
}

/// To isté pri `txn_update` — WI 186 posunulo XOR pred referencie na oboch
/// cestách; test zamyká, že sa posun nezabudne pri ďalšej zmene brány.
#[tokio::test]
async fn wi187_d126_tvar_porazi_neexistujucu_referenciu_txn_update() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_book_id, token, acc, txns, cats) = book_with_account(&app, &shared, "wi187-o2").await;
    let c = make_category(&app, &token, &cats, "Doprava", None).await;
    let (status, body) = call(
        &app,
        Method::POST,
        &txns,
        Some(&token),
        Some(json!({"account_id": acc, "date": "2026-10-02", "amount": "7.00", "category_id": c})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "výchozí zápis: {body}");
    let tx = body["tx_id"].as_str().unwrap().to_string();

    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("{txns}/{tx}"),
        Some(&token),
        Some(json!({
            "category_id": uid(0x1872), // NEEXISTUJE
            "splits": [{"amount": "4.00"}, {"amount": "3.00"}],
            "expected_version": 1,
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "tvar (XOR) musí vyhrať pred 404 aj pri zmene: {body}"
    );
    assert_eq!(body["code"].as_str(), Some("category_and_split"), "{body}");
}

/// Tvar porazí aj **druhú** neexistujúcu referenciu: `payee_id` neznámy +
/// `category_id` neznámy + XOR. Vyhráva tvar — ani jeden 404 nesmie
/// zakryť chybný tvar dopytu.
#[tokio::test]
async fn wi187_d126_tvar_porazi_neexistujucu_prijemcu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_book_id, token, acc, txns, _cats) = book_with_account(&app, &shared, "wi187-o3").await;

    let (status, body) = call(
        &app,
        Method::POST,
        &txns,
        Some(&token),
        Some(json!({
            "account_id": acc,
            "date": "2026-10-03",
            "amount": "10.00",
            "payee_id": uid(0x1873),    // NEEXISTUJE
            "category_id": uid(0x1874), // NEEXISTUJE
            "splits": [{"amount": "6.00"}, {"amount": "4.00"}],
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "tvar (XOR) musí vyhrať pred 404 príjemcu aj kategórie: {body}"
    );
    assert_eq!(body["code"].as_str(), Some("category_and_split"), "{body}");
}

// --- (2) existencia referencie porazí jej použiteľnosť --------------------

/// `txn_create`: `payee_id` **neexistuje** (404 existencia) a `category_id`
/// **existuje, ale je v koši** (422 použiteľnosť). Vyhráva existencia —
/// 404 `payee_not_found`, nie 422 `category_trashed`. D-126: referencia,
/// ktorá nie je, sa hodnotí skôr než tá, ktorá je ale nepoužiteľná.
#[tokio::test]
async fn wi187_d126_existencia_porazi_pouzitelnu_referenciu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_book_id, token, acc, txns, cats) = book_with_account(&app, &shared, "wi187-o4").await;
    let c = make_category(&app, &token, &cats, "Dovoz", None).await;
    // kategória sa najprv použije, až potom ide do koša — inak by test
    // meral existenciu, nie použiteľnosť
    let (status, resp) = call(
        &app,
        Method::POST,
        &txns,
        Some(&token),
        Some(json!({"account_id": acc, "date": "2026-10-04", "amount": "12.50", "category_id": c})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "použitie pred košom: {resp}");
    let (status, resp) = call(
        &app,
        Method::DELETE,
        &format!("{cats}/{c}?on=2026-10-05"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "zrušenie kategórie: {resp}");

    let (status, body) = call(
        &app,
        Method::POST,
        &txns,
        Some(&token),
        Some(json!({
            "account_id": acc,
            "date": "2026-10-06",
            "amount": "9.90",
            "payee_id": uid(0x1875), // NEEXISTUJE — existencia
            "category_id": c,        // existuje, ale v koši — použiteľnosť
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "neznámy príjemca (existencia) musí vyhrať nad košom (použiteľnosť): {body}"
    );
    assert_eq!(body["code"].as_str(), Some("payee_not_found"), "{body}");
}

// --- (3) statusy D-126 sú zmluva aj samostatne ----------------------------

/// Samotné zjednotenie: „referencia existuje, ale je nepoužiteľná“ = **422**
/// pre obe rodiny — `category_trashed` (D-125) aj `payee_inactive` (D-126,
/// predtým 409). Test stojí vedľa `wi187_d126_*`, lebo práve táto dvojica
/// bola predmetom rozhodnutia #2232; podrobnosti fixtúr píše
/// `finance_wi188_error_fixtures.rs`.
#[tokio::test]
async fn wi187_d126_nepouzitelna_referencia_su_422_obojako() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, acc, txns, cats) = book_with_account(&app, &shared, "wi187-o5").await;
    let payees = format!("/m/finance/books/{book_id}/payees");

    // príjemca: existuje → zrušíme → nové priradenie = 422 payee_inactive
    let (status, resp) = call(
        &app,
        Method::POST,
        &payees,
        Some(&token),
        Some(json!({"name": "Dodavatelia"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prijemca: {resp}");
    let p = resp["payee_id"].as_str().unwrap().to_string();
    let (status, resp) = call(&app, Method::DELETE, &format!("{payees}/{p}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "zrusenie prijemcu: {resp}");
    let (status, body) = call(
        &app,
        Method::POST,
        &txns,
        Some(&token),
        Some(json!({"account_id": acc, "date": "2026-10-07", "amount": "9.00", "payee_id": p})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "payee_inactive je 422 (D-126): {body}");
    assert_eq!(body["code"].as_str(), Some("payee_inactive"), "{body}");

    // kategória: existuje → koš → nové priradenie = 422 category_trashed
    let c = make_category(&app, &token, &cats, "Služby", None).await;
    let (status, resp) = call(
        &app,
        Method::POST,
        &txns,
        Some(&token),
        Some(json!({"account_id": acc, "date": "2026-10-08", "amount": "5.00", "category_id": c})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "použitie pred košom: {resp}");
    let (status, resp) = call(
        &app,
        Method::DELETE,
        &format!("{cats}/{c}?on=2026-10-09"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "zrusenie kategorie: {resp}");
    let (status, body) = call(
        &app,
        Method::POST,
        &txns,
        Some(&token),
        Some(json!({"account_id": acc, "date": "2026-10-10", "amount": "5.00", "category_id": c})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "category_trashed je 422: {body}");
    assert_eq!(body["code"].as_str(), Some("category_trashed"), "{body}");
}
