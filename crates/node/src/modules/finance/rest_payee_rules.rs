//! REST vrstva pravidiel rozpoznania príjemcu/kategórie
//! (WI 569 rez 1, MYHSN-102 / F18i).
//!
//! Žiadna perzistencia tu nie je — každá mutácia ide cez `submit`, teda
//! append + brána + aplikácia v **tej istej SQLite transakcii**. Kľúčové je,
//! že REST nepozná iné pravidlá ako WS: `payee_rules::validate_shape` a
//! `payee_rules::gate` sú tie isté funkcie, ktoré volá WS cesta (D-37).
//! Dve sady pravidiel by sa rozšli a test by to nemusel chytiť.
//!
//! Rozdiel oproti `rest_payees`: rez 1 je úložisko + CRUD API; aplikácia
//! pravidiel pri importe (rez 2) a učenie z opráv (rez 3) prídu neskôr —
//! REST tu teda len ukladá a číta, nič neaplikuje na transakcie.

use super::rest_accounts::{require_action, submit, CodedJson};
use super::{caller, db_err, lock, uuid_v4, ApiError, ModuleRouterState};
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use axum::Json;
use rusqlite::params;
use serde::Deserialize;
use serde_json::{json, Map, Value};

/// Telo `POST /m/finance/books/{b}/rules`. `deny_unknown_fields` zostáva —
/// preklep v kľúči musí zostať chybný, nie ticho prehliadnutý (rovnaká
/// disciplína ako `NewPayee`).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewRule {
    pub pattern: String,
    #[serde(default)]
    pub payee_id: Option<String>,
    #[serde(default)]
    pub category_id: Option<String>,
    #[serde(default)]
    pub priority: Option<i64>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

/// Telo `PUT /m/finance/books/{b}/rules/{r}` — absencia fieldu = no-op
/// (rez 1: `null` pri `payee_id`/`category_id` tiež no-op, vymazanie
/// cíleného prídame s rezom 2/4 — ponaučenie WI 372: absencia nie je
/// vymazanie, vymazanie musí byť vyslovené iným kľúčom).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleUpdate {
    #[serde(default)]
    pub pattern: Option<String>,
    #[serde(default)]
    pub payee_id: Option<String>,
    #[serde(default)]
    pub category_id: Option<String>,
    #[serde(default)]
    pub priority: Option<i64>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub expected_version: Option<i64>,
}

/// `GET /m/finance/books/{b}/rules`
///
/// Pravidlá sú slovníková entita (poviol desiatky na knihu), preto výpis
/// kompletný bez stránkovania — radené `(enabled DESC, priority DESC,
/// pattern)` (aktívne a s najvyššou prioritou prvé). Keyset stránkovanie
/// prídame s FE obrazovkou (rez 4), ak by niekedy bolo treba. Čítanie
/// smie ktokoľvek z členov knihy (rovnaké dvere ako `list_payees`);
/// zápis stráži `require_action` + `payee_rules::gate`.
pub async fn list_rules(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    super::require_member(&store, &book_id, &who.account)?;
    let mut stmt = store
        .read_conn()
        .prepare(
            "SELECT rule_id, pattern, payee_id, category_id, priority, enabled, \
                    source, use_count, created_at, updated_at, version \
             FROM fin_rule \
             WHERE book_id = ?1 \
             ORDER BY enabled DESC, priority DESC, pattern ASC, rule_id ASC",
        )
        .map_err(db_err)?;
    let items: Vec<Value> = stmt
        .query_map(params![book_id], |r| {
            Ok(json!({
                "rule_id": r.get::<_, String>(0)?,
                "pattern": r.get::<_, String>(1)?,
                "payee_id": r.get::<_, Option<String>>(2)?,
                "category_id": r.get::<_, Option<String>>(3)?,
                "priority": r.get::<_, i64>(4)?,
                "enabled": r.get::<_, i64>(5)? != 0,
                "source": r.get::<_, String>(6)?,
                "use_count": r.get::<_, i64>(7)?,
                "created_at": r.get::<_, i64>(8)?,
                "updated_at": r.get::<_, i64>(9)?,
                "version": r.get::<_, i64>(10)?,
            }))
        })
        .map_err(db_err)?
        .collect::<Result<_, _>>()
        .map_err(db_err)?;
    Ok(Json(json!({"items": items, "count": items.len()})))
}

/// `POST /m/finance/books/{b}/rules` — manuálne pridanie pravidla.
///
/// REST vie vytvoriť len `manual` pravidlá: `learned` vzniká ucením z
/// opráv (rez 3, idempotentne), nie clientským volaním — klientský
/// `source` by sa dal falšovať a znečistiť učenie. ID generuje uzol a dá
/// ho do operácie, nie až do projekcie (D-35: inak replay vytvorí iné ID).
///
/// Telo je na `CodedJson`, nie na `Json` (WI 149): `NewRule` má
/// `deny_unknown_fields`, na plain `Json` by falšovaný kľúč (napr.
/// `source`) dostal axumovo 422 bez strojového kódu — klient sa rozhoduje
/// podľa `code`, nie podľa textu. `CodedJson` obalí odmietnutie do
/// `{"error","code":"unknown_field"}` (rovnaká cesta ako `create_txn` /
/// `POST …/transfers`).
pub async fn create_rule(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    CodedJson(req): CodedJson<NewRule>,
) -> Result<impl IntoResponse, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "rule_create")?;
    drop(store);
    let id = uuid_v4();
    let mut data = Map::new();
    data.insert("rule_id".into(), json!(id));
    data.insert("pattern".into(), json!(req.pattern));
    if let Some(v) = req.payee_id {
        data.insert("payee_id".into(), json!(v));
    }
    if let Some(v) = req.category_id {
        data.insert("category_id".into(), json!(v));
    }
    if let Some(v) = req.priority {
        data.insert("priority".into(), json!(v));
    }
    if let Some(v) = req.enabled {
        data.insert("enabled".into(), json!(v));
    }
    data.insert("source".into(), json!("manual"));
    let ack = submit(
        &st,
        &book_id,
        &who,
        "rule_create",
        Value::Object(data),
        None,
    )?;
    Ok((
        axum::http::StatusCode::CREATED,
        Json(json!({"rule_id": id, "op_id": ack["op_id"]})),
    ))
}

/// `PUT /m/finance/books/{b}/rules/{r}` — úprava pravidiel (vzor, cieľ,
/// priorita, zapnutie). `expected_version` je voliteľné: klient, ktorý
/// drží verziu pravidla, ju môže poslať a konkurenčný zásah dostane
/// menovitú 409 namiesto tichého prepísania (rovnaký vzor ako
/// `PayeeUpdate`). Zdroj (`source`) sa nemení — identita pravidla.
/// Telo je na `CodedJson` z toho istého dôvodu ako `create_rule` (WI 149):
/// neznámy kľúč v PUT tele má strojový kód `unknown_field`, nie axumovo
/// plain-textové 422.
pub async fn update_rule(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, rule_id)): Path<(String, String)>,
    CodedJson(req): CodedJson<RuleUpdate>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "rule_update")?;
    drop(store);
    let mut data = Map::new();
    data.insert("rule_id".into(), json!(rule_id));
    if let Some(v) = req.pattern {
        data.insert("pattern".into(), json!(v));
    }
    if let Some(v) = req.payee_id {
        data.insert("payee_id".into(), json!(v));
    }
    if let Some(v) = req.category_id {
        data.insert("category_id".into(), json!(v));
    }
    if let Some(v) = req.priority {
        data.insert("priority".into(), json!(v));
    }
    if let Some(v) = req.enabled {
        data.insert("enabled".into(), json!(v));
    }
    Ok(Json(submit(
        &st,
        &book_id,
        &who,
        "rule_update",
        Value::Object(data),
        req.expected_version,
    )?))
}

/// `DELETE /m/finance/books/{b}/rules/{r}` — D-09: vypne (`enabled = 0`),
/// riadok nemaže. `require_action` je len rolová brána (`not_manager`),
/// kontrola existencie patrí do `payee_rules::gate`, aby ju replay aj WS
/// videli rovnako (rovnaká úvaha ako pri `merge_payee`).
pub async fn delete_rule(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, rule_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "rule_delete")?;
    drop(store);
    let mut data = Map::new();
    data.insert("rule_id".into(), json!(rule_id));
    Ok(Json(submit(
        &st,
        &book_id,
        &who,
        "rule_delete",
        Value::Object(data),
        None,
    )?))
}