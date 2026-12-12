//! Vlastné polia entít (F18f, MYHSN-81).
//!
//! Karta (doc 1018 §2.6): definície na entitách *transakcia, plánovaná
//! transakcia, účet, príjemca, akcia (stock), majetok*; typy *text, celé
//! číslo, desatinné (presnosť), áno/nie, dátum, čas, jedna voľba, viac
//! volieb*; vlastnosti *názov/popis, predvolená hodnota, tooltip, zobrazenie
//! ako stĺpec*; filtrovanie a reporty podľa hodnoty.
//!
//! **Čo v tomto reze zámerne nie je:**
//! 1. **regex validácia** — vyžadovala by novú závislosť (`regex` crate), a
//!    tá mení licenčný manifest (gate `notices.py`, 332 balíkov). Poslal som
//!    OTÁZKA na WI 57; kým nie je rozhodnuté, pole `regex` v dátovom type
//!    **nie je** — pridanie stĺpca, ktorý nič nevykonáva, by bol klamný
//!    feature (lekcia 78).
//! 2. **entity, ktoré ešte neexistujú** (plánovaná transakcia, príjemca,
//!    akcia, majetok). Dátový model to už dnes znesie — `entity` je hodnota
//!    z enumu a priradenie hodnoty sa overuje len pre entity, ktoré v main
//!    skutočne sú (`account`, `transaction`). Pridať ďalšiu entitu potom
//!    znamená jeden riadok v zozname, nie migráciu.
//! 3. **hromadná úprava hodnôt (nájdi/nahraď)** a filter podľa hodnoty —
//!    samostatný rez, lebo filter chce index a plán (D-60).
//!
//! Prečo dve tabuľky a nie stĺpce v `fin_account` / `fin_transaction`:
//! 1. počet polí je bez limitu (MMEX má 5 stĺpcov UDFC01–05, my nie),
//! 2. pridanie pola by bolo migrácia každej knihy,
//! 3. hodnota sa mení často a definícia zriedka — oddelená tabuľka robí
//!    zmenu definície O(1) a zápis hodnoty O(1).

use super::accounts::req_uuid;
use super::{role_allows, sql_err, FinOp, ModuleOpError, ParseMode, StoreError};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

/// Migrácia **V7**. V6 je rezervovaná pre F18d splits (D-72), takže toto je
/// ďalšie voľné číslo a tento MR sa **musí zlúčiť až po !47** — ladder musí
/// byť súvislý, inak `apply_module_migrations` (aplikuje len `version >
/// stored`) preskočí V7, alebo naopak nechýbajúcu V6 nikdo nedohoni.
/// Pravidlo: poradie verzií = poradie zlúčení (ADR, D-62).
pub const MIGRATION_V7: &str = "
CREATE TABLE fin_field_def (
  field_id      TEXT NOT NULL,
  book_id       TEXT NOT NULL,
  entity        TEXT NOT NULL,
  name          TEXT NOT NULL,
  kind          TEXT NOT NULL,
  precision     INTEGER,
  options       TEXT,
  tooltip       TEXT,
  default_value TEXT,
  show_column   INTEGER NOT NULL DEFAULT 1,
  active        INTEGER NOT NULL DEFAULT 1,
  position      INTEGER NOT NULL,
  created_at    INTEGER NOT NULL,
  created_by    TEXT NOT NULL,
  version       INTEGER NOT NULL DEFAULT 1,
  PRIMARY KEY (book_id, field_id)
) STRICT;
-- Názov poľa je unikátny v rámci entity a bez ohľadu na veľkosť písmen
-- (rovnaké pravidlo ako pri štítkoch). Expresný index, nie collation:
-- SQLite default BINARY by rozlíšil 'Dovoz' od 'dovoz'.
CREATE UNIQUE INDEX fin_field_name ON fin_field_def (book_id, entity, lower(name));
-- Registrové zobrazenie: zoradenie podľa poradia v rámci entity.
CREATE INDEX fin_field_entity ON fin_field_def (book_id, entity, position);

CREATE TABLE fin_field_value (
  book_id    TEXT NOT NULL,
  field_id   TEXT NOT NULL,
  entity_id  TEXT NOT NULL,
  value      TEXT NOT NULL,
  updated_at INTEGER NOT NULL,
  updated_by TEXT NOT NULL,
  version    INTEGER NOT NULL DEFAULT 1,
  PRIMARY KEY (book_id, field_id, entity_id)
) STRICT;
-- Smer čítania: pre entitu zobrať všetky jej hodnoty. Bez tohto indexu by
-- výpis stĺpcov registru bol SCAN cez celú tabuľku hodnôt.
CREATE INDEX fin_field_value_entity ON fin_field_value (book_id, entity_id, field_id);
";

pub const FIELD_OP_TYPES: [&str; 5] = [
    "field_create",
    "field_update",
    "field_delete",
    "field_value_set",
    "field_value_clear",
];

/// Operácie, ktoré menia **definíciu** pola (slovník), nie jeho hodnotu.
/// Rozhoduje len o chybovom kóde (`not_manager` vs `not_member`); matica
/// rolí je v `role_allows` a duplicovať ju tu by znamenalo dve pravdy.
pub const MANAGE_FIELD_OPS: [&str; 3] = ["field_create", "field_update", "field_delete"];

pub fn is_field_op(op_type: &str) -> bool {
    FIELD_OP_TYPES.contains(&op_type)
}

pub fn is_manage_field_op(op_type: &str) -> bool {
    MANAGE_FIELD_OPS.contains(&op_type)
}

/// Entity, na ktoré sa pole viaže. Karta ich vymetuje šesť; tri ešte
/// nemajú vlastnú perzistenciu (plánovaná transakcia = F18h, akcia = F18l,
/// majetok = F18k). Enum ich obsahovať môže — definícia pola je neškodná —
/// ale **hodnotu** priradíme len entite, ktorej existenciu vieme overiť
/// (`LIVE_ENTITY_KINDS`). Príjemca do tejto množiny pribudol s F18e rez 1
/// (WI 124), lebo od tej doby má tabuľku `fin_payee`.
pub const ENTITY_KINDS: [&str; 6] = [
    "transaction",
    "planned_transaction",
    "account",
    "payee",
    "stock_action",
    "asset",
];

/// Entity, ktorých existenciu dnes vieme v knihe overiť.
pub const LIVE_ENTITY_KINDS: [&str; 3] = ["account", "transaction", "payee"];

/// Typy hodnôt podľa karty. `decimal` má povinnú presnosť 0..=8.
pub const FIELD_KINDS: [&str; 8] = [
    "text",
    "integer",
    "decimal",
    "bool",
    "date",
    "time",
    "choice",
    "multichoice",
];

const MAX_NAME: usize = 80;
const MAX_TOOLTIP: usize = 200;
const MAX_TEXT_VALUE: usize = 500;
const MAX_OPTIONS: usize = 100;

fn is_entity(v: &str) -> bool {
    ENTITY_KINDS.contains(&v)
}

fn is_kind(v: &str) -> bool {
    FIELD_KINDS.contains(&v)
}

// ---------------------------------------------------------------------------
// Zdieľané helpery modulov financií (WI 445). Jedno meno = jeden význam;
// stráž `helpery_parnia_len_v_fields` zakazuje ich kópie mimo tohto súboru.
// Varianty s iným správaním majú vlastné mená (`field_req_str`,
// `attachments::req_string`, `valid_*_name`, `check_*_note`, `*_note_text`).
// ---------------------------------------------------------------------------

/// Povinný reťazec `data.{key}` (požičaný); inak `fin.op: data.{key} musi
/// byt retazec`.
pub(crate) fn req_str<'a>(data: &'a Value, key: &str) -> Result<&'a str, ModuleOpError> {
    data.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| ModuleOpError::new(format!("fin.op: data.{key} musi byt retazec")))
}

/// Povinný názov `data.{key}`: po orezaní 1..=`max` znakov, bez riadiacich
/// znakov; vráti orezaný reťazec. Hlášky nesú len `{key}` (bez prefixu
/// domény) — použitie: majetok (`MAX_ASSET_NAME_CHARS`), akcia
/// (`MAX_STOCK_NAME_CHARS`).
pub(crate) fn name_of(data: &Value, key: &str, max: usize) -> Result<String, ModuleOpError> {
    let trimmed = req_str(data, key)?.trim();
    if trimmed.is_empty() || trimmed.chars().count() > max {
        return Err(ModuleOpError::new(format!(
            "{key}: nazov musi byt 1..{max} znakov"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(ModuleOpError::new(format!("{key}: nazov nesmie obsahovat riadiace znaky")));
    }
    Ok(trimmed.to_string())
}

/// Povinný reťazec pre operácie vlastných polí — hláška `chýba {key}
/// (reťazec)`. Iná hláška ako zdieľaný [`req_str`], preto iné meno (WI 445).
fn field_req_str<'a>(data: &'a Value, key: &str) -> Result<&'a str, ModuleOpError> {
    data.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| ModuleOpError::new(format!("chýba {key} (reťazec)")))
}

fn check_name(v: &str) -> Result<(), ModuleOpError> {
    if v.is_empty() || v.len() > MAX_NAME {
        return Err(ModuleOpError::new(format!(
            "field_name: dĺžka musí byť 1..={MAX_NAME}"
        )));
    }
    if v.chars().any(|c| c.is_control()) {
        return Err(ModuleOpError::new("field_name: nepripúšťame riadiace znaky"));
    }
    Ok(())
}

fn check_options(v: &Value) -> Result<Vec<String>, ModuleOpError> {
    let Some(arr) = v.as_array() else {
        return Err(ModuleOpError::new("options: očakávame pole reťazcov"));
    };
    if arr.is_empty() || arr.len() > MAX_OPTIONS {
        return Err(ModuleOpError::new(format!(
            "options: počet volieb musí byť 1..={MAX_OPTIONS}"
        )));
    }
    let mut out: Vec<String> = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(s) = item.as_str() else {
            return Err(ModuleOpError::new("options: každá voľba je reťazec"));
        };
        if s.is_empty() || s.len() > MAX_NAME || s.chars().any(|c| c.is_control()) {
            return Err(ModuleOpError::new(format!(
                "options: voľba musí byť 1..={MAX_NAME} znakov bez riadiacich znakov"
            )));
        }
        if out.iter().any(|o| o.eq_ignore_ascii_case(s)) {
            return Err(ModuleOpError::new(format!(
                "option_duplicate: voľba '{s}' je v zozname dvakrát"
            )));
        }
        out.push(s.to_string());
    }
    Ok(out)
}

fn check_precision(v: &Value) -> Result<u8, ModuleOpError> {
    let Some(n) = v.as_i64() else {
        return Err(ModuleOpError::new("precision: očakávame celé číslo"));
    };
    if !(0..=8).contains(&n) {
        return Err(ModuleOpError::new("precision: rozsah je 0..=8"));
    }
    Ok(n as u8)
}

// --- tvar operácie --------------------------------------------------------

/// `mode` tu zatiaľ nič nemení — tvar polí neznáme kľúče neodmieta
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
        "field_create" => {
            req_uuid(data, "field_id")?;
            check_name(field_req_str(data, "name")?)?;
            let entity = field_req_str(data, "entity")?;
            if !is_entity(entity) {
                return Err(ModuleOpError::new(format!(
                    "unknown_entity_kind: '{entity}' nie je entita zo zoznamu {}",
                    ENTITY_KINDS.join(", ")
                )));
            }
            let kind = field_req_str(data, "kind")?;
            if !is_kind(kind) {
                return Err(ModuleOpError::new(format!(
                    "unknown_field_kind: '{kind}' nie je typ poľa zo zoznamu {}",
                    FIELD_KINDS.join(", ")
                )));
            }
            if kind == "decimal" {
                let p = data
                    .get("precision")
                    .ok_or_else(|| ModuleOpError::new("precision: desatinné pole ju vyžaduje"))?;
                check_precision(p)?;
            } else if data.get("precision").is_some() {
                return Err(ModuleOpError::new(
                    "precision: má zmysel len pre typ decimal",
                ));
            }
            if kind == "choice" || kind == "multichoice" {
                let opts = data
                    .get("options")
                    .ok_or_else(|| ModuleOpError::new("options: výčtový typ ich vyžaduje"))?;
                check_options(opts)?;
            } else if data.get("options").is_some() {
                return Err(ModuleOpError::new(
                    "options: má zmysel len pre typ choice | multichoice",
                ));
            }
            if let Some(t) = data.get("tooltip") {
                let t = t.as_str().ok_or_else(|| {
                    ModuleOpError::new("tooltip: očakávame reťazec")
                })?;
                if t.len() > MAX_TOOLTIP {
                    return Err(ModuleOpError::new(format!(
                        "tooltip: dĺžka musí byť <= {MAX_TOOLTIP}"
                    )));
                }
            }
            if matches!(data.get("show_column"), Some(v) if !v.is_boolean()) {
                return Err(ModuleOpError::new("show_column: je boolean"));
            }
            // predvolená hodnota sa validuje až v bráne, lebo potrebuje
            // typ + presnosť + voľby; tu by to bola druhá implementácia
        }
        "field_update" => {
            req_uuid(data, "field_id")?;
            let mut any = false;
            if let Some(n) = data.get("name") {
                check_name(n.as_str().ok_or_else(|| ModuleOpError::new("name: reťazec"))?)?;
                any = true;
            }
            if let Some(t) = data.get("tooltip") {
                t.as_str().ok_or_else(|| ModuleOpError::new("tooltip: reťazec"))?;
                any = true;
            }
            if matches!(data.get("show_column"), Some(v) if !v.is_boolean()) {
                return Err(ModuleOpError::new("show_column: je boolean"));
            }
            if data.get("show_column").is_some() {
                any = true;
            }
            if matches!(data.get("active"), Some(v) if !v.is_boolean()) {
                return Err(ModuleOpError::new("active: je boolean"));
            }
            if data.get("active").is_some() {
                any = true;
            }
            if data.get("options").is_some() {
                any = true;
            }
            // `kind` a `precision` sa tu zámerné nenachádzajú: meniť typ
            // pola, pod ktorým už ležia hodnoty, by znamenalo prekladať
            // dáta, ktorých formát sme nesľúbili (účet to isté rieši cez
            // `type_immutable`). Kontrola je **pred** kontrolou prázdneho
            // updatu, inak by `{kind: "integer"}` dostalo chybovku
            // "treba aspoň jedno z…" a nie pravú príčinu.
            if data.get("kind").is_some() || data.get("precision").is_some() {
                return Err(ModuleOpError::new(
                    "field_kind_immutable: typ a presnosť poľa sa meniť nedajú",
                ));
            }
            if !any {
                return Err(ModuleOpError::new(
                    "field_update: treba aspoň jedno z name | tooltip | show_column | active | options",
                ));
            }
        }
        "field_delete" => {
            req_uuid(data, "field_id")?;
        }
        "field_value_set" | "field_value_clear" => {
            req_uuid(data, "field_id")?;
            req_uuid(data, "entity_id")?;
        }
        _ => {}
    }
    Ok(())
}

// --- kanonizácia a validácia hodnoty --------------------------------------

/// Preloží JSON hodnotu na **kanonický text**, ktorý sa uloží. Kód chyby je
/// `field_value_format` — **nie** `amount_format`: to patrí peniazom (D-75)
/// a zamieňať ich znamenalo dve definície peňazí (rozhodnutie na WI 57).
///
/// `decimal` zámerné **nepoužíva** peňažný validátor: desatinné pole podľa
/// karty nie je mena, nemá `_minor` ani škálu meny. Zdieľa s ním len
/// disciplínu tvaru — presne `precision` desatinných miest, žiadne JSON
/// číslo, žiadny float.
pub fn canon_value(
    kind: &str,
    precision: Option<u8>,
    options: &[String],
    value: &Value,
) -> Result<String, ModuleOpError> {
    let bad = |why: &str| {
        ModuleOpError::new(format!("field_value_format: hodnota musí byť {why} (typ poľa {kind})"))
    };
    match kind {
        "text" => {
            let Some(s) = value.as_str() else {
                return Err(bad("reťazec"));
            };
            if s.len() > MAX_TEXT_VALUE {
                return Err(bad(&format!("reťazec do {MAX_TEXT_VALUE} znakov")));
            }
            if s.chars().any(|c| c.is_control()) {
                return Err(bad("reťazec bez riadiacich znakov"));
            }
            Ok(s.to_string())
        }
        "integer" => {
            let Some(s) = value.as_str() else {
                return Err(bad("celé číslo ako reťazec, nie JSON číslo"));
            };
            let body = s.strip_prefix('-').unwrap_or(s);
            if body.is_empty()
                || !body.bytes().all(|c| c.is_ascii_digit())
                || (body.len() > 1 && body.starts_with('0'))
            {
                return Err(bad("celé číslo bez vedúcej nuly, voliteľné mínus"));
            }
            if s.parse::<i64>().is_err() {
                return Err(bad("celé číslo v rozsahu i64"));
            }
            Ok(s.to_string())
        }
        "decimal" => {
            let scale = precision.unwrap_or(2);
            let Some(s) = value.as_str() else {
                return Err(bad("desatinné číslo ako reťazec, nie JSON číslo"));
            };
            if s.starts_with('+') {
                return Err(bad("desatinné číslo bez znamienka +"));
            }
            let body = s.strip_prefix('-').unwrap_or(s);
            let digits = |t: &str| !t.is_empty() && t.bytes().all(|x| x.is_ascii_digit());
            if scale == 0 {
                // Nula desatinných miest znamená **bez bodky**. `"7."` aj `"7.0"`
                // by boli dve tvary toho istého čísla a dve rôzne hodnoty v
                // kontrolnom súčte.
                if !digits(body) || (body.len() > 1 && body.starts_with('0')) {
                    return Err(bad("s presne 0 desatinnými miestami (celé číslo bez bodky)"));
                }
                return Ok(s.to_string());
            }
            let Some((int, frac)) = body.split_once('.') else {
                return Err(bad(&format!("s presne {scale} desatinnými miestami")));
            };
            if !digits(int)
                || (int.len() > 1 && int.starts_with('0'))
                || frac.len() != scale as usize
                || !digits(frac)
            {
                return Err(bad(&format!("s presne {scale} desatinnými miestami")));
            }
            Ok(s.to_string())
        }
        "bool" => {
            // Na drôte JSON boolean (rovnako ako `active` pri štítkoch),
            // v úložisku "1"/"0" — textový stĺpec je jeden formát pre všetky
            // typy, čo zjednodušuje feed kontrolného súčtu.
            match value.as_bool() {
                Some(true) => Ok("1".to_string()),
                Some(false) => Ok("0".to_string()),
                None => Err(bad("true alebo false")),
            }
        }
        "date" => {
            let Some(s) = value.as_str() else {
                return Err(bad("dátum ako reťazec"));
            };
            if !is_iso_date(s) {
                return Err(bad("vo formáte RRRR-MM-DD a skutočný kalendárny dátum"));
            }
            Ok(s.to_string())
        }
        "time" => {
            let Some(s) = value.as_str() else {
                return Err(bad("čas ako reťazec"));
            };
            if !is_hhmm(s) {
                return Err(bad("vo formáte HH:MM alebo HH:MM:SS"));
            }
            Ok(s.to_string())
        }
        "choice" => {
            let Some(s) = value.as_str() else {
                return Err(bad("reťazec"));
            };
            if !options.iter().any(|o| o == s) {
                return Err(bad(&format!(
                    "jednou z volieb: {}",
                    options.join(" | ")
                )));
            }
            Ok(s.to_string())
        }
        "multichoice" => {
            let Some(arr) = value.as_array() else {
                return Err(bad("pole volieb"));
            };
            let mut picked: Vec<String> = Vec::with_capacity(arr.len());
            for item in arr {
                let Some(s) = item.as_str() else {
                    return Err(bad("pole reťazcov"));
                };
                if !options.iter().any(|o| o == s) {
                    return Err(bad(&format!(
                        "podmnožinou volieb: {}",
                        options.join(" | ")
                    )));
                }
                if picked.iter().any(|p| p == s) {
                    // Voľba je množina. Ticho zrážať duplikát by znamenalo,
                    // že klient nedostane spätnú väzbu na vlastnú chybu.
                    return Err(bad("bez opakovaných volieb"));
                }
                picked.push(s.to_string());
            }
            // Ukladáme zoradené: rovnaký výber v inom poradí musí dať
            // rovnaký riadok, inak by kontrolný súčet tvrdil dve rôzne
            // knihy pre ten istý obsah.
            picked.sort();
            Ok(serde_json::to_string(&picked).map_err(|_| bad("pole volieb"))?)
        }
        other => Err(ModuleOpError::new(format!(
            "unknown_field_kind: neznámy typ poľa '{other}'"
        ))),
    }
}

/// Skutočný kalendárny dátum vrátane prestupných rokov. Bez tohto by
/// „2026-02-30“ prešlým regexom a rozstrelil by zoradenie aj reporty.
fn is_iso_date(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    if !b.iter().enumerate().all(|(i, c)| match i {
        4 | 7 => *c == b'-',
        _ => c.is_ascii_digit(),
    }) {
        return false;
    }
    let year: i64 = s[0..4].parse().unwrap_or(-1);
    let month: u32 = s[5..7].parse().unwrap_or(0);
    let day: u32 = s[8..10].parse().unwrap_or(0);
    if !(1..=12).contains(&month) || day == 0 {
        return false;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let lens = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    day <= lens[(month - 1) as usize]
}

fn is_hhmm(s: &str) -> bool {
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() < 2 || parts.len() > 3 {
        return false;
    }
    let nums: Vec<u32> = parts
        .iter()
        .map(|p| {
            if p.len() != 2 || !p.bytes().all(|c| c.is_ascii_digit()) {
                999
            } else {
                p.parse().unwrap_or(999)
            }
        })
        .collect();
    nums[0] < 24 && nums[1] < 60 && (parts.len() == 2 || nums[2] < 60)
}

// --- čítanie ------------------------------------------------------------

/// (entity, name, kind, precision, options JSON, tooltip, default, show,
/// active, position, version)
type DefRow = (String, String, String, Option<u8>, Option<String>, Option<String>, Option<String>, i64, i64, i64, i64);

fn def_row(conn: &Connection, book_id: &str, field_id: &str) -> Result<Option<DefRow>, ModuleOpError> {
    conn.query_row(
        "SELECT entity, name, kind, precision, options, tooltip, default_value, \
                show_column, active, position, version \
         FROM fin_field_def WHERE book_id = ?1 AND field_id = ?2",
        params![book_id, field_id],
        |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get::<_, Option<i64>>(3)?.map(|v| v as u8),
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
                r.get(9)?,
                r.get(10)?,
            ))
        },
    )
    .optional()
    .map_err(|e| ModuleOpError::new(format!("fields: {e}")))
}

fn field_id_by_name(
    conn: &Connection,
    book_id: &str,
    entity: &str,
    name: &str,
) -> Result<Option<String>, ModuleOpError> {
    conn.query_row(
        "SELECT field_id FROM fin_field_def \
         WHERE book_id = ?1 AND entity = ?2 AND lower(name) = lower(?3)",
        params![book_id, entity, name],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .map_err(|e| ModuleOpError::new(format!("fields: {e}")))
}

fn options_of(raw: Option<&str>) -> Vec<String> {
    raw.and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
        .unwrap_or_default()
}

fn value_count(conn: &Connection, book_id: &str, field_id: &str) -> Result<i64, ModuleOpError> {
    conn.query_row(
        "SELECT COUNT(*) FROM fin_field_value WHERE book_id = ?1 AND field_id = ?2",
        params![book_id, field_id],
        |r| r.get(0),
    )
    .map_err(|e| ModuleOpError::new(format!("fields: {e}")))
}

/// Existencia cieľovej entity. Iba entity z `LIVE_ENTITY_KINDS` vieme dnes
/// overiť — inak by priradenie hodnoty k neexistujúcej entite prešlo ticho.
fn entity_exists(
    conn: &Connection,
    book_id: &str,
    entity: &str,
    entity_id: &str,
) -> Result<bool, ModuleOpError> {
    let sql = match entity {
        "account" => "SELECT 1 FROM fin_account WHERE book_id = ?1 AND account_id = ?2 \
                      AND trashed_on IS NULL",
        "transaction" => "SELECT 1 FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2 \
                          AND trashed_on IS NULL",
        // F18e rez 1 (WI 124): príjemca nemá `trashed_on`, ale `active` —
        // D-09 (zrušenie nie je zmazanie). Priradiť pole zrušenému
        // príjemcovi by bol nový zápis do toho istého stavu, ktorý brána
        // odmieta pri transakcii (`payee_inactive`).
        "payee" => "SELECT 1 FROM fin_payee WHERE book_id = ?1 AND payee_id = ?2 AND active = 1",
        _ => return Ok(false),
    };
    conn.query_row(sql, params![book_id, entity_id], |r| r.get::<_, i64>(0))
        .optional()
        .map(|v| v.is_some())
        .map_err(|e| ModuleOpError::new(format!("fields: {e}")))
}

// --- brána: rola, existencia, stavy (volá ju WS aj REST) ------------------

pub fn gate(
    conn: &Connection,
    op: &FinOp,
    author: &str,
    book_known: bool,
) -> Result<(), ModuleOpError> {
    if !is_field_op(&op.op_type) {
        return Ok(());
    }
    if !book_known {
        return Err(ModuleOpError::new("book_not_found: kniha neexistuje"));
    }
    // rovnaké čítanie role ako `accounts::gate` a `tags::gate` — iná cesta
    // by mohla povoliť niečo, čo druhá zamietla (D-37)
    let role = super::member_role(conn, &op.book_id, author)
        .map_err(|e| ModuleOpError::new(e.to_string()))?
        .unwrap_or_default();
    let role = super::canonical_role(&role);
    let action = op.op_type.as_str();
    if !role_allows(role, action) {
        let code = if is_manage_field_op(action) {
            "not_manager"
        } else {
            "not_member"
        };
        return Err(ModuleOpError::new(format!(
            "{code}: role {role} nesmie {action}"
        )));
    }

    match action {
        "field_create" => {
            let entity = field_req_str(&op.data, "entity")?;
            let name = field_req_str(&op.data, "name")?;
            if field_id_by_name(conn, &op.book_id, entity, name)?.is_some() {
                return Err(ModuleOpError::new(format!(
                    "duplicate_name: pole '{name}' pre entitu {entity} už existuje \
                     (bez ohľadu na veľkosť písmen)"
                )));
            }
            if def_row(conn, &op.book_id, field_req_str(&op.data, "field_id")?)?.is_some() {
                return Err(ModuleOpError::new("field_exists: field_id sa už používa"));
            }
            if let Some(def) = op.data.get("default_value") {
                let kind = field_req_str(&op.data, "kind")?;
                let precision = op.data.get("precision").and_then(Value::as_i64).map(|v| v as u8);
                let opts = op
                    .data
                    .get("options")
                    .map(check_options)
                    .transpose()?
                    .unwrap_or_default();
                canon_value(kind, precision, &opts, def)?;
            }
        }
        "field_update" => {
            let id = field_req_str(&op.data, "field_id")?;
            let Some(row) = def_row(conn, &op.book_id, id)? else {
                return Err(ModuleOpError::new("field_not_found: pole neexistuje"));
            };
            let (entity, _, kind, _, stored_opts, _, _, _, _, _, version) = row;
            super::accounts::ensure_version(op, version)?;
            if let Some(new_raw) = op.data.get("options") {
                if kind != "choice" && kind != "multichoice" {
                    return Err(ModuleOpError::new(
                        "options: pole tohto typu voľby nemá",
                    ));
                }
                let new_opts = check_options(new_raw)?;
                // Voľbu, pod ktorou už niekde leží hodnota, nemožno zrušiť:
                // zmiznúť by mohla bez toho, aby o to niekto vedel.
                let stored = options_of(stored_opts.as_deref());
                for gone in stored.iter().filter(|o| !new_opts.iter().any(|n| n == *o)) {
                    let used = conn
                        .query_row(
                            "SELECT COUNT(*) FROM fin_field_value \
                             WHERE book_id = ?1 AND field_id = ?2 AND \
                             (value = ?3 OR value LIKE '%\"' || ?3 || '\"%')",
                            params![op.book_id, id, gone],
                            |r| r.get::<_, i64>(0),
                        )
                        .map_err(|e| ModuleOpError::new(format!("fields: {e}")))?;
                    if used > 0 {
                        return Err(ModuleOpError::new(format!(
                            "option_in_use: voľbu '{gone}' používa {used} hodnôt"
                        )));
                    }
                }
            }
            if let Some(new_name) = op.data.get("name").and_then(Value::as_str) {
                if let Some(other) =
                    field_id_by_name(conn, &op.book_id, &entity, new_name)?
                {
                    if other != id {
                        return Err(ModuleOpError::new(format!(
                            "duplicate_name: pole '{new_name}' už v knihe existuje"
                        )));
                    }
                }
            }
        }
        "field_delete" => {
            let id = field_req_str(&op.data, "field_id")?;
            if def_row(conn, &op.book_id, id)?.is_none() {
                return Err(ModuleOpError::new("field_not_found: pole neexistuje"));
            }
            let used = value_count(conn, &op.book_id, id)?;
            if used > 0 {
                return Err(ModuleOpError::new(format!(
                    "field_in_use: pole má {used} hodnôt, najprv ich vymaž alebo pole vypni"
                )));
            }
        }
        "field_value_set" | "field_value_clear" => {
            let id = field_req_str(&op.data, "field_id")?;
            let entity_id = field_req_str(&op.data, "entity_id")?;
            let Some(row) = def_row(conn, &op.book_id, id)? else {
                return Err(ModuleOpError::new("field_not_found: pole neexistuje"));
            };
            let (entity, _, kind, precision, opts, _, _, _, active, _, _) = row;
            if active == 0 {
                return Err(ModuleOpError::new("field_inactive: pole je vypnuté"));
            }
            if !LIVE_ENTITY_KINDS.contains(&entity.as_str()) {
                return Err(ModuleOpError::new(format!(
                    "entity_kind_unsupported: entita '{entity}' ešte nemá perzistenciu, \
                     hodnotu jej priradíme až po jej reze"
                )));
            }
            if !entity_exists(conn, &op.book_id, &entity, entity_id)? {
                return Err(ModuleOpError::new(format!(
                    "entity_not_found: {entity} {entity_id} v knihe nie je (alebo je v koši)"
                )));
            }
            if action == "field_value_set" {
                let value = op.data.get("value").ok_or_else(|| {
                    ModuleOpError::new("field_value_set: chýba value")
                })?;
                canon_value(&kind, precision, &options_of(opts.as_deref()), value)?;
            }
        }
        _ => {}
    }
    Ok(())
}

// --- aplikácia: čistá projekcia logu --------------------------------------

pub fn apply(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    match op.op_type.as_str() {
        "field_create" => apply_create(conn, op),
        "field_update" => apply_update(conn, op),
        "field_delete" => apply_delete(conn, op),
        "field_value_set" => apply_value_set(conn, op),
        "field_value_clear" => apply_value_clear(conn, op),
        other => Err(sql_err(format!("fields: neznáma operácia {other}"))),
    }
}

fn apply_create(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let field_id = text_of(op, "field_id")?;
    let entity = text_of(op, "entity")?;
    let name = text_of(op, "name")?;
    let kind = text_of(op, "kind")?;
    let precision = op.data.get("precision").and_then(Value::as_i64);
    let options: Option<String> = op
        .data
        .get("options")
        .map(|v| serde_json::to_string(v).unwrap_or_default());
    let tooltip = op.data.get("tooltip").and_then(Value::as_str).map(str::to_string);
    let default_value = op
        .data
        .get("default_value")
        .and_then(Value::as_str)
        .map(str::to_string);
    let show_column = match op.data.get("show_column") {
        Some(v) => i64::from(v.as_bool().unwrap_or(true)),
        None => 1,
    };
    // Pozíciu neurčuje klient: je to vlastnosť registra a klient by si ju
    // mohol navzájom rozhadzovať. Deterministicky ju dáva uzol.
    let position: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(position), 0) + 1 FROM fin_field_def \
             WHERE book_id = ?1 AND entity = ?2",
            params![op.book_id, entity],
            |r| r.get(0),
        )
        .map_err(|e| sql_err(format!("fields: {e}")))?;
    conn.execute(
        "INSERT INTO fin_field_def (field_id, book_id, entity, name, kind, precision, options, \
                tooltip, default_value, show_column, active, position, created_at, created_by) \
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,1,?11,?12,?13)",
        params![
            field_id,
            op.book_id,
            entity,
            name,
            kind,
            precision,
            options,
            tooltip,
            default_value,
            show_column,
            position,
            op.ts,
            op.by
        ],
    )
    .map_err(|e| sql_err(format!("fields: {e}")))?;
    Ok(())
}

fn apply_update(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let field_id = text_of(op, "field_id")?;
    let mut sets: Vec<String> = Vec::new();
    let mut args: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
    if let Some(v) = op.data.get("name").and_then(Value::as_str) {
        sets.push("name = ?".to_string());
        args.push(Box::new(v.to_string()));
    }
    if let Some(v) = op.data.get("tooltip").and_then(Value::as_str) {
        sets.push("tooltip = ?".to_string());
        args.push(Box::new(v.to_string()));
    }
    if let Some(v) = op.data.get("show_column").and_then(Value::as_bool) {
        sets.push("show_column = ?".to_string());
        args.push(Box::new(i64::from(v)));
    }
    if let Some(v) = op.data.get("active").and_then(Value::as_bool) {
        sets.push("active = ?".to_string());
        args.push(Box::new(i64::from(v)));
    }
    if let Some(v) = op.data.get("options") {
        sets.push("options = ?".to_string());
        args.push(Box::new(serde_json::to_string(v).unwrap_or_default()));
    }
    if sets.is_empty() {
        return Ok(());
    }
    sets.push("version = version + 1".to_string());
    args.push(Box::new(op.book_id.clone()));
    args.push(Box::new(field_id));
    let sql = format!(
        "UPDATE fin_field_def SET {} WHERE book_id = ? AND field_id = ?",
        sets.join(", ")
    );
    let refs: Vec<&dyn rusqlite::types::ToSql> = args.iter().map(|a| a.as_ref()).collect();
    conn.execute(sql.as_str(), refs.as_slice()).map_err(|e| sql_err(format!("fields: {e}")))?;
    Ok(())
}

fn apply_delete(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let field_id = text_of(op, "field_id")?;
    conn.execute(
        "DELETE FROM fin_field_def WHERE book_id = ?1 AND field_id = ?2",
        params![op.book_id, field_id],
    )
    .map_err(|e| sql_err(format!("fields: {e}")))?;
    Ok(())
}

fn apply_value_set(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let field_id = text_of(op, "field_id")?;
    let entity_id = text_of(op, "entity_id")?;
    // Entitu v dátach nečítame: drží ju definícia pola. Priradenie hodnoty
    // zlej entity chytá brána (`entity_kind_unsupported`, `entity_not_found`).
    let value = op
        .data
        .get("value")
        .ok_or_else(|| sql_err("fields: chýba value"))?;
    // Uložíme kanonický text. Brána (`gate`) už typ, presnosť aj voľby
    // skontrolovala; tu hodnotu len serializujeme rovnako ako ona.
    let stored = stored_text(value)?;
    conn.execute(
        "INSERT INTO fin_field_value (book_id, field_id, entity_id, value, updated_at, updated_by) \
         VALUES (?1,?2,?3,?4,?5,?6) \
         ON CONFLICT(book_id, field_id, entity_id) DO UPDATE SET \
           value = excluded.value, updated_at = excluded.updated_at, \
           updated_by = excluded.updated_by, version = fin_field_value.version + 1",
        params![op.book_id, field_id, entity_id, stored, op.ts, op.by],
    )
    .map_err(|e| sql_err(format!("fields: {e}")))?;
    Ok(())
}

fn apply_value_clear(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let field_id = text_of(op, "field_id")?;
    let entity_id = text_of(op, "entity_id")?;
    conn.execute(
        "DELETE FROM fin_field_value WHERE book_id = ?1 AND field_id = ?2 AND entity_id = ?3",
        params![op.book_id, field_id, entity_id],
    )
    .map_err(|e| sql_err(format!("fields: {e}")))?;
    Ok(())
}

/// Text, ktorý skutočne uložíme. Musí byť **totožný** s tým, ktorý
/// skontrolovala brána — inak by platilo, že validujeme iné, než ukladáme.
fn stored_text(value: &Value) -> Result<String, StoreError> {
    match value {
        Value::Bool(b) => Ok(if *b { "1".to_string() } else { "0".to_string() }),
        Value::String(s) => Ok(s.clone()),
        Value::Array(_) => {
            let mut items: Vec<String> = value
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap_or_default().to_string())
                .collect();
            items.sort();
            items.dedup();
            serde_json::to_string(&items).map_err(|e| sql_err(format!("fields: {e}")))
        }
        other => Err(sql_err(format!(
            "fields: hodnotu typu {} ukladáme iba ako reťazec, boolean alebo pole",
            match other {
                Value::Null => "null",
                Value::Number(_) => "číslo",
                Value::Object(_) => "objekt",
                _ => "?",
            }
        ))),
    }
}

fn text_of(op: &FinOp, key: &str) -> Result<String, StoreError> {
    op.data
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| sql_err(format!("fields: chýba {key}")))
}

// --- súčty, kvóty, zmazanie ----------------------------------------------

pub fn checksum_feed(
    feed: &mut dyn FnMut(&str, &str, usize) -> Result<(), StoreError>,
) -> Result<(), StoreError> {
    feed(
        "fin_field_def",
        "SELECT field_id, entity, name, kind, precision, options, tooltip, default_value, \
                show_column, active, position, created_at, created_by, version \
         FROM fin_field_def WHERE book_id = ?1 ORDER BY field_id",
        14,
    )?;
    feed(
        "fin_field_value",
        "SELECT field_id, entity_id, value, updated_at, updated_by, version \
         FROM fin_field_value WHERE book_id = ?1 ORDER BY field_id, entity_id",
        6,
    )
}

// **WI 296:** tu neboli `PURGE_SQL_VALUES` / `PURGE_SQL_DEFS` / `COUNT_SQL` —
// nikto necitoval ani jeden, pritom SQL duplikovali živú mazaciu cestu:
// modulu mažie `finance::PURGE_SQL` (naviazaná v `modules/mod.rs`) a per kniha
// inline rebuild wipe v `finance.rs`. Mŕtvy reťazec, ktorý vyzerá ako mechanizmus,
// je past: jeho úprava zmení nula správaní. Kompletnosť mazacej cesty drží brána
// `tests/finance_wi295_purge_attachments.rs` — ďalší duplikát nepridávame.

// --- testy ---------------------------------------------------------------


// --- filter podľa hodnoty poľa (F18f rez 2) --------------------------------
//
// Bez filtra je vlastné pole len stĺpec v registri — report z neho nedá
// urobiť. Syntax drží pri štítkoch, aby sa ju klient učil raz:
//
//   ?fields=nazov            entita má k poľu hodnotu
//   ?fields=nazov=hodnota    hodnota sedí presne
//   ?fields=!nazov           nesmie mať hodnotu
//   ?fields=!nazov=hodnota   nesmie mať túto hodnotu
//
// Termíny oddelené medzerou platia súčasne (AND), rovnako ako pri štítkoch.
//
// Hodnota sa porovnáva **presne** a klient ju musí poslať v kanonickom tvare,
// inak 400 `field_value_format`. Presne aj pri reťazcoch: index
// `fin_field_value_entity` je na surovom texte a normalizovať obe strany by
// znamenalo prehodiť index na SCAN, čo D-60 nedovoľuje. Používateľ si pole
// definuje sám, takže „Dovoz“ a „dovoz“ sú vedome dve rôzne hodnoty —
// rovnako, ako sú dve rôzne voľby vo výčte.
//
// `multichoice` sa v tomto reze filtrovať nedá: uložený text je JSON pole
// zoradených volieb, takže rovnosť neznamená „obsahuje voľbu“. Namiesto
// nesprávneho výsledku vrátime 400 `field_filter_unsupported`; contains
// potrebuje vlastný index a príde samostatne.

/// Text EXISTS fragmentu. Je to konštanta, nie reťazcový literal vnútri
/// funkcie, lebo test D-60 plánuje **presne tento tvar**, nie jeho kópiu.
pub const FILTER_EXISTS: &str = "SELECT 1 FROM fin_field_value fv \
                                 WHERE fv.book_id = t.book_id \
                                   AND fv.entity_id = t.tx_id \
                                   AND fv.field_id = ";

/// Jeden term filtra `?fields=`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldTerm {
    pub name: String,
    pub negate: bool,
    pub value: Option<String>,
}

/// Odmietnutie filtra so strojovo čitateľným kódom; REST ho mapuje na 400.
#[derive(Debug)]
pub struct FilterReject {
    pub code: &'static str,
    pub message: String,
}

pub fn parse_filter(raw: &str) -> Vec<FieldTerm> {
    let mut out = Vec::new();
    for chunk in raw.split_whitespace() {
        let (chunk, negate) = match chunk.strip_prefix('!') {
            Some(rest) => (rest, true),
            None => (chunk, false),
        };
        if chunk.is_empty() {
            continue;
        }
        match chunk.split_once('=') {
            Some((name, value)) if !name.is_empty() => out.push(FieldTerm {
                name: name.to_string(),
                negate,
                value: Some(value.to_string()),
            }),
            _ => out.push(FieldTerm {
                name: chunk.to_string(),
                negate,
                value: None,
            }),
        }
    }
    out
}

/// Postaví fragment k zoznamu transakcií. Názov poľa sa hľadá bez ohľadu na
/// veľkosť písmen (index `fin_field_name` je na `lower(name)`), hodnota
/// presne. `start` je poradové číslo prvého vlastného parametra — volajúci
/// už viaže svoje podmienky, a tak začiatok nie je konštanta. Pevné číslo
/// by znamenalo posunuté viazanie a **tichý zlý výsledok**, nie chybu.
pub fn filter_sql(
    conn: &rusqlite::Connection,
    book_id: &str,
    terms: &[FieldTerm],
    start: usize,
) -> Result<(String, Vec<String>), FilterReject> {
    let bad = |code: &'static str, message: String| FilterReject { code, message };
    if terms.is_empty() {
        return Ok((String::new(), Vec::new()));
    }
    let mut sql = String::new();
    let mut vals: Vec<String> = Vec::new();
    let mut mark = start;
    for term in terms {
        let found = conn.query_row(
            "SELECT field_id, kind, precision, options FROM fin_field_def \
             WHERE book_id = ?1 AND entity = 'transaction' AND lower(name) = ?2",
            rusqlite::params![book_id, term.name.to_lowercase()],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                ))
            },
        );
        let (field_id, kind, precision, options) = match found {
            Ok(v) => v,
            Err(rusqlite::Error::QueryReturnedNoRows) => {
                return Err(bad(
                    "field_not_found",
                    format!("pole '{}' pre transakcie v knihe nie je", term.name),
                ))
            }
            Err(e) => return Err(bad("query_error", format!("filter polí: {e}"))),
        };
        let canonical = match &term.value {
            None => None,
            Some(v) => {
                if kind == "multichoice" {
                    return Err(bad(
                        "field_filter_unsupported",
                        format!(
                            "pole '{}' je typu multichoice — filter podľa hodnoty zatiaľ \
                             nepodporujeme, rovnosť by neznamenala „obsahuje voľbu“",
                            term.name
                        ),
                    ));
                }
                let opts: Vec<String> = options
                    .as_deref()
                    .and_then(|o| serde_json::from_str(o).ok())
                    .unwrap_or_default();
                match canon_value(&kind, precision.map(|p| p as u8), &opts, &Value::String(v.clone())) {
                    Ok(c) => Some(c),
                    Err(e) => return Err(bad("field_value_format", e.reason)),
                }
            }
        };
        sql.push_str(if term.negate { "AND NOT EXISTS (" } else { "AND EXISTS (" });
        sql.push_str(FILTER_EXISTS);
        sql.push_str(&format!("?{mark}"));
        vals.push(field_id);
        mark += 1;
        if let Some(v) = canonical {
            sql.push_str(&format!(" AND fv.value = ?{mark}"));
            vals.push(v);
            mark += 1;
        }
        // Zátvorka patrí **až sem**: keby sa zavrela hneď za field_id,
        // podmienka hodnoty by bola mimo poddotazu a SQLite by hlásil
        // „no such column: fv.value“. Test to chytil, nie review.
        sql.push_str(") ");
    }
    Ok((sql, vals))
}


#[cfg(test)]
mod tests {
    use super::*;

    fn opts(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn f18f_desatinné_vyžaduje_presne_precision_miest() {
        // disciplína tvaru ako D-75, ale iný kód a žiadna mena
        let ok = canon_value("decimal", Some(2), &[], &Value::String("10.00".into()))
            .expect("platná hodnota");
        assert_eq!(ok, "10.00");
        for bad in ["1000", "10", "10.5", "10.005", "12.", ".50", "1e3", "010.00"] {
            let e = canon_value("decimal", Some(2), &[], &Value::String(bad.into()))
                .expect_err(&format!("{bad} musí byť odmietnuté"));
            assert!(
                e.reason.contains("field_value_format:"),
                "{bad}: {e:?}"
            );
            assert!(
                !e.reason.contains("amount_format"),
                "{bad}: peniaze a bežné desatinné pole sa nesmú zamieňať"
            );
        }
        // precision 0 = celé číslo bez bodky
        assert_eq!(
            canon_value("decimal", Some(0), &[], &Value::String("7".into())).unwrap(),
            "7"
        );
        assert!(canon_value("decimal", Some(0), &[], &Value::String("7.0".into())).is_err());
    }

    #[test]
    fn f18f_celé_číslo_je_reťazec_nie_json_číslo() {
        assert_eq!(
            canon_value("integer", None, &[], &Value::String("-42".into())).unwrap(),
            "-42"
        );
        assert!(canon_value("integer", None, &[], &Value::from(42)).is_err());
        assert!(canon_value("integer", None, &[], &Value::String("042".into())).is_err());
        assert!(canon_value("integer", None, &[], &Value::String("4.0".into())).is_err());
        assert!(canon_value(
            "integer",
            None,
            &[],
            &Value::String("9223372036854775808".into())
        )
        .is_err());
    }

    #[test]
    fn f18f_dátum_je_skutočný_kalendárny_dátum() {
        assert!(is_iso_date("2026-02-28"));
        assert!(is_iso_date("2024-02-29"), "prestupný rok");
        assert!(!is_iso_date("2026-02-29"), "neprestupný rok");
        assert!(!is_iso_date("2026-02-30"));
        assert!(!is_iso_date("2026-13-01"));
        assert!(!is_iso_date("26-02-28"));
        assert!(!is_iso_date("2026/02/28"));
        assert!(canon_value("date", None, &[], &Value::String("2026-02-30".into())).is_err());
    }

    #[test]
    fn f18f_čas_a_boolean() {
        assert!(is_hhmm("07:05"));
        assert!(is_hhmm("23:59:59"));
        assert!(!is_hhmm("24:00"));
        assert!(!is_hhmm("7:05"));
        assert_eq!(canon_value("bool", None, &[], &Value::Bool(true)).unwrap(), "1");
        assert_eq!(canon_value("bool", None, &[], &Value::Bool(false)).unwrap(), "0");
        assert!(canon_value("bool", None, &[], &Value::String("true".into())).is_err());
    }

    #[test]
    fn f18f_výčty_sedí_k_volbám_a_multichoice_je_určitý() {
        let o = opts(&["Dovoz", "Export"]);
        assert_eq!(
            canon_value("choice", None, &o, &Value::String("Export".into())).unwrap(),
            "Export"
        );
        assert!(canon_value("choice", None, &o, &Value::String("export".into())).is_err(),
            "voľba je case-sensitive, unikátna je bez ohľadu na veľkosť");
        // multichoice: zoradené a bez opakovaní, aby rovnaký výber dal
        // rovnaký riadok aj rovnaký kontrolný súčet
        // poradie výberu je jedno: rovnaká množina musí dať rovnaký riadok
        // aj rovnaký kontrolný súčet
        let a = canon_value("multichoice", None, &o, &serde_json::json!(["Export", "Dovoz"]))
            .expect("platné");
        let b = canon_value("multichoice", None, &o, &serde_json::json!(["Dovoz", "Export"]))
            .expect("platné");
        assert_eq!(a, b);
        assert_eq!(a, "[\"Dovoz\",\"Export\"]");
        // duplikát je chyba klienta, netichujeme
        assert!(canon_value("multichoice", None, &o, &serde_json::json!(["Export", "Export"]))
            .expect_err("duplikát musí padnúť")
            .reason
            .contains("bez opakovaných volieb"));
        assert!(canon_value("multichoice", None, &o, &serde_json::json!(["Iné"])).is_err());
    }

    #[test]
    fn f18f_ladder_obsahuje_v7_a_entity_a_typy_sedí_karte() {
        assert!(MIGRATION_V7.contains("CREATE TABLE fin_field_def"));
        assert!(MIGRATION_V7.contains("CREATE TABLE fin_field_value"));
        assert_eq!(ENTITY_KINDS.len(), 6);
        assert_eq!(FIELD_KINDS.len(), 8);
        assert!(LIVE_ENTITY_KINDS.contains(&"account"));
        assert!(LIVE_ENTITY_KINDS.contains(&"transaction"));
    }

    #[test]
    fn f18f_tvar_operácie_odmietne_nesmysel_skôr_než_dá_dieru() {
        // typ poľa bez presnosti
        let e = validate_shape(
            "field_create",
            &serde_json::json!({
                "field_id": "0e9a1b2c-3d4e-5f60-7182-93a4b5c6d7e8",
                "entity": "account", "name": "Výnos", "kind": "decimal"
            }),
            ParseMode::Live,
        )
        .expect_err("decimal bez precision");
        assert!(e.reason.contains("precision"), "{e:?}");
        // entita mimo zoznamu
        let e = validate_shape(
            "field_create",
            &serde_json::json!({
                "field_id": "0e9a1b2c-3d4e-5f60-7182-93a4b5c6d7e8",
                "entity": "zvieracie", "name": "Výnos", "kind": "text"
            }),
            ParseMode::Live,
        )
        .expect_err("neznáma entita");
        assert!(e.reason.contains("unknown_entity_kind"), "{e:?}");
        // premenovanie na typ poľa
        let e = validate_shape(
            "field_update",
            &serde_json::json!({
                "field_id": "0e9a1b2c-3d4e-5f60-7182-93a4b5c6d7e8", "kind": "integer"
            }),
            ParseMode::Live,
        )
        .expect_err("typ poľa je nemenný");
        assert!(e.reason.contains("field_kind_immutable"), "{e:?}");
    }
}
