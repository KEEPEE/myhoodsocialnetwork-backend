//! Property testy investícií (MYHSN-87 / F18l).
//!
//! Integračné testy v `investments.rs` strážia konkrétne čísla. Tento súbor
//! stráži **vlastnosti**, ktoré platia nad ľubovoľným logom — presne tie,
//! ktoré bude v CI potrebovať rebuild-test (doc 1018 §3.1, D-35):
//!
//! 1. **determinizmus:** dva nezávislé prechody toho istého logu dajú
//!    identický stav (kanonický text);
//! 2. **rebuild:** živá projekcia aplikovaná po krokoch sa rovná prechodu
//!    od nuly — kontrolný súčet projekcie nie je šťastia jedného poradia;
//! 3. **konzervácia nákladu:** súčet odobraných nákladov sa rovná súčtu
//!    čistých nákupov a poloha bez kusov nenesie žiadny náklad;
//! 4. **TEXT round-trip ceny:** cena prejde na text a späť bez straty
//!    (D-35: kurzy a sadzby sa ukladajú ako TEXT, nikdy ako REAL).
//!
//! # Prečo generátor hýbe kusmi v mantise, nie delením
//!
//! Prvé kolo generovalo predaje ako `zvyšok / 3`. Doména taký predaj
//! **odmietla**: `1/3 = 0.3333…` má 28 desatinných miest a strop na kusy
//! je 8. Nie je to chyba domény — je to jej pravidlo: predáva sa **počet
//! kusov**, nie zlomok polohy. Generátor preto počíta podiely v celočíslicovej
//! mantise pri pevnej škále 2 a nikdy nevygeneruje nepredajné množstvo.
//!
//! Žiadne floaty: `Decimal` stavia z mantisy a škály, nikdy z `f64`.

use finance::{
    AccountBook, AccountDraft, AccountId, AccountOp, AccountOpKind, AccountType, BookId,
    Currency, Date, InvestmentBook, InvestmentOp, InvestmentOpKind, LotId, Money, OpEnvelope,
    PriceRecord, PriceSource, StockId, TradeId, latest_price_on_or_before, price_from_text,
};
use proptest::prelude::*;
use rust_decimal::Decimal;

const BOOK: BookId = BookId(1);
/// Pevná škála kusov v generátore.
const USCALE: u32 = 2;

fn eur() -> Currency {
    Currency::iso("EUR").unwrap()
}
fn date(day: u8) -> Date {
    Date {
        year: 2026,
        month: 1,
        day: day.clamp(1, 28),
    }
}

/// Kniha s jedným investičným účtom A1.
fn accounts() -> AccountBook {
    let mut book = AccountBook::new(BOOK, eur());
    let op = AccountOp::new(
        OpEnvelope::new(1, date(1), BOOK),
        AccountOpKind::CreateAccount {
            account: AccountId(1),
            draft: AccountDraft::new(
                "Broker",
                AccountType::Investment,
                eur(),
                Money::new(0, eur()),
                date(1),
            ),
        },
    );
    book = book.apply(&op).unwrap();
    book
}

/// (kusy, cena za kus, provízia v minor units) — jeden nákup.
fn arb_buy() -> impl Strategy<Value = (Decimal, Decimal, i64)> {
    (1i64..100_000i64, (1i64..1_000_000i64, 0u32..=4u32), 0i64..20_000i64)
        .prop_map(|(um, (pm, ps), comm)| (Decimal::new(um, USCALE), Decimal::new(pm, ps), comm))
}

fn buy_op(op_id: u64, trade: u64, day: u8, units: Decimal, price: Decimal, comm: i64) -> InvestmentOp {
    InvestmentOp::new(
        OpEnvelope::new(op_id, date(day), BOOK),
        InvestmentOpKind::Buy {
            trade: TradeId(trade),
            lot: LotId(trade),
            stock: StockId(1),
            date: date(day),
            units,
            unit_price: price,
            commission: Money::new(comm, eur()),
        },
    )
}

fn sell_op(op_id: u64, trade: u64, day: u8, units: Decimal) -> InvestmentOp {
    InvestmentOp::new(
        OpEnvelope::new(op_id, date(day), BOOK),
        InvestmentOpKind::Sell {
            trade: TradeId(trade),
            stock: StockId(1),
            date: date(day),
            units,
            unit_price: Decimal::new(1_00, 2),
            commission: Money::new(0, eur()),
        },
    )
}

fn create_stock_op() -> InvestmentOp {
    InvestmentOp::new(
        OpEnvelope::new(1, date(1), BOOK),
        InvestmentOpKind::CreateStock {
            stock: StockId(1),
            account: AccountId(1),
            name: "Test".into(),
            symbol: None,
            notes: None,
        },
    )
}

proptest! {
    /// Vlastnosť 1 + 2: živá projekcia po krokoch a rebuild naraz dávajú
    /// ten istý kanonický text — a to isté platí pre druhý nezávislý prechod.
    #[test]
    fn rebuild_logu_sedi_nad_lubovolnou_postupnostou(
        buys in prop::collection::vec(arb_buy(), 1..6),
        fracs in prop::collection::vec(2i64..=5i64, 0..4),
    ) {
        let acc = accounts();
        let mut ops = vec![create_stock_op()];
        let mut op_id = 2u64;
        let mut trade = 1u64;
        let mut remaining_mant = 0i64;

        for (i, (units, price, comm)) in buys.iter().enumerate() {
            ops.push(buy_op(op_id, trade, 2 + i as u8, *units, *price, *comm));
            remaining_mant += units.mantissa() as i64;
            op_id += 1;
            trade += 1;
        }
        for (i, frac) in fracs.iter().enumerate() {
            let part_mant = remaining_mant / frac;
            if part_mant == 0 {
                continue;
            }
            remaining_mant -= part_mant;
            ops.push(sell_op(op_id, trade, 10 + i as u8, Decimal::new(part_mant, USCALE)));
            op_id += 1;
            trade += 1;
        }

        let mut live = InvestmentBook::new(BOOK);
        for op in &ops {
            live = live.apply(op, &acc).unwrap();
        }
        let rebuilt = InvestmentBook::new(BOOK).apply_all(&ops, &acc).unwrap();
        prop_assert_eq!(live.canonical_text(), rebuilt.canonical_text());

        let again = InvestmentBook::new(BOOK).apply_all(&ops, &acc).unwrap();
        prop_assert_eq!(live.canonical_text(), again.canonical_text());
    }

    /// Vlastnosť 3: po úplnej likvidácii je poloha prázdna, nenese náklad
    /// a súčet odobraných nákladov sa rovná súčtu čistých nákupov.
    #[test]
    fn naklad_sa_pri_uplnej_likvidacii_vyberie_presne(
        buys in prop::collection::vec(arb_buy(), 1..5),
    ) {
        let acc = accounts();
        let mut ops = vec![create_stock_op()];
        let mut op_id = 2u64;
        let mut trade = 1u64;
        let mut remaining_mant = 0i64;

        for (i, (units, price, comm)) in buys.iter().enumerate() {
            ops.push(buy_op(op_id, trade, 2 + i as u8, *units, *price, *comm));
            remaining_mant += units.mantissa() as i64;
            op_id += 1;
            trade += 1;
        }
        for (i, frac) in [2i64, 3].iter().enumerate() {
            let part_mant = remaining_mant / frac;
            if part_mant == 0 {
                continue;
            }
            remaining_mant -= part_mant;
            ops.push(sell_op(op_id, trade, 12 + i as u8, Decimal::new(part_mant, USCALE)));
            op_id += 1;
            trade += 1;
        }
        // zvyšok predaj celý — mantisa je presná, takže množstvo sedí s tým,
        // čo doména skutočne drží
        let partial = InvestmentBook::new(BOOK).apply_all(&ops, &acc).unwrap();
        let held = partial.units_held(StockId(1));
        if !held.is_zero() {
            ops.push(sell_op(op_id, trade, 20, held));
        }
        let final_book = InvestmentBook::new(BOOK).apply_all(&ops, &acc).unwrap();

        let cost_bought: i64 = final_book.lots().iter().map(|l| l.net.amount_minor).sum();
        let cost_removed: i64 = final_book
            .realized()
            .iter()
            .map(|r| r.cost_removed.amount_minor)
            .sum();
        prop_assert_eq!(final_book.units_held(StockId(1)), Decimal::ZERO);
        prop_assert_eq!(
            final_book
                .position(StockId(1))
                .map(|p| p.cost_total.amount_minor)
                .unwrap_or(0),
            0,
            "poloha bez kusov nesmie niesť náklad"
        );
        // Rovnosť je **presná**, nie s toleranciou. Dôkaz (FIFO, #4840):
        // každý predaj odčíta od `cost_total` presne toľko, koľko pripočíta
        // do `cost_removed`, a posledný predaj drží všetky zvyšné vrstvy
        // **celé** — pri celej vrstve sa odoberá jej zvyšok bez zaokrúhlenia.
        // Čiastočné podiely síce zaokrúhľujú, ale nikdy nenechajú vrstvu
        // so zvyškom, ktorý by sa stratil: ten prevezme ďalšia spotreba tej
        // istej vrstvy. Súčet teda nemôže ujść. (Pôvodná verzia mala
        // toleranciu ±1 · počet predajov; probe s toleranciou 0 nenašiel
        // za 256 generovaných logov counterpriklad, tak je tvrdenie
        // silnejšie — a pod FIFO drží rovnaký dôkaz.)
        prop_assert_eq!(
            cost_removed, cost_bought,
            "naklad {} vs vybrate {}",
            cost_bought, cost_removed
        );
    }

    /// Vlastnosť 4: cena prejde TEXT round-trip bez straty a text nemá
    /// exponent ani desatinnú čiarku (D-35: TEXT, nikdy REAL).
    #[test]
    fn cena_text_round_trip(mant in 0i64..1_000_000_000i64, scale in 0u32..=8u32) {
        let price = Decimal::new(mant, scale);
        let rec = PriceRecord::new(StockId(1), date(5), price, PriceSource::Manual).unwrap();
        let text = rec.to_text();
        let back = price_from_text(&text).unwrap();
        prop_assert_eq!(back, price.normalize());
        prop_assert!(!text.contains('e') && !text.contains('E') && !text.contains(','));
    }

    /// Výber „najnovšia cena k dátumu“ je monotónny: skorší dátum
    /// nevráti neskoršiu cenu.
    #[test]
    fn cena_k_skorsiemu_datumu_nie_neskoršia(d1 in 1u8..=14u8, d2 in 15u8..=28u8) {
        let prices = vec![
            PriceRecord::new(StockId(1), date(d1), Decimal::new(10, 0), PriceSource::Manual).unwrap(),
            PriceRecord::new(StockId(1), date(d2), Decimal::new(20, 0), PriceSource::Manual).unwrap(),
        ];
        let early = latest_price_on_or_before(&prices, StockId(1), date(d1)).unwrap();
        let late = latest_price_on_or_before(&prices, StockId(1), date(d2)).unwrap();
        prop_assert_eq!(early.date, date(d1));
        prop_assert_eq!(late.date, date(d2));
    }
}
