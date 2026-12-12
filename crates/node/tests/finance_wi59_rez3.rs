#![cfg(feature = "module-finance")]
//! **F18h rez 3 (MYHSN-83 / WI 59):** scheduler planov + REST čítacia
//! cesta. Karta: generovanie **musí byť idempotentné** (dva behy nesmú
//! vytvoriť duplikát — derivovaný `op_id` + `fin_applied_op`), čítacia
//! cesta **skenuje log** (plán nemá tabuľku, D-100) s **row-value
//! keysetom** (žiadny `OFFSET`), strop + `has_more`, zlý filter má
//! **konkrétny kód**, nie 422 fallback.
//!
//! Čo hryzie:
//! - `dva_behy_scheduleru_jedna_transakcia` — druhý beh `generated=0`,
//!   `already_applied=N`, rovnaký súčet, `fin_transaction` bez duplikátu;
//! - `scheduler_generuje_len_termine_po_reference` — plán z minulosti
//!   nesmie vygenerovať termín v minulosti;
//! - `scheduler_generuje_s_nulovymi_notifikacnymi_konzumentmi` —
//!   notifikácia nie je podmienka write-cesty;
//! - `mierka_schedulera_je_z_currency_scale_nie_ticha_dva` — JPY (0)
//!   berie `1250`, odmieta `1250.00`; EUR (2) berie `10.00`, odmieta
//!   `10.000` (D-74/D-75);
//! - `citacia_cesta_nevidi_plan_z_inej_knihy` — sken je per-kniha;
//! - `stranka_planov_keyset_strop_a_has_more` — prechod stránok bez
//!   duplikátu/straty, strop 500 v odpovedi;
//! - `zly_filter_planov_ma_kod_nie_fallback` — `account_id_format`,
//!   `invalid_cursor`, `invalid_limit`;
//! - `reference_z_tela_je_400_invalid_reference_a_nic_sa_nezapise` —
//!   blocker 1 z review #2269: kotva NIE je klientom riadený parameter,
//!   minulosť → 400 a nič sa neprepíše (žiadny backfill);
//! - `tombstone_plan_delete_v_citacej_cesti_neviditelny` (D-09).
//!
//! Blocker 2 z review #2269 (mena plánu vs. mena účtu pri generovaní)
//! meria unit test `run_due_plan_v_inej_mene_uctu_plan_currency_a_nic_
//! negenerovane` v `plans.rs` — potrebuje historickú `plan_create` v
//! logu, ktorú živá brána od !107 odmieta, a tá sa nedostane dnu cez
//! integrnú write-cestu.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance::{self, rest_accounts};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi59_plans.rs`) ------------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(node::store::Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi59r3-media")),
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
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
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

/// Kniha + jeden účet. Vracia `(book_id, account_id, owner_id, token)`.
async fn book_with_account(
    app: &axum::Router,
    shared: &SharedStore,
    name: &str,
    currency: &str,
) -> (String, String, [u8; 32], String) {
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
    assert_eq!(status, StatusCode::CREATED, "kniha: {resp}");
    let book_id = resp["book"]["book_id"].as_str().unwrap().to_string();
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(&token),
        Some(json!({"name": "Hlavný účet", "type": "checking", "currency": currency})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "účet: {resp}");
    let account_id = resp["account_id"].as_str().unwrap().to_string();
    (book_id, account_id, owner_id, token)
}

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn().query_row(sql, p, |r| r.get(0)).unwrap_or(0)
}

fn checksum(shared: &SharedStore, book_id: &str) -> String {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    finance::book_checksum(s.read_conn(), book_id).unwrap()
}

fn plan_data(plan_id: &str, account_id: &str, amount: &str, currency: &str) -> Value {
    json!({
        "plan_id": plan_id,
        "account_id": account_id,
        "frequency": "monthly",
        "day_of_month": 31,
        "amount": amount,
        "currency": currency,
    })
}

/// Plán do logu **tou istou write-cestou** čo klient (rez 2).
#[allow(clippy::too_many_arguments)] // vzor finance_f18c_accounts.rs:400
async fn put_plan(
    shared: &SharedStore,
    owner: &[u8; 32],
    book_id: &str,
    op_id: &str,
    plan_id: &str,
    account_id: &str,
    amount: &str,
    currency: &str,
) {
    let limits = myhsn_core::modules::ModuleLimits::new(std::collections::BTreeMap::new());
    rest_accounts::submit_core(
        shared,
        &limits,
        owner,
        book_id,
        "plan_create",
        plan_data(plan_id, account_id, amount, currency),
        None,
        op_id,
    )
    .expect("plan_create cez submit_core");
}

async fn run(
    app: &axum::Router,
    book_id: &str,
    token: &str,
    body: Value,
) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/plans/run"),
        Some(token),
        Some(body),
    )
    .await
}

/// **Interný spúšťač scheduleru s kotvou (WI 59, blocker 1 z review #2269):**
/// živá REST cesta **neprijíma** `reference` — kotva je vždy dnešok uzla,
/// inak by `{"reference":"2025-01-01","horizon_days":366}` vygeneroval celý
/// rok minulých transakcií (tichý backfill, ktorý `run_due` zakazuje).
/// Deterministické testy preto nosia kotvu cez **interné** volanie
/// `plans::run_due` — presne to isté, čo routa robí s dneškom. Odpoveď
/// zrkadlí JSON routy, aby asercie zostali čitateľné.
fn run_internal(shared: &SharedStore, book_id: &str, reference: &str, horizon_days: i64) -> Value {
    let limits = myhsn_core::modules::ModuleLimits::new(std::collections::BTreeMap::new());
    let reference = finance_dom::Date::from_iso(reference).expect("datum kotvy");
    let until = finance_dom::add_days(reference, horizon_days).expect("horizont");
    let report = finance::plans::run_due(shared, &limits, book_id, reference, until)
        .expect("run_due");
    let errors: Vec<Value> = report
        .errors
        .iter()
        .map(|(plan_id, reason)| json!({ "plan_id": plan_id, "error": reason }))
        .collect();
    json!({
        "reference": reference.to_iso(),
        "until": until.to_iso(),
        "plans": report.plans,
        "generated": report.generated,
        "already_applied": report.already_applied,
        "errors": errors,
    })
}

// --- testy ------------------------------------------------------------------

/// **Idempotencia scheduleru (karta: dva behy = jedna transakcia).**
/// Beh 1 vygeneruje termíny; beh 2 ich nájde aplikované (`already_applied`)
/// a **nevygeneruje nič** — bez duplikátu v `fin_transaction`, bez driftu
/// kontrolného súčtu. Rozhoduje derivovaný `op_id` + `fin_applied_op`.
#[tokio::test]
async fn dva_behy_scheduleru_jedna_transakcia() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, account_id, owner, _token) =
        book_with_account(&app, &shared, "wi59r3-idem", "EUR").await;
    put_plan(
        &shared,
        &owner,
        &book_id,
        "0a0a0a0a-0a0a-4a0a-8a0a-0a0a0a0a0001",
        "11111111-1111-4111-8111-111111111111",
        &account_id,
        "1250.00",
        "EUR",
    )
    .await;

    // 2026-01-01 + 180 dní = 2026-06-30: 31.1., 28.2. (clamp), 31.3.,
    // 30.4. (clamp), 31.5., 30.6. (clamp) ⇒ šesť termínov
    let ops_pred = q_i64(&shared, "SELECT COUNT(*) FROM fin_applied_op", &[]);
    let r1 = run_internal(&shared, &book_id, "2026-01-01", 180);
    assert_eq!(r1["generated"], json!(6), "prvý beh generuje 6 termínov: {r1}");
    assert_eq!(r1["already_applied"], json!(0));
    assert_eq!(r1["errors"], json!([]));

    let tx_rows = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1",
        &[&book_id.as_str()],
    );
    assert_eq!(tx_rows, 6, "šesť termínov = šesť riadkov projekcie");
    let sum_1 = checksum(&shared, &book_id);

    // **druhý beh:** ten istý horizont ⇒ nič nové, všetko už aplikované
    let r2 = run_internal(&shared, &book_id, "2026-01-01", 180);
    assert_eq!(r2["generated"], json!(0), "druhý beh NESMÍ duplikovať: {r2}");
    assert_eq!(r2["already_applied"], json!(6), "šesť termínov už v logu: {r2}");

    let tx_rows_2 = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1",
        &[&book_id.as_str()],
    );
    assert_eq!(tx_rows_2, 6, "žiadny duplikát v `fin_transaction`");
    assert_eq!(
        checksum(&shared, &book_id),
        sum_1,
        "idempotencia: kontrolný súčet sa nesmie hýbať"
    );

    // ani log neduplikuje: **delta** aplikovaných op je po behu 1 presne
    // šesť a druhý beh nepridá ani jeden riadok (pre-check + INSERT OR IGNORE)
    let ops_po = q_i64(&shared, "SELECT COUNT(*) FROM fin_applied_op", &[]);
    assert_eq!(
        ops_po - ops_pred,
        6,
        "log nesmie niesť duplikáty termínov"
    );
}

/// **Plán z minulosti generuje iba budúce termíny** (karta). Referencia
/// prostrední mesiac: 31.6. (clamp z 31.5.? — monthly 31) je za referenciou,
/// júl už mimo horizontu. Termín pred referenciou nesmie vzniknúť.
#[tokio::test]
async fn scheduler_generuje_len_termine_po_reference() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, account_id, owner, _token) =
        book_with_account(&app, &shared, "wi59r3-future", "EUR").await;
    put_plan(
        &shared,
        &owner,
        &book_id,
        "0a0a0a0a-0a0a-4a0a-8a0a-0a0a0a0a0002",
        "22222222-2222-4222-8222-222222222222",
        &account_id,
        "40.00",
        "EUR",
    )
    .await;

    // referencia 2026-06-15, horizont 20 dní ⇒ until 2026-07-05:
    // jediný termín je 2026-06-30 (31.6. neexistuje → clamp 30.6.)
    let r = run_internal(&shared, &book_id, "2026-06-15", 20);
    assert_eq!(r["generated"], json!(1), "len 30.6. je v horizonte: {r}");
    assert_eq!(r["until"], json!("2026-07-05"));

    let min_date: String = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.read_conn()
            .query_row(
                "SELECT MIN(date) FROM fin_transaction WHERE book_id = ?1",
                rusqlite::params![book_id.as_str()],
                |r| r.get(0),
            )
            .unwrap()
    };
    assert_eq!(min_date, "2026-06-30", "termín musí byť ostro za referenciou");
    let mince = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1 AND date <= ?2",
        &[&book_id.as_str(), &"2026-06-15"],
    );
    assert_eq!(mince, 0, "žiadny termín v minulosti (karta: plan z minulosti)");
}

/// **Notifikácia nie je podmienka generovania** (karta: scheduler bez
/// notifikácie). Router stojí bez jedinej WS konzumentky; write-cesta
/// neobsahuje notifikačný krok — termín sa aplikuje aj s nulovými
/// konzumentmi. Keby sa notifikácia stala podmienkou appendu, tento test
/// padne na `generated = 0`.
#[tokio::test]
async fn scheduler_generuje_s_nulovymi_notifikacnymi_konzumentmi() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, account_id, owner, _token) =
        book_with_account(&app, &shared, "wi59r3-nonotify", "EUR").await;
    put_plan(
        &shared,
        &owner,
        &book_id,
        "0a0a0a0a-0a0a-4a0a-8a0a-0a0a0a0a0003",
        "33333333-3333-4333-8333-333333333333",
        &account_id,
        "7.00",
        "EUR",
    )
    .await;

    let r = run_internal(&shared, &book_id, "2026-03-10", 25);
    assert_eq!(r["generated"], json!(1), "31.3. v horizonte: {r}");
    // aplikované bez konzumentov: riadok projekcie existuje
    let rows = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1 AND date = ?2",
        &[&book_id.as_str(), &"2026-03-31"],
    );
    assert_eq!(rows, 1, "termín sa aplikoval bez notifikácie");
    // a odpoveď scheduleru neoznamuje žiadny notifikačný side-channel
    assert!(r.get("notifications").is_none(), "report nesmie unášať notifikácie: {r}");
}

/// **Mierka z `currency_scale`, nie z tichej `2`** (D-74/D-75). JPY účet
/// (škála 0) akceptuje celočíselnú sumu a odmieta `1250.00`; EUR účet
/// (škála 2) akceptuje `10.00` a odmieta `10.000`. Tichá `2` by zamieňala
/// obe strany — test meria uložené mince aj chybové záznamy behu.
#[tokio::test]
async fn mierka_schedulera_je_z_currency_scale_nie_ticha_dva() {
    let shared = store();
    let app = router_with(shared.clone());

    // JPY: platný plán s celočíselnou sumou + neplatný s dvoma desatinami
    let (jpy_book, jpy_acc, jpy_owner, _jpy_token) =
        book_with_account(&app, &shared, "wi59r3-jpy", "JPY").await;
    put_plan(
        &shared,
        &jpy_owner,
        &jpy_book,
        "0a0a0a0a-0a0a-4a0a-8a0a-0a0a0a0a0004",
        "44444444-4444-4444-8444-444444444444",
        &jpy_acc,
        "1250",
        "JPY",
    )
    .await;
    put_plan(
        &shared,
        &jpy_owner,
        &jpy_book,
        "0a0a0a0a-0a0a-4a0a-8a0a-0a0a0a0a0005",
        "55555555-5555-4555-8555-555555555555",
        &jpy_acc,
        "1250.00",
        "JPY",
    )
    .await;
    let rj = run_internal(&shared, &jpy_book, "2026-01-01", 40);
    assert_eq!(rj["generated"], json!(1), "JPY `1250` je platných: {rj}");
    assert_eq!(
        rj["errors"].as_array().unwrap().len(),
        1,
        "JPY `1250.00` musí padnúť na škálu účtu: {rj}"
    );
    let sumy: Vec<i64> = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let mut st = s
            .read_conn()
            .prepare("SELECT amount FROM fin_transaction WHERE book_id = ?1")
            .unwrap();
        let rows = st
            .query_map(rusqlite::params![jpy_book.as_str()], |r| r.get(0))
            .unwrap();
        rows.map(|r| r.unwrap()).collect()
    };
    assert_eq!(sumy, vec![1250], "JPY mierka 0: 1250 minor, nie 125000");

    // EUR: `10.00` prejde, `10.000` padne
    let (eur_book, eur_acc, eur_owner, _eur_token) =
        book_with_account(&app, &shared, "wi59r3-eur", "EUR").await;
    put_plan(
        &shared,
        &eur_owner,
        &eur_book,
        "0a0a0a0a-0a0a-4a0a-8a0a-0a0a0a0a0006",
        "66666666-6666-4666-8666-666666666666",
        &eur_acc,
        "10.00",
        "EUR",
    )
    .await;
    put_plan(
        &shared,
        &eur_owner,
        &eur_book,
        "0a0a0a0a-0a0a-4a0a-8a0a-0a0a0a0a0007",
        "77777777-7777-4777-8777-777777777777",
        &eur_acc,
        "10.000",
        "EUR",
    )
    .await;
    let re = run_internal(&shared, &eur_book, "2026-01-01", 40);
    assert_eq!(re["generated"], json!(1), "EUR `10.00` je platných: {re}");
    assert_eq!(
        re["errors"].as_array().unwrap().len(),
        1,
        "EUR `10.000` musí padnúť na škálu účtu: {re}"
    );
    let suma_eur = q_i64(
        &shared,
        "SELECT amount FROM fin_transaction WHERE book_id = ?1",
        &[&eur_book.as_str()],
    );
    assert_eq!(suma_eur, 1000, "EUR mierka 2: 1000 minor");
}

/// **Čítacia cesta nevidí plán z inej knihy** (karta). Sken je viazaný na
/// ledger kanál knihy `fin:<book_id>`; cudzí plán nie je vo výpise a
/// čitateľ bez členstva v cudzej knihe dostane neukazujúce 404.
#[tokio::test]
async fn citacia_cesta_nevidi_plan_z_inej_knihy() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_a, acc_a, owner_a, token_a) =
        book_with_account(&app, &shared, "wi59r3-knihaA", "EUR").await;
    let (book_b, acc_b, owner_b, _token_b) =
        book_with_account(&app, &shared, "wi59r3-knihaB", "EUR").await;

    put_plan(
        &shared,
        &owner_a,
        &book_a,
        "0a0a0a0a-0a0a-4a0a-8a0a-0a0a0a0a0008",
        "88888888-8888-4888-8888-888888888888",
        &acc_a,
        "1.00",
        "EUR",
    )
    .await;
    put_plan(
        &shared,
        &owner_b,
        &book_b,
        "0a0a0a0a-0a0a-4a0a-8a0a-0a0a0a0a0009",
        "99999999-9999-4999-8999-999999999999",
        &acc_b,
        "2.00",
        "EUR",
    )
    .await;

    let (status, ra) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_a}/plans"),
        Some(&token_a),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "list A: {ra}");
    assert_eq!(ra["count"], json!(1), "kniha A má práve svoj plán: {ra}");
    assert_eq!(ra["items"][0]["plan_id"], json!("88888888-8888-4888-8888-888888888888"));
    assert_eq!(ra["items"][0]["amount"], json!("1.00"), "suma ide reťazec (D-68)");

    // Vlastník A nie je člen B — čítanie cudzej knihy je **404
    // `book_not_found`** (rovnaký dôvod ako pri účtoch: existencia knihy
    // sa neprezradzuje). Prázdny výpis by bol tichá dialýza hranice kníh.
    let (status, rb) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_b}/plans"),
        Some(&token_a),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "cudzia kniha: {rb}");
    assert_eq!(rb["code"].as_str(), Some("book_not_found"), "{rb}");
}

/// **Keyset stránkovanie: strop + `has_more`** (karta). Päť plánov,
/// stránka po dvoch: plný prechod bez duplikátu aj straty, cursor je
/// row-value `(created_seq, plan_id)` — žiadny `OFFSET`. Strop 500 sa
/// premietne do odpovede aj pri zadaní `limit=1000`.
#[tokio::test]
async fn stranka_planov_keyset_strop_a_has_more() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, account_id, owner, token) =
        book_with_account(&app, &shared, "wi59r3-page", "EUR").await;
    let mut ids: Vec<String> = Vec::new();
    for i in 0..5u8 {
        let plan_id = format!("a{i:01}0a0a0a-0a0a-4a0a-8a0a-0a0a0a0a0a0a");
        ids.push(plan_id.clone());
        put_plan(
            &shared,
            &owner,
            &book_id,
            &format!("0a0a0a0a-0a0a-4a0a-8a0a-0a0a0a0a001{i}"),
            &plan_id,
            &account_id,
            "5.00",
            "EUR",
        )
        .await;
    }

    let mut seen: Vec<String> = Vec::new();
    let mut cursor: Option<(i64, String)> = None;
    for stranka in 0..10 {
        let path = match cursor {
            Some((seq, id)) => format!(
                "/m/finance/books/{book_id}/plans?limit=2&after_seq={seq}&after_id={id}"
            ),
            None => format!("/m/finance/books/{book_id}/plans?limit=2"),
        };
        let (status, r) = call(&app, Method::GET, &path, Some(&token), None).await;
        assert_eq!(status, StatusCode::OK, "strana {stranka}: {r}");
        assert_eq!(r["limit"], json!(2));
        let items = r["items"].as_array().unwrap();
        for it in items {
            seen.push(it["plan_id"].as_str().unwrap().to_string());
        }
        if r["has_more"].as_bool().unwrap() {
            assert!(!items.is_empty(), "has_more pri prázdnej stránke je klamstvo: {r}");
            let last = items.last().unwrap();
            cursor = Some((
                last["created_seq"].as_i64().unwrap(),
                last["plan_id"].as_str().unwrap().to_string(),
            ));
        } else {
            break;
        }
    }
    assert_eq!(seen.len(), 5, "keyset nesmie stratiť ani duplikovať: {seen:?}");
    let mut unique = seen.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), 5, "žiadny duplikát medzi stránkami: {seen:?}");

    // strop: `limit=1000` sa clampne na 500 a to povie v odpovedi
    let (status, r) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/plans?limit=1000"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "limit clamp: {r}");
    assert_eq!(r["limit"], json!(500), "strop stránky je 500: {r}");
    assert_eq!(r["count"], json!(5));
    assert_eq!(r["has_more"], json!(false));
}

/// **Zlý filter = konkrétny kód, nie 422 fallback** (karta). Query sa
/// parsuje ručne práve preto, že deserializačná chyba axumu nemá kód.
#[tokio::test]
async fn zly_filter_planov_ma_kod_nie_fallback() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _account_id, _owner, token) =
        book_with_account(&app, &shared, "wi59r3-filter", "EUR").await;

    let (status, r) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/plans?account_id=modre"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "account_id: {r}");
    assert_eq!(r["code"].as_str(), Some("account_id_format"), "{r}");

    let (status, r) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/plans?after_seq=abc"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "cursor: {r}");
    assert_eq!(r["code"].as_str(), Some("invalid_cursor"), "{r}");

    let (status, r) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/plans?limit=vec"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "limit: {r}");
    assert_eq!(r["code"].as_str(), Some("invalid_limit"), "{r}");

    // referencia z tela má kód aj na živej ceste — na REST sa VÔBEC
    // neprijíma (WI 59, blocker 1 z review #2269): kotva je dnešok uzla
    let (status, r) = run(&app, &book_id, &token, json!({"reference": "vcerajsie", "horizon_days": 30})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "reference: {r}");
    assert_eq!(r["code"].as_str(), Some("invalid_reference"), "{r}");
}

/// **Blocker 1 z review #2269 — `reference` z tela odmietame, žiadny
/// backfill minulosti.** `{"reference":"2025-01-01","horizon_days":366}`
/// by z plánu vygeneroval celý rok MINULÝCH transakcií — routa vráti
/// `400 invalid_reference` a **NIČ sa nezapíše**: projekcia ostane
/// prázdna, log neprirastie o žiadnu generovanú operáciu, kontrolný
/// súčet sa nepohne. Minulá aj budúca referencia — kotva nie je klientom
/// riadený parameter, na živej ceste je ňou vždy dnešok uzla. Telo bez
/// `reference` funguje ďalej a report strojovo hovorí, kto podpisuje
/// termíny (`signed_by` = autor `plan_create`, nit z review).
#[tokio::test]
async fn reference_z_tela_je_400_invalid_reference_a_nic_sa_nezapise() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, account_id, owner, token) =
        book_with_account(&app, &shared, "wi59r3-ref400", "EUR").await;
    put_plan(
        &shared,
        &owner,
        &book_id,
        "0a0a0a0a-0a0a-4a0a-8a0a-0a0a0a0a000c",
        "cccccccc-cccc-4ccc-8ccc-cccccccccccc",
        &account_id,
        "50.00",
        "EUR",
    )
    .await;

    let sum_pred = checksum(&shared, &book_id);

    // referencia v MINULOSTI + 366-dňový horizont ⇒ 400 a nič sa nezapíše
    let (status, r) = run(
        &app,
        &book_id,
        &token,
        json!({"reference": "2025-01-01", "horizon_days": 366}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "minula reference: {r}");
    assert_eq!(r["code"].as_str(), Some("invalid_reference"), "{r}");

    // ani BUDÚCA referencia nie je vstup živej cesty (kotva = dnešok uzla)
    let (status, r) = run(
        &app,
        &book_id,
        &token,
        json!({"reference": "2999-01-01", "horizon_days": 30}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "buduca reference: {r}");
    assert_eq!(r["code"].as_str(), Some("invalid_reference"), "{r}");

    // **nič sa nezapísalo:** projekcia prázdna, žiadna generovaná op
    // (derivovaný `op_id` nie je v `fin_applied_op`), súčet bez zmeny
    let tx_rows = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1",
        &[&book_id.as_str()],
    );
    assert_eq!(tx_rows, 0, "400 nesmie do projekcie napísať ani riadok");
    let (op_id_gen, _tx_id) = finance::plans::derived_ids(
        "cccccccc-cccc-4ccc-8ccc-cccccccccccc",
        "2025-01-31",
    );
    let ops_gen = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_applied_op WHERE op_id = ?1",
        &[&op_id_gen.as_str()],
    );
    assert_eq!(ops_gen, 0, "log nesmie niesť generovanú operáciu z minulosti");
    assert_eq!(
        checksum(&shared, &book_id),
        sum_pred,
        "zamietnutý beh nesmie pohnúť kontrolným súčtom"
    );

    // telo BEZ `reference` pracuje (kotva = dnešok uzla) a report povie,
    // kto podpisuje termíny — nit z review #2269
    let (status, r) = run(&app, &book_id, &token, json!({"horizon_days": 40})).await;
    assert_eq!(status, StatusCode::OK, "bez reference: {r}");
    assert_eq!(r["plans"], json!(1), "plan je vidny: {r}");
    assert!(
        r["generated"].as_i64().unwrap_or(0) >= 1,
        "mesacny plan terminuje v horizonte 40 dni: {r}"
    );
    assert_eq!(
        r["signed_by"].as_str(),
        Some("plan_create_author"),
        "report hovorí, ze `by` termínu je autor plan_create, nie spustač: {r}"
    );
}

/// **Tombstone `plan_delete` je neviditeľný** (D-09: log je append-only,
/// čítací pohľad rozhoduje posledný fakt). Plan je v výpise, po tombstone
/// zmizne — bez hard deleteu, riadky logu ostávajú.
#[tokio::test]
async fn tombstone_plan_delete_v_citacej_cesti_neviditelny() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, account_id, owner, token) =
        book_with_account(&app, &shared, "wi59r3-tomb", "EUR").await;
    let plan_id = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
    put_plan(
        &shared,
        &owner,
        &book_id,
        "0a0a0a0a-0a0a-4a0a-8a0a-0a0a0a0a000a",
        plan_id,
        &account_id,
        "9.00",
        "EUR",
    )
    .await;

    let (_s, r) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/plans"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(r["count"], json!(1), "plán je vo výpise: {r}");

    let limits = myhsn_core::modules::ModuleLimits::new(std::collections::BTreeMap::new());
    rest_accounts::submit_core(
        &shared,
        &limits,
        &owner,
        &book_id,
        "plan_delete",
        json!({"plan_id": plan_id}),
        None,
        "0a0a0a0a-0a0a-4a0a-8a0a-0a0a0a0a000b",
    )
    .unwrap();

    let (_s, r) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/plans"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(r["count"], json!(0), "tombstone musí plán skryť: {r}");

    // scheduler po tombstone nevygeneruje nič
    let run_resp = run_internal(&shared, &book_id, "2026-01-01", 60);
    assert_eq!(run_resp["plans"], json!(0), "zrušený plán sa nemezie: {run_resp}");
    assert_eq!(run_resp["generated"], json!(0));

    // log ostáva (D-09): obe operácie sú stále aplikované
    let ops = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_applied_op WHERE op_id IN (?1, ?2)",
        &[
            &"0a0a0a0a-0a0a-4a0a-8a0a-0a0a0a0a000a",
            &"0a0a0a0a-0a0a-4a0a-8a0a-0a0a0a0a000b",
        ],
    );
    assert_eq!(ops, 2, "tombstone nie je hard delete logu");
}

/// **WI 431 N2 (rez 3):** mapa mieriek nesmie chýbajúci účet nahradiť
/// vymyslenou mierkou a nesmie zamieňať mierky dvoch účtov. Plán na účet,
/// ktorý už v `fin_account` nie je, je reálny dátový prípad — komentár
/// modulu (`minor_units_pair`) ho dokumentuje: účet môže z tabuľky
/// zmiznúť až po zápise plánu (tvrdé SQL `DELETE` pri maze knihy aj
/// `.mmb` import). Test vytvorí dva plány na dva účty s rôznymi mierkami
/// (EUR 2, JPY 0), potom **tvrdým SQL** zmaže jeden účet — presne tú istú
/// operáciu, čo robí maze knihy — a asertuje: riadok zmazaného účtu má
/// `currency_scale` aj `amount_minor` `null` (nie `2`, nie vymyslené
/// číslo), druhý riadok si naďalej nesie **svoju** mierku `0`. Mapa je
/// per-účet, nie per-výpis; `amount` aditívne ostáva (WI 408).
#[tokio::test]
async fn mapa_mieriek_nedomysla_skalu_zmiznuteho_uctu_a_nezamiena_dva_ucty() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, acc_eur, owner, token) =
        book_with_account(&app, &shared, "wi431c2-map", "EUR").await;
    // druhý účet tej istej knihy: JPY, mierka 0 (nie tichá 2)
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(&token),
        Some(json!({"name": "JPY ucet", "type": "checking", "currency": "JPY"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "druhy ucet: {resp}");
    let acc_jpy = resp["account_id"].as_str().unwrap().to_string();

    let plan_eur = "431c2a00-0000-4000-8000-000000000001";
    let plan_jpy = "431c2b00-0000-4000-8000-000000000002";
    put_plan(
        &shared,
        &owner,
        &book_id,
        "431c2000-0000-4000-8000-0000000000a1",
        plan_eur,
        &acc_eur,
        "20.00",
        "EUR",
    )
    .await;
    put_plan(
        &shared,
        &owner,
        &book_id,
        "431c2000-0000-4000-8000-0000000000a2",
        plan_jpy,
        &acc_jpy,
        "1250",
        "JPY",
    )
    .await;

    let list = || {
        let app = app.clone();
        let book_id = book_id.clone();
        let token = token.clone();
        async move {
            let (status, r) = call(
                &app,
                Method::GET,
                &format!("/m/finance/books/{book_id}/plans"),
                Some(&token),
                None,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "list: {r}");
            r
        }
    };
    let row = |r: &Value, id: &str| -> Value {
        r["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["plan_id"] == json!(id))
            .cloned()
            .unwrap_or_else(|| panic!("plan {id} nie vo vypise: {r}"))
    };

    // pred mazanim: kazdy plan nesie mierku **svojho** uctu (2 vs 0) —
    // mapa sa nesmie zamiestat uz v tomto kroku
    let r = list().await;
    assert_eq!(r["count"], json!(2), "oba plany vo vypise: {r}");
    assert_eq!(row(&r, plan_eur)["currency_scale"], json!(2), "EUR ucet: {r}");
    assert_eq!(row(&r, plan_eur)["amount_minor"], json!("2000"), "EUR minor: {r}");
    assert_eq!(row(&r, plan_jpy)["currency_scale"], json!(0), "JPY ucet, nie 2: {r}");
    assert_eq!(row(&r, plan_jpy)["amount_minor"], json!("1250"), "JPY minor: {r}");

    // **tvrdy SQL DELETE** riadka uctu — datovy pripad, ktory dokumentuje
    // komentar `minor_units_pair` (maze knihy, `.mmb` import); plan v logu
    // ostava (D-09), citaci pohlad nesmie zlyhat na historii
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let n = s
            .module_conn()
            .execute(
                "DELETE FROM fin_account WHERE book_id = ?1 AND account_id = ?2",
                rusqlite::params![&book_id, &acc_eur],
            )
            .unwrap();
        assert_eq!(n, 1, "mazany bol prave jeden ucet");
    }

    // po mazani: plan zmiznuteho uctu nema mierku -> `null`, nie `2` a nie
    // vymyslene cislo (D-35/D-75); druhy plan si nesie stale svoju mierku
    let r = list().await;
    assert_eq!(r["count"], json!(2), "plan v logu ostava (D-09): {r}");
    let eur = row(&r, plan_eur);
    assert_eq!(eur["amount"], json!("20.00"), "aditivita: `amount` ostava: {eur}");
    assert_eq!(
        eur["currency_scale"],
        Value::Null,
        "mierku chybajuceho uctu nevynajmeme: {eur}"
    );
    assert_eq!(
        eur["amount_minor"],
        Value::Null,
        "bez mierky nie su minor jednotky odvodenitelne: {eur}"
    );
    let jpy = row(&r, plan_jpy);
    assert_eq!(jpy["currency_scale"], json!(0), "druhy ucet ma stale svoju mierku: {jpy}");
    assert_eq!(jpy["amount_minor"], json!("1250"), "JPY minor sa nemeini: {jpy}");
}
