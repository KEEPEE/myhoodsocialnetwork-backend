#![cfg(feature = "module-finance")]
//! **WI 399 — `.mmb` commit odpoveď ukazuje fingerprint, ktorý rozhoduje o markeri.**
//!
//! Do WI 399 vracala `.mmb` commit odpoveď len `file_fingerprint` = blake3
//! **bajtov** uploadu, hoci `op_id` (a teda marker `fin_applied_op`) sa
//! derivuje z `mmex_import::source_fingerprint` = blake3 **kanonického obsahu
//! tabuliek**. Dva `.mmb` s rovnakým obsahom a inými bajtmi tak druhý import
//! preskočili, ale klient videl dva rôzne `file_fingerprint` (D-37, D-127).
//!
//! Rozhodnutie #4994 (A, aditívne) + otázka #6350: odpoveď dostáva
//! **aditívne** pole `content_fingerprint`; `file_fingerprint` ostáva, výpočet
//! sa nemení. Meno nie je `source_fingerprint`, lebo to na drôte už nesie
//! `import/preview` s iným významom (SHA-256 identity DB, doc 1019 §4).
//!
//! Clean-room (D-104, D-134): syntetická `.mmb` stavaná rusqlite podľa doc
//! 1019 §3, kód MMEX som nečítal; `mmex` v názve súboru kvôli stráži CI.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use node::api::SharedStore;
use node::store::Store;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (vzor `finance_wi255_mmex_import_commit.rs`) -------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi399-test-media")),
        node::calls::CallsState::off(shared.clone()),
        &node::cors::HttpConfig::default(),
        std::sync::Arc::new(node::roles::AuthConfig::default()),
        node::modules::ModulesConfig::default(),
        std::sync::Arc::new(node::caps::CreateGate::new(node::caps::ChannelsConfig::default())),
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

/// Volanie s **raw telom** (upload `.mmb`, nie JSON) — presne tá cesta,
/// ktorou reálny klient import posiela.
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
        serde_json::from_slice(&bytes).unwrap_or_else(|e| panic!("nie JSON pre POST {path}: {e}"))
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
        serde_json::from_slice(&bytes).unwrap_or_else(|e| panic!("nie JSON pre {method} {path}: {e}"))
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

// --- syntetická `.mmb` (scaffholding, NIE MMEX fixtura — D-134, WI 216) -----
// Úplne zhodná so scaffholdingom `finance_wi255_mmex_import_commit.rs`
// (1 účet EUR scale 100, 1 kategória, 1 príjemca, 2 transakcie). Názvy
// tabuliek/stĺpcov z opisu formátu doc 1019 §3.

fn tmp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("myhsn-wi399-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dočasný adresár");
    dir
}

#[rustfmt::skip]
fn create_scaffold_schema(conn: &Connection) {
    conn.execute_batch(
        "CREATE TABLE INFOTABLE_V1 (rid INTEGER PRIMARY KEY, key TEXT, value TEXT);
         CREATE TABLE ACCOUNTLIST_V1 (ACCOUNTID INTEGER PRIMARY KEY, ACCOUNTNAME TEXT, ACCOUNTTYPE TEXT, STATUS TEXT, CURRENCYID INTEGER, ACCESSINFO TEXT, INITIALBAL REAL, DELETEDTIME TEXT);
         CREATE TABLE CURRENCYFORMATS_V1 (CURRENCYID INTEGER PRIMARY KEY, CURRENCYNAME TEXT, SCALE INTEGER, CURRENCY_SYMBOL TEXT, CURRENCY_TYPE TEXT);
         CREATE TABLE CHECKINGACCOUNT_V1 (TRANSID INTEGER PRIMARY KEY, ACCOUNTID INTEGER, TOACCOUNTID INTEGER, PAYEEID INTEGER, TRANSCODE TEXT, TRANSAMOUNT REAL, TOTRANSAMOUNT REAL, STATUS TEXT, TRANSACTIONNUMBER TEXT, NOTES TEXT, CATEGID INTEGER, TRANSDATE TEXT, DELETEDTIME TEXT);
         CREATE TABLE PAYEE_V1 (PAYEEID INTEGER PRIMARY KEY, PAYEENAME TEXT, CATEGID INTEGER);
         CREATE TABLE CATEGORY_V1 (CATEGID INTEGER PRIMARY KEY, CATEGNAME TEXT, ACTIVE INTEGER, PARENTID INTEGER);",
    )
    .expect("schéma scaffoldingu (doc 1019 §3)");
}

fn scaffold_mmb_bytes(dir: &Path, tag: &str, page_size: u32) -> Vec<u8> {
    let path = dir.join(format!("{tag}.mmb"));
    {
        let conn = Connection::open(&path).expect("scaffholding DB");
        // Iná veľkosť stránky = iné bajty súboru pri **rovnakom obsahu**
        // tabuliek (jadro WI 399: bajty ≠ obsah).
        conn.execute_batch(&format!("PRAGMA page_size = {page_size};"))
            .expect("page_size");
        create_scaffold_schema(&conn);
        conn.execute(
            "INSERT INTO INFOTABLE_V1 (key, value) VALUES ('DATAVERSION', '19')",
            [],
        )
        .expect("DATAVERSION");
        conn.execute(
            "INSERT INTO CURRENCYFORMATS_V1 (CURRENCYID, CURRENCYNAME, SCALE, CURRENCY_SYMBOL, CURRENCY_TYPE) VALUES (1, 'EUR', 100, 'EUR', 'Fiat')",
            [],
        )
        .expect("mena");
        conn.execute(
            "INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, CURRENCYID, INITIALBAL) VALUES (1, 'Bežný účet', 'Checking', 'Open', 1, 100.00)",
            [],
        )
        .expect("účet");
        conn.execute(
            "INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE, PARENTID) VALUES (1, 'Jedlo', 1, -1)",
            [],
        )
        .expect("kategória");
        conn.execute(
            "INSERT INTO PAYEE_V1 (PAYEEID, PAYEENAME, CATEGID) VALUES (1, 'Pekáreň', 1)",
            [],
        )
        .expect("príjemca");
        conn.execute(
            "INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, CATEGID, TRANSDATE) VALUES (1, 1, -1, 1, 'Deposit', 1500.00, 1500.00, '', 1, '2026-01-06')",
            [],
        )
        .expect("transakcia 1");
        conn.execute(
            "INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, CATEGID, TRANSDATE) VALUES (2, 1, -1, 1, 'Withdrawal', -12.50, -12.50, '', 1, '2026-01-05')",
            [],
        )
        .expect("transakcia 2");
        conn.execute_batch("PRAGMA user_version = 19;").expect("user_version");
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").ok();
    }
    std::fs::read(&path).expect("bajty scaffholdingu")
}

// ---------------------------------------------------------------------------

fn hex64(resp: &Value, key: &str) -> String {
    let v = resp[key]
        .as_str()
        .unwrap_or_else(|| panic!("{key} (blake3 hex) v odpovedi: {resp}"))
        .to_string();
    assert_eq!(v.len(), 64, "{key} je blake3 hex: {v}");
    v
}

/// Jadro karty: rovnaký obsah, iné bajty → druhý commit preskočí všetko a
/// odpoveď to **vysvetlí** zhodným `content_fingerprint` (kým
/// `file_fingerprint` sa líši).
#[tokio::test]
async fn wi399_rovnaky_obsah_ine_bajty_zhodny_content_fingerprint() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi399-obsah").await;
    let dir = tmp_dir("obsah");
    let a = scaffold_mmb_bytes(&dir, "a", 4096);
    let b = scaffold_mmb_bytes(&dir, "b", 8192);
    assert_ne!(a, b, "predpoklad testu: súbory sa bajtovo líšia");

    let url = format!("/m/finance/books/{book_id}/import/commit");
    let (s1, r1) = call_raw(&app, &url, Some(&token), a).await;
    assert_eq!(s1, StatusCode::OK, "prvý commit: {r1}");
    assert!(r1["applied"].as_u64().unwrap() > 0, "prvý commit zapisuje: {r1}");
    let (s2, r2) = call_raw(&app, &url, Some(&token), b).await;
    assert_eq!(s2, StatusCode::OK, "druhý commit: {r2}");

    // marker rozhodol: druhý súbor je ten istý zdroj
    assert_eq!(r2["applied"], 0, "rovnaký obsah sa druhý raz nezapisuje: {r2}");
    assert_eq!(r2["skipped_already_applied"], r2["ops_total"], "všetko preskočené: {r2}");

    // …a odpoveď to vysvetľuje číslom, ktoré o markeri naozaj rozhoduje
    assert_eq!(
        hex64(&r1, "content_fingerprint"),
        hex64(&r2, "content_fingerprint"),
        "content_fingerprint rozhoduje o markeri → musí sa zhodovať"
    );
    assert_ne!(
        hex64(&r1, "file_fingerprint"),
        hex64(&r2, "file_fingerprint"),
        "file_fingerprint ostáva odtlačkom bajtov (aditívne, nič sa nemení)"
    );
}

/// Iný obsah → iný `content_fingerprint` (pole nie je konštanta) a aj bajtovo
/// zhodný súbor dáva zhodné oba odtlačky.
#[tokio::test]
async fn wi399_iny_obsah_iny_content_fingerprint_rovnake_bajty_rovnake_oba() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi399-iny").await;
    let dir = tmp_dir("iny");
    let a = scaffold_mmb_bytes(&dir, "a", 4096);
    let changed = {
        let path = dir.join("c.mmb");
        std::fs::write(&path, &a).unwrap();
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute("UPDATE CHECKINGACCOUNT_V1 SET NOTES = 'iná poznámka' WHERE TRANSID = 1", [])
                .unwrap();
        }
        std::fs::read(&path).unwrap()
    };

    let url = format!("/m/finance/books/{book_id}/import/commit");
    let (_, r1) = call_raw(&app, &url, Some(&token), a.clone()).await;
    let (_, r_same) = call_raw(&app, &url, Some(&token), a).await;
    assert_eq!(hex64(&r1, "content_fingerprint"), hex64(&r_same, "content_fingerprint"));
    assert_eq!(hex64(&r1, "file_fingerprint"), hex64(&r_same, "file_fingerprint"));

    // iný obsah: nový kniha, aby UNIQUE v projekcii nepomiešal výsledok
    let (book2, token2) = create_book_as(&app, &shared, "wi399-iny2").await;
    let (s, r2) = call_raw(
        &app,
        &format!("/m/finance/books/{book2}/import/commit"),
        Some(&token2),
        changed,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "commit zmeneného obsahu: {r2}");
    assert_ne!(
        hex64(&r1, "content_fingerprint"),
        hex64(&r2, "content_fingerprint"),
        "zmena obsahu musí zmeniť content_fingerprint"
    );
}

/// Pole sa nesmie zameniť s `preview.source_fingerprint` (iný výpočet,
/// doc 1019 §4) — preto iné meno. Test pinuje, že ide o dve rôzne hodnoty
/// pre ten istý súbor, aby budúce „zjednotenie mien“ nebolo ticho.
#[tokio::test]
async fn wi399_content_fingerprint_nie_je_preview_source_fingerprint() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi399-preview").await;
    let dir = tmp_dir("preview");
    let bytes = scaffold_mmb_bytes(&dir, "a", 4096);
    let (sp, p) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/preview"),
        Some(&token),
        bytes.clone(),
    )
    .await;
    assert_eq!(sp, StatusCode::OK, "náhľad: {p}");
    let (sc, c) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        bytes,
    )
    .await;
    assert_eq!(sc, StatusCode::OK, "commit: {c}");
    assert!(c.get("source_fingerprint").is_none(), "commit nesmie niesť meno preview poľa: {c}");
    assert_ne!(
        p["preview"]["source_fingerprint"].as_str().expect("preview.source_fingerprint"),
        hex64(&c, "content_fingerprint"),
        "dve rôzne definície, dve rôzne mená"
    );
}
