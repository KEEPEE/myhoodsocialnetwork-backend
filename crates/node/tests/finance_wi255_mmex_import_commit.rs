#![cfg(feature = "module-finance")]
//! **WI 255 (F19d, D-144):** REST `POST /m/finance/books/{b}/import/commit`
//! — tenká brána nad write-knižnicou `finance::mmex_import::import_mmb`
//! (WI 250). Testy sú **cez REST** (dispatch celého routeru), nie cez
//! knižnicu — knižnicu strážia `wi250_*` v `mmex_mapping.rs`.
//!
//! Povinné stráže (mená doslovne z karty):
//! * `wi255_commit_ruta_zapise_ucty_kategorie_prijemcov_transakcie`
//! * `wi255_druhy_commit_tejs_isteho_suboru_nula_riadkov_v_ziadnej_tabulke`
//! * `wi255_commit_zlyhany_rollback_nezanecha_polozapisane_data`
//! * `wi255_commit_vyzaduje_managera` — piny na menovité kódy: nečlen 404
//!   `book_not_found`, member/reader 403 `not_manager` (D-64, nikdy `>=400`)
//! * `wi255_commit_prazdny_subor_a_nadmerny_subor_hlasia_menovito`
//!   (`import_empty_body` / `import_file_too_large` so počtom bajtov)
//!
//! Suchý beh na rute commit **nie je** (dry-run zostáva na rute
//! `import/preview`, WI 251, kde ho strážia `wi251_*`), preto podmienená
//! stráž `wi255_commit_nezapise_db_sa_nezmeni_pri_dry_run` nie je aplikovateľná.
//!
//! **Syntetické vstupy (D-134):** `.mmb` stavaná testom cez rusqlite —
//! **NIE je to MMEX-om vygenerované** (WI 216: všetkých 8 slotov manifestu
//! sú prázdnych). Názvy tabuliek/stĺpcov z opisu formátu doc 1019 §3.
//! Clean-room D-104: kód MMEX som nečítal.
//!
//! Žiadny `or_else`/`unwrap_or` pri čítaní výsledkov (WI 235).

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

// --- helpery (vzor `finance_wi251_mmex_import_preview.rs`) ------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi255-test-media")),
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

/// Volanie s **raw telom** (upload `.mmb`, nie JSON).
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
    assert_eq!(status, StatusCode::CREATED, "member {username} ({role}): {body}");
    token
}

// --- syntetická `.mmb` (scaffholding, NIE MMEX fixtura — D-134, WI 216) -----
// **Nie je to MMEX-om vygenerované:** DB postavil tento test cez rusqlite;
// názvy tabuliek/stĺpcov pochádzajú z opisu formátu doc 1019 §3.

fn tmp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("myhsn-wi255-{tag}-{}", std::process::id()));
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

/// Štandardná fixtúra: 1 účet (EUR scale 2), 1 kategória, 1 príjemca,
/// 2 transakcie (Deposit + Withdrawal) → 5 operácií plánu.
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

/// Fixtúra so **dvojicou účtov s rovnakým názvom** — plán to prepustí,
/// brána/matica (`gate_op`) to odmietne až v transakcii → rollback.
/// (Rovnaký trigger ako `wi250_rollback_*` v `mmex_mapping.rs`.)
fn duplicate_account_mmb_bytes(dir: &Path, tag: &str) -> Vec<u8> {
    let path = dir.join(format!("{tag}-dup.mmb"));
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
        conn.execute_batch(
            "INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, CURRENCYID, INITIALBAL) VALUES (10, 'Raz', 'Checking', 'Open', 1, 10.0);
             INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, CURRENCYID, INITIALBAL) VALUES (11, 'Raz', 'Term', 'Open', 1, 20.0);",
        )
        .expect("duplicitný názov účtu");
        conn.execute_batch("PRAGMA user_version = 19;").expect("user_version");
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").ok();
    }
    std::fs::read(&path).expect("bajty scaffholdingu")
}

/// Počty riadkov vo **VŠETKÝCH** zapísaných tabuľkách: projekcia +
/// idempotenčný marker + log. Dôkaz idempotencie a rollbacku sa meria
/// na týchto počtoch (karta (4)/(5)).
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

// ---------------------------------------------------------------------------
// (a) deklarácia: ROUTES + REST_RIGHTS (globálne stráže `wi203_*`/`m131_*`,
//     tu lokálna poistka)
// ---------------------------------------------------------------------------

#[test]
fn wi255_deklarovana_v_routes_a_rights() {
    let path = "/m/finance/books/{b}/import/commit";
    assert!(
        ROUTES.iter().any(|(p, m)| *p == path && *m == axum::http::Method::POST),
        "`ROUTES` musí obsahovať POST {path}"
    );
    assert!(
        REST_RIGHTS
            .iter()
            .any(|s| s.path == path && s.method == "POST"),
        "`REST_RIGHTS` musí obsahovať POST {path}"
    );
}

// ---------------------------------------------------------------------------
// (b) WRITE cez REST: účty, kategórie, príjemcovia, transakcie
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi255_commit_ruta_zapise_ucty_kategorie_prijemcov_transakcie() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi255-write").await;
    let dir = tmp_dir("write");
    let bytes = scaffold_mmb_bytes(&dir, "scaffold");

    let pred = table_counts(&shared);
    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        bytes.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "commit platnej .mmb: {resp}");
    assert_eq!(resp["detected_format"], "mmb");
    assert!(resp["applied"].as_u64().expect("applied") > 0, "niečo sa musí aplikovať: {resp}");
    assert_eq!(resp["skipped_already_applied"], 0, "prvý commit nič nepreskakuje: {resp}");
    assert_eq!(resp["per_table"]["fin_account"], 1, "účet: {resp}");
    assert_eq!(resp["per_table"]["fin_category"], 1, "kategória: {resp}");
    assert_eq!(resp["per_table"]["fin_payee"], 1, "príjemca: {resp}");
    assert_eq!(resp["per_table"]["fin_transaction"], 2, "transakcie: {resp}");
    assert!(
        resp["file_fingerprint"]
            .as_str()
            .is_some_and(|f| f.len() == 64),
        "audit fingerprint (blake3 hex) v odpovedi: {resp}"
    );

    // skutočné počty v úložni zodpovedajú odpovedi (per tabuľka)
    let po = table_counts(&shared);
    assert_eq!(po.0 - pred.0, 1, "fin_account +1");
    assert_eq!(po.1 - pred.1, 1, "fin_category +1");
    assert_eq!(po.2 - pred.2, 1, "fin_payee +1");
    assert_eq!(po.3 - pred.3, 2, "fin_transaction +2");
    assert!(po.4 > pred.4, "fin_applied_op marker pribudol");
    assert!(po.5 > pred.5, "records (ledger kanál) pribudli — audit stopa existuje");
}

// ---------------------------------------------------------------------------
// (c) IDEMPOTENCIA: druhý commit toho istého súboru = 0 nových riadkov
//     v KAŽDEJ tabuľke (fin_* + fin_applied_op + records)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi255_druhy_commit_tejs_isteho_suboru_nula_riadkov_v_ziadnej_tabulke() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi255-idem").await;
    let dir = tmp_dir("idem");
    let bytes = scaffold_mmb_bytes(&dir, "scaffold");

    let route = format!("/m/finance/books/{book_id}/import/commit");
    let (status1, resp1) = call_raw(&app, &route, Some(&token), bytes.clone()).await;
    assert_eq!(status1, StatusCode::OK, "prvý commit: {resp1}");
    let ops = resp1["ops_total"].as_u64().expect("ops_total");
    assert!(ops > 0);

    let medzicasm = table_counts(&shared);
    let (status2, resp2) = call_raw(&app, &route, Some(&token), bytes.clone()).await;
    assert_eq!(status2, StatusCode::OK, "druhý commit tej istej .mmb: {resp2}");
    assert_eq!(resp2["applied"], 0, "druhý commit nesmie aplikovať ani jednu operáciu: {resp2}");
    assert_eq!(
        resp2["skipped_already_applied"], ops,
        "všetky operácie preskočené cez marker `fin_applied_op` (D-35): {resp2}"
    );

    // DOSLOVNÝ dôkaz hustoty: nula nových riadkov v každej tabuľke
    let po = table_counts(&shared);
    assert_eq!(po, medzicasm, "druhý commit: počty per tabuľka MUSIA ostať identické");
}

// ---------------------------------------------------------------------------
// (d) ROLLBACK: zlyhaný commit nenechá polozapísané dáta (počty pred/po)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi255_commit_zlyhany_rollback_nezanecha_polozapisane_data() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi255-rollback").await;
    let dir = tmp_dir("rollback");
    let bytes = duplicate_account_mmb_bytes(&dir, "dup");

    let pred = table_counts(&shared);
    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        bytes,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "zlyhaný commit: {resp}");
    // menovitý kód z knižnice (D-64): brána chytí duplicitný názov skôr
    // než UNIQUE v projekcii — oboje je menovitý kód, žiadne číselné fallbacky
    assert_eq!(
        resp["code"], "import_op_gate_rejected",
        "menovitý kód rollbacku: {resp}"
    );
    let po = table_counts(&shared);
    assert_eq!(
        pred, po,
        "rollback: fin_account/fin_category/fin_payee/fin_transaction/fin_applied_op/records pred a po identické — žiadne polozapísané dáta"
    );
}

// ---------------------------------------------------------------------------
// (e) ROĽA fail-closed: piny na MENOVITÉ kódy (D-64; WI 203 probe → 401)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi255_commit_vyzaduje_managera() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner_token) = create_book_as(&app, &shared, "wi255-rights-owner").await;
    let member_token = add_member(&app, &shared, &owner_token, &book_id, "wi255-member", "member").await;
    let reader_token = add_member(&app, &shared, &owner_token, &book_id, "wi255-reader", "reader").await;
    let accountant_token =
        add_member(&app, &shared, &owner_token, &book_id, "wi255-accountant", "accountant").await;
    let (_stranger, stranger_token) =
        make_session(&shared, "wi255-stranger", &[&seed_for("wi255-stranger")]);

    let dir = tmp_dir("rights");
    let bytes = scaffold_mmb_bytes(&dir, "scaffold");
    let route = format!("/m/finance/books/{book_id}/import/commit");

    // nečlen: existenciu cudzej knihy netvrdíme → 404 `book_not_found`
    let (status, resp) = call_raw(&app, &route, Some(&stranger_token), bytes.clone()).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "nečlen: {resp}");
    assert_eq!(resp["code"], "book_not_found", "slovná zásoba modulu: {resp}");

    // member/reader/accountant: 403 `not_manager` (nikdy iný kód)
    for (who, token) in [
        ("member", &member_token),
        ("reader", &reader_token),
        ("accountant", &accountant_token),
    ] {
        let (status, resp) = call_raw(&app, &route, Some(token), bytes.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{who} nesmie commit importu: {resp}");
        assert_eq!(resp["code"], "not_manager", "slovná zásoba modulu: {resp}");
    }

    // Vlastník + Správca áno (matica `import_commit`)
    let manager_token =
        add_member(&app, &shared, &owner_token, &book_id, "wi255-manager", "manager").await;
    for (who, token) in [("owner", &owner_token), ("manager", &manager_token)] {
        let (status, resp) = call_raw(&app, &route, Some(token), bytes.clone()).await;
        assert_eq!(status, StatusCode::OK, "{who} smie commit importu: {resp}");
        assert_eq!(resp["detected_format"], "mmb");
    }

    // bez relácie = 401 (probe routy, WI 203: 401/403, NIE 404)
    let (status, _) = call_raw(&app, &route, None, bytes).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "bez relácie: {status}");
}

// ---------------------------------------------------------------------------
// (f) prázdny / nadmerný súbor: menovité kódy so počtom bajtov
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi255_commit_prazdny_subor_a_nadmerny_subor_hlasia_menovito() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi255-limits").await;
    let route = format!("/m/finance/books/{book_id}/import/commit");

    // prázdne telo → 400 `import_empty_body`
    let (status, resp) = call_raw(&app, &route, Some(&token), Vec::new()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "prázdne telo: {resp}");
    assert_eq!(resp["code"], "import_empty_body", "menovitý kód: {resp}");

    // o kúsok NAD stropom routy, ale POD transportným stropom → rozhoduje
    // route → 413 `import_file_too_large` + limit + POČET BAJTOV v správe
    let oversize = MAX_IMPORT_BYTES + 1024;
    let (status, resp) = call_raw(&app, &route, Some(&token), vec![0u8; oversize]).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "nad stropom routy: {resp}");
    assert_eq!(resp["code"], "import_file_too_large", "menovitý kód: {resp}");
    assert_eq!(
        resp["limit_bytes"],
        MAX_IMPORT_BYTES as u64,
        "obálka hlási strop routy (32 MiB), nie globálne číslo ani TOML 64 MiB"
    );
    let msg = resp["error"].as_str().unwrap_or_default();
    assert!(
        msg.contains(&oversize.to_string()),
        "správa nesie POČET bajtov uploadu ({oversize}): {resp}"
    );

    // nad transportným stropom → limitná vrstva (WI 95), iný kód
    let (status, resp) = call_raw(
        &app,
        &route,
        Some(&token),
        vec![0u8; IMPORT_TRANSPORT_LIMIT_BYTES + 1024],
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "nad transportným stropom: {resp}");
    assert_eq!(resp["code"], "payload_too_large", "kód limitnej vrstvy (WI 95): {resp}");
}

// ---------------------------------------------------------------------------
// (g) recognizeľný ale nezapísateľný formát: menovitý kód, nie tichý 200
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi255_commit_csv_hlasia_import_format_unsupported_a_db_sa_nezmeni() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi255-csv").await;
    let pred = table_counts(&shared);
    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        b"Datum;Suma;Prijemca\n2026-01-01;-10,00;Albert\n".to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "csv na commit rute: {resp}");
    assert_eq!(resp["code"], "import_format_unsupported", "menovitý kód: {resp}");
    assert!(
        resp["error"].as_str().unwrap_or_default().contains("csv"),
        "odpoveď hovorí, čo bolo rozpoznané: {resp}"
    );
    let po = table_counts(&shared);
    assert_eq!(pred, po, "odmietnutý formát nezanechá žiadny zápis");
}

// ===========================================================================
// **WI 347 (G5b): import štítkov (TAG_V1/TAGLINK_V1 → fin_tag/fin_tx_tag).**
//
// Stráže karty (mená doslovne):
// * `wi347_commit_full_v19_zapise_stitky_a_vazby_presne` — fixtúra
//   `full_v19.mmb`: 3 štítky, 3 väzby; 2 väzby `REFTYPE='TransactionSplit'`
//   sú HLÁSENÉ menovito (`not_imported`), nie zapísané: `fin_tx_tag`
//   kľučuje (book_id, tx_id, tag_id) a riadok splitu vlastný `tx_id` nemá
//   (`fin_tx_split` kľučuje (book_id, tx_id, split_id), splits.rs:77).
//   Namerané na fixtúre: obe split-väzby visia na riadkoch TEJ ISTEJ
//   hlavičky 1796235696459603 a nesú dva RÔZNE štítky ('praca', 'dovolenka')
//   — pripnúť ich na hlavičku by ticho zmenilo význam (štítok by platil
//   pre celú transakciu). Schému meniť nemožno (D-100) → menovité varovanie.
// * `wi347_druhy_commit_full_v19_nula_novych_riadkov` — re-import: 0 nových
//   riadkov v `fin_tag`, `fin_tx_tag`, `fin_applied_op` ani `records`.
// * `wi347_undo_full_v19_odstrani_stitky_pouzivatelsky_stoji` — undo zmaže
//   presne štítky/väzby dávky; používateľský štítok vytvorený PRED importom
//   žije ďalej (svoj `tag_id` aj meno).
// * `wi347_stitok_s_medzerou_menovite_varovanie_a_ziadny_zapis` — meno,
//   ktoré doména odmieta (tags.rs:83), je menovité varovanie v reporte;
//   pre neho nevznikne nič, zvyšok importu neublížený.
// * `wi347_neaktivny_stitok_pravidlo_vypnutia_a_undo` — `ACTIVE=0` ide
//   doménovým pravidlom `tag_update active:false` (druhý koš v doméne
//   nie je, D-37); väzby na neaktívny štítok zostávajú (MMEX ich zachováva,
//   brána zakazuje len NOVÉ pripojenie) a undo invertuje aj vypnutie.
//
// Počty sú `assert_eq!`, nikdy `>=` (anti-vzor WI 369). Clean-room D-104:
// MMEX názvy len v tomto súbore s `mmex` v názve; kód MMEX čítaný nebol.
// ===========================================================================

fn fixture_bytes(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/mmex")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("fixtúra {path:?}: {e}"))
}

/// **full_v19.mmb v akcii, ktorú write-cesta dnes pripúšťa.** Karta žiada
/// test na `full_v19.mmb`; write-cesta odmieta MMEX typ účtu `Shares`
/// menovitým kódom `account_type_shares_unsupported` (WI 247 — tichá
/// premena na `investment` je zakázaná; rozhodnutie o Shares modeli
/// nerazí WI 347 a je mimo rozsah tejto karty, viď aj
/// `finance_wi369_mmex_fixture_parity.rs:441`). Test preto meria na kópii,
/// z ktorej je **práve tento jeden riadok účtu** vyradený — namerané na
/// fixtúre: `Shares` účet nemá **žiadnu** transakciu (0 riadkov
/// `CHECKINGACCOUNT_V1` ho referencuje) a všetky ciele štítkových väzieb
/// zostávajú. Test to istí dotazmi, aby posun vo fixtúre nezmizol ticho.
fn full_v19_no_shares_bytes(dir: &Path) -> Vec<u8> {
    let path = dir.join("full_v19-no-shares.mmb");
    std::fs::write(&path, fixture_bytes("full_v19.mmb")).expect("kópia fixtúry");
    {
        let conn = Connection::open(&path).expect("kópia full_v19");
        let n = conn
            .execute("DELETE FROM ACCOUNTLIST_V1 WHERE ACCOUNTTYPE = 'Shares'", [])
            .expect("vyňatie Shares účtu");
        assert_eq!(n, 1, "vo fixtúre je práve jeden účet typu 'Shares'");
        let refs: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM CHECKINGACCOUNT_V1 \
                 WHERE ACCOUNTID = 1796229945417843 OR TOACCOUNTID = 1796229945417843",
                [],
                |r| r.get(0),
            )
            .expect("referencie na Shares účet");
        assert_eq!(refs, 0, "Shares účet nesmie mať transakcie — inak by kópia mienila import");
        let tags: i64 = conn
            .query_row("SELECT COUNT(*) FROM TAG_V1", [], |r| r.get(0))
            .expect("TAG_V1");
        let links: i64 = conn
            .query_row("SELECT COUNT(*) FROM TAGLINK_V1", [], |r| r.get(0))
            .expect("TAGLINK_V1");
        assert_eq!((tags, links), (3, 5), "štítková časť fixtúry sa kópiou nezmenila");
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").ok();
    }
    std::fs::read(&path).expect("bajty kópie")
}

/// Počty (fin_tag, fin_tx_tag) pre knihu.
fn tag_counts(shared: &SharedStore, book_id: &str) -> (i64, i64) {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let q = |sql: &str| -> i64 {
        s.read_conn()
            .query_row(sql, rusqlite::params![book_id], |r| r.get::<_, i64>(0))
            .expect("počet riadkov štítkov")
    };
    (
        q("SELECT COUNT(*) FROM fin_tag WHERE book_id = ?1"),
        q("SELECT COUNT(*) FROM fin_tx_tag WHERE book_id = ?1"),
    )
}

fn tag_names(shared: &SharedStore, book_id: &str) -> Vec<String> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let mut stmt = s
        .read_conn()
        .prepare("SELECT name FROM fin_tag WHERE book_id = ?1 ORDER BY name")
        .expect("fin_tag");
    stmt.query_map(rusqlite::params![book_id], |r| r.get::<_, String>(0))
        .expect("názvy štítkov")
        .map(|r| r.expect("názov"))
        .collect()
}

/// Počty (fin_applied_op, records) — globálne, marker idempotencie + log.
fn applied_and_log(shared: &SharedStore) -> (i64, i64) {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let q = |sql: &str| -> i64 {
        s.read_conn()
            .query_row(sql, [], |r| r.get::<_, i64>(0))
            .expect("počet")
    };
    (
        q("SELECT COUNT(*) FROM fin_applied_op"),
        q("SELECT COUNT(*) FROM records"),
    )
}

async fn undo_batch(
    app: &axum::Router,
    book_id: &str,
    token: &str,
    batch: &str,
) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/import/undo"),
        Some(token),
        Some(json!({"batch_id": batch})),
    )
    .await
}

/// Syntetická `.mmb` **so štítkami** — scaffholding postavený testom
/// (D-134, NIE MMEX-om generovaný), názvy z opisu formátu doc 1019 §3.
/// Základ je ten istý čo `scaffold_mmb_bytes` (1 účet, 1 kategória,
/// 1 príjemca, 2 transakcie) plus `TAG_V1`/`TAGLINK_V1` s riadkami
/// zo parametra.
#[rustfmt::skip]
fn tag_scaffold_mmb_bytes(dir: &Path, tag: &str, tag_rows: &str, link_rows: &str) -> Vec<u8> {
    let path = dir.join(format!("{tag}-tags.mmb"));
    {
        let conn = Connection::open(&path).expect("scaffholding so štítkami");
        conn.execute_batch(
            "CREATE TABLE INFOTABLE_V1 (rid INTEGER PRIMARY KEY, key TEXT, value TEXT);
             CREATE TABLE ACCOUNTLIST_V1 (ACCOUNTID INTEGER PRIMARY KEY, ACCOUNTNAME TEXT, ACCOUNTTYPE TEXT, STATUS TEXT, CURRENCYID INTEGER, ACCESSINFO TEXT, INITIALBAL REAL, DELETEDTIME TEXT);
             CREATE TABLE CURRENCYFORMATS_V1 (CURRENCYID INTEGER PRIMARY KEY, CURRENCYNAME TEXT, SCALE INTEGER, CURRENCY_SYMBOL TEXT, CURRENCY_TYPE TEXT);
             CREATE TABLE CHECKINGACCOUNT_V1 (TRANSID INTEGER PRIMARY KEY, ACCOUNTID INTEGER, TOACCOUNTID INTEGER, PAYEEID INTEGER, TRANSCODE TEXT, TRANSAMOUNT REAL, TOTRANSAMOUNT REAL, STATUS TEXT, TRANSACTIONNUMBER TEXT, NOTES TEXT, CATEGID INTEGER, TRANSDATE TEXT, DELETEDTIME TEXT);
             CREATE TABLE PAYEE_V1 (PAYEEID INTEGER PRIMARY KEY, PAYEENAME TEXT, CATEGID INTEGER);
             CREATE TABLE CATEGORY_V1 (CATEGID INTEGER PRIMARY KEY, CATEGNAME TEXT, ACTIVE INTEGER, PARENTID INTEGER);
             CREATE TABLE TAG_V1 (TAGID INTEGER PRIMARY KEY, TAGNAME TEXT, ACTIVE INTEGER);
             CREATE TABLE TAGLINK_V1 (TAGLINKID INTEGER PRIMARY KEY, REFTYPE TEXT, REFID INTEGER, TAGID INTEGER);",
        )
        .expect("schéma so štítkami (doc 1019 §3)");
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
        conn.execute_batch(tag_rows).expect("riadky TAG_V1");
        conn.execute_batch(link_rows).expect("riadky TAGLINK_V1");
        conn.execute_batch("PRAGMA user_version = 19;").expect("user_version");
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").ok();
    }
    std::fs::read(&path).expect("bajty scaffholdingu so štítkami")
}

// --- 1) fixtúra: presné počty a mená ---------------------------------------

#[tokio::test]
async fn wi347_commit_full_v19_zapise_stitky_a_vazby_presne() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi347-full").await;
    assert_eq!(tag_counts(&shared, &book_id), (0, 0), "pred importom žiadne štítky");

    let dir = tmp_dir("wi347-full");
    let bytes = full_v19_no_shares_bytes(&dir);
    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        bytes,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "commit full_v19: {resp}");

    // Report importu POČÍTA zapísané štítky a väzby (karta). Namerané na
    // full_v19: TAG_V1 = 3 riadky, TAGLINK_V1 = 5 riadkov, z toho
    // 3× 'Transaction' (zapísané) a 2× 'TransactionSplit' (hlásené menovito).
    assert_eq!(resp["per_table"]["fin_account"], 13, "kópia má 13 účtov (14 minus Shares): {resp}");
    assert_eq!(resp["per_table"]["fin_tag"], 3, "počet zapísaných štítkov: {resp}");
    assert_eq!(resp["per_table"]["fin_tx_tag"], 3, "počet zapísaných väzieb: {resp}");
    assert_eq!(
        resp["not_imported"]["TAGLINK_V1_split_row"], 2,
        "tagy na riadku splitu náš model nevie vyjadriť — HLÁSENÉ, nie tiché: {resp}"
    );

    // projekcia: presne tie isté počty, nie `>=`
    assert_eq!(tag_counts(&shared, &book_id), (3, 3), "fin_tag/fin_tx_tag po commite");
    let names = tag_names(&shared, &book_id);
    assert_eq!(
        names,
        vec!["dovolenka", "praca", "stary_tag"],
        "názvy importovaných štítkov (zoradené)"
    );

    // každá väzba smeruje na existujúcu (živú) transakciu plánu
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let orphans: i64 = s
        .read_conn()
        .query_row(
            "SELECT COUNT(*) FROM fin_tx_tag t \
             WHERE t.book_id = ?1 AND NOT EXISTS ( \
               SELECT 1 FROM fin_transaction x \
               WHERE x.book_id = t.book_id AND x.tx_id = t.tx_id AND x.trashed_on IS NULL)",
            rusqlite::params![book_id],
            |r| r.get(0),
        )
        .expect("dotaz na osiroietené väzby");
    assert_eq!(orphans, 0, "každá importovaná väzba stojí na živej transakcii");
}

// --- 2) re-import: 0 nových riadkov v KAŽDEJ zapísanej tabuľke -------------

#[tokio::test]
async fn wi347_druhy_commit_full_v19_nula_novych_riadkov() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi347-idem").await;

    let dir = tmp_dir("wi347-idem");
    let bytes = full_v19_no_shares_bytes(&dir);
    let (status, first) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        bytes.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "prvý commit: {first}");
    assert!(first["applied"].as_i64().unwrap_or(0) > 0, "prvý commit zapisuje: {first}");

    let pred_tags = tag_counts(&shared, &book_id);
    let pred_applied = applied_and_log(&shared);
    assert_eq!(pred_tags, (3, 3), "po prvom commite 3 štítky, 3 väzby");

    let (status, second) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        bytes,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "druhý commit: {second}");
    assert_eq!(second["applied"], 0, "druhý commit nezapíše ani jednu operáciu: {second}");
    assert_eq!(
        second["skipped_already_applied"],
        second["ops_total"],
        "každá operácia preskočená cez marker (aj štítkové): {second}"
    );
    assert_eq!(
        tag_counts(&shared, &book_id),
        pred_tags,
        "0 nových riadkov v fin_tag ani fin_tx_tag"
    );
    assert_eq!(
        applied_and_log(&shared),
        pred_applied,
        "0 nových riadkov v fin_applied_op ani records"
    );
}

// --- 3) undo: zmaže štítky/väzby dávky, používateľský štítok prežije -------

#[tokio::test]
async fn wi347_undo_full_v19_odstrani_stitky_pouzivatelsky_stoji() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi347-undo").await;

    // používateľský štítok VYTVORENÝ PRED importom — undo sa ho nesmie
    // ani dotknúť (nie je súčasťou dávky)
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/tags"),
        Some(&token),
        Some(json!({"name": "moj_stitok"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "používateľský štítok: {resp}");
    let user_tag_id = resp["tag_id"].as_str().expect("tag_id").to_string();
    assert_eq!(tag_counts(&shared, &book_id), (1, 0), "pred importom len používateľský štítok");

    let dir = tmp_dir("wi347-undo");
    let bytes = full_v19_no_shares_bytes(&dir);
    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        bytes,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    let batch = resp["batch"].as_str().expect("batch").to_string();
    let ops_total = resp["ops_total"].as_i64().expect("ops_total");
    assert_eq!(tag_counts(&shared, &book_id), (4, 3), "po importe 3+1 štítok, 3 väzby");

    let (status, resp) = undo_batch(&app, &book_id, &token, &batch).await;
    assert_eq!(status, StatusCode::OK, "undo: {resp}");
    assert_eq!(
        resp["compensated"].as_i64().expect("compensated"),
        ops_total,
        "každá operácia dávky má kompenzáciu (aj tag_create/tag_attach): {resp}"
    );

    // importované štítky aj väzby sú preč, používateľský stojí so svojím id
    assert_eq!(tag_counts(&shared, &book_id), (1, 0), "undo zmaže presne štítky/väzby dávky");
    assert_eq!(tag_names(&shared, &book_id), vec!["moj_stitok"], "používateľský štítok prežil");
    // čítanie v bloku — guard zomrie pred ďalším `.await` (clippy
    // `await_holding_lock`: `std::Mutex` držaný cez await je defekt, nie štýl)
    let still: i64 = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.read_conn()
            .query_row(
                "SELECT COUNT(*) FROM fin_tag WHERE book_id = ?1 AND tag_id = ?2 AND active = 1",
                rusqlite::params![book_id, user_tag_id],
                |r| r.get(0),
            )
            .expect("dotaz na používateľský štítok")
    };
    assert_eq!(still, 1, "používateľský štítok má stále ten istý tag_id a je aktívny");

    // druhé undo = no-op (idempotencia kompenzácií, WI 300 T2)
    let (status, resp) = undo_batch(&app, &book_id, &token, &batch).await;
    assert_eq!(status, StatusCode::OK, "druhé undo: {resp}");
    assert_eq!(resp["compensated"], 0, "druhé undo nič nedelá: {resp}");
    assert_eq!(tag_counts(&shared, &book_id), (1, 0), "druhé undo nič nezmenilo");
}

// --- 4) meno mimo pravidiel domény = menovité varovanie, nič sa nezapíše ---

#[tokio::test]
async fn wi347_stitok_s_medzerou_menovite_varovanie_a_ziadny_zapis() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi347-name").await;
    let dir = tmp_dir("wi347-name");
    let bytes = tag_scaffold_mmb_bytes(
        &dir,
        "name",
        "INSERT INTO TAG_V1 (TAGID, TAGNAME, ACTIVE) VALUES (1, 'dovolenka', 1);
         INSERT INTO TAG_V1 (TAGID, TAGNAME, ACTIVE) VALUES (2, 'zly tag', 1);",
        "INSERT INTO TAGLINK_V1 (TAGLINKID, REFTYPE, REFID, TAGID) VALUES (10, 'Transaction', 1, 1);
         INSERT INTO TAGLINK_V1 (TAGLINKID, REFTYPE, REFID, TAGID) VALUES (11, 'Transaction', 2, 2);",
    );

    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        bytes,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "import s odmietnuteľným menom nesmie prasknúť: {resp}");

    // menovité varovanie (karta): meno mimo pravidiel tags.rs:83
    assert_eq!(
        resp["not_imported"]["TAG_V1_name_rejected"], 1,
        "'zly tag' (medzera) je menovité varovanie: {resp}"
    );
    // väzba na preskočený štítok je tiež menovitá, nie tichá
    assert_eq!(
        resp["not_imported"]["TAGLINK_V1_skipped_tag"], 1,
        "väzba na preskočený štítok je hlásená menovito: {resp}"
    );
    // pre odmietnuté meno nevznikne NIČ; platný štítok a zvyšok importu áno
    assert_eq!(resp["per_table"]["fin_tag"], 1, "zapísaný len platný štítok: {resp}");
    assert_eq!(resp["per_table"]["fin_tx_tag"], 1, "zapísaná len platná väzba: {resp}");
    assert_eq!(tag_counts(&shared, &book_id), (1, 1), "projekcia: len platný pár");
    assert_eq!(tag_names(&shared, &book_id), vec!["dovolenka"], "'zly tag' v knihe nie je");
    let pred = table_counts(&shared);
    assert_eq!(pred.0, 1, "účty importu ostali neporušené (1 účet)");
    assert_eq!(pred.3, 2, "transakcie importu ostali neporušené (2)");
}

// --- 5) ACTIVE=0 → doménové pravidlo vypnutia; undo invertuje aj vypnutie --

#[tokio::test]
async fn wi347_neaktivny_stitok_pravidlo_vypnutia_a_undo() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi347-inactive").await;
    let dir = tmp_dir("wi347-inactive");
    let bytes = tag_scaffold_mmb_bytes(
        &dir,
        "inactive",
        "INSERT INTO TAG_V1 (TAGID, TAGNAME, ACTIVE) VALUES (1, 'stary', 0);",
        "INSERT INTO TAGLINK_V1 (TAGLINKID, REFTYPE, REFID, TAGID) VALUES (10, 'Transaction', 1, 1);",
    );

    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        bytes,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "import neaktívneho štítka: {resp}");
    let batch = resp["batch"].as_str().expect("batch").to_string();

    // pravidlo koša domény: importovaný aktívny a potom `tag_update`
    // active:false (jediné pravidlo vypnutia, D-37) — výsledok je active=0
    // a väzby z histórie ZOSTÁVAJU (brána zakazuje len nové pripojenie)
    assert_eq!(tag_counts(&shared, &book_id), (1, 1), "štítok aj historická väzba zapísané");
    let active: i64 = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.read_conn()
            .query_row(
                "SELECT active FROM fin_tag WHERE book_id = ?1 AND name = 'stary'",
                rusqlite::params![book_id],
                |r| r.get(0),
            )
            .expect("fin_tag.active")
    };
    assert_eq!(active, 0, "ACTIVE=0 zo zdroja → doménové pravidlo vypnutia (active=0)");

    // undo invertuje obe: väzba aj vypnutie (kompenzácia `tag_update`),
    // až nezostane nič
    let (status, resp) = undo_batch(&app, &book_id, &token, &batch).await;
    assert_eq!(status, StatusCode::OK, "undo: {resp}");
    assert_eq!(tag_counts(&shared, &book_id), (0, 0), "undo zmázal štítok aj väzbu");
}

// ---------------------------------------------------------------------------
// WI 348 (G5b, rozpočty): BUDGETYEAR_V1 + BUDGETTABLE_V1 → `budget_set`
//
 // Karta: „import MMEX zapisuje rozpočty a plány“ — ROZPOČTOVÁ POLOVICA.
// Testy merajú na REÁLNEJ MMEX fixtúre `full_v19.mmb` (WI 216, manifest
// WI 216 slot 1) — nie na scaffholdingu, lebo akceptačné kritérium karty
// viaže mapovanie PERIOD na kódy overené na fixtúre. Clean-room D-104:
// hodnoty sú ODČÍTANÉ zo súboru (sqlite3 nad fixtúrou), zdroj MMEX som
// nečítal.
//
// Namerané na fixtúre (dávam sem ako referenciu, testy to strážajú):
// * `BUDGETYEAR_V1`: 2 riadky — „2025“ (12 mesiacov) a „2025-01“ (1 mesiac);
// * `BUDGETTABLE_V1`: 4 riadky — 3× „Monthly“ (−50, −60, −45) a 1× „Yearly“
//   (−600), všetky ACTIVE=1, AMOUNT uložený ako INTEGER;
// * očakávaný rozklad: 12 + 12 + 12 (Yearly −600/12 = −50 presne) + 1 =
//   **37** operácií `budget_set`, 2 okná;
// * `BILLSDEPOSITS_V1` (plány): 17 riadkov — mimo rozsahu tohto MR,
//   HLÁSENÉ v `not_imported` bez zmeny (rozdelenie karty).
// ---------------------------------------------------------------------------

/// Kópia reálnej fixtúry pripravená na write-cestu. Import odmieta účet
/// typu `Shares` menovite (WI 369), preto kópia zmáže PRÁVE ten jeden
/// účet — a strážami istí, že zmazal som presne to, čo tvrdím: 1 účet,
/// 0 transakčných referencií. Rozpočtové tabuľky nedotknuté; ich počty
/// strážam priamo (namerané na origináli). Pôvodný súbor sa NIKDY nemení.
/// (Meno je zámerne odlišné od sesterskej karty WI 347 — tieňová funkcia
/// na tom istom mene by sa pri merge zrazila.)
fn full_v19_no_shares_budget_bytes(dir: &Path, tag: &str) -> Vec<u8> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mmex/full_v19.mmb");
    let path = dir.join(format!("{tag}-nobud-orig-names.mmb"));
    std::fs::copy(&src, &path).expect("kópia fixtúry full_v19.mmb");
    {
        let conn = Connection::open(&path).expect("kópia fixtúry otvoriteľná");
        let n_years: i64 = conn
            .query_row("SELECT COUNT(*) FROM BUDGETYEAR_V1", [], |r| r.get(0))
            .expect("počet BUDGETYEAR_V1");
        let n_entries: i64 = conn
            .query_row("SELECT COUNT(*) FROM BUDGETTABLE_V1", [], |r| r.get(0))
            .expect("počet BUDGETTABLE_V1");
        assert_eq!(n_years, 2, "fixtúra má 2 rozpočtové roky (namerané na origináli)");
        assert_eq!(n_entries, 4, "fixtúra má 4 rozpočtové položky (namerané na origináli)");
        let shares: Vec<i64> = conn
            .prepare("SELECT ACCOUNTID FROM ACCOUNTLIST_V1 WHERE ACCOUNTTYPE = 'Shares'")
            .expect("select shares")
            .query_map([], |r| r.get(0))
            .expect("shares rows")
            .collect::<Result<Vec<_>, _>>()
            .expect("shares hodnoty");
        assert_eq!(shares.len(), 1, "fixtúra má práve jeden účet typu Shares (namerané)");
        let refs: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM CHECKINGACCOUNT_V1 WHERE ACCOUNTID = ?1 OR TOACCOUNTID = ?1",
                rusqlite::params![shares[0]],
                |r| r.get(0),
            )
            .expect("referencie na shares");
        assert_eq!(refs, 0, "Shares účet nesmie mať transakcie — inak kópia mení transakčný obsah");
        conn.execute(
            "DELETE FROM ACCOUNTLIST_V1 WHERE ACCOUNTID = ?1",
            rusqlite::params![shares[0]],
        )
        .expect("zmaz shares účtu");
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").ok();
    }
    std::fs::read(&path).expect("bajty kópie fixtúry")
}

/// (h) **WI 348 (a):** rozpočtová polovica G5b — reálna fixtúra, rozpočty
/// sa zapíšu cez `budget_set` a čítací pohľad ukáže presne to, čo je
/// odčítané zo zdroja: 37 riadkov, sumy v minor units, poznámky z fixtúry,
/// EUR/scale 2 (zhoda meny knihy s základnou menou zdroja — inak by
/// hlasno padol gate `budget_currency`).
#[tokio::test]
async fn wi348_commit_zapise_rozpocty_fixtury_presne_37_riadkov() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi348-bud").await;
    let dir = tmp_dir("wi348-bud");
    let bytes = full_v19_no_shares_budget_bytes(&dir, "full19");

    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        bytes.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "commit fixtúry s rozpočtami: {resp}");
    // report karty: koľko ROZPOČTOVÝCH riadkov a položiek import napísal
    assert_eq!(resp["per_table"]["budget_year"], 2, "2 rozpočtové okná: {resp}");
    assert_eq!(resp["per_table"]["budget_entry"], 37, "37 budget_set operácií: {resp}");
    // **WI 348 rez 2 (akceptačné kritérium 1):** plány — druhá polovica
    // G5b — sa ZAPISUJÚ. `not_imported: BILLSDEPOSITS_V1` už v reporte nie
    // je a report nesie počty + rozpis per kód opakovania.
    assert!(
        resp["not_imported"].get("BILLSDEPOSITS_V1").is_none(),
        "plány sa už nehlásia ako neimportované: {resp}"
    );
    assert_eq!(resp["per_table"]["plan"], 2, "2 naplánované `plan_create`: {resp}");
    assert_eq!(resp["plans"]["planned"], 2, "plánované počty: {resp}");
    assert_eq!(resp["plans"]["not_written"], 15, "nezapísané riadky: {resp}");
    // rozpis per kód: fixtúra má 17 riadkov a 17 RÔZNYCH kódov (overené
    // v `mmex_fixtures.rs:565`) — súčet rozpisu je 17, nie len zapisovaných
    let rozpis = resp["plans"]["by_repeat_code"]
        .as_object()
        .unwrap_or_else(|| panic!("rozpis per kód chýba: {resp}"));
    assert_eq!(rozpis.len(), 17, "každý kód fixtúry je v rozpise: {resp}");
    let sucet: u64 = rozpis
        .values()
        .map(|v| v.as_u64().unwrap_or_else(|| panic!("počet nie je číslo: {resp}")))
        .sum();
    assert_eq!(sucet, 17, "rozpis počítá VŠETKY riadky zdroja: {resp}");
    assert_eq!(
        resp["plans"]["planned"].as_u64().unwrap() + resp["plans"]["not_written"].as_u64().unwrap(),
        17,
        "žiadny riadok sa nestratil (karta: hlásené, nie tiché): {resp}"
    );
    // čo doména na zapisovanom riadku nemá kam — súčty per dôvod (D-127:
    // meno ZDROJA, nie našej schémy)
    for k in [
        "BILLSDEPOSITS_V1_category_unrepresented",
        "BILLSDEPOSITS_V1_payee_unrepresented",
        "BILLSDEPOSITS_V1_exec_mode_unverified",
    ] {
        assert_eq!(
            resp["not_imported"][k], 2,
            "dva zapisované plány nesú kategóriu/príjemcu/režim, ktorý doména nemá kam: {resp}"
        );
    }
    // žiadne menovité varovanie rozpočtov: fixtúra má len overené kódy
    for k in [
        "BUDGETTABLE_V1_period_unverified",
        "BUDGETTABLE_V1_inactive",
        "BUDGETTABLE_V1_category_missing",
        "BUDGETTABLE_V1_amount_unreadable",
        "BUDGETTABLE_V1_yearly_not_divisible",
        "BUDGETYEAR_V1_name_unverified",
    ] {
        assert!(
            resp["not_imported"].get(k).is_none(),
            "fixtúra neposkytuje podklad pre varovanie {k}: {resp}"
        );
    }

    // čítací pohľad (fold logu, WI 61) — 37 riadkov, nie „aspoň toľko“
    let (gs, budgets) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/budgets?limit=100"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(gs, StatusCode::OK, "GET budgets: {budgets}");
    assert_eq!(budgets["count"], 37, "pohľad má 37 rozpočtov: {budgets}");
    assert_eq!(budgets["has_more"], false, "37 < limit, žiadna ďalšia stránka: {budgets}");

    // id kategórií: import ich vytvoril z fixtúry, nájdeme ich názvom
    let cat_id = |name: &str| -> String {
        shared
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .read_conn()
            .query_row(
                "SELECT category_id FROM fin_category WHERE book_id = ?1 AND name = ?2",
                rusqlite::params![&book_id, name],
                |r| r.get(0),
            )
            .unwrap_or_else(|e| panic!("kategória {name} z importu: {e}"))
    };
    let groceries = cat_id("Groceries");
    let elektrina = cat_id("Elektrina");
    let plyn = cat_id("Plyn");

    // mapa (year, month, category) → sumy minor units (D-35: reťazec i64).
    // Dva januárové Groceries riadky (okná „2025“ aj „2025-01“) idú v
    // pohľade za sebou, zoradené podľa `budget_id` (quadruplia ORDER).
    // `budget_id` je derivovaný z `book_id` — náhodného — preto testuje
    // MOŽNINU sum, nie ich poradie: poradie by bol test, ktorý padá pri
    // inej knihe, a to nie je tvrdenie karty.
    // (Usporiadanie mapy sám o sebe je deterministický súčet.)
    let mut sums: std::collections::BTreeMap<(i64, i64, String), Vec<String>> =
        std::collections::BTreeMap::new();
    for it in budgets["items"].as_array().expect("items array") {
        assert_eq!(it["currency"], "EUR", "mena riadka (zhoda s knihou): {it}");
        assert_eq!(it["currency_scale"], 2, "mierka knihy: {it}");
        sums.entry((
            it["year"].as_i64().expect("year"),
            it["month"].as_i64().expect("month"),
            it["category_id"].as_str().expect("category_id").to_string(),
        ))
        .or_default()
        .push(it["amount_minor"].as_str().expect("amount_minor").to_string());
    }
    for v in sums.values_mut() {
        v.sort();
    }
    // Monthly −50 → 12× „−5000“; Monthly −60 → 12× „−6000“;
    // Yearly −600 → 12× „−5000“ (presné delenie, inak by bolo varovanie);
    // „2025-01“ −45 → 1× „−4500“ — a január Groceries má DVA riadky
    // (rozpočtové okná „2025“ aj „2025-01“, rôzne `budget_id`).
    for m in 1..=12i64 {
        let want_groc: Vec<String> = if m == 1 {
            vec!["-4500".to_string(), "-5000".to_string()] // sort: "-4500" < "-5000"
        } else {
            vec!["-5000".to_string()]
        };
        assert_eq!(
            sums.get(&(2025, m, groceries.clone())).map(Vec::as_slice),
            Some(want_groc.as_slice()),
            "Groceries 2025-{m:02}: {sums:?}"
        );
        let want_elec: Vec<String> = vec!["-6000".to_string()];
        assert_eq!(
            sums.get(&(2025, m, elektrina.clone())).map(Vec::as_slice),
            Some(want_elec.as_slice()),
            "Elektrina 2025-{m:02}: {sums:?}"
        );
        let want_plyn: Vec<String> = vec!["-5000".to_string()];
        assert_eq!(
            sums.get(&(2025, m, plyn.clone())).map(Vec::as_slice),
            Some(want_plyn.as_slice()),
            "Plyn 2025-{m:02} (Yearly −600/12): {sums:?}"
        );
    }
    assert_eq!(sums.len(), 36, "36 kľúčov (3 okná×12 + 1 duplicitný január): {sums:?}");

    // poznámky z fixtúry sa prenášajú doslovne (aspoň jedna na každú kategóriu)
    let notes: Vec<String> = budgets["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter_map(|it| it["note"].as_str().map(str::to_string))
        .collect();
    for want in ["Mesacny limit potraviny", "Elektrina mesacne", "Plyn rocne", "Januar potraviny"] {
        assert!(notes.iter().any(|n| n == want), "poznamka {want:?} prenesená: {notes:?}");
    }
}

/// (i) **WI 348 (b):** idempotencia — druhý commit tej istej `.mmb`
/// nepridá ANI JEDEN rozpočet (marker `fin_applied_op` pred appendom,
/// D-35). Srdce karty: rozpočtové operácie sú riadkové operácie plánu
/// ako ostatné, takže fingerprint + marker platia aj pre ne.
#[tokio::test]
async fn wi348_druhy_commit_nzvysi_rozpocty_nula_novych_riadkov() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi348-idem").await;
    let dir = tmp_dir("wi348-idem");
    let bytes = full_v19_no_shares_budget_bytes(&dir, "full19");
    let route = format!("/m/finance/books/{book_id}/import/commit");

    let (s1, r1) = call_raw(&app, &route, Some(&token), bytes.clone()).await;
    assert_eq!(s1, StatusCode::OK, "prvý commit: {r1}");
    assert_eq!(r1["per_table"]["budget_entry"], 37, "prvý commit napísal 37: {r1}");
    let ops = r1["ops_total"].as_u64().expect("ops_total");

    let (s2, r2) = call_raw(&app, &route, Some(&token), bytes.clone()).await;
    assert_eq!(s2, StatusCode::OK, "druhý commit: {r2}");
    assert_eq!(r2["applied"], 0, "druhý commit aplikuje 0 operácií: {r2}");
    assert_eq!(r2["skipped_already_applied"], ops, "všetko preskočené cez marker: {r2}");

    let (gs, budgets) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/budgets?limit=100"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(gs, StatusCode::OK, "GET budgets: {budgets}");
    assert_eq!(budgets["count"], 37, "pohľad stale 37 — žiadny duplikát: {budgets}");
}

/// (j) **WI 348 (c):** neoverené kódy a chybné riadky = MENOVITÉ varovania
/// v reporte, nikdy hádanie a nikdy tiché preskočenie. Scaffholding
/// (D-134, nie MMEX-om generované) stavaný tak, aby každý kód nastal práve
/// raz; jeden platný riadok dokazuje, že varovania nezahodili celý import.
#[tokio::test]
async fn wi348_neoverene_kody_a_chybne_riadky_menovite_varovania() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi348-warn").await;
    let dir = tmp_dir("wi348-warn");
    let path = dir.join("budget-warn.mmb");
    {
        let conn = Connection::open(&path).expect("scaffholding DB");
        conn.execute_batch(
            "CREATE TABLE INFOTABLE_V1 (rid INTEGER PRIMARY KEY, key TEXT, value TEXT);
             CREATE TABLE ACCOUNTLIST_V1 (ACCOUNTID INTEGER PRIMARY KEY, ACCOUNTNAME TEXT, ACCOUNTTYPE TEXT, STATUS TEXT, CURRENCYID INTEGER, ACCESSINFO TEXT, INITIALBAL REAL, DELETEDTIME TEXT);
             CREATE TABLE CURRENCYFORMATS_V1 (CURRENCYID INTEGER PRIMARY KEY, CURRENCYNAME TEXT, SCALE INTEGER, CURRENCY_SYMBOL TEXT, CURRENCY_TYPE TEXT);
             CREATE TABLE CHECKINGACCOUNT_V1 (TRANSID INTEGER PRIMARY KEY, ACCOUNTID INTEGER, TOACCOUNTID INTEGER, PAYEEID INTEGER, TRANSCODE TEXT, TRANSAMOUNT REAL, TOTRANSAMOUNT REAL, STATUS TEXT, TRANSACTIONNUMBER TEXT, NOTES TEXT, CATEGID INTEGER, TRANSDATE TEXT, DELETEDTIME TEXT);
             CREATE TABLE PAYEE_V1 (PAYEEID INTEGER PRIMARY KEY, PAYEENAME TEXT, CATEGID INTEGER);
             CREATE TABLE CATEGORY_V1 (CATEGID INTEGER PRIMARY KEY, CATEGNAME TEXT, ACTIVE INTEGER, PARENTID INTEGER);
             CREATE TABLE BUDGETYEAR_V1 (BUDGETYEARID INTEGER PRIMARY KEY, BUDGETYEARNAME TEXT);
             CREATE TABLE BUDGETTABLE_V1 (BUDGETENTRYID INTEGER PRIMARY KEY, BUDGETYEARID INTEGER, CATEGID INTEGER, PERIOD TEXT, AMOUNT REAL, NOTES TEXT, ACTIVE INTEGER);",
        )
        .expect("schéma scaffholdingu (doc 1019 §3, D-134)");
        conn.execute_batch(
            "INSERT INTO INFOTABLE_V1 (key, value) VALUES ('DATAVERSION', '19');
             INSERT INTO INFOTABLE_V1 (key, value) VALUES ('BASECURRENCYID', '1');
             INSERT INTO CURRENCYFORMATS_V1 (CURRENCYID, CURRENCYNAME, SCALE, CURRENCY_SYMBOL, CURRENCY_TYPE) VALUES (1, 'Euro', 100, 'EUR', 'Fiat');
             INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, CURRENCYID, INITIALBAL) VALUES (1, 'Bežný účet', 'Checking', 'Open', 1, 0);
             INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE, PARENTID) VALUES (1, 'Jedlo', 1, -1);
             INSERT INTO BUDGETYEAR_V1 (BUDGETYEARID, BUDGETYEARNAME) VALUES (5, '2026');
             INSERT INTO BUDGETYEAR_V1 (BUDGETYEARID, BUDGETYEARNAME) VALUES (7, 'Rozpocet 2026');
             INSERT INTO BUDGETTABLE_V1 (BUDGETENTRYID, BUDGETYEARID, CATEGID, PERIOD, AMOUNT, NOTES, ACTIVE) VALUES (300, 5, 1, 'Monthly', -10.50, 'platna polozka', 1);
             INSERT INTO BUDGETTABLE_V1 (BUDGETENTRYID, BUDGETYEARID, CATEGID, PERIOD, AMOUNT, NOTES, ACTIVE) VALUES (301, 5, 1, 'Weekly', -5, '', 1);
             INSERT INTO BUDGETTABLE_V1 (BUDGETENTRYID, BUDGETYEARID, CATEGID, PERIOD, AMOUNT, NOTES, ACTIVE) VALUES (302, 5, 1, 'Monthly', -7, '', 0);
             INSERT INTO BUDGETTABLE_V1 (BUDGETENTRYID, BUDGETYEARID, CATEGID, PERIOD, AMOUNT, NOTES, ACTIVE) VALUES (303, 5, 99, 'Monthly', -3, '', 1);
             INSERT INTO BUDGETTABLE_V1 (BUDGETENTRYID, BUDGETYEARID, CATEGID, PERIOD, AMOUNT, NOTES, ACTIVE) VALUES (304, 5, 1, 'Monthly', NULL, '', 1);
             INSERT INTO BUDGETTABLE_V1 (BUDGETENTRYID, BUDGETYEARID, CATEGID, PERIOD, AMOUNT, NOTES, ACTIVE) VALUES (305, 5, 1, 'Yearly', -10, '', 1);
             INSERT INTO BUDGETTABLE_V1 (BUDGETENTRYID, BUDGETYEARID, CATEGID, PERIOD, AMOUNT, NOTES, ACTIVE) VALUES (306, 7, 1, 'Monthly', -2, '', 1);
             PRAGMA user_version = 19;",
        )
        .expect("výstup scaffholdingu");
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").ok();
    }
    let bytes = std::fs::read(&path).expect("bajty scaffholdingu");

    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        bytes,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "commit scaffholdingu: {resp}");
    // každé varovanie presne raz (mene = karta, D-127: nie mená schémy)
    for (k, v) in [
        ("BUDGETTABLE_V1_period_unverified", 1), // 'Weekly' — nie Monthly/Yearly
        ("BUDGETTABLE_V1_inactive", 1),          // ACTIVE=0
        ("BUDGETTABLE_V1_category_missing", 1),  // CATEGID=99 neimportovaná
        ("BUDGETTABLE_V1_amount_unreadable", 1), // AMOUNT NULL
        ("BUDGETTABLE_V1_yearly_not_divisible", 1), // −10.00/12 nepresné
        ("BUDGETYEAR_V1_name_unverified", 1),    // 'Rozpocet 2026'
        ("BUDGETTABLE_V1_year_unverified", 1),   // položka za nepoznateľným rokom
    ] {
        assert_eq!(resp["not_imported"][k], v, "varovanie {k} práve {v}-krát: {resp}");
    }
    // platný riadok napísaný: 12 mesiacov okna „2026“, −10.50 → −1050 minor
    assert_eq!(resp["per_table"]["budget_year"], 1, "1 okno s písanými položkami: {resp}");
    assert_eq!(resp["per_table"]["budget_entry"], 12, "12 budget_set: {resp}");
    let (gs, budgets) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/budgets?limit=100"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(gs, StatusCode::OK, "GET budgets: {budgets}");
    assert_eq!(budgets["count"], 12, "pohľad 12 riadkov: {budgets}");
    for it in budgets["items"].as_array().expect("items") {
        assert_eq!(it["year"], 2026, "rok z okna '2026': {it}");
        assert_eq!(it["amount_minor"], "-1050", "−10.50 → −1050 minor: {it}");
        assert_eq!(it["note"], "platna polozka", "poznamka prenesená: {it}");
    }
}

// ---------------------------------------------------------------------------
// **Kombinovaná stráž mergeu WI 347 × WI 348 (rebase):** jeden import tej
// istej fixtúry zapíše ŠTÍTKY aj ROZPOČTY a `import/undo` oboje odoberie
// (počty per tabuľka sa vracajú na hodnoty pred importom). Sesterské karty
// dokázali svoju polovicu samostatne — táto stráž dokazuje, že po merge
// prežívajú obe v jednej dávke.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi347_wi348_mmex_kombinovany_commit_zapise_stitky_aj_rozpocty_a_undo_vytrati_obe() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi347-348-comb").await;
    assert_eq!(tag_counts(&shared, &book_id), (0, 0), "pred importom žiadne štítky");

    let dir = tmp_dir("wi347-348-comb");
    let bytes = full_v19_no_shares_bytes(&dir);
    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        bytes,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "commit full_v19 (štítky+rozpočty): {resp}");

    // report JEDNEJ dávky obsahuje obe polovice — počty, nie `>=`
    assert_eq!(resp["per_table"]["fin_tag"], 3, "štítky z tej istej dávky: {resp}");
    assert_eq!(resp["per_table"]["fin_tx_tag"], 3, "väzby z tej istej dávky: {resp}");
    assert_eq!(resp["per_table"]["budget_year"], 2, "rozpočtové okná z tej istej dávky: {resp}");
    assert_eq!(resp["per_table"]["budget_entry"], 37, "37 budget_set z tej istej dávky: {resp}");

    // projekcia štítkov + čítací pohľad rozpočtov (fold logu, WI 61)
    assert_eq!(tag_counts(&shared, &book_id), (3, 3), "fin_tag/fin_tx_tag po commite");
    let (gs, budgets) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/budgets?limit=100"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(gs, StatusCode::OK, "GET budgets: {budgets}");
    assert_eq!(budgets["count"], 37, "pohľad má 37 rozpočtov: {budgets}");

    // undo dávky odoberie OBOJE: štítky z projekcie, rozpočty `budget_delete`
    let batch = resp["batch"].as_str().expect("batch").to_string();
    let (us, uresp) = undo_batch(&app, &book_id, &token, &batch).await;
    assert_eq!(us, StatusCode::OK, "undo dávky so štítkami aj rozpočtami: {uresp}");
    assert_eq!(tag_counts(&shared, &book_id), (0, 0), "undo zmazal štítky aj väzby");
    let (gs2, budgets2) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/budgets?limit=100"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(gs2, StatusCode::OK, "GET budgets po undo: {budgets2}");
    assert_eq!(budgets2["count"], 0, "undo odoberol všetkých 37 rozpočtov: {budgets2}");
}

// ===========================================================================
// **WI 348 rez 2 (F19a BE, G5b, plánová polovica karty):** `BILLSDEPOSITS_V1`
// → `plan_create`. Karta: mapujú sa LEN kódy `REPEATS` **overené na reálnej
// fixtúre**; neoverený kód = **menovité varovanie** (nie hádanie);
// idempotencia; undo; report počtov. Merané na REALNEJ fixtúre
// `full_v19.mmb` (17 plánových riadkov, 17 rôznych kódov — istené v
// `mmex_fixtures.rs:565`) a na jej DOČASNEJ kópii s upraveným riadkom.
// Fixtúru na disku NEMENÍME a nepridávame novú `.mmb` (stráže
// `slot_manifest_covers_all_spec_fixtures` /
// `no_unlisted_fixture_files_on_disk`) — rovnaká doktrína ako
// `full_v19_no_shares_bytes`: upravuje sa kópia v `tmp_dir`.
// ===========================================================================

/// Kópia `full_v19.mmb` bez `Shares` účtu (inak import hlasne padne na
/// `account_type_shares_unsupported`, WI 247) a s upravenými plánovými
/// riadkami. Každý UPDATE musí zasiahnuť **práve jeden** riadok — inak
/// test upravuje niečo iné, než si myslí.
fn full_v19_plan_edited_bytes(dir: &Path, tag: &str, edits: &[&str]) -> Vec<u8> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mmex/full_v19.mmb");
    let path = dir.join(format!("{tag}-plans.mmb"));
    std::fs::copy(&src, &path).expect("kópia fixtúry full_v19.mmb");
    {
        let conn = Connection::open(&path).expect("kópia fixtúry otvoriteľná");
        let plans: i64 = conn
            .query_row("SELECT COUNT(*) FROM BILLSDEPOSITS_V1", [], |r| r.get(0))
            .expect("počet BILLSDEPOSITS_V1");
        assert_eq!(plans, 17, "fixtúra má 17 plánových riadkov (namerané na origináli)");
        let shares: usize = conn
            .execute("DELETE FROM ACCOUNTLIST_V1 WHERE ACCOUNTTYPE = 'Shares'", [])
            .expect("vyňatie Shares účtu (WI 247)");
        assert_eq!(shares, 1, "fixtúra má práve jeden účet typu Shares");
        for sql in edits {
            let n = conn.execute(sql, []).unwrap_or_else(|e| panic!("UPDATE {sql}: {e}"));
            assert_eq!(n, 1, "úprava musí zasiahnuť práve jeden riadok: {sql}");
        }
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").ok();
    }
    std::fs::read(&path).expect("bajty kópie fixtúry")
}

/// Čítací pohľad plány (fold logu, WI 59) — nikdy SQL tabuľka: plán žiadnu
/// nemá (D-100: bez migrácie).
async fn plans_view(app: &axum::Router, book_id: &str, token: &str) -> (StatusCode, Value) {
    call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/plans?limit=100"),
        Some(token),
        None,
    )
    .await
}

/// `account_id` importovaného účtu podľa názvu (fixtúra → `fin_account`).
fn account_id_by_name(shared: &SharedStore, book_id: &str, name: &str) -> String {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(
            "SELECT account_id FROM fin_account WHERE book_id = ?1 AND name = ?2",
            rusqlite::params![book_id, name],
            |r| r.get(0),
        )
        .unwrap_or_else(|e| panic!("účet {name} z importu: {e}"))
}

/// Varovanie reportu pre konkrétny zdrojový riadok. Karta (akceptačné
/// kritérium 2): varovanie MUSÍ niesť ID riadku; test to istí už pri hľadaní.
fn plan_warning_for(resp: &Value, bdid: &str) -> String {
    let warnings = resp["plans"]["warnings"]
        .as_array()
        .unwrap_or_else(|| panic!("report plánov bez varovaní: {resp}"));
    warnings
        .iter()
        .map(|w| w.as_str().unwrap_or_default())
        .find(|w| w.contains(&format!("id={bdid}")))
        .map(str::to_string)
        .unwrap_or_else(|| panic!("žiadne varovanie nesie ID riadku {bdid}: {resp}"))
}

/// **(akceptačné kritérium 5)** Mena aj mierka plánu idú z **účtu**, nie zo
/// základnej meny zdroja a nikdy nie tiché `2` (D-75, D-35). Fixtúra má
/// Bitcoin účet s `SCALE 100000000` (8 desatinných miest) — plán na ňom
/// musí niesť 8 miest; CZK účet dokazuje druhú menu; `Deposit`/`Withdrawal`
/// dokazujú znamienko (signová konvencia hlavičky modulu).
#[tokio::test]
async fn wi348_commit_plan_dedi_menu_a_mierku_uctu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi348-plan-money").await;
    let dir = tmp_dir("wi348-plan-money");
    // Dve úpravy, ktoré otvoria dve riadky dosiaľ blokované doménou:
    //  * `Plan Daily` (BDID …191960, CZK účet, 200, REPEATS=110) má v
    //    fixtúre strop 5 termínov → s `NUMOCCURRENCES = -1` (žiadny strop)
    //    je presne to, čo doména vie
    //  * `Plan Weekly` (BDID …6382, 15, REPEATS=201) presunutý na BTC účet
    let bytes = full_v19_plan_edited_bytes(
        &dir,
        "plan-money",
        &[
            "UPDATE BILLSDEPOSITS_V1 SET NUMOCCURRENCES = -1 WHERE BDID = 1796235798191960",
            "UPDATE BILLSDEPOSITS_V1 SET ACCOUNTID = 1796230003271601 WHERE BDID = 1796235810936382",
        ],
    );
    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        bytes,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "commit s plánmi v iných menách: {resp}");
    assert_eq!(resp["per_table"]["plan"], 3, "3 zapisovateľné plány: {resp}");

    let (gs, pv) = plans_view(&app, &book_id, &token).await;
    assert_eq!(gs, StatusCode::OK, "GET plans: {pv}");
    assert_eq!(pv["count"], 3, "čítací pohľad 3 plány: {pv}");
    let podla_poznamky = |note: &str| -> Value {
        pv["items"]
            .as_array()
            .unwrap_or_else(|| panic!("items: {pv}"))
            .iter()
            .find(|i| i["note"].as_str() == Some(note))
            .cloned()
            .unwrap_or_else(|| panic!("plán s poznámkou '{note}' v pohľade: {pv}"))
    };

    // BTC účet: mierka 8 miest z `CURRENCYFORMATS_V1.SCALE` — nikdy tiché 2
    let btc = podla_poznamky("Plan Weekly");
    assert_eq!(btc["currency"], "BTC", "mena plánu = mena účtu: {btc}");
    assert_eq!(
        btc["amount"], "-15.00000000",
        "15 v miere 8 miest = −1500000000 minor units (D-35/D-75): {btc}"
    );
    assert_eq!(btc["frequency"], "weekly", "{btc}");
    assert_eq!(
        btc["weekday"], "monday",
        "ukotvenie z NEXTOCCURRENCEDATE 2026-01-05, čo bol pondelok: {btc}"
    );
    let btc_acc = account_id_by_name(&shared, &book_id, "Krypto BTC");
    assert_eq!(
        btc["account_id"].as_str(),
        Some(btc_acc.as_str()),
        "plán patrí na účet, z ktorého meny a mierky sa počítajú: {btc}"
    );

    // CZK účet: druhá mena, Withdrawal → záporný prírastok zostatku
    let czk = podla_poznamky("Plan Daily");
    assert_eq!(czk["currency"], "CZK", "{czk}");
    assert_eq!(czk["amount"], "-200.00", "Withdrawal → záporné: {czk}");
    assert_eq!(czk["frequency"], "daily", "{czk}");
    assert!(
        czk["weekday"].is_null() && czk["day_of_month"].is_null() && czk["month"].is_null(),
        "daily nesmie niesť žiadne ukotvenie (plány.rs `validate_shape`): {czk}"
    );

    // EUR účet, Deposit → kladný prírastok; „last day“ = day_of_month 31
    let monthly = podla_poznamky("Plan Monthly last day");
    assert_eq!(monthly["currency"], "EUR", "{monthly}");
    assert_eq!(
        monthly["amount"], "2000.00",
        "TRANSAMOUNT 2000 (namerané na fixtúre) → 200000 minor units, Deposit → kladné: {monthly}"
    );
    assert_eq!(monthly["frequency"], "monthly", "{monthly}");
    assert_eq!(
        monthly["day_of_month"], 31,
        "fixtúra ukotvila tento kód na 31.1.2026 = posledný deň mesiaca: {monthly}"
    );

    // D-68: suma ide reťazec, nikdy JSON číslo
    for it in pv["items"].as_array().expect("items") {
        assert!(it["amount"].is_string(), "suma je kanonický desatinný text: {it}");
    }
}

/// **Dôkaz mapovania „last day“ → `Monthly { day_of_month: 31 }`.** Doména
/// (`finance/src/schedule.rs`) posúva ukotvený deň v kratšom mesiaci na
/// posledný deň mesiaca a posun **neposúva zadanie** — ďalší mesiac znova
/// cieľuje 31.. Bez tohto správania by mapovanie kódu 115 bolo klamstvo.
#[test]
fn wi348_last_day_mesiaca_clampuje_na_posledny_den() {
    use finance_dom::{next_occurrences, Date, Frequency};
    let reference = Date::from_iso("2026-01-31").expect("referencia");
    let dates = next_occurrences(reference, Frequency::Monthly { day_of_month: 31 }, 4)
        .expect("termíny plánu s deň 31");
    let iso: Vec<String> = dates.iter().map(|d| d.to_iso()).collect();
    assert_eq!(
        iso,
        ["2026-02-28", "2026-03-31", "2026-04-30", "2026-05-31"],
        "31. = posledný deň každého mesiaca, feb 2026 má 28 dní"
    );
}

/// **(akceptačné kritérium 2)** Kód, ktorý fixtúra nedokazuje, sa **nemapuje**:
/// report nesie menovité varovanie s **ID zdrojového riadku a numerickým
/// kódom** a nič sa nezapíše. Číslo 3 je zámerne to, čo doc 1019 §3.9 a
/// náhľad WI 237 volajú „monthly“ — fixtúra ho NENESIE, preto je pre import
/// neoverený (karta: overené na reálnej fixtúre, nie v dokumente).
#[tokio::test]
async fn wi348_commit_neovereny_kod_menovite_varovanie_s_id_a_kodom() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi348-plan-unver").await;
    let dir = tmp_dir("wi348-plan-unver");
    let bytes = full_v19_plan_edited_bytes(
        &dir,
        "plan-unverified",
        &["UPDATE BILLSDEPOSITS_V1 SET REPEATS = 3 WHERE BDID = 1796235810936382"],
    );
    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        bytes,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");

    let w = plan_warning_for(&resp, "1796235810936382");
    assert!(w.contains("REPEATS=3"), "varovanie nesie numerický kód: {w}");
    assert!(
        w.contains("nie je overený"),
        "dôvod je neoverený kód, nie hádanie: {w}"
    );
    // rozpis per kód hlási aj neoverený kód; kód 201 už v zdroji nie je
    assert_eq!(resp["plans"]["by_repeat_code"]["3"], 1, "rozpis per kód: {resp}");
    assert!(
        resp["plans"]["by_repeat_code"].get("201").is_none(),
        "kód 201 v upravenej kópii nie je: {resp}"
    );
    // nič sa nezapísalo: zostáva jediné zapisovateľné opakovanie fixtúry
    assert_eq!(resp["per_table"]["plan"], 1, "neoverený kód nezapíše plán: {resp}");
    let (gs, pv) = plans_view(&app, &book_id, &token).await;
    assert_eq!(gs, StatusCode::OK, "GET plans: {pv}");
    assert_eq!(pv["count"], 1, "pohľad má len zapisovaný plán: {pv}");
    assert_eq!(pv["items"][0]["note"], "Plan Monthly last day", "{pv}");
}

/// **(akceptačná kritérium 7)** Prevodový plánový riadok: doména plánu nevie
/// cieľový účet (`PLAN_CREATE_KEYS` neobsahuje kľúč cieľa), preto sa
/// NEzapíše a report to povie menovito s ID riadku. Žiadny plán nevznikne
/// ani na zdrojovom, ani na cieľovom účte — polovičný prevod by bol tichá
/// chyba.
#[tokio::test]
async fn wi348_commit_prevodovy_plan_domena_nevie_menovito() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi348-plan-xfer").await;
    let dir = tmp_dir("wi348-plan-xfer");
    let bytes = full_v19_no_shares_bytes(&dir);
    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        bytes,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "commit fixtúry: {resp}");

    // Oba prevodové riadky fixtúry sú HLÁSENÉ, ale dôvod má každý iný a
    // poradie kontroliou je súčasť doktríny (nikdy tichý výber):
    //  * `Plan Monthly splatka` (BDID …8219, REPEATS=203 = Monthly,
    //    NUMOCCURRENCES=-1) — kód JE representovateľný, zamietnutý je
    //    **prevod** (doména nevie cieľový účet). To je dôkaz medzery.
    //  * `Plan Every n Months` (BDID …5517, REPEATS=14, NUMOCCURRENCES=3)
    //    — tento riadok odmietne skôr nevyjadriteľný kód; aj tak je
    //    hlásený menovito s ID riadku, teda nič sa nestratilo.
    let w = plan_warning_for(&resp, "1796235859548219");
    assert!(w.contains("REPEATS=203"), "varovanie nesie kód: {w}");
    assert!(
        w.contains("prevod medzi účtami"),
        "prevod je menovitá medzera domény, nie hádanie: {w}"
    );
    let w2 = plan_warning_for(&resp, "1796235987785517");
    assert!(w2.contains("REPEATS=14"), "druhý prevod je hlásený svojím kódom: {w2}");
    // žiadny plán na cieľových účtoch prevodu
    let (gs, pv) = plans_view(&app, &book_id, &token).await;
    assert_eq!(gs, StatusCode::OK, "GET plans: {pv}");
    for acc in ["Hypoteka", "Terminovany vklad"] {
        let id = account_id_by_name(&shared, &book_id, acc);
        assert!(
            pv["items"].as_array().expect("items").iter().all(|i| i["account_id"] != id.as_str()),
            "prevodový riadok nesmie naplánovať plán na účte {acc}: {pv}"
        );
    }
}

/// **(akceptačné kritérium 3)** Druhý import tej istej `.mmb` nenapíše ani
/// jeden plán: idempotencia je marker `fin_applied_op` pred appendom
/// (D-35), nie mapovacia tabuľka (karta zakazuje vynachádzať si vlastnú).
#[tokio::test]
async fn wi348_druhy_commit_nepida_ziadny_plan() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi348-plan-idem").await;
    let dir = tmp_dir("wi348-plan-idem");
    let bytes = full_v19_no_shares_bytes(&dir);

    let (s1, r1) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        bytes.clone(),
    )
    .await;
    assert_eq!(s1, StatusCode::OK, "prvý commit: {r1}");
    assert_eq!(r1["per_table"]["plan"], 2, "prvý commit naplánoval 2: {r1}");
    let (gs, pv1) = plans_view(&app, &book_id, &token).await;
    assert_eq!(gs, StatusCode::OK, "GET plans: {pv1}");
    assert_eq!(pv1["count"], 2, "dva plány po prvom commite: {pv1}");

    let (s2, r2) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        bytes,
    )
    .await;
    assert_eq!(s2, StatusCode::OK, "druhý commit: {r2}");
    assert_eq!(r2["applied"], 0, "druhý commit neaplikoval nič: {r2}");
    assert_eq!(
        r2["skipped_already_applied"], r1["ops_total"],
        "všetky operácie preskočené cez marker (žiadny duplikát v logu): {r2}"
    );
    let (gs2, pv2) = plans_view(&app, &book_id, &token).await;
    assert_eq!(gs2, StatusCode::OK, "GET plans po druhom commite: {pv2}");
    assert_eq!(pv2["count"], 2, "po druhom commite sú stále 2 plány: {pv2}");
    // identické `plan_id` — druhý import nepridal ani verziu, ani tombstone
    let idy = |pv: &Value| -> Vec<String> {
        pv["items"].as_array().unwrap().iter().map(|i| i["plan_id"].as_str().unwrap().to_string()).collect()
    };
    assert_eq!(idy(&pv1), idy(&pv2), "plány sú tí istí, nie duplikáty: {pv2}");
}

/// **(akceptačné kritérium 4)** `import/undo` odoberie **presne** plány
/// dávky (kompenzácia je doménová `plan_delete`, nie `import_undo` — plán
/// nemá projekčný riadok) a používateľský plán, ktorý nevznikol v dávke,
/// stojí ďalej. Druhý undo je no-op (idempotencia T2).
#[tokio::test]
async fn wi348_undo_odeberie_plany_davky_pouzivatelsky_plan_stoji() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi348-plan-undo").await;
    let dir = tmp_dir("wi348-plan-undo");
    let bytes = full_v19_no_shares_bytes(&dir);
    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        bytes,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    let batch = resp["batch"].as_str().expect("batch").to_string();
    let ops = resp["ops_total"].as_i64().expect("ops_total");

    // používateľský plán (cez REST, mimo dávky) na tom istom účte
    let eur_acc = account_id_by_name(&shared, &book_id, "Bezny ucet EUR");
    let (ps, presp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/plans"),
        Some(&token),
        Some(json!({
            "plan_id": "7f1e2d3c-4b5a-4968-8a7b-1c2d3e4f5a60",
            "account_id": eur_acc,
            "frequency": "monthly",
            "day_of_month": 15,
            "amount": "10.00",
            "currency": "EUR",
            "note": "rucny plan",
        })),
    )
    .await;
    assert_eq!(ps, StatusCode::OK, "PUT plán: {presp}");

    let (gs, pv) = plans_view(&app, &book_id, &token).await;
    assert_eq!(gs, StatusCode::OK, "GET plans: {pv}");
    assert_eq!(pv["count"], 3, "2 z importu + 1 ručný: {pv}");

    let (us, u) = undo_batch(&app, &book_id, &token, &batch).await;
    assert_eq!(us, StatusCode::OK, "undo dávky s plánmi: {u}");
    assert_eq!(u["compensated"], ops, "kompenzované všetky operácie dávky: {u}");
    assert_eq!(u["skipped_already_applied"], 0, "prvý undo nič nepreskakuje: {u}");

    let (gs2, pv2) = plans_view(&app, &book_id, &token).await;
    assert_eq!(gs2, StatusCode::OK, "GET plans po undo: {pv2}");
    assert_eq!(pv2["count"], 1, "undo odoberol plány dávky: {pv2}");
    assert_eq!(
        pv2["items"][0]["note"], "rucny plan",
        "používateľský plán, ktorý nevznikol v dávke, stojí: {pv2}"
    );

    // druhý undo: idempotentný no-op (#3809 — kompenzácie sa nekompenzujú)
    let (us2, u2) = undo_batch(&app, &book_id, &token, &batch).await;
    assert_eq!(us2, StatusCode::OK, "druhý undo: {u2}");
    assert_eq!(u2["compensated"], 0, "druhý undo nič nedodal: {u2}");
    assert_eq!(u2["skipped_already_applied"], ops, "druhý undo preskočí všetko: {u2}");
    let (gs3, pv3) = plans_view(&app, &book_id, &token).await;
    assert_eq!(gs3, StatusCode::OK, "GET plans po druhom undo: {pv3}");
    assert_eq!(pv3["count"], 1, "ručný plán ostáva aj po druhom undo: {pv3}");
}

/// **Zrážka plánovej identity = menovitá chyba (409), nie polovičná
/// kompenzácia.** `plan_delete` je tombstone vo fold-e a odoberá plán bez
/// ohľadu na to, kto ho napísal — ak má ten istý `plan_id` operáciu aj mimo
/// dávky, undo by zmazalo aj cudzí zápis. Guard rozhoduje PRED prvým
/// appendom a celá transakcia je vrátená (D-64). Zrkadlo stráže
/// `wi348_undo_zrazka_s_cudzim_rozpoctom_menovita_chyba` (rez 1).
#[tokio::test]
async fn wi348_undo_zrazka_s_cudzim_planom_menovita_chyba() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi348-plan-coll").await;
    let dir = tmp_dir("wi348-plan-coll");
    let bytes = full_v19_no_shares_bytes(&dir);
    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        bytes,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    let batch = resp["batch"].as_str().expect("batch").to_string();

    // importovaný `plan_id` si vypýtam z pohľadu a PREPÍŠEM ho ručne cez
    // REST — operácia na tom istom kľúči, MIMO dávku
    let (gs, pv) = plans_view(&app, &book_id, &token).await;
    assert_eq!(gs, StatusCode::OK, "GET plans: {pv}");
    let imported_id = pv["items"][0]["plan_id"].as_str().expect("plan_id").to_string();
    let acc = pv["items"][0]["account_id"].as_str().expect("account_id").to_string();
    let (ps, presp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/plans"),
        Some(&token),
        Some(json!({
            "plan_id": imported_id,
            "account_id": acc,
            "frequency": "monthly",
            "day_of_month": 7,
            "amount": "5.00",
            "currency": "EUR",
        })),
    )
    .await;
    assert_eq!(ps, StatusCode::OK, "PUT cez importovaný plan_id: {presp}");

    let (us, u) = undo_batch(&app, &book_id, &token, &batch).await;
    assert_eq!(us, StatusCode::CONFLICT, "zrážka = 409: {u}");
    assert_eq!(u["code"], "import_undo_plan_conflict", "menovitý kód: {u}");

    // nič neodtrhnuté: guard bol pred appendom, transakcia zrolovaná
    let (gs2, pv2) = plans_view(&app, &book_id, &token).await;
    assert_eq!(gs2, StatusCode::OK, "GET plans po odmietnutom undo: {pv2}");
    assert_eq!(pv2["count"], 2, "pohľad nezmenený (2 plány): {pv2}");
}

/// **Mena plánu sa musí rovnať mene účtu — hlasne (422 `plan_currency`).**
/// Import sa k tomu správa tak, že menu **berie z účtu** (test
/// `wi348_commit_plan_dedi_menu_a_mierku_uctu`), takže nesúlad na importe
/// nevzniká; táto stráž pinuje, že doména nesúlad neprepustí ani inak
/// (D-35: plán nesmie merať na iný „jazyk peňazí“).
#[tokio::test]
async fn wi348_plan_s_inou_menu_nez_ucet_hlasny_plan_currency() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi348-plan-cur").await;
    let dir = tmp_dir("wi348-plan-cur");
    let bytes = full_v19_no_shares_bytes(&dir);
    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        bytes,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    let eur_acc = account_id_by_name(&shared, &book_id, "Bezny ucet EUR");

    let (ps, presp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/plans"),
        Some(&token),
        Some(json!({
            "plan_id": "7f1e2d3c-4b5a-4968-8a7b-1c2d3e4f5a61",
            "account_id": eur_acc,
            "frequency": "monthly",
            "day_of_month": 10,
            "amount": "10.00",
            "currency": "CZK",
        })),
    )
    .await;
    assert_eq!(ps, StatusCode::UNPROCESSABLE_ENTITY, "nesúlad meny = 422: {presp}");
    assert_eq!(presp["code"], "plan_currency", "menovitý kód: {presp}");
    let (gs, pv) = plans_view(&app, &book_id, &token).await;
    assert_eq!(gs, StatusCode::OK, "GET plans: {pv}");
    assert_eq!(pv["count"], 2, "zamietnutý plán sa nikam nedostal: {pv}");
}

/// **(akceptačné kritérium 6, „date honesty“)** Ukotvenie plánu sa berie z
/// `NEXTOCCURRENCEDATE` (`YYYY-MM-DD`), NIKDY z `TRANSDATE`
/// (`YYYY-MM-DDT00:00:00`). V origináli fixtúry sú si rovné — preto kópia
/// ich **rozdieli** v oboch smeroch: `TRANSDATE` posunie na iný deň
/// v týždni/deň v mesiaci a `NEXTOCCURRENCEDATE` na tretí. Pohľad musí
/// ukázať hodnoty z `NEXTOCCURRENCEDATE`.
#[tokio::test]
async fn wi348_commit_ukotvenie_planu_berie_z_nextoccurrencedate() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi348-plan-date").await;
    let dir = tmp_dir("wi348-plan-date");
    let bytes = full_v19_plan_edited_bytes(
        &dir,
        "plan-date",
        &[
            // `Plan Weekly`: TRANSDATE štvrtok 14.1., NEXTOCCURRENCEDATE
            // streda 7.1. → plán MUSÍ mať stredu (nie štvrtok, nie pondelok
            // z originálu)
            "UPDATE BILLSDEPOSITS_V1 SET TRANSDATE = '2026-01-14T00:00:00', NEXTOCCURRENCEDATE = '2026-01-07' WHERE BDID = 1796235810936382",
            // `Plan Monthly last day`: TRANSDATE 10.1. → deň v mesiaci MUSÍ
            // zostať 31 z NEXTOCCURRENCEDATE
            "UPDATE BILLSDEPOSITS_V1 SET TRANSDATE = '2026-01-10T00:00:00' WHERE BDID = 1796235872881398",
        ],
    );
    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        bytes,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    assert_eq!(resp["per_table"]["plan"], 2, "oba plány zapisované: {resp}");

    let (gs, pv) = plans_view(&app, &book_id, &token).await;
    assert_eq!(gs, StatusCode::OK, "GET plans: {pv}");
    let podla_poznamky = |note: &str| -> Value {
        pv["items"]
            .as_array()
            .unwrap_or_else(|| panic!("items: {pv}"))
            .iter()
            .find(|i| i["note"].as_str() == Some(note))
            .cloned()
            .unwrap_or_else(|| panic!("plán '{note}': {pv}"))
    };
    let weekly = podla_poznamky("Plan Weekly");
    assert_eq!(
        weekly["weekday"], "wednesday",
        "ukotvenie nasleduje NEXTOCCURRENCEDATE 2026-01-07, nie TRANSDATE 2026-01-14: {weekly}"
    );
    let monthly = podla_poznamky("Plan Monthly last day");
    assert_eq!(
        monthly["day_of_month"], 31,
        "deň v mesiaci nasleduje NEXTOCCURRENCEDATE 2026-01-31, nie TRANSDATE 2026-01-10: {monthly}"
    );
}
