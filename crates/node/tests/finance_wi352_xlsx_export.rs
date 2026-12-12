#![cfg(feature = "module-finance")]
//! **WI 352:** export transakcií a faktúr do **XLSX** (`?format=xlsx`).
//!
//! Karta sľubuje sedem vecí, tento súbor ich strážie menovite:
//!
//! 1. **Round-trip:** uzol vygeneruje bajty, `calamine` ich otvorí a bunky
//!    sa rovnajú tomu, čo v tom istom nastavení vygeneruje **CSV generátor**
//!    — sumy ≤ 15 platných cifier **bajtovo**.
//! 2. **Hranica hybridu:** 15 platných cifier → numerická bunka,
//!    16 platných cifier → textová bunka s presným reťazcom. Obe pinované
//!    konkrétnymi hodnotami, nie vlastnosťou.
//! 3. **Hodnota sa počíta z kanonického reťazca, nie z `minor as f64 /
//!    10^scale`:** existuje hodnota, pri ktorej sa naívny f64 výpočet mýli,
//!    a test ju pinuje.
//! 4. **Dátumová bunka** je sekvenčný deň (číslo), nie reťazec, a maska
//!    knihy mení zobrazenie, nie deň.
//! 5. **REST:** `?format=xlsx` = 200 a magic `PK\x03\x04` (OOXML je ZIP),
//!    nie 400.
//! 6. **Prázdna kniha** → platný XLSX s hlavičkou, nie chyba (WI 216).
//! 7. **Hlavičky:** XLSX a CSV čítajú **týnz istý zdroj** — SK aj EN.
//!
//! Dáta sú syntetické; **žiadna binárna fixtúra** sa do repozitára nedostáva
//! (kontraktové fixtúry sa WI 352 nedotýka, `.gitlab-ci.yml` sa nemení).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use calamine::{open_workbook_from_rs, Data, Range, Reader, Xlsx};
use myhsn_core::identity::DevicePublicKey;
use node::api::SharedStore;
use node::modules::finance_csv::DateFormat;
use node::modules::finance_csv_export::{export_csv, ExportSettings, ExportTx};
use node::modules::finance_invoice_export::{
    export_invoices, ExportInvoice, InvoiceExportSettings, HEADERS as INVOICE_HEADERS,
};
use node::modules::finance_xlsx_export::{
    amount_cell, amount_number, excel_serial_day, export_xlsx, number_format_for_scale,
    significant_digits, AmountCell, MAX_SIGNIFICANT_DIGITS, SHEET_INVOICES, SHEET_TRANSACTIONS,
};
use node::store::Store;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::Cursor;
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

/// Magic hlavička ZIP kontajnera. XLSX je OOXML = ZIP; test preto kontroluje
/// format súboru, nie len príponu a content-type (rovnaké merítko ako
/// `SQLite format 3\0` pri `.mmb`, WI 252).
const ZIP_MAGIC: &[u8] = b"PK\x03\x04";

/// Stĺpce listu transakcií (poradie je kontrakt CSV generátora, WI 225/240).
const COL_DATE: usize = 0;
const COL_AMOUNT: usize = 3;

// ---------------------------------------------------------------------------
// helpery: XLSX na bajtoch, nie na disku
// ---------------------------------------------------------------------------

fn open_xlsx(bytes: Vec<u8>) -> Xlsx<Cursor<Vec<u8>>> {
    assert!(
        bytes.starts_with(ZIP_MAGIC),
        "generátor nevyplil ZIP kontajner (prvých 8 bajtov: {:?})",
        &bytes[..bytes.len().min(8)]
    );
    open_workbook_from_rs(Cursor::new(bytes)).expect("calamine nedokáže otvoriť vygenerovaný XLSX")
}

fn sheet(workbook: &mut Xlsx<Cursor<Vec<u8>>>, name: &str) -> Range<Data> {
    workbook
        .worksheet_range(name)
        .unwrap_or_else(|e| panic!("workbook neobsahuje list `{name}`: {e}"))
}

/// Bunka na (riadok, stĺpec). `Range::get` berie `usize`; kalendárne aj
/// peňažné bunky sa čítajú cez tento jeden helper, aby sa porovnanie
/// nedalo rozodiť typom indexu.
fn cell(range: &Range<Data>, row: usize, col: usize) -> Data {
    range.get((row, col)).cloned().unwrap_or(Data::Empty)
}

/// Sekvenčný deň z dátumovej bunky. `calamine` číta bunku, ktorej formát je
/// `yyyy-mm-dd`, ako `Data::DateTime(ExcelDateTime)` — nie ako `Data::Float`.
/// Oboje znamená to isté: v `<v>` je **číslo**, nie reťazec, a `DateTime` je
/// navyše dôkaz, že čítač bunku rozpoznal ako dátum (formát sedí). `None`
/// znamená, že bunka číslom nie je — a to je presne to, čo testy odmietajú.
fn serial_of(data: &Data) -> Option<f64> {
    match data {
        Data::Float(v) => Some(*v),
        Data::Int(v) => Some(*v as f64),
        Data::DateTime(dt) => Some(dt.as_f64()),
        _ => None,
    }
}

/// Bunka ako text pre porovnanie s CSV. Prázdna bunka XLSX je `Empty`,
/// prázdna bunka CSV je `""` — to isté tvrdenie, preto sa zrovnávajú na `""`.
fn text_of(data: &Data) -> String {
    match data {
        Data::Empty => String::new(),
        Data::String(s) => s.clone(),
        other => format!("{other:?}"),
    }
}

/// Minimálny RFC 4180 rozdeľovač riadka — test potrebuje porovnať **bunky**
/// CSV generátora s bunkami XLSX, nie surové riadky. (Vlastný parser je
/// tu preto, lebo by inak porovnanie záviselo od toho, či si náhodné dáta
/// vyžiadali úvodzovky.)
fn split_csv_line(line: &str, delimiter: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    current.push('"');
                    chars.next();
                } else {
                    quoted = false;
                }
            } else {
                current.push(c);
            }
        } else if c == '"' {
            quoted = true;
        } else if c == delimiter {
            out.push(std::mem::take(&mut current));
        } else {
            current.push(c);
        }
    }
    out.push(current);
    out
}

fn csv_table(csv: &str, delimiter: char) -> Vec<Vec<String>> {
    csv.lines().map(|l| split_csv_line(l, delimiter)).collect()
}

fn tx(source_id: i64, year: i64, month: u32, day: u32, amount: i64, payee: &str) -> ExportTx {
    ExportTx {
        source_id,
        year,
        month,
        day,
        payee: payee.to_string(),
        amount_i64: amount,
        notes: format!("poznámka {source_id}"),
        number: format!("#{source_id}"),
        ..Default::default()
    }
}

fn settings(scale: usize) -> ExportSettings {
    ExportSettings {
        currency_scale: scale,
        ..Default::default()
    }
}

fn invoice_settings() -> InvoiceExportSettings {
    let mut scales = BTreeMap::new();
    scales.insert("EUR".to_string(), 2usize);
    InvoiceExportSettings {
        currency_scales: scales,
        ..Default::default()
    }
}

/// Formátuje numerickú bunku na mierku tak, ako by ju zobrazil formát
/// `#,##0.0…` bez grupovania — teda tak, ako píše CSV.
fn render_number(value: f64, scale: usize) -> String {
    format!("{value:.scale$}")
}

// ---------------------------------------------------------------------------
// 1. round-trip: XLSX bunky = CSV bunky (sumy ≤ 15 cifier bajtovo)
// ---------------------------------------------------------------------------

#[test]
fn wi352_roundtrip_tx_bunky_sedia_csv() {
    // Všetky sumy majú ≤ 15 platných cifier → numerické bunky.
    let rows = vec![
        tx(1, 2026, 3, 1, -1250, "Albert"),          // 12.50   → 4 cifry
        tx(2, 2026, 3, 5, 10000, "Zamestnávateľ"),   // 100.00  → 5 cifier
        tx(3, 2026, 2, 20, 5, "Kaviareň"),           // 0.05    → 1 cifra
        tx(4, 2026, 3, 10, 0, "Nulová"),             // 0.00    → 0 cifier
        tx(5, 2026, 4, 1, -999999999999999, "Max"),  // 15 cifier
        tx(6, 2026, 4, 2, 123456789012345, "Hranica"), // 15 cifier
    ];
    let s = settings(2);

    let csv = export_csv(&rows, &s).expect("CSV export");
    let bytes = export_xlsx(&rows, &s, &[], &InvoiceExportSettings::default())
        .expect("XLSX export zlyhal");

    let mut workbook = open_xlsx(bytes);
    let tx_sheet = sheet(&mut workbook, SHEET_TRANSACTIONS);
    let table = csv_table(&csv.csv, s.delimiter);

    assert_eq!(
        tx_sheet.height(),
        table.len(),
        "počet riadkov XLSX a CSV sa nezhoduje"
    );
    assert_eq!(
        tx_sheet.width(),
        table[0].len(),
        "počet stĺpcov XLSX a CSV sa nezhoduje"
    );

    for (row, csv_cells) in table.iter().enumerate() {
        for (col, csv_cell) in csv_cells.iter().enumerate() {
            let here = cell(&tx_sheet, row, col);
            if row > 0 && col == COL_AMOUNT {
                // Suma: numerická bunka, ktorej zobrazenie na mierku MUSÍ
                // byť zhodné s CSV reťazcom bajt po bajte.
                let value = match here {
                    Data::Float(v) => v,
                    Data::Int(v) => v as f64,
                    other => panic!(
                        "riadok {row}: suma ≤ 15 cifier nie je numerická bunka, ale {other:?}"
                    ),
                };
                assert_eq!(
                    render_number(value, s.currency_scale),
                    *csv_cell,
                    "riadok {row}: numerická bunka sa nezhoduje s CSV reťazcom"
                );
            } else if row > 0 && col == COL_DATE {
                // Dátum je číslo (sekvenčný deň), nie text — ktorým dňom,
                // to strážia samostatné testy.
                assert!(
                    serial_of(&here).is_some(),
                    "riadok {row}: dátumová bunka nie je číslo: {here:?}"
                );
            } else {
                assert_eq!(
                    text_of(&here),
                    *csv_cell,
                    "riadok {row} stĺpec {col}: textová bunka sa nezhoduje s CSV"
                );
            }
        }
    }
}

/// **MYHSN-159 (guard):** `export_xlsx` je bajtovo reprodukovateľný — dve
/// volania tej istej datasety v **rôznych sekundách** musia dať identické
/// bajty. `rust_xlsxwriter` inak do `docProps/core.xml` píše
/// `dcterms:created`/`dcterms:modified` z `DocProperties::new()` =
/// `ExcelDateTime::utc_now()` s precíznosťou na sekundy, takže round-trip
/// test WI 534 (`wi534_roundtrip_bajty_s_priamym_exportom`: bajty v ZIP-e ==
/// bajty priameho exportu) raz za čas zlyhá, keď sa dva rendery stretnú
/// across sekundovú hranicu. Sleep 1.1 s zaručí, že volania padnú do
/// rôznych sekúnd — bez fixu test zlyhá deterministicky, s fixom (pinované
/// DocProperties) zelený.
#[test]
fn wi352_xlsx_export_je_bajtovo_reprodukovatelny() {
    let rows = vec![tx(1, 2026, 3, 1, -1250, "Albert"), tx(2, 2026, 3, 5, 10000, "Firma")];
    let s = settings(2);
    let first = export_xlsx(&rows, &s, &[], &InvoiceExportSettings::default())
        .expect("XLSX export 1");
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let second = export_xlsx(&rows, &s, &[], &InvoiceExportSettings::default())
        .expect("XLSX export 2");
    assert_eq!(
        first, second,
        "bajtová reprodukovateľnosť: dva rendery tej istej datasety v \
         rôznych sekundách sa musia rovnať bajt po bajte (MYHSN-159)"
    );
}

#[test]
fn wi352_roundtrip_mierky_0_az_4() {
    // Mierka 0..=4 je uzavretý rozsah exportu (`MAX_CURRENCY_SCALE`).
    // Round-trip musí platiť v každej, nie len vo východzej 2.
    for scale in 0..=4usize {
        let rows = vec![tx(1, 2026, 5, 6, 1234567890123, "Miera")];
        let s = ExportSettings {
            currency_scale: scale,
            ..Default::default()
        };
        let csv = export_csv(&rows, &s).expect("CSV");
        let bytes = export_xlsx(&rows, &s, &[], &InvoiceExportSettings::default())
            .expect("XLSX");
        let mut workbook = open_xlsx(bytes);
        let tx_sheet = sheet(&mut workbook, SHEET_TRANSACTIONS);
        let here = cell(&tx_sheet, 1, COL_AMOUNT);
        let value = match here {
            Data::Float(v) => v,
            Data::Int(v) => v as f64,
            other => panic!("mierka {scale}: suma nie je numerická bunka: {other:?}"),
        };
        let csv_amount = &csv_table(&csv.csv, s.delimiter)[1][COL_AMOUNT];
        assert_eq!(
            render_number(value, scale),
            *csv_amount,
            "mierka {scale}: numerická bunka sa nezhoduje s CSV"
        );
    }
}

// ---------------------------------------------------------------------------
// 2. hranica hybridu: 15 cifier = číslo, 16 cifier = text
// ---------------------------------------------------------------------------

#[test]
fn wi352_hranica_15_cifier_numericka_bunka() {
    // 123456789012345 minor pri mierke 2 → `1234567890123.45` → 15 cifier.
    let rows = vec![tx(1, 2026, 3, 1, 123456789012345, "Hranica zdola")];
    let s = settings(2);
    let bytes = export_xlsx(&rows, &s, &[], &InvoiceExportSettings::default()).expect("XLSX");
    let mut workbook = open_xlsx(bytes);
    let tx_sheet = sheet(&mut workbook, SHEET_TRANSACTIONS);

    let here = cell(&tx_sheet, 1, COL_AMOUNT);
    assert!(
        matches!(here, Data::Float(_) | Data::Int(_)),
        "15 platných cifier MUSÍ byť numerická bunka, dostali sme {here:?}"
    );
    assert_eq!(significant_digits("1234567890123.45"), 15);
}

#[test]
fn wi352_hranica_16_cifier_textova_bunka_s_presnym_retezcom() {
    // 1234567890123456 minor pri mierke 2 → `12345678901234.56` → 16 cifier.
    let rows = vec![tx(1, 2026, 3, 1, 1234567890123456, "Hranica zhora")];
    let s = settings(2);
    let csv = export_csv(&rows, &s).expect("CSV");
    let bytes = export_xlsx(&rows, &s, &[], &InvoiceExportSettings::default()).expect("XLSX");
    let mut workbook = open_xlsx(bytes);
    let tx_sheet = sheet(&mut workbook, SHEET_TRANSACTIONS);

    let here = cell(&tx_sheet, 1, COL_AMOUNT);
    let Data::String(text) = &here else {
        panic!("16 platných cifier MUSÍ byť textová bunka, dostali sme {here:?}");
    };
    assert_eq!(significant_digits(text), 16);
    assert_eq!(
        text,
        &csv_table(&csv.csv, s.delimiter)[1][COL_AMOUNT],
        "textová bunka sa nezhoduje s presným CSV reťazcom"
    );
}

#[test]
fn wi352_definicia_platnych_cifier() {
    // Definícia z karty: cifry celého čísla po odstránení čiarky a
    // počiatočných núl. Pinuje ju menovite, aby sa nedala prepísať.
    assert_eq!(significant_digits("1250.50"), 6);
    assert_eq!(significant_digits("0.05"), 1);
    assert_eq!(significant_digits("0.00"), 0);
    assert_eq!(significant_digits("0"), 0);
    assert_eq!(significant_digits("100"), 3); // koncové nuly SA mažú
    assert_eq!(significant_digits("-90071992547409.93"), 16);
    assert_eq!(significant_digits("1234567890123.45"), 15);
    assert_eq!(significant_digits("12345678901234.56"), 16);

    // Hranica je presne 15/16, nie 14/15 ani 16/17.
    assert_eq!(MAX_SIGNIFICANT_DIGITS, 15);
    assert!(matches!(
        amount_cell(123456789012345, 2, "1234567890123.45"),
        AmountCell::Number(_)
    ));
    assert!(matches!(
        amount_cell(1234567890123456, 2, "12345678901234.56"),
        AmountCell::Text(_)
    ));
}

// ---------------------------------------------------------------------------
// 3. hodnota z kanonického reťazca, nie z `minor as f64 / 10^scale`
// ---------------------------------------------------------------------------

#[test]
fn wi352_hodnota_z_retezca_nie_z_divizia_minor() {
    // Konkrétna hodnota, pri ktorej sa naívny f64 výpočet mýli:
    //   minor = 9007199254740993, mierka 2
    //   kanonický reťazec = "90071992547409.93"   (16 platných cifier)
    //   9007199254740993 as f64 = 9007199254740992.0 (pod 2^53 sa nezmestí)
    //   → naive delenie dá double, ktorý sa na mierku formátuje ako
    //     "90071992547409.92", teda INÝ reťazec než kanonický.
    const MINOR: i64 = 9007199254740993;
    const SCALE: usize = 2;
    const CANONICAL: &str = "90071992547409.93";

    // `amount_number` je **jediné miesto**, kde z peňažnej bunky vznikne
    // `f64`. Pinuje sa priamo, lebo hybrid do numerickej bunky pustí len
    // sumy do 15 cifier a tie obe cesty vypočítajú rovnako — mutácia
    // „použi minor units" by inokde nesčervenie.
    let from_helper =
        amount_number(MINOR, SCALE, CANONICAL).expect("kanonický reťazec je platné číslo");
    let from_division = MINOR as f64 / 10f64.powi(SCALE as i32);

    assert_ne!(
        from_helper, from_division,
        "kanonický reťazec aj naívna divícia dali rovnaké double — test prestal rozlišovať"
    );
    assert_eq!(
        render_number(from_helper, SCALE),
        "90071992547409.94",
        "výpočet z kanonického reťazca sa formátuje inak, než je najbližšie double k {CANONICAL}"
    );
    assert_eq!(
        render_number(from_division, SCALE),
        "90071992547409.92",
        "naívny výpočet sa má mýliť presne takto (inak tento test nič nedokazuje)"
    );

    // Do workbooku sa z tejto hodnoty nikdy nedostane numerická bunka:
    // hybrid ju posiela do textovej bunky s presným reťazcom.
    match amount_cell(MINOR, SCALE, CANONICAL) {
        AmountCell::Text(text) => assert_eq!(text, CANONICAL),
        AmountCell::Number(value) => panic!(
            "16-ciferná suma skončila ako numerická bunka s hodnotou {}; \
             kanonický reťazec je {CANONICAL}",
            render_number(value, SCALE)
        ),
    }

    // A v samotnom XLSX je bunka textová.
    let rows = vec![tx(1, 2026, 3, 1, MINOR, "Dôkaz")];
    let s = settings(SCALE);
    let bytes = export_xlsx(&rows, &s, &[], &InvoiceExportSettings::default()).expect("XLSX");
    let mut workbook = open_xlsx(bytes);
    let tx_sheet = sheet(&mut workbook, SHEET_TRANSACTIONS);
    assert_eq!(
        text_of(&cell(&tx_sheet, 1, COL_AMOUNT)),
        CANONICAL,
        "textová bunka neobsahuje kanonický reťazec"
    );
}

#[test]
fn wi352_formaty_císel_podľa_mierky() {
    // Rozhodnutie karty: scale 0 → `#`, 2 → `#,##0.00`, 4 → `#,##0.0000`.
    assert_eq!(number_format_for_scale(0), "#");
    assert_eq!(number_format_for_scale(1), "#,##0.0");
    assert_eq!(number_format_for_scale(2), "#,##0.00");
    assert_eq!(number_format_for_scale(3), "#,##0.000");
    assert_eq!(number_format_for_scale(4), "#,##0.0000");
}

// ---------------------------------------------------------------------------
// 4. dátumová bunka
// ---------------------------------------------------------------------------

#[test]
fn wi352_datumova_bunka_sekvencny_den_a_nie_retezec() {
    let rows = vec![tx(1, 2026, 3, 1, -1250, "Albert")];
    let s = settings(2);
    let bytes = export_xlsx(&rows, &s, &[], &InvoiceExportSettings::default()).expect("XLSX");
    let mut workbook = open_xlsx(bytes);
    let tx_sheet = sheet(&mut workbook, SHEET_TRANSACTIONS);

    let here = cell(&tx_sheet, 1, COL_DATE);
    let serial = serial_of(&here).unwrap_or_else(|| {
        panic!("dátumová bunka nie je číslo (sekvenčný deň): {here:?}")
    }) as i64;
    // 2026-03-01 = 46082 dní od 1899-12-30 (Excelova séria, platí od 1900-03-01).
    assert_eq!(serial, 46082, "sekvenčný deň nezodpovedá dátumu 2026-03-01");
    assert_eq!(excel_serial_day(2026, 3, 1), 46082);
    // Kontrola proti známemu referenčnému dátumu: 1900-03-01 je v Exceli 61.
    assert_eq!(excel_serial_day(1900, 3, 1), 61);
}

#[test]
fn wi352_maska_knihy_zmeni_zobrazenie_nie_datum() {
    // Kniha s maskou `DD.MM.YYYY` má v CSV bunku `01.03.2026`; XLSX bunka
    // MUSÍ mať ten istý sekvenčný deň ako pri ISO maske — maska je o tom,
    // ako sa dátum človeku ukáže, nie o tom, ktorý deň to je.
    let rows = vec![tx(1, 2026, 3, 1, -1250, "Albert")];
    let iso = ExportSettings {
        date_format: DateFormat::Ymd,
        ..Default::default()
    };
    let dmy = ExportSettings {
        date_format: DateFormat::Dmy,
        ..Default::default()
    };

    let csv_iso = export_csv(&rows, &iso).expect("CSV ISO");
    let csv_dmy = export_csv(&rows, &dmy).expect("CSV DMY");
    assert_eq!(csv_table(&csv_iso.csv, ',')[1][COL_DATE], "2026-03-01");
    assert_eq!(csv_table(&csv_dmy.csv, ',')[1][COL_DATE], "01.03.2026");

    let serial_of = |s: &ExportSettings| -> i64 {
        let bytes = export_xlsx(&rows, s, &[], &InvoiceExportSettings::default()).expect("XLSX");
        let mut workbook = open_xlsx(bytes);
        let range = sheet(&mut workbook, SHEET_TRANSACTIONS);
        serial_of(&cell(&range, 1, COL_DATE))
            .unwrap_or_else(|| panic!("dátumová bunka nie je číslo: {:?}", cell(&range, 1, COL_DATE)))
            as i64
    };
    assert_eq!(
        serial_of(&iso),
        serial_of(&dmy),
        "maska knihy zmenila sekvenčný deň, nie len zobrazenie"
    );
}

// ---------------------------------------------------------------------------
// 5. faktúry: vlastný rozsah, 9 hlavičiek z finance_invoice_export
// ---------------------------------------------------------------------------

#[test]
fn wi352_faktury_devat_hlavicek_a_roundtrip() {
    let invoices = vec![
        ExportInvoice {
            source_id: 1,
            year: 2026,
            month: 9,
            day: 26,
            kind: "issued".to_string(),
            number: "F20260001".to_string(),
            counterparty: "Firma, s.r.o.".to_string(),
            currency: "EUR".to_string(),
            tax_minor: Some(210),
            amount_minor: 1210,
            paid_minor: 500,
        },
        ExportInvoice {
            source_id: 2,
            year: 2026,
            month: 9,
            day: 27,
            kind: "received".to_string(),
            number: "D-2026-7".to_string(),
            counterparty: String::new(),
            currency: "EUR".to_string(),
            tax_minor: None,
            amount_minor: -1210, // dobropis: znamienko sa zachováva
            paid_minor: 0,
        },
    ];
    let inv_settings = invoice_settings();
    let csv = export_invoices(&invoices, &inv_settings).expect("CSV faktúr");
    let bytes = export_xlsx(&[], &ExportSettings::default(), &invoices, &inv_settings)
        .expect("XLSX faktúr");

    let mut workbook = open_xlsx(bytes);
    let inv_sheet = sheet(&mut workbook, SHEET_INVOICES);
    let table = csv_table(&csv.csv, inv_settings.delimiter);

    // Hlavička XLSX je 9 stĺpcov z `HEADERS` — nie hlavička transakcií.
    let header: Vec<String> = (0..INVOICE_HEADERS.len())
        .map(|c| text_of(&cell(&inv_sheet, 0, c)))
        .collect();
    assert_eq!(header, INVOICE_HEADERS.to_vec(), "hlavička faktúr nie je HEADERS");
    assert_eq!(inv_sheet.width(), 9);
    assert_eq!(inv_sheet.height(), table.len());

    // `Daň, Suma, Uhradené, Zostatok` sú peňažné stĺpce (index 5..=8);
    // `Daň` môže byť prázdna (NULL daň, WI 271) a prázdna bunka nie je číslo.
    for (row, csv_cells) in table.iter().enumerate().skip(1) {
        for (col, csv_cell) in csv_cells.iter().enumerate() {
            let here = cell(&inv_sheet, row, col);
            if col == 0 {
                assert!(
                    serial_of(&here).is_some(),
                    "faktúra riadok {row}: dátumová bunka nie je číslo: {here:?}"
                );
            } else if (5..=8).contains(&col) && !csv_cell.is_empty() {
                let value = serial_of(&here).unwrap_or_else(|| {
                    panic!("faktúra: peňažný stĺpec {col} nie je číslo: {here:?}")
                });
                assert_eq!(
                    render_number(value, 2),
                    *csv_cell,
                    "faktúra riadok {row} stĺpec {col}: číslo sa nezhoduje s CSV"
                );
            } else {
                assert_eq!(
                    text_of(&here),
                    *csv_cell,
                    "faktúra riadok {row} stĺpec {col}: text sa nezhoduje s CSV"
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 6. hlavičky: XLSX a CSV majú jeden zdroj (SK aj EN)
// ---------------------------------------------------------------------------

#[test]
fn wi352_hlavicky_zdiela_zdroj_s_csv_sk_a_en() {
    for english in [false, true] {
        let rows = vec![tx(1, 2026, 3, 1, -1250, "Albert")];
        let s = ExportSettings {
            english_headers: english,
            include_tags: true,
            ..Default::default()
        };
        let csv = export_csv(&rows, &s).expect("CSV");
        let bytes = export_xlsx(&rows, &s, &[], &InvoiceExportSettings::default())
            .expect("XLSX");

        let mut workbook = open_xlsx(bytes);
        let tx_sheet = sheet(&mut workbook, SHEET_TRANSACTIONS);
        let xlsx_header: Vec<String> = (0..tx_sheet.width())
            .map(|c| text_of(&cell(&tx_sheet, 0, c)))
            .collect();
        let csv_header = csv_table(&csv.csv, s.delimiter).remove(0);

        assert_eq!(
            xlsx_header, csv_header,
            "hlavička XLSX a CSV sa líši (english={english}) — nie sú z jedného zdroja"
        );
        // `Tagy`/`Tags` je aditívny stĺpec WI 240: je tam, lebo ho pridáva
        // `header_cells`, nie preto, že by ho XLSX poznal osobitne.
        assert_eq!(
            xlsx_header.last().map(String::as_str),
            Some(if english { "Tags" } else { "Tagy" }),
            "voliteľný stĺpec nepridal generátor hlavičky"
        );
    }
}

#[test]
fn wi352_prazdny_vstup_platny_xlsx_s_hlavickou() {
    let bytes = export_xlsx(
        &[],
        &ExportSettings::default(),
        &[],
        &InvoiceExportSettings::default(),
    )
    .expect("prázdna kniha nie je chyba (WI 216)");
    let mut workbook = open_xlsx(bytes);
    let tx_sheet = sheet(&mut workbook, SHEET_TRANSACTIONS);
    let inv_sheet = sheet(&mut workbook, SHEET_INVOICES);

    assert_eq!(tx_sheet.height(), 1, "prázdny list musí mať hlavičku");
    assert_eq!(
        text_of(&cell(&tx_sheet, 0, 0)),
        "Dátum",
        "hlavička transakcií chýba alebo nie je SK"
    );
    assert_eq!(inv_sheet.height(), 1);
    assert_eq!(text_of(&cell(&inv_sheet, 0, 0)), "Dátum");
    assert_eq!(workbook.sheet_names(), vec![
        SHEET_TRANSACTIONS.to_string(),
        SHEET_INVOICES.to_string()
    ]);
}

// ---------------------------------------------------------------------------
// REST: 200 + magic, nie 400
// ---------------------------------------------------------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi352-test-media")),
        node::calls::CallsState::off(shared.clone()),
        &node::cors::HttpConfig::default(),
        std::sync::Arc::new(node::roles::AuthConfig::default()),
        node::modules::ModulesConfig::default(),
        std::sync::Arc::new(node::caps::CreateGate::new(node::caps::ChannelsConfig::default())),
    )
}

const DUMMY_PHC: &str = "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHRzYWx0c2ExMg$c2lnbmlnLXNpZ25pZ2wtc2lnbmlnbC1zaWduaWdsLXNpZ25pZ2w";

fn now() -> u64 {
    std::time::UNIX_EPOCH.elapsed().unwrap().as_secs()
}

fn seed_for(name: &str) -> [u8; 32] {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in name.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        h ^= (i as u64).wrapping_add(0x9e37_79b9_7f4a_7c15);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
        *slot = (h >> 24) as u8;
    }
    out
}

fn make_session(shared: &SharedStore, username: &str) -> String {
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let acc = s.create_account(username, DUMMY_PHC, now()).unwrap();
    s.attest_device_key(
        &acc.id,
        &DevicePublicKey::from_seed(&seed_for(username)),
        "zariadenie-0",
        now(),
    )
    .unwrap();
    let token = node::auth::new_session_token();
    s.put_session(&node::auth::hash_session_token(&token), &acc.id, now(), 3600)
        .unwrap();
    token.iter().map(|b| format!("{b:02x}")).collect()
}

async fn call(
    app: &axum::Router,
    method: Method,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (status, _, bytes) = call_raw(app, method.clone(), path, token, body).await;
    let json = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|e| panic!("nie JSON pre {method} {path}: {e}"))
    };
    (status, json)
}

async fn call_raw(
    app: &axum::Router,
    method: Method,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut builder = Request::builder().method(method.clone()).uri(path);
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    let req = match body {
        Some(b) => {
            builder = builder.header("content-type", "application/json");
            builder.body(Body::from(b.to_string())).unwrap()
        }
        None => builder.body(Body::empty()).unwrap(),
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 22).await.unwrap();
    (status, headers, bytes.to_vec())
}

async fn create_book(app: &axum::Router, shared: &SharedStore, username: &str) -> (String, String) {
    let token = make_session(shared, username);
    let (status, resp) = call(
        app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        Some(json!({"name": format!("Kniha {username}"), "template": "empty"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha: {resp}");
    (
        resp["book"]["book_id"].as_str().unwrap().to_string(),
        token,
    )
}

async fn make_account(app: &axum::Router, book: &str, token: &str) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book}/accounts"),
        Some(token),
        Some(json!({
            "name": "Bežný účet",
            "type": "checking",
            "currency": "EUR",
            "initial_balance": "100.00"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "účet: {body}");
    body["account_id"].as_str().unwrap().to_string()
}

async fn make_txn(app: &axum::Router, book: &str, token: &str, account: &str, date: &str, amount: &str) {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book}/transactions"),
        Some(token),
        Some(json!({"account_id": account, "date": date, "amount": amount, "note": "WI 352"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "transakcia {date} {amount}: {body}");
}

/// Faktúra cez REST. Telo je to, čo vyžaduje brána (WI 271): `amount_minor`
/// v minor units a **položky**, ktorých súčet sedí k sume — export položky
/// vedome neexportuje (jeden riadok na doklad), ale invariant súčtu platí
/// pri zápise.
async fn make_invoice(
    app: &axum::Router,
    book: &str,
    token: &str,
    number: &str,
    amount_minor: i64,
    tax_minor: Option<i64>,
) {
    let net = amount_minor - tax_minor.unwrap_or(0);
    let mut body = json!({
        "kind": "issued",
        "number": number,
        "date": "2026-09-26",
        "amount_minor": amount_minor,
        "currency": "EUR",
        "items": [{
            "seq": 1,
            "description": "Položka exportného dokladu",
            "qty_x1000": 1000,
            "unit_price_minor": net,
        }],
    });
    if let Some(tax) = tax_minor {
        body["tax_minor"] = json!(tax);
    }
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book}/invoices"),
        Some(token),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "faktúra {number}: {resp}");
}

#[tokio::test]
async fn wi352_rest_xlsx_200_a_magic_header_nie_400() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book, token) = create_book(&app, &shared, "wi352-rest").await;
    let account = make_account(&app, &book, &token).await;
    make_txn(&app, &book, &token, &account, "2026-03-01", "-12.50").await;
    make_txn(&app, &book, &token, &account, "2026-03-05", "100.00").await;
    make_invoice(&app, &book, &token, "F20260001", 1210, Some(210)).await;

    let (status, headers, bytes) = call_raw(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book}/export?format=xlsx"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "format=xlsx už nie je 400 export_format_unknown: {}",
        String::from_utf8_lossy(&bytes)
    );
    assert_eq!(
        headers["content-type"].to_str().unwrap(),
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
    );
    assert!(
        headers["content-disposition"]
            .to_str()
            .unwrap()
            .ends_with(".xlsx\""),
        "prípona súboru nie je .xlsx: {:?}",
        headers["content-disposition"]
    );
    assert!(bytes.starts_with(ZIP_MAGIC), "výstup nie je OOXML/ZIP");

    // A ten binárny súbor je skutočný workbook s oboma listami a dátami.
    let mut workbook = open_xlsx(bytes);
    let tx_sheet = sheet(&mut workbook, SHEET_TRANSACTIONS);
    assert_eq!(tx_sheet.height(), 3, "hlavička + 2 transakcie");
    assert_eq!(text_of(&cell(&tx_sheet, 0, 0)), "Dátum");
    let inv_sheet = sheet(&mut workbook, SHEET_INVOICES);
    assert_eq!(inv_sheet.height(), 2, "hlavička + 1 faktúra");
    assert_eq!(text_of(&cell(&inv_sheet, 0, 3)), "Protistrana");
}

#[tokio::test]
async fn wi352_rest_prazdna_kniha_vracia_platny_xlsx() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book, token) = create_book(&app, &shared, "wi352-empty").await;

    let (status, _, bytes) = call_raw(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book}/export?format=xlsx"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "prázdna kniha: export nesmie zlyhať");
    let mut workbook = open_xlsx(bytes);
    assert_eq!(sheet(&mut workbook, SHEET_TRANSACTIONS).height(), 1);
    assert_eq!(sheet(&mut workbook, SHEET_INVOICES).height(), 1);
}

/// **Kniha s mierkou nad stropom: CSV a XLSX odpovedia rovnako.**
///
/// Mierka exportu nepríde od klienta — `render()` ju berie z knihy
/// (`fin_book.currency_scale`). Exportér má strop `MAX_CURRENCY_SCALE = 4`,
/// register mien ho nemá. Dôkaz, že to nie je teoretický stav: **BTC je v
/// registri** (`finance/currencies.rs:262`, `('BTC', 'Bitcoin', 8, 'custom')`)
/// a nie je v tabuľke `iso_currency_scale` (`finance.rs:3816`), takže
/// `resolve_currency_scale` ho berie ako vlastnú menu a akceptuje
/// deklarovanú škálu 0..=8 (D-75: neznámemu kódu sa škála nedomýšľa, ale
/// deklarovaná sa rešpektuje). Kniha v BTC so škálou 8 je teda bežne
/// vytvoriteľná a export na nej musí odpovedať rovnako v oboch formátoch.
///
/// Prázdna kniha je inak platný export (WI 216: prázdny vstup nesmie zlyhať)
/// — a presne to robí rozpor ostrým: bez validácie by CSV odpovedal chybou
/// a XLSX vrátil workbook. Riadky preto nie sú podstatné: validácia
/// predchádza stavbu buniek. Test pinuje **status, kód aj správu** — nie len
/// to, že je to chyba. Strop sa tu nemení (je to zaznamenaný dlh, poznámka
/// #5744 na karte 352); strážena je symetria, aby sme mali jednu chybu.
#[tokio::test]
async fn wi352_mierka_nad_stropom_csv_a_xlsx_odpovedia_rovnako() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book, token) = create_book(&app, &shared, "wi352-scale").await;

    // Vlastná mena s deklarovanou škálou 5 — brána knihy ju prijíma (0..=8).
    let (_, settings) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book}/settings"),
        Some(&token),
        None,
    )
    .await;
    let version = settings["version"].as_i64().expect("verzia knihy");
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book}/settings"),
        Some(&token),
        Some(json!({
            "expected_version": version,
            "currency": "BTC",
            "currency_scale": 8
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "kniha v BTC so škálou 8 musí ísť nastaviť: {resp}"
    );
    assert_eq!(resp["book"]["currency_scale"], json!(8), "mierka knihy: {resp}");

    // `call_raw`, nie `call`: pod mutáciou (validácia odstránená) je XLSX
    // odpoveď OOXML kontajner a JSON parser by zomrel na binárnych bajtoch
    // skôr, než by test povedal, čo sa stalo. Status sa preto skúma prvý.
    let (csv_status, _, csv_bytes) = call_raw(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book}/export?format=csv"),
        Some(&token),
        None,
    )
    .await;
    let (xlsx_status, xlsx_headers, xlsx_bytes) = call_raw(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book}/export?format=xlsx"),
        Some(&token),
        None,
    )
    .await;

    // XLSX nesmie byť 200 — to je presne tá rozdielna pravda, ktorú tento
    // test zaviera. Oba výroky musia byť identické.
    assert_ne!(
        xlsx_status,
        StatusCode::OK,
        "XLSX odpovedal tam, kde CSV zlyhá: status {xlsx_status}, {} bajtov, content-type {:?}",
        xlsx_bytes.len(),
        xlsx_headers.get("content-type")
    );

    let parse = |label: &str, bytes: &[u8]| -> Value {
        serde_json::from_slice(bytes).unwrap_or_else(|e| {
            panic!(
                "telo {label} nie je JSON ({e}): {}",
                String::from_utf8_lossy(&bytes[..bytes.len().min(200)])
            )
        })
    };
    let csv = parse("csv", &csv_bytes);
    let xlsx = parse("xlsx", &xlsx_bytes);
    assert_eq!(
        csv_status, xlsx_status,
        "status sa líši: CSV {csv_status} vs XLSX {xlsx_status}"
    );
    assert_eq!(
        csv["code"], xlsx["code"],
        "kod sa líši: CSV {csv} vs XLSX {xlsx}"
    );
    assert_eq!(
        csv["error"], xlsx["error"],
        "správa sa líši: CSV {csv} vs XLSX {xlsx}"
    );
    assert_eq!(csv["code"], json!("export_failed"), "očakávaný kód: {csv}");
    for (label, body) in [("csv", &csv), ("xlsx", &xlsx)] {
        assert!(
            body["error"]
                .as_str()
                .unwrap_or_default()
                .contains("export_bad_scale"),
            "správa {label} musí niesť menovitý kód mierky: {body}"
        );
    }
}
