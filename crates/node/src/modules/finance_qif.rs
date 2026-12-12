//! **WI 224 (F19, D-136):** QIF import — **parser + náhľad (preview) bez
//! zápisu**. Podklad: doc 1019 §6 (QIF: úvodná riadka `!Type:Bank|Cash|CCard`,
//! záznamy oddelené samostatným riadkom `^`, kódy riadkov `D T N P M L S E $`).
//! Kód MMEX sa pri tom **nečítal** (clean-room, D-104) — QIF je verejný
//! výmenný formát a jeho pravidlá sú opísané v doc 1019 §6.
//!
//! # Čo tento rez **je** a čo **nie**
//!
//! Je to **náhľad, nie importér**. Žiadny append do ledgeru, žiadne `fin_*`,
//! žiadne REST route, žiadne migrácie (D-100), žiadne ID-rezolvovanie
//! kategórií/účtov — to je až F19d. Preview parsovaním ukáže, čo import urobí
//! (počet záznamov, sumy, rozdelenia, chyby); rozhodnutie o západe padne až
//! s ďalšou kartou.
//!
//! # Rozhodnutia tohto rezu (doslovne na karte WI 224)
//!
//! - **Typ súboru:** uzavretá trojica `!Type:Bank`, `!Type:Cash`,
//!   `!Type:CCard`. Iný `!Type:` je menovitá chyba `qif_unsupported_type`,
//!   chýbajúca úvodná riadka je `qif_no_type`. QIF má **jeden typ na súbor** —
//!   druhá a ďalšia `!Type:` je `qif_multi_type` (nie tichý prepis).
//! - **Kódovanie:** vstup MUSÍ byť UTF-8 (BOM sa strpýva, CRLF sa toleruje —
//!   `str::lines()`). Pri neplatných UTF-8 bajtoch menovitá `qif_not_utf8`;
//!   preklad kódovania je samostatné rozhodnutie, nezametáme ho ticho.
//! - **Prázdne riadky a `!` hlavičky:** prázdne riadky sa preskočia **ticho**
//!   (každý súbor končí novelou — varovať pri nej by bolo šum). Riadok
//!   začínajúci `!` okrem `!Type:` (`!Account:`, `!Vendor:`) sa preskočí
//!   s varovaním `qif_header_ignored`.
//! - **Peniaze:** i64 minor units, **nikdy f64** (D-35/D-68). Suma sa
//!   Sumu parsuje zdieľaný `parse_amount_i64` z [`finance_csv`](super::finance_csv)
//!   — grupovací znak je ten druhý z `,`/`.`. QIF koreň má tečku, preto je
//!   `decimal_sep` default `'.'`; ponechávame ho ako **parameter** (nie
//!   natvrdo), lebo QIF writer v lokale písať čiarku môže. Počet desatinných
//!   miest je **nastaviteľná mierka `currency_scale`** (0..=4, default 2,
//!   D-135) — **nikdy nie natvrdo 2**; mimo rozsahu menovitá `qif_bad_scale`.
//!   Nulová suma je platná hodnota, nie chyba.
//! - **Formát dátumu:** zdieľaná uzavretá trojica [`DateFormat`] z CSV rezu
//!   (YYYY-MM-DD / DD.MM.YYYY / MM/DD/YYYY). QIF má v koreni `MM/DD/YYYY`,
//!   preto je to aj default `QifSettings`; formát ale volí používateľ,
//!   nehádame ho. Dátum je povinný: bez riadka `D` → `qif_missing_date`,
//!   zlý formát → `qif_bad_date`.
//! - **Kategória XOR prevod:** `L` je kategória (`Parent:Child`) alebo prevod
//!   `[Názov účtu]`. Oboje naraz v jednom zázname je chyba `qif_category_and_transfer`
//!   — dve pravdy o jednom peniazi. V rozdelení (`S`/`E`/`$`) hodnotu
//!   uchovávame doslovne (aj s hranatými zátvorkami), aby náhľad neprišiel
//!   o to, čo napísal súbor; prevod v rozdelení rezolvuje až F19d.
//! - **Rozdelenie (split):** `S` kategória + suma na ďalšom riadku, `E`
//!   (zvyšok) rovnako, `$` viacriadkový blok párov `kategória:suma`. Ak
//!   záznam obsahuje split, súčet rozdelení sa MUSÍ rovnať sume `T` presne
//!   v minor units — nezhoda je `qif_split_mismatch` (detail uvádza obe
//!   čísla). Split bez `T` je `qif_split_without_total`; pár bez sumy je
//!   `qif_split_missing_amount`. Zámerná prísnosť: QIF špecifikácia miestami
//!   necháva `E` bez sumy (zvyšok sa dopočítava) — **nedopočítavame**,
//!   náhľad povie, že súbor je neúplný, a rozhodne človek.
//! - **Neznámy kód riadku:** varovanie `qif_unknown_line`, **nie** chyba —
//!   QIF writeri pridávajú kódy, čitateľ má ostať tolerantný.
//! - **Dopyt záznamov:** `max_records` parameter (default 100 000) →
//!   `qif_too_many_records`. Veľkosť bajtov stráža volajúci (preview dostáva
//!   bytes); REST wiring bude čerpať limit z uzlovej konfigurácie, až príde.
//!
//! Chyby sú menovité (D-64). Per-záznamové zlyhania (zlý dátum, suma,
//! rozdelenie) **neukončujú** náhľad — zbierajú sa do `errors` s číslom
//! záznamu a **nesčítavajú sa** do súčtov; štrukturálne zlyhanie (kódovanie,
//! typ súboru, strop) áno.

use crate::modules::finance_csv::{
    parse_amount_i64, parse_date, AmountError, DateFormat, MAX_CURRENCY_SCALE,
};
use serde::Serialize;

/// Defaultný strop počtu záznamov náhľadu (rozhodnutie karty WI 224).
pub const DEFAULT_MAX_QIF_RECORDS: usize = 100_000;

/// Typ QIF súboru — uzavretá trojica (doc 1019 §6). Iný `!Type:` sa
/// neprepráva na „Bank“: je to menovitá chyba, nie tichý default (D-64).
#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum QifType {
    /// Bežný účet (`!Type:Bank`).
    Bank,
    /// Hotovosť (`!Type:Cash`).
    Cash,
    /// Kreditná karta (`!Type:CCard`).
    CCard,
}

impl QifType {
    /// Parsovanie z hodnoty za `!Type:`. Presná zhoda — QIF definuje
    /// presne tieto tri hodnoty.
    pub fn parse(value: &str) -> Result<Self, QifError> {
        match value {
            "Bank" => Ok(Self::Bank),
            "Cash" => Ok(Self::Cash),
            "CCard" => Ok(Self::CCard),
            other => Err(QifError::UnsupportedType {
                value: other.to_string(),
            }),
        }
    }

    /// Kanonický zápis hodnoty pre `!Type:`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bank => "Bank",
            Self::Cash => "Cash",
            Self::CCard => "CCard",
        }
    }
}

/// Nastavenia náhľadu QIF (ekvivalent MMEX QIF exportných nastavení,
/// doc 1019 §6).
#[derive(Debug, Clone)]
pub struct QifSettings {
    /// Formát dátumu (default `MM/DD/YYYY` — koreň QIF).
    pub date_format: DateFormat,
    /// Desatinný znak (default `.`); grupovací je ten druhý z `,`/`.`.
    pub decimal_sep: char,
    /// Počet desatinných miest meny (D-135: mierka **nie je** tichá konštanta;
    /// rozsah 0..=4, default 2, mimo neho menovitá `qif_bad_scale`).
    pub currency_scale: usize,
    /// Strop počtu záznamov náhľadu.
    pub max_records: usize,
}

impl QifSettings {
    /// Validácia nastavení; momentálne mierka meny (D-135) — rovnaký vzor
    /// ako `CsvSettings::validate`, rovnaký strop [`MAX_CURRENCY_SCALE`].
    pub fn validate(&self) -> Result<(), QifError> {
        if self.currency_scale > MAX_CURRENCY_SCALE {
            return Err(QifError::BadScale {
                value: self.currency_scale,
            });
        }
        Ok(())
    }
}

impl Default for QifSettings {
    fn default() -> Self {
        Self {
            date_format: DateFormat::Mdy,
            decimal_sep: '.',
            currency_scale: 2,
            max_records: DEFAULT_MAX_QIF_RECORDS,
        }
    }
}

/// Menovité štrukturálne chyby parsera (D-64).
#[derive(Debug, PartialEq, Eq)]
pub enum QifError {
    /// Prázdny vstup (ani úvodná riadka).
    Empty,
    /// Vstup nie je platný UTF-8.
    NotUtf8,
    /// Úvodná riadka neobsahuje `!Type:`.
    NoType,
    /// `!Type:` mimo uzavretej trojice `Bank|Cash|CCard`.
    UnsupportedType { value: String },
    /// V súbore je viac ako jedna `!Type:` — QIF má jeden typ na súbor.
    MultiType,
    /// Mierka meny mimo rozsahu 0..=4 (D-135).
    BadScale { value: usize },
    /// Prekročený strop počtu záznamov.
    TooManyRecords { limit: usize },
}

impl std::fmt::Display for QifError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => write!(f, "qif_empty: prázdny vstup"),
            Self::NotUtf8 => write!(
                f,
                "qif_not_utf8: vstup nie je platný UTF-8 (preklad kódovania je samostatné rozhodnutie — WI 224)"
            ),
            Self::NoType => write!(
                f,
                "qif_no_type: chýba úvodná riadka `!Type:` (QIF ju vyžaduje ako prvú)"
            ),
            Self::UnsupportedType { value } => write!(
                f,
                "qif_unsupported_type: typ `{value}` nie je podporený (dovolené: Bank, Cash, CCard)"
            ),
            Self::MultiType => write!(
                f,
                "qif_multi_type: v súbore je viacero `!Type:` — jeden QIF súbor má jeden typ"
            ),
            Self::BadScale { value } => write!(
                f,
                "qif_bad_scale: mierka meny {value} je mimo rozsahu 0..=4 (D-135)"
            ),
            Self::TooManyRecords { limit } => write!(
                f,
                "qif_too_many_records: viac záznamov ako limit {limit}"
            ),
        }
    }
}

impl std::error::Error for QifError {}

/// Jedna čiara rozdelenia (split). `category_path` je cesta po `:` tak,
/// ako ju napísal súbor — pre prevod v rozdelení vrátane hranatých zátvoriek.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct QifSplit {
    pub category_path: String,
    pub amount_i64: i64,
}

/// Platný záznam náhľadu — kanonické hodnoty, žiadne ID (rezolvovanie je F19d).
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct QifRecord {
    /// Poradie záznamu v súbore, 1-based; prázdne bloky (len `^`) číslo nežerú.
    pub record_no: usize,
    pub year: i64,
    pub month: u32,
    pub day: u32,
    /// i64 minor units; kladná = príjem, záporná = výdaj. Pri rozdelení je to
    /// súčet rozdelení (rovný `T`, inak záznam zlyhal).
    pub amount_i64: i64,
    /// Cesta kategórie po `:` (MMEX `Parent:Child`); `None` pri prevode.
    pub category_path: Option<String>,
    /// Cieľový účet prevodu `L[Názov]`; `None` pri bežnej kategórii.
    pub transfer_account: Option<String>,
    pub payee: String,
    pub memo: String,
    pub number: String,
    /// Čiary rozdelenia; prázdne = záznam bez splitu.
    pub splits: Vec<QifSplit>,
}

/// Chyba jedného záznamu náhľadu (poradie záznamu + menovitý kód).
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct QifRowError {
    pub record_no: usize,
    pub code: &'static str,
    pub detail: String,
}

/// Výsledok náhľadu: čo import urobí, bez zápisu.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct QifPreview {
    pub qif_type: QifType,
    /// Počet neprázdnych záznamových blokov v súbore (platných aj chybných).
    pub total_records: usize,
    pub records: Vec<QifRecord>,
    pub errors: Vec<QifRowError>,
    pub warnings: Vec<String>,
    /// Súčet kladných kanonických sum (i64 minor units).
    pub income_total_i64: i64,
    /// Súčet záporných kanonických sum (i64 minor units, záporné číslo).
    pub expense_total_i64: i64,
}

/// Kód riadku = prvý znak, hodnota = zvyšok orezaný. `None` pre prázdny
/// riadok (ten volajúci preskočí).
fn split_line(line: &str) -> Option<(char, &str)> {
    let code = line.chars().next()?;
    let value = match line.get(1..) {
        Some(rest) => rest.trim(),
        None => "",
    };
    Some((code, value))
}

/// `L[Názov účtu]` → názov prevodového účtu; inak `None` (kategória).
fn transfer_account(value: &str) -> Option<String> {
    let inner = value.strip_prefix('[')?.strip_suffix(']')?;
    Some(inner.trim().to_string())
}

/// Ďalšia riadka je suma rozdelenia: QIF ju píše **bez kódového písmena**,
/// preto ju spoznávame podľa vodivého znamienka / bodky / číslice.
fn amount_like(line: &str) -> bool {
    matches!(line.chars().next(), Some(c) if c == '+' || c == '-' || c == '.' || c.is_ascii_digit())
}

/// Riadka je pár `kategória:suma` (forma viacriadkového splitu `$`):
/// obsahuje `:` a posledný segment je číselne tvarovaný.
fn pair_like(line: &str) -> bool {
    let Some(pos) = line.rfind(':') else {
        return false;
    };
    let amount = &line[pos + 1..];
    !amount.is_empty()
        && amount.chars().any(|c| c.is_ascii_digit())
        && amount
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | '+' | '-'))
}

/// Rozklad páru `kategória:suma` — suma je **posledný** segment, lebo
/// samotná kategória obsahuje `:` (cesta `Parent:Child`).
fn split_pair(line: &str) -> Option<(&str, &str)> {
    let pos = line.rfind(':')?;
    let category = line[..pos].trim();
    let amount = line[pos + 1..].trim();
    (!category.is_empty() && !amount.is_empty()).then_some((category, amount))
}

/// Menovitý kód per-záznamovej chyby sumy (rovnaká mapa ako CSV rez).
fn amount_code(error: &AmountError) -> &'static str {
    match error {
        AmountError::Empty => "qif_amount_empty",
        AmountError::Grouping => "qif_amount_grouping",
        AmountError::Precision => "qif_amount_precision",
        AmountError::Overflow => "qif_amount_overflow",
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
                .push("qif_total_overflow: súčet prekročil i64, hodnota je nasýtená".to_string());
        }
    }
}

/// Parsovanie jedného záznamu (bloku riadkov medzi `^`). Prvé zlyhanie
/// ukončí záznam (jeden záznam = jedna pravda o tom, prečo neplatí);
/// varovania vytlačené pred ním ostávajú v `warnings`.
fn parse_record(
    record_no: usize,
    lines: &[&str],
    settings: &QifSettings,
    warnings: &mut Vec<String>,
) -> Result<QifRecord, QifRowError> {
    let row_error = |code: &'static str, detail: String| QifRowError {
        record_no,
        code,
        detail,
    };

    let mut date: Option<&str> = None;
    let mut total: Option<&str> = None;
    let mut number = String::new();
    let mut payee = String::new();
    let mut memo = String::new();
    let mut category: Option<String> = None;
    let mut transfer: Option<String> = None;
    let mut splits: Vec<QifSplit> = Vec::new();
    let mut conflict = false;

    let mut i = 0usize;
    while i < lines.len() {
        let line = lines[i];
        let Some((code, value)) = split_line(line) else {
            i += 1;
            continue;
        };
        match code {
            'D' => date = Some(value),
            'T' => total = Some(value),
            'N' => number = value.to_string(),
            'P' => payee = value.to_string(),
            'M' => memo = value.to_string(),
            'L' => {
                if let Some(account) = transfer_account(value) {
                    if category.is_some() {
                        conflict = true;
                    }
                    transfer = Some(account);
                } else if !value.is_empty() {
                    if transfer.is_some() {
                        conflict = true;
                    }
                    category = Some(value.to_string());
                }
            }
            'S' | 'E' => {
                if value.is_empty() {
                    return Err(row_error(
                        "qif_split_missing_category",
                        format!("riadok `{line}` definuje rozdelenie bez kategórie"),
                    ));
                }
                // suma rozdelenia je samostatná riadka **bez** kódového písmena
                if i + 1 >= lines.len() || !amount_like(lines[i + 1]) {
                    return Err(row_error(
                        "qif_split_missing_amount",
                        format!("rozdelenie `{value}` nemá sumu na nasledujúcom riadku"),
                    ));
                }
                let amount_line = lines[i + 1];
                i += 1;
                let amount = parse_amount_i64(
                    amount_line,
                    settings.decimal_sep,
                    settings.currency_scale,
                )
                .map_err(|e| {
                    row_error(amount_code(&e), format!("rozdelenie `{value}`: {e}"))
                })?;
                splits.push(QifSplit {
                    category_path: value.to_string(),
                    amount_i64: amount,
                });
            }
            '$' => {
                // viacriadkový split: prvý pár je na riadku `$`, ďalšie
                // nasledujú, kým má riadka tvar páru `kategória:suma`
                let mut block: Vec<&str> = Vec::new();
                if !value.is_empty() {
                    block.push(value);
                }
                while i + 1 < lines.len() && pair_like(lines[i + 1]) {
                    i += 1;
                    block.push(lines[i]);
                }
                if block.is_empty() {
                    return Err(row_error(
                        "qif_split_missing_amount",
                        "riadok `$` neobsahuje ani jeden pár `kategória:suma`".to_string(),
                    ));
                }
                for entry in block {
                    let Some((path, raw)) = split_pair(entry) else {
                        return Err(row_error(
                            "qif_split_missing_amount",
                            format!("riadok `{entry}` viacriadkového splitu nie je pár `kategória:suma`"),
                        ));
                    };
                    let amount = parse_amount_i64(raw, settings.decimal_sep, settings.currency_scale)
                        .map_err(|e| {
                            row_error(amount_code(&e), format!("rozdelenie `{path}`: {e}"))
                        })?;
                    splits.push(QifSplit {
                        category_path: path.to_string(),
                        amount_i64: amount,
                    });
                }
            }
            '!' => warnings.push(format!(
                "qif_header_ignored: riadok `{line}` vo vnútri záznamu nie je `!Type:` a sa preskakuje"
            )),
            _ => warnings.push(format!(
                "qif_unknown_line: záznam {record_no} má riadok `{line}` s neznámym kódom `{code}` a ignoruje ho"
            )),
        }
        i += 1;
    }

    let Some(date_raw) = date else {
        return Err(row_error(
            "qif_missing_date",
            "záznam neobsahuje riadok `D` — dátum je povinný".to_string(),
        ));
    };
    let (year, month, day) = parse_date(date_raw, settings.date_format)
        .map_err(|e| row_error("qif_bad_date", e.to_string()))?;

    if conflict {
        return Err(row_error(
            "qif_category_and_transfer",
            "záznam má kategóriu aj prevod `[účet]` naraz — zvoľ jedno".to_string(),
        ));
    }

    let amount_i64 = if splits.is_empty() {
        let Some(raw) = total else {
            return Err(row_error(
                "qif_missing_amount",
                "záznam neobsahuje riadok `T` — suma je povinná".to_string(),
            ));
        };
        parse_amount_i64(raw, settings.decimal_sep, settings.currency_scale)
            .map_err(|e| row_error(amount_code(&e), e.to_string()))?
    } else {
        let Some(raw) = total else {
            return Err(row_error(
                "qif_split_without_total",
                format!("záznam má {} rozdelení, ale chýba súčet `T`", splits.len()),
            ));
        };
        let sum = parse_amount_i64(raw, settings.decimal_sep, settings.currency_scale)
            .map_err(|e| row_error(amount_code(&e), e.to_string()))?;
        // súčet rozdelení so strážou pretečenia (i64, nikdy f64 — D-35)
        let parts_sum = splits
            .iter()
            .try_fold(0i64, |acc, split| acc.checked_add(split.amount_i64))
            .ok_or_else(|| {
                row_error(
                    "qif_amount_overflow",
                    "súčet rozdelení je mimo rozsahu i64 minor units".to_string(),
                )
            })?;
        if parts_sum != sum {
            return Err(row_error(
                "qif_split_mismatch",
                format!("súčet rozdelení {parts_sum} != suma T {sum} (minor units)"),
            ));
        }
        sum
    };

    Ok(QifRecord {
        record_no,
        year,
        month,
        day,
        amount_i64,
        category_path: category,
        transfer_account: transfer,
        payee,
        memo,
        number,
        splits,
    })
}

/// Náhľad QIF bez zápisu: úvodná riadka → záznamy oddelené `^` → validácia
/// záznamov → súčty + varovania. Per-záznamové zlyhania sa zbierajú,
/// nesčítavajú do súčtov a neukončujú náhľad.
pub fn preview_qif(bytes: &[u8], settings: &QifSettings) -> Result<QifPreview, QifError> {
    settings.validate()?;
    let body = bytes.strip_prefix("\u{feff}".as_bytes()).unwrap_or(bytes);
    let text = std::str::from_utf8(body).map_err(|_| QifError::NotUtf8)?;
    // `str::lines()` zvláda CRLF aj osamotený CR na konci riadky
    let lines: Vec<&str> = text.lines().map(str::trim).collect();

    // úvodná riadka: prvá neprázdna riadka súboru MUSÍ byť `!Type:`
    let head = lines
        .iter()
        .position(|l| !l.is_empty())
        .ok_or(QifError::Empty)?;
    let head_line = lines[head];
    let type_value = head_line.strip_prefix("!Type:").ok_or(QifError::NoType)?;
    let qif_type = QifType::parse(type_value.trim())?;

    let mut warnings: Vec<String> = Vec::new();
    let mut blocks: Vec<Vec<&str>> = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    for &line in &lines[head + 1..] {
        if line.is_empty() {
            // prázdna riadka: preskočíme ticho (koncová novela nie je chyba)
            continue;
        }
        if line == "^" {
            // samostatný `^` uzatvára záznam; prázdny záznam sa preskočí
            if !current.is_empty() {
                blocks.push(std::mem::take(&mut current));
            }
            continue;
        }
        if line.starts_with("!Type:") {
            return Err(QifError::MultiType);
        }
        if line.starts_with('!') {
            warnings.push(format!(
                "qif_header_ignored: riadok `{line}` nie je `!Type:` a sa preskakuje (doc 1019 §6)"
            ));
            continue;
        }
        current.push(line);
    }
    if !current.is_empty() {
        // posledný záznam bez uvádzacieho `^` (QIF writeri ho často nepíšu)
        blocks.push(current);
    }

    if blocks.len() > settings.max_records {
        return Err(QifError::TooManyRecords {
            limit: settings.max_records,
        });
    }

    let mut preview = QifPreview {
        qif_type,
        total_records: blocks.len(),
        records: Vec::new(),
        errors: Vec::new(),
        warnings,
        income_total_i64: 0,
        expense_total_i64: 0,
    };

    for (idx, block) in blocks.iter().enumerate() {
        let record_no = idx + 1;
        match parse_record(record_no, block, settings, &mut preview.warnings) {
            Ok(record) => {
                if record.amount_i64 >= 0 {
                    add_total(
                        &mut preview.income_total_i64,
                        record.amount_i64,
                        &mut preview.warnings,
                    );
                } else {
                    add_total(
                        &mut preview.expense_total_i64,
                        record.amount_i64,
                        &mut preview.warnings,
                    );
                }
                preview.records.push(record);
            }
            Err(error) => preview.errors.push(error),
        }
    }

    Ok(preview)
}
