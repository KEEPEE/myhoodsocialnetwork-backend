#![cfg(feature = "module-finance")]
//! **WI 422 (poznámka riaditeľa #4889):** stráž kľúča `undo_of` nad
//! `budget_delete`/`plan_delete` musela stáť na **oboch** používateľských
//! kanáloch, nie len na WS.
//!
//! Čo je tá ktorá vec: `undo_of` menuje operáciu, ktorej sa má zmazať dedup
//! marker `fin_applied_op`. Píše ho výhradne davková kompenzácia
//! (`POST …/import/undo` → `mmex_import::undo_import`), a to je presne to, čo
//! robí re-import po vrátení dávky legálnym (**#4694 B**). Ak by ten istý kľúč
//! poslal ktokoľvek iným kanálom, zmazal by marker **cudzej** operácie a
//! odomkol jej druhú aplikáciu — napríklad re-import peňazí.
//!
//! Pred týmto MR bola stráž len v `finance::pre_append_check`, ktorý volá výhradne
//! `ws.rs:781`. REST write-cesta (`rest_accounts::submit_core`) `pre_append_check`
//! **nevolá** — volá len `gate_op` — a `validate_shape` pritom `undo_of` povoľuje
//! (`budgets.rs` `BUDGET_DELETE_KEYS`, `plans.rs` `PLAN_DELETE_KEYS`). Tento súbor
//! hryzie REST polovicu; WS polovicu držia testy v `finance_wi90_transfer.rs`
//! (`wi422_ws_*`), lebo tam už žije harness kanálových strážcu
//! (`transfer_ws_unsupported`) — pridávať druhú kópiu harnessu by bolo proti D-37.
//!
//! Prečo testy volajú `submit_core` priamo a nie cez HTTP: **žiadna routa dnes
//! `undo_of` neprijme** (`DELETE …/budgets/{id}` stavia `data` sám z cesty).
//! Testovať to cez HTTP by znamenalo tváriť, že diera existuje, a mieriť na
//! handler, ktorý ju nespôsobuje. Hryzeme teda priamo write-cestu, ktorú handler
//! volá — a to je presne to miesto, kde stráž chýbala.
//!
//! Prečo `format!("{err:?}")`: `ApiError::message()` je `pub(crate)`, z
//! integračného testu nie je vidno. `ApiError` je `#[derive(Debug)]`, takže
//! Debug reťazec nesie `message` aj `code` — test tvrdí o kóde, nie o farbe
//! odpovede.
//!
//! Žiadna migrácia, žiadny bump verzií, žiadna zmena kontraktu: stráž mení len
//! to, čo write-cesta odmietne.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::modules::ModuleLimits;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance::{self, rest_accounts};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi61_budgets.rs`) ---------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(node::store::Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi422-test-media")),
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

/// Kniha + účet + kategória. Vracia `(book_id, category_id, owner_id, token)`.
async fn book_with_category(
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
        Some(json!({"name": name, "template": "empty", "settings": {"currency": currency}})),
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
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/categories"),
        Some(&token),
        Some(json!({"name": "Jedlo", "kind": "expense"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kategória: {resp}");
    let category_id = resp["category_id"].as_str().unwrap().to_string();
    (book_id, category_id, owner_id, token)
}

fn limits() -> ModuleLimits {
    ModuleLimits::new(BTreeMap::new())
}

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, p, |r| r.get(0))
        .unwrap_or(0)
}

/// Existuje dedup marker operácie? **Presne toto** útok chce zničiť.
fn marker(shared: &SharedStore, op_id: &str) -> i64 {
    q_i64(
        shared,
        "SELECT COUNT(*) FROM fin_applied_op WHERE op_id = ?1",
        &[&op_id],
    )
}

fn checksum(shared: &SharedStore, book_id: &str) -> String {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    finance::book_checksum(s.read_conn(), book_id).unwrap()
}

fn budget_data(budget_id: &str, category_id: &str, amount: &str, currency: &str) -> Value {
    json!({
        "budget_id": budget_id,
        "category_id": category_id,
        "year": 2026,
        "month": 1,
        "amount": amount,
        "currency": currency,
    })
}

// --- testy ------------------------------------------------------------------

/// **AC 1 + AC 2 (útok):** `budget_delete` s `undo_of` na cudziu operáciu cez
/// REST write-cestu MUSÍ byť odmietnutý a marker cudzej operácie MUSÍ ostať.
///
/// Bez stráže by tento test prešiel a marker zmizol — to je presne tá veta
/// riaditeľa z #4889: „tým zmaže jej marker a odomkne jej druhú aplikáciu,
/// napríklad re-import peňazí.“
#[tokio::test]
async fn wi422_rest_budget_delete_s_undo_of_nezmazi_marker_cudzej_operacie() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, category_id, owner, _tok) =
        book_with_category(&app, &shared, "wi422-a", "EUR").await;

    // (1) skutočná operácia, ktorej marker sa útočník snaží zmazať
    let target_op = "42200000-0000-4000-8000-000000000001";
    rest_accounts::submit_core(
        &shared,
        &limits(),
        &owner,
        &book_id,
        "budget_set",
        budget_data("11111111-1111-4111-8111-111111111111", &category_id, "120.00", "EUR"),
        None,
        target_op,
    )
    .unwrap();
    assert_eq!(marker(&shared, target_op), 1, "cieľová operácia má marker");
    let sum = checksum(&shared, &book_id);

    // (2) útok: doménový `budget_delete` s kľúčom davkovej kompenzácie
    let err = rest_accounts::submit_core(
        &shared,
        &limits(),
        &owner,
        &book_id,
        "budget_delete",
        json!({
            "budget_id": "11111111-1111-4111-8111-111111111111",
            "undo_of": target_op,
        }),
        None,
        "42200000-0000-4000-8000-000000000002",
    )
    .expect_err("REST musí odmietnuť `undo_of` nad `budget_delete`");
    let reason = format!("{err:?}");
    assert!(
        reason.contains("import_undo_rest_unsupported"),
        "odmietnutie neobsahuje `import_undo_rest_unsupported`: {reason}"
    );

    // (3) podstata: marker cudzej operácie je na mieste, projekcia neposunutá
    assert_eq!(
        marker(&shared, target_op),
        1,
        "stráž musela ochrániť marker cudzej operácie"
    );
    assert_eq!(
        checksum(&shared, &book_id),
        sum,
        "odmietnutie nemení projekciu (rollback zrušil aj append, D-37)"
    );
}

/// **AC 1 (plán):** tá istá stráž nad `plan_delete`. `validate_shape` povoľuje
/// `undo_of` aj tu (`PLAN_DELETE_KEYS`), takže bez stráže by prešlo to isté.
#[tokio::test]
async fn wi422_rest_plan_delete_s_undo_of_odmietnuty_tou_istou_strazou() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _cat, owner, _tok) = book_with_category(&app, &shared, "wi422-b", "EUR").await;

    let err = rest_accounts::submit_core(
        &shared,
        &limits(),
        &owner,
        &book_id,
        "plan_delete",
        json!({
            "plan_id": "22222222-2222-4222-8222-222222222222",
            "undo_of": "42200000-0000-4000-8000-000000000003",
        }),
        None,
        "42200000-0000-4000-8000-000000000004",
    )
    .expect_err("REST musí odmietnuť `undo_of` nad `plan_delete`");
    let reason = format!("{err:?}");
    assert!(
        reason.contains("import_undo_rest_unsupported"),
        "odmietnutie neobsahuje `import_undo_rest_unsupported`: {reason}"
    );
    // odmietnutie je skôr než `gate_op`, takže v logu ani projekcii nič nie je
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_applied_op WHERE op_id = ?1",
            &[&"42200000-0000-4000-8000-000000000004"],
        ),
        0,
        "odmietnutá operácia nesmie mať marker"
    );
}

/// **AC 3 (kontrola, že stráž nie je zámok):** legálne ručné mazanie rozpočtu
/// — `budget_delete` **bez** `undo_of` — musí naďalej prejsť. Karta 422 nesmie
/// opraviť dieru tak, že zavrie dvierka.
#[tokio::test]
async fn wi422_kontrola_budget_delete_bez_undo_of_na_rest_prejde_dalej() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, category_id, owner, _tok) =
        book_with_category(&app, &shared, "wi422-c", "EUR").await;

    rest_accounts::submit_core(
        &shared,
        &limits(),
        &owner,
        &book_id,
        "budget_set",
        budget_data("33333333-3333-4333-8333-333333333333", &category_id, "80.00", "EUR"),
        None,
        "42200000-0000-4000-8000-000000000005",
    )
    .unwrap();

    let del = rest_accounts::submit_core(
        &shared,
        &limits(),
        &owner,
        &book_id,
        "budget_delete",
        json!({"budget_id": "33333333-3333-4333-8333-333333333333"}),
        None,
        "42200000-0000-4000-8000-000000000006",
    )
    .expect("ručné mazanie rozpočtu bez `undo_of` musí prejsť");
    assert!(del["record_hash"].is_string(), "ack nesie record_hash");
}

/// **AC 4 (stráž je jedno pravidlo, nie dve):** test menuje to, čo by sa pokazilo,
/// keby niekto vrátil starú inline kópiu pre WS a ponechal REST bez nej —
/// obidva kanály musia vrátiť **ten istý** dôvod líšiaci sa len kanálom.
///
/// WS polovicu meria `finance_wi90_transfer.rs::wi422_ws_*`; tu meriame REST
/// a tvrdíme, že kód nesie `rest`, nie `ws` — lebo klient sa má rozhodovať
/// podľa kódu (D-127) a mätúci kód `..._ws_unsupported` na REST odpovedi by
/// klamal o kanáli.
#[tokio::test]
async fn wi422_rest_kod_lisi_kanal_a_nepouziva_ws_meno() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _cat, owner, _tok) = book_with_category(&app, &shared, "wi422-d", "EUR").await;

    let err = rest_accounts::submit_core(
        &shared,
        &limits(),
        &owner,
        &book_id,
        "budget_delete",
        json!({
            "budget_id": "44444444-4444-4444-8444-444444444444",
            "undo_of": "42200000-0000-4000-8000-000000000007",
        }),
        None,
        "42200000-0000-4000-8000-000000000008",
    )
    .expect_err("REST musí odmietnuť `undo_of`");
    let reason = format!("{err:?}");
    assert!(
        reason.contains("import_undo_rest_unsupported"),
        "čakal som kanálový kód `rest`: {reason}"
    );
    assert!(
        !reason.contains("import_undo_ws_unsupported"),
        "REST chyba nesmie tvrdiť, že prišla cez WS: {reason}"
    );
}
