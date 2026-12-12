//! **WI 228 (F19, D-138):** OFX import — **parser + náhľad (preview) bez
//! zápisu**. Podklad: doc 1019 §6 (OFX 1.x SGML a OFX 2.x XML). Kód MMEX sa
//! pri tom **nečítal** (clean-room, D-104) — OFX je verejná špecifikácia
//! (ofx.net) a parser je **ručný tokenizátor**: žiadna XML knižnica, žiadna
//! nová závislosť.
//!
//! # Čo tento rez **je** a čo **nie**
//!
//! Je to **náhľad, nie importér**. Žiadny append do ledgeru, žiadne `fin_*`,
//! žiadne REST route, žiadne migrácie (D-100), žiadne ID-rezolvovanie účtov
//! ani dedup voči knihe — to je až F19d. Preview parsovaním ukáže, čo import
//! urobí (počet záznamov, sumy, menu, chyby); rozhodnutie o západe padne až
//! s ďalšou kartou.
//!
//! # Rozhodnutia tohto rezu (doslovne na karte WI 228)
//!
//! - **Dva tvary jedného formátu.** OFX 1.x = hlavička `KLUC:hodnota` a SGML
//!   strom s **nepouzavieranými** značkami (`<TAG>hodnota`, hodnota až po
//!   ďalší `<`). OFX 2.x = XML (`<?xml …?>` alebo `<OFX …>`, hodnoty
//!   `<TAG>hodnota</TAG>`). Detekcia je **len** z prvej neprázdnej riadky:
//!   začína `OFXHEADER:` → [`OfxFormat::Sgml`], inak musí začínať `<?xml`
//!   alebo `<OFX` (veľkosť písmen nerozhoduje), inak menovitá `ofx_not_ofx`.
//!   Žiadna detekcia „skús a uvidíš“ — tvar súboru je to, čo súbor píše.
//! - **Plochý tok značiek, nie strom.** SGML kontajnery sa nikdy neuzavierajú,
//!   takže strom držať nedokážeme a ani nepotrebujeme: tokenizátor vydá
//!   `(značka, uzavieranie, hodnota až po ďalšiu značku)` a hranicu záznamu
//!   určuje ďalší `<STMTTRN`, `<LEDGERBAL`, `</STMTTRN>` alebo koniec vstupu.
//!   Práve preto parser prežije SGML bez uzavieracích značiek aj XML s nimi.
//! - **Uzavreté message sety.** Podporovaný je `BANKMSGSRSV1`/`BANKMSGSRSV2`
//!   (bankové transakcie). `SIGNONMSGSRSV1` je protokolové rámovanie, nie
//!   transakcie — ticho sa preskočí. Každý iný message set (`SECMFMSGSRSV1`,
//!   `CREDITCARDMSGSRSV1`, …) je varovanie `ofx_unsupported_msgset`, ktoré
//!   menuje značku; jeho obsah sa nespracúva, bankové transakcie v tom istom
//!   súbore áno.
//! - **Dátum OFX:** `YYYYMMDD[HHMMSS][.sss][TZ]`, kde TZ je `Z`, `-0500` alebo
//!   `[+0:EST]`. Podstatné sú **rok, mesiac, deň** — hodiny aj časové pásmo sa
//!   **ignorujú** (preview pracuje s dňom, nie s okamihom; posun pásma by
//!   menil dátum, a to je rozhodnutie pre F19d, nie pre náhľad). Zvyšok za
//!   dátumom sa len overí, že má tvar času/zlomku/pásma — prebytok, ktorému
//!   nerozumieme, je chyba. Chýbajúci alebo zlý `DTSTART` je chyba záznamu
//!   `ofx_bad_date` (dátum je povinný; OFX ho píše pri každej transakcii).
//! - **Peniaze:** i64 minor units, **nikdy f64** (D-35/D-68). Suma sa parsuje
//!   zdieľaným `parse_amount_i64` z [`finance_csv`](super::finance_csv),
//!   desatinný znak je parameter (`decimal_sep`, default `.` — OFX má vždy
//!   bodku). Počet desatinných miest je **nastaviteľná mierka
//!   `currency_scale`** (0..=4, default 2, D-135) — **nikdy nie natvrdo 2**;
//!   mimo rozsahu menovitá `ofx_bad_scale`. **Nulová aj záporná suma sú
//!   platné hodnoty** (D-135): nula sa len nespočíta, záporná ide do výdajov.
//!   Chýbajúci `TRNAMT` je `ofx_missing_amount`.
//! - **Mierka je nastavenie volajúceho, nie súboru.** Viac `STMTRS` v súbore
//!   sa spracuje **všetok** do jedného zoznamu záznamov a všetky sa parsujú
//!   tou istou mierkou. Líšia sa `CURSYM` medzi `STMTRS`, varujeme
//!   `ofx_multi_currency` (menuje obe meny) — preklad kurzom nie je úloha
//!   náhľadu.
//! - **FITID dedup:** duplicitný `FITID` v **tom istom súbore** je varovanie
//!   `ofx_duplicate_fitid`, ktoré menuje FITID; **oba záznamy ostávajú** v
//!   náhľade, lebo o zmysluplnosti duplikátu rozhoduje človek. Dedup voči
//!   knihe (porovnanie s tým, čo už importované je) rieši až **F19d** —
//!   náhľad nemá prístup k úložni. Chýbajúci (alebo prázdny) `FITID` je chyba
//!   záznamu `ofx_missing_fitid`, lebo bez neho nemá F19d čo deduplikovať.
//! - **Textové polia:** `NAME` a `MEMO` idú do náhľadu doslovne. `PAYEE` sa
//!   prečíta, ale do `OfxRecord` v tomto reze **nepatrí** (štruktúru fixuje
//!   karta) — prázdne `NAME` **neprepisujeme** hodnotou `PAYEE`, náhľad píše
//!   to, čo píše ktoré pole. Posledný výskyt tagu v zázname platí.
//! - **Entity:** `&amp;`, `&lt;`, `&gt;`, `&quot;`, `&apos;` a číselné
//!   referencie sa rozbalia (bankové `NAME` bežne obsahujú `&`). Neznáma
//!   entita ostáva tak, ako ju napísal súbor — nedohadujeme sa.
//! - **Účtová suma (`LEDGERBAL > BALAMT`):** parsuje sa tým istým parserom
//!   sumy; neplatná je varovanie `ofx_bad_ledger_balance` (nie chyba — suma
//!   súboru nie je dôvod zahodiť transakcie). Viac `STMTRS`: platí **posledná**
//!   prečítaná hodnota, neplatná ju neprepíše.
//! - **Kódovanie:** vstup MUSÍ byť UTF-8 (BOM sa strpýva, CRLF sa toleruje).
//!   OFX 1.x hlavička vie deklarovať `ENCODING:UCS-2` a pod. — preklad
//!   kódovania je samostatné rozhodnutie, preto pri neplatných UTF-8 bajtoch
//!   menovitá `ofx_not_utf8` a **žiadne tiché lossy nahradenie**.
//! - **Dopyt záznamov:** `max_records` parameter (default 100 000) →
//!   `ofx_too_many_records`. Stráž ide počas streamovania, takže súbor s
//!   viac `STMTTRN` nad limit padá aj keby boli niektoré neplatné.
//!
//! Chyby sú menovité (D-64). Per-záznamové zlyhania (zlý dátum, suma,
//! chýbajúci FITID) **neukončujú** náhľad — zbierajú sa do `errors` s číslom
//! záznamu, **neobjavia sa** v `records` a **nesčítavajú sa** do súčtov;
//! štrukturálne zlyhanie (kódovanie, tvar súboru, mierka, strop) áno.

use serde::Serialize;
use std::borrow::Cow;
use std::collections::HashSet;

use crate::modules::finance_csv::{parse_amount_i64, AmountError, MAX_CURRENCY_SCALE};

/// Defaultný strop počtu záznamov náhľadu OFX (rozhodnutie karty WI 228).
pub const DEFAULT_MAX_OFX_RECORDS: usize = 100_000;

/// Fyzický tvar súboru — zistený z prvej riadky, nie hádaný.
#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "UPPERCASE")]
pub enum OfxFormat {
    /// OFX 1.x: hlavička `KLUC:hodnota` a SGML so značkami bez uzavierania.
    Sgml,
    /// OFX 2.x: XML dokument, hodnoty `<TAG>hodnota</TAG>`.
    Xml,
}

impl OfxFormat {
    /// Kanonický názov tvaru pre textové výstupy a varovania.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sgml => "SGML",
            Self::Xml => "XML",
        }
    }
}

/// Nastavenia náhľadu OFX (ekvivalent MMEX OFX importných nastavení,
/// doc 1019 §6).
#[derive(Debug, Clone)]
pub struct OfxSettings {
    /// Počet desatinných miest meny (D-135: mierka **nie je** tichá konštanta;
    /// rozsah 0..=4, default 2, mimo neho menovitá `ofx_bad_scale`).
    pub currency_scale: usize,
    /// Desatinný znak (default `.`); grupovací je ten druhý z `,`/`.`.
    pub decimal_sep: char,
    /// Strop počtu záznamov náhľadu.
    pub max_records: usize,
}

impl OfxSettings {
    /// Validácia nastavení; momentálne mierka meny (D-135) — rovnaký vzor
    /// ako `CsvSettings::validate` / `QifSettings::validate`, rovnaký strop
    /// [`MAX_CURRENCY_SCALE`].
    pub fn validate(&self) -> Result<(), OfxError> {
        if self.currency_scale > MAX_CURRENCY_SCALE {
            return Err(OfxError::BadScale {
                value: self.currency_scale,
            });
        }
        Ok(())
    }
}

impl Default for OfxSettings {
    fn default() -> Self {
        Self {
            currency_scale: 2,
            decimal_sep: '.',
            max_records: DEFAULT_MAX_OFX_RECORDS,
        }
    }
}

/// Menovité štrukturálne chyby parsera (D-64). Názvy variantov **sú**
/// súčasťou chybového kódu (`ofx_*`): testy aj volajúci porovnávajú kód,
/// preto sa varianty nepremenovávať.
#[derive(Debug, PartialEq, Eq)]
pub enum OfxError {
    /// Prvá riadka nie je `OFXHEADER:` a text nezačína `<?xml` / `<OFX`.
    NotOfx,
    /// Mierka meny mimo rozsahu 0..=4 (D-135).
    BadScale { value: usize },
    /// Prekročený strop počtu záznamov.
    TooManyRecords { limit: usize },
    /// Prázdny vstup (ani hlavička, ani značka).
    Empty,
    /// Vstup nie je platný UTF-8 — deklarované kódovanie sa neprepráva.
    NotUtf8,
}

impl std::fmt::Display for OfxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotOfx => write!(
                f,
                "ofx_not_ofx: prvá riadka nezačína `OFXHEADER:` a text nezačína `<?xml` ani `<OFX`"
            ),
            Self::BadScale { value } => write!(
                f,
                "ofx_bad_scale: mierka meny {value} je mimo rozsahu 0..=4 (D-135)"
            ),
            Self::TooManyRecords { limit } => write!(
                f,
                "ofx_too_many_records: viac záznamov ako limit {limit}"
            ),
            Self::Empty => write!(f, "ofx_empty: prázdny vstup"),
            Self::NotUtf8 => write!(
                f,
                "ofx_not_utf8: vstup nie je platný UTF-8 (preklad kódovania je samostatné rozhodnutie — WI 228)"
            ),
        }
    }
}

impl std::error::Error for OfxError {}

/// Jedna banková transakcia náhľadu — kanonické hodnoty, žiadne ID
/// (rezolvovanie účtu a dedup voči knihe je F19d).
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct OfxRecord {
    /// Poradie transakcie v súbore, 1-based; počítajú sa aj neplatné
    /// (`total_records` = ich súčet).
    pub record_no: usize,
    pub year: i64,
    pub month: u32,
    pub day: u32,
    /// i64 minor units; kladná = príjem, záporná = výdaj, nula je platná.
    pub amount_i64: i64,
    /// `TRNTYPE` doslovne — OFX ho definuje voľne (`CREDIT`, `DEBIT`,
    /// `OTHER`, …) a banky píšu vlastné hodnoty, preto sa nevaliduje.
    pub trntype: String,
    /// `FITID` — kľúč dedupu; povinný práve preto (F19d).
    pub fitid: String,
    /// `NAME` doslovne (po rozbalení entít).
    pub name: String,
    /// `MEMO` doslovne (po rozbalení entít).
    pub memo: String,
}

/// Chyba jedného záznamu náhľadu (poradie záznamu + menovitý kód).
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct OfxRowError {
    pub record_no: usize,
    pub code: &'static str,
    pub detail: String,
}

/// Výsledok náhľadu: čo import urobí, bez zápisu.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct OfxPreview {
    /// Tvar súboru, ktorý parser rozlíšil.
    pub format: OfxFormat,
    /// `CURSYM`/`CURDEF` prvého `STMTRS`; `None` = súbor menu nedeklaruje.
    pub currency: Option<String>,
    /// Počet `STMTTRN` blokov v súbore (platných aj chybných).
    pub total_records: usize,
    /// Iba platné záznamy, v poradí súboru.
    pub records: Vec<OfxRecord>,
    pub errors: Vec<OfxRowError>,
    pub warnings: Vec<String>,
    /// Súčet kladných (aj nulových) kanonických sum (i64 minor units).
    pub income_total_i64: i64,
    /// Súčet záporných kanonických sum (i64 minor units, záporné číslo).
    pub expense_total_i64: i64,
    /// `LEDGERBAL > BALAMT` — posledná prečítaná platná hodnota súboru.
    pub ledger_balance_i64: Option<i64>,
}

// --- tokenizátor ----------------------------------------------------------

/// Jeden prvok plochého toku: názov značky, či ide o uzavieraciu značku a
/// text medzi touto značkou a ďalšou (orezaný). Samouzavretá `<TAG/>` má
/// hodnotu prázdnu — presne to SGML/XML znamená.
#[derive(Debug)]
struct Item<'a> {
    name: &'a str,
    closing: bool,
    value: Cow<'a, str>,
}

/// Nájdená otváracie/uzavieracia značka v reťazci, ktorý začína hneď za `<`.
struct Tag<'a> {
    name: &'a str,
    closing: bool,
    self_closing: bool,
    /// Offset hneď za `>` (v reťazci za `<`).
    end: usize,
}

/// Prečítaj názov značky a preskoč atribúty až po `>`. Názov značky je
/// alfanumerický plus `_ - . :` (namespace prefix v XML). Atribúty sa
/// rešpektujú v úvodzovkách, aby `>` v hodnote atribútu značku neuzavrelo
/// (namespace `xmlns="http://ofx.net/…"` je bežný).
fn read_tag(after: &str) -> Option<Tag<'_>> {
    let closing = after.starts_with('/');
    let name_start = usize::from(closing);
    let mut name_end = name_start;
    for (i, c) in after[name_start..].char_indices() {
        if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':') {
            name_end = name_start + i + c.len_utf8();
        } else {
            break;
        }
    }
    if name_end == name_start {
        return None; // osamotené `<` alebo `<3` — nie je to značka
    }
    let name = &after[name_start..name_end];
    let mut quote: Option<char> = None;
    for (i, c) in after[name_end..].char_indices() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None => match c {
                '"' | '\'' => quote = Some(c),
                '>' => {
                    let head = &after[name_end..name_end + i];
                    return Some(Tag {
                        name,
                        closing,
                        self_closing: head.trim_end().ends_with('/'),
                        end: name_end + i + 1,
                    });
                }
                _ => {}
            },
        }
    }
    None // neuzavretá značka: zvyšok vstupu nie je značka
}

/// Plochý tokenizátor SGML aj XML. Vynecháva XML deklaráciu a spracovacie
/// inštrukcie (`<?…?>`) aj komentáre a deklarácie (`<!…>`); text pred prvou
/// značkou (SGML hlavička `KLUC:hodnota`) sa ignoruje, lebo OFX dáta sú
/// výhradne v značkách.
fn tokenize(text: &str) -> Vec<Item<'_>> {
    let mut items: Vec<Item<'_>> = Vec::new();
    let mut rest = text;
    while let Some(lt) = rest.find('<') {
        let after = &rest[lt + 1..];
        if after.starts_with('?') {
            // `<?xml …?>` a `<?processing …?>`
            match after.find("?>") {
                Some(end) => rest = &after[end + 2..],
                None => rest = after,
            }
            continue;
        }
        if after.starts_with('!') {
            // komentár `<!-- … -->`, DOCTYPE a CDATA: končia na `>` (komentár
            // hľadáme na `-->`, aby `>` vnútri komentára neposunul parser).
            let skip = if after.starts_with("!--") {
                after.find("-->").map(|e| e + 3)
            } else {
                after.find('>').map(|e| e + 1)
            };
            rest = match skip {
                Some(end) => &after[end..],
                None => after,
            };
            continue;
        }
        let Some(tag) = read_tag(after) else {
            // `<` bez značky: posuň sa o jeden znak a hľadaj ďalej
            rest = after;
            continue;
        };
        let tail = &after[tag.end..];
        let value_end = tail.find('<').unwrap_or(tail.len());
        let value: Cow<'_, str> = if tag.self_closing {
            Cow::Borrowed("")
        } else {
            decode_entities(tail[..value_end].trim())
        };
        items.push(Item {
            name: tag.name,
            closing: tag.closing,
            value,
        });
        rest = &tail[value_end..];
    }
    items
}

/// Rozbalí päť XML entít a číselné referencie (`&#65;`, `&#x41;`). Bankové
/// `NAME` bežne escapujú `&` a náhľad má ukázať to, čo človek vidí v banke.
/// Neznáma entita ostáva nedotknutá — nedohadujeme sa k nej.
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
            // entita je krátka; dlhší text medzi `&` a `;` nie je entita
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

// --- dátum OFX ------------------------------------------------------------

/// Počet dní v mesiaci (vpriestupný rok rozlišujeme — zlý dátum má padnúť,
/// nie sa ticho posunúť).
fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Dátum OFX: `YYYYMMDD[HHMMSS][.sss][TZ]`, kde TZ je `Z`, `±HHMM` alebo
/// `[±H:EST]`. Podstatné sú rok/mesiac/deň — **hodiny aj časové pásmo sa
/// ignorujú** (rozhodnutie karty: náhľad pracuje s dňom; posun pásma by
/// zmenil dátum a to je rozhodnutie pre F19d). Zvyšok sa overí, že má tvar
/// času / zlomku / pásma; prebytok, ktorému nerozumieme, je chyba.
/// Detail chyby je text pre `OfxRowError`.
fn parse_ofx_date(value: &str) -> Result<(i64, u32, u32), String> {
    let bad = |why: String| format!("`{value}` — {why}");
    let t = value.trim();
    if t.len() < 8 {
        return Err(bad("je kratší ako 8 číslic masky `YYYYMMDD`".to_string()));
    }
    let head = &t[..8];
    if !head.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad(
            "prvých 8 znakov nie sú číslice masky `YYYYMMDD`".to_string()
        ));
    }
    let year: i64 = head[..4]
        .parse()
        .map_err(|_| bad("rok je mimo rozsahu".to_string()))?;
    let month: u32 = head[4..6]
        .parse()
        .map_err(|_| bad("mesiac je mimo rozsahu".to_string()))?;
    let day: u32 = head[6..8]
        .parse()
        .map_err(|_| bad("deň je mimo rozsahu".to_string()))?;

    // voliteľné časti: čas (ignorujeme), zlomok sekundy, časové pásmo
    let mut rest = &t[8..];
    let time = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    rest = &rest[time..];
    if let Some(frac) = rest.strip_prefix('.') {
        let digits = frac.bytes().take_while(|b| b.is_ascii_digit()).count();
        rest = &frac[digits..];
    }
    if !rest.is_empty() {
        if rest == "Z" || rest == "z" {
            rest = "";
        } else if let Some(bracket) = rest.strip_prefix('[') {
            match bracket.find(']') {
                Some(end) => rest = &bracket[end + 1..],
                None => {
                    return Err(bad(
                        "časové pásmo v hranatých zátvorkách neuzavreté".to_string()
                    ))
                }
            }
        } else if rest.starts_with('+') || rest.starts_with('-') {
            let digits = rest[1..].bytes().take_while(|b| b.is_ascii_digit()).count();
            if digits == 0 || digits > 4 {
                return Err(bad("posun časového pásma nie je `±HHMM`".to_string()));
            }
            rest = &rest[1 + digits..];
        }
        if !rest.is_empty() {
            return Err(bad(format!("neporozumený prebytok `{rest}` za dátumom")));
        }
    }

    if !(1..=12).contains(&month) {
        return Err(bad(format!("mesiac {month} je mimo 1..12")));
    }
    if day < 1 || day > days_in_month(year, month) {
        return Err(bad(format!(
            "deň {day} je mimo rozsahu mesiaca {month:02}/{year:04} (vrátane priestupného roku)"
        )));
    }
    if year < 1 {
        return Err(bad("rok musí byť kladný".to_string()));
    }
    Ok((year, month, day))
}

// --- spracovanie tokenov --------------------------------------------------

/// Menovitý kód per-záznamovej chyby sumy (rovnaká mapa ako CSV a QIF rez).
fn amount_code(error: &AmountError) -> &'static str {
    match error {
        AmountError::Empty => "ofx_amount_empty",
        AmountError::Grouping => "ofx_amount_grouping",
        AmountError::Precision => "ofx_amount_precision",
        AmountError::Overflow => "ofx_amount_overflow",
    }
}

/// Značka message setu: `BANKMSGSRSV1`, `SECMFMSGSRSV1`, `SIGNONMSGSRSV1`, …
/// Tokenizátor uzavierajúcu značku `</BANKMSGSRSV1>` oreže na názov, preto
/// stačí koncovka.
fn is_msgset(upper: &str) -> bool {
    upper.ends_with("MSGSRSV1") || upper.ends_with("MSGSRSV2")
}

/// Sign-on message set je protokolové rámovanie, nie transakcie — nepatrí
/// medzi nepodporené message sety (varovať pri ňom by bol šum v každom súbore).
fn is_signon(upper: &str) -> bool {
    upper.starts_with("SIGNONMSGSRSV")
}

/// Rozpracovaná transakcia pred dokončením. Hodnoty sú reťazce tak, ako ich
/// napísal súbor; validácia patrí `finish_trn` (jeden záznam = jedna pravda
/// o tom, prečo neplatí).
#[derive(Debug, Default)]
struct PendingTrn {
    record_no: usize,
    trntype: String,
    dtstart: Option<String>,
    trnamt: Option<String>,
    fitid: Option<String>,
    name: String,
    memo: String,
    /// `CURRENCY > CURSYM` transakcie; liguje sa len na varovanie,
    /// preklad kurzom rieši až F19d.
    currency: Option<String>,
}

/// Sčítací stav jedného priechodu tokenmi. Drží to, čo sa mení počas parsovania,
/// aby si metódy neposielali sedem argumentov.
struct Run<'a> {
    settings: &'a OfxSettings,
    preview: OfxPreview,
    /// FITIDy platných záznamov — dedup **v rámci súboru** (voči knihe F19d).
    seen_fitids: HashSet<String>,
    /// `true` vnútri `BANKMSGSRSV1`/`2`; mimo neho sa transakcie nesberajú.
    bank_msgset: bool,
    /// Poradie práve spracovávaného `STMTRS` (1-based), pre text varovania.
    stmt_no: usize,
    /// Menu deklarovaná týmto `STMTRS` (pre `ofx_multi_currency`).
    stmt_currency: Option<String>,
    pending: Option<PendingTrn>,
}

impl<'a> Run<'a> {
    fn new(settings: &'a OfxSettings, format: OfxFormat) -> Self {
        Self {
            settings,
            preview: OfxPreview {
                format,
                currency: None,
                total_records: 0,
                records: Vec::new(),
                errors: Vec::new(),
                warnings: Vec::new(),
                income_total_i64: 0,
                expense_total_i64: 0,
                ledger_balance_i64: None,
            },
            seen_fitids: HashSet::new(),
            bank_msgset: false,
            stmt_no: 0,
            stmt_currency: None,
            pending: None,
        }
    }

    /// Jeden token. `name` sa porovnáva bez ohľadu na veľkosť písmen (SGML je
    /// case-insensitive a niektoré writeri píšu `<StmtTrn>`).
    fn apply(&mut self, item: &Item<'_>) -> Result<(), OfxError> {
        let upper = item.name.to_ascii_uppercase();
        if item.closing {
            if is_msgset(&upper) {
                self.bank_msgset = false;
            } else if matches!(
                upper.as_str(),
                "STMTTRN" | "STMTRS" | "BANKTRANLIST" | "LEDGERBAL"
            ) {
                self.finish_trn();
            }
            return Ok(());
        }
        if is_msgset(&upper) {
            self.finish_trn();
            self.bank_msgset = matches!(upper.as_str(), "BANKMSGSRSV1" | "BANKMSGSRSV2");
            if !self.bank_msgset && !is_signon(&upper) {
                self.preview.warnings.push(format!(
                    "ofx_unsupported_msgset: message set `{}` nepodporujeme — jeho transakcie sa \
                     nespracúvajú (WI 228 je uzavreté na bankové transakcie)",
                    item.name
                ));
            }
            return Ok(());
        }
        if !self.bank_msgset {
            return Ok(());
        }
        match upper.as_str() {
            "STMTRS" => {
                self.finish_trn();
                self.stmt_no += 1;
                self.stmt_currency = None;
            }
            "STMTTRN" => self.start_trn()?,
            // hranice transakcie bez uzavieracej značky (SGML)
            "BANKTRANLIST" | "LEDGERBAL" => self.finish_trn(),
            // `CURDEF` môže byť ploché (`<CURDEF>USD`) alebo hniezdené
            // (`<CURDEF><CURSYM>USD`); mimo transakcie je to vždy statementová menu
            "CURDEF" | "CURSYM" if self.pending.is_none() => {
                self.set_statement_currency(&item.value);
            }
            "BALAMT" => self.set_ledger_balance(&item.value),
            _ => {
                if let Some(trn) = self.pending.as_mut() {
                    set_trn_field(trn, &upper, &item.value);
                }
            }
        }
        Ok(())
    }

    /// Uzatvorí predchádzajúcu transakciu a začne novú. Strop záznamov strážime
    /// tu, teda počas streamovania — súbor nad limitom padá skôr, než narastie.
    fn start_trn(&mut self) -> Result<(), OfxError> {
        self.finish_trn();
        self.preview.total_records += 1;
        if self.preview.total_records > self.settings.max_records {
            return Err(OfxError::TooManyRecords {
                limit: self.settings.max_records,
            });
        }
        self.pending = Some(PendingTrn {
            record_no: self.preview.total_records,
            ..Default::default()
        });
        Ok(())
    }

    /// Platné `CURSYM`/`CURDEF` tohto `STMTRS`. Prvá deklarácia súboru patrí do
    /// `preview.currency`; odlišná menu ďalšieho `STMTRS` je varovanie, nie
    /// chyba — mierka je nastavenie volajúceho, nie súboru (D-135).
    fn set_statement_currency(&mut self, sym: &str) {
        if sym.is_empty() {
            return;
        }
        self.stmt_currency = Some(sym.to_string());
        match self.preview.currency.clone() {
            None => self.preview.currency = Some(sym.to_string()),
            Some(first) if first != sym => self.preview.warnings.push(format!(
                "ofx_multi_currency: STMTRS {} deklaruje menu `{sym}`, súbor už uvádza `{first}` — \
                 všetky záznamy sa parsujú tou istou mierkou (mierka je nastavenie volajúceho, \
                 nie súboru; preklad kurzom rieši až F19d)",
                self.stmt_no
            )),
            Some(_) => {}
        }
    }

    /// `LEDGERBAL > BALAMT` — suma súboru, nie záznamu: neplatná je varovanie.
    /// Viac `STMTRS`: platí posledná prečítaná platná hodnota.
    fn set_ledger_balance(&mut self, raw: &str) {
        if raw.is_empty() {
            return; // `<BALAMT/>` = žiadna informácia, nie chyba
        }
        match parse_amount_i64(raw, self.settings.decimal_sep, self.settings.currency_scale) {
            Ok(value) => self.preview.ledger_balance_i64 = Some(value),
            Err(e) => self.preview.warnings.push(format!(
                "ofx_bad_ledger_balance: `BALAMT` {raw} — {}",
                amount_code(&e)
            )),
        }
    }

    /// Uzatvorí transakciu: validácia → záznam, alebo chyba záznamu.
    /// Poradie kontroly je dátum, suma, FITID; prvé zlyhanie záznam ukončí.
    fn finish_trn(&mut self) {
        let Some(trn) = self.pending.take() else {
            return;
        };
        let record_no = trn.record_no;
        let row_error = |code: &'static str, detail: String| OfxRowError {
            record_no,
            code,
            detail,
        };

        // 1. dátum — povinný, chýbajúci aj zlý má ten istý kód (rozhodnutie karty)
        let Some(raw_date) = trn.dtstart.as_deref() else {
            self.preview.errors.push(row_error(
                "ofx_bad_date",
                "záznam neobsahuje `DTSTART` — dátum je povinný".to_string(),
            ));
            return;
        };
        let (year, month, day) = match parse_ofx_date(raw_date) {
            Ok(date) => date,
            Err(detail) => {
                self.preview.errors.push(row_error("ofx_bad_date", detail));
                return;
            }
        };

        // 2. suma — nulová aj záporná sú platné (D-135)
        let Some(raw_amount) = trn.trnamt.as_deref() else {
            self.preview.errors.push(row_error(
                "ofx_missing_amount",
                "záznam neobsahuje `TRNAMT` — suma je povinná".to_string(),
            ));
            return;
        };
        let amount_i64 = match parse_amount_i64(
            raw_amount,
            self.settings.decimal_sep,
            self.settings.currency_scale,
        ) {
            Ok(value) => value,
            Err(e) => {
                self.preview.errors.push(row_error(
                    amount_code(&e),
                    format!("`TRNAMT` {raw_amount}: {e}"),
                ));
                return;
            }
        };

        // 3. menu transakcie: iná ako statementová menu = varovanie (F19d prekladá)
        if let Some(sym) = trn.currency.as_deref() {
            let declared = self
                .stmt_currency
                .as_deref()
                .or(self.preview.currency.as_deref());
            if let Some(account) = declared {
                if account != sym {
                    self.preview.warnings.push(format!(
                        "ofx_transaction_currency_ignored: záznam {record_no} deklaruje menu `{sym}`, \
                         účet má `{account}` — kurz sa v náhľade nepoužíva (F19d)",
                    ));
                }
            }
        }

        // 4. FITID — kľúč dedupu; bez neho nemá F19d čo porovnávať
        let fitid = trn.fitid.unwrap_or_default();
        if fitid.trim().is_empty() {
            self.preview.errors.push(row_error(
                "ofx_missing_fitid",
                "záznam neobsahuje `FITID` — bez neho nie je čo deduplikovať (F19d)".to_string(),
            ));
            return;
        }
        if !self.seen_fitids.insert(fitid.clone()) {
            self.preview.warnings.push(format!(
                "ofx_duplicate_fitid: FITID `{fitid}` sa opakuje v súbore (záznam {record_no}) — \
                 oba záznamy ostávajú v náhľade, dedup voči knihe rieši až F19d"
            ));
        }

        self.preview.records.push(OfxRecord {
            record_no,
            year,
            month,
            day,
            amount_i64,
            trntype: trn.trntype,
            fitid,
            name: trn.name,
            memo: trn.memo,
        });
        let total = if amount_i64 >= 0 {
            &mut self.preview.income_total_i64
        } else {
            &mut self.preview.expense_total_i64
        };
        add_total(total, amount_i64, &mut self.preview.warnings);
    }
}

/// Sčítanie do súčtu so strážou pretečenia i64. Sčítava sa len z platných
/// záznamov; pretečenie sa nezahladí — pridá varovanie a nasýti súčet.
fn add_total(total: &mut i64, amount: i64, warnings: &mut Vec<String>) {
    match total.checked_add(amount) {
        Some(next) => *total = next,
        None => {
            *total = if amount > 0 { i64::MAX } else { i64::MIN };
            warnings
                .push("ofx_total_overflow: súčet prekročil i64, hodnota je nasýtená".to_string());
        }
    }
}

/// Prepíš pole transakcie. Posledný výskyt tagu platí. Neznáma značka
/// (`SRVRTID`, `BANKACCTTO`, budúce polia špecifikácie) sa ticho ignoruje —
/// čitateľ OFX má ostať tolerantný, chyby robia len povinné polia.
fn set_trn_field(trn: &mut PendingTrn, upper: &str, value: &str) {
    match upper {
        "TRNTYPE" => trn.trntype = value.to_string(),
        "DTSTART" => trn.dtstart = Some(value.to_string()),
        "TRNAMT" => trn.trnamt = Some(value.to_string()),
        "FITID" => trn.fitid = Some(value.to_string()),
        "NAME" => trn.name = value.to_string(),
        "MEMO" => trn.memo = value.to_string(),
        // `PAYEE` sa prečíta, ale do `OfxRecord` v tomto reze nepatrí (štruktúru
        // fixuje karta WI 228) — prázdne `NAME` preto **neprepisujeme** `PAYEE`.
        "PAYEE" => {}
        "CURSYM" => trn.currency = Some(value.to_string()),
        // `CURRATE` je kurz k statementovej mene; náhľad ho nepoužíva (F19d)
        "CURRATE" => {}
        _ => {}
    }
}

/// Detekcia tvaru súboru z prvej neprázdnej riadky (rozhodnutie karty):
/// `OFXHEADER:` → SGML, inak musí byť XML začiatok, inak `ofx_not_ofx`.
fn detect_format(text: &str) -> Result<OfxFormat, OfxError> {
    let first = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .ok_or(OfxError::Empty)?;
    if first.starts_with("OFXHEADER:") {
        return Ok(OfxFormat::Sgml);
    }
    let head = text.trim_start();
    if head
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("<?xml"))
    {
        return Ok(OfxFormat::Xml);
    }
    if head
        .get(..4)
        .is_some_and(|p| p.eq_ignore_ascii_case("<OFX"))
    {
        return Ok(OfxFormat::Xml);
    }
    Err(OfxError::NotOfx)
}

/// Náhľad OFX bez zápisu: detekcia tvaru → plochý tok značiek → message sety
/// → `STMTRS` → `STMTTRN` → validácia záznamov → súčty + varovania.
/// Per-záznamové zlyhania sa zbierajú, neobjavia sa v `records`,
/// nesčítavajú do súčtov a neukončujú náhľad.
pub fn preview_ofx(bytes: &[u8], settings: &OfxSettings) -> Result<OfxPreview, OfxError> {
    settings.validate()?;
    let body = bytes.strip_prefix("\u{feff}".as_bytes()).unwrap_or(bytes);
    let text = std::str::from_utf8(body).map_err(|_| OfxError::NotUtf8)?;
    let format = detect_format(text)?;
    let items = tokenize(text);
    let mut run = Run::new(settings, format);
    for item in &items {
        run.apply(item)?;
    }
    run.finish_trn();
    Ok(run.preview)
}
