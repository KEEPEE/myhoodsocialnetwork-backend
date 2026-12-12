#![cfg(feature = "module-finance")]
//! **F18a (MYHSN-76):** integračné testy modulu Financie — knihy,
//! nastavenia, členstvo (D-35).
//!
//! Kritériá zo zadania, každé má svoj test:
//! - modul je registrovaný a `GET /m/finance/ping` odpovedá,
//! - **vypnutý modul** → `404 module_disabled` na **každej** ceste z
//!   `finance::ROUTES` (zoznam berieme z modulu, nie zo zoznamu testu —
//!   D-37, vzor `modules_f17a.rs`),
//! - `fin.op` (kind 15) sa pri vypnutom module odmietne **pred
//!   `alloc_seq`** — v logu kanála nevznikne diera (D-37),
//! - `POST /m/finance/books` vytvorí knihu (201), ledger kanál je
//!   **neviditeľný** (`GET /channels`, WS epochy, read-cesty 404) a
//! - `POST /channels` s `kind: ledger` je zamietnutý (400 `ledger_reserved`),
//! - šablóny `family`/`business`/`empty` prinášajú preddefinované kategórie,
//! - `PUT settings` s `expected_version` = optimistic locking (409),
//! - roly: matica 5 rolí podľa doc 1018 §4 (detail v `finance_roles_f18a.rs`);
//!   tu: `viewer`/`reader` nesmie meniť nastavenia/členstvo (REST 403
//!   `not_manager`, WS Reject), legacy `editor` sa javí ako `member`,
//! - idempotencia: rovnaký `op_id` dvakrát (rôzne razítka) → projekcia
//!   bez driftu (D-35),
//! - `currency_scale`: suma s viac desatinnými miestami, než pripúšťa
//!   mena, padá **pred** alokáciou poradia,
//! - **rebuild z logu** vráti ten istý checksum ako živá projekcia a
//!   prepíše `projection_version` (D-35: projekcia je čistá funkcia logu).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use futures::{SinkExt, StreamExt};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::{from_hex, to_hex, Envelope, NodeStamp, Payload, RecordKind};
use myhsn_core::seq::ChannelId;
use myhsn_core::wire::{
    self, Ack, Header, Hello, HelloWatermark, MsgType, REJECT_RECORD, WIRE_VERSION,
};
use node::api::SharedStore;
use node::modules::finance;
use node::store::Store;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};
use tower::ServiceExt; // oneshot

// --- helpery ---------------------------------------------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore, cfg: node::modules::ModulesConfig) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-f18a-test-media")),
        node::calls::CallsState::off(shared.clone()),
        &node::cors::HttpConfig::default(),
        std::sync::Arc::new(node::roles::AuthConfig::default()),
        cfg,
        std::sync::Arc::new(node::caps::CreateGate::new(node::caps::ChannelsConfig::default())),
    )
}

fn cfg_finance_disabled() -> node::modules::ModulesConfig {
    let mut map = HashMap::new();
    map.insert(
        "finance".to_string(),
        node::modules::ModuleEntry {
            enabled: false,
            limits: Default::default(),
        },
    );
    node::modules::ModulesConfig(map)
}

/// Fiktívny PHC retestec — REST cesty v testoch heslo neoverujú (session
/// token vytvárame priamo v úložni), Argon2 netreba platiť.
const DUMMY_PHC: &str = "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHRzYWx0c2ExMg$c2lnbmlnLXNpZ25pZ2wtc2lnbmlnbC1zaWduaWdsLXNpZ25pZ2w";

fn now() -> u64 {
    std::time::UNIX_EPOCH
        .elapsed()
        .expect("system clock")
        .as_secs()
}

/// Vytvor účet (+ attestované device kľúče zo seedov) a session token
/// priamo v úložni — `POST /login` by vyžadoval Argon2, to nie je predmet
/// týchto testov. Vráti `(account id, hex session token)`.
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

/// Vytvorí knihu cez REST a vráti `(book_id, channel hex, account id, token)`.
async fn create_book(
    app: &axum::Router,
    shared: &SharedStore,
    username: &str,
    body: Value,
) -> (Value, String, String, [u8; 32], String) {
    let (account, token) = make_session(shared, username, &[&[0u8; 32]; 0]);
    let (status, resp) = call(
        app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha sa má vytvoriť: {resp}");
    (
        resp.clone(),
        resp["book"]["book_id"].as_str().unwrap().to_string(),
        resp["channel"].as_str().unwrap().to_string(),
        account,
        token,
    )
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

// --- WS klient (minimálna kópia zo `ws_sync.rs`) ----------------------------

const RECV_TIMEOUT: Duration = Duration::from_secs(2);
type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn spawn_server() -> (SocketAddr, SharedStore) {
    let shared = store();
    let media_rt =
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-f18a-ws-media"));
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

    async fn expect_quiet(&mut self) {
        let extra = tokio::time::timeout(RECV_TIMEOUT, self.stream.next()).await;
        match extra {
            Err(_) => {}
            Ok(Some(Ok(Message::Close(_)))) | Ok(None) => {}
            Ok(other) => panic!("cakane ticho, prislo: {other:?}"),
        }
    }
}

/// `fin.op` obálka tak, ako ju posiela klient: poradie nepozná, uzol
/// doplní a podpíše (D-25).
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

// --- REST: registrácia a gating --------------------------------------------

/// Modul je v default zostave registrovaný a jeho `ping` odpovedá —
/// dôkaz, že `builtin()` + `modules_router` fungujú aj pre druhý modul.
#[tokio::test]
async fn f18a_module_is_registered_and_ping_answers() {
    let app = router_with(store(), node::modules::ModulesConfig::default());
    let (status, body) = call(&app, Method::GET, "/m/finance/ping", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["module"], json!("finance"));
    assert_eq!(body["version"], json!(finance::FIN_SCHEMA_VERSION));
    assert_eq!(
        body["projection_version"],
        json!(finance::FIN_PROJECTION_VERSION)
    );
}

/// **D-37, rovnaké kritérium ako F17a (b):** vypnutý modul → `404
/// {"error":"module_disabled"}` na **každej** ceste, ktorú modul
/// deklaruje v `finance::ROUTES`. Zoznam berieme z modulu — routa, na
/// ktorú by autor testu zabudol, sa nedostane ani do routeru.
#[tokio::test]
async fn f18a_disabled_module_gates_every_declared_route() {
    let app = router_with(store(), cfg_finance_disabled());
    let book = uuid(9);
    for (path, method) in finance::ROUTES {
        let path = path.replace("{b}", &book).replace("{acct}", "niekto");
        let (status, body) = call(&app, method.clone(), &path, None, Some(json!({}))).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "{method} {path}: vypnutý modul musí odpovedať 404"
        );
        assert_eq!(
            body,
            json!({"error": "module_disabled"}),
            "{method} {path}: teleso gate"
        );
    }
}

/// **D-35:** ledger kanál vytvára výhradne modul — bežné `POST /channels`
/// by inak obišlo gating aj pravidlá modulu.
#[tokio::test]
async fn f18a_plain_channel_api_cannot_create_ledger() {
    let shared = store();
    let app = router_with(shared.clone(), node::modules::ModulesConfig::default());
    let (_acc, token) = make_session(&shared, "utocnik", &[]);
    let (status, body) = call(
        &app,
        Method::POST,
        "/channels",
        Some(&token),
        Some(json!({"name": "fin-podvod", "kind": "ledger"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], json!("ledger_reserved"));
}

// --- REST: knihy, šablóny, viditeľnosť --------------------------------------

/// `POST /m/finance/books` → 201; kniha je viditeľná len členom; ledger
/// kanál nie je v `GET /channels` (súkromie knihy, D-35).
#[tokio::test]
async fn f18a_book_create_visible_only_to_members() {
    let shared = store();
    let app = router_with(shared.clone(), node::modules::ModulesConfig::default());
    let (status, _resp) = call(
        &app,
        Method::POST,
        "/m/finance/books",
        None,
        Some(json!({"name": "Dom"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "bez session nesmie vytvoriť knihu"
    );

    let (resp, book_id, channel_hex, _owner, owner_token) = create_book(
        &app,
        &shared,
        "majitel",
        json!({"name": "Dom", "template": "family", "lang": "sk"}),
    )
    .await;
    assert_eq!(channel_hex.len(), 64, "channel id je hex 32 bajtov");
    assert!(
        !resp["categories"].as_array().unwrap().is_empty(),
        "family šablóna prináša kategórie"
    );
    assert_eq!(resp["book"]["version"], json!(1));
    assert_eq!(
        resp["projection_version"],
        json!(finance::FIN_PROJECTION_VERSION)
    );
    assert!(
        resp["checksum"].is_string(),
        "checksum je súčasťou odpovede"
    );

    // vlastný zoznam: člen vidí knihu
    let (status, list) = call(
        &app,
        Method::GET,
        "/m/finance/books",
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["books"].as_array().unwrap().len(), 1);

    // cudzí účet: zoznam prázdny, detail 404 — existenciu cudzej knihy
    // netvrdíme ani nepopierame
    let (_acc2, token2) = make_session(&shared, "cudzinec", &[]);
    let (status, list) = call(&app, Method::GET, "/m/finance/books", Some(&token2), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(list["books"].as_array().unwrap().is_empty());
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}"),
        Some(&token2),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["code"], json!("book_not_found"));

    // ledger kanál nie je vo verejnom zozname kanálov
    let (status, channels) = call(&app, Method::GET, "/channels", None, None).await;
    assert_eq!(status, StatusCode::OK);
    let listed = channels["channels"].as_array().unwrap();
    assert!(
        listed.iter().all(|c| c["kind"] != json!("ledger")),
        "ledger kanály sa nesmú objaviť v GET /channels: {listed:?}"
    );
}

/// Šablóny: `family` aj `business` prinášajú kategórie (v jazyku knihy),
/// `empty` žiadne; neznáma šablóna → 400.
#[tokio::test]
async fn f18a_templates_shape_default_categories() {
    let shared = store();
    let app = router_with(shared.clone(), node::modules::ModulesConfig::default());
    for (template, expect_some) in [("family", true), ("business", true), ("empty", false)] {
        let (_resp, _b, _c, _a, token) = create_book(
            &app,
            &shared,
            &format!("tvorca-{template}"),
            json!({"name": format!("Kniha {template}"), "template": template, "lang": "en"}),
        )
        .await;
        let (_status, list) = call(&app, Method::GET, "/m/finance/books", Some(&token), None).await;
        let book_id = list["books"].as_array().unwrap()[0]["book_id"]
            .as_str()
            .unwrap();
        let (status, detail) = call(
            &app,
            Method::GET,
            &format!("/m/finance/books/{book_id}"),
            Some(&token),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let cats = detail["categories"].as_array().unwrap();
        if expect_some {
            assert!(!cats.is_empty(), "{template}: kategórie očakávané");
            assert!(cats
                .iter()
                .all(|c| c["name"].is_string() && c["kind"].is_string()));
        } else {
            assert!(cats.is_empty(), "{template}: žiadne kategórie");
        }
    }
    let (_acc, token) = make_session(&shared, "zly-template", &[]);
    let (status, body) = call(
        &app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        Some(json!({"name": "X", "template": "vinohrad"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], json!("invalid_template"));
}

// --- REST: nastavenia (optimistic locking) ----------------------------------

/// `PUT settings` je owner-only s `expected_version`: nesprávna verzia →
/// 409 `expected_version` (žiadny zápis), správna → 200 a `version + 1`.
/// Zmena meny rešpektuje ISO 4217 škálu (JPY → 0 desatinných).
#[tokio::test]
async fn f18a_settings_optimistic_lock_and_currency_scale() {
    let shared = store();
    let app = router_with(shared.clone(), node::modules::ModulesConfig::default());
    let (_resp, book_id, _ch, _owner, token) = create_book(
        &app,
        &shared,
        "ladovnik",
        json!({"name": "Firka", "template": "business"}),
    )
    .await;

    // cudzí účet nesmie ani čítať nastavenia
    let (_acc2, token2) = make_session(&shared, "nahliadac", &[]);
    let (status, _body) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/settings"),
        Some(&token2),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // čítanie nastavení: defaulty
    let (status, settings) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/settings"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(settings["settings"]["currency"], json!("EUR"));
    assert_eq!(settings["settings"]["currency_scale"], json!(2));
    assert_eq!(settings["version"], json!(1));

    // zlý expected_version → 409, žiadna zmena
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/settings"),
        Some(&token),
        Some(json!({"expected_version": 99, "currency": "CZK"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], json!("expected_version"));
    let (_s, after) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/settings"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(
        after["settings"]["currency"],
        json!("EUR"),
        "409 nesmie nič zmeniť"
    );

    // správna verzia → 200, JPY má škálu 0 (ISO 4217), version 2
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/settings"),
        Some(&token),
        Some(json!({"expected_version": 1, "currency": "JPY"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["book"]["currency"], json!("JPY"));
    assert_eq!(body["book"]["currency_scale"], json!(0));
    assert_eq!(body["book"]["version"], json!(2));

    // conflict: vlastná deklarácia škály proti ISO (EUR=2, tvrdím 3)
    let (status, _body) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/settings"),
        Some(&token),
        Some(json!({"expected_version": 2, "currency": "EUR", "currency_scale": 3})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

// --- REST: členstvo a roly ---------------------------------------------------

/// Owner pridáva `editor`/`viewer`; `viewer` číta ale **nesmie** meniť
/// nastavenia (403 `not_owner`); odomocnenie člena je idempotentné na
/// stav (druhý pokus 409) a ownera nemožno odomocniť.
#[tokio::test]
async fn f18a_member_roles_rest() {
    let shared = store();
    let app = router_with(shared.clone(), node::modules::ModulesConfig::default());
    let (_resp, book_id, _ch, _owner, owner_token) = create_book(
        &app,
        &shared,
        "predseda",
        json!({"name": "Klub", "template": "empty"}),
    )
    .await;
    let (viewer_id, viewer_token) = make_session(&shared, "divak", &[]);

    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&owner_token),
        Some(json!({"account": "divak", "role": "viewer"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    // legacy alias `viewer` sa normalizuje na kanonickú rolu matice (§4)
    assert_eq!(body["role"], json!("reader"));

    // divak je člen → číta
    let (status, _body) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}"),
        Some(&viewer_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // divak nesmie meniť nastavenia (reader — nie owner/manager)
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/settings"),
        Some(&viewer_token),
        Some(json!({"expected_version": 1, "currency": "CZK"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], json!("not_manager"));

    // divak nesmie pridávať členov
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&viewer_token),
        Some(json!({"account": "predseda", "role": "editor"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], json!("not_manager"));

    // owner odomocní divaka; druhý pokus = 409
    let viewer_hex = to_hex(&viewer_id);
    let (status, _body) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/members/{viewer_hex}"),
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/members/{viewer_hex}"),
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], json!("not_member_target"));

    // ownera nemožno odomocniť (prevod ownera príde iným rezom)
    let owner_hex = to_hex(
        &shared
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .resolve_account("predseda")
            .unwrap()
            .unwrap()
            .id,
    );
    let (status, body) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/members/{owner_hex}"),
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], json!("owner_immutable"));
}

// --- REST: ledger záznamy sú skryté read-cestám ------------------------------

/// Záznamy `fin.op` sa nedajú stiahnuť diagnostickými čítacími cestami:
/// `GET /records/{hash}` → 404, `GET /channels/{id}/records` → 404.
/// Kniha sa číta cez `/m/finance/*` (projekcia), nie cez log kanála.
#[tokio::test]
async fn f18a_ledger_records_hidden_from_read_paths() {
    let shared = store();
    let app = router_with(shared.clone(), node::modules::ModulesConfig::default());
    let (_resp, _book_id, channel_hex, _owner, _token) = create_book(
        &app,
        &shared,
        "tichy",
        json!({"name": "Tichá kniha", "template": "empty"}),
    )
    .await;

    // hash fin.op záznamu z logu kanála (channel_log je verejné API úložne)
    let channel_id = {
        let raw = from_hex(&channel_hex).unwrap();
        let mut id = [0u8; 32];
        id.copy_from_slice(&raw);
        id
    };
    let log = shared
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .channel_log(&channel_id)
        .unwrap();
    assert_eq!(log.len(), 1, "book_create je prvý záznam logu");
    let env = Envelope::decode(&log[0].2).unwrap();
    assert_eq!(env.kind, RecordKind::FinOp);
    let hash_hex = to_hex(env.hash().as_slice());

    let (status, _body) = call(
        &app,
        Method::GET,
        &format!("/records/{hash_hex}"),
        None,
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "fin.op cez GET /records/<hash>"
    );
    let (status, _body) = call(
        &app,
        Method::GET,
        &format!("/channels/{channel_hex}/records"),
        None,
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "ledger kanál cez /channels/<id>/records"
    );
}

// --- rebuild projekcie z logu (D-35) -----------------------------------------

/// **Kľúčný dôkaz D-35:** projekcia je čistá funkcia logu. Rebuild z logu
/// vráti **ten istý checksum** ako živá projekcia a prepíše
/// `projection_version` na aktuálnu konštantu (bump verzie + rebuild =
/// migrácia projekcie).
#[tokio::test]
async fn f18a_rebuild_projection_matches_live_checksum() {
    let shared = store();
    let app = router_with(shared.clone(), node::modules::ModulesConfig::default());
    let (_resp, book_id, _ch, _owner, token) = create_book(
        &app,
        &shared,
        "stavbar",
        json!({"name": "Stavba", "template": "family"}),
    )
    .await;
    // pridaj člena cez REST → viac operácií v logu, ťažší rebuild
    make_session(&shared, "pomocnik", &[]);
    let (status, _body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&token),
        Some(json!({"account": "pomocnik", "role": "editor"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, detail) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let live_checksum = detail["checksum"].as_str().unwrap().to_string();
    assert_eq!(
        detail["projection_version"],
        json!(finance::FIN_PROJECTION_VERSION)
    );

    // simuluj „starú“ verziu projekcie v meta — rebuild ju musí prepísať
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        rusqlite::Connection::prepare(s.module_conn(), "UPDATE fin_projection_meta SET projection_version = 0, checksum = 'falošna' WHERE book_id = ?1")
            .unwrap()
            .execute(rusqlite::params![book_id.as_str()])
            .unwrap();
    }

    let rebuilt = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &book_id).unwrap()
    };
    assert_eq!(
        rebuilt, live_checksum,
        "rebuild z logu = živá projekcia (D-35)"
    );

    let (status, detail) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["checksum"].as_str().unwrap(), live_checksum);
    assert_eq!(
        detail["projection_version"],
        json!(finance::FIN_PROJECTION_VERSION),
        "rebuild prepíše projection_version (D-35)"
    );
}

// --- WS: gating, pravidlá pred alloc_seq, idempotencia -----------------------

/// **D-37:** vypnutý modul → `fin.op` padá s `Reject` **pred** alokáciou
/// poradia: `peek_next_seq` ostáva na 1, log je prázdny. Zároveň ledger
/// kanál nie je v epochách `HelloAck` (súkromie knihy).
#[tokio::test]
async fn f18a_ws_fin_op_rejected_before_alloc_seq_when_disabled() {
    let (addr, shared) = spawn_server().await;
    let seed = [0xd1u8; 32];
    let (account, _token) = make_session(&shared, "ws-vypnuty", &[&seed]);
    let book_id = uuid(3);
    let channel = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.create_ledger_channel(&format!("fin:{book_id}"), &account)
            .unwrap()
    };

    shared
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .set_module_state_override("finance", Some("disabled"))
        .unwrap();

    let mut c = Client::connect(addr).await;
    let ack = c.hello(vec![]).await;
    assert!(
        !ack.epochs.iter().any(|e| e.channel == channel.id),
        "ledger kanál sa nesmie objaviť v epochách HelloAck"
    );

    let op = op_value(
        &uuid(4),
        "member_add",
        &book_id,
        &to_hex(&account),
        json!({"member_hex": to_hex(&account), "role": "editor"}),
    );
    c.send(MsgType::Record, &fin_envelope(&seed, channel.id, &op))
        .await;
    assert_eq!(
        c.expect_reject().await,
        REJECT_RECORD,
        "vypnuty modul => Reject"
    );

    let next = shared
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .peek_next_seq(&channel.id, 0)
        .unwrap();
    assert_eq!(next, 1, "odmietnutie pred alloc_seq: žiadna diera (D-37)");
    let count = shared
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .record_count()
        .unwrap();
    assert_eq!(count, 0, "log je prázdny");
}

/// **WS happy path + súkromie:** owner appende `member_add` (kind 15) →
/// Ack; záznam sa **neposúva pushom** (žiadny WS klient nedostane Record)
/// a členstvo je vidieť v REST projekcii.
#[tokio::test]
async fn f18a_ws_member_add_by_owner_no_broadcast() {
    let (addr, shared) = spawn_server().await;
    // REST časť beží na druhom routeri nad tou istou úložňou
    let app = router_with(shared.clone(), node::modules::ModulesConfig::default());
    let owner_seed = [0xe1u8; 32];
    let (owner_id, owner_token) = {
        let (id, token) = make_session(&shared, "ws-majitel", &[&owner_seed]);
        (id, token)
    };
    let (book_id, channel_hex) = create_book_on(&app, &owner_token, "ws-kniha", "empty").await;
    let channel_id = hex32(&channel_hex);

    let member_seed = [0xe2u8; 32];
    let (member_id, _mt) = make_session(&shared, "ws-clen", &[&member_seed]);
    let stranger_seed = [0xe3u8; 32];
    let (_sid, _st) = make_session(&shared, "ws-cudzinec", &[&stranger_seed]);

    let mut owner = Client::connect(addr).await;
    owner.hello(vec![]).await;
    let mut stranger = Client::connect(addr).await;
    stranger.hello(vec![]).await;

    let op = op_value(
        &uuid(5),
        "member_add",
        &book_id,
        &to_hex(&owner_id),
        json!({"member_hex": to_hex(&member_id), "role": "editor"}),
    );
    owner
        .send(MsgType::Record, &fin_envelope(&owner_seed, channel_id, &op))
        .await;
    let ack = owner.expect_ack().await;
    assert_eq!(
        (ack.node_epoch, ack.node_seq),
        (0, 2),
        "book_create (REST) bol seq 1, member_add je seq 2"
    );

    // **žiadny push:** fin.op sa neposúva — capability model (channel id
    // neuhádnuteľný), člen si dobehne cez watermark na kanáli sám
    owner.expect_quiet().await;
    stranger.expect_quiet().await;

    // projekcia: člen vidí v REST
    let (status, members) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rows = members["members"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "owner + clen");
    // legacy `editor` sa v projekcii javí ako kanonicky `member` (migrácia v2)
    assert!(rows
        .iter()
        .any(|r| r["role"] == json!("member") && r["account_hex"] == json!(to_hex(&member_id))));
}

/// **Pravidlá pred alokáciou (D-37):** nečlen → Reject `not_member`;
/// podpis cudzím zariadením (`by` ≠ autor) → Reject `author_mismatch`.
/// Obe odmietnutia **nealokujú** poradie — ďalšia platná operácia má
/// susedné `node_seq`.
#[tokio::test]
async fn f18a_ws_non_member_and_author_mismatch_rejected_no_gap() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone(), node::modules::ModulesConfig::default());
    let owner_seed = [0xf1u8; 32];
    let (owner_id, owner_token) = make_session(&shared, "gap-majitel", &[&owner_seed]);
    let (book_id, channel_hex) = create_book_on(&app, &owner_token, "gap-kniha", "empty").await;
    let channel_id = hex32(&channel_hex);

    let stranger_seed = [0xf2u8; 32];
    let (stranger_id, _st) = make_session(&shared, "gap-cudzinec", &[&stranger_seed]);

    let mut c = Client::connect(addr).await;
    c.hello(vec![]).await;

    // 1) nečlen podpisuje za seba → not_member
    let op = op_value(
        &uuid(6),
        "member_add",
        &book_id,
        &to_hex(&stranger_id),
        json!({"member_hex": to_hex(&stranger_id), "role": "viewer"}),
    );
    c.send(
        MsgType::Record,
        &fin_envelope(&stranger_seed, channel_id, &op),
    )
    .await;
    assert_eq!(c.expect_reject().await, REJECT_RECORD, "neclen => Reject");

    // 2) nečlen podpisuje operáciu ownera → author_mismatch
    let op = op_value(
        &uuid(7),
        "member_add",
        &book_id,
        &to_hex(&owner_id),
        json!({"member_hex": to_hex(&stranger_id), "role": "viewer"}),
    );
    c.send(
        MsgType::Record,
        &fin_envelope(&stranger_seed, channel_id, &op),
    )
    .await;
    assert_eq!(
        c.expect_reject().await,
        REJECT_RECORD,
        "author_mismatch => Reject"
    );

    // 3) dôkaz absencie diery: platná operácia ownera musí mať seq 2
    //    (book_create z RESTu bol seq 1)
    let member_seed = [0xf3u8; 32];
    let (member_id, _mt) = make_session(&shared, "gap-clen", &[&member_seed]);
    let op = op_value(
        &uuid(8),
        "member_add",
        &book_id,
        &to_hex(&owner_id),
        json!({"member_hex": to_hex(&member_id), "role": "viewer"}),
    );
    c.send(MsgType::Record, &fin_envelope(&owner_seed, channel_id, &op))
        .await;
    let ack = c.expect_ack().await;
    assert_eq!(
        (ack.node_epoch, ack.node_seq),
        (0, 2),
        "dve odmietnutia nesmú nechat dieru v node_seq (D-37)"
    );
}

/// **D-35 (škály mien):** suma s viac desatinnými miestami, než pripúšťa
/// mena knihy (EUR = 2), padá s `currency_scale` **pred** alokáciou.
#[tokio::test]
async fn f18a_ws_currency_scale_rejected_no_gap() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone(), node::modules::ModulesConfig::default());
    let owner_seed = [0xa1u8; 32];
    let (owner_id, owner_token) = make_session(&shared, "skala-majitel", &[&owner_seed]);
    let (book_id, channel_hex) = create_book_on(&app, &owner_token, "skala-kniha", "empty").await;
    let channel_id = hex32(&channel_hex);

    let member_seed = [0xa2u8; 32];
    let (member_id, _mt) = make_session(&shared, "skala-clen", &[&member_seed]);

    let mut c = Client::connect(addr).await;
    c.hello(vec![]).await;

    // member_add s sumou 10.500 (3 desatinné) na EUR knihe → currency_scale
    let op = op_value(
        &uuid(10),
        "member_add",
        &book_id,
        &to_hex(&owner_id),
        json!({"member_hex": to_hex(&member_id), "role": "viewer", "amount": "10.500"}),
    );
    c.send(MsgType::Record, &fin_envelope(&owner_seed, channel_id, &op))
        .await;
    assert_eq!(
        c.expect_reject().await,
        REJECT_RECORD,
        "currency_scale => Reject"
    );

    let next = shared
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .peek_next_seq(&channel_id, 0)
        .unwrap();
    assert_eq!(next, 2, "zamietnutá suma nealokuje node_seq (D-37)");

    // tá istá operácia so správnou škálou prejde
    let op = op_value(
        &uuid(11),
        "member_add",
        &book_id,
        &to_hex(&owner_id),
        json!({"member_hex": to_hex(&member_id), "role": "viewer", "amount": "10.50"}),
    );
    c.send(MsgType::Record, &fin_envelope(&owner_seed, channel_id, &op))
        .await;
    let ack = c.expect_ack().await;
    assert_eq!((ack.node_epoch, ack.node_seq), (0, 2));
}

/// **D-35 (idempotencia):** rovnaký `op_id` odoslaný dvakrát (dve rôzne
/// zariadenia toho istého účtu → rôzne obálky, rôzne hashe) sa aplikuje
/// **raz**: projekcia sa druhou aplikáciou nezmení (checksum sedí) a
/// člen je v projekcii práve raz.
#[tokio::test]
async fn f18a_ws_idempotent_replay_same_op_id_no_drift() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone(), node::modules::ModulesConfig::default());
    let seed1 = [0xb1u8; 32];
    let seed2 = [0xb2u8; 32];
    let (owner_id, owner_token) = make_session(&shared, "idem-majitel", &[&seed1, &seed2]);
    let (book_id, channel_hex) = create_book_on(&app, &owner_token, "idem-kniha", "empty").await;
    let channel_id = hex32(&channel_hex);

    let member_seed = [0xb3u8; 32];
    let (member_id, _mt) = make_session(&shared, "idem-clen", &[&member_seed]);

    let mut c1 = Client::connect(addr).await;
    c1.hello(vec![]).await;
    let mut c2 = Client::connect(addr).await;
    c2.hello(vec![]).await;

    let op = op_value(
        &uuid(12),
        "member_add",
        &book_id,
        &to_hex(&owner_id),
        json!({"member_hex": to_hex(&member_id), "role": "editor"}),
    );
    c1.send(MsgType::Record, &fin_envelope(&seed1, channel_id, &op))
        .await;
    let ack1 = c1.expect_ack().await;
    assert_eq!((ack1.node_epoch, ack1.node_seq), (0, 2));

    let (status, detail) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}"),
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let checksum_after_first = detail["checksum"].as_str().unwrap().to_string();

    // druhá relácia, druhé zariadenie: iná obálka (iný client_hash),
    // ten istý op_id → uzol ju prijme (Ack) ale projekcia je no-op
    c2.send(MsgType::Record, &fin_envelope(&seed2, channel_id, &op))
        .await;
    let ack2 = c2.expect_ack().await;
    assert_eq!(
        (ack2.node_epoch, ack2.node_seq),
        (0, 3),
        "druhá obálka je nový záznam logu"
    );
    assert_ne!(ack1.hash, ack2.hash, "rôzne razítka = rôzne finálne hashe");

    let (status, detail) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}"),
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        detail["checksum"].as_str().unwrap(),
        checksum_after_first,
        "idempotentná aplikácia nesmie meniť projekciu (D-35)"
    );

    let (_s, members) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&owner_token),
        None,
    )
    .await;
    let rows = members["members"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "owner + clen práve raz");
}

/// **Rola cez WS:** `viewer` (pridaný cez REST) nesmie meniť členstvo —
/// `member_remove` jeho podpisom padá s `not_owner` pred alokáciou.
#[tokio::test]
async fn f18a_ws_viewer_cannot_change_membership() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone(), node::modules::ModulesConfig::default());
    let owner_seed = [0xc1u8; 32];
    let (_owner_id, owner_token) = make_session(&shared, "rol-majitel", &[&owner_seed]);
    let (book_id, channel_hex) = create_book_on(&app, &owner_token, "rol-kniha", "empty").await;
    let channel_id = hex32(&channel_hex);

    let viewer_seed = [0xc2u8; 32];
    let (viewer_id, _vt) = make_session(&shared, "rol-divak", &[&viewer_seed]);
    let (status, _body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&owner_token),
        Some(json!({"account": "rol-divak", "role": "viewer"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let mut c = Client::connect(addr).await;
    c.hello(vec![]).await;

    // viewer skúsi odomocniť sám seba (ani nie ownera) → not_owner
    let op = op_value(
        &uuid(13),
        "member_remove",
        &book_id,
        &to_hex(&viewer_id),
        json!({"member_hex": to_hex(&viewer_id)}),
    );
    c.send(
        MsgType::Record,
        &fin_envelope(&viewer_seed, channel_id, &op),
    )
    .await;
    assert_eq!(c.expect_reject().await, REJECT_RECORD, "viewer => Reject");

    let next = shared
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .peek_next_seq(&channel_id, 0)
        .unwrap();
    assert_eq!(
        next, 3,
        "not_owner odmietnutie nealokuje seq (book_create 1, member_add 2)"
    );
}

// --- helpery pre WS testy s REST setupom -------------------------------------

fn hex32(hex: &str) -> ChannelId {
    let raw = from_hex(hex).unwrap();
    let mut id = [0u8; 32];
    id.copy_from_slice(&raw);
    id
}

/// Vytvor knihu cez REST router (zdieľaná úložňa s WS serverom); session
/// token musí byť vytvorený skôr (priamo v úložni, s attestovanými
/// zariadeniami pre WS cestu).
async fn create_book_on(
    app: &axum::Router,
    token: &str,
    name: &str,
    template: &str,
) -> (String, String) {
    let (status, resp) = call(
        app,
        Method::POST,
        "/m/finance/books",
        Some(token),
        Some(json!({"name": name, "template": template})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha: {resp}");
    (
        resp["book"]["book_id"].as_str().unwrap().to_string(),
        resp["channel"].as_str().unwrap().to_string(),
    )
}

// --- F18a+ (verdikt M2, pozn. 1023): tri stráže, ktoré mutačný test nenašiel --

/// Router s vlastnou bránou `[channels]` (test stropu); inak zhodný s
/// `router_with`. `CreateGate` je tu jediné, čo sa líši — strop 50 sa v
/// teste počíta od nuly, nie z defaultu.
fn router_with_gate(
    shared: SharedStore,
    gate: std::sync::Arc<node::caps::CreateGate>,
) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-f18a-test-media")),
        node::calls::CallsState::off(shared.clone()),
        &node::cors::HttpConfig::default(),
        std::sync::Arc::new(node::roles::AuthConfig::default()),
        node::modules::ModulesConfig::default(),
        gate,
    )
}

/// **Stráž 1 (mutačný kotva `api.rs` `.filter(|c| c.kind != ChannelKind::Ledger)`
/// → `true`):** ledger kanál (kniha) nesmie zmiznúť z `GET /channels` ani s
/// `include_groups`. Bez parametra ho skrýva aj group filter (`owner IS NOT
/// NULL`) — preto starý test `f18a_book_create_visible_only_to_members`
/// mutáciu **nepáchol**. Tu: (a) referenčný group kanál v zozname JE (filter
/// include_groups skutočne funguje, test nie je vakuum), (b) ledger kanál
/// tam nie je podľa id, názvu `fin:<book_id>` ani druhu `ledger`.
#[tokio::test]
async fn f18a_ledger_books_hidden_from_channels_even_with_include_groups() {
    let shared = store();
    let app = router_with(shared.clone(), node::modules::ModulesConfig::default());
    let (_resp, book_id, channel_hex, _owner, owner_token) = create_book(
        &app,
        &shared,
        "ig-majitel",
        json!({"name": "Knihy", "template": "empty"}),
    )
    .await;
    // referenčný group kanál: s include_groups MUSÍ byť v zozname
    let (status, group) = call(
        &app,
        Method::POST,
        "/channels",
        Some(&owner_token),
        Some(json!({"name": "ig-reference", "kind": "mixed", "group": true})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "referenčný group kanál: {group}");

    for query in ["/channels?include_groups=1", "/channels?include_groups=true"] {
        let (status, channels) = call(&app, Method::GET, query, Some(&owner_token), None).await;
        assert_eq!(status, StatusCode::OK, "{query}");
        let listed = channels["channels"].as_array().unwrap();
        assert!(
            listed.iter().any(|c| c["name"] == json!("ig-reference")),
            "{query} musí ukazovať group kanály — inak je test vakuum: {listed:?}"
        );
        assert!(
            listed.iter().all(|c| c["id"] != json!(channel_hex)),
            "{query} nesmie obsahovať ledger kanál podľa id: {listed:?}"
        );
        assert!(
            listed.iter().all(|c| c["kind"] != json!("ledger")),
            "{query} nesmie obsahovať druh ledger: {listed:?}"
        );
        assert!(
            listed
                .iter()
                .all(|c| !c["name"].as_str().is_some_and(|n| n.starts_with("fin:"))),
            "{query} nesmie obsahovať kanál knihy fin:<book_id>: {listed:?}"
        );
    }
    // kniha skutočne existuje (zoznam nie je bez nej preto, že by tvorba zlyhala)
    let (status, book) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}"),
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "kniha existuje: {book}");
    assert_eq!(book["book"]["book_id"], json!(book_id));
}

/// **Stráž 2 (mutačná kotva `caps.rs` `ChannelKind::Ledger => false` →
/// `true`):** kniha berie **ten istý slot** stropu group kanálov. Dve vrstvy:
/// 1. priamy assert na hooku `dm_exempt(Ledger) == false` — mutovaná riadka
///    sama (unit test v `caps.rs` kryje len wall/chat/mixed, preto mutácia
///    pôvodne PREŽILA);
/// 2. funkčne: strop 3 → 3 knihy spotrebuja všetky sloty (ledger kanály majú
///    ownera, `count_group_channels` ich počíta) a 4. group kanál cez
///    `POST /channels` je 409 `group_limit_reached`.
/// Pozn. k realite (reportované v MR): opačný smer — kniha *nad* strop —
/// finančná cesta nespúšťa 409, bránu má len `POST /channels`. Test pinuje
/// skutočné správanie: slot sa **spotrebúva**, nie že ho financie limitujú.
#[tokio::test]
async fn f18a_books_consume_the_group_channel_cap_slot() {
    // 1) hook sám: ledger nie je DM-exempt → počítava sa do stropu
    assert!(
        !node::caps::dm_exempt(myhsn_core::channel::ChannelKind::Ledger),
        "ledger kanál MUSÍ byť pod stropom group kanálov — kniha berie slot"
    );

    // 2) funkčne: strop 3, tri knihy => štvrtý group kanál je 409
    let shared = store();
    let gate = std::sync::Arc::new(node::caps::CreateGate::new(node::caps::ChannelsConfig {
        max_group_channels_per_account: 3,
        create_per_minute_account: 10_000,
        create_per_minute_ip: 10_000,
    }));
    let app = router_with_gate(shared.clone(), gate);
    let (owner, token) = make_session(&shared, "cap3-ucet", &[]);
    for i in 1..=3 {
        let (status, body) = call(
            &app,
            Method::POST,
            "/m/finance/books",
            Some(&token),
            Some(json!({"name": format!("Kniha {i}"), "template": "empty"})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "kniha {i}: {body}");
    }
    // ledger kanály sú v počte stropu (počítané podľa ownera, `owner IS NOT NULL`)
    let owned = shared
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .count_group_channels(&owner)
        .expect("count_group_channels");
    assert_eq!(owned, 3, "3 knihy MUSIA spotrebovať 3 sloty ownera");
    let (status, body) = call(
        &app,
        Method::POST,
        "/channels",
        Some(&token),
        Some(json!({"name": "cap-kanal-4", "kind": "mixed", "group": true})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "4. group kanál: {body}");
    assert_eq!(
        body["code"],
        json!("group_limit_reached"),
        "knihy nesmú obísť strop group kanálov: {body}"
    );
}

/// **Stráž 3 (mutačná kotva `store.rs` `if kind == Ledger && !allow_ledger`
/// → `false`):** store-level guard — priamy pokus o ledger kanál cez store API
/// **bez** `allow_ledger` musí zlyhať na `LedgerChannelReserved`. Obe bežné
/// cesty (`create_channel`, `create_group_channel`); pozitívna kontrola je
/// modulová cesta `create_ledger_channel` (`allow_ledger = true`), ktorá
/// prejsť **musí** — guard nesmie zavrieť dvere modulu Financie.
#[test]
fn f18a_store_guard_rejects_ledger_without_allow_ledger() {
    use myhsn_core::channel::ChannelKind;
    use node::store::{ChannelError, StoreError};

    let mut s = Store::open_in_memory().unwrap();
    let acc = s.create_account("store-guard", DUMMY_PHC, now()).unwrap();

    // legacy cesta: allow_ledger = false
    let err = s
        .create_channel("fin:podvod", ChannelKind::Ledger)
        .expect_err("create_channel NESMIE vytvoriť ledger kanál");
    assert!(
        matches!(err, StoreError::LedgerChannelReserved),
        "očakávaný LedgerChannelReserved, prišlo: {err:?}"
    );

    // group cesta: allow_ledger = false
    let err = s
        .create_group_channel(
            "fin:podvod-2",
            ChannelKind::Ledger,
            &acc.id,
            "store-guard",
            (acc.id, acc.id),
        )
        .expect_err("create_group_channel NESMIE vytvoriť ledger kanál");
    assert!(
        matches!(err, ChannelError::Store(StoreError::LedgerChannelReserved)),
        "očakávaný Store(LedgerChannelReserved), prišlo: {err:?}"
    );

    // pozitívna kontrola: modulová cesta (allow_ledger = true) prejde
    let ch = s
        .create_ledger_channel("fin:modul", &acc.id)
        .expect("create_ledger_channel (allow_ledger=true) MUSÍ pustiť");
    assert_eq!(ch.kind, ChannelKind::Ledger);
}
