#![cfg(feature = "module-finance")]
//! **WI 251 (F19, D-64):** REST `POST /m/finance/books/{b}/import/preview` —
//! upload súboru, detekcia formátu, štruktúrovaný náhľad, **nič sa
//! nezapisuje**.
//!
//! Karta žiada sedem strážią; tento súbor ich má doslovne:
//!
//! * **(a)** routa je v `ROUTES`/`REST_RIGHTS` a dispatch vráti 200 s
//!   náhľadom pre syntetickú `.mmb` (`wi251_deklarovana_v_routes_a_rights`,
//!   `wi251_mmb_nahlad_200_detekcia_a_preview`),
//! * **(b)** 413 nad limitom (`wi251_nad_stropom_routy_413_import_file_too_large`
//!   a susedná vrstva `wi251_nad_transportnym_stropom_413_payload_too_large`),
//! * **(c)** neznámy formát = `import_format_unknown`
//!   (`wi251_neznamy_format_400_import_format_unknown`),
//! * **(d)** poškodený súbor = `import_file_unreadable`
//!   (`wi251_poskodena_mmb_400_import_file_unreadable`),
//! * **(e)** bez práva = 403 `not_manager` (`wi251_reader_403_not_manager`),
//! * **(f)** neexistujúca kniha = 404 (`wi251_neexistujuca_kniha_404_book_not_found`),
//! * **(g)** náhľad nezapisuje: log ani projekcia sa nezmenia
//!   (`wi251_nahlad_nezapise_log_ni_projekciu`).
//!
//! **Syntetické vstupy (D-134):** `.mmb` je SQLite databáza, ktorú postavil
//! test cez rusqlite — NIE MMEX fixtura (WI 216: všetkých 8 slotov manifestu
//! je prázdnych). Názvy tabuliek/stĺpcov pochádzajú z opisu formátu doc 1019 §3.
//! Clean-room D-104: kód MMEX sa nečítal.
//!
//! Dve limity, dva kódy — strážia to dve samostatné testy, lebo je to
//! skutočne dve rôzne rozhodnutie (kto telo odmietol):
//! `import_file_too_large` (routa) vs. `payload_too_large` (limitná vrstva,
//! WI 95). Globálny strop `GLOBAL_BODY_LIMIT_BYTES` (2 MiB) sa **nezvyšuje**;
//! test `wi251_3mib_upload_na_tuto_routu_nieje_413` drží, že routa má vlastný
//! strop a zvyšok uzla ostáva na globálnom.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use node::api::SharedStore;
use node::modules::finance_import_preview::{IMPORT_TRANSPORT_LIMIT_BYTES, MAX_IMPORT_BYTES};
use node::modules::finance::{ROUTES, REST_RIGHTS};
use node::store::Store;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (vzor `finance_wi210_d130_rights.rs`) --------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi251-test-media")),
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

/// Volanie s **raw telom** (upload súboru, nie JSON).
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
    // náhľad veľkého súboru je sám o sebe veľký JSON — strop čítania
    // odpovede je len testová pohoda, nie kontrakt (chybová obálka je malá)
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

async fn add_member(
    app: &axum::Router,
    shared: &SharedStore,
    owner_token: &str,
    book_id: &str,
    username: &str,
    role: &str,
) -> String {
    let (_id, token) = make_session(shared, username, &[&seed_for(username)]);
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(owner_token),
        Some(json!({"account": username, "role": role})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "member {username} ({role}): {body}"
    );
    token
}

// --- syntetická `.mmb` (scaffholding, NIE MMEX fixtura — D-134, WI 216) -----

fn tmp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("myhsn-wi251-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dočasný adresár");
    dir
}

/// Minimálna schéma scaffoldingu — názvy z doc 1019 §3 (opis formátu, NIE
/// kód MMEX). `preview_mmb` je k chýbajúcim tabuľkám tolerantný
/// (`count_rows` → `None`, hlásené varovaním), test preto nepotrebuje
/// full-scaffold z `mmex_mapping.rs`.
#[rustfmt::skip]
fn create_scaffold_schema(conn: &Connection) {
    conn.execute_batch(
        "CREATE TABLE INFOTABLE_V1 (rid INTEGER PRIMARY KEY, key TEXT, value TEXT);
         CREATE TABLE ACCOUNTLIST_V1 (ACCOUNTID INTEGER PRIMARY KEY, ACCOUNTNAME TEXT, ACCOUNTTYPE TEXT, STATUS TEXT, CURRENCYID INTEGER, ACCESSINFO TEXT, INITIALBAL REAL);
         CREATE TABLE CURRENCYFORMATS_V1 (CURRENCYID INTEGER PRIMARY KEY, CURRENCYNAME TEXT, SCALE INTEGER, CURRENCY_SYMBOL TEXT, CURRENCY_TYPE TEXT);
         CREATE TABLE CHECKINGACCOUNT_V1 (TRANSID INTEGER PRIMARY KEY, ACCOUNTID INTEGER, TOACCOUNTID INTEGER, PAYEEID INTEGER, TRANSCODE TEXT, TRANSAMOUNT REAL, TOTRANSAMOUNT REAL, STATUS TEXT, TRANSACTIONNUMBER TEXT, NOTES TEXT, CATEGID INTEGER, TRANSDATE TEXT, DELETEDTIME TEXT);
         CREATE TABLE PAYEE_V1 (PAYEEID INTEGER PRIMARY KEY, PAYEENAME TEXT, CATEGID INTEGER);
         CREATE TABLE CATEGORY_V1 (CATEGID INTEGER PRIMARY KEY, CATEGNAME TEXT, ACTIVE INTEGER, PARENTID INTEGER);",
    )
    .expect("schéma scaffoldingu (doc 1019 §3)");
}

/// Postaví syntetickú `.mmb` a vráti jej **bajty** (upload ich nesie telom).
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
            "INSERT INTO CURRENCYFORMATS_V1 (CURRENCYID, CURRENCYNAME, SCALE, CURRENCY_SYMBOL, CURRENCY_TYPE) VALUES (1, 'Euro', 2, 'EUR', 'Fiat')",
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

/// Počet riadkov projekčnej tabuľky (priamo v úložni, nie cez REST).
fn projection_rows(shared: &SharedStore, sql: &str) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, [], |row| row.get::<_, i64>(0))
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// (a) deklarácia: ROUTES + REST_RIGHTS (stráže `wi203_*`/`m131_*` to držia
//     globálne, tu je lokálna poistka, že routa naozaj patrí do modulu)
// ---------------------------------------------------------------------------

#[test]
fn wi251_deklarovana_v_routes_a_rights() {
    let path = "/m/finance/books/{b}/import/preview";
    assert!(
        ROUTES.iter().any(|(p, m)| *p == path && *m == axum::http::Method::POST),
        "`ROUTES` musí obsahovať POST {path}"
    );
    assert!(
        REST_RIGHTS
            .iter()
            .any(|r| r.path == path && r.method == "POST"),
        "`REST_RIGHTS` musí obsahovať POST {path} (stráž m131)"
    );
}

// ---------------------------------------------------------------------------
// (a) 200 + náhľad pre syntetickú `.mmb`
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi251_mmb_nahlad_200_detekcia_a_preview() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi251-owner").await;
    let dir = tmp_dir("mmb-ok");
    let bytes = scaffold_mmb_bytes(&dir, "scaffold");

    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/preview"),
        Some(&token),
        bytes,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "náhľad .mmb: {resp}");
    assert_eq!(resp["detected_format"], "mmb", "detekcia magic SQLite: {resp}");
    assert_eq!(resp["book_id"], book_id, "kniha sa vráti späť");
    assert_eq!(resp["limit_bytes"], MAX_IMPORT_BYTES as u64, "strop routy v odpovedi");
    let batch = resp["batch"].as_str().unwrap_or_default();
    assert_eq!(batch.len(), 36, "batch je uuid v4: {batch}");

    let preview = &resp["preview"];
    assert_eq!(preview["batch"], batch, "náhľad nesie tú istú dávku");
    assert_eq!(preview["db_version"], 19, "verzia DB zo scaffholdingu");
    // počty za zdrojovou tabuľkou — dôkaz, že išlo o skutočné SELECT
    let counts = preview["counts"].as_array().expect("counts je pole");
    let txn = counts
        .iter()
        .find(|c| c["source_table"] == "CHECKINGACCOUNT_V1")
        .unwrap_or_else(|| panic!("počet transakcií chýba: {counts:?}"));
    assert_eq!(txn["total"], 2, "dve transakcie v scaffholdingu: {txn}");
    assert!(
        !preview["map_records"].as_array().unwrap().is_empty(),
        "mapovacie záznamy sú súčasťou náhľadu"
    );
    assert_eq!(preview["category_model"], "parentid", "model kategórií zo scaffholdingu");
    // tuple polia sú v JSON **menovité objekty**, nie anonymné dvojice
    let named = preview["never_executed_counts"].as_array().unwrap();
    for item in named {
        assert!(
            item.get("name").is_some() && item.get("count").is_some(),
            "{{name,count}} objekt: {item}"
        );
    }
}

// ---------------------------------------------------------------------------
// (g) náhľad NEZAPÍŠE — log ani projekcia sa nezmenia
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi251_nahlad_nezapise_log_ni_projekciu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi251-nowrite").await;
    // účet cez REST, aby `fin_account` bola nenulová a porovnanie malo cenu
    let (created, _) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(&token),
        Some(json!({"name":"Základný účet","type":"checking","currency":"EUR","initial_balance":"100.00"})),
    )
    .await;
    assert_eq!(created, StatusCode::CREATED, "účet: {created}");

    let dir = tmp_dir("nowrite");
    let bytes = scaffold_mmb_bytes(&dir, "scaffold");

    let records_before = shared.lock().unwrap().record_count().unwrap();
    let accounts_before = projection_rows(&shared, "SELECT COUNT(1) FROM fin_account");
    let txns_before = projection_rows(&shared, "SELECT COUNT(1) FROM fin_transaction");
    assert!(accounts_before > 0, "projekcia má účet, porovnanie má cenu");

    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/preview"),
        Some(&token),
        bytes.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "náhľad: {resp}");
    let batch1 = resp["batch"].as_str().unwrap_or_default().to_string();
    // druhý raz — násobné volanie tiež nesmie nič zapísať
    let (status2, resp2) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/preview"),
        Some(&token),
        bytes,
    )
    .await;
    assert_eq!(status2, StatusCode::OK, "druhý náhľad: {status2}");
    let batch2 = resp2["batch"].as_str().unwrap_or_default().to_string();
    assert!(
        !batch1.is_empty() && !batch2.is_empty(),
        "náhľad vracia dávku: {resp}/{resp2}"
    );

    let records_after = shared.lock().unwrap().record_count().unwrap();
    assert_eq!(
        records_before, records_after,
        "log nesmie pribrať ani jeden záznam (žiadny fin.op)"
    );
    assert_eq!(
        projection_rows(&shared, "SELECT COUNT(1) FROM fin_account"),
        accounts_before,
        "projekcia účtov sa nemení"
    );
    assert_eq!(
        projection_rows(&shared, "SELECT COUNT(1) FROM fin_transaction"),
        txns_before,
        "projekcia transakcií sa nemení"
    );
    // dočasný súbor uploadu sa maže — upload nenecháva stopu v /tmp.
    // Počítame **len súbory tejto testovej dávky** (náhľad vracia `batch`,
    // handler menuje temp súbor `myhsn-wi251-<batch>.mmb`) — glob
    // `myhsn-wi251-*.mmb` by zachytil dočasné súbory iných testov, ktoré
    // bežia paralelne v rovnakom binárnom cieľe (flaky 2026-11-29, pipe 4371).
    let mine = [format!("myhsn-wi251-{batch1}.mmb"), format!("myhsn-wi251-{batch2}.mmb")];
    let leftovers = std::fs::read_dir(std::env::temp_dir())
        .expect("dočasný adresár")
        .flatten()
        .filter(|e| mine.iter().any(|m| e.file_name().to_string_lossy() == **m))
        .count();
    assert_eq!(leftovers, 0, "dočasné súbory uploadu musia byť zmazané");
}

// ---------------------------------------------------------------------------
// textové importy: CSV / QIF / OFX / XML sú napojené (žiadny nový parser)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi251_textove_formaty_csv_qif_ofx_xml() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi251-text").await;
    let route = format!("/m/finance/books/{book_id}/import/preview");

    let csv = "Date,Payee,Amount,Category\n2026-01-05,Bakery,-12.50,Food\n2026-01-06,Employer,1500.00,Income\n";
    let (status, resp) = call_raw(&app, &route, Some(&token), csv.as_bytes().to_vec()).await;
    assert_eq!(status, StatusCode::OK, "csv: {resp}");
    assert_eq!(resp["detected_format"], "csv");
    assert_eq!(resp["preview"]["total_rows"], 2, "csv náhľad: {resp}");

    let qif = "!Type:Bank\nD12/31/2025\nT-1250.00\nPBakery\nLFood:ranné\nN101\n^\n";
    let (status, resp) = call_raw(&app, &route, Some(&token), qif.as_bytes().to_vec()).await;
    assert_eq!(status, StatusCode::OK, "qif: {resp}");
    assert_eq!(resp["detected_format"], "qif");
    assert_eq!(resp["preview"]["qif_type"], "Bank", "qif typ z !Type:");
    assert_eq!(resp["preview"]["total_records"], 1, "qif náhľad: {resp}");

    let ofx = "OFXHEADER:100\nDATA:OFX SGML\nSECURITY:NONE\nENCODING:UTF-8\nVERSION:100\n\
               OLDFILEUID:NONE\nNEWFILEUID:NONE\n\n<OFX>\n<BANKMSGSRSV1>\n<STMTTRNRQ>\n<TRNUID>1001\n\
               <STMTRS>\n<CURDEF>\n<CURSYM>EUR\n</CURDEF>\n<BANKTRANLIST>\n\
               <STMTTRN>\n<TRNTYPE>CREDIT\n<DTSTART>20260102\n<TRNAMT>1500.00\n<FITID>OFX-A1\n\
               <NAME>Employer\n</STMTTRN>\n</BANKTRANLIST>\n<LEDGERBAL>\n<BALAMT>1000.00\n\
               <DTBUSPNT>20260131\n</LEDGERBAL>\n</STMTRS>\n</STMTTRNRQ>\n</BANKMSGSRSV1>\n</OFX\n";
    let (status, resp) = call_raw(&app, &route, Some(&token), ofx.as_bytes().to_vec()).await;
    assert_eq!(status, StatusCode::OK, "ofx: {resp}");
    assert_eq!(resp["detected_format"], "ofx");
    assert_eq!(resp["preview"]["format"], "SGML", "ofx formát hlásený menovito");
    assert_eq!(resp["preview"]["total_records"], 1, "ofx náhľad: {resp}");

    let xml = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
               <Workbook xmlns:ss=\"urn:schemas-microsoft-com:office:spreadsheet\">\n\
               <Worksheet ss:Name=\"Sheet1\">\n<Table>\n\
               <Row><Cell><Data ss:Type=\"String\">DATE</Data></Cell><Cell><Data ss:Type=\"String\">AMOUNT</Data></Cell><Cell><Data ss:Type=\"String\">CATEGORY</Data></Cell></Row>\n\
               <Row><Cell><Data ss:Type=\"String\">2026-07-01</Data></Cell><Cell><Data ss:Type=\"Number\">1.00</Data></Cell><Cell><Data ss:Type=\"String\">Income</Data></Cell></Row>\n\
               </Table>\n</Worksheet>\n</Workbook>\n";
    let (status, resp) = call_raw(&app, &route, Some(&token), xml.as_bytes().to_vec()).await;
    assert_eq!(status, StatusCode::OK, "xml: {resp}");
    assert_eq!(resp["detected_format"], "xml");
    assert_eq!(resp["preview"]["total_rows"], 1, "xml náhľad: {resp}");
}

// ---------------------------------------------------------------------------
// (c) neznámy formát = `import_format_unknown` s detected=unknown
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi251_neznamy_format_400_import_format_unknown() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi251-unknown").await;

    // ani magic, ani platný UTF-8 text — netvrdíme, že to je «poškodené CSV»
    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/preview"),
        Some(&token),
        vec![0xff, 0xfe, 0x00, 0x01, 0x80, 0x81],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "neznámy formát: {resp}");
    assert_eq!(resp["code"], "import_format_unknown", "menovitý kód: {resp}");
    assert!(
        resp["error"]
            .as_str()
            .unwrap_or_default()
            .contains("detected=unknown"),
        "karta žiada detected=unknown v odpovedi: {resp}"
    );
}

// ---------------------------------------------------------------------------
// (d) poškodený `.mmb` = `import_file_unreadable` (žiadna panika)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi251_poskodena_mmb_400_import_file_unreadable() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi251-damaged").await;
    let route = format!("/m/finance/books/{book_id}/import/preview");

    // magic platný, zvyšok súboru je garbage → SQLite / integrity_check zlyhá
    let mut broken = b"SQLite format 3\0".to_vec();
    broken.extend_from_slice(&[0xabu8; 8192]);
    let (status, resp) = call_raw(&app, &route, Some(&token), broken).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "poškodená .mmb: {resp}");
    assert_eq!(resp["code"], "import_file_unreadable", "menovitý kód: {resp}");

    // skrátená fixtúra: magic + prvých 64 bajty platnej DB, bez zvyšku
    let dir = tmp_dir("damaged");
    let mut truncated = scaffold_mmb_bytes(&dir, "scaffold");
    truncated.truncate(64);
    let (status2, resp2) = call_raw(&app, &route, Some(&token), truncated).await;
    assert_eq!(
        status2,
        StatusCode::BAD_REQUEST,
        "skrátená .mmb: {resp2}"
    );
    assert_eq!(
        resp2["code"],
        "import_file_unreadable",
        "skrátená .mmb má menovitý kód: {resp2}"
    );
}

// ---------------------------------------------------------------------------
// (e) bez práva = 403 `not_manager`; nečlen = 404 `book_not_found`
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi251_reader_403_not_manager_a_neclen_404() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner_token) = create_book_as(&app, &shared, "wi251-rights-owner").await;
    let reader_token = add_member(&app, &shared, &owner_token, &book_id, "wi251-reader", "reader").await;
    let accountant_token =
        add_member(&app, &shared, &owner_token, &book_id, "wi251-accountant", "accountant").await;
    let (_stranger, stranger_token) = make_session(&shared, "wi251-stranger", &[&seed_for("wi251-stranger")]);

    let dir = tmp_dir("rights");
    let bytes = scaffold_mmb_bytes(&dir, "scaffold");
    let route = format!("/m/finance/books/{book_id}/import/preview");

    for (who, token) in [("reader", &reader_token), ("accountant", &accountant_token)] {
        let (status, resp) = call_raw(&app, &route, Some(token), bytes.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{who} nesmie náhľad importu: {resp}");
        assert_eq!(resp["code"], "not_manager", "slovná zásoba modulu: {resp}");
    }

    // nečlen: existenciu cudzej knihy netvrdíme ani nepopierame
    let (status, resp) = call_raw(&app, &route, Some(&stranger_token), bytes.clone()).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "nečlen: {resp}");
    assert_eq!(resp["code"], "book_not_found", "slovná zásoba modulu: {resp}");

    // Vlastník aj Správca áno — matica `import_preview`
    let manager_token = add_member(&app, &shared, &owner_token, &book_id, "wi251-manager", "manager").await;
    for (who, token) in [("owner", &owner_token), ("manager", &manager_token)] {
        let (status, resp) = call_raw(&app, &route, Some(token), bytes.clone()).await;
        assert_eq!(status, StatusCode::OK, "{who} smie náhľad importu: {resp}");
        assert_eq!(resp["detected_format"], "mmb");
    }

    // bez tokena = 401 (modul nikdy nečíta knihu bez relácie)
    let (status, _) = call_raw(&app, &route, None, bytes).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "bez relácie: {status}");
}

// ---------------------------------------------------------------------------
// (f) neexistujúca kniha = 404
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi251_neexistujuca_kniha_404_book_not_found() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_acc, token) = make_session(&shared, "wi251-nobody", &[&seed_for("wi251-nobody")]);
    // platné UUID, ktoré nikto nevytvoril
    let (status, resp) = call_raw(
        &app,
        "/m/finance/books/2f7f4a37-8ad3-4f6d-9f2b-6a0f2b9b7c31/import/preview",
        Some(&token),
        b"Date,Amount\n2026-01-01,1.00\n".to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "neexistujúca kniha: {resp}");
    assert_eq!(resp["code"], "book_not_found", "menovitý kód: {resp}");
}

// ---------------------------------------------------------------------------
// (b) 413: stráž routy (`import_file_too_large`) a vrstva (`payload_too_large`)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi251_nad_stropom_routy_413_import_file_too_large() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi251-big").await;
    // o kúsok NAD stropom routy, ale POD transportným stropom → rozhoduje route
    let body = vec![0u8; MAX_IMPORT_BYTES + 1024];
    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/preview"),
        Some(&token),
        body,
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "nad stropom routy: {resp}");
    assert_eq!(resp["code"], "import_file_too_large", "menovitý kód: {resp}");
    assert_eq!(
        resp["limit_bytes"],
        MAX_IMPORT_BYTES as u64,
        "obálka hlási strop routy, nie globálne číslo"
    );
}

#[tokio::test]
async fn wi251_nad_transportnym_stropom_413_payload_too_large() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi251-huge").await;
    // nad transportným stropom → telo odmietne limitná vrstva skôr než handler
    let body = vec![0u8; IMPORT_TRANSPORT_LIMIT_BYTES + 1024];
    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/preview"),
        Some(&token),
        body,
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "nad transportným stropom: {resp}");
    assert_eq!(resp["code"], "payload_too_large", "kód limitnej vrstvy (WI 95): {resp}");
    assert_eq!(
        resp["limit_bytes"],
        IMPORT_TRANSPORT_LIMIT_BYTES as u64,
        "vrstva hlási strop TÉTO routy, nie globálny"
    );
}

/// Globálny strop (2 MiB) sa **nezvyšuje** — na tejto route ho nahrádza
/// strop routy. Test drží obe strany: 3 MiB tu prejde, 3 MiB na inej route
/// (`/m/finance/books`, JSON) nie.
#[tokio::test]
async fn wi251_3mib_upload_na_tuto_routu_nieje_413() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi251-3mib").await;

    let mut csv = String::from("Date,Payee,Amount,Category,Notes\n");
    while csv.len() < 3 * 1024 * 1024 {
        // (3 MiB: nad globálnym stropom 2 MiB, pod stropom routy 32 MiB)
        csv.push_str("2026-01-05,Bakery,-12.50,Food,poznámka-3mib-regresny-test\n");
    }
    assert!(csv.len() > node::api::GLOBAL_BODY_LIMIT_BYTES);

    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/preview"),
        Some(&token),
        csv.into_bytes(),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "3 MiB je pod stropom routy (32 MiB), globálny 2 MiB tu neplatí: {}",
        resp["detected_format"]
    );
    assert_eq!(resp["detected_format"], "csv");

    // a ten istý objem na bežnej route: globálny strop ostáva na 2 MiB
    let (status2, resp2) = call(
        &app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        Some(json!({"name": "x".repeat(3 * 1024 * 1024), "template": "empty"})),
    )
    .await;
    assert_eq!(
        status2,
        StatusCode::PAYLOAD_TOO_LARGE,
        "globálny strop sa nezvyšuje: {resp2}"
    );
    assert_eq!(resp2["code"], "payload_too_large");
    assert_eq!(
        resp2["limit_bytes"],
        node::api::GLOBAL_BODY_LIMIT_BYTES as u64,
        "ostatné routy hlásia globálny strop"
    );
}

// ---------------------------------------------------------------------------
// prázdne telo je menovitá chyba, nie 200 s prázdny náhľad
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi251_prazdne_telo_400_import_empty_body() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi251-empty").await;
    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/preview"),
        Some(&token),
        Vec::new(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "prázdne telo: {resp}");
    assert_eq!(resp["code"], "import_empty_body", "menovitý kód: {resp}");
}
