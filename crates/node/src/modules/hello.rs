//! **F17a (MYHSN-71):** fiktívny modul `hello` — serverová časť.
//!
//! Existuje len preto, aby sa mechanizmus modulov dal dokázať bez viazanosti
//! na skutočnú doménu (Financie prídu vo F18 a budú mať vlastný crate).
//! Bez I/O časť modulu (trait implementácia, migrácie, validácia operácie)
//! je v jadre — [`myhsn_core::modules::hello`]; tu je axum časť, ktorú jadro
//! poznať nesmie (D-29).

use axum::extract::State;
use axum::http::{Method, StatusCode};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use myhsn_core::modules::{
    hello::{
        DEFAULT_LABEL_MAX_CHARS, DEFAULT_MAX_ITEMS, DEFAULT_QTY_MAX, LIMIT_LABEL_MAX_CHARS,
        LIMIT_MAX_ITEMS, LIMIT_QTY_MAX,
    },
    Module, ModuleId,
};

use crate::api::{lock, ApiError};

use super::ModuleRouterState;

/// Id modulu — kľúč konfigurácie, auditu aj cesty `/m/hello/…`.
pub const HELLO_ID: ModuleId = "hello";

/// Inštancia modulu v registri (statická registrácia, žiadne dyn).
pub static HELLO: myhsn_core::modules::hello::HelloModule = myhsn_core::modules::hello::HelloModule;

// --- SQL tohto modulu (adapter v `super::module_sql`) -------------------

/// Export: všetky riadky, deterministicky zoradené. `purge` bezprostredne
/// pred exportom je zakázaný práve preto, že export je jediná záchrana dát
/// (D-36).
pub const EXPORT_SQL: &str = "SELECT id, label, qty, created FROM hello_item ORDER BY id";
/// `purge`: zmaže **dáta** modulu. Stav modulu to nemení.
pub const PURGE_SQL: &str = "DELETE FROM hello_item";
/// Dôkaz, že `disable` nemaže a `purge` áno (kritérium DoD (g)).
pub const COUNT_SQL: &str = "SELECT COUNT(*) FROM hello_item";
/// Vloženie položky z REST.
const INSERT_SQL: &str = "INSERT INTO hello_item (label, qty, created) VALUES (?1, ?2, ?3)";
/// Zoznam položiek pre `GET /m/hello/items`.
const LIST_SQL: &str = "SELECT id, label, qty FROM hello_item ORDER BY id";

/// **Jediný zdroj pravdy pre zoznam rout modulu.** Router ich stavia z tohto
/// zoznamu a test `f17a_every_module_route_is_gated_when_disabled` ich z
/// neho istý — nová routa preto nesmie vzniknúť mimo neho (D-37: test musí
/// chytiť aj routu, na ktorú autor zabudne).
///
/// **MYHSN-131:** právo ku každej z týchto rout deklaruje modul v jadre
/// ([`myhsn_core::modules::hello::REST_RIGHTS`]) a test
/// `m131_route_table_and_declared_rights_match_exactly` trvá na tom, že
/// zoznam rout a zoznam práv sú **presne tá istá množica** `(path, method)`.
/// Pridať routu bez práva teda nejde: buď autor pridá deklaráciu, alebo
/// test padne. (Aj keby ju nepridal, brána dosadí východzie `Authenticated`
/// — fail-closed je poistka, test je to, čo núti premýšľať.)
pub const ROUTES: &[(&str, Method)] = &[
    ("/m/hello/ping", Method::GET),
    ("/m/hello/items", Method::GET),
    ("/m/hello/items", Method::POST),
];

/// Telo `POST /m/hello/items`.
#[derive(Debug, Deserialize)]
pub struct NewItem {
    pub label: String,
    #[serde(default = "default_qty")]
    pub qty: u64,
}

fn default_qty() -> u64 {
    1
}

/// Routy modulu — **všetky** pod `/m/hello/`. Brána [`super::module_gate`] sa
/// aplikuje nad týmto routerom v [`super::modules_router`], takže sem
/// pridaná routa je branou pokrytá automaticky.
pub fn router() -> Router<ModuleRouterState> {
    Router::new()
        .route("/m/hello/ping", get(ping))
        .route("/m/hello/items", get(list_items).post(create_item))
}

/// `GET /m/hello/ping` — dôkaz, že modul odpovedá, a zároveň manifest routy
/// pre klientov (verzia API, ktorú táto routa rešpektuje).
async fn ping(State(_st): State<ModuleRouterState>) -> Json<Value> {
    Json(json!({
        "pong": true,
        "module": HELLO_ID,
        "api": HELLO.api_version(),
        "version": HELLO.version(),
    }))
}

/// `GET /m/hello/items` — položky modulu.
async fn list_items(State(st): State<ModuleRouterState>) -> Result<Json<Value>, ApiError> {
    let mut store = lock(&st.store);
    let rows = super::module_rows_json(&mut store, LIST_SQL)
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "items": rows })))
}

/// `POST /m/hello/items` — pridaj položku. Validácia je **tá istá** ako
/// `validate_op` v jadre (D-37: pravidlá pozná modul, nie handler) a
/// **číta limity uzla** (F17b, MYHSN-72): handler nič nehardcoduje,
/// hranice prichádzajú z `ModulesState` (TOML prekrytý override v `meta`).
///
/// Kódové čísla sú prepožičané od medzistupňov, ktoré už v repi sú:
/// * `400` — hodnota **jednej operácie** je mimo limit (`label_max_chars`,
///   `qty_max`);
/// * `507 Insufficient Storage` — **kolekcia** je plná (`max_items`). Repa
///   už tento kód používa na kvótu médií na účet (`media.rs`, D-33);
///   429 je rate-limit a 403 by prezrádzalo oprávnenie, ktoré tu nie je.
///
/// Všetky tri odpovede majú strojový kód `module_limit`, teda
/// `{"error": "…", "code": "module_limit"}`. Zámer: F14a/MYHSN-29 v repi
/// posúvajú rozhodovanie klienta na kód a nie na slovenskú vetu, a klient
/// musí rozlíšiť „prepíš telo“ od „tento uzol už túto kolekciu nevezme“.
async fn create_item(
    State(st): State<ModuleRouterState>,
    Json(body): Json<NewItem>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let mut store = lock(&st.store);
    let limits = st.modules.limits(&store, HELLO_ID);
    let label_max = limits
        .get(LIMIT_LABEL_MAX_CHARS)
        .unwrap_or(DEFAULT_LABEL_MAX_CHARS);
    let qty_max = limits.get(LIMIT_QTY_MAX).unwrap_or(DEFAULT_QTY_MAX);
    let max_items = limits.get(LIMIT_MAX_ITEMS).unwrap_or(DEFAULT_MAX_ITEMS);

    let chars = body.label.chars().count();
    if chars == 0 || chars > label_max as usize {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            format!("label musi mat 1..={label_max} znakov"),
            "module_limit",
        ));
    }
    if body.qty > qty_max as u64 {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            format!("qty je prilis velke (max {qty_max})"),
            "module_limit",
        ));
    }
    // Limit kolekcie strážime TU, nie v `validate_op`: počet riadkov pozná
    // len uzol, a jadro je sans-IO (D-29) — modul by si ho nemal vedieť
    // zistiť. WS cesta preto overuje limity jednej operácie; tento počet
    // overuje REST, pod tým istým zámkom ako vklad, takže medzi
    // overením a vložením nikto nepridá položku.
    let count = super::module_count(&mut store, COUNT_SQL)
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if count >= max_items {
        return Err(ApiError::coded(
            StatusCode::INSUFFICIENT_STORAGE,
            format!("modul hello: limit max_items = {max_items} je dosiahnuty"),
            "module_limit",
        ));
    }

    let created = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let id = {
        let conn = store.module_conn();
        conn.execute(INSERT_SQL, rusqlite::params![body.label, body.qty as i64, created])
            .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        conn.last_insert_rowid()
    };
    Ok((
        StatusCode::CREATED,
        Json(json!({ "id": id, "label": body.label, "qty": body.qty })),
    ))
}
