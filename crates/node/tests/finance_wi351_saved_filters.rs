#![cfg(feature = "module-finance")]
//! **WI 351:** uložené filtre transakcií — `fin_saved_filter` (V25), tri
//! REST dvere (`GET|POST …/saved-filters`, `DELETE …/{filter_id}`).
//!
//! Karta (šesť podmienok) a čo meria tento súbor:
//! 1. **uloženie validuje tým istým parserom ako `transactions/report`**
//!    (D-37) — neplatné kritériá dostávajú **existujúce** kódy reportu,
//!    nie nový kód (`wi351_ulozenny_filter_prejde_rovnakou_validaciou_ako_report`);
//! 2. **stropy** 50 na `(kniha, používateľ)` a 4 KiB na `params_json` s
//!    **menovitými kódmi** + kontraktové fixtúry
//!    (`wi351_strop_padesiatich_filtrov_ma_menovity_kod`,
//!    `wi351_params_json_nad_strop_ma_menovity_kod`);
//! 3. filter s **mŕtvym/cudzím id sa pri použití neodmietne** — id sa
//!    vynechá a odpoveď to povie poľom `dropped_ids`
//!    (`wi351_filter_s_cudzym_id_sa_pouzije_a_vynecha_s_dropped_ids`);
//! 4. **odchod člena** zmaže jeho filtre v tej istej transakcii
//!    (`wi351_odchod_clena_zmaze_jeho_filtre`);
//! 5. **netýka sa rebuildu:** `FIN_PROJECTION_VERSION` ostáva 18, filter
//!    nie je operácia a rebuild ho nemaže
//!    (`wi351_filter_nieje_op_a_projekcia_nerastie`);
//! 6. **WI 295** (purge/count) + migrácia V25 sedí na slote 25
//!    (`wi351_purge_knihy_zmaze_filtre`,
//!    `wi351_migracia_v25_sedi_s_fin_schema_version`).
//!
//! **D-69:** fixtúry píše test z živých handlerov (`wi351_fixtury_d69`);
//! binárka je menovaná v `.gitlab-ci.yml` `contracts` (WI 488).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::modules::Module;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance;
use node::modules::finance::saved_filters;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi338_reminder_log.rs`) --------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi351-test-media")),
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
    s.put_session(&node::auth::hash_session_token(&token), &acc.id, now(), 3600)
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
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 22).await.unwrap();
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

/// Založ knihu a vráti `(book_id, token, owner_id)`.
async fn book(
    app: &axum::Router,
    shared: &SharedStore,
    name: &str,
) -> (String, String, [u8; 32]) {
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
        token,
        owner_id,
    )
}

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, p, |r| r.get(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
}

fn count_filters_of(shared: &SharedStore, book_id: &str, owner_hex: &str) -> i64 {
    q_i64(
        shared,
        "SELECT COUNT(*) FROM fin_saved_filter WHERE book_id = ?1 AND owner_hex = ?2",
        &[&book_id, &owner_hex],
    )
}

async fn checksum(app: &axum::Router, token: &str, book_id: &str) -> String {
    let (status, detail) = call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "detail knihy: {detail}");
    detail["checksum"].as_str().unwrap().to_string()
}

// --- pomôcky pre WI 351 ----------------------------------------------------

async fn save_filter(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    name: &str,
    params: Value,
) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/saved-filters"),
        Some(token),
        Some(json!({"name": name, "params": params})),
    )
    .await
}

async fn list_filters(app: &axum::Router, token: &str, book_id: &str) -> Value {
    let (s, b) = call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/saved-filters"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "list: {b}");
    b
}

async fn delete_filter(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    filter_id: &str,
) -> (StatusCode, Value) {
    call(
        app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/saved-filters/{filter_id}"),
        Some(token),
        None,
    )
    .await
}

async fn make_account(app: &axum::Router, token: &str, book_id: &str, name: &str) -> String {
    let (s, b) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(token),
        Some(json!({"name": name, "type": "checking", "currency": "EUR"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "ucet {name}: {b}");
    b["account_id"].as_str().unwrap().to_string()
}

async fn make_category(app: &axum::Router, token: &str, book_id: &str, name: &str) -> String {
    let (s, b) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/categories"),
        Some(token),
        Some(json!({"name": name, "kind": "expense"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "kategoria {name}: {b}");
    b["category_id"].as_str().unwrap().to_string()
}

async fn trash_category(app: &axum::Router, token: &str, book_id: &str, cat: &str) {
    let (s, b) = call(
        app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/categories/{cat}"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "trash kategorie: {b}");
}

async fn add_member(app: &axum::Router, token: &str, book_id: &str, username: &str, role: &str) {
    let (s, b) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(token),
        Some(json!({"account": username, "role": role})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "add_member {username}: {b}");
}

async fn remove_member(app: &axum::Router, token: &str, book_id: &str, acct: &str) {
    let (s, b) = call(
        app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/members/{acct}"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "remove_member {acct}: {b}");
}

// ===========================================================================
// 1) podmienka 1 (D-37): uložením prejde TEN ISTÝ parser ako report
// ===========================================================================

/// Neplatné kritériá musia pri uložení dostať **rovnaký kód** ako pri
/// `transactions/report` — nie nový kód. Meria to na troch triedach
/// chyby, ktoré parser pozná: zlý dátum, prehodený rozsah, neznáma
/// kategória.
#[tokio::test]
async fn wi351_ulozenny_filter_prejde_rovnakou_validaciou_ako_report() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _owner) = book(&app, &shared, "wi351-valid").await;
    let report = format!("/m/finance/books/{book_id}/transactions/report");

    // (a) zlý dátum
    let (rs, rb) = call(
        &app,
        Method::GET,
        &format!("{report}?group_by=month&from=2026-13-99"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(rs, StatusCode::BAD_REQUEST, "report zlý dátum: {rb}");
    let (ss, sb) = save_filter(&app, &token, &book_id, "zly datum", json!({"from": "2026-13-99"})).await;
    assert_eq!(ss, StatusCode::BAD_REQUEST, "save zlý dátum: {sb}");
    assert_eq!(rb["code"], sb["code"], "rovnaký kód: report={rb} save={sb}");
    assert_eq!(sb["code"], json!("bad_date_filter"), "{sb}");

    // (b) prehodený rozsah
    let (rs, rb) = call(
        &app,
        Method::GET,
        &format!("{report}?group_by=month&from=2026-02-01&to=2026-01-01"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(rs, StatusCode::BAD_REQUEST, "report prehodený: {rb}");
    let (ss, sb) = save_filter(
        &app,
        &token,
        &book_id,
        "prehodeny",
        json!({"from": "2026-02-01", "to": "2026-01-01"}),
    )
    .await;
    assert_eq!(ss, StatusCode::BAD_REQUEST, "save prehodený: {sb}");
    assert_eq!(rb["code"], sb["code"], "rovnaký kód: report={rb} save={sb}");
    assert_eq!(sb["code"], json!("inverted_date_range"), "{sb}");

    // (c) neznáma kategória
    let ghost = "00000000-0000-4000-8000-000000000000";
    let (rs, rb) = call(
        &app,
        Method::GET,
        &format!("{report}?group_by=month&category_id={ghost}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(rs, StatusCode::BAD_REQUEST, "report neznáma kategória: {rb}");
    let (ss, sb) = save_filter(&app, &token, &book_id, "neznama kat", json!({"category_id": ghost})).await;
    assert_eq!(ss, StatusCode::BAD_REQUEST, "save neznáma kat: {sb}");
    assert_eq!(rb["code"], sb["code"], "rovnaký kód: report={rb} save={sb}");
    assert_eq!(sb["code"], json!("category_not_found"), "{sb}");

    // (d) platné kritériá prejdú uložením
    let (ss, sb) = save_filter(
        &app,
        &token,
        &book_id,
        "platny",
        json!({"from": "2026-01-01", "to": "2026-01-31"}),
    )
    .await;
    assert_eq!(ss, StatusCode::CREATED, "platný filter: {sb}");
}

// ===========================================================================
// 2) podmienka 2 (D-127): stropy s menovitými kódmi
// ===========================================================================

#[tokio::test]
async fn wi351_strop_padesiatich_filtrov_ma_menovity_kod() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _owner) = book(&app, &shared, "wi351-limit").await;

    for i in 0..saved_filters::MAX_FILTERS_PER_OWNER {
        let (s, b) = save_filter(
            &app,
            &token,
            &book_id,
            &format!("f{i:02}"),
            json!({"from": "2026-01-01"}),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "filter {i}: {b}");
    }
    let (s, b) = save_filter(&app, &token, &book_id, "f50", json!({"from": "2026-01-01"})).await;
    assert_eq!(s, StatusCode::CONFLICT, "51. filter musí having 409: {b}");
    assert_eq!(b["code"], json!("saved_filter_limit"), "menovitý kód: {b}");

    // strop je per (kniha, používateľ): člen má vlastných 50 slotov,
    // obsadenie ownera ho nesmie blokovať
    let (_member_id, member_token) =
        make_session(&shared, "member-wi351-limit", &[&seed_for("m-limit")]);
    add_member(&app, &token, &book_id, "member-wi351-limit", "member").await;
    let (s2, b2) = save_filter(&app, &member_token, &book_id, "clen1", json!({})).await;
    assert_eq!(s2, StatusCode::CREATED, "filter člena nad stropom ownera: {b2}");
}

#[tokio::test]
async fn wi351_params_json_nad_strop_ma_menovity_kod() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _owner) = book(&app, &shared, "wi351-big").await;

    let big = "x".repeat(5000);
    let (s, b) = save_filter(&app, &token, &book_id, "velky", json!({"tags": big})).await;
    assert_eq!(s, StatusCode::PAYLOAD_TOO_LARGE, "veľký params musí having 413: {b}");
    assert_eq!(
        b["code"],
        json!("saved_filter_params_too_large"),
        "menovitý kód: {b}"
    );
    assert_eq!(
        b["limit_bytes"],
        json!(saved_filters::MAX_PARAMS_JSON_BYTES),
        "413 povie platný strop (WI 95/WI 251): {b}"
    );

    // tesne pod stropom prejde — strop je 4 KiB, nie náhodne menšie číslo
    let ok = "y".repeat(3000);
    let (s2, b2) = save_filter(&app, &token, &book_id, "mensi", json!({"tags": ok})).await;
    assert_eq!(s2, StatusCode::CREATED, "pod stropom musí having 201: {b2}");
}

// ===========================================================================
// 3) podmienka 3: mŕtve/cudzie id sa pri použití vynechá a povie dropped_ids
// ===========================================================================

#[tokio::test]
async fn wi351_filter_s_cudzym_id_sa_pouzije_a_vynecha_s_dropped_ids() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _owner) = book(&app, &shared, "wi351-drop").await;
    let acc = make_account(&app, &token, &book_id, "Účet drop").await;
    let cat = make_category(&app, &token, &book_id, "Kategória drop").await;

    // (a) živý účet + živá kategória
    let (s, a) = save_filter(
        &app,
        &token,
        &book_id,
        "zivy",
        json!({"account_id": acc, "category_id": cat}),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "zivy: {a}");

    // (b) cudzí (nikdy neexistujúci) account_id — parser účet nekontroluje,
    //     preto uloženie prejde; podmienka 3 rozhoduje až pri použití
    let foreign = "11111111-1111-4111-8111-111111111111";
    let (s, b) = save_filter(&app, &token, &book_id, "cudzi", json!({"account_id": foreign})).await;
    assert_eq!(s, StatusCode::CREATED, "cudzí účet sa uloží (parser ho nekontroluje): {b}");

    // zmaž kategóriu (kôš, D-36) — filter (a) ju má, pri použití sa vynechá
    trash_category(&app, &token, &book_id, &cat).await;

    let list = list_filters(&app, &token, &book_id).await;
    let items = list["filters"].as_array().expect("filters");
    assert_eq!(items.len(), 2, "ani jeden filter sa nesmie odmietnuť: {list}");
    let zivy = items.iter().find(|x| x["name"] == json!("zivy")).expect("zivy");
    let cudzi = items.iter().find(|x| x["name"] == json!("cudzi")).expect("cudzi");

    // (a) účet živý → zostal; kategória v koši → vynechaná a pomenovaná
    assert_eq!(zivy["params"]["account_id"], json!(acc), "{zivy}");
    assert!(
        zivy["params"].get("category_id").is_none(),
        "trashed kategória sa musí vynechať: {zivy}"
    );
    assert_eq!(zivy["dropped_ids"], json!([cat]), "{zivy}");

    // (b) cudzí účet → vynechaný a pomenovaný
    assert!(
        cudzi["params"].get("account_id").is_none(),
        "cudzí účet sa musí vynechať: {cudzi}"
    );
    assert_eq!(cudzi["dropped_ids"], json!([foreign]), "{cudzi}");
}

// ===========================================================================
// 3b) podmienka #5690/5: **história = `last_used_at`** — routa `use` ju píše
// ===========================================================================

/// Bez `POST …/saved-filters/{id}/use` by stĺpec `last_used_at` existoval v
/// DDL a **nikdy** v ňom nebola hodnota — riaditeľova podmienka
/// „história = `last_used_at`" by bola dekorácia. Test pinuje, že (a) pred
/// použitím je `null`, (b) použitie zapíše čas a odpoveď ho vráti,
/// (c) použitie **nie je operácia** (podmienka 5: `fin_applied_op`
/// neprirastie, tabuľa je mimo logu), (d) cudzí id je 404
/// `saved_filter_not_found` — rovnaká odpoveď ako zlý tvar, žiadny oracle.
#[tokio::test]
async fn wi351_pouzitie_filtra_zapise_last_used_at() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _owner) = book(&app, &shared, "wi351-use").await;
    let (s, a) = save_filter(&app, &token, &book_id, "pouziti", json!({"from": "2026-01-01"})).await;
    assert_eq!(s, StatusCode::CREATED, "ulož: {a}");
    let fid = a["filter_id"].as_str().expect("filter_id").to_string();
    let use_path = format!("/m/finance/books/{book_id}/saved-filters/{fid}/use");

    let pred = list_filters(&app, &token, &book_id).await;
    let pred_item = pred["filters"]
        .as_array()
        .expect("filters")
        .iter()
        .find(|x| x["filter_id"] == json!(fid))
        .cloned()
        .unwrap_or(Value::Null);
    assert!(
        pred_item["last_used_at"].is_null(),
        "pred použitím musí byť `last_used_at` null: {pred_item}"
    );

    let (s, u) = call(&app, Method::POST, &use_path, Some(&token), None).await;
    assert_eq!(s, StatusCode::OK, "use: {u}");
    assert!(
        u["last_used_at"].is_i64(),
        "use musí vrátiť čas, nie null: {u}"
    );

    let po = list_filters(&app, &token, &book_id).await;
    let po_item = po["filters"]
        .as_array()
        .expect("filters")
        .iter()
        .find(|x| x["filter_id"] == json!(fid))
        .cloned()
        .unwrap_or(Value::Null);
    assert!(
        po_item["last_used_at"].is_i64(),
        "po použití musí byť čas zapísaný v výpise: {po_item}"
    );

    // (c) použitie nie je `fin.op` — podmienka 5 (#5690): tabuľa je mimo
    // logu operácií, rebuild ju nevidí a `FIN_PROJECTION_VERSION` nerastie
    let ops_pred = q_i64(&shared, "SELECT COUNT(*) FROM fin_applied_op", &[]);
    let (s, _) = call(&app, Method::POST, &use_path, Some(&token), None).await;
    assert_eq!(s, StatusCode::OK, "druhé použitie: {s}");
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_applied_op", &[]),
        ops_pred,
        "`use` nesmie napísať operáciu (mimo logu, D-35)"
    );

    // (d) cudzí id → 404 menovitý kód, nie 500 a nie 200
    let foreign = "11111111-1111-4111-8111-111111111111";
    let (s, e) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/saved-filters/{foreign}/use"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND, "cudzí use: {e}");
    assert_eq!(e["code"], json!("saved_filter_not_found"), "{e}");
}
// ===========================================================================
// 4) podmienka 4: odchod člena zmaže jeho filtre v tej istej transakcii
// ===========================================================================

#[tokio::test]
async fn wi351_odchod_clena_zmaze_jeho_filtre() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, owner_id) = book(&app, &shared, "wi351-leave").await;
    let (member_id, member_token) =
        make_session(&shared, "member-wi351-leave", &[&seed_for("m-leave")]);
    add_member(&app, &token, &book_id, "member-wi351-leave", "member").await;

    for n in ["c1", "c2"] {
        let (s, b) = save_filter(
            &app,
            &member_token,
            &book_id,
            n,
            json!({"from": "2026-01-01"}),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "filter člena {n}: {b}");
    }
    let (s, b) = save_filter(&app, &token, &book_id, "owner1", json!({})).await;
    assert_eq!(s, StatusCode::CREATED, "filter ownera: {b}");

    let member_hex = to_hex(&member_id);
    let owner_hex = to_hex(&owner_id);
    assert_eq!(count_filters_of(&shared, &book_id, &member_hex), 2, "seeding člena");
    assert_eq!(count_filters_of(&shared, &book_id, &owner_hex), 1, "seeding ownera");

    remove_member(&app, &token, &book_id, "member-wi351-leave").await;

    assert_eq!(
        count_filters_of(&shared, &book_id, &member_hex),
        0,
        "odchod člena musí zmazať JEGO filtre (podmienka 4, tá istá transakcia)"
    );
    assert_eq!(
        count_filters_of(&shared, &book_id, &owner_hex),
        1,
        "filtre ownera nesmú byť odchodom člena dotknuté"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_member WHERE book_id = ?1 AND public_key_hex = ?2",
            &[&book_id, &member_hex]
        ),
        0,
        "členstvo odíde spolu s filtrami"
    );
}

// ===========================================================================
// 5) podmienka 6 (WI 295): purge + count
// ===========================================================================

#[tokio::test]
async fn wi351_purge_knihy_zmaze_filtre() {
    assert!(
        finance::PURGE_SQL.contains("DELETE FROM fin_saved_filter"),
        "fin_saved_filter musí byť v PURGE_SQL (WI 295), nie v EXEMPT"
    );
    assert!(
        finance::COUNT_SQL.contains("FROM fin_saved_filter"),
        "fin_saved_filter musí byť v COUNT_SQL — admin_module_purge počíta \
         purged = before - after z COUNT_SQL a bez nej hlási zlý počet (WI 295)"
    );

    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _owner) = book(&app, &shared, "wi351-purge").await;
    let (s, b) = save_filter(&app, &token, &book_id, "p1", json!({"from": "2026-01-01"})).await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_saved_filter", &[]),
        1,
        "seeding nesmie byť vacuálny — purge bez riadku v tabuli nič nedokazuje"
    );

    let before = q_i64(&shared, finance::COUNT_SQL, &[]);
    {
        let mut s = shared.lock().unwrap();
        s.module_conn()
            .execute_batch(finance::PURGE_SQL)
            .expect("purge modulu");
    }
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_saved_filter", &[]),
        0,
        "PURGE_SQL musí zmazať aj fin_saved_filter — inak ostávajú osirotené \
         riadky s book_id, ktorý už neexistuje (WI 295)"
    );
    let after = q_i64(&shared, finance::COUNT_SQL, &[]);
    assert_eq!(after, 0, "po purgu musí byť COUNT_SQL 0 vrátane filtrov");
    assert!(
        before >= 2,
        "COUNT_SQL musí počítať aj filter; namerané pred purgom: {before}"
    );
}

// ===========================================================================
// 6) podmienka 5 + D-62: migrácia V25 sedí na slote 25, DDL je schválený
// ===========================================================================

#[test]
fn wi351_migracia_v25_sedi_s_fin_schema_version() {
    const _: () = assert!(
        finance::FIN_SCHEMA_VERSION == 31,
        "WI 351 obsadzuje slot 25 (V25 fin_saved_filter, písomné OK riaditeľa) \
         — slot 26 patrí WI 372 (V26 daňové údaje strán, písomné OK \
         riaditeľa #5772) a slot 27 patrí WI 532 (V27 fin_expense_attachment, \
         písomné OK riaditeľa #6414); slot 28 patrí WI 536 (V28 fin_expense_reminder_log, písomné OK riaditeľa #6507); slot 29 patrí WI 539 (V29 fin_member.valid_until, písomné OK riaditeľa #6508) — rebrík 1..=29 drží stráž d62"
    );

    let versions: Vec<i64> = finance::FINANCE.migrations().iter().map(|m| m.version).collect();
    let expected: Vec<i64> = (1..=finance::FIN_SCHEMA_VERSION).collect();
    assert_eq!(
        versions, expected,
        "ladder musí byť súvislý 1..={} (D-62)",
        finance::FIN_SCHEMA_VERSION
    );

    // DDL pin: schválené znenie (bez vlastných vylepšení — žiadny STRICT,
    // žiadne CHECK). Pinuje kľúčové kusy, nie celý reťazec, aby sa komentár
    // dal meniť bez porušenia kontraktu.
    let ddl = saved_filters::MIGRATION_V25;
    for kus in [
        "CREATE TABLE fin_saved_filter (",
        "filter_id    TEXT NOT NULL PRIMARY KEY,",
        "UNIQUE (book_id, owner_hex, name)",
        "CREATE INDEX fin_saved_filter_owner ON fin_saved_filter (book_id, owner_hex);",
    ] {
        assert!(ddl.contains(kus), "MIGRATION_V25 musí niesť schválený kus `{kus}`: {ddl}");
    }
    // podmienka 5: migrácia musí jednou vetou povedať, že filter sa
    // nesynchronizuje op logom (D-35)
    assert!(
        ddl.contains("op logom sa") && ddl.contains("D-35"),
        "migrácia musí obsahovať vetu o nesynchronizácii op logom (D-35): {ddl}"
    );
}

// ===========================================================================
// 7) podmienka 5: filter nie je operácia, projekcia nerastie, rebuild ho nemaže
// ===========================================================================

#[tokio::test]
async fn wi351_filter_nieje_op_a_projekcia_nerastie() {
    const _: () = assert!(
        finance::FIN_PROJECTION_VERSION == 21,
        "WI 351 sám nepridáva feed — filter je mimo logu operácií (D-35), \
         rovnaký argument ako WI 338 pre fin_reminder_log. Hodnota ale \
         **nerastie kvôli WI 351**: 18 bola nameraná hodnota po WI 443, \
         WI 372 ju dvíhol 18 -> 19 (nové stĺpce `fin_payee` a `fin_invoice` \
         idú do feedu oboch tabúľ, D-35/D-59) a WI 532 ju dvíha 19 -> 20 \
         (nový feed `fin_expense_attachment`, D-35). Pôvodné znenie \
         tvrdilo, že „ostáva 18“ — to je po WI 372 nepravda, preto je \
         prepísané."
    );

    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _owner) = book(&app, &shared, "wi351-op").await;

    let (s, b) = save_filter(&app, &token, &book_id, "nie-op", json!({"from": "2026-01-01"})).await;
    assert_eq!(s, StatusCode::CREATED, "{b}");

    // žiadna nová operácia: `fin_applied_op` (globálne, test má vlastnú DB)
    let ops = q_i64(&shared, "SELECT COUNT(*) FROM fin_applied_op", &[]);
    let cs = checksum(&app, &token, &book_id).await;

    let (s2, b2) = save_filter(&app, &token, &book_id, "nie-op2", json!({"to": "2026-12-31"})).await;
    assert_eq!(s2, StatusCode::CREATED, "{b2}");
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_applied_op", &[]),
        ops,
        "filter nepridáva operáciu — nie je op (podmienka 5)"
    );
    assert_eq!(
        checksum(&app, &token, &book_id).await,
        cs,
        "filter nemení kontrolný súčet knihy — nie je vo feede (D-35)"
    );

    // rebuild projekcie filter NEMAŽE: je to používateľské dáta mimo logu,
    // book_id rebuild prežíva, riadky nie sú osirotené
    let before = q_i64(&shared, "SELECT COUNT(*) FROM fin_saved_filter WHERE book_id = ?1", &[&book_id]);
    let rebuilt = {
        let mut s = shared.lock().unwrap();
        finance::rebuild_projection(&mut s, &book_id).expect("rebuild knihy")
    };
    assert_eq!(rebuilt, cs, "rebuild z logu = živá projekcia (D-35)");
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_saved_filter WHERE book_id = ?1", &[&book_id]),
        before,
        "rebuild nesmie zmazať filtre (mimo logu, book_id prežíva) — \
         na rozdiel od fin_reminder_log, ktorý log nevie obnoviť"
    );
}

// ===========================================================================
// 8) D-69: fixtúry píše test z živých handlerov
// ===========================================================================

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

/// Maskuje nestále `created_at` na sentinel a nahradí id zástupnými menami.
/// Nič iné nesiaha — typy a hodnoty zostávajú tak, ako ich uzol poslal.
fn mask_created(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut out = serde_json::Map::new();
            for (k, val) in m {
                if k == "created_at" {
                    out.insert(k.clone(), json!(1767225600));
                } else {
                    out.insert(k.clone(), mask_created(val));
                }
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(mask_created).collect()),
        other => other.clone(),
    }
}

fn alias(v: &Value, subs: &[(&str, &str)]) -> Value {
    let masked = mask_created(v);
    let mut s = serde_json::to_string_pretty(&masked).expect("serializacia");
    for (real, name) in subs {
        s = s.replace(real, name);
    }
    serde_json::from_str(&s).expect("alias json je platný")
}

fn write_or_compare(name: &str, got: &Value) {
    let path = contracts_dir().join(name);
    let want = serde_json::to_string_pretty(got).expect("pretty json") + "\n";
    if std::env::var("UPDATE_CONTRACTS").is_ok() {
        std::fs::write(&path, &want).expect("zapis fixture");
        return;
    }
    let old = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("chýba kontraktový fixture {} — spusti UPDATE_CONTRACTS=1", path.display()));
    assert_eq!(
        old,
        want,
        "kontrakt {} sa líši od fixtureu (ak je zmena zámer, prepíš fixtures a zosynchronizuj FE kópiu)",
        name
    );
}

#[tokio::test]
async fn wi351_fixtury_d69() {
    let shared = store();
    let app = router_with(shared.clone());

    // --- úspešné create / list / delete -----------------------------------
    let (book_id, token, _owner) = book(&app, &shared, "wi351-fx-crud").await;
    let cat = make_category(&app, &token, &book_id, "Stravovanie").await;
    let (s, create) = save_filter(
        &app,
        &token,
        &book_id,
        "Mesacne EUR",
        json!({"from": "2026-01-01", "to": "2026-01-31", "category_id": cat}),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "create: {create}");
    let filter_id = create["filter_id"].as_str().unwrap().to_string();
    write_or_compare(
        "saved_filter_create.json",
        &alias(&create, &[(&cat, "<category_id>"), (&filter_id, "<filter_id>")]),
    );

    let list = list_filters(&app, &token, &book_id).await;
    write_or_compare(
        "saved_filters_list.json",
        &alias(
            &list,
            &[
                (&cat, "<category_id>"),
                (&filter_id, "<filter_id>"),
            ],
        ),
    );

    let (s, del) = delete_filter(&app, &token, &book_id, &filter_id).await;
    assert_eq!(s, StatusCode::OK, "delete: {del}");
    write_or_compare("saved_filter_delete.json", &alias(&del, &[(&filter_id, "<filter_id>")]));

    // --- dropped_ids ------------------------------------------------------
    let (b2, t2, _o2) = book(&app, &shared, "wi351-fx-drop").await;
    let acc2 = make_account(&app, &t2, &b2, "Účet").await;
    let cat2 = make_category(&app, &t2, &b2, "Doprava").await;
    let foreign = "22222222-2222-4222-8222-222222222222";
    let (s, f_zivy) = save_filter(
        &app,
        &t2,
        &b2,
        "zivy",
        json!({"account_id": acc2, "category_id": cat2}),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    let fid_zivy = f_zivy["filter_id"].as_str().unwrap().to_string();
    let (s, f_cudzi) = save_filter(&app, &t2, &b2, "cudzi", json!({"account_id": foreign})).await;
    assert_eq!(s, StatusCode::CREATED);
    let fid_cudzi = f_cudzi["filter_id"].as_str().unwrap().to_string();
    trash_category(&app, &t2, &b2, &cat2).await;
    let list2 = list_filters(&app, &t2, &b2).await;
    write_or_compare(
        "saved_filters_list_dropped.json",
        &alias(
            &list2,
            &[
                (&acc2, "<account_id>"),
                (&cat2, "<category_id>"),
                (foreign, "<foreign_account_id>"),
                (&fid_zivy, "<filter_id_zivy>"),
                (&fid_cudzi, "<filter_id_cudzi>"),
            ],
        ),
    );

    // --- stropy (error obálky) --------------------------------------------
    let (b3, t3, _o3) = book(&app, &shared, "wi351-fx-limit").await;
    for i in 0..saved_filters::MAX_FILTERS_PER_OWNER {
        let (s, _) = save_filter(&app, &t3, &b3, &format!("f{i:02}"), json!({})).await;
        assert_eq!(s, StatusCode::CREATED);
    }
    let (s, lim) = save_filter(&app, &t3, &b3, "f50", json!({})).await;
    assert_eq!(s, StatusCode::CONFLICT, "limit: {lim}");
    write_or_compare("error_saved_filter_limit.json", &lim);

    let (b4, t4, _o4) = book(&app, &shared, "wi351-fx-big").await;
    let (s, big) = save_filter(&app, &t4, &b4, "velky", json!({"tags": "z".repeat(5000)})).await;
    assert_eq!(s, StatusCode::PAYLOAD_TOO_LARGE, "big: {big}");
    write_or_compare("error_saved_filter_params_too_large.json", &big);
}
