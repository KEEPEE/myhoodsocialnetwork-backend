#![cfg(feature = "module-finance")]
//! **WI 223 (F19):** testy mapovacieho náhľadu `.mmb` → model kníh
//! (doc 1019 §3–§4).
//!
//! **NIE JE TO MMEX-OM VYGENEROVANÉ.** Každá `.mmb` v tomto súbore je
//! SQLite databáza, ktorú postavil **test sám** cez rusqlite — je to
//! **testový scaffholding** mapovacej vrstvy, NIE MMEX fixtura a NIE
//! pravda pre testy zhody. Pravidlo WI 216 platí ďalej: všetkých 8 slotov
//! v `tests/fixtures/mmex/manifest.json` je stále prázdnych a žiadna
//! hodnota tu nepochádza z MMEX reportov. ⚠ otázky doc 1019 (smerodajnosť
//! verzie, presné kľúče INFOTABLE, REPEATS kódy) sa na scaffoldingu
//! **merať nedajú** — testy merajú správanie mapovania a jeho rozhodnutia.
//!
//! Anti-fikčné strážia karty WI 223 (doslovne):
//! (a) `nahlad_nezapise_db_sa_nezmeni_pred_a_po` — náhľad NEZAPÍŠE:
//!     bajty zdroja pred a po sú identické, žiadne vedľajšie súbory,
//!     pokus o zápis do zdroja zlyhá;
//! (b) `zaokruhlenie_sa_objavi_v_reporte_doslovne` — zaokrúhlenie > 0
//!     je položkou reportu doslovne (surová hodnota, minor units, delta);
//! (c) `nulova_suma_platna_nula_nie_chyba` — nulová suma je platná nula,
//!     NIE chyba (WI 222 tu zlyhalo);
//! (d) `mierka_zdroja_jpy_scale_1_a_czk_scale_100` — mierka iná ako 2
//!     (JPY 0 miest, CZK 2 miesta) sa správa správne;
//! plus: `zadna_mena_nikdy_tiche_2`, `kos_statusy_a_minus1`,
//! `reporty_regexy_accessinfo_nevykonavaju_sa`, `fingerprint_stabilny`.
//!
//! Clean-room D-104: kód MMEX som nečítal. Názvy tabuliek/stĺpcov v
//! scaffoldingu pochádzajú z opisu formátu doc 1019 §3; mená stĺpcov
//! `INFOTABLE_V1` sú **naše neutrálne** (`rid`/`key`/`value`) — doc 1019
//! ich neuvádza a mapovanie ich číta schema-agnosticky.

use node::modules::finance_mmex::open_mmb_readonly;
use node::modules::finance_mmex_map::{
    decimals_from_scale, preview_mmb, round_half_away_from_zero, schedule_exec_mode_name,
    schedule_repeat_name, to_minor_units,
};
use rusqlite::Connection;
use std::path::{Path, PathBuf};

fn tmp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("myhsn-wi223-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dočasný adresár");
    dir
}

/// Schéma scaffoldingu — názvy tabuliek/stĺpcov z doc 1019 §3 (opis
/// formátu, NIE kód MMEX). Prvý stĺpec každej zoznamovej tabuľky je ID.
#[rustfmt::skip]
fn create_scaffold_schema(conn: &Connection) {
    conn.execute_batch(
        "CREATE TABLE INFOTABLE_V1 (rid INTEGER PRIMARY KEY, key TEXT, value TEXT);
         CREATE TABLE ACCOUNTLIST_V1 (ACCOUNTID INTEGER PRIMARY KEY, ACCOUNTNAME TEXT, ACCOUNTTYPE TEXT, STATUS TEXT, CURRENCYID INTEGER, ACCESSINFO TEXT, INITIALBAL REAL);
         CREATE TABLE CURRENCYFORMATS_V1 (CURRENCYID INTEGER PRIMARY KEY, CURRENCYNAME TEXT, PFX_SYMBOL TEXT, SFX_SYMBOL TEXT, DECIMAL_POINT TEXT, GROUP_SEPARATOR TEXT, UNIT_NAME TEXT, CENT_NAME TEXT, SCALE INTEGER, BASECONVRATE REAL, CURRENCY_SYMBOL TEXT, CURRENCY_TYPE TEXT);
         CREATE TABLE CURRENCYHISTORY_V1 (CURRHISTID INTEGER PRIMARY KEY, CURRENCYID INTEGER, CURRDATE TEXT, CURRVALUE REAL, CURRUPDTYPE INTEGER);
         CREATE TABLE CHECKINGACCOUNT_V1 (TRANSID INTEGER PRIMARY KEY, ACCOUNTID INTEGER, TOACCOUNTID INTEGER, PAYEEID INTEGER, TRANSCODE TEXT, TRANSAMOUNT REAL, TOTRANSAMOUNT REAL, STATUS TEXT, TRANSACTIONNUMBER TEXT, NOTES TEXT, CATEGID INTEGER, TRANSDATE TEXT, LASTUPDATEDTIME TEXT, DELETEDTIME TEXT, FOLLOWUPID INTEGER, COLOR INTEGER);
         CREATE TABLE SPLITTRANSACTIONS_V1 (SPLITTRANSID INTEGER PRIMARY KEY, TRANSID INTEGER, CATEGID INTEGER, SPLITTRANSAMOUNT REAL, NOTES TEXT);
         CREATE TABLE PAYEE_V1 (PAYEEID INTEGER PRIMARY KEY, PAYEENAME TEXT, CATEGID INTEGER, NUMBER TEXT, WEBSITE TEXT, NOTES TEXT, ACTIVE INTEGER, PATTERN TEXT);
         CREATE TABLE CATEGORY_V1 (CATEGID INTEGER PRIMARY KEY, CATEGNAME TEXT, ACTIVE INTEGER, PARENTID INTEGER);
         CREATE TABLE TAG_V1 (TAGID INTEGER PRIMARY KEY, TAGNAME TEXT, ACTIVE INTEGER);
         CREATE TABLE TAGLINK_V1 (TAGLINKID INTEGER PRIMARY KEY, REFTYPE TEXT, REFID INTEGER, TAGID INTEGER);
         CREATE TABLE BILLSDEPOSITS_V1 (BDID INTEGER PRIMARY KEY, ACCOUNTID INTEGER, TOACCOUNTID INTEGER, PAYEEID INTEGER, TRANSCODE TEXT, TRANSAMOUNT REAL, TOTRANSAMOUNT REAL, STATUS TEXT, TRANSACTIONNUMBER TEXT, NOTES TEXT, CATEGID INTEGER, TRANSDATE TEXT, FOLLOWUPID INTEGER, REPEATS INTEGER, NEXTOCCURRENCEDATE TEXT, NUMOCCURRENCES INTEGER, COLOR INTEGER);
         CREATE TABLE BUDGETSPLITTRANSACTIONS_V1 (SPLITTRANSID INTEGER PRIMARY KEY, TRANSID INTEGER, CATEGID INTEGER, SPLITTRANSAMOUNT REAL, NOTES TEXT);
         CREATE TABLE BUDGETYEAR_V1 (BUDGETYEARID INTEGER PRIMARY KEY, BUDGETYEARNAME TEXT);
         CREATE TABLE BUDGETTABLE_V1 (BUDGETENTRYID INTEGER PRIMARY KEY, BUDGETYEARID INTEGER, CATEGID INTEGER, PERIOD TEXT, AMOUNT REAL, NOTES TEXT, ACTIVE INTEGER);
         CREATE TABLE ASSETS_V1 (ASSETID INTEGER PRIMARY KEY, STARTDATE TEXT, ASSETNAME TEXT, ASSETSTATUS TEXT, CURRENCYID INTEGER, VALUECHANGEMODE TEXT, VALUE REAL, VALUECHANGE TEXT, NOTES TEXT, VALUECHANGERATE REAL, ASSETTYPE TEXT);
         CREATE TABLE STOCK_V1 (STOCKID INTEGER PRIMARY KEY, HELDAT INTEGER, PURCHASEDATE TEXT, STOCKNAME TEXT, SYMBOL TEXT, NUMSHARES REAL, PURCHASEPRICE REAL, NOTES TEXT, CURRENTPRICE REAL, VALUE REAL, COMMISSION REAL);
         CREATE TABLE STOCKHISTORY_V1 (HISTID INTEGER PRIMARY KEY, SYMBOL TEXT, DATE TEXT, VALUE REAL, UPDTYPE INTEGER);
         CREATE TABLE SHAREINFO_V1 (SHAREINFOID INTEGER PRIMARY KEY, CHECKINGACCOUNTID INTEGER, SHARENUMBER REAL, SHAREPRICE REAL, SHARECOMMISSION REAL, SHARELOT TEXT);
         CREATE TABLE TRANSLINK_V1 (TRANSLINKID INTEGER PRIMARY KEY, CHECKINGACCOUNTID INTEGER, LINKTYPE TEXT, LINKRECORDID INTEGER);
         CREATE TABLE CUSTOMFIELD_V1 (FIELDID INTEGER PRIMARY KEY, REFTYPE TEXT, DESCRIPTION TEXT, TYPE TEXT, PROPERTIES TEXT);
         CREATE TABLE CUSTOMFIELDDATA_V1 (FIELDATADID INTEGER PRIMARY KEY, FIELDID INTEGER, REFID INTEGER, CONTENT TEXT);
         CREATE TABLE ATTACHMENT_V1 (ATTACHMENTID INTEGER PRIMARY KEY, REFTYPE TEXT, REFID INTEGER, DESCRIPTION TEXT, FILENAME TEXT);
         CREATE TABLE REPORT_V1 (REPORTID INTEGER PRIMARY KEY, REPORTNAME TEXT, GROUPNAME TEXT, ACTIVE INTEGER, SQLCONTENT TEXT, LUACONTENT TEXT, TEMPLATECONTENT TEXT, DESCRIPTION TEXT);",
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
    conn.execute_batch(
        "PRAGMA user_version = 19;",
    )
    .expect("user_version");
    drop(conn);
}

fn open(path: &Path) -> node::modules::finance_mmex::MmbFile {
    open_mmb_readonly(path, 64 * 1024 * 1024).expect("scaffholding sa otvorí")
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

fn add_txn(conn: &Connection, id: i64, account: i64, amount: f64, date: &str, deleted: Option<&str>) {
    conn.execute(
        "INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, CATEGID, TRANSDATE, DELETEDTIME) VALUES (?1, ?2, -1, -1, 'Deposit', ?3, ?3, '', -1, ?4, ?5)",
        rusqlite::params![id, account, amount, date, deleted],
    )
    .expect("transakcia");
}

// ---------------------------------------------------------------------------
// (a) anti-fikcia: náhľad NEZAPÍŠE — DB sa nezmení (porovnanie pred/po)
// ---------------------------------------------------------------------------

#[test]
fn nahlad_nezapise_db_sa_nezmeni_pred_a_po() {
    let dir = tmp_dir("nowrite");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "účet", 1);
        add_txn(&conn, 100, 10, 10.125, "2026-01-05", None);
        drop(conn);
    }

    let before = std::fs::read(&db).expect("bajty pred");
    let file = open(&db);
    let p = preview_mmb(&file, "davka-1");
    drop(file);

    // 1) zdrojové bajty sú IDENTICKÉ pred a po náhľade
    let after = std::fs::read(&db).expect("bajty po");
    assert_eq!(before, after, "náhľad MUSÍ nezmeniť zdroj (WI 223: žiadny zápis)");
    // 2) žiadne vedľajšie súbory (WAL/SQLITE-journal)
    for suffix in ["-wal", "-shm", "-journal"] {
        assert!(
            !dir.join(format!("scaffold.mmb{suffix}")).exists(),
            "náhľad vytvoril vedľajší súbor {suffix}"
        );
    }
    // 3) pripojenie je READ_ONLY: aj priamy pokus o zápis zlyhá
    let file = open(&db);
    let err = file
        .connection()
        .execute_batch("UPDATE ACCOUNTLIST_V1 SET ACCOUNTNAME = 'x'")
        .expect_err("zápis do read-only zdroja MUSÍ zlyhať");
    assert!(
        err.to_string().to_lowercase().contains("readonly"),
        "chyba zápisu musí byť SQLite READ_ONLY: {err}"
    );
    // náhľad beal záznamy, ale nič nenapísal — import_map_rows je PLÁN, nie zápis
    assert!(p.import_map_rows > 0, "náhľad vôbec nič nezmapoval");
    let after2 = std::fs::read(&db).expect("bajty po druhom náhľade");
    assert_eq!(before, after2, "druhý náhľad tiež nesmie zmeniť zdroj");
}

// ---------------------------------------------------------------------------
// (b) zaokrúhlenie sa objaví v reportu doslovne
// ---------------------------------------------------------------------------

#[test]
fn zaokruhlenie_sa_objavi_v_reporte_doslovne() {
    let dir = tmp_dir("rounding");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100); // 2 desatinné miesta
        add_account(&conn, 10, "účet", 1);
        // 10.125 je v binarke presné → exact = 1012.5 → half away from zero
        // → 1013 minor units, delta +0.5 minoru = +500000 e6
        add_txn(&conn, 100, 10, 10.125, "2026-01-05", None);
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "davka-2");

    let notes: Vec<_> = p
        .roundings
        .iter()
        .filter(|n| n.source_table == "CHECKINGACCOUNT_V1" && n.source_id == 100 && n.column == "TRANSAMOUNT")
        .collect();
    assert_eq!(notes.len(), 1, "zaokrúhlenie MUSÍ byť položkou reportu doslovne");
    let n = &notes[0];
    assert_eq!(n.raw, "10.125", "surová hodnota zdroja v reportu");
    assert_eq!(n.minor_units, 1013, "round_half_away_from_zero(1012.5) = 1013");
    assert_eq!(n.delta_e6, 500_000, "delta = +0.5 minoru v 1e-6 minor units");
    // žiadna chyba riadka — zaokrúhlenie nie je chyba
    assert!(
        p.errors.iter().all(|e| e.source_id != 100),
        "zaokrúhlenie nesmie generovať chybu riadka"
    );
}

// ---------------------------------------------------------------------------
// (c) nulová suma je platná nula, NIE chyba (WI 222 tu zlyhalo)
// ---------------------------------------------------------------------------

#[test]
fn nulova_suma_platna_nula_nie_chyba() {
    let dir = tmp_dir("zero");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "účet", 1);
        add_txn(&conn, 100, 10, 0.0, "2026-01-05", None);
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "davka-3");
    assert!(
        p.errors.iter().all(|e| e.source_id != 100),
        "nulová suma MUSÍ byť platná nula, nie chyba (WI 222 zlyhalo)"
    );
    assert!(
        p.roundings.iter().all(|n| n.source_id != 100),
        "nulová suma nie je zaokrúhlenie"
    );
    let txns = p
        .map_records
        .iter()
        .filter(|r| r.source_table == "CHECKINGACCOUNT_V1" && r.source_id == 100)
        .count();
    assert_eq!(txns, 1, "riadok s nulou sa mapuje");
}

// ---------------------------------------------------------------------------
// (d) mierka iná ako 2: JPY (SCALE=1 → 0 miest), CZK (SCALE=100 → 2 miesta)
// ---------------------------------------------------------------------------

#[test]
fn mierka_zdroja_jpy_scale_1_a_czk_scale_100() {
    assert_eq!(decimals_from_scale(1), Some(0), "JPY: SCALE=1 → 0 miest");
    assert_eq!(decimals_from_scale(100), Some(2), "CZK/EUR: SCALE=100 → 2 miesta");
    assert_eq!(decimals_from_scale(1000), Some(3));
    assert_eq!(decimals_from_scale(0), None, "SCALE=0 nie je mierka");
    assert_eq!(decimals_from_scale(50), None, "SCALE=50 nie je mocnina 10");
    // to_minor_units po JPY (0 miest): 1234.5 → 1235 (half away from zero)
    assert_eq!(to_minor_units(1234.0, 0), Some((1234, 0)));
    assert_eq!(to_minor_units(1234.5, 0), Some((1235, 500_000)));

    let dir = tmp_dir("scale");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "JPY", 1);
        add_currency(&conn, 2, "CZK", 100);
        add_account(&conn, 10, "jp účet", 1);
        add_account(&conn, 11, "cz účet", 2);
        add_txn(&conn, 100, 10, 1234.0, "2026-01-05", None); // JPY presne
        add_txn(&conn, 101, 10, 1234.5, "2026-01-06", None); // JPY .5 → zaokrúhli
        add_txn(&conn, 102, 11, 10.125, "2026-01-07", None); // CZK 2 miesta
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "davka-4");
    // JPY 1234.0: žiadne zaokrúhlenie (0 miest, presné)
    assert!(
        p.roundings.iter().all(|n| n.source_id != 100),
        "JPY bez desatinných miest: 1234.0 sa nezaokrúhľuje"
    );
    // JPY 1234.5: zaokrúhlenie na 1235 (0 miest)
    let jpy = p
        .roundings
        .iter()
        .find(|n| n.source_id == 101)
        .expect("JPY 1234.5 MUSÍ byť v reporte zaokrúhlení");
    assert_eq!(jpy.minor_units, 1235, "mierka JPY (0 miest) zo zdroja, nie tiché 2");
    // CZK 10.125: 1013 minor units (2 miesta)
    let czk = p
        .roundings
        .iter()
        .find(|n| n.source_id == 102)
        .expect("CZK 10.125 MUSÍ byť v reporte zaokrúhlení");
    assert_eq!(czk.minor_units, 1013, "mierka CZK (2 miesta) zo zdroja");
}

// ---------------------------------------------------------------------------
// mierka VŽDY zo zdroja: chýbajúca mena = menovitá chyba, nikdy tiché 2
// ---------------------------------------------------------------------------

#[test]
fn zadna_mena_nikdy_tiche_2() {
    let dir = tmp_dir("nocurrency");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 0); // neplatný SCALE
        add_account(&conn, 10, "účet", 999); // CURRENCYID mimo CURRENCYFORMATS
        add_txn(&conn, 100, 10, 10.5, "2026-01-05", None);
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "davka-5");
    assert!(
        p.errors
            .iter()
            .any(|e| e.code == "mmex_currency_missing" && e.source_table == "ACCOUNTLIST_V1"),
        "účet s neznámou menou MUSÍ mať menovitú chybu (tiché 2 zakázané, WI 222)"
    );
    assert!(
        p.errors
            .iter()
            .any(|e| e.code == "mmex_bad_scale" && e.source_id == 1),
        "SCALE=0 MUSÍ byť menovitá chyba mmex_bad_scale"
    );
    assert!(
        p.errors
            .iter()
            .any(|e| e.code == "mmex_currency_missing" && e.source_id == 100),
        "transakcia bez zistenej mierky nesmie byť ticho prevedená na 2 miesta"
    );
    assert!(
        p.roundings.iter().all(|n| n.source_id != 100),
        "riadok bez mierky sa neprevádza → nie je zaokrúhlenie"
    );
}

// ---------------------------------------------------------------------------
// kôš (DELETEDTIME, D-09), STATUS skratky, -1 = nevyplnené
// ---------------------------------------------------------------------------

#[test]
fn kos_statusy_a_minus1() {
    let dir = tmp_dir("trash");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "účet", 1);
        add_txn(&conn, 100, 10, 5.0, "2026-01-05", Some("2026-02-01T10:00:00")); // kôš
        // STATUS 'X' = neznáma skratka → varovanie; TOACCOUNTID/PAYEEID -1 = OK
        conn.execute(
            "INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, CATEGID, TRANSDATE) VALUES (101, 10, -1, -1, 'Withdrawal', 7.0, 7.0, 'X', -1, '2026-01-06')",
            [],
        ).expect("txn");
        // zlý dátum → menovitá chyba
        conn.execute(
            "INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, CATEGID, TRANSDATE) VALUES (102, 10, -1, -1, 'Deposit', 1.0, 1.0, '', -1, '05.01.2026')",
            [],
        ).expect("txn zlý dátum");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "davka-6");
    let counts = p
        .counts
        .iter()
        .find(|c| c.source_table == "CHECKINGACCOUNT_V1")
        .expect("počty transakcií");
    assert_eq!(counts.trash, 1, "DELETEDTIME → kôš sa počíta samostatne (D-36)");
    assert_eq!(counts.total, 3);
    assert_eq!(counts.errors, 1, "zlý dátum = menovitá chyba riadka");
    // kôš sa MAPUJE (nikdy hard delete)
    assert!(
        p.map_records
            .iter()
            .any(|r| r.source_table == "CHECKINGACCOUNT_V1" && r.source_id == 100),
        "riadok v koši sa mapuje, nie zahadzuje"
    );
    assert!(
        p.warnings
            .iter()
            .any(|w| w.contains("txn_unknown_status") && w.contains("'X'")),
        "neznáma STATUS skratka = varovanie (\"\"/R/V/F/D, doc 1019 §3.2)"
    );
    assert!(
        p.errors
            .iter()
            .any(|e| e.code == "mmex_bad_date" && e.source_id == 102),
        "dátum mimo YYYY-MM-DD / YYYY-MM-DDTHH:MM:SS = mmex_bad_date"
    );
}

// ---------------------------------------------------------------------------
// REPORT_V1 neaktívny archív; PATTERN/PROPERTIES/ACCESSINFO sa nespúšťajú
// ---------------------------------------------------------------------------

#[test]
fn reporty_regexy_accessinfo_nevykonavaju_sa() {
    let dir = tmp_dir("danger");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        conn.execute(
            "INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, CURRENCYID, ACCESSINFO) VALUES (10, 'účet', 1, 'heslo=zly-prikaz-from-suboru')",
            [],
        )
        .expect("účet s ACCESSINFO");
        conn.execute(
            "INSERT INTO PAYEE_V1 (PAYEEID, PAYEENAME, PATTERN) VALUES (20, 'prijemca', 'regex-moju-z-cudzieho-suboru(')",
            [],
        )
        .expect("payee");
        conn.execute(
            "INSERT INTO CUSTOMFIELD_V1 (FIELDID, REFTYPE, DESCRIPTION, TYPE, PROPERTIES) VALUES (30, 'Transaction', 'pole', 'String', '{\"regex\":\"(bad(\"}')",
            [],
        )
        .expect("customfield");
        conn.execute(
            "INSERT INTO REPORT_V1 (REPORTID, REPORTNAME, GROUPNAME, ACTIVE, SQLCONTENT, LUACONTENT) VALUES (40, 'zly report', 'G', 1, 'DROP TABLE fin_book;', 'os.execute(\"rm -rf /\")')",
            [],
        )
        .expect("report");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "davka-7");
    assert!(
        p.warnings
            .iter()
            .any(|w| w.contains("account_accessinfo_skipped")),
        "ACCESSINFO sa neimportuje (často heslá, doc 1019 §3.1)"
    );
    assert!(
        p.warnings
            .iter()
            .any(|w| w.contains("payee_pattern_not_compiled")),
        "PATTERN z cudzieho súboru sa nekompiluje/nespúšťa"
    );
    assert!(
        p.warnings
            .iter()
            .any(|w| w.contains("customfield_properties_not_executed")),
        "PROPERTIES (JSON s regexom) sa nespúšťa/nekompiluje"
    );
    assert!(
        p.warnings
            .iter()
            .any(|w| w.contains("report_archived_inactive") && w.contains("zly report")),
        "REPORT_V1 → neaktívny archív, nikdy nespúšťať (doc 1019 §3.17)"
    );
    assert!(
        p.map_records
            .iter()
            .any(|r| r.source_table == "REPORT_V1" && r.target_table == "fin_report"),
        "report sa mapuje ako archív (návrh záznamu), obsah sa nespúšťa"
    );
    // SETTING_V1/USAGE_V1 neimportovať — doslovne v skipped_tables
    assert_eq!(p.skipped_tables, vec!["SETTING_V1", "USAGE_V1"]);
    // mapovacie záznamy neobsahujú hodnoty stĺpcov vôbec → hodnota
    // ACCESSINFO nikam neprenikne (typ MapRecord má len tabuľky + ID)
    let has_values = p
        .map_records
        .iter()
        .any(|r| r.target_table.contains("heslo") || r.source_table.contains("heslo"));
    assert!(!has_values, "hodnoty stĺpcov nesmú unikať do mapovacích záznamov");
}

// ---------------------------------------------------------------------------
// fingerprint identity (doc 1019 §4): stabilný; UID má prednosť
// ---------------------------------------------------------------------------

#[test]
fn fingerprint_stabilny_a_uid_ma_prednost() {
    let dir = tmp_dir("fprint");
    let a = dir.join("a.mmb");
    let b = dir.join("b.mmb");
    scaffold_db(&a);
    scaffold_db(&b);
    {
        let conn = Connection::open(&b).expect("scaffolding");
        info(&conn, "UID", "mmex-uid-42");
        drop(conn);
    }
    let fa = preview_mmb(&open(&a), "d1").source_fingerprint;
    let fa2 = preview_mmb(&open(&a), "d2").source_fingerprint;
    let fb = preview_mmb(&open(&b), "d1").source_fingerprint;
    assert_eq!(fa, fa2, "rovnaká DB → rovnaký fingerprint (dávka nevadí)");
    assert_ne!(fa, fb, "UID v INFOTABLE MUSÍ meniť identitu zdroja");
    assert_eq!(fa.len(), 64, "SHA-256 hex");
}

// ---------------------------------------------------------------------------
// unit helpery: jediné zaokrúhlenie half away from zero
// ---------------------------------------------------------------------------

#[test]
fn zaokruhlenie_len_half_away_from_zero() {
    assert_eq!(round_half_away_from_zero(0.5), Some(1));
    assert_eq!(round_half_away_from_zero(-0.5), Some(-1));
    assert_eq!(round_half_away_from_zero(1.4999), Some(1));
    assert_eq!(round_half_away_from_zero(2.5), Some(3));
    assert_eq!(round_half_away_from_zero(-2.5), Some(-3));
    assert_eq!(round_half_away_from_zero(f64::NAN), None);
    assert_eq!(to_minor_units(0.0, 2), Some((0, 0)), "nula je platná nula");
}

// ===========================================================================
// WI 232 (F19, doplnenie WI 223): STOCK/STOCKHISTORY/SHAREINFO, ASSETS,
// TRANSLINK, CUSTOMFIELD/DATA — mapovanie, menovité varovania a menovité
// prasknuté referencie. OPRAVU JEŠTE VŽDY TESTOVÝ SCAFFOLDING —
// **NIE JE TO MMEX-OM VYGENEROVANÉ** (rovnaké pravidlo WI 216 ako vyššie:
// 8 slotov fixtúr prázdnych, hodnoty nie sú pravda pre testy zhody).
// Náhľad nesmie nikam zapísať — stráž (a) platí aj pre tieto entity.
// ===========================================================================

/// Scaffholding (nie MMEX): účet + mena + transakcia ako základ pre entity.
fn wi232_base(conn: &Connection) {
    add_currency(conn, 1, "EUR", 100);
    add_account(conn, 10, "investičný", 1);
    add_txn(conn, 100, 10, 500.0, "2026-01-05", None);
}

fn wi232_stock(conn: &Connection, id: i64, heldat: i64, symbol: &str, purchase_price: f64) {
    conn.execute(
        "INSERT INTO STOCK_V1 (STOCKID, HELDAT, PURCHASEDATE, STOCKNAME, SYMBOL, NUMSHARES, PURCHASEPRICE, CURRENTPRICE, VALUE, COMMISSION) VALUES (?1, ?2, '2024-05-02', ?3, ?4, 10, ?5, 11.0, 110.0, 1.5)",
        rusqlite::params![id, heldat, symbol, symbol, purchase_price],
    )
    .expect("stock");
}

// ---------------------------------------------------------------------------
// STOCK + SHAREINFO: mapované, miera cien z HELDAT (nie tichá 2);
// cudzí HELDAT = menovitý mmex_dangling_ref
// ---------------------------------------------------------------------------

#[test]
fn stock_a_shareinfo_mapovane_miera_z_heldat_a_zadna_ticha_dvojka() {
    let dir = tmp_dir("wi232-stock");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        wi232_base(&conn);
        wi232_stock(&conn, 50, 10, "ACME", 10.125); // miera z HELDAT=10 (EUR, 2 miesta)
        // SHAREINFO na transakciu 100: SHAREPRICE 10.125 → 1013 minor units
        conn.execute(
            "INSERT INTO SHAREINFO_V1 (SHAREINFOID, CHECKINGACCOUNTID, SHARENUMBER, SHAREPRICE, SHARECOMMISSION, SHARELOT) VALUES (60, 100, 10, 10.125, 1.004, '50')",
            [],
        )
        .expect("shareinfo");
        // cudzí HELDAT → menovitá chyba, NIE tiché preskočenie
        wi232_stock(&conn, 51, 999, "GHOST", 7.0);
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi232-1");
    // mapované záznamy
    assert!(
        p.map_records
            .iter()
            .any(|r| r.source_table == "STOCK_V1" && r.source_id == 50 && r.target_table == "fin_stock"),
        "STOCK_V1 sa mapuje na fin_stock (doc 1019 §4)"
    );
    assert!(
        p.map_records
            .iter()
            .any(|r| r.source_table == "SHAREINFO_V1" && r.source_id == 60 && r.target_table == "fin_trade"),
        "SHAREINFO_V1 sa mapuje na fin_trade (doc 1019 §4)"
    );
    // miera z HELDAT: PURCHASEPRICE 10.125 → 1013 minor units (EUR 2 miesta zo zdroja)
    let sp = p
        .roundings
        .iter()
        .find(|n| n.source_table == "STOCK_V1" && n.source_id == 50 && n.column == "PURCHASEPRICE")
        .expect("PURCHASEPRICE 10.125 MUSÍ byť v reporte zaokrúhlení");
    assert_eq!(sp.minor_units, 1013, "mierka akcie z HELDAT účtu, nie tiché 2");
    let price = p
        .roundings
        .iter()
        .find(|n| n.source_table == "SHAREINFO_V1" && n.source_id == 60 && n.column == "SHAREPRICE")
        .expect("SHAREPRICE 10.125 MUSÍ byť v reporte zaokrúhlení");
    assert_eq!(price.minor_units, 1013, "SHAREPRICE v miere účtu viazanej transakcie");
    let comm = p
        .roundings
        .iter()
        .find(|n| n.source_table == "SHAREINFO_V1" && n.source_id == 60 && n.column == "SHARECOMMISSION")
        .expect("SHARECOMMISSION 1.004 MUSÍ byť v reporte zaokrúhlení");
    assert_eq!(comm.minor_units, 100, "1.004 → 100 minor units (half away from zero)");
    assert_eq!(comm.delta_e6, -400_000, "nenulová strata ide do reportu");
    // predpoklad miery je hlásený menovitým varovaním
    assert!(
        p.warnings.iter().any(|w| w.contains("stock_scale_from_heldat")),
        "miera cien akcie z HELDAT je predpoklad — musí byť hlásený menovito"
    );
    // cudzí HELDAT = menovitá chyba
    assert!(
        p.errors
            .iter()
            .any(|e| e.code == "mmex_dangling_ref" && e.source_table == "STOCK_V1" && e.source_id == 51),
        "HELDAT mimo ACCOUNTLIST MUSÍ byť mmex_dangling_ref (karta WI 232)"
    );
    assert!(
        p.warnings
            .iter()
            .any(|w| w.contains("stock_scale_unknown") && w.contains("id=51")),
        "akcia bez platného HELDAT nesmie mať ticho prevedené sumy"
    );
    let counts = p.counts.iter().find(|c| c.source_table == "STOCK_V1").expect("počty STOCK");
    assert_eq!((counts.total, counts.mapped, counts.errors), (2, 1, 1));
}

// ---------------------------------------------------------------------------
// STOCKHISTORY: cudzí SYMBOL aj cudzí STOCKID = menovitý mmex_dangling_ref
// (karta: STOCKID, doc §3.12: SYMBOL — overujeme oboje podľa zdroja)
// ---------------------------------------------------------------------------

#[test]
fn stockhistory_prasknuty_symbol_a_stockid_menovite_dangling() {
    let dir = tmp_dir("wi232-history");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        wi232_base(&conn);
        wi232_stock(&conn, 50, 10, "ACME", 10.0);
        conn.execute(
            "INSERT INTO STOCKHISTORY_V1 (HISTID, SYMBOL, DATE, VALUE, UPDTYPE) VALUES (70, 'ACME', '2026-01-02', 10.125, 0)",
            [],
        )
        .expect("hist OK");
        conn.execute(
            "INSERT INTO STOCKHISTORY_V1 (HISTID, SYMBOL, DATE, VALUE, UPDTYPE) VALUES (71, 'GHOST', '2026-01-03', 5.0, 0)",
            [],
        )
        .expect("hist cudzí symbol");
        // varianta s STOCKID stĺpcom (karta WI 232)
        conn.execute_batch("ALTER TABLE STOCKHISTORY_V1 ADD COLUMN STOCKID INTEGER;")
            .expect("alter");
        conn.execute(
            "INSERT INTO STOCKHISTORY_V1 (HISTID, SYMBOL, DATE, VALUE, UPDTYPE, STOCKID) VALUES (72, 'ACME', '2026-01-04', 5.0, 0, 999)",
            [],
        )
        .expect("hist cudzi stockid");
        conn.execute(
            "INSERT INTO STOCKHISTORY_V1 (HISTID, SYMBOL, DATE, VALUE, UPDTYPE, STOCKID) VALUES (73, 'ACME', '2026-01-05', 10.125, 0, 50)",
            [],
        )
        .expect("hist platny stockid");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi232-2");
    assert!(
        p.map_records
            .iter()
            .any(|r| r.source_table == "STOCKHISTORY_V1" && r.source_id == 70 && r.target_table == "fin_price"),
        "STOCKHISTORY sa mapuje na fin_price (doc 1019 §4)"
    );
    let h = p
        .roundings
        .iter()
        .find(|n| n.source_table == "STOCKHISTORY_V1" && n.source_id == 70 && n.column == "VALUE")
        .expect("cena 10.125 MUSÍ byť v reporte zaokrúhlení");
    assert_eq!(h.minor_units, 1013, "mierka ceny z akcie (HELDAT), nie tiché 2");
    assert!(
        p.errors
            .iter()
            .any(|e| e.code == "mmex_dangling_ref" && e.source_table == "STOCKHISTORY_V1" && e.source_id == 71
                && e.detail.contains("SYMBOL")),
        "cudzí SYMBOL MUSÍ byť menovitý mmex_dangling_ref"
    );
    assert!(
        p.errors
            .iter()
            .any(|e| e.code == "mmex_dangling_ref" && e.source_table == "STOCKHISTORY_V1" && e.source_id == 72
                && e.detail.contains("STOCKID")),
        "cudzí STOCKID MUSÍ byť menovitý mmex_dangling_ref (karta WI 232)"
    );
    assert!(
        p.map_records
            .iter()
            .any(|r| r.source_table == "STOCKHISTORY_V1" && r.source_id == 73),
        "riadok s platným STOCKID sa mapuje"
    );
    let counts = p
        .counts
        .iter()
        .find(|c| c.source_table == "STOCKHISTORY_V1")
        .expect("počty STOCKHISTORY");
    assert_eq!((counts.total, counts.mapped, counts.errors), (4, 2, 2));
}

// ---------------------------------------------------------------------------
// TRANSLINK: prasknutá transakcia aj -1 LINKRECORDID = mmex_dangling_ref;
// neznámy LINKTYPE = menovité varovanie (nikdy ticho)
// ---------------------------------------------------------------------------

#[test]
fn translink_cudzicka_transakcia_a_minus1_record_menovite_dangling() {
    let dir = tmp_dir("wi232-translink");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        wi232_base(&conn);
        wi232_stock(&conn, 50, 10, "ACME", 10.0);
        conn.execute(
            "INSERT INTO ASSETS_V1 (ASSETID, STARTDATE, ASSETNAME, ASSETSTATUS, CURRENCYID, VALUE) VALUES (80, '2025-01-01', 'auto', 'Closed', 1, 9000.0)",
            [],
        )
        .expect("asset");
        conn.execute(
            "INSERT INTO TRANSLINK_V1 (TRANSLINKID, CHECKINGACCOUNTID, LINKTYPE, LINKRECORDID) VALUES (90, 100, 'Stock', 50)",
            [],
        )
        .expect("link OK");
        conn.execute(
            "INSERT INTO TRANSLINK_V1 (TRANSLINKID, CHECKINGACCOUNTID, LINKTYPE, LINKRECORDID) VALUES (91, 999, 'Stock', 50)",
            [],
        )
        .expect("link bez transakcie");
        conn.execute(
            "INSERT INTO TRANSLINK_V1 (TRANSLINKID, CHECKINGACCOUNTID, LINKTYPE, LINKRECORDID) VALUES (92, 100, 'Asset', -1)",
            [],
        )
        .expect("link -1 = nevyplnene");
        conn.execute(
            "INSERT INTO TRANSLINK_V1 (TRANSLINKID, CHECKINGACCOUNTID, LINKTYPE, LINKRECORDID) VALUES (93, 100, 'Transfer', 50)",
            [],
        )
        .expect("link neznamy typ");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi232-3");
    assert!(
        p.map_records
            .iter()
            .any(|r| r.source_table == "TRANSLINK_V1" && r.source_id == 90 && r.target_table == "fin_txn_link"),
        "TRANSLINK sa mapuje na fin_txn_link (doc 1019 §4)"
    );
    let dangling: Vec<_> = p
        .errors
        .iter()
        .filter(|e| e.code == "mmex_dangling_ref" && e.source_table == "TRANSLINK_V1")
        .collect();
    assert_eq!(dangling.len(), 2, "91 (bez transakcie) + 92 (-1 = nevyplnené) musia byť menovité chyby");
    assert!(dangling.iter().any(|e| e.source_id == 91 && e.detail.contains("CHECKINGACCOUNTID")));
    assert!(dangling.iter().any(|e| e.source_id == 92 && e.detail.contains("LINKRECORDID")));
    assert!(
        p.warnings
            .iter()
            .any(|w| w.contains("translink_unknown_linktype") && w.contains("'Transfer'")),
        "LINKTYPE mimo Asset/Stock = menovité varovanie (doc 1019 §3.14)"
    );
    let counts = p
        .counts
        .iter()
        .find(|c| c.source_table == "TRANSLINK_V1")
        .expect("počty TRANSLINK");
    assert_eq!((counts.total, counts.mapped, counts.errors), (4, 2, 2));
}

// ---------------------------------------------------------------------------
// CUSTOMFIELD/DATA: REFTYPE/TYPE overené; FIELDID a REFID prasknuté =
// menovitý mmex_dangling_ref (karta: nie tichá filtrácia)
// ---------------------------------------------------------------------------

#[test]
fn customfield_data_prasknuty_fieldid_a_refid_menovite_dangling() {
    let dir = tmp_dir("wi232-custom");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        wi232_base(&conn);
        conn.execute(
            "INSERT INTO CUSTOMFIELD_V1 (FIELDID, REFTYPE, DESCRIPTION, TYPE) VALUES (30, 'Transaction', 'pole', 'String')",
            [],
        )
        .expect("field OK");
        conn.execute(
            "INSERT INTO CUSTOMFIELD_V1 (FIELDID, REFTYPE, DESCRIPTION, TYPE) VALUES (31, 'Widget', 'divne', 'Weird')",
            [],
        )
        .expect("field neznamy");
        conn.execute(
            "INSERT INTO CUSTOMFIELDDATA_V1 (FIELDATADID, FIELDID, REFID, CONTENT) VALUES (40, 30, 100, 'ok')",
            [],
        )
        .expect("data OK");
        conn.execute(
            "INSERT INTO CUSTOMFIELDDATA_V1 (FIELDATADID, FIELDID, REFID, CONTENT) VALUES (41, 77, 100, 'bez pola')",
            [],
        )
        .expect("data bez pola");
        conn.execute(
            "INSERT INTO CUSTOMFIELDDATA_V1 (FIELDATADID, FIELDID, REFID, CONTENT) VALUES (42, 30, 999, 'cudzi ref')",
            [],
        )
        .expect("data cudzi ref");
        conn.execute(
            "INSERT INTO CUSTOMFIELDDATA_V1 (FIELDATADID, FIELDID, REFID, CONTENT) VALUES (43, 31, 5, 'neznamy reftype')",
            [],
        )
        .expect("data neznamy reftype");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi232-4");
    assert!(
        p.map_records
            .iter()
            .any(|r| r.source_table == "CUSTOMFIELDDATA_V1" && r.source_id == 40 && r.target_table == "fin_field_value"),
        "CUSTOMFIELDDATA sa mapuje na fin_field_value (doc 1019 §4)"
    );
    assert!(
        p.errors
            .iter()
            .any(|e| e.code == "mmex_dangling_ref" && e.source_table == "CUSTOMFIELDDATA_V1" && e.source_id == 41
                && e.detail.contains("FIELDID")),
        "FIELDID mimo CUSTOMFIELD MUSÍ byť menovitý mmex_dangling_ref"
    );
    assert!(
        p.errors
            .iter()
            .any(|e| e.code == "mmex_dangling_ref" && e.source_table == "CUSTOMFIELDDATA_V1" && e.source_id == 42
                && e.detail.contains("REFID")),
        "REFID mimo cieľovej tabuľky MUSÍ byť menovitý mmex_dangling_ref"
    );
    assert!(
        p.warnings.iter().any(|w| w.contains("customfield_unknown_reftype") && w.contains("'Widget'")),
        "neznámy REFTYPE = menovité varovanie (doc 1019 §3.15)"
    );
    assert!(
        p.warnings.iter().any(|w| w.contains("customfield_unknown_type") && w.contains("'Weird'")),
        "neznámy TYPE = menovité varovanie (doc 1019 §3.15)"
    );
    assert!(
        p.warnings
            .iter()
            .any(|w| w.contains("customfield_data_ref_unchecked") && w.contains("id=43")),
        "neznámy REFTYPE nesmie znamenať tichú kontrolu — menovité varovanie"
    );
    let counts = p
        .counts
        .iter()
        .find(|c| c.source_table == "CUSTOMFIELDDATA_V1")
        .expect("počty CUSTOMFIELDDATA");
    assert_eq!((counts.total, counts.mapped, counts.errors), (4, 2, 2));
}

// ---------------------------------------------------------------------------
// ASSETS: ASSETSTATUS/VALUECHANGE hlásené menovito; prasknutý CURRENCYID =
// mmex_dangling_ref; z majetku nevzniká transakcia
// ---------------------------------------------------------------------------

#[test]
fn assets_status_valuechange_a_miera_hlasene_menovite() {
    let dir = tmp_dir("wi232-assets");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        conn.execute(
            "INSERT INTO ASSETS_V1 (ASSETID, STARTDATE, ASSETNAME, ASSETSTATUS, CURRENCYID, VALUE, VALUECHANGEMODE, VALUECHANGE) VALUES (80, '2025-01-01', 'auto', 'Closed', 1, 9000.125, 'Percentage', 'Appreciates')",
            [],
        )
        .expect("asset OK");
        // ASSETSTATUS 'R' (skratka transakcie, nie majetku) + neznámy
        // VALUECHANGE + cudzí CURRENCYID → menovité hlásenia
        conn.execute(
            "INSERT INTO ASSETS_V1 (ASSETID, STARTDATE, ASSETNAME, ASSETSTATUS, CURRENCYID, VALUE, VALUECHANGE) VALUES (81, '2025-02-02', 'šperk', 'R', 999, 10.0, 'Sideways')",
            [],
        )
        .expect("asset divny");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi232-5");
    assert!(
        p.map_records
            .iter()
            .any(|r| r.source_table == "ASSETS_V1" && r.source_id == 80 && r.target_table == "fin_asset"),
        "ASSETS sa mapuje na fin_asset (doc 1019 §4)"
    );
    let v = p
        .roundings
        .iter()
        .find(|n| n.source_table == "ASSETS_V1" && n.source_id == 80 && n.column == "VALUE")
        .expect("VALUE 9000.125 MUSÍ byť v reporte zaokrúhlení");
    assert_eq!(v.minor_units, 900013, "mierka z CURRENCYID zdroja (EUR 2 miesta)");
    assert!(
        p.warnings
            .iter()
            .any(|w| w.contains("asset_unknown_status") && w.contains("'R'")),
        "ASSETSTATUS mimo Open/Closed = menovité varovanie (doc 1019 §3.11)"
    );
    assert!(
        p.warnings
            .iter()
            .any(|w| w.contains("asset_unknown_valuechange") && w.contains("'Sideways'")),
        "VALUECHANGE mimo None/Appreciates/Depreciates = menovité varovanie"
    );
    assert!(
        p.errors
            .iter()
            .any(|e| e.code == "mmex_dangling_ref" && e.source_table == "ASSETS_V1" && e.source_id == 81
                && e.detail.contains("CURRENCYID")),
        "cudzí CURRENCYID majetku MUSÍ byť menovitý mmex_dangling_ref"
    );
    // z majetku NEVZNIKÁ transakcia (doc 1019 §3.11: transakcie majetku idú
    // cez TRANSLINK) — v mapovacích záznamoch žiadny falošný fin_transaction
    let fake_txn = p
        .map_records
        .iter()
        .any(|r| r.source_table == "ASSETS_V1" && r.target_table == "fin_transaction");
    assert!(!fake_txn, "majetok sa nesmie mapovať ako transakcia");
    let counts = p.counts.iter().find(|c| c.source_table == "ASSETS_V1").expect("počty ASSETS");
    assert_eq!((counts.total, counts.mapped, counts.errors), (2, 1, 1));
}

// ---------------------------------------------------------------------------
// WI 232 anti-fikcia: náhľad so všetkými novými entitami NEZAPÍŠE —
// bajty zdroja pred/po identické, žiadne -wal/-journal, UPDATE zlyhá na
// SQLite READ_ONLY (rovnaká stráž ako WI 223, teraz nad plnou DB entít)
// ---------------------------------------------------------------------------

#[test]
fn nahlad_s_entityami_nezapise_db_sa_nezmeni_pred_a_po() {
    let dir = tmp_dir("wi232-nowrite");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        wi232_base(&conn);
        wi232_stock(&conn, 50, 10, "ACME", 10.125);
        conn.execute_batch(
            "INSERT INTO STOCKHISTORY_V1 (HISTID, SYMBOL, DATE, VALUE, UPDTYPE) VALUES (70, 'GHOST', '2026-01-02', 1.0, 0);
             INSERT INTO SHAREINFO_V1 (SHAREINFOID, CHECKINGACCOUNTID, SHARENUMBER, SHAREPRICE, SHARECOMMISSION, SHARELOT) VALUES (60, 999, 1, 2.0, 0.1, '50');
             INSERT INTO ASSETS_V1 (ASSETID, STARTDATE, ASSETNAME, ASSETSTATUS, CURRENCYID, VALUE) VALUES (80, '2025-01-01', 'auto', 'Open', 1, 5.0);
             INSERT INTO TRANSLINK_V1 (TRANSLINKID, CHECKINGACCOUNTID, LINKTYPE, LINKRECORDID) VALUES (90, 100, 'Asset', 80);
             INSERT INTO CUSTOMFIELD_V1 (FIELDID, REFTYPE, DESCRIPTION, TYPE) VALUES (30, 'Asset', 'pole', 'Decimal');
             INSERT INTO CUSTOMFIELDDATA_V1 (FIELDATADID, FIELDID, REFID, CONTENT) VALUES (40, 30, 80, '1.5');",
        )
        .expect("entity scaffolding");
        drop(conn);
    }
    let before = std::fs::read(&db).expect("bajty pred");
    let file = open(&db);
    let p = preview_mmb(&file, "wi232-6");
    drop(file);
    let after = std::fs::read(&db).expect("bajty po");
    assert_eq!(before, after, "náhľad MUSÍ nezmeniť zdroj (WI 232: žiadny zápis)");
    for suffix in ["-wal", "-shm", "-journal"] {
        assert!(
            !dir.join(format!("scaffold.mmb{suffix}")).exists(),
            "náhľad vytvoril vedľajší súbor {suffix}"
        );
    }
    let file = open(&db);
    let err = file
        .connection()
        .execute_batch("UPDATE STOCK_V1 SET STOCKNAME = 'x'")
        .expect_err("zápis do read-only zdroja MUSÍ zlyhať");
    assert!(
        err.to_string().to_lowercase().contains("readonly"),
        "chyba zápisu musí byť SQLite READ_ONLY: {err}"
    );
    // náhľad počítal a plánoval, ale len v pamäti
    assert!(p.import_map_rows > 0, "náhľad vôbec nič nezmapoval");
    let after2 = std::fs::read(&db).expect("bajty po druhom náhľade");
    assert_eq!(before, after2, "druhý náhľad tiež nesmie zmeniť zdroj");
}

// ===========================================================================
// WI 233 (F19): TAG/TAGLINK a BUDGETYEAR/BUDGETTABLE/BUDGETSPLIT → náhľad.
// DOSLOVNE: aj tieto `.mmb` **NIE SU MMEX-OM VYGENEROVANÉ** — je to
// scaffolding, ktorý postavil test sám cez rusqlite (WI 216: všetkých 8
// slotov v tests/fixtures/mmex/manifest.json je stále prázdnych, nič tu
// nefalšujeme). ⚠ otázky doc 1019 (presné reťazce TAGLINK.REFTYPE §3.6,
// tvar BUDGETYEARNAME a znamienko AMOUNT §3.10, kľúč BASECURRENCYID §3.7)
// sa na scaffoldingu merať nedajú — testy merajú, že náhľad ich hlási
// MENOVITO a nedomnievá sa za ne.
// ===========================================================================

/// Základ pre WI 233: mena EUR (SCALE 100 → 2 miesta zo zdroja), účet,
/// transakcia a plán (BILLSDEPOSITS) ako platné ciele TAGLINK/rozpočtov.
fn wi233_base(conn: &Connection) {
    add_currency(conn, 1, "EUR", 100);
    add_account(conn, 10, "bežný", 1);
    add_txn(conn, 100, 10, 50.0, "2026-01-05", None);
    conn.execute(
        "INSERT INTO BILLSDEPOSITS_V1 (BDID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, CATEGID, TRANSDATE, NEXTOCCURRENCEDATE, NUMOCCURRENCES, REPEATS) VALUES (200, 10, -1, -1, 'Withdrawal', 100.0, 100.0, '', -1, '2026-02-01', '2026-02-01', -1, 3)",
        [],
    )
    .expect("plán");
}

// ---------------------------------------------------------------------------
// TAG/TAGLINK: mapované na fin_tag/fin_tx_tag; kandidátske REFTYPE hlásené
// ako NEOVERENÉ (doc §3.6 ⚠, WI 216: žiadna MMEX fixtúra)
// ---------------------------------------------------------------------------

#[test]
fn tagy_a_taglink_mapovane_reftype_neoverene_hlasene() {
    let dir = tmp_dir("wi233-tags");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        wi233_base(&conn);
        conn.execute_batch(
            "INSERT INTO TAG_V1 (TAGID, TAGNAME, ACTIVE) VALUES (1, 'dovoz', 1);
             INSERT INTO TAG_V1 (TAGID, TAGNAME, ACTIVE) VALUES (2, 'export', 0);
             INSERT INTO SPLITTRANSACTIONS_V1 (SPLITTRANSID, TRANSID, CATEGID, SPLITTRANSAMOUNT) VALUES (150, 100, -1, 25.0);
             INSERT INTO TAGLINK_V1 (TAGLINKID, REFTYPE, REFID, TAGID) VALUES (10, 'transaction', 100, 1);
             INSERT INTO TAGLINK_V1 (TAGLINKID, REFTYPE, REFID, TAGID) VALUES (11, 'splittransaction', 150, 2);
             INSERT INTO TAGLINK_V1 (TAGLINKID, REFTYPE, REFID, TAGID) VALUES (12, 'repeating transaction', 200, 1);",
        )
        .expect("tagy scaffolding");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi233-1");
    assert!(
        p.map_records
            .iter()
            .any(|r| r.source_table == "TAG_V1" && r.source_id == 1 && r.target_table == "fin_tag")
            && p.map_records
                .iter()
                .any(|r| r.source_table == "TAG_V1" && r.source_id == 2 && r.target_table == "fin_tag"),
        "TAG_V1 sa mapuje na fin_tag (doc 1019 §4)"
    );
    for link in [10, 11, 12] {
        assert!(
            p.map_records
                .iter()
                .any(|r| r.source_table == "TAGLINK_V1" && r.source_id == link && r.target_table == "fin_tx_tag"),
            "TAGLINK_V1 id={link} sa mapuje na fin_tx_tag (doc 1019 §4)"
        );
    }
    assert!(
        p.warnings
            .iter()
            .any(|w| w.contains("taglink_reftype_unverified")),
        "kandidátske reťazce REFTYPE sú doc 1019 §3.6 ⚠ — náhľad MUSÍ hlásiť, že nie sú overené (WI 216)"
    );
    let counts = p
        .counts
        .iter()
        .find(|c| c.source_table == "TAGLINK_V1")
        .expect("počty TAGLINK");
    assert_eq!((counts.total, counts.mapped, counts.errors), (3, 3, 0));
}

// ---------------------------------------------------------------------------
// Neznámy REFTYPE = menovité varovanie `taglink_unknown_reftype`, NIE tichá
// filtrácia — riadok sa mapuje ďalej (karta WI 233)
// ---------------------------------------------------------------------------

#[test]
fn taglink_neznamy_reftype_hlasi_menovite_nie_ticho() {
    let dir = tmp_dir("wi233-reftype");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        wi233_base(&conn);
        conn.execute_batch(
            "INSERT INTO TAG_V1 (TAGID, TAGNAME, ACTIVE) VALUES (1, 'dovoz', 1);
             INSERT INTO TAGLINK_V1 (TAGLINKID, REFTYPE, REFID, TAGID) VALUES (10, 'GHOSTTYPE', 777, 1);",
        )
        .expect("taglink");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi233-2");
    assert!(
        p.warnings
            .iter()
            .any(|w| w.contains("taglink_unknown_reftype") && w.contains("'GHOSTTYPE'")),
        "neznámy REFTYPE MUSÍ byť menovité varovanie taglink_unknown_reftype (karta WI 233)"
    );
    assert!(
        p.map_records
            .iter()
            .any(|r| r.source_table == "TAGLINK_V1" && r.source_id == 10 && r.target_table == "fin_tx_tag"),
        "riadok s neznámym REFTYPE sa NESMIE ticho filtrovať — mapuje sa s varovaním"
    );
    let counts = p
        .counts
        .iter()
        .find(|c| c.source_table == "TAGLINK_V1")
        .expect("počty TAGLINK");
    assert_eq!((counts.total, counts.mapped, counts.errors), (1, 1, 0));
}

// ---------------------------------------------------------------------------
// Prasknutý REFID aj TAGID = menovitý `mmex_dangling_ref` (D-64), nie ticho
// (anti-fikčná dôkazová úloha karty WI 233)
// ---------------------------------------------------------------------------

#[test]
fn taglink_prasknuty_refid_a_tagid_menovite_dangling() {
    let dir = tmp_dir("wi233-dangling");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        wi233_base(&conn);
        conn.execute_batch(
            "INSERT INTO TAG_V1 (TAGID, TAGNAME, ACTIVE) VALUES (1, 'dovoz', 1);
             INSERT INTO TAGLINK_V1 (TAGLINKID, REFTYPE, REFID, TAGID) VALUES (10, 'transaction', 999, 1);
             INSERT INTO TAGLINK_V1 (TAGLINKID, REFTYPE, REFID, TAGID) VALUES (11, 'transaction', 100, 77);
             INSERT INTO TAGLINK_V1 (TAGLINKID, REFTYPE, REFID, TAGID) VALUES (12, 'transaction', 100, 1);",
        )
        .expect("taglink dangling");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi233-3");
    let dangling: Vec<_> = p
        .errors
        .iter()
        .filter(|e| e.code == "mmex_dangling_ref" && e.source_table == "TAGLINK_V1")
        .collect();
    assert_eq!(dangling.len(), 2, "10 (cudzí REFID) + 11 (cudzí TAGID) MUSIA byť menovité");
    assert!(dangling.iter().any(|e| e.source_id == 10 && e.detail.contains("REFID")));
    assert!(dangling.iter().any(|e| e.source_id == 11 && e.detail.contains("TAGID")));
    assert!(
        p.map_records
            .iter()
            .any(|r| r.source_table == "TAGLINK_V1" && r.source_id == 12),
        "platná väzba sa mapuje"
    );
    let counts = p
        .counts
        .iter()
        .find(|c| c.source_table == "TAGLINK_V1")
        .expect("počty TAGLINK");
    assert_eq!((counts.total, counts.mapped, counts.errors), (3, 1, 2));
}

// ---------------------------------------------------------------------------
// Rozpočty: BUDGETYEAR/BUDGETTABLE mapované; mierka zo základnej meny
// zdroja (EUR SCALE 100); zaokrúhlenie do reportu; ⚠ znamienko a tvar
// BUDGETYEARNAME hlásené menovito
// ---------------------------------------------------------------------------

#[test]
fn rozpocty_mapovane_miera_zakladnej_meny_a_rounding_report() {
    let dir = tmp_dir("wi233-budget");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        wi233_base(&conn);
        conn.execute_batch(
            "INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE, PARENTID) VALUES (20, 'Jedlo', 1, -1);
             INSERT INTO BUDGETYEAR_V1 (BUDGETYEARID, BUDGETYEARNAME) VALUES (5, '2026');
             INSERT INTO BUDGETYEAR_V1 (BUDGETYEARID, BUDGETYEARNAME) VALUES (6, '2026-03');
             INSERT INTO BUDGETYEAR_V1 (BUDGETYEARID, BUDGETYEARNAME) VALUES (7, 'Rozpocet 2026');
             INSERT INTO BUDGETTABLE_V1 (BUDGETENTRYID, BUDGETYEARID, CATEGID, PERIOD, AMOUNT, ACTIVE) VALUES (300, 5, 20, 'Monthly', 10.125, 1);
             INSERT INTO BUDGETTABLE_V1 (BUDGETENTRYID, BUDGETYEARID, CATEGID, PERIOD, AMOUNT, ACTIVE) VALUES (301, 6, 20, 'Yearly', -10.125, 1);",
        )
        .expect("rozpočet scaffolding");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi233-4");
    for year in [5, 6, 7] {
        assert!(
            p.map_records
                .iter()
                .any(|r| r.source_table == "BUDGETYEAR_V1" && r.source_id == year && r.target_table == "fin_budget_period"),
            "BUDGETYEAR_V1 id={year} sa mapuje na fin_budget_period (doc 1019 §4)"
        );
    }
    for entry in [300, 301] {
        assert!(
            p.map_records
                .iter()
                .any(|r| r.source_table == "BUDGETTABLE_V1" && r.source_id == entry && r.target_table == "fin_budget_entry"),
            "BUDGETTABLE_V1 id={entry} sa mapuje na fin_budget_entry (doc 1019 §4)"
        );
    }
    // miera zo ZDROJA (EUR SCALE=100 → 2 miesta): 10.125 → 1013 minor units
    let r = p
        .roundings
        .iter()
        .find(|n| n.source_table == "BUDGETTABLE_V1" && n.source_id == 300 && n.column == "AMOUNT")
        .expect("AMOUNT 10.125 MUSÍ byť v reporte zaokrúhlení");
    assert_eq!(r.minor_units, 1013, "half away from zero, miera zo zdroja");
    assert_eq!(r.delta_e6, 500_000, "nenulová strata ide do reportu");
    let r2 = p
        .roundings
        .iter()
        .find(|n| n.source_table == "BUDGETTABLE_V1" && n.source_id == 301 && n.column == "AMOUNT")
        .expect("AMOUNT -10.125 MUSÍ byť v reporte zaokrúhlení");
    assert_eq!(r2.minor_units, -1013, "znamienko sa zachováva, half away from zero aj do zápora");
    assert_eq!(r2.delta_e6, -500_000);
    assert!(
        p.warnings
            .iter()
            .any(|w| w.contains("budgetyear_name_unknown") && w.contains("'Rozpocet 2026'")),
        "tvar BUDGETYEARNAME je doc 1019 §3.10 ⚠ — neznámy tvar MUSÍ byť menovité varovanie"
    );
    assert!(
        p.warnings.iter().any(|w| w.contains("budget_sign_unverified")),
        "znamienko AMOUNT je doc 1019 §3.10 ⚠ — náhľad MUSÍ hlásiť, že ho nepretavuje"
    );
}

// ---------------------------------------------------------------------------
// Mierka VŽDY zo zdroja: JPY SCALE=1 → 0 miest, nikdy tiché `2` (WI 222
// dostal za to blocker dvakrát)
// ---------------------------------------------------------------------------

#[test]
fn rozpocet_miera_zdroja_jpy_scale_1_nikdy_tiche_2() {
    let dir = tmp_dir("wi233-jpy");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "JPY", 1); // BASECURRENCYID=1 zo scaffoldu
        add_account(&conn, 10, "bežný", 1);
        conn.execute_batch(
            "INSERT INTO BUDGETYEAR_V1 (BUDGETYEARID, BUDGETYEARNAME) VALUES (5, '2026');
             INSERT INTO BUDGETTABLE_V1 (BUDGETENTRYID, BUDGETYEARID, CATEGID, PERIOD, AMOUNT, ACTIVE) VALUES (300, 5, -1, 'Monthly', 12.5, 1);",
        )
        .expect("jpy rozpočet");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi233-5");
    let r = p
        .roundings
        .iter()
        .find(|n| n.source_table == "BUDGETTABLE_V1" && n.source_id == 300 && n.column == "AMOUNT")
        .expect("AMOUNT 12.5 MUSÍ byť v reporte zaokrúhlení");
    assert_eq!(r.minor_units, 13, "JPY SCALE=1 → 0 desatinných miest zo zdroja, NIE 1250 (tiché 2)");
    assert_eq!(r.delta_e6, 500_000);
}

// ---------------------------------------------------------------------------
// Základná mena nezistená zo zdroja = menovité `budget_scale_missing`;
// sumy sa neprevedú — tichá mierka 2 je zakázaná (WI 222)
// ---------------------------------------------------------------------------

#[test]
fn rozpocet_bez_zakladnej_meny_menovite_varovanie_zadna_ticha_dvojka() {
    let dir = tmp_dir("wi233-noscale");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        wi233_base(&conn);
        conn.execute("DELETE FROM INFOTABLE_V1 WHERE key = 'BASECURRENCYID'", [])
            .expect("odstráň BASECURRENCYID");
        conn.execute_batch(
            "INSERT INTO BUDGETYEAR_V1 (BUDGETYEARID, BUDGETYEARNAME) VALUES (5, '2026');
             INSERT INTO BUDGETTABLE_V1 (BUDGETENTRYID, BUDGETYEARID, CATEGID, PERIOD, AMOUNT, ACTIVE) VALUES (300, 5, -1, 'Monthly', 10.125, 1);",
        )
        .expect("rozpočet bez základnej meny");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi233-6");
    assert!(
        p.warnings
            .iter()
            .any(|w| w.contains("budget_scale_missing")),
        "nedostupná mierka MUSÍ byť menovité varovanie budget_scale_missing (WI 222: tiché 2 zakázané)"
    );
    let converted = p
        .roundings
        .iter()
        .any(|n| n.source_table == "BUDGETTABLE_V1" && n.source_id == 300);
    assert!(!converted, "bez mierky zo zdroja sa sumy NESMÚ previesť ticho");
    assert!(
        p.map_records
            .iter()
            .any(|r| r.source_table == "BUDGETTABLE_V1" && r.source_id == 300),
        "položka sa mapuje ďalej — varovanie ju netlmovalne nefiltruje"
    );
}

// ---------------------------------------------------------------------------
// Prasknutý BUDGETYEARID / CATEGID = menovitý mmex_dangling_ref (karta)
// ---------------------------------------------------------------------------

#[test]
fn budgettable_prasknuty_yearid_a_categid_menovite_dangling() {
    let dir = tmp_dir("wi233-bdangling");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        wi233_base(&conn);
        conn.execute_batch(
            "INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE, PARENTID) VALUES (20, 'Jedlo', 1, -1);
             INSERT INTO BUDGETYEAR_V1 (BUDGETYEARID, BUDGETYEARNAME) VALUES (5, '2026');
             INSERT INTO BUDGETTABLE_V1 (BUDGETENTRYID, BUDGETYEARID, CATEGID, PERIOD, AMOUNT, ACTIVE) VALUES (300, 99, 20, 'Monthly', 10.0, 1);
             INSERT INTO BUDGETTABLE_V1 (BUDGETENTRYID, BUDGETYEARID, CATEGID, PERIOD, AMOUNT, ACTIVE) VALUES (301, 5, 77, 'Monthly', 10.0, 1);
             INSERT INTO BUDGETTABLE_V1 (BUDGETENTRYID, BUDGETYEARID, CATEGID, PERIOD, AMOUNT, ACTIVE) VALUES (302, 5, 20, 'Monthly', 10.0, 1);",
        )
        .expect("budget dangling");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi233-7");
    let dangling: Vec<_> = p
        .errors
        .iter()
        .filter(|e| e.code == "mmex_dangling_ref" && e.source_table == "BUDGETTABLE_V1")
        .collect();
    assert_eq!(dangling.len(), 2, "300 (cudzí BUDGETYEARID) + 301 (cudzí CATEGID) MUSIA byť menovité");
    assert!(dangling.iter().any(|e| e.source_id == 300 && e.detail.contains("BUDGETYEARID")));
    assert!(dangling.iter().any(|e| e.source_id == 301 && e.detail.contains("CATEGID")));
    let counts = p
        .counts
        .iter()
        .find(|c| c.source_table == "BUDGETTABLE_V1")
        .expect("počty BUDGETTABLE");
    assert_eq!((counts.total, counts.mapped, counts.errors), (3, 1, 2));
}

// ---------------------------------------------------------------------------
// Starý model CATEGID+SUBCATEGID (doc 1019 §2/§3.10 ⚠): SUBCATEGORY_V1
// existuje → kontrola; prasknutý SUBCATEGID = mmex_dangling_ref; stĺpec je
// ale SUBCATEGORY_V1 nie → `budget_category_model_ambiguous`, NIE tichá
// domnienka
// ---------------------------------------------------------------------------

#[test]
fn budgettable_stary_model_subcategid_ok_a_dangling() {
    let dir = tmp_dir("wi233-oldcat");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        wi233_base(&conn);
        conn.execute_batch(
            "CREATE TABLE SUBCATEGORY_V1 (SUBCATID INTEGER PRIMARY KEY, SUBCATEGNAME TEXT, CATEGID INTEGER);
             ALTER TABLE BUDGETTABLE_V1 ADD COLUMN SUBCATEGID INTEGER;
             INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE, PARENTID) VALUES (20, 'Jedlo', 1, -1);
             INSERT INTO SUBCATEGORY_V1 (SUBCATID, SUBCATEGNAME, CATEGID) VALUES (40, 'Diet', 20);
             INSERT INTO BUDGETYEAR_V1 (BUDGETYEARID, BUDGETYEARNAME) VALUES (5, '2026');
             INSERT INTO BUDGETTABLE_V1 (BUDGETENTRYID, BUDGETYEARID, CATEGID, PERIOD, AMOUNT, ACTIVE, SUBCATEGID) VALUES (300, 5, 20, 'Monthly', 10.0, 1, 40);
             INSERT INTO BUDGETTABLE_V1 (BUDGETENTRYID, BUDGETYEARID, CATEGID, PERIOD, AMOUNT, ACTIVE, SUBCATEGID) VALUES (301, 5, 20, 'Monthly', 10.0, 1, 77);",
        )
        .expect("starý model");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi233-8");
    assert!(
        p.map_records
            .iter()
            .any(|r| r.source_table == "BUDGETTABLE_V1" && r.source_id == 300),
        "starý model s platnou podkategóriou sa mapuje"
    );
    assert!(
        p.errors
            .iter()
            .any(|e| e.code == "mmex_dangling_ref" && e.source_table == "BUDGETTABLE_V1"
                && e.source_id == 301 && e.detail.contains("SUBCATEGID")),
        "prasknutý SUBCATEGID MUSÍ byť menovitý mmex_dangling_ref (karta WI 233)"
    );
    let counts = p
        .counts
        .iter()
        .find(|c| c.source_table == "BUDGETTABLE_V1")
        .expect("počty BUDGETTABLE");
    assert_eq!((counts.total, counts.mapped, counts.errors), (2, 1, 1));
}

#[test]
fn budgettable_kombinacia_subcategid_bez_subcategory_hlasena() {
    // scaffold SUBCATEGORY_V1 netvorí (nový model s PARENTID); stĺpec
    // SUBCATEGID tu ale je → neznáma kombinácia starého/novej kategórie
    let dir = tmp_dir("wi233-ambig");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        wi233_base(&conn);
        conn.execute_batch(
            "ALTER TABLE BUDGETTABLE_V1 ADD COLUMN SUBCATEGID INTEGER;
             INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE, PARENTID) VALUES (20, 'Jedlo', 1, -1);
             INSERT INTO BUDGETYEAR_V1 (BUDGETYEARID, BUDGETYEARNAME) VALUES (5, '2026');
             INSERT INTO BUDGETTABLE_V1 (BUDGETENTRYID, BUDGETYEARID, CATEGID, PERIOD, AMOUNT, ACTIVE, SUBCATEGID) VALUES (302, 5, 20, 'Monthly', 10.0, 1, 40);",
        )
        .expect("ambiguita");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi233-8b");
    assert!(
        p.warnings
            .iter()
            .any(|w| w.contains("budget_category_model_ambiguous") && w.contains("id=302")),
        "SUBCATEGID bez SUBCATEGORY_V1 = neznáma kombinácia starého/novej kategórie — varovanie, NIE tichá domnienka"
    );
    assert!(
        p.map_records
            .iter()
            .any(|r| r.source_table == "BUDGETTABLE_V1" && r.source_id == 302),
        "ambigutný riadok sa mapuje s varovaním, nie je ticho filtrovaný"
    );
}

// ---------------------------------------------------------------------------
// BUDGETSPLITTRANSACTIONS_V1 (doc §3.9): prasknutý TRANSID/CATEGID =
// mmex_dangling_ref; súčty splitov cez i64 checked_add — pretečenie je
// menovitý `budget_split_sum_overflow`, nikdy f64 (D-35)
// ---------------------------------------------------------------------------

#[test]
fn budgetsplit_prasknuty_transid_a_sucet_i64_checked_add() {
    let dir = tmp_dir("wi233-bsplit");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        wi233_base(&conn); // plán BDID=200
        conn.execute_batch(
            "INSERT INTO BUDGETSPLITTRANSACTIONS_V1 (SPLITTRANSID, TRANSID, CATEGID, SPLITTRANSAMOUNT) VALUES (400, 200, -1, 9.0e16);
             INSERT INTO BUDGETSPLITTRANSACTIONS_V1 (SPLITTRANSID, TRANSID, CATEGID, SPLITTRANSAMOUNT) VALUES (401, 200, -1, 9.0e16);
             INSERT INTO BUDGETSPLITTRANSACTIONS_V1 (SPLITTRANSID, TRANSID, CATEGID, SPLITTRANSAMOUNT) VALUES (402, 999, -1, 5.0);
             INSERT INTO BUDGETSPLITTRANSACTIONS_V1 (SPLITTRANSID, TRANSID, CATEGID, SPLITTRANSAMOUNT) VALUES (403, 200, 77, 5.0);
             INSERT INTO BUDGETSPLITTRANSACTIONS_V1 (SPLITTRANSID, TRANSID, CATEGID, SPLITTRANSAMOUNT) VALUES (404, 200, -1, 10.125);",
        )
        .expect("budgetsplit");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi233-9");
    assert!(
        p.errors
            .iter()
            .any(|e| e.code == "mmex_dangling_ref" && e.source_table == "BUDGETSPLITTRANSACTIONS_V1"
                && e.source_id == 402 && e.detail.contains("TRANSID")),
        "TRANSID mimo BILLSDEPOSITS MUSÍ byť menovitý mmex_dangling_ref (doc §3.9)"
    );
    assert!(
        p.errors
            .iter()
            .any(|e| e.code == "mmex_dangling_ref" && e.source_table == "BUDGETSPLITTRANSACTIONS_V1"
                && e.source_id == 403 && e.detail.contains("CATEGID")),
        "CATEGID mimo kategórií MUSÍ byť menovitý mmex_dangling_ref"
    );
    assert!(
        p.errors
            .iter()
            .any(|e| e.code == "budget_split_sum_overflow" && e.source_table == "BUDGETSPLITTRANSACTIONS_V1"
                && e.source_id == 401),
        "súčet splitov 9e18+9e18 prerieši i64 — MUSÍ byť menovitý budget_split_sum_overflow (checked_add, nikdy f64)"
    );
    let r = p
        .roundings
        .iter()
        .find(|n| n.source_table == "BUDGETSPLITTRANSACTIONS_V1" && n.source_id == 404 && n.column == "SPLITTRANSAMOUNT")
        .expect("SPLITTRANSAMOUNT 10.125 MUSÍ byť v reporte zaokrúhlení");
    assert_eq!(r.minor_units, 1013, "miera zo základnej meny zdroja (EUR 100)");
    for id in [400, 404] {
        assert!(
            p.map_records
                .iter()
                .any(|r| r.source_table == "BUDGETSPLITTRANSACTIONS_V1" && r.source_id == id
                    && r.target_table == "fin_schedule_split"),
            "BUDGETSPLITTRANSACTIONS_V1 id={id} sa mapuje na fin_schedule_split (doc 1019 §4)"
        );
    }
    let counts = p
        .counts
        .iter()
        .find(|c| c.source_table == "BUDGETSPLITTRANSACTIONS_V1")
        .expect("počty BUDGETSPLITTRANSACTIONS");
    assert_eq!((counts.total, counts.mapped, counts.errors), (5, 2, 3));
}

// ---------------------------------------------------------------------------
// WI 233 anti-fikcia: náhľad s tagmi a rozpočtami NEZAPÍŠE — bajty zdroja
// pred/po identické, žiadne -wal/-journal, UPDATE zlyhá na SQLite READ_ONLY
// (rovnaká stráž ako WI 223/232, teraz nad tagmi a rozpočtami)
// ---------------------------------------------------------------------------

#[test]
fn nahlad_s_tagmi_rozpocetmi_nezapise_db_sa_nezmeni_pred_a_po() {
    let dir = tmp_dir("wi233-nowrite");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        wi233_base(&conn);
        conn.execute_batch(
            "INSERT INTO TAG_V1 (TAGID, TAGNAME, ACTIVE) VALUES (1, 'dovoz', 1);
             INSERT INTO TAGLINK_V1 (TAGLINKID, REFTYPE, REFID, TAGID) VALUES (10, 'transaction', 100, 1);
             INSERT INTO TAGLINK_V1 (TAGLINKID, REFTYPE, REFID, TAGID) VALUES (11, 'transaction', 999, 1);
             INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE, PARENTID) VALUES (20, 'Jedlo', 1, -1);
             INSERT INTO BUDGETYEAR_V1 (BUDGETYEARID, BUDGETYEARNAME) VALUES (5, '2026');
             INSERT INTO BUDGETTABLE_V1 (BUDGETENTRYID, BUDGETYEARID, CATEGID, PERIOD, AMOUNT, ACTIVE) VALUES (300, 5, 20, 'Monthly', 10.125, 1);
             INSERT INTO BUDGETSPLITTRANSACTIONS_V1 (SPLITTRANSID, TRANSID, CATEGID, SPLITTRANSAMOUNT) VALUES (400, 200, 20, 4.0);",
        )
        .expect("tagy+rozpočty scaffolding");
        drop(conn);
    }
    let before = std::fs::read(&db).expect("bajty pred");
    let file = open(&db);
    let p = preview_mmb(&file, "wi233-10");
    drop(file);
    let after = std::fs::read(&db).expect("bajty po");
    assert_eq!(before, after, "náhľad MUSÍ nezmeniť zdroj (WI 233: žiadny zápis)");
    for suffix in ["-wal", "-shm", "-journal"] {
        assert!(
            !dir.join(format!("scaffold.mmb{suffix}")).exists(),
            "náhľad vytvoril vedľajší súbor {suffix}"
        );
    }
    let file = open(&db);
    let err = file
        .connection()
        .execute_batch("UPDATE BUDGETTABLE_V1 SET AMOUNT = 0")
        .expect_err("zápis do read-only zdroja MUSÍ zlyhať");
    assert!(
        err.to_string().to_lowercase().contains("readonly"),
        "chyba zápisu musí byť SQLite READ_ONLY: {err}"
    );
    // náhľad počítal a plánoval, ale len v pamäti
    assert!(p.import_map_rows > 0, "náhľad vôbec nič nezmapoval");
    let after2 = std::fs::read(&db).expect("bajty po druhom náhľade");
    assert_eq!(before, after2, "druhý náhľad tiež nesmie zmeniť zdroj");
}

// ===========================================================================
// WI 235 — bezpečnostný rez: `ACCESSINFO` / `SETTING_V1` / `USAGE_V1` sa
// NEimportujú a MUSÍ to byť hlásené menovito a s počtom riadkov, BEZ
// HODNÔT (doc 1019 §3.1 „prístupové údaje (často heslá!) → neimportovať
// predvolene“; §3.8 „SETTING_V1 … a USAGE_V1 … neimportujeme“; §4
// „INFOTABLE_V1 → fin_book_setting | len vybrané kľúče“).
//
// Opäť platí: každá DB tu je **testový scaffolding** postavený rusqlite —
// **NIE JE TO MMEX-om vygenerované** (WI 216: 8 slotov manifestu prázdnych,
// nič nefalšované). `WI235_MARKER` je testová značka, nie skutočné heslo.
// ===========================================================================

const WI235_MARKER: &str = "WI235-MARKER-heslo-z-scaffoldu-4f13c9";

/// Scaffolding tabuliek, ktoré zámerne NEimportujeme (doc 1019 §3.8/§4).
/// Mená stĺpcov sú neutrálne — doc 1019 ich neuvádza (§3.8 ⚠).
fn wi235_add_skipped_tables(conn: &Connection) {
    conn.execute_batch(
        "CREATE TABLE SETTING_V1 (id INTEGER PRIMARY KEY, key TEXT, value TEXT);
         CREATE TABLE USAGE_V1 (id INTEGER PRIMARY KEY, key TEXT, value TEXT);
         CREATE TABLE ACCESSINFO_V1 (id INTEGER PRIMARY KEY, username TEXT, password TEXT);",
    )
    .expect("scaffolding neimportovaných tabuliek");
}

fn wi235_report(p: &node::modules::finance_mmex_map::MmbPreview) -> String {
    // celý report: štruktúra + varovania — marker nesmie byť NIKDE v nich
    format!("{p:?}\n{}", p.warnings.join("\n"))
}

fn wi235_has_warning(p: &node::modules::finance_mmex_map::MmbPreview, code: &str) -> bool {
    p.warnings.iter().any(|w| w.contains(code))
}

fn wi235_count(p: &node::modules::finance_mmex_map::MmbPreview, table: &str) -> Option<usize> {
    p.skipped_row_counts
        .iter()
        .find(|(t, _)| *t == table)
        .map(|(_, n)| *n)
}

// ---------------------------------------------------------------------------
// (1) JADRO KARTY — marker z ACCESSINFO sa v reporte NIEJE (presný zápor),
//     prítomnosť je hlásená menovito a počtom
// ---------------------------------------------------------------------------

#[test]
fn wi235_marker_z_accessinfo_nieje_v_reporte() {
    let dir = tmp_dir("wi235-marker");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        // ACCESSINFO stĺpec (doc 1019 §3.1) — dve riadky s hodnotou
        conn.execute(
            "INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, CURRENCYID, ACCESSINFO) VALUES (10, 'účet', 1, ?1)",
            rusqlite::params![WI235_MARKER],
        )
        .expect("účet s ACCESSINFO");
        conn.execute(
            "INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, CURRENCYID, ACCESSINFO) VALUES (11, 'druhy', 1, 'druhy-tajny-retazec')",
            [],
        )
        .expect("druhý účet s ACCESSINFO");
        conn.execute(
            "INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, CURRENCYID, ACCESSINFO) VALUES (12, 'prazdny', 1, '   ')",
            [],
        )
        .expect("účet s prázdnu ACCESSINFO");
        wi235_add_skipped_tables(&conn);
        conn.execute(
            "INSERT INTO SETTING_V1 (key, value) VALUES ('vzhled', ?1)",
            rusqlite::params![WI235_MARKER],
        )
        .expect("SETTING_V1 riadok");
        conn.execute(
            "INSERT INTO USAGE_V1 (key, value) VALUES ('stat', ?1)",
            rusqlite::params![WI235_MARKER],
        )
        .expect("USAGE_V1 riadok");
        conn.execute(
            "INSERT INTO ACCESSINFO_V1 (username, password) VALUES ('u', ?1)",
            rusqlite::params![WI235_MARKER],
        )
        .expect("ACCESSINFO_V1 riadok");
        // INFOTABLE: nevybraný kľúč s markerom v HODNOTE → ani ten nesmie
        // presiaknuť do reportu
        info(&conn, "CSV_PRESET_UNSELECTED", WI235_MARKER);
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi235-1");

    // (a) prítomnosť hlásená POČTOM, nie ticho preskočená
    assert_eq!(
        wi235_count(&p, "ACCOUNTLIST_V1.ACCESSINFO"),
        Some(2),
        "počítajú sa len riadky s NEPRÁZDNU hodnotou (prázdna ACCESSINFO nie je tajomstvo)"
    );
    assert_eq!(wi235_count(&p, "SETTING_V1"), Some(1));
    assert_eq!(wi235_count(&p, "USAGE_V1"), Some(1));
    assert_eq!(wi235_count(&p, "ACCESSINFO_V1"), Some(1));

    // (b) menovité varovania podľa karty
    assert!(
        wi235_has_warning(&p, "accessinfo_not_imported"),
        "karta vyžaduje menovité varovanie accessinfo_not_imported"
    );
    assert!(
        wi235_has_warning(&p, "setting_v1_not_imported"),
        "karta vyžaduje menovité varovanie setting_v1_not_imported"
    );
    assert!(
        wi235_has_warning(&p, "usage_v1_not_imported"),
        "karta vyžaduje menovité varovanie usage_v1_not_imported"
    );

    // (c) PRESNÝ ZÁPOR: marker sa v reporte NIEJE — ani skrátený, ani hash.
    // Nie „nevyzerá, že tam je“: priamy reťazový zápor nad celým reportom.
    let report = wi235_report(&p);
    assert!(
        !report.contains(WI235_MARKER),
        "JADRO WI 235: hodnota z ACCESSINFO/SETTING_V1/USAGE_V1 sa NESMIE objaviť v reporte"
    );
    assert!(
        !report.contains("druhy-tajny-retazec"),
        "ani druhá ACCESSINFO hodnota nesmie unikať do reportu"
    );
}

// ---------------------------------------------------------------------------
// (2) prítomnosť je HLÁSENÁ počtom riadkov, nie ticho preskočená;
//     neprítomná tabuľka sa neprediera ako prítomná
// ---------------------------------------------------------------------------

#[test]
fn wi235_pritomnost_hlasena_poctom_nie_ticho_preskocena() {
    // A) scaffold bez SETTING_V1/USAGE_V1 (štandardný scaffholding WI 223):
    //    žiadne položky skipped_row_counts — nič sa nenemyšľa
    let dir = tmp_dir("wi235-absent");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "účet", 1);
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi235-2a");
    assert_eq!(wi235_count(&p, "SETTING_V1"), None, "tabuľka neexistuje → neprediera sa");
    assert_eq!(wi235_count(&p, "USAGE_V1"), None);
    assert!(
        !wi235_has_warning(&p, "setting_v1_not_imported"),
        "varovanie len pre SKUTOČNE prítomnú tabuľku"
    );
    assert!(
        !wi235_has_warning(&p, "accessinfo_not_imported"),
        "účty bez ACCESSINFO → žiadne accessinfo_not_imported"
    );
    drop(file);

    // B) tabuľky existujú ale sú PRÁZDNE → prítomnosť hlásená počtom 0
    let dir = tmp_dir("wi235-empty");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        wi235_add_skipped_tables(&conn);
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi235-2b");
    assert_eq!(wi235_count(&p, "SETTING_V1"), Some(0), "prázdna tabuľka je stále prítomná a hlásená");
    assert_eq!(wi235_count(&p, "USAGE_V1"), Some(0));
    assert_eq!(wi235_count(&p, "ACCESSINFO_V1"), Some(0));
    assert!(wi235_has_warning(&p, "setting_v1_not_imported"));
    assert!(wi235_has_warning(&p, "usage_v1_not_imported"));
    assert!(wi235_has_warning(&p, "accessinfo_not_imported"));
}

// ---------------------------------------------------------------------------
// (3) INFOTABLE_V1 → fin_book_setting LEN vybrané kľúče: menovité varovanie
//     so zoznamom kľúčov a počtom nemapovaných; hodnoty nevybraných kľúčov
//     sa do reportu nedostávajú
// ---------------------------------------------------------------------------

#[test]
fn wi235_infotable_len_vybrane_kluce_hlasene_bez_hodnot() {
    let dir = tmp_dir("wi235-infotable");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        // scaffold_db už má DATAVERSION, USERNAME, BASECURRENCYID;
        // vybrané (SELECTED) z nich sú USERNAME + BASECURRENCYID,
        // DATAVERSION je nevybraný kľúč → hlásený ako nemapovaný.
        info(&conn, "FINANCIALYEARSTARTDAY", "1");
        info(&conn, "FINANCIALYEARSTARTMONTH", "1");
        info(&conn, "ATTACHMENTS_FOLDER", WI235_MARKER);
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi235-3");

    assert!(
        wi235_has_warning(&p, "infotable_selected_keys_only"),
        "karta vyžaduje menovité varovanie pri kľúčoch INFOTABLE_V1 (len vybrané → fin_book_setting)"
    );
    let w = p
        .warnings
        .iter()
        .find(|w| w.contains("infotable_selected_keys_only"))
        .expect("varovanie infotable_selected_keys_only");
    // 6 kľúčov spolu: DATAVERSION, USERNAME, BASECURRENCYID,
    // FINANCIALYEARSTARTDAY, FINANCIALYEARSTARTMONTH, ATTACHMENTS_FOLDER;
    // vybrané 4 (USERNAME, BASECURRENCYID, FINANCIALYEARSTART{DAY,MONTH}),
    // neimportované 2 (DATAVERSION, ATTACHMENTS_FOLDER)
    assert!(w.contains("6 kľúčov"), "počet kľúčov zdroja: {w}");
    assert!(w.contains("vybrané 4"), "počet vybraných: {w}");
    assert!(w.contains("2 kľúčov sa neimportuje"), "počet neimportovaných: {w}");
    for key in [
        "BASECURRENCYID",
        "USERNAME",
        "FINANCIALYEARSTARTDAY",
        "FINANCIALYEARSTARTMONTH",
        "DATEFORMAT",
    ] {
        assert!(w.contains(key), "zoznam vybraných kľúčov musí byť DOSLOVNE v varovaní: {key}");
    }
    // hodnoty nevybraných kľúčov (tu ATTACHMENTS_FOLDER) do reportu nesiahnu
    assert!(
        !wi235_report(&p).contains(WI235_MARKER),
        "hodnota nevybraného INFOTABLE kľúča sa NESMIE objaviť v reporte"
    );
    // mapped INFOTABLE_V1 = len vybrané kľúče
    let counts = p
        .counts
        .iter()
        .find(|c| c.source_table == "INFOTABLE_V1")
        .expect("počty INFOTABLE_V1");
    assert_eq!((counts.total, counts.mapped), (6, 4));
}

// ---------------------------------------------------------------------------
// (4) anti-fikcia karty WI 235: náhľad nad DB s neimportovanými tabuľkami
//     NEZAPÍŠE — bajty pred/po identické, žiadne -wal/-shm/-journal,
//     UPDATE zlyhá na SQLite READ_ONLY (rovnaké vzory ako WI 223/232/233)
// ---------------------------------------------------------------------------

#[test]
fn wi235_nahlad_s_neimportovanymi_tabulkami_nezapise_db_sa_nezmeni_pred_a_po() {
    let dir = tmp_dir("wi235-nowrite");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        conn.execute(
            "INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, CURRENCYID, ACCESSINFO) VALUES (10, 'účet', 1, ?1)",
            rusqlite::params![WI235_MARKER],
        )
        .expect("účet s ACCESSINFO");
        wi235_add_skipped_tables(&conn);
        conn.execute_batch(
            "INSERT INTO SETTING_V1 (key, value) VALUES ('vzhled', 'x');
             INSERT INTO USAGE_V1 (key, value) VALUES ('stat', 'y');
             INSERT INTO ACCESSINFO_V1 (username, password) VALUES ('u', 'p');",
        )
        .expect("riadky neimportovaných tabuliek");
        drop(conn);
    }
    let before = std::fs::read(&db).expect("bajty pred");
    let file = open(&db);
    let p = preview_mmb(&file, "wi235-4");
    drop(file);
    let after = std::fs::read(&db).expect("bajty po");
    assert_eq!(before, after, "náhľad MUSÍ nezmeniť zdroj (WI 235: žiadny zápis)");
    for suffix in ["-wal", "-shm", "-journal"] {
        assert!(
            !dir.join(format!("scaffold.mmb{suffix}")).exists(),
            "náhľad vytvoril vedľajší súbor {suffix}"
        );
    }
    let file = open(&db);
    // aj do neimportovaných tabuliek je zdroj READ_ONLY — náhľad v nich
    // iba COUNT(*), nikdy INSERT/UPDATE. Stĺpec podľa tabuľky, aby
    // schema-chyba nemaskovala READ_ONLY (zlyhanie jobu 21133: or_else
    // nahradil „readonly“ chybovou hláškou „no such column“).
    for (table, col) in [
        ("SETTING_V1", "value"),
        ("USAGE_V1", "value"),
        ("ACCESSINFO_V1", "password"),
    ] {
        let err = file
            .connection()
            .execute_batch(&format!("UPDATE {table} SET {col} = 'x'"))
            .expect_err("zápis do read-only zdroja MUSÍ zlyhať");
        assert!(
            err.to_string().to_lowercase().contains("readonly"),
            "chyba zápisu do {table} musí byť SQLite READ_ONLY: {err}"
        );
    }
    // náhľad počítal a plánoval, ale len v pamäti
    assert!(p.import_map_rows > 0, "náhľad vôbec nič nezmapoval");
    let after2 = std::fs::read(&db).expect("bajty po druhom náhľade");
    assert_eq!(before, after2, "druhý náhľad tiež nesmie zmeniť zdroj");
}

// ===========================================================================
// WI 237 — plány: `BILLSDEPOSITS_V1` → `fin_schedule` s REPEATS kódmi
// MENOVITO (doc 1019 §3.9/§4). Kódy 0–16 mapujem po menách; neznámy
// REPEATS MUSÍ byť hlásený menovito (`schedule_repeats_unknown`), nie
// ticho preskočený; `+100`/`+200` = režim automatického vykonania ⚠ →
// samostatné menovité varovanie `schedule_exec_mode_unverified`, nikdy
// „predvolene manual“; prasknuté ACCOUNTID/TOACCOUNTID/PAYEEID/CATEGID =
// menovitý `mmex_dangling_ref`, `-1` = nevyplnené (sentinel, nie id);
// neznáme STATUS skratky = `schedule_status_unknown`; kôš cez
// `DELETEDTIME` (D-09), nikdy hard delete.
//
// Opäť platí doslovne: každá DB tu je **testový scaffolding** postavený
// rusqlite — **NIE JE TO MMEX-OM VYGENEROVANÉ** (WI 216: 8 slotov
// manifestu prázdnych, nič nefalšované). ⚠ kódy REPEATS (doc §3.9
// „overiť každý kód“) sa na scaffoldingu merať nedajú — testy merajú, že
// náhľad mapuje MENOVITO podľa docu a neznámé hlási, nie že kódy sedia.
// ===========================================================================

/// Vloží plán do scaffoldovej `BILLSDEPOSITS_V1` (NIE MMEX-om generované).
#[allow(clippy::too_many_arguments)]
fn wi237_plan(
    conn: &Connection,
    id: i64,
    account: i64,
    to_acc: i64,
    payee: i64,
    cat: i64,
    repeats: Option<i64>,
    status: &str,
    amount: f64,
) {
    conn.execute(
        "INSERT INTO BILLSDEPOSITS_V1 (BDID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, CATEGID, TRANSDATE, NEXTOCCURRENCEDATE, NUMOCCURRENCES, REPEATS) VALUES (?1, ?2, ?3, ?4, 'Withdrawal', ?5, ?5, ?6, ?7, '2026-02-01', '2026-02-01', -1, ?8)",
        rusqlite::params![id, account, to_acc, payee, amount, status, cat, repeats],
    )
    .expect("plán");
}

fn wi237_mapped(p: &node::modules::finance_mmex_map::MmbPreview, id: i64) -> bool {
    p.map_records
        .iter()
        .any(|r| r.source_table == "BILLSDEPOSITS_V1" && r.source_id == id && r.target_table == "fin_schedule")
}

fn wi237_warn(p: &node::modules::finance_mmex_map::MmbPreview, code: &str, id: i64) -> bool {
    p.warnings
        .iter()
        .any(|w| w.contains(code) && w.contains(&format!("id={id}")))
}

// ---------------------------------------------------------------------------
// REPEATS 0–16 mapované MENOVITO (doc 1019 §3.9); náhľad hlási, že kódy
// sú ⚠ bez MMEX fixtúry (WI 216) — `schedule_repeats_unverified`
// ---------------------------------------------------------------------------

#[test]
fn repeats_kody_0_az_16_mapovane_menovito() {
    // doslovne menovité kódy z doc 1019 §3.9 (každý „⚠ overiť“)
    let named = [
        (0i64, "none"),
        (1, "weekly"),
        (2, "bi_weekly"),
        (3, "monthly"),
        (4, "every_2_months"),
        (5, "quarterly"),
        (6, "half_yearly"),
        (7, "yearly"),
        (8, "every_4_months"),
        (9, "every_4_weeks"),
        (10, "daily"),
        (11, "in_n_days"),
        (12, "in_n_months"),
        (13, "every_n_days"),
        (14, "every_n_months"),
        (15, "monthly_last_day"),
        (16, "monthly_last_workday"),
    ];
    for (code, name) in named {
        assert_eq!(
            schedule_repeat_name(code),
            Some(name),
            "REPEATS={code} MUSÍ byť mapovaný menovito (doc 1019 §3.9)"
        );
    }
    assert_eq!(schedule_repeat_name(17), None, "17 nie je v doc 1019 §3.9");
    assert_eq!(schedule_repeat_name(-1), None, "-1 nie je kód opakovania");
    assert_eq!(schedule_exec_mode_name(0), Some("exec_none"));
    assert_eq!(schedule_exec_mode_name(1), Some("exec_auto_confirm"));
    assert_eq!(schedule_exec_mode_name(2), Some("exec_auto_silent"));
    assert_eq!(schedule_exec_mode_name(3), None, "+300 nie je v docu");

    let dir = tmp_dir("wi237-named");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "bežný", 1);
        wi237_plan(&conn, 600, 10, -1, -1, -1, Some(3), "", 10.0);
        wi237_plan(&conn, 601, 10, -1, -1, -1, Some(7), "", 20.0);
        wi237_plan(&conn, 602, 10, -1, -1, -1, Some(10), "", 30.0);
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi237-1");
    for id in [600, 601, 602] {
        assert!(wi237_mapped(&p, id), "plán id={id} sa mapuje na fin_schedule (doc §4)");
    }
    for name in ["monthly", "yearly", "daily"] {
        assert!(
            p.schedule_repeats_named
                .iter()
                .any(|(k, n)| k == name && *n == 1),
            "náhľad nesúhrn REPEATS menovito — chýba {name}"
        );
    }
    assert!(
        p.warnings
            .iter()
            .any(|w| w.contains("schedule_repeats_unverified")),
        "kódy 0–16 sú doc §3.9 „⚠ overiť“ a bez MMEX fixtúry (WI 216) NEOVERENÉ — MUSÍ byť hlásené menovito"
    );
}

// ---------------------------------------------------------------------------
// anti-fikcia (karta WI 237): neznámy REPEATS MUSÍ byť HLÁSENÝ menovito,
// NIE ticho preskočený — a riadok sa nesmie ticho filtrovať
// ---------------------------------------------------------------------------

#[test]
fn neznamy_repeats_hlaseny_menovite_nie_ticho_preskoceny() {
    let dir = tmp_dir("wi237-unknown");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "bežný", 1);
        wi237_plan(&conn, 610, 10, -1, -1, -1, Some(17), "", 10.0); // mimo 0–16
        wi237_plan(&conn, 611, 10, -1, -1, -1, Some(-5), "", 10.0); // záporné
        wi237_plan(&conn, 612, 10, -1, -1, -1, None, "", 10.0); // NULL
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi237-2");
    for id in [610, 611, 612] {
        assert!(
            wi237_warn(&p, "schedule_repeats_unknown", id),
            "neznámy REPEATS id={id} MUSÍ byť menovitý schedule_repeats_unknown (karta WI 237), nie tichá domnienka"
        );
        assert!(
            wi237_mapped(&p, id),
            "riadok s neznámym REPEATS id={id} sa NESMIE ticho filtrovať — mapuje sa ďalej"
        );
    }
    let named = p
        .schedule_repeats_named
        .iter()
        .map(|(k, _)| k.as_str())
        .collect::<Vec<_>>();
    assert!(
        named.contains(&"unknown:17") && named.contains(&"unknown:-5") && named.contains(&"unknown:null"),
        "zhrnutie nesmie neznámy kód premenovať na známy: {named:?}"
    );
}

// ---------------------------------------------------------------------------
// +100 / +200 = režim automatického vykonania (doc §3.9 ⚠) → samostatné
// menovité varovanie `schedule_exec_mode_unverified`, NIE „predvolene manual“
// ---------------------------------------------------------------------------

#[test]
fn repeats_plus100_plus200_exec_mode_neoverene_menovite() {
    let dir = tmp_dir("wi237-exec");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "bežný", 1);
        wi237_plan(&conn, 620, 10, -1, -1, -1, Some(103), "", 10.0); // mesačne + auto s potvrdením
        wi237_plan(&conn, 621, 10, -1, -1, -1, Some(203), "", 10.0); // mesačne + auto potichu
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi237-3");
    for id in [620, 621] {
        assert!(
            wi237_warn(&p, "schedule_exec_mode_unverified", id),
            "+100/+200 MUSÍ byť samostatné menovité varovanie schedule_exec_mode_unverified (karta WI 237)"
        );
        assert!(wi237_mapped(&p, id), "plán id={id} sa mapuje (varovanie nefiltruje)");
    }
    let exec_warns: Vec<&String> = p
        .warnings
        .iter()
        .filter(|w| w.contains("schedule_exec_mode_unverified"))
        .collect();
    assert_eq!(exec_warns.len(), 2, "každý režim hlási sám za seba");
    assert!(
        exec_warns.iter().all(|w| w.contains("NEOVERENÝ")),
        "režim je ⚠ bez MMEX fixtúry (WI 216) — varovanie to MUSÍ povedať"
    );
    assert!(
        !exec_warns.iter().any(|w| w.contains("predvolen") && w.contains("manual")),
        "náhľad NESMÍ dosadiť „predvolene manual“ (karta WI 237)"
    );
    assert!(
        p.schedule_repeats_named
            .iter()
            .any(|(k, n)| k == "exec_auto_confirm" && *n == 1)
            && p.schedule_repeats_named
                .iter()
                .any(|(k, n)| k == "exec_auto_silent" && *n == 1),
        "režimy idú do zhrnutia menovito: {:?}",
        p.schedule_repeats_named
    );
}

// ---------------------------------------------------------------------------
// prasknuté ACCOUNTID/TOACCOUNTID/PAYEEID/CATEGID = menovitý
// mmex_dangling_ref; -1 = nevyplnené (sentinel), NIE id (doc §3, karta)
// ---------------------------------------------------------------------------

#[test]
fn plan_prasknute_refy_menovite_a_minus1_nevyplnene() {
    let dir = tmp_dir("wi237-dangling");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "bežný", 1);
        conn.execute(
            "INSERT INTO PAYEE_V1 (PAYEEID, PAYEENAME, ACTIVE) VALUES (30, 'dodávateľ', 1)",
            [],
        )
        .expect("príjemca");
        conn.execute(
            "INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE, PARENTID) VALUES (20, 'Jedlo', 1, -1)",
            [],
        )
        .expect("kategória");
        wi237_plan(&conn, 630, 999, 998, 997, 996, Some(3), "", 10.0); // všetky väzby väzia
        wi237_plan(&conn, 631, 10, -1, -1, -1, Some(3), "", 10.0); // -1 = nevyplnené, OK
        wi237_plan(&conn, 632, -1, -1, 30, 20, Some(3), "", 10.0); // plán bez účtu = chyba
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi237-4");
    let dangling: Vec<&node::modules::finance_mmex_map::MapRowError> = p
        .errors
        .iter()
        .filter(|e| e.code == "mmex_dangling_ref" && e.source_table == "BILLSDEPOSITS_V1")
        .collect();
    for col in ["ACCOUNTID=999", "TOACCOUNTID=998", "PAYEEID=997", "CATEGID=996"] {
        assert!(
            dangling
                .iter()
                .any(|e| e.source_id == 630 && e.detail.contains(col)),
            "prasknutá väzba {col} MUSÍ byť menovitý mmex_dangling_ref (D-64), nie tichá filtrácia"
        );
    }
    assert!(
        !wi237_mapped(&p, 630),
        "riadok s väzbami, ktoré väzia, sa nemapuje — ale je HLÁSENÝ menovito"
    );
    let err_631: Vec<&node::modules::finance_mmex_map::MapRowError> = p
        .errors
        .iter()
        .filter(|e| e.source_table == "BILLSDEPOSITS_V1" && e.source_id == 631)
        .collect();
    assert!(
        err_631.is_empty() && wi237_mapped(&p, 631),
        "-1 je NEVYPLNENÉ (doc §3), nie id — plán 631 nesmie dostať dangling (karta WI 237)"
    );
    assert!(
        dangling
            .iter()
            .any(|e| e.source_id == 632 && e.detail.contains("nevyplnené")),
        "ACCOUNTID=-1 = plán bez účtu: menovitá chyba s vysvetlením sentinelu, nie ticho"
    );
}

// ---------------------------------------------------------------------------
// neznáme STATUS skratky = `schedule_status_unknown` (doc §3.2/§3.9 ⚠)
// ---------------------------------------------------------------------------

#[test]
fn plan_status_neznamy_hlaseny_menovite() {
    let dir = tmp_dir("wi237-status");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "bežný", 1);
        wi237_plan(&conn, 640, 10, -1, -1, -1, Some(3), "X", 10.0);
        wi237_plan(&conn, 641, 10, -1, -1, -1, Some(3), "R", 10.0);
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi237-5");
    assert!(
        wi237_warn(&p, "schedule_status_unknown", 640),
        "STATUS 'X' MUSÍ byť menovitý schedule_status_unknown (karta WI 237)"
    );
    assert!(
        !p.warnings
            .iter()
            .any(|w| w.contains("schedule_status_unknown") && w.contains("id=641")),
        "STATUS 'R' je platná skratka (doc §3.2) — žiadne varovanie pre 641"
    );
    assert!(
        wi237_mapped(&p, 640) && wi237_mapped(&p, 641),
        "varovanie o STATUS nefiltruje riadky"
    );
}

// ---------------------------------------------------------------------------
// kôš cez DELETEDTIME (D-09): riadok sa mapuje so značkou koša a počíta
// samostatne — nikdy hard delete
// ---------------------------------------------------------------------------

#[test]
fn plan_kos_deletedtime_mapuje_sa_nikdy_hard_delete() {
    let dir = tmp_dir("wi237-trash");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "bežný", 1);
        // doc §3.9 stĺpec neuvádza → schema-tolerantne: pridáme, čo zdroj má
        conn.execute_batch("ALTER TABLE BILLSDEPOSITS_V1 ADD COLUMN DELETEDTIME TEXT;")
            .expect("DELETEDTIME stĺpec");
        conn.execute(
            "INSERT INTO BILLSDEPOSITS_V1 (BDID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, CATEGID, TRANSDATE, NEXTOCCURRENCEDATE, NUMOCCURRENCES, REPEATS, DELETEDTIME) VALUES (650, 10, -1, -1, 'Withdrawal', 10.0, 10.0, '', -1, '2026-02-01', '2026-02-01', -1, 3, '2026-01-05 10:00:00')",
            [],
        )
        .expect("plán v koši");
        wi237_plan(&conn, 651, 10, -1, -1, -1, Some(3), "", 10.0);
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi237-6");
    let counts = p
        .counts
        .iter()
        .find(|c| c.source_table == "BILLSDEPOSITS_V1")
        .expect("počty BILLSDEPOSITS");
    assert_eq!(counts.trash, 1, "DELETEDTIME sa počíta ako kôš samostatne (D-36)");
    assert!(
        wi237_mapped(&p, 650) && wi237_mapped(&p, 651),
        "riadok v koši sa MAPUJE so značkou koša — nikdy hard delete (D-36)"
    );
}

// ---------------------------------------------------------------------------
// peniaze plánu: mierka VŽDY zo zdroja (SCALE účtu), nikdy tiché `2`
// (WI 222); JPY SCALE=1 → 0 miest; nenulová strata ide do reportu
// ---------------------------------------------------------------------------

#[test]
fn plan_miera_zuctu_zdroja_nikdy_tiche_2() {
    let dir = tmp_dir("wi237-scale");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_currency(&conn, 2, "JPY", 1);
        add_account(&conn, 10, "eurový", 1);
        add_account(&conn, 11, "jenový", 2);
        conn.execute(
            "INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, CURRENCYID) VALUES (12, 'bez meny', 'Checking', 'Open', 999)",
            [],
        )
        .expect("účet s neexistujúcou menou");
        wi237_plan(&conn, 660, 11, -1, -1, -1, Some(3), "", 1000.0); // JPY: presne, 0 miest
        wi237_plan(&conn, 661, 12, -1, -1, -1, Some(3), "", 5.0); // mena neexistuje
        wi237_plan(&conn, 662, 10, -1, -1, -1, Some(3), "", 10.125); // EUR: zaokrúhlenie
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi237-7");
    assert!(wi237_mapped(&p, 660), "JPY plán (SCALE 1 zo zdroja) sa mapuje bez zaokrúhlenia");
    assert!(
        !p.roundings.iter().any(|r| r.source_id == 660),
        "1000 JPY je presná nula desatinných miest — žiadne zaokrúhlenie"
    );
    assert!(
        p.errors
            .iter()
            .any(|e| e.code == "mmex_currency_missing"
                && e.source_table == "BILLSDEPOSITS_V1"
                && e.source_id == 661),
        "účet bez meny MUSÍ byť menovitý mmex_currency_missing — tichá mierka 2 je zakázaná (WI 222)"
    );
    let r = p
        .roundings
        .iter()
        .find(|n| n.source_table == "BILLSDEPOSITS_V1" && n.source_id == 662 && n.column == "TRANSAMOUNT")
        .expect("10.125 EUR MUSÍ byť v reporte zaokrúhlení (každá nenulová strata)");
    assert_eq!(r.minor_units, 1013, "miera zo zdroja (EUR SCALE 100), half away from zero");
    assert_eq!(r.delta_e6, 500_000, "strata 0.5 minor units = 500000 v 1e-6");
}

// ---------------------------------------------------------------------------
// anti-fikcia (karta WI 237): náhľad s plánmi NEZAPÍŠE — bajty zdroja
// pred/po identické, žiadne -wal/-shm/-journal, UPDATE BILLSDEPOSITS_V1
// zlyhá na SQLite READ_ONLY (rovnaká stráž ako WI 223/232/233/235)
// ---------------------------------------------------------------------------

#[test]
fn nahlad_s_planmi_nezapise_db_sa_nezmeni_pred_a_po() {
    let dir = tmp_dir("wi237-nowrite");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "bežný", 1);
        conn.execute(
            "INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE, PARENTID) VALUES (20, 'Jedlo', 1, -1)",
            [],
        )
        .expect("kategória");
        wi237_plan(&conn, 670, 10, -1, -1, 20, Some(3), "", 10.125);
        wi237_plan(&conn, 671, 10, -1, -1, -1, Some(103), "", 20.0);
        conn.execute(
            "INSERT INTO BUDGETSPLITTRANSACTIONS_V1 (SPLITTRANSID, TRANSID, CATEGID, SPLITTRANSAMOUNT) VALUES (700, 670, 20, 4.0)",
            [],
        )
        .expect("split plánu");
        drop(conn);
    }
    let before = std::fs::read(&db).expect("bajty pred");
    let file = open(&db);
    let p = preview_mmb(&file, "wi237-8");
    drop(file);
    let after = std::fs::read(&db).expect("bajty po");
    assert_eq!(before, after, "náhľad MUSÍ nezmeniť zdroj (WI 237: žiadny zápis)");
    for suffix in ["-wal", "-shm", "-journal"] {
        assert!(
            !dir.join(format!("scaffold.mmb{suffix}")).exists(),
            "náhľad vytvoril vedľajší súbor {suffix}"
        );
    }
    let file = open(&db);
    let err = file
        .connection()
        .execute_batch("UPDATE BILLSDEPOSITS_V1 SET TRANSAMOUNT = 0")
        .expect_err("zápis do read-only zdroja MUSÍ zlyhať");
    assert!(
        err.to_string().to_lowercase().contains("readonly"),
        "chyba zápisu musí byť SQLite READ_ONLY: {err}"
    );
    assert!(p.import_map_rows > 0, "náhľad vôbec nič nezmapoval");
    let after2 = std::fs::read(&db).expect("bajty po druhom náhľade");
    assert_eq!(before, after2, "druhý náhľad tiež nesmie zmeniť zdroj");
}

// ===========================================================================
// WI 239 (F19 náhľad): REPORT_V1 + ATTACHMENT_V1 + cudzie regexy —
// hlásené menovito BEZ OBSAHU.
//
// **NIE JE TO MMEX-OM VYGENEROVANÉ.** Aj tieto testy bežia na SQLite
// scaffoldingu, ktorý postavil test sám (rusqlite) — NIE MMEX fixtura.
// WI 216: všetkých 8 slotov manifestu je stále prázdnych, nič tu
// nefalšujeme. Pravidlá karty: (a) POČTY REPORT_V1/ATTACHMENT_V1 +
// menovité varovania `report_content_never_executed`,
// `attachment_zip_missing`, `attachment_reftype_unverified`;
// (b) `PAYEE_V1.PATTERN` a `CUSTOMFIELD_V1.PROPERTIES` — prítomnosť len
// `IS NOT NULL`, hlásená menovito `foreign_regex_requires_decision`
// s POČTOM; regex sa NIKDY nekompiluje (žiadny Regex::new/RegexSet —
// licencia-gate blokátor); (c) žiadny Store/INSERT — náhľad je SELECT.
// Clean-room D-104: kód MMEX som nečítal; schéma zo doc 1019 §3.
// ===========================================================================

const WI239_MARKER: &str = "WI239-MARKER-cudzi-obsah-z-scaffoldu-9be2a7";
const WI239_MARKER_SUBORY: &str = "WI239-MARKER-subor-z-prilohy-5c8d10";

fn wi239_report(p: &node::modules::finance_mmex_map::MmbPreview) -> String {
    // celý report: štruktúra + varovania — marker nesmie byť NIKDE v nich
    format!("{p:?}\n{}", p.warnings.join("\n"))
}

fn wi239_has_warning(p: &node::modules::finance_mmex_map::MmbPreview, code: &str) -> bool {
    p.warnings.iter().any(|w| w.contains(code))
}

fn wi239_ne_count(p: &node::modules::finance_mmex_map::MmbPreview, key: &str) -> Option<usize> {
    p.never_executed_counts
        .iter()
        .find(|(t, _)| *t == key)
        .map(|(_, n)| *n)
}

/// Náhľad nad cudzím obsahom NEZAPÍŠE — rovnaká stráž ako WI 223/232/233/235/237,
/// teraz nad REPORT_V1/ATTACHMENT_V1/PAYEE_V1.PATTERN/CUSTOMFIELD_V1.PROPERTIES.
#[test]
fn wi239_nahlad_s_reportami_a_prilohami_nezapise_db_sa_nezmeni_pred_a_po() {
    let dir = tmp_dir("wi239-nowrite");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "účt", 1);
        add_txn(&conn, 100, 10, 5.0, "2026-01-05", None);
        conn.execute(
            "INSERT INTO REPORT_V1 (REPORTID, REPORTNAME, GROUPNAME, ACTIVE, SQLCONTENT, LUACONTENT, TEMPLATECONTENT, DESCRIPTION) VALUES (1, 'report', 'g', 1, ?1, ?1, ?1, 'd')",
            rusqlite::params![WI239_MARKER],
        )
        .expect("REPORT_V1");
        conn.execute(
            "INSERT INTO ATTACHMENT_V1 (ATTACHMENTID, REFTYPE, REFID, DESCRIPTION, FILENAME) VALUES (1, 'Transaction', 100, 'd', ?1)",
            rusqlite::params![WI239_MARKER_SUBORY],
        )
        .expect("ATTACHMENT_V1");
        conn.execute(
            "INSERT INTO PAYEE_V1 (PAYEEID, PAYEENAME, PATTERN) VALUES (1, 'p', ?1)",
            rusqlite::params![WI239_MARKER],
        )
        .expect("PAYEE_V1");
        conn.execute(
            "INSERT INTO CUSTOMFIELD_V1 (FIELDID, REFTYPE, DESCRIPTION, TYPE, PROPERTIES) VALUES (1, 'Transaction', 'f', 'String', ?1)",
            rusqlite::params![WI239_MARKER],
        )
        .expect("CUSTOMFIELD_V1");
        drop(conn);
    }
    let before = std::fs::read(&db).expect("bajty pred");
    let file = open(&db);
    let p = preview_mmb(&file, "wi239-1");
    drop(file);
    let after = std::fs::read(&db).expect("bajty po");
    assert_eq!(before, after, "náhľad MUSÍ nezmeniť zdroj (WI 239: žiadny zápis)");
    for suffix in ["-wal", "-shm", "-journal"] {
        assert!(
            !dir.join(format!("scaffold.mmb{suffix}")).exists(),
            "náhľad vytvoril vedľajší súbor {suffix}"
        );
    }
    let file = open(&db);
    // všetky štyri cudzie tabuľky sú pre náhľad READ_ONLY
    for table in ["REPORT_V1", "ATTACHMENT_V1", "PAYEE_V1", "CUSTOMFIELD_V1"] {
        let err = file
            .connection()
            .execute_batch(&format!("UPDATE {table} SET ROWID = ROWID"))
            .expect_err(&format!("zápis do {table} MUSÍ zlyhať"));
        assert!(
            err.to_string().to_lowercase().contains("readonly"),
            "chyba zápisu do {table} musí byť SQLite READ_ONLY: {err}"
        );
    }
    assert!(p.import_map_rows > 0, "náhľad vôbec nič nezmapoval");
    let after2 = std::fs::read(&db).expect("bajty po druhom náhľade");
    assert_eq!(before, after2, "druhý náhľad tiež nesmie zmeniť zdroj");
}

// ---------------------------------------------------------------------------
// (1) JADRO KARTY — marker vlož do REPORT_V1.SQLCONTENT, REPORT_V1.LUACONTENT,
//     PAYEE_V1.PATTERN a CUSTOMFIELD.PROPERTIES a assertuj
//     !report.contains(MARKER) nad CELYM reportom — ani dĺžka, ani hash,
//     ani skrátený úryvok sa NESMIE objaviť; hlásené sú iba POČTY a
//     menovité kódy.
// ---------------------------------------------------------------------------

#[test]
fn wi239_marker_z_sqlcontent_luacontent_pattern_properties_nieje_v_reporte() {
    let dir = tmp_dir("wi239-marker");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        // REPORT_V1 — 2 riadky; marker je v SQLCONTENT, LUACONTENT aj
        // TEMPLATECONTENT (NIE v REPORTNAME — to archív prenáša menovito)
        conn.execute(
            "INSERT INTO REPORT_V1 (REPORTID, REPORTNAME, GROUPNAME, ACTIVE, SQLCONTENT, LUACONTENT, TEMPLATECONTENT, DESCRIPTION) VALUES (1, 'MesaOCnY prehľad', 'g', 1, ?1, ?1, ?1, 'd')",
            rusqlite::params![WI239_MARKER],
        )
        .expect("REPORT_V1 1");
        conn.execute(
            "INSERT INTO REPORT_V1 (REPORTID, REPORTNAME, GROUPNAME, ACTIVE, SQLCONTENT, LUACONTENT, TEMPLATECONTENT, DESCRIPTION) VALUES (2, 'Druhy', 'g', 0, ?1, 'lua', 'tpl', 'd')",
            rusqlite::params![WI239_MARKER],
        )
        .expect("REPORT_V1 2");
        // ATTACHMENT_V1 — 3 odkazy; marker v FILENAME (súbory prídu až z ZIP)
        for id in 1..=3 {
            conn.execute(
                "INSERT INTO ATTACHMENT_V1 (ATTACHMENTID, REFTYPE, REFID, DESCRIPTION, FILENAME) VALUES (?1, 'Transaction', 100, 'popis', ?2)",
                rusqlite::params![id, format!("{WI239_MARKER_SUBORY}-{id}.pdf")],
            )
            .expect("ATTACHMENT_V1");
        }
        // PAYEE_V1.PATTERN — 2 riadky s hodnotou, 1 bez (NULL sa nepočíta)
        conn.execute(
            "INSERT INTO PAYEE_V1 (PAYEEID, PAYEENAME, PATTERN) VALUES (1, 'p1', ?1)",
            rusqlite::params![WI239_MARKER],
        )
        .expect("PAYEE 1");
        conn.execute(
            "INSERT INTO PAYEE_V1 (PAYEEID, PAYEENAME, PATTERN) VALUES (2, 'p2', ?1)",
            rusqlite::params![format!("vzor {WI239_MARKER}")],
        )
        .expect("PAYEE 2");
        conn.execute(
            "INSERT INTO PAYEE_V1 (PAYEEID, PAYEENAME, PATTERN) VALUES (3, 'p3', NULL)",
            [],
        )
        .expect("PAYEE 3 bez PATTERN");
        // CUSTOMFIELD_V1.PROPERTIES — 2 riadky s JSON obsahujúcim kľúč regex
        conn.execute(
            "INSERT INTO CUSTOMFIELD_V1 (FIELDID, REFTYPE, DESCRIPTION, TYPE, PROPERTIES) VALUES (1, 'Transaction', 'f1', 'String', ?1)",
            rusqlite::params![format!("{{\"regex\":\"{WI239_MARKER}\",\"tooltip\":\"x\"}}")],
        )
        .expect("CUSTOMFIELD 1");
        conn.execute(
            "INSERT INTO CUSTOMFIELD_V1 (FIELDID, REFTYPE, DESCRIPTION, TYPE, PROPERTIES) VALUES (2, 'Payee', 'f2', 'String', ?1)",
            rusqlite::params![format!("{{\"regex\":\"^{WI239_MARKER}$\"}}")],
        )
        .expect("CUSTOMFIELD 2");
        conn.execute(
            "INSERT INTO CUSTOMFIELD_V1 (FIELDID, REFTYPE, DESCRIPTION, TYPE, PROPERTIES) VALUES (3, 'Asset', 'f3', 'String', NULL)",
            [],
        )
        .expect("CUSTOMFIELD 3 bez PROPERTIES");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi239-2");

    // (a) prítomnosť hlásená POČTOM, nie ticho preskočená
    assert_eq!(wi239_ne_count(&p, "REPORT_V1"), Some(2), "REPORT_V1 počítaný COUNT(*)");
    assert_eq!(wi239_ne_count(&p, "ATTACHMENT_V1"), Some(3), "ATTACHMENT_V1 počítaný COUNT(*)");
    assert_eq!(
        wi239_ne_count(&p, "PAYEE_V1.PATTERN"),
        Some(2),
        "PATTERN: počítané IS NOT NULL — NULL riadok sa nepočíta (karta doslovne)"
    );
    assert_eq!(
        wi239_ne_count(&p, "CUSTOMFIELD_V1.PROPERTIES"),
        Some(2),
        "PROPERTIES: počítané IS NOT NULL — NULL riadok sa nepočíta"
    );

    // (b) menovité varovania podľa karty
    assert!(
        wi239_has_warning(&p, "report_content_never_executed"),
        "karta vyžaduje menovité varovanie report_content_never_executed"
    );
    assert!(
        wi239_has_warning(&p, "attachment_zip_missing"),
        "karta vyžaduje menovité varovanie attachment_zip_missing"
    );
    assert!(
        wi239_has_warning(&p, "attachment_reftype_unverified"),
        "karta vyžaduje menovité varovanie attachment_reftype_unverified"
    );
    assert!(
        p.warnings
            .iter()
            .any(|w| w.contains("foreign_regex_requires_decision: PAYEE_V1.PATTERN")),
        "karta vyžaduje foreign_regex_requires_decision pre PAYEE_V1.PATTERN s počtom"
    );
    assert!(
        p.warnings
            .iter()
            .any(|w| w.contains("foreign_regex_requires_decision: CUSTOMFIELD_V1.PROPERTIES")),
        "karta vyžaduje foreign_regex_requires_decision pre CUSTOMFIELD_V1.PROPERTIES s počtom"
    );

    // (c) PRESNÝ ZÁPOR nad CELYM reportom: marker z SQLCONTENT/LUACONTENT/
    //     PATTERN/PROPERTIES (ani FILENAME príloh) sa v reporte NIEJE —
    //     ani skrátený, ani hash, ani dĺžka.
    let report = wi239_report(&p);
    assert!(
        !report.contains(WI239_MARKER),
        "JADRO WI 239: obsah z REPORT_V1.SQLCONTENT/LUACONTENT, PAYEE_V1.PATTERN a CUSTOMFIELD_V1.PROPERTIES sa NESMIE objaviť v reporte"
    );
    assert!(
        !report.contains(WI239_MARKER_SUBORY),
        "ani FILENAME z ATTACHMENT_V1 sa nesmie objaviť v reporte — hlásené sú iba počty a menovité kódy"
    );
}

// ---------------------------------------------------------------------------
// (2) anti-fikcia: prítomnosť REPORT_V1/ATTACHMENT_V1 je HLÁSENÁ POČTOM,
//     nie ticho preskočená — aj prázdne tabuľky majú položku s nulou
// ---------------------------------------------------------------------------

#[test]
fn wi239_pritomnost_report_v1_a_attachment_v1_hlasena_poctom_nie_ticho() {
    let dir = tmp_dir("wi239-counts");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "účt", 1);
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi239-3");
    // prázdne tabuľky: položka s 0 existuje — prítomnosť sa netají
    assert_eq!(wi239_ne_count(&p, "REPORT_V1"), Some(0));
    assert_eq!(wi239_ne_count(&p, "ATTACHMENT_V1"), Some(0));
    assert_eq!(wi239_ne_count(&p, "PAYEE_V1.PATTERN"), Some(0));
    assert_eq!(wi239_ne_count(&p, "CUSTOMFIELD_V1.PROPERTIES"), Some(0));
    // TableCount (mapovací rez) sedí s počtom z COUNT(*) — dva zdroje,
    // jedna pravda; tiché preskočenie by dalo rozdiel
    let tc = |t: &str| p.counts.iter().find(|c| c.source_table == t).map(|c| c.total);
    assert_eq!(tc("REPORT_V1"), Some(0));
    assert_eq!(tc("ATTACHMENT_V1"), Some(0));
    drop(file);

    // a s dátami: počty sedia navzájom aj s TableCount
    let db2 = dir.join("scaffold2.mmb");
    std::fs::rename(&db, &db2).expect("premenovať");
    {
        let conn = Connection::open(&db2).expect("scaffolding");
        for id in 1..=4 {
            conn.execute(
                "INSERT INTO REPORT_V1 (REPORTID, REPORTNAME, ACTIVE, SQLCONTENT, LUACONTENT) VALUES (?1, ?2, 1, 'SELECT 1', '')",
                rusqlite::params![id, format!("r{id}")],
            )
            .expect("REPORT_V1");
        }
        for id in 1..=2 {
            conn.execute(
                "INSERT INTO ATTACHMENT_V1 (ATTACHMENTID, REFTYPE, REFID, FILENAME) VALUES (?1, 'Payee', 7, ?2)",
                rusqlite::params![id, format!("subor{id}.zip")],
            )
            .expect("ATTACHMENT_V1");
        }
        drop(conn);
    }
    let file = open(&db2);
    let p = preview_mmb(&file, "wi239-4");
    assert_eq!(wi239_ne_count(&p, "REPORT_V1"), Some(4));
    assert_eq!(wi239_ne_count(&p, "ATTACHMENT_V1"), Some(2));
    let tc = |t: &str| p.counts.iter().find(|c| c.source_table == t).map(|c| c.total);
    assert_eq!(tc("REPORT_V1"), Some(4), "COUNT(*) a TableCount musia sedieť");
    assert_eq!(tc("ATTACHMENT_V1"), Some(2), "COUNT(*) a TableCount musia sedieť");
    assert!(wi239_has_warning(&p, "report_content_never_executed"));
    assert!(wi239_has_warning(&p, "attachment_zip_missing"));
    assert!(wi239_has_warning(&p, "attachment_reftype_unverified"));
}

// ---------------------------------------------------------------------------
// (3) dôkaz, že sa NEKOMPILUJE: neplatný cudzí regex + škodlivý SQL/Lua
//     obsah — náhľad prežije (žiadny Regex::new nad ním), DB sa nezmení
//     (obsah sa NIKDY nespustil) a hlásené sú iba počty
// ---------------------------------------------------------------------------

#[test]
fn wi239_neplatny_cudzi_regex_a_skodlivy_sql_sa_nevyhodnotia_nahlad_prezije() {
    let dir = tmp_dir("wi239-nocompile");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "účt", 1);
        add_txn(&conn, 100, 10, 7.5, "2026-02-01", None);
        // neplatné regexy: keby ich náhľad kompiloval (Regex::new/RegexSet),
        // test zlyhá panikou alebo chybovou hláškou — tu musia prežiť ako dáta
        conn.execute(
            "INSERT INTO PAYEE_V1 (PAYEEID, PAYEENAME, PATTERN) VALUES (1, 'p1', '[unclosed(((')",
            [],
        )
        .expect("PAYEE neplatny regex");
        conn.execute(
            "INSERT INTO CUSTOMFIELD_V1 (FIELDID, REFTYPE, DESCRIPTION, TYPE, PROPERTIES) VALUES (1, 'Transaction', 'f', 'String', '{\"regex\":\"*[invalid((\"}')",
            [],
        )
        .expect("CUSTOMFIELD neplatny regex");
        // škodlivý reportový obsah: keby sa SQLCONTENT spustil, ACCOUNTLIST_V1
        // by zmizla a bajty DB sa zmenia — nesmú
        conn.execute(
            "INSERT INTO REPORT_V1 (REPORTID, REPORTNAME, ACTIVE, SQLCONTENT, LUACONTENT, TEMPLATECONTENT) VALUES (1, 'smrtiaci', 1, 'DROP TABLE ACCOUNTLIST_V1; SELECT syntax((', '~~~nie je lua~~~', 'tpl')",
            [],
        )
        .expect("REPORT_V1 skodlivy");
        drop(conn);
    }
    let before = std::fs::read(&db).expect("bajty pred");
    let file = open(&db);
    let p = preview_mmb(&file, "wi239-5"); // NESMIE zlyhať: nič sa nekompiluje
    drop(file);
    let after = std::fs::read(&db).expect("bajty po");
    assert_eq!(
        before, after,
        "SQLCONTENT/LUACONTENT sa NIKDY nespúšťajú (doc 1019 §3.17) — DB sa nesmie zmeniť"
    );
    assert_eq!(wi239_ne_count(&p, "REPORT_V1"), Some(1));
    assert_eq!(wi239_ne_count(&p, "PAYEE_V1.PATTERN"), Some(1));
    assert_eq!(wi239_ne_count(&p, "CUSTOMFIELD_V1.PROPERTIES"), Some(1));
    assert!(wi239_has_warning(&p, "foreign_regex_requires_decision"));
    // neplatné vzory sa do reportu nedostali ani ako kópie
    let report = wi239_report(&p);
    assert!(!report.contains("[unclosed((("), "neplatný PATTERN sa nesmie objaviť v reporte");
    assert!(
        !report.contains("*[invalid(("),
        "neplatný regex z PROPERTIES sa nesmie objaviť v reporte"
    );
    assert!(
        !report.contains("DROP TABLE"),
        "SQLCONTENT sa nesmie objaviť v reporte (ani ako úryvok)"
    );
}

// ---------------------------------------------------------------------------
// WI 241 — legacy `SUBCATEGORY_V1` → strom kategórií MENOVITO
// (doc 1019 §2/§3.5/§4; karta WI 241)
//
// **NIE JE TO MMEX-OM VYGENEROVANÉ.** Aj tieto `.mmb` sú SQLite scaffoldingy,
// ktoré postavil test sám cez rusqlite — NIE MMEX fixtúra, NIE pravda pre
// testy zhody (WI 216: 8 slotov manifestu `tests/fixtures/mmex/` sú stále
// prázdne, nič tu nie je falšované). ⚠ otázka doc 1019 §2 „od ktorej verzie“
// sa na scaffoldingu merať nedá — testy merajú HLÁSENIE a tvar stromu.
//
// Karta WI 241 (doslovne): (a) prítomnosť SUBCATEGORY_V1 hlásená menovito
// `category_model_legacy_subcategory_v1` s POČTOM riadkov; (b) zlúčenie do
// JEDNÉHO stromu (`SUBCATEGORY_V1.CATEGID` → rodič v `CATEGORY_V1`),
// prasknutý rodič = menovitý `mmex_dangling_ref`, NIE tichá filtrácia;
// (c) OBOJE naraz = menovitý `category_model_ambiguous` (zdieľaný kód s
// WI 233), nikdy tichý výber modelu; (d) kôš cez DELETEDTIME, nikdy hard
// delete (D-09). Strom PLOCHO (id → parent_id v Ruste), bez rekurzívneho
// CTE a bez OFFSET.
// ---------------------------------------------------------------------------

/// Starý model (MMEX 1.4–1.7): `CATEGORY_V1` BEZ stĺpca `PARENTID`
/// (scaffolding ho má z nového modelu — tu ho odoberieme, aby zdroj
/// odpovedal tvaru opísanému v doc 1019 §2) + `SUBCATEGORY_V1` s `CATEGID`.
fn wi241_legacyize(conn: &Connection) {
    conn.execute_batch("ALTER TABLE CATEGORY_V1 DROP COLUMN PARENTID;")
        .expect("starý model: CATEGORY_V1 bez PARENTID");
}

fn wi241_sub_table(conn: &Connection) {
    conn.execute_batch(
        "CREATE TABLE SUBCATEGORY_V1 (SUBCATID INTEGER PRIMARY KEY, SUBCATEGNAME TEXT, CATEGID INTEGER);",
    )
    .expect("SUBCATEGORY_V1 (doc 1019 §2)");
}

fn wi241_warn<'a>(
    p: &'a node::modules::finance_mmex_map::MmbPreview,
    code: &str,
) -> Option<&'a String> {
    p.warnings.iter().find(|w| w.contains(code))
}

fn wi241_node<'a>(
    p: &'a node::modules::finance_mmex_map::MmbPreview,
    table: &str,
    id: i64,
) -> Option<&'a node::modules::finance_mmex_map::CategoryNode> {
    p.category_tree
        .iter()
        .find(|n| n.source_table == table && n.source_id == id)
}

/// (a) prítomnosť SUBCATEGORY_V1 je HLÁSENÁ menovito a s POČTOM riadkov,
/// NIE ticho preskočená (karta WI 241, doslovne).
#[test]
fn wi241_subcategory_v1_pritomnost_hlasena_menovito_poctom() {
    let dir = tmp_dir("wi241-presence");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        wi241_legacyize(&conn);
        wi241_sub_table(&conn);
        conn.execute_batch(
            "INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE) VALUES (20, 'Jedlo', 1), (21, 'Doprava', 1);
             INSERT INTO SUBCATEGORY_V1 (SUBCATID, SUBCATEGNAME, CATEGID) VALUES (40, 'Diet', 20), (41, 'Restaurace', 20), (42, 'Autobus', 21);",
        )
        .expect("legacy dáta");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi241-1");
    // menovitá hláška s POČTOM riadkov (3 podkategórie)
    let w = wi241_warn(&p, "category_model_legacy_subcategory_v1")
        .expect("prítomnosť SUBCATEGORY_V1 MUSÍ byť hlásená menovito (karta WI 241)");
    assert!(w.contains("3"), "hláška musí niesť POČET riadkov SUBCATEGORY_V1: {w}");
    // počet sedí s TableCount — dva zdroje, jedna pravda
    let tc = p
        .counts
        .iter()
        .find(|c| c.source_table == "SUBCATEGORY_V1")
        .expect("TableCount SUBCATEGORY_V1");
    assert_eq!((tc.total, tc.mapped), (3, 3));
    // rozpoznaný tvar modelu menovito
    assert_eq!(p.category_model, "legacy_subcategory_v1");
    // žiadny konflikt: PARENTID v zdroji nie je
    assert!(
        wi241_warn(&p, "category_model_ambiguous").is_none(),
        "legacy bez PARENTID nie je konflikt"
    );
}

/// (b) strom z legacy modelu: korene majú `parent_id = -1` (doc 1019 §3),
/// podkategórie visia pod rodičom z `CATEGORY_V1` v hĺbke 1.
#[test]
fn wi241_strom_legacy_korene_minus1_a_hlbka() {
    let dir = tmp_dir("wi241-tree");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        wi241_legacyize(&conn);
        wi241_sub_table(&conn);
        conn.execute_batch(
            "INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE) VALUES (20, 'Jedlo', 1), (21, 'Doprava', 1);
             INSERT INTO SUBCATEGORY_V1 (SUBCATID, SUBCATEGNAME, CATEGID) VALUES (40, 'Diet', 20), (41, 'Restaurace', 20), (42, 'Autobus', 21);",
        )
        .expect("legacy dáta");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi241-2");
    assert_eq!(p.category_tree.len(), 5, "5 uzlov: 2 korene + 3 podkategórie");
    // korene: parent_id = -1 (doslovne podľa karty), hĺbka 0
    for id in [20, 21] {
        let n = wi241_node(&p, "CATEGORY_V1", id).expect("koreň CATEGORY_V1");
        assert_eq!(n.parent_id, Some(-1), "koreň stromu musí mať -1 (doc 1019 §3)");
        assert_eq!(n.depth, Some(0));
    }
    // podkategórie: rodič z CATEGORY_V1, hĺbka 1
    for (id, parent) in [(40, 20), (41, 20), (42, 21)] {
        let n = wi241_node(&p, "SUBCATEGORY_V1", id).expect("podkategória");
        assert_eq!(n.parent_id, Some(parent));
        assert_eq!(n.parent_table, Some("CATEGORY_V1"));
        assert_eq!(n.depth, Some(1), "podkategória je v hĺbke 1");
    }
    // oba zdroje sa mapujú do fin_category (jeden strom, jedna cieľová tabuľka)
    assert!(p
        .map_records
        .iter()
        .any(|r| r.source_table == "SUBCATEGORY_V1" && r.source_id == 40 && r.target_table == "fin_category"));
    assert!(p
        .map_records
        .iter()
        .any(|r| r.source_table == "CATEGORY_V1" && r.source_id == 20 && r.target_table == "fin_category"));
}

/// (b) prasknutý rodič = menovitý `mmex_dangling_ref`, NIE tichá filtrácia:
/// uzol zostáva v strome s `depth = None`. `-1` v `SUBCATEGORY_V1.CATEGID`
/// je podkategória bez rodiča (koreň je len `CATEGORY_V1`) — tiež menovito.
#[test]
fn wi241_prasknuty_rodic_a_minus1_v_subcategory_menovite_dangling() {
    let dir = tmp_dir("wi241-dangling");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        wi241_legacyize(&conn);
        wi241_sub_table(&conn);
        conn.execute_batch(
            "INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE) VALUES (20, 'Jedlo', 1);
             INSERT INTO SUBCATEGORY_V1 (SUBCATID, SUBCATEGNAME, CATEGID) VALUES (40, 'Sirotok', 999), (41, 'BezRodic', -1);",
        )
        .expect("prasknuté väzby");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi241-3");
    let dangling: Vec<_> = p
        .errors
        .iter()
        .filter(|e| e.code == "mmex_dangling_ref" && e.source_table == "SUBCATEGORY_V1")
        .collect();
    assert_eq!(
        dangling.len(),
        2,
        "999 (mimo CATEGORY_V1) aj -1 (bez rodiča) MUSIA byť menovitý mmex_dangling_ref"
    );
    // NIE tichá filtrácia: uzly zostávajú v strome, hĺbka None
    let n40 = wi241_node(&p, "SUBCATEGORY_V1", 40).expect("uzol 40 nesmie byť ticho filtrovaný");
    assert_eq!(n40.depth, None, "prasknutý reťazec → hĺbka None");
    let n41 = wi241_node(&p, "SUBCATEGORY_V1", 41).expect("uzol 41 nesmie byť ticho filtrovaný");
    assert_eq!(n41.depth, None);
    assert_eq!(n41.parent_id, None, "-1 v SUBCATEGORY_V1 nie je koreň, ale prasknutá väzba");
    // počty: obe riadky majú menovitú chybu
    let tc = p
        .counts
        .iter()
        .find(|c| c.source_table == "SUBCATEGORY_V1")
        .expect("TableCount");
    assert_eq!((tc.total, tc.errors), (2, 2));
}

/// (c) zdroj obsahuje OBOJE (`SUBCATEGORY_V1` aj `CATEGORY_V1.PARENTID`) →
/// menovitý konflikt `category_model_ambiguous`; model sa NEVYBERÁ ticho,
/// mapujú sa OBE tabuľky (zjednotenie). Rozpoznávanie je zdieľaný kód
/// `category_model_shape` s rozpočtovou vetvou WI 233 — testuje sa priamo.
#[test]
fn wi241_konflikt_oboch_modelov_hlaseny_nikdy_tichy_vyber() {
    let dir = tmp_dir("wi241-ambiguous");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db); // CATEGORY_V1 MÁ PARENTID (nový model)
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        wi241_sub_table(&conn); // A ZÁROVEŇ SUBCATEGORY_V1 → konflikt
        conn.execute_batch(
            "INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE, PARENTID) VALUES (20, 'Jedlo', 1, -1);
             INSERT INTO SUBCATEGORY_V1 (SUBCATID, SUBCATEGNAME, CATEGID) VALUES (40, 'Diet', 20);",
        )
        .expect("oboje naraz");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi241-4");
    assert!(
        wi241_warn(&p, "category_model_ambiguous").is_some(),
        "OBOJE naraz MUSÍ byť menovitý konflikt category_model_ambiguous (karta WI 241)"
    );
    assert_eq!(p.category_model, "ambiguous");
    // prítomnosť legacy tabuľky hlásená aj tu (WI 241 (a))
    assert!(wi241_warn(&p, "category_model_legacy_subcategory_v1").is_some());
    // NIKDY tichý výber modelu: mapujú sa OBE tabuľky
    assert!(p
        .map_records
        .iter()
        .any(|r| r.source_table == "CATEGORY_V1" && r.source_id == 20));
    assert!(p
        .map_records
        .iter()
        .any(|r| r.source_table == "SUBCATEGORY_V1" && r.source_id == 40));
    // zdieľaný rozpoznávací kód (WI 233 + WI 241) — štyri tvary doslovne
    let shape = node::modules::finance_mmex_map::category_model_shape;
    assert_eq!(shape(true, false).label(), "legacy_subcategory_v1");
    assert_eq!(shape(false, true).label(), "parentid");
    assert_eq!(shape(true, true).label(), "ambiguous");
    assert_eq!(shape(false, false).label(), "absent");
}

/// (d) kôš cez `DELETEDTIME`: riadok sa mapuje so značkou koša a počíta sa
/// v `TableCount.trash` — nikdy hard delete (D-09).
#[test]
fn wi241_kos_deletedtime_pocitany_uzol_mapovany_nikdy_hard_delete() {
    let dir = tmp_dir("wi241-trash");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        wi241_legacyize(&conn);
        conn.execute_batch(
            "ALTER TABLE CATEGORY_V1 ADD COLUMN DELETEDTIME TEXT;
             CREATE TABLE SUBCATEGORY_V1 (SUBCATID INTEGER PRIMARY KEY, SUBCATEGNAME TEXT, CATEGID INTEGER, DELETEDTIME TEXT);
             INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE) VALUES (20, 'Jedlo', 1);
             INSERT INTO SUBCATEGORY_V1 (SUBCATID, SUBCATEGNAME, CATEGID) VALUES (40, 'Zita', 20);
             INSERT INTO SUBCATEGORY_V1 (SUBCATID, SUBCATEGNAME, CATEGID, DELETEDTIME) VALUES (41, 'Vymazana', 20, '2026-01-02 10:00:00');",
        )
        .expect("kôš");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi241-5");
    let tc = p
        .counts
        .iter()
        .find(|c| c.source_table == "SUBCATEGORY_V1")
        .expect("TableCount");
    assert_eq!((tc.total, tc.mapped, tc.trash), (2, 2, 1), "kôš sa POČÍTA a zároveň MAPUJE (D-36)");
    let n = wi241_node(&p, "SUBCATEGORY_V1", 41).expect("uzol v koši musí zostať mapovaný");
    assert!(n.in_trash, "DELETEDTIME neprázdny → značka koša");
    assert_eq!(n.depth, Some(1), "kôš nie je dôvod na vyhadzovanie uzla zo stromu");
    assert!(p
        .map_records
        .iter()
        .any(|r| r.source_table == "SUBCATEGORY_V1" && r.source_id == 41),
        "riadok v koši sa MAPUJE — nikdy hard delete (D-36)");
}

/// cyklus v `PARENTID` (cudzí súbor môže obsahovať 1→2→1): menovitá chyba
/// `mmex_category_cycle`, uzly zostávajú v strome s hĺbkou None.
///
/// WI 245 (review #2956 N2) mení POČET chýb tohto testu, nie jeho zmysel:
/// oba uzly 60 aj 61 LEŽIA na cykle, a karta žiada chybu per uzol na cykle —
/// pred týmto rezom ju dostal len uzol, kde prechádzka cyklus odhalila
/// (1 chyba pre celý cyklus). Očakávanie je preto per-uzol: 2 chyby,
/// jedna na uzol, každá práve raz.
#[test]
fn wi241_parentid_cyklus_menovita_chyba_uzly_zostavaju() {
    let dir = tmp_dir("wi241-cycle");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        conn.execute_batch(
            "INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE, PARENTID) VALUES (60, 'A', 1, 61), (61, 'B', 1, 60);",
        )
        .expect("cyklus 60→61→60");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi241-6");
    for id in [60, 61] {
        let e = wi245_cycle_errs(&p, "CATEGORY_V1", id);
        assert_eq!(
            e.len(),
            1,
            "cyklus MUSÍ byť menovitá mmex_category_cycle PER UZOL na cykle (id={id}), nie tichý prienik: {e:?}"
        );
    }
    assert_eq!(
        p.errors
            .iter()
            .filter(|e| e.code == "mmex_category_cycle")
            .count(),
        2,
        "cyklus 60↔61 = dve chyby (per uzol na cykle, WI 245), nie jedna"
    );
    for id in [60, 61] {
        let n = wi241_node(&p, "CATEGORY_V1", id).expect("uzol v cykle nesmie byť filtrovaný");
        assert_eq!(n.depth, None, "cyklus → hĺbka nie je definovaná");
    }
}

/// nový model (`PARENTID`): strom ľubovoľnej hĺbky — korene `-1`, reťazec
/// troch úrovní má hĺbky 0/1/2; ploché počítanie v Ruste (bez CTE).
#[test]
fn wi241_strom_parentid_hlbka012_korene_minus1() {
    let dir = tmp_dir("wi241-depth");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        conn.execute_batch(
            "INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE, PARENTID) VALUES (10, 'A', 1, -1), (11, 'A:B', 1, 10), (12, 'A:B:C', 1, 11), (13, 'D', 1, -1);",
        )
        .expect("reťazec 3 úrovne");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi241-7");
    assert_eq!(p.category_model, "parentid");
    for id in [10, 13] {
        assert_eq!(wi241_node(&p, "CATEGORY_V1", id).unwrap().parent_id, Some(-1));
    }
    assert_eq!(wi241_node(&p, "CATEGORY_V1", 10).unwrap().depth, Some(0));
    assert_eq!(wi241_node(&p, "CATEGORY_V1", 11).unwrap().depth, Some(1));
    assert_eq!(wi241_node(&p, "CATEGORY_V1", 12).unwrap().depth, Some(2));
}

/// anti-fikcia karty WI 241: náhľad s LEGACY kategóriami NEZAPÍŠE — bajty
/// zdroja pred a po identické, žiadne `-wal`/`-shm`/`-journal`, priamy
/// `UPDATE` zlyhá na READ_ONLY.
#[test]
fn wi241_nahlad_s_legacy_kategoriami_nezapise_db_sa_nezmeni_pred_a_po() {
    let dir = tmp_dir("wi241-nowrite");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "účt", 1);
        wi241_legacyize(&conn);
        wi241_sub_table(&conn);
        conn.execute_batch(
            "INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE) VALUES (20, 'Jedlo', 1);
             INSERT INTO SUBCATEGORY_V1 (SUBCATID, SUBCATEGNAME, CATEGID) VALUES (40, 'Diet', 20), (41, 'Sirotok', 999);",
        )
        .expect("legacy dáta");
        drop(conn);
    }
    let before = std::fs::read(&db).expect("bajty pred");
    let file = open(&db);
    let p = preview_mmb(&file, "wi241-8");
    drop(file);
    let after = std::fs::read(&db).expect("bajty po");
    assert_eq!(before, after, "náhľad MUSÍ nezmeniť zdroj (WI 223/WI 241: žiadny zápis)");
    for suffix in ["-wal", "-shm", "-journal"] {
        assert!(
            !dir.join(format!("scaffold.mmb{suffix}")).exists(),
            "náhľad vytvoril vedľajší súbor {suffix}"
        );
    }
    let file = open(&db);
    let err = file
        .connection()
        .execute_batch("UPDATE SUBCATEGORY_V1 SET SUBCATEGNAME = 'x'")
        .expect_err("zápis do read-only zdroja MUSÍ zlyhať");
    assert!(
        err.to_string().to_lowercase().contains("readonly"),
        "chyba zápisu musí byť SQLite READ_ONLY: {err}"
    );
    // náhľad stihol zmapovať aj menovito hlásiť — a predsa nič nenapísal
    assert!(p
        .map_records
        .iter()
        .any(|r| r.source_table == "SUBCATEGORY_V1" && r.source_id == 40));
    assert!(wi241_warn(&p, "category_model_legacy_subcategory_v1").is_some());
    let after2 = std::fs::read(&db).expect("bajty po druhom náhľade");
    assert_eq!(before, after2, "druhý náhľad tiež nesmie zmeniť zdroj");
    drop(file);
}
// ===========================================================================
// WI 245 (review #2956 N2): cyklus v `PARENTID` sa hlási PER UZOL, KTORÝ NA
// CYKLE LEŽÍ — nie len pre uzol, kde prechádzka cyklus odhalila. Uzol, ktorý
// do cyklu LEN vedie (na cykle neleží), zostáva s `depth = None` a BEZ
// cyklovej chyby (jeho prasknutá cesta je hlásená už pri čítaní). Uzol
// nikdy nie je ticho filtrovaný. Opäť SCAFFOLDING postavený testom cez
// rusqlite (WI 216: 8 slotov manifestu `tests/fixtures/mmex/` prázdnych).
// ===========================================================================

/// Počet menovitých `mmex_category_cycle` pre konkrétny uzol. Karta WI 245
/// očakáva PRÁVE JEDNU pre uzol ležiaci na cykle a NULOVÚ pre uzol mimo
/// cyklu — používa ho aj `wi241_parentid_cyklus_*` (per-uzol očakávanie).
fn wi245_cycle_errs<'a>(
    p: &'a node::modules::finance_mmex_map::MmbPreview,
    table: &str,
    id: i64,
) -> Vec<&'a node::modules::finance_mmex_map::MapRowError> {
    p.errors
        .iter()
        .filter(|e| e.code == "mmex_category_cycle" && e.source_table == table && e.source_id == id)
        .collect()
}

/// Cyklus LEN v novom modeli (`CATEGORY_V1.PARENTID`): reťazec
/// A(10)→B(20)→C(30)→B, teda doslovne `B.parent = C`, `C.parent = B`
/// (cyklus B↔C) a `A.parent = B` (A do cyklu LEN vedie, na ňom neleží).
/// WI 245: B aj C majú vlastnú menovitú chybu (každý PRÁVE raz), A zostáva
/// s hĺbkou None a bez cyklovej chyby; všetky uzly ostávajú v strome.
#[test]
fn wi245_parentid_cyklus_hlaseny_per_uzol_na_cykle() {
    let dir = tmp_dir("wi245-cycle-per-node");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db); // nový model: CATEGORY_V1 MÁ PARENTID
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        conn.execute_batch(
            "INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE, PARENTID) VALUES (10, 'A', 1, 20), (20, 'B', 1, 30), (30, 'C', 1, 20);",
        )
        .expect("cyklus B↔C s prívodom A");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi245-1");
    // NIKDY tichá filtrácia: všetky tri uzly zostávajú v strome
    assert_eq!(p.category_tree.len(), 3, "žiadny uzol nesmie byť vyfiltrovaný");
    // WI 245, doslovne: KAŽDÝ uzol ležiaci na cykle dostáva menovitú chybu
    // — B aj C, každý PRÁVE JEDEN-krát (memoizácia „ležím na cykle“)
    for id in [20, 30] {
        let e = wi245_cycle_errs(&p, "CATEGORY_V1", id);
        assert_eq!(
            e.len(),
            1,
            "uzol {id} LEŽÍ na cykle → práve jedna mmex_category_cycle per uzol: {e:?}"
        );
    }
    // A(10) do cyklu LEN vedie: žiadna cyklová chyba
    let a = wi245_cycle_errs(&p, "CATEGORY_V1", 10);
    assert!(
        a.is_empty(),
        "A(10) nie je na cykle → žiadna mmex_category_cycle (karta WI 245): {a:?}"
    );
    // hĺbka: uzly cyklu aj prívod majú hĺbku None (cyklus ju nedefinuje)
    for id in [10, 20, 30] {
        let n = wi241_node(&p, "CATEGORY_V1", id).expect("uzol nesmie byť filtrovaný");
        assert_eq!(n.depth, None, "reťazec s cyklom → hĺbka None pre uzol {id}");
    }
    // hrany zostávajú v plochej štruktúre tak, ako ich zdroj uvádza —
    // kôli cyklu ich mapovanie neprepisujeme (ploché `id → parent_id`)
    for (id, parent) in [(10, 20), (20, 30), (30, 20)] {
        assert_eq!(
            wi241_node(&p, "CATEGORY_V1", id).unwrap().parent_id,
            Some(parent),
            "hrana uzla {id} zostáva nedotknutá"
        );
    }
    // všetky PARENTID miera existujú → žiadny dangling; cyklus je JEDINÝ
    // dôvod hlásenia a jeho počet je presne počet uzlov na cykle
    let cycle_total = p
        .errors
        .iter()
        .filter(|e| e.code == "mmex_category_cycle")
        .count();
    assert_eq!(
        cycle_total, 2,
        "cyklus B↔C = dve chyby (per uzol na cykle), nie jedna za celý cyklus"
    );
    assert!(
        p.errors.iter().all(|e| e.code == "mmex_category_cycle"),
        "žiadne iné chyby (rodičia existujú): {:?}",
        p.errors
    );
}

/// Degenerovaný cyklus (uzol je sám sebe rodičom) + ZDRAVÝ podstrom v tom
/// istom súbore. Strážia: (a) uzol na cykle má chybu PRÁVE JEDEN-krát —
/// memoizácia „ležím na cykle“ nesmie duplikovať pri opakovaných volaniach
/// prechádzky; (b) regresia — necyklový strom sa nemení (hĺbky 0/1/2,
/// žiadna cyklová chyba).
#[test]
fn wi245_selfcyklus_prave_jedna_chyba_a_zdravy_strom_bez_zmeny() {
    let dir = tmp_dir("wi245-selfcycle");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        conn.execute_batch(
            "INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE, PARENTID) VALUES (50, 'X', 1, 50), (40, 'D', 1, -1), (41, 'D:E', 1, 40), (42, 'D:E:F', 1, 41);",
        )
        .expect("selfcyklus X a zdravý reťazec D→E→F");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi245-2");
    // (a) cyklus dĺžky 1: uzol X je NA cykle → práve jedna chyba, nie dve
    let x = wi245_cycle_errs(&p, "CATEGORY_V1", 50);
    assert_eq!(
        x.len(),
        1,
        "uzol na vlastnom cykle = PRÁVE JEDNA mmex_category_cycle (bez duplikátu): {x:?}"
    );
    let nx = wi241_node(&p, "CATEGORY_V1", 50).expect("uzol na cykle nesmie byť filtrovaný");
    assert_eq!(nx.depth, None, "cyklus → hĺbka None");
    // (b) regresia: zdravý podstrom ostáva nedotknutý
    for (id, d) in [(40, 0), (41, 1), (42, 2)] {
        let n = wi241_node(&p, "CATEGORY_V1", id).expect("zdravý uzol nesmie zmiznúť");
        assert_eq!(n.depth, Some(d), "necyklový reťazec sa nesmie meniť (regresia)");
        assert!(
            wi245_cycle_errs(&p, "CATEGORY_V1", id).is_empty(),
            "zdravý uzol {id} nesmie dostať cyklovú chybu (žiadna leakage)"
        );
    }
    assert_eq!(
        p.errors
            .iter()
            .filter(|e| e.code == "mmex_category_cycle")
            .count(),
        1,
        "jeden uzol na cykle = jedna chyba; zdravý podstrom nepridáva nič"
    );
}
// ===========================================================================
// WI 242: follow-up fixy z review M1 stacku. Opäť SCAFFOLDING, ktorý si
// postavil test sám (WI 216: 8 slotov manifestu stále prázdnych) — syntetické
// tvary schémy tu slúžia ako SONDA na pravidlo, nie ako tvrdenie, že takýto
// tvar MMEX produkuje.
// ===========================================================================

// ---------------------------------------------------------------------------
// WI 242 (N2): BUDGETTABLE_V1 starý model (stĺpec SUBCATEGID) — chýbajúca
// CATEGORY_V1. Konvencia inokde v súbore (TAGLINK, BILLSDEPOSITS):
// chýbajúca cieľová tabuľka = kontrola sa NESMIE tváriť ako overená →
// membership kontrola sa preskočí (žiadna per-riadková chyba) a hlási sa
// JEDNO menovité varovanie raz za tabuľku.
// ---------------------------------------------------------------------------

#[test]
fn budgettable_stary_model_bez_category_v1_preskoci_kontrolu_len_menovite() {
    let dir = tmp_dir("wi242-nocat");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        wi233_base(&conn);
        conn.execute_batch(
            "CREATE TABLE SUBCATEGORY_V1 (SUBCATID INTEGER PRIMARY KEY, SUBCATEGNAME TEXT, CATEGID INTEGER);
             ALTER TABLE BUDGETTABLE_V1 ADD COLUMN SUBCATEGID INTEGER;
             DROP TABLE CATEGORY_V1;
             INSERT INTO SUBCATEGORY_V1 (SUBCATID, SUBCATEGNAME, CATEGID) VALUES (40, 'Diet', 20);
             INSERT INTO BUDGETYEAR_V1 (BUDGETYEARID, BUDGETYEARNAME) VALUES (5, '2026');
             INSERT INTO BUDGETTABLE_V1 (BUDGETENTRYID, BUDGETYEARID, CATEGID, PERIOD, AMOUNT, ACTIVE, SUBCATEGID) VALUES (300, 5, 20, 'Monthly', 10.0, 1, 40);
             INSERT INTO BUDGETTABLE_V1 (BUDGETENTRYID, BUDGETYEARID, CATEGID, PERIOD, AMOUNT, ACTIVE, SUBCATEGID) VALUES (301, 5, 21, 'Monthly', 12.0, 1, -1);",
        )
        .expect("starý model bez CATEGORY_V1");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi242-1");
    let dangling: Vec<String> = p
        .errors
        .iter()
        .filter(|e| e.code == "mmex_dangling_ref" && e.source_table == "BUDGETTABLE_V1")
        .map(|e| format!("id={} {}", e.source_id, e.detail))
        .collect();
    assert!(
        dangling.is_empty(),
        "CATEGORY_V1 chýba → kontrola sa nesmie tváriť ako overená: žiadne \
         mmex_dangling_ref pre CATEGID 20/21 (WI 242 N2), ale {dangling:?}"
    );
    let named: Vec<&String> = p
        .warnings
        .iter()
        .filter(|w| w.contains("budget_category_table_missing"))
        .collect();
    assert_eq!(
        named.len(),
        1,
        "chýbajúca CATEGORY_V1 = JEDNO menovité varovanie raz za tabuľku, \
         NIE per riadok (dva riadky potrebovali kontrolu): {named:?}"
    );
    assert!(
        named[0].contains("CATEGORY_V1") && named[0].contains("nedá overiť"),
        "varovanie musí menovať tabuľku a dôvod (WI 242 N2): {}",
        named[0]
    );
    // chýbajúca tabuľka NIE je dôvod riadok zamietnuť — mapuje sa ďalej
    for id in [300, 301] {
        assert!(
            p.map_records
                .iter()
                .any(|r| r.source_table == "BUDGETTABLE_V1" && r.source_id == id),
            "riadok {id} sa mapuje aj bez CATEGORY_V1 (WI 242 N2)"
        );
    }
    let counts = p
        .counts
        .iter()
        .find(|c| c.source_table == "BUDGETTABLE_V1")
        .expect("počty BUDGETTABLE");
    assert_eq!((counts.total, counts.mapped, counts.errors), (2, 2, 0));
    // chýbajúca tabuľka je stále hlásená aj mapovacou sekciou kategórií —
    // N2 ju netlmí, len pridáva varovanie o neoveriteľnej referencii
    assert!(
        p.warnings
            .iter()
            .any(|w| w.contains("table_missing") && w.contains("CATEGORY_V1")),
        "sekcia kategórií musí chýbajúcu CATEGORY_V1 hlásiť `table_missing` aj naďalej"
    );
}

#[test]
fn budgettable_stary_model_categid_minus1_nie_sentinel_menovite() {
    // Sentinel `-1` sa spracováva NEZÁVISLE od prítomnosti CATEGORY_V1:
    // v STAROM modeli je CATEGID priamo kategória → -1 = rozpočet bez
    // kategórie = menovitá chyba. `-1` na SUBCATEGID = len kategória bez
    // podkategórie → OK. (V NOVOM modeli bez stĺpca SUBCATEGID je -1
    // platné „nevyplnené“ — to drží test
    // `rozpocty_mapovane_miera_zakladnej_meny_a_rounding_report`.)
    let dir = tmp_dir("wi242-sentinel");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        wi233_base(&conn);
        conn.execute_batch(
            "CREATE TABLE SUBCATEGORY_V1 (SUBCATID INTEGER PRIMARY KEY, SUBCATEGNAME TEXT, CATEGID INTEGER);
             ALTER TABLE BUDGETTABLE_V1 ADD COLUMN SUBCATEGID INTEGER;
             INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE, PARENTID) VALUES (20, 'Jedlo', 1, -1);
             INSERT INTO SUBCATEGORY_V1 (SUBCATID, SUBCATEGNAME, CATEGID) VALUES (40, 'Diet', 20);
             INSERT INTO BUDGETYEAR_V1 (BUDGETYEARID, BUDGETYEARNAME) VALUES (5, '2026');
             INSERT INTO BUDGETTABLE_V1 (BUDGETENTRYID, BUDGETYEARID, CATEGID, PERIOD, AMOUNT, ACTIVE, SUBCATEGID) VALUES (310, 5, -1, 'Monthly', 10.0, 1, -1);
             INSERT INTO BUDGETTABLE_V1 (BUDGETENTRYID, BUDGETYEARID, CATEGID, PERIOD, AMOUNT, ACTIVE, SUBCATEGID) VALUES (311, 5, 20, 'Monthly', 10.0, 1, -1);",
        )
        .expect("sentinel starého modelu");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi242-2");
    assert!(
        p.errors
            .iter()
            .any(|e| e.code == "mmex_dangling_ref"
                && e.source_table == "BUDGETTABLE_V1"
                && e.source_id == 310
                && e.detail.contains("CATEGID=-1")),
        "CATEGID=-1 v starom modeli = menovitá chyba, NIE tichá domnienka (WI 242 N2)"
    );
    assert!(
        p.map_records
            .iter()
            .any(|r| r.source_table == "BUDGETTABLE_V1" && r.source_id == 311),
        "SUBCATEGID=-1 = kategória bez podkategórie → mapuje sa (WI 242 N2)"
    );
    assert!(
        !p.warnings
            .iter()
            .any(|w| w.contains("budget_category_table_missing")),
        "CATEGORY_V1 tu existuje → varovanie o neoveriteľnej referencii sa nesmie objaviť"
    );
    let counts = p
        .counts
        .iter()
        .find(|c| c.source_table == "BUDGETTABLE_V1")
        .expect("počty BUDGETTABLE");
    assert_eq!((counts.total, counts.mapped, counts.errors), (2, 1, 1));
}

// ---------------------------------------------------------------------------
// WI 242 (N4): `id_set_silent` NEpredpokladá, že ID je prvý stĺpec. Názov
// stĺpca zisťuje cez `PRAGMA table_info` (presne `<TABLE>_ID` → deklarovaný
// PRIMARY KEY → najkratšie meno končiace `_ID` → prvý stĺpec). Tieto dva
// testy sú SONDA: syntetické schémy nie sú tvar MMEX (doc 1019 §3 má ID
// prvý), sú to tvary, na ktorých sa pravidlo objavovania preukáže. Staré
// `SELECT *` + stĺpec 0 by v oboch vrátilo prázdnu množinu → falošné
// mmex_dangling_ref pre platné referencie.
// ---------------------------------------------------------------------------

#[test]
fn id_set_silent_objavi_id_stlca_presne_table_id() {
    let dir = tmp_dir("wi242-idcol-exact");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        conn.execute_batch(
            "DROP TABLE ACCOUNTLIST_V1;
             CREATE TABLE ACCOUNTLIST_V1 (ACCOUNTNAME TEXT, ACCOUNTLIST_V1_ID INTEGER PRIMARY KEY, ACCOUNTTYPE TEXT, STATUS TEXT, CURRENCYID INTEGER, ACCESSINFO TEXT, INITIALBAL REAL);
             INSERT INTO ACCOUNTLIST_V1 (ACCOUNTLIST_V1_ID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, CURRENCYID) VALUES (10, 'bežný', 'Checking', 'Open', 1);
             INSERT INTO BILLSDEPOSITS_V1 (BDID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, CATEGID, TRANSDATE, NEXTOCCURRENCEDATE, NUMOCCURRENCES, REPEATS) VALUES (200, 10, -1, -1, 'Withdrawal', 100.0, 100.0, '', -1, '2026-02-01', '2026-02-01', -1, 3);
             INSERT INTO BILLSDEPOSITS_V1 (BDID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, CATEGID, TRANSDATE, NEXTOCCURRENCEDATE, NUMOCCURRENCES, REPEATS) VALUES (201, 999, -1, -1, 'Withdrawal', 50.0, 50.0, '', -1, '2026-02-01', '2026-02-01', -1, 3);",
        )
        .expect("ACCOUNTLIST_V1 s ID stĺpcom na druhom mieste");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi242-3");
    let dangling_200: Vec<String> = p
        .errors
        .iter()
        .filter(|e| {
            e.code == "mmex_dangling_ref"
                && e.source_table == "BILLSDEPOSITS_V1"
                && e.source_id == 200
                && e.detail.contains("ACCOUNTID")
        })
        .map(|e| e.detail.clone())
        .collect();
    assert!(
        dangling_200.is_empty(),
        "ACCOUNTID=10 existuje (ID stĺpec objavený menom ACCOUNTLIST_V1_ID) → \
         žiadna prasknutá referencia (WI 242 N4), ale {dangling_200:?}"
    );
    // regresia: objavovanie mena nie je „ber všetko“ — neexistujúci cieľ
    // musí byť stále menovito prasknutý
    assert!(
        p.errors
            .iter()
            .any(|e| e.code == "mmex_dangling_ref"
                && e.source_table == "BILLSDEPOSITS_V1"
                && e.source_id == 201
                && e.detail.contains("ACCOUNTID")),
        "ACCOUNTID=999 v zdroji nie je → menovitý mmex_dangling_ref aj pri \
         objavovaní ID stĺpca podľa mena (WI 242 N4)"
    );
}

#[test]
fn id_set_silent_bez_deklarovaneho_kluca_hlada_meno_konciace_id() {
    let dir = tmp_dir("wi242-idcol-suffix");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        wi233_base(&conn); // plán 200 má PAYEEID=-1 → referencia sa neskúma
        conn.execute_batch(
            "DROP TABLE PAYEE_V1;
             CREATE TABLE PAYEE_V1 (PAYEENAME TEXT, PAYEE_ID INTEGER, CATEGID INTEGER, ACTIVE INTEGER);
             INSERT INTO PAYEE_V1 (PAYEE_ID, PAYEENAME, CATEGID, ACTIVE) VALUES (31, 'Trafika', -1, 1);
             INSERT INTO BILLSDEPOSITS_V1 (BDID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, CATEGID, TRANSDATE, NEXTOCCURRENCEDATE, NUMOCCURRENCES, REPEATS) VALUES (201, 10, -1, 31, 'Withdrawal', 50.0, 50.0, '', -1, '2026-02-01', '2026-02-01', -1, 3);
             INSERT INTO BILLSDEPOSITS_V1 (BDID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, CATEGID, TRANSDATE, NEXTOCCURRENCEDATE, NUMOCCURRENCES, REPEATS) VALUES (202, 10, -1, 999, 'Withdrawal', 50.0, 50.0, '', -1, '2026-02-01', '2026-02-01', -1, 3);",
        )
        .expect("PAYEE_V1 bez PRIMARY KEY, ID stĺpec PAYEE_ID druhý");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi242-4");
    let dangling_201: Vec<String> = p
        .errors
        .iter()
        .filter(|e| {
            e.code == "mmex_dangling_ref"
                && e.source_table == "BILLSDEPOSITS_V1"
                && e.source_id == 201
                && e.detail.contains("PAYEEID")
        })
        .map(|e| e.detail.clone())
        .collect();
    assert!(
        dangling_201.is_empty(),
        "PAYEEID=31 existuje (ID stĺpec objavený ako najkratšie meno končiace \
         `_ID`, tabuľka bez PRIMARY KEY) → žiadna prasknutá referencia \
         (WI 242 N4), ale {dangling_201:?}"
    );
    assert!(
        p.errors
            .iter()
            .any(|e| e.code == "mmex_dangling_ref"
                && e.source_table == "BILLSDEPOSITS_V1"
                && e.source_id == 202
                && e.detail.contains("PAYEEID")),
        "PAYEEID=999 v zdroji nie je → menovitý mmex_dangling_ref (WI 242 N4)"
    );
}

// WI 243 (F19 náhľad): strom príjemcov `PAYEE_V1.PARENTID` MENOVITO
// (cyklus, chýbajúci stĺpec; bez zápisu). Karta WI 243, doc 1019 §3.4/§4.
//
// **NIE JE TO MMEX-OM VYGENEROVANÉ.** Aj tieto `.mmb` sú SQLite scaffoldingy,
// ktoré postavil test sám cez rusqlite — NIE MMEX fixtúra, NIE pravda pre
// testy zhody (WI 216: 8 slotov manifestu `tests/fixtures/mmex/` sú stále
// prázdne, nič tu nie je falšované). Tvrdenie karty „MMEX 1.9.0+ má
// PARENTID“ sa na scaffoldingu merať nedá — testy merajú HLÁSENIE a tvar
// stromu, nie verziu zdroja.
//
// Karta WI 243 (doslovne): (a) ak stĺpec `PARENTID` existuje, číta sa a
// strom sa mapuje PLOCHO (`id → parent_id` v Ruste, koreň `-1`), bez
// `WITH RECURSIVE` a bez `OFFSET`; (b) prasknutý rodič = menovitý
// `mmex_dangling_ref` s ID, NIE tichá filtrácia; (c) stĺpec CHÝBA →
// menovito `payee_hierarchy_absent`, NIE tichá domnienka; (d) CYKLUS =
// menovitý `payee_parent_cycle`, náhľad nesmie spadnúť ani bežať
// donekonečna; (e) `HISTORYNUM`/`HISTORYDATE` a online polia
// (`CUSTONLINECATID`/`CUSTONLINENAME`) hlásené menovito
// `payee_online_fields_not_imported`, nikdy neimportované. NIČ sa
// nezapíše (iba `SELECT`). Clean-room D-104: kód MMEX som nečítal.
// ===========================================================================

const WI243_MARKER_ONLINE: &str = "WI243-MARKER-online-hodnota-z-scaffoldu-4f7c31";

/// levice: scaffold PAYEE_V1 má PARENTID až od nového modelu — pridáme ho,
/// aby zdroj zodpovedal tvaru „MMEX 1.9.0+ má strom“ (karta WI 243).
fn wi243_parentid_column(conn: &Connection) {
    conn.execute_batch("ALTER TABLE PAYEE_V1 ADD COLUMN PARENTID INTEGER;")
        .expect("PAYEE_V1.PARENTID (karta WI 243)");
}

fn wi243_node(
    p: &node::modules::finance_mmex_map::MmbPreview,
    id: i64,
) -> Option<&node::modules::finance_mmex_map::PayeeNode> {
    p.payee_tree.iter().find(|n| n.source_id == id)
}

/// (a) strom s `PARENTID`: korene majú `parent_id = -1` (karta doslovne),
/// reťazec troch úrovní má hĺbky 0/1/2 — PLOCHO v Ruste; prítomnosť
/// stĺpca je HLÁSENÁ (`payee_hierarchy = "parentid"`), NIE ticho
/// sploštená; ploché mapovanie WI 223 (`fin_payee`) zostáva zachované.
#[test]
fn wi243_payee_strom_parentid_korene_minus1_a_hlbka() {
    let dir = tmp_dir("wi243-tree");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        wi243_parentid_column(&conn);
        conn.execute_batch(
            "INSERT INTO PAYEE_V1 (PAYEEID, PAYEENAME, ACTIVE, PARENTID) VALUES (10, 'A', 1, -1), (11, 'A:B', 1, 10), (12, 'A:B:C', 1, 11), (13, 'D', 1, -1);",
        )
        .expect("strom príjemcov 3 úrovne");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi243-1");
    // prítomnosť PARENTID hlásená menovito (karta: NIE ticho sploštená)
    assert_eq!(
        p.payee_hierarchy, "parentid",
        "prítomnosť stĺpca PARENTID MUSÍ byť hlásená, nie ticho sploštená (karta WI 243)"
    );
    assert!(
        wi241_warn(&p, "payee_hierarchy_absent").is_none(),
        "so stĺpcom PARENTID nesmie znieť hláška o jeho chýbaní"
    );
    // korene: parent_id = -1 (doslovne podľa karty), hĺbka 0
    for id in [10, 13] {
        let n = wi243_node(&p, id).expect("koreň PAYEE_V1");
        assert_eq!(n.parent_id, Some(-1), "koreň stromu musí mať -1 (karta WI 243)");
        assert_eq!(n.depth, Some(0));
    }
    // reťazec 10 → 11 → 12: hĺbky 0/1/2 (ploché počítanie v Ruste, bez CTE)
    assert_eq!(wi243_node(&p, 10).unwrap().depth, Some(0));
    assert_eq!(wi243_node(&p, 11).unwrap().depth, Some(1));
    assert_eq!(wi243_node(&p, 12).unwrap().depth, Some(2));
    // WI 223 nezmenené: každý príjemca sa stále mapuje do fin_payee
    for id in [10, 11, 12, 13] {
        assert!(p
            .map_records
            .iter()
            .any(|r| r.source_table == "PAYEE_V1" && r.source_id == id && r.target_table == "fin_payee"),
            "príjemca id={id} sa musí mapovať do fin_payee (WI 223)");
    }
    let tc = p
        .counts
        .iter()
        .find(|c| c.source_table == "PAYEE_V1")
        .expect("TableCount PAYEE_V1");
    assert_eq!((tc.total, tc.mapped, tc.errors), (4, 4, 0));
}

/// (d) CYKLUS v `PARENTID` (cudzí súbor môže obsahovať 60→61→60 aj
/// sebacyklu 70→70): menovitá chyba `payee_parent_cycle`, uzly zostávajú
/// v strome s hĺbkou None. Náhľad **nespadne a nebeží donekonečna** —
/// samotné dokončenie testu je dôkaz terminates; memoizovaný iteratívny
/// walk (zdieľaný `flat_tree_depths`), bez `WITH RECURSIVE`/`OFFSET`.
#[test]
fn wi243_payee_parentid_cyklus_menovita_chyba_nahladnespadne() {
    let dir = tmp_dir("wi243-cycle");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        wi243_parentid_column(&conn);
        conn.execute_batch(
            "INSERT INTO PAYEE_V1 (PAYEEID, PAYEENAME, ACTIVE, PARENTID) VALUES (60, 'A', 1, 61), (61, 'B', 1, 60), (70, 'Self', 1, 70), (62, 'VisiNaCykle', 1, 61), (80, 'Koren', 1, -1);",
        )
        .expect("cyklus 60→61→60 + sebacykla 70→70");
        drop(conn);
    }
    let file = open(&db);
    // náhľad MUSÍ skončiť (žiadne donekonečno) a nesmie spadnúť
    let p = preview_mmb(&file, "wi243-2");
    let cycles: Vec<_> = p
        .errors
        .iter()
        .filter(|e| e.code == "payee_parent_cycle")
        .collect();
    assert!(
        !cycles.is_empty(),
        "cyklus MUSÍ byť menovitá payee_parent_cycle, nie tichý prienik (karta WI 243)"
    );
    // uzly cyklu NIE sú ticho filtrované — zostávajú, hĺbka None
    for id in [60, 61, 70] {
        let n = wi243_node(&p, id).expect("uzol v cykle nesmie byť filtrovaný");
        assert_eq!(n.depth, None, "cyklus → hĺbka nie je definovaná");
    }
    // uzol visiaci na cykle tiež dostáva hĺbku None (reťazec nie je
    // definovaný), ale NIE je filtrovaný
    let n62 = wi243_node(&p, 62).expect("uzol na cykle nesmie byť filtrovaný");
    assert_eq!(n62.depth, None);
    // uzol mimo cyklu ostáva v pohode: koreň -1, hĺbka 0
    let n80 = wi243_node(&p, 80).expect("koreň mimo cyklu");
    assert_eq!(n80.parent_id, Some(-1));
    assert_eq!(n80.depth, Some(0));
    // detail chyby nesie ID príjemcu (karta: menovito)
    assert!(cycles.iter().any(|e| e.detail.contains("id=60") || e.detail.contains("id=61")));
}

/// (b) prasknutý rodič (`PARENTID=999` mimo `PAYEE_V1`) = menovitý
/// `mmex_dangling_ref` **s ID**, NIE tichá filtrácia: uzol zostáva v
/// strome s hĺbkou None a `TableCount.errors` ho počíta.
#[test]
fn wi243_payee_prasknuty_rodic_menovite_dangling_s_id() {
    let dir = tmp_dir("wi243-dangling");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        wi243_parentid_column(&conn);
        conn.execute_batch(
            "INSERT INTO PAYEE_V1 (PAYEEID, PAYEENAME, ACTIVE, PARENTID) VALUES (20, 'Koren', 1, -1), (40, 'Sirotok', 1, 999);",
        )
        .expect("prasknutý rodič");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi243-3");
    let dangling: Vec<_> = p
        .errors
        .iter()
        .filter(|e| e.code == "mmex_dangling_ref" && e.source_table == "PAYEE_V1")
        .collect();
    assert_eq!(
        dangling.len(),
        1,
        "PARENTID=999 mimo PAYEE_V1 MUSÍ byť menovitý mmex_dangling_ref (karta WI 243)"
    );
    assert_eq!(dangling[0].source_id, 40, "chyba musí niesť ID príjemcu");
    assert!(
        dangling[0].detail.contains("PARENTID=999"),
        "detail musí niesť ID chýbajúceho rodiča: {}",
        dangling[0].detail
    );
    // NIE tichá filtrácia: uzol zostáva v strome, hĺbka None
    let n40 = wi243_node(&p, 40).expect("uzol 40 nesmie byť ticho filtrovaný");
    assert_eq!(n40.parent_id, Some(999), "prasknutá hrana zostáva viditeľná");
    assert_eq!(n40.depth, None, "prasknutý reťazec → hĺbka None");
    // počty: riadok sa mapuje a zároveň počíta ako menovitá chyba
    let tc = p
        .counts
        .iter()
        .find(|c| c.source_table == "PAYEE_V1")
        .expect("TableCount PAYEE_V1");
    assert_eq!((tc.total, tc.mapped, tc.errors), (2, 2, 1));
}

/// (c) stĺpec `PARENTID` CHÝBA (staršie MMEX): menovité varovanie
/// `payee_hierarchy_absent` — NIE tichá domnienka, že plochá zbierka je
/// v poriadku. Ploché mapovanie WI 223 zostáva (príjemcovia korene),
/// `payee_hierarchy = "absent"`.
#[test]
fn wi243_payee_hierarchy_absent_hlasena_nie_ticha_domnienka() {
    let dir = tmp_dir("wi243-absent");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db); // PAYEE_V1 BEZ stĺpca PARENTID (scaffolding)
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        conn.execute_batch(
            "INSERT INTO PAYEE_V1 (PAYEEID, PAYEENAME, ACTIVE) VALUES (30, 'Stará zbierka', 1), (31, 'Druhá', 1);",
        )
        .expect("starý model bez PARENTID");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi243-4");
    let w = wi241_warn(&p, "payee_hierarchy_absent")
        .expect("CHÝBAJÚCI stĺpec PARENTID MUSÍ byť hlásený menovito (karta WI 243)");
    assert!(w.contains("2"), "hláška musí niesť POČET príjemcov plocho: {w}");
    assert_eq!(p.payee_hierarchy, "absent");
    // plochá zbierka WI 223 zachovaná: všetci sú korene (-1), hĺbka 0,
    // mapovanie do fin_payee ide ďalej
    assert_eq!(p.payee_tree.len(), 2);
    for id in [30, 31] {
        let n = wi243_node(&p, id).expect("príjemca");
        assert_eq!(n.parent_id, Some(-1), "bez PARENTID sú všetci korene (WI 223)");
        assert_eq!(n.depth, Some(0));
        assert!(p
            .map_records
            .iter()
            .any(|r| r.source_table == "PAYEE_V1" && r.source_id == id && r.target_table == "fin_payee"));
    }
}

/// (e) `HISTORYNUM`/`HISTORYDATE` a online-banking polia
/// (`CUSTONLINECATID`/`CUSTONLINENAME`) sú hlásené menovito
/// `payee_online_fields_not_imported`; ich HODNOTY sa nikdy nečítajú ani
/// neimportujú — marker nesmie byť nikde v reporte.
#[test]
fn wi243_payee_online_fields_hlasene_menovite_neimportuju_sa() {
    let dir = tmp_dir("wi243-online");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        conn.execute_batch(
            "ALTER TABLE PAYEE_V1 ADD COLUMN HISTORYNUM INTEGER;
             ALTER TABLE PAYEE_V1 ADD COLUMN HISTORYDATE TEXT;
             ALTER TABLE PAYEE_V1 ADD COLUMN CUSTONLINECATID INTEGER;
             ALTER TABLE PAYEE_V1 ADD COLUMN CUSTONLINENAME TEXT;",
        )
        .expect("online stĺpce (doc 1019 §3.4: neimportujeme)");
        conn.execute(
            "INSERT INTO PAYEE_V1 (PAYEEID, PAYEENAME, ACTIVE, HISTORYNUM, HISTORYDATE, CUSTONLINECATID, CUSTONLINENAME) VALUES (50, 'online-payee', 1, 7, '2026-01-01', 42, ?1)",
            rusqlite::params![WI243_MARKER_ONLINE],
        )
        .expect("riadok s online hodnotami");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi243-5");
    let w = wi241_warn(&p, "payee_online_fields_not_imported")
        .expect("online polia MUSIA byť hlásené menovito (karta WI 243)");
    for col in ["HISTORYNUM", "HISTORYDATE", "CUSTONLINECATID", "CUSTONLINENAME"] {
        assert!(w.contains(col), "hláška musí menovať stĺpec {col}: {w}");
    }
    // hodnoty sa NIKDY neimportujú ani nedostávajú do reportu
    let report = wi239_report(&p);
    assert!(
        !report.contains(WI243_MARKER_ONLINE),
        "hodnota online poľa sa NESMIE objaviť v reporte (karta WI 243: neimportujeme)"
    );
    // payee sa stále mapuje (ploché WI 223), online stĺpce len hlásené
    assert!(p
        .map_records
        .iter()
        .any(|r| r.source_table == "PAYEE_V1" && r.source_id == 50 && r.target_table == "fin_payee"));
}

/// anti-fikcia karty WI 243: náhľad so stromom príjemcov NEZAPÍŠE — bajty
/// zdroja pred a po identické, žiadne `-wal`/`-shm`/`-journal`, priamy
/// `UPDATE` zlyhá na READ_ONLY. (Rovnaká stráž ako
/// `nahlad_nezapise_db_sa_nezmeni_pred_a_po` a sesterské WI 232/233/235/237/239/241.)
#[test]
fn wi243_nahlad_s_payee_stromom_nezapise_db_sa_nezmeni_pred_a_po() {
    let dir = tmp_dir("wi243-nowrite");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "účt", 1);
        wi243_parentid_column(&conn);
        conn.execute_batch(
            "INSERT INTO PAYEE_V1 (PAYEEID, PAYEENAME, ACTIVE, PARENTID) VALUES (10, 'A', 1, -1), (11, 'A:B', 1, 10), (60, 'X', 1, 61), (61, 'Y', 1, 60);",
        )
        .expect("strom + cyklus (aj ten sa nesmie zapísať)");
        drop(conn);
    }
    let before = std::fs::read(&db).expect("bajty pred");
    let file = open(&db);
    let p = preview_mmb(&file, "wi243-6");
    drop(file);
    let after = std::fs::read(&db).expect("bajty po");
    assert_eq!(before, after, "náhľad MUSÍ nezmeniť zdroj (WI 243: žiadny zápis)");
    for suffix in ["-wal", "-shm", "-journal"] {
        assert!(
            !dir.join(format!("scaffold.mmb{suffix}")).exists(),
            "náhľad vytvoril vedľajší súbor {suffix}"
        );
    }
    let file = open(&db);
    let err = file
        .connection()
        .execute_batch("UPDATE PAYEE_V1 SET PARENTID = 0")
        .expect_err("zápis do read-only zdroja MUSÍ zlyhať");
    assert!(
        err.to_string().to_lowercase().contains("readonly"),
        "chyba zápisu musí byť SQLite READ_ONLY: {err}"
    );
    // náhľad stihol mapovať aj menovito hlásiť cyklus — a predsa nič
    // nenapísal
    assert!(p
        .map_records
        .iter()
        .any(|r| r.source_table == "PAYEE_V1" && r.source_id == 11 && r.target_table == "fin_payee"));
    assert!(p
        .errors
        .iter()
        .any(|e| e.code == "payee_parent_cycle" && e.source_table == "PAYEE_V1"));
    let after2 = std::fs::read(&db).expect("bajty po druhom náhľade");
    assert_eq!(before, after2, "druhý náhľad tiež nesmie zmeniť zdroj");
    drop(file);
}

// ===========================================================================
// WI 244 — `SPLITTRANSACTIONS_V1` (doc 1019 §3.3, §4 → `fin_txn_split`):
// súčet splitov i64 a nesúčet hlásený menovito (bez zápisu).
//
// OPÄŤ: všetky `.mmb` tu sú SYNTHETICKÉ scaffoldingy, ktoré postavil test
// sám cez rusqlite — NIE JE TO MMEX-OM VYGENEROVANÉ. WI 216: všetkých
// 8 slotov manifestu `tests/fixtures/mmex/manifest.json` je stále
// prázdnych; nič tu nefalšujeme. Testy merajú rozhodnutia mapovania:
// i64 `checked_add` (nikdy `f64`, D-35), mierka zo zdroja (nikdy tiché
// `2`, WI 222), menovité kódy (D-64) a to, že náhľad NEZAPÍŠE.
// ===========================================================================

fn wi244_split(conn: &Connection, id: i64, transid: i64, amount: f64) {
    conn.execute(
        "INSERT INTO SPLITTRANSACTIONS_V1 (SPLITTRANSID, TRANSID, CATEGID, SPLITTRANSAMOUNT) VALUES (?1, ?2, -1, ?3)",
        rusqlite::params![id, transid, amount],
    )
    .expect("split riadok");
}

fn wi244_warn<'a>(p: &'a node::modules::finance_mmex_map::MmbPreview, code: &str) -> Option<&'a String> {
    p.warnings.iter().find(|w| w.contains(code))
}

/// (karta a) prítomnosť `SPLITTRANSACTIONS_V1` je HLÁSENÁ menovito
/// `split_rows_present` s počtom riadkov — nikdy ticho preskočená.
#[test]
fn wi244_split_rows_present_hlasena_nie_ticho_preskodovana() {
    let dir = tmp_dir("wi244-present");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "účt", 1);
        add_txn(&conn, 100, 10, 50.0, "2026-01-05", None);
        wi244_split(&conn, 150, 100, 20.0);
        wi244_split(&conn, 151, 100, 30.0);
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi244-1");
    let w = wi244_warn(&p, "split_rows_present")
        .expect("prítomnosť SPLITTRANSACTIONS_V1 MUSÍ byť hlásená menovito (karta WI 244)");
    assert!(w.contains("rows=2"), "hláška musí niesť počet riadkov: {w}");
    let tc = p
        .counts
        .iter()
        .find(|c| c.source_table == "SPLITTRANSACTIONS_V1")
        .expect("TableCount SPLITTRANSACTIONS_V1");
    assert_eq!((tc.total, tc.mapped, tc.errors), (2, 2, 0));
    // zhoda 20+30 = 50 s hlavičkou → žiadny nesúčet, žiadne tiché f64
    assert!(
        wi244_warn(&p, "split_sum_mismatch").is_none(),
        "zhoda splitov s hlavičkou nesmie hlásiť nesúčet"
    );
    assert!(
        p.warnings.iter().all(|w| !w.contains("split_sum_unverified")),
        "staré f64 varovanie split_sum_unverified zaniklo (D-35; karta WI 244)"
    );
}

/// (karta c) nesúčet splitov je HLÁSENÝ menovito `split_sum_mismatch`
/// s OBOJMI sumami v minor units — presne to D-35 zakazuje tichým f64
/// zakryť. Mierka zo zdroja: EUR SCALE=100 → 2 miesta.
#[test]
fn wi244_split_sum_mismatch_hlaseny_menovite_s_oboma_sumami_minor_units() {
    let dir = tmp_dir("wi244-mismatch");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "účt", 1);
        add_txn(&conn, 100, 10, 50.0, "2026-01-05", None); // 5000 minor
        wi244_split(&conn, 150, 100, 20.0); // 2000 minor
        wi244_split(&conn, 151, 100, 25.0); // 2500 minor → súčet 4500
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi244-2");
    let w = wi244_warn(&p, "split_sum_mismatch")
        .expect("nesúčet splitov MUSÍ byť hlásený menovito split_sum_mismatch (karta WI 244)");
    assert!(w.contains("TRANSID=100"), "hláška musí niesť TRANSID: {w}");
    assert!(w.contains("4500 minor units"), "súčet splitov v minor units: {w}");
    assert!(w.contains("5000 minor units"), "suma hlavičky v minor units: {w}");
    // obe sumy idú z i64 minor units — nie z f64 (D-35): žiadna desatinná
    // tečka v oboch sumách
    assert!(!w.contains("4500.0") && !w.contains("5000.0"), "sumy musia byť i64, nie f64: {w}");
    // riadky sa mapujú ďalej — menovitá hláška NIE je tichá filtrácia
    for id in [150, 151] {
        assert!(p
            .map_records
            .iter()
            .any(|r| r.source_table == "SPLITTRANSACTIONS_V1" && r.source_id == id && r.target_table == "fin_tx_split"),
            "split id={id} sa mapuje na fin_tx_split (doc 1019 §4)");
    }
}

/// (karta c, mierka) JPY SCALE=1 → 0 desatinných miest zo ZDROJA: sumy v
/// hláške sú v minor units tej istej mierky — nikdy tiché `2` (WI 222).
#[test]
fn wi244_split_sum_mismatch_mierka_zdroja_jpy_scale_1() {
    let dir = tmp_dir("wi244-jpy");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "JPY", 1); // 0 miest — mierka zo zdroja
        add_account(&conn, 10, "jenový účt", 1);
        add_txn(&conn, 100, 10, 1000.0, "2026-01-05", None); // 1000 minor
        wi244_split(&conn, 150, 100, 600.0); // 600 minor
        wi244_split(&conn, 151, 100, 401.0); // 401 minor → súčet 1001
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi244-3");
    let w = wi244_warn(&p, "split_sum_mismatch")
        .expect("nesúčet v JPY musí byť tiež hlásený menovito");
    assert!(w.contains("1001 minor units"), "súčet pri mierke SCALE=1: {w}");
    assert!(w.contains("1000 minor units"), "hlavička pri mierke SCALE=1: {w}");
    // tichá mierka 2 by dala 100100/100000 — tie v hláške byť nesmú
    assert!(!w.contains("100100") && !w.contains("100000"), "mierka MUSÍ byť zo zdroja (SCALE=1), nie tiché 2: {w}");
}

/// (karta d) pretečenie súčtu = menovitá chyba `split_sum_overflow`
/// (i64 `checked_add`, nikdy f64; vzory `budget_split_sum_overflow`
/// WI 233, `mmex_amount_overflow` WI 223).
#[test]
fn wi244_split_sum_overflow_menovite_nikdy_f64() {
    let dir = tmp_dir("wi244-overflow");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "účt", 1);
        add_txn(&conn, 100, 10, 100.0, "2026-01-05", None);
        // 9.0e16 × 100 = 9.0e18 minor units — dva takto preriešia i64
        wi244_split(&conn, 150, 100, 9.0e16);
        wi244_split(&conn, 151, 100, 9.0e16);
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi244-4");
    let e = p
        .errors
        .iter()
        .find(|e| e.code == "split_sum_overflow" && e.source_table == "SPLITTRANSACTIONS_V1")
        .expect("pretečenie súčtu MUSÍ byť menovitý split_sum_overflow (karta WI 244)");
    assert!(e.detail.contains("checked_add"), "detail musí povedať, že sčítavam je i64 checked_add: {}", e.detail);
    let tc = p
        .counts
        .iter()
        .find(|c| c.source_table == "SPLITTRANSACTIONS_V1")
        .expect("počty SPLITTRANSACTIONS");
    assert_eq!((tc.total, tc.errors), (2, 1), "riadok s pretečením = menovitá chyba, nie ticho");
}

/// (karta b) prasknutý `TRANSID` (neexistujúci riadok `CHECKINGACCOUNT_V1`)
/// = menovitý `mmex_dangling_ref` s ID, NIE tichá filtrácia (nadväznosť
/// na WI 232 — testovaný súčet tu nesmie vzniknúť z neexistujúcej hlavičky).
#[test]
fn wi244_split_dangling_transid_hlasi_menovite_s_id() {
    let dir = tmp_dir("wi244-dangling");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "účt", 1);
        conn.execute(
            "INSERT INTO SPLITTRANSACTIONS_V1 (SPLITTRANSID, TRANSID, CATEGID, SPLITTRANSAMOUNT) VALUES (150, 999, -1, 25.0)",
            [],
        )
        .expect("split s prasknutým TRANSID");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi244-5");
    let e = p
        .errors
        .iter()
        .find(|e| e.code == "mmex_dangling_ref" && e.source_table == "SPLITTRANSACTIONS_V1")
        .expect("prasknutý TRANSID MUSÍ byť menovitý mmex_dangling_ref (karta WI 244/WI 232)");
    assert_eq!(e.source_id, 150, "chyba musí niesť ID splitu");
    assert!(e.detail.contains("999"), "detail musí niesť ID chýbajúcej transakcie: {}", e.detail);
    let tc = p
        .counts
        .iter()
        .find(|c| c.source_table == "SPLITTRANSACTIONS_V1")
        .expect("počty SPLITTRANSACTIONS");
    assert_eq!((tc.total, tc.mapped, tc.errors), (1, 0, 1));
    // prítomnosť tabuľky je aj tak hlásená — žiadne ticho
    assert!(wi244_warn(&p, "split_rows_present").is_some());
}

/// (karta e) `-1` v `CATEGID`/`SUBCATEGID` = NENASTAVENÉ, NIE dangling;
/// prasknutý `SUBCATEGID` = menovitý `mmex_dangling_ref` (starý model
/// CATEGID+SUBCATEGID, doc 1019 §2).
#[test]
fn wi244_split_minus1_categid_subcategid_nenastavene_nie_dangling() {
    let dir = tmp_dir("wi244-minus1");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "účt", 1);
        add_txn(&conn, 100, 10, 50.0, "2026-01-05", None);
        conn.execute_batch(
            "CREATE TABLE SUBCATEGORY_V1 (SUBCATEGID INTEGER PRIMARY KEY, SUBCATEGNAME TEXT, CATEGID INTEGER, ACTIVE INTEGER);
             ALTER TABLE SPLITTRANSACTIONS_V1 ADD COLUMN SUBCATEGID INTEGER;
             INSERT INTO SUBCATEGORY_V1 (SUBCATEGID, SUBCATEGNAME, CATEGID, ACTIVE) VALUES (40, 'podkategória', 20, 1);
             INSERT INTO SPLITTRANSACTIONS_V1 (SPLITTRANSID, TRANSID, CATEGID, SUBCATEGID, SPLITTRANSAMOUNT) VALUES (150, 100, -1, -1, 25.0);
             INSERT INTO SPLITTRANSACTIONS_V1 (SPLITTRANSID, TRANSID, CATEGID, SUBCATEGID, SPLITTRANSAMOUNT) VALUES (151, 100, -1, 77, 25.0);",
        )
        .expect("starý model CATEGID+SUBCATEGID (scaffolding, nie MMEX)");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi244-6");
    // -1/-1 = nenastavené → žiadna chyba pre split 150
    assert!(
        p.errors
            .iter()
            .all(|e| !(e.source_table == "SPLITTRANSACTIONS_V1" && e.source_id == 150)),
        "-1 v CATEGID/SUBCATEGID je nenastavené, NIE dangling (karta WI 244)"
    );
    // SUBCATEGID=77 mimo SUBCATEGORY_V1 = menovitý mmex_dangling_ref s ID
    let e = p
        .errors
        .iter()
        .find(|e| e.code == "mmex_dangling_ref" && e.source_id == 151)
        .expect("prasknutý SUBCATEGID MUSÍ byť menovitý mmex_dangling_ref (karta WI 244)");
    assert!(e.detail.contains("SUBCATEGID=77"), "detail musí niesť ID: {}", e.detail);
    assert!(p
        .map_records
        .iter()
        .any(|r| r.source_table == "SPLITTRANSACTIONS_V1" && r.source_id == 150 && r.target_table == "fin_tx_split"));
}

/// (karta f) kôš cez `DELETEDTIME` (D-09): riadok sa mapuje a počíta
/// v `TableCount.trash`, nikdy hard delete.
#[test]
fn wi244_split_kos_deletedtime_trash_nikdy_hard_delete() {
    let dir = tmp_dir("wi244-trash");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "účt", 1);
        add_txn(&conn, 100, 10, 25.0, "2026-01-05", None);
        conn.execute_batch(
            "ALTER TABLE SPLITTRANSACTIONS_V1 ADD COLUMN DELETEDTIME TEXT;
             INSERT INTO SPLITTRANSACTIONS_V1 (SPLITTRANSID, TRANSID, CATEGID, SPLITTRANSAMOUNT, DELETEDTIME) VALUES (150, 100, -1, 25.0, '2026-01-09 10:00:00');",
        )
        .expect("split v koši (scaffolding)");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi244-7");
    let tc = p
        .counts
        .iter()
        .find(|c| c.source_table == "SPLITTRANSACTIONS_V1")
        .expect("počty SPLITTRANSACTIONS");
    assert_eq!(tc.trash, 1, "DELETEDTIME riadok sa počíta v trash (D-36)");
    assert!(
        p.map_records
            .iter()
            .any(|r| r.source_table == "SPLITTRANSACTIONS_V1" && r.source_id == 150 && r.target_table == "fin_tx_split"),
        "riadok v koši sa MAPUJE — nikdy hard delete (D-36; karta WI 244)"
    );
    assert_eq!((tc.total, tc.mapped, tc.errors), (1, 1, 0));
}

/// (karta c, WI 222) nezistená mierka účtu = menovité
/// `split_scale_unknown` — súčet sa neprevedie, nikdy tiché `2`.
#[test]
fn wi244_split_scale_unknown_nikdy_tiche_2() {
    let dir = tmp_dir("wi244-scales");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_account(&conn, 10, "účt bez meny", 99); // CURRENCYID 99 neexistuje
        add_txn(&conn, 100, 10, 50.0, "2026-01-05", None);
        wi244_split(&conn, 150, 100, 20.0);
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi244-8");
    assert!(
        wi244_warn(&p, "split_scale_unknown").is_some(),
        "nezistená mierka MUSÍ byť menovitá split_scale_unknown (karta WI 244; WI 222)"
    );
    assert!(
        p.errors
            .iter()
            .any(|e| e.code == "mmex_currency_missing" && e.source_table == "CHECKINGACCOUNT_V1"),
        "transakcia bez meny hlásí mmex_currency_missing (WI 223) — nie tichú 2"
    );
    // žiadny f64 súčet, žiadne tiché prevody: split_sum_mismatch bez
    // minor units nesmie vzniknúť
    assert!(wi244_warn(&p, "split_sum_mismatch").is_none());
}

/// anti-fikcia karty WI 244: náhľad so splitmi NEZAPÍŠE — bajty zdroja
/// pred a po identické, žiadne `-wal`/`-shm`/`-journal`, priamy `UPDATE`
/// zlyhá na READ_ONLY. (Rovnaká stráž ako
/// `nahlad_nezapise_db_sa_nezmeni_pred_a_po` a sesterské WI 232/233/235/237/239/241/243.)
#[test]
fn wi244_nahlad_s_splitmi_nezapise_db_sa_nezmeni_pred_a_po() {
    let dir = tmp_dir("wi244-nowrite");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "účt", 1);
        add_txn(&conn, 100, 10, 50.0, "2026-01-05", None);
        conn.execute_batch(
            "ALTER TABLE SPLITTRANSACTIONS_V1 ADD COLUMN DELETEDTIME TEXT;
             INSERT INTO SPLITTRANSACTIONS_V1 (SPLITTRANSID, TRANSID, CATEGID, SPLITTRANSAMOUNT, DELETEDTIME) VALUES (150, 100, -1, 20.0, NULL);
             INSERT INTO SPLITTRANSACTIONS_V1 (SPLITTRANSID, TRANSID, CATEGID, SPLITTRANSAMOUNT, DELETEDTIME) VALUES (151, 100, -1, 25.0, NULL);
             INSERT INTO SPLITTRANSACTIONS_V1 (SPLITTRANSID, TRANSID, CATEGID, SPLITTRANSAMOUNT, DELETEDTIME) VALUES (152, 999, -1, 5.0, '2026-01-09 10:00:00');",
        )
        .expect("splity: nesúčet + prasknutý TRANSID + kôš (scaffolding, nie MMEX)");
        drop(conn);
    }
    let before = std::fs::read(&db).expect("bajty pred");
    let file = open(&db);
    let p = preview_mmb(&file, "wi244-9");
    drop(file);
    let after = std::fs::read(&db).expect("bajty po");
    assert_eq!(before, after, "náhľad MUSÍ nezmeniť zdroj (WI 244: žiadny zápis)");
    for suffix in ["-wal", "-shm", "-journal"] {
        assert!(
            !dir.join(format!("scaffold.mmb{suffix}")).exists(),
            "náhľad vytvoril vedľajší súbor {suffix}"
        );
    }
    let file = open(&db);
    let err = file
        .connection()
        .execute_batch("UPDATE SPLITTRANSACTIONS_V1 SET SPLITTRANSAMOUNT = 0")
        .expect_err("zápis do read-only zdroja MUSÍ zlyhať");
    assert!(
        err.to_string().to_lowercase().contains("readonly"),
        "chyba zápisu musí byť SQLite READ_ONLY: {err}"
    );
    // náhľad stihol menovito hlásiť nesúčet aj prasknutý TRANSID — a
    // predsa nič nenapísal
    assert!(wi244_warn(&p, "split_sum_mismatch").is_some());
    assert!(p
        .errors
        .iter()
        .any(|e| e.code == "mmex_dangling_ref" && e.source_table == "SPLITTRANSACTIONS_V1"));
    let after2 = std::fs::read(&db).expect("bajty po druhom náhľade");
    assert_eq!(before, after2, "druhý náhľad tiež nesmie zmeniť zdroj");
    drop(file);
}

// ===========================================================================
// WI 246 — `TRANSLINK_V1` ako PÁROVÝ PRENOS (doc 1019 §3.14, §4 →
// `fin_txn_link`): prítomnosť hlásená POČTOM, prasknutý koniec menovito
// s ID, sumy oboch strán v i64 `|minor|` a kôš v `TableCount.trash`.
//
// OPÄŤ: všetky `.mmb` tu sú SYNTHETICKÉ scaffoldingy, ktoré postavil test
// sám cez rusqlite — NIE JE TO MMEX-OM VYGENEROVANÉ. WI 216: všetkých
// 8 slotov manifestu `tests/fixtures/mmex/manifest.json` je stále
// prázdnych; nič tu nefalšujeme. Testy merajú rozhodnutia mapovania:
// menovité kódy (D-64), i64 minor units (nikdy `f64`, D-35), mierka VŽDY
// zo zdroja (nikdy tiché `2`, WI 222) a to, že náhľad NEZAPÍŠE.
// ===========================================================================

/// Zdroj so `TRANSLINK_V1` v tvare PÁROVÉHO PRENOSU. MMEX píše stĺpce
/// `TransID`/`ToTransID` s veľkým T — zámerne ich nechávam v mixed-case,
/// lebo náhľad ich MUSÍ nájsť bez ohľadu na veľkosť písmen (`col_idx`).
/// Schéma je SYNTHETICKÝ scaffolding, NIE MMEX fixtura (WI 216).
#[rustfmt::skip]
fn wi246_pair_schema(conn: &Connection) {
    conn.execute_batch(
        "DROP TABLE TRANSLINK_V1;
         CREATE TABLE TRANSLINK_V1 (TRANSLINKID INTEGER PRIMARY KEY, TransID INTEGER, ToTransID INTEGER, DELETEDTIME TEXT);",
    )
    .expect("TRANSLINK_V1 v tvare párového prenosu (scaffolding, nie MMEX)");
}

/// Jeden TRANSLINK riadok definuje pár NARAZ (karta WI 246): `TransID` ↔
/// `ToTransID`. `deleted` = `DELETEDTIME` (kôš, D-09).
fn wi246_link(conn: &Connection, id: i64, a: i64, b: i64, deleted: Option<&str>) {
    conn.execute(
        "INSERT INTO TRANSLINK_V1 (TRANSLINKID, TransID, ToTransID, DELETEDTIME) VALUES (?1, ?2, ?3, ?4)",
        rusqlite::params![id, a, b, deleted],
    )
    .expect("riadok TRANSLINK_V1 (párový prenos)");
}

/// Transfer: jednu stranu má zápornú (doc 1019 §3.2) — práve preto sa
/// sumy oboch strán porovnávajú v `|minor|`.
fn wi246_txn(conn: &Connection, id: i64, account: i64, amount: f64) {
    conn.execute(
        "INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, CATEGID, TRANSDATE, DELETEDTIME) VALUES (?1, ?2, -1, -1, 'Transfer', ?3, ?3, '', -1, '2026-01-05', NULL)",
        rusqlite::params![id, account, amount],
    )
    .expect("transfer");
}

fn wi246_warn<'a>(p: &'a node::modules::finance_mmex_map::MmbPreview, code: &str) -> Option<&'a String> {
    p.warnings.iter().find(|w| w.contains(code))
}

fn wi246_count(p: &node::modules::finance_mmex_map::MmbPreview) -> &node::modules::finance_mmex_map::TableCount {
    p.counts
        .iter()
        .find(|c| c.source_table == "TRANSLINK_V1")
        .expect("TableCount TRANSLINK_V1")
}

fn wi246_tl_errors(p: &node::modules::finance_mmex_map::MmbPreview) -> Vec<(&'static str, i64, String)> {
    p.errors
        .iter()
        .filter(|e| e.source_table == "TRANSLINK_V1")
        .map(|e| (e.code, e.source_id, e.detail.clone()))
        .collect()
}

/// (karta a) prítomnosť `TRANSLINK_V1` je HLÁSENÁ menovito
/// `translink_rows_present` s POČTOM riadkov — nikdy ticho preskočená
/// (vzor `split_rows_present` WI 244). Zároveň: pár bez `CHECKINGACCOUNTID`
/// NESMIE dostať chybu na stĺpec, ktorý v tomto tvare nemá zmysel, a
/// zrkadlový pár (A→B, B→A) sa neduplikuje.
#[test]
fn wi246_translink_rows_present_hlasena_poctom() {
    let dir = tmp_dir("wi246-present");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_currency(&conn, 2, "JPY", 1);
        add_account(&conn, 10, "EUR účet", 1);
        add_account(&conn, 11, "JPY účet", 2);
        wi246_txn(&conn, 100, 10, -10.0);
        wi246_txn(&conn, 101, 11, 1000.0);
        wi246_pair_schema(&conn);
        wi246_link(&conn, 200, 100, 101, None);
        wi246_link(&conn, 201, 101, 100, None);
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi246-1");
    let w = wi246_warn(&p, "translink_rows_present")
        .expect("prítomnosť TRANSLINK_V1 MUSÍ byť hlásená menovito (karta WI 246)");
    assert!(w.contains("rows=2"), "hláška musí niesť počet riadkov: {w}");
    let tc = wi246_count(&p);
    assert_eq!((tc.total, tc.mapped, tc.errors, tc.trash), (2, 2, 0, 0));
    // tvar páru: žiadna fikcia o prasknutom viazaní
    assert!(
        wi246_tl_errors(&p).is_empty(),
        "párový riadok bez CHECKINGACCOUNTID nesmie dostať cudziu chybu: {:?}",
        wi246_tl_errors(&p)
    );
    // zrkadlený pár je ten istý link (karta: A→B == B→A) — per-riadok
    // kontrola stačí a |minor| oboch strán sedia (1000 vs 1000)
    assert!(
        wi246_warn(&p, "translink_amount_mismatch").is_none(),
        "zrkadlený pár so zhodnými |minor| nesmie hlásiť nesúhlas: {:?}",
        p.warnings
    );
}

/// (karta b) prasknutý `TransID` (999) = menovitá chyba `mmex_dangling_ref`
/// **s ID** a pomenovaným stĺpcom (vzor WI 232/244, D-64) — NIE tichá
/// filtrácia. Riadok sa nemapuje.
#[test]
fn wi246_dangling_transid_hlasi_menovite_s_id() {
    let dir = tmp_dir("wi246-dangling");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_currency(&conn, 2, "JPY", 1);
        add_account(&conn, 10, "EUR účet", 1);
        add_account(&conn, 11, "JPY účet", 2);
        wi246_txn(&conn, 100, 10, -10.0);
        wi246_txn(&conn, 101, 11, 1000.0);
        wi246_pair_schema(&conn);
        wi246_link(&conn, 200, 999, 101, None);
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi246-2");
    let errs = wi246_tl_errors(&p);
    assert_eq!(
        errs.len(),
        1,
        "prasknutý koniec páru = práve jedna menovitá chyba (karta WI 246): {errs:?}"
    );
    let (code, source_id, detail) = &errs[0];
    assert_eq!(*code, "mmex_dangling_ref");
    assert_eq!(*source_id, 200, "chyba musí niesť ID riadku TRANSLINK_V1");
    assert!(detail.contains("999"), "detail MUSÍ niesť ID konca: {detail}");
    assert!(detail.contains("TransID"), "detail MUSÍ pomenovať stĺpec: {detail}");
    let tc = wi246_count(&p);
    assert_eq!((tc.total, tc.mapped, tc.errors), (1, 0, 1));
    // prasknutý koniec sa neporovnáva ticho — riadok je v chybe
    assert!(wi246_warn(&p, "translink_amount_mismatch").is_none());
}

/// (karta b) osirotený pár `TransID == ToTransID` = menovité varovanie
/// `translink_self_pair`; nie je to prasknutá referencia, riadok sa mapuje.
#[test]
fn wi246_self_pair_hlaseny_menovite() {
    let dir = tmp_dir("wi246-selfpair");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "EUR účet", 1);
        wi246_txn(&conn, 100, 10, -10.0);
        wi246_pair_schema(&conn);
        wi246_link(&conn, 200, 100, 100, None);
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi246-3");
    let w = wi246_warn(&p, "translink_self_pair")
        .expect("link na seba MUSÍ byť menovitý translink_self_pair (karta WI 246)");
    assert!(w.contains("id=200") && w.contains("100"), "hláška musí niesť ID linku aj koniec: {w}");
    let tc = wi246_count(&p);
    assert_eq!((tc.total, tc.mapped, tc.errors), (1, 1, 0));
    assert!(wi246_warn(&p, "translink_amount_mismatch").is_none());
}

/// (karta c) nesúhlas `|minor(A)|` vs `|minor(B)|` je HLÁSENÝ menovito
/// `translink_amount_mismatch` s OBOJMI sumami v minor units. Mierka
/// každého konca zo zdroja: EUR SCALE=100 → 2 miesta, JPY SCALE=1 → 0
/// miest. Transfer má jednu stranu zápornú → porovnávame absolútne hodnoty.
#[test]
fn wi246_amount_mismatch_hlaseny_s_oboma_sumami_minor_units() {
    let dir = tmp_dir("wi246-mismatch");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_currency(&conn, 2, "JPY", 1);
        add_account(&conn, 10, "EUR účet", 1);
        add_account(&conn, 11, "JPY účet", 2);
        wi246_txn(&conn, 100, 10, -10.0); // EUR → 1000 minor
        wi246_txn(&conn, 101, 11, 10.0); // JPY  →   10 minor
        wi246_pair_schema(&conn);
        wi246_link(&conn, 200, 100, 101, None);
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi246-4");
    let w = wi246_warn(&p, "translink_amount_mismatch")
        .expect("nesúhlas |minor| oboch strán MUSÍ byť menovitý (karta WI 246)");
    assert!(
        w.contains("A id=100 minor=1000") && w.contains("B id=101 minor=10 —"),
        "varovanie musí niesť OBE sumy v minor units aj ID oboch koncov: {w}"
    );
    assert!(w.contains("mierka zo zdroja"), "hláška musí povedať, odkiaľ je mierka: {w}");
    // nesúhlas je VAROVANIE, nie chyba — riadok sa mapuje
    let tc = wi246_count(&p);
    assert_eq!((tc.total, tc.mapped, tc.errors), (1, 1, 0));
}

/// NEGATÍVNA KONTROLA (karta: test nesmie byť vakuum): dve RÔZNE mierky
/// zo zdroja, `|minor|` sa ZHODUJE → žiadny `translink_amount_mismatch`.
/// -10.00 EUR (SCALE=100 → 2 miesta) = 1000 minor, 1000 JPY (SCALE=1 →
/// 0 miest) = 1000 minor. S tichou mierkou `2` by JPY koniec bol
/// 100 000 minor a nesúhlas by vznikol z našej fikcie, nie zo zdroja —
/// tento test je dôvod, preho je predchádzajúci test zmysluplný.
#[test]
fn wi246_amount_match_mierka_zdroja_ziadny_mismatch() {
    let dir = tmp_dir("wi246-match");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_currency(&conn, 2, "JPY", 1);
        add_account(&conn, 10, "EUR účet", 1);
        add_account(&conn, 11, "JPY účet", 2);
        wi246_txn(&conn, 100, 10, -10.0); // EUR → 1000 minor
        wi246_txn(&conn, 101, 11, 1000.0); // JPY → 1000 minor
        wi246_pair_schema(&conn);
        wi246_link(&conn, 200, 100, 101, None);
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi246-5");
    assert!(
        wi246_warn(&p, "translink_amount_mismatch").is_none(),
        "zhoda |minor| po dvoch rôznych mierkach zo zdroja NESMIE hlásiť nesúhlas: {:?}",
        p.warnings
    );
    assert!(wi246_warn(&p, "translink_scale_unknown").is_none());
    let tc = wi246_count(&p);
    assert_eq!((tc.total, tc.mapped, tc.errors), (1, 1, 0));
}

/// (karta c) nezistená mierka jedného konca = menovité
/// `translink_scale_unknown` RAZ ZA LINK — nikdy tiché `2` (WI 222).
/// Bez mierky sa nesmie porovnávať ani tváriť, že súhlasí.
#[test]
fn wi246_scale_unknown_hlaseny_nikdy_tiche_2() {
    let dir = tmp_dir("wi246-scale");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "EUR účet", 1);
        // CURRENCYID=99 nie je v CURRENCYFORMATS_V1 → mierka nie je zistená
        add_account(&conn, 11, "účet bez meny", 99);
        wi246_txn(&conn, 100, 10, -10.0);
        wi246_txn(&conn, 101, 11, 1000.0);
        wi246_pair_schema(&conn);
        wi246_link(&conn, 200, 100, 101, None);
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi246-6");
    let w = wi246_warn(&p, "translink_scale_unknown")
        .expect("nezistená mierka MUSÍ byť menovitá translink_scale_unknown (karta WI 246; WI 222)");
    assert!(w.contains("id=200") && w.contains("B id=101"), "hláška musí pomenovať link aj koniec bez mierky: {w}");
    assert_eq!(
        p.warnings.iter().filter(|w| w.contains("translink_scale_unknown")).count(),
        1,
        "raz za link — varovanie sa nesmie opakovať"
    );
    assert!(
        wi246_warn(&p, "translink_amount_mismatch").is_none(),
        "bez mierky sa NESMIE porovnávať tichým `2` (WI 222)"
    );
    // účet aj transakcia hlásia vlastnú menovitú chybu — náhľad netvrdí,
    // že by prevod prebehol
    assert!(p
        .errors
        .iter()
        .any(|e| e.code == "mmex_currency_missing" && e.source_table == "ACCOUNTLIST_V1"));
    assert!(p
        .errors
        .iter()
        .any(|e| e.code == "mmex_currency_missing" && e.source_table == "CHECKINGACCOUNT_V1"));
}

/// (karta c) koniec bez zmapovanej sumy (jeho riadok `CHECKINGACCOUNT_V1`
/// hlásí vlastnú chybu) = menovité `translink_amount_unreadable`, NIE
/// ticho a NIE falošný nesúhlas (vzor `split_sum_header_unreadable` WI 244).
#[test]
fn wi246_amount_unreadable_hlaseny_nie_ticho() {
    let dir = tmp_dir("wi246-unreadable");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_currency(&conn, 2, "JPY", 1);
        add_account(&conn, 10, "EUR účet", 1);
        add_account(&conn, 11, "JPY účet", 2);
        wi246_txn(&conn, 100, 10, -10.0);
        // TRANSAMOUNT NULL → riadok hlásí mmex_amount_unreadable
        conn.execute(
            "INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, CATEGID, TRANSDATE, DELETEDTIME) VALUES (101, 11, -1, -1, 'Transfer', NULL, NULL, '', -1, '2026-01-05', NULL)",
            [],
        )
        .expect("transfer bez sumy");
        wi246_pair_schema(&conn);
        wi246_link(&conn, 200, 100, 101, None);
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi246-7");
    let w = wi246_warn(&p, "translink_amount_unreadable")
        .expect("koniec bez sumy MUSÍ byť menovitý translink_amount_unreadable (karta WI 246)");
    assert!(w.contains("A id=100 s sumou") && w.contains("B id=101 bez sumy"), "hláška musí povedať, ktorý koniec nemá sumu: {w}");
    assert!(
        wi246_warn(&p, "translink_amount_mismatch").is_none(),
        "nesmie vzniknúť falošný nesúhlas z chýbajúcej sumy: {:?}",
        p.warnings
    );
    assert!(p
        .errors
        .iter()
        .any(|e| e.code == "mmex_amount_unreadable" && e.source_table == "CHECKINGACCOUNT_V1"));
}

/// (karta d) `DELETEDTIME` na `TRANSLINK_V1` (doc §3.14 ho neuvádza →
/// schema-tolerantné) → počíta sa v `TableCount.trash` a riadok sa
/// MAPUJE — nikdy hard delete (D-09).
#[test]
fn wi246_kos_deletedtime_v_trash_riadok_mapovany() {
    let dir = tmp_dir("wi246-trash");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_currency(&conn, 2, "JPY", 1);
        add_account(&conn, 10, "EUR účet", 1);
        add_account(&conn, 11, "JPY účet", 2);
        wi246_txn(&conn, 100, 10, -10.0);
        wi246_txn(&conn, 101, 11, 1000.0);
        wi246_pair_schema(&conn);
        wi246_link(&conn, 200, 100, 101, None);
        wi246_link(&conn, 201, 100, 101, Some("2026-02-01 10:00:00"));
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi246-8");
    let tc = wi246_count(&p);
    assert_eq!(
        (tc.total, tc.mapped, tc.errors, tc.trash),
        (2, 2, 0, 1),
        "kôš sa počíta v `trash` a riadok sa MAPUJE (D-36; karta WI 246)"
    );
    assert!(p
        .map_records
        .iter()
        .any(|r| r.source_table == "TRANSLINK_V1" && r.source_id == 201));
    let w = wi246_warn(&p, "translink_rows_present").expect("prítomnosť hlásená počtom");
    assert!(w.contains("rows=2"), "počet hlásený varovaním: {w}");
}

/// anti-fikcia karty WI 246: náhľad s párovými prenosmi NEZAPÍŠE — bajty
/// zdroja pred a po identické, žiadne `-wal`/`-shm`/`-journal`, priamy
/// `UPDATE` zlyhá na READ_ONLY. (Rovnaká stráž ako
/// `nahlad_nezapise_db_sa_nezmeni_pred_a_po` a sesterské WI 232/233/235/237/239/241/243/244.)
#[test]
fn wi246_nahlad_s_prenosmi_nezapise_db_sa_nezmeni_pred_a_po() {
    let dir = tmp_dir("wi246-nowrite");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_currency(&conn, 2, "JPY", 1);
        add_account(&conn, 10, "EUR účet", 1);
        add_account(&conn, 11, "JPY účet", 2);
        wi246_txn(&conn, 100, 10, -10.0);
        wi246_txn(&conn, 101, 11, 10.0);
        wi246_pair_schema(&conn);
        wi246_link(&conn, 200, 100, 101, None);
        wi246_link(&conn, 201, 999, 101, Some("2026-02-01 10:00:00"));
        drop(conn);
    }
    let before = std::fs::read(&db).expect("bajty pred");
    let file = open(&db);
    let p = preview_mmb(&file, "wi246-9");
    drop(file);
    let after = std::fs::read(&db).expect("bajty po");
    assert_eq!(before, after, "náhľad MUSÍ nezmeniť zdroj (WI 246: žiadny zápis)");
    for suffix in ["-wal", "-shm", "-journal"] {
        assert!(
            !dir.join(format!("scaffold.mmb{suffix}")).exists(),
            "náhľad vytvoril vedľajší súbor {suffix}"
        );
    }
    let file = open(&db);
    let err = file
        .connection()
        .execute_batch("UPDATE TRANSLINK_V1 SET ToTransID = 0")
        .expect_err("zápis do read-only zdroja MUSÍ zlyhať");
    assert!(
        err.to_string().to_lowercase().contains("readonly"),
        "chyba zápisu musí byť SQLite READ_ONLY: {err}"
    );
    // náhľad stihol menovito hlásiť nesúhlas aj prasknutý koniec — a
    // predsa nič nenapísal
    assert!(wi246_warn(&p, "translink_amount_mismatch").is_some());
    assert!(p
        .errors
        .iter()
        .any(|e| e.code == "mmex_dangling_ref" && e.source_table == "TRANSLINK_V1"));
    let after2 = std::fs::read(&db).expect("bajty po druhom náhľade");
    assert_eq!(before, after2, "druhý náhľad tiež nesmie zmeniť zdroj");
    drop(file);
}

// WI 247 — `ACCOUNTLIST_V1` (doc 1019 §3.1/§3.2/§3.8, §4 → `fin_account`):
// `INITIALBAL` v i64 minor units a `STATUS`/`ACCOUNTTYPE` menovito (bez
// zápisu).
//
// OPÄŤ: všetky `.mmb` tu sú SYNTHETICKÉ scaffoldingy, ktoré postavil test
// sám cez rusqlite — NIE JE TO MMEX-OM VYGENEROVANÉ. WI 216: všetkých
// 8 slotov manifestu `tests/fixtures/mmex/manifest.json` je stále
// prázdnych; nič tu nefalšujeme. ⚠ otázky docu (presné kľúče INFOTABLE
// `DEFAULTACCOUNTID`/`DEFAULTCURRENCYID`, uloženie vlastných typov 1.9.3,
// STATUS účtu vs. skratky STATUS transakcie) sa na scaffoldingu merať
// nedajú — testy merajú rozhodnutia mapovania: i64 minor units s mierkou
// zdroja (nikdy `f64`, nikdy tiché `2` — D-35/WI 222), menovité kódy
// s hodnotou (D-64) a to, že náhľad NEZAPÍŠE.
// ===========================================================================

const WI247_MARKER_ONLINE: &str = "wi247-online-tajny-retazec-nepreniest";

fn wi247_account(
    conn: &Connection,
    id: i64,
    name: &str,
    account_type: &str,
    status: &str,
    currency: i64,
    initialbal: Option<f64>,
) {
    conn.execute(
        "INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, CURRENCYID, INITIALBAL) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        rusqlite::params![id, name, account_type, status, currency, initialbal],
    )
    .expect("účet WI 247");
}

fn wi247_head(
    p: &node::modules::finance_mmex_map::MmbPreview,
    id: i64,
) -> Option<&node::modules::finance_mmex_map::AccountHead> {
    p.account_heads.iter().find(|h| h.source_id == id)
}

fn wi247_warn<'a>(
    p: &'a node::modules::finance_mmex_map::MmbPreview,
    code: &str,
) -> Option<&'a String> {
    p.warnings.iter().find(|w| w.contains(code))
}

/// (karta a, povinná dôkazová úloha) `INITIALBAL` sa prevádza na minor
/// units MENOVITO s mierkou zdroja — JPY `SCALE=1` (0 miest) vs. EUR
/// `SCALE=100` (2 miesta), nikdy zaokrúhlené na tiché 2 desatinné miesta
/// (WI 222) a nikdy `f64` vo výraze (D-35). Vzory:
/// `mierka_zdroja_jpy_scale_1_a_czk_scale_100` (WI 223),
/// `wi244_split_sum_mismatch_mierka_zdroja_jpy_scale_1` (WI 244).
#[test]
fn wi247_initialbal_minor_units_mierka_zdroja_jpy_scale_1_vs_eur_scale_100() {
    let dir = tmp_dir("wi247-scale");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100); // 2 miesta — mierka zo zdroja
        add_currency(&conn, 2, "JPY", 1); // 0 miest — mierka zo zdroja
        wi247_account(&conn, 10, "euro účet", "Checking", "Open", 1, Some(1234.56));
        wi247_account(&conn, 11, "jenový účet", "Cash", "Open", 2, Some(1234.5));
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi247-1");
    // EUR SCALE=100 → 123456 minor units (centy)
    assert_eq!(
        wi247_head(&p, 10).expect("hlavička 10").initialbal_minor,
        Some(123_456),
        "EUR scale 100 → 2 miesta zo zdroja (doc 1019 §3.7)"
    );
    // JPY SCALE=1 → 1235 minor units (celé jeny, half away from zero)
    assert_eq!(
        wi247_head(&p, 11).expect("hlavička 11").initialbal_minor,
        Some(1_235),
        "JPY scale 1 → 0 miest zo zdroja, nie tiché 2"
    );
    // tiché mierky zakázané: JPY by tichým 2 dal 123450, EUR by tichým 0
    // dal 1235 — ani jedna hodnota nesmie vystúpiť z prevodu
    assert_ne!(
        wi247_head(&p, 11).unwrap().initialbal_minor,
        Some(123_450),
        "tichá mierka 2 zakázaná (WI 222; karta WI 247)"
    );
    assert_ne!(
        wi247_head(&p, 10).unwrap().initialbal_minor,
        Some(1_235),
        "tichá mierka 0 zakázaná (mierka vždy zo zdroja)"
    );
    // zaokrúhlenie 1234.5 → 1235 (JPY) je položkou reportu doslovne
    // (WI 223); EUR 1234.56 je presných — žiadne zaokrúhlenie
    let r = p
        .roundings
        .iter()
        .find(|r| r.source_table == "ACCOUNTLIST_V1" && r.source_id == 11)
        .expect("zaokrúhlenie INITIALBAL JPY MUSÍ byť v reporte (doc 1019 §3)");
    assert_eq!(
        (r.column, r.minor_units, r.delta_e6),
        ("INITIALBAL", 1_235, 500_000),
        "report nesie stĺpec, minor units a delta (WI 223)"
    );
    assert!(r.raw.contains("1234.5"), "surová hodnota v reporte: {:?}", r.raw);
    assert!(
        !p.roundings
            .iter()
            .any(|r| r.source_table == "ACCOUNTLIST_V1" && r.source_id == 10),
        "presná EUR hodnota nie je zaokrúhlenie"
    );
}

/// (karta b, povinná dôkazová úloha) NEZNÁME `STATUS`/`ACCOUNTTYPE` sú
/// HLÁSENÉ menovito s hodnotou — `account_status_unknown` /
/// `account_type_unknown` — NIE ticho nahradené predvoleným typom (D-64).
/// Skratky `""`/R/V/F/D patria transakcii (doc §3.2 ⚠), nie účtu (§3.1 =
/// Open/Closed) — aj nečakaná skratka na účte je hlásená s hodnotou.
#[test]
fn wi247_nezname_status_a_accounttype_hlasene_menovite_s_hodnotou() {
    let dir = tmp_dir("wi247-named");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        wi247_account(&conn, 20, "cudzie", "Crypto Wallet", "R", 1, Some(10.0));
        wi247_account(&conn, 21, "známy", "Checking", "Open", 1, Some(10.0));
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi247-2");
    let wt = wi247_warn(&p, "account_type_unknown")
        .expect("neznámy ACCOUNTTYPE MUSÍ byť hlásený menovito (karta WI 247)");
    assert!(wt.contains("Crypto Wallet"), "hláška musí niesť hodnotu: {wt}");
    assert!(wt.contains("id=20"), "hláška musí niesť id riadku: {wt}");
    let ws = wi247_warn(&p, "account_status_unknown")
        .expect("neznámy STATUS MUSÍ byť hlásený menovito (karta WI 247)");
    assert!(ws.contains("'R'"), "hláška musí niesť hodnotu skratky: {ws}");
    // hlavička: None = žiadny tichý predvolený typ/stav
    let h20 = wi247_head(&p, 20).expect("hlavička 20");
    assert_eq!(h20.account_type, None, "neznámy typ sa NESMIE ticho nahradiť predvoleným (karta WI 247)");
    assert_eq!(h20.account_status, None, "neznámy stav sa NESMIE ticho nahradiť predvoleným (karta WI 247)");
    // známy účet: menovité názvy, žiadne varovanie
    let h21 = wi247_head(&p, 21).expect("hlavička 21");
    assert_eq!(h21.account_type, Some("checking"), "známy kód → menovitý názov (doc §3.1)");
    assert_eq!(h21.account_status, Some("open"), "známy kód → menovitý názov (doc §3.1)");
    assert_eq!(
        p.warnings.iter().filter(|w| w.contains("account_type_unknown")).count(),
        1,
        "varovanie len pre neznámy kód, nie pre známy"
    );
    assert_eq!(
        p.warnings.iter().filter(|w| w.contains("account_status_unknown")).count(),
        1,
        "varovanie len pre neznámy kód, nie pre známy"
    );
    // účet sa mapuje ďalej — menovitá hláška NIE je tichá filtrácia
    assert!(p
        .map_records
        .iter()
        .any(|r| r.source_table == "ACCOUNTLIST_V1" && r.source_id == 20 && r.target_table == "fin_account"),
        "účet s neznámym typom sa mapuje na fin_account (doc 1019 §4)");
}

/// (karta a) účet bez čitateľnej mierky = menovitá chyba
/// `account_initialbal_scale_missing` (vzor `mmex_currency_missing`),
/// NIE tiché `2` (WI 222); WI 223 `mmex_currency_missing` zostáva.
#[test]
fn wi247_initialbal_bez_mierky_menovite_scale_missing_nie_tiche_2() {
    let dir = tmp_dir("wi247-noscale");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        // CURRENCYID=999 v CURRENCYFORMATS_V1 NIE JE → mierka nezistená
        wi247_account(&conn, 30, "bez mierky", "Checking", "Open", 999, Some(50.0));
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi247-3");
    let e = p
        .errors
        .iter()
        .find(|e| e.code == "account_initialbal_scale_missing" && e.source_id == 30)
        .expect("účet bez čitateľnej mierky MUSÍ byť menovitý account_initialbal_scale_missing (karta WI 247)");
    assert!(
        e.detail.contains("tichá mierka 2 je zakázaná"),
        "detail musí vylúčiť tichú mierku: {}",
        e.detail
    );
    assert_eq!(
        wi247_head(&p, 30).expect("hlavička 30").initialbal_minor,
        None,
        "bez mierky žiadny prevod — nie tichých 5000 minor units"
    );
    // WI 223 nezmenené: prasknutý CURRENCYID je stále mmex_currency_missing
    assert!(p
        .errors
        .iter()
        .any(|e| e.code == "mmex_currency_missing" && e.source_id == 30),
        "mmex_currency_missing z WI 223 musí zostať");
    // žiadne zaokrúhlenie ani tichá hodnota 50.0 × 10² = 5000
    assert!(!p.roundings.iter().any(|r| r.source_id == 30));
    let tc = p
        .counts
        .iter()
        .find(|c| c.source_table == "ACCOUNTLIST_V1")
        .expect("TableCount ACCOUNTLIST_V1");
    assert_eq!((tc.total, tc.mapped, tc.errors), (1, 1, 1), "riadok sa mapuje, chyba je menovitá");
}

/// (karta a) hodnota mimo i64 minor units = menovitá chyba
/// `mmex_amount_overflow` (vzor WI 223), nikdy tiché orezanie, nikdy f64
/// záchrana (D-35).
#[test]
fn wi247_initialbal_overflow_menovite_mmex_amount_overflow() {
    let dir = tmp_dir("wi247-overflow");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        // 9.3e16 × 100 = 9.3e18 > i64::MAX (9.22e18)
        wi247_account(&conn, 40, "obor účet", "Checking", "Open", 1, Some(9.3e16));
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi247-4");
    let e = p
        .errors
        .iter()
        .find(|e| e.code == "mmex_amount_overflow" && e.source_id == 40)
        .expect("mimo rozsahu i64 MUSÍ byť menovitý mmex_amount_overflow (karta WI 247)");
    assert!(e.detail.contains("i64"), "detail hovorí o i64 minor units: {}", e.detail);
    assert_eq!(
        wi247_head(&p, 40).expect("hlavička 40").initialbal_minor,
        None,
        "pretečenie = žiadna hodnota, nie tiché orezanie"
    );
    assert!(!p.roundings.iter().any(|r| r.source_id == 40));
}

/// (karta c) `DEFAULTACCOUNTID`/`DEFAULTCURRENCYID` z `INFOTABLE_V1` sa
/// hlásia menovito `infotable_default_account` / `infotable_default_currency`
/// a prasknutý ukazovateľ = `mmex_dangling_ref` s ID (D-64); `-1` =
/// nevyplnené (doc §3), NIE dangling. Názvy kľúčov sú ⚠ (doc §3.8, WI 216
/// bez fixtúry) — hlásime, čo zdroj obsahuje.
#[test]
fn wi247_infotable_defaults_hlasene_menovite_a_dangling_ref_s_id() {
    // A) prasknutý DEFAULTACCOUNTID + platný DEFAULTCURRENCYID
    let dir = tmp_dir("wi247-infotable");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "účt", 1);
        info(&conn, "DEFAULTACCOUNTID", "77"); // 77 nie je v ACCOUNTLIST_V1
        info(&conn, "DEFAULTCURRENCYID", "1"); // 1 existuje
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi247-5a");
    let w = wi247_warn(&p, "infotable_default_account")
        .expect("DEFAULTACCOUNTID sa MUSÍ hlásiť menovito (karta WI 247)");
    assert!(w.contains("77"), "hláška nesie ID: {w}");
    assert!(
        wi247_warn(&p, "infotable_default_currency").is_some(),
        "DEFAULTCURRENCYID sa hlási menovito (karta WI 247)"
    );
    let e = p
        .errors
        .iter()
        .find(|e| e.code == "mmex_dangling_ref" && e.source_table == "INFOTABLE_V1")
        .expect("neexistujúci účet = menovitý mmex_dangling_ref s ID (karta WI 247)");
    assert!(e.detail.contains("DEFAULTACCOUNTID=77"), "detail nesie ID: {}", e.detail);
    assert!(
        !p.errors
            .iter()
            .any(|e| e.code == "mmex_dangling_ref" && e.detail.contains("DEFAULTCURRENCYID")),
        "platný DEFAULTCURRENCYID nesmie hlásiť dangling"
    );
    drop(file);
    // B) -1 = nevyplnené (doc 1019 §3), NIE dangling
    let dir2 = tmp_dir("wi247-infotable-minus1");
    let db2 = dir2.join("scaffold.mmb");
    scaffold_db(&db2);
    {
        let conn = Connection::open(&db2).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "účt", 1);
        info(&conn, "DEFAULTACCOUNTID", "-1");
        drop(conn);
    }
    let file2 = open(&db2);
    let p2 = preview_mmb(&file2, "wi247-5b");
    let w2 = wi247_warn(&p2, "infotable_default_account")
        .expect("-1 hlásim tiež menovito (karta WI 247)");
    assert!(w2.contains("nevyplnené"), "-1 = nevyplnené (doc 1019 §3): {w2}");
    assert!(
        !p2.errors
            .iter()
            .any(|e| e.code == "mmex_dangling_ref" && e.source_table == "INFOTABLE_V1"),
        "-1 nie je dangling (doc §3: -1 = nevyplnené)"
    );
}

/// (karta d) `CUSTONLINEID`/`CUSTONLINENAME`/`CUSTONLINECATID` = menovitý
/// `account_online_fields_not_imported`; zisťuje sa IBA prítomnosť stĺpcov,
/// hodnoty sa NIKDY nečítajú (vzor `payee_online_fields_not_imported`
/// WI 243).
#[test]
fn wi247_account_online_fields_hlasene_menovite_neimportuju_sa() {
    let dir = tmp_dir("wi247-online");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        conn.execute_batch(
            "ALTER TABLE ACCOUNTLIST_V1 ADD COLUMN CUSTONLINEID INTEGER;
             ALTER TABLE ACCOUNTLIST_V1 ADD COLUMN CUSTONLINENAME TEXT;
             ALTER TABLE ACCOUNTLIST_V1 ADD COLUMN CUSTONLINECATID INTEGER;",
        )
        .expect("online stĺpce (karta WI 247: NEimportovať)");
        conn.execute(
            "INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, CURRENCYID, CUSTONLINEID, CUSTONLINENAME, CUSTONLINECATID) VALUES (50, 'online účet', 'Checking', 'Open', 1, 7, ?1, 42)",
            rusqlite::params![WI247_MARKER_ONLINE],
        )
        .expect("riadok s online hodnotami");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi247-6");
    let w = wi247_warn(&p, "account_online_fields_not_imported")
        .expect("online polia MUSIA byť hlásené menovito (karta WI 247)");
    for col in ["CUSTONLINEID", "CUSTONLINENAME", "CUSTONLINECATID"] {
        assert!(w.contains(col), "hláška musí menovať stĺpec {col}: {w}");
    }
    // hodnoty sa NIKDY neimportujú ani nedostávajú do reportu
    let report = wi239_report(&p);
    assert!(
        !report.contains(WI247_MARKER_ONLINE),
        "hodnota online poľa sa NESMIE objaviť v reporte (karta WI 247: hodnoty sa nikdy nečítajú)"
    );
    // účet sa mapuje ďalej (ploché WI 223), online stĺpce len hlásené
    assert!(p
        .map_records
        .iter()
        .any(|r| r.source_table == "ACCOUNTLIST_V1" && r.source_id == 50 && r.target_table == "fin_account"));
}

/// (karta e) kôš cez `DELETEDTIME` (D-09): účet sa počíta v `TableCount.trash`
/// a MAPUJE sa — nikdy hard delete. `DELETEDTIME` doc §3.1 neuvádza →
/// čítame schema-tolerantne (vzor WI 237/241/244).
#[test]
fn wi247_ucet_kos_deletedtime_pocitany_trash_nikdy_hard_delete() {
    let dir = tmp_dir("wi247-kos");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        conn.execute_batch("ALTER TABLE ACCOUNTLIST_V1 ADD COLUMN DELETEDTIME TEXT;")
            .expect("DELETEDTIME (D-36)");
        wi247_account(&conn, 60, "v koši", "Checking", "Open", 1, Some(5.0));
        conn.execute(
            "UPDATE ACCOUNTLIST_V1 SET DELETEDTIME = '2026-06-15T14:30:00' WHERE ACCOUNTID = 60",
            [],
        )
        .expect("kôš");
        wi247_account(&conn, 61, "živý", "Checking", "Open", 1, Some(5.0));
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi247-7");
    let tc = p
        .counts
        .iter()
        .find(|c| c.source_table == "ACCOUNTLIST_V1")
        .expect("TableCount ACCOUNTLIST_V1");
    assert_eq!(
        (tc.total, tc.mapped, tc.trash),
        (2, 2, 1),
        "kôš sa počíta samostatne a MAPUJE sa — nikdy hard delete (D-36)"
    );
    assert!(wi247_head(&p, 60).expect("hlavička 60").in_trash, "účet s DELETEDTIME = kôš");
    assert!(!wi247_head(&p, 61).expect("hlavička 61").in_trash, "bez DELETEDTIME = živý");
    assert!(p
        .map_records
        .iter()
        .any(|r| r.source_table == "ACCOUNTLIST_V1" && r.source_id == 60 && r.target_table == "fin_account"),
        "účet v koši sa mapuje (D-36: nikdy hard delete)");
}

/// anti-fikcia karty WI 247: náhľad s účtami (INITIALBAL, neznáme kódy,
/// online stĺpce, kôš, INFOTABLE defaults) NEZAPÍŠE — bajty zdroja pred a
/// po identické, žiadne `-wal`/`-shm`/`-journal`, priamy `UPDATE` zlyhá na
/// READ_ONLY. (Rovnaká stráž ako
/// `nahlad_nezapise_db_sa_nezmeni_pred_a_po`,
/// `wi244_nahlad_s_splitmi_nezapise_db_sa_nezmeni_pred_a_po`,
/// `wi243_nahlad_s_payee_stromom_nezapise_db_sa_nezmeni_pred_a_po` a
/// `nahlad_s_planmi_nezapise_db_sa_nezmeni_pred_a_po`.)
#[test]
fn wi247_nahlad_s_uctami_nezapise_db_sa_nezmeni_pred_a_po() {
    let dir = tmp_dir("wi247-nowrite");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_currency(&conn, 2, "JPY", 1);
        conn.execute_batch(
            "ALTER TABLE ACCOUNTLIST_V1 ADD COLUMN DELETEDTIME TEXT;
             ALTER TABLE ACCOUNTLIST_V1 ADD COLUMN CUSTONLINEID INTEGER;
             ALTER TABLE ACCOUNTLIST_V1 ADD COLUMN CUSTONLINENAME TEXT;
             ALTER TABLE ACCOUNTLIST_V1 ADD COLUMN CUSTONLINECATID INTEGER;",
        )
        .expect("stĺpce WI 247");
        wi247_account(&conn, 10, "EUR účet", "Checking", "Open", 1, Some(1234.56));
        wi247_account(&conn, 11, "JPY účet", "Cash", "Open", 2, Some(1234.5));
        wi247_account(&conn, 12, "cudzie", "Crypto Wallet", "R", 1, Some(10.0));
        conn.execute(
            "UPDATE ACCOUNTLIST_V1 SET DELETEDTIME = '2026-06-15T14:30:00' WHERE ACCOUNTID = 12",
            [],
        )
        .expect("kôš");
        info(&conn, "DEFAULTACCOUNTID", "77");
        drop(conn);
    }
    let before = std::fs::read(&db).expect("bajty pred");
    let file = open(&db);
    let p = preview_mmb(&file, "wi247-8");
    drop(file);
    let after = std::fs::read(&db).expect("bajty po");
    assert_eq!(before, after, "náhľad MUSÍ nezmeniť zdroj (WI 247: žiadny zápis)");
    for suffix in ["-wal", "-shm", "-journal"] {
        assert!(
            !dir.join(format!("scaffold.mmb{suffix}")).exists(),
            "náhľad vytvoril vedľajší súbor {suffix}"
        );
    }
    let file = open(&db);
    let err = file
        .connection()
        .execute_batch("UPDATE ACCOUNTLIST_V1 SET INITIALBAL = 0")
        .expect_err("zápis do read-only zdroja MUSÍ zlyhať");
    assert!(
        err.to_string().to_lowercase().contains("readonly"),
        "chyba zápisu musí byť SQLite READ_ONLY: {err}"
    );
    // náhľad stihol menovito hlásiť neznáme kódy aj prasknutý default —
    // a predsa nič nenapísal
    assert!(wi247_warn(&p, "account_status_unknown").is_some());
    assert!(wi247_warn(&p, "infotable_default_account").is_some());
    assert!(p
        .errors
        .iter()
        .any(|e| e.code == "mmex_dangling_ref" && e.source_table == "INFOTABLE_V1"));
    let after2 = std::fs::read(&db).expect("bajty po druhom náhľade");
    assert_eq!(before, after2, "druhý náhľad tiež nesmie zmeniť zdroj");
    drop(file);
}

// ===========================================================================
// WI 248 — nohy prevodu `TOACCOUNTID`/`TOTRANSAMOUNT` (karta hovorí
// `TOAMOUNT`): prevod medzi účtami s RÔZNYMI menami — OBE nohy do i64
// minor units svojej meny (bez zápisu, iba SELECT).
//
// OPÄŤ: všetky `.mmb` tu sú SYNTHETICKÉ scaffoldingy, ktoré postavil test
// sám cez rusqlite — **NIE JE TO MMEX-OM VYGENEROVANÉ**. WI 216: všetkých
// 8 slotov manifestu `tests/fixtures/mmex/manifest.json` je stále
// prázdnych; nič tu nefalšujeme. ⚠ otázky docu (skutočné meno stĺpca
// cieľovej sumy — `TOTRANSAMOUNT` doc 1019 §3.2 vs. `TOAMOUNT` karty —
// a existencia `TOCURRENCYID`) sa na scaffoldingu merať nedajú; testy
// merajú rozhodnutia mapovania: OBE nohy s mierkou PRÍSLUŠNÉ meny (nikdy
// jedna mierka pre obe, nikdy `f64`, nikdy tiché `2` — D-35/WI 222),
// menovité kódy s hodnotou (D-64) a to, že náhľad NEZAPÍŠE.
// ===========================================================================

fn wi248_txn(
    conn: &Connection,
    id: i64,
    account: i64,
    to_account: i64,
    transamount: f64,
    totransamount: Option<f64>,
    deleted: Option<&str>,
) {
    conn.execute(
        "INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, CATEGID, TRANSDATE, DELETEDTIME) VALUES (?1, ?2, ?3, -1, 'Transfer', ?4, ?5, '', -1, '2026-01-05', ?6)",
        rusqlite::params![id, account, to_account, transamount, totransamount, deleted],
    )
    .expect("prevod WI 248");
}

fn wi248_leg(
    p: &node::modules::finance_mmex_map::MmbPreview,
    id: i64,
) -> Option<&node::modules::finance_mmex_map::TransferLeg> {
    p.transfer_legs
        .iter()
        .find(|l| l.source_table == "CHECKINGACCOUNT_V1" && l.source_id == id)
}

/// (karta b, **povinná dôkazová úloha**) OBE nohy tej ISTÉJ transakcie
/// majú RÔZNE minor units podľa PRÍSLUŠNÉ meny — JPY `SCALE=1` (0 miest,
/// zdroj) vs. EUR `SCALE=100` (2 miesta, cieľ) — teda sa nepoužíva jedna
/// mierka pre obe nohy. Vzor:
/// `wi247_initialbal_minor_units_mierka_zdroja_jpy_scale_1_vs_eur_scale_100`.
#[test]
fn wi248_transfer_legs_obe_nohy_mierka_prislusnej_meny_jpy_scale_1_vs_eur_scale_100() {
    let dir = tmp_dir("wi248-legs");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100); // cieľ: 2 miesta — mierka zo zdroja
        add_currency(&conn, 2, "JPY", 1); // zdroj: 0 miest — mierka zo zdroja
        add_account(&conn, 10, "jenový zdroj", 2);
        add_account(&conn, 11, "euro cieľ", 1);
        // tá istá transakcia: zdrojová noha JPY 1000.0, cieľová noha EUR 8.5
        wi248_txn(&conn, 500, 10, 11, 1000.0, Some(8.5), None);
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi248-1");
    let leg = wi248_leg(&p, 500).expect("noha prevodu MUSÍ byť v náhľade (karta a)");
    assert_eq!(leg.to_account_id, Some(11));
    // zdrojová noha: JPY SCALE=1 → 0 miest → 1000 minor units
    assert_eq!(
        (leg.from_decimals, leg.from_minor),
        (Some(0), Some(1_000)),
        "zdrojová noha v mene ZDROJOVÉHO účta (JPY scale 1, doc 1019 §3.2/§3.7)"
    );
    // cieľová noha: EUR SCALE=100 → 2 miesta → 850 minor units
    assert_eq!(
        (leg.to_decimals, leg.to_minor),
        (Some(2), Some(850)),
        "cieľová noha v mene CIEĽOVÉHO účta (EUR scale 100), NIE v mere zdroja"
    );
    // jedna mierka pre obe nohy je zakázaná: EUR pre zdroj → 100000,
    // JPY pre cieľ → 9 — ani jedna hodnota nesmie vystúpiť z prevodu
    assert_ne!(
        leg.from_minor,
        Some(100_000),
        "zdrojová noha nesmie byť prevedená mierkou cieľovej meny"
    );
    assert_ne!(
        leg.to_minor,
        Some(9),
        "cieľová noha nesmie byť prevedená mierkou zdrojovej meny (karta b)"
    );
    // (karta a) prítomnosť hlásená menovito s POČTOM
    let w = p
        .warnings
        .iter()
        .find(|w| w.contains("transfer_legs_present"))
        .expect("prítomnosť nohy prevodu MUSÍ byť hlásená menovito s počtom (karta WI 248 a)");
    assert!(
        w.contains("rows_with_toaccountid=1") && w.contains("rows_with_totransamount=1"),
        "hláška musí niesť počty: {w}"
    );
    // kompletná noha → žiadna neúplná
    assert!(
        !p.warnings
            .iter()
            .any(|w| w.contains("transfer_leg_incomplete")),
        "kompletná noha (TOACCOUNTID aj TOTRANSAMOUNT) nesmie dostať transfer_leg_incomplete"
    );
}

/// (**povinná dôkazová úloha**) neúplná noha — `TOAMOUNT` bez
/// `TOACCOUNTID` (a naopak) — je HLÁSENÁ menovito
/// `transfer_leg_incomplete`, NIE ticho preskočená; riadok sa mapuje
/// ďalej (menovitá hláška NIE je tichá filtrácia, vzor WI 237).
#[test]
fn wi248_neuplna_noha_toamount_bez_toaccountid_hlasena_menovite() {
    let dir = tmp_dir("wi248-incomplete");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "zdroj", 1);
        add_account(&conn, 11, "cieľ", 1);
        // 501: TOTRANSAMOUNT prítomná, TOACCOUNTID=-1 (nevyplnené)
        wi248_txn(&conn, 501, 10, -1, 100.0, Some(8.5), None);
        // 502: TOACCOUNTID prítomný, TOTRANSAMOUNT NULL
        conn.execute(
            "INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, CATEGID, TRANSDATE) VALUES (502, 10, 11, -1, 'Transfer', 100.0, NULL, '', -1, '2026-01-05')",
            [],
        )
        .expect("prevod bez cieľovej sumy");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi248-2");
    for id in [501i64, 502] {
        let w = p
            .warnings
            .iter()
            .find(|w| w.contains("transfer_leg_incomplete") && w.contains(&format!("id={id}")))
            .unwrap_or_else(|| {
                panic!("neúplná noha id={id} MUSÍ byť hlásená menovito transfer_leg_incomplete (karta WI 248 d), nie ticho preskočená")
            });
        assert!(
            w.contains("jedna noha prevodu chýba"),
            "hláška musí pomenovať chýbajúcu nohu: {w}"
        );
    }
    // 501: -1 = nevyplnené (karta g), žiadny tichý prevod bez cieľa
    let leg = wi248_leg(&p, 501).expect("neúplná noha zostáva v náhľade, nie tichá filtrácia");
    assert_eq!(
        leg.to_account_id,
        Some(-1),
        "-1 = nevyplnené, nie id (karta g)"
    );
    assert_eq!(
        leg.to_minor, None,
        "neúplná noha sa nesmie previesť tichou mierkou"
    );
    // obe riadky sa mapujú ďalej — menovitá hláška NIE je tichá filtrácia
    for id in [501i64, 502] {
        assert!(
            p.map_records
                .iter()
                .any(|r| r.source_table == "CHECKINGACCOUNT_V1" && r.source_id == id),
            "riadok {id} s neúplnou nohou sa mapuje (hlásené menovito, nie zahodené)"
        );
    }
}

/// (karta c) `TOACCOUNTID` na neexistujúci účet = menovitý
/// `mmex_dangling_ref` **s ID**, NIE tichá filtrácia.
#[test]
fn wi248_dangling_toaccountid_hlaseny_s_id_nie_ticha_filtracia() {
    let dir = tmp_dir("wi248-dangling");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "zdroj", 1);
        // 999 v ACCOUNTLIST_V1 NIE JE
        wi248_txn(&conn, 503, 10, 999, 100.0, Some(8.5), None);
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi248-3");
    let e = p
        .errors
        .iter()
        .find(|e| {
            e.code == "mmex_dangling_ref"
                && e.source_table == "CHECKINGACCOUNT_V1"
                && e.source_id == 503
        })
        .expect("prasknutý TOACCOUNTID MUSÍ byť menovitý mmex_dangling_ref (karta WI 248 c)");
    assert!(
        e.detail.contains("TOACCOUNTID=999"),
        "hláška musí niesť ID väzby (D-64): {}",
        e.detail
    );
    // nie tichá filtrácia: riadok je počítaný v chybách a noha zostáva v náhľade
    let tc = p
        .counts
        .iter()
        .find(|c| c.source_table == "CHECKINGACCOUNT_V1")
        .expect("TableCount CHECKINGACCOUNT_V1");
    assert_eq!(
        (tc.total, tc.errors),
        (1, 1),
        "riadok je HLÁSENÝ, nie zahodený"
    );
    let leg = wi248_leg(&p, 503).expect("prasknutá noha zostáva v náhľade, nie tichá filtrácia");
    assert_eq!(leg.to_minor, None, "bez cieľového účtu žiadny tichý prevod");
    // a cieľová noha bez čitateľnej mierky je tiež menovitá (karta e)
    assert!(
        p.errors
            .iter()
            .any(|e| e.code == "transfer_toamount_scale_missing" && e.source_id == 503),
        "cieľ bez účtu = mierka nezistená → transfer_toamount_scale_missing (karta WI 248 e)"
    );
}

/// (karta g) `-1` = nevyplnené, NIE dangling; riadok bez oboch nohô
/// nie je noha prevodu vôbec.
#[test]
fn wi248_minus1_nevyplnene_nie_dangling() {
    let dir = tmp_dir("wi248-minus1");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "zdroj", 1);
        conn.execute(
            "INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, CATEGID, TRANSDATE) VALUES (504, 10, -1, -1, 'Deposit', 10.0, NULL, '', -1, '2026-01-05')",
            [],
        )
        .expect("vklad WI 248");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi248-4");
    assert!(
        !p.errors
            .iter()
            .any(|e| e.code == "mmex_dangling_ref" && e.source_id == 504),
        "-1 = nevyplnené (doc 1019 §3), NIE dangling (karta WI 248 g)"
    );
    assert!(
        !p.warnings
            .iter()
            .any(|w| w.contains("transfer_leg_incomplete") && w.contains("id=504")),
        "riadok bez oboch nohô nie je neúplná noha"
    );
    assert!(
        wi248_leg(&p, 504).is_none(),
        "riadok bez TOACCOUNTID aj bez TOTRANSAMOUNT nie je noha prevodu"
    );
    assert!(
        p.map_records
            .iter()
            .any(|r| r.source_table == "CHECKINGACCOUNT_V1" && r.source_id == 504),
        "riadok sa mapuje normálne"
    );
}

/// (karta e) cieľová noha bez čitateľnej mierky = menovitý
/// `transfer_toamount_scale_missing` (vzor `account_initialbal_scale_missing`
/// WI 247), NIE tiché `2` (WI 222).
#[test]
fn wi248_toamount_bez_mierky_menovite_scale_missing_nie_tiche_2() {
    let dir = tmp_dir("wi248-noscale");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "zdroj", 1);
        // cieľový účet má CURRENCYID=999, ktorý v CURRENCYFORMATS_V1 NIE JE
        conn.execute(
            "INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, CURRENCYID) VALUES (12, 'cieľ bez mierky', 'Checking', 'Open', 999)",
            [],
        )
        .expect("účet bez mierky");
        wi248_txn(&conn, 505, 10, 12, 100.0, Some(50.0), None);
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi248-5");
    let e = p
        .errors
        .iter()
        .find(|e| e.code == "transfer_toamount_scale_missing" && e.source_id == 505)
        .expect("cieľová noha bez čitateľnej mierky MUSÍ byť menovitá transfer_toamount_scale_missing (karta WI 248 e)");
    assert!(
        e.detail.contains("tichá mierka 2 je zakázaná"),
        "detail musí vylúčiť tichú mierku: {}",
        e.detail
    );
    let leg = wi248_leg(&p, 505).expect("noha zostáva v náhľade");
    assert_eq!(
        leg.to_minor, None,
        "bez mierky žiadny prevod — nie tichých 5000 minor units (WI 222)"
    );
    assert!(
        !p.roundings
            .iter()
            .any(|r| r.source_id == 505 && r.column == "TOTRANSAMOUNT"),
        "žiadne zaokrúhlenie tam, kde sa vôbec neprevádzalo"
    );
}

/// (karta f) `TOAMOUNT` mimo rozsahu i64 minor units = menovitý
/// `mmex_amount_overflow` (vzor WI 223/247), nikdy tiché orezanie.
#[test]
fn wi248_toamount_overflow_menovite_mmex_amount_overflow() {
    let dir = tmp_dir("wi248-overflow");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_account(&conn, 10, "zdroj", 1);
        add_account(&conn, 11, "cieľ", 1);
        // 9.3e16 × 100 = 9.3e18 > i64::MAX (9.22e18)
        wi248_txn(&conn, 506, 10, 11, 100.0, Some(9.3e16), None);
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi248-6");
    let e = p
        .errors
        .iter()
        .find(|e| e.code == "mmex_amount_overflow" && e.source_id == 506)
        .expect("mimo rozsahu i64 MUSÍ byť menovitý mmex_amount_overflow (karta WI 248 f)");
    assert!(
        e.detail.contains("TOTRANSAMOUNT"),
        "hláška musí pomenovať stĺpec: {}",
        e.detail
    );
    assert_eq!(
        wi248_leg(&p, 506).expect("noha zostáva v náhľade").to_minor,
        None,
        "mimo rozsahu žiadna tichá hodnota"
    );
}

/// (karta b) cieľová noha: `TOCURRENCYID` AK existuje má prednosť pred
/// menou cieľového účta; bez neho sa používa mena cieľového účta.
/// ⚠ `TOCURRENCYID` nie je v schéme doc 1019 — test ho pridáva na
/// scaffolding, aby ošetril obe vetvy karty doslovne (schema-tolerantné
/// čítanie, NIE domnienka o MMEX).
#[test]
fn wi248_tocurrencyid_pouzity_ak_existuje_inak_mena_ciela() {
    let dir = tmp_dir("wi248-tocur");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        conn.execute_batch("ALTER TABLE CHECKINGACCOUNT_V1 ADD COLUMN TOCURRENCYID INTEGER;")
            .expect("stĺpec TOCURRENCYID (schema-tolerantne, karta b)");
        add_currency(&conn, 1, "EUR", 100);
        add_currency(&conn, 2, "JPY", 1);
        add_account(&conn, 10, "euro zdroj", 1);
        add_account(&conn, 11, "euro cieľ", 1);
        // cieľový ÚČET je EUR, ale TOCURRENCYID=2 (JPY) → cieľová noha v JPY
        conn.execute(
            "INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, TOCURRENCYID, STATUS, CATEGID, TRANSDATE) VALUES (507, 10, 11, -1, 'Transfer', 8.5, 8.5, 2, '', -1, '2026-01-05')",
            [],
        )
        .expect("prevod s TOCURRENCYID");
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi248-7");
    let leg = wi248_leg(&p, 507).expect("noha prevodu v náhľade");
    assert_eq!(
        (leg.to_decimals, leg.to_minor),
        (Some(0), Some(9)),
        "TOCURRENCYID má prednosť pred menou cieľového účta (karta b): JPY scale 1 → 9, nie 850"
    );
    assert_eq!(
        (leg.from_decimals, leg.from_minor),
        (Some(2), Some(850)),
        "zdrojová noha zostáva v mene zdrojového účta (EUR scale 100)"
    );
}

/// (karta h, D-09) kôš prevodu cez `DELETEDTIME`: riadok sa mapuje a
/// počíta v `TableCount.trash`, nikdy hard delete.
#[test]
fn wi248_kos_prevodu_deletedtime_pocitany_trash_nikdy_hard_delete() {
    let dir = tmp_dir("wi248-trash");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_currency(&conn, 2, "JPY", 1);
        add_account(&conn, 10, "jenový zdroj", 2);
        add_account(&conn, 11, "euro cieľ", 1);
        wi248_txn(
            &conn,
            508,
            10,
            11,
            1000.0,
            Some(8.5),
            Some("2026-01-05 10:00:00"),
        );
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi248-8");
    let leg =
        wi248_leg(&p, 508).expect("riadok v koši zostáva v náhľade (D-36, nikdy hard delete)");
    assert!(leg.in_trash, "DELETEDTIME neprázdny = kôš (D-36)");
    let tc = p
        .counts
        .iter()
        .find(|c| c.source_table == "CHECKINGACCOUNT_V1")
        .expect("TableCount CHECKINGACCOUNT_V1");
    assert_eq!(tc.trash, 1, "kôš sa počíta v TableCount.trash");
    assert!(
        p.map_records
            .iter()
            .any(|r| r.source_table == "CHECKINGACCOUNT_V1" && r.source_id == 508),
        "kôš sa mapuje, nikdy hard delete (D-36)"
    );
}

/// (**povinná dôkazová úloha**) náhľad s nohami prevodu NEZAPÍŠE:
/// bajty zdroja pred/po identické, žiadne `-wal`/`-shm`/`-journal`,
/// `UPDATE` zlyhá na READ_ONLY. (Rovnaká stráž ako
/// `wi247_nahlad_s_uctami_nezapise_db_sa_nezmeni_pred_a_po`,
/// `wi244_nahlad_s_splitmi_nezapise_db_sa_nezmeni_pred_a_po`,
/// `wi243_nahlad_s_payee_stromom_nezapise_db_sa_nezmeni_pred_a_po`.)
#[test]
fn wi248_nahlad_s_prevodmi_nezapise_db_sa_nezmeni_pred_a_po() {
    let dir = tmp_dir("wi248-nowrite");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        add_currency(&conn, 2, "JPY", 1);
        add_account(&conn, 10, "jenový zdroj", 2);
        add_account(&conn, 11, "euro cieľ", 1);
        wi248_txn(&conn, 509, 10, 11, 1000.0, Some(8.5), None);
        wi248_txn(&conn, 510, 11, 10, 8.5, Some(1000.0), None);
        wi248_txn(&conn, 511, 10, -1, 100.0, Some(8.5), None); // neúplná noha
        drop(conn);
    }
    let before = std::fs::read(&db).expect("bajty pred");
    let file = open(&db);
    let p = preview_mmb(&file, "wi248-9");
    drop(file);
    assert_eq!(p.transfer_legs.len(), 3, "náhľad musí vidieť všetky nohy");
    // 1) zdrojové bajty IDENTICKÉ pred a po
    let after = std::fs::read(&db).expect("bajty po");
    assert_eq!(
        before, after,
        "náhľad MUSÍ nezmeniť zdroj (WI 248: žiadny zápis)"
    );
    // 2) žiadne vedľajšie súbory
    for suffix in ["-wal", "-shm", "-journal"] {
        assert!(
            !dir.join(format!("scaffold.mmb{suffix}")).exists(),
            "náhľad vytvoril vedľajší súbor {suffix}"
        );
    }
    // 3) pripojenie je READ_ONLY: aj priamy pokus o zápis zlyhá
    let file = open(&db);
    let err = file
        .connection()
        .execute_batch("UPDATE CHECKINGACCOUNT_V1 SET TRANSAMOUNT = 1.0")
        .expect_err("zápis do read-only zdroja MUSÍ zlyhať");
    assert!(
        err.to_string().to_lowercase().contains("readonly"),
        "chyba zápisu musí byť SQLite READ_ONLY: {err}"
    );
    let after2 = std::fs::read(&db).expect("bajty po druhom náhľade");
    assert_eq!(before, after2, "druhý náhľad tiež nesmie zmeniť zdroj");
    drop(file);
}

// WI 249 — F19 náhľad `CURRENCYFORMATS_V1`: kolízie mien/scale a oddelovače
// menovito (bez prepisovania čísel). Nadväzuje na WI 223 (mierka zo zdroja),
// WI 239 (cudzí regex sa nespúšťa) a WI 247 (vzory hlavičiek/READ_ONLY).
// Pracujem od tipu `origin/main` (obsahuje merge WI 247 `311095be6`);
// WI 248 (MR 130!161, HEAD `dba14e9`) ešte NIE je v main.
//
// **NIE JE TO MMEX-OM VYGENEROVANÉ.** Každá `.mmb` tu je SQLite DB, ktorú
// postavil **test sám** cez rusqlite — testový scaffholding mapovacej
// vrstvy. Pravidlo WI 216 platí ďalej: všetkých 8 slotov manifestu
// `tests/fixtures/mmex/manifest.json` je stále prázdnych. ⚠ otázky
// skutočného tvaru kolízií (dovoľuje MMEX duplicity CURRENCYID/NAME?) sa
// na scaffoldingu merať nedajú — testy merajú **rozhodnutia mapovania**:
// kolízia sa hlási menovito s oboma hodnotami (nikdy tichý prvý/posledný),
// mierka vždy zo zdroja (D-35), oddelovače sa hlásia ale NIKDY neprepisujú
// čísla, `PATTERN` sa hlási počtom a nikdy nekompiluje (WI 239).
//
// Clean-room D-104: kód MMEX som nečítal. Mená stĺpcov pochádzajú z
// doc 1019 §3.7 (`DECIMAL_POINT`/`GROUP_SEPARATOR`) a z mien karty
// WI 249 (`DECIMALPOINT`/`DECIMALSEPARATOR`/`GROUPSEPARATOR`, ⚠).
// ===========================================================================

const WI249_PATTERN_MARKER: &str = "wi249-pattern-tajny-retazec-nepreniest";

/// WI 249: variant scaffoldingu `CURRENCYFORMATS_V1` — DDL podľa testu
/// (bez PK pre kolízie ID, bez `SCALE` pre kartu f, s `PATTERN` pre kartu e).
/// **NIE JE TO MMEX-OM VYGENEROVANÉ.**
fn wi249_recreate_currencies(conn: &Connection, columns: &str) {
    conn.execute_batch(&format!(
        "DROP TABLE CURRENCYFORMATS_V1;
         CREATE TABLE CURRENCYFORMATS_V1 ({columns});"
    ))
    .expect("schéma CURRENCYFORMATS_V1 WI 249");
}

fn wi249_err<'a>(
    p: &'a node::modules::finance_mmex_map::MmbPreview,
    code: &str,
) -> Option<&'a node::modules::finance_mmex_map::MapRowError> {
    p.errors.iter().find(|e| e.code == code)
}

/// (karta a, povinná dôkazová úloha) KOLÍZIA mien: dve mená s rovnakým
/// názvom, RÓZNE `CURRENCYID`, `SCALE` 0 miest vs 2 miesta — obe hlásené
/// menovito `currency_name_ambiguous` s menom, ID a oboma `SCALE`;
/// z kolízie sa NIKDY nevyberie prvá/posledná (náhľad menu podľa mena
/// nevyberá, každé ID si necháva svoju mierku — D-35).
#[test]
fn wi249_kolizia_mien_rovname_meno_rozne_id_hlasena_s_oboma_scale() {
    let dir = tmp_dir("wi249-name-collide");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        // doslovná ukážka karty: dva riadky s rovnakým CURRENCYNAME
        // ('Euro'), rôznym CURRENCYID a SCALE=100 (2 miesta) vs SCALE=1
        // (0 miest) — JPY-vs-EUR zona D-35. Scaffholding, NIE MMEX.
        conn.execute(
            "INSERT INTO CURRENCYFORMATS_V1 (CURRENCYID, CURRENCYNAME, SCALE, CURRENCY_SYMBOL, CURRENCY_TYPE)
             VALUES (1, 'Euro', 100, 'EUR', 'Fiat'), (2, 'Euro', 1, 'EUR-alt', 'Fiat')",
            [],
        )
        .expect("kolízia mien (scaffholding)");
        wi247_account(&conn, 10, "účet via ID 1", "Checking", "Open", 1, Some(12.34));
        wi247_account(&conn, 11, "účet via ID 2", "Checking", "Open", 2, Some(12.34));
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi249-1");
    let w = wi247_warn(&p, "currency_name_ambiguous")
        .expect("kolízia CURRENCYNAME pri rôznych ID MUSÍ byť hlásená menovito (karta WI 249 a)");
    assert!(w.contains("'Euro'"), "hláška musí niesť meno: {w}");
    assert!(
        w.contains("CURRENCYID=1") && w.contains("CURRENCYID=2"),
        "hláška musí niesť zoznam oboch ID: {w}"
    );
    assert!(
        w.contains("SCALE=Some(100)") && w.contains("SCALE=Some(1)"),
        "hláška musí niesť OBE SCALE: {w}"
    );
    // nikdy tichý výber: prevod ide per CURRENCYID, každé ID má svoju mierku
    let h10 = wi247_head(&p, 10).expect("hlavička 10");
    let h11 = wi247_head(&p, 11).expect("hlavička 11");
    assert_eq!(
        h10.initialbal_minor,
        Some(1_234),
        "ID=1 → SCALE 100 → 2 miesta zo zdroja (D-35)"
    );
    assert_eq!(
        h11.initialbal_minor,
        Some(12),
        "ID=2 → SCALE 1 → 0 miest zo zdroja (12.34 → 12), nie tiché 2"
    );
    assert_ne!(h11.initialbal_minor, Some(1_234), "tichý výber PRVÉHO riadku zakázaný");
    assert_ne!(h10.initialbal_minor, Some(12), "tichý výber POSLEDNÉHO riadku zakázaný");
    // obe meny sa mapujú podľa ID (hláška NIE je tichá filtrácia)
    for id in [1i64, 2] {
        assert!(
            p.map_records
                .iter()
                .any(|r| r.source_table == "CURRENCYFORMATS_V1" && r.source_id == id),
            "mena z kolízie sa mapujú podľa ID (CURRENCYID={id})"
        );
    }
}

/// (karta b) ten istý `CURRENCYID` s RÔZNYM `SCALE` = menovitý
/// `currency_scale_conflict` **s oboma hodnotami**; mierka pre ID sa
/// neurčí — nikdy tichý prvý/posledný — a prevod zlyhá menovito
/// (`account_initialbal_scale_missing`, vzor WI 247), nie tichým `2`.
#[test]
fn wi249_kolizia_scale_rovny_id_rozne_scale_hlasena_nikdy_prva_posledna() {
    let dir = tmp_dir("wi249-scale-collide");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        // variant bez PRIMARY KEY — dva riadky s rovnakým CURRENCYID a
        // rôznym SCALE. Scaffholding, NIE MMEX.
        wi249_recreate_currencies(
            &conn,
            "CURRENCYID INTEGER, CURRENCYNAME TEXT, SCALE INTEGER, CURRENCY_SYMBOL TEXT",
        );
        conn.execute(
            "INSERT INTO CURRENCYFORMATS_V1 VALUES (7, 'CZK', 100, 'CZK')",
            [],
        )
        .expect("riadok SCALE=100");
        conn.execute(
            "INSERT INTO CURRENCYFORMATS_V1 VALUES (7, 'CZK', 1, 'CZK')",
            [],
        )
        .expect("riadok SCALE=1");
        wi247_account(&conn, 12, "český účet", "Checking", "Open", 7, Some(12.34));
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi249-2");
    let e = p
        .errors
        .iter()
        .find(|e| e.code == "currency_scale_conflict" && e.source_id == 7)
        .expect("rovnaký CURRENCYID s rôznym SCALE MUSÍ byť menovitý currency_scale_conflict (karta WI 249 b)");
    assert_eq!(e.source_table, "CURRENCYFORMATS_V1");
    assert!(
        e.detail.contains("SCALE=Some(100)") && e.detail.contains("SCALE=Some(1)"),
        "chyba musí niesť OBE hodnoty SCALE: {}",
        e.detail
    );
    // mierka sa neurčila → žiadny prevod, žiadne tiché 2
    let h = wi247_head(&p, 12).expect("hlavička 12");
    assert_eq!(
        h.initialbal_minor,
        None,
        "kolízna mierka sa NESMIE ticho vybrať (prvá ani posledná)"
    );
    assert!(
        p.errors
            .iter()
            .any(|e| e.code == "account_initialbal_scale_missing" && e.source_id == 12),
        "účet s kolíznou mierkou zlyhá menovito (vzor WI 247), nie tichým 2"
    );
    assert!(
        !p.roundings
            .iter()
            .any(|r| r.source_table == "ACCOUNTLIST_V1" && r.source_id == 12),
        "žiadny zaokrúhlený prevod — žiadna tichá voľba SCALE"
    );
}

/// (karta c, povinná dôkazová úloha) `DECIMALPOINT=','` sa HLÁSI menovito
/// `currency_separators_nonstandard` (obe spellings: `DECIMAL_POINT` z
/// doc 1019 §3.7 aj `DECIMALPOINT` z karty), ale jeho hodnota sa NIKDY
/// nepoužije na prepis čísla — prevod ide z numerickej hodnoty cez mierku
/// (WI 223) a v produkte nie je žiadne prepínanie desatinnej čiarky.
#[test]
fn wi249_decimalpoint_ciarka_hlasena_menovite_nikdy_neprepisuje_ciastky() {
    let dir = tmp_dir("wi249-seps");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        // id=1: mená z docu (DECIMAL_POINT=',', GROUP_SEPARATOR=' ')
        conn.execute(
            "INSERT INTO CURRENCYFORMATS_V1 (CURRENCYID, CURRENCYNAME, SCALE, DECIMAL_POINT, GROUP_SEPARATOR, CURRENCY_SYMBOL, CURRENCY_TYPE)
             VALUES (1, 'EUR', 100, ',', ' ', 'EUR', 'Fiat')",
            [],
        )
        .expect("EUR s čiarkou (doc mená)");
        // id=2: mená z karty WI 249 (DECIMALPOINT=',')
        conn.execute_batch("ALTER TABLE CURRENCYFORMATS_V1 ADD COLUMN DECIMALPOINT TEXT;")
            .expect("stĺpec DECIMALPOINT (karta WI 249)");
        conn.execute(
            "INSERT INTO CURRENCYFORMATS_V1 (CURRENCYID, CURRENCYNAME, SCALE, CURRENCY_SYMBOL, DECIMALPOINT)
             VALUES (2, 'SKK', 100, 'SKK', ',')",
            [],
        )
        .expect("SKK s čiarkou (mená karty)");
        // id=3: štandardná '.' → NEhlási sa
        conn.execute(
            "INSERT INTO CURRENCYFORMATS_V1 (CURRENCYID, CURRENCYNAME, SCALE, DECIMAL_POINT, CURRENCY_SYMBOL, CURRENCY_TYPE)
             VALUES (3, 'USD', 100, '.', 'USD', 'Fiat')",
            [],
        )
        .expect("USD s bodkou");
        wi247_account(&conn, 20, "euro účet", "Checking", "Open", 1, Some(12.34));
        wi247_account(&conn, 21, "korunový účet", "Checking", "Open", 2, Some(12.34));
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi249-3");
    let seps: Vec<&String> = p
        .warnings
        .iter()
        .filter(|w| w.contains("currency_separators_nonstandard"))
        .collect();
    assert_eq!(
        seps.len(),
        2,
        "oddelovače sa hlásia pre id=1 (DECIMAL_POINT ',') a id=2 (DECIMALPOINT ','), NIE pre id=3 ('.'): {seps:?}"
    );
    assert!(
        seps.iter().any(|w| w.contains("id=1") && w.contains("oddelovač je \",\"")),
        "hláška pre id=1 nesie hodnotu oddelovača: {seps:?}"
    );
    assert!(
        seps.iter().any(|w| w.contains("id=2") && w.contains("oddelovač je \",\"")),
        "hláška pre id=2 (mená karty) nesie hodnotu oddelovača: {seps:?}"
    );
    // hodnota oddelovača sa NIKDY nepoužije na prepis: 12.34 (numerická)
    // → 1234 minor units cez mierku, nie cez reťazcovú zámenu
    assert_eq!(
        wi247_head(&p, 20).expect("h20").initialbal_minor,
        Some(1_234),
        "čiastka ide z numerickej hodnoty cez mierku (WI 223), nie cez oddelovač"
    );
    assert_eq!(
        wi247_head(&p, 21).expect("h21").initialbal_minor,
        Some(1_234),
        "ani pre menu s DECIMALPOINT=',' sa číslo neprepisuje"
    );
    // stráž produktu (anti-fikcia, doslovne z karty): žiadny
    // `replace(',', '.')` a žiadna kompilácia cudzieho regexu (WI 239)
    let src = include_str!("../src/modules/finance_mmex_map.rs");
    assert!(
        !src.contains("replace(',', '.')") && !src.contains("replace(\",\", \".\")"),
        "produkt NESMÍ prepísať desatinnú čiarku (karta WI 249 c)"
    );
    assert!(
        !src.contains("Regex::new(") && !src.contains("RegexSet::new(") && !src.contains("use regex::"),
        "cudzí regex sa nikdy nekompiluje (WI 239; karta WI 249 e)"
    );
}

/// (karta d) `SCALE` mimo rozsahu = menovitý `mmex_bad_scale`, nikdy
/// tiché `2` (WI 222): záporný `SCALE` je hlásený s hodnotou a účet
/// zlyhá menovito; hranica 18 desatinných miest (`SCALE=10^18`) je
/// NAOPAK v rozsahu a použije sa.
#[test]
fn wi249_scale_mimo_rozsahu_menovite_mmex_bad_scale_nikdy_tiche_2() {
    let dir = tmp_dir("wi249-badscale");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "ZAPOR", -100); // záporný SCALE
        conn.execute(
            "INSERT INTO CURRENCYFORMATS_V1 (CURRENCYID, CURRENCYNAME, SCALE, CURRENCY_SYMBOL, CURRENCY_TYPE)
             VALUES (2, 'HRANICA', 1000000000000000000, 'BIG', 'Fiat')",
            [],
        )
        .expect("SCALE=10^18 (18 miest — hranica rozsahu)");
        wi247_account(&conn, 30, "záporná mierka", "Checking", "Open", 1, Some(12.34));
        wi247_account(&conn, 31, "osemnásobná hranica", "Checking", "Open", 2, Some(1.5));
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi249-4");
    let e = wi249_err(&p, "mmex_bad_scale").expect("záporný SCALE MUSÍ byť menovitý mmex_bad_scale (karta WI 249 d)");
    assert_eq!(e.source_id, 1);
    assert!(e.detail.contains("-100"), "detail nesie hodnotu SCALE: {}", e.detail);
    assert!(e.detail.contains("mimo rozsahu"), "detail menuje rozsah: {}", e.detail);
    let h30 = wi247_head(&p, 30).expect("hlavička 30");
    assert_eq!(h30.initialbal_minor, None, "žiadna tichá mierka 2 (WI 222)");
    assert!(
        p.errors
            .iter()
            .any(|err| err.code == "account_initialbal_scale_missing" && err.source_id == 30),
        "účet bez mierky zlyhá menovito"
    );
    // hranica: 18 desatinných miest je V rozsahu — mierka sa použije
    assert_eq!(
        wi247_head(&p, 31).expect("hlavička 31").initialbal_minor,
        Some(1_500_000_000_000_000_000),
        "SCALE=10^18 → 18 miest (hranica rozsahu) sa použije"
    );
}

/// (karta f) chýbajúci stĺpec `SCALE` = `mmex_currency_missing` (vzor
/// WI 222) — chýba stĺpec, nie hodnota; NIE `mmex_bad_scale`.
#[test]
fn wi249_chybajuci_stlpec_scale_menovite_mmex_currency_missing() {
    let dir = tmp_dir("wi249-noscalecol");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        wi249_recreate_currencies(
            &conn,
            "CURRENCYID INTEGER PRIMARY KEY, CURRENCYNAME TEXT, CURRENCY_SYMBOL TEXT",
        );
        conn.execute(
            "INSERT INTO CURRENCYFORMATS_V1 (CURRENCYID, CURRENCYNAME, CURRENCY_SYMBOL) VALUES (1, 'EUR', 'EUR')",
            [],
        )
        .expect("mena bez stĺpca SCALE");
        wi247_account(&conn, 40, "účet", "Checking", "Open", 1, Some(12.34));
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi249-5");
    assert!(
        p.errors.iter().any(|e| e.code == "mmex_currency_missing"
            && e.source_table == "CURRENCYFORMATS_V1"
            && e.source_id == 1),
        "chýbajúci stĺpec SCALE = menovitý mmex_currency_missing (karta WI 249 f)"
    );
    assert!(
        !p.errors.iter().any(|e| e.code == "mmex_bad_scale"),
        "nie mmex_bad_scale — chýba stĺpec, nie hodnota (karta WI 249 f)"
    );
    assert_eq!(
        wi247_head(&p, 40).expect("h40").initialbal_minor,
        None,
        "bez stĺpca SCALE sa čiastka neprevedie (nikdy tiché 2)"
    );
    assert!(
        p.errors
            .iter()
            .any(|e| e.code == "account_initialbal_scale_missing" && e.source_id == 40),
        "prevod INITIALBAL zlyhá menovito (vzor WI 247)"
    );
}

/// (karta e) `PATTERN` v `CURRENCYFORMATS_V1` je cudzí regex (WI 239):
/// prítomnosť sa hlási POČTOM `IS NOT NULL` pod `foreign_regex_requires_decision`,
/// hodnota sa nevypisuje ani nekompiluje — marker v PATTERN sa v reporte
/// nesmie objaviť.
#[test]
fn wi249_pattern_v_currencyformats_hlasy_poctom_nekompiluje_sa() {
    let dir = tmp_dir("wi249-pattern");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        conn.execute_batch("ALTER TABLE CURRENCYFORMATS_V1 ADD COLUMN PATTERN TEXT;")
            .expect("stĺpec PATTERN");
        add_currency(&conn, 1, "EUR", 100);
        conn.execute(
            "UPDATE CURRENCYFORMATS_V1 SET PATTERN = ?1 WHERE CURRENCYID = 1",
            rusqlite::params![WI249_PATTERN_MARKER],
        )
        .expect("PATTERN riadok");
        add_currency(&conn, 2, "JPY", 1); // PATTERN NULL → nepočíta sa
        drop(conn);
    }
    let file = open(&db);
    let p = preview_mmb(&file, "wi249-6");
    let w = wi247_warn(
        &p,
        "foreign_regex_requires_decision: CURRENCYFORMATS_V1.PATTERN",
    )
    .expect("PATTERN v CURRENCYFORMATS_V1 MUSÍ byť hlásený menovito (karta WI 249 e; WI 239)");
    assert!(w.contains("1 výskytov"), "hláška nesie POČET IS NOT NULL: {w}");
    assert!(
        p.never_executed_counts
            .iter()
            .any(|(k, n)| *k == "CURRENCYFORMATS_V1.PATTERN" && *n == 1),
        "počet je v never_executed_counts (WI 239)"
    );
    // hodnoty sa nevypisujú ani nehášujú — marker sa v reporte nesmie objaviť
    assert!(
        p.warnings.iter().all(|w| !w.contains(WI249_PATTERN_MARKER))
            && p.errors.iter().all(|e| !e.detail.contains(WI249_PATTERN_MARKER)),
        "hodnota PATTERN sa nesmie objaviť v reporte (WI 239)"
    );
}

/// (povinná dôkazová úloha karty) náhľad s kolíziami + oddelovačmi +
/// PATTERN NEZAPÍŠE: bajty zdroja pred/po identické, žiadne
/// `-wal`/`-shm`/`-journal`, `UPDATE` zlyhá na READ_ONLY. Vzory:
/// `wi247_nahlad_s_uctami_nezapise_db_sa_nezmeni_pred_a_po`,
/// `wi244_nahlad_s_splitmi_nezapise_db_sa_nezmeni_pred_a_po`.
#[test]
fn wi249_nahlad_s_menami_nezapise_db_sa_nezmeni_pred_a_po() {
    let dir = tmp_dir("wi249-nowrite");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        conn.execute_batch("ALTER TABLE CURRENCYFORMATS_V1 ADD COLUMN PATTERN TEXT;")
            .expect("stĺpec PATTERN");
        conn.execute(
            "INSERT INTO CURRENCYFORMATS_V1 (CURRENCYID, CURRENCYNAME, SCALE, DECIMAL_POINT, CURRENCY_SYMBOL, CURRENCY_TYPE, PATTERN)
             VALUES (1, 'Euro', 100, ',', 'EUR', 'Fiat', ?1), (2, 'Euro', 1, '.', 'EUR-alt', 'Fiat', NULL)",
            rusqlite::params![WI249_PATTERN_MARKER],
        )
        .expect("kolízia mien + čiarka + PATTERN (scaffholding)");
        wi247_account(&conn, 10, "účet 1", "Checking", "Open", 1, Some(12.34));
        wi247_account(&conn, 11, "účet 2", "Checking", "Open", 2, Some(12.34));
        drop(conn);
    }
    let before = std::fs::read(&db).expect("bajty pred");
    let file = open(&db);
    let p = preview_mmb(&file, "wi249-7");
    drop(file);
    let after = std::fs::read(&db).expect("bajty po");
    assert_eq!(before, after, "náhľad MUSÍ nezmeniť zdroj (WI 249: žiadny zápis)");
    for suffix in ["-wal", "-shm", "-journal"] {
        assert!(
            !dir.join(format!("scaffold.mmb{suffix}")).exists(),
            "náhľad vytvoril vedľajší súbor {suffix}"
        );
    }
    let file = open(&db);
    let err = file
        .connection()
        .execute_batch("UPDATE CURRENCYFORMATS_V1 SET SCALE = 2")
        .expect_err("zápis do read-only zdroja MUSÍ zlyhať");
    assert!(
        err.to_string().to_lowercase().contains("readonly"),
        "chyba zápisu musí byť SQLite READ_ONLY: {err}"
    );
    // náhľad stihol menovito hlásiť kolíziu, oddelovače aj PATTERN —
    // a predsa nič nenapísal
    assert!(wi247_warn(&p, "currency_name_ambiguous").is_some());
    assert!(wi247_warn(&p, "currency_separators_nonstandard").is_some());
    assert!(
        wi247_warn(&p, "foreign_regex_requires_decision: CURRENCYFORMATS_V1.PATTERN").is_some()
    );
    let after2 = std::fs::read(&db).expect("bajty po druhom náhľade");
    assert_eq!(before, after2, "druhý náhľad tiež nesmie zmeniť zdroj");
    drop(file);
}

// WI 250 (F19d) — import MMEX → knihy: dry-run, zápis v jednej SQLite
// transakcii, idempotencia cez `fin_applied_op`, rollback, minor units s
// mierkou zdroja.
//
// OPÄŤ: všetky `.mmb` v tejto sekcii sú SYNTHETICKÉ scaffoldingy, ktoré
// postavil test cez rusqlite — **nie je to MMEX-om vygenerované**. Pravidlo
// WI 216 platí: 8 slotov v `tests/fixtures/mmex/manifest.json` je prázdnych.
//
// Kniha sa zakladá REST route `POST /m/finance/books` (tou istou produkčnou
// cestou ako iné finance testy — ledger kanál `fin:<book_id>` je vyhradený
// a `create_channel_in` je pub(crate), test nesmie obchádzať write-cestu).
// ===========================================================================

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use node::api::SharedStore;
use node::modules::finance::mmex_import::{build_plan, import_mmb, plan_import, source_fingerprint};
use node::store::Store;
use serde_json::json;
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

const WI250_PHC: &str =
    "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHRzYWx0c2ExMg$c2lnbmlnLXNpZ25pZ2wtc2lnbmlnbC1zaWduaWdsLXNpZ25pZ2w";

fn wi250_store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().expect("úložňa")))
}

fn wi250_router(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi250-test-media")),
        node::calls::CallsState::off(shared.clone()),
        &node::cors::HttpConfig::default(),
        std::sync::Arc::new(node::roles::AuthConfig::default()),
        node::modules::ModulesConfig::default(),
        std::sync::Arc::new(node::caps::CreateGate::new(
            node::caps::ChannelsConfig::default(),
        )),
    )
}

/// Session bez zariadenia — REST volaniu stačí token viazajúci účet.
fn wi250_session(shared: &SharedStore, username: &str) -> ([u8; 32], String) {
    let now = std::time::UNIX_EPOCH.elapsed().expect("hodiny").as_secs();
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let acc = s.create_account(username, WI250_PHC, now).expect("účet");
    let token = node::auth::new_session_token();
    s.put_session(&node::auth::hash_session_token(&token), &acc.id, now, 3600)
        .expect("session");
    (acc.id, myhsn_core::record::to_hex(&token))
}

async fn wi250_call(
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
/// rovnakou write-cestou ako produkcia (D-37).
fn wi250_setup(store: &SharedStore, tag: &str) -> ([u8; 32], String) {
    let app = wi250_router(store.clone());
    let (author, token) = wi250_session(store, &format!("wi250-{tag}"));
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let (status, resp) = rt.block_on(wi250_call(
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
/// marker. Hustota (karta c): druhý import MUSÍ dať nulu v každej z nich.
fn wi250_counts(store: &SharedStore) -> (i64, i64, i64, i64, i64, i64) {
    let s = store.lock().unwrap_or_else(|p| p.into_inner());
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

/// Fixtúra WI 250: 3 účty (EUR scale 100, JPY scale 1, jeden v koši),
/// 2 kategórie (PARENTID model), 2 príjemcovia, 4 transakčné riadky
/// (Withdrawal, Deposit v JPY, Transfer EUR→JPY, Withdrawal v koši) →
/// 5 nohy v `fin_transaction`. SYNTHETICKÉ, nie MMEX-om vygenerované.
fn wi250_fixture(path: &Path) {
    scaffold_db(path);
    let conn = Connection::open(path).expect("scaffolding");
    add_currency(&conn, 1, "EUR", 100);
    add_currency(&conn, 2, "JPY", 1);
    conn.execute_batch(
        "ALTER TABLE ACCOUNTLIST_V1 ADD COLUMN DELETEDTIME TEXT;
         INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, CURRENCYID, INITIALBAL)
             VALUES (10, 'Euro ucet', 'Checking', 'Open', 1, 1234.56);
         INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, CURRENCYID, INITIALBAL)
             VALUES (11, 'Jenovy ucet', 'Cash', 'Open', 2, 1234.5);
         INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, CURRENCYID, INITIALBAL, DELETEDTIME)
             VALUES (12, 'Ucet v kosiku', 'Term', 'Open', 1, NULL, '2026-04-01T10:00:00');
         INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE, PARENTID) VALUES (100, 'Food', 1, -1);
         INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE, PARENTID) VALUES (101, 'Alko', 1, 100);
         INSERT INTO PAYEE_V1 (PAYEEID, PAYEENAME) VALUES (200, 'Dodavatel A');
         INSERT INTO PAYEE_V1 (PAYEEID, PAYEENAME) VALUES (201, 'Dodavatel B');
         INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, NOTES, CATEGID, TRANSDATE)
             VALUES (300, 10, -1, 200, 'Withdrawal', 12.34, 12.34, '', 'robenka', 100, '2026-01-05');
         INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, NOTES, CATEGID, TRANSDATE)
             VALUES (301, 11, -1, -1, 'Deposit', 5000.0, 5000.0, '', 'vyplata JPY', -1, '2026-02-01');
         INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, NOTES, CATEGID, TRANSDATE)
             VALUES (302, 10, 11, 201, 'Transfer', 100.0, 15000.0, 'R', 'mena', -1, '2026-03-03');
         INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, NOTES, CATEGID, TRANSDATE, DELETEDTIME)
             VALUES (303, 12, -1, -1, 'Withdrawal', 1.0, 1.0, '', 'kos', -1, '2026-03-10', '2026-04-01T10:00:00');",
    )
    .expect("fixtúra WI 250");
    drop(conn);
}

// ---------------------------------------------------------------------------
// (b) WRITE: účty, kategórie, príjemcovia, transakcie + kôš — jedna txn
// ---------------------------------------------------------------------------

#[test]
fn wi250_import_zapise_ucty_kategorie_prijemcov_transakcie_a_kos() {
    let dir = tmp_dir("wi250-write");
    let db = dir.join("scaffold.mmb");
    wi250_fixture(&db);
    let store = wi250_store();
    let (author, book) = wi250_setup(&store, "write");
    let limits = myhsn_core::modules::ModuleLimits::new(std::collections::BTreeMap::new());
    let file = open(&db);
    let out = import_mmb(&store, &limits, &author, &book, &file, "wi250-1")
        .expect("import MUSÍ prejsť (žiadna brána nesmie odmietnuť platnú fixtúru)");
    assert_eq!(out.skipped_already_applied, 0, "prvý import nič nepreskakuje");
    assert_eq!(out.applied, out.plan.ops.len(), "každá operácia plánu sa aplikovala");
    // počty per cieľová tabuľka (karta a) zodpovedajú skutočnosti (karta b)
    let per = |t: &str| -> usize {
        out.plan
            .per_table
            .iter()
            .find(|(n, _)| *n == t)
            .map(|(_, c)| *c)
            .expect("položka plánu")
    };
    assert_eq!(per("fin_account"), 3);
    assert_eq!(per("fin_category"), 2);
    assert_eq!(per("fin_payee"), 2);
    assert_eq!(per("fin_transaction"), 5, "Transfer = dva txn_create legy (txn_transfer rovnakú knihu odmieta)");
    let (acct, cat, pay, tx, applied, recs) = wi250_counts(&store);
    assert_eq!((acct, cat, pay, tx), (3, 2, 2, 5), "projekcia po zápise");
    // +1: aj `book_create` sám je fin.op s markerom (WI 186)
    assert_eq!(applied as usize, out.applied + 1, "fin_applied_op marker = aplikované operácie + book_create");
    assert!(recs >= out.applied as i64, "ledger kanál nesie appendnuté fin.op");
    // (f) kôš: D-09 žiadny hard delete — riadky žijú s trashed_on
    let s = store.lock().unwrap_or_else(|p| p.into_inner());
    let trashed_tx: i64 = s
        .read_conn()
        .query_row("SELECT COUNT(*) FROM fin_transaction WHERE trashed_on IS NOT NULL", [], |r| r.get(0))
        .expect("kôš transakcií");
    let trashed_ac: i64 = s
        .read_conn()
        .query_row("SELECT COUNT(*) FROM fin_account WHERE trashed_on IS NOT NULL", [], |r| r.get(0))
        .expect("kôš účtov");
    assert_eq!(trashed_tx, 1, "DELETEDTIME riadok → trashed_on, NIE zmazaný riadok");
    assert_eq!(trashed_ac, 1, "účet s DELETEDTIME → trashed_on");
    drop(s);
    drop(file);
}

// ---------------------------------------------------------------------------
// (c) IDEMPOTENCIA na hustote: druhý import = 0 nových riadkov v KAŽDEJ
// zapísanej tabuľke (fin_* + fin_applied_op + records) a tá istá mapa
// ---------------------------------------------------------------------------

#[test]
fn wi250_druhy_import_tejs_istej_fixtury_nepisa_nula_riadkov_v_ziadnej_tabulke() {
    let dir = tmp_dir("wi250-idem");
    let db = dir.join("scaffold.mmb");
    wi250_fixture(&db);
    let store = wi250_store();
    let (author, book) = wi250_setup(&store, "idem");
    let limits = myhsn_core::modules::ModuleLimits::new(std::collections::BTreeMap::new());
    let file = open(&db);
    let prvy = import_mmb(&store, &limits, &author, &book, &file, "wi250-1")
        .expect("prvý import");
    let pred = wi250_counts(&store);
    assert!(pred.0 > 0 && pred.3 > 0, "prvý import naozaj zapisoval");
    let druhy = import_mmb(&store, &limits, &author, &book, &file, "wi250-2")
        .expect("druhý import tej istej fixtúry MUSÍ prejsť bez chyby");
    assert_eq!(druhy.applied, 0, "druhý import NESMIE aplikovať ani jednu operáciu");
    assert_eq!(druhy.skipped_already_applied, prvy.applied, "všetko preskočené cez fin_applied_op");
    let po = wi250_counts(&store);
    assert_eq!(pred, po, "hustota: 0 nových riadkov v fin_account/fin_category/fin_payee/fin_transaction/fin_applied_op/records");
    // tá istá mapa: deterministické id plánu sú stabilné naprieč importami
    let plan2 = build_plan(&file, &book, "wi250-3", "EUR").expect("plán");
    assert_eq!(prvy.plan.ops, plan2.ops, "deterministické mapovanie (zdroj→cieľ) je stabilné");
    drop(file);
}

// ---------------------------------------------------------------------------
// (d) ROLLBACK: zlyhanie v polovici transakcie = žiadne polozapísané dáta
// (počty pred a po MUSIA byť identické, vrátane logu)
// ---------------------------------------------------------------------------

#[test]
fn wi250_rollback_zlyhaneho_importu_nezanecha_ziadne_polozapisane_data() {
    let dir = tmp_dir("wi250-rollback");
    let db = dir.join("scaffold.mmb");
    scaffold_db(&db);
    {
        let conn = Connection::open(&db).expect("scaffolding");
        add_currency(&conn, 1, "EUR", 100);
        conn.execute_batch(
            "INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, CURRENCYID, INITIALBAL)
                 VALUES (10, 'Raz', 'Checking', 'Open', 1, 10.0);
             INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, CURRENCYID, INITIALBAL)
                 VALUES (11, 'Raz', 'Term', 'Open', 1, 20.0);",
        )
        .expect("duplicitný názov účtu — UNIQUE až v projekcii, nie v pláne");
        drop(conn);
    }
    let store = wi250_store();
    let (author, book) = wi250_setup(&store, "rollback");
    let pred = wi250_counts(&store);
    let limits = myhsn_core::modules::ModuleLimits::new(std::collections::BTreeMap::new());
    let file = open(&db);
    let err = import_mmb(&store, &limits, &author, &book, &file, "wi250-4")
        .expect_err("duplicitný názov MUSÍ zlyhať — nie tichý partial");
    // brána chytí duplicitný názov skôr ako UNIQUE v projekcii — oboje
    // je menovitý kód (D-64); podstatný dôkaz je počet riadkov nižšie
    assert_eq!(err.code, "import_op_gate_rejected", "menovitý kód (D-64): {err:?}");
    let po = wi250_counts(&store);
    assert_eq!(pred, po, "rollback: účty/kategórie/príjemcovia/transakcie/marker/log pred a po identické");
    drop(file);
}

// ---------------------------------------------------------------------------
// (a) DRY-RUN writes nothing: bajty zdroja pred/po identické, žiadne
// -wal/-shm/-journal, UPDATE v read-only zdroji zlyhá, úložňa nezmenená
// (vzory wi247_nahlad_s_uctami_nezapise_db_sa_nezmeni_pred_a_po,
//  wi248_nahlad_s_prevodmi_nezapise_db_sa_nezmeni_pred_a_po)
// ---------------------------------------------------------------------------

#[test]
fn wi250_dry_run_nezapise_db_sa_nezmeni_pred_a_po() {
    let dir = tmp_dir("wi250-dryrun");
    let db = dir.join("scaffold.mmb");
    wi250_fixture(&db);
    let before = std::fs::read(&db).expect("bajty pred");
    let store = wi250_store();
    let (author, book) = wi250_setup(&store, "dry");
    let pred = wi250_counts(&store);
    let file = open(&db);
    let (preview, plan) = plan_import(&file, &book, "wi250-5", "EUR").expect("dry-run");
    // dry-run = to isté čo preview_mmb PLUS plán
    assert!(!preview.map_records.is_empty(), "preview zotrvalo (WI 223)");
    assert_eq!(plan.per_table.iter().map(|(_, c)| c).sum::<usize>(), 12, "plán počtov per tabuľka");
    assert!(!plan.ops.is_empty(), "plán operácií existuje bez zápisu");
    drop(file);
    let after = std::fs::read(&db).expect("bajty po");
    assert_eq!(before, after, "dry-run MUSÍ nezmeniť zdroj (bajty pred/po)");
    for suffix in ["-wal", "-shm", "-journal"] {
        assert!(
            !dir.join(format!("scaffold.mmb{suffix}")).exists(),
            "dry-run vytvoril vedľajší súbor {suffix}"
        );
    }
    let file = open(&db);
    let err = file
        .connection()
        .execute_batch("UPDATE ACCOUNTLIST_V1 SET INITIALBAL = 0")
        .expect_err("zápis do read-only zdroja MUSÍ zlyhať");
    assert!(
        err.to_string().to_lowercase().contains("readonly"),
        "chyba zápisu musí byť SQLite READ_ONLY: {err}"
    );
    drop(file);
    let po = wi250_counts(&store);
    assert_eq!(pred, po, "dry-run nesiahol do úložne (fin_* ani records)");
    let _ = author;
}

// ---------------------------------------------------------------------------
// (e) PENIAZE: minor units s mierkou ZDROJA — JPY SCALE=1 (0 miest) vs
// EUR SCALE=100 (2 miesta); uložené INTEGER hodnoty, nikdy f64, nikdy
// tiché 2 (nadväznosť na wi247_initialbal_minor_units_mierka_zdroja_...)
// ---------------------------------------------------------------------------

#[test]
fn wi250_import_uklada_peniaze_v_minor_units_s_mierkou_zdroja_jpy_vs_eur() {
    let dir = tmp_dir("wi250-scale");
    let db = dir.join("scaffold.mmb");
    wi250_fixture(&db);
    let store = wi250_store();
    let (author, book) = wi250_setup(&store, "scale");
    let limits = myhsn_core::modules::ModuleLimits::new(std::collections::BTreeMap::new());
    let file = open(&db);
    import_mmb(&store, &limits, &author, &book, &file, "wi250-6").expect("import");
    drop(file);
    let s = store.lock().unwrap_or_else(|p| p.into_inner());
    let q = |sql: &str| -> i64 {
        s.read_conn()
            .query_row(sql, [], |r| r.get::<_, i64>(0))
            .expect("hodnota")
    };
    // EUR SCALE=100 → 2 miesta: 1234.56 → 123456
    assert_eq!(
        q("SELECT initial_balance FROM fin_account WHERE name = 'Euro ucet'"),
        123_456,
        "EUR scale 100 → centy zo zdroja"
    );
    // JPY SCALE=1 → 0 miest: 1234.5 → 1235 (half away from zero), NIE 123450
    assert_eq!(
        q("SELECT initial_balance FROM fin_account WHERE name = 'Jenovy ucet'"),
        1_235,
        "JPY scale 1 → celé jeny, nie tiché 2"
    );
    // transakcie: EUR Withdrawal 12.34 → -1234; JPY Deposit 5000 → +5000
    let eur = q("SELECT t.amount FROM fin_transaction t JOIN fin_account a ON a.account_id = t.account_id WHERE a.name = 'Euro ucet' AND t.note = 'robenka'");
    assert_eq!(eur, -1_234, "Withdrawal = záporná suma v minor units EUR");
    let jpy = q("SELECT t.amount FROM fin_transaction t JOIN fin_account a ON a.account_id = t.account_id WHERE a.name = 'Jenovy ucet' AND t.note = 'vyplata JPY'");
    assert_eq!(jpy, 5_000, "JPY suma sa previedla mierkou JPY účta (0 miest), nie mierkou knihy");
    // Transfer: nohy v mierke príslušného účta (WI 248)
    let from = q("SELECT t.amount FROM fin_transaction t JOIN fin_account a ON a.account_id = t.account_id WHERE a.name = 'Euro ucet' AND t.note = 'mena'");
    let to = q("SELECT t.amount FROM fin_transaction t JOIN fin_account a ON a.account_id = t.account_id WHERE a.name = 'Jenovy ucet' AND t.note = 'mena'");
    assert_eq!(from, -10_000, "zdrojová noha: EUR minor, záporná");
    assert_eq!(to, 15_000, "cieľová noha: JPY minor (15000 jenov), kladná");
    drop(s);
}

// ===========================================================================
// WI 254 — N1 z review M2 #3083: `op_id` bez fingerprintu zdroja umožňoval
// cross-file tichý skip. Dva RÔZNE .mmb s rovnakým TRANSID: účty spadnú
// hlasno (UNIQUE → conflict), ale transakcie sa ticho preskočia (rovnaký
// op_id → skipped_already_applied). Dôsledok: druhý import INÉHO súboru
// pridá účty, jeho transakcie sa NEZAPÍŠU a report tvrdí, že boli.
// Fix: fingerprint obsahu zdroja vstupuje do derivácie `op_id`
// (source_fingerprint). Testy merajú POČTY per cieľová tabuľka pred a po.
// Žiadny `or_else`/`unwrap_or` (WI 235: prehltil READ_ONLY chybu a test
// klamal). Scaffholding je SYNTHETICKÝ — nie je to MMEX-om vygenerované.
// ===========================================================================

/// Fixtúra B (WI 254): **INÝ obsah** ako `wi250_fixture`, ale **rovnaké
/// TRANSID** (300, 301) → z nich odvodené cieľové `tx_id` sa zhodujú s
/// importom A. Účty/kategórie/príjemcovia majú vlastné zdrojové id
/// (20/21, 120, 220), aby ich operácie neskolíziovali skôr než
/// transakcie — presne N1 scenár: bez fingerprintu by pribudli účty a
/// transakcie by sa ticho preskočili. SYNTHETICKÝ scaffholding —
/// **nie je to MMEX-om vygenerované** (WI 216: 8 slotov prázdnych).
fn wi254_fixture_b(path: &Path) {
    scaffold_db(path);
    let conn = Connection::open(path).expect("scaffolding");
    add_currency(&conn, 1, "EUR", 100);
    conn.execute_batch(
        "INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, CURRENCYID, INITIALBAL)
             VALUES (20, 'Iny euro ucet', 'Checking', 'Open', 1, 99.99);
         INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, CURRENCYID, INITIALBAL)
             VALUES (21, 'Druhy iny ucet', 'Cash', 'Open', 1, 50.00);
         INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE, PARENTID) VALUES (120, 'Doprava', 1, -1);
         INSERT INTO PAYEE_V1 (PAYEEID, PAYEENAME) VALUES (220, 'Dodavatel Z');
         INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, NOTES, CATEGID, TRANSDATE)
             VALUES (300, 20, -1, 220, 'Withdrawal', 10.10, 10.10, '', 'iny obsah', 120, '2026-05-05');
         INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, NOTES, CATEGID, TRANSDATE)
             VALUES (301, 21, -1, -1, 'Deposit', 20.20, 20.20, '', 'druha ina', -1, '2026-05-06');",
    )
    .expect("fixtúra B WI 254");
    drop(conn);
}

/// **POVINNÝ DÔKAZ (karta WI 254):** import A do knihy, potom import B
/// (iný obsah, rovnaké TRANSID/cieľové id). B MUSÍ byť buď zapísaný, alebo
/// hlasno zamietnutý s menovitým kódom; NESMIE nastať tichý skip
/// transakcií. Merané počty per tabuľka: `fin_account`, `fin_category`,
/// `fin_payee`, `fin_transaction`, `fin_applied_op`, `records`.
#[test]
fn wi254_cross_file_import_s_rovnakym_transid_nesmie_ticho_preskocit_transakcie() {
    let dir = tmp_dir("wi254-crossfile");
    let db_a = dir.join("a.mmb");
    let db_b = dir.join("b.mmb");
    wi250_fixture(&db_a);
    wi254_fixture_b(&db_b);
    let store = wi250_store();
    let (author, book) = wi250_setup(&store, "crossfile");
    let limits = myhsn_core::modules::ModuleLimits::new(std::collections::BTreeMap::new());

    // --- import A --------------------------------------------------------
    let file_a = open(&db_a);
    let a = import_mmb(&store, &limits, &author, &book, &file_a, "wi254-A")
        .expect("import A MUSÍ prejsť (platná fixtúra)");
    assert_eq!(a.applied, a.plan.ops.len(), "import A aplikuje všetko");
    assert_eq!(a.skipped_already_applied, 0, "prvý import nič nepreskakuje");
    let po_a = wi250_counts(&store);
    assert_eq!(
        (po_a.0, po_a.1, po_a.2, po_a.3),
        (3, 2, 2, 5),
        "projekcia po A: 3 účty, 2 kategórie, 2 príjemcovia, 5 nohy transakcií"
    );

    // --- import B: INÝ obsah, rovnaké TRANSID ----------------------------
    let file_b = open(&db_b);
    let plan_b = build_plan(&file_b, &book, "wi254-B-plan", "EUR").expect("plán B");
    let txns_b = plan_b
        .per_table
        .iter()
        .find(|(t, _)| *t == "fin_transaction")
        .map(|(_, c)| *c)
        .expect("plán B má položku fin_transaction");
    assert!(
        txns_b > 0,
        "plán B tvrdí, že transakcie zapíše — report nesmie klamať (WI 235)"
    );

    let pred = wi250_counts(&store);
    let err = import_mmb(&store, &limits, &author, &book, &file_b, "wi254-B")
        .expect_err("B NESMIE vrátiť Ok so tichým skipped_already_applied (N1 #3083)");
    assert_eq!(
        err.code, "import_conflict_with_existing_data",
        "hlasný menovitý kód (D-64): {err:?}"
    );
    let po = wi250_counts(&store);
    assert_eq!(
        pred, po,
        "rollback: B nepridal ani jeden riadok (žiadne polozapísané dáta, D-37)"
    );
    assert_eq!(
        po, po_a,
        "po B je v úložni stále len projekcia importu A — B nebol tichý skip, padol hlasno"
    );
    drop(file_a);
    drop(file_b);
}

/// **Regresná poistka (karta WI 254):** import TEJ ISTEJ fixtúry dvakrát =
/// 0 nových riadkov v KAŽDEJ zapísanej tabuľke. Fingerprint obsahu zdroja
/// sa nesmie zlomiť tak, že by idempotencia D-35 prestala fungovať.
#[test]
fn wi254_druhy_import_tejs_istej_fixtury_nula_riadkov_regresia_idempotencie() {
    let dir = tmp_dir("wi254-idem");
    let db = dir.join("scaffold.mmb");
    wi250_fixture(&db);
    let store = wi250_store();
    let (author, book) = wi250_setup(&store, "idem254");
    let limits = myhsn_core::modules::ModuleLimits::new(std::collections::BTreeMap::new());
    let file = open(&db);
    let prvy = import_mmb(&store, &limits, &author, &book, &file, "wi254-1").expect("prvý import");
    let pred = wi250_counts(&store);
    assert!(pred.3 > 0, "prvý import naozaj zapisoval transakcie");
    let druhy = import_mmb(&store, &limits, &author, &book, &file, "wi254-2")
        .expect("druhý import tej istej fixtúry MUSÍ prejsť (idempotencia D-35)");
    assert_eq!(
        druhy.applied, 0,
        "rovnaký obsah → rovnaký fingerprint → rovnaké op_id → nič na aplikovanie"
    );
    assert_eq!(
        druhy.skipped_already_applied, prvy.applied,
        "všetko preskočené cez marker fin_applied_op"
    );
    let po = wi250_counts(&store);
    assert_eq!(
        pred, po,
        "0 nových riadkov v fin_account/fin_category/fin_payee/fin_transaction/fin_applied_op/records"
    );
    drop(file);
}

/// **Karta WI 254, tretí dôkaz:** fingerprint sa ZMENÍ, ak sa zmení obsah
/// zdroja — inak je idempotencia fiktívna. Zároveň: rovnaký obsah v INOM
/// súbore = tý istý fingerprint (idempotencia je viazaná na obsah, nie na
/// cestu) a cross-file zdroj s rovnakými ID má fingerprint INÝ → `op_id`
/// sa nezhodujú → tichý skip cross-file obsahu nie je možný.
#[test]
fn wi254_fingerprint_obsahu_zdroja_sa_zmeni_pri_zmene_obsahu() {
    let dir = tmp_dir("wi254-fingerprint");
    let db1 = dir.join("one.mmb");
    let db2 = dir.join("two.mmb");
    let db3 = dir.join("changed-note.mmb");
    let db4 = dir.join("changed-amount.mmb");
    let dbb = dir.join("b.mmb");
    wi250_fixture(&db1);
    wi250_fixture(&db2);
    let f1 = open(&db1);
    let f2 = open(&db2);
    let fp1 = source_fingerprint(&f1).expect("fingerprint 1");
    let fp2 = source_fingerprint(&f2).expect("fingerprint 2");
    assert_eq!(fp1, fp2, "rovnaký obsah v dvoch súboroch → tý istý fingerprint");
    assert_eq!(
        fp1,
        source_fingerprint(&f1).expect("fingerprint 1b"),
        "fingerprint je stabilný naprieč volaniami"
    );

    // zmena poznámky v jednom riadku → iný fingerprint
    wi250_fixture(&db3);
    {
        let c = Connection::open(&db3).expect("zmena poznámky");
        c.execute(
            "UPDATE CHECKINGACCOUNT_V1 SET NOTES = 'pozmenena' WHERE TRANSID = 301",
            [],
        )
        .expect("UPDATE poznámky");
    }
    let f3 = open(&db3);
    let fp3 = source_fingerprint(&f3).expect("fingerprint 3");
    assert_ne!(
        fp1, fp3,
        "zmena obsahu zdroja MUSÍ zmeniť fingerprint — inak je idempotencia fiktívna"
    );

    // zmena sumy → iný fingerprint
    wi250_fixture(&db4);
    {
        let c = Connection::open(&db4).expect("zmena sumy");
        c.execute(
            "UPDATE CHECKINGACCOUNT_V1 SET TRANSAMOUNT = 43.21 WHERE TRANSID = 300",
            [],
        )
        .expect("UPDATE sumy");
    }
    let f4 = open(&db4);
    let fp4 = source_fingerprint(&f4).expect("fingerprint 4");
    assert_ne!(fp1, fp4, "zmena sumy MUSÍ zmeniť fingerprint");
    assert_ne!(fp3, fp4, "dve rôzne zmeny obsahu → dva rôzne fingerprinty");

    // fixtúra B (iný súbor, rovnaké TRANSID) → iný fingerprint → iné op_id
    wi254_fixture_b(&dbb);
    let fb = open(&dbb);
    let fpb = source_fingerprint(&fb).expect("fingerprint B");
    assert_ne!(
        fp1, fpb,
        "cross-file zdroj má iný fingerprint → op_id sa nezhodujú → žiadny tichý skip"
    );
}
