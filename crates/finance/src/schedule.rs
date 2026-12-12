//! F18h rez 1 (WI 59): **deterministická doménová funkcia** pre ďalšie termíny
//! plánovanej transakcie — `(referenčný dátum, frekvencia, počet) → usporiadaný
//! zoznam dátumov`.
//!
//! Rez 1 je **zámerne úzky**: žiadny scheduler, žiadna DB, žiadna routa, žiadna
//! migrácia — to príde v rezoch 2+. Dôvod je D-35: v rezoch 2+ nesú **dáta aj ID
//! operácie, nie uzol**, preto sem nesmie zasiahnuť systémový čas — funkcia
//! dostáva referenčný dátum ako parameter a vracia iba hodnoty z neho odvodené.
//!
//! # Čas a časové pásma (zákaz karty)
//! Funkcia pracuje **výhradne s UTC kalendárnym dátumom** ([`Date`] je dátum
//! bez času a bez časového pásma). Nikde sa neprevádza medzi lokálnym a UTC
//! časom — taký prevod by výsledok viazal na pásmo uzla a narušil
//! determinizmus. Ak rez 2+ bude potrebovať čas, **polnoc termínu je polnoc
//! UTC**; test `daily_prechadza_polnocou_na_dalsi_den` drží, že termín
//! prechádzajúci na ďalší deň je čistý kalendárny posun bez systémových hodín.
//!
//! # Sémantika
//! - Výsledok je **ostro za referenčným dátumom** — referenčný dátum sám nie je
//!   termínom (plán generujeme „od ďalšieho“).
//! - `Monthly { day_of_month }`: deň je ukotvený v zadaní; v kratšom mesiaci sa
//!   **posúva na posledný deň mesiaca** (31. → 30.4., 29.2. → 28.2. v
//!   neprestupnom roku). Posun v jednom mesiaci **neposúva zadanie** — ďalší
//!   mesiac znova cieľuje ukotvený deň.
//! - `Yearly { month, day }`: rovnaké pravidlo po rokoch. `29.2.` je platné
//!   zadanie (v neprestupnom roku sa clampuje na 28.2.), `30.2.`/`31.2.`
//!   neexistujú nikdy → chyba.
//! - Prestupný rok: proleptický gregoriánsky kalendár — `2024` prestupný,
//!   `2025` nie, `2100` nie (deliteľné 100, nie 400). Testované.
//! - `count` je viazaný stropom [`MAX_OCCURRENCES`]; nula aj nadstrop sú
//!   **chyba**, nie tichý prázdny/rezaný výsledok.
//! - Rok mimo `0..=9999` (rozsah prísneho ISO formátu [`Date::from_iso`]) je
//!   [`ScheduleError::OutOfRange`], nikdy tichý pretečenie.
//!
//! Vstup aj výstup sú hodnoty (`Copy`, vlastnený `Vec`) — žiadne mutácie,
//! žiadny prístup k stenu hodín, žiadny I/O.

use core::fmt;

use crate::rate::{days_in_month, Date};

/// Horný strop dĺžky zoznamu termínov (karta WI 59: strop otestuj).
pub const MAX_OCCURRENCES: usize = 500;

/// Deň v týždni pre `Weekly` — typ namiesto magického čísla, aby
/// „zvolený deň“ nemohol byť nezmysel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Weekday {
    Monday,
    Tuesday,
    Wednesday,
    Thursday,
    Friday,
    Saturday,
    Sunday,
}

impl Weekday {
    /// Interné poradie: 0 = pondelok … 6 = nedeľa.
    const fn index(self) -> i64 {
        match self {
            Self::Monday => 0,
            Self::Tuesday => 1,
            Self::Wednesday => 2,
            Self::Thursday => 3,
            Self::Friday => 4,
            Self::Saturday => 5,
            Self::Sunday => 6,
        }
    }

    /// Normalizuje ľubovoľné celé číslo na deň (mod 7).
    const fn from_index(index: i64) -> Self {
        match index.rem_euclid(7) {
            0 => Self::Monday,
            1 => Self::Tuesday,
            2 => Self::Wednesday,
            3 => Self::Thursday,
            4 => Self::Friday,
            5 => Self::Saturday,
            _ => Self::Sunday,
        }
    }
}

/// Zadanie frekvencie plánovanej transakcie (karta: daily / weekly na zvolený
/// deň / monthly na zvolený deň mesiaca / ročne na mesiac+deň).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Frequency {
    /// Každý deň.
    Daily,
    /// Každý týždeň na zvolený deň.
    Weekly(Weekday),
    /// Každý mesiac na zvolený deň mesiaca (1..=31); kratšie mesiace sa
    /// clampujú na svoj posledný deň.
    Monthly { day_of_month: u8 },
    /// Každý rok na zvolený mesiac a deň; 29.2. sa v neprestupnom roku
    /// clampuje na 28.2.
    Yearly { month: u8, day: u8 },
}

/// Chyby zadania — nezmyselný vstup sa ohlasuje chybou, nie tichým prázdny
/// výsledkom (karta WI 59).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScheduleError {
    /// Počet termínov musí byť `1..=MAX_OCCURRENCES`. Nula je nezmyselné
    /// zadanie a nadstrop je strop — oboje chyba, nie prázdny/rezaný zoznam.
    InvalidCount { got: usize, max: usize },
    /// `day_of_month` musí byť 1..=31 (0 a 32+ sú nezmysel).
    InvalidDayOfMonth { got: u8 },
    /// `month` musí byť 1..=12.
    InvalidMonth { got: u8 },
    /// Deň sa v danom mesiaci **neexistuje nikdy**: 29.2. je platné zadanie
    /// (clampuje sa), 30.2./31.2. a deň 0 sú nezmysly.
    InvalidDayInMonth { month: u8, day: u8 },
    /// Vygenerovaný dátum by opustil podporovaný rozsah (rok `0..=9999`,
    /// prísny ISO formát `YYYY-MM-DD`). Radšej chyba, ako tichý pretečenie.
    OutOfRange { year: i64 },
}

impl fmt::Display for ScheduleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidCount { got, max } => {
                write!(f, "neplatný počet termínov: {got} (povolené 1..={max})")
            }
            Self::InvalidDayOfMonth { got } => {
                write!(f, "neplatný deň v mesiaci: {got} (povolené 1..=31)")
            }
            Self::InvalidMonth { got } => write!(f, "neplatný mesiac: {got} (povolené 1..=12)"),
            Self::InvalidDayInMonth { month, day } => {
                write!(f, "deň {day} sa v mesiaci {month:02} nevyskytuje nikdy")
            }
            Self::OutOfRange { year } => {
                write!(f, "vygenerovaný rok {year} je mimo podporovaný rozsah 0..=9999")
            }
        }
    }
}

impl std::error::Error for ScheduleError {}

/// Vráti **usporiadaný zoznam ďalších `count` termínov** frekvencie
/// `frequency` po referenčnom dátume `reference`.
///
/// - Výsledok je ostro rastúci a **ostro za** `reference`.
/// - Čistá funkcia: bez systémových hodín, bez I/O, bez mutácií vstupu.
/// - Všetky dátumy sú UTC kalendárne dátumy; žiadna konverzia z lokálneho
///   pásma (zakázané kartou).
///
/// Chyba nastane skôr, než niečo vrátime — výsledok je buď celý zoznam,
/// alebo nič (žiadne polovičaté čiastočné generovanie).
pub fn next_occurrences(
    reference: Date,
    frequency: Frequency,
    count: usize,
) -> Result<Vec<Date>, ScheduleError> {
    if count == 0 || count > MAX_OCCURRENCES {
        return Err(ScheduleError::InvalidCount {
            got: count,
            max: MAX_OCCURRENCES,
        });
    }
    validate(&frequency)?;

    let base = ordinal_of(reference);
    let mut out = Vec::with_capacity(count);

    match frequency {
        Frequency::Daily => {
            for k in 1..=count as i64 {
                out.push(date_from_ordinal(base + k)?);
            }
        }
        Frequency::Weekly(weekday) => {
            let delta = days_until_weekday(reference, weekday); // 1..=7
            for k in 0..count as i64 {
                out.push(date_from_ordinal(base + delta + 7 * k)?);
            }
        }
        Frequency::Monthly { day_of_month } => {
            // Index mesiaca: rok*12 + (mesiac-1). Iterujeme po mesiacoch;
            // deň sa v každom mesiaci clampuje nezávisle (posun neposúva zadanie).
            let mut mi = i64::from(reference.year) * 12 + i64::from(reference.month) - 1;
            loop {
                let candidate = clamped_in_month(mi, day_of_month)?;
                if ordinal_of(candidate) > base {
                    break;
                }
                mi += 1;
            }
            for _ in 0..count {
                out.push(clamped_in_month(mi, day_of_month)?);
                mi += 1;
            }
        }
        Frequency::Yearly { month, day } => {
            let mut year = i64::from(reference.year);
            loop {
                let candidate = yearly_in_year(year, month, day)?;
                if ordinal_of(candidate) > base {
                    break;
                }
                year += 1;
            }
            for _ in 0..count {
                out.push(yearly_in_year(year, month, day)?);
                year += 1;
            }
        }
    }
    Ok(out)
}

/// Deň v týždni kalendárneho dátumu (proleptický gregoriánsky). Deterministické
/// odvodenie z ordinálneho dňa — 1970-01-01 (ordinál 0) bol štvrtok, žiadne hodiny.
#[must_use]
pub fn weekday_of(date: Date) -> Weekday {
    Weekday::from_index(ordinal_of(date) + 3)
}

/// Kalendárny posun o `days` dní (môže byť záporný) — tá istá čistá aritmetika
/// ako pri generovaní, žiadne systémové hodiny. Scheduler rezu 3 (WI 59) ňou
/// skladá horizont: `until = add_days(reference, horizon_days)`. Rok mimo
/// `0..=9999` je [`ScheduleError::OutOfRange`], nikdy tichý pretečenie.
pub fn add_days(reference: Date, days: i64) -> Result<Date, ScheduleError> {
    date_from_ordinal(ordinal_of(reference) + days)
}

// ---------------------------------------------------------------------------
// Validácia zadania
// ---------------------------------------------------------------------------

fn validate(frequency: &Frequency) -> Result<(), ScheduleError> {
    match *frequency {
        Frequency::Daily | Frequency::Weekly(_) => Ok(()),
        Frequency::Monthly { day_of_month } => {
            if day_of_month == 0 || day_of_month > 31 {
                Err(ScheduleError::InvalidDayOfMonth { got: day_of_month })
            } else {
                Ok(())
            }
        }
        Frequency::Yearly { month, day } => {
            if month == 0 || month > 12 {
                return Err(ScheduleError::InvalidMonth { got: month });
            }
            // 29.2. je platné zadanie (v neprestupnom sa clampuje na 28.2.);
            // 30.2./31.2. neexistujú nikdy a deň 0 je nezmysel.
            let max_day = if month == 2 { 29 } else { 31 };
            if day == 0 || day > max_day {
                return Err(ScheduleError::InvalidDayInMonth { month, day });
            }
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// Kalendárna aritmetika — čistá, bez hodín a časových pásiem
// ---------------------------------------------------------------------------

/// Počet dní od 1970-01-01 (proleptický gregoriánsky kalendár, algoritmus
/// Howarda Hinnanta). Iba celočíselná aritmetika — žiadny systémový čas.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400; // 0..=399
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1; // 0..=365
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // 0..=146096
    era * 146097 + doe - 719468
}

/// Inverzná funkcia k [`days_from_civil`]: ordinálny deň → (rok, mesiac, deň).
/// Mesiac je vždy 1..=12 a deň 1..=31 (z konštrukcie algoritmu).
fn civil_from_days(z0: i64) -> (i64, i64, i64) {
    let z = z0 + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097; // 0..=146096
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365; // 0..=399
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // 0..=365
    let mp = (5 * doy + 2) / 153; // 0..=11
    let d = doy - (153 * mp + 2) / 5 + 1; // 1..=31
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // 1..=12
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn ordinal_of(date: Date) -> i64 {
    days_from_civil(
        i64::from(date.year),
        i64::from(date.month),
        i64::from(date.day),
    )
}

/// Kontrola rozsahu roku: generovanie pracuje v rozsahu prísneho ISO formátu
/// `YYYY-MM-DD` ([`Date::from_iso`] akceptuje práve 4 číslice roka).
fn check_year(year: i64) -> Result<i32, ScheduleError> {
    if !(0..=9999).contains(&year) {
        return Err(ScheduleError::OutOfRange { year });
    }
    i32::try_from(year).map_err(|_| ScheduleError::OutOfRange { year })
}

fn date_from_ordinal(ord: i64) -> Result<Date, ScheduleError> {
    let (y, m, d) = civil_from_days(ord);
    let year = check_year(y)?;
    // `civil_from_days` vráti mesiac 1..=12 a deň 1..=31 z konštrukcie,
    // preto tieto zúženia nemôžu zlyhať; `Date::new` to overí znova.
    let month = u8::try_from(m).map_err(|_| ScheduleError::OutOfRange { year: y })?;
    let day = u8::try_from(d).map_err(|_| ScheduleError::OutOfRange { year: y })?;
    Date::new(year, month, day).map_err(|_| ScheduleError::OutOfRange { year: i64::from(year) })
}

/// Dátum v `month_index`-tom mesiaci (0 = rok 0, január) s dňom
/// `day_of_month` **clamped na posledný deň mesiaca** — definované správanie
/// karty pre 31. v 30-dennom mesiaci aj 29.2. v neprestupnom roku.
fn clamped_in_month(month_index: i64, day_of_month: u8) -> Result<Date, ScheduleError> {
    let year = check_year(month_index.div_euclid(12))?;
    // rem_euclid(12) je 0..=11, +1 → 1..=12, vždy sa zmestí do u8.
    let month = u8::try_from(month_index.rem_euclid(12) + 1)
        .map_err(|_| ScheduleError::OutOfRange { year: i64::from(year) })?;
    let day = day_of_month.min(days_in_month(year, month));
    Date::new(year, month, day).map_err(|_| ScheduleError::OutOfRange { year: i64::from(year) })
}

/// Dátum `month.day` v danom roku s rovnakým clampom (29.2. → 28.2.
/// v neprestupnom roku).
fn yearly_in_year(year: i64, month: u8, day: u8) -> Result<Date, ScheduleError> {
    let year32 = check_year(year)?;
    let clamped = day.min(days_in_month(year32, month));
    Date::new(year32, month, clamped).map_err(|_| ScheduleError::OutOfRange { year })
}

/// Počet dní od referenčného dátumu do najbližšieho `weekday` **ostro za ním**:
/// 1..=7 (ak je referenčný dátum sám ten deň, ďalší je o 7 dní).
fn days_until_weekday(reference: Date, weekday: Weekday) -> i64 {
    let current = ordinal_of(reference) + 3; // index dňa v týždni (Mon = 0)
    let delta = (weekday.index() - current).rem_euclid(7);
    if delta == 0 {
        7
    } else {
        delta
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Date {
        Date::from_iso(s).expect("platný ISO dátum")
    }

    fn iso(dates: &[Date]) -> Vec<String> {
        dates.iter().map(Date::to_iso).collect()
    }

    #[test]
    fn daily_postupuje_po_dnoch() {
        let got = next_occurrences(d("2025-03-30"), Frequency::Daily, 3).unwrap();
        assert_eq!(iso(&got), ["2025-03-31", "2025-04-01", "2025-04-02"]);
    }

    /// Prechod polnocou: funkcia nemá hodiny — „polnoc“ je hranica
    /// kalendárnych dní a termín padne na ďalší **UTC** deň. Žiadna lokálna
    /// časová zóna tu nevstúpi (zakázané kartou).
    #[test]
    fn daily_prechadza_polnocou_na_dalsi_den() {
        let got = next_occurrences(d("2025-12-31"), Frequency::Daily, 2).unwrap();
        assert_eq!(iso(&got), ["2026-01-01", "2026-01-02"]);
        // prechod februárom v prestupnom roku
        let got = next_occurrences(d("2024-02-28"), Frequency::Daily, 2).unwrap();
        assert_eq!(iso(&got), ["2024-02-29", "2024-03-01"]);
    }

    /// Tyždenný termín: padne presne na zvolený deň a prechádza koncom mesiaca.
    #[test]
    fn weekly_zvoli_den_a_prechadza_koncom_mesiaca() {
        // 2025-01-25 je sobota → ďalšie pondelky: 27.1., 3.2. (cez koniec
        // mesiaca), 10.2.
        let got = next_occurrences(
            d("2025-01-25"),
            Frequency::Weekly(Weekday::Monday),
            3,
        )
        .unwrap();
        assert_eq!(iso(&got), ["2025-01-27", "2025-02-03", "2025-02-10"]);
        for x in &got {
            assert_eq!(weekday_of(*x), Weekday::Monday);
        }
        // referenčný dátum je sám pondelok → ostro za ním = +7 dní
        let got = next_occurrences(d("2025-01-27"), Frequency::Weekly(Weekday::Monday), 1).unwrap();
        assert_eq!(iso(&got), ["2025-02-03"]);
    }

    #[test]
    fn weekday_of_sedi_na_znamych_datoch() {
        assert_eq!(weekday_of(d("1970-01-01")), Weekday::Thursday);
        assert_eq!(weekday_of(d("2000-01-01")), Weekday::Saturday);
        assert_eq!(weekday_of(d("2024-02-29")), Weekday::Thursday);
        assert_eq!(weekday_of(d("2025-01-01")), Weekday::Wednesday);
    }

    /// Mesačný termín na 31.: v 30-dennom mesiaci sa posúva na posledný deň
    /// (apríl → 30.4.), vo februári na 28.2.; ďalší mesiac znova cieľuje 31.
    /// — posun neposúva zadanie.
    #[test]
    fn monthly_na_31_posun_na_posledny_den_kratseho_mesiaca() {
        let got = next_occurrences(d("2025-01-01"), Frequency::Monthly { day_of_month: 31 }, 5)
            .unwrap();
        assert_eq!(
            iso(&got),
            [
                "2025-01-31",
                "2025-02-28",
                "2025-03-31",
                "2025-04-30",
                "2025-05-31",
            ]
        );
    }

    /// 29.2. v prestupnom roku 2024 existuje ako termín.
    #[test]
    fn monthly_29_februara_v_prestupnom_2024() {
        let got = next_occurrences(d("2024-01-15"), Frequency::Monthly { day_of_month: 29 }, 3)
            .unwrap();
        assert_eq!(iso(&got), ["2024-01-29", "2024-02-29", "2024-03-29"]);
    }

    /// Definované správanie karty: 29.2. v neprestupnom roku = posun na
    /// posledný deň februára. 2025 nie je prestupný, 2100 tiež nie
    /// (deliteľné 100, nie 400) — stráž pravidla `rok%4 && (rok%100 || rok%400)`.
    #[test]
    fn monthly_29_februara_2025_a_2100_sa_posuva_na_28() {
        let got = next_occurrences(d("2025-02-01"), Frequency::Monthly { day_of_month: 29 }, 1)
            .unwrap();
        assert_eq!(iso(&got), ["2025-02-28"]);
        let got = next_occurrences(d("2100-02-01"), Frequency::Monthly { day_of_month: 29 }, 1)
            .unwrap();
        assert_eq!(iso(&got), ["2100-02-28"]);
        // 2000 je prestupný (deliteľné 400) — protistrana pravidla
        let got = next_occurrences(d("2000-02-01"), Frequency::Monthly { day_of_month: 29 }, 1)
            .unwrap();
        assert_eq!(iso(&got), ["2000-02-29"]);
    }

    /// Ročne na 29.2.: 2024 termín, 2025/2026/2027 clamp na 28.2.
    #[test]
    fn yearly_na_29_februar_strieda_prestupne_a_clampuje() {
        let got = next_occurrences(d("2023-06-01"), Frequency::Yearly { month: 2, day: 29 }, 4)
            .unwrap();
        assert_eq!(
            iso(&got),
            ["2024-02-29", "2025-02-28", "2026-02-28", "2027-02-28"]
        );
    }

    /// Ročný termín sa posúva rovnako aj pri 31.12. → ďalší rok.
    #[test]
    fn yearly_na_31_december_prechadza_rokom() {
        let got = next_occurrences(d("2024-12-15"), Frequency::Yearly { month: 12, day: 31 }, 2)
            .unwrap();
        assert_eq!(iso(&got), ["2024-12-31", "2025-12-31"]);
    }

    /// Výsledok je **ostro za** referenčným dátumom: ak referencia sama
    /// padá na termín, generujeme od ďalšieho.
    #[test]
    fn vysledok_je_ostro_za_referencnym_datom() {
        let got = next_occurrences(d("2025-01-31"), Frequency::Monthly { day_of_month: 31 }, 1)
            .unwrap();
        assert_eq!(iso(&got), ["2025-02-28"]);
        let got = next_occurrences(d("2025-06-10"), Frequency::Daily, 1).unwrap();
        assert_eq!(iso(&got), ["2025-06-11"]);
    }

    /// Strop zoznamu: 500 je ešte platných, 501 je chyba (nie rezaný zoznam).
    #[test]
    fn strop_zoznamu_500() {
        let got = next_occurrences(d("2025-01-01"), Frequency::Daily, MAX_OCCURRENCES).unwrap();
        assert_eq!(got.len(), MAX_OCCURRENCES);
        assert_eq!(got.first().copied(), Some(d("2025-01-02")));
        assert_eq!(got.last().copied(), Some(d("2026-05-16")));
        let err = next_occurrences(d("2025-01-01"), Frequency::Daily, MAX_OCCURRENCES + 1);
        assert_eq!(
            err,
            Err(ScheduleError::InvalidCount {
                got: MAX_OCCURRENCES + 1,
                max: MAX_OCCURRENCES,
            })
        );
    }

    /// Prázdny/nezmyselný vstup ⇒ chyba, nie tichý prázdny výsledok (karta).
    #[test]
    fn nulovy_pocet_a_nezmyselne_zadanie_su_chyba() {
        assert_eq!(
            next_occurrences(d("2025-01-01"), Frequency::Daily, 0),
            Err(ScheduleError::InvalidCount {
                got: 0,
                max: MAX_OCCURRENCES,
            })
        );
        assert_eq!(
            next_occurrences(d("2025-01-01"), Frequency::Monthly { day_of_month: 0 }, 3),
            Err(ScheduleError::InvalidDayOfMonth { got: 0 })
        );
        assert_eq!(
            next_occurrences(d("2025-01-01"), Frequency::Monthly { day_of_month: 32 }, 3),
            Err(ScheduleError::InvalidDayOfMonth { got: 32 })
        );
        assert_eq!(
            next_occurrences(d("2025-01-01"), Frequency::Yearly { month: 13, day: 1 }, 3),
            Err(ScheduleError::InvalidMonth { got: 13 })
        );
        assert_eq!(
            next_occurrences(d("2025-01-01"), Frequency::Yearly { month: 2, day: 30 }, 3),
            Err(ScheduleError::InvalidDayInMonth { month: 2, day: 30 })
        );
        assert_eq!(
            next_occurrences(d("2025-01-01"), Frequency::Yearly { month: 2, day: 0 }, 3),
            Err(ScheduleError::InvalidDayInMonth { month: 2, day: 0 })
        );
    }

    /// Rok mimo rozsah ⇒ chyba, nie tichý pretečenie.
    #[test]
    fn rok_mimo_9999_sie_chyba_nie_pretecenie() {
        assert!(matches!(
            next_occurrences(d("9999-12-31"), Frequency::Daily, 2),
            Err(ScheduleError::OutOfRange { year: 10000 })
        ));
        assert!(matches!(
            next_occurrences(d("9999-12-01"), Frequency::Monthly { day_of_month: 15 }, 2),
            Err(ScheduleError::OutOfRange { year: 10000 })
        ));
        assert!(matches!(
            next_occurrences(d("9999-06-01"), Frequency::Yearly { month: 6, day: 15 }, 2),
            Err(ScheduleError::OutOfRange { year: 10000 })
        ));
    }

    /// Všetky frekvencie: výsledok je usporiadaný, ostro rastúci a celý
    /// ostro za referenciou.
    #[test]
    fn vsetky_frekvencie_vracaju_ostro_rastuci_zoznam() {
        let reference = d("2024-01-31");
        for freq in [
            Frequency::Daily,
            Frequency::Weekly(Weekday::Sunday),
            Frequency::Monthly { day_of_month: 31 },
            Frequency::Yearly { month: 2, day: 29 },
        ] {
            let got = next_occurrences(reference, freq, 40).unwrap();
            assert_eq!(got.len(), 40, "freq {freq:?}");
            for w in got.windows(2) {
                assert!(w[0] < w[1], "ostro rastúci zoznam, freq {freq:?}");
            }
            assert!(got.iter().all(|x| *x > reference), "freq {freq:?}");
        }
    }
}
