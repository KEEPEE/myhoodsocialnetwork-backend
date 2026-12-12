//! Kurzy: `RateRecord` (datumovaná rada, nie jeden „aktuálny kurz“),
//! `CurrencyPair`, `Date` a **kanonický TEXT round-trip** (`rate_to_text` /
//! `rate_from_text`).
//!
//! D-35: kurz je `rust_decimal`, v SQLite sa ukladá ako kanonický TEXT,
//! nikdy REAL. Kanonický text je deterministický: bez exponentu, bez
//! zbytočných núl na konci, nula vždy „0“. Round-trip je bez straty.

use core::fmt;
use core::str::FromStr;

use rust_decimal::Decimal;

use crate::currency::Currency;
use crate::money::{FinanceError, Money};

// ---------------------------------------------------------------------------
// Date — kalendárny dátum bez závislosti od chrono (crate zostáva čisté)
// ---------------------------------------------------------------------------

/// Kalendárny dátum (rok, mesiac, deň). Historické kurzy sú **datumovaná
/// rada** (pair + date), nie jeden prepisovaný „aktuálny kurz“ — to je
/// súčasť zadania MYHSN-77.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Date {
    pub year: i32,
    pub month: u8,
    pub day: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DateError {
    InvalidFormat(String),
    InvalidDate { year: i32, month: u8, day: u8 },
}

impl fmt::Display for DateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DateError::InvalidFormat(s) => {
                write!(f, "neplatný formát dátumu: {s:?} (čakám YYYY-MM-DD)")
            }
            DateError::InvalidDate { year, month, day } => {
                write!(f, "neplatný dátum: {year:04}-{month:02}-{day:02}")
            }
        }
    }
}

impl std::error::Error for DateError {}

fn is_leap(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

pub(crate) fn days_in_month(year: i32, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

impl Date {
    pub fn new(year: i32, month: u8, day: u8) -> Result<Self, DateError> {
        if month == 0 || month > 12 || day == 0 || day > days_in_month(year, month) {
            return Err(DateError::InvalidDate { year, month, day });
        }
        Ok(Date { year, month, day })
    }

    /// ISO 8601 kalendárny dátum `YYYY-MM-DD`, prísne (4 číslice roka).
    pub fn from_iso(s: &str) -> Result<Self, DateError> {
        let b = s.as_bytes();
        if b.len() != 10
            || !b[..4].iter().all(u8::is_ascii_digit)
            || b[4] != b'-'
            || !b[5..7].iter().all(u8::is_ascii_digit)
            || b[7] != b'-'
            || !b[8..].iter().all(u8::is_ascii_digit)
        {
            return Err(DateError::InvalidFormat(s.to_string()));
        }
        let year: i32 = s[..4]
            .parse()
            .map_err(|_| DateError::InvalidFormat(s.to_string()))?;
        let month: u8 = s[5..7]
            .parse()
            .map_err(|_| DateError::InvalidFormat(s.to_string()))?;
        let day: u8 = s[8..]
            .parse()
            .map_err(|_| DateError::InvalidFormat(s.to_string()))?;
        Self::new(year, month, day)
    }

    pub fn to_iso(&self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

impl fmt::Display for Date {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_iso())
    }
}

// ---------------------------------------------------------------------------
// CurrencyPair
// ---------------------------------------------------------------------------

/// Menový pár `from → to`. `from == to` je modelová chyba → odmietame.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CurrencyPair {
    pub from: Currency,
    pub to: Currency,
}

impl CurrencyPair {
    pub fn new(from: Currency, to: Currency) -> Result<Self, FinanceError> {
        if from.is_same(&to) {
            return Err(FinanceError::InvalidPair(format!(
                "{} → {} (rovnaká mena)",
                from.code, to.code
            )));
        }
        Ok(CurrencyPair { from, to })
    }

    /// Textová podoba páru pre display a kľúče, napr. „EUR/CZK“.
    pub fn to_text(&self) -> String {
        format!("{}/{}", self.from.code, self.to.code)
    }
    // `from_text` zámerne neexistuje: text kódu neobsahuje škálu, a škála
    // vlastnej/krypto meny sa nedá z kódu zistiť (BTC má 8, TKN hocjakú).
    // Pár sa konštruuje z `Currency` objektov; F18a má pri obnove z DB k
    // dispozícii škálu v tabuľke mien.
}

impl fmt::Display for CurrencyPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_text())
    }
}

// ---------------------------------------------------------------------------
// RateRecord — datumovaný kurz
// ---------------------------------------------------------------------------

/// Kurz menového páru k dátumu. **Historické kurzy = datumovaná rada**
/// (pair + date); nikde sa neprepisuje jeden „aktuálny kurz“.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RateRecord {
    pub pair: CurrencyPair,
    pub date: Date,
    /// Kurz ako presný Decimal (D-35). Kurzy nemajú strop 8 — ten platí pre
    /// škálu **mien**; kurz môže mať ľubovoľnú presnosť do 28 miest Decimalu.
    pub rate: Decimal,
}

impl RateRecord {
    /// Kurz musí byť kladný (nula aj záporný kurz sú modelová chyba).
    pub fn new(pair: CurrencyPair, date: Date, rate: Decimal) -> Result<Self, FinanceError> {
        if rate.is_zero() || rate.is_sign_negative() {
            return Err(FinanceError::NonPositiveRate(rate.to_string()));
        }
        Ok(RateRecord { pair, date, rate })
    }
}

// ---------------------------------------------------------------------------
// Kanonický TEXT round-trip (D-35: TEXT, nikdy REAL)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RateParseError {
    Empty,
    /// Vedecký zápis („1.0e5“), REAL-štýl, NaN, inf, medzery, „+“,
    /// „5.“, „.5“ — čokoľvek mimo kanonickej gramatiky `^-?\d+(\.\d+)?$`.
    NotCanonical(String),
    /// Gramatika sedí, ale hodnota nepatrí do Decimalu (> 28 desatinných
    /// miest alebo mantissa > 96 bitov).
    OutOfRange(String),
}

impl fmt::Display for RateParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RateParseError::Empty => write!(f, "prázdny reťazec kurzu"),
            RateParseError::NotCanonical(s) => {
                write!(
                    f,
                    "nekanonický zápis kurzu: {s:?} (povoľujeme len ^-?\\d+(\\.\\d+)?$)"
                )
            }
            RateParseError::OutOfRange(s) => write!(f, "kurz mimo rozsahu Decimal: {s:?}"),
        }
    }
}

impl std::error::Error for RateParseError {}

/// Kanonický text kurzu: bez exponentu, bez zbytočných núl na konci,
/// záporná nula normalizovaná na „0“. Deterministický — dve rovnaké hodnoty
/// (aj s rôšnou vnútornou škálou, napr. 0,10 vs 0,1) dávajú **týnz text**.
pub fn rate_to_text(rate: Decimal) -> String {
    if rate.is_zero() {
        // aj „-0“ a „0.000“ → „0“, inak by round-trip nebol kanonický
        return "0".to_string();
    }
    // `normalize()` odstráni trailing zeros; `Display` Decimalu je vždy
    // plain notation (nikdy nepíše exponent) — testované na hraniciach.
    rate.normalize().to_string()
}

/// Prísny parser kanonickej textovej podoby. Odmietame: prázdny reťazec,
/// vedecký zápis (`1.0e5`, `1E+5`), REAL-štýl, `NaN`, `inf`, medzery,
/// kladné znamienko `+`, `5.`, `.5`, `1,5`, `0x10` — čokoľvek, čo nie je
/// `^-?\d+(\.\d+)?$`. (Parser je ručný, nie regex: istota, že sa nikde
/// nedostane float ani implicitné povolenie exponentu.)
pub fn rate_from_text(text: &str) -> Result<Decimal, RateParseError> {
    if text.is_empty() {
        return Err(RateParseError::Empty);
    }
    let b = text.as_bytes();
    let mut i = 0usize;
    if b[0] == b'-' {
        i = 1;
    }
    let int_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    if i == int_start {
        // žiadne číslice: kryje „NaN“, „inf“, „.5“, „+5“, „-“, medzery…
        return Err(RateParseError::NotCanonical(text.to_string()));
    }
    let mut frac_digits = 0usize;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let frac_start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == frac_start {
            return Err(RateParseError::NotCanonical(text.to_string())); // „5.“
        }
        frac_digits = i - frac_start;
    }
    if i != b.len() {
        // zvyšok: exponent (e/E), medzera, desatinná čiarka, hocico
        return Err(RateParseError::NotCanonical(text.to_string()));
    }
    if frac_digits > 28 {
        return Err(RateParseError::OutOfRange(text.to_string()));
    }
    Decimal::from_str(text).map_err(|_| RateParseError::OutOfRange(text.to_string()))
}

// ---------------------------------------------------------------------------
// convert — prepočet s JEDNÝM zaokrúhlením pri zápise (D-35)
// ---------------------------------------------------------------------------

/// Prepočet `Money` na inú menu kurzom `rate`.
///
/// **Zaokrúhli presne raz** (half-away-from-zero na škálu cieľovej meny) a
/// výsledok je hodnota, ktorá sa zapisuje — volajúci už nesmie zaokrúhliť
/// znovu a hodnota sa nikdy nedopočítava spätne inými kurzami (D-35).
///
/// `rate` musí byť kladný. Overflow i64 → chyba.
pub fn convert(amount: &Money, rate: Decimal, target: &Currency) -> Result<Money, FinanceError> {
    if rate.is_zero() || rate.is_sign_negative() {
        return Err(FinanceError::NonPositiveRate(rate_to_text(rate)));
    }
    let major = amount.to_decimal(); // presné
    let converted = major.checked_mul(rate).ok_or(FinanceError::Overflow)?; // presné
                                                                            // jediné zaokrúhlenie — priamo v odovzdanej hodnote:
    Money::from_decimal_rounded(converted, target)
}

/// **Jedna част reportu v base mene knihy (WI 389 MR2).**
///
/// Prevod **viacerých** čiastok (rôznych mien a mierok) do base meny knihy
/// tak, aby sa zaokrúhlilo **presne raz — na finálnom súčte**, nie po
/// jednotlivo. Toto je presne navigátorová doktrína
/// ([`crate::navigator`], riadky 15–29): `Σ round(xᵢ) ≠ round(Σ xᵢ)`, preto
/// sa tu sčítava **neprevedený presný súčin** každej čiastky a zaokrúhli sa
/// **raz na konci** (`Money::from_decimal_rounded`, half-away-from-zero na
/// škálu base meny).
///
/// Rozdiel oproti po volaní [`convert`] na každú čiastku zvlášť nie je
/// kozmetický: pri kurze, ktorý nedelí presne (napr. `0.0397`), by
/// po-čiastkové zaokrúhlenie posunulo súčet o couple-of-farthings a súčet
/// reportu by už nesedel so súčtom group. Report má jedno číslo za groupu,
/// preto jedno zaokrúhlenie za groupu.
///
/// `parts` = `(amount_minor, currency_scale, rate)` pre každú menu/pár, ktorý
/// má do base meny prispieť. Prázdny zoznam = `Err(EmptySum)` (neznamý
/// výsledok; volajúci report vie, že partial-less groupa má nulu, ale to
/// rieši až volajúci, nie táto funkcia). Záporný/nulový kurz = `NonPositiveRate`
/// (rovnaká invarianta ako v [`convert`]).
pub fn convert_group_to_base(
    parts: &[(i64, u8, Decimal)],
    target: &Currency,
) -> Result<Money, FinanceError> {
    if parts.is_empty() {
        return Err(FinanceError::EmptySum);
    }
    // Presný (nezaokrúhlený) súčet súčinov — žiadne medzikrokové zaokrúhlenie.
    let mut exact = Decimal::ZERO;
    for &(amount_minor, scale, rate) in parts {
        if rate.is_zero() || rate.is_sign_negative() {
            return Err(FinanceError::NonPositiveRate(rate_to_text(rate)));
        }
        let amount = Decimal::new(amount_minor, scale as u32); // presné
        let product = amount.checked_mul(rate).ok_or(FinanceError::Overflow)?; // presné
        exact = exact.checked_add(product).ok_or(FinanceError::Overflow)?;
    }
    // Jediné zaokrúhlenie — na finálnom súčte, na škálu base meny.
    Money::from_decimal_rounded(exact, target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn eur() -> Currency {
        Currency::iso("EUR").unwrap()
    }
    fn czk() -> Currency {
        Currency::iso("CZK").unwrap()
    }
    fn btc() -> Currency {
        Currency::custom("BTC", 8).unwrap()
    }

    // --- RateRecord / pair / date -----------------------------------------

    #[test]
    fn rate_record_is_dated_series_not_single_current() {
        // Dva kurzy toho istého páru k rôznym dátumom vedľa seba — model
        // explicitne podporuje históriu (pair + date).
        let pair = CurrencyPair::new(eur(), czk()).unwrap();
        let d1 = Date::from_iso("2026-11-18").unwrap();
        let d2 = Date::from_iso("2026-11-19").unwrap();
        let r1 = RateRecord::new(pair.clone(), d1, dec!(24.90)).unwrap();
        let r2 = RateRecord::new(pair.clone(), d2, dec!(25.10)).unwrap();
        assert_ne!(r1, r2);
        assert_eq!(pair.to_text(), "EUR/CZK");
        assert!(d1 < d2);
    }

    #[test]
    fn same_currency_pair_rejected() {
        assert!(CurrencyPair::new(eur(), Currency::iso("EUR").unwrap()).is_err());
    }

    #[test]
    fn non_positive_rate_rejected() {
        let pair = CurrencyPair::new(eur(), czk()).unwrap();
        let date = Date::from_iso("2026-11-19").unwrap();
        assert_eq!(
            RateRecord::new(pair.clone(), date, Decimal::ZERO),
            Err(FinanceError::NonPositiveRate("0".into()))
        );
        assert!(RateRecord::new(pair, date, dec!(-25.0)).is_err());
    }

    #[test]
    fn date_validation_leap_years() {
        assert!(Date::from_iso("2024-02-29").is_ok()); // prestupný
        assert_eq!(
            Date::from_iso("2023-02-29"),
            Err(DateError::InvalidDate {
                year: 2023,
                month: 2,
                day: 29
            })
        );
        assert!(Date::from_iso("2026-02-30").is_err());
        assert!(Date::from_iso("2026-13-01").is_err());
        assert!(Date::from_iso("2026-00-10").is_err());
        assert!(Date::from_iso("26-11-19").is_err()); // nie 4 číslice roka
        assert!(Date::from_iso("2026-11-19T00:00").is_err());
        assert_eq!(
            Date::new(1900, 2, 29),
            Err(DateError::InvalidDate {
                year: 1900,
                month: 2,
                day: 29
            })
        ); // 1900 nie je prestupný
        assert!(Date::new(2000, 2, 29).is_ok()); // 2000 je
        assert_eq!(Date::from_iso("2026-11-19").unwrap().to_iso(), "2026-11-19");
    }

    // --- kanonický TEXT round-trip ----------------------------------------

    #[test]
    fn text_round_trip_exact() {
        for s in [
            "25.123456",
            "0.00000001",
            "-24.9",
            "1",
            "0",
            "999999999999.999999999999",
        ] {
            let d = rate_from_text(s).unwrap();
            assert_eq!(rate_to_text(d), s, "round-trip {s}");
        }
    }

    #[test]
    fn canonical_text_collapses_equivalent_values() {
        // ekvivalentné hodnoty s rôšnou vnútornou škálou → rovnaký text
        assert_eq!(rate_to_text(rate_from_text("25.120").unwrap()), "25.12");
        assert_eq!(rate_to_text(rate_from_text("0.10").unwrap()), "0.1");
        assert_eq!(rate_to_text(rate_from_text("100.00").unwrap()), "100");
        assert_eq!(rate_to_text(rate_from_text("-0").unwrap()), "0");
        assert_eq!(rate_to_text(rate_from_text("0.000").unwrap()), "0");
        // 0,10 a 0,1 sú rovnaká hodnota → rovnaký kanonický text
        assert_eq!(
            rate_to_text(rate_from_text("0.10").unwrap()),
            rate_to_text(rate_from_text("0.1").unwrap())
        );
    }

    #[test]
    fn rejects_scientific_nan_inf_empty_and_real_style() {
        for bad in [
            "", " ", "  ", "1.0e5", "1e5", "1E+5", "1e-5", "NaN", "nan", "inf", "-inf", "+25.5",
            "25.5.5", "1,5", "0x10", "5.", ".5", "-", "--5", "25.5 ", " 25.5", "٢٥", "1_000",
        ] {
            assert!(rate_from_text(bad).is_err(), "malo byť odmietnuté: {bad:?}");
        }
    }

    #[test]
    fn rejects_beyond_decimal_range() {
        // 29 desatinných miest > 28 = mimo Decimal
        let s = format!("0.{}", "1".repeat(29));
        assert_eq!(rate_from_text(&s), Err(RateParseError::OutOfRange(s)));
    }

    #[test]
    fn display_never_writes_exponent() {
        // aj extrémne hodnoty: Display Decimalu je plain notation
        let big: Decimal = "79228162514264337593543950335".parse().unwrap(); // max 96-bit mantissa
        assert!(!rate_to_text(big).bytes().any(|b| b == b'e' || b == b'E'));
        let small: Decimal = "0.000000000000000000000000001".parse().unwrap();
        assert!(!rate_to_text(small).bytes().any(|b| b == b'e' || b == b'E'));
    }

    // --- convert: jediné zaokrúhlenie --------------------------------------

    #[test]
    fn convert_rounds_exactly_once() {
        // 1.00 EUR @ 25.123456 → 25.123456 CZK → raz na 2 miesta → 25.12
        let m = Money::new(100, eur());
        let out = convert(&m, dec!(25.123456), &czk()).unwrap();
        assert_eq!(out, Money::new(2512, czk()));
        // dôkaz jediného zaokrúhlenia: 2.4999 EUR @ 1 → pri jednom zaokrúhlení
        // na 0 miest (JPY) je 2; dvojité zaokrúhlenie (najprv 2.50, potom 3)
        // by dalo 3.
        let jpy = Currency::iso("JPY").unwrap();
        let m = Money::new(24999, eur()); // 249.99 EUR
        let out = convert(&m, dec!(0.01), &jpy).unwrap(); // 2.4999 → 2
        assert_eq!(out, Money::new(2, jpy));
    }

    #[test]
    fn convert_half_away_from_zero_negative() {
        // -0.01 EUR @ 0.5 → -0.005 → polovica preč od nuly → -0.01
        let m = Money::new(-1, eur());
        let out = convert(&m, dec!(0.5), &eur()).unwrap();
        assert_eq!(out, Money::new(-1, eur()));
        // +0.01 @ 0.5 → 0.005 → +0.01
        let m = Money::new(1, eur());
        assert_eq!(
            convert(&m, dec!(0.5), &eur()).unwrap(),
            Money::new(1, eur())
        );
    }

    #[test]
    fn convert_rejects_non_positive_rate_and_overflows() {
        let m = Money::new(100, eur());
        assert!(convert(&m, Decimal::ZERO, &czk()).is_err());
        assert!(convert(&m, dec!(-25.0), &czk()).is_err());
        // 1.00 EUR @ 10^18 → 10^18 CZK = 10^20 minor units > i64 → chyba, nie panic
        let huge: Decimal = "1000000000000000000".parse().unwrap();
        assert_eq!(convert(&m, huge, &czk()), Err(FinanceError::Overflow));
    }

    #[test]
    fn convert_to_crypto_scale_8() {
        // kurz EUR→BTC 5e-9 BTC/EUR: 10.00 EUR × 5e-9 = 0.00000005 BTC
        // → na škále 8 je to presne 5 najmenších jednotiek
        let m = Money::new(1000, eur());
        let rate: Decimal = "0.000000005".parse().unwrap(); // 5e-9 BTC za EUR
        let out = convert(&m, rate, &btc()).unwrap(); // 10 × 5e-9 = 5e-8 → 0.00000005
        assert_eq!(out, Money::new(5, btc()));
    }

    // --- convert_group_to_base (WI 389 MR2 — round once on the total) -------

    #[test]
    fn group_to_base_rounds_once_on_the_total_not_per_part() {
        // Tri čiastky po 0.10 USD @ 0.333333 EUR/USD.
        // Po-čiastkové zaokrúhlenie: 3 × round(0.0333333) = 3 × 0.03 = 0.09.
        // Round once na súčte: round(0.30 × 0.333333) = round(0.0999999) = 0.10.
        // Rozdiel 0.01 je presne to, čo doktrína Σround ≠ round(Σ) meria.
        let parts = [
            (10, 2, dec!(0.333333)),
            (10, 2, dec!(0.333333)),
            (10, 2, dec!(0.333333)),
        ];
        let out = convert_group_to_base(&parts, &eur()).unwrap();
        assert_eq!(out, Money::new(10, eur())); // 0.10 EUR = 10 minor units
        // kontrola: po-čiastkový súčet by bol 9 — round-once musí dať 10
        assert_ne!(out, Money::new(9, eur()));
    }

    #[test]
    fn group_to_base_scales_parts_by_their_own_scale() {
        // Miešané mierky: 5 JPY (scale 0) @ 0.006 EUR + 1.50 EUR @ 1 → 0.03 + 1.50
        // = 1.53 EUR. JPY čiastka sa prekladá podľa SVEJ mierky (0), nie 2.
        let jpy = Currency::iso("JPY").unwrap();
        let parts = [(5, jpy.scale, dec!(0.006)), (150, 2, dec!(1))];
        let out = convert_group_to_base(&parts, &eur()).unwrap();
        assert_eq!(out, Money::new(153, eur()));
    }

    #[test]
    fn group_to_base_rejects_empty_and_non_positive() {
        assert_eq!(
            convert_group_to_base(&[], &eur()),
            Err(FinanceError::EmptySum)
        );
        let parts = [(100, 2, Decimal::ZERO)];
        assert!(convert_group_to_base(&parts, &czk()).is_err());
        let parts = [(100, 2, dec!(-1.0))];
        assert!(convert_group_to_base(&parts, &czk()).is_err());
    }

    #[test]
    fn group_to_base_negative_sums_round_away_from_zero() {
        // -0.25 EUR @ 1 → -0.25 presné; polovica doktríny: -0.005 → -0.01
        let parts = [(-1, 2, dec!(0.5))]; // -0.01 × 0.5 = -0.005
        let out = convert_group_to_base(&parts, &eur()).unwrap();
        assert_eq!(out, Money::new(-1, eur())); // half away from zero
    }
}
