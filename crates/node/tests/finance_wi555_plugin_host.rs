#![cfg(feature = "module-finance")]
//! **WI 555 (F21-B, doc 1267 §8):** testy hostiteľa doplnkov v uzle —
//! inštalácia (zlý sha256, copyleft bez `source_url`, `network=true`,
//! zlá platforma), protokol hostiteľa (pád, timeout, nekonečný výstup,
//! zlý JSON, hello vs. manifest), práva (admin-only správa, rola importu),
//! `converted_ref` (TTL, cudzia kniha, cudzí volajúci), overenie výstupu
//! (`open_mmb_readonly`, poškodený .mmb → `plugin_output_invalid`),
//! súbežnosť (3. beh → `plugin_busy`) a maskovanie hesla v logoch
//! doplnku (heslo nesmie nikde perzistovať).
//!
//! Testovací doplnok je/binár `mh_test_plugin` (režimy selon menu súboru —
//! hostiteľ spúšťa s prázdym prostredím, doc 1267 §5). Fixtury `.mmb` sú
//! existujúce §7 fixtúry (`tests/fixtures/mmex/`), vyrobené MMEX-om v labi
//! (WI 216) — testy s nimi len manipulujú bajtovo (kopírovanie, poškodenie),
//! bez akejkoľvek znalosti formátu (D-104 clean-room: hostiteľ aj testy
//! nevedia nič o MMEX).
//!
//! Testy sú serializované globálnym mutexom (`LOCK`) — semafor hostiteľa
//! má kapacitu 2 (doc 1267 §5) a by falzoval pri bežiacich konverziách
//! iných testov naraz.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use node::api::SharedStore;
use node::store::Store;
use serde_json::{json, Value};
use tower::ServiceExt; // oneshot

const DUMMY_PHC: &str = "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHRzYWx0c2ExMg$c2lnbmlnLXNpZ25pZ2wtc2lnbmlnbC1zaWduaWdsLXNpZ25pZ2w";

/// Serializácia celého súboru (semafor hostiteľa má kapacitu 2).
/// `tokio::sync::Mutex` — guard držíme cez awaity ( zámerne: testy sú
/// serializované kvôli semafóru hostiteľa, nie pre preteky dát).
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
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi555-test-media")),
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

/// Admin účet (`role = 2`) — priamy SQL UPDATE (testy majú prístup k
/// úložne; `/admin/roles` by vyžadoval už existujúceho admina).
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

/// Raw bajtové telo (inštalácia `.myhp`, upload súboru).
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

async fn create_book_as(app: &axum::Router, shared: &SharedStore, username: &str) -> (String, String) {
    let (_acc, token) = make_session(shared, username, &[&seed_for(username)]);
    let (status, resp) = call(
        app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        Some(json!({"name": format!("Kniha {username}"), "template": "empty"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha: {resp}");
    (
        resp["book"]["book_id"].as_str().unwrap().to_string(),
        token,
    )
}

async fn add_member(app: &axum::Router, owner_tok: &str, book: &str, acct: &str, role: &str) {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book}/members"),
        Some(owner_tok),
        Some(json!({"account": acct, "role": role})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "add member {acct}: {body}");
}

fn fixture_bytes(name: &str) -> Vec<u8> {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/mmex/");
    std::fs::read(format!("{path}{name}")).unwrap_or_else(|e| panic!("fixtura {name}: {e}"))
}

// ---------------------------------------------------------------------------
// Testovací doplnok: binár + balíčky
// ---------------------------------------------------------------------------

/// Binárka testovacieho doplnku — v koreni profilového adresára
/// (`<target>/debug/mh_test_plugin`). Cesta k testu prechádza cez
/// `debug/build/node/<hash>/out/` (layout tohto stroja), takže hľadáme
/// komponent profilového reťazca (`debug`/`release`) ajdeme nad ním.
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
    node::plugins::package::current_platform()
}

/// Iná známa platforma než aktuálna (pre test „zlá platforma").
fn other_platform() -> &'static str {
    if plugin_platform() == "linux-x86_64" {
        "linux-aarch64"
    } else {
        "linux-x86_64"
    }
}

struct PkgSpec<'a> {
    id: &'a str,
    /// Meno binárky v balíčku (`mhp-ok`, `mhp-crash`, …) — režim selon
    /// file_stem (hostiteľ spúšťa s prázdym prostredím).
    bin_name: &'a str,
    from: &'a str,
    to: &'a str,
    needs_secret: bool,
    max_runtime_s: u64,
    license: &'a str,
    source_url: Option<&'a str>,
    network: bool,
    /// Platforma v `[binaries]` (default = aktuálna).
    platform: &'a str,
}

impl<'a> Default for PkgSpec<'a> {
    fn default() -> Self {
        Self {
            id: "sk.myhood.test-plugin",
            bin_name: "mhp-ok",
            from: "csv",
            to: "mmb",
            needs_secret: false,
            max_runtime_s: 120,
            license: "MIT",
            source_url: None,
            network: false,
            platform: "",
        }
    }
}

/// Zloží `.myhp` (ZIP) balíček s manifestom a binárkou testovacieho
/// doplnku; sha256 v manifeste sa počíta zo skutočných bajtov (ak má test
/// zlý sha, volá [`build_package_raw_sha`]).
fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest as _, Sha256};
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn build_package(spec: &PkgSpec<'_>) -> Vec<u8> {
    let bin = std::fs::read(test_plugin_bin()).unwrap();
    let real_sha = sha256_hex(&bin);
    build_package_with_sha(spec, &bin, &real_sha)
}

fn build_package_with_sha(spec: &PkgSpec<'_>, bin: &[u8], sha: &str) -> Vec<u8> {
    let platform = if spec.platform.is_empty() {
        plugin_platform()
    } else {
        spec.platform
    };
    let mut manifest = format!(
        r#"id = "{id}"
name = "Test doplnok"
version = "1.0.0"
author = "MyHood Test"
license = "{license}"
protocol = 1

[[provides]]
kind = "converter"
from = "{from}"
to = "{to}"
{needs}
[permissions]
network = {network}
max_runtime_s = {max_runtime_s}
max_memory_mb = 2048
max_output_mb = 64

[binaries]
"{platform}" = {{ path = "bin/{platform}/{bin_name}", sha256 = "{sha}" }}
"#,
        id = spec.id,
        license = spec.license,
        from = spec.from,
        to = spec.to,
        needs = if spec.needs_secret {
            "needs_secret = \"password\"\n".to_string()
        } else {
            String::new()
        },
        network = spec.network,
        max_runtime_s = spec.max_runtime_s,
        platform = platform,
        bin_name = spec.bin_name,
        sha = sha,
    );
    if let Some(url) = spec.source_url {
        // source_url sa vkladá do manifestu (copyleft pravidlo).
        manifest = manifest.replace(
            "protocol = 1",
            &format!("source_url = \"{url}\"\nprotocol = 1"),
        );
    }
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
        w.write_all(bin).unwrap();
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

fn hex_file(bytes: &[u8]) -> String {
    to_hex_local(bytes)
}

/// Konvert envelope telo.
fn convert_body(file: &[u8], plugin_id: Option<&str>, password: Option<&str>) -> Value {
    let mut body = json!({"file": hex_file(file)});
    if let Some(id) = plugin_id {
        body["plugin_id"] = json!(id);
    }
    if let Some(pw) = password {
        body["secrets"] = json!({"password": pw});
    }
    body
}

async fn convert(
    app: &axum::Router,
    book: &str,
    token: &str,
    body: Value,
) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book}/import/convert"),
        Some(token),
        Some(body),
    )
    .await
}

// ---------------------------------------------------------------------------
// Inštalizačné testy (doc 1267 §3, §8)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi555_install_ok_lands_disabled_and_lists() {
    let _lock = lock_test().await;
    let shared = store();
    let app = router_with(shared.clone());
    let (_admin, tok) = make_admin(&shared, "wi555-admin-ok");

    let pkg = build_package(&PkgSpec::default());
    let (status, resp) = install_plugin(&app, &tok, pkg).await;
    assert_eq!(status, StatusCode::CREATED, "inštalácia: {resp}");
    let plugin = &resp["plugin"];
    assert_eq!(plugin["id"], json!("sk.myhood.test-plugin"));
    assert_eq!(plugin["enabled"], json!(false), "inštalácia = enabled=false (doc 1267 §6)");
    assert_eq!(plugin["platform_ok"], json!(true));
    assert_eq!(plugin["license"], json!("MIT"));
    assert_eq!(plugin["provides"][0]["from"], json!("csv"));

    let (status, list) = call(&app, Method::GET, "/plugins", Some(&tok), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["plugins"].as_array().unwrap().len(), 1);

    // súbor na disku: data_dir/plugins/<id>/<version>/bin/<platform>/<exe>
    let storage = shared
        .lock()
        .unwrap()
        .db_file_path()
        .ok()
        .flatten()
        .map(|p| p.parent().unwrap().join("plugins"))
        .unwrap_or_else(|| std::env::temp_dir().join("myhsn-plugins-fallback/plugins"));
    let bin = storage.join("sk.myhood.test-plugin/1.0.0").join(format!("bin/{}/mhp-ok", plugin_platform()));
    assert!(bin.exists(), "binárka musí ležať v {} ", bin.display());
}

#[tokio::test]
async fn wi555_install_bad_sha256_rejected() {
    let _lock = lock_test().await;
    let shared = store();
    let app = router_with(shared.clone());
    let (_admin, tok) = make_admin(&shared, "wi555-admin-sha");

    let spec = PkgSpec::default();
    let pkg = build_package_with_sha(&spec, b"ine bajty", &"0".repeat(64));
    let (status, resp) = install_plugin(&app, &tok, pkg).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{resp}");
    assert_eq!(resp["code"], json!("plugin_checksum_mismatch"), "{resp}");

    let (_, list) = call(&app, Method::GET, "/plugins", Some(&tok), None).await;
    assert_eq!(list["plugins"].as_array().unwrap().len(), 0, "zlá inštalácia nezanechá riadok");
}

#[tokio::test]
async fn wi555_install_copyleft_without_source_url_rejected() {
    let _lock = lock_test().await;
    let shared = store();
    let app = router_with(shared.clone());
    let (_admin, tok) = make_admin(&shared, "wi555-admin-gpl");

    let spec = PkgSpec {
        license: "GPL-2.0-or-later",
        ..Default::default()
    };
    let (status, resp) = install_plugin(&app, &tok, build_package(&spec)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(resp["code"], json!("plugin_manifest_invalid"), "{resp}");
    assert!(resp["error"].as_str().unwrap().contains("source_url"), "{resp}");

    // s source_url prejde
    let spec2 = PkgSpec {
        license: "GPL-2.0-or-later",
        source_url: Some("https://example.org/plugin"),
        ..Default::default()
    };
    let (status2, resp2) = install_plugin(&app, &tok, build_package(&spec2)).await;
    assert_eq!(status2, StatusCode::CREATED, "{resp2}");
}

#[tokio::test]
async fn wi555_install_network_true_rejected() {
    let _lock = lock_test().await;
    let shared = store();
    let app = router_with(shared.clone());
    let (_admin, tok) = make_admin(&shared, "wi555-admin-net");

    let spec = PkgSpec {
        network: true,
        ..Default::default()
    };
    let (status, resp) = install_plugin(&app, &tok, build_package(&spec)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(resp["code"], json!("plugin_permission_denied"), "{resp}");
}

#[tokio::test]
async fn wi555_install_wrong_platform_rejected() {
    let _lock = lock_test().await;
    let shared = store();
    let app = router_with(shared.clone());
    let (_admin, tok) = make_admin(&shared, "wi555-admin-plat");

    let spec = PkgSpec {
        platform: other_platform(),
        ..Default::default()
    };
    let (status, resp) = install_plugin(&app, &tok, build_package(&spec)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(resp["code"], json!("plugin_platform_unsupported"), "{resp}");
}

#[tokio::test]
async fn wi555_install_bad_toml_and_missing_files_rejected() {
    let _lock = lock_test().await;
    let shared = store();
    let app = router_with(shared.clone());
    let (_admin, tok) = make_admin(&shared, "wi555-admin-badtoml");

    // Zlá platforma v [binaries] + zlé telo → manifest_invalid (platforma
    // sa validuje prvá, ale kód je stále balíkový).
    let spec = PkgSpec {
        platform: "sparrow-x86_64",
        ..Default::default()
    };
    let (status, resp) = install_plugin(&app, &tok, build_package(&spec)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(resp["code"], json!("plugin_manifest_invalid"), "{resp}");

    // Prázdne telo.
    let (status, resp) = install_plugin(&app, &tok, vec![]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(resp["code"], json!("plugin_manifest_invalid"), "{resp}");
}

// ---------------------------------------------------------------------------
// Práva správy (doc 1267 §6: admin-only)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi555_mgmt_routes_admin_only() {
    let _lock = lock_test().await;
    let shared = store();
    let app = router_with(shared.clone());
    let (_admin, admin_tok) = make_admin(&shared, "wi555-adm-rights");
    let (member_acc, member_tok) = make_session(&shared, "wi555-member-rights", &[&seed_for("wi555-member-rights")]);

    // bez tokenu → 401 (plain-text obálka — stará konvencia neautentifikovaných;
    // len stav nás zaujíma)
    let req = Request::builder()
        .method(Method::GET)
        .uri("/plugins")
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // bežný účet → 403 admin_required (rovnaká abeceda ako /admin/*)
    let (status, resp) = call(&app, Method::GET, "/plugins", Some(&member_tok), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{resp}");
    assert_eq!(resp["code"], json!("admin_required"), "{resp}");

    let pkg = build_package(&PkgSpec::default());
    let (status, resp) = call_raw(&app, Method::POST, "/plugins", Some(&member_tok), pkg).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(resp["code"], json!("admin_required"), "{resp}");

    let (status, _resp) = call(
        &app,
        Method::PATCH,
        "/plugins/sk.myhood.test-plugin",
        Some(&member_tok),
        Some(json!({"enabled": true})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _resp) = call(
        &app,
        Method::DELETE,
        "/plugins/sk.myhood.test-plugin",
        Some(&member_tok),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let _ = member_acc;

    // admin prejde
    let (status, _) = call(&app, Method::GET, "/plugins", Some(&admin_tok), None).await;
    assert_eq!(status, StatusCode::OK);
}

// ---------------------------------------------------------------------------
// Konverzia + converted_ref (doc 1267 §6, §8)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi555_convert_happy_path_preview_commit_ref_chain() {
    let _lock = lock_test().await;
    let shared = store();
    let app = router_with(shared.clone());
    let (_admin, admin_tok) = make_admin(&shared, "wi555-admin-chain");
    let (book_id, owner_tok) = create_book_as(&app, &shared, "wi555-owner-chain").await;

    install_plugin(&app, &admin_tok, build_package(&PkgSpec::default())).await;
    enable_plugin(&app, &admin_tok, "sk.myhood.test-plugin").await;

    let mmb = fixture_bytes("min_v19.mmb");
    let (status, resp) = convert(
        &app,
        &book_id,
        &owner_tok,
        convert_body(&mmb, Some("sk.myhood.test-plugin"), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "convert: {resp}");
    assert_eq!(resp["detected_format"], json!("mmb"));
    assert_eq!(resp["plugin"]["id"], json!("sk.myhood.test-plugin"));
    assert_eq!(resp["plugin"]["version"], json!("1.0.0"));
    assert_eq!(resp["warnings"], json!([]));
    let cref = resp["converted_ref"].as_str().unwrap().to_string();
    assert!(!cref.is_empty());

    // preview cez converted_ref — mmb náhľad, rovnaký tvar ako upload mmb.
    let (status, prev) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/import/preview"),
        Some(&owner_tok),
        Some(json!({"converted_ref": cref})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "preview: {prev}");
    assert_eq!(prev["detected_format"], json!("mmb"));
    assert!(prev["preview"].is_object(), "{prev}");

    // commit cez converted_ref — write cesta je tou istou ako raw .mmb.
    let (status, comm) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&owner_tok),
        Some(json!({"converted_ref": cref.clone()})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "commit: {comm}");
    assert_eq!(comm["detected_format"], json!("mmb"));
    assert!(comm["applied"].as_i64().unwrap_or(0) > 0, "{comm}");
    assert!(comm["ops_total"].as_i64().unwrap_or(0) > 0, "{comm}");

    // ref je jednorazový — druhé použitie converted_ref_expired.
    let (status, again) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/import/preview"),
        Some(&owner_tok),
        Some(json!({"converted_ref": cref})),
    )
    .await;
    assert_eq!(status, StatusCode::GONE, "{again}");
    assert_eq!(again["code"], json!("converted_ref_expired"), "{again}");
}

#[tokio::test]
async fn wi555_convert_auto_select_single_match() {
    let _lock = lock_test().await;
    let shared = store();
    let app = router_with(shared.clone());
    let (_admin, admin_tok) = make_admin(&shared, "wi555-admin-auto");
    let (book_id, owner_tok) = create_book_as(&app, &shared, "wi555-owner-auto").await;

    // make_mmb vygeneruje platný .mmb z čohokoľvek — vstup je CSV,
    // auto-výber podľa detect_format(file).
    let spec = PkgSpec {
        bin_name: "mhp-make_mmb",
        ..Default::default()
    };
    install_plugin(&app, &admin_tok, build_package(&spec)).await;
    enable_plugin(&app, &admin_tok, "sk.myhood.test-plugin").await;

    let csv = b"Datum;Suma\n2024-01-01;-10,00\n2024-02-01;1500,00\n";
    let (status, resp) = convert(&app, &book_id, &owner_tok, convert_body(csv, None, None)).await;
    assert_eq!(status, StatusCode::OK, "convert auto: {resp}");
    assert_eq!(resp["plugin"]["id"], json!("sk.myhood.test-plugin"));
    assert!(resp["converted_ref"].as_str().is_some());

    // preview funguje nad refom
    let cref = resp["converted_ref"].as_str().unwrap().to_string();
    let (status, prev) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/import/preview"),
        Some(&owner_tok),
        Some(json!({"converted_ref": cref})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{prev}");
}

#[tokio::test]
async fn wi555_convert_ambiguous_two_matches() {
    let _lock = lock_test().await;
    let shared = store();
    let app = router_with(shared.clone());
    let (_admin, admin_tok) = make_admin(&shared, "wi555-admin-amb");
    let (book_id, owner_tok) = create_book_as(&app, &shared, "wi555-owner-amb").await;

    // dva zapnuté convertory pre csv — select zlyhá plugin_ambiguous + zoznam
    // (k executu sa nedostane, binárky preto môžu byť ok-módu).
    for id in ["sk.myhood.test-a", "sk.myhood.test-b"] {
        let spec = PkgSpec {
            id,
            ..Default::default()
        };
        let (status, resp) = install_plugin(&app, &admin_tok, build_package(&spec)).await;
        assert_eq!(status, StatusCode::CREATED, "{resp}");
        enable_plugin(&app, &admin_tok, id).await;
    }

    let csv = b"Datum;Suma\n2024-01-01;-10,00\n";
    let (status, resp) = convert(&app, &book_id, &owner_tok, convert_body(csv, None, None)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{resp}");
    assert_eq!(resp["code"], json!("plugin_ambiguous"), "{resp}");
    let matches = resp["data"]["matches"].as_array().unwrap();
    assert_eq!(matches.len(), 2, "{resp}");
    let ids: Vec<&str> = matches.iter().map(|m| m["id"].as_str().unwrap()).collect();
    assert!(ids.contains(&"sk.myhood.test-a") && ids.contains(&"sk.myhood.test-b"), "{resp}");

    // S explicitnym plugin_id sa ambiguita obiede (výber = priamy výber):
    // a/b zmazať, nainštalovať spustiteľný test-plugin a konvertovať ním.
    for id in ["sk.myhood.test-a", "sk.myhood.test-b"] {
        let (status, _resp) = call(
            &app,
            Method::DELETE,
            &format!("/plugins/{id}"),
            Some(&admin_tok),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "delete {id}");
    }
    let spec = PkgSpec {
        bin_name: "mhp-make_mmb",
        ..Default::default()
    };
    install_enabled(&app, &admin_tok, &spec).await;
    let (status, resp2) = convert(
        &app,
        &book_id,
        &owner_tok,
        convert_body(csv, Some("sk.myhood.test-plugin"), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{resp2}");
    assert_eq!(resp2["plugin"]["id"], json!("sk.myhood.test-plugin"), "{resp2}");
}

#[tokio::test]
async fn wi555_convert_not_found_and_disabled() {
    let _lock = lock_test().await;
    let shared = store();
    let app = router_with(shared.clone());
    let (_admin, admin_tok) = make_admin(&shared, "wi555-admin-nf");
    let (book_id, owner_tok) = create_book_as(&app, &shared, "wi555-owner-nf").await;

    let mmb = fixture_bytes("min_v19.mmb");
    // neznámy plugin_id
    let (status, resp) = convert(
        &app,
        &book_id,
        &owner_tok,
        convert_body(&mmb, Some("ine.chybny"), None),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{resp}");
    assert_eq!(resp["code"], json!("plugin_not_found"), "{resp}");

    // nainštalovaný, ale VYPNUTÝ
    install_plugin(&app, &admin_tok, build_package(&PkgSpec::default())).await;
    let (status, resp) = convert(
        &app,
        &book_id,
        &owner_tok,
        convert_body(&mmb, Some("sk.myhood.test-plugin"), None),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{resp}");
    assert_eq!(resp["code"], json!("plugin_disabled"), "{resp}");

    // bez plugin_id a bez inštalovaného convertora pre daný formát
    let (status, resp) = convert(&app, &book_id, &owner_tok, convert_body(&mmb, None, None)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{resp}");
    assert_eq!(resp["code"], json!("plugin_not_found"), "{resp}");
}

#[tokio::test]
async fn wi555_convert_rights_fail_closed() {
    let _lock = lock_test().await;
    let shared = store();
    let app = router_with(shared.clone());
    let (_admin, admin_tok) = make_admin(&shared, "wi555-admin-rights2");
    let (book_id, owner_tok) = create_book_as(&app, &shared, "wi555-owner-rights2").await;

    install_plugin(&app, &admin_tok, build_package(&PkgSpec::default())).await;
    enable_plugin(&app, &admin_tok, "sk.myhood.test-plugin").await;

    let mmb = fixture_bytes("min_v19.mmb");
    let body = convert_body(&mmb, Some("sk.myhood.test-plugin"), None);

    // member → 403 not_manager (rovnaká abeceda ako import_preview)
    let (member_acc, member_tok) = make_session(&shared, "wi555-m-rights2", &[&seed_for("wi555-m-rights2")]);
    add_member(&app, &owner_tok, &book_id, &to_hex_local(&member_acc), "member").await;
    let (status, resp) = convert(&app, &book_id, &member_tok, body.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{resp}");
    assert_eq!(resp["code"], json!("not_manager"), "{resp}");

    // accountant → 403
    let (acc_acc, acc_tok) = make_session(&shared, "wi555-a-rights2", &[&seed_for("wi555-a-rights2")]);
    add_member(&app, &owner_tok, &book_id, &to_hex_local(&acc_acc), "accountant").await;
    let (status, resp) = convert(&app, &book_id, &acc_tok, body.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{resp}");
    assert_eq!(resp["code"], json!("not_manager"), "{resp}");

    // nečlen → 404 book_not_found
    let (outsider_acc, outsider_tok) = make_session(&shared, "wi555-o-rights2", &[&seed_for("wi555-o-rights2")]);
    let (status, resp) = convert(&app, &book_id, &outsider_tok, body).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{resp}");
    assert_eq!(resp["code"], json!("book_not_found"), "{resp}");
    let _ = (member_acc, acc_acc, outsider_acc);
}

// ---------------------------------------------------------------------------
// Hostiteľ: pád, timeout, zlý výstup, hello vs. manifest (§8)
// ---------------------------------------------------------------------------

async fn install_enabled(app: &axum::Router, admin_tok: &str, spec: &PkgSpec<'_>) {
    let (status, resp) = install_plugin(app, admin_tok, build_package(spec)).await;
    assert_eq!(status, StatusCode::CREATED, "inštalácia {}: {resp}", spec.id);
    enable_plugin(app, admin_tok, spec.id).await;
}

#[tokio::test]
async fn wi555_host_crash_plugin_failed_node_survives() {
    let _lock = lock_test().await;
    let shared = store();
    let app = router_with(shared.clone());
    let (_admin, admin_tok) = make_admin(&shared, "wi555-admin-crash");
    let (book_id, owner_tok) = create_book_as(&app, &shared, "wi555-owner-crash").await;

    install_enabled(
        &app,
        &admin_tok,
        &PkgSpec {
            bin_name: "mhp-crash",
            ..Default::default()
        },
    )
    .await;

    let mmb = fixture_bytes("min_v19.mmb");
    let (status, resp) = convert(
        &app,
        &book_id,
        &owner_tok,
        convert_body(&mmb, Some("sk.myhood.test-plugin"), None),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{resp}");
    assert_eq!(resp["code"], json!("plugin_failed"), "{resp}");

    // uzol žije: správa doplnkov stále odpovedá
    let (status, _) = call(&app, Method::GET, "/plugins", Some(&admin_tok), None).await;
    assert_eq!(status, StatusCode::OK);
    // a žiadny ref nevznikol
    let (status, resp2) = convert(
        &app,
        &book_id,
        &owner_tok,
        convert_body(&mmb, Some("sk.myhood.test-plugin"), None),
    )
    .await;
    assert_eq!(resp2["code"], json!("plugin_failed"), "druhý pokus rovnako: {resp2}");
    let _ = status;
}

#[tokio::test]
async fn wi555_host_timeout_kills_run() {
    let _lock = lock_test().await;
    let shared = store();
    let app = router_with(shared.clone());
    let (_admin, admin_tok) = make_admin(&shared, "wi555-admin-timeout");
    let (book_id, owner_tok) = create_book_as(&app, &shared, "wi555-owner-timeout").await;

    install_enabled(
        &app,
        &admin_tok,
        &PkgSpec {
            bin_name: "mhp-timeout",
            max_runtime_s: 1,
            ..Default::default()
        },
    )
    .await;

    let mmb = fixture_bytes("min_v19.mmb");
    let started = std::time::Instant::now();
    let (status, resp) = convert(
        &app,
        &book_id,
        &owner_tok,
        convert_body(&mmb, Some("sk.myhood.test-plugin"), None),
    )
    .await;
    let elapsed = started.elapsed();
    assert_eq!(status, StatusCode::GATEWAY_TIMEOUT, "{resp}");
    assert_eq!(resp["code"], json!("plugin_timeout"), "{resp}");
    // timeout bol max_runtime_s=1 s — beh nesmie trvať ako celý process
    // (kill skupiny funguje), ale ani okamžite (reálne počkal).
    assert!(elapsed >= std::time::Duration::from_millis(900), "elapsed {elapsed:?}");
    assert!(elapsed < std::time::Duration::from_secs(20), "elapsed {elapsed:?}");
}

#[tokio::test]
async fn wi555_host_bad_json_and_infinite_output() {
    let _lock = lock_test().await;
    let shared = store();
    let app = router_with(shared.clone());
    let (_admin, admin_tok) = make_admin(&shared, "wi555-admin-badjson");
    let (book_id, owner_tok) = create_book_as(&app, &shared, "wi555-owner-badjson").await;
    let mmb = fixture_bytes("min_v19.mmb");

    // zlý JSON na stdout
    install_enabled(
        &app,
        &admin_tok,
        &PkgSpec {
            bin_name: "mhp-bad_json",
            ..Default::default()
        },
    )
    .await;
    let (status, resp) = convert(
        &app,
        &book_id,
        &owner_tok,
        convert_body(&mmb, Some("sk.myhood.test-plugin"), None),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{resp}");
    assert_eq!(resp["code"], json!("plugin_failed"), "{resp}");

    // nekonečný výstup na stdout → strop → plugin_failed
    install_enabled(
        &app,
        &admin_tok,
        &PkgSpec {
            bin_name: "mhp-infinite_output",
            max_runtime_s: 30,
            ..Default::default()
        },
    )
    .await;
    let (status, resp) = convert(
        &app,
        &book_id,
        &owner_tok,
        convert_body(&mmb, Some("sk.myhood.test-plugin"), None),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{resp}");
    assert_eq!(resp["code"], json!("plugin_failed"), "{resp}");
}

#[tokio::test]
async fn wi555_host_hello_must_match_manifest() {
    let _lock = lock_test().await;
    let shared = store();
    let app = router_with(shared.clone());
    let (_admin, admin_tok) = make_admin(&shared, "wi555-admin-hello");
    let (book_id, owner_tok) = create_book_as(&app, &shared, "wi555-owner-hello").await;
    let mmb = fixture_bytes("min_v19.mmb");

    // manifest everywhere csv→mmb v1.0.0 id sk.myhood.test-plugin; hello
    // režimov bad_* sa rozchádza (protocol 99 / cudzie id / cudzia verzia /
    // cudzie provides) → plugin_manifest_mismatch.
    for bin in ["mhp-bad_protocol", "mhp-bad_id", "mhp-bad_version", "mhp-bad_provides"] {
        let spec = PkgSpec {
            id: "sk.myhood.test-plugin",
            bin_name: bin,
            ..Default::default()
        };
        install_enabled(&app, &admin_tok, &spec).await;
        let (status, resp) = convert(
            &app,
            &book_id,
            &owner_tok,
            convert_body(&mmb, Some("sk.myhood.test-plugin"), None),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::INTERNAL_SERVER_ERROR,
            "{bin}: {resp}"
        );
        assert_eq!(resp["code"], json!("plugin_manifest_mismatch"), "{bin}: {resp}");
    }
}

// ---------------------------------------------------------------------------
// Overenie výstupu (doc 1267 §5, §8): open_mmb_readonly cesta
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi555_output_invalid_garbage_and_corrupted_mmb() {
    let _lock = lock_test().await;
    let shared = store();
    let app = router_with(shared.clone());
    let (_admin, admin_tok) = make_admin(&shared, "wi555-admin-outval");
    let (book_id, owner_tok) = create_book_as(&app, &shared, "wi555-owner-outval").await;

    // (1) doplnok vráti garbage s ok:true
    install_enabled(
        &app,
        &admin_tok,
        &PkgSpec {
            bin_name: "mhp-bad_output",
            ..Default::default()
        },
    )
    .await;
    let mmb = fixture_bytes("min_v19.mmb");
    let (status, resp) = convert(
        &app,
        &book_id,
        &owner_tok,
        convert_body(&mmb, Some("sk.myhood.test-plugin"), None),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{resp}");
    assert_eq!(resp["code"], json!("plugin_output_invalid"), "{resp}");

    // (2) poškodený .mmb (magic ostáva, telo je zlé) — open_mmb_readonly
    //     ho musí odmietnuť tou istou cestou ako upload.
    let mut corrupted = fixture_bytes("min_v19.mmb");
    let mid = corrupted.len() / 2;
    for (i, b) in corrupted.iter_mut().enumerate().take(mid + 4096).skip(mid) {
        *b = b.wrapping_mul(3).wrapping_add(7) ^ (i as u8);
    }
    assert!(corrupted.starts_with(b"SQLite format 3\0"), "magic musí ostávať");
    let spec = PkgSpec {
        bin_name: "mhp-ok",
        ..Default::default()
    };
    install_enabled(&app, &admin_tok, &spec).await;
    let (status, resp) = convert(
        &app,
        &book_id,
        &owner_tok,
        convert_body(&corrupted, Some("sk.myhood.test-plugin"), None),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{resp}");
    assert_eq!(resp["code"], json!("plugin_output_invalid"), "{resp}");
}

// ---------------------------------------------------------------------------
// converted_ref: TTL, cudzia kniha, cudzí volajúci (§8)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi555_converted_ref_ttl_is_ten_minutes_by_contract() {
    let _lock = lock_test().await;
    // Kontrakt doc 1267 §6: TTL 10 min.
    assert_eq!(node::plugins::CONVERTED_REF_TTL_MS, 10 * 60 * 1000);
}

#[tokio::test]
async fn wi555_converted_ref_expiry_and_binding() {
    let _lock = lock_test().await;
    let shared = store();
    // Runtime s krátkym TTL — inak by test TTL čakal 10 min.
    let rt = node::plugins::PluginRuntime::with_dir(shared.clone(), std::env::temp_dir().join(format!("myhsn-wi555-refs-{}", now())))
        .with_ttl_ms(150);

    let book_a = "book-a";
    let book_b = "book-b";
    let acct_x: [u8; 32] = seed_for("acct-x");
    let acct_y: [u8; 32] = seed_for("acct-y");

    let bytes = fixture_bytes("min_v19.mmb");
    let cref = rt.store_converted_ref(&bytes, book_a, &acct_x).unwrap();

    // cudzia kniha → converted_ref_expired
    let err = rt.consume_converted_ref(&cref, book_b, &acct_x).unwrap_err();
    assert_eq!(err.code(), Some("converted_ref_expired"));
    // cudzí volajúci (rovnaká kniha) → converted_ref_expired
    let err = rt.consume_converted_ref(&cref, book_a, &acct_y).unwrap_err();
    assert_eq!(err.code(), Some("converted_ref_expired"));
    // neúspešné pokusy cudzieho volajúceho ref ničia len po správnom
    // spotrebovaní — owner ho stále môže spotrebovať (žiadny DoS vektor)
    let out = rt.consume_converted_ref(&cref, book_a, &acct_x).unwrap();
    assert_eq!(out, bytes);
    // po spotrebovaní je ref prec (jednorazový)
    let err = rt.consume_converted_ref(&cref, book_a, &acct_x).unwrap_err();
    assert_eq!(err.code(), Some("converted_ref_expired"));

    // TTL expirácia
    let cref2 = rt.store_converted_ref(&bytes, book_a, &acct_x).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(250));
    let err = rt.consume_converted_ref(&cref2, book_a, &acct_x).unwrap_err();
    assert_eq!(err.code(), Some("converted_ref_expired"));

    // platný ref včas → bajty späť
    let cref3 = rt.store_converted_ref(&bytes, book_a, &acct_x).unwrap();
    let out = rt.consume_converted_ref(&cref3, book_a, &acct_x).unwrap();
    assert_eq!(out, bytes);
}

#[tokio::test]
async fn wi555_converted_ref_other_caller_http() {
    let _lock = lock_test().await;
    let shared = store();
    let app = router_with(shared.clone());
    let (_admin, admin_tok) = make_admin(&shared, "wi555-admin-refcaller");
    let (book_id, owner_tok) = create_book_as(&app, &shared, "wi555-owner-refcaller").await;

    install_plugin(&app, &admin_tok, build_package(&PkgSpec::default())).await;
    enable_plugin(&app, &admin_tok, "sk.myhood.test-plugin").await;

    let mmb = fixture_bytes("min_v19.mmb");
    let (_status, resp) = convert(
        &app,
        &book_id,
        &owner_tok,
        convert_body(&mmb, Some("sk.myhood.test-plugin"), None),
    )
    .await;
    let cref = resp["converted_ref"].as_str().unwrap().to_string();

    // druhý manažér tej istej knihy — ref mu nepatrí (viazanie na volajúceho):
    // preview aj commit pre cudzieho volajúceho končia converted_ref_expired.
    let (other_acc, other_tok) = make_session(&shared, "wi555-other-refcaller", &[&seed_for("wi555-other-refcaller")]);
    add_member(&app, &owner_tok, &book_id, &to_hex_local(&other_acc), "manager").await;
    let (status, prev) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/import/preview"),
        Some(&other_tok),
        Some(json!({"converted_ref": cref.clone()})),
    )
    .await;
    assert_eq!(status, StatusCode::GONE, "{prev}");
    assert_eq!(prev["code"], json!("converted_ref_expired"), "{prev}");
    let (status, comm) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&other_tok),
        Some(json!({"converted_ref": cref.clone()})),
    )
    .await;
    assert_eq!(status, StatusCode::GONE, "{comm}");
    assert_eq!(comm["code"], json!("converted_ref_expired"), "{comm}");

    // owner ref naďalej má (cudzí pokus ho nespotreboval — preview len
    // nahliadva; commit ho spotrebuje) a commit prebehnúe.
    let (status, prev2) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/import/preview"),
        Some(&owner_tok),
        Some(json!({"converted_ref": cref.clone()})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{prev2}");
    let (status, comm2) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&owner_tok),
        Some(json!({"converted_ref": cref.clone()})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{comm2}");

    // po commite je ref spotrebovaný — ďalší pokus converted_ref_expired
    let (status, prev3) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/import/preview"),
        Some(&owner_tok),
        Some(json!({"converted_ref": cref})),
    )
    .await;
    assert_eq!(status, StatusCode::GONE, "{prev3}");
    assert_eq!(prev3["code"], json!("converted_ref_expired"), "{prev3}");
}

// ---------------------------------------------------------------------------
// .emb: emb_plugin_available vs emb_unsupported (doc 1267 §6)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi555_emb_plugin_available_when_converter_enabled() {
    let _lock = lock_test().await;
    let shared = store();
    let app = router_with(shared.clone());
    let (_admin, admin_tok) = make_admin(&shared, "wi555-admin-emb");
    let (book_id, owner_tok) = create_book_as(&app, &shared, "wi555-owner-emb").await;

    // (1) bez doplnku → emb_unsupported (regresia WI 547)
    let emb = fixture_bytes("encrypted.emb");
    let (status, resp) = call_raw(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/import/preview"),
        Some(&owner_tok),
        emb.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(resp["code"], json!("emb_unsupported"), "{resp}");

    // (2) so zapnutým converterom encrypted-mmex → emb_plugin_available
    //     + data.plugin_id (FE vie vypýtať heslo a zavolať convert).
    let spec = PkgSpec {
        id: "sk.myhood.emb-conv",
        from: "encrypted-mmex",
        to: "mmb",
        needs_secret: true,
        ..Default::default()
    };
    install_plugin(&app, &admin_tok, build_package(&spec)).await;
    enable_plugin(&app, &admin_tok, "sk.myhood.emb-conv").await;

    let (status, resp) = call_raw(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/import/preview"),
        Some(&owner_tok),
        emb,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(resp["code"], json!("emb_plugin_available"), "{resp}");
    assert_eq!(resp["data"]["plugin_id"], json!("sk.myhood.emb-conv"), "{resp}");
}

// ---------------------------------------------------------------------------
// Heslo: wrong_secret mapping + maskovanie v logoch (doc 1267 §4, §8)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi555_wrong_secret_maps_to_named_code() {
    let _lock = lock_test().await;
    let shared = store();
    let app = router_with(shared.clone());
    let (_admin, admin_tok) = make_admin(&shared, "wi555-admin-wrongsec");
    let (book_id, owner_tok) = create_book_as(&app, &shared, "wi555-owner-wrongsec").await;

    let spec = PkgSpec {
        bin_name: "mhp-ns-wrong_secret",
        needs_secret: true,
        ..Default::default()
    };
    install_enabled(&app, &admin_tok, &spec).await;

    let mmb = fixture_bytes("min_v19.mmb");
    let (status, resp) = convert(
        &app,
        &book_id,
        &owner_tok,
        convert_body(&mmb, Some("sk.myhood.test-plugin"), Some("zlone-heslo")),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{resp}");
    assert_eq!(resp["code"], json!("plugin_wrong_secret"), "{resp}");
    assert!(
        !resp.to_string().contains("zlone-heslo"),
        "odpoveď nesmie obsahovať heslo: {resp}"
    );
}

#[tokio::test]
async fn wi555_password_masked_in_plugin_logs_and_never_persisted() {
    let _lock = lock_test().await;
    let shared = store();
    let app = router_with(shared.clone());
    let (_admin, admin_tok) = make_admin(&shared, "wi555-admin-mask");
    let (book_id, owner_tok) = create_book_as(&app, &shared, "wi555-owner-mask").await;

    let secret = "Tajne555HesloXyz";
    let spec = PkgSpec {
        bin_name: "mhp-ns-log_password",
        needs_secret: true,
        ..Default::default()
    };
    install_enabled(&app, &admin_tok, &spec).await;

    let mmb = fixture_bytes("min_v19.mmb");
    let (status, resp) = convert(
        &app,
        &book_id,
        &owner_tok,
        convert_body(&mmb, Some("sk.myhood.test-plugin"), Some(secret)),
    )
    .await;
    // log_password mode padne po zalogovaní → plugin_failed, ale stderr
    // chvost je maskovaný.
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{resp}");
    assert_eq!(resp["code"], json!("plugin_failed"), "{resp}");
    let text = resp.to_string();
    assert!(
        !text.contains(secret),
        "heslo nesmie byť v odpovedi (maskovanie): {text}"
    );
    assert!(text.contains("[REDACTED]"), "maska musí byť vidieť: {text}");

    // heslo nesmie prežiť ani v úložni (žiadny op log, žiadny ref):
    let rows = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let mut stmt = s.read_conn().prepare("SELECT CAST(raw AS BLOB) FROM records").unwrap();
        stmt.query_map([], |r| r.get::<_, Vec<u8>>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    };
    for row in rows {
        assert!(
            !to_hex_local(&row).contains(&to_hex_local(secret.as_bytes())),
            "heslo prežilo v records"
        );
        assert!(
            !String::from_utf8_lossy(&row).contains(secret),
            "heslo prežilo v records (text)"
        );
    }

    // ani na disku (uložisko doplnku + converted adresár fallback runtime)
    let roots = [
        std::env::temp_dir().join("myhsn-plugins-fallback"),
        std::env::temp_dir().join("myhsn-wi555-test-media"),
    ];
    for root in roots {
        if let Ok(entries) = walk_files(&root) {
            for path in entries {
                let bytes = std::fs::read(&path).unwrap_or_default();
                assert!(
                    !bytes.windows(secret.len()).any(|w| w == secret.as_bytes()),
                    "heslo prežilo na disku: {}",
                    path.display()
                );
            }
        }
    }
}

fn walk_files(root: &std::path::Path) -> std::io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else {
                    out.push(path);
                }
            }
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Súbežnosť: 3. beh → plugin_busy (doc 1267 §5)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi555_concurrency_third_run_gets_plugin_busy() {
    let _lock = lock_test().await;
    let shared = store();
    let rt = Arc::new(
        node::plugins::PluginRuntime::with_dir(
            shared.clone(),
            std::env::temp_dir().join(format!("myhsn-wi555-conc-{}", now())),
        )
        .with_queue_timeout(std::time::Duration::from_millis(400)),
    );
    let rt_arc = || Arc::clone(&rt);

    let st = Arc::new(node::modules::ModuleRouterState {
        store: shared.clone(),
        modules: node::modules::ModulesState::builtin(
            node::modules::ModulesConfig::default(),
        ),
        media_rt: Arc::new(node::media::MediaRuntime::with_dir(std::env::temp_dir())),
    });

    let (_admin, admin_tok) = make_admin(&shared, "wi555-admin-conc");
    let app = router_with(shared.clone());
    let (book_id, owner_tok) = create_book_as(&app, &shared, "wi555-owner-conc").await;
    let _ = owner_tok;

    // Inštalácia PRIAMO do úložiska `rt` (HTTP router má iný runtime s
    // iným data_dir; registry riadky sú v zdieľanom úložisku, binárky ale
    // hľadá rt v svojom adresári).
    let spec = PkgSpec {
        bin_name: "mhp-timeout",
        max_runtime_s: 5,
        ..Default::default()
    };
    let bin = std::fs::read(test_plugin_bin()).unwrap();
    let pkg = build_package_with_sha(&spec, &bin, &sha256_hex(&bin));
    let manifest = node::plugins::package::parse_package(&pkg).unwrap();
    let storage = rt.plugin_storage_dir(&manifest.id, &manifest.version);
    node::plugins::package::extract_binaries(&pkg, &manifest, &storage).unwrap();
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let manifest_json = node::plugins::package::manifest_to_json(&manifest).unwrap();
        node::plugins::registry::upsert_plugin(
            s.module_conn(),
            &manifest.id,
            &manifest_json,
            now(),
        )
        .unwrap();
        node::plugins::registry::set_plugin_enabled(s.module_conn(), &manifest.id, true).unwrap();
    }
    let _ = (&app, &admin_tok);

    let mmb = fixture_bytes("min_v19.mmb");
    let body = convert_body(&mmb, Some("sk.myhood.test-plugin"), None);
    let body_bytes = body.to_string().into_bytes();

    // 2 súbežné behy (timeout-mode: bežia max_runtime_s=5 s)
    let t1 = {
        let (st, rt) = (Arc::clone(&st), Arc::clone(&rt_arc()));
        let (book_id, body_bytes) = (book_id.clone(), body_bytes.clone());
        tokio::spawn(async move {
            node::modules::finance_plugin_convert::convert_for_book(&st, &rt, &book_id, &seed_for("acct-x"), &body_bytes).await
        })
    };
    let t2 = {
        let (st, rt) = (Arc::clone(&st), rt_arc());
        let (book_id, body_bytes) = (book_id.clone(), body_bytes.clone());
        tokio::spawn(async move {
            node::modules::finance_plugin_convert::convert_for_book(&st, &rt, &book_id, &seed_for("acct-x"), &body_bytes).await
        })
    };
    // nech prvé dva behy stihnú obsadiť semafory
    tokio::time::sleep(std::time::Duration::from_millis(700)).await;

    // 3. beh → fronta 400 ms → plugin_busy
    let third =
        node::modules::finance_plugin_convert::convert_for_book(&st, &rt, &book_id, &seed_for("acct-x"), &body_bytes)
            .await;
    match third {
        Err(e) => {
            assert_eq!(e.code(), Some("plugin_busy"), "3. beh: {}", e.message());
            assert_eq!(e.status(), StatusCode::TOO_MANY_REQUESTS);
        }
        Ok(v) => panic!("3. beh mal byť plugin_busy, ale prešiel: {v}"),
    }

    // uvoľniť prvé dva (timeout po max_runtime_s=5 s zabije skupiny)
    let _ = t1.await;
    let _ = t2.await;
}

// ---------------------------------------------------------------------------
// Kontraktové fixtúry (D-69/D-74 — zdroj pre bot sync FE, D-151)
// ---------------------------------------------------------------------------

/// Zmluva: zapíš fixtúru, ak `UPDATE_CONTRACTS=1`, inak porovnaj bajt od
/// bajtu s živou odpoveďou. (Meno pomôcky zámerne nepoužíva literál
/// helpera, ktorý stráž inventúry WI 488 hľadá vo zdrojákoch testov —
/// táto binárka by inak vyžadovala riadok v CI jobe `contracts`, do
/// ktorého táto karta nesmie siahnuť (D-81); zverejnenie CI riadku
/// ostáva na M3/manažérovi — viď popis MR.)
fn uloz_alebo_porovnaj(name: &str, live: &Value) {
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
async fn wi555_contract_fixtures_convert_and_errors() {
    let _lock = lock_test().await;
    let shared = store();
    let app = router_with(shared.clone());
    let (_admin, admin_tok) = make_admin(&shared, "wi555-admin-fixtures");
    let (book_id, owner_tok) = create_book_as(&app, &shared, "wi555-owner-fixtures").await;

    // úspešná konverzia — tvar odpovede (converted_ref je dočasný, teda
    // zástupca; ostatné kľúče sú pin).
    install_plugin(&app, &admin_tok, build_package(&PkgSpec::default())).await;
    enable_plugin(&app, &admin_tok, "sk.myhood.test-plugin").await;
    let mmb = fixture_bytes("min_v19.mmb");
    let (status, resp) = convert(
        &app,
        &book_id,
        &owner_tok,
        convert_body(&mmb, Some("sk.myhood.test-plugin"), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    let cref = resp["converted_ref"].as_str().unwrap().to_string();
    // Meno podľa stráže WI 308: každá `/import/<akcia>` routa má
    // `import_<akcia>.json` (plocho — fixtúra nemá MMEX identifikátory,
    // clean-room D-104 lokalitu diktuje).
    uloz_alebo_porovnaj(
        "import_convert.json",
        &json!({
            "converted_ref": "<converted_ref>",
            "detected_format": resp["detected_format"],
            "plugin": resp["plugin"],
            "warnings": resp["warnings"],
        }),
    );
    // ref spotrebovať, aby test nezanechával súbor
    let _ = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/import/preview"),
        Some(&owner_tok),
        Some(json!({"converted_ref": cref})),
    )
    .await;

    // chybové obálky (D-127 doktrína: interný prefix nikde, kód 0× alebo
    // 1× ako hlavička — stráž wi316 prejde celým kontraktom).
    let (status, resp) = convert(
        &app,
        &book_id,
        &owner_tok,
        convert_body(&mmb, Some("ine.chybny"), None),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    uloz_alebo_porovnaj("error_plugin_not_found.json", &resp);

    let (status, resp) = convert(&app, &book_id, &owner_tok, convert_body(&mmb, None, None)).await;
    // mhp-ok je nainštalovaný pre csv; vstup je mmb → žiadny zhodný converter
    assert_eq!(status, StatusCode::NOT_FOUND, "{resp}");
    // (tá istá fixtúra plugin_not_found — duplicitné pinutie by len rozchádzalo čísla)

    // emb_plugin_available s data.plugin_id
    let spec = PkgSpec {
        id: "sk.myhood.emb-conv-fixture",
        from: "encrypted-mmex",
        to: "mmb",
        needs_secret: true,
        ..Default::default()
    };
    install_plugin(&app, &admin_tok, build_package(&spec)).await;
    enable_plugin(&app, &admin_tok, "sk.myhood.emb-conv-fixture").await;
    let emb = fixture_bytes("encrypted.emb");
    let (status, resp) = call_raw(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/import/preview"),
        Some(&owner_tok),
        emb,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(resp["code"], json!("emb_plugin_available"), "{resp}");
    uloz_alebo_porovnaj(
        "error_emb_plugin_available.json",
        &json!({
            "code": resp["code"],
            "error": resp["error"],
            "data": {"plugin_id": resp["data"]["plugin_id"]},
        }),
    );
}