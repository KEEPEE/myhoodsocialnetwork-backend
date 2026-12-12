#![cfg(feature = "module-finance")]
//! **WI 225 (F19, D-136):** testy exportu knižných transakcií do CSV textu
//! (MMEX štýl, doc 1019 §6) — náhľad bez zápisu.
//!
//! **Všetky vstupy sú syntetické `ExportTx`** (rozhodnutie D-136: testy podľa
//! špecifikácie, nie na súboroch exportovaných z MMEX; kód MMEX sa nečítal —
//! clean-room D-104). Výstup testov prevažne **parsujeme parserom WI 222**
//! (`finance_csv::parse_csv`), takže export je overený tou istou cestou, akou
//! ho bude čítať import.
//!
//! **WI 240 (D-140)** mení formát exportu: pribudol stĺpec `Číslo`/`Number`
//! na koniec základného bloka (N-3) a export varuje
//! `csv_export_value_whitespace` (N-4). Testy, ktoré pinujú hlavičku a počet
//! stĺpcov, sú preto prepsané — `Číslo` je ôsmy stĺpec a voliteľné `Tagy` a
//! `UDF:<id>` ostávajú za ním.

use node::modules::finance_amount::format_amount_i64;
use node::modules::finance_csv::{parse_amount_i64, parse_csv, CsvSettings, DateFormat};
use node::modules::finance_csv_export::{export_csv, ExportError, ExportSettings, ExportTx};

/// Syntetický záznam: dátum, suma so znamienkom, kategória; zvyšok default.
fn tx(
    source_id: i64,
    year: i64,
    month: u32,
    day: u32,
    amount_i64: i64,
    category: &str,
) -> ExportTx {
    ExportTx {
        source_id,
        year,
        month,
        day,
        amount_i64,
        category_path: category.to_string(),
        ..ExportTx::default()
    }
}

/// Rozparsovaný výstup exportu: riadky buniek (riadok 0 = hlavička).
/// Používame parser WI 222 — export musí byť čitateľný tým istým kódom.
fn cells_of(csv: &str, delimiter: char) -> Vec<Vec<String>> {
    let settings = CsvSettings {
        delimiter: Some(delimiter),
        ..CsvSettings::default()
    };
    let (rows, _detected) =
        parse_csv(csv.as_bytes(), &settings).expect("export musí prečítať parser WI 222");
    rows.into_iter().map(|r| r.cells).collect()
}

/// Happy path: slovenská hlavička, `Withdrawal`/`Deposit` podľa znamienka,
/// suma **kladná**, dátum `YYYY-MM-DD`, zoradenie podľa dátumu.
#[test]
fn happy_path_hlavicka_sk_typy_a_kladne_sumy() {
    let mut grocery = tx(1, 2026, 1, 5, -125050, "Jedlo:ranné");
    grocery.payee = "Pekáreň".to_string();
    grocery.notes = "presso".to_string();
    let mut salary = tx(2, 2026, 1, 7, 150000, "Príjem");
    salary.payee = "Zamestnávateľ".to_string();
    let mut bus = tx(3, 2026, 1, 3, -990, "Doprava");
    bus.payee = "MHD".to_string();

    let report = export_csv(&[bus, grocery, salary], &ExportSettings::default())
        .expect("default nastavenia musia byť platné");
    assert_eq!(
        report.csv,
        "Dátum,Príjemca,Typ,Suma,Kategória,Podkategória,Poznámky,Číslo\n\
         2026-01-03,MHD,Withdrawal,9.90,Doprava,,,\n\
         2026-01-05,Pekáreň,Withdrawal,1250.50,Jedlo,ranné,presso,\n\
         2026-01-07,Zamestnávateľ,Deposit,1500.00,Príjem,,,\n"
    );
    assert_eq!(report.rows_written, 3);
    assert_eq!(report.skipped, 0);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
}

/// Prevod: do `Príjemca` ide názov druhého účtu a **prepíše** `payee`
/// (MMEX drží príjemcu prevodu v tomto stĺpci); Typ/Suma podľa znamienka.
#[test]
fn prevod_priljemca_nazov_druheho_uctu() {
    let mut transfer = tx(9, 2026, 3, 10, -50000, "");
    transfer.payee = "interni-poznamka".to_string();
    transfer.transfer_to = Some("Daňový účet".to_string());

    let report = export_csv(std::slice::from_ref(&transfer), &ExportSettings::default())
        .expect("export musí prejsť");
    assert!(
        !report.csv.contains("interni-poznamka"),
        "payee sa pri prevode neexportuje: {}",
        report.csv
    );
    let rows = cells_of(&report.csv, ',');
    assert_eq!(rows[1][0], "2026-03-10");
    assert_eq!(rows[1][1], "Daňový účet", "Príjemca = názov druhého účtu");
    assert_eq!(rows[1][2], "Withdrawal", "táto strana knihy peniaze vydala");
    assert_eq!(rows[1][3], "500.00", "suma kladná");
    assert_eq!(rows[1][4], "", "prevod nemá kategóriu");
}

/// Nulová suma je platná hodnota (D-135): riadok sa exportuje ako `Deposit`
/// s sumou 0 a pridá sa varovanie `export_zero_amount`.
#[test]
fn nulova_suma_riadok_a_varovanie_export_zero_amount() {
    let zero = tx(11, 2026, 4, 1, 0, "Prevod");
    let report =
        export_csv(std::slice::from_ref(&zero), &ExportSettings::default()).expect("export prejde");
    assert_eq!(report.rows_written, 1, "nulová suma nie je chyba riadku");
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let rows = cells_of(&report.csv, ',');
    assert_eq!(rows[1][2], "Deposit", "nula nie je výdaj");
    assert_eq!(rows[1][3], "0.00");
    assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
    assert!(
        report.warnings[0].starts_with("export_zero_amount")
            && report.warnings[0].contains("source_id=11"),
        "varovanie menuje kód aj záznam: {}",
        report.warnings[0]
    );
}

/// Split = viac záznamov s tým istým `source_id`: každý je samostatný riadok
/// so zhodným dátumom a príjemcom, so svojou kategóriou a sumou.
#[test]
fn split_dva_riadky_zhodny_datum_a_priljemca_source_id() {
    let mut part_a = tx(7, 2026, 2, 1, -10000, "Jedlo");
    part_a.payee = "Koš".to_string();
    let mut part_b = tx(7, 2026, 2, 1, -2000, "Drogeria");
    part_b.payee = "Koš".to_string();

    let report = export_csv(&[part_a, part_b], &ExportSettings::default()).expect("export prejde");
    assert_eq!(report.rows_written, 2, "rozdelené čiary sú dva riadky");
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let rows = cells_of(&report.csv, ',');
    assert_eq!(rows.len(), 3, "hlavička + dva riadky");
    for row in &rows[1..] {
        assert_eq!(row[0], "2026-02-01", "dátum rozdelení je zhodný");
        assert_eq!(row[1], "Koš", "príjemca rozdelení je zhodný");
    }
    assert_eq!(rows[1][4], "Jedlo");
    assert_eq!(rows[1][3], "100.00");
    assert_eq!(rows[2][4], "Drogeria");
    assert_eq!(rows[2][3], "20.00");
}

/// `Rodina:Jedlo:Vecery` → `Kategória` = `Rodina`,
/// `Podkategória` = zvyšok `Jedlo:Vecery`; bez `:` je podkategória prázdna.
#[test]
fn kategoria_rozdelena_na_stlpec_kategoria_a_podkategoria() {
    let deep = tx(1, 2026, 1, 1, -100, "Rodina:Jedlo:Vecery");
    let flat = tx(2, 2026, 1, 2, -100, "Príjem");
    let none = tx(3, 2026, 1, 3, -100, "");

    let report =
        export_csv(&[deep, flat, none], &ExportSettings::default()).expect("export prejde");
    let rows = cells_of(&report.csv, ',');
    assert_eq!(rows[1][4], "Rodina");
    assert_eq!(rows[1][5], "Jedlo:Vecery", "zvyšok cesty ostáva pohromade");
    assert_eq!(rows[2][4], "Príjem");
    assert_eq!(rows[2][5], "", "bez `:` je podkategória prázdna");
    assert_eq!(rows[3][4], "");
    assert_eq!(rows[3][5], "");
}

/// Obdobie od–do (MMEX 1.9.3) je **inclusive** na oboch koncoch; mimo obdobia
/// je `skipped`, nie chyba.
#[test]
fn obdobie_od_do_inclusive_pocet_skipped() {
    let settings = ExportSettings {
        period_from: Some((2026, 1, 3)),
        period_to: Some((2026, 1, 5)),
        ..ExportSettings::default()
    };
    let txs = [
        tx(1, 2026, 1, 2, -100, "Pred"),
        tx(2, 2026, 1, 3, -100, "Hranica od"),
        tx(3, 2026, 1, 5, -100, "Hranica do"),
        tx(4, 2026, 1, 6, -100, "Za"),
    ];
    let report = export_csv(&txs, &settings).expect("export prejde");
    assert_eq!(report.rows_written, 2, "hranice patria do obdobia");
    assert_eq!(report.skipped, 2, "mimo obdobia nie je chyba");
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let rows = cells_of(&report.csv, ',');
    assert_eq!(rows.len(), 3, "hlavička + dva riadky");
    assert_eq!(rows[1][4], "Hranica od");
    assert_eq!(rows[2][4], "Hranica do");
}

/// Mierka meny je parameter meny účtu (D-135): scale 0 → minor 100 = `100`,
/// scale 3 → minor 1234 = `1.234` (`.`) a `1,234` (`,`).
#[test]
fn mierka_meny_0_a_3_text_podla_mierky_a_desatinneho_znaku() {
    let unit = tx(1, 2026, 1, 1, 100, "K");
    let settings0 = ExportSettings {
        currency_scale: 0,
        ..ExportSettings::default()
    };
    let report = export_csv(std::slice::from_ref(&unit), &settings0).expect("scale 0 prejde");
    assert_eq!(
        cells_of(&report.csv, ',')[1][3],
        "100",
        "scale 0: žiadna desatina"
    );

    let thousand = tx(1, 2026, 1, 1, 1234, "K");
    let settings3_dot = ExportSettings {
        currency_scale: 3,
        ..ExportSettings::default()
    };
    let report =
        export_csv(std::slice::from_ref(&thousand), &settings3_dot).expect("scale 3 prejde");
    assert_eq!(cells_of(&report.csv, ',')[1][3], "1.234");

    let settings3_comma = ExportSettings {
        currency_scale: 3,
        decimal_sep: ',',
        delimiter: ';',
        ..ExportSettings::default()
    };
    let report = export_csv(std::slice::from_ref(&thousand), &settings3_comma)
        .expect("scale 3 s čiarkou prejde");
    assert_eq!(cells_of(&report.csv, ';')[1][3], "1,234");
}

/// Round-trip: text sumy z exportu sa vráti cez `parse_amount_i64` z WI 222
/// presne do minor units, pre mierky 0..=4 aj oba desatinné znaky.
#[test]
fn round_trip_suma_export_na_parse_amount_i64() {
    let values: [i64; 9] = [0, 1, 5, 100, 1234, 99999, -7, -123456, i64::MAX];
    for scale in 0..=4usize {
        for sep in ['.', ','] {
            let delimiter = if sep == ',' { ';' } else { ',' };
            let settings = ExportSettings {
                currency_scale: scale,
                decimal_sep: sep,
                delimiter,
                ..ExportSettings::default()
            };
            for value in values {
                let report = export_csv(
                    std::slice::from_ref(&tx(1, 2026, 1, 1, value, "K")),
                    &settings,
                )
                .unwrap_or_else(|e| panic!("scale {scale} sep {sep} hodnota {value}: {e}"));
                let cell = &cells_of(&report.csv, delimiter)[1][3];
                assert!(
                    !cell.starts_with('-'),
                    "exportuje sa kladná suma (smer je v stĺpci Typ): {cell}"
                );
                let back = parse_amount_i64(cell, sep, scale)
                    .unwrap_or_else(|e| panic!("'{cell}' (scale {scale}, sep {sep}): {e}"));
                assert_eq!(back, value.abs(), "round-trip pre {value} (scale {scale})");
            }
        }
    }
}

/// RFC 4180: bunka s oddeľovačom, novelou a úvodzovkou sa uzavrie do
/// `"..."` a vnútorná `"` sa zdvojnásobí.
#[test]
fn escaping_bunka_s_oddelovacom_novelou_a_uvodzovkou() {
    let mut tricky = tx(1, 2026, 1, 1, -100, "K");
    tricky.payee = "Firma, \"Ú\" a\nviac riadkov".to_string();
    tricky.notes = "obyčajná poznámka".to_string();

    let report = export_csv(std::slice::from_ref(&tricky), &ExportSettings::default())
        .expect("export prejde");
    assert!(
        report.csv.contains("\"Firma, \"\"Ú\"\" a\nviac riadkov\""),
        "bunka musí byť uzavretá a vnútorná úvodzovka zdvojená:\n{}",
        report.csv
    );
    let rows = cells_of(&report.csv, ',');
    assert_eq!(
        rows[1][1], "Firma, \"Ú\" a\nviac riadkov",
        "parser vráti presnú bunku"
    );
    assert_eq!(
        rows[1][6], "obyčajná poznámka",
        "bez špeciálnych znakov sa nequote-uje"
    );
    assert_eq!(report.rows_written, 1, "novela v bunke nie je nový riadok");
}

/// Dátum podľa `date_format` (zdieľaný `DateFormat`): Ymd, Dmy, Mdy.
#[test]
fn datumove_formaty_ymd_dmy_mdy() {
    let cases: [(&DateFormat, &str); 3] = [
        (&DateFormat::Ymd, "2026-01-05"),
        (&DateFormat::Dmy, "05.01.2026"),
        (&DateFormat::Mdy, "01/05/2026"),
    ];
    for (fmt, expected) in cases {
        let settings = ExportSettings {
            date_format: *fmt,
            ..ExportSettings::default()
        };
        let report = export_csv(
            std::slice::from_ref(&tx(1, 2026, 1, 5, -100, "K")),
            &settings,
        )
        .unwrap_or_else(|e| panic!("{fmt:?}: {e}"));
        let delimiter = settings.delimiter;
        assert_eq!(
            cells_of(&report.csv, delimiter)[1][0],
            expected,
            "formát {fmt:?}"
        );
    }
}

/// `english_headers` prepína názvy; `include_tags` a `include_udf` pridávajú
/// stĺce `Tags` a `UDF:<id>` (zoznam id je union cez zapísané záznamy).
#[test]
fn anglicke_hlavicky_tagy_a_udf_stlpce() {
    let mut rich = tx(1, 2026, 1, 2, -100, "K");
    rich.number = "INV-7".to_string();
    rich.tags = vec!["dovolenka".to_string(), "2026".to_string()];
    rich.udf = vec![
        ("1002".to_string(), "B".to_string()),
        ("1001".to_string(), "A".to_string()),
    ];
    let plain = tx(2, 2026, 1, 3, -100, "K");
    let txs = [rich, plain];

    let settings = ExportSettings {
        english_headers: true,
        include_tags: true,
        include_udf: true,
        ..ExportSettings::default()
    };
    let report = export_csv(&txs, &settings).expect("export prejde");
    let rows = cells_of(&report.csv, ',');
    assert_eq!(
        rows[0],
        vec![
            "Date",
            "Payee",
            "Type",
            "Amount",
            "Category",
            "Subcategory",
            "Notes",
            "Number",
            "Tags",
            "UDF:1001",
            "UDF:1002",
        ],
        "hlavička + union id zoradený podľa id; `Number` je posledný stĺpec základného bloka (WI 240, N-3)"
    );
    assert_eq!(rows[1][7], "INV-7", "`Číslo` sa píše aj v EN hlavičke");
    assert_eq!(rows[1][8], "dovolenka,2026", "tagy spojene ciarkou");
    assert_eq!(rows[1][9], "A");
    assert_eq!(rows[1][10], "B");
    assert_eq!(rows[2][7], "", "záznam bez čísla má prázdnu bunku");
    assert_eq!(rows[2][8], "", "záznam bez tagov má prázdnu bunku");
    assert_eq!(rows[2][9], "", "záznam bez UDF má prázdnu bunku");
    assert_eq!(rows[2][10], "");

    // vypnuté voliteľné stĺce sa v hlavičke neobjavia
    let off = export_csv(&txs, &ExportSettings::default()).expect("export prejde");
    assert_eq!(
        off.csv.lines().next().expect("hlavička"),
        "Dátum,Príjemca,Typ,Suma,Kategória,Podkategória,Poznámky,Číslo"
    );
    assert!(
        !off.csv.contains("UDF"),
        "include_udf=false: žiadny UDF stĺpec"
    );
}

/// Chyby nastavení sú menovité (D-64): mierka 9, oddeľovač `x`, obdobie
/// od > do.
#[test]
fn chyby_nastavenia_scale_delimiter_period() {
    let txs = [tx(1, 2026, 1, 1, -100, "K")];

    let bad_scale = ExportSettings {
        currency_scale: 9,
        ..ExportSettings::default()
    };
    let e = export_csv(&txs, &bad_scale).expect_err("scale 9 musí zlyhať");
    assert_eq!(e, ExportError::BadScale { value: 9 }, "{e}");
    assert!(e.to_string().starts_with("export_bad_scale"), "{e}");

    let bad_delim = ExportSettings {
        delimiter: 'x',
        ..ExportSettings::default()
    };
    let e = export_csv(&txs, &bad_delim).expect_err("oddeľovač x musí zlyhať");
    assert_eq!(e, ExportError::BadDelimiter { value: 'x' }, "{e}");
    assert!(e.to_string().starts_with("export_bad_delimiter"), "{e}");

    let bad_period = ExportSettings {
        period_from: Some((2026, 2, 1)),
        period_to: Some((2026, 1, 1)),
        ..ExportSettings::default()
    };
    let e = export_csv(&txs, &bad_period).expect_err("od > to musí zlyhať");
    assert_eq!(e, ExportError::BadPeriod, "{e}");
    assert!(e.to_string().starts_with("export_bad_period"), "{e}");

    // samostatná validácia nastavení (volajúci pred exportom)
    assert_eq!(
        bad_scale.validate(),
        Err(ExportError::BadScale { value: 9 }),
        "validate() je verejné"
    );
}

/// Neplatný dátum záznamu je chyba riadku `export_bad_date` — nie `skipped`,
/// aj keby záznam spadal mimo obdobia.
#[test]
fn chyba_zaznamu_export_bad_date() {
    let bad_month = tx(5, 2026, 13, 1, -100, "K");
    let bad_day = tx(6, 2026, 2, 31, -100, "K");
    let bad = [bad_month, bad_day];
    let report =
        export_csv(&bad, &ExportSettings::default()).expect("štrukturálne je nastavenie platné");
    assert_eq!(report.rows_written, 0);
    assert_eq!(report.skipped, 0, "neplatný dátum nie je mimo obdobia");
    assert_eq!(report.errors.len(), 2);
    assert_eq!(report.errors[0].code, "export_bad_date");
    assert_eq!(report.errors[0].source_id, 5);
    assert_eq!(report.errors[1].code, "export_bad_date");
    assert_eq!(report.errors[1].source_id, 6);
    assert_eq!(
        report.csv, "Dátum,Príjemca,Typ,Suma,Kategória,Podkategória,Poznámky,Číslo\n",
        "bez dátových riadkov ostáva len hlavička"
    );

    // neplatný dátum + obdobie: chyba má prednosť pred `skipped`
    let settings = ExportSettings {
        period_from: Some((2027, 1, 1)),
        ..ExportSettings::default()
    };
    let report = export_csv(std::slice::from_ref(&bad[0]), &settings).expect("export prejde");
    assert_eq!(report.skipped, 0);
    assert_eq!(report.errors.len(), 1);
    assert_eq!(report.errors[0].code, "export_bad_date");
}

/// `i64::MIN` nemá kladnú absolútnu hodnotu → `export_amount_overflow`,
/// nie panika ani tichý zápis zápornej sumy.
#[test]
fn suma_i64_min_export_amount_overflow() {
    let extreme = tx(42, 2026, 1, 1, i64::MIN, "K");
    let report = export_csv(std::slice::from_ref(&extreme), &ExportSettings::default())
        .expect("nastavenie je platné");
    assert_eq!(report.rows_written, 0);
    assert_eq!(report.errors.len(), 1);
    assert_eq!(report.errors[0].code, "export_amount_overflow");
    assert_eq!(report.errors[0].source_id, 42);
    assert!(
        report.errors[0].detail.contains("i64::MIN"),
        "detail menuje príčinu: {}",
        report.errors[0].detail
    );
}

/// Determinizmus: nezoradený vstup → výstup zoradený podľa
/// `(rok, mesiac, deň, source_id)`; rovnaký dátum rozhoduje `source_id`.
#[test]
fn determinizmus_nezoradeny_vstup_zoradeny_vystup() {
    let txs = [
        tx(30, 2026, 2, 1, -100, "Dva"),
        tx(10, 2026, 1, 31, -100, "Tri"),
        tx(20, 2026, 2, 1, -100, "Jeden"),
        tx(5, 2025, 12, 31, -100, "Nula"),
    ];
    let report = export_csv(&txs, &ExportSettings::default()).expect("export prejde");
    let rows = cells_of(&report.csv, ',');
    let dates: Vec<&str> = rows[1..].iter().map(|r| r[0].as_str()).collect();
    assert_eq!(
        dates,
        vec!["2025-12-31", "2026-01-31", "2026-02-01", "2026-02-01"]
    );
    assert_eq!(rows[3][4], "Jeden", "rovnaký dátum: source_id 20 pred 30");
    assert_eq!(rows[4][4], "Dva");
    // druhý beh s tým istým vstupom je bajtovo zhodný
    let again = export_csv(&txs, &ExportSettings::default()).expect("export prejde");
    assert_eq!(report.csv, again.csv, "export je deterministický");
}

/// Prázdny vstup nie je chyba: hlavička, `rows_written = 0`.
#[test]
fn prazdny_vstup_len_hlavicka() {
    let report = export_csv(&[], &ExportSettings::default()).expect("prázdna kniha je platná");
    assert_eq!(
        report.csv,
        "Dátum,Príjemca,Typ,Suma,Kategória,Podkategória,Poznámky,Číslo\n"
    );
    assert_eq!(report.rows_written, 0);
    assert_eq!(report.skipped, 0);
    assert!(report.errors.is_empty());
    assert!(report.warnings.is_empty());
}

/// `format_amount_i64` je všeobecná funkcia: záporné znamienko, hodnota
/// pod hranicou mierky, mierka 0 a `i64::MIN` bez pretečenia.
#[test]
fn format_amount_i64_vseobecny_znamienko_a_mierka() {
    assert_eq!(format_amount_i64(0, '.', 2), "0.00");
    assert_eq!(format_amount_i64(-1234, '.', 2), "-12.34");
    assert_eq!(
        format_amount_i64(5, ',', 3),
        "0,005",
        "hodnota pod hranicou mierky"
    );
    assert_eq!(
        format_amount_i64(100, '.', 0),
        "100",
        "mierka 0 bez desatiny"
    );
    assert_eq!(format_amount_i64(1234567, ',', 4), "123,4567");
    assert_eq!(
        format_amount_i64(i64::MIN, '.', 2),
        "-92233720368547758.08",
        "abs(i64::MIN) je mimo i64 — i128 magnitúda, nikdy f64"
    );
    assert_eq!(format_amount_i64(i64::MAX, '.', 2), "92233720368547758.07");
}

/// Uzavretá množina oddeľovačov `,` `;` `|` tab: všetky štyri sa dajú použiť
/// a výstup sa dá tým istým oddeľovačom znova prečítať.
#[test]
fn oddelovace_ciarka_ciernik_zvisla_tab() {
    let mut row = tx(1, 2026, 1, 1, -1234, "K");
    row.payee = "payee".to_string();
    for delimiter in [',', ';', '|', '\t'] {
        let settings = ExportSettings {
            delimiter,
            ..ExportSettings::default()
        };
        let report = export_csv(std::slice::from_ref(&row), &settings)
            .unwrap_or_else(|e| panic!("oddeľovač {delimiter:?}: {e}"));
        let rows = cells_of(&report.csv, delimiter);
        assert_eq!(
            rows[0].len(),
            8,
            "hlavička má osem stĺpcov (WI 240: + `Číslo`)"
        );
        assert_eq!(rows[1][1], "payee", "oddeľovač {delimiter:?}");
        assert_eq!(rows[1][3], "12.34");
    }
}

/// `Číslo`/`Number` je stĺpec exportu (WI 240, N-3): píše sa na **koniec
/// základného bloka** — pred voliteľné `Tagy` a `UDF:<id>` — a prázdna bunka
/// je platná hodnota. Import (WI 222) pozná `Číslo`/`Number`/`Ref`, takže
/// round-trip vráti to isté číslo.
#[test]
fn stlpec_cislo_na_koniec_zakladneho_bloka() {
    let mut with = tx(1, 2026, 1, 2, -100, "K");
    with.number = "INV-2026-001".to_string();
    let without = tx(2, 2026, 1, 3, -100, "K");

    let report =
        export_csv(&[with.clone(), without], &ExportSettings::default()).expect("export prejde");
    let rows = cells_of(&report.csv, ',');
    assert_eq!(
        rows[0],
        [
            "Dátum",
            "Príjemca",
            "Typ",
            "Suma",
            "Kategória",
            "Podkategória",
            "Poznámky",
            "Číslo"
        ],
        "základný blok končí `Číslo`"
    );
    assert_eq!(rows[1][7], "INV-2026-001");
    assert_eq!(rows[2][7], "", "bez čísla je bunka prázdna, nie `0`");

    // voliteľné stĺpce ostávajú za ním — invariant „UDF sú posledné“
    with.udf = vec![("9".to_string(), "x".to_string())];
    let wide = export_csv(
        std::slice::from_ref(&with),
        &ExportSettings {
            include_tags: true,
            include_udf: true,
            ..ExportSettings::default()
        },
    )
    .expect("export prejde");
    assert_eq!(
        wide.csv.lines().next().expect("hlavička"),
        "Dátum,Príjemca,Typ,Suma,Kategória,Podkategória,Poznámky,Číslo,Tagy,UDF:9"
    );
}

/// Biele znaky na krajoch bunky export **nezmení**, ale varuje pod menom
/// `csv_export_value_whitespace` — rovnaké menuj ako QIF (WI 229), XML
/// (WI 234) a OFX (WI 236). Parser WI 222 bunky orezáva (WI 240, N-4).
#[test]
fn biele_znaky_na_krajoch_varovanie_csv_export_value_whitespace() {
    let mut padded = tx(1, 2026, 1, 2, -100, " Jedlo : ranné ");
    padded.payee = "  Pekáreň".to_string();
    padded.notes = "presso ".to_string();
    padded.number = " 7 ".to_string();
    padded.tags = vec![" tag ".to_string()];
    padded.udf = vec![("9".to_string(), " x".to_string())];

    let settings = ExportSettings {
        include_tags: true,
        include_udf: true,
        ..ExportSettings::default()
    };
    let report = export_csv(std::slice::from_ref(&padded), &settings).expect("export prejde");
    let warning = report
        .warnings
        .iter()
        .find(|w| w.starts_with("csv_export_value_whitespace"))
        .unwrap_or_else(|| panic!("varovanie chýba: {:?}", report.warnings));
    for field in [
        "payee",
        "category",
        "subcategory",
        "notes",
        "number",
        "tags",
        "udf:9",
    ] {
        assert!(
            warning.contains(field),
            "`{field}` nie je v varovaní: {warning}"
        );
    }
    // hodnoty sme **nepremenili** — export píše to, čo dostal
    let rows = cells_of(&report.csv, ',');
    assert_eq!(rows[1][1], "  Pekáreň");
    assert_eq!(
        rows[1][4], " Jedlo ",
        "`Kategória` z cesty ` Jedlo : ranné `"
    );
    assert_eq!(
        rows[1][5], " ranné ",
        "aj `Podkategória` sa ořízne až parser"
    );

    // čistá hodnota varovanie nemá (prázdna bunka tiež nie)
    let clean = export_csv(
        &[tx(2, 2026, 1, 3, -100, "Jedlo:ranné")],
        &ExportSettings::default(),
    )
    .expect("export prejde");
    assert!(clean.warnings.is_empty(), "{:?}", clean.warnings);
}
