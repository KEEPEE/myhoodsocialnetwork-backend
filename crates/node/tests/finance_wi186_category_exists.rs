#![cfg(feature = "module-finance")]
//! **WI 186 (bug):** priradenie transakcie na **neznámy** `category_id` sa
//! ticho prijalo (201). Paralelná voľba `payee_id` stráž mala od WI 124
//! (`payees::check_payee_ref` → 404 `payee_not_found`), kategória nie.
//!
//! Karta: „rozšíriť `categories::check_category_ref` o kontrolu existencie a
//! volať ju na rovnakej živé ceste; replay starých op musí ostať platný.“
//!
//! Čo tento súbor dokazuje:
//! - **akceptancia (1):** create aj update s neznámym UUID → **404**
//!   `category_not_found`, a to aj pre **riadok splitu** (WI 125 blocker
//!   #2200 ukázal, že split má vlastné `category_id` — stráž bez neho by bola
//!   diera, nie oprava);
//! - **akceptancia (2):** `null` a absencia poľa sa správajú ako doteraz
//!   (D-64: absencia nie je nulovanie);
//! - **akceptancia (3):** stráž je **len živá** (#1788). Test to nemeria
//!   nepamäťou, ale dvomi volaniami na tom istom `FinOp`: `gate_op` odmietne,
//!   `apply_op` ten istý op prijme;
//! - **akceptancia (5):** kontrakt `error_category_not_found.json` sedí so
//!   živou odpoveďou **po znak** vrátane prefixu `modul: ` — **WI 188**
//!   prepísal fixtúru na celú obálku, ktorú klient reálne dostáva — a
//!   hláška neobsahuje beh medzier; tá istá stráž chytila 13 medzier v !108;
//! - **regresia poradia:** `REJECT_CODES` vyhodnocuje prvý `contains`, takže
//!   správa o kategórii nesmie zatajiť `payee_not_found`.
//!
//! Vzor harnessu: `finance_wi125_category_trash.rs` — pomôcky sú zámerne
//! identické, aby sa dal diff dvoch rezov čítať ako diff.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::modules::ModuleLimits;
use myhsn_core::record::{to_hex, RecordHash};
use node::api::SharedStore;
use node::modules::finance;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi125_category_trash.rs`) -----------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi186-test-media")),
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

/// Vytvor kategóriu RESTom a vráti jej `category_id`.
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

fn uid(i: u32) -> String {
    format!("{:08x}-0e84-41d4-a716-446655{:06x}", i, i)
}

/// Text z `contracts/finance/<subor>` — parsované, aby sa dal porovnať field.
fn contract_error_fixture(file: &str) -> Value {
    let path = format!("{}/../../contracts/finance/{}", env!("CARGO_MANIFEST_DIR"), file);
    let raw = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn tx_category(shared: &SharedStore, book_id: &str, tx_id: &str) -> Option<String> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(
            "SELECT category_id FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
            rusqlite::params![book_id, tx_id],
            |r| r.get::<_, Option<String>>(0),
        )
        .unwrap()
}

// --- (1) create / update na neznámu kategóriu ------------------------------

#[tokio::test]
async fn wi186_create_na_neznamu_404_category_not_found() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, acc, txns, _cats) = book_with_account(&app, &shared, "wi186-a").await;
    let ghost = uid(0x1861);

    let (status, body) = call(
        &app,
        Method::POST,
        &txns,
        Some(&token),
        Some(json!({"account_id": acc, "date": "2026-08-01", "amount": "5.00", "category_id": ghost})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "neznáma kategória musí byť 404, nie tiché 201: {body}"
    );
    assert_eq!(
        body["code"].as_str(),
        Some("category_not_found"),
        "kód musí byť category_not_found, nie generické rejected: {body}"
    );

    // žiadny čiastočný zápis: odmietnutá operácia nevloží transakciu
    let n = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.read_conn()
            .query_row(
                "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1",
                rusqlite::params![book_id],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
    };
    assert_eq!(n, 0, "odmietnutý create nesmie zanechať riadok: {body}");
}

#[tokio::test]
async fn wi186_update_na_neznamu_404_a_nic_nemeni() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, acc, txns, cats) = book_with_account(&app, &shared, "wi186-b").await;
    let c = make_category(&app, &token, &cats, "Doprava", None).await;
    let (status, body) = call(
        &app,
        Method::POST,
        &txns,
        Some(&token),
        Some(json!({"account_id": acc, "date": "2026-08-02", "amount": "7.00", "category_id": c})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "výchozí zápis: {body}");
    let tx = body["tx_id"].as_str().unwrap().to_string();

    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("{txns}/{tx}"),
        Some(&token),
        Some(json!({"category_id": uid(0x1862), "expected_version": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "update na neznámu: {body}");
    assert_eq!(body["code"].as_str(), Some("category_not_found"), "{body}");
    assert_eq!(
        tx_category(&shared, &book_id, &tx).as_deref(),
        Some(c.as_str()),
        "odmietnutý update nesmie zmeniť kategóriu"
    );
}

// --- (2) null a absencia poľa (D-64) --------------------------------------

#[tokio::test]
async fn wi186_null_a_absencia_pole_prejde_d64() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_book_id, token, acc, txns, _cats) = book_with_account(&app, &shared, "wi186-c").await;

    // `null` = transakcia bez kategórie — platné, existencia sa nerieši
    let (status, body) = call(
        &app,
        Method::POST,
        &txns,
        Some(&token),
        Some(json!({"account_id": acc, "date": "2026-08-03", "amount": "1.00", "category_id": null})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "`null` musí prejsť: {body}");

    // absencia poľa = žiadna kategória — tiež platné (D-64)
    let (status, body) = call(
        &app,
        Method::POST,
        &txns,
        Some(&token),
        Some(json!({"account_id": acc, "date": "2026-08-04", "amount": "2.00"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "absencia poľa musí prejsť: {body}");
}

// --- split riadok: vlastné category_id (blocker #2200 na inej chýbe) ------

#[tokio::test]
async fn wi186_split_riadok_na_neznamu_404_a_rollback() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, acc, txns, _cats) = book_with_account(&app, &shared, "wi186-d").await;

    let (status, body) = call(
        &app,
        Method::POST,
        &txns,
        Some(&token),
        Some(json!({
            "account_id": acc,
            "date": "2026-08-05",
            "amount": "10.00",
            "splits": [
                {"split_id": uid(0x1f11), "amount": "6.00", "category_id": uid(0x1863)},
                {"split_id": uid(0x1f12), "amount": "4.00"},
            ],
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "riadok splitu na neznámu kategóriu musí byť 404: {body}"
    );
    assert_eq!(body["code"].as_str(), Some("category_not_found"), "{body}");

    let (txy, spl) = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        (
            s.read_conn()
                .query_row(
                    "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1",
                    rusqlite::params![book_id],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap(),
            s.read_conn()
                .query_row(
                    "SELECT COUNT(*) FROM fin_tx_split WHERE book_id = ?1",
                    rusqlite::params![book_id],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap(),
        )
    };
    assert_eq!((txy, spl), (0, 0), "odmietnutý split nesmie zanechať riadky: {body}");
}

#[tokio::test]
async fn wi186_split_null_riadok_prejde() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_book_id, token, acc, txns, _cats) = book_with_account(&app, &shared, "wi186-e").await;

    for splits in [
        json!([{"split_id": uid(0x1f13), "amount": "6.00", "category_id": null},
               {"split_id": uid(0x1f14), "amount": "4.00"}]),
        json!([{"split_id": uid(0x1f15), "amount": "6.00"},
               {"split_id": uid(0x1f16), "amount": "4.00"}]),
    ] {
        let (status, body) = call(
            &app,
            Method::POST,
            &txns,
            Some(&token),
            Some(json!({"account_id": acc, "date": "2026-08-06", "amount": "10.00", "splits": splits})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "riadok bez kategórie musí prejsť: {body}");
    }
}

// --- (3) stráž je len živá (#1788) — dva testy na tom istom op ------------

#[tokio::test]
async fn wi186_gate_odmieta_apply_ten_isty_op_prijima() {
    // Nemeriam si pamäť („replay predsa neprešiel bránou“). Vezmem **ten
    // istý** `FinOp` a pustím ho dvomi dverami: `gate_op` (živá cesta) a
    // `apply_op` (replay/prepočet). Ak by brána bola aj v apply ceste,
    // druhý assert padne a #1788 by bol porušený.
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, token) = book(&app, &shared, "wi186-f").await;
    let (_s, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(&token),
        Some(json!({"name": "Účet", "type": "checking", "currency": "EUR"})),
    )
    .await;
    let acc = body["account_id"].as_str().unwrap().to_string();

    let op = finance::FinOp {
        op_id: uid(0x1864),
        op_type: "txn_create".to_string(),
        book_id: book_id.clone(),
        ts: 1_750_000_000,
        by: to_hex(&owner),
        expected_version: None,
        // `tx_id` nesie operácia, nie uzol (D-35) — na živej ceste ho
        // dopĺňa submit pred appendom, tu ho musím niesť ja.
        data: json!({"account_id": acc, "date": "2026-08-07", "amount": "5.00", "tx_id": uid(0x1869), "category_id": uid(0x1865)}),
    };
    let limits = ModuleLimits::new(std::collections::BTreeMap::new());

    let err = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::gate_op(s.read_conn(), &op, &to_hex(&owner), true, &limits)
            .expect_err("živá brána MUSÍ odmietnuť neznámu kategóriu")
    };
    assert!(
        err.reason.contains("category_not_found"),
        "brána musí hlásiť category_not_found, nie čokoľvek: {err:?}"
    );

    let hash = RecordHash::from_raw(op.op_id.as_bytes());
    {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::apply_op(s.read_conn(), &op, &hash)
            .expect("apply/replay MUSÍ prijať op, ktorý živá brána odmietla (#1788)");
    }
    let n = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.read_conn()
            .query_row(
                "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1 AND category_id = ?2",
                rusqlite::params![book_id, uid(0x1865)],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
    };
    assert_eq!(n, 1, "apply musí riadok zapísať — inak test nedokazuje nič");
}

// --- (5) kontrakt po znak + stráž behu medzier ----------------------------

#[tokio::test]
async fn wi186_ziva_odpoved_sedí_s_kontraktom_po_znak() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_book_id, token, acc, txns, _cats) = book_with_account(&app, &shared, "wi186-g").await;
    let ghost = uid(0x1866);

    let (status, body) = call(
        &app,
        Method::POST,
        &txns,
        Some(&token),
        Some(json!({"account_id": acc, "date": "2026-08-08", "amount": "3.00", "category_id": ghost})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    let fixtura = contract_error_fixture("error_category_not_found.json");
    assert_eq!(
        body["code"].as_str(),
        fixtura["code"].as_str(),
        "kód fixtúry vs. živá odpoveď"
    );

    // **WI 188 + D-127 (#2235):** fixtúra opisuje CELÚ obálku, ktorú klient
    // dostáva. Prefix `modul: ` (interný detail `StoreError::ModuleFailure`)
    // sa z klientskej správy orezáva v mapovaní modulovej chyby (`reject()`),
    // preto fixtúra ani živá odpoveď prefix neobsahujú — porovnanie je po
    // znaku bez akéhokoľvek orezávania. Placeholder `<category_id>` sa
    // dosadzuje rovnako ako v `wi125_d125_*`.
    let ziva = body["error"].as_str().unwrap_or_default();
    let ocakavana = fixtura["error"]
        .as_str()
        .unwrap_or_default()
        .replace("<category_id>", &ghost);
    assert_eq!(ziva, ocakavana, "živá odpoveď sedí s kontraktom po znak");
    assert!(
        !ziva.starts_with("modul: "),
        "interná predpona sa nesmie vrátiť do klientskej správy (D-127): {ziva}"
    );
    assert!(
        !ziva.contains("  "),
        "beh medzier v klientskej hláške (lomený format!): {ziva}"
    );
}

// --- regresia: poradie v REJECT_CODES nesmie zatajiť príjemcu -------------

#[tokio::test]
async fn wi186_neznamy_prijemca_ma_stale_payee_not_found() {
    // `reject()` prechádza `REJECT_CODES` po poradí a prvý `contains` vyhráva.
    // Nová správa o kategórii obsahuje `category_not_found`; keby niekto
    // pridal položku nesprávne, príjemca by mohol dostať kód kategórie.
    let shared = store();
    let app = router_with(shared.clone());
    let (_book_id, token, acc, txns, _cats) = book_with_account(&app, &shared, "wi186-h").await;

    let (status, body) = call(
        &app,
        Method::POST,
        &txns,
        Some(&token),
        Some(json!({"account_id": acc, "date": "2026-08-09", "amount": "4.00", "payee_id": uid(0x1867)})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "neznámy príjemca: {body}");
    assert_eq!(
        body["code"].as_str(),
        Some("payee_not_found"),
        "kód príjemcu nesmie zatajiť nová kategóriová stráž: {body}"
    );
}
