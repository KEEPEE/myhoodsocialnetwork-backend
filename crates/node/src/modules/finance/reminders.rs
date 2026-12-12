//! **WI 274 (F20.6, D-156):** upomienky faktúr — nastavenie, detekcia,
//! text. **Doména + query vrstva bez odosielania.**
//!
//! # Odoslanie ZÁMERNE nie je zapojené (STOP nález, D-156)
//! Karta predpokladá „notifikáciu cez existujúci notifikačný systém uzla“.
//! Taký systém na `origin/main` **neexistuje** — doklady:
//! [`plans`](super::plans) hlavička: „**neexistuje žiadny notifikačný
//! hák**“, test `finance_wi59_plans::generovanie_prejde_bez_jakejkolvek_notifikacie`
//! („reze uzol **nemá žiadny notifikačný modul**“) a
//! `finance_wi59_rez3::scheduler_generuje_s_nulovymi_notifikacnymi_konzumentmi`.
//! `ChannelKind` pozná len `wall | chat | mixed | ledger`
//! ([`myhsn_core::channel::ChannelKind`]) — žiadny notifikačný kanál,
//! žiadna outbox tabuľa, žiadny transport. Karta výslovne zakazuje
//! stavať paralelný mechanizmus (nový kanál/transport/tabuľa/scheduler),
//! preto tento rez **ničo neposiela a nič nezapisuje**: je to celé
//! read-only. [`build_reminder`] vracia **čistú štruktúru**
//! ([`ReminderMessage`] — predmet + text), nie vedľajší efekt; keď
//! notifikačný modul vznikne, napojenie bude jedna funkcia nad
//! [`ReminderMessage`], nie prepis domény. Stráž
//! `wi274_notifikacni_konzumenti_su_nulovi` pinuje, že generovanie
//! upomienok nevytvorí kanál ani riadok okrem projekcie.
//!
//! # Druhý zdroj pravdy je zakázaný — aging patrí `payment_pairing`
//! Status aj kôš omeškania prichádzajú výhradne z
//! [`derive_pairing_status`] a [`aging_bucket`] (WI 270, `130!177`).
//! Tento modul **nemá** vlastnú kópiu pravidiel: kôš počíta
//! [`aging_bucket`] a záporné dni sú jeho hlasný kód
//! `aging_negative_days` — nie miestna derivácia.
//!
//! # Nastavenie: NOVÝ KĽÚČ v `fin_setting`, žiadna migrácia
//! `fin_setting` je tabuľa z `MIGRATION_V19` (WI 269, expenses.rs):
//! `book_id TEXT, key TEXT, value TEXT, PRIMARY KEY (book_id, key) STRICT`.
//! Upomienky ju rozširujú **aditívne o kľúče** (rovnaká konvencia
//! pomenovania ako `expense_approval.required_over`):
//! - `reminder.overdue_days` — prah: upomína sa len faktúra po lehote
//!   **nad** tento počet dní (hranica presne na prahu **nefires**;
//!   rovnaká strictly-greater konvencia ako `required_approvers_for`).
//!   Absencia kľúča → documented default [`DEFAULT_REMINDER_OVERDUE_DAYS`]
//!   = 7. Neplatná hodnota (nečíselná, nula, záporná, absurdne veľká
//!   nad [`MAX_REMINDER_DAYS`]) je hlasný kód `reminder_days_invalid`
//!   — nikdy tichý default na smeti (D-64, vzor `expense_policy_invalid`).
//! - `reminder.repeat_days` — opakovanie upomienky v dňach; absencia →
//!   [`DEFAULT_REMINDER_REPEAT_DAYS`] = 7; platí 0..=MAX (0 = denne).
//!   Záporný interval v čistej funkcii je hlasný `reminder_negative_interval`.
//!
//! **Žiadna nová migrácia, žiadna nová tabuľa, žiadny migračný text
//! (`MIGRATION_V…`),
//! žiadny bump `FIN_SCHEMA_VERSION` (namerané 19) /
//! `FIN_PROJECTION_VERSION` (14), žiadny prvok `OP_TYPES` (44).** Stráž
//! `wi274_ziadna_nova_migracia` to pinuje vrátane zdrojovej stráže, že
//! tento súbor neobsahuje migračnú konštantu ani `CREATE TABLE` mimo
//! `//!` riadkov.
//!
//! # Prečo len `issued` (pohľadávky)
//! Upomienka je **dunning dlžníkov** — pripomienka, že niekto dlhuje knihe.
//! `received` (záväzok) je dlh knihy sám voči sebe: poslať si upomienku
//! znamená upomínať samého seba, nie dlžníka. Zoznam dlžníkov rieši
//! protistrana záväzku a to je mimo F20.6. Detekcia preto číta len
//! `kind = 'issued'`.
//!
//! # `paid_sum` zo živých nôh `fin_payment_link` — oprava WI 281
//! Tabuľa nôh `fin_payment_link` je na maine **od `MIGRATION_V20`**
//! (WI 276, písomné OK M2 #3365). Keď vznikala WI 274, na maine ešte nebola
//! a query derivovalo status s `paid_sum = 0` — to bol **defekt, ktorý
//! WI 281 opravuje**: čiastočne uhradená pohľadávka sa tvárila ako nehradená
//! a plne uhradená sa stále upomínala ako dlh.
//! Súčet uhradeného dnes počítame z **živých** nôh (`trashed_on IS NULL`,
//! D-09) danej `invoice_id` — akumulácia v i128 cez [`sum_paid_minor`],
//! prekročenie i64 je hlasný kód `pairing_amount_overflow` (D-35: nikdy
//! `f64`, nikdy tichý clamp). Status derivuje [`derive_pairing_status`] —
//! **tá istá funkcia**, ktorou `payment_pairing` derivuje status pre svoje
//! vlastné čítania; main nesmie držať dve odpovede na tú istú otázku
//! (D-37). Filter `status != Paid` tak konečne platí: plne uhradená
//! faktúra zoznam opúšťa. Čiastočne uhradená zostáva a text píše
//! **zostatok** `total − paid` ([`OverdueInvoice::remaining_minor`]),
//! nie hrubú sumu. Nulová/súborná faktúra derivuje `Paid` (`0 >= total`)
//! a nie je čo upomínať — vypadáva cez filter statusu, nie cez samostatné
//! pravidlo.
//!
//! # Peniaze
//! `amount_minor` je i64 minor units (D-35); text upomienky píše sumu
//! ako celé číslo v najmenších jednotkách, nikdy `f64`.
//!
//! # Clean-room (D-104)
//! Kód Money Manager Ex sme nečítali.

use super::accounts::is_iso_date;
use super::payment_pairing::{
    aging_bucket, derive_pairing_status, sum_paid_minor, PairedLeg, PairingError, PairingStatus,
    CODE_AMOUNT_OVERFLOW,
};
use rusqlite::{params, Connection, OptionalExtension};

// --- kľúče a výchozie hodnoty (konvencia pomenovania z expenses.rs) --------

/// Prah v dňoch: upomína sa len omeškanie **nad** túto hodnotu.
pub const KEY_REMINDER_OVERDUE_DAYS: &str = "reminder.overdue_days";
/// Opakovanie upomienky tej istej faktúry v dňoch.
pub const KEY_REMINDER_REPEAT_DAYS: &str = "reminder.repeat_days";

/// Absencia kľúča je iný stav ako neplatná hodnota: tá tichý default
/// nikdy nedostane (D-64). 7 dní = štandardná dunning lehota.
pub const DEFAULT_REMINDER_OVERDUE_DAYS: i64 = 7;
/// Opakovanie po 7 dňoch; 0 znamená „každý deň“ (ďalšia upomienka najskoro
/// zajtra — pravidlo „dvakrát v ten istý deň nikdy“ platí aj tak).
pub const DEFAULT_REMINDER_REPEAT_DAYS: i64 = 7;

/// Absurdne veľká hodnota je smeti, nie nastavenie: prah nad 10 rokov
/// znamená, že faktúru nepomína nikdy, a to je sklepnutý prepis, nie
/// zámer. Nad tento strop je `reminder_days_invalid`.
pub const MAX_REMINDER_DAYS: i64 = 3650;

// --- menovité kódy odmietnutí ----------------------------------------------

/// Nečíselná / nulová / záporná / absurdne veľká hodnota kľúča
/// `fin_setting` (alebo záporný prah podaný priamo do dotazu). Nikdy
/// tichý default (D-64).
pub const CODE_REMINDER_DAYS_INVALID: &str = "reminder_days_invalid";
/// Záporný interval opakovania — upomienka nemôže mať záporný krok.
pub const CODE_REMINDER_NEGATIVE_INTERVAL: &str = "reminder_negative_interval";
/// Dát, ktorý nie je ISO `YYYY-MM-DD` — upomienka sa nedá spoľahlivo
/// načasovať, tiché preskočenie by klamalo (rovnaká logika ako
/// `aging_negative_days`: radšej hlasné „neviem“ ako fabrikovaný deň).
pub const CODE_REMINDER_DATE_INVALID: &str = "reminder_date_invalid";

/// Odmietnutie pravidla upomienok — tvar ako `PairingError` (D-64):
/// `code` je strojovo čitateľný menovitý kód, `message` začína tým istým
/// kódom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReminderError {
    pub code: &'static str,
    pub message: String,
}

/// Nastavenie upomienok knihy prečítané z `fin_setting`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReminderSetting {
    /// Dni po lehote, **nad** ktoré sa upomína (strictly greater).
    pub overdue_days: i64,
    /// Dni medzi dvoma upomienkami tej istej faktúry.
    pub repeat_days: i64,
}

// --- čitateľ nastavenia (vzor `policy_raw`, expenses.rs) -------------------

/// **Pravidlo jednej hodnoty dňa** — to isté číslo platí pri čítaní
/// ([`read_days_setting`]) aj pri **zápise** (`book_setting_set`, **WI 278**).
///
/// Rozsah nie je parameter volania: pred WI 278 ho volal len
/// `reminder_setting` a posielal `min` ako argument, teda **druhé miesto**,
/// kde sa rozsah zapisuje. Od WI 278 ho potrebuje aj validačná cesta a
/// rozsah musí mať jediného vlastníka — kľúč a jeho medze sú viazané tu,
/// v module, ktorý ich aj číta (D-37: jedno pravidlo, dve tváre).
///
/// Kód je `reminder_days_invalid` (nie nový kód): neplatná hodnota je tá
/// istá chyba, či si ju všimne čítanie alebo zápis.
pub fn parse_days_value(key: &str, value: &str) -> Result<i64, String> {
    let min = match key {
        KEY_REMINDER_OVERDUE_DAYS => 1,
        KEY_REMINDER_REPEAT_DAYS => 0,
        other => {
            return Err(format!(
                "{CODE_REMINDER_DAYS_INVALID}: kľúč '{other}' nie je kľúč upomienok \
                 (len {KEY_REMINDER_OVERDUE_DAYS} a {KEY_REMINDER_REPEAT_DAYS})"
            ))
        }
    };
    value
        .parse::<i64>()
        .ok()
        .filter(|n| *n >= min && *n <= MAX_REMINDER_DAYS)
        .ok_or_else(|| {
            format!(
                "{CODE_REMINDER_DAYS_INVALID}: kľúč {key} má hodnotu '{value}' — očakávam celé \
                 číslo {min}..={MAX_REMINDER_DAYS}; nečíselná, nulová, záporná ani absurdne \
                 veľká hodnota nedostane tichý default (D-64)"
            )
        })
}

/// Prečíta jeden kľúč a **parsuje hlasne**. Chyba je `String` s kódom —
/// brána z neho robí `ModuleOpError`, aplikácia `StoreError` (D-37:
/// jedno pravidlo, dve tváre tej istej správy).
fn read_days_setting(conn: &Connection, book_id: &str, key: &str, default: i64) -> Result<i64, String> {
    let raw = conn
        .query_row(
            "SELECT value FROM fin_setting WHERE book_id = ?1 AND key = ?2",
            params![book_id, key],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(|e| format!("{CODE_REMINDER_DAYS_INVALID}: {key}: {e}"))?;
    match raw {
        None => Ok(default),
        Some(v) => parse_days_value(key, &v),
    }
}

/// Prečíta nastavenie upomienok knihy. Absencia oboch kľúčov sú
/// documented defaults; neplatná hodnota ktoréhokoľvek je hlasná
/// `reminder_days_invalid`.
pub fn reminder_setting(conn: &Connection, book_id: &str) -> Result<ReminderSetting, String> {
    let overdue_days = read_days_setting(
        conn,
        book_id,
        KEY_REMINDER_OVERDUE_DAYS,
        DEFAULT_REMINDER_OVERDUE_DAYS,
    )?;
    let repeat_days = read_days_setting(
        conn,
        book_id,
        KEY_REMINDER_REPEAT_DAYS,
        DEFAULT_REMINDER_REPEAT_DAYS,
    )?;
    Ok(ReminderSetting {
        overdue_days,
        repeat_days,
    })
}

// --- kalendárna aritmetika (bez chrono: závislosť by bol nový dependency) --

/// Počet dní od 1970-01-01 (Howard Hinnant, `days_from_civil`). Presná
/// celočíselná aritmetika (D-35): žiadne sekundy, žiadne TZ, žiadne f64.
/// Formát overuje [`is_iso_date`] (accounts.rs) — kalendárna správnosť
/// (30. 2.) sa nekontroluje zámerné, rovnako ako tam: uzol uchováva deň
/// tak, ako ho priniesla operácia.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400; // [0, 399]
    let mp = if m > 2 { m - 3 } else { m + 9 }; // [0, 11]
    let doy = (153 * mp + 2) / 5 + d - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146097 + doe - 719468
}

/// ISO `YYYY-MM-DD` → dni od epochy; `None` = nie je ISO formát.
///
/// **WI 530:** `pub(super)`, nie privátne — aging faktúr
/// ([`super::rest_invoice_aging`]) počíta dni od splatnosti tou istou
/// kalendárnou aritmetikou (D-37: jedno pravidlo, jedna funkcia; druhá
/// kópia by sa raz rozšla, napr. na prestupný rok).
pub(super) fn date_days(s: &str) -> Option<i64> {
    if !is_iso_date(s) {
        return None;
    }
    let y: i64 = s[0..4].parse().ok()?;
    let m: i64 = s[5..7].parse().ok()?;
    let d: i64 = s[8..10].parse().ok()?;
    Some(days_from_civil(y, m, d))
}

// --- detekcia: faktúry po lehote NAD prah ----------------------------------

/// Jedna pohľadávka, ktorú treba upomínať. `status` a `bucket` nie sú
/// vlastné výpočty — sú to hodnoty z `payment_pairing` (jeden zdroj
/// pravdy, WI 270). `paid_minor` a `remaining_minor` počítame zo živých
/// nôh `fin_payment_link` (WI 281); status je derivácia z rovnakého
/// súčtu, akou ho derivuje `payment_pairing` — nie druhé pravidlo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverdueInvoice {
    pub invoice_id: String,
    pub number: String,
    /// **Hrubá** suma vrátane dane, i64 minor units (D-35). Dlžníkovi
    /// patrí `remaining_minor` — suma, o ktorú sa faktúra skrátila
    /// živými nohami, je `paid_minor`.
    pub amount_minor: i64,
    /// Súčet **živých** nôh (`trashed_on IS NULL`, D-09) tejto faktúry,
    /// i64 minor units; akumulácia v i128 cez [`sum_paid_minor`] (WI 281,
    /// prekročenie i64 je hlasný `pairing_amount_overflow`).
    pub paid_minor: i64,
    /// Skutočný dlh: `amount_minor − paid_minor` počítaný v i128 (WI 281).
    /// Text upomienky píše **toto** číslo, nie hrubú sumu — keby čiastočne
    /// uhradená faktúra dostávala sumu pred uhradením, upomienka by žiadala
    /// peniaze, ktoré už kniha dostala.
    pub remaining_minor: i64,
    pub currency: String,
    pub due_date: String,
    /// Kladné dni omeškania (`today − due_date`); nad prah, in tu nie je.
    pub days_overdue: i64,
    /// Derivácia [`derive_pairing_status`] so skutočným `paid_minor`
    /// (WI 281 — už nie s nulou z čias, keď V20 nebola na maine).
    pub status: PairingStatus,
    /// Kôš z [`aging_bucket`]: `0`/`1-30`/`31-60`/`61-90`/`91+`.
    pub bucket: &'static str,
}

/// Pohľadávky (`kind = 'issued'`) po lehote **nad** `overdue_days` dní.
///
/// Hranica: `days_overdue > overdue_days` — faktúra presne na prahu
/// **nie je** upomienkovaná (strictly greater, rovnaká konvencia ako
/// `required_approvers_for` vo WI 269 a `today > due_date` v
/// `derive_pairing_status`).
///
/// Vylúčené: `kind = 'received'` (záväzok — upomienka patrí dlžníkovi,
/// nie knihe sama sebe, viď hlavička), koš (`trashed_on IS NOT NULL`,
/// D-09), faktúra bez `due_date` (niet omeškania) a faktúry, ktoré
/// derivácia ohodnotí ako `Paid` — teda **plne uhradené živými nohami**
/// `fin_payment_link` (WI 281) a nulové/súborné doklady (`0 >= total`):
/// niet čo upomínať. `PartiallyPaid` prepustená je — zvyšok po lehote sa
/// dohaduje a text píše zostatok `total − paid`, nie hrubú sumu.
///
/// Záporný `overdue_days` je hlasný [`CODE_REMINDER_DAYS_INVALID`] aj
/// pri priamom volaní (nastavenie ho odmieta tiež — brána a query
/// hovoria ten istý kód).
pub fn overdue_invoices(
    conn: &Connection,
    book_id: &str,
    today: &str,
    overdue_days: i64,
) -> Result<Vec<OverdueInvoice>, String> {
    if overdue_days < 0 {
        return Err(format!(
            "{CODE_REMINDER_DAYS_INVALID}: prah {overdue_days} dní je záporný — mriežka \
             omeškania nemá záporný spodný slot (D-64)"
        ));
    }
    let today_days = date_days(today).ok_or_else(|| {
        format!("{CODE_REMINDER_DATE_INVALID}: 'today' '{today}' nie je ISO YYYY-MM-DD")
    })?;
    let mut stmt = conn
        .prepare(
            "SELECT invoice_id, number, amount_minor, currency, due_date
               FROM fin_invoice
              WHERE book_id = ?1 AND kind = 'issued' AND trashed_on IS NULL
                AND due_date IS NOT NULL
              ORDER BY due_date, number",
        )
        .map_err(|e| format!("reminder_query_failed: {e}"))?;
    // WI 281: nohy čítame z `fin_payment_link` (V20 je na maine od WI 276,
    // #3365). Parciálny index `fin_payment_link_invoice` je presne na tento
    // dotaz (book_id, invoice_id) WHERE trashed_on IS NULL.
    let mut leg_stmt = conn
        .prepare(
            "SELECT tx_id, link_id, amount_minor
               FROM fin_payment_link
              WHERE book_id = ?1 AND invoice_id = ?2 AND trashed_on IS NULL",
        )
        .map_err(|e| format!("reminder_query_failed: {e}"))?;
    let rows = stmt
        .query_map(params![book_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        })
        .map_err(|e| format!("reminder_query_failed: {e}"))?;
    let mut out: Vec<OverdueInvoice> = Vec::new();
    for row in rows {
        let (invoice_id, number, amount_minor, currency, due_date) =
            row.map_err(|e| format!("reminder_query_failed: {e}"))?;
        let due_days = date_days(&due_date).ok_or_else(|| {
            format!(
                "{CODE_REMINDER_DATE_INVALID}: due_date '{due_date}' faktúry {number} nie je \
                 ISO YYYY-MM-DD"
            )
        })?;
        let days_overdue = today_days - due_days;
        if days_overdue <= overdue_days {
            continue; // pod prahom aj presne na prahu
        }
        // WI 281: skutočný súčet uhradeného — živé nohy (`trashed_on IS
        // NULL`, D-09) tejto faktúry. Akumulácia v i128 cez `sum_paid_minor`
        // (D-35): prekročenie i64 je hlasný `pairing_amount_overflow`,
        // nikdy tichý wrap, nikdy f64, nikdy druhá kópia pravidla.
        let legs: Vec<PairedLeg> = leg_stmt
            .query_map(params![book_id, invoice_id], |r| {
                Ok(PairedLeg {
                    tx_id: r.get(0)?,
                    link_id: r.get(1)?,
                    amount_minor: r.get(2)?,
                })
            })
            .map_err(|e| format!("reminder_query_failed: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("reminder_query_failed: {e}"))?;
        let paid_minor = sum_paid_minor(&legs).map_err(|e| e.message)?;
        // Status derivuje tá istá funkcia ako čítania v `payment_pairing`
        // (D-37: main nesmie držať dve odpovede na tú istú otázku).
        let status = derive_pairing_status(amount_minor, paid_minor, Some(&due_date), today);
        if status == PairingStatus::Paid {
            // plne uhradená (WI 281) alebo nulová/súborná faktúra: niet čo
            // upomínať — vypadáva cez filter statusu, nie cez samostatné
            // pravidlo.
            continue;
        }
        // Zostatok = total − paid v i128 (D-35). Cez filter vyššie je
        // `paid < total`, takže stráž je nedosiahnuteľná — ale je hlasná:
        // keby niekedy praskla, je to programova chyba a nie dôvod na clamp.
        let remaining = i128::from(amount_minor) - i128::from(paid_minor);
        if remaining < 0 || remaining > i64::MAX as i128 {
            return Err(format!(
                "{CODE_AMOUNT_OVERFLOW}: zostatok faktury {number} je {remaining} — mimo i64 \
                 (total {amount_minor}, paid {paid_minor}); sčítanie v i64 by preteklo potichu \
                 (D-35)"
            ));
        }
        // days_overdue > prah >= 0 ⇒ kladné dni; `aging_bucket` tu nemôže
        // padnúť, ale jeho chybu mapujeme hlasne, nikdy neumlčiame —
        // keby niekedy padla, je to programova chyba a nie dôvod na ticho.
        let bucket = aging_bucket(days_overdue).map_err(|e| e.message)?;
        out.push(OverdueInvoice {
            invoice_id,
            number,
            amount_minor,
            paid_minor,
            remaining_minor: remaining as i64,
            currency,
            due_date,
            days_overdue,
            status,
            bucket,
        });
    }
    Ok(out)
}

// --- kedy upomienku poslať (čistá funkcia) ---------------------------------

/// Rozhodne, či dnes patrí upomienka jednej faktúry.
///
/// - `last_reminder == None` → `true` (prvá upomienka: nič ešte nebolo).
/// - `last_reminder == today` → **`false`**: dvakrát v ten istý deň
///   nikdy, aj pri intervale 0 (identita dní, nie reťazcová hra).
/// - `last_reminder` v budúcnosti (posun hodín) → `false`: budúca
///   upomienka nemôže odôvodniť novú.
/// - inak `true` práve vtedy, keď ubehlo **aspoň** `repeat_interval_days`
///   dní (interval 0 = denne).
///
/// Záporný interval je hlasný [`CODE_REMINDER_NEGATIVE_INTERVAL`] —
/// záporný krok by znamenal „upomínaj minulosť“, čo nie je nastavenie.
pub fn reminder_due(
    last_reminder: Option<&str>,
    repeat_interval_days: i64,
    today: &str,
) -> Result<bool, ReminderError> {
    if repeat_interval_days < 0 {
        return Err(ReminderError {
            code: CODE_REMINDER_NEGATIVE_INTERVAL,
            message: format!(
                "{CODE_REMINDER_NEGATIVE_INTERVAL}: interval {repeat_interval_days} dní je \
                 záporný — opakovanie upomienky nemá záporný krok"
            ),
        });
    }
    let today_days = date_days(today).ok_or_else(|| ReminderError {
        code: CODE_REMINDER_DATE_INVALID,
        message: format!(
            "{CODE_REMINDER_DATE_INVALID}: 'today' '{today}' nie je ISO YYYY-MM-DD"
        ),
    })?;
    let last = match last_reminder {
        None => return Ok(true),
        Some(l) => l,
    };
    let last_days = date_days(last).ok_or_else(|| ReminderError {
        code: CODE_REMINDER_DATE_INVALID,
        message: format!(
            "{CODE_REMINDER_DATE_INVALID}: 'last_reminder' '{last}' nie je ISO YYYY-MM-DD"
        ),
    })?;
    if last_days >= today_days {
        return Ok(false); // ten istý deň aj „budúca“ upomienka
    }
    Ok(today_days - last_days >= repeat_interval_days)
}

// --- text upomienky (čistý formatter) --------------------------------------

/// **Predmet + text** upomienky ako čistá štruktúra — nie vedľajší efekt.
/// Odoslanie nie je zapojené, lebo uzol notifikačný systém nemá (hlavička
/// modulu); keď vznikne, konzument dostane presne tento pár polí.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReminderMessage {
    /// Krátky predmet (napr. do predmetu e-mailu / nadpis notifikácie).
    pub subject: String,
    /// Text tela v slovenčine: číslo faktúry, suma v minor units,
    /// dni omeškania, kôš. Suma je **celé číslo minor units**, nikdy f64
    /// (D-35).
    pub text: String,
}

/// Postaví [`ReminderMessage`] pre jednu faktúru. Kôš nepočítame sami —
/// volá [`aging_bucket`] z `payment_pairing`, a preto záporné dni
/// dostanú **jeho** hlasný kód `aging_negative_days`
/// (`payment_pairing::CODE_AGING_NEGATIVE_DAYS`), nie kópiu pravidla
/// (WI 270 je autorita).
///
/// **`amount_minor` je zostatok dlhu, nie hrubá suma (WI 281):** karta
/// text slovo po slove nešpecifikuje, ale číslo, ktoré je skutočným
/// dlhom, je `total − paid` ([`OverdueInvoice::remaining_minor`]) —
/// upomienka, ktorá žiada sumu pred uhradením, by žiadala peniaze, ktoré
/// kniha už dostala. Pri neuhradené faktúre sú obe čísla identické,
/// preto voľba nemaže textové stráže WI 274.
pub fn build_reminder(
    number: &str,
    amount_minor: i64,
    currency: &str,
    days_overdue: i64,
) -> Result<ReminderMessage, PairingError> {
    let bucket = aging_bucket(days_overdue)?;
    Ok(ReminderMessage {
        subject: format!("Upomienka: faktúra {number} ({days_overdue} dní po lehote)"),
        text: format!(
            "Upomienka: faktúra {number} je po lehote {days_overdue} dní. \
             Suma: {amount_minor} minor units {currency}. Kôš omeškania: {bucket}. \
             Prosím, uhraďte alebo kontaktujte knihu."
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Kalendárna aritmetika bez chrono: dni medzi dvoma ISO dátumami.
    /// Pinované na známych hraniciach (prestupný rok, koniec mesiaca),
    /// lebo celá detekcia stojí na tejto funkcii.
    #[test]
    fn dni_medzi_datumami_sedia_na_zname_hranice() {
        assert_eq!(date_days("1970-01-01"), Some(0));
        assert_eq!(date_days("2026-03-01"), date_days("2026-02-28").map(|d| d + 1));
        // 2024 je prestupný: 29. 2. existuje ako deň.
        assert_eq!(
            date_days("2024-03-01").expect("ISO") - date_days("2024-02-28").expect("ISO"),
            2
        );
        assert_eq!(date_days("2026-01-31").expect("ISO") + 1, date_days("2026-02-01").expect("ISO"));
        assert_eq!(date_days("2026-2-31"), None); // nie YYYY-MM-DD
    }
}
