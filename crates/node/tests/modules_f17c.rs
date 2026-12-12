//! **MYHSN-72 (admin endpoint limitov):** `POST /admin/modules/{id}/limits`
//! na úrovni **skutočného routera** (`build_router_with_modules_state`),
//! teda s axum routingom, serde telom a CORS vrstvou — nie s priamym
//! volaním handleru.
//!
//! Prečo vlastný testovací modul a nie `hello`: endpoint je mechanizmus
//! uzla, nie súčasť modulu `hello`. `build_router_with_modules` stavia
//! register z cargo features, takže v **light builde**
//! (`--no-default-features`) by `hello` neexistoval a test by sa vôbec
//! nespustil. `build_router_with_modules_state` berie register explicitne,
//! takže tieto testy bežia v **oboch** buildoch. Testy, ktoré potrebujú
//! skutočné vynucovanie limitu na routách modulu (`/m/hello/items`), sú
//! `#[cfg(feature = "module-hello")]` — tam už nejde o logiku endpointu,
//! ale o konkrétny modul.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::modules::{Module, ModuleId, ModuleLimits, ModuleMigration, ModuleName, ModuleOpError};
use myhsn_core::record::Envelope;
use node::api::SharedStore;
use node::calls::CallsState;
use node::cors::HttpConfig;
use node::modules::{ModuleRegistry, ModulesConfig, ModulesState};
use node::roles::AuthConfig;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::Arc;
use tower::ServiceExt; // oneshot

// --- testovací modul s limitami ------------------------------------------

/// `limtest`: `max_items` (default 5, 0..=100), `label_max_chars`
/// (default 8, 1..=64). Rôzne rozsahy zámerne — chyba mimo rozsahu musí
/// v odpovedi ukázať konkrétny rozsah toho ktorého kľúča.
static LIMTEST: LimTestModule = LimTestModule;

#[derive(Default)]
struct LimTestModule;

impl Module for LimTestModule {
    fn id(&self) -> ModuleId {
        "limtest"
    }
    fn version(&self) -> i64 {
        1
    }
    fn api_version(&self) -> &'static str {
        "1"
    }
    fn min_client(&self) -> &'static str {
        "0.0.0"
    }
    fn name_i18n(&self) -> ModuleName {
        ModuleName {
            sk: "Test limitov",
            en: "Limits test",
            de: "Grenztest",
        }
    }
    fn migrations(&self) -> Vec<ModuleMigration> {
        Vec::new()
    }
    fn ws_kinds(&self) -> Vec<u8> {
        Vec::new()
    }
    fn limits(&self) -> Vec<myhsn_core::modules::LimitSpec> {
        vec![
            myhsn_core::modules::LimitSpec {
                key: "max_items",
                default: 5,
                min: 0,
                max: 100,
            },
            myhsn_core::modules::LimitSpec {
                key: "label_max_chars",
                default: 8,
                min: 1,
                max: 64,
            },
        ]
    }
    fn validate_op(&self, _env: &Envelope, _limits: &ModuleLimits) -> Result<(), ModuleOpError> {
        Ok(())
    }
}

// --- helpery --------------------------------------------------------------

fn store() -> SharedStore {
    Arc::new(std::sync::Mutex::new(Store::open_in_memory().unwrap()))
}

/// Router s explicitným registrom — **tá istá** zostava, akú používa uzol
/// (`build_router_with_modules_state` je stavebník produkčnej cesty).
fn router_with(store: &SharedStore, registry: Vec<&'static dyn Module>) -> Router {
    node::build_router_with_modules_state(
        store.clone(),
        node::media::MediaRuntime::with_dir(
            std::env::temp_dir().join("myhsn-f17c-test-media"),
        ),
        CallsState::off(store.clone()),
        &HttpConfig::default(),
        Arc::new(AuthConfig::default()),
        ModulesState::new(ModuleRegistry::with_modules(registry), ModulesConfig::default()),
std::sync::Arc::new(node::caps::CreateGate::new(node::caps::ChannelsConfig::default())),
    )
}

async fn body_json(resp: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

/// `POST /register` cez router — prvý účet je admin (O13), takže token z
/// odpovede je admin token. Argon2 v registre platíme raz na test.
async fn register(app: &Router, username: &str, seed_byte: u8) -> (StatusCode, Value, String) {
    let mut seed = [0u8; 32];
    seed[0] = seed_byte;
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/register")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "username": username,
                        "password": "heslo-12345678",
                        "device_pub": DevicePublicKey::from_seed(&seed).hex(),
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let json = body_json(resp).await;
    let token = json["session_token"]
        .as_str()
        .unwrap_or_else(|| panic!("register bez tokena: {json}"))
        .to_string();
    (status, json, token)
}

async fn post_limits(
    app: &Router,
    token: Option<&str>,
    id: &str,
    body: &str,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri(format!("/admin/modules/{id}/limits"))
        .header("content-type", "application/json");
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    let resp = app.clone().oneshot(builder.body(Body::from(body.to_string())).unwrap()).await.unwrap();
    let status = resp.status();
    (status, body_json(resp).await)
}

async fn get_json(app: &Router, uri: &str, token: Option<&str>) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(Method::GET).uri(uri);
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    let resp = app.clone().oneshot(builder.body(Body::empty()).unwrap()).await.unwrap();
    let status = resp.status();
    (status, body_json(resp).await)
}

// --- testy ----------------------------------------------------------------

/// **DoD (2):** routa je napojená a autorizovaná: bez tokenu `401`,
/// ne-admin `403 admin_required`, admin `200` so strojovým výsledkom.
#[tokio::test]
async fn f17c_router_limits_endpoint_is_admin_only() {
    let store = store();
    let app = router_with(&store, vec![&LIMTEST]);
    let (_, reg_json, admin_token) = register(&app, "admin", 0xa1).await;
    assert_eq!(reg_json["role"], json!("admin"), "prvý účet je admin");
    let (_, _, user_token) = register(&app, "uci", 0xa2).await;

    let (status, json) = post_limits(&app, None, "limtest", r#"{"limits":{"max_items":2}}"#).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{json}");

    let (status, json) =
        post_limits(&app, Some(&user_token), "limtest", r#"{"limits":{"max_items":2}}"#).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{json}");
    assert_eq!(json["code"], json!("admin_required"));

    let (status, json) = post_limits(&app, Some(&admin_token), "limtest", r#"{"limits":{"max_items":2}}"#).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["action"], json!("limits"));
    assert_eq!(json["limits"]["max_items"], json!(2));
    assert_eq!(json["changed"]["max_items"], json!({"from": 5, "to": 2}));
    assert!(json["audit_hash"].as_str().is_some(), "200 musí vrátiť hash auditu");
}

/// **DoD (3):** audit existuje, je čitateľný `GET /records/<hash>` a nesie
/// predtým/potom. **DoD (7):** `GET /admin/modules` ukáže novú hodnotu.
#[tokio::test]
async fn f17c_router_audit_is_readable_and_diagnostics_show_new_value() {
    let store = store();
    let app = router_with(&store, vec![&LIMTEST]);
    let (_, _, admin_token) = register(&app, "admin", 0xa3).await;

    let (_, written) =
        post_limits(&app, Some(&admin_token), "limtest", r#"{"limits":{"max_items":42}}"#).await;
    let hash = written["audit_hash"].as_str().unwrap().to_string();

    // audit cez surový log — operátor musí vidieť diff bez prístupu do DB
    let (status, rec) = get_json(&app, &format!("/records/{hash}"), Some(&admin_token)).await;
    assert_eq!(status, StatusCode::OK, "{rec}");
    assert_eq!(rec["kind"], json!("module_change"));
    assert_eq!(rec["content"]["action"], json!("limits"));
    assert_eq!(rec["content"]["module"], json!("limtest"));
    assert_eq!(rec["content"]["detail"]["changed"]["max_items"], json!({"from": 5, "to": 42}));
    assert_ne!(
        rec["author_hex"],
        json!("0000000000000000000000000000000000000000000000000000000000000000"),
        "audit podpísal uzol a nesie admina"
    );

    // diagnostika F17b: GET /admin/modules ukáže novú hodnotu bez reštarta
    let (status, list) = get_json(&app, "/admin/modules", Some(&admin_token)).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let m = &list["modules"].as_array().unwrap()[0];
    assert_eq!(m["id"], json!("limtest"));
    assert_eq!(m["limits"]["max_items"], json!(42));
    assert_eq!(m["limits_error"], Value::Null);
}

/// **DoD (2):** neznámy kľúč = `400` s povolenými kľúčmi a **žiadny audit**
/// ani zmena — uzol sa nesmie vlastným preklepom zamknúť.
#[tokio::test]
async fn f17c_router_bad_limit_writes_nothing_and_keeps_module_running() {
    let store = store();
    let app = router_with(&store, vec![&LIMTEST]);
    let (_, _, admin_token) = register(&app, "admin", 0xa4).await;

    for bad in [
        r#"{"limits":{"max_itemz":1}}"#,
        r#"{"limits":{"max_items":101}}"#,
        r#"{"limits":{"label_max_chars":"tri"}}"#,
    ] {
        let (status, json) = post_limits(&app, Some(&admin_token), "limtest", bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad} -> {json}");
        assert_eq!(json["code"], json!("limits_invalid"));
    }

    // žiadny audit (druh 13) nevznikol
    let audits = {
        let mut s = store.lock().unwrap();
        s.module_conn()
            .query_row("SELECT COUNT(1) FROM records WHERE kind = 13", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    assert_eq!(audits, 0, "neplatny zasah nesmie napisat audit");

    // modul beží a má stále default — žiadne self-inflicted zamknutie
    let (status, list) = get_json(&app, "/admin/modules", Some(&admin_token)).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let m = &list["modules"].as_array().unwrap()[0];
    assert_eq!(m["state"], json!("enabled"), "modul nesmie byt zamknuty");
    assert_eq!(m["limits"]["max_items"], json!(5));
    assert_eq!(m["limits_error"], Value::Null);
}

/// **Sémantika resetu voči TOML** (nie len voči deklarovanému defaultu):
/// TOML `[modules.limtest] label_max_chars = 10`, admin stiahne na 4,
/// reset vráti **10** — teda hodnotu, ktorú nastavil operátor v
/// konfigurácii, nie default z deklarácie.
#[tokio::test]
async fn f17c_router_reset_returns_to_toml_value_not_declared_default() {
    let store = store();
    let cfg: ModulesConfig = toml::from_str("limtest = { enabled = true, label_max_chars = 10 }\n")
        .expect("toml sekcia [modules]");
    let app = node::build_router_with_modules_state(
        store.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-f17c-test-media")),
        CallsState::off(store.clone()),
        &HttpConfig::default(),
        Arc::new(AuthConfig::default()),
        ModulesState::new(ModuleRegistry::with_modules(vec![&LIMTEST]), cfg),
        std::sync::Arc::new(node::caps::CreateGate::new(node::caps::ChannelsConfig::default())),
    );
    let (_, _, admin_token) = register(&app, "admin", 0xa5).await;

    // východisko: TOML 10
    let (_, list) = get_json(&app, "/admin/modules", Some(&admin_token)).await;
    assert_eq!(list["modules"].as_array().unwrap()[0]["limits"]["label_max_chars"], json!(10));

    // admin zasiahne
    let (status, json) =
        post_limits(&app, Some(&admin_token), "limtest", r#"{"limits":{"label_max_chars":4}}"#).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["changed"]["label_max_chars"], json!({"from": 10, "to": 4}));

    // reset → späť na TOML hodnotu 10, nie na deklarovaný default 8
    let (status, json) =
        post_limits(&app, Some(&admin_token), "limtest", r#"{"reset":["label_max_chars"]}"#).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["limits"]["label_max_chars"], json!(10), "reset vrati TOML, nie default 8");
    assert_eq!(json["changed"]["label_max_chars"], json!({"from": 4, "to": 10}));
    assert_eq!(json["override"], Value::Null, "prazdny override = kľúč preč z meta");
}

/// **DoD (5):** účinok je živý **bez reštarta** na skutočných routách
/// modulu: rovnaký router, rovná `ModulesState`, medzi requestmi len
/// admin zásah. Vyžaduje `hello`, lebo ide o konkrétny modul a jeho
/// vynucovanie na `/m/hello/items`.
#[cfg(feature = "module-hello")]
#[tokio::test]
async fn f17c_router_limit_from_endpoint_applies_to_module_routes_without_restart() {
    let store = store();
    // jeden router, jeden `ModulesState` — žiadne opätovné zostavenie
    let app = node::build_router_with_modules(
        store.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-f17c-hello-media")),
        CallsState::off(store.clone()),
        &HttpConfig::default(),
        Arc::new(AuthConfig::default()),
        ModulesConfig::default(),
        std::sync::Arc::new(node::caps::CreateGate::new(node::caps::ChannelsConfig::default())),
    );
    let (_, _, admin_token) = register(&app, "admin", 0xa6).await;

    async fn add_item(app: &Router, token: &str, label: &str) -> (StatusCode, Value) {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/m/hello/items")
                    .header("authorization", format!("Bearer {token}"))
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "label": label, "qty": 1 }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = resp.status();
        (status, body_json(resp).await)
    }

    // **MYHSN-131:** routy modulu vyžadujú reláciu, preto test posiela token
    // admina — meria **limity**, nie auth (401/403 má `modules_auth_m131.rs`).
    let token = admin_token.clone();

    // deklarovaný default label_max_chars = 64 → 6 znakov prejde
    let (status, json) = add_item(&app, &token, "rohlik").await;
    assert_eq!(status, StatusCode::CREATED, "{json}");

    // admin stiahne limit na 4 — bez reštarta, bez zmeny konfigurácie
    let (status, json) =
        post_limits(&app, Some(&admin_token), "hello", r#"{"limits":{"label_max_chars":4}}"#).await;
    assert_eq!(status, StatusCode::OK, "{json}");

    // tá istá routa a tá istá binárka: 6 znakov už neprejde
    let (status, json) = add_item(&app, &token, "rohlik").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{json}");
    assert_eq!(json["code"], json!("module_limit"));
    assert!(json["error"].as_str().unwrap().contains("1..=4"), "hláška ukáže nový rozsah");

    // reset na default → 6 znakov zase prejde (živé na oboch stranách)
    let (status, json) =
        post_limits(&app, Some(&admin_token), "hello", r#"{"reset":["label_max_chars"]}"#).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    let (status, json) = add_item(&app, &token, "rohlik").await;
    assert_eq!(status, StatusCode::CREATED, "po rese sa limit vrátil: {json}");
}

/// **DoD (7):** limity **nesú** do manifestu `/node/info` (D-36 drží polia
/// manifestu stabilné). Diagnostika limitov patrí do `GET /admin/modules`.
#[cfg(feature = "module-hello")]
#[tokio::test]
async fn f17c_router_node_info_manifest_has_no_limits() {
    let store = store();
    let app = node::build_router_with_modules(
        store.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-f17c-info-media")),
        CallsState::off(store.clone()),
        &HttpConfig::default(),
        Arc::new(AuthConfig::default()),
        ModulesConfig::default(),
        std::sync::Arc::new(node::caps::CreateGate::new(node::caps::ChannelsConfig::default())),
    );
    let (_, _, admin_token) = register(&app, "admin", 0xa7).await;

    let (status, json) = post_limits(&app, Some(&admin_token), "hello", r#"{"limits":{"max_items":3}}"#).await;
    assert_eq!(status, StatusCode::OK, "{json}");

    let (status, info) = get_json(&app, "/node/info", None).await;
    assert_eq!(status, StatusCode::OK, "{info}");
    let entry = info["modules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == json!("hello"))
        .expect("hello v manifeste");
    assert!(entry.get("limits").is_none(), "manifest nesmie obsahovat limity (D-36)");
    assert!(entry.get("limits_error").is_none(), "ani limits_error do manifestu nepatri");
}
