//! Precenenie majetku (MYHSN-86 / F18k) — **čisté počítanie, žiadny zápis.**
//!
//! # Prečo je projekcia výpočet, nie stĺpec
//!
//! Doc 1018 §2.11 hovorí, že majetok má „zmenu hodnoty: žiadna / zhodnocuje /
//! znehodnocuje, režim percentuálne (zložene) / lineárne, ročná sadzba“ a
//! „ručné precenenie“. **Nehovorí**, či sa výsledná hodnota ukladá alebo
//! počíta. Toto je preto **rozhodnutie**, nie detail:
//!
//! Hodnota majetku k dátumu sa **nikdy neukladá ako prepisovaný stĺpec**.
//! Uchováva sa iba (a) počiatočná hodnota, (b) politika precenenia a
//! (c) rada ručných precenení. Hodnota k ľubovoľnému dátumu sa **počíta**.
//!
//! Dôvod nie je estetický: D-35 vyžaduje, aby rebuild z logu dal identický
//! výsledok, a dashboard (doc 1018 §2.13) zobrazuje majetok „aktuálny aj
//! odsúhlasený“ a čistý majetok k rôznym dátumom. Prepísaný stĺpec by mal
//! iba jednu hodnotu a minulé ocenenie by sa nedalo reprodukovať.
//!
//! # Pravidlo celých rokov (rozhodnutie)
//!
//! Ročná sadzba sa aplikuje za **celé uplynuté roky** od ukotvujúceho dátumu.
//! Časť roka sa **nepočíta**. Dôvod: percentuálne zloženie pre neceleý rok
//! vyžaduje mocninu so zlomkovým exponentom, teda `powf` — a `f64` je v crate
//! zakázané (D-35). Susedné riešenie (lineárna interpolácia v rámci roka) by
//! bolo ďalšie rozhodnutie navyše a v MMEX-parite nie je doložené. Volíme
//! pravidlo, ktoré ide celé v `Decimal` a je presne definované:
//!
//! ```text
//! roky = celé roky od anchor do as_of (pozri completed_years)
//! percentuálne zložene: hodnota_n = hodnota × (1 + sadzba/100)^roky
//! lineárne:             hodnota_n = hodnota × (1 + roky × sadzba/100)
//! ```
//!
//! Mocnina sa počíta opakovaným `checked_mul`, nie `powf`. Zaokrúhlenie
//! nastáva **presne raz**, na konci, na škálu meny majetku
//! ([`Money::from_decimal_rounded`]).
//!
//! # Zhodnotenie vs. znehodnotenie
//!
//! Znehodnocovanie **nesmie ísť pod nulu**. Hodnota majetku je záporná len
//! vtedy, ak je zadanie chybné; tichý prechod do záporu by bol zlý report.
//! Príznak podrezania vráti [`Valuation::floored`], aby to UI mohlo povedať
//! otvorene namiesto toho, aby to zamaskovalo.

use rust_decimal::Decimal;

use crate::money::Money;
use crate::rate::Date;

/// Strop ročnej sadzby v percentách. Rovnaká hodnota ako
/// `limits::MAX_INTEREST_RATE_PERCENT` v F18c — zámerne, aby sa dve
/// percentuálne veličiny v doméne nemohli líšiť.
pub const MAX_REVALUATION_RATE_PERCENT: u32 = 1000;

/// Strop počtu aplikovaných ročných krokov. Bez neho by slučka pri
/// zadání „rok 9999“ beala donekonečna a `Decimal` by medzitým pretiekol.
pub const MAX_REVALUATION_YEARS: i32 = 200;

/// Smer zmeny hodnoty. Doc 1018 §2.11: „žiadna / zhodnocuje / znehodnocuje“.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RevaluationMode {
    /// Žiadna automatická zmena. Hodnota sa mení iba ručnými preceneniami.
    None,
    /// Zhodnocuje (napr. realitný portfel v raste).
    Appreciates,
    /// Znehodnocuje (opotrebovanie vozidla, technika).
    Depreciates,
}

impl RevaluationMode {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            RevaluationMode::None => "none",
            RevaluationMode::Appreciates => "appreciates",
            RevaluationMode::Depreciates => "depreciates",
        }
    }

    #[must_use]
    pub fn is_active(self) -> bool {
        !matches!(self, RevaluationMode::None)
    }
}

/// Režim úročenia. Doc 1018 §2.11: „percentuálne (zložene) / lineárne“.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevaluationMethod {
    /// Ročné zloženie: `(1 + r)^n`.
    PercentCompound,
    /// Jednoduchá (lineárna) zmena: `1 + n·r`.
    Linear,
}

impl RevaluationMethod {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            RevaluationMethod::PercentCompound => "compound",
            RevaluationMethod::Linear => "linear",
        }
    }
}

/// Politika precenenia majetku.
///
/// `annual_rate` je **v percentách** (7,5 znamená 7,5 % ročne), kanonicky
/// `Decimal` — nikdy `f64` (D-35). Záporná sadzba je zakázaná: smer určuje
/// [`RevaluationMode`], nie znamienko. Inak by `Appreciates` so zápornou
/// sadzbou znamenala dve rôzne veci súčasne.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RevaluationPolicy {
    pub mode: RevaluationMode,
    pub method: RevaluationMethod,
    pub annual_rate: Decimal,
}

impl RevaluationPolicy {
    /// Politika bez automatickej zmeny — predvolený stav nového majetku.
    #[must_use]
    pub fn none() -> Self {
        Self {
            mode: RevaluationMode::None,
            method: RevaluationMethod::PercentCompound,
            annual_rate: Decimal::ZERO,
        }
    }

    /// Overí rozsah sadzby. Vracia `false`, ak je sadzba záporná,
    /// nekonečná, alebo presahuje [`MAX_REVALUATION_RATE_PERCENT`].
    #[must_use]
    pub fn rate_in_range(rate: Decimal) -> bool {
        if rate.is_sign_negative() {
            return false;
        }
        // `<=` vyrieši aj nekonečno aj NaN: NaN s ničím nesúvisí, takže
        // `(NaN <= max)` je false a sadzba sa zamietne.
        rate <= Decimal::from(MAX_REVALUATION_RATE_PERCENT)
    }

    /// `true` ak politika vôbec niečo počíta.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.mode.is_active() && !self.annual_rate.is_zero()
    }
}

/// Počet **celých** uplynutých rokov medzi `anchor` a `as_of`.
///
/// `as_of` pred `anchor` vracia 0 — volajúci má povinnosť to ošetriť,
/// funkcia nezapadá do stavu, kde by bola záporná mocnina.
///
/// Pravidlo: rok uplynul, ak `as_of` dosiahol rovnaký mesiac a deň ako
/// `anchor` v nasledujúcom roku. Napr. anchor 2026-03-01:
/// - 2027-02-28 → 0 (rok ešte neuplynul)
/// - 2027-03-01 → 1
/// - 2027-03-02 → 1
#[must_use]
pub fn completed_years(anchor: Date, as_of: Date) -> i32 {
    // Spätný dátum nie je záporný počet rokov. Tento skorý návrat nie je
    // len pohodlie: po ňom už `years` nemôže byť záporný, lebo ak
    // `as_of >= anchor` v tom istom roku, `(mesiac, deň)` je automaticky
    // aspoň `(anchor.mesiac, anchor.deň`. (Mŕtvu vetvu `if years < 0` na
    // konci odstránil mutačný test — bola nedosiahnuteľná.)
    if as_of < anchor {
        return 0;
    }
    let mut years = as_of.year - anchor.year;
    // Rok ešte neuplynul, ak sme v kalendárnom roku pred výročím.
    if (as_of.month, as_of.day) < (anchor.month, anchor.day) {
        years -= 1;
    }
    years
}

/// Výsledok projekcie hodnoty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Valuation {
    /// Hodnota k dátumu, zaokrúhlená **raz** na škálu meny.
    pub value: Money,
    /// Počet celých rokov, za ktoré sa politika aplikovala.
    pub years: i32,
    /// `true` ak znehodnocovanie narazilo na nulu a hodnota bola podrezaná.
    pub floored: bool,
}

/// Chyby projekcie.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValuationError {
    /// Sadzba mimo povoleného rozsahu.
    RateOutOfRange { rate: Decimal },
    /// Bunka by vyžadovala viac krokov, než je [`MAX_REVALUATION_YEARS`].
    TooManyYears { years: i32 },
    /// `as_of` leží pred ukotvujúcim dátumom.
    BeforeAnchor { anchor: Date, as_of: Date },
    /// Medzivýpočet pretiekol `Decimal`.
    Overflow,
}

impl std::fmt::Display for ValuationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ValuationError::RateOutOfRange { rate } => {
                write!(f, "ročná sadzba {rate} % je mimo rozsahu")
            }
            ValuationError::TooManyYears { years } => {
                write!(
                    f,
                    "projekcia vyžaduje {years} rokov, maximum je {MAX_REVALUATION_YEARS}"
                )
            }
            ValuationError::BeforeAnchor { anchor, as_of } => write!(
                f,
                "dátum {} je pred ukotvením {}",
                as_of.to_iso(),
                anchor.to_iso()
            ),
            ValuationError::Overflow => write!(f, "medzivýpočet precenenia pretiekol"),
        }
    }
}

impl std::error::Error for ValuationError {}

/// Vypočítá hodnotu `base` k dátumu `as_of` podľa politiky, ukotvenú v
/// `anchor`.
///
/// Zaokrúhlenie nastáva **presne raz**, na konci. Medzivýpočty ostávajú v
/// plnej presnosti `Decimal`.
pub fn project_value(
    base: &Money,
    policy: &RevaluationPolicy,
    anchor: Date,
    as_of: Date,
) -> Result<Valuation, ValuationError> {
    if as_of < anchor {
        return Err(ValuationError::BeforeAnchor { anchor, as_of });
    }
    if !RevaluationPolicy::rate_in_range(policy.annual_rate) {
        return Err(ValuationError::RateOutOfRange {
            rate: policy.annual_rate,
        });
    }
    if !policy.is_active() {
        return Ok(Valuation {
            value: base.clone(),
            years: 0,
            floored: false,
        });
    }

    let years = completed_years(anchor, as_of);
    if years > MAX_REVALUATION_YEARS {
        return Err(ValuationError::TooManyYears { years });
    }
    if years == 0 {
        return Ok(Valuation {
            value: base.clone(),
            years: 0,
            floored: false,
        });
    }

    // Smer určuje **režim**, sadzba je nezáporná. Preto sa smer premietne raz
    // do *znamienkovej* sadzby a oba režimy (zložený aj lineárny) už pracujú
    // iba s ňou. Keby sa smer skladal dvakrát na dvoch miestach, lineárny
    // režim by zhodnocoval namiesto znehodnocovania — presne túto chybu chytil
    // test `znehodnotenie_neprejde_pod_nulu_a_nahlasi_to`.
    let rate = policy
        .annual_rate
        .checked_div(Decimal::from(100))
        .ok_or(ValuationError::Overflow)?;
    let signed = match policy.mode {
        RevaluationMode::None => Decimal::ZERO,
        RevaluationMode::Appreciates => rate,
        RevaluationMode::Depreciates => -rate,
    };
    let factor = Decimal::ONE.checked_add(signed).ok_or(ValuationError::Overflow)?;

    let base_dec = base.to_decimal();
    let applied = match policy.method {
        RevaluationMethod::PercentCompound => {
            // Mocnina celým opakovaným násobením — žiadne powf, žiadne f64.
            let mut acc = Decimal::ONE;
            for _ in 0..years {
                acc = acc.checked_mul(factor).ok_or(ValuationError::Overflow)?;
            }
            acc
        }
        RevaluationMethod::Linear => {
            let step = signed
                .checked_mul(Decimal::from(years))
                .ok_or(ValuationError::Overflow)?;
            Decimal::ONE.checked_add(step).ok_or(ValuationError::Overflow)?
        }
    };

    let raw = base_dec.checked_mul(applied).ok_or(ValuationError::Overflow)?;

    // Znehodnotenie nesmie prejsť pod nulu (lineárny režim to dokáže:
    // 1 + n·r môže byť záporné). Podrezanie hlásime, nemaskujeme.
    let floored = raw.is_sign_negative();
    let raw = if floored { Decimal::ZERO } else { raw };

    let value = Money::from_decimal_rounded(raw, &base.currency)
        .map_err(|_| ValuationError::Overflow)?;
    Ok(Valuation {
        value,
        years,
        floored,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::currency::Currency;

    fn eur() -> Currency {
        Currency::iso("EUR").unwrap()
    }

    fn money(minor: i64) -> Money {
        Money::new(minor, eur())
    }

    fn d(iso: &str) -> Date {
        Date::from_iso(iso).unwrap()
    }

    #[test]
    fn cele_roky_rataju_vyrocie_presne() {
        let anchor = d("2026-03-01");
        assert_eq!(completed_years(anchor, d("2026-03-01")), 0);
        assert_eq!(completed_years(anchor, d("2027-02-28")), 0);
        assert_eq!(completed_years(anchor, d("2027-03-01")), 1);
        assert_eq!(completed_years(anchor, d("2027-03-02")), 1);
        assert_eq!(completed_years(anchor, d("2029-02-28")), 2);
        assert_eq!(completed_years(anchor, d("2029-03-01")), 3);
        // backwards: 0, nie záporné číslo
        assert_eq!(completed_years(anchor, d("2025-12-31")), 0);
    }

    #[test]
    fn ziadna_politika_nemeni_hodnotu() {
        let v = project_value(&money(100_000), &RevaluationPolicy::none(), d("2026-01-01"), d("2030-01-01"))
            .unwrap();
        assert_eq!(v.value, money(100_000));
        assert_eq!(v.years, 0);
        assert!(!v.floored);
    }

    #[test]
    fn zhodnotenie_zlozene_je_exponent_a_ne_linear() {
        let p = RevaluationPolicy {
            mode: RevaluationMode::Appreciates,
            method: RevaluationMethod::PercentCompound,
            annual_rate: Decimal::new(10, 0), // 10 %
        };
        // 1000 € × 1,10³ = 1331,00 €
        let v = project_value(&money(100_000), &p, d("2026-01-01"), d("2029-01-01")).unwrap();
        assert_eq!(v.years, 3);
        assert_eq!(v.value, money(133_100));
    }

    #[test]
    fn zhodnotenie_linearne_je_sucin() {
        let p = RevaluationPolicy {
            mode: RevaluationMode::Appreciates,
            method: RevaluationMethod::Linear,
            annual_rate: Decimal::new(10, 0),
        };
        // 1000 € × (1 + 3×0,10) = 1300,00 €
        let v = project_value(&money(100_000), &p, d("2026-01-01"), d("2029-01-01")).unwrap();
        assert_eq!(v.value, money(130_000));
    }

    #[test]
    fn znehodnotenie_linearne_klesne_a_nie_raste() {
        // 20 % ročne lineárne, 2 roky: 1 − 0,40 = 0,60 → 1000 € → 600,00 €
        // (Test, ktorý chytil chybné sčítanie smeru: bez znamienka by vyšlo 1400 €.)
        let p = RevaluationPolicy {
            mode: RevaluationMode::Depreciates,
            method: RevaluationMethod::Linear,
            annual_rate: Decimal::new(20, 0),
        };
        let v = project_value(&money(100_000), &p, d("2026-01-01"), d("2028-01-01")).unwrap();
        assert_eq!(v.years, 2);
        assert_eq!(v.value, money(60_000));
        assert!(!v.floored);
    }

    #[test]
    fn znehodnotenie_neprejde_pod_nulu_a_nahlasi_to() {
        // 60 % ročne lineárne: po 2 rokoch 1 − 1,2 = −0,2 → podrezané na 0
        let p = RevaluationPolicy {
            mode: RevaluationMode::Depreciates,
            method: RevaluationMethod::Linear,
            annual_rate: Decimal::new(60, 0),
        };
        let v = project_value(&money(100_000), &p, d("2026-01-01"), d("2028-01-01")).unwrap();
        assert_eq!(v.value, money(0));
        assert!(v.floored, "podrezanie sa musí priznať");
    }

    #[test]
    fn znehodnotenie_zlozene_klesne_asymptoticky() {
        let p = RevaluationPolicy {
            mode: RevaluationMode::Depreciates,
            method: RevaluationMethod::PercentCompound,
            annual_rate: Decimal::new(50, 0),
        };
        // 1000 € × 0,5³ = 125,00 €
        let v = project_value(&money(100_000), &p, d("2026-01-01"), d("2029-01-01")).unwrap();
        assert_eq!(v.value, money(12_500));
        assert!(!v.floored);
    }

    #[test]
    fn zaokruhlenie_nastane_prave_raz() {
        // 100,05 € × 1,075 = 107,553750 → 107,55 € (raz, na konci)
        let p = RevaluationPolicy {
            mode: RevaluationMode::Appreciates,
            method: RevaluationMethod::PercentCompound,
            annual_rate: Decimal::new(75, 1), // 7,5 %
        };
        let v = project_value(&money(10_005), &p, d("2026-01-01"), d("2027-01-01")).unwrap();
        assert_eq!(v.value, money(10_755));
    }

    #[test]
    fn sadzba_mimo_rozsahu_je_chyba() {
        let p = RevaluationPolicy {
            mode: RevaluationMode::Appreciates,
            method: RevaluationMethod::PercentCompound,
            annual_rate: Decimal::new(1001, 0),
        };
        let e = project_value(&money(100_000), &p, d("2026-01-01"), d("2027-01-01")).unwrap_err();
        assert_eq!(e, ValuationError::RateOutOfRange { rate: Decimal::new(1001, 0) });
        // záporná sadzba je mimo rozsahu tiež
        assert!(!RevaluationPolicy::rate_in_range(Decimal::new(-1, 0)));
    }

    #[test]
    fn datum_pred_ukotvenim_je_chyba() {
        let e = project_value(
            &money(100_000),
            &RevaluationPolicy::none(),
            d("2026-06-01"),
            d("2026-05-31"),
        )
        .unwrap_err();
        assert_eq!(
            e,
            ValuationError::BeforeAnchor {
                anchor: d("2026-06-01"),
                as_of: d("2026-05-31")
            }
        );
    }

    #[test]
    fn prilis_vela_rokov_je_chyba_nie_slucka() {
        let p = RevaluationPolicy {
            mode: RevaluationMode::Appreciates,
            method: RevaluationMethod::PercentCompound,
            annual_rate: Decimal::new(10, 0),
        };
        let e = project_value(&money(100_000), &p, d("2026-01-01"), d("2400-01-01")).unwrap_err();
        assert!(matches!(e, ValuationError::TooManyYears { .. }), "{e:?}");
    }
}
