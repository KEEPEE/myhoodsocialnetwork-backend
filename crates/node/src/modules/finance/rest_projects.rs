//! REST vrstva projektov a nákladových stredísk (F20.3, **WI 265**).
//!
//! Žiadna perzistencia tu nie je — každá mutácia ide cez
//! [`rest_accounts::submit`], teda append + `gate_op` + `apply_op` v **tej
//! istej SQLite transakcii**. REST nepozná iné pravidlá ako WS:
//! `projects::validate_shape` a `projects::gate` sú **tá istá funkcia**,
//! ktorú volá WS cesta (D-37). Telá dopytov preto **nedefinujú vlastné DTO**
//! s vlastným zoznamom poľov — telo sa posiela na operáciu 1:1 a jediná
//! stráž neznámych kľúčov je `reject_unknown_keys` v `validate_shape`
//! (WI 170).
//!
//! Abeceda statusov (D-126): rola 403 (`not_member`), existencia referencie
//! 404 (`project_not_found`), konflikt so stavom knihy 409
//! (`project_name_exists`, `project_trashed`, `project_kind_immutable`),
//! forma dopytu 400/422 (`project_kind`, `project_name`, `unknown_field`).
//!
//! **Peniaze na drôt (D-68):** agregát detailu (`income_minor`,
//! `expense_minor`) ide ako **reťazec** — tá istá abeceda ako `SUM()`
//! v reportoch (`rest_dashboard.rs`) a `amount_minor` vo faktúrach.
//! Znamienková konvencia je **tá istá veta** ako `totals_sql` v
//! `rest_dashboard.rs`: `income = SUM(amount > 0)`, `expense = SUM(amount < 0)`
//! (záporný súčet), živé riadky mimo koša a mimo `void`.

use super::rest_accounts::{require_action, submit, truthy};
use super::{caller, db_err, lock, uuid_v4, ApiError, ModuleRouterState};
use axum::extract::{Path, Query, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{json, Value};

/// Strop stránky. Rovnaká voľba ako zoznam faktúr (`rest_invoices`):
/// projektov je v knihe málo, ale stránkovanie musí byť pripravené aj na
/// stovky — keyset po `(name, project_id)`, nikdy `OFFSET` (spike F18.0).
const DEFAULT_LIMIT: u32 = 100;
const MAX_LIMIT: u32 = 500;

#[derive(Debug, Deserialize)]
pub struct ProjectListQuery {
    /// `project` | `cost_center`. Bez neho obe druhy — karta robí filter
    /// voliteľným.
    #[serde(default)]
    pub kind: Option<String>,
    /// Podreťazec v **názve** alebo v **poznamke**. `q`, nie `search`:
    /// D-64 chce krátke a presné meno parametra.
    #[serde(default)]
    pub q: Option<String>,
    /// `1` vráti aj projekty v koši (D-09: kôš je stav, nie absencia —
    /// štandardný výpis ich skrýva). `Option<String>`, nie `Option<bool>`:
    /// axum by pre „1“ vrátil plain-text 400 bez kódu (rovnaký dôvod ako
    /// pri účtoch a faktúrach).
    #[serde(default)]
    pub include_trashed: Option<String>,
    /// Keyset péro: `(name, project_id)` **vzostupne** — projekty sa
    /// prehľadávajú podľa mena (rovnaké péro ako príjemcovia a účty,
    /// D-64: `after_name`, nie `after_date`).
    #[serde(default)]
    pub after_name: Option<String>,
    #[serde(default)]
    pub after_id: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
}

fn project_row_json(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    Ok(json!({
        "project_id": r.get::<_, String>(0)?,
        "kind": r.get::<_, String>(1)?,
        "name": r.get::<_, String>(2)?,
        "note": r.get::<_, String>(3)?,
        "trashed_on": r.get::<_, Option<String>>(4)?,
    }))
}

const PROJECT_SELECT: &str = "SELECT project_id, kind, name, note, trashed_on \
                              FROM fin_project WHERE book_id = ?1";

/// `GET /m/finance/books/{b}/projects`
///
/// Číta aj Čitateľ (roly strážime v module, D-37). Filtre: `kind`,
/// `q` (podreťazec názvu alebo poznámky), `include_trashed`.
pub async fn list_projects(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Query(q): Query<ProjectListQuery>,
    raw: RawQuery,
) -> Result<Json<Value>, ApiError> {
    // **D-64:** pomýlené mená parametrov sa nesmú ticho ignorovať — axum
    // neznámy parameter prehliade a klient by dostal prvú stranu s
    // presvedčením, že stránkuje. `after_date` je keyset-meno iných
    // finančných výpisov (účty, transakcie), `include_inactive` je
    // konvencia príjemcov; projekty majú `after_name`/`include_trashed`.
    super::reject_retired_params(
        raw.0.as_deref(),
        &[
            ("after_date", "after_name"),
            ("include_inactive", "include_trashed"),
        ],
    )?;
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    super::require_member(&store, &book_id, &who.account)?;
    let limit = i64::from(q.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT));
    // `kind` filterujeme **pred** keysetom; neznámy druh nie je chyba
    // dopytu, ale prázdny výsledok — výpis je čítanie a karta definuje
    // len dva druhy (brána zapisovania `project_kind` stráža inak).
    let kind = q.kind.unwrap_or_default();
    let needle = q.q.unwrap_or_default();
    let include_trashed = truthy(&q.include_trashed);
    let after_name = q.after_name.unwrap_or_default();
    let after_id = q.after_id.unwrap_or_default();
    // Keyset: `(name, project_id) > (?, ?)` — row-value porovnanie,
    // presne jedno ostré (spike F18.0: OR-form bol 78,7 ms). Bez cursoru
    // (`after_name = ''`) vráti od začiatku.
    let sql = format!(
        "{PROJECT_SELECT} \
         AND (?2 = 1 OR trashed_on IS NULL) \
         AND (?3 = '' OR kind = ?3) \
         AND (?4 = '' OR name LIKE '%' || ?4 || '%' OR note LIKE '%' || ?4 || '%') \
         AND (?5 = '' OR (name, project_id) > (?5, ?6)) \
         ORDER BY name, project_id LIMIT ?7"
    );
    let mut stmt = store.read_conn().prepare(&sql).map_err(db_err)?;
    // +1 riadok navyše: `has_more` bez `COUNT(*)` druhej transakcie
    // (rovnaký vzor ako `list_invoices`).
    let rows = stmt
        .query_map(
            rusqlite::params![
                book_id,
                include_trashed as i64,
                kind,
                needle,
                after_name,
                after_id,
                limit + 1
            ],
            project_row_json,
        )
        .map_err(db_err)?;
    let mut items: Vec<Value> = rows.collect::<Result<_, _>>().map_err(db_err)?;
    let has_more = items.len() as i64 > limit;
    if has_more {
        items.truncate(limit as usize);
    }
    Ok(Json(json!({
        "projects": items,
        "count": items.len(),
        "limit": limit,
        "has_more": has_more,
    })))
}

/// Agregát transakcií viazaných na projekt (detail). Znamienková konvencia
/// **slovne identická** s `totals_sql` v `rest_dashboard.rs` (income =
/// kladný súčet, expense = záporný súčet, živé riadky mimo koša a mimo
/// `void`) — dve rôzne vety by dali dve rôzne čísla na dvoch miestach a
/// to je presne defekt, ktorý D-37 zakazuje. Peniaze ako **reťazec** (D-68).
///
/// **WI 443 (časť B):** rovnaké vylúčenie ako dashboard — noha prevodu s
/// živou väzbou nie je príjem ani výdavok. Predikát nie je prepísaný, ale
/// zdieľaný: `transfer_link::EXCLUDE_LIVE_TRANSFER_LEGS` (D-37).
/// **Veta agregátu projektu.** Vytažená z `project_aggregate` a **verejná**
/// preto, lebo stráž plánu (`finance_wi469_plan_guards.rs`) viaže
/// `EXPLAIN QUERY PLAN` na tú istú vetu, ktorú púšťa handler — kópia reťazca
/// v teste by strážila niečo iné, než reálne beží (rovnaký dôvod, prečo je
/// `report_sql` v `rest_accounts.rs` verejné). Znamienková konvencia aj
/// predikáty sú slovně identické s `dashboard_totals_sql` (D-37).
pub fn project_aggregate_sql() -> String {
    format!(
        "SELECT COUNT(*), \
                COALESCE(SUM(CASE WHEN t.amount > 0 THEN t.amount ELSE 0 END), 0), \
                COALESCE(SUM(CASE WHEN t.amount < 0 THEN t.amount ELSE 0 END), 0) \
         FROM fin_transaction t \
         WHERE t.book_id = ?1 AND t.project_id = ?2 \
           AND t.trashed_on IS NULL AND t.status <> 'void' \
           {nohy}",
        nohy = super::transfer_link::EXCLUDE_LIVE_TRANSFER_LEGS
    )
}

fn project_aggregate(
    conn: &Connection,
    book_id: &str,
    project_id: &str,
) -> Result<Value, ApiError> {
    let sql = project_aggregate_sql();
    let (tx_count, income, expense): (i64, i64, i64) = conn
        .query_row(
            &sql,
            rusqlite::params![book_id, project_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(db_err)?;
    Ok(json!({
        "tx_count": tx_count,
        "income_minor": income.to_string(),
        "expense_minor": expense.to_string(),
    }))
}

fn read_project(
    conn: &Connection,
    book_id: &str,
    project_id: &str,
) -> Result<Option<Value>, ApiError> {
    let mut stmt = conn
        .prepare(&format!("{PROJECT_SELECT} AND project_id = ?2"))
        .map_err(db_err)?;
    let found = stmt
        .query_map(rusqlite::params![book_id, project_id], project_row_json)
        .map_err(db_err)?
        .next()
        .transpose()
        .map_err(db_err)?;
    Ok(found)
}

/// `GET /m/finance/books/{b}/projects/{id}` — detail + agregát.
/// Kôš sa tu netají: `trashed_on` je súčasť odpovede (D-09: kôš je stav,
/// nie absencia — UI ho musí vedieť zobraziť a obnoviť).
pub async fn get_project(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, project_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    super::require_member(&store, &book_id, &who.account)?;
    let project = read_project(store.read_conn(), &book_id, &project_id)?.ok_or_else(|| {
        ApiError::coded(
            StatusCode::NOT_FOUND,
            "projekt neexistuje",
            "project_not_found",
        )
    })?;
    let aggregate = project_aggregate(store.read_conn(), &book_id, &project_id)?;
    Ok(Json(json!({"project": project, "aggregate": aggregate})))
}

/// Telo, ktoré nie je JSON objekt → 422 s menovitým kódom (rovnaké
/// rozlíšenie ako `rest_invoices::non_object_body`: 400 je forma *cesty*,
/// 422 je telo, ktoré nedáva zmysel ako operácia).
fn non_object_body() -> ApiError {
    ApiError::coded(
        StatusCode::UNPROCESSABLE_ENTITY,
        "telo dopytu musi byt JSON objekt",
        "rejected",
    )
}

/// `POST /m/finance/books/{b}/projects` — Vlastník/Správca/Účtovník.
pub async fn create_project(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "project_create")?;
    drop(store);
    let mut data = match body {
        Value::Object(m) => m,
        _ => return Err(non_object_body()),
    };
    // `project_id` dopĺňa **uzol**, nie klient (rovnaký vzor ako
    // `invoice_id`, WI 262): UUID musí putovať **v operácii**, aby replay
    // vytvoril ten istý projekt (D-35: projekcia je funkcia logu).
    let id = match data.get("project_id").and_then(Value::as_str) {
        Some(given) => given.to_string(),
        None => {
            let id = uuid_v4();
            data.insert("project_id".into(), json!(&id));
            id
        }
    };
    let mut ack = submit(
        &st,
        &book_id,
        &who,
        "project_create",
        Value::Object(data),
        None,
    )?;
    ack["project_id"] = json!(&id);
    // Vrátený projekt je **projekcia**, nie echo tela (rovnaké pravidlo
    // ako `invoice`): klient vidí, čo sa uložilo (trimnuté meno).
    ack["project"] = json!(read_project_projection(&st, &book_id, &id)?);
    Ok((StatusCode::CREATED, Json(ack)))
}

/// `PUT /m/finance/books/{b}/projects/{id}` — parciálny update
/// (meno/poznamka/kôš). Telo sa posiela na operáciu 1:1 (D-37); `kind`
/// je nemenný — stráži to brána, nie táto vrstva.
pub async fn update_project(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, project_id)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "project_update")?;
    drop(store);
    let mut data = match body {
        Value::Object(m) => m,
        _ => return Err(non_object_body()),
    };
    // ID v ceste je autorita. Telu, ktoré pošle iné, nedôverujeme ticho
    // ani na jednej strane (D-64): 400 pomenuje rozpor.
    if let Some(given) = data.get("project_id") {
        if given.as_str() != Some(project_id.as_str()) {
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                "project_id v tele sa nelisi s ID v ceste",
                "id_mismatch",
            ));
        }
    }
    data.insert("project_id".into(), json!(project_id.clone()));
    let mut ack = submit(
        &st,
        &book_id,
        &who,
        "project_update",
        Value::Object(data),
        None,
    )?;
    ack["project_id"] = json!(&project_id);
    ack["project"] = json!(read_project_projection(&st, &book_id, &project_id)?);
    Ok(Json(ack))
}

/// Čítanie **projekcie** po zápise. `submit` už aplikoval `apply_op` v tej
/// istej transakcii, takže riadok tu je — ak nie, write-cesta klame a je to
/// 500, nie 404 (rovnaké pravidlo ako `read_invoice_projection`).
fn read_project_projection(
    st: &ModuleRouterState,
    book_id: &str,
    project_id: &str,
) -> Result<Value, ApiError> {
    let store = lock(&st.store);
    read_project(store.read_conn(), book_id, project_id)?.ok_or_else(|| {
        ApiError::coded(
            StatusCode::INTERNAL_SERVER_ERROR,
            "operacia prebehla, ale projekt v projekcii nie je — write-cesta nesmie ticho klamat",
            "projection_missing",
        )
    })
}
