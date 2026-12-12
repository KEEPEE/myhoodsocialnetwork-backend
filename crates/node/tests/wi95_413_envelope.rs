//! **WI 95 (MYHSN-91) follow-up — druhá polovica vety karty:**
//! „Každá 413 v API (všetky routy) ide do našej obálky s kódom
//! `payload_too_large` a s `limit_bytes`.“
//!
//! `!39` (head `3468974`) kódoval len stráž `MAX_ARCHIVE_BYTES` v handleri
//! (dráha `archive_id`). Druhá 413 prichádza z **limitnej vrstvy** — axum
//! odmietne telo nad stropom skôr, než handler vôbec začne, a jeho
//! rejection bol plain-text bez strojového kódu. Tento súbor dokazuje
//! testom (nie komentárom):
//! 1. 413 limitnej vrstvy na **globálnej** routě je coded a `limit_bytes`
//!    sa rovná globálnej konštante;
//! 2. platí to aj na **routě s vlastným stropom** (`route_body_limit`) —
//!    tam obálka hlási vlastný strop, nie globálne číslo;
//! 3. telá **pod** stropom sa správajú normálne (strop sa tým, že je
//!    coded, neznižuje);
//! 4. strop je **konštanta** a realita mainu je 2 MiB, nie ~1 MiB z karty.
//!
//! Testy viažú na `GLOBAL_BODY_LIMIT_BYTES`, nie na číslo z karty —
//! hranica sa meria na +1 bajt, takže konštanta je zviazaná so
//! skutočným správaním axumu.

use axum::body::Body;
use axum::extract::Json;
use axum::http::{Method, Request, StatusCode};
use axum::routing::post;
use axum::Router;
use node::api::{
    payload_too_large_envelope, route_body_limit, SharedStore, GLOBAL_BODY_LIMIT_BYTES,
};
use node::store::Store;
use serde_json::Value;
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

/// Presne ten router, aký spúšťa uzol (`build_router` →
/// `build_router_with_modules_state`), teda vrátane obálkovej vrstvy WI 95.
fn router() -> axum::Router {
    node::build_router(
        store(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi95-envelope-media")),
    )
}

/// Surové volanie: status + **bajty** tela. Pred WI 95 bola 413 z limitnej
/// vrstvy plain-text, test preto nesmie predpokladať JSON hneď pri vstupe.
async fn call_raw(app: &axum::Router, uri: &str, body: Vec<u8>) -> (StatusCode, Vec<u8>) {
    let req = Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(body))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 32 * 1024 * 1024)
        .await
        .unwrap()
        .to_vec();
    (status, bytes)
}

/// **Veta 1:** 413 limitnej vrstvy na globálnej routě (`POST /login`) je
/// coded obálka a `limit_bytes` je globálny strop.
#[tokio::test]
async fn wi95_layer_413_on_global_route_is_coded_with_global_limit() {
    let app = router();
    let (status, bytes) = call_raw(&app, "/login", vec![b'x'; GLOBAL_BODY_LIMIT_BYTES + 4096]).await;
    let text = String::from_utf8_lossy(&bytes).to_string();
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "nad stropom: {text}");
    let v: Value = serde_json::from_slice(&bytes).expect("413 musí byť JSON obálka (WI 95 b3)");
    assert_eq!(
        v["code"].as_str().unwrap_or(""),
        "payload_too_large",
        "meno kódu v obálke: {text}"
    );
    assert_eq!(
        v["limit_bytes"].as_u64(),
        Some(GLOBAL_BODY_LIMIT_BYTES as u64),
        "limit_bytes = platný (globálny) strop: {text}"
    );
}

/// **Veta 1 + 4 (hranica konštanty):** jeden bajt nad konštantou je 413 a
/// obálka hlási tú istú konštantu. Test tým púta konštantu na realitu
/// axumu — nie na odhad z karty (~1 MiB).
#[tokio::test]
async fn wi95_one_byte_over_global_constant_is_coded_with_same_limit() {
    let app = router();
    let (status, bytes) = call_raw(&app, "/login", vec![b'x'; GLOBAL_BODY_LIMIT_BYTES + 1]).await;
    let text = String::from_utf8_lossy(&bytes).to_string();
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "+1 B nad stropom: {text}");
    let v: Value = serde_json::from_slice(&bytes).expect("413 musí byť JSON obálka (WI 95 b3)");
    assert_eq!(v["code"].as_str().unwrap_or(""), "payload_too_large", "{text}");
    assert_eq!(
        v["limit_bytes"].as_u64(),
        Some(GLOBAL_BODY_LIMIT_BYTES as u64),
        "+1 B: limit_bytes musí ostať konštanta: {text}"
    );
}

/// **Veta 3:** telo **pod** stropom sa správa normálne — limitná vrstva ho
/// prepustí handlerovi. Dôkaz: `POST /login` s 1 bajtom nad polovicou
/// stropu nie je 413 (handler odpovie vlastnou chybou prihlásenia).
/// Test chytá mutáciu, ktorá by strop pri zavedení obálky znížila.
#[tokio::test]
async fn wi95_body_under_global_limit_is_not_413() {
    let app = router();
    let (status, bytes) = call_raw(&app, "/login", vec![b'x'; GLOBAL_BODY_LIMIT_BYTES - 4096]).await;
    let text = String::from_utf8_lossy(&bytes).to_string();
    assert_ne!(
        status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "telo pod stropom nesmie dostať 413 od vrstvy: {text}"
    );
}

/// **Veta 3 (presná hranica):** telo presne vo veľkosti konštanty ešte
/// prechádza (axum odmieta až nad stropom) — teda obálka nezaviedla
/// prísnejší strop, než main mal.
#[tokio::test]
async fn wi95_body_exactly_at_global_limit_reaches_handler() {
    let app = router();
    let (status, bytes) = call_raw(&app, "/login", vec![b'x'; GLOBAL_BODY_LIMIT_BYTES]).await;
    let text = String::from_utf8_lossy(&bytes).to_string();
    assert_ne!(
        status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "presne strop = ešte prepustené handlerovi: {text}"
    );
}

/// **Veta 2:** mechanizmus nie je hack pre jednu routu. Sintetická routa s
/// **vlastným** stropom (`route_body_limit`) dostane obálku so svojím
/// stropom — globálne číslo by tu bolo klamstvo.
async fn echo(Json(v): Json<Value>) -> String {
    v.to_string()
}

#[tokio::test]
async fn wi95_route_with_own_limit_reports_own_limit_bytes() {
    const OWN_LIMIT: usize = 64 * 1024;
    let app = Router::new()
        .route("/own", post(echo))
        // Poradie: posledná `.layer()` = najvrchnejšia. Obálka je nad
        // limitnou vrstvou, preto vidí 413 aj report, ktorý
        // `route_body_limit` prepíše na vlastný strop.
        .layer(axum::middleware::from_fn_with_state(OWN_LIMIT, route_body_limit))
        .layer(axum::middleware::from_fn(payload_too_large_envelope));

    let (status, bytes) = call_raw(&app, "/own", vec![b'x'; OWN_LIMIT + 1]).await;
    let text = String::from_utf8_lossy(&bytes).to_string();
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "nad vlastným stropom: {text}");
    let v: Value = serde_json::from_slice(&bytes).expect("413 musí byť JSON obálka (WI 95 b3)");
    assert_eq!(v["code"].as_str().unwrap_or(""), "payload_too_large", "{text}");
    assert_eq!(
        v["limit_bytes"].as_u64(),
        Some(OWN_LIMIT as u64),
        "routa s vlastným strope hlási VLASTNÝ strop, nie globálny: {text}"
    );

    // pod vlastným stropom → handler beží (žiadne 413)
    let body = format!("{{\"d\":\"{}\"}}", "a".repeat(OWN_LIMIT - 16));
    let (status, bytes) = call_raw(&app, "/own", body.into_bytes()).await;
    let text = String::from_utf8_lossy(&bytes).to_string();
    assert_eq!(status, StatusCode::OK, "telo pod stropom má dôjsť k handlerovi: {text}");
}

/// **Veta 4:** globálny strop je konštanta modulu a jej hodnota je realita
/// mainu (axum default 2 MiB), nie ~1 MiB, ktoré píše karta WI 95.
#[test]
fn wi95_global_limit_is_constant_not_card_number() {
    assert_eq!(
        GLOBAL_BODY_LIMIT_BYTES,
        2 * 1024 * 1024,
        "realita mainu = axum default 2 MiB (karta píše ~1 MiB — test viaže na konštantu)"
    );
    // hranicové testy vyššie (+1 B → 413, presne strop → prepustené) pútnu
    // konštantu na skutočné správanie vrstvy; táto stráž drží jej zmysel.
    const _: () = assert!(GLOBAL_BODY_LIMIT_BYTES > 0, "strop musí byť kladný");
}
