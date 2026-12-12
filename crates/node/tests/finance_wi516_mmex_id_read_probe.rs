#![cfg(feature = "module-finance")]
//! **WI 516 — ID transakcie číta v MMEX importe z MENA stĺpca `TRANSID`,
//! a to JEDNOU spoločnou funkciou** (rozhodnutie riaditeľa #6017,
//! varianta A). Tento súbor už nielen meria — pinuje novú realitu:
//! náhľad aj plán vidia to isté ID bez ohľadu na poradie stĺpcov.
//!
//! Kde je to jedno čítanie (merané na `main` `13f9e084`):
//! * pravidlo aj koercia sú v `finance_mmex_map::txn_id_of` (náhľadová
//!   sekcia `CHECKINGACCOUNT_V1` ju volá priamo na `RowView`),
//! * plán (`finance/mmex_import.rs`) ju volá cez `PlanRow` — most na
//!   `rusqlite::Row` — a názov stĺpca pre `ORDER BY` berie z
//!   `finance_mmex_map::txn_id_column`, teda z tej istej definície.
//!
//! Pred opravou (zmerané v prvom kroku, commit `7cd1bee`): náhľad čítal
//! **pozíciu** 0, plán **meno**. Fixtúra s `TRANSID` na pozícii 3 dala
//! náhľadu `[10, 10]` (= `ACCOUNTID`) a plánu `[100, 200]`; náhľad
//! zamietol platné splity 150/151 a prijal prasknutý 152, súčtový guard
//! hlásil `split_sum_mismatch` a `build_plan` zlyhal
//! `import_split_header_missing`. Staré meno testu
//! `rozide_nahlad_a_plan` by po oprave **klamalo**, preto je premenované:
//! test teraz pinuje zhodu, nie rozdiel.
//!
//! Fixtúry: `CHECKINGACCOUNT_V1` so stĺpcami prevzatými DOSLOVNE zo
//! `sqlite_master` existujúcej fixtúry `tests/fixtures/mmex/full_v19.mmb`
//! (clean-room: vypísané z DB, nie z kódu MMEX — D-104/D-87), len s
//! `TRANSID` (a) na pozícii 0, (b) na pozícii 3, (c) vôbec, (d) bez
//! primárneho kľúča, aby `NULL` bol vôbec vložiť. `SPLITTRANSACTIONS_V1`
//! doslovne z tej istej schémy, s riadkami viazanými na tieto ID.
//!
//! Čo strážia mená testov (DOSLOVNE to, čo pinujú):
//! * `wi516_id_read_transid_pozicia_0_nahlad_a_plan_rovnake_id` — bežné
//!   MMEX poradie: náhľad mapuje ID 100/200, splity 150/151 prejdú,
//!   prasknutý 152 je menovitý `mmex_dangling_ref`, `build_plan` je `Ok`
//!   s hlavičkami 100/200 a `plan_import` nadviaže oba splity.
//! * `wi516_id_read_transid_pozicia_3_nahlad_a_plan_rovnake_id` — to
//!   isté s `TRANSID` na pozícii 3: poradie stĺpcov nerozdelí náhľad od
//!   plánu, obe strany vidia `[100, 200]`, splity 150/151 prijaté, 152
//!   zamietnutý, `build_plan` `Ok`.
//! * `wi516_id_read_chybajuci_stlpec_transid_menovita_chyba_nahlad` —
//!   tabuľka bez `TRANSID`: náhľad hlási menovitý `mmex_txn_id_missing`
//!   (raz, nie ticho) a žiadna transakcia sa nemapuje.
//! * `wi516_id_read_chybajuci_stlpec_transid_menovita_chyba_plan` — tá
//!   istá tabuľka: plán končí `Err:mmex_txn_id_missing`, nie
//!   `mmex_unreadable` (ten nesie dve pravdy: SQL zlyhal aj stĺpec
//!   chýba).
//! * `wi516_id_read_transid_textova_bunka_rovna_koercia_nahlad_i_plan` —
//!   `TRANSID` uložený ako TEXT `'100'`: náhľad aj plán čítajú 100/200,
//!   lebo koercia bunky je jedna (pred opravou plán končil
//!   `mmex_txn_row_invalid`).
//! * `wi516_id_read_null_transid_menovita_chyba_nie_split_header_missing`
//!   — hlavička s `NULL` TRANSID a split viazaný na jej ID: obe strany
//!   hlásia `mmex_txn_id_missing`; obranná vetva
//!   `import_split_header_missing` z tohto vstupu nedosiahnuteľná.

use node::modules::finance::mmex_import::{build_plan, plan_import};
use node::modules::finance_mmex::open_mmb_readonly;
use node::modules::finance_mmex_map::preview_mmb;
use rusqlite::Connection;
use std::path::{Path, PathBuf};

fn tmpdir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("myhsn-wi516-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dočasný adresár");
    dir
}

/// Schémy DOSLOVNE z `sqlite_master` existujúcej fixtúry
/// `tests/fixtures/mmex/full_v19.mmb` (clean-room: vypísané z DB, nie
/// z kódu MMEX). `CHECKINGACCOUNT_V1` v štyroch variantoch — rovnakých
/// 16 stĺpcov, len `TRANSID` (a) prvý, (b) štvrtý, (c) chýba,
/// (d) bez primárneho kľúča (aby `NULL` prežil).
#[rustfmt::skip]
const CHECKING_NORMAL: &str = "CREATE TABLE CHECKINGACCOUNT_V1(TRANSID integer primary key, ACCOUNTID integer NOT NULL, TOACCOUNTID integer, PAYEEID integer NOT NULL, TRANSCODE TEXT NOT NULL /* Withdrawal, Deposit, Transfer */, TRANSAMOUNT numeric NOT NULL, STATUS TEXT /* None, Reconciled, Void, Follow up, Duplicate */, TRANSACTIONNUMBER TEXT, NOTES TEXT, CATEGID integer, TRANSDATE TEXT, LASTUPDATEDTIME TEXT, DELETEDTIME TEXT, FOLLOWUPID integer, TOTRANSAMOUNT numeric, COLOR integer DEFAULT -1)";
#[rustfmt::skip]
const CHECKING_SWAPPED: &str = "CREATE TABLE CHECKINGACCOUNT_V1(ACCOUNTID integer NOT NULL, TOACCOUNTID integer, PAYEEID integer NOT NULL, TRANSID integer primary key, TRANSCODE TEXT NOT NULL /* Withdrawal, Deposit, Transfer */, TRANSAMOUNT numeric NOT NULL, STATUS TEXT /* None, Reconciled, Void, Follow up, Duplicate */, TRANSACTIONNUMBER TEXT, NOTES TEXT, CATEGID integer, TRANSDATE TEXT, LASTUPDATEDTIME TEXT, DELETEDTIME TEXT, FOLLOWUPID integer, TOTRANSAMOUNT numeric, COLOR integer DEFAULT -1)";
#[rustfmt::skip]
const CHECKING_NO_TRANSID: &str = "CREATE TABLE CHECKINGACCOUNT_V1(ACCOUNTID integer NOT NULL, TOACCOUNTID integer, PAYEEID integer NOT NULL, TRANSCODE TEXT NOT NULL, TRANSAMOUNT numeric NOT NULL, STATUS TEXT, TRANSACTIONNUMBER TEXT, NOTES TEXT, CATEGID integer, TRANSDATE TEXT, LASTUPDATEDTIME TEXT, DELETEDTIME TEXT, FOLLOWUPID integer, TOTRANSAMOUNT numeric, COLOR integer DEFAULT -1)";
#[rustfmt::skip]
const CHECKING_NULLABLE: &str = "CREATE TABLE CHECKINGACCOUNT_V1(TRANSID integer, ACCOUNTID integer NOT NULL, TOACCOUNTID integer, PAYEEID integer NOT NULL, TRANSCODE TEXT NOT NULL, TRANSAMOUNT numeric NOT NULL, STATUS TEXT, TRANSACTIONNUMBER TEXT, NOTES TEXT, CATEGID integer, TRANSDATE TEXT, LASTUPDATEDTIME TEXT, DELETEDTIME TEXT, FOLLOWUPID integer, TOTRANSAMOUNT numeric, COLOR integer DEFAULT -1)";
#[rustfmt::skip]
const CHECKING_TEXT_ID: &str = "CREATE TABLE CHECKINGACCOUNT_V1(TRANSID text primary key, ACCOUNTID integer NOT NULL, TOACCOUNTID integer, PAYEEID integer NOT NULL, TRANSCODE TEXT NOT NULL, TRANSAMOUNT numeric NOT NULL, STATUS TEXT, TRANSACTIONNUMBER TEXT, NOTES TEXT, CATEGID integer, TRANSDATE TEXT, LASTUPDATEDTIME TEXT, DELETEDTIME TEXT, FOLLOWUPID integer, TOTRANSAMOUNT numeric, COLOR integer DEFAULT -1)";
#[rustfmt::skip]
const SPLIT_VERBATIM: &str = "CREATE TABLE SPLITTRANSACTIONS_V1(SPLITTRANSID integer primary key, TRANSID integer NOT NULL, CATEGID integer, SPLITTRANSAMOUNT numeric, NOTES TEXT)";
/// Scaffholding tvar s `DELETEDTIME` (kôš splitu) — rovnaký, aký používa
/// scaffholding WI 244/256/258. Merané: žiadna z 9 tracknutých `.mmb`
/// fixtúr tento stĺpec v `SPLITTRANSACTIONS_V1` nemá.
#[rustfmt::skip]
const SPLIT_WITH_DELETEDTIME: &str = "CREATE TABLE SPLITTRANSACTIONS_V1(SPLITTRANSID integer primary key, TRANSID integer NOT NULL, CATEGID integer, SUBCATEGID integer, SPLITTRANSAMOUNT numeric, NOTES TEXT, DELETEDTIME TEXT)";
#[rustfmt::skip]
const AUX_SCHEMA: &str = "
CREATE TABLE INFOTABLE_V1(INFOID integer not null primary key, INFONAME TEXT COLLATE NOCASE NOT NULL UNIQUE, INFOVALUE TEXT NOT NULL);
CREATE TABLE ACCOUNTLIST_V1(ACCOUNTID integer primary key, ACCOUNTNAME TEXT COLLATE NOCASE NOT NULL UNIQUE, ACCOUNTTYPE TEXT NOT NULL /* Cash, Checking, Term, Investment, Credit Card, Loan, Asset, Shares */, ACCOUNTNUM TEXT, STATUS TEXT NOT NULL /* Open, Closed */, NOTES TEXT, HELDAT TEXT, WEBSITE TEXT, CONTACTINFO TEXT, ACCESSINFO TEXT, INITIALBAL numeric, INITIALDATE TEXT, FAVORITEACCT TEXT NOT NULL, CURRENCYID integer NOT NULL, STATEMENTLOCKED integer, STATEMENTDATE TEXT, MINIMUMBALANCE numeric, CREDITLIMIT numeric, INTERESTRATE numeric, PAYMENTDUEDATE text, MINIMUMPAYMENT numeric);
CREATE TABLE CURRENCYFORMATS_V1(CURRENCYID integer primary key, CURRENCYNAME TEXT COLLATE NOCASE NOT NULL UNIQUE, PFX_SYMBOL TEXT, SFX_SYMBOL TEXT, DECIMAL_POINT TEXT, GROUP_SEPARATOR TEXT, UNIT_NAME TEXT COLLATE NOCASE, CENT_NAME TEXT COLLATE NOCASE, SCALE integer, BASECONVRATE numeric, CURRENCY_SYMBOL TEXT COLLATE NOCASE NOT NULL UNIQUE, CURRENCY_TYPE TEXT NOT NULL /* Fiat, Crypto */);
CREATE TABLE CATEGORY_V1( CATEGID INTEGER PRIMARY KEY,  CATEGNAME TEXT NOT NULL COLLATE NOCASE,  ACTIVE INTEGER,  PARENTID INTEGER,  UNIQUE(CATEGNAME, PARENTID));
CREATE TABLE PAYEE_V1(PAYEEID integer primary key, PAYEENAME TEXT COLLATE NOCASE NOT NULL UNIQUE, CATEGID integer, NUMBER TEXT, WEBSITE TEXT, NOTES TEXT, ACTIVE integer, PATTERN TEXT DEFAULT '');
";

/// Vloží dve hlavičky menami stĺpcov — `TRANSID` vynecháva, len čo
/// schéma tento stĺpec nemá.
const TXN_INSERT: &str = "INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, STATUS, NOTES, CATEGID, TRANSDATE, TOTRANSAMOUNT) VALUES (100,10,-1,-1,'Withdrawal',-50.0,'','hlavicka 100',-1,'2026-01-05',-50.0),(200,10,-1,-1,'Deposit',30.0,'','hlavicka 200',-1,'2026-01-06',30.0)";
const TXN_INSERT_NO_TRANSID: &str = "INSERT INTO CHECKINGACCOUNT_V1 (ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, STATUS, NOTES, CATEGID, TRANSDATE, TOTRANSAMOUNT) VALUES (10,-1,-1,'Withdrawal',-50.0,'','hlavicka bez TRANSID',-1,'2026-01-05',-50.0),(10,-1,-1,'Deposit',30.0,'','hlavicka bez TRANSID 2',-1,'2026-01-06',30.0)";
/// Prvá hlavička má `TRANSID` NULL (schéma bez primárneho kľúča to
/// dovoľuje) — ID, ku ktorému sa viaže split 150, teda v zdroji NIE JE.
const TXN_INSERT_NULL_ID: &str = "INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, STATUS, NOTES, CATEGID, TRANSDATE, TOTRANSAMOUNT) VALUES (NULL,10,-1,-1,'Withdrawal',-50.0,'','hlavicka bez ID',-1,'2026-01-05',-50.0),(200,10,-1,-1,'Deposit',30.0,'','hlavicka 200',-1,'2026-01-06',30.0)";

/// Postaví `.mmb` variant (`checking_sql` + `txn_insert` rozhodujú).
/// Údaje zámerné: `ACCOUNTID=10` sa číselne kryje s `TRANSID=10` splitu
/// 152 — presne tá kolízia, ktorú náhľadové čítanie po pozícii zamieňa.
/// Scaffholding (nie MMEX-om generovaný), `user_version=19`,
/// `DATAVERSION=19`.
fn build_fixture(path: &Path, checking_sql: &str, txn_insert: &str) {
    build_fixture_splits(
        path,
        checking_sql,
        txn_insert,
        SPLIT_VERBATIM,
        "INSERT INTO SPLITTRANSACTIONS_V1 (SPLITTRANSID, TRANSID, CATEGID, SPLITTRANSAMOUNT, NOTES) VALUES (150,100,-1,-20.75,'split a'),(151,100,-1,-29.25,NULL),(152,10,-1,-5.00,'dangling TRANSID=10')",
    );
}

/// Rovnaká fixtúra s inou schémou/vložením `SPLITTRANSACTIONS_V1` —
/// kvôli košu (DELETEDTIME), ktorý žiadna tracknutá fixtúra nemá (merané
/// `PRAGMA table_info` nad všetkými 9 `.mmb`: stĺpec DELETEDTIME v
/// SPLITTRANSACTIONS_V1 nie je nigde). Tvar schémy je scaffholding rovnaký
/// ako WI 244/256/258 (`DELETEDTIME TEXT`), nie DDL z fixtúry.
fn build_fixture_splits(
    path: &Path,
    checking_sql: &str,
    txn_insert: &str,
    split_sql: &str,
    split_insert: &str,
) {
    let conn = Connection::open(path).expect("vytvoriť DB");
    conn.execute_batch(AUX_SCHEMA).expect("aux schéma");
    conn.execute(checking_sql, []).expect("CHECKINGACCOUNT_V1");
    conn.execute(split_sql, []).expect("SPLITTRANSACTIONS_V1");
    conn.execute_batch("PRAGMA user_version = 19;")
        .expect("user_version");
    conn.execute(
        "INSERT INTO INFOTABLE_V1 (INFOID, INFONAME, INFOVALUE) VALUES (1,'DATAVERSION','19'),(2,'USERNAME','wi516-nie-mmex'),(3,'BASECURRENCYID','7')",
        [],
    )
    .expect("INFOTABLE");
    conn.execute(
        "INSERT INTO CURRENCYFORMATS_V1 (CURRENCYID, CURRENCYNAME, SCALE, CURRENCY_SYMBOL, CURRENCY_TYPE) VALUES (7,'Euro',100,'EUR','Fiat')",
        [],
    )
    .expect("mena");
    conn.execute(
        "INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, FAVORITEACCT, CURRENCYID) VALUES (10,'Hlavny ucet','Checking','Open','FALSE',7),(20,'Druhy ucet','Checking','Open','FALSE',7)",
        [],
    )
    .expect("účty");
    // hlavičky: TRANSID 100 (Withdrawal -50.00), 200 (Deposit +30.00)
    conn.execute(txn_insert, []).expect("transakcie");
    // splity: 150+151 viazané na TRANSID=100 (súčet -50.00 = hlavička),
    // 152 viazaný na TRANSID=10 — taký TRANSID v CHECKINGACCOUNT_V1 NIE JE
    // (10 je len ACCOUNTID), takže je prasknutý v každom poradí stĺpcov
    conn.execute(split_insert, []).expect("splity");
    drop(conn);
}

/// Nameraný stav oboch strán importu pre jednu fixtúru.
struct Measured {
    nahlad_txn_ids: Vec<i64>,
    nahlad_splits: Vec<(i64, i64, Option<i64>)>, // (SPLITTRANSID, TRANSID, amount_minor)
    nahlad_dangling_splits: Vec<i64>,            // source_id zamietnutých splitov
    nahlad_sum_warnings: Vec<String>,
    nahlad_txn_id_errors: Vec<(i64, String)>, // (source_id, code) pre CHECKINGACCOUNT_V1
    nahlad_txn_count: (usize, usize, usize),  // (total, mapped, errors)
    plan_header_keys: Vec<i64>,
    plan_result: String, // "Ok" alebo "Err:<code>"
}

fn measure(path: &Path) -> Measured {
    let file = open_mmb_readonly(path, 64 * 1024 * 1024).expect("fixtúra sa otvorí");
    let preview = preview_mmb(&file, "batch-wi516");

    let nahlad_txn_ids: Vec<i64> = preview
        .map_records
        .iter()
        .filter(|r| r.target_table == "fin_transaction")
        .map(|r| r.source_id)
        .collect();
    let nahlad_splits: Vec<(i64, i64, Option<i64>)> = preview
        .splits_preview
        .iter()
        .map(|s| (s.source_id, s.trans_id, s.amount_minor))
        .collect();
    let nahlad_dangling_splits: Vec<i64> = preview
        .errors
        .iter()
        .filter(|e| e.source_table == "SPLITTRANSACTIONS_V1" && e.code == "mmex_dangling_ref")
        .map(|e| e.source_id)
        .collect();
    let nahlad_sum_warnings: Vec<String> = preview
        .warnings
        .iter()
        .filter(|w| w.starts_with("split_sum_"))
        .cloned()
        .collect();
    let nahlad_txn_id_errors: Vec<(i64, String)> = preview
        .errors
        .iter()
        .filter(|e| e.source_table == "CHECKINGACCOUNT_V1" && e.code == "mmex_txn_id_missing")
        .map(|e| (e.source_id, e.code.to_string()))
        .collect();
    let nahlad_txn_count = preview
        .counts
        .iter()
        .find(|c| c.source_table == "CHECKINGACCOUNT_V1")
        .map(|c| (c.total, c.mapped, c.errors))
        .unwrap_or((0, 0, 0));

    let plan_result;
    let plan_header_keys: Vec<i64>;
    match build_plan(&file, "book-wi516", "batch-wi516", "EUR") {
        Ok(plan) => {
            plan_result = "Ok".to_string();
            plan_header_keys = plan.header_minor.keys().copied().collect();
            let _ = plan;
        }
        Err(e) => {
            plan_result = format!("Err:{}", e.code);
            plan_header_keys = Vec::new();
        }
    }

    Measured {
        nahlad_txn_ids,
        nahlad_splits,
        nahlad_dangling_splits,
        nahlad_sum_warnings,
        nahlad_txn_id_errors,
        nahlad_txn_count,
        plan_header_keys,
        plan_result,
    }
}

fn print_columns(path: &Path) -> Vec<String> {
    let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("otvoriť na čítanie");
    let mut stmt = conn
        .prepare("PRAGMA table_info(CHECKINGACCOUNT_V1)")
        .expect("PRAGMA table_info");
    stmt.query_map([], |r| r.get::<_, String>(1))
        .expect("query_map")
        .flatten()
        .collect()
}

/// Obe fixtúry s `TRANSID` (pozícia 0 aj 3) musia dať TO ISTÉ — to je
/// obsah rozhodnutia #6017. Spoločné asercie, aby sa nemohli rozísť.
fn assert_new_reality(m: &Measured) {
    // náhľad: ID transakcií = skutočné TRANSID, nie prvý stĺpec schémy
    assert_eq!(
        m.nahlad_txn_ids,
        vec![100, 200],
        "náhľad musí vidieť TRANSID"
    );
    // splity 150/151 prešli (TRANSID=100 existuje), sumy v minor units
    assert_eq!(
        m.nahlad_splits,
        vec![(150, 100, Some(-2075)), (151, 100, Some(-2925))]
    );
    // split 152 (TRANSID=10) je prasknutý a náhľad ho menovito zamietne
    assert_eq!(m.nahlad_dangling_splits, vec![152]);
    // súčet splitov sedí k hlavičke → žiadne split_sum varovanie
    assert!(
        m.nahlad_sum_warnings.is_empty(),
        "{:?}",
        m.nahlad_sum_warnings
    );
    // žiadne riadky neboli zahodené pre čítanie ID
    assert!(
        m.nahlad_txn_id_errors.is_empty(),
        "{:?}",
        m.nahlad_txn_id_errors
    );
    // plán: hlavičky kľúčované tým istým ID, bez chyby
    assert_eq!(m.plan_result, "Ok");
    assert_eq!(m.plan_header_keys, vec![100, 200]);
}

#[test]
fn wi516_id_read_transid_pozicia_0_nahlad_a_plan_rovnake_id() {
    let dir = tmpdir("normal");
    let path = dir.join("normal.mmb");
    build_fixture(&path, CHECKING_NORMAL, TXN_INSERT);

    let cols = print_columns(&path);
    assert_eq!(cols[0], "TRANSID", "fixtúra musí mať TRANSID na pozícii 0");

    let m = measure(&path);
    println!(
        "== NORMAL (TRANSID@0): náhľad txn ids = {:?}",
        m.nahlad_txn_ids
    );
    println!("== NORMAL: náhľad splits = {:?}", m.nahlad_splits);
    println!("== NORMAL: plan = {}", m.plan_result);
    assert_new_reality(&m);

    // plan_import (dry-run) nadviaže splity v štruktúrovanom pláne
    let file = open_mmb_readonly(&path, 64 * 1024 * 1024).expect("otvoriť");
    let (_p, plan) = plan_import(&file, "book-wi516", "batch-wi516", "EUR").expect("plan_import Ok");
    let rows: Vec<(i64, i64)> = plan
        .splits_transfers
        .split_rows
        .iter()
        .map(|r| (r.header_trans_id, r.amount_minor))
        .collect();
    println!("== NORMAL: plan_import split_rows = {:?}", rows);
    assert_eq!(rows, vec![(100, -2075), (100, -2925)]);
}

#[test]
fn wi516_id_read_transid_pozicia_3_nahlad_a_plan_rovnake_id() {
    let dir = tmpdir("swapped");
    let path = dir.join("swapped.mmb");
    build_fixture(&path, CHECKING_SWAPPED, TXN_INSERT);

    let cols = print_columns(&path);
    println!("== SWAPPED: poradie stĺpcov = {:?}", cols);
    assert_eq!(cols[3], "TRANSID", "fixtúra musí mať TRANSID na pozícii 3");
    assert_eq!(cols[0], "ACCOUNTID", "prvý stĺpec je ACCOUNTID");

    let m = measure(&path);
    println!("== SWAPPED: náhľad txn ids = {:?}", m.nahlad_txn_ids);
    println!("== SWAPPED: náhľad splits = {:?}", m.nahlad_splits);
    println!("== SWAPPED: plan = {}", m.plan_result);
    // TO ISTÉ ako pri TRANSID@0 — poradie stĺpcov nerozdelí náhľad od plánu
    assert_new_reality(&m);

    // ani dry-run plán nevidí split navyše ani chýbajúci
    let file = open_mmb_readonly(&path, 64 * 1024 * 1024).expect("otvoriť");
    let (_p, plan) = plan_import(&file, "book-wi516", "batch-wi516", "EUR").expect("plan_import Ok");
    let rows: Vec<(i64, i64)> = plan
        .splits_transfers
        .split_rows
        .iter()
        .map(|r| (r.header_trans_id, r.amount_minor))
        .collect();
    println!("== SWAPPED: plan_import split_rows = {:?}", rows);
    assert_eq!(rows, vec![(100, -2075), (100, -2925)]);
}

#[test]
fn wi516_id_read_chybajuci_stlpec_transid_menovita_chyba_nahlad() {
    let dir = tmpdir("notransid");
    let path = dir.join("notransid.mmb");
    build_fixture(&path, CHECKING_NO_TRANSID, TXN_INSERT_NO_TRANSID);

    let cols = print_columns(&path);
    assert!(
        !cols.iter().any(|c| c.eq_ignore_ascii_case("TRANSID")),
        "fixtúra MUSÍ mať CHECKINGACCOUNT_V1 bez TRANSID: {cols:?}"
    );

    let m = measure(&path);
    println!(
        "== NO TRANSID: náhľad errors = {:?}, counts = {:?}",
        m.nahlad_txn_id_errors, m.nahlad_txn_count
    );
    // menovitá chyba, NIE tiché zmiznutie riadka
    assert_eq!(
        m.nahlad_txn_id_errors,
        vec![(0, "mmex_txn_id_missing".to_string())],
        "chyba sa hlási raz pre tabuľku (nie N-krát) a s source_id 0 = ID riadka nepoznáme"
    );
    // žiadna transakcia nevznikne
    assert!(m.nahlad_txn_ids.is_empty(), "{:?}", m.nahlad_txn_ids);
    // počty to ukážu: 2 riadky, 0 namapovaných, 2 chyby
    assert_eq!(m.nahlad_txn_count, (2, 0, 2));
    // všetky splity sú prasknuté (žiadne ID transakcie neexistuje)
    assert_eq!(m.nahlad_dangling_splits, vec![150, 151, 152]);
}

#[test]
fn wi516_id_read_chybajuci_stlpec_transid_menovita_chyba_plan() {
    let dir = tmpdir("notransidplan");
    let path = dir.join("notransid.mmb");
    build_fixture(&path, CHECKING_NO_TRANSID, TXN_INSERT_NO_TRANSID);

    let m = measure(&path);
    println!("== NO TRANSID: plan = {}", m.plan_result);
    // tá istá menovitá chyba ako v náhľade; NIE `mmex_unreadable`
    // (ten v repozitári nesie dve pravdy: SQL zlyhal aj stĺpec chýba)
    assert_eq!(m.plan_result, "Err:mmex_txn_id_missing");
}

#[test]
fn wi516_id_read_transid_textova_bunka_rovna_koercia_nahlad_i_plan() {
    let dir = tmpdir("textid");
    let path = dir.join("textid.mmb");
    build_fixture(&path, CHECKING_TEXT_ID, TXN_INSERT);

    let conn = Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("otvoriť");
    let typeof_id: String = conn
        .query_row(
            "SELECT typeof(TRANSID) FROM CHECKINGACCOUNT_V1 LIMIT 1",
            [],
            |r| r.get(0),
        )
        .expect("typeof");
    drop(conn);
    println!("== TEXT ID: typeof(TRANSID) = {typeof_id}");
    assert_eq!(
        typeof_id, "text",
        "fixtúra musí mať TRANSID uložený ako TEXT"
    );

    let m = measure(&path);
    println!("== TEXT ID: náhľad txn ids = {:?}", m.nahlad_txn_ids);
    println!("== TEXT ID: plan = {}", m.plan_result);
    // jedna koercia bunky: náhľad aj plán čítajú TEXT '100' ako 100
    assert_new_reality(&m);
}

#[test]
fn wi516_id_read_null_transid_menovita_chyba_nie_split_header_missing() {
    let dir = tmpdir("nullid");
    let path = dir.join("nullid.mmb");
    build_fixture(&path, CHECKING_NULLABLE, TXN_INSERT_NULL_ID);

    let m = measure(&path);
    println!("== NULL ID: náhľad errors = {:?}", m.nahlad_txn_id_errors);
    println!("== NULL ID: náhľad txn ids = {:?}", m.nahlad_txn_ids);
    println!("== NULL ID: plan = {}", m.plan_result);
    // náhľad: riadok bez ID je menovitá chyba, nezmizne ticho
    assert_eq!(m.nahlad_txn_id_errors.len(), 1);
    assert_eq!(m.nahlad_txn_id_errors[0].1, "mmex_txn_id_missing");
    // plán: tou istou menovitou chybou, NIE import_split_header_missing
    assert_eq!(m.plan_result, "Err:mmex_txn_id_missing");
    // split 150 (TRANSID=100) nemá hlavičku → náhľad ho menovito zamietne
    assert!(
        m.nahlad_dangling_splits.contains(&150),
        "{:?}",
        m.nahlad_dangling_splits
    );
}

/// Názvové čítanie `TRANSID` priamo zo zdroja — referenčná množina ID,
/// nezávislá od náhľadu aj od plánu.
fn source_transids(path: &Path) -> Vec<i64> {
    let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("otvoriť fixtúru");
    let mut stmt = conn
        .prepare("SELECT TRANSID FROM CHECKINGACCOUNT_V1")
        .expect("SELECT TRANSID");
    let mut ids: Vec<i64> = stmt
        .query_map([], |r| r.get::<_, i64>(0))
        .expect("query_map")
        .flatten()
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// **WI 516, veta „oprava nemení nič pre reálne súbory":** na všetkých
/// tracknutých `.mmb` fixtúrach (7 reálnych + 2 clean-room zo WI 374)
/// vidí náhľad aj plán tú istú množinu ID transakcií, a to istú ako
/// menové čítanie `TRANSID` priamo zo zdroja; nová menovitá chyba
/// `mmex_txn_id_missing` na nich nevznikne. Merané: `PRAGMA table_info`
/// má v každej z nich `TRANSID` na pozícii 0, preto je táto veta dôkaz,
/// nie dohovor. Merané aj rozdelenie plánov: 6 fixtúr postaví plán
/// (s tými sa ID porovnávajú), 3 zamietne import `account_type_shares_unsupported`
/// skôr, než sa dostane k transakciám — typ účtu, nie ID transakcie.
#[test]
fn wi516_id_read_vsetky_fixtury_nahlad_a_plan_tezistu_mnozinu_id() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mmex");
    let mut entries: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect("adresár fixtúr")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().map(|e| e == "mmb").unwrap_or(false))
        .collect();
    entries.sort();
    assert_eq!(entries.len(), 9, "očakávame 9 tracknutých .mmb fixtúr");

    let mut ok_fixtures = 0usize;
    let mut named_rejections: Vec<String> = Vec::new();
    for path in &entries {
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let file = open_mmb_readonly(path, 64 * 1024 * 1024)
            .unwrap_or_else(|e| panic!("{name}: otvorit .mmb: {e:?}"));

        let preview = preview_mmb(&file, "batch-wi516-parity");
        // nová menovitá chyba na reálnom súbore nevznikne
        let id_errors: Vec<&str> = preview
            .errors
            .iter()
            .filter(|e| e.code == "mmex_txn_id_missing")
            .map(|e| e.detail.as_str())
            .collect();
        assert!(
            id_errors.is_empty(),
            "{name}: mmex_txn_id_missing: {id_errors:?}"
        );

        let mut nahlad: Vec<i64> = preview
            .map_records
            .iter()
            .filter(|r| r.target_table == "fin_transaction")
            .map(|r| r.source_id)
            .collect();
        nahlad.sort_unstable();
        nahlad.dedup();

        match build_plan(&file, "book-wi516-parity", "batch-wi516-parity", "EUR") {
            Ok(plan) => {
                let mut plan_ids: Vec<i64> = plan.header_minor.keys().copied().collect();
                plan_ids.sort_unstable();
                assert_eq!(
                    nahlad, plan_ids,
                    "{name}: náhľad a plán vidia rôzne ID transakcií"
                );
                // obe strany = skutočné TRANSID menom zo zdroja
                assert_eq!(
                    plan_ids,
                    source_transids(path),
                    "{name}: čítanie ID nie je čítanie stĺpca TRANSID"
                );
                ok_fixtures += 1;
            }
            Err(e) => named_rejections.push(format!("{name}:{}", e.code)),
        }
    }
    println!("== FIXTURY: Ok={ok_fixtures}, menovité zamietnutia = {named_rejections:?}");
    // Namerané na `main` `13f9e084`: tri fixtúry zamietne import pre typ
    // účtu `Shares` (`myhood_account_type`, účetná sekcia beží pred
    // transakciami), NIE pre ID transakcie. Zoznam je doslovný — ak by
    // fixtúra začala padať pre inú pravdu, test to chyti namiesto
    // tichého uvoľnenia hranice.
    named_rejections.sort();
    assert_eq!(
        named_rejections,
        vec![
            "full_v19.mmb:account_type_shares_unsupported",
            "shares_v1_18.mmb:account_type_shares_unsupported",
            "shares_v1_18_upgraded_1_9_4.mmb:account_type_shares_unsupported",
        ],
        "zamietnutia fixtúr musia ostať menovité a nesmú súvisieť s ID transakcie (WI 516)"
    );
    assert_eq!(
        ok_fixtures, 6,
        "plán musí postaviť nad šiestimi fixtúrami a v každej sa ID rovnajú náhľadu"
    );
}

/// **WI 516 (podľa zadania M1): jediná živá vetva slučky splitov, ktorú
/// náhľad aj plán zdieľajú, je `in_trash`** (`continue` na `s.in_trash` v
/// `mmex_import.rs:1411` a počítadlo `2476` na vetve WI 516). Test pinuje
/// obe strany tej istej fixtúry naraz: náhľad mapuje split v koši so
/// značkou koša (D-09, nikdy hard delete) a počíta ho v `TableCount.trash`,
/// plán ho NERATUJE ani neplánuje (D-100 #1: split nemá vlastný kôš) a
/// menovito ho hlási v `unplannable_splits` ako
/// `split_row_in_trash_reported_only` — nikdy tichý skip.
#[test]
fn wi516_split_v_kosi_nahlad_hlasa_plan_neplanuje() {
    let dir = tmpdir("trashsplit");
    let path = dir.join("trash.mmb");
    build_fixture_splits(
        &path,
        CHECKING_NORMAL,
        TXN_INSERT,
        SPLIT_WITH_DELETEDTIME,
        "INSERT INTO SPLITTRANSACTIONS_V1 (SPLITTRANSID, TRANSID, CATEGID, SUBCATEGID, SPLITTRANSAMOUNT, NOTES, DELETEDTIME) VALUES (150,100,-1,-1,-20.75,'split a',NULL),(151,100,-1,-1,-29.25,NULL,NULL),(153,100,-1,-1,-5.00,'split v kosu','2026-01-07 10:00:00')",
    );

    let file = open_mmb_readonly(&path, 64 * 1024 * 1024).expect("otvoriť");
    let preview = preview_mmb(&file, "batch-wi516");
    let splits: Vec<(i64, i64, bool)> = preview
        .splits_preview
        .iter()
        .map(|s| (s.source_id, s.trans_id, s.in_trash))
        .collect();
    let trash_count = preview
        .counts
        .iter()
        .find(|c| c.source_table == "SPLITTRANSACTIONS_V1")
        .map(|c| c.trash);
    let sum_warnings: Vec<String> = preview
        .warnings
        .iter()
        .filter(|w| w.starts_with("split_sum_"))
        .cloned()
        .collect();
    println!("== TRASH: splits (id, trans_id, in_trash) = {splits:?}");
    println!("== TRASH: TableCount.trash = {trash_count:?}");
    println!("== TRASH: náhľad sum warnings = {sum_warnings:?}");
    // náhľad: kôš sa mapuje so značkou (D-09), nikdy hard delete
    assert_eq!(
        splits,
        vec![(150, 100, false), (151, 100, false), (153, 100, true)]
    );
    assert_eq!(trash_count, Some(1), "kôš splitu sa počítava v TableCount");

    // plán: split v koši sa neplánuje (D-100 #1)
    let plan = build_plan(&file, "book-wi516", "batch-wi516", "EUR").expect("build_plan Ok");
    let planned: usize = plan
        .ops
        .iter()
        .filter(|o| o.op_type == "txn_create")
        .map(|o| {
            o.data
                .get("splits")
                .and_then(|v| v.as_array())
                .map_or(0, |a| a.len())
        })
        .sum();
    println!("== TRASH: build_plan data.splits = {planned}");
    assert_eq!(planned, 2, "plán nesmie naplánovať split v koši (D-100 #1)");

    let (_p, full) = plan_import(&file, "book-wi516", "batch-wi516", "EUR").expect("plan_import Ok");
    let rows: Vec<(i64, i64)> = full
        .splits_transfers
        .split_rows
        .iter()
        .map(|r| (r.header_trans_id, r.amount_minor))
        .collect();
    println!(
        "== TRASH: split_rows = {rows:?}, unplannable = {:?}, sum_mismatches = {}",
        full.splits_transfers.unplannable_splits,
        full.splits_transfers.sum_mismatches.len()
    );
    assert_eq!(rows, vec![(100, -2075), (100, -2925)]);
    assert_eq!(
        full.splits_transfers.unplannable_splits,
        vec![("split_row_in_trash_reported_only", 1)],
        "kôš splitu sa plánuje inak a HLASNE, nie ticho"
    );
    assert!(
        full.splits_transfers.sum_mismatches.is_empty(),
        "plán sčítava len ne-kôšové splity → invariant drží: {:?}",
        full.splits_transfers.sum_mismatches
    );
}
