//! Property testy zaokrúhľovania a round-tripu (povinné pre MYHSN-77).
//!
//! Strážané vlastnosti (znenie úlohy):
//! 1. zaokrúhľovanie je idempotentné;
//! 2. `round(x, s)` sa líši od `x` najviac o pol jednotky škály;
//! 3. polovica ide **preč od nuly** (nie bankerské zaokrúhľovanie);
//! 4. zaokrúhľovanie nezávisí od poradia operácií, ktoré nemajú zaokrúhliť
//!    (presný posun o násobok jednotky škály, presné škálovanie 10^k);
//! 5. súčtová invariant: pre rovnakú menu (i64 minor units) platí rovnosť
//!    bez výnimky; pre kros-menu prevod platiť nemusí — test
//!    `cross_currency_sum_may_differ_and_that_is_by_design` ukazuje konkrétny
//!    kontrapríklad a dôvod (D-35: zaokrúhlenie je súčasť operácie, nikdy sa
//!    nedopočítava spätne inými kurzami);
//! 6. TEXT round-trip: Decimal → text → Decimal bez straty; kanonický text
//!    je pre ekvivalentné hodnoty rovnaký.

use finance::{convert, rate_from_text, rate_to_text, round_half_away_from_zero, Currency, Money};
use proptest::prelude::*;
use rust_decimal::Decimal;

/// Generátor Decimal-hodnôt: mantissa i64, škála 0..=12. Všetky hodnoty sú
/// presné (Decimal je presný typ, nie float).
fn dec_any() -> impl Strategy<Value = Decimal> {
    (any::<i64>(), 0u32..=12u32).prop_map(|(m, s)| Decimal::new(m, s))
}

/// Generátor malých Decimal-hodnôt pre súčty: mantissa do 10⁹, škála 0..=8.
/// Trojica takýchto hodnôt nikdy nepretlačí 96-bit mantisu Decimalu.
fn dec_small() -> impl Strategy<Value = Decimal> {
    (-1_000_000_000i64..1_000_000_000i64, 0u32..=8u32).prop_map(|(m, s)| Decimal::new(m, s))
}

proptest! {
    #[test]
    fn rounding_is_idempotent(x in dec_any(), s in 0u32..=8u32) {
        let once = round_half_away_from_zero(x, s);
        prop_assert_eq!(round_half_away_from_zero(once, s), once);
    }

    #[test]
    fn rounding_moves_at_most_half_unit(x in dec_any(), s in 0u32..=8u32) {
        let r = round_half_away_from_zero(x, s);
        // polovica jednotky škály s = 5 · 10^-(s+1)
        let half = Decimal::new(5, s + 1);
        let diff = (r - x).abs();
        prop_assert!(
            diff <= half,
            "|{r} - {x}| = {diff} > polovičná jednotka {half}",
            r = r,
            x = x,
            diff = diff,
            half = half
        );
    }

    #[test]
    fn midpoint_rounds_away_from_zero(k in -100_000i64..100_000i64, s in 0u32..=8u32) {
        // V DESADKOVEJ sústave je polovica medzi susednými hodnotami na škále
        // s číslo (k + 0,5)·10^-s = (10k+5)·10^-(s+1) — mantisa končí číslicou
        // 5 (nie hocijaká nepárna; to bol môj prvý omyl, ktorý proptest chytil).
        let mid = 10 * k + 5;
        let x = Decimal::new(mid, s + 1);
        let r = round_half_away_from_zero(x, s);
        let half = Decimal::new(5, s + 1); // 0,5 jednotky škály s
        if mid > 0 {
            prop_assert_eq!(
                r - x,
                half,
                "kladná polovica {x} sa musí zaokrúhliť nahor",
                x = x
            );
        } else {
            prop_assert_eq!(
                x - r,
                half,
                "záporná polovica {x} sa musí zaokrúhliť nadol (preč od nuly)",
                x = x
            );
        }
    }

    #[test]
    fn exact_shift_commutes_with_rounding(
        x in dec_any(),
        s in 0u32..=8u32,
        n in -1_000_000i64..1_000_000i64,
    ) {
        // Presný posun o násobok jednotky škály (operácia bez zaokrúhlenia)
        // sa nesmie meniť podľa toho, či zaokrúhlime pred ním alebo po ňom:
        // round(x + n·10^-s, s) == round(x, s) + n·10^-s.
        let shift = Decimal::new(n, s);
        let shifted = x.checked_add(shift);
        let rounded_then_shifted = round_half_away_from_zero(x, s).checked_add(shift);
        // presýtenie 96-bit mantisy je mimo rozsahu vlastnosti — vynecháme
        prop_assume!(shifted.is_some() && rounded_then_shifted.is_some());
        let left = round_half_away_from_zero(shifted.unwrap(), s);
        let right = rounded_then_shifted.unwrap();
        prop_assert_eq!(left, right);
    }

    #[test]
    fn rounding_ignores_order_of_exact_operations(
        a in dec_small(),
        b in dec_small(),
        c in dec_small(),
        s in 0u32..=8u32,
    ) {
        // „Zaokrúhľovanie nezávisí od poradia operácií, ktoré nemajú
        // zaokrúhliť“: presné sčítanie (Decimal, bez zaokrúhlenia) je
        // komutatívne a asociatívne, takže výsledok JEDINÉHO zaokrúhlenia
        // súčtu sa nesmie meniť podľa toho, v akom poradí sme sčítali:
        // round((a+b)+c, s) == round(a+(b+c), s) == round((a+c)+b, s).
        // (Poznámka: môj prvý návrh tejto vlastnosti — zámena s presným
        // škálovaním 10^k — bol nepravdivý: škálovanie posúva aj číslicu,
        // o ktorej sa rozhoduje; proptest to chytil. Presný posun o násobok
        // jednotky škály stráža `exact_shift_commutes_with_rounding`.)
        let ab = a.checked_add(b);
        let abc = ab.and_then(|v| v.checked_add(c));
        let bc = b.checked_add(c);
        let a_bc = bc.and_then(|v| a.checked_add(v));
        let ac = a.checked_add(c);
        let acb = ac.and_then(|v| v.checked_add(b));
        prop_assume!(abc.is_some() && a_bc.is_some() && acb.is_some());
        let left = round_half_away_from_zero(abc.unwrap(), s);
        let right = round_half_away_from_zero(a_bc.unwrap(), s);
        let third = round_half_away_from_zero(acb.unwrap(), s);
        prop_assert_eq!(left, right);
        prop_assert_eq!(left, third);
    }

    #[test]
    fn same_currency_sum_is_exact(
        rows in prop::collection::vec(-1_000_000_000i64..1_000_000_000i64, 1..64),
    ) {
        // Sčítanie i64 minor units je presné: súčet zaokrúhlený = zaokrúhlený
        // súčet (obe sú to isté celé číslo) — pre rovnakú menu bez výnimky.
        let eur = Currency::iso("EUR").unwrap();
        let monies: Vec<Money> = rows.iter().map(|&v| Money::new(v, eur.clone())).collect();
        let total = Money::sum(&monies)
            .map_err(|e| TestCaseError::fail(format!("neočakávaná chyba súčtu: {e}")))?;
        let exact: i64 = rows.iter().sum();
        prop_assert_eq!(total.amount_minor, exact);
        // zaokrúhlenie súčtu na škálu meny nič nezmení (i64 je už na škále)
        let dec_total = total.to_decimal();
        prop_assert_eq!(round_half_away_from_zero(dec_total, 2), dec_total);
    }

    #[test]
    fn text_round_trip_is_lossless(m in any::<i64>(), s in 0u32..=20u32) {
        let d = Decimal::new(m, s);
        let text = rate_to_text(d);
        let back = rate_from_text(&text)
            .map_err(|e| TestCaseError::fail(format!("{text:?}: {e}")))?;
        prop_assert_eq!(d, back, "round-trip {text:?}", text = text);
        // kanonicita: text kanonického textu je ten istý text
        prop_assert_eq!(rate_to_text(back), text);
    }

    #[test]
    fn canonical_text_equal_for_equivalent_values(
        m in -1_000_000_000_000_000i64..1_000_000_000_000_000i64,
        s in 0u32..=18u32,
    ) {
        // m·10^-s a (10m)·10^-(s+1) sú ekvivalentné hodnoty
        // (0,10 vs 0,1) → kanonický text sa musí rovnať.
        let a = Decimal::new(m, s);
        let b = Decimal::new(m * 10, s + 1);
        prop_assert_eq!(rate_to_text(a), rate_to_text(b));
    }

    #[test]
    fn convert_applies_exactly_one_rounding(
        minor in -1_000_000_000i64..1_000_000_000i64,
        rate_m in -1_000_000_000i64..1_000_000_000i64,
        rate_s in 0u32..=6u32,
    ) {
        // Výsledok convert() je presne `round_half_away_from_zero(major·rate, 2)`
        // — jediné zaokrúhlenie. Dvojité zaokrúhlenie by túto rovnosť porušilo.
        let eur = Currency::iso("EUR").unwrap();
        let czk = Currency::iso("CZK").unwrap();
        let amount = Money::new(minor, eur);
        let rate = Decimal::new(rate_m, rate_s);
        match convert(&amount, rate, &czk) {
            Ok(m) => {
                let expected_major = round_half_away_from_zero(amount.to_decimal() * rate, 2);
                prop_assert_eq!(m.to_decimal(), expected_major);
            }
            Err(e) => {
                // chyba je prípustná len pri nekladnom kurze
                prop_assert!(
                    rate.is_zero() || rate.is_sign_negative(),
                    "neočakávaná chyba: {e}",
                    e = e
                );
            }
        }
    }
}

/// Súčtová invariant NIE je platná pre kros-menu prevod — test ukazuje
/// konkrétny kontrapríklad a dokumentuje, kde a prečo to neplatí.
///
/// Prečo: D-35 viaže zaokrúhlenie na operáciu — každý prevod sa zaokrúhli
/// raz pri zápise a výsledok je súčasť operácie; hodnoty sa nikdy
/// nedopočítavajú spätne inými kurzami. Súčet N zaokrúhlených prevodov sa
/// od zaokrúhlenia súčtu líši najviac o N/2 jednotiek cieľovej meny.
/// Presnosť bez výnimky platí len pre sčítanie v tej istej menu
/// (i64 minor units — property test `same_currency_sum_is_exact`).
#[test]
fn cross_currency_sum_may_differ_and_that_is_by_design() {
    let eur = Currency::iso("EUR").unwrap();
    let jpy = Currency::iso("JPY").unwrap(); // škála 0 — tvrdý príklad
    let rate: Decimal = "0.5".parse().unwrap();

    // 3 riadky po 1.01 EUR, každý prepočet zaokrúhlený raz na 0 miest:
    //   1.01 × 0.5 = 0.505 → polovica preč od nuly → 1; 3× → súčet 3
    let rows: Vec<Money> = (0..3).map(|_| Money::new(101, eur.clone())).collect();
    let each: Vec<Money> = rows
        .iter()
        .map(|m| convert(m, rate, &jpy).unwrap())
        .collect();
    let sum_of_converted = Money::sum(&each).unwrap();
    assert_eq!(sum_of_converted.amount_minor, 3);

    // súčet najprv: 3.03 EUR × 0.5 = 1.515 → raz zaokrúhlený na 0 miest → 2
    let total = Money::sum(&rows).unwrap();
    let converted_total = convert(&total, rate, &jpy).unwrap();
    assert_eq!(converted_total.amount_minor, 2);

    // 3 ≠ 2: sčítanie zaokrúhlených prevodov ≠ zaokrúhlený súčet. Rozdiel
    // je 1 ≤ N/2 = 1.5 jednotiek. Takto to D-35 chce — nie je to chyba.
    assert_ne!(sum_of_converted.amount_minor, converted_total.amount_minor);
}
