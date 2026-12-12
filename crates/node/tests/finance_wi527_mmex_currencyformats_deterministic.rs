#![cfg(feature = "module-finance")]
//! **WI 527 — stráž: výstup MMEX náhľadu je deterministický.**
//!
//! Nález z merania pri karte 526 (nástroj `finance_wi526_mmex_output_dump`):
//! `map_records` pre `CURRENCYFORMATS_V1` nie je deterministický — multiset
//! záznamov sa líšil aj main-vs-main (dva behy TÉHOŽ kódu), 304–336 záznamov
//! na fixtúru a byte diff `preview.json` main-vs-main 3468 riadkov, kým
//! `plan.debug` a `header_minor.tsv` boli byte-identické. Príčina: iterácia
//! cez `HashMap` (`read_currencies` vracala `HashMap<i64, Currency>`), ktorej
//! poradie je náhodné per inštancia (RandomState) — a `propose` prideľuje
//! `proposed_target_id` v poradí volaní, takže nestabilné bolo aj poradie
//! záznamov, aj priradené ID.
//!
//! Fix (WI 527) určil poradie iterácie štruktúrou dát: `read_currencies`
//! vracia `BTreeMap` (vzostupne podľa `CURRENCYID`), `scales_by_id` a
//! `split_sums` sú tiež `BTreeMap` a `flat_tree_depths` triedi `cycle_nodes`
//! — všetky tri miesta, kde HashMap/HashSet iterácia unikala do výstupu
//! (`map_records`, poradie `errors`/`warnings`).
//!
//! Čo táto stráž trvá (nie multiset, nie obsah — BYTE-IDENTITU):
//! 1. `preview_mmb` beží DVAKRÁT v tom istom procese na každej z 9 `.mmb`
//!    fixtúr a celkovo serializovaný náhľad oboch behov musí byť rovnaký
//!    reťazec. Dva behy v jednom procese nedeterminizmus chybia aj napriek
//!    tomu, že ide o jeden proces: každá inštancia `HashMap` má iný
//!    RandomState, takže poradie iterácie sa medzi nimi líši (mutačný dôkaz:
//!    vrátiť `HashMap` v `read_currencies` a táto stráž padne).
//! 2. `map_records` pre `CURRENCYFORMATS_V1` sú vo VZOSTUPNOM `source_id`
//!    a `proposed_target_id` je ich pozícia + 1 — kanonické poradie je
//!    explicitné, nie len „dva behy sa zhodli“ (dva rôzne deterministické
//!    poriadky by bod 1 prešli, bod 2 nie).
//!
//! Predloha merania je `finance_wi526_mmex_output_dump` (9 fixtúr, rovnaký
//! spôsob otvorenia); na rozdiel od neho táto stráž nič neprepisuje a je
//! súčasťou testovacej brány (D-81: `.gitlab-ci.yml` sa nemení).

use node::modules::finance_mmex::open_mmb_readonly;
use node::modules::finance_mmex_map::preview_mmb;
use std::path::{Path, PathBuf};

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mmex")
}

#[test]
fn wi527_nahlad_dva_behy_byte_identicke() {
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

        // DVA behy v tom istom procese — RandomState je per inštancia,
        // nedeterministická iterácia by sa tu prejavila medzi behmi.
        let run_a = preview_mmb(&file, "wi527-guard");
        let run_b = preview_mmb(&file, "wi527-guard");

        // (1) byte-identita CELÉHO serializovaného náhľadu — chytí akýkoľvek
        // zvyšný únik poradia (map_records, errors, warnings, stromy), nie len
        // jeden stĺpec.
        let json_a = serde_json::to_string(&run_a).expect("serializácia behu A");
        let json_b = serde_json::to_string(&run_b).expect("serializácia behu B");
        assert_eq!(
            json_a, json_b,
            "fixtúra {name}: náhľad dvoch behov téhož kódu nie je byte-identický \
             (nedeterminizmus sa vrátil — pozri WI 527)"
        );

        // (2) kanonické poradie CURRENCYFORMATS_V1: vzostupný source_id a
        // proposed_target_id = pozícia + 1 (propose prideľuje sekvenciu
        // v poradí iterácie; BTreeMap iteruje vzostupne podľa CURRENCYID).
        let records: Vec<_> = run_a
            .map_records
            .iter()
            .filter(|r| r.source_table == "CURRENCYFORMATS_V1")
            .collect();
        let ids: Vec<i64> = records.iter().map(|r| r.source_id).collect();
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        assert_eq!(
            ids, sorted,
            "fixtúra {name}: map_records CURRENCYFORMATS_V1 nie sú vo vzostupnom \
             source_id: {ids:?}"
        );
        for (i, r) in records.iter().enumerate() {
            assert_eq!(
                r.proposed_target_id,
                (i + 1) as i64,
                "fixtúra {name}: CURRENCYFORMATS_V1 záznam {i} (source_id={}) má \
                 proposed_target_id={}, očakávané {} (kanonické poradie od 1)",
                r.source_id,
                r.proposed_target_id,
                i + 1
            );
        }
    }
}
