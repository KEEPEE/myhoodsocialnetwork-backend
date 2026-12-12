#![cfg(feature = "module-finance")]
//! **WI 224 (F19, D-136):** testy náhľadu QIF importu — parser, rozdelenia,
//! prevody, náhľad **bez zápisu**. Podklad: doc 1019 §6 (QIF).
//!
//! **Všetky vstupy sú syntetické QIF texty** (rozhodnutie D-136: testy podľa
//! špecifikácie, nie na súboroch exportovaných z MMEX; kód MMEX sa nečítal —
//! clean-room D-104). Žiadny zápis, žiadne ID.

use node::modules::finance_csv::DateFormat;
use node::modules::finance_qif::{preview_qif, QifError, QifSettings, QifType};

fn s(text: &str) -> &[u8] {
    text.as_bytes()
}

/// Nastavenia s daným formátom dátumu; zvyšok default (decimal_sep `.`
/// a mierka 2 — koreň QIF).
fn settings_date(fmt: DateFormat) -> QifSettings {
    QifSettings {
        date_format: fmt,
        ..QifSettings::default()
    }
}

/// Happy path `!Type:Bank`: kódy `D T P M L N`, oba záznamy platné,
/// automatické súčty príjem/výdaj.
#[test]
fn happy_path_bank_kody_dtpmln_a_autosucty() {
    let qif = "!Type:Bank\n\
               D12/31/2025\n\
               T-1250.00\n\
               PPekáreň\n\
               Mpresso\n\
               LJedlo:ranné\n\
               N101\n\
               ^\n\
               D01/02/2026\n\
               T1500.00\n\
               PZamestnávateľ\n\
               LPríjem\n\
               ^\n";
    let p = preview_qif(s(qif), &QifSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.qif_type, QifType::Bank);
    assert_eq!(p.total_records, 2);
    assert_eq!(p.records.len(), 2);
    assert!(p.errors.is_empty(), "žiadne chyby záznamov: {:?}", p.errors);

    let r = &p.records[0];
    assert_eq!((r.record_no, r.year, r.month, r.day), (1, 2025, 12, 31));
    assert_eq!(r.amount_i64, -125000, "T-1250.00 → -125000 minor units");
    assert_eq!(r.category_path.as_deref(), Some("Jedlo:ranné"));
    assert_eq!(r.transfer_account, None, "bežný záznam nie je prevod");
    assert_eq!(r.payee, "Pekáreň");
    assert_eq!(r.memo, "presso");
    assert_eq!(r.number, "101");
    assert!(r.splits.is_empty(), "záznam bez splitu");

    assert_eq!(p.records[1].year, 2026);
    assert_eq!(p.income_total_i64, 150000);
    assert_eq!(p.expense_total_i64, -125000);
}

/// Nulová suma je platná hodnota (D-135): `T0.00` aj `T0` → záznam s sumou 0,
/// ktorý sa do súčtov nepromítne.
#[test]
fn nulova_suma_platny_zaznam_a_nescita_sa() {
    let qif = "!Type:Cash\n\
               D01/05/2026\n\
               T0.00\n\
               LSuhr\n\
               ^\n\
               D01/06/2026\n\
               T0\n\
               LSuhr\n\
               ^\n";
    let p = preview_qif(s(qif), &QifSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.qif_type, QifType::Cash);
    assert_eq!(p.records.len(), 2);
    assert!(p.errors.is_empty(), "{:?}", p.errors);
    assert_eq!(p.records[0].amount_i64, 0);
    assert_eq!(p.records[1].amount_i64, 0);
    assert_eq!(p.income_total_i64, 0, "nula nesmie dvihnúť súčet");
    assert_eq!(p.expense_total_i64, 0);
}

/// Split `S`/`E`: dva páry `S` + `E`, súčet rozdelení sedí s `T`.
#[test]
fn split_s_e_zhoda_s_t() {
    let qif = "!Type:Bank\n\
               D01/05/2026\n\
               T-220.00\n\
               POpen Ticket\n\
               SServices:Postage\n\
               -100.00\n\
               SSundries\n\
               -120.00\n\
               EShoes\n\
               0.00\n\
               ^\n";
    let p = preview_qif(s(qif), &QifSettings::default()).expect("náhľad musí prejsť");
    assert!(p.errors.is_empty(), "{:?}", p.errors);
    let r = &p.records[0];
    assert_eq!(r.amount_i64, -22000);
    assert_eq!(r.splits.len(), 3);
    assert_eq!(r.splits[0].category_path, "Services:Postage");
    assert_eq!(r.splits[0].amount_i64, -10000);
    assert_eq!(r.splits[1].category_path, "Sundries");
    assert_eq!(r.splits[1].amount_i64, -12000);
    assert_eq!(r.splits[2].category_path, "Shoes");
    assert_eq!(r.splits[2].amount_i64, 0);
    assert_eq!(
        p.expense_total_i64, -22000,
        "do súčtu ide T, nie každá čiara"
    );
}

/// Split s nezhodou: `T` sa nerovná súčtu rozdelení → chyba `qif_split_mismatch`
/// a záznam sa vynechá zo súčtov.
#[test]
fn split_nezhoda_suctu_s_t_chyba() {
    let qif = "!Type:Bank\n\
               D01/05/2026\n\
               T-200.00\n\
               SServices:Postage\n\
               -100.00\n\
               SSundries\n\
               -120.00\n\
               EShoes\n\
               0.00\n\
               ^\n";
    let p = preview_qif(s(qif), &QifSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.total_records, 1);
    assert!(p.records.is_empty(), "chybný záznam nepatrí do náhľadu");
    assert_eq!(p.errors.len(), 1);
    assert_eq!(p.errors[0].code, "qif_split_mismatch");
    assert_eq!(p.errors[0].record_no, 1);
    assert!(
        p.errors[0].detail.contains("-22000") && p.errors[0].detail.contains("-20000"),
        "detail musí ukázať súčet aj T: {}",
        p.errors[0].detail
    );
    assert_eq!(p.income_total_i64, 0);
    assert_eq!(p.expense_total_i64, 0, "chybný záznam sa nesčítava");
}

/// Rozdelenie bez sumy na ďalšom riadku → `qif_split_missing_amount`
/// (zámerná prísnosť: zvyšok **nedopočítavame**).
#[test]
fn split_e_bez_sumy_chyba() {
    let qif = "!Type:Bank\n\
               D01/05/2026\n\
               T-220.00\n\
               SServices\n\
               -100.00\n\
               EShoes\n\
               ^\n";
    let p = preview_qif(s(qif), &QifSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.errors.len(), 1);
    assert_eq!(p.errors[0].code, "qif_split_missing_amount");
    assert!(p.records.is_empty());
}

/// Viacriadkový split `$`: pár je už na riadku `$` a ďalšie riadky majú tvar
/// `kategória:suma` (bez kódového písmena).
#[test]
fn split_dolar_viacriadkovy() {
    let qif = "!Type:Bank\n\
               D01/05/2026\n\
               T-220.00\n\
               $Services:Postage:-100.00\n\
               Sundries:-120.00\n\
               Shoes:-0.00\n\
               ^\n";
    let p = preview_qif(s(qif), &QifSettings::default()).expect("náhľad musí prejsť");
    assert!(p.errors.is_empty(), "{:?}", p.errors);
    let r = &p.records[0];
    assert_eq!(
        r.splits.len(),
        3,
        "blok `$` musel spotrebovať všetky tri páry"
    );
    assert_eq!(r.splits[0].category_path, "Services:Postage");
    assert_eq!(r.splits[1].category_path, "Sundries");
    assert_eq!(r.splits[2].category_path, "Shoes");
    assert_eq!(r.splits[2].amount_i64, 0);
    assert_eq!(r.amount_i64, -22000);
    assert!(
        !p.warnings.iter().any(|w| w.starts_with("qif_unknown_line")),
        "riadky bloku `$` nesmú byť brané ako neznámy kód: {:?}",
        p.warnings
    );
}

/// Prevod `L[Názov účtu]` → `transfer_account` Some, `category_path` None.
#[test]
fn prevod_hranate_zatvorky_transfer_account() {
    let qif = "!Type:Bank\n\
               D01/05/2026\n\
               T-500.00\n\
               L[Daňový]\n\
               Pprevod\n\
               ^\n";
    let p = preview_qif(s(qif), &QifSettings::default()).expect("náhľad musí prejsť");
    assert!(p.errors.is_empty(), "{:?}", p.errors);
    let r = &p.records[0];
    assert_eq!(r.transfer_account.as_deref(), Some("Daňový"));
    assert_eq!(r.category_path, None, "prevod nemá kategóriu");
    assert_eq!(r.amount_i64, -50000);
}

/// Dátumové formáty cez zdieľaný `DateFormat` z CSV rezu (WI 222).
#[test]
fn datumove_formaty_mdy_dmy_ymd_zdielany_format() {
    let cases: [(&str, DateFormat); 3] = [
        ("12/31/2025", DateFormat::Mdy),
        ("31.12.2025", DateFormat::Dmy),
        ("2025-12-31", DateFormat::Ymd),
    ];
    for (date, fmt) in cases {
        let qif = format!("!Type:Bank\nD{date}\nT10.00\nLFoo\n^\n");
        let p = preview_qif(s(&qif), &settings_date(fmt))
            .unwrap_or_else(|e| panic!("{fmt:?} / {date}: náhľad musí prejsť, prišlo {e}"));
        assert!(p.errors.is_empty(), "{fmt:?} / {date}: {:?}", p.errors);
        assert_eq!(
            (p.records[0].year, p.records[0].month, p.records[0].day),
            (2025, 12, 31),
            "formát {fmt:?} musí dať 2025-12-31"
        );
    }
    // rovnaký dátum v nesprávnom formáte je chyba záznamu, nie tichá zámena
    let qif = "!Type:Bank\nD2025-12-31\nT10.00\nLFoo\n^\n";
    let p = preview_qif(s(qif), &QifSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.errors.len(), 1);
    assert_eq!(p.errors[0].code, "qif_bad_date");
}

/// `!Type:` mimo uzavretej trojice je menovitá chyba, nie tichý default.
#[test]
fn neznamy_type_menovito_zlyha() {
    let qif = "!Type:InvStmt\nD01/05/2026\nT10.00\nLFoo\n^\n";
    let e = preview_qif(s(qif), &QifSettings::default()).expect_err("InvStmt musí zlyhať");
    assert_eq!(
        e,
        QifError::UnsupportedType {
            value: "InvStmt".to_string()
        },
        "{e}"
    );
    assert!(e.to_string().starts_with("qif_unsupported_type"));
}

/// Chýbajúca úvodná riadka `!Type:` je menovitá chyba.
#[test]
fn chybajuci_type_zlyha() {
    let qif = "D01/05/2026\nT10.00\nLFoo\n^\n";
    let e = preview_qif(s(qif), &QifSettings::default()).expect_err("bez `!Type:` musí zlyhať");
    assert_eq!(e, QifError::NoType, "{e}");
    assert!(e.to_string().starts_with("qif_no_type"));

    // prázdny vstup je samostatná chyba
    let e =
        preview_qif(s("   \n\n"), &QifSettings::default()).expect_err("prázdny vstup musí zlyhať");
    assert_eq!(e, QifError::Empty, "{e}");
}

/// Mierka meny je parameter (D-135): scale 0 → `T100` = 100,
/// scale 3 → `T1.234` = 1234.
#[test]
fn mierka_meny_0_a_3() {
    let qif = "!Type:Bank\nD01/05/2026\nT100\nLFoo\n^\n";
    let settings = QifSettings {
        currency_scale: 0,
        ..QifSettings::default()
    };
    let p = preview_qif(s(qif), &settings).expect("scale 0 musí prejsť");
    assert_eq!(p.records[0].amount_i64, 100, "scale 0: 100 minor = 100");

    let qif = "!Type:Bank\nD01/05/2026\nT1.234\nLFoo\n^\n";
    let settings = QifSettings {
        currency_scale: 3,
        ..QifSettings::default()
    };
    let p = preview_qif(s(qif), &settings).expect("scale 3 musí prejsť");
    assert_eq!(p.records[0].amount_i64, 1234, "scale 3: 1.234 → 1234");
}

/// D-135: mierka mimo rozsahu 0..=4 = menovitá `qif_bad_scale` (nie tichý
/// clamp ani default).
#[test]
fn mierka_mimo_rozsahu_menovito_zlyha() {
    let qif = "!Type:Bank\nD01/05/2026\nT1.00\nLFoo\n^\n";
    let settings = QifSettings {
        currency_scale: 9,
        ..QifSettings::default()
    };
    let e = preview_qif(s(qif), &settings).expect_err("scale 9 musí zlyhať");
    assert_eq!(e, QifError::BadScale { value: 9 }, "{e}");
    assert!(e.to_string().starts_with("qif_bad_scale"));
}

/// Per-záznamové chyby sa zbierajú a záznamy sa vynechávajú zo súčtov:
/// zlý dátum, kategória aj prevod naraz, split bez `T`.
#[test]
fn per_zaznamove_chyby_zber_a_vynechane_sucty() {
    let qif = "!Type:Bank\n\
               D13/45/2026\n\
               T1.00\n\
               LFoo\n\
               ^\n\
               D01/05/2026\n\
               T-2.00\n\
               LFood\n\
               L[Danchovy]\n\
               ^\n\
               D01/06/2026\n\
               SJedlo\n\
               -5.00\n\
               ^\n\
               D01/07/2026\n\
               T7.00\n\
               LOk\n\
               ^\n";
    let p = preview_qif(s(qif), &QifSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.total_records, 4);
    assert_eq!(p.records.len(), 1, "len posledný záznam je platný");
    assert_eq!(p.records[0].record_no, 4);
    let codes: Vec<&str> = p.errors.iter().map(|e| e.code).collect();
    assert_eq!(
        codes,
        vec![
            "qif_bad_date",
            "qif_category_and_transfer",
            "qif_split_without_total"
        ]
    );
    assert_eq!(p.errors[0].record_no, 1);
    assert_eq!(p.errors[2].record_no, 3);
    assert_eq!(p.income_total_i64, 700, "chybné záznamy sa nesčítavajú");
    assert_eq!(p.expense_total_i64, 0);
}

/// Záznam bez dátumu je samostatná chyba oproti zlému formátu.
#[test]
fn zaznam_bez_datumu_qif_missing_date() {
    let qif = "!Type:Bank\nT10.00\nLFoo\n^\n";
    let p = preview_qif(s(qif), &QifSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.errors.len(), 1);
    assert_eq!(p.errors[0].code, "qif_missing_date");
    assert!(p.records.is_empty());
}

/// Strop záznamov je štrukturálna chyba (preview nesmie sežrať megasúbor).
#[test]
fn strop_zaznamov_qif_too_many_records() {
    let qif = "!Type:Bank\n\
               D01/05/2026\nT1.00\nLA\n^\n\
               D01/06/2026\nT2.00\nLB\n^\n\
               D01/07/2026\nT3.00\nLC\n^\n";
    let settings = QifSettings {
        max_records: 2,
        ..QifSettings::default()
    };
    let e = preview_qif(s(qif), &settings).expect_err("3 > limit 2 musí zlyhať");
    assert_eq!(e, QifError::TooManyRecords { limit: 2 }, "{e}");
    assert!(e.to_string().starts_with("qif_too_many_records"));

    // limit presne počtu záznamov je v poriadku
    let settings = QifSettings {
        max_records: 3,
        ..QifSettings::default()
    };
    let p = preview_qif(s(qif), &settings).expect("limit 3 musí prejsť");
    assert_eq!(p.total_records, 3);
}

/// Prázdne záznamy (`^` za `^`) sa preskočia; `!Account:` riadok varuje.
#[test]
fn prazdne_zaznamy_preskocia_a_hlavicka_varuje() {
    let qif = "!Type:Bank\n\
               !Account:Daňový\n\
               ^\n\
               ^\n\
               D01/05/2026\n\
               T10.00\n\
               LFood\n\
               ^\n";
    let p = preview_qif(s(qif), &QifSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.total_records, 1, "prázdne bloky nie sú záznam");
    assert_eq!(p.records.len(), 1);
    assert_eq!(p.records[0].record_no, 1);
    assert!(p.errors.is_empty(), "{:?}", p.errors);
    assert!(
        p.warnings
            .iter()
            .any(|w| w.starts_with("qif_header_ignored") && w.contains("!Account:")),
        "`!Account:` musí varovať: {:?}",
        p.warnings
    );
}

/// Neznámy kód riadku je varovanie, nie chyba — záznam sa spracuje.
#[test]
fn neznamy_kod_riadku_varovanie_zaznam_spracovany() {
    let qif = "!Type:Bank\n\
               D01/05/2026\n\
               T10.00\n\
               LFood\n\
               Xfoo\n\
               ^\n";
    let p = preview_qif(s(qif), &QifSettings::default()).expect("náhľad musí prejsť");
    assert!(p.errors.is_empty(), "{:?}", p.errors);
    assert_eq!(p.records.len(), 1);
    assert_eq!(p.records[0].amount_i64, 1000);
    assert!(
        p.warnings
            .iter()
            .any(|w| w.starts_with("qif_unknown_line") && w.contains("Xfoo")),
        "neznámy kód musí varovať: {:?}",
        p.warnings
    );
}

/// BOM sa strpýva, CRLF sa toleruje; záznam na konci súboru bez `^` platí.
#[test]
fn bom_crlf_a_posledny_zaznam_bez_voditka() {
    let qif = "\u{feff}!Type:CCard\r\nD01/05/2026\r\nT-40.00\r\nLJedlo\r\n^\r\nD01/06/2026\r\nT5.00\r\nLPríjem\r\n";
    let p = preview_qif(s(qif), &QifSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.qif_type, QifType::CCard);
    assert_eq!(p.total_records, 2, "posledný blok bez `^` je záznam");
    assert!(p.errors.is_empty(), "{:?}", p.errors);
    assert_eq!(p.records[1].year, 2026);
    assert_eq!(p.income_total_i64, 500);
    assert_eq!(p.expense_total_i64, -4000);
}

/// Druhá `!Type:` v súbore = `qif_multi_type` (QIF má jeden typ na súbor).
#[test]
fn druhy_type_qif_multi_type() {
    let qif = "!Type:Bank\nD01/05/2026\nT1.00\nLFoo\n^\n!Type:Cash\nD01/06/2026\nT2.00\nLBar\n^\n";
    let e = preview_qif(s(qif), &QifSettings::default()).expect_err("dva typy musia zlyhať");
    assert_eq!(e, QifError::MultiType, "{e}");
    assert!(e.to_string().starts_with("qif_multi_type"));
}

/// Neplatné UTF-8 je menovitá chyba — kódovanie sa v tomto reze neprepráva.
#[test]
fn neplatne_utf8_qif_not_utf8() {
    let mut bytes: Vec<u8> = b"!Type:Bank\r\nD01/05/2026\r\nT1.00\r\nL".to_vec();
    bytes.push(0xFF);
    bytes.extend_from_slice(b"Food\r\n^\r\n");
    let e = preview_qif(&bytes, &QifSettings::default()).expect_err("neplatná UTF-8 musí zlyhať");
    assert_eq!(e, QifError::NotUtf8, "{e}");
    assert!(e.to_string().starts_with("qif_not_utf8"));
}

/// Uzavretá trojica typov: `QifType::parse` + `as_str` + náhľad s Cash/CCard.
#[test]
fn uzavreta_trojica_typov() {
    for (value, expected) in [
        ("Bank", QifType::Bank),
        ("Cash", QifType::Cash),
        ("CCard", QifType::CCard),
    ] {
        assert_eq!(QifType::parse(value).unwrap(), expected);
        assert_eq!(
            expected.as_str(),
            value,
            "as_str musí vrátiť kanonický zápis"
        );
        let qif = format!("!Type:{value}\nD01/05/2026\nT1.00\nLFoo\n^\n");
        let p = preview_qif(s(&qif), &QifSettings::default()).expect("náhľad musí prejsť");
        assert_eq!(p.qif_type, expected);
    }
    assert_eq!(
        QifType::parse("Bank ").unwrap_err(),
        QifError::UnsupportedType {
            value: "Bank ".to_string()
        },
        "`QifType::parse` je presný — orezáva hodnotu volajúci (`preview_qif`)"
    );
}
