//! **WI 225 (F19, D-136):** export knižných transakcií do **CSV textu**
//! (MMEX štýl) — čisté funkcie bez DB, náhľad bez zápisu. Podklad: doc 1019
//! §6 „CSV export (MMEX štýl)“: stĺpce `Dátum`, `Príjemca` (pri prevode názov
//! druhého účtu), `Typ` (`Withdrawal`/`Deposit`), `Suma` **kladná**,
//! `Kategória`, `Podkategória`, `Poznámky` a voliteľne `Tagy` a vlastné polia;
//! filter obdobia od–do (MMEX 1.9.3). `Číslo`/`Number` do tohto zoznamu
//! nepatrí — pridáva ho až WI 240 (N-3), lebo import ho poznal a export ho
//! písať nemal.
//!
//! # Čo tento rez **je** a čo **nie**
//!
//! Je to **generátor textu, nie exportér**. Žiadne `fin_*`, žiadne čítanie z
//! DB, žiadna REST ruta, žiadny zápis na disk, žiadne migrácie (D-100).
//! Volajúci dodá `ExportTx` (hodnoty, nie ID), tento modul poskladá CSV text a
//! povie, koľko riadkov napísal, čo preskočil a ktoré záznamy sú chybné.
//! Export je **reverzný pár** k náhľadu CSV (WI 222) a náhľadu QIF (WI 224):
//! zdieľa s nimi formát dátumu, mierku meny aj parser sumy, takže výstup
//! vieme overiť tým istým parserom, ktorým ho bude čítať import.
//!
//! # Rozhodnutia tohto rezu
//!
//! - **Suma je kladná + stĺpec `Typ`.** MMEX rozlišuje smer slovom, nie
//!   znamienkom: `Withdrawal` pre zápornú sumu, `Deposit` pre kladnú. Hodnota
//!   `Typ` je strojový token a **neprekladá sa** (slovenská hlavička `Typ`,
//!   anglická `Type`, hodnoty vždy `Withdrawal`/`Deposit`) — inak by export
//!   nebol čitateľný importu v druhom jazyku.
//! - **Nulová suma je platná hodnota, nie chyba** (D-135). Exportujeme ju ako
//!   `Deposit` s sumou 0 a pridáme varovanie `export_zero_amount`: nula nie je
//!   výdaj, ale ani skutočný príjem, a človek ju má v hlavičke varovaní
//!   vidieť. `Withdrawal` by bol klam (žiadne peniaze neodtekli), chyba by
//!   zasa zamietla záznam, ktorý kniha naozaj obsahuje.
//! - **Mierka meny je parameter** (`currency_scale`, 0..=4, D-135) — nikdy
//!   natvrdo 2; text sumy sa skladá z minor units podľa mierky **meny účtu**.
//! - **Bez grupovania tisícov.** MMEX export grupy nepoužíva a náš import
//!   (WI 222) akceptuje grupy len po trojiciach číslic — negrupovaný výstup
//!   je teda vždy znova čitateľný, grupovaný nemusí byť.
//! - **Dátum** sa píše podľa `date_format` (zdieľaný [`DateFormat`] z CSV
//!   rezu: `YYYY-MM-DD` / `DD.MM.YYYY` / `MM/DD/YYYY`). Platnosť záznamu
//!   overíme **tou istou cestou ako pri importe**: dátum naformátujeme a
//!   prepárujeme `parse_date` z WI 222. Export tak nikdy nevytlačí dátum,
//!   ktorý by jeho vlastný parser odmietol (mesiac 13, 31. 2., záporný rok).
//! - **Kategória `Parent:Child:Grand`** → `Kategória` = `Parent`,
//!   `Podkategória` = zvyšok `Child:Grand`. Bez `:` je `Podkategória` prázdna.
//!   Cesta sa pri exporte **neorezáva** a prázdne segmenty neodstraňujú:
//!   export píše to, čo drží kniha, úpravy robí import.
//! - **Prevod** (`transfer_to`): do `Príjemca` ide názov druhého účtu a
//!   **prepíše** `payee` (MMEX drží príjemcu prevodu práve v tomto stĺpci).
//!   `Typ` a `Suma` sa riadia znamienkom záznamu, teda podľa toho, či táto
//!   strana knihy peniaze vydala, alebo prijala.
//! - **Split** je v tomto modeli **niekoľko `ExportTx` s tým istým
//!   `source_id`** (rozdelené čiary jednej transakcie). Export z nich urobí
//!   samostatné riadky so zhodným dátumom a príjemcom, každý so svojou
//!   kategóriou a sumou. `source_id` nie je stĺpec CSV — je to stopa pôvodu v
//!   knihe a v exporte **nie je unikátny kľúč**; identické riadky sú platné.
//! - **Obdobie od–do** (MMEX 1.9.3): `period_from`/`period_to` filtrujú
//!   **inclusive** na oboch koncoch. Záznam mimo obdobia nie je chyba — je to
//!   `skipped`. Záznam s **neplatným dátumom** je chyba (`export_bad_date`) a
//!   počíta sa do `errors`, nie do `skipped`: dátum sa validuje pred filterom,
//!   inak by poškodený záznam zmizol ticho len preto, že sa zoradil mimo
//!   okna.
//! - **Determinizmus:** výstup je zoradený podľa `(rok, mesiac, deň,
//!   source_id)`. Dva záznamy s tým istým dátumom majú vždy rovnaké poradie,
//!   aj keď vstup nedorazí zoradený — bez toho by diff dvoch exportov tej
//!   istej knihy bol šum.
//! - **Oddeľovače:** uzavretá množina `,` `;` `|` tab (tá istá ako import,
//!   [`CSV_DELIMITERS`]); iná je menovitá `export_bad_delimiter`. Desatinný
//!   znak sa **validuje len nepriamo** — karta uzatvára množinu chýb
//!   `validate()` na tri kódy a hodnota mimo `,`/`.` sa ukáže hneď, keď
//!   výstup znova parsujeme (WI 222 odpovie `csv_amount_grouping`), teda nie
//!   ticho.
//! - **RFC 4180:** bunka s oddeľovačom, novelou (`\n`/`\r`) alebo
//!   úvodzovkou sa uzatvára do `"..."` a vnútorná `"` sa zdvojnásobí.
//!   Riadky končia `LF` (nie CRLF): náš parser aj MMEX oba prijímajú, `LF`
//!   je diff-čitateľný a text je o bajt kratší na každý riadok.
//! - **Hlavičky:** slovenské názvy z doc 1019 §6; `english_headers` prepína
//!   na `Date,Payee,Type,Amount,Category,Subcategory,Notes,Number(,Tags,UDF:<id>)`.
//!   Pole `english_headers` pridávame, lebo ho §6 vyžaduje, hoci ho zoznam
//!   API na karte nevymenoval.
//! - **Vlastné polia:** hlavička stĺpca je strojový token `UDF:<id>` v
//!   oboch jazykoch — MMEX ho neprekladá a WI 222 ho spoznáva práve podľa
//!   prefixu `udf:` (preklad by stĺpec znehodnotil na neznámy). Stĺpce sú za
//!   sebou, zoradené podľa `id`, a záznam bez hodnoty má prázdnu bunku.
//! - **Tagy:** `Vec<String>` spájame do jednej bunky oddeľovačom `,`
//!   (doc 1019 §6 ho nešpecifikuje). Ak je oddeľovač CSV tiež `,`, bunka sa
//!   uzavrie do úvodzoviek, takže sa nič nestratí.
//!
//! # Reverzný pár s importom (WI 240, D-140)
//!
//! Round-trip test WI 238 ukázal tri miesta, kde export a import (WI 219/222)
//! netvoria reverzný pár. Import sa mení v
//! [`finance_csv`](crate::modules::finance_csv), export tu:
//!
//! - **`Typ` sa importuje** (N-1). Import teraz pozná `Typ`/`Type` →
//!   [`Field::Direction`](crate::modules::finance_csv::Field::Direction) a
//!   hodnoty [`TYPE_WITHDRAWAL`]/[`TYPE_DEPOSIT`] (plus slovenské
//!   `Výber`/`Vklad`). Formát exportu sa **nemení**: `Suma` zostáva kladná a
//!   smer píše slovom (D-136) — je to presne ten pár, ktorý import obráti na
//!   znamienko, preto export nijaké znamienko nemína.
//! - **`Podkategória` sa importuje** (N-2): `Podkategória`/`Subcategory` →
//!   [`Field::Subcategory`](crate::modules::finance_csv::Field::Subcategory);
//!   import zlepí `Kategória` + `Podkategória` späť na jednu cestu po `:`.
//! - **`Číslo`/`Number` export píše** (N-3): stĺpec pribudol na koniec
//!   **základného bloka** (po `Poznámky`/`Notes`), teda pred voliteľné
//!   `Tagy`/`Tags` a `UDF:<id>`. Základný blok drží poradie stĺpcov z
//!   doc 1019 §6 a invariant „UDF stĺpce sú vždy posledné“ platí ďalej.
//!   Prázdna bunka je platná hodnota: `ExportTx::number` je prázdny reťazec,
//!   keď ho kniha nemá. Import `Číslo` poznal už skôr
//!   ([`Field::Number`](crate::modules::finance_csv::Field::Number)), len
//!   nikdy nič nedostal.
//! - **Export varuje o bielych znakoch** (N-4): `csv_export_value_whitespace`
//!   — rovnaké menuj ako QIF (WI 229), XML Spreadsheet (WI 234) a OFX
//!   (WI 236). Parser WI 222 každú bunku orezáva, takže vodivá alebo koncová
//!   medzera round-tripom zmizí. Export hodnotu **nezmení**, len povie, že sa
//!   nevráti.
//!
//! Chyby sú menovité (D-64): štrukturálne (nastavenia) ukončujú export,
//! per-záznamové (`export_bad_date`, `export_amount_overflow`) sa zbierajú do
//! `errors` a záznam sa nezapíše.

use crate::modules::finance_amount::format_amount_i64;
use crate::modules::finance_csv::{parse_date, DateFormat, CSV_DELIMITERS, MAX_CURRENCY_SCALE};

/// Hranica obdobia exportu `(rok, mesiac, deň)` (MMEX 1.9.3 „od–do“).
/// Uspořádanie trojice je **súčasne chronologické**, preto porovnanie
/// `from > to` aj porovnanie s dátumom záznamu stoja za to bez prevodu
/// na deň v roku.
pub type PeriodBound = (i64, u32, u32);

/// Hodnota stĺpca `Typ` pre zápornú sumu (neprekladaný token, D-136).
pub const TYPE_WITHDRAWAL: &str = "Withdrawal";

/// Hodnota stĺpca `Typ` pre kladnú sumu a pre nulovú sumu (rozhodnutie
/// vyššie: nulová suma je platná, exportujeme ju ako `Deposit` s varovaním).
pub const TYPE_DEPOSIT: &str = "Deposit";

/// Oddeľovač hodnôt v stĺpci `Tagy` (rozhodnutie WI 225 — doc 1019 §6 ho
/// nedefinuje). Pri shode s oddeľovačom CSV sa bunka uzavrie do úvodzoviek.
pub const TAG_SEPARATOR: &str = ",";

/// Jeden exportovaný záznam = jeden riadok CSV. `source_id` je stopa pôvodu
/// v knihe (nie stĺpec CSV); rozdelené čiary jednej transakcie sa líšia
/// práve tým, že zdieľajú `source_id`.
///
/// `Default` je **staviteľ** pre volajúceho a testy
/// (`ExportTx { source_id: 7, ..Default::default() }`) — nie východzie, ktoré
/// by export použil pri chýbajúcich údajoch: tie prichádzajú zo záznamu
/// knihy a export nič nedopĺňa.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportTx {
    pub source_id: i64,
    pub year: i64,
    pub month: u32,
    pub day: u32,
    /// Príjemca; pri prevode ho prepíše `transfer_to`.
    pub payee: String,
    /// `Some(názov)` = prevod a `názov` ide do stĺpca `Príjemca`.
    pub transfer_to: Option<String>,
    /// Minor units **so znamienkom** (kladná = príjem, záporná = výdaj).
    pub amount_i64: i64,
    /// Cesta kategórie po `:` (`Parent:Child:Grand`); prázdny reťazec =
    /// záznam bez kategórie (export ju nevyžaduje, na rozdiel od importu).
    pub category_path: String,
    pub notes: String,
    /// stĺpec `Číslo` / `Number`. WI 225 ho doteraz **nepísal** a import (WI
    /// 222) poznal `Číslo`/`Number`/`Ref` bez použitia — N-3 karty WI 240.
    /// Prázdny reťazec je platná hodnota: kniha číslo nemá a bunka ostane
    /// prázdna.
    pub number: String,
    pub tags: Vec<String>,
    /// Vlastné polia ako `(id, hodnota)`; stĺce sa emitujú pri `include_udf`.
    pub udf: Vec<(String, String)>,
}

impl Default for ExportTx {
    fn default() -> Self {
        Self {
            source_id: 0,
            year: 1970,
            month: 1,
            day: 1,
            payee: String::new(),
            transfer_to: None,
            amount_i64: 0,
            category_path: String::new(),
            notes: String::new(),
            number: String::new(),
            tags: Vec::new(),
            udf: Vec::new(),
        }
    }
}

/// Nastavenia exportu (ekvivalent MMEX CSV exportných nastavení, doc 1019 §6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportSettings {
    /// Oddeľovač buniek; uzavretá množina [`CSV_DELIMITERS`].
    pub delimiter: char,
    /// Desatinný znak (`.` alebo `,`); grupovanie sa nepoužíva vôbec.
    pub decimal_sep: char,
    /// Počet desatinných miest **meny účtu** (D-135: rozsah 0..=4, default 2,
    /// mimo neho menovitá `export_bad_scale`).
    pub currency_scale: usize,
    /// Formát dátumu (zdieľaný s importom).
    pub date_format: DateFormat,
    /// Stĺpec `Tagy` / `Tags`.
    pub include_tags: bool,
    /// Stĺce `UDF:<id>`.
    pub include_udf: bool,
    /// Anglické názvy stĺpcov namiesto slovenských.
    pub english_headers: bool,
    /// Spodná hranica obdobia (inclusive).
    pub period_from: Option<PeriodBound>,
    /// Horná hranica obdobia (inclusive).
    pub period_to: Option<PeriodBound>,
}

impl Default for ExportSettings {
    fn default() -> Self {
        Self {
            delimiter: ',',
            decimal_sep: '.',
            currency_scale: 2,
            date_format: DateFormat::Ymd,
            include_tags: false,
            include_udf: false,
            english_headers: false,
            period_from: None,
            period_to: None,
        }
    }
}

impl ExportSettings {
    /// Validácia nastavení. Množina chýb je **uzavretá** podľa karty WI 225:
    /// mierka, oddeľovač, poradie obdobia.
    pub fn validate(&self) -> Result<(), ExportError> {
        if self.currency_scale > MAX_CURRENCY_SCALE {
            return Err(ExportError::BadScale {
                value: self.currency_scale,
            });
        }
        if !CSV_DELIMITERS.contains(&self.delimiter) {
            return Err(ExportError::BadDelimiter {
                value: self.delimiter,
            });
        }
        if let (Some(from), Some(to)) = (self.period_from, self.period_to) {
            if from > to {
                return Err(ExportError::BadPeriod);
            }
        }
        Ok(())
    }
}

/// Menovité štrukturálne chyby exportu (D-64) — nastavenia, nie záznamy.
/// Názvy variantov **sú** súčasťou chybového kódu (`export_bad_*`): testy aj
/// volajúci porovnávajú kód, preto sa varianty nepremenovávať.
#[derive(Debug, PartialEq, Eq)]
pub enum ExportError {
    /// Mierka meny mimo rozsahu 0..=4 (D-135).
    BadScale { value: usize },
    /// Oddeľovač mimo uzavretej množiny `, ; | TAB`.
    BadDelimiter { value: char },
    /// `period_from > period_to` — prázdne okno je preklep, nie úmysel.
    BadPeriod,
}

impl std::fmt::Display for ExportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadScale { value } => write!(
                f,
                "export_bad_scale: mierka meny {value} je mimo rozsahu 0..=4 (D-135: mierka meny účtu, nie konštanta)"
            ),
            Self::BadDelimiter { value } => write!(
                f,
                "export_bad_delimiter: oddeľovač `{value}` nie je povolený (dovolené: `,` `;` `|` TAB)"
            ),
            Self::BadPeriod => write!(
                f,
                "export_bad_period: period_from je po period_to — obdobie od–do je prázdne"
            ),
        }
    }
}

impl std::error::Error for ExportError {}

/// Chyba jedného záznamu (stopa pôvodu + menovitý kód). Záznam sa nezapíše,
/// export pokračuje ďalej.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportRowError {
    pub source_id: i64,
    pub code: &'static str,
    pub detail: String,
}

/// Výsledok exportu: CSV text a počet, bez zápisu nikam.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportReport {
    pub csv: String,
    pub rows_written: usize,
    /// Záznamy mimo obdobia — nie chyby.
    pub skipped: usize,
    pub errors: Vec<ExportRowError>,
    pub warnings: Vec<String>,
}

/// Formátuj dátum podľa masky. `None` = záznam má dátum, ktorý maska nevie
/// vypísať platne. Platnosť overíme **zdieľaným parserom** (`parse_date` z
/// WI 222): naformátovaný text sa prepáruje, takže export a import majú
/// o platnosti dátumu jedno rozhodnutie, nie dve.
/// `pub(crate)` — rovnaké jedno rozhodnutie zdieľa aj generátor faktúr
/// (WI 271); druhá implementácia by bola druhá pravda o platnosti dátumu.
pub(crate) fn format_date(year: i64, month: u32, day: u32, fmt: DateFormat) -> Option<String> {
    let text = match fmt {
        DateFormat::Ymd => format!("{year:04}-{month:02}-{day:02}"),
        DateFormat::Dmy => format!("{day:02}.{month:02}.{year:04}"),
        DateFormat::Mdy => format!("{month:02}/{day:02}/{year:04}"),
    };
    parse_date(&text, fmt).ok().map(|_| text)
}

/// `Parent:Child:Grand` → `("Parent", "Child:Grand")`; bez `:` →
/// `("Parent", "")`. Prázdna cesta → `("", "")`.
fn split_category(path: &str) -> (&str, &str) {
    match path.find(':') {
        Some(pos) => (&path[..pos], &path[pos + 1..]),
        None => (path, ""),
    }
}

/// Bunku uzavrieme do úvodzoviek len ak to vyžaduje RFC 4180: obsahuje
/// oddeľovač, úvodzovku, novelu alebo vozvratku. Vnútorná `"` sa
/// zdvojnásobí.
// `pub(crate)`: **WI 271** (export faktúr) zdieľa tú istú implementáciu
// pravidiel RFC 4180. Druhá kópia by bola druhá pravda o tom, čo je
// escapované — a to je presne chyba, ktorú duplicácia escapingu v exporte
// býva.
pub(crate) fn write_escaped(out: &mut String, cell: &str, delimiter: char) {
    let needs_quotes = cell.contains(delimiter)
        || cell.contains('"')
        || cell.contains('\n')
        || cell.contains('\r');
    if !needs_quotes {
        out.push_str(cell);
        return;
    }
    out.push('"');
    for c in cell.chars() {
        if c == '"' {
            out.push('"');
        }
        out.push(c);
    }
    out.push('"');
}

/// Jedna riadka CSV: bunky oddelené oddeľovačom, ukončená `LF`.
/// `pub(crate)` — zdieľá ju aj generátor faktúr (WI 271).
///
/// `impl AsRef<str>` (WI 352): renderer nad `TxSheet` posižla bunky ako
/// `&str` výpožičkou z `Cell`, generátor faktúr ich má ako `String`.
/// Obe cesty píšu tie isté znenia; generic je jediný spôsob, ako to mať
/// bez kópie a bez zbytočnej alokácie.
pub(crate) fn push_row(out: &mut String, cells: &[impl AsRef<str>], delimiter: char) {
    for (i, cell) in cells.iter().enumerate() {
        if i > 0 {
            out.push(delimiter);
        }
        write_escaped(out, cell.as_ref(), delimiter);
    }
    out.push('\n');
}

/// Názvy stĺpcov. Poradie základného bloka je fixné (doc 1019 §6) a
/// `Číslo`/`Number` doň patrí na jeho **koniec** (WI 240, N-3); voliteľné
/// stĺpce (`Tagy`, `UDF:<id>`) sa pridávajú za ne, takže „UDF sú vždy
/// posledné“ platí aj s novým stĺpcom.
///
/// `pub(crate)` od WI 352: **tá istá funkcia** je zdroj hlavičky pre CSV aj
/// pre XLSX. Druhý zoznam reťazcov by bol druhá pravda o tom, ako sa stĺpce
/// menujú (D-37) — a rozišiel by sa mlčky.
pub(crate) fn header_cells(english: bool, include_tags: bool, udf_ids: &[String]) -> Vec<String> {
    let base: &[&str] = if english {
        &[
            "Date",
            "Payee",
            "Type",
            "Amount",
            "Category",
            "Subcategory",
            "Notes",
            "Number",
        ]
    } else {
        &[
            "Dátum",
            "Príjemca",
            "Typ",
            "Suma",
            "Kategória",
            "Podkategória",
            "Poznámky",
            "Číslo",
        ]
    };
    let mut cells: Vec<String> = base.iter().map(|c| (*c).to_string()).collect();
    if include_tags {
        cells.push(if english { "Tags" } else { "Tagy" }.to_string());
    }
    cells.extend(udf_ids.iter().map(|id| format!("UDF:{id}")));
    cells
}

/// Uzatvorený zoznam id vlastných polí, ktoré sa v exporte skutočne objavia
/// (union cez zapísané záznamy), zoradený podľa id — kvôli determinizmu.
fn collect_udf_ids(rows: &[(PeriodBound, String, i64, &ExportTx)]) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for (_, _, _, tx) in rows {
        for (id, _) in &tx.udf {
            if !ids.contains(id) {
                ids.push(id.clone());
            }
        }
    }
    ids.sort();
    ids
}

/// Hodnota vlastného poľa `id` v zázname; bez hodnoty prázdna bunka.
fn udf_value(tx: &ExportTx, id: &str) -> String {
    tx.udf
        .iter()
        .find(|(key, _)| key == id)
        .map(|(_, value)| value.clone())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// bunka riadku — JEDEN zdroj pre CSV (WI 225) aj XLSX (WI 352), D-37
// ---------------------------------------------------------------------------

/// Bunka exportovaného riadku. CSV z nej berie **znenie**, XLSX z nej berie
/// **typ** (text / číslo / dátum). Obe čítajú tú istú hodnotu, takže sa
/// žiadny reťazec neprepisuje na druhom mieste (D-37) a XLSX suma súhlasí
/// s CSV reťazcom bajt po bajte — nie preto, že by sa niekde porovnávala,
/// ale preto, že vzniká raz.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Cell {
    /// Voľný text: presne tento reťazec ide do CSV bunky aj do XLSX bunky.
    Text(String),
    /// Suma. `text` je `format_amount_i64(minor, decimal_sep, scale)` — to
    /// isté, čo píše CSV. `minor` je hodnota v minor units tak, ako ju
    /// píše generátor (transakcie: **magnitúda**, znamienko ide do stĺpca
    /// `Typ`; faktúry: **so znamienkom**, dobropis je záporný), `scale` je
    /// mierka riadka. XLSX z `minor` + `scale` zostaví kanonický desatinný
    /// reťazec (decimal_sep `.`), podľa jeho platných cifier rozhoduje
    /// číslo/text a z neho počíta numerickú hodnotu (WI 352, hybrid 15/16).
    Amount {
        minor: i64,
        scale: usize,
        text: String,
    },
    /// Dátum. `text` je znenie podľa masky knihy (čo píše CSV);
    /// `(year, month, day)` je skutočný dátum — XLSX z neho píše sekvenčný
    /// deň, lebo maska je len o zobrazení (WI 352).
    Date {
        year: i64,
        month: u32,
        day: u32,
        text: String,
    },
}

/// Znenie bunky pre CSV. CSV sa rozhodnutiu „čo je suma / čo je dátum“
/// prispôsobí tým, že z bunky vezme text — preto ho nemusí robiť samo.
pub(crate) fn cell_text(cell: &Cell) -> &str {
    match cell {
        Cell::Text(text) => text,
        Cell::Amount { text, .. } => text,
        Cell::Date { text, .. } => text,
    }
}

/// List transakcií **pripravený na vykreslenie**: hlavička a riadky ako
/// `Cell`. Volá ho `export_csv` (WI 225) aj generátor XLSX (WI 352).
/// Výber, validácia dátumov, obdobie, magnitúda, poradie, varovania aj
/// znenie buniek majú jedno miesto — formát je len renderer.
pub(crate) struct TxSheet {
    pub(crate) headers: Vec<String>,
    pub(crate) rows: Vec<Vec<Cell>>,
    pub(crate) errors: Vec<ExportRowError>,
    pub(crate) warnings: Vec<String>,
    pub(crate) skipped: usize,
}

/// Pripraviť list transakcií. **Nevaliduje** `settings` — to robí až
/// vstupný bod generátora, aby bola chyba `csv_bad_*` hlásená rovnako.
pub(crate) fn tx_sheet(txs: &[ExportTx], settings: &ExportSettings) -> TxSheet {
    // (1) výber a validácia záznamov: dátum → obdobie → magnitúda sumy.
    //     Poradie stráže je rozhodnutie (viď hlavička modulu): neplatný
    //     dátum je chyba aj vtedy, ak by záznam spadol mimo okno.
    type Prepared<'a> = (PeriodBound, String, i64, &'a ExportTx);
    let mut errors: Vec<ExportRowError> = Vec::new();
    let mut skipped = 0usize;
    let mut prepared: Vec<Prepared<'_>> = Vec::new();

    for tx in txs {
        let key = (tx.year, tx.month, tx.day);
        let Some(date_text) = format_date(tx.year, tx.month, tx.day, settings.date_format) else {
            errors.push(ExportRowError {
                source_id: tx.source_id,
                code: "export_bad_date",
                detail: format!(
                    "záznam má dátum rok {} mesiac {} deň {} — nie je platný dátum masky {:?}",
                    tx.year, tx.month, tx.day, settings.date_format
                ),
            });
            continue;
        };
        if settings.period_from.is_some_and(|from| key < from)
            || settings.period_to.is_some_and(|to| key > to)
        {
            skipped += 1;
            continue;
        }
        let Some(magnitude) = tx.amount_i64.checked_abs() else {
            errors.push(ExportRowError {
                source_id: tx.source_id,
                code: "export_amount_overflow",
                detail: format!(
                    "suma {} minor units nemá kladnú absolútnu hodnotu v i64 (i64::MIN)",
                    tx.amount_i64
                ),
            });
            continue;
        };
        prepared.push((key, date_text, magnitude, tx));
    }

    // (2) determinizmus
    prepared.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.3.source_id.cmp(&b.3.source_id))
    });

    // (3) hlavička + riadky
    let udf_ids: Vec<String> = if settings.include_udf {
        collect_udf_ids(&prepared)
    } else {
        Vec::new()
    };
    let mut warnings: Vec<String> = Vec::new();
    let headers = header_cells(settings.english_headers, settings.include_tags, &udf_ids);
    let mut rows: Vec<Vec<Cell>> = Vec::new();
    for (_, date_text, magnitude, tx) in &prepared {
        if tx.amount_i64 == 0 {
            warnings.push(format!(
                "export_zero_amount: záznam source_id={} má nulovú sumu — exportujeme ho ako `{}` s sumou 0 (nulová suma je platná hodnota, D-135)",
                tx.source_id, TYPE_DEPOSIT
            ));
        }
        let typ = if tx.amount_i64 < 0 {
            TYPE_WITHDRAWAL
        } else {
            TYPE_DEPOSIT
        };
        let payee = tx.transfer_to.as_deref().unwrap_or(&tx.payee);
        let (category, subcategory) = split_category(&tx.category_path);
        let tags_cell = tx.tags.join(TAG_SEPARATOR);

        // (WI 240, N-4) biele znaky na krajoch, ktoré parser WI 222 orezáva.
        // Mená polí sú mená buniek, ktoré skutočne píšeme (`category` a
        // `subcategory` zvlášť, lebo `split_category` vie medzeru dostať na
        // kraj bunky aj z cesty, ktorá na krajoch medzeru nemá). Prázdna
        // bunka sa nehlásí: nič sa ňou nestráca.
        let mut trimmed_fields: Vec<String> = Vec::new();
        let payee_label = if tx.transfer_to.is_some() {
            "transfer_to"
        } else {
            "payee"
        };
        for (name, value) in [
            (payee_label, payee),
            ("category", category),
            ("subcategory", subcategory),
            ("notes", tx.notes.as_str()),
            ("number", tx.number.as_str()),
        ] {
            if !value.is_empty() && value != value.trim() {
                trimmed_fields.push(name.to_string());
            }
        }
        if settings.include_tags && !tags_cell.is_empty() && tags_cell != tags_cell.trim() {
            trimmed_fields.push("tags".to_string());
        }
        for id in &udf_ids {
            let value = udf_value(tx, id);
            if !value.is_empty() && value != value.trim() {
                trimmed_fields.push(format!("udf:{id}"));
            }
        }
        if !trimmed_fields.is_empty() {
            warnings.push(format!(
                "csv_export_value_whitespace: polia {} záznamu source_id={} majú vodivé alebo koncové biele znaky — parser WI 222 bunky orezáva, takže sa round-trip nevrátia",
                trimmed_fields.join(", "),
                tx.source_id
            ));
        }

        let mut cells: Vec<Cell> = vec![
            Cell::Date {
                year: tx.year,
                month: tx.month,
                day: tx.day,
                text: date_text.clone(),
            },
            Cell::Text(payee.to_string()),
            Cell::Text(typ.to_string()),
            Cell::Amount {
                minor: *magnitude,
                scale: settings.currency_scale,
                text: format_amount_i64(*magnitude, settings.decimal_sep, settings.currency_scale),
            },
            Cell::Text(category.to_string()),
            Cell::Text(subcategory.to_string()),
            Cell::Text(tx.notes.clone()),
            Cell::Text(tx.number.clone()),
        ];
        if settings.include_tags {
            cells.push(Cell::Text(tags_cell));
        }
        for id in &udf_ids {
            cells.push(Cell::Text(udf_value(tx, id)));
        }
        rows.push(cells);
    }

    TxSheet {
        headers,
        rows,
        errors,
        warnings,
        skipped,
    }
}

/// Export záznamov do CSV textu (MMEX štýl, doc 1019 §6). **Bez zápisu** —
/// text vrátime volajúcemu. Prázdny vstup nie je chyba: výstupom je hlavička
/// a `rows_written = 0`, lebo prázdna kniha má platný prázdny export.
///
/// Výstup je deterministický: zoradený podľa `(rok, mesiac, deň, source_id)`.
///
/// **WI 352:** od tohto WI je to renderer nad `tx_sheet` — rovnaký
/// pripravený list číta aj generátor XLSX. Rozhodnutia o výbere, poradí,
/// platnosti dátumu a varovaniach preto nemôžu postihnúť len jeden formát.
pub fn export_csv(
    txs: &[ExportTx],
    settings: &ExportSettings,
) -> Result<ExportReport, ExportError> {
    settings.validate()?;

    let sheet = tx_sheet(txs, settings);
    let mut csv = String::new();
    push_row(&mut csv, &sheet.headers, settings.delimiter);
    let mut line: Vec<&str> = Vec::with_capacity(sheet.headers.len());
    for row in &sheet.rows {
        line.clear();
        line.extend(row.iter().map(cell_text));
        push_row(&mut csv, &line, settings.delimiter);
    }

    Ok(ExportReport {
        csv,
        rows_written: sheet.rows.len(),
        skipped: sheet.skipped,
        errors: sheet.errors,
        warnings: sheet.warnings,
    })
}
