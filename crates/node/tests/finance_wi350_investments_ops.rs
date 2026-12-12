#![cfg(feature = "module-finance")]
//! **WI 350 (F18l rez 1, krok 2):** sedem investičných operácií —
//! `stock_create`/`stock_close`/`stock_reopen`, `trade_buy`/`trade_sell`/
//! `trade_cash`, `price_set`. Tabule (`fin_stock`/`fin_trade`/`fin_price`,
//! migrácia V23) aj feedy súčtu priniesol krok 1; tento rez pridáva operácie
//! a napája ich na **oba rozcestníky**, ktoré sa musia meniť spolu:
//! `gate_op` (chyba rodiny = tichý `else { Ok(()) }` bez kontroly role) a
//! rodinový OR-zoznam v `pre_append_check` (chyba rodiny = `fin.op: neznamy
//! typ` vo WS, nie rolová veta). Obe polovice merajú samostatné testy —
//! `wi350_brana_rolova_matica_a_ziadny_op_neskonci_v_fallbacku` a
//! `wi350_ws_rodina_poznana_a_brana_nepoveda_neznamy_typ`.
//!
//! **Žiadne REST routy** (MR b) — operácie idú produkčnými dverami
//! `parse_op` → `gate_op` → `apply_op` a cez WS, teda tou istou bránou pre
//! oba kanály (D-37).
//!
//! Karta žiada dôkazy, nie tvrdenia:
//! - **opy a riadky** (`wi350_sedem_opov_aplikuje_a_riadky_sedia`): všetkých
//!   sedem sa aplikuje, stĺpce sedia (kusy/ceny normalizovaný TEXT,
//!   `gross_minor` počíta **doména** — `100 × 10.50 = 1050.00`,
//!   `3 × 1.005 = 3.015 → 3.02` s jediným zaokrúhlením; `lot_id` na nákupe,
//!   NULL inde);
//! - **rolová matica** (jeden riadok, WI 432 / rozhodnutie #5037:
//!   všetkých sedem opov → `not_manager`) + dôkaz, že **žiaden**
//!   investičný op neskončil v `gate_op` fallbacku (fallback by vrátil
//!   `Ok(())` a `expect_err` by praskol);
//! - **`validate_shape` zrkadlí trojvetvový `CHECK`**
//!   (`wi350_validate_shape_zrkadli_check_vetvy`) a **`CHECK` žije na SQL**
//!   (`wi350_check_na_sql_zyje_vsetky_tri_vetvy`) — vrátane transfer vetvy,
//!   ktorú týchto sedem opov nevytvára;
//! - **idempotencia + rebuild** (`wi350_idempotencia_a_rebuild_sedi`):
//!   druhá aplikácia tej istej `op_id` je no-op (`fin_applied_op`) a rebuild
//!   z logu dá **tú istú sumu** aj tie isté riadky;
//! - **close/reopen = `version`** (`wi350_close_reopen_version_konflikt`):
//!   konflikt má `expected_version`-409 sémantiku; dátum uzavretia v `data`
//!   je `unknown_field` — `closed_at` na `fin_stock` **nie je** (#4840);
//! - **`OP_TYPES`** (`wi350_op_types_obsahuje_vsetkych_7_a_pocet_sedi`):
//!   52 → 59, všetkých sedem mien v bloku aj v chybovej vete registrácie
//!   (pin posunutý na 60 MR WI 496 `asset_restore`).
//!
//! Peniaze: i64 minor units (D-68); kusy a ceny kanonický TEXT (D-35).
//! `ts` je pevné číslo, nie `now()` — `apply` nepozná hodiny.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use futures::{SinkExt, StreamExt};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::modules::ModuleLimits;
use myhsn_core::record::{from_hex, to_hex, Envelope, NodeStamp, Payload, RecordHash};
use myhsn_core::seq::ChannelId;
use myhsn_core::wire::{
    self, Ack, Header, Hello, HelloWatermark, MsgType, REJECT_RECORD, WIRE_VERSION,
};
use node::api::SharedStore;
use node::modules::finance;
use node::modules::finance::investments;
use node::store::{Store, StoreError};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};
use tower::ServiceExt; // oneshot

// --- helpery (vzor `finance_wi349_asset_ops.rs`) ----------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi350ops-test-media")),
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
    let mut s = shared.lock().unwrap();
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

fn hex32(hex: &str) -> ChannelId {
    let raw = from_hex(hex).expect("hex kanála");
    let mut id = [0u8; 32];
    id.copy_from_slice(&raw);
    id
}

/// Založ knihu RESTom a vráti `(book_id, kanál, owner_id, token, owner_seed)`.
async fn book(
    app: &axum::Router,
    shared: &SharedStore,
    name: &str,
) -> (String, ChannelId, [u8; 32], String, [u8; 32]) {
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
        hex32(resp["channel"].as_str().unwrap()),
        owner_id,
        token,
        seed,
    )
}

async fn book_rest(app: &axum::Router, shared: &SharedStore, name: &str) -> (String, String, String) {
    let (book_id, _channel, owner_id, token, _seed) = book(app, shared, name).await;
    (book_id, token, to_hex(&owner_id))
}

async fn add_member(
    app: &axum::Router,
    shared: &SharedStore,
    owner_token: &str,
    book_id: &str,
    username: &str,
    role: &str,
) -> (String, [u8; 32]) {
    let seed = seed_for(&format!("member-{book_id}-{username}"));
    let (id, _token) = make_session(shared, username, &[&seed]);
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(owner_token),
        Some(json!({"account": username, "role": role})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "člen {username}: {resp}");
    (to_hex(&id), seed)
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

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap();
    s.read_conn()
        .query_row(sql, p, |r| r.get(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
}

async fn checksum(app: &axum::Router, token: &str, book_id: &str) -> String {
    let (status, detail) = call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "detail knihy: {detail}");
    detail["checksum"].as_str().unwrap().to_string()
}

// --- WS klient (vzor `finance_wi349_asset_ops.rs`) --------------------------
//
// WS je jediná cesta, ktorá operáciu **razítkuje do logu** — a log je to, čo
// `rebuild_projection` číta. Test idempotencie a rebuildu preto píše cez WS;
// priamy `apply_op` bez logu by rebuild nechal replay prázdny.

const RECV_TIMEOUT: Duration = Duration::from_secs(10);
type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn spawn(shared: &SharedStore) -> SocketAddr {
    let app = router_with(shared.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    addr
}

struct Ws {
    sink: futures::stream::SplitSink<WsStream, Message>,
    stream: futures::stream::SplitStream<WsStream>,
}

impl Ws {
    async fn connect(addr: SocketAddr) -> Self {
        let (ws, _resp) = connect_async(format!("ws://{addr}/ws")).await.unwrap();
        let (sink, stream) = ws.split();
        Self { sink, stream }
    }

    async fn send_raw(&mut self, msg_type: MsgType, payload: &[u8]) {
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

    async fn hello(&mut self, watermarks: Vec<HelloWatermark>) {
        self.send_raw(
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
        let (mt, _) = self.frame().await;
        assert_eq!(mt, MsgType::HelloAck as u8, "na Hello čakáme HelloAck");
    }

    async fn frame(&mut self) -> (u8, Vec<u8>) {
        loop {
            let msg = tokio::time::timeout(RECV_TIMEOUT, self.stream.next())
                .await
                .expect("timeout: správa nedošla v časovom okne")
                .expect("stream sa zavrel predčasne")
                .expect("chyba WebSocket");
            match msg {
                Message::Binary(bytes) => {
                    let (hdr, payload) = wire::decode_frame(&bytes).expect("platný frame");
                    return (hdr.msg_type, payload.to_vec());
                }
                Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => continue,
                other => panic!("neočakávaná správa: {other:?}"),
            }
        }
    }

    async fn append(&mut self, seed: &[u8; 32], channel: ChannelId, op: &Value) -> Result<Ack, (u16, String)> {
        self.send_raw(MsgType::Record, &fin_envelope(seed, channel, op))
            .await;
        self.read_result().await
    }

    async fn read_result(&mut self) -> Result<Ack, (u16, String)> {
        loop {
            let (mt, payload) = self.frame().await;
            match MsgType::from_u8(mt) {
                Some(MsgType::Record)
                | Some(MsgType::RoleUpdate)
                | Some(MsgType::ChannelRoleUpdate) => continue,
                Some(MsgType::Ack) => return Ok(wire::decode_ack(&payload).unwrap()),
                Some(MsgType::Reject) => {
                    let r = wire::decode_reject(&payload).unwrap();
                    return Err((r.code, r.reason));
                }
                other => panic!("očakávaný Ack/Reject, prišiel typ {other:?}"),
            }
        }
    }
}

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

async fn ok(ws: &mut Ws, seed: &[u8; 32], ch: ChannelId, op: &Value) -> Ack {
    match ws.append(seed, ch, op).await {
        Ok(a) => a,
        Err((code, reason)) => panic!("operácia zamietnutá code={code} reason={reason}: {op}"),
    }
}

async fn rejected(ws: &mut Ws, seed: &[u8; 32], ch: ChannelId, op: &Value, needle: &str) -> String {
    match ws.append(seed, ch, op).await {
        Ok(ack) => panic!(
            "operácia mala byť zamietnutá ({needle}), ale prešla na seq {}: {op}",
            ack.node_seq
        ),
        Err((code, reason)) => {
            assert_eq!(code, REJECT_RECORD, "kód rejectu: {reason}");
            assert!(
                reason.contains(needle),
                "dôvod rejectu neobsahuje „{needle}“: {reason}"
            );
            reason
        }
    }
}

// --- operácie (pevný `ts`, D-35) -------------------------------------------

const TS: i64 = 1_767_225_600;

fn op_value(op_id: &str, kind: &str, book_id: &str, by: &str, data: Value) -> Value {
    json!({
        "op_id": op_id,
        "type": kind,
        "book_id": book_id,
        "ts": TS,
        "by": by,
        "data": data,
    })
}

fn op_json(op_id: &str, kind: &str, book_id: &str, by: &str, data: Value) -> String {
    op_value(op_id, kind, book_id, by, data).to_string()
}

fn op_json_ev(
    op_id: &str,
    kind: &str,
    book_id: &str,
    by: &str,
    data: Value,
    expected_version: i64,
) -> String {
    let mut op = op_value(op_id, kind, book_id, by, data);
    op["expected_version"] = json!(expected_version);
    op.to_string()
}

fn with(mut data: Value, extra: Value) -> Value {
    let map = data.as_object_mut().expect("data je objekt");
    for (k, v) in extra.as_object().expect("extra je objekt") {
        map.insert(k.clone(), v.clone());
    }
    data
}

/// **Produkčná postupnosť** bez HTTP: tvar → brána → aplikácia.
fn submit(shared: &SharedStore, op: &str, author_hex: &str, record_byte: u8) -> Result<(), (String, StoreError)> {
    let parsed = finance::parse_op(op)
        .map_err(|e| (e.reason, StoreError::ModuleFailure(String::new())))?;
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let limits = ModuleLimits::default();
    finance::gate_op(s.read_conn(), &parsed, author_hex, true, &limits)
        .map_err(|e| (e.reason, StoreError::ModuleFailure(String::new())))?;
    finance::apply_op(s.read_conn(), &parsed, &RecordHash([record_byte; 32]))
        .map_err(|e| (format!("{e}"), e))
}

/// Aplikácia **bez brány** — to, čo robí replay pri rebuildu.
fn apply_only(shared: &SharedStore, op: &str, record_byte: u8) -> Result<(), StoreError> {
    let parsed = finance::parse_op(op).expect("tvar operácie musí platiť (Live parse)");
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    finance::apply_op(s.read_conn(), &parsed, &RecordHash([record_byte; 32]))
}

fn gate_only(shared: &SharedStore, op: &str, author_hex: &str, book_known: bool) -> Result<(), String> {
    let parsed = finance::parse_op(op).expect("tvar operácie musí platiť (Live parse)");
    let limits = ModuleLimits::default();
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    finance::gate_op(s.read_conn(), &parsed, author_hex, book_known, &limits).map_err(|e| e.reason)
}

fn shape_error(op: &str) -> String {
    finance::parse_op(op)
        .map(|_| String::new())
        .unwrap_err()
        .reason
}

/// Jeden stĺpec — čitateľná chybová správa; `NULL` je viditeľný ako
/// `(null)`, nie tichá prázdna hodnota.
fn col(shared: &SharedStore, table: &str, id_col: &str, column: &str, book_id: &str, id: &str) -> String {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let value = s
        .read_conn()
        .query_row(
            &format!("SELECT {column} FROM {table} WHERE book_id = ?1 AND {id_col} = ?2"),
            rusqlite::params![book_id, id],
            |r| r.get::<_, rusqlite::types::Value>(0),
        )
        .unwrap_or_else(|e| panic!("dotaz {table}.{column}: {e}"));
    match value {
        rusqlite::types::Value::Null => "(null)".to_string(),
        rusqlite::types::Value::Integer(i) => i.to_string(),
        rusqlite::types::Value::Real(f) => f.to_string(),
        rusqlite::types::Value::Text(t) => t,
        rusqlite::types::Value::Blob(b) => format!("<{} bajtov>", b.len()),
    }
}

fn price_col(shared: &SharedStore, column: &str, book_id: &str, stock_id: &str, date: &str) -> String {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let value = s
        .read_conn()
        .query_row(
            "SELECT {column} FROM fin_price WHERE book_id = ?1 AND stock_id = ?2 AND date = ?3"
                .replace("{column}", column)
                .as_str(),
            rusqlite::params![book_id, stock_id, date],
            |r| r.get::<_, rusqlite::types::Value>(0),
        )
        .unwrap_or_else(|e| panic!("dotaz fin_price.{column}: {e}"));
    match value {
        rusqlite::types::Value::Null => "(null)".to_string(),
        rusqlite::types::Value::Integer(i) => i.to_string(),
        rusqlite::types::Value::Real(f) => f.to_string(),
        rusqlite::types::Value::Text(t) => t,
        rusqlite::types::Value::Blob(b) => format!("<{} bajtov>", b.len()),
    }
}

// --- fixtúry ---------------------------------------------------------------

fn stock_data(stock_id: &str, account_id: &str, name: &str) -> Value {
    json!({
        "stock_id": stock_id,
        "account_id": account_id,
        "name": name,
        "opened_on": "2026-01-05",
    })
}

fn buy_data(trade_id: &str, lot_id: &str, stock_id: &str) -> Value {
    json!({
        "trade_id": trade_id,
        "lot_id": lot_id,
        "stock_id": stock_id,
        "date": "2026-02-01",
        "units": "100.0",
        "unit_price": "10.50",
        "commission_minor": 500,
    })
}

fn sell_data(trade_id: &str, stock_id: &str) -> Value {
    json!({
        "trade_id": trade_id,
        "stock_id": stock_id,
        "date": "2026-03-01",
        "units": "30",
        "unit_price": "20",
        "commission_minor": 100,
    })
}

fn cash_data(trade_id: &str, stock_id: &str) -> Value {
    json!({
        "trade_id": trade_id,
        "stock_id": stock_id,
        "effect": "dividend",
        "date": "2026-04-01",
        "amount_minor": 1234,
    })
}

fn price_data(stock_id: &str, date: &str) -> Value {
    json!({
        "stock_id": stock_id,
        "date": date,
        "price": "11.250",
        "source": "manual",
    })
}

// ===========================================================================
// 1) všetkých sedem opov sa aplikuje a riadky sedia
// ===========================================================================

/// **Každý zo siedmich opov prejde produkčnými dverami a riadok sedí.**
/// `units`/`unit_price` sa ukladajú **normalizované** (`100.0` → `100`,
/// `10.50` → `10.5`, D-35 kanonický TEXT), `gross_minor` **neposiela
/// payload** — počíta ho doména (`money_from_units_price`, jediné
/// zaokrúhlenie): `100 × 10.5 = 1050.00 EUR → 105000`, a
/// `3 × 1.005 = 3.015 → 3.02 → 302` (half-away-from-zero, D-35).
/// `lot_id` je len na nákupe; predaj, peňažný pohyb ani cena ho nemajú.
#[tokio::test]
async fn wi350_sedem_opov_aplikuje_a_riadky_sedia() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, hex) = book_rest(&app, &shared, "wi350-ops").await;
    let ucet = make_account(&app, &token, &book_id, "Brokerka", "investment", "EUR").await;

    let stock = "d1d1d1d1-0000-4000-8000-000000000001";
    let op = op_json(
        "aaaa0001-0000-4000-8000-000000000001",
        "stock_create",
        &book_id,
        &hex,
        with(stock_data(stock, &ucet, "  ACME Industries  "), json!({"symbol": "  ACME  ", "note": "dlhodoby"})),
    );
    submit(&shared, &op, &hex, 1).expect("stock_create musí prejsť");
    assert_eq!(col(&shared, "fin_stock", "stock_id", "name", &book_id, stock), "ACME Industries");
    assert_eq!(col(&shared, "fin_stock", "stock_id", "symbol", &book_id, stock), "ACME");
    assert_eq!(col(&shared, "fin_stock", "stock_id", "note", &book_id, stock), "dlhodoby");
    assert_eq!(col(&shared, "fin_stock", "stock_id", "opened_on", &book_id, stock), "2026-01-05");
    assert_eq!(col(&shared, "fin_stock", "stock_id", "version", &book_id, stock), "1");
    assert_eq!(col(&shared, "fin_stock", "stock_id", "created_at", &book_id, stock), TS.to_string());
    assert_eq!(col(&shared, "fin_stock", "stock_id", "created_by", &book_id, stock), hex);

    // nákup: LOT + normalizované texty + gross počítaný doménou
    let t1 = "d1d1d1d1-0000-4000-8000-000000000011";
    let lot1 = "d1d1d1d1-0000-4000-8000-000000000021";
    let op = op_json("aaaa0002-0000-4000-8000-000000000002", "trade_buy", &book_id, &hex, buy_data(t1, lot1, stock));
    submit(&shared, &op, &hex, 2).expect("trade_buy musí prejsť");
    assert_eq!(col(&shared, "fin_trade", "trade_id", "trade_type", &book_id, t1), "buy");
    assert_eq!(col(&shared, "fin_trade", "trade_id", "lot_id", &book_id, t1), lot1);
    assert_eq!(col(&shared, "fin_trade", "trade_id", "units", &book_id, t1), "100");
    assert_eq!(col(&shared, "fin_trade", "trade_id", "unit_price", &book_id, t1), "10.5");
    assert_eq!(col(&shared, "fin_trade", "trade_id", "gross_minor", &book_id, t1), "105000");
    assert_eq!(col(&shared, "fin_trade", "trade_id", "commission_minor", &book_id, t1), "500");
    assert_eq!(col(&shared, "fin_trade", "trade_id", "amount_minor", &book_id, t1), "(null)");
    assert_eq!(col(&shared, "fin_trade", "trade_id", "to_stock_id", &book_id, t1), "(null)");

    // druhé zaokrúhlenie? nie — doména zaokrúhli RAZ: 3 × 1.005 = 3.015 → 3.02
    let t2 = "d1d1d1d1-0000-4000-8000-000000000012";
    let lot2 = "d1d1d1d1-0000-4000-8000-000000000022";
    let op = op_json(
        "aaaa0003-0000-4000-8000-000000000003",
        "trade_buy",
        &book_id,
        &hex,
        with(buy_data(t2, lot2, stock), json!({"units": "3", "unit_price": "1.005", "commission_minor": 0})),
    );
    submit(&shared, &op, &hex, 3).expect("trade_buy s zaokrúhlením musí prejsť");
    assert_eq!(col(&shared, "fin_trade", "trade_id", "gross_minor", &book_id, t2), "302");

    // predaj: LOT nesmie mať (vetva buy/sell DDL ho zakazuje, kľúče ho zakážu)
    let t3 = "d1d1d1d1-0000-4000-8000-000000000013";
    let op = op_json("aaaa0004-0000-4000-8000-000000000004", "trade_sell", &book_id, &hex, sell_data(t3, stock));
    submit(&shared, &op, &hex, 4).expect("trade_sell musí prejsť");
    assert_eq!(col(&shared, "fin_trade", "trade_id", "trade_type", &book_id, t3), "sell");
    assert_eq!(col(&shared, "fin_trade", "trade_id", "lot_id", &book_id, t3), "(null)");
    assert_eq!(col(&shared, "fin_trade", "trade_id", "gross_minor", &book_id, t3), "60000");

    // peňažný pohyb: len `amount_minor`, zvyšok NULL (druhá vetva CHECK)
    let t4 = "d1d1d1d1-0000-4000-8000-000000000014";
    let op = op_json("aaaa0005-0000-4000-8000-000000000005", "trade_cash", &book_id, &hex, cash_data(t4, stock));
    submit(&shared, &op, &hex, 5).expect("trade_cash musí prejsť");
    assert_eq!(col(&shared, "fin_trade", "trade_id", "trade_type", &book_id, t4), "dividend");
    assert_eq!(col(&shared, "fin_trade", "trade_id", "amount_minor", &book_id, t4), "1234");
    assert_eq!(col(&shared, "fin_trade", "trade_id", "units", &book_id, t4), "(null)");
    assert_eq!(col(&shared, "fin_trade", "trade_id", "gross_minor", &book_id, t4), "(null)");
    assert_eq!(col(&shared, "fin_trade", "trade_id", "lot_id", &book_id, t4), "(null)");

    // cena manual: provider NULL; cena provider: provider povinný (CHECK zrkadlený)
    let op = op_json("aaaa0006-0000-4000-8000-000000000006", "price_set", &book_id, &hex, price_data(stock, "2026-05-01"));
    submit(&shared, &op, &hex, 6).expect("price_set manual musí prejsť");
    assert_eq!(price_col(&shared, "price", &book_id, stock, "2026-05-01"), "11.25");
    assert_eq!(price_col(&shared, "source", &book_id, stock, "2026-05-01"), "manual");
    assert_eq!(price_col(&shared, "provider", &book_id, stock, "2026-05-01"), "(null)");
    let op = op_json(
        "aaaa0007-0000-4000-8000-000000000007",
        "price_set",
        &book_id,
        &hex,
        with(price_data(stock, "2026-05-02"), json!({"source": "provider", "provider": "yfinance"})),
    );
    submit(&shared, &op, &hex, 7).expect("price_set provider musí prejsť");
    assert_eq!(price_col(&shared, "provider", &book_id, stock, "2026-05-02"), "yfinance");

    // close/reopen: bez dátumu, mení sa len `version` (#4840)
    let op = op_json("aaaa0008-0000-4000-8000-000000000008", "stock_close", &book_id, &hex, json!({"stock_id": stock}));
    submit(&shared, &op, &hex, 8).expect("stock_close musí prejsť");
    assert_eq!(col(&shared, "fin_stock", "stock_id", "version", &book_id, stock), "2");
    let op = op_json("aaaa0009-0000-4000-8000-000000000009", "stock_reopen", &book_id, &hex, json!({"stock_id": stock}));
    submit(&shared, &op, &hex, 9).expect("stock_reopen musí prejsť");
    assert_eq!(col(&shared, "fin_stock", "stock_id", "version", &book_id, stock), "3");

    assert_eq!(q_i64(&shared, "SELECT COUNT(*) FROM fin_stock WHERE book_id = ?1", &[&book_id]), 1);
    assert_eq!(q_i64(&shared, "SELECT COUNT(*) FROM fin_trade WHERE book_id = ?1", &[&book_id]), 4);
    assert_eq!(q_i64(&shared, "SELECT COUNT(*) FROM fin_price WHERE book_id = ?1", &[&book_id]), 2);
}

// ===========================================================================
// 2) rolová matica + dôkaz, že žiadny op neskončil v gate_op fallbacku
// ===========================================================================

/// **Rola:** jeden riadok matice (doc 1018 §4, WI 432 / rozhodnutie #5037) —
/// všetkých sedem investičných opov zapisuje len Vlastník/Správca;
/// accountant aj reader padnú na **`not_manager`** (tá istá hladina ako
/// `asset_*`). Investície sú majetok knihy — obchod mení jeho objem a cena
/// menuje imanie, ktoré vidia všetci čitatelia — preto tu neplatí riadok
/// transakcií.
///
/// **Dôkaz o fallbacku:** `gate_op` má na konci `else { Ok(()) }` — rodina,
/// ktorú rozcestník nevidí, ním prejde **bez kontroly role**. Test púšťa
/// všetkých sedem opov cez bránu menom Čitateľa a vyžaduje chybu pri **každom**:
/// keby `investments::is_investment_op` v `gate_op` chýbalo, fallback by
/// vrátil `Ok(())` a `expect_err` praskne s menom opu. Toto je priamy dôkaz,
/// nie tvrdenie.
#[tokio::test]
async fn wi350_brana_rolova_matica_a_ziadny_op_neskonci_v_fallbacku() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, owner_token, _seed) = book(&app, &shared, "wi350-role").await;
    let (ucetnik, _) = add_member(&app, &shared, &owner_token, &book_id, "wi350-r-ucetnik", "accountant").await;
    let (citac, _) = add_member(&app, &shared, &owner_token, &book_id, "wi350-r-citac", "reader").await;
    let (spravca, _) = add_member(&app, &shared, &owner_token, &book_id, "wi350-r-spravca", "manager").await;
    let ucet = make_account(&app, &owner_token, &book_id, "Brokerka", "investment", "EUR").await;

    let stock = "d2d2d2d2-0000-4000-8000-000000000001";
    let trade = "d2d2d2d2-0000-4000-8000-000000000011";
    let lot = "d2d2d2d2-0000-4000-8000-000000000021";

    // (a) všetkých sedem menom Čitateľa → brána MUSÍ odmietnuť menom role
    let vsetky: [(&str, &str, Value); 7] = [
        ("stock_create", "bbbb0001-0000-4000-8000-000000000001", stock_data(stock, &ucet, "ACME")),
        ("stock_close", "bbbb0002-0000-4000-8000-000000000002", json!({"stock_id": stock})),
        ("stock_reopen", "bbbb0003-0000-4000-8000-000000000003", json!({"stock_id": stock})),
        ("trade_buy", "bbbb0004-0000-4000-8000-000000000004", buy_data(trade, lot, stock)),
        ("trade_sell", "bbbb0005-0000-4000-8000-000000000005", sell_data("d2d2d2d2-0000-4000-8000-000000000012", stock)),
        ("trade_cash", "bbbb0006-0000-4000-8000-000000000006", cash_data("d2d2d2d2-0000-4000-8000-000000000013", stock)),
        ("price_set", "bbbb0007-0000-4000-8000-000000000007", price_data(stock, "2026-05-01")),
    ];
    for (kind, op_id, data) in vsetky {
        // WI 432 (#5037): všetky investičné zápisy majú ten istý kód —
        // `not_manager`, nie len odmietnutie
        let expected = "not_manager";
        let op = op_json(op_id, kind, &book_id, &citac, data.clone());
        let err = gate_only(&shared, &op, &citac, true)
            .expect_err(&format!("{kind}: čitateľ MUSÍ padnúť na roli — ak toto padlo na Ok(()), op skončil v gate_op fallbacku bez kontroly role"));
        assert!(err.contains(expected), "{kind}: očakávaný {expected}, prišlo: {err}");
    }

    // (b) Účtovník: nesmie inventúru ani cenu (#5037) — v oboch prípadoch
    // menovaný kód `not_manager`, nie sémantická veta až za rolou
    let op = op_json("bbbb0008-0000-4000-8000-000000000008", "stock_create", &book_id, &ucetnik, stock_data(stock, &ucet, "ACME"));
    let err = gate_only(&shared, &op, &ucetnik, true).expect_err("účtovník nesmie zakladať cenné papiere");
    assert!(err.contains("not_manager"), "prišlo: {err}");
    let op = op_json("bbbb0009-0000-4000-8000-000000000009", "price_set", &book_id, &ucetnik, price_data(stock, "2026-05-01"));
    let err = gate_only(&shared, &op, &ucetnik, true).expect_err("účtovník nesmie nastavovať cenu investície (#5037)");
    assert!(err.contains("not_manager"), "prišlo: {err}");

    // (c) Správca smie inventúru (brána prejde, stav účtu sedí):
    let op = op_json("bbbb000a-0000-4000-8000-00000000000a", "stock_create", &book_id, &spravca, stock_data(stock, &ucet, "ACME"));
    gate_only(&shared, &op, &spravca, true).expect("správca musí pustiť stock_create");

    // (d) cudzia kniha: `book_not_found` skôr, než brána prezradí čokoľvek iné
    let (_cudzia, _t, cudzi_hex) = book_rest(&app, &shared, "wi350-role-cudzia").await;
    let op = op_json("bbbb000c-0000-4000-8000-00000000000c", "stock_create", &book_id, &cudzi_hex, stock_data(stock, &ucet, "ACME"));
    let err = gate_only(&shared, &op, &cudzi_hex, false).expect_err("neznáma kniha musí padnúť");
    assert!(err.contains("book_not_found"), "prišlo: {err}");

    // (e) Čitateľ ani pri obchode neprejde — `not_manager` (#5037)
    let op = op_json("bbbb000d-0000-4000-8000-00000000000d", "trade_buy", &book_id, &citac, buy_data(trade, lot, stock));
    let err = gate_only(&shared, &op, &citac, true).expect_err("čitateľ nesmie obchodovať");
    assert!(err.contains("not_manager"), "prišlo: {err}");

    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_stock WHERE book_id = ?1", &[&book_id]),
        0,
        "žiadne odmietnuté volanie nič nezapísalo"
    );
}

// ===========================================================================
// 2b) WI 432 (rozhodnutie #5037): jeden riadok matice — pin nad všetkými
//     siedmimi opmi naraz, aby zmena nemohla zabudnúť jeden typ
// ===========================================================================

/// **Pin WI 432:** `manager` **prejde bránou** na všetkých siedmich
/// investičných operáciách a `accountant`, `member` aj `reader` dostanú na
/// všetkých siedmich **doslovne `not_manager`** (D-127: klient sa rozhoduje
/// menom kódu — kód musí byť jeden predvídateľný, nie dva). Mená opov sú
/// vypísané explicitne, nie cez `INVESTMENT_OP_TYPES`, aby pin nepridal
/// ôsmy typ zadarmo bez vedomia autora.
#[tokio::test]
async fn wi432_manager_prejde_7x_a_zvysok_dostane_not_manager() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, owner_id, owner_token, _seed) = book(&app, &shared, "wi432-matica").await;
    let owner = to_hex(&owner_id);
    let (ucetnik, _) = add_member(&app, &shared, &owner_token, &book_id, "wi432-m-ucetnik", "accountant").await;
    let (clen, _) = add_member(&app, &shared, &owner_token, &book_id, "wi432-m-clen", "member").await;
    let (citac, _) = add_member(&app, &shared, &owner_token, &book_id, "wi432-m-citac", "reader").await;
    let (spravca, _) = add_member(&app, &shared, &owner_token, &book_id, "wi432-m-spravca", "manager").await;
    let ucet = make_account(&app, &owner_token, &book_id, "Brokerka", "investment", "EUR").await;

    // akcia existuje — sémantické kontroly brány (stock_not_found a i.)
    // nesmú maskovať rolový verdikt; manager na nich musí prejsť čisto
    let stock = "e9e9e9e9-0000-4000-8000-000000000001";
    let op = op_json("a1a10001-0000-4000-8000-000000000001", "stock_create", &book_id, &owner, stock_data(stock, &ucet, "ACME"));
    submit(&shared, &op, &owner, 1).expect("owner vytvorí akciu");

    const OPY: [&str; 7] = [
        "stock_create", "stock_close", "stock_reopen",
        "trade_buy", "trade_sell", "trade_cash", "price_set",
    ];
    let data_for = |kind: &str, i: usize| -> Value {
        match kind {
            "stock_create" => stock_data(&format!("e9e9e9e9-0000-4000-8000-00000000001{i}"), &ucet, "Nova"),
            "stock_close" | "stock_reopen" => json!({"stock_id": stock}),
            "trade_buy" => buy_data(
                &format!("e9e9e9e9-0000-4000-8000-00000000002{i}"),
                &format!("e9e9e9e9-0000-4000-8000-00000000003{i}"),
                stock,
            ),
            "trade_sell" => sell_data(&format!("e9e9e9e9-0000-4000-8000-00000000002{i}"), stock),
            "trade_cash" => cash_data(&format!("e9e9e9e9-0000-4000-8000-00000000002{i}"), stock),
            _ => price_data(stock, &format!("2026-06-0{}", i + 1)),
        }
    };

    // (a) manager: všetkých sedem **prejde bránou** (brána sama nič nezapíše)
    for (i, kind) in OPY.iter().enumerate() {
        let op = op_json(&format!("a1a1001{i}-0000-4000-8000-00000000000a"), kind, &book_id, &spravca, data_for(kind, i));
        gate_only(&shared, &op, &spravca, true)
            .unwrap_or_else(|e| panic!("manager MUSÍ prejsť bránou na {kind}: {e}"));
    }

    // (b) accountant, member, reader: všetkých sedem → doslovne `not_manager`
    for (j, who) in [("accountant", &ucetnik), ("member", &clen), ("reader", &citac)].into_iter().enumerate() {
        for (i, kind) in OPY.iter().enumerate() {
            let op = op_json(&format!("a1a100{}{}-0000-4000-8000-00000000000b", j + 2, i), kind, &book_id, who.1, data_for(kind, i));
            let err = gate_only(&shared, &op, who.1, true)
                .expect_err(&format!("{} MUSÍ padnúť na {kind} (#5037)", who.0));
            assert!(err.contains("not_manager"), "{}: {kind}: očakávaný not_manager, prišlo: {err}", who.0);
        }
    }

    // odmietnuté bránové volania nič nezapísali — okrem vlastnej akcie nič
    assert_eq!(q_i64(&shared, "SELECT COUNT(*) FROM fin_stock WHERE book_id = ?1", &[&book_id]), 1);
    assert_eq!(q_i64(&shared, "SELECT COUNT(*) FROM fin_trade WHERE book_id = ?1", &[&book_id]), 0);
    assert_eq!(q_i64(&shared, "SELECT COUNT(*) FROM fin_price WHERE book_id = ?1", &[&book_id]), 0);
}

// ===========================================================================
// 3) WS rozcestník: rodina je známa a brána odpovedá rolou, nie `neznamy typ`
// ===========================================================================

/// **Druhá polovica tej istej brány:** `pre_append_check` má vlastný
/// rodinový OR-zoznam a rodina, ktorá v ňom chýba, padne na
/// `fin.op: neznamy typ` — inú vetu, než dáva rolová brána (presne tento
/// defekt chytil `wi349_feed_fin_asset_zmeni_sucet`). Test tvrdí, že
/// investičné opy sa **nikdy** neobjavia s vetou `neznamy typ`.
#[tokio::test]
async fn wi350_ws_rodina_poznana_a_brana_nepoveda_neznamy_typ() {
    let shared = store();
    let app = router_with(shared.clone());
    let addr = spawn(&shared).await;
    let (book_id, ch, owner_id, owner_token, owner_seed) = book(&app, &shared, "wi350-ws").await;
    let hex = to_hex(&owner_id);
    let (ucetnik, ucetnik_seed) = add_member(&app, &shared, &owner_token, &book_id, "wi350-w-ucetnik", "accountant").await;
    let (citac, citac_seed) = add_member(&app, &shared, &owner_token, &book_id, "wi350-w-citac", "reader").await;
    let ucet = make_account(&app, &owner_token, &book_id, "Brokerka", "investment", "EUR").await;

    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;

    let stock = "d3d3d3d3-0000-4000-8000-000000000001";

    // účtovník → stock_create: musí padnúť na ROLI, nie na neznámom type
    let veta = rejected(
        &mut ws,
        &ucetnik_seed,
        ch,
        &op_value("cccc0001-0000-4000-8000-000000000001", "stock_create", &book_id, &ucetnik, stock_data(stock, &ucet, "ACME")),
        "not_manager",
    )
    .await;
    assert!(!veta.contains("neznamy typ"), "WS musí poznať rodinu investícií a odmietnuť ROLOU: {veta}");

    // čitateľ → trade_cash: jeden riadok matice (#5037), `not_manager`
    let veta = rejected(
        &mut ws,
        &citac_seed,
        ch,
        &op_value("cccc0002-0000-4000-8000-000000000002", "trade_cash", &book_id, &citac, cash_data("d3d3d3d3-0000-4000-8000-000000000011", stock)),
        "not_manager",
    )
    .await;
    assert!(!veta.contains("neznamy typ"), "WS musí poznať rodinu investícií a odmietnuť ROLOU: {veta}");

    // vlastník: celá séria prejde cez WS (potvrdzuje, že všetky štyri
    // rozcestníky — parse/gate/pre-append/apply — rodinu poznajú)
    ok(&mut ws, &owner_seed, ch, &op_value("cccc0003-0000-4000-8000-000000000003", "stock_create", &book_id, &hex, stock_data(stock, &ucet, "ACME"))).await;
    ok(&mut ws, &owner_seed, ch, &op_value("cccc0004-0000-4000-8000-000000000004", "trade_buy", &book_id, &hex, buy_data("d3d3d3d3-0000-4000-8000-000000000012", "d3d3d3d3-0000-4000-8000-000000000021", stock))).await;
    ok(&mut ws, &owner_seed, ch, &op_value("cccc0005-0000-4000-8000-000000000005", "trade_sell", &book_id, &hex, sell_data("d3d3d3d3-0000-4000-8000-000000000013", stock))).await;
    ok(&mut ws, &owner_seed, ch, &op_value("cccc0006-0000-4000-8000-000000000006", "trade_cash", &book_id, &hex, cash_data("d3d3d3d3-0000-4000-8000-000000000014", stock))).await;
    ok(&mut ws, &owner_seed, ch, &op_value("cccc0007-0000-4000-8000-000000000007", "price_set", &book_id, &hex, price_data(stock, "2026-05-01"))).await;
    ok(&mut ws, &owner_seed, ch, &op_value("cccc0008-0000-4000-8000-000000000008", "stock_close", &book_id, &hex, json!({"stock_id": stock}))).await;
    ok(&mut ws, &owner_seed, ch, &op_value("cccc0009-0000-4000-8000-000000000009", "stock_reopen", &book_id, &hex, json!({"stock_id": stock}))).await;

    assert_eq!(q_i64(&shared, "SELECT COUNT(*) FROM fin_trade WHERE book_id = ?1", &[&book_id]), 3);
    assert_eq!(col(&shared, "fin_stock", "stock_id", "version", &book_id, stock), "3");
}

// ===========================================================================
// 4) validate_shape zrkadlí CHECK vetvy a odmietne deformovaný payload
// ===========================================================================

/// **Karta: `validate_shape` musí zrkadliť trojvetvový `CHECK` `fin_trade`,
/// aby deformovaný payload nespadol na SQL až pri zápise.** Každé odmietnutie
/// meria jednu vetvu: buy/sell vetva zakazuje `amount_minor`/`to_stock_id`,
/// peňažná vetva zakazuje `units`/`unit_price`/`commission_minor`/`lot_id`,
/// `lot_id` je povinný len pri nákupe; `CHECK` `fin_price` viaže `provider`
/// na `source='provider'`. Plus doménové hranice: 8 desatinných miest,
/// kladné kusy, nezáporná cena, nezáporné minor units.
#[tokio::test]
async fn wi350_validate_shape_zrkadli_check_vetvy() {
    let book_id = "9e9e9e9e-0000-4000-8000-000000000001";
    let hex = "aa".repeat(32); // `by` = 64-hex account id (parse_op to vyžaduje)
    let hex = hex.as_str();
    let stock = "d4d4d4d4-0000-4000-8000-000000000001";
    let ucet = "d4d4d4d4-0000-4000-8000-000000000009";
    let t = "d4d4d4d4-0000-4000-8000-000000000011";
    let lot = "d4d4d4d4-0000-4000-8000-000000000021";

    // --- vetva buy/sell: zakázané stĺpce peňažnej vetvy ---
    let op = op_json("dddd0001-0000-4000-8000-000000000001", "trade_buy", book_id, hex, with(buy_data(t, lot, stock), json!({"amount_minor": 5})));
    assert!(shape_error(&op).contains("unknown_field"), "buy s amount_minor: {}", shape_error(&op));
    let op = op_json("dddd0002-0000-4000-8000-000000000002", "trade_sell", book_id, hex, with(sell_data(t, stock), json!({"to_stock_id": stock})));
    assert!(shape_error(&op).contains("unknown_field"), "sell s to_stock_id: {}", shape_error(&op));
    let op = op_json("dddd0003-0000-4000-8000-000000000003", "trade_sell", book_id, hex, with(sell_data(t, stock), json!({"lot_id": lot})));
    assert!(shape_error(&op).contains("unknown_field"), "sell s lot_id: {}", shape_error(&op));
    // nákup bez LOTu: doména (`Buy`) LOT vyžaduje, DDL ho nedokáže per vetva
    let op = op_json("dddd0004-0000-4000-8000-000000000004", "trade_buy", book_id, hex, with(buy_data(t, lot, stock), json!({"lot_id": Value::Null})));
    assert!(shape_error(&op).contains("lot_id"), "buy bez lot_id: {}", shape_error(&op));
    // `gross_minor` payload nenosí nikdy — počíta ho doména
    let op = op_json("dddd0005-0000-4000-8000-000000000005", "trade_buy", book_id, hex, with(buy_data(t, lot, stock), json!({"gross_minor": 1})));
    assert!(shape_error(&op).contains("unknown_field"), "buy s gross_minor: {}", shape_error(&op));

    // --- peňažná vetva: zakázané kusové stĺpce ---
    let op = op_json("dddd0006-0000-4000-8000-000000000006", "trade_cash", book_id, hex, with(cash_data(t, stock), json!({"units": "1"})));
    assert!(shape_error(&op).contains("unknown_field"), "cash s units: {}", shape_error(&op));
    let op = op_json("dddd0007-0000-4000-8000-000000000007", "trade_cash", book_id, hex, with(cash_data(t, stock), json!({"commission_minor": 1})));
    assert!(shape_error(&op).contains("unknown_field"), "cash s commission_minor: {}", shape_error(&op));
    let op = op_json("dddd0008-0000-4000-8000-000000000008", "trade_cash", book_id, hex, with(cash_data(t, stock), json!({"lot_id": lot})));
    assert!(shape_error(&op).contains("unknown_field"), "cash s lot_id: {}", shape_error(&op));
    let op = op_json("dddd0009-0000-4000-8000-000000000009", "trade_cash", book_id, hex, with(cash_data(t, stock), json!({"effect": "transfer"})));
    let err = shape_error(&op);
    assert!(err.contains("effect") && err.contains("deposit | withdrawal | dividend | fee"), "cash s effect transfer (kusový kód): {err}");

    // --- CHECK fin_price: provider ⟺ source='provider' ---
    let op = op_json("dddd000a-0000-4000-8000-00000000000a", "price_set", book_id, hex, with(price_data(stock, "2026-05-01"), json!({"provider": "yfinance"})));
    assert!(shape_error(&op).contains("provider"), "manual s provider: {}", shape_error(&op));
    let op = op_json("dddd000b-0000-4000-8000-00000000000b", "price_set", book_id, hex, with(price_data(stock, "2026-05-01"), json!({"source": "provider"})));
    assert!(shape_error(&op).contains("provider"), "provider bez providera: {}", shape_error(&op));

    // --- doménové hranice (D-35: 8 desatinných miest; kusy kladné) ---
    let op = op_json("dddd000c-0000-4000-8000-00000000000c", "trade_buy", book_id, hex, with(buy_data(t, lot, stock), json!({"units": "1.123456789"})));
    assert!(shape_error(&op).contains("desatinnych"), "units 9 dp: {}", shape_error(&op));
    let op = op_json("dddd000d-0000-4000-8000-00000000000d", "trade_buy", book_id, hex, with(buy_data(t, lot, stock), json!({"units": "-5"})));
    assert!(shape_error(&op).contains("kladne"), "units záporné: {}", shape_error(&op));
    let op = op_json("dddd000e-0000-4000-8000-00000000000e", "trade_buy", book_id, hex, with(buy_data(t, lot, stock), json!({"unit_price": "-1"})));
    assert!(shape_error(&op).contains("nezaporna"), "unit_price záporná: {}", shape_error(&op));
    let op = op_json("dddd000f-0000-4000-8000-00000000000f", "trade_buy", book_id, hex, with(buy_data(t, lot, stock), json!({"units": "nan"})));
    assert!(shape_error(&op).contains("kanonicke"), "units 'nan': {}", shape_error(&op));
    let op = op_json("dddd0010-0000-4000-8000-000000000010", "trade_buy", book_id, hex, with(buy_data(t, lot, stock), json!({"commission_minor": -5})));
    assert!(shape_error(&op).contains("zaporna"), "commission záporná: {}", shape_error(&op));
    let op = op_json("dddd0011-0000-4000-8000-000000000011", "trade_buy", book_id, hex, with(buy_data(t, lot, stock), json!({"commission_minor": 1.5})));
    assert!(shape_error(&op).contains("cele cislo"), "commission 1.5 (float): {}", shape_error(&op));

    // --- stock_create: doménové stropy a dátum ---
    let op = op_json("dddd0012-0000-4000-8000-000000000012", "stock_create", book_id, hex, stock_data(stock, ucet, "   "));
    assert!(shape_error(&op).contains("nazov"), "prázdny názov: {}", shape_error(&op));
    let op = op_json("dddd0013-0000-4000-8000-000000000013", "stock_create", book_id, hex, with(stock_data(stock, ucet, "ACME"), json!({"opened_on": "2026-13-40"})));
    assert!(shape_error(&op).contains("ISO datum"), "zlý dátum: {}", shape_error(&op));
    let op = op_json("dddd0014-0000-4000-8000-000000000014", "stock_create", book_id, hex, with(stock_data(stock, ucet, "ACME"), json!({"ticker": "ACME"})));
    assert!(shape_error(&op).contains("unknown_field"), "neznámy kľúč ticker: {}", shape_error(&op));

    // --- close/reopen: dátum uzavretia si nevymýšľame (#4840) ---
    let op = op_json("dddd0015-0000-4000-8000-000000000015", "stock_close", book_id, hex, with(json!({"stock_id": stock}), json!({"closed_on": "2026-06-01"})));
    assert!(shape_error(&op).contains("unknown_field"), "close s closed_on: {}", shape_error(&op));

    // --- cudzí typ patrí registrácii, nie rodine ---
    let op = op_json("dddd0016-0000-4000-8000-000000000016", "stock_destroy", book_id, hex, json!({"stock_id": stock}));
    assert!(shape_error(&op).contains("neznamy typ"), "stock_destroy: {}", shape_error(&op));
}

// ===========================================================================
// 5) CHECK na SQL žije — všetky tri vetvy (aj transfer, ktorý opy nepíšu)
// ===========================================================================

/// **Testy musia `CHECK` dokázať, nie len tvrdiť, že je zrkadlený** (karta):
/// priamy SQL obchádza `validate_shape` a nesmie prejsť žiadna zakázaná
/// kombinácia. Transfer vetva je zámerne **nedosiahnuteľná siedmimi opmi**
/// (karta definuje sedem typov, `trade_transfer` nepridávame) — to je
/// dôvod, pre ju DDL má a prečo ju meriame na SQL, nie cez operácie.
#[tokio::test]
async fn wi350_check_na_sql_zyje_vsetky_tri_vetvy() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _token, _hex) = book_rest(&app, &shared, "wi350-check").await;
    let stock = "d5d5d5d5-0000-4000-8000-000000000001";
    let stock2 = "d5d5d5d5-0000-4000-8000-000000000002";
    let base = format!(
        "INSERT INTO fin_stock (book_id, stock_id, account_id, name, symbol, note, opened_on, created_at, created_by, version) \
         VALUES ('{book_id}', '{stock}', 'a1a1a1a1-1111-4111-8111-111111111111', 'ACME', NULL, '', '2026-01-01', 1767225600, 'aa', 1);\
         INSERT INTO fin_stock (book_id, stock_id, account_id, name, symbol, note, opened_on, created_at, created_by, version) \
         VALUES ('{book_id}', '{stock2}', 'a1a1a1a1-1111-4111-8111-111111111111', 'CPI', NULL, '', '2026-01-01', 1767225600, 'aa', 1);"
    );
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        node::modules::module_exec(&mut s, &base).expect("vlož dve akcie");
    }

    let trade_insert = |trade_id: &str, extra: &str| -> String {
        format!(
            "INSERT INTO fin_trade (book_id, trade_id, stock_id, lot_id, trade_type, to_stock_id, date, units, unit_price, gross_minor, commission_minor, amount_minor, created_at, created_by) \
             VALUES ('{book_id}', '{trade_id}', '{stock}', {extra} 1767225600, 'aa');"
        )
        .replace("{stock2}", stock2)
    };

    let sql_vetva = |s: &mut Store, sql: String, needle: &str, co: &str| {
        let err = node::modules::module_exec(s, &sql).expect_err(co);
        let veta = format!("{err}");
        assert!(veta.contains(needle), "{co}: očakávaný {needle}, prišlo: {veta}");
    };

    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    // (1) buy vetva: `amount_minor` nesmie byť NOT NULL vedľa kusov
    sql_vetva(
        &mut s,
        trade_insert("e1e1e1e1-0000-4000-8000-000000000001", "NULL, 'buy', NULL, '2026-02-01', '10', '10', 100, 0, 999,"),
        "CHECK constraint failed",
        "buy s amount_minor NOT NULL musí padnúť na CHECK",
    );
    // (2) peňažná vetva: kusy vedľa sumy nesmú
    sql_vetva(
        &mut s,
        trade_insert("e1e1e1e1-0000-4000-8000-000000000002", "NULL, 'dividend', NULL, '2026-02-01', '10', NULL, NULL, NULL, 500,"),
        "CHECK constraint failed",
        "dividend s units musí padnúť na CHECK",
    );
    // (3) transfer vetva: bez `to_stock_id` nesmie
    sql_vetva(
        &mut s,
        trade_insert("e1e1e1e1-0000-4000-8000-000000000003", "NULL, 'transfer', NULL, '2026-02-01', '10', NULL, NULL, NULL, NULL,"),
        "CHECK constraint failed",
        "transfer bez to_stock_id musí padnúť na CHECK",
    );
    // (4) transfer vetva: s LOTom nesmie (LOT je stĺpec nákupu)
    sql_vetva(
        &mut s,
        trade_insert("e1e1e1e1-0000-4000-8000-000000000004", "'e1e1e1e1-0000-4000-8000-000000000021', 'transfer', '{stock2}', '2026-02-01', '10', NULL, NULL, NULL, NULL,"),
        "CHECK constraint failed",
        "transfer s lot_id musí padnúť na CHECK",
    );
    // platný transfer (schéma ho dovoľuje, opy tohto rezu ho nepíšu) prejde —
    // dôkaz, že vyššie padli na vetvu, nie na preklep v INSERTe
    node::modules::module_exec(
        &mut s,
        &trade_insert("e1e1e1e1-0000-4000-8000-000000000005", "NULL, 'transfer', '{stock2}', '2026-02-01', '10', NULL, NULL, NULL, NULL,"),
    )
    .expect("platný transfer musí prejsť");

    // parciálny unikátny index `fin_trade_lot`: LOT je jedinečný, NULL sa
    // neunikátni (dva predaje bez LOTu vedľa seba)
    node::modules::module_exec(
        &mut s,
        &trade_insert("e1e1e1e1-0000-4000-8000-000000000006", "'e1e1e1e1-0000-4000-8000-000000000022', 'buy', NULL, '2026-02-02', '5', '2', 10, 0, NULL,"),
    )
    .expect("nákup s LOTom prejde");
    sql_vetva(
        &mut s,
        trade_insert("e1e1e1e1-0000-4000-8000-000000000007", "'e1e1e1e1-0000-4000-8000-000000000022', 'buy', NULL, '2026-02-03', '5', '2', 10, 0, NULL,"),
        "UNIQUE constraint failed",
        "dvojnásobný LOT musí padnúť na parciálny unikátny index",
    );
    node::modules::module_exec(
        &mut s,
        &trade_insert("e1e1e1e1-0000-4000-8000-000000000008", "NULL, 'sell', NULL, '2026-02-04', '1', '2', 2, 0, NULL,"),
    )
    .expect("predaj bez LOTu prejde");
    node::modules::module_exec(
        &mut s,
        &trade_insert("e1e1e1e1-0000-4000-8000-000000000009", "NULL, 'sell', NULL, '2026-02-05', '1', '2', 2, 0, NULL,"),
    )
    .expect("druhý predaj bez LOTu prejde — index je PARCIÁLNY (WHERE lot_id IS NOT NULL)");
    drop(s);

    // CHECK fin_price: source/provider viazané na seba
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let err = node::modules::module_exec(
        &mut s,
        &format!(
            "INSERT INTO fin_price (book_id, stock_id, date, price, source, provider, created_at, created_by) \
             VALUES ('{book_id}', '{stock}', '2026-05-01', '10', 'manual', 'yfinance', 1767225600, 'aa');"
        ),
    )
    .expect_err("manual s provider musí padnúť na CHECK fin_price");
    assert!(format!("{err}").contains("CHECK constraint failed"), "prišlo: {err}");
}

// ===========================================================================
// 6) idempotencia (fin_applied_op) + rebuild dá tú istú sumu
// ===========================================================================

/// **Druhá aplikácia tej istej `op_id` je no-op** (`fin_applied_op`,
/// `INSERT OR IGNORE`) a **rebuild z logu dá rovnaký súčet** aj rovnaké
/// riadky (D-35: rebuild = recompute). Operácie musia byť v logu — preto WS.
#[tokio::test]
async fn wi350_idempotencia_a_rebuild_sedi() {
    let shared = store();
    let app = router_with(shared.clone());
    let addr = spawn(&shared).await;
    let (book_id, ch, owner_id, token, seed) = book(&app, &shared, "wi350-replay").await;
    let hex = to_hex(&owner_id);
    let ucet = make_account(&app, &token, &book_id, "Brokerka", "investment", "EUR").await;
    let stock = "d6d6d6d6-0000-4000-8000-000000000001";

    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let create = op_value("eeee0001-0000-4000-8000-000000000001", "stock_create", &book_id, &hex, stock_data(stock, &ucet, "ACME"));
    let buy = op_value("eeee0002-0000-4000-8000-000000000002", "trade_buy", &book_id, &hex, buy_data("d6d6d6d6-0000-4000-8000-000000000011", "d6d6d6d6-0000-4000-8000-000000000021", stock));
    let sell = op_value("eeee0003-0000-4000-8000-000000000003", "trade_sell", &book_id, &hex, sell_data("d6d6d6d6-0000-4000-8000-000000000012", stock));
    let cash = op_value("eeee0004-0000-4000-8000-000000000004", "trade_cash", &book_id, &hex, cash_data("d6d6d6d6-0000-4000-8000-000000000013", stock));
    let price = op_value("eeee0005-0000-4000-8000-000000000005", "price_set", &book_id, &hex, price_data(stock, "2026-05-01"));
    let close = op_value("eeee0006-0000-4000-8000-000000000006", "stock_close", &book_id, &hex, json!({"stock_id": stock}));
    let reopen = op_value("eeee0007-0000-4000-8000-000000000007", "stock_reopen", &book_id, &hex, json!({"stock_id": stock}));
    for op in [&create, &buy, &sell, &cash, &price, &close, &reopen] {
        ok(&mut ws, &seed, ch, op).await;
    }

    let ziva = checksum(&app, &token, &book_id).await;
    assert_eq!(q_i64(&shared, "SELECT COUNT(*) FROM fin_trade WHERE book_id = ?1", &[&book_id]), 3);
    assert_eq!(col(&shared, "fin_stock", "stock_id", "version", &book_id, stock), "3");

    // druhá aplikácia tej istej operácie (iný record hash, ten istý op_id):
    // `fin_applied_op` ju zadrží — projekcia sa nesmie posunúť
    apply_only(&shared, &buy.to_string(), 42).expect("druhý apply musí prejsť ako no-op");
    apply_only(&shared, &close.to_string(), 43).expect("druhý apply close musí prejsť ako no-op");
    assert_eq!(q_i64(&shared, "SELECT COUNT(*) FROM fin_trade WHERE book_id = ?1", &[&book_id]), 3, "druhá aplikácia nepridala riadok");
    assert_eq!(col(&shared, "fin_stock", "stock_id", "version", &book_id, stock), "3", "druhý close neposunul verziu");

    // rebuild z logu: tá istá suma, tie isté riadky, tá istá verzia
    let rebuilt = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &book_id).expect("rebuild musí pustiť investičné operácie")
    };
    assert_eq!(rebuilt, ziva, "rebuild musí dať tú istú projekciu aj súčet (D-35)");
    assert_eq!(q_i64(&shared, "SELECT COUNT(*) FROM fin_stock WHERE book_id = ?1", &[&book_id]), 1);
    assert_eq!(q_i64(&shared, "SELECT COUNT(*) FROM fin_trade WHERE book_id = ?1", &[&book_id]), 3);
    assert_eq!(q_i64(&shared, "SELECT COUNT(*) FROM fin_price WHERE book_id = ?1", &[&book_id]), 1);
    assert_eq!(col(&shared, "fin_stock", "stock_id", "version", &book_id, stock), "3", "close+reopen sa replayom zopakuje presne raz");
    assert_eq!(col(&shared, "fin_trade", "trade_id", "gross_minor", &book_id, "d6d6d6d6-0000-4000-8000-000000000011"), "105000", "gross spočíta doména v replayi rovnako");
    assert_eq!(checksum(&app, &token, &book_id).await, ziva, "cache súčtu je po rebuildu platná");
}

// ===========================================================================
// 7) close/reopen: version konflikt (409-sémantika), žiadny vymyslený dátum
// ===========================================================================

/// **Optimistický zámok je jediná stopa uzavretia** (#4840 — `closed_at` na
/// `fin_stock` nie je). `expected_version` nezhoda má tú istú
/// `expected_version`-409 sémantiku ako zvyšok modulu; dátumový kľúč v
/// `data` je `unknown_field` — uzol si nevymýšľa stĺpec, ktorý doména nevie
/// naplniť.
#[tokio::test]
async fn wi350_close_reopen_version_konflikt() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, hex) = book_rest(&app, &shared, "wi350-version").await;
    let ucet = make_account(&app, &token, &book_id, "Brokerka", "investment", "EUR").await;
    let stock = "d7d7d7d7-0000-4000-8000-000000000001";

    let op = op_json("ffff0001-0000-4000-8000-000000000001", "stock_create", &book_id, &hex, stock_data(stock, &ucet, "ACME"));
    submit(&shared, &op, &hex, 1).expect("stock_create musí prejsť");

    // zlý odhad verzie → konflikt (409-sémantika na úrovni operácie)
    let op = op_json_ev("ffff0002-0000-4000-8000-000000000002", "stock_close", &book_id, &hex, json!({"stock_id": stock}), 7);
    let (kod, _) = submit(&shared, &op, &hex, 2).expect_err("close s expected_version 7 musí padnúť");
    assert!(kod.contains("expected_version: riadok je na verzii 1"), "prišlo: {kod}");
    assert_eq!(col(&shared, "fin_stock", "stock_id", "version", &book_id, stock), "1", "konflikt nič nezmenil");

    // správny odhad → verzia 2
    let op = op_json_ev("ffff0003-0000-4000-8000-000000000003", "stock_close", &book_id, &hex, json!({"stock_id": stock}), 1);
    submit(&shared, &op, &hex, 3).expect("close s expected_version 1 musí prejsť");
    assert_eq!(col(&shared, "fin_stock", "stock_id", "version", &book_id, stock), "2");

    // reopen so zastaranou verziou → konflikt; so správnou → verzia 3
    let op = op_json_ev("ffff0004-0000-4000-8000-000000000004", "stock_reopen", &book_id, &hex, json!({"stock_id": stock}), 1);
    let (kod, _) = submit(&shared, &op, &hex, 4).expect_err("reopen s expected_version 1 musí padnúť");
    assert!(kod.contains("na verzii 2"), "prišlo: {kod}");
    let op = op_json_ev("ffff0005-0000-4000-8000-000000000005", "stock_reopen", &book_id, &hex, json!({"stock_id": stock}), 2);
    submit(&shared, &op, &hex, 5).expect("reopen s expected_version 2 musí prejsť");
    assert_eq!(col(&shared, "fin_stock", "stock_id", "version", &book_id, stock), "3");

    // close na neexistujúcej akcii → stock_not_found
    let op = op_json("ffff0006-0000-4000-8000-000000000006", "stock_close", &book_id, &hex, json!({"stock_id": "d7d7d7d7-0000-4000-8000-000000000099"}));
    let (kod, _) = submit(&shared, &op, &hex, 6).expect_err("close neexistujúcej akcie musí padnúť");
    assert!(kod.contains("stock_not_found"), "prišlo: {kod}");

    // dátum uzavretia v `data` si nevymýšľame (#4840): unknown_field
    let op = op_json("ffff0007-0000-4000-8000-000000000007", "stock_close", &book_id, &hex, with(json!({"stock_id": stock}), json!({"closed_on": "2026-06-01"})));
    assert!(shape_error(&op).contains("unknown_field"), "closed_on: {}", shape_error(&op));
}

// ===========================================================================
// 8) OP_TYPES: 59, všetkých sedem mien v bloku aj v chybovej vete
// ===========================================================================

/// **Počet typov je zmeraný, nie odhadovaný:** 52 → 59 (karta WI 350).
/// Deklarácia `[&str; N]` je autorita (kompilátor drží počet prvkov); test
/// pinuje N zo zdroja aj počet položiek v teľi, a **všetkých sedem mien**
/// musí byť v bloku aj v chybovej vete registrácie (jediný zdroj pravdy,
/// precedent wi267).
#[test]
fn wi350_op_types_obsahuje_vsetkych_7_a_pocet_sedi() {
    let src = include_str!("../src/modules/finance.rs");
    let after = src
        .split("const OP_TYPES: [&str; ")
        .nth(1)
        .expect("deklarácia `const OP_TYPES: [&str; N]` musí existovať");
    let declared: usize = after
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .parse()
        .expect("dĺžka poľa je číslo");
    assert_eq!(
        declared, 66,
        "WI 350 pridal sedem investičných opov: 52 → 59 (OK riaditeľa #4840); \
         59 → 60 spôsobil WI 496 `asset_restore` (karta pýta štvrtý \
         operčný typ rodiny `asset_*`); 60 → 62 spôsobil WI 532 \
         `expense_attachment_add`/`expense_attachment_remove` (karta pýta \
         dve opy bločku, OK riaditeľa #6414); 62 → 63 spôsobil WI 389 MR1 \
         `book_rate_upsert` (karta pýta per-knihové kurzy z MMEX, \
         rozhodnutie director-a #6783)"
    );
    let block = after
        .split_once("= [")
        .expect("inicializátor OP_TYPES")
        .1
        .split(']')
        .next()
        .expect("blok OP_TYPES");
    let entries = block.split('"').skip(1).step_by(2).count();
    assert_eq!(entries, 66, "v bloku OP_TYPES je 66 položiek");
    for t in investments::INVESTMENT_OP_TYPES.iter() {
        assert!(block.contains(t), "blok OP_TYPES musí obsahovať {t}");
    }

    // chybová veta registrácie vypisuje všetky typy — jediný zdroj pravdy
    let err = finance::parse_op(
        r#"{"op_id":"11111111-1111-4111-8111-111111111111","type":"__wi350_neznamy__","book_id":"11111111-1111-4111-8111-111111111111","ts":1,"by":"aa","data":{}}"#,
    )
    .map(|_| String::new())
    .unwrap_err()
    .reason;
    for t in [
        "stock_create",
        "stock_close",
        "stock_reopen",
        "trade_buy",
        "trade_sell",
        "trade_cash",
        "price_set",
    ] {
        assert!(err.contains(t), "chybová veta registrácie musí menovať {t}: {err}");
    }
}

// ===========================================================================
// 9) brána: existencia a kolízie menom pred zápisom
// ===========================================================================

/// **Kolízia sa mení menom pred zápisom** — nie `UNIQUE constraint failed`
/// strojovo nerozlíšiteľne: `stock_exists`, `trade_exists`, `lot_exists`,
/// `price_exists`; referencia na účet musí viesť na **investičný** účet
/// (`stock_account_type`) a D-43 zámok výpisu platí aj pre investičné
/// obchody (`statement_locked`, rovnaká vetva ako pri transakciách).
#[tokio::test]
async fn wi350_brana_statu_existencia_a_kolizie() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, hex) = book_rest(&app, &shared, "wi350-stav").await;
    let ucet = make_account(&app, &token, &book_id, "Brokerka", "investment", "EUR").await;
    let bezny = make_account(&app, &token, &book_id, "Bežný účet", "checking", "EUR").await;
    let stock = "d8d8d8d8-0000-4000-8000-000000000001";

    // nie investičný účet
    let op = op_json("f0f0f001-0000-4000-8000-000000000001", "stock_create", &book_id, &hex, stock_data(stock, &bezny, "ACME"));
    let (kod, _) = submit(&shared, &op, &hex, 1).expect_err("checking účet musí padnúť");
    assert!(kod.contains("stock_account_type"), "prišlo: {kod}");

    // duplicitná akcia
    let op = op_json("f0f0f002-0000-4000-8000-000000000002", "stock_create", &book_id, &hex, stock_data(stock, &ucet, "ACME"));
    submit(&shared, &op, &hex, 2).expect("prvá akcia musí prejsť");
    let op = op_json("f0f0f003-0000-4000-8000-000000000003", "stock_create", &book_id, &hex, stock_data(stock, &ucet, "ACME dupka"));
    let (kod, _) = submit(&shared, &op, &hex, 3).expect_err("duplicitná akcia musí padnúť");
    assert!(kod.contains("stock_exists"), "prišlo: {kod}");

    // neexistujúca akcia pri nákupe
    let op = op_json("f0f0f004-0000-4000-8000-000000000004", "trade_buy", &book_id, &hex, buy_data("d8d8d8d8-0000-4000-8000-000000000011", "d8d8d8d8-0000-4000-8000-000000000021", "d8d8d8d8-0000-4000-8000-000000000099"));
    let (kod, _) = submit(&shared, &op, &hex, 4).expect_err("nákup neexistujúcej akcie musí padnúť");
    assert!(kod.contains("stock_not_found"), "prišlo: {kod}");

    // nákup + kolízie trade_id / lot_id / cenového bodu
    let t1 = "d8d8d8d8-0000-4000-8000-000000000011";
    let lot1 = "d8d8d8d8-0000-4000-8000-000000000021";
    let op = op_json("f0f0f005-0000-4000-8000-000000000005", "trade_buy", &book_id, &hex, buy_data(t1, lot1, stock));
    submit(&shared, &op, &hex, 5).expect("nákup musí prejsť");
    let op = op_json("f0f0f006-0000-4000-8000-000000000006", "trade_buy", &book_id, &hex, buy_data(t1, "d8d8d8d8-0000-4000-8000-000000000022", stock));
    let (kod, _) = submit(&shared, &op, &hex, 6).expect_err("duplicitný trade_id musí padnúť");
    assert!(kod.contains("trade_exists"), "prišlo: {kod}");
    let op = op_json("f0f0f007-0000-4000-8000-000000000007", "trade_buy", &book_id, &hex, buy_data("d8d8d8d8-0000-4000-8000-000000000012", lot1, stock));
    let (kod, _) = submit(&shared, &op, &hex, 7).expect_err("duplicitný lot_id musí padnúť");
    assert!(kod.contains("lot_exists"), "prišlo: {kod}");
    let op = op_json("f0f0f008-0000-4000-8000-000000000008", "price_set", &book_id, &hex, price_data(stock, "2026-05-01"));
    submit(&shared, &op, &hex, 8).expect("cena musí prejsť");
    let op = op_json("f0f0f009-0000-4000-8000-000000000009", "price_set", &book_id, &hex, price_data(stock, "2026-05-01"));
    let (kod, _) = submit(&shared, &op, &hex, 9).expect_err("cena k rovnakému dnu musí padnúť");
    assert!(kod.contains("price_exists"), "prišlo: {kod}");

    // D-43: zámok výpisu platí aj pre investičné obchody (tá istá vetva)
    let op = op_json("f0f0f00a-0000-4000-8000-00000000000a", "account_update", &book_id, &hex, json!({"account_id": ucet, "lock_from": "2026-02-10"}));
    submit(&shared, &op, &hex, 10).expect("account_update s lock_from musí prejsť");
    let op = op_json("f0f0f00b-0000-4000-8000-00000000000b", "trade_sell", &book_id, &hex, with(sell_data("d8d8d8d8-0000-4000-8000-000000000013", stock), json!({"date": "2026-02-05"})));
    let (kod, _) = submit(&shared, &op, &hex, 11).expect_err("predaj v zamknutej minulosti musí padnúť");
    assert!(kod.contains("statement_locked"), "prišlo: {kod}");
    let op = op_json("f0f0f00c-0000-4000-8000-00000000000c", "trade_sell", &book_id, &hex, with(sell_data("d8d8d8d8-0000-4000-8000-000000000013", stock), json!({"date": "2026-02-11"})));
    submit(&shared, &op, &hex, 12).expect("predaj po zámku musí prejsť");
}
