#![cfg(feature = "module-finance")]
//! **WI 222 (F19, D-134):** testy náhľadu CSV importu — parser, mapovanie,
//! preview bez zápisu. Podklad: doc 1019 §6 (MMEX-kompatibilné CSV).
//!
//! **Všetky vstupy sú syntetické** (rozhodnutie D-134: testy na syntetických
//! CSV podľa špecifikácie, nie na súboroch z MMEX). Žiadny zápis, žiadne ID.

use node::modules::finance_csv::{
    parse_amount_i64, parse_csv, preview_csv, AmountError, ColumnMap, CsvError, CsvSettings,
    DateFormat, MapError, PreviewError,
};

fn s(text: &str) -> &[u8] {
    text.as_bytes()
}

fn settings_semicolon_comma() -> CsvSettings {
    CsvSettings {
        delimiter: Some(';'),
        decimal_sep: ',',
        ..CsvSettings::default()
    }
}

/// 1) Happy path: slovenské hlavičky, `;`, desatinná čiarka, `Suma` (+/−),
///
///   stĺpec „Nepoužiť“ ignorovaný s varovaním.
#[test]
fn happy_path_auto_mapovanie_slovenske_glavicky() {
    let csv = "Dátum;Príjemca;Suma;Kategória;Poznámky;Nepoužiť\n\
               2026-01-05;Pekáreň;-12,50;Jedlo:ranné;presso;1\n\
               2026-01-06;Zamestnávateľ;1.500,00;Príjem;mzda;2\n";
    let p = preview_csv(s(csv), &settings_semicolon_comma(), None).expect("náhľad musí prejsť");
    assert_eq!(p.total_rows, 2);
    assert_eq!(p.rows.len(), 2);
    assert_eq!(
        p.rows[0].amount_i64, -1250,
        "Suma -12,50 → -1250 minor units"
    );
    assert_eq!(
        p.rows[0].category_path,
        vec!["Jedlo".to_string(), "ranné".to_string()]
    );
    assert_eq!(
        p.rows[1].amount_i64, 150000,
        "1.500,00 → 150000 (grupovanie . pri desatinnom znaku ,)"
    );
    assert_eq!(p.income_total_i64, 150000);
    assert_eq!(p.expense_total_i64, -1250);
    assert!(
        p.warnings
            .iter()
            .any(|w| w.starts_with("ignored_column") && w.contains("Nepoužiť")),
        "stĺpec „Nepoužiť“ musí byť ignorovaný s varovaním: {:?}",
        p.warnings
    );
    assert!(p.errors.is_empty(), "žiadne chyby riadkov: {:?}", p.errors);
}

/// 2) Citované bunky: oddeľovač + novela + zdvojená úvodzovka vnútri poľa.
#[test]
fn citovane_bunky_obsahuju_oddelovac_novelu_a_uvodzovku() {
    let csv = "Dátum,Suma,Kategória,Príjemca\n\
               2026-01-05,\"12.00\",\"A:B\",\"\"\"Pekáreň\"\" s,.r.o.\"\n\
               2026-01-06,\"3.00\",\"C\",\"riadok1\nriadok2\"\n";
    let p = preview_csv(s(csv), &CsvSettings::default(), None).expect("náhľad musí prejsť");
    assert_eq!(p.rows.len(), 2);
    assert_eq!(p.rows[0].payee, "\"Pekáreň\" s,.r.o.");
    assert_eq!(p.rows[1].payee, "riadok1\nriadok2");
    // multi-line bunka: druhý záznam začína na fyzickom riadku 3, ale jeho
    // bunka obsahuje novelu → celkový fyzický súčet sedí v row_no
    assert_eq!(p.rows[1].row_no, 3, "riadok začína na fyzickej linii 3");
}

/// 3) BOM na začiatku sa strpýva, CRLF novely fungujú.
#[test]
fn bom_a_crlf() {
    let mut bytes: Vec<u8> = vec![0xEF, 0xBB, 0xBF];
    bytes.extend_from_slice("Dátum;Suma;Kategória\r\n2026-01-05;10,00;A\r\n".as_bytes());
    let p = preview_csv(&bytes, &settings_semicolon_comma(), None).expect("BOM+CRLF musí prejsť");
    assert_eq!(p.rows.len(), 1);
    assert_eq!(p.rows[0].amount_i64, 1000);
}

/// 4) Detekcia oddeľovača: TAB bez explicitného nastavenia.
#[test]
fn detekcia_oddelovaca_tab() {
    let csv = "Dátum\tSuma\tKategória\n2026-01-05\t10.00\tA\n";
    let (rows, delim) = parse_csv(s(csv), &CsvSettings::default()).expect("detekcia musí prejsť");
    assert_eq!(delim, '\t');
    assert_eq!(rows.len(), 2);
}

/// 5) Menovité chyby: csv_empty, csv_no_header, csv_bad_quote, csv_not_utf8.
#[test]
fn menovite_chyby_parsera() {
    let e =
        preview_csv(s(""), &CsvSettings::default(), None).expect_err("prázdny vstup musí zlyhať");
    assert!(matches!(e, PreviewError::Csv(CsvError::Empty)), "{e}");

    let e = preview_csv(s(",,,\n"), &CsvSettings::default(), None)
        .expect_err("prázdna hlavička musí zlyhať");
    assert!(matches!(e, PreviewError::Csv(CsvError::NoHeader)), "{e}");

    let e = preview_csv(
        s("Dátum,Suma,Kategória\n2026-01-05,\"10.00,A\n"),
        &CsvSettings::default(),
        None,
    )
    .expect_err("neuzavretá úvodzovka musí zlyhať");
    assert!(
        matches!(e, PreviewError::Csv(CsvError::BadQuote { row_no: 2 })),
        "{e}"
    );

    let bad_utf8: &[u8] = &[0xFF, 0xFE, b';', b'\n'];
    let e = preview_csv(bad_utf8, &settings_semicolon_comma(), None)
        .expect_err("neplatná UTF-8 musí zlyhať");
    assert!(matches!(e, PreviewError::Csv(CsvError::NotUtf8)), "{e}");
}

/// 6) csv_too_many_columns: riadok s viac bunkami než hlavička (číslo riadku v chybe).
#[test]
fn prilis_stlpcov_v_riadku() {
    let csv = "Dátum,Suma,Kategória\n2026-01-05,10.00,A,extra\n";
    let e =
        preview_csv(s(csv), &CsvSettings::default(), None).expect_err("riadok navyše musí zlyhať");
    match e {
        PreviewError::Csv(CsvError::TooManyColumns {
            row_no,
            expected,
            got,
        }) => assert_eq!((row_no, expected, got), (2, 3, 4)),
        other => panic!("očakával som TooManyColumns, prišlo: {other}"),
    }
}

/// 7) csv_too_many_rows: strop dátových riadkov.
#[test]
fn strop_riadkov() {
    let csv = "Dátum,Suma,Kategória\n2026-01-05,1.00,A\n2026-01-06,2.00,B\n";
    let settings = CsvSettings {
        max_rows: 1,
        ..CsvSettings::default()
    };
    let e = preview_csv(s(csv), &settings, None).expect_err("limit musí zlyhať");
    assert!(
        matches!(e, PreviewError::Csv(CsvError::TooManyRows { limit: 1 })),
        "{e}"
    );
}

/// 8) Mapovanie: neznámy stĺpec a `UDF:` → varovania, nie chyby.
#[test]
fn neznamy_stlpec_a_udf_iba_varuju() {
    let csv = "Dátum,Suma,Kategória,Farba,UDF:7\n2026-01-05,10.00,A,red,x\n";
    let p = preview_csv(s(csv), &CsvSettings::default(), None).expect("mapovanie musí prejsť");
    assert!(
        p.warnings.iter().any(|w| w.starts_with("ignored_color")),
        "{:?}",
        p.warnings
    );
    assert!(
        p.warnings.iter().any(|w| w.starts_with("ignored_udf")),
        "{:?}",
        p.warnings
    );
}

/// 9) Mapovanie: dva stĺpce `Suma` → map_duplicate_field.
#[test]
fn duplicitne_pole_mapovania() {
    let csv = "Dátum,Suma,Kategória,Suma\n2026-01-05,10.00,A,20.00\n";
    let e = preview_csv(s(csv), &CsvSettings::default(), None)
        .expect_err("duplicitné pole musí zlyhať");
    assert!(
        matches!(
            e,
            PreviewError::Map(MapError::DuplicateField {
                field: "amount",
                ..
            })
        ),
        "{e}"
    );
}

/// 10) Mapovanie: chýba kategória → map_missing_field; `Suma`+`Výber` → map_conflict.
#[test]
fn chyby_povinneho_pola_a_rezimu_sumy() {
    let csv = "Dátum,Suma,Príjemca\n2026-01-05,10.00,X\n";
    let e = preview_csv(s(csv), &CsvSettings::default(), None)
        .expect_err("chýbajúca kategória musí zlyhať");
    assert!(
        matches!(e, PreviewError::Map(MapError::MissingField { .. })),
        "{e}"
    );

    let csv = "Dátum,Suma,Výber,Kategória\n2026-01-05,10.00,5.00,A\n";
    let e = preview_csv(s(csv), &CsvSettings::default(), None)
        .expect_err("dva režimy sumy musia zlyhať");
    assert!(
        matches!(e, PreviewError::Map(MapError::AmountModeConflict)),
        "{e}"
    );
}

/// 11) Explicitné mapovanie: stĺpec, ktorý tokenová tabuľka nepozná, klient
///
///   menuje sám; neznáme pole → map_unknown_field.
#[test]
fn explicitne_mapovanie_a_nezname_pole() {
    let csv = "Dátum,Hodnota,Kategória\n2026-01-05,10.00,A\n";
    let maps = [ColumnMap {
        column: "Hodnota".to_string(),
        field: "amount".to_string(),
    }];
    let p =
        preview_csv(s(csv), &CsvSettings::default(), Some(&maps)).expect("explicit musí prejsť");
    assert_eq!(p.rows[0].amount_i64, 1000);

    let e = preview_csv(
        s(csv),
        &CsvSettings::default(),
        Some(&[ColumnMap {
            column: "Hodnota".to_string(),
            field: "peniaze".to_string(),
        }]),
    )
    .expect_err("neznáme pole musí zlyhať");
    assert!(
        matches!(e, PreviewError::Map(MapError::UnknownField { .. })),
        "{e}"
    );
}

/// 12) Sumy: i64 minor units, grupovanie, presnosť, overflow — nikdy f64.
#[test]
fn sumy_i64_grupovanie_presnost_overflow() {
    assert_eq!(parse_amount_i64("12.34", '.', 2).unwrap(), 1234);
    assert_eq!(parse_amount_i64("12,34", ',', 2).unwrap(), 1234);
    assert_eq!(parse_amount_i64("1,234,567.89", '.', 2).unwrap(), 123456789);
    assert_eq!(parse_amount_i64("-5", '.', 2).unwrap(), -500);
    assert_eq!(parse_amount_i64("+5.5", '.', 2).unwrap(), 550);
    assert_eq!(parse_amount_i64(".5", '.', 2).unwrap(), 50);
    assert_eq!(
        parse_amount_i64("1,2345.67", '.', 2).unwrap_err(),
        AmountError::Grouping
    );
    assert_eq!(
        parse_amount_i64("1.234", '.', 2).unwrap_err(),
        AmountError::Precision
    );
    assert_eq!(
        parse_amount_i64("123456789012345678901234567.00", '.', 2).unwrap_err(),
        AmountError::Overflow
    );
    assert_eq!(parse_amount_i64("", '.', 2).unwrap_err(), AmountError::Empty);
    // „12,34“ pri desatinnom bode = grupovací znak → grupa „34“ nie je 3 číslice
    assert_eq!(
        parse_amount_i64("12,34", '.', 2).unwrap_err(),
        AmountError::Grouping
    );
}

/// 13) Výber/Vklad: kladná hodnota → kanonický sign; oba naraz → chyba riadku;
///
///   invert_sign otočí naposledy.
#[test]
fn vyber_vklad_sign_a_invert() {
    let csv = "Dátum,Výber,Vklad,Kategória\n2026-01-05,10.00,,A\n2026-01-06,,5.50,B\n";
    let p = preview_csv(s(csv), &CsvSettings::default(), None).expect("musí prejsť");
    assert_eq!(p.rows[0].amount_i64, -1000, "Výber 10.00 → -1000");
    assert_eq!(p.rows[1].amount_i64, 550, "Vklad 5.50 → +550");

    let csv = "Dátum,Výber,Vklad,Kategória\n2026-01-05,10.00,5.00,A\n";
    let p =
        preview_csv(s(csv), &CsvSettings::default(), None).expect("náhľad prejde s chybou riadku");
    assert_eq!(p.errors.len(), 1);
    assert_eq!(p.errors[0].code, "csv_row_conflict");
    assert_eq!(p.errors[0].row_no, 2);

    let csv = "Dátum,Výber,Kategória\n2026-01-05,10.00,A\n";
    let settings = CsvSettings {
        invert_sign: true,
        ..CsvSettings::default()
    };
    let p = preview_csv(s(csv), &settings, None).expect("invert musí prejsť");
    assert_eq!(
        p.rows[0].amount_i64, 1000,
        "invert_sign otočí Výber na kladné"
    );
}

/// 14) Dátumy: všetky tri masky + priestupný rok + zamietnutie 31.02.
#[test]
fn datumy_masky_a_priestupny_rok() {
    assert_eq!(
        parse_date_via(DateFormat::Ymd, "2024-02-29"),
        Ok((2024, 2, 29))
    );
    assert_eq!(
        parse_date_via(DateFormat::Dmy, "29.02.2024"),
        Ok((2024, 2, 29))
    );
    assert_eq!(
        parse_date_via(DateFormat::Mdy, "02/29/2024"),
        Ok((2024, 2, 29))
    );
    assert!(
        parse_date_via(DateFormat::Ymd, "2026-02-29").is_err(),
        "2026 nie je priestupný"
    );
    assert!(parse_date_via(DateFormat::Dmy, "31.02.2024").is_err());
    assert!(
        parse_date_via(DateFormat::Dmy, "1.13.2024").is_err(),
        "mesiac mimo"
    );
    assert_eq!(
        DateFormat::parse("DD-MM-YYYY"),
        Err(CsvError::BadDateFormat {
            value: "DD-MM-YYYY".to_string()
        })
    );
}

/// Pomocné: parse_date cez preview by zbytočne narastal; volíme priamo funkciu.
fn parse_date_via(fmt: DateFormat, text: &str) -> Result<(i64, u32, u32), ()> {
    node::modules::finance_csv::parse_date(text, fmt).map_err(|_| ())
}

/// 15) Per-riadkové chyby (zlý dátum, prázdna kategória) sa zbierajú s číslom
///
///   riadku a sčítavajú sa len platné riadky.
#[test]
fn per_riadkove_chyby_sa_zbieraju() {
    let csv = "Dátum,Suma,Kategória\n\
               2026-01-05,10.00,A\n\
               31.02.2024,20.00,B\n\
               2026-01-07,30.00,\n";
    let p = preview_csv(s(csv), &CsvSettings::default(), None).expect("náhľad prejde s chybami");
    assert_eq!(p.rows.len(), 1);
    assert_eq!(p.income_total_i64, 1000);
    assert_eq!(p.errors.len(), 2);
    assert_eq!(p.errors[0].code, "csv_bad_date");
    assert_eq!(p.errors[0].row_no, 3);
    assert_eq!(p.errors[1].code, "csv_missing_category");
    assert_eq!(p.errors[1].row_no, 4);
}

/// 16) Duplikáty v rámci súboru (MMEX 1.9.2): varovanie s číslami riadkov,
///
///   nie chyba; sčítavajú sa obe (rozhodnutie karty).
#[test]
fn duplikaty_varuju_nie_chybuju() {
    let csv = "Dátum,Suma,Kategória,Príjemca,Poznámky\n\
               2026-01-05,10.00,A,X,pozn\n\
               2026-01-06,20.00,B,Y,ina\n\
               2026-01-05,10.00,A,X,pozn\n";
    let p = preview_csv(s(csv), &CsvSettings::default(), None).expect("musí prejsť");
    assert_eq!(p.rows.len(), 3);
    assert_eq!(
        p.income_total_i64, 4000,
        "duplikát sa sčítava — rozhoduje človek v náhľade"
    );
    let dup = p.warnings.iter().find(|w| w.starts_with("duplicate_row"));
    assert!(
        dup.is_some(),
        "musí byť varovanie duplicate_row: {:?}",
        p.warnings
    );
    let dup = dup.unwrap();
    assert!(
        dup.contains("2") && dup.contains("4"),
        "čísla riadkov 2 a 4: {dup}"
    );
}

/// 17) `header_rows` (doc 1019 §6 „počet riadkov hlavičky“): komentáre pred
///
///   hlavičkou sa preskočia.
#[test]
fn header_rows_preskocene() {
    let csv = "export z MMEX;generované 2026\n\nDátum,Suma,Kategória\n2026-01-05,10.00,A\n";
    // oddeľovač explicitný: prvého riadka (komentár) sa nedotkneme detekciou
    let settings = CsvSettings {
        delimiter: Some(','),
        header_rows: 1,
        ..CsvSettings::default()
    };
    let p = preview_csv(s(csv), &settings, None).expect("musí prejsť");
    assert_eq!(p.rows.len(), 1);
    assert_eq!(p.rows[0].amount_i64, 1000);
}

/// 18) Prázdne riadky sa preskakujú a nepočítajú sa ako dátové.
#[test]
fn prazdne_riadky_sa_preskakuju() {
    let csv = "Dátum,Suma,Kategória\n2026-01-05,10.00,A\n\n2026-01-06,20.00,B\n";
    let p = preview_csv(s(csv), &CsvSettings::default(), None).expect("musí prejsť");
    assert_eq!(p.total_rows, 2);
    assert_eq!(p.rows.len(), 2);
}

/// 19) D-135: nulová suma je platná hodnota, nie chyba („0“, „0.00“, „-0.00“
///
///   → 0; v náhľade riadok s nulou prejde a nesčíta sa).
#[test]
fn nulova_suma_plati() {
    assert_eq!(parse_amount_i64("0", '.', 2).unwrap(), 0);
    assert_eq!(parse_amount_i64("0.00", '.', 2).unwrap(), 0);
    assert_eq!(parse_amount_i64("-0.00", '.', 2).unwrap(), 0);
    assert_eq!(parse_amount_i64("0", ',', 0).unwrap(), 0);
    let csv = "Dátum,Suma,Kategória\n2026-01-05,0.00,A\n2026-01-06,-0.00,B\n";
    let p = preview_csv(s(csv), &CsvSettings::default(), None).expect("nula nesmie zlyhať");
    assert_eq!(
        p.rows.len(),
        2,
        "riadky s nulovou sumou sú platné: {:?}",
        p.errors
    );
    assert_eq!(p.rows[0].amount_i64, 0);
    assert_eq!(p.income_total_i64, 0);
    assert_eq!(p.expense_total_i64, 0);
}

/// 20) D-135: mierka meny je parameter, nie tichá konštanta — scale 0 (JPY),
///
///   scale 3/4 (BHD atď.), prekročenie = csv_amount_precision.
#[test]
fn mierka_meny_nie_ticha_constanta() {
    assert_eq!(
        parse_amount_i64("100", '.', 0).unwrap(),
        100,
        "scale 0: 100 minor = 100"
    );
    assert_eq!(
        parse_amount_i64("100.5", '.', 0).unwrap_err(),
        AmountError::Precision,
        "scale 0 nesmie prijať desatiny"
    );
    assert_eq!(parse_amount_i64("1.234", '.', 3).unwrap(), 1234);
    assert_eq!(parse_amount_i64("1.2345", '.', 4).unwrap(), 12345);
    assert_eq!(
        parse_amount_i64("1.2345", '.', 3).unwrap_err(),
        AmountError::Precision
    );
    // náhľad s scale 0: „100“ → 100 minor units
    let csv = "Dátum,Suma,Kategória\n2026-01-05,100,A\n";
    let settings = CsvSettings {
        currency_scale: 0,
        ..CsvSettings::default()
    };
    let p = preview_csv(s(csv), &settings, None).expect("scale 0 musí prejsť");
    assert_eq!(p.rows[0].amount_i64, 100);
}

/// 21) D-135: mierka mimo rozsahu 0..=4 = menovitá csv_bad_scale (nie tichý
///
///   clamp ani default).
#[test]
fn mierka_mimo_rozsahu_menovito_zlyha() {
    let csv = "Dátum,Suma,Kategória\n2026-01-05,1.00,A\n";
    let settings = CsvSettings {
        currency_scale: 9,
        ..CsvSettings::default()
    };
    let e = preview_csv(s(csv), &settings, None).expect_err("scale 9 musí zlyhať");
    assert!(
        matches!(e, PreviewError::Csv(CsvError::BadScale { value: 9 })),
        "{e}"
    );
}
