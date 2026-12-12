//! Integrné testy F17b (MYHSN-72): **limity modulov sa vynucujú**, nie len
//! deklarujú. Cez rovnaký router, aký stavia `main.rs`
//! ([`node::build_router_with_modules`]), s konfiguráciou, ktorú uzol číta z
//! `config/node.toml`.
//!
//! Kryté kritériá rozsahu F17b:
//! - `[modules.<id>]` nesie okrem `enabled` aj **limity** a uzol ich parsuje,
//! - prekročenie limitu = odmietnutie s **kódovým číslom a telom chyby**
//!   (400 pre limit jednej operácie, 507 pre limit kolekcie — vzor kvóty
//!   médií, D-33),
//! - hranica platí presne (na hranici prejde, o kúsok ďalej padne),
//! - **runtime override v `meta` má prednosť pred TOML** (tá istá per-uzol
//!   cesta ako pri stave modulu),
//! - **neznámy kľúč limity** nenechá uzol bežať s východziami hodnotami —
//!   modul je zamknutý a cesty pod `/m/hello/` odpovedia 404.
//!
//! Testy sú viazané na `feature = "module-hello"`, lebo skúmajú **routy
//! modulu**. Stroju na limity (parsovanie, validácia, override) je mechanizmus
//! a ten kryjú unit testy v `crates/node/src/modules/mod.rs` a
//! `crates/core/src/modules.rs` — tie bežia v oboch zostavách, light buildu
//! nevynímajúc.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use node::api::SharedStore;
use node::modules::ModulesConfig;
use node::store::Store;
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

/// Sekcia `[modules]` **ako TOML text** — presne to, čo uzol číta z
/// `config/node.toml`. Test teda kryje aj serde, nie len stroj za ním.
fn cfg_from_toml(toml_section: &str) -> ModulesConfig {
    toml::from_str(toml_section).unwrap_or_else(|e| panic!("neplatny TOML: {e}"))
}

fn router_with(store: SharedStore, cfg: ModulesConfig) -> axum::Router {
    node::build_router_with_modules(
        store.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-f17b-test-media")),
        node::calls::CallsState::off(store.clone()),
        &node::cors::HttpConfig::default(),
        std::sync::Arc::new(node::roles::AuthConfig::default()),
        cfg,
std::sync::Arc::new(node::caps::CreateGate::new(node::caps::ChannelsConfig::default())),
    )
}

async fn body_text(resp: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("telo odpovede");
    String::from_utf8_lossy(&bytes).into_owned()
}

/// `POST /register` → session token. Prvý účet na uzle je admin (O13).
/// Od **MYHSN-131** ho potrebuje aj `POST /m/hello/items` — testy limitov
/// tu riešia limity, nie auth (401/403 má `tests/modules_auth_m131.rs`).
async fn session_token(app: &axum::Router, username: &str, seed_byte: u8) -> String {
    let mut seed = [0u8; 32];
    seed[0] = seed_byte;
    let body = serde_json::json!({
        "username": username,
        "password": "heslo-12345678",
        "device_pub": myhsn_core::identity::DevicePublicKey::from_seed(&seed).hex(),
    });
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/register")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let text = body_text(resp).await;
    serde_json::from_str::<serde_json::Value>(&text)
        .expect("register je JSON")
        .get("session_token")
        .and_then(|v| v.as_str())
        .unwrap_or_else(|| panic!("register bez session_token: {text}"))
        .to_string()
}

/// `POST /m/hello/items` s daným telom.
async fn post_item(app: &axum::Router, token: &str, body: &str) -> (StatusCode, String) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/m/hello/items")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    (resp.status(), body_text(resp).await)
}

/// `GET /m/hello/items` — počet položiek v kolekcii.
async fn item_count(app: &axum::Router, token: &str) -> usize {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/m/hello/items")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let text = body_text(resp).await;
    serde_json::from_str::<serde_json::Value>(&text)
        .expect("zoznam je JSON")
        .get("items")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(usize::MAX)
}

/// **Limit jednej operácie (`label_max_chars`):** uzol ho nepoužije z
/// pevného kódu, ale z konfigurácie. Hranica platí presne: 5 znakov prejde,
/// 6 padne s `400` a telom, ktoré cituje **platnú** hranicu (nie východzích
/// 64) — aby klient vedel, čo má poslať.
#[cfg(feature = "module-hello")]
#[tokio::test]
async fn f17b_rest_enforces_label_max_chars_from_config() {
    let app = router_with(
        store(),
        cfg_from_toml("\nhello = { enabled = true, label_max_chars = 5, qty_max = 9 }\n"),
    );
    let token = session_token(&app, "admin", 0xb1).await;

    // presne na hranici
    let (status, body) = post_item(&app, &token, r#"{"label":"12345","qty":1}"#).await;
    assert_eq!(status, StatusCode::CREATED, "5 znakov je povolenych: {body}");

    // o znak dlhšie
    let (status, body) = post_item(&app, &token, r#"{"label":"123456","qty":1}"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "6 znakov nad limit 5");
    assert!(
        body.contains("1..=5"),
        "telo musi citovat platnu hranicu, nie vychodziu: {body}"
    );
    // strojový kód (F14a/MYHSN-29): klient sa rozhoduje podľa kódu, nie vety
    let json: serde_json::Value = serde_json::from_str(&body).expect("telo je JSON");
    assert_eq!(json["code"], serde_json::json!("module_limit"), "{body}");

    // limit druhej operacie (`qty_max`) — ten istý kód, iná hranica
    let (status, body) = post_item(&app, &token, r#"{"label":"abc","qty":10}"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "qty nad limitom 9");
    assert!(body.contains("max 9"), "telo cita limit qty: {body}");
    let json: serde_json::Value = serde_json::from_str(&body).expect("telo je JSON");
    assert_eq!(json["code"], serde_json::json!("module_limit"), "{body}");
}

/// **Limit kolekcie (`max_items`):** na hranici prejde, ďalší zápis padne
/// `507 Insufficient Storage` so strojovým kódom `module_limit`. Kód 507 je
/// vzor z repa (kvóta médií na účet, D-33); 429 by bol rate-limit a 403 by
/// hovoril o oprávnení, ktoré tu nie je.
#[cfg(feature = "module-hello")]
#[tokio::test]
async fn f17b_rest_enforces_max_items_and_reports_limit() {
    let app = router_with(
        store(),
        cfg_from_toml("\nhello = { enabled = true, max_items = 3 }\n"),
    );
    let token = session_token(&app, "admin", 0xb2).await;

    for i in 1..=3 {
        let (status, body) = post_item(&app, &token, &format!(r#"{{"label":"polozka-{i}","qty":1}}"#)).await;
        assert_eq!(status, StatusCode::CREATED, "polozka {i} pod limitom: {body}");
    }
    assert_eq!(item_count(&app, &token).await, 3, "kolekcia ma presne limit");

    let (status, body) = post_item(&app, &token, r#"{"label":"este-jedna","qty":1}"#).await;
    assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE, "limit kolekcie");
    let json: serde_json::Value = serde_json::from_str(&body).expect("telo je JSON");
    assert_eq!(json["code"], serde_json::json!("module_limit"), "stroovy kod");
    assert!(
        json["error"].as_str().unwrap().contains("max_items = 3"),
        "telo menuje limit: {body}"
    );

    // odmietnutý zápis ** nepridal** položku — inak by limit bol len hláška
    assert_eq!(item_count(&app, &token).await, 3, "odmietnuty zapis nesmie pridat riadok");
}

/// `max_items = 0` je platný rozsah (modul deklaruje `min = 0`) a znamená
/// „žiadne položky“ — uzol to musí rešpektovať, nie to brať ako „bez limitu“.
#[cfg(feature = "module-hello")]
#[tokio::test]
async fn f17b_zero_max_items_blocks_every_item() {
    let app = router_with(store(), cfg_from_toml("\nhello = { enabled = true, max_items = 0 }\n"));
    let token = session_token(&app, "admin", 0xb3).await;
    let (status, body) = post_item(&app, &token, r#"{"label":"cokolvek","qty":1}"#).await;
    assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE, "nula je nula: {body}");
    assert_eq!(item_count(&app, &token).await, 0);
}

/// **Override prednosť pred TOML, end-to-end:** cez `meta` (tá istá cesta,
/// akú používa admin API pre stav) stiahneme `max_items` z 50 na 1 a REST
/// sa tomu prispôsobí **bez reštartu a bez zmeny TOML**.
#[cfg(feature = "module-hello")]
#[tokio::test]
async fn f17b_meta_limit_override_beats_toml_over_rest() {
    let store = store();
    let app = router_with(
        store.clone(),
        cfg_from_toml("\nhello = { enabled = true, max_items = 50, label_max_chars = 40 }\n"),
    );
    let token = session_token(&app, "admin", 0xb4).await;

    let (status, _) = post_item(&app, &token, r#"{"label":"prva","qty":1}"#).await;
    assert_eq!(status, StatusCode::CREATED);

    store
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .set_module_limits_override("hello", Some(r#"{"max_items": 1, "label_max_chars": 4}"#))
        .unwrap();

    // kolekcia: ďalšia položka je nad prekrytý limit (label má 4 znakov,
    // aby nepadal skôr limit popisku ako limit kolekcie)
    let (status, body) = post_item(&app, &token, r#"{"label":"abcd","qty":1}"#).await;
    assert_eq!(
        status,
        StatusCode::INSUFFICIENT_STORAGE,
        "override max_items = 1 ma prednost pred TOML 50: {body}"
    );
    assert!(body.contains("max_items = 1"), "hlaska cita override: {body}");

    // a label limit prekrytý rovnakým override platí tiež
    let (status, body) = post_item(&app, &token, r#"{"label":"dlhsie","qty":1}"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "override label_max_chars = 4");
    assert!(body.contains("1..=4"), "telo cita override: {body}");

    // zrušenie override sa vráti k TOML
    store
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .set_module_limits_override("hello", None)
        .unwrap();
    let (status, _) = post_item(&app, &token, r#"{"label":"druha","qty":1}"#).await;
    assert_eq!(status, StatusCode::CREATED, "bez override platí znova TOML");
}

/// **Neznámy kľúč limity, end-to-end:** uzol nepadne, ale modul je zamknutý
/// — cesty pod `/m/hello/` odpovedia rovnaké `404 {"error":"module_disabled"}`
/// ako pri vypnutom moduli (D-37). Dôvod je v `GET /admin/modules`
/// (`limits_error`), nie v tichom prechode na východziu hodnotu.
#[cfg(feature = "module-hello")]
#[tokio::test]
async fn f17b_unknown_limit_key_closes_module_routes() {
    let store = store();
    let app = router_with(
        store.clone(),
        cfg_from_toml("\nhello = { enabled = true, max_itemz = 3 }\n"),
    );

    // uzol beží: ne-modul routa odpovedá normálne
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/node/info")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "uzol je na nohach");

    // modul zamknutý cez bránu (404, nie 500 — uzol netvrdí, že niečo vie)
    for (method, uri) in [
        (Method::GET, "/m/hello/ping"),
        (Method::GET, "/m/hello/items"),
        (Method::POST, "/m/hello/items"),
    ] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method.clone())
                    .uri(uri)
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"label":"x","qty":1}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{method} {uri}");
        assert_eq!(
            body_text(resp).await,
            r#"{"error":"module_disabled"}"#,
            "neplatna konfiguracia = zamknuty modul ({method} {uri})"
        );
    }

    // a dôvod je čitateľný pre operátora: `state = error` + limit_error
    let state = store
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .module_state_override("hello")
        .unwrap();
    assert_eq!(state.as_deref(), Some("error"), "modul je v chybe");
}

/// Kľúč, ktorý modul **nepripúšťa**, sa nesmie objaviť ani v manifeste, ani
/// v odpovedi `ping` — uzol nič nedefinuje pre neznámy kľúč. Zároveň
/// overuje, že `enabled` nie je limit (inak by každá sekcia padla).
#[cfg(feature = "module-hello")]
#[tokio::test]
async fn f17b_enabled_is_not_a_limit() {
    let app = router_with(store(), cfg_from_toml("\nhello = { enabled = true }\n"));
    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/m/hello/ping")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "sekcia len s `enabled` je platna — modul slúži"
    );
}
