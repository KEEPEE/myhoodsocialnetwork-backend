//! Ocenenie portfólia (MYHSN-87 / F18l) — **čítací** pohľad.
//!
//! # Prečo samostatný modul
//!
//! Zapisovanie mení stav, ocenenie ho len číta. Oddeliť ich nie je
//! kozmetika: rebuild-test (doc 1018 §3.1) porovnáva kontrolný súčet
//! *projekcie*, a keby sa ocenenie počítalo pri zápise a uložilo do
//! stĺpca, bolo by treba strážť, aby sa k nemu niekto nesnažil „dopísať“
//! aktuálnu hodnotu. Doc 1018 §2.11 to hovorí explicitne pre majetok a
//! pre investície platí to isté: hodnota je **rada operácií**, nie
//! prepisovaný stĺpec.
//!
//! # Odkiaľ je mena
//!
//! Mena nie je vlastnosť akcie — akcia patrí pod **účet** a menu má účet.
//! Preto [`portfolio`] berie aj [`AccountBook`]: bez neho by sa dala
//! menu uhádnuť, a uhádnutá mena je presne ten druh tichej chyby, ktorú
//! D-35 zakazuje (checklist C3: miešanie mien je chyba, nie konverzia).
//!
//! # Pravidlá zaokrúhľovania
//!
//! - tržná hodnota = `kusy × cena`, zaokrúhlené **raz** ([`Money::from_decimal_rounded`]);
//! - nerealizovaný zisk = `tržná hodnota − náklad` — odčítanie dvoch už
//!   zaokrúhlených peňazí, teda **žiadne ďalšie zaokrúhlenie**;
//! - priemerná cena na zobrazenie sa v doméne **nezaokrúhľuje**; je to
//!   údaj, nie suma, a zaokrúhliť ju tu by znamenalo zaokrúhliť dvakrát
//!   to isté číslo (checklist C4).
//!
//! # Meny
//!
//! Súčet naprieč menami tu **neexistuje** — pozri [`Portfolio::totals_by_currency`].
//! Prepočet do základnej meny knihy robí navigátor F18c
//! ([`crate::NavigatorGroup`]), ktorý má kurzy a vie, že sa má
//! zaokrúhliť raz na konci.

use crate::book::AccountBook;
use crate::currency::Currency;
use crate::error::InvestmentError;
use crate::ids::{AccountId, StockId};
use crate::money::Money;
use crate::price::latest_price_on_or_before;
use crate::rate::Date;
use crate::stock::{CashEffect, InvestmentBook};
use rust_decimal::Decimal;

/// Ocenenie jednej akcie k dátumu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StockValuation {
    pub stock: StockId,
    /// Účet, z ktorého sa mena vzala — aby report povedal, kde akcia leží.
    pub account: AccountId,
    pub units: Decimal,
    /// Základ nákladu v menu účtu.
    pub cost_total: Money,
    /// Priemerná obstarávacia cena za kus, **nezaokrúhlená** — presný
    /// podiel nákladu a kusov. `None` ak by delenie preteklo (nastatí
    /// len pri absurdných hodnotách; nula kusov sa do portfólia nedostane).
    pub avg_cost: Option<Decimal>,
    /// Cena použitá na ocenenie (`None` = k dátumu nie je cena).
    pub price: Option<Decimal>,
    /// Dátum tej ceny, aby report povedal, odkiaľ cena je.
    pub price_date: Option<Date>,
    /// `kusy × cena`, raz zaokrúhlené. `None` ak chýba cena.
    pub market_value: Option<Money>,
    /// `market_value − cost_total`. `None` ak chýba cena.
    pub unrealized: Option<Money>,
    /// Mena účtu, ku ktorému akcia patrí.
    pub currency: Currency,
}

/// Súčet portfólia **po menách**. Jedno číslo pre celkové portfólio tu
/// zámerne nie je — sčítať EUR a CZK bez kurzu je chyba, nie zjednodušenie.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Portfolio {
    pub as_of: Date,
    pub rows: Vec<StockValuation>,
    pub totals_by_currency: Vec<(Currency, Money)>,
    /// Akcie s polohou, ku ktorým k dátumu nie je cena. Nie sú chyba
    /// volajúceho — sú dôvod, prečo súčty nie sú úplné.
    pub missing_prices: Vec<StockId>,
}

impl Portfolio {
    /// Úplnosť: žiadna akcia s polohou nechýba bez ceny.
    pub fn is_complete(&self) -> bool {
        self.missing_prices.is_empty()
    }

    /// Súčet pre jednu menu, alebo nula ak v nej nič nie je.
    pub fn total(&self, currency: &Currency) -> Money {
        self.totals_by_currency
            .iter()
            .find(|(c, _)| c == currency)
            .map(|(_, m)| m.clone())
            .unwrap_or_else(|| Money::zero(currency.clone()))
    }
}

/// Vypočítaj portfólio k dátumu `as_of`.
///
/// Deterministické: poradie riadkov je poradie polôh v knihe, teda
/// poradie operácií v logu. Žiadne `now()`, žiadna hash mapa.
///
/// Akcia s nulovými kusmi sa do portfólia nedostane — nemá čo oceniť a
/// jej zaradenie by len nafúklo súčet nulami.
pub fn portfolio(book: &InvestmentBook, accounts: &AccountBook, as_of: Date) -> Portfolio {
    let mut rows: Vec<StockValuation> = Vec::new();
    let mut missing: Vec<StockId> = Vec::new();

    for pos in book.positions() {
        if pos.units.is_zero() {
            continue;
        }
        let Some(st) = book.stock(pos.stock) else {
            continue;
        };
        // Mena sa berie z účtu. Ak účet medzitým zmizol (F18a to nedovolí,
        // ale doména sa na to nespolieha), riadok preskočíme — nie je čo
        // oceniť bez meny a vymyslieť ju znamená zatajiť neistotu.
        let Some(acc) = accounts.account(st.account) else {
            continue;
        };
        let currency = acc.currency.clone();
        let avg_cost = pos.cost_total.to_decimal().checked_div(pos.units);
        let record = latest_price_on_or_before(book.prices(), pos.stock, as_of);
        let (price, price_date, market_value, unrealized) = match record {
            Some(r) => {
                let product = r.price.checked_mul(pos.units);
                let mv = product.and_then(|p| Money::from_decimal_rounded(p, &currency).ok());
                let un = mv
                    .as_ref()
                    .and_then(|m| m.checked_sub(&pos.cost_total).ok());
                (Some(r.price), Some(r.date), mv, un)
            }
            None => {
                missing.push(pos.stock);
                (None, None, None, None)
            }
        };
        rows.push(StockValuation {
            stock: pos.stock,
            account: st.account,
            units: pos.units,
            cost_total: pos.cost_total.clone(),
            avg_cost,
            price,
            price_date,
            market_value,
            unrealized,
            currency,
        });
    }

    // Súčty po menách, v poradí prvého výskytu meny — opäť deterministické.
    let mut totals: Vec<(Currency, Money)> = Vec::new();
    for row in &rows {
        let Some(mv) = row.market_value.clone() else {
            continue;
        };
        match totals.iter_mut().find(|(c, _)| *c == row.currency) {
            Some((_, sum)) => {
                if let Ok(next) = sum.checked_add(&mv) {
                    *sum = next;
                }
            }
            None => totals.push((row.currency.clone(), mv)),
        }
    }

    Portfolio {
        as_of,
        rows,
        totals_by_currency: totals,
        missing_prices: missing,
    }
}

/// Realizovaný zisk z predajov v uzavretom intervale `<from, to>`.
///
/// `Money::sum` sčítava len v jednej mene; zmes mien vráti chybu, nie
/// tichý súčet.
pub fn realized_in_period(
    book: &InvestmentBook,
    from: Date,
    to: Date,
    currency: &Currency,
) -> Result<Money, InvestmentError> {
    let mut gains: Vec<Money> = Vec::new();
    for r in book.realized() {
        if r.date < from || r.date > to {
            continue;
        }
        if r.gain.currency != *currency {
            return Err(InvestmentError::CurrencyMismatch {
                expected: currency.code.clone(),
                got: r.gain.currency.code.clone(),
            });
        }
        gains.push(r.gain.clone());
    }
    if gains.is_empty() {
        // Prázdne obdobie je **nula**, nie chyba. `Money::sum` prázdny
        // vstup odmieta (`EmptySum`), lebo report nesmie vymyslieť súčet
        // tam, kde nie sú žiadne riadky — ale pre obdobie bez predajov
        // nie je nula vymyslené číslo, je to presný počet predajov: nula.
        return Ok(Money::zero(currency.clone()));
    }
    Money::sum(gains.iter()).map_err(|_| InvestmentError::Overflow)
}

/// Suma peňažných efektov jedného druhu v intervale. Dividenda nie je
/// zisk z predaja — preto samostatný súčet (doc 1018 §2.12 ju radí medzi
/// „bežné transakcie v investičnom účte“).
pub fn cash_total(
    book: &InvestmentBook,
    effect: CashEffect,
    from: Date,
    to: Date,
    currency: &Currency,
) -> Result<Money, InvestmentError> {
    let mut items: Vec<Money> = Vec::new();
    for c in book.cash() {
        if c.effect != effect || c.date < from || c.date > to {
            continue;
        }
        if c.amount.currency != *currency {
            return Err(InvestmentError::CurrencyMismatch {
                expected: currency.code.clone(),
                got: c.amount.currency.code.clone(),
            });
        }
        items.push(c.amount.clone());
    }
    if items.is_empty() {
        return Ok(Money::zero(currency.clone()));
    }
    Money::sum(items.iter()).map_err(|_| InvestmentError::Overflow)
}

/// Kanonický textový výpis ocenenia pre rebuild-test (doc 1018 §3.1).
///
/// Nie je to kryptografický hash — je to kanonický text, ktorý sa dá
/// porovnať doslova a pri nerovnosti ukázať, kde sa dva prechody rozišli.
pub fn valuation_text(p: &Portfolio) -> String {
    let mut out = String::new();
    out.push_str(&format!("portfolio as_of={}\n", p.as_of));
    for r in &p.rows {
        out.push_str(&format!(
            "row {}|{}|{}|{}|{}|{}\n",
            r.stock,
            r.units.normalize(),
            r.cost_total.amount_minor,
            r.price.map(|x| x.normalize().to_string()).unwrap_or_default(),
            r.market_value
                .as_ref()
                .map(|m| m.amount_minor.to_string())
                .unwrap_or_default(),
            r.unrealized
                .as_ref()
                .map(|m| m.amount_minor.to_string())
                .unwrap_or_default(),
        ));
    }
    for (c, m) in &p.totals_by_currency {
        out.push_str(&format!("total {}|{}\n", c.code, m.amount_minor));
    }
    out
}

/// Overí, že dve ocenenia sú identické — to je podmienka, ktorú
/// rebuild-test v CI skutočne kontroluje.
pub fn valuations_equal(a: &Portfolio, b: &Portfolio) -> bool {
    valuation_text(a) == valuation_text(b)
}

/// Priemerná cena na zobrazenie, zaokrúhlená **až tu** a len raz.
pub fn avg_cost_text(value: Decimal) -> String {
    crate::rate::rate_to_text(value)
}

/// Chyba, ak akcia nemá cenu — pomocka pre UI, ktoré chce vedieť, prečo
/// je hodnota nedostupná (doc 1018 §7: nikdy prázdna obrazovka, ale aj
/// nikdy vymyslené číslo).
pub fn require_price(p: &StockValuation, as_of: Date) -> Result<Money, InvestmentError> {
    p.market_value.clone().ok_or(InvestmentError::PriceNotFound {
        stock: p.stock,
        on: as_of,
    })
}
