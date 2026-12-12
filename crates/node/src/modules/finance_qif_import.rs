#![cfg(feature = "module-finance")]
//! **WI 346 (F19e, G5d):** zápis QIF importu do knihy — `!Type:Bank`,
//! `!Type:Cash`, `!Type:CCard`, rozdelenia (`S`/`E`/`$`) a prevody
//! (`L[Názov účtu]`). **OFX (FITID) tu nie je** — ten je samostatné MR tej
//! istej karty; tento rez `finance_ofx` nedotýka.
//!
//! # Čo tento rez pridáva a čoho sa nedotýka
//!
//! `POST /m/finance/books/{b}/import/commit` prijal doteraz `.mmb` raw
//! bajtmi (WI 255) a CSV JSON obálkou (WI 345); QIF mal len náhľad
//! (WI 224/251). Tento rez rozširuje **tú istú routu** o QIF a **žiadnu novú
//! routu nepridáva** — `ROUTES`, `REST_RIGHTS` ani stráž
//! `m131_route_table_and_declared_rights_match_exactly` sa nemenia.
//!
//! Knižnica **nezapisuje sama**. Každá operácia ide cez
//! [`mmex_import::apply_plan`] — tou istou write-cestou ako `.mmb` aj CSV:
//! append do ledger kanála knihy → `parse_op` → `gate_op` → `apply_op` v
//! **jednej** SQLite transakcii, idempotencia cez deterministické `op_id` +
//! marker `fin_applied_op`, rollback pri akejkoľvek chybe, `batch_id` v `data`
//! každej operácie → `import/undo` (WI 300) funguje aj na QIF dávke. Tento
//! súbor neobsahuje ani jeden `INSERT` ani jedno `transactional`.
//!
//! # D-37: žiadny druhý parser, druhá suma, druhé pravidlo duplikátu
//!
//! QIF stroj je [`finance_qif::preview_qif`] a volá sa **priamo** — náhľad
//! aj zápis hovoria to isté o tom istom súbore (rovnaké rozhodnutie ako
//! WI 345 pre CSV). `parse_amount_i64` (i64 minor units, nikdy `f64`),
//! `decimal_from_minor` (kanonický text s presne mierkou účtu),
//! `derived_uuid` (deterministické UUID), `finance_csv::duplicate_key`
//! (identita záznamu), `transfer_link::link_id` (identita páru nôh),
//! rezervácia kategórie a príjemcu (`resolve_category` / `resolve_payee` z
//! CSV rezu) a mapa chýb `finance_import_commit::import_error` —
//! **všetko z jedného miesta**.
//!
//! # Obálka tela
//!
//! QIF potrebuje navyše **cieľový účet** (súbor ho neobsahuje) a voliteľné
//! nastavenie dátumu a desatinného znaku. Telom je preto tá istá JSON obálka
//! ako pri CSV (WI 345): `file` hex, `account_id`, `date_format`,
//! `decimal_sep`. `currency_scale` je zakázaný kľúč — mierku diktuje účet
//! (D-75).
//!
//! Rozhodnutie, či obálka patrí QIF alebo CSV, padá **podľa obsahu
//! dekódovaného súboru** (`finance_import_preview::detect_format`), nie
//! podľa kľúča obálky: QIF sa skúša **skôr** než CSV, takže poradie
//! rešpektuje `wi251_detect_qif_pred_csv`. `Ok(None)` znamená „nie je naša
//! vec“ a CSV vetva s telom naloží presne ako doteraz. Hrubý QIF text (nie
//! JSON) ostáva na vetve `import_format_unsupported` — správanie stráže
//! `wi255_commit_csv_hlasia_import_format_unsupported_a_db_sa_nezmeni` sa
//! nemení. Dôvod, prečo QIF **musí** ísť obálkou: cieľový účet súbor
//! neobsahuje a bez neho nie je kam zapisovať.
//!
//! # Číslo záznamu, nie číslo riadky (rozhodnutie, nie detail)
//!
//! Karta žiada „chyby menovite s číslom záznamu“. QIF záznamy oddeľuje
//! samostatná riadka `^` a parser ticho preskakuje prázdne riadky aj `!`
//! hlavičky, preto fyzická línia **nie je** tým, čo človek v editore vidí ako
//! záznam. Náhľad (WI 224) už preto čísluje záznamy (`record_no`, 1-based,
//! poradie neprázdnych blokov) — commit hovorí **tým istým číslom ako
//! náhľad o tom istom súbore**. Kód obálky je preto `import_qif_record_invalid`
//! (nie `*_row_invalid`), aby meno sedelo k vete `záznam N: …`.
//!
//! # Rozdelenia (D-35/D-75) a prevody
//!
//! Parser už strážia invariant `SUM(split.amount_i64) == T` v i64 minor
//! units (`qif_split_mismatch`). Zápis to **neprepočítava druhýkrát**:
//! rozhodujúca je existujúca brána F18d `split_sum_mismatch`
//! (`finance/splits.rs`), import ju len predbehne, aby veta niesla číslo
//! záznamu (rovnaké odôvodnenie ako strop poznámky vo WI 345). Riadky idú do
//! existujúceho poľa `data.splits` operácie `txn_create` (tabuľa
//! `fin_tx_split`, MIGRATION_V6) — **žiadna migrácia (D-100)**.
//!
//! Prevod `L[Názov]` je **dva** `txn_create` legy s opačným znamienkom a
//! väzbu `transfer_link` nesie druhý leg (aplikuje sa až po prvom, takže
//! brána vidí existovať obe nohy) — presne tá istá reprezentácia, ktorú
//! píše `.mmb` write-cesta (WI 263, M2 #3243). `link_id` je deterministické
//! UUIDv5 zo zoradeného páru (`transfer_link::link_id`). Cieľový účet je v
//! QIF menuovaný **názvom**; dva účty s rovnakým názvom sú legálne, preto je
//! nejednoznačnosť hlasná chyba s číslom záznamu, nie tichý výber.
//!
//! Miera cieľového účta sa **nikdy netichá**: suma prevodu sa prekladá do
//! mierky cieľa tým istým `amount_to_minor`, ktorým ho prekladá prevod medzi
//! účtami v `accounts.rs`. Nezhoditeľná miera je menovitá chyba — zaokrúhliť
//! by znamenalo zmeniť peniaze (D-35).
//!
//! # Atómovosť a D-127
//!
//! Ktorákoľvek chyba záznamu (zlý dátum, suma, nezhoda splitu, neznáma
//! kategória/príjemca/účet, split na prevode) ukončí commit **skôr, než sa
//! otvorí transakcia** — zápis sa nikdy nezačne, takže nie čo vracať.
//! Interné dôvody (SQL, `ModuleOpError.reason`) idú do `tracing::warn!`,
//! klient dostane doménovú vetu s číslom záznamu (D-127).
//!
//! # Čo rez zámerne **nezapisuje**
//!
//! * `N` (číslo položky) — na `fin_transaction` nie je stĺpec (D-100);
//!   prítomnosť sa nestráca ticho, hlási sa v `not_imported` (vzor WI 345).
//! * `!Account:` / `!Vendor:` / viac `!Type:` blokov v jednom súbore —
//!   náhľad to hlási varovaním, zápis to nepotrebuje: cieľový účet menuje
//!   obálka a jeden súbor má jeden `!Type:`.
//! * kurz medzi účtami: QIF nesie **jednu** sumu, preto cieľová noha dostáva
//!   tú istú hodnotu v miere cieľa. FX nie je v QIF vyjadriteľný a tento rez
//!   ho nevymýšľa.

use std::collections::HashSet;

use axum::http::StatusCode;
use myhsn_core::modules::ModuleLimits;
use myhsn_core::record::from_hex;
use rusqlite::{params, Connection};
use serde_json::{json, Map, Value};

use crate::api::{ApiError, SharedStore};

use super::finance;
use super::finance::mmex_import::{self, OpSpec};
use super::finance_csv::{self, DateFormat, DuplicateKey, PreviewRow};
use super::finance_csv_import::{
    account_not_found, envelope_invalid, one_char, resolve_category, resolve_payee, string_field,
    ENVELOPE_FILE_KEY,
};
use super::finance_import_commit::import_error;
use super::finance_import_preview::{clip, detect_format, ImportFormat, MAX_IMPORT_BYTES};
use super::finance_qif::{preview_qif, QifPreview, QifRecord, QifSettings};

/// Povolené kľúče QIF obálky. Neznámy kľúč je menovitá chyba, nie tiché
/// prehltnutie (rovnaká doktrína ako `reject_unknown_keys`, WI 162).
const ENVELOPE_KEYS: [&str; 4] = [ENVELOPE_FILE_KEY, "account_id", "date_format", "decimal_sep"];

/// Kľúče, ktoré klient **nesmie** poslať: mierku diktuje účet (D-75).
const FORBIDDEN_KEYS: [&str; 1] = ["currency_scale"];

/// Strop dĺžky poznámky — prevzatý od brány (`fin_transaction.note`);
/// kontroluje sa tu len preto, aby veta niesla číslo záznamu.
const NOTE_LIMIT: usize = 500;

/// Rozšírené telo `import/commit` pre QIF.
#[derive(Debug)]
pub struct QifCommitRequest {
    /// Dekódované bajty QIF súboru — presne to, z čoho sa počíta
    /// `file_fingerprint` aj identita záznamov.
    pub file: Vec<u8>,
    /// Cieľový účet (UUID). QIF sám účet nemenuje; `L[Názov]` menuje len
    /// **druhú** nohu prevodu.
    pub account_id: String,
    /// Dátum a desatinný znak. `currency_scale` sa prepíše mierkou účtu.
    pub settings: QifSettings,
}

/// Rozpoznanie QIF obálky **z tela** `import/commit`.
///
/// `Ok(None)` je kľúčové pre spätnú kompatibilitu: telo, ktoré nie je JSON
/// objekt s hex kľúčom `file`, alebo ktorého dekódovaný súbor **nie je QIF**,
/// nie je naša vec — CSV vetva s ním naloží presne ako doteraz. Rozhoduje
/// **obsah** súboru tou istou detekciou ako náhľad, a QIF sa skúša pred CSV
/// (`wi251_detect_qif_pred_csv`).
pub fn parse_envelope(body: &[u8]) -> Result<Option<QifCommitRequest>, ApiError> {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return Ok(None);
    };
    let Some(object) = value.as_object() else {
        return Ok(None);
    };
    let Some(file_hex) = object.get(ENVELOPE_FILE_KEY).and_then(Value::as_str) else {
        return Ok(None);
    };
    // Neplatný hex obálku **neprevzímame**: CSV vetva ju odmietne menovito
    // (`import_commit_file_undecodable`) a dve abecedy pre tú istú chybu je
    // presne to, čomu D-37 bráni.
    let Some(file) = from_hex(file_hex.trim()) else {
        return Ok(None);
    };
    if detect_format(&file) != ImportFormat::Qif {
        return Ok(None);
    }
    // Od tohto miesta je obálka naša: neznámy kľúč nesmie zmiznúť ticho.
    for key in object.keys() {
        if ENVELOPE_KEYS.contains(&key.as_str()) {
            continue;
        }
        if FORBIDDEN_KEYS.contains(&key.as_str()) {
            return Err(envelope_invalid(format!(
                "kľúč `{key}` obálka nepripúšťa — mierku meny diktuje cieľový účet, nie klient (D-75)"
            )));
        }
        return Err(envelope_invalid(format!(
            "neznámy kľúč obálky `{key}` (dovolené: {})",
            ENVELOPE_KEYS.join(", ")
        )));
    }

    let account_id = string_field(object, "account_id")?.to_string();
    let mut settings = QifSettings::default();
    if let Some(d) = object.get("decimal_sep") {
        settings.decimal_sep = one_char(d, "decimal_sep")?;
    }
    if let Some(f) = object.get("date_format") {
        let token = f.as_str().ok_or_else(|| {
            envelope_invalid("`date_format` je reťazec (YYYY-MM-DD | DD.MM.YYYY | MM/DD/YYYY)")
        })?;
        settings.date_format = DateFormat::parse(token).map_err(|e| envelope_invalid(e.to_string()))?;
    }
    Ok(Some(QifCommitRequest {
        file,
        account_id,
        settings,
    }))
}

/// Menovitá veta o chybnom **zázname** s číslom záznamu (D-127). Kód je kód
/// zo stroja QIF (`qif_bad_date`, `qif_split_mismatch`, …) alebo kód tohto
/// rezu (`qif_category_not_found`, …).
fn record_invalid(record_no: usize, code: &str, detail: &str) -> ApiError {
    ApiError::coded(
        StatusCode::BAD_REQUEST,
        format!("záznam {record_no}: {code}: {}", clip(detail, 300)),
        "import_qif_record_invalid",
    )
}

/// Zlyhanie štruktúry QIF — **tá istá obálka ako náhľadová ruta**
/// (`import_parse_failed`, `qif: <Display>`), aby náhľad a commit o tom
/// istom súbore nerozprávali dvoma slovníkmi.
fn parse_failed(detail: &str) -> ApiError {
    ApiError::coded(
        StatusCode::BAD_REQUEST,
        format!("qif: {}", clip(detail, 300)),
        "import_parse_failed",
    )
}

/// `Parent:Child` → segmenty cesty; prázdne segmenty vynechať.
fn path_segments(path: &str) -> Vec<String> {
    path.split(':')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// QIF záznam sa **projektuje** na `PreviewRow`, aby identitu záznamu
/// (`finance_csv::duplicate_key`) a rezerváciu kategórie a príjemcu počítalo
/// jediné miesto (D-37) — nie druhá kópia tej istej vety.
fn projection(record: &QifRecord, category_path: Vec<String>) -> PreviewRow {
    PreviewRow {
        row_no: record.record_no,
        year: record.year,
        month: record.month,
        day: record.day,
        amount_i64: record.amount_i64,
        category_path,
        payee: record.payee.clone(),
        notes: record.memo.clone(),
        number: record.number.clone(),
        tags: String::new(),
    }
}

/// Identita záznamu v súbore. Základ je **ten istý kľúč** ako pre CSV
/// (`finance_csv::duplicate_key`: dátum + suma + príjemca + poznámka).
/// QIF navyše nesie cieľ prevodu a rozdelenie, ktoré CSV riadok nemá: bez
/// nich by dva záznamy s tou istou hlavičkou a **rôznym cieľom prevodu**
/// splynuli — a to nie je duplikát, to je tichá strata dát.
type RecordKey = (DuplicateKey, String, String);

fn record_key(record: &QifRecord, row: &PreviewRow) -> RecordKey {
    (
        finance_csv::duplicate_key(row),
        record
            .transfer_account
            .as_deref()
            .unwrap_or_default()
            .to_lowercase(),
        record
            .splits
            .iter()
            .map(|s| format!("{}\u{1f}{}", s.category_path.to_lowercase(), s.amount_i64))
            .collect::<Vec<_>>()
            .join("\u{1e}"),
    )
}

/// blake3 → i64: deterministické `source_id` pre [`mmex_import::derived_uuid`]
/// (rovnaké pravidlo ako `row_source_id` CSV rezu). `\x1f`/`\x1e` sa v QIF
/// bunkách nevyskytujú (riadiace znaky), preto sa zložky nedajú zameniť.
fn source_id(key: &str) -> i64 {
    let digest = blake3::hash(key.as_bytes());
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&digest.as_bytes()[..8]);
    i64::from_le_bytes(bytes)
}

fn record_source_id(account_id: &str, key: &RecordKey) -> i64 {
    let (year, month, day, amount, payee, notes) = &key.0;
    source_id(&format!(
        "{account_id}\u{1f}{year:04}-{month:02}-{day:02}\u{1f}{amount}\u{1f}{payee}\u{1f}{notes}\u{1f}{}\u{1f}{}",
        key.1, key.2
    ))
}

/// Prevod `L[Názov]` menuje cieľový účet **názvom** — UUID v QIF nie je.
/// Hľadá sa case-insensitive, teda tou istou rezerváciou ako príjemca
/// (`payees::payee_id_by_name`). Index `fin_account_name_live` je
/// case-**sensitive**, preto `Termínovaný` a `termínovaný` sú dva živé účty
/// a názov z QIF je na nich nejednoznačný: hlasná chyba s číslom záznamu,
/// nie tichý výber prvého. Kôš sa filtruje — účet v koši nie je cieľ prevodu.
fn resolve_account_by_name(
    conn: &Connection,
    book_id: &str,
    name: &str,
    record_no: usize,
) -> Result<(String, u8), ApiError> {
    // **D-127:** interný dôvod (SQL) patrí do logu, klient doménovú vetu.
    let lookup_failed = |reason: &str| {
        tracing::warn!(reason, "qif import: hľadanie účtu prevodu zlyhalo");
        record_invalid(record_no, "qif_account_lookup_failed", "hľadanie účtu prevodu v knihe zlyhalo")
    };
    let mut stmt = conn
        .prepare_cached(
            "SELECT account_id, currency_scale FROM fin_account \
             WHERE book_id = ?1 AND lower(name) = lower(?2) AND trashed_on IS NULL LIMIT 2",
        )
        .map_err(|e| lookup_failed(&e.to_string()))?;
    let rows = stmt
        .query_map(params![book_id, name], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })
        .map_err(|e| lookup_failed(&e.to_string()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| lookup_failed(&e.to_string()))?;
    match rows.len() {
        0 => Err(record_invalid(
            record_no,
            "qif_transfer_account_not_found",
            &format!("cieľový účet prevodu `{name}` v knihe neexistuje — import ho nezakladá"),
        )),
        1 => Ok((rows[0].0.clone(), rows[0].1 as u8)),
        n => Err(record_invalid(
            record_no,
            "qif_transfer_account_ambiguous",
            &format!(
                "názvu účtu `{name}` zodpovedá {n} účtov — QIF menuje prevod názvom a ten nie je jednoznačný"
            ),
        )),
    }
}

/// Plán + počty. `ops` sú `txn_create` (prevod = dva legy), `n_splits` sú
/// riadky `fin_tx_split`, `n_transfers` sú **páry** nôh (nie legy).
struct QifPlan {
    ops: Vec<OpSpec>,
    duplicates: usize,
    n_numbers: usize,
    n_splits: usize,
    n_transfers: usize,
}

/// Náhľad → plán operácií + počty. **Všetko čítanie** prebieha v bloku,
/// ktorý drží zámok; write-cesta si vezme zámok až potom (inak deadlock —
/// rovnaké poradie ako `finance_csv_import::commit_csv`).
///
/// Duplikát záznamu sa **neplánuje druhýkrát**: kľúč drží jediné miesto
/// `finance_csv::duplicate_key` (+ QIF zložky, ktoré CSV riadok nemá).
fn build_plan(
    conn: &Connection,
    book_id: &str,
    req: &QifCommitRequest,
    preview: &QifPreview,
    scale: u8,
) -> Result<QifPlan, ApiError> {
    let mut plan = QifPlan {
        ops: Vec::with_capacity(preview.records.len()),
        duplicates: 0,
        n_numbers: 0,
        n_splits: 0,
        n_transfers: 0,
    };
    let mut planned: HashSet<RecordKey> = HashSet::new();

    for record in &preview.records {
        if !record.number.is_empty() {
            plan.n_numbers += 1;
        }
        // Strop poznámky stráže aj brána, ale tá nepozná číslo záznamu. Tu
        // je veta s číslom (D-127) a zápis sa vôbec nezačne.
        if record.memo.chars().count() > NOTE_LIMIT {
            return Err(record_invalid(
                record.record_no,
                "qif_note_too_long",
                &format!("poznámka má viac ako {NOTE_LIMIT} znakov"),
            ));
        }
        let header_row = projection(record, Vec::new());
        let key = record_key(record, &header_row);
        let sid = record_source_id(&req.account_id, &key);
        if !planned.insert(key) {
            plan.duplicates += 1;
            continue;
        }
        let invalid = |code: &str, detail: &str| record_invalid(record.record_no, code, detail);
        let payee_id = resolve_payee(conn, book_id, &header_row, &invalid)?;
        let date = format!("{:04}-{:02}-{:02}", record.year, record.month, record.day);
        let note = record.memo.clone();

        // ---- prevod `L[Názov]`: dva legy + väzba nôh (WI 263, #3243) ----
        if let Some(target_name) = record.transfer_account.as_deref() {
            if !record.splits.is_empty() {
                return Err(record_invalid(
                    record.record_no,
                    "qif_split_on_transfer_unsupported",
                    "záznam je prevod a zároveň nesie rozdelenie — nohy prevodu nie sú hlavička so splitmi",
                ));
            }
            let (target_id, target_scale) =
                resolve_account_by_name(conn, book_id, target_name, record.record_no)?;
            let tx_from = mmex_import::derived_uuid(book_id, "fin_qif_tx", sid);
            let tx_to = mmex_import::derived_uuid(book_id, "fin_qif_tx_to", sid);
            let link = finance::transfer_link::link_id(book_id, &tx_from, &tx_to);
            // Cieľová noha má sumu v **miere cieľového účta** (D-75). QIF
            // nesie jednu sumu, preto sa prevádza kanonickým textom zdroja
            // cez `amount_to_minor` — ten istý prevod, ktorým prevod medzi
            // účtami prekladá mierku zdroja na mierku cieľa. Nezaokrúhľuje sa
            // nikdy: nezhoditeľná miera je hlasná chyba s číslom záznamu.
            let flipped = record.amount_i64.checked_neg().ok_or_else(|| {
                record_invalid(
                    record.record_no,
                    "qif_amount_overflow",
                    "suma je mimo rozsahu i64 minor units",
                )
            })?;
            let source_text = mmex_import::decimal_from_minor(flipped, u32::from(scale));
            let to_minor = finance::accounts::amount_to_minor(&source_text, target_scale, None)
                .map_err(|e| {
                    tracing::warn!(reason = %e.reason, "qif import: preklad sumy prevodu do mierky cieľa zlyhal");
                    record_invalid(
                        record.record_no,
                        "qif_transfer_scale_unrepresentable",
                        &format!(
                            "suma prevodu `{source_text}` nie je vyjadriteľná v miere \
                             cieľového účtu `{target_name}` ({target_scale} desatinných \
                             miest) — import nezaokrúhľuje"
                        ),
                    )
                })?;
            plan.ops.push(OpSpec {
                op_type: "txn_create",
                data: json!({
                    "tx_id": tx_from.clone(),
                    "account_id": req.account_id,
                    "date": date,
                    "amount": mmex_import::decimal_from_minor(record.amount_i64, u32::from(scale)),
                    "category_id": Value::Null,
                    "payee_id": payee_id.map(Value::from).unwrap_or(Value::Null),
                    "note": note,
                }),
            });
            plan.ops.push(OpSpec {
                op_type: "txn_create",
                data: json!({
                    "tx_id": tx_to,
                    "account_id": target_id,
                    "date": date,
                    "amount": mmex_import::decimal_from_minor(to_minor, u32::from(target_scale)),
                    "category_id": Value::Null,
                    "payee_id": Value::Null,
                    "note": note,
                    "transfer_link": {
                        "link_id": link,
                        "other_tx_id": tx_from,
                    },
                }),
            });
            plan.n_transfers += 1;
            continue;
        }

        // ---- kategória XOR rozdelenie (rovnaké pravidlo ako brána) ------
        let mut split_rows: Option<Vec<Value>> = None;
        let category_id = if record.splits.is_empty() {
            let row = projection(
                record,
                path_segments(record.category_path.as_deref().unwrap_or_default()),
            );
            resolve_category(conn, book_id, &row, &invalid)?
        } else {
            if record.category_path.is_some() {
                return Err(record_invalid(
                    record.record_no,
                    "qif_category_and_split",
                    "záznam má kategóriu `L` aj rozdelenie `S` — zvoľ jedno",
                ));
            }
            // Dve pravidlá stráže aj brána F18d (`split_too_few`,
            // `split_row_zero`); tu sú preto, aby veta niesla **číslo
            // záznamu** a zápis sa vôbec nezačal — rovnaké odôvodnenie ako
            // strop poznámky vo WI 345. Rozhodujúca ostáva brána.
            if record.splits.len() < 2 {
                return Err(record_invalid(
                    record.record_no,
                    "qif_split_too_few",
                    &format!(
                        "rozdelenie má {} riadok/riadkov — split potrebuje aspoň dva",
                        record.splits.len()
                    ),
                ));
            }
            let mut rows = Vec::with_capacity(record.splits.len());
            for (seq, split) in record.splits.iter().enumerate() {
                if split.amount_i64 == 0 {
                    return Err(record_invalid(
                        record.record_no,
                        "qif_split_row_zero",
                        &format!("čiara rozdelenia `{}` má nulovú sumu", split.category_path),
                    ));
                }
                let row = projection(record, path_segments(&split.category_path));
                let cat = resolve_category(conn, book_id, &row, &invalid)?;
                rows.push(json!({
                    "split_id": mmex_import::derived_uuid(
                        book_id,
                        "fin_qif_split",
                        source_id(&format!("{sid}\u{1f}{seq}"))
                    ),
                    // D-35/D-75: suma ide na drôt ako reťazec s presne
                    // mierkou účtu; i64 minor units vznikli v parse_amount_i64.
                    "amount": mmex_import::decimal_from_minor(split.amount_i64, u32::from(scale)),
                    "category_id": cat.map(Value::from).unwrap_or(Value::Null),
                }));
                plan.n_splits += 1;
            }
            split_rows = Some(rows);
            None
        };

        let mut data = json!({
            "tx_id": mmex_import::derived_uuid(book_id, "fin_qif_tx", sid),
            "account_id": req.account_id,
            "date": date,
            "amount": mmex_import::decimal_from_minor(record.amount_i64, u32::from(scale)),
            "category_id": category_id.map(Value::from).unwrap_or(Value::Null),
            "payee_id": payee_id.map(Value::from).unwrap_or(Value::Null),
            "note": note,
        });
        if let Some(rows) = split_rows {
            data["splits"] = Value::Array(rows);
        }
        plan.ops.push(OpSpec {
            op_type: "txn_create",
            data,
        });
    }
    Ok(plan)
}

/// **ZÁPIS:** QIF → plán → [`mmex_import::apply_plan`] — tá istá atomická
/// write-cesta ako `.mmb` a CSV, s `batch_id` pre `import/undo` (WI 300).
pub fn commit_qif(
    store: &SharedStore,
    limits: &ModuleLimits,
    author: &[u8; 32],
    book_id: &str,
    req: &QifCommitRequest,
) -> Result<Value, ApiError> {
    // (1) Miera meny cieľového účtu — jediný zdroj mierky (D-75/D-135).
    // (2) `preview_qif` — celý stroj náhľadu. Per-záznamové chyby sa
    //     zbierajú; ak je čo i len jedna, commit končí skôr, než sa otvorí
    //     transakcia.
    // (3) Plán + rezervácia odkazov (kategória, príjemca, cieľ prevodu).
    let (scale, preview, plan) = {
        let guard = crate::api::lock(store);
        let conn = guard.read_conn();
        let account = finance::accounts::account_row(conn, book_id, &req.account_id)
            .map_err(|e| {
                // **D-127:** `ModuleOpError.reason` vie niesť SQL úryvok —
                // ten patrí do logu, nie na drôt.
                tracing::warn!(reason = %e.reason, "qif import: čítanie cieľového účtu zlyhalo");
                ApiError::coded(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "cieľový účet sa nepodarilo prečítať",
                    "import_account_unreadable",
                )
            })?
            .ok_or_else(|| account_not_found(&req.account_id))?;
        if account.3.is_some() {
            return Err(account_not_found(&req.account_id));
        }
        let scale = account.1;
        let mut settings = req.settings.clone();
        settings.currency_scale = scale as usize;
        let preview = preview_qif(&req.file, &settings).map_err(|e| parse_failed(&e.to_string()))?;
        if let Some(first) = preview.errors.first() {
            let mut detail = format!(
                "záznam {}: {}: {}",
                first.record_no,
                first.code,
                clip(&first.detail, 300)
            );
            if preview.errors.len() > 1 {
                detail.push_str(&format!(
                    " (chybných záznamov je {} — nezapíše sa nič)",
                    preview.errors.len()
                ));
            }
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                detail,
                "import_qif_record_invalid",
            ));
        }
        let plan = build_plan(conn, book_id, req, &preview, scale)?;
        (scale, preview, plan)
    };

    if plan.ops.is_empty() {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            format!(
                "súbor neobsahuje ani jeden zapisovateľný záznam ({} záznamov, {} duplikátov)",
                preview.total_records, plan.duplicates
            ),
            "import_qif_no_rows",
        ));
    }

    // (4) ZÁPIS — append → parse_op → gate_op → apply_op v jednej
    //     transakcii, idempotencia cez `fin_applied_op` (WI 250/345).
    let batch = finance::uuid_v4();
    let fingerprint = blake3::hash(&req.file).to_hex().to_string();
    let (applied, skipped) =
        mmex_import::apply_plan(store, limits, author, book_id, &batch, &plan.ops, &fingerprint, None, &[])
            .map_err(import_error)?;

    // (5) Odpoveď: tvar `.mmb`/CSV commitu (rovnaké kľúče, rovnaký význam)
    //     plus aditívne polia QIF.
    let mut per_table = Map::new();
    per_table.insert("fin_transaction".to_string(), json!(plan.ops.len()));
    if plan.n_splits > 0 {
        per_table.insert("fin_tx_split".to_string(), json!(plan.n_splits));
    }
    if plan.n_transfers > 0 {
        // väzba je **dva riadky** na pár (#3243) — počítame riadky, nie páry
        per_table.insert("fin_transfer_link".to_string(), json!(2 * plan.n_transfers));
    }
    let mut not_imported = Map::new();
    if plan.n_numbers > 0 {
        not_imported.insert("transaction_number".to_string(), json!(plan.n_numbers));
    }
    Ok(json!({
        "book_id": book_id,
        "batch": batch,
        "detected_format": "qif",
        "qif_type": preview.qif_type.as_str(),
        "size_bytes": req.file.len(),
        "limit_bytes": MAX_IMPORT_BYTES,
        "file_fingerprint": fingerprint,
        "applied": applied,
        "skipped_already_applied": skipped,
        "ops_total": plan.ops.len(),
        "per_table": per_table,
        "not_imported": not_imported,
        "account_id": req.account_id,
        "currency_scale": scale,
        "records_total": preview.total_records,
        "duplicate_records_skipped": plan.duplicates,
        "transfers": plan.n_transfers,
        "splits": plan.n_splits,
    }))
}
