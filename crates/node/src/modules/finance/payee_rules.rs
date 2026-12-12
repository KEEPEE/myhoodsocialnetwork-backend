//! Učiace sa rules pre rozpoznanie príjemcu/kategórie z popisov
//! (F18i / MYHSN-102, WI 569 rez 1 — BE úložisko + API).
//!
//! Karta: „Pravidlá rozpoznania príjemcu a kategórie z popisu (napr.
//! obchodné reťazce, energie, telekomunikácie) — editovateľné, učia sa z
//! opráv používateľa (vzory príjemcov F18e)." Rez 1 je úložisko a API;
//! aplikácia pri importe (rez 2) a učenie z opráv (rez 3) stoja na tej istej
//! tabuľke.
//!
//! Dizajn (AC director-a #7135):
//! - Jedna tabuľka `fin_rule` na knihu: vzor (úlomok popisu), cieľ
//!   (`payee_id` / `category_id` — aspoň jeden), priorita, príznak
//!   zapnutia, zdroj `manual|learned`, počet použitia a časy.
//! - Zmeny idú cez operácie (`rule_create` / `rule_update` / `rule_delete`),
//!   aplikácia je čistá deterministická funkcia (D-35), tvar stráž
//!   `validate_shape` a stav+rola `gate` — tie isté funkcie pre WS aj REST
//!   (D-37, žiadne druhé pravidlá na REST ceste).
//! - D-09: `rule_delete` riadok nemaže, len vypne (`enabled = 0`) — rovnako
//!   ako `payee_trash`.
//! - Zápis len Owner/Správca (matica `role_allows` — rovnaký riadok ako
//!   slovník príjemcov; AC: „zápis len rola s právom upravovať knihu").
//! - `use_count` nezapisujú operácie — inkrementuje ho rez 2 pri aplikácii
//!   importu, idempotentne cez `fin_applied_op` (D-35).
//! - **Rez 2 (aplikácia pri importe) je implementovaný nižšie v tomto
//!   súbore**: `normalize_for_match` + `match_rule_for_descriptions`
//!   (dizajn doc #7135 — malé písmená, bez diakritiky/čísiel/VS).
//!
//! Clean room: kód MMEX sa nečíta; správanie podľa manuálu/doc 1019
//! (AC #7135).

use super::accounts::{ensure_version, reject_unknown_keys, req_uuid, text_of};
use super::{role_allows, FinOp, ModuleOpError, ParseMode, StoreError};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

/// Migrácia **V31** (D-62: číslo migrácie = poradie merge; V30 patrí
/// `book_rates`, zlúčená skôr). Aditívna — nová tabuľka + index, žiadny
/// publikovaný formát sa nemení. **Prísna lane (migrácia): merge až po OK
/// druhého manažéra** (D-100 / D-120 / D-147).
pub const MIGRATION_V31: &str = "
CREATE TABLE fin_rule (
  rule_id     TEXT    NOT NULL,
  book_id     TEXT    NOT NULL,
  -- Vzor tak, ako ho napísal používateľ alebo uzol; normalizáciu na
  -- porovnanie (malé písmená, bez diakritiky, bez čísiel/dátumov/VS)
  -- robí až rez 2 pri aplikácii — tu strážime len tvar.
  pattern     TEXT    NOT NULL,
  payee_id    TEXT,
  category_id TEXT,
  priority    INTEGER NOT NULL DEFAULT 0,
  -- D-09: vypnutie nikdy nemaže. `enabled = 0` je stav, nie absencia
  -- riadku; `rule_delete` vedie tiež sem (rovnako ako `payee_trash`).
  enabled     INTEGER NOT NULL DEFAULT 1,
  source      TEXT    NOT NULL,
  use_count   INTEGER NOT NULL DEFAULT 0,
  created_at  INTEGER NOT NULL,
  updated_at  INTEGER NOT NULL,
  version     INTEGER NOT NULL DEFAULT 1,
  PRIMARY KEY (book_id, rule_id)
) STRICT;
CREATE INDEX fin_rule_book ON fin_rule (book_id, enabled, priority);
";

/// Operácie slovníka pravidiel. Musia byť v tomto zozname, lebo `parse_op`,
/// `gate_op` aj `apply_op` dispatchujú cez `is_rule_op` — vlastná vetva v
/// `finance.rs` by znamenala druhé pravidlá pre tú istú operáciu (D-37).
pub const RULE_OP_TYPES: [&str; 3] =
    ["rule_create", "rule_update", "rule_delete"];

/// Všetky tri operácie menia samotnú entitu (slovník) — rozhodujú len o
/// **chybovom kóde** (`not_manager` vs `not_member`); matica rolí je v
/// `role_allows`, duplicovať ju tu by znamenala dve pravdy o jednom pravidle
/// (rovnaká úvaha ako pri `MANAGE_PAYEE_OPS`).
pub const MANAGE_RULE_OPS: [&str; 3] =
    ["rule_create", "rule_update", "rule_delete"];

pub fn is_rule_op(op_type: &str) -> bool {
    RULE_OP_TYPES.contains(&op_type)
}

pub fn is_manage_rule_op(op_type: &str) -> bool {
    MANAGE_RULE_OPS.contains(&op_type)
}

/// Strop dĺžky vzoru. Pravidlo je úlomok popisu (meno obchodu, reťazec),
/// nie veta; bez stropu by jeden 1 MB vzor znehodnotil index aj výpis
/// (rovnaký dôvod ako `MAX_NAME` príjemcu — 200, tu 500, lebo vzor
/// môže byť aj kratšia veta s diakritikou).
const MAX_PATTERN: usize = 500;

/// Zdroj pravidla — uzatvorená množina (AC #7135): `manual` (človek) a
/// `learned` (uczí sa z opráv, rez 3).
const SOURCES: [&str; 2] = ["manual", "learned"];

fn valid_pattern(data: &Value, key: &str) -> Result<String, ModuleOpError> {
    let s = data
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ModuleOpError::new(format!("rule: {key} musí byť neprázdny reťazec"))
        })?;
    if s.chars().count() > MAX_PATTERN {
        return Err(ModuleOpError::new(format!(
            "rule: {key} má najviac {MAX_PATTERN} znakov"
        )));
    }
    Ok(s.to_string())
}

fn valid_source(data: &Value) -> Result<String, ModuleOpError> {
    let s = data.get("source").and_then(Value::as_str).ok_or_else(|| {
        ModuleOpError::new("rule_create: source je povinný (manual|learned)")
    })?;
    if !SOURCES.contains(&s) {
        return Err(ModuleOpError::new(format!(
            "rule: source '{s}' nie je manual|learned"
        )));
    }
    Ok(s.to_string())
}

/// Voliteľný UUID field: absencia alebo `null` = nie je vypĺňaný; ak je,
/// musí byť UUID. Invalidné UUID dostane rovnaký menovitý kód ako
/// povinné pole (`req_uuid`), aby klient nedostal dva dialekty jednej chyby.
fn opt_uuid_field(data: &Value, key: &str) -> Result<(), ModuleOpError> {
    match data.get(key) {
        None | Some(Value::Null) => Ok(()),
        Some(_) => req_uuid(data, key).map(|_| ()),
    }
}

/// **Štruktúrna** validácia tvaru operácie (D-37 — tú istú funkciu volá
/// WS aj REST cesta). Stav (existencia rule, verzia) a rola rieši `gate`.
pub fn validate_shape(
    op_type: &str,
    data: &Value,
    mode: ParseMode,
) -> Result<(), ModuleOpError> {
    match op_type {
        "rule_create" => {
            req_uuid(data, "rule_id")?;
            valid_pattern(data, "pattern")?;
            valid_source(data)?;
            opt_uuid_field(data, "payee_id")?;
            opt_uuid_field(data, "category_id")?;
            // Aspoň jeden cieľ — pravidlo bez cieľa nicomu nepriradí.
            let ma_priemcu = data
                .get("payee_id")
                .is_some_and(|v| !v.is_null());
            let ma_kategoriu = data
                .get("category_id")
                .is_some_and(|v| !v.is_null());
            if !ma_priemcu && !ma_kategoriu {
                return Err(ModuleOpError::new(
                    "rule_create: treba aspon jeden z payee_id | category_id",
                ));
            }
            if let Some(v) = data.get("priority") {
                if !v.is_i64() {
                    return Err(ModuleOpError::new(
                        "rule_create: priority je celé číslo",
                    ));
                }
            }
            if let Some(v) = data.get("enabled") {
                if !v.is_boolean() {
                    return Err(ModuleOpError::new(
                        "rule_create: enabled je boolean",
                    ));
                }
            }
            reject_unknown_keys(
                data,
                &[
                    "rule_id",
                    "pattern",
                    "payee_id",
                    "category_id",
                    "priority",
                    "enabled",
                    "source",
                    // **WI 569 rez 3:** `apply_plan` pečaťou `batch_id`
                    // každú operáciu plánu (WI 300) — učenie z opráv
                    // importu posiela `rule_create` v pláne, preto kľúč
                    // musí byť na ŽIVEJ ceste pripustený (rovnaký vzor
                    // ako 8 typov WI 300/347/354). REST cesta kľúč
                    // neposiela — podvrhnutie ostáva closed (deny).
                    "batch_id",
                ],
                mode,
            )?;
        }
        "rule_update" => {
            req_uuid(data, "rule_id")?;
            if data.get("pattern").is_some() {
                valid_pattern(data, "pattern")?;
            }
            opt_uuid_field(data, "payee_id")?;
            opt_uuid_field(data, "category_id")?;
            if let Some(v) = data.get("priority") {
                if !v.is_i64() {
                    return Err(ModuleOpError::new(
                        "rule_update: priority je celé číslo",
                    ));
                }
            }
            if let Some(v) = data.get("enabled") {
                if !v.is_boolean() {
                    return Err(ModuleOpError::new(
                        "rule_update: enabled je boolean",
                    ));
                }
            }
            // Prázdny update by zdvihol `version` bez zmeny — klient by
            // videl skok, ktorý si nevie vysvetliť (rovnaké pravidlo ako
            // `payee_update`). `source` sa updateom nemení — zdroj je
            // identita pravidla (manual created stays manual).
            let zmena = ["pattern", "payee_id", "category_id", "priority", "enabled"]
                .iter()
                .any(|k| data.get(*k).is_some());
            if !zmena {
                return Err(ModuleOpError::new(
                    "rule_update: treba aspon jedno z pattern | payee_id | category_id | priority | enabled",
                ));
            }
            reject_unknown_keys(
                data,
                &[
                    "rule_id",
                    "pattern",
                    "payee_id",
                    "category_id",
                    "priority",
                    "enabled",
                ],
                mode,
            )?;
        }
        "rule_delete" => {
            req_uuid(data, "rule_id")?;
            // **WI 569 rez 3:** náhrada learned pravidla (rovnaký vzor,
            // iný cieľ) posiela v importovom pláne `rule_delete` +
            // `rule_create`; `apply_plan` pečaťou `batch_id` každú
            // operáciu, preto kľúč pripúšťame (REST ho neposiela).
            reject_unknown_keys(data, &["rule_id", "batch_id"], mode)?;
        }
        _ => {}
    }
    Ok(())
}

/// Stavová + rolová brána (D-37 — rovnaká funkcia pre WS aj REST).
/// Číta rolu rovnako ako `accounts::gate` a `payees::gate`: iná cesta by
/// mohla povoliť niečo, čo druhá zamietla.
pub fn gate(
    conn: &Connection,
    op: &FinOp,
    author: &str,
    book_known: bool,
) -> Result<(), ModuleOpError> {
    if !is_rule_op(&op.op_type) {
        return Ok(());
    }
    if !book_known {
        return Err(ModuleOpError::new("book_not_found: kniha neexistuje"));
    }
    let role = super::member_role(conn, &op.book_id, author)
        .map_err(|e| ModuleOpError::new(e.to_string()))?
        .unwrap_or_default();
    let role = super::canonical_role(&role);
    let action = op.op_type.as_str();
    if !role_allows(role, action) {
        return Err(ModuleOpError::new(format!(
            "not_manager: role {role} nesmie {action}"
        )));
    }

    match action {
        "rule_create" => {
            // Brána neverí, že validácia tvaru prebehla — volá sa aj z
            // ciest, kde ju volal niekto iný (rovnaký vzor ako `payees::gate`).
            req_uuid(&op.data, "rule_id")?;
            valid_pattern(&op.data, "pattern")?;
            valid_source(&op.data)?;
            opt_uuid_field(&op.data, "payee_id")?;
            opt_uuid_field(&op.data, "category_id")?;
        }
        "rule_update" => {
            let id = req_uuid(&op.data, "rule_id")?;
            let Some((_enabled, version)) =
                rule_row(conn, &op.book_id, &id).map_err(|e| ModuleOpError::new(e.to_string()))? else {
                return Err(ModuleOpError::new("rule_not_found: pravidlo neexistuje"));
            };
            ensure_version(op, version)?;
        }
        "rule_delete" => {
            let id = req_uuid(&op.data, "rule_id")?;
            if rule_row(conn, &op.book_id, &id)
                    .map_err(|e| ModuleOpError::new(e.to_string()))?
                    .is_none() {
                return Err(ModuleOpError::new("rule_not_found: pravidlo neexistuje"));
            }
        }
        _ => {}
    }
    Ok(())
}

fn rule_row(
    conn: &Connection,
    book_id: &str,
    rule_id: &str,
) -> rusqlite::Result<Option<(i64, i64)>> {
    conn.query_row(
        "SELECT enabled, version FROM fin_rule WHERE book_id = ?1 AND rule_id = ?2",
        params![book_id, rule_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()
}

// --- aplikácia (čistá deterministická funkcia, D-35) ----------------------

pub fn apply(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    match op.op_type.as_str() {
        "rule_create" => apply_create(conn, op),
        "rule_update" => apply_update(conn, op),
        "rule_delete" => apply_delete(conn, op),
        _ => Ok(()),
    }
}

/// Voliteľný reťazcový field z `data` — `None` (absencia aj null) ide
/// do stĺpca ako NULL pri create, pri update znamená „sa nemení"
/// (COALESCE v `apply_update`).
fn text_opt(data: &Value, key: &str) -> Option<String> {
    data.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn apply_create(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let pattern = text_opt(&op.data, "pattern").unwrap_or_default();
    let source = text_opt(&op.data, "source").unwrap_or_else(|| "manual".to_string());
    let priority = op.data.get("priority").and_then(Value::as_i64).unwrap_or(0);
    let enabled = op.data.get("enabled").and_then(Value::as_bool).unwrap_or(true);
    conn.execute(
        "INSERT INTO fin_rule (rule_id, book_id, pattern, payee_id, category_id, \
         priority, enabled, source, use_count, created_at, updated_at, version) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, ?9, ?9, 1)",
        params![
            text_of(op, "rule_id")?,
            op.book_id,
            pattern,
            text_opt(&op.data, "payee_id"),
            text_opt(&op.data, "category_id"),
            priority,
            enabled,
            source,
            op.ts,
        ],
    )?;
    Ok(())
}

fn apply_update(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    // Jeden UPDATE pre všetky polia (rovnaký dôvod ako `payees::apply_update`:
    // dva samostatné by zdvihli `version` dvakrát). `COALESCE(?n, stĺpec)`:
    // absentný/null field sa nemení; explicitná hodnota (aj `false` pri
    // `enabled`) sa zapíše. Rez 1 nepodporuje vymazanie `payee_id` /
    // `category_id` (null = no-op) — vymazanie prídame s rezom 2/4,
    // ak ho AC bude vyžadovať (ponaučenie WI 372: absencia nie je vymazanie,
    // takže vymazanie musí byť vyslovené — iným kľúčom, nie null).
    conn.execute(
        "UPDATE fin_rule SET \
           pattern     = COALESCE(?1, pattern), \
           payee_id    = COALESCE(?2, payee_id), \
           category_id = COALESCE(?3, category_id), \
           priority    = COALESCE(?4, priority), \
           enabled     = COALESCE(?5, enabled), \
           updated_at  = ?6, \
           version     = version + 1 \
         WHERE book_id = ?7 AND rule_id = ?8",
        params![
            text_opt(&op.data, "pattern"),
            text_opt(&op.data, "payee_id"),
            text_opt(&op.data, "category_id"),
            op.data.get("priority").and_then(Value::as_i64),
            op.data.get("enabled").and_then(Value::as_bool),
            op.ts,
            op.book_id,
            text_of(op, "rule_id")?,
        ],
    )?;
    Ok(())
}

/// D-09: `rule_delete` vypne (`enabled = 0`), riadok nemaže — história
/// importov a učenie (rez 3) vidí, že pravidlo existovalo a bolo zrušené.
fn apply_delete(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    conn.execute(
        "UPDATE fin_rule SET enabled = 0, updated_at = ?2, version = version + 1 \
         WHERE book_id = ?3 AND rule_id = ?1",
        params![text_of(op, "rule_id")?, op.ts, op.book_id],
    )?;
    Ok(())
}

// --- rez 2 (MYHSN-102): aplikácia pri importe — normalizácia + zhoda -----
//
// Dizajn doc #7135 (riadky 24–26): rez 1 normalizáciu na porovnanie
// nenapravoval — „tú má na starosti rez 2". Žije tu (D-37: jedno pravidlo
// na jednom mieste — normalizáciu nemá duplikovať consume, ale volať túto
// funkciu). Aplikácia je čistá deterministická funkcia (D-35): žiadne
// hodiny, žiadna náhoda, pevné poradie pravidiel.

/// Fold diakritiky — slovenská abeceda + znaky, ktoré v bankových
/// popisoch stretávame (nemecké `ö/ü/ä`, české `ř/ě/ň`). Deterministická
/// tabuľka; externe crate (`unicode-normalization`) v dependenciách nie
/// je a pre jednu tabuľku by bol PRESTRIEL.
fn fold_diacritic(ch: char) -> char {
    match ch {
        'á' | 'ä' | 'â' | 'ã' => 'a',
        'č' | 'ć' => 'c',
        'ď' | 'đ' => 'd',
        'é' | 'è' | 'ê' | 'ë' => 'e',
        'í' | 'ì' | 'î' | 'ï' => 'i',
        'ĺ' | 'ľ' => 'l',
        'ň' | 'ñ' => 'n',
        'ó' | 'ô' | 'ö' | 'ò' | 'õ' => 'o',
        'ŕ' | 'ř' => 'r',
        'š' | 'ś' => 's',
        'ť' | 'ț' => 't',
        'ú' | 'ů' | 'ù' | 'û' | 'ü' => 'u',
        'ý' | 'ÿ' => 'y',
        'ž' | 'ź' => 'z',
        other => other,
    }
}

/// **Normalizácia na porovnanie** (dizajn doc #7135, rez 2): malé
/// písmená, bez diakritiky, bez čísiel/dátumov/VS — číslice, interpunkcia
/// aj medzery sú slovné oddelovače, viac medzier splynie do jednej.
/// „TESCO #1234" a „tesco" sa normalizujú na ten istý úlomok
/// `tesco`; „10. 1. 2024" zmizne celkom. Rovnaká funkcia normalizuje
/// vzor aj popis (D-37 — jeden zdroj normalizácie).
pub fn normalize_for_match(s: &str) -> String {
    let mut words: Vec<String> = Vec::new();
    let mut cur = String::new();
    for ch in s.chars() {
        let lower = ch.to_lowercase().next().unwrap_or(ch);
        let folded = fold_diacritic(lower);
        // Po foldingu sú diakritika preč; zvyšok ne-alfabetickeho
        // (číslice, VS, interpunkcia, medzery) je oddelovač slov.
        if folded.is_alphabetic() {
            cur.push(folded);
        } else if !cur.is_empty() {
            words.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words.join(" ")
}

/// Zhoda pravidla s popisom: `rule_id` + **platné** ciele v knihe
/// (`None` = cieľom pravidlo nemaže, alebo je v knihe neplatný).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleMatch {
    pub rule_id: String,
    /// **WI 569 rez 3:** vzor pravidla — FE náhľad importu označí riadok
    /// „podľa pravidla X" (AC #7135); id alone by v UI nebolo čitateľné.
    pub pattern: String,
    pub payee_id: Option<String>,
    pub category_id: Option<String>,
}

const PAYEE_ACTIVE_SQL: &str =
    "SELECT 1 FROM fin_payee WHERE book_id = ?1 AND payee_id = ?2 AND active = 1";
const CATEGORY_LIVE_SQL: &str =
    "SELECT 1 FROM fin_category WHERE book_id = ?1 AND category_id = ?2 AND trashed_on IS NULL";

fn target_exists(
    conn: &Connection,
    sql: &str,
    book_id: &str,
    id: &str,
) -> Result<bool, ModuleOpError> {
    match conn.query_row(sql, params![book_id, id], |_| Ok(true)) {
        Ok(v) => Ok(v),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(false),
        Err(e) => Err(ModuleOpError::new(format!("rules: {e}"))),
    }
}

/// Jeden riadok `fin_rule` pre zhodu — s **vopreď počítanou**
/// normalizáciou vzoru (komparátor nesmie normalizovať pri každom
/// porovnaní — zbytočné O(R log R × dĺžka vzoru) na riadok).
struct RuleCandidate {
    rule_id: String,
    pattern: String,
    norm_pattern: String,
    norm_len: usize,
    payee_id: Option<String>,
    category_id: Option<String>,
    priority: i64,
    /// 0 = manual, 1 = learned — prvý kľúč poradia.
    source_rank: u8,
}

/// **Prvé zhodujúce sa zapnuté pravidlo** — poradie (stráž v hlavičke
/// testu `finance_wi569_rules_store`): **manual → learned, priorita
/// DESC, dĺžka vzoru (normalizovaná) DESC, vzor ASC** — plne
/// deterministické (D-35).
///
/// Zhoda: normalizovaný vzor (`normalize_for_match`) je **podreťazcom**
/// niektorého z normalizovaných popisov. Vzor, ktorý sa po normalizácii
/// skráti na prázdno (čisto číselný — VS, dátum), **nikdy** nemerie:
/// tichým „meraj na všetko" by uniesol každý riadok.
///
/// Ciele sa validujú v knihe: príjemca musí byť aktívny (`active = 1`,
/// rovnaký pohľad ako `payees::payee_id_by_name`), kategória mimo koša
/// (`trashed_on IS NULL`, rovnaký ako `categories::category_ids_by_name`).
/// Pravidlo, ktorému neplatí ŽIADNY cieľ (obaja sú v knihe mŕtve),
/// nemerie — import nesmie zapísať dangling id a pravidlo, ktoré
/// nevyplnilo nič, nie je „použité" (use_count nelie).
pub fn match_rule_for_descriptions(
    conn: &Connection,
    book_id: &str,
    descriptions: &[&str],
) -> Result<Option<RuleMatch>, ModuleOpError> {
    let norm_desc: Vec<String> = descriptions
        .iter()
        .map(|d| normalize_for_match(d))
        .collect();
    if norm_desc.iter().all(String::is_empty) {
        return Ok(None); // žiadny popis — niet sa s čím zhodovať
    }
    let mut stmt = conn
        .prepare(
            "SELECT rule_id, pattern, payee_id, category_id, priority, source \
             FROM fin_rule WHERE book_id = ?1 AND enabled = 1",
        )
        .map_err(|e| ModuleOpError::new(format!("rules: {e}")))?;
    let mut rows: Vec<RuleCandidate> = Vec::new();
    {
        let r = stmt
            .query_map(params![book_id], |row| {
                let pattern: String = row.get(1)?;
                // Normalizácia raz pri načítaní — nie v komparátore.
                let norm_pattern = normalize_for_match(&pattern);
                let norm_len = norm_pattern.chars().count();
                let source: String = row.get(5)?;
                Ok(RuleCandidate {
                    rule_id: row.get(0)?,
                    pattern,
                    norm_pattern,
                    norm_len,
                    payee_id: row.get(2)?,
                    category_id: row.get(3)?,
                    priority: row.get(4)?,
                    source_rank: if source == "manual" { 0 } else { 1 },
                })
            })
            .map_err(|e| ModuleOpError::new(format!("rules: {e}")))?;
        for row in r {
            rows.push(row.map_err(|e| ModuleOpError::new(format!("rules: {e}")))?);
        }
    }
    // Poradie v Ruste: SQL nepočíta dĺžku NORMALIZOVANÉHO vzoru —
    // normalizácia musí byť ROWNÁ funkcia na oboch miestach porovnania
    // (D-37: jeden zdroj normalizácie), nie dve verzie v SQL.
    rows.sort_by(|a, b| {
        a.source_rank
            .cmp(&b.source_rank)
            .then(b.priority.cmp(&a.priority)) // priorita DESC
            .then(b.norm_len.cmp(&a.norm_len)) // dĺžka DESC (vopreď)
            .then(a.pattern.cmp(&b.pattern)) // vzor ASC — plná deterministickosť
    });
    for cand in rows {
        if cand.norm_pattern.is_empty() {
            continue; // vzor bez písmen (VS/dátum) — nemeria na nič
        }
        if !norm_desc.iter().any(|d| d.contains(&cand.norm_pattern)) {
            continue;
        }
        let RuleCandidate {
            rule_id,
            payee_id,
            category_id,
            ..
        } = cand;
        let payee_live = match &payee_id {
            Some(id) => target_exists(conn, PAYEE_ACTIVE_SQL, book_id, id)?,
            None => false,
        };
        let cat_live = match &category_id {
            Some(id) => target_exists(conn, CATEGORY_LIVE_SQL, book_id, id)?,
            None => false,
        };
        if !payee_live && !cat_live {
            // Pravidlo s neplatnými cieľmi (obe id v knihe mŕtve) nemerie:
            // import nesmie zapísať dangling id a pravidlo, ktoré
            // nevyplnilo nič, nie je „použité" (use_count nelie).
            continue;
        }
        return Ok(Some(RuleMatch {
            rule_id,
            pattern: cand.pattern.clone(),
            payee_id: if payee_live { payee_id } else { None },
            category_id: if cat_live { category_id } else { None },
        }));
    }
    Ok(None)
}

// --- rez 3 (MYHSN-102 / WI 569): učenie z opráv importu -------------------
//
// AC #7135 rez 3: keď používateľ v náhľade importu zmení príjemcu/
// kategóriu riadku, vznikne/aktualizuje sa `learned` pravidlo (vzor =
// najvýznamnejšia časť popisu, napr. meno obchodníka). Idempotentné
// (rovnaká oprava 2× = 1 pravidlo), nikdy neprepíše `manual`.
//
// **Prečo operácie v pláne, nie priamy INSERT:** operácie v logu prežijú
// rebuild projekcie a dorazia do ostatných uzlov (poznámka (1) #7189 —
// „aby sa uzly nerozišli"); priamy INSERT by rebuild zmazal a uzly by sa
// rozišli. Učenie tak beží v importovej transakcii ako `rule_create`
// ( prípadne `rule_delete` + `rule_create` pri náhrade cieľa) — undo
// dávky kompenzuje (`UNDO_TARGET_TYPES`: `rule_create` → tvrdé zmazanie,
// `rule_delete` → inverzia koša).

/// **Vzor z opravy** (AC: „najvýznamnejšia časť popisu, napr. meno
/// obchodníka"): prvé slovo normalizovaného textu príjemcu s dĺžkou aspoň
/// 3 znaky; fallback prvé slovo normalizovaných poznámok; `None`, keď nič
/// takej dlhosti nie je (čisto číselný popis — VS/dátum — vzor mať
/// nebude, učiť sa z neho nedá). Rovnaká normalizácia ako zhoda
/// (`normalize_for_match`, D-37 — jeden zdroj).
pub fn extract_learn_pattern(payee_text: &str, notes: &str) -> Option<String> {
    for text in [payee_text, notes] {
        for word in normalize_for_match(text).split(' ') {
            if word.chars().count() >= 3 {
                return Some(word.to_string());
            }
        }
    }
    None
}

/// **Plán učenia z opravy** — `trash_old` = id starého `learned` pravidla
/// s rovnakým vzorom a iným cieľom (do koša, undo: inverzia koša);
/// `None` = vytvoriť nové bez náhrady.
pub struct CorrectionPlan {
    pub trash_old: Option<String>,
    pub pattern: String,
    pub payee_id: Option<String>,
    pub category_id: Option<String>,
}

/// Živosť príjemcu pre validáciu opráv (rovnaký pohľad ako zhoda
/// pravidla: `active = 1`). `pub(crate)` pre CSV import (WI 569 rez 3).
pub(crate) fn payee_live(
    conn: &Connection,
    book_id: &str,
    payee_id: &str,
) -> Result<bool, ModuleOpError> {
    target_exists(conn, PAYEE_ACTIVE_SQL, book_id, payee_id)
}

/// Živosť kategórie pre validáciu opráv (`trashed_on IS NULL` — rovnaký
/// pohľad ako zhoda). `pub(crate)` pre CSV import (WI 569 rez 3).
pub(crate) fn category_live(
    conn: &Connection,
    book_id: &str,
    category_id: &str,
) -> Result<bool, ModuleOpError> {
    target_exists(conn, CATEGORY_LIVE_SQL, book_id, category_id)
}

/// **Čo učiť z opravy** (AC #7135 rez 3). Vráti `None`, keď sa učiť
/// nebude:
///
/// - bez cieľa (oprava nič nemení),
/// - vzor sa z popisu nedá extrahovať (čisto číselný),
/// - **manual** pravidlo s rovnakým vzorom existuje (nikdy neprepíše),
/// - `learned` pravidlo s rovnakým vzorom **aj cieľom** už existuje
///   (idempotencia: rovnaká oprava 2× = 1 pravidlo — aj keď je staré
///   vypnuté; vypnutie používateelia rešpektujeme).
///
/// Iný cieľ pri rovnakom vzore → `CorrectionPlan { trash_old, .. }`
/// (náhrada: staré do koša + nové s cieľmi opravy). `rule_update`
/// operácia sa v pláne nepoužíva — jej undo inverzia (pôvodný cieľ)
/// nie je z logu dohľadateľná; trash+create má obe inverzie čisté
/// (`rule_create` → tvrdé zmazanie, `rule_delete` → enabled = 1).
pub fn plan_correction(
    conn: &Connection,
    book_id: &str,
    payee_text: &str,
    notes: &str,
    payee_id: Option<&str>,
    category_id: Option<&str>,
) -> Result<Option<CorrectionPlan>, ModuleOpError> {
    if payee_id.is_none() && category_id.is_none() {
        return Ok(None); // bez cieľa niet čo učiť
    }
    let Some(pattern) = extract_learn_pattern(payee_text, notes) else {
        return Ok(None); // vzor sa extrahovať nedá
    };
    let norm = normalize_for_match(&pattern);
    let mut stmt = conn
        .prepare(
            "SELECT rule_id, pattern, payee_id, category_id, source \
             FROM fin_rule WHERE book_id = ?1",
        )
        .map_err(|e| ModuleOpError::new(format!("rules: {e}")))?;
    let rows = stmt
        .query_map(params![book_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, String>(4)?,
            ))
        })
        .map_err(|e| ModuleOpError::new(format!("rules: {e}")))?;
    for row in rows {
        let (rule_id, pat, pid, cid, source) =
            row.map_err(|e| ModuleOpError::new(format!("rules: {e}")))?;
        if normalize_for_match(&pat) != norm {
            continue;
        }
        if source == "manual" {
            return Ok(None); // AC: nikdy neprepíše manual
        }
        // learned s rovnakým vzorom — cieľ rozhoduje:
        if pid.as_deref() == payee_id && cid.as_deref() == category_id {
            return Ok(None); // idempotentné: 1 pravidlo už existuje
        }
        return Ok(Some(CorrectionPlan {
            trash_old: Some(rule_id),
            pattern,
            payee_id: payee_id.map(String::from),
            category_id: category_id.map(String::from),
        }));
    }
    Ok(Some(CorrectionPlan {
        trash_old: None,
        pattern,
        payee_id: payee_id.map(String::from),
        category_id: category_id.map(String::from),
    }))
}
