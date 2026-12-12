//! **MYHSN-131:** autentizácia a oprávnenia routov pod `/m/`.
//!
//! Replikované zranenie (hlavný vector, namerané na `66f87b9`):
//! `POST /m/hello/items` bez hlavičky `Authorization` → `201` a záznam sa
//! uložil; `GET /m/hello/items` → `200`. Brána `module_gate` overovala len
//! **stav** modulu, nikdy nie identitu.
//!
//! Čo tento súbor dokazuje:
//!
//! * **401** `{"code":"auth_required"}` pri chýbajúcom, neplatnom,
//!   zle formátovanom aj zrušenom (expirovanom) tokene — pre `GET` aj `POST`,
//!   a to **rovnakým kódom** ako zvyšok API (`api.rs:2494`);
//! * **403** pri prihlásenom účte bez potrebného F14a bitu
//!   (`insufficient_perms`) a pri čakajúcom účte (`account_pending`);
//! * **201** pri prihlásenom účte s právom, so zápisom do úložne;
//! * **enumeráciu routov**: zoznam rout modulu a zoznam deklarovaných práv
//!   musia byť tá istá množica `(path, method)` — pridanie routy bez práva
//!   padne na teste, nie na prevádzke;
//! * **fail-closed**: routa, ktorú modul nedešklaruje, nie je otvorená —
//!   dostáva východzie `Authenticated`;
//! * **poradie bran**: vypnutý modul → `404` aj neprihlásenému (rozhodnutie
//!   D-36: 401 by prezradilo, že modul existuje).
//!
//! # Prečo tu je fiktívny modul `authtest`
//!
//! `hello` nepoužíva `RestRight::Perm` — nemá kanál, takže nemá čo znamená
//! „člen tohto modulu“ (to je úloha F18, Financie). Bez modulu, ktorý `Perm`
//! deklaruje, by vetva 403 bola nepotestovaná. `authtest` preto deklaruje
//! všetky štyri druhy práva a jeho routy sa mergeujú do **toho istého**
//! routeru ako routy uzla, cez **tie isté dve vrstvy v tom istom poradí**
//! ([`node::modules::module_gate`] potom [`node::modules::module_auth`]).
//! Jediný rozdiel oproti produkcii je, že routy nevznikli vnútri
//! `modules_router` (ten mergeuje len moduly z cargo features), ale nad ním.

use axum::body::Body;
use axum::extract::State;
use axum::http::{Method, Request, StatusCode};
use axum::middleware::from_fn_with_state;
use axum::routing::get;
use axum::{Json, Router};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::modules::{Module, ModuleId, ModuleLimits, ModuleMigration, ModuleName, RestRight, RestRightSpec};
use myhsn_core::record::Envelope;
use myhsn_core::roles::MANAGE_CHANNELS;
use node::api::SharedStore;
use node::calls::CallsState;
use node::cors::HttpConfig;
use node::modules::{
    module_auth, module_gate, ModuleRegistry, ModuleRouterState, ModulesConfig, ModulesState,
};
use node::roles::AuthConfig;
use node::store::Store;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use tower::ServiceExt; // oneshot

// =============================================================================
// fiktívny modul `authtest` — deklaruje všetky štyri druhy práva
// =============================================================================

/// Routy `authtest` — **jediný zdroj pravdy** pre test aj pre router, rovnako
/// ako má `hello::ROUTES` pre modul `hello`. Enumeračný test porovnáva túto
/// množicu s `rest_rights()`.
const AUTHPROBE_ROUTES: &[(&str, &str)] = &[
    ("/m/authtest/public", "GET"),
    ("/m/authtest/read", "GET"),
    ("/m/authtest/write", "POST"),
    ("/m/authtest/modonly", "POST"),
];

/// Routy `nodefault` — existujú v routeri, ale modul o nich **nič**
/// nepísal (`rest_rights()` nie je prepísaná). Presne táto situácia je
/// tá, ktorú musí mechanizmus prežiť: nová routa bez auth.
const NODEFAULT_ROUTES: &[(&str, &str)] = &[("/m/nodefault/anything", "GET")];

static AUTHPROBE: AuthProbeModule = AuthProbeModule;
static NODEFAULT: NoRightsModule = NoRightsModule;

#[derive(Default)]
struct AuthProbeModule;

impl Module for AuthProbeModule {
    fn id(&self) -> ModuleId {
        "authtest"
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
            sk: "Test práv",
            en: "Rights test",
            de: "Rechtetest",
        }
    }
    fn migrations(&self) -> Vec<ModuleMigration> {
        Vec::new()
    }
    fn ws_kinds(&self) -> Vec<u8> {
        Vec::new()
    }
    /// Deklarácia **zhodná** s `AUTHPROBE_ROUTES` + jedna routa navyše,
    /// ktorú v routeri nemáme (orphan test).
    fn rest_rights(&self) -> Vec<RestRightSpec> {
        vec![
            RestRightSpec {
                path: "/m/authtest/public",
                method: "GET",
                right: RestRight::Public,
            },
            RestRightSpec {
                path: "/m/authtest/read",
                method: "GET",
                right: RestRight::Authenticated,
            },
            RestRightSpec {
                path: "/m/authtest/write",
                method: "POST",
                right: RestRight::Authenticated,
            },
            RestRightSpec {
                path: "/m/authtest/modonly",
                method: "POST",
                right: RestRight::Perm(MANAGE_CHANNELS),
            },
        ]
    }
    fn validate_op(&self, _env: &Envelope, _limits: &ModuleLimits) -> Result<(), myhsn_core::modules::ModuleOpError> {
        Ok(())
    }
}

/// Modul, ktorý **nemá** žiadnu deklaráciu práv — dedikuje len routy.
/// Východzie `Authenticated` je to, čo tu musí platiť.
#[derive(Default)]
struct NoRightsModule;

impl Module for NoRightsModule {
    fn id(&self) -> ModuleId {
        "nodefault"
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
            sk: "Test vychodzeho prava",
            en: "Default right test",
            de: "Standardrechtetest",
        }
    }
    fn migrations(&self) -> Vec<ModuleMigration> {
        Vec::new()
    }
    fn ws_kinds(&self) -> Vec<u8> {
        Vec::new()
    }
    /// `rest_rights()` tu **nie je** implementovaná — testuje sa východzie.
    fn validate_op(&self, _env: &Envelope, _limits: &ModuleLimits) -> Result<(), myhsn_core::modules::ModuleOpError> {
        Ok(())
    }
}

/// Handler fiktívnych routov: vráti 200, aby bolo jasné, že sa dostal za
/// bránu. Telo nemá žiadne dáta — testuje sa **kód**, nie obsah.
async fn probe_ok(State(_st): State<ModuleRouterState>) -> Json<Value> {
    Json(json!({ "ok": true }))
}

// =============================================================================
// helpery
// =============================================================================

fn store() -> SharedStore {
    Arc::new(std::sync::Mutex::new(Store::open_in_memory().unwrap()))
}

/// Produkčný router uzla s registrom z cargo features (`hello` v default
/// zostave, vo light builde nič) a konkrétnou sekciou `[modules]`.
fn app_builtin(store: SharedStore, cfg: ModulesConfig) -> Router {
    node::build_router_with_modules(
        store.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-m131-media")),
        CallsState::off(store.clone()),
        &HttpConfig::default(),
        Arc::new(AuthConfig::default()),
        cfg,
        Arc::new(node::caps::CreateGate::new(node::caps::ChannelsConfig::default())),
    )
}

/// `[modules] hello = { enabled = true }` — test si hello zapína **sám**
/// (rozhodnutie manažéra: východzí stav modulu v default konfigurácii sa
/// v tejto karte nemení).
fn cfg_hello_enabled() -> ModulesConfig {
    let mut map = HashMap::new();
    map.insert(
        "hello".to_string(),
        node::modules::ModuleEntry {
            enabled: true,
            limits: HashMap::new(),
        },
    );
    ModulesConfig(map)
}

fn cfg_hello_disabled() -> ModulesConfig {
    let mut map = HashMap::new();
    map.insert(
        "hello".to_string(),
        node::modules::ModuleEntry {
            enabled: false,
            limits: HashMap::new(),
        },
    );
    ModulesConfig(map)
}

/// Routy fiktívnych modulov **s tými istými vrstvami a v tom istom poradí**
/// ako `modules_router`: `module_gate` je najvrchnejšia (posledná `.layer()`),
/// `module_auth` je pod ňou.
fn probe_routes(st: ModuleRouterState) -> Router {
    let mut r: Router<ModuleRouterState> = Router::new();
    for (path, method) in AUTHPROBE_ROUTES.iter().chain(NODEFAULT_ROUTES.iter()) {
        let r2 = match *method {
            "GET" => Router::new().route(path, get(probe_ok)),
            "POST" => Router::new().route(path, axum::routing::post(probe_ok)),
            other => panic!("nepodporovaná metóda v tabulke routov: {other}"),
        };
        r = r.merge(r2);
    }
    r.layer(from_fn_with_state(st.clone(), module_auth))
        .layer(from_fn_with_state(st.clone(), module_gate))
        .with_state(st)
}

/// Router uzla + routy fiktívnych modulov nad ním (register/login fungujú,
/// lebo základ je `build_router_with_modules_state`).
fn app_with_probes(store: SharedStore) -> Router {
    let modules = ModulesState::new(
        ModuleRegistry::with_modules(vec![&AUTHPROBE, &NODEFAULT]),
        ModulesConfig::default(),
    );
    let base = node::build_router_with_modules_state(
        store.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-m131-media")),
        CallsState::off(store.clone()),
        &HttpConfig::default(),
        Arc::new(AuthConfig::default()),
        modules.clone(),
        Arc::new(node::caps::CreateGate::new(node::caps::ChannelsConfig::default())),
    );
    let st = ModuleRouterState {
        store: store.clone(),
        modules,
        // WI 101: routy modulu nesú aj media runtime (kanál príloh);
        // tento test ho nepoužíva, štruktúra ho ale vyžaduje
        media_rt: Arc::new(node::media::MediaRuntime::with_dir(
            std::env::temp_dir().join("myhsn-m131-probe-media"),
        )),
    };
    base.merge(probe_routes(st))
}

async fn body_json(resp: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("telo odpovede");
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

/// Jeden dopyt na router; vráti **kód** a telo. `token: None` = žiadna
/// hlavička `Authorization` (nie prázdna — tej sa venuje samostatný test).
async fn call(
    app: &Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    let req = match body {
        Some(j) => builder
            .header("content-type", "application/json")
            .body(Body::from(j.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    (status, body_json(resp).await)
}

/// `POST /register` — prvý účet je admin (O13), ďalší sú `user`.
async fn register(app: &Router, username: &str, seed_byte: u8) -> String {
    let mut seed = [0u8; 32];
    seed[0] = seed_byte;
    let (status, json) = call(
        app,
        Method::POST,
        "/register",
        None,
        Some(json!({
            "username": username,
            "password": "heslo-12345678",
            "device_pub": DevicePublicKey::from_seed(&seed).hex(),
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "register {username}: {json}");
    json["session_token"]
        .as_str()
        .unwrap_or_else(|| panic!("register bez tokena: {json}"))
        .to_string()
}

/// `POST /admin/roles` adminom — grant moderátora s bitom.
async fn grant_moderator(app: &Router, admin_token: &str, account: &str, perms: u64) {
    let (status, json) = call(
        app,
        Method::POST,
        "/admin/roles",
        Some(admin_token),
        Some(json!({"account": account, "role": "moderator", "perms": perms})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "grant role: {json}");
}

// =============================================================================
// 401 — chýbajúca, neplatná alebo zrušená relácia
// =============================================================================

/// **Kľúčový test celého zadania:** `POST /m/hello/items` bez `Authorization`
/// bol `201` a záznam sa uložil. Teraz musí byť `401` s kódom `auth_required`
/// a **nesmie** nič zapísať.
#[cfg(feature = "module-hello")]
#[tokio::test]
async fn m131_post_items_without_token_is_401_auth_required() {
    let store = store();
    let app = app_builtin(store.clone(), cfg_hello_enabled());

    let (status, json) = call(
        &app,
        Method::POST,
        "/m/hello/items",
        None,
        Some(json!({"label": "dusledok", "qty": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "telo: {json}");
    assert_eq!(json["code"], json!("auth_required"), "telo: {json}");

    // dôkaz, že sa neuložilo: prihlásený účet vidí prázdnu kolekciu
    let token = register(&app, "admin", 0x11).await;
    let (status, json) = call(&app, Method::GET, "/m/hello/items", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "telo: {json}");
    assert_eq!(
        json["items"].as_array().map(Vec::len),
        Some(0),
        "401 nesmie nechat zapisny zaznam: {json}"
    );
}

/// `GET /m/hello/items` bez tokenu → 401 `auth_required` (predtým 200).
#[cfg(feature = "module-hello")]
#[tokio::test]
async fn m131_get_items_without_token_is_401_auth_required() {
    let app = app_builtin(store(), cfg_hello_enabled());
    let (status, json) = call(&app, Method::GET, "/m/hello/items", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "telo: {json}");
    assert_eq!(json["code"], json!("auth_required"), "telo: {json}");
}

/// Prázdna hlavička `Authorization` nie je relácia → 401, nie 400.
#[cfg(feature = "module-hello")]
#[tokio::test]
async fn m131_empty_authorization_header_is_401_auth_required() {
    let app = app_builtin(store(), cfg_hello_enabled());
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/m/hello/items")
                .header("authorization", "")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let json = body_json(resp).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "telo: {json}");
    assert_eq!(json["code"], json!("auth_required"), "telo: {json}");
}

/// Neplatný token (správny tvar, nikoho relácia) → 401 `auth_required`.
#[cfg(feature = "module-hello")]
#[tokio::test]
async fn m131_unknown_token_is_401_auth_required() {
    let app = app_builtin(store(), cfg_hello_enabled());
    let bogus = "f".repeat(64);
    let (status, json) = call(&app, Method::GET, "/m/hello/items", Some(&bogus), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "telo: {json}");
    assert_eq!(json["code"], json!("auth_required"), "telo: {json}");
}

/// Zle formátovaný token (nie hex) → 401, nie 400/500.
#[cfg(feature = "module-hello")]
#[tokio::test]
async fn m131_malformed_token_is_401_auth_required() {
    let app = app_builtin(store(), cfg_hello_enabled());
    let (status, json) = call(
        &app,
        Method::POST,
        "/m/hello/items",
        Some("nie-je-hex-token"),
        Some(json!({"label": "pokus", "qty": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "telo: {json}");
    assert_eq!(json["code"], json!("auth_required"), "telo: {json}");
}

/// **Zrušená relácia:** relácia s expiráciou v minulosti (úložňa ju
/// odpovie `None`) je tou istá chyba ako neplatný token → 401.
#[cfg(feature = "module-hello")]
#[tokio::test]
async fn m131_expired_session_is_401_auth_required() {
    let store = store();
    let app = app_builtin(store.clone(), cfg_hello_enabled());
    let token = register(&app, "admin", 0x12).await;

    // reláciu posunieme do minulosti priamo v úložni — API ju nedokáže
    // vytvoriť, a predsa je to presne ten stav, ktorý brána musí odmietnuť
    let hash = node::auth::hash_session_token(&{
        let mut raw = [0u8; node::auth::SESSION_TOKEN_LEN];
        let bytes = hex_to_bytes(&token);
        raw.copy_from_slice(&bytes);
        raw
    });
    {
        let account = {
            let s = store.lock().unwrap();
            s.account_by_username("admin").unwrap().unwrap().id
        };
        let mut s = store.lock().unwrap();
        s.put_session(&hash, &account, 1_000, 0).unwrap();
    }

    let (status, json) = call(&app, Method::GET, "/m/hello/items", Some(&token), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "telo: {json}");
    assert_eq!(json["code"], json!("auth_required"), "telo: {json}");

    let (status, json) = call(
        &app,
        Method::POST,
        "/m/hello/items",
        Some(&token),
        Some(json!({"label": "pokus", "qty": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "telo: {json}");
    assert_eq!(json["code"], json!("auth_required"), "telo: {json}");
}

fn hex_to_bytes(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

// =============================================================================
// 201 — prihlásený účet s právom; a verejná routa musí byť explicitná
// =============================================================================

/// **201:** prihlásený účet → zápis prejde a záznam sa **uloží** (GET ho
/// vráti). Toto je protiklad k 401 vyššie: brána neznamená „všetko zamknuté“.
#[cfg(feature = "module-hello")]
#[tokio::test]
async fn m131_authenticated_post_is_201_and_record_persists() {
    let app = app_builtin(store(), cfg_hello_enabled());
    let token = register(&app, "admin", 0x13).await;

    let (status, json) = call(
        &app,
        Method::POST,
        "/m/hello/items",
        Some(&token),
        Some(json!({"label": "dusledok", "qty": 3})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "telo: {json}");
    assert_eq!(json["label"], json!("dusledok"));
    assert_eq!(json["qty"], json!(3));

    let (status, json) = call(&app, Method::GET, "/m/hello/items", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "telo: {json}");
    let items = json["items"].as_array().cloned().unwrap_or_default();
    assert_eq!(items.len(), 1, "záznam sa musí uložiť: {json}");
    assert_eq!(items[0]["label"], json!("dusledok"));
    assert_eq!(items[0]["qty"], json!(3));
}

/// `ping` je `Public` **len preto, že to modul explicitne deklaruje**
/// (`hello::REST_RIGHTS`). Test padne, ak niekto deklaráciu zruší — tým
/// držíme, že `Public` nikdy nevznikne ako východzie.
#[cfg(feature = "module-hello")]
#[tokio::test]
async fn m131_ping_is_public_by_explicit_declaration() {
    let hello = &node::modules::hello::HELLO;
    let right = myhsn_core::modules::declared_right(&hello.rest_rights(), "/m/hello/ping", "GET");
    assert_eq!(
        right,
        Some(RestRight::Public),
        "ping musi mat explicitnu deklaraciu Public"
    );

    let app = app_builtin(store(), cfg_hello_enabled());
    let (status, json) = call(&app, Method::GET, "/m/hello/ping", None, None).await;
    assert_eq!(status, StatusCode::OK, "telo: {json}");
    assert_eq!(json["pong"], json!(true));
}

// =============================================================================
// 403 — prihlásený účet bez potrebného F14a bitu
// =============================================================================

/// `Perm(MANAGE_CHANNELS)`: bežný účet → **403** `insufficient_perms`
/// (nie 401 — identita platí, len chýba právo).
#[tokio::test]
async fn m131_perm_route_without_bit_is_403_insufficient_perms() {
    let store = store();
    let app = app_with_probes(store.clone());
    let _admin = register(&app, "admin", 0x21).await;
    let user = register(&app, "uci", 0x22).await;

    let (status, json) = call(
        &app,
        Method::POST,
        "/m/authtest/modonly",
        Some(&user),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "telo: {json}");
    assert_eq!(json["code"], json!("insufficient_perms"), "telo: {json}");
}

/// Moderátor **s** bitom `MANAGE_CHANNELS` → 200. Bez tohto testu by 403
/// vetva mohla zamietnuť hocikoho a tváriť sa, že funguje.
#[tokio::test]
async fn m131_perm_route_allows_moderator_with_bit() {
    let store = store();
    let app = app_with_probes(store.clone());
    let admin = register(&app, "admin", 0x23).await;
    let uci = register(&app, "uci", 0x24).await;
    grant_moderator(&app, &admin, "uci", u64::from(MANAGE_CHANNELS)).await;

    let (status, json) = call(
        &app,
        Method::POST,
        "/m/authtest/modonly",
        Some(&uci),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "telo: {json}");
    assert_eq!(json["ok"], json!(true));
}

/// Admin (role 2) prechádza `Perm` bez bitmasky — rovnaké pravidlo ako
/// `require_perm` v `api.rs` (`a.role == 2 || (a.role == 1 && bit)`).
#[tokio::test]
async fn m131_perm_route_allows_admin() {
    let store = store();
    let app = app_with_probes(store.clone());
    let admin = register(&app, "admin", 0x25).await;

    let (status, json) = call(
        &app,
        Method::POST,
        "/m/authtest/modonly",
        Some(&admin),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "telo: {json}");
}

/// Čakajúci (pending) účet → **403** `account_pending`, nie 200. Reláciu mu
/// API nedá (register ani login pending token nevydajú), preto ju vytvoríme
/// priamo v úložni — dokazujeme tým, že vetva nie je mŕtvy kód.
#[tokio::test]
async fn m131_pending_account_on_perm_route_is_403_account_pending() {
    let store = store();
    let app = app_with_probes(store.clone());
    let _admin = register(&app, "admin", 0x26).await;

    let token = {
        let mut s = store.lock().unwrap();
        // `pending_if_no_invite = true`, `require_invite = false` → účet
        // vznikne s `status = 1` (čaká na schválenie). Admin uzol už má,
        // takže sa bootstrapom nestane.
        let out = s
            .register_account("cakajuci", "phc", 1_000, false, false, true, None)
            .expect("pending ucet");
        assert!(out.pending, "ucet musi byt pending");
        let raw = [7u8; node::auth::SESSION_TOKEN_LEN];
        // expirácia musí byť z reálneho času: `session_account` porovnáva
        // `expires_at > now_secs()`, inak by relácia bola „expirovaná“ a
        // test by meral 401 namiesto 403 `account_pending`.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        s.put_session(
            &node::auth::hash_session_token(&raw),
            &out.account.id,
            now,
            3_600,
        )
        .unwrap();
        raw.iter().map(|b| format!("{b:02x}")).collect::<String>()
    };

    let (status, json) = call(
        &app,
        Method::POST,
        "/m/authtest/modonly",
        Some(&token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "telo: {json}");
    assert_eq!(json["code"], json!("account_pending"), "telo: {json}");
}

// =============================================================================
// enumerácia routov + fail-closed + poradie bran
// =============================================================================

/// Pravidlo karty: množica rout modulu a množica ním deklarovaných práv musia
/// byť **tá istá množica** `(path, method)`. Vráti zoznam porušení (prázdny =
/// modul je v poriadku), aby test rozlíšil dobrý modul od zápornej fikcie.
fn right_declaration_violations(module: &dyn Module, routes: &[(&str, &str)]) -> Vec<String> {
    let rights: Vec<(&str, &str)> = module
        .rest_rights()
        .iter()
        .map(|s| (s.path, s.method))
        .collect();
    let mut bad = Vec::new();
    // (a) každá routa musí mať explicitné právo
    for (path, method) in routes {
        if !rights.contains(&(*path, *method)) {
            bad.push(format!("routa {method} {path} nema deklarovane pravo"));
        }
    }
    // (b) každé právo musí mať routu — orphan deklarácia je rovnaký druh omylu
    for (path, method) in &rights {
        if !routes.iter().any(|(p, m)| (p, m) == (path, method)) {
            bad.push(format!("pravo na {method} {path}, ktoru router nestavia"));
        }
    }
    // (c) dve deklarácie tej istej routy = tichá zhoda, ktorá sa pri zmene
    //     jednej z nich neozve
    let mut uniq = rights.clone();
    uniq.sort_unstable();
    uniq.dedup();
    if uniq.len() != rights.len() {
        bad.push("duplicitna deklarovana routa".to_string());
    }
    bad
}

/// **Najdôležitejší test karty:** zoznam rout modulu a zoznam deklarovaných
/// práv musia byť **presne tá istá množica** `(path, method)`.
///
/// Kto pridá routu bez práva, ten padne tu. Kto pridá právo na routu, ktorú
/// nikto nestavil, padne tu tiež.
///
/// Iterujeme cez **register zostavy** (`ModuleRegistry::builtin()`), nie cez
/// mená, ktoré nás napadli: nový modul v binárke sa test spýta sám.
#[tokio::test]
async fn m131_route_table_and_declared_rights_match_exactly() {
    // (1) routy každej inštalovanej binárky: `hello`/`finance` z cargo features
    let mut tables: Vec<(&'static str, Vec<(&'static str, &'static str)>)> = Vec::new();
    #[cfg(any(feature = "module-hello", feature = "module-finance"))]
    for m in ModuleRegistry::builtin().all() {
        let id = m.id();
        #[cfg(feature = "module-hello")]
        if id == "hello" {
            tables.push((
                id,
                node::modules::hello::ROUTES
                    .iter()
                    .map(|(p, meth)| (*p, meth.as_str()))
                    .collect(),
            ));
            continue;
        }
        // **F18a (MYHSN-76):** Financie sú druhá inštalovaná binárka —
        // tabuľka musí byť explicitná aj pre ne, inak enumerácia nekryje
        // ich routy (rovnaké pravidlo ako pre `hello` vyššie).
        #[cfg(feature = "module-finance")]
        if id == "finance" {
            tables.push((
                id,
                node::modules::finance::ROUTES
                    .iter()
                    .map(|(p, meth)| (*p, meth.as_str()))
                    .collect(),
            ));
            continue;
        }
        panic!(
            "modul {id} je v binárke, ale nie je v tabulke routov tohto testu — \
             pridaj ho, inak enumerácia nekryje jeho routy"
        );
    }
    // (2) fiktívny modul, ktorý stavia tento test (`nodefault` patrí do
    //     zápornej fikcie v teste nižšie, sem nepatrí — on pravidlo PORUŠUJE)
    tables.push((
        "authtest",
        AUTHPROBE_ROUTES.iter().map(|(p, m)| (*p, *m)).collect(),
    ));

    let registry = ModuleRegistry::with_modules(vec![&AUTHPROBE, &NODEFAULT]);
    for (id, routes) in &tables {
        let module = ModuleRegistry::builtin()
            .get(id)
            .or_else(|| registry.get(id))
            .unwrap_or_else(|| panic!("modul {id} nie je v registri"));
        assert!(
            !routes.is_empty(),
            "modul {id} musi mat routy, inak tento test nic nekryje"
        );
        let violations = right_declaration_violations(module, routes);
        assert!(
            violations.is_empty(),
            "modul {id}: {} — kazda routa pod /m/ musi mat explicitne pravo",
            violations.join("; ")
        );
    }
}

/// **Test testu:** `nodefault` je záporná fikcia — má routu, ale žiadnu
/// deklaráciu práva. Enumeračné pravidlo ho **musí** označiť. Ak by niekto
/// pravidlo oslabil (napr. „prázdna deklarácia = všetko povolené“), padne
/// tento test a pomenuje presne ten omyl, kvôli ktorému karta existuje.
#[tokio::test]
async fn m131_enumeration_flags_module_route_without_right() {
    let violations = right_declaration_violations(&NODEFAULT, NODEFAULT_ROUTES);
    assert_eq!(
        violations,
        vec!["routa GET /m/nodefault/anything nema deklarovane pravo".to_string()],
        "enumeracia musi oznacit routu bez prava"
    );
}

/// **Enumerácia na skutočnom routeri.** Obíde **všetky** deklarované práva
/// modulu a vyžaduje, aby sedeli s odpoveďou. Vráti počet probe, aby test
/// vedel trvať na tom, že neiteroval prázdny zoznam.
async fn probe_declared_rights(app: &Router, module: &dyn Module) -> usize {
    let mut probed = 0usize;
    for spec in module.rest_rights() {
        probed += 1;
        let method = Method::from_bytes(spec.method.as_bytes())
            .expect("metoda deklarovaneho prava musi byt platna HTTP metoda");
        let (status, json) = call(app, method, spec.path, None, None).await;
        match spec.right {
            RestRight::Public => {
                assert_eq!(
                    status,
                    StatusCode::OK,
                    "verejna routa {} {} musi byt dostupna bez auth: {json}",
                    spec.method,
                    spec.path
                );
            }
            RestRight::Authenticated | RestRight::Perm(_) => {
                assert_eq!(
                    status,
                    StatusCode::UNAUTHORIZED,
                    "routa {} {} musi byt 401 bez tokenu (pravo {:?}): {json}",
                    spec.method,
                    spec.path,
                    spec.right
                );
                assert_eq!(
                    json["code"],
                    json!("auth_required"),
                    "401 musi mat kod auth_required ({} {}): {json}",
                    spec.method,
                    spec.path
                );
            }
        }
    }
    probed
}

/// Každá routa pod `/m/`, ktorú uzol obsluhuje, nesmie neprihlásenému
/// odpovedať úspechom — jedine ak ju modul explicitne deklaruje ako `Public`.
/// Test berie zoznam rout z modulu, nie z toho, čo napadlo autora (rovnaký
/// princíp ako D-37 pri `module_gate`).
#[tokio::test]
async fn m131_every_route_under_m_denies_unauthenticated_unless_declared_public() {
    let app = app_with_probes(store());
    let registry = ModuleRegistry::with_modules(vec![&AUTHPROBE, &NODEFAULT]);

    let mut probed = 0usize;
    for module in registry.all() {
        probed += probe_declared_rights(&app, *module).await;
    }
    assert!(probed >= 4, "test musí obísť aspoň routy authtest — {probed}");
}

/// To isté, ale na **produkčnom routeri uzla** (`build_router_with_modules`)
/// a s modulom `hello`: brány nie sú fikcia testu, sú to tie isté vrstvy,
/// ktoré idú do binárky.
#[cfg(feature = "module-hello")]
#[tokio::test]
async fn m131_hello_routes_on_production_router_deny_unauthenticated() {
    let app = app_builtin(store(), cfg_hello_enabled());
    let probed = probe_declared_rights(&app, &node::modules::hello::HELLO).await;
    assert_eq!(
        probed,
        node::modules::hello::ROUTES.len(),
        "kazda routa hello musi mat deklarovane pravo — inak enumerácia neprobela celu routovu tabulku"
    );
}

/// **Fail-closed:** routa existuje, ale modul o nej nič nepísal
/// (`NoRightsModule::rest_rights()` je východzia prázdna). Musí byť
/// `Authenticated`, nie otvorená. Presne toto je situácia „niekto pridal
/// routu bez auth“.
#[tokio::test]
async fn m131_undeclared_route_fails_closed_to_authenticated() {
    let store = store();
    let app = app_with_probes(store.clone());

    // deklarácia chýba, routa je v routeri — presne ten omyl, ktorý musí
    // mechanizmus prežiť (modul `nodefault` nemá prepísanú `rest_rights()`)
    assert!(
        NODEFAULT.rest_rights().is_empty(),
        "modul zamerne nema ziadnu deklaraciu prava"
    );
    let (status, json) = call(&app, Method::GET, "/m/nodefault/anything", None, None).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "routa bez deklarovaneho prava musi byt 401, nie {:?}: {json}",
        status
    );
    assert_eq!(json["code"], json!("auth_required"), "telo: {json}");

    // s tokenom už routa slúži — východzie je „prihlásený“, nie „zamknuté“
    let token = register(&app, "admin", 0x31).await;
    let (status, json) = call(&app, Method::GET, "/m/nodefault/anything", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "telo: {json}");
}

/// **Poradie bran (rozhodnutie D-36/D-37):** vypnutý modul → `404`
/// `module_disabled` aj neprihlásenému. Keby `module_auth` bežala prvá,
/// dostali by sme 401 a odpoveď by prezradila, že modul v binárke je.
#[cfg(feature = "module-hello")]
#[tokio::test]
async fn m131_disabled_module_is_404_even_without_token() {
    let app = app_builtin(store(), cfg_hello_disabled());
    for (path, method) in node::modules::hello::ROUTES {
        let (status, _) = call(&app, method.clone(), path, None, None).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "vypnuty modul: {method} {path} musi byt 404, nie 401"
        );
    }
    let (status, json) = call(
        &app,
        Method::POST,
        "/m/hello/items",
        None,
        Some(json!({"label": "pokus", "qty": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "telo: {json}");
    assert_eq!(json["error"], json!("module_disabled"), "telo: {json}");
}

/// Cesty, ktoré **nie sú** routou, nesúvisí s touto kartou a nesmú meniť
/// odpoveď: fallback uzla ostáva `404` (brány sa na ne vôbec nedostanú).
#[cfg(feature = "module-hello")]
#[tokio::test]
async fn m131_unknown_path_under_m_is_still_plain_404() {
    let app = app_builtin(store(), cfg_hello_enabled());
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/m/hello/neexistuje")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}
