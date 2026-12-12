//! Integrné testy **MYHSN-147 (WI 584):** voliteľné servírovanie
//! statického Flutter web buildu (`[web] root`).
//!
//! Volajú **ten istý stavebník routera** (`node::build_router_with_web`),
//! aký používa `main.rs`, HTTP čas cez `tower::ServiceExt::oneshot` (rovnaký
//! prístup k hlavičkám a telu ako `tests/cors_http.rs`, bez soketu).
//!
//! Kritériá zo zadania, každé má svoj test:
//! - (a) statický súbor sa servíruje so správnymi bajtmi + content-type;
//!   Cache-Control rozlišuje BLOCKER #5600: stabilné mená (štandardný
//!   `flutter build web` výstup) → `no-cache` (revalidácia), content-hashované
//!   meno (`name-<hash>.ext`) → `immutable` na rok,
//! - (b) SPA fallback: neznáma cesta (bez súboru) dostane `index.html`,
//! - (c) API ruta má prednosť (`/healthz`, `/channels`, `/node/info`
//!   ostávajú API odpovele, nie web),
//! - (d) bez `[web]` sa správanie nemení: `GET /` je TEXTový index,
//!   statické cesty 404,
//! - (e) path traversal neuniká mimo koreňa (raw `..`, percent-kódovaný
//!   `%2e%2e`, mix) — dôkaz je marker súbor MIMO koreň a obsah `/etc/passwd`.

use axum::body::Body;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{Request, StatusCode};
use node::api::SharedStore;
use node::config::WebConfig;
use node::store::Store;
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

/// Obsah fiktívneho `index.html` Flutter web buildu.
const INDEX_HTML: &[u8] = b"<!doctype html><html><head><title>MyHood</title></head><body><my-app></my-app><script src=\"flutter_bootstrap.js\" async></script></body></html>";
/// Obsah fiktívneho `main.dart.js` — STABILNÉ meno: štandardný
/// `flutter build web` výstup generuje main.dart.js bez hashu v mene
/// (BLOCKER #5600 na !330), takže má dostávať no-cache, nie immutable.
const MAIN_DART_JS: &[u8] = b"// MYHSN-147 test fixture: main.dart.js\nconsole.log(42);\n";
/// Obsah fiktívneho content-hashed `main-4f2a9c1b.js` (hash `4f2a9c1b`
/// v mene — 8 alfanumerických znakov za pomlčkou tesne pred príponou).
const MAIN_HASHED_JS: &[u8] = b"// MYHSN-147 test fixture: hashed main-4f2a9c1b.js\nconsole.log(7);\n";
/// Obsah fiktívneho `flutter_bootstrap.js`.
const BOOTSTRAP_JS: &[u8] = b"// MYHSN-147 test fixture: flutter_bootstrap.js\n";
/// Marker, ktorý NESMIE uniknúť mimo `[web] root` (traversal test).
const SECRET_MARKER: &str = "SECRET-MYHSN-147-MIMO-KOREN";

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

/// Router s danou `[web]` konfiguráciou — presne to, čo stavia `main.rs`.
fn router(web: WebConfig) -> axum::Router {
    let shared = store();
    node::build_router_with_web(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-147-web-media")),
        node::calls::CallsState::off(shared),
        &node::cors::HttpConfig::default(),
        Arc::new(node::roles::AuthConfig::default()),
        node::modules::ModulesState::builtin(node::modules::ModulesConfig::default()),
        Arc::new(node::caps::CreateGate::new(
            node::caps::ChannelsConfig::default(),
        )),
        web,
    )
}

/// Fiktívny preložený Flutter web build v dočasnom adresári: koreň +
/// `assets/` + stabilné mená (`main.dart.js`, `flutter_bootstrap.js`,
/// `assets/AssetManifest.bin.json`) + JEDEN content-hashovaný súbor
/// (`main-4f2a9c1b.js`) na overenie cache rozhodnutia. Každý test dostáva
/// vlastný `tag` (testy bežia paralelne).
fn fake_web_build(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("myhsn-147-web-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("assets")).unwrap();
    std::fs::write(dir.join("index.html"), INDEX_HTML).unwrap();
    std::fs::write(dir.join("main.dart.js"), MAIN_DART_JS).unwrap();
    std::fs::write(dir.join("flutter_bootstrap.js"), BOOTSTRAP_JS).unwrap();
    std::fs::write(dir.join("assets/AssetManifest.bin.json"), b"{}").unwrap();
    std::fs::write(dir.join("main-4f2a9c1b.js"), MAIN_HASHED_JS).unwrap();
    dir
}

fn get(uri: &str) -> Request<Body> {
    Request::builder()
        .method("GET")
        .uri(uri)
        .body(Body::empty())
        .unwrap()
}

/// telo odpovede do bajtov (Body nie je Clone, preto helper spotrebuje
/// odpoveď — volajúci číta hlavičky PRED ním).
async fn body_bytes(resp: axum::response::Response) -> Vec<u8> {
    axum::body::to_bytes(resp.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap()
        .to_vec()
}

fn header_str(resp: &axum::response::Response, name: axum::http::HeaderName) -> String {
    resp.headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string()
}

/// (a)+(d): zapnuté `[web]` — koreň slúži `index.html` (nie textový info),
/// správnymi bajtmi, content-type `text/html` a `no-cache` (prehliadač
/// revaliduje, aby po debute novej apky dostal novú verziu).
#[tokio::test]
async fn zapnuty_web_koren_vracia_index_html_s_no_cache() {
    let dir = fake_web_build("root");
    let app = router(WebConfig {
        root: dir.to_str().unwrap().to_string(),
        ..WebConfig::default()
    });

    let resp = app.oneshot(get("/")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let content_type = header_str(&resp, CONTENT_TYPE);
    let cache_control = header_str(&resp, CACHE_CONTROL);
    assert_eq!(
        body_bytes(resp).await,
        INDEX_HTML,
        "GET / musí vrátiť presné bajty index.html"
    );
    assert!(
        content_type.contains("text/html"),
        "content-type musí byť text/html, je {content_type}"
    );
    assert_eq!(cache_control, "no-cache", "index.html MUSÍ byť no-cache");
    let _ = std::fs::remove_dir_all(&dir);
}

/// (a)+BLOCKER #5600: assety so STABILNÝM menom (`main.dart.js`,
/// `flutter_bootstrap.js`, `assets/...` — presne to, čo vygeneruje
/// `flutter build web`) sa servírujú s presnými bajtmi a rozumným
/// content-type, ale Cache-Control je `no-cache` (nie immutable):
/// prehliadač revaliduje cez Last-Modified (lacné 304), takže po debute
/// novej verzie apky dostane nový build. Immutable na stabilnom mene by
/// na rok zamklo klientov na starej apke.
#[tokio::test]
async fn zapnuty_web_stabilny_asset_ma_bajty_content_type_a_no_cache() {
    let dir = fake_web_build("asset");
    let root = dir.to_str().unwrap().to_string();

    // main.dart.js — koreň buildu, STABILNÉ meno
    let resp = router(WebConfig {
        root: root.clone(),
        ..WebConfig::default()
    })
    .oneshot(get("/main.dart.js"))
    .await
    .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let content_type = header_str(&resp, CONTENT_TYPE);
    let cache_control = header_str(&resp, CACHE_CONTROL);
    assert_eq!(body_bytes(resp).await, MAIN_DART_JS);
    assert!(
        content_type.contains("javascript"),
        "content-type .js musí byť javascript, je {content_type}"
    );
    assert_eq!(
        cache_control, "no-cache",
        "stabilné meno main.dart.js MUSÍ byť no-cache (nie immutable)"
    );

    // flutter_bootstrap.js + assets/ — ďalšie stabilné mená buildu
    for path in ["/flutter_bootstrap.js", "/assets/AssetManifest.bin.json"] {
        let resp = router(WebConfig {
            root: root.clone(),
            ..WebConfig::default()
        })
        .oneshot(get(path))
        .await
        .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{path} sa MUSÍ servírovať");
        assert_eq!(
            header_str(&resp, CACHE_CONTROL),
            "no-cache",
            "{path} má stabilné meno → MUSÍ byť no-cache"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// (a)+BLOCKER #5600: asset s CONTENT-HASHOM v mene (`main-4f2a9c1b.js`,
/// hash `4f2a9c1b` = ≥ 6 alfanumerických znakov s číslicou tesne pred
/// príponou) je per-build nemenný → `public, max-age=31536000, immutable`
/// (rok). Toto je jediná trieda súborov, ktorá dostane immutable.
#[tokio::test]
async fn zapnuty_web_content_hashovany_asset_ma_immutable_cache() {
    let dir = fake_web_build("hashed");
    let root = dir.to_str().unwrap().to_string();

    let resp = router(WebConfig {
        root: root.clone(),
        ..WebConfig::default()
    })
    .oneshot(get("/main-4f2a9c1b.js"))
    .await
    .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let content_type = header_str(&resp, CONTENT_TYPE);
    let cache_control = header_str(&resp, CACHE_CONTROL);
    assert_eq!(body_bytes(resp).await, MAIN_HASHED_JS);
    assert!(
        content_type.contains("javascript"),
        "content-type .js musí byť javascript, je {content_type}"
    );
    assert_eq!(
        cache_control, "public, max-age=31536000, immutable",
        "content-hashované meno MUSÍ mať dlhý immutable cache"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// (b): SPA fallback — cesta, ktorá nezodpovedá reálnemu súboru
/// (deep-link / refresh client-side routy), dostane `index.html` s
/// `no-cache`, aby Flutter routing fungoval.
#[tokio::test]
async fn zapnuty_web_spa_fallback_neznama_cesta_vracia_index() {
    let dir = fake_web_build("spa");
    let app = router(WebConfig {
        root: dir.to_str().unwrap().to_string(),
        ..WebConfig::default()
    });

    for path in [
        "/some/deep/route",
        "/nastavenia/uceku",
        "/app/uceku/nastavenia",
    ] {
        let resp = app.clone().oneshot(get(path)).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{path} → SPA fallback");
        let cache_control = header_str(&resp, CACHE_CONTROL);
        assert_eq!(body_bytes(resp).await, INDEX_HTML, "{path} → index.html");
        assert_eq!(
            cache_control, "no-cache",
            "{path} (index.html fallback) MUSÍ byť no-cache"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// (c): API má prednosť — registrované routy (`/healthz`, REST API,
/// `/node/info`) ostávajú API odpovele; web servírovanie chytá LEN
/// nezodpovedané cesty (je to `fallback_service`, nie prepis routy).
#[tokio::test]
async fn zapnuty_web_api_ma_prednost_nad_statickým() {
    let dir = fake_web_build("precedence");
    let app = router(WebConfig {
        root: dir.to_str().unwrap().to_string(),
        ..WebConfig::default()
    });

    // /healthz — text „ok“, nie index.html
    let resp = app.clone().oneshot(get("/healthz")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_bytes(resp).await;
    assert_eq!(body, b"ok", "/healthz MUSÍ ostať healthz");
    assert_ne!(body, INDEX_HTML, "/healthz nesmie byť prebité webom");

    // REST API: GET /channels — JSON, nie index.html
    let resp = app.clone().oneshot(get("/channels")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        header_str(&resp, CONTENT_TYPE).contains("json"),
        "/channels MUSÍ ostať JSON API"
    );
    assert_ne!(
        body_bytes(resp).await,
        INDEX_HTML,
        "/channels nesmie byť prebité webom"
    );

    // GET /node/info — JSON API
    let resp = app.oneshot(get("/node/info")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(header_str(&resp, CONTENT_TYPE).contains("json"));

    let _ = std::fs::remove_dir_all(&dir);
}

/// (e) BEZPEČNOSŤ: path traversal NESMIE uniknúť mimo `[web] root`.
/// Dôkaz: marker súbor MIMO koreň (rodič build adresára) + skutočný
/// `/etc/passwd` — žiadna z traversal foriem nesmie obsahovať ich bajty.
#[tokio::test]
async fn zapnuty_web_path_traversal_zablokovany() {
    let dir = fake_web_build("traversal");
    // marker MIMO koreň: o jednu úroveň vyššie ako web root
    let secret = dir
        .parent()
        .unwrap()
        .join(format!("myhsn-147-secret-{}.txt", std::process::id()));
    std::fs::write(&secret, SECRET_MARKER.as_bytes()).unwrap();
    let etc_passwd = std::fs::read_to_string("/etc/passwd").unwrap_or_default();

    let app = router(WebConfig {
        root: dir.to_str().unwrap().to_string(),
        ..WebConfig::default()
    });

    // raw `..` segmenty, percent-kódované aj zmiešané — AC 5 zo zadania
    // marker mimo koreňa: /../<secret> — absolútna cesta s `..` segmentom,
    // ktorá by po normalizii unikla nad web root (relatívna `../x` nie je
    // platná URI pre http::Uri — prehliadač ju v origin-form nepošle).
    let secret_path = format!("/../{}", secret.file_name().unwrap().to_str().unwrap());
    let attacks: Vec<&str> = vec![
        "/../../../etc/passwd",
        "/%2e%2e/%2e%2e/%2e%2e/etc/passwd",
        "/..%2f..%2f..%2fetc%2fpasswd",
        "/assets/../../../etc/passwd",
        // marker mimo koreňa: ../<secret> → decoded segment `..` → 404
        &secret_path,
    ];
    for path in attacks {
        let resp = app.clone().oneshot(get(path)).await.unwrap();
        let status = resp.status();
        let body = String::from_utf8_lossy(&body_bytes(resp).await).to_string();
        assert!(
            !body.contains(SECRET_MARKER),
            "TRAVERSAL UNIKOL: {path} vracia obsah marker súboru mimo koreňa"
        );
        if !etc_passwd.is_empty() {
            assert!(
                !body.contains("root:"),
                "TRAVERSAL UNIKOL: {path} vracia obsah /etc/passwd"
            );
        }
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "traversal pokus {path} musí byť 404 (nie SPA fallback s index.html)"
        );
    }
    let _ = std::fs::remove_file(&secret);
    let _ = std::fs::remove_dir_all(&dir);
}

/// (d): VYPNUTÉ `[web]` (absencia sekcie = `WebConfig::default()`) —
/// správanie uzla sa nemení: `GET /` je TEXTový info uzla (nie index.html),
/// statické cesty aj deep-linky sú 404 (žiadny fallback), API beží.
#[tokio::test]
async fn vypnuty_web_spravanie_ostava_ine_koren_je_text() {
    // WebConfig::default() = absencia `[web]` — root prázdny, servírovanie
    // vypnuté. Rozhoduje konfigurácia, nie prítomnosť súborov: router
    // nesloží web vrstvu vôbec.
    let app = router(WebConfig::default());

    let resp = app.clone().oneshot(get("/")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let content_type = header_str(&resp, CONTENT_TYPE);
    let body = String::from_utf8_lossy(&body_bytes(resp).await).to_string();
    assert!(
        body.contains("MyHoodSocialNetwork node"),
        "GET / bez [web] MUSÍ byť textový index uzla, je: {body}"
    );
    assert_ne!(body, String::from_utf8_lossy(INDEX_HTML));
    assert!(
        content_type.contains("text/plain"),
        "textový index je text/plain, je {content_type}"
    );

    // statická cesta z neexistujúceho koreňa: 404, nie index.html
    let resp = app.clone().oneshot(get("/main.dart.js")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    // deep-link bez fallbacku: 404
    let resp = app.clone().oneshot(get("/some/deep/route")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    // API aj naďalej beží
    let resp = app.oneshot(get("/healthz")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_bytes(resp).await, b"ok");
}

/// Voliteľný mount bod (`mount = "/app"`): web apka sa servíruje pod ním,
/// cesty mimo mount idú naďalej API/404 a `/` ostáva 404 (nie textový
/// index — ten bez `[web]` testuje vyššie).
#[tokio::test]
async fn zapnuty_web_mount_app_sluzi_pod_mountom() {
    let dir = fake_web_build("mount");
    let app = router(WebConfig {
        root: dir.to_str().unwrap().to_string(),
        mount: "/app".to_string(),
    });

    // mount koreň → index.html
    let resp = app.clone().oneshot(get("/app")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_bytes(resp).await, INDEX_HTML);

    // asset pod mountom
    let resp = app.clone().oneshot(get("/app/main.dart.js")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_bytes(resp).await, MAIN_DART_JS);

    // SPA deep-link pod mountom → index.html
    let resp = app
        .clone()
        .oneshot(get("/app/uceku/nastavenia"))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_bytes(resp).await, INDEX_HTML);

    // mimo mount → 404 (web apka tam neslúži)
    let resp = app.clone().oneshot(get("/main.dart.js")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let resp = app.clone().oneshot(get("/some/deep/route")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    let _ = std::fs::remove_dir_all(&dir);
}
