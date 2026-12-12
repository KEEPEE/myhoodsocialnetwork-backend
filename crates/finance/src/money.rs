//! `Money` — i64 v najmenších jednotkách (minor units) + mena.
//!
//! Žiadny f32/f64 nikde, ani ako medzivýpočet (D-35). Aritmetika je
//! overflow-kontrolovaná (`checked_add`/`checked_sub`/`checked_mul`),
//! žiadne tiché pretáčanie; sčítanie rôznych mien je chyba.

use core::fmt;

use rust_decimal::Decimal;

use crate::currency::Currency;
use crate::rounding::round_half_away_from_zero;

/// Suma v najmenších jednotkách meny. `amount_minor` = jednotky 10⁻ˢᶜᵃˡᵉ.
///
/// D-35: i64, žiadne floaty. Pre škálu 8 to je strop 9,22·10¹⁰ jednotiek
/// (92 233 720 368,547 758 07 meny) — dôvod stropu 8 desatinných miest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Money {
    pub amount_minor: i64,
    pub currency: Currency,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FinanceError {
    /// Sčítanie/odčítanie dvoch rôznych mien — chyba, nie tichá konverzia.
    CurrencyMismatch { expected: String, got: String },
    /// i64 by pretiekol — vrátime chybu, nikdy nie tiché pretáčanie.
    Overflow,
    /// Suma prázdneho zoznamu nie je definovaná (neznáma mena výsledku).
    EmptySum,
    /// Nula/záporný kurz nedáva zmysel (menový pár má kladný kurz).
    NonPositiveRate(String),
    /// Záporný/neplatný kód v vstupe kurzu.
    InvalidPair(String),
    /// Interná invarianta bola porušená (napr. zaokrúhlený kurz nie je celé
    /// číslo v minor units) — musí to byť bug, nie dátový problém.
    Invariant(&'static str),
}

impl fmt::Display for FinanceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FinanceError::CurrencyMismatch { expected, got } => {
                write!(f, "miešanie mien: {expected} + {got}")
            }
            FinanceError::Overflow => write!(f, "pretíženie i64 (D-35: i64 minor units)"),
            FinanceError::EmptySum => write!(f, "suma prázdneho zoznamu nemá menu"),
            FinanceError::NonPositiveRate(r) => write!(f, "nekladný kurz: {r}"),
            FinanceError::InvalidPair(p) => write!(f, "neplatný menový pár: {p:?}"),
            FinanceError::Invariant(m) => write!(f, "invarianta porušená: {m}"),
        }
    }
}

impl std::error::Error for FinanceError {}

impl Money {
    pub fn new(amount_minor: i64, currency: Currency) -> Self {
        Money {
            amount_minor,
            currency,
        }
    }

    pub fn zero(currency: Currency) -> Self {
        Money {
            amount_minor: 0,
            currency,
        }
    }

    pub fn is_same_currency(&self, other: &Money) -> bool {
        self.currency.is_same(&other.currency)
    }

    /// Sčítanie tej istej meny, overflow kontrolovaný.
    /// Rôzne meny → `CurrencyMismatch` (žiadna implicitná konverzia).
    pub fn checked_add(&self, other: &Money) -> Result<Money, FinanceError> {
        if !self.is_same_currency(other) {
            return Err(FinanceError::CurrencyMismatch {
                expected: self.currency.code.clone(),
                got: other.currency.code.clone(),
            });
        }
        let amount = self
            .amount_minor
            .checked_add(other.amount_minor)
            .ok_or(FinanceError::Overflow)?;
        Ok(Money::new(amount, self.currency.clone()))
    }

    pub fn checked_sub(&self, other: &Money) -> Result<Money, FinanceError> {
        if !self.is_same_currency(other) {
            return Err(FinanceError::CurrencyMismatch {
                expected: self.currency.code.clone(),
                got: other.currency.code.clone(),
            });
        }
        let amount = self
            .amount_minor
            .checked_sub(other.amount_minor)
            .ok_or(FinanceError::Overflow)?;
        Ok(Money::new(amount, self.currency.clone()))
    }

    /// `i64::MIN` nemá negáciu v i64 → chyba, nie panic/pretáčanie.
    pub fn checked_neg(&self) -> Result<Money, FinanceError> {
        let amount = self
            .amount_minor
            .checked_neg()
            .ok_or(FinanceError::Overflow)?;
        Ok(Money::new(amount, self.currency.clone()))
    }

    /// Násobenie celým číslom (počet kusov), overflow kontrolovaný.
    pub fn checked_mul_int(&self, factor: i64) -> Result<Money, FinanceError> {
        let amount = self
            .amount_minor
            .checked_mul(factor)
            .ok_or(FinanceError::Overflow)?;
        Ok(Money::new(amount, self.currency.clone()))
    }

    /// Súčet rovnakých mien. Sčítanie i64 minor units je **presné** —
    /// preto pre rovnakú menu platí súčtová invariant bez výnimky
    /// (súčet zaokrúhlený = zaokrúhlený súčet, lebo obe sú tie isté celé
    /// čísla). Prázdny zoznam → chyba (neznamena menu).
    pub fn sum<'a>(items: impl IntoIterator<Item = &'a Money>) -> Result<Money, FinanceError> {
        let mut acc: Option<Money> = None;
        for item in items {
            acc = Some(match acc {
                None => item.clone(),
                Some(total) => total.checked_add(item)?,
            });
        }
        acc.ok_or(FinanceError::EmptySum)
    }

    /// Presný prevod na `Decimal` vo veľkých jednotkách (1,23 EUR → 1.23).
    /// `Decimal::new(mantissa, scale)` je presný — žiadny float.
    pub fn to_decimal(&self) -> Decimal {
        Decimal::new(self.amount_minor, self.currency.scale as u32)
    }

    /// Z `Decimal` vo veľkých jednotkách na `Money`: zaokrúhli **raz**
    /// ([`round_half_away_from_zero`]) na škálu meny a prevedie na minor
    /// units. Overflow i64 → chyba.
    pub fn from_decimal_rounded(
        value: Decimal,
        currency: &Currency,
    ) -> Result<Money, FinanceError> {
        let scale = currency.scale as u32;
        let rounded = round_half_away_from_zero(value, scale);
        // `rescale` je in-place a nikdy nepanikne — ak škálu nedokáže
        // reprezentovať (mantissa by pretiekla 96 bitov), použije menšiu
        // škálu. Akákoľvek hodnota, ktorá sa zmestí do i64 minor units, je
        // presne reprezentovateľná na škále `scale` (mantissa = minor ≤ 2⁶³−1),
        // preto `sc != scale` ⟺ hodnota nepatrí do i64 minor units → Overflow.
        let mut scaled = rounded;
        scaled.rescale(scale);
        if scaled.scale() != scale {
            return Err(FinanceError::Overflow);
        }
        // mantissa() je presne znamienková i128; pri škále `scale` je
        // mantissa priamo minor units.
        let minor = i64::try_from(scaled.mantissa()).map_err(|_| FinanceError::Overflow)?;
        Ok(Money::new(minor, currency.clone()))
    }
}

impl fmt::Display for Money {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.to_decimal(), self.currency.code)
    }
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

    #[test]
    fn add_same_currency_is_exact() {
        let a = Money::new(100, eur());
        let b = Money::new(250, eur());
        assert_eq!(a.checked_add(&b).unwrap(), Money::new(350, eur()));
        assert_eq!(a.checked_sub(&b).unwrap(), Money::new(-150, eur()));
    }

    #[test]
    fn mixing_currencies_is_error() {
        let a = Money::new(100, eur());
        let b = Money::new(100, czk());
        assert_eq!(
            a.checked_add(&b),
            Err(FinanceError::CurrencyMismatch {
                expected: "EUR".into(),
                got: "CZK".into()
            })
        );
        assert!(a.checked_sub(&b).is_err());
    }

    #[test]
    fn overflow_at_i64_max_is_error_not_wrap() {
        let big = Money::new(i64::MAX, eur());
        let one = Money::new(1, eur());
        assert_eq!(big.checked_add(&one), Err(FinanceError::Overflow));
        let neg_big = Money::new(i64::MIN, eur());
        assert_eq!(neg_big.checked_sub(&one), Err(FinanceError::Overflow));
        assert_eq!(neg_big.checked_neg(), Err(FinanceError::Overflow));
        // tesne pod hranicou to prejde
        assert_eq!(
            Money::new(i64::MAX - 1, eur()).checked_add(&one).unwrap(),
            Money::new(i64::MAX, eur())
        );
    }

    #[test]
    fn mul_int_overflow_checked() {
        let m = Money::new(i64::MAX, eur());
        assert_eq!(m.checked_mul_int(2), Err(FinanceError::Overflow));
        assert_eq!(
            Money::new(50, eur()).checked_mul_int(-3).unwrap(),
            Money::new(-150, eur())
        );
    }

    #[test]
    fn sum_of_many_rows_equals_exact_i64_sum() {
        // Sčítanie i64 minor units je presné → invariant platí bez výnimky.
        let rows: Vec<Money> = (0..1000).map(|i| Money::new(i, eur())).collect();
        let total = Money::sum(&rows).unwrap();
        assert_eq!(total.amount_minor, (0..1000i64).sum::<i64>());
        assert_eq!(
            Money::sum(Vec::<&Money>::new()),
            Err(FinanceError::EmptySum)
        );
        // miešanie mien v súčte = chyba
        let mut mixed = rows.clone();
        mixed.push(Money::new(1, czk()));
        assert!(Money::sum(&mixed).is_err());
    }

    #[test]
    fn to_decimal_is_exact() {
        assert_eq!(Money::new(123, eur()).to_decimal(), dec!(1.23));
        assert_eq!(Money::new(-123, eur()).to_decimal(), dec!(-1.23));
        assert_eq!(Money::new(1, btc_like()).to_decimal(), dec!(0.00000001));
    }

    fn btc_like() -> Currency {
        Currency::custom("BTC", 8).unwrap()
    }

    #[test]
    fn from_decimal_rounds_once_half_away() {
        // 0,005 EUR → 0,01 (polovica preč od nuly), -0,005 → -0,01
        assert_eq!(
            Money::from_decimal_rounded(dec!(0.005), &eur()).unwrap(),
            Money::new(1, eur())
        );
        assert_eq!(
            Money::from_decimal_rounded(dec!(-0.005), &eur()).unwrap(),
            Money::new(-1, eur())
        );
        assert_eq!(
            Money::from_decimal_rounded(dec!(0.0049999), &eur()).unwrap(),
            Money::new(0, eur())
        );
        // krypto: 0,000000005 BTC → 0,00000001
        let btc = btc_like();
        assert_eq!(
            Money::from_decimal_rounded(dec!(0.000000005), &btc).unwrap(),
            Money::new(1, btc.clone())
        );
    }

    #[test]
    fn from_decimal_overflow_at_i64_boundary() {
        // i64::MAX minor units pri škále 8 = 92 233 720 368,54775807 BTC
        let btc = btc_like();
        let at_limit: Decimal = "92233720368.54775807".parse().unwrap();
        assert_eq!(
            Money::from_decimal_rounded(at_limit, &btc)
                .unwrap()
                .amount_minor,
            i64::MAX
        );
        let over: Decimal = "92233720368.54775808".parse().unwrap();
        assert_eq!(
            Money::from_decimal_rounded(over, &btc),
            Err(FinanceError::Overflow)
        );
        let under: Decimal = "-92233720368.54775808".parse().unwrap();
        assert_eq!(
            Money::from_decimal_rounded(under, &btc)
                .unwrap()
                .amount_minor,
            i64::MIN
        );
        let under_over: Decimal = "-92233720368.54775809".parse().unwrap();
        assert_eq!(
            Money::from_decimal_rounded(under_over, &btc),
            Err(FinanceError::Overflow)
        );
    }

    #[test]
    fn display_uses_exact_decimal() {
        assert_eq!(Money::new(123, eur()).to_string(), "1.23 EUR");
        assert_eq!(Money::new(-1, eur()).to_string(), "-0.01 EUR");
    }
}
