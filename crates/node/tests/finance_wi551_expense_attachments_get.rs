#![cfg(feature = "module-finance")]
//! **WI 551:** čítacia cesta `GET /m/finance/books/{b}/expenses/{id}/attachments`
//! — zrkadlí `rest_attachments::list_body` nad `fin_expense_attachment` (V27,
//! WI 532), filtrovanú na výdavok. Kontrakt pre FE 533 (AC2: zobrazenie
//! bločekov výdavku v schvaľovacej fronte).
//!
//! Testy (mená sú dôkaz):
//! 1. `wi551_get_list_live_default_format` — default view (live), tvar riadku
//!    (11 polí, `url` = `/media/{media_id}`, `mime` nienull, `size`/`created_at`/
//!    `version` i64, `trashed_on` null), `created_by` = uploader, `count`.
//! 2. `wi551_include_trashed` — default trash skrýva; `include_trashed=1` zobrazí
//!    (s nastaveným `trashed_on`).
//! 3. `wi551_limit` — `limit=2` oreže; bez neho semuanya.
//! 4. `wi551_expense_not_found` — neexistujúci výdavok → 404 `expense_not_found`.
//! 5. `wi551_nonmember_404` — nečlen → 404 `book_not_found` (fail-closed).
//!
//! Vzor harnessu: `finance_wi532_expense_attachment.rs` — pomôcky sú zámerne
//! identické (integrčné testy sa nesmú navzájom dependovať).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::store::Store;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

// --- helpery (vzor finance_wi532_expense_attachment.rs) ---

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn media_dir(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("myhsn-wi551-{name}-media"))
}

fn router_with(shared: SharedStore, name: &str) -> axum::Router {
    router_with_cfg(shared, name, node::modules::ModulesConfig::default())
}

fn router_with_cfg(
    shared: SharedStore,
    name: &str,
    cfg: node::modules::ModulesConfig,
) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(media_dir(name)),
        node::calls::CallsState::off(shared.clone()),
        &node::cors::HttpConfig::default(),
        std::sync::Arc::new(node::roles::AuthConfig::default()),
        cfg,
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

async fn post_media(app: &axum::Router, token: &str, payload: &[u8]) -> String {
    let req = Request::builder()
        .method(Method::POST)
        .uri("/media")
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/octet-stream")
        .body(Body::from(payload.to_vec()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED, "upload media");
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    v["id"].as_str().unwrap().to_string()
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

fn q_text(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> Option<String> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    match s.read_conn().query_row(sql, p, |r| r.get::<_, Option<String>>(0)) {
        Ok(v) => v,
        Err(rusqlite::Error::QueryReturnedNoRows) => None,
        Err(e) => panic!("dotaz {sql}: {e}"),
    }
}

/// Založ knihu RESTom; vráti `(book_id, channel_hex, owner_hex, token)`.
async fn book(
    app: &axum::Router,
    shared: &SharedStore,
    name: &str,
) -> (String, String, String, String) {
    let seed = seed_for(&format!("owner-{name}"));
    let (owner_id, token) = make_session(shared, &format!("owner-{name}"), &[&seed]);
    let (status, resp) = call(
        app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        Some(json!({"name": name, "template": "empty"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha: {resp}");
    (
        resp["book"]["book_id"].as_str().unwrap().to_string(),
        resp["channel"].as_str().unwrap().to_string(),
        to_hex(&owner_id),
        token,
    )
}

/// Vytvorí výdavok; vráti `expense_id`.
async fn make_expense(app: &axum::Router, token: &str, book_id: &str) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/expenses"),
        Some(token),
        Some(json!({
            "amount_minor": 50_00,
            "currency": "EUR",
            "purpose": "blocek test",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "vydavok: {body}");
    body["expense_id"].as_str().unwrap().to_string()
}

/// Nahrá blob a viaže ho na výdavok; vráti `attachment_id` (generuje ho uzol).
async fn upload_and_attach_shared(
    app: &axum::Router,
    shared: &SharedStore,
    token: &str,
    book_id: &str,
    expense_id: &str,
    bytes: &[u8],
    name: &str,
) -> String {
    let media_id = post_media(app, token, bytes).await;
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/expenses/{expense_id}/attachments"),
        Some(token),
        Some(json!({"media_id": media_id, "name": name, "mime": "application/pdf"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "expense_attachment_add {name}: {body}");
    let book_s = book_id.to_string();
    let name_s = name.to_string();
    q_text(
        shared,
        "SELECT attachment_id FROM fin_expense_attachment WHERE book_id = ?1 AND name = ?2",
        &[&book_s, &name_s],
    )
    .unwrap_or_else(|| panic!("riadok fin_expense_attachment po add {name}"))
}

// ===========================================================================
// 1) default view (live) + tvar riadku pre FE 533
// ===========================================================================

#[tokio::test]
async fn wi551_get_list_live_default_format() {
    let shared = store();
    let app = router_with(shared.clone(), "wi551-list");
    let (book_id, _channel, owner_hex, token) = book(&app, &shared, "wi551-list").await;
    let expense_id = make_expense(&app, &token, &book_id).await;
    let a1 =
        upload_and_attach_shared(&app, &shared, &token, &book_id, &expense_id, b"aaa", "one.pdf").await;
    let a2 =
        upload_and_attach_shared(&app, &shared, &token, &book_id, &expense_id, b"bbbb", "two.pdf").await;

    let path = format!("/m/finance/books/{book_id}/expenses/{expense_id}/attachments");
    let (status, body) = call(&app, Method::GET, &path, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "GET list: {body}");
    assert_eq!(body["count"].as_i64(), Some(2), "count=2: {body}");
    let items = body["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    for it in items {
        assert!(it["attachment_id"].is_string(), "attachment_id string: {it}");
        assert_eq!(
            it["expense_id"].as_str(),
            Some(expense_id.as_str()),
            "expense_id: {it}"
        );
        let media_id = it["media_id"].as_str().unwrap();
        assert_eq!(
            it["url"].as_str(),
            Some(format!("/media/{media_id}").as_str()),
            "url = /media/{{media_id}}: {it}"
        );
        assert!(it["name"].is_string(), "name: {it}");
        assert!(it["mime"].is_string(), "mime NOT NULL: {it}");
        assert!(it["size"].is_i64(), "size i64: {it}");
        assert!(it["created_at"].is_i64(), "created_at i64: {it}");
        assert_eq!(
            it["created_by"].as_str(),
            Some(owner_hex.as_str()),
            "created_by = uploader: {it}"
        );
        assert!(it["version"].is_i64(), "version i64: {it}");
        assert!(it["trashed_on"].is_null(), "live trashed_on null: {it}");
    }
    let mut ids: Vec<&str> = items
        .iter()
        .map(|it| it["attachment_id"].as_str().unwrap())
        .collect();
    ids.sort();
    let mut expected = vec![a1.as_str(), a2.as_str()];
    expected.sort();
    assert_eq!(ids, expected, "množina attachment_id");
}

// ===========================================================================
// 2) include_trashed — default skrýva koš, `include_trashed=1` zobrazí
// ===========================================================================

#[tokio::test]
async fn wi551_include_trashed() {
    let shared = store();
    let app = router_with(shared.clone(), "wi551-trash");
    let (book_id, _channel, _owner, token) = book(&app, &shared, "wi551-trash").await;
    let expense_id = make_expense(&app, &token, &book_id).await;
    let a1 =
        upload_and_attach_shared(&app, &shared, &token, &book_id, &expense_id, b"ccc", "t.pdf").await;
    let base = format!("/m/finance/books/{book_id}/expenses/{expense_id}/attachments");

    let (status, body) = call(&app, Method::GET, &base, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"].as_i64(), Some(1), "1 live: {body}");

    // Trash (vlastník = requester/manažér, výdavok nie je schválený → DELETE
    // prejde bránou; D-36: je to trash, nie delete).
    let (status, body) = call(&app, Method::DELETE, &format!("{base}/{a1}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "trash: {body}");

    // Default koš skrýva.
    let (status, body) = call(&app, Method::GET, &base, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"].as_i64(), Some(0), "default skrýva trash: {body}");

    // `include_trashed=1` koš zobrazí (s nastaveným `trashed_on`).
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("{base}?include_trashed=1"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"].as_i64(), Some(1), "include_trashed=1 vidí trash: {body}");
    let it = &body["items"][0];
    assert!(it["trashed_on"].as_i64().is_some(), "trashed_on nastavený: {it}");
}

// ===========================================================================
// 3) limit — `limit=2` oreže, bez neho semuanya
// ===========================================================================

#[tokio::test]
async fn wi551_limit() {
    let shared = store();
    let app = router_with(shared.clone(), "wi551-limit");
    let (book_id, _channel, _owner, token) = book(&app, &shared, "wi551-limit").await;
    let expense_id = make_expense(&app, &token, &book_id).await;
    for i in 0..3u8 {
        upload_and_attach_shared(
            &app,
            &shared,
            &token,
            &book_id,
            &expense_id,
            &[i; 10],
            &format!("l{i}.pdf"),
        )
        .await;
    }
    let base = format!("/m/finance/books/{book_id}/expenses/{expense_id}/attachments");

    let (status, body) = call(&app, Method::GET, &format!("{base}?limit=2"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"].as_i64(), Some(2), "limit=2: {body}");
    assert_eq!(body["items"].as_array().unwrap().len(), 2);

    let (status, body) = call(&app, Method::GET, &base, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"].as_i64(), Some(3), "bez limitu všetky 3: {body}");
}

// ===========================================================================
// 4) neexistujúci výdavok → 404 `expense_not_found` (rovnaký kód ako brána)
// ===========================================================================

#[tokio::test]
async fn wi551_expense_not_found() {
    let shared = store();
    let app = router_with(shared.clone(), "wi551-404e");
    let (book_id, _channel, _owner, token) = book(&app, &shared, "wi551-404e").await;
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/expenses/neexistuje/attachments"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "404: {body}");
    assert_eq!(
        body["code"].as_str(),
        Some("expense_not_found"),
        "hlasny kod: {body}"
    );
}

// ===========================================================================
// 5) nečlen → 404 `book_not_found` (fail-closed, rovnaká konvencia ako
//    `list_expenses` / ostatné finance čítania)
// ===========================================================================

#[tokio::test]
async fn wi551_nonmember_404() {
    let shared = store();
    let app = router_with(shared.clone(), "wi551-404b");
    let (book_id, _channel, _owner, token) = book(&app, &shared, "wi551-404b").await;
    let expense_id = make_expense(&app, &token, &book_id).await;
    // Používateľ, ktorý NIE je členom knihy.
    let stranger = seed_for("wi551-stranger");
    let (_sid, stranger_token) = make_session(&shared, "wi551-stranger", &[&stranger]);
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/expenses/{expense_id}/attachments"),
        Some(&stranger_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "nečlen 404: {body}");
    assert_eq!(
        body["code"].as_str(),
        Some("book_not_found"),
        "fail-closed kod: {body}"
    );
}