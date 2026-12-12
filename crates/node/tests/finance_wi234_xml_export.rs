#![cfg(feature = "module-finance")]
//! **WI 234 (F19, D-140):** testy exportu knižných transakcií do **XML
//! Spreadsheet 2003** (doc 1019 §6) — náhľad bez zápisu.
//!
//! **Všetky vstupy sú syntetické `XmlExportTx`** (rozhodnutie D-136/D-140:
//! testy podľa špecifikácie, nie na súboroch exportovaných z MMEX; kód MMEX sa
//! nečítal — clean-room D-104). Kľúčová vlastnosť, ktorú tieto testy dokazujú,
//! je **round-trip**: výstup exportu parsujeme **parserom WI 230**
//! (`finance_xml::preview_xml`) a porovnávame záznamy. Export je tak overený
//! tou istou cestou, akou ho bude čítať import — rovnaký vzor ako QIF export
//! (WI 229) voči náhľadu QIF (WI 224).

use node::modules::finance_csv::{DateFormat, PreviewRow};
use node::modules::finance_csv_export::PeriodBound;
use node::modules::finance_xml::{preview_xml, XmlError, XmlPreview, XmlSettings};
use node::modules::finance_xml_export::{
    export_xml, export_xml_period, XmlExportError, XmlExportReport, XmlExportSettings, XmlExportTx,
};

/// Syntetický záznam: dátum, suma so znamienkom, kategória (prázdny reťazec =
/// žiadna kategória → varovanie, nie chyba); zvyšok default.
fn tx(
    source_id: i64,
    year: i64,
    month: u32,
    day: u32,
    amount_i64: i64,
    category: &str,
) -> XmlExportTx {
    XmlExportTx {
        source_id,
        year,
        month,
        day,
        amount_i64,
        category_path: category.to_string(),
        ..XmlExportTx::default()
    }
}

/// Záznam aj s textovými poľami, aby testy escapovania neboli dve kopy
/// rovnakej štruktúry. Dátum je trojica, aby helper neprekročil clippy strop
/// počtu parametrov — sedem, nie deväť.
fn tx_text(
    source_id: i64,
    date: (i64, u32, u32),
    amount_i64: i64,
    payee: &str,
    category: &str,
    memo: &str,
    number: &str,
) -> XmlExportTx {
    XmlExportTx {
        source_id,
        year: date.0,
        month: date.1,
        day: date.2,
        amount_i64,
        payee: payee.to_string(),
        category_path: category.to_string(),
        memo: memo.to_string(),
        number: number.to_string(),
    }
}

/// Nastavenia parsera WI 230 **zrkadliace** nastavenia exportu. Round-trip sa
/// testuje s rovnakými parametrami — inak by sa porovnávali dve rôzne knihy
/// pravidiel. `decimal_sep` je tu bodka, lebo export píše `Number` vždy s
/// bodkou; test `decimal_sep_cielka_neovplyvni_number_bodka_v_subore` mení
/// zámerne práve toto zrkadlo.
fn mirror(export: &XmlExportSettings) -> XmlSettings {
    XmlSettings {
        date_format: export.date_format,
        decimal_sep: '.',
        currency_scale: export.currency_scale,
        ..XmlSettings::default()
    }
}

/// Export → parser WI 230. `expect` nie je dekorácia: ak parser export
/// odmietne, round-trip padol a test to musí povedať menom.
fn parse_back(xml: &str, settings: &XmlSettings) -> XmlPreview {
    preview_xml(xml.as_bytes(), settings).expect("export musí prečítať parser WI 230")
}

/// Cesta kategórie tak, ako ju parser WI 230 rozdelí (trim, prázdne segmenty
/// preč). Export píše jednu reťazcovú bunku; toto je jej očakávaná podoba po
/// spätnej ceste.
fn expected_path(path: &str) -> Vec<String> {
    path.split(':')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Porovnanie exportovaného záznamu s tým, čo o ňom tvrdí parser WI 230.
/// Textové polia sa porovnávajú po `trim`: parser WI 230 orezáva text bunky a
/// test `biely_znak_v_hodnote_varovanie_a_parser_oreze` dokazuje, že orezanie
/// robí parser a nie export.
fn assert_record_matches(sent: &XmlExportTx, got: &PreviewRow) {
    assert_eq!(
        (got.year, got.month, got.day),
        (sent.year, sent.month, sent.day),
        "dátum musí sedieť"
    );
    assert_eq!(
        got.amount_i64, sent.amount_i64,
        "suma sa musí vrátiť v minor units so znamienkom"
    );
    assert_eq!(got.payee, sent.payee.trim());
    assert_eq!(got.notes, sent.memo.trim());
    assert_eq!(got.number, sent.number.trim());
    assert_eq!(
        got.category_path,
        expected_path(&sent.category_path),
        "kategória musí sedieť po rozdelení po `:`"
    );
}

/// Round-trip: export → parser WI 230 → porovnanie záznamov. Záznamy sa
/// porovnávajú v poradí, v akom ich export zoradil (rovnaký kľúč ako modul),
/// takže test nemusí poznať zoradenie vstupu.
fn round_trip(txs: &[XmlExportTx], settings: &XmlExportSettings) -> (XmlExportReport, XmlPreview) {
    let report = export_xml(txs, settings).expect("export musí prebehnúť");
    let preview = parse_back(&report.xml, &mirror(settings));
    assert!(
        preview.errors.is_empty(),
        "parser WI 230 nesmie nad exportom chybovať: {:?}",
        preview.errors
    );
    assert_eq!(
        preview.total_rows, report.records_written,
        "počet riadkov musí sedieť"
    );
    assert_eq!(
        preview.records.len(),
        report.records_written,
        "každý zapísaný záznam musí byť čitateľný"
    );

    let mut sent: Vec<&XmlExportTx> = txs.iter().collect();
    sent.sort_by(|a, b| {
        (a.year, a.month, a.day, a.source_id).cmp(&(b.year, b.month, b.day, b.source_id))
    });
    for (s, got) in sent.iter().zip(preview.records.iter()) {
        assert_record_matches(s, got);
    }
    (report, preview)
}

// ---------------------------------------------------------------------------
// 1) round-trip happy path
// ---------------------------------------------------------------------------

#[test]
fn round_trip_happy_path_export_sa_vrati_ten_isty_parser_wi230() {
    let settings = XmlExportSettings::default();
    let txs = vec![
        tx_text(
            1,
            (2024, 3, 7),
            1_234_500,
            "Albert supermarket",
            "Potraviny:Nakupovanie",
            "tyzdenny nakup",
            "INV-2024-007",
        ),
        tx_text(
            2,
            (2024, 3, 15),
            -450_000,
            "Ceska televize",
            "Sluzby",
            "",
            "",
        ),
        tx_text(3, (2024, 4, 1), 100_000, "Zamestnavatel", "Prijem", "", ""),
    ];
    let (report, preview) = round_trip(&txs, &settings);

    assert_eq!(report.records_written, 3);
    assert_eq!(report.skipped, 0);
    assert!(report.errors.is_empty());
    assert!(
        report.warnings.is_empty(),
        "čistý záznam nesmie varovať: {:?}",
        report.warnings
    );

    // Súčty spočítava parser — sedieť musia, lebo znamienko píšeme priamo.
    assert_eq!(preview.income_total_i64, 1_234_500 + 100_000);
    assert_eq!(preview.expense_total_i64, -450_000);

    // Dokument je hárok, nie len fragment: deklarácia, namespace, jeden hárok.
    assert!(report.xml.starts_with("<?xml version=\"1.0\"?>"));
    assert!(report
        .xml
        .contains("urn:schemas-microsoft-com:office:spreadsheet"));
    assert_eq!(report.xml.matches("<Worksheet").count(), 1);
    assert_eq!(report.xml.matches("<Table").count(), 1);
    assert_eq!(
        report.xml.matches("<Row>").count(),
        4,
        "hlavička + 3 záznamy"
    );
    assert_eq!(preview.sheet_name.as_deref(), Some("Sheet1"));
}

// ---------------------------------------------------------------------------
// 2) entity v hodnote
// ---------------------------------------------------------------------------

#[test]
fn entity_round_trip_ampersand_hracky_uvodzovky_apostrof() {
    let settings = XmlExportSettings::default();
    let nasty = "Tom & \"Jerry\" <1940> 'ma' a<b>&c";
    let txs = vec![tx_text(
        1,
        (2024, 1, 5),
        -1_234,
        nasty,
        "Zabava",
        nasty,
        "1 & 2",
    )];
    let report = export_xml(&txs, &settings).expect("export");

    // V súbore sú entity, nie surové znaky — inak by to nebol XML.
    assert!(report.xml.contains("&amp;"));
    assert!(report.xml.contains("&lt;"));
    assert!(report.xml.contains("&gt;"));
    assert!(report.xml.contains("&quot;"));
    assert!(report.xml.contains("&apos;"));
    assert!(!report.xml.contains("Tom & \"Jerry\""));

    let preview = parse_back(&report.xml, &mirror(&settings));
    assert_eq!(preview.records.len(), 1);
    assert_eq!(preview.records[0].payee, nasty);
    assert_eq!(preview.records[0].notes, nasty);
    assert_eq!(preview.records[0].number, "1 & 2");
}

// ---------------------------------------------------------------------------
// 3) názov hárku
// ---------------------------------------------------------------------------

#[test]
fn sheet_name_diakritika_a_ampersand_round_trip() {
    let settings = XmlExportSettings {
        sheet_name: "Prehľad & analýza <2024> 'Q1'".to_string(),
        ..XmlExportSettings::default()
    };
    let txs = vec![tx(1, 2024, 1, 5, -100, "Potraviny")];
    let report = export_xml(&txs, &settings).expect("export");
    assert!(report
        .xml
        .contains("Prehľad &amp; analýza &lt;2024&gt; &apos;Q1&apos;"));

    let preview = parse_back(&report.xml, &mirror(&settings));
    assert_eq!(
        preview.sheet_name.as_deref(),
        Some("Prehľad & analýza <2024> 'Q1'"),
        "ss:Name sa musí vrátiť presne — parser ho neorezáva"
    );
}

// ---------------------------------------------------------------------------
// 4) + 5) nulová a záporná suma
// ---------------------------------------------------------------------------

#[test]
fn nulova_suma_varovanie_a_round_trip_nula() {
    let settings = XmlExportSettings::default();
    let txs = vec![tx(1, 2024, 1, 5, 0, "Prevod")];
    let report = export_xml(&txs, &settings).expect("nulová suma nie je chyba");

    assert_eq!(report.records_written, 1);
    assert!(report.errors.is_empty());
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.starts_with("xml_export_zero_amount")),
        "nulová suma musí mať varovanie: {:?}",
        report.warnings
    );
    assert!(report.xml.contains("<Data ss:Type=\"Number\">0.00</Data>"));

    let preview = parse_back(&report.xml, &mirror(&settings));
    assert_eq!(preview.records.len(), 1);
    assert_eq!(preview.records[0].amount_i64, 0);
    // Parser počíta nulu do príjmu (rozhodnutie WI 230: `amount >= 0`).
    assert_eq!(preview.income_total_i64, 0);
    assert_eq!(preview.expense_total_i64, 0);
}

#[test]
fn zaporna_suma_round_trip_do_expense_total() {
    let settings = XmlExportSettings::default();
    let txs = vec![tx(1, 2024, 1, 5, -1_234, "Potraviny")];
    let report = export_xml(&txs, &settings).expect("export");
    assert!(report
        .xml
        .contains("<Data ss:Type=\"Number\">-12.34</Data>"));

    let preview = parse_back(&report.xml, &mirror(&settings));
    assert_eq!(preview.records[0].amount_i64, -1_234);
    assert_eq!(preview.expense_total_i64, -1_234);
    assert_eq!(preview.income_total_i64, 0);
}

// ---------------------------------------------------------------------------
// 6) formát dátumu
// ---------------------------------------------------------------------------

#[test]
fn date_format_ymd_dmy_mdy_round_trip() {
    for fmt in [DateFormat::Ymd, DateFormat::Dmy, DateFormat::Mdy] {
        let settings = XmlExportSettings {
            date_format: fmt,
            ..XmlExportSettings::default()
        };
        let txs = vec![tx(1, 2024, 12, 31, -100, "Darcek")];
        let (report, preview) = round_trip(&txs, &settings);
        assert_eq!(report.records_written, 1, "maska {fmt:?}");
        assert_eq!(
            (
                preview.records[0].year,
                preview.records[0].month,
                preview.records[0].day
            ),
            (2024, 12, 31),
            "maska {fmt:?} musí vrátiť ten istý dátum"
        );
        // Dátum je textová bunka — inak by maska nastavenia nemala zmysel.
        let date_cell = match fmt {
            DateFormat::Ymd => "2024-12-31",
            DateFormat::Dmy => "31.12.2024",
            DateFormat::Mdy => "12/31/2024",
        };
        assert!(
            report
                .xml
                .contains(&format!("<Data ss:Type=\"String\">{date_cell}</Data>")),
            "maska {fmt:?} musí byť v súbore: {:?}",
            report.xml
        );
    }
}

// ---------------------------------------------------------------------------
// 7) + 8) mierka meny (D-135)
// ---------------------------------------------------------------------------

#[test]
fn mierka_0_a_3_round_trip_s_nastavenim() {
    for scale in [0usize, 3usize] {
        let settings = XmlExportSettings {
            currency_scale: scale,
            ..XmlExportSettings::default()
        };
        let txs = vec![tx(1, 2024, 1, 5, 1_234_567, "Mena")];
        let (report, preview) = round_trip(&txs, &settings);
        assert_eq!(preview.records[0].amount_i64, 1_234_567, "mierka {scale}");
        // Mierka rozhoduje o počte desatinných miest — nikdy natvrdo 2.
        let expected = match scale {
            0 => "<Data ss:Type=\"Number\">1234567</Data>",
            3 => "<Data ss:Type=\"Number\">1234.567</Data>",
            _ => unreachable!(),
        };
        assert!(report.xml.contains(expected), "mierka {scale}");
    }
}

#[test]
fn bad_scale_9_strukturalna_chyba() {
    let settings = XmlExportSettings {
        currency_scale: 9,
        ..XmlExportSettings::default()
    };
    let error = export_xml(&[tx(1, 2024, 1, 5, -100, "X")], &settings)
        .expect_err("mierka 9 musí byť zamietnutá");
    assert_eq!(error, XmlExportError::BadScale { value: 9 });
    assert!(error.to_string().contains("xml_export_bad_scale"));
    // Nastavenie sa dá skontrolovať aj samostatne (volajúci pred exportom).
    assert_eq!(
        settings.validate(),
        Err(XmlExportError::BadScale { value: 9 })
    );
    // Horná hranica 4 je ešte platná (D-135: 0..=4).
    assert_eq!(
        XmlExportSettings {
            currency_scale: 4,
            ..XmlExportSettings::default()
        }
        .validate(),
        Ok(())
    );
}

// ---------------------------------------------------------------------------
// 9) prázdny vstup
// ---------------------------------------------------------------------------

#[test]
fn prazdny_vstup_hlavicka_a_parser_nulovy_riadok() {
    let settings = XmlExportSettings::default();
    let report = export_xml(&[], &settings).expect("prázdny vstup nie je chyba");
    assert_eq!(report.records_written, 0);
    assert_eq!(report.skipped, 0);
    assert!(report.errors.is_empty());
    assert!(report.warnings.is_empty());
    assert_eq!(report.xml.matches("<Row>").count(), 1, "len hlavička");

    // Prázdny export je doklad o prázdnej knihe, nie súbor, ktorý import
    // odmietne: parser WI 230 vráti Ok s 0 riadkami (`XmlError::Empty`
    // dostane len `Table` bez jediného `Row`).
    let preview = parse_back(&report.xml, &mirror(&settings));
    assert_eq!(preview.total_rows, 0);
    assert!(preview.records.is_empty());
    assert!(preview.errors.is_empty());
    assert_eq!(preview.sheet_name.as_deref(), Some("Sheet1"));
    assert_eq!(preview.columns.len(), 6);
}

// ---------------------------------------------------------------------------
// 10) desatinná bodka v `Number`
// ---------------------------------------------------------------------------

#[test]
fn decimal_sep_cielka_neovplyvni_number_bodka_v_subore() {
    let settings = XmlExportSettings::default();
    let txs = vec![tx(1, 2024, 1, 5, 123_456, "Mena")];
    let report = export_xml(&txs, &settings).expect("export");

    // V súbore je bodka — `Number` je v XML Spreadsheet 2003 locale-nezávislý.
    assert!(report
        .xml
        .contains("<Data ss:Type=\"Number\">1234.56</Data>"));
    assert!(
        !report.xml.contains("ss:Type=\"Number\">1234,56"),
        "čiarka v Number by parser WI 230 nečítal: {:?}",
        report.xml
    );

    // Náhľad s `decimal_sep = ','` (kniha s čiarkou) musí súbor aj tak
    // prečítať — `Number` sa parsí s bodkou vždy.
    let parser_settings = XmlSettings {
        decimal_sep: ',',
        ..XmlSettings::default()
    };
    let preview = parse_back(&report.xml, &parser_settings);
    assert_eq!(preview.records.len(), 1);
    assert_eq!(preview.records[0].amount_i64, 123_456);
}

// ---------------------------------------------------------------------------
// 11) neplatný dátum
// ---------------------------------------------------------------------------

#[test]
fn neplatny_datum_chyba_riadku() {
    let settings = XmlExportSettings::default();
    let txs = vec![
        tx(1, 2024, 13, 1, -100, "X"), // mesiac 13
        tx(2, 2024, 2, 30, -100, "X"), // 30. 2.
        tx(3, 2024, 1, 5, -100, "OK"), // platný
    ];
    let report = export_xml(&txs, &settings).expect("chyba riadku neukončí export");

    assert_eq!(report.records_written, 1);
    assert_eq!(report.errors.len(), 2);
    assert!(report
        .errors
        .iter()
        .all(|e| e.code == "xml_export_bad_date"));
    assert_eq!(report.errors[0].source_id, 1);
    assert_eq!(report.errors[1].source_id, 2);

    // Zlý záznam sa do súboru nedostal — a ten, čo ostal, sa číta.
    let preview = parse_back(&report.xml, &mirror(&settings));
    assert_eq!(preview.total_rows, 1);
    assert_eq!(preview.records[0].category_path, vec!["OK".to_string()]);
    assert_eq!(preview.records[0].payee, "");
}

// ---------------------------------------------------------------------------
// 12) novela v hodnote
// ---------------------------------------------------------------------------

#[test]
fn novela_v_payee_sa_vrati_escapovana_ciselne() {
    let settings = XmlExportSettings::default();
    let multiline = "linka1\nlinka2";
    let crlf = "poznamka\r\ndruha";
    let tab = "tab\tvnutri";
    let txs = vec![tx_text(
        1,
        (2024, 1, 5),
        -100,
        multiline,
        "Kategoria",
        crlf,
        tab,
    )];
    let report = export_xml(&txs, &settings).expect("novela v XML nie je chyba riadku");

    // Na rozdiel od QIF (WI 229) tu novela chyba nie je: XML má escaping a
    // parser WI 230 viacriadkový `Data` parsí (overené). Escapujeme číselne,
    // lebo XML 1.0 §2.11 normalizuje literálne `CR`/`CRLF` na `LF`.
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert!(report.xml.contains("linka1&#10;linka2"));
    assert!(report.xml.contains("poznamka&#13;&#10;druha"));
    assert!(report.xml.contains("tab&#9;vnutri"));
    assert_eq!(
        report.xml.matches("<Row>").count(),
        2,
        "každý záznam je na jednej riadke — diff je čitateľný"
    );

    let preview = parse_back(&report.xml, &mirror(&settings));
    assert_eq!(preview.records.len(), 1);
    assert_eq!(preview.records[0].payee, multiline);
    assert_eq!(preview.records[0].notes, crlf);
    assert_eq!(preview.records[0].number, tab);
}

// ---------------------------------------------------------------------------
// 13) determinizmus
// ---------------------------------------------------------------------------

#[test]
fn determinizmus_bajtova_zhoda_a_poradie_nezhodujuceho_vstupu() {
    let settings = XmlExportSettings::default();
    let ordered = vec![
        tx(1, 2024, 1, 5, -100, "A"),
        tx(2, 2024, 1, 5, -200, "B"), // ten istý deň → podľa source_id
        tx(3, 2024, 2, 1, -300, "C"),
        tx(4, 2023, 12, 31, -400, "D"),
    ];
    let mut shuffled = ordered.clone();
    shuffled.reverse();

    let a = export_xml(&ordered, &settings).expect("export");
    let b = export_xml(&shuffled, &settings).expect("export");
    assert_eq!(a.xml, b.xml, "výstup musí byť bajtovo zhodný");
    assert_eq!(a.warnings, b.warnings, "varovania tiež deterministické");

    // Poradie v súbore: (rok, mesiac, deň, source_id).
    let preview = parse_back(&a.xml, &mirror(&settings));
    let dates: Vec<(i64, u32, u32)> = preview
        .records
        .iter()
        .map(|r| (r.year, r.month, r.day))
        .collect();
    assert_eq!(
        dates,
        vec![(2023, 12, 31), (2024, 1, 5), (2024, 1, 5), (2024, 2, 1)]
    );
    let amounts: Vec<i64> = preview.records.iter().map(|r| r.amount_i64).collect();
    assert_eq!(amounts, vec![-400, -100, -200, -300]);
    // `row_no` parsera je fyzické číslo riadka — bez `ss:Index` je to 2..=n.
    let row_nos: Vec<usize> = preview.records.iter().map(|r| r.row_no).collect();
    assert_eq!(row_nos, vec![2, 3, 4, 5]);
}

// ---------------------------------------------------------------------------
// 14) slovenské / anglické hlavičky
// ---------------------------------------------------------------------------

#[test]
fn hlavicky_sk_a_en_round_trip_a_mapovanie_ciste() {
    for english in [false, true] {
        let settings = XmlExportSettings {
            english_headers: english,
            ..XmlExportSettings::default()
        };
        let txs = vec![tx_text(
            1,
            (2024, 1, 5),
            -1_234,
            "Obchod",
            "A:B",
            "poznamka",
            "12",
        )];
        let (_, preview) = round_trip(&txs, &settings);

        let expected: Vec<String> = if english {
            ["Date", "Payee", "Amount", "Category", "Notes", "Number"]
        } else {
            [
                "Dátum",
                "Príjemca",
                "Suma",
                "Kategória",
                "Poznámky",
                "Číslo",
            ]
        }
        .into_iter()
        .map(str::to_string)
        .collect();
        assert_eq!(preview.columns, expected, "english={english}");

        // Tokeny zdieľanej tabuľky (WI 222): žiadne `ignored_column` ani
        // iné varovanie mapovania — export nepíše stĺpce, ktoré parser nepozná.
        assert!(
            preview
                .warnings
                .iter()
                .all(|w| !w.contains("ignored_column") && !w.contains("ignored_udf")),
            "english={english}: {:?}",
            preview.warnings
        );
        assert_eq!(preview.total_rows, 1);
    }
}

// ---------------------------------------------------------------------------
// 15) názov hárku mimo medzí
// ---------------------------------------------------------------------------

#[test]
fn bad_sheet_name_prazdny_a_viacriadkovy() {
    for name in [String::new(), "Sheet\n1".to_string(), "a\r\nb".to_string()] {
        let settings = XmlExportSettings {
            sheet_name: name,
            ..XmlExportSettings::default()
        };
        let error = export_xml(&[tx(1, 2024, 1, 5, -100, "X")], &settings)
            .expect_err("prázdny alebo viacriadkový názov hárku musí padnúť");
        assert_eq!(error, XmlExportError::BadSheetName);
        assert!(error.to_string().contains("xml_export_bad_sheet_name"));
    }
    // Názov, ktorý je len medzera, nie je prázdny — a parser ho neorezáva,
    // takže round-trip sedí. Nie je to dôvod na chybu.
    let settings = XmlExportSettings {
        sheet_name: " ".to_string(),
        ..XmlExportSettings::default()
    };
    let report = export_xml(&[tx(1, 2024, 1, 5, -100, "X")], &settings).expect("export");
    let preview = parse_back(&report.xml, &mirror(&settings));
    assert_eq!(preview.sheet_name.as_deref(), Some(" "));
}

// ---------------------------------------------------------------------------
// 16) suma, ktorú by parser neprečítal
// ---------------------------------------------------------------------------

#[test]
fn suma_ktoru_parser_neprecita_amount_overflow() {
    let settings = XmlExportSettings::default();
    // `i64::MIN` má magnitúdu mimo i64 — text sa síce vytlačí, ale spätné
    // prečítanie zlyhá. Export ho radšej oznámi ako chybu riadku.
    let txs = vec![tx(7, 2024, 1, 5, i64::MIN, "X")];
    let report = export_xml(&txs, &settings).expect("chyba riadku neukončí export");
    assert_eq!(report.records_written, 0);
    assert_eq!(report.errors.len(), 1);
    assert_eq!(report.errors[0].code, "xml_export_amount_overflow");
    assert_eq!(report.errors[0].source_id, 7);
    assert_eq!(report.xml.matches("<Row>").count(), 1, "len hlavička");

    // `i64::MAX` naopak prejde — magnitúda je v i64.
    let ok = export_xml(&[tx(8, 2024, 1, 5, i64::MAX, "X")], &settings).expect("export");
    assert_eq!(ok.records_written, 1);
    let preview = parse_back(&ok.xml, &mirror(&settings));
    assert_eq!(preview.records[0].amount_i64, i64::MAX);
}

// ---------------------------------------------------------------------------
// 17) obdobie od–do
// ---------------------------------------------------------------------------

#[test]
fn export_xml_period_inclusive_skipped_a_bad_period() {
    let settings = XmlExportSettings::default();
    let txs = vec![
        tx(1, 2024, 1, 1, -100, "A"),
        tx(2, 2024, 1, 31, -200, "B"),
        tx(3, 2024, 2, 1, -300, "C"),
        tx(4, 2023, 12, 31, -400, "D"),
        tx(5, 2024, 13, 1, -500, "E"), // zlý dátum: chyba, nie `skipped`
    ];
    let report = export_xml_period(&txs, (2024, 1, 1), (2024, 1, 31), &settings).expect("export");
    assert_eq!(report.records_written, 2, "hranice sú inclusive");
    assert_eq!(report.skipped, 2);
    assert_eq!(report.errors.len(), 1);
    assert_eq!(report.errors[0].code, "xml_export_bad_date");
    assert_eq!(report.errors[0].source_id, 5);

    let preview = parse_back(&report.xml, &mirror(&settings));
    let dates: Vec<(i64, u32, u32)> = preview
        .records
        .iter()
        .map(|r| (r.year, r.month, r.day))
        .collect();
    assert_eq!(dates, vec![(2024, 1, 1), (2024, 1, 31)]);

    // `from > to` je preklep, nie prázdny export.
    let error = export_xml_period(&txs, (2024, 2, 1), (2024, 1, 1), &settings)
        .expect_err("prázdne okno je chyba");
    assert_eq!(error, XmlExportError::BadPeriod);
    assert!(error.to_string().contains("xml_export_bad_period"));
}

// ---------------------------------------------------------------------------
// 18) kategória, ktorú import neprijme
// ---------------------------------------------------------------------------

#[test]
fn kategoria_prazdna_varovanie_a_chyba_parsera() {
    let settings = XmlExportSettings::default();
    let txs = vec![tx(1, 2024, 1, 5, -100, "")];
    let report = export_xml(&txs, &settings).expect("export");
    assert_eq!(report.records_written, 1, "export nič nevymýšľa");
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.starts_with("xml_export_category_missing")),
        "chýbajúca kategória musí mať varovanie: {:?}",
        report.warnings
    );
    assert!(
        report.xml.contains("<Cell/>"),
        "prázdna bunka, nie vymyslená"
    );

    // Druhá strana dokladu: parser WI 230 má kategóriu povinnú (doc 1019 §6).
    let preview = parse_back(&report.xml, &mirror(&settings));
    assert_eq!(preview.total_rows, 1);
    assert!(preview.records.is_empty());
    assert_eq!(preview.errors.len(), 1);
    assert_eq!(preview.errors[0].code, "xml_missing_category");
}

// ---------------------------------------------------------------------------
// 19) biele znaky, ktoré parser orezáva
// ---------------------------------------------------------------------------

#[test]
fn biely_znak_v_hodnote_varovanie_a_parser_oreze() {
    let settings = XmlExportSettings::default();
    let txs = vec![tx_text(1, (2024, 1, 5), -100, "  Jan  ", "A", " ", "12 ")];
    let report = export_xml(&txs, &settings).expect("export");
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.starts_with("xml_export_value_whitespace")),
        "vodivé/koncové biele znaky musia mať varovanie: {:?}",
        report.warnings
    );

    // Export hodnotu **nezmenil** — orezal ju až parser. Test to fixuje, aby
    // varovanie neznamenalo, že export sám niečo upravil.
    let preview = parse_back(&report.xml, &mirror(&settings));
    assert_eq!(preview.records.len(), 1);
    assert_eq!(preview.records[0].payee, "Jan");
    assert_eq!(preview.records[0].number, "12");
    // Poznámka zložená len z medzier je po orezaní prázdna.
    assert_eq!(preview.records[0].notes, "");
}

// ---------------------------------------------------------------------------
// 20) namespace a štruktúra, ktorú parser WI 230 očakáva
// ---------------------------------------------------------------------------

#[test]
fn namespace_deklarovany_ziadne_varovanie_a_koren_workbook() {
    let settings = XmlExportSettings::default();
    let report = export_xml(&[tx(1, 2024, 1, 5, -100, "A")], &settings).expect("export");
    let preview = parse_back(&report.xml, &mirror(&settings));

    // Export píše namespace vždy → varovanie `xml_namespace_missing` nevznikne.
    assert!(
        preview
            .warnings
            .iter()
            .all(|w| !w.contains("xml_namespace_missing")),
        "{:?}",
        preview.warnings
    );
    // Ani varovania o ďalších hárokoch/tabuľkách: export píše jeden hárok a
    // jednu tabuľku.
    assert!(
        preview
            .warnings
            .iter()
            .all(|w| !w.contains("xml_extra_worksheets_ignored")
                && !w.contains("xml_extra_tables_ignored")),
        "{:?}",
        preview.warnings
    );

    // Koreň je `Workbook` — inak by parser padol na `xml_not_workbook`.
    let error = preview_xml(
        report.xml.replace("<Workbook", "<NotWorkbook").as_bytes(),
        &mirror(&settings),
    )
    .expect_err("koreň iný ako Workbook musí padnúť");
    assert_eq!(error, XmlError::NotWorkbook);
}

// ---------------------------------------------------------------------------
// 21) kategória ako cesta po `:`
// ---------------------------------------------------------------------------

#[test]
fn kategoria_cesta_rozdelenie_round_trip() {
    let settings = XmlExportSettings::default();
    let txs = vec![
        tx(1, 2024, 1, 5, -100, "Potraviny:Nakupovanie:Zelenina"),
        tx(2, 2024, 1, 6, -100, "Byvanie"),
    ];
    let (report, preview) = round_trip(&txs, &settings);
    assert_eq!(report.records_written, 2);
    assert_eq!(
        preview.records[0].category_path,
        vec![
            "Potraviny".to_string(),
            "Nakupovanie".to_string(),
            "Zelenina".to_string()
        ]
    );
    assert_eq!(
        preview.records[1].category_path,
        vec!["Byvanie".to_string()]
    );
}

// ---------------------------------------------------------------------------
// 22) mierka 4 a poradie: dátum sa validuje pred filtrom
// ---------------------------------------------------------------------------

#[test]
fn mierka_4_round_trip_a_datum_pred_filterom() {
    // Mierka 4 je horná hranica D-135 a musí round-tripovať.
    let settings = XmlExportSettings {
        currency_scale: 4,
        ..XmlExportSettings::default()
    };
    let txs = vec![tx(1, 2024, 1, 5, 1_234_567_890, "Mena")];
    let (report, preview) = round_trip(&txs, &settings);
    assert_eq!(preview.records[0].amount_i64, 1_234_567_890);
    assert!(report
        .xml
        .contains("<Data ss:Type=\"Number\">123456.7890</Data>"));

    // Dátum sa validuje PRED filtrom obdobia: zlý dátum mimo okna je stále
    // chyba, nie tiché `skipped` (rovnaké poradie ako WI 225/229).
    let outside = export_xml_period(
        &[tx(9, 2024, 13, 1, -100, "X")],
        (2020, 1, 1),
        (2020, 12, 31),
        &settings,
    )
    .expect("export");
    assert_eq!(outside.skipped, 0);
    assert_eq!(outside.errors.len(), 1);
    assert_eq!(outside.errors[0].code, "xml_export_bad_date");
}

// ---------------------------------------------------------------------------
// 23) rok mimo štvorciferného formátu
// ---------------------------------------------------------------------------

#[test]
fn rok_s_menej_a_viac_ciframi_round_trip() {
    let settings = XmlExportSettings::default();
    // Maska píše rok na štyri cifry a viac; parser WI 230 berie rok ako
    // číslo — oba konce sa musia zhodnúť aj pri roku 1 a 9999.
    let txs = vec![
        tx(1, 1, 1, 1, -100, "Historicky"),
        tx(2, 9999, 12, 31, -100, "Buduco"),
    ];
    let (report, preview) = round_trip(&txs, &settings);
    assert_eq!(report.records_written, 2);
    assert_eq!(
        preview
            .records
            .iter()
            .map(|r| (r.year, r.month, r.day))
            .collect::<Vec<_>>(),
        vec![(1, 1, 1), (9999, 12, 31)]
    );
}

// ---------------------------------------------------------------------------
// 24) `PeriodBound` je zdieľaný typ, nie kópia
// ---------------------------------------------------------------------------

#[test]
fn period_bound_zdielany_typ_jeden_den() {
    let bound: PeriodBound = (2024, 1, 1);
    let settings = XmlExportSettings::default();
    let report = export_xml_period(&[tx(1, 2024, 1, 1, -100, "A")], bound, bound, &settings)
        .expect("jeden deň je platné okno");
    assert_eq!(report.records_written, 1);
    assert_eq!(report.skipped, 0);
}
