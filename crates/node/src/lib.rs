//! Knižnica uzla MyHoodSocialNetwork (D-31: uzol beží len ako serverový
//! program — VPS / mini-PC / Raspberry Pi / naša VM).
//!
//! B1 scaffold: REST healthz + info, konfigurácia z TOML, logging tracing.
//! B2 (MYHSN-4): SQLite úloža záznamov — rusqlite implementácia traitov z
//! jadra, WAL, migrácie v kóde ([`store`]).
//! B3 (MYHSN-5): kanály, alokátor `node_seq` per kanál, epochy pri obnove z
//! zálohy a REST placeholder `GET/POST /channels`, `GET /node/info` ([`api`]).
//! B4 (MYHSN-6): účty a device keys — Argon2id login, atesty, revokácia,
//! session tokeny ([`auth`], `store`, REST `/register`, `/login`, `/devices`).
//! B5 (MYHSN-7): WebSocket sync — Hello/HelloAck/Reject s verziami a caps,
//! watermark catch-up, idempotentný append s pečiatkou uzla a push
//! pripojeným klientom ([`ws`], framing [`myhsn_core::wire`], D-24).
//! B6 (MYHSN-8): mazanie — aplikačná vrstva troch druhov z **D-30**
//! ([`deletion`]): tombstone a erase smie len autor cieľa, hide ktokoľvek
//! pre seba; erase **fyzicky** nahradí obsah cieľa v tej istej transakcii
//! ([`store::Store::insert_record_erasing`]) a čítací pohľad
//! ([`store::Store::visible_range`]) vyhodnotí mazacie záznamy, takže
//! tombstonovaný príspevok čitateľ už nikdy neuzrie.
//! F10a: skupinové hovory cez LiveKit SFU ([`calls`]) — mint tokenov,
//! webhook kontrola členstva, LiveKit ako spravovaný potomok uzla.
//!
//! Lib-cieľ existuje preto, aby integrné testy (`tests/`) vedeli spustiť
//! skutočný router na ephemeral porti; binárka [`main`] je tenký obal
//! (konfigurácia + logging + bind).

pub mod api;
pub mod auth;
pub mod calls;
pub mod caps;
pub mod config;
pub mod cors;
pub mod deletion;
pub mod media;
pub mod media_clean;
pub mod modules;
/// **WI 555 (F21-B):** hostiteľ doplnkov — registrácia, balík `.myhp`,
/// spawn behu s limitmi a admin routy `/plugins` (doc 1267 §3–§6).
/// Uzlový modul bez cargo feature: light build ho obsahuje (rovnako ako
/// `media`/`calls`), finance vrstva z neho len volá.
pub mod plugins;
pub mod roles;
pub mod store;
/// **MYHSN-147 (WI 584):** voliteľné servírovanie statického Flutter web
/// buildu (`[web] root`) — SPA fallback, cache hlavičky a blokáda traversal
/// -u. Modul sa do routera zapája len keď `[web]` je zapnuté; inak uzol
/// beží presne ako predtým.
pub mod web;
pub mod ws;

use axum::routing::get;
use axum::Router;

/// Liveness probe pre I1 (deploy na pilote:8123): 200 „ok“.
pub async fn healthz() -> &'static str {
    "ok"
}

/// Krátky info text o uzle.
pub async fn index() -> String {
    format!(
        "MyHoodSocialNetwork node v{}\nproto: {}\nB2–B8 — dostupné: GET /healthz, GET /, \
         GET /channels, POST /channels, GET /node/info, POST /register, POST /login, \
         GET/POST /devices, DELETE /devices/{{id}}, GET /members, GET/PATCH /me, \
         GET /ws (WebSocket sync), \
         POST /media, GET /media/{{id}} (pominuteľné bloby, D-33), \
         PUT/DELETE /channels/{{id}}/cover a PUT/DELETE /me/avatar (trvalé bloby, B8), \
         GET /records/{{hash}} (surový log) a GET /channels/{{id}}/records (čítací pohľad \
         s vyhodnoteným mazaním, B6 / D-30), \
         POST /calls/token, GET /calls/health, POST /calls/webhook, \
         POST /calls/room/ensure (hovory cez LiveKit, F10a).\n",
        env!("CARGO_PKG_VERSION"),
        myhsn_core::PROTO_VERSION,
    )
}

/// Úplný router uzla — healthz + REST ([`api::api_router`]) + WS
/// ([`ws::ws_router`]) + média ([`media::media_router`]). Integrné testy
/// spúšťajú presne tento router. Hovory sú tu vypnuté (`mode = off`) a
/// CORS/`Origin` používajú defaultné originy ([`cors::default_allowed_origins`]);
/// uzol s `[calls]` a `[http]` volá [`build_router_with_calls`].
pub fn build_router(shared: api::SharedStore, media_rt: media::MediaRuntime) -> Router {
    let calls = calls::CallsState::off(shared.clone());
    build_router_with_calls(
        shared,
        media_rt,
        calls,
        &cors::HttpConfig::default(),
        std::sync::Arc::new(roles::AuthConfig::default()),
        // MYHSN-128: defaultné stropy 50 / 10 / 20 — testy a `build_router`
        // sa správajú ako skôr, kým si test sám nedá vlastnú bránu.
        std::sync::Arc::new(caps::CreateGate::new(caps::ChannelsConfig::default())),
    )
}

/// [`build_router`] + koncovky hovorov ([`calls::calls_router`]) + HTTP
/// vrstva z `[http]` ([`cors`]). Stav hovorov ide aj ako `Extension`, aby
/// `DELETE /devices/{id}` vedel revokované zariadenie vyhodiť z
/// prebiehajúcich hovorov.
///
/// **Po poradí `.layer()` záleží:** `CorsLayer` je posledná, teda
/// najvrchnejšia. Na `OPTIONS` odpovie sama (k preflightu patrí odpovedať
/// skôr, než niečo overujeme alebo routujeme) a na každú ďalšiu odpoveď —
/// vrátane 401 a 404 — prilepí `Access-Control-Allow-Origin`. Keby bola
/// pod `Extension` alebo pod routami, 401/404 by CORS hlavičku nedostali a
/// prehliadač by nahlásil CORS chybu namiesto skutočného dôvodu.
pub fn build_router_with_calls(
    shared: api::SharedStore,
    media_rt: media::MediaRuntime,
    calls_state: calls::CallsState,
    http: &cors::HttpConfig,
    auth: std::sync::Arc<roles::AuthConfig>,
    gate: std::sync::Arc<caps::CreateGate>,
) -> Router {
    build_router_with_modules(
        shared,
        media_rt,
        calls_state,
        http,
        auth,
        modules::ModulesConfig::default(),
        gate,
    )
}

/// [`build_router_with_calls`] + mechanizmus modulov (F17a, MYHSN-71).
///
/// Routy modulu idú **sem**, nie do `api_router_full`: brána [`modules::
/// module_gate`] sa aplikuje ako vrstva na router modulov, takže ju žiadna
/// routa pod `/m/` nemôže obísť (D-37). Konfigurácia `[modules]` z TOML je
/// len default — per-uzol stav drží úložňa, takže ho vidia REST brána aj WS
/// brána z toho istého zdroja.
pub fn build_router_with_modules(
    shared: api::SharedStore,
    media_rt: media::MediaRuntime,
    calls_state: calls::CallsState,
    http: &cors::HttpConfig,
    auth: std::sync::Arc<roles::AuthConfig>,
    modules_cfg: modules::ModulesConfig,
    gate: std::sync::Arc<caps::CreateGate>,
) -> Router {
    build_router_with_modules_state(
        shared,
        media_rt,
        calls_state,
        http,
        auth,
        modules::ModulesState::builtin(modules_cfg),
        gate,
    )
}

/// **MYHSN-72:** rovnaký stavebník, ale s **hotovým** [`modules::ModulesState`]
/// namiesto TOML konfigurácie. Dôvod nie je kozmetický: register modulov v
/// `builtin()` vychádza z cargo features, takže light build
/// (`--no-default-features`) neobsahuje `hello` a testy mechanizmu limitov
/// by sa v ňom vôbec nespustili. Test preto stavia `ModulesState` s
/// explicitným registrom ([`modules::ModuleRegistry::with_modules`]) a
/// dostáva **tú istú** zostavu routík, akú používa uzol — vrátane admin
/// routy `/admin/modules/{id}/limits`. Produkčný `main.rs` naďalej volá
/// verziu s konfiguráciou; táto je len o stupeň nižšie.
pub fn build_router_with_modules_state(
    shared: api::SharedStore,
    media_rt: media::MediaRuntime,
    calls_state: calls::CallsState,
    http: &cors::HttpConfig,
    auth: std::sync::Arc<roles::AuthConfig>,
    modules_state: modules::ModulesState,
    gate: std::sync::Arc<caps::CreateGate>,
) -> Router {
    // MYHSN-147: bez `[web]` sa servírovanie web apky nezapína — zostava
    // routov je bajt za bajt rovnaká ako pred MYHSN-147.
    build_router_with_web(
        shared,
        media_rt,
        calls_state,
        http,
        auth,
        modules_state,
        gate,
        config::WebConfig::default(),
    )
}

/// **MYHSN-147 (WI 584):** [`build_router_with_modules_state`] + voliteľné
/// servírovanie statického Flutter web buildu z `[web] root` ([`web`]).
///
/// Keď `web.is_enabled()`:
/// * ruta `GET /` s textovým info ([`index`]) sa **neregistruje** — koreň
///   (mount bod) obsluží web apka (`index.html`, `no-cache`),
/// * router dostane [`web::WebStatic`] ako `fallback_service`, takže
///   **iba** cesty bez explicitnej routy idú do statického servírovania
///   (API má prednosť štruktúrou, nie poradím) a nezodpovedané cesty
///   dostanú SPA fallback na `index.html`.
///
/// Keď nie je (default, absencia `[web]`): router je **presne** ako predtým
/// — textový `GET /`, žiadny fallback, žiadne statické súbory. Pôvodné
/// stavebnice (`build_router`, `build_router_with_calls`,
/// `build_router_with_modules`, `build_router_with_modules_state`) majú
/// podpis nezmenený a kompenzujú sa defaultom (vypnuté).
// 8 argumentov je doktrína stavebníka routera uzla (každá vrstva uzla má
// svoj stav; `build_router_with_modules_state` mal 7, `[web]` je ôsmy).
// Refactor na štruktúru by prelomal všetkých ~30 volaní v testách —
// vzor `#[allow]` s dôvodom je v repo bežný (pozri finance testy).
#[allow(clippy::too_many_arguments)]
pub fn build_router_with_web(
    shared: api::SharedStore,
    media_rt: media::MediaRuntime,
    calls_state: calls::CallsState,
    http: &cors::HttpConfig,
    auth: std::sync::Arc<roles::AuthConfig>,
    modules_state: modules::ModulesState,
    gate: std::sync::Arc<caps::CreateGate>,
    web: config::WebConfig,
) -> Router {
    // **F17a (MYHSN-71, D-38):** migrácie modulov patria k štartu uzla a robia
    // sa TU, nie v `main.rs` — tým istým stavebníkom prechádza produkčný uzol
    // aj integrné testy, takže routy modulu nikdy neslúžia proti neexistujúcej
    // tabuľke a test nemusí emulovať štart binárky. Zlyhanie migrácie uzol
    // **nespadne**: modul dostane `state = error` a je vypnutý.
    // **F17b:** start_modules overí aj limity z `[modules]` — neplatná
    // konfigurácia limitov má ten istý následok (modul `error`, uzol beží).
    modules::start_modules(&shared, &modules_state);
    // **WI 555 (F21-B):** registr doplnkov má vlastný uzlový rebríček
    // (`module_id = "plugins"`, V1 — nie finance ladder: tabuľka `plugins`
    // nie je obsah knihy, doc 1267 §6). Rovnaká doktrína: migrácie bežia pri
    // štarte stavebníka, zlyhanie uzol nezastaví.
    plugins::apply_registry_migrations(&shared);
    // **WI 561 (F21-B2):** probe sandboxu doplnkov (netns / Landlock) raz pri
    // štarte stavebníka — výsledok sa kešuje (`OnceLock` v `plugins::sandbox`)
    // a hlasný log tak vznikne pri štarte, nie pri prvom behu. Rovnaká
    // doktrína ako migrácie: zlyhanie probe uzol nezastaví (beh beží bez
    // izolácie, flagy v `GET /plugins` sú poctivo false).
    plugins::sandbox::warmup_probes();
    let plugin_rt = plugins::PluginRuntime::auto(shared.clone());
    let ws_state = ws::WsState::new(shared.clone())
        .with_origins(http.origins())
        .with_modules(modules_state.clone());
    // **WI 101 (D-82, rez 1):** media runtime putuje aj do routov modulu —
    // kanál príloh (finance_att_backup) číta a vkladá bloby z toho istého
    // adresára ako media vrstva. `Arc` zdieľa tú istú konfiguráciu, nie
    // jej kópiu; MediaRuntime je lacný Clone (limity + cesta).
    let media_rt = std::sync::Arc::new(media_rt);
    let media_state = media::MediaState::new(shared.clone(), (*media_rt).clone());
    let module_routes = modules::modules_router(modules::ModuleRouterState {
        store: shared.clone(),
        modules: modules_state.clone(),
        media_rt: media_rt.clone(),
    })
    // **WI 564 (MYHSN-94 medzera):** routy modulov dostanú tú istú WS
    // rukoväť ako core API — commit `.mmb` importu po nej pushuje priebeh
    // (MsgType 12 `ImportProgress`, brána capom `"import_progress"`).
    // `api_router_full` má vlastný Extension layer; ten tu nie je
    // duplicitný, lebo táto vrstva sedí len na strom modulov.
    .layer(axum::Extension(Some(ws_state.broadcaster())));
    // **MYHSN-147:** web servírovanie — zapne sa len s vyplneným `[web]
    // root`; mount je normovaný (`/`, `/app`, `app/` → `/app`).
    let web_enabled = web.is_enabled();
    let web_service = web_enabled.then(|| {
        let mount = web.normalized_mount();
        web::WebStatic::new(std::path::Path::new(&web.root), &mount)
    });
    let mut router = Router::new().route("/healthz", get(healthz));
    if !web_enabled {
        // Bez `[web]` koreň zostáva textový info — správanie uzla sa
        // nemení (AC MYHSN-147: absencia sekcie = žiadna zmena).
        router = router.route("/", get(index));
    }
    router = router
        // F14a: API dostane [auth] politiku a rukoväť na WS push zmien role
        // F17a: API dostáva aj register modulov — manifest v /node/info a
        // admin routy musia vidieť ten istý zdroj pravdy ako WS brána.
        // MYHSN-128: a bránu tvorby kanálov ([`caps::CreateGate`]) — okná
        .merge(api::api_router_full(
            shared.clone(),
            auth,
            Some(ws_state.broadcaster()),
            modules_state.clone(),
            gate,
        ))
        .merge(module_routes)
        .merge(ws::ws_router(ws_state))
        .merge(media::media_router(media_state))
        .merge(calls::calls_router(calls_state.clone()))
        // **WI 555 (F21-B):** správa doplnkov `/plugins` — admin-only
        // (`require_admin` v handleri), transportný strop tela má ruta sama.
        .merge(plugins::admin_router(shared.clone()))
        .layer(axum::Extension(calls_state))
        // **WI 555:** runtime hostiteľa doplnkov (semafor 2 behy + fronta +
        // `converted_ref`) — extractori ho vidia na všetkých routách tohto
        // routera, teda aj na `/m/finance/*` convert ceste.
        .layer(axum::Extension(plugin_rt))
        // **WI 95 (MYHSN-91):** každá 413 uzla ide do našej obálky
        // `{"error":…, "code":"payload_too_large","limit_bytes":…}` — nie
        // len stráže v handleroch, ale aj rejection **limitnej vrstvy**
        // (axum odmietne telo nad stropom skôr, než handler začne). Vrstva
        // je na celom zloženom routeri, teda platí pre všetky routy
        // (`api`, `/m/`, WS upgrade, médiá, hovory) naraz. CORS je nad ňou,
        // takže obálka dostane CORS hlavičky ako každá iná odpoveď.
        .layer(axum::middleware::from_fn(api::payload_too_large_envelope));
    if let Some(service) = web_service {
        // **MYHSN-147:** statické servírovanie je `fallback_service` —
        // chytá LEN cesty bez explicitnej routy, takže API má prednosť
        // štruktúrou: registrovaná ruta vždy vyhrá nad fallbackom.
        router = router.fallback_service(service);
    }
    // POSLEDNÁ `.layer()` = najvrchnejšia (F12d, MYHSN-47) — viď higher
    // dokumentácia. WS kontrola `Origin` je samostatná, lebo WS nepodlieha
    // CORS špecifikácii ([`cors`]). Platí aj pre statické odpovede —
    // web apka na inom origine dostane ACAO ako každá iná odpoveď.
    router.layer(http.cors_layer())
}
