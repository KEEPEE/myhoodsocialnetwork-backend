//! **WI 349 (F18k rez 1):** majetok — tabuľa `fin_asset` (migrácia **V22**),
//! operácie `asset_create`/`asset_update`/`asset_trash` a ich brány. Doména
//! (`crates/finance/src/asset.rs`) sa **neprepisuje**, len uskladňuje: do
//! stĺpcov idú hodnoty, ktoré nesie `Asset`, a kódy diktuje ona (D-37 —
//! test `wi349_ddl_kody_sedia_s_doménou` pinuje, že DDL nesie tou istú
//! abecedu, takže druhá pravda nemôže vzniknúť). **REST routy, kontraktné
//! fixtúry a dashboard v tomto MR nie sú** (druhé MR); dashboard bude
//! imania filtrovať `trashed_at IS NULL`, schéma to len pripravuje.
//!
//! **`trashed_at` ≠ `closed_at` (rozhodnutie riaditeľa #4581):** `closed_at`
//! je uzavretý majetok (predaný/odpísaný, WI 92; `AssetStatus::Closed`) —
//! riadok je živý a zobrazuje sa. `trashed_at` je kôš (mäkké zmazanie,
//! D-09/D-125) — riadok sa **nemaže**, `NULL` = živý záznam. Zlúčiť ich
//! znamenalo tvrdiť, že uzavretý majetok je zmazaný, alebo že koš je uzavretie.
//! Mená `_at` sú mená z rozhodnutia, hodnotou je **ISO deň** (rovnako ako
//! `trashed_on`/`closed_on` inde v module) — nahlásené ako otvorená otázka.
//!
//! **Prečo V22 (D-62):** slot 22 je voľný, V21 patrí WI 338 a je v `main`
//! skôr; rebrík `1..=FIN_SCHEMA_VERSION` musí byť súvislý
//! (`d62_finance_ladder_matches_schema_version`) a nižší/duplicitný slot by
//! `apply_module_migrations` ticho preskočil.
//!
//! **Prečo `FIN_PROJECTION_VERSION` rastie 15 → 16 (D-35):** `fin_asset`
//! **píše `apply_op`**, je to obsah knihy odvoditeľný z logu. Súčet, ktorý o
//! ňom mlčí, je rovnaký pre knihu s imanim aj bez neho — rebuild by tvrdil
//! hodnotu, ktorú nik nevypočítal (meria `wi124_rebuild_z_logu_zahrna_prijemcov`).
//! Proti-vzor V21 tu neplatí: `fin_reminder_log` je **mimo logu operácií**.
//! Feed hashuje aj label prázdnej tabuľky → mení sa súčet každej knihy,
//! preto **rebuild = recompute, nie prepis dát**.
//!
//! `CHECK` na kódy je v DDL preto, lebo to robia aj iné tabule
//! (`fin_project.kind`, `fin_expense.status`, `fin_invoice.kind`). Tabuľa je
//! dáta knihy → je v `PURGE_SQL` aj `COUNT_SQL` (brána WI 295) a vo wipe-liste
//! rebuildu. Chybové vety nemenujú tabuľu ani stĺpce (WI 316) — menujú kľúč
//! operácie a dôvod.

use super::fields::{name_of, req_str};
use super::accounts::{
    domain_currency, ensure_version, opt_date, opt_uuid, reject_unknown_keys, req_date, req_uuid,
};
use super::{
    canonical_role, is_currency, is_uuid, member_role, resolve_currency_scale,
    resolve_currency_scale_accepted, role_allows, sql_err, FinOp, ModuleOpError, ParseMode,
    StoreError,
};
use finance_dom::{
    rate_from_text, AccountId, Asset, AssetBook, AssetId, AssetStatus, AssetType, BookId, Date,
    Money, RevaluationMethod, RevaluationMode, RevaluationPolicy, MAX_ASSET_NAME_CHARS,
    MAX_ASSET_NOTES_CHARS,
};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde_json::Value;
use std::collections::HashSet;

/// Migrácia **V22**. Stĺpce = to, čo nesie doména `Asset`: `id`→`asset_id`,
/// `book`→`book_id`, `name`, `asset_type`, `status`, `currency`+`value`→
/// `currency`/`currency_scale`/`value_minor` (rozhodnutie 1 domény: hodnota
/// je **základ + ukotvenie + politika**, nie „aktuálny stĺpec“; rad ručných
/// precenení je v logu, nie v tabuli), `opened`→`opened_on`,
/// `anchor`→`anchor_on` (pri create = `opened_on`, ako `Asset::create`),
/// `account`→`account_id`, `notes`→`note`,
/// `policy`→`policy_mode`/`policy_method`/`annual_rate`. K tomu dva stĺpce
/// rozhodnutia #4581 (`closed_at`, `trashed_at`) a index `(book_id,
/// closed_at)` doslova podľa neho. `STRICT` je konvencia nových tabúl modulu;
/// parciálny unikátny index mena drží pravidlo domény `assert_name_free`
/// (D-09: kôš meno **uvoľní**, preto `WHERE trashed_at IS NULL`).
pub const MIGRATION_V22: &str = "
CREATE TABLE fin_asset (
  book_id        TEXT NOT NULL,
  asset_id       TEXT NOT NULL,
  name           TEXT NOT NULL,
  asset_type     TEXT NOT NULL CHECK(asset_type IN ('real_estate','vehicle','household','art','jewellery','cash','other')),
  status         TEXT NOT NULL DEFAULT 'open' CHECK(status IN ('open','closed')),
  currency       TEXT NOT NULL,
  currency_scale INTEGER NOT NULL,
  value_minor    INTEGER NOT NULL,
  opened_on      TEXT NOT NULL,
  anchor_on      TEXT NOT NULL,
  closed_at      TEXT,
  account_id     TEXT,
  policy_mode    TEXT NOT NULL DEFAULT 'none' CHECK(policy_mode IN ('none','appreciates','depreciates')),
  policy_method  TEXT NOT NULL DEFAULT 'compound' CHECK(policy_method IN ('compound','linear')),
  annual_rate    TEXT NOT NULL DEFAULT '0',
  note           TEXT NOT NULL DEFAULT '',
  created_at     INTEGER NOT NULL,
  created_by     TEXT NOT NULL,
  version        INTEGER NOT NULL DEFAULT 1,
  trashed_at     TEXT,
  PRIMARY KEY (book_id, asset_id)
) STRICT;
CREATE UNIQUE INDEX fin_asset_name_live ON fin_asset (book_id, lower(name)) WHERE trashed_at IS NULL;
CREATE INDEX fin_asset_book_closed ON fin_asset (book_id, closed_at);
";

/// Rodina operácií majetku. **WI 496:** `asset_restore` je štvrtá. Kôš má
/// inverznú **operáciu**, nie inverzné pole: `asset_update` kôš nepozná
/// (`AssetUpdate` má `deny_unknown_fields` a žiadne `trashed_at`) a tvar
/// `asset_trash` s `null` (vzor `restore_txn`) by z operácie, ktorá vždy
/// nesie dátum koša, urobil dvojtvar. Variant A karty 496.
pub const ASSET_OP_TYPES: [&str; 4] = [
    "asset_create",
    "asset_update",
    "asset_trash",
    "asset_restore",
];

pub fn is_asset_op(op_type: &str) -> bool {
    ASSET_OP_TYPES.contains(&op_type)
}

/// **WI 349 (F18k rez 2A):** REST potrebuje vedieť, ktoré akcie spravujú
/// inventúrku → 403 `not_manager`. Rozhoduje tá istá trojica ako
/// `role_allows` a WS brána — jedno miesto, dva dvere (D-37).
pub fn is_manage_asset_op(op: &str) -> bool {
    ASSET_OP_TYPES.contains(&op)
}

/// **Predikát „živý majetok“ — jedno miesto (D-37, WI 407).** Kôš je
/// `trashed_at` (#4581, D-09); uzavretý majetok (`closed_at`) živý **je** a
/// v inventúre sa zobrazuje. Dverá, ktoré ho používajú: `asset_id_by_name`
/// (brána kolízie mena — zrkadlí parciálny unikátny index z DDL) a
/// `rest_assets::list_assets` (inventúrny zoznam). DDL index
/// (`fin_asset_name_live`) drží to isté pravidlo, ale je to vetou schémy,
/// nie SQL reťazec, ktorý by sa dal zložiť — preto sa nedotýka (WI 349).
/// Na rozdiel od účtov, kde to je `LIVE_TX`, tento predikát nepotrebuje
/// parameter dátumu pohľadu: kôš má u majetku hodnotu, nie hranicu.
pub(crate) const LIVE_ASSET_WHERE: &str = "trashed_at IS NULL";

/// Povolené kódy **prepisujú doménu** (`as_str()`), nie tento modul (D-37).
fn type_codes() -> Vec<&'static str> {
    AssetType::ALL.iter().map(|t| t.as_str()).collect()
}
fn status_codes() -> [&'static str; 2] {
    [AssetStatus::Open.as_str(), AssetStatus::Closed.as_str()]
}
fn mode_codes() -> [&'static str; 3] {
    [
        RevaluationMode::None.as_str(),
        RevaluationMode::Appreciates.as_str(),
        RevaluationMode::Depreciates.as_str(),
    ]
}
fn method_codes() -> [&'static str; 2] {
    [
        RevaluationMethod::PercentCompound.as_str(),
        RevaluationMethod::Linear.as_str(),
    ]
}

// --- tvary (bez prístupu k DB) -------------------------------------------

fn code_of<'a>(data: &'a Value, key: &str, allowed: &[&'static str]) -> Result<&'a str, ModuleOpError> {
    let v = req_str(data, key)?;
    if !allowed.contains(&v) {
        return Err(ModuleOpError::new(format!(
            "{key}: neznamy kod — povolene su {}",
            allowed.join(", ")
        )));
    }
    Ok(v)
}

/// Mena a jej škála **tým istým pravidlom ako účty** (D-37): Live = neznáma
/// mena bez deklarovanej škály padá na `currency_scale_unknown`, Replay =
/// historická akceptácia (rozhodnutie #1788).
fn currency_of(data: &Value, mode: ParseMode) -> Result<u8, ModuleOpError> {
    let cur = req_str(data, "currency")?;
    if !is_currency(cur) {
        return Err(ModuleOpError::new(
            "currency: musi byt 3 velke pismena (ISO 4217 alebo vlastna)",
        ));
    }
    let declared = match data.get("currency_scale") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_i64() {
            Some(n) if (0..=8).contains(&n) => Some(n as u8),
            _ => {
                return Err(ModuleOpError::new(
                    "currency_scale: deklarovana skala musi byt 0..=8",
                ))
            }
        },
    };
    match mode {
        ParseMode::Live => resolve_currency_scale(cur, declared),
        ParseMode::Replay => resolve_currency_scale_accepted(cur, declared),
    }
    .map_err(ModuleOpError::new)
}

/// Len **overí** povinnú poznámku `data.{key}` (strop
/// `MAX_ASSET_NOTES_CHARS`); hodnotu nevracia (WI 445: `check_*`).
fn check_asset_note(data: &Value, key: &str) -> Result<(), ModuleOpError> {
    if req_str(data, key)?.chars().count() > MAX_ASSET_NOTES_CHARS {
        return Err(ModuleOpError::new(format!(
            "{key}: poznamka je dlhsia ako {MAX_ASSET_NOTES_CHARS} znakov"
        )));
    }
    Ok(())
}

/// `value_minor` je celé číslo v najmenších jednotkách (D-35, vzor
/// `expense_create`), nikdy float. Záporná hodnota nie je majetok.
fn value_of(data: &Value) -> Result<i64, ModuleOpError> {
    let v = data
        .get("value_minor")
        .and_then(Value::as_i64)
        .ok_or_else(|| ModuleOpError::new("value_minor: musi byt cele cislo (minor units)"))?;
    if v < 0 {
        return Err(ModuleOpError::new("value_minor: hodnota majetku nesmie byt zaporna"));
    }
    Ok(v)
}

/// Ročná sadzba: kanonický desatinný text (`rate_from_text`) a rozsah
/// **podľa domény** (`RevaluationPolicy::rate_in_range`, D-37).
fn rate_of(data: &Value) -> Result<(), ModuleOpError> {
    let d = rate_from_text(req_str(data, "annual_rate")?)
        .map_err(|_| ModuleOpError::new("annual_rate: musi byt kanonicke desatinne cislo"))?;
    if !RevaluationPolicy::rate_in_range(d) {
        return Err(ModuleOpError::new(
            "annual_rate: sadzba je mimo rozsahu politiky precenenia",
        ));
    }
    Ok(())
}

const CREATE_KEYS: [&str; 12] = [
    "asset_id", "name", "asset_type", "currency", "currency_scale", "value_minor", "opened_on",
    "account_id", "note", "policy_mode", "policy_method", "annual_rate",
];
/// Meniteľné polia `asset_update` (`annual_rate` je mimo zoznamu len preto,
/// lebo sa testuje samostatne — do `allowed` ho pridávame tiež).
const UPDATE_KEYS: [&str; 12] = [
    "asset_id", "name", "note", "account_id", "status", "closed_at", "value_minor", "anchor_on",
    "currency", "currency_scale", "policy_mode", "policy_method",
];

/// Tvar `data` **bez stavu knihy** — volá `parse_op`, teda WS aj REST tou
/// istou funkciou (D-37). Stráž neznámych kľúčov beží len v `Live` (#1788).
pub fn validate_shape(op_type: &str, data: &Value, mode: ParseMode) -> Result<(), ModuleOpError> {
    match op_type {
        "asset_create" => {
            req_uuid(data, "asset_id")?;
            name_of(data, "name", MAX_ASSET_NAME_CHARS)?;
            code_of(data, "asset_type", &type_codes())?;
            currency_of(data, mode)?;
            value_of(data)?;
            req_date(data, "opened_on")?;
            opt_uuid(data, "account_id")?;
            if data.get("note").is_some() {
                check_asset_note(data, "note")?;
            }
            if data.get("policy_mode").is_some() {
                code_of(data, "policy_mode", &mode_codes())?;
            }
            if data.get("policy_method").is_some() {
                code_of(data, "policy_method", &method_codes())?;
            }
            if data.get("annual_rate").is_some() {
                rate_of(data)?;
            }
            // `anchor_on` tu nie je: doména kotví hodnotu k dátumu vzniku
            // (`Asset::create`: anchor = opened). Prijať iné ukotvenie by
            // znamenalo, že uzol vie niečo, čo doména pri create nerobí.
            reject_unknown_keys(data, &CREATE_KEYS, mode)?;
        }
        "asset_update" => {
            req_uuid(data, "asset_id")?;
            if data.get("name").is_some() {
                name_of(data, "name", MAX_ASSET_NAME_CHARS)?;
            }
            if data.get("note").is_some() {
                check_asset_note(data, "note")?;
            }
            opt_uuid(data, "account_id")?;
            if data.get("status").is_some() {
                code_of(data, "status", &status_codes())?;
            }
            opt_date(data, "closed_at")?;
            if data.get("policy_mode").is_some() {
                code_of(data, "policy_mode", &mode_codes())?;
            }
            if data.get("policy_method").is_some() {
                code_of(data, "policy_method", &method_codes())?;
            }
            if data.get("annual_rate").is_some() {
                rate_of(data)?;
            }
            if data.get("currency").is_some() {
                currency_of(data, mode)?;
            }
            // Precenenie je **dvojica**: hodnota bez ukotvenia (alebo naopak)
            // by nechala rad hodnoty bez dátumu — doména `Revalue` nesie
            // oboje naraz.
            let hodnota = data.get("value_minor").is_some();
            if hodnota != data.get("anchor_on").is_some() {
                return Err(ModuleOpError::new(
                    "asset_update: value_minor a anchor_on patria spolu (precenenie)",
                ));
            }
            if hodnota {
                value_of(data)?;
                req_date(data, "anchor_on")?;
            }
            // Prázdny update by zdvihol `version` bez zmeny (rovnaké pravidlo
            // ako `payee_update`).
            let mut allowed = UPDATE_KEYS.to_vec();
            allowed.push("annual_rate");
            if !allowed.iter().skip(1).any(|k| data.get(*k).is_some()) {
                return Err(ModuleOpError::new(
                    "asset_update: treba aspon jednu menitelnu polozku",
                ));
            }
            reject_unknown_keys(data, &allowed, mode)?;
        }
        "asset_trash" => {
            req_uuid(data, "asset_id")?;
            // Dátum koša nesie **operácia** (D-35: `apply` nepozná hodiny).
            req_date(data, "trashed_at")?;
            reject_unknown_keys(data, &["asset_id", "trashed_at"], mode)?;
        }
        "asset_restore" => {
            // **WI 496:** obnova **nepasie dátum**. `trashed_at` nie je pole
            // operácie — NULL je jej výsledok. Prijať tu `trashed_at` by
            // znamenalo, že klient môže obnoviť na ľubovoľný dátum, a
            // absencia by znamenala totiež niečo iné (D-64).
            // `expected_version` je pole **obálky**, nie `data` (D-64).
            req_uuid(data, "asset_id")?;
            reject_unknown_keys(data, &["asset_id"], mode)?;
        }
        _ => {}
    }
    Ok(())
}

// --- čítanie ------------------------------------------------------------

struct AssetRow {
    /// uložené (orezané) meno — `asset_restore` z neho zisťuje kolíziu
    /// voči živému unikátu `fin_asset_name_live` (WI 496)
    name: String,
    currency: String,
    opened_on: String,
    closed_at: Option<String>,
    version: i64,
    trashed_at: Option<String>,
}

fn asset_row(conn: &Connection, book_id: &str, asset_id: &str) -> Result<Option<AssetRow>, ModuleOpError> {
    conn.query_row(
        "SELECT name, currency, opened_on, closed_at, version, trashed_at \
         FROM fin_asset WHERE book_id = ?1 AND asset_id = ?2",
        params![book_id, asset_id],
        |r| {
            Ok(AssetRow {
                name: r.get(0)?,
                currency: r.get(1)?,
                opened_on: r.get(2)?,
                closed_at: r.get(3)?,
                version: r.get(4)?,
                trashed_at: r.get(5)?,
            })
        },
    )
    .optional()
    .map_err(|e| ModuleOpError::new(format!("majetok: {e}")))
}

/// Mena uložená v riadku (kontrola meny proti účtu, jedno miesto).
fn asset_currency(conn: &Connection, book_id: &str, asset_id: &str) -> Result<String, ModuleOpError> {
    let currency = asset_row(conn, book_id, asset_id)?
        .map(|r| r.currency)
        .ok_or_else(|| ModuleOpError::new("asset_not_found: majetok neexistuje"))?;
    Ok(currency)
}

/// Mena bez ohľadu na veľkosť písmen, len **živá** — presne predikát
/// parciálneho unikátneho indexu. Brána by inak pýtala niečo iné, než index
/// stráže (hierarchia `fin_payee_name` vs. `payee_id_by_name`).
fn asset_id_by_name(conn: &Connection, book_id: &str, name: &str) -> Result<Option<String>, ModuleOpError> {
    conn.query_row(
        &format!(
            "SELECT asset_id FROM fin_asset \
             WHERE book_id = ?1 AND lower(name) = lower(?2) AND {LIVE_ASSET_WHERE}"
        ),
        params![book_id, name],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .map_err(|e| ModuleOpError::new(format!("majetok: {e}")))
}

/// Viazba na majetkový účet (rozhodnutie 3 domény): účet existuje, je živý,
/// je typu `asset` a jeho **mena sa rovná** mene majetku — inak by ten istý
/// majetok mal dve sumy v dvoch menách a žiadne pravidlo, ktorá je pravdivá.
fn check_account_ref(
    conn: &Connection,
    book_id: &str,
    account_id: &str,
    asset_currency: &str,
) -> Result<(), ModuleOpError> {
    let row = conn
        .query_row(
            "SELECT name, currency, type, trashed_on FROM fin_account \
             WHERE book_id = ?1 AND account_id = ?2",
            params![book_id, account_id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?)),
        )
        .optional()
        .map_err(|e| ModuleOpError::new(format!("majetok: {e}")))?;
    let Some((name, currency, typ, trashed)) = row else {
        return Err(ModuleOpError::new(format!(
            "asset_account_not_found: ucet {account_id} v knihe neexistuje"
        )));
    };
    if trashed.is_some() {
        return Err(ModuleOpError::new(format!(
            "asset_account_not_found: ucet '{name}' je v koši"
        )));
    }
    if typ != "asset" {
        return Err(ModuleOpError::new(format!(
            "asset_account_type: ucet '{name}' nie je majetkovy ucet"
        )));
    }
    if currency != asset_currency {
        return Err(ModuleOpError::new(format!(
            "asset_currency_mismatch: majetok je v mene {asset_currency}, ucet '{name}' v {currency}"
        )));
    }
    Ok(())
}

// --- loader (WI 407, read bridge) ------------------------------------------

/// Surový riadok `fin_asset` — len `rusqlite`-get, bez doménového slovníka.
/// Prevod na `Asset` je samostatná funkcia, aby mapa mohla vrátiť chybu
/// s menom stĺpca (nie `rusqlite::Error` z konverzie enumu).
struct RawAssetRow {
    asset_id: String,
    name: String,
    asset_type: String,
    status: String,
    currency: String,
    currency_scale: i64,
    value_minor: i64,
    opened_on: String,
    anchor_on: String,
    closed_at: Option<String>,
    account_id: Option<String>,
    policy_mode: String,
    policy_method: String,
    annual_rate: String,
    note: String,
}

impl RawAssetRow {
    fn from_row(r: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            asset_id: r.get(0)?,
            name: r.get(1)?,
            asset_type: r.get(2)?,
            status: r.get(3)?,
            currency: r.get(4)?,
            currency_scale: r.get(5)?,
            value_minor: r.get(6)?,
            opened_on: r.get(7)?,
            anchor_on: r.get(8)?,
            closed_at: r.get(9)?,
            account_id: r.get(10)?,
            policy_mode: r.get(11)?,
            policy_method: r.get(12)?,
            annual_rate: r.get(13)?,
            note: r.get(14)?,
        })
    }
}

/// Dátový stĺpec → doménový `Date`. Neplatný dátum je **chyba s menom
/// stĺpca**, nie tichý fallback — loader nemaľuje (D-35: hodnotu, ktorú
/// nik nevypočítal, nesmie nik tvrdiť).
fn dom_date(column: &str, text: &str) -> Result<Date, StoreError> {
    Date::from_iso(text).map_err(|e| sql_err(format!("fin_asset.{column}: neplatny datum {text:?} ({e})")))
}

/// UUID stĺpec → doménové `u64` id (`ids.rs` sú `u64`, sklad nesie UUID).
/// Read-bridge projektuje **prvých 16 hex cifier** UUID: projekcia nie je
/// bijekcia, ale je stabilná pre riadok a kolíziu v rámci knihy loader
/// **odhalí** (`asset_book`), netvrdí ju ticho.
fn dom_id(column: &str, uuid: &str) -> Result<u64, StoreError> {
    if !is_uuid(uuid) {
        return Err(sql_err(format!("fin_asset.{column}: ocakavany UUID, dostane {uuid:?}")));
    }
    let hex = uuid.replace('-', "");
    u64::from_str_radix(&hex[..16], 16)
        .map_err(|e| sql_err(format!("fin_asset.{column}: {e}")))
}

/// Kód politiky → doménový enum. Abecedu diktuje doména (`as_str()`, D-37 /
/// D-126) — neopisujeme ju druhý raz reťazcami.
fn dom_mode(column: &str, code: &str) -> Result<RevaluationMode, StoreError> {
    if code == RevaluationMode::None.as_str() {
        Ok(RevaluationMode::None)
    } else if code == RevaluationMode::Appreciates.as_str() {
        Ok(RevaluationMode::Appreciates)
    } else if code == RevaluationMode::Depreciates.as_str() {
        Ok(RevaluationMode::Depreciates)
    } else {
        Err(sql_err(format!("fin_asset.{column}: neznamy kod {code:?}")))
    }
}

fn dom_method(column: &str, code: &str) -> Result<RevaluationMethod, StoreError> {
    if code == RevaluationMethod::PercentCompound.as_str() {
        Ok(RevaluationMethod::PercentCompound)
    } else if code == RevaluationMethod::Linear.as_str() {
        Ok(RevaluationMethod::Linear)
    } else {
        Err(sql_err(format!("fin_asset.{column}: neznamy kod {code:?}")))
    }
}

/// Jeden riadok → doménový `Asset`. Kde sa mapovať nedá (neplatný dátum,
/// neznámy kód, nekanonická sadzba), vracia chybu **s menom stĺpca** —
/// tichá konverzia na východiskovú hodnotu je zakázaná.
fn asset_from_row(book: BookId, row: RawAssetRow) -> Result<Asset, StoreError> {
    let scale = u8::try_from(row.currency_scale).map_err(|_| {
        sql_err(format!(
            "fin_asset.currency_scale: skala {} nie je 0..=8",
            row.currency_scale
        ))
    })?;
    let currency = domain_currency(&row.currency, scale)
        .map_err(|e| sql_err(format!("fin_asset.currency: {}", e.reason)))?;
    let asset_type = row
        .asset_type
        .parse::<AssetType>()
        .map_err(|_| sql_err(format!("fin_asset.asset_type: neznamy kod {:?}", row.asset_type)))?;
    let status = if row.status == AssetStatus::Open.as_str() {
        AssetStatus::Open
    } else if row.status == AssetStatus::Closed.as_str() {
        AssetStatus::Closed
    } else {
        return Err(sql_err(format!("fin_asset.status: neznamy kod {:?}", row.status)));
    };
    let policy = RevaluationPolicy {
        mode: dom_mode("policy_mode", &row.policy_mode)?,
        method: dom_method("policy_method", &row.policy_method)?,
        annual_rate: rate_from_text(&row.annual_rate).map_err(|_| {
            sql_err(format!(
                "fin_asset.annual_rate: nekanonicke desatinne cislo {:?}",
                row.annual_rate
            ))
        })?,
    };
    Ok(Asset {
        id: AssetId(dom_id("asset_id", &row.asset_id)?),
        book,
        name: row.name,
        asset_type,
        status,
        currency: currency.clone(),
        value: Money::new(row.value_minor, currency),
        anchor: dom_date("anchor_on", &row.anchor_on)?,
        opened: dom_date("opened_on", &row.opened_on)?,
        closed_on: row
            .closed_at
            .as_deref()
            .map(|s| dom_date("closed_at", s))
            .transpose()?,
        account: match row.account_id.as_deref() {
            Some(s) => Some(AccountId(dom_id("account_id", s)?)),
            None => None,
        },
        policy,
        notes: row.note,
    })
}

/// **WI 407 (read bridge):** doménový `AssetBook` z riadkov `fin_asset`
/// pre **jednu** knihu. Dashboard počíta imanie doménou
/// (`AssetBook::net_worth`, D-37 — jedno miesto výpočtu hodnoty); uzol k
/// tomu dodá množinu riadkov a teda predikát živého majetku
/// (`{LIVE_ASSET_WHERE}`, #4581) — doména kôš nepozná, jej jediná
/// „zmiznutá“ je `Delete` = hard delete (D-09).
///
/// **Prečo nie replay operácií:** `AssetBook::apply` je write-cesta —
/// potrebuje `AccountBook` a brány (majetkový účet, zhoda meny) by bežali
/// znova. Riadky už bránou aj `CHECK`-mi DDL prešli pri zápise; loader
/// **mapuje** a nedá sa ticho doplniť (anotácia konstruktora
/// `AssetBook::with_assets`).
///
/// **Determinizmus:** `ORDER BY asset_id` (tá istá veta ako `checksum_feed`).
pub fn asset_book(conn: &Connection, book_id: &str) -> Result<AssetBook, StoreError> {
    let book = BookId(dom_id("book_id", book_id)?);
    let mut stmt = conn.prepare(&format!(
        "SELECT asset_id, name, asset_type, status, currency, currency_scale, \
                value_minor, opened_on, anchor_on, closed_at, account_id, \
                policy_mode, policy_method, annual_rate, note \
         FROM fin_asset WHERE book_id = ?1 AND {LIVE_ASSET_WHERE} \
         ORDER BY asset_id"
    ))?;
    let mut assets: Vec<Asset> = Vec::new();
    let mut videne_ids: HashSet<u64> = HashSet::new();
    for row in stmt.query_map(params![book_id], RawAssetRow::from_row)? {
        let asset = asset_from_row(book, row?)?;
        if !videne_ids.insert(asset.id.0) {
            return Err(sql_err(format!(
                "fin_asset.asset_id: dva zive riadky mapuju na ten isty domenovy id {}",
                asset.id.0
            )));
        }
        assets.push(asset);
    }
    Ok(AssetBook::with_assets(book, assets))
}

// --- brána --------------------------------------------------------------

pub fn gate(conn: &Connection, op: &FinOp, author: &str, book_known: bool) -> Result<(), ModuleOpError> {
    if !is_asset_op(&op.op_type) {
        return Ok(());
    }
    if !book_known {
        return Err(ModuleOpError::new("book_not_found: kniha neexistuje"));
    }
    let role = member_role(conn, &op.book_id, author)
        .map_err(|e| ModuleOpError::new(e.to_string()))?
        .unwrap_or_default();
    let role = canonical_role(&role);
    let action = op.op_type.as_str();
    // Inventúru knihy spravuje Vlastník/Správca (tá istá hladina ako účty);
    // zlyhanie rolou nesie `not_manager`.
    if !role_allows(role, action) {
        return Err(ModuleOpError::new(format!("not_manager: role {role} nesmie {action}")));
    }

    match action {
        "asset_create" => {
            let id = req_uuid(&op.data, "asset_id")?;
            let name = name_of(&op.data, "name", MAX_ASSET_NAME_CHARS)?;
            if asset_row(conn, &op.book_id, &id)?.is_some() {
                return Err(ModuleOpError::new("asset_exists: asset_id sa uz pouziva"));
            }
            // Brána povie kolíziu menom **pred** zápisom: SQLite by ju hlásil
            // ako `UNIQUE constraint failed`, strojovo nerozlíšiteľne.
            if asset_id_by_name(conn, &op.book_id, &name)?.is_some() {
                return Err(ModuleOpError::new(format!(
                    "asset_name_exists: majetok '{name}' v knihe uz existuje (bez ohladu na velkost pismen)"
                )));
            }
            if let Some(acc) = opt_uuid(&op.data, "account_id")? {
                check_account_ref(conn, &op.book_id, &acc, req_str(&op.data, "currency")?)?;
            }
        }
        "asset_update" => {
            let id = req_uuid(&op.data, "asset_id")?;
            let Some(row) = asset_row(conn, &op.book_id, &id)? else {
                return Err(ModuleOpError::new("asset_not_found: majetok neexistuje"));
            };
            if row.trashed_at.is_some() {
                // **WI 496:** „obnova je druhy MR“ platilo na cc66854 a už
                // neplatí — obnova je operácia `asset_restore` tejto karty.
                // Veta to hovorí menom, aby si klient nenechal vysvetľovať,
                // kam má ísť (D-127).
                return Err(ModuleOpError::new(
                    "asset_trashed: majetok v koši sa nedá menit (obnov je operacia asset_restore)",
                ));
            }
            ensure_version(op, row.version)?;
            if op.data.get("name").is_some() {
                let name = name_of(&op.data, "name", MAX_ASSET_NAME_CHARS)?;
                if let Some(other) = asset_id_by_name(conn, &op.book_id, &name)? {
                    if other != id {
                        return Err(ModuleOpError::new(format!(
                            "asset_name_exists: meno '{name}' uz ma iny majetok"
                        )));
                    }
                }
            }
            // Uzavretie: `closed_at` povinný a nesmie predchádzať vzniku
            // (doména `Close { on }`: `on >= opened`). Otvorenie `closed_at`
            // vymaže — absencia nie je vymazanie (D-64), preto `status: open`
            // bez `closed_at` je platná dvojica.
            if op.data.get("status").and_then(Value::as_str) == Some(AssetStatus::Closed.as_str()) {
                let on = req_date(&op.data, "closed_at")?;
                if on.as_str() < row.opened_on.as_str() {
                    return Err(ModuleOpError::new(
                        "asset_close_before_open: uzavrety datum nesmie byt pred datumom vzniku",
                    ));
                }
            }
            // Precenenie: ukotvenie nesmie byť pred vznikom ani za uzavretím
            // (doména `Revalue { on }`). Hranica je tá, čo platí **po** tejto
            // operácii — ak uzavieraju, berieme `closed_at` z operácie.
            if let Some(anchor) = op.data.get("anchor_on").and_then(Value::as_str) {
                if anchor < row.opened_on.as_str() {
                    return Err(ModuleOpError::new(
                        "asset_anchor_before_open: ukotvenie hodnoty nesmie byt pred datumom vzniku",
                    ));
                }
                let uzavieraju =
                    op.data.get("status").and_then(Value::as_str) == Some(AssetStatus::Closed.as_str());
                let hranica = if uzavieraju {
                    op.data.get("closed_at").and_then(Value::as_str)
                } else {
                    row.closed_at.as_deref()
                };
                if let Some(h) = hranica {
                    if anchor > h {
                        return Err(ModuleOpError::new(
                            "asset_anchor_after_close: ukotvenie hodnoty nesmie byt za uzavretim",
                        ));
                    }
                }
            }
            if let Some(acc) = opt_uuid(&op.data, "account_id")? {
                let cur = match op.data.get("currency").and_then(Value::as_str) {
                    Some(c) => c.to_string(),
                    None => asset_currency(conn, &op.book_id, &id)?,
                };
                check_account_ref(conn, &op.book_id, &acc, &cur)?;
            }
        }
        "asset_trash" => {
            let id = req_uuid(&op.data, "asset_id")?;
            let Some(row) = asset_row(conn, &op.book_id, &id)? else {
                return Err(ModuleOpError::new("asset_not_found: majetok neexistuje"));
            };
            ensure_version(op, row.version)?;
            // D-09: mäkké zmazanie. Vyhodiť majetok, ktorý už v koši je, nie
            // je chyba — stav je idempotentný, líšia sa `version` a `trashed_at`.
        }
        "asset_restore" => {
            // **WI 496 (obnova z koša).** Poradie viet je zámerné a kopíruje
            // `asset_update`: existencia → kôš → verzia → meno.
            let id = req_uuid(&op.data, "asset_id")?;
            let Some(row) = asset_row(conn, &op.book_id, &id)? else {
                return Err(ModuleOpError::new("asset_not_found: majetok neexistuje"));
            };
            // Kód je **`asset_not_trashed`**, nie `asset_trashed`: ten už
            // znamená „položka v koši sa nedá meniť“ (vetva `asset_update`
            // vyššie) a jeden kód by niesol dve pravdy (D-127). Na HTTP je z
            // neho 409 — konflikt so **stavom knihy**, nie zlý dopyt.
            if row.trashed_at.is_none() {
                return Err(ModuleOpError::new(
                    "asset_not_trashed: majetok nie je v koši, obnova nedava zmysel",
                ));
            }
            ensure_version(op, row.version)?;
            // Kým bol majetok v koši, parciálny unikát `fin_asset_name_live`
            // (`WHERE trashed_at IS NULL`) dovolil inému živému majetku prevziať
            // jeho meno. Obnova by sa vrátila do živého indexu a SQLite by
            // kolíziu hlásil ako `UNIQUE constraint failed`, strojovo
            // nerozlíšiteľne — brána ju povie **pred** zápisom, tou istou vetou
            // a tým istým kódom ako `asset_update`.
            if let Some(other) = asset_id_by_name(conn, &op.book_id, &row.name)? {
                if other != id {
                    return Err(ModuleOpError::new(format!(
                        "asset_name_exists: meno '{}' uz ma iny majetok",
                        row.name
                    )));
                }
            }
        }
        _ => {}
    }
    Ok(())
}

// --- aplikácia (čistá deterministická funkcia, D-35) --------------------

pub fn apply(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    match op.op_type.as_str() {
        "asset_create" => apply_create(conn, op),
        "asset_update" => apply_update(conn, op),
        "asset_trash" => apply_trash(conn, op),
        "asset_restore" => apply_restore(conn, op),
        other => Err(sql_err(format!("fin.op: neznamy typ majetku '{other}'"))),
    }
}

fn data_str(op: &FinOp, key: &str) -> Result<String, StoreError> {
    op.data
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| sql_err(format!("fin.op: chýba {key}")))
}

/// Východiskové hodnoty politiky sa prenechávajú doméne (`none`/`compound`/
/// `0`) — `apply` si nevymýšľa, len prepíše to, čo operácia poslala.
fn apply_create(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let opened = data_str(op, "opened_on")?;
    let scale = resolve_currency_scale(
        &data_str(op, "currency")?,
        op.data.get("currency_scale").and_then(Value::as_i64).map(|n| n as u8),
    )
    .map_err(sql_err)?;
    conn.execute(
        "INSERT INTO fin_asset (book_id, asset_id, name, asset_type, status, currency, \
             currency_scale, value_minor, opened_on, anchor_on, account_id, policy_mode, \
             policy_method, annual_rate, note, created_at, created_by, version) \
         VALUES (?1,?2,?3,?4,'open',?5,?6,?7,?8,?8,?9,?10,?11,?12,?13,?14,?15,1)",
        params![
            op.book_id,
            data_str(op, "asset_id")?,
            // meno sa ukladá **orezané** — brána počítala kolíziu s tou istou
            // hodnotou; neorezané by znamenalo, že index stráže niečo iné,
            // než brána sľúbila („Byt “ a „Byt“ by boli dva majetky)
            op.data.get("name").and_then(Value::as_str).map(str::trim).unwrap_or_default(),
            data_str(op, "asset_type")?,
            data_str(op, "currency")?,
            scale,
            op.data.get("value_minor").and_then(Value::as_i64).unwrap_or(0),
            opened,
            op.data.get("account_id").and_then(Value::as_str),
            op.data.get("policy_mode").and_then(Value::as_str).unwrap_or(RevaluationMode::None.as_str()),
            op.data.get("policy_method").and_then(Value::as_str).unwrap_or(RevaluationMethod::PercentCompound.as_str()),
            op.data.get("annual_rate").and_then(Value::as_str).unwrap_or("0"),
            op.data.get("note").and_then(Value::as_str).unwrap_or(""),
            op.ts,
            op.by,
        ],
    )?;
    Ok(())
}

fn apply_update(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    // Jeden UPDATE pre všetky polia: viac UPDATE by zdvihlo `version`
    // viackrát a klient by videl skok, ktorý si nevie vysvetliť. `closed_at`
    // a `account_id` sa COALESCE-om **nedajú vymazať** (NULL je aj „kľúč
    // chýba“), preto idú cez príznak: 1 = operácia pole niesla.
    let (name, note, status) = (
        op.data.get("name").and_then(Value::as_str).map(|s| s.trim().to_string()),
        op.data.get("note").and_then(Value::as_str),
        op.data.get("status").and_then(Value::as_str),
    );
    conn.execute(
        "UPDATE fin_asset \
            SET name = COALESCE(?1, name), \
                note = COALESCE(?2, note), \
                status = COALESCE(?3, status), \
                closed_at = CASE WHEN ?4 = 1 THEN ?5 ELSE closed_at END, \
                account_id = CASE WHEN ?6 = 1 THEN ?7 ELSE account_id END, \
                value_minor = COALESCE(?8, value_minor), \
                anchor_on = COALESCE(?9, anchor_on), \
                currency = COALESCE(?10, currency), \
                currency_scale = COALESCE(?11, currency_scale), \
                policy_mode = COALESCE(?12, policy_mode), \
                policy_method = COALESCE(?13, policy_method), \
                annual_rate = COALESCE(?14, annual_rate), \
                version = version + 1 \
         WHERE book_id = ?15 AND asset_id = ?16",
        params![
            name,
            note,
            status,
            i64::from(op.data.get("closed_at").is_some()),
            op.data.get("closed_at").and_then(Value::as_str),
            i64::from(op.data.get("account_id").is_some()),
            op.data.get("account_id").and_then(Value::as_str),
            op.data.get("value_minor").and_then(Value::as_i64),
            op.data.get("anchor_on").and_then(Value::as_str),
            op.data.get("currency").and_then(Value::as_str),
            op.data.get("currency_scale").and_then(Value::as_i64),
            op.data.get("policy_mode").and_then(Value::as_str),
            op.data.get("policy_method").and_then(Value::as_str),
            op.data.get("annual_rate").and_then(Value::as_str),
            op.book_id,
            data_str(op, "asset_id")?,
        ],
    )?;
    Ok(())
}

fn apply_trash(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    // D-09/D-125: žiadny DELETE. Riadok zostáva, `trashed_at` je dátum z
    // operácie. `closed_at` sa nedotýka — uzavretý majetok nie je zmazaný a
    // zmazaný nie je uzavretý (#4581).
    let zmenenych = conn.execute(
        "UPDATE fin_asset SET trashed_at = ?1, version = version + 1 \
         WHERE book_id = ?2 AND asset_id = ?3",
        params![data_str(op, "trashed_at")?, op.book_id, data_str(op, "asset_id")?],
    )?;
    if zmenenych == 0 {
        return Err(sql_err("fin.op asset_trash: majetok neexistuje"));
    }
    Ok(())
}

/// **WI 496 (obnova z koša):** `trashed_at` sa **vymaže** — NULL je výsledok
/// operácie, nie jej vstup (na rozdiel od `asset_trash`, kde dátum nesie
/// operácia, D-35). `closed_at` sa **nedotýka**: kôš a uzávera sú dve rôzne
/// skutočnosti (#4581) a obnova z koša nesmie otvoriť uzavretý majetok.
/// Meria `crates/node/tests/wi496_asset_restore.rs`.
fn apply_restore(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let zmenenych = conn.execute(
        "UPDATE fin_asset SET trashed_at = NULL, version = version + 1 \
         WHERE book_id = ?1 AND asset_id = ?2",
        params![op.book_id, data_str(op, "asset_id")?],
    )?;
    if zmenenych == 0 {
        return Err(sql_err("fin.op asset_restore: majetok neexistuje"));
    }
    Ok(())
}

// --- súčet --------------------------------------------------------------

/// Majetok patrí do súčtu knihy: `fin_asset` **píše `apply_op`**, je to obsah
/// odvoditeľný z logu. Súčet, ktorý o ňom mlčí, je rovnaký pre knihu s imanim
/// aj bez neho — defekt, ktorý meria `wi124_rebuild_z_logu_zahrna_prijemcov`.
/// `trashed_at` je vo feede **zámerne** (ako `active` u príjemcov či
/// `trashed_on` u kategórií): mäkké zmazanie mení obsah knihy. Bump
/// `FIN_PROJECTION_VERSION` 15 → 16, lebo feed hashuje aj label prázdnej
/// tabuľky → mení sa súčet každej knihy (D-35: rebuild = recompute).
pub fn checksum_feed(
    feed: &mut dyn FnMut(&str, &str, usize) -> Result<(), StoreError>,
) -> Result<(), StoreError> {
    feed(
        "fin_asset",
        "SELECT asset_id, name, asset_type, status, currency, currency_scale, value_minor, \
                opened_on, anchor_on, closed_at, account_id, policy_mode, policy_method, \
                annual_rate, note, created_at, created_by, version, trashed_at \
         FROM fin_asset WHERE book_id = ?1 ORDER BY asset_id",
        19,
    )
}
