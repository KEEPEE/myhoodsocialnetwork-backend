#![cfg(feature = "module-finance")]
//! **WI 236 (F19, D-140):** testy exportu knižných transakcií do **OFX**
//! (SGML 1.x aj XML 2.x, doc 1019 §6) — náhľad bez zápisu.
//!
//! **Všetky vstupy sú syntetické `OfxExportTx`** (rozhodnutie D-136/D-140:
//! testy podľa špecifikácie, nie na súboroch exportovaných z MMEX; kód MMEX sa
//! nečítal — clean-room D-104). Kľúčová vlastnosť, ktorú tieto testy dokazujú,
//! je **round-trip**: výstup exportu parsujeme **parserom WI 228**
//! (`finance_ofx::preview_ofx`) a porovnávame záznamy — reverzný pár je overený
//! tou istou cestou, akou ho bude čítať import (rovnaký vzor ako QIF export
//! WI 229 voči WI 224 a XML export WI 234 voči WI 230).

use node::modules::finance_csv_export::PeriodBound;
use node::modules::finance_ofx::{preview_ofx, OfxFormat, OfxPreview, OfxRecord, OfxSettings};
use node::modules::finance_ofx_export::{
    export_ofx, OfxExportError, OfxExportReport, OfxExportSettings, OfxExportTx,
};

/// Syntetický záznam: dátum ako trojica (helper neprekročí clippy strop
/// parametrov), suma so znamienkom, `NAME`/`MEMO` textovo.
fn tx(
    source_id: i64,
    date: (i64, u32, u32),
    amount_i64: i64,
    name: &str,
    memo: &str,
) -> OfxExportTx {
    OfxExportTx {
        source_id,
        year: date.0,
        month: date.1,
        day: date.2,
        amount_i64,
        name: name.to_string(),
        memo: memo.to_string(),
    }
}

/// Nastavenia parsera WI 228 **zrkadliace** nastavenia exportu. Round-trip sa
/// testuje s rovnakou mierkou — inak by sa porovnávali dve rôzne knihy
/// pravidiel. `decimal_sep` je bodka, lebo export píše `TRNAMT` vždy s bodkou
/// (rozhodnutie modulu: OFX má kanonickú bodku).
fn mirror(export: &OfxExportSettings) -> OfxSettings {
    OfxSettings {
        currency_scale: export.currency_scale,
        decimal_sep: '.',
        ..OfxSettings::default()
    }
}

/// Export → parser WI 228. `expect` nie je dekorácia: ak parser export
/// odmietne, round-trip padol a test to musí povedať menom.
fn parse_back(ofx: &str, settings: &OfxSettings) -> OfxPreview {
    preview_ofx(ofx.as_bytes(), settings).expect("export musí prečítať parser WI 228")
}

/// Očakávaný `FITID` exportu — deterministický zo `source_id`.
fn expected_fitid(source_id: i64) -> String {
    format!("MYHSN-{source_id}")
}

/// Schéma `TRNTYPE` exportu (znamienko putuje v `TRNAMT`, `TRNTYPE` je
/// informatívny): záporná → `DEBIT`, kladná aj nulová → `CREDIT`.
fn expected_trntype(amount_i64: i64) -> &'static str {
    if amount_i64 < 0 {
        "DEBIT"
    } else {
        "CREDIT"
    }
}

/// Porovnanie exportovaného záznamu s tým, čo o ňom tvrdí parser WI 228.
/// Textové polia sa porovnávajú po `trim`: parser WI 228 každú hodnotu
/// orezáva a test `biely_znak_varovanie_a_parser_oreze` dokazuje, že orezanie
/// robí parser a nie export.
fn assert_record_matches(sent: &OfxExportTx, got: &OfxRecord) {
    assert_eq!(
        (got.year, got.month, got.day),
        (sent.year, sent.month, sent.day),
        "dátum musí sedieť"
    );
    assert_eq!(
        got.amount_i64, sent.amount_i64,
        "suma sa musí vrátiť v minor units **so znamienkom**"
    );
    assert_eq!(
        got.fitid,
        expected_fitid(sent.source_id),
        "FITID musí sedieť"
    );
    assert_eq!(got.name, sent.name.trim(), "NAME musí sedieť");
    assert_eq!(got.memo, sent.memo.trim(), "MEMO musí sedieť");
    assert_eq!(
        got.trntype,
        expected_trntype(sent.amount_i64),
        "TRNTYPE schéma musí sedieť"
    );
}

/// Round-trip: export → parser WI 228 → porovnanie záznamov. Záznamy sa
/// porovnávajú v poradí, v akom ich export zoradil (rovnaký kľúč ako modul),
/// takže test nemusí poznať zoradenie vstupu. Navrátne tvrdí, že čistý
/// round-trip sa zaobíde **bez varovania parsera** — žiadny
/// `ofx_unsupported_msgset`, žiadny `ofx_duplicate_fitid`.
fn round_trip(txs: &[OfxExportTx], settings: &OfxExportSettings) -> (OfxExportReport, OfxPreview) {
    let report = export_ofx(txs, settings).expect("export musí prebehnúť");
    let preview = parse_back(&report.ofx, &mirror(settings));
    assert!(
        preview.errors.is_empty(),
        "parser WI 228 nesmie nad exportom chybovať: {:?}",
        preview.errors
    );
    assert!(
        preview.warnings.is_empty(),
        "čistý export nesmie parserovi varovať: {:?}",
        preview.warnings
    );
    assert_eq!(
        preview.total_records, report.records_written,
        "počet záznamov musí sedieť"
    );
    assert_eq!(
        preview.records.len(),
        report.records_written,
        "každý zapísaný záznam musí byť čitateľný"
    );

    // Porovnávame len záznamy, ktoré okno nepreskočilo — filter je rozhodnutie
    // modulu a test ho zrkadlí rovnakým porovnaním hraníc.
    let mut sent: Vec<&OfxExportTx> = txs
        .iter()
        .filter(|t| {
            let key = (t.year, t.month, t.day);
            !(settings.period_from.is_some_and(|from| key < from)
                || settings.period_to.is_some_and(|to| key > to))
        })
        .collect();
    assert_eq!(
        sent.len(),
        report.records_written,
        "čistý vstup: mimo okna = skipped, vnútri = zapísané"
    );
    sent.sort_by(|a, b| {
        (a.year, a.month, a.day, a.source_id).cmp(&(b.year, b.month, b.day, b.source_id))
    });
    for (s, got) in sent.iter().zip(preview.records.iter()) {
        assert_record_matches(s, got);
    }
    (report, preview)
}

// ---------------------------------------------------------------------------
// 1) round-trip happy path — SGML aj XML
// ---------------------------------------------------------------------------

/// Kľúčné AC karty: export → `preview_ofx` → zhodné záznamy (dátum, suma,
/// name, memo, fitid) v SGML tvare 1.x.
#[test]
fn round_trip_sgml_happy_path_vrati_ten_isty_parser_wi228() {
    let settings = OfxExportSettings::default();
    let txs = vec![
        tx(1, (2024, 3, 7), 123_450, "Zamestnavatel", "mzda marec"),
        tx(2, (2024, 3, 15), -4_250, "Pekáreň U Zlatého klasu", ""),
        tx(3, (2024, 4, 1), 100_000, "Dôchodkový úrad", "dôchodok"),
    ];
    let (report, preview) = round_trip(&txs, &settings);

    assert_eq!(report.records_written, 3);
    assert_eq!(report.skipped, 0);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert!(
        report.warnings.is_empty(),
        "čistý záznam nesmie varovať: {:?}",
        report.warnings
    );

    assert_eq!(
        preview.format,
        OfxFormat::Sgml,
        "prvá riadka je `OFXHEADER:`"
    );
    assert_eq!(
        preview.currency.as_deref(),
        Some("EUR"),
        "CURDEF z nastavenia"
    );
    assert_eq!(preview.income_total_i64, 123_450 + 100_000);
    assert_eq!(preview.expense_total_i64, -4_250);
    assert_eq!(
        preview.ledger_balance_i64,
        Some(123_450 - 4_250 + 100_000),
        "BALAMT = súčet, čítaný tým istým parserom"
    );
}

/// Rovnaké dáta v XML tvare 2.x: deklarácia, namespace, uzavierané značky —
/// jeden export, dva tvary, ten istý výsledok.
#[test]
fn round_trip_xml_happy_path_uzavierane_znacky_a_namespace() {
    let settings = OfxExportSettings {
        format: OfxFormat::Xml,
        ..OfxExportSettings::default()
    };
    let txs = vec![
        tx(1, (2024, 3, 7), 123_450, "Zamestnavatel", "mzda marec"),
        tx(2, (2024, 3, 15), -4_250, "Pekáreň U Zlatého klasu", ""),
        tx(3, (2024, 4, 1), 100_000, "Dôchodkový úrad", "dôchodok"),
    ];
    let (report, preview) = round_trip(&txs, &settings);

    assert_eq!(preview.format, OfxFormat::Xml, "`<?xml` → XML");
    assert_eq!(preview.currency.as_deref(), Some("EUR"));
    assert!(report.ofx.starts_with("<?xml version=\"1.0\""));
    assert!(report.ofx.contains("<OFX xmlns="));
    assert_eq!(report.ofx.matches("<STMTTRN>").count(), 3);
    assert_eq!(
        report.ofx.matches("</STMTTRN>").count(),
        3,
        "XML uzatvára každý blok"
    );
}

// ---------------------------------------------------------------------------
// 2) escaping: XML escapuje, SGML nemá čo — chyba riadku
// ---------------------------------------------------------------------------

/// XML formát escapuje päť entít, ktoré parser WI 228 rozbaľuje — hodnota sa
/// vracia **presne** (sonda: `&amp;`/`&lt;`/`&gt;`/`&quot;`/`&apos;` →
/// `& < > " '`).
#[test]
fn xml_escapuje_entity_a_hodnota_sa_vrati_presne() {
    let settings = OfxExportSettings {
        format: OfxFormat::Xml,
        ..OfxExportSettings::default()
    };
    let tricky = "Tom & Jerry <\"Jano\"> 'objednávka'";
    let txs = vec![tx(1, (2024, 3, 7), 1_00, tricky, "memo s & ampersand")]
        .into_iter()
        .collect::<Vec<_>>();
    let (report, preview) = round_trip(&txs, &settings);
    assert_eq!(
        preview.records[0].name, tricky,
        "escapovaná hodnota musí sedieť bajt po bajte"
    );
    assert_eq!(preview.records[0].memo, "memo s & ampersand");
    assert!(
        report.ofx.contains("&amp;") && report.ofx.contains("&lt;") && report.ofx.contains("&gt;")
    );
}

/// SGML nemá escaping a sonda ukázala, čo v ňom vykoná parser: `&amp;` v
/// hodnote **rozbalí** (hodnota by sa vrátila zmenená) a `<` hodnotu **ticho
/// oreže** bez chyby aj bez varovania. Export preto hodnotu s `&`/`<` v SGML
/// odmietne ako chybu riadku `ofx_export_unsafe_value` a nezapíše ju.
#[test]
fn sgml_nebezpecna_hodnota_amp_alebo_lt_je_chyba_riadku() {
    let settings = OfxExportSettings::default();
    let txs = vec![
        tx(1, (2024, 3, 7), 1_00, "Tom & Jerry", ""),
        tx(2, (2024, 3, 8), 2_00, "bez rizika", "pred < za"),
        tx(3, (2024, 3, 9), 3_00, "v poriadku", "bez entít"),
    ];
    let report = export_ofx(&txs, &settings).expect("nastavenia sú platné");
    assert_eq!(report.records_written, 1, "nebezpečné záznamy sa nezapíšú");
    assert_eq!(report.errors.len(), 2);
    assert!(report
        .errors
        .iter()
        .all(|e| e.code == "ofx_export_unsafe_value"));
    let ids: Vec<i64> = report.errors.iter().map(|e| e.source_id).collect();
    assert_eq!(ids, vec![1, 2]);

    // Ten istý zápis v XML tvare prejde — formát rozhoduje, nie hodnota.
    let xml_settings = OfxExportSettings {
        format: OfxFormat::Xml,
        ..OfxExportSettings::default()
    };
    let xml_report = export_ofx(&txs, &xml_settings).expect("XML escapuje");
    assert_eq!(xml_report.records_written, 3);
    assert!(xml_report.errors.is_empty());
}

// ---------------------------------------------------------------------------
// 3) sumy: nula, znamienko, mierka, overflow
// ---------------------------------------------------------------------------

/// Nulová suma je platná hodnota (D-135): zapíše sa, vráti sa ako 0, ale
/// export o nej varuje — rovnaké rozhodnutie ako WI 225/229/234.
#[test]
fn nulova_suma_sa_pise_vracia_a_varuje() {
    let settings = OfxExportSettings::default();
    let txs = vec![tx(1, (2024, 3, 7), 0, "Testovací zápis", "")];
    let report = export_ofx(&txs, &settings).expect("export musí prebehnúť");
    assert_eq!(report.records_written, 1);
    assert!(report.errors.is_empty());
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.starts_with("ofx_export_zero_amount")),
        "nulová suma musí varovať: {:?}",
        report.warnings
    );
    let preview = parse_back(&report.ofx, &mirror(&settings));
    assert_eq!(preview.records[0].amount_i64, 0);
    assert_eq!(
        preview.records[0].trntype, "CREDIT",
        "nulová suma nie je výdaj"
    );
    assert!(preview.warnings.is_empty(), "{:?}", preview.warnings);
}

/// Znamienko putuje v `TRNAMT` (sonda: parser číta sumu priamo zo znamienka):
/// záporná suma sa vráti **so znamienkom** a `TRNTYPE` je informatívny DEBIT.
#[test]
fn zaporna_suma_sa_vrati_znamienkovo_trntype_informativny() {
    let settings = OfxExportSettings::default();
    let txs = vec![tx(1, (2024, 3, 15), -4_250, "Pekáreň", "")];
    let (report, preview) = round_trip(&txs, &settings);
    assert_eq!(preview.records[0].amount_i64, -4_250);
    assert_eq!(preview.records[0].trntype, "DEBIT");
    assert!(
        report.ofx.contains("<TRNAMT>-42.50"),
        "znamienko je priamo v TRNAMT"
    );
    assert_eq!(preview.expense_total_i64, -4_250);
}

/// Mierka meny z nastavenia (D-135): pri mierke 0 je `1234` minor units
/// `1234`, pri mierke 3 je `1.234`. Round-trip zrkadlí tú istú mierku.
#[test]
fn mierka_0_a_mierka_3_round_trip() {
    for scale in [0usize, 3usize] {
        let settings = OfxExportSettings {
            currency_scale: scale,
            ..OfxExportSettings::default()
        };
        let txs = vec![tx(1, (2024, 3, 7), 1_234, "Mierka", "")];
        let (report, preview) = round_trip(&txs, &settings);
        assert_eq!(
            preview.records[0].amount_i64, 1_234,
            "mierka {scale} musí sedieť"
        );
        let expected_amount = if scale == 0 {
            "<TRNAMT>1234"
        } else {
            "<TRNAMT>1.234"
        };
        assert!(
            report.ofx.contains(expected_amount),
            "text sumy podľa mierky {scale}"
        );
    }
}

/// Mierka mimo 0..=4 je štrukturálna chyba `ofx_export_bad_scale` (D-135) —
/// export ani nezačne.
#[test]
fn mierka_9_je_chyba_ofx_export_bad_scale() {
    let settings = OfxExportSettings {
        currency_scale: 9,
        ..OfxExportSettings::default()
    };
    let result = export_ofx(&[tx(1, (2024, 3, 7), 1, "x", "")], &settings);
    assert_eq!(result, Err(OfxExportError::BadScale { value: 9 }));
}

/// Spätná validácia sumy parserom: `i64::MIN` sa síce zformátuje, ale jeho
/// magnitúda je mimo i64 a text by sa nedal spätne prečítať → chyba riadku
/// `ofx_export_amount_overflow`. `i64::MAX` naopak prejde round-tripom.
#[test]
fn i64_min_amount_overflow_a_i64_max_prejde_round_tripom() {
    let settings = OfxExportSettings::default();
    let report = export_ofx(&[tx(1, (2024, 3, 7), i64::MIN, "Extrém", "")], &settings)
        .expect("nastavenia sú platné");
    assert_eq!(report.records_written, 0);
    assert_eq!(report.errors.len(), 1);
    assert_eq!(report.errors[0].code, "ofx_export_amount_overflow");
    assert_eq!(report.errors[0].source_id, 1);

    let max_txs = vec![tx(2, (2024, 3, 7), i64::MAX, "Extrém kladný", "")];
    let (report, preview) = round_trip(&max_txs, &settings);
    assert_eq!(preview.records[0].amount_i64, i64::MAX);
    assert_eq!(report.records_written, 1);
}

// ---------------------------------------------------------------------------
// 4) prázdna kniha
// ---------------------------------------------------------------------------

/// Prázdna kniha nie je chyba: export napíše kompletný dokument s prázdny
/// `BANKTRANLIST` a `BALAMT 0`; sonda na parseri WI 228 potvrdila, že taký
/// súbor **prijíma** — `total_records = 0`, `ledger_balance_i64 = Some(0)`,
/// žiadna chyba ani varovanie.
#[test]
fn prazdna_kniha_export_a_parser_sa_zhodu_na_nule() {
    for settings in [
        OfxExportSettings::default(),
        OfxExportSettings {
            format: OfxFormat::Xml,
            ..OfxExportSettings::default()
        },
    ] {
        let report = export_ofx(&[], &settings).expect("prázdna kniha nie je chyba");
        assert_eq!(report.records_written, 0);
        assert_eq!(report.skipped, 0);
        assert!(report.errors.is_empty());
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        assert!(
            report.ofx.contains("<BALAMT>0.00"),
            "BALAMT = 0 pre prázdnu knihu"
        );

        let preview = parse_back(&report.ofx, &mirror(&settings));
        assert_eq!(preview.total_records, 0);
        assert!(preview.records.is_empty());
        assert!(preview.errors.is_empty());
        assert!(
            preview.warnings.is_empty(),
            "prázdny dokument nesmie varovať: {:?}",
            preview.warnings
        );
        assert_eq!(preview.ledger_balance_i64, Some(0));
        assert_eq!(preview.income_total_i64, 0);
        assert_eq!(preview.expense_total_i64, 0);
    }
}

// ---------------------------------------------------------------------------
// 5) FITID: determinizmus, unikátnosť, duplicitný source_id
// ---------------------------------------------------------------------------

/// `FITID` = `MYHSN-<source_id>`: deterministický a unikátny — round-trip sa
/// zaobíde bez varovania `ofx_duplicate_fitid` a dva exporty sú bajtovo
/// zhodné.
#[test]
fn fitid_deterministicky_unikatny_a_bez_duplicate_fitid() {
    let settings = OfxExportSettings::default();
    let txs = vec![
        tx(7, (2024, 1, 5), 100, "A", ""),
        tx(9, (2024, 1, 6), 200, "B", ""),
        tx(11, (2024, 1, 7), 300, "C", ""),
    ];
    let (report, preview) = round_trip(&txs, &settings);
    for id in [7, 9, 11] {
        assert!(
            report.ofx.contains(&expected_fitid(id)),
            "FITID MYHSN-{id} musí byť v súbore"
        );
    }
    assert!(
        !preview
            .warnings
            .iter()
            .any(|w| w.contains("ofx_duplicate_fitid")),
        "unikátne source_id nesmú vyvolať duplicate_fitid: {:?}",
        preview.warnings
    );
    assert_eq!(
        report.ofx,
        export_ofx(&txs, &settings).expect("druhý export").ofx,
        "bajtová zhoda"
    );
}

/// Opakujúci sa `source_id` vstupe je dátová chyba: export varuje
/// `ofx_export_duplicate_source_id` a sonda potvrdzuje druhú stranu — parser
/// WI 228 nad takým súborom hlási `ofx_duplicate_fitid` (oba záznamy ostávajú).
#[test]
fn duplicitny_source_id_varovanie_exportu_a_duplicate_fitid_parsera() {
    let settings = OfxExportSettings::default();
    let txs = vec![
        tx(5, (2024, 2, 1), 100, "Prvý", ""),
        tx(5, (2024, 2, 2), 200, "Druhý", ""),
    ];
    let report = export_ofx(&txs, &settings).expect("export prebehne");
    assert_eq!(
        report.records_written, 2,
        "duplikát neznamená nezapísaný záznam"
    );
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.starts_with("ofx_export_duplicate_source_id")),
        "export musí varovať pred duplicitným FITID: {:?}",
        report.warnings
    );
    let preview = parse_back(&report.ofx, &mirror(&settings));
    assert!(
        preview
            .warnings
            .iter()
            .any(|w| w.contains("ofx_duplicate_fitid")),
        "parser potvrdí, že duplicitný FITID by bol problém: {:?}",
        preview.warnings
    );
}

/// Determinizmus aj pri nedoradenom vstupe: dva exporty sú bajtovo zhodné a
/// záznamy idú za sebou podľa `(rok, mesiac, deň, source_id)`.
#[test]
fn determinizmus_bajtova_zhoda_dvoch_exportov_nezoradeneho_vstupu() {
    let settings = OfxExportSettings::default();
    let txs = vec![
        tx(3, (2024, 12, 31), 300, "December", ""),
        tx(1, (2024, 1, 1), 100, "Január", ""),
        tx(2, (2024, 1, 1), 200, "Január druhý", ""),
    ];
    let prvy = export_ofx(&txs, &settings).expect("export 1");
    let druhy = export_ofx(&txs, &settings).expect("export 2");
    assert_eq!(prvy.ofx, druhy.ofx, "bajty musia sedieť");

    let preview = parse_back(&prvy.ofx, &mirror(&settings));
    let fitids: Vec<&str> = preview.records.iter().map(|r| r.fitid.as_str()).collect();
    assert_eq!(
        fitids,
        vec!["MYHSN-1", "MYHSN-2", "MYHSN-3"],
        "zoradenie (rok, mesiac, deň, source_id)"
    );
}

// ---------------------------------------------------------------------------
// 6) obdobie od–do
// ---------------------------------------------------------------------------

/// `period_from`/`period_to` idú do `DTSTART`/`DTEND` a filtrujú inclusive;
/// mimo okno je `skipped`, nie chyba. `from > to` je `ofx_export_bad_period`.
#[test]
fn period_from_to_v_dtstart_dtend_filter_a_bad_period() {
    let from: PeriodBound = (2024, 3, 1);
    let to: PeriodBound = (2024, 3, 31);
    let settings = OfxExportSettings {
        period_from: Some(from),
        period_to: Some(to),
        ..OfxExportSettings::default()
    };
    let txs = vec![
        tx(1, (2024, 2, 28), 100, "Pred oknom", ""),
        tx(2, (2024, 3, 1), 200, "Úplne prvý deň", ""),
        tx(3, (2024, 3, 31), 300, "Úplne posledný deň", ""),
        tx(4, (2024, 4, 1), 400, "Za oknom", ""),
    ];
    let (report, preview) = round_trip(&txs, &settings);
    assert_eq!(
        report.records_written, 2,
        "inclusive hranice patria do okna"
    );
    assert_eq!(report.skipped, 2);
    assert!(
        report.ofx.contains("<DTSTART>20240301000000"),
        "period_from → DTSTART"
    );
    assert!(
        report.ofx.contains("<DTEND>20240331000000"),
        "period_to → DTEND"
    );
    let fitids: Vec<&str> = preview.records.iter().map(|r| r.fitid.as_str()).collect();
    assert_eq!(fitids, vec!["MYHSN-2", "MYHSN-3"]);

    let zle = OfxExportSettings {
        period_from: Some((2024, 3, 10)),
        period_to: Some((2024, 3, 1)),
        ..OfxExportSettings::default()
    };
    assert_eq!(export_ofx(&txs, &zle), Err(OfxExportError::BadPeriod));

    // Neplatný dátum hranice je tiež BadPeriod — export nemôže deklarovať
    // obdobie, ktoré sám by nevedel prečítať.
    let hrana = OfxExportSettings {
        period_from: Some((2024, 13, 1)),
        ..OfxExportSettings::default()
    };
    assert_eq!(export_ofx(&txs, &hrana), Err(OfxExportError::BadPeriod));
}

// ---------------------------------------------------------------------------
// 7) hodnoty: novela, biele znaky
// ---------------------------------------------------------------------------

/// Novela v `NAME` je chyba riadku v **oboch** tvaroch: `STMTTRN` je one-line
/// blok a DTP konvencia počíta s jedným riadkom (rovnaké rozhodnutie ako
/// QIF export WI 229).
#[test]
fn novela_v_name_je_chyba_riadku_v_oboch_tvaroch() {
    for format in [OfxFormat::Sgml, OfxFormat::Xml] {
        let settings = OfxExportSettings {
            format,
            ..OfxExportSettings::default()
        };
        let report = export_ofx(
            &[tx(1, (2024, 3, 7), 100, "riadok1\nriadok2", "v pohode")],
            &settings,
        )
        .expect("nastavenia sú platné");
        assert_eq!(
            report.records_written, 0,
            "novela záznam nezapíše ({format:?})"
        );
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.errors[0].code, "ofx_export_unsafe_value");
        assert!(report.errors[0].detail.contains("name"));
    }
}

/// Vodiace/koncové biele znaky: export ich **nezmení**, len varuje, a
/// dokazuje, že ich orezáva parser (nie export).
#[test]
fn biely_znak_varovanie_a_parser_oreze() {
    let settings = OfxExportSettings::default();
    let txs = vec![tx(1, (2024, 3, 7), 100, "  hraniace  ", " memo ")];
    let report = export_ofx(&txs, &settings).expect("export prebehne");
    assert_eq!(report.records_written, 1, "biely znak nie je chyba");
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.starts_with("ofx_export_value_whitespace")),
        "orezávanie musí byť povedané: {:?}",
        report.warnings
    );
    let preview = parse_back(&report.ofx, &mirror(&settings));
    assert_eq!(preview.records[0].name, "hraniace", "orezal parser");
    assert_eq!(preview.records[0].memo, "memo");
}

// ---------------------------------------------------------------------------
// 8) nastavenia: kód meny
// ---------------------------------------------------------------------------

/// `CURDEF` je trojznakový písmenový kód (ISO 4217): prázdny kód, krátka
/// dĺžka ani číslice nie sú mena — `ofx_export_bad_currency`.
#[test]
fn currency_zly_kod_je_ofx_export_bad_currency() {
    for bad in ["", "EU", "EUR1", "123", "€€€"] {
        let settings = OfxExportSettings {
            currency: bad.to_string(),
            ..OfxExportSettings::default()
        };
        assert_eq!(
            export_ofx(&[tx(1, (2024, 3, 7), 100, "x", "")], &settings),
            Err(OfxExportError::BadCurrency),
            "kód `{bad}` nesmie prejsť"
        );
    }
    // Platný kód iný než EUR sa píše do CURDEF doslovne.
    let settings = OfxExportSettings {
        currency: "CZK".to_string(),
        ..OfxExportSettings::default()
    };
    let report = export_ofx(&[tx(1, (2024, 3, 7), 100, "x", "")], &settings).expect("CZK je kód");
    assert!(report.ofx.contains("<CURDEF>CZK"));
    let preview = parse_back(&report.ofx, &mirror(&settings));
    assert_eq!(preview.currency.as_deref(), Some("CZK"));
}

// ---------------------------------------------------------------------------
// 9) dátum záznamu
// ---------------------------------------------------------------------------

/// Dátum sa validuje **pred** filtrom aj pred sumou: mesiac 13, 29. 2. v
/// nepriestupnom roku a rok mimo masku `YYYY` sú chyby riadku
/// `ofx_export_bad_date` — export nikdy nevytlačí dátum, ktorý by parser
/// WI 228 prečítal inak, než je mienený.
#[test]
fn zly_datum_zaznamu_je_chyba_riadku() {
    let settings = OfxExportSettings::default();
    let txs = vec![
        tx(1, (2024, 13, 1), 100, "Mesiac 13", ""),
        tx(2, (2025, 2, 29), 100, "29. 2. bez priestupnosti", ""),
        tx(3, (10_000, 1, 1), 100, "Rok mimo YYYY", ""),
        tx(4, (0, 1, 1), 100, "Rok 0", ""),
    ];
    let report = export_ofx(&txs, &settings).expect("nastavenia sú platné");
    assert_eq!(report.records_written, 0);
    assert_eq!(report.errors.len(), 4);
    assert!(report
        .errors
        .iter()
        .all(|e| e.code == "ofx_export_bad_date"));

    // 29. 2. v priestupnom roku naopak prejde a DTP sedí.
    let report =
        export_ofx(&[tx(5, (2024, 2, 29), 100, "Priestupný", "")], &settings).expect("export");
    assert_eq!(report.records_written, 1);
    assert!(
        report.ofx.contains("<DTSTART>20240229000000"),
        "DTP s polnocou"
    );
}

// ---------------------------------------------------------------------------
// 10) hlavička a message set
// ---------------------------------------------------------------------------

/// Hlavička SGML: povinné riadky podľa karty (s UTF-8 deklaráciou, lebo
/// export píše UTF-8 a parser WI 228 neprepráva), a round-trip sa zaobíde bez
/// varovania `ofx_unsupported_msgset` — export píše práve `BANKMSGSRSV1`.
#[test]
fn hlavicka_sgml_format_detekcia_a_ziadny_unsupported_msgset() {
    let settings = OfxExportSettings::default();
    let (report, preview) = round_trip(&[tx(1, (2024, 3, 7), 100, "x", "")], &settings);
    assert!(report.ofx.starts_with(
        "OFXHEADER:100\nDATA:OFXSGML\nVERSION:102\nSECURITY:NONE\nENCODING:UTF-8\nCHARSET:NONE\n\n"
    ));
    assert!(report.ofx.contains("<BANKMSGSRSV1>"));
    assert_eq!(preview.format, OfxFormat::Sgml);
    assert!(
        !preview
            .warnings
            .iter()
            .any(|w| w.contains("ofx_unsupported_msgset")),
        "message set exportu musí byť podporený: {:?}",
        preview.warnings
    );
}

/// `LEDGERBAL`: `BALAMT` = súčet zapísaných sum, `DTASOF` = posledný dátum
/// zápisu; parser číta `BALAMT` tým istým parserom sumy.
#[test]
fn ledgerbal_sucet_a_dtasof_posledny_datum() {
    let settings = OfxExportSettings::default();
    let txs = vec![
        tx(1, (2024, 3, 20), 1_000, "Príjem", ""),
        tx(2, (2024, 3, 5), -250, "Výdaj", ""),
        tx(3, (2024, 3, 15), 300, "Príjem 2", ""),
    ];
    let (report, preview) = round_trip(&txs, &settings);
    assert!(
        report.ofx.contains("<BALAMT>10.50"),
        "súčet 1000-250+300 = 1050 minor units"
    );
    assert!(
        report.ofx.contains("<DTASOF>20240320000000"),
        "DTASOF = posledný dátum"
    );
    assert_eq!(preview.ledger_balance_i64, Some(1_050));
}
