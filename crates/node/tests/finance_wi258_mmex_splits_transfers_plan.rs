#![cfg(feature = "module-finance")]
//! **WI 258 (F19e-2):** write-knižnica MMEX importu pripravuje
//! **štruktúrovaný plán splitov / prevodov** z obsahu náhľadu WI 256
//! (`splits_preview` / `transfers_preview`) a HLASNO hlási, čo sa ešte
//! nedá zapísať. **Tento rez sa NETÝKA schémy** — pravda podľa
//! rozhodnutia M2 D-100 (karta WI 258, komentár #3177): `fin_tx_split`
//! UŽ EXISTUJE (MIGRATION_V6, `finance/splits.rs:67`), väzba nôh prevodu
//! má byť samostatná tabuľa `fin_transfer_link` (migrácia V16) a tá v
//! `main` ešte NIE JE; tento rez ju nedal — žiadny `CREATE TABLE`,
//! žiadny `ALTER TABLE`, žiadna zmena `FIN_SCHEMA_VERSION` (15) /
//! `FIN_PROJECTION_VERSION` (12), žiadny nový `OP_TYPE` (37).
//!
//! Stráže tohto súboru (mená DOSLOVNE v tele MR):
//!
//! * `wi258_plan_splitov_sumy_mierka_a_blokacia_fin_tx_split` — plán
//!   splitov: i64 minor units, menovitý ISO kód + mierka, invariant
//!   `SUM(split.amount) == header.amount` sedí; `fin_tx_split` HLÁSENÁ
//!   ako write-cesta pending (`import_write_path_pending`, M2 #3083),
//! * `wi258_dry_run_pocty_splitov_a_noh_bez_zapisu_pred_po_identicky` —
//!   suchý beh `plan_import` UKÁŽE počty splitov a nôh prevodu, počty
//!   per tabuľka (projekcia, log, marker) PRED a PO identické,
//! * `wi258_import_split_sum_mismatch_hlasny_bez_tichej_korekcie` —
//!   porušenie invariantu je HLASný menovitý kód
//!   `import_split_sum_mismatch`; splits hlavičky sa neplánujú, hlavička
//!   s celkovou sumou zostáva (M2 #3083: detail HLÁSENÝ, nie tichý),
//! * `wi258_split_rows_sa_zatialka_nezapisuju` — split rows sa zatiaľ
//!   NIKDY nezapíšu: `fin_transaction` = len hlavičky, tabuľka
//!   `fin_tx_split` síce EXISTUJE (V6) ale import do nej nenapísal ani
//!   jeden riadok, `not_imported` nesie počet,
//! * `wi258_transfer_pair_dva_txn_create_legy_mierka_meny_svojho_uctu` —
//!   pár prevodu = dva `txn_create` legy (±), nikdy `txn_transfer`
//!   (`accounts.rs:1854`), každý leg s mierkou **svojho** účta (EUR 2
//!   miesta, MEY 3 miesta — nikdy tiché `2`, WI 222).
//!
//! **Syntetické vstupy (D-134):** `.mmb` je SQLite databáza, ktorú
//! postavil test cez rusqlite — **NIE je to MMEX-om vygenerované**
//! (WI 216: všetkých 8 slotov manifestu je prázdnych). Názvy
//! tabuliek/stĺpcov pochádzajú z opisu formátu doc 1019 §3.
//! Clean-room D-104: kód MMEX som nečítal.
//!
//! Peniaze: i64 **minor units** (D-35), mierka VŽDY zo zdroja
//! (`CURRENCYFORMATS_V1.SCALE`), nikdy `f64`, nikdy tiché `2` (WI 222).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use node::api::SharedStore;
use node::modules::finance::mmex_import::{import_mmb, plan_import};
use node::modules::finance_mmex::open_mmb_readonly;
use node::store::Store;
use rusqlite::Connection;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- REST helpery (vzor `mmex_mapping.rs`, sekcia WI 250) -------------------

const PHC: &str =
    "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHRzYWx0c2ExMg$c2lnbmlnLXNpZ25pZ2wtc2lnbmlnbC1zaWduaWdsLXNpZ25pZ2w";

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().expect("úložňa")))
}

fn router(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi258-test-media")),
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
    let (author, token) = session(shared, &format!("wi258-{tag}"));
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

/// Počty riadkov vo VŠETKÝCH zapísaných tabuľkách + log + idempotencia
/// marker (vzor `wi250_counts`). Suchý beh MUSÍ nechať všetky identické.
fn store_counts(shared: &SharedStore) -> (i64, i64, i64, i64, i64, i64) {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let c = s.read_conn();
    let q = |sql: &str| c.query_row(sql, [], |r| r.get::<_, i64>(0)).expect("počet");
    (
        q("SELECT COUNT(*) FROM fin_account"),
        q("SELECT COUNT(*) FROM fin_category"),
        q("SELECT COUNT(*) FROM fin_payee"),
        q("SELECT COUNT(*) FROM fin_transaction"),
        q("SELECT COUNT(*) FROM fin_applied_op"),
        q("SELECT COUNT(*) FROM records"),
    )
}

// --- syntetická `.mmb` (scaffholding, NIE MMEX fixtura — D-134, WI 216) -----

fn tmp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("myhsn-wi258-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dočasný adresár");
    dir
}

/// Schéma scaffoldingu — názvy z doc 1019 §3 (opis formátu, NIE kód MMEX).
/// Rovnaký tvar ako WI 256 (`SPLITTRANSACTIONS_V1` vr. `NOTES`/`DELETEDTIME`,
/// `TRANSLINK_V1` s párovými `TransID`/`ToTransID`). Prvý stĺpec každej
/// zoznamovej tabuľky je ID.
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
/// súbor** (WI 216: 8 slotov manifestu prázdnych). `user_version=19`.
fn scaffold_db(path: &Path) {
    let conn = Connection::open(path).expect("vytvoriť scaffolding DB");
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

fn open(path: &Path) -> node::modules::finance_mmex::MmbFile {
    open_mmb_readonly(path, 64 * 1024 * 1024).expect("scaffholding sa otvorí")
}

/// `SCALE` je mocnina desiatky: 100 → 2 miesta, 1000 → 3 miesta.
/// (`SCALE=2` by mierku NEurčil — WI 222, nikdy tiché `2`.)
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
) {
    conn.execute(
        "INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, CATEGID, TRANSDATE) VALUES (?1, ?2, ?3, -1, 'Transfer', ?4, ?5, '', -1, '2026-02-02')",
        rusqlite::params![id, account, to_account, amount, to_amount],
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

/// Fixtúra pre suchý beh: sediaci split PLUS pár prevodu EUR↔MEY
/// (rôzne miesty nôh). SYNTHETICKÉ, nie MMEX-om vygenerované.
fn split_and_transfer_fixture(path: &Path) {
    split_fixture_ok(path);
    let conn = Connection::open(path).expect("scaffolding");
    // MEY: mierka 1000 → 3 desatinné miesta (nikdy tiché `2`, WI 222)
    add_currency(&conn, 2, "MEY", 1000);
    add_account(&conn, 11, "Mey ucet", 2);
    add_transfer_leg(&conn, 200, 10, 11, -12.50, -12.50);
    add_transfer_leg(&conn, 201, 11, 10, 12.50, 12.50);
    add_link(&conn, 300, 200, 201);
    drop(conn);
}

// ===========================================================================
// (1) plán splitov: sumy v minor units, menovitá miera, blokácia
//     `fin_tx_split` HLÁSENÁ (migrácia čaká OK M2, D-100)
// ===========================================================================

#[test]
fn wi258_plan_splitov_sumy_mierka_a_blokacia_fin_tx_split() {
    let dir = tmp_dir("plan-ok");
    let db = dir.join("scaffold.mmb");
    split_fixture_ok(&db);
    let file = open(&db);
    let (_preview, plan) = plan_import(&file, "book-plan-ok", "wi258-1", "EUR").expect("dry-run");
    let st = &plan.splits_transfers;

    // počty per cieľová entita, ktoré by rez S MIGRÁCIOU zapísal
    assert_eq!(
        st.per_target,
        vec![("fin_tx_split", 2usize), ("fin_transaction", 0usize)],
        "plán ukáže 2 split riadky a 0 nôh prevodu"
    );
    assert_eq!(st.split_rows.len(), 2, "invariant sedí → oba riadky v pláne");

    let r0 = &st.split_rows[0];
    assert_eq!(r0.source_split_id, 150);
    assert_eq!(r0.header_trans_id, 100);
    // i64 minor units (D-35): -20.75 → -2075 pri mierke 100 zo zdroja
    assert_eq!(r0.amount_minor, -2075);
    // menovitý ISO kód + mierka meny HLAVIČKOVÉHO účtu (nikdy tiché 2)
    assert_eq!(r0.currency_code, "EUR");
    assert_eq!(r0.currency_decimals, 2);
    // surové ID zdroja ostávajú prítomné (D-135)
    assert_eq!(r0.category_id, Some(20));
    assert_eq!(r0.subcategory_id, Some(40));
    assert_eq!(
        r0.header_tx_uuid, st.split_rows[1].header_tx_uuid,
        "oba riadky ukazujú na tú istú UUID hlavičku (budúci FK)"
    );
    assert_eq!(
        r0.header_tx_uuid.matches('-').count(),
        4,
        "UUID tvar (36 znakov, 4 pomlčky): {}",
        r0.header_tx_uuid
    );

    let r1 = &st.split_rows[1];
    assert_eq!(r1.source_split_id, 151);
    assert_eq!(r1.amount_minor, -2925);
    assert_eq!(r1.subcategory_id, Some(-1), "-1 = nevyplnené, reportované surovo");

    // **WI 263 (F19e-3):** toto tvrdenie (M2 #3083: write-cesta pending)
    // touto kartou nahradil SKUTOČNÝ zápis — `build_plan` pripája
    // `data.splits` a split rows sa reálne píšu do `fin_tx_split` (V6).
    // Zoznam ostáva v štruktúre (aditívne, WI 258) a je prázdny.
    assert!(
        st.not_written_in_slice.is_empty(),
        "write-cesta splitov existuje (WI 263): {:?}",
        st.not_written_in_slice
    );
    // D-100 #1: split riadok nemá vlastný kôš — v pláne nie je žiadny
    // príznak koša (kôš je na transakcii)
    assert_eq!(r0.seq, 1, "seq deterministické podľa SPLITTRANSID");
    assert_eq!(st.split_rows[1].seq, 2);

    // invariant sedí → žiadne hlasné porušenie, žiadne neplánované
    assert!(st.sum_mismatches.is_empty(), "súčet sedí → žiadny kód: {:?}", st.sum_mismatches);
    assert!(st.unplannable_splits.is_empty(), "nič nie je ticho vynechané: {:?}", st.unplannable_splits);
    drop(file);
}

// ===========================================================================
// (2) suchý beh UKÁŽE počty splitov a nôh prevodu — počty per tabuľka
//     PRED a PO identické (žiadny zápis)
// ===========================================================================

#[test]
fn wi258_dry_run_pocty_splitov_a_noh_bez_zapisu_pred_po_identicky() {
    let dir = tmp_dir("dryrun");
    let db = dir.join("scaffold.mmb");
    split_and_transfer_fixture(&db);

    let shared = store();
    let (_author, book) = setup_book(&shared, "dryrun");
    let pred = store_counts(&shared);

    let file = open(&db);
    let (_preview, plan) = plan_import(&file, &book, "wi258-2", "EUR").expect("suchý beh");
    let st = &plan.splits_transfers;

    // suchý beh UKÁŽE počty splitov aj nôh prevodu, ktoré by rez
    // s migráciou zapísal
    assert_eq!(
        st.per_target,
        vec![("fin_tx_split", 2usize), ("fin_transaction", 2usize)],
        "2 split riadky + 2 nohy páru prevodu (2 na pár)"
    );
    assert_eq!(st.transfer_pairs.len(), 1, "pár z TRANSLINK_V1 v pláne");
    assert_eq!(st.transfer_pairs[0].legs.len(), 2, "pár = dva legy");
    assert!(
        !plan.ops.is_empty(),
        "plán operácií existuje — ale suchý beh ho nespúšťa"
    );

    drop(file);
    let po = store_counts(&shared);
    assert_eq!(
        pred, po,
        "suchý beh: fin_account/fin_category/fin_payee/fin_transaction/fin_applied_op/records PRED a PO identické"
    );
}

// ===========================================================================
// (3) invariant SUM(split) == header: porušenie = HLASný kód
//     `import_split_sum_mismatch`, žiadna tichá korekcia (M2 #3083)
// ===========================================================================

#[test]
fn wi258_import_split_sum_mismatch_hlasny_bez_tichej_korekcie() {
    let dir = tmp_dir("mismatch");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "Euro ucet", 1);
        // hlavička -50.00, splits -20.00 + -20.00 → súčet -40.00 ≠ -50.00
        add_txn(&conn, 100, 10, -50.0, "Withdrawal", None);
        add_split(&conn, 150, 100, -1, None, -20.00, None, None);
        add_split(&conn, 151, 100, -1, None, -20.00, None, None);
        drop(conn);
    }
    let file = open(&db);
    let (_preview, plan) = plan_import(&file, "book-mismatch", "wi258-3", "EUR").expect("dry-run");
    let st = &plan.splits_transfers;

    // HLASný menovitý kód (D-64: kód je meno, nie číslo)
    assert_eq!(st.sum_mismatches.len(), 1, "porušenie invariantu je hlásené");
    let m = &st.sum_mismatches[0];
    assert_eq!(m.code, "import_split_sum_mismatch", "kód DOSLOVNE (D-64)");
    assert_eq!(m.header_trans_id, 100);
    assert_eq!(m.header_minor, Some(-5000), "hlavička v minor units");
    assert_eq!(m.split_sum_minor, Some(-4000), "súčet splitov v minor units");
    assert!(m.detail.contains("-5000") && m.detail.contains("-4000"));

    // ŽIADNA tichá korekcia: splits hlavičky NEplánujeme a sú hlásené
    assert!(st.split_rows.is_empty(), "nesúhlasné splits sa NEplánujú");
    assert_eq!(
        st.unplannable_splits,
        vec![("import_split_sum_mismatch", 2usize)],
        "dôvod je menovitý, nie tichý skip"
    );
    assert_eq!(
        st.per_target.iter().find(|(t, _)| *t == "fin_tx_split").map(|(_, c)| *c),
        Some(0),
        "žiadny split riadok do zápisu"
    );

    // M2 #3083: hlavička s celkovou sumou zostáva, detail je HLÁSENÝ
    assert_eq!(
        plan.per_table.iter().find(|(t, _)| *t == "fin_transaction").map(|(_, c)| *c),
        Some(1),
        "hlavička s celkovou sumou sa plánuje ďalej"
    );
    // **WI 263 (F19e-3):** nesúhlasné splits sa do pláne operácií pripoja
    // a zamietne ich BRÁNA F18d pri importe (hlasný `import_split_sum_mismatch`,
    // test WI 263) — write-cesta existuje, `not_imported` už nehlási detail;
    // HLÁSENÝ zostáva súčet v `sum_mismatches` (vyššie) a `unplannable_splits`.
    assert!(
        plan.not_imported.iter().all(|(t, _)| *t != "SPLITTRANSACTIONS_V1_detail"),
        "detail splitu sa importuje (WI 263): {:?}",
        plan.not_imported
    );
    drop(file);
}

// ===========================================================================
// (4) split rows sa ZAPÍŠU (WI 263, F19e-3) — pôvodné tvrdenie WI 258
//     ("zatiaľ NIKDY") nahradil skutočný zápis cez `data.splits` (V6);
//     meno funkcie ostáva ako záznam pôvodného rezu, telo hovorí pravdu
// ===========================================================================

#[test]
fn wi258_split_rows_sa_zatialka_nezapisuju() {
    let dir = tmp_dir("never-write");
    let db = dir.join("scaffold.mmb");
    split_fixture_ok(&db);

    let shared = store();
    let (author, book) = setup_book(&shared, "never-write");
    let limits = myhsn_core::modules::ModuleLimits::new(std::collections::BTreeMap::new());

    // suchý beh split rows UKÁŽE (2 riadky v pláne)…
    let file = open(&db);
    let (_preview, dry) = plan_import(&file, &book, "wi258-4-dry", "EUR").expect("suchý beh");
    assert_eq!(dry.splits_transfers.split_rows.len(), 2, "plán ukazuje 2 riadky");
    drop(file);

    // …a zápis ich PRIDÁ (WI 263): `import_mmb` píše hlavičku aj detail
    let file = open(&db);
    let out = import_mmb(&shared, &limits, &author, &book, &file, "wi258-4")
        .expect("import MUSÍ prejsť (žiadna brána nesmie odmietnuť platnú fixtúru)");
    assert_eq!(
        out.plan.per_table.iter().find(|(t, _)| *t == "fin_transaction").map(|(_, c)| *c),
        Some(1),
        "zapísaná je LEN hlavička (splits nedávajú vlastné `fin_transaction`)"
    );

    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let c = s.read_conn();
    let tx: i64 = c
        .query_row("SELECT COUNT(*) FROM fin_transaction", [], |r| r.get(0))
        .expect("počet");
    assert_eq!(tx, 1, "fin_transaction = len hlavička, split rows nedávajú nohé transakcie");
    let split_table: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='fin_tx_split'",
            [],
            |r| r.get(0),
        )
        .expect("sqlite_master");
    // D-100 #3177: tabuľka existuje (MIGRATION_V6) a WI 263 do nej PÍŠE
    assert_eq!(split_table, 1, "fin_tx_split existuje (V6, splits.rs:67)");
    let split_rows_written: i64 = c
        .query_row("SELECT COUNT(*) FROM fin_tx_split", [], |r| r.get(0))
        .expect("počet split riadkov");
    assert_eq!(split_rows_written, 2, "WI 263: import napísal 2 split riadky (V6)");
    drop(s);
    // **WI 262 (F20.1, faktúry):** tieto dva riadky boli `assert_eq!(…, 15)`
    // a `assert_eq!(…, 12)` — karta WI 258 si pinula **globálnu** verziu
    // schémy a projekcie. Ďalší rez (faktúry: migrácia V17 a bump projekcie
    // 12→13, lebo pribudol checksum feed `fin_invoice`/`fin_invoice_item`)
    // preto rozbil main — nie preto, že by niečo pokazil, ale preto, že test
    // tvrdil, že viac migrácií byť nesmie. Ten istý omyl je už
    // zdokumentovaný v `finance_f18i_reconcile.rs` (WI 65, pin 13).
    // Tvrdenie tohto rezu je iné a platí ďalej: WI 258 **nedal** migráciu,
    // teda V15 je v rebríku a deklarácia nie je pod ňou.
    // Strážca rebríka je súvislosť `1..=FIN_SCHEMA_VERSION`
    // (`d62_finance_ladder_matches_schema_version`, D-62); ten stačí.
    // `const _` preto, lebo runtime `assert!(CONST >= N)` chytá
    // clippy::assertions_on_constants pod `-D warnings`.
    const _: () = assert!(
        node::modules::finance::FIN_SCHEMA_VERSION >= 15,
        "V15 (karta WI 258) musí byť v rebríku; vyššia verzia je v poradku, nižšia nie"
    );
    const _: () = assert!(
        node::modules::finance::FIN_PROJECTION_VERSION >= 12,
        "definícia projekcie nesmie zaostať pod V12; bump vyšší je v poradku"
    );

    // **WI 263:** detail sa importuje — `not_imported` už nehlási
    // SPLITTRANSACTIONS_V1_detail (hlási len to, čo sa NEZAPÍSALO)
    assert!(
        out.plan
            .not_imported
            .iter()
            .all(|(t, _)| *t != "SPLITTRANSACTIONS_V1_detail"),
        "split detail je importovaný (WI 263): {:?}",
        out.plan.not_imported
    );
    drop(file);
}

// ===========================================================================
// (5) pár prevodu = dva `txn_create` legy (±), nikdy `txn_transfer`
//     (`accounts.rs:1854`), mierka KAŽDÉHO legu z jeho vlastného účta
// ===========================================================================

#[test]
fn wi258_transfer_pair_dva_txn_create_legy_mierka_meny_svojho_uctu() {
    let dir = tmp_dir("transfer");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        // RÔZNE miesty nôh: EUR SCALE 100 (2 miesta), MEY SCALE 1000
        // (3 miesta) — každý leg vo svojej mere, nikdy tiché `2` (WI 222)
        add_currency(&conn, 1, "EUR", 100);
        add_currency(&conn, 2, "MEY", 1000);
        add_account(&conn, 10, "Euro ucet", 1);
        add_account(&conn, 11, "Mey ucet", 2);
        add_transfer_leg(&conn, 200, 10, 11, -12.50, -12.50);
        add_transfer_leg(&conn, 201, 11, 10, 12.50, 12.50);
        add_link(&conn, 300, 200, 201);
        drop(conn);
    }
    let file = open(&db);
    let (_preview, plan) = plan_import(&file, "book-transfer", "wi258-5", "EUR").expect("dry-run");
    let st = &plan.splits_transfers;

    assert_eq!(st.transfer_pairs.len(), 1, "pár z transfers_preview v pláne");
    let pair = &st.transfer_pairs[0];
    assert_eq!(pair.from_trans_id, 200);
    assert_eq!(pair.to_trans_id, 201);
    assert_eq!(pair.legs.len(), 2, "pár = dva legy (±), nikdy jeden transfer");

    // noha „z“: EUR, 2 miesta, záporná
    let from = &pair.legs[0];
    assert_eq!(from.trans_id, 200);
    assert_eq!(from.signed_minor, -1250, "-|minor| v mere zdrojového účta");
    assert_eq!(from.amount_text, "-12.50", "kanonický text z minor units + mierky 2");
    assert_eq!(from.currency_code, "EUR");
    assert_eq!(from.currency_decimals, 2, "mierka ZDROJOVÉHO účta zo zdroja");

    // noha „do“: MEY, 3 miesta, kladná — mierka CIEĽOVÉHO účta, nie 2
    let to = &pair.legs[1];
    assert_eq!(to.trans_id, 201);
    assert_eq!(to.signed_minor, 12500, "+|minor| v mere cieľového účta (12.500)");
    assert_eq!(to.amount_text, "12.500", "kanonický text z minor units + mierky 3");
    assert_eq!(to.currency_code, "MEY");
    assert_eq!(to.currency_decimals, 3, "mierka CIEĽOVÉHO účta, nikdy tiché 2 (WI 222)");

    // obidva legy majú RÔZNU mierku podľa svojho účta (WI 248)
    assert_ne!(from.currency_decimals, to.currency_decimals);

    // `txn_transfer` v pláne NIE JE — uzol ju odmieta pre rovnakú knihu
    // (`accounts.rs:1854`); všetky transakčné op sú `txn_create`
    assert_eq!(
        plan.ops.iter().filter(|o| o.op_type == "txn_transfer").count(),
        0,
        "žiadny txn_transfer (rovnaká kniha, accounts.rs:1854)"
    );
    assert!(
        plan.ops.iter().any(|o| o.op_type == "txn_create"),
        "prevod ide cez txn_create legy"
    );

    // **WI 263 (F19e-3):** väzba nôh už NIE JE blokovaná — `fin_transfer_link`
    // je V16 v rebríčku (tabuľa NÔH podľa M2 #3243) a write-cesta píše dva
    // riadky na pár. Pôvodné `schema_migration_pending` (#3177) nahradil
    // skutočný zápis; zoznam ostáva v štruktúre a je prázdny.
    assert!(
        st.blocked_without_schema.is_empty(),
        "schéma V16 existuje (WI 263): {:?}",
        st.blocked_without_schema
    );
    drop(file);
}
