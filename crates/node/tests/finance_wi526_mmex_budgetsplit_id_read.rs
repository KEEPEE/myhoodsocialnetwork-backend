#![cfg(feature = "module-finance")]
//! **WI 526 — KROK 3: ID riadku `BUDGETSPLITTRANSACTIONS_V1` sa číta z MENA,
//! nie z pozície** (rozhodnutie #6017; nadväzuje na WI 516 a WI 521).
//!
//! Čo karta merala a prečo tento súbor existuje:
//! * náhľad čítal ID tej istej entity dvoma spôsobmi naraz — v mapovacej
//!   slučke po **pozícii** 0 (`cell_i64(&row, 0)`) a v sekcii 7 menom cez
//!   `id_set_silent(conn, "BUDGETSPLITTRANSACTIONS_V1")`. Pozícia bola
//!   redundantná; zostáva jedno `row_id_of` s kandidátom `SPLITTRANSID`;
//! * množinové čítanie ID tej istej entity (`id_set_silent`,
//!   `name_map_silent`) pýta kandidátov z tej istej tabuľky pravdy ako
//!   per-riadkové čítanie — a to ako PRVÝCH. Objavovacie pravidlá 1..4
//!   (`discover_id_column`, WI 242 N4) ostávajú fallbackom pre zdroje, kde
//!   schéma neobsahuje žiadneho kandidáta; pinujú to testy WI 242 v
//!   `tests/mmex_mapping.rs`. Pre šesť tabuliek karty rozhoduje kandidát:
//!   merané na 9 fixtúrach, každá z nich má kandidátsky ID stĺpec ako prvý
//!   stĺpec a deklarovaný PK, takže pravidlo 4 sa k nim nedostane;
//! * **žiadna z 9 tracknutých `.mmb` nemá v `BUDGETSPLITTRANSACTIONS_V1`
//!   ani jeden riadok** (merané `SELECT COUNT(*)`: 7 fixtúr tabuľku má s 0
//!   riadkami, 2 ju nemajú), preto zmena potrebuje vlastný scaffholding —
//!   bez neho by bola nepokrytá.
//!
//! Fixtúra je clean-room: DDL je DOSLOVNE z `sqlite_master` tracknutej
//! fixtúry `tests/fixtures/mmex/full_v19.mmb` (D-104/D-87), len s
//! presunutým / vynechaným ID stĺpcom.

use node::modules::finance_mmex::open_mmb_readonly;
use node::modules::finance_mmex_map::{mmex_id_candidates, preview_mmb};
use rusqlite::Connection;
use std::path::{Path, PathBuf};

fn tmpdir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("myhsn-wi526-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dočasný adresár");
    dir
}

// --- DDL DOSLOVNE z sqlite_master fixtúry full_v19.mmb --------------------

#[rustfmt::skip]
const AUX_SCHEMA: &str = "
CREATE TABLE INFOTABLE_V1(INFOID integer not null primary key, INFONAME TEXT COLLATE NOCASE NOT NULL UNIQUE, INFOVALUE TEXT NOT NULL);
CREATE TABLE ACCOUNTLIST_V1(ACCOUNTID integer primary key, ACCOUNTNAME TEXT COLLATE NOCASE NOT NULL UNIQUE, ACCOUNTTYPE TEXT NOT NULL, ACCOUNTNUM TEXT, STATUS TEXT NOT NULL, NOTES TEXT, HELDAT TEXT, WEBSITE TEXT, CONTACTINFO TEXT, ACCESSINFO TEXT, INITIALBAL numeric, INITIALDATE TEXT, FAVORITEACCT TEXT NOT NULL, CURRENCYID integer NOT NULL, STATEMENTLOCKED integer, STATEMENTDATE TEXT, MINIMUMBALANCE numeric, CREDITLIMIT numeric, INTERESTRATE numeric, PAYMENTDUEDATE text, MINIMUMPAYMENT numeric);
CREATE TABLE CATEGORY_V1( CATEGID INTEGER PRIMARY KEY,  CATEGNAME TEXT NOT NULL COLLATE NOCASE,  ACTIVE INTEGER,  PARENTID INTEGER,  UNIQUE(CATEGNAME, PARENTID));
CREATE TABLE CHECKINGACCOUNT_V1(TRANSID integer primary key, ACCOUNTID integer NOT NULL, TOACCOUNTID integer, PAYEEID integer NOT NULL, TRANSCODE TEXT NOT NULL, TRANSAMOUNT numeric NOT NULL, STATUS TEXT, TRANSACTIONNUMBER TEXT, NOTES TEXT, CATEGID integer, TRANSDATE TEXT, LASTUPDATEDTIME TEXT, DELETEDTIME TEXT, FOLLOWUPID integer, TOTRANSAMOUNT numeric, COLOR integer DEFAULT -1);
CREATE TABLE CURRENCYFORMATS_V1(CURRENCYID integer primary key, CURRENCYNAME TEXT COLLATE NOCASE NOT NULL UNIQUE, PFX_SYMBOL TEXT, SFX_SYMBOL TEXT, DECIMAL_POINT TEXT, GROUP_SEPARATOR TEXT, UNIT_NAME TEXT COLLATE NOCASE, CENT_NAME TEXT COLLATE NOCASE, SCALE integer, BASECONVRATE numeric, CURRENCY_SYMBOL TEXT COLLATE NOCASE NOT NULL UNIQUE, CURRENCY_TYPE TEXT NOT NULL);
CREATE TABLE BILLSDEPOSITS_V1(BDID integer primary key, ACCOUNTID integer NOT NULL, TOACCOUNTID integer, PAYEEID integer NOT NULL, TRANSCODE TEXT NOT NULL, TRANSAMOUNT numeric NOT NULL, STATUS TEXT, TRANSACTIONNUMBER TEXT, NOTES TEXT, CATEGID integer, TRANSDATE TEXT, FOLLOWUPID integer, TOTRANSAMOUNT numeric, REPEATS integer, NEXTOCCURRENCEDATE TEXT, NUMOCCURRENCES integer, COLOR integer DEFAULT -1);
";

/// Reálne MMEX poradie: `SPLITTRANSID` prvý.
#[rustfmt::skip]
const BSPLIT_NORMAL: &str = "CREATE TABLE BUDGETSPLITTRANSACTIONS_V1(SPLITTRANSID integer primary key, TRANSID integer NOT NULL, CATEGID integer, SPLITTRANSAMOUNT numeric, NOTES TEXT)";
/// Tá istá tabuľka, len `TRANSID` presunutý na pozíciu 0 — schéma je
/// platná (rovnakých 5 stĺpcov, `SPLITTRANSID` stále PK), ale čítanie po
/// pozícii z nej urobí **TRANSID**, teda cudzie číslo.
#[rustfmt::skip]
const BSPLIT_TRANSID_FIRST: &str = "CREATE TABLE BUDGETSPLITTRANSACTIONS_V1(TRANSID integer NOT NULL, CATEGID integer, SPLITTRANSAMOUNT numeric, NOTES TEXT, SPLITTRANSID integer primary key)";
/// Tabuľka bez `SPLITTRANSID`: žiadny kandidát neexistuje → per-riadkové
/// čítanie hlási menovitú chybu a nemá žiadny fallback na prvý stĺpec.
#[rustfmt::skip]
const BSPLIT_NO_ID_COL: &str = "CREATE TABLE BUDGETSPLITTRANSACTIONS_V1(TRANSID integer NOT NULL, CATEGID integer, SPLITTRANSAMOUNT numeric, NOTES TEXT)";

/// Riadky SA VKLADAJÚ MENAMI, takže poradie stĺpcov schémy nerozhoduje o
/// hodnotách — rozhoduje len o tom, čo prečíta čítanie po pozícii.
/// * `SPLITTRANSID` 150 viaže split na plán `BDID` 500 → mapuje sa;
/// * `SPLITTRANSID` 151 ukazuje na `TRANSID` 999, ktorý v `BILLSDEPOSITS_V1`
///   nie je → menovitý `mmex_dangling_ref` s **ID splitu**, nie s TRANSID.
const BSPLIT_INSERT: &str = "INSERT INTO BUDGETSPLITTRANSACTIONS_V1 (SPLITTRANSID, TRANSID, CATEGID, SPLITTRANSAMOUNT, NOTES) VALUES (150,500,-1,-10.50,'split planu a'),(151,999,-1,-3.25,'split planu b')";

fn build(path: &Path, bsplit_ddl: &str, with_splits: bool) {
    let conn = Connection::open(path).expect("vytvoriť DB");
    conn.execute_batch(AUX_SCHEMA).expect("aux schéma");
    conn.execute(bsplit_ddl, [])
        .expect("BUDGETSPLITTRANSACTIONS_V1");
    conn.execute_batch("PRAGMA user_version = 19;")
        .expect("user_version");
    conn.execute(
        "INSERT INTO INFOTABLE_V1 (INFOID, INFONAME, INFOVALUE) VALUES (1,'DATAVERSION','19'),(2,'USERNAME','wi526-nie-mmex'),(3,'BASECURRENCYID','7')",
        [],
    )
    .expect("INFOTABLE");
    conn.execute(
        "INSERT INTO CURRENCYFORMATS_V1 (CURRENCYID, CURRENCYNAME, SCALE, CURRENCY_SYMBOL, CURRENCY_TYPE) VALUES (7,'Euro',100,'EUR','Fiat')",
        [],
    )
    .expect("mena");
    conn.execute(
        "INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, FAVORITEACCT, CURRENCYID) VALUES (10,'Ucet','Checking','Open','FALSE',7)",
        [],
    )
    .expect("účet");
    conn.execute(
        "INSERT INTO BILLSDEPOSITS_V1 (BDID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, STATUS, CATEGID, TRANSDATE, REPEATS, NEXTOCCURRENCEDATE, NUMOCCURRENCES) VALUES (500,10,-1,-1,'Withdrawal',-13.75,'',-1,'2026-01-05',2,'2026-02-05',0)",
        [],
    )
    .expect("plán");
    if with_splits {
        conn.execute(BSPLIT_INSERT, []).expect("splity plánu");
    }
    drop(conn);
}

struct Meranie {
    /// `source_id` záznamov mapovaných na `fin_schedule_split`
    split_ids: Vec<i64>,
    dangling: Vec<(&'static str, i64, &'static str)>,
    row_id_errors: Vec<(&'static str, i64, &'static str)>,
    count: (usize, usize, usize),
}

fn measure(path: &Path) -> Meranie {
    let file = open_mmb_readonly(path, 64 * 1024 * 1024).expect("zdroj sa otvorí");
    let p = preview_mmb(&file, "batch-wi526");
    let split_ids = p
        .map_records
        .iter()
        .filter(|r| r.target_table == "fin_schedule_split")
        .map(|r| r.source_id)
        .collect();
    let dangling = p
        .errors
        .iter()
        .filter(|e| e.code == "mmex_dangling_ref")
        .map(|e| (e.source_table, e.source_id, e.code))
        .collect();
    let row_id_errors = p
        .errors
        .iter()
        .filter(|e| e.code == "mmex_row_id_missing")
        .map(|e| (e.source_table, e.source_id, e.code))
        .collect();
    let c = p
        .counts
        .iter()
        .find(|c| c.source_table == "BUDGETSPLITTRANSACTIONS_V1")
        .expect("TabuľCount BUDGETSPLITTRANSACTIONS_V1");
    Meranie {
        split_ids,
        dangling,
        row_id_errors,
        count: (c.total, c.mapped, c.errors),
    }
}

/// ID splitu plánu je `SPLITTRANSID` bez ohľadu na poradie stĺpcov.
/// Pred opravou čítal náhľad pozíciu 0: v presunutej schéme by `source_id`
/// mapovania bol `500` (cudzie TRANSID) a dangling chyba by niesla `999`.
#[test]
fn wi526_budgetsplit_id_z_mena_nie_z_pozicie() {
    let dir = tmpdir("normal");
    let path = dir.join("normal.mmb");
    build(&path, BSPLIT_NORMAL, true);
    let normal = measure(&path);
    println!(
        "== SPLITTRANSID@0: ids={:?} dangling={:?}",
        normal.split_ids, normal.dangling
    );
    assert_eq!(
        normal.split_ids,
        vec![150],
        "mapovaný split má ID splitu 150"
    );
    assert_eq!(
        normal.dangling,
        vec![("BUDGETSPLITTRANSACTIONS_V1", 151, "mmex_dangling_ref")],
        "chyba viaže riadok podľa jeho vlastného ID, nie podľa TRANSID"
    );
    assert_eq!(normal.count, (2, 1, 1), "2 riadky, 1 mapovaný, 1 chyba");

    let dir2 = tmpdir("swapped");
    let path2 = dir2.join("swapped.mmb");
    build(&path2, BSPLIT_TRANSID_FIRST, true);
    let swapped = measure(&path2);
    println!(
        "== TRANSID@0/SPLITTRANSID@4: ids={:?} dangling={:?}",
        swapped.split_ids, swapped.dangling
    );
    assert_eq!(
        swapped.split_ids, normal.split_ids,
        "poradie stĺpcov nesmie zmeniť ID mapovaného splitu (pred opravou: 500)"
    );
    assert_eq!(
        swapped.dangling, normal.dangling,
        "pred opravou: source_id 999"
    );
    assert_eq!(swapped.count, normal.count);
    assert!(
        swapped.row_id_errors.is_empty(),
        "žiadny mmex_row_id_missing: {:?}",
        swapped.row_id_errors
    );
}

/// `BUDGETSPLITTRANSACTIONS_V1` bez `SPLITTRANSID`: chýbajúci stĺpec je
/// pravda o tabuľke — `mmex_row_id_missing` sa hlási RAZ a žiadny riadok sa
/// nemapuje. Per-riadkové čítanie (`row_id_of`) nemá fallback na prvý
/// stĺpec (WI 521, rozhodnutie #6017); objavovanie `discover_id_column` je
/// súčasť množinovej cesty, ktorá tu nerozhoduje o mapovaní riadku.
#[test]
fn wi526_budgetsplit_bez_id_stlpca_menovita_chyba_raz() {
    let dir = tmpdir("noid");
    let path = dir.join("noid.mmb");
    let conn = Connection::open(&path).expect("vytvoriť DB");
    conn.execute_batch(AUX_SCHEMA).expect("aux schéma");
    conn.execute(BSPLIT_NO_ID_COL, [])
        .expect("BUDGETSPLITTRANSACTIONS_V1 bez SPLITTRANSID");
    conn.execute_batch("PRAGMA user_version = 19;")
        .expect("user_version");
    conn.execute(
        "INSERT INTO INFOTABLE_V1 (INFOID, INFONAME, INFOVALUE) VALUES (1,'DATAVERSION','19'),(2,'USERNAME','wi526-nie-mmex'),(3,'BASECURRENCYID','7')",
        [],
    )
    .expect("INFOTABLE");
    conn.execute(
        "INSERT INTO CURRENCYFORMATS_V1 (CURRENCYID, CURRENCYNAME, SCALE, CURRENCY_SYMBOL, CURRENCY_TYPE) VALUES (7,'Euro',100,'EUR','Fiat')",
        [],
    )
    .expect("mena");
    conn.execute(
        "INSERT INTO BILLSDEPOSITS_V1 (BDID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, STATUS, CATEGID, TRANSDATE, REPEATS, NEXTOCCURRENCEDATE, NUMOCCURRENCES) VALUES (500,10,-1,-1,'Withdrawal',-13.75,'',-1,'2026-01-05',2,'2026-02-05',0)",
        [],
    )
    .expect("plán");
    conn.execute(
        "INSERT INTO BUDGETSPLITTRANSACTIONS_V1 (TRANSID, CATEGID, SPLITTRANSAMOUNT, NOTES) VALUES (500,-1,-10.50,'a'),(500,-1,-3.25,'b')",
        [],
    )
    .expect("splity bez ID stĺpca");
    drop(conn);

    let m = measure(&path);
    println!(
        "== bez SPLITTRANSID: row_id_errors={:?} ids={:?} count={:?}",
        m.row_id_errors, m.split_ids, m.count
    );
    assert_eq!(
        m.row_id_errors,
        vec![("BUDGETSPLITTRANSACTIONS_V1", 0, "mmex_row_id_missing")],
        "chýbajúci stĺpec sa hlási RAZ, nie toľkokrát koľko je riadkov"
    );
    assert!(
        m.split_ids.is_empty(),
        "bez ID stĺpca sa nesmie mapovať žiadny split: {:?}",
        m.split_ids
    );
    assert_eq!(m.count, (2, 0, 2), "2 riadky, 0 mapovaných, 2 chyby");
}

/// Šesť tabuliek, ktoré náhľad číta dvomi cestami (per riadok aj ako
/// množinu ID), má kandidátsky ID stĺpec — teda JEDNU definíciu. Bez nej by
/// `id_set_silent` nad danou tabuľkou vrátil `None` a overovanie referencií
/// by prestalo mlčať. Mená sú merané z `PRAGMA table_info` 9 fixtúr.
#[test]
fn wi526_siest_tabuliek_ma_id_stlpec_jednu_definiciu() {
    let six: [(&str, &[&str]); 6] = [
        ("ACCOUNTLIST_V1", &["ACCOUNTID"]),
        ("BILLSDEPOSITS_V1", &["BDID"]),
        ("BUDGETSPLITTRANSACTIONS_V1", &["SPLITTRANSID"]),
        ("CATEGORY_V1", &["CATEGORYID", "CATEGID"]),
        ("PAYEE_V1", &["PAYEEID"]),
        ("SUBCATEGORY_V1", &["SUBCATEGID", "SUBCATID", "SUBID"]),
    ];
    for (table, expected) in six {
        let cands = mmex_id_candidates(table).unwrap_or_else(|| {
            panic!("{table} nie je v MMEX_ID_COLUMN_CANDIDATES — druhá definícia ID sa vrátila")
        });
        assert_eq!(cands, expected, "{table}: kandidátske mená ID stĺpca");
    }
}
