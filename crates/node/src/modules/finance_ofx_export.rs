//! **WI 236 (F19, D-140):** export knižných transakcií do **OFX** (SGML 1.x
//! aj XML 2.x) — čisté funkcie bez DB, **náhľad bez zápisu**. Podklad:
//! doc 1019 §6 (OFX). Clean-room D-104: OFX je **verejná špecifikácia**
//! (ofx.net) a kód MMEX sa pri tom **nesmie čítať** — nečítal sa; text sa
//! skladá ručne, bez akejkoľvek knižnice.
//!
//! # Čo tento rez **je** a čo **nie**
//!
//! Je to **generátor textu, nie exportér**. Žiadne `fin_*`, žiadne čítanie z
//! DB, žiadna REST ruta, žiadny zápis na disk, žiadne migrácie (D-100).
//! Volajúci dodá `OfxExportTx` (hodnoty, nie ID) a dostane OFX text +
//! doklad, koľko záznamov napísal, čo preskočil a ktoré záznamy sú chybné.
//!
//! # Kľúčová vlastnosť: round-trip cez náhľad WI 228
//!
//! Export je **reverzný pár** k náhľadu OFX ([`finance_ofx::preview_ofx`],
//! WI 228) — rovnaký vzor ako QIF export (WI 229) voči náhľadu QIF (WI 224)
//! a XML export (WI 234) voči náhľadu XML (WI 230). Nie je to writer, ktorý
//! si vymyslí vlastný dialekt: každú hodnotu, ktorú export tlačí do súboru,
//! **znovu parsujeme tým istým kódom**, ktorým ju bude čítať import:
//!
//! - dátum naformátujeme do DTP a **overíme spätne** zdieľaným
//!   [`parse_date`] (rovnaké rozhodnutie ako `format_date` vo WI 225/229/234)
//!   — export nikdy nevytlačí dátum, ktorý by parser WI 228 odmietol
//!   (mesiac 13, 31. 2., rok mimo masky `YYYY`),
//! - sumu zformátujeme a prepárujeme [`parse_amount_i64`] — export nikdy
//!   nevytlačí sumu, ktorú by parser nečítal (`i64::MIN` má magnitúdu mimo
//!   i64 → chyba riadku `ofx_export_amount_overflow`),
//! - hlavičku, message set aj tvary značklad skladáme tak, ako ich parser
//!   WI 228 **číta**: testy dokazujú round-trip `export_ofx → preview_ofx`
//!   bez jediného varovania (žiadny `ofx_unsupported_msgset`,
//!   `ofx_duplicate_fitid`, `ofx_multi_currency`).
//!
//! # Rozhodnutia tohto rezu (nájdené **sondou** na parseri WI 228)
//!
//! - **Dva tvary jedného formátu, jedna voľba.** `format` je **tá istá**
//!   enumeračná [`OfxFormat`] ako v parseri (nie nová): `Sgml` píše hlavičku
//!   `KLUC:hodnota` a SGML, `Xml` píše `<?xml …?>` + `<OFX xmlns=…>` a
//!   uzavierané značky. Detekcia parsera je z prvej riadky, export ju
//!   rešpektuje presne (`OFXHEADER:` → SGML, `<?xml` → XML).
//! - **Hlavička SGML deklaruje UTF-8, nie USASCII/1252.** Karta navrhovala
//!   `ENCODING:USASCII`/`CHARSET:1252`, ale export pije **UTF-8 bajty**
//!   (mená s diakritikou sú bežné) a parser WI 228 vyžaduje UTF-8 a
//!   **neprepráva** deklarované kódovanie (`ofx_not_utf8`). Deklarovať 1252
//!   a písať UTF-8 by bola lož, ktorú parser neodhalí, ale skutočný
//!   importér by mená zmočil. OFX 1.x hlavička `ENCODING:UTF-8` pripúšťa
//!   (a rovnakú používa aj testovací fix WI 228), preto píšeme
//!   `ENCODING:UTF-8`/`CHARSET:NONE`. Zvyšok hlavičky je po karte:
//!   `OFXHEADER:100`, `DATA:OFXSGML`, `VERSION:102`, `SECURITY:NONE`.
//! - **Jeden message set, žiadne sign-on rámovanie.** Export píše len
//!   `BANKMSGSRSV1` (bankové transakcie — to jediné WI 228 spracúva) a
//!   `STMTTRNRS`/`STATUS` rámovanie, ktoré parser toleruje. `SIGNONMSGSRSV1`
//!   **nepíšeme**: je to protokolové rámovanie s `DTSERVER` — časovou pečatkou,
//!   ktorú by export musel buď vymyslieť, alebo čítať z hodín, a oboje by
//!   rozbilo determinizmus (dva exporty tej istej knihy bajtovo zhodné).
//!   Iný message set (`CREDITCARDMSGSRSV1`, …) by vyvolal
//!   `ofx_unsupported_msgset` — export preto nič ďalšie nepíše.
//! - **DTP maska `YYYYMMDDHHMMSS` s polnocou.** Parser validuje čas a
//!   časové pásmo, ale **ignoruje ich** (náhľad pracuje s dňom) — export
//!   preto píše polnoc a žiadne TZ: nič neklame a nič sa nedá posunúť.
//!   Rok musí byť `1..=9999` (maska `YYYY` je štvormiestna; rok 10000 by
//!   parser čítal po štyroch čísliciach a dátum by sa posunul) → inak chyba
//!   riadku `ofx_export_bad_date`.
//! - **Peniaze:** i64 minor units, **nikdy f64** (D-35/D-68). Text skladá
//!   [`format_amount_i64`] z WI 225 (**použité, nie prepísané**) a **vždy s
//!   bodkou**: OFX má v `TRNAMT`/`BALAMT` desatinnú bodku bez výnimky a
//!   parser WI 228 má `decimal_sep` default `.`. Mierka z nastavenia
//!   (0..=4, D-135, nikdy natvrdo 2; mimo neho menovitá
//!   `ofx_export_bad_scale`).
//! - **TRNTYPE je informatívny, znamienko putuje v `TRNAMT`.** Sonda na
//!   parseri: `amount_i64` prichádza **priamo zo znamienka v `TRNAMT`**
//!   (`-42.50` → `-4250` bez ohľadu na `TRNTYPE`). Export preto píše
//!   sumu **so znamienkom** a `TRNTYPE` dopĺňa schémou
//!   `kladná/nulová → CREDIT`, `záporná → DEBIT`. Nie je to rozpor s OFX:
//!   specifikácia definuje `TRNAMT` ako znamienkovú a `TRNTYPE` ako voľnú
//!   pomôcku; kľúčné je, že round-trip vráti **zhodnú sumu so znamienkom**
//!   a `preview_ofx` `TRNTYPE` nevaliduje.
//! - **FITID deterministický:** `MYHSN-<source_id>`. Je unikátny práve vtedy,
//!   keď sú unikátne `source_id` (čo kniha zaručuje). Ak sa vstupe `source_id`
//!   predsa len opakuje, export **varuje** `ofx_export_duplicate_source_id`
//!   — sonda potvrdila, že parser by nad takým súborom hlásil
//!   `ofx_duplicate_fitid`, a to by bola chyba exportu, nie náhľadu.
//! - **Escaping — SGML ho nemá, XML áno (sonda):**
//!   - XML: escapujeme päť mienovaných entít `&`→`&amp;`, `<`→`&lt;`,
//!     `>`→`&gt;`, `"`→`&quot;`, `'`→`&apos;` — presne tie parser WI 228
//!     rozbaľuje (plus číselné referencie), takže hodnota sa vracia presne.
//!   - SGML: sonda ukázala, že parser **entity rozbaľuje aj v SGML**
//!     (`&amp;` v hodnote sa vráti ako `&`) a `<` v hodnote hodnotu **ticho
//!     oreže** a zvyšok pohltí ako značky — bez chyby aj bez varovania.
//!     SGML nemá žiadny escaping, ktorým by sme to obešli, preto hodnota
//!     obsahujúca `&` alebo `<` je v SGML tvare chyba riadku
//!     `ofx_export_unsafe_value` a záznam sa nezapíše. V XML tvare sa tá
//!     istá hodnota bez problému escapuje — formát rozhoduje.
//! - **Novela/vozvratka v `NAME`/`MEMO` je chyba riadku**
//!   `ofx_export_unsafe_value` v oboch tvaroch. Sonda: parser by novelu
//!   vnútri hodnoty prežil (hodnota ide až po ďalšiu značku), ale `STMTTRN`
//!   je one-line blok a DTP aj konvencia OFX počítajú s jedným riadkom —
//!   viacriadková hodnota by súbor rozhodla pre akéhokoľvek iného čitateľa.
//!   Rovnaké rozhodnutie ako QIF export (WI 229), ktorý nemá escaping vôbec.
//! - **Vodiace / koncové biele znaky** v hodnote sú varovanie
//!   `ofx_export_value_whitespace`: parser WI 228 hodnotu orezáva
//!   (`trim` pred rozbalením entít), takže sa round-trip nevrátia. Export
//!   ich **nezmení** (nie je to jeho pravomoc), len povie, že sa nevrátia.
//! - **Nulová suma je platná hodnota, nie chyba** (D-135): píšeme ju podľa
//!   mierky (`0.00` pri mierke 2) s `TRNTYPE` `CREDIT` a pridáme varovanie
//!   `ofx_export_zero_amount` — rovnaké ako WI 225/229/234.
//! - **Jedna menu, jedna deklarácia.** `CURDEF` píšeme raz na úrovni
//!   `STMTRS` z nastavenia (ISO 4217: presne tri ASCII písmená, inak
//!   menovitá `ofx_export_bad_currency`; default `EUR`). Model exportu má
//!   jednu menu knihy, preto `ofx_multi_currency` parsera nad exportom
//!   **nemôže** vzniknúť — a aj preto nepíšeme druhý `STMTRS`.
//! - **`LEDGERBAL`: `BALAMT` = súčet zapísaných sum, `DTASOF` = posledný
//!   dátum.** Sčítava sa `checked_add`; pretečenie i64 je varovanie
//!   `ofx_export_balance_overflow` a `BALAMT` **nepíšeme vôbec** — nasýtenú
//!   alebo orezanú sumu by export nevyslovil (parser má z prázdneho/žiadneho
//!   `BALAMT` hodnotu `None`, nie chybu). Sonda: parser prázdny
//!   `BANKTRANLIST` prijíma, preto **prázdna kniha** exportuje `BALAMT 0`
//!   (`0.00` pri mierke 2) a round-trip vráti `total_records = 0`,
//!   `ledger_balance_i64 = Some(0)` a žiadne chyby ani varovania.
//! - **Obdobie od–do** (MMEX 1.9.3): `period_from`/`period_to` z nastavenia
//!   filtrujú **inclusive** na oboch koncoch cez [`PeriodBound`] z WI 225 a
//!   zároveň idú do `DTSTART`/`DTEND` bloku `BANKTRANLIST` (parser ich
//!   ignoruje, ale formát ich vyžaduje). Bez nastavenia sa hranice odvodzujú
//!   z min/max dátumu zapísaných záznamov; ak nie je ani obdobie, ani
//!   záznam, hranice **nepíšeme** (prázdny výrok o období je horší ako
//!   žiadny). Záznam mimo okna nie je chyba, je to `skipped`; `from > to`
//!   alebo neplatný dátum hranice je menovitá `ofx_export_bad_period`.
//!   Dátum záznamu sa validuje **pred** filtrom (rovnaké poradie ako
//!   WI 225/229/234), aby poškodený záznam nezmizol ticho len preto, že sa
//!   zoradil mimo okna.
//! - **Determinizmus:** záznamy sú zoradené podľa `(rok, mesiac, deň,
//!   source_id)`; varovania idú v poradí zápisu. Dva exporty tej istej
//!   knihy sú bajtovo zhodné aj keď vstup nedorazí zoradený — export
//!   nepoužíva hodiny ani mapovanie s nedefinovaným poradím.
//!
//! Chyby sú menovité (D-64): štrukturálne (nastavenia, obdobie) ukončujú
//! export, per-záznamové (`ofx_export_bad_date`,
//! `ofx_export_amount_overflow`, `ofx_export_unsafe_value`) sa zbierajú do
//! `errors` a záznam sa nezapíše — jeden zlý záznam nesmie znehodnotiť celý
//! export.

use std::collections::HashSet;

use crate::modules::finance_amount::format_amount_i64;
use crate::modules::finance_csv::{parse_amount_i64, parse_date, DateFormat, MAX_CURRENCY_SCALE};
use crate::modules::finance_csv_export::PeriodBound;
use crate::modules::finance_ofx::OfxFormat;

/// Predpona `FITID` — súbory exportované MYHSN sú takto identifikovateľné
/// aj pri spätnej ceste importom (dedup F19d porovnáva `FITID` doslovne).
const FITID_PREFIX: &str = "MYHSN";

/// Desatinný znak `TRNAMT`/`BALAMT` — OFX má **vždy** bodku (rozhodnutie
/// WI 228: `decimal_sep` je nastavenie volajúceho čitateľa, nie súboru;
/// export preto píše kanonickú bodku a round-trip test zrkadlí `OfxSettings`
/// s `decimal_sep = '.'`).
const OFX_DECIMAL_SEP: char = '.';

/// XML namespace OFX 2.x — hodnota, ktorú bežní writeri píšu a ktorú parser
/// WI 228 akceptuje ako atribút na `<OFX>` (značku s atribútmi číta).
const OFX_XMLNS: &str = "http://ofx.net/types/2003-0x-2006-04-24";

/// Jeden exportovaný záznam = jeden blok `STMTTRN`.
///
/// `Default` je **staviteľ** pre volajúceho a testy
/// (`OfxExportTx { source_id: 7, ..Default::default() }`) — nie východzie,
/// ktoré by export použil pri chýbajúcich údajoch: hodnoty prichádzajú zo
/// záznamu knihy a export nič nedopĺňa.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfxExportTx {
    /// Stopa pôvodu v knihe; z nej sa skladá deterministický `FITID`
    /// (`MYHSN-<source_id>`) a podľa nej sa lomí väzba deterministického
    /// zoradenia.
    pub source_id: i64,
    pub year: i64,
    pub month: u32,
    pub day: u32,
    /// Minor units **so znamienkom** (kladná = príjem, záporná = výdaj).
    /// Znamienko putuje priamo do `TRNAMT`; `TRNTYPE` je informatívny
    /// (rozhodnutie v hlavičke modulu, overené sondou na parseri WI 228).
    pub amount_i64: i64,
    /// `NAME` — popis transakcie tak, ako ho kniha má.
    pub name: String,
    /// `MEMO` — poznámka; prázdny reťazec značí „pole v súbore nebude“
    /// (parser z neho tak či tak dostane prázdnu hodnotu).
    pub memo: String,
}

impl Default for OfxExportTx {
    fn default() -> Self {
        Self {
            source_id: 0,
            year: 1970,
            month: 1,
            day: 1,
            amount_i64: 0,
            name: String::new(),
            memo: String::new(),
        }
    }
}

/// Nastavenia exportu. Default je **koreň round-tripu** — SGML, mierka 2,
/// `EUR` — aby defaultný export round-tripoval s defaultným
/// `OfxSettings` náhľadu WI 228.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfxExportSettings {
    /// Fyzický tvar súboru — **tá istá** enumeračná ako parser WI 228.
    pub format: OfxFormat,
    /// Počet desatinných miest **meny účtu** (D-135: rozsah 0..=4, default 2,
    /// mimo neho menovitá `ofx_export_bad_scale`) — nikdy natvrdo 2.
    pub currency_scale: usize,
    /// `CURDEF`: trojznakový písmenový kód meny (ISO 4217); default `EUR`.
    pub currency: String,
    /// Spodná hranica obdobia `(rok, mesiac, deň)`, **inclusive**; zároveň
    /// ide do `DTSTART` bloku `BANKTRANLIST`.
    pub period_from: Option<PeriodBound>,
    /// Horná hranica obdobia, **inclusive**; zároveň ide do `DTEND`.
    pub period_to: Option<PeriodBound>,
}

impl Default for OfxExportSettings {
    fn default() -> Self {
        Self {
            format: OfxFormat::Sgml,
            currency_scale: 2,
            currency: "EUR".to_string(),
            period_from: None,
            period_to: None,
        }
    }
}

impl OfxExportSettings {
    /// Validácia nastavení. Množina chýb je **uzavretá** podľa karty WI 236:
    /// mierka meny (D-135, rovnaký strop [`MAX_CURRENCY_SCALE`] ako import
    /// aj CSV/QIF/XML export), kód meny a obdobie. Kód meny je trojznakový
    /// ASCII písmenový (ISO 4217) — prázdny kód, čísla ani iná dĺžka nie sú
    /// `CURDEF`; export nič nenahrádza. Hranice obdobia musia byť platné
    /// dátumy masky `YYYY` a `from <= to` (prázdne okno je preklep).
    pub fn validate(&self) -> Result<(), OfxExportError> {
        if self.currency_scale > MAX_CURRENCY_SCALE {
            return Err(OfxExportError::BadScale {
                value: self.currency_scale,
            });
        }
        if self.currency.len() != 3 || !self.currency.bytes().all(|b| b.is_ascii_alphabetic()) {
            return Err(OfxExportError::BadCurrency);
        }
        for bound in [self.period_from, self.period_to].into_iter().flatten() {
            if dtp_text(bound.0, bound.1, bound.2).is_none() {
                return Err(OfxExportError::BadPeriod);
            }
        }
        if let (Some(from), Some(to)) = (self.period_from, self.period_to) {
            if from > to {
                return Err(OfxExportError::BadPeriod);
            }
        }
        Ok(())
    }
}

/// Menovité štrukturálne chyby exportu (D-64) — nastavenia, nie záznamy.
/// Názvy variantov **sú** súčasťou chybového kódu (`ofx_export_bad_*`):
/// testy aj volajúci porovnávajú kód, preto sa varianty nepremenovávať.
#[derive(Debug, PartialEq, Eq)]
pub enum OfxExportError {
    /// Mierka meny mimo rozsahu 0..=4 (D-135).
    BadScale { value: usize },
    /// Kód meny nie je trojznakový ASCII písmenový kód (ISO 4217).
    BadCurrency,
    /// `from > to`, alebo hranica obdobia nie je platný dátum.
    BadPeriod,
}

impl std::fmt::Display for OfxExportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadScale { value } => write!(
                f,
                "ofx_export_bad_scale: mierka meny {value} je mimo rozsahu 0..=4 (D-135: mierka meny účtu, nie konštanta)"
            ),
            Self::BadCurrency => write!(
                f,
                "ofx_export_bad_currency: `CURDEF` musí byť trojznakový ASCII písmenový kód meny (ISO 4217, napr. `EUR`)"
            ),
            Self::BadPeriod => write!(
                f,
                "ofx_export_bad_period: spodná hranica obdobia je po hornej, alebo hranica nie je platný dátum masky `YYYYMMDD`"
            ),
        }
    }
}

impl std::error::Error for OfxExportError {}

/// Chyba jedného záznamu (stopa pôvodu + menovitý kód). Záznam sa nezapíše,
/// export pokračuje ďalej — jeden zlý záznam nesmie znehodnotiť celý export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfxExportRowError {
    pub source_id: i64,
    pub code: &'static str,
    pub detail: String,
}

/// Výsledok exportu: OFX text a doklad, bez zápisu nikam.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfxExportReport {
    pub ofx: String,
    pub records_written: usize,
    /// Záznamy mimo obdobia — nie chyby.
    pub skipped: usize,
    pub errors: Vec<OfxExportRowError>,
    pub warnings: Vec<String>,
}

/// Formátuj DTP masku `YYYYMMDDHHMMSS` s **polnocou** a **over dátum spätne**
/// zdieľaným [`parse_date`] (rovnaký postup ako `format_date` vo
/// WI 225/229/234). `None` = dátum nie je platný, alebo rok nezmestí do
/// masky `YYYY` (`1..=9999`): parser WI 228 číta rok z prvých štyroch
/// číslic, rok 10000 by sa mu čítal ako `1000` + mesiac `01`… a dátum by sa
/// ticho posunul. Export nikdy nevytlačí dátum, ktorý by vlastný parser
/// prečítal inak, než je mienený.
fn dtp_text(year: i64, month: u32, day: u32) -> Option<String> {
    if !(1..=9999).contains(&year) {
        return None;
    }
    let iso = format!("{year:04}-{month:02}-{day:02}");
    parse_date(&iso, DateFormat::Ymd).ok()?;
    Some(format!("{year:04}{month:02}{day:02}000000"))
}

/// Formátuj sumu a **over ju spätne parserom WI 222** ([`parse_amount_i64`])
/// tou istou mierkou a bodkou, akou ju bude čítať parser WI 228. Text
/// produkuje [`format_amount_i64`] z WI 225 — bez grupovania, podľa mierky
/// nastavenia. `Err(detail)` vráti vtedy, ak by sa text nedal prečítať alebo
/// by sa nevrátil presne (jediný praktický prípad je `i64::MIN`, ktorého
/// magnitúda je mimo i64): export tak nikdy nevytlačí sumu, ktorú by
/// vlastný parser odmietol alebo zmenil.
fn amount_text(value: i64, scale: usize) -> Result<String, String> {
    let text = format_amount_i64(value, OFX_DECIMAL_SEP, scale);
    match parse_amount_i64(&text, OFX_DECIMAL_SEP, scale) {
        Ok(parsed) if parsed == value => Ok(text),
        Ok(parsed) => Err(format!("text `{text}` sa vráti ako {parsed}, nie {value}")),
        Err(error) => Err(error.to_string()),
    }
}

/// Deterministický `FITID`: predpona + stopa pôvodu. Sonda na parseri:
/// `FITID` sa berie doslovne (hodnota do ďalšej značky), predpona ani číslice
/// nemajú znak, ktorý by tokenizátor rozbiel.
fn fitid(source_id: i64) -> String {
    format!("{FITID_PREFIX}-{source_id}")
}

/// Schéma `TRNTYPE`: znamienko je v `TRNAMT` (sonda: parser číta sumu
/// priamo zo znamienka), `TRNTYPE` je informatívny ukazovateľ smeru.
/// Nulová suma nie je výdaj, preto ide do `CREDIT` — rovnaké rozhodnutie
/// ako nulová suma v CSV exporte (WI 225, `Deposit`).
fn trntype(amount_i64: i64) -> &'static str {
    if amount_i64 < 0 {
        "DEBIT"
    } else {
        "CREDIT"
    }
}

/// Dôvod, prečo hodnota nesmie do výstupu; `None` = bezpečná.
///
/// - novela/vozvratka: one-line blok (DTP konvencia, `STMTTRN` na riadku) —
///   zakázané v oboch tvaroch;
/// - `&` a `<` v **SGML**: sonda ukázala, že parser entity rozbaľuje aj v
///   SGML (hodnota `&amp;` sa vráti ako `&` → round-trip nesedí) a `<`
///   hodnotu ticho oreže a zvyšok pohltí. SGML nemá escaping, ktorým by sa
///   dal výstup poistiť, preto hodnota chybuje. V XML tvare sa escapujeme
///   a tá istá hodnota prejde.
fn unsafe_value_reason(value: &str, format: OfxFormat) -> Option<&'static str> {
    if value.contains(['\n', '\r']) {
        return Some(
            "obsahuje novelu alebo vozvratku — `NAME`/`MEMO` je jeden riadok (DTP/one-line bloky)",
        );
    }
    if matches!(format, OfxFormat::Sgml) && value.contains(['&', '<']) {
        return Some(
            "obsahuje `&` alebo `<`, ktoré SGML nedokáže escapovať — parser WI 228 entity rozbaľuje aj v SGML a `<` hodnotu oreže",
        );
    }
    None
}

/// Escapovanie XML znakov. Päť mienovaných entít je presne to, čo rozbaľuje
/// parser WI 228 (`decode_entities`), takže hodnota sa vracia identická
/// (sonda: `&amp;`/`&lt;`/`&gt;`/`&quot;`/`&apos;` → `& < > " '`). Novely
/// tu nevznikajú — viacriadková hodnota už chybovala skôr.
fn escape_xml(out: &mut String, value: &str) {
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
}

/// Pripravený záznam: pripravené texty pre obe tvary + varovania v poradí
/// prípravy (kvôli determinizmu varovaní).
struct PreparedRecord {
    /// Chronologický kľúč `(rok, mesiac, deň)`; usporiadanie trojice je
    /// súčasne dátum, preto zoradenie nepotrebuje prevod na deň v roku.
    key: PeriodBound,
    source_id: i64,
    /// DTP maska dátumu (polnoc).
    dtp: String,
    amount_i64: i64,
    amount_text: String,
    trntype: &'static str,
    fitid: String,
    name: String,
    memo: String,
    warnings: Vec<String>,
}

/// Pripravenie jedného záznamu: suma → nebezpečné hodnoty → biele znaky →
/// nulová suma. Dátum je už overený a spárovaný s filtrom v volajúcom
/// (rovnaké poradie stráže ako WI 225/229/234).
///
/// Poradie kontrol je **súčasťou determinizmu**: suma skôr ako varovania,
/// lebo suma, ktorú nemožno prečítať, je chyba a záznam sa nevypíše vôbec.
fn prepare_record(
    tx: &OfxExportTx,
    dtp: String,
    settings: &OfxExportSettings,
) -> Result<PreparedRecord, OfxExportRowError> {
    let row_error = |code: &'static str, detail: String| OfxExportRowError {
        source_id: tx.source_id,
        code,
        detail,
    };

    // (1) suma: formát a spätne prečítanie tým istým parserom, tou istou
    //     mierkou; text je vždy s bodkou (OFX to vyžaduje).
    let amount = amount_text(tx.amount_i64, settings.currency_scale).map_err(|detail| {
        row_error(
            "ofx_export_amount_overflow",
            format!(
                "suma {} minor units sa síce zformátuje, ale text už nedokáže spätne prečítať parser WI 228: {detail}",
                tx.amount_i64
            ),
        )
    })?;

    // (2) hodnoty, ktoré by sa spätným čítaním zmenili alebo rozbialeli
    //     blok — prvá nebezpečná hodnota je dôvod (jeden záznam = jedna
    //     pravda o tom, prečo neplatí).
    for (field, value) in [("name", tx.name.as_str()), ("memo", tx.memo.as_str())] {
        if let Some(reason) = unsafe_value_reason(value, settings.format) {
            return Err(row_error(
                "ofx_export_unsafe_value",
                format!("pole `{field}` záznamu source_id={} {reason}", tx.source_id),
            ));
        }
    }

    let mut warnings: Vec<String> = Vec::new();

    // (3) biele znaky, ktoré parser orezáva (hodnoty **nezmeníme** — len
    //     povieme, že spätné čítanie ich nevráti).
    let mut trimmed_fields: Vec<&str> = Vec::new();
    for (name, value) in [("name", tx.name.as_str()), ("memo", tx.memo.as_str())] {
        if !value.is_empty() && value != value.trim() {
            trimmed_fields.push(name);
        }
    }
    if !trimmed_fields.is_empty() {
        warnings.push(format!(
            "ofx_export_value_whitespace: polia {} záznamu source_id={} majú vodivé alebo koncové biele znaky — parser WI 228 hodnotu orezáva, takže sa round-trip nevrátia",
            trimmed_fields.join(", "),
            tx.source_id
        ));
    }

    // (4) nulová suma je platná hodnota (D-135), len ju ukážeme v doklade.
    if tx.amount_i64 == 0 {
        warnings.push(format!(
            "ofx_export_zero_amount: záznam source_id={} má nulovú sumu — zapisujeme ju ako platnú hodnotu `{amount}` s `TRNTYPE` CREDIT",
            tx.source_id
        ));
    }

    Ok(PreparedRecord {
        key: (tx.year, tx.month, tx.day),
        source_id: tx.source_id,
        dtp,
        amount_i64: tx.amount_i64,
        amount_text: amount,
        trntype: trntype(tx.amount_i64),
        fitid: fitid(tx.source_id),
        name: tx.name.clone(),
        memo: tx.memo.clone(),
        warnings,
    })
}

/// Rámovanie výpovede o súbore, ktoré sa nelíši per záznam: hranice
/// `BANKTRANLIST`, účtová suma a čas jej stavu. `None` = tag sa nepíše.
struct Statement {
    dt_start: Option<String>,
    dt_end: Option<String>,
    balance: Option<String>,
    dtasof: Option<String>,
}

/// Zloží `Statement`: hranice obdobia (nastavenie, inak min/max záznamov),
/// súčet sum (`checked_add` — pretečenie je varovanie a `BALAMT` sa nepíše)
/// a posledný dátum. Záznamy musia byť zoradené podľa `key`.
fn build_statement(
    records: &[PreparedRecord],
    settings: &OfxExportSettings,
    warnings: &mut Vec<String>,
) -> Statement {
    let first = records.first().map(|r| r.key);
    let last = records.last().map(|r| r.key);
    let dt_start = settings
        .period_from
        .or(first)
        .and_then(|(y, m, d)| dtp_text(y, m, d));
    let dt_end = settings
        .period_to
        .or(last)
        .and_then(|(y, m, d)| dtp_text(y, m, d));

    let mut sum: i64 = 0;
    let mut overflow = false;
    for record in records {
        match sum.checked_add(record.amount_i64) {
            Some(next) => sum = next,
            None => overflow = true,
        }
    }
    let balance = if overflow {
        warnings.push(
            "ofx_export_balance_overflow: súčet minor units prekročil i64 — `BALAMT` nepíšeme, \
             nasýtenú sumu by export nevyslovil (parser WI 228 má z bez `BALAMT` hodnotu `None`, nie chybu)"
                .to_string(),
        );
        None
    } else {
        // Formát nemôže zlyhať: sumy záznamov už spätne prešli parserom a
        // ich súčet je v i64; aj tak tu nechávame map, aby žiadna budúca
        // zmena nevytlačila sumu bez spätnej validácie.
        amount_text(sum, settings.currency_scale).ok()
    };
    let dtasof = last
        .or(settings.period_to)
        .and_then(|(y, m, d)| dtp_text(y, m, d));

    Statement {
        dt_start,
        dt_end,
        balance,
        dtasof,
    }
}

/// Zloží SGML (OFX 1.x): hlavička `KLUC:hodnota`, potom SGML bez atribútov;
/// kontajnery uzavierame (parser WI 228 uzavierajúce značky prijíma a
/// `</STMTTRN>` je explicitná hranica záznamu), hodnoty idú až po ďalšiu
/// značku — preto hodnoty nesmú obsahovať `<` (stráž beží v
/// [`prepare_record`]).
fn render_sgml(records: &[PreparedRecord], statement: &Statement, currency: &str) -> String {
    let mut out = String::new();
    out.push_str(
        "OFXHEADER:100\nDATA:OFXSGML\nVERSION:102\nSECURITY:NONE\nENCODING:UTF-8\nCHARSET:NONE\n\n",
    );
    out.push_str("<OFX>\n<BANKMSGSRSV1>\n<STMTTRNRS>\n<TRNUID>0\n<STATUS>\n<STATUSCODE>0\n<SEVERITY>NONE\n</STATUS>\n<STMTRS>\n");
    out.push_str("<CURDEF>");
    out.push_str(currency);
    out.push('\n');
    out.push_str("<BANKTRANLIST>\n");
    for (tag, value) in [
        ("DTSTART", &statement.dt_start),
        ("DTEND", &statement.dt_end),
    ] {
        if let Some(value) = value {
            out.push_str(&format!("<{tag}>{value}\n"));
        }
    }
    for record in records {
        out.push_str("<STMTTRN>\n");
        out.push_str(&format!(
            "<TRNTYPE>{}\n<DTSTART>{}\n<TRNAMT>{}\n<FITID>{}\n",
            record.trntype, record.dtp, record.amount_text, record.fitid
        ));
        if !record.name.is_empty() {
            out.push_str(&format!("<NAME>{}\n", record.name));
        }
        if !record.memo.is_empty() {
            out.push_str(&format!("<MEMO>{}\n", record.memo));
        }
        out.push_str("</STMTTRN>\n");
    }
    out.push_str("</BANKTRANLIST>\n<LEDGERBAL>\n");
    if let Some(balance) = &statement.balance {
        out.push_str(&format!("<BALAMT>{balance}\n"));
    }
    if let Some(dtasof) = &statement.dtasof {
        out.push_str(&format!("<DTASOF>{dtasof}\n"));
    }
    out.push_str("</LEDGERBAL>\n</STMTRS>\n</STMTTRNRS>\n</BANKMSGSRSV1>\n</OFX>\n");
    out
}

/// Zloží XML (OFX 2.x): deklarácia + `<OFX xmlns=…>`, všetky kontajnery
/// uzavierané, hodnoty escapované piatimi entitami, ktoré parser WI 228
/// rozbaľuje.
fn render_xml(records: &[PreparedRecord], statement: &Statement, currency: &str) -> String {
    let mut out = String::new();
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str(&format!("<OFX xmlns=\"{OFX_XMLNS}\">\n"));
    out.push_str("<BANKMSGSRSV1>\n<STMTTRNRS>\n<TRNUID>0</TRNUID>\n");
    out.push_str(
        "<STATUS><STATUSCODE>0</STATUSCODE><SEVERITY>NONE</SEVERITY></STATUS>\n<STMTRS>\n",
    );
    out.push_str(&format!("<CURDEF>{currency}</CURDEF>\n<BANKTRANLIST>\n"));
    for (tag, value) in [
        ("DTSTART", &statement.dt_start),
        ("DTEND", &statement.dt_end),
    ] {
        if let Some(value) = value {
            out.push_str(&format!("<{tag}>{value}</{tag}>\n"));
        }
    }
    for record in records {
        out.push_str(&format!(
            "<STMTTRN><TRNTYPE>{}</TRNTYPE><DTSTART>{}</DTSTART><TRNAMT>{}</TRNAMT><FITID>{}</FITID>",
            record.trntype, record.dtp, record.amount_text, record.fitid
        ));
        if !record.name.is_empty() {
            out.push_str("<NAME>");
            escape_xml(&mut out, &record.name);
            out.push_str("</NAME>");
        }
        if !record.memo.is_empty() {
            out.push_str("<MEMO>");
            escape_xml(&mut out, &record.memo);
            out.push_str("</MEMO>");
        }
        out.push_str("</STMTTRN>\n");
    }
    out.push_str("</BANKTRANLIST>\n<LEDGERBAL>");
    if let Some(balance) = &statement.balance {
        out.push_str(&format!("<BALAMT>{balance}</BALAMT>"));
    }
    if let Some(dtasof) = &statement.dtasof {
        out.push_str(&format!("<DTASOF>{dtasof}</DTASOF>"));
    }
    out.push_str("</LEDGERBAL>\n</STMTRS>\n</STMTTRNRS>\n</BANKMSGSRSV1>\n</OFX>\n");
    out
}

/// Export záznamov do OFX (doc 1019 §6) v tvare z nastavenia. **Bez zápisu**
/// — text vrátime volajúcemu. Prázdny vstup nie je chyba: výstupom je
/// kompletný súbor s prázdny `BANKTRANLIST` a `BALAMT 0`, lebo sonda na
/// parseri WI 228 potvrdila, že taký súbor prijíma (`total_records = 0`,
/// `ledger_balance_i64 = Some(0)`, žiadna chyba ani varovanie).
///
/// Výstup je deterministický: zoradený podľa `(rok, mesiac, deň, source_id)`,
/// bez hodín a bez mapovania s nedefinovaným poradím.
pub fn export_ofx(
    txs: &[OfxExportTx],
    settings: &OfxExportSettings,
) -> Result<OfxExportReport, OfxExportError> {
    settings.validate()?;

    // (1) výber a validácia záznamov: dátum → obdobie → zvyšok. Poradie
    //     stráže je rozhodnutie (viď hlavička modulu): neplatný dátum je
    //     chyba aj vtedy, ak by záznam spadol mimo okno. Hranice filtrujú
    //     **inclusive** a samostatne — len spodná znamená „od tohto ďalej“.
    let mut errors: Vec<OfxExportRowError> = Vec::new();
    let mut skipped = 0usize;
    let mut prepared: Vec<PreparedRecord> = Vec::new();

    for tx in txs {
        let key = (tx.year, tx.month, tx.day);
        let Some(dtp) = dtp_text(tx.year, tx.month, tx.day) else {
            errors.push(OfxExportRowError {
                source_id: tx.source_id,
                code: "ofx_export_bad_date",
                detail: format!(
                    "záznam má dátum rok {} mesiac {} deň {} — nie je platný dátum masky `YYYYMMDD` (rok mimo 1..=9999, mesiac mimo 1..12 alebo deň mimo mesiaca)",
                    tx.year, tx.month, tx.day
                ),
            });
            continue;
        };
        let outside = settings.period_from.is_some_and(|from| key < from)
            || settings.period_to.is_some_and(|to| key > to);
        if outside {
            skipped += 1;
            continue;
        }
        match prepare_record(tx, dtp, settings) {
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

    // (3) varovania v poradí zápisu + stráž duplicity `FITID`: opakujúci sa
    //     `source_id` by v súbore znamenal duplicitný `FITID` a parser WI 228
    //     by nad ním hlásil `ofx_duplicate_fitid` — to by bola chyba exportu,
    //     preto o tom povieme skôr, než súbor ktokoľvek naimportuje.
    let mut warnings: Vec<String> = Vec::new();
    let mut seen_fitids: HashSet<&str> = HashSet::new();
    for record in &prepared {
        warnings.extend(record.warnings.iter().cloned());
        if !seen_fitids.insert(record.fitid.as_str()) {
            warnings.push(format!(
                "ofx_export_duplicate_source_id: source_id={} sa vstupe opakuje — `FITID` `{}` by parser WI 228 označil za `ofx_duplicate_fitid` (dedup F19d nemá čo rozlišovať)",
                record.source_id, record.fitid
            ));
        }
    }

    // (4) dokument: SGML 1.x, alebo XML 2.x — jeden parser, dva tvary.
    let statement = build_statement(&prepared, settings, &mut warnings);
    let ofx = match settings.format {
        OfxFormat::Sgml => render_sgml(&prepared, &statement, &settings.currency),
        OfxFormat::Xml => render_xml(&prepared, &statement, &settings.currency),
    };

    Ok(OfxExportReport {
        ofx,
        records_written: prepared.len(),
        skipped,
        errors,
        warnings,
    })
}
