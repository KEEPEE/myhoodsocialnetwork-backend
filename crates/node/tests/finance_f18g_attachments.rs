#![cfg(feature = "module-finance")]
//! **F18g rez 1 (MYHSN-82 / WI 58):** prílohy transakcií ako **ďalšia trieda
//! existujúcej media vrstvy**, kvóta **per kniha**.
//!
//! Kritériá karty, každé má svoj test:
//! - príloha = media riadok **triedy 3** (blob z `POST /media`, povýšený
//!   operáciou), väzba `fin_attachment` v projekcii —
//!   `f18g_priloha_sa_viaze_a_blob_zostava_v_media_vrstve`,
//! - **kvóta per kniha sčítava naprieč účtami členov** (507 `quota_exceeded`,
//!   hoci každý účet je pod svojou kvótou media vrstvy) —
//!   `f18g_kvota_knihy_scita_napriec_uctami_clenov`,
//! - idempotencia: `op_id` dvakrát (rôzne razítka) → **jeden riadok** —
//!   `f18g_dve_odoslania_rovnakeho_op_id_jeden_riadok`,
//! - **D-09:** remove je trash — riadok, media riadok aj blob na disku
//!   zostávajú — `f18g_remove_je_trash_riadok_a_blob_zostavaju`,
//! - adaptácia media vrstvy: sweep trvalých blobov nesmie zmazať prílohu —
//!   `f18g_pripojena_priloha_prezije_sweep_trvalych_blobov` (bez zúzenia
//!   `class IN (1,2)` v `take_unreferenced_permanent_media` by blob zmizol —
//!   test by **nefalšne prešiel**, keby fix nebol),
//! - stráž feedu: `attachment_add` **musí** zmeniť checksum knihy —
//!   `f18g_checksum_sa_zmeni_pridanim_prilohy` (bez `checksum_feed` by sa
//!   nezmienil a rebuild by klamal),
//! - **D-35 rebuild:** log od nuly ⇒ ten istý checksum ako živá projekcia —
//!   `f18g_rebuild_z_logu_s_prilohami_sedi_s_zivou_projekciou`,
//! - kľúčové stránkovanie row-value `(created_at, attachment_id)` —
//!   `f18g_keyset_zoznamu_priloh_na_hranici_stranky` (žiadny OFFSET),
//! - role: čitateľ nesmie pridávať (403), cudzí blob viazať nemožno (403
//!   `media_foreign`), jeden blob len raz (409 `media_attached`).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use futures::{SinkExt, StreamExt};
use myhsn_core::identity::DevicePublicKey;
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
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_f18a.rs`/`finance_f18e_tags.rs`) -----------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn media_dir(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("myhsn-f18g-{name}-media"))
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

/// Konfigurácia s kvótou príloh pre knihu (F17b: limity deklaruje modul,
/// uzol ich číta z TOML — tu ich dodáva test).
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

/// Založ knihu RESTom; vráti `(book_id, channel_hex, owner_id, token)`.
async fn book(
    app: &axum::Router,
    shared: &SharedStore,
    name: &str,
) -> (String, String, [u8; 32], String) {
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
        owner_id,
        token,
    )
}

/// Účet + transakcia; vráti `tx_id`.
async fn make_txn(app: &axum::Router, token: &str, book_id: &str, acc: &str) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(token),
        Some(json!({"name": format!("ucet-{acc}"), "type": "checking", "currency": "EUR"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "ucet: {body}");
    let account_id = body["account_id"].as_str().unwrap().to_string();
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(token),
        Some(json!({"account_id": account_id, "date": "2026-02-01", "amount": "10.00"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "transakcia: {body}");
    body["tx_id"].as_str().unwrap().to_string()
}

/// Nahrá blob a nadviaže ho na transakciu; vráti `(media_id, attachment_id)`.
async fn upload_and_attach(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    tx_id: &str,
    bytes: &[u8],
    name: &str,
) -> (String, String) {
    let media_id = post_media(app, token, bytes).await;
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions/{tx_id}/attachments"),
        Some(token),
        Some(json!({"media_id": media_id, "name": name, "mime": "application/pdf"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "attachment_add {name}: {body}");
    (media_id, body["op_id"].as_str().unwrap().to_string())
}

/// Dotaz nad projekciou (posledný stĺpec ako i64).
fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> Option<i64> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, p, |r| r.get(0))
        .ok()
}

// --- WS klient (kópia zo `finance_f18a.rs`) ---------------------------------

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

    #[allow(dead_code)] // priprava pre reject cesty — WS replay tu vzdy dostane Ack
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

// --- 1) happy path: väzba + trieda 3 + blob v media vrstve ------------------

#[tokio::test]
async fn f18g_priloha_sa_viaze_a_blob_zostava_v_media_vrstve() {
    let shared = store();
    let app = router_with(shared.clone(), "viaza");
    let (book_id, _ch, _owner, token) = book(&app, &shared, "viaza").await;
    let tx_id = make_txn(&app, &token, &book_id, "A").await;

    let payload = b"faktura-bytes-0123456789".to_vec();
    let (media_id, _op) = upload_and_attach(&app, &token, &book_id, &tx_id, &payload, "faktura.pdf").await;

    // projekcia: zoznam transakcie ukazuje prilohu s url na media vrstvu
    let (status, list) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions/{tx_id}/attachments"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["count"], json!(1));
    assert_eq!(list["items"][0]["media_id"].as_str().unwrap(), media_id);
    assert_eq!(list["items"][0]["url"].as_str().unwrap(), format!("/media/{media_id}"));
    assert_eq!(list["items"][0]["size"], json!(payload.len() as i64));
    assert_eq!(list["items"][0]["mime"], json!("application/pdf"));

    // media vrstva: trieda 3 (trvalá), blob sa stahuje tou istou cestou
    let class = q_i64(
        &shared,
        "SELECT class FROM media WHERE id = ?1",
        &[&media_id.as_str()],
    );
    assert_eq!(class, Some(3), "blob je povyseny na triedu 3");
    // binarny download — JSON helper tu nemozu, odpoved je blob
    let req = Request::builder()
        .method(Method::GET)
        .uri(format!("/media/{media_id}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "GET /media/<id> sluzi prilohu");
    let served = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    assert_eq!(&served[..], &payload[..], "bajty sa musia vratit presne");

    // velkost v projekcii = skutocna velkost blobu (klient neklame)
    let size = q_i64(
        &shared,
        "SELECT size FROM fin_attachment WHERE book_id = ?1",
        &[&book_id.as_str()],
    );
    assert_eq!(size, Some(payload.len() as i64));
}

// --- 2) kvóta PER KNIHA sčítava naprieč účtami členov -----------------------

#[tokio::test]
async fn f18g_kvota_knihy_scita_napriec_uctami_clenov() {
    let shared = store();
    // kvota knihy 1024 B (min. hodnota deklarovaneho limitu), jeden blob
    // max 1024 B; kvota media vrstvy per zv zostava default (200 MiB) ->
    // ziadny ucet ju neprekroci, aj tak padne 507 z kvoty KNHY
    let app = router_with_cfg(
        shared.clone(),
        "kvota",
        cfg_with_book_quota(1024, 1024),
    );
    let (book_id, _ch, _owner, token) = book(&app, &shared, "kvota").await;
    let tx_id = make_txn(&app, &token, &book_id, "A").await;

    // druhy ucet/clen: member (legacy editor) -> canonical member, smie prilohy
    let m_seed = seed_for("kvota-member");
    let (_member_id, member_token) = make_session(&shared, "kvota-member", &[&m_seed]);
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&token),
        Some(json!({"account": "kvota-member", "role": "editor"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "clen: {body}");

    // 400 B od ownera (ucet ownera)
    let (_m1, _o1) = upload_and_attach(&app, &token, &book_id, &tx_id, &[1u8; 400], "a.pdf").await;
    // 400 B od clena (jeho upload, ta ista kniha) -> spolu 800 B
    let (_m2, _o2) = upload_and_attach(&app, &member_token, &book_id, &tx_id, &[2u8; 400], "b.pdf").await;

    // 300 B navyse: 800 + 300 > 1000 -> 507 quota_exceeded, hoci kazdy
    // ucet je hluboko pod vlastnou kvotou media vrstvy (200 MiB)
    let media3 = post_media(&app, &token, &[3u8; 300]).await;
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions/{tx_id}/attachments"),
        Some(&token),
        Some(json!({"media_id": media3, "name": "c.pdf"})),
    )
    .await;
    assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE, "507: {body}");
    assert_eq!(body["code"], json!("quota_exceeded"));

    // druha kniha ma vlastnu kvotu -> 400 B tam prejde (per kniha, nie global)
    let (book2, _ch2, _o2id, token2) = book(&app, &shared, "kvota2").await;
    let tx2 = make_txn(&app, &token2, &book2, "B").await;
    let media4 = post_media(&app, &token2, &[4u8; 400]).await;
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book2}/transactions/{tx2}/attachments"),
        Some(&token2),
        Some(json!({"media_id": media4, "name": "d.pdf"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kvota je per kniha: {body}");
}

// --- 3) idempotencia: rovnaký op_id dvakrát ⇒ jeden riadok ------------------

#[tokio::test]
async fn f18g_dve_odoslania_rovnakeho_op_id_jeden_riadok() {
    let (addr, shared) = spawn_server("idem").await;
    let app = router_with(shared.clone(), "idem");
    // **dve zariadenia toho isteho uctu:** WS podpisuje kazde inym seedom,
    // obidve musia byt attestovane (D-24). Kniha aj transakcia cez REST.
    let seed_owner = seed_for("idem-owner");
    let seed1 = seed_for("idem-dev1");
    let seed2 = seed_for("idem-dev2");
    let (owner, token) = make_session(&shared, "idem-owner", &[&seed_owner, &seed1, &seed2]);
    let (status, resp) = call(
        &app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        Some(json!({"name": "idem", "template": "empty"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha: {resp}");
    let book_id = resp["book"]["book_id"].as_str().unwrap().to_string();
    let channel = hex32(resp["channel"].as_str().unwrap());
    let tx_id = make_txn(&app, &token, &book_id, "A").await;
    let payload = vec![9u8; 120];
    let media_id = post_media(&app, &token, &payload).await;

    let op = op_value(
        &uuid(7),
        "attachment_add",
        &book_id,
        &to_hex(&owner),
        json!({
            "attachment_id": uuid(8),
            "tx_id": tx_id,
            "media_id": media_id,
            "name": "idem.pdf",
            "mime": "application/pdf",
            "size": payload.len() as i64,
        }),
    );

    let mut c1 = Client::connect(addr).await;
    c1.hello(vec![]).await;
    c1.send(MsgType::Record, &fin_envelope(&seed1, channel, &op))
        .await;
    let ack1 = c1.expect_ack().await;

    let mut c2 = Client::connect(addr).await;
    c2.hello(vec![]).await;
    c2.send(MsgType::Record, &fin_envelope(&seed2, channel, &op))
        .await;
    let ack2 = c2.expect_ack().await;
    assert_ne!(ack1.hash, ack2.hash, "rozne razitka = rozne hashe zaznamov");

    // projekcia: **jediny** riadok, media povysene raz
    let rows = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_attachment WHERE book_id = ?1",
        &[&book_id.as_str()],
    );
    assert_eq!(rows, Some(1), "dvojite odoslanie toho isteho op_id => 1 riadok");
    let applied = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_applied_op WHERE op_id = ?1",
        &[&uuid(7).as_str()],
    );
    assert_eq!(applied, Some(1), "marka v applied-ops je práve jedna");
}

// --- 4) D-09: remove je trash ----------------------------------------------

#[tokio::test]
async fn f18g_remove_je_trash_riadok_a_blob_zostavaju() {
    let shared = store();
    let app = router_with(shared.clone(), "trash");
    let (book_id, _ch, _owner, token) = book(&app, &shared, "trash").await;
    let tx_id = make_txn(&app, &token, &book_id, "A").await;
    let payload = vec![5u8; 64];
    let (media_id, _) = upload_and_attach(&app, &token, &book_id, &tx_id, &payload, "doklad.pdf").await;

    // attachment_id z listu (submit vratil op_id, nie attachment_id)
    let (_s, list) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/attachments"),
        Some(&token),
        None,
    )
    .await;
    let att = list["items"][0]["attachment_id"].as_str().unwrap().to_string();

    let (status, body) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/attachments/{att}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "attachment_remove: {body}");

    // D-09: riadok ZOSTAVA s trashed_on; hard delete by ho zmazal
    let trashed = q_i64(
        &shared,
        "SELECT trashed_on FROM fin_attachment WHERE book_id = ?1 AND attachment_id = ?2",
        &[&book_id.as_str(), &att.as_str()],
    );
    assert!(trashed.is_some_and(|t| t > 0), "riadok je v kososi (trashed_on = ts operacie)");

    // media riadok aj blob na disku zostavaju (retention kosa riesi dalsi rez)
    let media_row = q_i64(
        &shared,
        "SELECT class FROM media WHERE id = ?1",
        &[&media_id.as_str()],
    );
    assert_eq!(media_row, Some(3), "media riadok nesmie zmiznut (D-36)");
    let blob = media_dir("trash").join(format!("{media_id}.bin"));
    assert!(blob.exists(), "blob na disku nesmie zmiznut (D-36)");

    // bezny zoznam prilohu skryva, include_trashed=1 ju ukaze
    let (_s, list) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/attachments"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(list["count"], json!(0), "kos je defaultne skryty");
    let (_s, list) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/attachments?include_trashed=1"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(list["count"], json!(1));
    assert!(list["items"][0]["trashed_on"].is_i64());
}

// --- 5) stráž adaptácie media vrstvy: sweep nesmie zjesť prílohu ------------

#[tokio::test]
async fn f18g_pripojena_priloha_prezije_sweep_trvalych_blobov() {
    let shared = store();
    let app = router_with(shared.clone(), "sweep");
    let (book_id, _ch, _owner, token) = book(&app, &shared, "sweep").await;
    let tx_id = make_txn(&app, &token, &book_id, "A").await;
    let (media_id, _) = upload_and_attach(&app, &token, &book_id, &tx_id, &[7u8; 32], "zmluva.pdf").await;

    // sweep trvalých sirot (používa ho media vrstva pri štarte)
    let swept = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.take_unreferenced_permanent_media().unwrap()
    };
    assert!(
        !swept.contains(&media_id),
        "sweep zmazal blob prilohy — trieda 3 nie je referencia jadra"
    );
    let media_row = q_i64(
        &shared,
        "SELECT class FROM media WHERE id = ?1",
        &[&media_id.as_str()],
    );
    assert_eq!(media_row, Some(3), "riadok media musi prezit sweep");
}

// --- 6) stráž feedu: príloha MUSÍ zmeniť checksum ---------------------------

#[tokio::test]
async fn f18g_checksum_sa_zmeni_pridanim_prilohy() {
    let shared = store();
    let app = router_with(shared.clone(), "feed");
    let (book_id, _ch, _owner, token) = book(&app, &shared, "feed").await;
    let tx_id = make_txn(&app, &token, &book_id, "A").await;

    let (_s, detail) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}"),
        Some(&token),
        None,
    )
    .await;
    let before = detail["checksum"].as_str().unwrap().to_string();

    upload_and_attach(&app, &token, &book_id, &tx_id, &[8u8; 40], "feed.pdf").await;

    let (_s, detail) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}"),
        Some(&token),
        None,
    )
    .await;
    let after = detail["checksum"].as_str().unwrap().to_string();
    assert_ne!(
        before, after,
        "checksum sa nezmenil — feed `fin_attachment` by chýbal a rebuild \
         by tvrdil ten istý súčet pre knihu s prílohami aj bez nich"
    );
}

// --- 7) D-35: rebuild z logu = živá projekcia (s prílohami) -----------------

#[tokio::test]
async fn f18g_rebuild_z_logu_s_prilohami_sedi_s_zivou_projekciou() {
    let shared = store();
    let app = router_with(shared.clone(), "rebuild");
    let (book_id, _ch, _owner, token) = book(&app, &shared, "rebuild").await;
    let tx_id = make_txn(&app, &token, &book_id, "A").await;
    upload_and_attach(&app, &token, &book_id, &tx_id, &[1u8; 50], "r1.pdf").await;
    upload_and_attach(&app, &token, &book_id, &tx_id, &[2u8; 60], "r2.pdf").await;
    // jedna príloha do koša — aj koš je súčasťou súčtu (trashed_on v feede)
    let (_s, list) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/attachments"),
        Some(&token),
        None,
    )
    .await;
    let att = list["items"][0]["attachment_id"].as_str().unwrap().to_string();
    let (status, _b) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/attachments/{att}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (_s, detail) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}"),
        Some(&token),
        None,
    )
    .await;
    let live = detail["checksum"].as_str().unwrap().to_string();

    // simuluj starú definíciu projekcie v meta — rebuild ju musí prepísať
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        rusqlite::Connection::prepare(
            s.module_conn(),
            "UPDATE fin_projection_meta SET projection_version = 0, checksum = 'falosna' WHERE book_id = ?1",
        )
        .unwrap()
        .execute(rusqlite::params![book_id.as_str()])
        .unwrap();
    }

    let rebuilt = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &book_id).unwrap()
    };
    assert_eq!(rebuilt, live, "rebuild z logu = živá projekcia (D-35)");

    let (_s, detail) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(detail["checksum"].as_str().unwrap(), live);
    assert_eq!(
        detail["projection_version"],
        json!(finance::FIN_PROJECTION_VERSION),
        "rebuild prepíše projection_version na 10 (feed fin_attachment)"
    );
}

// --- 8) keyset (created_at, attachment_id) na hranici strany ----------------

#[tokio::test]
async fn f18g_keyset_zoznamu_priloh_na_hranici_stranky() {
    let shared = store();
    let app = router_with(shared.clone(), "keyset");
    let (book_id, _ch, _owner, token) = book(&app, &shared, "keyset").await;
    let tx_id = make_txn(&app, &token, &book_id, "A").await;
    // tri prilohy v tom istom okamihu -> o poradi rozhoduje attachment_id
    for n in ["k1.pdf", "k2.pdf", "k3.pdf"] {
        upload_and_attach(&app, &token, &book_id, &tx_id, &[3u8; 10], n).await;
    }

    let mut seen: Vec<String> = Vec::new();
    let mut cursor: Option<(i64, String)> = None;
    for page in 0..4 {
        let url = match &cursor {
            None => format!("/m/finance/books/{book_id}/attachments?limit=1"),
            Some((ts, id)) => format!(
                "/m/finance/books/{book_id}/attachments?limit=1&after_created_at={ts}&after_attachment_id={id}"
            ),
        };
        let (status, list) = call(&app, Method::GET, &url, Some(&token), None).await;
        assert_eq!(status, StatusCode::OK, "strana {page}");
        let items = list["items"].as_array().unwrap();
        if items.is_empty() {
            break;
        }
        assert_eq!(items.len(), 1, "limit=1");
        let it = &items[0];
        seen.push(it["attachment_id"].as_str().unwrap().to_string());
        cursor = Some((
            it["created_at"].as_i64().unwrap(),
            it["attachment_id"].as_str().unwrap().to_string(),
        ));
    }
    assert_eq!(seen.len(), 3, "keyset prejde vsetky tri riadky bez OPSETU");
    let mut uniq = seen.clone();
    uniq.sort();
    uniq.dedup();
    assert_eq!(uniq.len(), 3, "ziadny riadok sa neopakuje ani nevynecha");
}

// --- 9) role a kolízie -------------------------------------------------------

#[tokio::test]
async fn f18g_reader_nesmie_pridat_prilohu() {
    let shared = store();
    let app = router_with(shared.clone(), "role");
    let (book_id, _ch, _owner, token) = book(&app, &shared, "role").await;
    let tx_id = make_txn(&app, &token, &book_id, "A").await;
    let r_seed = seed_for("role-reader");
    let (_reader, r_token) = make_session(&shared, "role-reader", &[&r_seed]);
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&token),
        Some(json!({"account": "role-reader", "role": "reader"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "clen: {body}");

    let media_id = post_media(&app, &r_token, b"citanar-neprida").await;
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions/{tx_id}/attachments"),
        Some(&r_token),
        Some(json!({"media_id": media_id, "name": "x.pdf"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "reader: {body}");
    assert_eq!(body["code"], json!("not_member"));
    // citat naopak ANO: GET priloh povoleny
    let (status, _b) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/attachments"),
        Some(&r_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "reader smeje citat zoznam");
}

#[tokio::test]
async fn f18g_cudzi_blob_nepripoji_a_druhy_pokus_je_kolizia() {
    let shared = store();
    let app = router_with(shared.clone(), "cudzi");
    let (book_id, _ch, _owner, token) = book(&app, &shared, "cudzi").await;
    let tx_id = make_txn(&app, &token, &book_id, "A").await;
    let m_seed = seed_for("cudzi-member");
    let (_m, m_token) = make_session(&shared, "cudzi-member", &[&m_seed]);
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&token),
        Some(json!({"account": "cudzi-member", "role": "editor"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "clen: {body}");

    // member nahraje blob, owner sa ho snazi viazat -> 403 media_foreign
    let media_id = post_media(&app, &m_token, b"memberov-blob").await;
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions/{tx_id}/attachments"),
        Some(&token),
        Some(json!({"media_id": media_id, "name": "kradba.pdf"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "cudzi blob: {body}");
    assert_eq!(body["code"], json!("media_foreign"));

    // legalna viazka a druhy pokus o ten isty blob -> 409 media_attached
    let (status, _b) = upload_and_attach_ok(&app, &m_token, &book_id, &tx_id, &media_id, "moje.pdf").await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions/{tx_id}/attachments"),
        Some(&m_token),
        Some(json!({"media_id": media_id, "name": "druhy-raz.pdf"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "druhy pokus: {body}");
    assert_eq!(body["code"], json!("media_attached"));
}

/// `upload_and_attach` s volitelnym media_id (naviaz uz nahraty blob).
async fn upload_and_attach_ok(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    tx_id: &str,
    media_id: &str,
    name: &str,
) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions/{tx_id}/attachments"),
        Some(token),
        Some(json!({"media_id": media_id, "name": name})),
    )
    .await
}
