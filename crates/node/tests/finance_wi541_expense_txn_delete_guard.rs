#![cfg(feature = "module-finance")]
//! **WI 541 (F20-G):** `txn_delete` (kôš) na transakcii odvodenenej z výdavku
//! je **zakázaný** — guard v `accounts::gate` s hlasným kódom
//! `expense_txn_delete_guarded` (409).
//!
//! Kontext (D-174 / WI 303): schválený výdavok dovŕšený prahom appendne
//! `txn_create` do logu (`completing_movement_op`, sonda `tx_id.is_none()`),
//! väzba = pointer `fin_expense.tx_id`. Kôš takej transakcie by nechá pointer
//! visieť a výdavok v stave `approved` — nekonzistentný dvojzmysel. Karta 541
//! vyžaduje guard + rozhodnutie o stave výdavku po zrušení.
//!
//! **Rozhodnutie (zdokumentované na karte #6608):** varianta **BLOCK** — kôš
//! na odvodenej transakcii sa odmietne; obnova z koša (`trashed_on: null`)
//! ostáva povolená (legacy transakcie v koši zo starého správania — odblokovanie
//! nekonzistenciu nevytvára, rieši ju). Zrušenie preplatenia vedie cez
//! `expense_update → status 'cancelled'` (terminálny stav), nie cez zmazanie
//! pohybu. Invariant „maximálne jeden pohyb na výdavok, navždy" zostáva pravda
//! bez predefinície.
//!
//! Testy (vzor harnessu `finance_wi303_replay_policy_stability.rs`):
//! 1. kôš odvodenej transakcie → 409 `expense_txn_delete_guarded`, výdavok
//!    ostáva `approved`, pointer celistvý, pohyb v účtovníctve (1 riadok);
//! 2. druhý kôš → tentýž kód (idempotentné odmietnutie);
//! 3. rebuild replay stabilný po odmietnutom koši (checksum == rebuild, vzor WI 303);
//! 4. obnova legacy transakcie z koša (priamo SQL do koša) → 200 (guard ju neprepáža);
//! 5. kôš **neodvodenej** (manuálnej) transakcie → 200 (guard neprepáža cudzie).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- harness (prekopírované z `finance_wi303_replay_policy_stability.rs`) -----

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi541-test-media")),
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
    let json: Value = if bytes.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(e) => {
                let text = String::from_utf8_lossy(&bytes).to_string();
                panic!("nie JSON pre {method} {path} (status {status}): {e} :: {text}");
            }
        }
    };
    (status, json)
}

async fn book(app: &axum::Router, shared: &SharedStore, name: &str) -> (String, String, String) {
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
        token,
        to_hex(&owner_id),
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
    body["account_id"].as_str().unwrap().to_string()
}

fn expenses_url(book_id: &str) -> String {
    format!("/m/finance/books/{book_id}/expenses")
}

async fn create_expense(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    amount_minor: i64,
    purpose: &str,
) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &expenses_url(book_id),
        Some(token),
        Some(json!({
            "amount_minor": amount_minor,
            "currency": "EUR",
            "purpose": purpose,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "vydavok: {resp}");
    assert_eq!(resp["expense"]["status"], "pending", "čerstvý výdavok je pending: {resp}");
    resp["expense_id"].as_str().unwrap().to_string()
}

async fn approve(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    expense_id: &str,
    body: Value,
) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/expenses/{expense_id}/approve"),
        Some(token),
        Some(body),
    )
    .await
}

async fn get_expense(app: &axum::Router, token: &str, book_id: &str, expense_id: &str) -> Value {
    let (status, body) = call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/expenses/{expense_id}"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "detail vydavku: {body}");
    body
}

fn tx_rows(shared: &SharedStore, book_id: &str) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let mut stmt = s
        .read_conn()
        .prepare_cached("SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1")
        .unwrap();
    stmt.query_row((book_id,), |r| r.get::<_, i64>(0)).unwrap()
}

/// Zloží setup: kniha + manažér + účet + výdavok dovŕšený jedným schválením
/// (default `required_approvers = 1`) → odvodená transakcia s pointerom
/// `fin_expense.tx_id`. Vráti `(book_id, owner_token, approver_token, account,
/// expense_id, derived_tx_id)`.
async fn setup_derived(
    app: &axum::Router,
    shared: &SharedStore,
    name: &str,
) -> (String, String, String, String, String, String) {
    let (book_id, owner, _hex) = book(app, shared, name).await;
    let approver = add_member(app, shared, &owner, &book_id, &format!("{name}-appr"), "manager").await;
    let account = make_account(app, &owner, &book_id, "Pokladna").await;
    let expense_id = create_expense(app, &owner, &book_id, 2_500, "servis auta").await;
    let (st, resp) = approve(
        app,
        &approver,
        &book_id,
        &expense_id,
        json!({"decision": "approved", "account_id": account}),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "schválenie 1/1 musí dovŕšiť: {resp}");
    let detail = get_expense(app, &owner, &book_id, &expense_id).await;
    assert_eq!(detail["status"], "approved", "výdavok po schválení: {detail}");
    let tx_id = detail["tx_id"].as_str().unwrap().to_string();
    assert!(!tx_id.is_empty(), "dovŕšené schválenie MUSÍ mať pohyb (tx_id): {detail}");
    assert_eq!(tx_rows(shared, &book_id), 1, "presne jeden pohyb");
    (book_id, owner, approver, account, expense_id, tx_id)
}

fn delete_url(book_id: &str, tx_id: &str) -> String {
    format!("/m/finance/books/{book_id}/transactions/{tx_id}")
}

fn restore_url(book_id: &str, tx_id: &str) -> String {
    format!("/m/finance/books/{book_id}/transactions/{tx_id}/restore")
}

// --- 1. kôš odvodenej transakcie je zakázaný --------------------------------

#[tokio::test]
async fn wi541_kos_odvodenej_transakcie_zamietnuty_409() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, _appr, _acc, expense_id, tx_id) = setup_derived(&app, &shared, "wi541-block").await;

    let (status, body) = call(&app, Method::DELETE, &delete_url(&book_id, &tx_id), Some(&owner), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "kôš odvodenej transakcie musí byť 409: {body}");
    assert_eq!(
        body["code"], "expense_txn_delete_guarded",
        "hlasný kód stráže (D-64): {body}"
    );

    // Výdavok ostáva `approved`, pointer celistvý, pohyb v účtovníctve.
    let detail = get_expense(&app, &owner, &book_id, &expense_id).await;
    assert_eq!(detail["status"], "approved", "výdavok nesmie zmeniť stav: {detail}");
    assert_eq!(detail["tx_id"], tx_id, "pointer ostáva (väzba celá): {detail}");
    assert_eq!(tx_rows(&shared, &book_id), 1, "pohyb musí byť stále v účtovníctve");
}

// --- 2. druhý kôš je idempotentne odmietnuté (tentýž kód) -------------------

#[tokio::test]
async fn wi541_druhy_kos_tentyz_kod() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, _appr, _acc, _expense_id, tx_id) = setup_derived(&app, &shared, "wi541-idem").await;

    let (st1, b1) = call(&app, Method::DELETE, &delete_url(&book_id, &tx_id), Some(&owner), None).await;
    let (st2, b2) = call(&app, Method::DELETE, &delete_url(&book_id, &tx_id), Some(&owner), None).await;
    assert_eq!(st1, StatusCode::CONFLICT, "prvý kôš: {b1}");
    assert_eq!(st2, StatusCode::CONFLICT, "druhý kôš: {b2}");
    assert_eq!(b1["code"], "expense_txn_delete_guarded", "prvý kód: {b1}");
    assert_eq!(b2["code"], "expense_txn_delete_guarded", "druhý kód (identický): {b2}");
    assert_eq!(tx_rows(&shared, &book_id), 1, "ani jeden kôš neprebehol");
}

// --- 3. rebuild replay stabilný po odmietnutom koši (vzor WI 303) ------------

#[tokio::test]
async fn wi541_rebuild_stabilny_po_zamietnutom_kosi() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, _appr, _acc, _expense_id, tx_id) = setup_derived(&app, &shared, "wi541-rebuild").await;

    let zivy_pred = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        node::modules::finance::book_checksum(s.read_conn(), &book_id).unwrap()
    };

    // Odmietnutý kôš nesmie nič zmeniť (brána odmietne pred aplikáciou).
    let (status, _body) = call(&app, Method::DELETE, &delete_url(&book_id, &tx_id), Some(&owner), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "kôš odmietnutý: {status}");

    let zivy_po = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        node::modules::finance::book_checksum(s.read_conn(), &book_id).unwrap()
    };
    assert_eq!(zivy_pred, zivy_po, "odmietnutá operácia nesmie zmeniť živú projekciu");

    let rebuilt = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        node::modules::finance::rebuild_projection(&mut s, &book_id).unwrap()
    };
    assert_eq!(zivy_po, rebuilt, "živá projekcia = rebuild z logu (doktrína WI 267/303)");
    assert_eq!(tx_rows(&shared, &book_id), 1, "pohyb prežil rebuild");
}

// --- 4. obnova legacy transakcie z koša je povolená (guard ju neprepáža) ----

#[tokio::test]
async fn wi541_obnova_legacy_z_kosa_povolena() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, _appr, _acc, _expense_id, tx_id) = setup_derived(&app, &shared, "wi541-restore").await;

    // Legacy simulácia: transakcia sa dostane do koša priamo SQL (pred guardom by
    // tam bola); obnova cez REST musí prejsť (guard platí len pre kôš).
    {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.read_conn()
            .execute(
                &format!(
                    "UPDATE fin_transaction SET trashed_on = '2026-01-01' WHERE book_id = '{book_id}' AND tx_id = '{tx_id}'"
                ),
                [],
            )
            .unwrap();
    }

    let (status, body) = call(&app, Method::POST, &restore_url(&book_id, &tx_id), Some(&owner), None).await;
    assert_eq!(status, StatusCode::OK, "obnova legacy z koša musí prejsť: {body}");
}

// --- 5. kôš NEodvodenej (manuálnej) transakcie funguje (regresia) -----------

#[tokio::test]
async fn wi541_kos_neodvodenej_transakcie_funguje() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, _hex) = book(&app, &shared, "wi541-manual").await;
    let account = make_account(&app, &owner, &book_id, "Pokladna").await;

    // Manuálna transakcia (žiadny výdavok — pointer `fin_expense.tx_id` na ňu
    // neukazuje) → guard na ňu nájde None → kôš prejde.
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&owner),
        Some(json!({"account_id": account, "date": "2026-01-15", "amount": "10.00"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "manuálna transakcia: {resp}");
    let tx_id = resp["tx_id"].as_str().unwrap().to_string();

    let (status, body) = call(&app, Method::DELETE, &delete_url(&book_id, &tx_id), Some(&owner), None).await;
    assert_eq!(status, StatusCode::OK, "kôš neodvodenej transakcie musí prejsť: {body}");
}