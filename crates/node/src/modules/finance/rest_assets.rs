//! REST dvere nad asset doménou — WI 349 (F18k) **rez 2, časť A**.
//!
//! Doména (`assets.rs`, rez 1) je hotová a nemenná: tabuľka `fin_asset`,
//! operácie `asset_create` / `asset_update` / `asset_trash` (**WI 496** k nim
//! pridáva štvrtú, `asset_restore`), ich tvar
//! (`validate_shape`) aj brána (`gate`) už sedia na WS ceste. Tento modul
//! **len pridáva dvere** — žiadne pravidlá tu nevznikajú:
//!
//! * tvar rieši `parse_op` → `assets::validate_shape` (D-37, jedna validácia
//!   pre WS aj REST),
//! * stav a rolu rieši `assets::gate` + matica `role_allows`,
//! * append + validáciu + bránu + aplikáciu v **tej istej SQLite transakcii**
//!   nesie [`submit`] (D-35/D-37) — odmietnutie nezanechá dieru v logu.
//!
//! # Hladiny rolí (rez 1 to drží na WS, test `wi349_brana_rol_not_manager`)
//! Čítanie smie **hocjaká rola člena** (`require_member` → 404
//! `book_not_found` pre nečlena, fail-closed). Zápis smie len
//! Vlastník/Správca — `require_action` s `assets::is_manage_asset_op` →
//! 403 `not_manager`. Účtovník ani Čitateľ do inventúry nezasahujú.
//!
//! # Peniaze na drôte (D-68/D-35, review M2 #4759)
//! `value_minor` je v tabuli INTEGER a v **dáte operácie** integer (minor
//! jednotky) — na REST odpovedi ide **reťazec** + `currency` +
//! `currency_scale`. `annual_rate` skladuje rez 1 ako kanonickú desatinnú
//! TEXT hodnotu; na drôte ostáva reťazec (`"0.055"`), JSON číslo by ticho
//! zmenilo skladovaný typ.
//!
//! # `asset_id` generuje uzol
//! `POST` telo nepozná `asset_id` — DTO s `deny_unknown_fields` ho odmietne
//! ako `unknown_field` a uzol ho vygeneruje (`uuid_v4`) a vráti v `ack`.
//! Presne takto to robí `create_account` (`rest_accounts.rs`); dve cesty k
//! jednej knihe sa nesmú rozísť v tom, kto menuje id.
//!
//! # `DELETE` je kôš (D-09)
//! `trashed_at` (operácia `asset_trash`), nie hard delete. Dátum koša nesie
//! **operácia** (D-35), nie hodiny uzla — `?on=YYYY-MM-DD`, východzie dnes v
//! UTC, presne ako `trash_account`. `closed_at` to **nie je**: uzavretý
//! majetok je živý záznam so stavom `closed` a v zozname sa zobrazuje;
//! vyhodený majetok zoznam štandardne skrýva (`include_trashed=1` ho vráti).
//!
//! # `POST …/restore` — kôš sa dá vrátiť (WI 496)
//! Inverzia koša je samostatná operácia `asset_restore` (variant A karty),
//! nie `asset_trash` s `null` ako u transakcií (`restore_txn`) ani u kategórií
//! (`WI 215`): `asset_trash` **vždy** nesie dátum koša a `asset_update` kôš
//! nepozná. Handler volá `require_action(…, "asset_trash")` — obnovuje len
//! ten, kto smel vyhodiť. Odmietnutie „nie je v koši“ má vlastný kód
//! `asset_not_trashed` (409), lebo `asset_trashed` už znamená „v koši sa nedá
//! meniť“ a jeden kód by niesol dve pravdy (D-127).

use super::assets::LIVE_ASSET_WHERE;
use super::rest_accounts::{iso_from_secs, truthy, CodedJson, require_action, submit};
use super::{caller, db_err, lock, now_secs, uuid_v4, ApiError, ModuleRouterState};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use rusqlite::params;
use serde::Deserialize;
use serde_json::{json, Map, Value};

/// Stránkovanie zoznamu + dátum koša pri DELETE. Len polia, ktoré asset
/// doména skutočne pozná — `as_of`/`basis`/`favorite` tu nedávajú zmysel a
/// prijať ich a ticho ignorovať by bolo tá istá tichá lož, ktorú D-64
/// zakazuje pri `after_date`.
#[derive(Debug, Deserialize)]
pub struct AssetListQuery {
    /// keyset kurzor po **mene** — `(name, asset_id) > (?, ?)`, nikdy OFFSET
    /// (rovnaké péro ako účty a štítky, D-64).
    #[serde(default)]
    pub after_name: Option<String>,
    #[serde(default)]
    pub after_id: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
    /// `1`/`true` vráti aj majetky v koši; východzie ich skrýva
    /// (`trashed_at IS NULL`).
    #[serde(default)]
    pub include_trashed: Option<String>,
    /// dátum koša pre DELETE (`YYYY-MM-DD`); prázdny = dnes v UTC.
    #[serde(default)]
    pub on: Option<String>,
}

/// Telo `POST …/assets` — mapuje 1:1 na dáta operácie `asset_create`,
/// **okrem** `asset_id`: to generuje uzol (vzor `create_account`).
///
/// `deny_unknown_fields` + extraktor [`CodedJson`] (WI 149/162/330): neznámy
/// kľúč neskončí ako plain-text od axumu, ale ako 422 so strojovým kódom
/// `unknown_field` — ten istý mechanizmus ako pri transakciách, nie vlastný.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewAsset {
    pub name: String,
    pub asset_type: String,
    pub currency: String,
    #[serde(default)]
    pub currency_scale: Option<i64>,
    /// minor jednotky, integer — **v dátach operácie** (M2 #4759); na drôt
    /// odpovede sa mení na reťazec (D-68).
    pub value_minor: i64,
    pub opened_on: String,
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub policy_mode: Option<String>,
    #[serde(default)]
    pub policy_method: Option<String>,
    /// kanonická desatinná hodnota ako **reťazec** (`"0.055"`), nie JSON
    /// číslo — skladovaný typ z rezu 1 sa na drôte nemení.
    #[serde(default)]
    pub annual_rate: Option<String>,
}

/// Telo `PUT …/assets/{a}` — partial update: pole, ktoré neprišlo, sa
/// **nemení**; `null` znamená totiež „neprišlo“, lebo operácia sama
/// rozlišuje absenciu od hodnoty (`opt_*` v `validate_shape`) a nemenné
/// pole s `null` by bola tichá lož (D-64). `asset_id` tu nie je — autoritu
/// má cesta.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetUpdate {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub closed_at: Option<String>,
    #[serde(default)]
    pub value_minor: Option<i64>,
    #[serde(default)]
    pub anchor_on: Option<String>,
    #[serde(default)]
    pub currency: Option<String>,
    #[serde(default)]
    pub currency_scale: Option<i64>,
    #[serde(default)]
    pub policy_mode: Option<String>,
    #[serde(default)]
    pub policy_method: Option<String>,
    #[serde(default)]
    pub annual_rate: Option<String>,
    /// pole **operácie**, nie `data` — `submit` ho posiela do obálky
    /// (optimistická konkurencia; prvý rez REST túto chybu mal a test ju
    /// chytil).
    #[serde(default)]
    pub expected_version: Option<i64>,
}

/// Riadok `fin_asset` na drôte. Peniaze **vždy reťazec** v minor jednotkách
/// (D-68): `value_minor` je v STRICT tabuli INTEGER a len tu sa mení na
/// reťazec; `annual_rate` je uložená ako kanonická desatinná TEXT a reťazec
/// ostáva. Neexistujúci riadok → `{"asset_id": …}` (volajúci rozlíši podľa
/// chýbajúceho mena — presne vzor `account_json`).
fn asset_json(conn: &rusqlite::Connection, book_id: &str, asset_id: &str) -> Value {
    conn.query_row(
        "SELECT asset_id, name, asset_type, status, currency, currency_scale, \
                value_minor, opened_on, anchor_on, closed_at, account_id, \
                policy_mode, policy_method, annual_rate, note, created_at, \
                created_by, version, trashed_at \
         FROM fin_asset WHERE book_id = ?1 AND asset_id = ?2",
        params![book_id, asset_id],
        |r| {
            Ok(json!({
                "asset_id": r.get::<_, String>(0)?,
                "name": r.get::<_, String>(1)?,
                "asset_type": r.get::<_, String>(2)?,
                "status": r.get::<_, String>(3)?,
                "currency": r.get::<_, String>(4)?,
                "currency_scale": r.get::<_, i64>(5)?,
                // D-68: peniaze na drôte nikdy JSON číslo; jednotku povie
                // `_minor` + `currency` + `currency_scale`.
                "value_minor": r.get::<_, i64>(6)?.to_string(),
                "opened_on": r.get::<_, String>(7)?,
                "anchor_on": r.get::<_, String>(8)?,
                "closed_at": r.get::<_, Option<String>>(9)?,
                "account_id": r.get::<_, Option<String>>(10)?,
                "policy_mode": r.get::<_, String>(11)?,
                "policy_method": r.get::<_, String>(12)?,
                // rez 1 skladuje sadzbu ako TEXT — na drôte reťazec, nie číslo
                "annual_rate": r.get::<_, String>(13)?,
                "note": r.get::<_, String>(14)?,
                "created_at": r.get::<_, i64>(15)?,
                "created_by": r.get::<_, String>(16)?,
                "version": r.get::<_, i64>(17)?,
                "trashed_at": r.get::<_, Option<String>>(18)?,
            }))
        },
    )
    .ok()
    .unwrap_or_else(|| json!({"asset_id": asset_id}))
}

/// `GET /m/finance/books/{b}/assets` — zoznam **živých** majetkov
/// (`trashed_at IS NULL`), vrátane uzavretých (`status = 'closed'`,
/// `closed_at` nastavený): uzavretý majetok nie je vyhodený, patrí do
/// inventúry (rozhodnutie rezu 1, #4581). `include_trashed=1` vráti aj kôš.
pub async fn list_assets(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Query(q): Query<AssetListQuery>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    super::require_member(&store, &book_id, &who.account)?;
    let limit = q.limit.unwrap_or(100).clamp(1, 500) as i64;
    let after_name = q.after_name.unwrap_or_default();
    let after_id = q.after_id.unwrap_or_default();
    let with_trashed = truthy(&q.include_trashed);
    let conn = store.read_conn();
    let mut stmt = conn
        .prepare(&format!(
            "SELECT asset_id FROM fin_asset \
             WHERE book_id = ?1 \
               AND (?3 = 1 OR {LIVE_ASSET_WHERE}) \
               AND (?2 = '' OR (name, asset_id) > (?2, ?4)) \
             ORDER BY name, asset_id LIMIT ?5"
        ))
        .map_err(db_err)?;
    let ids: Vec<String> = stmt
        .query_map(
            params![book_id, after_name, with_trashed as i64, after_id, limit],
            |r| r.get::<_, String>(0),
        )
        .map_err(db_err)?
        .collect::<Result<_, _>>()
        .map_err(db_err)?;
    let items: Vec<Value> = ids.iter().map(|id| asset_json(conn, &book_id, id)).collect();
    Ok(Json(json!({"items": items, "count": items.len()})))
}

/// `GET /m/finance/books/{b}/assets/{a}` — detail.
///
/// **Detail existuje aj po vyhodení:** čítanie nemá trashed filter, presne
/// ako `get_account` (ten vráti účet s `trashed_on` vyplneným). Kôš skrýva
/// zoznam, nie detail — 404 len pre riadok, ktorý nikdy neexistoval.
/// (Zmierané a reportované: REST sa tu správa ako accounts, nerozhodujeme
/// sami.)
pub async fn get_asset(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, asset_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    super::require_member(&store, &book_id, &who.account)?;
    let v = asset_json(store.read_conn(), &book_id, &asset_id);
    if v.get("name").is_none() {
        return Err(ApiError::coded(
            StatusCode::NOT_FOUND,
            "majetok neexistuje",
            "asset_not_found",
        ));
    }
    Ok(Json(v))
}

/// `POST /m/finance/books/{b}/assets` — create.
///
/// `asset_id` **v tele nie je** a generuje ho uzol (vzor `create_account`,
/// `rest_accounts.rs:2046`): klient nemôže prísť s vlastným UUID, uzol ho
/// dosadí do dát operácie a vráti v `ack`. Rola: Vlastník/Správca
/// (403 `not_manager`), nečlen 404 `book_not_found`.
pub async fn create_asset(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    CodedJson(req): CodedJson<NewAsset>,
) -> Result<impl IntoResponse, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "asset_create")?;
    drop(store);
    let id = uuid_v4();
    let mut data = Map::new();
    data.insert("asset_id".into(), json!(id));
    data.insert("name".into(), json!(req.name));
    data.insert("asset_type".into(), json!(req.asset_type));
    data.insert("currency".into(), json!(req.currency));
    if let Some(v) = req.currency_scale {
        data.insert("currency_scale".into(), json!(v));
    }
    data.insert("value_minor".into(), json!(req.value_minor));
    data.insert("opened_on".into(), json!(req.opened_on));
    if let Some(v) = req.account_id {
        data.insert("account_id".into(), json!(v));
    }
    if let Some(v) = req.note {
        data.insert("note".into(), json!(v));
    }
    if let Some(v) = req.policy_mode {
        data.insert("policy_mode".into(), json!(v));
    }
    if let Some(v) = req.policy_method {
        data.insert("policy_method".into(), json!(v));
    }
    if let Some(v) = req.annual_rate {
        data.insert("annual_rate".into(), json!(v));
    }
    let mut ack = submit(&st, &book_id, &who, "asset_create", Value::Object(data), None)?;
    // vráť aj id, ktorý uzol vygeneroval — inak klient operáciu potvrdí
    // a nevie, čoho sa týka (rovnaká veta a rovný dôvod ako pri účtoch)
    ack["asset_id"] = json!(id);
    Ok((StatusCode::CREATED, Json(ack)))
}

/// `PUT /m/finance/books/{b}/assets/{a}` — partial update.
///
/// Pravidlá mení **len** `assets::validate_shape` + `gate` (D-37): uzavieranie
/// si vyžaduje `closed_at`, kotvenie hodnoty nesmie predchádzať vzniku,
/// `expected_version` kontroluje `ensure_version`. Handler sem dostane
/// `asset_id` z cesty a nič viac; `value_minor` bez `anchor_on` odmietne
/// brána, nie toto miesto.
pub async fn update_asset(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, asset_id)): Path<(String, String)>,
    CodedJson(req): CodedJson<AssetUpdate>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "asset_update")?;
    drop(store);
    let mut data = Map::new();
    data.insert("asset_id".into(), json!(asset_id));
    for (k, v) in [
        ("name", req.name),
        ("note", req.note),
        ("account_id", req.account_id),
        ("status", req.status),
        ("closed_at", req.closed_at),
        ("anchor_on", req.anchor_on),
        ("currency", req.currency),
        ("policy_mode", req.policy_mode),
        ("policy_method", req.policy_method),
        ("annual_rate", req.annual_rate),
    ] {
        if let Some(v) = v {
            data.insert(k.into(), json!(v));
        }
    }
    if let Some(v) = req.value_minor {
        data.insert("value_minor".into(), json!(v));
    }
    Ok(Json(submit(
        &st,
        &book_id,
        &who,
        "asset_update",
        Value::Object(data),
        req.expected_version,
    )?))
}

/// `DELETE /m/finance/books/{b}/assets/{a}?on=YYYY-MM-DD` — **kôš** (D-09),
/// nie hard delete: operácia `asset_trash` nastaví `trashed_at`. Dátum nesie
/// operácia (D-35), východzie je dnes v UTC — presne vzor `trash_account`.
/// `closed_at` sa tým **nemení**: kôš a uzávera sú dve rôzne skutočnosti
/// (rozhodnutie rezu 1).
pub async fn trash_asset(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, asset_id)): Path<(String, String)>,
    Query(q): Query<AssetListQuery>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "asset_trash")?;
    drop(store);
    let mut data = Map::new();
    data.insert("asset_id".into(), json!(asset_id));
    let on = q
        .on
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| iso_from_secs(now_secs() as i64));
    data.insert("trashed_at".into(), json!(on));
    Ok(Json(submit(
        &st,
        &book_id,
        &who,
        "asset_trash",
        Value::Object(data),
        None,
    )?))
}

/// Telo `POST …/assets/{a}/restore` — jediné pole je `expected_version`
/// (D-64). `asset_id` má autoritu v **ceste**; `trashed_at` sa v tele
/// neposiela, lebo obnova nedostáva dátum — ona ten existujúci **vymaže**.
/// `deny_unknown_fields` je tá istá abeceda ako pri `AssetUpdate`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetRestore {
    /// pole **operácie**, nie `data` — `submit` ho posiela do obálky
    /// (optimistická konkurencia, D-64; rovnaké péro ako `AssetUpdate`).
    #[serde(default)]
    pub expected_version: Option<i64>,
}

/// `POST /m/finance/books/{b}/assets/{a}/restore` — **obnova z koša** (WI 496).
///
/// Operácia `asset_restore` vymaže `trashed_at`; `closed_at` sa **nedotýka** —
/// kôš a uzávera sú dve rôzne skutočnosti (rozhodnutie rezu 1, #4581), takže
/// obnova uzavretého majetku vráti do inventúry majetok **uzavretý**.
///
/// Právo: `require_action(…, "asset_trash")` — **tá istá akcia ako kôš**,
/// lebo handler obnovuje to, čo smel vyhodiť (rovnaké péro ako `delete_txn`
/// a `restore_txn` zdieľajúce `txn_delete`). Odmietnutia: 404 `asset_not_found`,
/// 409 `asset_not_trashed` (nie je v koši — nie `asset_trashed`, D-127),
/// 409 `asset_name_exists` (meno medzitým obsadil iný živý majetok; parciálny
/// index `fin_asset_name_live`), 409 `expected_version`, 403 `not_manager`,
/// 404 `book_not_found` (nečlen), 422 `unknown_field` (neznámy kľúč tela).
pub async fn restore_asset(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, asset_id)): Path<(String, String)>,
    CodedJson(req): CodedJson<AssetRestore>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "asset_trash")?;
    drop(store);
    let mut data = Map::new();
    data.insert("asset_id".into(), json!(asset_id));
    Ok(Json(submit(
        &st,
        &book_id,
        &who,
        "asset_restore",
        Value::Object(data),
        req.expected_version,
    )?))
}
