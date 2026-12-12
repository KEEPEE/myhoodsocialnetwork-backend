//! REST vrstva prepojenia faktúr s platbami (F20.4 rez 2, **WI 276**).
//!
//! Žiadna perzistencia tu nie je — každá mutácia ide cez
//! [`rest_accounts::submit`], teda append + `gate_op` + `apply_op` v **tej
//! istej SQLite transakcii**. REST nepozná iné pravidlá ako WS:
//! `payment_pairing::validate_shape` a `payment_pairing::gate` sú **tá
//! istá funkcia**, ktorú volá WS cesta (D-37). Telá dopytov **nedefinujú
//! vlastné DTO** — telo `POST` sa posiela na operáciu 1:1 a jediná stráž
//! neznámych kľúčov je `reject_unknown_keys` v `validate_shape` (WI 170).
//!
//! Abeceda statusov (D-126): rola 403 (`not_manager` — obe operácie sú
//! manage-op, zrkadlo výdavkov), existencia referencie 404
//! (`book_not_found`, `txn_not_found`, `invoice_not_found`,
//! `payment_link_not_found`), konflikt so stavom knihy 409
//! (`payment_link_exists`, `payment_link_overallocates_transaction`,
//! `payment_link_overpays_invoice`, `tx_trashed`, `invoice_trashed`),
//! referencia existuje ale nedáva zmysel 422 (`payment_link_currency_mismatch`
//! — žiadny FX v tomto reze, #3365), tvar dopytu 400
//! (`payment_link_amount_positive`, `payment_link_currency`,
//! `payment_link_trashed_on`). **Fail-closed pre nečlena:** čítanie aj
//! zápis 404 `book_not_found` (nikdy 400/422 pre členstvo); 403
//! `not_manager` patrí členovi bez manažérskej role.
//!
//! **Peniaze na drôt (D-68):** `amount_minor` ide ako **reťazec**, nie JSON
//! číslo — rovnaké pravidlo ako pri faktúrach a výdavkoch. V operácii
//! prichádza ako **i64** (minor units); na drôte ten istý údaj bez rizika,
//! že JSON číslo cestou zrazí na double.
//!
//! **`link_id` nedefinuje klient:** je to deterministická derivácia
//! zoradeného páru `{invoice_id, tx_id}` (D-35, #3365) — `apply` ho
//! dopočíta a odpoveď `POST` prináša **projekciu**, nie echo tela. Klient,
//! kto by `link_id` poslal, dostane 422 `unknown_field` (kľúč nie je v
//! `CREATE_KEYS`).

use super::rest_accounts::{require_action, submit, truthy};
use super::{caller, db_err, lock, ApiError, ModuleRouterState};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use axum::Json;
use rusqlite::{Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};

/// Strop stránky. Rovnaká voľba ako výdavky/faktúry: keyset, nikdy `OFFSET`.
const DEFAULT_LIMIT: u32 = 100;
const MAX_LIMIT: u32 = 500;

#[derive(Debug, Deserialize)]
pub struct LinkListQuery {
    /// Filter na **faktúru**: všetky nohy jednej faktúry (čiastočné platby).
    #[serde(default)]
    pub invoice_id: Option<String>,
    /// Filter na **platbu**: všetky nohy jednej transakcie (jedna platba
    /// uhrádza viac faktúr — presne to, čo drží trojsĺpcový PK, #3365).
    #[serde(default)]
    pub tx_id: Option<String>,
    /// `1` vráti aj nohy v koši (D-09: koš je stav, nie absencia).
    /// `Option<String>`, nie `Option<bool>`: axum by pre „1“ vrátil
    /// plain-text 400 (rovnaký dôvod ako pri faktúrach).
    #[serde(default)]
    pub include_trashed: Option<String>,
    /// Keyset po **PK** `(tx_id, invoice_id)` vzostupne — deterministické
    /// poradie bez `created_at` kolízií. `String`, nie číslo: axum by pri
    /// zlej hodnote vrátil plain-text 400 bez menovitého kódu.
    #[serde(default)]
    pub after_tx_id: Option<String>,
    #[serde(default)]
    pub after_invoice_id: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
}

fn leg_row_json(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    Ok(json!({
        "link_id": r.get::<_, String>(0)?,
        "tx_id": r.get::<_, String>(1)?,
        "invoice_id": r.get::<_, String>(2)?,
        // D-68: peniaze ako reťazec (pozri hlavičku modulu). Magnitúda
        // priradenia — znamienko nesie transakcia (#3362).
        "amount_minor": r.get::<_, i64>(3)?.to_string(),
        "kind": r.get::<_, String>(4)?,
        "created_at": r.get::<_, i64>(5)?,
        "created_by": r.get::<_, String>(6)?,
        "trashed_on": r.get::<_, Option<String>>(7)?,
    }))
}

const LEG_SELECT: &str = "SELECT link_id, tx_id, invoice_id, amount_minor, kind, \
         created_at, created_by, trashed_on FROM fin_payment_link";

/// `GET /m/finance/books/{b}/payment-links`
///
/// Kľúčové stránkovanie je row-value `(tx_id, invoice_id) > (?, ?)` **ASC**
/// (poradie PK — žiadne `OFFSET`). Čítanie smie každý člen knihy; nečlen
/// 404 `book_not_found` (fail-closed).
pub async fn list_payment_links(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Query(q): Query<LinkListQuery>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    super::require_member(&store, &book_id, &who.account)?;
    let invoice_id = q.invoice_id.unwrap_or_default();
    let tx_id = q.tx_id.unwrap_or_default();
    let show_trashed = truthy(&q.include_trashed);
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT) as i64;
    let after_tx = q.after_tx_id.unwrap_or_default();
    let after_inv = q.after_invoice_id.unwrap_or_default();
    if after_tx.is_empty() != after_inv.is_empty() {
        // Cursor je **dvojica**: jedna hranica by vrátila časť množiny
        // dvakrát (duplikát medzi stranami), čo keyset nesmie nikdy urobiť.
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "cursor je dvojica (after_tx_id, after_invoice_id) — chýba druhá časť",
            "keyset_incomplete",
        ));
    }
    let has_cursor = i64::from(!after_tx.is_empty());
    // `+1` riadok navyše: `has_more` bez `COUNT(*)` nad celou množinou.
    let sql = format!(
        "{LEG_SELECT} \
       WHERE book_id = ?1 \
         AND (?2 = '' OR invoice_id = ?2) \
         AND (?3 = '' OR tx_id = ?3) \
         AND (?4 = 1 OR trashed_on IS NULL) \
         AND (?5 = 0 OR (tx_id, invoice_id) > (?6, ?7)) \
       ORDER BY tx_id, invoice_id \
       LIMIT ?8"
    );
    let mut stmt = store.read_conn().prepare(&sql).map_err(db_err)?;
    let rows = stmt
        .query_map(
            rusqlite::params![
                book_id,
                invoice_id,
                tx_id,
                i64::from(show_trashed),
                has_cursor,
                after_tx,
                after_inv,
                limit + 1
            ],
            leg_row_json,
        )
        .map_err(db_err)?;
    let items: Vec<Value> = rows.collect::<Result<_, _>>().map_err(db_err)?;
    drop(stmt);
    let has_more = (items.len() as i64) > limit;
    let items = if has_more {
        let mut v = items;
        v.truncate(limit as usize);
        v
    } else {
        items
    };
    Ok(Json(json!({
        "payment_links": items,
        "count": items.len(),
        "limit": limit,
        "has_more": has_more,
    })))
}

/// `POST /m/finance/books/{b}/payment-links`
///
/// Telo = `data` operácie **1:1** (pozri hlavičku modulu): `tx_id`,
/// `invoice_id`, `amount_minor` (kladná magnitúda), `currency`. `link_id`
/// nedefinuje klient — derivuje ho `apply` (D-35). Odpoveď prináša
/// **projekciu**: klient vidí identitu, ktorá sa skutočne uložila.
pub async fn create_payment_link(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "payment_link_create")?;
    drop(store);
    let data = match body {
        Value::Object(m) => m,
        _ => {
            return Err(ApiError::coded(
                StatusCode::UNPROCESSABLE_ENTITY,
                "telo dopytu musi byt JSON objekt",
                "rejected",
            ))
        }
    };
    // ID dvojice si handler len **prečíta** pre odpoveď — chýbajúce alebo
    // zlé ID odmietne `validate_shape` v `submit` (tá istá funkcia ako WS).
    let tx_id = data.get("tx_id").and_then(Value::as_str).unwrap_or_default();
    let invoice_id = data
        .get("invoice_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let tx_id = tx_id.to_string();
    let invoice_id = invoice_id.to_string();
    let mut ack = submit(
        &st,
        &book_id,
        &who,
        "payment_link_create",
        Value::Object(data),
        None,
    )?;
    ack["payment_link"] = json!(read_leg(&st, &book_id, &tx_id, &invoice_id)?);
    Ok((StatusCode::CREATED, Json(ack)))
}

/// `DELETE /m/finance/books/{b}/payment-links/{id}` — **unlink celého
/// linku**, nie jednej nohy: `trashed_on` sadá na všetky živé riadky
/// `link_id` naraz (D-09, žiadny hard DELETE; PK drží slot navždy, #3243/
/// #3365). Návrat z koša neexistuje.
pub async fn unlink_payment_link(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, link_id)): Path<(String, String)>,
) -> Result<impl IntoResponse, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "payment_link_unlink")?;
    drop(store);
    let mut ack = submit(
        &st,
        &book_id,
        &who,
        "payment_link_unlink",
        json!({ "link_id": link_id }),
        None,
    )?;
    // Odpoveď hovorí, čo kôš skutočne zasiahol (počet nôh linku), nie echo
    // tela — rovnaká doktrína ako pri `create`.
    let store = lock(&st.store);
    let legs = legs_of_link(store.read_conn(), &book_id, &link_id)?;
    drop(store);
    ack["link_id"] = json!(link_id);
    ack["legs"] = json!(legs);
    Ok(Json(ack))
}

/// Noha z projekcie podľa dvojice (PK). Po úspešnom `create` neexistuje
/// cesta, ktorá by ju nevrátila — 404 je len obrana proti klamu v kóde.
fn read_leg(
    st: &ModuleRouterState,
    book_id: &str,
    tx_id: &str,
    invoice_id: &str,
) -> Result<Value, ApiError> {
    let store = lock(&st.store);
    let v = store
        .read_conn()
        .query_row(
            &format!("{LEG_SELECT} WHERE book_id = ?1 AND tx_id = ?2 AND invoice_id = ?3"),
            rusqlite::params![book_id, tx_id, invoice_id],
            leg_row_json,
        )
        .optional()
        .map_err(db_err)?
        .ok_or_else(|| {
            ApiError::coded(
                StatusCode::NOT_FOUND,
                "noha prepojenia neexistuje",
                "payment_link_not_found",
            )
        })?;
    Ok(v)
}

/// Všetky riadky linku (vrátane koša) — odpoveď `DELETE`.
fn legs_of_link(
    conn: &Connection,
    book_id: &str,
    link_id: &str,
) -> Result<Vec<Value>, ApiError> {
    let mut stmt = conn
        .prepare(&format!(
            "{LEG_SELECT} WHERE book_id = ?1 AND link_id = ?2 ORDER BY tx_id, invoice_id"
        ))
        .map_err(db_err)?;
    let rows = stmt
        .query_map(rusqlite::params![book_id, link_id], leg_row_json)
        .map_err(db_err)?;
    rows.collect::<Result<_, _>>().map_err(db_err)
}
