//! Binárka uzla — tenký spúšťač nad knižnicou [`node`].
//!
//! Konfigurácia z TOML, logging tracing, otvorenie úložne a bind. Router
//! stavia [`node::build_router`] (zdieľaný s integrnými testmi).

//! Konfigurácia je v [`node::config`] (MYHSN-128): binárka aj integrné
//! testy ju čítajú tým istým typom, takže test s reálnym TOMLom operátora
//! testuje skutočný štart, nie repliku štruktúry.

use axum::Router;
use node::config::load_config;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

#[tokio::main]
async fn main() {
    // Logging: tracing + env filter (RUST_LOG, default info).
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .init();

    // MYHSN-124: neplatný (existujúci) TOML = uzol neštartuje. Chyba ide
    // na stderr aj do logu a proces končí nenulovo — nikdy nie s nulovým
    // kódom, aby systemd/monitoring rozlíšil zlú konfiguráciu od úspechu.
    //
    // Návratový kód 78 = EX_CONFIG zo sysexits.h: štandardizovaný kód pre
    // „chybu v konfiguračnom súbore“. Voľba pred `1`: 78 je zámerne
    // odlišný od ostatných fatálnych ciest v tomto súbore (úloža/bind → 1),
    // takže operátor a systemd (`SuccessExitStatus`, Condition*ExitCode)
    // rozlíši „zlý TOML“ od prevádzkovej chyby bez čítania textu.
    let cfg = match load_config() {
        Ok(cfg) => cfg,
        Err(e) => {
            tracing::error!(path = %e.path, error = %e.message, "neplatná konfigurácia — uzol neštartuje");
            // aj na stderr: pri štarte mimo systemd (shell, CI) musí človek
            // chybu vidieť bez ohľadu na RUST_LOG / formát tracingu.
            eprintln!("myhsn-node: {e}");
            std::process::exit(78);
        }
    };
    // MYHSN-124 (krit. 2): efektívne `listen` a `data_dir` sa tlačia
    // viditeľne hneď pri štarte — operátor hneď vidí, na čom uzol reálne
    // beží, či už config prišiel zo súboru, alebo z východzích hodnôt.
    tracing::info!(
        listen = %cfg.listen,
        data_dir = %cfg.data_dir,
        "efektívna konfigurácia uzla (listen, data_dir)"
    );

    // Úloža (B2): otvor SQLite, aplikuj migrácie, priprav zdieľaný stav.
    let db_path = cfg.db_path();
    let store = match node::store::Store::open(&db_path) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!(path = %db_path.display(), error = %e, "úloža sa nedá otvoriť");
            std::process::exit(1);
        }
    };
    tracing::info!(
        path = %db_path.display(),
        schema = store.schema_version().unwrap_or(0),
        journal = %store.journal_mode().unwrap_or_default(),
        "úloža otvorená"
    );
    // ID uzla = verejný kľúč operačnej pečiatky (D-27); vyžiadam ho hneď
    // pri štarte, aby sa generoval raz a bol stabilný.
    let shared: node::api::SharedStore = Arc::new(Mutex::new(store));
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        match s.node_id() {
            Ok(id) => tracing::info!(node_id = %myhsn_core::record::to_hex(&id), "ID uzla"),
            Err(e) => tracing::warn!(error = %e, "ID uzla sa nedá zistiť"),
        }
    }

    // F17a (MYHSN-71, D-38): migrácie modulov **neprebiehajú** tu. Jadro
    // naštartovalo (`user_version` migrácie bežia vnútri `Store::open`) a
    // modulové migrácie viaže `node::modules::start_modules` na stavebník
    // routeru — volá ho [`node::build_router_with_web`] nižšie, takže
    // rovnaká inicializácia platí pre produkčný uzol aj pre integrné testy.
    // Zlyhanie modulovej migrácie uzol **nezastaví**: modul dostane
    // `state = error`, zostane vypnutý a uzol slúži ďalej (rovnako tak
    // „modul je novší než binárka“).

    // F14a (MYHSN-56): systémový kanál auditu rolí + bootstrap prvého
    // admina. Kanál vytvoríme raz (idempotentné, id držíme v meta — O5);
    // bootstrap povýši účet z `[auth] bootstrap_admin`, ak uzol ešte
    // admina nemá (O2 — rieši aj migráciu DB, kde účet existuje skôr).
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        match s.ensure_system_channel() {
            Ok(id) => {
                tracing::info!(
                    channel = %myhsn_core::record::to_hex(&id),
                    "systémový kanál rolí pripravený (F14a)"
                )
            }
            Err(e) => tracing::warn!(error = %e, "systémový kanál sa nedá pripraviť"),
        }
        // WI 102 (D-89): predvolený diskusný kanál „Všeobecné“. Apka
        // systémový kanál skrýva, takže bez neho je domov na čerstvom uzle
        // prázdny. Vznikne len ak uzol nemá žiadny diskusný kanál —
        // idempotentné a aditívne, existujúce kanály sa nemenia
        // (`Store::ensure_default_discussion_channel`).
        match s.ensure_default_discussion_channel() {
            Ok(Some(id)) => tracing::info!(
                channel = %myhsn_core::record::to_hex(&id),
                "predvolený diskusný kanál pripravený (WI 102)"
            ),
            Ok(None) => {}
            Err(e) => tracing::warn!(error = %e, "predvolený diskusný kanál sa nedá pripraviť"),
        }
        if let Some(name) = cfg.auth.bootstrap_admin.as_deref() {
            match s.bootstrap_admin_at_startup(name) {
                Ok(true) => tracing::info!(
                    account = %name,
                    "bootstrap_admin povýšený na admina ([auth] bootstrap_admin, F14a)"
                ),
                Ok(false) => {
                    let exists = s
                        .account_by_username(name.trim())
                        .map(|a| a.is_some())
                        .unwrap_or(false);
                    if exists {
                        tracing::info!(
                            account = %name,
                            "bootstrap_admin preskočený — uzol už má admina"
                        )
                    } else {
                        tracing::info!(
                            account = %name,
                            "bootstrap_admin účet ešte neexistuje — povýši sa pri registrácii"
                        )
                    }
                }
                Err(e) => tracing::warn!(error = %e, "bootstrap_admin zlyhal"),
            }
        }
        // O11: runtime override tieni TOML — povieme to operátorovi,
        // aby nečudoval prečo `[auth]` nemá efekt
        if let Ok(Some(p)) = s.policy_override() {
            if p != cfg.auth.registration_policy.as_str() {
                tracing::warn!(
                    override_policy = %p,
                    config_policy = %cfg.auth.registration_policy,
                    "registrácia sa riadi override z /admin/settings, nie TOML [auth]"
                );
            }
        }
        tracing::info!(
            registration_policy = %cfg.auth.registration_policy,
            bootstrap_admin = %cfg.auth.bootstrap_admin.as_deref().unwrap_or("-"),
            "F14a: rolový systém aktívny"
        );
    }

    // Médium (B7/MYHSN-9, D-33): vyrieš adresár blobov a limity z [media].
    let media_rt = node::media::MediaRuntime::from_config(&cfg.media, &cfg.data_dir);
    tracing::info!(
        dir = %media_rt.dir.display(),
        max_upload = media_rt.max_upload_bytes,
        max_per_account = media_rt.max_bytes_per_account,
        ttl = media_rt.ephemeral_ttl_secs,
        cover_max = media_rt.cover_max_bytes,
        avatar_max = media_rt.avatar_max_bytes,
        "media povolené (POST/GET /media, PUT/DELETE cover+avatar)"
    );

    // Sweep pri štarte (B8, doc 24 krok 7): zotavenie z pádu medzi zápisom
    // súboru a commitom — zmazať .tmp súbory, súbory bez riadka a trvalé
    // riadky bez ukazovateľa.
    let sweep = node::media::sweep_orphans(&shared, &media_rt);
    if sweep.tmp_files + sweep.orphan_files + sweep.orphan_rows > 0 {
        tracing::info!(
            tmp = sweep.tmp_files,
            orphan_files = sweep.orphan_files,
            orphan_rows = sweep.orphan_rows,
            "media sweep vyčistil siroty"
        );
    }

    // Hovory (F10a): managed spustí supervízora LiveKitu (stiahnutie,
    // potomok, health, backoff); external len sondu; off nič.
    let (calls_state, calls_handle) =
        node::calls::CallsState::start(&cfg.calls, &cfg.data_dir, &cfg.listen, shared.clone());

    // MYHSN-128: strop group kanálov na účet + rate-limit `POST /channels`.
    // Brána je **jedna na uzol** (zdieľané klzné okná), čísla idú z
    // `[channels]`; absencia sekcie = 50 / 10 / 20.
    let gate = Arc::new(node::caps::CreateGate::new(cfg.channels.clone()));
    tracing::info!(
        max_group_channels_per_account = cfg.channels.max_group_channels_per_account,
        create_per_minute_account = cfg.channels.create_per_minute_account,
        create_per_minute_ip = cfg.channels.create_per_minute_ip,
        "MYHSN-128: stropy tvorby kanálov aktívne ([channels])"
    );

    // Router stavia lib (zhodný s integrnými testami): healthz, REST, WS,
    // media + calls + voliteľné servírovanie web apky ([web], MYHSN-147).
    // MYHSN-147 (WI 584): web servírovanie je VOLITEĽNÉ — bez `[web] root`
    // zostáva správanie uzla presne ako predtým (textový GET /, žiadne
    // statické súbory). Log pri zapnutí je dôkaz pre operátora, na akej
    // ceste apka beží; pri vypnutí je ticho (žiadna nová šumová vetva).
    if cfg.web.is_enabled() {
        let root = std::path::Path::new(&cfg.web.root);
        if !root.is_dir() {
            tracing::warn!(
                root = %cfg.web.root,
                "[web] root neexistuje alebo nie je adresár — statické súbory budú 404"
            );
        }
        tracing::info!(
            root = %cfg.web.root,
            mount = %cfg.web.normalized_mount(),
            "web serving zapnuté ([web]) — web apka aj API na jednom origine (MYHSN-147)"
        );
    }
    let app: Router = node::build_router_with_web(
        shared,
        media_rt,
        calls_state,
        &cfg.http,
        Arc::new(cfg.auth),
        node::modules::ModulesState::builtin(cfg.modules),
        gate,
        cfg.web,
    );
    // F12d (MYHSN-47): mriežka HTTP vrstvy patrí do štartovacieho logu —
    // je to dôkaz, aké originy uzol akceptuje (REST CORS aj WS `Origin`),
    // bez toho aby sme museli čítať konfiguráciu od operátora z logu.
    tracing::info!(
        allowed_origins = %cfg.http.origins().join(","),
        "HTTP vrstva: CORS + WS Origin kontrola ([http] allowed_origins)"
    );

    let listener = match tokio::net::TcpListener::bind(&cfg.listen).await {
        Ok(l) => l,
        Err(e) => {
            tracing::error!(listen = %cfg.listen, error = %e, "bind zlyhal");
            std::process::exit(1);
        }
    };

    tracing::info!(listen = %cfg.listen, data_dir = %cfg.data_dir, "uzol spustený (B2–B5)");
    // ConnectInfo<SocketAddr> slúži WS logovaniu (MYHSN-19): peer IP sa
    // loguje na DEBUG. Integrné testy volajú build_router s plain serve —
    // tam ConnectInfo chýba a handler s tým počíta (Option).
    let serve = app.into_make_service_with_connect_info::<SocketAddr>();
    // Shutdown (F10a): pri SIGINT/SIGTERM najprv zastav LiveKit potomka
    // (SIGTERM / Job Object), až potom koniec procesu. Nie graceful
    // shutdown axum — dlhé WS relácie by ho blokovali; správanie REST/WS
    // pri ukončení ostáva ako predtým (proces skončí).
    let exit_code = tokio::select! {
        res = axum::serve(listener, serve) => match res {
            Ok(()) => 0,
            Err(e) => {
                tracing::error!(error = %e, "server zlyhal");
                1
            }
        },
        _ = shutdown_signal() => {
            tracing::info!("signál ukončenia — zastavujem uzol");
            0
        }
    };
    if let Some(handle) = calls_handle {
        handle.stop().await;
    }
    if exit_code != 0 {
        std::process::exit(exit_code);
    }
}

/// Ctrl-C všade, na unixe aj SIGTERM (systemd, docker stop).
async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(e) = tokio::signal::ctrl_c().await {
            tracing::warn!(error = %e, "Ctrl-C handler sa nedá nainštalovať");
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(e) => {
                tracing::warn!(error = %e, "SIGTERM handler sa nedá nainštalovať");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = term => {},
    }
}

// ---------------------------------------------------------------------------
// MYHSN-124: konfigurácia uzla nesmie ticho spadnúť na východzie hodnoty.
// Unit testy žijú v binárnom targete (NodeConfig je súkromný pre main.rs);
// návratový kód procesu testuje integrný test `tests/config_hardfail.rs`.
// ---------------------------------------------------------------------------
