#![cfg(feature = "module-finance")]
//! **F18c rez A (MYHSN-78):** perzistencia účtov a transakcií v uzle.
//!
//! Karta MYHSN-78 vyžaduje dôkazy, nie tvrdenia. Každé kritérium má test:
//! - **migrácia v3** vytvorí `fin_account`, `fin_transaction` a indexy a
//!   modul má aplikovanú verziu 3 (D-38: vlastné číslovanie modulu),
//! - **covering index**: plán dotazu na zostatok skutočne hovorí
//!   `USING COVERING INDEX` — karta sľubuje, že bez neho bol zostatok
//!   9,5 → 20,8 ms, a to sa dá overiť len na pláne,
//! - všetky vstavané typy účtov okrem historického `shares`,
//! - typ účtu je po založení nemenný,
//! - názov účtu je unikátny v knihe a po koši znova voľný,
//! - **D-56:** zostatok k dátumu zahŕňa transakciu presne v tom dátume,
//! - **D-43:** zámok výpisu zamyká minulosť **vrátane dňa zámku**,
//! - transakcia na neexistujúci účet ani na účet v koši neprejde,
//! - rolová matica 5 rolí (doc 1018 §4) pre účty aj transakcie,
//! - idempotencia replay (rovnaký `op_id` dvakrát),
//! - **rebuild z logu** vráti ten istý kontrolný súčet ako živá projekcia,
//! - `PURGE_SQL` zmaže aj účty a transakcie (D-36),
//! - kôš vylúči položku od svojho dňa, ale pred ním ju nechá hrať,
//! - **parita uzol ↔ doména:** uzlový SQL predikát súhlasí s doménovým
//!   `balance_as_of` na rovnakých položkách (stráž proti rozídeniu dvoch
//!   implementácií).
//!
//! Prečo WS a nie priamy zápis: `Store::transactional` aj
//! `Store::append_node_record_in` sú `pub(crate)`, teda z integračného testu
//! sa do logu nedá dostať inak ako klientom. To je žiaduce — test potom
//! prechádza tou istou cestou ako produkcia (gating pred `alloc_seq`).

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
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_f18a.rs`, integračné testy zdieľajú crate) --

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

/// File-based úložňa. Kontrakt **zálohy a obnovy** ju potrebuje povinne:
/// knižnica archívov je vedľa DB (`<data_dir>/finance_backups`), in-memory
/// úložňa preto vráti 503 `backup_dir_unavailable` (F18p, `backup_root`).
fn temp_store(tag: &str) -> (SharedStore, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "myhsn-f18c-d69-{}-{}",
        tag,
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dočasný adresár úložne");
    (
        Arc::new(Mutex::new(Store::open(&dir.join("myhsn.db")).unwrap())),
        dir,
    )
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-f18c-test-media")),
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
        serde_json::from_slice(&bytes).unwrap_or_else(|e| panic!("nie JSON pre {method} {path}: {e}"))
    };
    (status, json)
}

/// Platné UUID v4: tretia skupina začína `4` (verzia), štvrtá `a`
/// (variant). Uzol overuje tvar a odmietne hocjaký iný, takže syntetické
/// ID musia byť platné — inak by test nesledoval to, čo sleduje produkcia.
fn uid(i: u32) -> String {
    format!("{:08x}-0e84-41d4-a716-446655{:06x}", i, i)
}

/// Deterministické semeno z názvu. Dve knihy s rovnakou dĺžkou názvu si
/// inak založia **tú istú device kľúčovú dvojicu** a `attest_device_key`
/// spadne na `DeviceKeyTaken` — chyba, ktorá by vyzerala ako chyba kódu.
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

// --- WS klient s pipeliningom ---------------------------------------------

const RECV_TIMEOUT: Duration = Duration::from_secs(10);
type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn spawn_server() -> (SocketAddr, SharedStore) {
    let shared = store();
    let media_rt =
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-f18c-ws-media"));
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

    /// Pošli `fin.op` a vráť buď `Ack`, alebo dôvod Rejectu.
    async fn append(
        &mut self,
        seed: &[u8; 32],
        channel: ChannelId,
        op: &Value,
    ) -> Result<Ack, (u16, String)> {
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

/// Požiadaj o operáciu a **trvaj na Ack**; inak padaj s dôvodom Rejectu.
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

// --- čítanie projekcie ----------------------------------------------------

/// `p` je **pole** parametrov, nie zložený kľúč: dotaz na zostatok má tri
/// `?` a rusqlite trvá na troch viazaných hodnotách.
fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, p, |r| r.get(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
}

fn q_opt_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> Option<i64> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, p, |r| r.get::<_, Option<i64>>(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
}

fn q_text(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> Vec<String> {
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

/// Vytvor účet pomocou WS; vráti `account_id`.
///
/// Osem parametrov: WS klient, semeno, kanál, kniha, autor, číslo, typ,
/// názov. V teste to zmysel má — každé volanie opisuje jednu operáciu tak,
/// ako ju posiela klient, a rozklad na štruktúru by čitateľnosť znížil.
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

// --- testy ------------------------------------------------
/// **Meranie (G0h, D-57):** rast času zápisu a A/B covering indexu.
///
/// Dôvod: `touch_projection_meta` prepočíta **celý** kontrolný súčet pri
/// každej operácii. F18a to mala lacné (tri malé tabuľky), ale F18c prináša
/// `fin_account` a `fin_transaction`, ktoré do súčtu patria — zápis sa tým
/// stáva O(n) a dávka O(n²). Test merá skutočný priebeh, nie odhad.
/// Spúšťa sa len na vyžiadanie, lebo nie je tvrdením o správnosti.
#[tokio::test]
#[ignore]
async fn meranie_zapis_a_covering_indexu() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, _tok, seed) = book(&app, &shared, "meranie-kniha").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let acc = make_account(&mut ws, &seed, ch, &book_id, &by, 1, "checking", "Merací účet").await;

    println!("MERANIE start book={book_id} account={acc}");
    let batch = 250usize;
    let total = 2_000usize;
    let t_all = Instant::now();
    for done in (batch..=total).step_by(batch) {
        let t = Instant::now();
        for i in (done - batch)..done {
            let op = op_value(
                &uid(0x1000 + i as u32),
                "txn_create",
                &book_id,
                &by,
                now() as i64,
                json!({
                    "tx_id": uid(0x90000 + i as u32),
                    "account_id": acc,
                    "date": format!("2026-{:02}-{:02}", (i % 12) + 1, (i % 28) + 1),
                    "amount": format!("{}.{:02}", i % 1000, i % 100),
                }),
            );
            ws.send_raw(MsgType::Record, &fin_envelope(&seed, ch, &op)).await;
        }
        for i in (done - batch)..done {
            if let Err((code, reason)) = ws.read_result().await {
                panic!("položka {i} zamietnutá code={code} reason={reason}");
            }
        }
        println!(
            "MERANIE zapis n={done:5} batch={batch} cas={:8.1} ms na_beh={:8.1} ms",
            t.elapsed().as_secs_f64() * 1000.0,
            t_all.elapsed().as_secs_f64() * 1000.0
        );
    }

    // A/B covering index: 50 dotazov so indexom, potom bez neho
    let sql = finance::accounts::balance_as_of_sql();
    let timed = |label: &str| {
        let t = Instant::now();
        let mut last = None;
        for k in 0..50 {
            last = q_opt_i64(
                &shared,
                &sql,
                &[&book_id, &acc, &format!("2026-{:02}-{:02}", (k % 12) + 1, (k % 28) + 1)],
            );
        }
        println!(
            "MERANIE zostatok {label:16} 50 dotazov = {:7.2} ms (posledný súčet {last:?})",
            t.elapsed().as_secs_f64() * 1000.0
        );
    };
    // DDL indexu `fin_tx_cover`, tak ako ho uchováva SQLite — normalizované
    // rovnako ako `ddl_of` v `finance_wi469_plan_guards.rs`, aby sa dali
    // porovnať reťazce vytvorené migráciou a rekréciou.
    let fin_tx_cover_ddl = || -> String {
        q_text(
            &shared,
            "SELECT sql FROM sqlite_master WHERE type='index' AND name='fin_tx_cover'",
            &[],
        )
        .into_iter()
        .next()
        .expect("fin_tx_cover index existuje")
        .trim()
        .trim_end_matches(';')
        .trim()
        .to_string()
    };
    timed("s covering indexom");
    // Tvar indexu, ako ho sem predtým položil migračný rebríček (po V24 s `tx_id`).
    let migrated_ddl = fin_tx_cover_ddl();
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute_batch("DROP INDEX fin_tx_cover;")
            .unwrap();
    }
    timed("bez indexu");
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        // Rekrécia indexu z definície migrácie (D-37: tvar indexu má jediný
        // zdroj). Po migračnom rebríčku je `fin_tx_cover` v tvare [`MIGRATION_V24`]
        // (s `tx_id`) — rekréujeme presne tento tvar, aby druhý krok „s covering
        // indexom" meral ten istý index, ktorý sem položila migrácia, a nie
        // sopísanú kópiu, ktorá by za migráciou zaostala.
        let recreate = create_line(finance::accounts::MIGRATION_V24, "fin_tx_cover") + ";";
        s.module_conn().execute_batch(&recreate).unwrap();
    }
    // Rekréovaný index sa musí rovnať indexu, ktorý sem predtým položil
    // migračný rebríček. Stráž chytá presne tú divergenciu, ktorú karta lieči:
    // sopísaný tvar rekrécie by za migráciou zaostal a bena by meral iný index,
    // než beží v produkcii. Nie je to asercia o poradí stĺpcov — tá patrí
    // strate `d60_...`, ktorá číta migrovaný index; táto drží zhodu rekrécie
    // so zdrojom.
    assert_eq!(
        fin_tx_cover_ddl(),
        migrated_ddl,
        "rekréovaný fin_tx_cover nezodpovedá indexu z migračného rebríčka"
    );
    timed("s covering indexom");

    // rebuild na tejto dávke
    let t = Instant::now();
    let live = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &book_id).unwrap()
    };
    let rebuilt = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &book_id).unwrap()
    };
    println!(
        "MERANIE rebuild n={total} cas={:8.1} ms zhoda={}",
        t.elapsed().as_secs_f64() * 1000.0,
        rebuilt == live
    );
    assert_eq!(rebuilt, live, "rebuild sa musí rovnať živej projekcii aj pri meraní");
}

/// **Migrácia v3:** tabuľky, indexy a aplikovaná verzia modulu 3.
#[tokio::test]
async fn v3_migracia_tabulky_indexy_a_verzia_modulu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, _tok, _seed) = book(&app, &shared, "v3kniha").await;

    let names = q_text(
        &shared,
        "SELECT name FROM sqlite_master WHERE type='table' AND name IN ('fin_account','fin_transaction') ORDER BY name",
        &[],
    );
    assert_eq!(
        names,
        vec!["fin_account".to_string(), "fin_transaction".to_string()],
        "migrácia v3 musí vytvoriť obe tabuľky"
    );

    let idx = q_text(
        &shared,
        "SELECT name FROM sqlite_master WHERE type='index' AND tbl_name='fin_transaction' ORDER BY name",
        &[],
    );
    assert!(
        idx.iter().any(|i| i == "fin_tx_cover"),
        "chýba covering index fin_tx_cover: {idx:?}"
    );

    let ver = q_i64(
        &shared,
        "SELECT MAX(version) FROM module_schema WHERE module_id = 'finance' AND state = 'applied'",
        &[],
    );
    assert_eq!(
        ver, finance::FIN_SCHEMA_VERSION,
        "modul má aplikovanú verziu schémy {ver} oproti deklarovej"
    );
    // **V4** (cache súčtu, D-59): musí byť aplikovaná a stĺpec musí skutočne
    // existovať — záznam v `module_schema` bez stĺpca by bol falošný dôkaz.
    let v4 = q_i64(
        &shared,
        "SELECT COUNT(*) FROM module_schema WHERE module_id = 'finance' AND version = 4 AND state = 'applied'",
        &[],
    );
    assert_eq!(v4, 1, "migrácia V4 (checksum_version) sa musí aplikovať");
    let cols = q_text(
        &shared,
        "SELECT name FROM pragma_table_info('fin_projection_meta')",
        &[],
    );
    assert!(
        cols.iter().any(|c| c == "checksum_version"),
        "stĺpec checksum_version chýba, migrácia neprebehla: {cols:?}"
    );

    // **V5** (štítky, F18e rez 3): to isté — tabuľky musia skutočne vzniknúť.
    // Je to tu preto, lebo presne toto je miesto, kde sa láme poradie migrácií:
    // keby štítky zostali na V4, aplikovali by sa len náhodou.
    let v5 = q_i64(
        &shared,
        "SELECT COUNT(*) FROM module_schema WHERE module_id = 'finance' AND version = 5 AND state = 'applied'",
        &[],
    );
    assert_eq!(v5, 1, "migrácia V5 (štítky) sa musí aplikovať");
    let tag_tables = q_text(
        &shared,
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name IN ('fin_tag','fin_tx_tag')",
        &[],
    );
    assert_eq!(
        tag_tables.len(),
        2,
        "tabuľky štítkov chýbajú, migrácia V5 neprebehla: {tag_tables:?}"
    );

    // Rez A je **V3**, ale test nesmie tvrdiť, že V3 je najnovšia verzia —
    // ďalší rez ju posúva a tento test o tom nič nevie. Pôvodné znenie
    // `FIN_SCHEMA_VERSION == 3` sa lámal pri každom ďalšom reze; tvrdenie
    // tohto rezu je, že V3 je aplikovaná a deklarácia nie je pod ňou.
    let v3 = q_i64(
        &shared,
        "SELECT COUNT(*) FROM module_schema WHERE module_id = 'finance' AND version = 3 AND state = 'applied'",
        &[],
    );
    assert_eq!(v3, 1, "migrácia V3 (účty a transakcie) musí byť aplikovaná");
    // konštantné tvrdenie patrí do `const` bloku: vyhodnotí sa pri kompilácii
    // a nie je to test, ktorý nemože zlyhať (clippy `assertions_on_constants`)
    const _: () = assert!(
        finance::FIN_SCHEMA_VERSION >= 3,
        "deklarácia nesmie zaostať za aplikovanou V3"
    );

    // STRICT: SQLite odmietne TEXT v INTEGER stĺpci — dôkaz, že tabuľka je
    // STRICT a sumy sa nedajú uložiť ako reťazec (D-35)
    let strict = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            // '123' by SQLite do INTEGER stĺpca konvertoval — STRICT
            // odmieta text, ktorý číslom **nie je**. To je ten dôkaz.
            .execute_batch("INSERT INTO fin_transaction (book_id,tx_id,account_id,date,amount,created_at,created_by,version) VALUES ('b','t','a','2026-01-01','tri',1,'x',1)")
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default()
    };
    assert!(
        strict.contains("INTEGER"),
        "STRICT tabuľka musela odmietnuť TEXT v INTEGER stĺpci, prišlo: {strict}"
    );
    // upratovanie: test nesmie zanechať riadok, ktorý by menil ďalšie testy
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute("DELETE FROM fin_transaction WHERE book_id='b'", [])
            .unwrap();
    }
    let _ = book_id;
}

/// **Covering index** nie je tvrdenie, ale plán. Karta MYHSN-78 uvádza
// 9,5 → 20,8 ms bez neho; test stráži, že plán naozaj číta len z indexu.
#[tokio::test]
async fn v3_zostatok_pouziva_covering_index() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_book_id, _ch, _owner, _tok, _seed) = book(&app, &shared, "plan-kniha").await;

    let sql = finance::accounts::balance_as_of_sql();
    let plan = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let mut stmt = s
            .read_conn()
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        // EXPLAIN si ponechá tri `?` z pôvodného dotazu — rusqlite trvá na
        // troch viazaných hodnotách aj keď sa nevykonávajú.
        let mut rows = stmt
            .query(rusqlite::params!["b", "a", "2026-01-01"])
            .unwrap();
        let mut lines = Vec::new();
        while let Some(r) = rows.next().unwrap() {
            lines.push(r.get::<_, String>(3).unwrap());
        }
        lines.join(" | ")
    };
    assert!(
        plan.contains("USING COVERING INDEX fin_tx_cover"),
        "plán dotazu na zostatok nepoužíva covering index: {plan}"
    );
    assert!(
        !plan.contains("TABLE ACCESS TO fin_transaction"),
        "plán dopĺňa riadky z tabuľky, teda nie je covering: {plan}"
    );
}

/// EXPLAIN QUERY PLAN nad dotazom, ktorý stavia produkcia. Zdieľané dvoch
/// stráží (pôvodná `v3_zostatok_pouziva_covering_index` ostáva nedotknutá —
/// D-84). Rusqlite trvá na troch viazaných hodnotách aj keď sa nevykonávajú,
/// lebo EXPLAIN si ponechá tri `?` z pôvodného dotazu.
fn explain_plan(shared: &SharedStore, sql: &str) -> String {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let mut stmt = s
        .read_conn()
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .unwrap();
    let mut rows = stmt
        .query(rusqlite::params!["b", "a", "2026-01-01"])
        .unwrap();
    let mut lines = Vec::new();
    while let Some(r) = rows.next().unwrap() {
        lines.push(r.get::<_, String>(3).unwrap());
    }
    lines.join(" | ")
}

/// Riadok `CREATE INDEX <index> …` z migračnej konštanty, bez bodkočiarki.
/// Test ním viaže DDL, ktoré v databáze vytvorí, na **zdroj** (migračnú
/// konštantu) — nie na sopísaný reťazec stĺpcov. Inak by sa definícia indexu
/// rozšla so zdrojom a test by to nechal prejsť (D-37).
///
/// Duplikované vedľa `store`/`q_text`/`explain_plan`: integračné testy `node`
/// sú samostatné binárky a zdieľajú pomôcky kopírovaním, nie zdieľaným
/// modulom. Zdieľaný test-util modul by bol čistejší, ale je to samostatný
/// refaktor — nie dlh tejto karty.
fn create_line(migration_sql: &str, index: &str) -> String {
    migration_sql
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with(&format!("CREATE INDEX {index}")))
        .unwrap_or_else(|| panic!("konštanta neobsahuje CREATE INDEX {index}: {migration_sql}"))
        .trim_end_matches(';')
        .trim()
        .to_string()
}

/// **MYHSN-78, D-60:** rebríček `fin_tx_cover` má `status` v sebe, takže
/// odsúhlasený základ *môže* ísť tou istou pokrývajúcou cestou. Karta ale
/// ukladala kritérium len pre jeden dotaz — a práve vtedy, keď sa pridáva
/// druhý, sa na to zabudne. Stráž viaže plán na produkčnú funkciu, nie na
/// kópiu SQL v teste.
#[tokio::test]
async fn reconciled_zaklad_ide_po_covering_indexe() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_book_id, _ch, _owner, _tok, _seed) = book(&app, &shared, "plan-reconciled").await;

    let plan = explain_plan(
        &shared,
        &finance::accounts::balance_sql(finance::accounts::Basis::Reconciled),
    );
    assert!(
        plan.contains("USING COVERING INDEX fin_tx_cover"),
        "plán odsúhlaseného základu nepoužíva covering index: {plan}"
    );
    assert!(
        !plan.contains("USE TEMP B-TREE"),
        "plán odsúhlaseného základu triedi v pamäti: {plan}"
    );
    assert!(
        !plan.contains("TABLE ACCESS TO fin_transaction"),
        "plán dopĺňa riadky z tabuľky, teda nie je covering: {plan}"
    );
    // D-60 viaže aj **počet parametrov**: `LIVE_TX` siaha na `?3`, takže
    // základ nesmie pribudnúť štvrtá hodnota, inak sa test neviaže na to,
    // čo ide do produkcie. Porovnávame so základom `All`, nie s literálom,
    // lebo literál (3) sedí na počet `?` v `WHERE`, ale `LIVE_TX` pridáva
    // štvrtý výskyt `?3` — a práve ten sa meniť nesmie.
    assert_eq!(
        finance::accounts::balance_sql(finance::accounts::Basis::Reconciled)
            .matches('?')
            .count(),
        finance::accounts::balance_sql(finance::accounts::Basis::All)
            .matches('?')
            .count(),
        "základ nesmie meniť počet viazaných parametrov (D-60)"
    );
}

/// **MYHSN-78 F18c — D-60 záväzné kritérium doslovne, na jednom mieste.**
/// Karta znie: *„Index (account_id, date) musí byť covering. Záväzné kritérium
/// (D-60): `EXPLAIN QUERY PLAN` nesmie obsahovať `USE TEMP B-TREE` ani plný
/// SCAN a musí ukazovať `USING COVERING INDEX fin_tx_cover` — test to stráži.“*
/// Dvojica existujúcich stráž (`v3_zostatok_pouziva_covering_index`,
/// `reconciled_zaklad_ide_po_covering_index`) delí klauzuly medzi dva testy a
/// ani jedna nevylučuje **plný SCAN** slovom `SCAN`. Táto stráž viaže všetky
/// klauzuly naraz na produkčný SQL (`balance_sql`, nie kópiu) pre oba čítacie
/// základy a navyše štrukturálne overí, že index naozaj obsahuje `(account_id,
/// date)` v tomto poradí a všetky stĺpce, ktoré zostatok číta — teda že
/// „covering“ nie je len reťazec v pláne, ale vlastnosť definície indexu.
/// Index sám existuje od migrácie V3 (`fin_tx_cover`); test ho nepredefinuje,
/// len dokazuje, že ním zostatok skutočne ide.
#[tokio::test]
async fn d60_zostatok_plan_covering_index_bez_temp_btree_a_scanu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_book_id, _ch, _owner, _tok, _seed) = book(&app, &shared, "d60-plan").await;

    // (1) Štruktúra indexu: karta žiada `(account_id, date)`; v uzle je
    // prefix `(book_id, account_id, date)` (každý čítací dotaz je viazaný na
    // knihu — knihy sa nefederujú). Covering znamená, že index obsahuje aj
    // všetky stĺpce, ktoré zostatok číta: `amount` (sčítaný), `status`
    // (predikát základu) a `trashed_on` (predikát koša, D-59).
    // (Order rows prichádzajú v poradí stĺpcov indexu — `seq` ako stĺpec
    // tento rusqlite/SQLite build v `pragma_index_info` neexportuje, a
    // poradie výstupu pragu je definíciou poradia indexu.)
    let cols = q_text(
        &shared,
        "SELECT name FROM pragma_index_info('fin_tx_cover')",
        &[],
    );
    for col in ["book_id", "account_id", "date", "amount", "trashed_on", "status"] {
        assert!(
            cols.iter().any(|c| c == col),
            "fin_tx_cover nie je covering pre zostatok — chýba stĺpec {col}: {cols:?}"
        );
    }
    let pos = |c: &str| cols.iter().position(|x| x == c).unwrap();
    assert!(
        pos("account_id") < pos("date"),
        "karta žiada index (account_id, date) — poradie v indexe je {cols:?}"
    );

    // (2) Plán oboch produkčných dotazov: všetky klauzuly D-60 naraz.
    for basis in [
        finance::accounts::Basis::All,
        finance::accounts::Basis::Reconciled,
    ] {
        let sql = finance::accounts::balance_sql(basis);
        let plan = explain_plan(&shared, &sql);
        // Dôkaz v stope CI (D-60): karta chce plán, nie tvrdenie. Stopa
        // test jobu tak nesie doslovný riadok `EXPLAIN QUERY PLAN`.
        println!("D60 EXPLAIN [{}] {plan}", basis.as_str());
        assert!(
            plan.contains("USING COVERING INDEX fin_tx_cover"),
            "D-60: plán zostatku ({}) neukazuje USING COVERING INDEX fin_tx_cover: {plan}",
            basis.as_str()
        );
        assert!(
            !plan.contains("USE TEMP B-TREE"),
            "D-60: plán zostatku ({}) obsahuje USE TEMP B-TREE: {plan}",
            basis.as_str()
        );
        assert!(
            !plan.contains("SCAN fin_transaction"),
            "D-60: plán zostatku ({}) obsahuje plný SCAN tabuľky: {plan}",
            basis.as_str()
        );
        assert!(
            !plan.contains("TABLE ACCESS TO fin_transaction"),
            "D-60: plán zostatku ({}) dopĺňa riadky z tabuľky, teda nie je covering: {plan}",
            basis.as_str()
        );
    }
}

/// `GET .../balance?<ľubovoľný query>` — surový reťazec, aby test vyskúšal
/// aj kombinácie, ktoré `rest_balance` nevie zostaviť.
async fn rest_balance_q(
    app: &axum::Router,
    token: &str,
    accounts: &str,
    acc: &str,
    qs: &str,
) -> (StatusCode, Value) {
    call(
        app,
        Method::GET,
        &format!("{accounts}/{acc}/balance?{qs}"),
        Some(token),
        None,
    )
    .await
}

/// **MYHSN-78:** karta žiada štyri zostatky — aktuálny, odsúhlasený, k
/// dátumu, s/bez budúcich. V uzle existoval len „k dátumu“ a „bez hranice“.
/// Pridávame `basis` a `include_future`, takže test musí kontrolovať aj to,
/// že **bez parametrov** je číslo presne staré — inak by aditívna zmena
/// prelomila kontrakt FE (karta MYHSN-79 / WI 98 to číta už dnes).
#[tokio::test]
async fn rest_styri_zaklady_zostatku() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, token, _seed) = book(&app, &shared, "zaklady-kniha").await;
    let accounts = format!("/m/finance/books/{book_id}/accounts");
    let txns = format!("/m/finance/books/{book_id}/transactions");

    let (status, body) = call(
        &app,
        Method::POST,
        &accounts,
        Some(&token),
        Some(json!({"name":"Zaklady ucet","type":"checking","currency":"EUR","initial_balance":"100.00"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let acc = body["account_id"].as_str().expect("account_id").to_string();

    // štyri položky: neodsúhlasená, odsúhlasená, budúca (za hranicou), zrušená
    let posts = [
        ("2026-03-01", "10.00"),
        ("2026-03-02", "20.00"),
        ("2026-06-01", "40.00"),
        ("2026-03-03", "80.00"),
    ];
    let mut ids = Vec::new();
    for (date, amount) in posts {
        let (status, body) = call(
            &app,
            Method::POST,
            &txns,
            Some(&token),
            Some(json!({"account_id": acc, "date": date, "amount": amount})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        ids.push(body["tx_id"].as_str().expect("tx_id").to_string());
    }
    for (tx, st) in [(ids[1].as_str(), "reconciled"), (ids[3].as_str(), "void")] {
        let (status, body) = call(
            &app,
            Method::PUT,
            &format!("{txns}/{tx}"),
            Some(&token),
            Some(json!({"status": st})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    let minor = |qs: &str| {
        let app = app.clone();
        let token = token.to_string();
        let accounts = accounts.clone();
        let acc = acc.clone();
        let qs = qs.to_string();
        async move {
            let (status, body) = rest_balance_q(&app, &token, &accounts, &acc, &qs).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            body["balance_minor"]
                .as_str()
                .expect("balance_minor je retazec (D-68)")
                .parse::<i64>()
                .expect("i64")
        }
    };

    // výchozí základ = presne staré správanie: všetky ne-zrušené, bez hranice
    assert_eq!(minor("").await, 17000, "bez parametrov sa nesmie nic zmenit");
    // odsúhlasený: len 20.00
    assert_eq!(minor("basis=reconciled").await, 12000, "reconciled pocita len odsuhlase");
    // k dátumu: 10.00 + 20.00 (budúca 40.00 mimo, void 80.00 nikdy)
    assert_eq!(minor("as_of=2026-03-31").await, 13000, "hranica vratane (D-56)");
    // k dátumu vrátane budúcich
    assert_eq!(
        minor("as_of=2026-03-31&include_future=1").await,
        17000,
        "include_future prestrihne hranicu"
    );
    // kombinácia: odsúhlasený k dátumu
    assert_eq!(
        minor("as_of=2026-03-31&basis=reconciled").await,
        12000,
        "zaklad a hranica su nezavisle rozmery"
    );
    // `include_future` bez `as_of` nic nemeni — uzol nepozna dnesok (D-35)
    assert_eq!(
        minor("include_future=1").await,
        17000,
        "bez as_of je hranica ALL_TIMES, parameter nema co menit"
    );

    // odpoveď hovorí, čo sa počítalo — číslo bez základu je polovica informácie
    let (status, body) = rest_balance_q(&app, &token, &accounts, &acc, "basis=reconciled").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["basis"].as_str(), Some("reconciled"), "{body}");
    assert_eq!(body["include_future"].as_bool(), Some(false), "{body}");

    // neznámy základ je 400 s kódom, nie tichý preklad na `all`
    let (status, body) = rest_balance_q(&app, &token, &accounts, &acc, "basis=odsuhlasy").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"].as_str(), Some("invalid_basis"), "{body}");

    // dvere „zoznam“ a „detail“ musia počítať to isté čo `/balance` (defekt A)
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("{accounts}?with_balance=1&basis=reconciled"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["items"][0]["balance_minor"].as_str(),
        Some("12000"),
        "zoznam ukazuje ine cislo ako /balance: {body}"
    );
    assert_eq!(
        body["items"][0]["balance_basis"].as_str(),
        Some("reconciled"),
        "zoznam nehlasi zaklad: {body}"
    );
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("{accounts}/{acc}?basis=reconciled"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["balance_minor"].as_str(),
        Some("12000"),
        "detail ukazuje ine cislo ako /balance: {body}"
    );
}

/// **Parita uzol ↔ doména (MYHSN-78).** Doména má `BalanceBasis::ReconciledOnly`
/// od prvého rezu, uzol ho teraz počíta v SQL. Ak sa rozídu, FE uvidí iné
/// číslo v zozname a iné v detaili a žiadny test to nemusí chytiť — preto sa
/// porovnávajú obe cesty nad tými istými položkami.
#[tokio::test]
async fn parita_uzol_vs_domena_reconciled_zaklad() {
    use finance_dom::{
        AccountDraft, AccountType, BalanceBasis, BalanceQuery, Currency, CurrencyKind, Date,
        Money, Posting, PostingState, TxId,
    };

    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, _tok, seed) = book(&app, &shared, "parity-zaklad").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let acc = make_account(&mut ws, &seed, ch, &book_id, &by, 1, "checking", "Parita zaklad").await;

    // t1 neodsúhlasená, t2 odsúhlasená, t3 zrušená — žiadny kôš, aby sa
    // parita neviazala na hranicu koša (tú stráža iný test)
    for (i, (date, amount)) in [
        ("2026-05-01", "10.00"),
        ("2026-05-02", "20.00"),
        ("2026-05-03", "40.00"),
    ]
    .iter()
    .enumerate()
    {
        ok(
            &mut ws,
            &seed,
            ch,
            &op_value(
                &uuid(0x40 + i as u8),
                "txn_create",
                &book_id,
                &by,
                now() as i64,
                json!({"tx_id": uid(0x80000 + i as u32), "account_id": acc, "date": date, "amount": amount}),
            ),
        )
        .await;
    }
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x43),
            "txn_update",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": uid(0x80001), "status": "reconciled"}),
        ),
    )
    .await;
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x44),
            "txn_update",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": uid(0x80002), "status": "void"}),
        ),
    )
    .await;

    // --- doménová strana ---------------------------------------------------
    let cur = Currency::new("EUR", 2, CurrencyKind::Iso4217).unwrap();
    let money = |cents: i64| Money::new(cents, cur.clone());
    let account = AccountDraft::new(
        "Parita zaklad",
        AccountType::Checking,
        cur.clone(),
        money(0),
        Date { year: 2026, month: 1, day: 1 },
    )
    .build(finance_dom::AccountId(1), finance_dom::BookId(1), Date { year: 2026, month: 1, day: 1 })
    .expect("účet v doméne");
    let d = |s: &str| Date {
        year: s[0..4].parse().unwrap(),
        month: s[5..7].parse().unwrap(),
        day: s[8..10].parse().unwrap(),
    };
    let postings = vec![
        Posting { tx: TxId(1), date: d("2026-05-01"), amount: money(1000), state: PostingState::Active, future: false, reconciled: false },
        Posting { tx: TxId(2), date: d("2026-05-02"), amount: money(2000), state: PostingState::Active, future: false, reconciled: true },
        Posting { tx: TxId(3), date: d("2026-05-03"), amount: money(4000), state: PostingState::Void, future: false, reconciled: false },
    ];

    let dom_all = finance_dom::project(
        &account,
        &postings,
        BalanceQuery { as_of: None, include_future: false, basis: BalanceBasis::All },
    )
    .unwrap();
    let dom_rec = finance_dom::project(
        &account,
        &postings,
        BalanceQuery {
            as_of: None,
            include_future: false,
            basis: BalanceBasis::ReconciledOnly,
        },
    )
    .unwrap();

    // --- uzlová strana (SQL, nie REST — REST je na tom vyššie) --------------
    let node_all = q_opt_i64(
        &shared,
        &finance::accounts::balance_sql(finance::accounts::Basis::All),
        &[&book_id, &acc, &finance::ALL_TIMES],
    )
    .unwrap_or(0);
    let node_rec = q_opt_i64(
        &shared,
        &finance::accounts::balance_sql(finance::accounts::Basis::Reconciled),
        &[&book_id, &acc, &finance::ALL_TIMES],
    )
    .unwrap_or(0);

    assert_eq!(
        dom_all.amount_minor, node_all,
        "parita All zlyhala (uzol {node_all}, doména {})",
        dom_all.amount_minor
    );
    assert_eq!(
        dom_rec.amount_minor, node_rec,
        "parita Reconciled zlyhala (uzol {node_rec}, doména {})",
        dom_rec.amount_minor
    );
    assert_eq!(node_rec, 2000, "odsúhlasený základ neznamená len 20.00");
}

/// Všetkých sedem vstavaných typov prejde; historický `shares` nie.
#[tokio::test]
async fn ucty_vsetkych_vstavanych_typov_a_shares_odmietnuty() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, _tok, seed) = book(&app, &shared, "typy-kniha").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);

    for (i, ty) in finance::accounts::ACCOUNT_TYPES.iter().enumerate() {
        let id = make_account(&mut ws, &seed, ch, &book_id, &by, (i + 1) as u8, ty, &format!("ucet-{ty}")).await;
        let stored = q_text(
            &shared,
            "SELECT type FROM fin_account WHERE book_id = ?1 AND account_id = ?2",
            &[&book_id, &id],
        );
        assert_eq!(stored, vec![ty.to_string()], "typ {ty} sa neuložil správne");
    }

    rejected(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x30),
            "account_create",
            &book_id,
            &by,
            now() as i64,
            json!({"account_id": uuid(0x31), "name": "historicky", "type": "shares", "currency": "EUR"}),
        ),
        "historical_type",
    )
    .await;
}

/// Typ účtu je po založení nemenný (doména: `TypeImmutable`).
#[tokio::test]
async fn typ_uctu_sa_neda_zmenit() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, _tok, seed) = book(&app, &shared, "typ-nemenne").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let acc = make_account(&mut ws, &seed, ch, &book_id, &by, 1, "checking", "bežný").await;

    rejected(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x40),
            "account_update",
            &book_id,
            &by,
            now() as i64,
            json!({"account_id": acc, "type": "loan"}),
        ),
        "type_immutable",
    )
    .await;

    // potvrdenie rovnakého typu nie je zmena — prejde
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x41),
            "account_update",
            &book_id,
            &by,
            now() as i64,
            json!({"account_id": acc, "type": "checking", "position": 3}),
        ),
    )
    .await;
    let pos = q_i64(
        &shared,
        "SELECT position FROM fin_account WHERE book_id = ?1 AND account_id = ?2",
        &[&book_id, &acc],
    );
    assert_eq!(pos, 3, "position sa mal zmeniť");
}

/// Názov je unikátny v rámci knihy; po koši je znova voľný
/// (partial unique index `fin_account_name_live`).
#[tokio::test]
async fn nazov_uctu_unikatny_a_po_kosi_znova_volny() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, _tok, seed) = book(&app, &shared, "nazvy-kniha").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let first = make_account(&mut ws, &seed, ch, &book_id, &by, 1, "cash", "Hotovosť").await;

    rejected(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x50),
            "account_create",
            &book_id,
            &by,
            now() as i64,
            json!({"account_id": uuid(0x51), "name": "Hotovosť", "type": "checking", "currency": "EUR"}),
        ),
        "duplicate_name",
    )
    .await;

    // účet v inej knihe s rovnakým názvom prejde (unikátnosť je per-kniha)
    let (book2, ch2, owner2, _t2, seed2) = book(&app, &shared, "druha-kniha").await;
    ok(
        &mut ws,
        &seed2,
        ch2,
        &op_value(
            &uuid(0x52),
            "account_create",
            &book2,
            &to_hex(&owner2),
            now() as i64,
            json!({"account_id": uuid(0x53), "name": "Hotovosť", "type": "cash", "currency": "EUR"}),
        ),
    )
    .await;

    // do koša → ten istý názov znova prejde
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x54),
            "account_trash",
            &book_id,
            &by,
            now() as i64,
            json!({"account_id": first, "trashed_on": "2026-01-05"}),
        ),
    )
    .await;
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x55),
            "account_create",
            &book_id,
            &by,
            now() as i64,
            json!({"account_id": uuid(0x56), "name": "Hotovosť", "type": "checking", "currency": "EUR"}),
        ),
    )
    .await;
}

/// **D-56:** zostatok k dátumu X obsahuje aj transakciu presne dňa X.
#[tokio::test]
async fn zostatok_k_datumu_vratane_hranice_d56() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, _tok, seed) = book(&app, &shared, "d56-kniha").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let acc = make_account(&mut ws, &seed, ch, &book_id, &by, 1, "checking", "D56 účet").await;

    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x60),
            "txn_create",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": uuid(0x61), "account_id": acc, "date": "2026-06-15", "amount": "12.34"}),
        ),
    )
    .await;

    let sum = |as_of: &str| -> Option<i64> {
        q_opt_i64(
            &shared,
            &finance::accounts::balance_as_of_sql(),
            &[&book_id, &acc, &as_of.to_string()],
        )
    };
    // deň presne na hranici = ZAHRNUTÝ (12.34 EUR = 1234 centov)
    assert_eq!(sum("2026-06-15"), Some(1234), "D-56: deň X musí byť vrátane");
    assert_eq!(sum("2026-06-14"), None, "deň pred hranicou nesmie obsahovať nič");
    assert_eq!(sum("2026-06-16"), Some(1234), "deň po hranici obsahuje");
}

/// **D-43:** zámok zamyká minulosť **vrátane dňa zámku**. Test je na presnej
/// hranici, lebo mimo nej by chyba `<=` vs `<` neprejavila.
#[tokio::test]
async fn zamok_vypisu_zamyka_vratane_dna_d43() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, _tok, seed) = book(&app, &shared, "d43-kniha").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let acc = make_account(&mut ws, &seed, ch, &book_id, &by, 1, "checking", "Zamknutý").await;

    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x70),
            "account_update",
            &book_id,
            &by,
            now() as i64,
            json!({"account_id": acc, "lock_from": "2026-06-30"}),
        ),
    )
    .await;

    // deň zámku = ZAMKNUTÝ (vrátane)
    rejected(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x71),
            "txn_create",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": uuid(0x72), "account_id": acc, "date": "2026-06-30", "amount": "1.00"}),
        ),
        "statement_locked",
    )
    .await;
    // deň pred zámkom = zamknutý tiež
    rejected(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x73),
            "txn_create",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": uuid(0x74), "account_id": acc, "date": "2026-06-29", "amount": "1.00"}),
        ),
        "statement_locked",
    )
    .await;
    // deň PO zámku = voľný
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x75),
            "txn_create",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": uuid(0x76), "account_id": acc, "date": "2026-07-01", "amount": "1.00"}),
        ),
    )
    .await;

    // zmena existujúcej transakcie v zamknutej minulosti je tiež zakázaná:
    // založíme účet bez zámku, zapíšeme, zamkneme a skúsime menuť
    let acc2 = make_account(&mut ws, &seed, ch, &book_id, &by, 2, "cash", "Zámok neskôr").await;
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x77),
            "txn_create",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": uuid(0x78), "account_id": acc2, "date": "2026-03-10", "amount": "5.00"}),
        ),
    )
    .await;
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x79),
            "account_update",
            &book_id,
            &by,
            now() as i64,
            json!({"account_id": acc2, "lock_from": "2026-03-10"}),
        ),
    )
    .await;
    rejected(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x7a),
            "txn_update",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": uuid(0x78), "amount": "6.00"}),
        ),
        "statement_locked",
    )
    .await;
}

/// Transakcia na neexistujúci účet ani na účet v koši nesmie vzniknúť.
#[tokio::test]
async fn transakcia_na_neexistujuci_ucet_a_v_kosi() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, _tok, seed) = book(&app, &shared, "ucet-neexistuje").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);

    rejected(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x80),
            "txn_create",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": uuid(0x81), "account_id": uuid(0x82), "date": "2026-01-01", "amount": "1.00"}),
        ),
        "account_not_found",
    )
    .await;

    let acc = make_account(&mut ws, &seed, ch, &book_id, &by, 1, "cash", "Do koša").await;
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x83),
            "account_trash",
            &book_id,
            &by,
            now() as i64,
            json!({"account_id": acc, "trashed_on": "2026-02-01"}),
        ),
    )
    .await;
    rejected(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x84),
            "txn_create",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": uuid(0x85), "account_id": acc, "date": "2026-02-05", "amount": "1.00"}),
        ),
        "account_not_found",
    )
    .await;
}

/// Rolová matica doc 1018 §4: účty spravuje Vlastník/Správca, transakcie
/// zapisuje aj Účtovník a Člen, Čitateľ nikdy.
#[tokio::test]
async fn matica_rol_ucty_a_transakcie() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, owner_token, owner_seed) = book(&app, &shared, "roles-kniha").await;

    let mut members = Vec::new();
    for role in ["accountant", "member", "reader"] {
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
    let acc = make_account(&mut ws, &owner_seed, ch, &book_id, &to_hex(&owner), 1, "checking", "Účet matice").await;

    // ID musia byť unikátne pre každú rolí: „member“ a „reader“ majú rovnakú
    // dĺžku, a keby zdieľali `op_id`, druhá operácia by bola **idempotentný
    // replay** — ten zámierne obchádza kontrolu rolí (D-35) a test by
    // nesledoval to, čo tvrdí.
    for (n, (role, _id, seed)) in members.iter().enumerate() {
        let k = 0x100 + n as u32;
        let txn = op_value(
            &uid(k),
            "txn_create",
            &book_id,
            &to_hex(_id),
            now() as i64,
            json!({"tx_id": uid(0x200 + n as u32), "account_id": acc, "date": "2026-05-05", "amount": "2.00"}),
        );
        let acct = op_value(
            &uid(0x300 + n as u32),
            "account_create",
            &book_id,
            &to_hex(_id),
            now() as i64,
            json!({"account_id": uid(0x400 + n as u32), "name": format!("ucet-{role}"), "type": "cash", "currency": "EUR"}),
        );
        match *role {
            "reader" => {
                rejected(&mut ws, seed, ch, &txn, "not_member").await;
                rejected(&mut ws, seed, ch, &acct, "not_manager").await;
            }
            "member" => {
                ok(&mut ws, seed, ch, &txn).await;
                rejected(&mut ws, seed, ch, &acct, "not_manager").await;
            }
            "accountant" => {
                ok(&mut ws, seed, ch, &txn).await;
                rejected(&mut ws, seed, ch, &acct, "not_manager").await;
            }
            other => unreachable!("{other}"),
        }
    }
}

/// **Idempotencia (D-35):** rovnaký `op_id` dvakrát = jeden efekt.
#[tokio::test]
async fn idempotencia_replay_druha_aplikacia_nemeni_stav() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, _tok, seed) = book(&app, &shared, "idem-kniha").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let acc = make_account(&mut ws, &seed, ch, &book_id, &by, 1, "checking", "Idempotencia").await;

    let op = op_value(
        &uuid(0xe0),
        "txn_create",
        &book_id,
        &by,
        now() as i64,
        json!({"tx_id": uuid(0xe1), "account_id": acc, "date": "2026-04-04", "amount": "7.00"}),
    );
    ok(&mut ws, &seed, ch, &op).await;
    // druhé odoslanie tej istej operácie (rovnaký `op_id`)
    ok(&mut ws, &seed, ch, &op).await;

    let rows = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1",
        &[&book_id],
    );
    assert_eq!(rows, 1, "replay nesmie vytvoriť druhý riadok");
    let ver = q_i64(
        &shared,
        "SELECT version FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
        &[&book_id, &uuid(0xe1)],
    );
    assert_eq!(ver, 1, "replay nesmie navýšiť verziu");
    let sum = q_opt_i64(
        &shared,
        &finance::accounts::balance_as_of_sql(),
        &[&book_id, &acc, &"2026-12-31".to_string()],
    );
    assert_eq!(sum, Some(700), "replay nesmie zdvojnásobiť sumu");
}

/// **Rebuild z logu (D-35):** živá projekcia a prehratie logu od nuly musia
/// dať ten istý kontrolný súčet. Meriame aj čas, lebo karta dáva cieľ
/// „plný rebuild 30 s“.
#[tokio::test]
async fn rebuild_z_logu_dava_ten_isty_checksum() {
    // 1 000, nie 5 000: zápis aj rebuild sú dnes **kvadratické** (každá
    // operácia prepočíta celý kontrolný súčet — `touch_projection_meta`),
    // takže 5 000 by v CI stálo ~minútu. Meranie na 2 000 je v
    // `meranie_zapis_a_covering_indexu` a číslo pre 5 000 je v MR.
    let n = rebuild_fixture(1_000).await;
    assert!(n, "rebuild na 1 000 transakciách");
}

/// **Kritérium karty MYHSN-78: 50 000 riadkov a rebuild ≤ 30 s.**
///
/// Pred D-59 sa toto spustiť nedalo — zápis aj rebuild boli kvadratické
/// (extrapolácia ~75 minút zápisu). Po D-59 je rebuild **lineárny**:
/// namerané na `075bad7` (x86 runner, 2026-11-20, teplý cache)
/// **write 290,41 s** (50 000 operácií cez WS, teda vrátane prepravnej
/// réžie ~5,8 ms/op) a **rebuild 2,77 s**. Kontrolný súčet po rebuildе sa
/// rovná živému — to je to podstatné, nie čas.
///
/// Trvá ~5 minút, preto je `#[ignore]` a v CI sa nespúšťa. Milisekundy nie
/// sú záväzné kritérium (D-60) — to, že rebuild je O(n) a nie O(n²), drží
/// test `f18c_zapis_nepocita_sucet_meranie_o1` a tento test je len jeho
/// dôkaz vo veľkosti, ktorú vyžaduje karta.
#[tokio::test]
#[ignore]
async fn rebuild_z_logu_50k() {
    let ok = rebuild_fixture(50_000).await;
    assert!(ok);
}

async fn rebuild_fixture(n: usize) -> bool {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, owner_token, seed) = book(&app, &shared, "rebuild-kniha").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);

    // účet
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x01),
            "account_create",
            &book_id,
            &by,
            now() as i64,
            json!({"account_id": uuid(0x02), "name": "Rebuild účet", "type": "checking", "currency": "EUR"}),
        ),
    )
    .await;

    // N transakcií pipelínou: pošleme, potom čítame N ackov
    let t_write = Instant::now();
    for i in 0..n {
        let op = op_value(
            &uid(0x1000 + i as u32),
            "txn_create",
            &book_id,
            &by,
            now() as i64,
            json!({
                "tx_id": uid(0x90000 + i as u32),
                "account_id": uuid(0x02),
                "date": format!("2026-{:02}-{:02}", (i % 12) + 1, (i % 28) + 1),
                "amount": format!("{}.{:02}", i % 1000, i % 100),
            }),
        );
        ws.send_raw(MsgType::Record, &fin_envelope(&seed, ch, &op)).await;
        // **Drén:** každých 1 000 správ prečítame ich acká. Poslať 50 000
        // správ a čítať až na konci znamená, že sa zaplní write buffer uzla
        // (uzol chce poslať acká, ktoré nik nečíta) a obe strany sa zaseknú.
        // Bez tohto sa meranie na 50 000 vôbec nedá spustiť — visí, nie je
        // pomalé.
        if (i + 1) % 1_000 == 0 {
            for k in 0..1_000 {
                match ws.read_result().await {
                    Ok(_) => {}
                    Err((code, reason)) => {
                        panic!("položka {} zamietnutá code={code} reason={reason}", i - 999 + k)
                    }
                }
            }
        }
    }
    let done = n - n % 1_000;
    for i in done..n {
        match ws.read_result().await {
            Ok(_) => {}
            Err((code, reason)) => panic!("položka {i} zamietnutá code={code} reason={reason}"),
        }
    }
    let write_secs = t_write.elapsed().as_secs_f64();

    let live = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &book_id).unwrap()
    };

    // falzifikuj meta — rebuild ich musí prepísať
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute(
                "UPDATE fin_projection_meta SET projection_version = 0, checksum = 'falošna' WHERE book_id = ?1",
                rusqlite::params![book_id.as_str()],
            )
            .unwrap();
    }

    let t_rebuild = Instant::now();
    let rebuilt = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &book_id).unwrap()
    };
    let rebuild_secs = t_rebuild.elapsed().as_secs_f64();

    let rows = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1",
        &[&book_id],
    );
    let sum = q_opt_i64(
        &shared,
        &finance::accounts::balance_as_of_sql(),
        &[&book_id, &uuid(0x02), &"2026-12-31".to_string()],
    );

    println!(
        "REBUILD n={n} rows={rows} sum={sum:?} write={write_secs:.2}s rebuild={rebuild_secs:.2}s"
    );
    assert_eq!(rows as usize, n, "všetky položky musia byť v projekcii");
    assert_eq!(rebuilt, live, "rebuild z logu = živá projekcia (D-35)");

    let (status, detail) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}"),
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["checksum"].as_str().unwrap(), live);
    assert_eq!(
        detail["projection_version"],
        json!(finance::FIN_PROJECTION_VERSION),
        "rebuild prepíše projection_version"
    );
    true
}

/// Zostatky všetkých účtov k 31. 12. 2026 ako `(account_id, SUM)` —
/// per-účet porovnanie, nie len jeden súčet celého denníka.
fn all_balances(shared: &SharedStore, book_id: &str, accounts: &[String]) -> Vec<(String, Option<i64>)> {
    let sql = finance::accounts::balance_as_of_sql();
    accounts
        .iter()
        .map(|a| {
            (
                a.clone(),
                q_opt_i64(shared, &sql, &[&book_id, a, &"2026-12-31".to_string()]),
            )
        })
        .collect()
}

/// **D-35 povinnosť: rebuild z logu vo veľkom, beží v CI** (karta MYHSN-78,
/// ADR D-35 — dokument 968). Projekcia sa musí dať znova postaviť z
/// podpísaného logu a výsledok sa musí rovnať priebežnému stavu: kontrolný
/// súčet, **per-účet zostatky** aj počty riadkov.
///
/// **Skutočný počet operácií: 50 000** (20 `account_create` + 49 980
/// `txn_create`), plus 100 replayov na dôkaz idempotencie. To je presne
/// záväzok ADR D-35 — nie kompromis.
///
/// Namerané na resultante `origin/main` + tento test (debug build, i7-12700F),
/// riadok `D35-REBUILD` z tohto testu:
///
/// | operácií | write | rebuild | spolu |
/// |---|---|---|---|
/// | 10 000 | 66,75 s | 0,78 s | 68,4 s |
/// | 20 000 | 134,34 s | 1,56 s | 136,8 s |
/// | **50 000** | **338,40 s** | **3,98 s** | **343,3 s** |
///
/// Zápis je **lineárny** (~6,7 ms na operáciu, WS preprava domínuje), rebuild
/// tiež (~0,08 ms/op). Kvadratické prepočítavanie súčtu odstránil D-59
/// (lenivý súčet, MR !38) — rebuild už nie je faktorom.
///
/// Prečo 50 000 a nie 10 000: prvá verzia tohto testu si sama stanovila
/// rozpočet ~90 s a preto zvolila 10 000, pričom v komentári uvádzala, že
/// 50 000 by trvalo ~5 minút. To nie je prekážka — brána `test` na maine
/// trvá 109 s a má `timeout: 30m`, takže 343 s je v pohode. Rozpočet 90 s
/// bol vlastný výmysel, nie pravidlo CI, a zbytočne nechal D-35 otvorené.
///
/// Čo test dokazuje, v poradí:
/// 1. 50 000 operácií prejde WS produkčnou cestou a priebežná projekcia
///    sedí (počty riadkov, per-účet zostatky, súčet),
/// 2. **idempotencia:** 100 operácií pošleme druhýkrát (rovnaký `op_id`) —
///    žiadny druhý riadok, žiadna zmena zostatkov, súčtu ani markerov
///    `fin_applied_op`,
/// 3. **rebuild z logu** (po zfalzovaní meta) vráti ten istý súčet, tie
///    isté per-účet zostatky, rovnaké počty riadkov aj markerov — a log
///    obsahuje aj duplikáty, takže rebuild preukázateľne pracuje s
///    idempotenciou, nie s náhodnou zhodou,
/// 4. REST detail knihy po rebuilde hlási obnovený súčet a verziu projekcie.
#[tokio::test]
async fn rebuild_z_logu_50k_d35() {
    const N_ACCOUNTS: usize = 20;
    const N_TX: usize = 49_980;
    const N_OPS: usize = N_ACCOUNTS + N_TX;
    const N_REPLAY: usize = 100;

    let t_total = Instant::now();
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, owner_token, seed) = book(&app, &shared, "d35-rebuild-kniha").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);

    // --- 1) kniha: 20 účtov a 9 980 transakcií, pipelínou cez WS ---------
    let types = ["cash", "checking", "credit_card", "loan", "term_deposit"];
    let accounts: Vec<String> = (0..N_ACCOUNTS)
        .map(|i| uid(0x0002_0000 + i as u32))
        .collect();
    for (i, acc) in accounts.iter().enumerate() {
        let op = op_value(
            &uid(0x0001_0000 + i as u32),
            "account_create",
            &book_id,
            &by,
            now() as i64,
            json!({
                "account_id": acc,
                "name": format!("D35 ucet {i:02}"),
                "type": types[i % types.len()],
                "currency": "EUR",
            }),
        );
        ws.send_raw(MsgType::Record, &fin_envelope(&seed, ch, &op)).await;
    }
    for i in 0..N_ACCOUNTS {
        if let Err((code, reason)) = ws.read_result().await {
            panic!("account_create {i} zamietnutý code={code} reason={reason}");
        }
    }

    // deterministická generácia: rovnaká funkcia pre pôvodný zápis aj replay
    let txn_op = |j: usize| -> Value {
        op_value(
            &uid(0x0010_0000 + j as u32),
            "txn_create",
            &book_id,
            &by,
            now() as i64,
            json!({
                "tx_id": uid(0x0020_0000 + j as u32),
                "account_id": accounts[j % N_ACCOUNTS],
                "date": format!("2026-{:02}-{:02}", (j % 12) + 1, (j % 28) + 1),
                // mix znamienok: každá tretia transakcia je záporná
                "amount": if j % 3 == 2 {
                    format!("-{}.{:02}", (j % 900) + 1, j % 100)
                } else {
                    format!("{}.{:02}", j % 1000, j % 100)
                },
            }),
        )
    };

    let t_write = Instant::now();
    for j in 0..N_TX {
        ws.send_raw(MsgType::Record, &fin_envelope(&seed, ch, &txn_op(j)))
            .await;
        // **Drén** (zhodné s `rebuild_fixture` po MYHSN-78): každých 1 000
        // správ prečítame ich acká — poslať N naraz a čítať až na konci
        // zaplní write buffer uzla a test visí, nie je pomalý.
        if (j + 1) % 1_000 == 0 {
            for k in 0..1_000 {
                if let Err((code, reason)) = ws.read_result().await {
                    panic!("txn {} zamietnutý code={code} reason={reason}", j - 999 + k);
                }
            }
        }
    }
    for j in (N_TX - N_TX % 1_000)..N_TX {
        if let Err((code, reason)) = ws.read_result().await {
            panic!("txn {j} zamietnutý code={code} reason={reason}");
        }
    }
    let write_secs = t_write.elapsed().as_secs_f64();

    // --- 2) priebežný stav: súčet, per-účet zostatky, počty, markery -----
    let live_checksum = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &book_id).unwrap()
    };
    let live_balances = all_balances(&shared, &book_id, &accounts);
    let live_tx = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1",
        &[&book_id],
    );
    let live_acc = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_account WHERE book_id = ?1",
        &[&book_id],
    );
    let live_applied = q_i64(&shared, "SELECT COUNT(*) FROM fin_applied_op", &[]);
    assert_eq!(live_tx as usize, N_TX, "všetky transakcie v priebežnej projekcii");
    assert_eq!(live_acc as usize, N_ACCOUNTS, "všetky účty v priebežnej projekcii");
    assert!(
        live_balances.iter().all(|(_, b)| b.is_some()),
        "každý účet má aspoň jednu transakciu → zostatok je čitateľný"
    );
    {
        // zostatky musia byť navzájom rôzne: rozloženie cez `j % N_ACCOUNTS`
        // nie je náhodné a rebuild, ktorý by položky nahodil na jeden účet,
        // sa týmto nedá maskovať
        let mut sums: Vec<i64> = live_balances.iter().map(|(_, b)| b.unwrap()).collect();
        sums.sort();
        sums.dedup();
        assert_eq!(sums.len(), N_ACCOUNTS, "per-účet zostatky sú navzájom rôzne");
    }

    // --- 3) idempotencia: 100 operácií druhýkrát s rovnakým `op_id` ------
    for k in 0..N_REPLAY {
        ok(&mut ws, &seed, ch, &txn_op(k * (N_TX / N_REPLAY))).await;
    }
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1",
            &[&book_id]
        ),
        live_tx,
        "replay nesmie pridať druhý riadok"
    );
    assert_eq!(
        all_balances(&shared, &book_id, &accounts),
        live_balances,
        "replay nesmie zmeniť per-účet zostatky"
    );
    assert_eq!(
        finance::book_checksum(shared.lock().unwrap_or_else(|p| p.into_inner()).read_conn(), &book_id)
            .unwrap(),
        live_checksum,
        "replay nesmie zmeniť kontrolný súčet"
    );
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_applied_op", &[]),
        live_applied,
        "replay nesmie pridať marker do fin_applied_op"
    );

    // --- 4) falzifikuj meta — rebuild ich musí prepísať ------------------
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute(
                "UPDATE fin_projection_meta SET projection_version = 0, checksum = 'falošna' WHERE book_id = ?1",
                rusqlite::params![book_id.as_str()],
            )
            .unwrap();
    }

    // --- 5) rebuild z logu a porovnanie s priebežným stavom --------------
    let t_rebuild = Instant::now();
    let rebuilt = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &book_id).unwrap()
    };
    let rebuild_secs = t_rebuild.elapsed().as_secs_f64();

    assert_eq!(rebuilt, live_checksum, "rebuild z logu = priebežný súčet (D-35)");
    assert_eq!(
        all_balances(&shared, &book_id, &accounts),
        live_balances,
        "rebuild z logu = per-účet zostatky priebežného stavu (D-35)"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1",
            &[&book_id]
        ),
        live_tx,
        "rebuild nesmie stratiť ani zdvojiť transakciu"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_account WHERE book_id = ?1",
            &[&book_id]
        ),
        live_acc,
        "rebuild nesmie stratiť účet"
    );
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_applied_op", &[]),
        live_applied,
        "rebuild obnoví presne tú istú množinu markerov idempotencie"
    );

    // --- 6) REST detail po rebuilde hlási obnovený súčet ------------------
    let (status, detail) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}"),
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["checksum"].as_str().unwrap(), live_checksum);
    assert_eq!(
        detail["projection_version"],
        json!(finance::FIN_PROJECTION_VERSION),
        "rebuild prepíše projection_version"
    );

    println!(
        "D35-REBUILD ops={N_OPS} (ucty={N_ACCOUNTS}, tx={N_TX}, replay={N_REPLAY}) \
         write={write_secs:.2}s rebuild={rebuild_secs:.2}s total={:.2}s",
        t_total.elapsed().as_secs_f64()
    );
}

/// **D-36:** purge zmaže dáta modulu vrátane účtov a transakcií.
#[tokio::test]
async fn purge_zmaze_aj_ucty_a_transakcie() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, _tok, seed) = book(&app, &shared, "purge-kniha").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let acc = make_account(&mut ws, &seed, ch, &book_id, &by, 1, "cash", "Purge účet").await;
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0xf0),
            "txn_create",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": uuid(0xf1), "account_id": acc, "date": "2026-01-10", "amount": "3.00"}),
        ),
    )
    .await;

    let before = q_i64(&shared, finance::COUNT_SQL, &[]);
    assert!(before >= 5, "pred purge musia byť dáta: {before}");

    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute_batch(finance::PURGE_SQL)
            .unwrap();
    }
    let after = q_i64(&shared, finance::COUNT_SQL, &[]);
    assert_eq!(after, 0, "purge musí zmazať aj fin_account a fin_transaction");
}

/// **Kôš:** položka je von od svojho dňa, pred ním sa počíta. Toto je
/// carve-out z D-56 a **zhoduje s doménou** (`counts_in`: `date < trashed_on`).
#[tokio::test]
async fn kos_vyluci_polozku_od_svojho_dna() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, _tok, seed) = book(&app, &shared, "kos-kniha").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let acc = make_account(&mut ws, &seed, ch, &book_id, &by, 1, "checking", "Koš účet").await;
    let tx = uuid(0x11);
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x12),
            "txn_create",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": tx, "account_id": acc, "date": "2026-03-10", "amount": "9.00"}),
        ),
    )
    .await;

    let sum = |as_of: &str| {
        q_opt_i64(
            &shared,
            &finance::accounts::balance_as_of_sql(),
            &[&book_id, &acc, &as_of.to_string()],
        )
    };
    assert_eq!(sum("2026-03-20"), Some(900), "pred košom sa položka počíta");

    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x13),
            "txn_delete",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": tx, "trashed_on": "2026-03-15"}),
        ),
    )
    .await;
    assert_eq!(sum("2026-03-14"), Some(900), "pred dňom koša stále hrá");
    assert_eq!(sum("2026-03-15"), None, "od dňa koša už nehraje (vylúčený deň)");
    assert_eq!(sum("2026-03-16"), None, "po dni koša nehraje");

    // mäzké zmazanie: riadok je stále v tabuľke (log sa neprepisuje)
    let rows = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1",
        &[&book_id],
    );
    assert_eq!(rows, 1, "mäzké zmazanie nesmie zmazať riadok (D-35)");
}

/// **Parita uzol ↔ doména.** Uzol má vlastný SQL predikát, doména vlastnú
/// funkciu `counts_in`. Ak sa rozídu, zostatky sa rozídu ticho a nikto to
/// nenájde. Test porovná obidva na rovnakých položkách.
#[tokio::test]
async fn parita_uzol_vs_domena_hranice_a_kos() {
    use finance_dom::{
        AccountDraft, AccountType, BalanceQuery, Currency, CurrencyKind, Date, Money, Posting,
        PostingState, TxId,
    };

    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, _tok, seed) = book(&app, &shared, "parity-kniha").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let acc = make_account(&mut ws, &seed, ch, &book_id, &by, 1, "checking", "Parita účet").await;

    // položky: aktívna pred hranicou, aktívna na hranici, aktívna po hranici,
    // zrušená (void), odložená do koša pred hranicou
    let cases: [(&str, &str, &str); 5] = [
        ("t1", "2026-05-01", "10.00"),
        ("t2", "2026-06-01", "20.00"),
        ("t3", "2026-07-01", "30.00"),
        ("t4", "2026-05-15", "40.00"),
        ("t5", "2026-05-20", "50.00"),
    ];
    for (i, (_name, date, amount)) in cases.iter().enumerate() {
        ok(
            &mut ws,
            &seed,
            ch,
            &op_value(
                &uid(0x20 + i as u32),
                "txn_create",
                &book_id,
                &by,
                now() as i64,
                json!({"tx_id": uid(0x80000 + i as u32), "account_id": acc, "date": date, "amount": amount}),
            ),
        )
        .await;
    }
    // t4 = void (status void sa do zostatku nepočíta ani v doméne)
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x3a),
            "txn_update",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": uid(0x80003), "status": "void"}),
        ),
    )
    .await;
    // t5 = koš od 2026-05-25
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x3b),
            "txn_delete",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": uid(0x80004), "trashed_on": "2026-05-25"}),
        ),
    )
    .await;

    // --- doménová strana -------------------------------------------------
    let cur = Currency::new("EUR", 2, CurrencyKind::Iso4217).unwrap();
    // `Currency` nie je `Copy` — uzatvorenie drži vlastnú kópiu, aby sa
    // mena nedala spotrebovať prvým použitím.
    let money = |cents: i64| Money::new(cents, cur.clone());
    let account = AccountDraft::new(
        "Parita účet",
        AccountType::Checking,
        cur.clone(),
        money(0),
        Date { year: 2026, month: 1, day: 1 },
    )
    .build(finance_dom::AccountId(1), finance_dom::BookId(1), Date { year: 2026, month: 1, day: 1 })
    .expect("účet v doméne");

    let d = |s: &str| Date {
        year: s[0..4].parse().unwrap(),
        month: s[5..7].parse().unwrap(),
        day: s[8..10].parse().unwrap(),
    };
    let postings = vec![
        Posting { tx: TxId(1), date: d("2026-05-01"), amount: money(1000), state: PostingState::Active, future: false, reconciled: false },
        Posting { tx: TxId(2), date: d("2026-06-01"), amount: money(2000), state: PostingState::Active, future: false, reconciled: false },
        Posting { tx: TxId(3), date: d("2026-07-01"), amount: money(3000), state: PostingState::Active, future: false, reconciled: false },
        Posting { tx: TxId(4), date: d("2026-05-15"), amount: money(4000), state: PostingState::Void, future: false, reconciled: false },
        Posting { tx: TxId(5), date: d("2026-05-20"), amount: money(5000), state: PostingState::Trashed { trashed_on: d("2026-05-25") }, future: false, reconciled: false },
    ];

    for as_of in ["2026-05-24", "2026-05-25", "2026-06-01", "2026-12-31"] {
        let dom = finance_dom::balance_as_of(&account, &postings, d(as_of)).unwrap();
        let node_sum = q_opt_i64(
            &shared,
            &finance::accounts::balance_as_of_sql(),
            &[&book_id, &acc, &as_of.to_string()],
        )
        .unwrap_or(0);
        assert_eq!(
            dom.amount_minor,
            node_sum,
            "parita uzol ↔ doména zlyhala k dátumu {as_of} (uzol {node_sum}, doména {})",
            dom.amount_minor
        );
    }
    let _ = BalanceQuery::current();
}

/// **MYHSN-78: metadata účtu.** Karta menuje číslo účtu, obľúbenosť, ikonu a
/// dátum počiatočného zostatku — uzol ich nikdy neuchovával, takže si ich FE
/// držal v lokálnom nastavení. Pri knihe, ktorá sa synchronizuje medzi
/// uzlami, je to rozpad: dva uzly, dve množiny obľúbených. Test dokazuje,
/// že (a) hodnoty prejdú operáciou a vracajú sa, (b) prázdny reťazec je
/// **vymazanie**, nie hodnota, (c) filtr `favorite` má tri stavy a neznáma
/// hodnota je 400 s kódom, (d) stĺpce skutočne pridala migrácia V8.
#[tokio::test]
async fn ucty_maju_metadata_a_filtr_oblubene() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, token, _seed) = book(&app, &shared, "meta-kniha").await;
    let accounts = format!("/m/finance/books/{book_id}/accounts");

    let (status, body) = call(
        &app,
        Method::POST,
        &accounts,
        Some(&token),
        Some(json!({
            "name": "Meta ucet", "type": "checking", "currency": "EUR",
            "initial_balance": "10.00", "initial_date": "2026-01-01",
            "account_number": "12345678-0000", "favorite": false
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let acc = body["account_id"].as_str().expect("account_id").to_string();
    // POST vracia ack (`account_id`, `op_id`, `record_hash`, `seq`), nie
    // objekt účtu — hodnoty si vypýtam detailom. Test tak navyše kontroluje,
    // že čítacia cesta (detail) tie isté polia skutočne vracia.
    let (status, body) = call(&app, Method::GET, &format!("{accounts}/{acc}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["icon"],
        Value::Null,
        "bez ikony je null, nie prazdny retazec: {body}"
    );
    assert_eq!(body["initial_date"].as_str(), Some("2026-01-01"), "{body}");
    assert_eq!(body["account_number"].as_str(), Some("12345678-0000"), "{body}");
    assert_eq!(body["favorite"].as_bool(), Some(false), "{body}");

    // update: obľúbené zapnúť, ikonu dať, číslo **vymazať** prázdny reťazec
    // a dátum **vymazať** nullom — klientovi nesmie zostáť falošný dátum len
    // preto, že chcel niečo zmazať.
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("{accounts}/{acc}"),
        Some(&token),
        Some(json!({
            "favorite": true, "icon": "🏠", "account_number": "",
            "initial_date": null, "expected_version": 1
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = call(&app, Method::GET, &format!("{accounts}/{acc}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["favorite"].as_bool(), Some(true), "oblubene sa neulozilo: {body}");
    assert_eq!(body["icon"].as_str(), Some("🏠"), "{body}");
    assert_eq!(
        body["account_number"],
        Value::Null,
        "prazdny retazec znamena vymazat, neulozit: {body}"
    );
    assert_eq!(
        body["initial_date"],
        Value::Null,
        "null v update znamena vymazat, nie zamietnut: {body}"
    );
    assert_eq!(body["version"].as_i64(), Some(2), "{body}");

    // druhý účet ostane neobľúbený — filter musí rozlišovať tri stavy
    let (status, body) = call(
        &app,
        Method::POST,
        &accounts,
        Some(&token),
        Some(json!({"name": "Meta bez fav", "type": "cash", "currency": "EUR"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let names = |qs: &str| {
        let app = app.clone();
        let token = token.to_string();
        let accounts = accounts.clone();
        let qs = qs.to_string();
        async move {
            let (status, body) =
                call(&app, Method::GET, &format!("{accounts}?{qs}"), Some(&token), None).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let mut v: Vec<String> = body["items"]
                .as_array()
                .expect("items")
                .iter()
                .map(|i| i["name"].as_str().expect("name").to_string())
                .collect();
            v.sort();
            (body["count"].as_i64().unwrap_or(-1), v)
        }
    };
    assert_eq!(names("").await.0, 2, "bez filtra su obidva ucty");
    assert_eq!(
        names("favorite=1").await.1,
        vec!["Meta ucet".to_string()],
        "favorite=1 nie je len oblubene"
    );
    assert_eq!(
        names("favorite=0").await.1,
        vec!["Meta bez fav".to_string()],
        "favorite=0 nie je len neoblubene"
    );
    let (status, body) = call(&app, Method::GET, &format!("{accounts}?favorite=moje"), Some(&token), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"].as_str(), Some("invalid_favorite"), "{body}");

    // migrácia V8: stĺpce skutočne existujú — nie len pole v JSON, ktoré by
    // mohlo vzniknúť v aplikácii bez schémy
    let cols: Vec<String> = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let mut st = s
            .read_conn()
            .prepare("PRAGMA table_info(fin_account)")
            .unwrap();
        st.query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    for c in ["favorite", "icon", "account_number", "initial_date"] {
        assert!(
            cols.iter().any(|x| x == c),
            "stlpec {c} chyba — migracia V8 neprebehla: {cols:?}"
        );
    }
}

/// **MYHSN-78: gate metadata odmieta klamstvá hlasno.** WS cesta je tá, kde
/// to skúša klient sám (REST má typované štruktúry, `favorite: 2` v nich
/// ani nevznikne). Tri veci sa odmietajú: príznak s hodnotou mimo 0/1,
/// text nad strop a krivý dátum. Prázdny reťazec naopak **prejde** — je to
/// žiadosť o vymazanie a odmietnuť ju by znamenalo nutiť klienta poslať
/// falošnú hodnotu.
#[tokio::test]
async fn metadata_uctu_maju_hlasne_stropy_a_datum() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, _tok, seed) = book(&app, &shared, "meta-gate").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);

    let cases: Vec<(Value, &str)> = vec![
        (json!({"favorite": 2}), "invalid_favorite"),
        (json!({"favorite": "ano"}), "invalid_favorite"),
        (json!({"icon": "x".repeat(65)}), "icon_too_long"),
        (json!({"account_number": "9".repeat(65)}), "account_number_too_long"),
        (json!({"initial_date": "2026-1-1"}), "initial_date musi byt ISO datum"),
        (json!({"icon": "bad\u{7}icon"}), "icon_control_chars"),
    ];
    for (i, (extra, needle)) in cases.iter().enumerate() {
        let mut data = json!({
            "account_id": uid(0x91000 + i as u32),
            "name": "Meta gate",
            "type": "checking",
            "currency": "EUR"
        });
        for (k, v) in extra.as_object().expect("object") {
            data[k.as_str()] = v.clone();
        }
        rejected(
            &mut ws,
            &seed,
            ch,
            &op_value(&uuid(0x51 + i as u8), "account_create", &book_id, &by, now() as i64, data),
            needle,
        )
        .await;
    }

    // prázdny reťazec je vymazanie, nie chyba — musí prejsť a v DB je NULL
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x58),
            "account_create",
            &book_id,
            &by,
            now() as i64,
            json!({
                "account_id": uid(0x910FF), "name": "Meta prazdny", "type": "checking",
                "currency": "EUR", "icon": "", "account_number": "", "initial_date": ""
            }),
        ),
    )
    .await;
    let vals: (i64, Option<String>, Option<String>, Option<String>) = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.read_conn()
            .query_row(
                "SELECT favorite, icon, account_number, initial_date FROM fin_account \
                 WHERE book_id = ?1 AND account_id = ?2",
                rusqlite::params![book_id, uid(0x910FF)],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap()
    };
    assert_eq!(vals.0, 0, "bez `favorite` je default 0");
    assert_eq!(vals.1, None, "prazdna ikona je NULL, nie prazdny retazec");
    assert_eq!(vals.2, None, "prazdne cislo je NULL");
    assert_eq!(vals.3, None, "prazdny datum je NULL");
}

/// **MYHSN-78: metadata nesmú zmiznúť pri rebuild-e.** Nové stĺpce sú aj v
/// feede súčtu, ale to samo nedokazuje, že ich rebuild **vyrobí** — rebuild
/// prehráva log, nekopíruje riadky. Ak by aplikácia `favorite` neukladala,
/// živá kniha by ho mala a rebuild nie. Test číta tie isté stĺpce pred a po
/// rebuild-e.
#[tokio::test]
async fn metadata_uctu_preziju_rebuild_z_logu() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, _tok, seed) = book(&app, &shared, "meta-rebuild").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x50),
            "account_create",
            &book_id,
            &by,
            now() as i64,
            json!({
                "account_id": uid(0x90000), "name": "Meta rebuild", "type": "checking",
                "currency": "EUR", "favorite": true, "icon": "★",
                "account_number": "999", "initial_date": "2026-02-02"
            }),
        ),
    )
    .await;

    let row = |shared: &SharedStore| -> (i64, Option<String>, Option<String>, Option<String>) {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.read_conn()
            .query_row(
                "SELECT favorite, icon, account_number, initial_date FROM fin_account \
                 WHERE book_id = ?1 AND account_id = ?2",
                rusqlite::params![book_id, uid(0x90000)],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap()
    };

    let live = row(&shared);
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &book_id).unwrap();
    }
    let after = row(&shared);
    assert_eq!(live, after, "rebuild stratil metadata účtu");
    assert_eq!(live.0, 1, "oblubene sa neaplikovalo ani zivej projekcii");
}

/// **Obnova z koša.** Prvý rez filtril kôš už v `tx_row`, takže brána
/// obnovu odmietla ako „transakcia neexistuje“ — pri operácii, ktorej
/// jedinou úlohou je vec vrátiť späť. Test je dôkaz, že chyba je opravená,
/// nie že som ju videl.
#[tokio::test]
async fn obnova_z_kosa_vracia_polozku_späť() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, _tok, seed) = book(&app, &shared, "obnova-kniha").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let acc = make_account(&mut ws, &seed, ch, &book_id, &by, 1, "checking", "Obnova účet").await;
    let tx = uuid(0x21);
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x22),
            "txn_create",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": tx, "account_id": acc, "date": "2026-03-10", "amount": "9.00"}),
        ),
    )
    .await;

    let sum = |as_of: &str| {
        q_opt_i64(
            &shared,
            &finance::accounts::balance_as_of_sql(),
            &[&book_id, &acc, &as_of.to_string()],
        )
    };
    assert_eq!(sum("2026-03-20"), Some(900));

    // kôš
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x23),
            "txn_delete",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": tx, "trashed_on": "2026-03-15"}),
        ),
    )
    .await;
    assert_eq!(sum("2026-03-15"), None, "od dňa koša nehraje");

    // obnova: pole s explicitným null
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x24),
            "txn_delete",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": tx, "trashed_on": null}),
        ),
    )
    .await;
    assert_eq!(sum("2026-03-20"), Some(900), "po obnove hrá znova");
    assert_eq!(
        q_opt_i64(
            &shared,
            "SELECT trashed_on FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
            &[&book_id, &tx],
        ),
        None,
        "obnova musí vymazať dátum koša"
    );

    // obnova toho, čo v koši nie je, je chyba — nie tichý úspech
    rejected(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x25),
            "txn_delete",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": tx, "trashed_on": null}),
        ),
        "not_trashed",
    )
    .await;

    // meniť položku v koši sa nesmie — najprv obnov
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x26),
            "txn_delete",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": tx, "trashed_on": "2026-04-01"}),
        ),
    )
    .await;
    rejected(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x27),
            "txn_update",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": tx, "amount": "99.00"}),
        ),
        "v koši",
    )
    .await;
}

/// **Optimistická konkurencia.** Dvaja klienti čítajú ten istý riadok.
/// Bez `expected_version` by druhý zápis ticho prepísal prvý — pri peniazoch
/// je to strata dát, nie estetika. Verzia je stĺpec projekcie, nie to, čo
/// tvrdí klient: operácia musí poslať verziu, ktorú *videla*.
#[tokio::test]
async fn ocakavana_verzia_zabrani_tichoprepisu() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, _tok, seed) = book(&app, &shared, "verzia-kniha").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let acc = make_account(&mut ws, &seed, ch, &book_id, &by, 1, "checking", "Verzia účet").await;
    let tx = uuid(0x31);
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x32),
            "txn_create",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": tx, "account_id": acc, "date": "2026-03-10", "amount": "9.00"}),
        ),
    )
    .await;
    let version = || {
        q_i64(
            &shared,
            "SELECT version FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
            &[&book_id, &tx],
        )
    };
    assert_eq!(version(), 1, "položka začína na verzii 1");

    // prvý klient: verziu pozná, prejde to a riadok postúpi
    let mut op = op_value(
        &uuid(0x33),
        "txn_update",
        &book_id,
        &by,
        now() as i64,
        json!({"tx_id": tx, "amount": "10.00"}),
    );
    op["expected_version"] = json!(1);
    ok(&mut ws, &seed, ch, &op).await;
    assert_eq!(version(), 2, "úspečná zmena zvýši verziu");

    // druhý klient čítal starú verziu — jeho zápis musí spadnúť, inak
    // by prepísal to, čo medzitým niekto urobil
    let mut stale = op_value(
        &uuid(0x34),
        "txn_update",
        &book_id,
        &by,
        now() as i64,
        json!({"tx_id": tx, "amount": "11.00"}),
    );
    stale["expected_version"] = json!(1);
    rejected(&mut ws, &seed, ch, &stale, "expected_version").await;
    assert_eq!(
        q_opt_i64(
            &shared,
            "SELECT amount FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
            &[&book_id, &tx],
        ),
        Some(1000),
        "zamietnutý zápis nesmie zmeniť sumu"
    );

    // účet má verziu tiež
    let mut aop = op_value(
        &uuid(0x35),
        "account_update",
        &book_id,
        &by,
        now() as i64,
        json!({"account_id": acc, "name": "Verzia účet premenovaný"}),
    );
    aop["expected_version"] = json!(99);
    rejected(&mut ws, &seed, ch, &aop, "expected_version").await;
    assert_eq!(
        q_text(
            &shared,
            "SELECT name FROM fin_account WHERE book_id = ?1 AND account_id = ?2",
            &[&book_id, &acc],
        ),
        vec!["Verzia účet".to_string()],
        "zamietnutá zmena mena nesmie prepísať názov"
    );

    // bez expected_version sa konkurencia nebráni — to je vedomé
    // správanie pre starších klientov, nie tichá chyba: dokumentuje ho
    // tento zápis, ktorý prejde
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x36),
            "txn_update",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": tx, "amount": "12.00"}),
        ),
    )
    .await;
    assert_eq!(version(), 3, "verzia rastie aj bez očakávania klientov");
}

// ============================ REST (F18c rez B) ============================

/// Zostatok účtu cez REST (čítacia cesta). Helper, nie makro: v asynchrónnom
/// teste nemožno volať `.await` vo vnútri bežného closure.
async fn rest_balance(app: &axum::Router, token: &str, accounts: &str, acc: &str, as_of: &str) -> i64 {
    let (status, body) = call(
        app,
        Method::GET,
        &format!("{accounts}/{acc}/balance?as_of={as_of}"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // D-68: suma je na drôte reťazec, nie číslo. Test prepočítava na i64
    // len preto, lebo s ňou počíta; na drôte číslo byť nesmie a stráža to
    // samostatný test `rest_peniaze_su_retazce_d68`.
    body["balance_minor"]
        .as_str()
        .expect("balance_minor musí byť reťazec (D-68)")
        .parse::<i64>()
        .expect("balance_minor je číslo v najmenších jednotkách")
}

/// Cely zivotny cyklus cez REST: ucet → transakcia → zostatok → zmena →
/// strx → obnova → kos. Test je zaroven doklad, ze REST nepouzina inu
/// logiku nez WS (D-37): rovnake hranice (D-56), ten isty zamok (D-43),
/// ten isty kos (vyluceny den).
#[tokio::test]
async fn rest_zivotny_cyklus_uctu_a_transakcie() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, token, _seed) = book(&app, &shared, "rest-kniha").await;
    let accounts = format!("/m/finance/books/{book_id}/accounts");
    let txns = format!("/m/finance/books/{book_id}/transactions");

    // 1) ucet s pociatocnym zostatkom
    let (status, body) = call(
        &app,
        Method::POST,
        &accounts,
        Some(&token),
        Some(json!({"name":"Rest ucet A","type":"checking","currency":"EUR","initial_balance":"100.00"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let acc = body["account_id"].as_str().expect("account_id").to_string();

    // 2) zoznam ho ukazuje
    let (status, body) = call(&app, Method::GET, &accounts, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"].as_i64(), Some(1), "{body}");
    assert_eq!(body["items"][0]["name"], json!("Rest ucet A"));
    assert_eq!(body["items"][0]["version"], json!(1), "novy ucet je na verzii 1");

    // 3) zostatok sa pocita, nikde nie je stlpec
    assert_eq!(
        rest_balance(&app, &token, &accounts, &acc, "2026-03-01").await,
        10000,
        "len pociatocny zaklad"
    );

    // 4) transakcia
    let (status, body) = call(
        &app,
        Method::POST,
        &txns,
        Some(&token),
        Some(json!({"account_id": acc, "date": "2026-03-10", "amount": "12.34"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let tx = body["tx_id"].as_str().expect("tx_id").to_string();
    assert_eq!(
        rest_balance(&app, &token, &accounts, &acc, "2026-03-10").await,
        11234,
        "hranica dna je vratana (D-56)"
    );
    assert_eq!(
        rest_balance(&app, &token, &accounts, &acc, "2026-03-09").await,
        10000,
        "den pred hranicou este nie"
    );

    // 5) zmena s ocavanou verziou
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("{txns}/{tx}"),
        Some(&token),
        Some(json!({"amount": "20.00", "expected_version": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        rest_balance(&app, &token, &accounts, &acc, "2026-03-10").await,
        12000
    );

    // 6) druhy klient s starsou verziou musi spadnut
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("{txns}/{tx}"),
        Some(&token),
        Some(json!({"amount": "99.00", "expected_version": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"].as_str(), Some("expected_version"), "{body}");
    assert_eq!(
        rest_balance(&app, &token, &accounts, &acc, "2026-03-10").await,
        12000,
        "zamietnuty zapis nesmie zmenit sumu"
    );

    // 7) kos: bez `on` ide datum transakcie, den kosа je vyluceny
    let (status, body) = call(&app, Method::DELETE, &format!("{txns}/{tx}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        rest_balance(&app, &token, &accounts, &acc, "2026-03-10").await,
        10000,
        "od svojho dna uz nehraje"
    );
    // uzol nastavil dátum koša na **dátum transakcie** (nie na stav čas)
    assert_eq!(
        q_text(
            &shared,
            "SELECT trashed_on FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
            &[&book_id, &tx],
        ),
        vec!["2026-03-10".to_string()],
        "bez `on` je deň koša dátum transakcie"
    );

    // 8) obnova
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("{txns}/{tx}/restore"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        rest_balance(&app, &token, &accounts, &acc, "2026-03-10").await,
        12000,
        "po obnove hra znova"
    );

    // 9) kos uctu: bezne zoznam ho skryje, include_trashed ho vrati
    let (status, body) = call(&app, Method::DELETE, &format!("{accounts}/{acc}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, body) = call(&app, Method::GET, &accounts, Some(&token), None).await;
    assert_eq!(body["count"].as_i64(), Some(0), "kos sa nesmie ukazovat v beznom zozname");
    let (_, body) = call(
        &app,
        Method::GET,
        &format!("{accounts}?include_trashed=1"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(body["count"].as_i64(), Some(1), "include_trashed=1 ho vrati");

    // 10) nazov je po koši znovu volny
    let (status, body) = call(
        &app,
        Method::POST,
        &accounts,
        Some(&token),
        Some(json!({"name":"Rest ucet A","type":"cash","currency":"EUR"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

/// Strankovanie row-value keysetom `(date, tx_id) < (?,?)`. Test neni o
/// rychlosti — ten je o tom, ze stranky **neprepustia ani nezdvojuju**
/// riadok. To je chyba, ktoru meranie neodhali.
#[tokio::test]
async fn rest_strankovanie_neduplikuje_a_nevynechava() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, token, _seed) = book(&app, &shared, "rest-page").await;
    let accounts = format!("/m/finance/books/{book_id}/accounts");
    let txns = format!("/m/finance/books/{book_id}/transactions");
    let (_, body) = call(
        &app,
        Method::POST,
        &accounts,
        Some(&token),
        Some(json!({"name":"Rest strankovy","type":"checking","currency":"EUR"})),
    )
    .await;
    let acc = body["account_id"].as_str().unwrap().to_string();

    // 25 transakcií, rôzne dátumy, rovnaká suma → poradie je len (date, id)
    let mut made = Vec::new();
    for i in 1..=25u32 {
        let date = format!("2026-01-{i:02}");
        let (_, b) = call(
            &app,
            Method::POST,
            &txns,
            Some(&token),
            Some(json!({"account_id": acc, "date": date, "amount": "1.00"})),
        )
        .await;
        made.push(b["tx_id"].as_str().unwrap().to_string());
    }

    let mut seen: Vec<(String, String)> = Vec::new();
    let mut after_date = String::new();
    let mut after_id = String::new();
    for page in 0..10 {
        let url = format!("{txns}?limit=7&after_date={after_date}&after_id={after_id}");
        let (status, body) = call(&app, Method::GET, &url, Some(&token), None).await;
        assert_eq!(status, StatusCode::OK, "stranka {page}: {body}");
        let items = body["items"].as_array().expect("items");
        assert!(
            items.len() <= 7,
            "limit sa nesmie prekrocit: {}",
            items.len()
        );
        if items.is_empty() {
            break;
        }
        for it in items {
            seen.push((
                it["date"].as_str().unwrap().to_string(),
                it["tx_id"].as_str().unwrap().to_string(),
            ));
        }
        let last = items.last().unwrap();
        after_date = last["date"].as_str().unwrap().to_string();
        after_id = last["tx_id"].as_str().unwrap().to_string();
    }
    assert_eq!(seen.len(), 25, "ziadny riadok nesme stracit");
    let ids: Vec<&str> = seen.iter().map(|(_, id)| id.as_str()).collect();
    let mut uniq: Vec<&str> = ids.clone();
    uniq.sort_unstable();
    uniq.dedup();
    assert_eq!(uniq.len(), 25, "ziaden riadok sa nesmie opakovat");
    // poradie: date DESC, tx_id DESC
    let mut sorted = seen.clone();
    sorted.sort_by(|a, b| b.cmp(a));
    assert_eq!(seen, sorted, "poradie musi byt (date, tx_id) klesajuce");

    // filter podla uctu
    let (_, body) = call(
        &app,
        Method::GET,
        &format!("{txns}?account_id={acc}&limit=500"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(body["count"].as_i64(), Some(25));
    let other = "00000000-0000-4000-8000-000000000000";
    let (_, body) = call(
        &app,
        Method::GET,
        &format!("{txns}?account_id={other}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(body["count"].as_i64(), Some(0), "cudzi ucet nema polozky");
}

/// Matica rolí cez REST — **ta istá** matica ako pri WS. Test je dôležitý
/// preto, lebo REST aj WS volajú iné funkcie; ak by sa matica rozšla,
/// jediná cesta by púšťala niečo, čo druhá zamietla.
#[tokio::test]
async fn rest_matica_rol_citatel_nezapise_uctovnik_nesmie_ucet() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, token, _seed) = book(&app, &shared, "rest-roles").await;
    let accounts = format!("/m/finance/books/{book_id}/accounts");
    let txns = format!("/m/finance/books/{book_id}/transactions");
    let (_, body) = call(
        &app,
        Method::POST,
        &accounts,
        Some(&token),
        Some(json!({"name":"Rest rolovy","type":"checking","currency":"EUR"})),
    )
    .await;
    let acc = body["account_id"].as_str().unwrap().to_string();

    let mut roles: Vec<(&str, String)> = Vec::new();
    for role in ["accountant", "member", "reader"] {
        let user = format!("rest-{role}");
        let (_id, tok) = make_session(&shared, &user, &[]);
        let (status, body) = call(
            &app,
            Method::POST,
            &format!("/m/finance/books/{book_id}/members"),
            Some(&token),
            Some(json!({"account": user, "role": role})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{role}: {body}");
        roles.push((role, tok));
    }

    for (role, tok) in &roles {
        // citanie: kazda rola
        let (status, body) = call(&app, Method::GET, &accounts, Some(tok), None).await;
        assert_eq!(status, StatusCode::OK, "{role} nesmie citat ucty: {body}");

        // zapis transakcie: uctovnik aj clen ano, citatel nie
        let (status, body) = call(
            &app,
            Method::POST,
            &txns,
            Some(tok),
            Some(json!({"account_id": acc, "date": "2026-06-01", "amount": "1.00"})),
        )
        .await;
        if *role == "reader" {
            assert_eq!(status, StatusCode::FORBIDDEN, "{role} smie zapisat transakciu: {body}");
            assert_eq!(body["code"].as_str(), Some("not_member"), "{body}");
        } else {
            assert_eq!(status, StatusCode::CREATED, "{role}: {body}");
        }

        // ucet: uctovnik ani clen nesmu
        let (status, body) = call(
            &app,
            Method::POST,
            &accounts,
            Some(tok),
            Some(json!({"name":format!("ucet-{role}"),"type":"cash","currency":"EUR"})),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{role} smie vytvorit ucet: {body}");
        assert_eq!(body["code"].as_str(), Some("not_manager"), "{body}");
    }

    // cudzinec mimo knihu: 404, nie 403 — existenciu knihy neprezradzame
    let (_id, outsider) = make_session(&shared, "rest-cudzinec", &[]);
    let (status, body) = call(&app, Method::GET, &accounts, Some(&outsider), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "cudzinec: {body}");
    assert_eq!(body["code"].as_str(), Some("book_not_found"), "{body}");
}

/// Zamok vypisu cez REST: zamyka **vratane dna zamku** (D-43) a rozhoduje
/// datum transakcie, nie datum operacie.
#[tokio::test]
async fn rest_zamok_vypisu_zamyka_vratane_dna_d43() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, token, _seed) = book(&app, &shared, "rest-lock").await;
    let accounts = format!("/m/finance/books/{book_id}/accounts");
    let txns = format!("/m/finance/books/{book_id}/transactions");
    let (_, body) = call(
        &app,
        Method::POST,
        &accounts,
        Some(&token),
        Some(json!({"name":"Rest zamkovy","type":"checking","currency":"EUR"})),
    )
    .await;
    let acc = body["account_id"].as_str().unwrap().to_string();

    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("{accounts}/{acc}"),
        Some(&token),
        Some(json!({"lock_from": "2026-04-01", "expected_version": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // D-43: zámok zamyka minulosť **vrátane dňa zámku** (doména:
    // `date <= lock.from`, crates/finance/src/account.rs). Deň pred
    // zamknutým dňom je zamknutý tiež; voľný je až deň bezprostredne za.
    for (date, allowed) in [("2026-03-31", false), ("2026-04-01", false), ("2026-04-02", true)] {
        let (status, body) = call(
            &app,
            Method::POST,
            &txns,
            Some(&token),
            Some(json!({"account_id": acc, "date": date, "amount": "5.00"})),
        )
        .await;
        if allowed {
            assert_eq!(status, StatusCode::CREATED, "{date} ma byt volna: {body}");
        } else {
            assert_eq!(status, StatusCode::CONFLICT, "{date} ma byt zamknuta: {body}");
            assert_eq!(body["code"].as_str(), Some("statement_locked"), "{body}");
        }
    }
}

/// **Zostatok nie je zapisovatelny.** Karta to vyzaduje (D-35): klient
/// pocitany zostatok nikdy nezapisuje. Dôkaz je strukturálny — v tabulke
/// nie je stlpec `balance` — a behavioralny: pokus o `balance` v tele
/// dopytu nesmie menit vypocet.
#[tokio::test]
async fn rest_zostatok_nieje_stlpec_a_neda_sa_zapisat() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, token, _seed) = book(&app, &shared, "rest-nobal").await;
    let accounts = format!("/m/finance/books/{book_id}/accounts");

    let cols = q_text(
        &shared,
        "SELECT name FROM pragma_table_info('fin_account')",
        &[],
    );
    assert!(
        !cols.iter().any(|c| c == "balance" || c == "balance_minor"),
        "zostatok nesmie byt stlpec: {cols:?}"
    );
    assert!(
        cols.iter().any(|c| c == "initial_balance"),
        "pociatocny zaklad tam byt ma: {cols:?}"
    );

    let (status, body) = call(
        &app,
        Method::POST,
        &accounts,
        Some(&token),
        Some(json!({
            "name":"Rest nobal","type":"checking","currency":"EUR",
            "initial_balance":"10.00","balance":"99999.00","balance_minor":9999900
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let acc = body["account_id"].as_str().unwrap().to_string();
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("{accounts}/{acc}/balance?as_of=2026-01-01"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["balance_minor"].as_str(),
        Some("1000"),
        "telom dopytu sa zostatok nedá nafuknit"
    );
}

/// Dátumový helper si uzol počít sám (bez datetime crate). Presne tu
/// ručné počítanie dní klame na prestupnom roku, tak testuje tri hrany:
/// epoch, prestupný rok a prvý deň po ňom.
#[test]
fn datum_z_epoch_sedi_vratane_prestupneho_roka() {
    let cases: [(i64, &str); 4] = [
        (0, "1970-01-01"),
        (951_868_800, "2000-03-01"), // rok 2000 je prestupný (deliteľný 400)
        (1_709_164_800, "2024-02-29"),
        (1_795_132_800, "2026-11-20"),
    ];
    for (secs, want) in cases {
        assert_eq!(
            finance::rest_accounts::iso_from_secs(secs),
            want,
            "epoch {secs}"
        );
    }
}

/// `account_trash` bez `trashed_on` by znamenal tichú obnovu — preto brána
/// vyzaduje explicitné pole. Test je poistka, aby to nik „neopravil“ späť.
#[tokio::test]
async fn account_trash_vyaduje_explicitny_trashed_on() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, _tok, seed) = book(&app, &shared, "trash-required").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let acc = make_account(&mut ws, &seed, ch, &book_id, &by, 1, "checking", "Trash required").await;
    rejected(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x41),
            "account_trash",
            &book_id,
            &by,
            now() as i64,
            json!({"account_id": acc}),
        ),
        "trashed_on_required",
    )
    .await;
    // explicitný dátum prejde
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x42),
            "account_trash",
            &book_id,
            &by,
            now() as i64,
            json!({"account_id": acc, "trashed_on": "2026-05-01"}),
        ),
    )
    .await;
}

/// **Meranie: keyset verzus OFFSET** (G0h, D-57). Karta tvrdí 10,9 ms
/// verzus 40,4 ms. Prvý pokus to overil nefér — keyset išiel cez HTTP
/// (axum + serde) a OFFSET cez surový SQL, takže rozdiel meral overhead
/// prenášania, nie stránkovania. Toto je **rovnaká** čítacia cesta pre
/// všetky tri varianty: priamy SQL, rovnaký SELECT, rovnaká materializácia
/// do `Vec<String>`, a hlavne **hlboká stránka** (výhoda keysetu je až pri
/// veľkom odsadení; pri n=2 000 a OFFSET 1 900 sa ainda nič nedá tvrdiť).
///
/// Fixtur je vložený priamo SQL (jedna transakcia), nie operáciami:
/// meráme čítanie, nie zapisovanie, a per-op kontrolný súčet by 20 000
/// operácií zaplatil časom, ktorý nevypovedá o stránkovaní.
#[tokio::test]
#[ignore]
async fn meranie_keyset_vs_offset() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, token, _seed) = book(&app, &shared, "rest-meranie").await;
    let accounts = format!("/m/finance/books/{book_id}/accounts");
    let (_, body) = call(
        &app,
        Method::POST,
        &accounts,
        Some(&token),
        Some(json!({"name":"Merany ucet","type":"checking","currency":"EUR"})),
    )
    .await;
    let acc = body["account_id"].as_str().unwrap().to_string();

    let n = 20_000usize;
    // FIXTURE, NIE PRODUKČNÁ CESTA. Vkladám priamo SQL (BEGIN/COMMIT okolo
    // prepared statement), lebo 20 000 fin.operácií by platilo čas za
    // per-op kontrolný súčet, nie čas za stránkovanie — a to je presne
    // to, čo tu meriam. Produkčný zápis je `submit`/WS a ten meriam
    // samostatne v `meranie_zapis_a_covering_indexu`.
    {
        let guard = shared.lock().unwrap_or_else(|p| p.into_inner());
        let conn = guard.read_conn();
        conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        {
            let mut stmt = conn
                .prepare_cached(
                    "INSERT INTO fin_transaction (book_id, tx_id, account_id, date, amount, \
                     category_id, payee_id, note, status, created_at, created_by, version) \
                     VALUES (?1,?2,?3,?4,?5,NULL,NULL,'','unreconciled',1,'test',1)",
                )
                .unwrap();
            for i in 0..n {
                // platný ISO dátum: 2023-01-01 .. 2027-12-31 (5 rokov),
                // nie "20256-…" — na tom by meranie nebolo vierohodné
                let date = format!(
                    "{:04}-{:02}-{:02}",
                    2023 + (i / 365) % 5,
                    1 + (i / 28) % 12,
                    1 + i % 28
                );
                stmt.insert(rusqlite::params![
                    book_id,
                    format!("{i:012}"),
                    acc,
                    date,
                    (i as i64) % 100_000
                ])
                .unwrap();
            }
        }
        conn.execute_batch("COMMIT").unwrap();
    }

    let fetch = |sql: &str, p: &[&dyn rusqlite::ToSql]| -> usize {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let mut stmt = s.read_conn().prepare(sql).unwrap();
        let mut rows = stmt.query(p).unwrap();
        let mut c = 0usize;
        while let Some(r) = rows.next().unwrap() {
            let _: String = r.get(0).unwrap();
            c += 1;
        }
        c
    };

    // hlboká stránka: 20 strán po 100 riadkoch, začiatok pri 18 000. riadku
    let anchor_date = q_text(
        &shared,
        "SELECT date FROM fin_transaction WHERE book_id = ?1 ORDER BY date DESC, tx_id DESC \
         LIMIT 1 OFFSET 1800",
        &[&book_id],
    )[0]
        .clone();
    let anchor_id = q_text(
        &shared,
        "SELECT tx_id FROM fin_transaction WHERE book_id = ?1 ORDER BY date DESC, tx_id DESC \
         LIMIT 1 OFFSET 1800",
        &[&book_id],
    )[0]
        .clone();

    let keyset_sql = "SELECT tx_id FROM fin_transaction WHERE book_id = ?1 \
         AND (date, tx_id) < (?2, ?3) ORDER BY date DESC, tx_id DESC LIMIT 100";
    let offset_sql = "SELECT tx_id FROM fin_transaction WHERE book_id = ?1 \
         ORDER BY date DESC, tx_id DESC LIMIT 100 OFFSET ?2";
    let orform_sql = "SELECT tx_id FROM fin_transaction WHERE book_id = ?1 \
         AND (date < ?2 OR (date = ?2 AND tx_id < ?3)) ORDER BY date DESC, tx_id DESC LIMIT 100";

    let mut d = anchor_date.clone();
    let mut i = anchor_id.clone();
    let t0 = std::time::Instant::now();
    let mut krows = 0usize;
    for _ in 0..20 {
        krows += fetch(keyset_sql, &[&book_id, &d, &i]);
        if krows == 0 {
            break;
        }
        let last = q_text(
            &shared,
            "SELECT tx_id FROM fin_transaction WHERE book_id = ?1 AND (date, tx_id) < (?2, ?3) \
             ORDER BY date DESC, tx_id DESC LIMIT 1 OFFSET 99",
            &[&book_id, &d, &i],
        );
        if last.is_empty() {
            break;
        }
        let nd = q_text(
            &shared,
            "SELECT date FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
            &[&book_id, &last[0]],
        );
        d = nd[0].clone();
        i = last[0].clone();
    }
    let keyset = t0.elapsed();

    let t1 = std::time::Instant::now();
    let mut orows = 0usize;
    for page in 0..20u32 {
        orows += fetch(offset_sql, &[&book_id, &(18_000 + page * 100)]);
    }
    let offset = t1.elapsed();

    let t2 = std::time::Instant::now();
    let mut d2 = anchor_date.clone();
    let mut i2 = anchor_id.clone();
    let mut frows = 0usize;
    for _ in 0..20 {
        frows += fetch(orform_sql, &[&book_id, &d2, &i2]);
        let last = q_text(
            &shared,
            "SELECT tx_id FROM fin_transaction WHERE book_id = ?1 \
             AND (date < ?2 OR (date = ?2 AND tx_id < ?3)) ORDER BY date DESC, tx_id DESC \
             LIMIT 1 OFFSET 99",
            &[&book_id, &d2, &i2],
        );
        if last.is_empty() {
            break;
        }
        d2 = q_text(
            &shared,
            "SELECT date FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
            &[&book_id, &last[0]],
        )[0]
            .clone();
        i2 = last[0].clone();
    }
    let orform = t2.elapsed();

    assert_eq!(krows, 2_000, "keyset musí prejst 20 strán po 100");
    assert_eq!(orows, 2_000, "offset musí prejst 20 strán po 100");
    assert_eq!(frows, 2_000, "or-form musí prejst 20 strán po 100");
    // EXPLAIN QUERY PLAN: bez indexu na (book_id, date, tx_id) SQLite
    // triedi do dočasného B-stromu a keyset potom nevýhodu nemá. Toto je
    // dôkaz, nie dohad — bez neho by sa dal rozdiel vysvetliť čímkokoľvek.
    // EXPLAIN QUERY PLAN má stĺpce (id, parent, notused, detail) — `q_text`
    // by siahol po integeri, preto čítam stĺpec `detail` (index 3) priamo.
    let eqp = |sql: &str, p: &[&dyn rusqlite::ToSql]| -> String {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let mut stmt = s
            .read_conn()
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let mut rows = stmt.query(p).unwrap();
        let mut out = Vec::new();
        while let Some(r) = rows.next().unwrap() {
            out.push(r.get::<_, String>(3).unwrap());
        }
        out.join(" | ")
    };
    println!(
        "EQP keyset: {}",
        eqp(keyset_sql, &[&book_id, &anchor_date, &anchor_id])
    );
    let off = 18_000i64;
    println!("EQP offset: {}", eqp(offset_sql, &[&book_id, &off]));

    println!(
        "MERANIE paginacia n={n} kotva=(date {anchor_date}, tx {anchor_id}) 20x100: \
         keyset={keyset:?} offset={offset:?} orform={orform:?} \
         (ms/stranka keyset={:.2} offset={:.2} or={:.2})",
        keyset.as_secs_f64() * 1000.0 / 20.0,
        offset.as_secs_f64() * 1000.0 / 20.0,
        orform.as_secs_f64() * 1000.0 / 20.0,
    );
}

/// **Štrukturálny dôkaz**, nie meranie: zoznam transakcií musí ísť po
/// indexe `fin_tx_list` a nesmie triediť do dočasného B-stroma. Karta
/// pripisuje rýchlosť keysetu; v skutočnosti bez tohto indexu triedi SQLite
/// bez ohľadu na formát predikátu (keyset aj OR-form boli rovnako pomalé).
/// Test preto kontroluje plán, nie čas — čas sa mení, plán je záväzok.
#[tokio::test]
async fn zoznam_transakcii_ide_po_indexe_bez_triedenia() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, _token, _seed) = book(&app, &shared, "eqp-list").await;
    let eqp = |sql: &str, p: &[&dyn rusqlite::ToSql]| -> String {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let mut stmt = s
            .read_conn()
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let mut rows = stmt.query(p).unwrap();
        let mut out = Vec::new();
        while let Some(r) = rows.next().unwrap() {
            out.push(r.get::<_, String>(3).unwrap());
        }
        out.join(" | ")
    };
    let keyset = "SELECT tx_id FROM fin_transaction WHERE book_id = ?1 \
        AND (date, tx_id) < (?2, ?3) ORDER BY date DESC, tx_id DESC LIMIT 100";
    let plan = eqp(keyset, &[&book_id, &"2026-01-01", &"000000000000"]);
    assert!(
        plan.contains("fin_tx_list"),
        "zoznam musí použit fin_tx_list, plán bol: {plan}"
    );
    assert!(
        !plan.contains("TEMP B-TREE"),
        "nesmie sa triediť: {plan}"
    );
    // offset varianta: ten istý index, žiadne triedenie (odsadenie je
    // jediná nevýhoda, nie poradie)
    let off = 1_000i64;
    let plan_off = eqp(
        "SELECT tx_id FROM fin_transaction WHERE book_id = ?1 \
        ORDER BY date DESC, tx_id DESC LIMIT 100 OFFSET ?2",
        &[&book_id, &off],
    );
    assert!(
        plan_off.contains("fin_tx_list"),
        "offset musí použit ten istý index: {plan_off}"
    );
    assert!(!plan_off.contains("TEMP B-TREE"), "nesmie sa triediť: {plan_off}");
}

// --- review M1 (pozn. 1221 na !36): dva dokázané defekty -------------------

/// **Defekt A — DATA.** `GET …/accounts?with_balance=1` bez `as_of` vrátil
/// zostatok len z `initial_balance`, lebo `as_of` bol prázdny reťazec a
/// predikát `date <= ?3` proti nemu nesedí na žiadny dátum → `SUM()` je
/// NULL. Ten istý účet tak mal **dve čísla**: zoznam `1000`, `/balance`
/// `1500`. Presne tá trieda chyby, ktorú tento rez opravoval inde, preto
/// test tvrdí o parite dvoch dverí, nie len o jednej hodnote.
#[tokio::test]
async fn rest_zoznam_s_zostatkom_bez_as_of_zahrna_transakcie()  {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, token, _seed) = book(&app, &shared, "asof-parita").await;

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(&token),
        Some(json!({
            "name": "Bežný",
            "type": "checking",
            "currency": "EUR",
            // D-75: suma v hlavnej jednotke s **presne** 2 desatinnými miestami
            "initial_balance": "1000.00"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "účet sa má založiť: {resp}");
    let acct = resp["account_id"].as_str().unwrap().to_string();

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({"account_id": acct, "date": "2026-01-05", "amount": "500.00"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "transakcia sa má vytvoriť: {resp}");

    // Dvere 1: zoznam s `with_balance=1` bez `as_of`.
    let (status, resp) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/accounts?with_balance=1"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "zoznam: {resp}");
    let row = resp["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["account_id"] == json!(acct))
        .expect("založený účet musí byť v zozname")
        .clone();

    // Dvere 2: endpoint `/balance` — ten správny default mal už od začiatku.
    let (status, single) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/accounts/{acct}/balance"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "balance: {single}");

    // Tvrdenie: dve dvere musia vrátiť to isté číslo a to číslo je 1500.
    // Hodnota 1000 by znamenala, že `as_of` default opäť prehliada transakcie.
    assert_eq!(
        row["balance_minor"],
        single["balance_minor"],
        "parita: zoznam s `with_balance=1` a `/balance` sa nesmú rozísť v čísle"
    );
    assert_eq!(
        row["balance_minor"],
        json!("150000"),
        "initial 1000,00 + transakcia 500,00 = 1500,00 v najmenších jednotkách (initial_balance_minor je {}, balance_minor {}), lebo suma k „dnes“ nesmie byť prázdnym filtrom",
        row["initial_balance_minor"], row["balance_minor"]
    );
}

/// **Defekt B — CONTRACT.** `GET …/accounts/{a}/balance` na neexistujúci
/// účet skončil `500` plain-text bez kódu (`modul: Query returned no
/// rows`). Prísna cesta a bod 4 opisu rezu: odmietnutie má vždy kód a
/// 500 je zakázané. Má to byť 404 `account_not_found` ako `get_account`.
#[tokio::test]
async fn rest_balance_neexistujuci_ucet_je_404_s_kodom() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, token, _seed) = book(&app, &shared, "balance-404").await;

    let (status, resp) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/accounts/neexistuje/balance"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "neexistujúci účet je 404, nie 500: status {status} telom {resp}"
    );
    assert_eq!(
        resp["code"],
        json!("account_not_found"),
        "každé odmietnutie musí mať kód (prísna cesta): {resp}"
    );
}

// ---------------------------------------------------------------------------
// D-68 — peniaze sú na drôte vždy reťazec, nikdy JSON číslo.
//
// Toto nie je test na hodnotu, ale na **typ**. Hodnotu chytí hocjaký iný
// test; typ chytí len táto stráž, a práve typ bol to, čo sa rozišlo s FE
// (uzol posielal `i64`, FE čítal `as String?` a na reálnom uzle by to
// spadlo na TypeError). Stráža aj to, že staré mená polí (`credit_limit`,
// `amount`) vo výstupe neostali — D-68 zjednotil výstup na `_minor`.
// ---------------------------------------------------------------------------
#[tokio::test]
async fn rest_peniaze_su_retazce_d68() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, token, _seed) = book(&app, &shared, "D68 kniha").await;
    let accounts = format!("/m/finance/books/{book_id}/accounts");

    let (status, resp) = call(
        &app,
        Method::POST,
        &accounts,
        Some(&token),
        Some(json!({
            "name": "D68 karta",
            "type": "credit_card",
            "currency": "EUR",
            "initial_balance": "12.50",
            "credit_limit": "500.00"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{resp}");
    let acc = resp["account_id"].as_str().expect("account_id").to_string();

    let (status, one) = call(&app, Method::GET, &format!("{accounts}/{acc}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{one}");
    for field in [
        "initial_balance_minor",
        "balance_minor",
        "credit_limit_minor",
    ] {
        assert!(
            one[field].is_string(),
            "D-68: pole `{field}` musí byť reťazec, uzol vrátil {}",
            one[field]
        );
    }
    assert_eq!(one["initial_balance_minor"], json!("1250"), "12,50 EUR = 1250 minor");
    assert_eq!(one["credit_limit_minor"], json!("50000"), "500,00 EUR = 50000 minor");
    assert!(
        one.get("credit_limit").is_none(),
        "D-68: staré pole `credit_limit` nesmie vo výstupe ostať: {one}"
    );

    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({"account_id": acc, "date": "2026-01-05", "amount": "-2.50"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "transakcia: {status}");

    // transakcie sa stránkujú po knihe, nie po účte (ROUTES:
    // `/m/finance/books/{b}/transactions`) — filter je query parameter.
    let (status, list) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions?account_id={acc}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let row = &list["items"][0];
    assert!(
        row["amount_minor"].is_string(),
        "D-68: suma transakcie musí byť reťazec, uzol vrátil {}",
        row["amount_minor"]
    );
    assert_eq!(row["amount_minor"], json!("-250"), "-2,50 EUR = -250 minor");
    assert!(
        row.get("amount").is_none(),
        "D-68: staré pole `amount` nesmie vo výstupe ostať: {row}"
    );
}

// ---------------------------------------------------------------------------
// D-69 — zlaté kontraktové fixtures zdieľané BE a FE.
//
// BE je zdroj pravdy: tento test vyrobí `contracts/finance/*.json` a FE má
// vendorovanú kópiu, ktorú stráži drift job. FE `FakeNode` potom číta tie
// isté súbory a nemôže si vymýšľať vlastné tvary — presne tá vec, ktorá
// dovolila, aby 721 FE testov mlčalo o 100× sumách.
//
// Fixtures musia byť **deterministické**, inak sa nedajú diffovať. Tri
// hodnoty deterministické nie sú: `book_id`, `account_id` a `tx_id` (uzol
// ich generuje `uuid_v4()`). Normalizujeme ich na zástupné reťazce; to, co
// je podstatné — mená polí, ich typy a hodnoty — normalizované nie je.
//
// Režim: bez `UPDATE_CONTRACTS=1` test **porovnáva** (tak beží v CI),
// s `UPDATE_CONTRACTS=1` fixtures prepíše (lokálne, pri zmene kontraktu).
// ---------------------------------------------------------------------------
fn contracts_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../contracts/finance")
        .canonicalize()
        .unwrap_or_else(|_| {
            // pri prvej generácii adresár ešte neexistuje
            let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/finance");
            std::fs::create_dir_all(&p).expect("create contracts/finance");
            p
        })
}

/// Normalizácia: nahradí nestále id za zástupné mená, aby sa fixture dal
/// diffovať. Nič iné nesiaha — typy a hodnoty zostávajú tak, ako ich
/// uzol poslal.
fn normalize_json(v: &Value, ids: &[(&str, &str)]) -> Value {
    let s = serde_json::to_string_pretty(v).expect("serializacia");
    let mut s = s;
    for (real, alias) in ids {
        s = s.replace(real, alias);
    }
    serde_json::from_str(&s).expect("normalizovany json je platny")
}

fn write_or_compare(name: &str, got: &Value) {
    let path = contracts_dir().join(name);
    let want = serde_json::to_string_pretty(got).expect("pretty json") + "\n";
    if std::env::var("UPDATE_CONTRACTS").is_ok() {
        std::fs::write(&path, &want).expect("zapis fixture");
        return;
    }
    let old = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("chýba kontraktový fixture {} — spusti UPDATE_CONTRACTS=1", path.display()));
    assert_eq!(old, want, "kontrakt {} sa líši od fixtureu (ak je zmena zámer, prepíš fixtures a zosynchronizuj FE kópiu)", name);
}

#[tokio::test]
async fn kontraktove_fixtures_d69() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, token, _seed) = book(&app, &shared, "Kontraktová kniha").await;
    let accounts = format!("/m/finance/books/{book_id}/accounts");

    let (status, resp) = call(
        &app,
        Method::POST,
        &accounts,
        Some(&token),
        Some(json!({
            "name": "Kontrtný účet",
            "type": "credit_card",
            "currency": "EUR",
            "initial_balance": "12.50",
            "credit_limit": "500.00"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{resp}");
    let acc = resp["account_id"].as_str().expect("account_id").to_string();

    let (status, t1) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({"account_id": acc, "date": "2026-01-05", "amount": "10.00", "note": "príjem"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "txn1: {t1}");
    let tx1 = t1["tx_id"].as_str().expect("tx_id").to_string();

    let (status, t2) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({"account_id": acc, "date": "2026-01-06", "amount": "-2.50", "note": "výdaj"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "txn2: {t2}");
    let tx2 = t2["tx_id"].as_str().expect("tx_id").to_string();

    let ids: &[(&str, &str)] = &[
        (&book_id, "<book_id>"),
        (&acc, "<account_id>"),
        (&tx1, "<tx_id>"),
        // aj druhé id musí byť aliasované, inak fixture nie je
        // deterministický a drift job by červenal bez zmeny kontraktu
        (&tx2, "<tx_id_2>"),
    ];

    // 1) jeden účet
    let (status, one) = call(&app, Method::GET, &format!("{accounts}/{acc}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{one}");
    write_or_compare("account.json", &normalize_json(&one, ids));

    // 2) zoznam účtov so zostatkom
    let (status, list) = call(&app, Method::GET, &format!("{accounts}?with_balance=1"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    write_or_compare("accounts_list.json", &normalize_json(&list, ids));

    // 3) zostatok
    let (status, bal) = call(&app, Method::GET, &format!("{accounts}/{acc}/balance"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{bal}");
    write_or_compare("balance.json", &normalize_json(&bal, ids));

    // 4) zoznam transakcií
    let (status, txs) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions?account_id={acc}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{txs}");
    write_or_compare("transactions_list.json", &normalize_json(&txs, ids));

    // 5) chybová obálka — aj tá je kontrakt, FE ju mapuje na kódy
    let (status, err) = call(&app, Method::GET, &format!("{accounts}/neexistuje/balance"), Some(&token), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{err}");
    write_or_compare("error_account_not_found.json", &err);

    // 6) D-64: zrušené meno parametra — aj táto 400 je kontrakt, FE ju
    // mapuje na hlášku a musí vedieť, že prichádza
    let (status, retired) = call(
        &app,
        Method::GET,
        &format!("{accounts}?after_date=2026-01-01"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{retired}");
    write_or_compare("error_unknown_query_param.json", &retired);

    // 7) **D-82 (WI 67):** obnova archívu je kontrakt — odpoveď nesie
    //    `missing_attachments`, lebo archív v1 neobsahuje prílohy. FE z toho
    //    dostáva merateľné tvrdenie na drôte, nie vetu v `.arb`. Vyžaduje
    //    file-based úložňu (knižnica archívov je vedľa DB).
    let (shared_b, _dir_b) = temp_store("zaloha");
    let app_b = router_with(shared_b.clone());
    let (book_b, _ch_b, _own_b, tok_b, _seed_b) = book(&app_b, &shared_b, "Zálohová kniha").await;
    let (status, bk) = call(
        &app_b,
        Method::POST,
        &format!("/m/finance/books/{book_b}/backup"),
        Some(&tok_b),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "backup fixture: {bk}");
    let archive_id = bk["archive_id"].as_str().unwrap().to_string();
    let (status, rs) = call(
        &app_b,
        Method::POST,
        "/m/finance/books/restore",
        Some(&tok_b),
        Some(json!({
            "archive_id": archive_id,
            "source_book_id": book_b,
            "name": "Obnova"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "restore fixture: {rs}");
    let new_book = rs["book"]["book_id"].as_str().unwrap().to_string();
    // Aliasujú sa len nestabilné hodnoty (id, hash, čas). Mená polí a ich
    // TYPY (reťazec vs. číslo — D-68) normalizované nie sú: presne tie sa
    // v tomto kontrakte strážia.
    let created_at = rs["book"]["created_at"].as_i64().unwrap().to_string();
    let created_by = rs["book"]["created_by"].as_str().unwrap().to_string();
    let archive_checksum = rs["checksum"].as_str().unwrap().to_string();
    let channel = rs["channel"].as_str().unwrap().to_string();
    let ids_b: &[(&str, &str)] = &[
        (&book_b, "<book_id>"),
        (&new_book, "<new_book_id>"),
        (&archive_id, "<archive_id>"),
        (&channel, "<channel_id>"),
        (&created_by, "<created_by>"),
        (&archive_checksum, "<checksum>"),
        // pečiatka je číslo v JSON — alias sa vkladá už s úvodzovkami, aby
        // normalizovaný súbor zostal platný JSON
        (&format!("\"created_at\": {created_at}"), "\"created_at\": \"<created_at>\""),
    ];
    write_or_compare("restore_book.json", &normalize_json(&rs, ids_b));
}

// ---------------------------------------------------------------------------
// **WI 389 MR2 (D-69/D-74):** kontraktová fixtúra opt-in sekcie reportu
// `book_currency` — súčet v base mene knihy. Fixtúru generuje TETO TEST
// zo živého handlera (`write_or_compare`, pri zmene `UPDATE_CONTRACTS=1`),
// nie je prepísaná z ruky. Odpoveď reportu nemá nestále id (kniha/účet/tx sa
// v tele neocitnú), preto je fixtúra deterministická bez normalizácie.
//
// Tvar: kniha base EUR, tri účty — EUR (base, identita rate 1), USD (kurz
// 0.85 → `converted`), JPY (žiadny kurz → `excluded` `book_rate_missing`).
// Fixtúra tak ukáže obe polohy — `converted` aj `excluded` (#6783 bod 4:
// chýbajúci kurz je explicitne označený, nikdy tichá 1.0).
//
// Meno testu má prefix `kontraktove_fixtures_d69`, takže ho existujúci filter
// jobu `contracts` (`-- kontraktove_fixtures_d69`) zdvihne — žiadna zmena
// `.gitlab-ci.yml` (D-81). FE kópiu `report_book_currency.json` zosynchronizuje
// bot (D-151).
// ---------------------------------------------------------------------------
#[tokio::test]
async fn kontraktove_fixtures_d69_report_book_currency_wi389() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, token, _seed) = book(&app, &shared, "Kontrakt report EUR").await;

    let create_account = |app: &axum::Router, token: &str, book_id: &str, name: &str, currency: &str| {
        let app = app.clone();
        let token = token.to_string();
        let book_id = book_id.to_string();
        let name = name.to_string();
        let currency = currency.to_string();
        async move {
            let (status, resp) = call(
                &app,
                Method::POST,
                &format!("/m/finance/books/{book_id}/accounts"),
                Some(&token),
                Some(json!({"name": name, "type": "checking", "currency": currency})),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED, "účet {currency}: {resp}");
            resp["account_id"].as_str().expect("account_id").to_string()
        }
    };
    let eur = create_account(&app, &token, &book_id, "EUR účet", "EUR").await;
    let usd = create_account(&app, &token, &book_id, "USD účet", "USD").await;
    let jpy = create_account(&app, &token, &book_id, "JPY účet", "JPY").await;

    let create_txn = |app: &axum::Router, token: &str, book_id: &str, account_id: &str, date: &str, amount: &str| {
        let app = app.clone();
        let token = token.to_string();
        let book_id = book_id.to_string();
        let account_id = account_id.to_string();
        let date = date.to_string();
        let amount = amount.to_string();
        async move {
            let (status, resp) = call(
                &app,
                Method::POST,
                &format!("/m/finance/books/{book_id}/transactions"),
                Some(&token),
                Some(json!({"account_id": account_id, "date": date, "amount": amount, "note": "kontrakt"})),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED, "txn {date} {amount}: {resp}");
        }
    };
    create_txn(&app, &token, &book_id, &eur, "2025-01-05", "100.00").await;
    create_txn(&app, &token, &book_id, &usd, "2025-01-06", "50.00").await;
    create_txn(&app, &token, &book_id, &jpy, "2025-01-07", "5000").await;

    // Kurz len pre USD/EUR — JPY/EUR zámerne chýba (excluded case).
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute(
                "INSERT INTO fin_book_rate_history (book_id, pair, date, rate, source, fetched_at) \
                 VALUES (?1, ?2, ?3, ?4, 'mmex', ?5)",
                rusqlite::params![book_id, "USD/EUR", "2025-01-01", "0.85", 1735689600i64],
            )
            .expect("vloženie kontrakt kurzu USD/EUR");
    }

    let (status, rep) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions/report?group_by=month&include_book_currency=1"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "report: {rep}");
    write_or_compare("report_book_currency.json", &rep);
}

// ---------------------------------------------------------------------------
// WI 181 — kontraktová fixtúra enumerujúca typy účtov + error fixtúry
// `invalid_type` / `historical_type`.
//
// FE `!93` (WI 54) skenuje `test/contracts/finance/**` a trvá na tom, že FE
// registry prijme každý typ, ktorý v fixtúre nájde (mapa s `account_id` +
// `type`). Doposiaľ však žiadna fixtúra typy **nevymenovávala** — typ sa v
// nich objavoval len ako hodnota jedného účtu, takže zámok green-oval na
// minimálnej množine a drift typov sa nezistil.
//
// Viazanie na zdroj: fixtúra sa generuje **priamo zo `ACCOUNT_TYPES` a
// `HISTORICAL_TYPES`** (`accounts.rs`) — nie je to prepísaná kópia. CI bez
// `UPDATE_CONTRACTS` porovnáva súbor na disku s tým, čo vyrobí táto slučka z
// konštánt: pridanie typu v `accounts.rs` bez regenerácie fixtúry zčervenie
// `contracts` job; regenerácia zčervenie FE drift job, kým FE typ neprijme.
// Presne tento pár (BE fixtúra + FE zámok) je D-69.
//
// Historické typy **nie sú** v zozname účtov — uzol ich pri create odmieta
// (400 `historical_type`), preto putujú len do poľa `historical_types`.
// FE skener číta typy z máp s `account_id`, takže `shares` nesmie skončiť
// ako účet — FE by ho musel prijímať, čo uzol odmieta.
// ---------------------------------------------------------------------------
#[tokio::test]
async fn kontraktove_fixtures_d69_typy_uctov() {
    use node::modules::finance::accounts;

    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, token, _seed) = book(&app, &shared, "Typy účtov").await;
    let accounts_path = format!("/m/finance/books/{book_id}/accounts");

    // 1) fixtúra enumerujúca wire typy: jeden skutočný účet na typ,
    //    vytvorený cez REST — produktom uzla, nie rukou písaným JSON.
    let mut ids: Vec<(String, String)> = Vec::new();
    for (i, t) in accounts::ACCOUNT_TYPES.iter().enumerate() {
        let (status, resp) = call(
            &app,
            Method::POST,
            &accounts_path,
            Some(&token),
            Some(json!({
                "name": format!("Typ {t}"),
                "type": t,
                "currency": "EUR",
                "initial_balance": "0.00"
            })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "create typu {t}: {resp}");
        let id = resp["account_id"].as_str().expect("account_id").to_string();
        ids.push((id, format!("<account_id_{}>", i + 1)));
    }
    let (status, list) = call(
        &app,
        Method::GET,
        &format!("{accounts_path}?with_balance=1"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let aliases: Vec<(&str, &str)> =
        ids.iter().map(|(real, alias)| (real.as_str(), alias.as_str())).collect();
    let mut fixture = normalize_json(&list, &aliases);
    fixture["historical_types"] = json!(accounts::HISTORICAL_TYPES.to_vec());
    write_or_compare("account_types.json", &fixture);

    // Viazacia časť: fixtúra obsahuje **práve** typy zdroja. `write_or_compare`
    // porovnáva súbor s touto vygenerovanou hodnotou (tak beží v CI); tieto
    // asserty hovoria to isté smerom od zdroja, aby ani beh s
    // `UPDATE_CONTRACTS=1` nezapísal fixtúru, ktorá konštantom neodpovedá.
    let items = fixture["items"].as_array().expect("items");
    assert_eq!(
        items.len(),
        accounts::ACCOUNT_TYPES.len(),
        "fixtúra musí enumerovať práve wire typy z ACCOUNT_TYPES"
    );
    for t in accounts::ACCOUNT_TYPES {
        assert!(
            items.iter().any(|it| it["type"] == json!(t) && it["account_id"].is_string()),
            "fixtúre chýba účet s typom {t}"
        );
    }
    assert_eq!(fixture["historical_types"], json!(accounts::HISTORICAL_TYPES.to_vec()));

    // 2) error fixtúry — doslovné vety uzla, zachytené zo skutočnej
    //    odpovede (nie rukou písané). `invalid_type` NIE JE v `REJECT_CODES`
    //    (`rest_accounts.rs`), preto REST vráti 422 `rejected` s vetou uzla;
    //    `historical_type` namapovaný je na 400. Fixtúra zaznamenáva, čo uzol
    //    **robí**, nie čo si FE praje — to je entire point D-69.
    let (status, err) = call(
        &app,
        Method::POST,
        &accounts_path,
        Some(&token),
        Some(json!({"name": "Typ sporitelny", "type": "savings", "currency": "EUR"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "invalid_type obálka: {err}");
    assert_eq!(
        err["error"],
        json!(format!("invalid_type: type je len {}", accounts::ACCOUNT_TYPES.join(" | "))),
        "veta musí byť produktom ACCOUNT_TYPES, nie kópiou v teste \
         (**D-127:** interná predpona `modul: ` sa z klientskej správy orezáva \
         v mapovaní, fixtúra ju neobsahuje)"
    );
    write_or_compare("error_invalid_type.json", &err);

    let (status, err) = call(
        &app,
        Method::POST,
        &accounts_path,
        Some(&token),
        Some(json!({"name": "Historicky ucet", "type": "shares", "currency": "EUR"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "historical_type obálka: {err}");
    assert_eq!(err["code"], json!("historical_type"));
    assert_eq!(
        err["error"],
        json!("historical_type: typ shares patrí len importu (doc 1018 §2.3)"),
        "historická veta je viazaná na HISTORICAL_TYPES (shares) — zmena konštanty sem siahne \
         (**D-127:** bez interného prefixu `modul: `)"
    );
    write_or_compare("error_historical_type.json", &err);
}

// --- kontrolný súčet lenivo a jeho cache (D-59, variant A) -----------------

/// Trojica z `fin_projection_meta`: `(checksum, projection_version, checksum_version)`.
/// `checksum` je cache, nie záväzný údaj — platí len keď `checksum_version`
/// sedí s `projection_version` (D-59).
fn meta_triplet(shared: &SharedStore, book_id: &str) -> (String, i64, i64) {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(
            "SELECT checksum, projection_version, checksum_version \
             FROM fin_projection_meta WHERE book_id = ?1",
            rusqlite::params![book_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            },
        )
        .unwrap()
}

/// Kniha s účtom a jednou transakciou — okamih, po ktorom cache nesmie byť platná.
/// Drží aj `Ws`, semeno a kanál, lebo ďalší zápis je súčasťou tvrdenia.
struct KnihaD59 {
    app: axum::Router,
    shared: SharedStore,
    book_id: String,
    token: String,
    acc: String,
    ch: ChannelId,
    seed: [u8; 32],
    by: String,
    ws: Ws,
}

async fn kniha_d59(name: &str) -> KnihaD59 {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, token, seed) = book(&app, &shared, name).await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let acc = make_account(&mut ws, &seed, ch, &book_id, &by, 1, "checking", "Účet D59").await;
    let mut k = KnihaD59 {
        app,
        shared,
        book_id,
        token,
        acc,
        ch,
        seed,
        by,
        ws,
    };
    k.add_txn(0x21, "2026-05-01", "10.00").await;
    k
}

impl KnihaD59 {
    /// Pridá transakciu cez WS. Ako metóda, nie samostatná funkcia: deväť
    /// parametrov (`ws, seed, ch, book_id, by, acc, n, date, amount`) je
    /// presne to, čo `KnihaD59` už drží, a clippy má pravdu, že sa to má
    /// nosiť spolu.
    async fn add_txn(&mut self, n: u32, date: &str, amount: &str) {
        ok(
            &mut self.ws,
            &self.seed,
            self.ch,
            &op_value(
                &uid(n),
                "txn_create",
                &self.book_id,
                &self.by,
                now() as i64,
                json!({
                    "tx_id": uid(n + 1),
                    "account_id": self.acc,
                    "date": date,
                    "amount": amount,
                }),
            ),
        )
        .await;
    }
}

async fn detail(k: &KnihaD59) -> Value {
    let (status, body) = call(
        &k.app,
        Method::GET,
        &format!("/m/finance/books/{}", k.book_id),
        Some(&k.token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// **D-59, variant A:** zápis súčet nepočíta, prvý read áno a druhý už nie.
#[tokio::test]
async fn sucet_sa_pocita_len_na_poziadanie_a_cache_drzi() {
    let mut k = kniha_d59("d59-cache").await;

    // (1) po zápise verziu poznáme, súčet nie — cache je neplatná
    let (checksum, version, cached_at) = meta_triplet(&k.shared, &k.book_id);
    assert_eq!(version, finance::FIN_PROJECTION_VERSION);
    assert_eq!(checksum, "", "zápis nesmie vypočítaný súčet ukladať (D-59)");
    assert_eq!(cached_at, 0, "zápis nesmie označiť cache za platnú");

    // (2) prvý read dopočíta a prizná studenú cache
    let first_body = detail(&k).await;
    let first = first_body["checksum"].as_str().unwrap_or_default().to_string();
    assert_eq!(first.len(), 64, "súčet je BLAKE3 hex: {first}");
    assert_eq!(
        first_body["checksum_cache_hit"],
        json!(false),
        "prvý read musí dopočítať: {first_body}"
    );

    // (3) druhý read už len číta a vráti tú istú hodnotu
    let second_body = detail(&k).await;
    assert_eq!(
        second_body["checksum"],
        json!(first),
        "cache musí vrátiť ten istý súčet"
    );
    assert_eq!(
        second_body["checksum_cache_hit"],
        json!(true),
        "druhý read už nesmie počítať: {second_body}"
    );

    // (4) cache je v DB a je viazaná na projection_version
    let (checksum, version, cached_at) = meta_triplet(&k.shared, &k.book_id);
    assert_eq!(checksum, first, "vypočítaný súčet musí byť uložený v meta");
    assert_eq!(cached_at, version, "cache musí byť viazaná na projection_version");

    // (5) ďalší zápis cache zneplatní a read vráti INÝ súčet — inak by cache
    //     bola len stará hodnota, ktorá sa tvrdí ako platná
    k.add_txn(0x31, "2026-05-02", "20.00").await;
    let (checksum, _, cached_at) = meta_triplet(&k.shared, &k.book_id);
    assert_eq!(checksum, "", "zápis musí zneplatniť cache (D-59)");
    assert_eq!(cached_at, 0, "zápis nesmie nechať cache za platnú");
    let third_body = detail(&k).await;
    let third = third_body["checksum"].as_str().unwrap_or_default().to_string();
    assert_ne!(third, first, "súčet sa musí meniť so zmenou projekcie");
    assert_eq!(
        third_body["checksum_cache_hit"],
        json!(false),
        "read po zápise opäť počíta: {third_body}"
    );
}

/// **Falzifikácia cache:** súčet s platnou verziou sa nesmie dopočítavať.
/// Bez tohto testu by predchádzajúci dokazoval len „počíta sa vždy“.
#[tokio::test]
async fn cache_s_platnou_verziou_sa_neprepocitava() {
    let k = kniha_d59("d59-tamper").await;
    let real = detail(&k).await["checksum"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert_eq!(real.len(), 64, "skutočný súčet: {real}");

    // (a) falzifikuj uložený súčet, ale NECHAJ verziu sedieť — read musí
    //     vrátiť cache. Toto je zmena správania, nie textu.
    {
        let mut s = k.shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute(
                "UPDATE fin_projection_meta SET checksum = 'falsny-sucet' WHERE book_id = ?1",
                rusqlite::params![k.book_id.as_str()],
            )
            .unwrap();
    }
    let body = detail(&k).await;
    assert_eq!(
        body["checksum"],
        json!("falsny-sucet"),
        "súčet s platnou projection_version sa má čítať z cache"
    );

    // (b) zneplatni cache posunom verzie — read musí dopočítať ten istý súčet
    {
        let mut s = k.shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute(
                "UPDATE fin_projection_meta SET checksum_version = 0 WHERE book_id = ?1",
                rusqlite::params![k.book_id.as_str()],
            )
            .unwrap();
    }
    let body = detail(&k).await;
    let recomputed = body["checksum"].as_str().unwrap_or_default().to_string();
    assert_eq!(recomputed, real, "zneplatnená cache sa musí dopočítať identicky");
    assert_ne!(recomputed, "falsny-sucet", "zneplatnená cache sa nesmie vrátiť");
    assert_eq!(
        body["checksum_cache_hit"],
        json!(false),
        "read po zneplatnení opäť počíta"
    );
}

/// **D-59, test 1:** súčet počítaný na požiadanie sa rovná súčtu po rebuildе.
#[tokio::test]
async fn sucet_z_cache_sa_rovna_suctu_po_rebuilde() {
    let k = kniha_d59("d59-rebuild").await;
    let live = detail(&k).await["checksum"]
        .as_str()
        .unwrap_or_default()
        .to_string();

    let rebuilt = {
        let mut s = k.shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &k.book_id).unwrap()
    };
    assert_eq!(
        rebuilt, live,
        "súčet počítaný na požiadanie = súčet po rebuildе (D-59, D-35)"
    );

    // rebuild nechal cache čistú — inak by ďalší read počítal zbytočne
    let (checksum, version, cached_at) = meta_triplet(&k.shared, &k.book_id);
    assert_eq!(checksum, rebuilt, "po rebuildе musí byť súčet uložený");
    assert_eq!(cached_at, version, "po rebuildе musí byť cache platná");
}

// --- D-64: meno parametra musí opisovať jeho obsah ------------------------

/// **D-64 — stránkovanie účtov ide po mene.** Parameter sa volal
/// `after_date`, hoci kľúč je `(name, account_id)`. Cesta bola bez testu;
/// premenovať parameter, o ktorom nik netvrdí, čo robí, by bolo menenie
/// kontraktu bez dôkazu — preto test pridávam spolu s menom.
#[tokio::test]
async fn rest_strankovanie_uctov_po_mene_d64() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, token, _seed) = book(&app, &shared, "keyset mena").await;
    let accounts = format!("/m/finance/books/{book_id}/accounts");
    // zámerné neporadie: poradie vytvorenia nesmie rozhodnúť výsledok
    for name in ["D-ucto", "A-ucto", "C-ucto", "B-ucto"] {
        let (status, resp) = call(
            &app,
            Method::POST,
            &accounts,
            Some(&token),
            Some(json!({"name": name, "type": "checking", "currency": "EUR"})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{name}: {resp}");
    }

    let mut seen: Vec<String> = Vec::new();
    let (mut after_name, mut after_id) = (String::new(), String::new());
    for _ in 0..10 {
        let (status, body) = call(
            &app,
            Method::GET,
            &format!("{accounts}?limit=2&after_name={after_name}&after_id={after_id}"),
            Some(&token),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "strana: {body}");
        let items = body["items"].as_array().cloned().unwrap_or_default();
        if items.is_empty() {
            break;
        }
        for it in &items {
            seen.push(it["name"].as_str().unwrap().to_string());
        }
        let last = items.last().unwrap();
        after_name = last["name"].as_str().unwrap().to_string();
        after_id = last["account_id"].as_str().unwrap().to_string();
        if items.len() < 2 {
            break;
        }
    }
    assert_eq!(
        seen,
        vec!["A-ucto", "B-ucto", "C-ucto", "D-ucto"],
        "keyset po mene, bez duplicít a medzier: {seen:?}"
    );
}

/// **D-64 — staré mená sa rušia bez aliasu, ale hlasno.** axum neznámy
/// parameter prehliadne: klient s `after_date` na účtoch by dostal prvú
/// stranu a myslel by si, že stránkuje. Tichá chyba je horšia ako 400,
/// preto kód `unknown_query_param` a nové meno v správe.
///
/// Druhá polovica testu je dôležitejšia ako prvá: stráž nesmie zasiahnuť
/// routy, kde je meno poctivé — `include_trashed` pri účtoch (kôš skutočne
/// je) a `after_date` pri transakciách (kľúč je `(date, tx_id)`).
#[tokio::test]
async fn rest_retirovane_mena_hlasia_400_d64() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, token, _seed) = book(&app, &shared, "d64 mena").await;
    let accounts = format!("/m/finance/books/{book_id}/accounts");
    let txns = format!("/m/finance/books/{book_id}/transactions");

    let (status, resp) = call(
        &app,
        Method::GET,
        &format!("{accounts}?after_date=2026-01-01"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "účty `after_date`: {resp}");
    assert_eq!(resp["code"].as_str(), Some("unknown_query_param"), "{resp}");
    assert!(
        resp["error"].as_str().unwrap_or_default().contains("after_name"),
        "400 bez nového mena je na nič: {resp}"
    );

    let (status, resp) = call(
        &app,
        Method::GET,
        &format!("{accounts}?include_trashed=1"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "účty `include_trashed` musia zostať platné: {resp}");

    let (status, resp) = call(
        &app,
        Method::GET,
        &format!("{txns}?after_date=2026-01-01"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "transakcie `after_date` musia zostať platné: {resp}");
}

// --- D-74: request fixtures sú zmluva, nie poznámka ----------------------

/// Adresár s **požiadavkovými** fixtures (D-74). Na rozdiel od odpovedných
/// fixtures sa **nepíšu z behu** — sú autorom zadefinované očakávania, ktoré
/// test musí overiť voči skutočnému handleru. Práve preto ich môže FE čítať
/// ako tabuľku a FakeNode sa podľa nich musí správať.
fn requests_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/finance/requests")
}

/// Verzia účtu práve teraz — PUT vyžaduje `expected_version` a bez aktuálnej
/// hodnoty by neplatný príklad zlyhal na `expected_version`, nie na tvare sumy.
async fn acct_version(app: &axum::Router, token: &str, book_id: &str, acct: &str) -> i64 {
    let (st, one) = call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/accounts/{acct}"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "náhľad účtu {acct}: {one}");
    one["version"].as_i64().unwrap_or(-1)
}

/// Verzia transakcie práve teraz — aj PUT transakcie je optimistic locked.
/// Bez aktuálnej hodnoty by neplatný príklad padol na `expected_version`
/// a test by tvrdil, že strážca sumy funguje, pritom by o ňom nič nepovedal.
async fn txn_version(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    tx_id: &str,
) -> i64 {
    let (st, list) = call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions?limit=100"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "list transakcií: {list}");
    let row = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["tx_id"].as_str() == Some(tx_id))
        .unwrap_or_else(|| panic!("transakcia {tx_id} nie je v zozname: {list}"));
    row["version"].as_i64().unwrap_or(-1)
}

/// Uložená suma nohy ako reťazec minor jednotiek (D-68) z náhľadu knihy.
/// **WI 123 N4:** prevod má nohy **dve** a žijú v rôznych knihách, takže
/// čítanie musí vedieť, ktorej knihy sa pýtať.
async fn leg_minor(app: &axum::Router, token: &str, book_id: &str, tx_id: &str) -> String {
    let (st, list) = call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions?limit=100"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "list transakcií: {list}");
    let row = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["tx_id"].as_str() == Some(tx_id))
        .unwrap_or_else(|| panic!("noha {tx_id} nie je v zozname knihy {book_id}: {list}"));
    row["amount_minor"].as_str().unwrap_or("<chýba>").to_string()
}

/// **D-74:** každý príklad z `contracts/finance/requests/*.json` sa pošle do
/// **skutočného handlera** a test overí (a) či ho prijme alebo odmietne a
/// (b) aká uložená hodnota `*_minor` z neho vznikne.
///
/// Bez tohto testu by fixtures boli len text, ktorý si FE môže vysvetliť po
/// svojom — presne tá diera, ktorú D-74 popisuje (FakeNode mal pre vstupy
/// vlastnú tretiu sémantiku).
///
/// **WI 123 N4:** suma prevodu je peňažný vstup, preto patrí do tohto
/// peňažného namespace (`requests/transfer_amount.json`). Prevod má dve
/// nohy v dvoch knihách — test preto číta obe a overuje, že majú oporné
/// znamienko (D-35), nie len tú, ktorú píše fixtúra.
#[tokio::test]
async fn d74_request_fixtures_drzi_actual_handler() {
    let dir = requests_dir();
    let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("adresár {:?} musí existovať (D-74): {e}", dir))
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().map(|x| x == "json").unwrap_or(false))
        .collect();
    files.sort();
    assert!(
        !files.is_empty(),
        "chýbajú request fixtures — D-74 vyžaduje pre každú zápisovú operáciu aspoň jeden platný a jeden neplatný príklad"
    );

    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, token, _seed) = book(&app, &shared, "request-fixtures").await;

    // **WI 123 N4:** `txn_transfer` je peňažný vstup a potrebuje **druhú**
    // knihu, v ktorej má volajúci právo zapisovať (WI 90: dve oprávnenia,
    // nie jedno). Kniha je jedna pre všetky transferové fixtúry; účty v nej
    // sa menujú názvom súboru — rovnaké pravidlo ako vyššie, inak by sa
    // druhá fixtúra zrazila na `duplicate_name`.
    let (to_book, _to_ch, _to_owner, to_token, _to_seed) =
        book(&app, &shared, "request-fixtures-ciel").await;
    let (st, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{to_book}/members"),
        Some(&to_token),
        // `book()` menuje ownera ako „owner-<názov knihy>“; v cieľovej
        // knihe stačí rola, ktorá smie zapisovať transakcie
        Some(json!({"account": "owner-request-fixtures", "role": "member"})),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "člen pre transferové fixtúry: {resp}");

    for path in &files {
        let raw = std::fs::read_to_string(path).unwrap();
        let fx: Value = serde_json::from_str(&raw).unwrap();
        let op = fx["op"].as_str().unwrap().to_string();
        let field = fx["field"].as_str().unwrap().to_string();
        let name = path.file_name().unwrap().to_str().unwrap().to_string();

        // účet, do ktorého zapisujeme (transakcie i credit_limit ho potrebujú)
        let (st, resp) = call(
            &app,
            Method::POST,
            &format!("/m/finance/books/{book_id}/accounts"),
            Some(&token),
            Some(json!({
                // meno cez **názov súboru**, nie cez operáciu: jedna
                // operácia môže mať viac fixtúr (`account_create` má
                // `initial_balance` aj `credit_limit`) a zdieľané meno by
                // druhú fixtúru zrazilo na `duplicate_name` skôr, než vôbec
                // niečo vypovie o sume
                "name": format!("Fix ucet {name}"),
                "type": "checking",
                "currency": "EUR",
                "initial_balance": "0.00"
            })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED, "účet pre fixture {name}: {resp}");
        let acct = resp["account_id"].as_str().unwrap().to_string();

        // Cieľový účet prevodu — len pre transferové fixtúry. Vytvára ho
        // **owner cieľovej knihy**, nie volajúci fixture: `account_create`
        // vyžaduje owner/manager, a volajúci je v cieľovej knihe `member`.
        let mut to_acct = String::new();
        if op == "txn_transfer" {
            let (st, resp) = call(
                &app,
                Method::POST,
                &format!("/m/finance/books/{to_book}/accounts"),
                Some(&to_token),
                Some(json!({
                    "name": format!("Fix ciel {name}"),
                    "type": "checking",
                    "currency": "EUR",
                    "initial_balance": "0.00"
                })),
            )
            .await;
            assert_eq!(st, StatusCode::CREATED, "cieľový účet pre fixture {name}: {resp}");
            to_acct = resp["account_id"].as_str().unwrap().to_string();
        }

        // **F1 z review !51 (komentár 711):** `txn_update` je peňažný vstup a
        // na rozdiel od `txn_create` potrebuje existujúcu transakciu. Bez
        // nej by neplatný príklad padol na 404 a test by nič nevypovedal o
        // strážcovi sumy. Zakladáme preto platnú transakciu.
        let mut tx_id = String::new();
        if op == "txn_update" {
            let (st, resp) = call(
                &app,
                Method::POST,
                &format!("/m/finance/books/{book_id}/transactions"),
                Some(&token),
                Some(json!({
                    "account_id": acct,
                    "date": "2026-04-04",
                    "amount": "10.00"
                })),
            )
            .await;
            assert_eq!(st, StatusCode::CREATED, "úvodná transakcia pre fixture {name}: {resp}");
            tx_id = resp["tx_id"].as_str().unwrap().to_string();
        }

        // Prázdny obal na príklad: doplníme len to, čo fixture **nezakazuje**,
        // aby neplatný príklad nespadol na inej príčine, než skúma.
        let make_body = |req: &Value, tag: &str| -> Value {
            let mut m = req.as_object().unwrap().clone();
            match op.as_str() {
                "txn_create" => {
                    m.insert("account_id".into(), json!(acct));
                    m.insert("date".into(), json!("2026-04-04"));
                }
                // **WI 123 N4:** prevod má o dve povinné polia viac ako
                // transakcia — bez nich by každý príklad padol na 400
                // `missing field` a nevypovedal nič o strážcovi sumy.
                "txn_transfer" => {
                    m.insert("account_id".into(), json!(acct));
                    m.insert("to_book_id".into(), json!(to_book));
                    m.insert("to_account_id".into(), json!(to_acct));
                    m.insert("date".into(), json!("2026-04-04"));
                }
                "account_create" => {
                    if !m.contains_key("name") {
                        m.insert("name".into(), json!(format!("Fix {tag}")));
                    }
                    if !m.contains_key("type") {
                        m.insert("type".into(), json!("checking"));
                    }
                    if !m.contains_key("currency") {
                        m.insert("currency".into(), json!("EUR"));
                    }
                }
                _ => {}
            }
            Value::Object(m)
        };

        // --- platné príklady: MUSIA byť prijaté a uložené s presnou minor hodnotou
        for (i, v) in fx["valid"].as_array().unwrap().iter().enumerate() {
            let req = v["request"].clone();
            let expected = v["stored_minor"].as_str().unwrap().to_string();
            let shown = req
                .get(field.as_str())
                .and_then(|v| v.as_str())
                .unwrap_or("?")
                .to_string();
            let mut body = make_body(&req, &format!("{name}-valid{i}"));
            if op == "account_update" {
                let ver = acct_version(&app, &token, &book_id, &acct).await;
                body
                    .as_object_mut()
                    .unwrap()
                    .insert("expected_version".into(), json!(ver));
            } else if op == "txn_update" {
                // **WI 162 rez 2:** fixtúra smie `expected_version` zadať
                // sama. Dovtedy sa dopĺňal bez výhradky, lebo ho žiadna
                // peňažná fixtúra nepotrebovala — a pritom práve tento kľúč
                // WI 162 mení. Doplniť ho nasilu by z neplatného príkladu
                // s úmyselne zlou verziou urobilo platný, teda fixtúru,
                // ktorá nič nevypovedá.
                if !body
                    .as_object()
                    .unwrap()
                    .contains_key("expected_version")
                {
                    let ver = txn_version(&app, &token, &book_id, &tx_id).await;
                    body
                        .as_object_mut()
                        .unwrap()
                        .insert("expected_version".into(), json!(ver));
                }
            }
            let (method, url) = match op.as_str() {
                "txn_create" => (Method::POST, format!("/m/finance/books/{book_id}/transactions")),
                "account_create" => (Method::POST, format!("/m/finance/books/{book_id}/accounts")),
                "account_update" => (
                    Method::PUT,
                    format!("/m/finance/books/{book_id}/accounts/{acct}"),
                ),
                "txn_update" => (
                    Method::PUT,
                    format!("/m/finance/books/{book_id}/transactions/{tx_id}"),
                ),
                "txn_transfer" => (
                    Method::POST,
                    format!("/m/finance/books/{book_id}/transfers"),
                ),
                // **F1 (komentár 711):** panika bez mena by reviewerovi
                // nepovedala nič. Nová fixtúra s novou operáciou MUSÍ byť
                // doplnená sem, inak je to chyba testu, nie uzla.
                other => panic!(
                    "fixture {name}: operácia {other} nie je v teste — pridaj \
                     rutu a čítanie uloženej hodnoty (D-74)"
                ),
            };
            let (st, resp) = call(&app, method, &url, Some(&token), Some(body)).await;
            assert!(
                st.is_success(),
                "platný príklad {field}={shown} musel byť prijatý (fixture {name}): {resp}"
            );

            // Uloženú hodnotu čítame podľa **poľa**, nie podľa operácie:
            // `account_create` má dve peňažné polia (`initial_balance` aj
            // `credit_limit`) a čítať vždy to isté by znamenalo, že druhého
            // strážcu test vôbec nevidí — presne diera z F1 (komentár 711).
            let stored = match field.as_str() {
                // **WI 123 N4:** prevod má dve nohy v dvoch knihách.
                // `stored_minor` fixtúry je hodnota **cieľovej** nohy;
                // zdrojová musí byť jej záporná hodnota (D-35: peniaze sa
                // nikdy nezapočítavajú dvakrát). Test číta obe strany, nie
                // len tú, ktorú píše fixtúra — inak by dokazovala polovicu.
                "amount" if op == "txn_transfer" => {
                    let tx_to = resp["tx_id_to"]
                        .as_str()
                        .unwrap_or("<chýba tx_id_to>")
                        .to_string();
                    let tx_from = resp["tx_id_from"]
                        .as_str()
                        .unwrap_or("<chýba tx_id_from>")
                        .to_string();
                    let want_from = match expected.strip_prefix('-') {
                        Some(pos) => pos.to_string(),
                        None => format!("-{expected}"),
                    };
                    let from = leg_minor(&app, &token, &book_id, &tx_from).await;
                    assert_eq!(
                        from, want_from,
                        "fixture {name}: zdrojová noha prevodu má byť {want_from}, uložená je {from} (D-35)"
                    );
                    leg_minor(&app, &token, &to_book, &tx_to).await
                }
                "amount" => {
                    let tx = if op == "txn_create" {
                        resp["tx_id"].as_str().unwrap().to_string()
                    } else {
                        tx_id.clone()
                    };
                    let (st2, list) = call(
                        &app,
                        Method::GET,
                        &format!("/m/finance/books/{book_id}/transactions?limit=100"),
                        Some(&token),
                        None,
                    )
                    .await;
                    assert_eq!(st2, StatusCode::OK, "list transakcií: {list}");
                    let row = list["items"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|r| r["tx_id"].as_str() == Some(tx.as_str()))
                        .unwrap_or_else(|| panic!("transakcia {tx} nie je v zozname: {list}"));
                    row["amount_minor"].as_str().unwrap_or("<chýba>").to_string()
                }
                "initial_balance" => {
                    let id = if op == "account_create" {
                        resp["account_id"].as_str().unwrap().to_string()
                    } else {
                        acct.clone()
                    };
                    let (st2, one) = call(
                        &app,
                        Method::GET,
                        &format!("/m/finance/books/{book_id}/accounts/{id}"),
                        Some(&token),
                        None,
                    )
                    .await;
                    assert_eq!(st2, StatusCode::OK, "náhľad účtu: {one}");
                    one["initial_balance_minor"]
                        .as_str()
                        .unwrap_or("<chýba>")
                        .to_string()
                }
                "credit_limit" => {
                    let id = if op == "account_create" {
                        resp["account_id"].as_str().unwrap().to_string()
                    } else {
                        acct.clone()
                    };
                    let (st2, one) = call(
                        &app,
                        Method::GET,
                        &format!("/m/finance/books/{book_id}/accounts/{id}"),
                        Some(&token),
                        None,
                    )
                    .await;
                    assert_eq!(st2, StatusCode::OK, "náhľad účtu: {one}");
                    one["credit_limit_minor"].as_str().unwrap_or("<chýba>").to_string()
                }
                other => unreachable!("neznáme peňažné pole {other} (pridaj ho sem)"),
            };
            assert_eq!(
                stored, expected,
                "fixture {name}: {field}={shown} sa má uložiť ako minor {expected}, uložené je {stored}"
            );
        }

        // --- odmietané príklady: MUSIA padnúť presne na ten kód, ktorý píše
        //     fixture. Sú dve vrstvy a obe sú súčasťou zmluvy:
        //     `invalid` = suma je, ale sedí zle ku škále (400 `amount_format`),
        //     `shape_invalid` = nie je to suma vôbec (422 `rejected`, `validate_shape`).
        //     Jeden test preto, lebo hranica medzi nimi sa nesmie samovoľne posunúť.
        let mut rejects: Vec<(&str, &Value)> = Vec::new();
        for e in fx["invalid"].as_array().unwrap() {
            rejects.push(("invalid", e));
        }
        if let Some(extra) = fx.get("shape_invalid").and_then(|v| v.as_array()) {
            for e in extra {
                rejects.push(("shape_invalid", e));
            }
        }
        for (i, (layer, inv)) in rejects.iter().enumerate() {
            let req = inv["request"].clone();
            let want_code = inv["error_code"].as_str().unwrap().to_string();
            let want_status = inv["status"].as_i64().unwrap() as u16;
            let shown = req
                .get(field.as_str())
                .and_then(|v| v.as_str())
                .unwrap_or("?")
                .to_string();
            let mut body = make_body(&req, &format!("{name}-rej{i}"));
            if op == "account_update" {
                let ver = acct_version(&app, &token, &book_id, &acct).await;
                body
                    .as_object_mut()
                    .unwrap()
                    .insert("expected_version".into(), json!(ver));
            } else if op == "txn_update" {
                // **WI 162 rez 2:** fixtúra smie `expected_version` zadať
                // sama. Dovtedy sa dopĺňal bez výhradky, lebo ho žiadna
                // peňažná fixtúra nepotrebovala — a pritom práve tento kľúč
                // WI 162 mení. Doplniť ho nasilu by z neplatného príkladu
                // s úmyselne zlou verziou urobilo platný, teda fixtúru,
                // ktorá nič nevypovedá.
                if !body
                    .as_object()
                    .unwrap()
                    .contains_key("expected_version")
                {
                    let ver = txn_version(&app, &token, &book_id, &tx_id).await;
                    body
                        .as_object_mut()
                        .unwrap()
                        .insert("expected_version".into(), json!(ver));
                }
            }
            let (method, url) = match op.as_str() {
                "txn_create" => (Method::POST, format!("/m/finance/books/{book_id}/transactions")),
                "account_create" => (Method::POST, format!("/m/finance/books/{book_id}/accounts")),
                "account_update" => (
                    Method::PUT,
                    format!("/m/finance/books/{book_id}/accounts/{acct}"),
                ),
                "txn_update" => (
                    Method::PUT,
                    format!("/m/finance/books/{book_id}/transactions/{tx_id}"),
                ),
                "txn_transfer" => (
                    Method::POST,
                    format!("/m/finance/books/{book_id}/transfers"),
                ),
                // **F1 (komentár 711):** panika bez mena by reviewerovi
                // nepovedala nič. Nová fixtúra s novou operáciou MUSÍ byť
                // doplnená sem, inak je to chyba testu, nie uzla.
                other => panic!(
                    "fixture {name}: operácia {other} nie je v teste — pridaj \
                     rutu a čítanie uloženej hodnoty (D-74)"
                ),
            };
            let (st, resp) = call(&app, method, &url, Some(&token), Some(body)).await;
            assert_eq!(
                st.as_u16(),
                want_status,
                "príklad {layer}: {field}={shown} musel vrátiť {want_status} (fixture {name}): {resp}"
            );
            assert_eq!(
                resp["code"].as_str().unwrap_or("<žiadny>"),
                want_code,
                "príklad {layer}: {field}={shown} musí mať kód {want_code} (fixture {name}): {resp}"
            );
        }
    }
}

// --- WI 149: neznámy kľúč sa nesmie ticho prehltnúť (D-64) ---------------

/// Počet záznamov logu kanála — dôkaz, že odmietnutie nenechalo dieru ani
/// prírastok (D-37). Helper je zámerne identický s `finance_wi90_transfer.rs`.
fn log_len(shared: &SharedStore, ch: &ChannelId) -> usize {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.channel_log(ch).unwrap().len()
}

/// Počet uložených transakcií knihy — dôkaz, že odmietnutý dopyt nič nezapísal.
fn txn_count(shared: &SharedStore, book_id: &str) -> i64 {
    q_i64(
        shared,
        "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1",
        &[&book_id],
    )
}

/// Založ knihu + jeden účet RESTom; vráti `(book_id, channel, token, account_id)`.
async fn kniha_a_ucet(
    app: &axum::Router,
    shared: &SharedStore,
    name: &str,
) -> (String, ChannelId, String, String) {
    let (book_id, ch, _owner, token, _seed) = book(app, shared, name).await;
    let (st, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(&token),
        Some(json!({
            "name": format!("Wi149 účet {name}"),
            "type": "checking",
            "currency": "EUR",
            "initial_balance": "0.00"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "účet pre {name}: {resp}");
    let acc = resp["account_id"].as_str().unwrap().to_string();
    (book_id, ch, token, acc)
}

/// **WI 149, REST:** neznámy kľúč v `POST …/transactions` musí byť 422 so
/// strojovým kódom `unknown_field` a nesmie nič zapísať.
///
/// Pred zmenou bol tento istý dopyt **201 Created**: serde zahodil `amounte`
/// a uzol uložil transakciu so sumou z `amount`. To je presne tá tichá
/// lživosť, ktorú zakazuje D-64 — klient s preklepom dostal potvrdenie.
#[tokio::test]
async fn wi149_rest_txn_create_neznamy_kluc_422_a_nic_sa_nezapise() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, token, acc) = kniha_a_ucet(&app, &shared, "wi149-create").await;

    let log_pred = log_len(&shared, &ch);
    let tx_pred = txn_count(&shared, &book_id);

    let (st, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({
            "account_id": acc,
            "date": "2026-04-04",
            "amount": "10.00",
            "amounte": "99.00"
        })),
    )
    .await;

    assert_eq!(
        st,
        StatusCode::UNPROCESSABLE_ENTITY,
        "neznámy kľúč musí byť 422, nie 201: {resp}"
    );
    assert_eq!(
        resp["code"].as_str(),
        Some("unknown_field"),
        "klient sa rozhoduje podľa strojového kódu (D-68/D-75): {resp}"
    );
    assert!(
        resp["error"]
            .as_str()
            .unwrap_or("")
            .contains("kľúč „amounte“"),
        "správa musí menovať kľúč, ktorý nepoznáme — po slovensky, nie surovou \
         serde vetou (WI 330): {resp}"
    );
    assert!(
        !resp["error"].as_str().unwrap_or("").contains("unknown field"),
        "klient nesmie dostať surovú serde vetu ani súradnicu `at line …` (WI 330): {resp}"
    );

    assert_eq!(
        txn_count(&shared, &book_id),
        tx_pred,
        "odmietnutý dopyt nesmie zapísať transakciu"
    );
    assert_eq!(
        log_len(&shared, &ch),
        log_pred,
        "odmietnutie nesmie nechať dieru v poradí logu (D-37)"
    );
}

/// **WI 149, WS:** tá istá vrstva na druhej ceste. D-37 žiada jednu
/// validáciu — test preto musí existovať pre WS aj pre REST, inak by
/// zmena mohla platiť len na jednej.
#[tokio::test]
async fn wi149_ws_txn_create_neznamy_kluc_reject_a_nedieravy_log() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, _tok, seed) = book(&app, &shared, "wi149-ws-create").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let acc = make_account(&mut ws, &seed, ch, &book_id, &by, 1, "checking", "Wi149 WS").await;

    let log_pred = log_len(&shared, &ch);

    rejected(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x40),
            "txn_create",
            &book_id,
            &by,
            now() as i64,
            json!({
                "tx_id": uuid(0x41),
                "account_id": acc,
                "date": "2026-04-04",
                "amount": "10.00",
                "amounte": "99.00"
            }),
        ),
        "unknown_field",
    )
    .await;

    assert_eq!(
        log_len(&shared, &ch),
        log_pred,
        "WS reject nesmie nechať dieru v logu (D-37)"
    );
    assert_eq!(
        txn_count(&shared, &book_id),
        0,
        "odmietnutá transakcia nesmie byť uložená"
    );
}

/// **WI 149, REST:** neznámy kľúč pri `txn_update` musí byť 422 so kódom
/// `unknown_field` a nesmie prepísať sumu. Nie je to 409: neznámy kľúč nie
/// je konflikt so stavom knihy.
///
/// **Čo tento test NEMERIA:** poradie v `REJECT_CODES`. Cesta ide cez DTO
/// (`CodedJson`), ktoré odpovie skôr, než sa vôbec zavolá `reject()` —
/// overilo sa to mutáciou (vybraním položky z tabuľky): tento test prešiel,
/// hoci doménová vetva by bez nej dala 409. Poradie preto meria unit test
/// `reject_mapuje_unknown_field_pred_expected_version` priamo na `reject()`.
#[tokio::test]
async fn wi149_txn_update_neznamy_kluc_422_a_nie_409() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, token, acc) = kniha_a_ucet(&app, &shared, "wi149-update").await;

    let (st, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({"account_id": acc, "date": "2026-04-04", "amount": "10.00"})),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "úvodná transakcia: {resp}");
    let tx = resp["tx_id"].as_str().unwrap().to_string();

    let ver = txn_version(&app, &token, &book_id, &tx).await;
    let log_pred = log_len(&shared, &ch);

    let (st, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/transactions/{tx}"),
        Some(&token),
        Some(json!({
            "amount": "20.00",
            "amounte": "99.00",
            "expected_version": ver
        })),
    )
    .await;

    assert_eq!(
        st,
        StatusCode::UNPROCESSABLE_ENTITY,
        "neznámy kľúč pri zmene musí byť 422: {resp}"
    );
    assert_eq!(
        resp["code"].as_str(),
        Some("unknown_field"),
        "klient sa rozhoduje podľa strojového kódu (D-68/D-75): {resp}"
    );
    assert_eq!(
        leg_minor(&app, &token, &book_id, &tx).await,
        "1000",
        "odmietnutá zmena nesmie prepísať sumu"
    );
    assert_eq!(
        log_len(&shared, &ch),
        log_pred,
        "odmietnutie nesmie nechať dieru v logu (D-37)"
    );
}

/// **WI 149, WS:** neznámy kľúč pri `txn_update` a zároveň dôkaz, že
/// **povolené** kľúče naďalej prechádzajú — bez neho by test o neznamom
/// kľúči mohol prechádzať aj vtedy, keď brána odmieta všetko.
#[tokio::test]
async fn wi149_ws_txn_update_neznamy_kluc_a_povolene_kluce_prechadzaju() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, token, seed) = book(&app, &shared, "wi149-ws-update").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);
    let acc = make_account(&mut ws, &seed, ch, &book_id, &by, 1, "checking", "Wi149 WS2").await;
    let tx = uuid(0x42);
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x43),
            "txn_create",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": tx, "account_id": acc, "date": "2026-04-04", "amount": "10.00"}),
        ),
    )
    .await;

    let log_pred = log_len(&shared, &ch);
    rejected(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x44),
            "txn_update",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": tx, "amount": "20.00", "amounte": "99.00"}),
        ),
        "unknown_field",
    )
    .await;
    assert_eq!(
        log_len(&shared, &ch),
        log_pred,
        "WS reject nesmie nechať dieru v logu (D-37)"
    );
    assert_eq!(
        leg_minor(&app, &token, &book_id, &tx).await,
        "1000",
        "odmietnutá zmena nesmie prepísať sumu"
    );

    // Povolené kľúče (`splits`, `expected_version`) musia stále prejsť.
    // `expected_version` je pole **obálky** `fin.op` (`parse_op`); v `data`
    // je povolený, ale uzol ho odtiaľ nečíta — preto tu slúži ako dôkaz,
    // že brána povolený kľúč **neodmieta**, nie že by ho aplikovala.
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x45),
            "txn_update",
            &book_id,
            &by,
            now() as i64,
            json!({
                "tx_id": tx,
                "amount": "12.00",
                "expected_version": 1,
                // WS klient posiela `split_id` sám — na rozdiel od RESTu,
                // kde ho dopĺňa `ensure_split_ids`.
                "splits": [
                    {"split_id": uuid(0x50), "amount": "7.00", "note": "a"},
                    {"split_id": uuid(0x51), "amount": "5.00", "note": "b"}
                ]
            }),
        ),
    )
    .await;
    assert_eq!(
        leg_minor(&app, &token, &book_id, &tx).await,
        "1200",
        "povolené kľúče sa musia aplikovať"
    );
}

/// **WI 149:** `account_id` v `txn_update` musí **stále** dostať menované
/// odmietnutie `account_immutable`, nie všeobecné `unknown_field`.
///
/// Dôvod, prečo to nie je samozrejmosť: `deny_unknown_fields` by z
/// `account_id` urobilo neznámy kľúč a odpoveď by bola slabšia ako dnes —
/// klient by nevedel, že transakciu nemožno presunúť medzi účtami. DTO ho
/// preto vedome deklaruje a handler ho vloží do `data`, kde ho
/// `validate_shape` odmietne **skôr**, než príde na `reject_unknown_keys`.
///
/// Strojový kód tohto odmietnutia bol počas WI 149 všeobecný `rejected`
/// (`account_immutable` v `REJECT_CODES` nebolo). Od WI 162 má vlastný kód;
/// tento test ostáva na svojich asertocho — menovaný dôvod a to, že to **nie
/// je** `unknown_field` — a presný kód pinuje
/// `wi162_txn_update_account_id_vracia_kod_account_immutable`.
#[tokio::test]
async fn wi149_txn_update_account_id_stale_account_immutable() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, _ch, token, acc) = kniha_a_ucet(&app, &shared, "wi149-immutable").await;

    let (st, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({"account_id": acc, "date": "2026-04-04", "amount": "10.00"})),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "úvodná transakcia: {resp}");
    let tx = resp["tx_id"].as_str().unwrap().to_string();
    let ver = txn_version(&app, &token, &book_id, &tx).await;

    let (st, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/transactions/{tx}"),
        Some(&token),
        Some(json!({"account_id": acc, "expected_version": ver})),
    )
    .await;

    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{resp}");
    assert_ne!(
        resp["code"].as_str(),
        Some("unknown_field"),
        "`account_id` nie je neznámy kľúč — menované odmietnutie musí vyhrať: {resp}"
    );
    assert!(
        resp["error"]
            .as_str()
            .unwrap_or("")
            .contains("account_immutable"),
        "klient musí počuť, že transakciu nemožno presunúť medzi účtami: {resp}"
    );
}

/// **WI 162, REST:** `PUT …/transactions/{t}` s `account_id` musí dostať
/// strojový kód **`account_immutable`**, nie všeobecné `rejected`.
///
/// WI 149 zanechala vec vecne v poriadku — brána odpovie menovaným dôvodom —
/// ale strojovo nerozlíšiteľne: `account_immutable` nebolo v `REJECT_CODES`,
/// takže `reject()` padol na fallback a klient rozlíšil odmietnutie len z
/// prekladateľného textu. To je presne to, čomu sa D-68/D-75 vyhýbajú.
///
/// **Status sa nemení a test to pinuje:** fallback v `reject()` bol 422 aj
/// pred zmenou a nová položka v tabuľke má 422. Zmerané priamo na `reject()`
/// v unit teste `reject_mapuje_account_immutable_a_nie_rejected`; tu sa meria,
/// že to platí na živej HTTP ceste. Zmluvu drží fixtúra
/// `contracts/finance/requests/txn_update_unknown_key.json` (D-69), ktorej
/// príklad s `account_id` má `error_code: "account_immutable"` a číta ju
/// test `d74_request_fixtures_drzi_actual_handler`.
#[tokio::test]
async fn wi162_txn_update_account_id_vracia_kod_account_immutable() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, _ch, token, acc) = kniha_a_ucet(&app, &shared, "wi162-immutable").await;

    let (st, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({"account_id": acc, "date": "2026-04-04", "amount": "10.00"})),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "úvodná transakcia: {resp}");
    let tx = resp["tx_id"].as_str().unwrap().to_string();
    let ver = txn_version(&app, &token, &book_id, &tx).await;

    let (st, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/transactions/{tx}"),
        Some(&token),
        Some(json!({"account_id": acc, "expected_version": ver})),
    )
    .await;

    assert_eq!(
        st,
        StatusCode::UNPROCESSABLE_ENTITY,
        "status sa WI 162 nesmie zmeniť: {resp}"
    );
    assert_eq!(
        resp["code"].as_str(),
        Some("account_immutable"),
        "klient sa rozhoduje podľa kódu (D-68/D-75) — všeobecné `rejected` nestačí: {resp}"
    );
}

/// **WI 149 — negatívny test na povolené kľúče (REST).** Brána nesmie
/// odmietať to, čo kontrakt pripúšťa: `splits` pri vytvorení a
/// `expected_version` + `splits` + `payee_id: null` pri zmene.
///
/// Test nedokazuje len „neprišlo 422“ — overí, že sa split **skutočne
/// nahradil**. Inak by prešiel aj prípad, keď brána odmieta všetko a
/// tichý handler nič neurobí.
///
/// **Zmeraný vedľajší nález (WI 149 ho nerieši):** `payee_id: null` na
/// tejto ceste **nevymaže** — `TxnUpdate.payee_id` je `Option<Value>` bez
/// deserializéra `keep_null`, takže serde vidí z `null` hodnotu `None` a
/// kľúč sa do `data` nedostane. Aplikácia (`accounts.rs:1658`) null
/// podporuje, chýba len prenos cez DTO. Test preto tvrdí iba to, čo platí:
/// dopyt bol **prijatý**. Vymazanie `payee_id` je samostatná chyba
/// mimo rozsahu WI 149 a nenavrhujeme ju meniť v tejto karte.
#[tokio::test]
async fn wi149_povolene_kluce_pri_zmene_stale_prepustaju() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, _ch, token, acc) = kniha_a_ucet(&app, &shared, "wi149-allowed").await;

    let (st, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({
            "account_id": acc,
            "date": "2026-03-10",
            "amount": "10.00",
            "splits": [
                {"amount": "6.00", "note": "jedlo"},
                {"amount": "4.00", "note": "doprava"}
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "splits je povolený kľúč: {resp}");
    let tx = resp["tx_id"].as_str().unwrap().to_string();

    let ver = txn_version(&app, &token, &book_id, &tx).await;
    let (st, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/transactions/{tx}"),
        Some(&token),
        Some(json!({
            "expected_version": ver,
            "amount": "10.00",
            "payee_id": null,
            "splits": [
                {"amount": "3.00", "note": "a"},
                {"amount": "7.00", "note": "b"}
            ]
        })),
    )
    .await;
    assert!(
        st.is_success(),
        "povolené kľúče (`expected_version`, `splits`, `payee_id`) nesmú spadnúť: {resp}"
    );

    let (st, detail) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions/{tx}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "náhľad: {detail}");
    let splits = detail["splits"].as_array().expect("splits je pole");
    assert_eq!(splits.len(), 2, "dva riadky: {detail}");
    assert_eq!(splits[0]["amount_minor"], json!("300"), "split sa mal nahradiť: {detail}");
    assert_eq!(splits[1]["amount_minor"], json!("700"), "split sa mal nahradiť: {detail}");
}

// --- WI 162 rez 2: `expected_version` sa aplikuje aj z `data` (D-64) -----

/// Dôvod Rejectu ako text (strojová hlavička na WS ceste).
///
/// `rejected()` testuje len `reason.contains(needle)` — a to tu nestačí:
/// `expected_version` je **podslovou** `expected_version_conflict`, takže
/// `contains("expected_version")` nerozlíši bežnú nezhodu verzie od konfliktu
/// dvoch hodnôt. Testuje pritom dve rôzne veci (409 vs 422), preto sa
/// porovnáva presnejšie.
async fn dovod_rejectu(ws: &mut Ws, seed: &[u8; 32], ch: ChannelId, op: &Value) -> String {
    match ws.append(seed, ch, op).await {
        Ok(ack) => panic!(
            "operácia mala byť zamietnutá, ale prešla na seq {}: {op}",
            ack.node_seq
        ),
        Err((code, reason)) => {
            assert_eq!(code, REJECT_RECORD, "očakávaný Reject, prišiel iný kód: {reason}");
            reason
        }
    }
}

/// Uložená verzia transakcie — stĺpec projekcie, nie to, čo tvrdí klient.
fn tx_version(shared: &SharedStore, book_id: &str, tx: &str) -> i64 {
    q_i64(
        shared,
        "SELECT version FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
        &[&book_id, &tx],
    )
}

/// Uložená suma transakcie (minor units).
fn tx_amount_minor(shared: &SharedStore, book_id: &str, tx: &str) -> Option<i64> {
    q_opt_i64(
        shared,
        "SELECT amount FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
        &[&book_id, &tx],
    )
}

/// Založ knihu + účet + transakciu tou istou WS klientou, akou test potom
/// posiela dopyty. Vráti `(book_id, channel, by_hex, seed, tx_id)`;
/// transakcia začína na verzii 1 so sumou 10.00.
async fn kniha_ucet_txn(
    app: &axum::Router,
    shared: &SharedStore,
    ws: &mut Ws,
    name: &str,
) -> (String, ChannelId, String, [u8; 32], String) {
    let (book_id, ch, owner, _tok, seed) = book(app, shared, name).await;
    let by = to_hex(&owner);
    let acc =
        make_account(ws, &seed, ch, &book_id, &by, 1, "checking", &format!("Wi162 {name}")).await;
    let tx = uuid(0x40);
    ok(
        ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x41),
            "txn_create",
            &book_id,
            &by,
            now() as i64,
            json!({"tx_id": tx, "account_id": acc, "date": "2026-05-05", "amount": "10.00"}),
        ),
    )
    .await;
    (book_id, ch, by, seed, tx)
}

/// **WI 162 rez 2, test 1 z rozhodnutia #1730:** `expected_version` len v
/// `data` sa **musí aplikovať** → nezhoda so stavom riadka je 409
/// `expected_version`.
///
/// Toto je dôkaz, že kľúč nie je len povolený, ale aj čítaný. **Pred zmenou**
/// prešiel tento dopyt bez akejkoľvek kontroly verzie: WI 149 nechala
/// `expected_version` v zozname povolených kľúčov `data` pre `txn_update`,
/// ale `parse_op` čítal verziu len z obálky. Klient, kto poslal `data`, si
/// teda myslel, že má optimistic locking, a uzol mu prepísal riadok bez
/// kontroly — tichá lživosť (D-64). Druhý príklad v tom istom teste (správna
/// verzia v `data`) ukazuje, že brána nie je len prísnejšia: porovnáva tú
/// istú hodnotu a pri zhode operáciu pustí.
#[tokio::test]
async fn wi162_rez2_expected_version_len_v_data_409() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let (book_id, ch, by, seed, tx) = kniha_ucet_txn(&app, &shared, &mut ws, "wi162-ev-data").await;
    assert_eq!(tx_version(&shared, &book_id, &tx), 1, "riadok začína na verzii 1");

    let log_pred = log_len(&shared, &ch);

    // zlá verziu v `data`, obálka ju neudáva → 409 `expected_version`
    let stale = op_value(
        &uuid(0x42),
        "txn_update",
        &book_id,
        &by,
        now() as i64,
        json!({"tx_id": tx, "amount": "11.00", "expected_version": 99}),
    );
    let reason = dovod_rejectu(&mut ws, &seed, ch, &stale).await;
    assert!(
        reason.starts_with("expected_version:"),
        "dôvod musí začínať strojovou hlavičkou `expected_version`: {reason}"
    );
    assert!(
        !reason.contains("expected_version_conflict"),
        "jedna hodnota nie je konflikt dvoch strán — nesmie to byť 422 kód: {reason}"
    );
    assert_eq!(
        tx_version(&shared, &book_id, &tx),
        1,
        "odmietnutý zápis nesmie zvýšiť verziu"
    );
    assert_eq!(
        tx_amount_minor(&shared, &book_id, &tx),
        Some(1000),
        "odmietnutý zápis nesmie prepísať sumu"
    );
    assert_eq!(
        log_len(&shared, &ch),
        log_pred,
        "odmietnutie pred alokáciou nenechá v logu dieru (D-37)"
    );

    // správna verzia v `data` → operácia prejde a verzia stúpne. Bez tohto
    // by test 1 dokazoval len „brána odmieta“, nie „brána číta `data`“.
    let good = op_value(
        &uuid(0x43),
        "txn_update",
        &book_id,
        &by,
        now() as i64,
        json!({"tx_id": tx, "amount": "11.00", "expected_version": 1}),
    );
    ok(&mut ws, &seed, ch, &good).await;
    assert_eq!(
        tx_version(&shared, &book_id, &tx),
        2,
        "zhoda verzie z `data` musí operáciu pustiť"
    );
    assert_eq!(
        tx_amount_minor(&shared, &book_id, &tx),
        Some(1100),
        "suma sa mala zmeniť"
    );
}

/// **WI 162 rez 2, test 2 z rozhodnutia #1730:** `expected_version` v obálke
/// **aj** v `data`, hodnoty sa **líšia** → odmietnuť menovaným kódom
/// `expected_version_conflict`. Žiadna tichá precedencia.
///
/// Na WS ceste nie je HTTP status — strojová hlavička je text dôvodu a
/// práve ten nesie kód. Status **422** z tohto dôvodu mapuje `reject()` v
/// `rest_accounts.rs`; to sa meria unit testom
/// `reject_mapuje_expected_version_conflict_pred_expected_version`, lebo
/// REST DTO má jediné `expected_version` a konflikt dvoch hodnôt cez neho
/// nevznikne. Integrný test tu dokazuje, že uzol operáciu **neprijme** a
/// nič nezapíše — to je polovica, ktorú unit test na tabuľke nevidí.
#[tokio::test]
async fn wi162_rez2_expected_version_obalka_a_data_lisia_sa_conflict() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let (book_id, ch, by, seed, tx) = kniha_ucet_txn(&app, &shared, &mut ws, "wi162-ev-conf").await;

    let log_pred = log_len(&shared, &ch);

    // obálka tvrdí 1 (čo sedí), `data` tvrdia 2 (čo nesedí). Ktorú stranu
    // vzťahať? Uzol to nevie a nesmie si vybrať — 1 by prepísala bez
    // kontroly to, čo klient popísal v `data`, 2 by zasa ignorovala obálku.
    let conflict = json!({
        "op_id": uuid(0x42),
        "type": "txn_update",
        "book_id": book_id,
        "ts": now() as i64,
        "by": by,
        "expected_version": 1,
        "data": {"tx_id": tx, "amount": "11.00", "expected_version": 2},
    });
    let reason = dovod_rejectu(&mut ws, &seed, ch, &conflict).await;
    assert!(
        reason.starts_with("expected_version_conflict:"),
        "konflikt musí mať vlastnú strojovú hlavičku, nie `expected_version`: {reason}"
    );
    assert!(
        reason.contains('1') && reason.contains('2'),
        "dôvod musí menovať obe hodnoty, inak klient nevie, čo opraviť: {reason}"
    );
    assert_eq!(
        tx_version(&shared, &book_id, &tx),
        1,
        "zamietnutý konflikt nesmie zvýšiť verziu"
    );
    assert_eq!(
        tx_amount_minor(&shared, &book_id, &tx),
        Some(1000),
        "zamietnutý konflikt nesmie prepísať sumu"
    );
    assert_eq!(
        log_len(&shared, &ch),
        log_pred,
        "odmietnutie pred alokáciou nenechá v logu dieru (D-37)"
    );

    // Opačné poradie hodnôt je ten istý rozpor: obálka 2, `data` 1.
    let conflict2 = json!({
        "op_id": uuid(0x43),
        "type": "txn_update",
        "book_id": book_id,
        "ts": now() as i64,
        "by": by,
        "expected_version": 2,
        "data": {"tx_id": tx, "amount": "11.00", "expected_version": 1},
    });
    let reason = dovod_rejectu(&mut ws, &seed, ch, &conflict2).await;
    assert!(
        reason.starts_with("expected_version_conflict:"),
        "konflikt je konflikt bez ohľadu na to, ktorá strana je väčšia: {reason}"
    );
}

/// **WI 162 rez 2, test 3 z rozhodnutia #1730:** `expected_version` v obálke
/// **aj** v `data`, hodnoty sú **rovnaké** → normálne porovnanie so stavom
/// riadka, teda operácia prejde.
///
/// Rovnaké hodnoty nie sú rozpor: klient povedal to isté dvakrát. Odmietať
/// taký dopyt by trestal korektného klienta a prinútil ho formuláciu obísť.
#[tokio::test]
async fn wi162_rez2_expected_version_obalka_a_data_rovnake_ok() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let (book_id, ch, by, seed, tx) = kniha_ucet_txn(&app, &shared, &mut ws, "wi162-ev-same").await;

    let same = json!({
        "op_id": uuid(0x42),
        "type": "txn_update",
        "book_id": book_id,
        "ts": now() as i64,
        "by": by,
        "expected_version": 1,
        "data": {"tx_id": tx, "amount": "11.00", "expected_version": 1},
    });
    ok(&mut ws, &seed, ch, &same).await;
    assert_eq!(
        tx_version(&shared, &book_id, &tx),
        2,
        "zhoda v oboch miestach musí operáciu pustiť a zvýšiť verziu"
    );
    assert_eq!(
        tx_amount_minor(&shared, &book_id, &tx),
        Some(1100),
        "suma sa mala zmeniť"
    );

    // a druhá strana normálneho porovnania: rovnaké, ale **zlé** hodnoty
    // v oboch miestach → 409 `expected_version`, nie konflikt.
    let same_stale = json!({
        "op_id": uuid(0x43),
        "type": "txn_update",
        "book_id": book_id,
        "ts": now() as i64,
        "by": by,
        "expected_version": 1,
        "data": {"tx_id": tx, "amount": "12.00", "expected_version": 1},
    });
    let reason = dovod_rejectu(&mut ws, &seed, ch, &same_stale).await;
    assert!(
        reason.starts_with("expected_version:"),
        "zhoda dvoch hodnôt navonok nie je konflikt — je to nezhoda so riadkom: {reason}"
    );
    assert!(
        !reason.contains("expected_version_conflict"),
        "kód konfliktu patrí len rozporu medzi stranami: {reason}"
    );
    assert_eq!(
        tx_version(&shared, &book_id, &tx),
        2,
        "odmietnutý zápis nesmie zvýšiť verziu"
    );
}

/// **D-69 / D-74: fixtúra je viazaná na skutočný handler, nie na text.**
///
/// `contracts/finance/requests/txn_update_unknown_key.json` od WI 162 rez 2
/// obsahuje dve vrstvy, ktoré peňažný D-74 test
/// (`d74_request_fixtures_drzi_actual_handler`) čítať nevie: REST DTO
/// `TxnUpdate` má **jediné** `expected_version` a `submit` ho vkladá do
/// obálky, takže rozpor obálky s `data` cez REST vôbec nevznikne. Príklady
/// preto posielam **WS klientom** — tou istou cestou, kadiaľ rozpor vzniká.
///
/// Fixtúra nie je dekorácia: bez tohto testu by `ws_invalid` bol mŕtvy text,
/// ktorý nik neoveruje (D-74). Prázdne pole je preto chyba testu, nie
/// odpustenie.
#[tokio::test]
async fn wi162_rez2_fixtura_d69_viaze_conflict_na_ws_handler() {
    let path = requests_dir().join("txn_update_unknown_key.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("fixtúra {}: {e}", path.display()));
    let fx: Value = serde_json::from_str(&text).expect("fixtúra je platný JSON");
    assert_eq!(
        fx["op"].as_str(),
        Some("txn_update"),
        "fixtúra musí byť pre `txn_update`: {}",
        path.display()
    );

    let invalid = fx["ws_invalid"]
        .as_array()
        .unwrap_or_else(|| panic!("fixtúra {} nemá pole `ws_invalid`", path.display()));
    assert!(
        !invalid.is_empty(),
        "`ws_invalid` je prázdne — fixtúra bez príkladu nič nevypovedá (D-74)"
    );
    let valid = fx["ws_valid"]
        .as_array()
        .unwrap_or_else(|| panic!("fixtúra {} nemá pole `ws_valid`", path.display()));
    assert!(
        !valid.is_empty(),
        "`ws_valid` je prázdne — rozhodnutie #1730 chce aj príklad, kde rovnaké \
         hodnoty prejdú (D-74)"
    );

    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let (book_id, ch, by, seed, tx) = kniha_ucet_txn(&app, &shared, &mut ws, "wi162-ev-fix").await;
    assert_eq!(tx_version(&shared, &book_id, &tx), 1, "riadok začína na verzii 1");

    // `ws_invalid`: obálka proti `data`. Hodnoty verzií v fixtúre sú viazané
    // na verziu 1, preto neplatné príklady bežia **skôr**, než `ws_valid`
    // verziu zdvihne — a nesmú ju zdvihnúť sami.
    let mut overene = 0usize;
    for (i, e) in invalid.iter().enumerate() {
        let env = e["op_envelope"]
            .as_object()
            .unwrap_or_else(|| panic!("príklad {i} v `ws_invalid` nemá `op_envelope`"));
        let want_code = e["error_code"]
            .as_str()
            .unwrap_or_else(|| panic!("príklad {i} v `ws_invalid` nemá `error_code`"));
        let log_pred = log_len(&shared, &ch);

        let mut data = env["data"].clone();
        data.as_object_mut()
            .unwrap()
            .insert("tx_id".into(), json!(tx));
        let op = json!({
            "op_id": uuid(0x50 + i as u8),
            "type": env["type"].as_str().expect("`type` v `op_envelope`"),
            "book_id": book_id,
            "ts": now() as i64,
            "by": by,
            "expected_version": env["expected_version"],
            "data": data,
        });

        let reason = dovod_rejectu(&mut ws, &seed, ch, &op).await;
        assert!(
            reason.starts_with(&format!("{want_code}:")),
            "príklad {i} z `ws_invalid`: očakávaná strojová hlavička \
             `{want_code}:`, prišlo: {reason}"
        );
        assert_eq!(
            tx_version(&shared, &book_id, &tx),
            1,
            "príklad {i}: odmietnutá operácia nesmie zmeniť verziu riadka"
        );
        assert_eq!(
            tx_amount_minor(&shared, &book_id, &tx),
            Some(1000),
            "príklad {i}: odmietnutá operácia nesmie prepísať sumu"
        );
        assert_eq!(
            log_len(&shared, &ch),
            log_pred,
            "príklad {i}: odmietnutie pred alokáciou nenechá v logu dieru (D-37)"
        );
        overene += 1;
    }

    // `ws_valid`: rovnaká hodnota v obálke aj v `data` → normálne porovnanie.
    for (i, e) in valid.iter().enumerate() {
        let env = e["op_envelope"]
            .as_object()
            .unwrap_or_else(|| panic!("príklad {i} v `ws_valid` nemá `op_envelope`"));
        let mut data = env["data"].clone();
        data.as_object_mut()
            .unwrap()
            .insert("tx_id".into(), json!(tx));
        let op = json!({
            "op_id": uuid(0x60 + i as u8),
            "type": env["type"].as_str().expect("`type` v `op_envelope`"),
            "book_id": book_id,
            "ts": now() as i64,
            "by": by,
            "expected_version": env["expected_version"],
            "data": data,
        });
        ok(&mut ws, &seed, ch, &op).await;
        overene += 1;
    }

    assert_eq!(
        tx_version(&shared, &book_id, &tx),
        2,
        "platný príklad z fixtúry musel operáciu pustiť"
    );
    assert!(
        overene >= 3,
        "fixtúra musela overiť aspoň tri príklady (dva konflikty + jedna \
         zhoda), overené: {overene}"
    );
}

// ===========================================================================
// **WI 275 (D-159, D-75): mierku neznámej meny sa nesmie domýšľať.**
//
// `resolve_currency_scale` pred touto kartou vrátil pre neznámy 3-písmenový
// kód bez `currency_scale` tichú `2`. Dvojka nie je fakt o mene — je to
// číslo vymyslené resolverom (D-75). Karta menuje chybu:
// `currency_scale_unknown`. Testy meria na oboch cestách (REST aj WS),
// lebo D-37/D-56 zakazujú, aby REST a WS mali rôznu logiku, a strážuje,
// že vymyslená defaultka sa nesmie vrátiť do zdrojáku.
// ===========================================================================

/// REST: účet s neznámou menou bez `currency_scale` = **400** s kódom
/// `currency_scale_unknown` (D-64: menovaný kód, nie číslo; D-68: FE vetví
/// podľa kódu). Projekcia nesmie po odmietnutí niesť polovičný účet a log
/// nesmie mať dieru (D-37).
#[tokio::test]
async fn wi275_rest_ucet_neznama_mena_bez_mierky_400_currency_scale_unknown() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, token, _seed) = book(&app, &shared, "wi275-xau").await;
    let accounts = format!("/m/finance/books/{book_id}/accounts");

    let (status, body) = call(
        &app,
        Method::POST,
        &accounts,
        Some(&token),
        Some(json!({"name": "Zlato", "type": "checking", "currency": "XAU"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "neznáma mena bez deklarovanej mierky je zlý dopyt, nie tichá 2: {body}"
    );
    assert_eq!(
        body["code"],
        json!("currency_scale_unknown"),
        "kód musí menovať dôvod (D-64/D-68), nie generické `rejected`: {body}"
    );

    // odmietnutie nič nezapísalo: projekcia prázdna
    let (status, list) = call(&app, Method::GET, &accounts, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(
        list["count"].as_i64(),
        Some(0),
        "odmietnutý účet nesmie ostať v projekcii: {list}"
    );
}

/// REST: **deklárovaná** mierka sa spracuje presne — scale 0 (celočíselná)
/// aj scale 8 (BTC je legal per `CHECK (scale BETWEEN 0 AND 8)` v
/// `fin_currency`) si držia svoju mierku; registrované EUR dostáva 2 zo
/// **faktu** (tabuľka ISO), nie z defaultky — byte-identicky s pred-WI 275.
#[tokio::test]
async fn wi275_rest_ucet_deklarovana_mierka_0_a_8_si_drzia_mierku() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, token, _seed) = book(&app, &shared, "wi275-skaly").await;
    let accounts = format!("/m/finance/books/{book_id}/accounts");

    let cases: [(&str, &str, Option<i64>, i64, &str); 3] = [
        ("Vlastna-0", "XTS", Some(0), 0, "vlastná mena so škálou 0 (celočíselná)"),
        ("Bitcoin", "BTC", Some(8), 8, "BTC so škálou 8 — legal per CHECK 0..=8"),
        ("Euro", "EUR", None, 2, "registrované EUR: 2 je fakt, nie default"),
    ];
    for (name, cur, scale, expected, why) in cases.iter() {
        let mut body = json!({"name": name, "type": "checking", "currency": cur});
        if let Some(s) = scale {
            body["currency_scale"] = json!(s);
        }
        let (status, resp) = call(
            &app,
            Method::POST,
            &accounts,
            Some(&token),
            Some(body),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{why}: {resp}");
        let acc = resp["account_id"].as_str().expect("account_id").to_string();
        let stored = q_i64(
            &shared,
            "SELECT currency_scale FROM fin_account WHERE book_id = ?1 AND account_id = ?2",
            &[&book_id, &acc],
        );
        assert_eq!(stored, *expected, "{why} — uložená mierka: {stored}");
    }
}

/// WS: tá istá operácia ako v REST teste = **Reject** s hlavičkou
/// `currency_scale_unknown` a **bez allokácie seq** (D-37: odmietnutie
/// pred alokáciou nenechá v logu dieru). D-37/D-56: REST a WS musia
/// rozhodovať rovnako — tento test je druhá polovica merania.
#[tokio::test]
async fn wi275_ws_ucet_neznama_mena_bez_mierky_reject_a_bez_dieru() {
    let (addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, ch, owner, _tok, seed) = book(&app, &shared, "wi275-ws").await;
    let mut ws = Ws::connect(addr).await;
    ws.hello(vec![]).await;
    let by = to_hex(&owner);

    let log_pred = log_len(&shared, &ch);
    rejected(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x75),
            "account_create",
            &book_id,
            &by,
            now() as i64,
            json!({"account_id": uuid(0x76), "name": "Zlato", "type": "checking", "currency": "XAU"}),
        ),
        "currency_scale_unknown",
    )
    .await;
    assert_eq!(
        log_len(&shared, &ch),
        log_pred,
        "odmietnutie pred alokáciou nenechá v logu dieru (D-37)"
    );

    // deklarácia mierky tá istá operácia uvoľní — WS a REST sa nerozídu
    ok(
        &mut ws,
        &seed,
        ch,
        &op_value(
            &uuid(0x77),
            "account_create",
            &book_id,
            &by,
            now() as i64,
            json!({"account_id": uuid(0x78), "name": "Zlato", "type": "checking", "currency": "XAU", "currency_scale": 4}),
        ),
    )
    .await;
    let stored = q_i64(
        &shared,
        "SELECT currency_scale FROM fin_account WHERE book_id = ?1 AND account_id = ?2",
        &[&book_id, &uuid(0x78)],
    );
    assert_eq!(stored, 4, "deklárovaná mierka sa uloží presne (WS)");
}

/// **Zdrojová stráž (precedens `finance_wi274_reminders.rs` /
/// `finance_wi270_pairing_domain.rs`, `include_str!`):** vymyslená
/// defaultka sa nesmie vrátiť do zdrojáku. Karta WI 275 končí presne
/// tento defekt — `(None, None) => Ok(2)` v `resolve_currency_scale` —
/// a stráž ho drží mŕtvy aj po cudzích merge-och.
///
/// Stráž meria tri veci:
/// 1. literal `(None, None) => Ok(2)` sa v `finance.rs` **nesmie** objaviť
///    (historická akceptácia používa menovanú konštantu
///    `LEGACY_UNDECLARED_SCALE_REPLAY`, nie literal);
/// 2. **prísny** resolver (telá `resolve_currency_scale`) nesmie obsahovať
///    žiadne `Ok(2)` a musí menovať kód `currency_scale_unknown`;
/// 3. `accounts.rs` nesmie obsahovať `=> Ok(2)` a `apply_account_create`
///    musí siahnuť po explicitnej historickej akceptácii — nie po prísnom
///    resolveri (prísny apply by rozbil rebuild logov pred WI 275,
///    pravidlo #1788).
#[test]
fn wi275_zdrojova_straz_ticha_dvojka_sa_nevrati() {
    let src = include_str!("../src/modules/finance.rs");
    assert!(
        !src.contains("(None, None) => Ok(2)"),
        "WI 275 (D-75): vymyslená defaultka `(None, None) => Ok(2)` sa nesmie \
         vrátiť do finance.rs — neznáma mena bez deklarovanej mierky padá na \
         `currency_scale_unknown`, historická akceptácia volá menovanú \
         konštantu LEGACY_UNDECLARED_SCALE_REPLAY"
    );

    // prísny resolver: od jeho hlavičky po hlavičku historickej akceptácie
    let strict = src
        .split("fn resolve_currency_scale(currency: &str")
        .nth(1)
        .expect("`fn resolve_currency_scale(currency: &str, …)` musí existovať")
        .split("fn resolve_currency_scale_accepted(")
        .next()
        .expect("`fn resolve_currency_scale_accepted(…)` musí existovať — historická akceptácia je explicitná")
        .to_string();
    assert!(
        !strict.contains("Ok(2)"),
        "prísny resolver nesmie vracať dvojku — ani v inej vetve: {strict}"
    );
    assert!(
        strict.contains("currency_scale_unknown"),
        "prísny resolver musí chybu menovať (D-64): {strict}"
    );

    let acc = include_str!("../src/modules/finance/accounts.rs");
    assert!(
        !acc.contains("=> Ok(2)"),
        "WI 275 (D-75): vymyslená defaultka sa nesmie objaviť ani v accounts.rs"
    );
    assert!(
        acc.contains("resolve_currency_scale_accepted(&currency, declared_scale(&op.data))"),
        "`apply_account_create` MUSÍ púšťať historickú akceptáciu — prísny \
         apply by rozbil rebuild logov založených pred WI 275 (#1788)"
    );
}
