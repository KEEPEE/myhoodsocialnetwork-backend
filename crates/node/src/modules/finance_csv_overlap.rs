#![cfg(feature = "module-finance")]
//! **MYHSN-102-dup / karta 570:** informačný report `period_overlap` pri CSV
//! importe — detekcia **prekrývajúceho sa obdobia výpisu**, keď sa text
//! riadkov posunul.
//!
//! # Prečo informačný a nie chyba (ani auto-skip)
//!
//! Meraný stav na `main` pred týmto rezom: CSV import už odhalí **identické**
//! riadky naprieč súbormi (rovnaký derivovaný `tx_id` → UNIQUE projekcie →
//! hlasný 409 `import_conflict_with_existing_data`, nič sa nezapíše) a
//! re-import toho istého súboru rieši marker `fin_applied_op`; OFX sa dedupuje
//! cez FITID (`already_in_book`). Chýbala ale detekcia **prekrývajúceho sa
//! obdobia**, keď text driftuje: banka výpis znova vydá, memo alebo
//! príjemca sa líši v pravopise → iný `duplicate_key` → iný `tx_id` →
//! duplikát prejde ticho.
//!
//! Report je **informačný** zámerne:
//!
//! * znovuvydaný výpis môže byť aj **legitímna korekcia** (banka opravila
//!   memo alebo premenovala príjemcu) — auto-skip by ticho zahodil korekciu,
//!   čo je presne ten druh ticha, ktorý tento rez odhaľuje;
//! * hlasná stráž ostáva kde je: **identické** riadky stráži UNIQUE
//!   projekcia a 409 `import_conflict_with_existing_data` (nič sa nezapíše),
//!   tento rez ju **nedotýka** a ani ju nenahradzuje;
//! * operator tak vidí **pred** importom (náhľad) aj **po ňom** (zápis), že
//!   importované obdobie prekrýva existujúce transakcie, a rozhodne sám.
//!
//! # Čo sa počíta (jedno pravidlo, dva volajúci)
//!
//! [`compute_period_overlap`] sa volá z **jedného miesta pre obe vetvy**
//! (D-37: žiadny druhý parser, druhé pravidlo): z náhľadovej routy
//! ([`super::finance_import_preview`]) a z CSV commitu
//! ([`super::finance_csv_import`]). Obe odpovede tak hovoria to isté o tom
//! istom súbore a tej istej knihe; commit počíta report **pred** zápisom,
//! takže popisuje stav knihy, s ktorým sa batch kríži.
//!
//! # Pravidlo uvoľnenej zhody (`relaxed_matches`)
//!
//! Uvoľnená zhoda = existujúca transakcia knihy s **rovnakým dátumom** a
//! **rovnakou sumou** (decimálna rovnosť po normalizácii na mierku 8 —
//! existujúce transakcie nesú sumy v mierkach svojich účtov, batch v
//! mierke cieľového účtu / defaultu náhľadu), kde sa **aspoň jedna**
//! identita z `duplicate_key` (príjemca, poznámka — case-insensitive)
//! **zhoduje** a aspoň jedna **lší**. `kind` menuje, čo sa líšilo:
//!
//! * `notes_diff` — príjemca súhlasí (case-insensitive), poznámka nie;
//! * `payee_diff` — poznámka súhlasí, príjemca nie;
//! * `both_diff` — líšia sa obe (banka prepísala aj príjemcu aj memo).
//!
//! Pár, kde sú **obe** identity rovnaké (case-insensitive), je **identický
//! riadok** — to je doména existujúcej 409 stráže (rovnaký `duplicate_key`
//! → rovnaký derivovaný `tx_id` → UNIQUE projekcia) a report ho sem
//! **nezapisuje**, aby to isté nezdvojoval dvakrát. Presné znenie karty
//! 570 doslovne znie „rovnaký dátum + suma + príjemca (case-insensitive),
//! ignoruj stĺpec memo"; testy karty (`payee_diff` pri driftujúcom
//! príjemcovi) však vyžadujú, aby drift príjemcu zhodu prežil — preto je
//! príjemca podmienkou (aspoň jedna identita súhlasí), nie povinnosťou.
//!
//! # Query disciplina
//!
//! **Jeden** SELECT pre existujúce transakcie v rozsahu dátumov batchu
//! (book-scoped, bez zámku koša), stret v pamäti — žiadne per-riadkové
//! dopyty. Stĺpce `date`/`amount`/`tx_id` kryje existujúci index
//! `fin_tx_list (book_id, date DESC, tx_id DESC)`; mierka sa číta z
//! `fin_account` v tom istom dopyte (JOIN), meno príjemcu z `fin_payee`
//! (LEFT JOIN — transakcia môže byť bez príjemcu).
//!
//! # Čo rez nerobí
//!
//! * nezapisuje nič (žiadny `fin.op`, žiadny INSERT) — report je čisté
//!   čítanie, náhľad ostáva „nič sa nezapisuje";
//! * nemení existujúce kódy chýb ani tvar odpovedí — `period_overlap` je
//!   **aditívne** pole odpovede náhľadu aj commitu;
//! * nedotýka sa OFX/QIF/.mmb ciest — report je réžiou CSV importu.

use rusqlite::Connection;
use serde_json::{json, Value};

use crate::api::ApiError;

use super::finance_csv::PreviewRow;

/// Maximálna mierka, na ktorú sa sumy normalizujú pred porovnaním.
/// Mierka účtu je 0..=8, mierka CSV 0..=4 (`MAX_CURRENCY_SCALE`); posun
/// `10^(8 − skala)` sa zmestí do i128 aj pri i64 max sume.
const NORMALIZE_SCALE: u32 = 8;

/// Jedna uvoľnená zhoda: riadok batchu a existujúca transakcia, ktoré sa
/// líšia aspoň v jednej identite `duplicate_key`.
#[derive(Debug)]
pub(crate) struct RelaxedMatch {
    /// Fyzické číslo riadku batchu (1-based, ako `PreviewRow::row_no`).
    pub row_no: usize,
    /// `tx_id` existujúcej transakcie, s ktorou sa riadok kríži.
    pub existing_tx_id: String,
    /// Čo sa líšilo: `notes_diff` | `payee_diff` | `both_diff`.
    pub kind: &'static str,
}

/// Report prekrývajúceho sa obdobia — aditívne pole `period_overlap`
/// odpovede náhľadu aj commitu CSV importu.
#[derive(Debug)]
pub(crate) struct PeriodOverlap {
    /// Začiatok rozsahu dátumov batchu (`YYYY-MM-DD`); `None` ak batch
    /// neobsahuje žiadny dátový riadok.
    pub from: Option<String>,
    /// Koniec rozsahu dátumov batchu (`YYYY-MM-DD`); `None` ako `from`.
    pub to: Option<String>,
    /// Počet existujúcich transakcií knihy v rozsahu `[from, to]`
    /// (bez zámku koša); 0 ak je batch prázdny alebo kniha v rozsahu
    /// prázdna.
    pub existing_in_range: usize,
    /// Uvoľnené zhody, v poradí riadkov batchu; v riadku poradie
    /// existujúcich transakcií podľa `(date, tx_id)`.
    pub matches: Vec<RelaxedMatch>,
}

impl PeriodOverlap {
    /// Drátový tvar poľa `period_overlap` — rovnaký v náhľade aj commite.
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "from": self.from,
            "to": self.to,
            "existing_in_range": self.existing_in_range,
            "relaxed_matches": self.matches.iter().map(|m| json!({
                "row_no": m.row_no,
                "existing_tx_id": m.existing_tx_id,
                "kind": m.kind,
            })).collect::<Vec<_>>(),
        })
    }
}

/// Existujúca transakcia v rozsahu — stĺpce jedného SELECTu.
struct ExistingTx {
    tx_id: String,
    date: String,
    /// Normalizovaná suma na mierku 8 (i128 kvôli posunu).
    amount_norm: i128,
    payee: String,
    note: String,
}

/// Rozsah dátumov batchu — minimum a maximum `YYYY-MM-DD` zo spracovateľných
/// riadkov. Prázdny batch → `(None, None)`.
fn batch_date_range(rows: &[PreviewRow]) -> (Option<String>, Option<String>) {
    let mut min: Option<(i64, u32, u32)> = None;
    let mut max: Option<(i64, u32, u32)> = None;
    for row in rows {
        let key = (row.year, row.month, row.day);
        if min.is_none_or(|m| key < m) {
            min = Some(key);
        }
        if max.is_none_or(|m| key > m) {
            max = Some(key);
        }
    }
    let fmt = |(y, m, d): (i64, u32, u32)| format!("{y:04}-{m:02}-{d:02}");
    (min.map(fmt), max.map(fmt))
}

/// Suma riadku batchu na normalizačnú mierku 8.
fn batch_amount_norm(amount_i64: i64, batch_scale: usize) -> i128 {
    let shift = NORMALIZE_SCALE.saturating_sub(batch_scale as u32);
    (amount_i64 as i128) * 10i128.pow(shift)
}

/// **Jediné pravidlo reportu (D-37):** jeden SELECT existujúcich transakcií
/// knihy v rozsahu `[from, to]` (book-scoped, bez zámku koša), stret v
/// pamäti. `batch_scale` je mierka, v ktorej batch niesol sumy (commit:
/// mierka cieľového účtu; náhľad: mierka nastavení — default 2).
///
/// Zlyhanie SQL je menovitá chyba `import_period_overlap_unreadable`
/// (interný text do logu, klientovi doménová veta — rovnaká doktrína ako
/// `import_account_unreadable`); informačný report nemá tichý fallback.
pub(crate) fn compute_period_overlap(
    conn: &Connection,
    book_id: &str,
    rows: &[PreviewRow],
    batch_scale: usize,
) -> Result<PeriodOverlap, ApiError> {
    let (from, to) = batch_date_range(rows);
    let (Some(from), Some(to)) = (from.as_deref(), to.as_deref()) else {
        // Prázdny batch — žiadny rozsah, nič sa nehľadá.
        return Ok(PeriodOverlap {
            from: None,
            to: None,
            existing_in_range: 0,
            matches: Vec::new(),
        });
    };

    // JEDEN dopyt: existujúce transakcie v rozsahu + ich mierka (JOIN
    // `fin_account`) + meno príjemcu (LEFT `fin_payee`, transakcia môže
    // byť bez príjemcu). Poradie `(date, tx_id)` drží deterministický
    // výstup reportu; index `fin_tx_list` ho kryje pre book-scoped čítanie.
    let mut stmt = conn
        .prepare(
            "SELECT t.tx_id, t.date, t.amount, a.currency_scale, \
                    COALESCE(p.name, ''), t.note \
             FROM fin_transaction t \
             JOIN fin_account a ON a.book_id = t.book_id AND a.account_id = t.account_id \
             LEFT JOIN fin_payee p ON p.book_id = t.book_id AND p.payee_id = t.payee_id \
             WHERE t.book_id = ?1 AND t.trashed_on IS NULL \
               AND t.date >= ?2 AND t.date <= ?3 \
             ORDER BY t.date, t.tx_id",
        )
        .map_err(overlap_unreadable)?;
    let existing: Vec<ExistingTx> = stmt
        .query_map([book_id, from, to], |r| {
            let amount: i64 = r.get(2)?;
            let scale: i64 = r.get(3)?;
            let shift = NORMALIZE_SCALE.saturating_sub(scale.max(0) as u32);
            Ok(ExistingTx {
                tx_id: r.get(0)?,
                date: r.get(1)?,
                amount_norm: (amount as i128) * 10i128.pow(shift),
                payee: r.get(4)?,
                note: r.get(5)?,
            })
        })
        .map_err(overlap_unreadable)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(overlap_unreadable)?;

    // Zostava v pamäti: (dátum, normalizovaná suma) → existujúce transakcie.
    use std::collections::HashMap;
    let mut index: HashMap<(String, i128), Vec<&ExistingTx>> = HashMap::new();
    for tx in &existing {
        index
            .entry((tx.date.clone(), tx.amount_norm))
            .or_default()
            .push(tx);
    }

    // Stret v pamäti — žiadne per-riadkové dopyty.
    let mut matches: Vec<RelaxedMatch> = Vec::new();
    for row in rows {
        let key = (
            format!("{:04}-{:02}-{:02}", row.year, row.month, row.day),
            batch_amount_norm(row.amount_i64, batch_scale),
        );
        let Some(candidates) = index.get(&key) else {
            continue;
        };
        let row_payee = row.payee.to_lowercase();
        let row_notes = row.notes.to_lowercase();
        for tx in candidates {
            let payee_eq = row_payee == tx.payee.to_lowercase();
            let notes_eq = row_notes == tx.note.to_lowercase();
            if payee_eq && notes_eq {
                // Identický riadok (rovnaký `duplicate_key`) — doména
                // existujúcej 409 stráže, report ho zdvojovať nemôže.
                continue;
            }
            let kind = match (payee_eq, notes_eq) {
                (true, false) => "notes_diff",
                (false, true) => "payee_diff",
                // (false, false) obe identity driftujú; (true, true)
                // sem už nedostihne (identita vyššie).
                _ => "both_diff",
            };
            matches.push(RelaxedMatch {
                row_no: row.row_no,
                existing_tx_id: tx.tx_id.clone(),
                kind,
            });
        }
    }

    Ok(PeriodOverlap {
        from: Some(from.to_string()),
        to: Some(to.to_string()),
        existing_in_range: existing.len(),
        matches,
    })
}

/// Menovitá chyba čítania reportu (D-64): interný SQL text do logu,
/// klientovi doménová veta (D-127).
fn overlap_unreadable(e: rusqlite::Error) -> ApiError {
    tracing::warn!(reason = %e, "csv import: čítanie prekrývajúceho obdobia zlyhalo");
    ApiError::coded(
        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
        "prekrývajúce sa obdobie sa nepodarilo prečítať",
        "import_period_overlap_unreadable",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(row_no: usize, y: i64, m: u32, d: u32, amount: i64, payee: &str, notes: &str) -> PreviewRow {
        PreviewRow {
            row_no,
            year: y,
            month: m,
            day: d,
            amount_i64: amount,
            category_path: Vec::new(),
            payee: payee.to_string(),
            notes: notes.to_string(),
            number: String::new(),
            tags: String::new(),
        }
    }

    #[test]
    fn batch_date_range_min_max() {
        let rows = vec![
            row(2, 2026, 1, 15, -100, "A", "x"),
            row(3, 2026, 1, 3, -200, "B", "y"),
            row(4, 2026, 2, 1, -300, "C", "z"),
        ];
        let (from, to) = batch_date_range(&rows);
        assert_eq!(from.as_deref(), Some("2026-01-03"));
        assert_eq!(to.as_deref(), Some("2026-02-01"));
    }

    #[test]
    fn batch_date_range_przdne() {
        let (from, to) = batch_date_range(&[]);
        assert!(from.is_none() && to.is_none());
    }

    #[test]
    fn normalizacia_sumy_na_mierku_8() {
        // -12,50 pri mierke 2 → -1250 * 10^6 = -1_250_000_000
        assert_eq!(batch_amount_norm(-1250, 2), -1250 * 10i128.pow(6));
        // rovnaká decimálna suma (-12,50) pri iných mierkach → rovný kľúč
        assert_eq!(batch_amount_norm(-1250, 2), batch_amount_norm(-1_250_000, 5));
        assert_eq!(batch_amount_norm(-1250, 2), batch_amount_norm(-1_250_000_000, 8));
    }
}