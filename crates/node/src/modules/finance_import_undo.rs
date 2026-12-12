#![cfg(feature = "module-finance")]
//! **WI 300 (G5e, rozhodnutie riaditeľa #3809, varianta 4):** REST
//! `POST /m/finance/books/{b}/import/undo` — vrátenie importnej dávky.
//! Handler je **tenká brána** nad knižnicou
//! [`super::finance::mmex_import::undo_import`] (zrkadlo `finance_import_commit`
//! nad `import_mmb`): **žiadna nová business logika** — rola → telo →
//! `undo_import` → štruktúrovaná odpoveď s počtami.
//!
//! # Prečo len napojenie
//!
//! Knižnica už spĺňa kontrakt karty: číta **log knihy** (nie tabuľku —
//! žiadna druhá kópia pravdy, D-100), vyberie operácie s `data.batch_id ==
//! batch`, pred prvým appendom vyhodnotí guard dependencií (podmienka 3/7:
//! cudzia viazba → hlasné `import_undo_has_dependents` 409 a **nič**
//! nezmenené, celá transakcia rollovaná) a appenduje kompenzácie
//! `import_undo` v obrátenom poradí aplikácie — append → `parse_op` (Live)
//! → `gate_op` → `apply_op` v **jednej** SQLite transakcii, idempotencia cez
//! deterministické `op_id` + marker `fin_applied_op` PRED appendom (D-35;
//! druhý pokus nezanechá ani riadok, T2).
//!
//! # Prečo jediné dvere sú REST
//!
//! WS frame pripája jednu operáciu; undo je **dávková** operácia (guard
//! celej dávky + N kompenzácií atomicky). WS cesta odmieta menovitým kódom
//! `import_undo_ws_unsupported` v `finance::pre_append_check` — precedent
//! `transfer_ws_unsupported` (WI 90).
//!
//! # Rolová matica (fail-closed)
//!
//! `finance::require_manager(&store, &book_id, &who.account, "import_undo")`:
//! nečlen / neznáma kniha → 404 `book_not_found`, member/reader/accountant
//! → 403 `not_manager` (owner + Správca áno). **Tá istá abeceda ako
//! `import_commit` (WI 255), žiadny nový slovník pre práva.** Práva skôr
//! než práca s telom (vzor WI 251/255, `media::upload_media`).
//!
//! # Kódy (aditívne, bez zásahu do `REJECT_CODES`)
//!
//! Undo neprechádza `rest_accounts::submit`/`reject()` — kódy sú **handlerové**
//! (rovnaký vzor ako `import_empty_body`, `import_op_shape_rejected` vo WI
//! 255), preto `REJECT_CODES` (rest_accounts.rs:725) ostáva nedotknutá a
//! D-126 poradie sa tu nerozširuje. FE parita `lib/data/roles.dart`
//! (`import_undo`) je samostatné MR — ohlásené na karte.

use axum::extract::{Path as AxPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::api::ApiError;

use super::finance;
use super::ModuleRouterState;

/// Routa modulu — napojená do `finance::router()` rovnakým vzorom ako
/// commit (WI 255). Telo je len `{"batch_id": "<uuid>"}`; globálny
/// `GLOBAL_BODY_LIMIT_BYTES` (2 MiB) stačí — žiadny transportný strop
/// routy netreba (na rozdiel od commitu, ktorý telom nesie celý `.mmb`).
pub fn router() -> Router<ModuleRouterState> {
    Router::new().route("/m/finance/books/{b}/import/undo", post(undo_import_route))
}

/// Menovité kódy knižnice (D-64): status len rozlišuje, čo klient môže
/// opakovať; **kód nemeníme** — knižnica je jediný zdroj pravdy.
/// `import_batch_not_found` je 404 (dávka v knihe neexistuje — presne,
/// nie po časti), `import_undo_has_dependents` je 409 (konflikt so
/// stavom, nie chyba dopytu), `import_batch_invalid` je 400 (tvar
/// dopytu; abeceda `import_empty_body` z WI 255).
fn undo_error(e: finance::mmex_import::ImportError) -> ApiError {
    let status = match e.code {
        "book_not_found" | "import_batch_not_found" => StatusCode::NOT_FOUND,
        // **WI 348:** `import_undo_budget_conflict` je konflikt so stavom
        // knihy (cudzia rozpočtová operácia na tom istom `budget_id`), nie
        // chyba dopytu — rovnaká rodina ako `import_undo_has_dependents`.
        // **WI 348 rez 2:** `import_undo_plan_conflict` je tá istá rodina
        // pre plánovú identitu (cudzia plánová operácia na tom istom
        // `plan_id` mimo dávky).
        "import_undo_has_dependents"
        | "import_undo_budget_conflict"
        | "import_undo_plan_conflict"
        | "import_op_gate_rejected" => StatusCode::CONFLICT,
        "import_batch_invalid" => StatusCode::BAD_REQUEST,
        // `tvar:`/`import_failed_rolled_back` sem prichádzajú len z vnútornej
        // nekonzistentnosti (uzol si sám appendol operáciu, ktorej tvar
        // sám odmietol) — to je 500, nie chyba klienta.
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    ApiError::coded(status, e.detail, e.code)
}

/// `POST /m/finance/books/{b}/import/undo` — telo `{"batch_id": "<uuid>"}`.
///
/// Poradie krokov nie je kozmetika: **práva skôr než práca** (vzor WI 255),
/// aby neoprávnený volajúci nespúšťal čítanie logu knihy.
async fn undo_import_route(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    AxPath(book_id): AxPath<String>,
    body: Json<Value>,
) -> Result<Response, ApiError> {
    // (1) Kniha + rola (fail-closed). Zámierne v samostatnom bloku:
    //     zámok úložne sa uvoľní SKÔR, než knižnica `undo_import` zámok
    //     zoberie sama (inak deadlock — vzor commit).
    let author = {
        let store = crate::api::lock(&st.store);
        let who = finance::caller(&store, &headers)?;
        finance::require_manager(&store, &book_id, &who.account, "import_undo")?;
        who.account
    };

    // (2) Telo: identita dávky. Prázdne/nezmyselné telo je chyba dopytu
    //     s menovitým kódom — nie 404, lebo kniha existovať môže.
    let batch = body.get("batch_id").and_then(Value::as_str).ok_or_else(|| {
        ApiError::coded(
            StatusCode::BAD_REQUEST,
            "telo musi obsahovat retazec batch_id (UUID davky z odpovede import/commit)",
            "import_undo_batch_required",
        )
    })?;

    // (3) Limity modulu (rovnaký zdroj ako REST submit / commit).
    let limits = {
        let store = crate::api::lock(&st.store);
        st.modules.limits(&store, finance::FIN_ID)
    };

    // (4) UNDO — celá business logika je v knižnici WI 300: jedna
    //     transakcia, guard pred appendom, idempotencia cez deterministické
    //     `op_id` + `fin_applied_op`, rollback pri akejkoľvek chybe.
    let outcome =
        finance::mmex_import::undo_import(&st.store, &limits, &author, &book_id, batch)
            .map_err(undo_error)?;

    // (5) Štruktúrovaná odpoveď: počty + ciele v poradí aplikácie
    //     (dôkaz idempotencie sa meria na počtoch, nie na tvrdeniach).
    let targets: Vec<Value> = outcome
        .targets
        .iter()
        .map(|(t, id)| json!({ "target_type": t, "target_id": id }))
        .collect();
    Ok(Json(json!({
        "book_id": book_id,
        "batch": batch,
        "compensated": outcome.compensated,
        "skipped_already_applied": outcome.skipped_already_applied,
        "targets": targets,
    }))
    .into_response())
}
