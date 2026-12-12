//! REST vrstva vlastných polí (F18f, MYHSN-81).
//!
//! Rovnako ako `rest_tags` a `rest_accounts`: **žiadne pravidlá tu nie sú**.
//! Každá mutácia ide cez `submit` → `fields::validate_shape` → `fields::gate`
//! → `fields::apply` v tej istej SQLite transakcii. REST teda nepozná iné
//! pravidlá ako WS (D-37) — dve sady pravidiel by sa rozšli a test by to
//! nemusel chytiť.
//!
//! Čo sa vracajú: **žiadne peňažné polia** — vlastné pole typu `decimal`
//! nie je mena (rozhodnutie na WI 57), preto tu nie sú `*_minor` kľúče.
//! Kľúče, ktoré peniaze majú, sú v `contracts/finance/*.json`; kontrakt
//! vlastných polí je `contracts/finance/field.json` a `fields_list.json`.

use super::fields::{ENTITY_KINDS, FIELD_KINDS};
use super::rest_accounts::{reject, require_action, submit, truthy};
use super::{caller, db_err, lock, uuid_v4, ApiError, ModuleRouterState, Store};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use axum::Json;
use rusqlite::params;
use serde::Deserialize;
use serde_json::{json, Map, Value};

#[derive(Deserialize)]
pub struct NewField {
    pub entity: String,
    pub name: String,
    pub kind: String,
    #[serde(default)]
    pub precision: Option<u8>,
    #[serde(default)]
    pub options: Option<Value>,
    #[serde(default)]
    pub tooltip: Option<String>,
    #[serde(default)]
    pub default_value: Option<Value>,
    #[serde(default)]
    pub show_column: Option<bool>,
}

#[derive(Deserialize)]
pub struct FieldUpdate {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub tooltip: Option<String>,
    #[serde(default)]
    pub show_column: Option<bool>,
    #[serde(default)]
    pub active: Option<bool>,
    #[serde(default)]
    pub options: Option<Value>,
    /// **Typ a presnosť sa meniť nedajú — ale musia sa dostať až do
    /// `fields::validate_shape`,** ktorý odpovie `field_kind_immutable`.
    /// Nechať tieto kľúče zmiznúť v štruktúre znamenalo, že klient, ktorý
    /// poslal `{"kind":"integer"}`, dostal „treba aspoň jedno z …" —
    /// chybu, ktorá klame o tom, čo skutočne pokazil.
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub precision: Option<u8>,
    #[serde(default)]
    pub expected_version: Option<i64>,
}

#[derive(Deserialize)]
pub struct FieldValue {
    pub entity_id: String,
    /// JSON hodnota podľa typu poľa: reťazec / boolean / pole reťazcov.
    /// Číslo **nie je** platný tvar — `decimal` a `integer` idú ako reťazec,
    /// aby sa tvar nedal pomýliť s peňažným kontraktom (D-68/D-75).
    pub value: Value,
}

/// Parametre výpisu definícií. **Vlastný struct, nie zdieľaný
/// [`super::rest_accounts::ListQuery`]:** ten neobsahuje `entity` ani
/// `after_position` a pridať ich do neho by znamenalo, že routy účtov a
/// transakcií by ich ticho prijali a ignorovali. Presne pred tým varuje
/// D-71 — parameter, ktorý nič nerobí, je horší ako parameter, ktorý chýba.
#[derive(Deserialize)]
pub struct FieldQuery {
    /// Filter entity; prázdny = všetky entity.
    #[serde(default)]
    pub entity: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
    /// Keyset po `(position, field_id)` — poradie registra.
    #[serde(default)]
    pub after_position: Option<i64>,
    #[serde(default)]
    pub after_id: Option<String>,
    #[serde(default)]
    pub include_inactive: Option<String>,
}

#[derive(Deserialize)]
pub struct ValueQuery {
    #[serde(default)]
    pub limit: Option<i64>,
    #[serde(default)]
    pub after_field_id: Option<String>,
    /// Povinný: hodnoty sa vždy čítajú pre konkrétnu entitu. Bez neho by
    /// výpis bol celá tabuľka hodnôt knihy, čo nikto nepotrebuje a plánuje
    /// sa to zle (D-60).
    #[serde(default)]
    pub entity_id: Option<String>,
}

/// `GET /m/finance/books/{b}/fields?entity=&include_inactive=`
///
/// Poradie je definíciou registra: `position`, potom `name` (kvôli stabilite
/// pri rovnakej pozícii). Keyset je po `(position, field_id)` — rovnaké péro
/// ako všade inde, žiadny OFFSET.
pub async fn list_fields(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Query(q): Query<FieldQuery>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    super::require_member(&store, &book_id, &who.account)?;
    let entity = q.entity.unwrap_or_default();
    if !entity.is_empty() && !ENTITY_KINDS.contains(&entity.as_str()) {
        return Err(ApiError::coded(
            axum::http::StatusCode::BAD_REQUEST,
            format!(
                "entity: neznáma entita '{entity}' (dovoľené: {})",
                ENTITY_KINDS.join(", ")
            ),
            "unknown_entity_kind",
        ));
    }
    let limit = q.limit.unwrap_or(200).clamp(1, 1000);
    let after_position = q.after_position.unwrap_or(-1);
    let after_id = q.after_id.unwrap_or_default();
    let active_only = !truthy(&q.include_inactive);
    let mut stmt = store
        .read_conn()
        .prepare(
            "SELECT field_id, entity, name, kind, precision, options, tooltip, \
                    default_value, show_column, active, position, version \
             FROM fin_field_def \
             WHERE book_id = ?1 \
               AND (?2 = '' OR entity = ?2) \
               AND (?6 = 0 OR active = 1) \
               AND (?3 < 0 OR (position, field_id) > (?3, ?4)) \
             ORDER BY position, field_id LIMIT ?5",
        )
        .map_err(db_err)?;
    let rows = stmt
        .query_map(
            params![
                book_id,
                entity,
                after_position,
                after_id,
                limit,
                active_only as i64
            ],
            |r| {
                Ok(json!({
                    "field_id": r.get::<_, String>(0)?,
                    "entity": r.get::<_, String>(1)?,
                    "name": r.get::<_, String>(2)?,
                    "kind": r.get::<_, String>(3)?,
                    "precision": r.get::<_, Option<i64>>(4)?,
                    "options": parse_options(r.get::<_, Option<String>>(5)?),
                    "tooltip": r.get::<_, Option<String>>(6)?,
                    "default_value": r.get::<_, Option<String>>(7)?,
                    "show_column": r.get::<_, i64>(8)? != 0,
                    "active": r.get::<_, i64>(9)? != 0,
                    "position": r.get::<_, i64>(10)?,
                    "version": r.get::<_, i64>(11)?,
                }))
            },
        )
        .map_err(db_err)?;
    let mut items: Vec<Value> = rows.collect::<Result<_, _>>().map_err(db_err)?;
    // Počet hodnôt patrí do výpisu: UI potrebuje vedieť, či sa pole dá
    // zmazať (brána odpovie `field_in_use`) a či zmena volieb niečo rozbije.
    for it in &mut items {
        let n: i64 = store
            .read_conn()
            .query_row(
                "SELECT COUNT(*) FROM fin_field_value WHERE book_id = ?1 AND field_id = ?2",
                params![book_id, it["field_id"].as_str().unwrap_or_default()],
                |r| r.get::<_, i64>(0),
            )
            .map_err(db_err)?;
        if let Some(o) = it.as_object_mut() {
            o.insert("values_in_use".into(), json!(n));
        }
    }
    Ok(Json(json!({"items": items, "count": items.len()})))
}

fn parse_options(raw: Option<String>) -> Option<Vec<String>> {
    raw.and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
}

/// `POST /m/finance/books/{b}/fields`
pub async fn create_field(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Json(req): Json<NewField>,
) -> Result<impl IntoResponse, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "field_create")?;
    drop(store);
    let id = uuid_v4();
    let mut data = Map::new();
    data.insert("field_id".into(), json!(id));
    data.insert("entity".into(), json!(req.entity));
    data.insert("name".into(), json!(req.name));
    data.insert("kind".into(), json!(req.kind));
    if let Some(p) = req.precision {
        data.insert("precision".into(), json!(p));
    }
    if let Some(o) = req.options {
        data.insert("options".into(), o);
    }
    if let Some(t) = req.tooltip {
        data.insert("tooltip".into(), json!(t));
    }
    if let Some(d) = req.default_value {
        data.insert("default_value".into(), d);
    }
    if let Some(s) = req.show_column {
        data.insert("show_column".into(), json!(s));
    }
    let ack = submit(&st, &book_id, &who, "field_create", Value::Object(data), None)?;
    Ok((
        axum::http::StatusCode::CREATED,
        Json(json!({"field_id": id, "op_id": ack["op_id"]})),
    ))
}

/// `PUT /m/finance/books/{b}/fields/{f}` — premenovanie, tooltip, stĺpec,
/// vypnutie, rozšírenie volieb. **Typ a presnosť sa meniť nedajú**
/// (`field_kind_immutable`, brána).
pub async fn update_field(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, field_id)): Path<(String, String)>,
    Json(req): Json<FieldUpdate>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "field_update")?;
    drop(store);
    let mut data = Map::new();
    data.insert("field_id".into(), json!(field_id));
    if let Some(v) = req.name {
        data.insert("name".into(), json!(v));
    }
    if let Some(v) = req.tooltip {
        data.insert("tooltip".into(), json!(v));
    }
    if let Some(v) = req.show_column {
        data.insert("show_column".into(), json!(v));
    }
    if let Some(v) = req.active {
        data.insert("active".into(), json!(v));
    }
    if let Some(v) = req.options {
        data.insert("options".into(), v);
    }
    if let Some(v) = req.kind {
        data.insert("kind".into(), json!(v));
    }
    if let Some(v) = req.precision {
        data.insert("precision".into(), json!(v));
    }
    Ok(Json(submit(
        &st,
        &book_id,
        &who,
        "field_update",
        Value::Object(data),
        req.expected_version,
    )?))
}

/// `DELETE /m/finance/books/{b}/fields/{f}` — len pole bez hodnôt (brána
/// `field_in_use`). Vypnutie je `active: false`, nie zmazanie.
pub async fn delete_field(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, field_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "field_delete")?;
    drop(store);
    let mut data = Map::new();
    data.insert("field_id".into(), json!(field_id));
    Ok(Json(submit(
        &st,
        &book_id,
        &who,
        "field_delete",
        Value::Object(data),
        None,
    )?))
}

/// `GET /m/finance/books/{b}/field-values?entity_id=&limit=`
///
/// Vracia hodnoty **jednej entity** aj s názvom a typom pola, aby UI
/// nepotreboval druhý dotaz. Keyset po `field_id`.
pub async fn list_field_values(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Query(q): Query<ValueQuery>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    super::require_member(&store, &book_id, &who.account)?;
    let Some(entity_id) = q.entity_id.filter(|s| !s.is_empty()) else {
        return Err(ApiError::coded(
            axum::http::StatusCode::BAD_REQUEST,
            "field-values: parameter entity_id je povinný",
            "entity_id_required",
        ));
    };
    let limit = q.limit.unwrap_or(200).clamp(1, 1000);
    let after_id = q.after_field_id.unwrap_or_default();
    let mut stmt = store
        .read_conn()
        .prepare(
            "SELECT v.field_id, d.name, d.kind, d.entity, v.value, v.version \
             FROM fin_field_value v JOIN fin_field_def d \
               ON d.book_id = v.book_id AND d.field_id = v.field_id \
             WHERE v.book_id = ?1 AND v.entity_id = ?2 \
               AND d.active = 1 \
               AND (?3 = '' OR v.field_id > ?3) \
             ORDER BY v.field_id LIMIT ?4",
        )
        .map_err(db_err)?;
    let rows = stmt
        .query_map(params![book_id, entity_id, after_id, limit], |r| {
            Ok(json!({
                "field_id": r.get::<_, String>(0)?,
                "name": r.get::<_, String>(1)?,
                "kind": r.get::<_, String>(2)?,
                "entity": r.get::<_, String>(3)?,
                "value": decode_value(&r.get::<_, String>(4)?, &r.get::<_, String>(2)?),
                "version": r.get::<_, i64>(5)?,
            }))
        })
        .map_err(db_err)?;
    let items: Vec<Value> = rows.collect::<Result<_, _>>().map_err(db_err)?;
    Ok(Json(
        json!({"entity_id": entity_id, "items": items, "count": items.len()}),
    ))
}

/// Text v stĺpci `value` sa líše podľa typu: `bool` je uložené ako "1"/"0" a
/// `multichoice` ako JSON pole. Navonok vrátime typ, ktorý klient poslal.
fn decode_value(stored: &str, kind: &str) -> Value {
    match kind {
        "bool" => json!(stored == "1"),
        "multichoice" => serde_json::from_str::<Vec<String>>(stored)
            .map(|v| json!(v))
            .unwrap_or_else(|_| json!(stored)),
        _ => json!(stored),
    }
}

/// `PUT /m/finance/books/{b}/fields/{f}/values` — nastavenie hodnoty
pub async fn set_field_value(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, field_id)): Path<(String, String)>,
    Json(req): Json<FieldValue>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "field_value_set")?;
    drop(store);
    let mut data = Map::new();
    data.insert("field_id".into(), json!(field_id));
    data.insert("entity_id".into(), json!(req.entity_id));
    data.insert("value".into(), req.value.clone());
    let ack = submit(&st, &book_id, &who, "field_value_set", Value::Object(data), None)?;
    Ok(Json(json!({
        "field_id": field_id,
        "entity_id": req.entity_id,
        "op_id": ack["op_id"],
    })))
}

/// `DELETE /m/finance/books/{b}/fields/{f}/values?entity_id=` — zmazanie
/// hodnoty (nie vynulovanie). Po zmazaní pole nemá žiadny riadok, teda sa
/// nezobrazuje ani v registri, ani v reportoch.
pub async fn clear_field_value(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, field_id)): Path<(String, String)>,
    Query(q): Query<ValueQuery>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "field_value_clear")?;
    let Some(entity_id) = q.entity_id.filter(|s| !s.is_empty()) else {
        return Err(ApiError::coded(
            axum::http::StatusCode::BAD_REQUEST,
            "field-values: parameter entity_id je povinný",
            "entity_id_required",
        ));
    };
    drop(store);
    let mut data = Map::new();
    data.insert("field_id".into(), json!(field_id));
    data.insert("entity_id".into(), json!(entity_id));
    Ok(Json(submit(
        &st,
        &book_id,
        &who,
        "field_value_clear",
        Value::Object(data),
        None,
    )?))
}

/// Hodnoty jednej entity pre detail účtu/transakcie — aby UI nerobil N
/// dotazov. Volá sa z čítacích ciest, preto je samostatne a bez `ApiError`
/// na chybovom kóde domény.
pub fn values_of(store: &Store, book_id: &str, entity_id: &str) -> Result<Vec<Value>, ApiError> {
    let mut stmt = store
        .read_conn()
        .prepare(
            "SELECT d.field_id, d.name, d.kind, v.value FROM fin_field_value v \
             JOIN fin_field_def d ON d.book_id = v.book_id AND d.field_id = v.field_id \
             WHERE v.book_id = ?1 AND v.entity_id = ?2 AND d.active = 1 ORDER BY d.field_id",
        )
        .map_err(db_err)?;
    let rows = stmt
        .query_map(params![book_id, entity_id], |r| {
            Ok(json!({
                "field_id": r.get::<_, String>(0)?,
                "name": r.get::<_, String>(1)?,
                "kind": r.get::<_, String>(2)?,
                "value": decode_value(&r.get::<_, String>(3)?, &r.get::<_, String>(2)?),
            }))
        })
        .map_err(db_err)?;
    rows.collect::<Result<_, _>>().map_err(|e| reject(&e.into()))
}

/// Testovia kontraktu: zoznam typov, ktorý vidí klient, je ten istý ako
/// doménový — inak by UI ponúkal typ, ktorý brána zamietne.
pub fn kinds_for_client() -> Vec<&'static str> {
    FIELD_KINDS.to_vec()
}
