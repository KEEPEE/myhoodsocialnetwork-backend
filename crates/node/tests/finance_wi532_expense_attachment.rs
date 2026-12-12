#![cfg(feature = "module-finance")]
//! **WI 532 (D-100, rozhodnutie directora #6414 — návrh A):** bloček k
//! výdavku — nová tabuľka `fin_expense_attachment` (migrácia **V27**), opy
//! `expense_attachment_add` / `expense_attachment_remove`, REST
//! `POST …/expenses/{id}/attachments` a `DELETE …/expenses/{id}/attachments/{a}`.
//!
//! Každá podmienka rozhodnutia #6414 má svoj test (mená testov sú dôkaz):
//!
//! 1. **Číslo migrácie = nasledujúce voľné pri merge:** `FIN_SCHEMA_VERSION`
//!    26 → **27**, `FIN_PROJECTION_VERSION` 19 → **20**, rebrík súvislý
//!    `1..=27`, `OP_TYPES` 60 → 62 — `wi532_ladder_a_piny_sedia`.
//! 2. **(a) up aj down na prázdnej aj naplnenej DB** —
//!    `wi532_migracia_v27_up_na_prazdnej_db`,
//!    `wi532_up_down_na_naplnej_db` (down je `MIGRATION_V27_DOWN`,
//!    neregistrovaný — rebrík je dopredu, D-62).
//!    **(b) rebuild po wipe naplní tabuľku ZNOVU z logu** —
//!    `wi532_rebuild_po_wipe_znovu_naplni_blocky_z_logu` (ponaučenie G4:
//!    tabuľka PATRÍ do wipe listu, inak by replay narazil na PK).
//!    **(c) PURGE/COUNT brána (WI 295) ju pozná** —
//!    `wi532_purge_count_brana_pozna_tabulku` (schema-driven brána
//!    `wi295_brana_kompletnosti_fin_tabuliek` by bez tohto riadku zčervenala
//!    sama; tu je priamy dôkaz + správanie).
//!    **(d) finbak roundtrip** — `wi532_finbak_roundtrip_blocek_prezije`
//!    (záloha s bločkom → obnova → bloček je v novej knihe).
//! 3. **Kvóta per kniha (media trieda 3) cez `size` z operácie** — rovnaká
//!    cesta ako `fin_attachment`, kvóta je **zdieľaná** (jedna definícia
//!    `attachments::book_bytes_used`, D-37) —
//!    `wi532_kvota_z_op_size_hlasny_kod` (507 `quota_exceeded`).
//! 4. **Bloček po schválení výdavku:** pridať ÁNO až do uzavretia; odobrať
//!    po schválení smie len manažér a to **trash, nie delete** —
//!    `wi532_add_po_schvaleni_ano_do_uzavretia`,
//!    `wi532_remove_po_schvaleni_len_manager_a_je_to_trash`,
//!    `wi532_schvalovatel_vidi_created_at_po_decided_at`
//!    (`created_at` bločku > `decided_at` rozhodnutia).
//!
//! Navyše: idempotencia/replay (`wi532_idempotencia_replay_a_kolizia` —
//! WS cesta), trash výdavku s bločkom sleduje výdavok
//! (`wi532_trash_vydavku_s_prilohou_blocek_sleduje`), fail-closed 404 pre
//! nečlena (`wi532_rest_fail_closed_neclen_404`).
//!
//! Vzor harnessu: `finance_f18g_attachments.rs` (prílohy transakcií) +
//! `finance_wi267_expenses_write.rs` (vydavky) — pomôcky sú zámerne
//! identické (integrčné testy sa nesmú navzájom dependovať).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use futures::{SinkExt, StreamExt};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::modules::Module as _;
use myhsn_core::record::{from_hex, to_hex, Envelope, NodeStamp, Payload};
use myhsn_core::seq::ChannelId;
use myhsn_core::wire::{
    self, Ack, Header, Hello, HelloWatermark, MsgType, WIRE_VERSION,
};
use node::api::SharedStore;
use node::modules::finance;
use node::store::Store;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};
use tower::ServiceExt; // oneshot

// --- helpery (vzor finance_f18g_attachments.rs / finance_wi267_expenses_write.rs)

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

/// Úložňa s adresárom (finbak záloha potrebuje `<data_dir>/finance_backups`
/// — in-memory úložňa nemá adresár, vzor `finance_backup_f18p.rs`).
fn temp_store(tag: &str) -> (SharedStore, PathBuf) {
    let dir =
        std::env::temp_dir().join(format!("myhsn-wi532-{}-{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let shared: SharedStore = Arc::new(Mutex::new(Store::open(&dir.join("myhsn.db")).unwrap()));
    (shared, dir)
}

fn media_dir(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("myhsn-wi532-{name}-media"))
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

/// Konfigurácia s kvótou príloh pre knihu (F17b) — rovnaké kľúče použijú
/// bločky (kvóta je zdieľaná, `attachments::book_bytes_used`).
fn cfg_with_book_quota(per_book: i64, per_blob: i64) -> node::modules::ModulesConfig {
    let mut limits = HashMap::new();
    limits.insert(
        finance::attachments::LIMIT_MAX_BYTES_PER_BOOK.to_string(),
        toml::Value::Integer(per_book),
    );
    limits.insert(
        finance::attachments::LIMIT_MAX_BYTES.to_string(),
        toml::Value::Integer(per_blob),
    );
    let mut map = HashMap::new();
    map.insert(
        "finance".to_string(),
        node::modules::ModuleEntry {
            enabled: true,
            limits,
        },
    );
    node::modules::ModulesConfig(map)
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

/// `POST /media` — surové bajty (media vrstva neberie multipart, D-24).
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

fn hex32(hex: &str) -> ChannelId {
    let raw = from_hex(hex).expect("hex kanala");
    let mut id = [0u8; 32];
    id.copy_from_slice(&raw);
    id
}

fn uuid(n: u8) -> String {
    format!("{:02x}0e8400-e29b-41d4-a716-4466554400{:02x}", n, n)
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

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> Option<i64> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, p, |r| r.get(0))
        .ok()
}

fn q_text(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> Option<String> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    match s.read_conn().query_row(sql, p, |r| r.get::<_, Option<String>>(0)) {
        Ok(v) => v,
        Err(rusqlite::Error::QueryReturnedNoRows) => None,
        Err(e) => panic!("dotaz {sql}: {e}"),
    }
}

/// Pridá člena menom a vráti jeho **token** (vzor `finance_wi267`).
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

/// Vytvorí účet RESTom a vráti jeho `account_id` (schválenie, ktoré
/// dovŕša prah, ho potrebuje — bez neho nie je vytvoriteľný pohyb).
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

/// Schváli výdavok druhým manažérom (samosechválenie je zakázané).
async fn approve_expense(
    app: &axum::Router,
    approver_token: &str,
    book_id: &str,
    expense_id: &str,
    account_id: &str,
) {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/expenses/{expense_id}/approve"),
        Some(approver_token),
        Some(json!({"decision": "approved", "account_id": account_id})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "approve: {body}");
}

/// Nahrá blob a viaže ho na výdavok; vráti `attachment_id` (z projekcie —
/// klient si ho nevynúti, generuje ho uzol).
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

/// Riadok bločku z projekcie.
#[derive(Debug)]
struct Blocek {
    expense_id: String,
    media_id: String,
    name: String,
    mime: String,
    size: i64,
    trashed_on: Option<i64>,
    created_at: i64,
    created_by: String,
    version: i64,
}

fn blocek(shared: &SharedStore, book_id: &str, attachment_id: &str) -> Option<Blocek> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(
            "SELECT expense_id, media_id, name, mime, size, trashed_on, created_at, created_by, version \
             FROM fin_expense_attachment WHERE book_id = ?1 AND attachment_id = ?2",
            rusqlite::params![book_id, attachment_id],
            |r| {
                Ok(Blocek {
                    expense_id: r.get(0)?,
                    media_id: r.get(1)?,
                    name: r.get(2)?,
                    mime: r.get(3)?,
                    size: r.get(4)?,
                    trashed_on: r.get(5)?,
                    created_at: r.get(6)?,
                    created_by: r.get(7)?,
                    version: r.get(8)?,
                })
            },
        )
        .ok()
}

// --- WS klient (kópia zo `finance_f18g_attachments.rs`) ---------------------

const RECV_TIMEOUT: Duration = Duration::from_secs(2);
type WsStream = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

async fn spawn_server(name: &str) -> (SocketAddr, SharedStore) {
    let shared = store();
    let media_rt = node::media::MediaRuntime::with_dir(media_dir(name));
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
                .expect("timeout: sprava nedosla")
                .expect("stream sa zavrel")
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
        assert_eq!(msg_type, MsgType::HelloAck as u8);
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
                Some(MsgType::Reject) => {
                    let r = wire::decode_reject(&payload).unwrap();
                    panic!("cakany Ack, prisiel Reject code={} {}", r.code, r.reason)
                }
                other => panic!("cakany Ack, prisiel typ {other:?}"),
            }
        }
    }

    async fn expect_reject(&mut self) -> (u16, String) {
        loop {
            let (msg_type, payload) = self.frame().await;
            match MsgType::from_u8(msg_type) {
                Some(MsgType::Ack)
                | Some(MsgType::Record)
                | Some(MsgType::RoleUpdate)
                | Some(MsgType::ChannelRoleUpdate) => continue,
                Some(MsgType::Reject) => {
                    let r = wire::decode_reject(&payload).unwrap();
                    return (r.code, r.reason);
                }
                other => panic!("cakany Reject, prisiel typ {other:?}"),
            }
        }
    }
}

fn fin_envelope(seed: &[u8; 32], channel: ChannelId, op: &Value) -> Vec<u8> {
    Envelope::build(
        seed,
        &Payload::FinOp {
            op: op.to_string(),
        },
        NodeStamp::new(channel, 0, 0, [0u8; 32]),
        b"",
        None,
    )
    .encode()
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

// ===========================================================================
// 1) migrácia V27 — up na prázdnej DB (D-100 podmienka 1: číslo + bumpy)
// ===========================================================================

#[test]
fn wi532_migracia_v27_up_na_prazdnej_db() {
    // Konštantné tvrdenia — prasknú pri kompilácii (vzor wi267).
    const _: () = assert!(
        finance::FIN_SCHEMA_VERSION == 31,
        "WI 532 zdvíha schému na 27 (V27 fin_expense_attachment, písomné OK \
         riaditeľa #6414); slot 28 patrí WI 536 (V28 fin_expense_reminder_log, písomné OK riaditeľa #6507); slot 29 patrí WI 539 (V29 fin_member.valid_until, písomné OK riaditeľa #6508) — rebrík 1..=29 drží stráž d62"
    );
    const _: () = assert!(
        finance::FIN_PROJECTION_VERSION == 21,
        "WI 532 dvíha projekciu na 20 — nový feed fin_expense_attachment \
         mení definíciu súčtu (D-35)"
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

    // rebrík súvislý 1..=31 (D-62; slot 30 patrí WI 389, slot 31 WI 569 — fin_rule)
    let versions: Vec<i64> = finance::FINANCE
        .migrations()
        .iter()
        .map(|m| m.version)
        .collect();
    assert_eq!(versions, (1..=31).collect::<Vec<i64>>(), "rebrík mustí byť súvislý 1..=31");
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM module_schema WHERE module_id = 'finance' AND version = 27 AND state = 'applied'",
            &[],
        ),
        Some(1),
        "migrácia V27 musí byť aplikovaná"
    );

    // DDL: STRICT, PK, počty stĺpcov, oba indexy
    let ddl = q_text(
        &shared,
        "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'fin_expense_attachment'",
        &[],
    )
    .expect("tabuľka fin_expense_attachment musí vzniknúť");
    assert!(ddl.contains("STRICT"), "tabuľka musí byť STRICT: {ddl}");
    assert!(
        ddl.contains("PRIMARY KEY (book_id, attachment_id)"),
        "PK musí byť (book_id, attachment_id): {ddl}"
    );
    let cols = q_i64(
        &shared,
        "SELECT COUNT(*) FROM pragma_table_info('fin_expense_attachment')",
        &[],
    );
    assert_eq!(cols, Some(11), "fin_expense_attachment má 11 stĺpcov (zrkadlí fin_attachment)");
    for idx in ["fin_expense_attachment_expense", "fin_expense_attachment_list"] {
        let sql = q_text(
            &shared,
            "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = ?1",
            &[&idx.to_string()],
        );
        assert!(sql.is_some(), "index {idx} musí vzniknúť");
    }
    // STRICT dokazuje, že `size` sa nedá uložiť ako reťazec (D-35)
    let strict = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute(
                "INSERT INTO fin_expense_attachment (book_id, attachment_id, expense_id, media_id, name, mime, size, created_at, created_by) \
                 VALUES ('b','a','e','m','n','application/pdf','velkost',1,'r')",
                [],
            )
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default()
    };
    assert!(strict.contains("INTEGER"), "STRICT musela odmietnuť TEXT v INTEGER stĺpci: {strict}");
}

// ===========================================================================
// 2) up aj down na NAPLNENEJ aj prázdnej DB (D-100 podmienka 2a)
// ===========================================================================

#[tokio::test]
async fn wi532_up_down_na_naplnej_db() {
    let shared = store();
    let app = router_with(shared.clone(), "wi532-updown");
    let (book_id, _channel, _owner, token) = book(&app, &shared, "wi532-updown").await;
    let expense_id = make_expense(&app, &token, &book_id).await;
    let attachment_id =
        upload_and_attach_shared(&app, &shared, &token, &book_id, &expense_id, b"down-test", "d.pdf").await;
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_expense_attachment WHERE book_id = ?1",
            &[&book_id.as_str()],
        ),
        Some(1),
        "naplnená DB: jeden bloček"
    );

    // DOWN na naplnenej DB — tabuľka s riadkami sa zníže (down je
    // neregistrovaný, rebrík je dopredu, D-62).
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute_batch(finance::expense_attachments::MIGRATION_V27_DOWN)
            .unwrap();
    }
    assert!(
        q_text(
            &shared,
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'fin_expense_attachment'",
            &[],
        )
        .is_none(),
        "po DOWN tabuľka neexistuje"
    );

    // UP znova — tabuľka exists, PRÁZDna (dáta zlogu sa nepromazali, ale
    // projekcia sa stavia z logu až replayom; down/up je operáčny návrat).
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute_batch(finance::expense_attachments::MIGRATION_V27)
            .unwrap();
    }
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_expense_attachment",
            &[],
        ),
        Some(0),
        "po UP znova je tabuľka prázdna"
    );
    let _ = attachment_id;

    // DOWN na PRÁZDNEJ DB — `IF EXISTS` nestihne zlyhať.
    let empty = store();
    {
        let mut s = empty.lock().unwrap_or_else(|p| p.into_inner());
        s.apply_module_migrations(
            finance::FIN_ID,
            finance::FIN_SCHEMA_VERSION,
            &finance::FINANCE.migrations(),
        )
        .unwrap();
        s.module_conn()
            .execute_batch(finance::expense_attachments::MIGRATION_V27_DOWN)
            .unwrap();
        s.module_conn()
            .execute_batch(finance::expense_attachments::MIGRATION_V27)
            .unwrap();
    }
    assert!(
        q_text(
            &empty,
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'fin_expense_attachment'",
            &[],
        )
        .is_some(),
        "up/down na prázdnej DB je stabilné"
    );
}

// ===========================================================================
// 3) rebuild po wipe ZNOVU naplní tabuľku z logu (D-100 podmienka 2b, G4)
// ===========================================================================

#[tokio::test]
async fn wi532_rebuild_po_wipe_znovu_naplni_blocky_z_logu() {
    let shared = store();
    let app = router_with(shared.clone(), "wi532-rebuild");
    let (book_id, _channel, owner_hex, token) = book(&app, &shared, "wi532-rebuild").await;
    let expense_id = make_expense(&app, &token, &book_id).await;
    let attachment_id =
        upload_and_attach_shared(&app, &shared, &token, &book_id, &expense_id, b"rebuild", "r.pdf").await;

    let pred = blocek(&shared, &book_id, &attachment_id).expect("bloček pred rebuildom");

    // Tamper mimo logu — rebuild musí hodnoty Z LOGU, nie z projekcie.
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute(
                "UPDATE fin_expense_attachment SET name = 'poškodene', size = 999 WHERE book_id = ?1",
                rusqlite::params![book_id.as_str()],
            )
            .unwrap();
    }

    let sum1 = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &book_id).expect("rebuild")
    };
    let sum2 = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &book_id).expect("rebuild 2")
    };
    assert_eq!(sum1, sum2, "rebuild je deterministický");

    let po = blocek(&shared, &book_id, &attachment_id)
        .expect("bloček MUSÍ prežiť rebuild — tabuľka patrí do wipe listu a replay ju obnoví z logu");
    assert_eq!(po.name, pred.name, "meno sa obnovilo z logu, nie z projekcie");
    assert_eq!(po.size, pred.size, "veľkosť sa obnovila z OPERÁCIE (D-35)");
    assert_eq!(po.expense_id, expense_id);
    assert_eq!(po.media_id, pred.media_id);
    assert_eq!(po.created_at, pred.created_at, "čas niesla operácia, nie rebuild");
    assert_eq!(po.created_by, owner_hex);
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_expense_attachment WHERE book_id = ?1",
            &[&book_id.as_str()],
        ),
        Some(1),
        "rebuild nenechal duplikát"
    );
    // blob ostal trieda 3 (povýšenie je idempotentné UPDATE, rebuild ho
    // nesmie zhasnúť ani zahodiť)
    assert_eq!(
        q_i64(
            &shared,
            "SELECT class FROM media WHERE id = ?1",
            &[&pred.media_id.as_str()],
        ),
        Some(3),
        "media riadok zostal trieda 3"
    );
}

// ===========================================================================
// 4) PURGE/COUNT brána (WI 295) pozná tabuľku (D-100 podmienka 2c)
// ===========================================================================

#[tokio::test]
async fn wi532_purge_count_brana_pozna_tabulku() {
    // Zdrojové tvrdenia: PURGE_SQL maže, COUNT_SQL počíta. Schema-driven
    // brána `wi295_brana_kompletnosti_fin_tabuliek` by bez týchto riadkov
    // zčervenala sama — tu je priamy dôkaz oboch strán.
    assert!(
        finance::PURGE_SQL.contains("DELETE FROM fin_expense_attachment"),
        "PURGE_SQL musi mazat fin_expense_attachment"
    );
    assert!(
        finance::COUNT_SQL.contains("FROM fin_expense_attachment"),
        "COUNT_SQL musi poctit fin_expense_attachment"
    );

    let shared = store();
    let app = router_with(shared.clone(), "wi532-purge");
    let (book_id, _channel, _owner, token) = book(&app, &shared, "wi532-purge").await;
    let expense_id = make_expense(&app, &token, &book_id).await;
    let _attachment_id =
        upload_and_attach_shared(&app, &shared, &token, &book_id, &expense_id, b"purge", "p.pdf").await;

    let before = q_i64(&shared, finance::COUNT_SQL, &[]).expect("COUNT_SQL");
    assert!(before > 0, "COUNT_SQL pred purgom musi byt kladny");
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute_batch(finance::PURGE_SQL)
            .expect("PURGE_SQL");
    }
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_expense_attachment",
            &[],
        ),
        Some(0),
        "po purgu nesma byt ziaden blocek (osirotene riadky by prezili kvotu)"
    );
    assert_eq!(q_i64(&shared, finance::COUNT_SQL, &[]), Some(0), "delta pred/za purgom");
}

// ===========================================================================
// 5) finbak roundtrip: záloha s bločkom → obnova → bloček je tam
//    (D-100 podmienka 2d)
// ===========================================================================

#[tokio::test]
async fn wi532_finbak_roundtrip_blocek_prezije() {
    let (shared, _dir) = temp_store("wi532-finbak");
    let app = router_with(shared.clone(), "wi532-finbak");
    let (book_id, _channel, owner_hex, token) = book(&app, &shared, "wi532-finbak").await;
    let expense_id = make_expense(&app, &token, &book_id).await;
    let attachment_id = upload_and_attach_shared(
        &app,
        &shared,
        &token,
        &book_id,
        &expense_id,
        b"finbak-blocek",
        "f.pdf",
    )
    .await;
    let pred = blocek(&shared, &book_id, &attachment_id).expect("bloček pred zálohou");

    // záloha (archív = log + metadáta; obnova = replay tou istou apply_op)
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/backup"),
        Some(&token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "backup: {body}");
    let archive_id = body["archive_id"].as_str().unwrap().to_string();

    // obnova do NOVEJ knihy
    let (status, body) = call(
        &app,
        Method::POST,
        "/m/finance/books/restore",
        Some(&token),
        Some(json!({
            "archive_id": archive_id,
            "source_book_id": book_id,
            "name": "wi532-finbak"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "restore: {body}");
    let new_book = body["book"]["book_id"].as_str().unwrap().to_string();
    assert_ne!(new_book, book_id, "restore musí vytvoriť NOVÚ knihu");

    // **bloček prežil**: rovnaká väzba, meno, mime, veľkosť, autor; čas aj
    // verzia z logu (D-35 — rebuild/obnova sú čistá funkcia logu).
    let novy = blocek(&shared, &new_book, &attachment_id)
        .expect("bloček MUSÍ prežiť zálohu aj obnovu (finbak roundtrip)");
    assert_eq!(novy.expense_id, pred.expense_id);
    assert_eq!(novy.media_id, pred.media_id);
    assert_eq!(novy.name, pred.name);
    assert_eq!(novy.mime, pred.mime);
    assert_eq!(novy.size, pred.size, "size z operácie, nie z media (D-35)");
    assert_eq!(novy.created_at, pred.created_at);
    assert_eq!(novy.created_by, owner_hex);
    assert_eq!(novy.version, pred.version);
    assert_eq!(novy.trashed_on, None);
}

// ===========================================================================
// 6) kvóta per kniha cez `size` z operácie — hlasný kód (D-100 podmienka 3)
// ===========================================================================

#[tokio::test]
async fn wi532_kvota_z_op_size_hlasny_kod() {
    // kvóta knihy 1024 B (minimum deklarovaného limitu — nižšia hodnota
    // by urobila modul `Error` a brána zamkla by modul): najprv príloha
    // transakcie (400 B), potom bloček výdavku (700 B) — kvóta je
    // **zdieľaná** (jedna definícia `attachments::book_bytes_used`, D-37),
    // preto 400 + 700 > 1024 padne na 507.
    let shared = store();
    let app = router_with_cfg(
        shared.clone(),
        "wi532-kvota",
        cfg_with_book_quota(1024, 1024),
    );
    let (book_id, _channel, _owner, token) = book(&app, &shared, "wi532-kvota").await;

    // účet + transakcia pre prílohu transakcie
    let account_id = make_account(&app, &token, &book_id, "ucet-kvota").await;
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({"account_id": account_id, "date": "2026-02-01", "amount": "10.00"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "transakcia: {body}");
    let tx_id = body["tx_id"].as_str().unwrap().to_string();

    let payload400 = vec![7u8; 400];
    let media_tx = post_media(&app, &token, &payload400).await;
    // REST dopĺňa `size` z media riadka — telo s `size` by bol neznámy
    // kľúč (rovnaký vzor ako `rest_attachments`).
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions/{tx_id}/attachments"),
        Some(&token),
        Some(json!({"media_id": media_tx, "name": "tx.pdf"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "attachment_add tx: {body}");
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_attachment WHERE book_id = ?1",
            &[&book_id.as_str()],
        ),
        Some(1),
        "príloha transakcie uložená (400 B z kvóty)"
    );

    // bloček výdavku 700 B — 400 + 700 > 1024 → 507 quota_exceeded
    let expense_id = make_expense(&app, &token, &book_id).await;
    let media_ea = post_media(&app, &token, &[8u8; 700]).await;
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/expenses/{expense_id}/attachments"),
        Some(&token),
        Some(json!({"media_id": media_ea, "name": "blocky.pdf"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::INSUFFICIENT_STORAGE,
        "kvóta per kniha musi byt 507: {body}"
    );
    assert_eq!(body["code"].as_str(), Some("quota_exceeded"), "hlasny kod: {body}");

    // menší bloček 500 B prejde (400 + 500 = 900 ≤ 1024) — kvóta počíta
    // z `size` operácie, nie od odhadu.
    let media_ok = post_media(&app, &token, &[9u8; 500]).await;
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/expenses/{expense_id}/attachments"),
        Some(&token),
        Some(json!({"media_id": media_ok, "name": "male.pdf"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "500 B pod kvótou prejde: {body}");
}

// ===========================================================================
// 7) add po schválení ÁNO, až do uzavretia výdavku (D-100 podmienka 4)
// ===========================================================================

#[tokio::test]
async fn wi532_add_po_schvaleni_ano_do_uzavretia() {
    let shared = store();
    let app = router_with(shared.clone(), "wi532-po-schvaleni");
    let (book_id, _channel, _owner, token) = book(&app, &shared, "wi532-po-schvaleni").await;
    let manažér = add_member(&app, &shared, &token, &book_id, "wi532-schvalovatel", "manager").await;
    let účet = make_account(&app, &token, &book_id, "ucet-schvalenie").await;

    // (a) schválený výdavok bloček PRIJME
    let expense_id = make_expense(&app, &token, &book_id).await;
    approve_expense(&app, &manažér, &book_id, &expense_id, &účet).await;
    let attachment_id = upload_and_attach_shared(
        &app,
        &shared,
        &token,
        &book_id,
        &expense_id,
        b"po-schvaleni",
        "a.pdf",
    )
    .await;
    let r = blocek(&shared, &book_id, &attachment_id).expect("bloček po schválení");
    assert_eq!(r.expense_id, expense_id);

    // (b) ZRUŠENÝ (uzavretý) výdavok bloček NEPRIJME — hlasný kód
    let e2 = make_expense(&app, &token, &book_id).await;
    let ver = q_i64(
        &shared,
        "SELECT version FROM fin_expense WHERE book_id = ?1 AND expense_id = ?2",
        &[&book_id.as_str(), &e2.as_str()],
    )
    .unwrap();
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/expenses/{e2}"),
        Some(&token),
        Some(json!({"status": "cancelled", "expected_version": ver})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "zrusenie: {body}");
    let media_z = post_media(&app, &token, b"zruseny").await;
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/expenses/{e2}/attachments"),
        Some(&token),
        Some(json!({"media_id": media_z, "name": "z.pdf"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "zruseny vydavok blocek neprijme: {body}"
    );
    assert_eq!(
        body["code"].as_str(),
        Some("expense_status_terminal"),
        "hlasny kod uzavretia: {body}"
    );

    // (c) výdavok v KOŠI bloček NEPRIJME — hlasný kód
    let e3 = make_expense(&app, &token, &book_id).await;
    let ver = q_i64(
        &shared,
        "SELECT version FROM fin_expense WHERE book_id = ?1 AND expense_id = ?2",
        &[&book_id.as_str(), &e3.as_str()],
    )
    .unwrap();
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/expenses/{e3}"),
        Some(&token),
        Some(json!({"trashed_on": "2026-01-01", "expected_version": ver})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "trash vydavku: {body}");
    let media_t = post_media(&app, &token, b"kos").await;
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/expenses/{e3}/attachments"),
        Some(&token),
        Some(json!({"media_id": media_t, "name": "t.pdf"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "vydavok v kosi: {body}");
    assert_eq!(body["code"].as_str(), Some("expense_trashed"), "hlasny kod kosu: {body}");
}

// ===========================================================================
// 8) remove po schválení: len manažér, a to TRASH nie delete
//    (D-100 podmienka 4, D-36)
// ===========================================================================

#[tokio::test]
async fn wi532_remove_po_schvaleni_len_manager_a_je_to_trash() {
    let shared = store();
    let app = router_with(shared.clone(), "wi532-remove");
    let (book_id, _channel, owner_hex, token) = book(&app, &shared, "wi532-remove").await;
    let manažér2 = add_member(&app, &shared, &token, &book_id, "wi532-daly-manager", "manager").await;
    let clan = add_member(&app, &shared, &token, &book_id, "wi532-clen", "member").await;
    let účet = make_account(&app, &token, &book_id, "ucet-remove").await;

    let expense_id = make_expense(&app, &token, &book_id).await;
    let attachment_id = upload_and_attach_shared(
        &app,
        &shared,
        &token,
        &book_id,
        &expense_id,
        b"remove-test",
        "r.pdf",
    )
    .await;
    approve_expense(&app, &manažér2, &book_id, &expense_id, &účet).await;

    // (a) ČLEN (nie manager, nie requester) po schválení odobrať NESMIE —
    //     403 not_manager (rovnaký kód ako WS, D-37).
    let (status, body) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/expenses/{expense_id}/attachments/{attachment_id}"),
        Some(&clan),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "clen po schvaleni nesmie odobrat: {body}");
    assert_eq!(body["code"].as_str(), Some("not_manager"), "hlasny kod: {body}");
    assert!(
        blocek(&shared, &book_id, &attachment_id).is_some(),
        "bloček po odmietnutí ostáva"
    );

    // (b) MANAŽÉR (vlastník) odoberie — a je to TRASH: riadok aj blob
    //     ostávajú (D-36), `trashed_on` nesie čas z operácie.
    let (status, body) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/expenses/{expense_id}/attachments/{attachment_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "manager odobere: {body}");
    let r = blocek(&shared, &book_id, &attachment_id).expect("riadok zostáva (trash, nie delete)");
    assert!(r.trashed_on.is_some(), "trashed_on musi byt nastaveny");
    assert_eq!(r.version, 2, "trash zdvihol verziu raz");
    // blob aj media riadok zostali na mieste
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM media WHERE id = ?1", &[&r.media_id.as_str()]),
        Some(1),
        "media riadok po trashi zostava"
    );

    // (c) idempotentný trash — druhé odstránenie nie je chyba (D-09 vzor
    //     `attachment_remove`), verzia sa druhýkrát nezdvihne.
    let (status, body) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/expenses/{expense_id}/attachments/{attachment_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "druhy remove je idempotentny: {body}");
    let r2 = blocek(&shared, &book_id, &attachment_id).unwrap();
    assert_eq!(r2.version, 2, "idempotentny trash nemení verziu");
    assert_eq!(r2.trashed_on, r.trashed_on);

    // (d) pred schválením odoberie aj requester (vlastník je requester aj
    //     manažér — rovnosť s `requester_id` je poistka na zmenu role);
    //     clen pred schválením stále nie (nie je requester ani manažér).
    let e2 = make_expense(&app, &token, &book_id).await;
    let a2 = upload_and_attach_shared(&app, &shared, &token, &book_id, &e2, b"pred", "p2.pdf").await;
    let (status, body) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/expenses/{e2}/attachments/{a2}"),
        Some(&clan),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "clen pred schvalenim tiez nie: {body}");
    let (status, body) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/expenses/{e2}/attachments/{a2}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "requester/manager pred schvalením odobere: {body}");
    assert!(blocek(&shared, &book_id, &a2).unwrap().trashed_on.is_some());
    let _ = owner_hex;
}

// ===========================================================================
// 9) schvaľovateľ vidí, že bloček pribudol PO rozhodnutí
//    (`created_at` bločku > `decided_at` rozhodnutia)
// ===========================================================================

#[tokio::test]
async fn wi532_schvalovatel_vidi_created_at_po_decided_at() {
    let shared = store();
    let app = router_with(shared.clone(), "wi532-cas");
    let (book_id, _channel, _owner, token) = book(&app, &shared, "wi532-cas").await;
    let manažér = add_member(&app, &shared, &token, &book_id, "wi532-cas-schvalovatel", "manager").await;
    let účet = make_account(&app, &token, &book_id, "ucet-cas").await;

    let expense_id = make_expense(&app, &token, &book_id).await;
    approve_expense(&app, &manažér, &book_id, &expense_id, &účet).await;
    let decided_at = q_i64(
        &shared,
        "SELECT decided_at FROM fin_expense_approval WHERE book_id = ?1 AND expense_id = ?2",
        &[&book_id.as_str(), &expense_id.as_str()],
    )
    .expect("decided_at z rozhodnutia");

    // čas nesie operácia (D-35), nie doména —bloček pridaný po rozhodnutí
    // má `created_at` striktne neskorší. Medzera 1 s zabezpečí, že sa
    // sekundy nerovnajú (REST `ts` = `now_secs()`).
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let attachment_id = upload_and_attach_shared(
        &app,
        &shared,
        &token,
        &book_id,
        &expense_id,
        b"po-rozhodnuti",
        "po.pdf",
    )
    .await;
    let created_at = q_i64(
        &shared,
        "SELECT created_at FROM fin_expense_attachment WHERE book_id = ?1 AND attachment_id = ?2",
        &[&book_id.as_str(), &attachment_id.as_str()],
    )
    .expect("created_at bločku");
    assert!(
        created_at > decided_at,
        "schvaľovateľ musí vidieť, že bloček pribudol po rozhodnutí: \
         created_at {created_at} <= decided_at {decided_at}"
    );
}

// ===========================================================================
// 10) idempotencia + kolízia kľúča + trash replay (WS cesta)
// ===========================================================================

#[tokio::test]
async fn wi532_idempotencia_replay_a_kolizia() {
    let (addr, shared) = spawn_server("wi532-idem").await;
    let app = router_with(shared.clone(), "wi532-idem");
    let seed_owner = seed_for("wi532-idem-owner");
    let seed1 = seed_for("wi532-idem-dev1");
    let (owner, token) = make_session(&shared, "wi532-idem-owner", &[&seed_owner, &seed1]);
    let (status, resp) = call(
        &app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        Some(json!({"name": "wi532-idem", "template": "empty"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha: {resp}");
    let book_id = resp["book"]["book_id"].as_str().unwrap().to_string();
    let channel = hex32(resp["channel"].as_str().unwrap());
    let owner_hex = to_hex(&owner);
    let expense_id = make_expense(&app, &token, &book_id).await;
    let payload = vec![5u8; 90];
    let media_id = post_media(&app, &token, &payload).await;
    let aid = uuid(21);

    // (a) add přes WS → Ack, jeden riadok
    let op1 = op_value(
        &uuid(11),
        "expense_attachment_add",
        &book_id,
        &owner_hex,
        now() as i64,
        json!({
            "attachment_id": aid,
            "expense_id": expense_id,
            "media_id": media_id,
            "name": "idem.pdf",
            "mime": "application/pdf",
            "size": payload.len() as i64,
        }),
    );
    let mut c1 = Client::connect(addr).await;
    c1.hello(vec![]).await;
    c1.send(MsgType::Record, &fin_envelope(&seed1, channel, &op1)).await;
    let _ack1 = c1.expect_ack().await;
    assert_eq!(blocek(&shared, &book_id, &aid).map(|b| b.version), Some(1));

    // (b) replay toho istého `op_id` (iné razítko = iný hash záznamu) —
    //     no-op, riadok ostáva jeden (idempotencia `fin_applied_op`).
    let op1b = op_value(
        &uuid(11),
        "expense_attachment_add",
        &book_id,
        &owner_hex,
        now() as i64 + 1,
        json!({
            "attachment_id": aid,
            "expense_id": expense_id,
            "media_id": media_id,
            "name": "idem.pdf",
            "mime": "application/pdf",
            "size": payload.len() as i64,
        }),
    );
    c1.send(MsgType::Record, &fin_envelope(&seed1, channel, &op1b)).await;
    let _ack1b = c1.expect_ack().await;
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_expense_attachment WHERE book_id = ?1",
            &[&book_id.as_str()],
        ),
        Some(1),
        "replay toho isteho op_id = jeden riadok"
    );

    // (c) iný `op_id`, rovnaký `attachment_id`, NOÝ blob — kolízia kľúča
    //     hlasno (`expense_attachment_exists`, 409), nie chyba indexu.
    let media2 = post_media(&app, &token, &[6u8; 90]).await;
    let op2 = op_value(
        &uuid(12),
        "expense_attachment_add",
        &book_id,
        &owner_hex,
        now() as i64,
        json!({
            "attachment_id": aid,
            "expense_id": expense_id,
            "media_id": media2,
            "name": "kolizia.pdf",
            "mime": "application/pdf",
            "size": 90,
        }),
    );
    c1.send(MsgType::Record, &fin_envelope(&seed1, channel, &op2)).await;
    let (_code, reason) = c1.expect_reject().await;
    assert!(
        reason.contains("expense_attachment_exists"),
        "kolizia kluca musi byt hlasna: {reason}"
    );

    // (d) trash replay: remove → Ack; replay toho istého op_id → Ack no-op;
    //     nový op_id na už strosknutý bloček → idempotentnýAck, verzia
    //     ostáva 2 (apply ma filter `trashed_on IS NULL`).
    let op3 = op_value(
        &uuid(13),
        "expense_attachment_remove",
        &book_id,
        &owner_hex,
        now() as i64,
        json!({"attachment_id": aid, "expense_id": expense_id}),
    );
    c1.send(MsgType::Record, &fin_envelope(&seed1, channel, &op3)).await;
    let _ack3 = c1.expect_ack().await;
    assert_eq!(blocek(&shared, &book_id, &aid).map(|b| b.version), Some(2));

    let op3b = op_value(
        &uuid(13),
        "expense_attachment_remove",
        &book_id,
        &owner_hex,
        now() as i64 + 1,
        json!({"attachment_id": aid, "expense_id": expense_id}),
    );
    c1.send(MsgType::Record, &fin_envelope(&seed1, channel, &op3b)).await;
    let _ack3b = c1.expect_ack().await;

    let op4 = op_value(
        &uuid(14),
        "expense_attachment_remove",
        &book_id,
        &owner_hex,
        now() as i64 + 2,
        json!({"attachment_id": aid, "expense_id": expense_id}),
    );
    c1.send(MsgType::Record, &fin_envelope(&seed1, channel, &op4)).await;
    let _ack4 = c1.expect_ack().await;
    let r = blocek(&shared, &book_id, &aid).unwrap();
    assert_eq!(r.version, 2, "idempotentny trash nemení verziu");
    assert!(r.trashed_on.is_some());
}

// ===========================================================================
// 11) trash výdavku s bločkom — bloček sleduje výdavok (ostáva, D-36 vzor
//     `fin_attachment` pri zrušenej transakcii)
// ===========================================================================

#[tokio::test]
async fn wi532_trash_vydavku_s_prilohou_blocek_sleduje() {
    let shared = store();
    let app = router_with(shared.clone(), "wi532-trash");
    let (book_id, _channel, _owner, token) = book(&app, &shared, "wi532-trash").await;
    let expense_id = make_expense(&app, &token, &book_id).await;
    let attachment_id = upload_and_attach_shared(
        &app,
        &shared,
        &token,
        &book_id,
        &expense_id,
        b"sleduje",
        "s.pdf",
    )
    .await;

    let ver = q_i64(
        &shared,
        "SELECT version FROM fin_expense WHERE book_id = ?1 AND expense_id = ?2",
        &[&book_id.as_str(), &expense_id.as_str()],
    )
    .unwrap();
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/expenses/{expense_id}"),
        Some(&token),
        Some(json!({"trashed_on": "2026-01-01", "expected_version": ver})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "trash vydavku: {body}");

    // ** Rozhodnutie podľa vzoru `fin_attachment` pri trx:** zrušenie
    // výdavku bloček nemaže — D-36/trash platí aj tu, hard delete by zmazal
    // dôkaz z minulosti. Bloček zostáva viazaný na zrušený výdavok; po
    // obnove výdavku (trashed_on: null) je bloček opäť vidieť.
    let r = blocek(&shared, &book_id, &attachment_id)
        .expect("bloček sleduje vydavok — zostava viazany na zruseny vydavok");
    assert_eq!(r.expense_id, expense_id);
    assert_eq!(r.trashed_on, None, "bloček samostatne do kosu nejde");

    // nový bloček k zrušenému výdavku sa už nepridá (test 7b) — a obnovu
    // výdavku bloček prežije:
    let ver2 = q_i64(
        &shared,
        "SELECT version FROM fin_expense WHERE book_id = ?1 AND expense_id = ?2",
        &[&book_id.as_str(), &expense_id.as_str()],
    )
    .unwrap();
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/expenses/{expense_id}"),
        Some(&token),
        Some(json!({"trashed_on": null, "expected_version": ver2})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "obnova vydavku: {body}");
    assert!(blocek(&shared, &book_id, &attachment_id).is_some());
}

// ===========================================================================
// 12) REST fail-closed pre nečlena: 404 book_not_found (konvencia)
// ===========================================================================

#[tokio::test]
async fn wi532_rest_fail_closed_neclen_404() {
    let shared = store();
    let app = router_with(shared.clone(), "wi532-failclosed");
    let (book_id, _channel, _owner, _token) = book(&app, &shared, "wi532-failclosed").await;
    let cudzi_seed = seed_for("wi532-cudzi");
    let (_cudzi_id, cudzi_token) = make_session(&shared, "wi532-cudzi", &[&cudzi_seed]);

    let fake_media = "ab".repeat(32);
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/expenses/00000000-0000-4000-8000-000000000001/attachments"),
        Some(&cudzi_token),
        Some(json!({"media_id": fake_media, "name": "x.pdf"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "neclen knihu nevidi — existencia sa neprezradza: {body}"
    );
    assert_eq!(body["code"].as_str(), Some("book_not_found"), "kod: {body}");

    let (status, body) = call(
        &app,
        Method::DELETE,
        &format!(
            "/m/finance/books/{book_id}/expenses/00000000-0000-4000-8000-000000000001/attachments/00000000-0000-4000-8000-000000000002"
        ),
        Some(&cudzi_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "neclen DELETE tiez 404: {body}");
    assert_eq!(body["code"].as_str(), Some("book_not_found"), "kod: {body}");
}

// ===========================================================================
// 13) ladder a piny (D-100 podmienka 1)
// ===========================================================================

#[tokio::test]
async fn wi532_ladder_a_piny_sedia() {
    let shared = store();
    let app = router_with(shared.clone(), "wi532-ladder");
    let (book_id, _channel, _owner, token) = book(&app, &shared, "wi532-ladder").await;

    let versions: Vec<i64> = finance::FINANCE
        .migrations()
        .iter()
        .map(|m| m.version)
        .collect();
    assert_eq!(
        versions,
        (1..=finance::FIN_SCHEMA_VERSION).collect::<Vec<i64>>(),
        "ladder musí byť súvislý (D-62)"
    );
    assert_eq!(finance::FINANCE.version(), finance::FIN_SCHEMA_VERSION);

    // OP_TYPES obsahuje obe nové typy — merané cez chybovú správu parse_op
    // (jediný zdroj pravdy, vzor wi267).
    let err = finance::parse_op(
        r#"{"op_id":"11111111-1111-4111-8111-111111111111","type":"__wi532_neznamy__","book_id":"11111111-1111-4111-8111-111111111111","ts":1,"by":"aa","data":{}}"#,
    )
    .map(|_| String::new())
    .unwrap_err()
    .reason;
    assert!(err.contains("expense_attachment_add"), "OP_TYPES: {err}");
    assert!(err.contains("expense_attachment_remove"), "OP_TYPES: {err}");

    // Feed stráž: pridanie bločku MUSTÍ zmeniť checksum knihy — inak by
    // rebuild klamal (rovnaký dôkaz ako `f18g_checksum_sa_zmeni_pridanim_prilohy`).
    let expense_id = make_expense(&app, &token, &book_id).await;
    let sum_pred = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &book_id).expect("checksum pred")
    };
    let _attachment_id =
        upload_and_attach_shared(&app, &shared, &token, &book_id, &expense_id, b"pin", "pin.pdf").await;
    let sum_po = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &book_id).expect("checksum po")
    };
    assert_ne!(
        sum_pred, sum_po,
        "checksum sa MUSÍ zmeniť — feed fin_expense_attachment inak o bločku nemlčí"
    );
}
