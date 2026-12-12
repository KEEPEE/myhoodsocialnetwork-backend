#![cfg(feature = "module-finance")]
//! **F18d rez 2 (MYHSN-79):** REST vrstva pre transakcie so splitmi.
//!
//! Rez 1 (`finance_f18d_splits.rs`) dokázal doménu a perzistenciu cez WS.
//! Tento súbor dokazuje **REST**: `POST …/transactions` so `splits`,
//! `GET …/transactions/{t}` vrátia transakciu **vrátane riadkov splitu**,
//! `PUT` s nahradením/zrušením splitov, a chybové kódy mapované na HTTP.
//!
//! Kontrakt, ktorý stráži (D-68/D-75/D-43):
//! - vstup `amount` je reťazec; **hlavná suma** musí mať po `!51` (D-75)
//!   presne `currency_scale` desatinných miest — viac aj menej = 400
//!   `amount_format` (brána volá kanonickú kontrolu PRED rozsahovou),
//! - `splits[].amount` kanonickú kontrolu **neprechádza** — D-75 stráži len
//!   kľúč `amount`. Riadok splitu: viac miest = 400 `currency_scale`
//!   (`amount_to_minor`), i64 pretečenie = 422 `rejected` (generickej obálky).
//!   Zjednotenie oboch smerov aj pre split by bola zmena kontraktu — čaká na
//!   rozhodnutie riaditeľa (OTÁZKA 716); testy pinujú skutočnosť, nie želanie,
//! - výstup `*_minor` je **reťazec**, nikdy JSON číslo (D-68),
//! - zámok výpisu zamyká minulosť **vrátane dňa** (D-43/D-56) a split
//!   zdedí zámok aj `expected_version` bez vlastných stráží,
//! - súčet riadkov sa musí rovnať sume (`split_sum_mismatch`),
//! - `category_id` XOR split (`category_and_split`).
//!
//! Prečo REST a nie WS: uzol je pracovné rozhranie karty (pozri úvod
//! `rest_accounts.rs`) a D-37 — validácia je jedna a tá istá. Test teda
//! **neodosiela vlastný validátor**: tvary odmieta `parse_op`, stavy `gate`,
//! a REST len mapuje dôvod na `(HTTP, kód)`.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use node::api::SharedStore;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (vzor `finance_f18c_accounts.rs`, integračné testy zdieľajú crate)

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-f18d-r2-test-media")),
        node::calls::CallsState::off(shared.clone()),
        &node::cors::HttpConfig::default(),
        std::sync::Arc::new(node::roles::AuthConfig::default()),
        node::modules::ModulesConfig::default(),
        std::sync::Arc::new(node::caps::CreateGate::new(node::caps::ChannelsConfig::default())),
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
    (acc.id, to_hex_local(&token))
}

fn to_hex_local(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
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
        serde_json::from_slice(&bytes).unwrap_or_else(|e| panic!("nie JSON pre {method} {path}: {e}"))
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

/// Založ knihu RESTom; vráti `(book_id, owner_token)`.
async fn book(app: &axum::Router, shared: &SharedStore, name: &str) -> (String, String) {
    let seed = seed_for(&format!("book-{name}"));
    let (_owner_id, token) = make_session(shared, &format!("owner-{name}"), &[&seed]);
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
    )
}

/// Vytvor účet (checking, EUR) a vráti jeho id.
async fn account(app: &axum::Router, book_id: &str, token: &str, name: &str) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(token),
        Some(json!({"name": name, "type": "checking", "currency": "EUR"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "účet: {resp}");
    resp["account_id"].as_str().unwrap().to_string()
}

fn is_uuid_v4(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() == 36
        && bytes[8] == b'-'
        && bytes[13] == b'-'
        && bytes[18] == b'-'
        && bytes[23] == b'-'
        && s[14..15] == *"4"
        && s.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

// ---------------------------------------------------------------------------
// 1) round trip: create so splitmi → detail vrátia splity (D-68: minor units
//    ako reťazce, poradie podľa seq, id generuje uzol)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rest_split_create_a_detail_round_trip() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "Split RT").await;
    let acc = account(&app, &book_id, &token, "Domy").await;

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({
            "account_id": acc,
            "date": "2026-03-10",
            "amount": "10.00",
            "note": "nákup",
            "splits": [
                {"amount": "6.00", "note": "jedlo"},
                {"amount": "4.00", "category_id": null, "note": "doprava"}
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create: {resp}");
    let tx = resp["tx_id"].as_str().expect("tx_id").to_string();

    let (status, detail) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions/{tx}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "detail: {detail}");
    assert_eq!(detail["tx_id"], json!(tx));
    assert_eq!(detail["amount_minor"], json!("1000"));
    assert!(
        detail["amount_minor"].is_string(),
        "D-68: suma transakcie musí byť reťazec minor units, uzol vrátil {}",
        detail["amount_minor"]
    );
    let splits = detail["splits"].as_array().expect("splits je pole");
    assert_eq!(splits.len(), 2, "dva riadky: {detail}");
    assert_eq!(splits[0]["seq"], json!(1));
    assert_eq!(splits[1]["seq"], json!(2));
    assert_eq!(splits[0]["amount_minor"], json!("600"));
    assert_eq!(splits[1]["amount_minor"], json!("400"));
    for row in splits {
        assert!(
            row["amount_minor"].is_string(),
            "D-68: suma riadka splitu musí byť reťazec, uzol vrátil {row}"
        );
        assert!(
            is_uuid_v4(row["split_id"].as_str().unwrap_or_default()),
            "uzol doplnil split_id ako UUID v4: {row}"
        );
    }
    assert_eq!(splits[0]["note"], json!("jedlo"));
    assert_eq!(splits[1]["note"], json!("doprava"));

    // zoznam úmyselne NENESIE splity — kontrakt, nie zabudnutie (N+1 čítanie
    // by rozstrelilo keyset stránkovanie; detail je miesto pre split)
    let (status, list) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "list: {list}");
    assert_eq!(list["items"][0].get("splits"), None, "list nesmie niesť splits");
}

// ---------------------------------------------------------------------------
// 2) suma s VIAC desatinnými miestami než škála → 400
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rest_split_amount_more_decimals_400() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "Split Dec+").await;
    let acc = account(&app, &book_id, &token, "Domy").await;

    // **D-75 (po mergni !51):** hlavnej sume stačí viac miest → 400
    // `amount_format`, lebo brána volá `check_amount_canonical` PRED
    // rozsahovým `check_amount_scale` (dôkaz mutáciou M5 v !51).
    for amount in ["10.000", "10.005"] {
        let (status, resp) = call(
            &app,
            Method::POST,
            &format!("/m/finance/books/{book_id}/transactions"),
            Some(&token),
            Some(json!({
                "account_id": acc,
                "date": "2026-03-10",
                "amount": amount,
                "splits": [{"amount": "6.00"}, {"amount": "4.00"}]
            })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{amount}: {resp}");
        assert_eq!(resp["code"], json!("amount_format"), "{amount}: {resp}");
    }
    // Riadok splitu s viac miestami: **kanonickú kontrolu neprechádza**
    // (`check_amount_canonical` sedí len na kľúči `amount`), takže ho odmieta
    // až `amount_to_minor` kódom `currency_scale`. Pinvujeme skutočnosť:
    // zjednotenie na `amount_format` by zmenilo kontrakt splitu a čaká na
    // rozhodnutie riaditeľa (OTÁZKA 716).
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({
            "account_id": acc,
            "date": "2026-03-10",
            "amount": "10.00",
            "splits": [{"amount": "6.000"}, {"amount": "4.00"}]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "row: {resp}");
    assert_eq!(resp["code"], json!("currency_scale"), "row: {resp}");
}

// ---------------------------------------------------------------------------
// 3) suma s MENIE desatinnými miestami → 400 `amount_format`
//    (dôraz: staré správanie „menej miest = doplniť nulami“ D-75 ZÁMERNE
//    zrušil — presne to bola tichá stonásobná jednotková chyba z FE !41,
//    preto sa test volal `..._current_behavior`; po mergni !51 pinuje
//    novú zmluvu a preto sa volá `..._400`.)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rest_split_amount_fewer_decimals_400() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "Split Dec-").await;
    let acc = account(&app, &book_id, &token, "Domy").await;

    // **D-75 (po mergni !51):** „10“ pri škále 2 nie je kanonický tvar
    // (presne 2 miesta) → 400 `amount_format`. Riadky splitov sa
    // nevyhodnocujú — hlavnej sume brána padne prvá.
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({
            "account_id": acc,
            "date": "2026-03-10",
            "amount": "10",
            "splits": [{"amount": "6"}, {"amount": "4"}]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "400 amount_format: {resp}");
    assert_eq!(resp["code"], json!("amount_format"), "{resp}");
    // keby niekto vrátil „doplnenie nulami“, suma by znova znamenala 10,00 €
    // namiesto odmietnutia — tichá stonásobná chyba, ktorú D-75 uzavrel
}

// ---------------------------------------------------------------------------
// 4) split bez účetného uzatvorenia → 400 split_sum_mismatch
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rest_split_sum_mismatch_400_with_code() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "Split Sum").await;
    let acc = account(&app, &book_id, &token, "Domy").await;

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({
            "account_id": acc,
            "date": "2026-03-10",
            "amount": "10.00",
            "splits": [{"amount": "6.00"}, {"amount": "3.00"}]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{resp}");
    assert_eq!(resp["code"], json!("split_sum_mismatch"), "{resp}");

    // ani o cent: 9.99 + 0.01 chýba — mince sa nerovnajú „približne“
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({
            "account_id": acc,
            "date": "2026-03-10",
            "amount": "10.00",
            "splits": [{"amount": "9.99"}, {"amount": "0.00"}]
        })),
    )
    .await;
    // nula má prednosť pred súčtom — pravidlo REZ 1 (šum v dátach)
    assert_eq!(status, StatusCode::BAD_REQUEST, "{resp}");
    assert_eq!(resp["code"], json!("split_row_zero"), "{resp}");

    // jeden riadok nie je split
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({
            "account_id": acc,
            "date": "2026-03-10",
            "amount": "10.00",
            "splits": [{"amount": "10.00"}]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{resp}");
    assert_eq!(resp["code"], json!("split_too_few"), "{resp}");
}

// ---------------------------------------------------------------------------
// 5) zámok výpisu: minulosť VRÁTANE dňa zámku (D-43/D-56); split dedí zámok
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rest_split_statement_locked_including_lock_day() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "Split Lock").await;
    let acc = account(&app, &book_id, &token, "Domy").await;

    // uzamknúť výpis od 2026-02-01 vrátane
    let (status, acct) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/accounts/{acc}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{acct}");
    let version = acct["version"].as_i64().unwrap();
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/accounts/{acc}"),
        Some(&token),
        Some(json!({"lock_from": "2026-02-01", "expected_version": version})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "lock: {resp}");

    // deň zámku = zamknutý vrátane
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({
            "account_id": acc,
            "date": "2026-02-01",
            "amount": "10.00",
            "splits": [{"amount": "6.00"}, {"amount": "4.00"}]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "deň zámku: {resp}");
    assert_eq!(resp["code"], json!("statement_locked"), "deň zámku: {resp}");

    // deň PO zámku musí prejsť — keby niekto obrátil smer porovnania,
    // zamkol by budúcnosť a tento zápis by padol
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({
            "account_id": acc,
            "date": "2026-02-02",
            "amount": "10.00",
            "splits": [{"amount": "6.00"}, {"amount": "4.00"}]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "deň po zámku: {resp}");
}

// ---------------------------------------------------------------------------
// 6) optimistická kontrola expected_version (409 pri nezhode)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rest_split_expected_version_conflict() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "Split Ver").await;
    let acc = account(&app, &book_id, &token, "Domy").await;

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({
            "account_id": acc,
            "date": "2026-03-10",
            "amount": "10.00",
            "splits": [{"amount": "6.00"}, {"amount": "4.00"}]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{resp}");
    let tx = resp["tx_id"].as_str().unwrap().to_string();

    // zlá verzia: klient videl 1, medzitým je 1 — pošle 999, musí dostať 409
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/transactions/{tx}"),
        Some(&token),
        Some(json!({
            "expected_version": 999,
            "splits": [{"amount": "7.00"}, {"amount": "3.00"}]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "verzia 999: {resp}");
    assert_eq!(resp["code"], json!("expected_version"), "verzia 999: {resp}");

    // správna verzia: nahradenie riadkov prejde
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/transactions/{tx}"),
        Some(&token),
        Some(json!({
            "expected_version": 1,
            "splits": [{"amount": "7.00"}, {"amount": "3.00"}]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "verzia 1: {resp}");

    let (_status, detail) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions/{tx}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(detail["splits"][0]["amount_minor"], json!("700"), "{detail}");
    assert_eq!(detail["splits"][1]["amount_minor"], json!("300"), "{detail}");
    assert_eq!(detail["version"], json!(2), "zápis zvýšil verziu");
}

// ---------------------------------------------------------------------------
// 7) `splits: []` = zrušenie rozdelenia; zmena sumy bez riadkov strážia
//    uzatvorenie voči **uloženým** riadkom
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rest_split_clear_and_amount_change_rechecks_stored_rows() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "Split Clear").await;
    let acc = account(&app, &book_id, &token, "Domy").await;

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({
            "account_id": acc,
            "date": "2026-03-10",
            "amount": "10.00",
            "splits": [{"amount": "6.00"}, {"amount": "4.00"}]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{resp}");
    let tx = resp["tx_id"].as_str().unwrap().to_string();

    // zmena sumy bez nových riadkov: uložené 6+4 už neuzatvárajú 12.00 → 400
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/transactions/{tx}"),
        Some(&token),
        Some(json!({"amount": "12.00", "expected_version": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "sum 12: {resp}");
    assert_eq!(resp["code"], json!("split_sum_mismatch"), "sum 12: {resp}");

    // zrušenie rozdelenia prázdnym poľom → transakcia ostáva bez splitov
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/transactions/{tx}"),
        Some(&token),
        Some(json!({"amount": "12.00", "splits": [], "expected_version": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "clear: {resp}");

    let (_status, detail) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions/{tx}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(detail["amount_minor"], json!("1200"), "{detail}");
    assert_eq!(detail["splits"].as_array().expect("splits").len(), 0, "{detail}");
}

/// `splits: null` **nie je** zrušenie rozdelenia. Prázdne pole `[]` je signál
/// „zruš“; explicitný `null` je to isté, ako pole vôbec neposlať — nerob so
/// splitmi nič. Rozdiel je len v tom, že kľúč je v tele prítomný.
///
/// Test pinuje hranicu, ktorú by FE mohol pomýliť: klient pošle `null` v
/// domnení, že vymaže rozdelenie, a dostane tichú operáciu bez zmeny. Pri
/// peniazoch sa tichá nezhoda neodpúšťa, preto je kontrast s `[]` v jednom
/// teste — aby sa nedal prečítať ako „obojie robí to isté“.
#[tokio::test]
async fn rest_split_null_is_not_a_cancel() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "Split null").await;
    let acc = account(&app, &book_id, &token, "Domy").await;

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({
            "account_id": acc,
            "date": "2026-03-10",
            "amount": "10.00",
            "splits": [{"amount": "6.00"}, {"amount": "4.00"}]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{resp}");
    let tx = resp["tx_id"].as_str().unwrap().to_string();

    // explicitný null = „nerob so splitmi nič“; sumu nechávame 10.00, aby
    // uzatvorenie sedelo aj bez nových riadkov (6.00 + 4.00 = 10.00)
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/transactions/{tx}"),
        Some(&token),
        Some(json!({"amount": "10.00", "splits": null, "expected_version": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "null: {resp}");

    let (_status, detail) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions/{tx}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(
        detail["splits"].as_array().expect("splits").len(),
        2,
        "`splits: null` nesmie zrušiť rozdelenie: {detail}"
    );
    let version = detail["version"].as_i64().expect("version");

    // kontrast: prázdne pole rozdelenie zruší
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/transactions/{tx}"),
        Some(&token),
        Some(json!({"splits": [], "expected_version": version})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "clear: {resp}");

    let (_status, detail) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions/{tx}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(
        detail["splits"].as_array().expect("splits").len(),
        0,
        "`splits: []` musí zrušiť rozdelenie: {detail}"
    );
}

// ---------------------------------------------------------------------------
// 8) kategoria XOR split; duplicitný split_id
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rest_split_category_xor_and_duplicate_id() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "Split Xor").await;
    let acc = account(&app, &book_id, &token, "Domy").await;

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({
            "account_id": acc,
            "date": "2026-03-10",
            "amount": "10.00",
            "category_id": "550e8400-e29b-41d4-a716-446655440000",
            "splits": [{"amount": "6.00"}, {"amount": "4.00"}]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{resp}");
    assert_eq!(resp["code"], json!("category_and_split"), "{resp}");

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({
            "account_id": acc,
            "date": "2026-03-10",
            "amount": "10.00",
            "splits": [
                {"split_id": "550e8400-e29b-41d4-a716-446655440000", "amount": "6.00"},
                {"split_id": "550e8400-e29b-41d4-a716-446655440000", "amount": "4.00"}
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "duplicitný id: {resp}");
    assert_eq!(resp["code"], json!("split_id_duplicate"), "duplicitný id: {resp}");
}

// ---------------------------------------------------------------------------
// 9) GET na neexistujúcu transakciu → 404 txn_not_found (s kódom, nie 500)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rest_get_txn_not_found_404_with_code() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "Split 404").await;
    let (status, resp) = call(
        &app,
        Method::GET,
        "/m/finance/books/550e8400-e29b-41d4-a716-446655440000/transactions/550e8400-e29b-41d4-a716-446655440001",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{resp}");
    assert_eq!(resp["code"], json!("book_not_found"), "cudzia kniha: {resp}");

    let (status, resp) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions/550e8400-e29b-41d4-a716-446655440001"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{resp}");
    assert_eq!(resp["code"], json!("txn_not_found"), "{resp}");
}

// ---------------------------------------------------------------------------
// 10) Diera A (review !51): i64 hranica — kanonický tvar ju **pustí** a
//     odmietne až rozsahová stráž. Test pinuje súčasný kód + status pre
//     hlavnú sumu aj `splits[].amount`; či má byť kód `amount_format`,
//     rozhoduje riaditeľ (OTÁZKA 716) — kontrakt tu ** nemením **.
//
//     Dva rôzne kódy nie sú náhoda, ale dôsledok dvoch strážcov:
//     - hlavná suma: `check_amount_canonical` (2 miesta sedajú → prepustí)
//       → `check_amount_scale` (rozsah i64) → 400 `currency_scale`,
//     - riadok splitu: kanonická kontrola na ňom **nebeží** (D-75 ju viaže
//       len na kľúč `amount`) → `amount_to_minor` → dôvod bez hlavičky v
//       `REJECT_CODES` → 422 `rejected`.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rest_amount_i64_overflow_pinned_codes() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "Split i64").await;
    let acc = account(&app, &book_id, &token, "Domy").await;

    // i64::MAX v minor units je 9 223 372 036 854 775 807 → pri škále 2 je
    // hranica „92233720368547758.07“; o cent vyššie už je mimo rozsah.
    // Hranica SAMOTNÁ musí prejsť — inak by stráž bola o cent skôr.
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({
            "account_id": acc,
            "date": "2026-03-10",
            "amount": "92233720368547758.07"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "hranica i64: {resp}");

    // (a) hlavná suma o cent nad hranicou → 400 `currency_scale`
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({
            "account_id": acc,
            "date": "2026-03-10",
            "amount": "92233720368547758.08"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "hlavná suma: {resp}");
    assert_eq!(resp["code"], json!("currency_scale"), "hlavná suma: {resp}");

    // (b) riadok splitu nad hranicou — hlavná suma je v poriadku, takže
    //     zlyhá až prevod riadka → 422 `rejected` (generická obálka)
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({
            "account_id": acc,
            "date": "2026-03-10",
            "amount": "10.00",
            "splits": [{"amount": "92233720368547758.08"}, {"amount": "4.00"}]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "riadok splitu: {resp}");
    assert_eq!(resp["code"], json!("rejected"), "riadok splitu: {resp}");
}

// ---------------------------------------------------------------------------
// 11) Diera B (review !51): záporná a nulová hodnota mimo `invalid[]`.
//     `-2.50` a `0.00` sú kanonické (fixtúry `valid[]`), ale `-1000` a `0`
//     logika odmieta — bez zmluvného záznamu. Test pinuje kód + status.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rest_amount_negative_zero_canonical_400() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "Split Neg+0").await;
    let acc = account(&app, &book_id, &token, "Domy").await;

    // kanonické tvary `-2.50` a `0.00` MUSÍ prejsť (dôraz: odmietnutie
    // nesmie zasiahnuť ani zápornú, ani nulovú sumu samu o sebe)
    for amount in ["-2.50", "0.00"] {
        let (status, resp) = call(
            &app,
            Method::POST,
            &format!("/m/finance/books/{book_id}/transactions"),
            Some(&token),
            Some(json!({"account_id": acc, "date": "2026-03-10", "amount": amount})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{amount}: {resp}");
    }

    // nekanonické `-1000` a `0` (nula desatinných miest pri škále 2) →
    // 400 `amount_format`; zmluva ich zatiaľ neobsahuje (díra B)
    for amount in ["-1000", "0"] {
        let (status, resp) = call(
            &app,
            Method::POST,
            &format!("/m/finance/books/{book_id}/transactions"),
            Some(&token),
            Some(json!({"account_id": acc, "date": "2026-03-10", "amount": amount})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{amount}: {resp}");
        assert_eq!(resp["code"], json!("amount_format"), "{amount}: {resp}");
    }
}

// ---------------------------------------------------------------------------
// 12) Diera C (review !51): `currency_scale ≠ 2` kryté v unit testoch
//     (JPY scale 0, BHD scale 3), ale REST vrstva nie. JPY účet: `10` je
//     kanonické, `10.0` je 400; riadok splitu so zlomkom najmenšej jednotky
//     odmieta `amount_to_minor` (kanonická kontrola na splite nebeží).
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rest_jpy_scale_zero_canonical() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "Split JPY").await;

    // JPY účet (ISO škála 0) — helper `account()` kóruje EUR, tu volám REST
    // priamo, lebo práve škála meny je predmetom testu
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(&token),
        Some(json!({"name": "Tokio", "type": "checking", "currency": "JPY"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "účet JPY: {resp}");
    let acc = resp["account_id"].as_str().unwrap().to_string();

    // `10` je pre JPY kanonické (žiadna desatinná časť) → 201, minor = 10
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({
            "account_id": acc,
            "date": "2026-03-10",
            "amount": "10",
            "splits": [{"amount": "6"}, {"amount": "4"}]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "JPY 10: {resp}");
    let tx = resp["tx_id"].as_str().unwrap().to_string();
    let (_status, detail) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions/{tx}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(detail["amount_minor"], json!("10"), "JPY: minor = major: {detail}");
    assert_eq!(detail["splits"][0]["amount_minor"], json!("6"), "{detail}");

    // `10.0` je pre JPY 400 `amount_format` — desatinná časť pri škále 0
    // neexistuje (zlomok najmenšej jednotky)
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({"account_id": acc, "date": "2026-03-11", "amount": "10.0"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "JPY 10.0: {resp}");
    assert_eq!(resp["code"], json!("amount_format"), "JPY 10.0: {resp}");

    // riadok splitu so zlomkom: `6.0` pri škále 0 → 400 `currency_scale`
    // (kanonická kontrola split nepokrýva, abeceda chýb je iná než pri hlavnej
    // sume — presne to díra C opisuje)
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({
            "account_id": acc,
            "date": "2026-03-12",
            "amount": "10",
            "splits": [{"amount": "6.0"}, {"amount": "4"}]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "JPY split 6.0: {resp}");
    assert_eq!(resp["code"], json!("currency_scale"), "JPY split 6.0: {resp}");
}

// ---------------------------------------------------------------------------
// 13) Diera A/C (vedľajší dôkaz): asymetria kanonickej kontroly. Hlavnej
//     sume D-75 odmieta menej miest (test 3), ale riadku splitu **stále
//     prechádza** a dopĺňa sa na nuly — presne tá tichá semantika, ktorú
//     D-75 pre hlavnú sumu uzavrel. Test pinuje súčasný stav, aby bola
//     asymetria merateľná v rozhodnutí riaditeľa (OTÁZKA 716); NEMENÍ
//     kontrakt. Ak riaditeľ zjednotí oba smery, tento test sa prepíše na
//     400 `amount_format`.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rest_split_fewer_decimals_still_padded_asymmetry() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "Split Asym").await;
    let acc = account(&app, &book_id, &token, "Domy").await;

    // hlavnej sume "10" padne 400 (test 3) — tej istej knihe však split
    // riadky "6"/"4" prechádzajú a uzol z nich urobí 600/400 minor units
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({
            "account_id": acc,
            "date": "2026-03-10",
            "amount": "10.00",
            "splits": [{"amount": "6"}, {"amount": "4"}]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "asymetria: {resp}");
    let tx = resp["tx_id"].as_str().unwrap().to_string();
    let (_status, detail) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions/{tx}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(detail["amount_minor"], json!("1000"), "{detail}");
    assert_eq!(detail["splits"][0]["amount_minor"], json!("600"), "doplnenie nulami na splite: {detail}");
    assert_eq!(detail["splits"][1]["amount_minor"], json!("400"), "{detail}");
}

// ---------------------------------------------------------------------------
// D-69 — response fixtures (BE je zdroj pravdy; FE má vendorovanú kópiu)
// ---------------------------------------------------------------------------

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

fn normalize_json(v: &Value, ids: &[(&str, &str)]) -> Value {
    let s = serde_json::to_string_pretty(v).expect("serializacia");
    let mut s = s;
    for (real, alias) in ids {
        s = s.replace(real, alias);
    }
    serde_json::from_str(&s).expect("normalizovany json je platny")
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
    assert_eq!(old, want, "kontrakt {} sa líši od fixtureu (ak je zmena zámer, prepíš fixtures a zosynchronizuj FE kópiu)", name);
}

#[tokio::test]
async fn kontraktove_fixtures_d69_rez2() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "Split Fixtures").await;
    let acc = account(&app, &book_id, &token, "Kontrtný účet").await;

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({
            "account_id": acc,
            "date": "2026-03-10",
            "amount": "10.00",
            "note": "nákup",
            "splits": [
                {"amount": "6.00", "note": "jedlo"},
                {"amount": "4.00", "note": "doprava"}
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{resp}");
    let tx = resp["tx_id"].as_str().unwrap().to_string();

    // WI 115: fixture detailu nesie aj `tags` — dva štítky, pripnuté
    // poriadne, aby kontrakt dokazoval tvar poľa (zoradené podľa mena).
    let mut tag_ids: Vec<String> = Vec::new();
    for name in ["dovoz", "osobné"] {
        let (s, r) = call(
            &app,
            Method::POST,
            &format!("/m/finance/books/{book_id}/tags"),
            Some(&token),
            Some(json!({"name": name})),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "štítok {name}: {r}");
        let tid = r["tag_id"].as_str().unwrap().to_string();
        let (s2, r2) = call(
            &app,
            Method::POST,
            &format!("/m/finance/books/{book_id}/transactions/{tx}/tags"),
            Some(&token),
            Some(json!({"tag_id": tid})),
        )
        .await;
        assert_eq!(s2, StatusCode::CREATED, "pripojenie {name}: {r2}");
        tag_ids.push(tid);
    }

    let (status, detail) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions/{tx}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    let split_ids: Vec<String> = detail["splits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["split_id"].as_str().unwrap().to_string())
        .collect();
    let mut ids: Vec<(String, String)> = vec![
        (book_id.clone(), "<book_id>".into()),
        (acc.clone(), "<account_id>".into()),
        (tx.clone(), "<tx_id>".into()),
    ];
    for (i, sid) in split_ids.iter().enumerate() {
        ids.push((sid.clone(), format!("<split_id_{}>", i + 1)));
    }
    let refs: Vec<(&str, &str)> = ids.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    write_or_compare("transaction_detail.json", &normalize_json(&detail, &refs));

    let (status, err) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions/550e8400-e29b-41d4-a716-446655440001"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{err}");
    write_or_compare("error_txn_not_found.json", &err);

    // D-69: aj nové chybové odpovede z D-75 cesty musia mať fixture —
    // FE mapuje `(HTTP, kód)` a bez záznamu by sťahoval neoverený súbor.
    // (1) 400 `amount_format` — nekanonický tvar hlavnej sumy (D-75)
    let (status, err) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({"account_id": acc, "date": "2026-03-10", "amount": "10"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    write_or_compare("error_amount_format.json", &err);

    // (2) 400 `currency_scale` — rozsahová stráž i64 (díra A, pinované)
    let (status, err) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({"account_id": acc, "date": "2026-03-10", "amount": "92233720368547758.08"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    write_or_compare("error_currency_scale.json", &err);

    // (3) 422 `rejected` — i64 pretečenie riadka splitu: dôvod nemá hlavičku
    //     v `REJECT_CODES`, preto generická obálka. Pinuje SÚČASNÝ stav;
    //     či sa má stať kódovanou 400, rozhoduje riaditeľ (OTÁZKA 716).
    let (status, err) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({
            "account_id": acc,
            "date": "2026-03-10",
            "amount": "10.00",
            "splits": [{"amount": "92233720368547758.08"}, {"amount": "4.00"}]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    write_or_compare("error_rejected_split_overflow.json", &err);
}

// ---------------------------------------------------------------------------
// WI 116 (D-75): transakcia nesie `currency_scale` účtu — FE si mierku
// nesmie hádať z mapy účtov (list má limit 500). JPY scale 0 je dôkaz,
// že hodnotu nemožno odvodiť od EUR-štandardu.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn transakcia_nesie_currency_scale_uctu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "Scale na drôte").await;
    let (s, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(&token),
        Some(json!({"name": "Tuzemský vklad", "type": "checking", "currency": "JPY"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "účet JPY: {resp}");
    let acc = resp["account_id"].as_str().unwrap().to_string();

    let (s, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({"account_id": acc, "date": "2026-05-01", "amount": "1000"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "txn: {resp}");
    let tx = resp["tx_id"].as_str().unwrap().to_string();

    let (s, detail) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions/{tx}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{detail}");
    assert_eq!(detail["currency_scale"], json!(0), "JPY scale 0 v detailu: {detail}");
    assert_eq!(detail["amount_minor"], json!("1000"), "{detail}");

    let (s, list) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{list}");
    let item = &list["items"][0];
    assert_eq!(item["currency_scale"], json!(0), "scale aj v liste: {list}");
}
