#![cfg(feature = "module-finance")]
//! **F18d rez 1 (MYHSN-79):** perzistencia rozdelenia (splitu) v uzle —
//! migrácia V6, účetné uzatvorenie, zámok výpisu, `expected_version`,
//! round-trip a ladder V5→V6 na existujúcej databáze.
//!
//! Karta vyžaduje dôkazy asertované **menom chyby/kódu**, nie tvrdenia:
//! - `split_sum_mismatch` — nesúhlasný súčet riadkov je odmietnutý,
//! - `split_row_zero` — nulový riadok je odmietnutý,
//! - záporný riadok **prejde**, pokiaľ celok sedí (doc 1018 §2.4),
//! - `statement_locked` — split na zamknuté dátumy (D-43, deň zámku vrátane)
//!   cez doménovú bránu (WS `fin.op`), nie cez REST,
//! - `expected_version` — optimistická kontrola pri zmene splitu,
//! - **round-trip:** perzistencia → načítanie dá rovnakú hodnotu (i64 minor
//!   units, žiadne zaoblenie; D-68/D-35),
//! - **ladder V5→V6** na databáze s dátami: publikované V1–V5 sa nemenia,
//!   V6 len pridáva tabuľku,
//! - parita uzol ↔ doména: `splits::check_closure` súhlasí s
//!   `finance::validate_split_closure` (dve implementácie, jedno pravidlo).
//!
//! Prečo WS a nie REST: tento rez je perzistencia, REST príde až v ďalšom
//! reze (D-58). WS `fin.op` je produkčná doménová cesta (`pre_append_check`
//! → `gate_op` → brána), takže test prechádza tou istou bránou ako produkcia.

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
use node::modules::finance::splits;
use node::store::Store;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_f18c_accounts.rs`) --------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-f18d-test-media")),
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
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|e| panic!("nie JSON pre {method} {path}: {e}"))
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

// --- WS klient ------------------------------------------------------------

const RECV_TIMEOUT: Duration = Duration::from_secs(10);
type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn spawn_server() -> (SocketAddr, SharedStore) {
    let shared = store();
    let media_rt =
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-f18d-ws-media"));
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

// --- čítanie projekcie ------------------------------------------------------

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, p, |r| r.get(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
}

fn q_i64_vec(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> Vec<i64> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let mut stmt = s
        .read_conn()
        .prepare(sql)
        .unwrap_or_else(|e| panic!("prepare {sql}: {e}"));
    let mut rows = stmt.query(p).unwrap();
    let mut out = Vec::new();
    while let Some(r) = rows.next().unwrap() {
        out.push(r.get::<_, i64>(0).unwrap());
    }
    out
}

fn q_text_vec(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> Vec<String> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let mut stmt = s
        .read_conn()
        .prepare(sql)
        .unwrap_or_else(|e| panic!("prepare {sql}: {e}"));
    let mut rows = stmt.query(p).unwrap();
    let mut out = Vec::new();
    while let Some(r) = rows.next().unwrap() {
        out.push(r.get::<_, String>(0).unwrap());
    }
    out
}

#[allow(clippy::too_many_arguments)]
async fn make_account(
    ws: &mut Ws,
    seed: &[u8; 32],
    ch: ChannelId,
    book_id: &str,
    by: &str,
    n: u8,
    ty: &str,
    name: &str,
) -> String {
    let id = uuid(n);
    ok(
        ws,
        seed,
        ch,
        &op_value(
            &uuid(n.wrapping_add(0x80)),
            "account_create",
            book_id,
            by,
            now() as i64,
            json!({"account_id": id, "name": name, "type": ty, "currency": "EUR"}),
        ),
    )
    .await;
    id
}

/// `txn_create` so splitmi; `rows` sú `[sum_text, split_id_u8]` dvojice.
#[allow(clippy::too_many_arguments)]
async fn txn_create_splits(
    ws: &mut Ws,
    seed: &[u8; 32],
    ch: ChannelId,
    book_id: &str,
    by: &str,
    op_n: u8,
    tx_n: u8,
    acc: &str,
    date: &str,
    amount: &str,
    rows: &[(String, u8)],
) {
    ok(
        ws,
        seed,
        ch,
        &op_value(
            &uuid(op_n),
            "txn_create",
            book_id,
            by,
            now() as i64,
            json!({
                "tx_id": uuid(tx_n),
                "account_id": acc,
                "date": date,
                "amount": amount,
                "splits": rows.iter().map(|(a, n)| json!({"split_id": uuid(*n), "amount": a})).collect::<Vec<_>>(),
            }),
        ),
    )
    .await;
}

// --- ladder a stráž verzií --------------------------------------------------

/// **Ladder V5→V6 na existujúcej databáze s dátami** (karta: migrácia sa
/// nesmie správať ako reštart). Postup simuluje upgrade binárky: stará
/// binárka aplikuje V1–V5, dáta pribudnú, nová binárka aplikuje len V6.
/// Publikované migrácie (V1–V5) sa nesmú meniť — test overí, že dáta
/// zostali **bitovo identické** a V6 len pridala prázdnu tabuľku.
#[test]
fn v6_ladder_na_existujucej_databaze_s_datami() {
    let mut s = Store::open_in_memory().unwrap();
    let migrations = finance::FINANCE.migrations();
    assert_eq!(
        s.apply_module_migrations("finance", 5, &migrations[..5])
            .unwrap(),
        5,
        "stará binárka: ladder V1..V5"
    );
    {
        let conn = s.module_conn();
        conn.execute(
            "INSERT INTO fin_book (book_id, name, template, currency, currency_scale, \
                    fiscal_year_start_day, fiscal_year_start_month, date_format, \
                    category_separator, default_txn_status, trash_retention_days, \
                    created_at, created_by, version) \
             VALUES ('b1','kniha','empty','EUR',2,1,1,'ISO','/','unreconciled',30,1,'aa',1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO fin_account (book_id, account_id, name, type, status, currency, \
                     currency_scale, created_at, created_by, version) \
             VALUES ('b1','a1','účet','cash','open','EUR',2,1,'aa',1)",
            [],
        )
        .unwrap();
        // Dáta pred upgrade: sumy v minor units, vrátane sumy, ktorá by sa
        // floatom nedá uložiť presne (…01 na škále 2).
        conn.execute(
            "INSERT INTO fin_transaction (book_id, tx_id, account_id, date, amount, note, \
                     status, created_at, created_by, version) \
             VALUES ('b1','t1','a1','2026-01-10',-10001,'dane','unreconciled',1,'aa',1)",
            [],
        )
        .unwrap();
    }

    // Nová binárka: ladder až po FIN_SCHEMA_VERSION — aplikuje sa len V6.
    assert_eq!(
        s.apply_module_migrations("finance", finance::FIN_SCHEMA_VERSION, &migrations)
            .unwrap(),
        finance::FIN_SCHEMA_VERSION,
        "upgrade V5→V6 musí dosiahnuť deklarovanú verziu"
    );
    let conn = s.module_conn();
    // Dáta z V3-triedy tabuliek sú nedotknuté.
    assert_eq!(
        conn.query_row(
            "SELECT amount FROM fin_transaction WHERE book_id='b1' AND tx_id='t1'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        -10001,
        "upgrade nesmie siahať na uložené sumy"
    );
    // V6 pridala tabuľku a je prázdna.
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM fin_tx_split", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    // Index z V6 existuje a je unikátny — overíme to až pokusom: dva riadky
    // s rovnakým seq nesmú koexistovať (stráž deterministického poradia).
    conn.execute(
        "INSERT INTO fin_tx_split (book_id, tx_id, split_id, seq, amount) VALUES ('b1','t1','s1',1,-6000)",
        [],
    )
    .unwrap();
    assert!(
        conn.execute(
            "INSERT INTO fin_tx_split (book_id, tx_id, split_id, seq, amount) VALUES ('b1','t1','s2',1,-4001)",
            [],
        )
        .is_err(),
        "unikátny index (book_id, tx_id, seq) musí odmietnuť kolíziu poradia"
    );
    // STRICT tabuľka: text do INTEGER stĺpca praskne (dedičstvo pravidiel V3/V5).
    assert!(conn
        .execute(
            "INSERT INTO fin_tx_split (book_id, tx_id, split_id, seq, amount) VALUES ('b1','t1','s3',2,'not-int')",
            [],
        )
        .is_err());
}

/// **Ladder stráž:** verzie migrácií sú súvislé 1..=FIN_SCHEMA_VERSION.
/// Práve toto stráže D-62 (poradie verzií = poradie merge): medzera alebo
/// duplicita by znamenala ticho preskočenú migráciu na upgrade.
#[test]
fn ladder_straz_verzie_sedi_so_verziou_modulu() {
    let versions: Vec<i64> = finance::FINANCE.migrations().iter().map(|m| m.version).collect();
    let expected: Vec<i64> = (1..=finance::FIN_SCHEMA_VERSION).collect();
    assert_eq!(
        versions, expected,
        "ladder musí byť súvislý 1..={} (D-62)",
        finance::FIN_SCHEMA_VERSION
    );
}

// --- round-trip a uzatvorenie ------------------------------------------------

/// **Round-trip (D-68/D-35):** sumy prejdú perzistenciou **presne** — i64
/// minor units, žiadne zaoblenie, poradie `seq` deterministické, poznámka
/// a `split_id` identické. Test zámerne používa sumy, ktoré by float
/// pokazil (…01, …35 na škále 2).
#[tokio::test]
async fn split_round_trip_presne_minor_units() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, _tok, seed) = book(&app, &shared, "rt-kniha").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let acc = make_account(&mut ws, &seed, ch, &book_id, &by, 1, "cash", "RT účet").await;

    txn_create_splits(
        &mut ws,
        &seed,
        ch,
        &book_id,
        &by,
        0x10,
        0x11,
        &acc,
        "2026-02-01",
        "-100.01",
        &[
            ("-33.33".to_string(), 0x21),
            ("-33.33".to_string(), 0x22),
            ("-33.35".to_string(), 0x23),
        ],
    )
    .await;

    assert_eq!(
        q_i64(
            &shared,
            "SELECT amount FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
            &[&book_id, &uuid(0x11)]
        ),
        -10_001,
        "suma transakcie v minor units"
    );
    assert_eq!(
        q_i64_vec(
            &shared,
            "SELECT amount FROM fin_tx_split WHERE book_id = ?1 AND tx_id = ?2 ORDER BY seq",
            &[&book_id, &uuid(0x11)]
        ),
        vec![-3_333, -3_333, -3_335],
        "riadky v minor units a v poradí seq — žiadne zaoblenie"
    );
    assert_eq!(
        q_i64_vec(
            &shared,
            "SELECT seq FROM fin_tx_split WHERE book_id = ?1 AND tx_id = ?2 ORDER BY seq",
            &[&book_id, &uuid(0x11)]
        ),
        vec![1, 2, 3],
        "seq je 1-based a deterministické z poradia operácie"
    );
    assert_eq!(
        q_text_vec(
            &shared,
            "SELECT split_id FROM fin_tx_split WHERE book_id = ?1 AND tx_id = ?2 ORDER BY seq",
            &[&book_id, &uuid(0x11)]
        ),
        vec![uuid(0x21), uuid(0x22), uuid(0x23)],
        "split_id prejde round-trip identicky (F18e naň naviaže štítok)"
    );
    // Súčet riadkov = suma transakcie aj v SQL (účetné uzatvorenie platí v DB).
    assert_eq!(
        q_i64(
            &shared,
            "SELECT SUM(amount) FROM fin_tx_split WHERE book_id = ?1 AND tx_id = ?2",
            &[&book_id, &uuid(0x11)]
        ),
        -10_001
    );
}

/// **Odmietnutia asertované kódom** (karta): nesúhlasný súčet, nulový
/// riadok, jeden riadok, kategória XOR split, duplicitný split_id, suma
/// nie text. Žiadna z nich sa nesmie dostať do projekcie.
#[tokio::test]
async fn split_odmietnutia_asertuju_kod() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, _tok, seed) = book(&app, &shared, "odmiet-kniha").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let acc = make_account(&mut ws, &seed, ch, &book_id, &by, 1, "cash", "Odmiet účet").await;

    let bad = |n: u8, data: Value| op_value(&uuid(n), "txn_create", &book_id, &by, now() as i64, data);

    rejected(
        &mut ws,
        &seed,
        ch,
        &bad(
            0x30,
            json!({"tx_id": uuid(0x31), "account_id": acc, "date": "2026-02-01", "amount": "10.00",
             "splits": [{"split_id": uuid(0x41), "amount": "3.33"},
                        {"split_id": uuid(0x42), "amount": "3.33"},
                        {"split_id": uuid(0x43), "amount": "3.33"}]}),
        ),
        "split_sum_mismatch",
    )
    .await;
    rejected(
        &mut ws,
        &seed,
        ch,
        &bad(
            0x32,
            json!({"tx_id": uuid(0x33), "account_id": acc, "date": "2026-02-01", "amount": "10.00",
             "splits": [{"split_id": uuid(0x44), "amount": "10.00"},
                        {"split_id": uuid(0x45), "amount": "0.00"}]}),
        ),
        "split_row_zero",
    )
    .await;
    rejected(
        &mut ws,
        &seed,
        ch,
        &bad(
            0x34,
            json!({"tx_id": uuid(0x35), "account_id": acc, "date": "2026-02-01", "amount": "10.00",
             "splits": [{"split_id": uuid(0x46), "amount": "10.00"}]}),
        ),
        "split_too_few",
    )
    .await;
    rejected(
        &mut ws,
        &seed,
        ch,
        &bad(
            0x36,
            json!({"tx_id": uuid(0x37), "account_id": acc, "date": "2026-02-01", "amount": "10.00",
             "category_id": uuid(0x90),
             "splits": [{"split_id": uuid(0x47), "amount": "5.00"},
                        {"split_id": uuid(0x48), "amount": "5.00"}]}),
        ),
        "category_and_split",
    )
    .await;
    rejected(
        &mut ws,
        &seed,
        ch,
        &bad(
            0x38,
            json!({"tx_id": uuid(0x39), "account_id": acc, "date": "2026-02-01", "amount": "10.00",
             "splits": [{"split_id": uuid(0x49), "amount": "5.00"},
                        {"split_id": uuid(0x49), "amount": "5.00"}]}),
        ),
        "split_id_duplicate",
    )
    .await;
    rejected(
        &mut ws,
        &seed,
        ch,
        &bad(
            0x3a,
            json!({"tx_id": uuid(0x3b), "account_id": acc, "date": "2026-02-01", "amount": "10.00",
             "splits": [{"split_id": uuid(0x4a), "amount": 5.00},
                        {"split_id": uuid(0x4b), "amount": "5.00"}]}),
        ),
        "split.amount musi byt retazec",
    )
    .await;

    // Ani jedna odmietnutá operácia nesmela niečo zapísať.
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1",
            &[&book_id]
        ),
        0,
        "odmietnutá operácia nesmie zanechať transakciu"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_tx_split WHERE book_id = ?1",
            &[&book_id]
        ),
        0,
        "odmietnutá operácia nesmie zanechať riadky splitu"
    );
}

/// **Záporný riadok je povolený** (doc 1018 §2.4): vrátená čiastka vnútri
/// splitu, pokiaľ celok uzatvára súčet.
#[tokio::test]
async fn split_zaporny_riadok_povoleny_ak_sucet_sedi() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, _tok, seed) = book(&app, &shared, "zapor-kniha").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let acc = make_account(&mut ws, &seed, ch, &book_id, &by, 1, "cash", "Zápor účet").await;
    txn_create_splits(
        &mut ws,
        &seed,
        ch,
        &book_id,
        &by,
        0x10,
        0x11,
        &acc,
        "2026-02-01",
        "100.00",
        &[
            ("120.00".to_string(), 0x21),
            ("-20.00".to_string(), 0x22),
        ],
    )
    .await;
    assert_eq!(
        q_i64_vec(
            &shared,
            "SELECT amount FROM fin_tx_split WHERE book_id = ?1 AND tx_id = ?2 ORDER BY seq",
            &[&book_id, &uuid(0x11)]
        ),
        vec![12_000, -2_000]
    );
}

// --- zámok výpisu (D-43/D-56) ------------------------------------------------

/// **Split na zamknuté dátumy → `statement_locked`** cez doménovú bránu
/// (WS), nie REST. Hranica: deň zámku **vrátane** (D-43) — zámok od
/// 2026-03-01 zamkne 2026-03-01 aj všetko pred ním, 2026-03-02 je voľný.
#[tokio::test]
async fn split_na_zamknuty_datum_statement_locked() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, _tok, seed) = book(&app, &shared, "zamok-kniha").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let acc = make_account(&mut ws, &seed, ch, &book_id, &by, 1, "cash", "Zámok účet").await;
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x12),
            "account_update",
            &book_id,
            &by,
            now() as i64,
            json!({"account_id": acc, "lock_from": "2026-03-01"}),
        ),
    )
    .await;

    let split_op = |n: u8, date: &str| {
        op_value(
            &uuid(n),
            "txn_create",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": uuid(n + 1), "account_id": acc, "date": date, "amount": "10.00",
                   "splits": [{"split_id": uuid(n + 0x20), "amount": "6.00"},
                              {"split_id": uuid(n + 0x21), "amount": "4.00"}]}),
        )
    };
    // deň zámku vrátane + deň pred ním = zamknuté
    rejected(&mut ws, &seed, ch, &split_op(0x30, "2026-03-01"), "statement_locked").await;
    rejected(&mut ws, &seed, ch, &split_op(0x32, "2026-02-28"), "statement_locked").await;
    // deň po zámku voľný
    ok(&mut ws, &seed, ch, &split_op(0x34, "2026-03-02")).await;
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_tx_split WHERE book_id = ?1",
            &[&book_id]
        ),
        2,
        "zamknuté dátumy nesmú zanechať riadky"
    );
}

// --- expected_version a zmeny splitu ------------------------------------------

/// **Optimistická kontrola `expected_version`** pri zmene splitu + semantika
/// zmeny: nesúlad verzie → `expected_version`; správna verzia → riadky
/// nahradené a verzia stúpla; zmena sumy bez nových riadkov musí uzavrieť
/// **uložené** riadky (inak `split_sum_mismatch`).
#[tokio::test]
async fn split_expected_version_a_nahradenie_riadkov() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, _tok, seed) = book(&app, &shared, "ver-kniha").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let acc = make_account(&mut ws, &seed, ch, &book_id, &by, 1, "cash", "Ver účet").await;
    txn_create_splits(
        &mut ws,
        &seed,
        ch,
        &book_id,
        &by,
        0x10,
        0x11,
        &acc,
        "2026-02-01",
        "10.00",
        &[("6.00".to_string(), 0x21), ("4.00".to_string(), 0x22)],
    )
    .await;

    let upd = |n: u8, ev: i64, rows: &[&str]| {
        let mut op = op_value(
            &uuid(n),
            "txn_update",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": uuid(0x11),
                   "splits": rows.iter().enumerate().map(|(i, a)| json!({"split_id": uuid(0x60 + i as u8), "amount": a})).collect::<Vec<_>>()}),
        );
        op["expected_version"] = json!(ev);
        op
    };
    // klient videl verziu 5, uložená je 1 → konflikt
    rejected(
        &mut ws,
        &seed,
        ch,
        &upd(0x30, 5, &["7.00", "3.00"]),
        "expected_version",
    )
    .await;
    // správna verzia → nahradenie riadkov
    ok(&mut ws, &seed, ch, &upd(0x31, 1, &["7.00", "3.00"])).await;
    assert_eq!(
        q_i64_vec(
            &shared,
            "SELECT amount FROM fin_tx_split WHERE book_id = ?1 AND tx_id = ?2 ORDER BY seq",
            &[&book_id, &uuid(0x11)]
        ),
        vec![700, 300],
        "riadky musia byť nahradené, nie pripojené"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT version FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
            &[&book_id, &uuid(0x11)]
        ),
        2,
        "zmena splitu je zmena transakcie — verzia stúpa"
    );

    // zmena sumy bez nových riadkov: uložené riadky (7+3) neuzatvára 50.00
    rejected(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x32),
            "txn_update",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": uuid(0x11), "amount": "50.00", "expected_version": 2}),
        ),
        "split_sum_mismatch",
    )
    .await;
    // suma 50.00 s novými riadkami, ktoré uzatvárajú → ok
    let mut op = op_value(
        &uuid(0x33),
        "txn_update",
        &book_id,
        &by,
        now() as i64,
        json!({"tx_id": uuid(0x11), "amount": "50.00",
               "splits": [{"split_id": uuid(0x70), "amount": "30.00"},
                          {"split_id": uuid(0x71), "amount": "20.00"}]}),
    );
    op["expected_version"] = json!(2);
    ok(&mut ws, &seed, ch, &op).await;
    assert_eq!(
        q_i64_vec(
            &shared,
            "SELECT amount FROM fin_tx_split WHERE book_id = ?1 AND tx_id = ?2 ORDER BY seq",
            &[&book_id, &uuid(0x11)]
        ),
        vec![3_000, 2_000]
    );
}

/// **`splits: []` = zrušenie rozdelenia** a **len-split zmena zvýši verziu**
/// (aj bez iných položí — inak by optimistic locking nevidel nový stav).
#[tokio::test]
async fn split_zrusenie_prazdnym_polom_a_verzia_len_split_operacie() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, _tok, seed) = book(&app, &shared, "zrus-kniha").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let acc = make_account(&mut ws, &seed, ch, &book_id, &by, 1, "cash", "Zruš účet").await;
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x10),
            "txn_create",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": uuid(0x11), "account_id": acc, "date": "2026-02-01", "amount": "10.00"}),
        ),
    )
    .await;
    // pridaj split bez iných položí → verzia musí stúpnuť na 2
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x12),
            "txn_update",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": uuid(0x11),
                   "splits": [{"split_id": uuid(0x21), "amount": "6.00"},
                              {"split_id": uuid(0x22), "amount": "4.00"}]}),
        ),
    )
    .await;
    assert_eq!(
        q_i64(
            &shared,
            "SELECT version FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
            &[&book_id, &uuid(0x11)]
        ),
        2,
        "len-split operácia je zmena — verzia nesmie stagnovať"
    );
    // zruš split prázdny poľom → riadky preč, verzia 3
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x13),
            "txn_update",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": uuid(0x11), "splits": []}),
        ),
    )
    .await;
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_tx_split WHERE book_id = ?1 AND tx_id = ?2",
            &[&book_id, &uuid(0x11)]
        ),
        0,
        "splits: [] musí rozdelenie zrušiť"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT version FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
            &[&book_id, &uuid(0x11)]
        ),
        3
    );
}

// --- rebuild, kontrolný súčet, purge -------------------------------------------

/// **Rebuild z logu** vráti ten istý súčet aj so splitmi a feed nie je
/// dekorácia: zmena riadkov **operáciou** musí zmeniť súčet.
#[tokio::test]
async fn rebuild_z_logu_zahrna_splity_a_sucet_reaguje() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, _tok, seed) = book(&app, &shared, "rebuild-kniha").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let acc = make_account(&mut ws, &seed, ch, &book_id, &by, 1, "cash", "Rebuild účet").await;
    txn_create_splits(
        &mut ws,
        &seed,
        ch,
        &book_id,
        &by,
        0x10,
        0x11,
        &acc,
        "2026-02-01",
        "10.00",
        &[("6.00".to_string(), 0x21), ("4.00".to_string(), 0x22)],
    )
    .await;

    let live = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &book_id).unwrap()
    };
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &book_id).unwrap();
    }
    let rebuilt = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &book_id).unwrap()
    };
    assert_eq!(rebuilt, live, "rebuild sa musí rovnať živej projekcii aj so splitmi");
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_tx_split WHERE book_id = ?1",
            &[&book_id]
        ),
        2,
        "po rebuildu musia byť oba riadky"
    );

    // Feed nie je dekorácia: zmena riadkov operáciou musí zmeniť súčet.
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x12),
            "txn_update",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": uuid(0x11),
                   "splits": [{"split_id": uuid(0x21), "amount": "9.00"},
                              {"split_id": uuid(0x22), "amount": "1.00"}]}),
        ),
    )
    .await;
    let po = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &book_id).unwrap()
    };
    assert_ne!(po, live, "súčet musí reagovať na zmenu riadkov splitu");
}

/// **PURGE zmaže aj splity** (D-36): COUNT_SQL zahŕňa `fin_tx_split`,
/// takže purge s nesmazanou tabuľkou by nechal count > 0.
#[tokio::test]
async fn purge_zmaze_aj_splity() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, _tok, seed) = book(&app, &shared, "purge-splity").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let acc = make_account(&mut ws, &seed, ch, &book_id, &by, 1, "cash", "Purge S účet").await;
    txn_create_splits(
        &mut ws,
        &seed,
        ch,
        &book_id,
        &by,
        0x10,
        0x11,
        &acc,
        "2026-02-01",
        "10.00",
        &[("6.00".to_string(), 0x21), ("4.00".to_string(), 0x22)],
    )
    .await;

    let before = q_i64(&shared, finance::COUNT_SQL, &[]);
    assert!(before >= 6, "pred purge musia byť dáta: {before}");
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn().execute_batch(finance::PURGE_SQL).unwrap();
    }
    let after = q_i64(&shared, finance::COUNT_SQL, &[]);
    assert_eq!(after, 0, "purge musí zmazať aj fin_tx_split");
}

/// **Súčet rozlíši rôzne riadky splitu** — dôkaz, že feed `fin_tx_split`
/// nie je dekorácia. Dve knihy s **identickými** radmi vo všetkých feedovaných
/// tabuľkách (rovnaké nastavenia knihy, člen, účet aj transakcia až po
/// `created_at`/`created_by`) sa musia lisiť kontrolným súčtom, ak sa líšia
/// riadky splitu.
///
/// Prečo Store-level a priamy SQL: súčet je funkcia projekcie a test potrebuje
/// dve knihy, ktoré sa líšia **len** riadkami splitu. Cez REST/WS to nejako
/// garantovať — `fin_book.created_at` (tiež vo feede) nastavuje čas vytvorenia
/// a líšiť sa bude vždy. Priame vloženie je tu legitímne: testujeme definíciu
/// súčtu, nie operačný pipeline (ten kryjú iné testy, vrátane rebuildu).
/// Knihy bez `fin_projection_meta` sa počítajú nanovo, cache teda neklame.
#[test]
fn sucet_lisi_riadky_splitu_pri_identickych_transakciach() {
    let mut s = Store::open_in_memory().unwrap();
    let migrations = finance::FINANCE.migrations();
    s.apply_module_migrations("finance", finance::FIN_SCHEMA_VERSION, &migrations)
        .unwrap();
    {
        let conn = s.module_conn();
        let books: [(&str, [(i64, &str); 2]); 2] = [
            ("kniha-A", [(600, "s1"), (400, "s2")]),
            ("kniha-B", [(900, "s1"), (100, "s2")]),
        ];
        for (book, rows) in books {
            conn.execute(
                "INSERT INTO fin_book (book_id, name, template, currency, currency_scale, \
                        fiscal_year_start_day, fiscal_year_start_month, date_format, \
                        category_separator, default_txn_status, trash_retention_days, \
                        created_at, created_by, version) \
                 VALUES (?1,'identicka','empty','EUR',2,1,1,'ISO','/','unreconciled',30,1700000000,'aa',1)",
                [book],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO fin_member (book_id, public_key_hex, role) VALUES (?1,'aa','owner')",
                [book],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO fin_account (book_id, account_id, name, type, status, currency, \
                        currency_scale, created_at, created_by, version) \
                 VALUES (?1,'a1','ucet','cash','open','EUR',2,1700000000,'aa',1)",
                [book],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO fin_transaction (book_id, tx_id, account_id, date, amount, note, \
                        status, created_at, created_by, version) \
                 VALUES (?1,'t1','a1','2026-02-01',1000,'','unreconciled',1700000000,'aa',1)",
                [book],
            )
            .unwrap();
            for (seq, (amount, split_id)) in rows.iter().enumerate() {
                conn.execute(
                    "INSERT INTO fin_tx_split (book_id, tx_id, split_id, seq, amount) \
                     VALUES (?1,'t1',?2,?3,?4)",
                    rusqlite::params![book, split_id, seq as i64 + 1, amount],
                )
                .unwrap();
            }
        }
    }
    let a = finance::book_checksum(s.read_conn(), "kniha-A").unwrap();
    let b = finance::book_checksum(s.read_conn(), "kniha-B").unwrap();
    assert_ne!(
        a, b,
        "identické knihy líšiace sa len riadkami splitu musia mať rôzny súčet \
         (vypnutý feed fin_tx_split by túto mutáciu neprejavil)"
    );
}

// --- parita uzol ↔ doména -------------------------------------------------------

/// Kód uzlovej chyby = prvý token `reason` pred dvojbodkou.
fn node_code(reason: &str) -> String {
    reason.split(':').next().unwrap_or(reason).to_string()
}

/// **Parita uzol ↔ doména:** `splits::check_closure` (uzol, produkčná
/// cesta) a `finance_dom::validate_split_closure` (autoritatívna doména)
/// sa musia rozhodovať identicky — rovnaký výsledok aj rovnaký kód.
/// Dve implementácie jedného pravidla bez tejto stráže sú pozvánka na
/// rozídenie (rovnaký vzor ako `parita_uzol_vs_domena_hranice_a_kos`).
#[test]
fn parita_uzol_vs_domena_split() {
    let cases: Vec<(i64, Vec<i64>)> = vec![
        (10_000, vec![6_000, 4_000]),
        (-10_001, vec![-3_333, -3_333, -3_335]),
        (10_000, vec![12_000, -2_000]),
        (10_000, vec![3_333, 3_333, 3_333]),
        (10_000, vec![10_000, 0]),
        (10_000, vec![10_000]),
        (10_000, vec![]),
        (0, vec![i64::MAX, i64::MAX]),
        (i64::MIN, vec![i64::MIN, 1, -1]),
        (1, vec![i64::MAX, i64::MIN]),
    ];
    for (amount, rows) in cases {
        // WI 332: `check_closure` dostáva škálu a menu len pre klientské
        // znenie sumy v vete; parita pinuje **rozhodnutie a kód**, nie text.
        let node_res = splits::check_closure(amount, &rows, 2, None);
        let dom_res = finance_dom::validate_split_closure(amount, &rows);
        match (node_res, dom_res) {
            (Ok(()), Ok(())) => {}
            (Err(ne), Err(de)) => {
                assert_eq!(
                    node_code(&ne.reason),
                    de.code(),
                    "rozídenie kódov pre amount={amount} rows={rows:?}"
                );
            }
            (node_res, dom_res) => panic!(
                "rozídenie rozhodnutia amount={amount} rows={rows:?}: uzol={node_res:?} doména={dom_res:?}"
            ),
        }
    }
}
