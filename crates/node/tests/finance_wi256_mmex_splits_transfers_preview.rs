#![cfg(feature = "module-finance")]
//! **WI 256 (F19e-preview):** `.mmb` náhľad vracia **štruktúrovaný
//! obsah** — `splits_preview` (riadky rozdelenia) a `transfers_preview`
//! (páry prenosov prepojených linkom) — report-only, aditívne k počtom
//! a guardom WI 244/246, ktoré sa **nemenia**.
//!
//! Karta žiada päť strážią; tento súbor ich má doslovne:
//!
//! * **(a)** split je v `splits_preview` so správnou sumou v i64 minor
//!   units a s kategóriou **tak, ako ju reportuje zdrojový model**
//!   (starý `CATEGID`+`SUBCATEGID` aj nový `CATEGORYID`, WI 241)
//!   (`wi256_split_v_obsahu_legacy_model`,
//!   `wi256_split_v_obsahu_novy_model_categoryid`),
//! * **(b)** riadok koša je v obsahu s `in_trash = true` a existujúce
//!   počty sa **nezmenia** (`wi256_kos_v_obsahu_in_trash_pocitadla_stale`),
//! * **(c)** pár prenosu je v `transfers_preview` so sumami oboch nôh,
//!   účtami, menami a menovitou mierkou
//!   (`wi256_transfer_par_sumy_ucty_mena_mierka`,
//!   `wi256_transfer_scale_unknown_menovity_nie_tiche_2`),
//! * **(d)** náhľad **nezapisuje**: log ani projekcia sa nezmenia
//!   (`wi256_nahlad_nezapise_log_ni_projekciu` — stráž WI 251 musí
//!   zostať zelená aj s novými poľami),
//! * **(e)** JSON odpovede REST náhľadu obsahuje **neprázdne**
//!   `splits_preview` aj `transfers_preview`
//!   (`wi256_rest_json_obsahuje_splits_a_transfers`).
//!
//! **Syntetické vstupy (D-134):** `.mmb` je SQLite databáza, ktorú
//! postavil test cez rusqlite — NIE MMEX fixtura (WI 216: všetkých
//! 8 slotov manifestu je prázdnych). Názvy tabuliek/stĺpcov pochádzajú
//! z opisu formátu doc 1019 §3. Clean-room D-104: kód MMEX sa nečítal.
//!
//! Peniaze: i64 **minor units** (D-35), mierka VŽDY zo zdroja
//! (`CURRENCYFORMATS_V1.SCALE` meny zdrojového účta), nikdy tiché `2`
//! (WI 222). Prasknuté referencie zostávajú menovité chyby s ID (D-135),
//! nikdy tiché zahodenie.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use node::api::SharedStore;
use node::modules::finance::{REST_RIGHTS, ROUTES};
use node::modules::finance_mmex::open_mmb_readonly;
use node::modules::finance_mmex_map::{preview_mmb, TransferScaleSource};
use node::store::Store;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- REST helpery (vzor `finance_wi251_mmex_import_preview.rs`) -------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi256-test-media")),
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
    s.put_session(
        &node::auth::hash_session_token(&token),
        &acc.id,
        now(),
        3600,
    )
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
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 26)
        .await
        .unwrap();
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
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    let json = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|e| panic!("nie JSON pre {method} {path}: {e}"))
    };
    (status, json)
}

async fn create_book_as(
    app: &axum::Router,
    shared: &SharedStore,
    username: &str,
) -> (String, String) {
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
    (resp["book"]["book_id"].as_str().unwrap().to_string(), token)
}

/// Počet riadkov projekčnej tabuľky (priamo v úložni, nie cez REST).
fn projection_rows(shared: &SharedStore, sql: &str) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, [], |row| row.get::<_, i64>(0))
        .unwrap_or(0)
}

// --- syntetická `.mmb` (scaffholding, NIE MMEX fixtura — D-134, WI 216) -----

fn tmp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("myhsn-wi256-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dočasný adresár");
    dir
}

/// Schéma scaffoldingu — názvy z doc 1019 §3 (opis formátu, NIE kód MMEX).
/// Oproti WI 251 doplnené `SPLITTRANSACTIONS_V1` (vr. `NOTES`/`DELETEDTIME`)
/// a `TRANSLINK_V1` v tvare PÁROVÉHO PRENOSU (stĺpce `TransID`/`ToTransID`
/// s veľkým T — zámerne mixed-case, náhľad ich MUSÍ nájsť bez ohľadu na
/// veľkosť písmen, `col_idx`). Prvý stĺpec každej zoznamovej tabuľky je ID.
#[rustfmt::skip]
fn create_scaffold_schema(conn: &Connection) {
    conn.execute_batch(
        "CREATE TABLE INFOTABLE_V1 (rid INTEGER PRIMARY KEY, key TEXT, value TEXT);
         CREATE TABLE ACCOUNTLIST_V1 (ACCOUNTID INTEGER PRIMARY KEY, ACCOUNTNAME TEXT, ACCOUNTTYPE TEXT, STATUS TEXT, CURRENCYID INTEGER, ACCESSINFO TEXT, INITIALBAL REAL);
         CREATE TABLE CURRENCYFORMATS_V1 (CURRENCYID INTEGER PRIMARY KEY, CURRENCYNAME TEXT, PFX_SYMBOL TEXT, SFX_SYMBOL TEXT, DECIMAL_POINT TEXT, GROUP_SEPARATOR TEXT, UNIT_NAME TEXT, CENT_NAME TEXT, SCALE INTEGER, BASECONVRATE REAL, CURRENCY_SYMBOL TEXT, CURRENCY_TYPE TEXT);
         CREATE TABLE CHECKINGACCOUNT_V1 (TRANSID INTEGER PRIMARY KEY, ACCOUNTID INTEGER, TOACCOUNTID INTEGER, PAYEEID INTEGER, TRANSCODE TEXT, TRANSAMOUNT REAL, TOTRANSAMOUNT REAL, STATUS TEXT, TRANSACTIONNUMBER TEXT, NOTES TEXT, CATEGID INTEGER, TRANSDATE TEXT, LASTUPDATEDTIME TEXT, DELETEDTIME TEXT);
         CREATE TABLE SPLITTRANSACTIONS_V1 (SPLITTRANSID INTEGER PRIMARY KEY, TRANSID INTEGER, CATEGID INTEGER, SUBCATEGID INTEGER, SPLITTRANSAMOUNT REAL, NOTES TEXT, DELETEDTIME TEXT);
         CREATE TABLE CATEGORY_V1 (CATEGID INTEGER PRIMARY KEY, CATEGNAME TEXT, ACTIVE INTEGER, PARENTID INTEGER);
         CREATE TABLE PAYEE_V1 (PAYEEID INTEGER PRIMARY KEY, PAYEENAME TEXT, CATEGID INTEGER, ACTIVE INTEGER);
         CREATE TABLE TRANSLINK_V1 (TRANSLINKID INTEGER PRIMARY KEY, TransID INTEGER, ToTransID INTEGER, DELETEDTIME TEXT);",
    )
    .expect("schéma scaffoldingu (doc 1019 §3)");
}

fn info(conn: &Connection, key: &str, value: &str) {
    conn.execute(
        "INSERT INTO INFOTABLE_V1 (key, value) VALUES (?1, ?2)",
        rusqlite::params![key, value],
    )
    .expect("INFOTABLE riadok");
}

/// Postaví **scaffholdingovú** `.mmb` — NIE je to MMEX-om vygenerovaný
/// súbor. `user_version=19`, `DATAVERSION=19`.
fn scaffold_db(path: &Path) {
    let conn = Connection::open(path).expect("vytvoriť scaffolding DB");
    create_scaffold_schema(&conn);
    info(&conn, "DATAVERSION", "19");
    info(&conn, "USERNAME", "scaffold-nie-mmex");
    info(&conn, "BASECURRENCYID", "1");
    conn.execute_batch("PRAGMA user_version = 19;")
        .expect("user_version");
    drop(conn);
}

fn open(path: &Path) -> node::modules::finance_mmex::MmbFile {
    open_mmb_readonly(path, 64 * 1024 * 1024).expect("scaffholding sa otvorí")
}

/// `SCALE=100` → 2 desatinné miesta (mocnina desiatky; `SCALE=2` by
/// mierku NEurčil — WI 222, nikdy tiché `2`).
fn add_currency(conn: &Connection, id: i64, symbol: &str, scale: i64) {
    conn.execute(
        "INSERT INTO CURRENCYFORMATS_V1 (CURRENCYID, CURRENCYNAME, SCALE, CURRENCY_SYMBOL, CURRENCY_TYPE) VALUES (?1, ?2, ?3, ?4, 'Fiat')",
        rusqlite::params![id, symbol, scale, symbol],
    )
    .expect("mena");
}

fn add_account(conn: &Connection, id: i64, name: &str, currency: i64) {
    conn.execute(
        "INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, CURRENCYID) VALUES (?1, ?2, 'Checking', 'Open', ?3)",
        rusqlite::params![id, name, currency],
    )
    .expect("účet");
}

fn add_txn(
    conn: &Connection,
    id: i64,
    account: i64,
    amount: f64,
    code: &str,
    deleted: Option<&str>,
) {
    conn.execute(
        "INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, CATEGID, TRANSDATE, DELETEDTIME) VALUES (?1, ?2, -1, -1, ?3, ?4, ?4, '', -1, '2026-01-05', ?5)",
        rusqlite::params![id, account, code, amount, deleted],
    )
    .expect("transakcia");
}

/// Split starého modelu (`CATEGID`+`SUBCATEGID`); `sub` = `None` → stĺpec
/// dostane `-1` = NENASTAVENÉ (doc 1019 §3), NIE dangling. `allow` len
/// preto, že je to testový scaffholding-fixture — 8 argumentov je tu
/// prehľadnejších ako štruktúra.
#[allow(clippy::too_many_arguments)]
fn add_split(
    conn: &Connection,
    id: i64,
    trans: i64,
    cat: i64,
    sub: Option<i64>,
    amount: f64,
    notes: Option<&str>,
    deleted: Option<&str>,
) {
    conn.execute(
        "INSERT INTO SPLITTRANSACTIONS_V1 (SPLITTRANSID, TRANSID, CATEGID, SUBCATEGID, SPLITTRANSAMOUNT, NOTES, DELETEDTIME) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        rusqlite::params![id, trans, cat, sub.unwrap_or(-1), amount, notes, deleted],
    )
    .expect("riadok rozdelenia");
}

/// Pár prenosu (WI 246): jeden riadok definuje pár NARAZ.
fn add_link(conn: &Connection, id: i64, a: i64, b: i64, deleted: Option<&str>) {
    conn.execute(
        "INSERT INTO TRANSLINK_V1 (TRANSLINKID, TransID, ToTransID, DELETEDTIME) VALUES (?1, ?2, ?3, ?4)",
        rusqlite::params![id, a, b, deleted],
    )
    .expect("riadok TRANSLINK_V1 (párový prenos)");
}

// ===========================================================================
// (a) split v `splits_preview` — suma v i64 minor units + kategória
//     starého modelu (CATEGID+SUBCATEGID, názov z SUBCATEGORY_V1)
// ===========================================================================

#[test]
fn wi256_split_v_obsahu_legacy_model() {
    let dir = tmp_dir("legacy");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        // starý model: CATEGORY_V1 BEZ PARENTID + SUBCATEGORY_V1
        conn.execute_batch(
            "DROP TABLE CATEGORY_V1;
             CREATE TABLE CATEGORY_V1 (CATEGID INTEGER PRIMARY KEY, CATEGNAME TEXT, ACTIVE INTEGER);
             CREATE TABLE SUBCATEGORY_V1 (SUBCATID INTEGER PRIMARY KEY, SUBCATEGNAME TEXT, CATEGID INTEGER);",
        )
        .expect("starý kategóriový model (doc 1019 §2)");
        conn.execute(
            "INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE) VALUES (20, 'Jedlo', 1)",
            [],
        )
        .expect("kategória");
        conn.execute(
            "INSERT INTO SUBCATEGORY_V1 (SUBCATID, SUBCATEGNAME, CATEGID) VALUES (40, 'Diet', 20)",
            [],
        )
        .expect("podkategória");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "účt", 1);
        // hlavička -50.00 = súčet splitov (20.75 + 29.25), žiadny
        // `split_sum_mismatch` — guard WI 244 sa NESMIE zmeniť
        add_txn(&conn, 100, 10, -50.0, "Withdrawal", None);
        add_split(
            &conn,
            150,
            100,
            20,
            Some(40),
            -20.75,
            Some("dietny obed"),
            None,
        );
        add_split(&conn, 151, 100, 20, None, -29.25, None, None);
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi256-legacy");

    assert_eq!(
        p.splits_preview.len(),
        2,
        "oba riadky s platným TRANSID v obsahu"
    );
    let s0 = &p.splits_preview[0];
    assert_eq!(s0.source_id, 150);
    assert_eq!(s0.trans_id, 100);
    // starý model: surové CATEGID+SUBCATEGID
    assert_eq!(s0.category_id, Some(20), "CATEGID musí ostať surové");
    assert_eq!(s0.subcategory_id, Some(40), "SUBCATEGID musí ostať surové");
    // názov sa líši od rodiča — resolúcia musí siahnuť do SUBCATEGORY_V1
    assert_eq!(s0.category_name.as_deref(), Some("Diet"));
    // i64 minor units (D-35): -20.75 → -2075 pri SCALE=100
    assert_eq!(s0.amount_minor, Some(-2075));
    assert_eq!(s0.notes.as_deref(), Some("dietny obed"));
    assert!(!s0.in_trash);

    let s1 = &p.splits_preview[1];
    assert_eq!(s1.source_id, 151);
    // `-1` = NENASTAVENÉ (doc §3) — reportované surovo, NIE zahodené
    assert_eq!(s1.subcategory_id, Some(-1));
    // bez podkategórie → názov rodiča z CATEGORY_V1
    assert_eq!(s1.category_name.as_deref(), Some("Jedlo"));
    assert_eq!(s1.amount_minor, Some(-2925));
    assert_eq!(s1.notes, None, "NOTES NULL → None, nie prázdny reťazec");
    assert!(!s1.in_trash);

    // guard WI 244 zostáva zelený: súčet sedí → žiadne varovanie
    assert!(
        !p.warnings.iter().any(|w| w.contains("split_sum_mismatch")),
        "súčet splitov sedí, guard sa nesmie spustiť: {:?}",
        p.warnings
    );
}

// ===========================================================================
// (a′) split v `splits_preview` — NOVÝ model (CATEGORYID, 1.8+);
//      ner resolvoiteľná kategória → None s ID stále prítomným (D-135)
// ===========================================================================

#[test]
fn wi256_split_v_obsahu_novy_model_categoryid() {
    let dir = tmp_dir("novy");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        // nový model: CATEGORY_V1 s PARENTID (podkategórie v tej istej
        // tabuľke), SUBCATEGORY_V1 NEexistuje
        conn.execute_batch(
            "DROP TABLE SPLITTRANSACTIONS_V1;
             CREATE TABLE SPLITTRANSACTIONS_V1 (SPLITTRANSID INTEGER PRIMARY KEY, TRANSID INTEGER, CATEGORYID INTEGER, SPLITTRANSAMOUNT REAL, NOTES TEXT, DELETEDTIME TEXT);",
        )
        .expect("split tabuľka nového modelu (CATEGORYID)");
        conn.execute_batch(
            "INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE, PARENTID) VALUES (30, 'Doprava', 1, -1);
             INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE, PARENTID) VALUES (31, 'Autobus', 1, 30);",
        )
        .expect("kategórie nového modelu");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "účt", 1);
        add_txn(&conn, 100, 10, -12.0, "Withdrawal", None);
        conn.execute(
            "INSERT INTO SPLITTRANSACTIONS_V1 (SPLITTRANSID, TRANSID, CATEGORYID, SPLITTRANSAMOUNT, NOTES) VALUES (150, 100, 31, -12.0, NULL)",
            [],
        )
        .expect("split nového modelu");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi256-novy");

    assert_eq!(p.splits_preview.len(), 1);
    let s = &p.splits_preview[0];
    // nový model: surové CATEGORYID, žiadne SUBCATEGID
    assert_eq!(s.category_id, Some(31), "CATEGORYID musí ostať surové");
    assert_eq!(
        s.subcategory_id, None,
        "SUBCATEGID v tomto tvare neexistuje"
    );
    assert_eq!(s.category_name.as_deref(), Some("Autobus"));
    assert_eq!(s.amount_minor, Some(-1200));
}

#[test]
fn wi256_kategoria_neresolvitelna_none_s_id_pritomnym() {
    let dir = tmp_dir("nameless");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        // CATEGORY_V1 bez stĺpca názvu → názov NIE je resolvoiteľný,
        // ale ID musí ostať prítomné (D-135, nikdy tiché zahodenie)
        conn.execute_batch(
            "DROP TABLE CATEGORY_V1;
             CREATE TABLE CATEGORY_V1 (CATEGID INTEGER PRIMARY KEY, ACTIVE INTEGER);",
        )
        .expect("CATEGORY_V1 bez NÁZVU (schema-tolerancia)");
        conn.execute(
            "INSERT INTO CATEGORY_V1 (CATEGID, ACTIVE) VALUES (20, 1)",
            [],
        )
        .expect("kategória bez názvu");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "účt", 1);
        add_txn(&conn, 100, 10, -5.0, "Withdrawal", None);
        add_split(&conn, 150, 100, 20, None, -5.0, None, None);
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi256-nameless");
    assert_eq!(p.splits_preview.len(), 1);
    let s = &p.splits_preview[0];
    assert_eq!(
        s.category_name, None,
        "názov nedokážem zistiť → None, nie hádanie"
    );
    assert_eq!(s.category_id, Some(20), "ID MUSÍ ostať prítomné (D-135)");
    assert_eq!(s.amount_minor, Some(-500));
}

// ===========================================================================
// (b) kôš v obsahu s `in_trash = true`; existujúce POČTY sa nemenia
// ===========================================================================

#[test]
fn wi256_kos_v_obsahu_in_trash_pocitadla_stale() {
    let dir = tmp_dir("kos");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        conn.execute(
            "INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE, PARENTID) VALUES (20, 'Jedlo', 1, -1)",
            [],
        )
        .expect("kategória");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "účt", 1);
        add_txn(&conn, 100, 10, -30.0, "Withdrawal", None);
        add_split(&conn, 150, 100, 20, None, -10.0, None, None);
        // kôš (D-09): DELETEDTIME neprázdny → riadok sa MAPUJE a počíta
        // v `trash`, nikdy hard delete
        add_split(
            &conn,
            151,
            100,
            20,
            None,
            -20.0,
            None,
            Some("2026-01-05 10:00:00"),
        );
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi256-kos");

    // obsah: obe položky, kôš so značkou
    assert_eq!(p.splits_preview.len(), 2, "kôš je v OBSAHU, nie zahodený");
    assert!(!p.splits_preview[0].in_trash);
    assert!(
        p.splits_preview[1].in_trash,
        "riadok s DELETEDTIME → in_trash=true"
    );
    assert_eq!(p.splits_preview[1].source_id, 151);
    assert_eq!(p.splits_preview[1].amount_minor, Some(-2000));

    // EXISTUJÚCE počty (WI 244) sa NESMÚ zmeniť: kôš sa mapuje,
    // trash sa počíta zvlášť
    let tc = p
        .counts
        .iter()
        .find(|c| c.source_table == "SPLITTRANSACTIONS_V1")
        .expect("počty SPLITTRANSACTIONS");
    assert_eq!((tc.total, tc.mapped, tc.errors, tc.trash), (2, 2, 0, 1));
    // prítomnosť tabuľky je aj tak hlásená menovito (WI 244)
    assert!(p.warnings.iter().any(|w| w.contains("split_rows_present")));
}

// ===========================================================================
// (b′) prasknutý TRANSID: menovitá chyba (D-135), do OBSAHU nepatrí
// ===========================================================================

#[test]
fn wi256_dangling_transid_nieje_v_obsahu_chyba_menovita() {
    let dir = tmp_dir("dangling");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "účt", 1);
        add_split(&conn, 150, 999, -1, None, 25.0, None, None);
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi256-dangling");
    assert!(
        p.splits_preview.is_empty(),
        "riadok s prasknutým TRANSID nepatrí do obsahu (len menovitá chyba)"
    );
    let e = p
        .errors
        .iter()
        .find(|e| e.code == "mmex_dangling_ref" && e.source_table == "SPLITTRANSACTIONS_V1")
        .expect("prasknutý TRANSID MUSÍ zostať menovitý mmex_dangling_ref (D-135)");
    assert_eq!(e.source_id, 150);
    assert!(e.detail.contains("999"));
}

// ===========================================================================
// (c) pár prenosu v `transfers_preview`: sumy oboch nôh, účty, meny,
//     mierka menovito (`account_currency`)
// ===========================================================================

#[test]
fn wi256_transfer_par_sumy_ucty_mena_mierka() {
    let dir = tmp_dir("transfer");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        // RÔZNE meny nôh (WI 248): EUR scale 100, JPY scale 1 (0 miest)
        add_currency(&conn, 1, "EUR", 100);
        add_currency(&conn, 2, "JPY", 1);
        add_account(&conn, 10, "EUR účt", 1);
        add_account(&conn, 11, "JPY účt", 2);
        add_txn(&conn, 100, 10, -10.0, "Transfer", None);
        add_txn(&conn, 101, 11, 1000.0, "Transfer", None);
        add_link(&conn, 200, 100, 101, None);
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi256-transfer");

    assert_eq!(p.transfers_preview.len(), 1, "pár z TRANSLINK_V1 v obsahu");
    let t = &p.transfers_preview[0];
    assert_eq!(t.trans_id, 100, "trans_id = noha „z“ (TransID)");
    assert_eq!(t.to_trans_id, 101, "to_trans_id = noha „do“ (ToTransID)");
    assert_eq!(t.from_account_id, Some(10));
    assert_eq!(t.to_account_id, Some(11));
    // i64 minor units v mene PRÍSLUŠNÉHO účta (D-35, WI 248):
    // EUR -10.00 → -1000; JPY 1000.00 scale 1 → 1000 (nula miest)
    assert_eq!(t.from_amount_minor, Some(-1000));
    assert_eq!(t.to_amount_minor, Some(1000));
    // surové CURRENCYID účtov nôh
    assert_eq!(t.from_currency_id, Some(1));
    assert_eq!(t.to_currency_id, Some(2));
    // mierka menovito zo zdroja (nikdy tiché `2`, WI 222)
    assert_eq!(t.scale_source_named, TransferScaleSource::AccountCurrency);

    // guard WI 246 zostáva zelený: |minor| oboch strán sedia (1000/1000)
    assert!(
        !p.warnings
            .iter()
            .any(|w| w.contains("translink_amount_mismatch")),
        "|minor| oboch strán sedia, guard sa nesmie spustiť: {:?}",
        p.warnings
    );
}

// ===========================================================================
// (c′) noha bez čitateľnej mierky: `scale_source_named = unknown`,
//      suma `None` — nikdy tiché `2` (WI 222); guard WI 246 bez zmeny
// ===========================================================================

#[test]
fn wi256_transfer_scale_unknown_menovity_nie_tiche_2() {
    let dir = tmp_dir("scale-unknown");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "EUR účt", 1);
        // účet 11 ukazuje na CURRENCYID 99, ktorý v zdroji NIE je →
        // mierka nohy „do“ nie je zistená
        add_account(&conn, 11, "bez meny", 99);
        add_txn(&conn, 100, 10, -10.0, "Transfer", None);
        add_txn(&conn, 101, 11, 1000.0, "Transfer", None);
        add_link(&conn, 200, 100, 101, None);
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi256-scale-unknown");

    assert_eq!(
        p.transfers_preview.len(),
        1,
        "pár je v OBSAHU aj bez mierky"
    );
    let t = &p.transfers_preview[0];
    // noha s mierkou: i64 minor units; noha bez mierky: None, NIE hádanie
    assert_eq!(t.from_amount_minor, Some(-1000));
    assert_eq!(t.to_amount_minor, None, "bez mierky žiadna tichá konverzia");
    assert_eq!(t.scale_source_named, TransferScaleSource::Unknown);
    assert_eq!(t.to_currency_id, Some(99), "surové ID meny ostáva prítomné");
    // existujúce varovanie WI 246 bez zmeny
    assert!(
        p.warnings
            .iter()
            .any(|w| w.contains("translink_scale_unknown")),
        "mierka nezistená MUSÍ zostať menovité varovanie (WI 246): {:?}",
        p.warnings
    );
}

// ===========================================================================
// (c″) self-pair: menovité varovanie WI 246, do obsahu NEPATRÍ
// ===========================================================================

#[test]
fn wi256_self_pair_nieje_par_v_obsahu() {
    let dir = tmp_dir("selfpair");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "účt", 1);
        add_txn(&conn, 100, 10, -10.0, "Transfer", None);
        add_link(&conn, 200, 100, 100, None);
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi256-selfpair");
    assert!(
        p.transfers_preview.is_empty(),
        "self-pair nie je pár — ostáva menovité varovanie (WI 246)"
    );
    assert!(
        p.warnings.iter().any(|w| w.contains("translink_self_pair")),
        "self-pair MUSÍ zostať menovité varovanie: {:?}",
        p.warnings
    );
}

// ===========================================================================
// (e) REST: JSON náhľadu obsahuje NEPRÁZDNE `splits_preview`
//     aj `transfers_preview` (scaffholding rozšírený o split + pár)
// ===========================================================================

/// Scaffholdingová `.mmb` rozšírená o `SPLITTRANSACTIONS_V1` (vr. koša)
/// a `TRANSLINK_V1` v tvare páru — SYNTHETICKÁ, NIE MMEX fixtura (D-134).
fn scaffold_mmb_bytes(dir: &Path, tag: &str) -> Vec<u8> {
    let path = dir.join(format!("{tag}.mmb"));
    {
        let conn = Connection::open(&path).expect("scaffholding");
        create_scaffold_schema(&conn);
        conn.execute(
            "INSERT INTO INFOTABLE_V1 (key, value) VALUES ('DATAVERSION', '19')",
            [],
        )
        .expect("DATAVERSION");
        // SCALE=100 → 2 desatinné miesta (mocnina desiatky, WI 222)
        conn.execute(
            "INSERT INTO CURRENCYFORMATS_V1 (CURRENCYID, CURRENCYNAME, SCALE, CURRENCY_SYMBOL, CURRENCY_TYPE) VALUES (1, 'Euro', 100, 'EUR', 'Fiat')",
            [],
        )
        .expect("mena");
        conn.execute(
            "INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, CURRENCYID, INITIALBAL) VALUES (1, 'Bežný účet', 'Checking', 'Open', 1, 100.00)",
            [],
        )
        .expect("účet 1");
        conn.execute(
            "INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, CURRENCYID, INITIALBAL) VALUES (2, 'Meneový účet', 'Checking', 'Open', 1, 0.00)",
            [],
        )
        .expect("účet 2");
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
        // pár prenosu (WI 246 tvar): -50.00 z účtu 1 → +50.00 na účet 2
        conn.execute(
            "INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, CATEGID, TRANSDATE) VALUES (3, 1, -1, -1, 'Transfer', -50.00, -50.00, '', -1, '2026-01-07')",
            [],
        )
        .expect("transakcia 3 (noha z)");
        conn.execute(
            "INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, CATEGID, TRANSDATE) VALUES (4, 2, -1, -1, 'Transfer', 50.00, 50.00, '', -1, '2026-01-07')",
            [],
        )
        .expect("transakcia 4 (noha do)");
        // split: -5.00 + -7.50 = -12.50 = hlavička → guard WI 244 nesedí
        conn.execute(
            "INSERT INTO SPLITTRANSACTIONS_V1 (SPLITTRANSID, TRANSID, CATEGID, SUBCATEGID, SPLITTRANSAMOUNT, NOTES, DELETEDTIME) VALUES (10, 2, 1, -1, -5.00, 'dvojity nakup', NULL)",
            [],
        )
        .expect("split 10");
        conn.execute(
            "INSERT INTO SPLITTRANSACTIONS_V1 (SPLITTRANSID, TRANSID, CATEGID, SUBCATEGID, SPLITTRANSAMOUNT, NOTES, DELETEDTIME) VALUES (11, 2, 1, -1, -7.50, NULL, '2026-01-05 10:00:00')",
            [],
        )
        .expect("split 11 (kôš)");
        conn.execute(
            "INSERT INTO TRANSLINK_V1 (TRANSLINKID, TransID, ToTransID, DELETEDTIME) VALUES (300, 3, 4, NULL)",
            [],
        )
        .expect("pár prenosu");
        conn.execute_batch("PRAGMA user_version = 19;")
            .expect("user_version");
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").ok();
    }
    std::fs::read(&path).expect("bajty scaffholdingu")
}

#[tokio::test]
async fn wi256_rest_json_obsahuje_splits_a_transfers() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi256-rest").await;

    let dir = tmp_dir("rest");
    let bytes = scaffold_mmb_bytes(&dir, "scaffold");

    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/preview"),
        Some(&token),
        bytes,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "náhľad: {resp}");
    let preview = &resp["preview"];

    // (e) splits_preview: NEPRÁZDNE, s minor units a kategóriou
    let splits = preview["splits_preview"]
        .as_array()
        .expect("`splits_preview` MUSÍ byť pole v JSON náhľadu (WI 256)");
    assert_eq!(splits.len(), 2, "oba split riadky v JSON: {splits:?}");
    assert_eq!(splits[0]["source_id"], json!(10));
    assert_eq!(splits[0]["trans_id"], json!(2));
    assert_eq!(splits[0]["category_id"], json!(1));
    assert_eq!(splits[0]["category_name"], json!("Jedlo"));
    assert_eq!(
        splits[0]["amount_minor"],
        json!(-500),
        "i64 minor units v JSON"
    );
    assert_eq!(splits[0]["notes"], json!("dvojity nakup"));
    assert_eq!(splits[0]["in_trash"], json!(false));
    assert_eq!(splits[1]["in_trash"], json!(true), "kôš so značkou v JSON");
    assert_eq!(splits[1]["amount_minor"], json!(-750));
    assert_eq!(splits[1]["notes"], json!(null), "NOTES NULL → JSON null");

    // (e) transfers_preview: NEPRÁZDNE, sumy oboch nôh + menovitá mierka
    let transfers = preview["transfers_preview"]
        .as_array()
        .expect("`transfers_preview` MUSÍ byť pole v JSON náhľadu (WI 256)");
    assert_eq!(transfers.len(), 1, "pár prenosu v JSON: {transfers:?}");
    assert_eq!(transfers[0]["trans_id"], json!(3));
    assert_eq!(transfers[0]["to_trans_id"], json!(4));
    assert_eq!(transfers[0]["from_account_id"], json!(1));
    assert_eq!(transfers[0]["to_account_id"], json!(2));
    assert_eq!(transfers[0]["from_amount_minor"], json!(-5000));
    assert_eq!(transfers[0]["to_amount_minor"], json!(5000));
    assert_eq!(transfers[0]["from_currency_id"], json!(1));
    assert_eq!(transfers[0]["to_currency_id"], json!(1));
    assert_eq!(
        transfers[0]["scale_source_named"],
        json!("account_currency"),
        "mierka menovito (had_case cez serde snake_case)"
    );

    // aditivita: existujúce polia náhľadu sú stále prítomné
    assert!(preview["counts"].is_array(), "počty WI 244/251 ostávajú");
    assert!(preview["map_records"].is_array(), "map_records ostávajú");
    assert!(preview["transfer_legs"].is_array(), "nohy WI 248 ostávajú");
}

// ===========================================================================
// (d) report-only: náhľad NEZAPÍŠE log ani projekciu (stráž WI 251 musí
//     zostať zelená aj s novými poľami)
// ===========================================================================

#[tokio::test]
async fn wi256_nahlad_nezapise_log_ni_projekciu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi256-nowrite").await;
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
    // náhľad s novými poľami — práve toto volanie je predmetom stráže
    assert!(
        !resp["preview"]["splits_preview"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        !resp["preview"]["transfers_preview"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    let (status2, _) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/preview"),
        Some(&token),
        bytes,
    )
    .await;
    assert_eq!(status2, StatusCode::OK, "druhý náhľad: {status2}");

    // log ani projekcia sa NEZMENILI (WI 251; WI 256 je report-only)
    assert_eq!(
        shared.lock().unwrap().record_count().unwrap(),
        records_before,
        "náhľad MUSÍ nezapísať do logu (WI 251 stráž)"
    );
    assert_eq!(
        projection_rows(&shared, "SELECT COUNT(1) FROM fin_account"),
        accounts_before,
        "náhľad MUSÍ nezapísať do projekcie fin_account"
    );
    assert_eq!(
        projection_rows(&shared, "SELECT COUNT(1) FROM fin_transaction"),
        txns_before,
        "náhľad MUSÍ nezapísať do projekcie fin_transaction"
    );
}

// --- deklarácia routy (lokálna poistka, vzor WI 251) ------------------------

#[test]
fn wi256_routa_nadale_deklarovana_v_routes_a_rights() {
    let path = "/m/finance/books/{b}/import/preview";
    assert!(
        ROUTES
            .iter()
            .any(|(p, m)| *p == path && *m == axum::http::Method::POST),
        "`ROUTES` musí obsahovať POST {path}"
    );
    assert!(
        REST_RIGHTS
            .iter()
            .any(|r| r.path == path && r.method == "POST"),
        "`REST_RIGHTS` musí obsahovať {path}"
    );
}
