//! WI 216 — F19.0 MMEX fixtures (wiki doc 1019 §7, epic WI 8).
//!
//! ÚPRIMNOSŤ (DOSLOVNE, pravidlo WI 216): každá fixtúra so statusom
//! `present` v `manifest.json` bola vyrobená SAMÝM MMEX (oficiálny release
//! binárny build, nie ručne písaný SQLite) v MMEX lab hosti
//! (kontajner `mmex-lab`, Xvfb + xdotool). Hodnoty v `*.expected.json` sú
//! odčítané z MMEX reportov a obrazoviek MMEX, nie vypočítané nami. Fixtúry,
//! ktoré sa vyrobiť nepodarilo (`android.mmb`), zostávajú **slot** s doslovným
//! dôvodom a otázkou pre ownera. Čo z obsahu `full_v19.mmb` sa v GUI MMEX
//! urobiť nedalo, je s dôvodom v poli `omitted` jej `expected.json`.
//!
//! Čo tento súbor strážia:
//! 1. `manifest.json` je konzistentný a pokrýva fixtúry §7
//!    (`shares_v1_18` má dva súbory — spec: „+ tá istá DB po otvorení v 1.9.4“;
//!    bod 3 „alebo staršia“ má dva súbory: `legacy_v1.6.mmb` a `legacy_v1.5.mmb`),
//! 2. každý slot má `reason` + `question_for_owner` a disk súhlasí so statusom,
//! 3. každá **skutočne existujúca** fixtúra sa otvorí len na čítanie,
//!    `PRAGMA integrity_check` je `ok` (doc 1019 §1) a jej verzia
//!    (`PRAGMA user_version` / riadok `DATAVERSION` v `INFOTABLE_V1`,
//!    doc 1019 §2) sedí s manifestom; `.emb` sa nesmie dať čítať ako plain SQLite,
//! 4. každý existujúci `expected.json` prejde validátorom: peniaze sú
//!    **integer minor units (i64), nikdy float** (D-35) a `db_version`
//!    sedí s manifestom,
//! 5. `expected.schema.json` a validátor sa nerozídu v povinných kľúčoch,
//! 6. `big_50k.mmb` nesmie spomaliť MR CI: v MR CI len hlavička + `user_version`
//!    (bez `integrity_check`); plná kontrola je `#[ignore]` test
//!    `big_50k_full_integrity` (poučenie WI 199/200: číslo z ignorovaného testu
//!    nie je výsledok — bench musí byť vlastný `main` s `ExitCode::FAILURE`).
//!
//! Clean-room D-104: kód MMEX som nečítal. Názvy tabuliek v tomto súbore
//! pochádzajú z doc 1019 (opis formátu, nie kód) a súbor aj adresár fixtúr
//! majú „mmex“ v názve — konvencia stráže `clean-room` v CI.

use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Adresár fixtúr (špecifikácia: doc 1019 §7; v tomto repositári pod `node`
/// integrčnými testmi — pozri `README.md` k fixtúram).
fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mmex")
}

fn read_json(path: &Path) -> Value {
    let text = fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("neviem čítať {}: {e}", path.display()));
    serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("neviem parsovať JSON {}: {e}", path.display()))
}

fn manifest_value() -> Value {
    read_json(&fixtures_dir().join("manifest.json"))
}

/// Fixtury z doc 1019 §7 (súborovo: bod 4 má dva súbory — pôvodnú DB a tú istú
/// DB po otvorení v MMEX 1.9.4; bod 3 „alebo staršia“ má dva súbory — 1.6.4
/// už nemá `SUBCATEGORY_V1`, preto aj `legacy_v1.5.mmb` z MMEX 1.5.21).
const SPEC_FIXTURES: [&str; 9] = [
    "min_v19.mmb",
    "full_v19.mmb",
    "legacy_v1.6.mmb",
    "legacy_v1.5.mmb",
    "shares_v1_18.mmb",
    "shares_v1_18_upgraded_1_9_4.mmb",
    "big_50k.mmb",
    "encrypted.emb",
    "android.mmb",
];

/// Fixtúry, ktoré NIE SU z doc 1019 §7 a nevyrobil ich MMEX — napísal ich
/// clean-room writer tohto repa (rusqlite), DDL odčítané z `sqlite_master`
/// existujúcich §7 fixtúr (D-104). **WI 374:** existujú preto, lebo §7
/// fixtúry nedokazujú dve vetvy importu — legacy vetvu splitov (žiadna §7
/// legacy fixtúra nemá riadok v `SPLITTRANSACTIONS_V1`) a PARENTID vetvu
/// `SUBCATEGID` (žiadna PARENTID fixtúra nemá stĺpec `SUBCATEGID` v
/// `CHECKINGACCOUNT_V1`). Sú menovité v manifeste pod `origin` a stráž
/// `manifest_declares_synthetic_fixtures_as_not_mmex` viaže, že sa za
/// MMEX-om vyrobené nevydávajú.
const SYNTHETIC_FIXTURES: [&str; 2] = [
    "legacy_splits_v1.5.mmb",
    "parentid_subcateg_v1.6.mmb",
];

/// Povinné kľúče `expected.json` — MUSIA súhlasiť s `expected.schema.json`
/// (stráž `schema_file_and_validator_agree_on_required_keys`).
const VALIDATOR_REQUIRED: [&str; 8] = [
    "schema",
    "fixture",
    "source",
    "as_of",
    "db_version",
    "account_balances",
    "category_totals_by_year",
    "counts",
];

/// Testovacie heslo k `encrypted.emb` (doc 1019 §7 bod 6: „heslo v teste“).
/// Je to jednorazová testovacia hodnota, nikdy reálne heslo; žije len tu
/// (nie v manifeste, README ani na wiki). WI 547 (2026-12-08): fixtura
/// regenerovaná v MMEX 1.9.4 týmto heslom (vložené cez schránku, overené
/// znovuotvorením v MMEX s plným datasetom); predchádzajúca fixtura z
/// 2026-12-02 mala heslo, ktoré sa s touto konštantou nezhodovalo (WI 356).
/// Podľa ownera (#6667/#6668) import šifrovaných .emb nie je podporovaný —
/// dešifrovač sa neimplementuje, fixtura slúži reject-cestám (`emb_unsupported`).
const ENCRYPTED_EMB_TEST_PASSWORD: &str = "MyHoodTest356";

/// SQLite hlavička plain databázy (prvých 16 bajtov súboru).
const SQLITE_MAGIC: &[u8; 16] = b"SQLite format 3\0";

fn is_yyyy_mm_dd(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b.iter().enumerate().all(|(i, c)| {
            if i == 4 || i == 7 {
                *c == b'-'
            } else {
                c.is_ascii_digit()
            }
        })
}

/// Peniaze: integer minor units (i64), nikdy float (D-35).
fn is_integer_minor_units(v: &Value) -> bool {
    v.is_i64() || v.is_u64()
}

#[test]
fn slot_manifest_covers_all_spec_fixtures() {
    let dir = fixtures_dir();
    assert!(dir.join("README.md").is_file(), "chýba README.md fixtúr (obsahuje doslovnú úprimnosť o stave)");
    assert!(
        dir.join("expected.schema.json").is_file(),
        "chýba expected.schema.json (schéma pravdy pre testy zhody)"
    );
    let m = manifest_value();
    let fixtures = m["fixtures"]
        .as_array()
        .expect("manifest.json: 'fixtures' musí byť pole");
    let names: Vec<&str> = fixtures
        .iter()
        .map(|f| f["file"].as_str().expect("manifest.json: fixture musí mať 'file' (reťazec)"))
        .collect();
    for want in SPEC_FIXTURES {
        assert!(
            names.contains(&want),
            "fixtura '{want}' z doc 1019 §7 chýba v manifest.json"
        );
    }
    // **WI 374:** manifest smie obsahovať okrem §7 fixtúr LEN menovité
    // clean-room syntetické fixtúry (`SYNTHETIC_FIXTURES`) — žiadna ďalšia
    // navyše. Pôvodná asercia `names.len() == SPEC_FIXTURES.len()`
    // zakazovala akýkoľvek súbor mimo §7; karta WI 374 pridáva dve
    // fixtúry, ktoré §7 neobsahuje (nie sú MMEX-om vyrobené), preto sa
    // stráž upravila vedome: zoznam §7 zostáva uzamknutý, syntetické sú
    // menovité a stráž nižšie viaže, že sa za MMEX nevydávajú.
    for extra in &names {
        assert!(
            SPEC_FIXTURES.contains(extra) || SYNTHETIC_FIXTURES.contains(extra),
            "manifest.json obsahuje '{extra}', čo nie je fixtura z §7 ani menovitá \
             clean-room syntetická fixtura WI 374 — pridaj ju vedome do SYNTHETIC_FIXTURES"
        );
    }
    assert_eq!(
        names.len(),
        SPEC_FIXTURES.len() + SYNTHETIC_FIXTURES.len(),
        "manifest.json musí obsahovať presne fixtúry z §7 plus menovité syntetické \
         fixtúry WI 374 (žiadna navyše)"
    );
}

/// **WI 374:** clean-room syntetické fixtúry sa NESMÚ vydávať za MMEX-om
/// vyrobené. Stráž viaže menovite: `origin`, `produced_by` s doslovným
/// „NIE MMEX“, žiadny `expected.json` (ich pravdu nedefinuje MMEX report,
/// ale asercia v testovanom súbore) a `honesty` text, ktorý výnimku opisuje.
#[test]
fn manifest_declares_synthetic_fixtures_as_not_mmex() {
    let dir = fixtures_dir();
    let m = manifest_value();
    let honesty = m["honesty"].as_str().unwrap_or("");
    assert!(
        honesty.contains("wi374-clean-room-synthetic"),
        "manifest.json musí DOSLOVNE opisovať výnimku WI 374 (clean-room syntetické fixtúry)"
    );
    let mut declared = 0usize;
    for f in m["fixtures"].as_array().expect("pole 'fixtures'") {
        let name = f["file"].as_str().expect("'file'");
        if !SYNTHETIC_FIXTURES.contains(&name) {
            assert!(
                f["origin"].is_null(),
                "fixtura {name}: pole 'origin' je vyhradené pre clean-room syntetické fixtúry WI 374"
            );
            continue;
        }
        declared += 1;
        assert_eq!(
            f["origin"].as_str(),
            Some("wi374-clean-room-synthetic"),
            "syntetická fixtura {name}: menovitý pôvod"
        );
        assert_eq!(
            f["status"].as_str(),
            Some("present"),
            "syntetická fixtura {name}: súbor existuje na diskoch"
        );
        let produced = f["produced_by"].as_str().unwrap_or("");
        assert!(
            produced.contains("NIE MMEX"),
            "syntetická fixtura {name}: 'produced_by' musí DOSLOVNE povedať, že ju nevyrobil MMEX"
        );
        // Pôvod je dokazovateľný replayom: generátor musí byť menovitý a
        // musí na diskoch existovať (D-104 — nie tvrdenie, ale prostriedok).
        let gen = f["generator"].as_str().unwrap_or("");
        assert!(
            gen.contains("gen_wi374_fixtures.py"),
            "syntetická fixtura {name}: musí menovať generátor, ktorý ju vytvoril"
        );
        let gen_head = gen.split(' ').next().unwrap_or("");
        assert!(
            dir.join(gen_head).is_file(),
            "syntetická fixtura {name}: menovaný generátor '{gen_head}' neexistuje — replay nie je možný"
        );
        assert!(
            f.get("expected_json").is_none(),
            "syntetická fixtura {name}: nesmie mať expected.json — jeho hodnoty by \
             tvárili MMEX report, ktorý nikto nečítal"
        );
        assert!(
            !dir.join(name.replace(".mmb", ".expected.json")).exists(),
            "syntetická fixtura {name}: na diskoch leží expected.json, ktorý manifest nepredáva"
        );
    }
    assert_eq!(
        declared,
        SYNTHETIC_FIXTURES.len(),
        "každá menovitá syntetická fixtúra musí mať záznam v manifeste"
    );
}

#[test]
fn every_slot_has_reason_and_question_and_disk_matches_status() {
    let dir = fixtures_dir();
    let m = manifest_value();
    for f in m["fixtures"].as_array().expect("pole 'fixtures'") {
        let name = f["file"].as_str().expect("'file'");
        match f["status"].as_str().expect("fixture musí mať 'status' ('slot' alebo 'present')") {
            "slot" => {
                let reason = f["reason"].as_str().unwrap_or("").trim().to_owned();
                let question = f["question_for_owner"].as_str().unwrap_or("").trim().to_owned();
                assert!(!reason.is_empty(), "slot {name}: chýba DOSLOVNÝ dôvod ('reason')");
                assert!(
                    !question.is_empty(),
                    "slot {name}: chýba otázka pre ownera ('question_for_owner')"
                );
                assert!(
                    !dir.join(name).exists(),
                    "fixtura {name} existuje na diskoch, ale manifest ju má ešte ako slot — prepni status na 'present' a zapiš nameranú verziu"
                );
            }
            "present" => {
                assert!(
                    dir.join(name).exists(),
                    "manifest volá {name} 'present', ale súbor chýba"
                );
            }
            other => panic!("fixtura {name}: neznámy status '{other}' (čakám 'slot' alebo 'present')"),
        }
    }
}

#[test]
fn no_unlisted_fixture_files_on_disk() {
    let dir = fixtures_dir();
    let m = manifest_value();
    let listed: Vec<&str> = m["fixtures"]
        .as_array()
        .expect("pole 'fixtures'")
        .iter()
        .map(|f| f["file"].as_str().expect("'file'"))
        .collect();
    for entry in fs::read_dir(&dir).expect("adresár tests/fixtures/mmex musí existovať") {
        let path = entry.expect("položka read_dir").path();
        let ext = match path.extension().and_then(|e| e.to_str()) {
            Some(e) => e,
            None => continue,
        };
        if ext == "mmb" || ext == "emb" {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            assert!(
                listed.contains(&name),
                "súbor {} je na diskoch, ale nie je v manifest.json — pridaj ho so statusom 'present'",
                path.display()
            );
        }
    }
}

#[test]
fn every_present_fixture_is_readable_and_versioned() {
    let dir = fixtures_dir();
    let m = manifest_value();
    let mut present = 0usize;
    for f in m["fixtures"].as_array().expect("pole 'fixtures'") {
        if f["status"].as_str() != Some("present") {
            continue;
        }
        present += 1;
        let name = f["file"].as_str().expect("'file'");
        let path = dir.join(name);
        if name.ends_with(".emb") {
            // .emb je šifrovaný (doc 1019 §1) — MUSÍ zlyhať ako plain SQLite.
            // Pozor: SQLite otvára lenivo, preto rozhoduje až prvý dotaz.
            let bytes = fs::read(&path).unwrap_or_else(|e| panic!("neviem čítať {name}: {e}"));
            assert!(
                !bytes.starts_with(SQLITE_MAGIC),
                "šifrovaná fixtura {name} má hlavičku plain SQLite — nie je šifrovaná"
            );
            let readable = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                .and_then(|c| c.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get::<_, i64>(0)));
            match readable {
                Ok(n) => panic!("šifrovaná fixtura {name} sa dala čítať ako plain SQLite ({n} objektov)"),
                Err(e) => assert!(
                    !e.to_string().contains(ENCRYPTED_EMB_TEST_PASSWORD),
                    "chybová hláška nesmie obsahovať heslo"
                ),
            }
            println!("fixtura {name}: existuje, nedá sa čítať ako plain SQLite (šifrovaná) OK");
            continue;
        }
        if f["mr_ci"].as_str() == Some("header_only") {
            // big_50k: v MR CI len hlavička + user_version, bez integrity_check
            // (plná kontrola: #[ignore] test big_50k_full_integrity).
            let mut head = [0u8; 16];
            use std::io::Read;
            fs::File::open(&path)
                .and_then(|mut h| h.read_exact(&mut head))
                .unwrap_or_else(|e| panic!("neviem čítať hlavičku {name}: {e}"));
            assert_eq!(&head, SQLITE_MAGIC, "fixtura {name} nemá hlavičku plain SQLite");
            let conn = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                .unwrap_or_else(|e| panic!("fixtura {name} nie je čitateľná len-na-čítanie: {e}"));
            let user_version: i64 = conn
                .query_row("PRAGMA user_version", [], |r| r.get(0))
                .expect("PRAGMA user_version");
            if let Some(want) = f["expected"]["user_version"].as_i64() {
                assert_eq!(user_version, want, "fixtura {name}: user_version");
            }
            println!("fixtura {name}: hlavička ok, user_version={user_version} (integrity_check len v #[ignore] teste)");
            continue;
        }
        let conn = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap_or_else(|e| panic!("fixtura {name} nie je čitateľná len-na-čítanie: {e}"));
        let check: String = conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .expect("PRAGMA integrity_check");
        assert_eq!(check, "ok", "fixtura {name}: integrity_check zlyhal: {check}");
        let user_version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .expect("PRAGMA user_version");
        if let Some(want) = f["expected"]["user_version"].as_i64() {
            assert_eq!(
                user_version, want,
                "fixtura {name}: PRAGMA user_version = {user_version}, manifest čaká {want}"
            );
        }
        // INFOTABLE_V1/DATAVERSION: doc 1019 §2 označuje kľúč aj stĺpce ako
        // „⚠ overiť“, preto ich čítame dynamicky (prvé dva stĺpce tabuľky),
        // nie naslepo z knowledge kódu MMEX (D-104).
        let mut dataversion: Option<String> = None;
        let mut cols: Vec<String> = Vec::new();
        if let Ok(mut st) = conn.prepare("PRAGMA table_info(INFOTABLE_V1)") {
            if let Ok(rows) = st.query_map([], |r| r.get::<_, String>(1)) {
                for col in rows.flatten() {
                    cols.push(col);
                }
            }
        }
        if cols.len() >= 2 {
            // Zmerané na súboroch z MMEX 1.5–1.9.4: stĺpce sú (id, názov, hodnota) —
            // kľúč/hodnotu hľadáme podľa mena stĺpca, nie podľa poradia.
            let pick = |needle: &str, fallback: usize| {
                cols.iter()
                    .find(|c| c.to_ascii_uppercase().contains(needle))
                    .cloned()
                    .unwrap_or_else(|| cols[fallback.min(cols.len() - 1)].clone())
            };
            let (kcol, vcol) = (pick("NAME", 0), pick("VALUE", 1));
            let sql = format!("SELECT CAST(\"{kcol}\" AS TEXT), CAST(\"{vcol}\" AS TEXT) FROM INFOTABLE_V1");
            if let Ok(mut st) = conn.prepare(&sql) {
                if let Ok(rows) = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) {
                    for row in rows.flatten() {
                        if row.0.eq_ignore_ascii_case("DATAVERSION") {
                            dataversion = Some(row.1);
                        }
                    }
                }
            }
        }
        if let Some(want) = f["expected"]["dataversion"].as_str() {
            match &dataversion {
                Some(got) => assert_eq!(
                    got, want,
                    "fixtura {name}: DATAVERSION '{got}' != manifest '{want}'"
                ),
                None => panic!(
                    "fixtura {name}: manifest čaká DATAVERSION '{want}', ale INFOTABLE_V1 taký riadok nemá — zmeraj skutočný kľúč zo súboru (doc 1019 §2 '⚠ overiť')"
                ),
            }
        }
        println!(
            "fixtura {name}: čitateľná, integrity ok, user_version={user_version}, dataversion={dataversion:?}"
        );
    }
    println!(
        "skutočne existujúcich MMEX fixtúr: {present} (zvyšok sú sloty v manifest.json — dôvody a otázky pre ownera, pozri README.md)"
    );
}

#[test]
fn every_expected_json_validates_and_money_is_integer_minor_units() {
    let dir = fixtures_dir();
    let m = manifest_value();
    let mut checked = 0usize;
    for f in m["fixtures"].as_array().expect("pole 'fixtures'") {
        let name = f["file"].as_str().expect("'file'");
        let ej_name = match f["expected_json"].as_str() {
            Some(s) if !s.is_empty() => s.to_owned(),
            _ => continue,
        };
        let ej_path = dir.join(&ej_name);
        if !ej_path.exists() {
            // expected.json pre slot nesmie existovať skôr ako fixtúra —
            // hodnoty sa odčítavajú z MMEX reportov až pri MMEX-výrobe.
            assert_eq!(
                f["status"].as_str(),
                Some("slot"),
                "fixtura {name} je 'present', ale chýba jej {ej_name} — test zhody by nemal pravdu"
            );
            continue;
        }
        checked += 1;
        let e = read_json(&ej_path);
        for key in VALIDATOR_REQUIRED {
            assert!(
                e.get(key).is_some(),
                "{ej_name}: chýba povinný kľúč '{key}' (expected.schema.json)"
            );
        }
        assert_eq!(
            e["schema"].as_str(),
            Some("mmex-expected/1"),
            "{ej_name}: 'schema' musí byť 'mmex-expected/1'"
        );
        assert_eq!(
            e["fixture"].as_str(),
            Some(name),
            "{ej_name}: 'fixture' musí byť '{name}'"
        );
        let source = e["source"].as_str().unwrap_or("");
        assert!(
            source == "mmex_reports" || source == "not_mmex_reports",
            "{ej_name}: 'source' musí byť 'mmex_reports' (pravda pre zhodu, doc 1019 §7) alebo 'not_mmex_reports' (NIE je pravda pre zhodu)"
        );
        if source == "mmex_reports" {
            assert!(
                e["read_from"].as_str().is_some_and(|s| !s.trim().is_empty()),
                "{ej_name}: source 'mmex_reports' vyžaduje 'read_from' (MMEX verzia/stroj/dátum odčítania)"
            );
        }
        if let Some(want) = f["expected"]["user_version"].as_i64() {
            assert_eq!(
                e["db_version"]["user_version"].as_i64(),
                Some(want),
                "{ej_name}: db_version.user_version sa nezhoduje s manifestom"
            );
        }
        let as_of = e["as_of"].as_str().unwrap_or("");
        assert!(is_yyyy_mm_dd(as_of), "{ej_name}: 'as_of' musí byť YYYY-MM-DD");
        let balances = match e["account_balances"].as_array() {
            Some(a) => a,
            None => panic!("{ej_name}: 'account_balances' musí byť pole"),
        };
        for bal in balances {
            assert!(bal["account"].is_string(), "{ej_name}: account_balances.account musí byť reťazec");
            assert!(bal["currency"].is_string(), "{ej_name}: account_balances.currency musí byť reťazec");
            assert!(
                is_integer_minor_units(&bal["balance_minor"]),
                "{ej_name}: balance_minor musí byť integer minor units (i64), nikdy float (D-35)"
            );
            assert!(
                bal["scale"].is_i64() && bal["scale"].as_i64().unwrap_or(0) >= 1,
                "{ej_name}: scale musí byť integer >= 1 (CURRENCYFORMATS_V1.SCALE, doc 1019 §3.7)"
            );
        }
        let totals = match e["category_totals_by_year"].as_array() {
            Some(a) => a,
            None => panic!("{ej_name}: 'category_totals_by_year' musí byť pole"),
        };
        for row in totals {
            assert!(row["category"].is_string(), "{ej_name}: category_totals_by_year.category musí byť reťazec");
            assert!(row["year"].is_i64(), "{ej_name}: year musí byť integer");
            assert!(
                is_integer_minor_units(&row["total_minor"]),
                "{ej_name}: total_minor musí byť integer minor units (i64), nikdy float (D-35)"
            );
            assert!(
                row["scale"].is_i64() && row["scale"].as_i64().unwrap_or(0) >= 1,
                "{ej_name}: scale musí byť integer >= 1"
            );
        }
        let counts = match e["counts"].as_object() {
            Some(o) => o,
            None => panic!("{ej_name}: 'counts' musí byť objekt"),
        };
        assert!(!counts.is_empty(), "{ej_name}: 'counts' nesmie byť prázdny (počty z §7)");
        for (k, v) in counts {
            assert!(is_integer_minor_units(v), "{ej_name}: counts['{k}'] musí byť integer");
        }
    }
    println!(
        "validovaných expected.json: {checked} (hodnoty odčítané z MMEX reportov v MMEX lab hosti)"
    );
}

#[test]
fn schema_file_and_validator_agree_on_required_keys() {
    let dir = fixtures_dir();
    let s = read_json(&dir.join("expected.schema.json"));
    let required: Vec<&str> = s["required"]
        .as_array()
        .expect("expected.schema.json: 'required' musí byť pole")
        .iter()
        .map(|v| v.as_str().expect("required položka je reťazec"))
        .collect();
    for k in VALIDATOR_REQUIRED {
        assert!(
            required.contains(&k),
            "validátor vyžaduje '{k}', ale expected.schema.json nie — rozchádzajú sa"
        );
    }
    for k in &required {
        assert!(
            VALIDATOR_REQUIRED.contains(k),
            "expected.schema.json vyžaduje '{k}', ale validátor nie — rozchádzajú sa"
        );
    }
}

/// **WI 369 (poznámka M2 v verdiktu #4359):** tento test sa volal
/// `big_50k_never_runs_in_mr_ci` a tvrdil, že `big_50k` v MR CI vôbec nebeží.
/// To nie je pravda — **parita importu**
/// (`wi369_big_50k_import_parity_expected_json`) v MR CI beží naplno (~57 s),
/// na príkaz riaditeľa (zaznam **#4333**; karta WI 369 zakazuje `#[ignore]`).
/// To, čo skutočne platí, je polovica o `integrity_check`: v MR CI sa z fixtúry
/// kontroluje len hlavička + `PRAGMA user_version`. Test preto pinuje
/// `mr_ci = header_only` a navyše vyžaduje, aby `ci_policy` menoval **obe** veci.
/// Policy, ktorý opisuje želanie namiesto toho, čo CI robí, je presne ten druh
/// rozporu, ktorý WI 369 lieči — preto už len `contains("MR CI")` nestačí.
#[test]
fn big_50k_integrity_check_nebezi_v_mr_ci() {
    let m = manifest_value();
    let big = m["fixtures"]
        .as_array()
        .expect("pole 'fixtures'")
        .iter()
        .find(|f| f["file"].as_str() == Some("big_50k.mmb"))
        .expect("big_50k.mmb musí mať záznam v manifeste (doc 1019 §7 bod 5)");
    if big["status"].as_str() == Some("present") {
        assert_eq!(
            big["mr_ci"].as_str(),
            Some("header_only"),
            "big_50k.mmb v MR CI: len hlavička + user_version (mr_ci = 'header_only'), plná kontrola len v #[ignore] teste"
        );
    }
    let policy = big["ci_policy"].as_str().unwrap_or("");
    assert!(
        policy.contains("MR CI") && policy.contains("integrity_check") && policy.contains("ExitCode::FAILURE"),
        "big_50k.mmb musí mať 'ci_policy' o tom, čo sa kontroluje v MR CI (WI 200: bench = vlastný main s ExitCode::FAILURE, číslo z ignorovaného testu nie je výsledok)"
    );
    assert!(
        policy.contains("wi369_big_50k_import_parity_expected_json") && policy.contains("#4333"),
        "ci_policy musí menovať paritný test, ktorý v MR CI SKUTOČNE beží, a rozhodnutie, ktoré to pripúšťa — inak manifest rozporuje realitu (poznámka M2 #4359)"
    );
}

/// Plná kontrola `big_50k.mmb` (integrity_check + počet transakcií podľa
/// `big_50k.expected.json`). `#[ignore]` — nesmie spomaliť MR CI; spúšťa sa
/// ručne: `cargo test --test mmex_fixtures -- --ignored big_50k_full_integrity`.
/// Nemeria čas (žiadne číslo výkonu odtiaľto nie je výsledok, WI 199/200).
#[test]
#[ignore]
fn big_50k_full_integrity() {
    let dir = fixtures_dir();
    let path = dir.join("big_50k.mmb");
    let conn = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("big_50k.mmb musí byť čitateľná len-na-čítanie");
    let check: String = conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .expect("PRAGMA integrity_check");
    assert_eq!(check, "ok", "big_50k.mmb: integrity_check");
    let e = read_json(&dir.join("big_50k.expected.json"));
    let want = e["counts"]["transactions"].as_i64().expect("counts.transactions");
    let got: i64 = conn
        .query_row("SELECT count(*) FROM CHECKINGACCOUNT_V1", [], |r| r.get(0))
        .expect("počet transakcií");
    assert_eq!(got, want, "big_50k.mmb: počet transakcií vs. MMEX import dialog");
}

#[test]
fn manifest_states_honesty_literally() {
    let m = manifest_value();
    let honesty = m["honesty"].as_str().unwrap_or("");
    assert!(
        honesty.contains("slot") || honesty.contains("SLOT"),
        "manifest.json musí DOSLOVNE uvádzať, že fixtúry sú sloty"
    );
    assert!(
        honesty.contains("MMEX reportov") || honesty.contains("MMEX reports"),
        "manifest.json musí DOSLOVNE uvádzať, že hodnoty expected.json sa odčítavajú z MMEX reportov (a zatiaľ žiadne odčítané nie sú)"
    );
}

/// WI 216 — `full_v19.mmb`: každá oblasť zo špecifikácie (doc 1019 §7 bod 2)
/// je v súbore naozaj prítomná, alebo je s presným dôvodom v `omitted`.
/// Čítame len našu vlastnú fixtúru (len na čítanie) — počty, nie hodnoty;
/// hodnoty pre test zhody sú v `full_v19.expected.json` (odčítané z MMEX).
#[test]
fn full_v19_covers_spec_or_lists_omitted() {
    let dir = fixtures_dir();
    let e = read_json(&dir.join("full_v19.expected.json"));
    let omitted = e["omitted"].as_array().expect("full_v19.expected.json: 'omitted' musí byť pole");
    for o in omitted {
        assert!(
            o["what"].as_str().is_some_and(|s| !s.trim().is_empty())
                && o["reason"].as_str().is_some_and(|s| !s.trim().is_empty()),
            "omitted položka musí mať neprázdne 'what' aj 'reason': {o}"
        );
    }
    let zip = e["extra"]["attachments"]["zip"].as_str().expect("extra.attachments.zip");
    let zip_bytes = fs::read(dir.join(zip)).unwrap_or_else(|err| panic!("chýba {zip}: {err}"));
    assert!(zip_bytes.starts_with(b"PK"), "{zip} nie je ZIP");

    let conn = Connection::open_with_flags(dir.join("full_v19.mmb"), OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("full_v19.mmb sa musí dať otvoriť len na čítanie");
    let n = |sql: &str| -> i64 {
        conn.query_row(sql, [], |r| r.get(0))
            .unwrap_or_else(|err| panic!("dotaz zlyhal ({sql}): {err}"))
    };
    let checks: [(&str, &str, i64); 22] = [
        ("typy účtov", "SELECT count(DISTINCT ACCOUNTTYPE) FROM ACCOUNTLIST_V1", 8),
        ("zatvorený účet", "SELECT count(*) FROM ACCOUNTLIST_V1 WHERE STATUS = 'Closed'", 1),
        ("meny účtov (EUR/USD/CZK/BTC)", "SELECT count(DISTINCT CURRENCYID) FROM ACCOUNTLIST_V1", 4),
        ("história kurzov (≥ 3 meny)", "SELECT count(DISTINCT CURRENCYID) FROM CURRENCYHISTORY_V1", 3),
        ("prevod medzi menami", "SELECT count(*) FROM CHECKINGACCOUNT_V1 WHERE TRANSCODE = 'Transfer' AND TRANSAMOUNT <> TOTRANSAMOUNT", 2),
        ("všetky stavy transakcií", "SELECT count(DISTINCT STATUS) FROM CHECKINGACCOUNT_V1", 5),
        ("transakcia v koši", "SELECT count(*) FROM CHECKINGACCOUNT_V1 WHERE DELETEDTIME IS NOT NULL AND DELETEDTIME <> ''", 1),
        ("farba transakcie", "SELECT count(*) FROM CHECKINGACCOUNT_V1 WHERE COLOR > 0", 1),
        ("split riadky", "SELECT count(*) FROM SPLITTRANSACTIONS_V1", 2),
        ("tagy na split riadkoch", "SELECT count(*) FROM TAGLINK_V1 WHERE REFTYPE = 'TransactionSplit'", 2),
        ("uzamknutý výpis", "SELECT count(*) FROM ACCOUNTLIST_V1 WHERE STATEMENTLOCKED = 1", 1),
        ("kategória 3. úrovne", "SELECT count(*) FROM CATEGORY_V1 c JOIN CATEGORY_V1 p ON p.CATEGID = c.PARENTID WHERE p.PARENTID <> -1", 1),
        ("neaktívna kategória", "SELECT count(*) FROM CATEGORY_V1 WHERE ACTIVE = 0", 1),
        ("skrytý príjemca", "SELECT count(*) FROM PAYEE_V1 WHERE ACTIVE = 0", 1),
        ("vzory príjemcov", "SELECT count(*) FROM PAYEE_V1 WHERE PATTERN IS NOT NULL AND PATTERN NOT IN ('', '{}')", 1),
        ("8 typov vlastných polí", "SELECT count(DISTINCT TYPE) FROM CUSTOMFIELD_V1", 8),
        ("hodnoty vlastných polí", "SELECT count(*) FROM CUSTOMFIELDDATA_V1", 8),
        ("17 typov opakovania plánov", "SELECT count(DISTINCT REPEATS % 100) FROM BILLSDEPOSITS_V1", 17),
        ("ročný aj mesačný rozpočet", "SELECT count(*) FROM BUDGETYEAR_V1", 2),
        ("7 typov majetku", "SELECT count(DISTINCT ASSETTYPE) FROM ASSETS_V1", 7),
        ("2 akcie s históriou cien", "SELECT count(DISTINCT SYMBOL) FROM STOCKHISTORY_V1", 2),
        ("príloha + GRM report", "SELECT (SELECT count(*) FROM ATTACHMENT_V1) + (SELECT count(*) FROM REPORT_V1)", 2),
    ];
    for (what, sql, min) in checks {
        let got = n(sql);
        assert!(got >= min, "full_v19.mmb: {what} — čakám aspoň {min}, je {got}");
    }
}

// --- WI 216 (prevzal M1): hodnoty `full_v19.expected.json` viazané na fixtúru
//
// Prečo tento blok existuje (merané, nie hypotéza): test vyššie meria
// `got >= min`. V `full_v19.expected.json` som prepísal `counts.transactions`
// **20 → 21** a suite zostala zelená — hodnoty odčítané z MMEX teda neboli
// viazané na dáta v `.mmb`. Nasledujúce testy viažu **počty a zostatky**
// menovite (`assert_eq!`), s neznámym kľúčom ako hlasnou chybou.
//
// Čo viazané **nie je** a prečo, aby to nikto nečítal ako hotovú paritu:
// - `category_totals_by_year` (11 riadkov) — MMEX ich sčítava v mene knihy (EUR)
//   a medzimenové položky prevádza kurzom z `CURRENCYHISTORY_V1` (merané:
//   `Travel` 45,50 USD × 0,88 = 40,04 EUR; `Other Income` 0,1 BTC × 90 000 =
//   9 000 EUR). Výber kurzu je definícia MMEX, nie naša — viazať ju by znamenalo
//   prevziať cudzie pravidlo bez karty. Nález, patrí na samostatnú kartu.
// - **importná parita** tejto fixtúry: `full_v19.mmb` sa na write-cestu
//   nedostane — obsahuje účet `Akcie ACME` s `ACCOUNTTYPE = 'Shares'`, ktorý
//   importér odmieta menovitým kódom (WI 247), a na baze pred 130!217 padá
//   skôr na mene (v `CURRENCYNAME` je „Euro“, ISO 4217 je v `CURRENCY_SYMBOL`).
//   Stráž to test `full_v19_write_path_rejects_the_fixture_loudly`.

/// Kľúč `counts` → SQL nad fixtúrou. Predikát je priamo pri kľúči, lebo
/// predikát je tá pravda, ktorú MMEX ukazuje na konkrétnej obrazovke.
fn full_v19_count_sql(key: &str) -> Option<&'static str> {
    Some(match key {
        // MMEX „Accounts > Edit Account“: všetky účty, teda aj zatvorený
        // `Stary ucet`, aj typy `Asset` a `Shares`.
        "accounts" => "SELECT count(*) FROM ACCOUNTLIST_V1",
        // MMEX „All Transactions“ má SN 1..20 — záznam v koši (`DELETEDTIME`
        // neprázdne) v ňom nie je. Práve tento predikát odlišuje 20 od 21:
        // bez neho by prepísaná 21 prešla zelenou.
        "transactions" => "SELECT count(*) FROM CHECKINGACCOUNT_V1 \
                           WHERE DELETEDTIME IS NULL OR DELETEDTIME = ''",
        // MMEX „Scheduled Transactions“: 17 položiek (17 typov opakovania).
        "scheduled_transactions" => "SELECT count(*) FROM BILLSDEPOSITS_V1",
        // MMEX „Assets“: 7 záznamov (7 typov majetku).
        "assets" => "SELECT count(*) FROM ASSETS_V1",
        // MMEX „Stock Portfolio: Portfolio“: 2 akcie.
        "stocks" => "SELECT count(*) FROM STOCK_V1",
        _ => return None,
    })
}

/// `counts.*` z `expected.json` (odčítané z MMEX) == SQL nad `.mmb`, menovite.
#[test]
fn full_v19_expected_counts_match_sqlite_fixture() {
    let dir = fixtures_dir();
    let e = read_json(&dir.join("full_v19.expected.json"));
    let conn = Connection::open_with_flags(dir.join("full_v19.mmb"), OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("full_v19.mmb sa musí dať otvoriť len na čítanie");
    let counts = e["counts"]
        .as_object()
        .expect("full_v19.expected.json: 'counts' musí byť objekt");
    assert!(
        !counts.is_empty(),
        "full_v19: prázdne 'counts' nie je pravda — fixtúra nič nedokazuje"
    );
    for (key, want_v) in counts {
        let want = want_v
            .as_i64()
            .unwrap_or_else(|| panic!("full_v19: counts.{key} nie je integer: {want_v}"));
        let sql = full_v19_count_sql(key).unwrap_or_else(|| {
            panic!(
                "full_v19: counts.{key} je neznámy kľúč — pridaj mu SQL väzbu vedome, \
                 nenechaj počet ticho neporovnaný"
            )
        });
        let got: i64 = conn
            .query_row(sql, [], |r| r.get(0))
            .unwrap_or_else(|err| panic!("full_v19: dotaz na counts.{key} zlyhal ({sql}): {err}"));
        assert_eq!(
            want, got,
            "full_v19: counts.{key} (expected.json ← MMEX) vs SQLite fixtúra"
        );
    }
}

/// Zostatok tak, ako ho MMEX ukazuje na Dashboarde (merané na týchto dátach,
/// 8/8 účtov sedí): `INITIALBAL` + `Deposit` (pričíta `TRANSAMOUNT`)
/// − `Withdrawal` (odpočíta `TRANSAMOUNT`); pri `Transfer` odpočíta
/// `TRANSAMOUNT` z odosielateľa a pripočíta `TOTRANSAMOUNT` príjemcovi —
/// `TOTRANSAMOUNT` je suma v mene cieľa, preto prevod medzi menami nemá
/// rovnaké číslo na oboch stranách. Vylúčené: záznam v koši (`DELETEDTIME`)
/// a `void` (`STATUS = 'V'`); sčítava sa po `as_of` (vrátane hranice, D-56).
/// MMEX ukladá sumy ako REAL — na i64 minor units prevádzame **na riadku**
/// (`(x * scale).round()`), aby sa chyba nezbierala sčítaním floatov.
fn full_v19_balance_minor(
    conn: &Connection,
    account_id: i64,
    scale: i64,
    as_of: &str,
) -> Result<i64, rusqlite::Error> {
    let initial: f64 = conn.query_row(
        "SELECT INITIALBAL FROM ACCOUNTLIST_V1 WHERE ACCOUNTID = ?1",
        [account_id],
        |r| r.get(0),
    )?;
    let to_minor = |x: f64| -> i64 { (x * scale as f64).round() as i64 };
    let mut minor = to_minor(initial);
    let mut stmt = conn.prepare(
        "SELECT ACCOUNTID, TOACCOUNTID, TRANSCODE, TRANSDATE, STATUS, TRANSAMOUNT, TOTRANSAMOUNT, DELETEDTIME \
         FROM CHECKINGACCOUNT_V1",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, f64>(5)?,
            r.get::<_, f64>(6)?,
            r.get::<_, Option<String>>(7)?,
        ))
    })?;
    for row in rows {
        let (from, to, code, date, status, amount, to_amount, deleted) = row?;
        if matches!(deleted.as_deref(), Some(d) if !d.is_empty()) {
            continue;
        }
        if status == "V" {
            continue;
        }
        if date.get(..10).unwrap_or(&date) > as_of {
            continue;
        }
        match code.as_str() {
            "Transfer" => {
                if from == account_id {
                    minor -= to_minor(amount);
                }
                if to == account_id {
                    minor += to_minor(to_amount);
                }
            }
            "Deposit" | "Receive" => {
                if from == account_id {
                    minor += to_minor(amount);
                }
            }
            "Withdrawal" | "Payment" => {
                if from == account_id {
                    minor -= to_minor(amount);
                }
            }
            other => panic!(
                "full_v19: TRANSCODE {other:?} nepoznám — sčítanie by bolo tichou domnienkou, \
                 prirad mu znamienko vedome"
            ),
        }
    }
    Ok(minor)
}

/// `account_balances` z `expected.json` == zostatky vypočítané zo `.mmb`,
/// menovite v i64 minor units (D-35). Plus množinová asercia: expected.json
/// viaže presne tie účty, ktoré MMEX zobrazuje na Dashboarde.
#[test]
fn full_v19_expected_balances_match_sqlite_fixture() {
    let dir = fixtures_dir();
    let e = read_json(&dir.join("full_v19.expected.json"));
    let as_of = e["as_of"]
        .as_str()
        .expect("full_v19.expected.json: 'as_of' musí byť reťazec");
    let conn = Connection::open_with_flags(dir.join("full_v19.mmb"), OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("full_v19.mmb sa musí dať otvoriť len na čítanie");
    let rows = e["account_balances"]
        .as_array()
        .expect("full_v19.expected.json: 'account_balances' musí byť pole");
    assert!(
        !rows.is_empty(),
        "full_v19: prázdne 'account_balances' nie je pravda — fixtúra nič nedokazuje"
    );

    let mut bound: BTreeSet<String> = BTreeSet::new();
    for row in rows {
        let name = row["account"].as_str().expect("account_balances[].account");
        let want = row["balance_minor"]
            .as_i64()
            .unwrap_or_else(|| panic!("full_v19: balance_minor nie je integer: {row}"));
        let want_scale = row["scale"]
            .as_i64()
            .expect("account_balances[].scale musí byť integer");
        let want_ccy = row["currency"].as_str().expect("account_balances[].currency");
        assert!(
            bound.insert(name.to_string()),
            "full_v19: expected.json má duplicitný riadok účtu {name:?}"
        );

        // MMEX píše ISO 4217 do `CURRENCY_SYMBOL`, do `CURRENCYNAME` zobrazové
        // meno („Euro“) — merané na týchto dátach; WI 369 to istí aj na
        // našej importnej ceste.
        let (account_id, symbol, scale) = conn
            .query_row(
                "SELECT a.ACCOUNTID, cf.CURRENCY_SYMBOL, cf.SCALE \
                 FROM ACCOUNTLIST_V1 a \
                 JOIN CURRENCYFORMATS_V1 cf ON cf.CURRENCYID = a.CURRENCYID \
                 WHERE a.ACCOUNTNAME = ?1",
                [name],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)),
            )
            .unwrap_or_else(|err| {
                panic!("full_v19: účet {name:?} v fixtúre nie je ({err}) — expected.json ho očakáva")
            });
        assert_eq!(
            want_ccy, symbol,
            "full_v19: menu účtu {name:?} (expected.json vs CURRENCYFORMATS_V1.CURRENCY_SYMBOL)"
        );
        assert_eq!(
            want_scale, scale,
            "full_v19: mierka účtu {name:?} (expected.json scale vs CURRENCYFORMATS_V1.SCALE)"
        );

        let got = full_v19_balance_minor(&conn, account_id, scale, as_of)
            .unwrap_or_else(|err| panic!("full_v19: zostatok účtu {name:?}: {err}"));
        assert_eq!(
            want, got,
            "full_v19: zostatok účtu {name:?} k {as_of} — expected.json (MMEX Dashboard) \
             vs SQLite fixtúra (i64 minor units)"
        );
    }

    // Množina viazaných účtov = účty, ktoré MMEX ukazuje na Dashboarde:
    // otvorené, mimo `Asset` (majetok má vlastný panel) a `Shares`.
    // Chytí aj tiché vyradenie účtu z expected.json.
    let mut shown: BTreeSet<String> = BTreeSet::new();
    let mut stmt = conn
        .prepare(
            "SELECT ACCOUNTNAME FROM ACCOUNTLIST_V1 \
             WHERE STATUS = 'Open' AND ACCOUNTTYPE NOT IN ('Asset','Shares')",
        )
        .expect("dotaz na zoznam účtov");
    for name in stmt
        .query_map([], |r| r.get::<_, String>(0))
        .expect("riadky účtov")
    {
        shown.insert(name.expect("názov účtu"));
    }
    assert_eq!(
        bound, shown,
        "full_v19: expected.json musí viazať presne účty, ktoré MMEX zobrazuje na Dashboarde \
         (Open, mimo Asset/Shares)"
    );
}

/// `full_v19.mmb` sa na našu write-cestu **nedostane** — a tento test to drží
/// ako menovité zamietnutie, nie ako tichú domnienku, že parita je overená:
/// - na tejto baze zlyhá import na mene (`CURRENCYNAME` = „US dollar“, ISO 4217
///   MMEX píše do `CURRENCY_SYMBOL`; opravuje 130!217),
/// - po tej oprave zlyhá na účte `Akcie ACME` s `ACCOUNTTYPE = 'Shares'`,
///   ktorý importér odmieta menovitým kódom (WI 247: tichá konverzia na
///   `investment` je zakázaná).
///
/// Test zámerne **neakceptuje úspech**. Ak sa fixtúra raz začne importovať,
/// padne a vynúti skutočnú importnú paritu (karta WI 369), nie tiché
/// „zrejme to už sedí“. `#[cfg]` je nutný: tento súbor sa kompiluje aj v
/// light buildu (`--no-default-features`), kde finance modul nie je.
#[cfg(feature = "module-finance")]
#[test]
fn full_v19_write_path_rejects_the_fixture_loudly() {
    use node::modules::finance::mmex_import::plan_import;
    use node::modules::finance_mmex::open_mmb_readonly;

    let dir = fixtures_dir();
    let file = open_mmb_readonly(&dir.join("full_v19.mmb"), 64 * 1024 * 1024)
        .expect("full_v19.mmb sa otvorí read-only");
    let book = "00000000000000000000000000000000000000000000000000000000000000aa";
    let err = plan_import(&file, book, "wi216-probe", "EUR")
        .expect_err("full_v19 MUSÍ na write-cestu zlyhať hlasne — importná parita nie je viazaná");
    const DOVOLENÉ: [&str; 2] = ["mmex_currency_not_iso", "account_type_shares_unsupported"];
    assert!(
        DOVOLENÉ.contains(&err.code),
        "full_v19: zamietnutie má kód {}, čakal som jeden z {DOVOLENÉ:?} — detail: {}",
        err.code,
        err.detail,
    );
    assert!(
        !err.detail.trim().is_empty(),
        "full_v19: zamietnutie {} musí mať neprázdny detail",
        err.code
    );
}

// ===========================================================================
// WI 373 (F19+): strojovo viazané pravidlo FX prevodu `category_totals_by_year`
// ===========================================================================
//
// Prečo tento blok existuje (merané, nie hypotéza): `full_v19.expected.json`
// má 11 riadkov `category_totals_by_year` a všetky sú v mene knihy (EUR),
// ale žiadny test ich neviazal. Kým sme nepreviedli cudzomenové položky,
// žiadny test nedokázal odhaliť, keby sme pravidlo implementovali inak.
//
// KROK A — pravidlo sa meralo z čísel, ktoré fixtúra sama nesie (clean-room
// D-104/D-87: kód MMEX sa nečítal, počúvame len to, čo súbor vráti). Položky
// kategórií (mimo koša a `void`, split má vlastné kategórie) sme zoradili a
// porovnali s `expected.json` pod ôsmimi hypotézami. Aritmetika je presná
// (`Dec = num / 10^pow`, i128), žiadne f64, takže o zhode nerozhoduje šum.
//
//   H1  kurz = posledný riadok histórie meny s CURRDATE <= dátum transakcie,
//       prevádza sa KAŽDÁ položka, sčítavajú sa presné hodnoty a
//       zaokrúhlenie na minor units meny knihy nastane raz, na konci  -> 11/11
//   H2  kurz ako H1, ale sčíta sa v cudzej mene a prevádza sa raz     -> 11/11
//   H3  kurz = posledný riadok histórie vôbec (dátum ignoruje)        ->  8/11
//   H4  žiadny prevod (surové sumy, kurz 1)                           ->  8/11
//   H5  kurz = historický riadok NAJBLIŽŠÍ dátumu (na obe strany)     -> 11/11
//   H6  kurz = CURRENCYFORMATS_V1.BASECONVRATE                        ->  8/11
//   H7  kurz = prvý riadok histórie meny                              ->  9/11
//   H1r ako H1, ale zaokrúhli každú položku a až potom sčíta          -> 11/11
//
// H3, H4, H6 a H7 vyvracajú priamo dáta `full_v19.mmb`:
//   CZK 350,00 k 2025-09-20: 0,0404 → −14,14 EUR (sedí); 0,041 → −14,35;
//     0,0397 → −13,90; surových 350 → −35 000 minor (nesedí nič z toho)
//   USD 45,50 k 2025-08-15:  0,88 → −40,04 (sedí); 0,85 → −38,68; 0,96 → −43,68
//   BTC 0,1 k 2025-03-01:    90 000 → 9 000 EUR (sedí); 80 000 → 8 000
// Súčet 11 riadkov je 856 842 minor = `extra.categories_summary_grand_total_eur_minor`.
//
// Čo `full_v19.mmb` naopak ROZLÍŠIŤ nedokáže (preto existuje sonda v kroku B;
// stráž `full_v19_cannot_separate_rate_choice_from_nearest_nor_conversion_order`
// to drží ako meranie, nie ako tvrdenie):
//  - H1 vs H2: každá kategória má najviac JEDNU položku v cudzej mene, takže
//    „prevádzať každú položku“ a „sčítať v cudzej mene a prevádzať raz“
//    dávajú totžné číslo;
//  - H1 vs H1r: každá prevedená suma je na 2 desatinné miesta presná
//    (45,50 × 0,88 = 40,44; 350 × 0,0404 = 14,14; 0,1 × 90 000 = 9 000),
//    takže poradie zaokrúhlenia nie je vôbec vidieť;
//  - H1 vs H5: žiadna transakcia neleží bližšie k NESKORŠIEMU historickému
//    kurzu ako k skoršiemu, takže „najbližší pred dátumom“ a „najbližší
//    vôbec“ vyberajú vždy ten istý riadok.
//
// KROK B — sonda (`fx_probe_*`): MMEX-shaped SQLite DB, ktorú postavil test
// sám cez rusqlite. **NIE JE TO MMEX-OM VYGENEROVANÁ FIXTÚRA** (rovnaký
// scaffholdingový vzor ako `mmex_mapping.rs`) a jej čísla **neodčítavame z
// MMEX** — sú to čísla, ktoré dáva pravidlo namerané v kroku A. Sonda nie je
// dôkazom o MMEX; dôkazom je, že **každá hypotéza, ktorú full_v19 zlučuje, dá
// na sonde iné číslo** — teda viazanie v kroku C nie je prázdne.
//
// Prečo nie nový committed `.mmb`: `no_unlisted_fixture_files_on_disk` a
// `slot_manifest_covers_all_spec_fixtures` (presne 9 záznamov) nedovolia
// pridať súbor do `tests/fixtures/mmex/` bez zásahu do manifestu, a README
// fixtúr viaže pravdu „súbor so statusom `present` vyrobil sám MMEX v labe“.
// Ručne písanú `.mmb` by sme tým porušili. Syntetická sonda priamo v teste je
// to, čo v tomto repozitári už existujúci vzor robí.
//
// D-35: aritmetika tohto bloku je celočíselná. `CURRVALUE`, `TRANSAMOUNT` a
// `BASECONVRATE` sú v `.mmb` stĺpce s NUMERIC/REAL afinitou, ale SQLite vie
// vrátiť ich najkratší desatinný zápis (`CAST(x AS TEXT)` — merané: `0.0397`,
// `0.041`, `90000`), a ten sa parsovaním na `num / 10^pow` vráti bez straty.
// Test preto **nepoužíva f64 vôbec**. (To je aj odpoveď na problém
// reprezentácie kurzu, ktorý karta očakáva — vidij správa karty.)

/// Presné desatinné číslo `num / 10^pow` (i128). Nikdy f64 — D-35.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Dec {
    num: i128,
    pow: u32,
}

fn pow10(p: u32) -> i128 {
    10i128.checked_pow(p).unwrap_or_else(|| panic!("10^{p} mimo i128"))
}

/// Parser SQLite TEXT reprezentácie čísla (`CAST(x AS TEXT)`): cifry,
/// voliteľné znamienko, voliteľná bodka. Exponent, medzera, `NaN` ani
/// `inf` sa nepripúšťajú — keby sa objavili, test padne a nič netvrdí.
fn dec(text: &str) -> Dec {
    let t = text.trim();
    let (neg, rest) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        panic!("nečaká sa desatinný zápis: {text:?}");
    }
    let mut parts = rest.split('.');
    let int_part = parts.next().unwrap_or("");
    let frac_part = parts.next().unwrap_or("");
    if parts.next().is_some() {
        panic!("viac ako jedna desatinná bodka v {text:?}");
    }
    let digits = format!("{int_part}{frac_part}");
    let num: i128 = digits
        .parse()
        .unwrap_or_else(|e| panic!("nečaká sa číslo {text:?}: {e}"));
    Dec {
        num: if neg { -num } else { num },
        pow: frac_part.len() as u32,
    }
}

/// Posun hodnoty na spoločnú škálu `pow` (násobenie mocninou 10 — presné).
fn dec_at(d: Dec, pow: u32) -> i128 {
    if d.pow > pow {
        panic!("spoločná škála {pow} je menšia ako škála hodnoty {d:?}");
    }
    d.num * pow10(pow - d.pow)
}

/// Zaokrúhlenie `num / 10^pow` na celé číslo, half-away-from-zero. Volá sa
/// **presne raz** na konci (D-35) — nikdy nie dvakrát nad sebou.
fn round_half_away(num: i128, pow: u32) -> i64 {
    let den = pow10(pow);
    let r = if num >= 0 {
        (2 * num + den) / (2 * den)
    } else {
        -((-2 * num + den) / (2 * den))
    };
    i64::try_from(r).unwrap_or_else(|e| panic!("minor units mimo i64: {e}"))
}

/// Počet desatinných miest z `SCALE` (násobok, nie počet miest: 100 → 2).
fn scale_pow(scale: i64) -> u32 {
    if scale < 1 {
        panic!("neplatná mierka {scale}");
    }
    let mut rest = scale;
    let mut pow = 0u32;
    while rest % 10 == 0 {
        rest /= 10;
        pow += 1;
    }
    assert_eq!(rest, 1, "mierka {scale} nie je mocnina desiatky");
    pow
}

/// Počet dní od 1970-01-01 pre `YYYY-MM-DD` (vlastný algoritmus, bez chrono).
/// Potrebný len pre hypotézu H5 („najbližší historický riadok vôbec“),
/// teda na to, aby sme ukázali, čo full_v19 nerozlišuje.
fn days_from_civil(iso: &str) -> i64 {
    let b = iso.as_bytes();
    assert!(b.len() >= 10 && b[4] == b'-' && b[7] == b'-', "čakám YYYY-MM-DD, je {iso:?}");
    let y: i64 = iso[..4].parse().expect("rok");
    let m: i64 = iso[5..7].parse().expect("mesiac");
    let d: i64 = iso[8..10].parse().expect("deň");
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Voľba kurzu — presne tá pravda, ktorú karta meria.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RateChoice {
    /// posledný riadok histórie meny s `CURRDATE <= dátum transakcie` (H1 — nameraný)
    OnOrBefore,
    /// posledný riadok histórie meny vôbec, dátum ignoruje (H3 — vyvrátené)
    LastRow,
    /// prvý riadok histórie meny (H7 — vyvrátené)
    FirstRow,
    /// `CURRENCYFORMATS_V1.BASECONVRATE` (H6 — vyvrátené)
    BaseConv,
    /// historický riadok s najmenším |dátum − dátum transakcie| (H5 — nezamietnuteľné z full_v19)
    NearestAbsolute,
    /// žiadny prevod, kurz = 1 aj pre cudzie meny (H4 — vyvrátené)
    NoConversion,
}

/// Poradie prevodu a zaokrúhlenia (H1 vs H1r vs H2).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Shape {
    /// previesť každú položku, sčítať presné hodnoty, zaokrúhliť raz (H1 — namerané)
    ConvertEachSumThenRound,
    /// previesť a zaokrúhliť každú položku, potom sčítať (H1r — nezamietnuteľné z full_v19)
    RoundEachThenSum,
    /// sčítať v mene položky a previesť raz kurzom k najneskoršiemu dátumu skupiny
    /// (H2 — nezamietnuteľné z full_v19)
    SumPerCurrencyThenConvertOnce,
}

/// (kategória, rok) → súčet v minor units **meny knihy**.
type TotalsMap = BTreeMap<(String, i64), i64>;
/// CURRENCYID → (CURRDATE, CURRVALUE), zoradené podľa dátumu.
type History = BTreeMap<i64, Vec<(String, Dec)>>;

/// Mena knihy: `INFOTABLE_V1.INFONAME='BASECURRENCYID'` → `CURRENCYFORMATS_V1`.
/// Merané na `full_v19.mmb`: id 2 = EUR, SCALE 100.
fn book_currency(conn: &Connection) -> (i64, i64) {
    let id: i64 = conn
        .query_row(
            "SELECT CAST(INFOVALUE AS INTEGER) FROM INFOTABLE_V1 WHERE INFONAME = 'BASECURRENCYID'",
            [],
            |r| r.get(0),
        )
        .expect("INFOTABLE_V1: BASECURRENCYID");
    let scale: i64 = conn
        .query_row(
            "SELECT SCALE FROM CURRENCYFORMATS_V1 WHERE CURRENCYID = ?1",
            [id],
            |r| r.get(0),
        )
        .expect("CURRENCYFORMATS_V1: SCALE meny knihy");
    (id, scale)
}

fn fx_history(conn: &Connection) -> History {
    let mut out: History = BTreeMap::new();
    let mut stmt = conn
        .prepare(
            "SELECT CURRENCYID, CURRDATE, CAST(CURRVALUE AS TEXT) FROM CURRENCYHISTORY_V1 \
             ORDER BY CURRENCYID, CURRDATE",
        )
        .expect("CURRENCYHISTORY_V1");
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .expect("riadky CURRENCYHISTORY_V1");
    for row in rows {
        let (cid, date, value) = row.expect("riadok CURRENCYHISTORY_V1");
        out.entry(cid).or_default().push((date, dec(&value)));
    }
    out
}

fn base_conv_rates(conn: &Connection) -> BTreeMap<i64, Dec> {
    let mut out = BTreeMap::new();
    let mut stmt = conn
        .prepare("SELECT CURRENCYID, CAST(BASECONVRATE AS TEXT) FROM CURRENCYFORMATS_V1")
        .expect("CURRENCYFORMATS_V1");
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
        .expect("riadky CURRENCYFORMATS_V1");
    for row in rows {
        let (cid, rate) = row.expect("riadok CURRENCYFORMATS_V1");
        out.insert(cid, dec(&rate));
    }
    out
}

/// Cesty kategórií `Rodič:Dieťa` z `CATEGORY_V1.PARENTID` — formát, ktorý
/// používa `expected.json` (`Domacnost:Energie:Elektrina`).
fn category_paths_of(conn: &Connection) -> BTreeMap<i64, String> {
    let mut names: BTreeMap<i64, (String, i64)> = BTreeMap::new();
    let mut stmt = conn
        .prepare("SELECT CATEGID, CATEGNAME, PARENTID FROM CATEGORY_V1")
        .expect("CATEGORY_V1");
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })
        .expect("riadky CATEGORY_V1");
    for row in rows {
        let (id, name, parent) = row.expect("riadok CATEGORY_V1");
        names.insert(id, (name, parent));
    }
    let mut out = BTreeMap::new();
    for id in names.keys().copied() {
        let mut parts: Vec<String> = Vec::new();
        let mut cur = id;
        while cur != -1 {
            let (name, parent) = names
                .get(&cur)
                .unwrap_or_else(|| panic!("kategória {cur} nie je v CATEGORY_V1"))
                .clone();
            parts.push(name);
            cur = parent;
            assert!(parts.len() <= 64, "reťazec rodičov kategórie {id} presiahol 64 — cyklus?");
        }
        parts.reverse();
        out.insert(id, parts.join(":"));
    }
    out
}

/// Položka súčtu kategórie tak, ako ju MMEX sčíta v Categories Summary.
struct CatItem {
    category: String,
    year: i64,
    currency: i64,
    amount: Dec,
    date: String,
}

/// Mena položky je **mena účtu**: `CHECKINGACCOUNT_V1` nemá stĺpec
/// `CURRENCYID` (merané `PRAGMA table_info(CHECKINGACCOUNT_V1)` — 16 stĺpcov,
/// žiadny CURRENCYID), takže menu určuje `ACCOUNTLIST_V1.CURRENCYID` cez
/// `ACCOUNTID`. `TOTRANSAMOUNT` je suma v mene cieľového účtu a do súčtu
/// kategórií nevstupuje (prevody v Categories Summary nie sú).
///
/// Znamienko: `Deposit`/`Receive` pripočítavajú, `Withdrawal`/`Payment`
/// odpočítavajú (merané na 11 riadkoch expected.json). Neznámy `TRANSCODE`
/// je panika, nie tichá domnienka.
fn categorised_items(conn: &Connection) -> Vec<CatItem> {
    let paths = category_paths_of(conn);
    let mut out: Vec<CatItem> = Vec::new();
    let mut stmt = conn
        .prepare(
            "SELECT c.TRANSID, a.CURRENCYID, c.TRANSCODE, CAST(c.TRANSAMOUNT AS TEXT), \
                    c.CATEGID, substr(c.TRANSDATE,1,10) \
             FROM CHECKINGACCOUNT_V1 c \
             JOIN ACCOUNTLIST_V1 a ON a.ACCOUNTID = c.ACCOUNTID \
             WHERE (c.DELETEDTIME IS NULL OR c.DELETEDTIME = '') AND c.STATUS <> 'V' \
               AND c.TRANSCODE <> 'Transfer'",
        )
        .expect("CHECKINGACCOUNT_V1");
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, String>(5)?,
            ))
        })
        .expect("riadky CHECKINGACCOUNT_V1");
    for row in rows {
        let (tx_id, currency, code, amount, cat_id, date) = row.expect("riadok CHECKINGACCOUNT_V1");
        let sign: i128 = match code.as_str() {
            "Deposit" | "Receive" => 1,
            "Withdrawal" | "Payment" => -1,
            other => panic!(
                "TRANSCODE {other:?} nepoznám — prirad mu znamienko vedome, \
                 nesčítavaj tichou domnienkou"
            ),
        };
        let amount = dec(&amount);
        let amount = Dec {
            num: sign * amount.num,
            pow: amount.pow,
        };
        let splits: Vec<(i64, String)> = {
            let mut s = conn
                .prepare("SELECT CATEGID, CAST(SPLITTRANSAMOUNT AS TEXT) FROM SPLITTRANSACTIONS_V1 WHERE TRANSID = ?1")
                .expect("SPLITTRANSACTIONS_V1");
            s.query_map([tx_id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
                .expect("riadky splitu")
                .map(|r| r.expect("riadok splitu"))
                .collect()
        };
        let dated = date.clone();
        let year: i64 = date[..4].parse().expect("rok z TRANSDATE");
        if !splits.is_empty() {
            // Split: kategórie má každý riadok splitu vlastnú; suma hlavnej
            // transakcie do súčtu nevstupuje (merané: Elektrina 70 + Plyn 50
            // = −7 000 a −5 000 minor, hlavnej 120 žiadny riadok nevyhovuje).
            for (scat, samount) in splits {
                if scat == -1 {
                    continue;
                }
                let d = dec(&samount);
                out.push(CatItem {
                    category: paths[&scat].clone(),
                    year,
                    currency,
                    amount: Dec {
                        num: sign * d.num,
                        pow: d.pow,
                    },
                    date: dated.clone(),
                });
            }
        } else if cat_id != -1 {
            out.push(CatItem {
                category: paths[&cat_id].clone(),
                year,
                currency,
                amount,
                date: dated,
            });
        }
    }
    out
}

/// Kurz pre položku. Mena knihy má kurz 1 (EUR nemá v `CURRENCYHISTORY_V1`
/// žiadny riadok a jeho súčty sú v expected.json presné — identita je jediné
/// čítanie, ktoré sedí). `None` = kurz neexistuje → hypotéza na dátach
/// nevystopuje nič a volajúca strana to musí hlasne oznámiť.
fn rate_for(
    choice: RateChoice,
    hist: &History,
    base: &BTreeMap<i64, Dec>,
    currency: i64,
    book: i64,
    date: &str,
) -> Option<Dec> {
    if currency == book {
        return Some(Dec { num: 1, pow: 0 });
    }
    let rows = hist.get(&currency)?;
    match choice {
        RateChoice::OnOrBefore => rows
            .iter()
            .rev()
            .find(|(d, _)| d.as_str() <= date)
            .map(|(_, v)| *v),
        RateChoice::LastRow => rows.last().map(|(_, v)| *v),
        RateChoice::FirstRow => rows.first().map(|(_, v)| *v),
        RateChoice::BaseConv => Some(*base.get(&currency)?),
        RateChoice::NearestAbsolute => {
            let d0 = days_from_civil(date);
            rows.iter()
                .min_by_key(|(d, _)| (days_from_civil(d) - d0).abs())
                .map(|(_, v)| *v)
        }
        RateChoice::NoConversion => Some(Dec { num: 1, pow: 0 }),
    }
}

/// Súčet kategórií po rokoch pod hypotézou (`choice` × `shape`). `None`
/// znamená, že hypotéza na týchto dátoch nemá kurz — nie že by súčet bol 0.
fn totals_with(conn: &Connection, choice: RateChoice, shape: Shape) -> Option<TotalsMap> {
    let (book, book_scale) = book_currency(conn);
    let book_pow = scale_pow(book_scale);
    let hist = fx_history(conn);
    let base = base_conv_rates(conn);
    let items = categorised_items(conn);
    let mut groups: BTreeMap<(String, i64), Vec<&CatItem>> = BTreeMap::new();
    for it in &items {
        groups
            .entry((it.category.clone(), it.year))
            .or_default()
            .push(it);
    }
    let mut out: TotalsMap = BTreeMap::new();
    for (key, its) in groups {
        let total: i64 = match shape {
            Shape::ConvertEachSumThenRound => {
                let mut rates = Vec::with_capacity(its.len());
                let mut pow = 0u32;
                for it in &its {
                    let r = rate_for(choice, &hist, &base, it.currency, book, &it.date)?;
                    pow = pow.max(it.amount.pow + r.pow);
                    rates.push(r);
                }
                let mut num: i128 = 0;
                for (it, r) in its.iter().zip(rates) {
                    num += it.amount.num
                        * r.num
                        * pow10(book_pow)
                        * pow10(pow - it.amount.pow - r.pow);
                }
                round_half_away(num, pow)
            }
            Shape::RoundEachThenSum => {
                let mut sum: i64 = 0;
                for it in &its {
                    let r = rate_for(choice, &hist, &base, it.currency, book, &it.date)?;
                    let pow = it.amount.pow + r.pow;
                    sum += round_half_away(it.amount.num * r.num * pow10(book_pow), pow);
                }
                sum
            }
            Shape::SumPerCurrencyThenConvertOnce => {
                let mut per: BTreeMap<i64, (Dec, String)> = BTreeMap::new();
                for it in &its {
                    let e = per
                        .entry(it.currency)
                        .or_insert((Dec { num: 0, pow: 0 }, String::new()));
                    let p = e.0.pow.max(it.amount.pow);
                    e.0 = Dec {
                        num: dec_at(e.0, p) + dec_at(it.amount, p),
                        pow: p,
                    };
                    if it.date > e.1 {
                        e.1 = it.date.clone();
                    }
                }
                let mut pow = book_pow;
                let mut parts: Vec<(Dec, Dec)> = Vec::new();
                for (cid, (amt, last_date)) in &per {
                    let r = rate_for(choice, &hist, &base, *cid, book, last_date)?;
                    pow = pow.max(amt.pow + r.pow);
                    parts.push((*amt, r));
                }
                let mut num: i128 = 0;
                for (amt, r) in parts {
                    num += amt.num * r.num * pow10(book_pow) * pow10(pow - amt.pow - r.pow);
                }
                round_half_away(num, pow)
            }
        };
        out.insert(key, total);
    }
    Some(out)
}

/// `category_totals_by_year` z `expected.json` ako `TotalsMap` — peniaze sú
/// integer minor units (i64), nikdy float (D-35).
fn expected_category_totals(e: &Value) -> TotalsMap {
    let rows = e["category_totals_by_year"]
        .as_array()
        .expect("'category_totals_by_year' musí byť pole");
    let mut out: TotalsMap = BTreeMap::new();
    for row in rows {
        let cat = row["category"].as_str().expect("category_totals[].category");
        let year = row["year"].as_i64().expect("category_totals[].year");
        let want = row["total_minor"]
            .as_i64()
            .unwrap_or_else(|| panic!("total_minor musí byť integer: {row}"));
        let prev = out.insert((cat.to_string(), year), want);
        assert!(prev.is_none(), "expected.json má duplicitný riadok {cat}/{year}");
    }
    out
}

/// Hypotézy, ktoré **dáta `full_v19.mmb` vyvracajú**: musia dať iný výsledok
/// než namerané pravidlo, inak by asercia vyššie bola prázdna pravda.
const REFUTED_ON_FULL_V19: [(&str, RateChoice, Shape); 4] = [
    ("H3 posledný riadok histórie vôbec", RateChoice::LastRow, Shape::ConvertEachSumThenRound),
    ("H4 žiadny prevod (surové sumy)", RateChoice::NoConversion, Shape::ConvertEachSumThenRound),
    ("H6 BASECONVRATE", RateChoice::BaseConv, Shape::ConvertEachSumThenRound),
    ("H7 prvý riadok histórie", RateChoice::FirstRow, Shape::ConvertEachSumThenRound),
];

/// **KROK C — viazanie.** 11 riadkov `category_totals_by_year` z
/// `full_v19.expected.json` (odčítaných z MMEX reportu Categories Summary)
/// == súčet vypočítaný zo `.mmb` nameraným pravidlom. `assert_eq!` na celej
/// množine: chýbajúci aj nadbytočný riadok padá, `>=` sa tu nepoužíva.
#[test]
fn full_v19_category_totals_are_bound_to_the_measured_fx_rule() {
    let dir = fixtures_dir();
    let e = read_json(&dir.join("full_v19.expected.json"));
    let conn = Connection::open_with_flags(dir.join("full_v19.mmb"), OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("full_v19.mmb sa musí dať otvoriť len na čítanie");

    let want = expected_category_totals(&e);
    assert_eq!(
        want.len(),
        11,
        "full_v19: expected.json má 11 riadkov category_totals_by_year — zmena sa viaže menovite"
    );

    let got = totals_with(&conn, RateChoice::OnOrBefore, Shape::ConvertEachSumThenRound)
        .expect("full_v19: každá cudzomenová položka má historický kurz on-or-before");
    assert_eq!(
        want, got,
        "full_v19: category_totals_by_year (expected.json ← MMEX Categories Summary) vs \
         pravidlo namerané WI 373: kurz = posledný riadok CURRENCYHISTORY_V1 s CURRDATE <= \
         dátum transakcie, prevod po jednotlivých položkách, jedno zaokrúhlenie na konci"
    );

    // Aby nikto nečítal zelenú ako dôkaz o všetkom: koľko cudzomenových
    // položiek sa prevodom vôbec ide a koľko meny má históriu.
    let (book, _) = book_currency(&conn);
    let foreign = categorised_items(&conn)
        .into_iter()
        .filter(|i| i.currency != book)
        .count();
    assert_eq!(
        foreign, 3,
        "full_v19: práve 3 cudzomenové položky idú cez prevod \
         (Travel USD, Dining out CZK, Other Income BTC)"
    );
    assert_eq!(fx_history(&conn).len(), 3, "full_v19: história kurzov pre 3 meny");

    // Hypotézy, ktoré fixtúra vyvracia, MUSIA dať iný výsledok.
    for (label, choice, shape) in REFUTED_ON_FULL_V19 {
        let alt = totals_with(&conn, choice, shape);
        let differs = alt.is_none_or(|m| m != want);
        assert!(
            differs,
            "full_v19: hypotéza {label} dáva rovnaký výsledok ako namerané pravidlo — \
             fixtúra ju nevyvracia a viazanie by bolo prázdne"
        );
    }
}

/// **Meranie, nie tvrdenie:** tieto tri dvojice hypotéz `full_v19.mmb`
/// rozlíšiť nedokáže — dávajú totžnú mapu. Test je výstražná páka: ak niekto
/// pridá do fixtúr cudzomenových položiek a toto praskne, znamená to, že
/// fixtúra už pravidlo rozlišuje a sonda nižšie je zbytočná.
#[test]
fn full_v19_cannot_separate_rate_choice_from_nearest_nor_conversion_order() {
    let dir = fixtures_dir();
    let conn = Connection::open_with_flags(dir.join("full_v19.mmb"), OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("full_v19.mmb sa musí dať otvoriť len na čítanie");
    let bound = totals_with(&conn, RateChoice::OnOrBefore, Shape::ConvertEachSumThenRound)
        .expect("full_v19: kurz on-or-before existuje pre každú položku");

    let nearest = totals_with(&conn, RateChoice::NearestAbsolute, Shape::ConvertEachSumThenRound)
        .expect("full_v19: najbližší riadok existuje pre každú položku");
    assert_eq!(
        bound, nearest,
        "full_v19: „najbližší pred dátumom“ a „najbližší vôbec“ tu vyberajú ten istý riadok — \
         fixtúra tieto dve hypotézy NEROZLÍŠI (sonda fx_probe_* áno)"
    );

    let sum_first = totals_with(&conn, RateChoice::OnOrBefore, Shape::SumPerCurrencyThenConvertOnce)
        .expect("full_v19: kurz on-or-before existuje pre každú menu");
    assert_eq!(
        bound, sum_first,
        "full_v19: každá kategória má najviac jednu položku v cudzej mene, takže \
         „prevádzať každú položku“ a „sčítať v cudzej mene a prevádzať raz“ sú tu totžné — \
         fixtúra tieto dve hypotézy NEROZLÍŠI (sonda fx_probe_* áno)"
    );

    let round_each = totals_with(&conn, RateChoice::OnOrBefore, Shape::RoundEachThenSum)
        .expect("full_v19: kurz on-or-before existuje pre každú položku");
    assert_eq!(
        bound, round_each,
        "full_v19: každá prevedená suma je presná na 2 desatinné miesta, takže poradie \
         zaokrúhlenia nie je vidieť — fixtúra tieto dve hypotézy NEROZLÍŠI (sonda fx_probe_* áno)"
    );
}

// --- KROK B: sonda, ktorá rozlíši to, čo full_v19 nedokáže -----------------

/// Mena a účty sondy. `BASECONVRATE` je **zámerne iná ako ktorýkoľvek
/// historický kurz**, aby hypotéza H6 nesplývala s H3.
const PROBE_EUR: i64 = 2;
const PROBE_USD: i64 = 1;
const PROBE_CZK: i64 = 44;
/// Kurz USD, ktorý sonda pinuje: 2025-06-30 = 0.80.
const PROBE_USD_RATE: &str = "0.80";
const PROBE_USD_DATE: &str = "2025-06-30";
const PROBE_CZK_RATE: &str = "0.0480";

/// Postaví **sondu** — MMEX-shaped SQLite, ktorú vytvoril test cez rusqlite.
/// Názvy tabuliek a stĺpcov sú presne tie, ktoré nesie `full_v19.mmb`
/// (overené `PRAGMA table_info`), ale **nie je to MMEX-om vygenerovaný súbor**
/// a jeho čísla **neodčítavame z MMEX**: sú to čísla, ktoré dáva pravidlo
/// namerané v kroku A. Scaffholdingový vzor preberá `mmex_mapping.rs`.
///
/// Dáta (všetky `Withdrawal`, teda v súčte záporné; suma v `.mmb` je kladná):
///   účet `UCET USD` (mena USD), kategória `Fx:Kava`:
///     10,00 USD k 2025-02-01   → kurz on-or-before 0,90 → −9,00 EUR
///      5,00 USD k 2025-05-20   → kurz on-or-before 0,90 → −4,50 EUR
///                               (k 2025-06-30 je o 41 dní bližšie než k 2025-01-01,
///                                takže H5 „najbližší vôbec“ by vzal 0,80 → −4,00)
///     20,00 USD k 2025-08-01   → kurz on-or-before 0,80 → −16,00 EUR
///   účet `UCET CZK` (mena CZK), kategória `Fx:Pivo`:
///      0,15 CZK k 2025-07-01 / 2025-09-02 / 2025-11-03 → kurz 0,048
///                               → každá −0,0072 EUR (zaokrúhlenie −0,72 minor)
fn probe_db(usd_rate: &str, usd_date: &str, czk_rate: &str) -> Connection {
    let conn = Connection::open_in_memory().expect("sonda v pamäti");
    conn.execute_batch(
        "CREATE TABLE INFOTABLE_V1 (INFOID INTEGER PRIMARY KEY, INFONAME TEXT, INFOVALUE TEXT);
         CREATE TABLE CURRENCYFORMATS_V1 (CURRENCYID INTEGER PRIMARY KEY, CURRENCYNAME TEXT,
             PFX_SYMBOL TEXT, SFX_SYMBOL TEXT, DECIMAL_POINT TEXT, GROUP_SEPARATOR TEXT,
             UNIT_NAME TEXT, CENT_NAME TEXT, SCALE INTEGER, BASECONVRATE NUMERIC,
             CURRENCY_SYMBOL TEXT, CURRENCY_TYPE TEXT);
         CREATE TABLE CURRENCYHISTORY_V1 (CURRHISTID INTEGER PRIMARY KEY, CURRENCYID INTEGER,
             CURRDATE TEXT, CURRVALUE NUMERIC, CURRUPDTYPE INTEGER);
         CREATE TABLE ACCOUNTLIST_V1 (ACCOUNTID INTEGER PRIMARY KEY, ACCOUNTNAME TEXT,
             ACCOUNTTYPE TEXT, ACCOUNTNUM TEXT, STATUS TEXT, NOTES TEXT, HELDAT TEXT,
             WEBSITE TEXT, CONTACTINFO TEXT, ACCESSINFO TEXT, INITIALBAL NUMERIC,
             INITIALDATE TEXT, FAVORITEACCT TEXT, CURRENCYID INTEGER, STATEMENTLOCKED INTEGER,
             STATEMENTDATE TEXT, MINIMUMBALANCE NUMERIC, CREDITLIMIT NUMERIC,
             INTERESTRATE NUMERIC, PAYMENTDUEDATE TEXT, MINIMUMPAYMENT NUMERIC);
         CREATE TABLE CHECKINGACCOUNT_V1 (TRANSID INTEGER PRIMARY KEY, ACCOUNTID INTEGER,
             TOACCOUNTID INTEGER, PAYEEID INTEGER, TRANSCODE TEXT, TRANSAMOUNT NUMERIC,
             STATUS TEXT, TRANSACTIONNUMBER TEXT, NOTES TEXT, CATEGID INTEGER, TRANSDATE TEXT,
             LASTUPDATEDTIME TEXT, DELETEDTIME TEXT, FOLLOWUPID INTEGER, TOTRANSAMOUNT NUMERIC,
             COLOR INTEGER);
         CREATE TABLE SPLITTRANSACTIONS_V1 (SPLITTRANSID INTEGER PRIMARY KEY, TRANSID INTEGER,
             CATEGID INTEGER, SPLITTRANSAMOUNT NUMERIC, NOTES TEXT);
         CREATE TABLE CATEGORY_V1 (CATEGID INTEGER PRIMARY KEY, CATEGNAME TEXT, ACTIVE INTEGER,
             PARENTID INTEGER);",
    )
    .expect("schéma sondy (rovnaké stĺpce ako full_v19.mmb)");

    conn.execute(
        "INSERT INTO INFOTABLE_V1 (INFONAME, INFOVALUE) VALUES ('BASECURRENCYID', '2')",
        [],
    )
    .expect("BASECURRENCYID");
    for (id, sym, base) in [
        (PROBE_EUR, "EUR", "1"),
        (PROBE_USD, "USD", "0.55"),
        (PROBE_CZK, "CZK", "0.01"),
    ] {
        conn.execute(
            "INSERT INTO CURRENCYFORMATS_V1 (CURRENCYID, CURRENCYNAME, SCALE, BASECONVRATE, \
             CURRENCY_SYMBOL, CURRENCY_TYPE) VALUES (?1, ?2, 100, ?3, ?4, 'Fiat')",
            rusqlite::params![id, sym, base, sym],
        )
        .expect("mena sondy");
    }
    let rates = [
        (PROBE_USD, "2025-01-01", "0.90"),
        (PROBE_USD, usd_date, usd_rate),
        (PROBE_CZK, "2025-01-01", "0.0500"),
        (PROBE_CZK, "2025-06-30", czk_rate),
    ];
    for (i, (cid, date, value)) in rates.into_iter().enumerate() {
        conn.execute(
            "INSERT INTO CURRENCYHISTORY_V1 (CURRHISTID, CURRENCYID, CURRDATE, CURRVALUE, \
             CURRUPDTYPE) VALUES (?1, ?2, ?3, ?4, 2)",
            rusqlite::params![1 + i as i64, cid, date, value],
        )
        .expect("historický kurz sondy");
    }
    for (id, name, currency) in [
        (1i64, "UCET EUR", PROBE_EUR),
        (2, "UCET USD", PROBE_USD),
        (3, "UCET CZK", PROBE_CZK),
    ] {
        conn.execute(
            "INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, CURRENCYID) \
             VALUES (?1, ?2, 'Checking', 'Open', ?3)",
            rusqlite::params![id, name, currency],
        )
        .expect("účet sondy");
    }
    for (id, name, parent) in [(100i64, "Fx", -1i64), (101, "Kava", 100), (102, "Pivo", 100)] {
        conn.execute(
            "INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE, PARENTID) VALUES (?1, ?2, 1, ?3)",
            rusqlite::params![id, name, parent],
        )
        .expect("kategória sondy");
    }
    let txs = [
        (2i64, 101i64, "10.00", "2025-02-01"),
        (2, 101, "5.00", "2025-05-20"),
        (2, 101, "20.00", "2025-08-01"),
        (3, 102, "0.15", "2025-07-01"),
        (3, 102, "0.15", "2025-09-02"),
        (3, 102, "0.15", "2025-11-03"),
    ];
    for (i, (account, category, amount, date)) in txs.into_iter().enumerate() {
        conn.execute(
            "INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, \
             TRANSAMOUNT, TOTRANSAMOUNT, STATUS, CATEGID, TRANSDATE) \
             VALUES (?1, ?2, -1, -1, 'Withdrawal', ?3, ?3, '', ?4, ?5)",
            rusqlite::params![1000 + i as i64, account, amount, category, date],
        )
        .expect("transakcia sondy");
    }
    conn
}

/// Čo na sonde dáva **namerané pravidlo** (H1). Aritmetika doslovne:
///   `Fx:Kava`  −(10,00×0,90 + 5,00×0,90 + 20,00×0,80) = −(9,00 + 4,50 + 16,00)
///            = −29,50 EUR = **−2950** minor
///   `Fx:Pivo`  −(0,15 + 0,15 + 0,15)×0,048 = −0,45×0,048 = −0,0216 EUR
///            = −2,16 minor → zaokrúhlené raz = **−2** minor
fn probe_pinned_totals() -> TotalsMap {
    let mut m: TotalsMap = BTreeMap::new();
    m.insert(("Fx:Kava".to_string(), 2025), -2950);
    m.insert(("Fx:Pivo".to_string(), 2025), -2);
    m
}

/// Ostatné hypotézy na sonde — každá MUSÍ dať iné číslo než namerané
/// pravidlo. Inak by viazanie v kroku C nič nedokazovalo.
const PROBE_ALTERNATIVES: [(&str, RateChoice, Shape); 7] = [
    ("H1r zaokrúhli každú položku a potom sčíta", RateChoice::OnOrBefore, Shape::RoundEachThenSum),
    ("H2 sčíta v cudzej mene a prevádza raz", RateChoice::OnOrBefore, Shape::SumPerCurrencyThenConvertOnce),
    ("H3 posledný riadok histórie vôbec", RateChoice::LastRow, Shape::ConvertEachSumThenRound),
    ("H4 žiadny prevod (surové sumy)", RateChoice::NoConversion, Shape::ConvertEachSumThenRound),
    ("H5 najbližší historický riadok vôbec", RateChoice::NearestAbsolute, Shape::ConvertEachSumThenRound),
    ("H6 BASECONVRATE", RateChoice::BaseConv, Shape::ConvertEachSumThenRound),
    ("H7 prvý riadok histórie", RateChoice::FirstRow, Shape::ConvertEachSumThenRound),
];

/// **KROK B — sonda rozlíši to, čo full_v19 nedokáže.** Namerané pravidlo dáva
/// pinované číslo a každá z hypotéz, ktoré `full_v19.mmb` zlučuje, dáva číslo
/// iné. Tým je viazanie v kroku C nenulové: nie je to totžnosť, ktorú by
/// spĺňalo hocaké pravidlo.
#[test]
fn fx_probe_case_separates_every_hypothesis_full_v19_conflates() {
    let conn = probe_db(PROBE_USD_RATE, PROBE_USD_DATE, PROBE_CZK_RATE);
    let pinned = probe_pinned_totals();

    let got = totals_with(&conn, RateChoice::OnOrBefore, Shape::ConvertEachSumThenRound)
        .expect("sonda: každá položka má kurz on-or-before");
    assert_eq!(
        pinned, got,
        "sonda: namerané pravidlo musí dať −2950 (Fx:Kava) a −2 (Fx:Pivo)"
    );

    for (label, choice, shape) in PROBE_ALTERNATIVES {
        let alt = totals_with(&conn, choice, shape);
        let differs = alt.is_none_or(|m| m != pinned);
        assert!(
            differs,
            "sonda: hypotéza {label} dáva to isté čo namerané pravidlo — sonda \
             ju nerazlíši a viazanie je prázdne"
        );
    }

    // Konkrétne čísla, aby sa dal výsledok prečítať, nie len „líši sa“:
    let round_each = totals_with(&conn, RateChoice::OnOrBefore, Shape::RoundEachThenSum)
        .expect("H1r");
    assert_eq!(round_each[&("Fx:Pivo".to_string(), 2025)], -3,
        "H1r: 3 × zaokrúhlenie(−0,72 minor) = 3 × (−1) = −3, kým H1 má −2");
    let sum_first = totals_with(&conn, RateChoice::OnOrBefore, Shape::SumPerCurrencyThenConvertOnce)
        .expect("H2");
    assert_eq!(sum_first[&("Fx:Kava".to_string(), 2025)], -2800,
        "H2: −(10+5+20) × 0,80 = −28,00 EUR = −2800, kým H1 má −2950");
    let nearest = totals_with(&conn, RateChoice::NearestAbsolute, Shape::ConvertEachSumThenRound)
        .expect("H5");
    assert_eq!(nearest[&("Fx:Kava".to_string(), 2025)], -2900,
        "H5: 2025-05-20 je bližšie k 2025-06-30 (0,80) než k 2025-01-01 (0,90), \
         teda −9,00 − 4,00 − 16,00 = −29,00 = −2900, kým H1 má −2950");
    let base = totals_with(&conn, RateChoice::BaseConv, Shape::ConvertEachSumThenRound).expect("H6");
    assert_eq!(base[&("Fx:Kava".to_string(), 2025)], -1925,
        "H6: −35 × 0,55 = −19,25 EUR = −1925");
    let first = totals_with(&conn, RateChoice::FirstRow, Shape::ConvertEachSumThenRound).expect("H7");
    assert_eq!(first[&("Fx:Kava".to_string(), 2025)], -3150,
        "H7: −35 × 0,90 = −31,50 EUR = −3150");
    let last = totals_with(&conn, RateChoice::LastRow, Shape::ConvertEachSumThenRound).expect("H3");
    assert_eq!(last[&("Fx:Kava".to_string(), 2025)], -2800,
        "H3: −35 × 0,80 = −2800");
    let raw = totals_with(&conn, RateChoice::NoConversion, Shape::ConvertEachSumThenRound).expect("H4");
    assert_eq!(raw[&("Fx:Kava".to_string(), 2025)], -3500,
        "H4: surových −35,00 → −3500 minor meny knihy");
}

/// **KROK D — negatívna kontrola (trvalá stráž).** Posun `CURRVALUE` o 1
/// (0,80 → 0,81) aj posun dátumu kurzu cez transakciu (2025-06-30 →
/// 2025-05-01) MUSIA meniť viazané číslo. Keby sa nemenili, viazanie
/// nedokazuje nič o voľbe kurzu.
#[test]
fn fx_probe_negative_control_shift_of_one_rate_breaks_the_binding() {
    let pinned = probe_pinned_totals();

    // (a) CURRVALUE 0,80 → 0,81: −(9,00 + 4,50 + 20,00×0,81) = −29,70 EUR
    let shifted = probe_db("0.81", PROBE_USD_DATE, PROBE_CZK_RATE);
    let got = totals_with(&shifted, RateChoice::OnOrBefore, Shape::ConvertEachSumThenRound)
        .expect("sonda so posunutým kurzom");
    assert_ne!(pinned, got, "posun kurzu o 1 MUSÍ zmeniť viazaný súčet");
    assert_eq!(got[&("Fx:Kava".to_string(), 2025)], -2970,
        "posun 0,80 → 0,81: −(9,00 + 4,50 + 16,20) = −29,70 EUR = −2970");
    assert_eq!(got[&("Fx:Pivo".to_string(), 2025)], -2,
        "kategória bez USD sa posunom USD kurzu zmeniť nesmie");

    // (b) dátum kurzu 2025-06-30 → 2025-05-01: kurz 0,80 platí už aj pre
    //     2025-05-20, teda −(9,00 + 4,00 + 16,00) = −29,00 EUR
    let moved = probe_db(PROBE_USD_RATE, "2025-05-01", PROBE_CZK_RATE);
    let got = totals_with(&moved, RateChoice::OnOrBefore, Shape::ConvertEachSumThenRound)
        .expect("sonda s posunutým dátumom kurzu");
    assert_ne!(pinned, got, "posun dátumu kurzu cez transakciu MUSÍ zmeniť viazaný súčet");
    assert_eq!(got[&("Fx:Kava".to_string(), 2025)], -2900,
        "posun dátumu 2025-06-30 → 2025-05-01: −(9,00 + 4,00 + 16,00) = −29,00 EUR = −2900");

    // (c) kontrola, že sonda nie je citlivá len na USD: CZK 0,0480 → 0,0481
    //     nemení `Fx:Pivo` (−0,45×0,0481 = −2,1645 minor → −2), a to je
    //     správne — ukazuje to, že rozlišovacia schopnosť sondy je vlastnosť
    //     dát, nie aritmetiky testu.
    let czk = probe_db(PROBE_USD_RATE, PROBE_USD_DATE, "0.0481");
    let got = totals_with(&czk, RateChoice::OnOrBefore, Shape::ConvertEachSumThenRound)
        .expect("sonda s posunutým CZK kurzom");
    assert_eq!(got[&("Fx:Pivo".to_string(), 2025)], -2,
        "CZK 0,0480 → 0,0481: −0,45 × 0,0481 = −2,1645 minor, zaokrúhlené raz = −2");
}

/// D-35: test počítá s celými číslami, nie s f64. Presný parser a
/// zaokrúhlenie half-away-from-zero majú vlastný test, aby sa aritmetika
/// viazania nedala pomýliť s aritmetikou SQLite.
#[test]
fn fx_probe_decimal_arithmetic_is_exact_and_never_float() {
    assert_eq!(dec("0.041"), Dec { num: 41, pow: 3 });
    assert_eq!(dec("90000"), Dec { num: 90_000, pow: 0 });
    assert_eq!(dec("-0.15"), Dec { num: -15, pow: 2 });
    // `Dec` je viazaná na škálu: tá istá **hodnota** iného zápisu má inú
    // štruktúru, rovnosť drží až na spoločnej škále. Zápis ≠ hodnota —
    // keby sme to zamieňali, merali by sme reťazec a nie číslo.
    assert_ne!(dec("0.80"), dec("0.8"), "zápis nie je hodnota");
    assert_eq!(
        dec_at(dec("0.80"), 2),
        dec_at(dec("0.8"), 2),
        "na spoločnej škále 10² sú 0,80 a 0,8 tá istá hodnota"
    );
    assert_eq!(dec_at(Dec { num: 41, pow: 3 }, 5), 4_100);
    // 45,50 × 0,88 = 40,04 EUR presne; 40,04 × 100 = 4004 minor
    let a = dec("45.5");
    let r = dec("0.88");
    let pow = a.pow + r.pow;
    assert_eq!(
        round_half_away(a.num * r.num * pow10(2), pow),
        4004,
        "45,50 USD × 0,88 = 40,04 EUR = 4004 minor"
    );
    // half-away-from-zero na zápornej hodnote: −0,72 minor → −1
    assert_eq!(round_half_away(-7200, 4), -1);
    assert_eq!(round_half_away(-72000, 5), -1);
    // −2,16 minor → −2 (jedno zaokrúhlenie na konci, nie tri)
    assert_eq!(round_half_away(-216, 2), -2);
    assert_eq!(scale_pow(100), 2);
    assert_eq!(scale_pow(100_000_000), 8);
    assert_eq!(scale_pow(1), 0);
    // H5 potrebuje rozdiel dní: 2025-05-20 je 41 dní pred 2025-06-30
    assert_eq!(days_from_civil("2025-06-30") - days_from_civil("2025-05-20"), 41);
    assert_eq!(days_from_civil("2025-05-20") - days_from_civil("2025-01-01"), 139);
}

/// **Reprezentácia kurzu (merané, nie predpoklad):** `CURRVALUE` má v `.mmb`
/// NUMERIC/REAL afinitu, ale SQLite vie vrátiť najkratší desatinný zápis,
/// ktorý sa vráti späť bez straty (`CAST(x AS TEXT)`). Test viaže, že sa
/// história číta ako **presné celé čísla s mocninou desiatky**, nie ako f64 —
/// teda že aritmetika vyššie nemá float nikde. (Produkčná konverzia sa touto
/// kartou nemení; toto je podklad pre rozhodnutie o reprezentácii kurzu.)
#[test]
fn fx_history_rates_read_exactly_without_float() {
    let dir = fixtures_dir();
    let conn = Connection::open_with_flags(dir.join("full_v19.mmb"), OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("full_v19.mmb sa musí dať otvoriť len na čítanie");
    let hist = fx_history(&conn);
    let as_triples = |rows: &[(String, Dec)]| -> Vec<(String, i128, u32)> {
        rows.iter().map(|(d, v)| (d.clone(), v.num, v.pow)).collect()
    };
    assert_eq!(
        as_triples(&hist[&1]),
        vec![
            ("2025-01-01".to_string(), 96, 2),
            ("2025-06-30".to_string(), 88, 2),
            ("2025-12-31".to_string(), 85, 2),
        ],
        "USD: CURRVALUE 0,96 / 0,88 / 0,85 sa číta presne, nie ako binárny float"
    );
    assert_eq!(
        as_triples(&hist[&44]),
        vec![
            ("2025-01-01".to_string(), 397, 4),
            ("2025-06-30".to_string(), 404, 4),
            ("2025-12-31".to_string(), 41, 3),
        ],
        "CZK: 0,0397 / 0,0404 / 0,041 presne (0,041 má kratší zápis, nie inú hodnotu)"
    );
    assert_eq!(
        as_triples(&hist[&153]),
        vec![
            ("2025-01-01".to_string(), 90_000, 0),
            ("2025-12-31".to_string(), 80_000, 0),
        ],
        "BTC: uložené ako INTEGER, čítané ako presné celé číslo"
    );
}
