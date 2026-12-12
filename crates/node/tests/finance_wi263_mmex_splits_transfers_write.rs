#![cfg(feature = "module-finance")]
//! **WI 263 (F19e-3):** reálny zápis splitov + väzby prevodov z MMEX
//! importu. Migrácia **V16 `fin_transfer_link`** — tabuľa **NÔH** podľa
//! záväznej úpravy M2 v rozhodnutí **#3243** (karta WI 263): jeden riadok
//! na nohu, dva riadky na `link_id` (A→B, B→A), PK `(book_id, tx_id)`
//! DB-enforced zakazuje dvojité viazanie nohy v **oboch** slotoch.
//! `FIN_SCHEMA_VERSION` 15 → **16** (D-62: ladder V16 priradený tomuto
//! rezu), `FIN_PROJECTION_VERSION` ostáva **12** (tabuľa nemení čítania
//! kníh — feed), `OP_TYPES` ostáva **37** (splits aj väzba idú ako `data.*`
//! na `txn_create`).
//!
//! Write-cesta: `fin.op` → `parse_op` → `gate_op` → `apply_op` v JEDNEJ
//! `store.transactional` (D-37, žiadny priamy INSERT), rollback,
//! all-or-nothing. Split rows idú do existujúcej `fin_tx_split`
//! (MIGRATION_V6) — bez novej schémy.
//!
//! Stráže tohto súboru (mená DOSLOVNE podľa karty):
//! `wi263_split_rows_sa_realne_zapisuju_do_fin_tx_split`,
//! `wi263_druhy_import_nula_riadkov_vratane_fin_tx_split_a_fin_transfer_link`,
//! `wi263_noha_viazana_dvakrat_hlasny_transfer_leg_already_linked`,
//! `wi263_link_id_ma_prave_dva_riadky_a_kanonika_min_max`,
//! `wi263_unlink_zneplatni_OBE_nohy_sucasne`,
//! `wi263_rollback_zlyhaneho_importu_nezanecha_polozapisane_data_vratane_linkov`,
//! `wi263_sum_splitov_ne_rovna_sa_sum_hlavicky_hlasny_import_split_sum_mismatch`,
//! `wi263_ladder_version_piny_sedia`.
//!
//! **Syntetické vstupy (D-134):** `.mmb` je SQLite databáza, ktorú
//! postavil test cez rusqlite — **NIE je to MMEX-om vygenerované**
//! (WI 216: všetkých 8 slotov manifestu je prázdnych). Názvy
//! tabuliek/stĺpcov pochádzajú z opisu formátu doc 1019 §3.
//! Clean-room D-104: kód MMEX som nečítal.
//!
//! Peniaze: i64 **minor units** (D-35), mierka VŽDY zo zdroja
//! (`CURRENCYFORMATS_V1.SCALE`), nikdy `f64`, nikdy tiché `2` (WI 222);
//! split dedí mierku transakcie.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use node::api::SharedStore;
use node::modules::finance::mmex_import::import_mmb;
use node::modules::finance::transfer_link;
use node::modules::finance::{gate_op, parse_op, FIN_PROJECTION_VERSION, FIN_SCHEMA_VERSION};
use node::modules::finance_mmex::open_mmb_readonly;
use myhsn_core::modules::Module; // FINANCE.migrations()
use node::store::Store;
use rusqlite::Connection;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- REST helpery (vzor `finance_wi258_..._plan.rs`) ------------------------

const PHC: &str =
    "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHRzYWx0c2ExMg$c2lnbmlnLXNpZ25pZ2wtc2lnbmlnbC1zaWduaWdsLXNpZ25pZ2w";

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().expect("úložňa")))
}

fn router(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi263-test-media")),
        node::calls::CallsState::off(shared.clone()),
        &node::cors::HttpConfig::default(),
        std::sync::Arc::new(node::roles::AuthConfig::default()),
        node::modules::ModulesConfig::default(),
        std::sync::Arc::new(node::caps::CreateGate::new(
            node::caps::ChannelsConfig::default(),
        )),
    )
}

fn session(shared: &SharedStore, username: &str) -> ([u8; 32], String) {
    let now = std::time::UNIX_EPOCH.elapsed().expect("hodiny").as_secs();
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let acc = s.create_account(username, PHC, now).expect("účet");
    let token = node::auth::new_session_token();
    s.put_session(&node::auth::hash_session_token(&token), &acc.id, now, 3600)
        .expect("session");
    (acc.id, myhsn_core::record::to_hex(&token))
}

async fn call(
    app: &axum::Router,
    method: Method,
    path: &str,
    token: Option<&str>,
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value) {
    let mut builder = Request::builder().method(method.clone()).uri(path);
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    let req = match body {
        Some(b) => {
            builder = builder.header("content-type", "application/json");
            builder.body(Body::from(b.to_string())).expect("request")
        }
        None => builder.body(Body::empty()).expect("request"),
    };
    let resp = app.clone().oneshot(req).await.expect("oneshot");
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .expect("telo");
    let json: serde_json::Value = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes).expect("JSON odpoveď")
    };
    (status, json)
}

/// (autor = Vlastník knihy, book_id) — kniha vzniká REST route, teda
/// tou istou produkčnou write-cestou ako iné finance testy (D-37).
fn setup_book(shared: &SharedStore, tag: &str) -> ([u8; 32], String) {
    let app = router(shared.clone());
    let (author, token) = session(shared, &format!("wi263-{tag}"));
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let (status, resp) = rt.block_on(call(
        &app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        Some(json!({"name": format!("kniha-{tag}"), "template": "empty"})),
    ));
    assert_eq!(status, StatusCode::CREATED, "kniha sa má vytvoriť: {resp}");
    let book_id = resp["book"]["book_id"].as_str().expect("book_id").to_string();
    (author, book_id)
}

/// Počty riadkov vo VŠETKÝCH zapísaných tabuľkách — vrátane NOVOVÝCH
/// `fin_tx_split` a `fin_transfer_link` (WI 263). Druhý import MUSÍ
/// nechať všetky identické (idempotencia: fingerprint + `op_id` +
/// marker `fin_applied_op`).
fn store_counts(shared: &SharedStore) -> (i64, i64, i64, i64, i64, i64, i64, i64) {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let c = s.read_conn();
    let q = |sql: &str| c.query_row(sql, [], |r| r.get::<_, i64>(0)).expect("počet");
    (
        q("SELECT COUNT(*) FROM fin_account"),
        q("SELECT COUNT(*) FROM fin_category"),
        q("SELECT COUNT(*) FROM fin_payee"),
        q("SELECT COUNT(*) FROM fin_transaction"),
        q("SELECT COUNT(*) FROM fin_tx_split"),
        q("SELECT COUNT(*) FROM fin_transfer_link"),
        q("SELECT COUNT(*) FROM fin_applied_op"),
        q("SELECT COUNT(*) FROM records"),
    )
}

/// Otvorí scaffholding read-only (rovnaký strop ako WI 258).
fn open(path: &Path) -> node::modules::finance_mmex::MmbFile {
    open_mmb_readonly(path, 64 * 1024 * 1024).expect("scaffholding sa otvorí")
}

fn limits() -> myhsn_core::modules::ModuleLimits {
    myhsn_core::modules::ModuleLimits::new(std::collections::BTreeMap::new())
}

// --- syntetická `.mmb` (scaffholding, NIE MMEX fixtura — D-134, WI 216) -----

fn tmp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("myhsn-wi263-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dočasný adresár");
    dir
}

/// Schéma scaffoldingu — názvy z doc 1019 §3 (opis formátu, NIE kód MMEX).
/// Rovnaký tvar ako WI 256/258. Prvý stĺpec každej zoznamovej tabuľky je ID.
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

/// Postaví **scaffholdingovú** `.mmb` — **NIE je to MMEX-om vygenerovaný
/// súbor** (WI 216: MMEX-fixtúry nie sú dodané, osem slotov je prázdnych).
fn scaffold_db(path: &Path) {
    let conn = Connection::open(path).expect("scaffolding");
    create_scaffold_schema(&conn);
    conn.execute(
        "INSERT INTO INFOTABLE_V1 (key, value) VALUES ('DATAVERSION', '19')",
        [],
    )
    .expect("INFOTABLE DATAVERSION");
    conn.execute(
        "INSERT INTO INFOTABLE_V1 (key, value) VALUES ('USERNAME', 'scaffold-nie-mmex')",
        [],
    )
    .expect("INFOTABLE USERNAME");
    conn.execute(
        "INSERT INTO INFOTABLE_V1 (key, value) VALUES ('BASECURRENCYID', '1')",
        [],
    )
    .expect("INFOTABLE BASECURRENCYID");
    conn.execute_batch("PRAGMA user_version = 19;")
        .expect("user_version");
    drop(conn);
}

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

/// Hlavička `Withdrawal`/`Deposit` (splitová fixtúra): `TOACCOUNTID=-1`
/// = nevyplnené (doc 1019 §3), NIE dangling.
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

/// Noha párového prevodu: `Transfer` s `TOACCOUNTID` cieľa (aby aj
/// `build_plan` WI 250 riadok spracoval — WI 248 single-row tvar).
fn add_transfer_leg(
    conn: &Connection,
    id: i64,
    account: i64,
    to_account: i64,
    amount: f64,
    to_amount: f64,
    deleted: Option<&str>,
) {
    conn.execute(
        "INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, CATEGID, TRANSDATE, DELETEDTIME) VALUES (?1, ?2, ?3, -1, 'Transfer', ?4, ?5, '', -1, '2026-02-02', ?6)",
        rusqlite::params![id, account, to_account, amount, to_amount, deleted],
    )
    .expect("noha prevodu");
}

/// Split starého modelu (`CATEGID`+`SUBCATEGID`); `sub=None` → `-1`
/// = NENASTAVENÉ (doc 1019 §3), NIE dangling.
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
fn add_link(conn: &Connection, id: i64, a: i64, b: i64) {
    conn.execute(
        "INSERT INTO TRANSLINK_V1 (TRANSLINKID, TransID, ToTransID) VALUES (?1, ?2, ?3)",
        rusqlite::params![id, a, b],
    )
    .expect("riadok TRANSLINK_V1 (párový prenos)");
}

/// Splitová fixtúra s **sediacim** invariantom: hlavička -50.00 EUR,
/// splits -20.75 + -29.25 (minor: -5000 = -2075 + -2925). SYNTHETICKÉ,
/// nie MMEX-om vygenerované.
fn split_fixture_ok(path: &Path) {
    scaffold_db(path);
    let conn = Connection::open(path).expect("scaffolding");
    conn.execute_batch(
        "INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE, PARENTID) VALUES (20, 'Jedlo', 1, -1);
         INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE, PARENTID) VALUES (40, 'Diet', 1, 20);",
    )
    .expect("kategórie");
    add_currency(&conn, 1, "EUR", 100);
    add_account(&conn, 10, "Euro ucet", 1);
    add_txn(&conn, 100, 10, -50.0, "Withdrawal", None);
    add_split(&conn, 150, 100, 20, Some(40), -20.75, Some("dietny obed"), None);
    add_split(&conn, 151, 100, 20, None, -29.25, None, None);
    drop(conn);
}

/// Fixtúra: sediaci split PLUS pár prevodu EUR↔MEY (rôzne miesty nôh).
/// SYNTHETICKÉ, nie MMEX-om vygenerované.
fn split_and_transfer_fixture(path: &Path) {
    split_fixture_ok(path);
    let conn = Connection::open(path).expect("scaffolding");
    // MEY: mierka 1000 → 3 desatinné miesta (nikdy tiché `2`, WI 222)
    add_currency(&conn, 2, "MEY", 1000);
    add_account(&conn, 11, "Mey ucet", 2);
    add_transfer_leg(&conn, 200, 10, 11, -12.50, -12.50, None);
    add_transfer_leg(&conn, 201, 11, 10, 12.50, 12.50, None);
    add_link(&conn, 300, 200, 201);
    drop(conn);
}

/// Fixtúra s **nesediacim** súčtom splitov: hlavička -50.00, splits
/// -20.00 + -20.00 (minor -4000 ≠ -5000). SYNTHETICKÉ.
fn split_fixture_mismatch(path: &Path) {
    scaffold_db(path);
    let conn = Connection::open(path).expect("scaffolding");
    conn.execute_batch(
        "INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE, PARENTID) VALUES (20, 'Jedlo', 1, -1);",
    )
    .expect("kategórie");
    add_currency(&conn, 1, "EUR", 100);
    add_account(&conn, 10, "Euro ucet", 1);
    add_txn(&conn, 100, 10, -50.0, "Withdrawal", None);
    add_split(&conn, 150, 100, 20, None, -20.00, None, None);
    add_split(&conn, 151, 100, 20, None, -20.00, None, None);
    drop(conn);
}

/// Jediný prevod (bez TRANSLINK-páru) — dve nohy viazané naraz.
fn single_transfer_fixture(path: &Path, deleted: Option<&str>) {
    scaffold_db(path);
    let conn = Connection::open(path).expect("scaffolding");
    add_currency(&conn, 1, "EUR", 100);
    add_account(&conn, 10, "Euro ucet", 1);
    add_account(&conn, 11, "Druhy ucet", 1);
    add_transfer_leg(&conn, 200, 10, 11, -12.50, -12.50, deleted);
    drop(conn);
}

// ===========================================================================
// (1) split rows sa reálne zapisujú do `fin_tx_split` (V6, bez novej schémy)
// ===========================================================================

#[test]
fn wi263_split_rows_sa_realne_zapisuju_do_fin_tx_split() {
    let dir = tmp_dir("split-write");
    let db = dir.join("scaffold.mmb");
    split_and_transfer_fixture(&db);

    let shared = store();
    let (author, book) = setup_book(&shared, "split-write");
    let file = open(&db);
    let out = import_mmb(&shared, &limits(), &author, &book, &file, "wi263-1")
        .expect("import MUSÍ prejsť (sediaca fixtúra)");

    // plán hlási počty, ktoré sa SKUTOČNE zapísali
    assert_eq!(
        out.plan
            .per_table
            .iter()
            .find(|(t, _)| *t == "fin_transaction")
            .map(|(_, c)| *c),
        Some(5),
        "1 hlavička + 4 nohy prevodu (2 riadky × 2 legy)"
    );

    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let c = s.read_conn();
    let splits: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM fin_tx_split WHERE book_id = ?1",
            rusqlite::params![book],
            |r| r.get(0),
        )
        .expect("počet");
    assert_eq!(
        splits, 2,
        "WI 263: split rows sa reálne zapisujú do fin_tx_split (V6)"
    );
    // sumy splitov v mierke HLAVIČKY (i64 minor → desatinný text, D-35):
    // -20.75 / -29.25; súčet voči hlavičke strážila BRÁNA F18d pri zápise
    // (import prešiel = sedí), tu kontrolujeme hodnoty a znamienko
    let amounts: Vec<i64> = c
        .prepare("SELECT amount FROM fin_tx_split WHERE book_id = ?1 ORDER BY amount")
        .expect("prepare")
        .query_map(
            rusqlite::params![book],
            |r| r.get(0),
        )
        .expect("sumy")
        .collect::<Result<_, _>>()
        .expect("sumy");
    assert_eq!(
        amounts,
        vec![2075, 2925],
        "split dedí mierku aj znamienko hlavičky (Withdrawal = kladný          odtok v minor units, súčet sedí voči hlavičke — brána F18d),          i64 minor units (D-35)"
    );
    drop(s);
    drop(file);
}

// ===========================================================================
// (2) druhý import = 0 nových riadkov vo VŠETKÝCH tabuľkách (idempotencia)
// ===========================================================================

#[test]
fn wi263_druhy_import_nula_riadkov_vratane_fin_tx_split_a_fin_transfer_link() {
    let dir = tmp_dir("idempotent");
    let db = dir.join("scaffold.mmb");
    split_and_transfer_fixture(&db);

    let shared = store();
    let (author, book) = setup_book(&shared, "idempotent");
    let file = open(&db);
    let first = import_mmb(&shared, &limits(), &author, &book, &file, "wi263-2a")
        .expect("prvý import");
    assert!(first.applied > 0, "prvý import MUSÍ aplikovať operácie");
    let after_first = store_counts(&shared);
    assert!(
        after_first.4 > 0 && after_first.5 > 0,
        "prvý import NAPÍSAAL splits aj linky: {after_first:?}"
    );

    let second = import_mmb(&shared, &limits(), &author, &book, &file, "wi263-2b")
        .expect("druhý import (rovnaký súbor)");
    let after_second = store_counts(&shared);
    assert_eq!(
        after_first, after_second,
        "druhý import MUSÍ pridať 0 riadkov vo VŠETKÝCH tabuľkách \
         (marker `fin_applied_op` pred appendom — splits aj linky dedujú \
         marker svojho `txn_create`)"
    );
    assert_eq!(second.applied, 0, "žiadna operácia sa neaplikovala znova");
    assert!(
        second.skipped_already_applied > 0,
        "skoky sú hlásené, nie tiché"
    );
    drop(file);
}

// ===========================================================================
// (3) noha viazaná dvakrat = HLASNÝ menovitý kód, SYMETRICKY (M2 #3243)
//     — brána pred PK `(book_id, tx_id)`; PK drží oba sloty aj pri vklade
// ===========================================================================

#[test]
fn wi263_noha_viazana_dvakrat_hlasny_transfer_leg_already_linked() {
    let dir = tmp_dir("double-link");
    let db = dir.join("scaffold.mmb");
    single_transfer_fixture(&db, None);

    let shared = store();
    let (author, book) = setup_book(&shared, "double-link");
    let file = open(&db);
    import_mmb(&shared, &limits(), &author, &book, &file, "wi263-3")
        .expect("import vytvorí viazaný pár");
    drop(file);

    // nohy viazaného páru preberáme z DB (žiadna derivácia v teste)
    let (a, b) = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let c = s.read_conn();
        let rows: Vec<(String, String)> = c
            .prepare("SELECT tx_id, other_tx_id FROM fin_transfer_link WHERE book_id = ?1")
            .expect("prepare")
            .query_map(
                rusqlite::params![book],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .expect("riadky")
            .collect::<Result<_, _>>()
            .expect("riadky");
        assert_eq!(rows.len(), 2, "jeden pár = dva riadky");
        (rows[0].0.clone(), rows[0].1.clone())
    };

    let acct = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let c = s.read_conn();
        c.query_row(
            "SELECT account_id FROM fin_account WHERE book_id = ?1 LIMIT 1",
            rusqlite::params![book],
            |r| r.get::<_, String>(0),
        )
        .expect("účet knihy")
    };
    let author_hex = myhsn_core::record::to_hex(&author);

    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let conn = s.read_conn(); // brána len číta — write by robil až apply

    // (a) noha B je viazaná v páre (A,B); pokus viazať ju znova v slote
    //     `other_tx_id` nohy C → HLASNÝ menovitý kód
    let c_leg = "00000000-0000-5000-8000-00000000000c";
    let op1 = json!({
        "op_id": "00000000-0000-4000-8000-00000000000c",
        "type": "txn_create",
        "book_id": book,
        "ts": 1_700_000_000i64,
        "by": author_hex,
        "data": {
            "tx_id": c_leg,
            "account_id": acct,
            "date": "2026-03-03",
            "amount": "7.00",
            "transfer_link": {
                "link_id": transfer_link::link_id(&book, c_leg, &b),
                "other_tx_id": b,
            },
        },
    });
    let parsed1 = parse_op(&op1.to_string()).expect("tvar op1");
    let e1 = gate_op(conn, &parsed1, &author_hex, true, &limits())
        .expect_err("noha B je viazaná — brána MUSÍ odmietnuť");
    assert!(
        e1.reason.contains("transfer_leg_already_linked"),
        "HLASNÝ menovitý kód, nie všeobecná brána: {}",
        e1.reason
    );

    // (b) SYMETRIA (podmienka M2 #3243): tá istá viazaná noha B v slote
    //     `tx_id` — PK `(book_id, tx_id)` drží oba sloty, brána tiež
    let op2 = json!({
        "op_id": "00000000-0000-4000-8000-00000000000d",
        "type": "txn_create",
        "book_id": book,
        "ts": 1_700_000_000i64,
        "by": author_hex,
        "data": {
            "tx_id": b,
            "account_id": acct,
            "date": "2026-03-03",
            "amount": "7.00",
            "transfer_link": {
                "link_id": transfer_link::link_id(&book, &b, &a),
                "other_tx_id": a,
            },
        },
    });
    let parsed2 = parse_op(&op2.to_string()).expect("tvar op2");
    let e2 = gate_op(conn, &parsed2, &author_hex, true, &limits())
        .expect_err("noha B je viazaná aj v slote tx_id — brána MUSÍ odmietnuť");
    assert!(
        e2.reason.contains("transfer_leg_already_linked"),
        "symetria: slot tx_id má ten istý HLASNÝ kód: {}",
        e2.reason
    );
    drop(s);
}

// ===========================================================================
// (4) `link_id` má práve dva riadky (tabuľa nôh) + kanonika {min,max}
// ===========================================================================

#[test]
fn wi263_link_id_ma_prave_dva_riadky_a_kanonika_min_max() {
    let dir = tmp_dir("pair-invariant");
    let db = dir.join("scaffold.mmb");
    split_and_transfer_fixture(&db);

    let shared = store();
    let (author, book) = setup_book(&shared, "pair-invariant");
    let file = open(&db);
    import_mmb(&shared, &limits(), &author, &book, &file, "wi263-4").expect("import");
    drop(file);

    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let c = s.read_conn();
    // každý `link_id` má PRÁVE dva riadky (A→B, B→A) — párová invariant
    let bad: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM (SELECT link_id FROM fin_transfer_link \
             WHERE book_id = ?1 GROUP BY link_id HAVING COUNT(*) <> 2)",
            rusqlite::params![book],
            |r| r.get(0),
        )
        .expect("dotaz");
    assert_eq!(bad, 0, "link_id MUSÍ mať práve dva riadky (tabuľa nôh, #3243)");

    // kanonika: `link_id` = UUIDv5 zo ZORADENÉHO páru {min,max} —
    // prepočítame zo skutočných nohy z DB a porovnáme s uloženým
    let rows: Vec<(String, String, String)> = c
        .prepare("SELECT link_id, tx_id, other_tx_id FROM fin_transfer_link WHERE book_id = ?1")
        .expect("prepare")
        .query_map(
            rusqlite::params![book],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .expect("riadky")
        .collect::<Result<_, _>>()
        .expect("riadky");
    assert_eq!(rows.len(), 4, "dva prevodové riadky = dva páry = 4 nohy");
    for (stored, tx, other) in &rows {
        let want = transfer_link::link_id(&book, tx, other);
        let want_rev = transfer_link::link_id(&book, other, tx);
        assert_eq!(want, want_rev, "zoradenie je súčasťou definície");
        assert_eq!(
            stored, &want,
            "link_id {stored} musí sedieť na UUIDv5 zo zoradeného páru {{{tx},{other}}}"
        );
        // oba smery: noha A→B aj B→A existujú
        let mirror: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM fin_transfer_link \
                 WHERE book_id = ?1 AND link_id = ?2 AND tx_id = ?3 AND other_tx_id = ?4",
                rusqlite::params![book, stored, other, tx],
                |r| r.get(0),
            )
            .expect("zrkadlo");
        assert_eq!(mirror, 1, "zrkadlový riadok B→A MUSÍ existovať (#3243)");
    }
    drop(s);
}

// ===========================================================================
// (5) unlink zneplatní OBE nohy súčasne (D-09: kôš, nie hard DELETE)
// ===========================================================================

#[test]
#[allow(non_snake_case)] // meno testu je DOSLOVNE podľa karty WI 263 (D-64)
fn wi263_unlink_zneplatni_OBE_nohy_sucasne() {
    let dir = tmp_dir("unlink-pair");
    let db = dir.join("scaffold.mmb");
    // prevod mieri do koša (DELETEDTIME) → import pošle `txn_delete`
    single_transfer_fixture(&db, Some("2026-04-04"));

    let shared = store();
    let (author, book) = setup_book(&shared, "unlink-pair");
    let file = open(&db);
    import_mmb(&shared, &limits(), &author, &book, &file, "wi263-5").expect("import");
    drop(file);

    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let c = s.read_conn();
    let total: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM fin_transfer_link WHERE book_id = ?1",
            rusqlite::params![book],
            |r| r.get(0),
        )
        .expect("počet");
    assert_eq!(total, 2, "dva riadky páru existujú (D-36: žiadny hard DELETE)");
    let live: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM fin_transfer_link WHERE book_id = ?1 AND trashed_on IS NULL",
            rusqlite::params![book],
            |r| r.get(0),
        )
        .expect("počet");
    assert_eq!(
        live, 0,
        "unlink = unlink PÁRU: OBA riadky majú trashed_on naraz (#3243)"
    );
    let trashed: Vec<String> = c
        .prepare("SELECT trashed_on FROM fin_transfer_link WHERE book_id = ?1")
        .expect("prepare")
        .query_map(
            rusqlite::params![book],
            |r| r.get(0),
        )
        .expect("trashed")
        .collect::<Result<_, _>>()
        .expect("trashed");
    assert!(
        trashed.iter().all(|t| t == "2026-04-04"),
        "trashed_on sedí na oboch: {trashed:?}"
    );
    drop(s);
}

// ===========================================================================
// (6) rollback zlyhaného importu nenechá polozapísané dáta (vr. linkov)
// ===========================================================================

#[test]
fn wi263_rollback_zlyhaneho_importu_nezanecha_polozapisane_data_vratane_linkov() {
    let dir = tmp_dir("rollback");
    let db = dir.join("scaffold.mmb");
    // prevod (id 50 → skenuje sa SKÔR) má byť aplikovaný a zrolovaný;
    // hlavička so splitmi (id 100) zlyhá na bráne F18d
    split_fixture_mismatch(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 2, "MEY", 1000);
        add_account(&conn, 11, "Mey ucet", 2);
        add_transfer_leg(&conn, 50, 10, 11, -12.50, -12.50, None);
        drop(conn);
    }

    let shared = store();
    let (author, book) = setup_book(&shared, "rollback");
    let before = store_counts(&shared);

    let file = open(&db);
    let err = import_mmb(&shared, &limits(), &author, &book, &file, "wi263-6")
        .expect_err("nesediaci súčet MUSÍ zlyhať");
    drop(file);
    assert_eq!(err.code, "import_split_sum_mismatch", "menovitý kód: {}", err.detail);

    let after = store_counts(&shared);
    assert_eq!(
        before, after,
        "žiadne polozapísané dáta — počty pred/po identické VRÁTANE \
         fin_tx_split a fin_transfer_link (jedna transakcia, D-37)"
    );
}

// ===========================================================================
// (7) SUM(split) ≠ header → HLASNÝ `import_split_sum_mismatch`
//     (preklad brány F18d `split_sum_mismatch`, jedna pravda jedno meno)
// ===========================================================================

#[test]
fn wi263_sum_splitov_ne_rovna_sa_sum_hlavicky_hlasny_import_split_sum_mismatch() {
    let dir = tmp_dir("sum-mismatch");
    let db = dir.join("scaffold.mmb");
    split_fixture_mismatch(&db);

    let shared = store();
    let (author, book) = setup_book(&shared, "sum-mismatch");
    let file = open(&db);
    let err = import_mmb(&shared, &limits(), &author, &book, &file, "wi263-7")
        .expect_err("brána F18d MUSÍ odmietnuť nesediaci súčet");
    assert_eq!(
        err.code, "import_split_sum_mismatch",
        "kód je DOSLOVNE meno brány F18d s predponou importu \
         (WI 258: jedna pravda, jedno meno): {}",
        err.detail
    );
    assert!(
        err.detail.contains("split_sum_mismatch"),
        "detail menuje bránu F18d: {}",
        err.detail
    );
    drop(file);
}

// ===========================================================================
// (8) ladder a version piny sedia (D-62; projekcia 12 bez bumpu)
// ===========================================================================

#[test]
fn wi263_ladder_version_piny_sedia() {
    // **WI 262 (F20.1, faktúry):** piny `== 16` / `== 12` boli opäť krehké —
    // tvrdili, že viac migrácií/bumpov byť nesmie. Ďalší rez (V17 faktúry,
    // bump projekcie 12→13 lebo pribudli feedy `fin_invoice`/`fin_invoice_item`)
    // ich porušil bez chyby. Ten istý omyl: wi258 test (WI 262) a
    // `finance_f18i_reconcile.rs` (WI 65, pin 13). Tvrdenie WI 263 platí
    // ďalej v nekrechom tvare: V16 je v rebríku a projekcia neklesla pod 12.
    // Skutočnú hodnotu strážia `d62_finance_ladder_matches_schema_version`
    // a D-69 kontrakty. `const _` kvôli clippy::assertions_on_constants.
    const _: () = assert!(
        FIN_SCHEMA_VERSION >= 16,
        "V16 (fin_transfer_link, WI 263) musí byť v rebríku; vyššia verzia je v poradku"
    );
    const _: () = assert!(
        FIN_PROJECTION_VERSION >= 12,
        "definícia projekcie nesmie zaostať pod 12; bump vyšší (feed iného rezu) je v poradku"
    );
    // rebrík súvislý 1..=16 (rovnaká poistka ako `d62_finance_ladder...`)
    let versions: Vec<i64> = node::modules::finance::FINANCE
        .migrations()
        .iter()
        .map(|m| m.version)
        .collect();
    let expected: Vec<i64> = (1..=FIN_SCHEMA_VERSION).collect();
    assert_eq!(
        versions, expected,
        "čísla migrácií MUSIA byť presne 1..=FIN_SCHEMA_VERSION"
    );

    // V16 sa SKUTOČNE aplikuje: nová kniha má tabuľu nôh
    let shared = store();
    let (_author, _book) = setup_book(&shared, "ladder");
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let c = s.read_conn();
    let t: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='fin_transfer_link'",
            [],
            |r| r.get(0),
        )
        .expect("sqlite_master");
    assert_eq!(t, 1, "V16 aplikovaná: fin_transfer_link existuje");
    let idx: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='fin_transfer_link_link'",
            [],
            |r| r.get(0),
        )
        .expect("sqlite_master");
    assert_eq!(
        idx, 1,
        "parciálny index (book_id, link_id) WHERE trashed_on IS NULL existuje"
    );
    drop(s);
}
