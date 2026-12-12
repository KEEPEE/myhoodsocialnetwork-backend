#![cfg(feature = "module-finance")]
//! **WI 210 (D-130, WI 6 #2421):** abeceda práv pre `GET …/dashboard` (WI 64)
//! a `GET …/transactions/report` (WI 65) — testovaný kontrakt, nie sľub.
//!
//! Rozhodnutie D-130 žiada, aby obe routy mali záznam v `ROUTES` +
//! `REST_RIGHTS` s právom podľa existujúcej abecedy a **test 403 pre rolu
//! bez práva**. Stav v `main` (overené priamo v tabuľkách):
//!
//! * `ROUTES`: `transactions/report` aj `dashboard` stoja od MR **130!121**
//!   (WI 203, squash `394bfd939`) — riadky 730/731.
//! * `REST_RIGHTS`: obe s `Authenticated` (riadky 967-978) — **existujúca
//!   abeceda práv knihy**: uzol overí reláciu (prihlásenie), vnútroknihové
//!   role stráži matica `role_allows` v module. `Authenticated` je ten istý
//!   výber ako pri všetkých 67 dátových cestách modulu; siahnuť po `Perm(bit)`
//!   by bol nový druh práva, nie existujúca abeceda.
//! * ne-člen: 404 `book_not_found` — dashboard `wi64_cudzinec_dostane_404_book_not_found`,
//!   report `wi65_report_neclen_necita_book_not_found` (130!123).
//!
//! **Preč je len rolový test** — tento súbor ho pridáva. Matica
//! (`finance.rs::role_allows`, riadok `book_read`) dáva čítanie **každej**
//! role vrátane Čitateľa: pre tieto GET routy neexistuje rola bez práva,
//! 403 pri čítaní by bol fikcia. 403 v abecede existuje a funguje —
//! dôkazom je Čitateľ na zápise transakcie (`not_member`, rest_accounts.rs:647).
//! Test to zachytáva presne: najslabšia rola číta (200), zápis jej patrí
//! odoprieť (403), cudzinec je neviditeľný (404, iný súbor).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use node::api::SharedStore;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (vzor `finance_roles_f18a.rs`) ---------------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi210-test-media")),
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

/// Pridaj člena cez REST a vráti jeho token.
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

/// Založ účet, pridaj ho do knihy s rolou a vráť jeho token.
async fn account_with_role(
    app: &axum::Router,
    shared: &SharedStore,
    owner_token: &str,
    book_id: &str,
    username: &str,
    role: &str,
) -> String {
    add_member(app, shared, owner_token, book_id, username, role).await
}

// ---------------------------------------------------------------------------
// 1) Čitateľ (najslabšia rola) ČÍTA obe routy — matica `book_read`
//    dovoľuje čítanie každej roli; 403 pri čítaní neexistuje.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi210_reader_cita_dashboard_a_report() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = create_book_as(&app, &shared, "d130-owner").await;
    let reader = account_with_role(&app, &shared, &owner, &book_id, "d130-reader", "reader").await;

    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/dashboard?month=2026-11"),
        Some(&reader),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "Čitateľ, dashboard: {body}");

    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions/report?group_by=month"),
        Some(&reader),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "Čitateľ, report: {body}");
}

// ---------------------------------------------------------------------------
// 2) 403 pre rolu bez práva existuje a meria sa tou istou maticou —
//    Čitateľ nesmie zapisovať transakcie (`not_member`, rest_accounts.rs:647).
//    Tam, kde matica čítanie dovoľuje (dashboard/report), 403 nie je.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi210_reader_zapis_transakcie_dostane_403_not_member() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = create_book_as(&app, &shared, "d130w-owner").await;
    let reader = account_with_role(&app, &shared, &owner, &book_id, "d130w-reader", "reader").await;

    // účet na zapisovanie potrebuje kniha; založí ho vlastník (template
    // `empty` nevytvára výchozí účet — vzor `finance_wi64_dashboard.rs`)
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(&owner),
        Some(json!({"name": "Hotovosť", "type": "checking", "currency": "EUR"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "účet: {body}");
    let account_id = body["account_id"].as_str().expect("účet existuje").to_string();

    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&reader),
        Some(json!({
            "account_id": account_id,
            "amount": "1.00",
            "date": "2026-11-27",
            "note": "test"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "Čitateľ, zápis: {body}");
    assert_eq!(body["code"].as_str(), Some("not_member"), "{body}");
}

// ---------------------------------------------------------------------------
// 3) Práva routy sú DEKLAROVANÉ presne tak, ako ich stráž na main vyžaduje —
//    statický kontrolný test bez servera: čítací kontrakt sa nesmie ticho
//    prepnúť na `Public` (otvorená cesta) ani zmiznúť z tabuliek.
// ---------------------------------------------------------------------------

#[test]
fn wi210_dashboard_a_report_su_deklarovane_authenticated() {
    use myhsn_core::modules::{declared_right, RestRight};
    for path in [
        "/m/finance/books/{b}/dashboard",
        "/m/finance/books/{b}/transactions/report",
    ] {
        assert!(
            node::modules::finance::ROUTES
                .iter()
                .any(|(p, m)| *p == path && *m == axum::http::Method::GET),
            "routa {path} musí byť v ROUTES"
        );
        let right = declared_right(node::modules::finance::REST_RIGHTS, path, "GET")
            .unwrap_or_else(|| panic!("routa {path} musí mať záznam v REST_RIGHTS"));
        assert_eq!(
            right,
            RestRight::Authenticated,
            "{path}: právo musí zostať Authenticated (abeceda práv knihy)"
        );
    }
}
