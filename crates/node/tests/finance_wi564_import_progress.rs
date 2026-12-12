#![cfg(feature = "module-finance")]
//! **WI 564 (MYHSN-94 medzera):** testy priebehu importu `.mmb` v % a
//! timing meranie `big_50k` (#[ignore] per D-60) cez **skutočnú** commit
//! cestu.
//!
//! Karta 564 dovzdáva dva AC body, ktoré na main chýbali:
//!
//! 1. **priebeh v % cez WS** — write-knižnica
//!    [`import_mmb_with_progress`](node::modules::finance::mmex_import::import_mmb_with_progress)
//!    reportuje `(pct, processed, total)` po každom prekročení
//!    percentuálnej hranice a commit handler to pushuje existujúcim WS
//!    mechanizmom (MsgType 12 `ImportProgress` za capom
//!    `"import_progress"`). Testy tu viažu:
//!    - udalosti sú **monotónne** a **končia na 100 %** (knižnicový sink
//!      aj skutočný WS klient s capom — E2E cez spawn server + oneshot
//!      commit, vzor `ws_sync.rs`),
//!    - klient **bez** capu frame nikdy nedostane (brána capu, ten istý
//!      dôvod ako pri `RoleUpdate`/`ModuleUpdate` — stará apka by na
//!      neznámy MsgType spadla do reconnect loopu).
//! 2. **timing meranie** — `big_50k.mmb` (50 000 transakcií, fixtura z
//!    `tests/fixtures/mmex/`) cez REST `POST /m/finance/books/{b}/import/commit`
//!    (raw bajty, presne produkčná cesta) meria wall time
//!    (`std::time::Instant`) voči AC bound **< 60 s**. **Test je `#[ignore]`
//!    (D-60: časy sú informatívne, záväzná je asymptotika/plán):**
//!    absolútna sekunda na zdieľaných runneroch je flaky (pipeline 5928:
//!    83 s > 60 s pri inak zdravom kóde), takže meranie nesmie blokovať
//!    CI. Spúšťa sa ručne alebo perf jobom:
//!    `cargo test -p node --test finance_wi564_import_progress
//!    wi564_big_50k -- --ignored --nocapture`. Blokujúce funkčné krytie
//!    commit cesty ostáva v priebehových testoch (`min_v19`) a v parity
//!    write-cestě `finance_wi369_mmex_fixture_parity`.
//!
//! Fixtúra `min_v19.mmb` (1 účet, 3 transakcie) sa používa na priebehové
//! testy — malá, aby test neprijal cenu `big_50k`; `big_50k` meria len
//! timing test.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use futures::{SinkExt, StreamExt};
use myhsn_core::wire::{self, Hello, HelloWatermark, Header, MsgType, WIRE_VERSION};
use node::api::SharedStore;
use node::modules::finance::mmex_import::import_mmb_with_progress;
use node::modules::finance_mmex::{open_mmb_readonly, MmbFile};
use node::store::Store;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};
use tower::ServiceExt; // oneshot

// --- helpery (vzor `finance_wi255_mmex_import_commit.rs` / `ws_sync.rs`) ----

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi564-test-media")),
        node::calls::CallsState::off(shared.clone()),
        &node::cors::HttpConfig::default(),
        std::sync::Arc::new(node::roles::AuthConfig::default()),
        node::modules::ModulesConfig::default(),
        std::sync::Arc::new(node::caps::CreateGate::new(node::caps::ChannelsConfig::default())),
    )
}

const DUMMY_PHC: &str = "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHRzYWx0c2ExMg$c2figbmlnLXNpZ25pZ2wtc2lnbmlnbC1zaWduaWdsLXNpZ25pZ2w";

fn now() -> u64 {
    std::time::UNIX_EPOCH.elapsed().unwrap().as_secs()
}

/// (autor, session token) — účet priamo v úložni (REST vrstvu kryje book
/// creation nižšie tou istou produkčnou cestou ako iné finance testy).
fn make_session(shared: &SharedStore, username: &str) -> ([u8; 32], String) {
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let acc = s.create_account(username, DUMMY_PHC, now()).unwrap();
    let token = node::auth::new_session_token();
    s.put_session(&node::auth::hash_session_token(&token), &acc.id, now(), 3600)
        .unwrap();
    (acc.id, myhsn_core::record::to_hex(&token))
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

/// Volanie s **raw telom** (upload `.mmb`, nie JSON) — presne produkčná
/// commit cesta (WI 255).
async fn call_raw(app: &axum::Router, path: &str, token: &str, body: Vec<u8>) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header("content-type", "application/octet-stream")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::from(body))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 26).await.unwrap();
    let json = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|e| panic!("nie JSON pre commit {path}: {e}"))
    };
    (status, json)
}

async fn create_book_as(app: &axum::Router, username: &str, token: &str) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        "/m/finance/books",
        Some(token),
        Some(json!({"name": format!("Kniha {username}"), "template": "empty"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha: {resp}");
    resp["book"]["book_id"].as_str().unwrap().to_string()
}

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mmex")
}

/// Strop zhodný s existujúcimi testami importu (wi369: 64 MiB).
fn open_fixture(file: &str) -> MmbFile {
    open_mmb_readonly(&fixtures_dir().join(file), 64 * 1024 * 1024)
        .unwrap_or_else(|e| panic!("fixtúra {file} sa otvorí read-only: {e}"))
}

fn limits() -> myhsn_core::modules::ModuleLimits {
    myhsn_core::modules::ModuleLimits::new(std::collections::BTreeMap::new())
}

// =============================================================================
// (1) Priebeh v % — knižnicový sink: monotónne, prvá 0 %, posledná 100 %
// =============================================================================

/// Udalosti priebehu write-knižnice na malej fixtúre (`min_v19`): prvá
/// udalosť je 0 % s `processed == 0`, percentá sú monotónne
/// nerastúce, posledná udalosť je 100 % s `processed == total` a počet
/// udalostí je ohraničený (najviac jedna na percentuálnu hranicu +
/// finálna). Počty sedia na `ops_total` plánu.
#[tokio::test]
async fn wi564_progress_events_monotonic_reaching_100() {
    let shared = store();
    let app = router_with(shared.clone());
    let (author, token) = make_session(&shared, "wi564-progress");
    let book_id = create_book_as(&app, "wi564-progress", &token).await;
    let file = open_fixture("min_v19.mmb");

    let mut events: Vec<(u8, usize, usize)> = Vec::new();
    let outcome = import_mmb_with_progress(
        &shared,
        &limits(),
        &author,
        &book_id,
        &file,
        "wi564-progress-1",
        Some(&mut |pct, processed, total| events.push((pct, processed, total))),
    )
    .expect("import min_v19 musi prejit");
    let total = outcome.plan.ops.len();
    assert!(total > 0, "min_v19 ma nejake operacie planu");

    assert!(!events.is_empty(), "priebeh musi aspon jednu udalost vydat");
    // prvá udalosť: 0 % po nulovej pracnej záložke
    assert_eq!(events[0], (0, 0, total), "prvá udalosť je 0 %: {events:?}");
    // monotónne percentá aj počty spracovania
    for w in events.windows(2) {
        assert!(
            w[1].0 >= w[0].0,
            "percentá musia rásť monotónne: {events:?}"
        );
        assert!(
            w[1].1 >= w[0].1,
            "processed musi tiez rast monotónne: {events:?}"
        );
        assert!(w[1].1 <= w[1].2, "processed <= total: {events:?}");
    }
    // posledná udalosť: 100 % po všetkých operáciách
    assert_eq!(
        *events.last().unwrap(),
        (100, total, total),
        "posledná udalosť je 100 % s plným počtom: {events:?}"
    );
    // počet udalostí je hranicovaný percentuálnymi krokmi (nie na operáciu)
    assert!(
        events.len() <= 101,
        "udalostí nesmie byt viac ako pocet percentualnych hranic + final: {}",
        events.len()
    );
    assert!(events.len() >= 2, "aspoň 0 % a 100 %: {events:?}");
}

/// Rovnaká zmluva priebehu aj na **druhom** (idempotentnom) commite —
/// preskočené operácie sa do `processed` tiež počítajú a priebeh opäť
/// končí na 100 %.
#[tokio::test]
async fn wi564_progress_events_second_commit_also_reaches_100() {
    let shared = store();
    let app = router_with(shared.clone());
    let (author, token) = make_session(&shared, "wi564-idem");
    let book_id = create_book_as(&app, "wi564-idem", &token).await;
    let file = open_fixture("min_v19.mmb");

    let first = import_mmb_with_progress(
        &shared,
        &limits(),
        &author,
        &book_id,
        &file,
        "wi564-idem-1",
        None,
    )
    .expect("prvý import");
    assert!(first.applied > 0);

    let mut events: Vec<(u8, usize, usize)> = Vec::new();
    let second = import_mmb_with_progress(
        &shared,
        &limits(),
        &author,
        &book_id,
        &file,
        "wi564-idem-2",
        Some(&mut |pct, processed, total| events.push((pct, processed, total))),
    )
    .expect("druhý import");
    assert_eq!(second.skipped_already_applied, first.applied, "druhý commit preskočí všetko");
    let total = second.plan.ops.len();
    assert_eq!(events.last().copied(), Some((100, total, total)), "priebeh končí na 100 %: {events:?}");
    for w in events.windows(2) {
        assert!(w[1].0 >= w[0].0, "monotónne percentá aj pri idempotente: {events:?}");
    }
}

// =============================================================================
// (1b) Priebeh cez WS — E2E: skutočný server, skutočný WS klient, commit
// =============================================================================

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Spustí skutočný axum server na ephemeral porti a vráti aj router pre
/// oneshot volania — zdieľajú tú istú úložňu aj tú istú WS rukoväť
/// (`ws_state.broadcaster()` je Arc zdieľaný mapou klientov).
async fn spawn_server() -> (SocketAddr, axum::Router, SharedStore) {
    let shared = store();
    let app = router_with(shared.clone());
    let serve_app = app.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, serve_app).await.unwrap();
    });
    (addr, app, shared)
}

/// Minimálny WS klient pre test brány capu (vzor `ws_sync.rs`).
struct WsTestClient {
    sink: futures::stream::SplitSink<WsStream, Message>,
    stream: futures::stream::SplitStream<WsStream>,
}

impl WsTestClient {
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

    /// `Hello` s danými capmi → `HelloAck`.
    async fn hello_with(&mut self, caps: Vec<&str>) -> wire::HelloAck {
        self.send(
            MsgType::Hello,
            &wire::encode_hello(&Hello {
                proto_min: 0,
                proto_max: 0,
                caps: caps.iter().map(|c| c.to_string()).collect(),
                watermarks: Vec::<HelloWatermark>::new(),
                session: None,
            }),
        )
        .await;
        loop {
            let msg = tokio::time::timeout(Duration::from_secs(3), self.stream.next())
                .await
                .expect("timeout: HelloAck nedošiel")
                .expect("stream sa zavrel")
                .expect("chyba WebSocket");
            if let Message::Binary(bytes) = msg {
                let (hdr, payload) = wire::decode_frame(&bytes).unwrap();
                if hdr.msg_type == MsgType::HelloAck as u8 {
                    return wire::decode_hello_ack(payload).unwrap();
                }
            }
        }
    }

    /// Čaká na frame daného typu (Ping/Pong preskočí); vracia payload.
    async fn frame_of_type(&mut self, want: u8, within: Duration) -> Option<Vec<u8>> {
        let deadline = tokio::time::Instant::now() + within;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() {
                return None;
            }
            let msg = tokio::time::timeout(left, self.stream.next())
                .await
                .ok()??
                .expect("chyba WebSocket");
            if let Message::Binary(bytes) = msg {
                let (hdr, payload) = wire::decode_frame(&bytes).unwrap();
                if hdr.msg_type == want {
                    return Some(payload.to_vec());
                }
            }
        }
    }
}

/// **E2E priebehu cez WS:** klient s capom `"import_progress"` dostáva
/// `ImportProgress` frames počas commitu — percentá monotónne, posledné
/// 100 %, `book` sedí na hex id knihy. Klient **bez** capu ten istý
/// frame v okne nedostane (brána capu — stará apka by na neznámy MsgType
/// spadla do reconnect loopu).
#[tokio::test]
async fn wi564_ws_progress_frames_reach_cap_client_and_not_others() {
    let (addr, app, shared) = spawn_server().await;
    let (_author, token) = make_session(&shared, "wi564-e2e");
    let book_id = create_book_as(&app, "wi564-e2e", &token).await;

    // dvaja klienti: jeden s capom priebehu, jeden bez (stará apka)
    let mut with_cap = WsTestClient::connect(addr).await;
    with_cap.hello_with(vec!["sync", "import_progress"]).await;
    let mut without_cap = WsTestClient::connect(addr).await;
    without_cap.hello_with(vec!["sync"]).await;

    // commit malej fixtúry PRODUKČNOU cestou (raw bajty, REST)
    let bytes = std::fs::read(fixtures_dir().join("min_v19.mmb")).unwrap();
    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        &token,
        bytes,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    assert!(resp["ops_total"].as_u64().unwrap_or(0) > 0, "nejaká dávka: {resp}");

    // klient s capom: frames priebehu, monotónne, končia na 100 %
    let mut pcts: Vec<(u8, i64, i64)> = Vec::new();
    let mut last_book = String::new();
    loop {
        let Some(payload) = with_cap.frame_of_type(MsgType::ImportProgress as u8, Duration::from_secs(3)).await else {
            break;
        };
        let ev = wire::decode_import_progress(&payload).expect("platný ImportProgress payload");
        last_book = ev.book.clone();
        pcts.push((ev.pct, ev.processed, ev.total));
        if ev.pct == 100 {
            break;
        }
    }
    assert!(!pcts.is_empty(), "klient s capom musí dostať aspoň jeden priebeh frame");
    assert_eq!(last_book, book_id, "book v payload-e je hex id knihy");
    for w in pcts.windows(2) {
        assert!(w[1].0 >= w[0].0, "percentá cez WS monotónne: {pcts:?}");
    }
    assert_eq!(pcts.last().unwrap().0, 100, "posledný frame je 100 %: {pcts:?}");
    let total = pcts.last().unwrap().2;
    assert!(total > 0, "total v payload-e sedí na plán: {pcts:?}");
    assert_eq!(pcts.last().unwrap().1, total, "posledný processed == total: {pcts:?}");

    // klient bez capu: žiadny ImportProgress frame v okne po commite
    // (fin.op sa neposiela — F18a; priebeh len cap klientom).
    let leaked = without_cap
        .frame_of_type(MsgType::ImportProgress as u8, Duration::from_millis(750))
        .await;
    assert!(
        leaked.is_none(),
        "klient bez capu \"import_progress\" nesmie dostať MsgType 12 (reconnect loop starých klientov)"
    );
}

// =============================================================================
// (2) Timing meranie: big_50k wall time vs AC bound 60 s — #[ignore] (D-60)
// =============================================================================

/// **AC bound karty 564 / MYHSN-94:** import `big_50k.mmb` (50 000
/// transakcií, 9,5 MiB) cez REST `POST /m/finance/books/{b}/import/commit`
/// (raw bajty — presne produkčná cesta, nie knižnica vedľa nej) meria
/// wall time voči **< 60 s**. Hranica je AC bound karty, nie tighter
/// odhad (porovnaj manifest `ci_policy`: plný import big_50k v MR CI
/// trvá ~57 s, schválené riaditeľom #4333).
///
/// **`#[ignore]` — D-60 (rozhodnutie directora 2026-12-11):** časy sú
/// informatívne, záväzná je asymptotika/plán, nie absolútna sekunda na
/// zdieľaných runneroch. Test padol na pipeline 5928 (83 s > 60 s) pri
/// inak zdravom kóde — runner-level šum, nie regresia. Blokovať CI
/// nesmie; meranie sa spúšťa ručne alebo perf jobom:
/// `cargo test -p node --test finance_wi564_import_progress
/// wi564_big_50k -- --ignored --nocapture`.
///
/// Nameraný čas sa tlačí na stdout (vzor WI 200 — číslo je dôkaz, nie
/// len gate); pri ručnom behu s `--nocapture` je čas dostupný v stope.
#[ignore = "D-60: wall-time meranie je informatívne, nie blokujúce CI gate (pipeline 5928 flaky 83 s > 60 s); spúšťa sa ručne/perf jobom"]
#[tokio::test]
async fn wi564_big_50k_commit_under_60s() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_author, token) = make_session(&shared, "wi564-big50k");
    let book_id = create_book_as(&app, "wi564-big50k", &token).await;

    let bytes = std::fs::read(fixtures_dir().join("big_50k.mmb"))
        .unwrap_or_else(|e| panic!("fixtúra big_50k.mmb: {e}"));
    assert!(bytes.starts_with(b"SQLite format 3"), "big_50k.mmb je plain SQLite");

    let start = Instant::now();
    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        &token,
        bytes,
    )
    .await;
    let elapsed = start.elapsed();

    assert_eq!(status, StatusCode::OK, "commit big_50k: {resp}");
    assert!(resp["applied"].as_u64().unwrap_or(0) > 0, "nič sa neaplikovalo: {resp}");
    println!(
        "WI 564: big_50k commit wall time = {:.2} s (ops_total = {})",
        elapsed.as_secs_f64(),
        resp["ops_total"].as_u64().unwrap_or(0)
    );
    assert!(
        elapsed < Duration::from_secs(60),
        "AC bound karty 564: import big_50k cez commit cestu trval {:.1} s — viac ako 60 s",
        elapsed.as_secs_f64()
    );
}