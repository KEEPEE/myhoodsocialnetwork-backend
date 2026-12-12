#![cfg(feature = "module-finance")]
//! **WI 229 (F19, D-138):** testy exportu knižných transakcií do QIF textu
//! (doc 1019 §6) — náhľad bez zápisu.
//!
//! **Všetky vstupy sú syntetické `QifExportTx`** (rozhodnutie D-136/D-138:
//! testy podľa špecifikácie, nie na súboroch exportovaných z MMEX; kód MMEX
//! sa nečítal — clean-room D-104). Kľúčová vlastnosť, ktorú tieto testy
//! dokazujú, je **round-trip**: výstup exportu parsujeme **parserom WI 224**
//! (`finance_qif::preview_qif`) a porovnávame záznamy. Export je teda
//! overený tou istou cestou, akou ho bude čítať import.

use node::modules::finance_csv::DateFormat;
use node::modules::finance_csv_export::PeriodBound;
use node::modules::finance_qif::{
    preview_qif, QifError, QifPreview, QifRecord, QifSettings, QifType,
};
use node::modules::finance_qif_export::{
    export_qif, export_qif_period, QifExportError, QifExportSettings, QifExportSplit, QifExportTx,
};

/// Syntetický záznam: dátum, suma so znamienkom, kategória (prázdny reťazec
/// = žiadna kategória, nie `Some("")`); zvyšok default.
fn tx(
    source_id: i64,
    year: i64,
    month: u32,
    day: u32,
    amount_i64: i64,
    category: &str,
) -> QifExportTx {
    QifExportTx {
        source_id,
        year,
        month,
        day,
        amount_i64,
        category_path: (!category.is_empty()).then(|| category.to_string()),
        ..QifExportTx::default()
    }
}

/// Nastavenia parsera WI 224 **zrkadliace** nastavenia exportu. Round-trip
/// sa testuje s rovnakými parametrami — inak by sa porovnávali dve rôzne
/// knihy pravidiel.
fn mirror(export: &QifExportSettings) -> QifSettings {
    QifSettings {
        date_format: export.date_format,
        decimal_sep: export.decimal_sep,
        currency_scale: export.currency_scale,
        ..QifSettings::default()
    }
}

/// Export → parser WI 224. `expect` nie je dekorácia: ak parser export
/// odmietne, round-trip padol a test to musí povedať menom.
fn parse_back(qif: &str, settings: &QifSettings) -> QifPreview {
    preview_qif(qif.as_bytes(), settings).expect("export musí prečítať parser WI 224")
}

/// Porovnanie exportovaného záznamu s tým, čo o ňom tvrdí parser WI 224.
fn assert_record_matches(sent: &QifExportTx, got: &QifRecord) {
    assert_eq!(
        (got.year, got.month, got.day),
        (sent.year, sent.month, sent.day)
    );
    assert_eq!(
        got.amount_i64, sent.amount_i64,
        "suma sa musí vrátiť v minor units"
    );
    assert_eq!(got.payee, sent.payee);
    assert_eq!(got.memo, sent.memo);
    assert_eq!(got.number, sent.number);
    assert_eq!(
        got.category_path.as_deref(),
        sent.category_path.as_deref().filter(|p| !p.is_empty()),
        "kategória XOR prevod musí sedieť"
    );
    assert_eq!(got.transfer_account.as_deref(), sent.transfer_to.as_deref());
    let splits_back: Vec<(&str, i64)> = got
        .splits
        .iter()
        .map(|s| (s.category_path.as_str(), s.amount_i64))
        .collect();
    let splits_sent: Vec<(&str, i64)> = sent
        .splits
        .iter()
        .map(|s| (s.category_path.as_str(), s.amount_i64))
        .collect();
    assert_eq!(splits_back, splits_sent, "rozdelenia v poradí vstupu");
}

/// **Round-trip happy path:** `!Type:Bank`, kódy `D T N P M L`, každý záznam
/// uzatvorený `^` (aj posledný), výstup prečíta parser WI 224 a vráti
/// zhodné záznamy. Text je pripnutý doslovne — formát je zmluva.
#[test]
fn round_trip_happy_path_bank_a_text_je_pripnuty() {
    let mut grocery = tx(1, 2025, 12, 31, -125000, "Jedlo:ranné");
    grocery.payee = "Pekáreň".to_string();
    grocery.memo = "presso".to_string();
    grocery.number = "101".to_string();
    let mut salary = tx(2, 2026, 1, 7, 150000, "Príjem");
    salary.payee = "Zamestnávateľ".to_string();
    let bus = tx(3, 2026, 1, 3, -990, "Doprava");

    // vstup ZÁMERNE nezoradený — export má zoradiť sám
    let input = vec![salary.clone(), bus.clone(), grocery.clone()];
    let report = export_qif(&input, &QifExportSettings::default())
        .expect("default nastavenia musia byť platné");
    assert_eq!(
        report.qif,
        "!Type:Bank\n\
         D12/31/2025\n\
         T-1250.00\n\
         N101\n\
         PPekáreň\n\
         Mpresso\n\
         LJedlo:ranné\n\
         ^\n\
         D01/03/2026\n\
         T-9.90\n\
         LDoprava\n\
         ^\n\
         D01/07/2026\n\
         T1500.00\n\
         PZamestnávateľ\n\
         LPríjem\n\
         ^\n"
    );
    assert_eq!(report.records_written, 3);
    assert_eq!(report.skipped, 0);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);

    let preview = parse_back(&report.qif, &mirror(&QifExportSettings::default()));
    assert_eq!(preview.total_records, 3);
    assert!(preview.errors.is_empty(), "{:?}", preview.errors);
    assert_eq!(preview.records.len(), 3);
    for (sent, got) in [grocery, bus, salary].iter().zip(&preview.records) {
        assert_record_matches(sent, got);
    }
}

/// Každý záznam má koncový `^`, aj ten posledný — parser WI 224 to prijíma
/// (a prijal by aj blok bez neho).
#[test]
fn kazdy_zaznam_ukonceny_streskom_vratane_posledneho() {
    let txs = vec![tx(1, 2026, 1, 1, -100, "A"), tx(2, 2026, 1, 2, -200, "B")];
    let report = export_qif(&txs, &QifExportSettings::default()).expect("platné nastavenia");
    assert!(report.qif.ends_with("^\n"), "posledný blok musí mať `^`");
    let carets = report.qif.lines().filter(|line| *line == "^").count();
    assert_eq!(carets, report.records_written);
    let preview = parse_back(&report.qif, &QifSettings::default());
    assert_eq!(preview.total_records, 2);
    assert!(preview.warnings.is_empty(), "{:?}", preview.warnings);
}

/// **Round-trip split:** `S<kategória>` + riadka so sumou bez kódového
/// písmena (presne to parser WI 224 hľadá), `T` súčet, dva rozdelenia.
#[test]
fn round_trip_split_dve_pary_s_a_suma() {
    let mut split = tx(4, 2026, 2, 1, -12550, "");
    split.payee = "Dovoz".to_string();
    split.splits = vec![
        QifExportSplit {
            category_path: "Jedlo:ranné".to_string(),
            amount_i64: -10000,
        },
        QifExportSplit {
            category_path: "Doprava".to_string(),
            amount_i64: -2550,
        },
    ];

    let report = export_qif(std::slice::from_ref(&split), &QifExportSettings::default())
        .expect("platné nastavenia");
    assert_eq!(
        report.qif,
        "!Type:Bank\n\
         D02/01/2026\n\
         T-125.50\n\
         PDovoz\n\
         SJedlo:ranné\n\
         -100.00\n\
         SDoprava\n\
         -25.50\n\
         ^\n"
    );
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);

    let preview = parse_back(&report.qif, &QifSettings::default());
    assert!(preview.errors.is_empty(), "{:?}", preview.errors);
    assert_record_matches(&split, &preview.records[0]);
    assert_eq!(preview.records[0].splits.len(), 2);
    assert_eq!(
        preview.records[0].category_path, None,
        "split nemá `L` riadok"
    );
}

/// **Round-trip transfer:** `L[Účet]` — hranaté zátvorky sú prevod, nie
/// kategória; parser vráti `transfer_account` a žiadnu kategóriu.
#[test]
fn round_trip_transfer_hranate_zatvorky() {
    let mut transfer = tx(5, 2026, 3, 10, -50000, "");
    transfer.payee = "interni-poznamka".to_string();
    transfer.transfer_to = Some("Meno účtu".to_string());

    let report = export_qif(
        std::slice::from_ref(&transfer),
        &QifExportSettings::default(),
    )
    .expect("platné nastavenia");
    assert!(report.qif.contains("L[Meno účtu]\n"), "{}", report.qif);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);

    let preview = parse_back(&report.qif, &QifSettings::default());
    assert!(preview.errors.is_empty(), "{:?}", preview.errors);
    assert_record_matches(&transfer, &preview.records[0]);
    assert_eq!(
        preview.records[0].transfer_account.as_deref(),
        Some("Meno účtu")
    );
    assert_eq!(preview.records[0].category_path, None);
}

/// **Nulová suma** je platná hodnota (D-135): `T0.00` sa zapíše, vráti sa
/// ako 0 a export k nej pridá varovanie.
#[test]
fn nulova_suma_varovanie_a_round_trip_nula() {
    let zero = tx(6, 2026, 4, 1, 0, "Suhr");
    let report = export_qif(std::slice::from_ref(&zero), &QifExportSettings::default())
        .expect("platné nastavenia");
    assert!(report.qif.contains("T0.00\n"), "{}", report.qif);
    assert_eq!(report.records_written, 1);
    assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
    assert!(
        report.warnings[0].starts_with("qif_export_zero_amount"),
        "{:?}",
        report.warnings
    );

    let preview = parse_back(&report.qif, &QifSettings::default());
    assert_record_matches(&zero, &preview.records[0]);
    assert_eq!(preview.records[0].amount_i64, 0);
    assert_eq!(preview.income_total_i64, 0);
    assert_eq!(preview.expense_total_i64, 0);
}

/// **Záporná suma** sa píše so znamienkom priamo do `T` (QIF nemá stĺpec
/// `Typ` ako CSV rez) a vráti sa presne.
#[test]
fn zaporna_suma_znamienko_priamo_do_t() {
    let outflow = tx(7, 2026, 5, 20, -9999, "Dlhy:úrok");
    let report = export_qif(
        std::slice::from_ref(&outflow),
        &QifExportSettings::default(),
    )
    .expect("platné nastavenia");
    assert!(report.qif.contains("T-99.99\n"), "{}", report.qif);
    let preview = parse_back(&report.qif, &QifSettings::default());
    assert_record_matches(&outflow, &preview.records[0]);
    assert_eq!(preview.expense_total_i64, -9999);
    assert_eq!(preview.income_total_i64, 0);
}

/// **Formát dátumu** je parameter: `Ymd`, `Dmy`, `Mdy` — each round-trips
/// s parserom nastaveným na tú istú masku.
#[test]
fn date_format_ymd_dmy_mdy_round_trip() {
    let cases: [(DateFormat, &str); 3] = [
        (DateFormat::Ymd, "D2026-01-05\n"),
        (DateFormat::Dmy, "D05.01.2026\n"),
        (DateFormat::Mdy, "D01/05/2026\n"),
    ];
    for (fmt, expected_line) in cases {
        let settings = QifExportSettings {
            date_format: fmt,
            ..QifExportSettings::default()
        };
        let report =
            export_qif(&[tx(8, 2026, 1, 5, -1000, "A")], &settings).expect("platné nastavenia");
        assert!(report.qif.contains(expected_line), "{:?}", report.qif);
        let preview = parse_back(&report.qif, &mirror(&settings));
        assert!(preview.errors.is_empty(), "{fmt:?}: {:?}", preview.errors);
        assert_eq!(
            (
                preview.records[0].year,
                preview.records[0].month,
                preview.records[0].day
            ),
            (2026, 1, 5),
            "maska {fmt:?}"
        );
    }
}

/// **Mierka meny** je parameter (D-135): 0 aj 3 desatinné miesta sa vrátia
/// presne; export nikdy nepoužíva tvrdú dvojku.
#[test]
fn mierka_0_a_3_round_trip_s_nastavenim() {
    let scale0 = QifExportSettings {
        currency_scale: 0,
        ..QifExportSettings::default()
    };
    let report0 = export_qif(&[tx(9, 2026, 1, 1, -1250, "A")], &scale0).expect("mierka 0");
    assert!(report0.qif.contains("T-1250\n"), "{}", report0.qif);
    let preview0 = parse_back(&report0.qif, &mirror(&scale0));
    assert_eq!(preview0.records[0].amount_i64, -1250);

    let scale3 = QifExportSettings {
        currency_scale: 3,
        ..QifExportSettings::default()
    };
    let report3 = export_qif(&[tx(10, 2026, 1, 1, -1250500, "A")], &scale3).expect("mierka 3");
    assert!(report3.qif.contains("T-1250.500\n"), "{}", report3.qif);
    let preview3 = parse_back(&report3.qif, &mirror(&scale3));
    assert_eq!(preview3.records[0].amount_i64, -1250500);
}

/// Mierka mimo rozsahu je štrukturálna chyba `qif_export_bad_scale` —
/// export nespadne do tichej konštanty 2 (D-135).
#[test]
fn bad_scale_9_strukturalna_chyba() {
    let settings = QifExportSettings {
        currency_scale: 9,
        ..QifExportSettings::default()
    };
    let error =
        export_qif(&[tx(11, 2026, 1, 1, -100, "A")], &settings).expect_err("mierka 9 musí zlyhať");
    assert_eq!(error, QifExportError::BadScale { value: 9 });
    assert!(error.to_string().starts_with("qif_export_bad_scale"));
}

/// **Split mismatch:** súčet rozdelení ≠ `T`. Export varuje a **zapíše**
/// obe hodnoty (QIF to toleruje); parser WI 224 je prísnejší a pri spätnej
/// ceste záznam odpovie chybou `qif_split_mismatch`. Test dokazuje obe strany.
#[test]
fn split_mismatch_varovanie_exportu_a_chyba_parsera() {
    let mut bad = tx(12, 2026, 2, 2, -10000, "");
    bad.splits = vec![
        QifExportSplit {
            category_path: "A".to_string(),
            amount_i64: -6000,
        },
        QifExportSplit {
            category_path: "B".to_string(),
            amount_i64: -3000,
        },
    ];

    let report = export_qif(&[bad], &QifExportSettings::default()).expect("platné nastavenia");
    assert_eq!(report.records_written, 1, "záznam sa píše aj tak");
    assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
    assert!(
        report.warnings[0].starts_with("qif_export_split_mismatch"),
        "{:?}",
        report.warnings
    );
    assert!(report.warnings[0].contains("-9000"), "detail má obe čísla");
    assert!(report.qif.contains("T-100.00\n"), "{}", report.qif);

    let preview = parse_back(&report.qif, &QifSettings::default());
    assert!(preview.records.is_empty(), "parser záznam odmietol");
    assert_eq!(preview.errors.len(), 1);
    assert_eq!(preview.errors[0].code, "qif_split_mismatch");
    assert_eq!(preview.errors[0].record_no, 1);
}

/// **Transfer + kategória naraz:** prevod vyhráva (parser by na oboch
/// hlásil `qif_category_and_transfer`) a export varuje.
#[test]
fn transfer_a_kategoria_naraz_prevod_vyhrava() {
    let mut both = tx(13, 2026, 3, 1, -7000, "Jedlo");
    both.transfer_to = Some("Učet 2".to_string());

    let report = export_qif(&[both], &QifExportSettings::default()).expect("platné nastavenia");
    assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
    assert!(
        report.warnings[0].starts_with("qif_export_transfer_wins"),
        "{:?}",
        report.warnings
    );
    assert!(report.qif.contains("L[Učet 2]\n"), "{}", report.qif);
    assert!(
        !report.qif.contains("LJedlo"),
        "kategória sa nezapíše: {}",
        report.qif
    );

    let preview = parse_back(&report.qif, &QifSettings::default());
    assert!(preview.errors.is_empty(), "{:?}", preview.errors);
    assert_eq!(
        preview.records[0].transfer_account.as_deref(),
        Some("Učet 2")
    );
    assert_eq!(preview.records[0].category_path, None);
}

/// **Novela v hodnote** je chyba riadku: QIF nemá escaping a hodnota by
/// roztrhla záznam na dva.
#[test]
fn novela_v_payee_chyba_riadku() {
    let mut broken = tx(14, 2026, 1, 1, -100, "A");
    broken.payee = "Pek\náreň".to_string();
    let report = export_qif(&[broken], &QifExportSettings::default()).expect("nastavenia platné");
    assert_eq!(report.records_written, 0);
    assert_eq!(report.qif, "!Type:Bank\n", "záznam sa nezapíše vôbec");
    assert_eq!(report.errors.len(), 1);
    assert_eq!(report.errors[0].code, "qif_export_newline_in_value");
    assert_eq!(report.errors[0].source_id, 14);
    assert!(report.errors[0].detail.contains("payee"));
}

/// **Neplatný dátum** (mesiac 13, 31. 2.) je chyba riadku — export
/// nepoužije vlastnú masku ako ospravedlnenie, dátum overí parserom WI 222.
#[test]
fn neplatny_datum_chyba_riadku() {
    let bad_month = tx(15, 2026, 13, 1, -100, "A");
    let bad_day = tx(16, 2026, 2, 31, -100, "A");
    let report = export_qif(&[bad_month, bad_day], &QifExportSettings::default())
        .expect("nastavenia platné");
    assert_eq!(report.records_written, 0);
    assert_eq!(report.errors.len(), 2);
    assert!(report
        .errors
        .iter()
        .all(|e| e.code == "qif_export_bad_date"));
    assert_eq!(report.skipped, 0, "neplatný dátum nie je skipped");
}

/// **Prázdny vstup:** export napíše len `!Type:Bank\n` (žiadny `^`) a nie je
/// to chyba. Round-trip tu **neexistuje** v zmysle „parser povie Empty“:
/// parser WI 224 vráti úspešný náhľad s 0 záznamami, lebo `!Type:` riadka
/// je neprázdna riadka. `QifError::Empty` je výlučne vstup bez jedinej
/// neprázdnej riadky — prázdny export je doklad o prázdnej knihe.
#[test]
fn prazdny_vstup_len_hlavicka_a_parser_vyhlasi_empty_len_prazdny_vstup() {
    let report =
        export_qif(&[], &QifExportSettings::default()).expect("prázdny vstup nie je chyba");
    assert_eq!(report.qif, "!Type:Bank\n");
    assert_eq!(report.records_written, 0);
    assert_eq!(report.skipped, 0);
    assert!(report.errors.is_empty());
    assert!(report.warnings.is_empty());

    let preview = parse_back(&report.qif, &QifSettings::default());
    assert_eq!(preview.total_records, 0);
    assert!(preview.records.is_empty());
    assert!(preview.errors.is_empty());

    // hranica: `Empty` je výlučne vstup bez jediného obsahu
    let empty =
        preview_qif(b"", &QifSettings::default()).expect_err("prázdny vstup musí byť chyba");
    assert_eq!(empty, QifError::Empty);
}

/// **Determinizmus:** dva behy sú bajtovo zhodné a poradie vstupu nerozhoduje
/// (zoradenie je (rok, mesiac, deň, source_id)).
#[test]
fn determinizmus_bajtova_zhoda_a_poradie_nezhodujuceho_vstupu() {
    let txs = vec![
        tx(3, 2026, 1, 3, -300, "C"),
        tx(1, 2026, 1, 3, -100, "A"),
        tx(2, 2025, 12, 31, -200, "B"),
    ];
    let first = export_qif(&txs, &QifExportSettings::default()).expect("platné");
    let second = export_qif(&txs, &QifExportSettings::default()).expect("platné");
    assert_eq!(first.qif, second.qif, "dva behy musia byť bajtovo zhodné");

    let mut reversed = txs.clone();
    reversed.reverse();
    let third = export_qif(&reversed, &QifExportSettings::default()).expect("platné");
    assert_eq!(first.qif, third.qif, "zoradenie je deterministické");

    // poradie: 2025-12-31 prv, potom 2026-01-03 podľa source_id (1 pred 3)
    assert_eq!(
        first.qif,
        "!Type:Bank\n\
         D12/31/2025\n\
         T-2.00\n\
         LB\n\
         ^\n\
         D01/03/2026\n\
         T-1.00\n\
         LA\n\
         ^\n\
         D01/03/2026\n\
         T-3.00\n\
         LC\n\
         ^\n"
    );
}

/// **Typ súboru** je parameter uzavretej trojice: `!Type:Cash` a
/// `!Type:CCard` round-tripujú s parserom, ktorý typ pozná.
#[test]
fn typ_cash_a_ccard_round_trip() {
    for qif_type in [QifType::Cash, QifType::CCard] {
        let settings = QifExportSettings {
            qif_type,
            ..QifExportSettings::default()
        };
        let report = export_qif(&[tx(17, 2026, 1, 1, -100, "A")], &settings).expect("platné");
        assert!(
            report
                .qif
                .starts_with(&format!("!Type:{}\n", qif_type.as_str())),
            "{}",
            report.qif
        );
        let preview = parse_back(&report.qif, &mirror(&settings));
        assert_eq!(preview.qif_type, qif_type);
        assert_eq!(preview.records.len(), 1);
    }
}

/// **Obdobie od–do** (`export_qif_period`): hranice inclusive, mimo okna je
/// `skipped` (nie chyba), `from > to` je `qif_export_bad_period`. Neplatný
/// dátum sa validuje pred filtrom, takže neskončí ticho v `skipped`.
#[test]
fn export_qif_period_inclusive_skipped_a_bad_period() {
    let txs = vec![
        tx(18, 2026, 1, 31, -100, "A"),
        tx(19, 2026, 6, 15, -200, "B"),
        tx(20, 2026, 12, 1, -300, "C"),
        tx(21, 2026, 13, 1, -400, "D"),
    ];
    let from: PeriodBound = (2026, 2, 1);
    let to: PeriodBound = (2026, 6, 15);
    let report =
        export_qif_period(&txs, from, to, &QifExportSettings::default()).expect("platné obdobie");
    assert_eq!(report.records_written, 1);
    assert_eq!(report.skipped, 2, "janúr a december mimo okna");
    assert_eq!(report.errors.len(), 1, "mesiac 13 je chyba, nie skipped");
    assert_eq!(report.errors[0].code, "qif_export_bad_date");
    assert!(report.qif.contains("D06/15/2026"), "{}", report.qif);

    let error = export_qif_period(&txs, to, from, &QifExportSettings::default())
        .expect_err("od > to musí zlyhať");
    assert_eq!(error, QifExportError::BadPeriod);
    assert!(error.to_string().starts_with("qif_export_bad_period"));
}

/// Suma, ktorú by už parser WI 224 neprečítal (`i64::MIN` má magnitúdu mimo
/// i64), je chyba riadku `qif_export_amount_overflow` — nie tichá truncácia.
#[test]
fn suma_ktorou_parser_neprecita_amount_overflow() {
    let extreme = tx(22, 2026, 1, 1, i64::MIN, "A");
    let report = export_qif(&[extreme], &QifExportSettings::default()).expect("nastavenia platné");
    assert_eq!(report.records_written, 0);
    assert_eq!(report.errors.len(), 1);
    assert_eq!(report.errors[0].code, "qif_export_amount_overflow");

    // veľká, ale stále čitateľná suma sa zapíše
    let big = tx(23, 2026, 1, 1, i64::MAX / 100, "A");
    let ok = export_qif(&[big], &QifExportSettings::default()).expect("nastavenia platné");
    assert_eq!(ok.records_written, 1);
    let preview = parse_back(&ok.qif, &QifSettings::default());
    assert_eq!(preview.records[0].amount_i64, i64::MAX / 100);
}

/// Kategória, ktorú QIF nevie vyjadriť, je varovanie
/// `qif_export_category_unrepresentable`: prázdna sa vôbec nezapíše,
/// hranatá sa zapíše a povieme, že z nej parser urobí prevod.
#[test]
fn kategoria_prazdna_a_hranata_varovanie() {
    let mut empty_cat = tx(24, 2026, 1, 1, -100, "");
    empty_cat.category_path = Some(String::new());
    let report = export_qif(&[empty_cat], &QifExportSettings::default()).expect("platné");
    assert_eq!(report.records_written, 1);
    assert!(
        !report.qif.contains("\nL\n"),
        "prázdna kategória riadok `L` nemá: {}",
        report.qif
    );
    assert!(report
        .warnings
        .iter()
        .any(|w| w.starts_with("qif_export_category_unrepresentable")));

    let bracket = tx(25, 2026, 1, 2, -100, "[Divna]");
    let report = export_qif(&[bracket], &QifExportSettings::default()).expect("platné");
    assert!(report.qif.contains("L[Divna]\n"), "{}", report.qif);
    assert!(report
        .warnings
        .iter()
        .any(|w| w.starts_with("qif_export_category_unrepresentable")));
    let preview = parse_back(&report.qif, &QifSettings::default());
    assert_eq!(
        preview.records[0].transfer_account.as_deref(),
        Some("Divna")
    );
}

/// Vodiace / koncové biele znaky parser WI 224 orezáva — export ich
/// **nezmení**, len varuje, že round-trip nevráti presne to isté.
#[test]
fn biely_znak_v_hodnote_varovanie_a_parser_oreze() {
    let mut padded = tx(26, 2026, 1, 1, -100, "A");
    padded.payee = "  Pekáreň  ".to_string();
    let report = export_qif(&[padded], &QifExportSettings::default()).expect("platné");
    assert_eq!(report.records_written, 1);
    assert!(report
        .warnings
        .iter()
        .any(|w| w.starts_with("qif_export_value_whitespace")));
    assert!(
        report.qif.contains("P  Pekáreň  \n"),
        "hodnotu nemeníme: {}",
        report.qif
    );

    let preview = parse_back(&report.qif, &QifSettings::default());
    assert_eq!(preview.records[0].payee, "Pekáreň");
}

/// Prázdne voliteľné polia sa **nepíšu** vôbec — žiadny `P`, `M`, `N`
/// s prázdnu hodnotu.
#[test]
fn prazdne_volitelne_pola_riadok_nevytvoria() {
    let report = export_qif(
        &[tx(27, 2026, 1, 1, -100, "A")],
        &QifExportSettings::default(),
    )
    .expect("platné");
    assert_eq!(report.qif, "!Type:Bank\nD01/01/2026\nT-1.00\nLA\n^\n");
    let preview = parse_back(&report.qif, &QifSettings::default());
    assert!(preview.warnings.is_empty(), "{:?}", preview.warnings);
    assert_eq!(preview.records[0].payee, "");
    assert_eq!(preview.records[0].memo, "");
    assert_eq!(preview.records[0].number, "");
}
