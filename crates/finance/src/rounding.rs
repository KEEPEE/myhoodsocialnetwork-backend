//! Jediná zaokrúhľovacia funkcia projektu (D-35): **half-away-from-zero**
//! na cieľovú škálu.
//!
//! Polovica ide **preč od nuly**: `0,5 → 1`, `-0,5 → -1`. Nie bankerské
//! zaokrúhľovanie (banker's / half-even by dalo `2,5 → 2`, čo tu zakazujeme
//! — property test `midpoint_rounds_away_from_zero` to stráža).
//!
//! Toto je jediné miesto v backendu, kde sa zaokrúhľuje. F18a (item 52)
//! nesmie volať `.round()`, `round_dp`, `as i64` cast ani f64 prevody —
//! volá túto funkciu. Znenie D-35 potvrdzuje, že ide o zjednotenie, nie
//! novú dohodu: import MMEX (doc 1019 §3) už dnes prevádza podľa `SCALE`
//! s „half away from zero“ a každé zaokrúhlenie > 0 píše do reportu importu.

use rust_decimal::Decimal;
use rust_decimal::RoundingStrategy;

/// Zaokrúhli `value` na `scale` desatinných miest strategy half-away-from-zero.
///
/// Deterministické, bez floatu: `Decimal` je presný (i128 mantissa, scale
/// ≤ 28), zaokrúhlenie robí rust_decimal celočíselne nad mantisou —
/// `RoundingStrategy::MidpointAwayFromZero` je presne polovica preč od nuly.
pub fn round_half_away_from_zero(value: Decimal, scale: u32) -> Decimal {
    value.round_dp_with_strategy(scale, RoundingStrategy::MidpointAwayFromZero)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    /// Pomocník: presný Decimal zo stringu (žiadny float).
    fn d(s: &str) -> Decimal {
        s.parse().expect("kanonický decimal")
    }

    #[test]
    fn exact_half_positive_rounds_up() {
        assert_eq!(round_half_away_from_zero(dec!(0.5), 0), Decimal::ONE);
        assert_eq!(round_half_away_from_zero(dec!(1.5), 0), dec!(2));
        // bankerské by dalo 2 — tu musí byť 3
        assert_eq!(round_half_away_from_zero(dec!(2.5), 0), dec!(3));
        assert_eq!(round_half_away_from_zero(dec!(0.005), 2), dec!(0.01));
        assert_eq!(round_half_away_from_zero(dec!(0.125), 2), dec!(0.13));
    }

    #[test]
    fn exact_half_negative_rounds_down_away_from_zero() {
        assert_eq!(round_half_away_from_zero(dec!(-0.5), 0), dec!(-1));
        assert_eq!(round_half_away_from_zero(dec!(-1.5), 0), dec!(-2));
        assert_eq!(round_half_away_from_zero(dec!(-2.5), 0), dec!(-3)); // bankerské: -2
        assert_eq!(round_half_away_from_zero(dec!(-0.005), 2), dec!(-0.01));
    }

    #[test]
    fn just_below_half_rounds_toward_zero() {
        // 28-číslicové .4999… je menej ako polovica → k nule.
        assert_eq!(
            round_half_away_from_zero(d("0.4999999999999999999999999999"), 0),
            Decimal::ZERO
        );
        // 0,4999 na 2 miesta: tretia číslica je 9, nie polovica → bežne nahor
        assert_eq!(round_half_away_from_zero(dec!(0.4999), 2), dec!(0.50));
        assert_eq!(
            round_half_away_from_zero(dec!(0.4949999999999999999999999999), 2),
            dec!(0.49)
        );
    }

    #[test]
    fn just_above_half_rounds_away() {
        assert_eq!(
            round_half_away_from_zero(d("0.5000000000000000000000000001"), 0),
            Decimal::ONE
        );
        assert_eq!(
            round_half_away_from_zero(d("-0.5000000000000000000000000001"), 0),
            dec!(-1)
        );
    }

    #[test]
    fn zero_is_stable_at_every_scale() {
        for scale in 0..=8u32 {
            assert_eq!(
                round_half_away_from_zero(Decimal::ZERO, scale),
                Decimal::ZERO
            );
        }
    }

    #[test]
    fn scale_zero_boundaries() {
        assert_eq!(round_half_away_from_zero(dec!(1234.5), 0), dec!(1235));
        assert_eq!(round_half_away_from_zero(dec!(-1234.5), 0), dec!(-1235));
        assert_eq!(
            round_half_away_from_zero(dec!(1234.4999999999999999999999999), 0),
            dec!(1234)
        );
    }

    #[test]
    fn scale_eight_boundaries() {
        // strop krypto meny z D-35
        assert_eq!(
            round_half_away_from_zero(dec!(0.000000005), 8),
            dec!(0.00000001)
        );
        assert_eq!(
            round_half_away_from_zero(dec!(-0.000000005), 8),
            dec!(-0.00000001)
        );
        assert_eq!(
            round_half_away_from_zero(dec!(0.000000004999999999999999999), 8),
            Decimal::ZERO
        );
    }

    #[test]
    fn rounding_is_idempotent_on_examples() {
        for s in [
            dec!(0.5),
            dec!(-0.5),
            dec!(2.675),
            dec!(-2.675),
            dec!(0.000000005),
        ] {
            for scale in 0..=8u32 {
                let once = round_half_away_from_zero(s, scale);
                assert_eq!(
                    round_half_away_from_zero(once, scale),
                    once,
                    "{s} @ {scale}"
                );
            }
        }
    }
}
