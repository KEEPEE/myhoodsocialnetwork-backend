//! REST vrstva štítkov (F18e rez 3, MYHSN-80).
//!
//! Žiadna perzistencia tu nie je — každá mutácia ide cez `submit`, teda
//! append + brána + aplikácia v **tej istej SQLite transakcii**. Kľúčové je,
//! že REST nepozna iné pravidlá ako WS: `tags::validate_shape` a `tags::gate`
//! sú tie isté funkcie, ktoré volá WS cesta. Dve sady pravidiel by sa rozšli
//! a test by to nemusel chytiť.

use super::rest_accounts::{reject, require_action, submit, truthy, ListQuery};
use super::{
    caller, db_err, lock, uuid_v4, ApiError, ModuleRouterState, Store,
};
use axum::extract::{Path, Query, RawQuery, State};
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use axum::Json;
use rusqlite::params;
use serde::Deserialize;
use serde_json::{json, Map, Value};

#[derive(Deserialize)]
pub struct NewTag {
    pub name: String,
}

#[derive(Deserialize)]
pub struct TagUpdate {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub active: Option<bool>,
    #[serde(default)]
    pub expected_version: Option<i64>,
}

#[derive(Deserialize)]
pub struct MergeTag {
    /// `into` je ID cieľového štítku. Meno sa nepoužíva, lebo dve knihy môžu
    /// mať rovnaké meno a klient by nedokázal rozlíšiť, kam sa zlúči čo.
    pub into: String,
}

#[derive(Deserialize)]
pub struct AttachTag {
    pub tag_id: String,
}

/// `GET /m/finance/books/{b}/tags`
///
/// Radiť po menách (nie po ID) je jediné poradie, ktoré má pre človeka
/// význam; stránkovanie je keyset po `(name, tag_id)`, teda to isté
/// péro ako pri transakciách — žiadne OFFSET.
pub async fn list_tags(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Query(q): Query<ListQuery>,
    raw: RawQuery,
) -> Result<Json<Value>, ApiError> {
    // D-64: štítky stránkujú po mene a nemajú kôš — obe pomýlené mená sú
    // tu zrušené bez aliasu. `after_date` by bol cursor podľa dátumu,
    // ktorý pre štítky nedáva zmysel, a `include_trashed` hovorí o koši,
    // ktorý štítok nemá.
    super::reject_retired_params(
        raw.0.as_deref(),
        &[("after_date", "after_name"), ("include_trashed", "include_inactive")],
    )?;
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    super::require_member(&store, &book_id, &who.account)?;
    let limit = q.limit.unwrap_or(200).clamp(1, 1000) as i64;
    let after_name = q.after_name.unwrap_or_default();
    let after_id = q.after_id.unwrap_or_default();
    let active_only = !truthy(&q.include_inactive);
    let mut stmt = store
        .read_conn()
        .prepare(
            "SELECT tag_id, name, active, created_at, created_by, version \
             FROM fin_tag \
             WHERE book_id = ?1 \
               AND (?5 = 0 OR active = 1) \
               AND (?2 = '' OR (name, tag_id) > (?2, ?3)) \
             ORDER BY name, tag_id LIMIT ?4",
        )
        .map_err(db_err)?;
    let rows = stmt
        .query_map(
            params![
                book_id,
                after_name,
                after_id,
                limit,
                active_only as i64
            ],
            |r| {
                Ok(json!({
                    "tag_id": r.get::<_, String>(0)?,
                    "name": r.get::<_, String>(1)?,
                    "active": r.get::<_, i64>(2)? != 0,
                    "created_at": r.get::<_, i64>(3)?,
                    "created_by": r.get::<_, String>(4)?,
                    "version": r.get::<_, i64>(5)?,
                }))
            },
        )
        .map_err(db_err)?;
    let mut items: Vec<Value> = rows.collect::<Result<_, _>>().map_err(db_err)?;
    // počet použití patrí do výpisu: UI potrebuje vedieť, či sa štítok dá
    // zmazať (karta: mazať len nepoužité). Neriešiť to tu znamená, že
    // klient dostane 409 až po kliknutí.
    for it in &mut items {
        let n: i64 = store
            .read_conn()
            .query_row(
                "SELECT COUNT(*) FROM fin_tx_tag WHERE book_id = ?1 AND tag_id = ?2",
                params![book_id, it["tag_id"].as_str().unwrap_or_default()],
                |r| r.get::<_, i64>(0),
            )
            .map_err(db_err)?;
        if let Some(o) = it.as_object_mut() {
            o.insert("uses".into(), json!(n));
        }
    }
    Ok(Json(json!({"items": items, "count": items.len()})))
}

/// `POST /m/finance/books/{b}/tags`
pub async fn create_tag(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Json(req): Json<NewTag>,
) -> Result<impl IntoResponse, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "tag_create")?;
    drop(store);
    // ID generuje uzol a dá ho do operácie, nie až do projekcie: D-35
    // vyžaduje, aby ID niesla operácia (inak replay vytvorí iné ID).
    let id = uuid_v4();
    let mut data = Map::new();
    data.insert("tag_id".into(), json!(id));
    data.insert("name".into(), json!(req.name));
    let ack = submit(&st, &book_id, &who, "tag_create", Value::Object(data), None)?;
    Ok((
        axum::http::StatusCode::CREATED,
        Json(json!({"tag_id": id, "op_id": ack["op_id"]})),
    ))
}

/// `PUT /m/finance/books/{b}/tags/{t}` — premenovanie aj prepínanie aktívneho
pub async fn update_tag(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, tag_id)): Path<(String, String)>,
    Json(req): Json<TagUpdate>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "tag_update")?;
    drop(store);
    let mut data = Map::new();
    data.insert("tag_id".into(), json!(tag_id));
    if let Some(v) = req.name {
        data.insert("name".into(), json!(v));
    }
    if let Some(v) = req.active {
        data.insert("active".into(), json!(v));
    }
    Ok(Json(
        submit(
            &st,
            &book_id,
            &who,
            "tag_update",
            Value::Object(data),
            req.expected_version,
        )
        ?,
    ))
}

/// `DELETE /m/finance/books/{b}/tags/{t}` — len nepoužitý (brána)
pub async fn delete_tag(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, tag_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "tag_delete")?;
    drop(store);
    let mut data = Map::new();
    data.insert("tag_id".into(), json!(tag_id));
    Ok(Json(submit(&st, &book_id, &who, "tag_delete", Value::Object(data), None)?))
}

/// `POST /m/finance/books/{b}/tags/{t}/merge` — zlúčenie do iného štítku
pub async fn merge_tag(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, tag_id)): Path<(String, String)>,
    Json(req): Json<MergeTag>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "tag_merge")?;
    drop(store);
    let mut data = Map::new();
    data.insert("from_tag_id".into(), json!(tag_id));
    data.insert("into_tag_id".into(), json!(req.into));
    Ok(Json(submit(&st, &book_id, &who, "tag_merge", Value::Object(data), None)?))
}

/// `POST /m/finance/books/{b}/transactions/{t}/tags`
pub async fn attach_tag(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, tx_id)): Path<(String, String)>,
    Json(req): Json<AttachTag>,
) -> Result<impl IntoResponse, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "tag_attach")?;
    drop(store);
    let mut data = Map::new();
    data.insert("tx_id".into(), json!(tx_id));
    data.insert("tag_id".into(), json!(req.tag_id));
    let ack = submit(&st, &book_id, &who, "tag_attach", Value::Object(data), None)?;
    // 201 nie 200: vzniká nová väzba, nie úprava tej istej položky
    Ok((
        axum::http::StatusCode::CREATED,
        Json(json!({"tx_id": tx_id, "tag_id": req.tag_id, "op_id": ack["op_id"]})),
    ))
}

/// `DELETE /m/finance/books/{b}/transactions/{t}/tags/{tag}`
pub async fn detach_tag(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, tx_id, tag_id)): Path<(String, String, String)>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "tag_detach")?;
    drop(store);
    let mut data = Map::new();
    data.insert("tx_id".into(), json!(tx_id));
    data.insert("tag_id".into(), json!(tag_id));
    Ok(Json(submit(&st, &book_id, &who, "tag_detach", Value::Object(data), None)?))
}

/// Štítky transakcie v detailu transakcie — bez tohto poľa by UI musel
/// robiť N dotazov. Volá ho `get_txn` v module `rest_accounts` (WI 115),
/// preto je funkcia samostatne.
pub fn tags_of(store: &Store, book_id: &str, tx_id: &str) -> Result<Vec<String>, ApiError> {
    let mut stmt = store
        .read_conn()
        .prepare(
            "SELECT t.name FROM fin_tx_tag x JOIN fin_tag t \
             ON t.book_id = x.book_id AND t.tag_id = x.tag_id \
             WHERE x.book_id = ?1 AND x.tx_id = ?2 ORDER BY t.name",
        )
        .map_err(db_err)?;
    let rows = stmt
        .query_map(params![book_id, tx_id], |r| r.get::<_, String>(0))
        .map_err(db_err)?;
    rows.collect::<Result<_, _>>().map_err(|e| reject(&e.into()))
}
