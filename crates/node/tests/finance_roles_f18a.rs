#![cfg(feature = "module-finance")]
//! **F18a+ (MYHSN-76):** matica 5 rolí v knihe podľa doc 1018 §4
//! (Vlastník/Správca/Účtovník/Člen/Čitateľ = `owner`/`manager`/
//! `accountant`/`member`/`reader`) — pozitívne aj negatívne testy pre
//! každú rolu × každú akciu tohto rezu:
//!
//! - **čítanie** (kniha/nastavenia/členovia): všetkých 5 rolí,
//! - **nastavenia knihy (update)**: owner + manager; ostatní 403
//!   `not_manager` (nový dôvod),
//! - **členstvo (add/remove)**: owner + manager; manager nesiahne na
//!   ownera (`cannot_touch_owner`), owner nesám seba (`owner_immutable`);
//! - **prevod vlastníctva (`owner-transfer`)**: len owner; manager/
//!   accountant/member/reader 403 `not_owner`, cieľ mimo knihy
//!   `not_member_target`, prevod na seba `owner_self_transfer`;
//! - **zakladať knihu**: hociktorý aktívny účet (matika vládne vnútri
//!   knihy) — zakladateľ je ownerom svojej novej knihy,
//! - **migrácia v2**: legacy `editor`/`viewer` → `member`/`reader`
//!   (TEXT→TEXT), normalizácia aj pri WS apply (rebuild = migrovaný stav).
//!
//! Per-účet povolenia (`member`/`reader`) a stĺpce transakcie/účty/
//! export/mazanie **nie sú tento rez** — účty prídu až neskôr (TODO v
//! `finance::role_allows`).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use futures::{SinkExt, StreamExt};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::modules::Module;
use myhsn_core::record::{from_hex, to_hex, Envelope, NodeStamp, Payload};
use myhsn_core::seq::ChannelId;
use myhsn_core::wire::{
    self, Ack, Header, Hello, HelloWatermark, MsgType, REJECT_RECORD, WIRE_VERSION,
};
use node::api::SharedStore;
use node::modules::finance;
use node::store::Store;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};
use tower::ServiceExt; // oneshot

// --- helpery (kópia zo `finance_f18a.rs` — samostatný testovací kôš) --------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-f18a-roles-media")),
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
    (acc.id, to_hex(&token))
}

async fn call(
    app: &axum::Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        builder = builder.header("Authorization", format!("Bearer {t}"));
    }
    if body.is_some() {
        builder = builder.header("Content-Type", "application/json");
    }
    let req = builder
        .body(match body {
            Some(v) => Body::from(v.to_string()),
            None => Body::empty(),
        })
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("telo odpovede");
    let json: Value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, json)
}

/// Kniha cez REST (author = owner); vráti `(book_id, owner token)`.
async fn create_book_as(
    app: &axum::Router,
    shared: &SharedStore,
    username: &str,
) -> (String, String) {
    let (_acc, token) = make_session(shared, username, &[]);
    let (status, resp) = call(
        app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        Some(json!({"name": format!("Kniha {username}"), "template": "empty"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha: {resp}");
    (resp["book"]["book_id"].as_str().unwrap().to_string(), token)
}

/// Pridaj člena cez REST a vráti jeho `(account id, token)`.
async fn add_member(
    app: &axum::Router,
    shared: &SharedStore,
    owner_token: &str,
    book_id: &str,
    username: &str,
    role: &str,
) -> ([u8; 32], String) {
    let (id, token) = make_session(shared, username, &[]);
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(owner_token),
        Some(json!({"account": username, "role": role})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "member {username} ({role}): {body}"
    );
    (id, token)
}

fn uuid(n: u8) -> String {
    format!("{:02x}0e8400-e29b-41d4-a716-4466554400{:02x}", n, n)
}

fn op_value(op_id: &str, op_type: &str, book_id: &str, by: &str, data: Value) -> Value {
    json!({
        "op_id": op_id,
        "type": op_type,
        "book_id": book_id,
        "ts": now() as i64,
        "by": by,
        "data": data,
    })
}

// --- WS klient (minimálna kópia zo `finance_f18a.rs`) -----------------------

const RECV_TIMEOUT: Duration = Duration::from_secs(2);
type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn spawn_server() -> (SocketAddr, SharedStore) {
    let shared = store();
    let media_rt =
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-f18a-roles-ws-media"));
    let app = node::build_router(shared.clone(), media_rt);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (addr, shared)
}

struct Client {
    sink: futures::stream::SplitSink<WsStream, Message>,
    stream: futures::stream::SplitStream<WsStream>,
}

impl Client {
    async fn connect(addr: SocketAddr) -> Self {
        let (ws, _resp) = connect_async(format!("ws://{addr}/ws")).await.unwrap();
        let (sink, stream) = ws.split();
        Self { sink, stream }
    }

    async fn send(&mut self, msg_type: MsgType, payload: &[u8]) {
        let header = Header {
            version: WIRE_VERSION,
            msg_type: msg_type as u8,
            channel: 0,
            len: payload.len() as u32,
        };
        self.sink
            .send(Message::Binary(wire::encode_frame(&header, payload).into()))
            .await
            .unwrap();
    }

    async fn frame(&mut self) -> (u8, Vec<u8>) {
        loop {
            let msg = tokio::time::timeout(RECV_TIMEOUT, self.stream.next())
                .await
                .expect("timeout: sprava nedosla v casovom okne")
                .expect("stream sa zavrel predcasne")
                .expect("chyba WebSocket");
            match msg {
                Message::Binary(bytes) => {
                    let (hdr, payload) = wire::decode_frame(&bytes).expect("platny frame");
                    return (hdr.msg_type, payload.to_vec());
                }
                Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => continue,
                other => panic!("neocekavana sprava: {other:?}"),
            }
        }
    }

    async fn hello(&mut self, watermarks: Vec<HelloWatermark>) -> myhsn_core::wire::HelloAck {
        self.send(
            MsgType::Hello,
            &wire::encode_hello(&Hello {
                proto_min: 0,
                proto_max: 0,
                caps: vec!["sync".to_string()],
                watermarks,
                session: None,
            }),
        )
        .await;
        let (msg_type, payload) = self.frame().await;
        assert_eq!(
            msg_type,
            MsgType::HelloAck as u8,
            "na Hello cakame HelloAck"
        );
        wire::decode_hello_ack(&payload).unwrap()
    }

    async fn expect_ack(&mut self) -> Ack {
        loop {
            let (msg_type, payload) = self.frame().await;
            match MsgType::from_u8(msg_type) {
                Some(MsgType::Record)
                | Some(MsgType::RoleUpdate)
                | Some(MsgType::ChannelRoleUpdate) => continue,
                Some(MsgType::Ack) => return wire::decode_ack(&payload).unwrap(),
                other => panic!("cakany Ack, prisiel typ {other:?}"),
            }
        }
    }

    async fn expect_reject(&mut self) -> u16 {
        loop {
            let (msg_type, payload) = self.frame().await;
            match MsgType::from_u8(msg_type) {
                Some(MsgType::Ack)
                | Some(MsgType::Record)
                | Some(MsgType::RoleUpdate)
                | Some(MsgType::ChannelRoleUpdate) => continue,
                Some(MsgType::Reject) => return wire::decode_reject(&payload).unwrap().code,
                other => panic!("cakany Reject, prisiel typ {other:?}"),
            }
        }
    }
}

/// `fin.op` obálka tak, ako ju posiela klient (poradie doplní uzol).
fn fin_envelope(seed: &[u8; 32], channel: ChannelId, op: &Value) -> Vec<u8> {
    Envelope::build(
        seed,
        &Payload::FinOp { op: op.to_string() },
        NodeStamp::new(channel, 0, 0, [0u8; 32]),
        b"",
        None,
    )
    .encode()
}

fn hex32(hex: &str) -> ChannelId {
    let raw = from_hex(hex).unwrap();
    let mut id = [0u8; 32];
    id.copy_from_slice(&raw);
    id
}

// --- migrácia 3→5 (TEXT→TEXT, čitateľná späť) -------------------------------

/// **Migrácia v2:** staré DB s `editor`/`viewer` prejde na kanonické
/// `member`/`reader`; `owner` sa nemení. Kódy zostávajú TEXT — žiadne
/// číselné mapovanie. Simulujeme upgrade: binárka v1 → dáta → binárka v2.
#[test]
fn roles_migration_v2_maps_legacy_codes() {
    let mut s = Store::open_in_memory().unwrap();
    let migrations = finance::FINANCE.migrations();
    // stará binárka: len migrácia v1
    assert_eq!(
        s.apply_module_migrations("finance", 1, &migrations[..1])
            .unwrap(),
        1
    );
    {
        let conn = s.module_conn();
        for (hex, role) in [
            ("aa".repeat(32), "editor"),
            ("bb".repeat(32), "viewer"),
            ("cc".repeat(32), "owner"),
        ] {
            conn.execute(
                "INSERT INTO fin_member (book_id, public_key_hex, role) VALUES (?1, ?2, ?3)",
                rusqlite::params!["b1", hex, role],
            )
            .unwrap();
        }
    }
    // nová binárka: privolá zvyšné migrácie — v2 a od F18c (MYHSN-78) aj v3.
    // Očakávanie viaže na `FIN_SCHEMA_VERSION`, nie na pevné číslo: inak by
    // každá budúca migrácia modulu rozbila tento test, hoci jej správanie
    // je správne.
    assert_eq!(
        s.apply_module_migrations("finance", finance::FIN_SCHEMA_VERSION, &migrations)
            .unwrap(),
        finance::FIN_SCHEMA_VERSION,
        "migrácie sa musia aplikovať presne po verziu, ktorú pozná binárka"
    );
    let roles: Vec<String> = s
        .module_conn()
        .prepare("SELECT role FROM fin_member WHERE book_id = 'b1' ORDER BY public_key_hex")
        .unwrap()
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        roles,
        vec![
            "member".to_string(),
            "reader".to_string(),
            "owner".to_string()
        ],
        "editor→member, viewer→reader, owner ostáva (TEXT→TEXT)"
    );
}

// --- matica: čítanie ---------------------------------------------------------

/// **Čítanie (kniha, nastavenia, členovia):** všetkých 5 rolí je člen →
/// 200; nečlen → 404 `book_not_found` (existenciu netvrdíme).
#[tokio::test]
async fn roles_matrix_read_all_five_roles() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner_token) = create_book_as(&app, &shared, "c-majitel").await;
    let mut tokens = vec![owner_token.clone()];
    for role in ["manager", "accountant", "member", "reader"] {
        let (_id, token) = add_member(
            &app,
            &shared,
            &owner_token,
            &book_id,
            &format!("c-{role}"),
            role,
        )
        .await;
        tokens.push(token);
    }
    for (i, token) in tokens.iter().enumerate() {
        for path in [
            format!("/m/finance/books/{book_id}"),
            format!("/m/finance/books/{book_id}/settings"),
            format!("/m/finance/books/{book_id}/members"),
        ] {
            let (status, body) = call(&app, Method::GET, &path, Some(token), None).await;
            assert_eq!(status, StatusCode::OK, "clen #{i} {path}: {body}");
        }
    }
    let (_acc, outsider) = make_session(&shared, "c-cudzinec", &[]);
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/settings"),
        Some(&outsider),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["code"], json!("book_not_found"));
}

// --- matica: nastavenia (read je vyššie, tu update) --------------------------

/// **Nastavenia (update):** owner a manager 200; accountant/member/reader
/// 403 `not_manager` (nový dôvod matice); nečlen 404.
#[tokio::test]
async fn roles_matrix_settings_update() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner_token) = create_book_as(&app, &shared, "s-majitel").await;
    let (_mid, manager_token) = add_member(
        &app,
        &shared,
        &owner_token,
        &book_id,
        "s-spravca",
        "manager",
    )
    .await;
    let (_aid, accountant_token) = add_member(
        &app,
        &shared,
        &owner_token,
        &book_id,
        "s-ucetnik",
        "accountant",
    )
    .await;
    let (_memid, member_token) =
        add_member(&app, &shared, &owner_token, &book_id, "s-clen", "member").await;
    let (_rid, reader_token) =
        add_member(&app, &shared, &owner_token, &book_id, "s-citatel", "reader").await;
    let (_oid, outsider) = make_session(&shared, "s-cudzinec", &[]);

    let settings_uri = format!("/m/finance/books/{book_id}/settings");
    // pozitívne: owner aj manager (každý posun verziu o 1)
    let mut version = 1i64;
    for token in [&owner_token, &manager_token] {
        let (status, body) = call(
            &app,
            Method::PUT,
            &settings_uri,
            Some(token),
            Some(json!({"expected_version": version, "date_format": "DD.MM.YYYY"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "owner/manager: {body}");
        version += 1;
    }
    // negatívne: zvyšné tri role → 403 not_manager
    for token in [&accountant_token, &member_token, &reader_token] {
        let (status, body) = call(
            &app,
            Method::PUT,
            &settings_uri,
            Some(token),
            Some(json!({"expected_version": version, "date_format": "YYYY-MM-DD"})),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["code"], json!("not_manager"));
    }
    // nečlen: 404 (nie 403 — existenciu cudzej knihy netvrdíme)
    let (status, body) = call(
        &app,
        Method::PUT,
        &settings_uri,
        Some(&outsider),
        Some(json!({"expected_version": version, "date_format": "YYYY-MM-DD"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["code"], json!("book_not_found"));
}

// --- matica: členstvo ---------------------------------------------------------

/// **Add:** owner a manager 201 (manager smie pridať aj managera);
/// accountant/member/reader 403 `not_manager`; rola `owner` cez add →
/// 400 `invalid_role` (owner sa mení len prevodom).
#[tokio::test]
async fn roles_matrix_member_add() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner_token) = create_book_as(&app, &shared, "a-majitel").await;
    let (_mid, manager_token) = add_member(
        &app,
        &shared,
        &owner_token,
        &book_id,
        "a-spravca",
        "manager",
    )
    .await;
    let (_aid, accountant_token) = add_member(
        &app,
        &shared,
        &owner_token,
        &book_id,
        "a-ucetnik",
        "accountant",
    )
    .await;
    let (_memid, member_token) =
        add_member(&app, &shared, &owner_token, &book_id, "a-clen", "member").await;
    let (_rid, reader_token) =
        add_member(&app, &shared, &owner_token, &book_id, "a-citatel", "reader").await;

    let members_uri = format!("/m/finance/books/{book_id}/members");
    // manager prida ďalšieho člena (rovnaká právo ako owner — stĺpec "členovia")
    make_session(&shared, "a-dalsi", &[]);
    let (status, body) = call(
        &app,
        Method::POST,
        &members_uri,
        Some(&manager_token),
        Some(json!({"account": "a-dalsi", "role": "member"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "manager add: {body}");
    // owner prida managera (najvyššia priraditeľná rola)
    make_session(&shared, "a-druhy-spravca", &[]);
    let (status, body) = call(
        &app,
        Method::POST,
        &members_uri,
        Some(&owner_token),
        Some(json!({"account": "a-druhy-spravca", "role": "manager"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "owner add manager: {body}");
    // negatívne: accountant/member/reader
    for token in [&accountant_token, &member_token, &reader_token] {
        let (status, body) = call(
            &app,
            Method::POST,
            &members_uri,
            Some(token),
            Some(json!({"account": "a-dalsi", "role": "reader"})),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["code"], json!("not_manager"));
    }
    // rola `owner` nie je priraditeľná (prevod vlastníctva je iný op)
    make_session(&shared, "a-novy-owner", &[]);
    let (status, body) = call(
        &app,
        Method::POST,
        &members_uri,
        Some(&owner_token),
        Some(json!({"account": "a-novy-owner", "role": "owner"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], json!("invalid_role"));
}

/// **Remove:** owner odomocní člena; manager odomocní accountanta aj
/// sám seba (odchod), ale **nie ownera** → 409 `cannot_touch_owner`
/// (nový dôvod); owner sám seba → 409 `owner_immutable`;
/// accountant/member/reader → 403 `not_manager`.
#[tokio::test]
async fn roles_matrix_member_remove() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner_token) = create_book_as(&app, &shared, "r-majitel").await;
    let owner_id = shared
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .resolve_account("r-majitel")
        .unwrap()
        .unwrap()
        .id;
    let (manager_id, manager_token) = add_member(
        &app,
        &shared,
        &owner_token,
        &book_id,
        "r-spravca",
        "manager",
    )
    .await;
    let (accountant_id, accountant_token) = add_member(
        &app,
        &shared,
        &owner_token,
        &book_id,
        "r-ucetnik",
        "accountant",
    )
    .await;
    let (member_id, member_token) =
        add_member(&app, &shared, &owner_token, &book_id, "r-clen", "member").await;
    let (_rid, reader_token) =
        add_member(&app, &shared, &owner_token, &book_id, "r-citatel", "reader").await;

    // negatívne najprv (kým obete žijú): accountant/member/reader nesmú odomocniť
    for token in [&accountant_token, &member_token, &reader_token] {
        let (status, body) = call(
            &app,
            Method::DELETE,
            &format!("/m/finance/books/{book_id}/members/{}", to_hex(&member_id)),
            Some(token),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["code"], json!("not_manager"));
    }
    // manager nesiahne na ownera
    let (status, body) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/members/{}", to_hex(&owner_id)),
        Some(&manager_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], json!("cannot_touch_owner"));
    // owner sám seba: owner_immutable (matika: owner sa neda odomocnit)
    let (status, body) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/members/{}", to_hex(&owner_id)),
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], json!("owner_immutable"));
    // pozitívne: owner odomocní membera; manager odomocní accountanta
    let (status, body) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/members/{}", to_hex(&member_id)),
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "owner remove member: {body}");
    let (status, body) = call(
        &app,
        Method::DELETE,
        &format!(
            "/m/finance/books/{book_id}/members/{}",
            to_hex(&accountant_id)
        ),
        Some(&manager_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "manager remove accountant: {body}");
    // manager smie odísť sám (owner v knihe ostáva)
    let (status, body) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/members/{}", to_hex(&manager_id)),
        Some(&manager_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "manager odchod: {body}");
}

// --- matica: prevod vlastníctva -------------------------------------------------

/// **Owner-transfer:** len owner. Po prevode: cieľ je owner (mení nastavenia),
/// bývalý owner je manager (mení členov, ale už nedokáže ďalší prevod →
/// 403 `not_owner`). Manager/accountant/member/reader prevod nespustia
/// (403 `not_owner`); cieľ mimo knihy → 409 `not_member_target`;
/// neexistujúci účet → 404 `account_not_found`; prevod na seba →
/// 409 `owner_self_transfer` (nový dôvod).
#[tokio::test]
async fn roles_matrix_owner_transfer() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner_token) = create_book_as(&app, &shared, "t-majitel").await;
    let owner_id = shared
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .resolve_account("t-majitel")
        .unwrap()
        .unwrap()
        .id;
    let (_mid, manager_token) = add_member(
        &app,
        &shared,
        &owner_token,
        &book_id,
        "t-spravca",
        "manager",
    )
    .await;
    let (_aid, accountant_token) = add_member(
        &app,
        &shared,
        &owner_token,
        &book_id,
        "t-ucetnik",
        "accountant",
    )
    .await;
    let (member_id, member_token) =
        add_member(&app, &shared, &owner_token, &book_id, "t-clen", "member").await;
    let (_rid, reader_token) =
        add_member(&app, &shared, &owner_token, &book_id, "t-citatel", "reader").await;
    let (_oid, outsider) = make_session(&shared, "t-cudzinec", &[]);

    let transfer_uri = format!("/m/finance/books/{book_id}/owner-transfer");
    // negatívne: všetky role okrem ownera
    for token in [
        &manager_token,
        &accountant_token,
        &member_token,
        &reader_token,
    ] {
        let (status, body) = call(
            &app,
            Method::POST,
            &transfer_uri,
            Some(token),
            Some(json!({"account": "t-clen"})),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["code"], json!("not_owner"));
    }
    // nečlen: 404 (cudzince neprezradíme knihu)
    let (status, body) = call(
        &app,
        Method::POST,
        &transfer_uri,
        Some(&outsider),
        Some(json!({"account": "t-clen"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["code"], json!("book_not_found"));
    // cieľ nie je člen → 409 not_member_target; neexistujúci účet → 404
    make_session(&shared, "t-mimo-knihy", &[]);
    let (status, body) = call(
        &app,
        Method::POST,
        &transfer_uri,
        Some(&owner_token),
        Some(json!({"account": "t-mimo-knihy"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], json!("not_member_target"));
    let (status, body) = call(
        &app,
        Method::POST,
        &transfer_uri,
        Some(&owner_token),
        Some(json!({"account": "neexistuje-xyz"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["code"], json!("account_not_found"));
    // prevod na seba → 409 owner_self_transfer
    let (status, body) = call(
        &app,
        Method::POST,
        &transfer_uri,
        Some(&owner_token),
        Some(json!({"account": "t-majitel"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], json!("owner_self_transfer"));

    // pozitívne: owner prevedie na člena
    let (status, body) = call(
        &app,
        Method::POST,
        &transfer_uri,
        Some(&owner_token),
        Some(json!({"account": "t-clen"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "prevod: {body}");
    assert_eq!(body["new_owner_hex"], json!(to_hex(&member_id)));
    assert_eq!(body["previous_owner_role"], json!("manager"));

    // projekcia: cieľ owner, bývalý owner manager
    let (_s, members) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&member_token),
        None,
    )
    .await;
    let rows = members["members"].as_array().unwrap();
    let role_of = |hex: [u8; 32]| -> String {
        rows.iter()
            .find(|r| r["account_hex"] == json!(to_hex(&hex)))
            .unwrap()["role"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(role_of(member_id), "owner", "ciel je novy owner");
    assert_eq!(role_of(owner_id), "manager", "byvaly owner je manager");

    // dôsledky: nový owner mení nastavenia; bývalý (manager) mení členov,
    // ale ďalší prevod už nedokáže
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/settings"),
        Some(&member_token),
        Some(json!({"expected_version": 1, "date_format": "DD.MM.YYYY"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "novy owner settings: {body}");
    make_session(&shared, "t-dalsi", &[]);
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&owner_token),
        Some(json!({"account": "t-dalsi", "role": "reader"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "byvaly owner (manager) add: {body}"
    );
    let (status, body) = call(
        &app,
        Method::POST,
        &transfer_uri,
        Some(&owner_token),
        Some(json!({"account": "t-dalsi"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        body["code"],
        json!("not_owner"),
        "bývalý owner už neprevedie"
    );
}

// --- matica: právo založiť knihu ------------------------------------------------

/// **Zakladať knihu:** matika §4 vládne vnútri knihy, nie právu vlastniť
/// ju — hociktorý aktívny účet založí knihu a stáva sa jej ownerom. Účet,
/// ktorý je len Účtovník/Člen/Čitateľ v cudzej knihe, je ownerom tej svojej
/// (a teda v nej mení nastavenia aj členstvo).
#[tokio::test]
async fn roles_matrix_book_create_right_is_role_agnostic() {
    let shared = store();
    let app = router_with(shared.clone());
    let (foreign_id, owner_token) = create_book_as(&app, &shared, "bc-majitel").await;
    let mut low_tokens = Vec::new();
    for role in ["accountant", "member", "reader"] {
        let (_id, token) = add_member(
            &app,
            &shared,
            &owner_token,
            &foreign_id,
            &format!("bc-{role}"),
            role,
        )
        .await;
        low_tokens.push((format!("bc-{role}"), token));
    }
    for (name, token) in low_tokens {
        // založenie vlastnej knihy: 201
        let (status, resp) = call(
            &app,
            Method::POST,
            "/m/finance/books",
            Some(&token),
            Some(json!({"name": format!("Moja {name}"), "template": "family"})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{name} create: {resp}");
        let own_id = resp["book"]["book_id"].as_str().unwrap().to_string();
        assert_eq!(resp["book"]["version"], json!(1));
        // v tej svojej je owner → mení nastavenia (dôkaz, že nie je nižšia rola)
        let (status, body) = call(
            &app,
            Method::PUT,
            &format!("/m/finance/books/{own_id}/settings"),
            Some(&token),
            Some(json!({"expected_version": 1, "date_format": "DD.MM.YYYY"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{name} settings vo svojej: {body}");
        // a pridá v nej člena
        make_session(&shared, &format!("{name}-clenac"), &[]);
        let (status, body) = call(
            &app,
            Method::POST,
            &format!("/m/finance/books/{own_id}/members"),
            Some(&token),
            Some(json!({"account": format!("{name}-clenac"), "role": "member"})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{name} member: {body}");
    }
}

// --- legacy aliasy: klienti s editor/viewer nepadajú ---------------------------

/// **Backward compat:** `editor`/`viewer` sú stále akceptované na vstupe,
/// ale normalizujú sa na `member`/`reader` (odpoveď aj projekcia nesú
/// kanonické kódy matice).
#[tokio::test]
async fn roles_legacy_aliases_normalize_to_matrix_codes() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner_token) = create_book_as(&app, &shared, "lc-majitel").await;
    for (legacy, canonical) in [("editor", "member"), ("viewer", "reader")] {
        make_session(&shared, &format!("lc-{legacy}"), &[]);
        let (status, body) = call(
            &app,
            Method::POST,
            &format!("/m/finance/books/{book_id}/members"),
            Some(&owner_token),
            Some(json!({"account": format!("lc-{legacy}"), "role": legacy})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "alias {legacy}: {body}");
        assert_eq!(body["role"], json!(canonical), "odpoved kanonicky kod");
    }
    let (_s, members) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&owner_token),
        None,
    )
    .await;
    let rows = members["members"].as_array().unwrap();
    assert!(rows.iter().any(|r| r["role"] == json!("member")));
    assert!(rows.iter().any(|r| r["role"] == json!("reader")));
    assert!(!rows.iter().any(|r| r["role"] == json!("editor")));
    assert!(!rows.iter().any(|r| r["role"] == json!("viewer")));
}

// --- WS: matica pred alloc_seq (D-37) -------------------------------------------

/// **WS brány rovnakej matiky:** manager `member_add` → Ack; accountant
/// `member_add`, reader `book_settings_update`, manager `owner_transfer`
/// → Reject; owner `owner_transfer` → Ack. Tri odmietnutia **nealokujú**
/// poradie (D-37) a projekcia po WS prevode ukazuje nového ownera.
#[tokio::test]
async fn roles_ws_matrix_gating_before_alloc_seq() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());

    let owner_seed = [0x11u8; 32];
    let (owner_id, owner_token) = make_session(&shared, "w-majitel", &[&owner_seed]);
    let (status, resp) = call(
        &app,
        Method::POST,
        "/m/finance/books",
        Some(&owner_token),
        Some(json!({"name": "WS matika", "template": "empty"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha: {resp}");
    let book_id = resp["book"]["book_id"].as_str().unwrap().to_string();
    let channel_id = hex32(resp["channel"].as_str().unwrap());

    // role pridané cez REST (každá spotrebuje 1 seq: 2..=5)
    let manager_seed = [0x12u8; 32];
    let (manager_id, _mt) = make_session(&shared, "w-spravca", &[&manager_seed]);
    let accountant_seed = [0x13u8; 32];
    let (accountant_id, _at) = make_session(&shared, "w-ucetnik", &[&accountant_seed]);
    let member_seed = [0x14u8; 32];
    let (member_id, _mt2) = make_session(&shared, "w-clen", &[&member_seed]);
    let reader_seed = [0x15u8; 32];
    let (reader_id, _rt) = make_session(&shared, "w-citatel", &[&reader_seed]);
    // účet mimo knihy: cieľ legitímneho WS member_add (nesmie byť už člen)
    let (novy_id, _nt) = make_session(&shared, "w-novy", &[]);
    for (name, role) in [
        ("w-spravca", "manager"),
        ("w-ucetnik", "accountant"),
        ("w-clen", "member"),
        ("w-citatel", "reader"),
    ] {
        let (status, body) = call(
            &app,
            Method::POST,
            &format!("/m/finance/books/{book_id}/members"),
            Some(&owner_token),
            Some(json!({"account": name, "role": role})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{name}: {body}");
    }

    let mut c = Client::connect(addr).await;
    c.hello(vec![]).await;

    // 1) manager member_add → Ack (seq 6)
    let op = op_value(
        &uuid(20),
        "member_add",
        &book_id,
        &to_hex(&manager_id),
        json!({"member_hex": to_hex(&novy_id), "role": "reader"}),
    );
    c.send(
        MsgType::Record,
        &fin_envelope(&manager_seed, channel_id, &op),
    )
    .await;
    let ack = c.expect_ack().await;
    assert_eq!((ack.node_epoch, ack.node_seq), (0, 6), "manager smie add");

    // 2) accountant member_add → Reject (not_manager)
    let op = op_value(
        &uuid(21),
        "member_add",
        &book_id,
        &to_hex(&accountant_id),
        json!({"member_hex": to_hex(&reader_id), "role": "reader"}),
    );
    c.send(
        MsgType::Record,
        &fin_envelope(&accountant_seed, channel_id, &op),
    )
    .await;
    assert_eq!(
        c.expect_reject().await,
        REJECT_RECORD,
        "accountant add => Reject"
    );

    // 3) reader book_settings_update → Reject (not_manager)
    let op = json!({
        "op_id": uuid(22),
        "type": "book_settings_update",
        "book_id": book_id,
        "ts": now() as i64,
        "by": to_hex(&reader_id),
        "expected_version": 1,
        "data": {"settings": {"currency": "CZK"}},
    });
    c.send(
        MsgType::Record,
        &fin_envelope(&reader_seed, channel_id, &op),
    )
    .await;
    assert_eq!(
        c.expect_reject().await,
        REJECT_RECORD,
        "reader settings => Reject"
    );

    // 4) manager owner_transfer → Reject (not_owner)
    let op = op_value(
        &uuid(23),
        "owner_transfer",
        &book_id,
        &to_hex(&manager_id),
        json!({"member_hex": to_hex(&member_id)}),
    );
    c.send(
        MsgType::Record,
        &fin_envelope(&manager_seed, channel_id, &op),
    )
    .await;
    assert_eq!(
        c.expect_reject().await,
        REJECT_RECORD,
        "manager transfer => Reject"
    );

    // 5) owner owner_transfer → Ack; tri Rejecty nesmeli nechat dieru (seq 7)
    let op = op_value(
        &uuid(24),
        "owner_transfer",
        &book_id,
        &to_hex(&owner_id),
        json!({"member_hex": to_hex(&member_id)}),
    );
    c.send(MsgType::Record, &fin_envelope(&owner_seed, channel_id, &op))
        .await;
    let ack = c.expect_ack().await;
    assert_eq!(
        (ack.node_epoch, ack.node_seq),
        (0, 7),
        "3 odmietnutia pred alloc_seq: bez diery (D-37)"
    );

    // projekcia: WS prevod je viditeľný v REST (cieľ owner, bývalý manager)
    let (_s, members) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&owner_token),
        None,
    )
    .await;
    let rows = members["members"].as_array().unwrap();
    let role_of = |hex: [u8; 32]| -> String {
        rows.iter()
            .find(|r| r["account_hex"] == json!(to_hex(&hex)))
            .unwrap()["role"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(role_of(member_id), "owner");
    assert_eq!(role_of(owner_id), "manager");
}

// --- F18a+ (verdikt M2, pozn. 1023): WS stráže matiky, ktoré mutácia nenašla --
// REST cesty validujú cez `ASSIGNABLE_ROLES`/`canonical_role` priamo v
// handleri; WS cesta ide cez `validate_op`. Mutácie v `validate_op`
// (is_assignable_role, owner check, self-transfer) preto pôvodne PREŽILI —
// WS testy chýbali. Tu sú, vrátane kontroly projekcie po odmietnutí.

/// **Stráž 4 (mutačná kotva `is_assignable_role` → `true`):** WS
/// `member_add` s neznámou rolou musí byť Reject ešte pred `alloc_seq`
/// (`invalid_role`). Mutácia, ktorá prijme hocakú rolu, by pustila
/// `superucetnik` do projekcie. Zároveň: rola `owner` nie je priraditeľná
/// ani po WS (prevod vlastníctva je samostatný `owner_transfer`).
#[tokio::test]
async fn roles_ws_member_add_unknown_role_rejected() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let owner_seed = [0x21u8; 32];
    let (owner_id, owner_token) = make_session(&shared, "ur-majitel", &[&owner_seed]);
    let (status, resp) = call(
        &app,
        Method::POST,
        "/m/finance/books",
        Some(&owner_token),
        Some(json!({"name": "Neznama rola", "template": "empty"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha: {resp}");
    let book_id = resp["book"]["book_id"].as_str().unwrap().to_string();
    let channel_id = hex32(resp["channel"].as_str().unwrap());
    let (novy_id, _nt) = make_session(&shared, "ur-novy", &[]);

    let mut c = Client::connect(addr).await;
    c.hello(vec![]).await;

    // neznáma rola → Reject (invalid_role v validate_op)
    let op = op_value(
        &uuid(30),
        "member_add",
        &book_id,
        &to_hex(&owner_id),
        json!({"member_hex": to_hex(&novy_id), "role": "superucetnik"}),
    );
    c.send(MsgType::Record, &fin_envelope(&owner_seed, channel_id, &op))
        .await;
    assert_eq!(
        c.expect_reject().await,
        REJECT_RECORD,
        "member_add s rolou superucetnik => Reject (invalid_role)"
    );
    // rola owner nie je priraditeľná ani po WS
    let op = op_value(
        &uuid(31),
        "member_add",
        &book_id,
        &to_hex(&owner_id),
        json!({"member_hex": to_hex(&novy_id), "role": "owner"}),
    );
    c.send(MsgType::Record, &fin_envelope(&owner_seed, channel_id, &op))
        .await;
    assert_eq!(
        c.expect_reject().await,
        REJECT_RECORD,
        "member_add s rolou owner => Reject (owner sa prevadza, nepriraduje)"
    );
    // projekcia: cieľ nie je člen — odmietnutá operácia sa NESMIE aplikovať
    let (_s, members) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&owner_token),
        None,
    )
    .await;
    let rows = members["members"].as_array().unwrap();
    assert!(
        !rows.iter().any(|r| r["account_hex"] == json!(to_hex(&novy_id))),
        "odmietnutý member_add nesmel pridať člena: {members}"
    );
}

/// **Stráž 5 (mutačná kotva `if canonical_role(&target_role) == "owner"`
/// → `false` vo validate_op):** zásah do vlastníka musí odmietnuť aj WS
/// cesta — `member_remove` na ownera: manager → `cannot_touch_owner`,
/// owner sám seba → `owner_immutable`. (REST variant už kryli
/// `roles_matrix_member_remove`; mutovaná bola WS vetva, ktorá test
/// nemala.) Projekcia po oboch odmietnutiach musí mať ownera stále na
/// role `owner` — `apply_member_remove` žiadnu vlastnú stráž nemá.
#[tokio::test]
async fn roles_ws_member_remove_owner_rejected() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let owner_seed = [0x31u8; 32];
    let (owner_id, owner_token) = make_session(&shared, "oi-majitel", &[&owner_seed]);
    let (status, resp) = call(
        &app,
        Method::POST,
        "/m/finance/books",
        Some(&owner_token),
        Some(json!({"name": "Owner immutable", "template": "empty"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha: {resp}");
    let book_id = resp["book"]["book_id"].as_str().unwrap().to_string();
    let channel_id = hex32(resp["channel"].as_str().unwrap());
    let manager_seed = [0x32u8; 32];
    let (manager_id, _mt) = make_session(&shared, "oi-spravca", &[&manager_seed]);
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&owner_token),
        Some(json!({"account": "oi-spravca", "role": "manager"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "manager: {body}");

    let mut c = Client::connect(addr).await;
    c.hello(vec![]).await;

    // manager odoberá ownera → Reject (cannot_touch_owner)
    let op = op_value(
        &uuid(32),
        "member_remove",
        &book_id,
        &to_hex(&manager_id),
        json!({"member_hex": to_hex(&owner_id)}),
    );
    c.send(MsgType::Record, &fin_envelope(&manager_seed, channel_id, &op))
        .await;
    assert_eq!(
        c.expect_reject().await,
        REJECT_RECORD,
        "manager member_remove(owner) => Reject (cannot_touch_owner)"
    );
    // owner odoberá sám seba → Reject (owner_immutable)
    let op = op_value(
        &uuid(33),
        "member_remove",
        &book_id,
        &to_hex(&owner_id),
        json!({"member_hex": to_hex(&owner_id)}),
    );
    c.send(MsgType::Record, &fin_envelope(&owner_seed, channel_id, &op))
        .await;
    assert_eq!(
        c.expect_reject().await,
        REJECT_RECORD,
        "owner member_remove(seba) => Reject (owner_immutable)"
    );
    // projekcia: owner je stále v knihe na role owner (odmietnutie nesmel
    // aplikovať DELETE — apply_member_remove nemá vlastnú stráž)
    let (_s, members) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&owner_token),
        None,
    )
    .await;
    let rows = members["members"].as_array().unwrap();
    let owner_row = rows
        .iter()
        .find(|r| r["account_hex"] == json!(to_hex(&owner_id)))
        .expect("owner MUSÍ ostať v knihe po oboch odmietnutiach");
    assert_eq!(owner_row["role"], json!("owner"));
}

/// **Stráž 6 (mutačná kotva `if target == to_hex(author_account)` → `false`
/// vo validate_op):** WS `owner_transfer` na seba musí byť Reject
/// (`owner_self_transfer`). Bez stráže by `apply_owner_transfer` ownera
/// degradoval na managera a vzápätí povýšil späť (obe UPDATE sedia na 1
/// riadok → Ack) — no-op, ktorý spotrebuje seq a znečistí log. Projekcia
/// po odmietnutí: owner stále owner.
#[tokio::test]
async fn roles_ws_owner_self_transfer_rejected() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let owner_seed = [0x41u8; 32];
    let (owner_id, owner_token) = make_session(&shared, "st-majitel", &[&owner_seed]);
    let (status, resp) = call(
        &app,
        Method::POST,
        "/m/finance/books",
        Some(&owner_token),
        Some(json!({"name": "Prevod na seba", "template": "empty"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha: {resp}");
    let book_id = resp["book"]["book_id"].as_str().unwrap().to_string();
    let channel_id = hex32(resp["channel"].as_str().unwrap());

    let mut c = Client::connect(addr).await;
    c.hello(vec![]).await;

    let op = op_value(
        &uuid(34),
        "owner_transfer",
        &book_id,
        &to_hex(&owner_id),
        json!({"member_hex": to_hex(&owner_id)}),
    );
    c.send(MsgType::Record, &fin_envelope(&owner_seed, channel_id, &op))
        .await;
    assert_eq!(
        c.expect_reject().await,
        REJECT_RECORD,
        "owner_transfer na seba => Reject (owner_self_transfer)"
    );
    // projekcia: owner stále owner
    let (_s, members) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&owner_token),
        None,
    )
    .await;
    let rows = members["members"].as_array().unwrap();
    let owner_row = rows
        .iter()
        .find(|r| r["account_hex"] == json!(to_hex(&owner_id)))
        .expect("owner MUSÍ ostať v knihe");
    assert_eq!(
        owner_row["role"],
        json!("owner"),
        "self-transfer nesmel meniť rolu"
    );
}
