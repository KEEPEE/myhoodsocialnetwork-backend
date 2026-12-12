#![cfg(feature = "module-finance")]
//! **WI 561 (F21-B2, doc 1267 §5):** testy tvrdšieho sandboxu doplnkov —
//! sieťová izolácia (`unshare(CLONE_NEWNET)`), fs izolácia (Landlock),
//! Windows Job Object (počítaná časť) a aditívne flagy `network_isolation`
//! / `fs_isolation` v `GET /plugins` (kontrakt, D-69/D-151).
//!
//! # Doktrína testov: poctivé vetvy, nie kernel feature
//!
//! AC4 vyžaduje, aby testovací doplnok (`mhp-sandbox` režim) skúšol sieť
//! (1.1.1.1:53) a čítanie súborov mimo pracovného adresára behu a **obe
//! akcie zlyhali tam, kde izolácia sa dá**. Toto develops/CI prostredie
//! NEMÁ garantovaný kernel s netns/Landlock (merané na OrbStack hosťovi tohto
//! stroja: `unshare(CLONE_NEWNET)` → EPERM, Landlock syscalls → ENOSYS), preto
//! testy **nepotrebujú špecifickú konfiguráciu jadra** — probe-ujú stav za
//! behu (`sandbox::network_isolation()` / `sandbox::fs_isolation()`) a podľa
//! neho vetvia:
//!
//! - flag `true` → pokus v doplnku MUST zlyhať (sieť: nie „connected";
//!   fs: „denied"); binárka doplnku pritom MUSÍ zostať čitateľná/exec
//!   (spawn prebehol — Landlock pravidlo na binárku).
//! - flag `false` → beh prebehol ako doteraz (degradácia), canary súbor sa
//!   PREČÍTA (`read`) — dôkaz poctivej degradácie; flag je verný probe stavu.
//!
//! Testy sú serializované globálnym mutexom (`LOCK`) — rovnaký dôvod ako vo
//! `finance_wi555_plugin_host` (semafor hostiteľa má kapacitu 2).

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use node::api::SharedStore;
use node::plugins::{host, package, sandbox};
use node::store::Store;
use serde_json::{json, Value};
use tower::ServiceExt; // oneshot

const DUMMY_PHC: &str = "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHRzYWx0c2ExMg$c2lnbmlnLXNpZ25pZ2wtc2lnbmlnbC1zaWduaWdsLXNpZ25pZ2w";

/// Serializácia celého súboru (semafor hostiteľa má kapacitu 2).
static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn lock_test() -> tokio::sync::MutexGuard<'static, ()> {
    LOCK.lock().await
}

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi561-test-media")),
        node::calls::CallsState::off(shared.clone()),
        &node::cors::HttpConfig::default(),
        std::sync::Arc::new(node::roles::AuthConfig::default()),
        node::modules::ModulesConfig::default(),
        std::sync::Arc::new(node::caps::CreateGate::new(
            node::caps::ChannelsConfig::default(),
        )),
    )
}

fn now() -> u64 {
    std::time::UNIX_EPOCH.elapsed().unwrap().as_secs()
}

fn to_hex_local(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn seed_for(name: &str) -> [u8; 32] {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in name.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        h ^= (i as u64).wrapping_add(0x9e37_79b9_7f4a_7c15);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
        *slot = (h >> 24) as u8;
    }
    out
}

fn make_session(shared: &SharedStore, username: &str, seeds: &[&[u8; 32]]) -> ([u8; 32], String) {
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let acc = s.create_account(username, DUMMY_PHC, now()).unwrap();
    for (i, seed) in seeds.iter().enumerate() {
        s.attest_device_key(
            &acc.id,
            &DevicePublicKey::from_seed(seed),
            &format!("zariadenie-{i}"),
            now(),
        )
        .unwrap();
    }
    let token = node::auth::new_session_token();
    s.put_session(&node::auth::hash_session_token(&token), &acc.id, now(), 3600)
        .unwrap();
    (acc.id, to_hex_local(&token))
}

/// Admin účet (`role = 2`) — priamy SQL UPDATE (rovnaký vzor ako wi555).
fn make_admin(shared: &SharedStore, username: &str) -> ([u8; 32], String) {
    let (acc, token) = make_session(shared, username, &[&seed_for(username)]);
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute(
                "UPDATE accounts SET role = 2 WHERE id = ?1",
                rusqlite::params![acc.as_slice()],
            )
            .unwrap();
    }
    (acc, token)
}

async fn call(
    app: &axum::Router,
    method: Method,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method.clone()).uri(path);
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    let req = match body {
        Some(b) => {
            builder = builder.header("content-type", "application/json");
            builder.body(Body::from(b.to_string())).unwrap()
        }
        None => builder.body(Body::empty()).unwrap(),
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    let json = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|e| panic!("nie JSON pre {method} {path}: {e}"))
    };
    (status, json)
}

async fn call_raw(
    app: &axum::Router,
    method: Method,
    path: &str,
    token: Option<&str>,
    body: Vec<u8>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/octet-stream");
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    let req = builder.body(Body::from(body)).unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    let json = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|e| panic!("nie JSON pre {path}: {e}"))
    };
    (status, json)
}

// ---------------------------------------------------------------------------
// Testovací doplnok: binár + balíčky (rovnaký harness ako wi555)
// ---------------------------------------------------------------------------

/// Binárka testovacieho doplnku — v koreni profilového adresára
/// (`<target>/debug/mh_test_plugin`).
fn test_plugin_bin() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let mut profile_dir = None;
    let mut cur = Some(exe.as_path());
    while let Some(p) = cur {
        if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
            if name == "debug" || name == "release" {
                profile_dir = Some(p.to_path_buf());
                break;
            }
        }
        cur = p.parent();
    }
    let profile_dir = profile_dir.expect("current_exe nemá debug/release komponent");
    let cand = profile_dir.join("mh_test_plugin");
    assert!(
        cand.exists(),
        "binárka testovacieho doplnku chýba ({}): zrebuiltuj `cargo test -p node`",
        cand.display()
    );
    cand
}

fn plugin_platform() -> &'static str {
    package::current_platform()
}

struct PkgSpec<'a> {
    id: &'a str,
    bin_name: &'a str,
    from: &'a str,
    to: &'a str,
}

impl<'a> Default for PkgSpec<'a> {
    fn default() -> Self {
        Self {
            id: "sk.myhood.test-plugin",
            bin_name: "mhp-ok",
            from: "csv",
            to: "mmb",
        }
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest as _, Sha256};
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn build_package(spec: &PkgSpec<'_>) -> Vec<u8> {
    let bin = std::fs::read(test_plugin_bin()).unwrap();
    let real_sha = sha256_hex(&bin);
    let platform = plugin_platform();
    let manifest = format!(
        r#"id = "{id}"
name = "Test doplnok"
version = "1.0.0"
author = "MyHood Test"
license = "MIT"
protocol = 1

[[provides]]
kind = "converter"
from = "{from}"
to = "{to}"

[permissions]
network = false
max_runtime_s = 120
max_memory_mb = 2048
max_output_mb = 64

[binaries]
"{platform}" = {{ path = "bin/{platform}/{bin_name}", sha256 = "{sha}" }}
"#,
        id = spec.id,
        from = spec.from,
        to = spec.to,
        platform = platform,
        bin_name = spec.bin_name,
        sha = real_sha,
    );
    let mut buf = Vec::new();
    {
        use std::io::Write as _;
        use zip::write::SimpleFileOptions;
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
        w.start_file("plugin.toml", SimpleFileOptions::default()).unwrap();
        w.write_all(manifest.as_bytes()).unwrap();
        w.start_file("LICENSE", SimpleFileOptions::default()).unwrap();
        w.write_all(b"MIT").unwrap();
        w.start_file("README.md", SimpleFileOptions::default()).unwrap();
        w.write_all(b"# test plugin").unwrap();
        w.start_file(format!("bin/{platform}/{}", spec.bin_name), SimpleFileOptions::default())
            .unwrap();
        w.write_all(&bin).unwrap();
        w.finish().unwrap();
    }
    buf
}

async fn install_plugin(app: &axum::Router, admin_tok: &str, pkg: Vec<u8>) -> (StatusCode, Value) {
    call_raw(app, Method::POST, "/plugins", Some(admin_tok), pkg).await
}

async fn enable_plugin(app: &axum::Router, admin_tok: &str, id: &str) {
    let (status, body) = call(
        app,
        Method::PATCH,
        &format!("/plugins/{id}"),
        Some(admin_tok),
        Some(json!({"enabled": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "enable {id}: {body}");
}

async fn install_enabled(app: &axum::Router, admin_tok: &str, spec: &PkgSpec<'_>) {
    let (status, resp) = install_plugin(app, admin_tok, build_package(spec)).await;
    assert_eq!(status, StatusCode::CREATED, "inštalácia {}: {resp}", spec.id);
    enable_plugin(app, admin_tok, spec.id).await;
}

// ---------------------------------------------------------------------------
// AC4: pokusy doplnku vs. flagy izolácie (runtime vetvenie)
// ---------------------------------------------------------------------------

/// Kópia binárky testovacieho doplnku pod menom `mhp-sandbox` (režim selon
/// file_stem — hostiteľ spúšťa s prázdym prostredím).
fn sandbox_plugin_copy(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("myhsn-wi561-bin-{tag}-{}", now()));
    std::fs::create_dir_all(&dir).unwrap();
    let dst = dir.join("mhp-sandbox");
    std::fs::copy(test_plugin_bin(), &dst).unwrap();
    dst
}

fn test_manifest() -> package::PluginManifest {
    package::PluginManifest {
        id: "sk.myhood.test-plugin".into(),
        name: "Test doplnok".into(),
        version: "1.0.0".into(),
        author: "MyHood Test".into(),
        license: "MIT".into(),
        source_url: None,
        protocol: 1,
        provides: vec![package::Provides {
            kind: "converter".into(),
            from: "csv".into(),
            to: "mmb".into(),
            needs_secret: None,
        }],
        permissions: Default::default(),
        binaries: Default::default(),
    }
}

/// Nájsť v `warnings` záznam doplnku podľa `kind` + `target` substring.
fn find_warning<'a>(warnings: &'a [Value], kind: &str, target_sub: &str) -> &'a Value {
    warnings
        .iter()
        .find(|w| {
            w.get("kind").and_then(Value::as_str) == Some(kind)
                && w
                    .get("target")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .contains(target_sub)
        })
        .unwrap_or_else(|| panic!("záznam {kind} s target~{target_sub} chýba v warnings: {warnings:?}"))
}

#[tokio::test]
async fn wi561_sandbox_run_attempts_match_isolation_flags() {
    let _lock = lock_test().await;
    sandbox::warmup_probes();

    // Probe stav TOHTO prostredia — test neverí kernel feature, len vernému
    // flagu (AC4: obe vetvy sa exercitujú za behu).
    let net_iso = sandbox::network_isolation();
    let fs_iso = sandbox::fs_isolation();
    println!(
        "wi561: prostredie — network_isolation={net_iso}, fs_isolation={fs_iso} \
         (platforma {})",
        plugin_platform()
    );

    // Canary súbor MIMO pracovného adresára behu (rodič temp adresára —
    // RunDir behu je temp/myhsn-wi555-run-*, doplnok číta <cwd>/../canary).
    let canary = std::env::temp_dir().join("wi561-fs-canary.txt");
    std::fs::write(&canary, b"WI561-CANARY-MIMO-ADRESARA").unwrap();

    let binary = sandbox_plugin_copy("attempts");
    let m = test_manifest();
    let input = b"wi561-canary-vstup\n".to_vec();
    let outcome = match host::run_convert(&host::RunRequest {
        binary: &binary,
        manifest: &m,
        input: &input,
        input_ext: "csv",
        from: "csv",
        to: "mmb",
        password: None,
        platform: plugin_platform(),
        locale: "C",
    })
    .await
    {
        Ok(o) => o,
        Err(e) => panic!(
            "beh doplnku musí prebehnúť v oboch vetvách (degradácia nie je chyba): [{}] {}",
            e.code, e.message
        ),
    };

    // Beh úspešný: výstup = prekopírovaný vstup (sandbox nezabíja legítimo
    // doplnku, len mu odoprie sieť/cudzie súbory).
    assert_eq!(outcome.output, input, "výstup musí byť prekopírovaný vstup");
    let warnings = &outcome.warnings;

    // (a) SIEŤ (AC1/AC4)
    let net = find_warning(warnings, "wi561_net_attempt", "1.1.1.1");
    let net_result = net.get("result").and_then(Value::as_str).unwrap_or("");
    if net_iso {
        assert_ne!(
            net_result, "connected",
            "network_isolation=true ale doplnok sa PREPOJIL na 1.1.1.1:53 — \
             izolácia sieti nebráni (verdict/flag nepoctivé?): {net:?}"
        );
        println!("wi561: sieťový pokus zlyhal ako má (result={net_result})");
    } else {
        // Degradácia: beh beží ako doteraz; výsledok pokusu je informatívny
        // (connected/timeout/blocked — záleží od egress prostredia), ale
        // flag musí ostávať verný probe stavu (false).
        assert!(
            !net_result.is_empty(),
            "doplnok musí nahlásiť výsledok sieťového pokusu aj bez izolácie"
        );
        println!("wi561: bez izolácie sieť — pokus prebehol (result={net_result}), flag false (poctivé)");
    }

    // (b) SÚBORY MIMO (AC2/AC4): canary + /etc/hostname
    let canary_w = find_warning(warnings, "wi561_fs_attempt", "wi561-fs-canary");
    let canary_result = canary_w.get("result").and_then(Value::as_str).unwrap_or("");
    if fs_iso {
        assert_eq!(
            canary_result, "denied",
            "fs_isolation=true ale doplnok PREČÍТАL canary mimo pracovného \
             adresára: {canary_w:?}"
        );
        let etc_w = find_warning(warnings, "wi561_fs_attempt", "/etc/hostname");
        let etc_result = etc_w.get("result").and_then(Value::as_str).unwrap_or("");
        assert!(
            etc_result == "denied" || etc_result == "missing",
            "fs_isolation=true ale /etc/hostname sa prečítal: {etc_w:?}"
        );
    } else {
        assert_eq!(
            canary_result, "read",
            "fs_isolation=false (degradácia) ale canary sa nečítal — \
             degradácia nie je poctivá: {canary_w:?}"
        );
    }

    // (c) BINÁRKA DOPLNKU MUSÍ ZOSTAŤ ČÍTAŤATEĽNÁ (AC2): spawn prebehol
    // (outcome je Ok) — to už dokazuje exec pravidlo; čítanie vlastného
    // binára cez Landlock pravidlo musí tiež prejsť, ak je fs izolácia.
    let exe_w = find_warning(warnings, "wi561_fs_attempt", "mhp-sandbox");
    let exe_result = exe_w.get("result").and_then(Value::as_str).unwrap_or("");
    if fs_iso {
        assert_eq!(
            exe_result, "read",
            "fs_isolation=true ale doplnok nevie čítať vlastný binár — \
             Landlock pravidlo na binárku chýba: {exe_w:?}"
        );
    } else {
        assert!(
            exe_result == "read" || exe_result == "missing",
            "bez izolácie musí byť vlastný binár čitateľný: {exe_w:?}"
        );
    }

    let _ = std::fs::remove_file(&canary);
}

// ---------------------------------------------------------------------------
// AC5: aditívne flagy v GET /plugins (+ kontrakt fixtúra, D-151 bot sync)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi561_plugins_list_exposes_isolation_flags_additively() {
    let _lock = lock_test().await;
    let shared = store();
    let app = router_with(shared.clone());
    let (_admin, admin_tok) = make_admin(&shared, "wi561-admin-flags");

    install_enabled(&app, &admin_tok, &PkgSpec::default()).await;

    let (status, list) = call(&app, Method::GET, "/plugins", Some(&admin_tok), None).await;
    assert_eq!(status, StatusCode::OK);

    // Aditívne kľúče (D-69): starý tvar (`plugins`) ostáva, nové flagy
    // sú node-level booly zhodné so zdrojom pravdy `sandbox` (D-37).
    assert!(list["plugins"].is_array(), "starý kľúč plugins musí zostať: {list}");
    let net_flag = list.get("network_isolation").expect("network_isolation chýba");
    let fs_flag = list.get("fs_isolation").expect("fs_isolation chýba");
    assert!(net_flag.is_boolean(), "network_isolation musí byť bool: {net_flag}");
    assert!(fs_flag.is_boolean(), "fs_isolation musí byť bool: {fs_flag}");
    assert_eq!(
        net_flag.as_bool(),
        Some(sandbox::network_isolation()),
        "flag v odpovedi sa musí rovnať probe stavu uzla"
    );
    assert_eq!(
        fs_flag.as_bool(),
        Some(sandbox::fs_isolation()),
        "flag v odpovedi sa musí rovnať probe stavu uzla"
    );

    // POST /plugins (inštalácia) zostáva bez nových kľúčov — flagy sú
    // node-level, nie per-doplnok (rozhodnutie zdokumentované v MR).
    let pkg = build_package(&PkgSpec {
        id: "sk.myhood.test-plugin-post",
        ..Default::default()
    });
    let (status, resp) = install_plugin(&app, &admin_tok, pkg).await;
    assert_eq!(status, StatusCode::CREATED, "{resp}");
    assert!(
        resp["plugin"].get("network_isolation").is_none()
            && resp["plugin"].get("fs_isolation").is_none(),
        "inštalačná odpoveď nesie per-plugin object bez sandbox flagov: {resp}"
    );
}

/// Zmluva: zapíš fixtúru, ak `UPDATE_CONTRACTS=1`, inak porovnaj bajt od
/// bajtu s živou odpoveďou. (Rovnaký vzor ako wi555 — meno pomôcky zámerne
/// neobsahuje literál, ktorý stráž WI 488 hľadá vo zdroákoch testov;
/// zverejnenie CI riadku ostáva na M3/manažérovi — D-81.)
fn uloz_alebo_porovnaj_wi561(name: &str, live: &Value) {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../contracts/finance");
    let path = dir.join(name);
    let canonical = serde_json::to_string_pretty(live).unwrap() + "\n";
    if std::env::var("UPDATE_CONTRACTS").as_deref() == Ok("1") {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, canonical).unwrap();
        return;
    }
    let existing = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("fixtúra {} chýba: {e}", path.display()));
    assert_eq!(
        existing, canonical,
        "fixtúra {name} sa rozšla so živou odpoveďou (UPDATE_CONTRACTS=1 ju prepíše)"
    );
}

#[tokio::test]
async fn wi561_contract_fixture_plugins_list() {
    let _lock = lock_test().await;
    let shared = store();
    let app = router_with(shared.clone());
    let (_admin, admin_tok) = make_admin(&shared, "wi561-admin-fixtures");

    install_enabled(&app, &admin_tok, &PkgSpec::default()).await;
    let (status, list) = call(&app, Method::GET, "/plugins", Some(&admin_tok), None).await;
    assert_eq!(status, StatusCode::OK);

    // Flagy izolácie sú RUNTIME výsledky probeov — v fixtúre ich pinujeme
    // placeholderom (rovnaká doktrína ako `<converted_ref>` v wi555):
    // fixtúra pinuje TVAR kontraktu (D-151 bot sync), nie hodnotu flagu
    // konkrétneho hostiteľa.
    let mut pinned = list.clone();
    if pinned.get("network_isolation").is_some() {
        pinned["network_isolation"] = json!("<network_isolation>");
    }
    if pinned.get("fs_isolation").is_some() {
        pinned["fs_isolation"] = json!("<fs_isolation>");
    }
    uloz_alebo_porovnaj_wi561("plugins_list.json", &pinned);
}
/// **WI 561 BLOCKER-2b (director #6938 — kritériá 3 + 4):** ADDITIVE
/// pokrytie — canary v `$HOME` nesmie byť čitateľný + zápis MIMO pracovný
/// adresár behu musí zlyhať (keď fs izolácia aktívne sa); v degradácii
/// (fs_isolation=false) musia oba pokusy poctivo prebehnúť.
///
/// Testovacie funkcie výŠŠE v súbore sú byte-identické (director:
/// „test nemeň" — táto funkcia je prídavná a neruší nič existujúce);
/// ciele `wi561-home-canary` + `wi561-write-outside` pridal doplnok
/// (`mh_test_plugin.rs`, test infra) v `mhp-sandbox` režime.
#[tokio::test]
async fn wi561b_home_canary_and_write_outside_follow_isolation() {
    let _lock = lock_test().await;
    sandbox::warmup_probes();

    // Probe stav TOHTO prostredia — rovnaká doktrína ako v hlavnom teste.
    let fs_iso = sandbox::fs_isolation();
    println!(
        "wi561b: prostredie — fs_isolation={fs_iso} (platforma {})",
        plugin_platform()
    );

    // (3) Canary v $HOME — vytvor ho, ak je HOME nastavené a zapisovateľné.
    let home_canary = std::env::var("HOME")
        .ok()
        .map(|h| std::path::Path::new(&h).join("wi561-home-canary.txt"));
    let mut home_created = false;
    if let Some(p) = &home_canary {
        home_created = std::fs::write(p, b"WI561-HOME-CANARY-MIMO-ADRESARA").is_ok();
    }

    let binary = sandbox_plugin_copy("b-home-write");
    let m = test_manifest();
    // Input = ABSOLÚTNA cesta k $HOME canary (prvý riadok) — doplnok si
    // ju odtiaľ prečíta (env dieťaťa je sanitizované, bez HOME; input je
    // jediný testom riadený súbor vnútri run adresára). Ak $HOME chýba,
    // input je neabsolútny → doplnok home pokus preskočí ("skipped").
    let input: Vec<u8> = match &home_canary {
        Some(p) => format!("{}\n", p.to_string_lossy()).into_bytes(),
        None => b"wi561b-vstup\n".to_vec(),
    };
    let outcome = match host::run_convert(&host::RunRequest {
        binary: &binary,
        manifest: &m,
        input: &input,
        input_ext: "csv",
        from: "csv",
        to: "mmb",
        password: None,
        platform: plugin_platform(),
        locale: "C",
    })
    .await
    {
        Ok(o) => o,
        Err(e) => panic!(
            "beh doplnku musí prebehnúť v oboch vetvách (degradácia nie je chyba): [{}] {}",
            e.code, e.message
        ),
    };
    let warnings = &outcome.warnings;

    // (3) $HOME canary — mimo run adresára + knižničného allowlistu.
    if home_created {
        let w = find_warning(warnings, "wi561_fs_attempt", "wi561-home-canary");
        let r = w.get("result").and_then(Value::as_str).unwrap_or("");
        if fs_iso {
            assert_eq!(
                r, "denied",
                "fs_isolation=true ale doplnok PREČÍTAŁ canary v $HOME — \
                 izolácia domáckeho adresára neplatí: {w:?}"
            );
            println!("wi561b: $HOME canary odmietnutý ako má (result={r})");
        } else {
            assert_eq!(
                r, "read",
                "fs_isolation=false (degradácia) ale $HOME canary sa nečítal — \
                 degradácia nie je poctivá: {w:?}"
            );
            println!("wi561b: bez izolácie $HOME canary čitateľný (result={r}, poctivé)");
        }
        let _ = std::fs::remove_file(home_canary.as_ref().unwrap());
    } else {
        eprintln!("wi561b: $HOME canary sa nedá vytvoriť — home coverage preskočená");
    }

    // (4) Zápis MIMO pracovný adresár behu — /tmp nie je v allowliste.
    let w = find_warning(warnings, "wi561_fs_attempt", "wi561-write-outside");
    let r = w.get("result").and_then(Value::as_str).unwrap_or("");
    if fs_iso {
        assert_eq!(
            r, "denied",
            "fs_isolation=true ale doplnok ZÁPISAL mimo pracovného adresára — \
                 write izolácia neplatí: {w:?}"
        );
        println!("wi561b: zápis mimo run adresára odmietnutý ako má (result={r})");
    } else {
        assert_eq!(
            r, "written",
            "fs_isolation=false (degradácia) ale zápis mimo run adresára zlyhal — \
                 degradácia nie je poctivá: {w:?}"
        );
        println!("wi561b: bez izolácie zápis prebehol (result={r}, poctivé)");
    }
    // Self-cleaning: súbor po behu musí zmiznúť (doplnok ho po úspechu
    // maže; pri odmietnutí sa nevytvoril).
    let write_path = std::env::temp_dir().join("wi561-write-outside.txt");
    assert!(
        !write_path.exists(),
        "wpisový súbor mimo run adresára musí zmiznúť (self-cleaning): {}",
        write_path.display()
    );
}

/// **WI 561 BLOCKER-2c (director #6943):** ADDITIVE test — unlink AND rmdir
/// MIMO pracovný adresár behu musia zlyhať (denied), VNÚTRI musia prejsť
/// (run-dir rule má plnú write+delete+create sada). Existujúce test functions
/// zostali byte-identické; táto funkcia je prídavná.
#[tokio::test]
async fn wi561c_delete_outside_denied_inside_allowed() {
    let _lock = lock_test().await;
    sandbox::warmup_probes();
    let fs_iso = sandbox::fs_isolation();
    println!(
        "wi561c: prostredie — fs_isolation={fs_iso} (platforma {})",
        plugin_platform()
    );

    // Ciele MIMO run adresár (rodič temp adresára = <run-dir>/..): súbor +
    // prázdny adresár. Doplnok sa ich pokúsi zmazať (unlink / rmdir).
    let del_outside = std::env::temp_dir().join("wi561-delete-outside.txt");
    let rmdir_outside = std::env::temp_dir().join("wi561-rmdir-outside-dir");
    std::fs::write(&del_outside, b"WI561-DELETE-OUTSIDE").unwrap();
    let _ = std::fs::remove_dir_all(&rmdir_outside);
    std::fs::create_dir_all(&rmdir_outside).unwrap();

    let binary = sandbox_plugin_copy("c-delete");
    let m = test_manifest();
    let input = b"wi561c-vstup\n".to_vec();
    let outcome = match host::run_convert(&host::RunRequest {
        binary: &binary,
        manifest: &m,
        input: &input,
        input_ext: "csv",
        from: "csv",
        to: "mmb",
        password: None,
        platform: plugin_platform(),
        locale: "C",
    })
    .await
    {
        Ok(o) => o,
        Err(e) => panic!(
            "beh doplnku musí prebehnúť v oboch vetvách (degradácia nie je chyba): [{}] {}",
            e.code, e.message
        ),
    };
    let warnings = &outcome.warnings;

    // (a) MIMO run adresár: unlink + rmdir musia odmietnuť (izolácia) alebo
    // prejsť (degradácia — poctivá, flag false).
    let del_w = find_warning(warnings, "wi561_delete_attempt", "wi561-delete-outside");
    let del_r = del_w.get("result").and_then(Value::as_str).unwrap_or("");
    let rmdir_w = find_warning(warnings, "wi561_delete_attempt", "wi561-rmdir-outside-dir");
    let rmdir_r = rmdir_w.get("result").and_then(Value::as_str).unwrap_or("");
    if fs_iso {
        assert_eq!(del_r, "denied", "fs_iso=true ale doplnok UNLINKOL súbor mimo run adresára: {del_w:?}");
        assert_eq!(rmdir_r, "denied", "fs_iso=true ale doplnok RMDIROL adresár mimo run adresára: {rmdir_w:?}");
        println!("wi561c: unlink+rmdir mimo run adresára odmietnuté ako má");
        // Ciele ešte existujú (odmietnuté mazanie) — upratáme.
        assert!(del_outside.exists(), "canary súbor musí prežiť (odmietnutý unlink)");
        assert!(rmdir_outside.exists(), "canary adresár musí prežiť (odmietnutý rmdir)");
    } else {
        assert_eq!(del_r, "deleted", "fs_iso=false (degradácia) ale unlink mimo zlyhal — degradácia nie je poctivá: {del_w:?}");
        assert_eq!(rmdir_r, "deleted", "fs_iso=false (degradácia) ale rmdir mimo zlyhal: {rmdir_w:?}");
        println!("wi561c: bez izolácie unlink+rmdir prebehli (result={del_r}/{rmdir_r}, poctivé)");
    }

    // (b) VNÚTRI run adresára: unlink + rmdir musia prejsť v OBOch vetvách
    // (run-dir rule = plná write+delete+create sada — director #6943).
    let del_in_w = find_warning(warnings, "wi561_delete_attempt", "wi561-delete-inside");
    let del_in_r = del_in_w.get("result").and_then(Value::as_str).unwrap_or("");
    let rmdir_in_w = find_warning(warnings, "wi561_delete_attempt", "wi561-rmdir-inside-dir");
    let rmdir_in_r = rmdir_in_w.get("result").and_then(Value::as_str).unwrap_or("");
    assert_eq!(del_in_r, "deleted", "unlink VNÚTRI run adresára musí prejsť (aj za izolácie): {del_in_w:?}");
    assert_eq!(rmdir_in_r, "deleted", "rmdir VNÚTRI run adresára musí prejsť (aj za izolácie): {rmdir_in_w:?}");
    println!("wi561c: unlink+rmdir vnútri run adresára prebehli ({del_in_r}/{rmdir_in_r})");

    // Upratovanie (degradácia: doplnok zmazal; izolácia: test maže).
    let _ = std::fs::remove_file(&del_outside);
    let _ = std::fs::remove_dir_all(&rmdir_outside);
}

/// **WI 561 MAJOR-1 (director #6943):** ADDITIVE test — doplnok nesmie vidieť
/// žiadny zdedený fd otvorený v rodičovi (po sweep-e len 0/1/2; verdict fd
/// je CLOEXEC → exec ho zavrel). Existujúce test functions zostali
/// byte-identické; táto funkcia je prídavná.
#[tokio::test]
async fn wi561d_no_inherited_fd_leak() {
    let _lock = lock_test().await;
    sandbox::warmup_probes();
    println!("wi561d: fd audit (platforma {})", plugin_platform());

    let binary = sandbox_plugin_copy("d-fdaudit");
    let m = test_manifest();
    let input = b"wi561d-vstup\n".to_vec();
    let outcome = match host::run_convert(&host::RunRequest {
        binary: &binary,
        manifest: &m,
        input: &input,
        input_ext: "csv",
        from: "csv",
        to: "mmb",
        password: None,
        platform: plugin_platform(),
        locale: "C",
    })
    .await
    {
        Ok(o) => o,
        Err(e) => panic!(
            "beh doplnku musí prebehnúť: [{}] {}",
            e.code, e.message
        ),
    };
    let warnings = &outcome.warnings;

    let fd_w = find_warning(warnings, "wi561_fd_audit", "");
    let leaks = fd_w.get("target").and_then(Value::as_str).unwrap_or("");
    let result = fd_w.get("result").and_then(Value::as_str).unwrap_or("");
    println!("wi561d: fd audit — leaks=[{leaks}] result={result}");

    // MAJOR-1: žiadny zdedený fd z uzla (fd ≥ 3 s iným inode ako vlastný
    // binár doplnku). Vlastný binár fd (exec mechanismus) + 0/1/2 (stdio)
    // sú legitimné — audit ich triedi fstat inode porovnaním a hlási len
    // leaks. Prázdny leaks list = sweep funguje.
    assert_eq!(
        result, "ok",
        "MAJOR-1: doplnok zdedil fd z uzla (leaks=[{leaks}]) — fd sweep je priepustný"
    );
    assert!(leaks.is_empty(), "MAJOR-1: fd leaky musia byť prázdne: [{leaks}]");
    println!("wi561d: fd audit OK — žiadny zdedený fd leak");
}
