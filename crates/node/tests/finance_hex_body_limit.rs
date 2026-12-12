#![cfg(feature = "module-finance")]
//! **WI 95 (MYHSN-91, D-61 (a) upravený):** per-route strop tela pre
//! `POST /m/finance/books/restore` s `archive_hex`.
//!
//! Vety, ktoré tento súbor dokazuje (nie komentár, ale test):
//! 1. hex tesne **pod** stropom `RESTORE_BODY_LIMIT_BYTES` — limitná
//!    vrstva telo prepustí a **handler sa spustí**: garbage z platných
//!    hex znakov (zlá magic) dostane 400 `invalid_archive` **z handlera**,
//!    nie 413 z vrstvy;
//! 2. hex **nad** stropom → **413 v našej obálke**:
//!    `{"code":"payload_too_large","limit_bytes":RESTORE_BODY_LIMIT_BYTES}`.
//!    Pôvodná verzia (MR `!42`) strážovala absenciu kódu, lebo main vtedy
//!    vracia len plain-text rejection axumu; sledovaný sľub („po mergni
//!    `!39` a follow-upe pre vrstvu sa stráž sprísní na aserciu kódu“)
//!    splnil WI 95 b3 — vrstva `payload_too_large_envelope` je na celom
//!    routeri a restore routa je na `route_body_limit`, takže obálka
//!    hlási **per-route** strop, nie globálny 2 MiB.;
//! 3. globálny limit **iných** routy zostáva nezmenený: 3 MiB telo na
//!    `POST /login` → stále 413 (axum default 2 MiB), zatiaľ čo rovnako
//!    veľké telo na restore 413 **nie je** — per-route strop je nad ním.
//!    Test chytá aj opačnú mutáciu (globálne zvýšenie limitu);
//! 4. strop hex cesty je viazaný na **konštanty modulu**, nie na magické
//!    čísla v teste.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance_backup::{
    HEX_BODY_RESERVE_BYTES, MAX_HEX_ARCHIVE_BYTES, RESTORE_BODY_LIMIT_BYTES,
};
use node::store::Store;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (vzor finance_backup_f18p.rs) ---------------------------------

fn temp_store(tag: &str) -> (SharedStore, PathBuf) {
    let dir = std::env::temp_dir().join(format!("myhsn-wi95-{}-{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let shared: SharedStore = Arc::new(Mutex::new(Store::open(&dir.join("myhsn.db")).unwrap()));
    (shared, dir)
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi95-test-media")),
        node::calls::CallsState::off(shared.clone()),
        &node::cors::HttpConfig::default(),
        std::sync::Arc::new(node::roles::AuthConfig::default()),
        node::modules::ModulesConfig::default(),
        std::sync::Arc::new(node::caps::CreateGate::new(
            node::caps::ChannelsConfig::default(),
        )),
    )
}

/// Fiktívny PHC retestec — session token vytvárame priamo v úložni
/// (vzor `finance_backup_f18p.rs`), Argon2 hesiel netreba platiť.
const DUMMY_PHC: &str = "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHRzYWx0c2ExMg$c2lnbmlnLXNpZ25pZ2wtc2lnbmlnbC1zaWduaWdsLXNpZ25pZ2w";

fn now() -> u64 {
    std::time::UNIX_EPOCH
        .elapsed()
        .expect("system clock")
        .as_secs()
}

fn make_session(shared: &SharedStore, username: &str) -> ([u8; 32], String) {
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let acc = s.create_account(username, DUMMY_PHC, now()).unwrap();
    let seed = *blake3::hash(username.as_bytes()).as_bytes();
    s.attest_device_key(
        &acc.id,
        &DevicePublicKey::from_seed(&seed),
        "zariadenie-0",
        now(),
    )
    .unwrap();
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

/// Surový REST volanie: vracia status + **bajty** tela — testy samy
/// rozhodujú, či telo parsovanie je (413 je od WI 95 b3 coded JSON,
/// iné odpovede môžu byť plain-text).
async fn call_raw(
    app: &axum::Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Vec<u8>) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    let req = match body {
        Some(v) => builder
            .header("content-type", "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 32 * 1024 * 1024)
        .await
        .unwrap()
        .to_vec();
    (status, bytes)
}

/// JSON telo s hex reťazcom danej dĺžky; vracia (telo, skutočná dĺžka
/// serializovaného teľa) — testy počítajú prah z konštánt, nie z odhadu.
fn hex_body(hex_len: usize) -> (Value, usize) {
    let hex = "ab".repeat(hex_len.div_ceil(2)); // platné hex znaky, garbage obsah
    let body = json!({"archive_hex": hex, "name": "x"});
    let body_len = body.to_string().len();
    (body, body_len)
}

// --- testy -----------------------------------------------------------------

/// **Veta 4:** strop hex cesty je konštanta modulu a jej vzťah k 8 MiB
/// archívu je deklarovaný, nie magické číslo v teste.
#[test]
fn wi95_hex_cap_is_constant_not_magic() {
    // D-61 (a) upravený: hex archív do 8 MiB; hex zdvojnásobí objem,
    // telo = 2×8 MiB + rezerva na JSON obal.
    assert_eq!(
        MAX_HEX_ARCHIVE_BYTES,
        8 * 1024 * 1024,
        "strop hex archívu podľa D-61: 8 MiB"
    );
    assert_eq!(
        RESTORE_BODY_LIMIT_BYTES,
        2 * MAX_HEX_ARCHIVE_BYTES + HEX_BODY_RESERVE_BYTES,
        "strop tela = 2× hex strop + rezerva (viazané na konštanty)"
    );
    // rezerva nad 2×8 MiB musí existovať (JSON obal) — stráž už pri
    // kompilácii, nie za beha
    const _: () = assert!(HEX_BODY_RESERVE_BYTES > 0, "rezerva musí byť kladná");
}

/// **Veta 1:** hex tesne **pod** stropom — limitná vrstva prepustí a
/// handler sa **skutočne spustí**. Dôkaz: garbage z platných hex znakov
/// má zlá magic → 400 `invalid_archive` **z handlera**; keby strop
/// nefungoval per-route, dostali by sme 413 od axum defaultu (2 MiB).
#[tokio::test]
async fn wi95_hex_just_under_limit_reaches_handler() {
    let (shared, _dir) = temp_store("under");
    let app = router_with(shared.clone());
    let (_acct, token) = make_session(&shared, "wi95-under");

    // 4 KiB pod stropom: tesne, ale s rezervou pre presnosť merania
    let (body, body_len) = hex_body(RESTORE_BODY_LIMIT_BYTES - 4096);
    assert!(
        body_len <= RESTORE_BODY_LIMIT_BYTES,
        "telo {body_len} B musí byť pod stropom {RESTORE_BODY_LIMIT_BYTES} B"
    );

    let (status, bytes) = call_raw(
        &app,
        Method::POST,
        "/m/finance/books/restore",
        Some(&token),
        Some(body),
    )
    .await;
    let text = String::from_utf8_lossy(&bytes).to_string();
    let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "~16 MiB hex má prejsť per-route stropom až k handlerovi \
         (400 invalid_archive), nie 413 od vrstvy: {text}"
    );
    assert_eq!(
        v["code"].as_str().unwrap_or(""),
        "invalid_archive",
        "chyba musí pochádzať z handlera (formát archívu), nie z vrstvy: {text}"
    );
}

/// **Veta 2:** hex **nad** stropom → 413 **v našej obálke** s kódom
/// `payload_too_large` a `limit_bytes` = **strop tejto routy**
/// (`RESTORE_BODY_LIMIT_BYTES`, ~16,5 MiB) — nie globálny 2 MiB.
/// Pôvodná stráž (MR `!42`) asertovala absenciu kódu, lebo vtedy bola
/// 413 z limitnej vrstvy plain-text; sprísnenie je sľúbený follow-up
/// WI 95 b3 (vrstva na celom routeri + `route_body_limit` na restore).
#[tokio::test]
async fn wi95_hex_over_limit_is_413() {
    let (shared, _dir) = temp_store("over");
    let app = router_with(shared.clone());
    let (_acct, token) = make_session(&shared, "wi95-over");

    let (body, body_len) = hex_body(RESTORE_BODY_LIMIT_BYTES + 4096);
    assert!(
        body_len > RESTORE_BODY_LIMIT_BYTES,
        "telo {body_len} B musí presiahnuť strop {RESTORE_BODY_LIMIT_BYTES} B"
    );

    let (status, bytes) = call_raw(
        &app,
        Method::POST,
        "/m/finance/books/restore",
        Some(&token),
        Some(body),
    )
    .await;
    let text = String::from_utf8_lossy(&bytes).to_string();
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "nad stropom: {text}");
    // **WI 95 b3:** sprísnená stráž — 413 z limitnej vrstvy je coded a
    // obálka hlási strop TEKTO routy, nie globálne číslo.
    let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    assert_eq!(
        v["code"].as_str().unwrap_or(""),
        "payload_too_large",
        "413 nad stropom musí byť v obálke s kódom payload_too_large: {text}"
    );
    assert_eq!(
        v["limit_bytes"].as_u64(),
        Some(RESTORE_BODY_LIMIT_BYTES as u64),
        "obálka musí hlásiť per-route strop {RESTORE_BODY_LIMIT_BYTES} B, \
         nie globálny — restore routa je na route_body_limit: {text}"
    );
}

/// **Veta 3:** globálny limit iných routy **nezmenený**. 3 MiB telo na
/// `POST /login` → stále 413 (globálny strop je axum default 2 MiB,
/// tento MR ho nesmie dvihnúť); tá istá veľkosť teľa na restore 413
/// **nie je** — per-route strop je nad ňou. Obe hrany dokazujú, že
/// zmenu má len restore routa.
#[tokio::test]
async fn wi95_global_limit_on_other_routes_unchanged() {
    let (shared, _dir) = temp_store("global");
    let app = router_with(shared.clone());
    let (_acct, token) = make_session(&shared, "wi95-global");

    // 3 MiB filler v tele bežnej REST routy (login): nad globálnym
    // stropom → 413 od vrstvy, handler sa vôbec nevolá.
    let filler = "z".repeat(3 * 1024 * 1024);
    let (status, _) = call_raw(
        &app,
        Method::POST,
        "/login",
        None,
        Some(json!({"username": filler, "password": "x"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "globálny limit na /login musí ostať 413 (axum default 2 MiB)"
    );

    // Rovnaký rádovo veľkosť (3 MB hex = ~3 MB telo) na restore už 413
    // NIE: per-route strop je 16 MiB + rezerva, telo ide až k handlerovi.
    let (body, body_len) = hex_body(3 * 1024 * 1024);
    assert!(
        body_len > 2 * 1024 * 1024 && body_len < RESTORE_BODY_LIMIT_BYTES,
        "3 MiB musí byť nad globálnym a pod per-route stropom: {body_len}"
    );
    let (status, bytes) = call_raw(
        &app,
        Method::POST,
        "/m/finance/books/restore",
        Some(&token),
        Some(body),
    )
    .await;
    let text = String::from_utf8_lossy(&bytes).to_string();
    assert_ne!(
        status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "restore s 3 MiB telom nesmie dostať 413 — per-route strop je nad globálnym: {text}"
    );
}
