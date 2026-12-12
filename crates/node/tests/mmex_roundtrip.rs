#![cfg(feature = "module-finance")]
//! **WI 227 (F19f):** ROUND-TRIP exportu knihy do `.mmb` — test karty nie je
//! „export vyzerá platne“, ale **export → NAŠA read-only čítačka (WI 217) →
//! mapovanie na náhľad (WI 223) → porovnanie POČTOV a SUMY so zdrojom**.
//!
//! **NIE JE TO MMEX-OM VYGENEROVANÉ.** Vstup je syntetický `MmbExportData`
//! (scaffholding, nie MMEX fixtura) a výstupný `.mmb` generuje náš writer z
//! DDL podľa doc 1019 §3. Pravidlo WI 216 platí ďalej: 8 slotov v
//! `tests/fixtures/mmex/manifest.json` sú prázdne, žiadna hodnota nepochádza
//! z MMEX reportov. ⚠ otázky doc 1019 (presné kľúče INFOTABLE, REPEATS kódy,
//! REFTYPE reťazce) sa na scaffoldingu merať nedajú — tento test meria
//! **vnútornú konzistenciu nášho reťazca export→čítačka→náhľad**.
//!
//! Krytie karty (doslovne): účty, transakcie + splity, kategórie (strom 3
//! úrovne), príjemcovia, meny s mierkou 0 (JPY), 2 (CZK/EUR), 3 (BHD),
//! kôš cez `DELETEDTIME`, sumy s desatinami kde hrozí strata presnosti
//! (minor units nad presnosťou `f64`).
//!
//! Viazané pravidlá, ktoré test tvrdí: mierka VŽDY zo zdroja (nikdy tiché
//! `2`, WI 222), koš nikdy hard delete (D-09), `STATUS` skratky `""`/R/V/F/D,
//! dátumy `YYYY-MM-DD` a `YYYY-MM-DDTHH:MM:SS`, `REPORT_V1` neaktívny archív
//! s varovaním, prílohy bez ZIP = varovanie (nie ticho), vlastné polia
//! neexportované = varovanie (licenčná brána), `book_name` NIE je v MMEX
//! súbore — `INFOTABLE USERNAME` je len proxy a nesmie sa persistnúť ako
//! názov knihy (poznámka N2 z review #2730).
//!
//! Clean-room D-104: kód MMEX som nečítal; mená tabuliek/stĺpcov z doc 1019 §3.

use node::modules::finance_mmex::open_mmb_readonly;
use node::modules::finance_mmex_export::{
    mmb_file_name, write_mmb_v19, ExportAccount, ExportAsset, ExportAttachment, ExportBudgetEntry,
    ExportBudgetPeriod, ExportCategory, ExportCurrency, ExportPayee, ExportReportRow, ExportSchedule,
    ExportSplit, ExportTxn, MmbExportData, MmbExportOutcome,
};
use node::modules::finance_mmex_map::{decimals_from_scale, preview_mmb, to_minor_units, MmbPreview, TableCount};
use std::collections::HashMap;
use std::path::PathBuf;

fn tmp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("myhsn-wi227-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("recreate temp dir");
    dir
}

// ---------------------------------------------------------------------------
// Syntetická kniha: 4 meny (mierky 0/2/2/3), 4 účty, strom kategórií 3
// úrovne, 2 príjemcovia, 8 transakcií (1 split, 1 kôš, 1 prevod medzi
// menami, 1 sumna nad presnosťou f64), 1 plán, 1 rozpočet, 1 majetok,
// 1 report (archív), 1 príloha (bez ZIP), vlastné polia prítomné.
// ---------------------------------------------------------------------------

fn book() -> MmbExportData {
    let mut d = MmbExportData {
        book_name: "Knihka WI227".to_string(),
        base_currency_id: Some(1),
        ..Default::default()
    };
    d.currencies = vec![
        ExportCurrency { id: 1, name: "Euro".into(), symbol: "EUR".into(), scale: 2, currency_type: "Fiat".into() },
        ExportCurrency { id: 2, name: "Ceska koruna".into(), symbol: "CZK".into(), scale: 2, currency_type: "Fiat".into() },
        ExportCurrency { id: 3, name: "Japanese yen".into(), symbol: "JPY".into(), scale: 0, currency_type: "Fiat".into() },
        ExportCurrency { id: 4, name: "Bahrain dinar".into(), symbol: "BHD".into(), scale: 3, currency_type: "Fiat".into() },
    ];
    d.accounts = vec![
        ExportAccount { id: 1, name: "Účet EUR".into(), account_type: "Checking".into(), status: "Open".into(), currency_id: 1, initial_bal_minor: 100_050, initial_date: Some("2026-01-01".into()), favorite: true, notes: None },
        ExportAccount { id: 2, name: "Hotovosť JPY".into(), account_type: "Cash".into(), status: "Open".into(), currency_id: 3, initial_bal_minor: 99_995, initial_date: None, favorite: false, notes: None },
        ExportAccount { id: 3, name: "Termín BHD".into(), account_type: "Term".into(), status: "Open".into(), currency_id: 4, initial_bal_minor: 123_456, initial_date: None, favorite: false, notes: None },
        ExportAccount { id: 4, name: "Účet CZK".into(), account_type: "Checking".into(), status: "Open".into(), currency_id: 2, initial_bal_minor: 0, initial_date: None, favorite: false, notes: None },
    ];
    d.categories = vec![
        ExportCategory { id: 1, name: "Potraviny".into(), active: true, parent_id: None },
        ExportCategory { id: 2, name: "Ovocie".into(), active: true, parent_id: Some(1) },
        ExportCategory { id: 3, name: "Citrusy".into(), active: true, parent_id: Some(2) },
        ExportCategory { id: 4, name: "Doprava".into(), active: false, parent_id: None },
    ];
    d.payees = vec![
        ExportPayee { id: 1, name: "Albert".into(), active: true, category_id: Some(1) },
        ExportPayee { id: 2, name: "Sberbank".into(), active: false, category_id: None },
    ];
    d.txns = vec![
        ExportTxn { id: 1, account_id: 1, to_account_id: None, payee_id: Some(1), trans_code: "Withdrawal".into(), amount_minor: 12_345, to_amount_minor: 0, status: "reconciled".into(), category_id: Some(3), date: "2026-06-15T14:30:00".into(), deleted_time: None, notes: None, splits: vec![] },
        ExportTxn { id: 2, account_id: 2, to_account_id: None, payee_id: None, trans_code: "Deposit".into(), amount_minor: 99_995, to_amount_minor: 0, status: "unreconciled".into(), category_id: Some(4), date: "2028-02-29".into(), deleted_time: None, notes: None, splits: vec![] },
        ExportTxn { id: 3, account_id: 3, to_account_id: None, payee_id: Some(2), trans_code: "Withdrawal".into(), amount_minor: 123_456, to_amount_minor: 0, status: "followup".into(), category_id: Some(1), date: "2026-03-01".into(), deleted_time: None, notes: None, splits: vec![] },
        // prevod medzi menami: TRANSAMOUNT v mene zdrojového účtu,
        // TOTRANSAMOUNT v mene cieľového (doc 1019 §3.2)
        ExportTxn { id: 4, account_id: 1, to_account_id: Some(4), payee_id: None, trans_code: "Transfer".into(), amount_minor: 5_000, to_amount_minor: 1_250_000, status: "duplicate".into(), category_id: None, date: "2026-04-10".into(), deleted_time: None, notes: None, splits: vec![] },
        // split: súčet riadkov = TRANSAMOUNT (doc 1019 §3.3)
        ExportTxn { id: 5, account_id: 1, to_account_id: None, payee_id: Some(1), trans_code: "Withdrawal".into(), amount_minor: 6_500, to_amount_minor: 0, status: "unreconciled".into(), category_id: None, date: "2026-05-05".into(), deleted_time: None, notes: None, splits: vec![
            ExportSplit { id: 11, category_id: 2, amount_minor: 4_000, notes: None },
            ExportSplit { id: 12, category_id: 4, amount_minor: 3_000, notes: None },
            ExportSplit { id: 13, category_id: 1, amount_minor: -500, notes: None },
        ] },
        // kôš (D-09): DELETEDTIME, nikdy hard delete
        ExportTxn { id: 6, account_id: 1, to_account_id: None, payee_id: None, trans_code: "Withdrawal".into(), amount_minor: 777, to_amount_minor: 0, status: "unreconciled".into(), category_id: Some(4), date: "2026-02-01".into(), deleted_time: Some("2026-06-15T14:30:00".into()), notes: None, splits: vec![] },
        // sumna nad presnosťou f64 (2^53+1 minor units) → strata presnosti MUSÍ byť hlásená
        ExportTxn { id: 7, account_id: 1, to_account_id: None, payee_id: None, trans_code: "Deposit".into(), amount_minor: 9_007_199_254_740_993, to_amount_minor: 0, status: "unreconciled".into(), category_id: Some(4), date: "2026-01-02".into(), deleted_time: None, notes: None, splits: vec![] },
        ExportTxn { id: 8, account_id: 4, to_account_id: None, payee_id: None, trans_code: "Deposit".into(), amount_minor: 12_345, to_amount_minor: 0, status: "unreconciled".into(), category_id: Some(4), date: "2026-01-03".into(), deleted_time: None, notes: None, splits: vec![] },
    ];
    d.tags = vec![node::modules::finance_mmex_export::ExportTag { id: 1, name: "dane".into(), active: true }];
    d.tag_links = vec![node::modules::finance_mmex_export::ExportTagLink { id: 1, ref_type: "Transaction".into(), ref_id: 1, tag_id: 1 }];
    d.schedules = vec![ExportSchedule { id: 1, account_id: 1, to_account_id: None, payee_id: Some(2), trans_code: "Withdrawal".into(), amount_minor: 99_900, to_amount_minor: 0, status: "unreconciled".into(), category_id: Some(4), date: "2026-07-01".into(), repeats: 3, next_occurrence_date: "2026-07-01".into(), num_occurrences: -1 }];
    d.budget_periods = vec![ExportBudgetPeriod { id: 1, name: "2026".into() }];
    d.budget_entries = vec![ExportBudgetEntry { id: 1, period_id: 1, category_id: 1, period: "Monthly".into(), amount_minor: 30_000, active: true }];
    d.assets = vec![ExportAsset { id: 1, start_date: "2026-01-01".into(), name: "Auto".into(), status: "Open".into(), currency_id: 1, value_minor: 25_000_000, asset_type: "Automobile".into() }];
    d.reports = vec![ExportReportRow { id: 1, name: "Mesačný prehľad".into(), group: "Moje".into(), description: None }];
    d.attachments = vec![ExportAttachment { id: 1, ref_type: "Transaction".into(), ref_id: 1, description: None, filename: "ucet.pdf".into() }];
    d.has_custom_fields = true;
    d
}

/// export → čítačka → náhľad (presne reťazec karty)
fn roundtrip(data: &MmbExportData, tag: &str) -> (MmbExportOutcome, PathBuf) {
    let dir = tmp_dir(tag);
    let path = dir.join(mmb_file_name(&data.book_name, "2026-06-15"));
    let outcome = write_mmb_v19(&path, data).expect("export must succeed");
    // čítačka WI 217: magic, integrity_check, verzia — náš výstup musí prejsť
    let file = open_mmb_readonly(&path, 64 * 1024 * 1024).expect("our own reader must accept our export");
    assert_eq!(file.probe.db_version, 19, "export must declare v19 for the reader");
    // náhľad MUSí na našom exporte prebehnúť bez paniky — výsledok tu
    // nepotrebujeme, jednotlivé náhľady skúmajú testy samy
    let _preview = preview_mmb(&file, "wi227-roundtrip");
    // čítačka aj náhľad sú read-only — súbor po náhľade musí stále existovať
    assert!(path.exists());
    (outcome, path)
}

fn count<'a>(p: &'a MmbPreview, table: &str) -> &'a TableCount {
    p
        .counts
        .iter()
        .find(|c| c.source_table == table)
        .unwrap_or_else(|| panic!("{table} absent in preview counts"))
}

fn warns_containing(p: &MmbPreview, needle: &str) -> bool {
    p.warnings.iter().any(|w| w.contains(needle))
}

// ---------------------------------------------------------------------------
// 1) POČTY: zdroj vs. náhľad cez čítačku
// ---------------------------------------------------------------------------

#[test]
fn roundtrip_export_nahlad_pocty_sedia() {
    let data = book();
    let (outcome, path) = roundtrip(&data, "pocty");

    // writer napísal presne toľko, koľko vstúpilo
    let rw = &outcome.rows_written;
    assert_eq!(rw["ACCOUNTLIST_V1"], data.accounts.len());
    assert_eq!(rw["CHECKINGACCOUNT_V1"], data.txns.len());
    assert_eq!(rw["SPLITTRANSACTIONS_V1"], 3);
    assert_eq!(rw["CATEGORY_V1"], data.categories.len());
    assert_eq!(rw["PAYEE_V1"], data.payees.len());
    assert_eq!(rw["CURRENCYFORMATS_V1"], data.currencies.len());

    // náhľad WI 223 nad čítačkou WI 217 vidí rovnaké počty
    let file = open_mmb_readonly(&path, 64 * 1024 * 1024).expect("reader");
    let p = preview_mmb(&file, "wi227-pocty");
    assert_eq!(count(&p, "ACCOUNTLIST_V1").total, 4);
    assert_eq!(count(&p, "ACCOUNTLIST_V1").mapped, 4);
    assert_eq!(count(&p, "CURRENCYFORMATS_V1").total, 4);
    assert_eq!(count(&p, "CATEGORY_V1").total, 4);
    assert_eq!(count(&p, "PAYEE_V1").total, 2);
    assert_eq!(count(&p, "CHECKINGACCOUNT_V1").total, 8);
    assert_eq!(count(&p, "CHECKINGACCOUNT_V1").trash, 1, "kôš counted separately (D-36)");
    assert_eq!(count(&p, "SPLITTRANSACTIONS_V1").total, 3);
    assert_eq!(count(&p, "BILLSDEPOSITS_V1").total, 1);
    assert_eq!(count(&p, "BUDGETYEAR_V1").total, 1);
    assert_eq!(count(&p, "BUDGETTABLE_V1").total, 1);
    assert_eq!(count(&p, "ASSETS_V1").total, 1);
    assert_eq!(count(&p, "TAG_V1").total, 1);
    assert_eq!(count(&p, "TAGLINK_V1").total, 1);
    assert_eq!(count(&p, "REPORT_V1").total, 1);
    assert_eq!(count(&p, "ATTACHMENT_V1").total, 1);
    // ani jeden riadok nesel do chýb — inak by round-trip bol tichá strata
    assert!(p.errors.is_empty(), "preview errors: {:?}", p.errors);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

// ---------------------------------------------------------------------------
// 2) SUMY: minor units zdroja vs. to_minor_units z hodnôt v súbore,
//    mierka VŽDY zo zdroja (scale 0 JPY, 2 CZK/EUR, 3 BHD)
// ---------------------------------------------------------------------------

#[test]
fn roundtrip_sumy_mierky_0_2_3_presne() {
    let data = book();
    let (_outcome, path) = roundtrip(&data, "sumy");
    let file = open_mmb_readonly(&path, 64 * 1024 * 1024).expect("reader");
    let conn = file.connection();

    // mierka z CURRENCYFORMATS_V1 (SCALE = násobok, doc 1019 §3.7)
    let mut cur_decimals: HashMap<i64, u32> = HashMap::new();
    {
        let mut stmt = conn
            .prepare("SELECT CURRENCYID, SCALE FROM CURRENCYFORMATS_V1")
            .expect("currency select");
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))
            .expect("currency rows");
        for (id, scale) in rows.flatten() {
            let d = decimals_from_scale(scale)
                .unwrap_or_else(|| panic!("SCALE {scale} for currency {id} must be a power of ten"));
            cur_decimals.insert(id, d);
        }
    }
    assert_eq!(cur_decimals.get(&3), Some(&0), "JPY scale 0 survives the round-trip");
    assert_eq!(cur_decimals.get(&2), Some(&2), "CZK scale 2 survives the round-trip");
    assert_eq!(cur_decimals.get(&4), Some(&3), "BHD scale 3 survives the round-trip");

    let mut acc_cur: HashMap<i64, i64> = HashMap::new();
    {
        let mut stmt = conn
            .prepare("SELECT ACCOUNTID, CURRENCYID FROM ACCOUNTLIST_V1")
            .expect("account select");
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))
            .expect("account rows");
        for (a, c) in rows.flatten() {
            acc_cur.insert(a, c);
        }
    }

    // SUMY: TRANSAMOUNT z čítačky → minor units mapovacou pomôckou z WI 223
    let mut sums: HashMap<i64, i64> = HashMap::new();
    {
        let mut stmt = conn
            .prepare("SELECT TRANSID, ACCOUNTID, TRANSAMOUNT FROM CHECKINGACCOUNT_V1")
            .expect("txn select");
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, f64>(2)?)))
            .expect("txn rows");
        for (_id, acc, amt) in rows.flatten() {
            let cid = *acc_cur.get(&acc).expect("account currency");
            let d = *cur_decimals.get(&cid).expect("scale from source, never silent 2");
            let (minor, _delta_e6) = to_minor_units(amt, d).expect("amount in i64 minor range");
            *sums.entry(cid).or_default() += minor;
        }
    }
    // presné meny: JPY (scale 0), BHD (scale 3), CZK (scale 2) — súčet musí sedieť doslovne
    assert_eq!(sums.get(&3), Some(&99_995), "JPY sum source vs export+reader+map");
    assert_eq!(sums.get(&4), Some(&123_456), "BHD sum with 3 decimals");
    assert_eq!(sums.get(&2), Some(&12_345), "CZK sum");
    // EUR: presná časť (T1+T4+T5+T6) musí sedieť doslovne; T7 je zámerne lossy
    let eur_exact: i64 = 12_345 + 5_000 + 6_500 + 777;
    let eur_total = *sums.get(&1).expect("EUR sum present");
    let t7 = to_minor_units(
        conn.query_row::<f64, _, _>(
            "SELECT TRANSAMOUNT FROM CHECKINGACCOUNT_V1 WHERE TRANSID=7",
            [],
            |r| r.get(0),
        )
        .expect("t7 amount"),
        2,
    )
    .expect("t7 minor");
    assert_eq!(eur_total - t7.0, eur_exact, "EUR exact part must match source exactly");
    // T7 (2^53+1 minor units): `f64` vráti o 1 minor unit viac — strata O 1 minor,
    // ktorú export hlási v reporte (test 4); náhľad z samotného floatu ju
    // rozlíšiť nedokáže, preto je report exportu povinný
    assert_eq!(t7.0 - 9_007_199_254_740_993, 1, "lossy amount drifts by exactly 1 minor unit");
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

// ---------------------------------------------------------------------------
// 3) kôš cez DELETEDTIME + strom kategórií (3 úrovne) prejdú čítačkou
// ---------------------------------------------------------------------------

#[test]
fn roundtrip_kos_a_strom_kategori_cez_cnicku() {
    let data = book();
    let (_outcome, path) = roundtrip(&data, "kos");
    let file = open_mmb_readonly(&path, 64 * 1024 * 1024).expect("reader");
    let conn = file.connection();

    // kôš: riadok ŽIJE, DELETEDTIME neprázdne s pôvodným časom (D-09)
    let deleted: Option<String> = conn
        .query_row(
            "SELECT DELETEDTIME FROM CHECKINGACCOUNT_V1 WHERE TRANSID=6",
            [],
            |r| r.get(0),
        )
        .expect("trash row must exist — never hard delete");
    assert_eq!(deleted.as_deref(), Some("2026-06-15T14:30:00"));
    // ostatné riadky kôš nemajú
    let n_live: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM CHECKINGACCOUNT_V1 WHERE DELETEDTIME IS NULL",
            [],
            |r| r.get(0),
        )
        .expect("count");
    assert_eq!(n_live, 7);

    // dátum s časom (T1) a prestupný rok (T2: 2028-02-29) prešli oboma validáciami
    let d1: String = conn
        .query_row("SELECT TRANSDATE FROM CHECKINGACCOUNT_V1 WHERE TRANSID=1", [], |r| r.get(0))
        .expect("t1 date");
    assert_eq!(d1, "2026-06-15T14:30:00");
    let d2: String = conn
        .query_row("SELECT TRANSDATE FROM CHECKINGACCOUNT_V1 WHERE TRANSID=2", [], |r| r.get(0))
        .expect("t2 date");
    assert_eq!(d2, "2028-02-29");

    // STATUS skratky doslovne (doc 1019 §3.2)
    let statuses: Vec<String> = conn
        .prepare("SELECT STATUS FROM CHECKINGACCOUNT_V1 ORDER BY TRANSID")
        .expect("status select")
        .query_map([], |r| r.get(0))
        .expect("status rows")
        .flatten()
        .collect();
    assert_eq!(statuses, vec!["R", "", "F", "D", "", "", "", ""], "STATUS abbreviations exact");

    // strom kategórií: PARENTID reťazec C3→C2→C1→-1 (koreň = -1, doc 1019 §3.5)
    let parents: Vec<(i64, i64)> = conn
        .prepare("SELECT CATEGID, PARENTID FROM CATEGORY_V1 ORDER BY CATEGID")
        .expect("cat select")
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .expect("cat rows")
        .flatten()
        .collect();
    assert_eq!(parents, vec![(1, -1), (2, 1), (3, 2), (4, -1)]);

    // náhľad počítaj kôš zvlášť a mapuje všetky kategórie
    let p = preview_mmb(&file, "wi227-kos");
    assert_eq!(count(&p, "CHECKINGACCOUNT_V1").trash, 1);
    assert_eq!(count(&p, "CATEGORY_V1").mapped, 4);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

// ---------------------------------------------------------------------------
// 4) strata presnosti: hlási ju EXPORT aj NÁHĽAD — nikdy ticho
// ---------------------------------------------------------------------------

#[test]
fn roundtrip_strata_presnosti_hlasena_export_nahlad() {
    let data = book();
    let (outcome, path) = roundtrip(&data, "presnost");
    assert!(
        outcome
            .report
            .precision_losses
            .iter()
            .any(|l| l.contains("CHECKINGACCOUNT_V1#7")),
        "export report must name the lossy amount: {:?}",
        outcome.report.precision_losses
    );
    // presné sumy (JPY/BHD/CZK a zvyšok EUR) stratu nedostali — report je
    // len o sumách nad presnosťou `f64`, nie o tichých posunoch
    assert_eq!(
        outcome
            .report
            .precision_losses
            .iter()
            .filter(|l| l.contains("CHECKINGACCOUNT_V1"))
            .count(),
        1,
        "exactly one lossy transaction: {:?}",
        outcome.report.precision_losses
    );
    let file = open_mmb_readonly(&path, 64 * 1024 * 1024).expect("reader");
    let p = preview_mmb(&file, "wi227-presnost");
    // náhľad vidí uložený float: T7 sa vráti o 1 minor unit indeksovaný
    // oproti zdroju — report exportu je to jediné, kde je strata menovitá
    let t7_minor = to_minor_units(
        file.connection()
            .query_row::<f64, _, _>(
                "SELECT TRANSAMOUNT FROM CHECKINGACCOUNT_V1 WHERE TRANSID=7",
                [],
                |r| r.get(0),
            )
            .expect("t7"),
        2,
    )
    .expect("t7 minor");
    assert_eq!(t7_minor.0, 9_007_199_254_740_994);
    assert_ne!(t7_minor.0, 9_007_199_254_740_993, "source minor must NOT silently survive");
    // writer nepísal žiadnu sumu s viac desatinami, než pripúšťa mierka →
    // náhľad nema čo zaokrúhľovať (zaokrúhlenia testuje WI 223 na vlastných fixtúrach)
    assert!(
        p.roundings.is_empty(),
        "no rounding notes expected from our own export: {:?}",
        p.roundings
    );
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

// ---------------------------------------------------------------------------
// 5) varovania viazaných pravidiel: prílohy bez ZIP, reporty ako archív,
//    vlastné polia (licenčná brána), book_name/N2 (USERNAME proxy)
// ---------------------------------------------------------------------------

#[test]
fn roundtrip_varovania_prilohy_reporty_vlastne_polia_username() {
    let data = book();
    let (outcome, path) = roundtrip(&data, "varovania");
    // export hlási neúplnosť doslovne, nie ticho
    assert!(outcome
        .report
        .warnings
        .iter()
        .any(|w| w.contains("ZIP") && w.contains("ATTACHMENT_V1")));
    assert!(outcome
        .report
        .warnings
        .iter()
        .any(|w| w.contains("CUSTOMFIELD")));
    assert!(outcome
        .report
        .warnings
        .iter()
        .any(|w| w.contains("REPORT_V1") && w.contains("NEAKTÍVNY")));

    let file = open_mmb_readonly(&path, 64 * 1024 * 1024).expect("reader");
    let p = preview_mmb(&file, "wi227-varovania");
    assert!(warns_containing(&p, "attachments_files_not_in_db"));
    assert!(warns_containing(&p, "report_archived_inactive"));
    // N2 (review #2730): book_name NIE je v MMEX súbore — writer nepersistuje
    // USERNAME ako názov knihy a náhľad to hlási ako chýbajúci USERNAME proxy
    assert!(warns_containing(&p, "infotable_no_username"));
    // REPORT_V1 ostáva neaktívny archív (ACTIVE=0), SQLCONTENT/LUACONTENT sa nespúšťajú
    let active: i64 = file
        .connection()
        .query_row("SELECT ACTIVE FROM REPORT_V1", [], |r| r.get(0))
        .expect("report row");
    assert_eq!(active, 0, "reports export as inactive archive");
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}
