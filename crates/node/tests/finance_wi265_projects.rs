#![cfg(feature = "module-finance")]
//! **F20.3 (WI 265):** projekty a nákladové strediská — migrácia V18,
//! operácie `project_create`/`project_update`, aditívne väzbové pole
//! `project_id` na transakciách, REST
//! `GET|POST /m/finance/books/{b}/projects` a `GET|PUT …/{id}`.
//!
//! Karta: projekt je **rozmer účelu** (zákazka, vozidlo), nie druh výdavku —
//! preto samostatná entita s košom, nie ďalší slovník. Peniaze sú i64 minor
//! units (D-35); na drôť idú ako reťazce (D-68).
//!
//! Čo tento súbor dokazuje:
//! - **ladder (D-62):** verzie migrácií sú súvislé `1..=FIN_SCHEMA_VERSION`
//!   (s V18), `fin_project` existuje s 6 stĺpcami, je **STRICT** (SQLite
//!   odmietne INTEGER v TEXT stĺpci) a `CHECK(kind …)` odmietne cudzí druh;
//!   `fin_transaction` má aditívny stĺpec `project_id`;
//! - unikátne meno je **druhovo citlivé a case-insensitive**: v tom istom
//!   druhu 409 `project_name_exists`, v inom druhu obe prejdú;
//! - kôš meno **uvoľní** (D-09: parciálny index), editácia v koši 409
//!   `project_trashed`, obnova `trashed_on: null`;
//! - `kind` je nemenný (409 `project_kind_immutable`);
//! - väzba transakcie: happy path (create persistuje, update nastaví aj
//!   vymaže), neznámy projekt 404 `project_not_found`, projekt v koši
//!   **týž** 404 (karta pozná jeden kód — referencia vedie do nikam);
//! - agregát detailu (`tx_count`, `income_minor`, `expense_minor`) počíta
//!   **živé a nie-void** transakcie a znamienkovou konvenciou sa zhoduje s
//!   dashboardom (income kladný, expense záporný súčet);
//! - matica rolí (D-37): Účtovník zapisuje, Člen nie (403 `not_member`),
//!   Čitateľ číta (200);
//! - `ROUTES` a `REST_RIGHTS` obsahujú práve tieto štyri cesty (presný
//!   súpis, nie `contains`);
//! - výpis: filter `kind`, `q` (názov **alebo** poznámka), `include_trashed`,
//!   keyset `(name, project_id)` ASC bez prekryvu strán.
//!
//! Vzor harnessu: `finance_wi262_invoices.rs` — pomôcky sú zámerne
//! identické (integračné testy zdieľajú crate, jeden spôsob prístupu k
//! routám).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::modules::{Module, RestRight};
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi262_invoices.rs`) -------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi265-test-media")),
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

/// Deterministické semeno z názvu — inak si dve knihy založia ten istý
/// device kľúč a `attest_device_key` spadne na `DeviceKeyTaken`.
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

/// `(book_id, token)` — Vlastník knihy. `template: empty`: projekt
/// **nepotrebuje účet** (je to rozmer, nie pohyb peňazí); transakcie si
/// účet vytvoria až v agregátovom teste.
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
    (resp["book"]["book_id"].as_str().unwrap().to_string(), token)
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

// --- pomôcky pre projekty ---------------------------------------------------

fn projects_url(book_id: &str) -> String {
    format!("/m/finance/books/{book_id}/projects")
}

async fn make_project(
    app: &axum::Router,
    token: &str,
    url: &str,
    kind: &str,
    name: &str,
) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        url,
        Some(token),
        Some(json!({"kind": kind, "name": name})),
    )
    .await
}

/// Vytvor projekt a vráti jeho `project_id` (pádne s telom odpovede).
async fn project_id_of(
    app: &axum::Router,
    token: &str,
    url: &str,
    kind: &str,
    name: &str,
) -> String {
    let (status, resp) = make_project(app, token, url, kind, name).await;
    assert_eq!(status, StatusCode::CREATED, "projekt {name}: {resp}");
    resp["project_id"].as_str().unwrap().to_string()
}

async fn make_account_rest(app: &axum::Router, token: &str, book_id: &str, name: &str) -> String {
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

/// Telo `POST …/transactions`: `amount` je reťazec hlavnej jednotky —
/// uzol ho prevádza na i64 minor units podľa škály účtu (D-35).
/// `project_id`/`status` len keď prišli (absencia = pole sa netýka, D-64).
fn txn_body(
    account_id: &str,
    date: &str,
    amount: &str,
    project_id: Option<&str>,
    status: Option<&str>,
) -> Value {
    let mut body = json!({"account_id": account_id, "date": date, "amount": amount});
    if let Some(p) = project_id {
        body["project_id"] = json!(p);
    }
    if let Some(s) = status {
        body["status"] = json!(s);
    }
    body
}

/// Vytvor transakciu RESTom; vráti `tx_id`.
async fn make_txn(app: &axum::Router, token: &str, book_id: &str, body: Value) -> String {
    let (status_code, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(token),
        Some(body),
    )
    .await;
    assert_eq!(status_code, StatusCode::CREATED, "transakcia: {resp}");
    resp["tx_id"].as_str().unwrap().to_string()
}

// --- migrácia ---------------------------------------------------------------

/// **Ladder (D-62) + V18 + STRICT.** Súvislosť verzií a to, že V18 skutočne
/// vytvorila `fin_project` so 6 stĺpcami, pridala aditívny `project_id` na
/// `fin_transaction` a vytvorila druhovo citlivý unikátny index.
#[tokio::test]
async fn ladder_suvysly_1_a_18_a_tabulky_strict() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_book_id, _token) = book(&app, &shared, "wi265-migracia").await;

    let versions: Vec<i64> = finance::FINANCE
        .migrations()
        .iter()
        .map(|m| m.version)
        .collect();
    let expected: Vec<i64> = (1..=finance::FIN_SCHEMA_VERSION).collect();
    assert_eq!(
        versions,
        expected,
        "ladder musí byť súvislý 1..={} (D-62): {versions:?}",
        finance::FIN_SCHEMA_VERSION
    );
    // Konštantné tvrdenie patrí do `const` bloku: vyhodnotí sa pri
    // kompilácii a nie je to test, ktorý nemože zlyhať.
    const _: () = assert!(
        finance::FIN_SCHEMA_VERSION >= 18,
        "deklarácia nesmie zaostať za aplikovanou V18 (projekty)"
    );

    let applied = q_i64(
        &shared,
        "SELECT COUNT(*) FROM module_schema WHERE module_id = 'finance' AND version = 18 AND state = 'applied'",
        &[],
    );
    assert_eq!(applied, 1, "migrácia V18 (projekty) musí byť aplikovaná");

    let cols = q_i64(
        &shared,
        "SELECT COUNT(*) FROM pragma_table_info('fin_project')",
        &[],
    );
    assert_eq!(cols, 6, "fin_project musí mať 6 stĺpcov (karta F20.3)");

    // **Aditívny stĺpec** na transakciách — staré stĺpce sa nemenia,
    // pribudol práve `project_id`.
    let pid = q_i64(
        &shared,
        "SELECT COUNT(*) FROM pragma_table_info('fin_transaction') WHERE name = 'project_id'",
        &[],
    );
    assert_eq!(
        pid, 1,
        "fin_transaction musí mať aditívny stĺpec project_id"
    );

    // **STRICT:** SQLite odmietne INTEGER v TEXT stĺpci — dôkaz, že DDL je
    // STRICT (rovnaký dôkazový mechanizmus ako pri faktúrach).
    let strict = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute(
                "INSERT INTO fin_project (book_id, project_id, kind, name) \
                 VALUES ('b', 'p', 'project', X'41')",
                [],
            )
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default()
    };
    assert!(
        strict.contains("TEXT"),
        "STRICT tabuľka musela odmietnuť BLOB v TEXT stĺpci, prišlo: {strict}"
    );

    // **CHECK(kind)** je súčasťou DDL: cudzí druh nesmie prejsť ani pri
    // priamomápise do projekcie — teda aj keby niekto obišiel operácie.
    let check = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute(
                "INSERT INTO fin_project (book_id, project_id, kind, name) \
                 VALUES ('b2', 'p2', 'budget', 'X')",
                [],
            )
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default()
    };
    assert!(
        check.contains("CHECK"),
        "CHECK(kind IN …) musel odmietnuť cudzí druh, prišlo: {check}"
    );

    // Unikátny index z karty: **jeden** parciálny `(book_id, kind,
    // lower(name)) WHERE trashed_on IS NULL` — druhovo citlivý a
    // case-insensitive, kôš meno uvoľňuje (D-09).
    let uniq = q_i64(
        &shared,
        "SELECT COUNT(*) FROM pragma_index_list('fin_project') WHERE \"unique\" = 1 AND name = 'fin_project_name'",
        &[],
    );
    assert_eq!(uniq, 1, "unikátny index na meno projektu chýba");
    // Parciálna podmienka je súčasťou kontraktu: bez `trashed_on IS NULL`
    // by koš meno neuvoľnil.
    let ddl = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.read_conn()
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type='index' AND name='fin_project_name'",
                [],
                |r| r.get::<_, String>(0),
            )
            .unwrap_or_default()
    };
    assert!(
        ddl.contains("kind") && ddl.contains("lower(name)") && ddl.contains("trashed_on IS NULL"),
        "index musí byť (book_id, kind, lower(name)) WHERE trashed_on IS NULL: {ddl}"
    );
}

// --- životný cyklus projektu -------------------------------------------------

/// Happy path: projekt aj nákladové stredisko; odpoveď obsahuje **projekciu**
/// (trimnuté meno), nie echo tela.
#[tokio::test]
async fn create_projekt_a_nakladove_stredisko() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi265-create").await;
    let url = projects_url(&book_id);

    let (status, resp) = call(
        &app,
        Method::POST,
        &url,
        Some(&token),
        Some(json!({"kind": "project", "name": "  Rekonstrukcia  ", "note": "faza 1"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{resp}");
    let id = resp["project_id"].as_str().unwrap();
    assert_eq!(
        resp["project"]["name"].as_str(),
        Some("Rekonstrukcia"),
        "{resp}"
    );
    assert_eq!(resp["project"]["kind"].as_str(), Some("project"));
    assert_eq!(resp["project"]["note"].as_str(), Some("faza 1"));
    assert_eq!(resp["project"]["trashed_on"], Value::Null);

    let (status, resp) = make_project(&app, &token, &url, "cost_center", "Kancelaria").await;
    assert_eq!(status, StatusCode::CREATED, "{resp}");
    assert_eq!(resp["project"]["kind"].as_str(), Some("cost_center"));

    // Detail existuje a agregát je nulový (žiadne viazané transakcie).
    let (status, resp) = call(
        &app,
        Method::GET,
        &format!("{url}/{id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    assert_eq!(resp["aggregate"]["tx_count"].as_i64(), Some(0));
    assert_eq!(resp["aggregate"]["income_minor"].as_str(), Some("0"));
    assert_eq!(resp["aggregate"]["expense_minor"].as_str(), Some("0"));

    // Detail neexistujúceho: 404 `project_not_found`.
    let ghost = "00000000-0000-4000-8000-0000000000ff";
    let (status, resp) = call(
        &app,
        Method::GET,
        &format!("{url}/{ghost}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{resp}");
    assert_eq!(resp["code"].as_str(), Some("project_not_found"));
}

/// Meno je unikátne **v druhu a bez ohľadu na veľkosť písmen**; v inom
/// druhu sa opakuje voľne (karta: projekt a nákladové stredisko sú dve
/// entity, index je druhovo citlivý — M1 #3237 vzor faktúr).
#[tokio::test]
async fn duplicitne_meno_v_druhu_409_rozny_druh_ok() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi265-dup").await;
    let url = projects_url(&book_id);

    let (status, resp) = make_project(&app, &token, &url, "project", "Domy").await;
    assert_eq!(status, StatusCode::CREATED, "{resp}");

    // Ten istý druh, iné písmená → kolízia (lower(name) v indexe).
    let (status, resp) = make_project(&app, &token, &url, "project", "DOMY").await;
    assert_eq!(status, StatusCode::CONFLICT, "{resp}");
    assert_eq!(resp["code"].as_str(), Some("project_name_exists"));

    // Iný druh, to isté meno → **oba** prejdú.
    let (status, resp) = make_project(&app, &token, &url, "cost_center", "Domy").await;
    assert_eq!(status, StatusCode::CREATED, "{resp}");
    let (status, resp) = make_project(&app, &token, &url, "cost_center", "domY").await;
    assert_eq!(status, StatusCode::CONFLICT, "{resp}");
    assert_eq!(resp["code"].as_str(), Some("project_name_exists"));

    // Premenovanie na obsadené meno v tom istom druhu je tiež kolízia;
    // meno samého seba nie je duplicita.
    let id = project_id_of(&app, &token, &url, "project", "Zahrada").await;
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("{url}/{id}"),
        Some(&token),
        Some(json!({"name": "DOMY"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{resp}");
    assert_eq!(resp["code"].as_str(), Some("project_name_exists"));
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("{url}/{id}"),
        Some(&token),
        Some(json!({"name": "Zahrada"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("{url}/{id}"),
        Some(&token),
        Some(json!({"name": "zahrada"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "vlastné meno nie je duplicita: {resp}"
    );
}

/// **Kôš (D-09/F18c):** `trashed_on` nastaviť → editácia v koši 409
/// `project_trashed` → obnova `null` → meno uvoľnené pre nový projekt.
#[tokio::test]
async fn kos_uvolni_meno_a_obnova() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi265-kos").await;
    let url = projects_url(&book_id);
    let id = project_id_of(&app, &token, &url, "project", "Parkovanie").await;

    // Vyhadz.
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("{url}/{id}"),
        Some(&token),
        Some(json!({"trashed_on": "2026-02-01"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    assert_eq!(resp["project"]["trashed_on"].as_str(), Some("2026-02-01"));

    // Editácia v koši je 409.
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("{url}/{id}"),
        Some(&token),
        Some(json!({"name": "Parkovanie II"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{resp}");
    assert_eq!(resp["code"].as_str(), Some("project_trashed"));

    // Meno je uvoľnené — nový projekt s ním prejde (parciálny index).
    let (status, resp) = make_project(&app, &token, &url, "project", "Parkovanie").await;
    assert_eq!(status, StatusCode::CREATED, "kos musi uvolnit meno: {resp}");
    let fresh = resp["project_id"].as_str().unwrap().to_string();

    // Obnova do obsadeného mena je konflikt (brána pred DB `UNIQUE`):
    // živé meno patrí novému projektu, starý sa nemôže vrátiť.
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("{url}/{id}"),
        Some(&token),
        Some(json!({"trashed_on": null})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "obnova do obsadeneho mena: {resp}"
    );
    assert_eq!(resp["code"].as_str(), Some("project_name_exists"));

    // Po premenovaní nového projektu sa starý obnoviť dá.
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("{url}/{fresh}"),
        Some(&token),
        Some(json!({"name": "Parkovanie P"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("{url}/{id}"),
        Some(&token),
        Some(json!({"trashed_on": null})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    assert_eq!(resp["project"]["trashed_on"], Value::Null);
}

/// **`kind` je nemenný** (karta): zmena druhu 409, potvrdenie toho istého
/// druhu prejde a nič neprepíše.
#[tokio::test]
async fn kind_immutable() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi265-kind").await;
    let url = projects_url(&book_id);
    let id = project_id_of(&app, &token, &url, "project", "Linka").await;

    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("{url}/{id}"),
        Some(&token),
        Some(json!({"kind": "cost_center"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{resp}");
    assert_eq!(resp["code"].as_str(), Some("project_kind_immutable"));

    // Potvrdenie rovnakého druhu je no-op, nie zmena.
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("{url}/{id}"),
        Some(&token),
        Some(json!({"kind": "project", "note": "len potvrdenie"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    assert_eq!(resp["project"]["kind"].as_str(), Some("project"));
    assert_eq!(resp["project"]["note"].as_str(), Some("len potvrdenie"));
}

// --- väzba transakcie -------------------------------------------------------

/// Happy path: `txn_create` s `project_id` persistuje; `txn_update` nastaví
/// iný projekt aj **vymaže** (`null`).
#[tokio::test]
async fn viazba_txn_create_persistuje_update_nastavi_a_vymaze() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi265-bind").await;
    let url = projects_url(&book_id);
    let acct = make_account_rest(&app, &token, &book_id, "Bezny").await;
    let p1 = project_id_of(&app, &token, &url, "project", "Stavba").await;
    let p2 = project_id_of(&app, &token, &url, "cost_center", "Dialnica").await;

    let tx = make_txn(
        &app,
        &token,
        &book_id,
        txn_body(&acct, "2026-03-01", "10.00", Some(&p1), None),
    )
    .await;
    let stored = q_text(
        &shared,
        "SELECT project_id FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
        &[&book_id, &tx],
    );
    assert_eq!(
        stored.as_deref(),
        Some(p1.as_str()),
        "create musí persistovať project_id"
    );

    // update: nastavenie na iný projekt.
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/transactions/{tx}"),
        Some(&token),
        Some(json!({"project_id": p2})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    let stored = q_text(
        &shared,
        "SELECT project_id FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
        &[&book_id, &tx],
    );
    assert_eq!(stored.as_deref(), Some(p2.as_str()));

    // update: vymazanie (`null`) — D-64, absencia by nothing nemenila.
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/transactions/{tx}"),
        Some(&token),
        Some(json!({"project_id": null})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    let stored = q_text(
        &shared,
        "SELECT project_id FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
        &[&book_id, &tx],
    );
    assert_eq!(stored, None, "null musí vymazať väzbu na SQL NULL");

    // Absencia poľa väzbu **nemení** (D-64).
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/transactions/{tx}"),
        Some(&token),
        Some(json!({"project_id": p1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/transactions/{tx}"),
        Some(&token),
        Some(json!({"note": "bez pola project_id"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    let stored = q_text(
        &shared,
        "SELECT project_id FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
        &[&book_id, &tx],
    );
    assert_eq!(
        stored.as_deref(),
        Some(p1.as_str()),
        "absencia nesmie vymazať"
    );
}

/// Neznámy projekt aj projekt **v koši** = tá istá chyba viazania:
/// 404 `project_not_found` (karta F20.3 pozná jeden kód; vzor
/// `counterparty_not_found` pri faktúrach). Odviazanie (`null`) kôš
/// nesmie brániť.
#[tokio::test]
async fn viazba_neznamy_a_v_kosi_404() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi265-bind404").await;
    let url = projects_url(&book_id);
    let acct = make_account_rest(&app, &token, &book_id, "Bezny").await;

    // (a) neznámy UUID.
    let ghost = "00000000-0000-4000-8000-0000000000fe";
    let mut body = json!({"account_id": acct, "date": "2026-03-01", "amount": "1.00"});
    body["project_id"] = json!(ghost);
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{resp}");
    assert_eq!(resp["code"].as_str(), Some("project_not_found"));

    // (b) projekt v koši.
    let p = project_id_of(&app, &token, &url, "project", "Dovrsena").await;
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("{url}/{p}"),
        Some(&token),
        Some(json!({"trashed_on": "2026-03-02"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({"account_id": acct, "date": "2026-03-03", "amount": "1.00", "project_id": p})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{resp}");
    assert_eq!(resp["code"].as_str(), Some("project_not_found"));

    // (c) txn_update na neznámy projekt — tiež 404.
    let tx = make_txn(
        &app,
        &token,
        &book_id,
        txn_body(&acct, "2026-03-04", "2.00", None, None),
    )
    .await;
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/transactions/{tx}"),
        Some(&token),
        Some(json!({"project_id": ghost})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{resp}");
    assert_eq!(resp["code"].as_str(), Some("project_not_found"));

    // (d) **odviazanie** (`null`) nesmie zlyhať ani pri neznámom — brána sa
    // volá len pre nenulovú hodnotu (rovnaká konvencia ako `category_id`).
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/transactions/{tx}"),
        Some(&token),
        Some(json!({"project_id": null})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "odviazanie musi prejst: {resp}");
}

/// **Agregát detailu:** živé, nie-void transakcie; znamienková konvencia
/// dashboardu (income kladný súčet, expense **záporný** súčet); peniaze
/// ako reťazce (D-68).
#[tokio::test]
async fn agregat_detailu_zive_a_nie_void() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi265-agregat").await;
    let url = projects_url(&book_id);
    let acct = make_account_rest(&app, &token, &book_id, "Bezny").await;
    let p = project_id_of(&app, &token, &url, "project", "Zakazka").await;

    // Živé: +50.00, −30.00, −20.00 → income 5000, expense −5000, count 3.
    make_txn(
        &app,
        &token,
        &book_id,
        txn_body(&acct, "2026-04-01", "50.00", Some(&p), None),
    )
    .await;
    make_txn(
        &app,
        &token,
        &book_id,
        txn_body(&acct, "2026-04-02", "-30.00", Some(&p), None),
    )
    .await;
    make_txn(
        &app,
        &token,
        &book_id,
        txn_body(&acct, "2026-04-03", "-20.00", Some(&p), None),
    )
    .await;
    // Void sem nepatrí.
    make_txn(
        &app,
        &token,
        &book_id,
        txn_body(&acct, "2026-04-04", "-99.00", Some(&p), Some("void")),
    )
    .await;
    // V koši tiež nie (DELETE = trash, D-09).
    let trashed_tx = make_txn(
        &app,
        &token,
        &book_id,
        txn_body(&acct, "2026-04-05", "-77.00", Some(&p), None),
    )
    .await;
    let (status, resp) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/transactions/{trashed_tx}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    // Viazané na INÝ projekt sa nepočítajú sem.
    let other = project_id_of(&app, &token, &url, "project", "Ina").await;
    make_txn(
        &app,
        &token,
        &book_id,
        txn_body(&acct, "2026-04-06", "1000.00", Some(&other), None),
    )
    .await;

    let (status, resp) = call(&app, Method::GET, &format!("{url}/{p}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    let agg = &resp["aggregate"];
    assert_eq!(agg["tx_count"].as_i64(), Some(3), "{resp}");
    assert_eq!(agg["income_minor"].as_str(), Some("5000"), "{resp}");
    assert_eq!(agg["expense_minor"].as_str(), Some("-5000"), "{resp}");
}

// --- práva ------------------------------------------------------------------

/// **Matica rolí (D-37):** projekty zapisuje Vlastník/Správca/**Účtovník**
/// (karta F20.3: matica faktúr); Člen ani Čitateľ nie. Čitateľ **číta**.
#[tokio::test]
async fn matica_rol_projekty() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi265-roles").await;
    let url = projects_url(&book_id);
    let id = project_id_of(&app, &token, &url, "project", "Matica").await;

    for role in ["accountant", "member", "reader"] {
        let user = format!("wi265-{role}");
        let (_sid, tok) = make_session(&shared, &user, &[]);
        let (status, body) = call(
            &app,
            Method::POST,
            &format!("/m/finance/books/{book_id}/members"),
            Some(&token),
            Some(json!({"account": user, "role": role})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{role}: {body}");

        let (status, body) = make_project(&app, &tok, &url, "project", &format!("P-{role}")).await;
        if role == "accountant" {
            assert_eq!(
                status,
                StatusCode::CREATED,
                "účtovník smie zapisovať: {body}"
            );
        } else {
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "{role} nesmie zapisovať: {body}"
            );
            assert_eq!(body["code"].as_str(), Some("not_member"), "{role}: {body}");
        }

        let (status, body) = call(
            &app,
            Method::PUT,
            &format!("{url}/{id}"),
            Some(&tok),
            Some(json!({"note": format!("poznamka-{role}")})),
        )
        .await;
        if role == "accountant" {
            assert_eq!(status, StatusCode::OK, "účtovník smie updatovať: {body}");
        } else {
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "{role} nesmie updatovať: {body}"
            );
            assert_eq!(body["code"].as_str(), Some("not_member"), "{role}: {body}");
        }

        // Čítanie: Čitateľ áno, ostatní tiež.
        let (status, body) = call(&app, Method::GET, &url, Some(&tok), None).await;
        assert_eq!(status, StatusCode::OK, "{role} smie čítať projekty: {body}");
        let (status, body) =
            call(&app, Method::GET, &format!("{url}/{id}"), Some(&tok), None).await;
        assert_eq!(status, StatusCode::OK, "{role} smie čítať detail: {body}");
    }
}

// --- tabuľky trás -----------------------------------------------------------

/// Metóda ako reťazec — `Method` nie je `Copy`, takže sa porovnáva textovo.
fn method_name(m: &Method) -> &str {
    m.as_str()
}

/// **Presný súpis, nie `contains`:** `ROUTES` a `REST_RIGHTS` musia obsahovať
/// práve štyri project-cesty a žiadnu navyše. Globálnu zhodu strážia
/// `wi203_router_and_routes_table_match_exactly_finance` a
/// `m131_route_table_and_declared_rights_match_exactly` — tento test hovorí,
/// že projekty v nich **sú** a s očakávanými právami.
#[test]
fn routes_a_rights_obsahuju_projekty_presne() {
    let want = [
        ("/m/finance/books/{b}/projects", "GET"),
        ("/m/finance/books/{b}/projects", "POST"),
        ("/m/finance/books/{b}/projects/{id}", "GET"),
        ("/m/finance/books/{b}/projects/{id}", "PUT"),
    ];
    for (path, m) in want {
        assert!(
            finance::ROUTES
                .iter()
                .any(|(p, rm)| *p == path && method_name(rm) == m),
            "ROUTES musí obsahovať {m} {path}"
        );
    }
    let project_routes: Vec<&(&str, Method)> = finance::ROUTES
        .iter()
        .filter(|(p, _)| p.contains("/projects"))
        .collect();
    assert_eq!(
        project_routes.len(),
        4,
        "projekty majú práve štyri cesty: {project_routes:?}"
    );

    let specs: Vec<_> = finance::REST_RIGHTS
        .iter()
        .filter(|s| s.path.contains("/projects"))
        .collect();
    assert_eq!(specs.len(), 4, "REST_RIGHTS musí deklarovať štyri cesty");
    for s in &specs {
        assert!(
            matches!(s.right, RestRight::Authenticated),
            "právo cesty {} je Authenticated (o roli v knihe rozhoduje modul): {:?}",
            s.path,
            s.right
        );
    }
    for (path, m) in want {
        assert!(
            specs.iter().any(|s| s.path == path && s.method == m),
            "REST_RIGHTS musí deklarovať {m} {path}"
        );
    }
}

// --- výpis ------------------------------------------------------------------

/// Filtre `kind` a `q` (podreťazec v **názve** alebo v **poznámke**),
/// `include_trashed` a keyset `(name, project_id)` **vzostupne** bez
/// prekryvu strán (žiadny `OFFSET`).
#[tokio::test]
async fn vypis_filtre_a_keyset_bez_prekryvu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi265-list").await;
    let url = projects_url(&book_id);
    for name in ["Alfa", "Bravo", "Charlie"] {
        let id = project_id_of(&app, &token, &url, "project", name).await;
        if name == "Bravo" {
            let (status, resp) = call(
                &app,
                Method::PUT,
                &format!("{url}/{id}"),
                Some(&token),
                Some(json!({"note": "poplatky za dialnicu"})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{resp}");
        }
    }
    make_project(&app, &token, &url, "cost_center", "Delta").await;
    let trashed = project_id_of(&app, &token, &url, "project", "Epsilon").await;
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("{url}/{trashed}"),
        Some(&token),
        Some(json!({"trashed_on": "2026-05-01"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{resp}");

    // Štandardný výpis: živé, oba druhy, vzostupne podľa mena.
    let (status, body) = call(&app, Method::GET, &url, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let names: Vec<&str> = body["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Alfa", "Bravo", "Charlie", "Delta"], "{body}");

    // `kind=cost_center` — len Delta.
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("{url}?kind=cost_center"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["projects"].as_array().unwrap().len(), 1);
    assert_eq!(body["projects"][0]["name"].as_str(), Some("Delta"));

    // `q` hľadá v názve **alebo** poznámke.
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("{url}?q=dialnic"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["projects"].as_array().unwrap().len(), 1);
    assert_eq!(body["projects"][0]["name"].as_str(), Some("Bravo"));

    // `include_trashed=1` vráti aj Epsilon.
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("{url}?include_trashed=1"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["projects"].as_array().unwrap().len(), 5);

    // Keyset: strana 1 = (Alfa, Bravo), strana 2 pokračuje za Bravom —
    // žiadny riadok sa neopakuje ani nevynechá.
    let (status, p1) = call(
        &app,
        Method::GET,
        &format!("{url}?limit=2"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{p1}");
    assert_eq!(p1["has_more"].as_bool(), Some(true));
    let items1 = p1["projects"].as_array().unwrap();
    assert_eq!(items1.len(), 2);
    let after_name = items1[1]["name"].as_str().unwrap();
    let after_id = items1[1]["project_id"].as_str().unwrap();
    let (status, p2) = call(
        &app,
        Method::GET,
        &format!("{url}?limit=2&after_name={after_name}&after_id={after_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{p2}");
    let items2 = p2["projects"].as_array().unwrap();
    assert_eq!(items2[0]["name"].as_str(), Some("Charlie"), "{p2}");
    assert_eq!(items2[1]["name"].as_str(), Some("Delta"), "{p2}");
    assert_eq!(p2["has_more"].as_bool(), Some(false));

    // **D-64:** pomýlené meno parametra sa nesmie ticho ignorovať —
    // `after_date` je keyset z iných výpisov, klient by dostal prvú
    // stranu a myslel by si, že stránkuje.
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("{url}?after_date=2026-01-01"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"].as_str(), Some("unknown_query_param"));
}

// --- WI 443 (časť B): agregát detailu vylučuje nohy prevodu ------------------
//
// Projektový agregát (`tx_count`, `income_minor`, `expense_minor`) počíta
// to isté čo dashboard: noha s **živou** väzbou v `fin_transfer_link` nie
// je príjem ani výdavok. Predikát nie je prepísaný — oba dopyty zdieľajú
// `transfer_link::EXCLUDE_LIVE_TRANSFER_LEGS` (D-37). Testy menujú
// mechanizmus: cross-book `txn_transfer` a pár z importu (`txn_create` +
// `transfer_link`, jedna kniha).

/// tx_id nohy podľa sumy — import neodpovedá id, suma je vo fixtúre
/// unikátna. Jednoriadkový lookup: žiadne `Vec` proti `ORDER BY uuid`,
/// teda žiadna flaky pasca.
fn q_txid(shared: &SharedStore, book_id: &str, amount: i64) -> String {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(
            "SELECT tx_id FROM fin_transaction WHERE book_id = ?1 AND amount = ?2",
            rusqlite::params![book_id, amount],
            |r| r.get::<_, String>(0),
        )
        .unwrap_or_else(|e| panic!("noha {amount} v knihe {book_id}: {e}"))
}

/// **Mechanizmus cross-book (`txn_transfer`):** nohy prevodu viazané na
/// projekt (v zdrojovej aj cieľovej knihe) nesmú v agregáte detailu
/// vytvoriť príjem ani výdavok. `NewTransfer` pole `project_id` nepozná —
/// väzbu nastaví `txn_update` (D-64).
#[tokio::test]
async fn agregat_detailu_vyluci_prevod_cross_book() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_a, token) = book(&app, &shared, "wi443-agg-xfer").await;
    // druhá kniha toho istého ownera — prevod potrebuje právo v oboch
    let (status, resp) = call(
        &app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        Some(json!({"name": "wi443-agg-xfer-B", "template": "empty"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha B: {resp}");
    let book_b = resp["book"]["book_id"].as_str().unwrap().to_string();

    let acct_a = make_account_rest(&app, &token, &book_a, "Ucet A").await;
    let acct_b = make_account_rest(&app, &token, &book_b, "Ucet B").await;
    let url_a = projects_url(&book_a);
    let url_b = projects_url(&book_b);
    let p_a = project_id_of(&app, &token, &url_a, "project", "Zdroj").await;
    let p_b = project_id_of(&app, &token, &url_b, "project", "Ciel").await;

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(&token),
        Some(json!({
            "account_id": acct_a,
            "to_book_id": book_b,
            "to_account_id": acct_b,
            "date": "2026-04-01",
            "amount": "500.00",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prevod: {resp}");
    let tx_from = resp["tx_id_from"].as_str().unwrap().to_string();
    let tx_to = resp["tx_id_to"].as_str().unwrap().to_string();

    // obe nohy viažeme na projekt svojej knihy — väzba je to, čo agregát
    // vôbec vidí; vylúčenie musí platiť aj tak
    for (book, tx, p) in [(&book_a, &tx_from, &p_a), (&book_b, &tx_to, &p_b)] {
        let (status, resp) = call(
            &app,
            Method::PUT,
            &format!("/m/finance/books/{book}/transactions/{tx}"),
            Some(&token),
            Some(json!({"project_id": p})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "viazba nohy na projekt: {resp}");
    }

    // agregát v oboch knihách: noha prevodu nie je príjem ani výdavok
    for (url, p, strana) in [(&url_a, &p_a, "zdrojová"), (&url_b, &p_b, "cieľová")] {
        let (status, resp) = call(&app, Method::GET, &format!("{url}/{p}"), Some(&token), None).await;
        assert_eq!(status, StatusCode::OK, "{resp}");
        let agg = &resp["aggregate"];
        assert_eq!(agg["tx_count"].as_i64(), Some(0), "{strana} noha prevodu sa nepočíta: {resp}");
        assert_eq!(agg["income_minor"].as_str(), Some("0"), "{resp}");
        assert_eq!(agg["expense_minor"].as_str(), Some("0"), "{resp}");
    }

    // kontrola, že nula nie je pre absenciu údajov: živá transakcia na tom
    // istom projekte sa počíta normálne
    make_txn(&app, &token, &book_a, txn_body(&acct_a, "2026-04-02", "120.00", Some(&p_a), None)).await;
    let (status, resp) = call(&app, Method::GET, &format!("{url_a}/{p_a}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    let agg = &resp["aggregate"];
    assert_eq!(agg["tx_count"].as_i64(), Some(1), "{resp}");
    assert_eq!(agg["income_minor"].as_str(), Some("12000"), "{resp}");
}

/// **Mechanizmus import (`txn_create` + `transfer_link`, jedna kniha):** pár
/// z QIF importu viazaný na projekt sa do agregátu nedostane ani ako príjem,
/// ani ako výdavok. Kôš jednej nohy sadá na **obe** nohy aj obe väzby
/// (**WI 441 rez 2, prekážka 3** — stará veta „živá noha sa počíta“
/// pinovala fantóma: partnerova noha tej istej knihy sa po koši páru
/// počítala ako bežný príjem); obnova pár vráti a nohy sú opäť vylúčené.
/// Cross-book veta (`agregat_detailu_vyluci_prevod_cross_book`) platí
/// ďalej: partnerova noha v inej knihe žije, kým ju nemaže jej kanál.
#[tokio::test]
async fn agregat_detailu_vyluci_importny_par() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi443-agg-qif").await;
    let url = projects_url(&book_id);
    let bezny = make_account_rest(&app, &token, &book_id, "Bezny").await;
    make_account_rest(&app, &token, &book_id, "Terminovany").await;
    let p = project_id_of(&app, &token, &url, "project", "Dovoz").await;

    let qif = "!Type:Bank\nD04/01/2026\nT-500.00\nL[Terminovany]\n^\n";
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        Some(json!({"file": to_hex(qif.as_bytes()), "account_id": bezny})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "QIF commit: {resp}");
    assert_eq!(resp["transfers"], json!(1), "pár z importu: {resp}");

    // import projekt nepozná — obe nohy viažeme `txn_update`om
    let neg = q_txid(&shared, &book_id, -50000);
    let pos = q_txid(&shared, &book_id, 50000);
    for tx in [&neg, &pos] {
        let (status, resp) = call(
            &app,
            Method::PUT,
            &format!("/m/finance/books/{book_id}/transactions/{tx}"),
            Some(&token),
            Some(json!({"project_id": p})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "viazba nohy na projekt: {resp}");
    }

    // živá väzba oboch nôh: agregát je nula, nie ±500
    let (status, resp) = call(&app, Method::GET, &format!("{url}/{p}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    let agg = &resp["aggregate"];
    assert_eq!(agg["tx_count"].as_i64(), Some(0), "pár z importu sa nepočíta: {resp}");
    assert_eq!(agg["income_minor"].as_str(), Some("0"), "{resp}");
    assert_eq!(agg["expense_minor"].as_str(), Some("0"), "{resp}");

    // kôš zdrojovej nohy → v koši sú obe väzby **aj obe nohy** (WI 441
    // rez 2): agregát nesmie ukázať fantómnych +500 z partnerovej nohy
    let (status, resp) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/transactions/{neg}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "kôš nohy: {resp}");
    let (status, resp) = call(&app, Method::GET, &format!("{url}/{p}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    let agg = &resp["aggregate"];
    assert_eq!(agg["tx_count"].as_i64(), Some(0), "kôš páru zmazal obe nohy → bez fantóma: {resp}");
    assert_eq!(agg["income_minor"].as_str(), Some("0"), "{resp}");
    assert_eq!(agg["expense_minor"].as_str(), Some("0"), "{resp}");

    // obnova obnovuje pár inverzne → noha je opäť vylúčená
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions/{neg}/restore"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "návrat z koša: {resp}");
    let (status, resp) = call(&app, Method::GET, &format!("{url}/{p}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    let agg = &resp["aggregate"];
    assert_eq!(agg["tx_count"].as_i64(), Some(0), "obnova páru vylúči nohu znova: {resp}");
    assert_eq!(agg["income_minor"].as_str(), Some("0"), "{resp}");
}
