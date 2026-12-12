//! **WI 230 (F19, D-138):** import **XML Spreadsheet 2003** (Excel) —
//! parser + **náhľad (preview) bez zápisu** prvého hárku. Podklad: doc 1019
//! §6 („XML Spreadsheet 2003“, prvý hárok, **rovnaké mapovanie stĺpcov ako
//! CSV**). Clean-room D-104: formát je **verejná Microsoft špecifikácia**
//! (SpreadsheetML, `urn:schemas-microsoft-com:office:spreadsheet`) a kód MMEX
//! sa pri tom **nesmie čítať** — nečítal sa. Parser je **ručný tokenizátor**:
//! žiadna XML knižnica a žiadna nová závislosť (rovnaké rozhodnutie ako OFX
//! rez WI 228).
//!
//! # Čo tento rez **je** a čo **nie**
//!
//! Je to **náhľad, nie importér**. Žiadny append do ledgeru, žiadne `fin_*`,
//! žiadne REST route, žiadne migrácie (D-100), žiadne ID-rezolvovanie
//! kategórií/účtov — to je až F19d. Preview parsovaním ukáže, čo import
//! urobí (název hárku, stĺpce, záznamy, súčty, chyby); rozhodnutie o západe
//! padne až s ďalšou kartou.
//!
//! # Rozhodnutia tohto rezu (doslovne na karte WI 230)
//!
//! - **Koreň musí byť `Workbook`.** Prvý prvok dokumentu (deklarácia
//!   `<?xml …?>`, komentáre a DOCTYPE sa preskočia) musí mať meno
//!   `Workbook` — mená značiek sú **case-citlivé** presne
//!   `Workbook`/`Worksheet`/`Table`/`Row`/`Cell`/`Data`, lebo XML je
//!   case-citlivé a SpreadsheetML to tak píše. Inak menovitá
//!   `xml_not_workbook` (hocijaký iný XML, napr. `<catalog>`, padá —
//!   „skús to ako hárok“ nie je detekcia).
//! - **Namespace len varuje.** `Workbook` nesie `xmlns:ss="urn:schemas-…-
//!   spreadsheet"`; jeho neprítomnosť je **varovanie** `xml_namespace_missing`,
//!   nie chyba — prefix aj spôsob deklarácie (default vs. `ss:`) sa líšia
//!   writer od writera a obsah hárku je tým istým. Mená atribútov sa hľadajú
//!   podľa **lokálneho mena** (`Name`, `Type`, `Index`), prefix je ľubovoľný;
//!   atribúty sa porovnávajú bez ohľadu na veľkosť písmen (na rozdiel od
//!   mien značiek — tolerantnosť, ktorú karta nezatvára).
//! - **Prvý hárok, prvá tabuľka.** Spracováva sa prvý `Worksheet` a v ňom
//!   prvý `Table`. Ďalší `Worksheet` → varovanie `xml_extra_worksheets_ignored`
//!   (jeho obsah sa ignoruje). Viac `Table` v tom istom hároku → varovanie
//!   `xml_extra_tables_ignored` — **rozhodnutie nad rámec karty**: karta
//!   uzatvára len hároky, ale zlučovať riadky druhej tabuľky do jedného
//!   účtovného zoznamu by znamenalo miešať dva rôzne rozsahy bez vedomia
//!   človeka. `Table` bez `Row` → `xml_empty`.
//! - **Bunky sú riedke.** `ss:Index` na `Cell` znamená „preskoč na index“ —
//!   predchádzajúce bunky sú prázdne a dopĺňame je. `ss:Index` na `Row`
//!   používa len ako **číslo riadka** pre chyby a záznamy; vynechaný riadok
//!   sa nedotvára (fantomský prázdny riadok by bol vymyslená chyba). Bunka
//!   bez `Data` (`<Cell/>`, `<Cell ss:StyleID="s62"></Cell>`) je prázdna
//!   hodnota, nie chyba.
//! - **Hlavička = prvý `Row`.** Mapovanie stĺpcov **zdieľame s CSV rezom**
//!   verejnou pomôckou [`map_columns`] (WI 222): rovnaká tokenová tabuľka
//!   slovenských/anglických hlavičiek, rovnaká normalizácia (trim +
//!   lowercase), rovnaké varovania `ignored_column`/`ignored_udf`/
//!   `ignored_color` a **rovnaké povinné polia** — dátum, kategória a práve
//!   jeden režim sumy (`Suma` XOR `Výber`/`Vklad`). Karta WI 230 píše
//!   „rovnaké mapovanie ako CSV“ a to je presne toto: žiadna druhá, ticho
//!   odlišná tabuľka tokenov. Prázdna alebo nepoužiteľná hlavička je menovitá
//!   chyba riadka `xml_no_header` (detail nesie dôvod z `MapError`).
//! - **Peniaze:** i64 minor units, **nikdy f64** (D-35/D-68). Parsovanie je
//!   zdieľané [`parse_amount_i64`] z CSV rezu. Mierka je parameter
//!   `currency_scale` (0..=4, default 2, D-135) — mimo rozsahu menovitá
//!   `xml_bad_scale`, **nikdy nie tichá 2**. **Nulová aj záporná suma sú
//!   platné hodnoty** (D-135). Kód chyby sumy je jeden `xml_bad_amount`
//!   (karta menuje jeden; CSV má štyri) a prázdna suma `xml_amount_empty` —
//!   presný dôvod (grupovanie / presnosť / overflow) je v `detail`.
//! - **Desatinná bodka pri `Number`:** bunka `ss:Type="Number"` sa parsuje s
//!   `decimal_sep = '.'` **vždy**. Formát XML Spreadsheet 2003 je
//!   locale-nezávislý: `<Data ss:Type="Number">1234.5</Data>` píše bodku bez
//!   ohľadu na regionálne nastavenie Excelu (na rozdiel od CSV, kde znak
//!   volí používateľ). Bunka `ss:Type="String"` je text, a text sa parsuje
//!   **tolerantne nastaveným** `decimal_sep` — presne ako v CSV.
//! - **Dátumy:** bunka `ss:Type="DateTime"` má tvar `YYYY-MM-DDTHH:MM:SS`
//!   (voliteľne s `.fff` a posunom pásma). **Hodiny aj časové pásmo sa
//!   ignorujú** — náhľad pracuje s dňom (rovnaké rozhodnutie ako OFX WI 228);
//!   tvar času len overíme, aby zlý dátum padol a neticho sa neposunul.
//!   Dátumová časť sa validuje **zdieľaným** [`parse_date`] s maskou `Ymd`.
//!   Textové dátumy (`String`) idú nastavenou `date_format` — rovnako ako CSV.
//! - **Boolean / Error:** varovanie `xml_unsupported_cell_type` (menuje
//!   riadok aj stĺpec). V kľúčovom stĺpci (dátum, suma, kategória) je Error
//!   navyše **chyba riadku** — chybová hodnota `#N/A` nie je suma ani dátum.
//!   Neznámy `ss:Type` sa berie ako text a varuje tým istým kódom (uzavretá
//!   množina piatich typov špecifikácie).
//! - **Kódovanie:** vstup MUSÍ byť UTF-8 (BOM sa strpýva, CRLF sa toleruje —
//!   XML novely sú ľubovoľné). Pri neplatných UTF-8 bajtoch menovitá
//!   `xml_not_utf8`, žiadne tiché lossy nahradenie.
//! - **Dopyt riadkov:** `max_rows` parameter (default 100 000) →
//!   `xml_too_many_rows`. Veľkosť bajtov stráža volajúci (preview dostáva
//!   bytes).
//! - **XML entity:** päť mienovaných (`&amp;` `&lt;` `&gt;` `&quot;`
//!   `&apos;`) plus číselné `&#..;`/`&#x..;` sa rozbalia v texte buniek aj v
//!   hodnotách atribútov. Neznáma entita ostáva tak, ako ju napísal súbor.
//! - **Ručný tokenizátor:** znaky `<`/`>`, atribúty v úvodzovkách sú
//!   quote-aware (`>` v hodnote atribútu značku neuzavrie), samouzavreté
//!   `<Cell/>`, komentáre `<!-- … -->` (ani `>` vnútri komentára neposunie
//!   parser), deklarácie a spracovacie inštrukcie sa preskočia. Neuzavretá
//!   značka = koniec tokenu; parser spracuje to, čo je — writer tohto formátu
//!   uzatvára všetko.
//!
//! Chyby sú menovité (D-64). Per-riadkové zlyhania (zlý dátum, suma,
//! chýbajúca kategória) **neukončujú** náhľad — zbierajú sa do `errors` s
//! číslom riadku, neobjavia sa v `records` a nesčítavajú sa do súčtov;
//! štrukturálne zlyhanie (kódovanie, koreň, mierka, strop) áno.

use serde::Serialize;
use std::borrow::Cow;

use crate::modules::finance_csv::{
    map_columns, parse_amount_i64, parse_date, AmountError, DateFormat, Field, PreviewRow,
    MAX_CURRENCY_SCALE,
};

/// Defaultný strop počtu dátových riadkov náhľadu (rozhodnutie karty WI 230,
/// rovnaká hodnota ako CSV/QIF/OFX rez).
pub const DEFAULT_MAX_XML_ROWS: usize = 100_000;

/// Namespace XML Spreadsheet 2003 (verejná spec). Prítomnosť v atribútoch
/// koreňa kontrolujeme len varovaním — viz modulový doc.
pub const XML_SPREADSHEET_NAMESPACE: &str = "urn:schemas-microsoft-com:office:spreadsheet";

/// Desatinný znak bunky `ss:Type="Number"` — formát ho píše **vždy** ako
/// bodku, bez ohľadu na `decimal_sep` nastavenia (rozhodnutie karty).
const XML_NUMBER_DECIMAL_SEP: char = '.';

// Formát dátumu zdieľame s CSV rezom — `DateFormat` je typ z WI 222
// (importovaný vyššie), nedefinujeme druhú uzavretú trojicu.

/// Nastavenia náhľadu XML Spreadsheet (rovnaké položky ako CSV rez, len bez
/// CSV-špecifických vecí: oddeľovač a „otočiť znamienko“ v tomto formáte
/// neexistujú — XML má bunky, nie textové pole).
#[derive(Debug, Clone)]
pub struct XmlSettings {
    /// Formát dátumu pre **textové** dátumy (`ss:Type="String"`); default
    /// `YYYY-MM-DD`. Bunka `DateTime` má vždy ISO tvar a masku nepotrebuje.
    pub date_format: DateFormat,
    /// Desatinný znak textových sumov (default `.`); grupovací je ten druhý
    /// z `,`/`.`. Sumy `ss:Type="Number"` používajú vždy bodku.
    pub decimal_sep: char,
    /// Počet desatinných miest meny (D-135: mierka **nie je** tichá konštanta;
    /// rozsah 0..=4, default 2, mimo neho menovitá `xml_bad_scale`).
    pub currency_scale: usize,
    /// Strop dátových riadkov (bez hlavičky).
    pub max_rows: usize,
}

impl XmlSettings {
    /// Validácia nastavení; momentálne mierka meny (D-135) — rovnaký vzor a
    /// rovnaký strop [`MAX_CURRENCY_SCALE`] ako `CsvSettings`/`QifSettings`/
    /// `OfxSettings`.
    pub fn validate(&self) -> Result<(), XmlError> {
        if self.currency_scale > MAX_CURRENCY_SCALE {
            return Err(XmlError::BadScale {
                value: self.currency_scale,
            });
        }
        Ok(())
    }
}

impl Default for XmlSettings {
    fn default() -> Self {
        Self {
            date_format: DateFormat::Ymd,
            decimal_sep: '.',
            currency_scale: 2,
            max_rows: DEFAULT_MAX_XML_ROWS,
        }
    }
}

/// Menovité štrukturálne chyby parsera (D-64). Názvy variantov **sú**
/// súčasťou chybového kódu (`xml_*`): testy aj volajúci porovnávajú kód,
/// preto sa varianty nepremenovávať.
#[derive(Debug, PartialEq, Eq)]
pub enum XmlError {
    /// Prvý prvok nie je `Workbook` (case-citlivo) — súbor nie je hárok.
    NotWorkbook,
    /// Mierka meny mimo rozsahu 0..=4 (D-135).
    BadScale { value: usize },
    /// Prekročený strop dátových riadkov.
    TooManyRows { limit: usize },
    /// Hárok neobsahuje žiadny riadok (`Table` bez `Row`), resp. `Workbook`
    /// nemá `Worksheet`/`Table`.
    Empty,
    /// Vstup nie je platný UTF-8 — žiadne tiché lossy nahradenie.
    NotUtf8,
}

impl std::fmt::Display for XmlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotWorkbook => write!(
                f,
                "xml_not_workbook: prvý prvok nie je `Workbook` (namespace \
                 `{XML_SPREADSHEET_NAMESPACE}`) — súbor nie je XML Spreadsheet 2003"
            ),
            Self::BadScale { value } => write!(
                f,
                "xml_bad_scale: mierka meny {value} je mimo rozsahu 0..=4 (D-135)"
            ),
            Self::TooManyRows { limit } => write!(
                f,
                "xml_too_many_rows: viac dátových riadkov ako limit {limit}"
            ),
            Self::Empty => write!(
                f,
                "xml_empty: hárok neobsahuje žiadny riadok (`Table` bez `Row`)"
            ),
            Self::NotUtf8 => write!(
                f,
                "xml_not_utf8: vstup nie je platný UTF-8 (preklad kódovania je \
                 samostatné rozhodnutie — WI 230)"
            ),
        }
    }
}

impl std::error::Error for XmlError {}

// --- typy buniek ----------------------------------------------------------

/// `ss:Type` bunky — uzavretá päťica špecifikácie plus `Other` pre hodnotu,
/// ktorú špecifikácia nepozná (varuje sa, hodnota sa berie ako text).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CellKind {
    String,
    Number,
    DateTime,
    Boolean,
    Error,
    Other,
}

impl CellKind {
    /// Rozlíši `ss:Type`. `None` = bunka bez `Data` (prázdna hodnota).
    /// Neznáma hodnota je `Other` a uchová sa jej text pre varovanie.
    fn of(value: Option<&str>) -> (Option<Self>, Option<String>) {
        let Some(raw) = value else {
            return (None, None);
        };
        match raw {
            "String" => (Some(Self::String), None),
            "Number" => (Some(Self::Number), None),
            "DateTime" => (Some(Self::DateTime), None),
            "Boolean" => (Some(Self::Boolean), None),
            "Error" => (Some(Self::Error), None),
            other => (Some(Self::Other), Some(other.to_string())),
        }
    }

    /// Názov pre varovania a detaily chýb.
    fn label(self, unknown: Option<&str>) -> String {
        match self {
            Self::String => "String",
            Self::Number => "Number",
            Self::DateTime => "DateTime",
            Self::Boolean => "Boolean",
            Self::Error => "Error",
            Self::Other => unknown.unwrap_or("?"),
        }
        .to_string()
    }
}

/// Jedna bunky hároku: typ z `Data`, jeho text a — len pre neznámy typ —
/// text samotného `ss:Type` (varovanie musí povedať čo súbor napísal).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Cell {
    kind: Option<CellKind>,
    unknown_type: Option<String>,
    value: String,
}

/// Riadok hároku: číslo riadka (1-based; `ss:Index` na `Row` má prednosť) a
/// bunky v poradí, v akom ich napísal dokument (riedky sú, `ss:Index` sa
/// doplnil prázdne bunky).
#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedRow {
    row_no: usize,
    cells: Vec<Cell>,
}

// --- tokenizátor ----------------------------------------------------------

/// Atribút značky: lokálne meno (prefix `ss:` sa neodstraňuje až tu, pozri
/// [`attr`]) a rozbalená hodnota.
#[derive(Debug)]
struct Attr<'a> {
    name: &'a str,
    value: Cow<'a, str>,
}

/// Token dokumentu. Textové tokeny vydávame len pre nebiely text (biela
/// medzi značkami je v SpreadsheetML formátovanie, nie obsah).
#[derive(Debug)]
enum Token<'a> {
    Start {
        name: &'a str,
        attrs: Vec<Attr<'a>>,
        self_closing: bool,
    },
    End {
        name: &'a str,
    },
    Text {
        value: Cow<'a, str>,
    },
}

/// Otváracie/uzavieracia značka načítaná zo vstupu.
struct Tag<'a> {
    name: &'a str,
    attrs: Vec<Attr<'a>>,
    closing: bool,
    self_closing: bool,
    /// Offset hneď za `>` (alebo `/>`) v celom vstupe.
    end: usize,
}

/// Dĺžka názvu značky/atribútu v bajtoch: ASCII alfanumerika plus `_ - . :`
/// (posledný znak je namespace prefix, napr. `ss:Name`).
fn name_len(text: &str) -> usize {
    let mut len = 0usize;
    for c in text.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':') {
            len += c.len_utf8();
        } else {
            break;
        }
    }
    len
}

/// Počet bajtov úvodnej bielej (pomôcka pre posun kurzuza značkou).
fn ws_len(text: &str) -> usize {
    let trimmed = text.trim_start_matches(|c: char| c.is_whitespace());
    text.len() - trimmed.len()
}

/// Prečítaj značku začínajúcu na `lt` (pozícia `<`). Atribúty sa čítajú
/// **quote-aware**: `>` v hodnote atribútu značku neuzavrie (namespace
/// `xmlns="…"` a `ss:Type` s `>` v texte sa v hárokoch objavia). Vracia
/// `None`, ak značka nie je čitateľná (osamotené `<`, neuzavretá úvodzovka) —
/// tokenizátor sa vtedy posunie o jeden znak a hľadá ďalej.
fn parse_tag<'a>(text: &'a str, lt: usize) -> Option<Tag<'a>> {
    let after = &text[lt + 1..];
    let closing = after.starts_with('/');
    let name_start = usize::from(closing);
    let name_end = name_start + name_len(&after[name_start..]);
    if name_end == name_start {
        return None; // `<` bez názvu — nie je to značka
    }
    let name = &after[name_start..name_end];
    let mut attrs: Vec<Attr<'_>> = Vec::new();
    let mut self_closing = false;
    let mut i = name_end;
    loop {
        i += ws_len(&after[i..]);
        let Some(c) = after[i..].chars().next() else {
            return None; // neuzavretá značka
        };
        if c == '>' {
            return Some(Tag {
                name,
                attrs,
                closing,
                self_closing,
                end: lt + 1 + i + 1,
            });
        }
        if c == '/' {
            if after[i..].starts_with("/>") {
                self_closing = true;
                return Some(Tag {
                    name,
                    attrs,
                    closing,
                    self_closing,
                    end: lt + 1 + i + 2,
                });
            }
            i += 1;
            continue;
        }
        let start = i;
        i += name_len(&after[i..]);
        if i == start {
            // neočakávaný znak na mieste mena atribútu: posuň o jeden znak
            let skip = after[i..].chars().next().map_or(1, |ch| ch.len_utf8());
            i += skip;
            continue;
        }
        let attr_name = &after[start..i];
        let mut j = i + ws_len(&after[i..]);
        if !after[j..].starts_with('=') {
            // atribút bez hodnoty (XML to nepripúšťa) — meno bez hodnoty
            attrs.push(Attr {
                name: attr_name,
                value: Cow::Borrowed(""),
            });
            i = j;
            continue;
        }
        j += 1;
        j += ws_len(&after[j..]);
        let quote = after[j..]
            .chars()
            .next()
            .filter(|c| *c == '"' || *c == '\'')?;
        let value_start = j + 1;
        let close = after[value_start..].find(quote)?;
        attrs.push(Attr {
            name: attr_name,
            value: decode_entities(&after[value_start..value_start + close]),
        });
        i = value_start + close + 1;
    }
}

/// Plochý tokenizátor. Preskakuje deklarácie a spracovacie inštrukcie
/// (`<?…?>`), komentáre (`<!-- … -->` — hľadá sa `-->`, aby `>` vnútri
/// komentára neposunul parser) a DOCTYPE; CDATA vydá ako text bez rozbaľovania
/// entít (CDATA je literál).
fn tokenize(text: &str) -> Vec<Token<'_>> {
    let mut items: Vec<Token<'_>> = Vec::new();
    let mut pos = 0usize;
    while pos < text.len() {
        let Some(lt_rel) = text[pos..].find('<') else {
            push_text(&mut items, &text[pos..]);
            break;
        };
        let lt = pos + lt_rel;
        if lt > pos {
            push_text(&mut items, &text[pos..lt]);
        }
        let after = &text[lt + 1..];
        if after.starts_with('?') {
            pos = lt + 1 + after.find("?>").map_or(after.len(), |e| e + 2);
            continue;
        }
        if after.starts_with('!') {
            if after.starts_with("!--") {
                pos = lt + 1 + after.find("-->").map_or(after.len(), |e| e + 3);
            } else if let Some(cdata) = after.strip_prefix("[CDATA[") {
                match cdata.find("]]>") {
                    Some(end) => {
                        items.push(Token::Text {
                            value: Cow::Borrowed(&cdata[..end]),
                        });
                        pos = lt + 1 + "[CDATA[".len() + end + "]]>".len();
                    }
                    None => {
                        items.push(Token::Text {
                            value: Cow::Borrowed(cdata),
                        });
                        pos = text.len();
                    }
                }
            } else {
                pos = lt + 1 + after.find('>').map_or(after.len(), |e| e + 1);
            }
            continue;
        }
        let Some(tag) = parse_tag(text, lt) else {
            pos = lt + 1;
            continue;
        };
        if tag.closing {
            items.push(Token::End { name: tag.name });
        } else {
            items.push(Token::Start {
                name: tag.name,
                attrs: tag.attrs,
                self_closing: tag.self_closing,
            });
        }
        pos = tag.end;
    }
    items
}

/// Vydaj textový token; biely text (formátovanie dokumentu) token nie je.
fn push_text<'a>(items: &mut Vec<Token<'a>>, raw: &'a str) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }
    items.push(Token::Text {
        value: decode_entities(trimmed),
    });
}

/// Rozbalí päť mienovaných XML entít a číselné referencie (`&#65;`, `&#x41;`).
/// Neznáma entita ostáva tak, ako ju napísal súbor — nedohadujeme sa k nej.
fn decode_entities(text: &str) -> Cow<'_, str> {
    if !text.contains('&') {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 1..];
        let entity = match after.find(';') {
            // entita je krátka; dlhý text medzi `&` a `;` nie je entita
            Some(semi) if semi <= 10 => &after[..semi],
            _ => {
                out.push('&');
                rest = after;
                continue;
            }
        };
        match entity_value(entity) {
            Some(decoded) => {
                out.push(decoded);
                rest = &after[entity.len() + 1..];
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// Hodnota jednej entity; `None` = neznáma entita.
fn entity_value(entity: &str) -> Option<char> {
    match entity {
        "amp" => return Some('&'),
        "lt" => return Some('<'),
        "gt" => return Some('>'),
        "quot" => return Some('"'),
        "apos" => return Some('\''),
        _ => {}
    }
    if let Some(hex) = entity
        .strip_prefix("#x")
        .or_else(|| entity.strip_prefix("#X"))
    {
        return u32::from_str_radix(hex, 16).ok().and_then(char::from_u32);
    }
    let decimal = entity.strip_prefix('#')?;
    decimal.parse::<u32>().ok().and_then(char::from_u32)
}

/// Atribút podľa **lokálneho mena**: `ss:Name` aj `Name` aj `x:Name` sú to
/// isté atribút — prefix deklarovaný namespace je ľubovoľný. Porovnanie je
/// bez ohľadu na veľkosť písmen (rozhodnutie karty viaže case-citlivosť na
/// mená značiek).
fn attr<'a>(attrs: &'a [Attr<'_>], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|a| {
            a.name
                .rsplit(':')
                .next()
                .unwrap_or(a.name)
                .eq_ignore_ascii_case(name)
        })
        .map(|a| a.value.as_ref())
}

// --- chôdza dokumentom ----------------------------------------------------

/// Otvorená značka: meno a či jej obsah ignorujeme (ďalší hárok, ďalšia
/// tabuľka, alebo hociktorý predok už ignorovaný).
#[derive(Debug)]
struct Frame<'a> {
    name: &'a str,
    ignored: bool,
}

/// To, čo dokument obsahuje v prvom hároku a prvej tabuľke.
#[derive(Debug, Default)]
struct Sheet {
    name: Option<String>,
    rows: Vec<ParsedRow>,
    warnings: Vec<String>,
}

/// Stav jednej chôdze tokenmi. Zásobník otvorených značiek drží hniezdenie,
/// aby `</Cell>` bez `</Data>` (a naopak) neposunul parser mimo hárok.
#[derive(Default)]
struct Walk<'a> {
    stack: Vec<Frame<'a>>,
    sheet: Sheet,
    root_seen: bool,
    worksheets: usize,
    tables: usize,
    row_seq: usize,
    current_row: Option<ParsedRow>,
    current_cell: Option<Cell>,
    cell_index: Option<usize>,
    data_open: bool,
}

impl<'a> Walk<'a> {
    fn apply(&mut self, token: &Token<'a>) -> Result<(), XmlError> {
        match token {
            Token::Start {
                name,
                attrs,
                self_closing,
            } => {
                if !self.root_seen {
                    self.root_seen = true;
                    if *name != "Workbook" {
                        return Err(XmlError::NotWorkbook);
                    }
                    self.check_namespace(attrs);
                }
                self.begin(name, attrs);
                if *self_closing {
                    self.end_element(name);
                }
            }
            Token::End { name } => self.end_element(name),
            Token::Text { value } => {
                if self.data_open {
                    if let Some(cell) = self.current_cell.as_mut() {
                        cell.value.push_str(value);
                    }
                }
            }
        }
        Ok(())
    }

    /// Namespace je povinná súčasť formátu, ale jeho neprítomnosť neničí
    /// čitateľný hárok — varujeme a pokračujeme (rozhodnutie karty: prvý
    /// prvok musí byť `Workbook`, na namespace karta nestanovuje chybu).
    fn check_namespace(&mut self, attrs: &[Attr<'_>]) {
        let declared = attrs
            .iter()
            .any(|a| a.value.as_ref() == XML_SPREADSHEET_NAMESPACE);
        if !declared {
            self.sheet.warnings.push(format!(
                "xml_namespace_missing: koreň `Workbook` nedeklaruje namespace \
                 `{XML_SPREADSHEET_NAMESPACE}` — hárok sa spracuje, ale zdroj \
                 nie je typický XML Spreadsheet 2003 (WI 230)"
            ));
        }
    }

    /// Otvorí značku. `ignored` dedí: obsah ďalšieho hárku sa nespracúva
    /// žiadnou hĺbkou.
    fn begin(&mut self, name: &'a str, attrs: &[Attr<'_>]) {
        let parent_ignored = self.stack.last().is_some_and(|f| f.ignored);
        let ignored = parent_ignored || self.ignored_block(name, attrs);
        self.stack.push(Frame { name, ignored });
        if ignored {
            return;
        }
        match name {
            "Worksheet" => {
                self.worksheets += 1;
                self.sheet.name = attr(attrs, "Name").map(str::to_string);
            }
            "Table" => self.tables += 1,
            "Row" => {
                self.row_seq += 1;
                // `ss:Index` na riadku má prednosť pred poradím: číslo v
                // chybe má sedieť na číslo, ktoré vidí človek v hárku
                let index = attr(attrs, "Index")
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .filter(|i| *i >= 1);
                self.current_row = Some(ParsedRow {
                    row_no: index.unwrap_or(self.row_seq),
                    cells: Vec::new(),
                });
            }
            "Cell" => {
                self.cell_index = attr(attrs, "Index")
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .filter(|i| *i >= 1);
                self.current_cell = Some(Cell::default());
            }
            "Data" => {
                self.data_open = true;
                if let Some(cell) = self.current_cell.as_mut() {
                    let (kind, unknown) = CellKind::of(attr(attrs, "Type"));
                    cell.kind = kind;
                    cell.unknown_type = unknown;
                }
            }
            _ => {}
        }
    }

    /// Začne ignorovať podstrom: ďalší `Worksheet` (karta) alebo ďalšia
    /// `Table` v tom istom hároku (rozhodnutie nad rámec karty).
    fn ignored_block(&mut self, name: &str, attrs: &[Attr<'_>]) -> bool {
        match name {
            "Worksheet" if self.worksheets >= 1 => {
                let label = attr(attrs, "Name").unwrap_or("(bez mena)");
                self.sheet.warnings.push(format!(
                    "xml_extra_worksheets_ignored: hárok `{label}` je ďalší Worksheet — \
                     WI 230 spracováva prvý hárok dokumentu a jeho obsah ignoruje"
                ));
                true
            }
            "Table" if self.tables >= 1 => {
                self.sheet.warnings.push(
                    "xml_extra_tables_ignored: v prvom hároku je ďalšia Table — jej riadky sa \
                     nelúčia do toho istého zoznamu transakcií (WI 230 spracováva prvú Table)"
                        .to_string(),
                );
                true
            }
            _ => false,
        }
    }

    /// Uzatvorí značku. Tolerantné: hľadá sa **meno** od vrchu zásobníka,
    /// takže chýbajúca `</Data>` alebo navyše `</Row>` neposunie parser.
    fn end_element(&mut self, name: &str) {
        let Some(pos) = self.stack.iter().rposition(|f| f.name == name) else {
            return;
        };
        while self.stack.len() > pos {
            if let Some(frame) = self.stack.pop() {
                self.end_frame(&frame);
            }
        }
    }

    fn end_frame(&mut self, frame: &Frame<'_>) {
        if frame.ignored {
            return;
        }
        match frame.name {
            "Data" => self.data_open = false,
            "Cell" => {
                let cell = self.current_cell.take().unwrap_or_default();
                self.push_cell(cell);
            }
            "Row" => {
                if let Some(row) = self.current_row.take() {
                    self.sheet.rows.push(row);
                }
            }
            _ => {}
        }
    }

    /// `ss:Index` = „som na pozícii N“: predchádzajúce pozície sú prázdne
    /// bunky. Index mimo poradie (menší ako aktuálna pozícia) sa ignoruje a
    /// bunka sa len pridá — dokument s prešmyknutými indexmi nemôžeme
    /// domýšľať.
    fn push_cell(&mut self, cell: Cell) {
        let Some(row) = self.current_row.as_mut() else {
            return;
        };
        if let Some(index) = self.cell_index.take() {
            if row.cells.len() < index - 1 {
                row.cells.resize(index - 1, Cell::default());
            }
        }
        row.cells.push(cell);
    }
}

/// Prejdi tokeny a vráť prvý hárok. Chýbajúci koreň (žiadna značka vôbec) je
/// `xml_not_workbook` — prázdny vstup nie je hárok, len prázdny vstup.
fn walk(tokens: &[Token<'_>]) -> Result<Sheet, XmlError> {
    let mut walker = Walk::default();
    for token in tokens {
        walker.apply(token)?;
    }
    if !walker.root_seen {
        return Err(XmlError::NotWorkbook);
    }
    Ok(walker.sheet)
}

// --- dátum bunky ----------------------------------------------------------

/// Dátumová časť bunky `DateTime`: `YYYY-MM-DDTHH:MM:SS[.fff][Z|±HH:MM]`.
/// Hodiny, zlomok sekundy aj posun pásma sa **ignorujú** (náhľad pracuje s
/// dňom — rovnaké rozhodnutie ako OFX rez WI 228); ich tvar len overíme, aby
/// zlý dátum padol a neticho sa neposunul o deň.
fn xml_date_part(value: &str) -> Result<&str, String> {
    let t = value.trim();
    let Some(pos) = t.find('T') else {
        // `T` nie je povinný: bunka môže niesť len dátum
        return Ok(t);
    };
    let (date, time) = (&t[..pos], &t[pos + 1..]);
    if date.is_empty() {
        return Err(format!("`{value}` — chýba dátumová časť pred `T`"));
    }
    let digits = time
        .bytes()
        .take_while(|b| b.is_ascii_digit() || *b == b':')
        .count();
    if digits == 0 {
        return Err(format!("`{value}` — za `T` nie je čas `HH:MM:SS`"));
    }
    let mut rest = &time[digits..];
    if let Some(frac) = rest.strip_prefix('.') {
        let d = frac.bytes().take_while(|b| b.is_ascii_digit()).count();
        rest = &frac[d..];
    }
    if let Some(off) = rest.strip_prefix('Z').or_else(|| rest.strip_prefix('z')) {
        rest = off;
    } else if rest.starts_with('+') || rest.starts_with('-') {
        let off = &rest[1..];
        let d = off
            .bytes()
            .take_while(|b| b.is_ascii_digit() || *b == b':')
            .count();
        rest = &off[d..];
    }
    if !rest.is_empty() {
        return Err(format!(
            "`{value}` — neporozumený prebytok `{rest}` za časom"
        ));
    }
    Ok(date)
}

// --- extrakcia hodnôt z bunky ---------------------------------------------

/// Menovitý kód chyby sumy. Karta WI 230 menuje pre XML jeden kód
/// `xml_bad_amount` (CSV rez má štyri); presný dôvod je v `detail`, ktorý
/// píše [`AmountError`] sám.
fn amount_code(error: &AmountError) -> &'static str {
    match error {
        AmountError::Empty => "xml_amount_empty",
        AmountError::Grouping | AmountError::Precision | AmountError::Overflow => "xml_bad_amount",
    }
}

/// Varovanie o type, ktorý finančné pole nedokáže použiť ako hodnotu.
fn warn_unsupported(
    warnings: &mut Vec<String>,
    cell: &Cell,
    row_no: usize,
    column: &str,
    why: &str,
) {
    let Some(kind) = cell.kind else {
        return;
    };
    warnings.push(format!(
        "xml_unsupported_cell_type: riadok {row_no}, stĺpec `{column}` — bunka má typ \
         `{}` ({why})",
        kind.label(cell.unknown_type.as_deref()),
    ));
}

/// Popis stĺpca pre chybové texty (hlavička môže mať prázdny názov).
fn column_label(columns: &[String], index: Option<usize>) -> String {
    index
        .and_then(|i| columns.get(i))
        .filter(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| "(bez názvu)".to_string())
}

/// Bunka na stĺpci `index`. `None` = stĺpec nie je v mapovaní, alebo je
/// riadok na tej pozícii krátky (riedke bunky) — oboje je prázdna hodnota.
fn cell_at(row: &ParsedRow, index: Option<usize>) -> Option<&Cell> {
    index.and_then(|i| row.cells.get(i))
}

/// Textová hodnota bunky (trim). Boolean/Error/neznámy typ varujú, text sa
/// aj tak ukáže — náhľad má povedať čo v bunke je.
fn cell_text(
    cell: Option<&Cell>,
    row_no: usize,
    column: &str,
    warnings: &mut Vec<String>,
) -> String {
    let Some(c) = cell else {
        return String::new();
    };
    if matches!(
        c.kind,
        Some(CellKind::Boolean) | Some(CellKind::Error) | Some(CellKind::Other)
    ) {
        warn_unsupported(
            warnings,
            c,
            row_no,
            column,
            "textová hodnota sa preberá doslovne",
        );
    }
    c.value.trim().to_string()
}

/// Suma bunky na i64 minor units. `Number` → vždy bodka (formát),
/// `String`/bez `Data` → nastavený `decimal_sep` (tolerantné ako CSV).
fn cell_amount(
    cell: Option<&Cell>,
    settings: &XmlSettings,
    row_no: usize,
    column: &str,
    warnings: &mut Vec<String>,
) -> Result<i64, (&'static str, String)> {
    let Some(c) = cell else {
        return Err((
            "xml_amount_empty",
            format!("stĺpec `{column}` na riadku nemá bunku — suma je povinná"),
        ));
    };
    let parsed = match c.kind {
        Some(CellKind::Number) => parse_amount_i64(
            c.value.trim(),
            XML_NUMBER_DECIMAL_SEP,
            settings.currency_scale,
        ),
        Some(CellKind::DateTime) => {
            return Err((
                "xml_bad_amount",
                format!(
                    "stĺpec `{column}` (riadok {row_no}) má bunku DateTime — suma nemôže byť dátum"
                ),
            ))
        }
        Some(CellKind::Boolean) => {
            warn_unsupported(warnings, c, row_no, column, "Boolean nie je suma");
            return Err((
                "xml_bad_amount",
                format!(
                    "stĺpec `{column}` (riadok {row_no}) má bunku Boolean `{}` — suma z nej nie je",
                    c.value.trim()
                ),
            ));
        }
        Some(CellKind::Error) => {
            warn_unsupported(warnings, c, row_no, column, "Error v kľúčovom stĺpci");
            return Err((
                "xml_bad_amount",
                format!(
                    "stĺpec `{column}` (riadok {row_no}) je chybová bunka `{}`",
                    c.value.trim()
                ),
            ));
        }
        Some(CellKind::Other) => {
            warn_unsupported(warnings, c, row_no, column, "parsuje sa ako text");
            parse_amount_i64(
                c.value.trim(),
                settings.decimal_sep,
                settings.currency_scale,
            )
        }
        Some(CellKind::String) | None => parse_amount_i64(
            c.value.trim(),
            settings.decimal_sep,
            settings.currency_scale,
        ),
    };
    parsed.map_err(|e| (amount_code(&e), format!("stĺpec `{column}`: {e}")))
}

/// Dátum bunky na `(rok, mesiac, deň)`. `DateTime` → ISO tvar formátu,
/// `String` → maska `date_format` z nastavenia (rovnako ako CSV).
fn cell_date(
    cell: Option<&Cell>,
    settings: &XmlSettings,
    row_no: usize,
    column: &str,
    warnings: &mut Vec<String>,
) -> Result<(i64, u32, u32), (&'static str, String)> {
    let Some(c) = cell else {
        return Err((
            "xml_bad_date",
            format!("stĺpec `{column}` na riadku nemá bunku — dátum je povinný"),
        ));
    };
    let parsed = match c.kind {
        Some(CellKind::DateTime) => match xml_date_part(&c.value) {
            Ok(date_part) => parse_date(date_part, DateFormat::Ymd),
            Err(why) => return Err(("xml_bad_date", format!("stĺpec `{column}`: {why}"))),
        },
        Some(CellKind::Number) => {
            return Err((
                "xml_bad_date",
                format!(
                    "stĺpec `{column}` (riadok {row_no}) má bunku Number `{}` — dátum musí byť \
                     DateTime alebo String",
                    c.value.trim()
                ),
            ))
        }
        Some(CellKind::Boolean) | Some(CellKind::Error) | Some(CellKind::Other) => {
            warn_unsupported(warnings, c, row_no, column, "dátum z nej nie je");
            return Err((
                "xml_bad_date",
                format!("stĺpec `{column}` (riadok {row_no}) má bunku, ktorá nie je dátum"),
            ));
        }
        Some(CellKind::String) | None => parse_date(c.value.trim(), settings.date_format),
    };
    parsed.map_err(|e| ("xml_bad_date", format!("stĺpec `{column}`: {e}")))
}

/// Sčítanie do súčtu so strážou pretečenia i64 (rovnaké ako OFX rez):
/// pretečenie sa nezahladí — nasýti súčet a varuje.
fn add_total(total: &mut i64, amount: i64, warnings: &mut Vec<String>) {
    match total.checked_add(amount) {
        Some(next) => *total = next,
        None => {
            *total = if amount > 0 { i64::MAX } else { i64::MIN };
            warnings
                .push("xml_total_overflow: súčet prekročil i64, hodnota je nasýtená".to_string());
        }
    }
}

// --- verejné rozhranie ----------------------------------------------------

/// Chyba jedného riadka náhľadu (číslo riadku + menovitý kód `xml_*`).
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct XmlRowError {
    pub row_no: usize,
    pub code: &'static str,
    pub detail: String,
}

/// Výsledok náhľadu: čo import urobí, bez zápisu.
///
/// `records` sú **záznamy CSV rezu** ([`PreviewRow`], WI 222) — karta
/// výslovne žiada znovupoužiť použiteľný typ, ak ho CSV rez exportuje, a
/// `PreviewRow` je presne tá kanonická štruktúra (dátum, suma v minor units,
/// cesta kategórie, príjemca, poznámky, číslo, tagy). Nedefinujeme druhú
/// kópiu s inými menami; `row_no` je číslo riadku hároku (1-based, so
/// zohľadnením `ss:Index`).
#[derive(Serialize, Debug, PartialEq, Eq)]
pub struct XmlPreview {
    /// `ss:Name` prvého hárku; `None` = hárok meno nedeklaruje.
    pub sheet_name: Option<String>,
    /// Bunky prvého riadka tak, ako ich napísal dokument (trim) — vrátane
    /// stĺpcov, ktoré mapovanie ignoruje.
    pub columns: Vec<String>,
    /// Počet dátových riadkov (bez hlavičky), platných aj chybných.
    pub total_rows: usize,
    /// Iba platné záznamy, v poradí dokumentu.
    pub records: Vec<PreviewRow>,
    pub errors: Vec<XmlRowError>,
    pub warnings: Vec<String>,
    /// Súčet kladných (aj nulových) kanonických sum (i64 minor units).
    pub income_total_i64: i64,
    /// Súčet záporných kanonických sum (i64 minor units, záporné číslo).
    pub expense_total_i64: i64,
}

/// Náhľad XML Spreadsheet 2003 bez zápisu: tokenizátor → prvý hárok →
/// mapovanie stĺpcov (zdieľané s CSV) → validácia riadkov → súčty +
/// varovania. Per-riadkové zlyhania sa zbierajú, neobjavia sa v `records`,
/// nesčítavajú do súčtov a neukončujú náhľad.
pub fn preview_xml(bytes: &[u8], settings: &XmlSettings) -> Result<XmlPreview, XmlError> {
    settings.validate()?;
    let body = bytes.strip_prefix("\u{feff}".as_bytes()).unwrap_or(bytes);
    let text = std::str::from_utf8(body).map_err(|_| XmlError::NotUtf8)?;
    let tokens = tokenize(text);
    let sheet = walk(&tokens)?;
    if sheet.rows.is_empty() {
        return Err(XmlError::Empty);
    }

    let mut rows = sheet.rows;
    let header = rows.remove(0);
    let data = rows;
    if data.len() > settings.max_rows {
        return Err(XmlError::TooManyRows {
            limit: settings.max_rows,
        });
    }

    let columns: Vec<String> = header
        .cells
        .iter()
        .map(|c| c.value.trim().to_string())
        .collect();
    let mut preview = XmlPreview {
        sheet_name: sheet.name,
        columns: columns.clone(),
        total_rows: data.len(),
        records: Vec::new(),
        errors: Vec::new(),
        warnings: sheet.warnings,
        income_total_i64: 0,
        expense_total_i64: 0,
    };

    // Hlavička: prvý riadok. Prázdna aj nepoužiteľná (chýba povinné pole,
    // duplicitné pole, `Suma`+`Výber` naraz) je tá istá menovitá chyba —
    // import nemá čo mapovať, a dôvod píše detail.
    let plan = if columns.iter().all(String::is_empty) {
        preview.errors.push(XmlRowError {
            row_no: header.row_no,
            code: "xml_no_header",
            detail: "prvý riadok hároku je prázdny — import nemá čo mapovať (doc 1019 §6)"
                .to_string(),
        });
        return Ok(preview);
    } else {
        match map_columns(&columns, None) {
            Ok(plan) => plan,
            Err(e) => {
                preview.errors.push(XmlRowError {
                    row_no: header.row_no,
                    code: "xml_no_header",
                    detail: format!("prvý riadok nie je použiteľná hlavička: {e}"),
                });
                return Ok(preview);
            }
        }
    };
    preview.warnings.extend(plan.warnings);
    let col = |f: Field| plan.fields.iter().find(|(_, fl)| *fl == f).map(|(i, _)| *i);

    for row in &data {
        // 1. dátum — povinný
        let date_index = col(Field::Date);
        let date_label = column_label(&columns, date_index);
        let (year, month, day) = match cell_date(
            cell_at(row, date_index),
            settings,
            row.row_no,
            &date_label,
            &mut preview.warnings,
        ) {
            Ok(value) => value,
            Err((code, detail)) => {
                preview.errors.push(XmlRowError {
                    row_no: row.row_no,
                    code,
                    detail,
                });
                continue;
            }
        };

        // 2. kategória — povinná (rovnako ako CSV rez)
        let cat_index = col(Field::Category);
        let cat_raw = cell_text(
            cell_at(row, cat_index),
            row.row_no,
            &column_label(&columns, cat_index),
            &mut preview.warnings,
        );
        let category_path: Vec<String> = cat_raw
            .split(':')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        if category_path.is_empty() {
            preview.errors.push(XmlRowError {
                row_no: row.row_no,
                code: "xml_missing_category",
                detail: "kategória je povinná (doc 1019 §6)".to_string(),
            });
            continue;
        }

        // 3. suma — kanonické znamienko (príjem kladný, výdaj záporný)
        let amount = if let Some(index) = col(Field::Amount) {
            let label = column_label(&columns, Some(index));
            match cell_amount(
                cell_at(row, Some(index)),
                settings,
                row.row_no,
                &label,
                &mut preview.warnings,
            ) {
                Ok(value) => value,
                Err((code, detail)) => {
                    preview.errors.push(XmlRowError {
                        row_no: row.row_no,
                        code,
                        detail,
                    });
                    continue;
                }
            }
        } else {
            let w_index = col(Field::Withdrawal);
            let d_index = col(Field::Deposit);
            let w_cell = cell_at(row, w_index);
            let d_cell = cell_at(row, d_index);
            let w_filled = w_cell.is_some_and(|c| !c.value.trim().is_empty());
            let d_filled = d_cell.is_some_and(|c| !c.value.trim().is_empty());
            if w_filled && d_filled {
                preview.errors.push(XmlRowError {
                    row_no: row.row_no,
                    code: "xml_row_conflict",
                    detail: "riadok má vyplnený `Výber` aj `Vklad` naraz".to_string(),
                });
                continue;
            }
            let (index, cell, sign, name) = if w_filled {
                (w_index, w_cell, -1i64, "Výber")
            } else if d_filled {
                (d_index, d_cell, 1i64, "Vklad")
            } else {
                preview.errors.push(XmlRowError {
                    row_no: row.row_no,
                    code: "xml_amount_empty",
                    detail: "riadok nemá ani `Výber` ani `Vklad`".to_string(),
                });
                continue;
            };
            match cell_amount(
                cell,
                settings,
                row.row_no,
                &column_label(&columns, index),
                &mut preview.warnings,
            ) {
                // kanon: `Výber` kladná hodnota → záporný, `Vklad` → kladný.
                // `abs()` je bezpečný: parse_amount_i64 nikdy nevráti i64::MIN
                // (najväčšia magnitúda je i64::MAX, inak `xml_bad_amount`).
                Ok(value) => sign * value.abs(),
                Err((code, detail)) => {
                    preview.errors.push(XmlRowError {
                        row_no: row.row_no,
                        code,
                        detail: format!("{name}: {detail}"),
                    });
                    continue;
                }
            }
        };

        preview.records.push(PreviewRow {
            row_no: row.row_no,
            year,
            month,
            day,
            amount_i64: amount,
            category_path,
            payee: cell_text(
                cell_at(row, col(Field::Payee)),
                row.row_no,
                &column_label(&columns, col(Field::Payee)),
                &mut preview.warnings,
            ),
            notes: cell_text(
                cell_at(row, col(Field::Notes)),
                row.row_no,
                &column_label(&columns, col(Field::Notes)),
                &mut preview.warnings,
            ),
            number: cell_text(
                cell_at(row, col(Field::Number)),
                row.row_no,
                &column_label(&columns, col(Field::Number)),
                &mut preview.warnings,
            ),
            tags: cell_text(
                cell_at(row, col(Field::Tags)),
                row.row_no,
                &column_label(&columns, col(Field::Tags)),
                &mut preview.warnings,
            ),
        });
        if amount >= 0 {
            add_total(&mut preview.income_total_i64, amount, &mut preview.warnings);
        } else {
            add_total(
                &mut preview.expense_total_i64,
                amount,
                &mut preview.warnings,
            );
        }
    }

    Ok(preview)
}
