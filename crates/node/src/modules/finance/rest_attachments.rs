//! REST vrstva príloh (F18g rez 1, MYHSN-82 / WI 58).
//!
//! Žiadna perzistencia tu nie je — každá mutácia ide cez `submit`, teda
//! append `fin.op` + brána + aplikácia projekcie v **tej istej SQLite
//! transakcii** (D-35). REST nepozná iné pravidlá ako WS: `attachments::
//! validate_shape` a `attachments::gate` sú tie isté funkcie ako na WS ceste
//! (D-37). Binárny obsah sa nenahráva touhto cestou — klient ho nahlásil
//! existujúcim `POST /media` (media vrstva, D-24/D-25) a tu ho len **viaže**
//! na transakciu; preto REST/WS cesty tejto karty sú aditívne.

use super::attachments;
use super::rest_accounts::{submit, truthy};
use super::{caller, db_err, lock, uuid_v4, ApiError, ModuleRouterState};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use rusqlite::params;
use serde::Deserialize;
use serde_json::{json, Value};

/// Telo `POST /m/finance/books/{b}/transactions/{tx}/attachments`.
/// `attachment_id` si klient nevynúti — generuje uzol (rovnako ako `op_id`);
/// `size` tu nie je: dopĺňame ho z media riadka a brána ho porovná, takže
/// klient nemôže klamať o tom, koľko zaberie v kvóte knihy.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewAttachment {
    /// `media.id` z predchádzajúceho `POST /media` (hex 64 znakov).
    pub media_id: String,
    /// zobrazované meno súboru (1..=255 znakov)
    pub name: String,
    /// voliteľný `type/subtype`; absent → `application/octet-stream`
    #[serde(default)]
    pub mime: Option<String>,
    /// optimistic locking (pole OPERÁCIE, nie `data` — pozri `submit`)
    #[serde(default)]
    pub expected_version: Option<i64>,
}

/// `POST /m/finance/books/{b}/transactions/{tx}/attachments`
///
/// Viazanie blobu na transakciu: `fin.op attachment_add` + projekcia
/// (`fin_attachment` + povýšenie media riadka na triedu 3) v jednej
/// transakcii. Chyby: `404 media_not_found`/`tx_not_found`,
/// `409 media_attached`/`attachment_exists`, `422 size_mismatch`,
/// `507 quota_exceeded` (kvóta per kniha, sčítaná naprieč účtami členov).
pub async fn add_attachment(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, tx_id)): Path<(String, String)>,
    Json(req): Json<NewAttachment>,
) -> Result<impl IntoResponse, ApiError> {
    if !attachments::is_media_id(&req.media_id) {
        return Err(ApiError::bad_request("media_id musi byt hex 64 znakov (media.id)"));
    }
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    super::require_member(&store, &book_id, &who.account)?;
    // veľkosť berieme z media riadka, nie od klienta: kvóta knihy sa počíta
    // z `fin_attachment.size` a tá sa musí rovnať skutočným bajtům na disku
    let size: Option<i64> = store
        .read_conn()
        .query_row(
            "SELECT size FROM media WHERE id = ?1",
            params![req.media_id.as_str()],
            |r| r.get(0),
        )
        .ok();
    let Some(size) = size else {
        return Err(ApiError::coded(
            StatusCode::NOT_FOUND,
            format!("media_not_found: media {} neexistuje (nahraj cez POST /media)", req.media_id),
            "media_not_found",
        ));
    };
    // **lock uvoľni pred `submit`:** tá znova zamkne store (Mutex nie je
    // reentrantný — vzor `rest_accounts.rs:1089`).
    drop(store);
    let mut data = json!({
        "attachment_id": uuid_v4(),
        "tx_id": tx_id,
        "media_id": req.media_id,
        "name": req.name,
        "size": size,
    });
    if let Some(m) = req.mime.as_deref() {
        data["mime"] = json!(m);
    }
    let ack = submit(&st, &book_id, &who, "attachment_add", data, req.expected_version)?;
    Ok((StatusCode::CREATED, Json(ack)))
}

/// Dotaz na zoznam príloh. Keyset je row-value `(created_at, attachment_id)`
/// klesajúco — `OFFSET` je blocker karty; obe zložky curzora patria k sebe
/// (D-64: polovičný cursor je preklep).
#[derive(Deserialize)]
pub struct AttachmentListQuery {
    /// filter na jednu transakciu; absent = všetky prílohy knihy
    #[serde(default)]
    pub tx_id: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
    /// cursor: `(created_at, attachment_id)` posledného riadku predchádzajúcej strany
    #[serde(default)]
    pub after_created_at: Option<i64>,
    #[serde(default)]
    pub after_attachment_id: Option<String>,
    /// `1` vráti aj prílohy v koši (D-09: koš skrývame, nie mažeme)
    #[serde(default)]
    pub include_trashed: Option<String>,
}

/// `GET /m/finance/books/{b}/attachments`
///
/// Poradie `created_at DESC, attachment_id DESC` presne kopíruje index
/// `fin_attachment_list` (V12) — stránkovanie ide po indexe, žiadne triedenie
/// do dočasného B-stroma.
pub async fn list_attachments(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Query(q): Query<AttachmentListQuery>,
) -> Result<Json<Value>, ApiError> {
    let tx_filter = q.tx_id.clone().unwrap_or_default();
    list_body(st, headers, book_id, tx_filter, q).await
}

/// `GET /m/finance/books/{b}/transactions/{tx}/attachments`
///
/// Ten istý zoznam viazaný na transakciu (karta: „zoznam príloh“ k
/// transakcii). `tx_id` v dotaze tu nemôže pretlačiť cestu — ten, kto chce
/// inú transakciu, požiada o ňu.
pub async fn list_attachments_for_tx(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, tx_id)): Path<(String, String)>,
    Query(q): Query<AttachmentListQuery>,
) -> Result<Json<Value>, ApiError> {
    if q.tx_id.is_some() {
        return Err(ApiError::bad_request(
            "tx_id je tu daný cestou — neposielaj ho aj v dotaze",
        ));
    }
    list_body(st, headers, book_id, tx_id, q).await
}

async fn list_body(
    st: ModuleRouterState,
    headers: HeaderMap,
    book_id: String,
    tx_filter: String,
    q: AttachmentListQuery,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    super::require_member(&store, &book_id, &who.account)?;
    let limit = q.limit.unwrap_or(200).clamp(1, 1000) as i64;
    let live_only = !truthy(&q.include_trashed);
    let after_ts = q.after_created_at.unwrap_or(0);
    let after_id = q.after_attachment_id.clone().unwrap_or_default();
    let mut stmt = store
        .read_conn()
        .prepare(
            "SELECT attachment_id, tx_id, media_id, name, mime, size, created_at, created_by, version, trashed_on \
             FROM fin_attachment \
             WHERE book_id = ?1 \
               AND (?7 = '' OR tx_id = ?7) \
               AND (?8 = 0 OR trashed_on IS NULL) \
               AND ((?2 = 0 AND ?3 = '') OR (created_at, attachment_id) < (?2, ?3)) \
             ORDER BY created_at DESC, attachment_id DESC LIMIT ?4",
        )
        .map_err(db_err)?;
    let rows = stmt
        .query_map(
            params![
                book_id.as_str(),
                after_ts,
                after_id.as_str(),
                limit,
                tx_filter.as_str(),
                tx_filter.as_str(),
                tx_filter.as_str(),
                live_only as i64
            ],
            |r| {
                Ok(json!({
                    "attachment_id": r.get::<_, String>(0)?,
                    "tx_id": r.get::<_, String>(1)?,
                    "media_id": r.get::<_, String>(2)?,
                    "url": format!("/media/{}", r.get::<_, String>(2)?),
                    "name": r.get::<_, String>(3)?,
                    "mime": r.get::<_, String>(4)?,
                    "size": r.get::<_, i64>(5)?,
                    "created_at": r.get::<_, i64>(6)?,
                    "created_by": r.get::<_, String>(7)?,
                    "version": r.get::<_, i64>(8)?,
                    "trashed_on": r.get::<_, Option<i64>>(9)?,
                }))
            },
        )
        .map_err(db_err)?;
    let items: Vec<Value> = rows.collect::<Result<_, _>>().map_err(db_err)?;
    Ok(Json(json!({"items": items, "count": items.len()})))
}

/// `DELETE /m/finance/books/{b}/attachments/{a}`
///
/// **D-09:** je to trash (`trashed_on = ts` operácie), nie hard delete —
/// riadok projekcie aj blob na disku ostávajú; retention koša rieši ďalší
/// rez. Idempotentné: druhé odstránenie len zdvihne `version`.
pub async fn remove_attachment(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, attachment_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    super::require_member(&store, &book_id, &who.account)?;
    drop(store); // submit zamyka znova (Mutex nie je reentrantny)
    let ack = submit(
        &st,
        &book_id,
        &who,
        "attachment_remove",
        json!({"attachment_id": attachment_id}),
        None,
    )?;
    Ok(Json(ack))
}
