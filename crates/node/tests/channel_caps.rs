//! Integrné testy MYHSN-128: **strop a rate-limit tvorby group kanálov.**
//!
//! Volajú ten istý router, aký spúšťa `main.rs`
//! ([`node::api::api_router_full`]), HTTP čas cez `tower::ServiceExt::oneshot`
//! (presný prístup k statusu, telu aj hlavičkám, bez soketu). Peer IP sa
//! vkladá do `extensions` ako `ConnectInfo<SocketAddr>` — presne to, čo
//! do requestov dáva `into_make_service_with_connect_info` v `main.rs`.
//! `X-Forwarded-For` sa v testoch **nepoužíva** ani v kóde: falšuje ho
//! každý klient.
//!
//! Kritériá zo zadania (každé má svoj test):
//! 1. strop 50 → 51. pokus je **409** s kódom `group_limit_reached`
//!    (nie 500),
//! 2. konfigurácia mení strop (TOML → 2, tretí pokus zlyhá) a reálny
//!    `node.toml` operátora sa parsuje bez zmeny s defaultmi 50/10/20,
//! 3. 11. pokus účtu v okne → **429** `rate_limited`,
//! 4. 21. pokus z tej istej IP (iný účet) → **429**,
//! 5. strop sa **nevzťahuje** na legacy (negrup) tvorbu a DM exemption
//!    hook je napojený, ale dnes inertný pre každý existujúci druh,
//! 6. `GET /channels` limitované **nie je**,
//! 7. determinizmus: čas ide z [`node::caps::ManualClock`], žiadne `sleep`.

use axum::body::{to_bytes, Body};
use axum::extract::ConnectInfo;
use axum::http::{header, StatusCode};
use axum::http::{Method, Request};
use axum::Router;
use myhsn_core::identity::public_from_seed;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::caps::{ChannelsConfig, CreateGate, ManualClock};
use node::config::NodeConfig;
use node::store::Store;
use serde_json::{json, Value};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

/// **Reálna konfigurácia uzla** (sanitizovaná kópia živého `node.toml` —
/// IP v docs rozsahu RFC 5737). Test je na nej preto, lebo živý súbor sa
/// nesmie meniť —
/// ak by `[channels]` rozbilo štart existujúceho uzla, chytil to CI, nie
/// operátor.
const SELFHOST_TOML: &str = include_str!("fixtures/node_selfhost.toml");
/// Ukážkový konfigurák v repozitári (nová sekcia `[channels]` v ňom je).
const REPO_TOML: &str = include_str!("../../../config/node.toml");

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

/// Router s konkrétnou bránou — `None` broadcaster, default `[auth]`
/// politika (open), teda presné správanie produkčného API pre tento rozsah.
fn router(store: &SharedStore, gate: Arc<CreateGate>) -> Router {
    router_with_auth(store, gate, node::roles::AuthConfig::default())
}

/// Rovnaký router, ale s vlastnou `[auth]` politikou. MYHSN-118 vyžaduje,
/// aby legacy (negrup) tvorba kanálov išla len s Bearer + admin právo,
/// takže test „legacy nie je stropovaný“ potrebuje admin účet.
fn router_with_auth(
    store: &SharedStore,
    gate: Arc<CreateGate>,
    auth: node::roles::AuthConfig,
) -> Router {
    node::api::api_router_full(
        store.clone(),
        Arc::new(auth),
        None,
        // F17a: register modulov je súčasť routera — test stropov ho
        // nepotrebuje, ale router bez neho neexistuje (manifest v /node/info
        // a admin routy musia vidieť ten istý zdroj pravdy ako WS brána).
        node::modules::ModulesState::builtin(node::modules::ModulesConfig::default()),
        gate,
    )
}

/// Brána s voliteľnými číslami a **manualnými hodinami** (determinizmus).
fn gate(max_group: u32, per_acct: u32, per_ip: u32, clock: &Arc<ManualClock>) -> Arc<CreateGate> {
    Arc::new(CreateGate::with_clock(
        ChannelsConfig {
            max_group_channels_per_account: max_group,
            create_per_minute_account: per_acct,
            create_per_minute_ip: per_ip,
        },
        clock.clone(),
    ))
}

/// Odpoveď koncovky: status, JSON telo a hlavička `Retry-After`.
struct Resp {
    status: StatusCode,
    body: Value,
    retry_after: Option<String>,
}

impl Resp {
    fn code(&self) -> Option<&str> {
        self.body.get("code").and_then(|c| c.as_str())
    }
}

async fn call(
    app: &Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
    token: Option<&str>,
    peer: Option<IpAddr>,
) -> Resp {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    let req = match body {
        Some(v) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let mut req = req;
    if let Some(ip) = peer {
        // Presne to, čo vloží `into_make_service_with_connect_info::<SocketAddr>()`.
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(ip, 51_000)));
    }
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let retry_after = resp
        .headers()
        .get(header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .map(String::from);
    let bytes = to_bytes(resp.into_body(), 1_000_000).await.unwrap();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::String(String::from_utf8_lossy(&bytes).into()))
    };
    Resp {
        status,
        body,
        retry_after,
    }
}

/// Registrovaný účet (open politika) → session token.
async fn register(app: &Router, username: &str, seed_byte: u8) -> String {
    let seed = [seed_byte; 32];
    let resp = call(
        app,
        Method::POST,
        "/register",
        Some(json!({
            "username": username,
            "password": "heslo-12345678",
            "device_pub": to_hex(&public_from_seed(&seed)),
        })),
        None,
        None,
    )
    .await;
    assert_eq!(resp.status, StatusCode::CREATED, "register: {}", resp.body);
    resp.body["session_token"]
        .as_str()
        .expect("register vráti session_token")
        .to_string()
}

/// `POST /channels` s `{"group": true}`.
async fn create_group(
    app: &Router,
    token: &str,
    name: &str,
    kind: &str,
    peer: Option<IpAddr>,
) -> Resp {
    call(
        app,
        Method::POST,
        "/channels",
        Some(json!({"name": name, "kind": kind, "group": true})),
        Some(token),
        peer,
    )
    .await
}

/// IP z range 203.0.113.0/24 (TEST-NET-3) — každá iná, aby IP okno
/// nenásledne nezasiahlo test, ktorý meria niečo iné.
fn ip(i: u32) -> IpAddr {
    IpAddr::from([203, 0, 113, (i % 251) as u8])
}

// --- 1. strop ------------------------------------------------------------

/** 50 group kanálov prejde, 51. je **409** `group_limit_reached` — nie 500.
Rate-limit je v tomto teste zámerne vysoký, aby testoval **len** strop. */
#[tokio::test]
async fn myhsn128_group_cap_is_50_and_51st_is_409_group_limit_reached() {
    let clock = Arc::new(ManualClock::new(1_700_000_000_000));
    let store = store();
    let app = router(&store, gate(50, 10_000, 10_000, &clock));
    let token = register(&app, "owner50", 1).await;

    for i in 1..=50 {
        let r = create_group(&app, &token, &format!("kanal-{i:02}"), "mixed", None).await;
        assert_eq!(r.status, StatusCode::CREATED, "{i}. kanál: {}", r.body);
    }
    let r = create_group(&app, &token, "kanal-51", "mixed", None).await;
    assert_eq!(
        r.status,
        StatusCode::CONFLICT,
        "51. pokus MUSÍ byť 409, nie 500: {}",
        r.body
    );
    assert_eq!(r.code(), Some("group_limit_reached"), "telo: {}", r.body);
    // doslova podoba odpovede (strojovy kod, nie 500):
    assert_eq!(
        r.body,
        json!({
            "error": "ucet uz vlastni 50 group kanalov — strop je 50",
            "code": "group_limit_reached"
        }),
        "telo 409 musi byt presne toto"
    );
    assert!(
        r.body["error"]
            .as_str()
            .unwrap_or_default()
            .contains("50"),
        "správa hlási číselný strop: {}",
        r.body
    );
    // dôkaz, že 51. kanál **nevznikol** (strop je pred zápisom, nie len
    // vo response): group kanály sa v zozname objavia len s ?include_groups=1
    let listed = call(
        &app,
        Method::GET,
        "/channels?include_groups=1",
        None,
        Some(&token),
        None,
    )
    .await;
    let created = listed
        .body["channels"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| {
            c["name"]
                .as_str()
                .is_some_and(|n| n.starts_with("kanal-"))
        })
        .count();
    assert_eq!(
        created, 50,
        "v úložni musí byť presne 50 group kanálov, nie 51"
    );
}

// --- 2. konfigurácia mení strop ------------------------------------------

/** Strop sa číta z konfigurácie: `[channels] max_group_channels_per_account
= 2` → tretí pokus zlyhá 409. */
#[tokio::test]
async fn myhsn128_configured_cap_of_two_rejects_third() {
    let clock = Arc::new(ManualClock::new(0));
    let store = store();
    let app = router(&store, gate(2, 10_000, 10_000, &clock));
    let token = register(&app, "owner2", 2).await;

    assert_eq!(
        create_group(&app, &token, "prvy", "wall", None).await.status,
        StatusCode::CREATED
    );
    assert_eq!(
        create_group(&app, &token, "druhy", "wall", None).await.status,
        StatusCode::CREATED
    );
    let r = create_group(&app, &token, "treti", "wall", None).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(r.code(), Some("group_limit_reached"));
}

/** Strop je per účet: druhý účet s vlastnou bránou… (rovnaká brána)
dostane svoje vlastné sloty — strop nie je globálny pre uzol. */
#[tokio::test]
async fn myhsn128_cap_is_per_account_not_per_node() {
    let clock = Arc::new(ManualClock::new(0));
    let store = store();
    let app = router(&store, gate(1, 10_000, 10_000, &clock));
    let a = register(&app, "ucet-a", 3).await;
    let b = register(&app, "ucet-b", 4).await;

    assert_eq!(
        create_group(&app, &a, "a-1", "mixed", None).await.status,
        StatusCode::CREATED
    );
    assert_eq!(
        create_group(&app, &a, "a-2", "mixed", None).await.code(),
        Some("group_limit_reached")
    );
    assert_eq!(
        create_group(&app, &b, "b-1", "mixed", None).await.status,
        StatusCode::CREATED,
        "strop nesmie zdieľať účty"
    );
}

/** Reálny TOML uzla (docs rozsah) sa parsuje **bez zmeny** a defaulty
`[channels]` sú 50/10/20. Sekciu `[channels]` živý súbor **neobsahuje** —
presne to je dôkaz spätnej kompatibility (DoD 5). */
#[test]
fn myhsn128_real_selfhost_toml_parses_unchanged_with_defaults_50_10_20() {
    let cfg: NodeConfig = toml::from_str(SELFHOST_TOML)
        .expect("reálny node.toml (docs rozsah) sa MUSÍ parsť bez zmeny operátorom");
    assert_eq!(cfg.listen, "0.0.0.0:8123");
    assert_eq!(cfg.data_dir, "/data");
    // živý súbor [channels] neobsahuje → defaulty directora
    assert_eq!(cfg.channels.max_group_channels_per_account, 50);
    assert_eq!(cfg.channels.create_per_minute_account, 10);
    assert_eq!(cfg.channels.create_per_minute_ip, 20);
    // a nezmenili sme ani ostatné sekcie, ktoré uzol používa
    assert_eq!(cfg.media.cover_max_bytes, 2_097_152);
    assert_eq!(cfg.media.avatar_max_bytes, 524_288);
    assert_eq!(cfg.calls.moderators, vec!["manager_test", "pokusnik"]);
    assert_eq!(cfg.auth.registration_policy.as_str(), "open");
    assert_eq!(cfg.auth.bootstrap_admin.as_deref(), Some("manager_test"));
    assert!(
        !SELFHOST_TOML.contains("[channels]"),
        "fixtúra je kópia živého súboru — ten sekciu [channels] nemá"
    );
}

/** Ukážkový `config/node.toml` v repozitári má novú sekciu a parsuje sa;
a **čiastočná** sekcia doplní zvyšok z defaultov (každé pole má
`#[serde(default)]`, inby operátor musel písať všetky tri). */
#[test]
fn myhsn128_repo_sample_config_and_partial_section_defaults() {
    let cfg: NodeConfig = toml::from_str(REPO_TOML).expect("config/node.toml sa musí parsť");
    assert_eq!(cfg.channels.max_group_channels_per_account, 50);
    assert_eq!(cfg.channels.create_per_minute_account, 10);
    assert_eq!(cfg.channels.create_per_minute_ip, 20);

    let partial: NodeConfig = toml::from_str(
        r#"
[channels]
max_group_channels_per_account = 7
"#,
    )
    .expect("čiastočná sekcia [channels] sa musí parsť");
    assert_eq!(partial.channels.max_group_channels_per_account, 7);
    assert_eq!(partial.channels.create_per_minute_account, 10);
    assert_eq!(partial.channels.create_per_minute_ip, 20);
}

// --- 3. rate-limit na účet -----------------------------------------------

/** 11. pokus **téhož účtu** v okne jednej minúty → 429 `rate_limited`
+ `Retry-After`. IP sa mení, aby testoval len účetné okno. */
#[tokio::test]
async fn myhsn128_account_rate_limit_11th_request_is_429_rate_limited() {
    let clock = Arc::new(ManualClock::new(0));
    let store = store();
    let app = router(&store, gate(50, 10, 20, &clock));
    let token = register(&app, "ratelimit-ucet", 5).await;

    for i in 1..=10 {
        let r = create_group(&app, &token, &format!("rl-{i:02}"), "chat", Some(ip(i))).await;
        assert_eq!(r.status, StatusCode::CREATED, "{i}. pokus: {}", r.body);
    }
    let r = create_group(&app, &token, "rl-11", "chat", Some(ip(11))).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "telo: {}", r.body);
    assert_eq!(r.code(), Some("rate_limited"));
    // doslova podoba odpovede 429:
    assert_eq!(
        r.body,
        json!({
            "error": "prilis vela poziadaviek na tvorbu kanala — skus az za 60 s",
            "code": "rate_limited"
        }),
        "telo 429 musi byt presne toto"
    );
    assert_eq!(
        r.retry_after.as_deref(),
        Some("60"),
        "429 musí poslať Retry-After"
    );

    // determinizmus: po okne (manualné hodiny, žiadny sleep) opäť prejde
    clock.advance(60_001);
    assert_eq!(
        create_group(&app, &token, "rl-12", "chat", Some(ip(12)))
            .await
            .status,
        StatusCode::CREATED,
        "po uplynutí okna musí byť účet opäť pustený"
    );
}

// --- 4. rate-limit na IP --------------------------------------------------

/** 21. pokus z **tej istej IP** (tri rôzne účty, aby účetné okno 10/min
nebolo tým, čo test meriam) → 429 `rate_limited`. */
#[tokio::test]
async fn myhsn128_ip_rate_limit_21st_request_from_same_ip_is_429() {
    let clock = Arc::new(ManualClock::new(5_000));
    let store = store();
    let app = router(&store, gate(50, 10, 20, &clock));
    let attacker_ip: IpAddr = "198.51.100.23".parse().unwrap();
    let tokens = [
        register(&app, "utok-1", 6).await,
        register(&app, "utok-2", 7).await,
        register(&app, "utok-3", 8).await,
    ];

    for i in 1..=20 {
        let token = &tokens[(i - 1) / 7];
        let r = create_group(&app, token, &format!("ip-{i:02}"), "mixed", Some(attacker_ip)).await;
        assert_eq!(r.status, StatusCode::CREATED, "{i}. pokus: {}", r.body);
    }
    let r = create_group(&app, &tokens[2], "ip-21", "mixed", Some(attacker_ip)).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(r.code(), Some("rate_limited"));

    // iná IP tým istým účtom bránená nie je (kľúč je peer, nie účet)
    assert_eq!(
        create_group(&app, &tokens[2], "ip-21-b", "mixed", Some(ip(99)))
            .await
            .status,
        StatusCode::CREATED
    );
}

// --- 5. čo sa NERATÁ ------------------------------------------------------

/** Legacy (negrup) tvorba kanálov **nie je** stropom dotknutá: strop
počíta len kanály s ownerom (`channels.owner`). Overené na stropu 1 —
päť legacy kanálov prejde, group kanál by v tom istom uzle skončil na 409. */
#[tokio::test]
async fn myhsn128_legacy_creation_is_not_capped() {
    let clock = Arc::new(ManualClock::new(0));
    let store = store();
    // MYHSN-118 (MR !14, v maine): legacy tvorba kanálov **nie je** verejná —
    // vyžaduje Bearer a server admin (alebo moderátora s MANAGE_CHANNELS).
    // Test teda tvorí legacy kanály admin účtom; testuje stále len strop,
    // nie staré verejné správanie, ktoré bolo bezpečnostnou dierou.
    let auth = node::roles::AuthConfig {
        bootstrap_admin: Some("legacy-admin".into()),
        ..node::roles::AuthConfig::default()
    };
    let app = router_with_auth(&store, gate(1, 10_000, 10_000, &clock), auth);
    let admin = register(&app, "legacy-admin", 77).await;

    for i in 1..=5 {
        let r = call(
            &app,
            Method::POST,
            "/channels",
            Some(json!({"name": format!("legacy-{i}"), "kind": "wall"})),
            Some(admin.as_str()),
            Some(ip(i)),
        )
        .await;
        assert_eq!(r.status, StatusCode::CREATED, "legacy {i}: {}", r.body);
    }
    let token = register(&app, "groupovy", 9).await;
    assert_eq!(
        create_group(&app, &token, "group-1", "wall", Some(ip(50)))
            .await
            .status,
        StatusCode::CREATED
    );
    assert_eq!(
        create_group(&app, &token, "group-2", "wall", Some(ip(51)))
            .await
            .code(),
        Some("group_limit_reached"),
        "5 legacy kanálov NESMIE spotrebovať slot group stropu"
    );
}

/** **DM exemption hook je napojený a dnes inertný:** pre každý druh,
ktorý backend pozná (`wall | chat | mixed`), strop platí. Keby hook
niekedy povolil exemption na základe názvu, tento test spadne — názvy sú
útočníkom kontrolované. Test zároveň dokladuje, že DM v backendu neexistuje:
`ChannelKind` má práve tieto tri druhy. */
#[tokio::test]
async fn myhsn128_dm_exemption_hook_is_wired_but_inert_for_every_existing_kind() {
    let clock = Arc::new(ManualClock::new(0));
    let store = store();
    let app = router(&store, gate(1, 10_000, 10_000, &clock));
    let token = register(&app, "dm-hook", 10).await;

    assert_eq!(
        create_group(&app, &token, "k-wall", "wall", None).await.status,
        StatusCode::CREATED
    );
    for kind in ["chat", "mixed"] {
        let r = create_group(&app, &token, &format!("k-{kind}"), kind, None).await;
        assert_eq!(
            r.code(),
            Some("group_limit_reached"),
            "druh {kind} nesmie byť exempt — DM v backendu neexistuje"
        );
    }
    // názvom kanála sa strop obísť nedá
    let sneaky = create_group(&app, &token, "dm-súkromny-chat", "chat", None).await;
    assert_eq!(sneaky.code(), Some("group_limit_reached"));
}

// --- 6. čítanie sa nelimituje --------------------------------------------

/** `GET /channels` **nie je** pod rate-limiterom: ani keď je účet aj IP
vyčerpaní na tvorbu, čítanie stále slúži 200. Inak by brána vyžerie bežné
použitie apky. */
#[tokio::test]
async fn myhsn128_get_channels_is_not_rate_limited() {
    let clock = Arc::new(ManualClock::new(0));
    let store = store();
    let app = router(&store, gate(50, 1, 1, &clock));
    let token = register(&app, "citac", 11).await;
    let peer: IpAddr = "198.51.100.77".parse().unwrap();

    assert_eq!(
        create_group(&app, &token, "len-jeden", "chat", Some(peer))
            .await
            .status,
        StatusCode::CREATED
    );
    // tvorba je vyčerpaná (účet 1/min aj IP 1/min)
    let blocked = create_group(&app, &token, "druhy", "chat", Some(peer)).await;
    assert_eq!(blocked.status, StatusCode::TOO_MANY_REQUESTS);

    for i in 1..=10 {
        let r = call(&app, Method::GET, "/channels", None, None, Some(peer)).await;
        assert_eq!(r.status, StatusCode::OK, "GET {i}: {}", r.body);
    }
    // ani autenticované GET nesmie dostať 429
    let r = call(&app, Method::GET, "/channels", None, Some(&token), Some(peer)).await;
    assert_eq!(r.status, StatusCode::OK);
}

// --- 7. determinizmus -----------------------------------------------------

/** Testy limity nepoužívajú reálny čas: rovnaký scenár po `advance`
okna funguje znova, bez `sleep` a bez závislosti od toho, ako dlho trvá
kompilácia/beh. */
#[tokio::test]
async fn myhsn128_windows_are_deterministic_with_manual_clock() {
    let clock = Arc::new(ManualClock::new(100_000));
    let store = store();
    let app = router(&store, gate(50, 2, 2, &clock));
    let token = register(&app, "hodiny", 12).await;

    for name in ["d-1", "d-2"] {
        assert_eq!(
            create_group(&app, &token, name, "wall", Some(ip(200)))
                .await
                .status,
            StatusCode::CREATED
        );
    }
    // 59 s: stále v okne
    clock.set(159_000);
    assert_eq!(
        create_group(&app, &token, "d-3", "wall", Some(ip(201)))
            .await
            .code(),
        Some("rate_limited")
    );
    // 60 s od prvého zásahu: prvý vypadol z okna → povolené
    clock.set(160_000);
    assert_eq!(
        create_group(&app, &token, "d-3", "wall", Some(ip(201)))
            .await
            .status,
        StatusCode::CREATED
    );
}
