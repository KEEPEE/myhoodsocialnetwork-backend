#![cfg(feature = "module-finance")]
//! **WI 289 (F20.2):** zmena politiky schvaľovania výdavkov **prepočíta
//! uložený cache-stĺpec `fin_expense.status`** — nie je po nej fronte a
//! výpisu vidno stoply status.
//!
//! Doktrína (WI 267, karta „status column is a CACHE“): zdrojom pravdy je
//! append-only `fin_expense_approval`; stĺpec `status` je cache, ktorú
//! write-cesta odvodzuje funkciou `expenses::derive_status_from_counts`
//! (jedno zamietnutie vyhráva; `cancelled` je udalosť, nie rozhodnutie).
//! Brána stĺpec **nikdy** necita ako pravdu, ale **výpis** (`rest_expenses.rs`,
//! `e.status = ?2`) a položka výpisu (`:97`) z neho čítajú priamo. Preto
//! zmena politiky (`book_setting_set`, WI 278) bez prepočtu zanechá výpis
//! klamať: výdavok, ktorého odvodený status sa novou politikou zmenil,
//! hlási starý status až do ďalšieho rozhodnutia alebo rebuildu projekcie.
//!
//! Čo tento súbor dokazuje (mená testov sú **verbatim** zo karty):
//! - `wi289_zvyssenie_poctu_schvalovatelov_vrati_status_na_pending` —
//!   zdvihnutie `required_approvers` vráti schválený výdavok na `pending`
//!   **bez nového rozhodnutia**;
//! - `wi289_znizenie_poctu_schvalovatelov_prejde_na_approved` — zrkadlový
//!   smer;
//! - `wi289_prah_required_over_hyba_status` — `required_over` posúva
//!   výdavok medzi „potrebuje schvaľovanie“ a „auto-schválený“ v súlade s
//!   `required_approvers_for` (**strictly greater**: suma presne na prahom
//!   prah neprekročila);
//! - `wi289_zamietnuty_a_zruseny_sa_neozivi` — `rejected` a `cancelled`
//!   politika **nezdvihne** z hrobu (overené priamo `derive_status_from_counts`);
//! - `wi289_vypis_a_fronta_sedia_hned_po_zmene` — status vo **výpise**
//!   súhlasí s odvodenou pravdou okamžite po zmene politiky (na maine bez
//!   prepočtu tento test **padá** — dôkaz, že bug je reálny);
//! - `wi289_ziadna_nova_migracia_a_ziadny_bump` — tri konštanty ako
//!   **dolné hranice**, rebrík súvislý, v zmenených súboroch žiadna nová
//!   migračná konštanta;
//! - `wi289_neclen_404_read_404_write_fail_closed` — odmietnutie členstva
//!   sa **nezmenilo**: 404 `book_not_found` pre čítanie aj zápis, nikdy
//!   ≥400/422 pre členstvo (D-64).
//!
//! **Piny namerané na `origin/main` (`f82ea55`):** `FIN_SCHEMA_VERSION` =
//! **20**, `FIN_PROJECTION_VERSION` = **15**, `OP_TYPES` = **[&str; 47]**.
//! Karta zakazuje nové sloty aj bumpy: stĺpec `status` existuje od
//! `expenses::MIGRATION_V19` a prepočet je **logika aplikácie**, nie schéma.
//! Verzie sa strážia dolnou hranicou (`>=`) — cudzie rezy môžu rásť a majú.
//!
//! Výdavky, rozhodnutia aj politika vznikajú **reálnou REST write-cestou**
//! (`POST …/expenses`, `POST …/approve`, `PUT …/book-settings` → `submit` →
//! `gate_op` → `apply_op` v jednej SQLite transakcii), nikdy priamym SQL.
//! V guard testoch nie je `or_else` ani `unwrap_or` (WI 235: `or_else`
//! prehltol chybu a test klamal). Peniaze: i64 minor units, nikdy `f64`.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::modules::Module;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance::expenses::{
    self, KEY_REQUIRED_APPROVERS, KEY_REQUIRED_OVER,
};
use node::modules::finance::{FIN_PROJECTION_VERSION, FIN_SCHEMA_VERSION};
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi267_expenses_write.rs` / `finance_wi278`) --

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi289-test-media")),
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

/// `(book_id, owner_token, owner_hex)` — Vlastník knihy. `template: empty`:
/// výdavok nepotrebuje účet (je to žiadanka; účet až pri dovŕšení schválenia).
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

/// Vytvorí účet RESTom a vráti jeho `account_id` — povinný pri rozhodnutí,
/// ktoré schválenie **dovŕša** (`expense_account_required`).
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

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    match s.read_conn().query_row(sql, p, |r| r.get(0)) {
        Ok(v) => v,
        Err(e) => panic!("dotaz {sql}: {e}"),
    }
}

// --- REST cesty karty --------------------------------------------------------

fn expenses_url(book_id: &str) -> String {
    format!("/m/finance/books/{book_id}/expenses")
}

/// **Cesta politiky (WI 278):** politika sa mení **operáciou** `book_setting_set`,
/// nie SQL — `PUT …/book-settings` → `submit` → `gate_op` → `apply_op`.
fn settings_url(book_id: &str) -> String {
    format!("/m/finance/books/{book_id}/book-settings")
}

async fn put_setting(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    key: &str,
    value: &str,
) -> (StatusCode, Value) {
    call(
        app,
        Method::PUT,
        &settings_url(book_id),
        Some(token),
        Some(json!({"key": key, "value": value})),
    )
    .await
}

async fn get_settings(app: &axum::Router, token: &str, book_id: &str) -> (StatusCode, Value) {
    call(app, Method::GET, &settings_url(book_id), Some(token), None).await
}

/// Efektívna hodnota kľúča z **read-cesty** (`GET …/book-settings`,
/// `effective` počíta ten istý parser ako zápis).
async fn effective(app: &axum::Router, token: &str, book_id: &str, key: &str) -> i64 {
    let (status, resp) = get_settings(app, token, book_id).await;
    assert_eq!(status, StatusCode::OK, "nastavenia: {resp}");
    for s in resp["settings"].as_array().unwrap() {
        if s["key"].as_str() == Some(key) {
            return s["effective"].as_i64().unwrap();
        }
    }
    panic!("kľúč {key} nie v odpovedi nastavení: {resp}");
}

async fn create_expense(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    amount_minor: i64,
    purpose: &str,
) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &expenses_url(book_id),
        Some(token),
        Some(json!({
            "amount_minor": amount_minor,
            "currency": "EUR",
            "purpose": purpose,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "vydavok: {resp}");
    assert_eq!(resp["expense"]["status"], "pending", "čerstvý výdavok je pending: {resp}");
    resp["expense_id"].as_str().unwrap().to_string()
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

/// `GET …/expenses?status=…` — **fronta aj výpis čítajú uložený stĺpec**
/// (`rest_expenses.rs`: `e.status = ?2`), preto je toto meradlo stoplosti.
async fn list_ids(app: &axum::Router, token: &str, book_id: &str, status: &str) -> Vec<String> {
    let (code, body) = call(
        app,
        Method::GET,
        &format!("{}?status={status}", expenses_url(book_id)),
        Some(token),
        None,
    )
    .await;
    assert_eq!(code, StatusCode::OK, "výpis status={status}: {body}");
    body["expenses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["expense_id"].as_str().unwrap().to_string())
        .collect()
}

/// Položka výpisu (nie len id) — stráž meria **status v odpovedi**, nie len filter.
async fn list_item(app: &axum::Router, token: &str, book_id: &str, status: &str, expense_id: &str) -> Option<Value> {
    let (code, body) = call(
        app,
        Method::GET,
        &format!("{}?status={status}", expenses_url(book_id)),
        Some(token),
        None,
    )
    .await;
    assert_eq!(code, StatusCode::OK, "výpis status={status}: {body}");
    body["expenses"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["expense_id"].as_str() == Some(expense_id))
        .cloned()
}

/// **Odvodená pravda tou istou funkciou ako write-cesta (D-64, jedna
/// definícia):** počty rozhodnutí z detailu výdavku, politika z read-cesty
/// `GET …/book-settings`, suma z detailu — a `required_approvers_for` +
/// `derive_status_from_counts` priamo z modulu. Test si nevynachádza druhý
/// vzorec; pýta sa produkčnej funkcie.
async fn derived_truth(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    expense_id: &str,
    stored_status: &str,
) -> String {
    let detail = get_expense(app, token, book_id, expense_id).await;
    let amount: i64 = detail["amount_minor"].as_str().unwrap().parse().unwrap();
    let approvals = detail["approvals"].as_array().unwrap();
    let approved = approvals
        .iter()
        .filter(|a| a["decision"].as_str() == Some("approved"))
        .count() as i64;
    let rejected = approvals
        .iter()
        .filter(|a| a["decision"].as_str() == Some("rejected"))
        .count() as i64;
    let policy = expenses::Policy {
        required_over: effective(app, token, book_id, KEY_REQUIRED_OVER).await,
        required_approvers: effective(app, token, book_id, KEY_REQUIRED_APPROVERS).await,
    };
    let required = expenses::required_approvers_for(amount, policy);
    expenses::derive_status_from_counts(stored_status, approved, rejected, required).to_string()
}

/// Počet rozhodnutí v tabuľke pravdy — stráž dokazuje, že prepočet ** nepridal
/// rozhodnutie** (status sa mení bez nového hlasu).
fn decision_count(shared: &SharedStore, book_id: &str, expense_id: &str) -> i64 {
    q_i64(
        shared,
        "SELECT COUNT(*) FROM fin_expense_approval WHERE book_id = ?1 AND expense_id = ?2",
        &[&book_id.to_string(), &expense_id.to_string()],
    )
}

// --- 1. zdvihnutie počtu schvaľovateľov vráti status na pending --------------

/// Dva schválené hlasy pri `required_approvers = 2` → `approved`. Zdvihnutie
/// prahu na 3 **cez WI 278 operáciu** vráti ten istý výdavok na `pending`
/// **bez nového rozhodnutia** — počet hlasov v `fin_expense_approval` sa
/// nesmie zmeniť, zmení sa len cache-stĺpec.
#[tokio::test]
async fn wi289_zvyssenie_poctu_schvalovatelov_vrati_status_na_pending() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, _hex) = book(&app, &shared, "wi289-raise").await;
    let m2 = add_member(&app, &shared, &owner, &book_id, "wi289-raise-m2", "manager").await;
    let m3 = add_member(&app, &shared, &owner, &book_id, "wi289-raise-m3", "manager").await;
    let account = make_account(&app, &owner, &book_id, "Pokladna").await;

    // **WI 402:** politiku si test nastaví **explicitne** na 2. Dovtedy
    // „výchozia politika“ znamenala required_over 0 + required_approvers 2;
    // východiskový počet je od rozhodnutia #4775 **1** a to merí
    // `wi402_kniha_bez_politiky_*` (WI 286). Predmet tohto testu je prepočet
    // statusu pri zmene 2 → 3 **bez nového rozhodnutia** — ten vyžaduje dva
    // hlasy, nie východiskový stav knihy.
    let (status, resp) = put_setting(&app, &owner, &book_id, KEY_REQUIRED_APPROVERS, "2").await;
    assert_eq!(status, StatusCode::OK, "required_approvers=2: {resp}");

    let id = create_expense(&app, &owner, &book_id, 2_500, "servis auta").await;
    let (status, resp) = approve(&app, &m2, &book_id, &id, json!({"decision": "approved"})).await;
    assert_eq!(status, StatusCode::OK, "prvý hlas: {resp}");
    let (status, resp) = approve(
        &app,
        &m3,
        &book_id,
        &id,
        json!({"decision": "approved", "account_id": account}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "druhý hlas dovŕši: {resp}");
    assert_eq!(resp["expense"]["status"], "approved", "2/2: {resp}");

    let (status, resp) = put_setting(&app, &owner, &book_id, KEY_REQUIRED_APPROVERS, "3").await;
    assert_eq!(status, StatusCode::OK, "zdvihnutie prahu: {resp}");

    let detail = get_expense(&app, &owner, &book_id, &id).await;
    assert_eq!(
        detail["status"], "pending",
        "3 požadovaní, 2 hlasu → pending **bez nového rozhodnutia**: {detail}"
    );
    assert_eq!(
        decision_count(&shared, &book_id, &id),
        2,
        "prepočet nesmie pridať ani zmazať rozhodnutie"
    );
    assert_eq!(
        derived_truth(&app, &owner, &book_id, &id, "approved").await,
        "pending",
        "odvodená pravda (derive_status_from_counts) súhlasí s detailom"
    );
}

// --- 2. zníženie počtu schvaľovateľov prejde na approved ---------------------

/// Zrkadlový smer: pri `required_approvers = 3` majú dva hlasy `pending`;
/// zníženie na 2 ich **dovŕša** na `approved`. Schválenie bez dovŕšujúceho
/// rozhodnutia **nesyntetizuje pohyb** — `tx_id` ostáva NULL (pohyb tvorí
/// jedine rozhodnutie, ktoré nesie `account_id`; politika účet nemá a
/// vynútiť ho tu by znamenalo druhú peňažnú cestu, D-64).
#[tokio::test]
async fn wi289_znizenie_poctu_schvalovatelov_prejde_na_approved() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, _hex) = book(&app, &shared, "wi289-lower").await;
    let m2 = add_member(&app, &shared, &owner, &book_id, "wi289-lower-m2", "manager").await;
    let m3 = add_member(&app, &shared, &owner, &book_id, "wi289-lower-m3", "manager").await;

    let (status, resp) = put_setting(&app, &owner, &book_id, KEY_REQUIRED_APPROVERS, "3").await;
    assert_eq!(status, StatusCode::OK, "politika 3: {resp}");

    let id = create_expense(&app, &owner, &book_id, 2_500, "servis auta").await;
    let (status, resp) = approve(&app, &m2, &book_id, &id, json!({"decision": "approved"})).await;
    assert_eq!(status, StatusCode::OK, "prvý hlas: {resp}");
    let (status, resp) = approve(&app, &m3, &book_id, &id, json!({"decision": "approved"})).await;
    assert_eq!(status, StatusCode::OK, "druhý hlas nedovŕši pri 3: {resp}");
    assert_eq!(resp["expense"]["status"], "pending", "2/3: {resp}");

    let (status, resp) = put_setting(&app, &owner, &book_id, KEY_REQUIRED_APPROVERS, "2").await;
    assert_eq!(status, StatusCode::OK, "zníženie prahu: {resp}");

    let detail = get_expense(&app, &owner, &book_id, &id).await;
    assert_eq!(
        detail["status"], "approved",
        "2 hlasu stačia pri 2 → approved **bez nového rozhodnutia**: {detail}"
    );
    assert_eq!(
        decision_count(&shared, &book_id, &id),
        2,
        "prepočet nesmie pridať ani zmazať rozhodnutie"
    );
    assert_eq!(
        detail["tx_id"],
        Value::Null,
        "prepočet politiky **nesyntetizuje pohyb** — účet nesie len dovŕšujúce rozhodnutie"
    );
    assert_eq!(
        derived_truth(&app, &owner, &book_id, &id, "pending").await,
        "approved",
        "odvodená pravda (derive_status_from_counts) súhlasí s detailom"
    );
}

// --- 3. prah required_over hybe status ---------------------------------------

/// `required_over` posúva výdavok medzi „potrebuje schvaľovanie“ a
/// „auto-schválený“ (jedným hlasom) **v súlade s `required_approvers_for`**:
/// hranica je **strictly greater** — suma presne na prahom prah neprekročila.
/// Suma 5 000: prah 4 999 → nad prahom (required 3), prah 5 000 → presne na
/// prahom (required 1), prah späť na 4 999 → nad prahom (required 3).
#[tokio::test]
async fn wi289_prah_required_over_hyba_status() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, _hex) = book(&app, &shared, "wi289-over").await;
    let m2 = add_member(&app, &shared, &owner, &book_id, "wi289-over-m2", "manager").await;
    let m3 = add_member(&app, &shared, &owner, &book_id, "wi289-over-m3", "manager").await;

    let (status, resp) = put_setting(&app, &owner, &book_id, KEY_REQUIRED_APPROVERS, "3").await;
    assert_eq!(status, StatusCode::OK, "approvers 3: {resp}");
    let (status, resp) = put_setting(&app, &owner, &book_id, KEY_REQUIRED_OVER, "4999").await;
    assert_eq!(status, StatusCode::OK, "over 4999: {resp}");

    let id = create_expense(&app, &owner, &book_id, 5_000, " servis auta ").await;
    let (status, resp) = approve(&app, &m2, &book_id, &id, json!({"decision": "approved"})).await;
    assert_eq!(status, StatusCode::OK, "prvý hlas: {resp}");
    let (status, resp) = approve(&app, &m3, &book_id, &id, json!({"decision": "approved"})).await;
    assert_eq!(status, StatusCode::OK, "druhý hlas: {resp}");
    assert_eq!(resp["expense"]["status"], "pending", "5000 > 4999 → required 3, 2/3: {resp}");

    // prah na 5 000: suma je **presne na prahom**, strictly-greater → required 1
    let (status, resp) = put_setting(&app, &owner, &book_id, KEY_REQUIRED_OVER, "5000").await;
    assert_eq!(status, StatusCode::OK, "over 5000: {resp}");
    let detail = get_expense(&app, &owner, &book_id, &id).await;
    assert_eq!(
        detail["status"], "approved",
        "5000 nie je > 5000 → required 1, dva hlasy stačia: {detail}"
    );
    assert_eq!(
        derived_truth(&app, &owner, &book_id, &id, "pending").await,
        "approved",
        "strictly-greater sedí s required_approvers_for"
    );

    // prah späť pod sumu: required 3 → status padá na pending (zdvihnutie prahu)
    let (status, resp) = put_setting(&app, &owner, &book_id, KEY_REQUIRED_OVER, "4999").await;
    assert_eq!(status, StatusCode::OK, "over 4999 znova: {resp}");
    let detail = get_expense(&app, &owner, &book_id, &id).await;
    assert_eq!(
        detail["status"], "pending",
        "suma je opäť nad prahom → required 3, dva hlasy nestačia: {detail}"
    );
    assert_eq!(
        decision_count(&shared, &book_id, &id),
        2,
        "politika nemení počet rozhodnutí"
    );
}

// --- 4. zamietnutý a zrušený sa neozivia -------------------------------------

/// Politika **nezdvihne z hrobu**: `rejected` drží (one-rejection-wins,
/// `derive_status_from_counts` vracia `rejected` pri `rejected > 0` bez
/// ohľadu na `required`) a `cancelled` drží (zrušenie je udalosť z
/// `expense_update`, nie rozhodnutie — funkcia ho vracia pred počtami).
/// Test mení obe politiky smerom nahor aj nadol a žiadny riadok sa nesmie
/// preklopiť do `pending`.
#[tokio::test]
async fn wi289_zamietnuty_a_zruseny_sa_neozivi() {
    // najprv **čistá sémantika funkcie** (pinned priamo, bez DB):
    assert_eq!(
        expenses::derive_status_from_counts("rejected", 9, 1, 1),
        "rejected",
        "jedno zamietnutie vyhráva aj pri required 1"
    );
    assert_eq!(
        expenses::derive_status_from_counts("cancelled", 9, 0, 1),
        "cancelled",
        "zrušenie je udalosť, nie rozhodnutie — drží sa"
    );

    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, _hex) = book(&app, &shared, "wi289-dead").await;
    let m2 = add_member(&app, &shared, &owner, &book_id, "wi289-dead-m2", "manager").await;

    let rejected_id = create_expense(&app, &owner, &book_id, 2_500, "neviditelne ucetnictvo").await;
    let (status, resp) = approve(
        &app,
        &m2,
        &book_id,
        &rejected_id,
        json!({"decision": "rejected", "reason": "ucet nie je podlozeny"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "zamietnutie: {resp}");
    assert_eq!(resp["expense"]["status"], "rejected", "one-rejection-wins: {resp}");

    let cancelled_id = create_expense(&app, &owner, &book_id, 3_000, "zrusene pred schvalenim").await;
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/expenses/{cancelled_id}"),
        Some(&owner),
        Some(json!({"status": "cancelled", "expected_version": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "zrušenie: {resp}");
    assert_eq!(resp["expense"]["status"], "cancelled", "zrušenie je udalosť: {resp}");

    // obe politiky nahor aj nadol — ani jeden mŕtvy riadok sa nesmie pohnúť
    for (key, value) in [
        (KEY_REQUIRED_APPROVERS, "5"),
        (KEY_REQUIRED_APPROVERS, "1"),
        (KEY_REQUIRED_OVER, "1"),
        (KEY_REQUIRED_OVER, "999999"),
    ] {
        let (status, resp) = put_setting(&app, &owner, &book_id, key, value).await;
        assert_eq!(status, StatusCode::OK, "zmena {key}={value}: {resp}");
        assert_eq!(
            get_expense(&app, &owner, &book_id, &rejected_id).await["status"],
            "rejected",
            "zamietnutý výdavok sa nesmie oziviť (zmena {key}={value})"
        );
        assert_eq!(
            get_expense(&app, &owner, &book_id, &cancelled_id).await["status"],
            "cancelled",
            "zrušený výdavok sa nesmie oziviť (zmena {key}={value})"
        );
    }

    // ani fronta ich nevyplaví do pending
    assert!(!list_ids(&app, &owner, &book_id, "pending").await.contains(&rejected_id));
    assert!(!list_ids(&app, &owner, &book_id, "pending").await.contains(&cancelled_id));
    assert!(list_ids(&app, &owner, &book_id, "rejected").await.contains(&rejected_id));
    assert!(list_ids(&app, &owner, &book_id, "cancelled").await.contains(&cancelled_id));
}

// --- 5. výpis a fronta sedia hneď po zmene -----------------------------------

/// **Meradlo bugu:** výpis (`?status=`) aj položka výpisu čítajú uložený
/// stĺpec. Okamžite po zmene politiky sa status v **odpovedi** musí rovnať
/// odvodenej pravde (`derive_status_from_counts` nad rozhodnutiami a novou
/// politikou). Na maine bez prepočtu tento test **padá**: stĺpec ostáva
/// `approved`, fronta `?status=pending` výdavok nevráti a `?status=approved`
/// ho vráti klamne.
#[tokio::test]
async fn wi289_vypis_a_fronta_sedia_hned_po_zmene() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, _hex) = book(&app, &shared, "wi289-list").await;
    let m2 = add_member(&app, &shared, &owner, &book_id, "wi289-list-m2", "manager").await;
    let m3 = add_member(&app, &shared, &owner, &book_id, "wi289-list-m3", "manager").await;
    let account = make_account(&app, &owner, &book_id, "Pokladna").await;

    // **WI 402:** explicitné 2 — test meria, že výpis aj fronta sedia
    // **okamžite po zmene politiky** (2 → 3). K dva hlasom vedome vedie
    // nastavená politika, nie východiskový default.
    let (status, resp) = put_setting(&app, &owner, &book_id, KEY_REQUIRED_APPROVERS, "2").await;
    assert_eq!(status, StatusCode::OK, "required_approvers=2: {resp}");

    let id = create_expense(&app, &owner, &book_id, 2_500, "servis auta").await;
    let (status, _resp) = approve(&app, &m2, &book_id, &id, json!({"decision": "approved"})).await;
    assert_eq!(status, StatusCode::OK);
    let (status, resp) = approve(
        &app,
        &m3,
        &book_id,
        &id,
        json!({"decision": "approved", "account_id": account}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "2/2 dovŕšené: {resp}");
    assert!(list_ids(&app, &owner, &book_id, "approved").await.contains(&id));

    // **status pred zmenou** — presne tá hodnota, ktorú držal cache-stĺpec;
    // derive z nej odvodzuje pravdu po zmene (cancelled je jediná
    // neodzvoditeľná hodnota stĺpca a tu netestujeme).
    let pred = get_expense(&app, &owner, &book_id, &id).await;
    assert_eq!(pred["status"], "approved", "pred zmenou: {pred}");

    let (status, resp) = put_setting(&app, &owner, &book_id, KEY_REQUIRED_APPROVERS, "3").await;
    assert_eq!(status, StatusCode::OK, "zdvihnutie na 3: {resp}");

    let expected = derived_truth(&app, &owner, &book_id, &id, "approved").await;
    assert_eq!(expected, "pending", "nová politika: 2 hlasu < 3 → pending");

    // (a) položka výpisu v novej fronte prináša **odvodený** status —
    // `expect` padá hlasne (žiadny `or_else`, ktorý by prehltil absenciu)
    let absent = format!(
        "výdavok {id} MUSÍ byť vo fronte ?status=pending (odvodený status je {expected})"
    );
    let item = list_item(&app, &owner, &book_id, "pending", &id)
        .await
        .expect(&absent);    assert_eq!(
        item["status"], expected,
        "status v položke výpisu sa nezhoduje s odvodenou pravdou"
    );
    // (b) stará fronta ho už neobsahuje — filter číta ten istý prepočítaný stĺpec
    assert!(
        !list_ids(&app, &owner, &book_id, "approved").await.contains(&id),
        "fronta ?status=approved nesmie vracať výdavok, ktorého odvodený status je {expected}"
    );
}

// --- 6. žiadna nová migrácia, žiadny bump ------------------------------------

/// Karta zakazuje migráciu, bump verzií aj nový `OP_TYPES` slot: stĺpec
/// `status` existuje od `expenses::MIGRATION_V19` a prepočet je **logika
/// aplikácie** v tom istom apply-kroku, nie schéma. Konštanty sa strážia
/// **dolnou hranicou** (`>=`) — cudzie rezy môžu rásť a majú; to, čo nesmie
/// rásť, je príspevok WI 289, a ten strážia zdrojové stráže.
#[test]
fn wi289_ziadna_nova_migracia_a_ziadny_bump() {
    const _: () = assert!(
        FIN_SCHEMA_VERSION >= 20,
        "FIN_SCHEMA_VERSION nesmie klesnúť pod 20 (V20 fin_payment_link, WI 276); \
         rásť môže — WI 289 nepridáva slot, stĺpec status existuje od V19"
    );
    const _: () = assert!(
        FIN_PROJECTION_VERSION >= 15,
        "FIN_PROJECTION_VERSION nesmie klesnúť pod 15; rásť môže — WI 289 nemení \
         definíciu obsahu (status je cache vo feede už od V19), len ju prepočítava"
    );

    // Rebrík je súvislý `1..=FIN_SCHEMA_VERSION` (D-62): medzera alebo duplicita
    // by praskli skôr ako pri merge.
    let versions: Vec<i64> = node::modules::finance::FINANCE
        .migrations()
        .iter()
        .map(|m| m.version)
        .collect();
    let expected: Vec<i64> = (1..=FIN_SCHEMA_VERSION).collect();
    assert_eq!(
        versions, expected,
        "rebrík migrácií musí byť súvislý 1..={} (D-62)",
        FIN_SCHEMA_VERSION
    );

    // `OP_TYPES` ako dolná hranica (47 od WI 278): WI 289 nepridáva operáciu.
    let src = include_str!("../src/modules/finance.rs");
    let after = src
        .split("const OP_TYPES: [&str; ")
        .nth(1)
        .expect("deklarácia `const OP_TYPES: [&str; N]` musí existovať");
    let declared: usize = after
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .parse()
        .expect("dĺžka poľa je číslo");
    assert!(
        declared >= 47,
        "OP_TYPES nesmie klesnúť pod 47 (book_setting_set, WI 278); WI 289 nepridáva operáciu"
    );

    // Zdrojová stráž zmenených súborov: WI 289 **nepridáva** migračnú konštantu.
    // `book_setting.rs` (hák prepočtu) nesmie obsahovať žiadnu; `expenses.rs`
    // smie obsahovať **práve** predexistujúcu `MIGRATION_V19` (slot 19, D-153)
    // — žiadnu ďalšiu, lebo nový slot by bol migrácia, ktorú karta zakazuje.
    let bs = include_str!("../src/modules/finance/book_setting.rs");
    assert!(
        !bs.contains("const MIGRATION_V"),
        "book_setting.rs nesmie obsahovať migračnú konštantu — status existuje od V19"
    );
    assert!(
        !bs.contains("FIN_SCHEMA_VERSION:") && !bs.contains("FIN_PROJECTION_VERSION:"),
        "book_setting.rs nesmie definovať ani prepisovať verzie modulu"
    );
    let ex = include_str!("../src/modules/finance/expenses.rs");
    let count = ex.matches("const MIGRATION_V").count();
    assert_eq!(
        count, 1,
        "expenses.rs smie obsahovať práve jednu migračnú konštantu (MIGRATION_V19); \
         WI 289 nepridáva slot — namerané {count}"
    );
    assert!(
        ex.contains("pub const MIGRATION_V19"),
        "jediná migračná konštanta expenses.rs je predexistujúca V19 (D-153)"
    );
}

// --- 7. nečlen: 404 read, 404 write, fail-closed -----------------------------

/// Odmietnutie **členstva** sa WI 289 **nezmenilo**: nečlen číta → 404
/// `book_not_found`, nečlen píše → 404 `book_not_found` (existencia cudzej
/// knihy sa netvrdí ani nepopiera). Nikdy 400/409/422 pre členstvo — tvarová
/// chyba nesmie nahradiť odmietnutie prístupu (D-64).
#[tokio::test]
async fn wi289_neclen_404_read_404_write_fail_closed() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, _hex) = book(&app, &shared, "wi289-neclen").await;

    // **Cudzí člen** inej knihy — má platný token, len nie do tejto knihy.
    let (_cudzi_id, cudzi) = make_session(&shared, "wi289-cudzí", &[&seed_for("wi289-cudzí")]);

    let (status, resp) = get_settings(&app, &cudzi, &book_id).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "nečlen číta => 404: {resp}");
    assert_eq!(resp["code"], "book_not_found", "hlasný kód: {resp}");

    let (status, resp) = put_setting(&app, &cudzi, &book_id, KEY_REQUIRED_APPROVERS, "3").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "nečlen píše => 404: {resp}");
    assert_eq!(resp["code"], "book_not_found", "hlasný kód: {resp}");

    // fail-closed: členstvo sa neodmieta tvarovou chybou (400/409/422) —
    // obe dvere sú 404, nikdy iné ≥400
    assert_eq!(
        status.as_u16(),
        404,
        "odmietnutie členstva je 404 `book_not_found`, nikdy ≥400 inak: {resp}"
    );

    // člen bez manažérskej role: 403 `not_manager` — nie 404, nie tvarová chyba
    let reader = add_member(&app, &shared, &owner, &book_id, "wi289-reader", "reader").await;
    let (status, resp) = put_setting(&app, &reader, &book_id, KEY_REQUIRED_APPROVERS, "3").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "reader píše => 403: {resp}");
    assert_eq!(resp["code"], "not_manager", "hlasný kód: {resp}");
    // čítanie mu patrí (rovnaké dvere ako WI 278)
    let (status, _resp) = get_settings(&app, &reader, &book_id).await;
    assert_eq!(status, StatusCode::OK, "reader číta => 200");
}
