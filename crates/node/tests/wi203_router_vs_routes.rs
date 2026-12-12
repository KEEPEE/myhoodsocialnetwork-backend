//! **WI 203 — stráž: SKUTOČNÝ router vs. tabuľka `ROUTES` (krížová kontrola).**
//!
//! # Trieda defektu, ktorú táto stráž končí
//!
//! `m131_route_table_and_declared_rights_match_exactly` porovnáva **dvie
//! deklarácie navzájom** — `ROUTES` a `REST_RIGHTS`. Route, ktorú autor
//! zaregistruje v `router()`, ale nenapíše ju do `ROUTES` ani do
//! `REST_RIGHTS`, je pre obe deklarácie neviditeľná: m131 je zelené
//! (65 vs 65), rights-probe ju neobzrie (iteruje cez `rest_rights()`),
//! CI ticho prejde a routa je neviditeľná pre audit práv. Presne toto sa
//! stalo v MR !120 a **opakuje sa to na maine** po WI 64/WI 65:
//! `GET /m/finance/books/{b}/transactions/report` a
//! `GET /m/finance/books/{b}/dashboard` stoja v `router()`, ale nie sú v
//! `ROUTES` ani v `REST_RIGHTS`. Invariant MYHSN-131 teda nechránil to,
//! čo sľuboval — porovnával deklaráciu s deklaráciou, nie deklaráciu so
//! skutočnosťou.
//!
//! # Čo stráž robí
//!
//! 1. **Extrakcia zo zdrojáku** (discovery): prečíta telo `router()`
//!    modulu a rekurzívne telá `router()` všetkých modulov, ktoré router
//!    `.merge()`-uje, a vyberie z nich každé `.route("<path>", <metódy>)`.
//!    Komentáre sa mażą, takže `.route(` v komentári nie je routa.
//! 2. **Krížová kontrola s kompilovanou deklaráciou**: množica
//!    `(path, method)` z routera vs. konštanta `ROUTES` (nie jej kópia v
//!    teste — priamo `node::modules::finance::ROUTES`). Routa v routeri
//!    bez záznamu v `ROUTES` = červená. Záznam v `ROUTES` bez routy v
//!    routeri = červená (orphan deklarácia, symetria).
//! 3. **Sonda na skutočnom routeri** (dôkaz, nie rozhodca): pre každú
//!    chýbajúcu routu pošle dopyt bez tokenu na konkrétnu cestu cez
//!    `modules_router` (brány `module_gate` + `module_auth`, rovnako ako
//!    v produkcii). `401` dokazuje, že routu router realne slúži; `404`
//!    by dokazoval, že extrakcia je fikcia. Dôkaz ide do hlášky,
//!    rozhoduje množinový rozdiel.
//!
//! Stráž **nezmení** `ROUTES` ani `REST_RIGHTS` — doplnenie tabuliek je
//! práca autora, ktorý routu pridal. Falošne zelená stráž je horšia ako
//! žiadna, preto pri nezrovnalosti test zlyhá a tabuľky sa musia zrovnat.
//!
//! Poznámky k parseru: pracuje po `strip_comments`; reťazce sú chránené
//! pri počítaní zátvoriek; raw reťazce sa normalizujú na `""` (v telách
//! `router()` sa nevyskytujú, cesty sú vždy bežné literály); char literály
//! s `{`/`(` sa v telách `router()` nevyskytujú a parser ich ošetruje ako
//! bežný text.

#[cfg(any(feature = "module-hello", feature = "module-finance"))]
use axum::http::Method;
use std::collections::BTreeSet;
#[cfg(any(feature = "module-hello", feature = "module-finance"))]
use std::path::Path;

#[cfg(feature = "module-finance")]
use axum::body::Body;
#[cfg(feature = "module-finance")]
use axum::http::Request;
#[cfg(feature = "module-finance")]
use axum::Router;
#[cfg(feature = "module-finance")]
use node::api::SharedStore;
#[cfg(feature = "module-finance")]
use node::modules::{ModuleRegistry, ModuleRouterState, ModulesConfig, ModulesState};
#[cfg(feature = "module-finance")]
use node::store::Store;
#[cfg(feature = "module-finance")]
use std::sync::Arc;
#[cfg(feature = "module-finance")]
use tower::ServiceExt;

// =============================================================================
// parser zdrojáka (stdlib, deterministický; testuje sa vlastnou fikciou dole)
// =============================================================================

#[cfg(any(feature = "module-hello", feature = "module-finance"))]
fn module_src(file: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/modules")
        .join(file)
}

fn starts_with(chars: &[char], i: usize, pat: &str) -> bool {
    pat.chars()
        .enumerate()
        .all(|(k, c)| i + k < chars.len() && chars[i + k] == c)
}

/// Index úvodzovky, ktorá uzatvára reťazec začínajúci na `open_quote`
/// (berie ohľad backslash-escapes). `chars.len()` = neuzavretý.
fn string_end(chars: &[char], open_quote: usize) -> usize {
    let mut i = open_quote + 1;
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 2,
            '"' => return i,
            _ => i += 1,
        }
    }
    chars.len()
}

/// Index zátvorky, ktorá uzatvára `chars[open]` (`(` alebo `{`); reťazce
/// vnútri sa preskakujú, takže `{b}` v ceste ani `()` v volaniach nepočítajú.
fn find_matching(chars: &[char], open: usize, close: char) -> Option<usize> {
    let open_c = chars[open];
    let mut depth = 1usize;
    let mut i = open + 1;
    while i < chars.len() {
        let c = chars[i];
        if c == '"' {
            i = string_end(chars, i) + 1;
            continue;
        }
        if c == open_c {
            depth += 1;
        } else if c == close {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

/// Vyhadí komentáre (`//`, vnorené `/* */`); reťazce ponechá, raw reťazce
/// normalizuje na `""` (nikdy neobsahujú cesty routov). Nové riadky ostávajú.
fn strip_comments(src: &str) -> String {
    let chars: Vec<char> = src.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(src.len());
    let mut i = 0usize;
    let mut block = 0usize;
    while i < n {
        let c = chars[i];
        if block > 0 {
            if starts_with(&chars, i, "/*") {
                block += 1;
                i += 2;
                continue;
            }
            if starts_with(&chars, i, "*/") {
                block -= 1;
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if starts_with(&chars, i, "//") {
            while i < n && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if starts_with(&chars, i, "/*") {
            block += 1;
            i += 2;
            continue;
        }
        if c == 'r' {
            let mut k = i + 1;
            let mut hashes = 0usize;
            while k < n && chars[k] == '#' {
                hashes += 1;
                k += 1;
            }
            if k < n && chars[k] == '"' {
                // raw reťazec: obsah zahodíme, necháme prázdny literál
                let mut j = k + 1;
                loop {
                    if j >= n {
                        break;
                    }
                    if chars[j] == '"' {
                        let mut p = j + 1;
                        let mut h = 0usize;
                        while p < n && h < hashes && chars[p] == '#' {
                            h += 1;
                            p += 1;
                        }
                        if h == hashes {
                            break;
                        }
                    }
                    j += 1;
                }
                out.push_str("\"\"");
                i = j + 1 + hashes;
                continue;
            }
        }
        if c == '"' {
            let end = string_end(&chars, i);
            out.extend(chars[i..=end.min(n - 1)].iter());
            i = end + 1;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

/// Telo `fn router(...)` (medzi prvou `{` a jej uzatvárajúcou `}`).
fn router_body(stripped: &str) -> Option<String> {
    let chars: Vec<char> = stripped.chars().collect();
    let at = (0..chars.len()).find(|&i| starts_with(&chars, i, "fn router("))?;
    let brace = (at..chars.len()).find(|&i| chars[i] == '{')?;
    let end = find_matching(&chars, brace, '}')?;
    Some(chars[brace + 1..end].iter().collect())
}

/// Metódy z method-router výrazu: kombinátory `get/post/put/delete/patch`
/// volané s `(`. `any()`/`method()` sa nedajú krížovo overiť voči
/// `(path, method)` a hlásia sa ako chyba — stráž ich nesmie ticho prejsť.
fn extract_methods(expr: &[char]) -> (Vec<String>, Vec<String>) {
    let mut methods = Vec::new();
    let mut errors = Vec::new();
    let mut i = 0usize;
    while i < expr.len() {
        let c = expr[i];
        if c == '"' {
            i = string_end(expr, i) + 1;
            continue;
        }
        if c.is_alphabetic() || c == '_' {
            let mut j = i;
            while j < expr.len() && (expr[j].is_alphanumeric() || expr[j] == '_') {
                j += 1;
            }
            let word: String = expr[i..j].iter().collect();
            let mut k = j;
            while k < expr.len() && expr[k].is_whitespace() {
                k += 1;
            }
            if k < expr.len() && expr[k] == '(' {
                match word.as_str() {
                    "get" | "post" | "put" | "delete" | "patch" => {
                        methods.push(word.to_uppercase());
                    }
                    "any" | "method" => errors.push(format!(
                        "kombinator `{word}()` sa nedá krížovo overiť voči ROUTES — použite explicitnú metódu"
                    )),
                    _ => {}
                }
            }
            i = j;
            continue;
        }
        i += 1;
    }
    (methods, errors)
}

/// Každé `.route("<path>", <expr>)` v tele: `(path, [METÓDY])`.
fn extract_routes(body: &[char]) -> (Vec<(String, Vec<String>)>, Vec<String>) {
    let mut routes = Vec::new();
    let mut errors = Vec::new();
    let mut i = 0usize;
    while i < body.len() {
        let c = body[i];
        if c == '"' {
            i = string_end(body, i) + 1;
            continue;
        }
        if c == '.' && starts_with(body, i, ".route(") {
            let open = i + 6;
            let Some(close) = find_matching(body, open, ')') else {
                errors.push(".route( bez uzatvorenej zátvorky — zdroj je pokrivkaný".to_string());
                i += 1;
                continue;
            };
            let mut j = open + 1;
            while j < close && body[j].is_whitespace() {
                j += 1;
            }
            if j >= close || body[j] != '"' {
                errors.push("prvý argument `.route(` musí byť string literal s cestou".to_string());
                i = close + 1;
                continue;
            }
            let path_end = string_end(body, j);
            if path_end >= close {
                errors.push("string literal cesty presahuje `.route(`".to_string());
                i = close + 1;
                continue;
            }
            let path: String = body[j + 1..path_end].iter().collect();
            let method_expr: Vec<char> = body[path_end + 1..close].to_vec();
            let (methods, errs) = extract_methods(&method_expr);
            if methods.is_empty() && errs.is_empty() {
                errors.push(format!("routa {path} nemá žiadny metodový kombinátor"));
            }
            errors.extend(errs);
            routes.push((path, methods));
            i = close + 1;
            continue;
        }
        i += 1;
    }
    (routes, errors)
}

/// Mená modulov, ktoré router `.merge()`-uje (`super::NAME::router()`).
/// Netransparentný merge je chyba — inak by routy z neho stráži unikli.
fn extract_merges(body: &[char]) -> (Vec<String>, Vec<String>) {
    let mut names = Vec::new();
    let mut errors = Vec::new();
    let mut i = 0usize;
    while i < body.len() {
        let c = body[i];
        if c == '"' {
            i = string_end(body, i) + 1;
            continue;
        }
        if c == '.' && starts_with(body, i, ".merge(") {
            let open = i + 6;
            let Some(close) = find_matching(body, open, ')') else {
                errors.push(".merge( bez uzatvorenej zátvorky".to_string());
                i += 1;
                continue;
            };
            let arg: String = body[open + 1..close].iter().collect();
            let arg = arg.trim();
            if let Some(prefix) = arg.strip_suffix("()") {
                let segs: Vec<&str> = prefix.split("::").collect();
                match segs.iter().position(|&s| s == "router") {
                    Some(pos) if pos > 0 => names.push(segs[pos - 1].to_string()),
                    Some(_) => errors.push(format!(
                        "merge `{arg}` — lokálny router nedokážem overiť voči submodulu"
                    )),
                    None => errors.push(format!(
                        "merge `{arg}` — čakal som `<modul>::router()`, inak routy unikajú stráži"
                    )),
                }
            } else {
                errors.push(format!(
                    "merge `{arg}` — nedokážem určiť submodul, ktorého routy treba overit"
                ));
            }
            i = close + 1;
            continue;
        }
        i += 1;
    }
    (names, errors)
}

/// Routy `router()` z `src/modules/<file>` + rekurzívne routy všetkých
/// `.merge()`-ovaných submodulov. Cyklus zastaví `visited`; neznámy merge
/// je chyba (routy by inak stráži unikli — presný opak toho, čo karta rieši).
#[cfg(any(feature = "module-hello", feature = "module-finance"))]
fn collect_router_routes(
    file: &str,
    visited: &mut BTreeSet<String>,
    errors: &mut Vec<String>,
) -> Vec<(String, String)> {
    if !visited.insert(file.to_string()) {
        return Vec::new();
    }
    let path = module_src(file);
    let Ok(src) = std::fs::read_to_string(&path) else {
        errors.push(format!(
            "stráž nevie čítať {}: {}",
            path.display(),
            "súbor chýba alebo je nečitateľný"
        ));
        return Vec::new();
    };
    let stripped = strip_comments(&src);
    let Some(body) = router_body(&stripped) else {
        errors.push(format!("{file} neobsahuje `fn router(` — stráž nevie overiť jeho routy"));
        return Vec::new();
    };
    let body_chars: Vec<char> = body.chars().collect();
    let (routes, errs) = extract_routes(&body_chars);
    errors.extend(errs);
    let mut out = Vec::new();
    for (p, ms) in routes {
        for m in ms {
            out.push((p.clone(), m));
        }
    }
    let (merges, merrs) = extract_merges(&body_chars);
    errors.extend(merrs);
    for name in merges {
        let child = format!("{name}.rs");
        if !module_src(&child).is_file() {
            errors.push(format!(
                "merge `{name}` v {file}: neviem nájsť src/modules/{child} — routy tohto merge by stráži unikli"
            ));
            continue;
        }
        out.extend(collect_router_routes(&child, visited, errors));
    }
    out
}

#[cfg(any(feature = "module-hello", feature = "module-finance"))]
fn declared_set(routes: &[(&'static str, Method)]) -> BTreeSet<(String, String)> {
    routes
        .iter()
        .map(|(p, m)| (p.to_string(), m.as_str().to_string()))
        .collect()
}

/// Srdce stráže: množinový rozdiel router vs. ROUTES. Vráti routy, ktoré
/// router stavia a `ROUTES` nema (aby ich volajúci mohol sonďovať).
fn cross_check(
    extracted: &[(String, String)],
    declared: &BTreeSet<(String, String)>,
    errors: &mut Vec<String>,
) -> Vec<(String, String)> {
    let set: BTreeSet<(String, String)> = extracted.iter().cloned().collect();
    if set.len() != extracted.len() {
        errors.push("router() registroval rovnakú (path, method) viackrát".to_string());
    }
    let missing: Vec<(String, String)> = set.difference(declared).cloned().collect();
    for (p, m) in &missing {
        errors.push(format!(
            "routa {m} {p} je registrovaná v router(), ale nemá záznam v ROUTES — trieda defektu !120"
        ));
    }
    for (p, m) in declared.difference(&set) {
        errors.push(format!(
            "ROUTES deklaruje {m} {p}, ktorú router() (vrátane merge-ov) vôbec nestavia"
        ));
    }
    missing
}

// =============================================================================
// sonda na skutočnom routeri (dôkaz pre chýbajúce routy)
// =============================================================================

#[cfg(feature = "module-finance")]
fn app_modules() -> Router {
    let store: SharedStore =
        Arc::new(std::sync::Mutex::new(Store::open_in_memory().expect("in-memory úložňa")));
    let modules = ModulesState::new(ModuleRegistry::builtin(), ModulesConfig::default());
    let st = ModuleRouterState {
        store,
        modules,
        media_rt: Arc::new(node::media::MediaRuntime::with_dir(
            std::env::temp_dir().join("myhsn-wi203-media"),
        )),
    };
    node::modules::modules_router(st)
}

#[cfg(feature = "module-finance")]
async fn probe(app: &Router, method: Method, uri: &str) -> axum::http::StatusCode {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .body(Body::empty())
        .expect("request");
    app.clone().oneshot(req).await.expect("oneshot").status()
}

/// `{param}` segmenty nahradí konkrétnou hodnotou, aby sa dala sonda poslať.
#[cfg(feature = "module-finance")]
fn concretize(path: &str) -> String {
    let mut out = String::new();
    let mut rest = path;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        match rest[i..].find('}') {
            Some(j) => {
                out.push_str("00000000-0000-4000-8000-000000000001");
                rest = &rest[i + j + 1..];
            }
            None => {
                out.push_str(&rest[i..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

// =============================================================================
// strážne testy
// =============================================================================

/// **Hlavná stráž karty WI 203:** každá routa, ktorú `finance::router()`
/// (vrátane `.merge()`-ovaných submodulov) skutočne stavia, musí mať záznam
/// v `finance::ROUTES` — a naopak. Routa v routeri bez záznamu v tabuľke je
/// červená; sonda na skutočnom routeri priloží dôkaz, že ju router slúži.
#[cfg(feature = "module-finance")]
#[tokio::test]
async fn wi203_router_and_routes_table_match_exactly_finance() {
    let mut errors: Vec<String> = Vec::new();
    let extracted = collect_router_routes("finance.rs", &mut BTreeSet::new(), &mut errors);
    assert!(
        !extracted.is_empty(),
        "stráž nenachádza v `router()` žiadnu routu — sama sa pokazila"
    );
    let declared = declared_set(node::modules::finance::ROUTES);
    assert!(
        !declared.is_empty(),
        "`ROUTES` je prázdna — stráž by nič nekryla"
    );
    let missing = cross_check(&extracted, &declared, &mut errors);
    if !missing.is_empty() {
        let app = app_modules();
        for (p, m) in &missing {
            let concrete = concretize(p);
            let method = Method::from_bytes(m.as_bytes())
                .expect("metóda routy musí byť platná HTTP metóda");
            let status = probe(&app, method, &concrete).await;
            errors.push(format!(
                "sonda na skutočnom routeri: {m} {concrete} -> {status} (401 dokazuje, že routu slúži router; 404 by znamenalo fikciu extrakcie)"
            ));
        }
    }
    assert!(
        errors.is_empty(),
        "WI 203 — stráž ROUTES vs. router(): {} chýb:\n{}",
        errors.len(),
        errors.join("\n")
    );
}

/// Rovnaká krížová kontrola pre modul `hello` — stráž platí pre každý
/// modul, nie len pre ten, kde sa defekt stal.
#[cfg(feature = "module-hello")]
#[test]
fn wi203_router_and_routes_table_match_exactly_hello() {
    let mut errors: Vec<String> = Vec::new();
    let extracted = collect_router_routes("hello.rs", &mut BTreeSet::new(), &mut errors);
    assert!(
        !extracted.is_empty(),
        "stráž nenachádza v `hello::router()` žiadnu routu"
    );
    let declared = declared_set(node::modules::hello::ROUTES);
    let _ = cross_check(&extracted, &declared, &mut errors);
    assert!(
        errors.is_empty(),
        "WI 203 — stráž ROUTES vs. router() (hello): {} chýb:\n{}",
        errors.len(),
        errors.join("\n")
    );
}

/// **Test stráže (záporná fikcia):** router s routou, ktorú tabuľka nemá,
/// MUSÍ byť označený. Toto je dôkaz, že stráž chytí triedu defektu !120,
/// aj keď sú tabuľky práve zrovnané.
#[test]
fn wi203_extractor_flags_route_missing_from_table() {
    let src = "pub fn router() -> Router<ModuleRouterState> {\n    Router::new()\n        .route(\"/m/x/ping\", get(ping))\n        .route(\n            \"/m/x/secret\",\n            get(secret).post(secret2),\n        )\n}\n";
    let stripped = strip_comments(src);
    let body = router_body(&stripped).expect("telíčko routeru");
    let body_chars: Vec<char> = body.chars().collect();
    let (routes, errs) = extract_routes(&body_chars);
    assert!(errs.is_empty(), "extrakcia hlási chyby: {errs:?}");
    let extracted: Vec<(String, String)> = routes
        .into_iter()
        .flat_map(|(p, ms)| ms.into_iter().map(move |m| (p.clone(), m)))
        .collect();
    let declared: BTreeSet<(String, String)> =
        [("/m/x/ping".to_string(), "GET".to_string())]
            .into_iter()
            .collect();
    let mut errors = Vec::new();
    let missing = cross_check(&extracted, &declared, &mut errors);
    assert_eq!(
        missing,
        vec![
            ("/m/x/secret".to_string(), "GET".to_string()),
            ("/m/x/secret".to_string(), "POST".to_string()),
        ],
        "stráž MUSÍ označiť routu v routeri bez záznamu v tabuľke — trieda defektu !120"
    );
    assert_eq!(errors.len(), 2, "každá chýbajúca routa má vlastné hlásenie: {errors:?}");
}

/// `.route(` v komentári nie je routa — inak by stráž bola nerozhodná.
#[test]
fn wi203_commented_route_is_not_extracted() {
    let src = "// .route(\"/m/x/ghost\", get(g))\n/* .route(\"/m/x/ghost2\", post(h)) */\npub fn router() { Router::new().route(\"/m/x/real\", get(r)) }\n";
    let stripped = strip_comments(src);
    let body = router_body(&stripped).expect("router");
    let body_chars: Vec<char> = body.chars().collect();
    let (routes, errs) = extract_routes(&body_chars);
    assert!(errs.is_empty(), "{errs:?}");
    assert_eq!(routes.len(), 1, "komentáre nesmú byť routy: {routes:?}");
    assert_eq!(routes[0].0, "/m/x/real");
}

/// Merge submodulu sa musí objaviť — inak by jeho routy stráži unikli.
#[test]
fn wi203_merge_is_discovered() {
    let src = "pub fn router() { Router::new().route(\"/a\", get(x)).merge(super::submod::router()) }";
    let stripped = strip_comments(src);
    let body = router_body(&stripped).expect("router");
    let body_chars: Vec<char> = body.chars().collect();
    let (names, errs) = extract_merges(&body_chars);
    assert!(errs.is_empty(), "{errs:?}");
    assert_eq!(names, vec!["submod".to_string()]);
}
