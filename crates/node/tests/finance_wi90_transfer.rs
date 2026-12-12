#![cfg(feature = "module-finance")]
//! **WI 90 (F18 cross-book):** prevod medzi dvoma knihami — `txn_transfer`.
//!
//! Karta vyžaduje dôkazy asertované **menom kódu**, nie tvrdenia:
//! - **happy path:** dve nohy s **oporným znamienkom** (zdroj −, cieľ +),
//!   operácia je v logu **oboch** ledger kanálov a projekcia oboch kníh
//!   sedí **aj po rebuildu** — rebuild číta len kanál danej knihy, takže
//!   tento test je priamy dôkaz druhého appendu (chýbajúca noha by zmizla);
//! - `rate_unavailable` (422) — mena zdrojového a cieľového účtu sa
//!   nezhoduje a FX rez uzol nemá (zhoda mien rozhoduje na úrovni **účtov**);
//! - `statement_locked` (409) — zamknutý **cieľový** účet, a dôkaz, že
//!   nič nebolo aplikované čiastočne: žiadna noha v **žiadnej** knihe,
//!   logy oboch kanálov nezmenené;
//! - chýbajúce oprávnenie v **cieľovej** knihe → odmietnuté, nič nie je
//!   zapisované v oboch knihách (dve oprávnenia, nie jedno);
//! - neznámy kľúč → odmietnutý (D-37: jedna validácia pre WS aj REST;
//!   audit nález, že `txn_create` neznámy kľúč ticho ignoruje, sa
//!   nesmie opakovať);
//! - `transfer_ws_unsupported` — WS jadro pripája jeden záznam na frame,
//!   preto WS `txn_transfer` odmietame hlasným kódom, nie tichým
//!   jednonohým zápisom;
//! - **idempotencia:** replay tej istej `op_id` (WS) nesmie nohy zdvojnásobiť
//!   (`fin_applied_op` + `INSERT OR IGNORE`);
//! - `same_book` (WI 123 N1) — stráž existovala a test ju meral; **WI 441
//!   (rez 1)** ju zrušil **len pre `txn_transfer`** a test slot prepína na
//!   nové správanie (prevod do tej istej knihy prejde, kanál +1 záznam);
//! - kontraktová fixtúra odpovede (WI 123 N4, D-69) —
//!   `contracts/finance/transfer.json` sa porovnáva so živou odpoveďou;
//! - **WI 162 (karta, bod 4):** neznámy kľúč v tele musí mať strojový kód
//!   `unknown_field` (422), nie axumovo plain-textové 422 bez kódu.
//!
//! Vzor harnessu: `finance_f18d_rest.rs` (REST) a `finance_f18d_splits.rs`
//! (WS) — integračné testy zdieľajú crate, helpery sú zámerne identické.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use futures::{SinkExt, StreamExt};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::{from_hex, to_hex, Envelope, NodeStamp, Payload};
use myhsn_core::seq::ChannelId;
use myhsn_core::wire::{
    self, Ack, Header, Hello, HelloWatermark, MsgType, REJECT_RECORD, WIRE_VERSION,
};
use node::api::SharedStore;
use node::modules::finance;
use node::modules::finance::transfer_link;
use node::store::Store;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_f18d_splits.rs` / `finance_f18d_rest.rs) ---

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi90-test-media")),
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
        // tolerantné: axum odmieta neznámy kľúč v **tele** plain-textom
        // (rejection nie je JSON) — test preto potrebuje aj surový text
        match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(_) => json!({"raw": String::from_utf8_lossy(&bytes).to_string()}),
        }
    };
    (status, json)
}

/// Deterministické semeno z názvu (FNV) — pozri poznámku v `finance_f18c`.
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

/// Platné UUID (verzia 4, variant a) — syntetické ID musia byť platné.
fn uuid(n: u8) -> String {
    format!("{:02x}0e8400-e29b-41d4-a716-4466554400{:02x}", n, n)
}

fn op_value(op_id: &str, op_type: &str, book_id: &str, by: &str, ts: i64, data: Value) -> Value {
    json!({
        "op_id": op_id,
        "type": op_type,
        "book_id": book_id,
        "ts": ts,
        "by": by,
        "data": data,
    })
}

fn hex32(hex: &str) -> ChannelId {
    let raw = from_hex(hex).expect("hex kanála");
    let mut id = [0u8; 32];
    id.copy_from_slice(&raw);
    id
}

/// Založ knihu RESTom a vráti `(book_id, channel, owner_id, owner_token, owner_seed)`.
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
    assert_eq!(status, StatusCode::CREATED, "kniha sa má vytvoriť: {resp}");
    (
        resp["book"]["book_id"].as_str().unwrap().to_string(),
        hex32(resp["channel"].as_str().unwrap()),
        owner_id,
        token,
        seed,
    )
}

/// Vytvor účet a vráti jeho id. `currency` je ISO kód (zhoda mien rozhoduje
/// na úrovni **účtov**, preto test potrebuje obe meny).
async fn account(
    app: &axum::Router,
    book_id: &str,
    token: &str,
    name: &str,
    currency: &str,
) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(token),
        Some(json!({"name": name, "type": "checking", "currency": currency})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "účet: {resp}");
    resp["account_id"].as_str().unwrap().to_string()
}

/// Pridaj člena RESTom (owner volá). `username` je prihlasovacie meno.
async fn add_member(app: &axum::Router, book_id: &str, owner_token: &str, username: &str, role: &str) {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(owner_token),
        Some(json!({"account": username, "role": role})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "člen: {resp}");
}

// --- WS klient (vzor `finance_f18d_splits.rs`) ------------------------------

const RECV_TIMEOUT: Duration = Duration::from_secs(10);
type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn spawn_server() -> (SocketAddr, SharedStore) {
    let shared = store();
    let media_rt =
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi90-ws-media"));
    let app = node::build_router(shared.clone(), media_rt);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (addr, shared)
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

async fn rejected(ws: &mut Ws, seed: &[u8; 32], ch: ChannelId, op: &Value, needle: &str) {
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
        }
    }
}

// --- čítanie projekcie a logov ----------------------------------------------

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, p, |r| r.get(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
}

/// Počet nohy v knihe — `COUNT(*)` na `fin_transaction`.
fn leg_count(shared: &SharedStore, book_id: &str) -> i64 {
    q_i64(
        shared,
        "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1",
        &[&book_id],
    )
}

/// Suma nohy (`amount` v najmenších jednotkách); panic ak noha nie je.
fn leg_amount(shared: &SharedStore, book_id: &str, tx_id: &str) -> i64 {
    q_i64(
        shared,
        "SELECT amount FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
        &[&book_id, &tx_id],
    )
}

/// Počet záznamov logu kanála (dôkaz, že odmietnutie nenechalo dieru ani
/// prírastok — D-37).
fn log_len(shared: &SharedStore, ch: &ChannelId) -> usize {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.channel_log(ch).unwrap().len()
}

/// Obsahuje log kanála operáciu s `op_id`? (raw obálka nesie `fin.op`
/// reťazec doslova — ide o dôkaz **druhého appendu**.)
fn log_has_op(shared: &SharedStore, ch: &ChannelId, op_id: &str) -> bool {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.channel_log(ch)
        .unwrap()
        .iter()
        .any(|(_, _, raw)| String::from_utf8_lossy(raw).contains(op_id))
}

fn checksum(shared: &SharedStore, book_id: &str) -> String {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    finance::book_checksum(s.read_conn(), book_id).unwrap()
}

fn rebuild(shared: &SharedStore, book_id: &str) {
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    finance::rebuild_projection(&mut s, book_id).unwrap();
}

/// **WI 443:** všetky riadky `fin_transfer_link` v celej DB ako
/// `(book_id, tx_id, link_id, other_tx_id, trashed_on)` — zoradené, takže
/// test porovnáva **celú** projekciu väzieb, nie len ich počet.
fn link_rows(shared: &SharedStore) -> Vec<(String, String, String, String, Option<String>)> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let conn = s.read_conn();
    let mut stmt = conn
        .prepare(
            "SELECT book_id, tx_id, link_id, other_tx_id, trashed_on \
             FROM fin_transfer_link ORDER BY book_id, tx_id",
        )
        .expect("prepare");
    stmt.query_map(rusqlite::params![], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
    })
    .expect("riadky")
    .collect::<Result<_, _>>()
    .expect("riadky")
}

/// **WI 470:** `trashed_on` nohy: `None` = živá, `Some(d)` = kôš od dňa `d`;
/// panic ak riadok vôbec nie je (iný defekt ako kôš — hlasný, vzor
/// `finance_wi441_undo_backup.rs`).
fn leg_trashed(shared: &SharedStore, book_id: &str, tx_id: &str) -> Option<String> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(
            "SELECT trashed_on FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
            rusqlite::params![book_id, tx_id],
            |r| r.get::<_, Option<String>>(0),
        )
        .unwrap_or_else(|e| panic!("noha {tx_id} v knihe {book_id} neexistuje: {e}"))
}

/// **WI 478:** koľko noh je v celej úložni v koši. Single-leg kôš musí
/// ukončiť na **jednej** — sčítanie cez celú DB je dôkaz, že si párová
/// logika nedomyslela druhú nohu, ktorá v tejto DB nestojí.
fn trashed_leg_count(shared: &SharedStore) -> i64 {
    q_i64(
        shared,
        "SELECT COUNT(*) FROM fin_transaction WHERE trashed_on IS NOT NULL",
        &[],
    )
}

/// **WI 470:** `totals[]` z dashboardu za mesiac — celý náhľad ako JSON,
/// porovnanie pred a po nesmie ukázať fantóma (vzor `finance_wi441_undo_backup`).
async fn totals(app: &axum::Router, book_id: &str, token: &str, month: &str) -> Value {
    let (status, resp) = call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/dashboard?month={month}"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "dashboard {month}: {resp}");
    resp["totals"].clone()
}

/// **WI 470:** register — `tx_id` nohy, ktoré `GET …/transactions` ukazuje
/// (trashed nohy v ňom nie sú, D-09). Zoradené, aby porovnanie bolo deterministické.
async fn register_ids(app: &axum::Router, book_id: &str, token: &str) -> Vec<String> {
    let (status, resp) = call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "register: {resp}");
    let mut ids: Vec<String> = resp["items"]
        .as_array()
        .unwrap_or_else(|| panic!("items je pole: {resp}"))
        .iter()
        .map(|it| it["tx_id"].as_str().unwrap_or_default().to_string())
        .collect();
    ids.sort();
    ids
}

/// **WI 470:** zostatok účtu cez `GET …/accounts/{a}/balance` ako i64 minor
/// jednotiek (vzor `finance_wi441_undo_backup`).
async fn balance_minor(app: &axum::Router, book_id: &str, token: &str, account_id: &str) -> i64 {
    let (status, resp) = call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/accounts/{account_id}/balance"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "zostatok: {resp}");
    resp["balance_minor"]
        .as_str()
        .unwrap_or_else(|| panic!("balance_minor je reťazec: {resp}"))
        .parse::<i64>()
        .unwrap_or_else(|e| panic!("balance_minor: {e}: {resp}"))
}

/// Telo `POST …/transfers` — karta: `account_id`, `to_book_id`,
/// `to_account_id`, `date`, `amount` (+ voliteľné `note`/`status`).
/// `tx_id` oboch nôh generuje **uzol** (handler), preto v tele nie sú.
fn transfer_body(acc_from: &str, to_book: &str, acc_to: &str, date: &str, amount: &str) -> Value {
    json!({
        "account_id": acc_from,
        "to_book_id": to_book,
        "to_account_id": acc_to,
        "date": date,
        "amount": amount,
    })
}

/// `data` operácie `txn_transfer` pre **WS** — tam uzol `tx_id` negeneruje,
/// klient (test) ich posiela v `data`. Je to presne to isté, čo handler
/// zloží pre REST: telo plus `tx_id_from`/`tx_id_to`.
fn transfer_data(
    tx_from: &str,
    tx_to: &str,
    acc_from: &str,
    to_book: &str,
    acc_to: &str,
    date: &str,
    amount: &str,
) -> Value {
    let mut v = transfer_body(acc_from, to_book, acc_to, date, amount);
    v["tx_id_from"] = json!(tx_from);
    v["tx_id_to"] = json!(tx_to);
    v
}

/// Dve knihy so spoločným oprávnením: A (zdroj, volajúci je owner) a
/// B (cieľ, owner B pridá volajúceho ako `member`). Vráti obe knihy a
/// token volajúceho.
async fn two_books(
    app: &axum::Router,
    shared: &SharedStore,
    tag: &str,
) -> (
    (String, ChannelId, [u8; 32], String, [u8; 32]),
    (String, ChannelId, [u8; 32], String, [u8; 32]),
) {
    let a = book(app, shared, &format!("A-{tag}")).await;
    let b = book(app, shared, &format!("B-{tag}")).await;
    // `book()` menuje ownera ako „owner-<name>“ — B pridá A-ownera do B.
    add_member(app, &b.0, &b.3, &format!("owner-A-{tag}"), "member").await;
    (a, b)
}

// ---------------------------------------------------------------------------
// 1) happy path: dve nohy, dva kanály, rebuild oboch kníh sedí
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi90_prevod_happy_path_dve_nohy_a_rebuild_oboch_knih() {
    let shared = store();
    let app = router_with(shared.clone());
    let (a, b) = two_books(&app, &shared, "happy").await;
    let (book_a, ch_a, _oa, tok_a, _sa) = &a;
    let (book_b, ch_b, _ob, tok_b, _sb) = &b;
    let acc_a = account(&app, book_a, tok_a, "Môj účet", "EUR").await;
    let acc_b = account(&app, book_b, tok_b, "Kamarátov účet", "EUR").await;

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(tok_a),
        Some(transfer_body(&acc_a, book_b, &acc_b, "2026-03-10", "25.00")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prevod: {resp}");
    let op_id = resp["op_id"].as_str().expect("op_id").to_string();
    let tx_from = resp["tx_id_from"].as_str().expect("tx_id_from").to_string();
    let tx_to = resp["tx_id_to"].as_str().expect("tx_id_to").to_string();
    assert!(resp["seq"].is_number(), "seq zdrojového kanála: {resp}");
    assert!(resp["to_seq"].is_number(), "seq cieľového kanála: {resp}");

    // **Dve nohy, oporné znamienko** (i64 minor units, D-35/D-68):
    // zdroj −2500 (peniaze von), cieľ +2500 (peniaze dnu).
    assert_eq!(leg_amount(&shared, book_a, &tx_from), -2500, "zdrojová noha");
    assert_eq!(leg_amount(&shared, book_b, &tx_to), 2500, "cieľová noha");
    assert_eq!(leg_count(&shared, book_a), 1, "v zdrojovej knihe práve jedna noha");
    assert_eq!(leg_count(&shared, book_b), 1, "v cieľovej knihe práve jedna noha");

    // **Dva appendy:** tá istá operácia je v logu oboch ledger kanálov.
    assert!(log_has_op(&shared, ch_a, &op_id), "op musí byť v kanáli A");
    assert!(log_has_op(&shared, ch_b, &op_id), "op musí byť v kanáli B");

    // **Rebuild oboch kníh:** `rebuild_projection` číta len kanál danej
    // knihy — keby cieľová noha nebola appendnutá v kanáli B, rebuild B by
    // ju stratil. Checksum sa musí rovnať živej projekcii a nohy musia stáť.
    let live_a = checksum(&shared, book_a);
    let live_b = checksum(&shared, book_b);
    rebuild(&shared, book_a);
    rebuild(&shared, book_b);
    assert_eq!(checksum(&shared, book_a), live_a, "rebuild A = živá projekcia A");
    assert_eq!(checksum(&shared, book_b), live_b, "rebuild B = živá projekcia B");
    assert_eq!(leg_amount(&shared, book_a, &tx_from), -2500, "noha A po rebuildu");
    assert_eq!(leg_amount(&shared, book_b, &tx_to), 2500, "noha B po rebuildu");
}

// ---------------------------------------------------------------------------
// 2) cudzia mena → 422 `rate_unavailable` (presne kód, nie len status)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi90_prevod_cudza_mena_422_rate_unavailable() {
    let shared = store();
    let app = router_with(shared.clone());
    let (a, b) = two_books(&app, &shared, "mena").await;
    let (book_a, ch_a, _, tok_a, _) = &a;
    let (book_b, ch_b, _, tok_b, _) = &b;
    let acc_a = account(&app, book_a, tok_a, "EUR účet", "EUR").await;
    let acc_b = account(&app, book_b, tok_b, "CZK účet", "CZK").await;

    // Logy oboch kanálov **pred** pokusom — odmietnutie do nich nesiahne.
    let la = log_len(&shared, ch_a);
    let lb = log_len(&shared, ch_b);

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(tok_a),
        Some(transfer_body(&acc_a, book_b, &acc_b, "2026-03-10", "25.00")),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "422: {resp}");
    assert_eq!(
        resp["code"],
        json!("rate_unavailable"),
        "karta vyžaduje presný kód: {resp}"
    );

    // Nič nebolo aplikované: žiadna noha nikde, logy oboch kanálov
    // nezmenené (odmietnutie pred `alloc_seq` — D-37, žiadna diera).
    assert_eq!(leg_count(&shared, book_a), 0, "zdrojová kniha bez nohy");
    assert_eq!(leg_count(&shared, book_b), 0, "cieľová kniha bez nohy");
    assert_eq!(log_len(&shared, ch_a), la, "kanál A nezmenený");
    assert_eq!(log_len(&shared, ch_b), lb, "kanál B nezmenený");
}

// ---------------------------------------------------------------------------
// 3) zamknutý CIEĽOVÝ účet → 409 `statement_locked` a žiadna čiastočná
//    aplikácia (ani zdrojová noha nesmie zostať)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi90_prevod_zamknuty_cielovy_ucet_409_a_ziadna_noha_nikde() {
    let shared = store();
    let app = router_with(shared.clone());
    let (a, b) = two_books(&app, &shared, "zamok").await;
    let (book_a, ch_a, _, tok_a, _) = &a;
    let (book_b, ch_b, _, tok_b, _) = &b;
    let acc_a = account(&app, book_a, tok_a, "Zdroj", "EUR").await;
    let acc_b = account(&app, book_b, tok_b, "Cieľ zamok", "EUR").await;

    // Zámok cieľového účtu od 2026-04-01 vrátane (D-43).
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_b}/accounts/{acc_b}"),
        Some(tok_b),
        Some(json!({"lock_from": "2026-04-01", "expected_version": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "zámok: {resp}");

    let la = log_len(&shared, ch_a);
    let lb = log_len(&shared, ch_b);

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(tok_a),
        Some(transfer_body(&acc_a, book_b, &acc_b, "2026-03-10", "25.00")),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "409: {resp}");
    assert_eq!(resp["code"], json!("statement_locked"), "kód: {resp}");

    // Dôkaz atómovosti: **ani zdrojová** noha nie je zapisovaná, logy
    // oboch kanálov ostali na rovnakej dĺžke ako pred pokusom.
    assert_eq!(leg_count(&shared, book_a), 0, "žiadna zdrojová noha");
    assert_eq!(leg_count(&shared, book_b), 0, "žiadna cieľová noha");
    assert_eq!(log_len(&shared, ch_a), la, "kanál A nezmenený");
    assert_eq!(log_len(&shared, ch_b), lb, "kanál B nezmenený");
}

// ---------------------------------------------------------------------------
// 4) chýbajúce oprávnenie v CIEĽOVEJ knihe → odmietnuté, nič nie je
//    zapisované v oboch knihách (dve oprávnenia, nie jedno)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi90_prevod_bez_opravnenia_v_cielovej_knihe_nic_neni_zapisane() {
    let shared = store();
    let app = router_with(shared.clone());

    // (a) volajúci **nie je člen** cieľovej knihy → 404 `book_not_found`
    //     (existenciu cudzej knihy netvrdíme ani nepopierame).
    let a = book(&app, &shared, "A-perm").await;
    let b = book(&app, &shared, "B-perm").await;
    let (book_a, ch_a, _, tok_a, _) = &a;
    let (book_b, ch_b, _, _, _) = &b;
    let acc_a = account(&app, book_a, tok_a, "Zdroj", "EUR").await;
    let acc_b = account(&app, book_b, &b.3, "Cieľ cudzia", "EUR").await;

    let la = log_len(&shared, ch_a);
    let lb = log_len(&shared, ch_b);

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(tok_a),
        Some(transfer_body(&acc_a, book_b, &acc_b, "2026-03-10", "25.00")),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "404: {resp}");
    assert_eq!(resp["code"], json!("book_not_found"), "kód: {resp}");
    assert_eq!(leg_count(&shared, book_a), 0, "zdrojová kniha čistá");
    assert_eq!(leg_count(&shared, book_b), 0, "cieľová kniha čistá");
    assert_eq!(log_len(&shared, ch_a), la, "kanál A nezmenený");
    assert_eq!(log_len(&shared, ch_b), lb, "kanál B nezmenený");

    // (b) volajúci je v cieľovej knihe **reader** (Čitateľ) → matica rolí
    //     transakčný zápis nepripúšťa → 403 `not_member`.
    add_member(&app, book_b, &b.3, "owner-A-perm", "viewer").await;
    let la = log_len(&shared, ch_a);
    let lb = log_len(&shared, ch_b);
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(tok_a),
        Some(transfer_body(&acc_a, book_b, &acc_b, "2026-03-10", "25.00")),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "403: {resp}");
    assert_eq!(resp["code"], json!("not_member"), "kód: {resp}");
    assert_eq!(leg_count(&shared, book_a), 0, "stále nič v zdrojovej");
    assert_eq!(leg_count(&shared, book_b), 0, "stále nič v cieľovej");
    assert_eq!(log_len(&shared, ch_a), la, "kanál A stále nezmenený");
    assert_eq!(log_len(&shared, ch_b), lb, "kanál B stále nezmenený");
}

// ---------------------------------------------------------------------------
// 5) neznámy kľúč → odmietnutý (REST 400 na tele, WS `unknown_field` na
//    `data`) — audit nález tichého ignorovania sa nesmie opakovať
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi90_prevod_neznamy_kluc_odmietnuty_rest_a_ws() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (a, b) = two_books(&app, &shared, "kluc").await;
    let (book_a, ch_a, owner_a, tok_a, seed_a) = &a;
    let (book_b, ch_b, _, _, _) = &b;
    let acc_a = account(&app, book_a, tok_a, "Zdroj", "EUR").await;
    let acc_b = account(&app, book_b, &b.3, "Cieľ", "EUR").await;

    // (a) REST: neznámy kľúč v tele → klientská chyba a **nič** zapisované.
    let la = log_len(&shared, ch_a);
    let lb = log_len(&shared, ch_b);
    let mut body = transfer_body(&acc_a, book_b, &acc_b, "2026-03-10", "25.00");
    body["category_id"] = json!(uuid(0x71));
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(tok_a),
        Some(body),
    )
    .await;
    assert!(status.is_client_error(), "4xx pre neznámy kľúč: {status} {resp}");
    assert_eq!(leg_count(&shared, book_a), 0, "zdrojová kniha čistá");
    assert_eq!(leg_count(&shared, book_b), 0, "cieľová kniha čistá");
    assert_eq!(log_len(&shared, ch_a), la, "kanál A nezmenený");
    assert_eq!(log_len(&shared, ch_b), lb, "kanál B nezmenený");

    // (b) WS: neznámy kľúč v `data` → reject `unknown_field` (tá istá
    //     validácia, D-37). Kontrola tvaru beží pred typovým odmietnutím
    //     WS, takže ihneď vidíme `unknown_field`, nie `transfer_ws_unsupported`.
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(owner_a);
    let mut data = transfer_data(
        &uuid(0x74),
        &uuid(0x75),
        &acc_a,
        book_b,
        &acc_b,
        "2026-03-10",
        "25.00",
    );
    data["category_id"] = json!(uuid(0x72));
    let la = log_len(&shared, ch_a);
    let lb = log_len(&shared, ch_b);
    rejected(
        &mut ws,
        seed_a,
        *ch_a,
        &op_value(&uuid(0x73), "txn_transfer", book_a, &by, now() as i64, data),
        "unknown_field",
    )
    .await;
    assert_eq!(leg_count(&shared, book_a), 0, "po WS odmietnutí čistá A");
    assert_eq!(leg_count(&shared, book_b), 0, "po WS odmietnutí čistá B");
    assert_eq!(log_len(&shared, ch_a), la, "odmietnutie nedieravé (D-37)");
    assert_eq!(log_len(&shared, ch_b), lb, "cieľový kanál nedieravý");
}

// ---------------------------------------------------------------------------
// 5b) WI 162: neznámy kľúč v tele prevodu musí mať strojový kód
// ---------------------------------------------------------------------------

/// **WI 162 (karta, bod 4):** `NewTransfer` má `deny_unknown_fields`, ale
/// handler bol na `Json` — a axum 0.8 odpovedá na odmietnutie tela **plain
/// textom bez kľúča `code`**. Klient sa rozhoduje podľa strojového kódu
/// (D-68/D-75), preto je handler od WI 162 na `CodedJson` (rovnaké obalenie
/// ako WI 149 pri `txn_create`/`txn_update`): pribudne `{"error","code"}` a
/// status sa nemení. **Od WI 330 sa mení aj text** — surovú serde vetu
/// nahrádza slovenská veta spoločná s modulovou cestou
/// (funkcia unknown_field_veta v module accounts), surový text ide do logu.
///
/// **Zmerané pred zmenou** (tento dopyt, handler ešte na `Json`): status
/// **422** a telo
/// `Failed to deserialize the JSON body into the target type: amounte: unknown field \`amounte\`, expected one of \`account_id\`, \`to_book_id\`, \`to_account_id\`, \`date\`, \`amount\`, \`note\`, \`status\` at line 1 column 79`
/// — kľúč `code` v ňom nebol, test preto padal na `left: None`. Status 422
/// platil pred zmenou aj po nej; mení sa len forma tela.
///
/// Test drží aj invariant, že odmietnutie nič nezapíše — ten istý, čo drží
/// `wi90_prevod_neznamy_kluc_odmietnuty_rest_a_ws`.
#[tokio::test]
async fn wi162_prevod_neznamy_kluc_422_s_kodom_unknown_field() {
    let shared = store();
    let app = router_with(shared.clone());
    let (a, b) = two_books(&app, &shared, "wi162-kluc").await;
    let (book_a, ch_a, _oa, tok_a, _sa) = &a;
    let (book_b, ch_b, _ob, _tok_b, _sb) = &b;
    let acc_a = account(&app, book_a, tok_a, "Zdroj", "EUR").await;
    let acc_b = account(&app, book_b, &b.3, "Cieľ", "EUR").await;

    let la = log_len(&shared, ch_a);
    let lb = log_len(&shared, ch_b);
    let mut body = transfer_body(&acc_a, book_b, &acc_b, "2026-03-10", "25.00");
    body["amounte"] = json!("99.00");
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(tok_a),
        Some(body),
    )
    .await;

    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "status sa WI 162 nesmie zmeniť: {status} {resp}"
    );
    assert_eq!(
        resp["code"].as_str(),
        Some("unknown_field"),
        "klient bez kódu nevie, čo pokazil — odpoveď musí byť JSON s `code`: {resp}"
    );
    assert!(
        resp["error"]
            .as_str()
            .unwrap_or("")
            .contains("kľúč „amounte“ v tejto operácii nepatrí (dovolené: account_id, to_book_id, to_account_id"),
        "WI 330: veta je spoločná s modulovou cestou a zoznam povolených sa vyberá zo \
         serde textu tvaru `expected one of \\`a\\`, \\`b\\`, …`: {resp}"
    );
    assert!(
        !resp["error"].as_str().unwrap_or("").contains("expected one of"),
        "surový serde výpočet (a súradnica `at line 1 column 79`) nesmie ísť klientovi: {resp}"
    );
    assert_eq!(leg_count(&shared, book_a), 0, "zdrojová kniha čistá");
    assert_eq!(leg_count(&shared, book_b), 0, "cieľová kniha čistá");
    assert_eq!(log_len(&shared, ch_a), la, "kanál A nezmenený");
    assert_eq!(log_len(&shared, ch_b), lb, "kanál B nezmenený");
}

// ---------------------------------------------------------------------------
// 6) WS `txn_transfer` → odmietnutý `transfer_ws_unsupported`
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi90_ws_txn_transfer_odmietnuty_transfer_ws_unsupported() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (a, b) = two_books(&app, &shared, "wsrej").await;
    let (book_a, ch_a, owner_a, tok_a, seed_a) = &a;
    let (book_b, ch_b, _, _, _) = &b;
    let acc_a = account(&app, book_a, tok_a, "Zdroj", "EUR").await;
    let acc_b = account(&app, book_b, &b.3, "Cieľ", "EUR").await;

    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(owner_a);
    let la = log_len(&shared, ch_a);
    let lb = log_len(&shared, ch_b);
    // Platný tvar (inak by reject bol o tvare, nie o WS).
    rejected(
        &mut ws,
        seed_a,
        *ch_a,
        &op_value(
            &uuid(0x61),
            "txn_transfer",
            book_a,
            &by,
            now() as i64,
            transfer_data(
                &uuid(0x62),
                &uuid(0x63),
                &acc_a,
                book_b,
                &acc_b,
                "2026-03-10",
                "25.00",
            ),
        ),
        "transfer_ws_unsupported",
    )
    .await;
    assert_eq!(leg_count(&shared, book_a), 0, "WS prevod nezapísal nohu");
    assert_eq!(leg_count(&shared, book_b), 0, "WS prevod nezapísal druhú nohu");
    assert_eq!(log_len(&shared, ch_a), la, "kanál A nezmenený");
    assert_eq!(log_len(&shared, ch_b), lb, "kanál B nezmenený");
}

// ---------------------------------------------------------------------------
// 6b) WI 441 rez 3 (podmienka 4): WS `txn_delete` nesmie siahnuť na jednu
//     nohu páru v tej istej knihe — existujúci kód, fantóm ani tam
// ---------------------------------------------------------------------------

/// **Podmienka 4 rozhodnutia B na karte 441:** „`txn_delete` cez WS na nohe
/// so živou väzbou buď urob rovnako, alebo ju odmietni **existujúcim** kódom
/// (nie novým). Fantóm nesmie ostať otvorený ani tam.“
///
/// WS jadro pripája **jeden záznam na frame** (`ws.rs::process_record`) —
/// partnerovu nohu páru za ním nepošle (na REST to robí
/// `rest_accounts::submit_pair_delete`, dve `txn_delete` v jednej
/// transakcii). Jednonohý kôš cez WS by bol ten istý fantóm. Odmietnutie
/// preto ide kódom **`transfer_ws_unsupported`** — tá istá abeceda ako pri
/// `txn_transfer` vyššie (D-126: nový kód nevzniká, dôvod je ten istý:
/// WS nepripojí dva záznamy na frame).
///
/// Druhý pol testu meria, že brána **nezatvára** celú operáciu: bežný
/// `txn_delete` bez väzby musí cez WS prejsť a nohu odoslať do koša.
#[tokio::test]
async fn wi441_ws_txn_delete_na_nohy_paru_odmietnuty_transfer_ws_unsupported() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_a, ch_a, owner_a, tok_a, seed_a) = book(&app, &shared, "wi441-wskos").await;
    let acc_a = account(&app, &book_a, &tok_a, "Účet A", "EUR").await;
    let acc_b = account(&app, &book_a, &tok_a, "Účet B", "EUR").await;

    // pár v tej istej knihe (WI 441 rez 1: `to_book_id` = tá istá kniha)
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(&tok_a),
        Some(transfer_body(&acc_a, &book_a, &acc_b, "2026-03-10", "25.00")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prevod v rámci knihy: {resp}");
    let tx_from = resp["tx_id_from"].as_str().unwrap().to_string();
    let tx_to = resp["tx_id_to"].as_str().unwrap().to_string();

    // bežná noha bez väzby — tá cez WS prejsť MUSÍ
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transactions"),
        Some(&tok_a),
        Some(json!({
            "account_id": acc_a,
            "date": "2026-03-11",
            "amount": "10.00",
            "note": "bezna",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "bežná transakcia: {resp}");
    let tx_plain = resp["tx_id"].as_str().unwrap().to_string();

    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner_a);
    let log_pred = log_len(&shared, &ch_a);

    // 1) `txn_delete` na nohe s väzbou v tej istej knihe → odmietnuté
    //    existujúcim kódom (nie novým — D-126)
    rejected(
        &mut ws,
        &seed_a,
        ch_a,
        &op_value(
            &uuid(0x71),
            "txn_delete",
            &book_a,
            &by,
            now() as i64,
            json!({"tx_id": tx_from}),
        ),
        "transfer_ws_unsupported",
    )
    .await;
    // fantóm sa neotvoril: obe nohy živé, log nedieravý (D-37)
    assert_eq!(
        q_i64(
            &shared,
            "SELECT trashed_on IS NOT NULL FROM fin_transaction \
             WHERE book_id = ?1 AND tx_id = ?2",
            &[&book_a, &tx_from],
        ),
        0,
        "noha A nesmie byť v koši cez WS"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT trashed_on IS NOT NULL FROM fin_transaction \
             WHERE book_id = ?1 AND tx_id = ?2",
            &[&book_a, &tx_to],
        ),
        0,
        "noha B nesmie byť v koši"
    );
    assert_eq!(log_len(&shared, &ch_a), log_pred, "odmietnutie nedieravé (D-37)");

    // 2) bežný `txn_delete` bez väzby cez WS **prejde** — brána nemrie
    //    celú operáciu, len nohu páru v tej istej knihe
    ok(
        &mut ws,
        &seed_a,
        ch_a,
        &op_value(
            &uuid(0x72),
            "txn_delete",
            &book_a,
            &by,
            now() as i64,
            json!({"tx_id": tx_plain}),
        ),
    )
    .await;
    assert_eq!(
        q_i64(
            &shared,
            "SELECT trashed_on IS NOT NULL FROM fin_transaction \
             WHERE book_id = ?1 AND tx_id = ?2",
            &[&book_a, &tx_plain],
        ),
        1,
        "bežná noha musí byť v koši — WS `txn_delete` bez väzby funguje ďalej"
    );

    // 3) **reverzný smer:** kôš páru RESTom (obe nohy + väzby v koši) a
    //    WS `restore` (txn_delete s `trashed_on: null`) na jednej nohe —
    //    polovičná obnova by bola ten istý fantóm, preto aj ona padá na
    //    `transfer_ws_unsupported`. Predikát `has_same_book_pair_leg`
    //    preto **nepoužíva** filter na `trashed_on` väzby.
    let (status, resp) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_a}/transactions/{tx_from}"),
        Some(&tok_a),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "kôš páru RESTom: {resp}");
    rejected(
        &mut ws,
        &seed_a,
        ch_a,
        &op_value(
            &uuid(0x73),
            "txn_delete",
            &book_a,
            &by,
            now() as i64,
            json!({"tx_id": tx_from, "trashed_on": null}),
        ),
        "transfer_ws_unsupported",
    )
    .await;
    // fantóm sa neotvoril ani obnovou cez WS: nohy ostali v koši
    assert_eq!(
        q_i64(
            &shared,
            "SELECT trashed_on IS NOT NULL FROM fin_transaction \
             WHERE book_id = ?1 AND tx_id = ?2",
            &[&book_a, &tx_from],
        ),
        1,
        "noha A zostáva v koši — WS restore páru neprešiel"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT trashed_on IS NOT NULL FROM fin_transaction \
             WHERE book_id = ?1 AND tx_id = ?2",
            &[&book_a, &tx_to],
        ),
        1,
        "noha B zostáva v koši"
    );
}

// ---------------------------------------------------------------------------
// 7) idempotencia: replay tej istej `op_id` (WS) → Ack, nohy sa nesčítajú
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi90_idempotencia_replay_op_id_nedvojnásobí_nohy() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (a, b) = two_books(&app, &shared, "idem").await;
    let (book_a, ch_a, owner_a, tok_a, seed_a) = &a;
    let (book_b, _ch_b, _, _, _) = &b;
    let acc_a = account(&app, book_a, tok_a, "Zdroj", "EUR").await;
    let acc_b = account(&app, book_b, &b.3, "Cieľ", "EUR").await;

    // 1) prevod RESTom — dve nohy existujú.
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(tok_a),
        Some(transfer_body(&acc_a, book_b, &acc_b, "2026-03-10", "25.00")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prevod: {resp}");
    let op_id = resp["op_id"].as_str().unwrap().to_string();
    let tx_from = resp["tx_id_from"].as_str().unwrap().to_string();
    let tx_to = resp["tx_id_to"].as_str().unwrap().to_string();
    assert_eq!(leg_amount(&shared, book_a, &tx_from), -2500);
    assert_eq!(leg_amount(&shared, book_b, &tx_to), 2500);

    // 2) WS replay tej istej `op_id` — `pre_append_check` (3) vráti OK
    //    pred typovými pravidlami ( replay ≠ conflict, D-35: replay mení
    //    len razítko, nie obsah) a `apply_op` je na existujúcej `op_id`
    //    no-op (`fin_applied_op`, PRIMARY KEY `op_id`).
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(owner_a);
    let ack = ok(
        &mut ws,
        seed_a,
        *ch_a,
        &op_value(
            &op_id,
            "txn_transfer",
            book_a,
            &by,
            now() as i64,
            // **ten istý `data`** ako pri REST odoslaní — replay tej istej
            // operácie, nie novej (uzol v REST vložil `tx_id` do `data`).
            transfer_data(&tx_from, &tx_to, &acc_a, book_b, &acc_b, "2026-03-10", "25.00"),
        ),
    )
    .await;
    assert!(ack.node_seq > 0, "replay dostane Ack so seq uzla");

    // 3) nohy **nie sú zdvojnásobené**: jedna noha v každej knihe, sumy
    //    nezmenené. `INSERT OR IGNORE` v aplikácii je druhá poistka.
    assert_eq!(leg_count(&shared, book_a), 1, "noha A stále práve jedna");
    assert_eq!(leg_count(&shared, book_b), 1, "noha B stále práve jedna");
    assert_eq!(leg_amount(&shared, book_a, &tx_from), -2500, "suma A nezmenená");
    assert_eq!(leg_amount(&shared, book_b, &tx_to), 2500, "suma B nezmenená");
}

// ---------------------------------------------------------------------------
// 8) WI 112: WS viaže `op.book_id` na prijímajúci kanál (`fin:<book_id>`)
// ---------------------------------------------------------------------------

/// Útok z auditu WI 90: člen A s rolou v B appenduje operáciu **o knihe B**
/// do kanála knihy A. Rola voči `op.book_id` prešla, projekcia B by sa
/// zmenila, ale rebuild B (číta len `fin:B`) by záznam stratil. Bránou je
/// `book_channel_mismatch` v `pre_append_check` (2b).
#[tokio::test]
async fn wi112_ws_op_s_cudzim_book_id_nedostane_sa_do_cudzieho_kanala() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    // `two_books` pridá ownera A do B ako `member` — rola by mu v B
    // txn_create dovolila. Odmietnutie teda MUSÍ prísť z viazania kanála.
    let (a, b) = two_books(&app, &shared, "wi112").await;
    let (_book_a, ch_a, owner_a, _tok_a, seed_a) = &a;
    let (book_b, ch_b, _ob, tok_b, _sb) = &b;
    let acc_b = account(&app, book_b, tok_b, "Účet B", "EUR").await;

    let by = to_hex(owner_a);
    let op = op_value(
        &uuid(0x81),
        "txn_create",
        book_b,
        &by,
        now() as i64,
        json!({
            "tx_id": uuid(0x82),
            "account_id": acc_b,
            "date": "2026-03-10",
            "amount": "10.00",
        }),
    );

    let la = log_len(&shared, ch_a);
    let lb = log_len(&shared, ch_b);

    // (a) ÚTOK: operácia o B appendnutá do kanála A → odmietnutá, nedieravo.
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    rejected(&mut ws, seed_a, *ch_a, &op, "book_channel_mismatch").await;
    assert_eq!(log_len(&shared, ch_a), la, "odmietnutie nedieravé (D-37)");
    assert_eq!(log_len(&shared, ch_b), lb, "kanál B nedieravý");
    assert_eq!(leg_count(&shared, book_b), 0, "projekcia B nezmenená");

    // (b) KONTROLA: tá istá operácia v správnom kanáli `fin:B` prejde —
    // dôkaz, že (a) odmietla viazanie kanála, nie rola ani podpis.
    ok(&mut ws, seed_a, *ch_b, &op).await;
    assert_eq!(leg_count(&shared, book_b), 1, "kontrolná transakcia v B");
    assert!(log_has_op(&shared, ch_b, &uuid(0x81)), "záznam sedí v kanáli B");
    assert_eq!(log_len(&shared, ch_a), la, "kanál A stále čistý");
}

// ---------------------------------------------------------------------------
// 9) WI 441: stráž `same_book` bola pre `txn_transfer` zrušená
// ---------------------------------------------------------------------------

/// **WI 441 (rez 1):** stráž `same_book` v bráne `txn_transfer`
/// (`accounts::gate`) bola **zrušená len pre transfer** — prevod medzi
/// dvoma účtami tej istej knihy je platná operácia (jedna logová operácia,
/// dve nohy s rôznymi `tx_id`). Tento slot meral pôvodne odmietnutie
/// (WI 123 N1: „stráž bez testu klame“, D-74); po WI 441 merá **opačné**
/// správanie, aby sa stráž nemohla ticho vrátiť.
///
/// **Rozpor na karte, reportovaný:** karta WI 441 žiada zrušenie politiky
/// na `accounts.rs:2130` a zároveň píše, že testy tohto súboru musia
/// ostať zelené bez úpravy očakávania. To je priamo neslučiteľné — tento
/// test bol zámerne napísaný na tú politiku. Test nie je vymazaný ani
/// ticho oslabený: je **premenovaný a prepinutý** na nové správanie, aby
/// slot naďalej meral prevod do tej istej knihy. Kód `same_book`
/// **zostáva** v `REJECT_CODES` (D-126) a fixtúra
/// `contracts/finance/transfer.json` ho stále uvádza medzi odmietnutiami —
/// aktualizácia fixtúry je mimo tento rez (contracts/** zakázaný) a je
/// reportovaná ako otvorená položka.
///
/// Test zároveň drží D-37 (žiadna diera v poradí) a AC 6 karty 441:
/// kanál pribudne **práve jeden** záznam — operácia v ňom stojí raz, nie
/// dvakrát.
#[tokio::test]
async fn wi441_straz_same_book_zrusena_prevod_do_tej_istej_knihy_prejde() {
    let shared = store();
    let app = router_with(shared.clone());
    // Všetko okrem cieľovej knihy sedelo už pôvodnému testu — tu musí
    // sedieť aj prevodu: účet v tej istej knihe, zhodná mena, voľný
    // zámok, rola ownera.
    let (book_a, ch_a, _owner, tok_a, _seed) = book(&app, &shared, "A-same-book").await;
    let acc_from = account(&app, &book_a, &tok_a, "Zdroj v A", "EUR").await;
    let acc_to = account(&app, &book_a, &tok_a, "Cieľ v A", "EUR").await;

    let la = log_len(&shared, &ch_a);

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(&tok_a),
        // `to_book_id` = tá istá kniha ako kniha v ceste — WI 441: už nie
        // `same_book`, ale platný prevod medzi účtami
        Some(transfer_body(&acc_from, &book_a, &acc_to, "2026-03-10", "25.00")),
    )
    .await;

    assert_eq!(status, StatusCode::CREATED, "prevod v rámci knihy: {resp}");
    assert_ne!(
        resp["code"].as_str().unwrap_or(""),
        "same_book",
        "stráž `same_book` bola pre transfer zrušená (WI 441): {resp}"
    );
    let op_id = resp["op_id"].as_str().expect("op_id").to_string();

    // Dve nohy tej istej knihy, jedna operácia: kanál pribudol práve o
    // jeden záznam (AC 6 — nie o dva) a projekcia má dva riadky.
    assert_eq!(log_len(&shared, &ch_a), la + 1, "kanál: práve jeden záznam (AC 6)");
    assert!(log_has_op(&shared, &ch_a, &op_id), "operácia je v kanáli");
    assert_eq!(leg_count(&shared, &book_a), 2, "dve nohy v tej istej knihe");
}

// ---------------------------------------------------------------------------
// 10) WI 123 N4: kontraktová fixtúra odpovede `POST /transfers` (D-69)
// ---------------------------------------------------------------------------

/// **WI 123 (nález N4 z review BE !64):** `contracts/finance/transfer.json`
/// je zdroj pravdy kontraktu (D-69) — FE si ho vendoruje a `FakeNode` sa
/// riadi ním. Fixtúra, ktorú nik neoveril, je lživý dokument (D-74),
/// preto tento test porovnáva **živú odpoveď** uzla s fixtúrou: status,
/// množinu kľúčov, typy hodnôt a tvrdenie o tom, kde a v akom type sa
/// číta suma.
#[tokio::test]
async fn wi123_fixtura_transfer_drzi_zivu_odpoved() {
    let shared = store();
    let app = router_with(shared.clone());
    let (a, b) = two_books(&app, &shared, "fixture").await;
    let (book_a, _ch_a, _oa, tok_a, _sa) = &a;
    let (book_b, _ch_b, _ob, tok_b, _sb) = &b;
    let acc_a = account(&app, book_a, tok_a, "Zdroj fixtúry", "EUR").await;
    let acc_b = account(&app, book_b, tok_b, "Cieľ fixtúry", "EUR").await;

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(tok_a),
        Some(transfer_body(&acc_a, book_b, &acc_b, "2026-03-10", "25.00")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prevod: {resp}");

    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../contracts/finance/transfer.json");
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("chýba kontraktová fixtúra {:?}: {e}", path));
    let fx: Value = serde_json::from_str(&raw).expect("transfer.json je platný JSON");

    // 1) status, ktorý fixtúra sľubuje
    assert_eq!(
        fx["status"].as_i64().unwrap() as u16,
        status.as_u16(),
        "fixtúra sľubuje iný status, než uzol vracia: {fx}"
    );

    // 2) kľúče živej odpovede = kľúče fixtúry (presne tá istá množina,
    //    nie „fixtúra obsahuje aspoň niečo“)
    let mut live: Vec<String> = resp.as_object().unwrap().keys().cloned().collect();
    let mut want: Vec<String> = fx["klice"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    live.sort();
    want.sort();
    assert_eq!(live, want, "kľúče odpovede nesedia s fixtúrou: {resp}");

    // 3) `priklad` musí mať tie isté kľúče ako `klice` — inak fixtúra
    //    ukazuje inú odpoveď, než sľubuje
    let mut priklad: Vec<String> = fx["priklad"].as_object().unwrap().keys().cloned().collect();
    priklad.sort();
    assert_eq!(priklad, want, "`priklad` neobsahuje presne kľúče z `klice`: {fx}");

    // 4) typy: `seq`/`to_seq` sú čísla (pečiatka uzla), id a hash reťazce.
    //    `typy` v fixtúre sú popis — tu je dôkaz, že popis sedí.
    assert!(resp["seq"].is_number(), "`seq` musí byť číslo: {resp}");
    assert!(resp["to_seq"].is_number(), "`to_seq` musí byť číslo: {resp}");
    for k in ["op_id", "record_hash", "tx_id_from", "tx_id_to"] {
        assert!(resp[k].is_string(), "`{k}` musí byť reťazec: {resp}");
    }
    assert_eq!(
        resp["record_hash"].as_str().unwrap().len(),
        64,
        "`record_hash` je hex 64 znakov: {resp}"
    );

    // 5) D-68/D-75: odpoveď prevodu nie je peňažný náhľad — žiadny kľúč
    //    nesmie končiť `_minor`. (Peniaze na drôte sú reťazec, ale `_minor`
    //    patrí náhľadu, nie potvrdeniu operácie.)
    for k in live.iter() {
        assert!(
            !k.ends_with("_minor"),
            "odpoveď prevodu nesmie niesť `_minor` kľúč (D-68/D-75): {resp}"
        );
    }

    // 6) `pozor_peňažné` fixtúry tvrdí, **kde** sa suma číta a **v akom
    //    type** je: `amount_minor` reťazec minor jednotiek, zdrojová noha
    //    záporná. Nech to tvrdenie dokáže ten istý test.
    for (book, tx, want_minor) in [
        (book_a.as_str(), resp["tx_id_from"].as_str().unwrap(), "-2500"),
        (book_b.as_str(), resp["tx_id_to"].as_str().unwrap(), "2500"),
    ] {
        let (st2, list) = call(
            &app,
            Method::GET,
            &format!("/m/finance/books/{book}/transactions?limit=100"),
            Some(tok_a),
            None,
        )
        .await;
        assert_eq!(st2, StatusCode::OK, "list transakcií: {list}");
        let row = list["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["tx_id"].as_str() == Some(tx))
            .unwrap_or_else(|| panic!("noha {tx} nie je v zozname knihy {book}: {list}"));
        assert_eq!(
            row["amount_minor"].as_str(),
            Some(want_minor),
            "suma nohy je reťazec minor jednotiek (D-68) a nohy majú oporné znamienko (D-35): {list}"
        );
    }
}

// ===========================================================================
// WI 90 F18 FX (rez 1): prevod medzi knihami s INOU menou a INOU mierkou
//
// Viazané rozhodnutie: „cross-book = dve knihy, každá môže mať inú menu a
// inú mierku ⇒ test s menami o rôznych mierkach (napr. 0 a 8) a test, že sa
// nikde nerounduje cez tichú mierku; ak prevod zahŕňa konverziu meny, kurz
// musí byť explicitný v operácii (nikdy ho neodvozuj z predvolenia).“
// ===========================================================================

/// Účet s **deklarovanou** mierkou. Vlastná mena ju musí niesť (D-35);
/// test si vyberá mierku zámerne mimo ISO predvolenia, aby sa ukázalo, že
/// uzol ju číta z účtu a nikde ju nedoplňuje tichou dvojkou.
async fn account_with_scale(
    app: &axum::Router,
    book_id: &str,
    token: &str,
    name: &str,
    currency: &str,
    scale: u8,
) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(token),
        Some(json!({
            "name": name,
            "type": "checking",
            "currency": currency,
            "currency_scale": scale,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "účet {currency}/{scale}: {resp}");
    resp["account_id"].as_str().unwrap().to_string()
}

/// Telo prevodu s kurzom: `fx_rate` (TEXT, D-68) a `fx_pair` (smer kurzu).
fn transfer_body_fx(
    acc_from: &str,
    to_book: &str,
    acc_to: &str,
    date: &str,
    amount: &str,
    rate: &str,
    pair: &str,
) -> Value {
    let mut v = transfer_body(acc_from, to_book, acc_to, date, amount);
    v["fx_rate"] = json!(rate);
    v["fx_pair"] = json!(pair);
    v
}

async fn call_raw(
    app: &axum::Router,
    method: Method,
    path: &str,
    token: Option<&str>,
) -> (StatusCode, Vec<u8>) {
    let mut builder = Request::builder().method(method).uri(path);
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    let resp = app
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 24).await.unwrap();
    (status, bytes.to_vec())
}

fn hex_of(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Úložňa **na disku**. Knižnica záloh je viazaná na cestu databázy:
/// in-memory úložňa na `POST …/backup` odpovie 503
/// `backup_dir_unavailable` (a nie je to chyba — je to vlastnosť tej ktorej
/// úložne), takže test s obnovou potrebuje diskovú.
fn disk_store(tag: &str) -> (SharedStore, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "myhsn-wi90-fx-{}-{}",
        tag,
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    (
        Arc::new(Mutex::new(Store::open(&dir.join("myhsn.db")).unwrap())),
        dir,
    )
}

// ---------------------------------------------------------------------------
// 12) rôzne meny a **rôzne mierky** (JPY 0 → vlastná mena 8), kurz v op
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi90_fx_prevod_jpy_mierka_0_na_vlastnu_menu_mierka_8_s_explicitnym_kurzom() {
    let shared = store();
    let app = router_with(shared.clone());
    let (a, b) = two_books(&app, &shared, "fx-scales").await;
    let (book_a, _ch_a, _oa, tok_a, _sa) = &a;
    let (book_b, _ch_b, _ob, tok_b, _sb) = &b;
    // JPY = mierka 0, XTB = vlastná mena s mierkou 8. Žiadna z nich nie je
    // tichá predvoľba `2`: obe čítame z účtu (`currency_scale`).
    let acc_a = account_with_scale(&app, book_a, tok_a, "Japonsky ucet", "JPY", 0).await;
    let acc_b = account_with_scale(&app, book_b, tok_b, "Vecny ucet", "XTB", 8).await;

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(tok_a),
        Some(transfer_body_fx(
            &acc_a,
            book_b,
            &acc_b,
            "2026-03-10",
            "1000",
            "0.00000125",
            "JPY/XTB",
        )),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prevod: {resp}");
    let tx_from = resp["tx_id_from"].as_str().unwrap().to_string();
    let tx_to = resp["tx_id_to"].as_str().unwrap().to_string();

    // Zdroj: 1000 JPY pri mierke 0 = 1000 najmenších jednotiek (i64, D-35).
    assert_eq!(leg_amount(&shared, book_a, &tx_from), -1000, "zdrojová noha v JPY");
    // Cieľ: 1000 × 0.00000125 = 0.00125 XTB, pri mierke 8 = 125 000.
    // Presné, bez zaoblenia: keby uzol použil mierku 2, vyšlo by 0.
    assert_eq!(
        leg_amount(&shared, book_b, &tx_to),
        125_000,
        "cieľová noha v mierke 8 — nie v tichej mierke 2"
    );
    assert_eq!(leg_count(&shared, book_a), 1);
    assert_eq!(leg_count(&shared, book_b), 1);

    // **Rebuild (Replay) = živá projekcia (Live)** pre obe knihy.
    let live_a = checksum(&shared, book_a);
    let live_b = checksum(&shared, book_b);
    rebuild(&shared, book_a);
    rebuild(&shared, book_b);
    assert_eq!(checksum(&shared, book_a), live_a, "rebuild A = živá projekcia A");
    assert_eq!(checksum(&shared, book_b), live_b, "rebuild B = živá projekcia B");
    assert_eq!(leg_amount(&shared, book_b, &tx_to), 125_000, "noha B po rebuildu");
}

// ---------------------------------------------------------------------------
// 13) zaokrúhlenie: poloha ide **od nuly** (D-35), nie nadol
//
// Toto je test, ktorý by bez opravy **klamal**: implementácia, ktorá
// prepočet oreže (trunkácia, `as i64`, alebo `f64`), dostane 12 a tvári sa,
// že prevod prebehol. `round_half_away_from_zero` dáva 13.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi90_fx_polovica_sa_zaokrhli_od_nuly_a_nie_dole() {
    let shared = store();
    let app = router_with(shared.clone());
    let (a, b) = two_books(&app, &shared, "fx-round").await;
    let (book_a, _ch_a, _oa, tok_a, _sa) = &a;
    let (book_b, _ch_b, _ob, tok_b, _sb) = &b;
    let acc_a = account_with_scale(&app, book_a, tok_a, "Japonsky ucet", "JPY", 0).await;
    let acc_b = account_with_scale(&app, book_b, tok_b, "Vecny ucet", "XTB", 8).await;

    // 5 JPY × 0.000000025 = 0.000000125. Pri mierke 8 je deväta číslica
    // presne polovica najmenšej jednotky → poloha od nuly → 0.00000013.
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(tok_a),
        Some(transfer_body_fx(
            &acc_a,
            book_b,
            &acc_b,
            "2026-03-10",
            "5",
            "0.000000025",
            "JPY/XTB",
        )),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prevod: {resp}");
    let tx_to = resp["tx_id_to"].as_str().unwrap().to_string();
    assert_eq!(
        leg_amount(&shared, book_b, &tx_to),
        13,
        "jediné zaokrúhlenie je `round_half_away_from_zero`; 12 by znamenalo orezávanie (alebo f64)"
    );
}

// ---------------------------------------------------------------------------
// 14) kurz sa **neodvodzuje z predvolenia**: rôzne meny bez kurzu = 422
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi90_fx_kurz_sa_neodvodzuje_z_predvolenia() {
    let shared = store();
    let app = router_with(shared.clone());
    let (a, b) = two_books(&app, &shared, "fx-nodefault").await;
    let (book_a, ch_a, _oa, tok_a, _sa) = &a;
    let (book_b, ch_b, _ob, tok_b, _sb) = &b;
    let acc_a = account_with_scale(&app, book_a, tok_a, "Japonsky ucet", "JPY", 0).await;
    let acc_b = account_with_scale(&app, book_b, tok_b, "Vecny ucet", "XTB", 8).await;

    let len_a = log_len(&shared, ch_a);
    let len_b = log_len(&shared, ch_b);
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(tok_a),
        Some(transfer_body(&acc_a, book_b, &acc_b, "2026-03-10", "1000")),
    )
    .await;
    // Kód `rate_unavailable` zostáva (D-68: FE rozlišuje strojovým kódom).
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "bez kurzu: {resp}");
    assert_eq!(
        resp["code"].as_str(),
        Some("rate_unavailable"),
        "bez kurzu MUSÍ ostať 422 `rate_unavailable` — uzol nesmie vymyslieť predvolený kurz"
    );
    assert_eq!(leg_count(&shared, book_a), 0, "ani jedna noha v zdrojovej knihe");
    assert_eq!(leg_count(&shared, book_b), 0, "ani jedna noha v cieľovej knihe");
    assert_eq!(log_len(&shared, ch_a), len_a, "log A sa nepridal");
    assert_eq!(log_len(&shared, ch_b), len_b, "log B sa nepridal");
}

// ---------------------------------------------------------------------------
// 15) zlý kurz: 400 `fx_rate_invalid` a **žiadna polovičná operácia**
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi90_fx_zly_kurz_nenechava_polovicnu_operaciu_v_ziadnej_knihe() {
    let shared = store();
    let app = router_with(shared.clone());
    let (a, b) = two_books(&app, &shared, "fx-badrate").await;
    let (book_a, ch_a, _oa, tok_a, _sa) = &a;
    let (book_b, ch_b, _ob, tok_b, _sb) = &b;
    let acc_a = account_with_scale(&app, book_a, tok_a, "Japonsky ucet", "JPY", 0).await;
    let acc_b = account_with_scale(&app, book_b, tok_b, "Vecny ucet", "XTB", 8).await;

    // `0` a `-1.50` prejdú tvarom, zamietne ich výpočet; `abc` a `1e5`
    // (exponent) zamietne tvar. Všetky štyri majú ten istý strojový kód.
    for rate in ["0", "-1.50", "abc", "1e5"] {
        let len_a = log_len(&shared, ch_a);
        let len_b = log_len(&shared, ch_b);
        let (status, resp) = call(
            &app,
            Method::POST,
            &format!("/m/finance/books/{book_a}/transfers"),
            Some(tok_a),
            Some(transfer_body_fx(
                &acc_a,
                book_b,
                &acc_b,
                "2026-03-10",
                "1000",
                rate,
                "JPY/XTB",
            )),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "kurz {rate}: {resp}");
        assert_eq!(
            resp["code"].as_str(),
            Some("fx_rate_invalid"),
            "kurz {rate} musí mať kód `fx_rate_invalid`: {resp}"
        );
        // **Nič sa neaplikovalo:** žiadna noha v ktorejkoľvek knihe, žiadny
        // append v ktorejkoľvek histórii (D-37: odmietnutie bez stopy).
        assert_eq!(leg_count(&shared, book_a), 0, "kurz {rate}: noha v A");
        assert_eq!(leg_count(&shared, book_b), 0, "kurz {rate}: noha v B");
        assert_eq!(log_len(&shared, ch_a), len_a, "kurz {rate}: log A");
        assert_eq!(log_len(&shared, ch_b), len_b, "kurz {rate}: log B");
    }
}

// ---------------------------------------------------------------------------
// 16) prehodený / chýbajúci pár: 422 `fx_pair_mismatch`, nič zapísané
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi90_fx_prehodeny_par_je_422_a_nie_tichy_stonasobny_omyl() {
    let shared = store();
    let app = router_with(shared.clone());
    let (a, b) = two_books(&app, &shared, "fx-pair").await;
    let (book_a, ch_a, _oa, tok_a, _sa) = &a;
    let (book_b, ch_b, _ob, tok_b, _sb) = &b;
    let acc_a = account_with_scale(&app, book_a, tok_a, "Japonsky ucet", "JPY", 0).await;
    let acc_b = account_with_scale(&app, book_b, tok_b, "Vecny ucet", "XTB", 8).await;

    // (a) pár pozadva: číslo sedí na smer JPY→XTB, pár tvrdí XTB→JPY.
    let len_a = log_len(&shared, ch_a);
    let len_b = log_len(&shared, ch_b);
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(tok_a),
        Some(transfer_body_fx(
            &acc_a,
            book_b,
            &acc_b,
            "2026-03-10",
            "1000",
            "0.00000125",
            "XTB/JPY",
        )),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "pár pozadva: {resp}");
    assert_eq!(resp["code"].as_str(), Some("fx_pair_mismatch"), "pár pozadva: {resp}");

    // (b) kurz bez páru: číslo bez smeru je pri peniazoch polovica vety.
    let mut body = transfer_body(&acc_a, book_b, &acc_b, "2026-03-10", "1000");
    body["fx_rate"] = json!("0.00000125");
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(tok_a),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "kurz bez páru: {resp}");
    assert_eq!(resp["code"].as_str(), Some("fx_pair_mismatch"), "kurz bez páru: {resp}");

    assert_eq!(leg_count(&shared, book_a), 0, "pár: noha v A");
    assert_eq!(leg_count(&shared, book_b), 0, "pár: noha v B");
    assert_eq!(log_len(&shared, ch_a), len_a, "pár: log A");
    assert_eq!(log_len(&shared, ch_b), len_b, "pár: log B");
}

// ---------------------------------------------------------------------------
// 17) idempotencia FX: dve odoslania tej istej `op_id` = jeden výsledok
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi90_fx_idempotencia_dve_odoslania_tej_istej_op_id_jeden_vysledok() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (a, b) = two_books(&app, &shared, "fx-idem").await;
    let (book_a, ch_a, owner_a, tok_a, seed_a) = &a;
    let (book_b, _ch_b, _ob, tok_b, _sb) = &b;
    let acc_a = account_with_scale(&app, book_a, tok_a, "Japonsky ucet", "JPY", 0).await;
    let acc_b = account_with_scale(&app, book_b, tok_b, "Vecny ucet", "XTB", 8).await;

    // 1) prvá transakcia: dve nohy, prepočet 125 000.
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(tok_a),
        Some(transfer_body_fx(
            &acc_a,
            book_b,
            &acc_b,
            "2026-03-10",
            "1000",
            "0.00000125",
            "JPY/XTB",
        )),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prevod: {resp}");
    let op_id = resp["op_id"].as_str().unwrap().to_string();
    let tx_from = resp["tx_id_from"].as_str().unwrap().to_string();
    let tx_to = resp["tx_id_to"].as_str().unwrap().to_string();
    assert_eq!(leg_amount(&shared, book_b, &tx_to), 125_000);

    // 2) **druhé odoslanie tej istej operácie** (rovnaké `op_id`, rovnaké
    //    `data` vrátane kurzu). Uzol ju musí pokladať za replay: Ack áno,
    //    zápis nie (`fin_applied_op`, PRIMARY KEY `op_id`).
    let mut data = transfer_data(&tx_from, &tx_to, &acc_a, book_b, &acc_b, "2026-03-10", "1000");
    data["fx_rate"] = json!("0.00000125");
    data["fx_pair"] = json!("JPY/XTB");
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(owner_a);
    let ack = ok(
        &mut ws,
        seed_a,
        *ch_a,
        &op_value(&op_id, "txn_transfer", book_a, &by, now() as i64, data),
    )
    .await;
    assert!(ack.node_seq > 0, "replay dostane Ack so seq uzla");

    // 3) jeden výsledok: nohy nie sú zdvojnásobené, sumy nezmenené.
    assert_eq!(leg_count(&shared, book_a), 1, "noha A stále práve jedna");
    assert_eq!(leg_count(&shared, book_b), 1, "noha B stále práve jedna");
    assert_eq!(leg_amount(&shared, book_a, &tx_from), -1000, "suma A nezmenená");
    assert_eq!(
        leg_amount(&shared, book_b, &tx_to),
        125_000,
        "suma B nezmenená — replay nesmie prepočet zopakovať"
    );
}

// ---------------------------------------------------------------------------
// 18) Live vs Replay: rebuild **a** obnova z archívu s kontrolným súčtom
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi90_fx_rebuild_a_restore_s_kontrolnym_suctom_live_versus_replay() {
    let (shared, _dir_src) = disk_store("fx-restore");
    let app = router_with(shared.clone());
    let (a, b) = two_books(&app, &shared, "fx-restore").await;
    let (book_a, _ch_a, _oa, tok_a, _sa) = &a;
    let (book_b, _ch_b, _ob, tok_b, _sb) = &b;
    let acc_a = account_with_scale(&app, book_a, tok_a, "Japonsky ucet", "JPY", 0).await;
    let acc_b = account_with_scale(&app, book_b, tok_b, "Vecny ucet", "XTB", 8).await;

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(tok_a),
        Some(transfer_body_fx(
            &acc_a,
            book_b,
            &acc_b,
            "2026-03-10",
            "1000",
            "0.00000125",
            "JPY/XTB",
        )),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prevod: {resp}");

    // **Live** checksum oboch kníh.
    let live_a = checksum(&shared, book_a);
    let live_b = checksum(&shared, book_b);

    // **Replay** v tej istej úložni: rebuild číta len kanál danej knihy.
    rebuild(&shared, book_a);
    assert_eq!(checksum(&shared, book_a), live_a, "rebuild A = Live A");
    rebuild(&shared, book_b);
    assert_eq!(checksum(&shared, book_b), live_b, "rebuild B = Live B");

    // **Obnova do celej novej úložne:** archív knihy A neobsahuje účet knihy
    // B, a predsa obsahuje prevod A → B. Cieľová noha patrí do B (jej archív
    // ju má tiež) — v A sa nesmie vynucovať ani falzifikovať. Kontrolný
    // súčet obnovenej knihy sa musí rovnať Live A.
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/backup"),
        Some(tok_a),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "backup: {body}");
    let archive_id = body["archive_id"].as_str().unwrap().to_string();
    let (status, bytes) = call_raw(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_a}/backup/{archive_id}"),
        Some(tok_a),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "archív: {status}");
    let archive_hex = hex_of(&bytes);

    let (shared_new, _dir_new) = disk_store("fx-restore-new");
    let app_new = router_with(shared_new.clone());
    let seed = seed_for("fx-zachrankyna");
    let (_z, tok_z) = make_session(&shared_new, "fx-zachrankyna", &[&seed]);
    // **Meno knihy je súčasťou súčtu** (`compute_book_checksum` feeduje
    // `fin_book.name`), preto obnova používa to isté meno ako zdroj — inak
    // sa porovnáva súčet inej knihy. (Rovnaký vzor ako `finance_f18p`.)
    let (status, body) = call(
        &app_new,
        Method::POST,
        "/m/finance/books/restore",
        Some(&tok_z),
        Some(json!({"archive_hex": archive_hex, "name": "A-fx-restore"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "restore do novej úložne: {body}");
    assert_eq!(
        body["checksum"].as_str().unwrap(),
        live_a,
        "checksum obnovenej knihy = Live checksum zdroja (kurz je v operácii, nie v tabuľke)"
    );
    let new_book = body["book"]["book_id"].as_str().unwrap().to_string();
    assert_eq!(
        leg_count(&shared_new, &new_book),
        1,
        "obnovená kniha má práve svoju nohu — cieľovú nohu knihy B si obnoví B"
    );
    let tx_from = resp["tx_id_from"].as_str().unwrap();
    assert_eq!(tx_from.len(), 36, "potvrdenie nesie uuid nohy");
    assert_eq!(
        q_i64(
            &shared_new,
            "SELECT amount FROM fin_transaction WHERE book_id = ?1",
            &[&new_book.as_str()]
        ),
        -1000,
        "obnovená zdrojová noha sedí (i64 minor units, JPY mierka 0)"
    );
}

// ---------------------------------------------------------------------------
// 9) **WI 422 (poznámka riaditeľa #4889):** WS stráž kľúča `undo_of`
// ---------------------------------------------------------------------------

/// `import_undo` je cez WS zamietnutý celý, ale `budget_delete` a `plan_delete`
/// doménové WS operácie **SÚ** — preto musí WS odmietnuť ich kľúč `undo_of`.
/// Bez stráže by člen zmazal dedup marker cudzej operácie a odomkol jej druhú
/// aplikáciu (re-import peňazí). Pravidlo je jedna funkcia pre oba kanály
/// (**D-37**); REST polovicu drží `finance_wi422_undo_of_channel_guard.rs`,
/// WS polovicu tieto dva testy — pred týmto MR ju nedržal **žiaden** test.
#[tokio::test]
async fn wi422_ws_budget_delete_s_undo_of_odmietnuty() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (a, _b) = two_books(&app, &shared, "wi422-ws-a").await;
    let (book_a, ch_a, owner_a, _tok_a, seed_a) = &a;

    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(owner_a);
    let la = log_len(&shared, ch_a);

    // Platný tvar (inak by reject bol o tvare, nie o kanáli).
    rejected(
        &mut ws,
        seed_a,
        *ch_a,
        &op_value(
            &uuid(0xf1),
            "budget_delete",
            book_a,
            &by,
            now() as i64,
            json!({
                "budget_id": uuid(0xf2),
                "undo_of": uuid(0xf3),
            }),
        ),
        "import_undo_ws_unsupported",
    )
    .await;
    assert_eq!(log_len(&shared, ch_a), la, "odmietnutie nenechá dieru v logu");
}

/// Tá istá stráž nad `plan_delete` — `validate_shape` povoľuje `undo_of` aj pri
/// pláne (`PLAN_DELETE_KEYS`), takže bez stráže by prešlo to isté.
#[tokio::test]
async fn wi422_ws_plan_delete_s_undo_of_odmietnuty() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (a, _b) = two_books(&app, &shared, "wi422-ws-b").await;
    let (book_a, ch_a, owner_a, _tok_a, seed_a) = &a;

    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(owner_a);
    let la = log_len(&shared, ch_a);

    rejected(
        &mut ws,
        seed_a,
        *ch_a,
        &op_value(
            &uuid(0xf4),
            "plan_delete",
            book_a,
            &by,
            now() as i64,
            json!({
                "plan_id": uuid(0xf5),
                "undo_of": uuid(0xf6),
            }),
        ),
        "import_undo_ws_unsupported",
    )
    .await;
    assert_eq!(log_len(&shared, ch_a), la, "odmietnutie nenechá dieru v logu");
}

/// **Kontrola, že stráž nie je zámok:** `budget_delete` **bez** `undo_of` je
/// legálna doménová WS operácia a musí naďalej prejsť.
#[tokio::test]
async fn wi422_kontrola_ws_budget_delete_bez_undo_of_prejde() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (a, _b) = two_books(&app, &shared, "wi422-ws-c").await;
    let (book_a, ch_a, owner_a, _tok_a, seed_a) = &a;

    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(owner_a);

    let ack = ws
        .append(
            seed_a,
            *ch_a,
            &op_value(
                &uuid(0xf7),
                "budget_delete",
                book_a,
                &by,
                now() as i64,
                json!({"budget_id": uuid(0xf8)}),
            ),
        )
        .await
        .expect("ručný `budget_delete` bez `undo_of` musí cez WS prejsť");
    assert!(ack.node_seq > 0, "ack nesie poradie uzla");
    assert!(
        log_has_op(&shared, ch_a, &uuid(0xf7)),
        "legálna operácia je v logu"
    );
}

// ---------------------------------------------------------------------------
// WI 443 — `txn_transfer` píše väzbu oboch nôh: tou istou write-cestou ako
// `txn_create` + `transfer_link` (jediný `INSERT` v
// `transfer_link::apply_link_leg`), riadok pod knihou **svojej nohy**,
// `link_id` derivované zo **zdrojovej** knihy (v oboch kanáloch tá istá).
// ---------------------------------------------------------------------------

/// **Riadok stojí pod knihou svojej nohy** (PK `(book_id, tx_id)`, čítania
/// filtrujú `t.book_id = ?1`) a **`link_id` sa derivuje zo zdrojovej
/// knihy** — `submit_transfer` appenduje tú istú operáciu do oboch
/// kanálov s top-level `book_id` = zdroj. Proti-dôkaz: derivácia z
/// cieľovej knihy by dala dvom knihám dve rôzne identity a pár by nikdy
/// nevznikol.
#[tokio::test]
async fn wi443_prevod_pise_vazbu_pod_knihou_svojej_nohy_a_link_id_zdroja() {
    let shared = store();
    let app = router_with(shared.clone());
    let (a, b) = two_books(&app, &shared, "wi443-shape").await;
    let (book_a, _ch_a, _oa, tok_a, _sa) = &a;
    let (book_b, _ch_b, _ob, tok_b, _sb) = &b;
    let acc_a = account(&app, book_a, tok_a, "Účet A", "EUR").await;
    let acc_b = account(&app, book_b, tok_b, "Účet B", "EUR").await;

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(tok_a),
        Some(transfer_body(&acc_a, book_b, &acc_b, "2026-03-10", "25.00")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prevod: {resp}");
    let tx_from = resp["tx_id_from"].as_str().expect("tx_id_from").to_string();
    let tx_to = resp["tx_id_to"].as_str().expect("tx_id_to").to_string();

    // Identita zo **zoradeného páru** zdrojovej knihy — tá istá definícia
    // ako pri `txn_create` + `transfer_link` (#3243), jediný `INSERT` pre
    // obe cesty (rozhodnutie riaditeľa na karte WI 443).
    let want = transfer_link::link_id(book_a, &tx_from, &tx_to);
    assert_eq!(
        want,
        transfer_link::link_id(book_a, &tx_to, &tx_from),
        "zoradenie je súčasťou definície (#3243)"
    );
    assert_ne!(
        want,
        transfer_link::link_id(book_b, &tx_from, &tx_to),
        "`link_id` sa derivuje zo zdrojovej knihy, nie z cieľovej — inak \
         by dve knihy niesli dva rôzne identifikátory toho istého páru"
    );

    // **Jeden riadok na nohu pod jej vlastnou knihou**, ten istý
    // `link_id`, `other_tx_id` ukazuje na partnera.
    //
    // **Poradie sa triedi na oboch stranách.** `link_rows` radí
    // `ORDER BY book_id, tx_id`, ale id kníh vzniká `uuid_v4()` — pevne
    // napísaný očakávaný zoznam je minca (50 %), namerané na dvoch
    // po sebe idúcich behoch. Triedenie je súčasť tvrdenia, nie dekorácia:
    // test tvrdí množinu dvoch riadkov, nie ich poradie.
    let mut ocakavane = vec![
        (book_a.clone(), tx_from.clone(), want.clone(), tx_to.clone(), None),
        (book_b.clone(), tx_to.clone(), want.clone(), tx_from.clone(), None),
    ];
    ocakavane.sort();
    assert_eq!(
        link_rows(&shared),
        ocakavane,
        "dva väzbové riadky: každý pod knihou svojej nohy, jeden pár"
    );
}

/// **Rebuild knihy A aj rebuild knihy B dajú pre ten istý pár ten istý
/// `link_id`:** každý kanál prehráva len riadky svojej knihy, ale derivácia
/// je zo zdrojovej knihy, ktorá je v oboch kanáloch tá istá. (Presne to
/// žiada karta WI 443, bod 2.)
#[tokio::test]
async fn wi443_link_id_prevodu_sedi_v_oboch_knihach_rebuild_a_rebuild_b() {
    let shared = store();
    let app = router_with(shared.clone());
    let (a, b) = two_books(&app, &shared, "wi443-rebuild").await;
    let (book_a, _ch_a, _oa, tok_a, _sa) = &a;
    let (book_b, _ch_b, _ob, tok_b, _sb) = &b;
    let acc_a = account(&app, book_a, tok_a, "Účet A", "EUR").await;
    let acc_b = account(&app, book_b, tok_b, "Účet B", "EUR").await;

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(tok_a),
        Some(transfer_body(&acc_a, book_b, &acc_b, "2026-03-10", "25.00")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prevod: {resp}");

    let live = link_rows(&shared);
    assert_eq!(live.len(), 2, "žijú dva riadky páru");

    // Rebuild A vymaže a z logu A obnoví riadky knihy A; rebuild B totiež
    // pre knihy B. Ani jeden nesmie zmeniť identitu páru.
    rebuild(&shared, book_a);
    let after_a = link_rows(&shared);
    rebuild(&shared, book_b);
    let after_b = link_rows(&shared);
    assert_eq!(after_a, live, "rebuild A nemení pár (žiadny fantómový ani stratený riadok)");
    assert_eq!(after_b, live, "rebuild B nemení pár");

    // Jadro kartového požiadavky: riadok nohy A po rebuilde A a riadok
    // nohy B po rebuilde B nesú **tú istú** identitu.
    let row_a = after_a.iter().find(|r| r.0 == *book_a).expect("riadok A");
    let row_b = after_b.iter().find(|r| r.0 == *book_b).expect("riadok B");
    assert_eq!(
        row_a.2, row_b.2,
        "rebuild A a rebuild B dali pre ten istý pár rôzny `link_id`"
    );
}

/// **Backfill = bump projekcie → rebuild** (D-35): DB, ktorej log obsahuje
/// prevody a väzbová tabuľa je prázdna (stav pred WI 443), dostane riadky
/// **dopísané rebuildom** — tou istou `apply_op`, žiadny samostatný
/// backfill kód. (Karta WI 443, bod 5.)
#[tokio::test]
async fn wi443_backfill_rebuild_dopise_vazby_kde_log_je_a_vazby_chybia() {
    let (shared, dir) = disk_store("wi443-backfill");
    let app = router_with(shared.clone());
    let (a, b) = two_books(&app, &shared, "wi443-backfill").await;
    let (book_a, _ch_a, _oa, tok_a, _sa) = &a;
    let (book_b, _ch_b, _ob, tok_b, _sb) = &b;
    let acc_a = account(&app, book_a, tok_a, "Účet A", "EUR").await;
    let acc_b = account(&app, book_b, tok_b, "Účet B", "EUR").await;

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(tok_a),
        Some(transfer_body(&acc_a, book_b, &acc_b, "2026-03-10", "25.00")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prevod: {resp}");
    let live = link_rows(&shared);
    assert_eq!(live.len(), 2, "živá projekcia má pár");

    // Simulácia DB pred WI 443: **log zostáva**, projekcia väzby neobsahuje
    // — presne to stará definícia `apply_op` produkovala. Bump 17 → 18
    // zneplatní cache a rebuild má doplniť, čo log vyprodukuje dnes.
    {
        let conn = rusqlite::Connection::open(dir.join("myhsn.db")).expect("DB súbor");
        conn.execute("DELETE FROM fin_transfer_link", []).expect("vyčistenie väzieb");
    }
    assert!(link_rows(&shared).is_empty(), "starý stav: log je, väzby chýbajú");

    rebuild(&shared, book_a);
    rebuild(&shared, book_b);
    assert_eq!(
        link_rows(&shared),
        live,
        "rebuild dopísal väzby z logu — backfill je recompute, nie samostatný kód (D-35)"
    );
}

/// **Kôš = kôš páru, obnova = obnova páru** (WI 443, bod 6 → **WI 470**):
/// zmazanie jednej nohy cross-book prevodu sadne `trashed_on` na **oba**
/// väzbové riadky naraz — a od WI 470 aj na **obe** `fin_transaction` nohy
/// naraz, v **jednej** transakcii cez **dva** kanály (`fin:A`, `fin:B`;
/// rozhodnutie riaditeľa, voľba A — rovnako ako `submit_transfer`).
///
/// **Vedomé prepísanie pinovania (WI 470):** pred touto kartou test pinul
/// len väzbovú polovicu — cieľová noha v knihe B zostala **živá**. To nebola
/// vlastnosť, ale miera chyby: živá noha s mŕtvou väzbou sa prestala
/// vylučovať predikátom `EXCLUDE_LIVE_TRANSFER_LEGS` a počítala sa do
/// agregátov knihy B ako bežný pohyb (**fantómny príjem +25.00** — merané
/// na karte). Pinovanie „noha B žije“ pinovalo chybu; WI 441 urobila
/// to isté prepísanie pre pár v tej istej knihe
/// (`vratenie_transferu_v_ramci_knihy_zmaze_obe_nohy`).
///
/// Návrat z koša je inverzný: **obe** nohy aj **oba** riadky bez
/// `trashed_on`, bez nového viazania. Podmienka 2 karty: agregáty oboch
/// kníh (dashboard `totals`, register, zostatky) sa musia po koši a
/// obnove rovnať stavu **pred** košom. Pôvodné #3243 („návrat väzbu
/// neobnovuje“) karta WI 443 mení; kompenzácia importu (`mmex_import::
/// apply_undo`, arm `txn_delete`) pár obnovuje inverzne už od WI 263.
/// D-35: rebuild oboch kníh dáva ten istý stav.
#[tokio::test]
async fn wi443_kos_a_obnova_prevodu_sadia_na_oboch_nohach() {
    let shared = store();
    let app = router_with(shared.clone());
    let (a, b) = two_books(&app, &shared, "wi443-trash").await;
    let (book_a, ch_a, _oa, tok_a, _sa) = &a;
    let (book_b, ch_b, _ob, tok_b, _sb) = &b;
    let acc_a = account(&app, book_a, tok_a, "Účet A", "EUR").await;
    let acc_b = account(&app, book_b, tok_b, "Účet B", "EUR").await;

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(tok_a),
        Some(transfer_body(&acc_a, book_b, &acc_b, "2026-03-10", "25.00")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prevod: {resp}");
    let tx_from = resp["tx_id_from"].as_str().expect("tx_id_from").to_string();
    let tx_to = resp["tx_id_to"].as_str().expect("tx_id_to").to_string();
    let link = link_rows(&shared)[0].2.clone();

    // **Snímka agregátov pred košom** (podmienka 2): nohy s živou väzbou sa
    // do `totals` nepočítajú, register ich obsahuje, zostatky áno.
    let totals_a_pred = totals(&app, book_a, tok_a, "2026-03").await;
    let totals_b_pred = totals(&app, book_b, tok_b, "2026-03").await;
    let reg_a_pred = register_ids(&app, book_a, tok_a).await;
    let reg_b_pred = register_ids(&app, book_b, tok_b).await;
    let bal_a_pred = balance_minor(&app, book_a, tok_a, &acc_a).await;
    let bal_b_pred = balance_minor(&app, book_b, tok_b, &acc_b).await;
    let la = log_len(&shared, ch_a);
    let lb = log_len(&shared, ch_b);

    // Kôš jednej nohy (REST `DELETE …/transactions/{t}`, deň koša = dátum
    // transakcie): **WI 470** — dva `txn_delete`, jedna transakcia, každý
    // záznam v kanáli svojej knihy.
    let (status, resp) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_a}/transactions/{tx_from}"),
        Some(tok_a),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "kôš nohy: {resp}");
    // **dva appendy, dva kanály:** log A aj log B narástol práve o jeden
    // záznam — operácia páru je jedna operácia, nie dve za seba.
    assert_eq!(log_len(&shared, ch_a), la + 1, "kanál A +1 záznam");
    assert_eq!(log_len(&shared, ch_b), lb + 1, "kanál B +1 záznam");
    // Rovnako ako vyššie: očakávaná množina sa triedi, lebo `link_rows`
    // radí podľa `book_id, tx_id` a id kníh sú `uuid_v4()`.
    let mut ocakavane_kos = vec![
        (
            book_a.clone(),
            tx_from.clone(),
            link.clone(),
            tx_to.clone(),
            Some("2026-03-10".to_string()),
        ),
        (
            book_b.clone(),
            tx_to.clone(),
            link.clone(),
            tx_from.clone(),
            Some("2026-03-10".to_string()),
        ),
    ];
    ocakavane_kos.sort();
    assert_eq!(
        link_rows(&shared),
        ocakavane_kos,
        "kôš jednej nohy = kôš PÁRU aj cez dve knihy (#3243, D-09)"
    );
    // **WI 470 (nová časť pinovania):** kôš sadá aj na **obe nohy** —
    // pred kartou tu stála živá noha B a fantóm v agregátoch.
    assert_eq!(
        leg_trashed(&shared, book_a, &tx_from).as_deref(),
        Some("2026-03-10"),
        "zdrojová noha v koši"
    );
    assert_eq!(
        leg_trashed(&shared, book_b, &tx_to).as_deref(),
        Some("2026-03-10"),
        "cieľová noha v druhej knihe MUSÍ byť v koši naraz — živá noha s \
         mŕtvou väzbou je fantómny príjem (merané na karte)"
    );
    // **žiadny fantóm v B po koši:** totals B sa rovnajú snímke pred košom
    // (živá noha bez väzby by sem pridala +25.00 príjem).
    assert_eq!(
        totals(&app, book_b, tok_b, "2026-03").await,
        totals_b_pred,
        "kôš cross-book páru nesmie v B vytvoriť fantómny príjem"
    );
    // register oboch kníh: obe nohy von (D-09: trash von z registra).
    assert!(!register_ids(&app, book_a, tok_a).await.contains(&tx_from));
    assert!(!register_ids(&app, book_b, tok_b).await.contains(&tx_to));

    // Návrat z koša (REST `POST …/restore` → `trashed_on: null`) obnovuje
    // pár inverzne: **oba** riadky bez `trashed_on`, **obe** nohy živé,
    // bez nového viazania.
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transactions/{tx_from}/restore"),
        Some(tok_a),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "návrat z koša: {resp}");
    let rows = link_rows(&shared);
    assert_eq!(rows.len(), 2, "riadky páru žijú (D-36: žiadny hard DELETE)");
    assert!(
        rows.iter().all(|r| r.4.is_none()),
        "obnova = obnova PÁRU: {rows:?}"
    );
    assert_eq!(leg_trashed(&shared, book_a, &tx_from), None, "noha A živá");
    assert_eq!(leg_trashed(&shared, book_b, &tx_to), None, "noha B živá");

    // **Podmienka 2 karty:** agregáty oboch kníh po koši a obnove = stav
    // pred košom (totals, register, zostatky).
    assert_eq!(totals(&app, book_a, tok_a, "2026-03").await, totals_a_pred, "A totals");
    assert_eq!(totals(&app, book_b, tok_b, "2026-03").await, totals_b_pred, "B totals");
    assert_eq!(register_ids(&app, book_a, tok_a).await, reg_a_pred, "A register");
    assert_eq!(register_ids(&app, book_b, tok_b).await, reg_b_pred, "B register");
    assert_eq!(balance_minor(&app, book_a, tok_a, &acc_a).await, bal_a_pred, "A zostatok");
    assert_eq!(balance_minor(&app, book_b, tok_b, &acc_b).await, bal_b_pred, "B zostatok");

    // D-35: log (prevod + kôš + obnova) musí po rebuildu dať ten istý stav.
    rebuild(&shared, book_a);
    rebuild(&shared, book_b);
    assert_eq!(link_rows(&shared), rows, "rebuild = živá projekcia po koši a obnove");
    assert_eq!(leg_trashed(&shared, book_a, &tx_from), None, "rebuild: noha A živá");
    assert_eq!(leg_trashed(&shared, book_b, &tx_to), None, "rebuild: noha B živá");
}

/// **Fantómová väzba zakázaná** (karta WI 443, bod 3): archív knihy A
/// neobsahuje účet knihy B, preto obnova do celej novej úložne **nepíše**
/// cieľovú nohu ani jej väzbový riadok — väzba sa píše len pre nohu, ktorá
/// v tejto DB skutočne stojí. Obnovená kniha má práve jeden väzbový riadok
/// pod svojím (remapovaným) id a jej súčet sa rovná Live A.
#[tokio::test]
async fn wi443_archiv_knihy_a_nepise_fantomovu_vazbu_cielovej_nohy() {
    let (shared, _dir_src) = disk_store("wi443-restore");
    let app = router_with(shared.clone());
    let (a, b) = two_books(&app, &shared, "wi443-restore").await;
    let (book_a, _ch_a, _oa, tok_a, _sa) = &a;
    let (book_b, _ch_b, _ob, tok_b, _sb) = &b;
    let acc_a = account(&app, book_a, tok_a, "Účet A", "EUR").await;
    let acc_b = account(&app, book_b, tok_b, "Účet B", "EUR").await;

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(tok_a),
        Some(transfer_body(&acc_a, book_b, &acc_b, "2026-03-10", "25.00")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prevod: {resp}");
    let tx_from = resp["tx_id_from"].as_str().expect("tx_id_from").to_string();
    let tx_to = resp["tx_id_to"].as_str().expect("tx_id_to").to_string();
    let live_a = checksum(&shared, book_a);

    // backup + obnova do celej novej úložne (vzor `wi90_fx_…` testu)
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/backup"),
        Some(tok_a),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "backup: {body}");
    let archive_id = body["archive_id"].as_str().unwrap().to_string();
    let (status, bytes) = call_raw(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_a}/backup/{archive_id}"),
        Some(tok_a),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "archív: {status}");
    let archive_hex = hex_of(&bytes);

    let (shared_new, _dir_new) = disk_store("wi443-restore-new");
    let app_new = router_with(shared_new.clone());
    let seed = seed_for("wi443-zachrana");
    let (_z, tok_z) = make_session(&shared_new, "wi443-zachrana", &[&seed]);
    let (status, body) = call(
        &app_new,
        Method::POST,
        "/m/finance/books/restore",
        Some(&tok_z),
        Some(json!({"archive_hex": archive_hex, "name": "A-wi443-restore"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "restore: {body}");
    assert_eq!(
        body["checksum"].as_str().unwrap(),
        live_a,
        "súčet obnovenej knihy = Live A (fantómový riadok by súčet knihy B \
         nezmenil, ale nohu bez účtu by rebuild B nikdy nevyprodukoval)"
    );
    let new_book = body["book"]["book_id"].as_str().unwrap().to_string();

    // Práve **jeden** väzbový riadok: noha A pod remapovaným id knihy.
    // Riadok cieľovej nohy pod `to_book_id` by bol fantóm — účet B v tejto
    // DB nie je, noha sa nepísala, preto sa nepíše ani jej väzba.
    let rows = link_rows(&shared_new);
    assert_eq!(rows.len(), 1, "obnovená kniha má práve jeden väzbový riadok: {rows:?}");
    let (bk, tx, link, other, trashed) = &rows[0];
    assert_eq!(bk, &new_book, "riadok stojí pod obnoveneou knihou");
    assert_eq!(tx, &tx_from, "je to riadok zdrojovej nohy");
    assert_eq!(other, &tx_to, "partner ukazuje na cieľovú nohu");
    assert_eq!(
        link,
        &transfer_link::link_id(&new_book, &tx_from, &tx_to),
        "identita je derivovaná zo knihy, pod ktorou riadok stojí — po \
         remape je to nová kniha (archív je iná kniha, nie tá istá)"
    );
    assert_eq!(trashed, &None, "obnova z archívu nie je kôš");
}

// ---------------------------------------------------------------------------
// 12) **WI 470:** kôš/obnova cross-book páru = JEDNA operácia cez dve knihy
//     (rozhodnutie riaditeľa, voľba A). Brána vyžaduje `txn_delete` v oboch
//     knihách; chýbajúce právo v B zamietne celú operáciu **existujúcim**
//     kódom brány (D-126/D-127) a nezapisuje sa nič.
// ---------------------------------------------------------------------------

/// **Podmienka 1 karty:** používateľ s právom `txn_delete` **len v knihe A**
/// nesmie cross-book pár zmazať — brána partnerovej nohy (`gate_op` na op
/// s `book_id = B`, `accounts::gate`) kontroluje rolu v oboch knihách tou
/// istou maticou ako WS (D-37) a celá operácia padá existujúcim kódom
/// `not_member` (403). Dôkaz **absencie zápisu**: ani jeden kanál narástol,
/// žiadna noha nie je v koši, väzby žijú.
#[tokio::test]
async fn wi470_kos_cross_book_paru_bez_prava_v_knihe_b_zamietnuty_nic_neni_zapisane() {
    let shared = store();
    let app = router_with(shared.clone());
    // A: owner „owner-A-wi470perm“. B: owner „owner-B-wi470perm“.
    let a = book(&app, &shared, "A-wi470perm").await;
    let b = book(&app, &shared, "B-wi470perm").await;
    let (book_a, ch_a, _oa, tok_a, _sa) = &a;
    let (book_b, ch_b, _ob, tok_b, _sb) = &b;
    let acc_a = account(&app, book_a, tok_a, "Účet A", "EUR").await;
    let acc_b = account(&app, book_b, tok_b, "Účet B", "EUR").await;

    // Prevod vytvorí **owner B** (v A je Člen — zapisuje, v B owner):
    // pár existuje, kým má A-owner v B len **Čitateľa**.
    add_member(&app, book_a, tok_a, "owner-B-wi470perm", "member").await;
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(tok_b),
        Some(transfer_body(&acc_a, book_b, &acc_b, "2026-03-10", "25.00")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prevod: {resp}");
    let tx_from = resp["tx_id_from"].as_str().expect("tx_id_from").to_string();
    let tx_to = resp["tx_id_to"].as_str().expect("tx_id_to").to_string();

    // A-owner je v A owner (môže mazať), v B **Čitateľ** (nesmie):
    // práve tá kombinácia, ktorú podmienka 1 zakazuje.
    add_member(&app, book_b, tok_b, "owner-A-wi470perm", "viewer").await;

    let la = log_len(&shared, ch_a);
    let lb = log_len(&shared, ch_b);
    let (status, resp) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_a}/transactions/{tx_from}"),
        Some(tok_a),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "403: {resp}");
    assert_eq!(resp["code"], json!("not_member"), "kód: {resp}");
    // existujúca veta brány pre knihu B (nie nový kód, D-126):
    assert!(
        resp["error"]
            .as_str()
            .unwrap_or_default()
            .contains("transakcie zapisuje len Vlastnik/Spravca/Uctovnik/Clen"),
        "text brány: {resp}"
    );

    // **Dôkaz absencie zápisu:** ani jeden kanál narástol (transakcia
    // rolovala oba appendy), žiadna noha nie je v koši, väzby žijú.
    assert_eq!(log_len(&shared, ch_a), la, "kanál A nezmenený");
    assert_eq!(log_len(&shared, ch_b), lb, "kanál B nezmenený");
    assert_eq!(leg_trashed(&shared, book_a, &tx_from), None, "noha A živá");
    assert_eq!(leg_trashed(&shared, book_b, &tx_to), None, "noha B živá");
    let rows = link_rows(&shared);
    assert_eq!(rows.len(), 2, "pár má dve väzby: {rows:?}");
    assert!(
        rows.iter().all(|r| r.4.is_none()),
        "väzby žijú — odmietnutie nenapísalo ani väzbovú polovicu: {rows:?}"
    );
}

/// **Podmienka 2 karty (reverzný smer):** bez práva v B padá aj **obnova**
/// cross-book páru — a nič sa nemení: obe nohy ostávajú v koši, oba
/// väzbové riadky taktiež, logy oboch kanálov narástli len o kôš.
#[tokio::test]
async fn wi470_obnova_cross_book_paru_bez_prava_v_knihe_b_zamietnuta_nic_neni_zapisane() {
    let shared = store();
    let app = router_with(shared.clone());
    let a = book(&app, &shared, "A-wi470repl").await;
    let b = book(&app, &shared, "B-wi470repl").await;
    let (book_a, ch_a, _oa, tok_a, _sa) = &a;
    let (book_b, ch_b, _ob, tok_b, _sb) = &b;
    let acc_a = account(&app, book_a, tok_a, "Účet A", "EUR").await;
    let acc_b = account(&app, book_b, tok_b, "Účet B", "EUR").await;

    // prevod aj kôš urobí owner B (práva v oboch knihách)
    add_member(&app, book_a, tok_a, "owner-B-wi470repl", "member").await;
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(tok_b),
        Some(transfer_body(&acc_a, book_b, &acc_b, "2026-03-10", "25.00")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prevod: {resp}");
    let tx_from = resp["tx_id_from"].as_str().expect("tx_id_from").to_string();
    let tx_to = resp["tx_id_to"].as_str().expect("tx_id_to").to_string();
    let (status, resp) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_a}/transactions/{tx_from}"),
        Some(tok_b),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "kôš páru (owner B): {resp}");
    assert_eq!(leg_trashed(&shared, book_b, &tx_to).as_deref(), Some("2026-03-10"));

    // A-owner: v A owner (dvere otvorené), v B Čitateľ (brána zatvorená)
    add_member(&app, book_b, tok_b, "owner-A-wi470repl", "viewer").await;
    let la = log_len(&shared, ch_a);
    let lb = log_len(&shared, ch_b);
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transactions/{tx_from}/restore"),
        Some(tok_a),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "403: {resp}");
    assert_eq!(resp["code"], json!("not_member"), "kód: {resp}");

    // nič nie je zapisované: nohy ostávajú v koši, väzby tiež, logy stoja
    assert_eq!(log_len(&shared, ch_a), la, "kanál A nezmenený");
    assert_eq!(log_len(&shared, ch_b), lb, "kanál B nezmenený");
    assert_eq!(
        leg_trashed(&shared, book_a, &tx_from).as_deref(),
        Some("2026-03-10"),
        "noha A zostáva v koši — polovičná obnova nie je možná"
    );
    assert_eq!(
        leg_trashed(&shared, book_b, &tx_to).as_deref(),
        Some("2026-03-10"),
        "noha B zostáva v koši"
    );
    let rows = link_rows(&shared);
    assert!(
        rows.iter().all(|r| r.4.is_some()),
        "väzby ostávajú v koši: {rows:?}"
    );
}

/// **Podmienka 3 karty (rozhodnutie #5373 bod 4):** WS pripája jeden záznam
/// na frame (`ws.rs::process_record`) — kôš/obnova cross-book páru potrebuje
/// **dva** záznamy v dvoch kanáloch, preto WS `txn_delete` na cross-book nohe
/// odmieta **existujúcim** kódom `transfer_ws_unsupported` (WI 90), nie
/// tichým jednonohým zápisom. Pôvodný predikát (`has_same_book_pair_leg`)
/// cross-book netrefil a noha prešla — to bol presne ten jeden zápis,
/// ktorý WI 470 zakazuje; predikát je rozšírený na obe knihy
/// (`has_transfer_pair_leg`). Dôkaz: reject, logy bez prírastku, nohy živé.
#[tokio::test]
async fn wi470_ws_txn_delete_na_cross_book_nohy_odmietnuty_transfer_ws_unsupported() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (a, b) = two_books(&app, &shared, "wi470-wskos").await;
    let (book_a, ch_a, owner_a, tok_a, seed_a) = &a;
    let (book_b, ch_b, _ob, tok_b, _sb) = &b;
    let acc_a = account(&app, book_a, tok_a, "Účet A", "EUR").await;
    let acc_b = account(&app, book_b, tok_b, "Účet B", "EUR").await;

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(tok_a),
        Some(transfer_body(&acc_a, book_b, &acc_b, "2026-03-10", "25.00")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prevod: {resp}");
    let tx_from = resp["tx_id_from"].as_str().expect("tx_id_from").to_string();
    let tx_to = resp["tx_id_to"].as_str().expect("tx_id_to").to_string();

    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(owner_a);
    let la = log_len(&shared, ch_a);
    let lb = log_len(&shared, ch_b);

    // 1) kôš cross-book nohy cez WS → odmietnutý existujúcim kódom
    rejected(
        &mut ws,
        seed_a,
        *ch_a,
        &op_value(
            &uuid(0x71),
            "txn_delete",
            book_a,
            &by,
            now() as i64,
            json!({"tx_id": tx_from}),
        ),
        "transfer_ws_unsupported",
    )
    .await;
    // fantóm sa neotvoril: žiadny append v žiadnom kanáli, obe nohy živé
    assert_eq!(log_len(&shared, ch_a), la, "kanál A bez prírastku (D-37)");
    assert_eq!(log_len(&shared, ch_b), lb, "kanál B bez prírastku (D-37)");
    assert_eq!(leg_trashed(&shared, book_a, &tx_from), None, "noha A živá");
    assert_eq!(leg_trashed(&shared, book_b, &tx_to), None, "noha B živá");

    // 2) **reverzný smer:** kôš urobený RESTom a WS `restore` na jednej nohe
    //    (predikát bez filtra na `trashed_on`) — polovičná obnova je ten
    //    istý fantóm, preto padá rovnakým kódom.
    let (status, resp) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_a}/transactions/{tx_from}"),
        Some(tok_a),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "kôš páru RESTom: {resp}");
    let la = log_len(&shared, ch_a);
    let lb = log_len(&shared, ch_b);
    rejected(
        &mut ws,
        seed_a,
        *ch_a,
        &op_value(
            &uuid(0x72),
            "txn_delete",
            book_a,
            &by,
            now() as i64,
            json!({"tx_id": tx_from, "trashed_on": null}),
        ),
        "transfer_ws_unsupported",
    )
    .await;
    assert_eq!(log_len(&shared, ch_a), la, "kanál A bez prírastku (D-37)");
    assert_eq!(log_len(&shared, ch_b), lb, "kanál B bez prírastku (D-37)");
    assert_eq!(
        leg_trashed(&shared, book_a, &tx_from).as_deref(),
        Some("2026-03-10"),
        "noha A zostáva v koši — WS restore neprešiel"
    );
    assert_eq!(
        leg_trashed(&shared, book_b, &tx_to).as_deref(),
        Some("2026-03-10"),
        "noha B zostáva v koši"
    );
}

// ---------------------------------------------------------------------------
// 13) **WI 478:** dve cesty okolo cross-book koša, ktoré nikto netestoval.
//     `submit_pair_delete` má dve vetvy a obe vedú k inému koncu: single-leg
//     (archív, WI 443) ide existujúcim `submit` s **jedným** appendom,
//     cross-book pár ide dvoma appendmi v dvoch kanáloch. Medzi nimi leží
//     rejecia `book_not_found`, ktorá dosiaľ nemala test.
// ---------------------------------------------------------------------------

/// Single-leg vetva je zámerná (archív knihy, WI 443) a bez tohto testu by ju
/// párová logika z WI 470 mohla ticho prehltnúť — kôš aj obnova preto sadajú
/// **len** na jedinú nohu, ktorá v tejto DB skutočne stojí.
///
/// Nadväzuje presne tam, kde `wi443_archiv_knihy_a_nepise_fantomovu_vazbu_
/// cielovej_nohy` končí (po obnove sa kôš už neskúšal — to bola medzera N1):
/// tá istá obnovená kniha, ten istý helper, ale **po** koši a obnove.
#[tokio::test]
async fn wi478_single_leg_kos_a_obnova_archivoveho_prevodu_len_na_jednej_nohy() {
    // osivo preberá wi443 archív: prevod A→B, backup A, obnova do celej novej
    // úložne — v nej stojí jediná noha a práve jeden väzbový riadok.
    let (shared, _dir_src) = disk_store("wi478-single-leg");
    let app = router_with(shared.clone());
    let (a, b) = two_books(&app, &shared, "wi478-single-leg").await;
    let (book_a, _ch_a, _oa, tok_a, _sa) = &a;
    let (book_b, _ch_b, _ob, tok_b, _sb) = &b;
    let acc_a = account(&app, book_a, tok_a, "Účet A", "EUR").await;
    let acc_b = account(&app, book_b, tok_b, "Účet B", "EUR").await;

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(tok_a),
        Some(transfer_body(&acc_a, book_b, &acc_b, "2026-03-10", "25.00")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prevod: {resp}");
    let tx_from = resp["tx_id_from"].as_str().expect("tx_id_from").to_string();
    let tx_to = resp["tx_id_to"].as_str().expect("tx_id_to").to_string();

    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/backup"),
        Some(tok_a),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "backup: {body}");
    let archive_id = body["archive_id"].as_str().unwrap().to_string();
    let (status, bytes) = call_raw(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_a}/backup/{archive_id}"),
        Some(tok_a),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "archív: {status}");
    let archive_hex = hex_of(&bytes);

    let (shared_new, dir_new) = disk_store("wi478-single-leg-new");
    let app_new = router_with(shared_new.clone());
    let seed = seed_for("wi478-zachrana");
    let (z_id, tok_z) = make_session(&shared_new, "wi478-zachrana", &[&seed]);
    let (status, body) = call(
        &app_new,
        Method::POST,
        "/m/finance/books/restore",
        Some(&tok_z),
        Some(json!({"archive_hex": archive_hex, "name": "A-wi478-single-leg"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "restore: {body}");
    let new_book = body["book"]["book_id"].as_str().unwrap().to_string();
    let ch_new = hex32(body["channel"].as_str().expect("kanál obnovenej knihy"));

    // **Prečo priamy zápis do projekcie:** členstvo obnovenej knihy prichádza
    // z logu a patrí účtu pôvodného ownera — účet, ktorý obnovu spustil, v ňom
    // nie je. Je to dokumentované obmedzenie obnovy do novej úložne
    // (`finance_f18p_restore_rebuild.rs`: „pôvodní členovia si musia znova
    // attestovať zariadenie, aby sa prihlásili“). Bez tohto kroku by REST
    // dvere agregátov odpovedali 404 `book_not_found` a test by sa k agregátom
    // nedostal. Test preto presunie člena z logu na obnovujúci účet — agregáty
    // sa potom čítajú tou istou REST dverou ako pri WI 470 páre.
    {
        let conn = rusqlite::Connection::open(dir_new.join("myhsn.db")).expect("DB súbor");
        let n = conn
            .execute(
                "UPDATE fin_member SET public_key_hex = ?1 WHERE book_id = ?2",
                rusqlite::params![to_hex(&z_id), new_book.as_str()],
            )
            .expect("presun členstva obnovenej knihy");
        assert_eq!(n, 1, "obnovená kniha má v logu ownera z archívu");
    }

    // **Stav, v ktorom wi443 test končil a ďalej už necochoval:** jeden
    // väzbový riadok, jedna noha, partnerova noha `tx_to` tu nestojí.
    let rows_ziva = link_rows(&shared_new);
    assert_eq!(rows_ziva.len(), 1, "single-leg: práve jeden väzbový riadok: {rows_ziva:?}");
    assert_eq!(rows_ziva[0].1, tx_from, "riadok je noha zdrojovej strany");
    assert_eq!(
        rows_ziva[0].3, tx_to,
        "partner ukazuje na cieľovú nohu — tej ale v tejto DB nič neodpovedá"
    );
    assert_eq!(leg_count(&shared_new, &new_book), 1, "v obnovenej knihe stojí jediná noha");

    // snímka agregátov pred košom — tie isté dvere, čo ich merajú pri páre
    let totals_pred = totals(&app_new, &new_book, &tok_z, "2026-03").await;
    let reg_pred = register_ids(&app_new, &new_book, &tok_z).await;
    assert!(reg_pred.contains(&tx_from), "noha je pred košom v registri: {reg_pred:?}");
    let ln = log_len(&shared_new, &ch_new);

    // **kôš:** sadá len na nohu a je to **jeden** append — single-leg vetva
    // nevedie do `submit_pair_delete`, ale existujúcim `submit`.
    let (status, resp) = call(
        &app_new,
        Method::DELETE,
        &format!("/m/finance/books/{new_book}/transactions/{tx_from}"),
        Some(&tok_z),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "kôš single-leg nohy: {resp}");
    assert_eq!(
        log_len(&shared_new, &ch_new),
        ln + 1,
        "single-leg je jedna operácia s jedným záznamom, nie pár dvoch"
    );
    assert_eq!(
        leg_trashed(&shared_new, &new_book, &tx_from).as_deref(),
        Some("2026-03-10"),
        "kôš sadol na nohu"
    );
    // **hlavná asercia karty:** žiadna druhá noha sa v koši neobjavila,
    // pretože žiadna nie je — sčítanie cez celú DB to chytí.
    assert_eq!(
        trashed_leg_count(&shared_new),
        1,
        "v koši je práve jedna noha; párová logika si nesmie domyslieť partnera"
    );
    let rows_kos = link_rows(&shared_new);
    assert_eq!(rows_kos.len(), 1, "kôš nedopísal druhý väzbový riadok: {rows_kos:?}");
    assert_eq!(rows_kos[0].4.as_deref(), Some("2026-03-10"), "väzbový riadok v koši");
    assert!(
        !register_ids(&app_new, &new_book, &tok_z).await.contains(&tx_from),
        "trashed noha je z registra von (D-09)"
    );

    // **obnova:** vráti nohu a agregáty tej istej knihy sa rovnajú snímke
    // pred košom — single-leg kôš/obnova je reverzibilná, nie polovičná.
    let (status, resp) = call(
        &app_new,
        Method::POST,
        &format!("/m/finance/books/{new_book}/transactions/{tx_from}/restore"),
        Some(&tok_z),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "návrat z koša: {resp}");
    assert_eq!(log_len(&shared_new, &ch_new), ln + 2, "obnova = druhý single-leg záznam");
    assert_eq!(leg_trashed(&shared_new, &new_book, &tx_from), None, "noha živá");
    assert_eq!(trashed_leg_count(&shared_new), 0, "po obnove nie je v koši nič");
    let rows_zive = link_rows(&shared_new);
    assert_eq!(
        rows_zive, rows_ziva,
        "obnova vrátila ten istý single-leg riadok — bez nového viazania a bez druhého"
    );
    assert_eq!(
        totals(&app_new, &new_book, &tok_z, "2026-03").await,
        totals_pred,
        "totals po obnove = snímka pred košom"
    );
    assert_eq!(
        register_ids(&app_new, &new_book, &tok_z).await,
        reg_pred,
        "register po obnove = snímka pred košom"
    );

    // D-35: log (prevod + kôš + obnova) dá po rebuildu ten istý single-leg stav.
    rebuild(&shared_new, &new_book);
    assert_eq!(link_rows(&shared_new), rows_zive, "rebuild = živá projekcia po koši a obnove");
    assert_eq!(leg_trashed(&shared_new, &new_book, &tx_from), None, "rebuild: noha živá");
    assert_eq!(trashed_leg_count(&shared_new), 0, "rebuild: nič v koši");
}

/// **Chýbajúca partnerova noha:** väzbový pár aj partnerov `fin_transaction`
/// riadok stoja, ale **kniha partnerovej nohy v tejto úložni nie je** (pre
/// jej id neexistuje ledger kanál `fin:<kniha>` ani riadok v `fin_book`) —
/// `submit_pair_delete` nesmie do kanála, ktorý nie je, appendnúť ani nohu
/// prvej knihy: odpoveď je 404 s kódom `book_not_found` na drôte (D-127) a v
/// oboch kanáloch je počet záznamov presne taký, aký bol pred pokusom.
#[tokio::test]
async fn wi478_kos_s_chybajucou_partnerovou_knihou_je_404_book_not_found_a_nic_neni_zapisane() {
    let (shared, dir) = disk_store("wi478-orphan-partner");
    let app = router_with(shared.clone());
    let (a, b) = two_books(&app, &shared, "wi478-orphan").await;
    let (book_a, ch_a, _oa, tok_a, _sa) = &a;
    let (book_b, ch_b, _ob, tok_b, _sb) = &b;
    let acc_a = account(&app, book_a, tok_a, "Účet A", "EUR").await;
    let acc_b = account(&app, book_b, tok_b, "Účet B", "EUR").await;

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(tok_a),
        Some(transfer_body(&acc_a, book_b, &acc_b, "2026-03-10", "25.00")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prevod: {resp}");
    let tx_from = resp["tx_id_from"].as_str().expect("tx_id_from").to_string();
    let tx_to = resp["tx_id_to"].as_str().expect("tx_id_to").to_string();
    let la = log_len(&shared, ch_a);
    let lb = log_len(&shared, ch_b);

    // **Stav, pred ktorým sa brána chráni:** produkcia sama knihu nemaže
    // (`DELETE /m/finance/books/{b}` neexistuje) — medzistav vzniká mimo ňu:
    // DB, v ktorej projekcia partnerovej nohy prežila, ale jej kniha už v
    // tejto úložni nie je (ledger kanál `fin:<kniha>` ani riadok v `fin_book`
    // pre ňu nik nevytvoril). Test ju zostavuje priamo v projekcii, rovnakým
    // vzorom ako `wi443_backfill_…` (priamy zápis do `fin_transfer_link`).
    let ghost_book = uuid(0x8f);
    {
        let conn = rusqlite::Connection::open(dir.join("myhsn.db")).expect("DB súbor");
        let moved_tx = conn
            .execute(
                "UPDATE fin_transaction SET book_id = ?1 WHERE book_id = ?2 AND tx_id = ?3",
                rusqlite::params![ghost_book.as_str(), book_b.as_str(), tx_to.as_str()],
            )
            .expect("presun projekcie cieľovej nohy");
        let moved_link = conn
            .execute(
                "UPDATE fin_transfer_link SET book_id = ?1 WHERE book_id = ?2 AND tx_id = ?3",
                rusqlite::params![ghost_book.as_str(), book_b.as_str(), tx_to.as_str()],
            )
            .expect("presun väzbového riadka cieľovej nohy");
        assert_eq!((moved_tx, moved_link), (1, 1), "cieľová noha má projekciu aj väzbu");
    }
    // prieskum, že test meria ten pravý stav: väzbový pár aj partnerova noha
    // stoja, ich kniha už nie
    let rows_pred = link_rows(&shared);
    assert_eq!(rows_pred.len(), 2, "väzbový pár zostal stáť: {rows_pred:?}");
    assert_eq!(leg_trashed(&shared, &ghost_book, &tx_to), None, "partnerova noha žije");
    assert_eq!(leg_count(&shared, &ghost_book), 1, "jej projekcia tiež");
    assert_eq!(leg_count(&shared, book_b), 0, "kniha B už partnerovu nohu nemá");

    let (status, resp) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_a}/transactions/{tx_from}"),
        Some(tok_a),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "404: {resp}");
    // **D-127: strojový kód je na drôte, nie len v texte.**
    assert_eq!(resp["code"], json!("book_not_found"), "kód obálky: {resp}");
    // existujúca veta (D-126: nový kód sa nepridáva) menuje partnerovu nohu,
    // nie cieľovú knihu — inak by test nepoznal, ktorá kontrola padla
    assert!(
        resp["error"]
            .as_str()
            .unwrap_or_default()
            .contains("kniha partnerovej nohy neexistuje"),
        "veta uzla: {resp}"
    );

    // **Dôkaz absencie zápisu:** append aj aplikácia rolovali — v kanáli
    // živej knihy aj v kanáli knihy, kam noha mieri, je počet záznamov
    // rovnaký ako pred pokusom a do koša nesadlo nič.
    assert_eq!(log_len(&shared, ch_a), la, "kanál A nezmenený");
    assert_eq!(log_len(&shared, ch_b), lb, "kanál B nezmenený");
    assert_eq!(trashed_leg_count(&shared), 0, "do koša nesadlo nič");
    assert_eq!(leg_trashed(&shared, book_a, &tx_from), None, "noha A živá");
    assert_eq!(link_rows(&shared), rows_pred, "väzby ostávajú živé");
}

// ---------------------------------------------------------------------------
// 14) **WI 481:** kôš už košovanej transakcie je v bráne kódovaný
//     (`accounts::gate`, `txn_update | txn_delete`), ale dosiaľ ho nik netestoval.
//     Cenzus `git grep txn_not_found origin/main -- crates/node/tests` ukázal len
//     neexistujúcu transakciu (`finance_f18d_rest.rs`) a reconcile
//     (`finance_f18i_reconcile.rs`) — duplicitný kôš neriešil nič. Vznikol preto,
//     že FE MR 129!274 volá druhý `DELETE` na nohe, ktorú prvý párový kôš (WI 470)
//     už zmazal, a FE fake bránu pri koši nemá — na uzle je to 404, nie ack.
//     Opačný smer (obnova živej nohy, `not_trashed`) meral na drôte tiež nik.
//     Kódy `txn_not_found` (404, `rest_accounts.rs:864`) aj `not_trashed`
//     (409, `rest_accounts.rs:1013`) už existujú — D-126: nový kód sa nepridáva.
// ---------------------------------------------------------------------------

/// **(a) druhý kôš tej istej nohy:** prvý `DELETE` sadne na pár (WI 470, 200),
/// druhý `DELETE` tej istej nohy musí padnúť na 404 s kódom `txn_not_found`
/// **na drôte** (D-127: klient rozlišuje kód, nie text) a vetou, ktorá hovorí
/// „obnov ju a až potom men“ — nie druhá kôšová operácia. Dôkaz absencie
/// zápisu: ani jeden kanál nepridal záznam, v koši sú stále práve dve nohy.
#[tokio::test]
async fn wi481_druhy_kos_zivej_nohy_je_404_txn_not_found_a_nic_neni_zapisane() {
    let shared = store();
    let app = router_with(shared.clone());
    let (a, b) = two_books(&app, &shared, "wi481-druhy-kos").await;
    let (book_a, ch_a, _oa, tok_a, _sa) = &a;
    let (book_b, ch_b, _ob, tok_b, _sb) = &b;
    let acc_a = account(&app, book_a, tok_a, "Účet A", "EUR").await;
    let acc_b = account(&app, book_b, tok_b, "Účet B", "EUR").await;

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(tok_a),
        Some(transfer_body(&acc_a, book_b, &acc_b, "2026-03-10", "25.00")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prevod: {resp}");
    let tx_from = resp["tx_id_from"].as_str().expect("tx_id_from").to_string();
    let la = log_len(&shared, ch_a);
    let lb = log_len(&shared, ch_b);

    // **prvý kôš:** 200 a sadá na obe nohy (WI 470) — presne ten stav, v ktorom
    // je noha už košovaná a druhý `DELETE` nedáva zmysel.
    let (status, resp) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_a}/transactions/{tx_from}"),
        Some(tok_a),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "prvý kôš: {resp}");
    assert_eq!(log_len(&shared, ch_a), la + 1, "kanál A +1 záznam");
    assert_eq!(log_len(&shared, ch_b), lb + 1, "kanál B +1 záznam");
    assert_eq!(trashed_leg_count(&shared), 2, "kôš páru = obe nohy v koši");

    // **druhý `DELETE` tej istej nohy** — brána (`accounts.rs`, vetva
    // `else if trashed.is_some()`): 404, nie ďalší kôš.
    let (status, resp) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_a}/transactions/{tx_from}"),
        Some(tok_a),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "druhý kôš: {resp}");
    // **D-127: strojový kód je na drôte, nie len v texte.**
    assert_eq!(resp["code"], json!("txn_not_found"), "kód obálky: {resp}");
    // existujúca veta (D-126: nový kód sa nepridáva) menuje obnovu, nie
    // neexistenciu — inak by test nepoznal, ktorá z dvoch vetiev `txn_not_found`
    // padla (neexistujúca transakcia má inú vetu).
    assert!(
        resp["error"]
            .as_str()
            .unwrap_or_default()
            .contains("obnov ju a až potom men"),
        "veta uzla: {resp}"
    );

    // **Dôkaz absencie zápisu:** brána zamietla pred append aplikáciou —
    // v oboch kanáloch je počet záznamov presne taký, aký bol po prvom koši.
    assert_eq!(log_len(&shared, ch_a), la + 1, "kanál A: druhý kôš nepridal záznam");
    assert_eq!(log_len(&shared, ch_b), lb + 1, "kanál B: druhý kôš nepridal záznam");
    assert_eq!(trashed_leg_count(&shared), 2, "v koši stále práve dve nohy, nie tri");
}

/// **(b) opačný smer, aby stráž nemerala len polovicu:** `restore` na **živú**
/// nohu (pole `trashed_on: null`, noha mimo koša) je odmietnutý existujúcim
/// kódom `not_trashed` (409, `rest_accounts.rs:1013`) — nie tichá operácia,
/// ktorá by živej nohe dvihla verziu. Dôkaz absencie zápisu: logy oboch
/// kanálov nezmenené, nič nie je v koši, väzby žijú.
#[tokio::test]
async fn wi481_obnova_zivej_nohy_je_409_not_trashed_a_nic_neni_zapisane() {
    let shared = store();
    let app = router_with(shared.clone());
    let (a, b) = two_books(&app, &shared, "wi481-not-trashed").await;
    let (book_a, ch_a, _oa, tok_a, _sa) = &a;
    let (book_b, ch_b, _ob, tok_b, _sb) = &b;
    let acc_a = account(&app, book_a, tok_a, "Účet A", "EUR").await;
    let acc_b = account(&app, book_b, tok_b, "Účet B", "EUR").await;

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(tok_a),
        Some(transfer_body(&acc_a, book_b, &acc_b, "2026-03-10", "25.00")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prevod: {resp}");
    let tx_from = resp["tx_id_from"].as_str().expect("tx_id_from").to_string();
    let tx_to = resp["tx_id_to"].as_str().expect("tx_id_to").to_string();
    let la = log_len(&shared, ch_a);
    let lb = log_len(&shared, ch_b);
    let rows_zive = link_rows(&shared);
    assert_eq!(leg_trashed(&shared, book_a, &tx_from), None, "noha A živá");

    // **obnova živej nohy** — brána (`accounts.rs`, vetva `if trashed.is_none()`
    // v `restore`): 409 s kódom `not_trashed`.
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transactions/{tx_from}/restore"),
        Some(tok_a),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "obnova živej nohy: {resp}");
    assert_eq!(resp["code"], json!("not_trashed"), "kód obálky (D-127): {resp}");
    assert!(
        resp["error"]
            .as_str()
            .unwrap_or_default()
            .contains("nie je v koši"),
        "veta uzla: {resp}"
    );

    // **Dôkaz absencie zápisu:** append bol zrolovaný — logy oboch kanálov
    // majú toľko záznamov ako pred pokusom a projekcia je nedotknutá.
    assert_eq!(log_len(&shared, ch_a), la, "kanál A nezmenený");
    assert_eq!(log_len(&shared, ch_b), lb, "kanál B nezmenený");
    assert_eq!(trashed_leg_count(&shared), 0, "do koša nesadlo nič");
    assert_eq!(leg_trashed(&shared, book_a, &tx_from), None, "noha A stále živá");
    assert_eq!(leg_trashed(&shared, book_b, &tx_to), None, "noha B stále živá");
    assert_eq!(link_rows(&shared), rows_zive, "väzby ostávajú živé");
}

/// **(c) druhý kôš partnerovej nohy — presne tá vetva, ktorú FE test mylne
/// považuje za platnú:** FE MR 129!274 volá druhý `DELETE` na nohe, ktorú prvý
/// párový kôš už zmazal, a jeho fake brána mu vráti single-leg ack — na uzle je
/// to **404 `txn_not_found`**, nie ack. Prvý kôš sadol na obe nohy (WI 470);
/// partnerova noha je už v koši, takže handler ju nevzie do párovej cesty
/// (`delete_txn`: pár len ak partner **žije`) a single-leg `submit` narazí na
/// bránu. Dôkaz absencie zápisu: počty záznamov oboch kanálov sedí na +1
/// z prvého koša, väzbové riadky ostávajú v koši bez zmeny.
#[tokio::test]
async fn wi481_druhy_kos_partnerovej_nohy_je_404_txn_not_found_nie_single_leg_ack() {
    let shared = store();
    let app = router_with(shared.clone());
    let (a, b) = two_books(&app, &shared, "wi481-partner-kos").await;
    let (book_a, ch_a, _oa, tok_a, _sa) = &a;
    let (book_b, ch_b, _ob, tok_b, _sb) = &b;
    let acc_a = account(&app, book_a, tok_a, "Účet A", "EUR").await;
    let acc_b = account(&app, book_b, tok_b, "Účet B", "EUR").await;

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(tok_a),
        Some(transfer_body(&acc_a, book_b, &acc_b, "2026-03-10", "25.00")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prevod: {resp}");
    let tx_from = resp["tx_id_from"].as_str().expect("tx_id_from").to_string();
    let tx_to = resp["tx_id_to"].as_str().expect("tx_id_to").to_string();
    let la = log_len(&shared, ch_a);
    let lb = log_len(&shared, ch_b);

    // **prvý kôš:** jeden `DELETE` v knihe A, pár sadá na **obe** nohy v dvoch
    // kanáloch (WI 470) — partnerova noha `tx_to` je od tohto okamihu košovaná.
    let (status, resp) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_a}/transactions/{tx_from}"),
        Some(tok_a),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "prvý kôš: {resp}");
    assert_eq!(log_len(&shared, ch_a), la + 1, "kanál A +1 záznam");
    assert_eq!(log_len(&shared, ch_b), lb + 1, "kanál B +1 záznam");
    assert_eq!(
        leg_trashed(&shared, book_b, &tx_to).as_deref(),
        Some("2026-03-10"),
        "partnerova noha je v koši už prvým košom"
    );
    let rows_kos = link_rows(&shared);
    assert_eq!(rows_kos.len(), 2, "väzbové riadky páru: {rows_kos:?}");
    assert!(
        rows_kos.iter().all(|r| r.4.is_some()),
        "oba väzbové riadky v koši: {rows_kos:?}"
    );

    // **druhý `DELETE` partnerovej (už košovanej) nohy:** FE fake by tu odpovedal
    // single-leg ack; uzol musí odpovedať 404 `txn_not_found`.
    let (status, resp) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_b}/transactions/{tx_to}"),
        Some(tok_a),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "druhý kôš partnerovej nohy: {resp}");
    assert_eq!(resp["code"], json!("txn_not_found"), "kód obálky (D-127): {resp}");
    assert!(
        resp["error"]
            .as_str()
            .unwrap_or_default()
            .contains("obnov ju a až potom men"),
        "veta uzla: {resp}"
    );

    // **Dôkaz absencie zápisu (počty záznamov oboch kanálov sedí):** druhý
    // `DELETE` nepridal ani jeden záznam — v A ani v B — a väzbové riadky
    // ostávajú v koši presne v stave po prvom koši.
    assert_eq!(log_len(&shared, ch_a), la + 1, "kanál A: druhý kôš nepridal záznam");
    assert_eq!(log_len(&shared, ch_b), lb + 1, "kanál B: druhý kôš nepridal záznam");
    assert_eq!(trashed_leg_count(&shared), 2, "v koši stále práve dve nohy");
    assert_eq!(link_rows(&shared), rows_kos, "väzby ostávajú v koši bez zmeny");
}
