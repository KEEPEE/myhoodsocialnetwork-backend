#![cfg(feature = "module-finance")]
//! **WI 349 (F18k rez 1):** majetok — tabuľa `fin_asset` (migrácia **V22**),
//! operácie `asset_create`/`asset_update`/`asset_trash` (**WI 496** pridáva
//! štvrtú, `asset_restore`), ich brány, feed
//! súčtu a rebuild. **Prvý rez karty**: REST routy, kontraktné fixtúry a
//! dashboard v tomto MR nie sú (druhé MR) — preto tento súbor **nevola žiadnu
//! novú routu** a nepidní žiadnu odpoveď; operácie aplikuje priamo cez
//! `parse_op` → `gate_op` → `apply_op`, teda tými istými dverami, aké použije
//! WS aj REST (D-37: jedna brána, nie dve kópie).
//!
//! Doména (`crates/finance/src/asset.rs`) sa **neprepisuje** — tento rez ju
//! uskladňuje. Kódy v DDL preto **nepiseme my**: test
//! `wi349_ddl_kody_sedia_s_doménou` vyberá `CHECK`-zoznamy priamo z migračného
//! DDL a porovnáva ich s `as_str()` doménových enumov. Druhá pravda o abecede
//! tak nemôže vzniknúť (D-37).
//!
//! **Rozhodnutie riaditeľa #4581** je jadro karty a testy ho meria menom:
//! `trashed_at` (kôš, `NULL` = živý) je **oddelený** od `closed_at` (uzavretý
//! majetok, WI 92). Uzavretý majetok je živý riadok; zmazaný majetok nie je
//! uzavretý. `wi349_closed_at_nie_trashed_at` to meria na dvoch nezávislých
//! krokoch, `wi349_trash_mekky_riadok_zostava_a_filter_vyradi` drží D-09
//! (riadok sa nemaže) a parciálny index `WHERE trashed_at IS NULL` (meno žije
//! len mimo koša).
//!
//! Dôkazy:
//! - **schema** (`wi349_ladder_v22_a_schema_pinuje_ddl_ok`): rebrík súvislý
//!   `1..=22` bez dier (D-62), slot 22 práve raz, 20 stĺpcov, `STRICT`, PK
//!   `(book_id, asset_id)`, parciálny unikátny index mena a index
//!   `(book_id, closed_at)` doslova podľa #4581;
//! - **doména** (`wi349_ddl_kody_sedia_s_doménou`,
//!   `wi349_asset_create_sa_precta_domenu`): kód uložený v tabuli sa dá
//!   prečítať doménovým enumom a východiskové hodnoty politiky sú doménové;
//! - **opy** (`wi349_asset_update_prepisava_a_rastie_version`,
//!   `wi349_precenenie_vyzaduje_dvojicu_hodnota_ukotvenie`,
//!   `wi349_idempotencia_druhy_beh_tej_istej_operacie`): `version` rastie o 1
//!   za operáciu, precenenie je dvojica `value_minor`+`anchor_on` (doména
//!   `Revalue`), idempotencia drží `fin_applied_op`;
//! - **brány** (`wi349_brana_rol_not_manager`,
//!   `wi349_meno_unikatne_kym_nie_v_kosi`,
//!   `wi349_ucet_musi_byt_majetkovy_a_v_rovnakej_mene`,
//!   `wi349_odmietne_neplatny_typ_status_a_sadzbu`): rola, kolízia mena,
//!   referencia na majetkový účet s tou istou menou (rozhodnutie 3 domény),
//!   tvar;
//! - **súčet a rebuild** (`wi349_feed_fin_asset_zmeni_sucet`,
//!   `wi349_rebuild_projekcie_sedi_s_zivou_projekciou`,
//!   `wi349_wipe_rebuildu_nesme_riadky_inych_knih`): feed mení súčet (preto
//!   bump `FIN_PROJECTION_VERSION` 15 → 16), rebuild = recompute a mazi len
//!   svoju knihu;
//! - **WI 295** (`wi349_purge_a_count_sql_vidia_fin_asset`) a **WI 316**
//!   (`wi349_chyby_nemenuju_vnutorny_schema`): tabuľa je v `PURGE_SQL` aj
//!   `COUNT_SQL`, chybové vety nemenujú tabuľu ani stĺpce.
//!
//! Peniaze: i64 minor units, nikdy `f64` (D-35). `ts` je v operáciách **pevné**
//! číslo nie `now()` — `apply` nepozná hodiny a test musí byť deterministický.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use finance_dom::{AssetStatus, AssetType, RevaluationMethod, RevaluationMode};
use futures::{SinkExt, StreamExt};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::modules::{Module, ModuleLimits};
use myhsn_core::record::{from_hex, to_hex, Envelope, NodeStamp, Payload, RecordHash};
use myhsn_core::seq::ChannelId;
use myhsn_core::wire::{
    self, Ack, Header, Hello, HelloWatermark, MsgType, REJECT_RECORD, WIRE_VERSION,
};
use node::api::SharedStore;
use node::modules::finance;
use node::modules::finance::assets;
use node::store::{Store, StoreError};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi304_pointer_rowcount.rs` / `wi338`) -------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi349-test-media")),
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

/// Založ knihu RESTom a vráti `(book_id, kanál, owner_id, token, owner_seed)` —
/// seed aj kanál potrebuje WS append (razítko záznamu patrí do logu, nie do
/// aplikácie; D-35).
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

/// REST-only testy: `(book_id, token, author_hex)` — `author_hex` je `by`
/// operácie (account id v hex, 64 znakov; `parse_op` to vyžaduje a
/// `member_role` podľa neho hľadá rolu).
async fn book_rest(app: &axum::Router, shared: &SharedStore, name: &str) -> (String, String, String) {
    let (book_id, _channel, owner_id, token, _seed) = book(app, shared, name).await;
    (book_id, token, to_hex(&owner_id))
}

/// Pridá člena s rolou a vráti jeho `by` (hex account id) — brána sa pýta na
/// rolu tohto id, nie na token.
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
    // `seed` vraciame preto, že WS append podpisuje **člen** — test s rolou
    // musí podpisovať účet, ktorého rolu práve meria.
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

fn q_text(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> String {
    let s = shared.lock().unwrap();
    s.read_conn()
        .query_row(sql, p, |r| r.get::<_, String>(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
}

fn q_texts(shared: &SharedStore, sql: &str) -> Vec<String> {
    let s = shared.lock().unwrap();
    let mut stmt = s
        .read_conn()
        .prepare(sql)
        .unwrap_or_else(|e| panic!("príprava {sql}: {e}"));
    stmt.query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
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

// --- WS klient (vzor `finance_wi90_transfer.rs` / `finance_f18d_splits.rs) --
//
// `asset_*` má v tomto reze **len WS dvere** (REST routy sú druhé MR). WS je
// zároveň jediná cesta, ktorá operáciu **razítkuje do logu** — a log je to, čo
// `rebuild_projection` číta. Testy súčtu a rebuildu preto musia písať cez WS;
// priamy `apply_op` bez logu by rebuild nechal replay prázdny log a test by
// meral niečo iné, než tvrdí jeho meno.

const RECV_TIMEOUT: Duration = Duration::from_secs(10);
type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Spusti uzol na náhodnom portu **nad tou istou** `SharedStore`, akú čítajú
/// REST volania a SQL dotazy testu.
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

    /// Pošli `fin.op` a vráť buď `Ack`, alebo dôvod Rejectu.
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

// --- operácie majetku ------------------------------------------------------
//
// `ts` je **pevné** číslo (2026-01-01T00:00:00Z), nie `now()`: `apply` berie
// čas z operácie (D-35) a test musí vedieť, čo čaká v `created_at`.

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

/// `expected_version` je **pole operácie**, nie pole `data` — test to nesmie
/// zamieňať (data majú vlastnú abecedu a neznámy kľúč v nich padne na tvare).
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

/// Východiskový tvar `asset_create` — hodnoty, ktoré doména pri create vyžaduje
/// (`Asset::create`: anchor = opened, preto `anchor_on` v tvare nie je).
fn asset_data(asset_id: &str, name: &str) -> Value {
    json!({
        "asset_id": asset_id,
        "name": name,
        "asset_type": "real_estate",
        "currency": "EUR",
        "value_minor": 25_000_000,
        "opened_on": "2026-01-01",
    })
}

fn with(mut data: Value, extra: Value) -> Value {
    let map = data.as_object_mut().expect("data je objekt");
    for (k, v) in extra.as_object().expect("extra je objekt") {
        map.insert(k.clone(), v.clone());
    }
    data
}

/// **Produkčná postupnosť** bez HTTP: tvar → brána → aplikácia. `parse_op`
/// je ten istý Live parse, aký volá WS `pre_append_check` aj REST `submit`.
fn submit(
    shared: &SharedStore,
    op: &str,
    author_hex: &str,
    record_byte: u8,
) -> Result<(), (String, StoreError)> {
    let parsed = finance::parse_op(op)
        .map_err(|e| (e.reason, StoreError::ModuleFailure(String::new())))?;
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let limits = ModuleLimits::default();
    finance::gate_op(s.read_conn(), &parsed, author_hex, true, &limits)
        .map_err(|e| (e.reason, StoreError::ModuleFailure(String::new())))?;
    finance::apply_op(s.read_conn(), &parsed, &RecordHash([record_byte; 32]))
        .map_err(|e| (format!("{e}"), e))
}

/// Aplikácia **bez brány** — presne to, čo robí `rebuild_projection` pri
/// replayi. `expect` tu nie je dekorácia: ak tvar zlyhá, test nemá čo merať.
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

/// Vytvorí majetok produkčnou cestou a vráti jeho id.
fn create_asset(shared: &SharedStore, book_id: &str, by: &str, asset_id: &str, name: &str) {
    // `op_id` je UUID odvodené od `asset_id` — mení sa len prvá skupina, takže
    // tvar 8-4-4-4-12 zostáva a dopyt je deterministický.
    let op = op_json(
        &format!("c0c0c0c0-{}", &asset_id[9..]),
        "asset_create",
        book_id,
        by,
        asset_data(asset_id, name),
    );
    submit(shared, &op, by, 1).expect("asset_create musí prejsť bránou aj aplikáciou");
}

/// Jeden stĺpec jednej operácie — kvôli čitateľnej chybovej správe:
/// `SELECT a, b FROM …` povie len „riadok nesedí“, `col("trashed_at")` povie
/// ktoré pole. Vracia text bez ohľadu na typ stĺpca (`version` je INTEGER,
/// `trashed_at` TEXT a `NULL` musí byť vo výsledku viditeľný, nie tichý).
fn col(shared: &SharedStore, column: &str, book_id: &str, asset_id: &str) -> String {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let value = s
        .read_conn()
        .query_row(
            &format!("SELECT {column} FROM fin_asset WHERE book_id = ?1 AND asset_id = ?2"),
            rusqlite::params![book_id, asset_id],
            |r| r.get::<_, rusqlite::types::Value>(0),
        )
        .unwrap_or_else(|e| panic!("dotaz {column}: {e}"));
    match value {
        rusqlite::types::Value::Null => "(null)".to_string(),
        rusqlite::types::Value::Integer(i) => i.to_string(),
        rusqlite::types::Value::Real(f) => f.to_string(),
        rusqlite::types::Value::Text(t) => t,
        rusqlite::types::Value::Blob(b) => format!("<{} bajtov>", b.len()),
    }
}

// ===========================================================================
// 1) schema: slot V22, DDL, indexy podľa #4581
// ===========================================================================

/// **Rebrík a schéma sú pinované na namerané hodnoty** (D-62): slot 22 je
/// súvislý nástavok za V21 (WI 338), nie duplikát ani diera — nižší alebo
/// duplicitný slot by `apply_module_migrations` **ticho preskočil** a tabuľa
/// by nevznikla. Index `(book_id, closed_at)` a parciálny unikátny index mena
/// `WHERE trashed_at IS NULL` sú súčasťou rozhodnutia #4581, nie detail.
#[tokio::test]
async fn wi349_ladder_v22_a_schema_pinuje_ddl_ok() {
    const _: () = assert!(
        finance::FIN_SCHEMA_VERSION == 31,
        "WI 349 obsadzuje slot 22 (V22 fin_asset); V21 patrí WI 338; slot 23 \
         patrí WI 350 (V23 fin_stock/fin_trade/fin_price, písomné OK M2 #4840); \
         slot 24 patrí WI 469 (V24 `tx_id` v krycoch indexoch \
         fin_tx_cover/fin_tx_cat, písomné OK riaditeľa); slot 25 patrí WI 351 \
         (V25 fin_saved_filter, písomné OK riaditeľa); slot 26 patrí WI 372 \
         (V26 daňové údaje strán, písomné OK riaditeľa #5772); slot 27 patrí \
         WI 532 (V27 fin_expense_attachment, písomné OK riaditeľa #6414); slot 28 patrí WI 536 (V28 fin_expense_reminder_log, písomné OK riaditeľa #6507); slot 29 patrí WI 539 (V29 fin_member.valid_until, písomné OK riaditeľa #6508) — rebrík 1..=29 drží stráž d62"
    );
    const _: () = assert!(
        finance::FIN_PROJECTION_VERSION == 21,
        "feed fin_asset (WI 349) mení definíciu súčtu — bump 15 -> 16 (D-35); \
         bump 16 -> 17 patrí WI 350 (feedy fin_stock/fin_trade/fin_price); \
         bump 17 -> 18 patrí WI 443 (apply_txn_transfer píše väzby, D-35); \
         bump 18 -> 19 patrí WI 372 (nové stĺpce fin_payee a fin_invoice idú \
         do feedu oboch tabúľ, D-35/D-59); bump 19 -> 20 patrí WI 532 (nový \
         feed fin_expense_attachment, D-35)"
    );

    let shared = store();
    let app = router_with(shared.clone());
    let (_book_id, _token, _hex) = book_rest(&app, &shared, "wi349-schema").await;

    let versions: Vec<i64> = finance::FINANCE.migrations().iter().map(|m| m.version).collect();
    let expected: Vec<i64> = (1..=finance::FIN_SCHEMA_VERSION).collect();
    assert_eq!(
        versions, expected,
        "ladder musí byť súvislý 1..={} bez dier a bez duplikátu (D-62)",
        finance::FIN_SCHEMA_VERSION
    );
    assert_eq!(
        finance::FINANCE.version(),
        finance::FIN_SCHEMA_VERSION,
        "verzia modulu = hlavička, inak `apply_module_migrations` migráciu V22 \
         ticho preskočí"
    );
    let v22: Vec<&str> = finance::FINANCE
        .migrations()
        .iter()
        .filter(|m| m.version == 22)
        .map(|m| m.sql)
        .collect();
    assert_eq!(v22.len(), 1, "slot 22 musí byť obsadený práve raz");
    assert!(
        v22[0].contains("CREATE TABLE fin_asset"),
        "V22 musí stavať fin_asset"
    );
    assert_eq!(
        v22[0],
        assets::MIGRATION_V22,
        "rebrík musí niesť tú istú konštantu, ktorú čítajú testy DDL"
    );

    // 20 stĺpcov: 18 doménových + `closed_at` a `trashed_at` (#4581).
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM pragma_table_info('fin_asset')", &[]),
        20,
        "fin_asset má 20 stĺpcov (doména + dva košové stĺpce #4581)"
    );
    // Oba dátumové stĺpce sú voluntary: `NULL` znamená „nie je uzavretý“ /
    // „nie je v koši“ — NOT NULL by vynucoval klamstvo.
    assert_eq!(
        q_i64(
            &shared,
            r#"SELECT COUNT(*) FROM pragma_table_info('fin_asset')
                WHERE name IN ('closed_at','trashed_at') AND "notnull" = 0"#,
            &[]
        ),
        2,
        "closed_at aj trashed_at musia byť NULL-able (#4581: NULL = živý/otvorený)"
    );
    let ddl = q_text(
        &shared,
        "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'fin_asset'",
        &[],
    );
    assert!(ddl.contains("STRICT"), "nová tabuľa modulu je STRICT (D-35: i64 sumy)");
    assert!(
        ddl.contains("PRIMARY KEY (book_id, asset_id)"),
        "PK je dvojica (book_id, asset_id) — asset_id je globálne UUID, PK drží \
         per-knižnú identitu: {ddl}"
    );

    let indexes = q_texts(
        &shared,
        "SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'fin_asset' ORDER BY name",
    );
    assert_eq!(
        indexes,
        vec![
            "fin_asset_book_closed".to_string(),
            "fin_asset_name_live".to_string(),
            "sqlite_autoindex_fin_asset_1".to_string(),
        ],
        "indexy: PK autoindex + unikátne živé meno + (book_id, closed_at) podľa #4581"
    );
    let name_idx = q_text(
        &shared,
        "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = 'fin_asset_name_live'",
        &[],
    );
    assert!(
        name_idx.contains("WHERE trashed_at IS NULL"),
        "unikátny index mena musí byť **parciálny** — koš meno uvoľňuje (D-09): {name_idx}"
    );
    assert!(
        name_idx.contains("lower(name)"),
        "kolízia mena je case-insensitive, index to musí zrkadliť: {name_idx}"
    );
    let closed_idx = q_text(
        &shared,
        "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = 'fin_asset_book_closed'",
        &[],
    );
    assert!(
        closed_idx.contains("(book_id, closed_at)"),
        "index (book_id, closed_at) je uložený doslova podľa #4581: {closed_idx}"
    );
}

/// **Kódy diktuje doména, nie DDL** (D-37). Vyberáme `CHECK`-zoznamy priamo z
/// migračného reťazca a porovnávame s `as_str()` enumov `finance_dom`. Ak
/// niekto pridá typ do domény a zabudne na DDL (alebo naopak — napíše do DDL
/// kód, ktorý doména nepozná), test padne na oboch smeroch.
#[test]
fn wi349_ddl_kody_sedia_s_doménou() {
    fn check_codes(column: &str) -> Vec<String> {
        let needle = format!("CHECK({column} IN (");
        let at = assets::MIGRATION_V22
            .find(&needle)
            .unwrap_or_else(|| panic!("DDL musí mať CHECK pre {column}: {}", assets::MIGRATION_V22));
        let rest = &assets::MIGRATION_V22[at + needle.len()..];
        let close = rest.find("))").expect("uzavretie CHECK");
        rest[..close]
            .split(',')
            .map(|s| s.trim().trim_matches('\'').to_string())
            .collect()
    }
    fn sorted(mut v: Vec<String>) -> Vec<String> {
        v.sort();
        v
    }

    let domain_types: Vec<String> = AssetType::ALL.iter().map(|t| t.as_str().to_string()).collect();
    assert_eq!(
        sorted(check_codes("asset_type")),
        sorted(domain_types.clone()),
        "`CHECK(asset_type …)` musí byť presne abeceda domény `AssetType`"
    );
    // Opačný smer: každý kód v DDL sa doména naučí prečítať (`FromStr`).
    for code in check_codes("asset_type") {
        let parsed = AssetType::from_str(&code)
            .unwrap_or_else(|_| panic!("doména nepozná typ `{code}` z DDL"));
        assert_eq!(parsed.as_str(), code, "as_str/from_str sa nezhodujú");
    }
    assert_eq!(
        sorted(check_codes("status")),
        sorted(vec![
            AssetStatus::Open.as_str().to_string(),
            AssetStatus::Closed.as_str().to_string()
        ]),
        "`CHECK(status …)` musí byť abeceda domény `AssetStatus`"
    );
    assert_eq!(
        sorted(check_codes("policy_mode")),
        sorted(vec![
            RevaluationMode::None.as_str().to_string(),
            RevaluationMode::Appreciates.as_str().to_string(),
            RevaluationMode::Depreciates.as_str().to_string()
        ]),
        "`CHECK(policy_mode …)` musí byť abeceda `RevaluationMode`"
    );
    assert_eq!(
        sorted(check_codes("policy_method")),
        sorted(vec![
            RevaluationMethod::PercentCompound.as_str().to_string(),
            RevaluationMethod::Linear.as_str().to_string()
        ]),
        "`CHECK(policy_method …)` musí byť abeceda `RevaluationMethod`"
    );
    // Východiskové hodnoty DDL sa rovnajú východiskám domény — inak by
    // `apply` musel duplicovať to, čo `Asset::create` robí sám. DDL je
    // zosúladený medzernikmi, preto porovnávame normalizovaný text.
    let ddl_spaced: String = assets::MIGRATION_V22
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    for (column, default) in [
        ("status", AssetStatus::Open.as_str()),
        ("policy_mode", RevaluationMode::None.as_str()),
        ("policy_method", RevaluationMethod::PercentCompound.as_str()),
    ] {
        let hľadanie = format!("{column} TEXT NOT NULL DEFAULT '{default}'");
        assert!(
            ddl_spaced.contains(&hľadanie),
            "východisko stĺpca {column} musí byť doménový kód `{default}`: {ddl_spaced}"
        );
    }
    // Abeceda, ktorú pozná aj registrácia opov, je tá istá (jeden zdroj).
    assert_eq!(
        assets::ASSET_OP_TYPES,
        // **WI 496:** rodina má štvrtý op — `asset_restore` (obnova z koša).
        [
            "asset_create",
            "asset_update",
            "asset_trash",
            "asset_restore",
        ],
        "rodina opov tejto karty"
    );
    assert!(domain_types.contains(&"real_estate".to_string()));
}

// ===========================================================================
// 2) create / update / trash — aplikácia
// ===========================================================================

/// Uložený riadok sa dá **prečítať doménou**: kódy, ktoré `apply` zapísal,
/// parsovať `AssetType`/`AssetStatus`/`RevaluationMode`/`RevaluationMethod`.
/// K tomu doménové východiská: `anchor_on == opened_on` (`Asset::create`
/// kotví hodnotu k vzniku), `version = 1`, `created_at = op.ts`,
/// `created_by = op.by` — nikdy `now()`.
#[tokio::test]
async fn wi349_asset_create_sa_precta_domenu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _token, hex) = book_rest(&app, &shared, "wi349-create").await;
    let id = "a1a1a1a1-1111-4111-8111-111111111111";

    let op = op_json(
        "11111111-0000-4000-8000-000000000001",
        "asset_create",
        &book_id,
        &hex,
        with(
            asset_data(id, "Byt Bratislava"),
            json!({
                "note": "kolaudácia 2026",
                "policy_mode": "appreciates",
                "policy_method": "linear",
                "annual_rate": "0.03",
            }),
        ),
    );
    submit(&shared, &op, &hex, 2).expect("create musí prejsť");

    // Stĺpce čítame jednotlivo (funkcia `col`), nie jedným reťazcom — chybová
    // správa potom povie, ktoré pole nesedí.
    assert_eq!(
        col(&shared, "asset_type", &book_id, id),
        AssetType::ALL[0].as_str(),
        "typ sa ukladá ako doménový kód"
    );
    assert_eq!(
        AssetType::from_str(
            &col(&shared, "asset_type", &book_id, id)
        )
        .expect("uložený kód musí doména prečítať"),
        AssetType::ALL[0],
        "doména uložený kód prečíta (D-37)"
    );
    assert_eq!(
        col(&shared, "status", &book_id, id),
        AssetStatus::Open.as_str(),
        "create je vždy otvorený majetok"
    );
    assert_eq!(
        col(&shared, "policy_mode", &book_id, id),
        RevaluationMode::Appreciates.as_str()
    );
    assert_eq!(
        col(&shared, "policy_method", &book_id, id),
        RevaluationMethod::Linear.as_str()
    );
    assert_eq!(
        col(&shared, "annual_rate", &book_id, id),
        "0.03",
        "sadzba sa ukladá ako kanonický text, nie REAL (D-35)"
    );
    // anchor = opened (rozhodnutie 1 domény: hodnota je základ + ukotvenie).
    let opened = col(&shared, "opened_on", &book_id, id);
    let anchor = col(&shared, "anchor_on", &book_id, id);
    assert_eq!(opened, anchor, "`Asset::create` kotví hodnotu k dátumu vzniku");
    assert_eq!(opened, "2026-01-01");
    // škála meny nie je v tvare povinná — `resolve_currency_scale` ju vie
    // vyvodiť z ISO 4217 (EUR = 2), a to je ten istý parser ako pri účtoch.
    assert_eq!(
        q_i64(&shared, "SELECT currency_scale FROM fin_asset WHERE book_id = ?1 AND asset_id = ?2", &[&book_id, &id]),
        2,
        "EUR má škálu 2 z toho istého pravidla ako fin_account"
    );
    assert_eq!(
        q_i64(&shared, "SELECT value_minor FROM fin_asset WHERE book_id = ?1 AND asset_id = ?2", &[&book_id, &id]),
        25_000_000,
        "peniaze sú i64 minor units"
    );
    assert_eq!(
        q_i64(&shared, "SELECT version FROM fin_asset WHERE book_id = ?1 AND asset_id = ?2", &[&book_id, &id]),
        1,
        "východisková verzia je 1"
    );
    assert_eq!(
        q_i64(&shared, "SELECT created_at FROM fin_asset WHERE book_id = ?1 AND asset_id = ?2", &[&book_id, &id]),
        TS,
        "čas berieme z operácie, nikdy z hodín (D-35)"
    );
    assert_eq!(
        col(&shared, "created_by", &book_id, id),
        hex,
        "autor je `by` operácie"
    );
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1 AND trashed_at IS NULL", &[&book_id]),
        1,
        "čerstvý majetok je živý"
    );
}

/// `asset_update` prepíše len polia, ktoré operácia nesie, a zdvihne
/// `version` **o jedna** (jeden UPDATE, nie jeden UPDATE na pole — inak by
/// klient videl skok, ktorý si nevie vysvetliť). `expected_version` cudzieho
/// klienta brána odmietne.
#[tokio::test]
async fn wi349_asset_update_prepisava_a_rastie_version() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _token, hex) = book_rest(&app, &shared, "wi349-update").await;
    let id = "a2a2a2a2-2222-4222-8222-222222222222";
    create_asset(&shared, &book_id, &hex, id, "Automobil");

    let op = op_json(
        "22222222-0000-4000-8000-000000000002",
        "asset_update",
        &book_id,
        &hex,
        json!({"asset_id": id, "name": "Automobil Škoda", "note": "servis 2026"}),
    );
    submit(&shared, &op, &hex, 3).expect("update musí prejsť");

    assert_eq!(
        col(&shared, "name", &book_id, id),
        "Automobil Škoda"
    );
    assert_eq!(
        col(&shared, "note", &book_id, id),
        "servis 2026"
    );
    assert_eq!(
        q_i64(&shared, "SELECT version FROM fin_asset WHERE book_id = ?1 AND asset_id = ?2", &[&book_id, &id]),
        2,
        "jedna operácia = +1 verzia"
    );
    // Nepomenované polia zostali: hodnota ani typ sa nedotkli.
    assert_eq!(
        q_i64(&shared, "SELECT value_minor FROM fin_asset WHERE book_id = ?1 AND asset_id = ?2", &[&book_id, &id]),
        25_000_000,
        "COALESCE nesmie prepísať pole, ktoré operácia neniesla"
    );

    // Prázdny update by zdvihol verziu bez zmeny — brána ho odmietne.
    let prazdny = op_json(
        "22222222-0000-4000-8000-000000000003",
        "asset_update",
        &book_id,
        &hex,
        json!({"asset_id": id}),
    );
    assert!(
        shape_error(&prazdny).contains("aspon jednu menitelnu polozku"),
        "prázdny update musí padnúť na tvare: {}",
        shape_error(&prazdny)
    );

    // Očakávaná verzia: klient, ktorý nevidel predchádzajúci update, prepadne.
    let starsi = op_json_ev(
        "22222222-0000-4000-8000-000000000004",
        "asset_update",
        &book_id,
        &hex,
        json!({"asset_id": id, "note": "pokus zo starej verzie"}),
        1,
    );
    let err = gate_only(&shared, &starsi, &hex, true).expect_err("zastaraná verzia musí padnúť");
    assert!(err.contains("expected_version"), "kód očakávame, prišlo: {err}");
    // (Správna verzia prejde.)
    let novsi = op_json_ev(
        "22222222-0000-4000-8000-000000000005",
        "asset_update",
        &book_id,
        &hex,
        json!({"asset_id": id, "note": "v poriadku"}),
        2,
    );
    submit(&shared, &novsi, &hex, 4).expect("aktuálna verzia musí prejsť");
    assert_eq!(
        q_i64(&shared, "SELECT version FROM fin_asset WHERE book_id = ?1 AND asset_id = ?2", &[&book_id, &id]),
        3
    );
}

/// **Precenenie je dvojica.** `value_minor` bez `anchor_on` (alebo naopak) by
/// zanechal rad hodnoty bez dátumu — doména `Revalue` nesie hodnotu aj deň
/// naraz. Brána tvaru to odmieta; s oboma polemi sa hodnota aj ukotvenie
/// prepíšu a verzia rastie o jedna.
#[tokio::test]
async fn wi349_precenenie_vyzaduje_dvojicu_hodnota_ukotvenie() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _token, hex) = book_rest(&app, &shared, "wi349-revalue").await;
    let id = "a3a3a3a3-3333-4333-8333-333333333333";
    create_asset(&shared, &book_id, &hex, id, "Diamant");

    let bez_ukotvenia = op_json(
        "33333333-0000-4000-8000-000000000001",
        "asset_update",
        &book_id,
        &hex,
        json!({"asset_id": id, "value_minor": 30_000_000}),
    );
    assert!(
        shape_error(&bez_ukotvenia).contains("spolu"),
        "hodnota bez ukotvenia musí padnúť: {}",
        shape_error(&bez_ukotvenia)
    );
    let bez_hodnoty = op_json(
        "33333333-0000-4000-8000-000000000002",
        "asset_update",
        &book_id,
        &hex,
        json!({"asset_id": id, "anchor_on": "2026-06-01"}),
    );
    assert!(
        shape_error(&bez_hodnoty).contains("spolu"),
        "ukotvenie bez hodnoty musí padnúť: {}",
        shape_error(&bez_hodnoty)
    );

    let oboje = op_json(
        "33333333-0000-4000-8000-000000000003",
        "asset_update",
        &book_id,
        &hex,
        json!({"asset_id": id, "value_minor": 30_000_000, "anchor_on": "2026-06-01"}),
    );
    submit(&shared, &oboje, &hex, 5).expect("precenenie s oboma poľami musí prejsť");
    assert_eq!(
        q_i64(&shared, "SELECT value_minor FROM fin_asset WHERE book_id = ?1 AND asset_id = ?2", &[&book_id, &id]),
        30_000_000
    );
    assert_eq!(
        col(&shared, "anchor_on", &book_id, id),
        "2026-06-01",
        "ukotvenie sa posunul — rad hodnoty má deň"
    );
    assert_eq!(
        col(&shared, "opened_on", &book_id, id),
        "2026-01-01",
        "dátum vzniku sa precenením **nemení**"
    );

    // Ukotvenie pred vznikom je kalendárne klamstvo (doména `Revalue { on }`).
    let spat = op_json(
        "33333333-0000-4000-8000-000000000004",
        "asset_update",
        &book_id,
        &hex,
        json!({"asset_id": id, "value_minor": 1, "anchor_on": "2025-12-31"}),
    );
    let err = gate_only(&shared, &spat, &hex, true).expect_err("ukotvenie pred vznikom musí padnúť");
    assert!(err.contains("asset_anchor_before_open"), "prišlo: {err}");
}

/// **Kôš nie je zmazanie (D-09/D-125).** `asset_trash` nastaví `trashed_at` z
/// operácie, riadok **zostáva** a mizne len z pohľadu `trashed_at IS NULL`.
/// `closed_at` sa nedotkne — uzavretý majetok nie je zmazaný.
#[tokio::test]
async fn wi349_trash_mekky_riadok_zostava_a_filter_vyradi() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _token, hex) = book_rest(&app, &shared, "wi349-trash").await;
    let id = "a4a4a4a4-4444-4444-8444-444444444444";
    create_asset(&shared, &book_id, &hex, id, "Lod");

    let op = op_json(
        "44444444-0000-4000-8000-000000000001",
        "asset_trash",
        &book_id,
        &hex,
        json!({"asset_id": id, "trashed_at": "2026-03-01"}),
    );
    submit(&shared, &op, &hex, 6).expect("trash musí prejsť");

    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1", &[&book_id]),
        1,
        "riadok sa nemaže (D-09)"
    );
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1 AND trashed_at IS NULL", &[&book_id]),
        0,
        "živý pohľad (`trashed_at IS NULL`) ho vyradí — presne predikát indexu"
    );
    assert_eq!(
        col(&shared, "trashed_at", &book_id, id),
        "2026-03-01",
        "dátum koša nesie operácia, nie hodiny (D-35)"
    );
    assert_eq!(
        q_i64(&shared, "SELECT closed_at IS NULL FROM fin_asset WHERE book_id = ?1 AND asset_id = ?2", &[&book_id, &id]),
        1,
        "kôš **nemení** uzavretie (#4581)"
    );
    assert_eq!(
        q_i64(&shared, "SELECT version FROM fin_asset WHERE book_id = ?1 AND asset_id = ?2", &[&book_id, &id]),
        2,
        "trash je zmena stavu, verzia rastie"
    );

    // Majetok v koši sa ďalej nedá meniť (obnova je druhý MR).
    let update = op_json(
        "44444444-0000-4000-8000-000000000002",
        "asset_update",
        &book_id,
        &hex,
        json!({"asset_id": id, "note": "pokus o zmenu v koši"}),
    );
    let err = gate_only(&shared, &update, &hex, true).expect_err("update v koši musí padnúť");
    assert!(err.contains("asset_trashed"), "prišlo: {err}");
}

/// **`closed_at` ≠ `trashed_at` (rozhodnutie #4581)** — jadro karty. Uzavretý
/// majetok (predaný/odpísaný, WI 92) je **živý** riadok: `trashed_at` zostáva
/// `NULL` a živý filter ho necháva. Až kôš pridá druhý stĺpec. Zlúčiť ich
/// znamenalo tvrdiť, že uzavretý majetok je zmazaný.
#[tokio::test]
async fn wi349_closed_at_nie_trashed_at() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _token, hex) = book_rest(&app, &shared, "wi349-close").await;
    let id = "a5a5a5a5-5555-4555-8555-555555555555";
    create_asset(&shared, &book_id, &hex, id, "Vila");

    // 1) uzavretie
    let close = op_json(
        "55555555-0000-4000-8000-000000000001",
        "asset_update",
        &book_id,
        &hex,
        json!({"asset_id": id, "status": "closed", "closed_at": "2026-05-01"}),
    );
    submit(&shared, &close, &hex, 7).expect("uzavretie musí prejsť");
    assert_eq!(
        col(&shared, "status", &book_id, id),
        AssetStatus::Closed.as_str()
    );
    assert_eq!(
        col(&shared, "closed_at", &book_id, id),
        "2026-05-01"
    );
    assert_eq!(
        q_i64(&shared, "SELECT trashed_at IS NULL FROM fin_asset WHERE book_id = ?1 AND asset_id = ?2", &[&book_id, &id]),
        1,
        "uzavretý majetok **nie je** v koši — stĺpce sú oddelené (#4581)"
    );
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1 AND trashed_at IS NULL", &[&book_id]),
        1,
        "uzavretý majetok je živý a dashboard ho vidí do dátumu uzavretia (WI 92)"
    );

    // 2) kôš uzavretého majetku — oba stĺpce naraz, žiadny z nich nevymaže ten druhý
    let trash = op_json(
        "55555555-0000-4000-8000-000000000002",
        "asset_trash",
        &book_id,
        &hex,
        json!({"asset_id": id, "trashed_at": "2026-09-09"}),
    );
    submit(&shared, &trash, &hex, 8).expect("trash uzavretého majetku musí prejsť");
    assert_eq!(
        col(&shared, "closed_at", &book_id, id),
        "2026-05-01",
        "kôš nemeň uzavretie"
    );
    assert_eq!(
        col(&shared, "trashed_at", &book_id, id),
        "2026-09-09"
    );
    assert_eq!(
        col(&shared, "status", &book_id, id),
        AssetStatus::Closed.as_str(),
        "kôš nemeň status"
    );

    // Uzavretie pred vznikom je kalendárne klamstvo.
    let id2 = "a5a5a5a5-5555-4555-8555-555555555556";
    create_asset(&shared, &book_id, &hex, id2, "Garáž");
    let spat = op_json(
        "55555555-0000-4000-8000-000000000003",
        "asset_update",
        &book_id,
        &hex,
        json!({"asset_id": id2, "status": "closed", "closed_at": "2025-01-01"}),
    );
    let err = gate_only(&shared, &spat, &hex, true).expect_err("uzavretie pred vznikom musí padnúť");
    assert!(err.contains("asset_close_before_open"), "prišlo: {err}");

    // `status: closed` bez dátumu uzavretia je neúplný zápis.
    let bez_datumu = op_json(
        "55555555-0000-4000-8000-000000000004",
        "asset_update",
        &book_id,
        &hex,
        json!({"asset_id": id2, "status": "closed"}),
    );
    let err = gate_only(&shared, &bez_datumu, &hex, true).expect_err("closed bez closed_at musí padnúť");
    assert!(err.contains("closed_at"), "prišlo: {err}");
}

/// **Meno žije, kým nie je v koši.** Parciálny unikátny index stráže
/// `(book_id, lower(name)) WHERE trashed_at IS NULL`; brána to povie menom
/// **pred** zápisom, nie SQLite ako `UNIQUE constraint failed`. Kôš meno
/// uvoľní (D-09) — nový majetok s tým istým menom prejde.
#[tokio::test]
async fn wi349_meno_unikatne_kym_nie_v_kosi() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _token, hex) = book_rest(&app, &shared, "wi349-name").await;
    let prvy = "a6a6a6a6-6666-4666-8666-666666666666";
    create_asset(&shared, &book_id, &hex, prvy, "Byt 3+1");

    // case-insensitive kolízia iného UUID
    let druhy = "a6a6a6a6-6666-4666-8666-666666666667";
    let op = op_json(
        "66666666-0000-4000-8000-000000000001",
        "asset_create",
        &book_id,
        &hex,
        asset_data(druhy, "byt 3+1"),
    );
    let (kod, _) = submit(&shared, &op, &hex, 9).expect_err("kolízia mena musí padnúť");
    assert!(kod.contains("asset_name_exists"), "prišlo: {kod}");
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1", &[&book_id]),
        1,
        "odmietnutá operácia nič nezapísala"
    );

    // duplicitný `asset_id` je iný dôvod — iný kód
    let op_id_dup = op_json(
        "66666666-0000-4000-8000-000000000002",
        "asset_create",
        &book_id,
        &hex,
        asset_data(prvy, "Uplne ine meno"),
    );
    let (kod, _) = submit(&shared, &op_id_dup, &hex, 10).expect_err("duplicitný asset_id musí padnúť");
    assert!(kod.contains("asset_exists"), "prišlo: {kod}");

    // kôš meno uvoľní
    let trash = op_json(
        "66666666-0000-4000-8000-000000000003",
        "asset_trash",
        &book_id,
        &hex,
        json!({"asset_id": prvy, "trashed_at": "2026-04-01"}),
    );
    submit(&shared, &trash, &hex, 11).expect("trash musí prejsť");
    let op2 = op_json(
        "66666666-0000-4000-8000-000000000004",
        "asset_create",
        &book_id,
        &hex,
        asset_data(druhy, "Byt 3+1"),
    );
    submit(&shared, &op2, &hex, 12).expect("po koši musí byť meno voľné");
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1 AND trashed_at IS NULL", &[&book_id]),
        1,
        "živý je nový majetok, starý ostal v koši"
    );
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1", &[&book_id]),
        2,
        "oba riadky sú v tabuli (D-09)"
    );
}

/// Tvarové odmietnutia: neznámy typ, neznámy stav, záporná hodnota,
/// nekanonická sadzba, neplatný dátum, neznámy kľúč. `parse_op` je Live parse
/// — ten istý, aký bude volať WS aj REST.
#[tokio::test]
async fn wi349_odmietne_neplatny_typ_status_a_sadzbu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _token, hex) = book_rest(&app, &shared, "wi349-shape").await;
    let id = "a7a7a7a7-7777-4777-8777-777777777777";

    let pripady: Vec<(Value, &str)> = vec![
        (with(asset_data(id, "X"), json!({"asset_type": "dom"})), "neznamy kod"),
        (with(asset_data(id, "X"), json!({"status": "zruseny"})), "status"),
        (with(asset_data(id, "X"), json!({"value_minor": -5})), "zaporna"),
        (with(asset_data(id, "X"), json!({"annual_rate": "1e5"})), "annual_rate"),
        (with(asset_data(id, "X"), json!({"policy_mode": "rastie"})), "neznamy kod"),
        (with(asset_data(id, "X"), json!({"opened_on": "2026-13-01"})), "opened_on"),
        (with(asset_data(id, "X"), json!({"farba": "modra"})), "farba"),
        (asset_data("ne-uuid", "X"), "asset_id"),
    ];
    for (data, cakany) in pripady {
        let op = op_json("77777777-0000-4000-8000-000000000001", "asset_create", &book_id, &hex, data);
        let err = shape_error(&op);
        assert!(
            err.contains(cakany),
            "tvar musí odmietnuť s dôvodom `{cakany}`, prišlo: {err}"
        );
    }

    // Prázdne meno a príliš dlhé meno (strop diktuje doména).
    let prazdne = op_json(
        "77777777-0000-4000-8000-000000000002",
        "asset_create",
        &book_id,
        &hex,
        asset_data(id, "   "),
    );
    assert!(shape_error(&prazdne).contains("nazov"), "prišlo: {}", shape_error(&prazdne));
    // Neznámy typ op je odmietnutý registráciou, nie rodinou.
    let cudzi = op_json("77777777-0000-4000-8000-000000000003", "asset_destroy", &book_id, &hex, json!({}));
    assert!(shape_error(&cudzi).contains("neznamy typ"), "prišlo: {}", shape_error(&cudzi));
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1", &[&book_id]),
        0,
        "žiadne odmietnuté volanie nič nezapísalo"
    );
}

/// **Rola:** inventúru knihy spravuje Vlastník/Správca (tá istá hladina ako
/// účty). Účtovník ani Čitateľ do nej nezasahujú — `not_manager`. Merané dvakrát:
/// priamo v bráne a **po drôte cez WS**, lebo WS má vlastný rozcestník rodín
/// (`pre_append_check`) a rodina, ktorá v ňom chýba, padne na `neznamy typ` —
/// inú vetu, než dáva rolová brána.
#[tokio::test]
async fn wi349_brana_rol_not_manager() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, ch, _owner_id, owner_token, _owner_seed) = book(&app, &shared, "wi349-role").await;
    let (ucetnik, ucetnik_seed) =
        add_member(&app, &shared, &owner_token, &book_id, "wi349-ucetnik", "accountant").await;
    let (citac, _) = add_member(&app, &shared, &owner_token, &book_id, "wi349-citac", "reader").await;
    let (spravca, _) = add_member(&app, &shared, &owner_token, &book_id, "wi349-spravca", "manager").await;

    let id = "a8a8a8a8-8888-4888-8888-888888888888";
    let op = op_json("88888888-0000-4000-8000-000000000001", "asset_create", &book_id, &ucetnik, asset_data(id, "Poklad"));
    let err = gate_only(&shared, &op, &ucetnik, true).expect_err("účtovník nesmie zapisovať inventúru");
    assert!(err.contains("not_manager"), "prišlo: {err}");

    let op = op_json("88888888-0000-4000-8000-000000000002", "asset_create", &book_id, &citac, asset_data(id, "Poklad"));
    let err = gate_only(&shared, &op, &citac, true).expect_err("čitateľ nesmie zapisovať inventúru");
    assert!(err.contains("not_manager"), "prišlo: {err}");

    let op = op_json("88888888-0000-4000-8000-000000000003", "asset_create", &book_id, &spravca, asset_data(id, "Poklad"));
    submit(&shared, &op, &spravca, 13).expect("správca musí prejsť");

    // WS dvere: účtovníkova operácia musí padnúť na **roli**, nie na tom, že
    // uzol rodinu nepozná. (Presne tento defekt chytil prvý beh WS testov.)
    let addr = spawn(&shared).await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let veta = rejected(
        &mut ws,
        &ucetnik_seed,
        ch,
        &op_value("88888888-0000-4000-8000-000000000005", "asset_create", &book_id, &ucetnik, asset_data("a8a8a8a8-8888-4888-8888-888888888877", "Poklad WS")),
        "not_manager",
    )
    .await;
    assert!(
        !veta.contains("neznamy typ"),
        "WS musí poznať rodinu `asset_*` a odmietnuť ju ROLOU: {veta}"
    );
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1", &[&book_id]),
        1,
        "ani WS odmietnutie nič nezapísalo (ostáva len zápis správcu)"
    );

    // cudzia kniha: `book_not_found` skôr, než by brána prezradila čokoľvek iné
    let (_cudzia, _t, cudzi_hex) = book_rest(&app, &shared, "wi349-role-cudzia").await;
    let op = op_json("88888888-0000-4000-8000-000000000004", "asset_create", &book_id, &cudzi_hex, asset_data("a8a8a8a8-8888-4888-8888-888888888899", "Cudzie"));
    let err = gate_only(&shared, &op, &cudzi_hex, false).expect_err("neznáma kniha musí padnúť");
    assert!(err.contains("book_not_found"), "prišlo: {err}");
}

/// **Referencia na účet (rozhodnutie 3 domény):** majetok môže byť viazaný na
/// účet, ale len na **majetkový** účet a v **tou istou menou** — inak by ten
/// istý majetok mal dve sumy a žiadne pravidlo, ktorá je pravdivá.
#[tokio::test]
async fn wi349_ucet_musi_byt_majetkovy_a_v_rovnakej_mene() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, hex) = book_rest(&app, &shared, "wi349-account").await;
    let bezny = make_account(&app, &token, &book_id, "Bežný účet", "checking", "EUR").await;
    let majetok = make_account(&app, &token, &book_id, "Majetkový účet", "asset", "EUR").await;
    let czk = make_account(&app, &token, &book_id, "Majetkový CZK", "asset", "CZK").await;

    // bežný účet nie je majetkový
    let id1 = "a9a9a9a9-9999-4999-8999-999999999991";
    let op = op_json(
        "99999999-0000-4000-8000-000000000001",
        "asset_create",
        &book_id,
        &hex,
        with(asset_data(id1, "Šperk"), json!({"account_id": bezny})),
    );
    let (kod, _) = submit(&shared, &op, &hex, 14).expect_err("bežný účet musí padnúť");
    assert!(kod.contains("asset_account_type"), "prišlo: {kod}");

    // menová nezhoda
    let id2 = "a9a9a9a9-9999-4999-8999-999999999992";
    let op = op_json(
        "99999999-0000-4000-8000-000000000002",
        "asset_create",
        &book_id,
        &hex,
        with(asset_data(id2, "Zlatnik"), json!({"account_id": czk})),
    );
    let (kod, _) = submit(&shared, &op, &hex, 15).expect_err("nezhoda meny musí padnúť");
    assert!(kod.contains("asset_currency_mismatch"), "prišlo: {kod}");

    // správna dvojica prejde a väzba sa uloží
    let id3 = "a9a9a9a9-9999-4999-8999-999999999993";
    let op = op_json(
        "99999999-0000-4000-8000-000000000003",
        "asset_create",
        &book_id,
        &hex,
        with(asset_data(id3, "Zlaty prsten"), json!({"account_id": majetok})),
    );
    submit(&shared, &op, &hex, 16).expect("majetkový účet v EUR musí prejsť");
    assert_eq!(
        col(&shared, "account_id", &book_id, id3),
        majetok
    );

    // neexistujúci účet
    let id4 = "a9a9a9a9-9999-4999-8999-999999999994";
    let op = op_json(
        "99999999-0000-4000-8000-000000000004",
        "asset_create",
        &book_id,
        &hex,
        with(
            asset_data(id4, "Diamant"),
            json!({"account_id": "00000000-0000-4000-8000-000000000000"}),
        ),
    );
    let (kod, _) = submit(&shared, &op, &hex, 17).expect_err("neexistujúci účet musí padnúť");
    assert!(kod.contains("asset_account_not_found"), "prišlo: {kod}");
}

// ===========================================================================
// 3) súčet, rebuild, WI 295, WI 316
// ===========================================================================

/// **Feed mení súčet** — preto bump `FIN_PROJECTION_VERSION` 15 → 16. Súčet,
/// ktorý o `fin_asset` mlčí, je rovnaký pre knihu s imanim aj bez neho:
/// rebuild by tvrdil hodnotu, ktorú nik nevypočítal (defekt meria
/// `wi124_rebuild_z_logu_zahrna_prijemcov`). Poistka proti vacuitu: najprv
/// meriame, že bežná operácia súčet **hýbe** — inak by test porovnával cache
/// samu so sebou.
///
/// Operácie idú cez **WS** (v tomto reze jediné dvere, ktoré majetok razítkuje
/// do logu) a súčet čítame RESTom detailu knihy — teda produkčnou cestou, nie
/// vnútornou funkciou.
#[tokio::test]
async fn wi349_feed_fin_asset_zmeni_sucet() {
    let shared = store();
    let app = router_with(shared.clone());
    let addr = spawn(&shared).await;
    let (book_id, ch, owner_id, token, seed) = book(&app, &shared, "wi349-feed").await;
    let hex = to_hex(&owner_id);
    let id = "b1b1b1b1-1111-4111-8111-111111111111";

    let pred = checksum(&app, &token, &book_id).await;

    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value("aaaaaaaa-0000-4000-8000-000000000001", "asset_create", &book_id, &hex, asset_data(id, "Obrucka")),
    )
    .await;
    let po = checksum(&app, &token, &book_id).await;
    assert_ne!(pred, po, "feed `fin_asset` musí vstupovať do súčtu knihy");

    // Mäkké zmazanie mení obsah → aj trash posunie súčet.
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            "aaaaaaaa-0000-4000-8000-000000000002",
            "asset_trash",
            &book_id,
            &hex,
            json!({"asset_id": id, "trashed_at": "2026-02-02"}),
        ),
    )
    .await;
    let po_trash = checksum(&app, &token, &book_id).await;
    assert_ne!(
        po, po_trash,
        "`trashed_at` je vo feede zámerne — koš je zmena obsahu"
    );

    // Zdrojový dôkaz: feed je naozaj zapojený v `compute_book_checksum`.
    let src = include_str!("../src/modules/finance.rs");
    let start = src.find("fn compute_book_checksum").expect("compute_book_checksum existuje");
    let end = src[start..]
        .find("Ok(h.finalize()")
        .map(|i| start + i)
        .expect("koniec compute_book_checksum");
    assert!(
        src[start..end].contains("assets::checksum_feed"),
        "`fin_asset` musí byť vo feede súčtu (inak bump 15→16 klame)"
    );
    assert!(
        !src[start..end].contains("fin_reminder_log"),
        "WI 338: log upomienok zostáva mimo feedu — tento MR to nesmie zmeniť"
    );
}

/// **Rebuild = recompute, nie prepis dát (D-35).** Živá projekcia po
/// create/update/trash sa musí rovnať projekcii postavenej replayom logu od
/// nuly — vrátane koša a verzií. Bez wipe-listu `fin_asset` by replay narazil
/// na PK a rebuild zlyhal (presne ten defekt meria WI 290 pre iné tabule);
/// bez feedu by sa súčet nezhodoval s tým, čo vidí REST.
///
/// Operácie musia byť **v logu** — preto WS. Priamy `apply_op` do projekcie
/// bez záznamu by nechal replay prázdny a test by meral niečo iné, než hovorí
/// jeho meno (práve taký test by bol prázdny, nie dôkaz).
#[tokio::test]
async fn wi349_rebuild_projekcie_sedi_s_zivou_projekciou() {
    let shared = store();
    let app = router_with(shared.clone());
    let addr = spawn(&shared).await;
    let (book_id, ch, owner_id, token, seed) = book(&app, &shared, "wi349-rebuild").await;
    let hex = to_hex(&owner_id);
    let id = "b2b2b2b2-2222-4222-8222-222222222222";

    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    ok(&mut ws, &seed, ch, &op_value("bbbbbbbb-0000-4000-8000-000000000001", "asset_create", &book_id, &hex, asset_data(id, "Studna"))).await;
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            "bbbbbbbb-0000-4000-8000-000000000002",
            "asset_update",
            &book_id,
            &hex,
            json!({"asset_id": id, "value_minor": 12_000_000, "anchor_on": "2026-04-04", "note": "precenenie"}),
        ),
    )
    .await;
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            "bbbbbbbb-0000-4000-8000-000000000003",
            "asset_trash",
            &book_id,
            &hex,
            json!({"asset_id": id, "trashed_at": "2026-07-07"}),
        ),
    )
    .await;

    let ziva = checksum(&app, &token, &book_id).await;
    let zive_riadky = q_i64(&shared, "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1", &[&book_id]);
    let ziva_version = col(&shared, "version", &book_id, id);
    assert_eq!(zive_riadky, 1, "živá projekcia má jeden riadok — inak rebuild nemá čo rebuildovať");
    assert_eq!(ziva_version, "3", "create + update + trash = verzia 3");

    let rebuilt = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &book_id).expect("rebuild musí pustiť asset_* operácie")
    };
    assert_eq!(rebuilt, ziva, "rebuild musí dať tú istú projekciu aj súčet (D-35)");
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1", &[&book_id]),
        zive_riadky,
        "rebuild nesmie vytvoriť duplikát ani stratiť riadok"
    );
    assert_eq!(
        col(&shared, "version", &book_id, id),
        ziva_version,
        "verzia sa replayom nesmie posunúť (deterministická aplikácia)"
    );
    assert_eq!(
        col(&shared, "trashed_at", &book_id, id),
        "2026-07-07",
        "kôš prežil rebuild — patrí do obsahu"
    );
    assert_eq!(
        col(&shared, "note", &book_id, id),
        "precenenie",
        "update sa replayom nesmie stratiť"
    );
    assert_eq!(checksum(&app, &token, &book_id).await, ziva, "cache súčtu je po rebuildu platná");
}

/// **WI 295 (brána wipe/PURGE/COUNT):** nová `fin_` tabuľa je dáta knihy,
/// preto musí byť v `PURGE_SQL` **aj** `COUNT_SQL`. Meriame nielen reťazce:
/// delta nad `COUNT_SQL` okolo jednej operácie je +2 (riadok majetku a
/// marker `fin_applied_op`) a purge riadok skutočne zmaže.
#[tokio::test]
async fn wi349_purge_a_count_sql_vidia_fin_asset() {
    assert!(
        finance::COUNT_SQL.contains("FROM fin_asset"),
        "COUNT_SQL musí počítať aj majetok (WI 295)"
    );
    assert!(
        finance::PURGE_SQL.contains("DELETE FROM fin_asset;"),
        "PURGE_SQL musí mazat aj majetok (WI 295)"
    );

    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _token, hex) = book_rest(&app, &shared, "wi349-purge").await;

    let pred = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        node::modules::module_count(&mut s, finance::COUNT_SQL).unwrap()
    };
    create_asset(&shared, &book_id, &hex, "b3b3b3b3-3333-4333-8333-333333333333", "Kotol");
    let po = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        node::modules::module_count(&mut s, finance::COUNT_SQL).unwrap()
    };
    assert_eq!(
        po - pred,
        2,
        "delta = riadok majetku + marker `fin_applied_op`; bez `fin_asset` v \
         COUNT_SQL by bola 1 a počet by klamal"
    );

    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        node::modules::module_exec(&mut s, finance::PURGE_SQL).expect("purge musí prejsť");
    }
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_asset", &[]),
        0,
        "purge zmaže aj majetok (WI 295)"
    );
}

/// **WI 316:** vnútorné mená schémy nesmú na drôt. Chybové vety menujú kľúč
/// operácie a dôvod — nikdy tabuľu, stĺpec ani SQL.
#[tokio::test]
async fn wi349_chyby_nemenuju_vnutorny_schema() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _token, hex) = book_rest(&app, &shared, "wi349-wire").await;
    let id = "b4b4b4b4-4444-4444-8444-444444444444";

    let mut vety: Vec<String> = Vec::new();
    vety.push(shape_error(&op_json(
        "cccccccc-0000-4000-8000-000000000001",
        "asset_create",
        &book_id,
        &hex,
        with(asset_data(id, "X"), json!({"asset_type": "dom"})),
    )));
    vety.push(shape_error(&op_json(
        "cccccccc-0000-4000-8000-000000000002",
        "asset_update",
        &book_id,
        &hex,
        json!({"asset_id": id, "value_minor": 1}),
    )));
    // neexistujúci majetok → brána
    vety.push(
        gate_only(
            &shared,
            &op_json(
                "cccccccc-0000-4000-8000-000000000003",
                "asset_trash",
                &book_id,
                &hex,
                json!({"asset_id": id, "trashed_at": "2026-01-02"}),
            ),
            &hex,
            true,
        )
        .expect_err("neexistujúci majetok musí padnúť"),
    );
    // kolízia mena
    create_asset(&shared, &book_id, &hex, id, "Kamien");
    vety.push(
        submit(
            &shared,
            &op_json(
                "cccccccc-0000-4000-8000-000000000004",
                "asset_create",
                &book_id,
                &hex,
                asset_data("b4b4b4b4-4444-4444-8444-444444444445", "KAMIEN"),
            ),
            &hex,
            21,
        )
        .expect_err("kolízia mena musí padnúť")
        .0,
    );

    for veta in &vety {
        for zakazane in ["fin_asset", "fin_account", "asset_id sa uz", "UNIQUE constraint", "no such table", "sqlite"] {
            assert!(
                !veta.contains(zakazane),
                "chyba nesmie na drôt pustiť `{zakazane}`: {veta}"
            );
        }
    }
    // Kódy sú strojovo rozlíšiteľné (FE/BE parita), nie voľná veta.
    assert!(vety[2].contains("asset_not_found"), "prišlo: {}", vety[2]);
    assert!(vety[3].contains("asset_name_exists"), "prišlo: {}", vety[3]);
}

/// **Idempotencia (D-35):** druhý beh tej istej `op_id` nesmie nič zmeniť —
/// `fin_applied_op` drží marker a `apply_op` je na ňom no-op. Bez neho by
/// replay zdvihol `version` a rebuildovaná projekcia by sa líšila od živej.
/// Merané cez **WS** (dva appendy tej istej operácie), nie len priamo v
/// aplikácii — inak by test nechal prejsť dvojitý záznam v logu.
#[tokio::test]
async fn wi349_idempotencia_druhy_beh_tej_istej_operacie() {
    let shared = store();
    let app = router_with(shared.clone());
    let addr = spawn(&shared).await;
    let (book_id, ch, owner_id, _token, seed) = book(&app, &shared, "wi349-idem").await;
    let hex = to_hex(&owner_id);
    let id = "b5b5b5b5-5555-4555-8555-555555555555";
    let op = op_value(
        "dddddddd-0000-4000-8000-000000000001",
        "asset_create",
        &book_id,
        &hex,
        asset_data(id, "Vinobranie"),
    );

    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    ok(&mut ws, &seed, ch, &op).await;
    ok(&mut ws, &seed, ch, &op).await;

    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1 AND asset_id = ?2", &[&book_id, &id]),
        1,
        "druhý beh nesmie pridať riadok"
    );
    assert_eq!(
        col(&shared, "version", &book_id, id),
        "1",
        "druhý beh nesmie zdvihnúť verziu"
    );
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_applied_op WHERE op_id = ?1", &[&"dddddddd-0000-4000-8000-000000000001"]),
        1,
        "marker je jeden"
    );

    // Aplikácia **bez brány** je replay: `asset_trash` neexistujúceho majetku
    // MUSÍ zlyhať hlasne, nie ticho (0 riadkov) — inak log tvrdí niečo, čo
    // projekcia neobsahuje, a rebuild by to potvrdil (WI 304).
    let cudzi = op_json(
        "dddddddd-0000-4000-8000-000000000002",
        "asset_trash",
        &book_id,
        &hex,
        json!({"asset_id": "b5b5b5b5-5555-4555-8555-555555555599", "trashed_at": "2026-01-03"}),
    );
    let err = apply_only(&shared, &cudzi, 24).expect_err("trash neexistujúceho majetku musí zlyhať");
    assert!(
        matches!(err, StoreError::ModuleFailure(_)),
        "očakávame doménové zlyhanie, nie SQL chybu: {err:?}"
    );
}

/// **Wipe rebuildu mazi len svoju knihu.** `rebuild_projection` maže per
/// `book_id`; keby mazal celú tabuľu, rebuild jednej knihy by zmazal imanie
/// inej knihy (tá istá logika ako WI 276 pre `fin_payment_link`). Obe knihy
/// majú majetok **v logu** (WS), takže rebuild A musí svoj riadok postaviť
/// znova — nie ho len zmazať.
#[tokio::test]
async fn wi349_wipe_rebuildu_nesme_riadky_inych_knih() {
    let shared = store();
    let app = router_with(shared.clone());
    let addr = spawn(&shared).await;
    let (kniha_a, ch_a, owner_a, _tok_a, seed_a) = book(&app, &shared, "wi349-wipe-a").await;
    let (kniha_b, ch_b, owner_b, tb, seed_b) = book(&app, &shared, "wi349-wipe-b").await;

    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    ok(
        &mut ws,
        &seed_a,
        ch_a,
        &op_value("eeeeeeee-0000-4000-8000-000000000001", "asset_create", &kniha_a, &to_hex(&owner_a), asset_data("b6b6b6b6-6666-4666-8666-666666666661", "Studna A")),
    )
    .await;
    ok(
        &mut ws,
        &seed_b,
        ch_b,
        &op_value("eeeeeeee-0000-4000-8000-000000000002", "asset_create", &kniha_b, &to_hex(&owner_b), asset_data("b6b6b6b6-6666-4666-8666-666666666662", "Studna B")),
    )
    .await;

    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &kniha_a).expect("rebuild A");
    }
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1", &[&kniha_b]),
        1,
        "rebuild knihy A sa nesmie dotknúť imania knihy B"
    );
    assert_eq!(
        q_text(&shared, "SELECT name FROM fin_asset WHERE book_id = ?1", &[&kniha_b]),
        "Studna B"
    );
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1", &[&kniha_a]),
        1,
        "rebuild A postavil svoj riadok znova (nie duplikát)"
    );
    assert_eq!(checksum(&app, &tb, &kniha_b).await.len(), 64, "súčet B je nedotknutý");
}
