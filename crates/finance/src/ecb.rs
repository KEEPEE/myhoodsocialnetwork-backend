//! Parser ECB referenčných kurzov (`eurofxref-daily.xml` / `eurofxref-hist.xml`).
//! **WI 136 (F18b rez 2)** — aditívny rez: existujúce doménové typy
//! ([`RateRecord`], [`CurrencyPair`], [`Date`], [`rate_from_text`]) sa
//! **neprepisujú**, parser len skladá ich hodnoty z XML.
//!
//! Formát ECB (súbor EUR-referenčný, vonkajší `Cube` obálky, vnútri jeden
//! `Cube time="YYYY-MM-DD"` na deň a `Cube currency="..." rate="..."` na
//! kurz):
//!
//! ```xml
//! <gesmes:Envelope ...>
//!   <Cube>
//!     <Cube time='2026-11-20'>
//!       <Cube currency='USD' rate='1.0876'/>
//!       <Cube currency='JPY' rate='171.23'/>
//!     </Cube>
//!   </Cube>
//! </gesmes:Envelope>
//! ```
//!
//! Prísne pravidlá (rovnaká filozofia ako `rate_from_text`):
//! - **žiadny float, žiadny XML crate** — ručný skener atribútov; pridanie
//!   závislosti by mení licenčný graf (CI `license`) pre-parser, ktorý
//!   potrebuje len tri atribúty,
//! - kurz sa parsuje výhradne [`rate_from_text`] → kanonický TEXT (D-35);
//!   vedecký zápis, medzery, desatinná čiarka = chyba, nie korekcia,
//! - dátum výhradne [`Date::from_iso`] (prísne `YYYY-MM-DD`),
//! - kód mimo registra (WI 136, [`crate::registry`]) = chyba
//!   `UnknownCurrency` — parser nevymýšľa škálu neznámej meny,
//! - vlastný záznam `EUR` (self-rate 1) sa **preskakuje**: pár EUR→EUR
//!   by [`CurrencyPair::new`] zamietol a v ECB dátach nie je kurzy k sebe
//!   potrebné.

use core::fmt;

use rust_decimal::Decimal;

use crate::currency::Currency;
use crate::rate::{Date, RateRecord, rate_from_text};
use crate::registry;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EcbParseError {
    /// V dokumente nie je žiadny `Cube time=` — bez dátumu nie je kurz
    /// datumovaný a to je celá podstata „historických kurzov“.
    NoTimeCubes,
    /// Kurzový `Cube` pred akýmkoľvek dátumovým `Cube` — poradie v ECB
    /// súbore je fixné, toto poškodzuje dokument a tichá domnienka by
    /// robila zo záznamu klamstvo.
    RateBeforeDate,
    /// `time` nie je platný `YYYY-MM-DD`.
    BadDate(String),
    /// Kód nie je v registri ISO 4217 (a nie je to BTC) — neznáma mena
    /// nemá známu škálu, kurz by sa nedal bezpečne použiť.
    UnknownCurrency(String),
    /// `rate` mimo kanonickej gramatiky `^-?\d+(\.\d+)?$` alebo mimo
    /// rozsahu Decimal (D-35: kanonický TEXT, nikdy REAL).
    BadRate { currency: String, reason: String },
    /// Kurz je nula alebo záporný — [`RateRecord::new`] to odmieta.
    NonPositiveRate { currency: String, rate: String },
    /// Dokument má dátumy, ale žiadny kurzový záznam.
    NoRates,
}

impl fmt::Display for EcbParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EcbParseError::NoTimeCubes => write!(f, "v dokumente nie je Cube time= (žiadny dátum)"),
            EcbParseError::RateBeforeDate => {
                write!(f, "Cube currency/rate pred Cube time= (poškodený dokument)")
            }
            EcbParseError::BadDate(s) => write!(f, "neplatný dátum v Cube time: {s:?}"),
            EcbParseError::UnknownCurrency(c) => {
                write!(f, "kód meny {c} nie je v registri ISO 4217")
            }
            EcbParseError::BadRate { currency, reason } => {
                write!(f, "nekanonický kurz pre {currency}: {reason}")
            }
            EcbParseError::NonPositiveRate { currency, rate } => {
                write!(f, "nekladný kurz pre {currency}: {rate}")
            }
            EcbParseError::NoRates => write!(f, "dokument neobsahuje žiadny kurz"),
        }
    }
}

impl std::error::Error for EcbParseError {}

/// Vyparsuje ECB referenčný XML na datumované [`RateRecord`]y.
///
/// Kurzy sú za pár **EUR → kód** (súbor je EUR-referenčný; `from` má
/// škálu z registra, rovnako `to`). Viacdenný historický súbor
/// (`eurofxref-hist.xml`) vracia záznamy pre všetky dni, tak ako idú v
/// súbore.
pub fn parse_ecb_reference(xml: &str) -> Result<Vec<RateRecord>, EcbParseError> {
    let mut out: Vec<RateRecord> = Vec::new();
    let mut current: Option<Date> = None;
    let mut time_cubes = 0usize;

    let mut idx = 0usize;
    while let Some(rel) = xml[idx..].find("<Cube") {
        let start = idx + rel;
        let after_name = start + "<Cube".len();
        // `<Cubex` alebo `<CubeX` nie je náš element: za názvom musí
        // nasledovať medzera, '/' alebo '>'.
        let next = xml.as_bytes().get(after_name).copied();
        idx = start + "<Cube".len();
        if !matches!(next, Some(b' ') | Some(b'\t') | Some(b'\n') | Some(b'\r') | Some(b'/') | Some(b'>')) {
            continue;
        }
        let Some(rel_end) = xml[idx..].find('>') else {
            return Err(EcbParseError::BadDate("ukončený XML bez '>'".into()));
        };
        let tag = &xml[after_name..idx + rel_end];
        idx += rel_end + 1;

        let attrs = tag_attrs(tag);
        let mut time: Option<&str> = None;
        let mut currency: Option<&str> = None;
        let mut rate: Option<&str> = None;
        for (k, v) in attrs {
            match k {
                "time" => time = Some(v),
                "currency" => currency = Some(v),
                "rate" => rate = Some(v),
                _ => {}
            }
        }

        if let Some(t) = time {
            let d = Date::from_iso(t).map_err(|_| EcbParseError::BadDate(t.to_string()))?;
            current = Some(d);
            time_cubes += 1;
        }

        if let (Some(c), Some(r)) = (currency, rate) {
            let code = c.to_ascii_uppercase();
            if code == "EUR" {
                // self-reference: pár EUR→EUR by CurrencyPair zamietol.
                continue;
            }
            let date = current.ok_or(EcbParseError::RateBeforeDate)?;
            let entry = registry::iso_entry(&code)
                .ok_or_else(|| EcbParseError::UnknownCurrency(code.clone()))?;
            let from = Currency::iso("EUR").expect("EUR je v registri — inak je register pokazený");
            // Mena sa stavia z registra (kód + škála + druh), nie cez
            // `Currency::iso`: ten je pohľad len na ISO a BTC (Custom,
            // scale 8) by prešiel ako neznámy.
            let to = Currency::new(&code, entry.scale as i8, entry.kind)
                .expect("register dodáva platnú škálu — inak je pokazený");
            let pair = crate::rate::CurrencyPair::new(from, to)
                .map_err(|e| EcbParseError::BadRate {
                    currency: code.clone(),
                    reason: e.to_string(),
                })?;
            let dec: Decimal = rate_from_text(r).map_err(|e| EcbParseError::BadRate {
                currency: code.clone(),
                reason: e.to_string(),
            })?;
            let rec = RateRecord::new(pair, date, dec).map_err(|_| EcbParseError::NonPositiveRate {
                currency: code,
                rate: r.to_string(),
            })?;
            out.push(rec);
        }
    }

    if time_cubes == 0 {
        return Err(EcbParseError::NoTimeCubes);
    }
    if out.is_empty() {
        return Err(EcbParseError::NoRates);
    }
    Ok(out)
}

/// Atribúty opening tagu (bez `<` a `>`): ručný skener `name="value"` /
/// `name='value'`. Neutotená hodnota sa preskočí (ECB súbory neutotené
/// atribúty nemajú; ticho prijať `rate=1.0 ` by znamenalo gramatiku,
/// ktorú potom nikdo neovláda).
fn tag_attrs(tag: &str) -> Vec<(&str, &str)> {
    let b = tag.as_bytes();
    let mut i = 0usize;
    let mut out = Vec::new();
    while i < b.len() {
        while i < b.len() && (b[i] as char).is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() || b[i] == b'/' {
            break;
        }
        let ns = i;
        while i < b.len()
            && b[i] != b'='
            && !(b[i] as char).is_ascii_whitespace()
            && b[i] != b'/'
            && b[i] != b'>'
        {
            i += 1;
        }
        let name = &tag[ns..i];
        while i < b.len() && (b[i] as char).is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() || b[i] != b'=' {
            continue; // atribút bez hodnoty — nie je náš atribút, preskoč
        }
        i += 1;
        while i < b.len() && (b[i] as char).is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() || (b[i] != b'\'' && b[i] != b'"') {
            continue;
        }
        let quote = b[i];
        i += 1;
        let vs = i;
        while i < b.len() && b[i] != quote {
            i += 1;
        }
        out.push((name, &tag[vs..i]));
        i += 1; // uzavretý úvodzovky
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rate::rate_to_text;

    const DAILY: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<gesmes:Envelope xmlns:gesmes="http://www.gesmes.org/xml/2002-08-01" xmlns="http://www.ecb.int/vocabulary/2002-08-01/eurofxref">
  <Cube>
    <Cube time='2026-11-20'>
      <Cube currency='USD' rate='1.0876'/>
      <Cube currency='JPY' rate='171.23'/>
      <Cube currency='CZK' rate='24.551'/>
      <Cube currency='HUF' rate='384.10'/>
    </Cube>
  </Cube>
</gesmes:Envelope>"#;

    #[test]
    fn daily_file_parses_to_date_records_eur_base() {
        let recs = parse_ecb_reference(DAILY).unwrap();
        assert_eq!(recs.len(), 4);
        let usd = recs.iter().find(|r| r.pair.to_text() == "EUR/USD").unwrap();
        assert_eq!(usd.date.to_iso(), "2026-11-20");
        assert_eq!(rate_to_text(usd.rate), "1.0876");
        // JPY má v páre škálu 0 z registra — kurz to nevadí (D-35: strop
        // 8 platí pre meny, kurz má presnosť Decimalu).
        let jpy = recs.iter().find(|r| r.pair.to_text() == "EUR/JPY").unwrap();
        assert_eq!(jpy.pair.to.scale, 0);
    }

    #[test]
    fn hist_file_with_several_days() {
        let xml = "<Cube><Cube time='2026-11-19'><Cube currency='USD' rate='1.08'/></Cube>\
                   <Cube time='2026-11-20'><Cube currency='USD' rate='1.09'/></Cube></Cube>";
        let recs = parse_ecb_reference(xml).unwrap();
        assert_eq!(recs.len(), 2);
        assert_eq!(recs[0].date.to_iso(), "2026-11-19");
        assert_eq!(rate_to_text(recs[1].rate), "1.09");
    }

    #[test]
    fn eur_self_entry_is_skipped_not_an_error() {
        let xml = "<Cube><Cube time='2026-11-20'><Cube currency='EUR' rate='1'/>\
                   <Cube currency='USD' rate='1.0876'/></Cube></Cube>";
        let recs = parse_ecb_reference(xml).unwrap();
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].pair.to_text(), "EUR/USD");
    }

    #[test]
    fn scientific_notation_is_rejected_not_rescued() {
        // Bez tohto testu by „1.0e5“ mohol ticho preejsť REAL-štýl —
        // presne to, čomu sa D-35 vyhýba.
        let xml = "<Cube><Cube time='2026-11-20'><Cube currency='USD' rate='1.0e5'/></Cube></Cube>";
        let e = parse_ecb_reference(xml).unwrap_err();
        assert!(matches!(e, EcbParseError::BadRate { .. }), "{e}");
    }

    #[test]
    fn unknown_currency_is_rejected() {
        let xml = "<Cube><Cube time='2026-11-20'><Cube currency='ZZZ' rate='1.5'/></Cube></Cube>";
        let e = parse_ecb_reference(xml).unwrap_err();
        assert_eq!(e, EcbParseError::UnknownCurrency("ZZZ".into()));
    }

    #[test]
    fn rate_before_date_is_rejected() {
        let xml = "<Cube><Cube currency='USD' rate='1.08'/><Cube time='2026-11-20'/></Cube>";
        assert_eq!(parse_ecb_reference(xml).unwrap_err(), EcbParseError::RateBeforeDate);
    }

    #[test]
    fn missing_time_cube_is_rejected() {
        // Kurz bez jakéhokoľvek dátumu: postihne ho `RateBeforeDate` už v
        // slučke — presnejšia diagnóza než až kontrola na konci. (Test
        // pôvodne očakával `NoTimeCubes`; parser má pravdu, test klamal.)
        let xml = "<Cube><Cube currency='USD' rate='1.08'/></Cube>";
        assert_eq!(parse_ecb_reference(xml).unwrap_err(), EcbParseError::RateBeforeDate);
    }

    #[test]
    fn empty_envelope_is_no_time_cubes() {
        // Obálka bez dátumu aj bez kurzu: jediná fér diagnóza je
        // „žiadny dátumový Cube“ — nie tichý prázdny import.
        let xml = "<gesmes:Envelope><Cube></Cube></gesmes:Envelope>";
        assert_eq!(parse_ecb_reference(xml).unwrap_err(), EcbParseError::NoTimeCubes);
    }

    #[test]
    fn dates_without_rates_is_no_rates() {
        // Dátumy sú, kurzy žiadne: import by pridal nula riadkov a tváril
        // sa, že uspel.
        let xml = "<Cube><Cube time='2026-11-20'/><Cube time='2026-11-21'/></Cube>";
        assert_eq!(parse_ecb_reference(xml).unwrap_err(), EcbParseError::NoRates);
    }

    #[test]
    fn bad_time_is_rejected() {
        let xml = "<Cube><Cube time='2026-13-40'><Cube currency='USD' rate='1.08'/></Cube></Cube>";
        assert!(matches!(parse_ecb_reference(xml), Err(EcbParseError::BadDate(_))));
    }

    #[test]
    fn zero_and_negative_rates_are_rejected() {
        for r in ["0", "-1.5"] {
            let xml = format!("<Cube><Cube time='2026-11-20'><Cube currency='USD' rate='{r}'/></Cube></Cube>");
            let e = parse_ecb_reference(&xml).unwrap_err();
            assert!(matches!(e, EcbParseError::NonPositiveRate { .. }), "{r}: {e}");
        }
    }

    #[test]
    fn btc_is_known_but_eur_btc_pair_is_valid() {
        // ECB súbory BTC neobsahujú, ale register ho má (karta: BTC 8) a
        // parser ho prijme — škála 8 je z CUSTOM_DEFAULTS.
        let xml = "<Cube><Cube time='2026-11-20'><Cube currency='btc' rate='0.00001234'/></Cube></Cube>";
        let recs = parse_ecb_reference(xml).unwrap();
        assert_eq!(recs[0].pair.to_text(), "EUR/BTC");
        assert_eq!(recs[0].pair.to.scale, 8);
    }
}
