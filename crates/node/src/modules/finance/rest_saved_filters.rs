//! **WI 351:** REST dvere nad [`super::saved_filters`] — `GET|POST
//! /m/finance/books/{b}/saved-filters`, `DELETE
//! /m/finance/books/{b}/saved-filters/{filter_id}` a `POST
//! …/saved-filters/{filter_id}/use` (história: jediná cesta, ktorá píše
//! `last_used_at`, podmienka #5690/5).
//!
//! # Toto sú dvere, nie druhá doména
//! Schému, stropy aj SQL drží `saved_filters` (V25); kritériá validuje
//! **ten istý parser** ako `transactions/report` —
//! `rest_accounts::txn_filter_sql` (D-37, podmienka 1 karty). POST
//! volá tú istú validáciu a SQL zahodí: neplatné kritériá dostávajú
//! **existujúce** kódy reportu (`bad_date_filter`,
//! `inverted_date_range`, `category_not_found`), nie nový kód.
//!
//! # Práva (karta: čítanie = člen, zápis/mazanie = rola, ktorá upravuje knihu)
//! Rozhoduje **rovnaký riadok matice** ako zápis obsahu knihy
//! (`role_allows(.., "txn_create")`: Vlastník/Správca/Účtovník/Člen,
//! Čitateľ nie) — nie druhá kópia matice (D-37). Uložený filter je
//! pohľad na obsah knihy a jeho zápis stojí na rovnakej hladine ako
//! transakčný záznam, preto zlyhanie rolou nesie **ten istý kód**
//! `not_member` ako susedné transakčné cesty (`require_action`).
//! Nečlen: 404 `book_not_found` (fail-closed D-36, `require_member`).
//! V `REST_RIGHTS` sú všetky tri cesty `Authenticated` — presne ekvivalent
//! susedných `transactions/report` (WI 65) a `categories` (WI 56):
//! uzol overí reláciu volajúceho s knižnicou, rolu rozhoduje modul.
//!
//! # Aditívne
//! Žiadna existujúca cesta sa nemení; `saved-filters` je statický úsek
//! vedľa dynamickej `{t}`/`{a}` (matchit 0.8 uprednostní statický —
//! vzor `invoices`/`projects`), kolízia nenastáva.

use super::rest_accounts::CodedJson;
use super::saved_filters::{
    self, CODE_SAVED_FILTER_LIMIT, CODE_SAVED_FILTER_NOT_FOUND,
    CODE_SAVED_FILTER_PARAMS_TOO_LARGE, MAX_FILTERS_PER_OWNER, MAX_PARAMS_JSON_BYTES,
};
use super::{
    caller, db_err, is_uuid, lock, now_secs, require_member, uuid_v4, ApiError, Caller,
    ModuleRouterState,
};
use crate::store::Store;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use myhsn_core::record::to_hex;
use serde::Deserialize;
use serde_json::{json, Value};

/// Telo `POST …/saved-filters`. `deny_unknown_fields` nie je dekorácia
/// (WI 149): preklep v kľúči by inak znamenal 200 a presvedčenie
/// klienta, že niečo uložil; odmietnutie má strojový kód
/// `unknown_field` (pomáha `CodedJson`).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveBody {
    pub name: String,
    #[serde(default)]
    pub params: saved_filters::SavedFilterParams,
}

/// Zápis/mazanie: rola, ktorá **upravuje knihu** — rozhoduje existujúci
/// riadok matice `txn_create` (D-37: matica je jedno miesto, handler
/// si nepíše vlastnú podmnožinu rolí). Kód `not_member` je slovná
/// zásoba transakčných zápisov (pozri hlavičku modulu).
fn require_writer(store: &Store, book_id: &str, who: &Caller) -> Result<(), ApiError> {
    let role = require_member(store, book_id, &who.account)?;
    if !super::role_allows(&role, "txn_create") {
        return Err(ApiError::coded(
            StatusCode::FORBIDDEN,
            format!("rola {role} nesmie zapisovat ulozene filtre"),
            "not_member",
        ));
    }
    Ok(())
}

/// **`GET /m/finance/books/{b}/saved-filters`** — výpis filtrov
/// **volajúceho** (per používateľ, nie per kniha). Každá položka prejde
/// `resolve_params` (podmienka 3): mŕtve id sa vynechá a odpoveď to
/// povie poľom `dropped_ids` — filter sa neodmieta. Bez stránkovania:
/// strop 50 platí v tabuli, odpoveď je vždy kompletná.
pub async fn list_saved_filters(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_member(&store, &book_id, &who.account)?;
    let owner_hex = to_hex(&who.account);
    let rows =
        saved_filters::list_filters(store.read_conn(), &book_id, &owner_hex).map_err(db_err)?;
    let mut items = Vec::with_capacity(rows.len());
    for r in rows {
        // `params_json` je kanonický (píše ho POST z `SavedFilterParams`),
        // takže neparserovateľný riadok je defekt úložne, nie vstup
        // klienta — hlasné 500, nie tiché zahodenie kritérií.
        let stored: saved_filters::SavedFilterParams =
            serde_json::from_str(&r.params_json).map_err(|e| {
                ApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("fin_saved_filter.params_json je nenapravitelny: {e}"),
                )
            })?;
        let (params, dropped) =
            saved_filters::resolve_params(store.read_conn(), &book_id, stored).map_err(db_err)?;
        items.push(json!({
            "filter_id": r.filter_id,
            "name": r.name,
            "params": params,
            "dropped_ids": dropped,
            "created_at": r.created_at,
            // `null` je jediná poctivá hodnota, kým „použitie" nemeriame
            // explicitne (hlavička `saved_filters::MIGRATION_V25`).
            "last_used_at": r.last_used_at,
        }));
    }
    Ok(Json(json!({ "filters": items, "count": items.len() })))
}

/// **`POST /m/finance/books/{b}/saved-filters`** — ulož pomenovaný
/// filter. Poradie krokov je zdokumentované: validácia kritérií
/// (zdieľaný parser) → strop `params_json` → strop počtu → INSERT,
/// kolíziu mena rozhoduje UNIQUE.
pub async fn create_saved_filter(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    CodedJson(body): CodedJson<SaveBody>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_writer(&store, &book_id, &who)?;

    let name = body.name.trim().to_string();
    if name.is_empty() {
        // `empty_name` je existujúci kód modulu (účty, `accounts.rs`);
        // D-126: nový kód len tam, kde existujúci nie je.
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "nazov ulozeneho filtra nesmie byt prazdny",
            "empty_name",
        ));
    }

    // **Podmienka 1 (D-37):** kritériá validuje TEN ISTÝ parser ako
    // `transactions/report`. SQL sa zahodí — dôležitý je výsledok:
    // neplatné kritériá dostávajú existujúce kódy reportu, nie nový
    // kód. `start = 1` je ľubovoľné, lebo výsledné `vals` sa nikam
    // neviažu; fragment aj väzby idú do koša.
    let fp = super::rest_accounts::FilterParams::from(&body.params);
    let _ = super::rest_accounts::txn_filter_sql(&store, &book_id, &fp, 1)?;

    // Kanonický zápis: ukladáme to, čo sme validovali (typ, nie surový
    // JSON) — GET potom vracia tú istú kanonickú formu.
    let params_json = match serde_json::to_string(&body.params) {
        Ok(s) => s,
        Err(e) => {
            return Err(ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("serializacia params zlyhala po deserializacii: {e}"),
            ))
        }
    };

    // **Podmienka 2:** strop `params_json` — 413 s menovitým kódom a
    // `limit_bytes` (vzor `import_file_too_large`, WI 251): klient nemá
    // hádať, ktorý strop zasiahol.
    if params_json.len() > MAX_PARAMS_JSON_BYTES {
        return Err(ApiError::too_large_with_code(
            format!("params_json je najviac {MAX_PARAMS_JSON_BYTES} bajtov — filter je prilis siroky"),
            CODE_SAVED_FILTER_PARAMS_TOO_LARGE,
            MAX_PARAMS_JSON_BYTES as u64,
        ));
    }

    let owner_hex = to_hex(&who.account);
    // **Podmienka 2:** strop počtu na `(kniha, používateľ)`. 409 —
    // konflikt so stavom knihy (vzor `already_member`), nie 400:
    // dopyt je v poriadku, prekážaobsadených 50 slotov.
    if saved_filters::count_filters(store.read_conn(), &book_id, &owner_hex).map_err(db_err)?
        >= MAX_FILTERS_PER_OWNER
    {
        return Err(ApiError::coded(
            StatusCode::CONFLICT,
            format!(
                "kniha uz ma {MAX_FILTERS_PER_OWNER} ulozenych filtrov tohto uzivatela — zmaz jeden a skus znova"
            ),
            CODE_SAVED_FILTER_LIMIT,
        ));
    }

    let filter_id = uuid_v4();
    let created_at = now_secs() as i64;
    // Kolíziu mena rozhoduje UNIQUE `(book_id, owner_hex, name)` a
    // SQLite ju hlási strojovo nerozlíšiteľne — mapujeme ju na
    // **existujúci** kód `duplicate_name` (slovniková abeceda: účty,
    // polia), nie na nový kód (D-126).
    if let Err(e) = saved_filters::insert_filter(
        store.read_conn(),
        &filter_id,
        &book_id,
        &owner_hex,
        &name,
        &params_json,
        created_at,
    ) {
        if saved_filters::is_unique_violation(&e) {
            return Err(ApiError::coded(
                StatusCode::CONFLICT,
                format!("duplicate_name: filter '{name}' uz v knihe existuje"),
                "duplicate_name",
            ));
        }
        return Err(db_err(e));
    }

    Ok((
        StatusCode::CREATED,
        Json(json!({
            "filter_id": filter_id,
            "name": name,
            "params": body.params,
            // POST nič nevynechal: ukladá sa to, čo klient poslal po
            // validácii parserom. `dropped_ids` sú odpoveď **použitia**
            // (výpis, podmienka 3), nie uloženia — prázdny zoznam je
            // stabilný kontrakt, nie dekorácia.
            "dropped_ids": [],
            "created_at": created_at,
            "last_used_at": null,
        })),
    ))
}

/// **`DELETE /m/finance/books/{b}/saved-filters/{filter_id}`** —
/// zmaž **vlastný** filter. Viazané na `owner_hex`: Správca nemaže
/// filter člena (filter je osobné nastavenie, nie obsah knihy —
/// matica rozhoduje o prístupe k zápisu, vlastníctvo o dosahu).
pub async fn delete_saved_filter(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, filter_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_writer(&store, &book_id, &who)?;
    let owner_hex = to_hex(&who.account);
    // Zlý tvar aj neexistencia odpovedajú rovnako (404
    // `saved_filter_not_found`, abeceda `stock_not_found`, D-127):
    // rozlišovanie by bolo oracle nad tvarom id a neprezradí nič, čo
    // klient potrebuje — fail-closed D-36.
    if !is_uuid(&filter_id) {
        return Err(ApiError::coded(
            StatusCode::NOT_FOUND,
            "ulozeny filter neexistuje",
            CODE_SAVED_FILTER_NOT_FOUND,
        ));
    }
    let changed =
        saved_filters::delete_filter(store.read_conn(), &filter_id, &book_id, &owner_hex)
            .map_err(db_err)?;
    if changed == 0 {
        return Err(ApiError::coded(
            StatusCode::NOT_FOUND,
            "ulozeny filter neexistuje",
            CODE_SAVED_FILTER_NOT_FOUND,
        ));
    }
    Ok(Json(json!({ "filter_id": filter_id, "deleted": true })))
}

/// **WI 351 — `POST …/saved-filters/{filter_id}/use`.**
///
/// Existencia tejto routy nie je ozdobný doplnok: rozhodnutie #5690 znie
/// „história = `last_used_at`" a jediné, čo ten stĺpec dokáže naplniť, je
/// zaznamenané použitie. Bez routy by DDL sľuboval históriu, ktorú nikto
/// nezapíše. FE to volá v momente, keď používateľ aplikuje uložený filter
/// na zoznam (karta FE **365**, D-69 pár).
///
/// Práva: **rovnaká brána ako mazanie** (`require_writer`, teda matica
/// `txn_create` + owner väzba na `owner_hex`). Jedno pravidlo na celú
/// tabuľu (D-37) — všetky tri zmeny riadka rozhodujú tou istou rolou;
/// druhá, jemnejšia matica pre „použitie" by bola miesto, kde sa pravidlá
/// rozchádzajú. Nečlen: 404 `book_not_found` (fail-closed D-36).
pub async fn use_saved_filter(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, filter_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_writer(&store, &book_id, &who)?;
    let owner_hex = to_hex(&who.account);
    if !is_uuid(&filter_id) {
        return Err(ApiError::coded(
            StatusCode::NOT_FOUND,
            "ulozeny filter neexistuje",
            CODE_SAVED_FILTER_NOT_FOUND,
        ));
    }
    let used_at = now_secs() as i64;
    let changed =
        saved_filters::mark_used(store.read_conn(), &filter_id, &book_id, &owner_hex, used_at)
            .map_err(db_err)?;
    if changed == 0 {
        return Err(ApiError::coded(
            StatusCode::NOT_FOUND,
            "ulozeny filter neexistuje",
            CODE_SAVED_FILTER_NOT_FOUND,
        ));
    }
    Ok(Json(json!({ "filter_id": filter_id, "last_used_at": used_at })))
}
