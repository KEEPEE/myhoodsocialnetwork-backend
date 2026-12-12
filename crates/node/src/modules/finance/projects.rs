//! Projekty a nákladové strediská (F20.3, **WI 265**; doc 1127 §F20).
//!
//! Karta: kniha potrebuje **rozmer, cez ktorý sa peniaze zhlukujú** — projekt
//! (číslo zákazky, rekonštrukcia) a nákladové stredisko (kancelária, vozidlo).
//! Doteraz bol takým zhlukom len kategória (strom) a štítok (plochý slovník);
//! oboje je slovník **druhu** výdavku, nie **účelu**. Projekt je entita s
//! životným cyklom: vzniká, mení sa, ide do koša — a transakcia na neho
//! ukazuje voliteľným `project_id` (aditívne pole, nie nový OP_TYPE).
//!
//! Zásady, ktoré tento modul stráže:
//! - **D-35:** peniaze sú i64 v minimálnych jednotkách; agregácia transakcií
//!   (detail REST) sčítava `fin_transaction.amount` (i64), nikdy `f64`.
//!   `apply` je čistá deterministická funkcia logu — žiadne `now()`.
//! - **D-09:** kôš je `trashed_on`, nikdy `DELETE`. Meno viaže parciálny
//!   unikátny index `WHERE trashed_on IS NULL` — koš meno **uvoľní** (F18c
//!   vzor faktúr a kategórií).
//! - **D-37:** tvar validuje `validate_shape` (WS aj REST tou istou funkciou),
//!   stav a rolu `gate` — žiadne druhé pravidlá na REST ceste.
//! - **D-64/D-126:** odmietnutia majú menovité kódy (`project_name_exists`,
//!   `project_not_found`, `project_trashed`, `project_kind_immutable`,
//!   `project_exists`); statusy sú abeceda D-126 (forma dopytu 400,
//!   existencia referencie 404, konflikt so stavom knihy 409).
//! - **D-62:** číslo migrácie viaže poradie merge — vid komentár pri DDL.
//! - `kind` je na **update nemenný** (`project_kind_immutable`) — projekt a
//!   nákladové stredisko sú dva druhy jednej entity a premenuovanie medzi
//!   nimi by ticho prehodnotilo agregáty a unikátnosť mien v inom druhu.
//! - **Viazanie transakcie** (`project_id` na `txn_create`/`txn_update`)
//!   strážia [`check_project_ref`] — tá istá abeceda ako
//!   `categories::check_category_ref` (D-125): neznámy ani v koši nesmie byť
//!   nová referencia. Na rozdiel od kategórie pozná karta F20.3 **jeden**
//!   kód pre obe chyby (`project_not_found`, 404) — rovnaké rozhodnutie ako
//!   `counterparty_not_found` pri faktúrach (WI 262): referencia vedie do
//!   nikam, či už riadok chýba, alebo je v koši.

use super::fields::req_str;
use super::accounts::{is_iso_date, reject_unknown_keys, req_uuid, text_of};
use super::error_envelope::NOVE_PRIRADENIE_ZAKAZANE;
use super::{role_allows, FinOp, ModuleOpError, ParseMode, StoreError};
use rusqlite::{params, types::Value as SqlValue, Connection, OptionalExtension};
use serde_json::Value;

/// Migrácia **V18**.
///
/// **Číslo podľa poradia mergeov (D-62): D-153 (riaditeľ) viazuje
/// V18 priamo na tento rez (F20.3 projekty); F20.2-2 výdavky (M1) idú
/// ako V19 za ním. Ladder `1..=FIN_SCHEMA_VERSION` bez dier.** Ladder musí zostať bez dier
/// (`1..=FIN_SCHEMA_VERSION`), merané strážou
/// `d62_finance_ladder_matches_schema_version` a testom
/// `ladder_suvysly_1_a_18_a_tabulky_strict`.
///
/// DDL presne podľa karty (doc 1127 §F20): `fin_project` so `CHECK(kind IN
/// ('project','cost_center'))`, `note NOT NULL DEFAULT ''`, kôš `trashed_on`,
/// `STRICT`. Unikátnosť mena je **druhovo citlivá** a **case-insensitive**:
/// jeden parciálny index `(book_id, kind, lower(name)) WHERE trashed_on IS
/// NULL` — projekt «Kancelária» a nákladové stredisko «Kancelária» sú dve
/// rôzne entity (rovnaké rozhodnutie ako kind-split indexov faktúr, M1
/// #3237), a koš meno uvoľní (parciálna podmienka, D-09). Brána to isté
/// pravidlo overuje pred appendom, aby dôvod bol menovito
/// `project_name_exists` a nie chyba indexu.
///
/// `ALTER TABLE fin_transaction ADD COLUMN project_id TEXT` — aditívne pole
/// (karta: väzba je voliteľná, `kind` obmedzenie nedáva).
///
/// **Rozhodnutie: `FIN_PROJECTION_VERSION` nerastie (ostáva 13).** Dôkaz,
/// nie dohad: `accounts::checksum_feed` (`accounts.rs`, feed
/// `fin_transaction`) hashuje **pevný zoznam stĺpcov** —
/// `SELECT tx_id, account_id, date, amount, category_id, payee_id, note,
/// status, trashed_on, created_at, created_by, version, followup` (13
/// stĺpcov), **nie** `SELECT *`. Nový stĺpec `project_id` sa do tohto
/// zoznamu nedostal a nedostane — pridanie stĺpca, ktorý feed nečíta,
/// definíciu súčtu **nemení**, takže staré cache súčty zostávajú platné a
/// bump by bol klamstvo (predchádzajúci vzor: WI 263 `fin_transfer_link`,
/// komentár v `finance.rs`: „Nemení čítania kníh (feed) →
/// `FIN_PROJECTION_VERSION` nerastie“). Rovnaký dôvod, prečo sa feed
/// `fin_project` nepridáva: karta F20.3 ho neukladá do súčtu a pridanie
/// nového feedu by definíciu súčtu zmenilo a bump vyvolalo — vedome sa tak
/// rozhodlo **nie** (rovnaké rozhodnutie drží `fin_transfer_link`).
/// Rebuild projekcie `fin_project` aj `project_id` prehráva z logu bez
/// dotyku do súčtu.
pub const MIGRATION_V18: &str = "
CREATE TABLE fin_project (
  book_id    TEXT NOT NULL,
  project_id TEXT NOT NULL,
  kind       TEXT NOT NULL CHECK(kind IN ('project','cost_center')),
  name       TEXT NOT NULL,
  note       TEXT NOT NULL DEFAULT '',
  trashed_on TEXT,
  PRIMARY KEY (book_id, project_id)
) STRICT;
CREATE UNIQUE INDEX fin_project_name ON fin_project (book_id, kind, lower(name)) WHERE trashed_on IS NULL;
ALTER TABLE fin_transaction ADD COLUMN project_id TEXT;
";

/// Ladder-entry alias (stabilné meno migrácie podľa karty).
pub fn migration_v18_projects() -> &'static str {
    MIGRATION_V18
}

pub const PROJECT_OP_TYPES: [&str; 2] = ["project_create", "project_update"];

pub fn is_project_op(op_type: &str) -> bool {
    PROJECT_OP_TYPES.contains(&op_type)
}

/// Dĺžkové stropy podľa karty: `name` 100 (rovnaký dôvod ako `MAX_NAME` pri
/// príjemcoch — bez stropu by 1 MB «meno» znehodnotilo index aj výpis),
/// `note` 500 (tá istá abeceda ako `invoice_note`).
const MAX_NAME: usize = 100;
const MAX_NOTE: usize = 500;

// --- tvary (bez prístupu k DB) --------------------------------------------

/// `kind` je uzavretý výčet. Zlyhanie má vlastný kód (`project_kind`), nie
/// fallback `rejected` — FE vetví podľa kódu (D-68).
fn req_kind(data: &Value, key: &str) -> Result<String, ModuleOpError> {
    let s = req_str(data, key)?;
    if !matches!(s, "project" | "cost_center") {
        return Err(ModuleOpError::new(
            "project_kind: kind musi byt 'project' alebo 'cost_center'",
        ));
    }
    Ok(s.to_string())
}

/// Meno: povinný neprázdny reťazec bez riadiacich znakov, strop `MAX_NAME`.
/// Uložené je **orezané** — brána počítala kolíziu s tou istou hodnotou
/// (rovnaké pravidlo ako `req_number` pri faktúrach a `valid_payee_name` pri
/// príjemcoch).
fn req_name(data: &Value, key: &str) -> Result<String, ModuleOpError> {
    let s = req_str(data, key)?;
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_NAME {
        return Err(ModuleOpError::new(format!(
            "project_name: {key} musi byt 1..{MAX_NAME} znakov (vratane medzier)"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(ModuleOpError::new(
            "project_name: meno nesmie obsahovat riadiace znaky",
        ));
    }
    Ok(trimmed.to_string())
}

/// `note`: voliteľná, strop 500, bez riadiacich znakov okrem newline (tá
/// istá abeceda ako `invoice_note_text` pri faktúrach). `null` = vymazanie na `''`
/// (stĺpec je NOT NULL DEFAULT ” — nedá sa vymazať do NULL).
fn check_project_note(data: &Value, key: &str) -> Result<(), ModuleOpError> {
    match data.get(key) {
        None | Some(Value::Null) => Ok(()),
        Some(Value::String(s)) => {
            if s.chars().count() > MAX_NOTE {
                return Err(ModuleOpError::new(format!(
                    "project_note: {key} muze mat najviac {MAX_NOTE} znakov"
                )));
            }
            if s.chars().any(|c| c.is_control() && c != '\n') {
                return Err(ModuleOpError::new(
                    "project_note: poznamka nesmie obsahovat riadiace znaky okrem newline",
                ));
            }
            Ok(())
        }
        Some(_) => Err(ModuleOpError::new(format!(
            "project_note: {key} musi byt retazec alebo null"
        ))),
    }
}

/// Dátum koša (`trashed_on`): reťazec = dátum vyhodenia, `null` = obnova,
/// absencia = žiadna zmena (F18c). Formát strážia `project_date` (400).
fn opt_date_of(data: &Value, key: &str) -> Result<(), ModuleOpError> {
    match data.get(key) {
        None | Some(Value::Null) => Ok(()),
        Some(Value::String(s)) => {
            if !is_iso_date(s) {
                return Err(ModuleOpError::new(format!(
                    "project_date: {key} musi byt ISO datum YYYY-MM-DD"
                )));
            }
            Ok(())
        }
        Some(_) => Err(ModuleOpError::new(format!(
            "project_date: {key} musi byt retazec alebo null"
        ))),
    }
}

/// Tvar platí v **Live aj Replay** režime (rozhodnutie #1788); jediná
/// Replay-vetva je v `reject_unknown_keys` (stráž neznámych kľúčov), aby
/// historický log šiel vždy prehrať.
pub fn validate_shape(op_type: &str, data: &Value, mode: ParseMode) -> Result<(), ModuleOpError> {
    match op_type {
        "project_create" => {
            // `project_id` je UUID, ktoré nesie **operácia** (D-35): REST ho
            // doplní, ak klient neposlal (`rest_projects::create_project`),
            // WS ho posiela. Generovať ID až pri aplikácii by znamenalo, že
            // replay vytvorí iné ID — projekcia by prestala byť funkciou
            // logu (rovnaké pravidlo ako `invoice_id`, WI 262).
            req_uuid(data, "project_id")?;
            req_kind(data, "kind")?;
            req_name(data, "name")?;
            check_project_note(data, "note")?;
            reject_unknown_keys(data, &["project_id", "kind", "name", "note"], mode)?;
        }
        "project_update" => {
            req_uuid(data, "project_id")?;
            // `kind` je na **update nemenný** — aplikácia ho neprepisuje a
            // brána ho odmietne, ak sa nezhoduje s uloženým
            // (`project_kind_immutable`, rovnaká abeceda ako
            // `invoice_kind_immutable` a `type_immutable` pri účtoch).
            // Tvarovo tu len overíme, že prítomná hodnota je známy výčet.
            if data.get("kind").is_some() {
                req_kind(data, "kind")?;
            }
            if data.get("name").is_some() {
                req_name(data, "name")?;
            }
            check_project_note(data, "note")?;
            if data.get("trashed_on").is_some() {
                opt_date_of(data, "trashed_on")?;
            }
            reject_unknown_keys(
                data,
                &["project_id", "kind", "name", "note", "trashed_on"],
                mode,
            )?;
        }
        _ => {}
    }
    Ok(())
}

// --- čítanie ------------------------------------------------------------

/// `(kind, name, trashed_on)` projektu, `None` = v projekcii nie je.
fn project_row(
    conn: &Connection,
    book_id: &str,
    project_id: &str,
) -> Result<Option<(String, String, Option<String>)>, ModuleOpError> {
    conn.query_row(
        "SELECT kind, name, trashed_on FROM fin_project WHERE book_id = ?1 AND project_id = ?2",
        params![book_id, project_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .optional()
    .map_err(|e| ModuleOpError::new(format!("projekty: {e}")))
}

/// Kolízia mena v tom istom druhu a knihe, **bez ohľadu na veľkosť písmen**,
/// len živé riadky (koš meno uvoľňuje, D-09). `exclude` vylúči samotný
/// projekt pri premenovaní — meno samého seba nie je duplicita.
fn name_conflict(
    conn: &Connection,
    book_id: &str,
    kind: &str,
    name: &str,
    exclude: Option<&str>,
) -> Result<bool, ModuleOpError> {
    let found: Option<String> = conn
        .query_row(
            "SELECT project_id FROM fin_project \
             WHERE book_id = ?1 AND kind = ?2 AND lower(name) = lower(?3) \
               AND trashed_on IS NULL AND project_id <> ?4 \
             LIMIT 1",
            params![book_id, kind, name, exclude.unwrap_or("")],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| ModuleOpError::new(format!("projekty: {e}")))?;
    Ok(found.is_some())
}

// --- brána --------------------------------------------------------------

pub fn gate(
    conn: &Connection,
    op: &FinOp,
    author: &str,
    book_known: bool,
) -> Result<(), ModuleOpError> {
    if !is_project_op(&op.op_type) {
        return Ok(());
    }
    if !book_known {
        return Err(ModuleOpError::new("book_not_found: kniha neexistuje"));
    }
    // rovnaké čítanie role ako `accounts::gate`, `invoices::gate` — iná
    // cesta by mohla povoliť niečo, čo druhá zamietla (D-37).
    let role = super::member_role(conn, &op.book_id, author)
        .map_err(|e| ModuleOpError::new(e.to_string()))?
        .unwrap_or_default();
    let role = super::canonical_role(&role);
    let action = op.op_type.as_str();
    if !role_allows(role, action) {
        // projekty **nespravuje** slovník (owner+manager), ale nezapisuje
        // ich ani Člen — matica je owner|manager|accountant (karta F20.3).
        // Kód je `not_member` (nie `not_manager`), lebo
        // `require_action` nepozná project operácie ako manage-op a WS aj
        // REST musia hlásiť ten istý kód (D-37).
        return Err(ModuleOpError::new(format!(
            "not_member: role {role} nesmie {action} (projekty zapisuje len Vlastnik/Spravca/Uctovnik)"
        )));
    }

    match action {
        "project_create" => {
            let id = req_uuid(&op.data, "project_id")?;
            let kind = req_kind(&op.data, "kind")?;
            let name = req_name(&op.data, "name")?;
            if project_row(conn, &op.book_id, &id)?.is_some() {
                return Err(ModuleOpError::new(
                    "project_exists: project_id sa uz pouziva",
                ));
            }
            if name_conflict(conn, &op.book_id, &kind, &name, None)? {
                return Err(ModuleOpError::new(format!(
                    "project_name_exists: meno '{name}' v knihe uz existuje (druh {kind}, bez ohladu na velkost pismen)"
                )));
            }
        }
        "project_update" => {
            let id = req_uuid(&op.data, "project_id")?;
            let Some((stored_kind, stored_name, trashed)) = project_row(conn, &op.book_id, &id)?
            else {
                return Err(ModuleOpError::new(
                    "project_not_found: projekt v knihe neexistuje",
                ));
            };
            // **Kôš (F18c):** update projektu v koši je `project_trashed`
            // — okrem obnovy, ktorá je presne tá operácia, čo z koša von
            // (`trashed_on: null`, vzor `invoice_update`).
            let restore = matches!(op.data.get("trashed_on"), Some(Value::Null));
            if let Some(date) = trashed {
                if !restore {
                    return Err(ModuleOpError::new(format!(
                        "project_trashed: projekt je v koši (od {date}) — obnov ho a až potom meň"
                    )));
                }
                // **Obnova je návrat do živého indexu:** kôš meno uvoľnil
                // (parciálny index) a medzitým ho mohol zobrať nový
                // projekt. Návrat by dvom živým riadkom dal to isté meno —
                // DB by to zamietla `UNIQUE` bez menovitého kódu. Brána
                // to volá pred aplikáciou a odpovie tou istou abecedou
                // ako pri premenovaní (`project_name_exists`, 409).
                if name_conflict(conn, &op.book_id, &stored_kind, &stored_name, Some(&id))? {
                    return Err(ModuleOpError::new(format!(
                        "project_name_exists: meno '{stored_name}' je uz obsadene (druh {stored_kind}) — obnovu nie je mozne dokoncit"
                    )));
                }
            }
            // **`kind` je nemenný** (karta): aplikácia ho neprepisuje a
            // brána odmietne zmenu druhu menovitým kódom. Prítomný a zhodný
            // je len potvrdenie (rovnaká abeceda ako `invoice_kind_immutable`).
            if op.data.get("kind").is_some() {
                let new_kind = req_kind(&op.data, "kind")?;
                if new_kind != stored_kind {
                    return Err(ModuleOpError::new(format!(
                        "project_kind_immutable: kind je ulozeny ako '{stored_kind}', zmena na '{new_kind}' nie je mozna (projekt a nakladove stredisko su dva druhy)"
                    )));
                }
            }
            // Premenovanie: kolízia mena v tom istom druhu, vylúčený vlastný
            // riadok (meno samého seba nie je duplicita). Druh pre kolíziu
            // je **uložený** — `kind` sa nemení.
            if op.data.get("name").is_some() {
                let name = req_name(&op.data, "name")?;
                if name_conflict(conn, &op.book_id, &stored_kind, &name, Some(&id))? {
                    return Err(ModuleOpError::new(format!(
                        "project_name_exists: meno '{name}' v knihe uz existuje (druh {stored_kind}, bez ohladu na velkost pismen)"
                    )));
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// **Viazanie transakcie na projekt** (aditívne pole `project_id` na
/// `txn_create`/`txn_update`). Tá istá abeceda ako
/// [`super::categories::check_category_ref`] (D-125): nová referencia nesmie
/// viesť do nikam ani do koša. Karta F20.3 pozná pre obe chyby **jeden**
/// kód `project_not_found` (404) — rovnaké rozhodnutie ako
/// `counterparty_not_found` pri faktúrach (WI 262): riadok chýba, alebo je
/// v koši, oboje je «referencia neexistuje pre nové viazanie».
///
/// `None` (pole neprišlo) a `null` (odväzovanie) sú povolené vždy — kôš
/// nesmie brániť tomu, aby sa transakcia projektu zbavila (D-64: absencia
/// nie je vymazanie; brána sa volá len keď klient poslal nenulovú hodnotu).
pub fn check_project_ref(
    conn: &Connection,
    book_id: &str,
    raw: Option<&Value>,
) -> Result<(), ModuleOpError> {
    let Some(v) = raw else { return Ok(()) };
    if v.is_null() {
        return Ok(());
    }
    let Some(id) = v.as_str() else {
        // tvar už strážil `validate_shape` (`opt_uuid`); sem sa dostane len
        // niečo, čo nie je reťazec — to je tvarová chyba, hlásime hlasne.
        return Err(ModuleOpError::new("project_id musi byt UUID alebo null"));
    };
    if id.is_empty() {
        return Ok(());
    }
    let trashed: Option<Option<String>> = conn
        .query_row(
            "SELECT trashed_on FROM fin_project WHERE book_id = ?1 AND project_id = ?2",
            params![book_id, id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| ModuleOpError::new(format!("projekty: {e}")))?;
    let Some(trashed) = trashed else {
        return Err(ModuleOpError::new(format!(
            "project_not_found: projekt {id} v knihe neexistuje — {NOVE_PRIRADENIE_ZAKAZANE}"
        )));
    };
    if let Some(date) = trashed {
        return Err(ModuleOpError::new(format!(
            "project_not_found: projekt {id} je v koši (od {date}) — {NOVE_PRIRADENIE_ZAKAZANE}"
        )));
    }
    Ok(())
}

// --- aplikácia ----------------------------------------------------------

/// Čistá deterministická funkcia `op` (D-35): žiadne `now()`, žiadny dopočet.
/// Idempotenciu drží `fin_applied_op` nad týmto volaním.
pub fn apply(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    match op.op_type.as_str() {
        "project_create" => apply_create(conn, op),
        "project_update" => apply_update(conn, op),
        _ => Ok(()),
    }
}

fn apply_create(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let name = op
        .data
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    conn.execute(
        "INSERT INTO fin_project (book_id, project_id, kind, name, note) VALUES (?1,?2,?3,?4,?5)",
        params![
            op.book_id,
            text_of(op, "project_id")?,
            text_of(op, "kind")?,
            name,
            // `note`: NOT NULL DEFAULT ” — chýbajúce pole aj `null` sú
            // prázdny reťazec (nie NULL, stĺpec NULL nepripúšťa).
            op.data
                .get("note")
                .and_then(Value::as_str)
                .unwrap_or_default()
        ],
    )?;
    Ok(())
}

/// **Parciálny update:** chýbajúci kľúč = no-op (D-64), prítomný kľúč =
/// nastaviť; `note` na `null` vymaže na `''`, `trashed_on` na `null`
/// obnoví z koša. `kind` sa **neprepisuje nikdy** (brána povolila len
/// potvrdenie). Ani jeden SET = žiadny UPDATE (rovnaké správanie ako
/// `invoices::apply_update`).
fn apply_update(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let id = text_of(op, "project_id")?;
    let mut sets: Vec<String> = Vec::new();
    let mut vals: Vec<SqlValue> = Vec::new();

    if op.data.get("name").is_some() {
        let name = op
            .data
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_string();
        sets.push(format!("name = ?{}", vals.len() + 1));
        vals.push(SqlValue::Text(name));
    }
    if op.data.get("note").is_some() {
        let note = op
            .data
            .get("note")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        sets.push(format!("note = ?{}", vals.len() + 1));
        vals.push(SqlValue::Text(note));
    }
    if op.data.get("trashed_on").is_some() {
        let trashed = op
            .data
            .get("trashed_on")
            .and_then(Value::as_str)
            .map(str::to_string);
        sets.push(format!("trashed_on = ?{}", vals.len() + 1));
        vals.push(match trashed {
            Some(s) => SqlValue::Text(s),
            None => SqlValue::Null,
        });
    }

    if !sets.is_empty() {
        let sql = format!(
            "UPDATE fin_project SET {} WHERE book_id = ?{} AND project_id = ?{}",
            sets.join(", "),
            vals.len() + 1,
            vals.len() + 2
        );
        vals.push(SqlValue::Text(op.book_id.clone()));
        vals.push(SqlValue::Text(id));
        let refs: Vec<&dyn rusqlite::ToSql> =
            vals.iter().map(|v| v as &dyn rusqlite::ToSql).collect();
        conn.execute(&sql, refs.as_slice())?;
    }
    Ok(())
}

// --- unit tests tvarov --------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn shape(op: &str, data: Value) -> Result<(), ModuleOpError> {
        validate_shape(op, &data, ParseMode::Live)
    }

    /// Kód odmietnutia = text pred prvou dvojbodkou (D-64: menovité kódy).
    fn code(e: ModuleOpError) -> String {
        e.reason.split(':').next().unwrap_or("").to_string()
    }

    const ID: &str = "0f0f0f0f-0f0f-4f0f-8f0f-0f0f0f0f0f0f";

    fn good_create() -> Value {
        json!({
            "project_id": ID,
            "kind": "project",
            "name": "Rekonstrukcia",
            "note": "faza 1"
        })
    }

    #[test]
    fn create_happy_path_prejde() {
        assert!(shape("project_create", good_create()).is_ok());
        // `note` je voliteľná.
        let mut v = good_create();
        v.as_object_mut().unwrap().remove("note");
        assert!(shape("project_create", v).is_ok());
    }

    #[test]
    fn kind_uzavreny_vycet() {
        for bad in ["projekt", "cost-center", "PROJECT", ""] {
            let mut v = good_create();
            v["kind"] = json!(bad);
            let e = shape("project_create", v).unwrap_err();
            assert_eq!(code(e), "project_kind", "kind {bad}");
        }
        for good in ["project", "cost_center"] {
            let mut v = good_create();
            v["kind"] = json!(good);
            assert!(shape("project_create", v).is_ok(), "kind {good}");
        }
    }

    #[test]
    fn name_povinny_neprazdny_strop_100() {
        for bad in ["", "   ", "\u{1}"] {
            let mut v = good_create();
            v["name"] = json!(bad);
            let e = shape("project_create", v).unwrap_err();
            assert_eq!(code(e), "project_name", "name {bad:?}");
        }
        let mut v = good_create();
        v["name"] = json!("x".repeat(101));
        assert_eq!(
            code(shape("project_create", v).unwrap_err()),
            "project_name"
        );
        let mut v = good_create();
        v["name"] = json!("x".repeat(100));
        assert!(shape("project_create", v).is_ok());
    }

    #[test]
    fn note_strop_500_a_control_znaky() {
        let mut v = good_create();
        v["note"] = json!("x".repeat(501));
        assert_eq!(
            code(shape("project_create", v).unwrap_err()),
            "project_note"
        );
        let mut v = good_create();
        v["note"] = json!("x".repeat(500));
        assert!(shape("project_create", v).is_ok());
        let mut v = good_create();
        v["note"] = json!("riadok1\nriadok2");
        assert!(shape("project_create", v).is_ok(), "newline je povoleny");
        let mut v = good_create();
        v["note"] = json!("tab\t");
        assert_eq!(
            code(shape("project_create", v).unwrap_err()),
            "project_note"
        );
    }

    #[test]
    fn project_id_musi_byt_uuid() {
        let mut v = good_create();
        v["project_id"] = json!("not-a-uuid");
        let e = shape("project_create", v).unwrap_err();
        assert!(e.reason.contains("UUID"), "{e:?}");
        let mut v = good_create();
        v["project_id"] = json!(null);
        assert!(shape("project_create", v).is_err());
    }

    #[test]
    fn update_parcialny_a_trashed_on() {
        // absencia = no-op: stačí ID.
        assert!(shape("project_update", json!({"project_id": ID})).is_ok());
        // `trashed_on`: dátum, null (obnova), zlý formát hlasný kód.
        assert!(shape(
            "project_update",
            json!({"project_id": ID, "trashed_on": "2026-01-15"})
        )
        .is_ok());
        assert!(shape(
            "project_update",
            json!({"project_id": ID, "trashed_on": null})
        )
        .is_ok());
        let e = shape(
            "project_update",
            json!({"project_id": ID, "trashed_on": "15.01.2026"}),
        )
        .unwrap_err();
        assert_eq!(code(e), "project_date");
    }

    #[test]
    fn update_kind_tvarovo_znamy_vycet() {
        // tvarovo prejde aj zhodný aj iný druh — nemennosť rozhoduje brána,
        // nie tvar (rovnaká hierarchija ako `invoice_kind_immutable`).
        assert!(shape(
            "project_update",
            json!({"project_id": ID, "kind": "cost_center"})
        )
        .is_ok());
        let e = shape(
            "project_update",
            json!({"project_id": ID, "kind": "projekt"}),
        )
        .unwrap_err();
        assert_eq!(code(e), "project_kind");
    }

    #[test]
    fn neznamy_kluc_odmietnuty_live_povoleny_replay() {
        let mut v = good_create();
        v["farva"] = json!(1);
        let e = shape("project_create", v.clone()).unwrap_err();
        assert_eq!(code(e), "unknown_field");
        // Replay: historický log sa musí prehrať vždy (rozhodnutie #1788).
        assert!(validate_shape("project_create", &v, ParseMode::Replay).is_ok());
    }
}
