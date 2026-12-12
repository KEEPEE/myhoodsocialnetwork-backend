#![cfg(feature = "module-finance")]
//! **WI 389 MR1 — per-knihové kurzy z MMEX (rozhodnutie director-a #6783).**
//!
//! Testy držia šesť pevných bodov director-a (#6783), ktoré prepisujú
//! scoping report M1 (#6733):
//!
//! | test | pevný bod | tvrdenie |
//! |------|-----------|----------|
//! | T1 | 1, 3 | commit fixtúry `full_v19.mmb` zapíše 8 riadkov `fin_book_rate_history` s presným párom/dátumom/kurzom/zdrojom |
//! | T2 | 1 | druhý commit tej istej fixtúry je idempotentný (0 nových riadkov, kurzy ostávajú) |
//! | T3 | 1 | undo dávky maže kurzy (0 riadkov), súčet sa vráti na predimportný snapshot, re-import ich obnoví |
//! | T4 | 5 | `rate` je kanonický desatinný TEXT — strict round-trip `rate_from_text`/`rate_to_text` bez straty (D-35) |
//! | T5 | 3 | **smer páru + 100×**: syntetická fixtura base USD s EUR riadkom (1 EUR = 1.2345 USD), kniha base USD → pár `EUR/USD`, kurz `1.2345` (zámený smer by bol `USD/EUR` ≈ 0.81) |
//! | T6 | 4, 6 | chýbajúci mostný kurz = hlasná chyba `book_rate_bridge_missing`, rollback (0 riadkov) — nikdy tichá 1.0 |
//! | T7 | 6 | base súboru ≠ base knihy → prepočet cez most (nie prenos): CZK/EUR = 0.0364 ÷ 1.10, self-pair riadok base knihy hlásený v `not_imported` |
//! | T8 | 2 | `fin_book_rate_history` je v `PURGE_SQL` aj `COUNT_SQL` (brána WI 295) |
//! | T9 | 2 | rebuild projekcie (verzia 21) == živý súčet a obnoví kurzy z logu |
//! | T10 | — | rebrík 1..=31 súvislý, `FIN_SCHEMA_VERSION`==31, `FIN_PROJECTION_VERSION`==21, `OP_TYPES`==66 s `rule_delete` (WI 569 posun 30→31 a 63→66) |
//! | T11 | — | commit report `per_table.fin_book_rate_history` == 8 |
//!
//! Neočakávaná zhoda = test padá; žiadne „pravdepodobne".

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use finance_dom::{rate_from_text, rate_to_text};
use myhsn_core::identity::DevicePublicKey;
use node::api::SharedStore;
use node::store::Store;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- lešenie (zhodné s WI 300 / WI 255) -------------------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi389-rates-media")),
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

/// Kniha s explicitnou base menou (`settings.currency`). `create_book_as`
/// bez `settings` dáva EUR; T5/T7 potrebujú USD base.
async fn create_book_with_currency_as(
    app: &axum::Router,
    shared: &SharedStore,
    username: &str,
    currency: &str,
) -> (String, String) {
    let (_acc, token) = make_session(shared, username, &[&seed_for(username)]);
    let (status, resp) = call(
        app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        Some(json!({
            "name": format!("Kniha {username}"),
            "template": "empty",
            "settings": {"currency": currency},
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha {currency}: {resp}");
    (
        resp["book"]["book_id"].as_str().unwrap().to_string(),
        token,
    )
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

fn tmp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("myhsn-wi389-rates-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dočasný adresár");
    dir
}

fn fixture_bytes(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/mmex")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("fixtúra {path:?}: {e}"))
}

/// `full_v19.mmb` bez účtu `Shares` — write-cesta typ `Shares` odmieta
/// menovitým kódom `account_type_shares_unsupported` (WI 247), a jediná
/// fixtura s riadkami `CURRENCYHISTORY_V1` je práve `full_v19.mmb`. Odobranie
/// účtu je identické s `wi255` (účet nemá transakcie, štítková časť sa nemení).
fn full_v19_no_shares_bytes(dir: &Path) -> Vec<u8> {
    let path = dir.join("full_v19-no-shares.mmb");
    std::fs::write(&path, fixture_bytes("full_v19.mmb")).expect("kópia fixtúry");
    {
        let conn = Connection::open(&path).expect("kópia full_v19");
        let n = conn
            .execute("DELETE FROM ACCOUNTLIST_V1 WHERE ACCOUNTTYPE = 'Shares'", [])
            .expect("vyňatie Shares účtu");
        assert_eq!(n, 1, "vo fixtúre je práve jeden účet typu 'Shares'");
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").ok();
    }
    std::fs::read(&path).expect("bajty kópie")
}

// --- syntetická `.mmb` s CURRENCYHISTORY (T5/T6/T7) --------------------------

#[rustfmt::skip]
fn create_rate_scaffold_schema(conn: &Connection) {
    conn.execute_batch(
        "CREATE TABLE INFOTABLE_V1 (rid INTEGER PRIMARY KEY, key TEXT, value TEXT);
         CREATE TABLE ACCOUNTLIST_V1 (ACCOUNTID INTEGER PRIMARY KEY, ACCOUNTNAME TEXT, ACCOUNTTYPE TEXT, STATUS TEXT, CURRENCYID INTEGER, ACCESSINFO TEXT, INITIALBAL REAL, DELETEDTIME TEXT);
         CREATE TABLE CURRENCYFORMATS_V1 (CURRENCYID INTEGER PRIMARY KEY, CURRENCYNAME TEXT, SCALE INTEGER, CURRENCY_SYMBOL TEXT, CURRENCY_TYPE TEXT);
         CREATE TABLE CHECKINGACCOUNT_V1 (TRANSID INTEGER PRIMARY KEY, ACCOUNTID INTEGER, TOACCOUNTID INTEGER, PAYEEID INTEGER, TRANSCODE TEXT, TRANSAMOUNT REAL, TOTRANSAMOUNT REAL, STATUS TEXT, TRANSACTIONNUMBER TEXT, NOTES TEXT, CATEGID INTEGER, TRANSDATE TEXT, DELETEDTIME TEXT);
         CREATE TABLE PAYEE_V1 (PAYEEID INTEGER PRIMARY KEY, PAYEENAME TEXT, CATEGID INTEGER);
         CREATE TABLE CATEGORY_V1 (CATEGID INTEGER PRIMARY KEY, CATEGNAME TEXT, ACTIVE INTEGER, PARENTID INTEGER);
         CREATE TABLE CURRENCYHISTORY_V1 (CURRHISTID INTEGER PRIMARY KEY, CURRENCYID INTEGER NOT NULL, CURRDATE TEXT NOT NULL, CURRVALUE NUMERIC NOT NULL, CURRUPDTYPE INTEGER, UNIQUE(CURRENCYID, CURRDATE));",
    )
    .expect("schéma scaffholdingu + CURRENCYHISTORY (doc 1019 §3)");
}

/// Mená meny v `CURRENCYFORMATS_V1` sú ISO kódy (scaffholding, nie MMEX
/// export — WI 369 číta ISO z `CURRENCY_SYMBOL`, sem stačí názov).
fn rate_scaffold_mmb_bytes(
    dir: &Path,
    tag: &str,
    base_id: i64,
    rates: &[(i64, &str, f64)],
) -> Vec<u8> {
    let path = dir.join(format!("{tag}.mmb"));
    {
        let conn = Connection::open(&path).expect("scaffholding DB");
        create_rate_scaffold_schema(&conn);
        // meny: USD=1, EUR=2, CZK=3 (SCALE 100 = mierka 2)
        conn.execute(
            "INSERT INTO CURRENCYFORMATS_V1 (CURRENCYID, CURRENCYNAME, SCALE, CURRENCY_SYMBOL, CURRENCY_TYPE) VALUES
             (1, 'USD', 100, 'USD', 'Fiat'),
             (2, 'EUR', 100, 'EUR', 'Fiat'),
             (3, 'CZK', 100, 'CZK', 'Fiat')",
            [],
        )
        .expect("meny");
        conn.execute(
            "INSERT INTO INFOTABLE_V1 (key, value) VALUES ('DATAVERSION', '19')",
            [],
        )
        .expect("DATAVERSION");
        conn.execute(
            "INSERT INTO INFOTABLE_V1 (key, value) VALUES ('BASECURRENCYID', ?1)",
            rusqlite::params![base_id.to_string()],
        )
        .expect("BASECURRENCYID");
        conn.execute(
            "INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, CURRENCYID, INITIALBAL) VALUES (1, 'Bežný účet', 'Checking', 'Open', ?1, 100.00)",
            rusqlite::params![base_id],
        )
        .expect("účet");
        for (i, (cur_id, date, value)) in rates.iter().enumerate() {
            conn.execute(
                "INSERT INTO CURRENCYHISTORY_V1 (CURRHISTID, CURRENCYID, CURRDATE, CURRVALUE, CURRUPDTYPE) VALUES (?1, ?2, ?3, ?4, 2)",
                rusqlite::params![(i + 1) as i64, cur_id, date, *value],
            )
            .expect("riadok kurzu");
        }
        conn.execute_batch("PRAGMA user_version = 19;").expect("user_version");
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").ok();
    }
    std::fs::read(&path).expect("bajty scaffholdingu")
}

// --- čítacie pomôcky ---------------------------------------------------------

/// Riadky `fin_book_rate_history` pre knihu: (pair, date, rate, source).
fn rate_rows(shared: &SharedStore, book_id: &str) -> Vec<(String, String, String, String)> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let mut stmt = s
        .read_conn()
        .prepare(
            "SELECT pair, date, rate, source FROM fin_book_rate_history \
             WHERE book_id = ?1 ORDER BY pair, date, source",
        )
        .unwrap();
    stmt.query_map(rusqlite::params![book_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))
    })
    .unwrap()
    .collect::<Result<Vec<_>, _>>()
    .unwrap()
}

fn rate_count(shared: &SharedStore, book_id: &str) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(
            "SELECT COUNT(*) FROM fin_book_rate_history WHERE book_id = ?1",
            rusqlite::params![book_id],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
}

fn checksum(shared: &SharedStore, book_id: &str) -> String {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    node::modules::finance::book_checksum(s.read_conn(), book_id).unwrap()
}

async fn import_commit_raw(app: &axum::Router, book_id: &str, token: &str, bytes: Vec<u8>) -> (StatusCode, Value) {
    call_raw(
        app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(token),
        bytes,
    )
    .await
}

async fn undo(app: &axum::Router, book_id: &str, token: &str, batch: &str) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/import/undo"),
        Some(token),
        Some(json!({"batch_id": batch})),
    )
    .await
}

// --- T1 ----------------------------------------------------------------------

/// **Bod 1 + 3:** commit `full_v19.mmb` (base EUR, kniha base EUR) zapíše
/// presne 8 riadkov — 3× USD/EUR, 3× CZK/EUR, 2× BTC/EUR s hodnotami, ktoré
/// MMEX niesol (`CURRVALUE` = 1 jednotka meny v base mene; smer `KURZ/base`).
#[tokio::test]
async fn wi389_t1_commit_zapise_kurzy_full_v19() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi389-t1").await;
    let dir = tmp_dir("t1");
    let bytes = full_v19_no_shares_bytes(&dir);

    let (status, resp) = import_commit_raw(&app, &book_id, &token, bytes).await;
    assert_eq!(status, StatusCode::OK, "commit full_v19: {resp}");
    assert_eq!(
        resp["per_table"]["fin_book_rate_history"], 8,
        "8 kurzových riadkov v reportoch: {resp}"
    );

    let rows = rate_rows(&shared, &book_id);
    let expected: Vec<(&str, &str, &str, &str)> = vec![
        // BTC/EUR (ID 153): 2025-01-01=90000, 2025-12-31=80000
        ("BTC/EUR", "2025-01-01", "90000", "mmex"),
        ("BTC/EUR", "2025-12-31", "80000", "mmex"),
        // CZK/EUR (ID 44): 0.0397 / 0.0404 / 0.041
        ("CZK/EUR", "2025-01-01", "0.0397", "mmex"),
        ("CZK/EUR", "2025-06-30", "0.0404", "mmex"),
        ("CZK/EUR", "2025-12-31", "0.041", "mmex"),
        // USD/EUR (ID 1): 0.96 / 0.88 / 0.85
        ("USD/EUR", "2025-01-01", "0.96", "mmex"),
        ("USD/EUR", "2025-06-30", "0.88", "mmex"),
        ("USD/EUR", "2025-12-31", "0.85", "mmex"),
    ];
    assert_eq!(rows.len(), 8, "očakávaných 8 riadkov, je: {rows:?}");
    for (exp, got) in expected.iter().zip(rows.iter()) {
        assert_eq!(
            (exp.0, exp.1, exp.2, exp.3),
            (got.0.as_str(), got.1.as_str(), got.2.as_str(), got.3.as_str()),
            "riadok sa nezhoduje (očakávané {exp:?}, namerané {got:?})"
        );
    }
}

// --- T2 ----------------------------------------------------------------------

/// **Bod 1:** druhý commit tej istej fixtúry je idempotentný — kurzy sa
/// nepíšu dvakrát (PK `(book_id, pair, date, source)` + marker
/// `fin_applied_op`), riadkov ostáva 8.
#[tokio::test]
async fn wi389_t2_druhy_commit_idempotentny() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi389-t2").await;
    let dir = tmp_dir("t2");
    let bytes = full_v19_no_shares_bytes(&dir);

    let (s1, r1) = import_commit_raw(&app, &book_id, &token, bytes.clone()).await;
    assert_eq!(s1, StatusCode::OK, "prvý commit: {r1}");
    assert_eq!(rate_count(&shared, &book_id), 8, "po prvom commit-e 8 riadkov");

    let (s2, r2) = import_commit_raw(&app, &book_id, &token, bytes).await;
    assert_eq!(s2, StatusCode::OK, "druhý commit: {r2}");
    assert_eq!(
        r2["skipped_already_applied"], r2["ops_total"],
        "druhý commit preskočí všetko (vrátane kurzov): {r2}"
    );
    assert_eq!(rate_count(&shared, &book_id), 8, "kurzy ostávajú 8 (žiadne duplicitné)");
}

// --- T3 ----------------------------------------------------------------------

/// **Bod 1:** undo dávky maže aj kurzy (sú v `UNDO_TARGET_TYPES`), súčet sa
/// vráti na predimportný snapshot a re-import ich obnoví (undo je reverzibilné).
#[tokio::test]
async fn wi389_t3_undo_odstrani_kurzy_a_reimport_obnovi() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi389-t3").await;
    let dir = tmp_dir("t3");
    let bytes = full_v19_no_shares_bytes(&dir);

    let c0 = checksum(&shared, &book_id);
    let (status, resp) = import_commit_raw(&app, &book_id, &token, bytes).await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    let batch = resp["batch"].as_str().unwrap().to_string();
    assert_eq!(rate_count(&shared, &book_id), 8, "po commit-e 8 riadkov");

    let (status, resp) = undo(&app, &book_id, &token, &batch).await;
    assert_eq!(status, StatusCode::OK, "undo: {resp}");
    assert_eq!(rate_count(&shared, &book_id), 0, "undo zmazal všetky kurzy");
    assert_eq!(
        checksum(&shared, &book_id),
        c0,
        "súčet sa vrátil na predimportný snapshot"
    );

    // re-import po undo obnoví kurzy (marker kompenzovanej operácie je preč)
    let dir2 = tmp_dir("t3-reimport");
    let bytes2 = full_v19_no_shares_bytes(&dir2);
    let (status, resp) = import_commit_raw(&app, &book_id, &token, bytes2).await;
    assert_eq!(status, StatusCode::OK, "re-import: {resp}");
    assert_eq!(rate_count(&shared, &book_id), 8, "re-import obnovil 8 riadkov");
}

// --- T4 ----------------------------------------------------------------------

/// **Bod 5 (D-35):** `rate` je kanonický desatinný TEXT — strict round-trip
/// `rate_from_text` → `rate_to_text` je bez straty pre každú hodnotu z
/// fixtúry (vrátane BTC 90000/80000 a desatinných 0.0397/0.041).
#[tokio::test]
async fn wi389_t4_real_text_kanonicky_round_trip() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi389-t4").await;
    let dir = tmp_dir("t4");
    let bytes = full_v19_no_shares_bytes(&dir);
    let (status, resp) = import_commit_raw(&app, &book_id, &token, bytes).await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");

    let rows = rate_rows(&shared, &book_id);
    assert_eq!(rows.len(), 8);
    for (_, _, rate, _) in &rows {
        let parsed = rate_from_text(rate)
            .unwrap_or_else(|e| panic!("uložený kurz {rate:?} nie je kanonický ({e})"));
        let reemitted = rate_to_text(parsed);
        assert_eq!(
            &reemitted, rate,
            "round-trip TEXT nie je identický ({rate:?} → {reemitted:?})"
        );
    }
    // explicitne hraničné hodnoty fixtúry
    let rates: Vec<&str> = rows.iter().map(|r| r.2.as_str()).collect();
    for want in ["0.96", "0.88", "0.85", "0.0397", "0.0404", "0.041", "90000", "80000"] {
        assert!(rates.contains(&want), "hodnota {want} musí byť uložená presne: {rates:?}");
    }
}

// --- T5 ----------------------------------------------------------------------

/// **Bod 3 (smer páru + 100× kontrola):** syntetická fixtura base **USD** s
/// jedným EUR riadkom (`1 EUR = 1.2345 USD`), kniha base **USD** → uložený
/// pár je `EUR/USD` s kurzom `1.2345`. Zámený smer by uložil `USD/EUR` s
/// kurzom ≈ 0.81004 (1/1.2345) — test by padol na páre aj na kurze (lichý
/// násobok 100× sa prejaví ako prevrátená hodnota).
#[tokio::test]
async fn wi389_t5_smer_para_base_usd() {
    let shared = store();
    let app = router_with(shared.clone());
    // kniha base USD (fixtura tiež base USD → priama cesta)
    let (book_id, token) = create_book_with_currency_as(&app, &shared, "wi389-t5", "USD").await;
    let dir = tmp_dir("t5");
    // 1 EUR = 1.2345 USD (CURRENCYID 2 = EUR)
    let bytes = rate_scaffold_mmb_bytes(&dir, "t5", 1 /* USD base */, &[(2, "2025-03-01", 1.2345)]);
    let (status, resp) = import_commit_raw(&app, &book_id, &token, bytes).await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");

    let rows = rate_rows(&shared, &book_id);
    assert_eq!(rows.len(), 1, "jeden riadok kurzu: {rows:?}");
    let (pair, date, rate, source) = &rows[0];
    assert_eq!(pair, "EUR/USD", "smer je KURZ/base (1 EUR = 1.2345 USD), nie obrátený");
    assert_eq!(date, "2025-03-01");
    assert_eq!(rate, "1.2345", "kurz je počet base jednotiek na 1 jednotku kurzu");
    assert_eq!(source, "mmex");
    // 100× kontrola: zámený smer by dal USD/EUR ≈ 0.81004...
    assert_ne!(pair, "USD/EUR", "zámený smer páru by bol USD/EUR");
    assert_ne!(rate, "0.81004", "prevrátená hodnota (1/1.2345) by znamenala zámenu smeru");
}

// --- T6 ----------------------------------------------------------------------

/// **Bod 4 + 6:** base súboru (USD) ≠ base knihy (EUR) a v súbore chýba
/// mostný kurz EUR → import zlyhá hlasno kódom `book_rate_bridge_missing` a
/// nic nezapíše (rollback). Nikdy tichá 1.0.
#[tokio::test]
async fn wi389_t6_chybajuci_most_hlasna_chyba() {
    let shared = store();
    let app = router_with(shared.clone());
    // kniha base EUR
    let (book_id, token) = create_book_as(&app, &shared, "wi389-t6").await;
    let dir = tmp_dir("t6");
    // fixtura base USD, len CZK riadok (EUR most chýba)
    let bytes = rate_scaffold_mmb_bytes(&dir, "t6", 1 /* USD base */, &[(3, "2025-03-01", 0.0364)]);
    let (status, resp) = import_commit_raw(&app, &book_id, &token, bytes).await;
    assert_ne!(status, StatusCode::OK, "import musí zlyhať hlasno: {resp}");
    let code = resp["code"].as_str().unwrap_or("");
    let detail = resp["error"].as_str().unwrap_or("");
    assert!(
        code == "book_rate_bridge_missing" || detail.contains("book_rate_bridge_missing"),
        "očakávaný kód book_rate_bridge_missing, je: {resp}"
    );
    assert_eq!(rate_count(&shared, &book_id), 0, "rollback — žiadny kurz nebol zapísaný");
}

// --- T7 ----------------------------------------------------------------------

/// **Bod 6 (prepočet cez most):** base súboru (USD) ≠ base knihy (EUR);
/// fixtura nesie EUR most (`1 EUR = 1.10 USD`) aj CZK (`1 CZK = 0.0364 USD`)
/// → CZK/EUR sa prepočíta na 0.0364 ÷ 1.10 (nie prenesie 0.0364). EUR
/// self-pair riadok sa preskočí a je hlásený v `not_imported`.
#[tokio::test]
async fn wi389_t7_prepocet_cez_most() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi389-t7").await;
    let dir = tmp_dir("t7");
    // base USD; EUR most 1.10, CZK 0.0364 (obe v USD)
    let bytes = rate_scaffold_mmb_bytes(
        &dir,
        "t7",
        1 /* USD base */,
        &[(2, "2025-03-01", 1.10), (3, "2025-03-01", 0.0364)],
    );
    let (status, resp) = import_commit_raw(&app, &book_id, &token, bytes).await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");

    let rows = rate_rows(&shared, &book_id);
    // EUR self-pair sa preskočil → len CZK/EUR
    assert_eq!(rows.len(), 1, "len CZK/EUR (EUR self-pair preskočený): {rows:?}");
    let (pair, _date, rate, _source) = &rows[0];
    assert_eq!(pair, "CZK/EUR");
    assert_ne!(rate, "0.0364", "kurz sa NESMIE preniesť (0.0364 = CZK→USD), musí sa prepočítať");
    // očakávaný prepočet: 0.0364 / 1.10 (Decimálové delenie, rovnaká cesta ako import)
    let expected = {
        let n = rate_from_text("0.0364").unwrap();
        let d = rate_from_text("1.10").unwrap();
        rate_to_text(n.checked_div(d).unwrap())
    };
    assert_eq!(rate, &expected, "CZK/EUR = 0.0364 ÷ 1.10 = {expected}");

    // EUR self-pair hlásený v not_imported (nie ticho) — `not_imported` je
    // mapa `{kód: počet}` (finance_import_commit.rs).
    assert_eq!(
        resp["not_imported"]["CURRENCYHISTORY_V1_base_self"], 1,
        "self-pair riadok base knihy musí byť hlásený v not_imported: {resp}"
    );
}

// --- T8 ----------------------------------------------------------------------

/// **Bod 2:** `fin_book_rate_history` je v `PURGE_SQL` aj `COUNT_SQL` —
/// brána WI 295 je schema-driven a bez tohto pokrytia by zčervenela.
#[test]
fn wi389_t8_purge_gate_pokrytie() {
    let src = include_str!("../src/modules/finance.rs");
    assert!(
        src.contains("DELETE FROM fin_book_rate_history;"),
        "fin_book_rate_history musí byť v PURGE_SQL (brána WI 295)"
    );
    assert!(
        src.contains("(SELECT COUNT(*) FROM fin_book_rate_history)"),
        "fin_book_rate_history musí byť v COUNT_SQL (brána WI 295)"
    );
}

// --- T9 ----------------------------------------------------------------------

/// **Bod 2:** rebuild projekcie (verzia 21) == živý súčet a obnoví kurzy z
/// logu (tabuľka je vo feede súčtu, wipe+replay ju obnoví).
#[tokio::test]
async fn wi389_t9_rebuild_projekcie_obnovi_kurzy() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi389-t9").await;
    let dir = tmp_dir("t9");
    let bytes = full_v19_no_shares_bytes(&dir);
    let (status, resp) = import_commit_raw(&app, &book_id, &token, bytes).await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    assert_eq!(rate_count(&shared, &book_id), 8);

    let live = checksum(&shared, &book_id);
    let rebuilt = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        node::modules::finance::rebuild_projection(&mut s, &book_id).expect("rebuild nesmie zlyhať")
    };
    assert_eq!(live, rebuilt, "rebuild súčet == živý súčet");
    assert_eq!(rate_count(&shared, &book_id), 8, "rebuild obnovil kurzy z logu");
}

// --- T10 ---------------------------------------------------------------------

/// Rebrík migrácií je súvislý `1..=FIN_SCHEMA_VERSION` (D-62), verzie sedia
/// a `book_rate_upsert` je v `OP_TYPES`.
#[test]
fn wi389_t10_ladder_a_piny() {
    use myhsn_core::modules::Module as _;
    use node::modules::finance::{FIN_PROJECTION_VERSION, FINANCE, FIN_SCHEMA_VERSION};
    assert_eq!(FIN_SCHEMA_VERSION, 31, "FIN_SCHEMA_VERSION = 31 (V31 fin_rule, WI 569)");
    assert_eq!(FIN_PROJECTION_VERSION, 21, "FIN_PROJECTION_VERSION = 21 (feed fin_book_rate_history)");
    let versions: Vec<i64> = FINANCE.migrations().iter().map(|m| m.version).collect();
    assert_eq!(
        versions,
        (1..=FIN_SCHEMA_VERSION).collect::<Vec<i64>>(),
        "ladder migrácií musí byť súvislý 1..=31 (D-62)"
    );
    let src = include_str!("../src/modules/finance.rs");
    let after = src
        .split("const OP_TYPES: [&str; ")
        .nth(1)
        .expect("deklarácia OP_TYPES");
    let declared: usize = after
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .parse()
        .expect("dĺžka poľa je číslo");
    assert_eq!(declared, 66, "OP_TYPES má 66 položiek (book_rate_upsert pridal WI 389)");
    let block = after.split_once("= [").expect("inicializátor").1.split(']').next().unwrap();
    assert!(
        block.contains("book_rate_upsert"),
        "OP_TYPES musí obsahovať book_rate_upsert"
    );
}

// --- T11 ---------------------------------------------------------------------

/// Commit report nesie `per_table.fin_book_rate_history` == 8 (aditívny
/// kľúč, kontrakt WI 308 zostáva byte-identický pre zdroje bez kurzov).
#[tokio::test]
async fn wi389_t11_commit_report_per_table() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi389-t11").await;
    let dir = tmp_dir("t11");
    let bytes = full_v19_no_shares_bytes(&dir);
    let (status, resp) = import_commit_raw(&app, &book_id, &token, bytes).await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    assert_eq!(
        resp["per_table"]["fin_book_rate_history"], 8,
        "per_table.fin_book_rate_history = 8: {resp}"
    );
    // operácie kurzov sú v logu (audit stopa)
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let mut stmt = s.read_conn().prepare("SELECT raw FROM records").unwrap();
    let raws: Vec<Vec<u8>> = stmt
        .query_map([], |r| r.get::<_, Vec<u8>>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let n = raws
        .iter()
        .filter(|raw| String::from_utf8_lossy(raw).contains("book_rate_upsert"))
        .count();
    assert_eq!(n, 8, "8 book_rate_upsert záznamov v logu");
}