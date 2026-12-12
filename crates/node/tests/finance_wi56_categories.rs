#![cfg(feature = "module-finance")]
//! **F18e rez 1 (MYHSN-80 / WI 56):** vzory príjemcov ako hľadané operácie +
//! vnorené kategórie ako strom s materializovanou cestou.
//!
//! Karta: „Vzory príjemcov sú hľadané operácie, nie samostatná entita —
//! stránkovanie keyset. Vnorené kategórie sa ukladajú ako strom v projekcii
//! s materializovanou cestou, aby agregácia nedala rekurzívny dotaz.“
//!
//! Čo tento súbor dokazuje (každý test má fixtúru, bez ktorej by falošne
//! prešiel):
//! - **vzory = odvodené čítanie:** žiadna tabuľka vzorov, žiadna operácia
//!   vzoru; ponuka reaguje okamžite na `txn_create` (odvodenie z ledgera);
//! - **keyset na hranici:** dve strany, žiadny duplikát, žiadna strata,
//!   neúplný cursor hlasno 400 (D-35: OFFSET je blocker);
//! - **materializovaná cesta:** agregácia podstromu v hĺbke 6 sa rovná
//!   rekurzívnemu orákulu (rekurzia je LEN v teste, nikdy v produkte) a
//!   EXPLAIN QUERY PLAN ukazuje index ciest, nie rekurziu;
//! - **presun podstromu:** jedna UPDATE, cesty celého podstromu sedią,
//!   cyklus odmietnutý kódom `category_cycle`, strop hĺbky `category_depth_exceeded`;
//! - **aditivita:** priradenie kategórie existujúcej transakcii sa nemení;
//! - **D-35 rebuild:** strom sa rebuilduje z logu do tej istej projekcie;
//! - **D-69:** kľúče odpovedí sedia s fixture (payee_search, categories_list,
//!   category_aggregate); **D-74:** request fixtures sa prehrávajú proti handleru.
//!
//! Vzor harnessu: `finance_wi124_payees.rs` — pomôcky sú zámerne identické.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::{from_hex, to_hex};
use myhsn_core::seq::ChannelId;
use node::api::SharedStore;
use node::modules::finance;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi124_payees.rs`) ----------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi56-test-media")),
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

fn hex32(hex: &str) -> ChannelId {
    let raw = from_hex(hex).expect("hex kanála");
    let mut id = [0u8; 32];
    id.copy_from_slice(&raw);
    id
}

async fn book(
    app: &axum::Router,
    shared: &SharedStore,
    name: &str,
) -> (String, ChannelId, [u8; 32], String, [u8; 32]) {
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
        hex32(resp["channel"].as_str().unwrap()),
        owner_id,
        token,
        seed,
    )
}

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, p, |r| r.get(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
}

fn q_text(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> Option<String> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    match s
        .read_conn()
        .query_row(sql, p, |r| r.get::<_, Option<String>>(0))
    {
        Ok(v) => v,
        Err(rusqlite::Error::QueryReturnedNoRows) => None,
        Err(e) => panic!("dotaz {sql}: {e}"),
    }
}

/// Všetky textové hodnoty prvého stĺpca (PRAGMA table_info, EXPLAIN PLAN…).
fn q_all_text(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> Vec<String> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let mut stmt = s
        .read_conn()
        .prepare(sql)
        .unwrap_or_else(|e| panic!("prepare {sql}: {e}"));
    stmt.query_map(p, |r| r.get::<_, String>(0))
        .unwrap_or_else(|e| panic!("query {sql}: {e}"))
        .map(|r| r.expect("riadok"))
        .collect()
}

/// EXPLAIN QUERY PLAN: stĺpec `detail` (index 3) každého kroku plánu.
fn explain_plan(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> Vec<String> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let mut stmt = s
        .read_conn()
        .prepare(sql)
        .unwrap_or_else(|e| panic!("prepare {sql}: {e}"));
    stmt.query_map(p, |r| r.get::<_, String>(3))
        .unwrap_or_else(|e| panic!("query {sql}: {e}"))
        .map(|r| r.expect("riadok plánu"))
        .collect()
}

// --- pomôcky pre tento rez -------------------------------------------------

/// Založ knihu s účtom a vráti `(book_id, token, acc, txns, payees, cats)`.
async fn book_with_account(
    app: &axum::Router,
    shared: &SharedStore,
    name: &str,
) -> (String, String, String, String, String, String) {
    let (book_id, _ch, _owner, token, _seed) = book(app, shared, name).await;
    let txns = format!("/m/finance/books/{book_id}/transactions");
    let payees = format!("/m/finance/books/{book_id}/payees");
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
    (book_id, token, acc, txns, payees, cats)
}

/// Vytvor kategóriu RESTom a vráti jej `category_id`.
async fn make_category(
    app: &axum::Router,
    token: &str,
    cats: &str,
    name: &str,
    kind: &str,
    parent_id: Option<&str>,
) -> String {
    let mut body = json!({"name": name, "kind": kind});
    if let Some(p) = parent_id {
        body["parent_id"] = json!(p);
    }
    let (status, resp) = call(app, Method::POST, cats, Some(token), Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "kategoria {name}: {resp}");
    resp["category_id"].as_str().unwrap().to_string()
}

/// Vytvor transakciu (voliteľne kategória / príjemca / splits) a vráti `tx_id`.
#[allow(clippy::too_many_arguments)] // vzor finance_f18c_accounts.rs:400
async fn make_txn(
    app: &axum::Router,
    token: &str,
    txns: &str,
    acc: &str,
    date: &str,
    amount: &str,
    category_id: Option<&str>,
    payee_id: Option<&str>,
    splits: Option<Value>,
) -> String {
    let mut body = json!({"account_id": acc, "date": date, "amount": amount});
    if let Some(c) = category_id {
        body["category_id"] = json!(c);
    }
    if let Some(p) = payee_id {
        body["payee_id"] = json!(p);
    }
    if let Some(s) = splits {
        body["splits"] = s;
    }
    let (status, resp) = call(app, Method::POST, txns, Some(token), Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "transakcia: {resp}");
    resp["tx_id"].as_str().unwrap().to_string()
}

async fn aggregate(
    app: &axum::Router,
    token: &str,
    cats: &str,
    id: &str,
    query: &str,
) -> (StatusCode, Value) {
    call(
        app,
        Method::GET,
        &format!("{cats}/{id}/aggregate{query}"),
        Some(token),
        None,
    )
    .await
}

fn sorted_keys(v: &Value) -> Vec<String> {
    let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
    k.sort();
    k
}

fn fixture_keys(path: &str, key: &str) -> Vec<String> {
    let fx: Value =
        serde_json::from_str(&std::fs::read_to_string(path).expect("fixture")).expect("JSON");
    let mut k: Vec<String> = fx[key]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    k.sort();
    k
}

/// **Rekurzívne orákulum — LEN v teste.** Produkčná agregácia musí dať
/// rovnaké číslo bez rekurzie; keby materializovaná cesta klamala (presun
/// bez podstromu, zlý prefix), tieto dve čísla sa rozídu.
///
/// **WI 469:** orákulum zrkadlí produkčný `subtree_aggregate` — v oboch
/// poddopytoch má ten istý predikát nôh (`transfer_link::
/// EXCLUDE_LIVE_TRANSFER_LEGS`, D-37: orákulum sa nemôže rozísť s textom
/// produkčného fragmentu, lebo číta tú istú konštantu) a ten istý filter
/// koša (`t.trashed_on IS NULL`; produkcia `t.status` nefiltruje, ani
/// orákulum nefiltruje). Bez predikátu by porovnanie na fixtúre s nohou
/// prevodu dokazovalo zhodu len náhodou — obe strany musia počítať tú
/// istú množinu.
fn oracle_subtree_sum(shared: &SharedStore, book_id: &str, root: &str) -> (i64, i64) {
    let nohy = node::modules::finance::transfer_link::EXCLUDE_LIVE_TRANSFER_LEGS;
    let sql = format!(
        "WITH RECURSIVE sub(category_id) AS ( \
           SELECT category_id FROM fin_category WHERE book_id = ?1 AND category_id = ?2 \
           UNION ALL \
           SELECT c.category_id FROM fin_category c \
             JOIN sub s ON c.parent_id = s.category_id WHERE c.book_id = ?1 \
         ) \
         SELECT \
           (SELECT COALESCE(SUM(t.amount),0) FROM fin_transaction t \
              JOIN sub s ON t.category_id = s.category_id \
             WHERE t.book_id = ?1 AND t.trashed_on IS NULL {nohy}), \
           (SELECT COALESCE(SUM(x.amount),0) FROM fin_tx_split x \
              JOIN sub s ON x.category_id = s.category_id \
              JOIN fin_transaction t ON t.book_id = x.book_id AND t.tx_id = x.tx_id \
             WHERE x.book_id = ?1 AND t.trashed_on IS NULL {nohy})"
    );
    let (tx, sp) = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let mut stmt = s.read_conn().prepare(&sql).unwrap();
        stmt.query_row((book_id, root), |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
    };
    (tx, sp)
}

// --- migrácia V11 ----------------------------------------------------------

/// Dôkaz, že ladder aplikoval **V11**: stĺpce stromu + index ciest existujú.
/// Bez migrácie by tento test spadol — a bez neho by falošne prešiel test,
/// ktorý len volá REST (ten by padol až neskôr na inom mieste a maskoval
/// chýbajúcu migráciu).
#[tokio::test]
async fn v11_prida_stlpce_stromu_a_index() {
    let shared = store();
    let _ = book(
        &router_with(shared.clone()),
        &shared,
        "wi56-migracia",
    )
    .await;
    // F18g (WI 58) pridal V12 — test dôkazuje **V11** (stĺpce/index nižšie),
    // nesmie pinovať presný vrchol laddera, inak každá budúca migrácia
    // zlomí cudzí test. Dôkaz V11 aplikácie je pragma_table_info below.
    let ladder_top = finance::FIN_SCHEMA_VERSION;
    assert!(ladder_top >= 11, "ladder musí siahať aspoň po V11");
    let cols = q_all_text(
        &shared,
        "SELECT name FROM pragma_table_info('fin_category')",
        &[],
    );
    for want in ["parent_id", "path", "depth"] {
        assert!(
            cols.iter().any(|c| c.contains(want)),
            "fin_category musí mať stĺpec {want}: {cols:?}"
        );
    }
    let idx = q_all_text(
        &shared,
        "SELECT name FROM sqlite_master WHERE type='index' AND name='fin_category_path'",
        &[],
    );
    assert_eq!(idx, vec!["fin_category_path"], "index ciest musí existovať");
}

// --- strom: CRUD, výpis, zmluva -------------------------------------------

#[tokio::test]
async fn strom_kategorii_crud_vypis_a_zmluva_d69() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_book_id, token, _acc, _txns, _payees, cats) =
        book_with_account(&app, &shared, "wi56-strom").await;

    let a = make_category(&app, &token, &cats, "Domy", "expense", None).await;
    let b = make_category(&app, &token, &cats, "Energie", "expense", Some(&a)).await;
    let c = make_category(&app, &token, &cats, "Elektrina", "expense", Some(&b)).await;
    let d = make_category(&app, &token, &cats, "Príjem", "income", None).await;

    let (status, body) = call(&app, Method::GET, &cats, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "výpis: {body}");
    let items = body["items"].as_array().unwrap();
    assert_eq!(items.len(), 4, "štyri kategórie: {body}");

    // **Stromové poradie:** rodič tesne pred svojimi potomkami, podstrom
    // súvislý — to materializovaná cesta dáva zadarmo (ORDER BY path).
    // Sousedstvo strážime indexmi, nie absolútnym poradím: korene navzájom
    // radí UUID, to je deterministické, ale nie predmetom tejto stráže.
    let pos = |id: &str| -> usize {
        items
            .iter()
            .position(|i| i["category_id"] == id)
            .unwrap_or_else(|| panic!("kategoria {id} nie je vo vypise: {items:?}"))
    };
    assert_eq!(pos(&b), pos(&a) + 1, "potomok musi nasledovat tesne za rodicom");
    assert_eq!(pos(&c), pos(&b) + 1, "podstrom musi byt súvislý");
    assert_ne!(pos(&d), pos(&a) + 1, "cudzí koreň nesmie byt súčasťou podstromu a");

    let by_id = |id: &str| -> Value {
        items.iter().find(|i| i["category_id"] == id).unwrap().clone()
    };
    assert_eq!(by_id(&a)["parent_id"], Value::Null, "koreň má parent null");
    assert_eq!(by_id(&a)["path"].as_str().unwrap(), format!("/{a}/"));
    assert_eq!(by_id(&a)["depth"].as_i64().unwrap(), 1);
    assert_eq!(by_id(&b)["parent_id"].as_str().unwrap(), a);
    assert_eq!(by_id(&b)["path"].as_str().unwrap(), format!("/{a}/{b}/"));
    assert_eq!(by_id(&b)["depth"].as_i64().unwrap(), 2);
    assert_eq!(by_id(&c)["path"].as_str().unwrap(), format!("/{a}/{b}/{c}/"));
    assert_eq!(by_id(&c)["depth"].as_i64().unwrap(), 3);

    // **D-69:** kľúče skutočnej odpovede = kľúče fixture, ktorú si FE vendoruje.
    assert_eq!(sorted_keys(&body), fixture_keys("../../contracts/finance/categories_list.json", "klice"));
    assert_eq!(
        sorted_keys(&items[0]),
        fixture_keys("../../contracts/finance/categories_list.json", "klice_položky")
    );
}

/// Implicitné kategórie zo šablóny (existujúce správanie) dostanú vďaka
/// `apply_book_create` **tú istú** materializovanú cestu ako backfill V11 —
/// aditivita: staré dáta sú korene nového stromu, nič sa nepremenovalo.
#[tokio::test]
async fn sablonove_kategorie_su_korene_stromu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (owner_id, token) = make_session(&shared, "owner-sablon", &[&seed_for("sablon")]);
    let _ = owner_id;
    let (status, resp) = call(
        &app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        Some(json!({"name": "Šablóna", "template": "family"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha so šablónou: {resp}");
    let book_id = resp["book"]["book_id"].as_str().unwrap().to_string();
    let cats = format!("/m/finance/books/{book_id}/categories");
    let (status, body) = call(&app, Method::GET, &cats, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "výpis: {body}");
    let items = body["items"].as_array().unwrap();
    assert!(
        !items.is_empty(),
        "šablóna family musí mať kategórie (existujúce správanie)"
    );
    for i in items {
        assert_eq!(i["parent_id"], Value::Null, "šablóna je plochá = korene");
        assert_eq!(i["depth"].as_i64().unwrap(), 1);
        let id = i["category_id"].as_str().unwrap();
        assert_eq!(i["path"].as_str().unwrap(), format!("/{id}/"));
    }
}

// --- WI 442: osobná (family) šablóna — oprava `Príjem` (sk) ------------------

/// WI 442: šablóna `family` je to, čo frontend nazýva „osobná“ kniha.
/// Slovenský stĺpec musí byť po slovensky (`Príjem`, nie české `Příjem`).
///
/// **Rozhodnutie directora #5661 (voľba 3): `Zábava` sa do seedu nedáva** —
/// `Voľný čas` je ekvivalent „zábava“ z minima #5097 a dve prekrývajúce sa
/// kategórie nechceme. Test to pinuje negáciou, aby sa to nikam nevrátilo.
#[tokio::test]
async fn wi56_osobna_sablona_ma_menujucich_sest_kategorii() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_owner_id, token) = make_session(&shared, "owner-wi442-a", &[&seed_for("wi442-a")]);
    let (status, resp) = call(
        &app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        Some(json!({"name": "Osobná", "template": "family", "lang": "sk"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha family/sk: {resp}");
    let book_id = resp["book"]["book_id"].as_str().unwrap().to_string();
    let cats = format!("/m/finance/books/{book_id}/categories");
    let (status, body) = call(&app, Method::GET, &cats, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "výpis: {body}");
    let names: Vec<&str> = body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["name"].as_str().unwrap())
        .collect();
    // šesť z minima #5097: jedlo, bývanie, doprava, zdravie, príjem — a
    // `Voľný čas` ako ekvivalent zábavy (#5661)
    for expected in ["Príjem", "Jedlo", "Bývanie", "Doprava", "Zdravie", "Voľný čas"] {
        assert!(names.contains(&expected), "chýba {expected}: {names:?}");
    }
    assert!(
        !names.contains(&"Příjem"),
        "české `ř` sa nesmie vrátiť späť: {names:?}"
    );
    assert!(
        !names.contains(&"Zábava"),
        "#5661: `Zábava` v seede nie je, `Voľný čas` ju pokrýva: {names:?}"
    );
}

/// **WI 442 — časť rozhodnutia #5660:** „Pridaj test, ktorý pinuje sk názvy
/// seedu `family` (žiadne české znaky `ř`, `ě`, `ů` v sk stĺpci)."
///
/// Chýbajúce písmeno v názve kategórie je presne ten typ chyby, ktorú
/// používateľ vidí v prvý deň v rozpočte. Test nie je o jednom mene:
/// sčítava **celý** sk stĺpec seedu a zakazuje v ňom tri české znaky
/// (malé aj veľké). `Příjem` tu padne, `Príjem` nie — slovenské `í` ani
/// ostatné diacritiky (`ô`, `ľ`, `ŕ`, …) zakázané nie sú, to nie je chyba.
#[tokio::test]
async fn wi56_sk_nazvy_seedu_family_obsahuju_len_slovensku_diacritiku() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_owner_id, token) = make_session(&shared, "owner-wi442-e", &[&seed_for("wi442-e")]);
    let (status, resp) = call(
        &app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        Some(json!({"name": "Diakritika", "template": "family", "lang": "sk"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha family/sk: {resp}");
    let book_id = resp["book"]["book_id"].as_str().unwrap().to_string();
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/categories"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "výpis: {body}");
    let names: Vec<&str> = body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["name"].as_str().unwrap())
        .collect();
    assert!(!names.is_empty(), "seed musí niečo priniesť");
    for zakazany in ['ř', 'Ř', 'ě', 'Ě', 'ů', 'Ů'] {
        for name in &names {
            assert!(
                !name.contains(zakazany),
                "sk stĺpec seedu obsahuje české `{zakazany}` v názve \"{name}\": {names:?}"
            );
        }
    }
    // a menovite ten opravený názov — aby test nemohol zelenieť po vymazaní seedu
    assert!(names.contains(&"Príjem"), "chýba `Príjem`: {names:?}");
}

/// WI 442: seedovaná `Voľný čas` je **bežná** kategória — nie konštanta.
/// Dvere sú tie isté ako pri ručne vytvorenej: `PUT …/categories/{c}`
/// (WI 168, predloha `rename` v `finance_wi168_category_rename.rs`) a
/// `DELETE …/categories/{c}` (WI 125, predloha `trash` v
/// `finance_wi125_category_trash.rs`).
#[tokio::test]
async fn wi56_seedovana_kategoria_je_bezna_premenuj_a_zmaz() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_owner_id, token) = make_session(&shared, "owner-wi442-b", &[&seed_for("wi442-b")]);
    let (status, resp) = call(
        &app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        Some(json!({"name": "Osobná", "template": "family", "lang": "sk"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha family/sk: {resp}");
    let book_id = resp["book"]["book_id"].as_str().unwrap().to_string();
    let cats = format!("/m/finance/books/{book_id}/categories");
    let (status, body) = call(&app, Method::GET, &cats, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "výpis: {body}");
    let seed = body["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["name"].as_str() == Some("Voľný čas"))
        .expect("seedovaná `Voľný čas` musí existovať")
        .clone();
    let id = seed["category_id"].as_str().unwrap().to_string();

    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("{cats}/{id}"),
        Some(&token),
        Some(json!({"name": "Voľný čas a kultúra"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "seedovanú kategóriu možno premenovať: {body}"
    );

    let (status, body) = call(
        &app,
        Method::DELETE,
        &format!("{cats}/{id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "seedovanú kategóriu možno zmazať do koša: {body}"
    );

    // čítanie to ukazuje oboje: nové meno + koš (WI 189: `trashed_on` aditívne,
    // D-09: riadok zostáva, pribudol len deň koša)
    let (status, body) = call(&app, Method::GET, &cats, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "výpis po zmazaní: {body}");
    let row = body["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["category_id"].as_str() == Some(id.as_str()))
        .expect("položka v koši zostáva vo výpise (WI 189)");
    assert_eq!(
        row["name"].as_str(),
        Some("Voľný čas a kultúra"),
        "premenovanie prešlo: {row}"
    );
    assert!(row["trashed_on"].is_string(), "kategória je v koši: {row}");
}

/// WI 442: (a) seed je jeden priechod — presne 10 kategórií, žiadne
/// `category_id` duplikát; (b) id je derivované z `book_id` + názvu
/// (`category_uuid` v `finance.rs`), nie z názvu knihy: druhá kniha s
/// **rovnakým názvom** dostane iné `category_id`.
#[tokio::test]
async fn wi56_seed_idempotentny_a_derivovany_z_knihy() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_owner_id, token) = make_session(&shared, "owner-wi442-c", &[&seed_for("wi442-c")]);

    let (status, resp) = call(
        &app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        Some(json!({"name": "Dvojka", "template": "family", "lang": "sk"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha A: {resp}");
    let book_a = resp["book"]["book_id"].as_str().unwrap().to_string();
    let (status, body_a) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_a}/categories"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "výpis A: {body_a}");
    let items_a = body_a["items"].as_array().unwrap();
    assert_eq!(
        items_a.len(),
        10,
        "family má presne 10 kategórií — #5661: bez `Zábavy`: {body_a}"
    );
    let ids_a: Vec<&str> = items_a
        .iter()
        .map(|i| i["category_id"].as_str().unwrap())
        .collect();
    let mut uniq = ids_a.clone();
    uniq.sort();
    uniq.dedup();
    assert_eq!(uniq.len(), ids_a.len(), "duplikát category_id: {ids_a:?}");

    // druhá kniha: rovnaký názov, rovnaká šablóna
    let (status, resp_b) = call(
        &app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        Some(json!({"name": "Dvojka", "template": "family", "lang": "sk"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha B: {resp_b}");
    let book_b = resp_b["book"]["book_id"].as_str().unwrap().to_string();
    assert_ne!(book_b, book_a, "knihy sú dve rôzne");
    let (status, body_b) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_b}/categories"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "výpis B: {body_b}");
    let items_b = body_b["items"].as_array().unwrap();
    assert_eq!(items_b.len(), 10, "rovnaká šablóna, rovnaký rozsah: {body_b}");
    let ids_b: Vec<&str> = items_b
        .iter()
        .map(|i| i["category_id"].as_str().unwrap())
        .collect();
    for id in &ids_b {
        assert!(
            !ids_a.contains(id),
            "id derivované z book_id+názvu sa nesmie opakovať medzi knihami: {id}"
        );
    }
    // mená sedią — líšia sa len id
    let mut names_a: Vec<&str> = items_a.iter().map(|i| i["name"].as_str().unwrap()).collect();
    let mut names_b: Vec<&str> = items_b.iter().map(|i| i["name"].as_str().unwrap()).collect();
    names_a.sort();
    names_b.sort();
    assert_eq!(names_a, names_b, "rovnaká šablóna, rovnaké mená");
}

/// Deterministické `op_id` (verzia 4 / varianta 10, aby prešlo `is_uuid`).
/// Prevzaté z `finance_wi277_book_template.rs:205`, nie vymyslené — tam sa
/// rovnaký generátor používa na kroky šablóny.
fn wi442_op_id(n: u64) -> String {
    let h = (n ^ 0x5def_567b_d4a9_d4ed).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let g1 = ((h >> 40) & 0xffff_ffff) as u32;
    let g2 = ((h >> 24) & 0x0fff) as u32;
    let g3 = ((h >> 12) & 0x0fff) as u32;
    let g4 = (h & 0xffff) as u32;
    let g5 = h.wrapping_mul(0xbf58_476d_1ce4_e5b9) & 0x0000_ffff_ffff_ffff;
    format!("{g1:08x}-4{g2:03x}-8{g3:03x}-{g4:04x}-{g5:012x}")
}

/// **WI 442 AC 2 — doslovné znenie kritéria:** „druhá aplikácia šablóny
/// nevytvorí duplikáty (dedup značka, nie kontrola v klientovi)".
///
/// Značka je `fin_applied_op`: `apply_op` robí `INSERT OR IGNORE INTO
/// fin_applied_op (op_id, record_hash)` a pri `seen == 0` vráti `Ok(())`
/// **bez aplikácie** (`finance.rs:4376-4383`). Test preto aplikuje tú istú
/// operáciu druhýkrát s **iným `record_hash`** — ťažší prípad, lebo dedup
/// drží po `op_id`, nie po zázname.
///
/// `data.categories` nie sú vymyslené: beriem ich z odpovede RESTu, kde ich
/// doplnila produkcia (`categories_json`, `finance.rs:5523`). Envelope staviame
/// sami len preto, že `records.raw` je binárny `Envelope` (nie JSON op), takže
/// sa z neho op nedá priamo parsovať — pozri `finance_backup_f18p.rs:190`.
#[tokio::test]
async fn wi56_seed_druha_aplikacia_tej_istej_opie_neduplikuje() {
    let shared = store();
    let app = router_with(shared.clone());
    let (owner_id, token) = make_session(&shared, "owner-wi442-d", &[&seed_for("wi442-d")]);
    let (status, resp) = call(
        &app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        Some(json!({"name": "Dedup", "template": "family", "lang": "sk"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha family/sk: {resp}");
    let seed = resp["categories"].clone();
    assert_eq!(
        seed.as_array().unwrap().len(),
        10,
        "produkcia doplnila seed do odpovede: {resp}"
    );

    let envelope = json!({
        "op_id": wi442_op_id(1),
        "type": "book_create",
        "book_id": wi442_op_id(9001),
        "ts": 1_700_000_000_i64,
        "by": to_hex(&owner_id),
        "data": {
            "name": "Dedup",
            "template": "family",
            "lang": "sk",
            "categories": seed,
        },
    });
    let parsed = finance::parse_op_in(&envelope.to_string(), finance::ParseMode::Live)
        .unwrap_or_else(|e| panic!("parse: {}", e.reason));
    let book_id = parsed.book_id.clone();

    {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::apply_op(s.read_conn(), &parsed, &myhsn_core::record::RecordHash([1u8; 32]))
            .unwrap_or_else(|e| panic!("prvá aplikácia: {e}"));
    }
    let first = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_category WHERE book_id = ?1",
        &[&book_id],
    );
    assert_eq!(first, 10, "prvá aplikácia musí nakresliť seed: {first}");

    {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::apply_op(s.read_conn(), &parsed, &myhsn_core::record::RecordHash([2u8; 32]))
            .unwrap_or_else(|e| panic!("druhá aplikácia: {e}"));
    }
    let second = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_category WHERE book_id = ?1",
        &[&book_id],
    );
    let books = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_book WHERE book_id = ?1",
        &[&book_id],
    );
    assert_eq!(second, first, "druhá aplikácia pridalá kategórie");
    assert_eq!(books, 1, "druhá aplikácia pridalá knihu");
}

// --- keyset na hranici (D-35: žiadny OFFSET) -------------------------------

#[tokio::test]
async fn keyset_vypisu_kategori_na_hranici_dve_strany() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_b, token, _acc, _txns, _p, cats) =
        book_with_account(&app, &shared, "wi56-keyset-c").await;
    for n in 0..5 {
        make_category(&app, &token, &cats, &format!("K{n}"), "expense", None).await;
    }
    // výpis je po ceste = po category_id (korene `/id/`), poradie poznáme zo
    // sortu; poskladáme cursor ručne, aby test nezávisel od impl. poradia.
    let (status, all) = call(&app, Method::GET, &cats, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    let ordered: Vec<(String, String)> = all["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            (
                i["path"].as_str().unwrap().to_string(),
                i["category_id"].as_str().unwrap().to_string(),
            )
        })
        .collect();

    // strana 1
    let (status, p1) = call(&app, Method::GET, &format!("{cats}?limit=2"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "strana 1: {p1}");
    assert_eq!(p1["items"].as_array().unwrap().len(), 2);
    // strana 2: cursor = posledný riadok strany 1
    let last = &p1["items"].as_array().unwrap()[1];
    let cur = format!(
        "{}?limit=2&after_name={}&after_id={}",
        cats,
        last["path"].as_str().unwrap(),
        last["category_id"].as_str().unwrap()
    );
    let (status, p2) = call(&app, Method::GET, &cur, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "strana 2: {p2}");
    assert_eq!(p2["items"].as_array().unwrap().len(), 2);
    // strana 3: zvyšok
    let last2 = &p2["items"].as_array().unwrap()[1];
    let cur2 = format!(
        "{}?limit=2&after_name={}&after_id={}",
        cats,
        last2["path"].as_str().unwrap(),
        last2["category_id"].as_str().unwrap()
    );
    let (status, p3) = call(&app, Method::GET, &cur2, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "strana 3: {p3}");
    assert_eq!(p3["items"].as_array().unwrap().len(), 1);

    // **Žiadny duplikát, žiadna strata:** zlepené strany = celý výpis presne
    // v poradí. OFFSET by túto vlastnosť pri medzizápise nedržal; keyset áno.
    let mut paged: Vec<(String, String)> = Vec::new();
    for p in [&p1, &p2, &p3] {
        for i in p["items"].as_array().unwrap() {
            paged.push((
                i["path"].as_str().unwrap().to_string(),
                i["category_id"].as_str().unwrap().to_string(),
            ));
        }
    }
    assert_eq!(paged, ordered, "strany sa musia rovnať celému výpisu bez duplikátov/strát");
}

/// Neúplný cursor (jedna zložka dvojice) je preklep, nie zámer — D-64:
/// hlasno 400 menom, nie tichá prvá strana.
#[tokio::test]
async fn neuplny_cursor_hlasny_400() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_b, token, _acc, _txns, payees, cats) =
        book_with_account(&app, &shared, "wi56-cursor").await;
    make_category(&app, &token, &cats, "X", "expense", None).await;
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("{cats}?after_name=%2Fabc%2F"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "chýbajúci after_id: {body}");
    assert_eq!(body["code"].as_str(), Some("keyset_incomplete"));
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("{payees}/search?after_usage=2026-01-01"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "chýbajúci after_payee_id: {body}");
    assert_eq!(body["code"].as_str(), Some("keyset_incomplete"));
    // **Obojsstranne:** polovičný cursor je preklep v oboch smeroch.
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("{payees}/search?after_payee_id=6f0e8400-e29b-41d4-a716-446655440002"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "chýbajúci after_usage: {body}");
    assert_eq!(body["code"].as_str(), Some("keyset_incomplete"));
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("{cats}?after_id=6f0e8400-e29b-41d4-a716-446655440002"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "chýbajúci after_name: {body}");
    assert_eq!(body["code"].as_str(), Some("keyset_incomplete"));
}

// --- vzory príjemcov: odvodené, keyset, žiadna entita ----------------------

#[tokio::test]
async fn vzory_odvodene_z_ledgera_keyset_na_hranici_d69() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_b, token, acc, txns, payees, _cats) =
        book_with_account(&app, &shared, "wi56-vzory").await;

    let p1 = make_payee(&app, &token, &payees, "Coffeina s.r.o.").await;
    let p2 = make_payee(&app, &token, &payees, "Národný športový").await;
    let p3 = make_payee(&app, &token, &payees, "Zatiaľ nepoužitý").await;

    // P1 dvakrát (2026-01-05, 2026-03-01), P2 raz (2026-02-10), P3 nikdy.
    make_txn(&app, &token, &txns, &acc, "2026-01-05", "5.00", None, Some(&p1), None).await;
    make_txn(&app, &token, &txns, &acc, "2026-03-01", "7.50", None, Some(&p1), None).await;
    make_txn(&app, &token, &txns, &acc, "2026-02-10", "3.00", None, Some(&p2), None).await;

    let search = format!("{payees}/search");
    let (status, body) = call(&app, Method::GET, &search, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "hľadanie: {body}");
    let items = body["items"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    // najnovšie použitie prvé; nepoužitý príjemca ('') je na konci
    assert_eq!(items[0]["payee_id"].as_str().unwrap(), p1);
    assert_eq!(items[0]["last_usage"].as_str().unwrap(), "2026-03-01");
    assert_eq!(items[0]["uses"].as_i64().unwrap(), 2);
    assert_eq!(items[1]["payee_id"].as_str().unwrap(), p2);
    assert_eq!(items[2]["payee_id"].as_str().unwrap(), p3);
    assert_eq!(items[2]["last_usage"].as_str().unwrap(), "");
    assert_eq!(items[2]["uses"].as_i64().unwrap(), 0);

    // **Hranica keysetu:** dve strany (limit 2) — bez duplikátu a straty.
    let (status, pg1) = call(&app, Method::GET, &format!("{search}?limit=2"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "strana 1: {pg1}");
    assert_eq!(pg1["items"].as_array().unwrap().len(), 2);
    let last = &pg1["items"].as_array().unwrap()[1];
    let cur = format!(
        "{}?limit=2&after_usage={}&after_payee_id={}",
        search,
        last["last_usage"].as_str().unwrap(),
        last["payee_id"].as_str().unwrap()
    );
    let (status, pg2) = call(&app, Method::GET, &cur, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "strana 2: {pg2}");
    let second: Vec<&str> = pg2["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["payee_id"].as_str().unwrap())
        .collect();
    assert_eq!(second, vec![p3.as_str()], "strana 2 musí dostať zvyšok bez P1/P2");

    // **Hranica `('', id)`:** nepoužitý príjemca má `last_usage = ''` —
    // cursor s prázdny Usage je platná hranica, NIE sentinel „bez cursoru“.
    // Bez vlajky by SQL vrátil celú množinu odznova (duplikát medzi
    // stranami). Prechod celým výsledkom po jednej položke musí skončiť
    // prázdnu stranu.
    let mut cursor: Option<(String, String)> = None;
    let mut seen: Vec<String> = Vec::new();
    for page in 0..4 {
        let url = match &cursor {
            None => format!("{search}?limit=1"),
            Some((u, i)) => format!("{search}?limit=1&after_usage={u}&after_payee_id={i}"),
        };
        let (status, body) = call(&app, Method::GET, &url, Some(&token), None).await;
        assert_eq!(status, StatusCode::OK, "strana {page}: {body}");
        let items = body["items"].as_array().unwrap();
        if page == 3 {
            assert!(items.is_empty(), "za posledným riadkom musí byt prázdna strana: {body}");
            break;
        }
        assert_eq!(items.len(), 1, "strana {page} musí mať práve jeden riadok: {body}");
        seen.push(items[0]["payee_id"].as_str().unwrap().to_string());
        cursor = Some((
            items[0]["last_usage"].as_str().unwrap().to_string(),
            items[0]["payee_id"].as_str().unwrap().to_string(),
        ));
    }
    assert_eq!(
        seen,
        vec![p1.as_str(), p2.as_str(), p3.as_str()],
        "prechod po stranách nesmie stratiť ani zduplikovať príjemcu"
    );

    // filter `q` bez ohľadu na veľkosť písmen
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("{search}?q=coff"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["items"].as_array().unwrap().len(), 1);
    assert_eq!(body["items"].as_array().unwrap()[0]["payee_id"].as_str().unwrap(), p1);

    // **D-69:** zmluva kľúčov
    assert_eq!(
        sorted_keys(&body),
        fixture_keys("../../contracts/finance/payee_search.json", "klice")
    );
    assert_eq!(
        sorted_keys(&items[0]),
        fixture_keys("../../contracts/finance/payee_search.json", "klice_položky")
    );
}

/// **Vzory nie sú entita** (karta): žiadna tabuľka vzorov, žiadna operácia
/// vzoru. Bez tohto stráženia by niekto mohol doplniť `fin_payee_template`
/// a všetky funkčné testy vyšli — ponuka by síce fungovala, ale karta by
/// porušená bola (dva zdroje pravdy, rebuild by vzory stratil).
#[tokio::test]
async fn vzory_nie_su_entita_ziadna_tabulka_vzorov() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_b, token, acc, txns, payees, _cats) =
        book_with_account(&app, &shared, "wi56-entita").await;

    let tables = q_all_text(
        &shared,
        "SELECT name FROM sqlite_master WHERE type='table' AND name LIKE '%template%'",
        &[],
    );
    assert!(tables.is_empty(), "tabuľka vzorov nesmie existovať: {tables:?}");

    // žiadny op typ vzoru v OP_TYPES (zdrojová stráž)
    let src = include_str!("../src/modules/finance.rs");
    let op_block = src
        .split("const OP_TYPES")
        .nth(1)
        .and_then(|s| s.split(']').next())
        .expect("OP_TYPES blok");
    assert!(
        !op_block.contains("template"),
        "operácia vzoru nesmie existovať — vzor je hľadaná operácia, nie entita"
    );

    // odvodenie: vzor vznikne **okamžite** zapisom transakcie (žiadny zápis
    // do tabuľky vzorov predtým)
    let p = make_payee(&app, &token, &payees, "Nová používane").await;
    let (status, body) = call(&app, Method::GET, &format!("{payees}/search"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["items"].as_array().unwrap()[0]["last_usage"].as_str().unwrap(), "");
    make_txn(&app, &token, &txns, &acc, "2026-04-04", "2.00", None, Some(&p), None).await;
    let (status, body) = call(&app, Method::GET, &format!("{payees}/search"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["items"].as_array().unwrap()[0]["payee_id"].as_str().unwrap(),
        p,
        "po zapisu transakcie musi byt vzor hned prvy (odvodene z ledgera)"
    );
    assert_eq!(
        body["items"].as_array().unwrap()[0]["last_usage"].as_str().unwrap(),
        "2026-04-04"
    );
}

// --- agregácia bez rekurzie ------------------------------------------------

#[tokio::test]
async fn agregacia_podstromu_plati_v_hlbke_a_rovna_sa_rekurzii() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_b, token, acc, txns, _payees, cats) =
        book_with_account(&app, &shared, "wi56-agreg").await;

    // hlboký strom R → c1 → c2 → c3 → c4 → c5 (6 úrovní) + súbežný koreň D
    let r = make_category(&app, &token, &cats, "R", "expense", None).await;
    let c1 = make_category(&app, &token, &cats, "c1", "expense", Some(&r)).await;
    let c2 = make_category(&app, &token, &cats, "c2", "expense", Some(&c1)).await;
    let c3 = make_category(&app, &token, &cats, "c3", "expense", Some(&c2)).await;
    let c4 = make_category(&app, &token, &cats, "c4", "expense", Some(&c3)).await;
    let c5 = make_category(&app, &token, &cats, "c5", "expense", Some(&c4)).await;
    let d = make_category(&app, &token, &cats, "D", "expense", None).await;

    // peniaze na každej úrovni: priame transakcie
    make_txn(&app, &token, &txns, &acc, "2026-05-01", "10.00", Some(&r), None, None).await;
    make_txn(&app, &token, &txns, &acc, "2026-05-02", "20.00", Some(&c2), None, None).await;
    make_txn(&app, &token, &txns, &acc, "2026-05-03", "30.00", Some(&c5), None, None).await;
    make_txn(&app, &token, &txns, &acc, "2026-05-04", "99.00", Some(&d), None, None).await;
    // split: 50.00 → 25.00 do c3 (vnútri podstromu) + 25.00 bez kategórie
    make_txn(
        &app,
        &token,
        &txns,
        &acc,
        "2026-05-05",
        "50.00",
        None,
        None,
        Some(json!([
            {"split_id": "a1000000-0000-4000-8000-000000000001", "amount": "25.00", "category_id": c3},
            {"split_id": "a1000000-0000-4000-8000-000000000002", "amount": "25.00"},
        ])),
    )
    .await;
    // **WI 469 — noha prevodu v podstrome:** fixtúra MUSÍ obsahovať
    // kategorizovanú nohu s živou väzbou, inak porovnanie s orákulom
    // dokazuje zhodnú semantiku len na údajoch bez prevodov. Kategória
    // stojí na zápornej zdrojovej nohe (stav produkčného `.mmb` importu),
    // c1 ∈ podstrom R. Obe strany (produkcia aj orákulum) ju vylúčia —
    // očakávané čísla nižšie platia ďalej; ak jedna strana predikát
    // stratí, porovnanie alebo čísla zčerveniejú.
    let (_s, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{_b}/accounts"),
        Some(&token),
        Some(json!({"name": "Termínovaný", "type": "checking", "currency": "EUR"})),
    )
    .await;
    assert_eq!(_s, StatusCode::CREATED, "účet Termínovaný: {body}");
    let pair = qif_transfer_pair(&app, &token, &_b, &acc, "-70.00").await;
    assert_eq!(pair["per_table"]["fin_transfer_link"], json!(2), "väzba oboch nôh: {pair}");
    let neg = q_txid(&shared, &_b, -7000);
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("{txns}/{neg}"),
        Some(&token),
        Some(json!({"category_id": c1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "kategória na nohe {neg}: {body}");
    assert_live_link(&shared, &_b, &neg);

    // očakávania (minor units, EUR scale 2):
    //   R:  priame 10+20+30 = 6000, split 2500 (c3 ∈ podstrom) → 8500
    //   c2: 20+30 = 5000, split 2500 (c3 ∈ podstrom) → 7500
    //   c4: 30 = 3000, split 0 — split je na c3, čo je PREDOK c4,
    //       nie v jej podstrome (presne tá hranica, ktorú prefix cesty
    //       rozhoduje; falošná očakávania by maskovala zlý prefix)
    //   c5: 30 = 3000, split 0     → 3000
    for (root, tx_total, split_total, total) in [
        (&r, 6000i64, 2500i64, 8500i64),
        (&c2, 5000, 2500, 7500),
        (&c4, 3000, 0, 3000),
        (&c5, 3000, 0, 3000),
    ] {
        let (status, body) = aggregate(&app, &token, &cats, root, "").await;
        assert_eq!(status, StatusCode::OK, "agregácia {root}: {body}");
        assert_eq!(body["tx_total"].as_i64().unwrap(), tx_total, "tx_total pre {root}: {body}");
        assert_eq!(body["split_total"].as_i64().unwrap(), split_total, "split_total pre {root}: {body}");
        assert_eq!(body["total"].as_i64().unwrap(), total, "total pre {root}: {body}");
        // **Orákulum:** rekurzívny CTE (len v teste) musí dať to isté —
        // dôkaz, že materializovaná cesta neznamená inú SEMANTIKU, len inú
        // cenu dotazu. Bez tohto porovnania by zlý prefix (napr. presun
        // bez podstromu) agregoval falošne správne číslo na plytkom strome.
        let (o_tx, o_sp) = oracle_subtree_sum(&shared, &_b, root);
        assert_eq!((o_tx, o_sp), (tx_total, split_total), "orákulum sa nezhoduje pre {root}");
    }

    // okno od/do: máj len do 03. → R: 10+20+30 = 6000, split 5.5. mimo → 0
    let (status, body) = aggregate(&app, &token, &cats, &r, "?from=2026-05-01&to=2026-05-03").await;
    assert_eq!(status, StatusCode::OK, "okno: {body}");
    assert_eq!(body["total"].as_i64().unwrap(), 6000, "okno do 03.: {body}");

    // zlý formát dátumu hlasne (tichá polovičná porovnávacia hra by vrátila inú množinu)
    let (status, body) = aggregate(&app, &token, &cats, &r, "?from=2026-1").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "zlý dátum: {body}");
    assert_eq!(body["code"].as_str(), Some("date_format"));

    // D-69: kľúče agregácie
    let (status, body) = aggregate(&app, &token, &cats, &r, "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        sorted_keys(&body),
        fixture_keys("../../contracts/finance/category_aggregate.json", "klice")
    );
}

/// **Stráž proti rekurzii** (karta: „aby agregácia nedala rekurzívny dotaz“):
/// (a) v produkčnom zdroji nie je `WITH RECURSIVE` ani `OFFSET` (komentáre
/// filtrované — inak by ich vlastné menovanie strážilo proti sebe);
/// (b) prefixový range po ceste ide v pláne po indexe ciest. Bez tejto stráže
/// by niekto prepísal agregáciu na rekurzívny CTE a všetky funkčné testy
/// vyšli — karta by bola porušená, výsledok rovnaký.
#[tokio::test]
async fn agregacia_nepouziva_rekurzivny_dotaz() {
    for file in [
        include_str!("../src/modules/finance/categories.rs"),
        include_str!("../src/modules/finance/rest_categories.rs"),
    ] {
        let code: String = file
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !code.contains("WITH RECURSIVE"),
            "produkčná agregácia nesmie obsahovať rekurzívny CTE"
        );
        assert!(!code.contains("OFFSET"), "stránkovanie/agregácia nesmie obsahovať OFFSET");
    }

    // plán: prefixový range po ceste = index ciest (nie scan, nie rekurzia)
    let shared = store();
    let _ = book(&router_with(shared.clone()), &shared, "wi56-plan").await;
    let plan = explain_plan(
        &shared,
        "EXPLAIN QUERY PLAN SELECT COUNT(*) FROM fin_category \
         WHERE book_id = ?1 AND path >= ?2 AND path < ?2 || char(127)",
        &[&"00000000-0000-4000-8000-000000000000", &"/abc/"],
    );
    assert!(
        plan.iter().any(|p| p.contains("fin_category_path")),
        "plán musí použiť index ciest: {plan:?}"
    );
    assert!(
        !plan.iter().any(|p| p.contains("SCAN fin_category")),
        "plán nesmie scannovať fin_category: {plan:?}"
    );
}

// --- presun podstromu -------------------------------------------------------

#[tokio::test]
async fn presun_podstromu_cyklus_a_strop_hlbky() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_b, token, acc, txns, _payees, cats) =
        book_with_account(&app, &shared, "wi56-presun").await;

    let r = make_category(&app, &token, &cats, "R", "expense", None).await;
    let c1 = make_category(&app, &token, &cats, "c1", "expense", Some(&r)).await;
    let c2 = make_category(&app, &token, &cats, "c2", "expense", Some(&c1)).await;
    let d = make_category(&app, &token, &cats, "D", "expense", None).await;
    make_txn(&app, &token, &txns, &acc, "2026-06-01", "12.00", Some(&c2), None, None).await;

    // presun c1 (s podstromom c2) pod D
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("{cats}/{c1}/move"),
        Some(&token),
        Some(json!({"parent_id": d})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "presun: {body}");

    // cesty celého podstromu sedią — jedna UPDATE, nie prechod stromu
    assert_eq!(
        q_text(&shared, "SELECT path FROM fin_category WHERE book_id=?1 AND category_id=?2", &[&_b, &c2]).unwrap(),
        format!("/{d}/{c1}/{c2}/"),
        "potomok musi putovat s podstromom"
    );
    assert_eq!(
        q_i64(&shared, "SELECT depth FROM fin_category WHERE book_id=?1 AND category_id=?2", &[&_b, &c2]),
        3
    );
    // agregácia D teraz drží peniaze presunuté pod c2
    let (status, body) = aggregate(&app, &token, &cats, &d, "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"].as_i64().unwrap(), 1200, "presun musi presunut aj peniaze: {body}");
    // a agregácia R ich už nevidí
    let (_s, body) = aggregate(&app, &token, &cats, &r, "").await;
    assert_eq!(body["total"].as_i64().unwrap(), 0, "povodny podstrom ich nesmie mat 2x: {body}");

    // **Cyklus:** D pod c2 (svojho potomka) — 409 `category_cycle`
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("{cats}/{d}/move"),
        Some(&token),
        Some(json!({"parent_id": c2})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "cyklus: {body}");
    assert_eq!(body["code"].as_str(), Some("category_cycle"));
    // presun pod seba samého
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("{cats}/{c1}/move"),
        Some(&token),
        Some(json!({"parent_id": c1})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "seba-rodic: {body}");
    assert_eq!(body["code"].as_str(), Some("category_cycle"));

    // **Strop hĺbky:** pod c2 (hĺbka 3) postavíme reťaz na úroveň 10 a
    // jedenásta úroveň musí hlasno zlynať.
    let mut cur = c2.clone();
    for lvl in 4..=10 {
        cur = make_category(&app, &token, &cats, &format!("h{lvl}"), "expense", Some(&cur)).await;
    }
    let (status, body) = call(
        &app,
        Method::POST,
        &cats,
        Some(&token),
        Some(json!({"name": "h11", "kind": "expense", "parent_id": cur})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "11. uroven: {body}");
    assert_eq!(body["code"].as_str(), Some("category_depth_exceeded"));
}

// --- matica rolí ------------------------------------------------------------

#[tokio::test]
async fn matica_rol_kategori() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, token, _acc, _txns, _payees, cats) =
        book_with_account(&app, &shared, "wi56-roles").await;

    for role in ["accountant", "member", "reader"] {
        let user = format!("wi56-{role}");
        let (_id, tok) = make_session(&shared, &user, &[]);
        let (status, body) = call(
            &app,
            Method::POST,
            &format!("/m/finance/books/{book_id}/members"),
            Some(&token),
            Some(json!({"account": user, "role": role})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{role}: {body}");

        let (status, body) = call(
            &app,
            Method::POST,
            &cats,
            Some(&tok),
            Some(json!({"name": format!("nova-{role}"), "kind": "expense"})),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{role} smie vytvorit kategoriu: {body}");
        assert_eq!(body["code"].as_str(), Some("not_manager"));

        // čítať smie
        let (status, body) = call(&app, Method::GET, &cats, Some(&tok), None).await;
        assert_eq!(status, StatusCode::OK, "{role} smie citat strom: {body}");
    }
}

// --- rebuild z logu (D-35) ---------------------------------------------------

#[tokio::test]
async fn rebuild_z_logu_zahrna_strom_kategori() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, token, acc, txns, _payees, cats) =
        book_with_account(&app, &shared, "wi56-rebuild").await;

    let r = make_category(&app, &token, &cats, "R", "expense", None).await;
    let c1 = make_category(&app, &token, &cats, "c1", "expense", Some(&r)).await;
    let c2 = make_category(&app, &token, &cats, "c2", "expense", Some(&c1)).await;
    // presun, aby rebuild musel opakovať aj move (nie len create)
    let d = make_category(&app, &token, &cats, "D", "expense", None).await;
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("{cats}/{c1}/move"),
        Some(&token),
        Some(json!({"parent_id": d})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "move: {body}");
    make_txn(&app, &token, &txns, &acc, "2026-07-01", "8.00", Some(&c2), None, None).await;

    let live = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &book_id).unwrap()
    };
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &book_id).unwrap();
    }
    let rebuilt = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &book_id).unwrap()
    };
    assert_eq!(rebuilt, live, "rebuild musi zopakovať strom aj presun (súčet)");
    assert_eq!(
        q_text(&shared, "SELECT path FROM fin_category WHERE book_id=?1 AND category_id=?2", &[&book_id, &c2]).unwrap(),
        format!("/{d}/{c1}/{c2}/"),
        "po rebuildu musi mat podstrom tie iste cesty"
    );
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_category WHERE book_id = ?1", &[&book_id]),
        4
    );

    // dôkaz, že feed nie je dekorácia: presun (operáciou) musí zmeniť súčet
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("{cats}/{c1}/move"),
        Some(&token),
        Some(json!({"parent_id": r})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "spätný presun: {body}");
    let po = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &book_id).unwrap()
    };
    assert_ne!(po, live, "súčet musí reagovať na zmenu cesty (feed stráža strom)");
}

// --- aditivita: priradenie kategórie transakcii sa nemení --------------------

#[tokio::test]
async fn kategoria_na_transakcii_zostava_aditivne() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_b, token, acc, txns, _payees, cats) =
        book_with_account(&app, &shared, "wi56-aditivita").await;

    let parent = make_category(&app, &token, &cats, "Rodic", "expense", None).await;
    let child = make_category(&app, &token, &cats, "Diet'a", "expense", Some(&parent)).await;

    // existujúca cesta: txn_create s category_id (žiadna nová semantika)
    let tx = make_txn(&app, &token, &txns, &acc, "2026-08-01", "4.00", Some(&child), None, None).await;
    assert_eq!(
        q_text(&shared, "SELECT category_id FROM fin_transaction WHERE book_id=?1 AND tx_id=?2", &[&_b, &tx]).unwrap(),
        child,
        "priradenie kategórie musí fungovať ako doteraz"
    );
    // agregácia vidí peniaze na rodici (cez diet'a) — strom je len projekcia
    let (status, body) = aggregate(&app, &token, &cats, &parent, "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"].as_i64().unwrap(), 400);

    // neznáma kategória pri zápise: existujúce správanie (opt_uuid tvar)
    // — kontrola, že sme nepridal tichú toleranciu
    let (status, _body) = call(
        &app,
        Method::POST,
        &txns,
        Some(&token),
        Some(json!({"account_id": acc, "date": "2026-08-02", "amount": "1.00",
                    "category_id": "nie-uuid"})),
    )
    .await;
    assert!(status.is_client_error(), "zlý UUID kategórie musí byt odmietnuty: {status}");
}

// --- WI 448 (#5237): agregácia podstromu vylúči nohu prevodu ------------------
//
// Rozhodnutie riaditeľa #5237: nohy so živou väzbou `fin_transfer_link`
// vylúčiť aj zo `subtree_aggregate`. Dôvod (#5097): prevod nekazí rozpočty,
// a súčet kategórie je práve rozpočet — kategorizovaná noha z importu alebo
// z WS by inak čerpala rozpočet. Predikát nie je prepísaný: agregácia
// dostáva `transfer_link::EXCLUDE_LIVE_TRANSFER_LEGS` (D-37) a alias
// transakcie je v oboch jej dopytoch už `t` (v dopyte splitov je `t`
// rodič riadka — noha odchádza naraz so svojimi riadkami).
//
// Mechanizmus fixtúry: pár z importu (`txn_create` + `transfer_link`,
// jedna kniha — QIF commit) a kategória na nohe cez `txn_update`. QIF aj
// OFX píšu na nohy prevodu `category_id: null`, `.mmb` import prináša
// kategóriu na zdrojovej nohe priamo (`cat_id` v `txn_create`) —
// projekcia je ten istý stav; `txn_update` je write-cesta WS klienta.

/// QIF commit s prevodom `L[Názov]` — dva legy + väzba (mechanizmus
/// `txn_create` + `transfer_link`). Vráti počet zapísaných väzieb.
async fn qif_transfer_pair(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    account_id: &str,
    amount: &str,
) -> Value {
    let qif = format!("!Type:Bank\nD02/02/2026\nT{amount}\nL[Termínovaný]\n^\n");
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(token),
        Some(json!({"file": to_hex(qif.as_bytes()), "account_id": account_id})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "QIF commit: {body}");
    body
}

/// `tx_id` nohy podľa sumy — import neodpovedá id, suma je vo fixtúre
/// unikátna. Jednoriadkový lookup: žiadne `Vec` proti `ORDER BY uuid`,
/// teda žiadna flaky pasca.
fn q_txid(shared: &SharedStore, book_id: &str, amount: i64) -> String {
    q_text(
        shared,
        "SELECT tx_id FROM fin_transaction WHERE book_id = ?1 AND amount = ?2",
        &[&book_id.to_string(), &amount],
    )
    .unwrap_or_else(|| panic!("noha {amount} v knihe {book_id} neexistuje"))
}

/// Stráž fixtúry: noha MUSÍ mať živú väzbu (inak test dokazuje len
/// absenciu údajov).
fn assert_live_link(shared: &SharedStore, book_id: &str, tx: &str) {
    assert_eq!(
        q_i64(
            shared,
            "SELECT COUNT(*) FROM fin_transfer_link WHERE book_id = ?1 AND tx_id = ?2 AND trashed_on IS NULL",
            &[&book_id.to_string(), &tx.to_string()],
        ),
        1,
        "noha {tx} MUSÍ mať živú väzbu"
    );
}

/// **Mechanizmus import (`txn_create` + `transfer_link`) s kategóriou na
/// nohe:** rebríček ani čerpanie rozpočtu sa nesmú zmeniť. Agregácia
/// kategórie (`subtree_aggregate`) je čerpanie rozpočtu — po importe páru,
/// ktorého **záporná zdrojová** noha nesie kategóriu, musí sedieť
/// `tx_count`, `tx_total` aj `total` na hodnoty pred importom.
///
/// **WI 469 (kousavosť):** fixtúra zrkadlí produkčný `.mmb` import, kde
/// kategória stojí len na **zápornej zdrojovej** nohe (`mmex_import.rs`:
/// `category_id` na zdrojovej, `Null` na cieľovej). Keby test kategorizoval
/// **obe** nohy, sumy páru (−500 +500) by sa vykrátili a aserty na
/// `tx_total`/`total` by prešli aj bez vylučovacieho predikátu — hryžal by
/// len `tx_count`. S kategóriou na jednej nohe bez predikátu klesne
/// `tx_total` aj `total` o −50000 (−500 €), takže peniaze hryžú tiež.
#[tokio::test]
async fn wi448_agregacia_vyluci_kategorizovanu_nohu_importneho_paru() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (b, token, acc, txns, _payees, cats) =
        book_with_account(&app, &shared, "wi448-agg-par").await;
    // druhý účet cieľovej nohy QIF prevodu
    let (_s, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{b}/accounts"),
        Some(&token),
        Some(json!({"name": "Termínovaný", "type": "checking", "currency": "EUR"})),
    )
    .await;
    assert_eq!(_s, StatusCode::CREATED, "účet Termínovaný: {body}");

    let dovoz = make_category(&app, &token, &cats, "Dovoz", "expense", None).await;
    // regresný základ: skutočný výdavok s kategóriou
    make_txn(&app, &token, &txns, &acc, "2026-03-01", "-300.00", Some(&dovoz), None, None).await;
    let (status, base) = aggregate(&app, &token, &cats, &dovoz, "").await;
    assert_eq!(status, StatusCode::OK, "{base}");
    assert_eq!(base["tx_count"].as_i64(), Some(1), "základ: jeden výdavok: {base}");
    assert_eq!(base["tx_total"].as_i64(), Some(-30000), "{base}");
    assert_eq!(base["total"].as_i64(), Some(-30000), "{base}");

    // pár z importu + kategória len na **zápornej zdrojovej** nohe (−500);
    // cieľová noha (+500) ostáva bez kategórie — presne stav produkčného
    // `.mmb` importu (mmex_import.rs: `category_id` na zdrojovej, `Null`
    // na cieľovej). Obe nohy majú živú väzbu.
    let pair = qif_transfer_pair(&app, &token, &b, &acc, "-500.00").await;
    assert_eq!(pair["per_table"]["fin_transfer_link"], json!(2), "väzba oboch nôh: {pair}");
    let neg = q_txid(&shared, &b, -50000);
    let pos = q_txid(&shared, &b, 50000);
    // stráž fixtúry: obe nohy MUSIA mať živú väzbu — inak test dokazuje
    // len absenciu údajov, nie účinok predikátu
    assert_live_link(&shared, &b, &neg);
    assert_live_link(&shared, &b, &pos);
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("{txns}/{neg}"),
        Some(&token),
        Some(json!({"category_id": dovoz})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "kategória na nohe {neg}: {body}");
    assert_eq!(
        q_text(
            &shared,
            "SELECT category_id FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
            &[&b, &neg],
        )
        .as_deref(),
        Some(dovoz.as_str()),
        "stráž: zdrojová noha {neg} MUSÍ mať kategóriu"
    );
    // stráž fixtúry: cieľová noha kategóriu NEMÁ — bez nej by sa sumy páru
    // vykrátili a aserty na peniaze by boli vakuentné (WI 469)
    assert_eq!(
        q_text(
            &shared,
            "SELECT category_id FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
            &[&b, &pos],
        )
        .as_deref(),
        None,
        "stráž: cieľová noha {pos} NESMIE mať kategóriu (zrkadlí .mmb import)"
    );

    // čerpanie rozpočtu sa **nezmenilo**: agregácia sedí na baseline.
    // Peniaze hryžú prvé: bez predikátu by `tx_total`/`total` klesli o
    // −50000 (noha −500 s kategóriou by vstúpila do súčtu).
    let (status, body) = aggregate(&app, &token, &cats, &dovoz, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["tx_total"], base["tx_total"], "kategorizovaná noha importného páru nesmie zmeniť súčet: {body}");
    assert_eq!(body["total"], base["total"], "čerpanie rozpočtu sa nezmenilo: {body}");
    assert_eq!(body["tx_count"], base["tx_count"], "pár s kategóriou na nohe nesmie zmeniť počet: {body}");
    assert_eq!(body["split_count"], base["split_count"], "{body}");
    assert_eq!(body["split_total"], base["split_total"], "{body}");
    // regresia: skutočný výdavok sa počíta rovnako ako predtým
    assert_eq!(body["tx_count"].as_i64(), Some(1), "{body}");
    assert_eq!(body["tx_total"].as_i64(), Some(-30000), "výdavok −300 počítaj rovnako: {body}");
}

/// **Split na nohe prevodu (dopyt splitov v `subtree_aggregate`):** WS
/// klient môže na nohu napísať riadky s kategóriou (import split na nohe
/// odmieta hlasne — `qif_split_on_transfer_unsupported` /
/// `import_split_on_transfer_unsupported`). Riadky patria nohe, preto
/// odchádzajú s ňou. Kontrolný split na bežnej transakcii sa počíta
/// rovnako ako predtým (regresia).
#[tokio::test]
async fn wi448_agregacia_vyluci_splity_na_nohy_importneho_paru() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (b, token, acc, txns, _payees, cats) =
        book_with_account(&app, &shared, "wi448-agg-split").await;
    let (_s, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{b}/accounts"),
        Some(&token),
        Some(json!({"name": "Termínovaný", "type": "checking", "currency": "EUR"})),
    )
    .await;
    assert_eq!(_s, StatusCode::CREATED, "účet Termínovaný: {body}");

    let dovoz = make_category(&app, &token, &cats, "Dovoz", "expense", None).await;
    // regresný základ: splitovaný výdavok na BEŽNEJ transakcii
    make_txn(
        &app,
        &token,
        &txns,
        &acc,
        "2026-03-01",
        "-400.00",
        None,
        None,
        Some(json!([
            {"split_id": "b1000000-0000-4000-8000-000000000001", "amount": "-250.00", "category_id": dovoz},
            {"split_id": "b1000000-0000-4000-8000-000000000002", "amount": "-150.00", "category_id": dovoz},
        ])),
    )
    .await;
    let (status, base) = aggregate(&app, &token, &cats, &dovoz, "").await;
    assert_eq!(status, StatusCode::OK, "{base}");
    assert_eq!(base["split_count"].as_i64(), Some(2), "základ: dva split riadky: {base}");
    assert_eq!(base["split_total"].as_i64(), Some(-40000), "{base}");
    assert_eq!(base["total"].as_i64(), Some(-40000), "{base}");

    // pár z importu; na zdrojovú nohu napíšeme splits s kategóriou
    let pair = qif_transfer_pair(&app, &token, &b, &acc, "-500.00").await;
    assert_eq!(pair["per_table"]["fin_transfer_link"], json!(2), "väzba oboch nôh: {pair}");
    let neg = q_txid(&shared, &b, -50000);
    assert_live_link(&shared, &b, &neg);
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("{txns}/{neg}"),
        Some(&token),
        Some(json!({"splits": [
            {"split_id": "b1000000-0000-4000-8000-000000000003", "amount": "-300.00", "category_id": dovoz},
            {"split_id": "b1000000-0000-4000-8000-000000000004", "amount": "-200.00", "category_id": dovoz},
        ]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "splits na nohe prevodu: {body}");
    // stráž fixtúry: riadky SKUTOČNE existujú pod kategorizovanou nohou
    // s živou väzbou — inak by agregácia dokazovala len absenciu údajov
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_tx_split WHERE book_id = ?1 AND tx_id = ?2 AND category_id = ?3",
            &[&b, &neg, &dovoz],
        ),
        2,
        "noha {neg} MUSÍ mať dva split riadky s kategóriou"
    );

    // čerpanie rozpočtu sa **nezmenilo**: riadky viazané na nohu prevodu
    // nesčítavať spolu s nohou
    let (status, body) = aggregate(&app, &token, &cats, &dovoz, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["split_count"], base["split_count"], "splits na nohe prevodu nesmú zmeniť čerpanie: {body}");
    assert_eq!(body["split_total"], base["split_total"], "{body}");
    assert_eq!(body["total"], base["total"], "čerpanie rozpočtu sa nezmenilo: {body}");
    // regresia: split na bežnej transakcii sa počíta rovnako ako predtým
    assert_eq!(body["split_count"].as_i64(), Some(2), "{body}");
    assert_eq!(body["split_total"].as_i64(), Some(-40000), "splits −250/−150 počítaj rovnako: {body}");
}

/// **Kôš nohy prevodu je kôš celého páru (WI 469 + WI 441):** predchádzajúca
/// verzia tohto testu pinovala **starú polovičnú semantiku** — kôš
/// partnerovej nohy sadol len na väzbové riadky, kategorizovaná noha zostala
/// živá a agregát ju započítal späť (fantóm −500 €). To bola **chyba**:
/// rozhodnutie riaditeľa **#5373** („Prevod je pre používateľa jedna vec“,
/// „taký fantóm je chyba a nesmie sa z neho stať pinované správanie“) a
/// karta **441** (MR 130!260) ju rušia — REST `delete_txn`/`restore_txn`
/// posiela partnerovej nohe tej istej knihy vlastný `txn_delete`/restore cez
/// `submit_pair_delete` (`rest_accounts.rs`), kôš aj obnova páru sú **jedna
/// transakcia**. Tento test pínuje nové tvrdenie: kôš jednej nohy zmazne
/// **obe** nohy aj **obe** väzbové riadky a agregát podstromu
/// (`subtree_aggregate`) drží baseline (−200 €) v každom kroku — **nikdy**
/// −50000 ani −70000. Kategorizovaná noha nie je v agregáte ani pred košom
/// (živá väzba → `EXCLUDE_LIVE_TRANSFER_LEGS`), ani po ňom (noha je v koši).
/// Cross-book vetva (partnerova noha žije v druhej knihe, WI 90) bola
/// otvorená na karte **470** — tá ju uzatvára rovnakým spôsobom (kôš aj
/// obnova páru sú jedna operácia cez dve knihy) a vetvu pre `totals`
/// prepisuje `wi470_dashboard_kos_prevodu_cross_book_zmaze_obe_nohy`.
#[tokio::test]
async fn wi469_kos_nohe_prevodu_zmaze_aj_partnera_a_agregat_drzi_baseline() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (b, token, acc, txns, _payees, cats) =
        book_with_account(&app, &shared, "wi469-agg-kos").await;
    let (_s, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{b}/accounts"),
        Some(&token),
        Some(json!({"name": "Termínovaný", "type": "checking", "currency": "EUR"})),
    )
    .await;
    assert_eq!(_s, StatusCode::CREATED, "účet Termínovaný: {body}");

    let dovoz = make_category(&app, &token, &cats, "Dovoz", "expense", None).await;
    // regresný základ: skutočný výdavok −200 s kategóriou — bez neho by
    // aserty na nulu dokazovali len absenciu údajov, nie stabilitu agregátu
    make_txn(&app, &token, &txns, &acc, "2026-02-01", "-200.00", Some(&dovoz), None, None).await;
    // pár z importu, kategória na zápornej zdrojovej nohe — stav produkčného
    // `.mmb` importu; s živou väzbou ju agregát nesmie vidieť
    let pair = qif_transfer_pair(&app, &token, &b, &acc, "-500.00").await;
    assert_eq!(pair["per_table"]["fin_transfer_link"], json!(2), "väzba oboch nôh: {pair}");
    let neg = q_txid(&shared, &b, -50000);
    let pos = q_txid(&shared, &b, 50000);
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("{txns}/{neg}"),
        Some(&token),
        Some(json!({"category_id": dovoz})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "kategória na nohe {neg}: {body}");
    assert_live_link(&shared, &b, &neg);
    assert_live_link(&shared, &b, &pos);

    // 1) živá väzba: kategorizovaná noha vylúčená, agregát = baseline −200
    let (status, body) = aggregate(&app, &token, &cats, &dovoz, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["tx_count"].as_i64(), Some(1), "baseline: len výdavok −200: {body}");
    assert_eq!(body["tx_total"].as_i64(), Some(-20000), "živá väzba vylučuje nohu: {body}");
    assert_eq!(body["total"].as_i64(), Some(-20000), "{body}");

    // 2) kôš PARTNEROVEJ nohy (+500) → WI 441: v koši sú OBE nohy aj OBE
    //    väzbové riadky (`submit_pair_delete` = dva `txn_delete`, jedna
    //    SQLite transakcia). Kategorizovaná noha sa nepočíta — je v koši.
    let (status, body) = call(
        &app,
        Method::DELETE,
        &format!("{txns}/{pos}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "kôš partnerovej nohy: {body}");
    for (tx, label) in [(&neg, "kategorizovaná"), (&pos, "partnerova")] {
        assert_eq!(
            q_i64(
                &shared,
                "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2 AND trashed_on IS NOT NULL",
                &[&b, tx],
            ),
            1,
            "WI 441: {label} noha {tx} MUSÍ byť v koši (kôš nohy = kôš páru)"
        );
        assert_eq!(
            q_i64(
                &shared,
                "SELECT COUNT(*) FROM fin_transfer_link WHERE book_id = ?1 AND tx_id = ?2 AND trashed_on IS NOT NULL",
                &[&b, tx],
            ),
            1,
            "väzbový riadok nohy {tx} MUSÍ byť v koši"
        );
    }

    // agregát drží baseline — žiadny fantóm −50000, ani −70000
    let (status, body) = aggregate(&app, &token, &cats, &dovoz, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["tx_count"].as_i64(), Some(1), "kôš páru nesmie pridať ani ubrať riadok: {body}");
    assert_eq!(body["tx_total"].as_i64(), Some(-20000), "žiadny fantóm −50000: {body}");
    assert_eq!(body["total"].as_i64(), Some(-20000), "čerpanie rozpočtu sedí k počtu: {body}");

    // 3) návrat partnera z koša → WI 441: vracia sa OBE nohy aj OBE väzby;
    //    noha je opäť živá s živou väzbou, čiže stále vylúčená
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("{txns}/{pos}/restore"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "návrat z koša: {body}");
    for tx in [&neg, &pos] {
        assert_eq!(
            q_i64(
                &shared,
                "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2 AND trashed_on IS NULL",
                &[&b, tx],
            ),
            1,
            "noha {tx} MUSÍ byť po obnove živá (obnova páru, nie nohy)"
        );
    }
    assert_live_link(&shared, &b, &neg);
    assert_live_link(&shared, &b, &pos);
    let (status, body) = aggregate(&app, &token, &cats, &dovoz, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["tx_count"].as_i64(), Some(1), "obnova páru vylúči nohu znova: {body}");
    assert_eq!(body["tx_total"].as_i64(), Some(-20000), "{body}");
    assert_eq!(body["total"].as_i64(), Some(-20000), "{body}");
}

// --- D-74: request fixtures proti handleru -----------------------------------

#[tokio::test]
async fn wi56_request_fixtures_držia_skutočný_handler() {
    let dir = std::path::Path::new("../../contracts/finance/requests/categories");
    let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("adresár fixtures {dir:?}: {e}"))
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().map(|x| x == "json").unwrap_or(false))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "musia existovať request fixtures kategórií");

    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_b, token, _acc, _txns, _payees, cats) =
        book_with_account(&app, &shared, "wi56-fixtures").await;

    for path in files {
        let raw = std::fs::read_to_string(&path).expect("čítanie fixture");
        let fx: Value = serde_json::from_str(&raw).expect("platný JSON fixture");
        assert!(
            fx["field"].is_null(),
            "{}: nepeňažná fixture nesmie mať kľúč `field`",
            path.display()
        );
        let pole = fx["pole"]
            .as_str()
            .unwrap_or_else(|| panic!("{}: chýba `pole`", path.display()));
        for (i, case) in fx["pripady"]
            .as_array()
            .unwrap_or_else(|| panic!("{}: `pripady` musí byť pole", path.display()))
            .iter()
            .enumerate()
        {
            for v in case["valid"]
                .as_array()
                .unwrap_or_else(|| panic!("{}[{i}]: `valid` musí byť pole", path.display()))
            {
                let (status, body) = call(
                    &app,
                    Method::POST,
                    &cats,
                    Some(&token),
                    Some(json!({pole: v})),
                )
                .await;
                assert_eq!(
                    status,
                    StatusCode::CREATED,
                    "{}[{i}]: platný príklad {v} musel prejsť: {body}",
                    path.display()
                );
            }
            for inv in case["invalid"]
                .as_array()
                .unwrap_or_else(|| panic!("{}[{i}]: `invalid` musí byť pole", path.display()))
            {
                let v = inv["value"].clone();
                let want_code = inv["kod"].as_str().unwrap_or("rejected");
                let want_status: u16 = inv["status"].as_u64().unwrap_or(422) as u16;
                let (status, body) = call(
                    &app,
                    Method::POST,
                    &cats,
                    Some(&token),
                    Some(json!({pole: v})),
                )
                .await;
                assert_eq!(
                    status.as_u16(),
                    want_status,
                    "{}[{i}]: neplatný príklad {v} musel byť odmietnutý inak: {body}",
                    path.display()
                );
                assert_eq!(
                    body["code"].as_str(),
                    Some(want_code),
                    "{}[{i}]: {v} — zlý kód: {body}",
                    path.display()
                );
            }
        }
    }
}

/// **Hranica namespace (D-74):** priamo v `requests/` smie ležať len peňažná
/// fixture s kľúčom `field`; adresárový namespace `requests/categories/` je
/// zámok (rovnaké ako `requests/payees/` z WI 124).
#[test]
fn wi56_namespace_adresar_request_fixtures() {
    let penazne = std::path::Path::new("../../contracts/finance/requests");
    for entry in std::fs::read_dir(penazne).expect("adresár peňažných request fixtures") {
        let path = entry.expect("položka").path();
        if path.is_dir() {
            continue;
        }
        if path.extension().map(|x| x != "json").unwrap_or(true) {
            continue;
        }
        let fx: Value = serde_json::from_str(&std::fs::read_to_string(&path).expect("čítanie"))
            .expect("platný JSON");
        assert!(
            fx["field"].is_string(),
            "{}: priamo v requests/ smie ležať len peňažná fixture s kľúčom `field`",
            path.display()
        );
    }
    let cats_dir = std::path::Path::new("../../contracts/finance/requests/categories");
    let n = std::fs::read_dir(cats_dir)
        .unwrap_or_else(|e| panic!("adresár {cats_dir:?}: {e}"))
        .filter(|e| {
            e.as_ref()
                .ok()
                .map(|e| e.path().extension().map(|x| x == "json").unwrap_or(false))
                .unwrap_or(false)
        })
        .count();
    assert!(n > 0, "request fixtures kategórií musia existovať v {cats_dir:?}");
}

// --- helpery pre príjemcov (zhodné s WI 124) --------------------------------

async fn make_payee(app: &axum::Router, token: &str, payees: &str, name: &str) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        payees,
        Some(token),
        Some(json!({"name": name})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prijemca {name}: {body}");
    body["payee_id"].as_str().unwrap().to_string()
}

async fn spawn_server() -> (std::net::SocketAddr, SharedStore) {
    let shared = store();
    let media_rt =
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi56-ws-media"));
    let app = node::build_router(shared.clone(), media_rt);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (addr, shared)
}
