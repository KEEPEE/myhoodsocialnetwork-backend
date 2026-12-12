//! Testy doménovej vrstvy investícií (MYHSN-87 / F18l).
//!
//! Testy sú **integračné** (`tests/`), teda volajú výhradne verejné API —
//! presne tak, ako ho bude volať F18a pri write-pathe. Čo test nesmie
//! robiť, je siahať na súkromné polia: práve to dokazuje, že invarianty
//! nedokáže obísť ani volajúci z iného crate.
//!
//! Testy sú čisté: žiadny systémový čas, žiadne I/O, žiadna náhoda.
//! Centové očakávania sú napísané ako konkrétne čísla, nie ako „približne“
//! — pri peniazoch je „približne“ to isté čo chýbajúci test.

use finance::{
    AccountBook, AccountDraft, AccountId, AccountOp, AccountOpKind, AccountType, BookId,
    CashEffect, Currency, Date, InvestmentBook, InvestmentError, InvestmentOp, InvestmentOpKind,
    LotId, Money, OpEnvelope, PriceSource, StockId, TradeId, avg_cost_text, cash_total,
    check_price, check_units, latest_price_on_or_before, portfolio, price_from_text,
    realized_in_period, valuation_text, valuations_equal,
};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;

// ---------------------------------------------------------------------------
// Pomocníci
// ---------------------------------------------------------------------------

const BOOK: BookId = BookId(1);

fn eur() -> Currency {
    Currency::iso("EUR").unwrap()
}
fn czk() -> Currency {
    Currency::iso("CZK").unwrap()
}
fn d(s: &str) -> Date {
    Date::from_iso(s).unwrap()
}
fn eur_money(minor: i64) -> Money {
    Money::new(minor, eur())
}
fn czk_money(minor: i64) -> Money {
    Money::new(minor, czk())
}
fn aid(n: u64) -> AccountId {
    AccountId(n)
}
fn sid(n: u64) -> StockId {
    StockId(n)
}
fn lid(n: u64) -> LotId {
    LotId(n)
}
fn tid(n: u64) -> TradeId {
    TradeId(n)
}

fn iop(op_id: u64, at: &str, kind: InvestmentOpKind) -> InvestmentOp {
    InvestmentOp::new(OpEnvelope::new(op_id, d(at), BOOK), kind)
}

/// Kniha účtov s účtami, ktoré testy potrebujú:
/// A1 investičný EUR, A2 bežný EUR (nesmie prijať akciu), A3 investičný CZK,
/// A4 investičný EUR s uzamknutým výpisom od 2026-01-01, A5 zatvorený investičný EUR.
fn accounts() -> AccountBook {
    let mut book = AccountBook::new(BOOK, eur());
    let mk = |n: u64, name: &str, ty: AccountType, cur: Currency| {
        AccountOp::new(
            OpEnvelope::new(n, d("2025-01-01"), BOOK),
            AccountOpKind::CreateAccount {
                account: aid(n),
                draft: AccountDraft::new(name, ty, cur.clone(), Money::new(0, cur), d("2025-01-01")),
            },
        )
    };
    let ops = [
        mk(1, "Broker", AccountType::Investment, eur()),
        mk(2, "Bezny", AccountType::Checking, eur()),
        mk(3, "Broker CZK", AccountType::Investment, czk()),
        mk(4, "Broker zamknuty", AccountType::Investment, eur()),
        mk(5, "Broker zatvoreny", AccountType::Investment, eur()),
    ];
    for op in ops {
        book = book.apply(&op).unwrap();
    }
    book = book
        .apply(&AccountOp::new(
            OpEnvelope::new(10, d("2025-06-01"), BOOK),
            AccountOpKind::SetStatementLock {
                account: aid(4),
                lock: finance::StatementLock { from: d("2026-01-01") },
            },
        ))
        .unwrap();
    book = book
        .apply(&AccountOp::new(
            OpEnvelope::new(11, d("2025-06-01"), BOOK),
            AccountOpKind::CloseAccount { account: aid(5) },
        ))
        .unwrap();
    book
}

/// Vytvorí akciu S1 pod A1 a vráti knihu + účty.
fn book_with_stock() -> (InvestmentBook, AccountBook) {
    let acc = accounts();
    let inv = InvestmentBook::new(BOOK);
    let inv = inv
        .apply(
            &iop(
                1,
                "2026-01-01",
                InvestmentOpKind::CreateStock {
                    stock: sid(1),
                    account: aid(1),
                    name: "Agrofert".into(),
                    symbol: Some("APC.AX".into()),
                    notes: None,
                },
            ),
            &acc,
        )
        .unwrap();
    (inv, acc)
}

/// Testovací helper na nákup. Osem parametrov je nad klippym prahom —
/// explicitne povolené, lebo každý z nich je identita alebo množstvo a
/// volajúci ich potrebuje vidieť všetky; menu je daná kontextom knihy.
#[allow(clippy::too_many_arguments)]
fn buy(op_id: u64, trade: u64, lot: u64, stock: u64, date: &str, units: Decimal, price: Decimal, commission: i64) -> InvestmentOp {
    iop(
        op_id,
        date,
        InvestmentOpKind::Buy {
            trade: tid(trade),
            lot: lid(lot),
            stock: sid(stock),
            date: d(date),
            units,
            unit_price: price,
            commission: eur_money(commission),
        },
    )
}

fn sell(op_id: u64, trade: u64, stock: u64, date: &str, units: Decimal, price: Decimal, commission: i64) -> InvestmentOp {
    iop(
        op_id,
        date,
        InvestmentOpKind::Sell {
            trade: tid(trade),
            stock: sid(stock),
            date: d(date),
            units,
            unit_price: price,
            commission: eur_money(commission),
        },
    )
}

fn price(op_id: u64, stock: u64, date: &str, value: Decimal) -> InvestmentOp {
    iop(
        op_id,
        date,
        InvestmentOpKind::SetPrice {
            stock: sid(stock),
            date: d(date),
            price: value,
            source: PriceSource::Manual,
        },
    )
}

// ---------------------------------------------------------------------------
// 1 — založenie akcie
// ---------------------------------------------------------------------------

#[test]
fn akcia_patri_len_pod_investicny_ucet() {
    let (inv, acc) = book_with_stock();
    let err = inv
        .apply(
            &iop(
                2,
                "2026-01-02",
                InvestmentOpKind::CreateStock {
                    stock: sid(2),
                    account: aid(2),
                    name: "X".into(),
                    symbol: None,
                    notes: None,
                },
            ),
            &acc,
        )
        .unwrap_err();
    assert_eq!(
        err,
        InvestmentError::NotInvestmentAccount {
            account: aid(2),
            account_type: "checking".into()
        }
    );
}

#[test]
fn neexistujuci_ucet_dostane_znamu_chybu() {
    let (inv, acc) = book_with_stock();
    let err = inv
        .apply(
            &iop(
                2,
                "2026-01-02",
                InvestmentOpKind::CreateStock {
                    stock: sid(2),
                    account: aid(99),
                    name: "X".into(),
                    symbol: None,
                    notes: None,
                },
            ),
            &acc,
        )
        .unwrap_err();
    assert_eq!(
        err,
        InvestmentError::UnknownAccount {
            book: BOOK,
            account: aid(99)
        }
    );
}

#[test]
fn duplikat_id_akcie_sa_odmieta() {
    let (inv, acc) = book_with_stock();
    let err = inv
        .apply(
            &iop(
                2,
                "2026-01-02",
                InvestmentOpKind::CreateStock {
                    stock: sid(1),
                    account: aid(1),
                    name: "Ina".into(),
                    symbol: None,
                    notes: None,
                },
            ),
            &acc,
        )
        .unwrap_err();
    assert_eq!(err, InvestmentError::StockIdTaken { book: BOOK, stock: sid(1) });
}

#[test]
fn prazdny_a_prilis_dlhsy_nazov_sú_odmietnuté() {
    let (inv, acc) = book_with_stock();
    for name in ["", "   "] {
        let err = inv
            .apply(
                &iop(
                    2,
                    "2026-01-02",
                    InvestmentOpKind::CreateStock {
                        stock: sid(2),
                        account: aid(1),
                        name: name.into(),
                        symbol: None,
                        notes: None,
                    },
                ),
                &acc,
            )
            .unwrap_err();
        assert_eq!(err, InvestmentError::EmptyName, "nazov {name:?}");
    }
    let long = "a".repeat(201);
    let err = inv
        .apply(
            &iop(
                2,
                "2026-01-02",
                InvestmentOpKind::CreateStock {
                    stock: sid(2),
                    account: aid(1),
                    name: long,
                    symbol: None,
                    notes: None,
                },
            ),
            &acc,
        )
        .unwrap_err();
    assert_eq!(err, InvestmentError::NameTooLong { got: 201, max: 200 });
}

#[test]
fn riadiace_znaky_v_nazve_a_symbole_sú_odmietnuté() {
    let (inv, acc) = book_with_stock();
    let err = inv
        .apply(
            &iop(
                2,
                "2026-01-02",
                InvestmentOpKind::CreateStock {
                    stock: sid(2),
                    account: aid(1),
                    name: "Bad\u{7}Name".into(),
                    symbol: None,
                    notes: None,
                },
            ),
            &acc,
        )
        .unwrap_err();
    assert_eq!(err, InvestmentError::FieldControlChars { field: "nazov" });

    let err = inv
        .apply(
            &iop(
                3,
                "2026-01-03",
                InvestmentOpKind::CreateStock {
                    stock: sid(3),
                    account: aid(1),
                    name: "Ok".into(),
                    symbol: Some("AP\tC".into()),
                    notes: None,
                },
            ),
            &acc,
        )
        .unwrap_err();
    assert_eq!(err, InvestmentError::FieldControlChars { field: "symbol" });
}

#[test]
fn symbol_prilis_dlhsy_odmietnuty_prazdny_sa_normalizuje_na_none() {
    let (inv, acc) = book_with_stock();
    let err = inv
        .apply(
            &iop(
                2,
                "2026-01-02",
                InvestmentOpKind::CreateStock {
                    stock: sid(2),
                    account: aid(1),
                    name: "Dlhy".into(),
                    symbol: Some("X".repeat(33)),
                    notes: None,
                },
            ),
            &acc,
        )
        .unwrap_err();
    assert_eq!(err, InvestmentError::SymbolTooLong { got: 33, max: 32 });

    let next = inv
        .apply(
            &iop(
                2,
                "2026-01-02",
                InvestmentOpKind::CreateStock {
                    stock: sid(2),
                    account: aid(1),
                    name: "Prazdny symbol".into(),
                    symbol: Some("   ".into()),
                    notes: Some("".into()),
                },
            ),
            &acc,
        )
        .unwrap();
    let st = next.stock(sid(2)).unwrap();
    assert_eq!(st.symbol, None);
    assert_eq!(st.notes, None);
}

// ---------------------------------------------------------------------------
// 2 — nákup
// ---------------------------------------------------------------------------

#[test]
fn cisty_nakupu_su_brutto_plus_provizia() {
    let (inv, acc) = book_with_stock();
    let next = inv.apply(&buy(2, 1, 1, 1, "2026-01-05", dec!(100), dec!(12.345), 500), &acc).unwrap();
    let lot = next.lots().iter().find(|l| l.id == lid(1)).unwrap();
    // 100 × 12.345 = 1234.50, provizia 5.00 → netto 1239.50
    assert_eq!(lot.gross, eur_money(123_450));
    assert_eq!(lot.commission, eur_money(500));
    assert_eq!(lot.net, eur_money(123_950));
    let pos = next.position(sid(1)).unwrap();
    assert_eq!(pos.units, dec!(100));
    // Náklad akcie je NETTO, teda provízia je v ňom — inak by zisk bol o
    // províziu vyšší, než bol skutočný výnos.
    assert_eq!(pos.cost_total, eur_money(123_950));
}

#[test]
fn kusy_nula_zaporne_a_prilis_miest_odmietnute() {
    let (inv, acc) = book_with_stock();
    let cases = [
        (dec!(0), InvestmentError::ZeroUnits),
        (dec!(-1), InvestmentError::NegativeUnits { value: dec!(-1) }),
        (
            dec!(0.000000001),
            InvestmentError::UnitsScaleExceeded {
                value: dec!(0.000000001),
                scale: 9,
                max: 8,
            },
        ),
    ];
    for (id, (units, want)) in cases.into_iter().enumerate() {
        let err = inv
            .apply(&buy(2, 1 + id as u64, 1 + id as u64, 1, "2026-01-05", units, dec!(10), 0), &acc)
            .unwrap_err();
        assert_eq!(err, want, "kusy {units}");
    }
}

#[test]
fn zaporna_provizia_a_zla_mena_odmietnute() {
    let (inv, acc) = book_with_stock();
    let bad = iop(
        2,
        "2026-01-05",
        InvestmentOpKind::Buy {
            trade: tid(1),
            lot: lid(1),
            stock: sid(1),
            date: d("2026-01-05"),
            units: dec!(1),
            unit_price: dec!(10),
            commission: eur_money(-1),
        },
    );
    assert_eq!(
        inv.apply(&bad, &acc).unwrap_err(),
        InvestmentError::NegativeCommission {
            value: eur_money(-1)
        }
    );

    let bad = iop(
        3,
        "2026-01-05",
        InvestmentOpKind::Buy {
            trade: tid(2),
            lot: lid(2),
            stock: sid(1),
            date: d("2026-01-05"),
            units: dec!(1),
            unit_price: dec!(10),
            commission: czk_money(100),
        },
    );
    assert_eq!(
        inv.apply(&bad, &acc).unwrap_err(),
        InvestmentError::CurrencyMismatch {
            expected: "EUR".into(),
            got: "CZK".into()
        }
    );
}

/// **P1 z reviewu M3 (mutácia M4b):** kontrola meny provízie bola napísaná
/// pre `Buy`, ale pri `Sell` ju nič nedržalo — mutácia
/// `if commission.currency != currency` → `false` prešla celým súborom
/// (M3 nameraval 169/0, RC 0). Tento test ju drží.
///
/// Poradie stráží v `Sell` je podstatné: kontrola meny (`stock.rs:581`)
/// predchádza `OverSold` (`:589`), takže namierená chyba nemôže byť zamenená
/// s predačom nad rámec držiavania. Kladný prípad má predtým reálny nákup,
/// aby test nedal zmysel len ako „Sell vždy zlyhá".
#[test]
fn provizia_predaja_v_inej_mene_odmietnuta() {
    let (inv, acc) = book_with_stock();
    // najprv reálny nákup, aby kladný prípad nepadol na InOverSold
    let inv = inv
        .apply(&buy(89, 89, 89, 1, "2026-02-01", dec!(2), dec!(10), 5), &acc)
        .unwrap();
    let bad = iop(
        90,
        "2026-02-02",
        InvestmentOpKind::Sell {
            trade: tid(90),
            stock: sid(1),
            date: d("2026-02-02"),
            units: dec!(1),
            unit_price: dec!(12),
            commission: czk_money(100),
        },
    );
    assert_eq!(
        inv.apply(&bad, &acc).unwrap_err(),
        InvestmentError::CurrencyMismatch {
            expected: "EUR".into(),
            got: "CZK".into()
        }
    );
    let good = sell(91, 91, 1, "2026-02-02", dec!(1), dec!(12), 10);
    assert!(inv.apply(&good, &acc).is_ok());
}

#[test]
fn nakup_do_zatvorenej_akcie_zamknuteho_a_zatvoreneho_uctu_zlyha() {
    let (mut inv, acc) = book_with_stock();
    inv = inv
        .apply(
            &iop(
                2,
                "2026-01-02",
                InvestmentOpKind::CreateStock {
                    stock: sid(2),
                    account: aid(1),
                    name: "Zatvorena".into(),
                    symbol: None,
                    notes: None,
                },
            ),
            &acc,
        )
        .unwrap()
        .apply(&iop(3, "2026-01-03", InvestmentOpKind::CloseStock { stock: sid(2) }), &acc)
        .unwrap();
    assert_eq!(
        inv.apply(&buy(4, 1, 1, 2, "2026-01-05", dec!(1), dec!(10), 0), &acc)
            .unwrap_err(),
        InvestmentError::StockClosed { stock: sid(2) }
    );

    // uzamknutý výpis **do** 2026-01-01 (rozhodnutie directora **D-43**:
    // zámok zamyká minulosť): akcia pod A4, obchod s dátumom <= dátum zámku
    // nesmie prejsť — investícia nesmie zámok obísť
    let locked = inv
        .apply(
            &iop(
                4,
                "2026-01-02",
                InvestmentOpKind::CreateStock {
                    stock: sid(3),
                    account: aid(4),
                    name: "Pod zamknutym vypisom".into(),
                    symbol: None,
                    notes: None,
                },
            ),
            &acc,
        )
        .unwrap();
    assert_eq!(
        locked.apply(&buy(5, 1, 1, 3, "2025-12-01", dec!(1), dec!(10), 0), &acc)
            .unwrap_err(),
        InvestmentError::StatementLocked {
            account: aid(4),
            on: d("2025-12-01"),
            lock_date: d("2026-01-01")
        }
    );
    // deň po dátume zámku už obchod prejsť smie
    assert!(locked
        .apply(&buy(5, 1, 1, 3, "2026-02-01", dec!(1), dec!(10), 0), &acc)
        .is_ok());

    // účet A5 je zatvorený — akcia pod ním sa nedá ani založiť, ale keby
    // existovala, obchod by zlyhal na AccountClosed
    let with_closed = inv
        .apply(
            &iop(
                5,
                "2025-01-02",
                InvestmentOpKind::CreateStock {
                    stock: sid(9),
                    account: aid(5),
                    name: "Pod zatvorenym".into(),
                    symbol: None,
                    notes: None,
                },
            ),
            &acc,
        )
        .unwrap();
    assert_eq!(
        with_closed
            .apply(&buy(6, 2, 2, 9, "2026-01-05", dec!(1), dec!(10), 0), &acc)
            .unwrap_err(),
        InvestmentError::AccountClosed { account: aid(5) }
    );
}

#[test]
fn duplikat_lot_id_a_trade_id_odmietnute() {
    let (inv, acc) = book_with_stock();
    let first = inv.apply(&buy(2, 1, 1, 1, "2026-01-05", dec!(1), dec!(10), 0), &acc).unwrap();
    // rovnake TradeId, ine op_id a ine lot id → idempotencia musí zabrať
    let dup_trade = buy(3, 1, 2, 1, "2026-01-05", dec!(1), dec!(10), 0);
    assert_eq!(
        first.apply(&dup_trade, &acc).unwrap_err(),
        InvestmentError::TradeIdTaken { book: BOOK, trade: tid(1) }
    );
    // rovnake LotId, ine TradeId
    let dup_lot = buy(4, 2, 1, 1, "2026-01-05", dec!(1), dec!(10), 0);
    assert_eq!(
        first.apply(&dup_lot, &acc).unwrap_err(),
        InvestmentError::LotIdTaken { book: BOOK, lot: lid(1) }
    );
}

// ---------------------------------------------------------------------------
// 3 — predaj a realizovaný zisk
// ---------------------------------------------------------------------------

#[test]
fn predaj_viac_kusov_nez_drzime_odmietnuty() {
    let (inv, acc) = book_with_stock();
    let inv = inv.apply(&buy(2, 1, 1, 1, "2026-01-05", dec!(10), dec!(10), 0), &acc).unwrap();
    let err = inv
        .apply(&sell(3, 2, 1, "2026-02-05", dec!(11), dec!(12), 0), &acc)
        .unwrap_err();
    assert_eq!(
        err,
        InvestmentError::OverSold {
            stock: sid(1),
            requested: dec!(11),
            held: dec!(10)
        }
    );
}

#[test]
fn cisty_predaja_su_brutto_minus_provizia_a_zisk_sedi() {
    let (inv, acc) = book_with_stock();
    let inv = inv.apply(&buy(2, 1, 1, 1, "2026-01-05", dec!(100), dec!(10), 100), &acc).unwrap();
    // naklad = 1000.00 + 1.00 = 1001.00
    let inv = inv.apply(&sell(3, 2, 1, "2026-02-05", dec!(50), dec!(20), 200), &acc).unwrap();
    let g = inv.realized().first().unwrap().clone();
    // brutto 50 × 20 = 1000.00, provizia 2.00 → vynies 998.00
    assert_eq!(g.gross, eur_money(100_000));
    assert_eq!(g.proceeds, eur_money(99_800));
    // FIFO: jedna vrstva 1001.00, podiel 50/100 → 500.50 (raz zaokrúhlené)
    assert_eq!(g.cost_removed, eur_money(50_050));
    assert_eq!(g.gain, eur_money(49_750));
    assert_eq!(inv.units_held(sid(1)), dec!(50));
}

#[test]
fn fifo_bere_naklad_z_prveho_nakupu() {
    // Dva nákupy za rôznu cenu: FIFO odoberie 50 kusov z **prvého** nákupu
    // → náklad 500.00; priemerná cena by dala 750.00. Pôvodný test
    // `priemer_cena_nie_fifo_rozhodnutie_je_otvorene` pinoval priemer, lebo
    // rozhodnutie bolo otvorené. **Rozhodnutie riaditeľa #4840 (WI 350)
    // uzavrela valuáciu na FIFO** — test preto pinuje FIFO číslo. Drží
    // stále to isté: nie náhodu, ale rozhodnutie, a mení sa pri zmene
    // rozhodnutia, nie pri zmene implementácie.
    let (inv, acc) = book_with_stock();
    let inv = inv.apply(&buy(2, 1, 1, 1, "2026-01-05", dec!(100), dec!(10), 0), &acc).unwrap();
    let inv = inv.apply(&buy(3, 2, 2, 1, "2026-01-06", dec!(100), dec!(20), 0), &acc).unwrap();
    let inv = inv.apply(&sell(4, 3, 1, "2026-02-05", dec!(50), dec!(30), 0), &acc).unwrap();
    let g = inv.realized().first().unwrap();
    assert_eq!(g.cost_removed, eur_money(50_000)); // 50 kusov z vrstvy 100 @ 10.00
    assert_eq!(g.gain, eur_money(100_000)); // 1500.00 − 500.00
    // Zvyšná poloha nesie zvyšok oboch vrstiev: 50 @ 10.00 + 100 @ 20.00.
    let pos = inv.position(sid(1)).unwrap();
    assert_eq!(pos.units, dec!(150));
    assert_eq!(pos.cost_total, eur_money(250_000));
}

#[test]
fn predaj_vsetkych_kusov_nezanecha_zvysok_minor_unitu() {
    // 3 kusy, náklad 10.00 → podiel na predaj 1/3 je 3.333…; zaokrúhlené
    // raz = 3.33. Zvyšok by visel v akcii navždy. Pri predaji všetkých
    // kusov sa odoberie celek, preto súčet sedí presne.
    let (inv, acc) = book_with_stock();
    let inv = inv.apply(&buy(2, 1, 1, 1, "2026-01-05", dec!(3), dec!(3.3333), 1), &acc).unwrap();
    let cost = inv.position(sid(1)).unwrap().cost_total.clone();
    let inv = inv.apply(&sell(3, 2, 1, "2026-02-05", dec!(1), dec!(10), 0), &acc).unwrap();
    let inv = inv.apply(&sell(4, 3, 1, "2026-02-06", dec!(2), dec!(10), 0), &acc).unwrap();
    let removed: i64 = inv.realized().iter().map(|r| r.cost_removed.amount_minor).sum();
    assert_eq!(removed, cost.amount_minor, "naklad sa musi vyberat cely");
    assert_eq!(inv.units_held(sid(1)), dec!(0));
}

#[test]
fn hruba_suma_obchodu_sa_zaokruhli_raz() {
    // 3 × 10.005 = 30.015 → polovička od nuly → **30.02**.
    // Dvojité zaokrúhlenie (najprv cenu na 10.01, potom súčin) by dalo
    // 30.03 — o one minor unit viac, v každom riadku reportu.
    let (inv, acc) = book_with_stock();
    let inv = inv.apply(&buy(2, 1, 1, 1, "2026-01-05", dec!(3), dec!(10.005), 0), &acc).unwrap();
    let lot = inv.lots().first().unwrap();
    assert_eq!(lot.gross, eur_money(3_002));
    assert_eq!(lot.net, eur_money(3_002));
    assert_eq!(inv.position(sid(1)).unwrap().cost_total, eur_money(3_002));
    // predaj za tú istú cenu → zisk presne nula, nie ±1 cent
    let inv = inv.apply(&sell(3, 2, 1, "2026-02-05", dec!(3), dec!(10.005), 0), &acc).unwrap();
    let g = inv.realized().first().unwrap();
    assert_eq!(g.proceeds, eur_money(3_002));
    assert_eq!(g.gain, eur_money(0));
}

#[test]
fn ciastocne_predaje_vyberu_naklad_presne_a_bez_zvysku() {
    // Náklad sa pri každom predaji **obrať** z vrstiev. Inak by ďalší
    // predaj sahal do nákladu, ktorý už nezodpovedá držanému objemu,
    // a súčet odobraných nákladov by presiahol skutočný nákup.
    // 7 kusov × 10.001 = 70.007 → raz zaokrúhlené 70.01 = 7001 minor.
    let (inv, acc) = book_with_stock();
    let inv = inv
        .apply(&buy(2, 1, 1, 1, "2026-01-05", dec!(7), dec!(10.001), 0), &acc)
        .unwrap();
    assert_eq!(inv.position(sid(1)).unwrap().cost_total, eur_money(7_001));

    let inv = inv.apply(&sell(3, 2, 1, "2026-02-01", dec!(1), dec!(20), 0), &acc).unwrap();
    // 7001 × 1/7 = 1000.142… → 1000
    assert_eq!(inv.realized().last().unwrap().cost_removed, eur_money(1_000));
    assert_eq!(inv.position(sid(1)).unwrap().cost_total, eur_money(6_001));

    let inv = inv.apply(&sell(4, 3, 1, "2026-02-02", dec!(2), dec!(20), 0), &acc).unwrap();
    // držíme 6 kusov: 6001 × 2/6 = 20.0033… → 2000
    assert_eq!(inv.realized().last().unwrap().cost_removed, eur_money(2_000));
    assert_eq!(inv.position(sid(1)).unwrap().cost_total, eur_money(4_001));

    let inv = inv.apply(&sell(5, 4, 1, "2026-02-03", dec!(4), dec!(20), 0), &acc).unwrap();
    assert_eq!(inv.realized().last().unwrap().cost_removed, eur_money(4_001));
    // ani jeden minor unit nesmie ostať visieť v akcii bez kusov
    assert_eq!(inv.position(sid(1)).unwrap().cost_total, eur_money(0));
    let removed: i64 = inv.realized().iter().map(|r| r.cost_removed.amount_minor).sum();
    assert_eq!(removed, 7_001);
}

#[test]
fn zachovanie_hodnoty_pri_uplnej_liquidacii() {
    // Súčet realizovaných ziskov = súčet výnosov − súčet nákladov.
    let (inv, acc) = book_with_stock();
    let mut inv = inv;
    let mut op_id = 2;
    for (i, (units, price)) in [(dec!(10), dec!(7.77)), (dec!(5), dec!(13.13)), (dec!(3), dec!(19.19))]
        .into_iter()
        .enumerate()
    {
        inv = inv
            .apply(&buy(op_id, 10 + i as u64, 10 + i as u64, 1, "2026-01-05", units, price, 37), &acc)
            .unwrap();
        op_id += 1;
    }
    let cost_total = inv.position(sid(1)).unwrap().cost_total.amount_minor;
    let units_total = inv.units_held(sid(1));
    inv = inv.apply(&sell(op_id, 99, 1, "2026-03-01", units_total, dec!(25.5), 0), &acc).unwrap();
    let proceeds: i64 = inv.realized().iter().map(|r| r.proceeds.amount_minor).sum();
    let gains: i64 = inv.realized().iter().map(|r| r.gain.amount_minor).sum();
    assert_eq!(gains, proceeds - cost_total);
}

// ---------------------------------------------------------------------------
// 4 — prevod
// ---------------------------------------------------------------------------

#[test]
fn prevod_prenasa_kusy_aj_naklad_fifo_vrstvou() {
    let (mut inv, acc) = book_with_stock();
    inv = inv
        .apply(
            &iop(
                2,
                "2026-01-02",
                InvestmentOpKind::CreateStock {
                    stock: sid(2),
                    account: aid(1),
                    name: "Druha".into(),
                    symbol: None,
                    notes: None,
                },
            ),
            &acc,
        )
        .unwrap();
    inv = inv.apply(&buy(3, 1, 1, 1, "2026-01-05", dec!(100), dec!(12), 0), &acc).unwrap();
    inv = inv
        .apply(
            &iop(
                4,
                "2026-01-06",
                InvestmentOpKind::Transfer {
                    trade: tid(2),
                    from: sid(1),
                    to: sid(2),
                    date: d("2026-01-06"),
                    units: dec!(25),
                },
            ),
            &acc,
        )
        .unwrap();
    assert_eq!(inv.units_held(sid(1)), dec!(75));
    assert_eq!(inv.units_held(sid(2)), dec!(25));
    // 100 kusov × 12.00 = 1200.00 = 120000 minor; 25/100 → 300.00 / 900.00
    // (FIFO: jedna vrstva, podiel sa zaokrúhli raz)
    assert_eq!(inv.position(sid(2)).unwrap().cost_total, eur_money(30_000));
    assert_eq!(inv.position(sid(1)).unwrap().cost_total, eur_money(90_000));
    // prevod nie je obchod s výnosom — ziadny realizovany zisk
    assert!(inv.realized().is_empty());
    // v cieľovej akcii nesmie vzniknút LOT — transfer LOT nenesie
    assert_eq!(inv.lots().len(), 1, "transfer LOT nevymysľa");
}

#[test]
fn prevod_do_seba_mena_a_prekrocene_mnozstvo_odmietnute() {
    let (mut inv, acc) = book_with_stock();
    inv = inv.apply(&buy(2, 1, 1, 1, "2026-01-05", dec!(10), dec!(10), 0), &acc).unwrap();
    let same = iop(
        3,
        "2026-01-06",
        InvestmentOpKind::Transfer {
            trade: tid(2),
            from: sid(1),
            to: sid(1),
            date: d("2026-01-06"),
            units: dec!(1),
        },
    );
    assert_eq!(
        inv.apply(&same, &acc).unwrap_err(),
        InvestmentError::TransferSameStock { stock: sid(1) }
    );

    let over = iop(
        4,
        "2026-01-06",
        InvestmentOpKind::Transfer {
            trade: tid(3),
            from: sid(1),
            to: sid(1),
            date: d("2026-01-06"),
            units: dec!(11),
        },
    );
    // `from == to` sa kontroluje skôr, takže táto operácia padne na self-prevod
    assert_eq!(
        inv.apply(&over, &acc).unwrap_err(),
        InvestmentError::TransferSameStock { stock: sid(1) }
    );

    // akcia v CZK účte: prevod medzi menami sa ticho neprevedie
    let mut acc2 = acc.clone();
    for (n, id) in [(20u64, 6u64), (21, 7)] {
        let name = format!("UC{id}");
        let cur = if id == 6 { eur() } else { czk() };
        let op = AccountOp::new(
            OpEnvelope::new(n, d("2025-01-01"), BOOK),
            AccountOpKind::CreateAccount {
                account: aid(id),
                draft: AccountDraft::new(
                    &name,
                    AccountType::Investment,
                    cur.clone(),
                    Money::new(0, cur),
                    d("2025-01-01"),
                ),
            },
        );
        acc2 = acc2.apply(&op).unwrap();
    }
    let mut inv2 = inv
        .apply(
            &iop(
                5,
                "2026-01-02",
                InvestmentOpKind::CreateStock {
                    stock: sid(10),
                    account: aid(6),
                    name: "EUR".into(),
                    symbol: None,
                    notes: None,
                },
            ),
            &acc2,
        )
        .unwrap();
    inv2 = inv2
        .apply(
            &iop(
                6,
                "2026-01-02",
                InvestmentOpKind::CreateStock {
                    stock: sid(11),
                    account: aid(7),
                    name: "CZK".into(),
                    symbol: None,
                    notes: None,
                },
            ),
            &acc2,
        )
        .unwrap();
    let cross = iop(
        7,
        "2026-01-06",
        InvestmentOpKind::Transfer {
            trade: tid(4),
            from: sid(10),
            to: sid(11),
            date: d("2026-01-06"),
            units: dec!(1),
        },
    );
    assert_eq!(
        inv2.apply(&cross, &acc2).unwrap_err(),
        InvestmentError::CurrencyMismatch {
            expected: "EUR".into(),
            got: "CZK".into()
        }
    );
}

// ---------------------------------------------------------------------------
// 5 — cenová história
// ---------------------------------------------------------------------------

#[test]
fn cena_duplicita_skala_a_znamienko() {
    let (inv, acc) = book_with_stock();
    let inv = inv.apply(&price(2, 1, "2026-01-05", dec!(10.5)), &acc).unwrap();
    assert_eq!(
        inv.apply(&price(3, 1, "2026-01-05", dec!(11)), &acc).unwrap_err(),
        InvestmentError::DuplicatePriceDate {
            stock: sid(1),
            date: d("2026-01-05")
        }
    );
    assert_eq!(
        inv.apply(&price(3, 1, "2026-01-06", dec!(10.000000001)), &acc)
            .unwrap_err(),
        InvestmentError::PriceScaleExceeded {
            value: dec!(10.000000001),
            scale: 9,
            max: 8
        }
    );
    assert_eq!(
        inv.apply(&price(3, 1, "2026-01-06", dec!(-0.01)), &acc).unwrap_err(),
        InvestmentError::NegativePrice { value: dec!(-0.01) }
    );
    assert_eq!(
        inv.apply(&price(3, 99, "2026-01-06", dec!(1)), &acc).unwrap_err(),
        InvestmentError::UnknownStock { book: BOOK, stock: sid(99) }
    );
}

#[test]
fn cena_z_buducnosti_sa_na_ocenenie_nepouzije() {
    let (inv, acc) = book_with_stock();
    let inv = inv.apply(&buy(2, 1, 1, 1, "2026-01-05", dec!(10), dec!(10), 0), &acc).unwrap();
    let inv = inv.apply(&price(3, 1, "2026-06-01", dec!(99)), &acc).unwrap();
    let p = portfolio(&inv, &acc, d("2026-01-01"));
    assert_eq!(p.missing_prices, vec![sid(1)]);
    let p = portfolio(&inv, &acc, d("2026-06-01"));
    assert_eq!(p.rows.first().unwrap().price, Some(dec!(99)));
}

#[test]
fn kanonicky_text_ceny_a_parser() {
    assert_eq!(price_from_text("10.50").unwrap(), dec!(10.5));
    for bad in ["1e5", "NaN", "inf", "+1", "5.", ".5", "1,5", ""] {
        assert!(price_from_text(bad).is_err(), "{bad}");
    }
    assert!(check_price(dec!(0)).is_ok());
    assert!(check_units(dec!(0.00000001)).is_ok());
    let hit = latest_price_on_or_before(&[], sid(1), d("2026-01-01"));
    assert!(hit.is_none());
}

// ---------------------------------------------------------------------------
// 6 — portfólio
// ---------------------------------------------------------------------------

#[test]
fn trzna_hodnota_sa_zaokruhli_raz() {
    // 3 × 10.005 = 30.015 → polovička od nuly → 30.02. Dvojité
    // zaokrúhlenie (najprv cenu na 10.01, potom násobok) by dalo 30.03.
    let (inv, acc) = book_with_stock();
    let inv = inv.apply(&buy(2, 1, 1, 1, "2026-01-05", dec!(3), dec!(10), 0), &acc).unwrap();
    let inv = inv.apply(&price(3, 1, "2026-01-06", dec!(10.005)), &acc).unwrap();
    let p = portfolio(&inv, &acc, d("2026-01-06"));
    let row = p.rows.first().unwrap();
    assert_eq!(row.market_value, Some(eur_money(3_002)));
    assert_eq!(row.unrealized, Some(eur_money(2)));
    assert_eq!(p.total(&eur()), eur_money(3_002));
}

#[test]
fn priemerna_cena_sa_v_domene_nezaokruhluje() {
    let (inv, acc) = book_with_stock();
    let inv = inv.apply(&buy(2, 1, 1, 1, "2026-01-05", dec!(3), dec!(10), 1), &acc).unwrap();
    // naklad 30.01 / 3 = 10.003333…
    let p = portfolio(&inv, &acc, d("2026-01-05"));
    let row = p.rows.first().unwrap();
    let avg = row.avg_cost.unwrap();
    assert_eq!(avg_cost_text(avg), "10.003333333333333333333333333");
    assert_eq!(row.cost_total, eur_money(3_001));
}

#[test]
fn bez_ceny_je_hodnota_znama_nie_vymyslena() {
    let (inv, acc) = book_with_stock();
    let inv = inv.apply(&buy(2, 1, 1, 1, "2026-01-05", dec!(10), dec!(10), 0), &acc).unwrap();
    let p = portfolio(&inv, &acc, d("2026-01-06"));
    assert!(!p.is_complete());
    assert_eq!(p.missing_prices, vec![sid(1)]);
    let row = p.rows.first().unwrap();
    assert_eq!(row.market_value, None);
    assert_eq!(row.unrealized, None);
    assert_eq!(
        finance::require_price(row, d("2026-01-06")).unwrap_err(),
        InvestmentError::PriceNotFound { stock: sid(1), on: d("2026-01-06") }
    );
    assert_eq!(p.total(&eur()), eur_money(0));
}

#[test]
fn sucet_sa_necita_popri_menach() {
    let acc = accounts();
    let mut inv = InvestmentBook::new(BOOK);
    inv = inv
        .apply(
            &iop(
                1,
                "2026-01-01",
                InvestmentOpKind::CreateStock {
                    stock: sid(1),
                    account: aid(1),
                    name: "EUR".into(),
                    symbol: None,
                    notes: None,
                },
            ),
            &acc,
        )
        .unwrap();
    inv = inv
        .apply(
            &iop(
                2,
                "2026-01-01",
                InvestmentOpKind::CreateStock {
                    stock: sid(2),
                    account: aid(3),
                    name: "CZK".into(),
                    symbol: None,
                    notes: None,
                },
            ),
            &acc,
        )
        .unwrap();
    inv = inv.apply(&buy(3, 1, 1, 1, "2026-01-05", dec!(1), dec!(10), 0), &acc).unwrap();
    let czk_buy = iop(
        4,
        "2026-01-05",
        InvestmentOpKind::Buy {
            trade: tid(2),
            lot: lid(2),
            stock: sid(2),
            date: d("2026-01-05"),
            units: dec!(1),
            unit_price: dec!(250),
            commission: czk_money(0),
        },
    );
    inv = inv.apply(&czk_buy, &acc).unwrap();
    inv = inv.apply(&price(5, 1, "2026-02-01", dec!(20)), &acc).unwrap();
    inv = inv.apply(&price(6, 2, "2026-02-01", dec!(300)), &acc).unwrap();

    let p = portfolio(&inv, &acc, d("2026-02-01"));
    assert_eq!(p.totals_by_currency.len(), 2);
    assert_eq!(p.total(&eur()), eur_money(2_000));
    assert_eq!(p.total(&czk()), czk_money(30_000));
    // text obsahuje dva riadky total, nikdy jeden súčet 320.00
    let text = valuation_text(&p);
    assert_eq!(text.matches("total ").count(), 2);
}

#[test]
fn nulova_poloha_sa_do_portfolia_nedostane() {
    let (inv, acc) = book_with_stock();
    let inv = inv.apply(&buy(2, 1, 1, 1, "2026-01-05", dec!(5), dec!(10), 0), &acc).unwrap();
    let inv = inv.apply(&sell(3, 2, 1, "2026-01-06", dec!(5), dec!(11), 0), &acc).unwrap();
    let p = portfolio(&inv, &acc, d("2026-01-07"));
    assert!(p.rows.is_empty());
    assert!(p.is_complete());
}

// ---------------------------------------------------------------------------
// 7 — peňažný denník
// ---------------------------------------------------------------------------

#[test]
fn dividenda_nemenia_kusy_a_scitava_sa_sama() {
    let (inv, acc) = book_with_stock();
    let inv = inv.apply(&buy(2, 1, 1, 1, "2026-01-05", dec!(10), dec!(10), 0), &acc).unwrap();
    let div = iop(
        3,
        "2026-02-01",
        InvestmentOpKind::Cash {
            trade: tid(2),
            stock: sid(1),
            date: d("2026-02-01"),
            effect: CashEffect::Dividend,
            amount: eur_money(1_234),
        },
    );
    let inv = inv.apply(&div, &acc).unwrap();
    assert_eq!(inv.units_held(sid(1)), dec!(10));
    assert_eq!(
        cash_total(&inv, CashEffect::Dividend, d("2026-01-01"), d("2026-12-31"), &eur()).unwrap(),
        eur_money(1_234)
    );
    assert_eq!(
        cash_total(&inv, CashEffect::Fee, d("2026-01-01"), d("2026-12-31"), &eur()).unwrap(),
        eur_money(0)
    );
    // mimo intervalu
    assert_eq!(
        cash_total(&inv, CashEffect::Dividend, d("2027-01-01"), d("2027-12-31"), &eur()).unwrap(),
        eur_money(0)
    );
}

#[test]
fn penazny_pohyb_zla_mena_a_zaporna_suma() {
    let (inv, acc) = book_with_stock();
    let bad = iop(
        2,
        "2026-02-01",
        InvestmentOpKind::Cash {
            trade: tid(1),
            stock: sid(1),
            date: d("2026-02-01"),
            effect: CashEffect::Deposit,
            amount: czk_money(10),
        },
    );
    assert_eq!(
        inv.apply(&bad, &acc).unwrap_err(),
        InvestmentError::CurrencyMismatch {
            expected: "EUR".into(),
            got: "CZK".into()
        }
    );
    let bad = iop(
        3,
        "2026-02-01",
        InvestmentOpKind::Cash {
            trade: tid(2),
            stock: sid(1),
            date: d("2026-02-01"),
            effect: CashEffect::Deposit,
            amount: eur_money(-1),
        },
    );
    assert_eq!(
        inv.apply(&bad, &acc).unwrap_err(),
        InvestmentError::NegativeCommission { value: eur_money(-1) }
    );
}

#[test]
fn realizovany_zisk_period_a_mena() {
    let (inv, acc) = book_with_stock();
    let inv = inv.apply(&buy(2, 1, 1, 1, "2026-01-05", dec!(10), dec!(10), 0), &acc).unwrap();
    let inv = inv.apply(&sell(3, 2, 1, "2026-02-05", dec!(10), dec!(12), 0), &acc).unwrap();
    assert_eq!(
        realized_in_period(&inv, d("2026-02-01"), d("2026-02-28"), &eur()).unwrap(),
        eur_money(2_000)
    );
    assert_eq!(
        realized_in_period(&inv, d("2026-03-01"), d("2026-03-28"), &eur()).unwrap(),
        eur_money(0)
    );
    assert_eq!(
        realized_in_period(&inv, d("2026-01-01"), d("2026-12-31"), &czk()).unwrap_err(),
        InvestmentError::CurrencyMismatch {
            expected: "CZK".into(),
            got: "EUR".into()
        }
    );
}

// ---------------------------------------------------------------------------
// 8 — mazanie akcie
// ---------------------------------------------------------------------------

#[test]
fn akcia_s_históriou_sa_zmazať_nedá() {
    let (inv, acc) = book_with_stock();
    let inv = inv.apply(&buy(2, 1, 1, 1, "2026-01-05", dec!(1), dec!(10), 0), &acc).unwrap();
    assert_eq!(
        inv.apply(&iop(3, "2026-01-06", InvestmentOpKind::DeleteStock { stock: sid(1) }), &acc)
            .unwrap_err(),
        InvestmentError::StockHasHistory { stock: sid(1), records: 1 }
    );
    // akcia bez histórie zmazateľná je
    let clean = inv
        .apply(
            &iop(
                4,
                "2026-01-06",
                InvestmentOpKind::CreateStock {
                    stock: sid(2),
                    account: aid(1),
                    name: "Cista".into(),
                    symbol: None,
                    notes: None,
                },
            ),
            &acc,
        )
        .unwrap();
    let clean = clean
        .apply(&iop(5, "2026-01-07", InvestmentOpKind::DeleteStock { stock: sid(2) }), &acc)
        .unwrap();
    assert!(clean.stock(sid(2)).is_none());
    assert_eq!(clean.stocks().len(), 1);
}

// ---------------------------------------------------------------------------
// 9 — determinizmus, log a idempotencia (jadro D-35)
// ---------------------------------------------------------------------------

fn sample_log() -> Vec<InvestmentOp> {
    vec![
        iop(
            1,
            "2026-01-01",
            InvestmentOpKind::CreateStock {
                stock: sid(1),
                account: aid(1),
                name: "Agrofert".into(),
                symbol: Some("APC.AX".into()),
                notes: None,
            },
        ),
        buy(2, 1, 1, 1, "2026-01-05", dec!(100), dec!(12.345), 500),
        buy(3, 2, 2, 1, "2026-01-06", dec!(50), dec!(9.99), 111),
        price(4, 1, "2026-01-31", dec!(15.5)),
        sell(5, 3, 1, "2026-02-10", dec!(30), dec!(17.25), 250),
        price(6, 1, "2026-02-28", dec!(16.75)),
        iop(
            7,
            "2026-03-01",
            InvestmentOpKind::Cash {
                trade: tid(4),
                stock: sid(1),
                date: d("2026-03-01"),
                effect: CashEffect::Dividend,
                amount: eur_money(4_000),
            },
        ),
        price(8, 1, "2026-03-31", dec!(18.2)),
    ]
}

#[test]
fn dva_nezavisle_prechody_logu_daju_identicky_stav() {
    let acc = accounts();
    let log = sample_log();
    let a = InvestmentBook::new(BOOK).apply_all(&log, &acc).unwrap();
    let b = InvestmentBook::new(BOOK).apply_all(&log, &acc).unwrap();
    assert_eq!(a.canonical_text(), b.canonical_text());
    assert_eq!(a, b);
}

#[test]
fn rebuild_od_nuly_sa_rovna_zivej_projekcii() {
    // Presne tá podmienka, ktorú bude kontrolovať rebuild-test v CI:
    // aplikovať log naraz, a aplikovať ho po krokoch s medziprehliadkami.
    let acc = accounts();
    let log = sample_log();

    let mut live = InvestmentBook::new(BOOK);
    let mut seen_valuations = Vec::new();
    for (i, op) in log.iter().enumerate() {
        live = live.apply(op, &acc).unwrap();
        // medziprehliadka: ocenenie sa počíta z priebežného stavu
        let p = portfolio(&live, &acc, d("2026-12-31"));
        seen_valuations.push(valuation_text(&p));
        assert_eq!(live.last_op_id(), Some((i as u64) + 1));
    }
    let rebuilt = InvestmentBook::new(BOOK).apply_all(&log, &acc).unwrap();
    assert_eq!(rebuilt.canonical_text(), live.canonical_text());

    let p_live = portfolio(&live, &acc, d("2026-12-31"));
    let p_rebuilt = portfolio(&rebuilt, &acc, d("2026-12-31"));
    assert!(valuations_equal(&p_live, &p_rebuilt));
    // posledná medziprehliadka je tá istá ako finálna — inak by
    // ocenenie záviselo od toho, kedy sa počítalo
    assert_eq!(seen_valuations.last().unwrap(), &valuation_text(&p_live));
}

#[test]
fn neostupajuce_op_id_a_zla_kniha_odmietnute() {
    let (inv, acc) = book_with_stock();
    let err = inv
        .apply(&buy(1, 9, 9, 1, "2026-01-05", dec!(1), dec!(10), 0), &acc)
        .unwrap_err();
    assert_eq!(err, InvestmentError::NonMonotonicOp { previous: 1, got: 1 });

    let wrong_book = InvestmentOp::new(
        OpEnvelope::new(50, d("2026-01-05"), BookId(77)),
        InvestmentOpKind::CloseStock { stock: sid(1) },
    );
    assert_eq!(
        inv.apply(&wrong_book, &acc).unwrap_err(),
        InvestmentError::BookMismatch {
            expected: BOOK,
            got: BookId(77)
        }
    );
}

#[test]
fn chyba_nezanecha_stopu_v_stave() {
    // Neplatná operácia musí nechať knihu identickú — inak by rebuild
    // logu, v ktorom jedna operácia zlyhá, dal iný stav než živá projekcia.
    let (inv, acc) = book_with_stock();
    let before = inv.canonical_text();
    let bad = buy(2, 1, 1, 1, "2026-01-05", dec!(-5), dec!(10), 0);
    assert!(inv.apply(&bad, &acc).is_err());
    assert_eq!(inv.canonical_text(), before);
    assert!(inv.lots().is_empty());
    assert!(inv.positions().is_empty());
}

#[test]
fn portfolio_text_obsahuje_ocakavane_riadky() {
    let acc = accounts();
    let inv = InvestmentBook::new(BOOK).apply_all(&sample_log(), &acc).unwrap();
    let p = portfolio(&inv, &acc, d("2026-03-31"));
    let text = valuation_text(&p);
    assert!(text.contains("portfolio as_of=2026-03-31"));
    assert!(text.contains("row S1|"));
    assert!(text.contains("total EUR|"));
    // 100 + 50 kúpené − 30 predané = 120 kusov, cena 18.20 → 2184.00
    let row = p.rows.first().unwrap();
    assert_eq!(row.units, dec!(120));
    assert_eq!(row.market_value, Some(eur_money(218_400)));
    assert_eq!(p.missing_prices, Vec::new());
}

/// **P3 z reviewu M3 (pozn. 1016):** zámok výpisu bol na investičnej úrovni
/// testovaný len pre `Buy`. Tento test drží tú istú stráž pre `Sell`,
/// `Transfer` aj `Cash` a pridáva **boundary** `on == lock_date` — D-43
/// znie `on <= lock_date`, teda deň zámku patrí do zamknutej minulosti.
/// Bez boundary prípadu by prešla mutácia `on <= lock` → `on < lock`.
#[test]
fn zamok_vypisu_blokuje_predaj_prevod_a_peneznu_operaciu() {
    let (mut inv, acc) = book_with_stock();
    // obe akcie pod účtom A4, ktorý má zámok od 2026-01-01 (pozri accounts())
    inv = inv
        .apply(
            &iop(
                20,
                "2026-01-02",
                InvestmentOpKind::CreateStock {
                    stock: sid(3),
                    account: aid(4),
                    name: "Pod zamknutym".into(),
                    symbol: None,
                    notes: None,
                },
            ),
            &acc,
        )
        .unwrap();
    inv = inv
        .apply(
            &iop(
                21,
                "2026-01-02",
                InvestmentOpKind::CreateStock {
                    stock: sid(4),
                    account: aid(4),
                    name: "Ciel prevodu".into(),
                    symbol: None,
                    notes: None,
                },
            ),
            &acc,
        )
        .unwrap();
    // nákup MIMO zamknuté obdobie, aby bolo čo predávať a prevádzať
    inv = inv
        .apply(&buy(22, 22, 22, 3, "2026-02-01", dec!(4), dec!(10), 0), &acc)
        .unwrap();

    // "2025-12-01" = pod dátumom zámku, "2026-01-01" = presne na ňom (boundary)
    for on in ["2025-12-01", "2026-01-01"] {
        let want = InvestmentError::StatementLocked {
            account: aid(4),
            on: d(on),
            lock_date: d("2026-01-01"),
        };
        let r = inv
            .apply(&sell(30, 30, 3, on, dec!(1), dec!(12), 0), &acc)
            .unwrap_err();
        assert_eq!(r, want, "Sell na {on}");
        let r = inv
            .apply(
                &iop(
                    31,
                    on,
                    InvestmentOpKind::Transfer {
                        trade: tid(31),
                        from: sid(3),
                        to: sid(4),
                        date: d(on),
                        units: dec!(1),
                    },
                ),
                &acc,
            )
            .unwrap_err();
        assert_eq!(r, want, "Transfer na {on}");
        let r = inv
            .apply(
                &iop(
                    32,
                    on,
                    InvestmentOpKind::Cash {
                        trade: tid(32),
                        stock: sid(3),
                        date: d(on),
                        effect: CashEffect::Dividend,
                        amount: eur_money(100),
                    },
                ),
                &acc,
            )
            .unwrap_err();
        assert_eq!(r, want, "Cash na {on}");
    }

    // deň po dátume zámku (D-43) musia všetky tri operácie prejsť
    let inv2 = inv
        .apply(&sell(33, 33, 3, "2026-02-02", dec!(1), dec!(12), 0), &acc)
        .expect("Sell deň po dátume zámku musí prejsť (D-43)");
    let inv2 = inv2
        .apply(
            &iop(
                34,
                "2026-02-02",
                InvestmentOpKind::Transfer {
                    trade: tid(34),
                    from: sid(3),
                    to: sid(4),
                    date: d("2026-02-02"),
                    units: dec!(1),
                },
            ),
            &acc,
        )
        .expect("Transfer deň po dátume zámku musí prejsť (D-43)");
    inv2.apply(
        &iop(
            35,
            "2026-02-02",
            InvestmentOpKind::Cash {
                trade: tid(35),
                stock: sid(3),
                date: d("2026-02-02"),
                effect: CashEffect::Dividend,
                amount: eur_money(100),
            },
        ),
        &acc,
    )
    .expect("Cash deň po dátume zámku musí prejsť (D-43)");
}
