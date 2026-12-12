#![cfg(feature = "module-finance")]
//! **WI 188 + D-127 (#2235):** chybové fixtúry v `contracts/finance/` sú
//! **byte-exact kópiou obálky, ktorú klient naozaj dostane** — a **píše ich
//! BE golden test** (`write_or_compare` + `UPDATE_CONTRACTS=1`), nikto ručne,
//! žiadne výnimky. Prefix `modul: ` (interný detail
//! `StoreError::ModuleFailure`, `store.rs`) sa z klientskej správy orezáva v
//! mapovaní modulovej chyby (`reject()`, `rest_accounts.rs`) — preto ho
//! fixtúry ani živá obálka neobsahujú.
//!
//! Čo tento súbor dokazuje:
//! - **žijúce meranie + golden zápis:** `error_category_not_found.json` sa
//!   porovnáva **po znaku** s tým, čo klient reálne dostane, a zároveň ju
//!   zapisuje golden test (s placeholderom `<category_id>`);
//! - **golden zápis ďalších obálok:** `error_category_trashed.json` a
//!   `error_payee_inactive.json` (422, D-126) — každú píše živá REST
//!   cesta;
//! - **meranie na mapovaní tam, kde drôtová obálka nevzniká:**
//!   `plan_currency` (422, D-126) — `plan_create` nemá REST route,
//!   obálku rozhoduje `reject()`; fixtúra by klamala o tele, ktoré
//!   klient nedostáva (pozri CI job `contracts` pri WI 195);
//! - **stráž behu medzier:** žiadna chybová fixtúra nesmie v `error`
//!   obsahovať dve medzery za sebou (presne táto stráž odhalila 13 medzier
//!   vpísaných lomeným `format!` v !108).
//!
//! Vzor harnessu: `finance_wi186_category_exists.rs` — pomôcky sú zámerne
//! zhodné, aby sa dal diff dvoch rezov čítať ako diff. `write_or_compare`
//! je vzor z `finance_f18i_rez2_rest.rs` / `finance_wi195_plans_contracts.rs`.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi186_category_exists.rs`) ----------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi188-test-media")),
        node::calls::CallsState::off(shared.clone()),
        &node::cors::HttpConfig::default(),
        std::sync::Arc::new(node::roles::AuthConfig::default()),
        node::modules::ModulesConfig::default(),
        std::sync::Arc::new(node::caps::CreateGate::new(
            node::caps::ChannelsConfig::default(),
        )),
    )
}

const DUMMY_PHC: &str = "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHRzYWx0c2ExMg$c2lnbmlnLXNpZ25pZ2wtc2lnbmlnbC1zaWduaWdsLXNpZ25pZ2w";

fn now() -> u64 {
    std::time::UNIX_EPOCH
        .elapsed()
        .expect("system clock")
        .as_secs()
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
    s.put_session(
        &node::auth::hash_session_token(&token),
        &acc.id,
        now(),
        3600,
    )
    .unwrap();
    (acc.id, to_hex(&token))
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
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    let json: Value = if bytes.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(e) => {
                let text = String::from_utf8_lossy(&bytes).to_string();
                panic!("nie JSON pre {method} {path} (status {status}): {e} :: {text}");
            }
        }
    };
    (status, json)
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

/// Založ knihu RESTom; vráti `(book_id, owner_id, owner_token)`.
async fn book(app: &axum::Router, shared: &SharedStore, name: &str) -> (String, [u8; 32], String) {
    let seed = seed_for(&format!("book-{name}"));
    let (owner_id, token) = make_session(shared, &format!("owner-{name}"), &[&seed]);
    let (status, resp) = call(
        app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        Some(json!({"name": name, "template": "empty"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha sa má vytvoriť: {resp}");
    (
        resp["book"]["book_id"].as_str().unwrap().to_string(),
        owner_id,
        token,
    )
}

/// Kniha s jedným účtom.
async fn book_with_account(
    app: &axum::Router,
    shared: &SharedStore,
    name: &str,
) -> (String, String, String, String, String) {
    let (book_id, _owner, token) = book(app, shared, name).await;
    let txns = format!("/m/finance/books/{book_id}/transactions");
    let cats = format!("/m/finance/books/{book_id}/categories");
    let (_s, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(&token),
        Some(json!({"name": "Účet", "type": "checking", "currency": "EUR"})),
    )
    .await;
    let acc = body["account_id"].as_str().unwrap().to_string();
    (book_id, token, acc, txns, cats)
}

fn uid(i: u32) -> String {
    format!("{:08x}-0e84-41d4-a716-446655{:06x}", i, i)
}

/// Text z `contracts/finance/<subor>` — parsované, aby sa dal porovnať field.
fn contract_error_fixture(file: &str) -> Value {
    let path = format!("{}/../../contracts/finance/{}", env!("CARGO_MANIFEST_DIR"), file);
    let raw = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("{path}: {e}"))
}

// --- golden mechanismus (D-127: fixtúru píše BE test, nikto ručne) --------

fn contracts_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../contracts/finance")
        .canonicalize()
        .unwrap_or_else(|_| {
            let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/finance");
            std::fs::create_dir_all(&p).expect("create contracts/finance");
            p
        })
}

/// Vzor `write_or_compare` z `finance_f18i_rez2_rest.rs`: fixtúru **generuje
/// test** (`UPDATE_CONTRACTS=1`), inak sa porovnáva byte-exact. D-127:
/// `error_*.json` je kópia celej obálky — porovnáva sa celý objekt, nie
/// jednotlivé polia.
fn write_or_compare(name: &str, got: &Value) {
    let path = contracts_dir().join(name);
    let want = serde_json::to_string_pretty(got).expect("pretty json") + "\n";
    if std::env::var("UPDATE_CONTRACTS").is_ok() {
        std::fs::write(&path, &want).expect("zapis fixture");
        return;
    }
    let old = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("chýba kontraktový fixture {} — spusti UPDATE_CONTRACTS=1", path.display()));
    assert_eq!(old, want, "kontrakt {} sa líši od fixtureu (ak je zmena zámer, prepíš fixtures a zosynchronizuj FE kópiu, D-81)", name);
}

/// Aliasuje nestále hodnoty (UUID, dátumy, počty) na placeholdery, aby
/// fixtúra nebola krehká na každý ďalší beh. (Vzor `normalize_json` z D-69.)
fn normalize_json(v: &Value, ids: &[(&str, &str)]) -> Value {
    let s = serde_json::to_string_pretty(v).expect("serializacia");
    let mut s = s;
    for (real, alias) in ids {
        s = s.replace(real, alias);
    }
    serde_json::from_str(&s).expect("normalizovany json je platny")
}

// --- (1) živá obálka po znaku: fixtúra opisuje TO, ČO KLIENT DOSTÁVA ------

/// `error_category_not_found.json` je **celá** obálka bez interného prefixu
/// `modul: ` (ten orezáva `reject()`, D-127). Test ju porovnáva po znaku s
/// odpoveďou, ktorú reálne pošle `reject()`, a zároveň ju **píše** golden
/// mechanizmom — fixtúru teda nevyrába človek.
#[tokio::test]
async fn wi188_category_not_found_fixtura_byte_exact_s_zivou_obalkou() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_book_id, token, acc, txns, _cats) = book_with_account(&app, &shared, "wi188-a").await;
    let ghost = uid(0x1880);

    let (status, body) = call(
        &app,
        Method::POST,
        &txns,
        Some(&token),
        Some(json!({"account_id": acc, "date": "2026-09-09", "amount": "3.00", "category_id": ghost})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "neznáma kategória: {body}");
    assert_eq!(body["code"].as_str(), Some("category_not_found"), "{body}");

    let fixtura = contract_error_fixture("error_category_not_found.json");
    assert_eq!(
        body["code"].as_str(),
        fixtura["code"].as_str(),
        "kód fixtúry vs. živá odpoveď"
    );

    // golden zápis: fixtúru píše tento test, nie človek (D-127). **WI 327:**
    // zápis je PRED byte-exact čítaním fixtúry z disku — inak sa test po
    // zámernej zmene textu nikdy nedostane k vlastnému `write_or_compare`
    // (stráž by bránila regenerácii, ktorou je sám test povinný písať).
    // Bez `UPDATE_CONTRACTS` je `write_or_compare` sám o sebe byte-exact
    // strážou celej obálky, preto poradie ochranou driftu nič neuberá.
    write_or_compare(
        "error_category_not_found.json",
        &normalize_json(&body, &[(ghost.as_str(), "<category_id>")]),
    );

    // **WI 188 + D-127:** porovnanie je po znaku s celou obálkou. `reject()`
    // oreže internú predponu `modul: ` — fixtúra ju neobsahuje, lebo ju
    // klient nevidí. Placeholder `<category_id>` sa dosadzuje rovnako ako
    // zelený `wi125_d125_txn_create_k_kosu_422_category_trashed`.
    let fixtura = contract_error_fixture("error_category_not_found.json");
    let ocakavana = fixtura["error"]
        .as_str()
        .unwrap_or_default()
        .replace("<category_id>", &ghost);
    let ziva = body["error"].as_str().unwrap_or_default();
    assert_eq!(ziva, ocakavana, "živá obálka sedí s fixtúrou po znak");
    assert!(
        !ziva.starts_with("modul: "),
        "interná predpona sa nesmie vrátiť do klientskej správy (D-127): {ziva:?}"
    );
    assert!(
        !ziva.contains("  "),
        "beh medzier v klientskej hláške (lomený format!): {ziva:?}"
    );
}

// --- (1b) golden zápis ďalších chybových obálok (D-127) -------------------

async fn make_category(
    app: &axum::Router,
    token: &str,
    cats: &str,
    name: &str,
    parent_id: Option<&str>,
) -> String {
    let mut body = json!({"name": name, "kind": "expense"});
    if let Some(p) = parent_id {
        body["parent_id"] = json!(p);
    }
    let (status, resp) = call(app, Method::POST, cats, Some(token), Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "kategoria {name}: {resp}");
    resp["category_id"].as_str().unwrap().to_string()
}

async fn make_payee(app: &axum::Router, token: &str, payees: &str, name: &str) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        payees,
        Some(token),
        Some(json!({"name": name})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prijemca {name}: {resp}");
    resp["payee_id"].as_str().unwrap().to_string()
}

/// `error_category_trashed.json` — 422 `category_trashed` (D-125/D-126).
/// Kategória sa **najprv použije**, až potom ide do koša — inak by test
/// meral existenciu, nie použiteľnosť. Fixtúru píše tento test (D-127);
/// nestále UUID a dátum koša sú aliasované.
#[tokio::test]
async fn wi188_error_category_trashed_zapisuje_golden_test() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_book_id, token, acc, txns, cats) = book_with_account(&app, &shared, "wi188-t").await;
    let c = make_category(&app, &token, &cats, "Dovoz", None).await;
    // najprv legálne priradenie — dokaz, že kategória bola použiteľná
    let (status, resp) = call(
        &app,
        Method::POST,
        &txns,
        Some(&token),
        Some(json!({"account_id": acc, "date": "2026-04-01", "amount": "12.50", "category_id": c})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "použitie pred košom: {resp}");

    let (status, resp) = call(
        &app,
        Method::DELETE,
        &format!("{cats}/{c}?on=2026-04-02"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "zrušenie: {resp}");

    let (status, body) = call(
        &app,
        Method::POST,
        &txns,
        Some(&token),
        Some(json!({"account_id": acc, "date": "2026-04-03", "amount": "9.90", "category_id": c})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "nové priradenie k košu: {body}");
    assert_eq!(body["code"].as_str(), Some("category_trashed"), "{body}");
    assert!(
        !body["error"].as_str().unwrap_or_default().starts_with("modul: "),
        "interná predpona patrí mimo obálky (D-127): {body}"
    );

    write_or_compare(
        "error_category_trashed.json",
        &normalize_json(
            &body,
            &[(c.as_str(), "<category_id>"), ("2026-04-02", "<date>")],
        ),
    );
}

/// `error_payee_inactive.json` — 422 `payee_inactive` (**D-126 (#2232):**
/// zrušený príjemca existuje, ale je nepoužiteľný → 422, nie 409; 409 patrí
/// len konfliktu so stavom knihy). Správa je deterministická (menuje meno
/// príjemcu z testu), preto fixtúra nepotrebuje alias.
#[tokio::test]
async fn wi188_error_payee_inactive_zapisuje_golden_test() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, acc, txns, _cats) = book_with_account(&app, &shared, "wi188-p").await;
    let payees = format!("/m/finance/books/{book_id}/payees");
    let p = make_payee(&app, &token, &payees, "Zruseny dodavatelia").await;

    let (status, resp) = call(&app, Method::DELETE, &format!("{payees}/{p}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "zrušenie príjemcu: {resp}");

    let (status, body) = call(
        &app,
        Method::POST,
        &txns,
        Some(&token),
        Some(json!({"account_id": acc, "date": "2026-05-06", "amount": "9.00", "payee_id": p})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "neaktívny príjemca: {body}");
    assert_eq!(body["code"].as_str(), Some("payee_inactive"), "{body}");
    assert!(
        !body["error"].as_str().unwrap_or_default().starts_with("modul: "),
        "interná predpona patrí mimo obálky (D-127): {body}"
    );

    write_or_compare("error_payee_inactive.json", &body);
}

/// `plan_currency` — 422 (**D-126:** nezhoda meny plánu s menou cieľového
/// účtu = nepoužiteľná referencia, nie tvar hodnoty; 400 → 422). **Prečo tu
/// nevzniká fixtúra `error_plan_currency.json`:** `plan_create` nemá REST
/// POST route (klient posiela operáciu cez WS `fin.op`) a scheduler píše
/// nezhodu do `errors[]` 200 reportu — na živej REST ceste sa pre tento kód
/// **nevyrába drôtová obálka** (rovnaké zdôvodnenie už zapisuje CI job
/// `contracts` pri WI 195: „poučenie z `category_trash.json`“). D-127 viaže
/// fixtúry na obálku, ktorú klient naozaj dostáva — vymyslenú obálku by
/// fixtúra klamala. Kód a status preto meriame **na mapovaní, ktoré o nich
/// rozhoduje** (`reject()` na write-ceste `submit_core` — rovnaký dôvod ako
/// unit testy WI 149/197; D-74: netvrdiť o obálke, ktorú nik nemeral).
#[tokio::test]
async fn wi188_plan_currency_obalka_mapovania_je_422_bez_prefixu() {
    use axum::response::IntoResponse as _;
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, _token) = book(&app, &shared, "wi188-c").await;
    // účet v EUR (abeceda testu), plán v CZK — nezhoda meny
    let (_s, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(&_token),
        Some(json!({"name": "Účet", "type": "checking", "currency": "EUR"})),
    )
    .await;
    let acc = body["account_id"].as_str().unwrap().to_string();

    let limits = myhsn_core::modules::ModuleLimits::new(std::collections::BTreeMap::new());
    let err = node::modules::finance::rest_accounts::submit_core(
        &shared,
        &limits,
        &owner,
        &book_id,
        "plan_create",
        json!({
            "plan_id": "b1b1b1b1-b1b1-4b1b-8b1b-b1b1b1b1b1b1",
            "account_id": acc,
            "frequency": "monthly",
            "day_of_month": 31,
            "amount": "100.00",
            "currency": "CZK",
        }),
        None,
        "0e0e0e0e-0e0e-4e0e-8e0e-0e0e0e0e0e0e",
    )
    .expect_err("plan v inej mene než účet MUSÍ padnúť už pri zápise");

    let resp = err.into_response();
    assert_eq!(
        resp.status(),
        StatusCode::UNPROCESSABLE_ENTITY,
        "D-126: nezhoda meny je 422, nie 400/409"
    );
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    let envelope: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(envelope["code"].as_str(), Some("plan_currency"), "{envelope}");
    assert!(
        !envelope["error"].as_str().unwrap_or_default().starts_with("modul: "),
        "interná predpona patrí mimo obálky (D-127): {envelope}"
    );
    assert!(
        envelope["error"]
            .as_str()
            .unwrap_or_default()
            .contains("CZK")
            && envelope["error"].as_str().unwrap_or_default().contains("EUR"),
        "správa menuje obe meny (WI 59): {envelope}"
    );
}

// --- (2) statická stráž: žiadna error fixtúra nesmie mať beh medzier ------

/// Kontrakty stiahne FE ako súbory (D-81) — dve medzery vpísané lomeným
/// `format!` by sa na ňach nezmazali. Stráž platí pre **všetky** error
/// fixtúry naraz, nielen pre tie, ktoré mení táto karta.
#[test]
fn wi188_kazda_chybova_fixtura_plati_a_neobsahuje_beh_medzier() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/finance");
    let mut subory: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("contracts/finance musí existovať: {e}"))
        .map(|polozka| polozka.expect("položka adresára").path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("error_") && n.ends_with(".json"))
        })
        .collect();
    assert!(!subory.is_empty(), "v contracts/finance existujú error fixtúry");
    subory.sort();
    for cesta in subory {
        let text = std::fs::read_to_string(&cesta).expect("fixtúra je čitateľná");
        let hodnota: Value = serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("fixtúra {} je platný JSON: {e}", cesta.display()));
        let kod = hodnota["code"]
            .as_str()
            .unwrap_or_else(|| panic!("{} má `code`", cesta.display()));
        let error = hodnota["error"]
            .as_str()
            .unwrap_or_else(|| panic!("{} má `error`", cesta.display()));
        assert!(!kod.is_empty(), "{}: `code` nie je prázdny", cesta.display());
        assert!(
            !error.trim().is_empty(),
            "{}: `error` nie je prázdny",
            cesta.display()
        );
        assert!(
            !error.contains("  "),
            "{}: beh medzier v `error` (lomený format! v bráne): {error:?}",
            cesta.display()
        );
    }
}
