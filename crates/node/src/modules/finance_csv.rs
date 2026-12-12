//! **WI 222 (F19, D-134):** CSV import — **parser + mapovanie stĺpcov +
//! náhľad (preview) bez zápisu**. Podklad: doc 1019 §6 (MMEX-kompatibilné
//! CSV: voľné poradie stĺpcov, polia Dátum/Príjemca/Suma/Výber/Vklad/
//! Kategória/Poznámky/Číslo/Tagy/Farba/`UDF:<id>`/„Nepoužiť“, nastavenia
//! oddeľovač `, ; | tab`, desatinný znak, formát dátumu, otočenie znamienka,
//! detekcia duplikátov dátum+suma+príjemca/poznámka od MMEX 1.9.2).
//!
//! # Čo tento rez **je** a čo **nie**
//!
//! Je to **náhľad, nie importér**. Žiadny append do ledgeru, žiadne `fin_*`,
//! žiadne REST route, žiadne migrácie (D-100), žiadne ID-rezolvovanie
//! kategórií/účtov — to je až F19d. Preview validuje a ukáže, čo import
//! urobí; rozhodnutie o západe padne až s ďalšou kartou.
//!
//! # Rozhodnutia tohto rezu (doslovne na karte WI 222)
//!
//! - **Kódovanie:** vstup MUSÍ byť UTF-8 (BOM sa strpýva). Windows-1250
//!   (doc 1019 §6 ho menuje) sa v tomto reze **neprepráva** — pri neplatných
//!   UTF-8 bajtoch menovitá chyba `csv_not_utf8`. Preklad je samostatné
//!   rozhodnutie (závisí od detect-encoding knižnice), nezametáme ho ticho.
//! - **Oddeľovač:** uzavretá množina `, ; | TAB` (doc 1019 §6). Explicitný
//!   parameter má prednosť; bez neho detekcia z prvej neprázdnej riadky podľa
//!   najviac výskytov. Nula výskytov → `csv_no_delimiter` (jednostĺpcový CSV
//!   pre import transakcií nedáva zmysel).
//! - **Peniaze:** i64 minor units, **nikdy f64** (D-35/D-68). Desatinný znak
//!   explicitný z nastavenia (`.` alebo `,`); grupovací znak je ten druhý a
//!   grupy musia mať presne 3 číslice (inak `csv_amount_grouping`). Počet
//!   desatinných miest je **nastaviteľná mierka `currency_scale`** (0..=4,
//!   default 2; D-135 — nie tichá konštanta, MMEX má meny s 0–4 decimálmi),
//!   prekročenie = `csv_amount_precision`, overflow strážený pred parsovaním
//!   (`csv_amount_overflow`). **Nulová suma je platná hodnota**, nie chyba
//!   (D-135).
//! - **Znamienko (kanonické):** príjem kladný, výdaj záporný. `Suma` (+/−)
//!   ako napísaná; `Výber` kladná hodnota → záporný kanon; `Vklad` kladná →
//!   kladný. `invert_sign` (doc 1019 §6 „otočiť znamienko“) aplikujeme
//!   naposledy. Riadok s vyplneným `Výber` aj `Vklad` naraz → chyba riadku
//!   `csv_row_conflict` (MMEX to nepripúšťa, dve pravdy o jednom peniazi).
//! - **Smer slovom (WI 240, D-140, N-1):** stĺpec `Typ`/`Type` kanonizuje
//!   [`Field::Direction`]. Export (WI 225) píše smer slovom a `Sumu` kladnú,
//!   takže bez tohto poľa sa výdaj vráti ako príjem. Detaily (uzavretá
//!   množina hodnôt, konflikt so znamienkom) v sekcii *Reverzný pár* nižšie.
//! - **Formát dátumu:** uzavretá trojica `YYYY-MM-DD`, `DD.MM.YYYY`,
//!   `MM/DD/YYYY` (doc 1019 §6: formát volí používateľ — nehádame).
//! - **Mapovanie:** uzavretá tokenová tabuľka slovenských + anglických hlavičiek
//!   z doc 1019 §6 (MF-6: žiadne voľné reťazce, uzavrité tabuľky). Neznámy
//!   stĺpec = `ignored_column` (voľné poradie a „Nepoužiť“ sú štandard MMEX),
//!   `UDF:*` = `ignored_udf`, `Farba` = `ignored_color`. Explicitné mapovanie
//!   klienta je autoritatívne pre menované stĺpce, zvyšok ide automaticky.
//! - **Duplikáty:** detekcia v rámci súboru kľúčom (dátum, suma, príjemca,
//!   poznámka) — MMEX 1.9.2. Varovanie `duplicate_row`, **nie** chyba:
//!   duplikát vidí človek v náhľade a rozhodne.
//! - **Dopyt riadkov:** `max_rows` parameter (default 100 000) →
//!   `csv_too_many_rows`. Veľkosť bajtov stráža volajúci (preview dostáva
//!   bytes); REST wiring bude čerpať limit z uzlovej konfigurácie, až príde.
//!
//! # Reverzný pár s exportom (WI 240, D-140)
//!
//! Round-trip test WI 238 ukázal tri stĺpce, ktoré export (WI 225) píše a
//! import nevedel pojmenovať. Obe strany sa opravili tu a v
//! [`finance_csv_export`](crate::modules::finance_csv_export):
//!
//! - **`Typ`/`Type` → [`Field::Direction`]** (N-1). Dovolené hodnoty sú
//!   **uzavretá množina** [`DIRECTION_TOKENS`]: `Withdrawal`/`Výber` →
//!   záporný kanon, `Deposit`/`Vklad` → kladný. Prázdna bunka smer
//!   **nehovorí** a suma sa prevezme tak, ako je napísaná. Neznáma hodnota
//!   je chyba riadku `csv_unknown_direction` (D-64), nie tichý default.
//!   Porovnanie je **case-insensitive a orezané** — tokenová tabuľka
//!   hlavičiek je case-insensitive tiež, a byť prísny na hodnote a tolerantný
//!   na hlavičke by bolo ľubovoľné. **Diakritika sa ale neprekladá:**
//!   `vyber` nie je `výber`. Preklad bez diakritiky je otvorená množina
//!   (preklepy, morfológia) a nemáme preň rozhodnutie — odpoveďou je
//!   menovitá chyba, nie hádanie.
//! - **Smer a znamienko musia súhlasiť** (N-1). `Suma` s explicitným
//!   znamienkom je tvrdenie o smere: `-5,00` + `Withdrawal` je zhoda,
//!   `-5,00` + `Deposit` sú dve pravdy o jednom peniazi → chyba riadku
//!   `csv_direction_conflict`. Bez znamienka (export píše magnitúdu)
//!   rozhoduje slovo. Stĺpce `Výber`/`Vklad` sú znamienko samy o sebe,
//!   preto rovnaká zhoda platí aj proti nim.
//! - **`Direction` nie je režim sumy** (N-1). `MapError::AmountModeConflict`
//!   strážia naďalej výlučne dvojicu `Suma` × `Výber`/`Vklad`. `Suma` +
//!   `Typ` je legálna kombinácia — je to presne to, čo píše export — a `Typ`
//!   sám sumu nedefinuje: bez `Sumy`/`Výberu`/`Vkladu` odpovie
//!   `map_missing_field` (`amount|withdrawal|deposit`).
//! - **`Podkategória`/`Subcategory` → [`Field::Subcategory`]** (N-2). Export
//!   delí `Parent:Child:Grand` na `Kategória` = `Parent` a `Podkategória` =
//!   `Child:Grand`; import zlepí späť jednu cestu po `:`. Prázdna
//!   `Podkategória` = len `Kategória` (export to píše pri plochej ceste),
//!   prázdna `Kategória` = berie sa `Podkategória`. `Kategória` obsahujúca
//!   `:` a zároveň neprázdna `Podkategória` je chyba riadku
//!   `csv_category_conflict`: náš export `:` do `Kategórie` **nikdy**
//!   nedáva, takže taký súbor tvrdí celú cestu dvakrát a zlepiť ho znamenalo
//!   vymyslieť si poradie.
//!
//! Chyby sú menovité (D-64). Per-riadkové zlyhania (zlý dátum/suma/chýbajúca
//! kategória) **neukončujú** náhľad — zbierajú sa do `errors` s číslom
//! fyzického riadku; štrukturálne zlyhanie (uvádzka, kódovanie, mapovanie)
//! áno.

use serde::Serialize;
use std::collections::HashMap;

/// Defaultný strop počtu dátových riadkov náhľadu (rozhodnutie karty WI 222).
pub const DEFAULT_MAX_CSV_ROWS: usize = 100_000;

/// Uzavretá množina oddeľovačov (doc 1019 §6: `,` `;` `|` tab).
pub const CSV_DELIMITERS: [char; 4] = [',', ';', '|', '\t'];

/// Uzavretá množina desatinných znakov (doc 1019 §6: desatinný znak volí
/// používateľ). Grupovací znak je vždy ten druhý z dvojice.
pub const CSV_DECIMAL_SEPS: [char; 2] = ['.', ','];

/// Formát dátumu — uzavretá trojica, reťazce sú doslovné masky z doc 1019 §6.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateFormat {
    Ymd,
    Dmy,
    Mdy,
}

impl DateFormat {
    /// Parsovanie z reťazca nastavenia; neznázy tvar je menovitá chyba,
    /// nie tichý default (D-64).
    pub fn parse(s: &str) -> Result<Self, CsvError> {
        match s {
            "YYYY-MM-DD" => Ok(Self::Ymd),
            "DD.MM.YYYY" => Ok(Self::Dmy),
            "MM/DD/YYYY" => Ok(Self::Mdy),
            other => Err(CsvError::BadDateFormat {
                value: other.to_string(),
            }),
        }
    }

    fn sep(self) -> char {
        match self {
            Self::Ymd => '-',
            Self::Dmy => '.',
            Self::Mdy => '/',
        }
    }
}

/// Nastavenia náhľadu (ekvivalent MMEX CSV nastavení, doc 1019 §6).
#[derive(Debug, Clone)]
pub struct CsvSettings {
    /// Oddeľovač; `None` = detekcia z prvej neprázdnej riadky.
    pub delimiter: Option<char>,
    /// Desatinný znak (default `.`); grupovací je ten druhý.
    pub decimal_sep: char,
    /// Formát dátumu (default `YYYY-MM-DD`).
    pub date_format: DateFormat,
    /// Počet riadkov pred hlavičkou, ktoré sa preskočia (doc 1019 §6
    /// „počet riadkov hlavičky“; default 0).
    pub header_rows: usize,
    /// Otočenie znamienka (doc 1019 §6), aplikované naposledy.
    pub invert_sign: bool,
    /// Strop dátových riadkov.
    pub max_rows: usize,
    /// Počet desatinných miest meny (D-135: mierka **nie je** tichá konštanta
    /// — MMEX `CURRENCYFORMATS.DECIMALS` má meny s 0–4 miestami; default 2).
    /// Rozsah 0..=4, mimo neho menovitá `csv_bad_scale`.
    pub currency_scale: usize,
}

/// Najväčšia povolená mierka meny (decimály v MMEX `CURRENCYFORMATS`).
pub const MAX_CURRENCY_SCALE: usize = 4;

impl CsvSettings {
    /// Validácia nastavení; momentálne mierka meny (D-135).
    pub fn validate(&self) -> Result<(), CsvError> {
        if self.currency_scale > MAX_CURRENCY_SCALE {
            return Err(CsvError::BadScale {
                value: self.currency_scale,
            });
        }
        Ok(())
    }
}

impl Default for CsvSettings {
    fn default() -> Self {
        Self {
            delimiter: None,
            decimal_sep: '.',
            date_format: DateFormat::Ymd,
            header_rows: 0,
            invert_sign: false,
            max_rows: DEFAULT_MAX_CSV_ROWS,
            currency_scale: 2,
        }
    }
}

/// Menovité štrukturálne chyby parsera (D-64).
#[derive(Debug, PartialEq, Eq)]
pub enum CsvError {
    /// Prázdny vstup (ani hlavička).
    Empty,
    /// Vstup nie je platný UTF-8 — Windows-1250 sa v tomto reze neprepráva.
    NotUtf8,
    /// Neuzavretá úvodzovka (RFC-4180); `row_no` = riadok, kde pole začalo.
    BadQuote { row_no: usize },
    /// Ani jeden kandidát `, ; | TAB` sa v prvej riadke nevyskytol.
    NoDelimiter,
    /// Hlavička chýba alebo je prázdna.
    NoHeader,
    /// Riadok má viac buniek ako hlavička.
    TooManyColumns {
        row_no: usize,
        expected: usize,
        got: usize,
    },
    /// Prekročený strop dátových riadkov.
    TooManyRows { limit: usize },
    /// Neznámy formát dátumu v nastavení (uzavretá trojica).
    BadDateFormat { value: String },
    /// Mierka meny mimo rozsahu 0..=4 (D-135).
    BadScale { value: usize },
}

impl std::fmt::Display for CsvError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => write!(f, "csv_empty: prázdny vstup"),
            Self::NotUtf8 => write!(
                f,
                "csv_not_utf8: vstup nie je platný UTF-8 (Windows-1250 sa v tomto reze neprepráva — doc 1019 §6, rozhodnutie WI 222)"
            ),
            Self::BadQuote { row_no } => {
                write!(f, "csv_bad_quote: neuzavretá úvodzovka na riadku {row_no}")
            }
            Self::NoDelimiter => write!(
                f,
                "csv_no_delimiter: v prvej riadke nie je žiadny z oddeľovačov `, ; | TAB`"
            ),
            Self::NoHeader => write!(f, "csv_no_header: chýba hlavička stĺpcov"),
            Self::TooManyColumns {
                row_no,
                expected,
                got,
            } => write!(
                f,
                "csv_too_many_columns: riadok {row_no} má {got} buniek, hlavička definuje {expected}"
            ),
            Self::TooManyRows { limit } => {
                write!(f, "csv_too_many_rows: viac dátových riadkov ako limit {limit}")
            }
            Self::BadDateFormat { value } => write!(
                f,
                "csv_bad_date_format: neznámy formát dátumu `{value}` (dovolené: YYYY-MM-DD, DD.MM.YYYY, MM/DD/YYYY)"
            ),
            Self::BadScale { value } => write!(
                f,
                "csv_bad_scale: mierka meny {value} je mimo rozsahu 0..=4 (MMEX CURRENCYFORMATS.DECIMALS)"
            ),
        }
    }
}

impl std::error::Error for CsvError {}

/// Kanonické pole importu (uzavretá množina; klientske mená sa mapujú
/// tokenovou tabuľkou, nikdy nie voľným reťazcom do kódu — MF-6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Field {
    Date,
    Payee,
    Amount,
    Withdrawal,
    Deposit,
    /// Smer transakcie slovom (`Typ`/`Type`) — **nie** režim sumy (WI 240).
    Direction,
    Category,
    /// Druhý stĺpec kategórie (`Podkategória`/`Subcategory`); zlepí sa s
    /// `Category` na jednu cestu (WI 240).
    Subcategory,
    Notes,
    Number,
    Tags,
    Ignore,
}

impl Field {
    /// Parsovanie kanonického mena z explicitného mapovania klienta.
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "date" => Self::Date,
            "payee" => Self::Payee,
            "amount" => Self::Amount,
            "withdrawal" => Self::Withdrawal,
            "deposit" => Self::Deposit,
            "direction" => Self::Direction,
            "category" => Self::Category,
            "subcategory" => Self::Subcategory,
            "notes" => Self::Notes,
            "number" => Self::Number,
            "tags" => Self::Tags,
            "ignore" => Self::Ignore,
            _ => return None,
        })
    }

    fn label(self) -> &'static str {
        match self {
            Self::Date => "date",
            Self::Payee => "payee",
            Self::Amount => "amount",
            Self::Withdrawal => "withdrawal",
            Self::Deposit => "deposit",
            Self::Direction => "direction",
            Self::Category => "category",
            Self::Subcategory => "subcategory",
            Self::Notes => "notes",
            Self::Number => "number",
            Self::Tags => "tags",
            Self::Ignore => "ignore",
        }
    }
}

/// Smer transakcie zo stĺpca `Typ`/`Type` (WI 240, N-1). Uzavretá dvojica:
/// export (WI 225) píše práve tieto dva tokeny a slovenské varianty sú ich
/// podoby, ktoré dok 1019 §6 menuje pod tým istým stĺpcom.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Peniaze odišli → kanonická suma je záporná.
    Withdrawal,
    /// Peniaze prišli → kanonická suma je kladná.
    Deposit,
}

/// Uzavretá tokenová tabuľka **hodnôt** stĺpca `Typ` (orezané,
/// case-insensitive). `withdrawal`/`deposit` sú doslovné hodnoty exportu
/// ([`TYPE_WITHDRAWAL`](crate::modules::finance_csv_export::TYPE_WITHDRAWAL)
/// a
/// [`TYPE_DEPOSIT`](crate::modules::finance_csv_export::TYPE_DEPOSIT)),
/// ktoré export **neprekladá** (D-136); `výber`/`vklad` prijímame preto, lebo
/// slovenský MMEX CSV píše slovenské mená a zahodiť ich ako neznámy smer by
/// bol tá istá chyba, ktorú WI 240 opravuje. Diakritika sa **neprekladá**:
/// `vyber` nie je `výber` — preklad bez diakritiky je otvorená množina
/// preklepov a nemáme preň rozhodnutie, takže odpoveďou je menovitá chyba
/// `csv_unknown_direction` (D-64), nie hádanie.
pub const DIRECTION_TOKENS: &[(&str, Direction)] = &[
    ("withdrawal", Direction::Withdrawal),
    ("výber", Direction::Withdrawal),
    ("deposit", Direction::Deposit),
    ("vklad", Direction::Deposit),
];

impl Direction {
    /// Parsovanie hodnoty bunky: trim + case-insensitive (rovnako ako
    /// tokenová tabuľka hlavičiek). `None` = neznámy token, z ktorého
    /// volajúci urobí chybu riadku `csv_unknown_direction`.
    pub fn parse(s: &str) -> Option<Self> {
        let norm = s.trim().to_lowercase();
        DIRECTION_TOKENS
            .iter()
            .find(|(token, _)| *token == norm)
            .map(|(_, dir)| *dir)
    }

    /// Kanonické meno pre doklad (varovanie/chyba).
    pub fn label(self) -> &'static str {
        match self {
            Self::Withdrawal => "withdrawal",
            Self::Deposit => "deposit",
        }
    }
}

/// Explicitné mapovanie jedného stĺpca (klientske vstupy, mená uzamknuté
/// tokenovou tabuľkou hlavičiek / `Field::parse`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnMap {
    pub column: String,
    pub field: String,
}

/// Menovité chyby mapovania.
#[derive(Debug, PartialEq, Eq)]
pub enum MapError {
    /// Klientske mapovanie používa pole mimo uzavretej množiny.
    UnknownField { field: String },
    /// Klientske mapovanie menuje stĺpec, ktorý v hlavičke nie je.
    UnknownColumn { column: String },
    /// Dva stĺpce mapujú na to isté kanonické pole.
    DuplicateField {
        field: &'static str,
        columns: Vec<String>,
    },
    /// `Suma` a zároveň `Výber`/`Vklad` — dve pravdy o jednom peniazi.
    /// `Typ`/`Type` ([`Field::Direction`]) tu **nie je** režim sumy: `Suma` +
    /// `Typ` je legálna kombinácia, ktorú píše export WI 225 (WI 240).
    AmountModeConflict,
    /// Chýba povinné pole; `missing` je menovitý zoznam.
    MissingField { missing: Vec<&'static str> },
}

impl std::fmt::Display for MapError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownField { field } => write!(
                f,
                "map_unknown_field: pole `{field}` nie je kanonické (dovolené: date, payee, amount, withdrawal, deposit, direction, category, subcategory, notes, number, tags, ignore)"
            ),
            Self::UnknownColumn { column } => {
                write!(f, "map_unknown_column: stĺpec `{column}` nie je v hlavičke")
            }
            Self::DuplicateField { field, columns } => write!(
                f,
                "map_duplicate_field: pole `{field}` mapované viackrát (stĺpce: {})",
                columns.join(", ")
            ),
            Self::AmountModeConflict => write!(
                f,
                "map_conflict: `Suma` a zároveň `Výber`/`Vklad` — zvoľ jeden režim sumy (`Typ`/`Type` režim sumy nie je; ten sa mapuje na `direction`)"
            ),
            Self::MissingField { missing } => write!(
                f,
                "map_missing_field: chýba {}",
                missing
                    .iter()
                    .map(|m| format!("`{m}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
}

impl std::error::Error for MapError {}

/// Výsledok mapovania: pozície kanonických polí v riadku + varovania.
#[derive(Debug)]
pub struct ColumnPlan {
    /// `(index bunky, pole)` — `Ignore` tu nie je.
    pub fields: Vec<(usize, Field)>,
    pub warnings: Vec<String>,
}

/// Uzavretá tokenová tabuľka hlavičiek (slovenské + anglické mená z
/// doc 1019 §6; case-insensitive, po orezaní). Prázdne pole = „Nepoužiť“.
/// `Typ`/`Type` a `Podkategória`/`Subcategory` tu patria preto, lebo ich
/// **export WI 225 píše** — bez nich by export a import neboli reverzný pár
/// (WI 240, N-1 a N-2).
const HEADER_TOKENS: &[(&[&str], Field)] = &[
    (&["dátum", "date"], Field::Date),
    (&["príjemca", "payee"], Field::Payee),
    (&["suma", "amount"], Field::Amount),
    (&["výber", "withdrawal"], Field::Withdrawal),
    (&["vklad", "deposit"], Field::Deposit),
    (&["typ", "type"], Field::Direction),
    (&["kategória", "category"], Field::Category),
    (&["podkategória", "subcategory"], Field::Subcategory),
    (&["poznámky", "notes", "memo"], Field::Notes),
    (&["číslo", "number", "ref"], Field::Number),
    (&["tagy", "tags"], Field::Tags),
    (&["nepoužiť", "do not use"], Field::Ignore),
    (&["farba", "color"], Field::Ignore),
];

/// Nájdi token pre hlavičku (trim + case-insensitive). Vracia pole a príznak,
/// či išlo o „Farba“ (varovanie) — `UDF:*` volajúci ošetrí pred volaním.
fn match_header(cell: &str) -> Option<Field> {
    let norm = cell.trim().to_lowercase();
    HEADER_TOKENS
        .iter()
        .find_map(|(tokens, field)| tokens.iter().any(|t| *t == norm).then_some(*field))
}

/// Zmapuj hlavičku na kanonické polí. `explicit` je autoritatívne pre
/// menované stĺpce; zvyšok sa mapuje automaticky tokenovou tabuľkou.
pub fn map_columns(
    header: &[String],
    explicit: Option<&[ColumnMap]>,
) -> Result<ColumnPlan, MapError> {
    let mut warnings: Vec<String> = Vec::new();
    let mut fields: Vec<(usize, Field)> = Vec::new();

    // 1) explicitné mapovanie klienta (uzamknuté mená stĺpcov + Field::parse)
    let mut explicit_idx: Vec<usize> = Vec::new();
    if let Some(maps) = explicit {
        for m in maps {
            let field = Field::parse(&m.field).ok_or_else(|| MapError::UnknownField {
                field: m.field.clone(),
            })?;
            let idx = header
                .iter()
                .position(|h| h.trim().eq_ignore_ascii_case(m.column.trim()))
                .ok_or_else(|| MapError::UnknownColumn {
                    column: m.column.clone(),
                })?;
            explicit_idx.push(idx);
            if field != Field::Ignore {
                fields.push((idx, field));
            }
        }
    }

    // 2) automatické mapovanie zvyšných stĺpcov tokenovou tabuľkou
    for (idx, cell) in header.iter().enumerate() {
        if explicit_idx.contains(&idx) {
            continue;
        }
        let trimmed = cell.trim();
        if trimmed.to_lowercase().starts_with("udf:") {
            warnings.push(format!(
                "ignored_udf: stĺpec `{trimmed}` (vlastné pole MMEX) sa v tomto reze ignoruje"
            ));
            continue;
        }
        match match_header(trimmed) {
            Some(Field::Ignore) => {
                let is_color = trimmed.to_lowercase().starts_with("farba")
                    || trimmed.to_lowercase() == "color";
                warnings.push(if is_color {
                    format!("ignored_color: stĺpec `{trimmed}` sa ignoruje (farba nie je súčasťou F18 modelu)")
                } else {
                    format!("ignored_column: stĺpec `{trimmed}` explicitne označený na nepoužitie")
                });
            }
            Some(field) => fields.push((idx, field)),
            None => warnings.push(format!(
                "ignored_column: stĺpec `{trimmed}` nie je známy a sa ignoruje (doc 1019 §6: voľné poradie, „Nepoužiť“)"
            )),
        }
    }

    // 3) kontrola duplicitného poľa
    let mut seen: HashMap<Field, Vec<usize>> = HashMap::new();
    for (idx, field) in &fields {
        seen.entry(*field).or_default().push(*idx);
    }
    for (field, idxs) in &seen {
        if idxs.len() > 1 {
            return Err(MapError::DuplicateField {
                field: field.label(),
                columns: idxs.iter().map(|i| header[*i].clone()).collect(),
            });
        }
    }

    // 4) povinné polia + režim sumy (presne jeden: amount XOR
    //    withdrawal/deposit). `Direction` do tohto výpočtu **nepatrí** —
    //    hovorí smer, nie kde je suma, preto `Suma` + `Typ` nie je konflikt
    //    (je to výstup exportu WI 225) a `Typ` sám o sebe nesplní povinnú
    //    sumu (WI 240).
    let has = |f: Field| seen.contains_key(&f);
    if has(Field::Amount) && (has(Field::Withdrawal) || has(Field::Deposit)) {
        return Err(MapError::AmountModeConflict);
    }
    let amount_mode = has(Field::Amount) || has(Field::Withdrawal) || has(Field::Deposit);
    let mut missing: Vec<&'static str> = Vec::new();
    if !has(Field::Date) {
        missing.push("date");
    }
    if !has(Field::Category) {
        missing.push("category");
    }
    if !amount_mode {
        missing.push("amount|withdrawal|deposit");
    }
    if !missing.is_empty() {
        return Err(MapError::MissingField { missing });
    }

    fields.sort_by_key(|(idx, _)| *idx);
    Ok(ColumnPlan { fields, warnings })
}

/// Fyzický riadok: číslo riadku (1-based, fyzická línia začiatku) + bunky.
#[derive(Debug)]
pub struct PhysicalRow {
    pub row_no: usize,
    pub cells: Vec<String>,
}

/// Stavový automat RFC-4180: úvodzovky `"` (zdvojená `""` = escape),
/// novely vnútri úvodzoviek patria do bunky. Vracia všetky riadky vrátane
/// prázdnych (prázdna riadka = jedna prázdna bunka; volajúci ju preskočí).
fn parse_cells(text: &str, delimiter: char) -> Result<Vec<PhysicalRow>, CsvError> {
    let mut rows: Vec<PhysicalRow> = Vec::new();
    let mut cells: Vec<String> = Vec::new();
    let mut cell = String::new();
    let mut in_quotes = false;
    let mut row_start_line = 1usize;
    let mut line = 1usize;
    let mut chars = text.chars().peekable();

    while let Some(c) = chars.next() {
        match c {
            '"' if in_quotes && chars.peek() == Some(&'"') => {
                cell.push('"');
                chars.next();
            }
            '"' => {
                in_quotes = !in_quotes;
            }
            '\n' => {
                if in_quotes {
                    cell.push('\n');
                } else {
                    cells.push(std::mem::take(&mut cell));
                    rows.push(PhysicalRow {
                        row_no: row_start_line,
                        cells: std::mem::take(&mut cells),
                    });
                    line += 1;
                    row_start_line = line;
                }
            }
            '\r' => {
                if in_quotes {
                    cell.push('\r');
                } else if chars.peek() == Some(&'\n') {
                    chars.next();
                    // CRLF = jedna novela; počítame ju raz (pri \n)
                    cells.push(std::mem::take(&mut cell));
                    rows.push(PhysicalRow {
                        row_no: row_start_line,
                        cells: std::mem::take(&mut cells),
                    });
                    line += 1;
                    row_start_line = line;
                } else {
                    cell.push('\r');
                }
            }
            d if d == delimiter && !in_quotes => {
                cells.push(std::mem::take(&mut cell));
            }
            other => cell.push(other),
        }
    }
    if in_quotes {
        return Err(CsvError::BadQuote {
            row_no: row_start_line,
        });
    }
    // posledná riadka bez novely
    if !cell.is_empty() || !cells.is_empty() {
        cells.push(cell);
        rows.push(PhysicalRow {
            row_no: row_start_line,
            cells,
        });
    }
    Ok(rows)
}

/// Detekcia oddeľovača z prvej neprázdnej riadky: najviac výskytov z
/// `, ; | TAB`; viaže poradie CSV_DELIMITERS pri rovnakom počte.
fn detect_delimiter(first_line: &str) -> Result<char, CsvError> {
    let mut best: Option<(usize, char)> = None;
    for d in CSV_DELIMITERS {
        let n = first_line.matches(d).count();
        if n > 0 && best.is_none_or(|(bn, _)| n > bn) {
            best = Some((n, d));
        }
    }
    best.map(|(_, d)| d).ok_or(CsvError::NoDelimiter)
}

/// Parsovanie CSV na fyzické riadky (BOM, kódovanie, oddeľovač, úvodzovky).
pub fn parse_csv(
    bytes: &[u8],
    settings: &CsvSettings,
) -> Result<(Vec<PhysicalRow>, char), CsvError> {
    let body = bytes.strip_prefix("\u{feff}".as_bytes()).unwrap_or(bytes);
    let text = std::str::from_utf8(body).map_err(|_| CsvError::NotUtf8)?;
    if text.trim().is_empty() {
        return Err(CsvError::Empty);
    }
    let delimiter = match settings.delimiter {
        Some(d) => {
            if !CSV_DELIMITERS.contains(&d) {
                return Err(CsvError::NoDelimiter);
            }
            d
        }
        None => {
            let first = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
            detect_delimiter(first)?
        }
    };
    let rows = parse_cells(text, delimiter)?;
    if rows.is_empty() {
        return Err(CsvError::Empty);
    }
    Ok((rows, delimiter))
}

/// Menovité chyby sumy (nikdy f64 — D-35).
#[derive(Debug, PartialEq, Eq)]
pub enum AmountError {
    /// Prázdna / bez číslic.
    Empty,
    /// Grupovanie nesedí (grupa ≠ 3 číslice) alebo nepatrí grupovaciemu znaku.
    Grouping,
    /// Viac ako 2 desatinné miesta.
    Precision,
    /// Hodnota mimo i64 minor units.
    Overflow,
}

impl std::fmt::Display for AmountError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => write!(f, "csv_amount_empty: suma je prázdna alebo bez číslic"),
            Self::Grouping => write!(
                f,
                "csv_amount_grouping: grupovanie tisícov musí mať grupy presne 3 číslice"
            ),
            Self::Precision => write!(
                f,
                "csv_amount_precision: suma má viac desatinných miest ako mierka meny (`currency_scale`)"
            ),
            Self::Overflow => write!(f, "csv_amount_overflow: suma mimo rozsahu i64 minor units"),
        }
    }
}

impl std::error::Error for AmountError {}

/// Parsovanie sumy na i64 minor units. `decimal_sep` z nastavenia, grupovací
/// znak je ten druhý z `,`/`.`. Znamienko len vodivé (MMEX CSV nepoužíva
/// trailing). Bez f64, bez zaokrúhľovania.
pub fn parse_amount_i64(text: &str, decimal_sep: char, scale: usize) -> Result<i64, AmountError> {
    let t = text.trim();
    if t.is_empty() {
        return Err(AmountError::Empty);
    }
    let (neg, rest) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let group_sep = if decimal_sep == '.' { ',' } else { '.' };

    // desatinná časť: presne jedna výskyt decimal_sep
    let mut parts = rest.splitn(2, decimal_sep);
    let int_part = parts.next().unwrap_or("");
    let frac_part = parts.next().unwrap_or("");
    if parts.next().is_some() {
        return Err(AmountError::Grouping); // dva desatinné znaky
    }
    if frac_part.len() > scale {
        return Err(AmountError::Precision);
    }
    if !frac_part.chars().all(|c| c.is_ascii_digit()) {
        return Err(AmountError::Grouping);
    }

    // celá časť: povolené len číslice a grupovací znak; grupy presne 3
    if int_part.is_empty() && frac_part.is_empty() {
        return Err(AmountError::Empty);
    }
    let mut digits = String::new();
    if !int_part.is_empty() {
        for (gi, group) in int_part.split(group_sep).enumerate() {
            if group.is_empty() || !group.chars().all(|c| c.is_ascii_digit()) {
                return Err(AmountError::Grouping);
            }
            // prvá grupa smie byť ľubovoľne dlhá (bez grupovania je to
            // normálny zápis); jej dĺžku rieši až stráž overflow. Ostatné
            // grupy musia mať presne 3 číslice.
            let ok_len = if gi == 0 { true } else { group.len() == 3 };
            if !ok_len {
                return Err(AmountError::Grouping);
            }
            digits.push_str(group);
        }
    }
    // číslic pred desatinou + `scale` desatinných miest → overflow stráž
    let frac_padded = format!("{:0<width$}", frac_part, width = scale);
    digits.push_str(&frac_padded);
    let digits = digits.trim_start_matches('0');
    // nula nie je chyba (D-135): „0.00“ po orezaní vodiacich núl neobsahuje
    // číslice — hodnota je 0 bez znamienka
    if digits.is_empty() {
        return Ok(0);
    }
    if digits.len() > 19 {
        return Err(AmountError::Overflow);
    }
    let value: i64 = digits.parse::<i64>().map_err(|_| AmountError::Overflow)?;
    if neg {
        value.checked_neg().ok_or(AmountError::Overflow)
    } else {
        Ok(value)
    }
}

/// Menovitá chyba dátumu.
#[derive(Debug, PartialEq, Eq)]
pub struct DateError {
    pub value: String,
    pub reason: &'static str,
}

impl std::fmt::Display for DateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "csv_bad_date: `{}` — {}", self.value, self.reason)
    }
}

impl std::error::Error for DateError {}

fn is_leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap(y) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Parsovanie dátumu podľa uzavretej masky; validácia mesiaca/dňa/vpriestupného
/// roku. Vracia `(year, month, day)`.
pub fn parse_date(text: &str, fmt: DateFormat) -> Result<(i64, u32, u32), DateError> {
    let bad = |reason: &'static str| DateError {
        value: text.to_string(),
        reason,
    };
    let t = text.trim();
    let parts: Vec<&str> = t.split(fmt.sep()).collect();
    if parts.len() != 3
        || parts
            .iter()
            .any(|p| p.is_empty() || !p.chars().all(|c| c.is_ascii_digit()))
    {
        return Err(bad(
            "formát vyžaduje tri číselné časti oddeľované znakom masky",
        ));
    }
    let a: i64 = parts[0].parse().map_err(|_| bad("číslo mimo i64"))?;
    let b: i64 = parts[1].parse().map_err(|_| bad("číslo mimo i64"))?;
    let c: i64 = parts[2].parse().map_err(|_| bad("číslo mimo i64"))?;
    let (y, m, d) = match fmt {
        DateFormat::Ymd => (a, b, c),
        DateFormat::Dmy => (c, b, a),
        DateFormat::Mdy => (c, a, b),
    };
    if !(1..=12).contains(&m) {
        return Err(bad("mesiac mimo 1..12"));
    }
    let m = m as u32;
    if d < 1 || d > days_in_month(y, m) as i64 {
        return Err(bad("deň mimo rozsahu mesiaca (vrátane priestupného roku)"));
    }
    Ok((y, m, d as u32))
}

/// Chyba jedného riadka náhľadu (číslo fyzického riadku + menovitý kód).
#[derive(Serialize, Debug, PartialEq, Eq)]
pub struct RowError {
    pub row_no: usize,
    pub code: &'static str,
    pub detail: String,
}

/// Platný riadok náhľadu — kanonické hodnoty, žiadne ID (rezolvovanie je F19d).
#[derive(Serialize, Debug, PartialEq, Eq)]
pub struct PreviewRow {
    pub row_no: usize,
    pub year: i64,
    pub month: u32,
    pub day: u32,
    /// i64 minor units; kladná = príjem, záporná = výdaj (rozhodnutie karty).
    pub amount_i64: i64,
    /// Cesta kategórie po `:` (MMEX `Parent:Child`); segmenty, nie ID.
    pub category_path: Vec<String>,
    pub payee: String,
    pub notes: String,
    pub number: String,
    pub tags: String,
}

/// Kľúč, podľa ktorého sa dva riadky počítajú za **týn istý** (MMEX 1.9.2:
/// dátum + suma + príjemca + poznámka; príjemca a poznámka case-insensitive,
/// lebo aj unikátne indexy v knihe kľúčujú `lower(...)` — `fin_payee_name`).
///
/// **Jediné miesto tejto definície (D-37).** Náhľad na ňom varuje
/// (`duplicate_row`) a **zápis** (WI 345) na nej preskočí druhý výskyt
/// toho istého riadku. Opsť pravidlo „čo je duplikát“ na druhé miesto by
/// raz znamenalo náhľad, ktorý klame o tom, čo import urobí.
pub type DuplicateKey = (i64, u32, u32, i64, String, String);

pub fn duplicate_key(row: &PreviewRow) -> DuplicateKey {
    (
        row.year,
        row.month,
        row.day,
        row.amount_i64,
        row.payee.to_lowercase(),
        row.notes.to_lowercase(),
    )
}

/// Výsledok náhľadu: čo import urobí, bez zápisu.
///
/// **WI 391 (aditivita):** kľúče `income_total_minor`, `expense_total_minor`,
/// `columns`, `header_rows`, `delimiter`, `currency_scale` sú **aditívne** —
/// žiadne existujúce pole sa nemaže ani nepremenuje.
#[derive(Serialize, Debug)]
pub struct CsvPreview {
    pub total_rows: usize,
    pub rows: Vec<PreviewRow>,
    pub errors: Vec<RowError>,
    pub warnings: Vec<String>,
    /// Súčet kladných kanonických sum (i64 minor units).
    /// **Deprecated (WI 391, D-35/D-68):** na drôte je JSON číslo;
    /// kanonické pre FE je `income_total_minor`. Odstrániť po prechode FE.
    pub income_total_i64: i64,
    /// Súčet záporných kanonických sumi (i64 minor units, záporné číslo).
    /// **Deprecated (WI 391, D-35/D-68):** kanonické je `expense_total_minor`.
    /// Odstrániť po prechode FE.
    pub expense_total_i64: i64,
    /// **WI 391 (D-35/D-68, aditívne):** ten istý súčet ako reťazec minor
    /// units (`i64::to_string`), bez rizika straty presnosti v JS.
    pub income_total_minor: String,
    /// **WI 391 (D-35/D-68, aditívne):** súčet záporných sum ako reťazec
    /// minor units (so znamienkom, napr. `"-1250"`).
    pub expense_total_minor: String,
    /// **WI 391 (aditívne):** mená stĺpcov z hlavičky **tak, ako ich vidí
    /// uzol** — po preskočení `header_rows` riadkov, pri efektívnom
    /// oddeľovači, orezané o biely znak (rovnaká normalizácia ako
    /// porovnanie hlavičky v `map_columns`). FE (WI 362) tak vidí hlavičku
    /// uzla a nemôže sa s ňou rozísť.
    pub columns: Vec<String>,
    /// **WI 391 (aditívne):** efektívny počet riadkov hlavičky, ktorý
    /// náhľad použil (explicitný, inak default 0).
    pub header_rows: usize,
    /// **WI 391 (aditívne):** efektívny oddeľovač — explicitný, alebo
    /// detekovaný z prvej neprázdnej riadky (`parse_csv`).
    pub delimiter: String,
    /// **WI 391 (aditívne, D-75):** mierka meny, v ktorej náhľad počíta
    /// sumy. Klient ju nesmie poslať a náhľad nemá účet, z ktorého by sa
    /// čítala — náhľad počíta pri default a tu ju menovito hlási.
    pub currency_scale: usize,
}

/// Spojené zlyhanie náhľadu: štrukturálna chyba CSV alebo mapovania.
#[derive(Debug)]
pub enum PreviewError {
    Csv(CsvError),
    Map(MapError),
}

impl std::fmt::Display for PreviewError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Csv(e) => write!(f, "{e}"),
            Self::Map(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for PreviewError {}

/// Tvrdenie o znamienku, ktoré **už vstupný riadok obsahuje** (WI 240, N-1).
/// `Unknown` je suma napísaná ako magnitúda bez znamienka — presne to píše
/// export WI 225, a v tom prípade rozhoduje slovo v `Typ`. Explicitné
/// znamienko v `Sume` a stĺpec `Výber`/`Vklad` sú tvrdenia; `Typ` k nim musí
/// súhlasiť, inak je riadok `csv_direction_conflict`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SignClaim {
    Unknown,
    Positive,
    Negative,
}

/// Náhľad CSV bez zápisu: parser → mapovanie → validácia riadkov → súčty +
/// varovania duplikátov. Per-riadkové zlyhania sa zbierajú, nesčítavajú do
/// súčtov a neukončujú náhľad. Smer (`Typ`) sa uplatní **pred** `invert_sign`
/// a kategória sa skladá z `Kategória` + `Podkategória` (WI 240).
pub fn preview_csv(
    bytes: &[u8],
    settings: &CsvSettings,
    mapping: Option<&[ColumnMap]>,
) -> Result<CsvPreview, PreviewError> {
    settings.validate().map_err(PreviewError::Csv)?;
    // **WI 391:** oddeľovač sa neprehadzuje — náhľad ho vracia v `delimiter`.
    let (rows, delimiter) = parse_csv(bytes, settings).map_err(PreviewError::Csv)?;

    // preskoč header_rows riadkov pred hlavičkou
    let mut it = rows.into_iter();
    let mut header: Option<PhysicalRow> = None;
    let mut data: Vec<PhysicalRow> = Vec::new();
    let mut skipped = 0usize;
    for row in it.by_ref() {
        if row.cells.len() == 1 && row.cells[0].trim().is_empty() {
            continue; // prázdna riadka
        }
        if skipped < settings.header_rows {
            skipped += 1;
            continue;
        }
        header = Some(row);
        break;
    }
    let header = header.ok_or(PreviewError::Csv(CsvError::NoHeader))?;
    if header.cells.iter().all(|c| c.trim().is_empty()) {
        return Err(PreviewError::Csv(CsvError::NoHeader));
    }
    for row in it {
        if row.cells.len() == 1 && row.cells[0].trim().is_empty() {
            continue;
        }
        data.push(row);
    }
    if data.len() > settings.max_rows {
        return Err(PreviewError::Csv(CsvError::TooManyRows {
            limit: settings.max_rows,
        }));
    }

    let plan = map_columns(&header.cells, mapping).map_err(PreviewError::Map)?;
    let col = |f: Field| plan.fields.iter().find(|(_, fl)| *fl == f).map(|(i, _)| *i);
    let cell_at = |row: &PhysicalRow, idx: Option<usize>| -> String {
        idx.and_then(|i| row.cells.get(i))
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    };

    let mut preview = CsvPreview {
        total_rows: data.len(),
        rows: Vec::new(),
        errors: Vec::new(),
        warnings: plan.warnings.clone(),
        income_total_i64: 0,
        expense_total_i64: 0,
        // **WI 391 (aditívne):** reťazcové súčty sa doplnia na konci.
        income_total_minor: String::new(),
        expense_total_minor: String::new(),
        // Hlavička tak, ako ju vidí uzol: trim = normalizácia z `map_columns`.
        columns: header.cells.iter().map(|c| c.trim().to_string()).collect(),
        header_rows: settings.header_rows,
        delimiter: delimiter.to_string(),
        currency_scale: settings.currency_scale,
    };

    for row in &data {
        if row.cells.len() > header.cells.len() {
            return Err(PreviewError::Csv(CsvError::TooManyColumns {
                row_no: row.row_no,
                expected: header.cells.len(),
                got: row.cells.len(),
            }));
        }
        let date = match parse_date(&cell_at(row, col(Field::Date)), settings.date_format) {
            Ok(v) => v,
            Err(e) => {
                preview.errors.push(RowError {
                    row_no: row.row_no,
                    code: "csv_bad_date",
                    detail: e.to_string(),
                });
                continue;
            }
        };
        // --- kategória: `Kategória` + `Podkategória` (WI 240, N-2) ---------
        // Export WI 225 delí `Parent:Child:Grand` na `Kategória` = `Parent`
        // a `Podkategória` = `Child:Grand`; import zlepí späť jednu cestu.
        // Prázdna `Podkategória` je plochá cesta (export ju píše prázdnu),
        // prázdna `Kategória` = berie sa sama `Podkategória`. `Kategória`
        // s `:` a zároveň neprázdna `Podkategória` sú dve pravdy o ceste:
        // export `:` do `Kategórie` **nikdy** nedáva, takže taký súbor je
        // cudzí a zlepovať ho znamenalo vymyslieť si poradie → menovitá
        // chyba (D-64).
        let cat_raw = cell_at(row, col(Field::Category));
        let sub_raw = cell_at(row, col(Field::Subcategory));
        let cat_joined = if cat_raw.contains(':') && !sub_raw.is_empty() {
            preview.errors.push(RowError {
                row_no: row.row_no,
                code: "csv_category_conflict",
                detail: format!(
                    "`Kategória` `{cat_raw}` obsahuje `:` a `Podkategória` `{sub_raw}` nie je prázdna — export dáva `:` len do `Podkategórie`, takže obe bunky tvrdia celú cestu"
                ),
            });
            continue;
        } else if cat_raw.is_empty() {
            sub_raw.clone()
        } else if sub_raw.is_empty() {
            cat_raw.clone()
        } else {
            format!("{cat_raw}:{sub_raw}")
        };
        let path: Vec<String> = cat_joined
            .split(':')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if path.is_empty() {
            preview.errors.push(RowError {
                row_no: row.row_no,
                code: "csv_missing_category",
                detail: "kategória je povinná (doc 1019 §6)".to_string(),
            });
            continue;
        }

        // --- smer zo stĺpca `Typ`/`Type` (WI 240, N-1) --------------------
        // Prázdna bunka smer **nehovorí** (suma sa prevezme tak, ako je);
        // neznáma hodnota je menovitá chyba riadku, nie tichý default.
        let direction = match col(Field::Direction) {
            None => None,
            Some(di) => {
                let raw = cell_at(row, Some(di));
                if raw.is_empty() {
                    None
                } else {
                    match Direction::parse(&raw) {
                        Some(d) => Some(d),
                        None => {
                            preview.errors.push(RowError {
                                row_no: row.row_no,
                                code: "csv_unknown_direction",
                                detail: format!(
                                    "`Typ` `{raw}` nie je smer — dovolené hodnoty: {}",
                                    DIRECTION_TOKENS
                                        .iter()
                                        .map(|(token, _)| *token)
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                ),
                            });
                            continue;
                        }
                    }
                }
            }
        };

        // --- kanonická suma: režim sumy → magnitúda + tvrdenie o znamienku
        let (magnitude, claimed) = if let Some(ai) = col(Field::Amount) {
            let raw = cell_at(row, Some(ai));
            if raw.is_empty() {
                preview.errors.push(RowError {
                    row_no: row.row_no,
                    code: "csv_amount_empty",
                    detail: "stĺpec `Suma` je na riadku prázdny".to_string(),
                });
                continue;
            }
            match parse_amount_i64(&raw, settings.decimal_sep, settings.currency_scale) {
                Ok(v) => {
                    // Znamienko je súčasťou bunky: `-5,00` už tvrdí smer.
                    // `parse_amount_i64` nevráti `i64::MIN` (magnitúda mimo
                    // i64 je `csv_amount_overflow`), preto `abs()` nepretečie.
                    let claim = if raw.starts_with('-') {
                        SignClaim::Negative
                    } else if raw.starts_with('+') {
                        SignClaim::Positive
                    } else {
                        SignClaim::Unknown
                    };
                    (v.abs(), claim)
                }
                Err(e) => {
                    preview.errors.push(RowError {
                        row_no: row.row_no,
                        code: match e {
                            AmountError::Empty => "csv_amount_empty",
                            AmountError::Grouping => "csv_amount_grouping",
                            AmountError::Precision => "csv_amount_precision",
                            AmountError::Overflow => "csv_amount_overflow",
                        },
                        detail: e.to_string(),
                    });
                    continue;
                }
            }
        } else {
            let w_raw = cell_at(row, col(Field::Withdrawal));
            let d_raw = cell_at(row, col(Field::Deposit));
            if !w_raw.is_empty() && !d_raw.is_empty() {
                preview.errors.push(RowError {
                    row_no: row.row_no,
                    code: "csv_row_conflict",
                    detail: "riadok má vyplnený `Výber` aj `Vklad` naraz".to_string(),
                });
                continue;
            }
            // Stĺpec `Výber`/`Vklad` je tvrdenie o znamienko samo o sebe.
            let (raw, claim) = if !w_raw.is_empty() {
                (&w_raw, SignClaim::Negative)
            } else if !d_raw.is_empty() {
                (&d_raw, SignClaim::Positive)
            } else {
                preview.errors.push(RowError {
                    row_no: row.row_no,
                    code: "csv_amount_empty",
                    detail: "riadok nemá ani `Výber` ani `Vklad`".to_string(),
                });
                continue;
            };
            match parse_amount_i64(raw, settings.decimal_sep, settings.currency_scale) {
                Ok(v) => (v.abs(), claim),
                Err(e) => {
                    preview.errors.push(RowError {
                        row_no: row.row_no,
                        code: match e {
                            AmountError::Empty => "csv_amount_empty",
                            AmountError::Grouping => "csv_amount_grouping",
                            AmountError::Precision => "csv_amount_precision",
                            AmountError::Overflow => "csv_amount_overflow",
                        },
                        detail: e.to_string(),
                    });
                    continue;
                }
            }
        };

        // Smer a znamienko musia súhlasiť (WI 240, N-1). Bez tvrdenia
        // rozhoduje slovo; s tvrdením je nesúlad dvoma pravdami o jednom
        // peniazi → `csv_direction_conflict`, nie tichá voľba.
        let amount = match direction {
            None => match claimed {
                SignClaim::Negative => -magnitude,
                SignClaim::Positive | SignClaim::Unknown => magnitude,
            },
            Some(dir) => {
                let wants_negative = dir == Direction::Withdrawal;
                let agrees = match claimed {
                    SignClaim::Unknown => true,
                    SignClaim::Negative => wants_negative,
                    SignClaim::Positive => !wants_negative,
                };
                if !agrees {
                    preview.errors.push(RowError {
                        row_no: row.row_no,
                        code: "csv_direction_conflict",
                        detail: format!(
                            "`Typ` hovorí `{}`, ale suma je napísaná s opačným znamienkom — dve pravdy o jednom peniazi",
                            dir.label()
                        ),
                    });
                    continue;
                }
                if wants_negative {
                    -magnitude
                } else {
                    magnitude
                }
            }
        };
        let amount = if settings.invert_sign {
            match amount.checked_neg() {
                Some(n) => n,
                None => {
                    preview.errors.push(RowError {
                        row_no: row.row_no,
                        code: "csv_amount_overflow",
                        detail: "invert_sign cez i64::MIN".to_string(),
                    });
                    continue;
                }
            }
        } else {
            amount
        };

        preview.rows.push(PreviewRow {
            row_no: row.row_no,
            year: date.0,
            month: date.1,
            day: date.2,
            amount_i64: amount,
            category_path: path,
            payee: cell_at(row, col(Field::Payee)),
            notes: cell_at(row, col(Field::Notes)),
            number: cell_at(row, col(Field::Number)),
            tags: cell_at(row, col(Field::Tags)),
        });
        if amount >= 0 {
            preview.income_total_i64 += amount;
        } else {
            preview.expense_total_i64 += amount;
        }
    }

    // **WI 391 (D-35/D-68):** aditívne reťazcové súčty minor units — ten istý
    // i64 súčet, len bez rizika straty presnosti pri JSON čísle na FE.
    preview.income_total_minor = preview.income_total_i64.to_string();
    preview.expense_total_minor = preview.expense_total_i64.to_string();

    // duplikáty v rámci súboru (MMEX 1.9.2: dátum+suma+príjemca/poznámka)
    let mut seen: HashMap<DuplicateKey, Vec<usize>> = HashMap::new();
    for r in &preview.rows {
        seen.entry(duplicate_key(r)).or_default().push(r.row_no);
    }
    let mut dups: Vec<_> = seen.into_values().filter(|v| v.len() > 1).collect();
    dups.sort();
    for group in dups {
        preview.warnings.push(format!(
            "duplicate_row: rovnaké dátum+suma+príjemca+poznámka na riadkoch {}",
            group
                .iter()
                .map(|n| n.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }

    Ok(preview)
}
