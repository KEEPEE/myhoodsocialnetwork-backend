//! Rozdelenie transakcie (split) — čistá aritmetická pravidlá (MYHSN-79 / F18d rez 1).
//!
//! Doména nepozná databázu ani JSON: pracuje výhradne s **i64 minor units**.
//! Uzol (`crates/node/src/modules/finance/splits.rs`) parsoval desatinný text
//! na minor units presne (`amount_to_minor`, D-35) a sem privádza už len
//! celé čísla. Pravidlá sú teda testovateľné bez DB a uzol si nemôže
//! aritmetiku pomýliť vlastnou implementáciou — to je dôvod, prečo tu sú.
//!
//! # Kontrakt (doc 1018 §2.4 — clean-room, kód MMEX sme nečítali)
//! - **účetné uzatvorenie:** súčet riadkov sa musí **rovnávať** sume
//!   transakcie. Nerovnosť je chyba, nie varovanie — poloodpísaná transakcia
//!   je tichá strata peňazí.
//! - **deterministické:** sčítanie je `checked_add` cez i64 v poradí riadkov.
//!   Žiadny float, žiadne `x * 10^scale` cez reálne číslo (D-68/D-35).
//! - **riadok so nulou** je šum v dátach — split s nulovým riadkom nie je
//!   split, je to kategorizácia s dierou.
//! - **záporný riadok povolený:** vrátená čiastka v rámci splitu je legitímna,
//!   pokiaľ celok uzatvára súčet (riadok môže mať opačné znamienko).
//! - **aspoň dva riadky:** jeden riadok je kategória, nie rozdelenie.

use core::fmt;

/// Chyby splitu. Každá má **kód** — strojovo rozlíšiteľné meno, ktoré uzol
/// posiela v `reason` pred dvojbodkou (rovnaká abeceda ako
/// `statement_locked`, `expected_version`). Testy asertujú kód, nie vetu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SplitError {
    /// Split musí mať aspoň dva riadky — jeden riadok je kategória.
    TooFewRows { rows: usize },
    /// Riadok s nulovou sumou.
    RowZero,
    /// Súčet riadkov sa nerovná sume transakcie (účetné uzatvorenie).
    SumMismatch { expected_minor: i64, got_minor: i64 },
    /// Aritmetika i64 by pretiekla (D-35: nikdy tiché pretáčanie).
    Overflow,
}

impl SplitError {
    /// Kód chyby — rovnaký reťazec vidí klient v `reason`.
    pub fn code(&self) -> &'static str {
        match self {
            SplitError::TooFewRows { .. } => "split_too_few",
            SplitError::RowZero => "split_row_zero",
            SplitError::SumMismatch { .. } => "split_sum_mismatch",
            SplitError::Overflow => "split_overflow",
        }
    }
}

impl fmt::Display for SplitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SplitError::TooFewRows { rows } => {
                write!(f, "split potrebuje aspon 2 riadky, je ich {rows}")
            }
            SplitError::RowZero => write!(f, "riadok splitu s nulovou sumou"),
            SplitError::SumMismatch {
                expected_minor,
                got_minor,
            } => write!(
                f,
                "súčet riadkov {got_minor} nesedí so sumou {expected_minor}"
            ),
            SplitError::Overflow => write!(f, "pretizenie i64 (D-35)"),
        }
    }
}

impl std::error::Error for SplitError {}

/// Overí **účetné uzatvorenie** splitu: `sum(rows) == amount_minor`.
///
/// `amount_minor` je suma transakcie v minor units **so znamienkom** (F18c
/// ukladá `fin_transaction.amount` znamienkovo); `row_amounts` sú riadky v
/// rovnakej mene a škále, v poradi, v akom prišli. Funkcia je čistá a
/// deterministická: žiadny systémový čas, žiadna hash-mapa, žiadny float.
pub fn validate_split_closure(
    amount_minor: i64,
    row_amounts: &[i64],
) -> Result<(), SplitError> {
    if row_amounts.len() < 2 {
        return Err(SplitError::TooFewRows {
            rows: row_amounts.len(),
        });
    }
    let mut acc: i64 = 0;
    for row in row_amounts {
        if *row == 0 {
            return Err(SplitError::RowZero);
        }
        acc = acc.checked_add(*row).ok_or(SplitError::Overflow)?;
    }
    if acc != amount_minor {
        return Err(SplitError::SumMismatch {
            expected_minor: amount_minor,
            got_minor: acc,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kod_chyby_je_strojovy_retezec() {
        assert_eq!(SplitError::RowZero.code(), "split_row_zero");
        assert_eq!(
            SplitError::SumMismatch {
                expected_minor: 100,
                got_minor: 99
            }
            .code(),
            "split_sum_mismatch"
        );
        assert_eq!(SplitError::TooFewRows { rows: 1 }.code(), "split_too_few");
        assert_eq!(SplitError::Overflow.code(), "split_overflow");
    }

    #[test]
    fn uzatvorenie_sedi_zadna_chyba() {
        assert_eq!(validate_split_closure(-10_000, &[-6_000, -4_000]), Ok(()));
    }

    #[test]
    fn nesuhlasny_sucet_meni_kod_a_cisla() {
        let e = validate_split_closure(10_000, &[3_333, 3_333, 3_333]).unwrap_err();
        assert_eq!(
            e,
            SplitError::SumMismatch {
                expected_minor: 10_000,
                got_minor: 9_999
            }
        );
    }

    #[test]
    fn zaporny_riadok_povoleny_ak_celok_sedi() {
        // 100.00 = 120.00 + (-20.00): vrátená čiastka vnútri splitu.
        assert_eq!(validate_split_closure(10_000, &[12_000, -2_000]), Ok(()));
    }

    #[test]
    fn nulovy_riadok_odmietnuty() {
        assert_eq!(validate_split_closure(100, &[100, 0]), Err(SplitError::RowZero));
    }

    #[test]
    fn jeden_riadok_nieje_split() {
        assert_eq!(
            validate_split_closure(100, &[100]),
            Err(SplitError::TooFewRows { rows: 1 })
        );
    }

    #[test]
    fn pretizenie_nieje_tiche() {
        assert_eq!(
            validate_split_closure(0, &[i64::MAX, i64::MAX]),
            Err(SplitError::Overflow)
        );
    }
}
