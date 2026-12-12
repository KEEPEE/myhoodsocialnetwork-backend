//! **WI 532 (D-100, rozhodnutie #6414 — návrh A):** bloček k výdavku.
//!
//! Rovnaká mechanika ako prílohy transakcií (`attachments.rs`, V12): binárny
//! obsah žije v media vrstve ako **trieda 3**, operácia ho len viaže a
//! povýši; kvóta per kniha sa počíta z `size` **operácie** (nie z `media`,
//! lebo rebuild je čistá funkcia logu). Líši sa len väzba: `expense_id`
//! namiesto `tx_id`, a prává nad stavom výdavku (D-100):
//!
//! - **add po schválení ÁNO**, až do uzavretia výdavku (zrušený/v koši — nie);
//! - **remove = trash** (`trashed_on` z operácie), nikdy hard delete (D-36);
//! - **po schválení odobrať smie len manažér knihy** (Vlastník/Správca);
//!   pred schválením aj requester výdavku;
//! - schvaľovateľ vidí, že bloček pribudol po rozhodnutí: `created_at`
//!   bločku (z operácie) je po `decided_at` rozhodnutia — čas nesie
//!   operácia (D-35), nie doména.
//!
//! D-35 (nová tabuľka = zmena schémy projekcie): tabuľka sa **rebuildne**,
//! nie migruje ALTERom; migrácia V27 sem patrí len preto, že vôbec musí
//! vzniknúť. Feed `fin_expense_attachment` mení definíciu súčtu → bump
//! `FIN_PROJECTION_VERSION` 19 → 20. Kvóta per kniha je **zdieľaná** s
//! prílohami transakcií — jediná definícia `attachments::book_bytes_used`
//! sčítava obe tabuľky (D-37, kvóta je na úložisko knihy, nie na rodinu).

use super::accounts::{ensure_version, reject_unknown_keys};
use super::{attachments, role_allows, expenses, FinOp, ModuleOpError, ParseMode, StoreError};
use myhsn_core::modules::ModuleLimits;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

/// Migrácia **V27** — STRICT tabuľka zrkadliaca V12 `fin_attachment`
/// (pozri komentár k D-35 v `attachments.rs`: nová tabuľka sa neprepisuje,
/// rebuildne sa). Aditívna: žiadny ALTER existujúcich tabuliek.
pub const MIGRATION_V27: &str = "
CREATE TABLE fin_expense_attachment (
  book_id       TEXT    NOT NULL,
  attachment_id TEXT    NOT NULL,
  expense_id    TEXT    NOT NULL,
  media_id      TEXT    NOT NULL,
  name          TEXT    NOT NULL,
  mime          TEXT    NOT NULL,
  -- veľkosť v bajtoch z OPERÁCIE (nie z `media`): rebuild je čistá funkcia
  -- logu a kvóta per kniha sa počíta odtiaľto (rovnaká cesta ako
  -- `fin_attachment`, D-35).
  size          INTEGER NOT NULL,
  -- D-36: remove je trash, nie hard delete. Riadok zostáva, blob zostáva.
  trashed_on    INTEGER,
  created_at    INTEGER NOT NULL,
  created_by    TEXT    NOT NULL,
  version       INTEGER NOT NULL DEFAULT 1,
  PRIMARY KEY (book_id, attachment_id)
) STRICT;
CREATE INDEX fin_expense_attachment_expense ON fin_expense_attachment (book_id, expense_id);
-- poradie presne podľa zoznamu (created_at DESC, attachment_id DESC) —
-- keyset stránkovanie ide po indexe, žiadny OFFSET (vzor V12).
CREATE INDEX fin_expense_attachment_list ON fin_expense_attachment (book_id, created_at DESC, attachment_id DESC);
";

/// **Down** k V27 — neregistrovaný v `migrations()` (rebrík je dopredu,
/// D-62); operačný návrat, ktorý test `wi532_down_migracia_znasa_blocek`
/// Meria, že down tabuľku naozaj zoberie.
pub const MIGRATION_V27_DOWN: &str = "
DROP INDEX IF EXISTS fin_expense_attachment_list;
DROP INDEX IF EXISTS fin_expense_attachment_expense;
DROP TABLE IF EXISTS fin_expense_attachment;
";

pub const EXPENSE_ATTACHMENT_OP_TYPES: [&str; 2] =
    ["expense_attachment_add", "expense_attachment_remove"];

pub fn is_expense_attachment_op(op_type: &str) -> bool {
    EXPENSE_ATTACHMENT_OP_TYPES.contains(&op_type)
}

// --- validácia tvaru (WS aj REST tou istou funkciou, D-37) -------------------

pub fn validate_shape(
    op_type: &str,
    data: &Value,
    mode: ParseMode,
) -> Result<(), ModuleOpError> {
    match op_type {
        "expense_attachment_add" => {
            let id = req_str_owned(data, "attachment_id")?;
            if !super::is_uuid(&id) {
                return Err(ModuleOpError::new("attachment_id: musi byt UUID (lowercase)"));
            }
            let expense = req_str_owned(data, "expense_id")?;
            if !super::is_uuid(&expense) {
                return Err(ModuleOpError::new("expense_id: musi byt UUID (lowercase)"));
            }
            let media = req_str_owned(data, "media_id")?;
            if !super::is_hex64(&media) {
                return Err(ModuleOpError::new(
                    "media_id: musi byt hex 64 znakov (media.id)",
                ));
            }
            // ten istý validátor mena/mime ako pri prílohách transakcií —
            // druhá kópia pravidiel tvaru by sa raz rozšla (D-37).
            attachments::valid_attachment_name(data, "name")?;
            attachments::mime_of(data)?;
            let size = data
                .get("size")
                .and_then(Value::as_i64)
                .ok_or_else(|| ModuleOpError::new("size: ocakavam cele cislo v bajtoch"))?;
            if size <= 0 || size > i64::from(u32::MAX) {
                return Err(ModuleOpError::new(
                    "size: musi byt kladne cislo do 4 GiB (bajty, i64 — nie plovuce cislo)",
                ));
            }
            reject_unknown_keys(
                data,
                &["attachment_id", "expense_id", "media_id", "name", "mime", "size"],
                mode,
            )?;
            Ok(())
        }
        "expense_attachment_remove" => {
            let id = req_str_owned(data, "attachment_id")?;
            if !super::is_uuid(&id) {
                return Err(ModuleOpError::new("attachment_id: musi byt UUID (lowercase)"));
            }
            let expense = req_str_owned(data, "expense_id")?;
            if !super::is_uuid(&expense) {
                return Err(ModuleOpError::new("expense_id: musi byt UUID (lowercase)"));
            }
            reject_unknown_keys(data, &["attachment_id", "expense_id"], mode)?;
            Ok(())
        }
        _ => Ok(()),
    }
}

/// **WI 445/532:** vlastné meno, nie kópia zdieľaného `fields::req_str` —
/// inú hlášku (`{key}: ocakavam retazec`, bez `fin.op:` prefixu) aj návratový
/// typ (`String`, nie požičaný `&str`) má iný význam, a stráž
/// `wi445_helpers_only_in_fields_guard` zakazuje druhú definíciu `req_str`.
fn req_str_owned(data: &Value, key: &str) -> Result<String, ModuleOpError> {
    data.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| ModuleOpError::new(format!("{key}: ocakavam retazec")))
}

// --- brána (pred alloc_seq, D-37) --------------------------------------------

pub fn gate(
    conn: &Connection,
    op: &FinOp,
    author: &str,
    book_known: bool,
    limits: &ModuleLimits,
) -> Result<(), ModuleOpError> {
    if !is_expense_attachment_op(&op.op_type) {
        return Ok(());
    }
    if !book_known {
        return Err(ModuleOpError::new("book_not_found: kniha neexistuje"));
    }
    match op.op_type.as_str() {
        "expense_attachment_add" => gate_add(conn, op, author, limits),
        "expense_attachment_remove" => gate_remove(conn, op, author),
        _ => Ok(()),
    }
}

fn member_role_hex(conn: &Connection, book_id: &str, author: &str) -> Result<String, ModuleOpError> {
    let role = super::member_role(conn, book_id, author)
        .map_err(|e| ModuleOpError::new(e.to_string()))?
        .unwrap_or_default();
    Ok(super::canonical_role(&role).to_string())
}

fn gate_add(
    conn: &Connection,
    op: &FinOp,
    author: &str,
    limits: &ModuleLimits,
) -> Result<(), ModuleOpError> {
    let id = req_str_owned(&op.data, "attachment_id")?;
    let expense_id = req_str_owned(&op.data, "expense_id")?;
    let media_id = req_str_owned(&op.data, "media_id")?;
    let size = op
        .data
        .get("size")
        .and_then(Value::as_i64)
        .ok_or_else(|| ModuleOpError::new("size: ocakavam cele cislo"))?;

    // 1) výdavok existuje
    let exp: Option<(String, String, Option<String>)> = conn
        .query_row(
            "SELECT requester_id, status, trashed_on FROM fin_expense \
             WHERE book_id = ?1 AND expense_id = ?2",
            params![op.book_id, expense_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(|e| ModuleOpError::new(format!("vydavok: {e}")))?;
    let Some((requester, status, trashed)) = exp else {
        return Err(ModuleOpError::new(format!(
            "expense_not_found: vydavok {expense_id} v knihe neexistuje"
        )));
    };

    // 2) právo (D-100): requester výdavku alebo manažér knihy. Requester
    //    je vždy Vlastník/Správca (expense_create), rovnosť s `requester_id`
    //    je preto poistka na zmenu role po vytvorení — hlasne, nie ticho.
    let role = member_role_hex(conn, &op.book_id, author)?;
    if author != requester && !role_allows(&role, "expense_attachment_add") {
        return Err(ModuleOpError::new(format!(
            "not_manager: rola {role} nesmie expense_attachment_add \
             (blocek k vydavku prideva requester alebo Vlastnik/Spravca)"
        )));
    }

    // 3) výdavok nie je v koši ani uzavretý (D-100: „pridať ÁNO, až do
    //    uzavretia výdavku“ — zrušený výdavok bločky už neprijíma).
    if trashed.is_some() {
        return Err(ModuleOpError::new(format!(
            "expense_trashed: vydavok {expense_id} je v kosi — nove blocky nepridavame (D-36)"
        )));
    }
    if status == "cancelled" {
        return Err(ModuleOpError::new(format!(
            "expense_status_terminal: vydavok {expense_id} je zruseny (uzavreny) — blocky sa uz nepridavaju"
        )));
    }

    // 4) media riadok: existuje, je pominuteľný, nahral ho autor a veľkosť
    //    v operácii sedí (rovnaké kontroly ako `attachments::gate`, kódy
    //    sú tie isté — je to tá istá trieda media 3).
    struct MediaRow {
        account_hex: String,
        size: i64,
        class: i64,
        expires_at: i64,
    }
    let media: Option<MediaRow> = conn
        .query_row(
            "SELECT hex(account_id), size, class, expires_at FROM media WHERE id = ?1",
            params![media_id],
            |r| {
                Ok(MediaRow {
                    account_hex: r.get(0)?,
                    size: r.get(1)?,
                    class: r.get(2)?,
                    expires_at: r.get(3)?,
                })
            },
        )
        .optional()
        .map_err(|e| ModuleOpError::new(format!("media: {e}")))?;
    let Some(media) = media else {
        return Err(ModuleOpError::new(format!(
            "media_not_found: media {media_id} neexistuje (upload cez POST /media)"
        )));
    };
    if media.class != 0 {
        return Err(ModuleOpError::new(format!(
            "media_attached: media {media_id} uz nie je pominutelny blob (trieda {})",
            media.class
        )));
    }
    let now = super::now_secs() as i64;
    if media.expires_at <= now {
        return Err(ModuleOpError::new(
            "media_expired: blob expiroval (TTL media vrstvy), nahraj ho znova",
        ));
    }
    if !media.account_hex.eq_ignore_ascii_case(author) {
        return Err(ModuleOpError::new(
            "media_foreign: prilohu moze viazat len ucet, ktory blob nahral",
        ));
    }
    if media.size != size {
        return Err(ModuleOpError::new(format!(
            "size_mismatch: operacia tvrdi {size} B, media riadok ma {} B",
            media.size
        )));
    }

    // 5) limity uzla (F17b): jeden blob, potom **zdieľaná** kvóta knihy —
    //    rovnaké kľúče a rovnaká funkcia súčtu ako pri prílohách transakcií
    //    (D-37: druhá kópia kvóty by sa raz rozšla).
    let max_bytes = limits
        .get(attachments::LIMIT_MAX_BYTES)
        .unwrap_or(attachments::DEFAULT_ATTACHMENT_MAX_BYTES);
    if size > max_bytes {
        return Err(ModuleOpError::new(format!(
            "attachment_too_large: {size} B prekraca limit prilohy {max_bytes} B"
        )));
    }
    let per_book = limits
        .get(attachments::LIMIT_MAX_BYTES_PER_BOOK)
        .unwrap_or(attachments::DEFAULT_ATTACHMENT_MAX_BYTES_PER_BOOK);
    let used = attachments::book_bytes_used(conn, &op.book_id)
        .map_err(|e| ModuleOpError::new(e.to_string()))?;
    if used.saturating_add(size) > per_book {
        return Err(ModuleOpError::new(format!(
            "quota_exceeded: kvota knihy {used} B uz ulozenych (prilohy + blocky), limit {per_book} B"
        )));
    }

    // 6) kolízia kľúča menom, nie chybou indexu
    let exists: Option<String> = conn
        .query_row(
            "SELECT attachment_id FROM fin_expense_attachment WHERE book_id = ?1 AND attachment_id = ?2",
            params![op.book_id, id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| ModuleOpError::new(format!("vydavok: {e}")))?;
    if exists.is_some() {
        return Err(ModuleOpError::new(
            "expense_attachment_exists: attachment_id sa uz pouziva",
        ));
    }
    Ok(())
}

fn gate_remove(conn: &Connection, op: &FinOp, author: &str) -> Result<(), ModuleOpError> {
    let id = req_str_owned(&op.data, "attachment_id")?;
    let expense_id = req_str_owned(&op.data, "expense_id")?;
    let row: Option<(i64, Option<i64>, String)> = conn
        .query_row(
            "SELECT version, trashed_on, expense_id FROM fin_expense_attachment \
             WHERE book_id = ?1 AND attachment_id = ?2",
            params![op.book_id, id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(|e| ModuleOpError::new(format!("vydavok: {e}")))?;
    let Some((version, trashed, owner_expense)) = row else {
        return Err(ModuleOpError::new(format!(
            "expense_attachment_not_found: blocek {id} v knihe neexistuje"
        )));
    };
    // väzba na výdavok z cesty musí sedieť — inak by DELETE jednej cesty
    // trsol bloček iného výdavku ticho.
    if owner_expense != expense_id {
        return Err(ModuleOpError::new(format!(
            "expense_attachment_not_found: blocek {id} nepatri vydavku {expense_id}"
        )));
    }
    ensure_version(op, version)?;
    // D-36: idempotentný trash — druhé odstránenie nie je chyba
    // (rovnako ako `attachment_remove`); líši sa práve `version`.
    let _ = trashed;

    // Právo závisí od stavu (D-100): po schválení len manažér, pred
    // schválením requester alebo manažér. Stav sa **odvodi** z rozhodnutí —
    // brána nikdy neverí cache-stĺpcu (dogma `expenses::gate`).
    let exp: Option<(String, i64, String)> = conn
        .query_row(
            "SELECT requester_id, amount_minor, status FROM fin_expense \
             WHERE book_id = ?1 AND expense_id = ?2",
            params![op.book_id, expense_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(|e| ModuleOpError::new(format!("vydavok: {e}")))?;
    let Some((requester, amount_minor, stored_status)) = exp else {
        return Err(ModuleOpError::new(format!(
            "expense_not_found: vydavok {expense_id} v knihe neexistuje"
        )));
    };
    let role = member_role_hex(conn, &op.book_id, author)?;
    let manager = role_allows(&role, "expense_attachment_remove");
    let derived = {
        let policy = expenses::policy_raw(conn, &op.book_id).map_err(ModuleOpError::new)?;
        let (approved, rejected) = expenses::decision_counts(conn, &op.book_id, &expense_id)
            .map_err(|e| ModuleOpError::new(format!("vydavky: {e}")))?;
        let required = expenses::required_approvers_for(amount_minor, policy);
        expenses::derive_status_from_counts(&stored_status, approved, rejected, required)
    };
    let allowed = if derived == "approved" {
        // D-100: po schválení odobrať smie LEN manažér knihy (a to trash).
        manager
    } else {
        author == requester || manager
    };
    if !allowed {
        return Err(ModuleOpError::new(format!(
            "not_manager: rola {role} nesmie expense_attachment_remove \
             (po schvaleni vydavku len Vlastnik/Spravca, predym aj requester)"
        )));
    }
    Ok(())
}

// --- aplikácia (čistá deterministická funkcia logu, D-35) --------------------

pub fn apply(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    match op.op_type.as_str() {
        "expense_attachment_add" => apply_add(conn, op),
        "expense_attachment_remove" => apply_remove(conn, op),
        _ => Ok(()),
    }
}

fn apply_add(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let text = |key: &str| -> String {
        op.data
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let name = text("name");
    let name = name.trim().to_string();
    let mime = match op.data.get("mime") {
        Some(Value::String(s)) => s.trim().to_string(),
        _ => "application/octet-stream".to_string(),
    };
    let size = op.data.get("size").and_then(Value::as_i64).unwrap_or(0);

    // Povýšenie blobu v media vrstve: trieda 0 → 3, TTL vypneme
    // (`expires_at = i64::MAX`) — UPDATE je idempotentný a pri rebuilde
    // nesmie zlyhať, ak riadok zmizol (rovnaký dôvod ako v
    // `attachments::apply_add`; projekcia číta hodnoty z operácie).
    conn.execute(
        "UPDATE media SET class = ?2, expires_at = ?3 WHERE id = ?1",
        params![text("media_id"), attachments::MEDIA_CLASS_ATTACHMENT, i64::MAX],
    )?;

    conn.execute(
        "INSERT INTO fin_expense_attachment \
         (book_id, attachment_id, expense_id, media_id, name, mime, size, trashed_on, created_at, created_by, version) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8, ?9, 1)",
        params![
            op.book_id,
            text("attachment_id"),
            text("expense_id"),
            text("media_id"),
            name,
            mime,
            size,
            op.ts,
            op.by,
        ],
    )?;
    Ok(())
}

fn apply_remove(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let id = op
        .data
        .get("attachment_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    // **D-36: trash, nie hard delete.** Riadok ostáva (história), blob na
    // disku ostáva; `trashed_on` nesie čas z OPERÁCIE (D-35).
    conn.execute(
        "UPDATE fin_expense_attachment \
         SET trashed_on = ?2, version = version + 1 \
         WHERE book_id = ?1 AND attachment_id = ?3 AND trashed_on IS NULL",
        params![op.book_id, op.ts, id],
    )?;
    Ok(())
}

// --- feed kontrolného súčtu ---------------------------------------------------

/// Bločky sú obsah knihy — rebuild, ktorý by o nich nič netvrdil, by dal
/// rovnaký súčet pre knihu s bločkami aj bez nich (rovnaký defekt, ktorý
/// meria `wi124_rebuild_z_logu_zahrna_prijemcov`). Feed hashuje aj label
/// prázdnej tabuľky → bump `FIN_PROJECTION_VERSION` 19 → 20. `trashed_on`
/// je vo feede zámerne: koš je stav, nie absencia (D-36).
pub fn checksum_feed(
    feed: &mut dyn FnMut(&str, &str, usize) -> Result<(), StoreError>,
) -> Result<(), StoreError> {
    feed(
        "fin_expense_attachment",
        "SELECT attachment_id, expense_id, media_id, name, mime, size, trashed_on, \
                created_at, created_by, version \
         FROM fin_expense_attachment WHERE book_id = ?1 ORDER BY attachment_id",
        10,
    )
}