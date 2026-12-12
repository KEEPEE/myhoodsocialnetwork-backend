#![cfg(feature = "module-finance")]
//! **WI 271 (F20.4, D-36):** unit testy generátoru CSV **faktúr**
//! (`finance_invoice_export`) — čistý text bez DB, žiadna ruta.
//!
//! Karta žiada šesť vecí a tento súbor ich strážime všetky:
//! (a) prázdny vstup → **len hlavička**;
//! (b) escaping uvozoviek, čiark a noviniek v `Protistrana`/`Číslo`
//!     (overené aj **parserom WI 222**, nie len reťazcom);
//! (c) miera meny **per riadok** (EUR 2 vs JPY 0 v jednom súbore);
//! (d) neznáma mena = varovanie a **surové minor units**, nikdy
//!     vynájdená miera 2 (D-75);
//! (e) nulová suma je platná hodnota + varovanie (D-135);
//! (f) `Druh` je strojový token `Issued`/`Received` a neznámy `kind`
//!     riadok **nezapíše**.
//!
//! Navyše: `Daň` NULL ≠ `Daň` 0, znamienko dobropisu sa nestráca, BTC s
//! mierou 8 (register `fin_currency` má CHECK 0..=8) sa neodmieta, a
//! výstup je deterministický bez ohľadu na poradie vstupu.
//!
//! Vstupy sú **syntetické `ExportInvoice`** — generátor nepozná schému,
//! takže test nepotrebuje DB (clean-room D-143: žiadne MMEX identifikátory).
//!
//! **WI 282 (F20.5):** generátor dostal dve aditívne stĺpce navyše
//! (`Uhradené`, `Zostatok`) — byte-pinované hlavičky a celé CSV v tomto
//! súbore boli aktualizované na 9-stĺpcový tvar. Úmysel assertionov sa
//! nemení: hlavička je kontrakt generátora, escaping a strojové tokeny
//! ostávajú. Testované doklady majú `paid_minor = 0` (bez živých nôh),
//! preto `Uhradené` = `0.00` a `Zostatok` = `Suma`.

use node::modules::finance_csv::{parse_csv, CsvSettings, DateFormat};
use node::modules::finance_csv_export::ExportError;
use node::modules::finance_invoice_export::{
    export_invoices, ExportInvoice, InvoiceExportSettings, ERR_BAD_DATE, ERR_BAD_KIND, HEADERS,
    KIND_ISSUED, KIND_RECEIVED, WARN_CURRENCY_UNKNOWN, WARN_ZERO_AMOUNT,
};
use std::collections::BTreeMap;

/// Miera z registra pre testy: EUR 2, JPY 0, BTC 8 (register má CHECK
/// `scale BETWEEN 0 AND 8`, BTC je priamy príklad karty F18b).
fn scales() -> BTreeMap<String, usize> {
    BTreeMap::from([
        ("EUR".to_string(), 2usize),
        ("JPY".to_string(), 0usize),
        ("BTC".to_string(), 8usize),
    ])
}

/// Syntetický doklad. `Default` necháva protistranu aj daň prázdne, lebo
/// obe sú voliteľné stavy — nie chyby.
#[allow(clippy::too_many_arguments)]
fn inv(
    source_id: i64,
    year: i64,
    month: u32,
    day: u32,
    kind: &str,
    number: &str,
    counterparty: &str,
    currency: &str,
    tax_minor: Option<i64>,
    amount_minor: i64,
) -> ExportInvoice {
    ExportInvoice {
        source_id,
        year,
        month,
        day,
        kind: kind.to_string(),
        number: number.to_string(),
        counterparty: counterparty.to_string(),
        currency: currency.to_string(),
        tax_minor,
        amount_minor,
        paid_minor: 0,
    }
}

/// Nastavenia s registrom mier (inak východzie: `,`, `.`, `YYYY-MM-DD`).
fn settings() -> InvoiceExportSettings {
    InvoiceExportSettings {
        currency_scales: scales(),
        ..Default::default()
    }
}

/// Rozparsovaný výstup parserom WI 222 — export musí byť čitateľný tým
/// istým kódom, ktorým ho bude čítať import (rovnaká požiadavka ako WI 225).
fn cells_of(csv: &str, delimiter: char) -> Vec<Vec<String>> {
    let cs = CsvSettings {
        delimiter: Some(delimiter),
        ..CsvSettings::default()
    };
    let (rows, _detected) =
        parse_csv(csv.as_bytes(), &cs).expect("export musí prečítať parser WI 222");
    rows.into_iter().map(|r| r.cells).collect()
}

// ---------------------------------------------------------------------------
// (a) prázdny vstup → len hlavička
// ---------------------------------------------------------------------------

#[test]
fn prazdny_vstup_len_hlavicka() {
    let report = export_invoices(&[], &settings()).expect("prázdny vstup je platný vstup");
    assert_eq!(
        report.csv,
        "Dátum,Druh,Číslo,Protistrana,Mena,Daň,Suma,Uhradené,Zostatok\n",
        "prázdna kniha dokladov vydá hlavičku, nie prázdny súbor (WI 216); \
         WI 282 pridala aditívne `Uhradené`/`Zostatok` na koniec"
    );
    assert_eq!(report.rows_written, 0);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    assert_eq!(
        HEADERS,
        [
            "Dátum",
            "Druh",
            "Číslo",
            "Protistrana",
            "Mena",
            "Daň",
            "Suma",
            "Uhradené",
            "Zostatok"
        ],
        "hlavička je kontrakt účetného podkladu (WI 271 + WI 282 aditívne)"
    );
}

// ---------------------------------------------------------------------------
// happy path: slovenská hlavička, tokeny, hrubá suma + daň
// ---------------------------------------------------------------------------

#[test]
fn happy_path_hlavicka_tokeny_a_hruba_suma() {
    let issued = inv(
        1,
        2026,
        1,
        15,
        "issued",
        "FA-2026-0001",
        "ACME s.r.o.",
        "EUR",
        Some(20_000),
        121_000,
    );
    let received = inv(
        2,
        2026,
        1,
        20,
        "received",
        "2026-0002",
        "Dodávateľ",
        "EUR",
        Some(2_000),
        12_000,
    );
    let report = export_invoices(&[issued, received], &settings()).expect("default platný");
    assert_eq!(
        report.csv,
        "Dátum,Druh,Číslo,Protistrana,Mena,Daň,Suma,Uhradené,Zostatok\n\
         2026-01-15,Issued,FA-2026-0001,ACME s.r.o.,EUR,200.00,1210.00,0.00,1210.00\n\
         2026-01-20,Received,2026-0002,Dodávateľ,EUR,20.00,120.00,0.00,120.00\n"
    );
    assert_eq!(report.rows_written, 2);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);

    // `Suma` je **hrubá** suma (amount_minor, už vrátane dane — M1 #3237):
    // nesmie sa rovnať `Suma - Daň` ani sa s daňou sčítavať.
    let rows = cells_of(&report.csv, ',');
    assert_eq!(rows[1][6], "1210.00", "Suma = amount_minor, nie subtotal");
    assert_eq!(rows[1][5], "200.00", "Daň = tax_minor");
    assert_ne!(rows[1][6], "1010.00", "suma sa neznižuje o daň");
}

/// `Druh` je strojový token a **neprekladá sa** (vzor `Typ` z WI 225).
#[test]
fn druh_strojovy_token_a_neprekladany() {
    let rows = [
        inv(1, 2026, 1, 1, "issued", "A", "", "EUR", None, 100),
        inv(2, 2026, 1, 2, "received", "B", "", "EUR", None, 100),
    ];
    let report = export_invoices(&rows, &settings()).expect("export prejde");
    let cells = cells_of(&report.csv, ',');
    assert_eq!(cells[1][1], KIND_ISSUED);
    assert_eq!(cells[2][1], KIND_RECEIVED);
    assert_eq!(KIND_ISSUED, "Issued");
    assert_eq!(KIND_RECEIVED, "Received");
    for line in report.csv.lines() {
        for slovensky in ["Vydaná", "Prijatá", "Príjem", "Výdaj"] {
            assert!(
                !line.contains(slovensky),
                "strojová hodnota sa neprekladá: {line}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// (b) escaping: uvozovky, čiarky, novinky v Protistrana / Číslo
// ---------------------------------------------------------------------------

#[test]
fn escaping_uvodzovky_ciarky_novinky() {
    let tricky = inv(
        1,
        2026,
        1,
        5,
        "issued",
        "FA\n001",
        "Pekáreň \"U Jozefa\", v.r.o.",
        "EUR",
        None,
        10_000,
    );
    let report = export_invoices(&[tricky], &settings()).expect("export prejde");
    assert_eq!(
        report.csv,
        "Dátum,Druh,Číslo,Protistrana,Mena,Daň,Suma,Uhradené,Zostatok\n\
         2026-01-05,Issued,\"FA\n001\",\"Pekáreň \"\"U Jozefa\"\", v.r.o.\",EUR,,100.00,0.00,100.00\n"
    );

    // Najsilnejší dôkaz: výstup **rozparsoval parser WI 222** a vrátil
    // všetky bunky — novinka v bunke ju neroztrhla na dva riadky.
    let cells = cells_of(&report.csv, ',');
    assert_eq!(cells.len(), 2, "novele v bunke nesmie vzniknúť riadok navyše");
    assert_eq!(cells[1].len(), HEADERS.len(), "deväť stĺpcov, vždy");
    assert_eq!(cells[1][2], "FA\n001");
    assert_eq!(cells[1][3], "Pekáreň \"U Jozefa\", v.r.o.");
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
}

/// Bunka, ktorá oddeľovač neobsahuje, sa **neuzatvára** do úvodzoviek
/// (RFC 4180 — zbytočné úvodzovky by import videl ako súčasť hodnoty,
/// ak ich neorezáva).
#[test]
fn bunka_bez_specialneho_znaku_nieje_uvodzovana() {
    let report = export_invoices(
        &[inv(1, 2026, 1, 5, "issued", "FA-1", "ACME", "EUR", None, 1)],
        &settings(),
    )
    .expect("export prejde");
    assert_eq!(
        report.csv.lines().nth(1).expect("riadok"),
        "2026-01-05,Issued,FA-1,ACME,EUR,,0.01,0.00,0.01"
    );
}

/// Stredník ako oddeľovač: escapuje sa to, čo obsahuje **oddeľovač**, nie
/// vždy čiarka (pravidlo je viazané na delimiter).
#[test]
fn strednik_oddelovac_escapuje_strednik_nie_ciarku() {
    let settings = InvoiceExportSettings {
        delimiter: ';',
        currency_scales: scales(),
        ..Default::default()
    };
    let report = export_invoices(
        &[inv(1, 2026, 1, 5, "issued", "FA-1", "ACME, s.r.o.", "EUR", None, 1)],
        &settings,
    )
    .expect("export prejde");
    assert_eq!(
        report.csv,
        "Dátum;Druh;Číslo;Protistrana;Mena;Daň;Suma;Uhradené;Zostatok\n\
         2026-01-05;Issued;FA-1;ACME, s.r.o.;EUR;;0.01;0.00;0.01\n",
        "čiarka nie je oddeľovač → bez úvodzoviek"
    );
    assert_eq!(cells_of(&report.csv, ';')[1][3], "ACME, s.r.o.");
}

/// Oddeľovač mimo uzavretej množiny = menovitá chyba nastavenia (zdieľaný
/// kód `export_bad_delimiter` s CSV rezom, nie nový názov tej istej pravdy).
#[test]
fn oddelovac_mimo_mnoziny_export_bad_delimiter() {
    let settings = InvoiceExportSettings {
        delimiter: 'x',
        currency_scales: scales(),
        ..Default::default()
    };
    let err = export_invoices(&[], &settings).expect_err("`x` nie je platný oddeľovač");
    assert_eq!(err, ExportError::BadDelimiter { value: 'x' });
    assert!(err.to_string().contains("export_bad_delimiter"), "{err}");
}

// ---------------------------------------------------------------------------
// (c) miera meny per riadok
// ---------------------------------------------------------------------------

/// EUR (2) a JPY (0) v **jednom** súbore: miera sa berie z kódu riadku,
/// nie zo nastavenia súboru — faktúra v knihe môže byť v inej mene než účet.
#[test]
fn miera_meny_per_riadok_eur_a_jpy() {
    let eur = inv(1, 2026, 1, 1, "issued", "E", "ACME", "EUR", Some(20_000), 121_000);
    let jpy = inv(2, 2026, 1, 2, "issued", "J", "ACME", "JPY", Some(10_000), 121_000);
    let report = export_invoices(&[eur, jpy], &settings()).expect("export prejde");
    let cells = cells_of(&report.csv, ',');
    assert_eq!(cells[1][6], "1210.00", "EUR: miera 2");
    assert_eq!(cells[2][6], "121000", "JPY: miera 0, žiadne desatiny");
    assert_eq!(cells[1][5], "200.00");
    assert_eq!(cells[2][5], "10000", "daň má tú istú mieru ako suma riadku");
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
}

/// Miera 8 (BTC) je v registre legálna (`CHECK scale BETWEEN 0 AND 8`) a
/// generátor ju neodmieta — rozsah 0..=4 je mierka *nastavenia súboru* z
/// WI 225, nie pravidlo registra.
#[test]
fn miera_8_btc_sa_neodmieta() {
    let btc = inv(1, 2026, 1, 1, "issued", "B", "Burza", "BTC", None, 100_000_000);
    let report = export_invoices(&[btc], &settings()).expect("export prejde");
    assert_eq!(
        report.csv.lines().nth(1).expect("riadok"),
        "2026-01-01,Issued,B,Burza,BTC,,1.00000000,0.00000000,1.00000000"
    );
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
}

// ---------------------------------------------------------------------------
// (d) neznáma mena: varovanie + surové minor units, nikdy miera 2
// ---------------------------------------------------------------------------

#[test]
fn neznama_mena_varovanie_a_surove_minor_units() {
    let xau = inv(1, 2026, 1, 1, "issued", "FA-1", "Zlaták", "XAU", Some(50), 12_345);
    let report = export_invoices(&[xau], &settings()).expect("export prejde");
    let cells = cells_of(&report.csv, ',');
    assert_eq!(cells[1][6], "12345", "surové minor units (mierka 0)");
    assert_eq!(cells[1][5], "50", "daň má tú istú mieru");
    assert_ne!(
        cells[1][6], "123.45",
        "mierka sa **nedomýšľa na 2** (D-75) — v účtovnom podklade by to bol vynájdený údaj"
    );
    let warning = report
        .warnings
        .iter()
        .find(|w| w.starts_with(WARN_CURRENCY_UNKNOWN))
        .unwrap_or_else(|| panic!("varovanie chýba: {:?}", report.warnings));
    assert!(warning.contains("XAU"), "varovanie menuje menu: {warning}");
    assert_eq!(report.rows_written, 1, "doklad sa neodstráni, len varuje");
    assert!(report.errors.is_empty(), "{:?}", report.errors);
}

/// Prázdna mapa mier = každá mena je neznáma; generátor z toho nespadne a
/// ani nepoužije domnienku 2.
#[test]
fn prazdna_mapa_mier_nepouzije_domnenku_dva() {
    let report = export_invoices(
        &[inv(1, 2026, 1, 1, "issued", "F", "X", "EUR", None, 12_345)],
        &InvoiceExportSettings::default(),
    )
    .expect("bez registra sa exportuje");
    assert_eq!(
        report.csv.lines().nth(1).expect("riadok"),
        "2026-01-01,Issued,F,X,EUR,,12345,0,12345"
    );
    assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
}

// ---------------------------------------------------------------------------
// (e) nulová suma je platná hodnota + varovanie
// ---------------------------------------------------------------------------

#[test]
fn nulova_suma_platna_s_varovanim() {
    let zero = inv(1, 2026, 1, 1, "issued", "FA-0", "ACME", "EUR", Some(0), 0);
    let report = export_invoices(&[zero], &settings()).expect("export prejde");
    let cells = cells_of(&report.csv, ',');
    assert_eq!(cells[1][6], "0.00", "nulová suma sa píše, nie vynechá");
    assert_eq!(cells[1][5], "0.00", "nulová daň je 0.00, nie prázdna bunka");
    assert_eq!(report.rows_written, 1);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.starts_with(WARN_ZERO_AMOUNT)),
        "varovanie chýba: {:?}",
        report.warnings
    );
}

// ---------------------------------------------------------------------------
// (f) `Druh`: neznámy kind riadok nezapíše
// ---------------------------------------------------------------------------

#[test]
fn neznamy_kind_riadok_nezapise() {
    let rows = [
        inv(1, 2026, 1, 1, "issued", "OK", "ACME", "EUR", None, 100),
        inv(2, 2026, 1, 2, "proforma", "ZLY", "ACME", "EUR", None, 100),
    ];
    let report = export_invoices(&rows, &settings()).expect("nastavenia sú platné");
    assert_eq!(report.rows_written, 1, "známy doklad sa exportuje ďalej");
    assert_eq!(report.errors.len(), 1, "{:?}", report.errors);
    assert_eq!(report.errors[0].code, ERR_BAD_KIND);
    assert_eq!(report.errors[0].source_id, 2);
    assert!(report.errors[0].detail.contains("proforma"));
    let cells = cells_of(&report.csv, ',');
    assert_eq!(cells.len(), 2, "odmietnutý doklad v súbore nie je");
    assert!(!report.csv.contains("ZLY"));
}

#[test]
fn neplatny_datum_riadok_nezapise() {
    let rows = [
        inv(1, 2026, 1, 1, "issued", "OK", "ACME", "EUR", None, 100),
        inv(2, 2026, 13, 40, "issued", "ZLY", "ACME", "EUR", None, 100),
    ];
    let report = export_invoices(&rows, &settings()).expect("nastavenia sú platné");
    assert_eq!(report.errors.len(), 1, "{:?}", report.errors);
    assert_eq!(report.errors[0].code, ERR_BAD_DATE);
    assert_eq!(report.errors[0].source_id, 2);
    assert_eq!(report.rows_written, 1);
}

// ---------------------------------------------------------------------------
// Daň NULL ≠ Daň 0; znamienko; dátumová maska; poradie
// ---------------------------------------------------------------------------

/// SQL NULL (daň nebola zadaná) je **prázdna bunka**, nie `0` — nulová daň
/// a nezadaná daň sú dve rôzne pravdy.
#[test]
fn dan_null_prazdna_bunka_dan_nula_nie() {
    let without = inv(1, 2026, 1, 1, "issued", "A", "ACME", "EUR", None, 10_000);
    let with = inv(2, 2026, 1, 2, "issued", "B", "ACME", "EUR", Some(0), 10_000);
    let report = export_invoices(&[without, with], &settings()).expect("export prejde");
    let cells = cells_of(&report.csv, ',');
    assert_eq!(cells[1][5], "", "NULL → prázdna bunka");
    assert_eq!(cells[2][5], "0.00", "0 → hodnota 0.00");
    assert_ne!(cells[1][5], cells[2][5], "absencia nie je nula");
}

/// Dobropis (záporná suma) si **znamienko ponechá** — smer hovorí `Druh`,
/// ale otočiť zápornú faktúru by bol klam.
#[test]
fn zaporna_suma_dobropis_zostava_zaporna() {
    let credit = inv(1, 2026, 1, 1, "issued", "DOB-1", "ACME", "EUR", Some(-2_000), -12_000);
    let report = export_invoices(&[credit], &settings()).expect("export prejde");
    assert_eq!(
        report.csv.lines().nth(1).expect("riadok"),
        "2026-01-01,Issued,DOB-1,ACME,EUR,-20.00,-120.00,0.00,-120.00"
    );
}

/// Maska dátumu je zdieľaný `DateFormat` (vzor CSV export transakcií) —
/// kniha s `DD.MM.YYYY` dostane `DD.MM.YYYY`. Platnosť rozhoduje tá istá
/// cesta (`format_date` → spätne `parse_date`), preto export nikdy
/// nevytlačí dátum, ktorý by vlastný parser odmietol.
#[test]
fn datum_podla_masky_knihy() {
    let one = inv(1, 2026, 1, 5, "issued", "F", "ACME", "EUR", None, 1);
    for (fmt, expect) in [
        (DateFormat::Ymd, "2026-01-05"),
        (DateFormat::Dmy, "05.01.2026"),
        (DateFormat::Mdy, "01/05/2026"),
    ] {
        let settings = InvoiceExportSettings {
            date_format: fmt,
            currency_scales: scales(),
            ..Default::default()
        };
        let report = export_invoices(std::slice::from_ref(&one), &settings).expect("export prejde");
        assert_eq!(
            report.csv.lines().nth(1).expect("riadok").split(',').next(),
            Some(expect),
            "maska {fmt:?}"
        );
    }
}

/// Poradie vstupu nerozhoduje: výstup je zoradený `(dátum, source_id)`,
/// teda rovnako ako SQL `ORDER BY date, invoice_id`.
#[test]
fn vystup_zoradeny_podla_datumu_a_source_id() {
    let rows = [
        inv(3, 2026, 3, 1, "issued", "C", "ACME", "EUR", None, 100),
        inv(1, 2026, 1, 1, "issued", "A", "ACME", "EUR", None, 100),
        inv(2, 2026, 1, 1, "received", "B", "ACME", "EUR", None, 100),
    ];
    let report = export_invoices(&rows, &settings()).expect("export prejde");
    let cells = cells_of(&report.csv, ',');
    assert_eq!(
        cells[1..]
            .iter()
            .map(|r| r[2].as_str())
            .collect::<Vec<_>>(),
        ["A", "B", "C"],
        "dátum rozhoduje, pri rovnakom dátume source_id (invoice_id) — \
         vstup bol v poradí 3, 1, 2"
    );
}

/// Bez protistrany je `Protistrana` prázdna bunka — doklad bez odberateľa
/// je platný stav (`counterparty_id` je NULL), nie chyba.
#[test]
fn bez_protistrany_prazdna_bunka() {
    let report = export_invoices(
        &[inv(1, 2026, 1, 1, "issued", "F", "", "EUR", None, 100)],
        &settings(),
    )
    .expect("export prejde");
    assert_eq!(
        report.csv.lines().nth(1).expect("riadok"),
        "2026-01-01,Issued,F,,EUR,,1.00,0.00,1.00"
    );
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
}
