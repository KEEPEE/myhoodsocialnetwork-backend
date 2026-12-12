#![cfg(feature = "module-finance")]
//! **WI 539 (doc 1018 §7):** časovo obmedzený prístup roly Účtovník —
//! `fin_member.valid_until` (epoch ms; `NULL` = natrvalo/legacy), migrácia
//! **V29**, `FIN_SCHEMA_VERSION` 28 → 29. Meraná medzera karty: rola
//! Účtovník existuje v matici, ale prístup sa udeľoval natrvalo — grep
//! `valid_until|time_limited|access_until` v `modules/finance/` = 0 zásahov.
//!
//! **Rozhodnutia riaditeľa (karta + decision #6508):**
//! - miera obmedzenia = **epoch ms (čas, nie deň)**;
//! - podmienka 1: expirácia platí **aj mimo REST** — WS/sync opy člena s
//!   prepadnutým prístupom končia hlasným `access_expired` v rodine
//!   `pre_append_check` (tá istá pascia `neznamy typ`, ktorú riešil WI
//!   349/350/532 — merané tu `wi539_expirovany_clen_ws_access_expired`);
//! - podmienka 2: down path = `ALTER TABLE fin_member DROP COLUMN
//!   valid_until` (SQLite ≥ 3.35); verzia bundled SQLite sa **meria** tu
//!   (`wi539_down_path_*`), `DROP COLUMN` na prázdnej aj naplnenej DB;
//!   fallback rebuild tabuľky nie je potrebný (bundled rusqlite má novšiu
//!   než 3.35) — ak by klesla, test padne hlasno a CI to chyti;
//! - podmienka 3: `FIN_PROJECTION_VERSION` **rozhodnutý testom** — feed
//!   `fin_member` hashuje explicitne len `public_key_hex, role`, takže
//!   `valid_until` do súčtu nevniká → bump 20 → 21 **NIE** je povinný,
//!   20 ostáva. Dôkaz: `wi539_checksum_nezahna_valid_until` (knihy s
//!   rôznym `valid_until` majú identický checksum) + konštantný pin;
//! - podmienka 4: sebapredĺženie zablokované (`wi539_sebapredlzenie_*`),
//!   hranica expirácie presne v čase `valid_until`
//!   (`wi539_semantika_hranice_expiracie`), finbak roundtrip s
//!   `valid_until` (`wi539_finbak_roundtrip_valid_until`);
//! - podmienka 5: kontrakt pre FE 540 len cez bot sync (D-151) —
//!   `contracts/**` tu nie je; test nepíše fixtúry.
//!
//! **Sémantika hranice (D-64, zdokumentované v kóde + tu):** `valid_until`
//! je **exkluzívny koniec** — prístup platí kým `now < valid_until` a
//! **končí presne v čase `valid_until`** (`now >= valid_until` =
//! `access_expired`). Predikát je čistá funkcia `is_access_expired(vu,
//! now_ms)` — doména nevidí hodiny, referenčný čas je parameter kam
//! volania; hodiny čítajú brány (REST `member_of`, WS `pre_append_check`,
//! `gate_op`).
//!
//! **Kto udeľuje/predlžuje:** existujúca rolová brána `member_add`
//! (REST `require_manager`, WS `require_role`) už vyžaduje owner/manager —
//! sebapredĺženie člena (member/reader/účtovník) odmietne tou istou bránou
//! (`not_manager`), test explicitne. Predĺženie = `member_add` znova s
//! novým `valid_until` (upsert roly; rolu mení len explicitný kľúč `role`,
//! inak by chýbajúca rola normalizácia na `reader` ticho znížila rolu).
//! Odobratie = `member_remove` alebo `valid_until` do minulosti.
//!
//! **Legacy/spätná kompatibilita:** staré opy bez poľa `valid_until` →
//! `NULL` = natrvalo; rebuild/wipe list a `PURGE_SQL`/`COUNT_SQL` pokrývajú
//! `fin_member` už pred touto kartou (brána WI 295), nový stĺpec cez ne
//! prechádza automaticky — parity testy tu.
//!
//! `OP_TYPES` ostáva na 62 — `valid_until` je **voliteľné pole v
//! existujúcom op-e** `member_add`, žiadny nový typ (D-126: piny počtu sa
//! nemenia).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use futures::{SinkExt, StreamExt};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::modules::Module as _;
use myhsn_core::record::{from_hex, to_hex, Envelope, NodeStamp, Payload, RecordHash};
use myhsn_core::seq::ChannelId;
use myhsn_core::wire::{
    self, Ack, Header, Hello, HelloWatermark, MsgType, REJECT_RECORD, WIRE_VERSION,
};
use node::api::SharedStore;
use node::modules::finance;
use node::store::Store;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};
use tower::ServiceExt; // oneshot

// --- helpery (vzor `finance_wi350_investments_ops.rs` / `finance_backup_f18p.rs`)

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

/// File-based úložňa pre finbak test (knižnica záloh sa odvodzuje od cesty
/// DB — vzor `finance_backup_f18p.rs::temp_store`).
fn temp_store(tag: &str) -> (SharedStore, PathBuf) {
    let dir = std::env::temp_dir().join(format!("myhsn-wi539-{}-{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let shared: SharedStore = Arc::new(Mutex::new(Store::open(&dir.join("myhsn.db")).unwrap()));
    (shared, dir)
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi539-test-media")),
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

/// Referenčný čas v epoch ms — tá istá miera ako `valid_until` (D-68:
/// integer, nie desatinné miesta).
fn now_ms() -> i64 {
    std::time::UNIX_EPOCH
        .elapsed()
        .expect("system clock")
        .as_millis() as i64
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

async fn call_raw(
    app: &axum::Router,
    method: Method,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Vec<u8>) {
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
    (status, bytes.to_vec())
}

async fn call(
    app: &axum::Router,
    method: Method,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (status, bytes) = call_raw(app, method.clone(), path, token, body).await;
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

/// Člen s rolou a voliteľným `valid_until` (epoch ms). Vracia
/// `(account_hex, seed, token)` — hex je identita pre `by` v opoch, seed
/// podpisuje WS obálky, token volá REST.
async fn add_member_vu(
    app: &axum::Router,
    shared: &SharedStore,
    owner_token: &str,
    book_id: &str,
    username: &str,
    role: &str,
    valid_until: Option<i64>,
) -> (String, [u8; 32], String) {
    let seed = seed_for(&format!("member-{book_id}-{username}"));
    let (id, token) = make_session(shared, username, &[&seed]);
    let mut body = json!({"account": username, "role": role});
    if let Some(vu) = valid_until {
        body["valid_until"] = json!(vu);
    }
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(owner_token),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "člen {username}: {resp}");
    (to_hex(&id), seed, token)
}

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap();
    s.read_conn()
        .query_row(sql, p, |r| r.get(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
}

/// `valid_until` člena priamo z projekcie (`(null)` = legacy natrvalo).
fn member_vu(shared: &SharedStore, book_id: &str, member_hex: &str) -> String {
    let s = shared.lock().unwrap();
    let value = s
        .read_conn()
        .query_row(
            "SELECT valid_until FROM fin_member WHERE book_id = ?1 AND public_key_hex = ?2",
            rusqlite::params![book_id, member_hex],
            |r| r.get::<_, rusqlite::types::Value>(0),
        )
        .unwrap_or_else(|e| panic!("dotaz fin_member.valid_until: {e}"));
    match value {
        rusqlite::types::Value::Null => "(null)".to_string(),
        rusqlite::types::Value::Integer(i) => i.to_string(),
        other => format!("{other:?}"),
    }
}

// --- WS klient (vzor `finance_wi350_investments_ops.rs`) ----------------------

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

/// Aplikácia **bez brány** — replay cesta (rebuild, finbak restore).
fn apply_only(shared: &SharedStore, op: &str, record_byte: u8) -> Result<(), node::store::StoreError> {
    let parsed = finance::parse_op(op).expect("tvar operácie musí platiť (Live parse)");
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    finance::apply_op(s.read_conn(), &parsed, &RecordHash([record_byte; 32]))
}

// ===========================================================================
// 1) migrácia V29 — piny, rebrík, stĺpec (karta AC3)
// ===========================================================================

#[test]
fn wi539_migracia_v29_piny_a_stlpec() {
    // Konštantné tvrdenia — prasknú pri kompilácii (vzor wi267/wi532).
    const _: () = assert!(
        finance::FIN_SCHEMA_VERSION == 31,
        "WI 539 zdvíha schému na 29 (V29 fin_member.valid_until, písomné OK \
         riaditeľa #6508); slot 29 nadväzuje na slot 28 WI 536 — rebrík \
         1..=29 drží stráž d62"
    );
    const _: () = assert!(
        finance::FIN_PROJECTION_VERSION == 21,
        "WI 539 NEdvíha projekciu — feed fin_member hashuje explicitne len \
         `public_key_hex, role`, `valid_until` do súčtu nevniká (rozhodnuté \
         testom `wi539_checksum_nezahna_valid_until`, podmienka 3 OK #6508; \
         konvencia WI 263/WI 295: feed sa nemení → bump nerastie)"
    );

    let shared = store();
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.apply_module_migrations(
            finance::FIN_ID,
            finance::FIN_SCHEMA_VERSION,
            &finance::FINANCE.migrations(),
        )
        .unwrap();
    }

    // rebrík súvislý 1..=29 (D-62; slot 29 patrí WI 539)
    let versions: Vec<i64> = finance::FINANCE
        .migrations()
        .iter()
        .map(|m| m.version)
        .collect();
    assert_eq!(
        versions,
        (1..=31).collect::<Vec<i64>>(),
        "rebrík musí byť súvislý 1..=31"
    );
    assert_eq!(finance::FINANCE.version(), finance::FIN_SCHEMA_VERSION);

    // V29 je aplikovaná a stĺpec existuje ako INTEGER (STRICT prechádza
    // voliteľným stĺpcom bez DEFAULTu).
    let applied = q_i64(
        &shared,
        "SELECT COUNT(*) FROM module_schema WHERE module_id = 'finance' AND version = 29 AND state = 'applied'",
        &[],
    );
    assert_eq!(applied, 1, "V29 musí byť aplikovaná");
    let s = shared.lock().unwrap();
    let mut stmt = s
        .read_conn()
        .prepare("SELECT name, type FROM pragma_table_info('fin_member') WHERE name = 'valid_until'")
        .unwrap();
    let col: Option<(String, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .next()
        .transpose()
        .unwrap();
    let (name, ty) = col.expect("stĺpec valid_until musí v pragma_table_info byť");
    assert_eq!(name, "valid_until");
    assert_eq!(ty, "INTEGER", "STRICT sľubuje INTEGER");
}

// ===========================================================================
// 2) sémantika hranice expirácie — presne v čase valid_until (podmienka 4)
// ===========================================================================

/// **Hranica (podmienka 4, presne v čase `valid_until`):** `valid_until` je
/// exkluzívny koniec — `now < valid_until` platí, `now >= valid_until` je
/// `access_expired`. Presný instant `now == valid_until` je EXPIROVANÝ
/// (konzervatívna voľba: prístup nepresahuje hranicu ani o tick).
#[test]
fn wi539_semantika_hranice_expiracie() {
    let vu = 1_700_000_000_000i64; // fixný instant, nie `now()`
    assert!(!finance::is_access_expired(vu, vu - 1), "tick pred hranicou platí");
    assert!(!finance::is_access_expired(vu, 0), "dávna minulosť platí");
    assert!(
        finance::is_access_expired(vu, vu),
        "PRESNE v čase valid_until = už expirované (exkluzívny koniec)"
    );
    assert!(finance::is_access_expired(vu, vu + 1), "tick po hranici expirované");
    // NULL = natrvalo: expirácia sa overí len pre Some(vu) — legacy riadok
    // s NULL netrpí (merané `wi539_valid_until_ulozene_a_legacy_null`).
}

// ===========================================================================
// 3) uloženie valid_until + legacy NULL (REST, AC1)
// ===========================================================================

#[tokio::test]
async fn wi539_valid_until_ulozene_a_legacy_null() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, owner_id, owner_tok, _seed) = book(&app, &shared, "wi539-vu").await;

    let future = now_ms() + 86_400_000; // +1 deň
    let (uc_hex, _s, _t) = add_member_vu(
        &app,
        &shared,
        &owner_tok,
        &book_id,
        "wi539-ucetnik",
        "accountant",
        Some(future),
    )
    .await;

    // projekcia: valid_until uložený presne
    assert_eq!(member_vu(&shared, &book_id, &uc_hex), future.to_string());

    // list_members nesie valid_until (aditívne pre FE 540)
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&owner_tok),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let row = body["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["account_hex"] == json!(uc_hex))
        .expect("účtovník v výpise");
    assert_eq!(row["valid_until"], json!(future));

    // legacy člen bez poľa → NULL = natrvalo
    let (legacy_hex, _s2, _t2) =
        add_member_vu(&app, &shared, &owner_tok, &book_id, "wi539-cital", "reader", None).await;
    assert_eq!(member_vu(&shared, &book_id, &legacy_hex), "(null)");
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&owner_tok),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let row = body["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["account_hex"] == json!(legacy_hex))
        .expect("čitateľ v výpise");
    assert!(row["valid_until"].is_null(), "legacy člen má null");

    // owner (founder z book_create) má NULL — natrvalo
    assert_eq!(member_vu(&shared, &book_id, &to_hex(&owner_id)), "(null)");
}

// ===========================================================================
// 4) expirovaný prístup → hlasný access_expired cez REST (AC1)
// ===========================================================================

#[tokio::test]
async fn wi539_expirovany_clen_rest_access_expired() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner_id, owner_tok, _seed) = book(&app, &shared, "wi539-exp").await;

    // valid_until do minulosti = odobratie časom (AC1: „valid_until do
    // minulosti → access_expired“). Validácia vstupu odmieta len záporné
    // a neinteger — minulosť je platný epoch ms; expiráciu rieši brána.
    let past = now_ms() - 60_000;
    let (_uc_hex, _s, uc_tok) = add_member_vu(
        &app,
        &shared,
        &owner_tok,
        &book_id,
        "wi539-exp-uc",
        "accountant",
        Some(past),
    )
    .await;

    // ČÍTANIE: GET kniha → 403 access_expired (nie tichá rolová veta)
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}"),
        Some(&uc_tok),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], json!("access_expired"), "hlasný kód D-64: {body}");

    // Výpis členov → access_expired (brána sedí pred rolou)
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&uc_tok),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], json!("access_expired"), "{body}");

    // POKUS o správu členov → access_expired, nie not_manager (brána
    // expirácie stojí PRED rolovou bránou — inak by klamala, že člen
    // len nemá právo, hoci mu vypršal čas).
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&uc_tok),
        Some(json!({"account": "wi539-exp-uc", "role": "member"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], json!("access_expired"), "{body}");

    // Owner (nie je expirovaný) číta ďalej
    let (status, _body) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}"),
        Some(&owner_tok),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

// ===========================================================================
// 5) WS/sync cesta — podmienka 1 rozhodnutia #6508 (pascia WI 349/350)
// ===========================================================================

#[tokio::test]
async fn wi539_expirovany_clen_ws_access_expired() {
    let shared = store();
    let app = router_with(shared.clone());
    let addr = spawn(&shared).await;
    let (book_id, ch, owner_id, owner_tok, owner_seed) = book(&app, &shared, "wi539-ws").await;

    let past = now_ms() - 60_000;
    let (uc_hex, uc_seed, _uc_tok) = add_member_vu(
        &app,
        &shared,
        &owner_tok,
        &book_id,
        "wi539-ws-uc",
        "accountant",
        Some(past),
    )
    .await;

    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;

    // Rodinný op (tag_create) — expirovaný člen HOSSA skončiť hlasným
    // access_expired, nie `neznamy typ` (pascia WI 349/350/532: rodina,
    // ktorá v pre_append_check chýba, padne na fallback skôr, než ju
    // rolová brána stihne odmietnuť) a nie tiché odmietnutie.
    let op = op_value(
        "53900001-0000-4000-8000-000000000001",
        "tag_create",
        &book_id,
        &uc_hex,
        json!({"tag_id": "a1a1a1a1-0000-4000-8000-000000000001", "name": "Znamka"}),
    );
    let veta = rejected(&mut ws, &uc_seed, ch, &op, "access_expired").await;
    assert!(
        !veta.contains("neznamy typ"),
        "WS cesta musí povedať access_expired, nie neznamy typ: {veta}"
    );

    // Aj samotné member_add expirovaného člena končí access_expired
    // (kontrola 3b beží PRED typovými pravidlami — pokryje celý match).
    let op = op_value(
        "53900002-0000-4000-8000-000000000002",
        "member_add",
        &book_id,
        &uc_hex,
        json!({"member_hex": "bb".repeat(32), "role": "reader"}),
    );
    let veta = rejected(&mut ws, &uc_seed, ch, &op, "access_expired").await;
    assert!(!veta.contains("neznamy typ"), "{veta}");

    // Owner (nie je expirovaný) prejde — brána neblokuje všetkých.
    let op = op_value(
        "53900003-0000-4000-8000-000000000003",
        "tag_create",
        &book_id,
        &to_hex(&owner_id),
        json!({"tag_id": "a1a1a1a1-0000-4000-8000-000000000002", "name": "PlatnaZnamka"}),
    );
    ok(&mut ws, &owner_seed, ch, &op).await;

    // **WS predĺženie (podmienka 1, druhá polovica):** owner predĺži
    // expirovaného účtovníka cez WS member_add s novým valid_until —
    // prejde (upsert). Po predĺžení expiračná brána u člena už
    // NEHLÁSI access_expired — op skončí až na rolovej bráne (účtovník
    // nemá member_add → not_manager), čo je dôkaz, že 3b púšťa ďalej.
    let future = now_ms() + 3_600_000;
    let op = op_value(
        "53900007-0000-4000-8000-000000000007",
        "member_add",
        &book_id,
        &to_hex(&owner_id),
        json!({"member_hex": uc_hex, "role": "accountant", "valid_until": future}),
    );
    ok(&mut ws, &owner_seed, ch, &op).await;
    assert_eq!(member_vu(&shared, &book_id, &uc_hex), future.to_string());

    let op = op_value(
        "53900008-0000-4000-8000-000000000008",
        "member_add",
        &book_id,
        &uc_hex,
        json!({"member_hex": "bb".repeat(32), "role": "reader"}),
    );
    let veta = rejected(&mut ws, &uc_seed, ch, &op, "not_manager").await;
    assert!(
        !veta.contains("access_expired"),
        "po predĺžení expirácia už nesmie hlásiť access_expired — dôvod \
         musí byť rolová brána: {veta}"
    );
}

// ===========================================================================
// 6) predĺženie — member_add znova s novým valid_until (AC1)
// ===========================================================================

#[tokio::test]
async fn wi539_predlzenie_obnovi_prístup() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner_id, owner_tok, _seed) = book(&app, &shared, "wi539-ext").await;

    let t1 = now_ms() + 3_600_000; // +1 hodina
    let (uc_hex, _s, uc_tok) = add_member_vu(
        &app,
        &shared,
        &owner_tok,
        &book_id,
        "wi539-ext-uc",
        "accountant",
        Some(t1),
    )
    .await;

    // kým neexpiroval, číta
    let (status, _b) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}"),
        Some(&uc_tok),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // predĺženie: owner pošle member_add znova s vyšším valid_until
    let t2 = t1 + 7_200_000;
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&owner_tok),
        Some(json!({"account": "wi539-ext-uc", "role": "accountant", "valid_until": t2})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "predĺženie: {body}");
    assert_eq!(body["valid_until"], json!(t2));
    assert_eq!(member_vu(&shared, &book_id, &uc_hex), t2.to_string());

    // predĺženie BEZ explicitnej roly nesmie znížiť rolu (upsert CASE):
    let t3 = t2 + 3_600_000;
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&owner_tok),
        Some(json!({"account": "wi539-ext-uc", "valid_until": t3})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "predĺženie bez role: {body}");
    let role_now: String = {
        let s = shared.lock().unwrap();
        s.read_conn()
            .query_row(
                "SELECT role FROM fin_member WHERE book_id = ?1 AND public_key_hex = ?2",
                rusqlite::params![&book_id, &uc_hex],
                |r| r.get(0),
            )
            .unwrap()
    };
    assert_eq!(role_now, "accountant", "rola sa bez explicitného kľúča nemení");
    assert_eq!(member_vu(&shared, &book_id, &uc_hex), t3.to_string());

    // expirovaného člena DÁ SA predĺžiť — prístup je opäť platný
    let past = now_ms() - 60_000;
    let (exp_hex, _s2, exp_tok) = add_member_vu(
        &app,
        &shared,
        &owner_tok,
        &book_id,
        "wi539-ext-exp",
        "accountant",
        Some(past),
    )
    .await;
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}"),
        Some(&exp_tok),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], json!("access_expired"));
    let future = now_ms() + 3_600_000;
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&owner_tok),
        Some(json!({"account": "wi539-ext-exp", "role": "accountant", "valid_until": future})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "predĺženie expirovaného: {body}");
    let (status, _b) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}"),
        Some(&exp_tok),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "po predĺžení číta znova");
    assert_eq!(member_vu(&shared, &book_id, &exp_hex), future.to_string());
}

// ===========================================================================
// 7) odobratie — member_remove (AC1)
// ===========================================================================

#[tokio::test]
async fn wi539_odobratie_member_remove() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner_id, owner_tok, _seed) = book(&app, &shared, "wi539-rm").await;

    let vu = now_ms() + 3_600_000;
    let (uc_hex, _s, uc_tok) = add_member_vu(
        &app,
        &shared,
        &owner_tok,
        &book_id,
        "wi539-rm-uc",
        "accountant",
        Some(vu),
    )
    .await;

    let (status, body) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/members/{uc_hex}"),
        Some(&owner_tok),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "remove: {body}");

    // riadok preč
    let cnt = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_member WHERE book_id = ?1 AND public_key_hex = ?2",
        &[&book_id.as_str(), &uc_hex.as_str()],
    );
    assert_eq!(cnt, 0, "member_remove musí zmazať riadok");

    // odobratý member: 404 book_not_found (existujúca sémantika nečlena —
    // existenciu knihy členovi nevravíme)
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}"),
        Some(&uc_tok),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], json!("book_not_found"), "{body}");
}

// ===========================================================================
// 8) sebapredĺženie zablokované (AC2 + podmienka 4)
// ===========================================================================

#[tokio::test]
async fn wi539_sebapredlzenie_zablokovane() {
    let shared = store();
    let app = router_with(shared.clone());
    let addr = spawn(&shared).await;
    let (book_id, ch, owner_id, owner_tok, owner_seed) = book(&app, &shared, "wi539-self").await;
    let owner_hex = to_hex(&owner_id);

    // ČLEN (nie owner/manager) sa pokúsi pridať/predĺžiť SAMA seba —
    // existujúca rolová brána (require_manager / require_role) odmietne
    // `not_manager`; valid_until tu nemá kde zaboť.
    let (mem_hex, mem_seed, mem_tok) = add_member_vu(
        &app,
        &shared,
        &owner_tok,
        &book_id,
        "wi539-self-mem",
        "member",
        None,
    )
    .await;
    let future = now_ms() + 86_400_000;

    // REST sebapredĺženie (s valid_until aj bez) → 403 not_manager
    for body in [
        json!({"account": "wi539-self-mem", "role": "member", "valid_until": future}),
        json!({"account": "wi539-self-mem", "role": "member"}),
    ] {
        let (status, resp) = call(
            &app,
            Method::POST,
            &format!("/m/finance/books/{book_id}/members"),
            Some(&mem_tok),
            Some(body),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "sebapredĺženie člena: {resp}");
        assert_eq!(resp["code"], json!("not_manager"), "{resp}");
    }

    // WS sebapredĺženie → odmietne brána (not_manager), nie access_expired
    // (člen nie je expirovaný — je bez práva) a nie neznamy typ.
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let op = op_value(
        "53900004-0000-4000-8000-000000000004",
        "member_add",
        &book_id,
        &mem_hex,
        json!({"member_hex": mem_hex.clone(), "role": "member", "valid_until": future}),
    );
    let veta = rejected(&mut ws, &mem_seed, ch, &op, "not_manager").await;
    assert!(!veta.contains("neznamy typ"), "{veta}");
    assert!(!veta.contains("access_expired"), "člen nie je expirovaný: {veta}");

    // ÚČTOVNÍK sa tiež nesmie sebapredĺžiť (matica §4: členov spravuje
    // len owner/manager).
    let (uc_hex, _s2, uc_tok) = add_member_vu(
        &app,
        &shared,
        &owner_tok,
        &book_id,
        "wi539-self-uc",
        "accountant",
        Some(now_ms() + 60_000),
    )
    .await;
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&uc_tok),
        Some(json!({"account": "wi539-self-uc", "role": "accountant", "valid_until": future})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "sebapredĺženie účtovníka: {resp}");
    assert_eq!(resp["code"], json!("not_manager"), "{resp}");
    // projekcia sa nezmenila (brána odmietla pred zápisom)
    let vu_before = member_vu(&shared, &book_id, &uc_hex);
    assert_ne!(vu_before, future.to_string(), "valid_until sa nezmenil");

    // Manager NESMIE siahnuť na ownera — owner je natrvalo; extend ownera
    // odmietne ochrana ownera (rovnaká ako pri member_remove).
    let (_mgr_hex, _s3, mgr_tok) = add_member_vu(
        &app,
        &shared,
        &owner_tok,
        &book_id,
        "wi539-self-mgr",
        "manager",
        None,
    )
    .await;
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&mgr_tok),
        Some(json!({"account": owner_hex, "role": "member", "valid_until": future})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "manager na ownera: {resp}");
    assert_eq!(resp["code"], json!("cannot_touch_owner"), "{resp}");
    // owner ostáva natrvalo (NULL) — extend ownera prejsť NESMIE
    assert_eq!(member_vu(&shared, &book_id, &owner_hex), "(null)");

    // WS owner cesta ostáva funkčná (brána nelamela ownerov prístup)
    let op = op_value(
        "53900005-0000-4000-8000-000000000005",
        "tag_create",
        &book_id,
        &owner_hex,
        json!({"tag_id": "a1a1a1a1-0000-4000-8000-000000000003", "name": "OwnerZnamka"}),
    );
    let mut ws2 = Ws::connect(addr).await;
    ws2.hello(vec![]).await;
    ok(&mut ws2, &owner_seed, ch, &op).await;
}

// ===========================================================================
// 9) member_valid_until_invalid — hlasný kód (D-64)
// ===========================================================================

#[tokio::test]
async fn wi539_valid_until_invalid_hlasny_kod() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, ch, owner_id, owner_tok, owner_seed) = book(&app, &shared, "wi539-inv").await;
    let owner_hex = to_hex(&owner_id);

    // REST: reťazec, záporné číslo, desatinné miesta, true → 400 member_valid_until_invalid
    for bad in [json!("abc"), json!(-5), json!(1.5), json!(true)] {
        let (status, body) = call(
            &app,
            Method::POST,
            &format!("/m/finance/books/{book_id}/members"),
            Some(&owner_tok),
            Some(json!({"account": "wi539-inv-x", "role": "reader", "valid_until": bad})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "valid_until={bad}: {body}");
        assert_eq!(body["code"], json!("member_valid_until_invalid"), "{body}");
    }
    // nikto nebol pridaný (validácia pred zápisom) — iba owner
    let cnt = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_member WHERE book_id = ?1",
        &[&book_id.as_str()],
    );
    assert_eq!(cnt, 1, "iba owner (validácia odmietla skôr)");

    // WS: rovnaká validácia v pre_append_check → hlasný reject
    let addr = spawn(&shared).await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    for bad in [json!("abc"), json!(-5), json!(1.5)] {
        let op = op_value(
            "53900006-0000-4000-8000-000000000006",
            "member_add",
            &book_id,
            &owner_hex,
            json!({"member_hex": "cc".repeat(32), "role": "reader", "valid_until": bad}),
        );
        let veta = rejected(&mut ws, &owner_seed, ch, &op, "member_valid_until_invalid").await;
        let _ = veta;
    }

    // replay cesta (apply bez brány) deformovaný valid_until ODIEĽA hlasno
    // (D-64: replay nesmie ticho zahodiť obsah) — ale legacy op bez poľa
    // prechádza (NULL).
    let err = apply_only(
        &shared,
        &op_json(
            "53900007-0000-4000-8000-000000000007",
            "member_add",
            &book_id,
            &owner_hex,
            json!({"member_hex": "dd".repeat(32), "role": "reader", "valid_until": "abc"}),
        ),
        7,
    )
    .unwrap_err();
    let msg = format!("{err}");
    assert!(msg.contains("valid_until"), "hlasná chyba replay: {msg}");
}

// ===========================================================================
// 10) legacy replay — staré opy bez poľa → NULL = natrvalo
// ===========================================================================

#[test]
fn wi539_legacy_replay_bez_pola() {
    let shared = store();
    {
        let mut s = shared.lock().unwrap();
        s.apply_module_migrations(
            finance::FIN_ID,
            finance::FIN_SCHEMA_VERSION,
            &finance::FINANCE.migrations(),
        )
        .unwrap();
    }
    let book_id = "e5e5e5e5-0000-4000-8000-000000000051";
    let owner_hex = "aa".repeat(32);

    // kniha + člen bez valid_until (starý tvar op-u)
    apply_only(
        &shared,
        &op_json(
            "53900010-0000-4000-8000-000000000010",
            "book_create",
            book_id,
            &owner_hex,
            json!({"name": "Legacy", "template": "empty", "settings": {}}),
        ),
        1,
    )
    .unwrap();
    apply_only(
        &shared,
        &op_json(
            "53900011-0000-4000-8000-000000000011",
            "member_add",
            book_id,
            &owner_hex,
            json!({"member_hex": "bb".repeat(32), "role": "accountant"}),
        ),
        2,
    )
    .unwrap();
    assert_eq!(
        member_vu(&shared, book_id, &"bb".repeat(32)),
        "(null)",
        "staré op bez poľa = legacy NULL (natrvalo)"
    );

    // explicit null sa správa ako absencia
    apply_only(
        &shared,
        &op_json(
            "53900012-0000-4000-8000-000000000012",
            "member_add",
            book_id,
            &owner_hex,
            json!({"member_hex": "cc".repeat(32), "role": "reader", "valid_until": null}),
        ),
        3,
    )
    .unwrap();
    assert_eq!(member_vu(&shared, book_id, &"cc".repeat(32)), "(null)");

    // idempotencia: druhá aplikácia tej istej op_id je no-op
    let op = op_json(
        "53900011-0000-4000-8000-000000000011",
        "member_add",
        book_id,
        &owner_hex,
        json!({"member_hex": "bb".repeat(32), "role": "accountant"}),
    );
    apply_only(&shared, &op, 2).unwrap();
    assert_eq!(member_vu(&shared, book_id, &"bb".repeat(32)), "(null)");
}

// ===========================================================================
// 11) checksum NEZAHŕňa valid_until → FIN_PROJECTION_VERSION ostáva 20
//     (podmienka 3 rozhodnutia #6508 — rozhodnuté testom)
// ===========================================================================

#[test]
fn wi539_checksum_nezahna_valid_until() {
    let shared = store();
    {
        let mut s = shared.lock().unwrap();
        s.apply_module_migrations(
            finance::FIN_ID,
            finance::FIN_SCHEMA_VERSION,
            &finance::FINANCE.migrations(),
        )
        .unwrap();
    }
    let owner_hex = "aa".repeat(32);
    let ucetnik = "bb".repeat(32);
    // Tri knihy s IDENTICKÝM obsahom (rovnaký ts/name/by — fin_book feed),
    // ktoré sa líšia IBA valid_until účtovníka (T1 / T2 / legacy NULL).
    // op_id musia byť UUID (štruktúrna validácia parse_op).
    let books: [(&str, &str, &str, Option<i64>); 3] = [
        (
            "f1f1f1f1-0000-4000-8000-000000000061",
            "53900020-0000-4000-8000-0000000000a1",
            "53900020-0000-4000-8000-0000000000a2",
            Some(1_700_000_000_000i64),
        ),
        (
            "f1f1f1f1-0000-4000-8000-000000000062",
            "53900020-0000-4000-8000-0000000000b1",
            "53900020-0000-4000-8000-0000000000b2",
            Some(1_800_000_000_000i64),
        ),
        (
            "f1f1f1f1-0000-4000-8000-000000000063",
            "53900020-0000-4000-8000-0000000000c1",
            "53900020-0000-4000-8000-0000000000c2",
            None,
        ),
    ];
    for (book_id, create_op, member_op, vu) in books {
        apply_only(
            &shared,
            &op_json(
                create_op,
                "book_create",
                book_id,
                &owner_hex,
                json!({"name": "Sucet", "template": "empty", "settings": {}}),
            ),
            1,
        )
        .unwrap();
        let mut mdata = json!({"member_hex": ucetnik.clone(), "role": "accountant"});
        if let Some(v) = vu {
            mdata["valid_until"] = json!(v);
        }
        apply_only(
            &shared,
            &op_json(member_op, "member_add", book_id, &owner_hex, mdata),
            2,
        )
        .unwrap();
    }

    let checksums: Vec<String> = {
        let s = shared.lock().unwrap();
        books
            .iter()
            .map(|(book_id, _, _, _)| finance::book_checksum(s.read_conn(), book_id).unwrap())
            .collect()
    };
    assert_eq!(
        checksums[0], checksums[1],
        "rôzne valid_until (T1 vs T2) NESMÚ zmeniť checksum — feed \
         fin_member hashuje len public_key_hex, role"
    );
    assert_eq!(
        checksums[1], checksums[2],
        "valid_until vs legacy NULL NESMÚ zmeniť checksum"
    );
    // Dôsledok pre podmienku 3: definícia súčtu sa nemení → bump
    // FIN_PROJECTION_VERSION nie je povinný, 20 ostáva (pin vyššie).
    assert_eq!(finance::FIN_PROJECTION_VERSION, 21);
}

// ===========================================================================
// 12) rebuild projekcie — valid_until prežíva wipe + replay (parity G4)
// ===========================================================================

#[tokio::test]
async fn wi539_rebuild_projekcie_prazi_valid_until() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner_id, owner_tok, _seed) = book(&app, &shared, "wi539-rb").await;

    let vu = now_ms() + 3_600_000;
    let (uc_hex, _s, _t) = add_member_vu(
        &app,
        &shared,
        &owner_tok,
        &book_id,
        "wi539-rb-uc",
        "accountant",
        Some(vu),
    )
    .await;
    assert_eq!(member_vu(&shared, &book_id, &uc_hex), vu.to_string());

    // rebuild: wipe list mažie fin_member (vrátane nového stĺpca — stĺpec
    // je riadok tabuľky, nie samostatná entita) a replay z logu obnoví
    // valid_until cez apply_op upsert.
    {
        let mut s = shared.lock().unwrap();
        let checksum = finance::rebuild_projection(&mut s, &book_id).unwrap();
        assert!(!checksum.is_empty());
    }
    assert_eq!(
        member_vu(&shared, &book_id, &uc_hex),
        vu.to_string(),
        "rebuild z logu musí obnoviť valid_until (fin_member je vo wipe-liste, replay ho vráti)"
    );
    // owner ostáva natrvalo
    let owner_row = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_member WHERE book_id = ?1 AND role = 'owner' AND valid_until IS NULL",
        &[&book_id.as_str()],
    );
    assert_eq!(owner_row, 1);
}

// ===========================================================================
// 13) finbak roundtrip — valid_until cestuje v op-e a prežíva restore
//     (podmienka 4 rozhodnutia #6508)
// ===========================================================================

#[tokio::test]
async fn wi539_finbak_roundtrip_valid_until() {
    let (shared, _dir) = temp_store("roundtrip");
    let app = router_with(shared.clone());
    let owner_seed = seed_for("wi539-fb-owner");
    let (_owner_id, owner_tok) = make_session(&shared, "wi539-fb-owner", &[&owner_seed]);
    let book_id = {
        let (status, body) = call(
            &app,
            Method::POST,
            "/m/finance/books",
            Some(&owner_tok),
            Some(json!({"name": "Finbak", "template": "empty"})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["book"]["book_id"].as_str().unwrap().to_string()
    };

    let vu = now_ms() + 86_400_000;
    let (uc_hex, _s, _t) = add_member_vu(
        &app,
        &shared,
        &owner_tok,
        &book_id,
        "wi539-fb-uc",
        "accountant",
        Some(vu),
    )
    .await;
    // legacy člen bez poľa — musí prežiť roundtrip tiež ako NULL
    let (legacy_hex, _s2, _t2) = add_member_vu(
        &app,
        &shared,
        &owner_tok,
        &book_id,
        "wi539-fb-leg",
        "reader",
        None,
    )
    .await;

    // backup → restore do NOVEJ knihy
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/backup"),
        Some(&owner_tok),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "backup: {body}");
    let archive_id = body["archive_id"].as_str().unwrap().to_string();
    let (status, body) = call(
        &app,
        Method::POST,
        "/m/finance/books/restore",
        Some(&owner_tok),
        Some(json!({
            "archive_id": archive_id,
            "source_book_id": book_id,
            "name": "Finbak"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "restore: {body}");
    let new_book = body["book"]["book_id"].as_str().unwrap().to_string();
    assert_ne!(new_book, book_id);

    // **valid_until prežil replay** (member_add niesol pole v op-e,
    // apply_op ho na novej knihe znovu zapísal)
    assert_eq!(
        member_vu(&shared, &new_book, &uc_hex),
        vu.to_string(),
        "finbak roundtrip: valid_until musí prežiť restore"
    );
    assert_eq!(
        member_vu(&shared, &new_book, &legacy_hex),
        "(null)",
        "finbak roundtrip: legacy člen ostáva NULL"
    );
    // zdrojová kniha sa nezmenila
    assert_eq!(member_vu(&shared, &book_id, &uc_hex), vu.to_string());
}

// ===========================================================================
// 14) down path — verzia bundled SQLite + DROP COLUMN (podmienka 2)
// ===========================================================================

#[test]
fn wi539_down_path_sqlite_verzia_a_drop_column() {
    // (a) verzia bundled SQLite ≥ 3.35 — podmienka 2 rozhodnutia #6508
    // vyžaduje overiť verziu v CI; DROP COLUMN existuje od 3.35.
    let ver = rusqlite::version();
    let mut parts = ver.split('.');
    let major: i32 = parts.next().unwrap().parse().unwrap();
    let minor: i32 = parts.next().unwrap_or("0").parse().unwrap();
    assert!(
        (major, minor) >= (3, 35),
        "bundled SQLite {ver} musí aspoň 3.35 (DROP COLUMN); inak by bol \
         potrebný fallback rebuild tabuľky"
    );

    // (b) DROP COLUMN na PRÁZDNEJ DB — stĺpec zmizne, rebrík ostáva
    let shared = store();
    {
        let mut s = shared.lock().unwrap();
        s.apply_module_migrations(
            finance::FIN_ID,
            finance::FIN_SCHEMA_VERSION,
            &finance::FINANCE.migrations(),
        )
        .unwrap();
        s.read_conn()
            .execute_batch(finance::MIGRATION_V29_DOWN)
            .expect("DROP COLUMN musí ísť na prázdnej DB (SQLite ≥ 3.35)");
    }
    let s = shared.lock().unwrap();
    let cnt: i64 = s
        .read_conn()
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('fin_member') WHERE name = 'valid_until'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(cnt, 0, "down musí stĺpec zobrať");

    // (c) DROP COLUMN na NAPLNENEJ DB — riadky prežijú, stĺpec zmizne
    let shared2 = store();
    {
        let mut s = shared2.lock().unwrap();
        s.apply_module_migrations(
            finance::FIN_ID,
            finance::FIN_SCHEMA_VERSION,
            &finance::FINANCE.migrations(),
        )
        .unwrap();
        s.read_conn()
            .execute(
                "INSERT INTO fin_member (book_id, public_key_hex, role, valid_until) \
                 VALUES ('b1', ?, 'accountant', 1700000000000)",
                rusqlite::params!["ab".repeat(32)],
            )
            .unwrap();
        s.read_conn()
            .execute_batch(finance::MIGRATION_V29_DOWN)
            .expect("DROP COLUMN musí ísť aj na naplnenej DB");
    }
    let s = shared2.lock().unwrap();
    let roles: Vec<String> = s
        .read_conn()
        .prepare("SELECT role FROM fin_member WHERE book_id = 'b1'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(roles, vec!["accountant".to_string()], "dáta riadkov prežijú down");
    let cnt: i64 = s
        .read_conn()
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('fin_member') WHERE name = 'valid_until'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(cnt, 0, "down zoberie stĺpec aj z naplnenej DB");
}

// ===========================================================================
// 15) parity strážcovia — COUNT_SQL/PURGE_SQL s novým stĺpcom (brána WI 295)
// ===========================================================================

#[tokio::test]
async fn wi539_count_purge_parity_s_valid_until() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner_id, owner_tok, _seed) = book(&app, &shared, "wi539-cp").await;
    let vu = now_ms() + 3_600_000;
    let (uc_hex, _s, _t) = add_member_vu(
        &app,
        &shared,
        &owner_tok,
        &book_id,
        "wi539-cp-uc",
        "accountant",
        Some(vu),
    )
    .await;

    // COUNT_SQL počíta fin_member riadky aj s novým stĺpcom (stĺpec nie je
    // tabuľka — delta musí byť nedotknutá)
    let before = {
        let s = shared.lock().unwrap();
        s.read_conn()
            .query_row(finance::COUNT_SQL, [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    assert!(before >= 2, "kniha + členovia musia počítať: {before}");

    // PURGE_SQL smaže dáta modulu vrátane fin_member s valid_until
    {
        let s = shared.lock().unwrap();
        s.read_conn()
            .execute_batch(finance::PURGE_SQL)
            .unwrap();
    }
    let after = {
        let s = shared.lock().unwrap();
        s.read_conn()
            .query_row(finance::COUNT_SQL, [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    assert!(after < before, "purge musí zmažeť riadky: {before} -> {after}");
    let members = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_member WHERE book_id = ?1",
        &[&book_id.as_str()],
    );
    assert_eq!(members, 0);
    let _ = uc_hex;
}

// ===========================================================================
// 16) owner_transfer zbaví valid_until — owner je natrvalo
// ===========================================================================

#[tokio::test]
async fn wi539_owner_transfer_zbavi_valid_until() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner_id, owner_tok, _seed) = book(&app, &shared, "wi539-ot").await;

    let vu = now_ms() + 3_600_000;
    let (uc_hex, _s, _t) = add_member_vu(
        &app,
        &shared,
        &owner_tok,
        &book_id,
        "wi539-ot-uc",
        "accountant",
        Some(vu),
    )
    .await;
    assert_eq!(member_vu(&shared, &book_id, &uc_hex), vu.to_string());

    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/owner-transfer"),
        Some(&owner_tok),
        Some(json!({"account": "wi539-ot-uc"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "owner-transfer: {body}");

    // povýšený owner má valid_until = NULL (časovo obmedzený prístup je
    // pre roly pod vlastníctvom; owner s expiráciou by bol nezvládnuteľný)
    let row = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_member WHERE book_id = ?1 AND public_key_hex = ?2 AND role = 'owner' AND valid_until IS NULL",
        &[&book_id.as_str(), &uc_hex.as_str()],
    );
    assert_eq!(row, 1, "owner musí mať NULL (natrvalo)");
}