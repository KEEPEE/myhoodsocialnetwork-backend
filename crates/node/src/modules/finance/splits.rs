//! F18d rez 1 (MYHSN-79) — **rozdelenie transakcie** (split): migrácia V6,
//! tvar operácie, účetné uzatvorenie a perzistencia riadkov splitu.
//!
//! Split je **dcéra** transakcie: neexistuje bez nej, nema vlastny typ
//! operacie a nema vlastny zámok — ride na `txn_create`/`txn_update` a
//! dedí ich kontrolu D-43 (zámok výpisu) aj `expected_version`. Vlastný typ
//! operácie by znamenal druhú cestu, ako zmeniť transakciu, a dve miesta,
//! kde sa rozhoduje o zámku — presne chybu, ktorú rozcestník `gate_op`
//! vznikol preto, aby nemal.
//!
//! # Prečo samostatná tabuľka a nie stĺpec s JSON-om
//! 1. F18e (MYHSN-80) chce viazať štítok aj na **riadok splitu** — bez
//!    identity riadka (`split_id`) by sme formát perzistencie menili neskôr,
//! 2. súčet riadkov sa v SQL overí len nad stĺpcami, nie nad textom,
//! 3. JSON v stĺpci by bol druhá perzistencia tej istej veci — presný
//!    dôvod, prečo bol starý MR `!28` uzavretý.
//!
//! # D-68 / D-35: peniaze bez floatu
//! Sumy riadkov prichádzajú ako desatinný **text** a prevádzajú sa presne na
//! i64 minor units (`amount_to_minor` od brata `accounts`). Sčítanie je
//! `checked_add` — žiadne reálne číslo, žiadne zaoblenie, žiadne tiché
//! pretáčanie. Tento rez **nič nevracia na drôte** (perzistencia, nie REST),
//! preto tu nie sú ani `*_minor` odpovede, ani fixtures z `contracts/` (D-69)
//! — tie patria k rezu s REST.
//!
//! # Parita s doménou (rovnaké pravidlo, dve miesta — strážené testom)
//! Uzol je produkčný binárny výsledok a doména `crates/finance` je pri
//! `node` zámerne len dev-dependency (rozhodnutie F18c rez A: produkčný graf
//! sa pridaním domény nemení). Pravidlo uzatvorenia preto má uzol vlastné
//! ([`check_closure`]) a doména autoritatívne
//! (`finance::validate_split_closure`); test
//! `parita_uzol_vs_domena_split` nesmie dovolit, aby sa rozšli.
//!
//! # Clean-room
//! Kód Money Manager Ex sme nečítali (doc 1017 §5).

use rusqlite::{params, Connection};
use serde_json::Value;

use myhsn_core::modules::ModuleOpError;

use crate::modules::finance_amount::format_amount_client;
use crate::store::StoreError;

use super::accounts::amount_to_minor;
use super::{is_canonical_decimal, is_uuid};

// --- migrácia V6 ----------------------------------------------------------

/// **Migrácia V6 (MYHSN-79 / F18d rez 1):** riadky rozdelenia nad
/// existujúcou `fin_transaction` (V3). V1–V5 sú publikované a **nemenné**;
/// poradie verzií sa musí rovnať poradiu merge (D-62) — nižšia verzia
/// pridaná neskôr by sa `apply_module_migrations`-om ticho preskočila.
///
/// Prečo `amount` `INTEGER`: rovnako ako `fin_transaction.amount` — i64 v
/// najmenších jednotkách (D-35), `REAL` je zakázané.
///
/// Prečo `split_id` v primárnom kľúči a `seq` zvlášť: `split_id` je
/// identita riadka (F18e na ňu naviaže štítok), `seq` je **poradie** v
/// rozdelení. Kľúč `(book_id, tx_id, split_id)` drží identitu, unikátny
/// index na `(book_id, tx_id, seq)` stráž, že dva riadky nemôžu obsadiť
/// tú istú pozíciu, a čítanie `ORDER BY seq` ide po ňom — deterministické
/// zoradenie je súčasťou definície kontrolného súčtu.
///
/// `STRICT` je dedičstvo V3/V5: SQLite odmietne TEXT do INTEGER stĺpca,
/// takže chyba formátu praskne pri zápise, nie pri čítaní.
pub const MIGRATION_V6: &str = "
CREATE TABLE fin_tx_split (
    book_id     TEXT    NOT NULL,
    tx_id       TEXT    NOT NULL,
    split_id    TEXT    NOT NULL,
    seq         INTEGER NOT NULL,
    amount      INTEGER NOT NULL,
    category_id TEXT,
    payee_id    TEXT,
    note        TEXT    NOT NULL DEFAULT '',
    PRIMARY KEY (book_id, tx_id, split_id)
) STRICT;
CREATE UNIQUE INDEX fin_tx_split_seq ON fin_tx_split (book_id, tx_id, seq);
";

// --- tvar operácie (parse_op, bez prístupu k DB) --------------------------

/// Max znakov poznámky riadka — rovnaká hodnota ako poznámka transakcie
/// (F18c): dva rôzne stropy pre tú istú abecedu by boli prekvapením.
const MAX_SPLIT_NOTE_CHARS: usize = 500;

/// Validácia **tvaru** poľa `splits` — volá sa z `accounts::validate_shape`,
/// teda rovnako pre WS aj REST (D-37). Pravidlá závislé od stavu (súčet,
/// existencia) sú až v bráne.
///
/// `splits` chýba → bez rozdelenia. **Explicitný `null` je to isté čo
/// chýbajúce pole** — nerob so splitmi nič, nie je to zrušenie. `splits: []` →
/// **zrušenie** rozdelenia (transakcia sa vráti na jednu kategóriu/žiadnu).
/// `splits: [...]` → nahradenie; riadky musia mať tvar, duplicitný `split_id`
/// je chyba tvaru, lebo by sa stratil pri aplikácii.
pub fn validate_splits_shape(data: &Value) -> Result<(), ModuleOpError> {
    let rows = match data.get("splits") {
        None | Some(Value::Null) => return Ok(()),
        Some(Value::Array(a)) => a,
        Some(_) => {
            return Err(ModuleOpError::new("fin.op: data.splits musi byt pole riadkov"));
        }
    };
    let mut seen: Vec<&str> = Vec::with_capacity(rows.len());
    for row in rows {
        let obj = row
            .as_object()
            .ok_or_else(|| ModuleOpError::new("fin.op: riadok splitu musi byt objekt"))?;
        let split_id = obj
            .get("split_id")
            .and_then(Value::as_str)
            .ok_or_else(|| ModuleOpError::new("fin.op: split.split_id musi byt retazec"))?;
        if !is_uuid(split_id) {
            return Err(ModuleOpError::new(
                "fin.op: split.split_id musi byt UUID (lowercase)",
            ));
        }
        if seen.contains(&split_id) {
            return Err(ModuleOpError::new(format!(
                "split_id_duplicate: split_id {split_id} je v operácii dvakrát"
            )));
        }
        seen.push(split_id);
        match obj.get("amount") {
            Some(Value::String(s)) => {
                if !is_canonical_decimal(s) {
                    return Err(ModuleOpError::new(format!(
                        "fin.op: split.amount '{s}' nie je kanonicky desatiny text"
                    )));
                }
            }
            _ => {
                return Err(ModuleOpError::new(
                    "fin.op: split.amount musi byt retazec s desatinnou sumou",
                ));
            }
        }
        for key in ["category_id", "payee_id"] {
            if let Some(v) = obj.get(key) {
                if !(v.is_null() || v.as_str().is_some_and(is_uuid)) {
                    return Err(ModuleOpError::new(format!(
                        "fin.op: split.{key} musi byt UUID (lowercase) alebo null"
                    )));
                }
            }
        }
        if let Some(n) = obj.get("note") {
            let Some(n) = n.as_str() else {
                return Err(ModuleOpError::new("fin.op: split.note musi byt retazec"));
            };
            if n.chars().count() > MAX_SPLIT_NOTE_CHARS {
                return Err(ModuleOpError::new(format!(
                    "note_too_long: poznamka riadka splitu ma max {MAX_SPLIT_NOTE_CHARS} znakov"
                )));
            }
            if n.chars().any(|c| c.is_control() && c != '\n') {
                return Err(ModuleOpError::new(
                    "note_control_chars: poznamka riadka splitu nesmie obsahovat riadiace znaky okrem newline",
                ));
            }
        }
    }
    Ok(())
}

// --- prevod na minor units + uzatvorenie (brána, so stavom) ---------------

/// Riadok splitu po prevode: sumy už sú **i64 minor units**, žiadny text.
pub struct SplitRow {
    pub split_id: String,
    pub amount_minor: i64,
    pub category_id: Option<String>,
    pub payee_id: Option<String>,
    pub note: String,
}

/// Parsne a **presne** prevedie pole `splits` na riadky (škála účtu).
/// Volá sa z brány (kontrola) aj z aplikácie (zápis) — rovnaký prevod,
/// jedna pravda (D-37). `currency` (WI 332) slúži len klientskému zneniu
/// overflow vety z `amount_to_minor`; apply ju nedodáva (`None`).
pub fn parse_rows(
    data: &Value,
    scale: u8,
    currency: Option<&str>,
) -> Result<Vec<SplitRow>, ModuleOpError> {
    let rows = match data.get("splits") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(a)) => a.clone(),
        Some(_) => return Err(ModuleOpError::new("fin.op: data.splits musi byt pole riadkov")),
    };
    let mut out = Vec::with_capacity(rows.len());
    for row in &rows {
        let obj = row
            .as_object()
            .ok_or_else(|| ModuleOpError::new("fin.op: riadok splitu musi byt objekt"))?;
        let split_id = obj
            .get("split_id")
            .and_then(Value::as_str)
            .filter(|s| is_uuid(s))
            .ok_or_else(|| {
                ModuleOpError::new("fin.op: split.split_id musi byt UUID (lowercase)")
            })?;
        let amount = obj
            .get("amount")
            .and_then(Value::as_str)
            .ok_or_else(|| ModuleOpError::new("fin.op: split.amount musi byt retazec"))?;
        out.push(SplitRow {
            split_id: split_id.to_string(),
            amount_minor: amount_to_minor(amount, scale, currency)?,
            category_id: obj
                .get("category_id")
                .and_then(Value::as_str)
                .map(str::to_string),
            payee_id: obj.get("payee_id").and_then(Value::as_str).map(str::to_string),
            note: obj
                .get("note")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        });
    }
    Ok(out)
}

/// **Účetné uzatvorenie splitu** — dvojička doménového
/// `finance::validate_split_closure`. Kódy chýb sú identické
/// (`split_too_few`, `split_row_zero`, `split_sum_mismatch`,
/// `split_overflow`); test `parita_uzol_vs_domena_split` porovnáva rozhodnutia
/// oboch implementácií na batérii hraničných prípadov. Ak sa niekto rozhodne
/// pravidlo meniť, musí meniť **obe** miesta inak padne parita.
///
/// Pravidlá (doc 1018 §2.4, clean-room):
/// - aspoň dva riadky — jeden riadok je kategória, nie rozdelenie,
/// - nulový riadok je šum v dátach,
/// - záporný riadok je povolený (vrátená čiastka), pokiaľ celok sedí,
/// - súčet `checked_add` (i64, nikdy float) sa musí **rovnávať** sume.
pub fn check_closure(
    amount_minor: i64,
    row_amounts: &[i64],
    scale: usize,
    currency: Option<&str>,
) -> Result<(), ModuleOpError> {
    if row_amounts.len() < 2 {
        return Err(ModuleOpError::new(format!(
            "split_too_few: split potrebuje aspon 2 riadky, je ich {}",
            row_amounts.len()
        )));
    }
    let mut acc: i64 = 0;
    for r in row_amounts {
        if *r == 0 {
            return Err(ModuleOpError::new("split_row_zero: riadok splitu s nulovou sumou"));
        }
        acc = match acc.checked_add(*r) {
            Some(v) => v,
            None => return Err(ModuleOpError::new("split_overflow: pretizenie i64 (D-35)")),
        };
    }
    if acc != amount_minor {
        // **WI 332:** klient vidí sumy ako `40,00 EUR`, nie raw minor units —
        // obe čísla idú cez `format_amount_client`, teda cez to istý
        // formatter ako exporty (D-37). Kód `split_sum_mismatch:` ostáva
        // hlavičkou vety (D-127); parita s doménou pinuje **kód**, nie text.
        return Err(ModuleOpError::new(format!(
            "split_sum_mismatch: súčet riadkov {rows} nesedí so sumou {amount}",
            rows = format_amount_client(acc, scale, currency),
            amount = format_amount_client(amount_minor, scale, currency),
        )));
    }
    Ok(())
}

/// `splits` je v operácii **prítomný** (vrátane prázdneho poľa = zrušenie).
/// Chýbajúce pole **aj explicitný `null`** znamenajú „nerob so splitmi nič“ —
/// rozlíšenie je rovnaké ako pri `trashed_on` (F18c): prítomnosť je signál,
/// nie hodnota, a signálom je pole, nie kľúč v tele.
pub fn has_splits(data: &Value) -> bool {
    matches!(data.get("splits"), Some(Value::Array(_)))
}

// --- perzistencia ---------------------------------------------------------

/// Sumy uložených riadkov splitu (poradie `seq`) — pre kontrolu uzatvorenia,
/// keď operácia mení **len sumu** transakcie a nové riadky neposiela.
pub fn stored_amounts(
    conn: &Connection,
    book_id: &str,
    tx_id: &str,
) -> Result<Vec<i64>, ModuleOpError> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT amount FROM fin_tx_split WHERE book_id = ?1 AND tx_id = ?2 ORDER BY seq",
        )
        .map_err(|e| ModuleOpError::new(e.to_string()))?;
    let rows = stmt
        .query_map(params![book_id, tx_id], |r| r.get::<_, i64>(0))
        .map_err(|e| ModuleOpError::new(e.to_string()))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| ModuleOpError::new(e.to_string()))
}

/// Počet uložených riadkov (0 = transakcia nie je rozdelená).
pub fn stored_count(
    conn: &Connection,
    book_id: &str,
    tx_id: &str,
) -> Result<i64, ModuleOpError> {
    conn.query_row(
        "SELECT COUNT(*) FROM fin_tx_split WHERE book_id = ?1 AND tx_id = ?2",
        params![book_id, tx_id],
        |r| r.get::<_, i64>(0),
    )
    .map_err(|e| ModuleOpError::new(e.to_string()))
}

/// **Nahradenie** riadkov splitu: vymazať staré, vložiť nové v poradí `seq`
/// (1-based, poradie z operácie). Operácia je čistá funkcia logu (D-35):
/// poradie nesie operácia, nie čas ani hash-mapa, takže replay aj rebuild
/// dajú identický výsledok.
pub fn apply_rows(
    conn: &Connection,
    book_id: &str,
    tx_id: &str,
    rows: &[SplitRow],
) -> Result<(), StoreError> {
    conn.execute(
        "DELETE FROM fin_tx_split WHERE book_id = ?1 AND tx_id = ?2",
        params![book_id, tx_id],
    )?;
    for (i, row) in rows.iter().enumerate() {
        conn.execute(
            "INSERT INTO fin_tx_split (book_id, tx_id, split_id, seq, amount, category_id, \
                    payee_id, note) \
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
            params![
                book_id,
                tx_id,
                row.split_id,
                (i + 1) as i64,
                row.amount_minor,
                row.category_id,
                row.payee_id,
                row.note,
            ],
        )?;
    }
    Ok(())
}

// --- kontrolný súčet ------------------------------------------------------

/// Príspevok `fin_tx_split` do `book_checksum`. Radenie `ORDER BY seq` je
/// **definícia** (rovnako ako u bratov): bez neho by rebuild dal iný súčet
/// ako živá projekcia pri ľubovoľnom poradí riadkov v tabuľke.
pub fn checksum_feed(
    feed: &mut dyn FnMut(&str, &str, usize) -> Result<(), StoreError>,
) -> Result<(), StoreError> {
    feed(
        "fin_tx_split",
        "SELECT split_id, seq, amount, category_id, payee_id, note \
         FROM fin_tx_split WHERE book_id = ?1 ORDER BY seq",
        6,
    )
}
