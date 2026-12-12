//! Cena a kusy (MYHSN-87 / F18l — Investície).
//!
//! # Prečo tento modul vôbec existuje samostatne
//!
//! Rozhodnutie **D-35** (doc 968) a doc 1018 §3.2 hovoria jasne:
//! »„Kurzy, ceny akcií, kusy = **`rust_decimal`** …, v SQLite **kanonický
//! TEXT, nikdy REAL**.“« Investície sú prvá časť Financií, kde sa to
//! dotýka nie len peňazí, ale aj **kusov** (fractional shares) a **cenných
//! papierov**. Práve tu sa najlacnejšie urobí chyba, ktorú nikto nezbadá:
//! cena sa uloží ako REAL, round-trip stratí poslednú desatinnú číslicu
//! a portfolio sa prepočíta o milimetre inde než minulý mesiac.
//!
//! Preto tento modul nepreberá `f64` a nepoužíva `Decimal::from_f64`.
//! Textovú podobu **neduplikuje** — požičiava si kanonický round-trip z
//! [`crate::rate::rate_to_text`] / [`crate::rate::rate_from_text`], ktorý
//! už v F18b odmieta vedecký zápis, `NaN`, `inf`, `+`, `5.`, `.5`, `1,5`
//! a medzery. Dva parsety desatinných čísel v jednom crate by boli dva
//! spôsoby, ako sa rozíduť; to je dôvod, prečo je tu len ten istý.
//!
//! # Škály
//!
//! Ceny aj kusy majú strop **8 desatinných miest** ([`MAX_PRICE_SCALE`],
//! [`MAX_UNITS_SCALE`]). Nie je to obmedzenie knižnice (`Decimal` zvládne
//! 28), ale rozhodnutie: rovnaký strop ako pre vlastné a krypto meny
//! ([`crate::currency::MAX_CUSTOM_SCALE`]), aby sa hodnota akcie dala
//! bez straty previesť na `Money` a späť. Ak by kusy niesli 18 miest
//! ako wei, súčin `kusy × cena` by pri prevode na i64 minor units
//! pretiekol — a to je presne ten dôvod, prečo D-35 strop zaviedlo.
//!
//! # Determinizmus
//!
//! [`PriceRecord`] je **datumovaný záznam**, nie prepisovaný „aktuálny
//! kurz“ (rovnaké pravidlo ako [`crate::RateRecord`] v F18b). Dôvod nie je
//! len história pre reporty: ak by sa cena prepisovala, rebuild logu od
//! nuly by dal iné portfólio k starému dátumu než živá projekcia, a
//! rebuild-test v CI (doc 1018 §3.1) by nemal čo porovnávať.

use crate::error::InvestmentError;
use crate::ids::StockId;
use crate::rate::{rate_from_text, rate_to_text, Date};
use core::fmt;
use rust_decimal::Decimal;

/// Najviac desatinných miest ceny cenného papiera.
pub const MAX_PRICE_SCALE: u32 = 8;

/// Najviac desatinných miest počtu kusov (fractional shares).
pub const MAX_UNITS_SCALE: u32 = 8;

/// Dĺčka obchodného symbolu (napr. `APC.AX`) v znakoch.
pub const MAX_SYMBOL_CHARS: usize = 32;

/// Odkiaľ cena prišla. Rozlišovanie nie je kozmetické: manučná cena je
/// údaj používateľa, cena od poskytovateľa je cudzie číslo, ktoré môže
/// byť oneskorené alebo chybné, a reporty to musia vedieť rozlíšiť.
/// Poskytovateľ je `&'static str`, aby doména nemohla držať reťazec
/// prichádzajúci zo siete bez kontroly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PriceSource {
    /// Zadaná človekom. Výchozí režim — doc 1018 §2.12: »„default ručne“«.
    Manual,
    /// Prevzatá od poskytovateľa (voliteľné, doc 1018 §9 Q2 je otvorené).
    Provider(&'static str),
}

impl PriceSource {
    /// Strojový kód (REST/SQL), predloha `AssetType::as_str()`. Pre
    /// `Provider` je kódom **diskriminátor** `provider` — meno poskytovateľa
    /// nepatrí do abecedy, ale do samostatného stĺpca (WI 350:
    /// `fin_price.provider`). WI 350: DDL `fin_price.source` nesie **túto**
    /// abecedu (D-37 — DDL nesmie niesť vlastný zoznam; test
    /// `wi350_ddl_kody_sedia_s_doménou` pinuje, že sedí).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            PriceSource::Manual => "manual",
            PriceSource::Provider(_) => "provider",
        }
    }

    /// Abeceda `source` pre DDL a testy (predloha `AssetType::ALL`). Je to
    /// zoznam **kódov**, nie enumov: `Provider` nesie payload (meno
    /// poskytovateľa), ktorý do konštantnej abecedy patríť nemôže — mená
    /// poskytovateľov nie sú uzavretá množina a DDL ich nesmie diktovať.
    pub const ALL: [&'static str; 2] = ["manual", "provider"];
}

impl fmt::Display for PriceSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PriceSource::Manual => f.write_str("manuálne"),
            PriceSource::Provider(p) => write!(f, "poskytovateľ {p}"),
        }
    }
}

/// Jeden bod cenovej histórie. `(stock, date)` je unikátny — vynucuje to
/// [`crate::InvestmentBook`], nie SQLite; doména musí rovnaký invariant
/// držať aj bez databázy, lebo rebuild beží nad doménou.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PriceRecord {
    pub stock: StockId,
    pub date: Date,
    /// Normalizované (`1.10` → `1.1`), aby bola textová aj binárna podoba
    /// kanonická. Inak by `1.10` a `1.1` boli dva rôzne záznamy.
    pub price: Decimal,
    pub source: PriceSource,
}

impl PriceRecord {
    /// Vytvorí záznam a **overí škálu aj znamienko**. Nula je povolená
    /// (akcia môže mať nulovú hodnotu), záporná cena nie.
    pub fn new(
        stock: StockId,
        date: Date,
        price: Decimal,
        source: PriceSource,
    ) -> Result<Self, InvestmentError> {
        check_price(price)?;
        Ok(Self {
            stock,
            date,
            price: price.normalize(),
            source,
        })
    }

    /// Kanonický TEXT pre uloženie — tá istá funkcia ako pre kurzy.
    pub fn to_text(&self) -> String {
        rate_to_text(self.price)
    }
}

/// Kusy držia prísnejšie pravidlo ako cena: musia byť **kladné**.
/// Nulový nákup je záznam, ktorý nič nehovorí a len nafúkne log;
/// záporný kus je predaj, a ten má vlastnú operáciu.
pub fn check_units(units: Decimal) -> Result<(), InvestmentError> {
    if units.is_sign_negative() {
        return Err(InvestmentError::NegativeUnits { value: units });
    }
    if units.is_zero() {
        return Err(InvestmentError::ZeroUnits);
    }
    let scale = units.scale();
    if scale > MAX_UNITS_SCALE {
        return Err(InvestmentError::UnitsScaleExceeded {
            value: units,
            scale,
            max: MAX_UNITS_SCALE,
        });
    }
    Ok(())
}

/// Cena nesmie byť záporná a nesmie presiahnuť [`MAX_PRICE_SCALE`].
pub fn check_price(price: Decimal) -> Result<(), InvestmentError> {
    if price.is_sign_negative() {
        return Err(InvestmentError::NegativePrice { value: price });
    }
    let scale = price.scale();
    if scale > MAX_PRICE_SCALE {
        return Err(InvestmentError::PriceScaleExceeded {
            value: price,
            scale,
            max: MAX_PRICE_SCALE,
        });
    }
    Ok(())
}

/// Cena z kanonického TEXTu. Chyba parsera sa prevádza na doménovú
/// chybu, aby volajúci videl jednu chybovú triedu pre investície.
pub fn price_from_text(text: &str) -> Result<Decimal, InvestmentError> {
    let parsed = rate_from_text(text).map_err(|e| InvestmentError::InvalidPriceText {
        text: text.to_string(),
        reason: e.to_string(),
    })?;
    check_price(parsed)?;
    Ok(parsed.normalize())
}

/// Najnovšia cena **do** dátumu `on` vrátane. Žiadne `now()` — hranicu
/// dostáva ako parameter, takže dva prechody logu dajú ten istý výsledok.
///
/// Záznamy sa predpokladajú unikátne na `(stock, date)`; ak ich je viac,
/// výber je deterministický podľa poradia v poli, nie podľa hash mapy.
pub fn latest_price_on_or_before(
    prices: &[PriceRecord],
    stock: StockId,
    on: Date,
) -> Option<&PriceRecord> {
    let mut best: Option<&PriceRecord> = None;
    for p in prices {
        if p.stock != stock || p.date > on {
            continue;
        }
        // Vyhráva **neskorší** dátum. Pri rovnakom dátume vyhráva skorší
        // záznam v poli, aby výsledok nezávisel od toho, ako sa pole
        // raz preusporiada. (Pôvodná verzia mala podmienku obrátene a
        // test na to prišiel — nechal som to tu ako pripomienku, že
        // „najnovšia“ nie je totžné s „prvá vyhovujúca“.)
        if best.is_none_or(|b| p.date > b.date) {
            best = Some(p);
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rate::Date;

    fn d(y: i32, m: u8, day: u8) -> Date {
        Date {
            year: y,
            month: m,
            day,
        }
    }

    #[test]
    fn cena_s_osm_miestami_prejde_a_deviatá_miestsa_odmieta() {
        let ok = Decimal::new(123_456_789, 8);
        assert!(check_price(ok).is_ok());
        let bad = Decimal::new(1_234_567_890, 9);
        assert_eq!(
            check_price(bad),
            Err(InvestmentError::PriceScaleExceeded {
                value: bad,
                scale: 9,
                max: 8
            })
        );
    }

    #[test]
    fn nula_je_cena_povolená_záporná_nie() {
        assert!(check_price(Decimal::ZERO).is_ok());
        assert!(check_price(Decimal::new(-1, 2)).is_err());
    }

    #[test]
    fn kusy_nesmu_byt_nula_anizaporne() {
        assert_eq!(check_units(Decimal::ZERO), Err(InvestmentError::ZeroUnits));
        assert!(check_units(Decimal::new(-5, 1)).is_err());
        assert!(check_units(Decimal::new(1234, 3)).is_ok());
    }

    #[test]
    fn text_round_trip_use_kanonicky_parser_kurzov() {
        let p = PriceRecord::new(
            StockId(1),
            d(2026, 1, 5),
            Decimal::new(1050, 2),
            PriceSource::Manual,
        )
        .unwrap();
        assert_eq!(p.to_text(), "10.5");
        assert_eq!(price_from_text("10.5").unwrap(), Decimal::new(105, 1));
        // odmietania zdedené od parsera kurzov — nie vlastný výmysel
        for bad in ["1.0e5", "NaN", "inf", "+10.5", "5.", ".5", "1,5", ""] {
            assert!(
                price_from_text(bad).is_err(),
                "text {bad:?} musi byt odmietnuty"
            );
        }
    }

    #[test]
    fn normalizacia_dava_binarnu_a_textovu_shodnu_shodu() {
        let a = PriceRecord::new(StockId(1), d(2026, 1, 5), Decimal::new(110, 2), PriceSource::Manual).unwrap();
        let b = PriceRecord::new(StockId(1), d(2026, 1, 5), Decimal::new(11, 1), PriceSource::Manual).unwrap();
        assert_eq!(a, b);
        assert_eq!(a.to_text(), b.to_text());
    }

    #[test]
    fn pri_rovnakom_datumite_vyhrava_skorsi_zaznam_v_poli() {
        // Doména duplicitu zamietne, ale funkcia je verejná — jej
        // výsledok musí byť deterministický aj pre pole, ktoré duplicitu
        // obsahuje (napr. z ručne zostaveného fixture).
        let prices = vec![
            PriceRecord::new(StockId(7), d(2026, 3, 1), Decimal::new(10, 0), PriceSource::Manual).unwrap(),
            PriceRecord::new(StockId(7), d(2026, 3, 1), Decimal::new(11, 0), PriceSource::Manual).unwrap(),
        ];
        let hit = latest_price_on_or_before(&prices, StockId(7), d(2026, 3, 1)).unwrap();
        assert_eq!(hit.price, Decimal::new(10, 0));
        // prehodené pole dá iný výsledok — preto je poradie logu, nie hash mapa
        let flipped = vec![prices[1].clone(), prices[0].clone()];
        let hit2 = latest_price_on_or_before(&flipped, StockId(7), d(2026, 3, 1)).unwrap();
        assert_eq!(hit2.price, Decimal::new(11, 0));
    }

    #[test]
    fn cena_po_date_sa_nezoberie() {
        let prices = vec![
            PriceRecord::new(StockId(7), d(2026, 3, 1), Decimal::new(10, 0), PriceSource::Manual).unwrap(),
            PriceRecord::new(StockId(7), d(2026, 6, 1), Decimal::new(12, 0), PriceSource::Manual).unwrap(),
            PriceRecord::new(StockId(8), d(2026, 1, 1), Decimal::new(99, 0), PriceSource::Manual).unwrap(),
        ];
        let hit = latest_price_on_or_before(&prices, StockId(7), d(2026, 4, 1)).unwrap();
        assert_eq!(hit.date, d(2026, 3, 1));
        assert!(latest_price_on_or_before(&prices, StockId(7), d(2026, 1, 1)).is_none());
        assert_eq!(
            latest_price_on_or_before(&prices, StockId(7), d(2026, 12, 31)).unwrap().price,
            Decimal::new(12, 0)
        );
    }
}
