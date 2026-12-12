//! Integrné testy F17a (MYHSN-71): mechanizmus modulov uzla na **rovnakom
//! routeri, aký stavia `main.rs`** ([`node::build_router_with_modules`]).
//!
//! Kritériá DoD, ktoré tento súbor dokazuje:
//! - **(b)** vypnutý modul → REST `404 {"error":"module_disabled"}` na
//!   **každej** ceste pod `/m/` (rozhodnutie D-37: 404, nie 403/444/503),
//! - **(e)** test, ktorý routy pod `/m/` **vymenúva** zo zoznamu modulu
//!   (`hello::ROUTES`) — nie z toho, čo napadlo autora testu;
//! - **(e)** light build (`--no-default-features`) routy `/m/hello/*`
//!   neobsahuje — nie sú zakázané, oni **neexistujú**,
//! - **(c)** `GET /node/info` nesie `modules` vrátane `state` a `min_client`.
//!
//! WS časť (brána pred `alloc_seq`, `ModuleUpdate`) je v
//! `crates/node/tests/ws_sync.rs`, admin API a audit v unit testoch `api.rs`.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use node::api::SharedStore;
use node::store::Store;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

/// Router uzla s konkrétnou sekciou `[modules]` — presne to, čo dostane uzol
/// z `config/node.toml`.
fn router_with(store: SharedStore, cfg: node::modules::ModulesConfig) -> axum::Router {
    node::build_router_with_modules(
        store.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-f17a-test-media")),
        node::calls::CallsState::off(store.clone()),
        &node::cors::HttpConfig::default(),
        std::sync::Arc::new(node::roles::AuthConfig::default()),
        cfg,
std::sync::Arc::new(node::caps::CreateGate::new(node::caps::ChannelsConfig::default())),
    )
}

/// `[modules] hello = { enabled = false }` — trvalý default vypnutý.
#[cfg_attr(not(feature = "module-hello"), allow(dead_code))]
fn cfg_hello_disabled() -> node::modules::ModulesConfig {
    let mut map = HashMap::new();
    map.insert(
        "hello".to_string(),
        node::modules::ModuleEntry {
            enabled: false,
            limits: HashMap::new(),
        },
    );
    node::modules::ModulesConfig(map)
}

async fn body_text(resp: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("telo odpovede");
    String::from_utf8_lossy(&bytes).into_owned()
}

/// **Kritérium DoD (b) + (e):** vypnutý modul → každá routa, ktorú modul
/// deklaruje v `hello::ROUTES`, odpovie `404 {"error":"module_disabled"}`.
/// Zoznam rout berieme **z modulu**, nie zo zoznamu testu: router stavia
/// routy z toho istého zdroja, takže routa, na ktorú autor zabudne, sa
/// nedostane ani sem (D-37).
#[cfg(feature = "module-hello")]
#[tokio::test]
async fn f17a_every_module_route_is_gated_when_disabled() {
    let app = router_with(store(), cfg_hello_disabled());
    let routes = node::modules::hello::ROUTES;
    assert!(
        !routes.is_empty(),
        "modul musí deklarovať svoje routy (inak tento test nič nekryje)"
    );

    for (path, method) in routes {
        let req = Request::builder()
            .method(method.clone())
            .uri(*path)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::NOT_FOUND,
            "vypnutý modul: {method} {path} musí byť 404"
        );
        assert_eq!(
            body_text(resp).await,
            r#"{"error":"module_disabled"}"#,
            "404 musí povedať module_disabled ({method} {path})"
        );
    }

    // Router odpovedá na cesty, ktoré modul **nedeklaruje**, bežným axum
    // fallbackom 404 (prázdne telo) — brána beží na routách, nie ako
    // globálny fallback. Aj tak je to 404, takže vypnutý modul neprezradí
    // nič, čo by zapnutý modul netvrdil.
    for path in ["/m/hello/neexistuje", "/m/hello/", "/m/hello/items/extra"] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri(path)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{path}");
        assert_ne!(
            body_text(resp).await,
            r#"{"error":"module_disabled"}"#,
            "{path} nie je routa modulu — odpovedá fallback, nie brána"
        );
    }

    // Brána beží **pred** dispatchom metódy: aj nepovolená metóda na
    // deklarowanej ceste dostane gate 404, nie 405 — handler sa nevolá.
    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri("/m/hello/items")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        body_text(resp).await,
        r#"{"error":"module_disabled"}"#,
        "brána je na ceste, nie v handleri (D-37)"
    );
}

/// **Kritérium DoD (e):** routy pod `/m/` sú **presne** tie, ktoré modul
/// deklaruje v `hello::ROUTES` — ani jedna navyše (routa mimo zoznam by bola
/// nechránená), ani jedna menej. Router stavia z toho istého zoznamu, takže
/// tento test chytí routu, ktorú autor zabudol deklarovať.
#[cfg(feature = "module-hello")]
#[tokio::test]
async fn f17a_module_route_table_under_m_is_exactly_what_module_declares() {
    use std::collections::BTreeSet;

    let store = store();
    // modul zapnutý — brána púšťa, takže vidíme, ktoré cesty router skutočne
    // obsluží (fallback 404 s prázdny telom = routa neexistuje)
    let app = router_with(store, node::modules::ModulesConfig::default());

    // kandidáti: deklarované cesty + podobné, ktoré deklarované nie sú
    const CANDIDATES: &[&str] = &[
        "/m/hello",
        "/m/hello/",
        "/m/hello/ping",
        "/m/hello/items",
        "/m/hello/items/extra",
        "/m/hello/ping/extra",
        "/m/hello/secret",
        "/m/hello/admin",
    ];

    let mut answered: BTreeSet<&str> = BTreeSet::new();
    for path in CANDIDATES {
        for method in [Method::GET, Method::POST] {
            let req = Request::builder()
                .method(method.clone())
                .uri(*path)
                .header("content-type", "application/json")
                .body(Body::from(r#"{"label":"x","qty":1}"#))
                .unwrap();
            let resp = app.clone().oneshot(req).await.unwrap();
            let status = resp.status();
            let text = body_text(resp).await;
            let is_fallback = status == StatusCode::NOT_FOUND && text.is_empty();
            if !is_fallback {
                answered.insert(*path);
            }
        }
    }

    let declared: BTreeSet<&str> = node::modules::hello::ROUTES
        .iter()
        .map(|(p, _)| *p)
        .collect();
    assert_eq!(
        answered, declared,
        "routy, ktoré router pod /m/ obsluží, musia byť presne deklarované"
    );
}

/// `POST /register` → session token. Prvý účet na uzle je admin (O13).
/// Od **MYHSN-131** ho potrebujeme aj na routy modulov pod `/m/`.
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
    let json: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap())
        .unwrap();
    json["session_token"]
        .as_str()
        .expect("register musi vratit session_token")
        .to_string()
}

/// **Kritérium DoD (e):** zapnutý modul odpovedá na všetky svoje routy a
/// routy sú identické so zoznamom — teda žiadna z nich nesmie byť branou
/// zablokovaná, keď je modul zapnutý.
///
/// **MYHSN-131:** `items` od tej istej karty vyžadujú reláciu, preto test
/// registruje účet a posiela `Authorization`. `ping` zostáva bez tokenu —
/// je `Public` **len** preto, že to modul explicitne deklaruje. Vetvy 401 a
/// 403 testuje `crates/node/tests/modules_auth_m131.rs`, nie tento súbor.
#[cfg(feature = "module-hello")]
#[tokio::test]
async fn f17a_enabled_module_routes_answer() {
    let store = store();
    let app = router_with(store, node::modules::ModulesConfig::default());
    let token = session_token(&app, "admin", 0xa1).await;

    // ping — bez tokenu (explicitná deklarácia `Public`)
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/m/hello/ping")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let ping: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert_eq!(ping["pong"], serde_json::json!(true));
    assert_eq!(ping["module"], serde_json::json!("hello"));

    // POST položka → 201, potom GET ju ukáže
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/m/hello/items")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"label":"rohliky","qty":3}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let created: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert_eq!(created["label"], serde_json::json!("rohliky"));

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
    assert_eq!(resp.status(), StatusCode::OK);
    let list: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert_eq!(list["items"].as_array().unwrap().len(), 1);

    // žiadna z deklarovaných rout nesmie byť pri zapnutom module branou 404
    for (path, method) in node::modules::hello::ROUTES {
        let body = if *method == Method::POST {
            Body::from(r#"{"label":"druhy","qty":1}"#)
        } else {
            Body::empty()
        };
        let req = Request::builder()
            .method(method.clone())
            .uri(*path)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(body)
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let text = body_text(resp).await;
        assert_ne!(
            text,
            r#"{"error":"module_disabled"}"#,
            "zapnutý modul: {method} {path} nesmie dostať gate 404"
        );
        assert!(
            status == StatusCode::OK || status == StatusCode::CREATED,
            "{method} {path} → {status}"
        );
    }
}

/// **Kritérium DoD (c):** `GET /node/info` nesie `modules` — `id`, `version`,
/// `api`, `state`, `min_client`, `name` v troch jazykoch. `state` je
/// per-uzol stav: runtime vypnutie (meta override, teda admin API) sa premietne
/// okamžite, bez reštartu.
#[cfg(feature = "module-hello")]
#[tokio::test]
async fn f17a_node_info_advertises_modules_with_state_and_min_client() {
    let store = store();
    let app = router_with(store.clone(), node::modules::ModulesConfig::default());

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
    assert_eq!(resp.status(), StatusCode::OK);
    let info: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();

    let mods = info["modules"]
        .as_array()
        .expect("pole modules v /node/info");
    // F18a: manifest rastie s features — hello + finance sú v default zostave
    let expected =
        usize::from(cfg!(feature = "module-hello")) + usize::from(cfg!(feature = "module-finance"));
    assert_eq!(mods.len(), expected);
    let hello = mods
        .iter()
        .find(|m| m["id"] == serde_json::json!("hello"))
        .expect("hello v manifeste");
    assert_eq!(hello["version"], serde_json::json!(1));
    assert_eq!(hello["api"], serde_json::json!("1"));
    assert_eq!(hello["state"], serde_json::json!("enabled"));
    assert!(
        hello["min_client"].is_string(),
        "min_client je povinný signál pre UI (D-36)"
    );
    for lang in ["sk", "en", "de"] {
        assert!(
            hello["name"][lang].is_string(),
            "name.{lang} musí byť preklad"
        );
    }
    // **F18a:** Financie sú v manifeste so všetkým, čo DoD (c) vyžaduje
    #[cfg(feature = "module-finance")]
    {
        let fin = mods
            .iter()
            .find(|m| m["id"] == serde_json::json!("finance"))
            .expect("finance v manifeste");
        assert_eq!(fin["state"], serde_json::json!("enabled"));
        assert!(fin["min_client"].is_string());
        for lang in ["sk", "en", "de"] {
            assert!(
                fin["name"][lang].is_string(),
                "name.{lang} musí byť preklad"
            );
        }
    }
    // `features` je aditívne: starý klient pole ignoruje, `NODE_CAPS` sa nemení
    assert!(info["features"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!("modules")));

    // runtime vypnutie (to isté, čo urobí admin API) mení `state` v manifeste
    {
        let mut s = store.lock().unwrap_or_else(|p| p.into_inner());
        s.set_module_state_override("hello", Some("disabled")).unwrap();
    }
    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/node/info")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let info: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert_eq!(info["modules"][0]["state"], serde_json::json!("disabled"));
}

/// **Kritérium DoD (e), light build:** bez feature `module-hello` uzol routy
/// `/m/hello/*` **neobsahuje** — odpoveď je axum fallback 404, nie gate 404.
/// Test sa kompiluje a beží len v zostave `--no-default-features`; plná
/// zostava ho nekompiluje, lebo `hello` v nej je.
#[cfg(not(feature = "module-hello"))]
#[tokio::test]
async fn f17a_light_build_has_no_hello_routes_at_all() {
    let store = store();
    let app = router_with(store, node::modules::ModulesConfig::default());

    // register je prázdny — light build nevie nič o modulu hello
    // (F18a: bez oboch feature; s `module-finance` by register finance mal)
    #[cfg(not(feature = "module-finance"))]
    assert!(
        node::modules::ModuleRegistry::builtin().all().is_empty(),
        "light build nesmie registrovať žiadny modul"
    );

    for path in ["/m/hello/ping", "/m/hello/items"] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri(path)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{path} neexistuje");
        assert_ne!(
            body_text(resp).await,
            r#"{"error":"module_disabled"}"#,
            "{path} nesmie odpovedať branou modulu — routa v binárke nie je"
        );
    }

    // manifest uzla je prázdny: uzol neponúka nič, čo neobsahuje
    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/node/info")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let info: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(info["modules"], serde_json::json!([]));
}

/// Modul, ktorý binárka neobsahuje, je pre uzol neexistujúci: cesty pod
/// `/m/<ine>/` odpovedia 404 a manifest ho nikdy neukáže (D-36: uzol
/// neponúka niečo, čo nevie obslúžiť). **F18a:** príklad bol pred F18a
/// `finance` — dnes je to modul v default zostave, preto `notes` (modul,
/// ktorý v žiadnej zostave nie je).
#[tokio::test]
async fn f17a_module_absent_from_binary_is_404_and_not_advertised() {
    let store = store();
    let app = router_with(store, node::modules::ModulesConfig::default());

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/m/notes/anything")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/node/info")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let info: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(
        !info["modules"].to_string().contains("notes"),
        "manifest nesmie ponúkať modul mimo binárky"
    );
}
