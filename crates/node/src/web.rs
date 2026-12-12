//! Voliteľné servírovanie statického Flutter web buildu (MYHSN-147, WI 584).
//!
//! Prečo: kým web apka beží na inej adrese než uzol, prehliadač pri každom
//! volaní potrebuje CORS (F12d, `[http]`). Keby sa preložený Flutter web
//! build (`flutter build web` → obsah `build/web`) servíroval **z uzla
//! samego** pod `[web] root`, apka aj API bežia na JEDNOM origine a pre
//! web apku CORS odpadá (hlavičky `[http]` ostávajú pre cross-origin
//! klientov — natívnu apku sa nič nemení).
//!
//! # Doktrína „vypnuté = žiadna zmena správania“
//!
//! Servírovanie existuje len keď `[web] root` v TOML je vyplnený
//! ([`crate::config::WebConfig::is_enabled`]). Bez neho stavebník routera
//! (`crate::build_router_with_web`) nesloží tento modul do routra vôbec —
//! `GET /` ostáva textový info ([`crate::index`]) a fallback neexistuje,
//! takže správanie uzla je bajt za bajt rovnaké ako pred MYHSN-147.
//!
//! # Čo modul garantuje
//!
//! * **API má prednosť** — servírovanie sa pripája ako `fallback_service`
//!   routera, teda chytá LEN cesty, ktorým nezodpovedá žiadna explicitná
//!   ruta (`/healthz`, REST API, `/m/...`, `/ws`, `/media/...`, `/calls/...`,
//!   `/plugins`). Žiadna API ruta sa webom neprepíše.
//! * **SPA fallback** — cesta, ktorá nezodpovedá reálnemu súboru, dostane
//!   `index.html` (Flutter client-side routing funguje pri refresh/deep-link).
//! * **Cache hlavičky** — `index.html` (aj SPA fallback) a súbory so
//!   **stabilným menom** sú `no-cache`: prehliadač revaliduje cez
//!   `Last-Modified`, ktoré posiela `ServeDir` (lacné 304), takže po debute
//!   novej verzie apky sa nový build dostane k všetkým bez čakania na
//!   vypršanie cache. `public, max-age=31536000, immutable` (rok) dostáva
//!   LEN súbor s **content-hashom v mene** (`name-<hash>.ext`, hash ≥ 6
//!   znakov `[A-Za-z0-9]` s aspoň jednou číslicou tesne pred príponou) —
//!   tie sú per-build nemenné.
//!   Štandardný `flutter build web` výstup (`main.dart.js`,
//!   `flutter_bootstrap.js`, `assets/...`, fonty, ikony, `manifest.json`,
//!   `version.json`, `service_worker.js`) hash v menách nemá, takže ide
//!   všetko cez revalidáciu (BLOCKER #5600 na !330: immutable na stabilných
//!   menách by na rok zamklo klientov na starej apke).
//! * **Bezpečnosť (kritické)** — z `[web] root` sa NESMIE dať uniknúť:
//!   segment `..` (aj percent-kódovaný `%2e%2e`), spätné lomítko v ceste a
//!   neplatný `%` escape sa odmietnu 404 skôr, než sa vôbec siahne po
//!   súbore. `ServeDir` (tower-http) blokádu traversal-u má tiež, ale my
//!   ju overujeme už pred ním — inak by traversal dopyt prešiel ako
//!   „neznáma cesta“ cez SPA fallback (200 s `index.html`) namiesto 404.

use axum::body::Body;
use axum::extract::Request;
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use std::convert::Infallible;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::task::{Context, Poll};
use tower::{Service, ServiceExt};
use tower_http::services::{ServeDir, ServeFile};

/// `Cache-Control` pre `index.html`, SPA fallback a súbory so stabilným
/// menom — prehliadač MUSÍ revalidovať (Last-Modified, ktoré posiela
/// `ServeDir`/`ServeFile`, → lacné 304), inak by po debute novej apky
/// klienti ostali visieť na starej.
const CACHE_NO_CACHE: &str = "no-cache";

/// `Cache-Control` pre assety s content-hashom v mene (`name-<hash>.ext`) —
/// tie sú per-build nemenné a môžu sa kešovať na rok. Štandardný
/// `flutter build web` výstup hash v menách nemá (stabilné mená →
/// `CACHE_NO_CACHE`), preto sa immutable posiela LEN takémuto súboru
/// (BLOCKER #5600 na !330).
const CACHE_IMMUTABLE: &str = "public, max-age=31536000, immutable";

/// Statické servírovanie `[web] root` — tower service pre
/// `Router::fallback_service`.
///
/// Kompozícia: [`ServeDir`] (súbor + content-type + Last-Modified +
/// vlastná blokáda traversal-u) a [`ServeFile`] na `index.html` ako SPA
/// fallback. Odpoveď sa mostíkuje na [`axum::body::Body`], aby ju vedel
/// axum 0.8 prijať, a dopĺňa sa `Cache-Control` podľa cache triedy cesty
/// ([`cache_control_for`]): `index.html`/SPA fallback a stabilné mená →
/// no-cache (revalidácia), content-hashované mená → immutable.
#[derive(Clone)]
pub struct WebStatic {
    dir: ServeDir,
    index: ServeFile,
    mount: String,
}

impl WebStatic {
    /// Nová service koreňa `root` a normovaného mount bodu (viz
    /// [`crate::config::WebConfig::normalized_mount`]; `/` = koreň).
    pub fn new(root: &Path, mount: &str) -> Self {
        Self {
            dir: ServeDir::new(root),
            index: ServeFile::new(root.join("index.html")),
            mount: mount.to_string(),
        }
    }
}

impl Service<Request> for WebStatic {
    type Response = Response;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Response, Infallible>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: Request) -> Self::Future {
        let dir = self.dir.clone();
        let index = self.index.clone();
        let mount = self.mount.clone();
        Box::pin(async move {
            // SPA fallback dáva zmysel len pre GET/HEAD — iné metódy na
            // nezodpovedaných cestách zostávajú 404 (index.html ako odpoveď
            // na POST by bol klamný úspech).
            if req.method() != Method::GET && req.method() != Method::HEAD {
                return Ok(not_found());
            }

            // Bezpečnosť skôr, než po súbore: decóduj percent escapes a
            // odmietni traversal (`..` segment, spätné lomítko, neplatný
            // escape). `ServeDir` blokádu má tiež, ale bez tohto by ju
            // náš fallback premenil na 200 s index.html.
            let method = req.method().clone();
            let raw_path = req.uri().path();
            let decoded = match percent_decode(raw_path) {
                Some(d) => d,
                None => return Ok(not_found()),
            };
            if decoded.split('/').any(|seg| seg == "..") || decoded.contains('\\') {
                return Ok(not_found());
            }

            // Odobratie mount bodu z raw cesty (raw ostáva platná URI pre
            // ServeDir — ServeDir si dekóduje sám; query string pri
            // statických súboroch nehrá rolu a odpadá).
            let stripped = if mount == "/" {
                raw_path.to_string()
            } else if raw_path == mount {
                "/".to_string()
            } else if let Some(rest) = raw_path.strip_prefix(&format!("{mount}/")) {
                if rest.is_empty() {
                    "/".to_string()
                } else {
                    format!("/{rest}")
                }
            } else {
                // Cesta mimo mount bodu — web apka ju neslúži.
                return Ok(not_found());
            };
            let uri = match stripped.parse::<Uri>() {
                Ok(u) => u,
                Err(_) => return Ok(not_found()),
            };
            let mut inner_req = req;
            *inner_req.uri_mut() = uri;

            let mut resp = match dir.oneshot(inner_req).await {
                Ok(r) => r.map(Body::new),
                Err(e) => match e {},
            };

            if resp.status() == StatusCode::NOT_FOUND {
                // SPA fallback: deep link / refresh client-side routy →
                // index.html (no-cache, aby sa po debute obnovil).
                let idx_req = Request::builder()
                    // pôvodná metóda: HEAD ostane HEAD (ServeFile telo
                    // neposiela), GET dostane index.html
                    .method(method)
                    .uri(Uri::from_static("/index.html"))
                    // statická konštanta — parse zlyhať nemôže
                    .body(Body::empty())
                    .expect("statická URI je platná");
                let mut idx_resp = match index.oneshot(idx_req).await {
                    Ok(r) => r.map(Body::new),
                    Err(e) => match e {},
                };
                if idx_resp.status().is_success() {
                    // SPA fallback je vždy index.html → no-cache (revalidácia).
                    set_cache_control(&mut idx_resp, CACHE_NO_CACHE);
                }
                return Ok(idx_resp);
            }

            // Reálny súbor: cache trieda podľa mena — `index.html` (aj ako
            // adresárový index) a stabilné mená (štandardný flutter build
            // web výstup) → no-cache; immutable len content-hashované meno.
            set_cache_control(&mut resp, cache_control_for(&stripped));
            Ok(resp)
        })
    }
}

/// Prázdne 404 — pre metódy mimo GET/HEAD, traversal a cesty mimo mountu.
fn not_found() -> Response {
    StatusCode::NOT_FOUND.into_response()
}

/// Je cesta adresárom (`/`) alebo priamo `index.html`?
fn is_index_path(path: &str) -> bool {
    path == "/" || path.ends_with("index.html")
}

/// Je basename súboru na ceste `path` content-hashovaný (`name-<hash>.ext`)?
///
/// Konzervatívne pravidlo (BLOCKER #5600 na !330 — chyba by bola `immutable`
/// na súbore, ktorý sa medzi nasadeniami mení): hash je časť za poslednou
/// pomlčkou basename-u tesne pred príponou a musí
/// (a) mať aspoň 6 znakov `[A-Za-z0-9]`,
/// (b) obsahovať aspoň jednu číslicu.
///
/// Podmienka (b) je zámerne prísnejšia než samotný `[A-Za-z0-9]`: content
/// hash z build nástrojov je hex/base62 reťazec, ktorý takmer vždy obsahuje
/// číslicu, kým deskriptívne tokeny za pomlčkou (`Regular`, `Bold`, `Light`
/// vo fontoch ako `MaterialIcons-Regular.otf`) číslicu nemajú. Vďaka tomu
/// sa immutable nedostane na stabilný Flutter asset len preto, že má v mene
/// pomlčku.
///
/// Štandardný `flutter build web` výstup (`main.dart.js`,
/// `flutter_bootstrap.js`, `assets/AssetManifest.bin.json`,
/// `assets/FontManifest.json`, `fonts/…`, `icons/…`, `favicon.png`,
/// `manifest.json`, `version.json`, `service_worker.js`) takémuto tvaru
/// nezodpovedá → revalidácia (no-cache).
fn is_content_hashed(path: &str) -> bool {
    // basename = časť za posledným lomítkom
    let basename = match path.rfind('/') {
        Some(i) => &path[i + 1..],
        None => path,
    };
    // musí existovať prípona (`name-<hash>.ext`); úvodná pointa je súčasť
    // mena (skrytý súbor), nie začiatok prípony; koncová pointa = prázdna
    // prípona, tiež nie
    let dot = match basename.rfind('.') {
        Some(i) if i > 0 && i + 1 < basename.len() => i,
        _ => return false,
    };
    let stem = &basename[..dot];
    // hash = časť za poslednou pomlčkou v kmeni
    let dash = match stem.rfind('-') {
        Some(i) => i,
        None => return false,
    };
    let hash = &stem[dash + 1..];
    hash.len() >= 6
        && hash.bytes().all(|b| b.is_ascii_alphanumeric())
        && hash.bytes().any(|b| b.is_ascii_digit())
}

/// `Cache-Control` hodnota pre reálny súbor na ceste `path` (po odobratí
/// mount bodu): `index.html`/koreň a čokoľvek bez content-hashu v mene →
/// `no-cache` (prehliadač revaliduje cez Last-Modified, ktoré posiela
/// `ServeDir` → lacné 304); `immutable` na rok len content-hashované meno.
fn cache_control_for(path: &str) -> &'static str {
    if is_index_path(path) || !is_content_hashed(path) {
        CACHE_NO_CACHE
    } else {
        CACHE_IMMUTABLE
    }
}

/// Vlož `Cache-Control` (prepisuje prípadnú existujúcu hodnotu tohto headeru).
fn set_cache_control(resp: &mut Response, value: &str) {
    if let Ok(hv) = HeaderValue::from_str(value) {
        resp.headers_mut().insert(CACHE_CONTROL, hv);
    }
}

/// Percent-dekóduj URI path (`%2e` → `.`). Neplatný escape (`%`, `%zz`,
/// ukončené `%2`) → `None` — volajúci to berie ako 404, nikdy nie ako
/// „dekóduj čo sa dá“.
fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push((hi * 16 + lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Percent-dekóder: bežné prípady, veľké aj malé hex číslice, neplatné
    /// escape-y musia padať do `None` (nikdy tichá náhrada).
    #[test]
    fn percent_decode_korektny_a_neplatny() {
        assert_eq!(
            percent_decode("/assets/main.dart.js").as_deref(),
            Some("/assets/main.dart.js")
        );
        assert_eq!(
            percent_decode("/%2e%2e/%2E%2E/etc/passwd").as_deref(),
            Some("/../../etc/passwd")
        );
        assert_eq!(percent_decode("/a%20b.js").as_deref(), Some("/a b.js"));
        assert_eq!(percent_decode("/ukončené%"), None);
        assert_eq!(percent_decode("/zly%zz"), None);
        assert_eq!(percent_decode("/%2"), None);
    }

    /// Traversal detekcia: presný segment `..` (nie podreťazec `..` v mene
    /// súboru — `foo..bar.js` je legálny súbor), spätné lomítko.
    #[test]
    fn traversal_detekcia_segmenty() {
        let has = |p: &str| p.split('/').any(|seg| seg == "..") || p.contains('\\');
        assert!(has("/../../etc/passwd"));
        assert!(has("/.."));
        assert!(has("/assets/..%2f..%2f".replace("%2f", "/").as_str()));
        assert!(
            !has("/assets/foo..bar.js"),
            "názov súboru s .. nie je traversal"
        );
        assert!(!has("/assets/main.dart.js"));
        assert!(has("/win\\style"));
    }

    /// Mount normalizácia sa testuje v `config.rs` (WebConfig); tu je
    /// poistka, že `is_index_path` rozozná koreň aj priamy index.
    #[test]
    fn index_path_poznazenie() {
        assert!(is_index_path("/"));
        assert!(is_index_path("/index.html"));
        assert!(is_index_path("/assets/index.html"));
        assert!(!is_index_path("/assets/main.dart.js"));
        assert!(!is_index_path("/some/deep/route"));
    }

    /// Content-hash poznanie (BLOCKER #5600 na !330): hashed je len
    /// `name-<hash>.ext`, kde hash má aspoň 6 znakov `[A-Za-z0-9]` za
    /// poslednou pomlčkou tesne pred príponou A ZÁROVEŕ aspoň jednu
    /// číslicu; stabilné mená štandardného `flutter build web` výstupu
    /// (aj popisné tokeny ako `MaterialIcons-Regular.otf`) nesmú spadať
    /// pod hash.
    #[test]
    fn content_hash_poznanie_konzervativne() {
        // hashed: name-<hash>.ext, hash ≥ 6 alfanumerických znakov
        assert!(is_content_hashed("/main-4f2a9c1b.js"));
        assert!(is_content_hashed("/assets/AppIcon-abc123.png"));
        assert!(is_content_hashed("/app-A1B2C3D4E5.js")); // veľké písmena tiež
        assert!(is_content_hashed("main-4f2a9c1b.js")); // basename bez úvodného lomítka
        // nie hashed: stabilné mená štandardného flutter build web výstupu
        assert!(!is_content_hashed("/main.dart.js"));
        assert!(!is_content_hashed("/flutter_bootstrap.js"));
        assert!(!is_content_hashed("/assets/AssetManifest.bin.json"));
        assert!(!is_content_hashed("/assets/FontManifest.json"));
        assert!(!is_content_hashed("/fonts/MaterialIcons-Regular.otf"));
        assert!(!is_content_hashed("/icons/Icon-192.png"));
        assert!(!is_content_hashed("/favicon.png"));
        assert!(!is_content_hashed("/manifest.json"));
        assert!(!is_content_hashed("/version.json"));
        assert!(!is_content_hashed("/service_worker.js"));
        // nie hashed: príliš krátky hash, nealfanumerický znak, bez
        // prípony, bez pomlčky, prázdny hash, koncová pointa
        assert!(!is_content_hashed("/main-4f2a.js")); // hash 4 znaky
        assert!(!is_content_hashed("/main-4f2a1.js")); // hash 5 znakov
        assert!(!is_content_hashed("/main-4f2a1_2.js")); // podtržník nie je [A-Za-z0-9]
        assert!(!is_content_hashed("/no-extension"));
        assert!(!is_content_hashed("/dashes-only-.js")); // prázdny hash
        assert!(!is_content_hashed("/trailing-abcdef.")); // koncová pointa, prázdna prípona
        assert!(!is_content_hashed("/"));
        // Konzervatívna podmienka číslice: hash bez číslice (popisný token)
        // nie je content hash, aj keby mal ≥ 6 alfanumerických znakov.
        assert!(!is_content_hashed("/font-Material.otf")); // „Material“ bez číslice
        assert!(is_content_hashed("/font-Material1.otf")); // … s číslicou už hash je
    }

    /// Rozhodnutie o cache (BLOCKER #5600): index a stabilné mená →
    /// no-cache (revalidácia cez Last-Modified); immutable na rok len
    /// content-hashované meno.
    #[test]
    fn cache_rozhodnutie_stabilne_no_cache_hashovane_immutable() {
        assert_eq!(cache_control_for("/"), CACHE_NO_CACHE);
        assert_eq!(cache_control_for("/index.html"), CACHE_NO_CACHE);
        // stabilné mená štandardného flutter build web výstupu
        for path in [
            "/main.dart.js",
            "/flutter_bootstrap.js",
            "/assets/AssetManifest.bin.json",
            "/assets/FontManifest.json",
            "/fonts/MaterialIcons-Regular.otf",
            "/icons/Icon-192.png",
            "/favicon.png",
            "/manifest.json",
            "/version.json",
            "/service_worker.js",
        ] {
            assert_eq!(
                cache_control_for(path),
                CACHE_NO_CACHE,
                "{path} má stabilné meno → MUSÍ byť no-cache"
            );
        }
        // content-hashované mená
        assert_eq!(
            cache_control_for("/main-4f2a9c1b.js"),
            CACHE_IMMUTABLE,
            "content-hashované meno MUSÍ byť immutable"
        );
        assert_eq!(
            cache_control_for("/assets/AppIcon-abc123.png"),
            CACHE_IMMUTABLE
        );
    }
}
