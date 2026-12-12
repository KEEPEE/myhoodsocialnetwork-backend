#![cfg(feature = "module-finance")]
//! **WI 230 (F19, D-138):** testy náhľadu **XML Spreadsheet 2003** (Excel) —
//! prvý hárok, mapovanie stĺpcov zdieľané s CSV rezom, bunky
//! `String`/`Number`/`DateTime`/`Boolean`/`Error`, `ss:Index`, entity,
//! komentáre, mierka meny a náhľad **bez zápisu**.
//!
//! **Všetky vstupy sú syntetické XML texty** napísané podľa verejnej
//! Microsoft špecifikácie SpreadsheetML (rozhodnutie D-138: testy nie sú na
//! súboroch exportovaných z MMEX a kód MMEX sa nečítal — clean-room D-104).
//! Žiadny zápis, žiadne ID, žiadna sieť, žiadna REST ruta.

use node::modules::finance_csv::DateFormat;
use node::modules::finance_xml::{preview_xml, XmlError, XmlSettings, DEFAULT_MAX_XML_ROWS};

/// Namespace XML Spreadsheet 2003 — nositeľom testy nesmú chýbať (inak
/// každé meranie zaplaví varovanie `xml_namespace_missing`).
const NS: &str = "urn:schemas-microsoft-com:office:spreadsheet";

fn s(text: &str) -> &[u8] {
    text.as_bytes()
}

/// Bunka s hodnotou `value` typu `kind` (`String`/`Number`/`DateTime`/…).
fn cell(kind: &str, value: &str) -> String {
    format!("<Cell><Data ss:Type=\"{kind}\">{value}</Data></Cell>")
}

/// Bunka doslovne — presne tak, ako ju napísal writer (bunka bez `Data`,
/// samouzavretá, alebo s `ss:Index`/`ss:StyleID`).
fn raw(xml: &str) -> String {
    xml.to_string()
}

/// Riadok z buniek; `cells` sú hotové `<Cell>…</Cell>` reťazce.
fn row(cells: impl IntoIterator<Item = String>) -> String {
    let joined: String = cells.into_iter().collect();
    format!("<Row>{joined}</Row>\n")
}

/// Hlavička: prvý riadok s textovými bunkami `names`.
fn header(names: &[&str]) -> String {
    row(names.iter().map(|n| cell("String", n)))
}

/// Hárok `name` s jednou `Table` a riadkami `rows`.
fn sheet_named(name: &str, rows: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <Workbook xmlns:ss=\"{NS}\">\n\
         <Worksheet ss:Name=\"{name}\">\n\
         <Table>\n{rows}</Table>\n\
         </Worksheet>\n</Workbook>\n"
    )
}

/// Štandardný hárok `Sheet1`.
fn sheet(rows: &str) -> String {
    sheet_named("Sheet1", rows)
}

/// Dátový riadok trojstĺpcového hárku: dátum (String), suma (Number),
/// kategória (String).
fn data_row(date: &str, amount: &str, category: &str) -> String {
    row([
        cell("String", date),
        cell("Number", amount),
        cell("String", category),
    ])
}

/// Dátový riadok štvorstĺpcového hárku `DATE/AMOUNT/PAYEE/CATEGORY`.
fn data_row_payee(date: &str, amount: &str, payee: &str, category: &str) -> String {
    row([
        cell("String", date),
        cell("Number", amount),
        cell("String", payee),
        cell("String", category),
    ])
}

/// Nastavenie len s mierkou meny (ostatné defaulty).
fn scale_settings(scale: usize) -> XmlSettings {
    XmlSettings {
        currency_scale: scale,
        ..XmlSettings::default()
    }
}

/// Happy path: hlavička `DATE/AMOUNT/PAYEE/CATEGORY`, sumy ako
/// `ss:Type="Number"`, texty ako `String`. Náhľad bez zápisu ukáže záznamy,
/// názov hárku, stĺpce a kanonické súčty.
#[test]
fn happy_path_number_bunky_a_kanonické_súčty() {
    let file = sheet(
        &(header(&["DATE", "AMOUNT", "PAYEE", "CATEGORY"])
            + &data_row_payee("2026-01-02", "1500.00", "Zamestnavatel", "Prijem")
            + &data_row_payee("2026-01-05", "-42.50", "Pekaren", "Jedlo")),
    );
    let p = preview_xml(s(&file), &XmlSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.sheet_name.as_deref(), Some("Sheet1"));
    assert_eq!(p.columns, vec!["DATE", "AMOUNT", "PAYEE", "CATEGORY"]);
    assert_eq!(p.total_rows, 2);
    assert_eq!(p.records.len(), 2, "{:?}", p.errors);
    assert!(p.errors.is_empty(), "{:?}", p.errors);
    assert!(p.warnings.is_empty(), "{:?}", p.warnings);
    assert_eq!(
        (p.records[0].year, p.records[0].month, p.records[0].day),
        (2026, 1, 2)
    );
    assert_eq!(p.records[0].amount_i64, 150_000);
    assert_eq!(p.records[0].payee, "Zamestnavatel");
    assert_eq!(p.records[0].category_path, vec!["Prijem"]);
    assert_eq!(p.records[1].amount_i64, -4_250);
    assert_eq!(p.income_total_i64, 150_000);
    assert_eq!(p.expense_total_i64, -4_250);
}

/// Sumy v bunke `String` sa parsujú tolerantne nastaveným `decimal_sep`
/// (rovnako ako CSV); bunka `Number` bodku vždy.
#[test]
fn string_sumy_s_decimal_sep_ciarka() {
    let file = sheet(
        &(header(&["DATE", "AMOUNT", "CATEGORY"])
            + &row([
                cell("String", "2026-02-01"),
                cell("String", "1234,56"),
                cell("String", "Prijem"),
            ])),
    );
    let settings = XmlSettings {
        decimal_sep: ',',
        ..XmlSettings::default()
    };
    let p = preview_xml(s(&file), &settings).expect("náhľad musí prejsť");
    assert_eq!(p.records.len(), 1, "{:?}", p.errors);
    assert_eq!(p.records[0].amount_i64, 123_456);
    assert_eq!(p.income_total_i64, 123_456);
}

/// Nulová suma je platná hodnota (D-135), nie chyba.
#[test]
fn nulova_suma_platna_hodnota() {
    let file =
        sheet(&(header(&["DATE", "AMOUNT", "CATEGORY"]) + &data_row("2026-03-01", "0", "Prevod")));
    let p = preview_xml(s(&file), &XmlSettings::default()).expect("náhľad musí prejsť");
    assert!(p.errors.is_empty(), "{:?}", p.errors);
    assert_eq!(p.records.len(), 1);
    assert_eq!(p.records[0].amount_i64, 0);
    assert_eq!(p.income_total_i64, 0);
    assert_eq!(p.expense_total_i64, 0);
}

/// Záporná suma patrí do výdajov; kladná (aj nulová) do príjmov.
#[test]
fn zaporna_suma_ide_do_vydajov() {
    let file = sheet(
        &(header(&["DATE", "AMOUNT", "CATEGORY"]) + &data_row("2026-03-02", "-10.00", "Jedlo")),
    );
    let p = preview_xml(s(&file), &XmlSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.records[0].amount_i64, -1_000);
    assert_eq!(p.income_total_i64, 0);
    assert_eq!(p.expense_total_i64, -1_000);
}

/// `ss:Index` na bunke znamená „som na pozícii N“: predchádzajúce bunky sú
/// prázdne. Bez presunu by hodnota dopadla o stĺpec vedľa.
#[test]
fn ss_index_presune_bunku_a_prednou_doplni_prazdnu() {
    let file = sheet(
        &(header(&["DATE", "AMOUNT", "PAYEE", "CATEGORY"])
            + &row([
                cell("String", "2026-04-01"),
                cell("Number", "7.00"),
                // bunka na pozícii 4 = CATEGORY; pozícia 3 (PAYEE) je prázdna
                raw("<Cell ss:Index=\"4\"><Data ss:Type=\"String\">Doprava</Data></Cell>"),
            ])),
    );
    let p = preview_xml(s(&file), &XmlSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.records.len(), 1, "{:?}", p.errors);
    assert_eq!(p.records[0].category_path, vec!["Doprava"]);
    assert_eq!(p.records[0].payee, "", "prázdna bunka pred `ss:Index`");
}

/// Bunka bez `Data` (`<Cell/>`, `<Cell ss:StyleID="…"></Cell>`) je prázdna
/// hodnota: v textovom stĺpci prázdny text, v kategórii chyba riadku.
#[test]
fn bunky_bez_data_su_prazdne_hodnoty() {
    let file = sheet(
        &(header(&["DATE", "AMOUNT", "PAYEE", "CATEGORY"])
            + &row([
                cell("String", "2026-04-02"),
                cell("Number", "3.00"),
                raw("<Cell/>"),
                cell("String", "Jedlo"),
            ])
            + &row([
                cell("String", "2026-04-03"),
                cell("Number", "4.00"),
                cell("String", "Pekaren"),
                raw("<Cell ss:StyleID=\"s62\"></Cell>"),
            ])),
    );
    let p = preview_xml(s(&file), &XmlSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.records.len(), 1);
    assert_eq!(p.records[0].payee, "", "`<Cell/>` je prázdny príjemca");
    assert_eq!(p.errors.len(), 1, "{:?}", p.errors);
    assert_eq!(p.errors[0].code, "xml_missing_category");
    assert_eq!(p.errors[0].row_no, 3);
}

/// Bunka `DateTime` má tvar `YYYY-MM-DDTHH:MM:SS`; hodiny sa ignorujú,
/// rozhodujúce je Y/M/D. Zlý mesiac je chyba riadku `xml_bad_date`.
#[test]
fn datetime_bunka_v_datumovem_stlpci() {
    let file = sheet(
        &(header(&["DATE", "AMOUNT", "CATEGORY"])
            + &row([
                cell("DateTime", "2026-01-02T10:30:00"),
                cell("Number", "1.00"),
                cell("String", "Prijem"),
            ])
            + &row([
                cell("DateTime", "2026-02-03T23:59:59.000+01:00"),
                cell("Number", "2.00"),
                cell("String", "Prijem"),
            ])
            + &row([
                cell("DateTime", "2026-13-01T00:00:00"),
                cell("Number", "3.00"),
                cell("String", "Prijem"),
            ])),
    );
    let p = preview_xml(s(&file), &XmlSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.records.len(), 2, "{:?}", p.errors);
    assert_eq!(
        (p.records[0].year, p.records[0].month, p.records[0].day),
        (2026, 1, 2)
    );
    assert_eq!(
        (p.records[1].year, p.records[1].month, p.records[1].day),
        (2026, 2, 3),
        "časové pásmo nemení deň náhľadu"
    );
    assert_eq!(p.errors.len(), 1, "{:?}", p.errors);
    assert_eq!(p.errors[0].code, "xml_bad_date");
    assert_eq!(p.errors[0].row_no, 4);
}

/// Samouzavreté `<Cell/>` a komentáre — `>` vnútri komentára nesmie uzavrieť
/// značku ani posunúť parser mimo hárok.
#[test]
fn self_closing_cell_a_komentar_s_lt_gt() {
    let file = sheet(
        &(header(&["DATE", "AMOUNT", "CATEGORY"])
            + "<!-- poznámka writeru: ak a > b, riadok vynechať -->\n"
            + &row([
                cell("String", "2026-05-01"),
                raw("<Cell ss:Index=\"2\"/>"),
                cell("String", "Jedlo"),
            ])
            + "<!-- ďalší komentár -->\n"
            + &data_row("2026-05-02", "9.00", "Pekaren")),
    );
    let p = preview_xml(s(&file), &XmlSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.total_rows, 2);
    assert_eq!(p.records.len(), 1, "{:?}", p.errors);
    assert_eq!(p.records[0].amount_i64, 900);
    assert_eq!(p.errors.len(), 1);
    assert_eq!(p.errors[0].code, "xml_amount_empty");
    assert_eq!(p.errors[0].row_no, 2, "komentár nie je riadok");
}

/// XML entity: päť mienovaných a číselné referencie sa rozbalia v texte
/// bunky aj v hodnote atribútu (`ss:Name`).
#[test]
fn entity_v_payee_a_v_nazve_harku() {
    let rows = header(&["DATE", "AMOUNT", "PAYEE", "CATEGORY"])
        + &row([
            cell("String", "2026-06-01"),
            cell("Number", "5.00"),
            cell(
                "String",
                "Pekareň &amp; Pe&#269;ivo &apos;U Zlatého rožňa&apos;",
            ),
            cell("String", "Jedlo"),
        ]);
    let file = sheet_named("Pečivo &amp; káva", &rows);
    let p = preview_xml(s(&file), &XmlSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.sheet_name.as_deref(), Some("Pečivo & káva"));
    assert_eq!(p.records.len(), 1, "{:?}", p.errors);
    assert_eq!(
        p.records[0].payee, "Pekareň & Pečivo 'U Zlatého rožňa'",
        "entity sa musia rozbalit"
    );
}

/// Viac `Worksheet`: WI 230 spracováva **prvý** hárok a ďalšie len varuje.
#[test]
fn viac_worksheet_varovanie_a_spracuje_sa_prvy() {
    let file = format!(
        "<Workbook xmlns:ss=\"{NS}\">\n<Worksheet ss:Name=\"Prvy\">\n<Table>\n{}\
         </Table>\n</Worksheet>\n<Worksheet ss:Name=\"Druhy\">\n<Table>\n{}\
         </Table>\n</Worksheet>\n</Workbook>\n",
        header(&["DATE", "AMOUNT", "CATEGORY"]) + &data_row("2026-07-01", "1.00", "Prijem"),
        header(&["DATE", "AMOUNT", "CATEGORY"]) + &data_row("2026-07-02", "999.00", "Iny"),
    );
    let p = preview_xml(s(&file), &XmlSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.sheet_name.as_deref(), Some("Prvy"));
    assert_eq!(p.records.len(), 1);
    assert_eq!(p.records[0].amount_i64, 100, "druhý hárok sa nespracúva");
    assert_eq!(
        p.warnings
            .iter()
            .filter(|w| w.starts_with("xml_extra_worksheets_ignored"))
            .count(),
        1,
        "{:?}",
        p.warnings
    );
}

/// Ďalšia `Table` v tom istom hároku sa tiež len oznámi varovaním
/// (rozhodnutie nad rámec karty: riadky dvoch tabuliek sa nelúčia spolu).
#[test]
fn extra_table_varovanie_a_nelúči_sa() {
    let file = format!(
        "<Workbook xmlns:ss=\"{NS}\">\n<Worksheet ss:Name=\"Sheet1\">\n<Table>\n{}</Table>\n\
         <Table>\n{}</Table>\n</Worksheet>\n</Workbook>\n",
        header(&["DATE", "AMOUNT", "CATEGORY"]) + &data_row("2026-07-03", "2.00", "Prijem"),
        header(&["DATE", "AMOUNT", "CATEGORY"]) + &data_row("2026-07-04", "500.00", "Ina"),
    );
    let p = preview_xml(s(&file), &XmlSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.records.len(), 1);
    assert_eq!(p.income_total_i64, 200);
    assert!(
        p.warnings
            .iter()
            .any(|w| w.starts_with("xml_extra_tables_ignored")),
        "{:?}",
        p.warnings
    );
}

/// Štrukturálne chyby: cudzí XML je `xml_not_workbook` (mená značiek sú
/// case-citlivé, `<workbook>` teda nie je hárok), `Table` bez riadkov je
/// `xml_empty`, prázdny vstup tiež nie je hárok.
#[test]
fn not_workbook_a_empty_table_bez_riadkov() {
    let settings = XmlSettings::default();
    assert_eq!(
        preview_xml(s("<catalog><row/></catalog>"), &settings),
        Err(XmlError::NotWorkbook)
    );
    assert_eq!(
        preview_xml(
            s("<workbook><Worksheet><Table><Row/></Table></Worksheet></workbook>"),
            &settings
        ),
        Err(XmlError::NotWorkbook),
        "`workbook` nie je `Workbook` — XML je case-citlivé"
    );
    assert_eq!(
        preview_xml(s(""), &settings),
        Err(XmlError::NotWorkbook),
        "prázdny vstup nie je hárok"
    );
    let empty = sheet("");
    assert_eq!(preview_xml(s(&empty), &settings), Err(XmlError::Empty));
    let no_table =
        format!("<Workbook xmlns:ss=\"{NS}\"><Worksheet ss:Name=\"x\"></Worksheet></Workbook>");
    assert_eq!(preview_xml(s(&no_table), &settings), Err(XmlError::Empty));
}

/// Prázdny prvý riadok aj nepoužiteľná hlavička (chýbajú povinné polia) sú
/// menovitá chyba riadka `xml_no_header` — náhľad neskončil ako štruktúra.
#[test]
fn no_header_prazdna_hlavicka_a_nepouzitelna_hlavicka() {
    let blank = sheet(&row([
        raw("<Cell/>"),
        raw("<Cell/>"),
        raw("<Cell><Data ss:Type=\"String\"></Data></Cell>"),
    ]));
    let p = preview_xml(s(&blank), &XmlSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.records.len(), 0);
    assert_eq!(p.errors.len(), 1, "{:?}", p.errors);
    assert_eq!(p.errors[0].code, "xml_no_header");
    assert_eq!(p.errors[0].row_no, 1);

    let unknown = sheet(
        &(header(&["A", "B", "C"]) + &data_row_payee("2026-08-01", "1.00", "Pekaren", "Jedlo")),
    );
    let p = preview_xml(s(&unknown), &XmlSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.errors.len(), 1, "{:?}", p.errors);
    assert_eq!(p.errors[0].code, "xml_no_header");
    assert!(
        p.errors[0].detail.contains("map_missing_field") && p.errors[0].detail.contains("chýba"),
        "detail musí povedať čo chýba: {:?}",
        p.errors[0].detail
    );
}

/// Mierka meny je parameter (D-135): 0 aj 3 desatinné miesta sa aplikujú,
/// 9 je mimo rozsahu → `xml_bad_scale`.
#[test]
fn mierka_meny_0_a_3_a_mimo_rozsahu_9() {
    let file =
        sheet(&(header(&["DATE", "AMOUNT", "CATEGORY"]) + &data_row("2026-09-01", "5", "Prijem")));
    let p = preview_xml(s(&file), &scale_settings(0)).expect("mierka 0 musí prejsť");
    assert_eq!(p.records[0].amount_i64, 5);

    let file3 = sheet(
        &(header(&["DATE", "AMOUNT", "CATEGORY"]) + &data_row("2026-09-01", "5.250", "Prijem")),
    );
    let p = preview_xml(s(&file3), &scale_settings(3)).expect("mierka 3 musí prejsť");
    assert_eq!(p.records[0].amount_i64, 5_250);

    assert_eq!(
        preview_xml(s(&file), &scale_settings(9)),
        Err(XmlError::BadScale { value: 9 }),
        "mierka 9 je mimo 0..=4"
    );
}

/// Strop dátových riadkov je nastavenie: prekročenie je štrukturálna chyba
/// `xml_too_many_rows` (limit v kóde), default je 100 000.
#[test]
fn strop_riadkov_xml_too_many_rows() {
    let rows: String = header(&["DATE", "AMOUNT", "CATEGORY"])
        + &data_row("2026-10-01", "1.00", "Prijem")
        + &data_row("2026-10-02", "2.00", "Prijem")
        + &data_row("2026-10-03", "3.00", "Prijem");
    let file = sheet(&rows);
    let settings = XmlSettings {
        max_rows: 2,
        ..XmlSettings::default()
    };
    assert_eq!(
        preview_xml(s(&file), &settings),
        Err(XmlError::TooManyRows { limit: 2 })
    );
    // presne limit ešte prejde a default je dohodnutá hodnota
    let exact = XmlSettings {
        max_rows: 3,
        ..XmlSettings::default()
    };
    assert_eq!(
        preview_xml(s(&file), &exact)
            .expect("3 riadky prejdú")
            .total_rows,
        3
    );
    assert_eq!(DEFAULT_MAX_XML_ROWS, 100_000);
}

/// Error bunka v kľúčovom stĺpci = chyba riadka **aj** varovanie; Boolean
/// v textovom stĺpci je len varovanie a text sa preberá doslovne.
#[test]
fn error_bunka_v_sumje_chyba_a_boolean_varovanie() {
    let file = sheet(
        &(header(&["DATE", "AMOUNT", "PAYEE", "CATEGORY"])
            + &row([
                cell("String", "2026-11-01"),
                cell("Error", "#N/A"),
                cell("String", "Pekaren"),
                cell("String", "Jedlo"),
            ])
            + &row([
                cell("String", "2026-11-02"),
                cell("Number", "2.00"),
                cell("Boolean", "true"),
                cell("String", "Jedlo"),
            ])),
    );
    let p = preview_xml(s(&file), &XmlSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.errors.len(), 1, "{:?}", p.errors);
    assert_eq!(p.errors[0].code, "xml_bad_amount");
    assert_eq!(p.errors[0].row_no, 2);
    assert_eq!(p.records.len(), 1);
    assert_eq!(p.records[0].payee, "true", "Boolean sa preberá ako text");
    let unsupported: Vec<&String> = p
        .warnings
        .iter()
        .filter(|w| w.starts_with("xml_unsupported_cell_type"))
        .collect();
    assert_eq!(unsupported.len(), 2, "{:?}", p.warnings);
    assert!(unsupported.iter().any(|w| w.contains("Error")));
    assert!(unsupported.iter().any(|w| w.contains("Boolean")));
}

/// Neznámy `ss:Type` sa berie ako text a varuje tým istým kódom; dátum v
/// bunke `Number` je chyba (`xml_bad_date`), nie tichý súčet.
#[test]
fn neznamy_type_varuje_a_number_v_datume_chyba() {
    let file = sheet(
        &(header(&["DATE", "AMOUNT", "CATEGORY"])
            + &row([
                cell("Number", "20260101"),
                cell("Number", "1.00"),
                cell("String", "Prijem"),
            ])
            + &row([
                cell("String", "2026-01-02"),
                cell("Number", "2.00"),
                cell("Money", "Jedlo"),
            ])),
    );
    let p = preview_xml(s(&file), &XmlSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.records.len(), 1, "{:?}", p.errors);
    assert_eq!(
        p.records[0].category_path,
        vec!["Jedlo"],
        "neznámy typ sa berie ako text"
    );
    assert_eq!(p.errors.len(), 1, "{:?}", p.errors);
    assert_eq!(p.errors[0].code, "xml_bad_date");
    assert_eq!(p.errors[0].row_no, 2);
    assert!(
        p.warnings
            .iter()
            .any(|w| w.starts_with("xml_unsupported_cell_type") && w.contains("Money")),
        "{:?}",
        p.warnings
    );
}

/// `ss:Index` na riadku je číslo riadka, ktoré vidí človek v hárku — chyby a
/// záznamy ho používajú, vynechané riadky sa nedotvárajú.
#[test]
fn ss_index_na_riadku_urcuje_cislo_riadku() {
    let file = sheet(
        &(header(&["DATE", "AMOUNT", "CATEGORY"])
            + "<Row ss:Index=\"7\">"
            + &cell("String", "2026-12-01")
            + &cell("Number", "xx")
            + &cell("String", "Jedlo")
            + "</Row>\n"),
    );
    let p = preview_xml(s(&file), &XmlSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.total_rows, 1);
    assert_eq!(p.errors.len(), 1, "{:?}", p.errors);
    assert_eq!(p.errors[0].row_no, 7);
    assert_eq!(p.errors[0].code, "xml_bad_amount");
}

/// Mapovanie je **zdieľané s CSV rezom**: `Výber`/`Vklad` majú kanonické
/// znamienko, oboje naraz je chyba, neznámy stĺpec len varuje.
#[test]
fn vyber_vklad_kanon_a_ignored_column_zdielane_s_csv() {
    let file = sheet(
        &(header(&[
            "DATE",
            "WITHDRAWAL",
            "DEPOSIT",
            "CATEGORY",
            "NEJAKY_STLPEC",
            "UDF:1",
        ]) + &row([
            cell("String", "2027-01-01"),
            cell("Number", "10.00"),
            raw("<Cell/>"),
            cell("String", "Jedlo"),
            cell("String", "hocičo"),
            cell("String", "x"),
        ]) + &row([
            cell("String", "2027-01-02"),
            raw("<Cell/>"),
            cell("Number", "20.00"),
            cell("String", "Prevod"),
            cell("String", "hocičo"),
            cell("String", "x"),
        ]) + &row([
            cell("String", "2027-01-03"),
            cell("Number", "1.00"),
            cell("Number", "2.00"),
            cell("String", "Konflikt"),
            cell("String", "hocičo"),
            cell("String", "x"),
        ])),
    );
    let p = preview_xml(s(&file), &XmlSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.records.len(), 2, "{:?}", p.errors);
    assert_eq!(p.records[0].amount_i64, -1_000, "`Výber` → záporný kanon");
    assert_eq!(p.records[1].amount_i64, 2_000, "`Vklad` → kladný kanon");
    assert_eq!(p.errors.len(), 1);
    assert_eq!(p.errors[0].code, "xml_row_conflict");
    assert!(p
        .warnings
        .iter()
        .any(|w| w.starts_with("ignored_column: stĺpec `NEJAKY_STLPEC`")));
    assert!(p.warnings.iter().any(|w| w.starts_with("ignored_udf")));
}

/// Textový dátum sa riadi maskou `date_format` (rovnako ako CSV); zlá maska
/// je chyba riadku, nie tichý posun.
#[test]
fn textovy_datum_podla_masky_a_zly_format() {
    let file = sheet(
        &(header(&["DATE", "AMOUNT", "CATEGORY"]) + &data_row("31.12.2026", "1.00", "Prijem")),
    );
    let p = preview_xml(s(&file), &XmlSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.errors.len(), 1, "defaultná maska je YYYY-MM-DD");
    assert_eq!(p.errors[0].code, "xml_bad_date");

    let settings = XmlSettings {
        date_format: DateFormat::Dmy,
        ..XmlSettings::default()
    };
    let p = preview_xml(s(&file), &settings).expect("DD.MM.YYYY musí prejsť");
    assert_eq!(p.records.len(), 1);
    assert_eq!(
        (p.records[0].year, p.records[0].month, p.records[0].day),
        (2026, 12, 31)
    );
}

/// Determinizmus (dva náhľady toho istého vstupu sú zhodné), BOM, CRLF a
/// neplatné UTF-8 → `xml_not_utf8`.
#[test]
fn determinizmus_bom_crlf_a_ne_utf8() {
    let file = sheet(
        &(header(&["DATE", "AMOUNT", "CATEGORY"]) + &data_row("2027-02-02", "12.34", "Prijem")),
    );
    let a = preview_xml(s(&file), &XmlSettings::default()).expect("prvý náhľad");
    let b = preview_xml(s(&file), &XmlSettings::default()).expect("druhý náhľad");
    assert_eq!(a, b, "náhľad musí byť deterministický");

    let bom_crlf = format!("\u{feff}{}", file.replace('\n', "\r\n"));
    let c = preview_xml(bom_crlf.as_bytes(), &XmlSettings::default())
        .expect("BOM a CRLF sa strpia/tolerujú");
    assert_eq!(c, a, "BOM/CRLF nemenia výsledok");

    let not_utf8: Vec<u8> = b"<Workbook xmlns:ss=\"urn:schemas-microsoft-com:office:spreadsheet\">\
                             <Worksheet><Table>\xc3\x28</Table></Worksheet></Workbook>"
        .to_vec();
    assert_eq!(
        preview_xml(&not_utf8, &XmlSettings::default()),
        Err(XmlError::NotUtf8),
        "neplatné UTF-8 nesmie ticho prejsť"
    );
}

/// Namespace chýba → hárok sa spracuje a varuje (`xml_namespace_missing`);
/// prefix `ss:` je ľubovoľný, lokálne mená atribútov rozhodujú.
#[test]
fn namespace_chyba_varuje_a_libovolny_prefix_funcne() {
    let no_ns = "<Workbook><Worksheet ss:Name=\"x\"><Table>".to_string()
        + &header(&["DATE", "AMOUNT", "CATEGORY"])
        + &data_row("2027-03-01", "1.00", "Prijem")
        + "</Table></Worksheet></Workbook>";
    let p = preview_xml(s(&no_ns), &XmlSettings::default()).expect("bez namespace musí prejsť");
    assert_eq!(p.records.len(), 1);
    assert!(
        p.warnings
            .iter()
            .any(|w| w.starts_with("xml_namespace_missing")),
        "{:?}",
        p.warnings
    );

    let other_prefix = "<Workbook xmlns:md=\"urn:schemas-microsoft-com:office:spreadsheet\">\
                        <Worksheet md:Name=\"Prefix\"><Table>"
        .to_string()
        + &header(&["DATE", "AMOUNT", "CATEGORY"])
        + &data_row("2027-03-02", "2.00", "Prijem")
        + "</Table></Worksheet></Workbook>";
    let p = preview_xml(s(&other_prefix), &XmlSettings::default()).expect("iný prefix musí prejsť");
    assert_eq!(p.sheet_name.as_deref(), Some("Prefix"));
    assert_eq!(p.records[0].amount_i64, 200);
    assert!(
        !p.warnings
            .iter()
            .any(|w| w.starts_with("xml_namespace_missing")),
        "{:?}",
        p.warnings
    );
}

/// `>` v hodnote atribútu značku neuzavrie (quote-aware tokenizátor) a
/// atribút bez `Data` (`ss:StyleID`) je bežná prázdna bunka.
#[test]
fn gt_v_atribute_neuzavrie_znacku() {
    let file = format!(
        "<Workbook xmlns:ss=\"{NS}\"><Worksheet ss:Name=\"A > B\"><Table>{}{}</Table>\
         </Worksheet></Workbook>",
        header(&["DATE", "AMOUNT", "CATEGORY"]),
        row([
            raw("<Cell ss:StyleID=\"s62\"><Data ss:Type=\"String\">2027-04-01</Data></Cell>"),
            cell("Number", "3.00"),
            cell("String", "Prijem"),
        ])
    );
    let p = preview_xml(s(&file), &XmlSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.sheet_name.as_deref(), Some("A > B"));
    assert_eq!(p.records.len(), 1, "{:?}", p.errors);
    assert_eq!(p.records[0].amount_i64, 300);
}

/// Chýbajúca kategória je chyba riadku (rovnaké pravidlo ako CSV rez),
/// prázdna suma `xml_amount_empty` a zlý formát sumy `xml_bad_amount`.
#[test]
fn chyby_riadkov_kategoria_prazdna_suma_zla_suma() {
    let file = sheet(
        &(header(&["DATE", "AMOUNT", "CATEGORY"])
            + &row([
                cell("String", "2027-05-01"),
                cell("Number", "1.00"),
                cell("String", "   "),
            ])
            + &row([
                cell("String", "2027-05-02"),
                raw("<Cell/>"),
                cell("String", "Jedlo"),
            ])
            + &row([
                cell("String", "2027-05-03"),
                cell("Number", "1,234.567"),
                cell("String", "Jedlo"),
            ])),
    );
    let p = preview_xml(s(&file), &XmlSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.total_rows, 3);
    assert_eq!(p.records.len(), 0);
    let codes: Vec<&str> = p.errors.iter().map(|e| e.code).collect();
    assert_eq!(
        codes,
        vec!["xml_missing_category", "xml_amount_empty", "xml_bad_amount"]
    );
    assert!(
        p.errors[2].detail.contains("desatinných"),
        "detail sumy musí povedať dôvod: {:?}",
        p.errors[2].detail
    );
}
