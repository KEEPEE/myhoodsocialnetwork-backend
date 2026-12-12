//! **WI 229 (F19, D-138):** export knižných transakcií do **QIF textu** —
//! čisté funkcie bez DB, **náhľad bez zápisu**. Podklad: doc 1019 §6 (QIF:
//! úvodná riadka `!Type:Bank|Cash|CCard`, záznamy oddelené samostatným
//! riadkom `^`, kódy riadkov `D T N P M L S E $`). Kód MMEX sa opäť
//! **nečítal** (clean-room D-104) — QIF je verejný výmenný formát a jeho
//! pravidlá sú opísané v doc 1019 §6.
//!
//! # Čo tento rez **je** a čo **nie**
//!
//! Je to **generátor textu, nie exportér**. Žiadne `fin_*`, žiadne čítanie z
//! DB, žiadna REST ruta, žiadny zápis na disk, žiadne migrácie (D-100).
//! Volajúci dodá `QifExportTx` (hodnoty, nie ID) a dostane QIF text +
//! doklad, koľko záznamov napísal, čo preskočil a ktoré záznamy sú chybné.
//!
//! # Kľúčová vlastnosť: round-trip cez parser WI 224
//!
//! Export je **reverzný pár** k náhľadu QIF ([`finance_qif::preview_qif`],
//! WI 224) — nie k parseru, ktorý si vymyslíme. Preto každú hodnotu, ktorú
//! export tlačí do súboru, **znovu parsujeme tým istým kódom**, ktorým ju
//! bude čítať import:
//!
//! - dátum naformátujeme a prepárujeme [`parse_date`] z CSV rezu (rovnaké
//!   rozhodnutie ako `format_date` vo WI 225) — export nikdy nevytlačí
//!   dátum, ktorý by jeho vlastný parser odmietol (mesiac 13, 31. 2.),
//! - sumu zformátujeme a prepárujeme [`parse_amount_i64`] — export nikdy
//!   nevytlačí sumu, ktorú by parser nečítal (i64::MIN má magnitúdu mimo
//!   i64 a text by sa nedal spätne prečítať → chyba riadku
//!   `qif_export_amount_overflow`),
//! - `L` riadok, split `S` + riadka so sumou aj `L[účet]` sú presne tvary,
//!   ktoré parser WI 224 očakáva, takže testy dokážu spojiť
//!   `export_qif → preview_qif` a porovnať záznamy.
//!
//! Kde sa QIF model rozchádza s modelom knihy, export **varuje** a necháva
//! rozhodnúť človeka; nikde mlčky nezmení pravdu o peniazoch.
//!
//! # Rozhodnutia tohto rezu
//!
//! - **Jeden typ na súbor.** `qif_type` je parameter z uzavretej trojice
//!   [`QifType`] (Bank / Cash / CCard) — tá istá enumeračná voľba ako v
//!   parseri, nie nová. QIF nemá zmiešané typy v jednom súbore a export
//!   ich ani neposkytuje (druhý typ = druhý export).
//! - **`^` uzatvára každý záznam, aj posledný.** Parser WI 224 prijíma obe
//!   varianty; koncový `^` je kanonický QIF a test to overuje.
//! - **Poradie kódov v zázname:** `D`, `T`, `N`, `P`, `M`, `L`, potom
//!   `S`/suma páry. Parser na poradí nezávisí, poradie je konvencia
//!   doc 1019 §6 a hlavne diff-čitateľnosť: dva exporty tej istej knihy sa
//!   líšia len tam, kde sa líšia dáta.
//! - **Prázdne voliteľné pole = riadok sa nezapíše.** `P`, `M`, `N` ani `L`
//!   s prázdnu hodnotu nepíšeme — prázdny `P` je šum a parser z neho tak
//!   či tak dostane prázdnu hodnotu.
//! - **Peniaze:** i64 minor units, **nikdy f64** (D-35/D-68). Text sumy
//!   skladá [`format_amount_i64`] z WI 225 (**použité, nie prepísané**),
//!   desatinný znak z nastavenia, **bez grupovania** a s mierkou z
//!   nastavenia (0..=4, D-135 — **nikdy natvrdo 2**). Bez grupovania je
//!   výstup vždy čitateľný parserom, ktorý grupy pripúšťa len po trojiciach.
//! - **Split:** `S<kategória>` + samostatná riadka so sumou **bez kódového
//!   písmena** — presne to parser WI 224 hľadá. Kód `E` sa nepoužíva
//!   (parser berie `S` aj `E` identicky a `E` bez sumy znamená „zvyšok sa
//!   dopočítava“, čo parser WI 224 vedome nerobí) a viacriadkový `$` blok
//!   s pomerom `$T`/`$S` sa nepoužíva vôbec: explicitné `S`+suma páry sú
//!   to jediné, čo oba konce ovládajú rovnako.
//! - **Súčet rozdelení sa MUSÍ rovnať `T`.** Nezhoda je varovanie
//!   `qif_export_split_mismatch` a **záznam sa zapíše aj tak** — QIF to
//!   miestami toleruje a doklad má ukázať skutočnosť. Parser WI 224 je na
//!   tom prísnejší: pri spätnej ceste záznam odpovie chybou
//!   `qif_split_mismatch`. Test dokazuje obe strany.
//! - **Kategória XOR prevod:** `L` je kategória **alebo** `L[účet]`. Ak
//!   záznam nesie oboje, **prevod vyhráva** a pridáme varovanie
//!   `qif_export_transfer_wins` — parser by na oboch hlásil
//!   `qif_category_and_transfer` (dve pravdy o jednom peniazi) a export
//!   nechce byť ten, kto ich vytlačil.
//! - **Kategória, ktorú QIF nevie vyjadriť** (prázdna, alebo ohraničená
//!   hranatými zátvorkami — tú by parser čítal ako prevod), je varovanie
//!   `qif_export_category_unrepresentable`. Prázdnu kategóriu radšej
//!   nezapíšeme vôbec; hranatú zapíšeme, lebo to kniha naozaj obsahuje, a
//!   povieme, že spätné čítanie z nej urobí prevod.
//! - **Nulová suma je platná hodnota, nie chyba** (D-135): píšeme `T` podľa
//!   mierky (`T0.00` pri mierke 2, `T0` pri mierke 0) a pridáme varovanie
//!   `qif_export_zero_amount`.
//! - **Novela v hodnote je chyba riadku** `qif_export_newline_in_value`.
//!   QIF **nemá escaping** — hodnota s novelou by roztrhla jeden záznam na
//!   dva a druhý by bol buď neznámy kód, alebo `qif_missing_date`. CSV rez
//!   (WI 225) má na to RFC 4180 úvodzovky, QIF ich nemá: jediná poctivá
//!   odpoveď je odmietnuť záznam a povedať prečo.
//! - **Vodiace / koncové biele znaky** v hodnote sú varovanie
//!   `qif_export_value_whitespace`: parser WI 224 každú hodnotu orezáva,
//!   takže biele znaky spätné čítanie neprežijú. Export ich **nezmení**
//!   (nie je to jeho pravomoc), len povie, že sa nevrátia.
//! - **Determinizmus:** záznamy sú zoradené podľa `(rok, mesiac, deň,
//!   source_id)`; riadky rozdelenia idú v poradí vstupu; varovania idú v
//!   poradí zápisu. Dva exporty tej istej knihy sú bajtovo zhodné.
//! - **Obdobie od–do** (MMEX 1.9.3): `export_qif_period` filtruje
//!   **inclusive** na oboch koncoch cez [`PeriodBound`] z WI 225. Záznam
//!   mimo okna nie je chyba, je to `skipped`; `from > to` je menovitá
//!   `qif_export_bad_period`. Dátum sa validuje **pred** filtrom (rovnaké
//!   poradie ako WI 225), aby poškodený záznam nezmizol ticho len preto, že
//!   sa zoradil mimo okna.
//! - **Prázdny vstup nie je chyba a nie je ani round-tripovateľný.**
//!   Export bez záznamov napíše **len** `!Type:Bank\n` (žiadny `^`, žiadne
//!   záznamy) a `records_written = 0`. Parser WI 224 z takéhoto súboru
//!   vráti úspešný náhľad s `total_records = 0` — `QifError::Empty` dostane
//!   len vstup **bez jedinej neprázdnej riadky**. Prázdny export je teda
//!   doklad o prázdnej knihe, nie súbor, ktorý by import vrátil ako
//!   „prázdny vstup“; hranicu držíme v doklade, nie v chybe.
//!
//! Chyby sú menovité (D-64): štrukturálne (nastavenia, obdobie) ukončujú
//! export, per-záznamové (`qif_export_bad_date`,
//! `qif_export_amount_overflow`, `qif_export_newline_in_value`) sa zbierajú
//! do `errors` a záznam sa nezapíše.

use crate::modules::finance_amount::format_amount_i64;
use crate::modules::finance_csv::{parse_amount_i64, parse_date, DateFormat, MAX_CURRENCY_SCALE};
use crate::modules::finance_csv_export::PeriodBound;
use crate::modules::finance_qif::QifType;

/// Jedna čiara rozdelenia (split) v tvare, v akom ju export píše ako
/// `S<kategória>` + riadku so sumou. `category_path` je cesta po `:` —
/// QIF nepozná ID kategórií, to rezolvuje až F19d.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QifExportSplit {
    pub category_path: String,
    /// Minor units **so znamienkom** (kladná = príjem, záporná = výdaj).
    pub amount_i64: i64,
}

/// Jeden exportovaný záznam = jeden QIF blok medzi `^`.
///
/// `Default` je **staviteľ** pre volajúceho a testy
/// (`QifExportTx { source_id: 7, ..Default::default() }`) — nie východzie,
/// ktoré by export použil pri chýbajúcich údajoch: hodnoty prichádzajú zo
/// záznamu knihy a export nič nedopĺňa.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QifExportTx {
    /// Stopa pôvodu v knihe (v QIF sa neobjavuje); slúži na deterministické
    /// zoradenie a na to, aby chyba riadku vedela, o ktorý záznam išlo.
    pub source_id: i64,
    pub year: i64,
    pub month: u32,
    pub day: u32,
    /// Minor units **so znamienkom** — QIF píše znamienko priamo do `T`
    /// (na rozdiel od CSV rezu, kde smer putuje do stĺpca `Typ`).
    pub amount_i64: i64,
    pub payee: String,
    pub memo: String,
    /// Šek / číslo transakcie (`N`); prázdne = riadok sa nezapíše.
    pub number: String,
    /// `Some(cesta)` = kategória `Parent:Child`. `Some("")` je kategória,
    /// ktorú QIF nevie vyjadriť → varovanie, nie tichý zápis.
    pub category_path: Option<String>,
    /// `Some(názov)` = prevod na iný účet; píše sa ako `L[názov]` a má
    /// prednosť pred kategóriou.
    pub transfer_to: Option<String>,
    /// Čiary rozdelenia; neprázdne → export píše `S`+suma páry.
    pub splits: Vec<QifExportSplit>,
}

impl Default for QifExportTx {
    fn default() -> Self {
        Self {
            source_id: 0,
            year: 1970,
            month: 1,
            day: 1,
            amount_i64: 0,
            payee: String::new(),
            memo: String::new(),
            number: String::new(),
            category_path: None,
            transfer_to: None,
            splits: Vec::new(),
        }
    }
}

/// Nastavenia exportu (ekvivalent MMEX QIF exportných nastavení,
/// doc 1019 §6). Default je **koreň QIF** — `MM/DD/YYYY`, `,`-nie tečka
/// ako desatinný znak, mierka 2, `!Type:Bank` — aby defaultný export
/// round-tripoval s defaultným `QifSettings` parsera WI 224.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QifExportSettings {
    /// Formát dátumu (zdieľaná uzavretá trojica s importom).
    pub date_format: DateFormat,
    /// Desatinný znak (`.` alebo `,`); grupovanie sa nepoužíva vôbec.
    pub decimal_sep: char,
    /// Počet desatinných miest **meny účtu** (D-135: rozsah 0..=4, default 2,
    /// mimo neho menovitá `qif_export_bad_scale`) — nikdy natvrdo 2.
    pub currency_scale: usize,
    /// Typ súboru (`!Type:`); uzavretá trojica zdieľaná s parserom.
    pub qif_type: QifType,
}

impl Default for QifExportSettings {
    fn default() -> Self {
        Self {
            date_format: DateFormat::Mdy,
            decimal_sep: '.',
            currency_scale: 2,
            qif_type: QifType::Bank,
        }
    }
}

impl QifExportSettings {
    /// Validácia nastavení. Množina chýb je **uzavretá** podľa karty WI 229:
    /// mierka meny (D-135) — rovnaký strop [`MAX_CURRENCY_SCALE`] ako import
    /// aj CSV export. Desatinný znak sa validuje **nepriamo**: hodnota mimo
    /// `,`/`.` sa ukáže hneď, ako výstup znova parsujeme (WI 224 odpovie
    /// `qif_amount_grouping`), teda nie ticho.
    pub fn validate(&self) -> Result<(), QifExportError> {
        if self.currency_scale > MAX_CURRENCY_SCALE {
            return Err(QifExportError::BadScale {
                value: self.currency_scale,
            });
        }
        Ok(())
    }
}

/// Menovité štrukturálne chyby exportu (D-64) — nastavenia, nie záznamy.
/// Názvy variantov **sú** súčasťou chybového kódu (`qif_export_bad_*`):
/// testy aj volajúci porovnávajú kód, preto sa varianty nepremenovávať.
#[derive(Debug, PartialEq, Eq)]
pub enum QifExportError {
    /// Mierka meny mimo rozsahu 0..=4 (D-135).
    BadScale { value: usize },
    /// `from > to` — prázdne okno je preklep, nie úmysel.
    BadPeriod,
}

impl std::fmt::Display for QifExportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadScale { value } => write!(
                f,
                "qif_export_bad_scale: mierka meny {value} je mimo rozsahu 0..=4 (D-135: mierka meny účtu, nie konštanta)"
            ),
            Self::BadPeriod => write!(
                f,
                "qif_export_bad_period: spodná hranica obdobia je po hornej — obdobie od–do je prázdne"
            ),
        }
    }
}

impl std::error::Error for QifExportError {}

/// Chyba jedného záznamu (stopa pôvodu + menovitý kód). Záznam sa nezapíše,
/// export pokračuje ďalej — jeden zlý záznam nesmie znehodnotiť celý export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QifExportRowError {
    pub source_id: i64,
    pub code: &'static str,
    pub detail: String,
}

/// Výsledok exportu: QIF text a doklad, bez zápisu nikam.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QifExportReport {
    pub qif: String,
    pub records_written: usize,
    /// Záznamy mimo obdobia — nie chyby.
    pub skipped: usize,
    pub errors: Vec<QifExportRowError>,
    pub warnings: Vec<String>,
}

/// Formátuj dátum podľa masky a **over ho spätne zdieľaným parserom**
/// ([`parse_date`] z WI 222). `None` = záznam má dátum, ktorý maska nevie
/// vypísať platne (mesiac 13, 31. 2., záporný rok). Export a import majú
/// o platnosti dátumu jedno rozhodnutie, nie dve — rovnaký postup ako
/// `format_date` vo WI 225 (ten je súkromný, preto tu je ekvivalent, nie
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
/// mierky a desatinného znaku nastavenia. `Err(detail)` vráti vtedy, ak by
/// sa text už nedal prečítať (jediný praktický prípad je `i64::MIN`, ktorého
/// magnitúda je mimo i64): export tak nikdy nevytlačí sumu, ktorú by
/// vlastný parser odmietol.
fn amount_text(value: i64, settings: &QifExportSettings) -> Result<String, String> {
    let text = format_amount_i64(value, settings.decimal_sep, settings.currency_scale);
    match parse_amount_i64(&text, settings.decimal_sep, settings.currency_scale) {
        Ok(_) => Ok(text),
        Err(error) => Err(error.to_string()),
    }
}

/// QIF nemá escaping: hodnota s novelou alebo vozvratkou by roztrhla
/// záznam. Vrátí **prvé** pole s takouto hodnotou (jeden záznam = jedna
/// pravda o tom, prečo neplatí).
fn first_multiline_field(tx: &QifExportTx) -> Option<&'static str> {
    if tx.payee.contains(['\n', '\r']) {
        return Some("payee");
    }
    if tx.memo.contains(['\n', '\r']) {
        return Some("memo");
    }
    if tx.number.contains(['\n', '\r']) {
        return Some("number");
    }
    if tx
        .category_path
        .as_deref()
        .is_some_and(|v| v.contains(['\n', '\r']))
    {
        return Some("category_path");
    }
    if tx
        .transfer_to
        .as_deref()
        .is_some_and(|v| v.contains(['\n', '\r']))
    {
        return Some("transfer_to");
    }
    if tx
        .splits
        .iter()
        .any(|split| split.category_path.contains(['\n', '\r']))
    {
        return Some("splits.category_path");
    }
    None
}

/// Pridá jednu riadku QIF bloku: `<kod><hodnota>` + novela. Kód je `char`,
/// lebo QIF kódy riadkov sú jednopísmenné (doc 1019 §6) a hodnotu nikde
/// neupravujeme — čo dostaneme, to napíšeme.
fn push_line(text: &mut String, code: char, value: &str) {
    text.push(code);
    text.push_str(value);
    text.push('\n');
}

/// Pripravený záznam: hotový text bloku (vrátane koncového `^\n`) a
/// varovania, ktorá sa zverejnia v poradí zápisu — kvôli determinizmu.
struct PreparedRecord {
    /// Chronologický kľúč `(rok, mesiac, deň)`; usporiadanie trojice je
    /// súčasne dátum, preto zoradenie nepotrebuje prevod na deň v roku.
    key: PeriodBound,
    source_id: i64,
    text: String,
    warnings: Vec<String>,
}

/// Pripravenie jedného záznamu: validácia → rozhodnutia o `L` → text.
/// `Err` = záznam sa nezapíše (chyba riadku); `Ok` obsahuje aj varovania.
///
/// Poradie kontrol je **súčasťou determinizmu**: dátum, potom hodnoty,
/// ktoré by roztrhli záznam, potom sumy, potom rozhodnutia o kategórii /
/// prevode / rozdelení. Varovania v rámci záznamu idú v tomto poradí.
fn prepare_record(
    tx: &QifExportTx,
    date_text: String,
    settings: &QifExportSettings,
) -> Result<PreparedRecord, QifExportRowError> {
    let row_error = |code: &'static str, detail: String| QifExportRowError {
        source_id: tx.source_id,
        code,
        detail,
    };

    // (1) hodnoty, ktoré by roztrhli záznam — QIF nemá escaping.
    if let Some(field) = first_multiline_field(tx) {
        return Err(row_error(
            "qif_export_newline_in_value",
            format!(
                "hodnota poľa `{field}` obsahuje novelu alebo vozvratku — QIF nemá escaping a takáto hodnota by roztrhla záznam na dva"
            ),
        ));
    }

    // (2) sumy: formát a spätne prečítanie tým istým parserom.
    let total_text = amount_text(tx.amount_i64, settings).map_err(|detail| {
        row_error(
            "qif_export_amount_overflow",
            format!(
                "suma {} minor units sa síce zformátuje, ale text už nedokáže prečítať parser WI 224: {detail}",
                tx.amount_i64
            ),
        )
    })?;
    let mut split_amounts: Vec<(&str, String)> = Vec::with_capacity(tx.splits.len());
    for split in &tx.splits {
        let text = amount_text(split.amount_i64, settings).map_err(|detail| {
            row_error(
                "qif_export_amount_overflow",
                format!(
                    "rozdelenie `{}`: suma {} minor units sa zformátuje do textu, ktorý parser WI 224 neprečíta: {detail}",
                    split.category_path, split.amount_i64
                ),
            )
        })?;
        split_amounts.push((split.category_path.as_str(), text));
    }

    let mut warnings: Vec<String> = Vec::new();

    // (3) `L` riadok: prevod má prednosť pred kategóriou (parser by na
    //     oboch hlásil `qif_category_and_transfer`). Hodnota bez písmena
    //     `L` — to pridáva až `push_line`.
    let category = tx.category_path.as_deref().filter(|path| !path.is_empty());
    let l_line: Option<String> = if let Some(account) = tx.transfer_to.as_deref() {
        if let Some(path) = category {
            warnings.push(format!(
                "qif_export_transfer_wins: záznam source_id={} má kategóriu `{path}` aj prevod `[{account}]` — zapisujeme prevod, lebo QIF pripúšťa jedno a parser WI 224 by na oboch odpovedal `qif_category_and_transfer`",
                tx.source_id
            ));
        }
        Some(format!("[{account}]"))
    } else {
        category.map(str::to_string)
    };

    // (4) kategória, ktorú QIF nevie vyjadriť.
    if tx.transfer_to.is_none() {
        if let Some(path) = category {
            if path.starts_with('[') && path.ends_with(']') {
                warnings.push(format!(
                    "qif_export_category_unrepresentable: kategória `{path}` záznamu source_id={} je ohraničená hranatými zátvorkami — zapisujeme ju, ale parser WI 224 z nej číta prevod, nie kategóriu",
                    tx.source_id
                ));
            }
        } else if tx.category_path.is_some() {
            warnings.push(format!(
                "qif_export_category_unrepresentable: záznam source_id={} má prázdnu kategóriu — QIF nevie prázdnu kategóriu zapísať, riadok `L` nevytvárame a parser by ju zahodil",
                tx.source_id
            ));
        }
    }

    // (5) biele znaky, ktoré parser orezáva (hodnoty **nezmeníme** — len
    //     povieme, že spätné čítanie ich nevráti).
    let mut trimmed_fields: Vec<&str> = Vec::new();
    for (name, value) in [
        ("payee", tx.payee.as_str()),
        ("memo", tx.memo.as_str()),
        ("number", tx.number.as_str()),
    ] {
        if !value.is_empty() && value != value.trim() {
            trimmed_fields.push(name);
        }
    }
    if tx.transfer_to.is_none() {
        if let Some(path) = category {
            if path != path.trim() {
                trimmed_fields.push("category_path");
            }
        }
    }
    if let Some(account) = tx.transfer_to.as_deref() {
        if account != account.trim() {
            trimmed_fields.push("transfer_to");
        }
    }
    if tx
        .splits
        .iter()
        .any(|split| split.category_path != split.category_path.trim())
    {
        trimmed_fields.push("splits.category_path");
    }
    if !trimmed_fields.is_empty() {
        warnings.push(format!(
            "qif_export_value_whitespace: polia {} záznamu source_id={} majú vodivé alebo koncové biele znaky — parser WI 224 hodnoty orezáva, takže biele znaky round-trip neprežijú",
            trimmed_fields.join(", "),
            tx.source_id
        ));
    }

    // (6) súčet rozdelení vs. suma `T` (i64 aritmetika, nikdy f64 — D-35).
    if !tx.splits.is_empty() {
        match tx
            .splits
            .iter()
            .try_fold(0i64, |acc, split| acc.checked_add(split.amount_i64))
        {
            Some(sum) if sum != tx.amount_i64 => warnings.push(format!(
                "qif_export_split_mismatch: záznam source_id={} má súčet rozdelení {sum} minor units, ale suma `T` je {} minor units — zapisujeme obe hodnoty (QIF to toleruje), parser WI 224 však pri spätnej ceste odpovie `qif_split_mismatch`",
                tx.source_id, tx.amount_i64
            )),
            None => {
                return Err(row_error(
                    "qif_export_amount_overflow",
                    "súčet rozdelení je mimo rozsahu i64 minor units".to_string(),
                ))
            }
            _ => {}
        }
    }

    // (7) nulová suma je platná hodnota (D-135), len ju ukážeme v doklade.
    if tx.amount_i64 == 0 {
        warnings.push(format!(
            "qif_export_zero_amount: záznam source_id={} má nulovú sumu — zapisujeme ju ako platnú hodnotu `T{total_text}`",
            tx.source_id
        ));
    }

    // (8) text bloku: `D T N P M L` + `S`/suma páry, uzatvorený `^`.
    let mut text = String::new();
    push_line(&mut text, 'D', &date_text);
    push_line(&mut text, 'T', &total_text);
    if !tx.number.is_empty() {
        push_line(&mut text, 'N', &tx.number);
    }
    if !tx.payee.is_empty() {
        push_line(&mut text, 'P', &tx.payee);
    }
    if !tx.memo.is_empty() {
        push_line(&mut text, 'M', &tx.memo);
    }
    if let Some(value) = &l_line {
        push_line(&mut text, 'L', value);
    }
    for (path, amount) in &split_amounts {
        push_line(&mut text, 'S', path);
        text.push_str(amount);
        text.push('\n');
    }
    text.push_str("^\n");

    Ok(PreparedRecord {
        key: (tx.year, tx.month, tx.day),
        source_id: tx.source_id,
        text,
        warnings,
    })
}

/// Spoločné telo `export_qif` aj `export_qif_period`. `period` je
/// `Some((from, to))` s hranicami **inclusive**; `None` bez filtra.
fn export_qif_inner(
    txs: &[QifExportTx],
    period: Option<(PeriodBound, PeriodBound)>,
    settings: &QifExportSettings,
) -> Result<QifExportReport, QifExportError> {
    settings.validate()?;
    if let Some((from, to)) = period {
        if from > to {
            return Err(QifExportError::BadPeriod);
        }
    }

    // (1) výber a validácia záznamov: dátum → obdobie → zvyšok. Poradie
    //     stráže je rozhodnutie (viď hlavička modulu): neplatný dátum je
    //     chyba aj vtedy, ak by záznam spadol mimo okno.
    let mut errors: Vec<QifExportRowError> = Vec::new();
    let mut skipped = 0usize;
    let mut prepared: Vec<PreparedRecord> = Vec::new();

    for tx in txs {
        let key = (tx.year, tx.month, tx.day);
        let Some(date_text) = format_date(tx.year, tx.month, tx.day, settings.date_format) else {
            errors.push(QifExportRowError {
                source_id: tx.source_id,
                code: "qif_export_bad_date",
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

    // (3) hlavička + bloky. Prázdny vstup = len hlavička (rozhodnutie
    //     v hlavičke modulu: prázdny export je doklad, nie chyba).
    let mut warnings: Vec<String> = Vec::new();
    let mut qif = format!("!Type:{}\n", settings.qif_type.as_str());
    for record in &prepared {
        qif.push_str(&record.text);
        warnings.extend(record.warnings.iter().cloned());
    }

    Ok(QifExportReport {
        qif,
        records_written: prepared.len(),
        skipped,
        errors,
        warnings,
    })
}

/// Export záznamov do QIF textu (doc 1019 §6). **Bez zápisu** — text
/// vrátime volajúcemu. Prázdny vstup nie je chyba: výstupom je len
/// `!Type:` riadka a `records_written = 0`.
///
/// Výstup je deterministický: zoradený podľa `(rok, mesiac, deň,
/// source_id)`, rozdelenia v poradí vstupu.
pub fn export_qif(
    txs: &[QifExportTx],
    settings: &QifExportSettings,
) -> Result<QifExportReport, QifExportError> {
    export_qif_inner(txs, None, settings)
}

/// To isté ako [`export_qif`], len s **obdobím od–do** (MMEX 1.9.3).
/// Hranice sú `(rok, mesiac, deň)` z [`PeriodBound`] a obe sú
/// **inclusive**. Záznam mimo okna nie je chyba — je započítaný do
/// `skipped`. `from > to` je menovitá `qif_export_bad_period`. Dátum
/// záznamu sa validuje pred filtrom, takže poškodený záznam neskončí
/// ticho v `skipped`.
pub fn export_qif_period(
    txs: &[QifExportTx],
    from: PeriodBound,
    to: PeriodBound,
    settings: &QifExportSettings,
) -> Result<QifExportReport, QifExportError> {
    export_qif_inner(txs, Some((from, to)), settings)
}
