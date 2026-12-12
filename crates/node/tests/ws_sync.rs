//! Integrné testy B5 (MYHSN-7): **skutočný server na ephemeral porti** a
//! skutoční WS klienti (tokio-tungstenite), framing z `core::wire` (D-24).
//!
//! Kritériá zo zadania, každé má svoj test:
//! - (a) klient A appendne post → klient B dostane push do 2 s,
//! - (b) B offline, A appendne záznamy, B sa pripojí s watermarkom →
//!   dostane **presne chýbajúce** (range dobehnutie, D-29),
//! - (c) duplicitný append rovnakého hashu → idempotentný `Ack` bez
//!   duplikátu,
//! - (d) `Hello` so zlou verziou → `Reject` s kódom,
//! - (e) naväzujúce na B4: podpis **revokovaným** device kľúčom sa pri
//!   append odmietne (`Reject` s kódom), neznámy kľúč taktiež.

use futures::{SinkExt, StreamExt};
use myhsn_core::channel::ChannelKind;
use myhsn_core::identity::{public_from_seed, DevicePublicKey};
use myhsn_core::record::{Envelope, NodeStamp, Payload};
use myhsn_core::seq::ChannelId;
use myhsn_core::storage::RecordStore;
use myhsn_core::wire::{
    self, Ack, Hello, HelloWatermark, MsgType, Header, REJECT_RECORD, REJECT_VERSION,
    WIRE_VERSION,
};
use node::api::SharedStore;
use node::store::Store;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

/// Push musí prísť do 2 s (kritérium a) — s rezervou pre CI.
const RECV_TIMEOUT: Duration = Duration::from_secs(2);

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Spustí skutočný axum server (`node::build_router`) na ephemeral port.
async fn spawn_server() -> (SocketAddr, SharedStore) {
    let store: SharedStore = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    // WS test médiá nepoužíva — adresár je len povinný parameter build_router.
    let media_rt = node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-ws-test-media"));
    let app = node::build_router(store.clone(), media_rt);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (addr, store)
}

/// **F17b (MYHSN-72):** uzol s konkrétnou sekciou `[modules]` — teda s
/// limitmi, ktoré by inak čítal z `config/node.toml`. Bez tohto spúšťača by
/// sa limity dali testovať len na REST vrstve a WS cesta by bola bez dôkazu.
async fn spawn_server_with_modules(
    cfg: node::modules::ModulesConfig,
) -> (SocketAddr, SharedStore) {
    let store: SharedStore = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let media_rt = node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-ws-test-media"));
    let app = node::build_router_with_modules(
        store.clone(),
        media_rt,
        node::calls::CallsState::off(store.clone()),
        &node::cors::HttpConfig::default(),
        Arc::new(node::roles::AuthConfig::default()),
        cfg,
std::sync::Arc::new(node::caps::CreateGate::new(node::caps::ChannelsConfig::default())),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (addr, store)
}

/// `[modules]` z TOML textu — rovnaká cesta ako pri štarte uzla.
#[cfg_attr(not(feature = "module-hello"), allow(dead_code))]
fn modules_cfg(toml_section: &str) -> node::modules::ModulesConfig {
    toml::from_str(toml_section).unwrap_or_else(|e| panic!("neplatny TOML: {e}"))
}

/// Fiktívny PHC retestec — WS cesta heslo neoveruje (autituje podpis v
/// obálke, D-26), takže Argon2 v príprave testu netreba platiť.
const DUMMY_PHC: &str = "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHRzYWx0c2ExMg$c2lnbmlnLXNpZ25pZ2wtc2lnbmlnbC1zaWduaWdsLXNpZ25pZ2w";

/// Pripraví kanál + účet so zariadeniami (seed → verejný kľúč) priamo v
/// úložni; REST vrstvu kryjú unit testy v `api.rs`.
fn setup(
    store: &SharedStore,
    username: &str,
    seeds: &[&[u8; 32]],
) -> (ChannelId, Vec<i64>) {
    let mut s = store.lock().unwrap_or_else(|p| p.into_inner());
    let ch = s.create_channel("nastienka", ChannelKind::Wall).unwrap();
    let acc = s.create_account(username, DUMMY_PHC, 1_000).unwrap();
    let mut device_ids = Vec::new();
    for (i, seed) in seeds.iter().enumerate() {
        let dk = s
            .attest_device_key(
                &acc.id,
                &DevicePublicKey::from_seed(seed),
                &format!("zariadenie-{i}"),
                1_000,
            )
            .unwrap();
        device_ids.push(dk.id);
    }
    (ch.id, device_ids)
}

/// Obálka tak, ako ju posiela klient: poradie nepozná (epocha/seq 0,
/// `stamp_sig = None`), uzol doplní a podpíše (D-25).
fn client_envelope(author_seed: &[u8; 32], channel: ChannelId, text: &str) -> Vec<u8> {
    Envelope::build(
        author_seed,
        &Payload::Post {
            text: text.to_string(),
            media_ref: None,
        },
        NodeStamp::new(channel, 0, 0, [0u8; 32]),
        b"",
        None,
    )
    .encode()
}

/// Jeden WS klient: split na sink/stream + asistované čítanie frame.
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

    /// Ďalší frame s timeoutom; protocol-level Ping/Pong preskočí.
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

    /// Pošle `Hello` a vráti `HelloAck` (verzia, caps, epochy).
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
        assert_eq!(msg_type, MsgType::HelloAck as u8, "na Hello cakame HelloAck");
        wire::decode_hello_ack(&payload).unwrap()
    }

    /// Počúva na `Ack` (vlastné push Record správy medzitým preskočí —
    /// uzol pushuje aj odosielateľovi, D-29 to ruší idempotenciou).
    async fn expect_ack(&mut self) -> Ack {
        loop {
            let (msg_type, payload) = self.frame().await;
            match MsgType::from_u8(msg_type) {
                // vlastné pushy a role pushy (F14a/F14c) prekážku nerobia
                Some(MsgType::Record)
                | Some(MsgType::RoleUpdate)
                | Some(MsgType::ChannelRoleUpdate) => continue,
                Some(MsgType::Ack) => return wire::decode_ack(&payload).unwrap(),
                other => panic!("cakany Ack, prisiel typ {other:?}"),
            }
        }
    }

    /// Počúva na `Record` push (Ack vlastného appendu preskočí).
    async fn expect_record(&mut self) -> Envelope {
        loop {
            let (msg_type, payload) = self.frame().await;
            match MsgType::from_u8(msg_type) {
                Some(MsgType::Ack)
                | Some(MsgType::RoleUpdate)
                | Some(MsgType::ChannelRoleUpdate) => continue,
                Some(MsgType::Record) => {
                    return Envelope::decode(&payload).expect("pushnuta obalka ide dekódovať")
                }
                other => panic!("cakany Record, prisiel typ {other:?}"),
            }
        }
    }

    /// Počúva na `Reject` a vráti jeho kód.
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

    /// Počúva na `Reject` a vráti **kód aj dôvod**. F17b (MYHSN-72) potrebuje
    /// dôvod: limit bez čitateľného dôvodu je pre klienta aj pre operátora
    /// len „neprešlo to“ — z textu musí byť vidno, aká hranica platí.
    async fn expect_reject_reason(&mut self) -> (u16, String) {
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

    /// Žiadna ďalšia správa nesmie prísť (test „presne toľko, koľko má“).
    async fn expect_quiet(&mut self) {
        let extra = tokio::time::timeout(RECV_TIMEOUT, self.stream.next()).await;
        match extra {
            Err(_) => {} // timeout = ticho, čo očakávame
            Ok(Some(Ok(Message::Close(_)))) | Ok(None) => {}
            Ok(other) => panic!("cakane ticho, prislo: {other:?}"),
        }
    }
}

/// **(a)** klient A appendne post → klient B dostane push do 2 s a obaja
/// sa pozerajú na ten istý finálny hash + poradie uzla.
#[tokio::test]
async fn a_appends_b_gets_push_within_2s() {
    let (addr, store) = spawn_server().await;
    let seed_a = [0xa1u8; 32];
    let (channel, _devices) = setup(&store, "klient-a", &[&seed_a]);

    let mut a = Client::connect(addr).await;
    let ack_info = a.hello(vec![]).await;
    assert_eq!(ack_info.version, myhsn_core::PROTO_VERSION);
    assert!(ack_info.caps.iter().any(|c| c == "sync"), "caps musia obsahovat sync");
    assert!(
        ack_info.epochs.iter().any(|e| e.channel == channel && e.node_epoch == 0),
        "HelloAck musí oznámiť epochu kanála (D-25)"
    );

    let mut b = Client::connect(addr).await;
    b.hello(vec![]).await;

    // A appendne
    a.send(MsgType::Record, &client_envelope(&seed_a, channel, "ahoj susedia")).await;
    let ack = a.expect_ack().await;
    assert_eq!(ack.channel, channel);
    assert_eq!((ack.node_epoch, ack.node_seq), (0, 1), "prvy zaznam ma poradie 1");

    // B dostane push do 2 s (RECV_TIMEOUT = 2 s)
    let pushed = b.expect_record().await;
    assert_eq!(pushed.hash(), myhsn_core::record::RecordHash(ack.hash));
    assert_eq!((pushed.stamp.node_epoch, pushed.stamp.node_seq), (0, 1));
    pushed.validate().expect("pushnuta obalka je platna");

    // pečiatka uzla sedí s node_id (D-27: operačný kľúč = node_id)
    let node_pub = store
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .node_pub()
        .unwrap();
    assert_eq!(pushed.stamp.signed_by_node, node_pub);
    assert!(pushed.verify_stamp_sig(), "stamp_sig overitelny voči node_id");
}

/// **(b)** B je offline, A appendne 4 záznamy; B sa pripojí s
/// watermarkom `(epoch 0, seq 1)` → dostane **presne chýbajúce 3**
/// (seq 2, 3, 4) a potom je ticho.
#[tokio::test]
async fn offline_client_catches_up_exactly_missing_records() {
    let (addr, store) = spawn_server().await;
    let seed = [0xb2u8; 32];
    let (channel, _) = setup(&store, "klient-b", &[&seed]);

    let mut a = Client::connect(addr).await;
    a.hello(vec![]).await;
    for i in 1..=4 {
        a.send(MsgType::Record, &client_envelope(&seed, channel, &format!("post {i}")))
            .await;
        let ack = a.expect_ack().await;
        assert_eq!(ack.node_seq, i);
    }

    // B: watermark (0, 1) = má aplikovaný seq 1 → chýbajú 2, 3, 4
    let mut b = Client::connect(addr).await;
    b.hello(vec![HelloWatermark {
        channel,
        node_epoch: 0,
        node_seq: 1,
    }])
    .await;

    let mut seqs = Vec::new();
    for _ in 0..3 {
        let rec = b.expect_record().await;
        assert_eq!(rec.stamp.channel, channel);
        seqs.push(rec.stamp.node_seq);
    }
    assert_eq!(seqs, vec![2, 3, 4], "range dobehnutie presne chýbajúce");
    b.expect_quiet().await;

    // kontrola na druhej strane: watermark (0, 0) = nový klient → všetky 4
    let mut c = Client::connect(addr).await;
    c.hello(vec![HelloWatermark {
        channel,
        node_epoch: 0,
        node_seq: 0,
    }])
    .await;
    for expected in 1..=4 {
        let rec = c.expect_record().await;
        assert_eq!(rec.stamp.node_seq, expected);
    }
    c.expect_quiet().await;
}

/// **(c)** duplicitný append rovnakého hashu: druhý `Ack` je zhodný s
/// prvým (rovnaký finálny hash aj poradie) a v logu je jeden záznam.
#[tokio::test]
async fn duplicate_append_is_idempotent() {
    let (addr, store) = spawn_server().await;
    let seed = [0xc3u8; 32];
    let (channel, _) = setup(&store, "klient-c", &[&seed]);

    let mut a = Client::connect(addr).await;
    a.hello(vec![]).await;

    let envelope = client_envelope(&seed, channel, "ten isty post");
    a.send(MsgType::Record, &envelope).await;
    let ack1 = a.expect_ack().await;
    a.send(MsgType::Record, &envelope).await;
    let ack2 = a.expect_ack().await;

    assert_eq!(ack1, ack2, "duplicitný append → identický Ack (idempotentné)");

    // v logu je práve jeden záznam a alokátor nepokračoval
    let count = store
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .record_count()
        .unwrap();
    assert_eq!(count, 1, "duplikát sa nesmie zapísať dvakrát");

    // čerstvý klient s watermarkom 0 uvidí tiež práve jeden záznam
    let mut fresh = Client::connect(addr).await;
    fresh
        .hello(vec![HelloWatermark {
            channel,
            node_epoch: 0,
            node_seq: 0,
        }])
        .await;
    let rec = fresh.expect_record().await;
    assert_eq!(rec.hash(), myhsn_core::record::RecordHash(ack1.hash));
    fresh.expect_quiet().await;
}

/// **(d)** `Hello` s nekompatibilnou verziou → `Reject` s kódom
/// `REJECT_VERSION` (D-22/D-24).
#[tokio::test]
async fn hello_with_bad_version_is_rejected_with_code() {
    let (addr, _store) = spawn_server().await;
    let mut client = Client::connect(addr).await;

    client
        .send(
            MsgType::Hello,
            &wire::encode_hello(&Hello {
                proto_min: 5,
                proto_max: 9,
                caps: vec!["sync".to_string()],
                watermarks: vec![],
                session: None,
            }),
        )
        .await;

    let (msg_type, payload) = client.frame().await;
    assert_eq!(msg_type, MsgType::Reject as u8, "zlá verzia → Reject");
    let reject = wire::decode_reject(&payload).unwrap();
    assert_eq!(reject.code, REJECT_VERSION, "kód musí byť REJECT_VERSION (1)");
    assert!(!reject.reason.is_empty(), "Reject nesie aj ľudský dôvod");
}

/// **(e)** nadväznosť B4 → B5: podpis **revokovaným** device kľúčom sa
/// pri append odmietne (`REJECT_RECORD`); neznámy kľúč taktiež. Pred
/// revokáciou ten istý kľúč prešiel — testuje sa teda skutočná zmena
/// stavu, nie trvalé odmietanie.
#[tokio::test]
async fn revoked_device_key_is_rejected_on_append() {
    let (addr, store) = spawn_server().await;
    let seed = [0xd4u8; 32];
    let (channel, device_ids) = setup(&store, "klient-e", &[&seed]);
    let device_id = device_ids[0];

    let mut a = Client::connect(addr).await;
    a.hello(vec![]).await;

    // 1) aktívny kľúč: append prejde
    a.send(MsgType::Record, &client_envelope(&seed, channel, "pred revokaciou"))
        .await;
    let ack = a.expect_ack().await;
    assert_eq!(ack.node_seq, 1);

    // 2) uzol kľúč revokuje (B4: DELETE /devices/{id} → store)
    let account_id = {
        let s = store.lock().unwrap_or_else(|p| p.into_inner());
        s.device_account_if_active(&public_from_seed(&seed))
            .unwrap()
            .unwrap()
    };
    {
        let mut s = store.lock().unwrap_or_else(|p| p.into_inner());
        s.revoke_device(&account_id, device_id, 2_000).unwrap();
    }

    // 3) ten istý kľúč po revokácii: nový záznam sa odmietne kódom
    //    REJECT_RECORD — relácia zostáva otvorená (Reject nie je Close)
    a.send(MsgType::Record, &client_envelope(&seed, channel, "po revokacii"))
        .await;
    assert_eq!(a.expect_reject().await, REJECT_RECORD);

    // 4) neznámy kľúč (nikdy neatestovaný) → tiež REJECT_RECORD
    let stranger = [0xe5u8; 32];
    a.send(MsgType::Record, &client_envelope(&stranger, channel, "cudzí kľúč"))
        .await;
    assert_eq!(a.expect_reject().await, REJECT_RECORD);

    // log: pribudol len záznam z kroku 1
    let count = store
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .record_count()
        .unwrap();
    assert_eq!(count, 1, "odmietnuté správy sa nezapisujú");
}

// --- B6 (MYHSN-8): mazanie cez WebSocket, rozhodnutie D-30 ---------------

/// Mazací záznam tak, ako ho posiela klient: poradie nepozná, doplní ho
/// uzol (D-25) — rovnaký tvar ako `client_envelope`, len iné telo.
fn client_deletion(author_seed: &[u8; 32], channel: ChannelId, payload: &Payload) -> Vec<u8> {
    Envelope::build(
        author_seed,
        payload,
        NodeStamp::new(channel, 0, 0, [0u8; 32]),
        b"",
        None,
    )
    .encode()
}

/// Vodotlač na kanál: `from_seq = 0` znamená „poznám kanál od nuly“, uzol
/// teda dobieha od seq 1 (watermark je najvyššia aplikovaná pozícia, D-29).
fn wm(channel: ChannelId, from_seq: u64) -> HelloWatermark {
    HelloWatermark { channel, node_epoch: 0, node_seq: from_seq }
}

/// Pripojí klienta s vodotlačami a vráti **druhy** záznamov, ktoré mu uzol
/// dobehol. Ticho po dobehnutí ukončí zber — teda to, čo vráti, je presne
/// to, čo čítací pohľad ukazuje (D-30).
async fn catch_up_kinds(
    addr: SocketAddr,
    watermarks: &[HelloWatermark],
) -> Vec<myhsn_core::record::RecordKind> {
    let mut c = Client::connect(addr).await;
    c.hello(watermarks.to_vec()).await;
    let mut kinds = Vec::new();
    loop {
        let next = tokio::time::timeout(RECV_TIMEOUT, c.stream.next()).await;
        match next {
            Err(_) => break, // ticho = dobehnutie dokončené
            Ok(Some(Ok(Message::Binary(bytes)))) => {
                let (hdr, payload) = wire::decode_frame(&bytes).expect("platny frame");
                if MsgType::from_u8(hdr.msg_type) == Some(MsgType::Record) {
                    kinds.push(
                        Envelope::decode(payload)
                            .expect("dobehnutá obálka ide dekódovať")
                            .kind,
                    );
                }
            }
            Ok(other) => panic!("neočakávaná správa v dobehnutí: {other:?}"),
        }
    }
    kinds
}

/// **Kritérium B6 (tombstone):** príspevok zmizne z feedu aj z dobehnutia.
/// Klient, ktorý ho už videl (watermark pred tombstone), musí dostať práve
/// tombstone — inby by nevedel, čo má vymazať zo svojej cache.
#[tokio::test]
async fn b6_tombstone_hides_post_from_feed_and_catch_up() {
    let (addr, store) = spawn_server().await;
    let seed_a = [0xa1u8; 32];
    let seed_c = [0xc3u8; 32];
    // dva device kľúče toho istého účtu — autorstvo sa posudzuje po kľúči
    let (channel, _devices) = setup(&store, "klient-a", &[&seed_a, &seed_c]);

    let mut a = Client::connect(addr).await;
    a.hello(vec![]).await;
    a.send(MsgType::Record, &client_envelope(&seed_a, channel, "viditelny prispevok"))
        .await;
    let ack = a.expect_ack().await;
    let post_hash = ack.hash;

    // čerstvý klient príspevok vidí
    assert_eq!(
        catch_up_kinds(addr, &[wm(channel, 0)]).await,
        vec![myhsn_core::record::RecordKind::Post],
        "pred tombstone je príspevok v dobehnutí"
    );

    // A tombstone → je to záznam logu s poradím (append-only, D-25)
    a.send(
        MsgType::Record,
        &client_deletion(&seed_a, channel, &Payload::Tombstone { target: post_hash }),
    )
    .await;
    let ts_ack = a.expect_ack().await;
    assert_eq!((ts_ack.node_epoch, ts_ack.node_seq), (0, 2));

    // čerstvý klient: príspevok už NEUZRIE, vidí len tombstone
    assert_eq!(
        catch_up_kinds(addr, &[wm(channel, 0)]).await,
        vec![myhsn_core::record::RecordKind::Tombstone],
        "tombstonovany prispevok zmizne z dobehnutia"
    );

    // klient so watermarkom na príspevku: dostane tombstone, nie príspevok
    assert_eq!(
        catch_up_kinds(addr, &[HelloWatermark { channel, node_epoch: 0, node_seq: 1 }]).await,
        vec![myhsn_core::record::RecordKind::Tombstone],
        "vodotlač nad cieľom musí dostať tombstone"
    );

    // cudzí kľúč nesmie tombstonevať cudzí príspevok (D-30: len autor)
    a.send(
        MsgType::Record,
        &client_deletion(&seed_c, channel, &Payload::Tombstone { target: post_hash }),
    )
    .await;
    assert_eq!(a.expect_reject().await, REJECT_RECORD);

    // odmietnutie NESMIE nechať dieru v poradí: ďalší záznam má seq 3
    a.send(MsgType::Record, &client_envelope(&seed_a, channel, "pokracovanie"))
        .await;
    let next = a.expect_ack().await;
    assert_eq!(
        (next.node_epoch, next.node_seq),
        (0, 3),
        "odmietnuty mazaci zaznam nealokoval node_seq"
    );

    // duplicitný tombstone (rovnaká správa znova) je idempotentný (D-29)
    a.send(
        MsgType::Record,
        &client_deletion(&seed_a, channel, &Payload::Tombstone { target: post_hash }),
    )
    .await;
    let dup = a.expect_ack().await;
    assert_eq!(dup.hash, ts_ack.hash, "duplikát dostane ten istý Ack");
    assert_eq!(
        store
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .record_count()
            .unwrap(),
        3,
        "duplikát nepridal rad"
    );
}

/// **Kritérium B6 (erase, D-30):** erase **zmizne obsah** a **zostane
/// dôvod**. Merané pred/after priamo v bajtoch, ktoré uzol vydáva, plus
/// pohľad na čitateľa.
#[tokio::test]
async fn b6_erase_removes_content_but_keeps_reason() {
    use myhsn_core::record::{EraseReason, RecordHash, RecordKind};
    use myhsn_core::storage::RangeQuery;

    let (addr, store) = spawn_server().await;
    let seed_a = [0xa1u8; 32];
    let (channel, _devices) = setup(&store, "klient-a", &[&seed_a]);

    let mut a = Client::connect(addr).await;
    a.hello(vec![]).await;
    a.send(MsgType::Record, &client_envelope(&seed_a, channel, "citlivy obsah na vymazanie"))
        .await;
    let ack = a.expect_ack().await;
    let target = ack.hash;

    // PRED: obsah je v bajtoch pod hashom, ktorý pozná klient
    let before = store
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&RecordHash(target))
        .unwrap()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&before).contains("citlivy obsah"),
        "pred erase je obsah v logu"
    );

    // erase
    a.send(
        MsgType::Record,
        &client_deletion(
            &seed_a,
            channel,
            &Payload::Erase {
                target,
                reason: EraseReason::AuthorRequest,
                target_kind: RecordKind::Post,
            },
        ),
    )
    .await;
    let erase_ack = a.expect_ack().await;
    assert_eq!((erase_ack.node_epoch, erase_ack.node_seq), (0, 2));

    // PO: starý hash neexistuje (identifikátor je hash bajtov, D-25) a na
    // pozícii 1 ležia iné bajty — bez obsahu, s dôvodom
    let rows = {
        let s = store.lock().unwrap_or_else(|p| p.into_inner());
        assert!(
            s.get(&RecordHash(target)).unwrap().is_none(),
            "po erase starý identifikátor neplatí"
        );
        s.visible_range(
            &RangeQuery { channel, from_epoch: 0, from_seq: 1, limit: 10 },
            None,
        )
        .unwrap()
    };
    assert_eq!(rows.len(), 1, "čitateľ vidí práve jeden placeholder");
    let (pos, raw) = &rows[0];
    assert_eq!((pos.node_epoch, pos.node_seq), (0, 1), "erase nemení pozíciu");
    assert!(
        !String::from_utf8_lossy(raw).contains("citlivy obsah"),
        "bajty obsahu musia byť preč"
    );
    let env = Envelope::decode(raw).unwrap();
    assert_eq!(env.kind, RecordKind::Erase);
    assert_eq!(
        env.erased_reason(),
        Some(EraseReason::AuthorRequest),
        "kritérium: erase zmizne obsah ale zostane dôvod"
    );
    env.validate().expect("nahradená obálka je platná");

    // čerstvý čitateľ: vymenený rad, akcia erase sa neopakuje
    assert_eq!(catch_up_kinds(addr, &[wm(channel, 0)]).await, vec![RecordKind::Erase]);

    // klient NAD cieľom musí dostať akciu erase — ukazuje na hash, pod
    // ktorým má príspevok vo svojej cache (to je to, čo má vymazať)
    let mut c = Client::connect(addr).await;
    c.hello(vec![HelloWatermark { channel, node_epoch: 0, node_seq: 1 }])
        .await;
    let action = c.expect_record().await;
    assert_eq!(action.kind, RecordKind::Erase);
    assert!(!action.body_sig.is_nil(), "akciu erase podpísal autor");
    action.validate().expect("akcia je platná");
    match action.payload().unwrap() {
        Payload::Erase { target: t, reason, .. } => {
            assert_eq!(t, target, "akcia mierí na hash z cache klienta");
            assert_eq!(reason, EraseReason::AuthorRequest);
        }
        _ => panic!("ocekovany erase payload"),
    }
}

/// **Kritérium B6 (hide):** skrytie je osobná voľba — uzol ju nemaže
/// nikomu inému a na WS ju vôbec nefiltruje (relácia nemá autentizáciu),
/// takže hide záznam sa posiela a filter aplikuje klient.
#[tokio::test]
async fn b6_hide_is_accepted_and_broadcast_like_any_other_record() {
    use myhsn_core::record::RecordKind;

    let (addr, store) = spawn_server().await;
    let seed_a = [0xa1u8; 32];
    let seed_c = [0xc3u8; 32];
    let (channel, _devices) = setup(&store, "klient-a", &[&seed_a, &seed_c]);

    let mut a = Client::connect(addr).await;
    a.hello(vec![]).await;
    a.send(MsgType::Record, &client_envelope(&seed_a, channel, "nechcem to vidiet"))
        .await;
    let ack = a.expect_ack().await;

    // hide smie poslať aj cudzí kľúč — skryje to len pre seba
    a.send(
        MsgType::Record,
        &client_deletion(
            &seed_c,
            channel,
            &Payload::Hide { target: ack.hash, reason: "nechapem to".into() },
        ),
    )
    .await;
    let hide_ack = a.expect_ack().await;
    assert_eq!((hide_ack.node_epoch, hide_ack.node_seq), (0, 2));

    // príspevok ostáva pre ostatných; hide záznam ide s ním (klient filter
    // aplikuje sám, lebo WS nevie, kto číta)
    assert_eq!(
        catch_up_kinds(addr, &[wm(channel, 0)]).await,
        vec![RecordKind::Post, RecordKind::Hide]
    );

    // a s čitateľom = autorom hide úložňa príspevok vyfiltruje
    use myhsn_core::storage::RangeQuery;
    let kinds = {
        let s = store.lock().unwrap_or_else(|p| p.into_inner());
        s.visible_range(
            &RangeQuery { channel, from_epoch: 0, from_seq: 1, limit: 10 },
            Some(&public_from_seed(&seed_c)),
        )
        .unwrap()
        .into_iter()
        .map(|(_, raw)| Envelope::decode(&raw).unwrap().kind)
        .collect::<Vec<_>>()
    };
    assert_eq!(kinds, vec![RecordKind::Hide], "autorovi hide jeho príspevok zmizol");
}

// --- F14a (MYHSN-56): rolový cap, HelloAck role, gating pushov ----------

/// Ručný HTTP/1.1 POST (bez reqwest dev-dep): `Connection: close` a
/// axum odpoved s Content-Length → čítame do konca soketu.
async fn http_post(addr: SocketAddr, path: &str, bearer: &str, body: &str) -> (u16, String) {
    http_request(addr, "POST", path, bearer, body).await
}

/// To isté čo [`http_post`], len s metódou podľa výberu (MYHSN-40 potrebuje
/// `PUT /channels/{id}/members/{acct}` na povýšenie channel admina).
async fn http_put(addr: SocketAddr, path: &str, bearer: &str, body: &str) -> (u16, String) {
    http_request(addr, "PUT", path, bearer, body).await
}

async fn http_request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    bearer: &str,
    body: &str,
) -> (u16, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut sock = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {bearer}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    sock.write_all(req.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    sock.read_to_end(&mut buf).await.unwrap();
    let text = String::from_utf8_lossy(&buf).into_owned();
    let first = text.lines().next().unwrap_or_default().to_string();
    let status: u16 = first
        .split_whitespace()
        .nth(1)
        .unwrap_or_else(|| panic!("neplatny status riadok: {text:?}"))
        .parse()
        .unwrap_or_else(|_| panic!("neplatny status: {text:?}"));
    (status, text)
}

/// Vloží session token priamo do úložne (cestu `/login` kryjú unit testy).
fn put_test_session(store: &SharedStore, account: &[u8; 32]) -> String {
    let token = node::auth::random_32();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    store
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .put_session(&node::auth::hash_session_token(&token), account, now, 3600)
        .unwrap();
    myhsn_core::record::to_hex(&token)
}

impl Client {
    /// `Hello` s capmi podľa výberu a voliteľným session tokenom (F14a).
    async fn hello_with(&mut self, caps: Vec<String>, session: Option<String>) -> wire::HelloAck {
        self.hello_full(caps, session, vec![]).await
    }

    /// To isté čo [`Self::hello_with`], ale s vodotlačami — group kanál sa
    /// dobieha len capped klientu (MYHSN-40).
    async fn hello_full(
        &mut self,
        caps: Vec<String>,
        session: Option<String>,
        watermarks: Vec<HelloWatermark>,
    ) -> wire::HelloAck {
        self.send(
            MsgType::Hello,
            &wire::encode_hello(&Hello {
                proto_min: 0,
                proto_max: 0,
                caps,
                watermarks,
                session,
            }),
        )
        .await;
        let (msg_type, payload) = self.frame().await;
        assert_eq!(msg_type, MsgType::HelloAck as u8, "očakávali sme HelloAck");
        wire::decode_hello_ack(&payload).expect("platny HelloAck")
    }
}

/// **F14a spätná kompatibilita + gating:**
/// - starý klient (caps `["sync"]`) dostane `HelloAck` s 3 prvkami
///   (`role == None`) a systémový kanál NEVIDÍ v epochách;
/// - klient s capom `"roles"` + session tokenom vidí rolu v `HelloAck`
///   (4. prvok) a systémový kanál v epochách áno;
/// - po grante role cez REST dostane roles-klient `RoleUpdate` (MsgType 9)
///   a auditný `Record`, starý klient NIČ (žiadny neznámy frame).
#[tokio::test]
async fn f14a_roles_cap_gating_and_role_update_push() {
    let (addr, store) = spawn_server().await;
    // simuluj štart uzla: systémový kanál existuje pred pripojením
    store.lock().unwrap_or_else(|p| p.into_inner()).ensure_system_channel().unwrap();
    let system = store.lock().unwrap_or_else(|p| p.into_inner()).system_channel_id().unwrap().unwrap();

    // účty: admin (povýšený priamo v úložni) + uci (user) — jeden kanál
    // stačí, `setup` voláme raz (názov kanála je v uzle UNIQUE)
    let (_ch, _) = setup(&store, "admin", &[&[0xa1u8; 32]]);
    let admin_id = {
        let s = store.lock().unwrap_or_else(|p| p.into_inner());
        s.account_by_username("admin").unwrap().unwrap().id
    };
    let uci_id = {
        let mut s = store.lock().unwrap_or_else(|p| p.into_inner());
        let acc = s.create_account("uci", DUMMY_PHC, 1_000).unwrap();
        s.attest_device_key(
            &acc.id,
            &DevicePublicKey::from_seed(&[0xb2u8; 32]),
            "d",
            1_000,
        )
        .unwrap();
        acc.id
    };
    store
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .apply_role_change(&admin_id, 2, 0, false, None)
        .unwrap();
    let admin_token = put_test_session(&store, &admin_id);
    let uci_token = put_test_session(&store, &uci_id);

    // 1) starý klient: 3-prvkový HelloAck, žiadny systémový kanál
    let mut old = Client::connect(addr).await;
    let ack = old.hello_with(vec!["sync".to_string()], None).await;
    assert!(ack.role.is_none(), "starý klient nesmie dostať 4. prvok");
    assert!(!ack.epochs.iter().any(|e| e.channel == system), "systémový kanál je pred starým klientom skrytý");

    // 2) roles-klient: rola v HelloAck + systémový kanál v epochách
    let mut roles_client = Client::connect(addr).await;
    let ack = roles_client
        .hello_with(vec!["sync".to_string(), "roles".to_string()], Some(uci_token.clone()))
        .await;
    assert_eq!(ack.role.as_ref().map(|(r, _)| r.as_str()), Some("user"));
    assert!(ack.epochs.iter().any(|e| e.channel == system), "roles-klient vidí systémový kanál");

    // 3) grant cez REST → roles-klient dostane Record (audit) + RoleUpdate,
    //    starý klient nedostane nič
    let (status, body) = http_post(
        addr,
        "/admin/roles",
        &admin_token,
        r#"{"account":"uci","role":"moderator","perms":5}"#,
    )
    .await;
    assert_eq!(status, 200, "grant adminom prechádza: {body}");

    let mut saw_record = false;
    let mut saw_role_update = false;
    for _ in 0..2 {
        let (msg_type, payload) = roles_client.frame().await;
        match MsgType::from_u8(msg_type) {
            Some(MsgType::Record) => {
                let env = Envelope::decode(&payload).expect("audit dekodovatelny");
                assert_eq!(env.stamp.channel, system);
                assert!(matches!(env.kind, myhsn_core::record::RecordKind::GrantRole));
                saw_record = true;
            }
            Some(MsgType::RoleUpdate) => {
                let u = wire::decode_role_update(&payload).expect("RoleUpdate dekodovatelny");
                assert_eq!(u.account, uci_id);
                assert_eq!(u.username, "uci");
                assert_eq!((u.role.as_str(), u.perms), ("moderator", 5));
                saw_role_update = true;
            }
            other => panic!("neočakávaný typ {other:?}"),
        }
    }
    assert!(saw_record && saw_role_update, "oboje pushy musia prísť");

    // starý klient: ďalšia správa počas grantu neprišla (žiadny unknown frame)
    // — overíme time-outom: čakáme len na vlastný re-Hello (pingpong)
    let old_ack = old.hello_with(vec!["sync".to_string()], None).await;
    assert!(old_ack.role.is_none());
}

// ===========================================================================
// F14c (MYHSN-58): skupinové kanály — caps gating, `ChannelRoleUpdate`
// (MsgType 10) a členstvo ako podmienka zápisu
// ===========================================================================

/// Pripraví uzol so **skupinovým** kanálom: `admin` je owner, `clen` je
/// member (má zariadenie pre podpis), `cudzie` nemá vzťah. Vráti id kanála,
/// id účtov a session tokeny (REST aj WS cesty).
fn setup_group(
    store: &SharedStore,
    name: &str,
    member_seed: &[u8; 32],
    alien_seed: &[u8; 32],
) -> (ChannelId, [u8; 32], [u8; 32], [u8; 32], String, String, String) {
    // `setup` dáva legacy kanál + účet `admin` so zariadením (seed 0xa1)
    let (_legacy, _) = setup(store, "admin", &[&[0xa1u8; 32]]);
    let mut s = store.lock().unwrap_or_else(|p| p.into_inner());
    let admin_id = s.account_by_username("admin").unwrap().unwrap().id;
    let member = s.create_account("clen", DUMMY_PHC, 1_000).unwrap();
    s.attest_device_key(
        &member.id,
        &DevicePublicKey::from_seed(member_seed),
        "d",
        1_000,
    )
    .unwrap();
    let alien = s.create_account("cudzie", DUMMY_PHC, 1_000).unwrap();
    s.attest_device_key(
        &alien.id,
        &DevicePublicKey::from_seed(alien_seed),
        "d",
        1_000,
    )
    .unwrap();
    let (group, _) = s
        .create_group_channel(
            name,
            ChannelKind::Mixed,
            &admin_id,
            "admin",
            (admin_id, [0xa1u8; 32]),
        )
        .unwrap();
    s.channel_add_member(&group.id, &member.id, (admin_id, [0xa1u8; 32]))
        .unwrap();
    drop(s);
    (
        group.id,
        admin_id,
        member.id,
        alien.id,
        put_test_session(store, &admin_id),
        put_test_session(store, &member.id),
        put_test_session(store, &alien.id),
    )
}

/// **Caps sú autorita protokolu (D-29):** group kanál sa starému klientu
/// vôbec neobjaví — ani v epochách, ani v 5. prvku `HelloAck`.
#[tokio::test]
async fn f14c_group_channels_hidden_without_channels_cap() {
    let (addr, store) = spawn_server().await;
    store
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .ensure_system_channel()
        .unwrap();
    let (group, _admin, _member, _alien, admin_token, _mt, _at) =
        setup_group(&store, "partia", &[0xb2u8; 32], &[0xc3u8; 32]);

    // 1) starý klient (len `sync`): ani s platnou session nedostane 5. prvok
    let mut old = Client::connect(addr).await;
    let ack = old
        .hello_with(vec!["sync".to_string()], Some(admin_token.clone()))
        .await;
    assert!(
        ack.role.is_none(),
        "4. prvok chce cap `roles` — starý klient ho nemá (F14a)"
    );
    assert!(
        ack.channel_roles.is_none(),
        "bez capu `channels` nesmie prísť 5. prvok"
    );
    assert!(
        !ack.epochs.iter().any(|e| e.channel == group),
        "group kanál je pred starým klientom skrytý"
    );

    // 2) klient s `roles` ale bez `channels`: group kanál stále nevidí
    let mut roles_only = Client::connect(addr).await;
    let ack = roles_only
        .hello_with(
            vec!["sync".to_string(), "roles".to_string()],
            Some(admin_token.clone()),
        )
        .await;
    assert!(ack.channel_roles.is_none());
    assert!(!ack.epochs.iter().any(|e| e.channel == group));

    // 3) klient s oboma capmi: epocha + 5. prvok s efektívnou rolou
    let mut full = Client::connect(addr).await;
    let ack = full
        .hello_with(
            vec!["sync".to_string(), "roles".to_string(), "channels".to_string()],
            Some(admin_token.clone()),
        )
        .await;
    assert!(
        ack.epochs.iter().any(|e| e.channel == group),
        "s capom `channels` musí byť group kanál v epochách"
    );
    let entries = ack.channel_roles.clone().expect("5. prvok musí prísť");
    assert_eq!(entries.len(), 1, "len kanály s rolou: {entries:?}");
    assert_eq!(entries[0].channel, group);
    assert_eq!(entries[0].role, "owner");
    assert!(!entries[0].muted);
    // uzol si svoje caps **nemení** — `lk` bot by neznámy cap mohol zhodiť
    assert_eq!(
        ack.caps,
        vec!["sync".to_string()],
        "NODE_CAPS ostáva [\"sync\"], schopnosti hlási GET /node/info"
    );

    // 4) bez session sa 5. prvok neposielava ani s capmi (rovnaká brána
    //    ako 4. prvok — žiadne pozičné `null`)
    let mut no_session = Client::connect(addr).await;
    let ack = no_session
        .hello_with(
            vec!["sync".to_string(), "roles".to_string(), "channels".to_string()],
            None,
        )
        .await;
    assert!(ack.role.is_none());
    assert!(ack.channel_roles.is_none());
}

/// **Push + gating zápisu:** audity a `ChannelRoleUpdate` (MsgType 10)
/// idú len reláciám s capom `"channels"`; do group kanála píšu len členovia
/// a stíšený člen dostane `Reject`.
#[tokio::test]
async fn f14c_channel_role_update_push_and_membership_gate() {
    let (addr, store) = spawn_server().await;
    let (group, _admin, member_id, _alien, admin_token, member_token, alien_token) =
        setup_group(&store, "partia2", &[0xd4u8; 32], &[0xe5u8; 32]);

    // člen s capmi + starý člen bez capov (ten nesmie vidieť nič skupinové)
    let mut capped = Client::connect(addr).await;
    let ack = capped
        .hello_with(
            vec!["sync".to_string(), "roles".to_string(), "channels".to_string()],
            Some(member_token.clone()),
        )
        .await;
    assert_eq!(
        ack.channel_roles.as_ref().expect("5. prvok")[0].role,
        "member",
        "člen vidí svoju kanálovú rolu"
    );
    let mut old = Client::connect(addr).await;
    let old_ack = old
        .hello_with(vec!["sync".to_string()], Some(member_token.clone()))
        .await;
    assert!(old_ack.channel_roles.is_none());

    // 1) **cudziec** (nie člen) appendne do group kanála → `Reject`
    let mut alien = Client::connect(addr).await;
    let alien_ack = alien
        .hello_with(
            vec!["sync".to_string(), "roles".to_string(), "channels".to_string()],
            Some(alien_token.clone()),
        )
        .await;
    assert!(
        alien_ack.channel_roles.as_ref().map(|v| v.is_empty()) == Some(true),
        "cudziec má prázdny zoznam rolí, nie `None`"
    );
    alien
        .send(MsgType::Record, &client_envelope(&[0xe5u8; 32], group, "cudzi text"))
        .await;
    assert_eq!(
        alien.expect_reject().await,
        REJECT_RECORD,
        "neclen nesmie pisat do skupiny"
    );

    // 2) **člen** appendne → `Ack` a poradie v skupinovej epoche
    let mut member = Client::connect(addr).await;
    let _ = member
        .hello_with(
            vec!["sync".to_string(), "roles".to_string(), "channels".to_string()],
            Some(member_token.clone()),
        )
        .await;
    member
        .send(MsgType::Record, &client_envelope(&[0xd4u8; 32], group, "clensky text"))
        .await;
    let ack = member.expect_ack().await;
    assert_eq!(ack.channel, group);
    assert_eq!(
        (ack.node_epoch, ack.node_seq),
        (0, 3),
        "skupina má vlastnú epochu: seq 1 = create_channel audit, 2 = pridanie          člena, 3 = tento príspevok"
    );

    // 3) **povýšenie cez REST** → capped klient dostane `Record` (audit
    //    kind 9 v group kanáli) + `ChannelRoleUpdate` (MsgType 10)
    let (status, body) = http_post(
        addr,
        &format!("/channels/{}/members", hex_of(&group)),
        &admin_token,
        r#"{"account":"cudzie"}"#,
    )
    .await;
    assert_eq!(status, 201, "owner prida člena: {body}");

    // (vlastný príspevok člena dorazí ako `Record` pred auditom — ten
    // preskočíme, počítame s ním)
    let mut saw_audit = false;
    let mut saw_update = false;
    for _ in 0..4 {
        let (msg_type, payload) = capped.frame().await;
        match MsgType::from_u8(msg_type) {
            Some(MsgType::Record) => {
                let env = Envelope::decode(&payload).expect("audit dekodovatelny");
                assert_eq!(env.stamp.channel, group, "záznam patrí do group kanála");
                if env.kind == myhsn_core::record::RecordKind::GrantChannelRole {
                    saw_audit = true;
                }
            }
            Some(MsgType::ChannelRoleUpdate) => {
                let u = wire::decode_channel_role_update(&payload).expect("ChannelRoleUpdate");
                assert_eq!(u.channel, group);
                assert_eq!(u.account, _alien);
                assert_eq!(u.username, "cudzie");
                assert_eq!(u.channel_role, "member");
                assert!(!u.muted);
                saw_update = true;
            }
            other => panic!("neočakávaný typ {other:?}"),
        }
        if saw_audit && saw_update {
            break;
        }
    }
    assert!(saw_audit && saw_update, "obe pushy musia prísť");

    // 4) **starý klient** nedostane z group kanála nič (ani audit, ani 10)
    old.expect_quiet().await;

    // 5) **stíšenie** → `ChannelRoleUpdate` s `muted = true`, ale **žiadny
    //    audit** (stíšenie je materializovaný stav bez zápisu do logu)
    let (status, body) = http_post(
        addr,
        &format!("/channels/{}/mute", hex_of(&group)),
        &admin_token,
        r#"{"account":"cudzie","duration_secs":3600}"#,
    )
    .await;
    assert_eq!(status, 200, "owner stíši člena: {body}");
    let mut update = None;
    for _ in 0..3 {
        let (msg_type, payload) = capped.frame().await;
        match MsgType::from_u8(msg_type) {
            Some(MsgType::ChannelRoleUpdate) => {
                update = Some(wire::decode_channel_role_update(&payload).unwrap());
                break;
            }
            // stíšenie **nie je** audit — žiadny `Record` k nemu nesmie prísť
            Some(MsgType::Record) => {
                let env = Envelope::decode(&payload).unwrap();
                assert_ne!(
                    env.kind,
                    myhsn_core::record::RecordKind::GrantChannelRole,
                    "stíšenie sa do logu nepíše"
                );
                continue;
            }
            other => panic!("neočakávaný typ {other:?}"),
        }
    }
    let u = update.expect("ChannelRoleUpdate s muted musí prísť");
    assert!(u.muted && u.channel_role == "member");
    old.expect_quiet().await;

    // 6) **stíšený člen** nemôže písať — `Reject` (rozhodnutie §7)
    let mut muted_client = Client::connect(addr).await;
    let _ = muted_client
        .hello_with(
            vec!["sync".to_string(), "roles".to_string(), "channels".to_string()],
            Some(alien_token.clone()),
        )
        .await;
    muted_client
        .send(MsgType::Record, &client_envelope(&[0xe5u8; 32], group, "po stíšeni"))
        .await;
    assert_eq!(
        muted_client.expect_reject().await,
        REJECT_RECORD,
        "stíšený účet nesmie pisat"
    );
    // ... a `HelloAck` mu to povie: `muted = true`
    let mut muted_probe = Client::connect(addr).await;
    let ack = muted_probe
        .hello_with(
            vec!["sync".to_string(), "roles".to_string(), "channels".to_string()],
            Some(alien_token.clone()),
        )
        .await;
    let entries = ack.channel_roles.expect("5. prvok");
    assert!(entries.iter().any(|e| e.channel == group && e.muted));
    let _ = member_id;
}

/// Hex id kanála pre REST cesty v testoch.
fn hex_of(id: &ChannelId) -> String {
    myhsn_core::record::to_hex(id)
}

// ===========================================================================
// MYHSN-109: cudzí device kľúč — autoritu má **kľúč**, nie relácia
// ===========================================================================

/// **MYHSN-109 (intita append-only logu):** autor záznamu pri WS appende
/// určuje výhradne **majister device kľúča**
/// (`Store::device_account_if_active`, `ws.rs`) — relácia žiadnu
/// autentizáciu nemá. Nechá apka prihlásiť účet **bob** kľúčom, ktorý
/// patrí **alice**, zostane bob a jeho podpisy sa pripíšu alice.
///
/// Uzol to striha na `POST /devices`: cudzí kľúč → **403**
/// `device_key_taken` (nie 409, lebo stará apka každé 409 prepúšťa ako
/// OK), vlastný kľúč → idempotentne **200**. Test ukazuje aj dôsledok,
/// keby sa cudzí kľúč preskočil: záznam v logu má ako autora **alice**.
#[tokio::test]
async fn myhsn109_foreign_device_key_is_rejected_by_devices_endpoint() {
    let (addr, store) = spawn_server().await;
    let seed_alice = [0xa1u8; 32]; // K1 — patrí alice
    let seed_bob = [0xb2u8; 32]; // K2 — patrí bobovi
    let (channel, _) = setup(&store, "alice", &[&seed_alice]);
    let alice_id = {
        let s = store.lock().unwrap_or_else(|p| p.into_inner());
        s.account_by_username("alice").unwrap().unwrap().id
    };

    // bob s vlastným K2 (register/login cesty kryjú unit testy v api.rs)
    let bob_id = {
        let mut s = store.lock().unwrap_or_else(|p| p.into_inner());
        let acc = s.create_account("bob", DUMMY_PHC, 1_000).unwrap();
        s.attest_device_key(&acc.id, &DevicePublicKey::from_seed(&seed_bob), "d", 1_000)
            .unwrap();
        acc.id
    };
    let bob_token = put_test_session(&store, &bob_id);

    // 1) bob atestuje **cudzí** K1 → 403 so strojovým kódom
    let k1_hex = hex_of(&public_from_seed(&seed_alice));
    let (status, body) = http_post(
        addr,
        "/devices",
        &bob_token,
        &format!(r#"{{"device_pub":"{k1_hex}"}}"#),
    )
    .await;
    assert_eq!(status, 403, "cudzi kluc musi byt odmietnuty: {body}");
    assert!(
        body.contains("device_key_taken"),
        "odpoved musi obsahovat strojovy kod: {body}"
    );
    let bob_devices = store
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .list_devices(&bob_id)
        .unwrap();
    assert_eq!(bob_devices.len(), 1, "odmietnuty atest nesmie pridat zariadenie");

    // 2) bobov **vlastný** K2 je idempotentný úspech (apka volá `/devices`
    //    pri každom prihlásení)
    let k2_hex = hex_of(&public_from_seed(&seed_bob));
    let (status, body) = http_post(
        addr,
        "/devices",
        &bob_token,
        &format!(r#"{{"device_pub":"{k2_hex}"}}"#),
    )
    .await;
    assert_eq!(status, 200, "vlastny kluc je idempotentny uspech: {body}");

    // 3) dôsledok obídenia: bob (relácia = bob) pośle obálku podpísanú
    //    **K1** → uzol ju prijme a zapíše pod **alice**, pretože autorita
    //    je kľúč. Presne preto je 403 na `/devices` nutný.
    let mut bob_ws = Client::connect(addr).await;
    bob_ws.hello(vec![]).await;
    bob_ws
        .send(
            MsgType::Record,
            &client_envelope(&seed_alice, channel, "cudzim klucom"),
        )
        .await;
    let ack = bob_ws.expect_ack().await;

    let raw = {
        let s = store.lock().unwrap_or_else(|p| p.into_inner());
        RecordStore::get(&*s, &myhsn_core::record::RecordHash(ack.hash))
            .unwrap()
            .expect("zaznam je v logu")
    };
    let env = Envelope::decode(&raw).expect("logovany zaznam dekodovatelny");
    assert_eq!(
        env.author.0,
        public_from_seed(&seed_alice),
        "autor zaznamu je majitel kluca K1"
    );
    assert_eq!(
        store
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .device_account_if_active(&public_from_seed(&seed_alice))
            .unwrap(),
        Some(alice_id),
        "K1 je viazany na alice, nie na bobovu relaciu"
    );
    assert_ne!(env.author.0, public_from_seed(&seed_bob));
}

// ===========================================================================
// MYHSN-40 (F14d): mazanie cudzieho príspevku — moderator s bitom
// DELETE_POSTS a channel admin (rozhodnutie F14c §6) cez skutočné WS
// ===========================================================================

/// To isté čo [`catch_up_kinds`], ale `Hello` s capmi a session tokenom —
/// group kanál sa bez capu `channels` nevysiela (F14c), takže dobehnutie
/// skupiny testujeme výhradne cez capped klienta.
async fn catch_up_kinds_with(
    addr: SocketAddr,
    caps: &[&str],
    session: &str,
    watermarks: &[HelloWatermark],
) -> Vec<myhsn_core::record::RecordKind> {
    let mut c = Client::connect(addr).await;
    c.hello_full(
        caps.iter().map(|s| s.to_string()).collect(),
        Some(session.to_string()),
        watermarks.to_vec(),
    )
    .await;
    let mut kinds = Vec::new();
    loop {
        let next = tokio::time::timeout(RECV_TIMEOUT, c.stream.next()).await;
        match next {
            Err(_) => break, // ticho = dobehnutie dokončené
            Ok(Some(Ok(Message::Binary(bytes)))) => {
                let (hdr, payload) = wire::decode_frame(&bytes).expect("platny frame");
                if MsgType::from_u8(hdr.msg_type) == Some(MsgType::Record) {
                    kinds.push(
                        Envelope::decode(payload)
                            .expect("dobehnutá obálka ide dekódovať")
                            .kind,
                    );
                }
            }
            Ok(other) => panic!("neočakávaná správa v dobehnutí: {other:?}"),
        }
    }
    kinds
}

/// **MYHSN-40 (F14d):** pravidlo „cudzí príspevok len s delete schopnosťou
/// a prísne vyššou hodnosťou“ cez **skutočné WS** (brána `ws.rs` →
/// `deletion::evaluate`), nie len unit testom:
///
/// legacy kanál:
/// - moderator s bitom `DELETE_POSTS` (grant cez REST `POST /admin/roles`)
///   tombstoneuje cudzí príspevok → `Ack` a čerstvý klient už príspevok
///   nevidí;
/// - moderator **bez** bitu (len `INVITE_USERS`) → `Reject` a odmietnutie
///   **nealokuje** `node_seq` (vzor `b6_tombstone_hides_post_from_feed...`);
///
/// group kanál:
/// - member nemezaj cudzí príspevok, channel admin (povýšený cez REST)
///   zmaže memberov príspevok ale **nie** ownerov (hodnosť 2 < 3).
#[tokio::test]
async fn f14d_moderator_and_channel_admin_delete_foreign_posts() {
    use myhsn_core::record::RecordKind;

    let (addr, store) = spawn_server().await;
    // group časť: admin = owner skupiny, clen = member, cudzie = nestranný
    let (group, admin_id, _member_id, _alien_id, admin_token, member_token, alien_token) =
        setup_group(&store, "partia-f14d", &[0xd4u8; 32], &[0xe5u8; 32]);
    // `setup_group` dáva ownerovi len kanálovú rolu — REST `/admin/roles`
    // je serverová koncovka, preto admina povýšime aj serverovo (role 2)
    store
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .apply_role_change(&admin_id, 2, 0, false, None)
        .unwrap();

    // legacy kanál + traja účty: autor, moderator s bitom, moderator bez bitu
    let seed_author = [0xf1u8; 32];
    let seed_mod = [0xf2u8; 32];
    let seed_mod2 = [0xf3u8; 32];
    let legacy = {
        let mut s = store.lock().unwrap_or_else(|p| p.into_inner());
        let ch = s
            .create_channel("nastienka-f14d", ChannelKind::Wall)
            .unwrap();
        for (name, seed) in [
            ("autor-f14d", seed_author),
            ("mod-f14d", seed_mod),
            ("mod2-f14d", seed_mod2),
        ] {
            let acc = s.create_account(name, DUMMY_PHC, 1_000).unwrap();
            s.attest_device_key(&acc.id, &DevicePublicKey::from_seed(&seed), "d", 1_000)
                .unwrap();
        }
        ch.id
    };

    // 1) grant role cez REST: mod má DELETE_POSTS (2), mod2 len INVITE_USERS (4)
    for (body, what) in [
        (
            r#"{"account":"mod-f14d","role":"moderator","perms":2}"#,
            "s bitom",
        ),
        (
            r#"{"account":"mod2-f14d","role":"moderator","perms":4}"#,
            "bez bita",
        ),
    ] {
        let (status, resp) = http_post(addr, "/admin/roles", &admin_token, body).await;
        assert_eq!(status, 200, "grant {what} cez REST: {resp}");
    }

    // 2) autor appendne cudzí príspevok (seq 1) a čerstvý klient ho vidí
    let mut author = Client::connect(addr).await;
    author.hello(vec![]).await;
    author
        .send(
            MsgType::Record,
            &client_envelope(&seed_author, legacy, "cudzi prispevok"),
        )
        .await;
    let post_ack = author.expect_ack().await;
    assert_eq!((post_ack.node_epoch, post_ack.node_seq), (0, 1));
    assert_eq!(
        catch_up_kinds(addr, &[wm(legacy, 0)]).await,
        vec![RecordKind::Post],
        "pred zásahom je príspevok v dobehnutí"
    );

    // 3) moderator S bitom → tombstone cudzieho príspevku prejde (seq 2)
    //    a čerstvý klient už príspevok NEUVIDÍ
    let mut mod_ws = Client::connect(addr).await;
    mod_ws.hello(vec![]).await;
    mod_ws
        .send(
            MsgType::Record,
            &client_deletion(
                &seed_mod,
                legacy,
                &Payload::Tombstone {
                    target: post_ack.hash,
                },
            ),
        )
        .await;
    let ts_ack = mod_ws.expect_ack().await;
    assert_eq!(
        (ts_ack.node_epoch, ts_ack.node_seq),
        (0, 2),
        "moderator s DELETE_POSTS smie tombstonovat cudzi prispevok"
    );
    assert_eq!(
        catch_up_kinds(addr, &[wm(legacy, 0)]).await,
        vec![RecordKind::Tombstone],
        "tombstone od moderatora skryje príspevok z dobehnutia"
    );

    // 4) moderator BEZ bita → `Reject` a odmietnutie NEALOKUJE node_seq:
    //    ďalší záznam autora má seq 3 (diera v poradí by bola chyba D-25)
    let mut mod2_ws = Client::connect(addr).await;
    mod2_ws.hello(vec![]).await;
    mod2_ws
        .send(
            MsgType::Record,
            &client_deletion(
                &seed_mod2,
                legacy,
                &Payload::Tombstone {
                    target: post_ack.hash,
                },
            ),
        )
        .await;
    assert_eq!(
        mod2_ws.expect_reject().await,
        REJECT_RECORD,
        "moderator bez bitu DELETE_POSTS nesmie mazat cudzi prispevok"
    );
    author
        .send(
            MsgType::Record,
            &client_envelope(&seed_author, legacy, "pokracovanie"),
        )
        .await;
    let next = author.expect_ack().await;
    assert_eq!(
        (next.node_epoch, next.node_seq),
        (0, 3),
        "odmietnuty mazaci zaznam nealokoval node_seq"
    );

    // --- group kanál ------------------------------------------------------
    // clen (member) a owner (admin) niečo napíšu; seq 1 = CreateChannel,
    // 2 = pridanie clena, 3 = clenov prispevok, 4 = ownerov prispevok
    let caps = vec![
        "sync".to_string(),
        "roles".to_string(),
        "channels".to_string(),
    ];
    let mut member = Client::connect(addr).await;
    member
        .hello_with(caps.clone(), Some(member_token.clone()))
        .await;
    member
        .send(
            MsgType::Record,
            &client_envelope(&[0xd4u8; 32], group, "clensky text"),
        )
        .await;
    let member_post = member.expect_ack().await;
    assert_eq!((member_post.node_epoch, member_post.node_seq), (0, 3));

    let mut owner = Client::connect(addr).await;
    owner
        .hello_with(caps.clone(), Some(admin_token.clone()))
        .await;
    owner
        .send(
            MsgType::Record,
            &client_envelope(&[0xa1u8; 32], group, "ownerov text"),
        )
        .await;
    let owner_post = owner.expect_ack().await;
    assert_eq!((owner_post.node_epoch, owner_post.node_seq), (0, 4));

    // 5) **member** (role 0) nemezaj cudzí (ownerov) príspevok → `Reject`
    member
        .send(
            MsgType::Record,
            &client_deletion(
                &[0xd4u8; 32],
                group,
                &Payload::Tombstone {
                    target: owner_post.hash,
                },
            ),
        )
        .await;
    assert_eq!(
        member.expect_reject().await,
        REJECT_RECORD,
        "member bez delete schopnosti nesmie mazat cudzi prispevok"
    );

    // 6) **povýšenie clena na channel admina** cez REST (owner), potom
    //    channel admin (2) **nemezaj** ownerov príspevok (3) — RankTooLow
    let (status, resp) = http_put(
        addr,
        &format!("/channels/{}/members/clen", hex_of(&group)),
        &admin_token,
        r#"{"role":"admin"}"#,
    )
    .await;
    assert_eq!(status, 200, "owner povysi clena na admina: {resp}");
    member
        .send(
            MsgType::Record,
            &client_deletion(
                &[0xd4u8; 32],
                group,
                &Payload::Tombstone {
                    target: owner_post.hash,
                },
            ),
        )
        .await;
    assert_eq!(
        member.expect_reject().await,
        REJECT_RECORD,
        "channel admin (2) nemezaj príspevok ownera (3)"
    );

    // 7) owner pridá cudzieho ako membera (audit seq 6), cudzie napisie (seq 7) a
    //    **channel admin zmaže jeho príspevok** (2 > 1) → `Ack` (seq 8)
    let (status, resp) = http_post(
        addr,
        &format!("/channels/{}/members", hex_of(&group)),
        &admin_token,
        r#"{"account":"cudzie"}"#,
    )
    .await;
    assert_eq!(status, 201, "owner prida cudzieho: {resp}");
    let mut alien = Client::connect(addr).await;
    alien
        .hello_with(caps.clone(), Some(alien_token.clone()))
        .await;
    alien
        .send(
            MsgType::Record,
            &client_envelope(&[0xe5u8; 32], group, "cudzie text"),
        )
        .await;
    let alien_post = alien.expect_ack().await;
    assert_eq!((alien_post.node_epoch, alien_post.node_seq), (0, 7));

    member
        .send(
            MsgType::Record,
            &client_deletion(
                &[0xd4u8; 32],
                group,
                &Payload::Tombstone {
                    target: alien_post.hash,
                },
            ),
        )
        .await;
    let admin_ts = member.expect_ack().await;
    assert_eq!(
        (admin_ts.node_epoch, admin_ts.node_seq),
        (0, 8),
        "channel admin zmaže memberov príspevok"
    );

    // 8) **member** (cudzie, 1) nemezaj príspevok channel admina (2)
    alien
        .send(
            MsgType::Record,
            &client_deletion(
                &[0xe5u8; 32],
                group,
                &Payload::Tombstone {
                    target: member_post.hash,
                },
            ),
        )
        .await;
    assert_eq!(
        alien.expect_reject().await,
        REJECT_RECORD,
        "member nemezaj príspevok channel admina"
    );

    // 9) čerstvý capped čitateľ group kanála: vidí clenov aj ownerov
    //    príspevok (2× Post), cudzieho už nie — namiesto neho tombstone
    let kinds = catch_up_kinds_with(
        addr,
        &["sync", "roles", "channels"],
        &member_token,
        &[wm(group, 0)],
    )
    .await;
    assert_eq!(
        kinds.iter().filter(|k| **k == RecordKind::Post).count(),
        2,
        "cudzom tombstonovany príspevok zmizne z dobehnutia: {kinds:?}"
    );
    assert_eq!(
        kinds
            .iter()
            .filter(|k| **k == RecordKind::Tombstone)
            .count(),
        1,
        "v dobehnutí je práve tombstone channel admina: {kinds:?}"
    );
}

// ===========================================================================
// F17a (MYHSN-71): brána modulov vo WS a push ModuleUpdate (D-36, D-37)
// ===========================================================================

/// Obálka hello modulu — prvý druh, ktorého platnosť závisí od **stavu
/// modulu**, nie od role autora.
#[cfg(feature = "module-hello")]
fn hello_envelope(
    author_seed: &[u8; 32],
    channel: ChannelId,
    label: &str,
    qty: u64,
) -> Vec<u8> {
    Envelope::build(
        author_seed,
        &Payload::HelloItem {
            label: label.to_string(),
            qty,
        },
        NodeStamp::new(channel, 0, 0, [0u8; 32]),
        b"",
        None,
    )
    .encode()
}

/// **Kritérium DoD (b):** vypnutý modul → `Reject` a to **pred `alloc_seq`**
/// (rozhodnutie D-37, vzor `deletion::moderation_gate`). Dôkaz nie je text
/// dôvodu ale **poradie**: po odmietnutom zázname dostane ďalší platný
/// záznam susedné `node_seq` a kanál nemá dieru. Kde by brána bežala až po
/// alokácii, `node_seq` by skočil o 1 — a diera v poradí je lacný DOS.
#[cfg(feature = "module-hello")]
#[tokio::test]
async fn f17a_ws_module_gate_rejects_before_alloc_seq_and_leaves_no_gap() {
    let (addr, store) = spawn_server().await;
    let seed = [0xf1u8; 32];
    let (channel, _devices) = setup(&store, "modul-hracka", &[&seed]);

    let mut c = Client::connect(addr).await;
    c.hello(vec![]).await;

    // 1) zapnutý modul: HelloItem prejde a je to seq 1
    c.send(MsgType::Record, &hello_envelope(&seed, channel, "rohliky", 2))
        .await;
    let ack = c.expect_ack().await;
    assert_eq!((ack.node_epoch, ack.node_seq), (0, 1), "prvy zaznam je seq 1");

    // 2) modul vypneme tou istou cestou, ako to robí admin API (meta override)
    store
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .set_module_state_override("hello", Some("disabled"))
        .unwrap();

    // 3) HelloItem je odmietnutý
    c.send(MsgType::Record, &hello_envelope(&seed, channel, "druhy", 1))
        .await;
    let code = c.expect_reject().await;
    assert_eq!(code, REJECT_RECORD, "vypnuty modul => Reject s kodom Record");

    // 4) **dôkaz absencie diery:** ďalší platný záznam musí mať seq 2
    c.send(MsgType::Record, &client_envelope(&seed, channel, "po odmietnuti"))
        .await;
    let ack = c.expect_ack().await;
    assert_eq!(
        (ack.node_epoch, ack.node_seq),
        (0, 2),
        "odmietnutie nesmie nechat dieru v node_seq (D-37)"
    );

    // 5) kanálové počítadlo išlo na 3, nie na 4 → alokovalo sa práve 2-krát
    let next = store
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .peek_next_seq(&channel, 0)
        .unwrap();
    assert_eq!(next, 3, "kanál nesmie mať vynechané poradie po odmietnutí");

    // 6) odmietnutý záznam nie je v logu
    let count = store
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .record_count()
        .unwrap();
    assert_eq!(count, 2, "log obsahuje práve dva prijaté záznamy");

    // 7) zapnutie modul vráti — HelloItem opäť prejde (seq 3)
    store
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .set_module_state_override("hello", Some("enabled"))
        .unwrap();
    c.send(MsgType::Record, &hello_envelope(&seed, channel, "znova", 5))
        .await;
    let ack = c.expect_ack().await;
    assert_eq!((ack.node_epoch, ack.node_seq), (0, 3), "znova zapnuty modul prijíma");
}

/// **Kritérium DoD (b) + validácia operácie:** zapnutý modul síce prijme
/// `HelloItem`, ale pravidlá telá pozná **len modul** (`validate_op`) — jadro
/// ich neopakuje. Odmietnutie opäť prebieha pred alokáciou poradia.
#[cfg(feature = "module-hello")]
#[tokio::test]
async fn f17a_ws_hello_item_is_validated_by_the_module_itself() {
    let (addr, store) = spawn_server().await;
    let seed = [0xf2u8; 32];
    let (channel, _) = setup(&store, "modul-validacia", &[&seed]);

    let mut c = Client::connect(addr).await;
    c.hello(vec![]).await;

    // prázdny label → Reject (pravidlá má modul, nie jadro)
    c.send(MsgType::Record, &hello_envelope(&seed, channel, "", 1))
        .await;
    assert_eq!(c.expect_reject().await, REJECT_RECORD, "prazdny label");

    // qty nad limitom modulu → Reject
    c.send(MsgType::Record, &hello_envelope(&seed, channel, "velke", 1_000_001))
        .await;
    assert_eq!(c.expect_reject().await, REJECT_RECORD, "qty nad limitom");

    // ani jedno odmietnutie nealokovalo poradie
    let next = store
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .peek_next_seq(&channel, 0)
        .unwrap();
    assert_eq!(next, 1, "zamietnuta operacia nesmie alokovat node_seq");

    // platné telo prejde
    c.send(MsgType::Record, &hello_envelope(&seed, channel, "rohliky", 3))
        .await;
    let ack = c.expect_ack().await;
    assert_eq!((ack.node_epoch, ack.node_seq), (0, 1));
}

/// **Kritérium DoD (a), WS časť:** `ModuleUpdate` (MsgType 11) sa doručí len
/// reláciám s capom `"modules"`. Cap je brána **doručenia**, nie právo k
/// modulu (D-36): stará apka neznámy frame odmietne a reconnectuje, preto
/// uzol jej ho neposiela. Prístup k modulu rozhoduje server pri dopyte.
#[tokio::test]
async fn f17a_module_update_push_goes_only_to_sessions_with_the_cap() {
    let store: SharedStore = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    // WsState staviame priamo — potrebujeme rukoväť broadcastera, ktorú
    // `spawn_server` (celý router) nezverejňuje
    let ws_state = node::ws::WsState::new(store.clone());
    let broadcaster = ws_state.broadcaster();
    let app = node::ws::ws_router(ws_state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let mut capped = Client::connect(addr).await;
    capped
        .hello_with(vec!["sync".to_string(), "modules".to_string()], None)
        .await;
    let mut plain = Client::connect(addr).await;
    plain.hello_with(vec!["sync".to_string()], None).await;

    broadcaster.broadcast_module_update("hello", "disabled", 1);

    let (msg_type, payload) = capped.frame().await;
    assert_eq!(
        msg_type,
        MsgType::ModuleUpdate as u8,
        "capped relácia dostane MsgType 11"
    );
    let update = wire::decode_module_update(&payload).unwrap();
    assert_eq!(update.module, "hello");
    assert_eq!(update.state, "disabled");
    assert_eq!(update.version, 1);

    // relácia bez capu nesmie dostať nič — inak by stará apka reconnectovala
    plain.expect_quiet().await;
}

// --- F17b (MYHSN-72): limity na WS ceste ---------------------------------

/// **Limity sa vynucujú aj na WS, nie len na REST:** uzol podá modulu jeho
/// platné limity (z `[modules]`) a `validate_op` podľa nich odmietne záznam
/// **pred** alokáciou `node_seq` (D-37). Dôvod v `Reject` musí citovať
/// hranicu z **konfigurácie** — keby text vyzeral ako východzích 64, klient
/// by nevedel, čo má poslať.
#[cfg(feature = "module-hello")]
#[tokio::test]
async fn f17b_ws_rejects_record_over_module_limit_with_reason() {
    let (addr, store) = spawn_server_with_modules(modules_cfg(
        "\nhello = { enabled = true, label_max_chars = 5, qty_max = 9 }\n",
    ))
    .await;
    let seed = [0xf4u8; 32];
    let (channel, _) = setup(&store, "modul-limity", &[&seed]);

    let mut c = Client::connect(addr).await;
    c.hello(vec![]).await;

    // 6 znakov je nad limit 5 (východzích by bolo 64, takže toto dokazuje,
    // že uzol skutočne čítal konfiguráciu)
    c.send(MsgType::Record, &hello_envelope(&seed, channel, "123456", 1))
        .await;
    let (code, reason) = c.expect_reject_reason().await;
    assert_eq!(code, REJECT_RECORD, "label nad limitom");
    assert!(
        reason.contains("1..=5"),
        "dovod musi citovat limit z konfiguracie, nie vychodziu hodnotu: {reason}"
    );

    // qty nad limitom z konfigurácie
    c.send(MsgType::Record, &hello_envelope(&seed, channel, "ok", 10))
        .await;
    let (code, reason) = c.expect_reject_reason().await;
    assert_eq!(code, REJECT_RECORD, "qty nad limitom");
    assert!(reason.contains("max 9"), "dovod cita limit qty: {reason}");

    // obe odmietnutia pred `alloc_seq` — žiadna diera v poradí (D-37)
    let next = store
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .peek_next_seq(&channel, 0)
        .unwrap();
    assert_eq!(next, 1, "odmietnuty zaznam nesmie alokovat node_seq");

    // presne na hranici prejde → hranica platí, nie je to len hláška
    c.send(MsgType::Record, &hello_envelope(&seed, channel, "12345", 9))
        .await;
    let ack = c.expect_ack().await;
    assert_eq!((ack.node_epoch, ack.node_seq), (0, 1), "na hranici to prejde");
}

/// **Override limitu v `meta` má prednosť pred TOML aj na WS ceste** a
/// platí bez reštartu uzla — rovnaká per-uzol cesta, akú používa admin API
/// na prepínanie modulu. Bez tohto testu by override bol dokázaný len na REST.
#[cfg(feature = "module-hello")]
#[tokio::test]
async fn f17b_ws_limit_override_in_meta_beats_toml_without_restart() {
    let (addr, store) =
        spawn_server_with_modules(modules_cfg("\nhello = { enabled = true, label_max_chars = 5 }\n"))
            .await;
    let seed = [0xf5u8; 32];
    let (channel, _) = setup(&store, "modul-limity-override", &[&seed]);

    let mut c = Client::connect(addr).await;
    c.hello(vec![]).await;

    // TOML: 6 znakov neprejde
    c.send(MsgType::Record, &hello_envelope(&seed, channel, "123456", 1))
        .await;
    let (_, reason) = c.expect_reject_reason().await;
    assert!(reason.contains("1..=5"), "platí TOML: {reason}");

    // operátor dvihne limit v `meta` (bez reštartu, bez zmeny TOML)
    store
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .set_module_limits_override("hello", Some(r#"{"label_max_chars": 12}"#))
        .unwrap();

    // ten istý záznam teraz prejde
    c.send(MsgType::Record, &hello_envelope(&seed, channel, "123456", 1))
        .await;
    let ack = c.expect_ack().await;
    assert_eq!((ack.node_epoch, ack.node_seq), (0, 1), "override ma prednost");

    // a nový limit tiež platí: 13 znakov je nad 12
    c.send(
        MsgType::Record,
        &hello_envelope(&seed, channel, "1234567890123", 1),
    )
    .await;
    let (_, reason) = c.expect_reject_reason().await;
    assert!(reason.contains("1..=12"), "dovod cita override: {reason}");
}

/// **Neznámy kľúč limity uzamkne aj WS:** záznam druhu modulu neprejde a
/// uzol odpovie rovnakým dôvodom ako pri vypnutom moduli — a opäť **nič
/// nealokuje**. Uzol pritom beďalej slúži ostatným (D-38).
#[cfg(feature = "module-hello")]
#[tokio::test]
async fn f17b_ws_unknown_limit_key_closes_module_but_node_serves_others() {
    let (addr, store) =
        spawn_server_with_modules(modules_cfg("\nhello = { enabled = true, max_itemz = 3 }\n")).await;
    let seed = [0xf6u8; 32];
    let (channel, _) = setup(&store, "modul-zla-konfiguracia", &[&seed]);

    let mut c = Client::connect(addr).await;
    c.hello(vec![]).await;

    c.send(MsgType::Record, &hello_envelope(&seed, channel, "cokolvek", 1))
        .await;
    let (code, reason) = c.expect_reject_reason().await;
    assert_eq!(code, REJECT_RECORD, "zly kľúč = zamknuty modul");
    assert!(
        reason.contains("je vypnuty"),
        "dovod je rovnaky ako pri vypnutom moduli: {reason}"
    );

    // uzol beží: bežný záznam (nie modul) prejde aj naďalej — a dostane
    // poradie 1, teda zamknutý modul pred ním nenechal dieru
    c.send(MsgType::Record, &client_envelope(&seed, channel, "este funguje"))
        .await;
    let ack = c.expect_ack().await;
    assert_eq!(
        (ack.node_epoch, ack.node_seq),
        (0, 1),
        "uzol sluzi dalej (D-38) a zamknuty modul nealokoval poradie"
    );

    let next = store
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .peek_next_seq(&channel, 0)
        .unwrap();
    assert_eq!(next, 2, "odmietnuty zaznam modulu nesmie alokovat node_seq");
}

/// **MYHSN-72 (DoD (3)): audit limitov nemôže appendnúť klient.**
///
/// Druh 13 (`ModuleChange`) je na systémovej aj na bežnom kanáli v
/// whiteliste druhov, ktoré píše **výhradne uzol** (`ws.rs:628-645`).
/// Bez tohto testu by whitelist bol len tvrdenie v kóde: klient s platne
/// podpísanou obálkou by inak falzifikoval históriu zmien limitov —
/// „admin zdvihol max_items“ — a audit by stratil zmysel. Test posiela
/// takú obálku do **bežného** kanála (nie systémového), aby bolo jasné,
/// že zákaz nie je viazaný na to, že ide o systémový kanál, ale na druh.
#[tokio::test]
async fn f17c_ws_client_cannot_append_module_change_audit() {
    let (addr, store) = spawn_server().await;
    let seed = [0xf6u8; 32];
    let (channel, _) = setup(&store, "audit-falzifikat", &[&seed]);

    let mut c = Client::connect(addr).await;
    c.hello(vec![]).await;

    // klientom podpísaný audit zmeny limitov — presne to, čo uzol nikdy
    // neprijme: audit vzniká iba v `store::apply_module_limits_change`
    let forged = Envelope::build(
        &seed,
        &Payload::ModuleChange {
            module: "hello".into(),
            action: "limits".into(),
            by: seed,
            by_device: seed,
            detail: Some(r#"{"changed":{"max_items":{"from":5,"to":1000000}}}"#.into()),
        },
        NodeStamp::new(channel, 0, 0, [0u8; 32]),
        b"",
        None,
    );
    c.send(MsgType::Record, &forged.encode()).await;

    let (code, reason) = c.expect_reject_reason().await;
    assert_eq!(code, REJECT_RECORD, "klient nesmie appendnut kind 13");
    assert!(
        reason.contains("len uzol") && reason.contains("13"),
        "dovod musi pomenovat whitelist uzla: {reason}"
    );

    // ani poradie sa nealokovalo, ani záznam druhu 13 nevznikol
    let next = store
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .peek_next_seq(&channel, 0)
        .unwrap();
    assert_eq!(next, 1, "odmietnuty audit nesmie alokovat node_seq");
    let audits = {
        let mut s = store.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .query_row("SELECT COUNT(1) FROM records WHERE kind = 13", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    assert_eq!(audits, 0, "falzifikat sa nesmie dostat do logu");

    // uzol po pokuse slúži ďalej
    c.send(MsgType::Record, &client_envelope(&seed, channel, "porad funguje"))
        .await;
    let ack = c.expect_ack().await;
    assert_eq!((ack.node_epoch, ack.node_seq), (0, 1), "uzol neprestal sluzit");
}

/// **MYHSN-72 (DoD (5)): limit nastavený admin endpointom platí na WS
/// ceste okamžite, bez reštarta.** Koniec-k-koncu: HTTP `POST
/// /admin/modules/hello/limits` na **tom istom bežiacom uzle**, potom ten
/// istý WS klient pošle ten istý záznam — pred zásahom odmietnutý, po
/// zásahu prijatý. Žiadne volanie priamo do úložne, žiadne zostavenie
/// nového uzla.
#[cfg(feature = "module-hello")]
#[tokio::test]
async fn f17c_ws_limit_set_by_admin_endpoint_is_live_without_restart() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let (addr, store) =
        spawn_server_with_modules(modules_cfg("\nhello = { enabled = true, label_max_chars = 5 }\n"))
            .await;

    // admin účet + relácia priamo v úložni (register/login cesty kryjú
    // unit testy v api.rs; tu potrebujeme len platný bearer token)
    let token = {
        // relácia musí mať reálny časový razítko: `session_account`
        // porovnáva expiráciu s wall-clock `now`, nie s časom testu
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let mut s = store.lock().unwrap_or_else(|p| p.into_inner());
        let out = s
            .register_account("operator", DUMMY_PHC, now, true, false, false, None)
            .expect("register admin operatora");
        assert!(out.became_admin, "prvy ucet je admin");
        // bearer token je **surový** token; v `sessions` sa kľúči jeho
        // hash (rovnako to robí `POST /login`)
        let token = [0x77u8; 32];
        s.put_session(&node::auth::hash_session_token(&token), &out.account.id, now, 3600)
            .unwrap();
        myhsn_core::record::to_hex(&token)
    };

    let seed = [0xf7u8; 32];
    let (channel, _) = setup(&store, "limit-zivy", &[&seed]);

    // capy `modules` + `roles`: po zápise chceme vidieť `ModuleUpdate`
    // (MsgType 11) aj push auditného záznamu do živého kanála
    let mut c = Client::connect(addr).await;
    c.hello_with(
        vec!["sync".to_string(), "modules".to_string(), "roles".to_string()],
        None,
    )
    .await;

    // 1) TOML limit 5: 6 znakov neprejde
    c.send(MsgType::Record, &hello_envelope(&seed, channel, "123456", 1))
        .await;
    let (_, reason) = c.expect_reject_reason().await;
    assert!(reason.contains("1..=5"), "platí TOML: {reason}");

    // 2) operátor zasiahne **cez HTTP endpoint** na tom istom uzle
    let body = r#"{"limits":{"label_max_chars":12}}"#;
    let req = format!(
        "POST /admin/modules/hello/limits HTTP/1.1\r\nHost: {addr}\r\n\
         Authorization: Bearer {token}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut http = TcpStream::connect(addr).await.unwrap();
    http.write_all(req.as_bytes()).await.unwrap();
    http.flush().await.unwrap();
    let mut resp = Vec::new();
    http.read_to_end(&mut resp).await.unwrap();
    let resp = String::from_utf8_lossy(&resp).to_string();
    assert!(resp.contains("200 OK"), "endpoint vráti 200: {resp}");
    assert!(resp.contains("\"audit_hash\""), "200 nesie hash auditu: {resp}");

    // 2b) **DoD (5):** po commite uzol pošiel `ModuleUpdate` (MsgType 11) a
    // push auditu. Obe až po commite — zamietnutú zmenu nikdy neoznámime.
    let mut saw_audit_push = false;
    let mut update = None;
    for _ in 0..4 {
        let (msg_type, payload) = c.frame().await;
        match MsgType::from_u8(msg_type) {
            Some(MsgType::Record) => {
                if let Ok(Payload::ModuleChange { action, module, .. }) = Envelope::decode(&payload).unwrap().payload()
                {
                    assert_eq!(action, "limits");
                    assert_eq!(module, "hello");
                    saw_audit_push = true;
                }
            }
            Some(MsgType::ModuleUpdate) => {
                update = Some(wire::decode_module_update(&payload).unwrap());
            }
            other => panic!("cakany Record alebo ModuleUpdate, prisiel typ {other:?}"),
        }
        if saw_audit_push && update.is_some() {
            break;
        }
    }
    assert!(saw_audit_push, "audit z endpointu sa pushuje do živého kanála");
    let update = update.expect("po zápise limitov prisiel ModuleUpdate");
    assert_eq!(update.module, "hello");
    assert_eq!(update.state, "enabled", "state je efektívny, nie surový");

    // 3) ten istý WS klient, ten istý záznam: teraz prejde
    c.send(MsgType::Record, &hello_envelope(&seed, channel, "123456", 1))
        .await;
    let ack = c.expect_ack().await;
    assert_eq!(
        (ack.node_epoch, ack.node_seq),
        (0, 1),
        "limit z endpointu platí na WS bez reštarta"
    );

    // 4) nový limit skutočne platí: 13 znakov je nad 12
    c.send(MsgType::Record, &hello_envelope(&seed, channel, "1234567890123", 1))
        .await;
    let (_, reason) = c.expect_reject_reason().await;
    assert!(reason.contains("1..=12"), "novy rozsah je 1..=12: {reason}");

    // 5) audit z endpointu je v logu uzla (kind 13, action limits)
    let audits = {
        let mut s = store.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .query_row(
                "SELECT COUNT(1) FROM records WHERE kind = 13",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
    };
    assert_eq!(audits, 1, "kazdy zasah = prave jeden audit");
}
