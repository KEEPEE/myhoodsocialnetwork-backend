#![cfg(feature = "module-finance")]
//! **WI 238 (F19, D-140):** round-trip **CSV exportu** (WI 225,
//! `finance_csv_export`) s **importným parserom** (WI 219/222, `finance_csv`).
//!
//! CSV je jediná F19 dvojica export↔import bez round-trip testu: QIF (WI 229 →
//! parser WI 224), XML Spreadsheet (WI 234 → WI 230) a OFX (WI 236 → WI 228)
//! ho majú. Testy boli napísané ako **svedectvo o súčasnom stave** (WI 238) a
//! karta WI 240 (rozhodnutie D-140) obrátila ich očakávania na správny
//! round-trip — mená testov ostávajú, lebo každé menuje konkrétny nález.
//!
//! # Nálezy WI 238 — **opravené** kartou WI 240 (D-140)
//!
//! Pôvodný súbor fixoval to, čo dvojica robila **dnes**, a štyri miesta, kde
//! export a import nie sú reverzný pár, menovite pomenoval. Karta WI 240 tie
//! štyri nálezy opravila na **oboch stranách**; testy ostali pod rovnakými
//! menami a teraz tvrdia správny round-trip.
//!
//! - **N-1 `Typ` sa importuje → znamienko sa vracia.** Export stále píše smer
//!   slovom (`Withdrawal`/`Deposit`) a `Sumu` **kladnú** (D-136 sa nemení).
//!   Tokenová tabuľka importu pozná `Typ`/`Type` → `Field::Direction` a
//!   hodnoty, ktoré export píše (plus `Výber`/`Vklad`), a kanonizuje znamienko
//!   (test `nalez1_typ_sa_neimportuje_znamienko_sa_strati`). Neznáma hodnota
//!   je `csv_unknown_direction`, spor so znamienkom v bunke je
//!   `csv_direction_conflict`.
//! - **N-2 `Podkategória` sa importuje:** `Podkategória`/`Subcategory` →
//!   `Field::Subcategory` a import zlepí `Kategória` + `Podkategória` späť na
//!   cestu po `:`, takže `Jedlo:Vecery:Ryby` round-tripuje celá.
//! - **N-3 `Číslo` export píše:** `ExportTx::number` + stĺpec `Číslo`/`Number`
//!   na koniec základného bloka. Import `Číslo` poznal už skôr.
//! - **N-4 biely znak na krajoch:** export varuje
//!   `csv_export_value_whitespace` (rovnaké menuj ako QIF WI 229 a OFX WI
//!   236). Parser stále orezáva — varovanie je to, čo človek potrebuje
//!   vedľa.
//!
//! Funkcie, ktoré prežili už pred WI 240 (testované): oddeľovač `,`/`;`,
//! desatinný znak `,` aj `.`, masky dátumu, mierka 0..=4, nulová suma,
//! RFC 4180 quoting (oddeľovač, `""`, novela v bunke), `Tagy`, determinizmus.

use node::modules::finance_csv::{
    preview_csv, ColumnMap, CsvError, CsvPreview, CsvSettings, DateFormat, Direction, MapError,
    PreviewError, PreviewRow, DIRECTION_TOKENS,
};
use node::modules::finance_csv_export::{
    export_csv, ExportSettings, ExportTx, TAG_SEPARATOR, TYPE_DEPOSIT, TYPE_WITHDRAWAL,
};

/// Syntetický záznam: dátum ako trojica (helper neprekročí clippy strop
/// parametrov), suma **so znamienkom**, príjemca a kategória textovo.
fn tx(
    source_id: i64,
    date: (i64, u32, u32),
    amount_i64: i64,
    payee: &str,
    category: &str,
) -> ExportTx {
    ExportTx {
        source_id,
        year: date.0,
        month: date.1,
        day: date.2,
        amount_i64,
        payee: payee.to_string(),
        category_path: category.to_string(),
        ..ExportTx::default()
    }
}

/// Nastavenia parsera WI 222 **zrkadliace** nastavenia exportu. Round-trip sa
/// testuje s rovnakými parametrami — inak by sa porovnávali dve rôzne knihy
/// pravidiel. Oddeľovač zrkadlíme explicitne (`Some`), aby test nemeral
/// vedľa aj detekciu oddeľovača.
fn mirror(export: &ExportSettings) -> CsvSettings {
    CsvSettings {
        delimiter: Some(export.delimiter),
        decimal_sep: export.decimal_sep,
        date_format: export.date_format,
        currency_scale: export.currency_scale,
        ..CsvSettings::default()
    }
}

/// Export → parser WI 222. `expect` nie je dekorácia: ak parser export
/// odmietne, round-trip padol a test to musí povedať menom.
fn parse_back(csv: &str, settings: &CsvSettings) -> CsvPreview {
    preview_csv(csv.as_bytes(), settings, None).expect("export musí prečítať parser WI 222")
}

/// Stĺpce, ktoré import vyhlásil za neznáme (`ignored_column`). Pred WI 240
/// bol nositeľom nálezov N-1 a N-2 práve tento zoznam: export písal `Typ` a
/// `Podkategóriu`, import ich nevedel pojmenovať. **Po WI 240 musí byť nad
/// exportom prázdny** — `UDF:<id>` stĺpce sú vlastná kategória varovania
/// (`ignored_udf`) a tou sa tento helper nezaoberá.
fn ignored_columns(preview: &CsvPreview) -> Vec<String> {
    preview
        .warnings
        .iter()
        .filter_map(|w| w.strip_prefix("ignored_column: stĺpec `"))
        .filter_map(|rest| rest.split('`').next().map(str::to_string))
        .collect()
}

/// Porovnanie exportovaného záznamu s tým, čo o ňom tvrdí parser WI 222.
/// Po WI 240 porovnáva **celú hodnotu**: dátum, príjemcu, poznámku, sumu
/// **so znamienkom** (N-1), celú cestu kategórie (N-2) a číslo (N-3).
/// Biele znaky na krajoch sa porovnávajú orezané, lebo parser ich orezáva
/// (N-4) — export preto varuje, nie mení. `sent.category_path` musí mať
/// aspoň jeden neprázdny segment — záznam bez kategórie import odmieta a
/// patrí do vlastného testu.
fn assert_record_matches(sent: &ExportTx, got: &PreviewRow) {
    assert_eq!(
        (got.year, got.month, got.day),
        (sent.year, sent.month, sent.day),
        "dátum musí sedieť"
    );
    let sent_payee = sent.transfer_to.as_deref().unwrap_or(&sent.payee);
    assert_eq!(got.payee, sent_payee.trim(), "príjemca (orezaný parserom)");
    assert_eq!(got.notes, sent.notes.trim(), "poznámka (orezaná parserom)");
    assert_eq!(
        got.amount_i64, sent.amount_i64,
        "N-1: `Typ` + kladná `Suma` sa musia vrátiť so znamienkom zo vstupu"
    );
    let path: Vec<String> = sent
        .category_path
        .split(':')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    assert_eq!(
        got.category_path, path,
        "N-2: celá cesta `Kategória` + `Podkategória` musí round-tripovať"
    );
    assert_eq!(
        got.number,
        sent.number.trim(),
        "N-3: stĺpec `Číslo` musí round-tripovať"
    );
}

/// Round-trip: export → parser WI 222 → porovnanie záznamov v poradí exportu.
/// Na rozdiel od QIF/OFX tu **nepožadujeme prázdne varovania parsera** —
/// `ignored_column` pre `Typ` a `Podkategóriu` je štandardný sprievodca
/// nálezov N-1/N-2. Očakávané varovania si volajúci pojmenuje sám.
fn round_trip(txs: &[ExportTx], settings: &ExportSettings) -> (String, Vec<String>, CsvPreview) {
    let report = export_csv(txs, settings).expect("export musí prebehnúť");
    assert!(
        report.errors.is_empty(),
        "čistý vstup: export nesmie mať chyby záznamu: {:?}",
        report.errors
    );
    let preview = parse_back(&report.csv, &mirror(settings));
    assert_eq!(
        preview.total_rows, report.rows_written,
        "počet riadkov musí sedieť"
    );
    assert_eq!(
        preview.rows.len(),
        report.rows_written,
        "každý zapísaný riadok musí byť čitateľný"
    );
    assert!(
        preview.errors.is_empty(),
        "parser nesmie nad exportom chybovať: {:?}",
        preview.errors
    );
    (report.csv, report.warnings, preview)
}

// ---------------------------------------------------------------------------
// 1) round-trip happy path — slovenské a anglické hlavičky
// ---------------------------------------------------------------------------

/// **Happy path SK:** export → `preview_csv` → zhodné dátumy, príjemcovia,
/// poznámky a magnitúdy sumi. Hlavička je pripnutá doslovne — je to zmluva
/// medzi exportom a importom. Zoradenie robí export (rok, mesiac, deň,
/// source_id), vstup je zámerne pomiešaný.
#[test]
fn round_trip_sk_hlavicky_datum_payee_suma_kategoria_poznamka() {
    let mut grocery = tx(1, (2025, 12, 31), -125000, "Pekáreň", "Jedlo:ranné");
    grocery.notes = "presso".to_string();
    let salary = tx(2, (2026, 1, 7), 150000, "Zamestnávateľ", "Príjem");
    let bus = tx(3, (2026, 1, 3), -990, "Dopravný podnik", "Doprava");

    let settings = ExportSettings::default();
    let report = export_csv(&[salary.clone(), bus.clone(), grocery.clone()], &settings)
        .expect("default nastavenia musia byť platné");
    assert_eq!(
        report.csv,
        "Dátum,Príjemca,Typ,Suma,Kategória,Podkategória,Poznámky,Číslo\n\
         2025-12-31,Pekáreň,Withdrawal,1250.00,Jedlo,ranné,presso,\n\
         2026-01-03,Dopravný podnik,Withdrawal,9.90,Doprava,,,\n\
         2026-01-07,Zamestnávateľ,Deposit,1500.00,Príjem,,,\n"
    );
    assert_eq!(report.rows_written, 3);
    assert_eq!(report.skipped, 0);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);

    let preview = parse_back(&report.csv, &mirror(&settings));
    assert_eq!(preview.total_rows, 3);
    assert!(preview.errors.is_empty(), "{:?}", preview.errors);
    // WI 240: každý stĺpec exportu pozná aj import — žiadny `ignored_column`
    assert_eq!(ignored_columns(&preview), Vec::<String>::new());
    for (sent, got) in [grocery, bus, salary].iter().zip(&preview.rows) {
        assert_record_matches(sent, got);
    }
    // N-1: súčty sú kanonické, nie magnitúdy
    assert_eq!(preview.income_total_i64, 150000);
    assert_eq!(preview.expense_total_i64, -125990);
}

/// **Happy path EN** (`english_headers = true`): `Date/Payee/Type/Amount/
/// Category/Subcategory/Notes/Number` sa mapujú všetky — N-1 a N-2 sa
/// opakovali aj v angličtine, lebo tokenová tabuľka nepoznala ani jeden
/// anglický token novej dvojice; dnes pozná.
#[test]
fn round_trip_en_hlavicky_english_headers() {
    let settings = ExportSettings {
        english_headers: true,
        ..ExportSettings::default()
    };
    let salary = tx(4, (2026, 2, 1), 250050, "Zamestnávateľ", "Income:Hrubá");
    let report = export_csv(std::slice::from_ref(&salary), &settings).expect("platné nastavenia");
    assert!(
        report
            .csv
            .starts_with("Date,Payee,Type,Amount,Category,Subcategory,Notes,Number\n"),
        "{}",
        report.csv
    );

    let preview = parse_back(&report.csv, &mirror(&settings));
    assert!(preview.errors.is_empty(), "{:?}", preview.errors);
    assert_eq!(ignored_columns(&preview), Vec::<String>::new());
    assert_record_matches(&salary, &preview.rows[0]);
    assert_eq!(preview.rows[0].amount_i64, 250050);
    assert_eq!(
        preview.rows[0].category_path,
        vec!["Income".to_string(), "Hrubá".to_string()],
        "N-2 v angličtine: `Subcategory` sa importuje"
    );
}

/// **Round-trip cez zmiešanú knihu** (pomocník `round_trip`): príjem,
/// výdaj, nulová suma aj záznam s poznámkou — všetky zapísané riadky sú
/// čitateľné a žiadny nechybuje. Porovnanie ide po poradí exportu, takže
/// test nemusí poznať zoradenie vstupu.
#[test]
fn round_trip_zmiiesana_kniha_pomiesany_vstup() {
    let mut zero = tx(25, (2026, 6, 1), 0, "Vyrovnanie", "Iné");
    zero.notes = "nulová položka".to_string();
    let book = vec![
        tx(26, (2026, 6, 3), -1, "Drobné", "Drobné"),
        zero.clone(),
        tx(27, (2026, 5, 30), 999999999, "Veľký príjem", "Príjem:Mzda"),
    ];
    let settings = ExportSettings::default();
    let (csv, warnings, preview) = round_trip(&book, &settings);
    assert_eq!(preview.rows.len(), 3);
    assert_eq!(
        warnings.len(),
        1,
        "nulová suma varuje export, nie parser: {warnings:?}"
    );
    assert!(warnings[0].starts_with("export_zero_amount"));
    assert!(
        csv.contains("Vyrovnanie,Deposit,0.00,Iné,,nulová položka,\n"),
        "{csv}"
    );

    // poradie exportu: 2026-05-30, 2026-06-01, 2026-06-03
    let dates: Vec<(i64, u32, u32)> = preview
        .rows
        .iter()
        .map(|r| (r.year, r.month, r.day))
        .collect();
    assert_eq!(dates, vec![(2026, 5, 30), (2026, 6, 1), (2026, 6, 3)]);
    assert_eq!(preview.rows[0].amount_i64, 999999999);
    assert_eq!(preview.rows[1].amount_i64, 0);
    assert_eq!(preview.rows[2].amount_i64, -1, "N-1: -1 minor unit → −1");
    assert_eq!(preview.income_total_i64, 999999999);
    assert_eq!(preview.expense_total_i64, -1);
}

// ---------------------------------------------------------------------------
// 2) oddeľovač a desatinný znak
// ---------------------------------------------------------------------------
/// **Oddeľovač `;`** round-tripuje (export aj parser zdieľajú uzavretú
/// množinu `, ; | TAB`). Dokladá sa aj to, že parser si `;` **sám detekuje**
/// z hlavičky, keď mu oddeľovač nedáme — export je čitateľný aj bez
/// nastavenia, ktoré volajúci nemusí poznať.
#[test]
fn delimiter_strednik_round_trip_a_detekcia() {
    let settings = ExportSettings {
        delimiter: ';',
        ..ExportSettings::default()
    };
    let outflow = tx(5, (2026, 3, 15), -4599, "Tank", "Doprava:Palivo");
    let report = export_csv(std::slice::from_ref(&outflow), &settings).expect("platné nastavenia");
    assert_eq!(
        report.csv,
        "Dátum;Príjemca;Typ;Suma;Kategória;Podkategória;Poznámky;Číslo\n\
         2026-03-15;Tank;Withdrawal;45.99;Doprava;Palivo;;\n"
    );

    let preview = parse_back(&report.csv, &mirror(&settings));
    assert!(preview.errors.is_empty(), "{:?}", preview.errors);
    assert_record_matches(&outflow, &preview.rows[0]);

    // detekcia: `delimiter: None` → parser si `, ; | TAB` vyberie sám
    let detected = CsvSettings {
        delimiter: None,
        ..mirror(&settings)
    };
    let preview2 = parse_back(&report.csv, &detected);
    assert_eq!(preview2.rows.len(), 1);
    assert_eq!(preview2.rows[0].payee, "Tank");
}

/// **Desatinný znak `,`** round-tripuje v oboch kombináciách: s `;` ako
/// oddeľovačom (prirodzená slovenská voľba) aj s `,` ako oddeľovačom — tam
/// sumu zachráni **RFC 4180 quoting** exportu (`"1250,00"`), inak by sa
/// bunka roztrhla na dve a parser by odpovedal `csv_too_many_columns`.
#[test]
fn decimal_sep_ciarka_round_trip_s_bodkou_aj_ciarkou_v_oddelovaci() {
    // (a) `,` desatinný, `;` oddeľovač: bunka úvodzovky nepotrebuje
    let semicolon = ExportSettings {
        delimiter: ';',
        decimal_sep: ',',
        ..ExportSettings::default()
    };
    let outflow = tx(6, (2026, 4, 1), -125050, "Dovoz", "Jedlo");
    let report_a =
        export_csv(std::slice::from_ref(&outflow), &semicolon).expect("platné nastavenia");
    assert!(
        report_a.csv.contains(";Withdrawal;1250,50;"),
        "{}",
        report_a.csv
    );
    let preview_a = parse_back(&report_a.csv, &mirror(&semicolon));
    assert!(preview_a.errors.is_empty(), "{:?}", preview_a.errors);
    assert_eq!(preview_a.rows[0].amount_i64, -125050, "N-1: smer z `Typ`");

    // (b) `,` desatinný AJ oddeľovač: export musí bunku uzavrieť
    let both_comma = ExportSettings {
        decimal_sep: ',',
        ..ExportSettings::default()
    };
    let report_b = export_csv(&[outflow], &both_comma).expect("platné nastavenia");
    assert!(
        report_b.csv.contains("\"1250,50\""),
        "bunka s oddeľovačom sa musí uzavrieť: {}",
        report_b.csv
    );
    let preview_b = parse_back(&report_b.csv, &mirror(&both_comma));
    assert!(preview_b.errors.is_empty(), "{:?}", preview_b.errors);
    assert_eq!(preview_b.rows.len(), 1, "bunka sa neroztrhla");
    assert_eq!(preview_b.rows[0].amount_i64, -125050);
}

// ---------------------------------------------------------------------------
// 3) dátum a mierka meny
// ---------------------------------------------------------------------------

/// **Formát dátumu** je parameter uzavretej trojice: `Ymd`, `Dmy`, `Mdy` —
/// each round-trips s parserom nastaveným na tú istú masku. Export dátum
/// validuje `parse_date`om importu, preto nemôže vytlačiť masku, ktorú by
/// import odmietol.
#[test]
fn date_format_ymd_dmy_mdy_round_trip() {
    let cases: [(DateFormat, &str); 3] = [
        (DateFormat::Ymd, "2026-01-05,"),
        (DateFormat::Dmy, "05.01.2026;"),
        (DateFormat::Mdy, "01/05/2026|"),
    ];
    for (fmt, expected_start) in cases {
        // oddeľovač meníme podľa masky, aby `.` v `Dmy` nekolidoval s `,`
        let delimiter = match fmt {
            DateFormat::Ymd => ',',
            DateFormat::Dmy => ';',
            DateFormat::Mdy => '|',
        };
        let settings = ExportSettings {
            date_format: fmt,
            delimiter,
            ..ExportSettings::default()
        };
        let report = export_csv(&[tx(7, (2026, 1, 5), -1000, "A", "K")], &settings)
            .expect("platné nastavenia");
        assert!(
            report.csv.contains(expected_start),
            "maska {fmt:?}: {}",
            report.csv
        );
        let preview = parse_back(&report.csv, &mirror(&settings));
        assert!(preview.errors.is_empty(), "{fmt:?}: {:?}", preview.errors);
        assert_eq!(
            (
                preview.rows[0].year,
                preview.rows[0].month,
                preview.rows[0].day
            ),
            (2026, 1, 5),
            "maska {fmt:?}"
        );
    }
}

/// **Mierka meny** je parameter (D-135): 0 aj 3 desatinné miesta sa vrátia
/// presne; export ani import nepoužíva tvrdú dvojku.
#[test]
fn mierka_0_a_3_round_trip_s_nastavenim() {
    let scale0 = ExportSettings {
        currency_scale: 0,
        ..ExportSettings::default()
    };
    let report0 = export_csv(&[tx(8, (2026, 1, 1), -1250, "A", "K")], &scale0).expect("mierka 0");
    assert!(report0.csv.contains(",Withdrawal,1250,"), "{}", report0.csv);
    let preview0 = parse_back(&report0.csv, &mirror(&scale0));
    assert!(preview0.errors.is_empty(), "{:?}", preview0.errors);
    assert_eq!(preview0.rows[0].amount_i64, -1250);

    let scale3 = ExportSettings {
        currency_scale: 3,
        ..ExportSettings::default()
    };
    let report3 =
        export_csv(&[tx(9, (2026, 1, 1), -1250500, "A", "K")], &scale3).expect("mierka 3");
    assert!(
        report3.csv.contains(",Withdrawal,1250.500,"),
        "{}",
        report3.csv
    );
    let preview3 = parse_back(&report3.csv, &mirror(&scale3));
    assert!(preview3.errors.is_empty(), "{:?}", preview3.errors);
    assert_eq!(preview3.rows[0].amount_i64, -1250500);

    // suma menšia než mierka: export píše `0.012`, parser vráti 12
    let report_small =
        export_csv(&[tx(10, (2026, 1, 2), 12, "A", "K")], &scale3).expect("mierka 3");
    assert!(
        report_small.csv.contains(",Deposit,0.012,"),
        "{}",
        report_small.csv
    );
    let preview_small = parse_back(&report_small.csv, &mirror(&scale3));
    assert_eq!(preview_small.rows[0].amount_i64, 12);
}

// ---------------------------------------------------------------------------
// 4) nulová a záporná suma
// ---------------------------------------------------------------------------

/// **Nulová suma** je platná hodnota (D-135): export ju píše ako `Deposit`
/// s varovaním `export_zero_amount`, import ju vráti ako 0 a nesčíta ju do
/// žiadneho súčtu.
#[test]
fn nulova_suma_varovanie_exportu_a_round_trip_nula() {
    let zero = tx(11, (2026, 4, 1), 0, "Suhr", "Iné");
    let report =
        export_csv(std::slice::from_ref(&zero), &ExportSettings::default()).expect("platné");
    assert_eq!(report.rows_written, 1);
    assert!(report.csv.contains(",Deposit,0.00,"), "{}", report.csv);
    assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
    assert!(
        report.warnings[0].starts_with("export_zero_amount"),
        "{:?}",
        report.warnings
    );

    let preview = parse_back(&report.csv, &mirror(&ExportSettings::default()));
    assert!(preview.errors.is_empty(), "{:?}", preview.errors);
    assert_record_matches(&zero, &preview.rows[0]);
    assert_eq!(preview.rows[0].amount_i64, 0);
    assert_eq!(preview.income_total_i64, 0);
    assert_eq!(preview.expense_total_i64, 0);
}

/// **Nález N-1 — znamienko sa strácalo (OOPRAVENÉ, WI 240).** Export stále
/// rozlišuje smer slovom (`Withdrawal`) a sumu píše kladnú; importný parser
/// stĺpec `Typ`/`Type` pozná (`Field::Direction`) a kanonizuje z neho
/// znamienko. **Výdaj −99.99 sa vráti ako −99.99** a započíta sa do
/// `expense_total_i64`. Druhá polovica testu ostáva: `Typ` **nie je režim
/// sumy**, takže ho nemožno mapovať na `withdrawal` vedľa automatického
/// `Suma` → `amount` — to je dve pravdy o jednom peniazi (`map_conflict`).
#[test]
fn nalez1_typ_sa_neimportuje_znamienko_sa_strati() {
    let outflow = tx(12, (2026, 5, 20), -9999, "Dlhy", "Dlhy:úrok");
    let settings = ExportSettings::default();
    let report = export_csv(&[outflow], &settings).expect("platné nastavenia");
    assert!(
        report.csv.contains(",Withdrawal,99.99,"),
        "export píše smer slovom a kladnú sumu: {}",
        report.csv
    );

    let preview = parse_back(&report.csv, &mirror(&settings));
    assert_eq!(preview.rows[0].amount_i64, -9999, "znamienko sa vrátilo");
    assert_eq!(
        preview.expense_total_i64, -9999,
        "výdaj sa počíta ako výdaj"
    );
    assert_eq!(preview.income_total_i64, 0);
    assert!(
        !preview
            .warnings
            .iter()
            .any(|w| w.starts_with("ignored_column: stĺpec `Typ`")),
        "`Typ` už nie je neznámy stĺpec: {:?}",
        preview.warnings
    );
    assert_eq!(
        preview.rows[0].category_path,
        vec!["Dlhy".to_string(), "úrok".to_string()]
    );

    // explicitné mapovanie nesmie z `Typu` urobiť režim sumy: `Typ` →
    // `withdrawal` a zároveň automaticky `Suma` → `amount` sú dve pravdy
    // o jednom peniazi
    let mapping = [ColumnMap {
        column: "Typ".to_string(),
        field: "withdrawal".to_string(),
    }];
    let conflict = preview_csv(report.csv.as_bytes(), &mirror(&settings), Some(&mapping))
        .expect_err("`Typ` aj `Suma` ako suma musí byť konflikt");
    assert!(
        matches!(conflict, PreviewError::Map(MapError::AmountModeConflict)),
        "inaký konflikt: {conflict}"
    );
    // a naopak: `Typ` → `direction` je legálne a znamienko sedí
    let ok = [ColumnMap {
        column: "Typ".to_string(),
        field: "direction".to_string(),
    }];
    let mapped = preview_csv(report.csv.as_bytes(), &mirror(&settings), Some(&ok))
        .expect("`Typ` → `direction` je legálne mapovanie");
    assert_eq!(mapped.rows[0].amount_i64, -9999);
}

// ---------------------------------------------------------------------------
// 5) prázdny export a determinizmus
// ---------------------------------------------------------------------------

/// **Prázdny export (0 záznamov):** export napíše len hlavičku a nie je to
/// chyba (prázdna kniha má platný prázdny export). Parser na tom **súhlasí**:
/// `preview_csv` vráti úspešný náhľad s `total_rows = 0`, lebo hlavička je
/// neprázdna riadka. `CsvError::Empty` je výlučne vstup bez jediného obsahu —
/// test fixuje realitu: prázdny export **nie je** `csv_empty`.
#[test]
fn prazdny_export_hlavicka_a_parser_sa_zhodu_na_nule() {
    let report = export_csv(&[], &ExportSettings::default()).expect("prázdny vstup nie je chyba");
    assert_eq!(
        report.csv,
        "Dátum,Príjemca,Typ,Suma,Kategória,Podkategória,Poznámky,Číslo\n"
    );
    assert_eq!(report.rows_written, 0);
    assert_eq!(report.skipped, 0);
    assert!(report.errors.is_empty());
    assert!(report.warnings.is_empty());

    let preview = parse_back(&report.csv, &CsvSettings::default());
    assert_eq!(preview.total_rows, 0);
    assert!(preview.rows.is_empty());
    assert!(preview.errors.is_empty());
    // WI 240: hlavička exportu neobsahuje neznámy stĺpec
    assert_eq!(ignored_columns(&preview), Vec::<String>::new());

    // hranica: `Empty` je výlučne vstup bez obsahu, nie export bez záznamov
    let error =
        preview_csv(b"", &CsvSettings::default(), None).expect_err("prázdny vstup musí byť chyba");
    assert!(
        matches!(error, PreviewError::Csv(CsvError::Empty)),
        "inaká chyba: {error}"
    );
}

/// **Determinizmus:** dva exporty tej istej knihy sú bajtovo zhodné a
/// poradie vstupu nerozhoduje (zoradenie je (rok, mesiac, deň, source_id)).
/// Bez toho by diff dvoch exportov bol šum a round-trip by nebol reprodukovateľný.
#[test]
fn determinizmus_dva_exporty_bajtovo_zhodne() {
    let txs = vec![
        tx(3, (2026, 1, 3), -300, "C", "K"),
        tx(1, (2026, 1, 3), -100, "A", "K"),
        tx(2, (2025, 12, 31), -200, "B", "K"),
    ];
    let first = export_csv(&txs, &ExportSettings::default()).expect("platné");
    let second = export_csv(&txs, &ExportSettings::default()).expect("platné");
    assert_eq!(first.csv, second.csv, "dva behy musia byť bajtovo zhodné");

    let mut reversed = txs.clone();
    reversed.reverse();
    let third = export_csv(&reversed, &ExportSettings::default()).expect("platné");
    assert_eq!(first.csv, third.csv, "zoradenie je deterministické");
    assert_eq!(
        first.csv,
        "Dátum,Príjemca,Typ,Suma,Kategória,Podkategória,Poznámky,Číslo\n\
         2025-12-31,B,Withdrawal,2.00,K,,,\n\
         2026-01-03,A,Withdrawal,1.00,K,,,\n\
         2026-01-03,C,Withdrawal,3.00,K,,,\n"
    );
    // zhodný text znamená aj zhodný round-trip
    let preview = parse_back(&first.csv, &CsvSettings::default());
    assert_eq!(preview.rows.len(), 3);
}

// ---------------------------------------------------------------------------
// 6) biele znaky na krajoch (Nález N-4)
// ---------------------------------------------------------------------------

/// **Nález N-4 — biele znaky na krajoch (OOPRAVENÉ, WI 240).** Export ich
/// stále píše **doslovne** (nezmení hodnotu, lebo by to bola tajná oprava
/// vstupu), ale varuje pod menom `csv_export_value_whitespace` — rovnaké
/// menuj ako QIF (WI 229) a OFX (WI 236). Import orezáva (`cell_at` →
/// `trim`), a práve preto sa o tom človek musí dozvedieť: round-trip biele
/// znaky na krajoch nevráti.
#[test]
fn nalez4_biely_znak_na_krajoch_export_nevaruje_a_parser_oreze() {
    let mut padded = tx(13, (2026, 1, 1), -100, "  Pekáreň  ", " Jedlo ");
    padded.notes = " presso ".to_string();
    let report = export_csv(&[padded], &ExportSettings::default()).expect("platné");
    assert_eq!(report.rows_written, 1, "biely znak nie je chyba");
    let warning = report
        .warnings
        .iter()
        .find(|w| w.starts_with("csv_export_value_whitespace"))
        .unwrap_or_else(|| panic!("export musel varovať (N-4): {:?}", report.warnings));
    assert!(warning.contains("payee"), "{warning}");
    assert!(warning.contains("category"), "{warning}");
    assert!(warning.contains("notes"), "{warning}");
    assert!(
        !report
            .warnings
            .iter()
            .any(|w| w.starts_with("export_value_whitespace")),
        "menuj je `csv_export_value_whitespace`, nie menej menové: {:?}",
        report.warnings
    );
    assert!(
        report.csv.contains(",  Pekáreň  ,"),
        "export hodnotu nemení: {}",
        report.csv
    );
    assert!(
        report.csv.contains(", Jedlo ,"),
        "kategória sa pri exporte neorezáva: {}",
        report.csv
    );

    let preview = parse_back(&report.csv, &CsvSettings::default());
    assert_eq!(preview.rows[0].payee, "Pekáreň", "orezal parser");
    assert_eq!(preview.rows[0].notes, "presso");
    assert_eq!(preview.rows[0].category_path, vec!["Jedlo".to_string()]);
}

// ---------------------------------------------------------------------------
// 7) delimiter, úvodzovka a novela v hodnote (RFC 4180)
// ---------------------------------------------------------------------------

/// **Oddeľovač v hodnote:** export uzavrie bunku do `"..."` presne vtedy,
/// keď hodnota obsahuje oddeľovač, a parser to prečíta **bez straty**.
/// Testované pre `;` v príjemcovi pri oddeľovači `;`, `,` v príjemcovi pri
/// oddeľovači `,`, zdvojenú `"` a novelu v poznámke (bunka smie obsahovať
/// novelu, riadok zostáva jeden).
#[test]
fn delimiter_a_uvodzovka_v_hodnote_export_quote_a_parser_precitne() {
    // (a) `;` v príjemcovi pri oddeľovači `;`
    let semicolon = ExportSettings {
        delimiter: ';',
        ..ExportSettings::default()
    };
    let mut a = tx(14, (2026, 1, 1), -100, "Smith; Jones", "K");
    a.notes = "pozn; mienka".to_string();
    let report_a = export_csv(&[a], &semicolon).expect("platné");
    assert!(
        report_a.csv.contains("\"Smith; Jones\""),
        "bunka s oddeľovačom sa musí uzavrieť: {}",
        report_a.csv
    );
    let preview_a = parse_back(&report_a.csv, &mirror(&semicolon));
    assert!(preview_a.errors.is_empty(), "{:?}", preview_a.errors);
    assert_eq!(preview_a.rows.len(), 1, "riadok sa neroztrhol");
    assert_eq!(preview_a.rows[0].payee, "Smith; Jones");
    assert_eq!(preview_a.rows[0].notes, "pozn; mienka");

    // (b) `,` v príjemcovi pri oddeľovači `,` + zdvojená úvodzovka
    let mut b = tx(15, (2026, 1, 2), -100, "Pekáreň \"U Zdeňka\", s.r.o.", "K");
    b.notes = "dva\nriadky".to_string();
    let report_b = export_csv(&[b], &ExportSettings::default()).expect("platné");
    assert!(
        report_b
            .csv
            .contains("\"Pekáreň \"\"U Zdeňka\"\", s.r.o.\""),
        "vnútorná `\"` sa zdvojnásobí: {}",
        report_b.csv
    );
    let preview_b = parse_back(&report_b.csv, &CsvSettings::default());
    assert!(preview_b.errors.is_empty(), "{:?}", preview_b.errors);
    assert_eq!(
        preview_b.rows.len(),
        1,
        "novela v bunke nerobí druhý riadok"
    );
    assert_eq!(preview_b.rows[0].payee, "Pekáreň \"U Zdeňka\", s.r.o.");
    assert_eq!(preview_b.rows[0].notes, "dva\nriadky", "novela prežije");
}

// ---------------------------------------------------------------------------
// 8) Nález N-2 (podkategória) a Nález N-3 (číslo)
// ---------------------------------------------------------------------------

/// **Nález N-2 — podkategória sa strácala (OOPRAVENÉ, WI 240).** Export delí
/// `Jedlo:Vecery:Ryby` na `Kategória=Jedlo` a `Podkategória=Vecery:Ryby`
/// (doc 1019 §6). Import má kanonické polia `Category` **aj** `Subcategory`
/// a zlepí ich späť po `:`, takže `category_path` vráti celú cestu. Druhá
/// polovica testu ostáva: mapovať `Podkategóriu` na `category` je dve
/// mapovania na jedno pole → `map_duplicate_field`.
#[test]
fn nalez2_podkategoria_sa_pri_importe_strati() {
    let deep = tx(16, (2026, 1, 1), -100, "A", "Jedlo:Vecery:Ryby");
    let report = export_csv(&[deep], &ExportSettings::default()).expect("platné");
    assert!(
        report.csv.contains(",Jedlo,Vecery:Ryby,,"),
        "export delí cestu: {}",
        report.csv
    );

    let preview = parse_back(&report.csv, &CsvSettings::default());
    assert_eq!(
        preview.rows[0].category_path,
        vec![
            "Jedlo".to_string(),
            "Vecery".to_string(),
            "Ryby".to_string()
        ],
        "celá cesta sa vráti"
    );
    assert!(
        !preview
            .warnings
            .iter()
            .any(|w| w.starts_with("ignored_column: stĺpec `Podkategória`")),
        "`Podkategória` už nie je neznámy stĺpec: {:?}",
        preview.warnings
    );
    // `Podkategória` mapovaná na `category` je druhé mapovanie na to isté
    // pole — `map_duplicate_field`, nie tiché zlepovanie
    let mapping = [ColumnMap {
        column: "Podkategória".to_string(),
        field: "category".to_string(),
    }];
    let error = preview_csv(
        report.csv.as_bytes(),
        &CsvSettings::default(),
        Some(&mapping),
    )
    .expect_err("dve kategórie musia byť duplicita");
    assert!(
        matches!(error, PreviewError::Map(MapError::DuplicateField { .. })),
        "inaká chyba: {error}"
    );
}

/// **Nález N-3 — export nepísal stĺpec `Číslo` (OOPRAVENÉ, WI 240).**
/// `ExportTx` má pole `number` a `header_cells` píše `Číslo`/`Number` na
/// koniec základného bloka — pred `Tagy` a `UDF:<id>`. Import pozná
/// `Číslo`/`Number`/`Ref` (`Field::Number`), takže číslo transakcie
/// round-tripuje.
#[test]
fn nalez3_export_neemituje_stlpec_cislo_a_number_je_vzdy_prazdny() {
    let settings = ExportSettings {
        include_tags: true,
        ..ExportSettings::default()
    };
    let mut numbered = tx(17, (2026, 1, 1), -100, "A", "K");
    numbered.number = "2026-0007".to_string();
    let report = export_csv(&[numbered], &settings).expect("platné");
    let header = report.csv.lines().next().unwrap_or_default();
    assert_eq!(
        header, "Dátum,Príjemca,Typ,Suma,Kategória,Podkategória,Poznámky,Číslo,Tagy",
        "`Číslo` je posledný stĺpec základného bloka, pred `Tagy`"
    );
    assert!(
        header.contains("Číslo"),
        "export musí písať stĺpec čísla: {header}"
    );

    let preview = parse_back(&report.csv, &mirror(&settings));
    assert_eq!(preview.rows.len(), 1);
    assert_eq!(
        preview.rows[0].number, "2026-0007",
        "N-3: číslo sa vráti, nie je prázdne"
    );
}

// ---------------------------------------------------------------------------
// 9) asymetria: kategória povinná len pre import
// ---------------------------------------------------------------------------

/// **Export akceptuje záznam bez kategórie, import ho odmietne.** Modul
/// WI 225 to píše vedome (`category_path` prázdny = záznam bez kategórie),
/// WI 222 má `Kategória` povinnú. Round-trip teda taký záznam **nestratí
/// ticho** — parser ho oznámi ako `csv_missing_category` a nevypočíta ho do
/// súčtov. Test fixuje obe strany.
#[test]
fn bez_kategorie_export_zapise_a_parser_odmietne_csv_missing_category() {
    let no_category = tx(18, (2026, 1, 1), -100, "A", "");
    let report = export_csv(&[no_category], &ExportSettings::default()).expect("platné");
    assert_eq!(report.rows_written, 1, "export kategóriu nevyžaduje");
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert!(
        report.csv.contains(",,\n"),
        "kategória je prázdna bunka: {}",
        report.csv
    );

    let preview = parse_back(&report.csv, &CsvSettings::default());
    assert_eq!(preview.total_rows, 1, "riadok parser vidí");
    assert!(preview.rows.is_empty(), "riadok neprešiel validáciou");
    assert_eq!(preview.errors.len(), 1);
    assert_eq!(preview.errors[0].code, "csv_missing_category");
    assert_eq!(preview.income_total_i64, 0);
    assert_eq!(preview.expense_total_i64, 0);
}

// ---------------------------------------------------------------------------
// 10) voliteľné stĺce: Tagy a UDF
// ---------------------------------------------------------------------------

/// **`Tagy` round-tripujú ako jedna bunka.** Export spája tagy `TAG_SEPARATOR`-om
/// (rozhodnutie WI 225, doc 1019 §6 ho nedefinuje), import má kanonické pole
/// `Tags` a vráti bunku ako reťazec — bez rozdelenia na jednotlivé tagy. Pri
/// oddeľovači `,` sa bunka uzavrie, pri `;` nie, výsledok je rovnaký.
#[test]
fn tagy_round_trip_jako_jeden_retazec_pri_oboch_oddelovacoch() {
    for delimiter in [',', ';'] {
        let settings = ExportSettings {
            include_tags: true,
            delimiter,
            ..ExportSettings::default()
        };
        let mut tagged = tx(19, (2026, 1, 1), -100, "A", "K");
        tagged.tags = vec!["dovoz".to_string(), "kritické".to_string()];
        let report = export_csv(&[tagged], &settings).expect("platné");
        let joined = format!("dovoz{TAG_SEPARATOR}kritické");
        assert!(
            report.csv.contains(&joined) || report.csv.contains(&format!("\"{joined}\"")),
            "tagy v bunke: {}",
            report.csv
        );

        let preview = parse_back(&report.csv, &mirror(&settings));
        assert!(preview.errors.is_empty(), "{:?}", preview.errors);
        assert_eq!(preview.rows[0].tags, joined, "oddeľovač {delimiter}");
        // `Tagy` import pozná — nie sú medzi ignorovanými stĺpcami
        assert!(!ignored_columns(&preview).iter().any(|c| c == "Tagy"));
    }
}

/// **`UDF:<id>` sa pri importe ignoruje.** Export píše stĺpce vlastných polí
/// strojovým tokenom `UDF:<id>` a modul WI 225 tvrdí, že ich WI 222
/// „spoznáva podľa prefixu `udf:`“ — realita je, že ich **spoznáva ako
/// vlastné pole a zahodí** s varovaním `ignored_udf`. Hodnota sa do náhľadu
/// nedostane. Test fixuje realitu (nie je to chyba, je to strata).
#[test]
fn udf_stlpec_export_pise_a_parser_hlasi_ignored_udf() {
    let settings = ExportSettings {
        include_udf: true,
        ..ExportSettings::default()
    };
    let mut with_udf = tx(20, (2026, 1, 1), -100, "A", "K");
    with_udf.udf = vec![
        ("id9".to_string(), "deväť".to_string()),
        ("farba".to_string(), "modrá".to_string()),
    ];
    let report = export_csv(&[with_udf], &settings).expect("platné");
    let header = report.csv.lines().next().unwrap_or_default();
    assert!(
        header.ends_with(",UDF:farba,UDF:id9"),
        "stĺce UDF sú zoradené podľa id: {header}"
    );

    let preview = parse_back(&report.csv, &mirror(&settings));
    assert!(preview.errors.is_empty(), "{:?}", preview.errors);
    assert_eq!(preview.rows.len(), 1);
    assert!(
        preview
            .warnings
            .iter()
            .any(|w| w.starts_with("ignored_udf: stĺpec `UDF:farba`")),
        "hodnota sa neimportuje: {:?}",
        preview.warnings
    );
    assert!(preview
        .warnings
        .iter()
        .any(|w| w.starts_with("ignored_udf: stĺpec `UDF:id9`")));
    // žiadne pole náhľadu hodnotu neobsahuje
    let row = &preview.rows[0];
    for text in [&row.payee, &row.notes, &row.number, &row.tags] {
        assert!(!text.contains("modrá") && !text.contains("deväť"), "{text}");
    }
}

// ---------------------------------------------------------------------------
// 11) prevod: export prepíše príjemcu, CSV nemá značku prevodu
// ---------------------------------------------------------------------------

/// **Prevod (`transfer_to`):** export dá názov druhého účtu do `Príjemcu` a
/// **prepíše** pôvodného príjemcu (MMEX drží príjemcu prevodu v tomto
/// stĺpci). CSV nemá žiadnu značku prevodu, preto round-trip vráti názov
/// účtu ako **bežného príjemcu** a interná poznámka zmizne. Smer je riadený
/// znamienkom, ktoré už N-1 stratilo.
#[test]
fn prevod_export_prepise_payee_a_csv_nema_znacku_prevodu() {
    let mut transfer = tx(21, (2026, 3, 10), -50000, "interná poznámka", "");
    transfer.transfer_to = Some("Učet 2".to_string());
    transfer.category_path = "Prevod".to_string();

    let report = export_csv(&[transfer], &ExportSettings::default()).expect("platné");
    assert!(
        report.csv.contains(",Učet 2,Withdrawal,"),
        "príjemcu prepísal účet: {}",
        report.csv
    );
    assert!(
        !report.csv.contains("interná poznámka"),
        "pôvodný príjemca sa nezapíše: {}",
        report.csv
    );

    let preview = parse_back(&report.csv, &CsvSettings::default());
    assert!(preview.errors.is_empty(), "{:?}", preview.errors);
    assert_eq!(preview.rows[0].payee, "Učet 2");
    assert_eq!(
        preview.rows[0].amount_i64, -50000,
        "N-1: smer prevodu drží `Typ`, nie znamienko v bunke"
    );
    assert_eq!(preview.rows[0].category_path, vec!["Prevod".to_string()]);
}

// ---------------------------------------------------------------------------
// 12) split (rovnaký source_id) a detekcia duplikátov importu
// ---------------------------------------------------------------------------

/// **Split = viac `ExportTx` s tým istým `source_id`** (rozhodnutie WI 225):
/// export z nich urobí samostatné riadky a `source_id` v CSV nie je stĺpec.
/// Import ich vidí ako dva nezávislé riadky so **správnymi sumami** — split
/// sa cez CSV nestratí, len sa z neho stanú dva záznamy. Detekcia duplikátov
/// (dátum+suma+príjemca+poznámka, MMEX 1.9.2) ich **nevyhlási** za duplikát,
/// lebo sumy sa líšia.
#[test]
fn split_riadky_s_rovnakym_source_id_round_trip_bez_duplicate_row() {
    let splits = vec![
        tx(22, (2026, 2, 1), -10000, "Dovoz", "Jedlo"),
        tx(22, (2026, 2, 1), -2550, "Dovoz", "Doprava"),
    ];
    let report = export_csv(&splits, &ExportSettings::default()).expect("platné");
    assert_eq!(report.rows_written, 2, "split sú dva riadky");

    let preview = parse_back(&report.csv, &CsvSettings::default());
    assert_eq!(preview.rows.len(), 2, "oba riadky sú čitateľné");
    assert_eq!(preview.rows[0].amount_i64, -10000);
    assert_eq!(preview.rows[1].amount_i64, -2550);
    assert_eq!(preview.expense_total_i64, -12550, "oba riadky sú výdaj");
    assert_eq!(preview.income_total_i64, 0);
    assert!(
        !preview
            .warnings
            .iter()
            .any(|w| w.starts_with("duplicate_row:")),
        "líšia sa sumy → nie je duplikát: {:?}",
        preview.warnings
    );
}

/// **Hranica detekcie duplikátov:** dva záznamy s rôznym `source_id`, ale
/// zhodným dátumom+sumou+príjemcom+poznámkou, sú pre export oba platné
/// (identické riadky sú platné, `source_id` nie je kľúč) a import pred ne
/// varuje `duplicate_row`. Round-trip ich oba vráti.
#[test]
fn identicke_riadky_export_pise_a_parser_varuje_duplicate_row() {
    let twins = vec![
        tx(23, (2026, 2, 2), -10000, "Dovoz", "Jedlo"),
        tx(24, (2026, 2, 2), -10000, "Dovoz", "Jedlo"),
    ];
    let report = export_csv(&twins, &ExportSettings::default()).expect("platné");
    assert_eq!(report.rows_written, 2);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);

    let preview = parse_back(&report.csv, &CsvSettings::default());
    assert_eq!(preview.rows.len(), 2, "varovanie neodstráni riadok");
    assert!(
        preview
            .warnings
            .iter()
            .any(|w| w.starts_with("duplicate_row:")),
        "rovnaký dátum+suma+príjemca+poznámka: {:?}",
        preview.warnings
    );
}

// ---------------------------------------------------------------------------
// 13) N-1: smer z `Typ` — slovenské mená, neznáma hodnota, spor so znamienkom
// ---------------------------------------------------------------------------

/// **Smer slovenskými slovami (`Výber`/`Vklad`) round-tripuje.** Export píše
/// nepreložený token `Withdrawal`/`Deposit` (D-136), ale import akceptuje aj
/// slovenské mená: používateľ, ktorý si CSV upravil v tabuľkách a prepísal
/// `Typ` po slovensky, nesmie dostať prehodený smer ani tichý default.
#[test]
fn smer_typ_sk_slova_vyber_vklad_round_trip() {
    let csv = "Dátum,Príjemca,Typ,Suma,Kategória,Podkategória,Poznámky,Číslo\n\
               2026-01-05,Pekáreň,Výber,1250.50,Jedlo,ranné,,INV-1\n\
               2026-01-07,Zamestnávateľ,Vklad,1500.00,Príjem,,,\n";
    let preview = preview_csv(csv.as_bytes(), &CsvSettings::default(), None)
        .expect("SK `Typ` sa musí importovať");
    assert!(preview.errors.is_empty(), "{:?}", preview.errors);
    assert_eq!(preview.rows.len(), 2);
    assert_eq!(preview.rows[0].amount_i64, -125050, "`Výber` → záporné");
    assert_eq!(preview.rows[1].amount_i64, 150000, "`Vklad` → kladné");
    assert_eq!(preview.rows[0].number, "INV-1", "N-3: `Číslo` sa číta");
    assert_eq!(preview.income_total_i64, 150000);
    assert_eq!(preview.expense_total_i64, -125050);
}

/// **Neznáma hodnota `Typ` je menovitá chyba riadku** `csv_unknown_direction`,
/// nie tichý default (D-64). Riadok sa nevypočíta do súčtov; susedné riadky
/// správné zostávajú.
#[test]
fn neznamy_smer_typ_csv_unknown_direction() {
    let csv = "Dátum,Príjemca,Typ,Suma,Kategória,Podkategória,Poznámky,Číslo\n\
               2026-01-05,Nieco,Payment,9.90,Doprava,,,\n\
               2026-01-06,Iné,Withdrawal,1.00,Doprava,,,\n";
    let preview = preview_csv(csv.as_bytes(), &CsvSettings::default(), None)
        .expect("chyba riadku neukončuje náhľad");
    assert_eq!(preview.rows.len(), 1, "riadok s neznámym smerom neprešiel");
    assert_eq!(preview.errors.len(), 1);
    assert_eq!(preview.errors[0].code, "csv_unknown_direction");
    assert!(
        preview.errors[0].detail.contains("Payment"),
        "detail menuje hodnotu: {:?}",
        preview.errors[0]
    );
    // druhý riadok (`Withdrawal`) správný zostáva a počíta sa do výdajov
    assert_eq!(preview.income_total_i64, 0);
    assert_eq!(preview.expense_total_i64, -100);
}

/// **Smer a znamienko musia súhlasiť** — inak je riadok
/// `csv_direction_conflict`. Znamienko v bunke (`-5.00`, `+5.00`) aj stĺpec
/// `Výber`/`Vklad` sú tvrdenia o znamienku; `Typ` k nim musí súhlasiť.
/// Zhoda je naopak platná: `-5.00` + `Withdrawal` je bežný zápis z iných
/// nástrojov a nesmie byť odmietnutý.
#[test]
fn spor_smeru_so_znamienkom_csv_direction_conflict() {
    let header = "Dátum,Príjemca,Typ,Suma,Kategória,Podkategória,Poznámky,Číslo\n";

    // (a) `-5.00` + `Deposit` → spor
    let a = preview_csv(
        format!("{header}2026-01-05,A,Deposit,-5.00,K,,,\n").as_bytes(),
        &CsvSettings::default(),
        None,
    )
    .expect("chyba riadku nie je chyba náhľadu");
    assert_eq!(a.errors.len(), 1, "{:?}", a.errors);
    assert_eq!(a.errors[0].code, "csv_direction_conflict");
    assert!(a.rows.is_empty());

    // (b) `+5.00` + `Withdrawal` → spor
    let b = preview_csv(
        format!("{header}2026-01-05,B,Withdrawal,+5.00,K,,,\n").as_bytes(),
        &CsvSettings::default(),
        None,
    )
    .expect("chyba riadku nie je chyba náhľadu");
    assert_eq!(b.errors.len(), 1, "{:?}", b.errors);
    assert_eq!(b.errors[0].code, "csv_direction_conflict");

    // (c) `-5.00` + `Withdrawal` → v poriadku, znamienko sa neprepíše
    let ok = preview_csv(
        format!("{header}2026-01-05,C,Withdrawal,-5.00,K,,,\n").as_bytes(),
        &CsvSettings::default(),
        None,
    )
    .expect("zhoda smeru a znamienka musí prejsť");
    assert!(ok.errors.is_empty(), "{:?}", ok.errors);
    assert_eq!(ok.rows[0].amount_i64, -500);

    // (d) stĺpec `Výber` je tvrdenie tiež: `Výber` + `Typ` = `Vklad` → spor
    let mode_header = "Dátum,Príjemca,Typ,Výber,Kategória,Podkategória,Poznámky,Číslo\n";
    let d = preview_csv(
        format!("{mode_header}2026-01-05,D,Vklad,5.00,K,,,\n").as_bytes(),
        &CsvSettings::default(),
        None,
    )
    .expect("chyba riadku nie je chyba náhľadu");
    assert_eq!(d.errors.len(), 1, "{:?}", d.errors);
    assert_eq!(d.errors[0].code, "csv_direction_conflict");
    assert_eq!(d.income_total_i64, 0);
    assert_eq!(d.expense_total_i64, 0);
}

/// **`Typ` nie je režim sumy.** Stĺpec `Typ` bez `Sumy`/`Výberu`/`Vkladu`
/// nespĺňa povinnú sumu: `map_missing_field` menovite vracia
/// `amount|withdrawal|deposit`. Toto je hranica rozhodnutia D-140 —
/// `Direction` hovorí **smer**, nie **kde je suma**.
#[test]
fn typ_nie_rezim_sumy_chybajuca_suma_map_missing_field() {
    let csv = "Dátum,Príjemca,Typ,Kategória\n2026-01-05,A,Withdrawal,K\n";
    let error = preview_csv(csv.as_bytes(), &CsvSettings::default(), None)
        .expect_err("`Typ` sám nesmie znamenať sumu");
    match error {
        PreviewError::Map(MapError::MissingField { missing }) => {
            assert!(
                missing.contains(&"amount|withdrawal|deposit"),
                "chýbajúce polia: {missing:?}"
            );
        }
        other => panic!("inaká chyba: {other}"),
    }
}

// ---------------------------------------------------------------------------
// 14) N-2: dedukcia cesty z `Kategória` + `Podkategória`
// ---------------------------------------------------------------------------

/// **Dedukcia cesty (N-2):** prázdna `Podkategória` je plochá kategória
/// (export ju píše prázdnu pri ceste s jedným segmentom); prázdna `Kategória`
/// = berie sa sama `Podkategória`; `Kategória` **s `:`** a zároveň neprázdna
/// `Podkategória` sú dve pravdy o jednej ceste → `csv_category_conflict`.
/// Náš export `:` do `Kategórie` nikdy nedáva, takže taký súbor je cudzí a
/// zlepovať ho znamenalo vymyslieť si poradie.
#[test]
fn n2_dedukcia_cesty_prazdna_podkategoria_a_conflict() {
    let header = "Dátum,Príjemca,Typ,Suma,Kategória,Podkategória,Poznámky,Číslo\n";

    // (a) plochá cesta: `Podkategória` prázdna
    let flat = preview_csv(
        format!("{header}2026-01-05,A,Withdrawal,1.00,Jedlo,,,\n").as_bytes(),
        &CsvSettings::default(),
        None,
    )
    .expect("plochá kategória musí prejsť");
    assert_eq!(flat.rows[0].category_path, vec!["Jedlo".to_string()]);

    // (b) `Kategória` prázdna → berie sa `Podkategória`
    let only_sub = preview_csv(
        format!("{header}2026-01-05,B,Withdrawal,1.00,,Vecery:Ryby,,\n").as_bytes(),
        &CsvSettings::default(),
        None,
    )
    .expect("`Podkategória` sama stačí");
    assert_eq!(
        only_sub.rows[0].category_path,
        vec!["Vecery".to_string(), "Ryby".to_string()]
    );

    // (c) `:` v `Kategórii` + neprázdna `Podkategória` → konflikt
    let conflict = preview_csv(
        format!("{header}2026-01-05,C,Withdrawal,1.00,Jedlo:Vecery,Ryby,,\n").as_bytes(),
        &CsvSettings::default(),
        None,
    )
    .expect("konflikt kategórie je chyba riadku, nie náhľadu");
    assert!(conflict.rows.is_empty(), "{:?}", conflict.rows);
    assert_eq!(conflict.errors.len(), 1);
    assert_eq!(conflict.errors[0].code, "csv_category_conflict");
    assert_eq!(conflict.income_total_i64, 0);
    assert_eq!(conflict.expense_total_i64, 0);

    // (d) `:` v `Kategórii` a PRÁZDNA `Podkategória` nie je konflikt:
    //     cudzí súbor môže mať celú cestu v jednom stĺpci a to je jednoznačné
    let colon_only = preview_csv(
        format!("{header}2026-01-05,D,Withdrawal,1.00,Jedlo:Vecery,,, \n").as_bytes(),
        &CsvSettings::default(),
        None,
    )
    .expect(" jedna cesta v `Kategórii` je jednoznačná");
    assert_eq!(
        colon_only.rows[0].category_path,
        vec!["Jedlo".to_string(), "Vecery".to_string()]
    );
}

// ---------------------------------------------------------------------------
// 15) uzatvorenie množiny hodnôt `Typ`
// ---------------------------------------------------------------------------

/// `Direction::parse` akceptuje **presne** to, čo export píše
/// ([`TYPE_WITHDRAWAL`]/[`TYPE_DEPOSIT`]) plus slovenské mená — case-insensitive
/// a po orezaní, lebo aj tokenová tabuľka hlavičiek je case-insensitive.
/// **Diakritika sa ne skladuje:** `vyber` nie je `výber`, rovnako ako
/// `kategoria` nie je `kategória` — otvorená množina by znamenala, že
/// import háda, čo mal používateľ na mysle.
#[test]
fn direction_parse_akceptuje_presne_to_co_export_pise() {
    assert_eq!(
        Direction::parse(TYPE_WITHDRAWAL),
        Some(Direction::Withdrawal)
    );
    assert_eq!(Direction::parse(TYPE_DEPOSIT), Some(Direction::Deposit));
    for (token, expected) in DIRECTION_TOKENS {
        assert_eq!(Direction::parse(token), Some(*expected), "token `{token}`");
    }
    assert_eq!(
        Direction::parse("  withdrawal "),
        Some(Direction::Withdrawal)
    );
    assert_eq!(Direction::parse("DEPOSIT"), Some(Direction::Deposit));
    assert_eq!(Direction::parse("VÝBER"), Some(Direction::Withdrawal));
    assert_eq!(Direction::parse("vklad"), Some(Direction::Deposit));

    assert_eq!(Direction::parse("vyber"), None, "diakritika sa neskladuje");
    assert_eq!(Direction::parse("Payment"), None);
    assert_eq!(Direction::parse("transfer"), None);
    assert_eq!(Direction::parse(""), None);
}
