//! Štítky (F18e rez 3, MYHSN-80).
//!
//! Karta: „viac na transakciu aj riadok splitu, pravidlá mena (bez medzier,
//! bez `:` `/`, unikátne bez ohľadu na veľkosť písmen), aktívne/neaktívne,
//! premenovať, zlúčiť, mazať nepoužité; filter `TagA TagB` = AND,
//! `TagA|TagB` = OR.“
//!
//! Rozsah tohto rezu je backend a API. **Riadok splitu ešte neexistuje**
//! (split je až F18g), takže viažeme štítok na transakciu. Keby sme teraz
//! pridali stĺpec na split, museli by sme neskôr meniť formát perzistencie —
//! to je dôvod, prečo je prípojka samostatná tabuľka, nie stĺpec.
//!
//! Prečo samostatná tabuľka a nie pole v `fin_transaction`:
//! 1. AND filter sa bez nej nedá vyjadriť bez parsovania textu,
//! 2. OR filter by bol `LIKE` bez indexu,
//! 3. premenovanie štítku by prepisovalo každú transakciu (O(n) zápis),
//!    kým cez prípojku je to jeden riadok.

use super::accounts::{ensure_version, req_uuid, text_of};
use super::{role_allows, FinOp, ModuleOpError, ParseMode, StoreError};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

/// Migrácia **V5**. Číslo je vyššie ako V4 (cache kontrolného súčtu,
/// D-59) a to nie je
/// náhoda: `apply_module_migrations` aplikuje len `version > stored`, takže
/// keby toto dostalo nižšie číslo ako už zlúčená migrácia, **ticho by sa
/// preskočilo** a tabuľky by nikdy nevznikli. Poradie verzií sa teda musí
/// rovnať poradiu zlúčení (písané do ADR ako pravidlo, nie ako poznámka).
pub const MIGRATION_V5: &str = "
CREATE TABLE fin_tag (
  tag_id        TEXT NOT NULL,
  book_id       TEXT NOT NULL,
  name          TEXT NOT NULL,
  active        INTEGER NOT NULL DEFAULT 1,
  created_at    INTEGER NOT NULL,
  created_by    TEXT NOT NULL,
  version       INTEGER NOT NULL DEFAULT 1,
  PRIMARY KEY (book_id, tag_id)
) STRICT;
-- Unikátnosť bez ohľadu na veľkosť písmen (karta): expresný index, nie
-- collation, lebo SQLite default BINARY by rozlíšil 'Dovoz' od 'dovoz'.
CREATE UNIQUE INDEX fin_tag_name ON fin_tag (book_id, lower(name));
CREATE INDEX fin_tag_book ON fin_tag (book_id, name);

CREATE TABLE fin_tx_tag (
  book_id  TEXT NOT NULL,
  tx_id    TEXT NOT NULL,
  tag_id   TEXT NOT NULL,
  PRIMARY KEY (book_id, tx_id, tag_id)
) STRICT;
-- Smer filteru: podľa štítku nájsť transakcie. Bez tohto indexu je AND
-- filter zhluk SCAN cez celú prípojku.
CREATE INDEX fin_tx_tag_tag ON fin_tx_tag (book_id, tag_id, tx_id);
";

pub const TAG_OP_TYPES: [&str; 6] = [
    "tag_create",
    "tag_update",
    "tag_delete",
    "tag_merge",
    "tag_attach",
    "tag_detach",
];

/// Operácie, ktoré menia samotné štítky (nie ich použitie). Rozhoduje len o
/// **chybovom kóde** (`not_manager` vs `not_member`); matica rolí je v
/// `role_allows`, duplicovať ju tu by znamenalo dve pravdy o jednom pravidle.
pub const MANAGE_TAG_OPS: [&str; 4] = ["tag_create", "tag_update", "tag_delete", "tag_merge"];

pub fn is_tag_op(op_type: &str) -> bool {
    TAG_OP_TYPES.contains(&op_type)
}

pub fn is_manage_tag_op(op_type: &str) -> bool {
    MANAGE_TAG_OPS.contains(&op_type)
}

/// Najdlhší povolený názov. Karta pravidlá nepíše do dĺžky, ale bez stropu
/// by jeden 1 MB názov znehodnotil index aj výpis.
const MAX_NAME: usize = 64;

/// Pravidlá mena z karty: bez medzier, bez `:` a `/`, unikátne bez ohľadu na
/// veľkosť písmen (to rieši index). `:` je vylúčený, lebo je oddelovač
/// hierarchie kategórií, `/` lebo sa používa v cestách a súbory.
fn check_name(v: &Value, key: &str) -> Result<(), ModuleOpError> {
    let Some(Value::String(s)) = v.get(key) else {
        return Err(ModuleOpError::new(format!(
            "tag_name: {key} je povinný neprázdny retazec"
        )));
    };
    if s.is_empty() || s.len() > MAX_NAME {
        return Err(ModuleOpError::new(format!(
            "tag_name: {key} musi byt 1..{MAX_NAME} znakov"
        )));
    }
    if s.chars().any(char::is_whitespace) {
        return Err(ModuleOpError::new(
            "tag_name: nazov nesmie obsahovat medzery (filter 'A B' je AND)",
        ));
    }
    if s.contains(':') || s.contains('/') {
        return Err(ModuleOpError::new(
            "tag_name: nazov nesmie obsahovat ':' ani '/' (oddelovac hierarchie a ciest)",
        ));
    }
    if s.contains('|') {
        return Err(ModuleOpError::new(
            "tag_name: nazov nesmie obsahovat '|' (filter 'A|B' je OR)",
        ));
    }
    Ok(())
}

/// **WI 347 (G5b):** import potrebuje vyskúšať pravidlá mena na samostatnom
/// reťazci — **pred** tým, než vypustí operáciu. Pravidlo je na jednom mieste
/// (D-37): toto je len adaptér na `check_name`, import si neprepisuje druhú
/// kópiu a ani ju neobchádza. Meno, ktoré pravidlo odmietne, nesmie skončiť
/// ako zamietnutá operácia na živej ceste (celý import by sa zrolil) — import
/// z neho robí menovité varovanie v reporte.
pub fn name_allowed(name: &str) -> bool {
    let mut o = serde_json::Map::new();
    o.insert("name".to_string(), Value::String(name.to_string()));
    check_name(&Value::Object(o), "name").is_ok()
}

/// `mode` tu zatiaľ nič nemení — tvar štítkov neznáme kľúče neodmieta
/// (`reject_unknown_keys` tu nie je). Parameter je v podpise zámerne:
/// jednotné rozhranie so zvyškom modulu (WI 170) a poistka, že keby sa
/// taká stráž pridala, nesmie platiť spätne na log a archív
/// (rozhodnutie riaditeľa #1788, [`ParseMode`]).
pub fn validate_shape(
    op_type: &str,
    data: &Value,
    _mode: ParseMode,
) -> Result<(), ModuleOpError> {
    match op_type {
        "tag_create" => {
            req_uuid(data, "tag_id")?;
            check_name(data, "name")?;
        }
        "tag_update" => {
            req_uuid(data, "tag_id")?;
            if data.get("name").is_some() {
                check_name(data, "name")?;
            }
            if matches!(data.get("active"), Some(v) if !v.is_boolean()) {
                return Err(ModuleOpError::new("tag_update: active je boolean"));
            }
            if data.get("name").is_none() && data.get("active").is_none() {
                return Err(ModuleOpError::new(
                    "tag_update: treba aspon jedno z name | active",
                ));
            }
        }
        "tag_delete" => {
            // iba tag_id: mazať sa dá aj štítok, ktorý nikdy nič nepoužil,
            // teda transakciu nemá. Vyžadovať tx_id by znamenalo, že
            // `DELETE /tags/{t}` je cez validáciu nedosiahnuteľné.
            req_uuid(data, "tag_id")?;
        }
        "tag_attach" | "tag_detach" => {
            req_uuid(data, "tag_id")?;
            req_uuid(data, "tx_id")?;
        }
        "tag_merge" => {
            req_uuid(data, "from_tag_id")?;
            req_uuid(data, "into_tag_id")?;
        }
        _ => {}
    }
    Ok(())
}

// --- čítanie ------------------------------------------------------------

type TagRow = (String, i64, i64);

fn tag_row(conn: &Connection, book_id: &str, tag_id: &str) -> Result<Option<TagRow>, ModuleOpError> {
    conn.query_row(
        "SELECT name, active, version FROM fin_tag WHERE book_id = ?1 AND tag_id = ?2",
        params![book_id, tag_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .optional()
    .map_err(|e| ModuleOpError::new(format!("tagky: {e}")))
}

fn tag_id_by_name(conn: &Connection, book_id: &str, name: &str) -> Result<Option<String>, ModuleOpError> {
    conn.query_row(
        "SELECT tag_id FROM fin_tag WHERE book_id = ?1 AND lower(name) = lower(?2)",
        params![book_id, name],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .map_err(|e| ModuleOpError::new(format!("tagky: {e}")))
}

fn uses(conn: &Connection, book_id: &str, tag_id: &str) -> Result<i64, ModuleOpError> {
    conn.query_row(
        "SELECT COUNT(*) FROM fin_tx_tag WHERE book_id = ?1 AND tag_id = ?2",
        params![book_id, tag_id],
        |r| r.get::<_, i64>(0),
    )
    .map_err(|e| ModuleOpError::new(format!("tagky: {e}")))
}

fn tx_exists_live(conn: &Connection, book_id: &str, tx_id: &str) -> Result<bool, ModuleOpError> {
    conn.query_row(
        "SELECT 1 FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2 \
         AND trashed_on IS NULL LIMIT 1",
        params![book_id, tx_id],
        |r| r.get::<_, i64>(0),
    )
    .optional()
    .map(|v| v.is_some())
    .map_err(|e| ModuleOpError::new(format!("tagky: {e}")))
}

// --- brána --------------------------------------------------------------

/// Kontrola rolí, existencie a pravidiá pred appendom (D-37: odmietnutá
/// operácia nesmie zanechať dieru v ledgri, preto sa kontroluje v tej istej
/// transakcii ako append).
pub fn gate(
    conn: &Connection,
    op: &FinOp,
    author: &str,
    book_known: bool,
) -> Result<(), ModuleOpError> {
    if !is_tag_op(&op.op_type) {
        return Ok(());
    }
    if !book_known {
        return Err(ModuleOpError::new("book_not_found: kniha neexistuje"));
    }
    // rovnaké čítanie role ako `accounts::gate` — iná cesta by mohla
    // povoliť niečo, čo druhá zamietla
    let role = super::member_role(conn, &op.book_id, author)
        .map_err(|e| ModuleOpError::new(e.to_string()))?
        .unwrap_or_default();
    let role = super::canonical_role(&role);
    let action = op.op_type.as_str();
    if !role_allows(role, action) {
        let code = if is_manage_tag_op(action) {
            "not_manager"
        } else {
            "not_member"
        };
        return Err(ModuleOpError::new(format!(
            "{code}: role {role} nesmie {action}"
        )));
    }

    match action {
        "tag_create" => {
            let name = text_of_data(&op.data, "name")?;
            if tag_id_by_name(conn, &op.book_id, &name)?.is_some() {
                return Err(ModuleOpError::new(format!(
                    "duplicate_name: štítok '{name}' v knihe už existuje (bez ohľadu na veľkosť písmen)"
                )));
            }
            if tag_row(conn, &op.book_id, &text_of_data(&op.data, "tag_id")?)?.is_some() {
                return Err(ModuleOpError::new("tag_exists: tag_id sa už používa"));
            }
        }
        "tag_update" => {
            let id = text_of_data(&op.data, "tag_id")?;
            let Some((_, _, version)) = tag_row(conn, &op.book_id, &id)? else {
                return Err(ModuleOpError::new("tag_not_found: štítok neexistuje"));
            };
            if let Some(name) = op.data.get("name").and_then(Value::as_str) {
                if let Some(other) = tag_id_by_name(conn, &op.book_id, name)? {
                    if other != id {
                        return Err(ModuleOpError::new(format!(
                            "duplicate_name: štítok '{name}' už má iný štítok"
                        )));
                    }
                }
            }
            ensure_version(op, version)?;
        }
        "tag_delete" => {
            let id = text_of_data(&op.data, "tag_id")?;
            if tag_row(conn, &op.book_id, &id)?.is_none() {
                return Err(ModuleOpError::new("tag_not_found: štítok neexistuje"));
            }
            // Karta: mazať len nepoužité. Mazanie použitého by ticho zmenilo
            // minulosť transakcií — to je presne to, čomu sa projekcia bráni.
            let n = uses(conn, &op.book_id, &id)?;
            if n > 0 {
                return Err(ModuleOpError::new(format!(
                    "tag_in_use: štítok je na {n} transakciách, najprv ich odstráň alebo štítok zlúč"
                )));
            }
        }
        "tag_merge" => {
            let from = text_of_data(&op.data, "from_tag_id")?;
            let into = text_of_data(&op.data, "into_tag_id")?;
            if from == into {
                return Err(ModuleOpError::new("tag_merge: zdroj a cieľ sú totožný"));
            }
            if tag_row(conn, &op.book_id, &from)?.is_none() {
                return Err(ModuleOpError::new("tag_not_found: zdrojový štítok neexistuje"));
            }
            if tag_row(conn, &op.book_id, &into)?.is_none() {
                return Err(ModuleOpError::new("tag_not_found: cieľový štítok neexistuje"));
            }
        }
        "tag_attach" => {
            let id = text_of_data(&op.data, "tag_id")?;
            let tx = text_of_data(&op.data, "tx_id")?;
            let Some((name, active, _)) = tag_row(conn, &op.book_id, &id)? else {
                return Err(ModuleOpError::new("tag_not_found: štítok neexistuje"));
            };
            if active == 0 {
                return Err(ModuleOpError::new(format!(
                    "tag_inactive: neaktívny štítok '{name}' sa nedá priradiť (nové použitie je zakázané)"
                )));
            }
            if !tx_exists_live(conn, &op.book_id, &tx)? {
                return Err(ModuleOpError::new(
                    "txn_not_found: transakcia neexistuje alebo je v koši",
                ));
            }
        }
        "tag_detach" => {
            let id = text_of_data(&op.data, "tag_id")?;
            let tx = text_of_data(&op.data, "tx_id")?;
            let linked: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM fin_tx_tag WHERE book_id = ?1 AND tx_id = ?2 AND tag_id = ?3",
                    params![op.book_id, tx, id],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(|e| ModuleOpError::new(format!("tagky: {e}")))?;
            if linked == 0 {
                return Err(ModuleOpError::new(
                    "tag_not_attached: štítok na tejto transakcii nie je",
                ));
            }
        }
        _ => {}
    }
    Ok(())
}

fn text_of_data(data: &Value, key: &str) -> Result<String, ModuleOpError> {
    data.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| ModuleOpError::new(format!("tagky: {key} je povinne")))
}

// --- aplikácia (čistá deterministická funkcia, D-35) --------------------

pub fn apply(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    match op.op_type.as_str() {
        "tag_create" => apply_create(conn, op),
        "tag_update" => apply_update(conn, op),
        "tag_delete" => apply_delete(conn, op),
        "tag_merge" => apply_merge(conn, op),
        "tag_attach" => apply_attach(conn, op),
        "tag_detach" => apply_detach(conn, op),
        _ => Ok(()),
    }
}

fn apply_create(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    conn.execute(
        "INSERT INTO fin_tag (tag_id, book_id, name, active, created_at, created_by, version) \
         VALUES (?1, ?2, ?3, 1, ?4, ?5, 1)",
        params![
            text_of(op, "tag_id")?,
            op.book_id,
            text_of(op, "name")?,
            op.ts,
            op.by
        ],
    )?;
    Ok(())
}

fn apply_update(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    // jeden UPDATE pre obe polia: dva samostatné by zdvihli `version` dvakrát
    // a klient by videl skok, ktorý si nevie vysvetliť
    let name: Option<String> = op.data.get("name").and_then(Value::as_str).map(str::to_string);
    let active: Option<i64> = op.data.get("active").and_then(Value::as_bool).map(i64::from);
    conn.execute(
        "UPDATE fin_tag \
         SET name = COALESCE(?1, name), active = COALESCE(?2, active), version = version + 1 \
         WHERE book_id = ?3 AND tag_id = ?4",
        params![name, active, op.book_id, text_of(op, "tag_id")?],
    )?;
    Ok(())
}

fn apply_delete(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    conn.execute(
        "DELETE FROM fin_tag WHERE book_id = ?1 AND tag_id = ?2",
        params![op.book_id, text_of(op, "tag_id")?],
    )?;
    Ok(())
}

fn apply_merge(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let from = text_of(op, "from_tag_id")?;
    let into = text_of(op, "into_tag_id")?;
    // Presun použitia: `INSERT OR IGNORE` preto, že transakcia môže mať oba
    // štítky už pred zlúčením — bez IGNORE by primárny kľúč padol na operácii,
    // ktorá je inak platná.
    conn.execute(
        "INSERT OR IGNORE INTO fin_tx_tag (book_id, tx_id, tag_id) \
         SELECT book_id, tx_id, ?1 FROM fin_tx_tag WHERE book_id = ?2 AND tag_id = ?3",
        params![into, op.book_id, from],
    )?;
    conn.execute(
        "DELETE FROM fin_tx_tag WHERE book_id = ?1 AND tag_id = ?2",
        params![op.book_id, from],
    )?;
    conn.execute(
        "DELETE FROM fin_tag WHERE book_id = ?1 AND tag_id = ?2",
        params![op.book_id, from],
    )?;
    Ok(())
}

fn apply_attach(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    conn.execute(
        "INSERT OR IGNORE INTO fin_tx_tag (book_id, tx_id, tag_id) VALUES (?1, ?2, ?3)",
        params![op.book_id, text_of(op, "tx_id")?, text_of(op, "tag_id")?],
    )?;
    Ok(())
}

fn apply_detach(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    conn.execute(
        "DELETE FROM fin_tx_tag WHERE book_id = ?1 AND tx_id = ?2 AND tag_id = ?3",
        params![op.book_id, text_of(op, "tx_id")?, text_of(op, "tag_id")?],
    )?;
    Ok(())
}

// --- filter ------------------------------------------------------------

/// Filter zoznamu transakcií podľa štítkov. Karta: `TagA TagB` = **AND**,
/// `TagA|TagB` = **OR**. Medzera aj zvislíčka sú teda operátory, nie časti
/// názvu — preto pravidlá mena zakazujú oboje.
///
/// Vracia fragment `SQL` a viazané hodnoty. AND je jeden `EXISTS` na každý
/// štítok, OR je jeden `EXISTS` so zoznamom.
///
/// **Filter dostáva mená, nie ID** — karta píše `TagA TagB`, teda to, čo
/// človek napíše do poľa. Prvý pokus porovnával `tt.tag_id = ?` s menom a
/// vrátil prázdny zoznam: ID je UUID, takže sa nezhodlo nikdy. Mená sa
/// preto rozbaľujú cez slovník `fin_tag` a porovnávajú `lower(name)` —
/// rovnaká normalizácia ako unikátnosť v indexe.
pub fn filter_sql(terms: &[String], or: bool, start: usize) -> (String, Vec<String>) {
    if terms.is_empty() {
        return (String::new(), Vec::new());
    }
    if or {
        let marks = terms
            .iter()
            .enumerate()
            .map(|(i, _)| format!("?{}", start + i))
            .collect::<Vec<_>>()
            .join(", ");
        (
            format!(
                "AND EXISTS (SELECT 1 FROM fin_tx_tag tt JOIN fin_tag tg ON tg.book_id = tt.book_id AND tg.tag_id = tt.tag_id WHERE tt.book_id = t.book_id AND tt.tx_id = t.tx_id AND lower(tg.name) IN ({marks})) "
            ),
            terms.iter().map(|t| t.to_lowercase()).collect(),
        )
    } else {
        let mut sql = String::new();
        let mut vals = Vec::new();
        for (i, term) in terms.iter().enumerate() {
            sql.push_str(&format!(
                "AND EXISTS (SELECT 1 FROM fin_tx_tag tt JOIN fin_tag tg ON tg.book_id = tt.book_id AND tg.tag_id = tt.tag_id WHERE tt.book_id = t.book_id AND tt.tx_id = t.tx_id AND lower(tg.name) = ?{}) ",
                start + i
            ));
            // mená sa porovnávajú bez ohľadu na veľkosť písmen, teda
            // normalizujeme obe strany (index je na `lower(name)`)
            vals.push(term.to_lowercase());
        }
        (sql, vals)
    }
}

/// Rozdelenie reťazca filtera na (termíny, OR?). `|` znamená OR, medzera
/// AND. Prázdne kusy sa zahodia, aby `A| |B` neskončil ako chybový dopyt.
pub fn parse_filter(raw: &str) -> (Vec<String>, bool) {
    if raw.contains('|') {
        let v: Vec<String> = raw.split('|').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect();
        (v, true)
    } else {
        let v: Vec<String> = raw.split_whitespace().map(str::to_string).collect();
        (v, false)
    }
}

// --- súčet a rebuild ----------------------------------------------------

pub fn checksum_feed(
    feed: &mut dyn FnMut(&str, &str, usize) -> Result<(), StoreError>,
) -> Result<(), StoreError> {
    feed(
        "fin_tag",
        "SELECT tag_id, name, active, created_at, created_by, version \
         FROM fin_tag WHERE book_id = ?1 ORDER BY tag_id",
        6,
    )?;
    feed(
        "fin_tx_tag",
        "SELECT tx_id, tag_id FROM fin_tx_tag WHERE book_id = ?1 ORDER BY tx_id, tag_id",
        2,
    )
}

// **WI 296:** tu neboli `PURGE_SQL` / `PURGE_SQL_TAGS` / `COUNT_SQL` — nikto
// necitoval ani jeden a SQL duplikovali živú mazaciu cestu (`finance::PURGE_SQL`
// naviazaná v `modules/mod.rs`, per kniha inline rebuild wipe v `finance.rs`).
// Nech sa to nevráti: mŕtvy reťazec, ktorý vyzerá ako mechanizmus purgu, je past.
// Brána `tests/finance_wi295_purge_attachments.rs` drží kompletnosť modulu.
