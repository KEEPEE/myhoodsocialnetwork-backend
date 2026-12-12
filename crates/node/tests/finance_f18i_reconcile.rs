#![cfg(feature = "module-finance")]
//! **F18i rez 1 (MYHSN-84 / WI 60):** hromadné odsúhlasenie výpisu
//! (doc 1018 §2.9 „Odsúhlasiť“ / „Odsúhlasiť neskôr“), follow-up údaj
//! položky (doc 1018 §2.4, MMEX „followup id“) a dva nové stavy
//! transakcie — **Na preverenie** (`followup`) a **Duplicitná**
//! (`duplicate`).
//!
//! Kritériá karty, každé má svoj test:
//! - slovník piatich stavov (§2.4) — `f18i_slovnik_stavov_pripusta_followup_a_duplicate`,
//! - `txn_reconcile` nastaví stav **všetkým** položkám a zvýši im verziu —
//!   `f18i_reconcile_nastavi_stav_a_verziu_vsetkym_polozkam`,
//! - **atómovosť:** jedna chýbajúca položka zamietne **celú** operáciu a
//!   nesmie zmeniť ani jednu transakciu —
//!   `f18i_atomicita_jedna_chybajuca_polozka_odmieti_celu_operaciu`
//!   (toto je **proti-falošný** dôkaz: implementácia, ktorá overuje položky
//!   až pri aplikácii, tu zlyhá — prvá položka by bola zmenená),
//! - rola (§4): Účtovník **smie** odsúhlasovať, Čitateľ nesmie —
//!   `f18i_citatel_nesmie_odsuhlasovat_uctovnik_smie`,
//! - **D-43 zámok** platí aj pre odsúhlasenie a rozhoduje **dátum
//!   transakcie**, nie dátum operácie —
//!   `f18i_zamok_vypisu_zamyka_aj_odsuhlasenie_d43`,
//! - idempotencia (D-35): rovnaký `op_id` dvakrát = jeden efekt —
//!   `f18i_idempotencia_dve_odoslania_rovna_op_id_jeden_efekt`,
//! - tvrdý strop 500 položiek je **hlasný kód**, nie orezanie —
//!   `f18i_strop_zoznamu_500_prejde_a_501_hlasi_too_many_tx_ids`,
//! - `void` v hromadnom odsúhlasení **nie je** stav (patrí na `txn_update`)
//!   a prázdny/duplicitný zoznam je chyba dopytu —
//!   `f18i_reconcile_odmieta_void_prazdny_a_duplicitny_zoznam`,
//! - `followup` prejde create → list → detail → update → vymazanie a je
//!   **v feede súčtu** (bump projekcie 10 → 11) —
//!   `f18i_followup_roundtrip_restom` a `f18i_followup_zmeni_sucet_knihy`,
//! - **D-64:** odsúhlasenie **nemeň** follow-up (absencia pole nie je
//!   vymazanie) — `f18i_reconcile_nemeni_followup_d64`,
//! - **D-35 rebuild:** log s `txn_reconcile` od nuly = ten istý súčet ako
//!   živá projekcia — `f18i_rebuild_z_logu_s_reconcile_sedi_s_zivou_projekciou`,
//! - **pravidlo #1788:** slovník sa rozšíril, ale **starý log bez novej
//!   operácie sa musí rebuildovať bez zmeny** —
//!   `f18i_stary_log_bez_reconcile_sa_rebuilduje_1788`,
//! - migrácia V13 skutočne pridá stĺpec — `f18i_v13_prida_stlpec_followup`.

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
use node::store::Store;
use serde_json::{json, Value};
use std::net::SocketAddr;
use tokio::net::TcpStream;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};
use tower::ServiceExt; // oneshot

// --- helpery (kópia vzoru zo `finance_f18c_accounts.rs` / `finance_f18g_…`) --

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-f18i-media")),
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
        .expect("systémové hodiny")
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
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|e| panic!("nie JSON pre {method} {path} (status {status}): {e}"))
    };
    (status, json)
}

/// Deterministické semeno z názvu (F18c): dve mená s rovnakou dĺžkou by si
/// inak založili tú istú kľúčovú dvojicu a `attest_device_key` by spadol.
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

/// Platné UUID v4 (verzia `4`, variant `a`) — uzol overuje tvar, takže
/// syntetické id musia byť platné, inak test nesleduje to, čo sleduje produkcia.
fn uid(i: u32) -> String {
    format!("{:08x}-0e84-41d4-a716-446655{:06x}", i, i)
}

fn hex32(hex: &str) -> ChannelId {
    let raw = from_hex(hex).expect("hex kanála");
    let mut id = [0u8; 32];
    id.copy_from_slice(&raw);
    id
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

/// Založ knihu RESTom; vráti `(book_id, channel, owner_id, owner_token, owner_seed)`.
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

/// Vytvor účet RESTom; vráti `account_id`.
async fn make_account_rest(app: &axum::Router, token: &str, book_id: &str, name: &str) -> String {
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

/// Vytvor transakciu RESTom (voliteľný follow-up); vráti `tx_id`.
async fn make_txn(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    account_id: &str,
    date: &str,
    followup: Option<&str>,
) -> String {
    let mut body = json!({"account_id": account_id, "date": date, "amount": "10.00"});
    if let Some(f) = followup {
        body["followup"] = json!(f);
    }
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(token),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "transakcia {date}: {resp}");
    resp["tx_id"].as_str().unwrap().to_string()
}

// --- WS klient (kópia zo `finance_f18c_accounts.rs`) ------------------------

const RECV_TIMEOUT: Duration = Duration::from_secs(10);
type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn spawn_server() -> (SocketAddr, SharedStore) {
    let shared = store();
    let media_rt =
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-f18i-ws-media"));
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

/// Požiadaj o operáciu a **trvaj na Reject** s dôvodom obsahujúcim `needle`.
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

// --- čítanie projekcie -----------------------------------------------------

/// `(status, version, followup)` transakcie v projekcii.
fn q_txn(shared: &SharedStore, book_id: &str, tx_id: &str) -> (String, i64, Option<String>) {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(
            "SELECT status, version, followup FROM fin_transaction \
             WHERE book_id = ?1 AND tx_id = ?2",
            rusqlite::params![book_id, tx_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap_or_else(|e| panic!("dotaz na transakciu {tx_id}: {e}"))
}

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, p, |r| r.get(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
}

/// Súčet knihy z REST detailu (živá projekcia).
async fn live_checksum(app: &axum::Router, token: &str, book_id: &str) -> String {
    let (_s, detail) = call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}"),
        Some(token),
        None,
    )
    .await;
    detail["checksum"].as_str().unwrap().to_string()
}

// --- 1) slovník: päť stavov (§2.4) -----------------------------------------

/// **Doc 1018 §2.4:** „Neodsúhlasená (None), Odsúhlasená, Neplatná (Void),
/// Na preverenie (Follow up), Duplicitná“. Tri staré kódy musia zostať
/// platné (aditívne rozšírenie, #1788) a dva nové musia prejsť; preklep
/// stále padá na `invalid_status`.
#[tokio::test]
async fn f18i_slovnik_stavov_pripusta_followup_a_duplicate() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, _tok, seed) = book(&app, &shared, "stavy").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let acc = make_account_rest(&app, &_tok, &book_id, "Účet stavov").await;

    for (i, status) in ["unreconciled", "reconciled", "void", "followup", "duplicate"]
        .iter()
        .enumerate()
    {
        let n = 0x10 + i as u32;
        ok(
            &mut ws,
            &seed,
            ch,
            &op_value(
                &uid(n),
                "txn_create",
                &book_id,
                &by,
                now() as i64,
                json!({"tx_id": uid(0x20 + n), "account_id": acc, "date": "2026-03-01",
                       "amount": "1.00", "status": status}),
            ),
        )
        .await;
        let (st, _v, _f) = q_txn(&shared, &book_id, &uid(0x20 + n));
        assert_eq!(&st, status, "stav {status} sa má uložiť");
    }

    // preklep stále hlasný — rozšírenie nesmelo povoliť hocijaký reťazec
    rejected(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uid(0x90),
            "txn_create",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": uid(0x91), "account_id": acc, "date": "2026-03-01",
                   "amount": "1.00", "status": "follow-up"}),
        ),
        "invalid_status",
    )
    .await;

    // a zmena na nový stav prejde (nie je to len create) — siahame po
    // prvej vytvorenej položke: jej id je `uid(0x20 + 0x10)` = `uid(0x30)`.
    // K tomu follow-up: `txn_update` ho musí akceptovať tiež (WI 149:
    // zabudnutý kľúč v zozname = 422 na správnej operácii).
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uid(0x92),
            "txn_update",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": uid(0x30), "status": "duplicate", "followup": "doplatok"}),
        ),
    )
    .await;
    let (st, _v, f) = q_txn(&shared, &book_id, &uid(0x30));
    assert_eq!(st, "duplicate");
    assert_eq!(f.as_deref(), Some("doplatok"), "followup ide aj txn_update");
}

// --- 2) follow-up: create → list → detail → update → vymazanie -------------

/// **Doc 1018 §2.4 (MMEX „followup id“):** údaj prejde celou cestou a
/// vráti sa v zozname aj v detaile. Tri stavy sa rozlišujú (D-64): pole
/// **neprišlo** = nemeniť, `null` = **vymazať**, reťazec = prepíš.
#[tokio::test]
async fn f18i_followup_roundtrip_restom() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, token, _seed) = book(&app, &shared, "followup").await;
    let acc = make_account_rest(&app, &token, &book_id, "Účet follow-up").await;

    let tx = make_txn(&app, &token, &book_id, &acc, "2026-03-02", Some("2026-04-01")).await;

    // list aj detail ukazujú follow-up (FE ho potrebuje v oboch)
    let (status, list) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "list: {list}");
    assert_eq!(list["items"][0]["followup"], json!("2026-04-01"));

    let (status, detail) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions/{tx}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "detail: {detail}");
    assert_eq!(detail["followup"], json!("2026-04-01"));

    // absencia pole = nemeniť (D-64): zmena sumy nesmie zmazať follow-up
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/transactions/{tx}"),
        Some(&token),
        Some(json!({"amount": "11.00"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "zmena sumy: {body}");
    let (_s, _v, f) = q_txn(&shared, &book_id, &tx);
    assert_eq!(f.as_deref(), Some("2026-04-01"), "absencia pole nema vymazať");

    // null = vymazať
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/transactions/{tx}"),
        Some(&token),
        Some(json!({"followup": null})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "vymazanie: {body}");
    let (_s, _v, f) = q_txn(&shared, &book_id, &tx);
    assert_eq!(f, None, "null je vymazanie");

    // a nastavenie na novú hodnotu
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/transactions/{tx}"),
        Some(&token),
        Some(json!({"followup": "doplatok"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "nastavenie: {body}");
    let (_s, _v, f) = q_txn(&shared, &book_id, &tx);
    assert_eq!(f.as_deref(), Some("doplatok"));
    // v JSON detailu je null, nie chýbajúce pole — FE rozlišuje „bez follow-up“
    let (_s, detail) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions/{tx}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(detail["followup"], json!("doplatok"));
}

/// **Strop metadata (64 znakov) a riadiace znaky** platia aj pre follow-up —
/// tá istá abeceda ako pri `icon`/`account_number` (MYHSN-78). Prázdny
/// reťazec **prejde**: je to žiadosť o vymazanie (NULL), nie chyba.
#[tokio::test]
async fn f18i_followup_strop_a_riadiace_znaky_hlasne() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, _tok, seed) = book(&app, &shared, "followup-meta").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let acc = make_account_rest(&app, &_tok, &book_id, "Účet strop").await;

    let cases: Vec<(String, &str)> = vec![
        ("x".repeat(65), "followup_too_long"),
        ("bad\u{7}value".to_string(), "followup_control_chars"),
    ];
    for (i, (value, needle)) in cases.iter().enumerate() {
        let n = 0x30 + i as u32;
        rejected(
            &mut ws,
            &seed,
            ch,
            &op_value(
                &uid(n),
                "txn_create",
                &book_id,
                &by,
                now() as i64,
                json!({"tx_id": uid(0x40 + n), "account_id": acc, "date": "2026-03-03",
                       "amount": "1.00", "followup": value}),
            ),
            needle,
        )
        .await;
    }

    // prázdny reťazec = vymazanie: prejde a v DB je NULL
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uid(0x50),
            "txn_create",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": uid(0x51), "account_id": acc, "date": "2026-03-03",
                   "amount": "1.00", "followup": ""}),
        ),
    )
    .await;
    let (_s, _v, f) = q_txn(&shared, &book_id, &uid(0x51));
    assert_eq!(f, None, "prazdny retazec je NULL, nie empty string");
}

// --- 3) txn_reconcile: happy path ------------------------------------------

/// **Doc 1018 §2.9:** „Odsúhlasiť“ / „Odsúhlasiť neskôr“ je **hromadná
/// zmena stavu**. Operácia nastaví stav všetkým položkám zoznamu a **každej
/// zvýši verziu** (dva pohľady na tú istú položku musia vidieť, že sa menila).
/// Súčet knihy sa zmení — `status` je v feede.
#[tokio::test]
async fn f18i_reconcile_nastavi_stav_a_verziu_vsetkym_polozkam() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, token, seed) = book(&app, &shared, "reconcile-happy").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let acc = make_account_rest(&app, &token, &book_id, "Účet výpisu").await;

    let t1 = make_txn(&app, &token, &book_id, &acc, "2026-03-05", None).await;
    let t2 = make_txn(&app, &token, &book_id, &acc, "2026-03-06", None).await;
    let t3 = make_txn(&app, &token, &book_id, &acc, "2026-03-07", None).await;
    for t in [&t1, &t2, &t3] {
        let (st, v, _) = q_txn(&shared, &book_id, t);
        assert_eq!((st.as_str(), v), ("unreconciled", 1), "pred: {t}");
    }
    let before = live_checksum(&app, &token, &book_id).await;

    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uid(0x600),
            "txn_reconcile",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_ids": [&t1, &t2, &t3], "status": "reconciled"}),
        ),
    )
    .await;

    for t in [&t1, &t2, &t3] {
        let (st, v, _) = q_txn(&shared, &book_id, t);
        assert_eq!((st.as_str(), v), ("reconciled", 2), "po odsúhlasení: {t}");
    }

    // „Odsúhlasiť neskôr“ → followup; a späť na unreconciled (zrušenie)
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uid(0x601),
            "txn_reconcile",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_ids": [&t2], "status": "followup"}),
        ),
    )
    .await;
    let (st, v, _) = q_txn(&shared, &book_id, &t2);
    assert_eq!((st.as_str(), v), ("followup", 3), "odsúhlasiť neskôr");

    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uid(0x602),
            "txn_reconcile",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_ids": [&t2], "status": "unreconciled"}),
        ),
    )
    .await;
    let (st, v, _) = q_txn(&shared, &book_id, &t2);
    assert_eq!((st.as_str(), v), ("unreconciled", 4), "vrátenie späť");

    // súčet sa musel zmeniť — status je v feede (inak by rebuild klamal)
    let after = live_checksum(&app, &token, &book_id).await;
    assert_ne!(before, after, "zmena stavu musi zmenit sucet knihy");
}

// --- 4) atómovosť (anti-false proof) ---------------------------------------

/// **Jedna neexistujúca položka zamietne celú operáciu a nesmie zmeniť ani
/// jednu transakciu.** Toto je test, ktorý **nezlyhá falošne**: implementácia,
/// ktorá overuje položky až počas aplikácie (alebo len prvú), by prvú
/// transakciu zmenila a druhej sa nevenovala — tu musí zostať nedotknutá.
/// Rovnaké pravidlo platí pre položku v **koši**: je to `txn_not_found`,
/// nie tiché preskočenie.
#[tokio::test]
async fn f18i_atomicita_jedna_chybajuca_polozka_odmieti_celu_operaciu() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, token, seed) = book(&app, &shared, "reconcile-atomic").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let acc = make_account_rest(&app, &token, &book_id, "Účet atómovosti").await;

    let t1 = make_txn(&app, &token, &book_id, &acc, "2026-03-10", None).await;
    let t2 = make_txn(&app, &token, &book_id, &acc, "2026-03-11", None).await;
    let ghost = uid(0x7777);

    // prostredná položka neexistuje → celá operácia zamietnutá
    rejected(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uid(0x700),
            "txn_reconcile",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_ids": [&t1, &ghost, &t2], "status": "reconciled"}),
        ),
        "txn_not_found",
    )
    .await;

    // ani jedna položka sa nezmenila (status ani verzia)
    for t in [&t1, &t2] {
        let (st, v, _) = q_txn(&shared, &book_id, t);
        assert_eq!(
            (st.as_str(), v),
            ("unreconciled", 1),
            "atómovosť: {t} musi ostat nedotknuta"
        );
    }
    // log nie je dieravý: odmietnutá operácia v ňom nie je
    let applied = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_applied_op WHERE op_id = ?1",
        &[&uid(0x700).as_str()],
    );
    assert_eq!(applied, 0, "odmietnuta operacia nesmie byt aplikovana");

    // položka v koši = tiež txn_not_found a tiež žiadna zmena
    let (status, _b) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/transactions/{t2}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "kôš");

    rejected(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uid(0x701),
            "txn_reconcile",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_ids": [&t1, &t2], "status": "reconciled"}),
        ),
        "txn_not_found",
    )
    .await;
    let (st, v, _) = q_txn(&shared, &book_id, &t1);
    assert_eq!((st.as_str(), v), ("unreconciled", 1), "kôš: t1 nesmie byt zmenena");
}

// --- 5) rola (§4) ----------------------------------------------------------

/// **Doc 1018 §4:** Účtovník **smie odsúhlasovať**, Čitateľ nesmie. Hromadná
/// operácia **nie je** spravovanie účtu, preto zlyhanie rolou nesie
/// `not_member` (nie `not_manager`) — rozhoduje `MANAGE_OP_TYPES`, nie
/// druhá kópia matice.
#[tokio::test]
async fn f18i_citatel_nesmie_odsuhlasovat_uctovnik_smie() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, _owner, owner_token, _owner_seed) = book(&app, &shared, "reconcile-roles").await;
    let acc = make_account_rest(&app, &owner_token, &book_id, "Účet rolí").await;
    let t1 = make_txn(&app, &owner_token, &book_id, &acc, "2026-03-15", None).await;
    let t2 = make_txn(&app, &owner_token, &book_id, &acc, "2026-03-16", None).await;

    let mut members = Vec::new();
    for role in ["accountant", "reader"] {
        let seed = seed_for(&format!("member-{role}"));
        let (id, _t) = make_session(&shared, &format!("clen-{role}"), &[&seed]);
        let (status, resp) = call(
            &app,
            Method::POST,
            &format!("/m/finance/books/{book_id}/members"),
            Some(&owner_token),
            Some(json!({"account": format!("clen-{role}"), "role": role})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "pridanie {role}: {resp}");
        members.push((role, id, seed));
    }

    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;

    // `op_id` MUSIA byť unikátne pre každú rolu: zdieľaný `op_id` by druhá
    // operácia bola **idempotentný replay** — ten obchádza kontrolu rolí
    // (D-35) a test by nesledoval to, čo tvrdí.
    for (n, (role, id, seed)) in members.iter().enumerate() {
        let k = 0x800 + n as u32;
        let op = op_value(
            &uid(k),
            "txn_reconcile",
            &book_id,
            &to_hex(id),
            now() as i64,
            json!({"tx_ids": [&t1, &t2], "status": "reconciled"}),
        );
        match *role {
            "reader" => rejected(&mut ws, seed, ch, &op, "not_member").await,
            "accountant" => {
                ok(&mut ws, seed, ch, &op).await;
            }
            other => unreachable!("{other}"),
        }
    }

    // účtovníkove odsúhlasenie je v projekcii (nie len „prešlo“)
    let (st, v, _) = q_txn(&shared, &book_id, &t1);
    assert_eq!((st.as_str(), v), ("reconciled", 2), "uctovnik odsuhlasoval");
}

// --- 6) zámok D-43 ---------------------------------------------------------

/// **D-43:** zámok výpisu zamyka minulosť **vrátane dňa zámku** a platí aj
/// pre odsúhlasenie. Rozhoduje **dátum transakcie**, nie dátum operácie —
/// inak by sa dal zámok obísť tak, že sa položka odsúhlasí neskôr.
/// Test je na presnej hranici (deň zámku vs. deň po ňom).
#[tokio::test]
async fn f18i_zamok_vypisu_zamyka_aj_odsuhlasenie_d43() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, token, seed) = book(&app, &shared, "reconcile-lock").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let acc = make_account_rest(&app, &token, &book_id, "Účet zámku").await;

    // transakcie VZNIKNU pred zámkom — inak by sme testovali create, nie reconcile
    let locked = make_txn(&app, &token, &book_id, &acc, "2026-06-30", None).await;
    let free = make_txn(&app, &token, &book_id, &acc, "2026-07-01", None).await;

    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/accounts/{acc}"),
        Some(&token),
        Some(json!({"lock_from": "2026-06-30"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "zámok: {body}");

    // deň zámku (vrátane) = zamknutý; v zozname je aj voľná položka → celá
    // operácia zamietnutá a **voľná položka sa tiež nesmie zmeniť**
    rejected(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uid(0x900),
            "txn_reconcile",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_ids": [&free, &locked], "status": "reconciled"}),
        ),
        "statement_locked",
    )
    .await;
    for t in [&locked, &free] {
        let (st, v, _) = q_txn(&shared, &book_id, t);
        assert_eq!((st.as_str(), v), ("unreconciled", 1), "zámok: {t} nedotknuta");
    }

    // len voľné položky prejdú
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uid(0x901),
            "txn_reconcile",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_ids": [&free], "status": "reconciled"}),
        ),
    )
    .await;
    let (st, v, _) = q_txn(&shared, &book_id, &free);
    assert_eq!((st.as_str(), v), ("reconciled", 2));
}

// --- 7) idempotencia (D-35) ------------------------------------------------

/// **Rovnaký `op_id` dvakrát = jeden efekt.** Druhé odoslanie je replay
/// (obchádza bránu, ale `fin_applied_op` zabraňuje druhej aplikácii) —
/// verzia nesmie narásť dvakrát.
#[tokio::test]
async fn f18i_idempotencia_dve_odoslania_rovna_op_id_jeden_efekt() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, token, seed) = book(&app, &shared, "reconcile-idem").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let acc = make_account_rest(&app, &token, &book_id, "Účet idempotencie").await;
    let t1 = make_txn(&app, &token, &book_id, &acc, "2026-03-20", None).await;

    let op = op_value(
        &uid(0xa00),
        "txn_reconcile",
        &book_id,
        &by,
        now() as i64,
        json!({"tx_ids": [&t1], "status": "reconciled"}),
    );
    ok(&mut ws, &seed, ch, &op).await;
    ok(&mut ws, &seed, ch, &op).await; // replay

    let (st, v, _) = q_txn(&shared, &book_id, &t1);
    assert_eq!((st.as_str(), v), ("reconciled", 2), "dve odoslania, jedna aplikacia");
    let applied = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_applied_op WHERE op_id = ?1",
        &[&uid(0xa00).as_str()],
    );
    assert_eq!(applied, 1, "marker aplikacie je práve jeden");
}

// --- 8) strop zoznamu ------------------------------------------------------

/// **Tvrdý strop 500:** 501 položiek je hlasný kód `too_many_tx_ids`,
/// 500 stropom **neprejde tvarem** (brána ich odmietne pre existenciu —
/// `txn_not_found`, čo dokazuje, že tvar povolil 500). Orezať zoznam ticho
/// by znamenalo klamať o tom, čo klient odsúhlasil.
#[tokio::test]
async fn f18i_strop_zoznamu_500_prejde_a_501_hlasi_too_many_tx_ids() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, _token, seed) = book(&app, &shared, "reconcile-cap").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);

    // 501 neexistujúcich UUID: tvar musí odmietnuť **skôr**, než brána
    // vôbec začnie čítať knihu
    let over: Vec<String> = (0..501u32).map(|i| uid(0x10_0000 + i)).collect();
    rejected(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uid(0xb00),
            "txn_reconcile",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_ids": over, "status": "reconciled"}),
        ),
        "too_many_tx_ids",
    )
    .await;

    // 500 = na hranici: tvar prejde, brána padne na existenciu. Iný kód
    // ako `too_many_tx_ids` je dôkaz, že strop sedí presne na 500.
    let at: Vec<String> = (0..500u32).map(|i| uid(0x20_0000 + i)).collect();
    rejected(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uid(0xb01),
            "txn_reconcile",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_ids": at, "status": "reconciled"}),
        ),
        "txn_not_found",
    )
    .await;
}

// --- 9) zamietnuté tvary ---------------------------------------------------

/// `void` **nie je** stav hromadného odsúhlasenia (zrušiť položku je iný
/// úmysel, patrí na `txn_update`), prázdny zoznam a duplicitné `tx_id` sú
/// chyby dopytu a neznámy kľúč je `unknown_field` (WI 149: preklep sa
/// nesmie ticho prehltnúť).
#[tokio::test]
async fn f18i_reconcile_odmieta_void_prazdny_a_duplicitny_zoznam() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, token, seed) = book(&app, &shared, "reconcile-shape").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let acc = make_account_rest(&app, &token, &book_id, "Účet tvarov").await;
    let t1 = make_txn(&app, &token, &book_id, &acc, "2026-03-25", None).await;

    let cases: Vec<(Value, &str)> = vec![
        (json!({"tx_ids": [&t1], "status": "void"}), "invalid_status"),
        (json!({"tx_ids": [&t1], "status": "duplicate"}), "invalid_status"),
        (json!({"tx_ids": [], "status": "reconciled"}), "empty_tx_ids"),
        (json!({"tx_ids": [&t1, &t1], "status": "reconciled"}), "tx_id_duplicate"),
        (json!({"tx_ids": "not-a-list", "status": "reconciled"}), "tx_ids"),
        (json!({"tx_ids": [&t1]}), "data.status"),
        (json!({"tx_ids": ["not-a-uuid"], "status": "reconciled"}), "UUID"),
        (
            json!({"tx_ids": [&t1], "status": "reconciled", "note": "poznamka"}),
            "unknown_field",
        ),
    ];
    for (i, (data, needle)) in cases.iter().enumerate() {
        rejected(
            &mut ws,
            &seed,
            ch,
            &op_value(
                &uid(0xc00 + i as u32),
                "txn_reconcile",
                &book_id,
                &by,
                now() as i64,
                data.clone(),
            ),
            needle,
        )
        .await;
    }
    // ani jedna z nich nemenila projekciu
    let (st, v, _) = q_txn(&shared, &book_id, &t1);
    assert_eq!((st.as_str(), v), ("unreconciled", 1), "zadna odmietnuta operacia nepisala");
}

// --- 10) reconcile a follow-up (D-64) --------------------------------------

/// **Odsúhlasenie nemeň follow-up údaj.** Operácia odsúhlasuje, nedeklaruje
/// follow-up; keby pri `followup`-stĺpci prepisovala na NULL, bola by to
/// tichá lživosť (D-64: absencia pole nie je vymazanie).
#[tokio::test]
async fn f18i_reconcile_nemeni_followup_d64() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, token, seed) = book(&app, &shared, "reconcile-followup").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let acc = make_account_rest(&app, &token, &book_id, "Účet D-64").await;
    let t1 = make_txn(&app, &token, &book_id, &acc, "2026-03-28", Some("kontrolovat 5.4.")).await;

    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uid(0xd00),
            "txn_reconcile",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_ids": [&t1], "status": "followup"}),
        ),
    )
    .await;

    let (st, _v, f) = q_txn(&shared, &book_id, &t1);
    assert_eq!(st, "followup");
    assert_eq!(
        f.as_deref(),
        Some("kontrolovat 5.4."),
        "odsuhlasenie nesme zmazat follow-up (D-64)"
    );
}

// --- 11) follow-up je v feede súčtu (bump 10 → 11) -------------------------

/// **Stráž definície súčtu:** nastavenie follow-up **musí** zmeniť súčet
/// knihy. Bez `followup` v feede `fin_transaction` by sa nezmienil a
/// rebuild by po rebuild-e tvrdil správnu hodnotu aj pre knihu s inými
/// follow-up údajmi — presne tá falošná istota, ktorú bump
/// `FIN_PROJECTION_VERSION` 10 → 11 zaviera.
#[tokio::test]
async fn f18i_followup_zmeni_sucet_knihy() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, token, _seed) = book(&app, &shared, "followup-feed").await;
    let acc = make_account_rest(&app, &token, &book_id, "Účet feedu").await;
    let t1 = make_txn(&app, &token, &book_id, &acc, "2026-04-02", None).await;

    let pred = live_checksum(&app, &token, &book_id).await;
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/transactions/{t1}"),
        Some(&token),
        Some(json!({"followup": "2026-05-01"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "followup: {body}");
    let po = live_checksum(&app, &token, &book_id).await;
    assert_ne!(pred, po, "followup je obsah polozky — sucet sa musi zmenit");

    // a verzia projekcie, ktorú uzol hlási, je nová definícia
    let (_s, detail) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(
        detail["projection_version"],
        json!(finance::FIN_PROJECTION_VERSION),
        "uzol hlasi definiciu {0}",
        finance::FIN_PROJECTION_VERSION
    );
    // **WI 125 (M2), zdokumentované:** tá istá príčina ako pri `FIN_SCHEMA_VERSION`.
    // Karta WI 60 dokazuje, že bump na 11 **prebehol** (feed `fin_transaction`
    // + followup), nie že definícia projekcie už nikdy neporastie. WI 125
    // pridáva do feedu `fin_category` stĺpec `trashed_on`, čo je zmena
    // definície súčtu → 12. Inventúra je `>= 11`; uzol hlási hodnotu
    // `FIN_PROJECTION_VERSION` o riadok vyššie, takže sa nič nestráca.
    const _: () = assert!(
        finance::FIN_PROJECTION_VERSION >= 11,
        "bump 10 -> 11 je súčasťou karty (feed fin_transaction + followup); vyššia hodnota je v poradku"
    );
}

// --- 12) rebuild z logu (D-35) ---------------------------------------------

/// **Log s `txn_reconcile` od nuly = ten istý súčet ako živá projekcia.**
/// Operácia sa musí replaynúť rovnako (dva nové stavy, follow-up, verzie) —
/// inak by rebuild po rebuild-e klamal o stave výpisu.
#[tokio::test]
async fn f18i_rebuild_z_logu_s_reconcile_sedi_s_zivou_projekciou() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, token, seed) = book(&app, &shared, "reconcile-rebuild").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let acc = make_account_rest(&app, &token, &book_id, "Účet rebuildu").await;

    let t1 = make_txn(&app, &token, &book_id, &acc, "2026-04-05", Some("followup A")).await;
    let t2 = make_txn(&app, &token, &book_id, &acc, "2026-04-06", None).await;
    let t3 = make_txn(&app, &token, &book_id, &acc, "2026-04-07", None).await;

    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uid(0xe00),
            "txn_reconcile",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_ids": [&t1, &t2, &t3], "status": "reconciled"}),
        ),
    )
    .await;
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uid(0xe01),
            "txn_reconcile",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_ids": [&t3], "status": "followup"}),
        ),
    )
    .await;

    let live = live_checksum(&app, &token, &book_id).await;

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

    // rebuild musí obnoviť aj stavy, aj follow-up, aj verzie
    for t in [&t1, &t2] {
        let (st, v, _) = q_txn(&shared, &book_id, t);
        assert_eq!((st.as_str(), v), ("reconciled", 2), "po rebuildu: {t}");
    }
    let (st, v, _) = q_txn(&shared, &book_id, &t3);
    assert_eq!((st.as_str(), v), ("followup", 3), "po rebuildu: {t3}");
    let (_s, _v, f) = q_txn(&shared, &book_id, &t1);
    assert_eq!(f.as_deref(), Some("followup A"), "followup prezije rebuild");
}

// --- 13) pravidlo #1788: starý log sa musí rebuildovať ---------------------

/// **Pravidlo #1788 (viazané):** nová validácia patrí **len** na živú
/// cestu. `parse_op`/`validate_shape` bežia aj z replayu (`rebuild_projection`)
/// a z obnovy — nesmú odmietnuť operáciu, ktorá je v logu oprávnene.
/// Rozšírenie slovníka je aditívne, takže **log bez jedinej novej operácie**
/// (vznikol by pred F18i) sa musí rebuildovať bez zmeny a dať ten istý
/// súčet ako živá projekcia. Test simuluje presne tie staré operácie:
/// `txn_create` so starými troma stavmi, `txn_update` **bez** kľúča
/// `followup`, `txn_delete`, `account_update` — žiadny `txn_reconcile`.
#[tokio::test]
async fn f18i_stary_log_bez_reconcile_sa_rebuilduje_1788() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, token, seed) = book(&app, &shared, "stary-log").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let acc = make_account_rest(&app, &token, &book_id, "Účet starého logu").await;

    // operácie, ktoré by vznikli pred F18i: staré stavy, žiadny followup
    let tx_a = uid(0xf001);
    let tx_b = uid(0xf002);
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uid(0xf010),
            "txn_create",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": &tx_a, "account_id": acc, "date": "2026-01-10",
                   "amount": "5.00", "status": "unreconciled"}),
        ),
    )
    .await;
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uid(0xf011),
            "txn_create",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": &tx_b, "account_id": acc, "date": "2026-01-11",
                   "amount": "6.00", "status": "void"}),
        ),
    )
    .await;
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uid(0xf012),
            "txn_update",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": &tx_a, "status": "reconciled", "note": "z vyuctovania"}),
        ),
    )
    .await;
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uid(0xf013),
            "account_update",
            &book_id,
            &by,
            now() as i64,
            json!({"account_id": acc, "lock_from": "2026-02-01"}),
        ),
    )
    .await;

    // Log je **konštrukčne** starý: tento test nevyslal ani jednu novú
    // operáciu (žiadny `txn_reconcile`, žiadny `followup` kľúč). Počet
    // aplikovaných operácií je dôkaz, že log nie je prázdny — rebuild bez
    // operácií by bol falošne zelený.
    let applied = q_i64(&shared, "SELECT COUNT(*) FROM fin_applied_op", &[]);
    assert!(
        applied >= 6,
        "log musí obsahovať staré operácie (kniha + účet + 4 WS operácie), je ich {applied}"
    );

    let live = live_checksum(&app, &token, &book_id).await;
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
        // keby `validate_shape` sprísnila pravidlá pre existujúce typy
        // (napr. vyžadovala followup), rebuild by **zlyhal** — nie len dal
        // iný súčet. Asertujeme, že sa to nestalo.
        finance::rebuild_projection(&mut s, &book_id)
            .unwrap_or_else(|e| panic!("rebuild stareho logu zlyhal (#1788): {e}"))
    };
    assert_eq!(rebuilt, live, "starý log bez novej operácie = rovnaký súčet");

    // a staré hodnoty sú po rebuildu tak, ako boli
    let (st, v, f) = q_txn(&shared, &book_id, &tx_a);
    assert_eq!((st.as_str(), v), ("reconciled", 2));
    assert_eq!(f, None, "stara transakcia nema followup");
}

// --- 14) migrácia V13 ------------------------------------------------------

/// **V13 skutočne pridá stĺpec** `followup` na `fin_transaction` a rebrík
/// verzií je súvislý `1..=FIN_SCHEMA_VERSION` (D-62: medzera v rebríku by
/// znamenala, že binárka očakáva migráciu, ktorá nik nevykonal).
#[tokio::test]
async fn f18i_v13_prida_stlpec_followup() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, _token, _seed) = book(&app, &shared, "v13").await;

    let cols = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let out = s
            .read_conn()
            .prepare("SELECT name, type FROM pragma_table_info('fin_transaction')")
            .unwrap()
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        out
    };
    let followup = cols
        .iter()
        .find(|(name, _)| name == "followup")
        .unwrap_or_else(|| panic!("stlpec followup chyba — migracia V13 neprebehla: {cols:?}"));
    assert_eq!(followup.1, "TEXT", "followup je TEXT (NULL-ovatelny)");

    // rebrík: aplikované verzie modulových migrácií sú presne
    // 1..=FIN_SCHEMA_VERSION (D-62: medzera by znamenala, že binárka
    // očakáva migráciu, ktorú nik nevykonal)
    let versions = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let out = s
            .read_conn()
            .prepare(
                "SELECT version FROM module_schema WHERE module_id = 'finance' \
                   AND state = 'applied' ORDER BY version",
            )
            .unwrap()
            .query_map([], |r| r.get::<_, i64>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        out
    };
    assert_eq!(
        versions,
        (1..=finance::FIN_SCHEMA_VERSION).collect::<Vec<i64>>(),
        "rebrík migrácií musi byt súvislý 1..={} (D-62)",
        finance::FIN_SCHEMA_VERSION
    );

    // **WI 65:** tento riadok bol `assert_eq!(FIN_SCHEMA_VERSION, 13)`, teda
    // karta WI 60 si pinula **globálnu** verziu schémy. Akákoľvek ďalšia
    // migrácia (tu V14 = covering index) potom rozbije main, nie preto že by
    // niečo pokazila — preto, lebo test tvrdí, že viac migrácií byť nesmie.
    // Strážca rebríka je o riadok vyššie (súvislosť 1..=FIN_SCHEMA_VERSION,
    // D-62); ten stačí. `const _` preto, lebo runtime `assert!(CONST >= N)`
    // chytá clippy::assertions_on_constants pod `-D warnings`.
    const _: () = assert!(
        finance::FIN_SCHEMA_VERSION >= 13,
        "V13 (karta WI 60) musí byť v rebríku; vyššia verzia je v poradku, nižšia nie"
    );

    // a nová kniha má v meta novú definíciu projekcie
    let (_s, detail) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}"),
        Some(&_token),
        None,
    )
    .await;
    // **WI 125 (M2), zdokumentované:** tretie pripnutie na hodnote 11 (tentokrát
    // literál v odpovedi). Uzol hlási **svoju aktuálnu** definíciu; to, čo karta
    // WI 60 tvrdí, je že nová kniha nesie definíciu **aspoň** 11. WI 125 pridáva
    // do feedu `fin_category` stĺpec `trashed_on` → definícia je 12 a literál
    // by rozbíjal cudziu kartu pri každom budúcom bumpu.
    assert_eq!(
        detail["projection_version"],
        json!(finance::FIN_PROJECTION_VERSION),
        "nová kniha nesie aktuálnu definíciu projekcie"
    );
    assert!(
        detail["projection_version"].as_i64().unwrap_or_default() >= 11,
        "nová kniha musí niesť definíciu aspoň 11 (karta WI 60)"
    );
}

// --- 14) WI 177: neznámy kľúč v `txn_reconcile` na ŽIVEJ ceste -------------

/// **WI 177 (náprava červeného mainu):** vetva `txn_reconcile` volala
/// `reject_unknown_keys` bez parametra `ParseMode`, ktorý jej pridala `!81`
/// — main bol červený na kompilácii (E0061, `accounts.rs:1038`). Oprava nesmie
/// stráž oslabiť: živá WS cesta s neznámym kľúčom (`note`) musí odmietnuť s
/// `unknown_field` (REST mapuje `unknown_field` → 422, pozri
/// `rest_accounts::REJECT_CODES`) a **nesmie nič zapísať**. Druhá polovica
/// dôkazu — tá istá operácia **bez** neznámeho kľúča prejde — drží, že oprava
/// validáciu neodstránila ani neutíchla. Replay polovica (prijatie v logu +
/// zhoda kontrolného súčtu rebuildu) je unit test
/// `wi177_txn_reconcile_zije_422_replay_rebuild_sedi` v `finance.rs`.
#[tokio::test]
async fn f18i_reconcile_neznamny_kluc_zije_hlasi_unknown_field_177() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, token, seed) = book(&app, &shared, "reconcile-unknown-key").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let acc = make_account_rest(&app, &token, &book_id, "Účet neznámeho kľúča").await;
    let t1 = make_txn(&app, &token, &book_id, &acc, "2026-05-01", None).await;

    // ŽIVÁ cesta: neznámy kľúč `note` ⇒ reject s `unknown_field`
    rejected(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uid(0x1770),
            "txn_reconcile",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_ids": [&t1], "status": "reconciled", "note": "poznamka z vyberu"}),
        ),
        "unknown_field",
    )
    .await;
    let (st, v, _) = q_txn(&shared, &book_id, &t1);
    assert_eq!(
        (st.as_str(), v),
        ("unreconciled", 1),
        "zamietnutá operácia nesmie zmeniť ani jednu transakciu"
    );

    // tá istá operácia BEZ neznámeho kľúča MUSÍ prejsť — stráž zostala živá
    // a fix ju nezhltol
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uid(0x1771),
            "txn_reconcile",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_ids": [&t1], "status": "reconciled"}),
        ),
    )
    .await;
    let (st, v, _) = q_txn(&shared, &book_id, &t1);
    assert_eq!((st.as_str(), v), ("reconciled", 2), "platná operácia musí prejsť");
}
