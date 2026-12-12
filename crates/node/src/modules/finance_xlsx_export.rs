//! **WI 352:** generátor XLSX (OOXML) pre export **transakcií** a **faktúr**.
//!
//! # Prečo existuje samostatný modul a nie vetva v CSV generátore
//!
//! CSV je text a XLSX je kontajner s typizovanými bunkami. Rozdiel je len v
//! **rendereri**: výber záznamov, platnosť dátumu, obdobie, poradie, mierka
//! riadka, znenie buniek aj hlavičky majú jedno miesto — `tx_sheet`
//! (WI 225) a `invoice_sheet` (WI 271/282). Tento modul tie dva listy len
//! vykreslí do `Worksheet` (D-37: reťazec hlavičky ani znenie sumy neexistuje
//! na dvoch miestach). Práve preto round-trip test (WI 352) porovnáva XLSX a
//! CSV **bajtovo** — nevznikajú dva texty, ktoré by sa dali porovnávať,
//! vzniká jeden.
//!
//! # Hybrid sumy: 15 platných cifier = číslo, 16 = text (rozhodnutie #5748)
//!
//! XLSX bunka vie byť numerická (f64 v `<v>`) alebo textová (presný reťazec).
//! Účtovný podklad musí byť v oboch prípadoch pravdivý:
//!
//! - suma s **≤ 15 platnými ciframi** → **numerická** bunka. Excel v nej
//!   počíta, triedi a sčítava. 15 je hranica, kde f64 still round-trituje:
//!   `10^15 < 2^53`, teda každé také minor units sú vo f64 presné a
//!   vydelené mocninou desiatich (tiež presnou) dá správne zaokrúhlené
//!   double. Naformátované na mierku, vráti presne ten istý reťazec ako CSV.
//! - suma s **> 15 platnými ciframi** → **textová** bunka s presným
//!   reťazcom. Takú hodnotu f64 nevie udržať (napr. `9007199254740993`
//!   minor pri mierke 2 je `90071992547409.93`, a naívny výpočet
//!   `minor as f64 / 10^2` z nej urobí `90071992547409.92`). Numerická
//!   bunka by v nej klamala — a klam v účtovnom podklade je horší ako
//!   nemožnosť sčítavať (D-35).
//!
//! Hranica je **pinovaná**: 15 cifier → číslo, 16 cifier → text.
//!
//! # Prečo sa hodnota počíta z reťazca, nie z minor units (`finance_amount.rs`, D-35)
//!
//! `amount_number` berie **kanonický desatinný reťazec** — ten istý,
//! ktorý píše CSV (len s `.` ako desatinnou oddelovačom) — a konvertuje ho na
//! f64 jedným správne zaokrúhleným krokom. Vedomě sa **nepoužíva**
//! `minor as f64 / 10^scale`: to je aritmetika nad surovými minor units,
//! teda druhá implementácia toho istého čísla, a pri hodnotách nad `2^53`
//! dá iné double než kanonický reťazec. Rovnako sa nepoužíva feature
//! `rust_decimal` knižnice — tá presný decimal do `<v>` nepíše, robí
//! `to_f64()`, čiže by tento omyl zopakovala s cudzími dependencies.
//!
//! # Dátumy
//!
//! Dátumová bunka je **číslo** (sekvenčný deň od 1900) s formátom
//! `yyyy-mm-dd`. Maska knihy (`YYYY-MM-DD`, `DD.MM.YYYY`, `MM/DD/YYYY`)
//! rozhoduje o **znení v CSV**, nie o tom, aký deň v skutočnosti je; XLSX
//! preto píše správny sekvenčný deň vždy a zobrazuje ho ISO maskou. Kniha s
//! `DD.MM.YYYY` teda dostane v XLSX ten istý dátum, len inak zobrazený —
//! nie prepis dátumu. Konverzia je vlastná (žiadna nová závislosť).
//!
//! # Validácia nastavení: ten istý kód ako CSV (D-37)
//!
//! `export_csv` otvára `settings.validate()` a odmieta mierku mimo
//! `MAX_CURRENCY_SCALE` (`export_bad_scale`). Mierka pritom nepríde od
//! klienta — `render()` ju berie z knihy (`fin_book.currency_scale`), a
//! register mien povoľuje 0..=8. Kniha s mierkou 5 je teda **legálne
//! vytvoriteľný stav**, na ktorom sa dva formáty nemôžu rozchádzať:
//! `format=csv` by odpovedal chybou a `format=xlsx` 200 s workbookom, ktorého
//! sumy sú posunuté o inú desatinnú čiarku, než tvrdí hlavička. XLSX preto
//! volá `validate()` oboch nastavení **na tom istom mieste ako CSV** a
//! `XlsxExportError` posiela text chyby bez zmeny, aby `render()` dostal
//! tú istú správu a teda aj ten istý kód. Strop sám sa tu nemení — je to
//! zaznamenaný dlh (poznámka #5744 na karte 352); symetria je to, čo z
//! dvoch rôznych chýb robí jednu.
//!
//! # WI 499: report builder má druhý vstupný bod, nie druhý renderer
//!
//! `export_report_xlsx` je druhý výstupný bod tohto modulu. Dáta si
//! prináša volajúci (report builder zostavuje inú množinu stĺpcov než
//! export knihy), ale **bunky vykresľuje tá istá funkcia** — `write_sheet`
//! (D-37: hybrid sumy, formát podľa mierky a pravidlo „prázdny text sa
//! nepíše" existujú na jednom mieste pre oba výstupy). Report preto
//! nepoužíva `tx_sheet` ani `invoice_sheet` a nevaliduje `ExportSettings`:
//! mierku nesie každá groupa vlastnú (`currency_scale` riadka) a
//! `number_format_for_scale` ju obslúži per skupina, nie per súbor —
//! preto sa tu strop `MAX_CURRENCY_SCALE` neptá: na reportovej ceste
//! netvrdí mierku žiadna hlavička súboru, píše ju každá bunka sama.

use std::collections::BTreeMap;

use rust_xlsxwriter::{DocProperties, ExcelDateTime, Format, Worksheet, Workbook, XlsxError};

use crate::modules::finance_amount::format_amount_i64;
use crate::modules::finance_csv_export::{tx_sheet, Cell, ExportError, ExportSettings, ExportTx};
use crate::modules::finance_invoice_export::{invoice_sheet, ExportInvoice, InvoiceExportSettings};

/// Názvy listov workbooku. Excel ich limituje na 31 znakov a zakazuje
/// `* ? : [ ] \ /`; slovenské názvy sú platné (diakritika nie je
/// zakázaný znak). Názvy knihy sa do nich nedostávajú — meno knihy môže
/// obsahovať čokoľvek a jeho čistenie by bola nová logika (rovnaké
/// rozhodnutie ako pri XML exporte, WI 234).
pub const SHEET_TRANSACTIONS: &str = "Transakcie";
pub const SHEET_INVOICES: &str = "Faktúry";
/// List **report buildera** (WI 499). Report nie je export knihy: má vlastný
/// rozsah (dimenzia + aliasy metrík) a jeden list. Meno patrí do tejto
/// rovnakej abecedy, lebo round-trip test hľadá list menom, nie indexom —
/// a rovnaké obmedzenia platia (Excel: 31 znakov, bez `* ? : [ ] \ /`).
pub const SHEET_REPORT: &str = "Report";

/// Registrovaný IANA typ XLSX odpovede (OOXML workbook). **Jedno miesto**:
/// držia sa priňom obe binárne cesty — knižný export
/// (`finance_book_export::ExportFormat::content_type`) aj report builder
/// (`rest_report_builder`), takže sa nemôže stať, že by jeden výstup
/// deklaroval iný typ než druhý, hoci generuje ten istý kontajner.
pub const XLSX_CONTENT_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet";

/// Hranica hybridu (rozhodnutie #5748): suma s týmto počtom alebo menej
/// platnými ciframi ide do numerickej bunky, o jednu viac do textovej.
///
/// Prečo 15: f64 rozlišuje po sebe idúce celé čísla do `2^53 =
/// 9007199254740992`, a `10^15 = 1000000000000000` je pod tou hranicou.
/// Mierka exportu je 0..=4 (`MAX_CURRENCY_SCALE`), takže delenie mocninou
/// desiatich je presné a výsledok je správne zaokrúhlené double kanonickej
/// hodnoty — naformátované na mierku vráti pôvodný reťazec. Pri 16 cifrách
/// už hranica neplatí (dôkaz a konkrétna hodnota:
/// `tests/finance_wi352_xlsx_export.rs`).
pub const MAX_SIGNIFICANT_DIGITS: usize = 15;

/// Zobrazovací formát dátumovej bunky. Vždy ISO, bez ohľadu na masku knihy
/// (pozri hlavičku modulu: maska je o zobrazení, nie o dátume).
pub const DATE_NUM_FORMAT: &str = "yyyy-mm-dd";

/// Excelovská epoha: 1900-01-01 = sekvenčný deň 1. Voľba konštanty
/// `25569` je posun z UNIX epochy (1900-01-01 je 25568 dní pred 1970-01-01,
/// plus 1 pre to, že Excel čísla od 1). Platí pre dátumy **od 1900-03-01**
/// vyššie: Excel dedične obsahuje neexistujúci 1900-02-29 (chyba Lotus
/// 1-2-3), takže pre skoršie dátumy je jeho séria o 1 väčšia, než by
/// zodpovedalo skutočnosti. Naše dátumy sú z projekcie knihy a overuje ich
/// `format_date` + `parse_date` (WI 222) — skoré dátumy neparsujeme, a
/// preto chybu neopakujeme ani nekomentujeme kódom, ktorý by ju obsluhoval.
const EXCEL_EPOCH_OFFSET: i64 = 25569;

// ---------------------------------------------------------------------------
// hybrid sumy
// ---------------------------------------------------------------------------

/// Kanonický desatinný reťazec sumy: `format_amount_i64` s `.` ako
/// desatinnou oddelovačom. To isté znenie, čo píše CSV (CSV má voliteľný
/// `decimal_sep`, XLSX numerická bunka ho nemá — separator je vec formátu,
/// nie hodnoty).
fn canonical_amount(minor: i64, scale: usize) -> String {
    format_amount_i64(minor, '.', scale)
}

/// **Počet platných cifier** kanonickej sumy — definícia z karty WI 352:
/// počet cifier celého čísla, ktoré vznikne z kanonickej desatinnej podoby
/// po odstránení desatinnej čiarky a počiatočných núl.
///
/// Príklady: `1250.50` → `125050` → 6; `0.05` → `5` → 1; `0.00` → `000` →
/// po orezaní núl prázdne → 0 (nulová suma je numerická, nie textová);
/// `-90071992547409.93` → znamienko sa nepočíta → 16.
///
/// Trailing nuly sa **mažú**: `1250.50` má 6 cifier, nie 4. Rozhodnutie je
/// na mieste, kde sa počítajú, a je otestované menovite.
pub fn significant_digits(canonical: &str) -> usize {
    let unsigned = canonical.strip_prefix('-').unwrap_or(canonical);
    let joined: String = unsigned.chars().filter(|c| *c != '.').collect();
    joined.trim_start_matches('0').len()
}

/// **Jediné miesto**, kde z peňažnej bunky vznikne `f64` pre numerickú
/// bunku XLSX. Rozhodnutie #5748: hodnota sa počíta z **kanonického
/// desatinného reťazca** — jeden krok, jedno zaokrúhlenie, a to správne
/// (`str::parse::<f64>` zaokrúhľuje na najbližšie double).
///
/// Parametre `minor` a `scale` tu vedome **nie sú vstupom hodnoty**.
/// Zostávajú v signatúre, lebo ich potrebuje volajúce miesto (hranica
/// hybridu, formát bunky) a lebo test
/// `wi352_hodnota_z_retezca_nie_z_divizia_minor` nimi dokazuje, že sa do
/// výpočtu nedostali. Dôvod, prečo sa to nedá dokazať len cez výstup:
/// do numerickej bunky sa dostanú sumy s ≤ 15 platnými ciframi a tie obe
/// cesty vypočítajú **rovnako** (`10^15 < 2^53`, namerané na ~1M hodnôt,
/// 0 kontrapríkladov). Kontrapríklad existuje až nad 15 ciframi —
/// `9007199254740993` pri mierke 2: kanonický reťazec
/// `90071992547409.93` sa parse-uje na double, ktoré sa na mierku formátuje
/// ako `90071992547409.94`, kým `minor as f64 / 10^scale` dá
/// `90071992547409.92`. Práve preto je výpočet samostatná funkcia:
/// inak by mutácia „použi minor units" nebola červená nikde.
pub fn amount_number(minor: i64, scale: usize, canonical: &str) -> Option<f64> {
    // `minor` a `scale` sa tu nepoužívajú — a to je ten kontrakt.
    let _ = (minor, scale);
    canonical.parse::<f64>().ok()
}

/// Rozhodnutie o bunke sumy: numerická alebo textová.
pub enum AmountCell {
    Number(f64),
    Text(String),
}

/// Hybrid (rozhodnutie #5748). Hranica sa rozhoduje od kanonického reťazca;
/// textová bunka dostáva **znenie, ktoré píše CSV** (`csv_text`), aby bol
/// textový tvar v oboch formátoch identický aj pri `decimal_sep = ','`.
pub fn amount_cell(minor: i64, scale: usize, csv_text: &str) -> AmountCell {
    let canonical = canonical_amount(minor, scale);
    if significant_digits(&canonical) <= MAX_SIGNIFICANT_DIGITS {
        if let Some(value) = amount_number(minor, scale, &canonical) {
            return AmountCell::Number(value);
        }
    }
    AmountCell::Text(csv_text.to_string())
}

/// Formát čísla podľa mierky meny (0..=4, `MAX_CURRENCY_SCALE`):
/// 0 → `#`, 1 → `#,##0.0`, 2 → `#,##0.00`, 3 → `#,##0.000`, 4 → `#,##0.0000`.
/// Grupovanie tisícov je o zobrazení, nie o hodnote — CSV ho nepoužíva
/// (rozhodnutie WI 225) a XLSX ho tiež nevynachádza: formát je maska,
/// `<v>` ostáva nedelené číslo. Mierka nad 4 nie je v grafe (validácia
/// nastavenia), reťazec by bol platný len preto, že je generický.
pub fn number_format_for_scale(scale: usize) -> String {
    if scale == 0 {
        return "#".to_string();
    }
    format!("#,##0.{}", "0".repeat(scale))
}

// ---------------------------------------------------------------------------
// dátumová bunka
// ---------------------------------------------------------------------------

/// Dni od 1970-01-01 (môže byť záporný). Howard Hinnantov algoritmus
/// `days_from_civil`: posunie marec na začiatok roka, čím sa prestupný deň
/// dostane na koniec, a počíta éry po 400 rokoch. Bez kalendárovej
/// knižnice — práve preto, aby XLSX neprinieslo novú závislosť (rozhodnutie
/// #5749: pribúda len `rust_xlsxwriter` a dev-only `calamine`).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let year_of_era = y - era * 400;
    let month_shift = if month > 2 { month - 3 } else { month + 9 } as i64;
    let day_of_year = (153 * month_shift + 2) / 5 + day as i64 - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146097 + day_of_era - 719468
}

/// Sekvenčný deň pre XLSX dátumovú bunku. Vzorec je platný pre dátumy od
/// 1900-03-01 (pozri komentár ku `EXCEL_EPOCH_OFFSET`).
///
/// **Dôležité:** vstupom je skutočný dátum zo záznamu, nie text podľa masky
/// knihy. Kniha s maskou `DD.MM.YYYY` má v CSV bunku `26.09.2026`; XLSX
/// bunka dostane deň, ktorý tomuto dátumu zodpovedá, a zobrazí ho ako
/// `2026-09-26`. Maska mení zobrazenie, nie hodnotu — keby sme sem vpísali
/// text masky, XLSX by o deň/dva klamal.
pub fn excel_serial_day(year: i64, month: u32, day: u32) -> i64 {
    days_from_civil(year, month, day) + EXCEL_EPOCH_OFFSET
}

// ---------------------------------------------------------------------------
// renderer
// ---------------------------------------------------------------------------

/// Formáty čísla per mierka. `Format` je hodnota, ktorú knižnica pri
/// zápise len porovnáva a priraďuje jej index; budovať ju na každý deň
/// v stĺpci by znamenalo toľko alokácií, koľko je buniek.
#[derive(Default)]
struct NumberFormats {
    by_scale: BTreeMap<usize, Format>,
}

impl NumberFormats {
    fn for_scale(&mut self, scale: usize) -> Format {
        self.by_scale
            .entry(scale)
            .or_insert_with(|| Format::new().set_num_format(number_format_for_scale(scale)))
            .clone()
    }
}

/// Vykreslí jeden list: hlavička ako textové bunky, riadky podľa typu
/// bunky. Riadok 0 je hlavička — XLSX nemá „skrytý" hlavičkový riadok,
/// preto aj prázdna kniha má platný list s hlavičkou (WI 216).
fn write_sheet(
    sheet: &mut Worksheet,
    headers: &[String],
    rows: &[Vec<Cell>],
    formats: &mut NumberFormats,
) -> Result<(), XlsxError> {
    for (col, header) in headers.iter().enumerate() {
        sheet.write_string(0, col as u16, header)?;
    }

    let date_format = Format::new().set_num_format(DATE_NUM_FORMAT);

    for (row, cells) in rows.iter().enumerate() {
        // `row + 1`: riadok 0 patrí hlavičke.
        let row_num = (row + 1) as u32;
        for (col, cell) in cells.iter().enumerate() {
            // `ColNum` je u16 (Excel limit 16 384 stĺpcov); list exportu má
            // 8 + `Tagy` + UDF stĺpcov, teda od limitu ďaleko.
            let col_num = col as u16;
            match cell {
                Cell::Text(text) => {
                    // Prázdna bunka sa nepíše: XLSX reprezentuje „žiadna
                    // hodnota" absenciou bunky, nie prázdnym reťazcom.
                    // (`Daň` je NULL → prázdna bunka, WI 271.)
                    if !text.is_empty() {
                        sheet.write_string(row_num, col_num, text)?;
                    }
                }
                Cell::Amount {
                    minor,
                    scale,
                    text,
                } => match amount_cell(*minor, *scale, text) {
                    AmountCell::Number(value) => {
                        let format = formats.for_scale(*scale);
                        sheet.write_number_with_format(row_num, col_num, value, &format)?;
                    }
                    AmountCell::Text(presne) => {
                        // `write_string`: knižnica reťazec na číslo
                        // nepremení (worksheet.rs:2948) — presný reťazec
                        // ostáva presný.
                        sheet.write_string(row_num, col_num, presne)?;
                    }
                },
                Cell::Date {
                    year,
                    month,
                    day,
                    ..
                } => {
                    let serial = excel_serial_day(*year, *month, *day);
                    sheet.write_number_with_format(row_num, col_num, serial as f64, &date_format)?;
                }
            }
        }
    }
    Ok(())
}

/// Chyba generovania XLSX. Dve tváre, **jedna odpoveď**:
///
/// * `Settings` — nastavenie mimo rozsah. Je to ten istý `ExportError` ako v
///   CSV ceste, nielen rovnaký tvar: `Display` ho posiela **bez zmeny**, takže
///   `render()` dostane reťazec, ktorý už obsahuje menovitý kód
///   (`export_bad_scale: …`), a odpoveď je pre CSV aj XLSX rovnaká.
///   Nový chybový kód sa tým nevzniká (D-126: alfabet sa nemení).
/// * `Writer` — nevyšiel zápis OOXML kontajnera. To je porucha generátora,
///   nie rozhodnutie modulu; REST z toho má `export_failed`, rovnako ako
///   `.mmb` z SQLite chyby.
#[derive(Debug)]
pub enum XlsxExportError {
    Settings(ExportError),
    Writer(XlsxError),
}

impl std::fmt::Display for XlsxExportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            // Posiela sa text `ExportError` ako tak — žiadny obal, žiadna
            // vlastná predpona. Práve to drží odpoveď XLSX identickú s CSV.
            Self::Settings(e) => write!(f, "{e}"),
            Self::Writer(e) => write!(f, "{e}"),
        }
    }
}

impl From<XlsxError> for XlsxExportError {
    fn from(e: XlsxError) -> Self {
        Self::Writer(e)
    }
}

/// **MYHSN-159:** fixnuté dokumentové vlastnosti workbooku. `rust_xlsxwriter`
/// defaultne píše do `docProps/core.xml` `dcterms:created` aj
/// `dcterms:modified` z `DocProperties::new()` = `ExcelDateTime::utc_now()`
/// s precíznosťou na sekundy — dva rendery tej istej datasety, ktoré sa
/// stretnú across sekundovú hranicu, tak dávajú rôzne bajty a round-trip
/// stráž WI 534 (`wi534_roundtrip_bajty_s_priamym_exportom`: bajty v ZIP-e
/// == bajty priameho exportu) raz za čas zlyhá. Pinované `1980-01-01`
/// zodpovedá DOS epoche, ktorú už používa ZIP wrapper balíka
/// (`finance_export_package` — fixný `last_modified` bez feature `time`),
/// takže export je opakovateľný bajt po bajte. Metadata nemenia nič, čo
/// účtovník číta z buniek a listov.
fn deterministic_properties() -> Result<DocProperties, XlsxError> {
    let date = ExcelDateTime::from_ymd(1980, 1, 1)?;
    Ok(DocProperties::new().set_creation_datetime(&date))
}

/// **Výstupný bod WI 352:** XLSX knihy ako **bajty** (nie súbor na disku —
/// REST odpoveď putuje priamo do `Body::from`). Workbook má dva listy:
/// `Transakcie` (hlavička z `header_cells`, WI 225/240) a `Faktúry`
/// (9 stĺpcov z `HEADERS`, WI 271/282). Rozsah oboch listov je rozsah
/// príslušného generátora — XLSX nepridáva ani neodoberá stĺpce.
///
/// Chyby riadkov (neplatný dátum, `i64::MIN`, prekročenie zostatku) nie sú
/// chyby generovania: list neobsahuje poškodený riadok a počty hlási
/// `tx_sheet`/`invoice_sheet`, rovnako ako pri CSV. Chybou je len to, keď
/// je nastavenie mimo rozsahu alebo keď nevyjde zápis kontajnera — to REST
/// oznámi ako `export_failed` s rovnakou správou ako pri CSV.
///
/// `validate()` oboch nastavení beží **skôr**, než sa postaví hocijaká bunka
/// (D-37: pravidlo o mierke má jedno miesto a jeden následok pre oba
/// formáty). Kniha s `currency_scale` 5..=8 je legálny stav registra mien a
/// dva formáty na nej nesmú rozprávať dve pravdy.
pub fn export_xlsx(
    txs: &[ExportTx],
    tx_settings: &ExportSettings,
    invoices: &[ExportInvoice],
    invoice_settings: &InvoiceExportSettings,
) -> Result<Vec<u8>, XlsxExportError> {
    tx_settings.validate().map_err(XlsxExportError::Settings)?;
    invoice_settings
        .validate()
        .map_err(XlsxExportError::Settings)?;

    let tx_sheet = tx_sheet(txs, tx_settings);
    let invoice_sheet = invoice_sheet(invoices, invoice_settings);

    let mut workbook = Workbook::new();
    workbook.set_properties(&deterministic_properties()?);
    let mut formats = NumberFormats::default();

    let sheet = workbook.add_worksheet();
    sheet.set_name(SHEET_TRANSACTIONS)?;
    write_sheet(sheet, &tx_sheet.headers, &tx_sheet.rows, &mut formats)?;

    let sheet = workbook.add_worksheet();
    sheet.set_name(SHEET_INVOICES)?;
    write_sheet(sheet, &invoice_sheet.headers, &invoice_sheet.rows, &mut formats)?;

    // `save_to_buffer` → `Vec<u8>`: ZIP (OOXML) v pamäti. Na disk sa
    // nezapisuje nič, čítacia cesta nesmie nič napísať (WI 252).
    workbook.save_to_buffer().map_err(XlsxExportError::Writer)
}

/// **Výstupný bod WI 499:** XLSX **report buildera** ako bajty — jeden list
/// (`SHEET_REPORT`), hlavičku aj riadky dostáva od volajúceho.
///
/// Prečo nepoužíva `tx_sheet`/`invoice_sheet`: report builder má inú
/// množinu stĺpcov — dimenzia a **aliasy metrík** v poradí, v akom ich
/// klient poslal, nie CSV hlavičky transakcií. Karta 499 preto žiada, aby
/// sa **riadky brali z toho istého čítania** ako JSON odpoveď a len sa
/// vykreslili iným formátom; druhý zdroj pravdy by bol druhý report.
///
/// Čo z 352 sa tu **preberá bez prepisu** (D-37): `write_sheet` ako jediný
/// renderer buniek, hybrid sumy `amount_cell` (rozhodnutie #5748: ≤ 15
/// platných cifier numericky, inak textová bunka s presným reťazcom),
/// `number_format_for_scale` per mierka a pravidlo, že prázdny text sa do
/// workbooku nepíše. `NumberFormats` je zdieľaný pre celý workbook, takže
/// dve groupy s rôznym `currency_scale` dostanú každá svoju masku v tom
/// istom stĺpci — report nemá jednu mierku súboru, mierku nesie riadok.
///
/// `Settings` vetva `XlsxExportError` tu nevznikne — report nečíta
/// `ExportSettings` a žiadne nastavenie nevaliduje (pozri odsek o WI 499 v
/// hlavičke modulu). Viditeľnosť je `pub(crate)`, nie `pub`: parameterom je
/// `Cell`, ktorý je `pub(crate)` (WI 225) — verejné API by zverejnilo typ,
/// ktorý modul vedome nedáva navonok.
pub(crate) fn export_report_xlsx(
    headers: &[String],
    rows: &[Vec<Cell>],
) -> Result<Vec<u8>, XlsxExportError> {
    let mut workbook = Workbook::new();
    workbook.set_properties(&deterministic_properties()?);
    let mut formats = NumberFormats::default();

    let sheet = workbook.add_worksheet();
    sheet.set_name(SHEET_REPORT)?;
    write_sheet(sheet, headers, rows, &mut formats)?;

    workbook.save_to_buffer().map_err(XlsxExportError::Writer)
}
