#![cfg(feature = "module-finance")]
//! **F20.2 rez 2 (WI 267):** vydavky — write path. Migrácia na slote 18
//! (DDL karty sa menuje V19, D-153), operácie
//! `expense_create`/`expense_update`/`expense_approve`, REST
//! `GET|POST /m/finance/books/{b}/expenses`, `GET|PUT …/{id}`,
//! `POST …/{id}/approve`.
//!
//! Karta: výdavok je **žiadanka**, nie pohyb peňazí — kým nie je schválený,
//! v `fin_transaction` nie je nič. Schválenie ho mení na pohyb **tou istou
//! write-cestou** ako iné transakcie (`apply_txn_create` cez op-log, žiadny
//! direct INSERT), `tx_id` je deterministický digest ID výdavku. Status je
//! **cache odvodená z rozhodnutí** — brána nikdy neverí stĺpcu. Peniaze sú
//! **i64 minor units** (D-35), na drôte reťazec (D-68).
//!
//! Čo tento súbor dokazuje (mená testov sú **verbatim** zo karty):
//! - samoschválenie je zakázané a hlasné (403 `expense_self_approval_forbidden`) —
//!   SQLite to nedokáže viazať, stráži to výhradne brána;
//! - prah a počet schvaľovateľov čítame z `fin_setting`
//!   (`expense_approval.required_over` / `expense_approval.required_approvers`,
//!   default 2), neplatná hodnota je 409 `expense_policy_invalid` — nikdy
//!   tichý default (D-64);
//! - **jedno zamietnutie znamená zamietnutý celý výdavok** (one-rejection-wins);
//! - status sa prepne až po `required_approvers` a **odvodzuje sa z
//!   rozhodnutí** — tamper do stĺpca `status` brána prepíše deriváciou;
//! - druhé rozhodnutie toho istého schvaľovateľa je 409
//!   `expense_duplicate_approver` (PK tabuľky je poistka, brána hlásne skôr);
//! - `expense_update` bez `expected_version` je 409 `expense_version_conflict`
//!   (absencia aj nezhoda ten istý kód — karta);
//! - schválený výdavok vytvorí `fin_transaction` **cez op-log** a
//!   deterministicky (rebuild z logu = ten istý `tx_id`, jeden riadok);
//! - záporný/nulový `amount_minor` je 400 `expense_amount_positive`;
//! - ladder a piny: `FIN_SCHEMA_VERSION == 19`, `FIN_PROJECTION_VERSION == 14`,
//!   migrácie sú súvislé `1..=19`, `OP_TYPES` má 44 typov, tabuľky sú STRICT
//!   s počtom stĺpcov podľa karty a parciálne indexy nesú `WHERE trashed_on
//!   IS NULL`;
//! - REST fail-closed: nečlen číta → 404 `book_not_found`, nečlen píše → 403
//!   `not_manager` — nikdy 400/422 pre členstvo (karta).
//!
//! Vzor harnessu: `finance_wi262_invoices.rs` — pomôcky sú zámerne identické.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::modules::Module;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi262_invoices.rs`) --------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi267-test-media")),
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

/// Deterministické semeno z názvu — inak si dvaja užívatelia založia ten
/// istý device kľúč a `attest_device_key` spadne na `DeviceKeyTaken`.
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

/// `(book_id, owner_token, owner_hex)` — Vlastník knihy. `template: empty`:
/// výdavok **nepotrebuje účet** (je to žiadanka; účet až pri schválení).
async fn book(app: &axum::Router, shared: &SharedStore, name: &str) -> (String, String, String) {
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
        to_hex(&owner_id),
    )
}

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, p, |r| r.get(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
}

/// Textový stĺpec, ktorý rozlíši **SQL NULL** od **žiadny riadok**.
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

// --- pomôcky pre vydavky ----------------------------------------------------

fn expenses_url(book_id: &str) -> String {
    format!("/m/finance/books/{book_id}/expenses")
}

/// Pridá člena menom a vráti jeho **token**. `role` v abecede API
/// (`manager | accountant | member | reader`).
async fn add_member(
    app: &axum::Router,
    shared: &SharedStore,
    owner_token: &str,
    book_id: &str,
    username: &str,
    role: &str,
) -> String {
    let seed = seed_for(&format!("member-{book_id}-{username}"));
    let (_id, token) = make_session(shared, username, &[&seed]);
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(owner_token),
        Some(json!({"account": username, "role": role})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "člen {username}: {resp}");
    token
}

/// Vytvorí účet RESTom a vráti jeho `account_id`. Schválený výdavok mieri na
/// **existujúci účet** — bez neho nie je vytvoriteľný pohyb.
async fn make_account(app: &axum::Router, token: &str, book_id: &str, name: &str) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(token),
        Some(json!({"name": name, "type": "checking", "currency": "EUR"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "účet {name}: {body}");
    body["account_id"].as_str().unwrap().to_string()
}

/// Nastavenie knihy **operáciou `book_setting_set`** (REST `PUT
/// /m/finance/books/{b}/book-settings`) — tou istou write-cestou, akou ju
/// píše Vlastník/Správca v produkcii.
///
/// **Prečo nie priamym SQL-om (WI 372, rozhodnutie riaditeľa #5799):**
/// rebuildový wipe mažie aj `fin_setting` a každú hodnotu ju obnovuje z
/// logu. Hodnota napísaná mimo logu by preto po `rebuild_projection`
/// zmizela — a to je správne správanie, lebo produkcia taký stav nevie
/// vytvoriť. Testy, ktoré rebuild volajú, preto píšu cez operáciu.
async fn set_setting(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    key: &str,
    value: &str,
) {
    let (status, resp) = call(
        app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/book-settings"),
        Some(token),
        Some(json!({"key": key, "value": value})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "book_setting_set {key}={value}: {resp}");
}

/// **Priamy zápis mimo logu** — len pre test, ktorý **zámerne** potrebuje
/// hodnotu, ktorú write-cesta odmietne (`book_setting_set` ju nepustí cez
/// validáciu a čítanie na ňu hlasuje `expense_policy_invalid`). Taký stav
/// v produkcii nevzniká; po rebuildu hodnota zmizne, preto sa tento kanál
/// **nesmie** kombinovať s `rebuild_projection`.
fn set_setting_raw(shared: &SharedStore, book_id: &str, key: &str, value: &str) {
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.module_conn()
        .execute(
            "INSERT INTO fin_setting (book_id, key, value) VALUES (?1, ?2, ?3) \
             ON CONFLICT(book_id, key) DO UPDATE SET value = excluded.value",
            rusqlite::params![book_id, key, value],
        )
        .unwrap();
}

/// **Tamper** so stĺpcom `status` — priamo do projekcie, mimo operácie.
/// Test tým dokazuje, že stĺpec je cache: brána aj derivácia ho prepočítajú
/// z rozhodnutí (karta: „gate recomputes, never trusts the column“).
fn tamper_status(shared: &SharedStore, book_id: &str, expense_id: &str, status: &str) {
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.module_conn()
        .execute(
            "UPDATE fin_expense SET status = ?3 WHERE book_id = ?1 AND expense_id = ?2",
            rusqlite::params![book_id, expense_id, status],
        )
        .unwrap();
}

/// Telo výdavku tak, ako ho posiela FE: `expense_id` ani `requester_id`
/// **bez** — uzol ich doplní (D-35: ID nesie operácia, nie klient).
fn expense_body(amount_minor: i64, purpose: &str) -> Value {
    json!({
        "amount_minor": amount_minor,
        "currency": "EUR",
        "purpose": purpose,
        "receipt_ref": "faktura-2026-001",
    })
}

async fn create_expense(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    body: Value,
) -> (StatusCode, Value) {
    call(app, Method::POST, &expenses_url(book_id), Some(token), Some(body)).await
}

async fn approve(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    expense_id: &str,
    body: Value,
) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/expenses/{expense_id}/approve"),
        Some(token),
        Some(body),
    )
    .await
}

async fn get_expense(app: &axum::Router, token: &str, book_id: &str, expense_id: &str) -> Value {
    let (status, body) = call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/expenses/{expense_id}"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "detail vydavku: {body}");
    body
}

/// Vytvorí výdavok a assertne 201 + `pending` + `version == 1`; vráti id.
async fn make_expense(app: &axum::Router, token: &str, book_id: &str, amount: i64) -> String {
    let (status, resp) = create_expense(app, token, book_id, expense_body(amount, "servis auta")).await;
    assert_eq!(status, StatusCode::CREATED, "vydavok: {resp}");
    assert_eq!(resp["expense"]["status"], "pending", "čerstvý výdavok je pending: {resp}");
    assert_eq!(resp["expense"]["version"], 1, "verzia začína na 1: {resp}");
    resp["expense_id"].as_str().unwrap().to_string()
}

// --- testy (mená verbatim z karty) -------------------------------------------

/// **Samoschválenie je zakázané a hlasné.** SQLite nedokáže viazať
/// `approver_id == requester_id` (hodnoty vznikajú až pri operácii), preto
/// to stráži **výhradne brána** — a musí to byť 403 s menovitým kódom, nie
/// tichý no-op. Zároveň dokazuje, že **cudzí** schvaľovateľ prejde: zákaz
/// nie je rozbitý schvaľovací proces.
#[tokio::test]
async fn wi267_schvalenie_vlastneho_vydavku_hlasny_expense_self_approval_forbidden() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner_token, owner_hex) = book(&app, &shared, "wi267-self").await;
    let mgr_token = add_member(&app, &shared, &owner_token, &book_id, "wi267-self-mgr", "manager").await;
    let account = make_account(&app, &owner_token, &book_id, "Pokladna").await;

    let id = make_expense(&app, &owner_token, &book_id, 2_500).await;

    // Vlastník = zadávateľ sa sám schváliť nesmie: 403 `expense_self_approval_forbidden`.
    let (status, resp) = approve(
        &app,
        &owner_token,
        &book_id,
        &id,
        json!({"decision": "approved", "account_id": account}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "samoschválenie musí byť 403: {resp}");
    assert_eq!(resp["code"], "expense_self_approval_forbidden", "hlasný kód: {resp}");

    // Schvaľovací proces ako taký funguje: cudzí správca prejde.
    let (status, resp) = approve(
        &app,
        &mgr_token,
        &book_id,
        &id,
        json!({"decision": "approved", "account_id": account}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "cudzí schvaľovateľ musí prejsť: {resp}");

    // `approver_id` sa nedeleguje na klienta: v `data` nie je a nesmie ísť
    // ani poslať (unknown_field) — schvaľovateľom je podpisovateľ operácie.
    let (status, resp) = approve(
        &app,
        &mgr_token,
        &book_id,
        &id,
        json!({"decision": "approved", "approver_id": owner_hex}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "approver_id v tele je neznámy kľúč: {resp}");
    assert_eq!(resp["code"], "unknown_field", "druhý kanál identity nesmie existovať: {resp}");
}

/// **Prah a počet schvaľovateľov z `fin_setting`.** Vydavok **nad** prahom
/// potrebuje `required_approvers`, vydavok na prahom alebo pod ním stačí
/// jedného (aspoň jedného — seoschválenie zakázané). Hranica je **strictly
/// greater**: výdavok presne na prahom prah ešte neprekročil.
#[tokio::test]
async fn wi267_prah_a_pocet_schvalovatelov_z_fin_setting() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner_token, _owner_hex) = book(&app, &shared, "wi267-prah").await;
    let mgr2 = add_member(&app, &shared, &owner_token, &book_id, "wi267-prah-m2", "manager").await;
    let mgr3 = add_member(&app, &shared, &owner_token, &book_id, "wi267-prah-m3", "manager").await;
    let mgr4 = add_member(&app, &shared, &owner_token, &book_id, "wi267-prah-m4", "manager").await;
    let account = make_account(&app, &owner_token, &book_id, "Pokladna").await;

    set_setting(&app, &owner_token, &book_id, "expense_approval.required_over", "100000").await;
    set_setting(&app, &owner_token, &book_id, "expense_approval.required_approvers", "3").await;

    // (a) suma **pod** prahom: stačí jeden schvaľovateľ → hneď approved.
    let small = make_expense(&app, &owner_token, &book_id, 50_000).await;
    let (status, resp) = approve(&app, &mgr2, &book_id, &small, json!({"decision": "approved", "account_id": account})).await;
    assert_eq!(status, StatusCode::OK, "pod prahom stačí jeden: {resp}");
    assert_eq!(resp["expense"]["status"], "approved", "jeden verdikt = approved: {resp}");

    // (b) suma **presne na prahom**: prah neprekročená → opäť stačí jeden.
    let at = make_expense(&app, &owner_token, &book_id, 100_000).await;
    let (status, resp) = approve(&app, &mgr2, &book_id, &at, json!({"decision": "approved", "account_id": account})).await;
    assert_eq!(status, StatusCode::OK, "na prahom stačí jeden (strictly greater): {resp}");
    assert_eq!(resp["expense"]["status"], "approved", "strictly greater hranica: {resp}");

    // (c) suma **nad** prahom: treba troch. Po prvom a druhom stále pending,
    // po treťom approved.
    let big = make_expense(&app, &owner_token, &book_id, 500_000).await;
    let (_, resp) = approve(&app, &mgr2, &book_id, &big, json!({"decision": "approved", "account_id": account})).await;
    assert_eq!(resp["expense"]["status"], "pending", "1/3 schválení: {resp}");
    let (_, resp) = approve(&app, &mgr3, &book_id, &big, json!({"decision": "approved", "account_id": account})).await;
    assert_eq!(resp["expense"]["status"], "pending", "2/3 schválení: {resp}");
    let (_, resp) = approve(&app, &mgr4, &book_id, &big, json!({"decision": "approved", "account_id": account})).await;
    assert_eq!(resp["expense"]["status"], "approved", "3/3 schválení: {resp}");
    assert!(
        resp["expense"]["tx_id"].is_string(),
        "schválený výdavok nad prahom má tx_id: {resp}"
    );
}

/// **Neplatná hodnota kľúča `fin_setting` je hlasná.** Brána nikdy
/// nepoužije tichý default pri **prítomnej, ale neplatnej** hodnote (D-64):
/// reťazec, nula schvaľovateľov ani záporný prah končia 409
/// `expense_policy_invalid` a operácia sa **neaplikuje** (rozhodnutie v
/// append-only tabuľke nevznikne).
#[tokio::test]
async fn wi267_neplatny_kluc_fin_setting_hlasny_expense_policy_invalid() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner_token, _owner_hex) = book(&app, &shared, "wi267-kľúč").await;
    let mgr = add_member(&app, &shared, &owner_token, &book_id, "wi267-klic-mgr", "manager").await;
    let account = make_account(&app, &owner_token, &book_id, "Pokladna").await;
    let id = make_expense(&app, &owner_token, &book_id, 2_500).await;

    for bad in [
        ("expense_approval.required_approvers", "dva"),
        ("expense_approval.required_approvers", "0"),
        ("expense_approval.required_over", "-5"),
        ("expense_approval.required_over", "sto"),
    ] {
        set_setting_raw(&shared, &book_id, bad.0, bad.1);
        let (status, resp) = approve(&app, &mgr, &book_id, &id, json!({"decision": "approved", "account_id": account})).await;
        assert_eq!(status, StatusCode::CONFLICT, "neplatný kľúč {} => 409: {resp}", bad.1);
        assert_eq!(resp["code"], "expense_policy_invalid", "hlasný kód pre {}: {resp}", bad.0);
    }

    // **Aplikácia sa nekonala:** append-only rozhodnutia sú prázdne —
    // odmietnutie zneplatnilo aj append (jedna SQLite transakcia).
    let decided = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_expense_approval WHERE book_id = ?1 AND expense_id = ?2",
        &[&book_id, &id],
    );
    assert_eq!(decided, 0, "odmietnutá operácia nenechala rozhodnutie");

    // Absencia kľúča je **iný** stav: tam platí východiskový počet **1**
    // (rozhodnutie riaditeľa #4775, WI 402; `DEFAULT_REQUIRED_APPROVERS`).
    // Najprv **náprava oboch** kľúčov — `required_over` zostal v smčke
    // neplatný a brána by ho oprávnene odmietla ďalej.
    //
    // **Prečo tu ostáva priamy SQL a nie `book_setting_set`:** oba kľúče
    // sú v tabuľke neplatné naraz a write-cesta ich nevie opraviť v žiadnom
    // poradí — `apply` pri prepise politiky prepočítava cache-status (WI
    // 289) a `policy_raw` pri tom číta **celú** politiku, takže zápis
    // jedného kľúča zlyhá na neplatnosti toho druhého (409
    // `expense_policy_invalid` — zmerané pri tomto reze). Test je na tom
    // postavený: neplatná hodnota vznikla mimo logu a mimo logu sa aj
    // odstraňuje. `rebuild_projection` tu nevoláme, preto sa ho wipe
    // `fin_setting` (WI 372, rozhodnutie #5799) netýka.
    set_setting_raw(&shared, &book_id, "expense_approval.required_over", "0");
    set_setting_raw(&shared, &book_id, "expense_approval.required_approvers", "1");
    let (status, resp) = approve(&app, &mgr, &book_id, &id, json!({"decision": "approved", "account_id": account})).await;
    assert_eq!(status, StatusCode::OK, "po náprave kľúča musí cesta prejsť: {resp}");
    assert_eq!(resp["expense"]["status"], "approved", "required_approvers=1: {resp}");
}

/// **Jedno zamietnutie znamená zamietnutý celý výdavok** (one-rejection-wins,
/// karta): status sa prepne okamžite, bez ohľadu na to, koľko schválení by
/// ešte chýbalo, a ďalšie rozhodovanie je ukončené — ďalší verdikt je 409
/// `expense_status_terminal`.
#[tokio::test]
async fn wi267_jeden_zamietnuty_znamena_zamietnuty_cely_vydavok() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner_token, _owner_hex) = book(&app, &shared, "wi267-zamiet").await;
    let mgr2 = add_member(&app, &shared, &owner_token, &book_id, "wi267-zamiet-m2", "manager").await;
    let mgr3 = add_member(&app, &shared, &owner_token, &book_id, "wi267-zamiet-m3", "manager").await;
    set_setting(&app, &owner_token, &book_id, "expense_approval.required_approvers", "3").await;

    let id = make_expense(&app, &owner_token, &book_id, 500_000).await;

    // Zamietnutie **vyžaduje** odôvodnenie (karta: reason NOT NULL a pri
    // zamietnutí neprázdny — bez dôvodu by rozhodnutie bolo nepreukázateľné).
    let (status, resp) = approve(&app, &mgr2, &book_id, &id, json!({"decision": "rejected", "reason": ""})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "zamietnutie bez dôvodu: {resp}");
    assert_eq!(resp["code"], "expense_rejection_reason_required", "hlasný kód: {resp}");

    let (status, resp) = approve(&app, &mgr2, &book_id, &id, json!({"decision": "rejected", "reason": "ucel nesedi s rozpoctom"})).await;
    assert_eq!(status, StatusCode::OK, "zamietnutie s dôvodom: {resp}");
    assert_eq!(resp["expense"]["status"], "rejected", "1/3 zamietnutí = rejected: {resp}");

    // Ďalší schvaľovateľ už nerozhoduje — rozhodovanie je ukončené.
    let (status, resp) = approve(&app, &mgr3, &book_id, &id, json!({"decision": "approved"})).await;
    assert_eq!(status, StatusCode::CONFLICT, "rozhodovanie je ukončené: {resp}");
    assert_eq!(resp["code"], "expense_status_terminal", "hlasný kód: {resp}");

    // Zamietnutý výdavok **nič** nevkladá do peňažného deníka.
    let txns = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1",
        &[&book_id],
    );
    assert_eq!(txns, 0, "zamietnutý výdavok nesmie vytvoriť pohyb: {txns}");
    assert_eq!(
        q_text(&shared, "SELECT tx_id FROM fin_expense WHERE book_id = ?1 AND expense_id = ?2", &[&book_id, &id]),
        None,
        "zamietnutý výdavok nemá tx_id"
    );
}

/// **Status sa prepne až po `required_approvers` a derivuje sa z
/// rozhodnutí.** Dve polovice: (a) po prvom schválení pri defaulte 2 je
/// výdavok stále `pending`; (b) **tamper** do stĺpca `status` (priamy zápis
/// do projekcie, mimo operácie) brána prepíše deriváciou — stĺpec je cache,
/// zdroj pravdy je `fin_expense_approval`.
#[tokio::test]
async fn wi267_status_sa_prepne_az_po_required_approvers_a_derivuje_z_rozhodnuti() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner_token, _owner_hex) = book(&app, &shared, "wi267-deriv").await;
    let mgr2 = add_member(&app, &shared, &owner_token, &book_id, "wi267-deriv-m2", "manager").await;
    let mgr3 = add_member(&app, &shared, &owner_token, &book_id, "wi267-deriv-m3", "manager").await;
    let account = make_account(&app, &owner_token, &book_id, "Pokladna").await;

    // **WI 402:** politika 2 je tu explicitná (dovted ju držal východiskový
    // default, ktorý je od rozhodnutia #4775 **1** — východiskový stav meria
    // `wi402_kniha_bez_politiky_*` vo WI 286). Predmet tohto testu je, že
    // sa status prepne **až po `required_approvers`** a že brána derivuje
    // z rozhodnutí, nie zo stĺpca — k tomu treba dva hlasy.
    set_setting(&app, &owner_token, &book_id, "expense_approval.required_approvers", "2").await;
    let id = make_expense(&app, &owner_token, &book_id, 2_500).await;
    let (_, resp) = approve(&app, &mgr2, &book_id, &id, json!({"decision": "approved", "account_id": account})).await;
    assert_eq!(resp["expense"]["status"], "pending", "1 z 2 schválení: {resp}");

    // (b) Tamper: stĺpec tvrdí `approved`, rozhodnutí je len jedno.
    tamper_status(&shared, &book_id, &id, "approved");
    let detail = get_expense(&app, &mgr3, &book_id, &id).await;
    assert_eq!(detail["status"], "approved", "čítacia cesta ukazuje cache (tamper viditeľný): {detail}");

    // Brána stĺpec **čítať nesmie**: derivácia z 1 schválenia je `pending`,
    // takže tretí verdikt prejde a status sa dopočíta na správnu hodnotu.
    let (status, resp) = approve(&app, &mgr3, &book_id, &id, json!({"decision": "approved", "account_id": account})).await;
    assert_eq!(status, StatusCode::OK, "brána derivuje z rozhodnutí, nie zo stĺpca: {resp}");
    assert_eq!(resp["expense"]["status"], "approved", "2/2 = approved: {resp}");

    // Druhý tamper: stĺpec tvrdí `rejected`, rozhodnutia hovoria opak
    // (2 schválenia, 0 zamietnutí) — update to nesmie zamieňať za pravdu a
    // derivácia po ďalšej operácii vráti správny stav.
    let id2 = make_expense(&app, &owner_token, &book_id, 1_500).await;
    tamper_status(&shared, &book_id, &id2, "rejected");
    // Derivácia z 0 rozhodnutí je `pending` → schvaľovanie nie je ukončené.
    let (status, resp) = approve(&app, &mgr2, &book_id, &id2, json!({"decision": "approved", "account_id": account})).await;
    assert_eq!(status, StatusCode::OK, "tamperovaný 'rejected' pri 0 verdiktoch je pending: {resp}");
    assert_eq!(resp["expense"]["status"], "pending", "1/2 schválení: {resp}");
}

/// **Druhé rozhodnutie toho istého schvaľovateľa je hlasné** (karta: jeden
/// verdikt per schvaľovateľ, FINALNE). Primárny kľúč `(book_id, expense_id,
/// approver_id)` je poistka dát, ale klient musí dostať menovitý kód, nie
/// surové „UNIQUE constraint failed“ — brána hlásí skôr a hlasnejšie.
#[tokio::test]
async fn wi267_druhe_rozhodnutie_toho_isteho_schvalovatela_hlasny() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner_token, _owner_hex) = book(&app, &shared, "wi267-dvojity").await;
    let mgr = add_member(&app, &shared, &owner_token, &book_id, "wi267-dvojity-mgr", "manager").await;
    let account = make_account(&app, &owner_token, &book_id, "Pokladna").await;
    set_setting(&app, &owner_token, &book_id, "expense_approval.required_approvers", "3").await;

    let id = make_expense(&app, &owner_token, &book_id, 500_000).await;
    let (status, _resp) = approve(&app, &mgr, &book_id, &id, json!({"decision": "approved", "account_id": account})).await;
    assert_eq!(status, StatusCode::OK, "prvý verdikt: {status}");

    // Ten istý schvaľovateľ to skúsi **premyslieť** — nesmie.
    let (status, resp) = approve(&app, &mgr, &book_id, &id, json!({"decision": "rejected", "reason": "premyslel som si to"})).await;
    assert_eq!(status, StatusCode::CONFLICT, "druhý verdikt toho istého: {resp}");
    assert_eq!(resp["code"], "expense_duplicate_approver", "hlasný kód: {resp}");

    // PK tabuľky drží aj keby niekto obišiel bránu: tri stĺpce kľúča.
    let pk_cols: Vec<String> = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let mut stmt = s
            .read_conn()
            .prepare("SELECT name FROM pragma_table_info('fin_expense_approval') WHERE pk > 0 ORDER BY pk")
            .unwrap();
        stmt.query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect()
    };
    assert_eq!(pk_cols, vec!["book_id", "expense_id", "approver_id"], "PK podľa karty");
}

/// **`expense_update` bez `expected_version` je 409 `expense_version_conflict`**
/// (karta: absentcia aj nezhoda majú ten istý kód — klient bez verzie
/// nevie, či neprepísal cudziu zmenu). So správnou verziou update prejde a
/// verzia stúpne; ladder verzií je spojitý (1 → 2 → 3).
#[tokio::test]
async fn wi267_expense_update_bez_expected_version_hlasny_expense_version_conflict() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner_token, _owner_hex) = book(&app, &shared, "wi267-verzie").await;
    let id = make_expense(&app, &owner_token, &book_id, 2_500).await;
    let put = |body: Value| {
        let app = app.clone();
        let owner_token = owner_token.clone();
        let book_id = book_id.clone();
        let id = id.clone();
        async move {
            call(
                &app,
                Method::PUT,
                &format!("/m/finance/books/{book_id}/expenses/{id}"),
                Some(&owner_token),
                Some(body),
            )
            .await
        }
    };

    // (a) bez `expected_version` vôbec.
    let (status, resp) = put(json!({"purpose": "servis auta + premazanie"})).await;
    assert_eq!(status, StatusCode::CONFLICT, "update bez verzie: {resp}");
    assert_eq!(resp["code"], "expense_version_conflict", "hlasný kód: {resp}");

    // (b) so **zlou** verziou — ten istý kód (karta).
    let (status, resp) = put(json!({"purpose": "servis auta", "expected_version": 99})).await;
    assert_eq!(status, StatusCode::CONFLICT, "update so zlou verziou: {resp}");
    assert_eq!(resp["code"], "expense_version_conflict", "rovnaký kód ako pri absentcii: {resp}");

    // (c) so správnou verziou prejde a verzia stúpne.
    let (status, resp) = put(json!({"purpose": "servis auta + premazanie", "expected_version": 1})).await;
    assert_eq!(status, StatusCode::OK, "update so správnou verziou: {resp}");
    assert_eq!(resp["expense"]["version"], 2, "ladder verzií: {resp}");

    // (d) stará verzia už nesmie prejsť ani po sebe (žiadne tiché prepísanie).
    let (status, resp) = put(json!({"purpose": "prepisanie starej zmeny", "expected_version": 1})).await;
    assert_eq!(status, StatusCode::CONFLICT, "zastaralá verzia: {resp}");
    assert_eq!(resp["code"], "expense_version_conflict", "hlasný kód: {resp}");

    // (e) `null` vymaže voliteľný stĺpec (parciálny update, D-64).
    let (status, resp) = put(json!({"receipt_ref": null, "expected_version": 2})).await;
    assert_eq!(status, StatusCode::OK, "vymazanie receipt_ref: {resp}");
    assert_eq!(
        q_text(&shared, "SELECT receipt_ref FROM fin_expense WHERE book_id = ?1 AND expense_id = ?2", &[&book_id, &id]),
        None,
        "receipt_ref je NULL"
    );
}

/// **Schválený výdavok vytvorí `fin_transaction` cez op-log a
/// deterministicky.** Karta zakazuje direct INSERT mimo op-logu: pohyb musí
/// vzniknúť **tou istou write-cestou** ako iné transakcie, a `tx_id` musí
/// byť deterministický digest ID výdavku (nikdy `now()`), aby rebuild z
/// logu dostal ten istý riadok — nie duplikát.
#[tokio::test]
async fn wi267_schvaleny_vydavok_vytvori_fin_transaction_cestou_op_logu_deterministicky() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner_token, _owner_hex) = book(&app, &shared, "wi267-tx").await;
    let mgr2 = add_member(&app, &shared, &owner_token, &book_id, "wi267-tx-m2", "manager").await;
    let mgr3 = add_member(&app, &shared, &owner_token, &book_id, "wi267-tx-m3", "manager").await;
    let account = make_account(&app, &owner_token, &book_id, "Pokladna").await;

    // **WI 402:** explicitné 2 — test rozlišuje „schválenie, ktoré ešte
    // nedovŕša“ (účet netreba) od „schválenia, ktoré dovŕša“ (účet treba).
    // Pri východiskovom počte 1 by už prvé hlasovanie bolo dovŕšujúce;
    // východiskový stav meria `wi402_kniha_bez_politiky_*` vo WI 286.
    set_setting(&app, &owner_token, &book_id, "expense_approval.required_approvers", "2").await;

    let id = make_expense(&app, &owner_token, &book_id, 2_500).await;

    // Prvé schválenie **netrebuje** účet (schválenie ešte nedovŕša);
    // druhé ho **vyžaduje** — bez neho by schválený výdavok bol doklad bez
    // pohybu.
    let (status, resp) = approve(&app, &mgr2, &book_id, &id, json!({"decision": "approved"})).await;
    assert_eq!(status, StatusCode::OK, "prvé schválenie bez účtu: {resp}");
    let (status, resp) = approve(&app, &mgr3, &book_id, &id, json!({"decision": "approved"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "dovŕšujúce schválenie bez účtu: {resp}");
    assert_eq!(resp["code"], "expense_account_required", "hlasný kód: {resp}");

    let (status, resp) = approve(&app, &mgr3, &book_id, &id, json!({"decision": "approved", "account_id": account})).await;
    assert_eq!(status, StatusCode::OK, "dovŕšujúce schválenie s účtom: {resp}");
    assert_eq!(resp["expense"]["status"], "approved", "2/2: {resp}");
    let tx_id = resp["expense"]["tx_id"].as_str().unwrap().to_string();
    // UUIDv5-**layout**: verzia 5, variant RFC 4122 (`8|9|a|b`). Merané na
    // nameranom tvare — `uuid` crate nie je závislosť `node` a Cargo.toml
    // sa tohto rezu netýka.
    let b = tx_id.as_bytes();
    assert_eq!(b.len(), 36, "tx_id je canonical UUID: {tx_id}");
    assert_eq!(b[14], b'5', "version nibble = 5 (UUIDv5-layout): {tx_id}");
    assert!(matches!(b[19], b'8' | b'9' | b'a' | b'b'), "variant RFC 4122: {tx_id}");

    // Pohyb existuje, je to **výdaj** (záporná suma v minor units), mena
    // sedí k knihe a note niesie účasť výdavku.
    let row = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.read_conn()
            .query_row(
                "SELECT amount, account_id, note, status FROM fin_transaction \
                 WHERE book_id = ?1 AND tx_id = ?2",
                rusqlite::params![&book_id, &tx_id],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                },
            )
            .unwrap()
    };
    assert_eq!(row.0, -2_500, "schválený výdavok je výdaj (D-35, i64 minor units)");
    assert_eq!(row.1, account, "účet z rozhodnutia (mena je viazaná na účet, nie na pohyb)");
    assert_eq!(row.2, "servis auta", "note = purpose výdavku");
    assert_eq!(row.3, "unreconciled", "pohyb začne nesrovnaný (rovnaký životný cyklus ako iné transakcie)");

    // **Determinizmus:** rebuild z logu musí dať ten istý `tx_id` a **jeden**
    // riadok — keby `tx_id` vznikalo z `now()` alebo by sa vkladalo mimo
    // write-cesty, rebuild vytvoril duplikát (alebo iné ID).
    let checksum_before = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &book_id).unwrap()
    };
    assert_eq!(
        q_text(&shared, "SELECT tx_id FROM fin_expense WHERE book_id = ?1 AND expense_id = ?2", &[&book_id, &id]).unwrap(),
        tx_id,
        "rebuild nezmenil deterministický tx_id"
    );
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2", &[&book_id, &tx_id]),
        1,
        "rebuild nedal duplikát pohybu"
    );
    let checksum_after = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &book_id).unwrap()
    };
    assert_eq!(checksum_before, checksum_after, "projekcia po rebuildoch stabilná");
}

/// **Záporný a nulový `amount_minor` sú 400 `expense_amount_positive`**
/// (karta): výdavok je odčítanie, nula nie je odčítanie a záporná suma by
/// bola peniaze navyše — to je príjem, iný rez. Kód je tvarová chyba dopytu
/// (400), nie konflikt so stavom knihy (D-126).
#[tokio::test]
async fn wi267_zaporny_nulovy_amount_hlasny_expense_amount_positive() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner_token, _owner_hex) = book(&app, &shared, "wi267-suma").await;

    for bad in [0i64, -1, -25_000] {
        let (status, resp) = create_expense(&app, &owner_token, &book_id, expense_body(bad, "blbost")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "amount {bad} musí byť 400: {resp}");
        assert_eq!(resp["code"], "expense_amount_positive", "hlasný kód pre {bad}: {resp}");
    }

    // Mena mimo knihy je **iný** kód (422, trieda „referencia nedáva
    // zmysel“): test chráni pred zliatím oboch odmietnutí do jedného.
    let (status, resp) = create_expense(
        &app,
        &owner_token,
        &book_id,
        json!({"amount_minor": 100, "currency": "CZK", "purpose": "pocet v inej mene"}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "mena knihy je EUR: {resp}");
    assert_eq!(resp["code"], "expense_currency_mismatch", "hlasný kód: {resp}");

    // Ani jeden zlý dopyt nevznikol ako operácia v logu: projekcia je prázdna.
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_expense WHERE book_id = ?1", &[&book_id]),
        0,
        "zamietnuté tvary nenechali riadok"
    );
}

/// **Ladder a piny sedia k nameraným hodnotám** (D-62, D-153): konštanty,
/// aplikované migrácie, počet stĺpcov, STRICT a parciálne indexy — všetko
/// **pinované na namerané hodnoty**, nie na odhady.
#[tokio::test]
async fn wi267_ladder_version_piny_sedia() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_book_id, _token, _hex) = book(&app, &shared, "wi267-ladder").await;

    // Konštantné tvrdenia patria do `const` bloku: vyhodnotia sa pri
    // kompilácii a nie je to test, ktorý nemôže zlyhať.
    const _: () = assert!(
        finance::FIN_SCHEMA_VERSION == 31,
        "WI 267 obsadzuje slot 19 (D-153); WI 276 pridal V20 fin_payment_link \
         (OK #3365), WI 338 pridal V21 fin_reminder_log (OK M2 #4201), WI 349 \
         pridal V22 fin_asset, WI 350 pridal V23 fin_stock/fin_trade/fin_price \
         (OK M2 #4840), WI 469 pridal V24 `tx_id` v krycoch indexoch \
         fin_tx_cover/fin_tx_cat (písomné OK riaditeľa), WI 351 pridal V25 \
         fin_saved_filter (písomné OK riaditeľa), WI 372 pridal V26 daňové \
         údaje strán (`fin_payee` 4 stĺpce, `fin_invoice` delivery_date + 8 \
         snímkových), WI 532 pridal V27 fin_expense_attachment (bloček k \
         výdavku, písomné OK riaditeľa #6414), WI 536 pridal V28 fin_expense_reminder_log (upomienky schvaľovania, písomné OK riaditeľa #6507), WI 539 pridal V29 fin_member.valid_until (časovo obmedzený prístup Účtovníka, písomné OK riaditeľa #6508) — rebrík 1..=29 drží stráž d62"
    );
    const _: () = assert!(
        finance::FIN_PROJECTION_VERSION == 21,
        "feed vydavkov a rozhodnutí znamenal bump 13 -> 14; feed \
         fin_payment_link (WI 276) znamenal bump 14 -> 15; feed fin_asset \
         (WI 349) znamenal bump 15 -> 16; feedy fin_stock/fin_trade/fin_price \
         (WI 350) znamenal bump 16 -> 17; WI 443 bump 17 -> 18 (apply_op \
         píše väzby aj pre txn_transfer — definícia «čo log vyprodukuje», D-35); \
         WI 372 bump 18 -> 19 (nové stĺpce `fin_payee` a `fin_invoice` idú do \
         feedu oboch tabúľ — definícia súčtu, D-35/D-59); WI 532 bump 19 -> 20 \
         (nový feed `fin_expense_attachment` mení definíciu súčtu, D-35)"
    );

    let versions: Vec<i64> = finance::FINANCE.migrations().iter().map(|m| m.version).collect();
    let expected: Vec<i64> = (1..=finance::FIN_SCHEMA_VERSION).collect();
    assert_eq!(versions, expected, "ladder musí byť súvislý 1..={} (D-62)", finance::FIN_SCHEMA_VERSION);
    assert_eq!(finance::FINANCE.version(), finance::FIN_SCHEMA_VERSION, "verzia modulu = hlavička");

    let applied = q_i64(
        &shared,
        "SELECT COUNT(*) FROM module_schema WHERE module_id = 'finance' AND version = 18 AND state = 'applied'",
        &[],
    );
    assert_eq!(applied, 1, "migrácia vydavkov (slot 18) musí byť aplikovaná");

    // Počty stĺpcov **podľa DDL karty**: fin_expense 15, fin_expense_approval 6,
    // fin_setting 3.
    for (t, want) in [("fin_expense", 15i64), ("fin_expense_approval", 6), ("fin_setting", 3)] {
        let cols = q_i64(&shared, "SELECT COUNT(*) FROM pragma_table_info(?1)", &[&t.to_string()]);
        assert_eq!(cols, want, "{t} musí mať {want} stĺpcov (DDL karty)");
    }

    // **STRICT:** SQLite odmietne TEXT v INTEGER stĺpci — dôkaz, že sumy sa
    // nedajú uložiť ako reťazec (D-35).
    let strict = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute(
                "INSERT INTO fin_expense (book_id,expense_id,requester_id,amount_minor,currency,purpose,created_at,created_by) \
                 VALUES ('b','e','r','dva','EUR','x',1,'r')",
                [],
            )
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default()
    };
    assert!(strict.contains("INTEGER"), "STRICT musela odmietnuť TEXT v INTEGER stĺpci, prišlo: {strict}");

    // Dva parciálne indexy z karty — a parciálna podmienka je súčasťou
    // kontraktu (bez `WHERE trashed_on IS NULL` by koš zostal v indexe).
    for name in ["fin_expense_book_status", "fin_expense_book_requester"] {
        let sql = q_text(
            &shared,
            "SELECT sql FROM sqlite_master WHERE type='index' AND name = ?1",
            &[&name.to_string()],
        );
        let sql = sql.unwrap_or_else(|| panic!("index {name} chýba"));
        assert!(sql.contains("WHERE trashed_on IS NULL"), "{name} musí byť parciálny: {sql}");
    }

    // **`OP_TYPES` má 66 typov** — pole je súkromné, meriame ho cez chybovú
    // správu `parse_op`, ktorá ich vypisuje všetky (jediný zdroj pravdy).
    let err = finance::parse_op(
        r#"{"op_id":"11111111-1111-4111-8111-111111111111","type":"__wi267_neznamy__","book_id":"11111111-1111-4111-8111-111111111111","ts":1,"by":"aa","data":{}}"#,
    )
    .map(|_| String::new())
    .unwrap_err()
    .reason;
    let listed = err.split_once(" (len ").map(|x| x.1).unwrap_or_else(|| panic!("správa má zoznam typov: {err}"));
    // Správa končí zátvorkou: `(len a, b, …)` — posledný typ by bez orezania
    // niesol `)` a `contains` by ho nenašlo.
    let listed = listed.strip_suffix(')').unwrap_or(listed);
    let types: Vec<&str> = listed.split(", ").collect();
    assert_eq!(
        types.len(),
        66,
        "OP_TYPES musí mať 66 typov (44 po výdavkoch + 2 payment_link WI 276 + \
         1 book_setting_set WI 278 + 1 import_undo WI 300 + 1 payee_merge WI 339 + \
         4 asset_* WI 349 + WI 496 + 7 investičných WI 350; presun 47→48 je písomné OK \
         podmienky 1 rozhodnutia #3735, precedent WI 278 46→47; 48→49 pripúšťa \
         karta WI 339 —『new op in OP_TYPES yes』; 49→52 pripúšťa karta WI 349 \
         —『opy asset_create/update/trash』; 52→59 pripúšťa karta WI 350 — \
         『sedem investičných opov, OP_TYPES 52→59』, OK riaditeľa #4840; \
         59→60 pripúšťa karta WI 496 — 『asset_restore ako 4. operčný typ』; \
         60→62 pripúšťa karta WI 532 — 『nové opy (aditívne do OP_TYPES): \
         expense_attachment_add, expense_attachment_remove』, OK riaditeľa \
         #6414; 62→63 pripúšťa karta WI 389 MR1 — `book_rate_upsert` \
         (per-knihové kurzy z MMEX), rozhodnutie director-a #6783; \
         63→66 pripúšťa karta WI 569 — `rule_create` / `rule_update` / \
         `rule_delete` (učiace sa rules, MYHSN-102), AC director-a #7135)"
    );
    for t in ["expense_create", "expense_update", "expense_approve"] {
        assert!(types.contains(&t), "{t} musí byť v OP_TYPES");
    }
}

/// **REST fail-closed pre nečlena** (karta + doktrína WI 262): nečlen knihu
/// **nevidí** — čítanie aj zápis 404 `book_not_found` (existencia knihy sa
/// neprezrádza; nikdy 400/422 pre členstvo). 403 `not_manager` patrí
/// **členovi** bez manažérskej role — to merí druhá polovica testu.
#[tokio::test]
async fn wi267_rest_fail_closed_neclen_404_read_403_write() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner_token, _owner_hex) = book(&app, &shared, "wi267-failclosed").await;
    let outsider_seed = seed_for("wi267-outsider");
    let (_oid, outsider) = make_session(&shared, "wi267-outsider", &[&outsider_seed]);

    let (status, resp) = call(&app, Method::GET, &expenses_url(&book_id), Some(&outsider), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "nečlen nečíta: {resp}");
    assert_eq!(resp["code"], "book_not_found", "fail-closed kód: {resp}");

    let (status, resp) = create_expense(&app, &outsider, &book_id, expense_body(100, "x")).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "nečlen nepíše — kniha pre neho nie je: {resp}");
    assert_eq!(resp["code"], "book_not_found", "rovnaké odmietnutie ako pri čítaní: {resp}");

    // Člen s rolou Čitateľ **číta**, ale neschvaľuje (403 `not_manager`).
    let reader = add_member(&app, &shared, &owner_token, &book_id, "wi267-reader", "reader").await;
    let id = make_expense(&app, &owner_token, &book_id, 2_500).await;
    let (status, _resp) = call(&app, Method::GET, &format!("/m/finance/books/{book_id}/expenses/{id}"), Some(&reader), None).await;
    assert_eq!(status, StatusCode::OK, "čitateľ číta");
    let (status, resp) = approve(&app, &reader, &book_id, &id, json!({"decision": "approved"})).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "čitateľ neschvaľuje: {resp}");
    assert_eq!(resp["code"], "not_manager", "rolová abeceda (D-126): {resp}");
}
