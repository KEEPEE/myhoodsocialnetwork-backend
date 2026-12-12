#![cfg(feature = "module-finance")]
//! **WI 526 — akceptačné kritérium KROK 3 ako merací nástroj:** priamy
//! before/after diff **výstupu** náhľadu a plánu na všetkých 9 tracknutých
//! `.mmb`, nie nepriamy dôkaz.
//!
//! Karta tvrdí, že zjednotenie čítania ID je na existujúcich dátach no-op
//! (ID stĺpec je v 9 fixtúrach na `cid = 0` a je PK). Toto je ten diff
//! doslovne: vypíše pre každú fixtúru
//! * `preview_mmb` ako JSON (`.preview.json`),
//! * `build_plan` ako `Debug` (`.plan.debug`) — vrátane menovitej chyby,
//!   ak plán končí chybou (3 fixtúry: `account_type_shares_unsupported`),
//! * kľúče `plan.header_minor` (`.header_minor.tsv`).
//!
//! **Prečo test bez `WI526_DUMP_DIR` nič nerobí:** nejde o stráž, ale o
//! nástroj. Recenzent ho spustí dvakrát — na `origin/main` a na vetve —
//! a diffne výstupy:
//!
//! ```text
//! WI526_DUMP_DIR=/tmp/dump-before cargo test -p node --locked --test finance_wi526_mmex_output_dump
//! WI526_DUMP_DIR=/tmp/dump-after  cargo test -p node --locked --test finance_wi526_mmex_output_dump
//! diff -r /tmp/dump-before /tmp/dump-after
//! ```
//!
//! ⚠ **Byte-diff nie je rozhodujúci, pretože výstup náhľadu nie je na
//! `main` deterministický:** `read_currencies` vracia `HashMap`, takže
//! dvojice `(source_id, proposed_target_id)` v `map_records` pre
//! `CURRENCYFORMATS_V1` sa medzi dvoma behmi **tého istého kódu** prehadzujú
//! (merané: dva behy bez zmeny = 4623 diff-riadkov, zmena karty = 4635).
//! Rozhodujúce je porovnanie, ktoré nad tým prehadzovaním invariantné je —
//! multiset `(source_table, source_id, target_table)`, multiset
//! `(target_table, proposed_target_id)`, poradie tabuliek v `map_records`,
//! všetky ostatné polia a celý `build_plan`. Tie sú pred a po zmene
//! identické.

use node::modules::finance::mmex_import::build_plan;
use node::modules::finance_mmex::open_mmb_readonly;
use node::modules::finance_mmex_map::preview_mmb;
use std::path::{Path, PathBuf};

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mmex")
}

#[test]
fn wi526_dump_preview_and_plan() {
    let dir = match std::env::var("WI526_DUMP_DIR") {
        Ok(d) => d,
        Err(_) => {
            println!("wi526 dump tool: WI526_DUMP_DIR nenastavený — nič sa nevypisuje (nástroj, nie stráž).");
            return;
        }
    };
    std::fs::create_dir_all(&dir).expect("adresár dumpu");
    let mut names: Vec<String> = std::fs::read_dir(fixtures_dir())
        .expect("adresár fixtúr")
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            (p.extension().and_then(|s| s.to_str()) == Some("mmb"))
                .then(|| p.file_name().unwrap().to_string_lossy().to_string())
        })
        .collect();
    names.sort();
    assert_eq!(names.len(), 9, "očakávame 9 `.mmb`, namerané: {names:?}");

    for name in &names {
        let path = fixtures_dir().join(name);
        let file = open_mmb_readonly(&path, 64 * 1024 * 1024)
            .unwrap_or_else(|e| panic!("fixtúra {name} sa neotvorila: {e}"));

        let preview = preview_mmb(&file, "wi526-dump");
        let json = serde_json::to_string_pretty(&preview).expect("serializácia náhľadu");
        std::fs::write(Path::new(&dir).join(format!("{name}.preview.json")), &json)
            .expect("zápis preview dumpu");

        let plan = build_plan(&file, "book-dump", "wi526-dump", "EUR");
        let plan_text = match &plan {
            Ok(p) => format!("{p:#?}"),
            Err(e) => format!("ERR {} :: {}", e.code, e.detail),
        };
        std::fs::write(
            Path::new(&dir).join(format!("{name}.plan.debug")),
            &plan_text,
        )
        .expect("zápis plan dumpu");

        let keys: String = match &plan {
            Ok(p) => p
                .header_minor
                .iter()
                .map(|(k, (minor, iso, scale))| format!("{k}\t{minor}\t{iso}\t{scale}\n"))
                .collect(),
            Err(_) => String::new(),
        };
        std::fs::write(
            Path::new(&dir).join(format!("{name}.header_minor.tsv")),
            &keys,
        )
        .expect("zápis header_minor dumpu");

        println!(
            "dump {name}: preview_bytes={} plan_ok={} header_minor_rows={}",
            json.len(),
            plan.is_ok(),
            keys.lines().count()
        );
    }
}
