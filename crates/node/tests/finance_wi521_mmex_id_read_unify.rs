#![cfg(feature = "module-finance")]
//! **WI 521 — KROK 2: ID riadku mapovanej MMEX tabuľky sa číta z MENA,
//! nie z pozície** (rozhodnutie riaditeľa #6017; nadväzuje na WI 516,
//! ktorý takto zjednotil `CHECKINGACCOUNT_V1.TRANSID`).
//!
//! Čo bolo merané (a prečo tento súbor existuje):
//! * na `main` `7e7b61f0` čítal náhľad ID riadku po **pozícii** 0 v
//!   22 miestach súboru `finance_mmex_map.rs` (`cell_i64(&row, 0)`),
//!   zatiaľ čo plán (`finance/mmex_import.rs`) čítal tú istú hodnotu podľa
//!   **mena** stĺpca (`pick_col` + `RowReader::i64v`);
//! * 10 z týchto miest je táto karta (zvyšných 12 má len jedno čítanie —
//!   druhý čítač neexistuje — a ostáva v baseline stráže
//!   `wi521_straz_nahlad_necita_id_mmex_riadku_po_pozicii`);
//! * v všetkých 9 tracknutých `.mmb` fixtúrach je ID stĺpec na `cid = 0`
//!   **a** je primárny kľúč (merané `PRAGMA table_info` nad 78
//!   existujúcimi dvojicami fixtúra × tabuľka), takže zjednotenie je na
//!   existujúcich dátach **no-op** — mení sa len správanie pri zdroji,
//!   kde prvý stĺpec ID nie je.
//!
//! Najdrahší prípad je `CURRENCYFORMATS_V1`: náhľadová mapa mieriek
//! (`scales_by_id` → `account_decimals`) je kľúčovaná ID meny. Ak prvý
//! stĺpec schémy nie je `CURRENCYID`, náhľad kľúčuje mierku cudzím číslom
//! a čiastky počíta v **zlých minor units** — nie že by zlyhal. Test
//! `wi521_currencyformats_currencyid_mimo_poziciu_0_sumy_sedia` to pinuje
//! číslom: fixtúra má `SCALE` ako prvý stĺpec a účet v mene s `SCALE =
//! 1000`, takže pre `TRANSAMOUNT = -20.75` je jediná správna hodnota
//! `-20750` (pred opravou `-2075`, lebo `SCALE = 100` inej meny sa čítal
//! ako ID `100`).
//!
//! Fixtúry sú clean-room: DDL stĺpcov je DOSLOVNE vypísané z
//! `sqlite_master` existujúcej fixtúry `tests/fixtures/mmex/full_v19.mmb`
//! (nie z kódu MMEX — D-104/D-87), len s presunutým / vynechaným ID
//! stĺpcom.

use node::modules::finance::mmex_import::build_plan;
use node::modules::finance_mmex::open_mmb_readonly;
use node::modules::finance_mmex_map::preview_mmb;
use rusqlite::Connection;
use std::path::{Path, PathBuf};

fn tmpdir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("myhsn-wi521-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dočasný adresár");
    dir
}

// --- DDL DOSLOVNE z sqlite_master plnej fixtúry full_v19.mmb -------------

#[rustfmt::skip]
const AUX_SCHEMA: &str = "
CREATE TABLE INFOTABLE_V1(INFOID integer not null primary key, INFONAME TEXT COLLATE NOCASE NOT NULL UNIQUE, INFOVALUE TEXT NOT NULL);
CREATE TABLE ACCOUNTLIST_V1(ACCOUNTID integer primary key, ACCOUNTNAME TEXT COLLATE NOCASE NOT NULL UNIQUE, ACCOUNTTYPE TEXT NOT NULL /* Cash, Checking, Term, Investment, Credit Card, Loan, Asset, Shares */, ACCOUNTNUM TEXT, STATUS TEXT NOT NULL /* Open, Closed */, NOTES TEXT, HELDAT TEXT, WEBSITE TEXT, CONTACTINFO TEXT, ACCESSINFO TEXT, INITIALBAL numeric, INITIALDATE TEXT, FAVORITEACCT TEXT NOT NULL, CURRENCYID integer NOT NULL, STATEMENTLOCKED integer, STATEMENTDATE TEXT, MINIMUMBALANCE numeric, CREDITLIMIT numeric, INTERESTRATE numeric, PAYMENTDUEDATE text, MINIMUMPAYMENT numeric);
CREATE TABLE CATEGORY_V1( CATEGID INTEGER PRIMARY KEY,  CATEGNAME TEXT NOT NULL COLLATE NOCASE,  ACTIVE INTEGER,  PARENTID INTEGER,  UNIQUE(CATEGNAME, PARENTID));
CREATE TABLE CHECKINGACCOUNT_V1(TRANSID integer primary key, ACCOUNTID integer NOT NULL, TOACCOUNTID integer, PAYEEID integer NOT NULL, TRANSCODE TEXT NOT NULL /* Withdrawal, Deposit, Transfer */, TRANSAMOUNT numeric NOT NULL, STATUS TEXT /* None, Reconciled, Void, Follow up, Duplicate */, TRANSACTIONNUMBER TEXT, NOTES TEXT, CATEGID integer, TRANSDATE TEXT, LASTUPDATEDTIME TEXT, DELETEDTIME TEXT, FOLLOWUPID integer, TOTRANSAMOUNT numeric, COLOR integer DEFAULT -1);
CREATE TABLE SPLITTRANSACTIONS_V1(SPLITTRANSID integer primary key, TRANSID integer NOT NULL, CATEGID integer, SPLITTRANSAMOUNT numeric, NOTES TEXT);
";

/// `CURRENCYFORMATS_V1` ako v reálnom MMEX: `CURRENCYID` prvý.
#[rustfmt::skip]
const CUR_NORMAL: &str = "CREATE TABLE CURRENCYFORMATS_V1(CURRENCYID integer primary key, CURRENCYNAME TEXT COLLATE NOCASE NOT NULL UNIQUE, PFX_SYMBOL TEXT, SFX_SYMBOL TEXT, DECIMAL_POINT TEXT, GROUP_SEPARATOR TEXT, UNIT_NAME TEXT COLLATE NOCASE, CENT_NAME TEXT COLLATE NOCASE, SCALE integer, BASECONVRATE numeric, CURRENCY_SYMBOL TEXT COLLATE NOCASE NOT NULL UNIQUE, CURRENCY_TYPE TEXT NOT NULL /* Fiat, Crypto */)";
/// Tá istá tabuľka, len `SCALE` presunutý na pozíciu 0. Schéma je
/// platná MMEX-ová (rovnakých 12 stĺpcov, `CURRENCYID` stále PK) —
/// náhľadové čítanie po pozícii z nej ale urobí `SCALE` ako ID meny.
#[rustfmt::skip]
const CUR_SCALE_FIRST: &str = "CREATE TABLE CURRENCYFORMATS_V1(SCALE integer, CURRENCYID integer primary key, CURRENCYNAME TEXT COLLATE NOCASE NOT NULL UNIQUE, PFX_SYMBOL TEXT, SFX_SYMBOL TEXT, DECIMAL_POINT TEXT, GROUP_SEPARATOR TEXT, UNIT_NAME TEXT COLLATE NOCASE, CENT_NAME TEXT COLLATE NOCASE, BASECONVRATE numeric, CURRENCY_SYMBOL TEXT COLLATE NOCASE NOT NULL UNIQUE, CURRENCY_TYPE TEXT NOT NULL /* Fiat, Crypto */)";

#[rustfmt::skip]
const PAYEE_NORMAL: &str = "CREATE TABLE PAYEE_V1(PAYEEID integer primary key, PAYEENAME TEXT COLLATE NOCASE NOT NULL UNIQUE, CATEGID integer, NUMBER TEXT, WEBSITE TEXT, NOTES TEXT, ACTIVE integer, PATTERN TEXT DEFAULT '')";
/// `PAYEENAME` prvý, `PAYEEID` druhý — pozícia 0 je TEXT, takže
/// náhľadové `cell_i64(&row, 0)` nedá ID vôbec (riadok sa ticho vynechá).
#[rustfmt::skip]
const PAYEE_NAME_FIRST: &str = "CREATE TABLE PAYEE_V1(PAYEENAME TEXT COLLATE NOCASE NOT NULL UNIQUE, PAYEEID integer primary key, CATEGID integer, NUMBER TEXT, WEBSITE TEXT, NOTES TEXT, ACTIVE integer, PATTERN TEXT DEFAULT '')";
/// Tabuľka bez `PAYEEID`: žiadny kandidát neexistuje, čítanie z mena
/// musí spadnúť na menovitú chybu — fallback na pozíciu je zakázaný.
#[rustfmt::skip]
const PAYEE_NO_ID_COL: &str = "CREATE TABLE PAYEE_V1(PAYEENAME TEXT COLLATE NOCASE NOT NULL UNIQUE, CATEGID integer, NUMBER TEXT, WEBSITE TEXT, NOTES TEXT, ACTIVE integer, PATTERN TEXT DEFAULT '')";

/// Mena: `CURRENCYID` 7 = Euro (SCALE 100), `CURRENCYID` 100 = Jen
/// (SCALE 1000). Vložené MENAMI, teda poradie stĺpcov schémy nerozhoduje.
/// Číslo 100 nie je náhoda: je to presne hodnota `SCALE` prvého riadku,
/// takže pri čítaní po pozícii sa mierka Euro (100) priradí k ID 100.
const CUR_INSERT: &str = "INSERT INTO CURRENCYFORMATS_V1 (CURRENCYID, CURRENCYNAME, SCALE, CURRENCY_SYMBOL, CURRENCY_TYPE) VALUES (7,'Euro',100,'EUR','Fiat'),(100,'Japonsky jen',1000,'JPY','Fiat')";

/// Účet 10 je v mene 100 (SCALE 1000 → 3 desatinné miesta).
const ACCT_INSERT: &str = "INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, FAVORITEACCT, CURRENCYID) VALUES (10,'Ucet v jene','Checking','Open','FALSE',100)";

const PAYEE_INSERT: &str =
    "INSERT INTO PAYEE_V1 (PAYEEID, PAYEENAME) VALUES (5,'Alza'),(6,'Tesco')";

/// Hlavičky: `TRANSID` 100 (účet 10, platba 5) a 200 (účet 10, platba 6).
const TXN_INSERT_PAYEES: &str = "INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, STATUS, NOTES, CATEGID, TRANSDATE, TOTRANSAMOUNT) VALUES (100,10,-1,5,'Withdrawal',-20.75,'','hlavicka 100',-1,'2026-01-05',-20.75),(200,10,-1,6,'Withdrawal',-1.00,'','hlavicka 200',-1,'2026-01-06',-1.00)";
/// Jedna hlavička + jeden split na ňu viazaný — split prináša `amount_minor`,
/// teda číslo, ktoré závisí od mierky peny.
const TXN_INSERT_SPLIT: &str = "INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, STATUS, NOTES, CATEGID, TRANSDATE, TOTRANSAMOUNT) VALUES (100,10,-1,-1,'Withdrawal',-20.75,'','hlavicka 100',-1,'2026-01-05',-20.75)";
const SPLIT_INSERT: &str = "INSERT INTO SPLITTRANSACTIONS_V1 (SPLITTRANSID, TRANSID, CATEGID, SPLITTRANSAMOUNT, NOTES) VALUES (150,100,-1,-20.75,'split a')";

fn build(path: &Path, currency_sql: &str, payee_sql: &str, txn_insert: &str, with_splits: bool) {
    let conn = Connection::open(path).expect("vytvoriť DB");
    conn.execute_batch(AUX_SCHEMA).expect("aux schéma");
    conn.execute(currency_sql, []).expect("CURRENCYFORMATS_V1");
    conn.execute(payee_sql, []).expect("PAYEE_V1");
    conn.execute_batch("PRAGMA user_version = 19;")
        .expect("user_version");
    conn.execute(
        "INSERT INTO INFOTABLE_V1 (INFOID, INFONAME, INFOVALUE) VALUES (1,'DATAVERSION','19'),(2,'USERNAME','wi521-nie-mmex'),(3,'BASECURRENCYID','7')",
        [],
    )
    .expect("INFOTABLE");
    conn.execute(CUR_INSERT, []).expect("mena");
    conn.execute(ACCT_INSERT, []).expect("účty");
    conn.execute(PAYEE_INSERT, []).expect("platby");
    conn.execute(txn_insert, []).expect("transakcie");
    if with_splits {
        conn.execute(SPLIT_INSERT, []).expect("splity");
    }
    drop(conn);
}

struct Measured {
    split_amounts: Vec<(i64, i64, Option<i64>)>, // (SPLITTRANSID, TRANSID, amount_minor)
    payee_ids: Vec<i64>,
    txn_ids: Vec<i64>,
    row_id_errors: Vec<(&'static str, i64, String)>,
    scale_warnings: Vec<String>,
    plan_result: String,
    plan_header: Vec<(i64, i64, String, u32)>,
    plan_currencies: Vec<(i64, String, u32)>,
}

fn measure(path: &Path) -> Measured {
    let file = open_mmb_readonly(path, 64 * 1024 * 1024).expect("fixtúra sa otvorí");
    let preview = preview_mmb(&file, "batch-wi521");

    let split_amounts = preview
        .splits_preview
        .iter()
        .map(|s| (s.source_id, s.trans_id, s.amount_minor))
        .collect();
    let payee_ids = preview
        .map_records
        .iter()
        .filter(|r| r.target_table == "fin_payee")
        .map(|r| r.source_id)
        .collect();
    let txn_ids = preview
        .map_records
        .iter()
        .filter(|r| r.target_table == "fin_transaction")
        .map(|r| r.source_id)
        .collect();
    let row_id_errors = preview
        .errors
        .iter()
        .filter(|e| e.code == "mmex_row_id_missing")
        .map(|e| (e.source_table, e.source_id, e.code.to_string()))
        .collect();
    let scale_warnings = preview
        .warnings
        .iter()
        .filter(|w| w.starts_with("split_sum_") || w.contains("scale_unknown"))
        .cloned()
        .collect();

    let (plan_result, plan_header, plan_currencies) =
        match build_plan(&file, "book-wi521", "batch-wi521", "EUR") {
            Ok(plan) => (
                "Ok".to_string(),
                plan.header_minor
                    .iter()
                    .map(|(k, (m, c, d))| (*k, *m, c.clone(), *d))
                    .collect(),
                plan.currencies
                    .iter()
                    .map(|(k, (c, d))| (*k, c.clone(), *d))
                    .collect(),
            ),
            Err(e) => (format!("Err:{}", e.code), Vec::new(), Vec::new()),
        };

    Measured {
        split_amounts,
        payee_ids,
        txn_ids,
        row_id_errors,
        scale_warnings,
        plan_result,
        plan_header,
        plan_currencies,
    }
}

/// `CURRENCYID` mimo pozície 0: náhľad aj plán musia počítať sumy v
/// rovnakých (správnych) minor units. Pinované číslom.
#[test]
fn wi521_currencyformats_currencyid_mimo_poziciu_0_sumy_sedia() {
    // (a) bežné MMEX poradie — referenčné čísla
    let dir = tmpdir("cur-normal");
    let path = dir.join("cur-normal.mmb");
    build(&path, CUR_NORMAL, PAYEE_NORMAL, TXN_INSERT_SPLIT, true);
    let normal = measure(&path);
    println!("== CURRENCYID@0: splits = {:?}", normal.split_amounts);
    assert_eq!(
        normal.split_amounts,
        vec![(150, 100, Some(-20750))],
        "účet je v mene s SCALE=1000, takže -20.75 = -20750 minor units"
    );
    assert_eq!(
        normal.plan_currencies,
        vec![(7, "EUR".to_string(), 2), (100, "JPY".to_string(), 3)],
        "plán číta mierky podľa ID — obe meny"
    );
    assert_eq!(
        normal.plan_header,
        vec![(100, -20750, "JPY".to_string(), 3)],
        "hlavička transakcie v minor units tej istej meny"
    );

    // (b) `SCALE` prvý, `CURRENCYID` druhý — TO ISTÉ čísla.
    // Pred opravou tu náhľad kľúčoval mierku hodnotou SCALE (100) a
    // účet s CURRENCYID=100 dostal mierku Eura → -2075 namiesto -20750.
    let dir2 = tmpdir("cur-swapped");
    let path2 = dir2.join("cur-swapped.mmb");
    build(
        &path2,
        CUR_SCALE_FIRST,
        PAYEE_NORMAL,
        TXN_INSERT_SPLIT,
        true,
    );
    let swapped = measure(&path2);
    println!(
        "== SCALE@0/CURRENCYID@1: splits = {:?}",
        swapped.split_amounts
    );
    assert_eq!(
        swapped.split_amounts,
        vec![(150, 100, Some(-20750))],
        "poradie stĺpcov nesmie meniť minor units — pred opravou tu bolo -2075"
    );
    assert_eq!(swapped.plan_header, normal.plan_header);
    assert_eq!(swapped.plan_currencies, normal.plan_currencies);
    assert!(
        swapped.scale_warnings.is_empty(),
        "žiadne split_sum/scale_unknown varovanie: {:?}",
        swapped.scale_warnings
    );
    assert!(
        swapped.row_id_errors.is_empty(),
        "žiadne mmex_row_id_missing: {:?}",
        swapped.row_id_errors
    );
    assert_eq!(swapped.plan_result, "Ok");
}

/// `PAYEEID` mimo pozície 0: náhľad aj plán vidia to isté ID platby.
/// Pred opravou náhľad nedal ID vôbec (pozícia 0 je TEXT) → 0 platieb a
/// prasknuté väzby transakcií.
#[test]
fn wi521_payeeid_mimo_poziciu_0_nahlad_a_plan_rovnake_id() {
    let dir = tmpdir("payee-normal");
    let path = dir.join("payee-normal.mmb");
    build(&path, CUR_NORMAL, PAYEE_NORMAL, TXN_INSERT_PAYEES, false);
    let normal = measure(&path);
    println!("== PAYEEID@0: payee ids = {:?}", normal.payee_ids);
    assert_eq!(normal.payee_ids, vec![5, 6]);
    assert_eq!(normal.txn_ids, vec![100, 200]);

    let dir2 = tmpdir("payee-swapped");
    let path2 = dir2.join("payee-swapped.mmb");
    build(
        &path2,
        CUR_NORMAL,
        PAYEE_NAME_FIRST,
        TXN_INSERT_PAYEES,
        false,
    );
    let swapped = measure(&path2);
    println!(
        "== PAYEENAME@0/PAYEEID@1: payee ids = {:?}",
        swapped.payee_ids
    );
    assert_eq!(
        swapped.payee_ids,
        vec![5, 6],
        "poradie stĺpcov nesmie zrušiť mapovanie platieb"
    );
    assert_eq!(swapped.txn_ids, normal.txn_ids);
    assert!(
        swapped.row_id_errors.is_empty(),
        "{:?}",
        swapped.row_id_errors
    );
    assert_eq!(swapped.plan_result, "Ok");
    assert_eq!(normal.plan_result, "Ok");
}

/// `PAYEE_V1` bez `PAYEEID`: náhľad hlási menovitý `mmex_row_id_missing`
/// RAZ (pravda o tabuľke, nie o riadku) a nemapuje žiadny riadok; plán
/// končí menovitou chybou. Žiadny fallback na pozíciu 0.
#[test]
fn wi521_chybajuci_id_stlpec_menovita_chyba_nahlad_a_plan() {
    let dir = tmpdir("payee-noid");
    let path = dir.join("payee-noid.mmb");
    let conn = Connection::open(&path).expect("vytvoriť DB");
    conn.execute_batch(AUX_SCHEMA).expect("aux schéma");
    conn.execute(CUR_NORMAL, []).expect("CURRENCYFORMATS_V1");
    conn.execute(PAYEE_NO_ID_COL, [])
        .expect("PAYEE_V1 bez PAYEEID");
    conn.execute_batch("PRAGMA user_version = 19;")
        .expect("user_version");
    conn.execute(
        "INSERT INTO INFOTABLE_V1 (INFOID, INFONAME, INFOVALUE) VALUES (1,'DATAVERSION','19'),(2,'USERNAME','wi521-nie-mmex'),(3,'BASECURRENCYID','7')",
        [],
    )
    .expect("INFOTABLE");
    conn.execute(CUR_INSERT, []).expect("mena");
    conn.execute(ACCT_INSERT, []).expect("účty");
    conn.execute(
        "INSERT INTO PAYEE_V1 (PAYEENAME) VALUES ('Alza'),('Tesco')",
        [],
    )
    .expect("platby bez ID stĺpca");
    drop(conn);

    let m = measure(&path);
    println!("== PAYEE_V1 bez PAYEEID: errors = {:?}", m.row_id_errors);
    assert_eq!(
        m.row_id_errors,
        vec![("PAYEE_V1", 0, "mmex_row_id_missing".to_string())],
        "chýbajúci stĺpec sa hlási RAZ, nie toľkokrát koľko je riadkov"
    );
    assert!(
        m.payee_ids.is_empty(),
        "bez ID stĺpca sa nesmie mapovať žiadna platba: {:?}",
        m.payee_ids
    );
    assert_eq!(
        m.plan_result, "Err:mmex_unreadable",
        "plán končí menovitou chybou, nie tichým počtom 0"
    );
}
