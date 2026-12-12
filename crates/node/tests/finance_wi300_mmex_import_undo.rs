#![cfg(feature = "module-finance")]
//! **WI 300 (G5e — „vrátiť import"), variant 4 podľa rozhodnutia #3809.**
//!
//! Testy T1–T8 karty + testovateľná veta podmienky 7. Vstup je **skutočný
//! import** cez REST `POST …/import/commit` (scaffholding `.mmb`, D-134) a
//! **skutočné undo** cez REST `POST …/import/undo` — žiadna simulácia apply
//! priamym SQL (na rozdiel od gate-2 probe, ktorý sa týmto súborom ruší).
//!
//! | test | tvrdenie karty |
//! |------|----------------|
//! | T1 | súčet projekcie po undo sa rovná snapshotu pred importom |
//! | T2 | druhé undo je no-op (idempotencia cez deterministické `op_id`) |
//! | T3 | neznáma dávka = hlasná 404, nič sa nezmenilo |
//! | T4 | dávka sa nevzťahuje na druhú knihu (izolácia) |
//! | T5 | log nesie `batch_id`; kompenzácie ho **nesú zámerne bez neho** |
//! | T6 | rebuild z nuly (create+undo) = live súčet = predimportný snapshot |
//! | T7 | predimportní príjemca/kategória stoja, ich príspevok k súčtu je nezmenený |
//! | T8 | závislosť mimo dávky → hlasné 409 s kódom, nič neodtrhnuté |
//! | T9 | podmienka 7: záznam **bez** `batch_id` sa replayne bez zmeny |
//! | T10| undo je dvere Vlastníka/Spravcu (403 `not_manager` pre člena) |
//!
//! Neočakávaná zhoda = test padá; žiadne „pravdepodobne".

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::{Envelope, Payload, RecordKind};
use node::modules::finance::{self, book_checksum};
use node::api::SharedStore;
use node::store::Store;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- lešenie (zhodné s probe WI 300 a testmi WI 255) ----------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi300-undo-media")),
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
        serde_json::from_slice(&bytes).unwrap_or_else(|e| panic!("nie JSON pre POST {path}: {e}"))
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

fn tmp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("myhsn-wi300-undo-{tag}-{}", std::process::id()));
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

/// Štandardná fixtúra wi255: 1 účet (EUR scale 2), 1 kategória, 1 príjemca,
/// 2 transakcie → **5 operácií plánu** (5 kompenzácií pri undo).
fn scaffold_mmb_bytes(dir: &Path, tag: &str) -> Vec<u8> {
    let path = dir.join(format!("{tag}.mmb"));
    {
        let conn = Connection::open(&path).expect("scaffholding DB");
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

fn ids_of(shared: &SharedStore, table: &str, col: &str, book_id: &str) -> Vec<String> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let mut stmt = s
        .read_conn()
        .prepare(&format!("SELECT {col} FROM {table} WHERE book_id = ?1 ORDER BY {col}"))
        .unwrap();
    let rows = stmt
        .query_map(rusqlite::params![book_id], |r| r.get::<_, String>(0))
        .unwrap();
    rows.collect::<Result<Vec<_>, _>>().unwrap()
}

fn checksum(shared: &SharedStore, book_id: &str) -> String {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    book_checksum(s.read_conn(), book_id).unwrap()
}

/// Počet záznamov logu, ktorých surové bajty obsahujú reťazec.
fn records_containing(shared: &SharedStore, needle: &str) -> usize {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let mut stmt = s.read_conn().prepare("SELECT raw FROM records").unwrap();
    stmt.query_map([], |r| r.get::<_, Vec<u8>>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
        .iter()
        .filter(|raw| String::from_utf8_lossy(raw).contains(needle))
        .count()
}

fn record_count(shared: &SharedStore) -> usize {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row("SELECT COUNT(*) FROM records", [], |r| r.get::<_, i64>(0))
        .unwrap() as usize
}

/// Import cez REST; vráti `batch` z odpovede (tvorba dávky je REST dvere,
/// nie testová pomôcka — karta WI 300 ich menovite neprepisuje).
async fn import_commit(app: &axum::Router, book_id: &str, owner: &str, tag: &str) -> String {
    let dir = tmp_dir(tag);
    let mmb = scaffold_mmb_bytes(&dir, tag);
    let (status, resp) = call_raw(
        app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(owner),
        mmb,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "import: {resp}");
    resp["batch"].as_str().unwrap().to_string()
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

// --- T1 -------------------------------------------------------------------

/// **T1 (zmluva karty, verbatim):** „súčet projekcie po undo sa rovná
/// snapshotu pred importom". Merané na `book_checksum` — nie na počte riadkov.
#[tokio::test]
async fn t1_undo_vrati_sucet_na_snapshot_pred_importom() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = create_book_as(&app, &shared, "wi300-t1-owner").await;

    let c0 = checksum(&shared, &book_id);
    let pre_accounts = ids_of(&shared, "fin_account", "account_id", &book_id);
    let pre_txs = ids_of(&shared, "fin_transaction", "tx_id", &book_id);
    let pre_cats = ids_of(&shared, "fin_category", "category_id", &book_id);
    let pre_payees = ids_of(&shared, "fin_payee", "payee_id", &book_id);

    let batch = import_commit(&app, &book_id, &owner, "t1").await;
    let c1 = checksum(&shared, &book_id);
    assert_ne!(c1, c0, "import MUSÍ zmeniť súčet (inak je T1 vacuous)");

    let (status, resp) = undo(&app, &book_id, &owner, &batch).await;
    assert_eq!(status, StatusCode::OK, "undo: {resp}");
    assert_eq!(resp["compensated"], 5, "dávka má 5 operácií → 5 kompenzácií: {resp}");
    assert_eq!(resp["skipped_already_applied"], 0, "prvé undo nič nepreskakuje: {resp}");
    assert_eq!(resp["targets"].as_array().unwrap().len(), 5, "ciele: {resp}");

    let c2 = checksum(&shared, &book_id);
    println!("T1: C0={c0}\n    C1={c1}\n    C2={c2}");
    assert_eq!(c2, c0, "T1: súčet po undo sa MUSÍ rovnať snapshotu pred importom");

    // projekcia je nielen rovnaký súčet, ale aj rovnaké id riadkov
    assert_eq!(ids_of(&shared, "fin_account", "account_id", &book_id), pre_accounts);
    assert_eq!(ids_of(&shared, "fin_transaction", "tx_id", &book_id), pre_txs);
    assert_eq!(ids_of(&shared, "fin_category", "category_id", &book_id), pre_cats);
    assert_eq!(ids_of(&shared, "fin_payee", "payee_id", &book_id), pre_payees);
}

// --- T2 -------------------------------------------------------------------

/// **T2 (idempotencia):** druhý pokus je no-op — žiadna druhá kompenzácia,
/// žiadny nový záznam, súčet ostáva. Deterministické `op_id`
/// (`undo_op_id(book, original_op)`) + marker `fin_applied_op` **pred**
/// appendom (D-35).
#[tokio::test]
async fn t2_druhe_undo_no_op_a_ziadny_zaznam_naviac() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = create_book_as(&app, &shared, "wi300-t2-owner").await;
    let c0 = checksum(&shared, &book_id);
    let batch = import_commit(&app, &book_id, &owner, "t2").await;

    let (s1, r1) = undo(&app, &book_id, &owner, &batch).await;
    assert_eq!(s1, StatusCode::OK, "prvé undo: {r1}");
    assert_eq!(r1["compensated"], 5);
    let after_first = record_count(&shared);
    let c_after_first = checksum(&shared, &book_id);

    let (s2, r2) = undo(&app, &book_id, &owner, &batch).await;
    assert_eq!(s2, StatusCode::OK, "druhé undo musí byť 200 no-op: {r2}");
    assert_eq!(r2["compensated"], 0, "druhé undo nič nekompenzuje: {r2}");
    assert_eq!(r2["skipped_already_applied"], 5, "5 kompenzácií už aplikovaných: {r2}");
    assert_eq!(record_count(&shared), after_first, "druhé undo nesmie appendovať žiadny záznam");
    assert_eq!(checksum(&shared, &book_id), c_after_first);
    assert_eq!(c_after_first, c0, "po oboch undo je súčet stále C0");
}

// --- T3 -------------------------------------------------------------------

/// **T3 (hlasná chyba):** neznáma dávka = 404 `import_batch_not_found`,
/// nič sa nezmenilo (ani záznam, ani súčet).
#[tokio::test]
async fn t3_neznama_davka_404_a_nic_sa_nezmeni() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = create_book_as(&app, &shared, "wi300-t3-owner").await;
    let c0 = checksum(&shared, &book_id);
    let n0 = record_count(&shared);

    let (status, resp) = undo(&app, &book_id, &owner, "11111111-1111-4111-8111-111111111111").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "neznama davka: {resp}");
    assert_eq!(resp["code"], "import_batch_not_found", "menovity kod: {resp}");
    assert_eq!(checksum(&shared, &book_id), c0, "nič sa nesme zmeniť");
    assert_eq!(record_count(&shared), n0, "nič sa nesme appendnúť");
}

// --- T4 -------------------------------------------------------------------

/// **T4 (izolácia knihy):** dávka z knihy A sa v knihe B nenájde — 404,
/// import v A ostáva stát. Kanál `fin:<book_id>` je jediná pravda (D-35).
#[tokio::test]
async fn t4_davka_sa_nevztahuje_na_druhu_knihu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_a, owner_a) = create_book_as(&app, &shared, "wi300-t4-a").await;
    let (book_b, owner_b) = create_book_as(&app, &shared, "wi300-t4-b").await;

    let batch = import_commit(&app, &book_a, &owner_a, "t4").await;
    let c_a_after_import = checksum(&shared, &book_a);
    let c_b0 = checksum(&shared, &book_b);

    let (status, resp) = undo(&app, &book_b, &owner_b, &batch).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "davka A v knihe B: {resp}");
    assert_eq!(resp["code"], "import_batch_not_found", "menovity kod: {resp}");
    assert_eq!(checksum(&shared, &book_b), c_b0, "kniha B nesmie byť dotknutá");
    assert_eq!(checksum(&shared, &book_a), c_a_after_import, "import v A ostáva stát");
}

// --- T5 -------------------------------------------------------------------

/// **T5 (defekt, ktorý WI 300 opravuje):** po commite nesie **každá**
/// operácia dávky v logu `batch_id` (pred WI 300: 0 záznamov — merané v
/// gate-2 probe). Kompenzácie `import_undo` ho nesú **zámerne bez neho**:
/// druhá pass by inak kompenzoval kompenzácie.
#[tokio::test]
async fn t5_log_nesi_batch_id_a_kompenzacnie_go_nesi_bez_neho() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = create_book_as(&app, &shared, "wi300-t5-owner").await;
    let batch = import_commit(&app, &book_id, &owner, "t5").await;

    let with_batch = records_containing(&shared, &batch);
    println!("T5: záznamov s batch_id {batch}: {with_batch}");
    assert_eq!(with_batch, 5, "každá z 5 importných operácií nesie batch_id v op.data");

    let (status, resp) = undo(&app, &book_id, &owner, &batch).await;
    assert_eq!(status, StatusCode::OK, "undo: {resp}");

    let undo_ops = records_containing(&shared, "\"type\":\"import_undo\"");
    assert_eq!(undo_ops, 5, "5 kompenzačných záznamov v logu: {resp}");
    assert_eq!(
        records_containing(&shared, &batch),
        5,
        "kompenzácie NESMÚ niesť batch_id (inak by druhá pass kompenzovala kompenzácie)"
    );
}

// --- T6 -------------------------------------------------------------------

/// **T6 (bez neho je A len krajšia projekcia s rozchádzkou):** po undo sa
/// live súčet rovná súčtu po `rebuild_projection` — a rebuild z nuly
/// (create+undo prehrané od začiatku) dáva **predimportný** snapshot.
#[tokio::test]
async fn t6_rebuild_z_nulky_dava_ten_isty_sucet() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = create_book_as(&app, &shared, "wi300-t6-owner").await;
    let c0 = checksum(&shared, &book_id);
    let batch = import_commit(&app, &book_id, &owner, "t6").await;
    let (status, resp) = undo(&app, &book_id, &owner, &batch).await;
    assert_eq!(status, StatusCode::OK, "undo: {resp}");

    let live = checksum(&shared, &book_id);
    let rebuilt = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &book_id).expect("rebuild nesmie zlyhať")
    };
    println!("T6: C0={c0} live={live} rebuild={rebuilt}");
    assert_eq!(live, rebuilt, "live súčet sa MUSÍ rovnať rebuildu (T6 jadro)");
    assert_eq!(rebuilt, c0, "create+undo prehrané z nuly = predimportný snapshot");
}

// --- T7 -------------------------------------------------------------------

/// **T7 (podmienka 4):** predimportní príjemca a kategória nesmú undo
/// zaniknúť — ich príspevok k súčtu je po undo nezmenený (súčet C2 == C0
/// to drží, ale test ukazuje aj konkrétne riadky).
#[tokio::test]
async fn t7_preimport_prjemca_a_kategoria_stoja() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = create_book_as(&app, &shared, "wi300-t7-owner").await;

    let (_s, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/payees"),
        Some(&owner),
        Some(json!({"name": "Predimportny prijemca"})),
    )
    .await;
    assert!(body["payee_id"].is_string(), "prijemca: {body}");
    let pre_payee = body["payee_id"].as_str().unwrap().to_string();

    let (_s, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/categories"),
        Some(&owner),
        Some(json!({"name": "Predimportna kategoria", "kind": "expense"})),
    )
    .await;
    assert!(body["category_id"].is_string(), "kategoria: {body}");
    let pre_cat = body["category_id"].as_str().unwrap().to_string();

    let c0 = checksum(&shared, &book_id);
    let batch = import_commit(&app, &book_id, &owner, "t7").await;
    let (status, resp) = undo(&app, &book_id, &owner, &batch).await;
    assert_eq!(status, StatusCode::OK, "undo: {resp}");

    let payees = ids_of(&shared, "fin_payee", "payee_id", &book_id);
    let cats = ids_of(&shared, "fin_category", "category_id", &book_id);
    assert!(payees.contains(&pre_payee), "predimportný príjemca musí stáť");
    assert!(cats.contains(&pre_cat), "predimportná kategória musí stáť");
    let c2 = checksum(&shared, &book_id);
    assert_eq!(c2, c0, "T7: príspevok predimportných záznamov k súčtu je nezmenený");
}

// --- T8 -------------------------------------------------------------------

/// **T8 (podmienka 3/7):** niečo vytvorené **po** importe visí na riadku
/// dávky → undo musí odmietnuť hlasno s kódom (409), nie odtrhnúť polovicu.
/// Guard beží **pred** prvým appendom; celá transakcia sa vráti.
#[tokio::test]
async fn t8_zavislost_mimo_davky_409_a_nic_sa_nezmeni() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = create_book_as(&app, &shared, "wi300-t8-owner").await;
    let batch = import_commit(&app, &book_id, &owner, "t8").await;

    // závislosť mimo dávky: nový pohyb (REST, tou istou write-cestou ako
    // klient) odkazujúci na účet aj kategóriu dávky
    let batch_accounts = ids_of(&shared, "fin_account", "account_id", &book_id);
    let batch_cats = ids_of(&shared, "fin_category", "category_id", &book_id);
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&owner),
        Some(json!({
            "account_id": batch_accounts[0],
            "date": "2026-02-01",
            "amount": "9.90",
            "category_id": batch_cats[0],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "pohyb po importe: {resp}");

    // referenčný stav mieri **až po** závislosti: samotný pohyb mení súčet,
    // undo nesmie meniť nič nad rámec neho
    let c_ref = checksum(&shared, &book_id);
    let n_ref = record_count(&shared);

    let (status, resp) = undo(&app, &book_id, &owner, &batch).await;
    assert_eq!(status, StatusCode::CONFLICT, "závislosť mimo dávky: {resp}");
    assert_eq!(resp["code"], "import_undo_has_dependents", "menovity kod: {resp}");
    assert_eq!(checksum(&shared, &book_id), c_ref, "undo nesmie odtrhnúť polovicu");
    assert_eq!(record_count(&shared), n_ref, "undo nesmie appendnúť kompenzáciu");
}

// --- T9 (podmienka 7, testovateľná veta) ----------------------------------

/// **Podmienka 7:** starý log (pred WI 300) `batch_id` neobsahuje a MUSÍ sa
/// replaynúť bez zmeny. Test vezme **skutočné** importné operácie z logu,
/// smaže z nich `batch_id` a prehrá ich `parse_op_in(Replay)` — a istotu
/// doplní Live-parsingom bez tohto poľa (pole je voliteľné, Live ho len
/// pripúšťa).
#[tokio::test]
async fn t9_zaznam_bez_batch_id_sa_replayne_bez_zmeny() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = create_book_as(&app, &shared, "wi300-t9-owner").await;
    let batch = import_commit(&app, &book_id, &owner, "t9").await;

    // skutočné FinOp z logu knihy
    let ops: Vec<String> = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let mut stmt = s
            .read_conn()
            .prepare("SELECT raw FROM records WHERE channel = (SELECT id FROM channels WHERE name = ?1)")
            .unwrap();
        stmt.query_map([format!("fin:{book_id}")], |r| r.get::<_, Vec<u8>>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .iter()
            .filter_map(|raw| {
                let env = Envelope::decode(raw).ok()?;
                match env.payload().ok()? {
                    Payload::FinOp { op } if env.kind == RecordKind::FinOp => Some(op),
                    _ => None,
                }
            })
            .collect()
    };
    assert!(ops.len() >= 6, "log musí niesť book_create + 5 importných op: {}", ops.len());

    let mut stripped = 0;
    for op in &ops {
        let mut v: Value = serde_json::from_str(op).expect("op je JSON");
        let had = v
            .get("data")
            .and_then(|d| d.get("batch_id"))
            .is_some();
        if had {
            v["data"].as_object_mut().unwrap().remove("batch_id");
            stripped += 1;
        }
        let without = v.to_string();
        // (a) replay záznamu BEZ poľa — MUSÍ prejsť (podmienka 7)
        finance::parse_op_in(&without, finance::ParseMode::Replay)
            .unwrap_or_else(|e| panic!("replay bez batch_id MUSÍ prejsť (#1788): {}", e.reason));
        // (b) Live bez poľa — pole je voliteľné, musí prejsť tiež
        finance::parse_op_in(&without, finance::ParseMode::Live)
            .unwrap_or_else(|e| panic!("live bez voliteľného poľa MUSÍ prejsť: {}", e.reason));
        // (c) replay pôvodného záznamu S poľom — nová podoba logu
        finance::parse_op_in(op, finance::ParseMode::Replay)
            .unwrap_or_else(|e| panic!("replay s batch_id MUSÍ prejsť: {}", e.reason));
    }
    assert_eq!(stripped, 5, "5 importných operácií v logu nieslo batch_id: {batch}");
}

// --- T10 (rolová zrkadlová matica) -----------------------------------------

/// **Podmienka 10:** undo je dvere Vlastníka/Spravcu — zrkadlo
/// `import_commit`. Člen knihy dostane 403 `not_manager`, nečlen 404
/// `book_not_found` (fail-closed, tá istá abeceda).
#[tokio::test]
async fn t10_clen_dostane_403_not_manager() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = create_book_as(&app, &shared, "wi300-t10-owner").await;
    let batch = import_commit(&app, &book_id, &owner, "t10").await;

    // člen knihy (nie Správca)
    let seed = seed_for("member-wi300-t10-clen");
    let (_id, member_token) = make_session(&shared, "wi300-t10-clen", &[&seed]);
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&owner),
        Some(json!({"account": "wi300-t10-clen", "role": "member"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "clen: {resp}");

    let (status, resp) = undo(&app, &book_id, &member_token, &batch).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "clen: {resp}");
    assert_eq!(resp["code"], "not_manager", "slovna zasoba modulu: {resp}");

    // nečlen: 404 (existencia knihy sa neprezrádza)
    let (_id2, outsider_token) = make_session(&shared, "wi300-t10-neclen", &[&seed_for("wi300-t10-neclen")]);
    let (status, resp) = undo(&app, &book_id, &outsider_token, &batch).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "neclen: {resp}");
    assert_eq!(resp["code"], "book_not_found", "slovna zasoba modulu: {resp}");
}

// ===========================================================================
// **WI 348 (G5b):** undo rozpočtov. Rozpočet nemá projekčný riadok (WI 61:
// `budgets::apply` je vedomé no-op, čítací pohľad je fold logu), preto ho
// nekompenzuje `import_undo` (ten mení projekciu) ale doménová operácia
// `budget_delete`. Testy merajú na reálnej fixtúre `full_v19.mmb` (2 okná,
// 4 položky → 37 `budget_set`), kópia bez Shares účtu (import ho odmieta
// menovite, WI 369) — strážami istené, že kópia nezmizla nič iné.
// ===========================================================================

/// Kópia fixtúry bez Shares účtu (stráže: 1 Shares účet, 0 transakčných
/// referencií, rozpočtové tabuľky 2/4 nedotknuté). Pôvodný súbor sa
/// nemení. Meno odlišné od WI 347 — sesterská karta má tieňovú pomôcku.
fn full_v19_no_shares_budget_bytes(dir: &Path, tag: &str) -> Vec<u8> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mmex/full_v19.mmb");
    let path = dir.join(format!("{tag}-undo-nobud.mmb"));
    std::fs::copy(&src, &path).expect("kópia fixtúry full_v19.mmb");
    {
        let conn = Connection::open(&path).expect("kópia otvoriteľná");
        let n_years: i64 = conn
            .query_row("SELECT COUNT(*) FROM BUDGETYEAR_V1", [], |r| r.get(0))
            .expect("počet BUDGETYEAR_V1");
        let n_entries: i64 = conn
            .query_row("SELECT COUNT(*) FROM BUDGETTABLE_V1", [], |r| r.get(0))
            .expect("počet BUDGETTABLE_V1");
        assert_eq!(n_years, 2, "2 rozpočtové roky (namerané na origináli)");
        assert_eq!(n_entries, 4, "4 rozpočtové položky (namerané na origináli)");
        let shares: Vec<i64> = conn
            .prepare("SELECT ACCOUNTID FROM ACCOUNTLIST_V1 WHERE ACCOUNTTYPE = 'Shares'")
            .expect("select shares")
            .query_map([], |r| r.get(0))
            .expect("shares rows")
            .collect::<Result<Vec<_>, _>>()
            .expect("shares hodnoty");
        assert_eq!(shares.len(), 1, "práve jeden Shares účet (namerané)");
        let refs: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM CHECKINGACCOUNT_V1 WHERE ACCOUNTID = ?1 OR TOACCOUNTID = ?1",
                rusqlite::params![shares[0]],
                |r| r.get(0),
            )
            .expect("referencie");
        assert_eq!(refs, 0, "Shares účet bez transakcií — inak kópia mení transakčný obsah");
        conn.execute("DELETE FROM ACCOUNTLIST_V1 WHERE ACCOUNTID = ?1", rusqlite::params![shares[0]])
            .expect("zmaz shares");
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").ok();
    }
    std::fs::read(&path).expect("bajty kópie")
}

/// Import fixtúry cez REST; vracia `(batch, ops_total)` — `ops_total` je
/// počet operácií dávky, ktorý undo kompenzuje (rovnosť, nie „aspoň“).
async fn import_fixture_commit(app: &axum::Router, book_id: &str, token: &str, tag: &str) -> (String, u64) {
    let dir = tmp_dir(tag);
    let bytes = full_v19_no_shares_budget_bytes(&dir, tag);
    let (status, resp) = call_raw(
        app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(token),
        bytes,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "import fixtúry: {resp}");
    assert_eq!(resp["per_table"]["budget_entry"], 37, "37 rozpočtov: {resp}");
    let ops = resp["ops_total"].as_u64().expect("ops_total");
    (resp["batch"].as_str().expect("batch").to_string(), ops)
}

/// Počet riadkov v čítacom pohľade rozpočtov (fold logu).
async fn budget_count(app: &axum::Router, book_id: &str, token: &str) -> (StatusCode, Value) {
    call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/budgets?limit=100"),
        Some(token),
        None,
    )
    .await
}

/// **U1 (karta: undo odstráni presne to, čo import napísal):** 37 importovaných
/// rozpočtov zmizne, ručne vytvorený rozpočet (mimo dávky) zostáva; druhý
/// undo je no-op (idempotencia markerom, T2 platí aj pre rozpočty).
#[tokio::test]
async fn wi348_undo_vyberie_presne_len_co_import_zapisal() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = create_book_as(&app, &shared, "wi348-undo-owner").await;
    let (batch, ops) = import_fixture_commit(&app, &book_id, &owner, "u1").await;

    // ručný rozpočet CEZ REST (mimo dávky) — ten musí undo nechať na pokoji
    let groceries: String = shared
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .read_conn()
        .query_row(
            "SELECT category_id FROM fin_category WHERE book_id = ?1 AND name = 'Groceries'",
            rusqlite::params![&book_id],
            |r| r.get(0),
        )
        .expect("Groceries z importu");
    let manual_id = "3f2504e0-4f89-41d3-9a0c-02004b9e0007";
    let (ps, presp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/budgets"),
        Some(&owner),
        Some(json!({
            "budget_id": manual_id,
            "category_id": groceries,
            "year": 2027,
            "month": 1,
            "amount": "10.00",
            "currency": "EUR",
        })),
    )
    .await;
    assert_eq!(ps, StatusCode::OK, "PUT rozpočet: {presp}");
    let (_, b) = budget_count(&app, &book_id, &owner).await;
    assert_eq!(b["count"], 38, "38 = 37 importovaných + 1 ručný: {b}");

    let (us, u) = undo(&app, &book_id, &owner, &batch).await;
    assert_eq!(us, StatusCode::OK, "undo dávky s rozpočtami: {u}");
    assert_eq!(u["compensated"], ops, "kompenzované = všetky operácie dávky: {u}");
    assert_eq!(u["skipped_already_applied"], 0, "prvý undo nič nepreskakuje: {u}");

    let (gs, b2) = budget_count(&app, &book_id, &owner).await;
    assert_eq!(gs, StatusCode::OK, "GET po undo: {b2}");
    assert_eq!(b2["count"], 1, "zostal práve ručný rozpočet: {b2}");
    let items = b2["items"].as_array().expect("items");
    assert_eq!(items.len(), 1, "jeden riadok: {b2}");
    assert_eq!(items[0]["budget_id"], manual_id, "je to ručný rozpočet: {items:?}");
    assert_eq!(items[0]["amount_minor"], "1000", "jeho suma: {items:?}");

    // druhý undo: no-op (markery kompenzácií existujú)
    let (us2, u2) = undo(&app, &book_id, &owner, &batch).await;
    assert_eq!(us2, StatusCode::OK, "druhý undo: {u2}");
    assert_eq!(u2["compensated"], 0, "druhý undo kompenzuje 0: {u2}");
    assert_eq!(u2["skipped_already_applied"], ops, "všetko už aplikované: {u2}");
    let (_, b3) = budget_count(&app, &book_id, &owner).await;
    assert_eq!(b3["count"], 1, "pohľad sa druhým undo nezmenil: {b3}");
}

/// **U2 (karta: zrážka s cudzím rozpočtom = menovitá chyba):** ručný
/// `budget_set` s tým istým `budget_id`, ako napísal import, je operácia
/// mimo dávky — undo by kompenzáciou (`budget_delete`) zmazal aj cudzí
/// zápis. Guard rozhoduje PRED appendom: 409 `import_undo_budget_conflict`
/// a v pohľade je stále 37 riadkov (nič neodtrhnuté, rollback).
#[tokio::test]
async fn wi348_undo_zrazka_s_cudzim_rozpoctom_menovita_chyba() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = create_book_as(&app, &shared, "wi348-undo-coll").await;
    let (batch, _ops) = import_fixture_commit(&app, &book_id, &owner, "u2").await;

    // importovaný budget_id si vypýtam z pohľadu a PREPÍŠEM ho ručne cez
    // REST — upsert na tom istom kľúči, operácia mimo dávky
    let (_, b) = budget_count(&app, &book_id, &owner).await;
    let imported_id = b["items"][0]["budget_id"].as_str().expect("budget_id").to_string();
    let cat = b["items"][0]["category_id"].as_str().expect("category_id").to_string();
    let (ps, presp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/budgets"),
        Some(&owner),
        Some(json!({
            "budget_id": imported_id,
            "category_id": cat,
            "year": 2025,
            "month": 1,
            "amount": "-50.00",
            "currency": "EUR",
        })),
    )
    .await;
    assert_eq!(ps, StatusCode::OK, "PUT cez importovaný budget_id: {presp}");

    let (us, u) = undo(&app, &book_id, &owner, &batch).await;
    assert_eq!(us, StatusCode::CONFLICT, "zrážka = 409: {u}");
    assert_eq!(u["code"], "import_undo_budget_conflict", "menovitý kód: {u}");

    // nič neodtrhnuté: guard bol pred appendom, transakcia zrolovaná
    let (gs, b2) = budget_count(&app, &book_id, &owner).await;
    assert_eq!(gs, StatusCode::OK, "GET po odmietnutom undo: {b2}");
    assert_eq!(b2["count"], 37, "pohľad nezmenený (37): {b2}");
}
