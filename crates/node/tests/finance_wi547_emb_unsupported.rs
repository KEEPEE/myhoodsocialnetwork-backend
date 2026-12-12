#![cfg(feature = "module-finance")]
//! **WI 547 (F19b rescope):** šifrovaný MMEX `.emb` sa na importnej ceste
//! odmietne **menovanou chybou** `emb_unsupported` — nie pádom, nie
//! brute-force pokusom o dešifrovanie, nič sa nezapíše do DB.
//!
//! Pozadie (WI 356): schéma `.emb`, ktorou MMEX 1.9.4 šifruje, nie je
//! verejne špecifikovaná ani štandardná (deterministické known-plaintext
//! merania vylúčili všetky SMC/SQLCipher konštrukcie; MMEX odmieta aj
//! štandardné SMC súbory). Owner rozhodnutie #6667/#6668: import šifrovaných
//! databáz nie je podporovaný → BE vracia jasnú chybu s kódom
//! `emb_unsupported` + návodom „v MMEX Uložiť ako .mmb"; FE návod zobrazí
//! na karte 548.
//!
//! Čo strážia testy:
//! 1. **preview**: genuine `.emb` fixtura (šifrovaná, bez plain-SQLite magic,
//!    stránkovo zarovnaná) → 400 `emb_unsupported`, správa obsahuje návod,
//!    odpoveď neobsahuje heslo fixtúry;
//! 2. **commit**: to isté meno kódu a **nič sa nezapíše** (počty riadkov
//!    vo všetkých zapísaných tabuľkách sa nezmenia; druhý pokus vráti tú istú
//!    menovitú chybu — žiadny skrytý parciálny stav);
//! 3. **regresia**: plain `.mmb` (min_v19) napreview继续 prechádza (`mmb`).
//!
//! Heslo fixtúry (`ENCRYPTED_EMB_TEST_PASSWORD` v `mmex_fixtures.rs`) sa
//! len kontroluje, že NEuniká do odpovede — nikdy sa nikam neukladá a
//! neukladá sa do žiadneho logu (cesta súbor vôbec neotvára ako databázu).
//!
//! Clean-room D-104: kód MMEX som nečítal; detekcia je čisto observácia z bajtov
//! (magic + stránková zarovnanie), bez akejkoľvek kryptografie.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use node::api::SharedStore;

use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

/// Heslo fixtúry `encrypted.emb` — rovnaká hodnota ako konštanta
/// `ENCRYPTED_EMB_TEST_PASSWORD` v `mmex_fixtures.rs` (jednorazová testovacia
/// hodnota). Duplicitná len preto, že test súbory sú samostatné crates;
/// slúži výhradne na poistku „heslo neuniká do odpovede".
const FIXTURE_PASSWORD: &str = "MyHoodTest356";

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(
            std::env::temp_dir().join("myhsn-wi547-test-media"),
        ),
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
    std::time::UNIX_EPOCH.elapsed().unwrap().as_secs()
}

fn to_hex_local(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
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
    (acc.id, to_hex_local(&token))
}

/// Volanie s **raw telom** (upload súboru, nie JSON) — rovnaký vzor ako
/// `finance_wi251_*` (upload cesty prijímajú bajty, nie JSON obálku).
async fn call_raw(
    app: &axum::Router,
    path: &str,
    token: Option<&str>,
    body: Vec<u8>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header("content-type", "application/octet-stream");
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    let req = builder.body(Body::from(body)).unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 26).await.unwrap();
    let json = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|e| panic!("nie JSON pre POST {path}: {e}"))
    };
    (status, json)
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

async fn create_book_as(app: &axum::Router, shared: &SharedStore, username: &str) -> (String, String) {
    let (_acc, token) = make_session(shared, username, &[&seed_for(username)]);
    let (status, resp) = call(
        app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        Some(json!({"name": format!("Kniha {username}"), "template": "empty"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha: {resp}");
    (
        resp["book"]["book_id"].as_str().unwrap().to_string(),
        token,
    )
}

/// Počty riadkov vo **VŠETKÝCH** zapísaných tabuľkách — rovnaký dôkaz
/// „nič sa nezapísalo" ako `finance_wi255_*`.
fn table_counts(shared: &SharedStore) -> (i64, i64, i64, i64, i64, i64) {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let q = |sql: &str| -> i64 {
        s.read_conn()
            .query_row(sql, [], |row| row.get::<_, i64>(0))
            .expect("počet riadkov")
    };
    (
        q("SELECT COUNT(*) FROM fin_account"),
        q("SELECT COUNT(*) FROM fin_category"),
        q("SELECT COUNT(*) FROM fin_payee"),
        q("SELECT COUNT(*) FROM fin_transaction"),
        q("SELECT COUNT(*) FROM fin_applied_op"),
        q("SELECT COUNT(*) FROM records"),
    )
}

fn fixture_bytes(name: &str) -> Vec<u8> {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/mmex/");
    std::fs::read(format!("{path}{name}")).unwrap_or_else(|e| panic!("fixtura {name}: {e}"))
}

// ---------------------------------------------------------------------------
// (1) preview: šifrovaný .emb → menovitá chyba emb_unsupported + návod
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi547_preview_emb_vracia_menovitu_chybu_emb_unsupported() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi547-emb-prev").await;

    let before = table_counts(&shared);
    let bytes = fixture_bytes("encrypted.emb");
    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/preview"),
        Some(&token),
        bytes,
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST, "šifrovaný .emb nesmie prejsť: {resp}");
    assert_eq!(resp["code"], json!("emb_unsupported"), "menovaný kód: {resp}");
    let msg = resp["error"].as_str().unwrap_or_default();
    assert!(
        msg.contains("Save Database As") && msg.contains(".mmb"),
        "správa nesie návod pre FE (karta 548): {msg}"
    );
    assert!(
        !resp.to_string().contains(FIXTURE_PASSWORD),
        "odpoveď nesmie obsahovať heslo fixtúry: {resp}"
    );
    assert_eq!(table_counts(&shared), before, "preview nič nezapíše: {resp}");
}

// ---------------------------------------------------------------------------
// (2) commit: to isté meno kódu, nič sa nezapíše, druhý pokus je rovnaký
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi547_commit_emb_vracia_emb_unsupported_nic_nezapise() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi547-emb-commit").await;

    let before = table_counts(&shared);
    let bytes = fixture_bytes("encrypted.emb");
    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        bytes.clone(),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST, "šifrovaný .emb nesmie prejsť: {resp}");
    assert_eq!(resp["code"], json!("emb_unsupported"), "menovaný kód: {resp}");
    assert!(
        !resp.to_string().contains(FIXTURE_PASSWORD),
        "odpoveď nesmie obsahovať heslo fixtúry: {resp}"
    );
    assert_eq!(table_counts(&shared), before, "chybová cesta nič nezapíše: {resp}");

    // Druhý pokus: rovnaká menovitá chyba — žiadny skrytý parciálny stav,
    // ktorý by sa pri opakovaní zmenil na iný kód alebo 500.
    let (status2, resp2) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        bytes,
    )
    .await;
    assert_eq!(status2, StatusCode::BAD_REQUEST, "druhý pokus: {resp2}");
    assert_eq!(resp2["code"], json!("emb_unsupported"), "druhý pokus: {resp2}");
    assert_eq!(table_counts(&shared), before, "ani druhý pokus nezapíše: {resp2}");
}

// ---------------------------------------------------------------------------
// (3) regresia: plain .mmb na oboch cestách prechádza ako doteraz
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi547_mmb_regressia_nahled_aj_commit_prechadzaju() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi547-mmb-reg").await;

    let bytes = fixture_bytes("min_v19.mmb");
    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/preview"),
        Some(&token),
        bytes.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "plain .mmb regresia (preview): {resp}");
    assert_eq!(resp["detected_format"], json!("mmb"), "detekcia .mmb: {resp}");

    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        bytes,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "plain .mmb regresia (commit): {resp}");
    let after = table_counts(&shared);
    assert!(
        after.3 > 0,
        "commit .mmb niečo zapísal (transakcie): {after:?}"
    );
}

