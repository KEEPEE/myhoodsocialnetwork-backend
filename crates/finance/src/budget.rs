//! F18j rez 1 (WI 61): **čistá doména rozpočtov** — rozklad rozpočtového
//! obdobia (mesiac/rok/kategória) a funkcia
//! `(riadky, mena knihy) → (plán, skutočnosť, rozdiel)` per mesiac a per
//! kategória.
//!
//! Rez 1 je **zámerne úzky**, po precedentu WI 59 rez 1 ([`crate::schedule`]):
//! žiadna migrácia, žiadna DB, žiadna REST routa, žiadny `fin.op`, žiadna
//! zmena projekcie, žiadne `FIN_PROJECTION_VERSION` — to všetko je rez 2.
//! Dôvod: agregácia rozpočtu musí byť **tá istá čistá deterministická
//! funkcia** bez ohľadu na to, odkiaľ riadky prídu (projekcia, fixture,
//! test), a rez 2 ju len naviaže na log operácií.
//!
//! # D-35 / D-74 / D-75
//! - sumy sú **i64 minor units** ([`Money`]); sčítanie je `checked_add`,
//!   odčítanie `checked_sub` — pretáčanie je chyba, nikdy tiché wrapnutie,
//! - mierka na výstupe vychádza **vždy z `currency.scale`** (D-74: mierka
//!   je súčasť kontraktu, nie tichá `2`) — report nesie celú menu a
//!   [`BudgetReport::to_major`] prevádza cez [`Money::to_decimal`], teda
//!   presne touto mierkou; test `jpy_skala_0_nesa_ticho_neskali` drží, že
//!   JPY (scale 0) nedostáva desatinnú časť a EUR (scale 2) áno,
//! - jediné zaokrúhlenie v module je [`round_half_away_from_zero`]
//!   ([`budget_progress_percent`]); žiadne `f64`, žiadny `.round()`,
//!   žiadny float medzivýpočet.
//!
//! # Sémantika
//! - obdobie je **kalendárny mesiac** `(year, month)` odvodený z dátumu
//!   riadka — [`period_of`] je jediný zdroj rozkladu; pracujeme výhradne s
//!   kalendárnym dátumom bez času a pásma ([`Date`]), žiadne systémové
//!   hodiny (determinizmus, pozri [`crate::schedule`]),
//! - `diff = actual − plan` — pod plánu je **záporné číslo**, nie
//!   samostatný príznak;
//! - **prázdna množina nie je chyba**: report s prázdym zoznamom období a
//!   nulovými súčtami. Menou je parameter funkcie, preto sú nulové súčty
//!   definované — na rozdiel od [`Money::sum`], ktoré z prázdneho zoznamu
//!   menu nezistí;
//! - poradie období aj kategórií je **deterministické podľa kľúča**
//!   (BTreeMap), nezávislé od poradia vstupných riadkov — test
//!   `poradie_riadkov_nemeni_report`;
//! - riadok v inej mene, než je mena knihy, je **chyba**
//!   ([`FinanceError::CurrencyMismatch`]), nie tichá konverzia.

use core::fmt;

use std::collections::BTreeMap;

use rust_decimal::Decimal;

use crate::currency::Currency;
use crate::ids::CategoryId;
use crate::money::{FinanceError, Money};
use crate::rate::Date;
use crate::rounding::round_half_away_from_zero;

/// Kľúč rozpočtového obdobia: kalendárny mesiac. Rok je `i32` ako v [`Date`]
/// (rozsah prísneho ISO formátu), mesiac `u8` v rozsahu 1..=12 — oboje
/// priamo zo súčastí dátumu, žiadne tiché orezanie.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BudgetPeriod {
    pub year: i32,
    pub month: u8,
}

impl fmt::Display for BudgetPeriod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}", self.year, self.month)
    }
}

/// Rozklad dátumu na rozpočtové obdobie — **jediný zdroj** mesiaca a roka.
/// Mesiac je súčasť kalendárneho dátumu, nie časová značka: žiadne časové
/// pásmo, žiadne hodiny uzla (D-35, determinizmus ako v [`crate::schedule`]).
pub fn period_of(date: Date) -> BudgetPeriod {
    BudgetPeriod {
        year: date.year,
        month: date.month,
    }
}

/// Druh rozpočtovej položky. Plán je záväzok, skutočnosť čerpanie;
/// rozdiel počíta funkcia pri čítaní — nikto ho neukladá (DoD F18:
/// „čerpanie počíta projekcia, nikdy ho neukladá klient“).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BudgetEntryKind {
    Plan,
    Actual,
}

/// Jeden vstupný riadok rozpočtu: dátum, kategória, plan/actual, suma.
/// Suma je [`Money`] (i64 minor units + mena) — ten istý typ ako projekcia,
/// žiadny medzityp s `f64` a žiadna reťazcová suma.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetEntry {
    pub date: Date,
    pub category: CategoryId,
    pub kind: BudgetEntryKind,
    pub amount: Money,
}

/// Súčet jednej vetvy (plan / actual / diff) v i64 minor units.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BudgetTotals {
    pub plan_minor: i64,
    pub actual_minor: i64,
    pub diff_minor: i64,
}

impl BudgetTotals {
    /// `diff = actual − plan`, overflow kontrolovaný (`checked_sub`).
    /// `i64::MIN − 1` nedostaneme ticho — vráti chybu.
    fn from_parts(plan_minor: i64, actual_minor: i64) -> Result<Self, FinanceError> {
        let diff_minor = actual_minor
            .checked_sub(plan_minor)
            .ok_or(FinanceError::Overflow)?;
        Ok(BudgetTotals {
            plan_minor,
            actual_minor,
            diff_minor,
        })
    }
}

/// Rozklad per kategória vnútri jedného obdobia.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetCategoryRow {
    pub category: CategoryId,
    pub totals: BudgetTotals,
}

/// Rozklad per obdobie (mesiac/rok) a vnútri neho per kategória.
/// Súčet kategóriových riadkov sa rovní súčtu obdobia — invariant,
/// ktorý testy merajú nezávislým spočítaním riadkov.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetPeriodRow {
    pub period: BudgetPeriod,
    pub totals: BudgetTotals,
    pub categories: Vec<BudgetCategoryRow>,
}

/// Výsledok agregácie: per-obdobné riadky zoradené vzostupne, celkové
/// súčty a **mena knihy vrátane mierky** (D-74 — mierka na výstupe,
/// nie tichá `2`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetReport {
    /// Mena knihy — report ju nesie celú, nie len kód: mierka patrí
    /// do kontraktu (D-74) a volajúci nesmie hádať `2`.
    pub currency: Currency,
    pub periods: Vec<BudgetPeriodRow>,
    pub total: BudgetTotals,
}

impl BudgetReport {
    /// Minor units → veľké jednotky ako presný `Decimal`. Škála výsledku
    /// je **vždy `currency.scale`** (JPY 0, EUR 2, krypto 8) — prevod ide
    /// cez [`Money::to_decimal`], jediné miesto, ktoré minor→major robí.
    pub fn to_major(&self, amount_minor: i64) -> Decimal {
        Money::new(amount_minor, self.currency.clone()).to_decimal()
    }
}

/// Čistá doménová funkcia rezu 1: `(riadky, mena knihy) → rozpočtový
/// report` s rozkladom mesiac/rok/kategória.
///
/// - sčítanie i64 minor units je **presné** (D-35), preto sa mesačný súčet
///   rovná súčtu riadkov bez výnimky — test to merá nezávislým spočítaním,
/// - riadok v inej mene než mena knihy → [`FinanceError::CurrencyMismatch`],
/// - súčet, ktorý by pretlačil i64 → [`FinanceError::Overflow`],
/// - prázdny vstup → prázdny report s nulovými súčtami, **nie chyba**.
pub fn budget_period_sums(
    entries: &[BudgetEntry],
    book_currency: &Currency,
) -> Result<BudgetReport, FinanceError> {
    // BTreeMap: poradie kľúčov je deterministické samo (mesiac/rok,
    // potom kategória) — bez triedenia, ktoré by závislo od poradia vstupu.
    let mut by_period: BTreeMap<BudgetPeriod, [i64; 2]> = BTreeMap::new();
    let mut by_period_category: BTreeMap<(BudgetPeriod, CategoryId), [i64; 2]> = BTreeMap::new();
    let mut grand = [0i64; 2];

    for entry in entries {
        if !entry.amount.currency.is_same(book_currency) {
            return Err(FinanceError::CurrencyMismatch {
                expected: book_currency.code.clone(),
                got: entry.amount.currency.code.clone(),
            });
        }
        let slot = match entry.kind {
            BudgetEntryKind::Plan => 0,
            BudgetEntryKind::Actual => 1,
        };
        let minor = entry.amount.amount_minor;
        let period = period_of(entry.date);

        let row = by_period.entry(period).or_insert([0, 0]);
        row[slot] = row[slot].checked_add(minor).ok_or(FinanceError::Overflow)?;

        let cat_row = by_period_category
            .entry((period, entry.category))
            .or_insert([0, 0]);
        cat_row[slot] = cat_row[slot]
            .checked_add(minor)
            .ok_or(FinanceError::Overflow)?;

        grand[slot] = grand[slot].checked_add(minor).ok_or(FinanceError::Overflow)?;
    }

    // Kategórie sú v BTreeMap zoradené (period, category) — prechádzame
    // raz a priraďujeme k aktuálnemu obdobiu.
    let mut periods: Vec<BudgetPeriodRow> = Vec::with_capacity(by_period.len());
    let mut categories: Vec<BudgetCategoryRow> = Vec::new();
    let mut current: Option<BudgetPeriod> = None;
    for ((period, category), [plan, actual]) in by_period_category {
        if current != Some(period) {
            if let Some(previous) = current {
                push_period(&mut periods, previous, &by_period, &categories)?;
                categories.clear();
            }
            current = Some(period);
        }
        categories.push(BudgetCategoryRow {
            category,
            totals: BudgetTotals::from_parts(plan, actual)?,
        });
    }
    if let Some(last) = current {
        push_period(&mut periods, last, &by_period, &categories)?;
    }

    Ok(BudgetReport {
        currency: book_currency.clone(),
        periods,
        total: BudgetTotals::from_parts(grand[0], grand[1])?,
    })
}

/// Vyčerpanie plánu v percentách: `actual / plan × 100`, zaokrúhlené
/// **jedinou** rounding funkciou projektu [`round_half_away_from_zero`]
/// na `scale` desatinných miest.
///
/// - `plan == 0` → `None`: pomer nie je definovaný. Nie je to chyba a nie
///   je to tichá nula — nula by tvrdila „nič nečerpané“, čo pri nulovom
///   pláne nevieme;
/// - pracuje s minor units priamo: pomer dvoch súm v tej istej menu je
///   na mierke nezávislý, preto tu nie je žiadne `10^scale` a žiadny float.
pub fn budget_progress_percent(actual_minor: i64, plan_minor: i64, scale: u32) -> Option<Decimal> {
    if plan_minor == 0 {
        return None;
    }
    let ratio = Decimal::new(actual_minor, 0).checked_div(Decimal::new(plan_minor, 0))?;
    let percent = ratio.checked_mul(Decimal::from(100_u8))?;
    Some(round_half_away_from_zero(percent, scale))
}

/// Uzavrie jedno obdobie: súčty + priradené kategórie.
fn push_period(
    periods: &mut Vec<BudgetPeriodRow>,
    period: BudgetPeriod,
    by_period: &BTreeMap<BudgetPeriod, [i64; 2]>,
    categories: &[BudgetCategoryRow],
) -> Result<(), FinanceError> {
    let [plan, actual] = by_period
        .get(&period)
        .copied()
        .expect("obdobie v kľúčoch kategórií musí mať vlastný súčet");
    periods.push(BudgetPeriodRow {
        period,
        totals: BudgetTotals::from_parts(plan, actual)?,
        categories: categories.to_vec(),
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // --- helpery -----------------------------------------------------------

    fn eur() -> Currency {
        Currency::iso("EUR").unwrap()
    }
    fn jpy() -> Currency {
        Currency::iso("JPY").unwrap()
    }
    fn czk() -> Currency {
        Currency::iso("CZK").unwrap()
    }
    fn d(s: &str) -> Date {
        Date::from_iso(s).expect("platný ISO dátum")
    }
    fn entry(
        date: &str,
        category: u64,
        kind: BudgetEntryKind,
        minor: i64,
        currency: &Currency,
    ) -> BudgetEntry {
        BudgetEntry {
            date: d(date),
            category: CategoryId(category),
            kind,
            amount: Money::new(minor, currency.clone()),
        }
    }

    /// Deterministický generátor (splitmix64) — test je opakovateľný,
    /// žiadny `rand` a žiadne hodiny.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }
    }

    // --- 1) mesačné súčty vs. NEZÁVISLÝ súčet riadkov (vzor wi65_report) ---

    #[test]
    fn mesacne_sucty_sedia_s_nezavislym_suctom_riadkov() {
        let currency = eur();
        // 240 riadkov: 12 mesiacov × 20 riadkov, 4 kategórie, plan/actual,
        // sumy −100 000..=100 000 minor units (aj záporné — opravy, vrátky).
        let mut rng = Lcg(0x2545_F491_4F6C_DD1D);
        let mut entries: Vec<BudgetEntry> = Vec::new();
        for i in 0..240u64 {
            let month = u8::try_from(i % 12 + 1).unwrap();
            let day = u8::try_from(rng.next() % 28 + 1).unwrap(); // 1..=28, vždy platný
            let category = rng.next() % 4 + 1;
            let kind = if rng.next() % 2 == 0 {
                BudgetEntryKind::Plan
            } else {
                BudgetEntryKind::Actual
            };
            let minor = i64::try_from(rng.next() % 100_001).unwrap() - 50_000;
            entries.push(BudgetEntry {
                date: Date::new(2025, month, day).unwrap(),
                category: CategoryId(category),
                kind,
                amount: Money::new(minor, currency.clone()),
            });
        }

        let report = budget_period_sums(&entries, &currency).unwrap();

        // Očakávania počítané **iným kódom**: naívna slučka s HashMap a
        // `+=` bez checked-aritmetiky — nie volanie tej istej funkcie.
        let mut expect_period: std::collections::HashMap<(i32, u8), [i64; 2]> =
            std::collections::HashMap::new();
        let mut expect_cat: std::collections::HashMap<((i32, u8), u64), [i64; 2]> =
            std::collections::HashMap::new();
        let mut expect_total = [0i64; 2];
        for e in &entries {
            let key = (e.date.year, e.date.month);
            let minor = e.amount.amount_minor;
            let bucket = match e.kind {
                BudgetEntryKind::Plan => 0usize,
                BudgetEntryKind::Actual => 1usize,
            };
            let p = expect_period.entry(key).or_insert([0, 0]);
            p[bucket] += minor;
            let c = expect_cat.entry((key, e.category.0)).or_insert([0, 0]);
            c[bucket] += minor;
            expect_total[bucket] += minor;
        }

        // Per mesiac: plan, actual aj diff musia sedieť s nezávislým súčtom.
        assert_eq!(report.periods.len(), expect_period.len());
        for row in &report.periods {
            let [plan, actual] = expect_period[&(row.period.year, row.period.month)];
            assert_eq!(row.totals.plan_minor, plan, "plan {}", row.period);
            assert_eq!(row.totals.actual_minor, actual, "actual {}", row.period);
            assert_eq!(
                row.totals.diff_minor,
                actual - plan,
                "diff {}",
                row.period
            );
        }
        // Per kategória vnútri mesiaca — tiež nezávislý základ.
        for row in &report.periods {
            for cat in &row.categories {
                let [plan, actual] =
                    expect_cat[&((row.period.year, row.period.month), cat.category.0)];
                assert_eq!(cat.totals.plan_minor, plan);
                assert_eq!(cat.totals.actual_minor, actual);
                assert_eq!(cat.totals.diff_minor, actual - plan);
            }
            // kategórie musia byť úplný rozklad obdobia (súčet = súčet)
            let cat_plan: i64 = row.categories.iter().map(|c| c.totals.plan_minor).sum();
            let cat_actual: i64 = row.categories.iter().map(|c| c.totals.actual_minor).sum();
            assert_eq!(cat_plan, row.totals.plan_minor, "rozklad plan {}", row.period);
            assert_eq!(
                cat_actual, row.totals.actual_minor,
                "rozklad actual {}",
                row.period
            );
        }
        // Grand total = súčet mesiacov = nezávislý súčet riadkov.
        let months_plan: i64 = report.periods.iter().map(|r| r.totals.plan_minor).sum();
        let months_actual: i64 = report.periods.iter().map(|r| r.totals.actual_minor).sum();
        assert_eq!(report.total.plan_minor, months_plan);
        assert_eq!(report.total.actual_minor, months_actual);
        assert_eq!(report.total.plan_minor, expect_total[0]);
        assert_eq!(report.total.actual_minor, expect_total[1]);
        assert_eq!(report.total.diff_minor, expect_total[1] - expect_total[0]);
    }

    // --- 2) mierka z currency_scale, nikdy tichá 2 (D-74) ------------------

    #[test]
    fn jpy_skala_0_nesa_ticho_neskali() {
        let jpy = jpy();
        assert_eq!(jpy.scale, 0, "JPY má v registry škálu 0");
        let entries = vec![
            entry("2025-03-10", 1, BudgetEntryKind::Plan, 1234, &jpy),
            entry("2025-03-15", 1, BudgetEntryKind::Actual, 1000, &jpy),
        ];
        let report = budget_period_sums(&entries, &jpy).unwrap();

        // minor units: JPY 1234 je 1234, nie 123 400 — nikde sa násobí 100
        assert_eq!(report.total.plan_minor, 1234);
        assert_eq!(report.total.actual_minor, 1000);
        assert_eq!(report.total.diff_minor, -234, "pod plánu = záporný diff");
        // major: škála 0 → žiadna desatinná časť; keby funkcia ticho
        // použila 2, vyšlo by 12.34 a tento assert praskne
        assert_eq!(report.to_major(1234), Decimal::new(1234, 0));
        assert_eq!(report.to_major(1234).scale(), 0);
        assert_eq!(report.currency.scale, 0, "mierka na výstupe z meny (D-74)");

        // EUR s tou istou minor hodnotou je iné číslo — mierka naozaj
        // pochádza z meny, nie z konštanty
        let eur = eur();
        let eur_entries = vec![entry(
            "2025-03-10",
            1,
            BudgetEntryKind::Plan,
            1234,
            &eur,
        )];
        let eur_report = budget_period_sums(&eur_entries, &eur).unwrap();
        assert_eq!(eur_report.to_major(1234), Decimal::new(1234, 2));
        assert_eq!(eur_report.currency.scale, 2);
        assert_ne!(
            report.to_major(1234),
            eur_report.to_major(1234),
            "JPY a EUR s rovnakou minor hodnotou sa nesmú rovnať"
        );
    }

    // --- 3) prázdna množina nie je chyba -----------------------------------

    #[test]
    fn prazdna_mnozina_nie_je_chyba() {
        let report = budget_period_sums(&[], &eur()).unwrap();
        assert!(report.periods.is_empty());
        assert_eq!(report.total, BudgetTotals::default());
        assert_eq!(report.total.plan_minor, 0);
        assert_eq!(report.total.actual_minor, 0);
        assert_eq!(report.total.diff_minor, 0);
        // mena je definovaná aj pre prázdny report — preto nulové súčty
        // nie sú neznáme (na rozdiel od Money::sum, ktorý menu z prázdna
        // nezistí a vracia EmptySum)
        assert_eq!(report.currency.scale, 2);
        assert_eq!(report.to_major(0), Decimal::ZERO);
    }

    // --- 4) hraničné dátumy a prestupný rok ---------------------------------

    #[test]
    fn hranicne_datumy_a_prestupny_rok() {
        assert_eq!(
            period_of(d("2024-01-01")),
            BudgetPeriod {
                year: 2024,
                month: 1
            }
        );
        assert_eq!(
            period_of(d("2024-01-31")),
            BudgetPeriod {
                year: 2024,
                month: 1
            }
        );
        // 29. 2. 2024 existuje (prestupný rok) a patrí do februára
        assert_eq!(
            period_of(d("2024-02-29")),
            BudgetPeriod {
                year: 2024,
                month: 2
            }
        );
        // 2025 nie je prestupný: 28. 2. je posledný deň februára
        assert_eq!(
            period_of(d("2025-02-28")),
            BudgetPeriod {
                year: 2025,
                month: 2
            }
        );
        // hranica roka: 31. 12. nesmie preskočiť do januára a naopak
        assert_eq!(
            period_of(d("2024-12-31")),
            BudgetPeriod {
                year: 2024,
                month: 12
            }
        );
        assert_eq!(
            period_of(d("2025-01-01")),
            BudgetPeriod {
                year: 2025,
                month: 1
            }
        );

        // riadky na hraniciach musia spadnúť do správnych vedier
        let eur = eur();
        let entries = vec![
            entry("2024-02-29", 1, BudgetEntryKind::Plan, 100, &eur),
            entry("2024-03-01", 1, BudgetEntryKind::Actual, 70, &eur),
            entry("2024-12-31", 2, BudgetEntryKind::Plan, 500, &eur),
            entry("2025-01-01", 2, BudgetEntryKind::Actual, 400, &eur),
        ];
        let report = budget_period_sums(&entries, &eur).unwrap();
        let keys: Vec<BudgetPeriod> = report.periods.iter().map(|r| r.period).collect();
        assert_eq!(
            keys,
            vec![
                BudgetPeriod {
                    year: 2024,
                    month: 2
                },
                BudgetPeriod {
                    year: 2024,
                    month: 3
                },
                BudgetPeriod {
                    year: 2024,
                    month: 12
                },
                BudgetPeriod {
                    year: 2025,
                    month: 1
                },
            ]
        );
        assert_eq!(report.periods[0].totals.plan_minor, 100);
        assert_eq!(report.periods[0].totals.actual_minor, 0);
        assert_eq!(report.periods[1].totals.actual_minor, 70);
        assert_eq!(report.periods[2].totals.diff_minor, -500, "plan bez actual");
        assert_eq!(report.periods[3].totals.diff_minor, 400, "actual bez planu");
    }

    // --- 5) determinita: poradie vstupu nerozhoduje -------------------------

    #[test]
    fn poradie_riadkov_nemeni_report() {
        let eur = eur();
        let mut rng = Lcg(0x0BAD_C0DE_DEAD_BEEF);
        let mut entries: Vec<BudgetEntry> = Vec::new();
        for i in 0..60u64 {
            let month = u8::try_from(i % 6 + 1).unwrap();
            let day = u8::try_from(rng.next() % 28 + 1).unwrap();
            entries.push(BudgetEntry {
                date: Date::new(2025, month, day).unwrap(),
                category: CategoryId(rng.next() % 3 + 1),
                kind: if rng.next() % 2 == 0 {
                    BudgetEntryKind::Plan
                } else {
                    BudgetEntryKind::Actual
                },
                amount: Money::new(i64::try_from(rng.next() % 10_001).unwrap(), eur.clone()),
            });
        }
        let base = budget_period_sums(&entries, &eur).unwrap();

        let mut reversed = entries.clone();
        reversed.reverse();
        assert_eq!(base, budget_period_sums(&reversed, &eur).unwrap());

        let mut rotated = entries.clone();
        rotated.rotate_left(7);
        assert_eq!(base, budget_period_sums(&rotated, &eur).unwrap());

        // obdobia aj kategórie sú zoradené podľa kľúča, nie podľa vstupu
        let mut periods = base.periods.clone();
        periods.sort_by_key(|r| r.period);
        assert_eq!(periods, base.periods);
        for row in &base.periods {
            let mut cats = row.categories.clone();
            cats.sort_by_key(|c| c.category);
            assert_eq!(cats, row.categories);
        }
    }

    // --- 6) miešanie mien je chyba, nie tichá konverzia ---------------------

    #[test]
    fn riadok_v_inej_mene_nez_mena_knihy_je_chyba() {
        let entries = vec![
            entry("2025-05-05", 1, BudgetEntryKind::Plan, 100, &eur()),
            entry("2025-05-06", 1, BudgetEntryKind::Actual, 100, &czk()),
        ];
        let err = budget_period_sums(&entries, &eur()).unwrap_err();
        assert_eq!(
            err,
            FinanceError::CurrencyMismatch {
                expected: "EUR".into(),
                got: "CZK".into()
            }
        );
    }

    // --- 7) overflow i64 je chyba, nie tiché wrapnutie ----------------------

    #[test]
    fn overflow_i64_je_chyba_nie_wrapnutie() {
        let eur = eur();
        // sčítanie cez hranicu i64
        let entries = vec![
            entry("2025-06-01", 1, BudgetEntryKind::Plan, i64::MAX, &eur),
            entry("2025-06-02", 1, BudgetEntryKind::Plan, 1, &eur),
        ];
        assert_eq!(
            budget_period_sums(&entries, &eur).unwrap_err(),
            FinanceError::Overflow
        );
        // diff cez hranicu: actual − plan = 1 − i64::MIN
        let entries = vec![
            entry("2025-06-01", 1, BudgetEntryKind::Plan, i64::MIN, &eur),
            entry("2025-06-02", 1, BudgetEntryKind::Actual, 1, &eur),
        ];
        assert_eq!(
            budget_period_sums(&entries, &eur).unwrap_err(),
            FinanceError::Overflow
        );
        // tesne pod hranicou to prejde — stráž je presná, nie konzervatívna
        let entries = vec![
            entry("2025-06-01", 1, BudgetEntryKind::Plan, i64::MAX - 1, &eur),
            entry("2025-06-02", 1, BudgetEntryKind::Plan, 1, &eur),
        ];
        let report = budget_period_sums(&entries, &eur).unwrap();
        assert_eq!(report.total.plan_minor, i64::MAX);
    }

    // --- 8) vyčerpanie plánu: jediná rounding funkcia, half-away-from-zero --

    #[test]
    fn progress_percent_rounduje_half_away_from_zero() {
        // 12,5 % → 13 (bankerské by dalo 12 — D-35 to zakazuje)
        assert_eq!(
            budget_progress_percent(125, 1000, 0),
            Some(Decimal::new(13, 0))
        );
        // −12,5 % → −13 (polovica PREČ od nuly, nie k nule)
        assert_eq!(
            budget_progress_percent(-125, 1000, 0),
            Some(Decimal::new(-13, 0))
        );
        // presné hodnoty sa zaokrúhľovaním nemenia
        assert_eq!(
            budget_progress_percent(150, 100, 2),
            Some(Decimal::new(15000, 2))
        );
        assert_eq!(
            budget_progress_percent(0, 500, 2),
            Some(Decimal::new(0, 2))
        );
        // plan 0 → None: pomer nie je definovaný, nie tichá nula
        assert_eq!(budget_progress_percent(500, 0, 2), None);
        assert_eq!(budget_progress_percent(0, 0, 2), None);
        // záporný plán (obrácený rozpočet) neznamená panic — podiel je
        // definovaný a zaokrúhlenie platí rovnako
        assert_eq!(
            budget_progress_percent(-50, -200, 2),
            Some(Decimal::new(2500, 2))
        );
    }
}
