//! **WI 234 (F19, D-140):** export knižných transakcií do **XML Spreadsheet
//! 2003** (SpreadsheetML) — čisté funkcie bez DB, **náhľad bez zápisu**.
//! Podklad: doc 1019 §6 („XML Spreadsheet 2003“). Clean-room D-104: formát je
//! **verejná Microsoft špecifikácia** (`urn:schemas-microsoft-com:office:
//! spreadsheet`) a kód MMEX sa pri tom **nesmie čítať** — nečítal sa.
//!
//! # Čo tento rez **je** a čo **nie**
//!
//! Je to **generátor textu, nie exportér**. Žiadne `fin_*`, žiadne čítanie z
//! DB, žiadna REST ruta, žiadny zápis na disk, žiadne migrácie (D-100).
//! Volajúci dodá `XmlExportTx` (hodnoty, nie ID) a dostane XML text + doklad,
//! koľko záznamov napísal, čo preskočil a ktoré záznamy sú chybné.
//!
//! # Kľúčová vlastnosť: round-trip cez náhľad WI 230
//!
//! Export je **reverzný pár** k náhľadu XML Spreadsheet (`finance_xml::
//! preview_xml`, WI 230) — rovnaký vzor ako export QIF (WI 229) voči náhľadu
//! QIF (WI 224). Nie je to writer, ktorý si vymyslí vlastný dialekt: každú
//! hodnotu, ktorú export tlačí do súboru, **znovu parsujeme tým istým kódom**,
//! ktorým ju bude čítať import.
//!
//! - dátum naformátujeme a prepárujeme [`parse_date`] z CSV rezu (rovnaké
//!   rozhodnutie ako `format_date` vo WI 225/229) — export nikdy nevytlačí
//!   dátum, ktorý by jeho vlastný parser odmietol (mesiac 13, 31. 2.),
//! - sumu zformátujeme a prepárujeme [`parse_amount_i64`] — export nikdy
//!   nevytlačí sumu, ktorú by parser nečítal (i64::MIN má magnitúdu mimo i64
//!   → chyba riadku `xml_export_amount_overflow`),
//! - hlavička používa **tú istú tokenovú tabuľku** ako CSV/QIF rez — píše
//!   tokeny, ktoré rozpoznáva zdieľané mapovanie
//!   [`map_columns`](crate::modules::finance_csv::map_columns)
//!   (WI 222), takže exportované stĺpce sa pri spätnej ceste zmapujú bez
//!   jediného varovania `ignored_column`,
//! - `ss:Name` hárku sa píše escapované a parser ho **neorezáva** — meno sa
//!   vracia presne, vrátane diakritiky a entít.
//!
//! # Rozhodnutia tohto rezu
//!
//! - **Deklarácia a namespace.** Súbor začína `<?xml version="1.0"?>` a
//!   `<?mso-application progid="Excel.Sheet"?>` (inštrukcia, podľa ktorej
//!   Excel súbor rozpozná ako hárok; parser WI 230 spracovacie inštrukcie
//!   preskakuje). `Workbook` deklaruje namespace **dvakrát** — ako
//!   predvolený (`xmlns=`) aj s prefixom `ss:` (`xmlns:ss=`), čo je kanonický
//!   tvar SpreadsheetML. Parser WI 230 má z neprítomnosti namespace len
//!   varovanie (`xml_namespace_missing`); export ho **píše vždy**, takže
//!   round-trip je bez tohto varovania a súbor je pre Excel platný.
//! - **Jeden hárok, jedna tabuľka.** `Worksheet` s `ss:Name` z nastavenia
//!   (default `Sheet1`) a v ňom jedna `Table`. Presne to parser WI 230
//!   spracováva; druhý hárok by varoval (`xml_extra_worksheets_ignored`) a
//!   jeho obsah by zahodil — export preto nič ďalšie nepíše.
//! - **Hlavička = prvý `Row`, tokeny zdieľané s CSV/QIF rezom.** Stĺpce sú
//!   `Dátum, Príjemca, Suma, Kategória, Poznámky, Číslo` (po
//!   `english_headers` `Date, Payee, Amount, Category, Notes, Number`) v
//!   poradí polí doc 1019 §6. Všetkých šesť tokenov pozná zdieľaná tabuľka
//!   mapovania (WI 222), takže spätné čítanie nepovie `ignored_column`.
//!   **Reťazce `Typ` a `Podkategória` z CSV exportu (WI 225) tu nepoužívame**
//!   a nie je to rozpor: XML model má sumu **so znamienkom** v jednom stĺpci
//!   a kategóriu ako **jednu cestu** po `:` — `Typ` (smer slovom) a
//!   `Podkategória` (druhý stĺpec) sú dôsledok CSV rozvrtnutia, ktorý parser
//!   WI 230 nepozná a pri spätnej ceste by z nich boli dve varovania a žiadny
//!   úžitok.
//! - **Peniaze:** i64 minor units, **nikdy f64** (D-35/D-68). Text skladá
//!   [`format_amount_i64`] z WI 225 (**použité, nie prepísané**) — bez
//!   grupovania, podľa mierky z nastavenia (0..=4, D-135, nikdy natvrdo 2).
//!   **Desatinný znak je v súbore vždy bodka**, a to aj vtedy, ak má kniha
//!   alebo používateľ `,`: bunka `ss:Type="Number"` je v XML Spreadsheet 2003
//!   locale-nezávislá a parser WI 230 ju parsí s `decimal_sep = '.'` **vždy**
//!   (rozhodnutie WI 230, zapísané v jeho dokumentácii). Export preto volá
//!   `format_amount_i64(value, '.', scale)` — lokálne, s bodkou, nie s
//!   `decimal_sep` nastavenia. Karta WI 234 to vyžaduje a round-trip to
//!   doslovne testuje: aj náhľad s `decimal_sep = ','` musí súbor prečítať.
//! - **Dátum je bunka `String`, nie `DateTime`.** Píše sa podľa
//!   `date_format` z nastavenia (`Ymd`/`Dmy`/`Mdy`), teda tou istou maskou,
//!   ktorou parser WI 230 číta textové dátumy. `DateTime` by síce parser
//!   prijal (ISO tvar, hodiny ignoruje), ale maska nastavenia by sa naň
//!   nevzťahovala a round-trip by nerešpektoval používateľovo nastavenie.
//! - **Prázdne voliteľné pole = `<Cell/>`.** Bunka bez `Data` je v
//!   SpreadsheetML prázdna hodnota a parser WI 230 ju tak číta (nie je to
//!   chyba). `ss:Index` sa nepoužíva — bunky idú po sebe, takže pozícia
//!   stĺpca je daná poradím a writer nemôže offsétovať mapovanie.
//! - **Escapovanie:** `&`→`&amp;`, `<`→`&lt;`, `>`→`&gt;`, `"`→`&quot;`,
//!   `'`→`&apos;` v hodnotách buniek **aj** v `ss:Name`. Parser WI 230
//!   rozbaľuje presne týchto päť mienovaných entít plus číselné referencie,
//!   takže výstup je jeho rodný formát. Úvodzovky sa v texte escapujú tiež
//!   (v atribúte sú povinné, v texte len povolené) — jedna funkcia pre obe
//!   miesta je menej miest, kde sa dá zabudnúť.
//! - **Novely a vozvratky sa escapujú číselne:** `\n`→`&#10;`,
//!   `\r`→`&#13;`, tab→`&#9;`. Dôvod nie je dekorácia: XML 1.0 §2.11
//!   normalizuje `CR LF` aj samostatné `CR` na `LF`, takže **literálna**
//!   vozvratka v súbore sa pri čítaní skutočným XML parserom zmení a hodnota
//!   sa nevráti. Číselná referencia normalizácii nepodlieha (presne preto ju
//!   Excel do buniek píše) a parser WI 230 ju rozbalí. Na rozdiel od QIF
//!   (WI 229) tu teda novela **nie je chyba riadku** — QIF nemá escaping
//!   vôbec, XML má. Overené na parseri WI 230: viacriadkový `Data` parsí a
//!   hodnotu vráti s novelou; test to fixuje. Vedľajší účinok je žiaduci:
//!   každý záznam je v súbore na jednej riadke, takže diff dvoch exportov je
//!   čitateľný.
//! - **Vodiace / koncové biele znaky** v hodnote sú varovanie
//!   `xml_export_value_whitespace`: parser WI 230 text bunky orezáva
//!   (`push_text` aj `cell_text`), takže napr. medzera na konci round-trip
//!   neprežije. Export ju **nezmení** (nie je to jeho pravomoc), len povie,
//!   že sa nevráti. Novely, vozvratky a tabuly escapujeme, takže tie
//!   varovanie nespôsobujú.
//! - **Chýbajúca kategória je varovanie, nie chyba**
//!   (`xml_export_category_missing`). Kniha kategóriu naozaj nemá a export
//!   nič nevymýšľa; bunku necháme prázdnu. Doklad však povie, čo sa stane pri
//!   spätnej ceste: parser WI 230 má kategóriu povinnú (doc 1019 §6) a riadok
//!   odpovie `xml_missing_category`. Test dokazuje obe strany.
//! - **Nulová suma je platná hodnota, nie chyba** (D-135): píšeme ju podľa
//!   mierky (`0.00` pri mierke 2, `0` pri mierke 0) a pridáme varovanie
//!   `xml_export_zero_amount`. Na rozdiel od CSV exportu (WI 225) tu nie je
//!   žiadny stĺpec `Typ`, ktorý by klamal — smer je v znamienku bunky.
//! - **Determinizmus:** záznamy sú zoradené podľa `(rok, mesiac, deň,
//!   source_id)`; varovania idú v poradí zápisu. Dva exporty tej istej knihy
//!   sú bajtovo zhodné aj keď vstup nedorazí zoradený.
//! - **Obdobie od–do** (MMEX 1.9.3): `export_xml_period` filtruje
//!   **inclusive** na oboch koncoch cez [`PeriodBound`] z WI 225. Záznam mimo
//!   okna nie je chyba, je to `skipped`; `from > to` je menovitá
//!   `xml_export_bad_period`. Dátum sa validuje **pred** filtrom (rovnaké
//!   poradie ako WI 225/229), aby poškodený záznam nezmizol ticho len preto,
//!   že sa zoradil mimo okna.
//! - **Prázdny vstup nie je chyba a je round-tripovateľný.** Export bez
//!   záznamov napíše `Workbook` s hlavičkou a **nulou dátovým riadkom**,
//!   `records_written = 0`. Náhľad WI 230 z takéhoto súboru vráti `Ok` s
//!   `total_rows = 0` a bez chyby — `XmlError::Empty` dostane len `Table`
//!   **bez jediného `Row`**, a hlavičku export píše vždy. Prázdny export je
//!   doklad o prázdnej knihe, nie súbor, ktorý import odmietne.
//! - **Názov hárku** je povinný a nesmie obsahovať novelu: prázdny alebo
//!   viacriadkový názov je menovitá `xml_export_bad_sheet_name`. Diakritika,
//!   medzery ani `<`/`&` nie sú problém — atribút escapujeme a parser
//!   `ss:Name` neorezáva.
//!
//! Chyby sú menovité (D-64): štrukturálne (nastavenia, obdobie) ukončujú
//! export, per-záznamové (`xml_export_bad_date`,
//! `xml_export_amount_overflow`) sa zbierajú do `errors` a záznam sa
//! nezapíše — jeden zlý záznam nesmie znehodnotiť celý export.

use crate::modules::finance_amount::format_amount_i64;
use crate::modules::finance_csv::{parse_amount_i64, parse_date, DateFormat, MAX_CURRENCY_SCALE};
use crate::modules::finance_csv_export::PeriodBound;

/// Desatinný znak bunky `ss:Type="Number"` — formát ho píše **vždy** ako
/// bodku, bez ohľadu na regionálne nastavenie (rozhodnutie WI 230 na strane
/// parsera; export ho rešpektuje a **nepoužíva** `decimal_sep` knihy).
const XML_NUMBER_DECIMAL_SEP: char = '.';

/// Počet stĺpcov exportu (hlavička aj každý dátový riadok majú presne toľko
/// buniek — bez `ss:Index` je pozícia daná poradím).
const COLUMN_COUNT: usize = 6;

/// Jeden exportovaný záznam = jeden `Row` tabuľky.
///
/// `Default` je **staviteľ** pre volajúceho a testy
/// (`XmlExportTx { source_id: 7, ..Default::default() }`) — nie východzie,
/// ktoré by export použil pri chýbajúcich údajoch: hodnoty prichádzajú zo
/// záznamu knihy a export nič nedopĺňa.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XmlExportTx {
    /// Stopa pôvodu v knihe (v XML sa neobjavuje); slúži na deterministické
    /// zoradenie a na to, aby chyba riadku vedela, o ktorý záznam išlo.
    pub source_id: i64,
    pub year: i64,
    pub month: u32,
    pub day: u32,
    /// Minor units **so znamienkom** (kladná = príjem, záporná = výdaj).
    /// XML má jeden sumačný stĺpec, smer putuje v znamienku — nie do
    /// stĺpca `Typ` ako v CSV exporte (WI 225).
    pub amount_i64: i64,
    pub payee: String,
    /// Cesta kategórie po `:` (`Parent:Child`); prázdny reťazec = záznam bez
    /// kategórie → varovanie `xml_export_category_missing`.
    pub category_path: String,
    /// Poznámka (stĺpec `Poznámky` / `Notes`).
    pub memo: String,
    /// Šek / číslo transakcie (stĺpec `Číslo` / `Number`).
    pub number: String,
}

impl Default for XmlExportTx {
    fn default() -> Self {
        Self {
            source_id: 0,
            year: 1970,
            month: 1,
            day: 1,
            amount_i64: 0,
            payee: String::new(),
            category_path: String::new(),
            memo: String::new(),
            number: String::new(),
        }
    }
}

/// Nastavenia exportu. Default je **koreň round-tripu** — `Ymd`, mierka 2,
/// slovenské hlavičky, `Sheet1` — aby defaultný export round-tripoval s
/// defaultným `XmlSettings` náhľadu WI 230.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XmlExportSettings {
    /// Formát dátumu (zdieľaná uzavretá trojica s importom); píše sa do
    /// textovej bunky a parser WI 230 číta textové dátumy tou istou maskou.
    pub date_format: DateFormat,
    /// Počet desatinných miest **meny účtu** (D-135: rozsah 0..=4, default 2,
    /// mimo neho menovitá `xml_export_bad_scale`) — nikdy natvrdo 2.
    pub currency_scale: usize,
    /// Anglické názvy stĺpcov namiesto slovenských (tokeny tabuľky WI 222).
    pub english_headers: bool,
    /// `ss:Name` hárku; nesmie byť prázdny ani viacriadkový.
    pub sheet_name: String,
}

impl Default for XmlExportSettings {
    fn default() -> Self {
        Self {
            date_format: DateFormat::Ymd,
            currency_scale: 2,
            english_headers: false,
            sheet_name: "Sheet1".to_string(),
        }
    }
}

impl XmlExportSettings {
    /// Validácia nastavení. Množina chýb je **uzavretá** podľa karty WI 234:
    /// mierka meny (D-135, rovnaký strop [`MAX_CURRENCY_SCALE`] ako import aj
    /// CSV/QIF export) a názov hárku. Názov hárku **nie je** ľubovoľný
    /// reťazec: prázdny `ss:Name` je hárok bez mena (parser vráti `None`) a
    /// novela v atribúte je to, čomu sa vyhýbame explicitne — XML normalizuje
    /// konce riadkov, takže by sa meno nevrátilo.
    pub fn validate(&self) -> Result<(), XmlExportError> {
        if self.currency_scale > MAX_CURRENCY_SCALE {
            return Err(XmlExportError::BadScale {
                value: self.currency_scale,
            });
        }
        if self.sheet_name.is_empty() || self.sheet_name.contains(['\n', '\r']) {
            return Err(XmlExportError::BadSheetName);
        }
        Ok(())
    }
}

/// Menovité štrukturálne chyby exportu (D-64) — nastavenia, nie záznamy.
/// Názvy variantov **sú** súčasťou chybového kódu (`xml_export_bad_*`):
/// testy aj volajúci porovnávajú kód, preto sa varianty nepremenovávať.
#[derive(Debug, PartialEq, Eq)]
pub enum XmlExportError {
    /// Mierka meny mimo rozsahu 0..=4 (D-135).
    BadScale { value: usize },
    /// Prázdny alebo viacriadkový názov hárku.
    BadSheetName,
    /// `from > to` — prázdne okno je preklep, nie úmysel.
    BadPeriod,
}

impl std::fmt::Display for XmlExportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadScale { value } => write!(
                f,
                "xml_export_bad_scale: mierka meny {value} je mimo rozsahu 0..=4 (D-135: mierka meny účtu, nie konštanta)"
            ),
            Self::BadSheetName => write!(
                f,
                "xml_export_bad_sheet_name: názov hárku je prázdny alebo obsahuje novelu — \
                 `ss:Name` musí byť jeden riadok a XML normalizuje konce riadkov"
            ),
            Self::BadPeriod => write!(
                f,
                "xml_export_bad_period: spodná hranica obdobia je po hornej — obdobie od–do je prázdne"
            ),
        }
    }
}

impl std::error::Error for XmlExportError {}

/// Chyba jedného záznamu (stopa pôvodu + menovitý kód). Záznam sa nezapíše,
/// export pokračuje ďalej — jeden zlý záznam nesmie znehodnotiť celý export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XmlExportRowError {
    pub source_id: i64,
    pub code: &'static str,
    pub detail: String,
}

/// Výsledok exportu: XML text a doklad, bez zápisu nikam.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XmlExportReport {
    pub xml: String,
    pub records_written: usize,
    /// Záznamy mimo obdobia — nie chyby.
    pub skipped: usize,
    pub errors: Vec<XmlExportRowError>,
    pub warnings: Vec<String>,
}

/// Formátuj dátum podľa masky a **over ho spätne zdieľaným parserom**
/// ([`parse_date`] z WI 222). `None` = záznam má dátum, ktorý maska nevie
/// vypísať platne (mesiac 13, 31. 2., záporný rok). Export a import majú
/// o platnosti dátumu jedno rozhodnutie, nie dve — rovnaký postup ako
/// `format_date` vo WI 225/229 (ten je súkromný, preto tu je ekvivalent, nie
/// import).
fn format_date(year: i64, month: u32, day: u32, fmt: DateFormat) -> Option<String> {
    let text = match fmt {
        DateFormat::Ymd => format!("{year:04}-{month:02}-{day:02}"),
        DateFormat::Dmy => format!("{day:02}.{month:02}.{year:04}"),
        DateFormat::Mdy => format!("{month:02}/{day:02}/{year:04}"),
    };
    parse_date(&text, fmt).ok().map(|_| text)
}

/// Formátuj sumu a **over ju spätne parserom WI 222** ([`parse_amount_i64`]).
/// Text produkuje [`format_amount_i64`] z WI 225 — bez grupovania, podľa
/// mierky nastavenia — ale **vždy s bodkou**, lebo bunka `ss:Type="Number"`
/// je locale-nezávislá a parser WI 230 ju parsí s `decimal_sep = '.'` vždy
/// (viď hlavička modulu). `Err(detail)` vráti vtedy, ak by sa text už nedal
/// prečítať (jediný praktický prípad je `i64::MIN`, ktorého magnitúda je mimo
/// i64): export tak nikdy nevytlačí sumu, ktorú by vlastný parser odmietol.
fn amount_text(value: i64, scale: usize) -> Result<String, String> {
    let text = format_amount_i64(value, XML_NUMBER_DECIMAL_SEP, scale);
    match parse_amount_i64(&text, XML_NUMBER_DECIMAL_SEP, scale) {
        Ok(_) => Ok(text),
        Err(error) => Err(error.to_string()),
    }
}

/// Názvy stĺpcov. Poradie je fixné a zodpovedá poradiu polí doc 1019 §6;
/// všetkých šesť tokenov pozná zdieľaná tabuľka mapovania (WI 222), preto
/// spätné čítanie nepovie `ignored_column`. Test `header_tokens_map_cleanly`
/// to dokazuje priamo na zdieľanom mapovaní
/// [`map_columns`](crate::modules::finance_csv::map_columns)
/// — writer a
/// parser sa nemôžu rozísť v dvoch kópiách tabuľky.
fn header_cells(english: bool) -> [&'static str; COLUMN_COUNT] {
    if english {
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
}

/// Escapovanie XML znakov. Päť mienovaných entít je to, čo rozbaľuje parser
/// WI 230 (a čo vyžaduje XML); biele znaky, ktoré majú v hodnote význam, idú
/// číselne, lebo XML 1.0 §2.11 normalizuje literálne `CR`/`CRLF` na `LF` a
/// hodnota by sa nevrátila (rozhodnutie v hlavičke modulu).
fn escape_xml(out: &mut String, value: &str) {
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\n' => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            '\t' => out.push_str("&#9;"),
            other => out.push(other),
        }
    }
}

/// Jedna bunka výstupu. `Empty` je `<Cell/>` — bunka bez `Data`, ktorú
/// parser WI 230 číta ako prázdnu hodnotu (nie ako chybu).
#[derive(Debug, Clone, PartialEq, Eq)]
enum OutCell {
    Text(String),
    Number(String),
    Empty,
}

impl OutCell {
    fn write(&self, out: &mut String) {
        match self {
            Self::Text(value) => {
                out.push_str("<Cell><Data ss:Type=\"String\">");
                escape_xml(out, value);
                out.push_str("</Data></Cell>");
            }
            Self::Number(value) => {
                out.push_str("<Cell><Data ss:Type=\"Number\">");
                out.push_str(value);
                out.push_str("</Data></Cell>");
            }
            Self::Empty => out.push_str("<Cell/>"),
        }
    }
}

/// Pripravený záznam: bunky v poradí stĺpcov a varovania, ktoré sa zverejnia
/// v poradí zápisu — kvôli determinizmu.
struct PreparedRecord {
    /// Chronologický kľúč `(rok, mesiac, deň)`; usporiadanie trojice je
    /// súčasne dátum, preto zoradenie nepotrebuje prevod na deň v roku.
    key: PeriodBound,
    source_id: i64,
    cells: [OutCell; COLUMN_COUNT],
    warnings: Vec<String>,
}

/// Pripravenie jedného záznamu: suma → kategória → biele znaky → nulová suma
/// → bunky.
///
/// Poradie kontrol je **súčasťou determinizmu**: suma skôr ako varovania,
/// lebo suma, ktorú nemožno prečítať, je chyba a záznam sa nevypíše vôbec.
/// Varovania v rámci záznamu idú v tomto poradí.
fn prepare_record(
    tx: &XmlExportTx,
    date_text: String,
    settings: &XmlExportSettings,
) -> Result<PreparedRecord, XmlExportRowError> {
    let row_error = |code: &'static str, detail: String| XmlExportRowError {
        source_id: tx.source_id,
        code,
        detail,
    };

    // (1) suma: formát a spätne prečítanie tým istým parserom. Text je
    //     vždy s bodkou — `Number` je v tomto formáte locale-nezávislý.
    let amount = amount_text(tx.amount_i64, settings.currency_scale).map_err(|detail| {
        row_error(
            "xml_export_amount_overflow",
            format!(
                "suma {} minor units sa síce zformátuje, ale text už nedokáže prečítať parser WI 230: {detail}",
                tx.amount_i64
            ),
        )
    })?;

    let mut warnings: Vec<String> = Vec::new();

    // (2) kategória, ktorú import neprijme: kniha ju naozaj nemá a export
    //     ju nevymýšľa, len povie, čo s ňou urobí spätné čítanie.
    if tx.category_path.is_empty() {
        warnings.push(format!(
            "xml_export_category_missing: záznam source_id={} nemá kategóriu — bunku nechávame prázdnu, ale parser WI 230 má kategóriu povinnú (doc 1019 §6) a riadok odpovie `xml_missing_category`",
            tx.source_id
        ));
    }

    // (3) biele znaky, ktoré parser orezáva (hodnoty **nezmeníme** — len
    //     povieme, že spätné čítanie ich nevráti). Novely, vozvratky a tabuly
    //     escapujeme číselne, tie sa vracajú; medzery a zvyšok bieleho nie.
    let mut trimmed_fields: Vec<&str> = Vec::new();
    for (name, value) in [
        ("payee", tx.payee.as_str()),
        ("category_path", tx.category_path.as_str()),
        ("memo", tx.memo.as_str()),
        ("number", tx.number.as_str()),
    ] {
        if !value.is_empty() && value != value.trim() {
            trimmed_fields.push(name);
        }
    }
    if !trimmed_fields.is_empty() {
        warnings.push(format!(
            "xml_export_value_whitespace: polia {} záznamu source_id={} majú vodivé alebo koncové biele znaky — parser WI 230 text bunky orezáva, takže sa round-trip nevrátia",
            trimmed_fields.join(", "),
            tx.source_id
        ));
    }

    // (4) nulová suma je platná hodnota (D-135), len ju ukážeme v doklade.
    if tx.amount_i64 == 0 {
        warnings.push(format!(
            "xml_export_zero_amount: záznam source_id={} má nulovú sumu — zapisujeme ju ako platnú hodnotu `{amount}`",
            tx.source_id
        ));
    }

    // (5) bunky v poradí stĺpcov. Prázdne voliteľné pole = `<Cell/>`;
    //     dátum a suma sa píšu vždy (bez nich by riadok nebol záznam).
    let cell = |value: &str| {
        if value.is_empty() {
            OutCell::Empty
        } else {
            OutCell::Text(value.to_string())
        }
    };
    let cells: [OutCell; COLUMN_COUNT] = [
        OutCell::Text(date_text),
        cell(&tx.payee),
        OutCell::Number(amount),
        cell(&tx.category_path),
        cell(&tx.memo),
        cell(&tx.number),
    ];

    Ok(PreparedRecord {
        key: (tx.year, tx.month, tx.day),
        source_id: tx.source_id,
        cells,
        warnings,
    })
}

/// Spoločné telo `export_xml` aj `export_xml_period`. `period` je
/// `Some((from, to))` s hranicami **inclusive**; `None` bez filtra.
fn export_xml_inner(
    txs: &[XmlExportTx],
    period: Option<(PeriodBound, PeriodBound)>,
    settings: &XmlExportSettings,
) -> Result<XmlExportReport, XmlExportError> {
    settings.validate()?;
    if let Some((from, to)) = period {
        if from > to {
            return Err(XmlExportError::BadPeriod);
        }
    }

    // (1) výber a validácia záznamov: dátum → obdobie → zvyšok. Poradie
    //     stráže je rozhodnutie (viď hlavička modulu): neplatný dátum je
    //     chyba aj vtedy, ak by záznam spadol mimo okno.
    let mut errors: Vec<XmlExportRowError> = Vec::new();
    let mut skipped = 0usize;
    let mut prepared: Vec<PreparedRecord> = Vec::new();

    for tx in txs {
        let key = (tx.year, tx.month, tx.day);
        let Some(date_text) = format_date(tx.year, tx.month, tx.day, settings.date_format) else {
            errors.push(XmlExportRowError {
                source_id: tx.source_id,
                code: "xml_export_bad_date",
                detail: format!(
                    "záznam má dátum rok {} mesiac {} deň {} — nie je platný dátum masky {:?}",
                    tx.year, tx.month, tx.day, settings.date_format
                ),
            });
            continue;
        };
        if period.is_some_and(|(from, to)| key < from || key > to) {
            skipped += 1;
            continue;
        }
        match prepare_record(tx, date_text, settings) {
            Ok(record) => prepared.push(record),
            Err(error) => errors.push(error),
        }
    }

    // (2) determinizmus: (rok, mesiac, deň, source_id). Záznamy so
    //     zhodným kľúčom ostávajú v poradí vstupu (sort je stabilný).
    prepared.sort_by(|a, b| {
        a.key
            .cmp(&b.key)
            .then_with(|| a.source_id.cmp(&b.source_id))
    });

    // (3) dokument: deklarácia → Workbook (namespace) → jeden Worksheet →
    //     jedna Table → hlavička → dátové riadky. Prázdny vstup = hlavička a
    //     žiadny dátový riadok (rozhodnutie v hlavičke modulu: prázdny
    //     export je doklad, nie chyba, a náhľad WI 230 z neho vráti 0 riadkov).
    let mut warnings: Vec<String> = Vec::new();
    let mut xml = String::new();
    xml.push_str("<?xml version=\"1.0\"?>\n");
    xml.push_str("<?mso-application progid=\"Excel.Sheet\"?>\n");
    xml.push_str("<Workbook xmlns=\"urn:schemas-microsoft-com:office:spreadsheet\"\n");
    xml.push_str(" xmlns:ss=\"urn:schemas-microsoft-com:office:spreadsheet\">\n");
    xml.push_str("<Worksheet ss:Name=\"");
    escape_xml(&mut xml, &settings.sheet_name);
    xml.push_str("\">\n<Table>\n");

    // Hlavička: prvý `Row`, textové bunky — mapovateľné tokenmi WI 222.
    xml.push_str("<Row>");
    for title in header_cells(settings.english_headers) {
        OutCell::Text(title.to_string()).write(&mut xml);
    }
    xml.push_str("</Row>\n");

    for record in &prepared {
        xml.push_str("<Row>");
        for out_cell in &record.cells {
            out_cell.write(&mut xml);
        }
        xml.push_str("</Row>\n");
        warnings.extend(record.warnings.iter().cloned());
    }

    xml.push_str("</Table>\n</Worksheet>\n</Workbook>\n");

    Ok(XmlExportReport {
        xml,
        records_written: prepared.len(),
        skipped,
        errors,
        warnings,
    })
}

/// Export záznamov do XML Spreadsheet 2003 (doc 1019 §6). **Bez zápisu** —
/// text vrátime volajúcemu. Prázdny vstup nie je chyba: výstupom je `Workbook`
/// s hlavičkou a `records_written = 0`, lebo prázdna kniha má platný prázdny
/// export a náhľad WI 230 z neho vráti `total_rows = 0`.
///
/// Výstup je deterministický: zoradený podľa `(rok, mesiac, deň, source_id)`.
pub fn export_xml(
    txs: &[XmlExportTx],
    settings: &XmlExportSettings,
) -> Result<XmlExportReport, XmlExportError> {
    export_xml_inner(txs, None, settings)
}

/// To isté ako [`export_xml`], len s **obdobím od–do** (MMEX 1.9.3).
/// Hranice sú `(rok, mesiac, deň)` z [`PeriodBound`] a obe sú
/// **inclusive**. Záznam mimo okna nie je chyba — je započítaný do
/// `skipped`. `from > to` je menovitá `xml_export_bad_period`. Dátum
/// záznamu sa validuje pred filtrom, takže poškodený záznam neskončí
/// ticho v `skipped`.
pub fn export_xml_period(
    txs: &[XmlExportTx],
    from: PeriodBound,
    to: PeriodBound,
    settings: &XmlExportSettings,
) -> Result<XmlExportReport, XmlExportError> {
    export_xml_inner(txs, Some((from, to)), settings)
}
