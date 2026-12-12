#![cfg(feature = "module-finance")]
//! WI 349 (F18k) **rez 2, časť A** — REST dvere nad asset doménou.
//!
//! Doména (`assets.rs`) je rez 1 a tento súbor ju **neprepisuje**: meria, že
//! REST dvere držia to, čo sľubuje karta rezu 2A —
//!
//! * `GET …/assets` vracia **len živé** (`trashed_at IS NULL`) a uzavretý
//!   majetok **sa zobrazuje** (`closed_at` ≠ kôš, rozhodnutie #4581),
//! * `GET …/assets/{a}` existuje a **po vyhodení žije ďalej** — zmeraný
//!   vzor `get_account`: detail nemá trashed filter, kôš skrýva zoznam,
//!   nie detail (reportované, nie vlastné rozhodnutie),
//! * `POST` **nepozná** `asset_id` — generuje ho uzol a vracia v `ack`
//!   (zmeraný vzor `create_account`),
//! * neznámy kľúč v tele = hlasný strojový kód `unknown_field` (WI 149/162,
//!   `CodedJson` + `deny_unknown_fields` — mechanizmus `rest_accounts.rs`),
//! * peniaze na drôte sú **reťazce** v minor jednotkách + `currency`
//!   (D-68/D-35, M2 #4759), `annual_rate` reťazec (skladovaný TEXT typ z
//!   rezu 1 sa na drôte nemení),
//! * `PUT` mení hodnotu; `expected_version` stará = 409; `value_minor` bez
//!   `anchor_on` = 422 `asset_update` (dvojica `Revalue`),
//! * `DELETE` je **kôš** (`trashed_at`), nie hard delete — riadok zostáva,
//!   mizne len zo zoznamu; `closed_at` sa nedotkne,
//! * rola: čítanie smie každý člen, zápis len Vlastník/Správca
//!   (403 `not_manager`), nečlen 404 `book_not_found` (fail-closed),
//! * `ROUTES`/`REST_RIGHTS` obsahujú práve šesť asset-ciest (presný súpis;
//!   globálnu zhodu router↔tabuľky strážia `wi203` a `m131`).
//!
//! **Mutačné dôkazy (D-125.2)** — vykonané pri vývoji, nie fikcia:
//! 1. vypnutie `require_action(… "asset_create")` v `create_asset` →
//!    `wi349_rest_brana_clen_nesmie_zapis_manager_ano` sčervenie (reader
//!    POST dostane 201 namiesto 403 `not_manager`);
//! 2. vypnutie predikátu `(?3 = 1 OR trashed_at IS NULL)` v `list_assets` →
//!    `wi349_rest_list_leni_zive_a_uzavrety_sa_zobrazuje` sčervenie
//!    (count 2 namiesto 1 — vyhodené `Auto` by svietilo v zozname).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::modules::RestRight;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi265_projects.rs` / `finance_wi349_asset_ops.rs`)

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi349-rest-test-media")),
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

/// Deterministické semeno z názvu — inak si dva účty založia ten istý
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

/// `(book_id, token)` — Vlastník knihy.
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
    assert_eq!(status, StatusCode::CREATED, "kniha {name}: {resp}");
    (
        resp["book"]["book_id"].as_str().unwrap().to_string(),
        token,
    )
}

/// Pridá člena s rolou a vráti jeho **token** — REST rozhoduje o roli podľa
/// relácie volajúceho, nie podľa hex-id (na rozdiel od WS testov rezu 1).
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

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, p, |r| r.get(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
}

/// Východzie telo `POST …/assets` — **bez** `asset_id` (generuje uzol).
fn asset_body(name: &str) -> Value {
    json!({
        "name": name,
        "asset_type": "real_estate",
        "currency": "EUR",
        "value_minor": 15000000,
        "opened_on": "2024-05-01",
    })
}

/// Vytvor majetok a vráti jeho id (201 musí byť vždy, inak panic s telom).
async fn create_asset(app: &axum::Router, token: &str, book_id: &str, body: Value) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/assets"),
        Some(token),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create: {resp}");
    resp["asset_id"].as_str().unwrap().to_string()
}

// =============================================================================
// create
// =============================================================================

/// **Create bez `asset_id` prejde a vráti id** — uzol ho vygeneruje (vzor
/// `create_account`) a odpoveď ukazuje peniaze ako **reťazce** (D-68):
/// `value_minor` string + `currency` + `currency_scale`, `annual_rate`
/// reťazec (skladovaný TEXT z rezu 1). `anchor_on` je dátum vzniku — kotvenie
/// pri create nastavuje doména, nie klient.
#[tokio::test]
async fn wi349_rest_create_generuje_id_a_peniaze_su_retazce() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi349-rest-create").await;

    let body = json!({
        "name": "Byt 3+1",
        "asset_type": "real_estate",
        "currency": "EUR",
        "value_minor": 15000000,
        "opened_on": "2024-05-01",
        "policy_mode": "appreciates",
        "policy_method": "compound",
        "annual_rate": "0.055",
        "note": "tehlovka, kolaudacia 1974",
    });
    let (status, ack) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/assets"),
        Some(&token),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "telo: {ack}");
    let id = ack["asset_id"].as_str().unwrap_or_default().to_string();
    assert_eq!(id.len(), 36, "uzol musi vratit UUID v4: {ack}");
    // kanonický tvar: pomlčky na 8/13/18/23 a verzia 4 na pozícii 14
    let cs: Vec<char> = id.chars().collect();
    assert!(
        cs[8] == '-' && cs[13] == '-' && cs[18] == '-' && cs[23] == '-' && cs[14] == '4',
        "kanonicky tvar UUID v4: {id}"
    );
    assert!(
        ack["op_id"].is_string() && ack["seq"].is_number() && ack["record_hash"].is_string(),
        "ack nesie potvrdzenie appendu: {ack}"
    );

    let (status, d) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/assets/{id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "detail: {d}");
    assert_eq!(d["asset_id"], json!(id));
    assert_eq!(d["name"], json!("Byt 3+1"));
    assert_eq!(d["status"], json!("open"));
    // D-68/M2 #4759: peniaze na drôte sú reťazec minor jednotiek, NIE číslo.
    assert_eq!(d["value_minor"], json!("15000000"), "peniaze ako reťazec: {d}");
    assert!(d["value_minor"].is_string(), "hodnota musi byt JSON string: {d}");
    assert_eq!(d["currency"], json!("EUR"));
    assert_eq!(d["currency_scale"], json!(2), "skala je cislo, nie peniaze: {d}");
    // rez 1 skladuje sadzbu ako kanonickú TEXT — na drôte reťazec, nie číslo.
    assert_eq!(d["annual_rate"], json!("0.055"), "sadzba ako reťazec: {d}");
    assert!(d["annual_rate"].is_string(), "sadzba musi byt JSON string: {d}");
    assert_eq!(d["opened_on"], json!("2024-05-01"));
    assert_eq!(d["anchor_on"], json!("2024-05-01"), "create kotvi k vzniku (doména)");
    assert_eq!(d["closed_at"], Value::Null, "cerstvy majetok nie je uzavrety");
    assert_eq!(d["trashed_at"], Value::Null, "cerstvy majetok nie je v kosi");
    assert_eq!(d["version"], json!(1));
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1", &[&book_id]),
        1,
        "create zapísal práve jeden riadok"
    );

    // `asset_id` v tele nepatrí klientovi — DTO ho odmietne ako neznámy kľúč
    // (zrkadlenie: `create_account` ho tiež generuje, telá ho neprijímajú).
    let cudzie = json!({"asset_id": "11111111-1111-4111-8111-111111111111",
                        "name": "Skuska", "asset_type": "vehicle", "currency": "EUR",
                        "value_minor": 1, "opened_on": "2024-05-01"});
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/assets"),
        Some(&token),
        Some(cudzie),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "asset_id v tele: {resp}");
    assert_eq!(resp["code"], json!("unknown_field"), "strojový kód: {resp}");
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1", &[&book_id]),
        1,
        "odmietnutý create nič nezapísal"
    );
}

// =============================================================================
// neznáme kľúče
// =============================================================================

/// **Neznámy kľúč = hlasný strojový kód** (WI 149/162): `CodedJson` +
/// `deny_unknown_fields` — ten istý mechanizmus ako `rest_accounts.rs`, nie
/// vlastný. Plain-text od axumu nesmie uniknúť; klient sa rozhoduje podľa
/// poľa `code`.
#[tokio::test]
async fn wi349_rest_neznamy_kluc_je_hlasny_strojovy_kod() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi349-rest-kluc").await;

    let mut body = asset_body("Auto Škoda");
    body["farba"] = json!("modra");
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/assets"),
        Some(&token),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "farba v tele: {resp}");
    assert_eq!(resp["code"], json!("unknown_field"), "strojový kód: {resp}");

    let id = create_asset(&app, &token, &book_id, asset_body("Auto Škoda")).await;
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/assets/{id}"),
        Some(&token),
        Some(json!({"farba": "modra"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "farba v PUT: {resp}");
    assert_eq!(resp["code"], json!("unknown_field"), "strojový kód: {resp}");
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1 AND trashed_at IS NULL",
            &[&book_id]
        ),
        1,
        "odmietnuté volania nič nepridal ani nezmenili"
    );
}

// =============================================================================
// list
// =============================================================================

/// **Zoznam vracia len živé a uzavretý majetok sa zobrazuje.** `closed_at`
/// nie je kôš (#4581): uzavretý majetok v zozname je; vyhodený (`trashed_at`)
/// v ňom nie je, kým klient nepovie `include_trashed=1`.
#[tokio::test]
async fn wi349_rest_list_leni_zive_a_uzavrety_sa_zobrazuje() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi349-rest-list").await;

    let auto = create_asset(
        &app,
        &token,
        &book_id,
        json!({"name": "Auto Škoda Octavia", "asset_type": "vehicle", "currency": "EUR",
               "value_minor": 4200000, "opened_on": "2023-03-10"}),
    )
    .await;
    let byt = create_asset(
        &app,
        &token,
        &book_id,
        json!({"name": "Byt 3+1", "asset_type": "real_estate", "currency": "EUR",
               "value_minor": 15000000, "opened_on": "2024-05-01"}),
    )
    .await;

    // uzavretie: status + closed_at (brána pýta dátum a kontroluje poradie)
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/assets/{byt}"),
        Some(&token),
        Some(json!({"status": "closed", "closed_at": "2026-01-31"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "uzavretie: {resp}");

    // vyhodenie Auto — zoznam ho musí stratiť
    let (status, resp) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/assets/{auto}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "trash: {resp}");

    let (status, list) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/assets"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "list: {list}");
    assert_eq!(list["count"], json!(1), "vyhodené Auto nesmie svietiť: {list}");
    let polozka = &list["items"][0];
    assert_eq!(polozka["name"], json!("Byt 3+1"), "uzavrety majetok SA zobrazuje: {list}");
    assert_eq!(polozka["status"], json!("closed"));
    assert_eq!(polozka["closed_at"], json!("2026-01-31"));
    assert_eq!(polozka["trashed_at"], Value::Null, "uzavrety ≠ vyhodený (#4581)");

    let (_s, s_trashed) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/assets?include_trashed=1"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s_trashed["count"], json!(2), "include_trashed=1 vráti aj kôš: {s_trashed}");
    let auto_row = s_trashed["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|it| it["asset_id"] == json!(auto))
        .expect("Auto musí byť v include_trashed odpovedi");
    assert!(
        auto_row["trashed_at"].is_string(),
        "položka z koša nesie trashed_at: {auto_row}"
    );

    // D-09: kôš nie je zmazanie — oba riadky sú v tabuli, živý je jeden
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1", &[&book_id]),
        2,
        "oba riadky zostávajú v tabuli"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1 AND trashed_at IS NULL",
            &[&book_id]
        ),
        1,
        "živý je len uzavretý Byt"
    );
}

// =============================================================================
// detail po koši
// =============================================================================

/// **Detail po vyhodení sa správa ako pri účtoch** — zmerané, nerozhodujeme
/// sami: `get_account` nemá trashed filter a vráti účet s `trashed_on`;
/// `get_asset` zrkadlí to isté a vráti 200 s `trashed_at`. Dátum koša niesla
/// operácia (`?on=`), nie hodiny uzla (D-35), a `closed_at` zostáva null —
/// kôš a uzávera sú dve rôzne skutočnosti.
#[tokio::test]
async fn wi349_rest_detail_po_kosi_zije_ako_u_uctov() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi349-rest-kos").await;

    let id = create_asset(
        &app,
        &token,
        &book_id,
        json!({"name": "Zlatý prstienok", "asset_type": "jewellery", "currency": "EUR",
               "value_minor": 89000, "opened_on": "2025-01-15"}),
    )
    .await;

    let (status, resp) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/assets/{id}?on=2026-02-01"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "trash: {resp}");

    let (status, d) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/assets/{id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "detail po koši = 200 so vzorom accounts (get_account bez filtra): {d}"
    );
    assert_eq!(d["trashed_at"], json!("2026-02-01"), "dátum niesla operácia: {d}");
    assert_eq!(d["closed_at"], Value::Null, "kôš nenastavuje closed_at: {d}");
    assert_eq!(d["value_minor"], json!("89000"), "peniaze stále reťazec: {d}");

    let (_s, list) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/assets"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(list["count"], json!(0), "zoznam kôš štandardne skrýva: {list}");
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1", &[&book_id]),
        1,
        "riadok v tabuli zostáva (D-09)"
    );
}

// =============================================================================
// PUT
// =============================================================================

/// **PUT mení hodnotu** a rešpektuje pravidlá domény: precenenie je dvojica
/// (`value_minor` + `anchor_on`), starý `expected_version` je 409
/// `expected_version` (optimistická konkurencia ide do **obálky** operácie,
/// nie do `data`). Odmietnuté PUT nič nezmenia.
#[tokio::test]
async fn wi349_rest_put_zmeni_hodnotu_a_kontroluje_verziu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi349-rest-put").await;

    let id = create_asset(
        &app,
        &token,
        &book_id,
        json!({"name": "Diamant", "asset_type": "jewellery", "currency": "EUR",
               "value_minor": 1000000, "opened_on": "2024-01-01"}),
    )
    .await;

    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/assets/{id}"),
        Some(&token),
        Some(json!({"value_minor": 1250000, "anchor_on": "2025-06-01"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "precenenie: {resp}");

    let (_s, d) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/assets/{id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(d["value_minor"], json!("1250000"), "hodnota sa zmenila (string): {d}");
    assert_eq!(d["anchor_on"], json!("2025-06-01"), "ukotvenie posunuté: {d}");
    assert_eq!(d["version"], json!(2), "verzia zdvihnutá: {d}");

    // stará verzia → 409 strojovým kódom (D-126 trieda 4)
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/assets/{id}"),
        Some(&token),
        Some(json!({"value_minor": 1, "anchor_on": "2025-07-01", "expected_version": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "zastaraná verzia: {resp}");
    assert_eq!(resp["code"], json!("expected_version"), "strojový kód: {resp}");

    // hodnota bez ukotvenia = rozpoltená dvojica `Revalue` → 422 `asset_update`
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/assets/{id}"),
        Some(&token),
        Some(json!({"value_minor": 7})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "dvojica bez anchoru: {resp}");
    assert_eq!(resp["code"], json!("asset_update"), "strojový kód: {resp}");

    // ani jedno odmietnutie nič nezapísalo
    let (_s, d) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/assets/{id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(d["value_minor"], json!("1250000"), "odmietnuté PUT nič nezmenilo: {d}");
    assert_eq!(d["version"], json!(2), "verzia ostala: {d}");
}

// =============================================================================
// rolová brána
// =============================================================================

/// **Rola:** čítanie smie hocjaká rola člena (Čitateľ 200), zápis len
/// Vlastník/Správca — Accountant/Member/Reader dostanú 403 `not_manager`
/// (tá istá hladina ako WS test `wi349_brana_rol_not_manager` rezu 1).
/// Nečlen je na oboch 404 `book_not_found` (existencia knihy netečie).
/// Manager create/PUT/DELETE prejdú. Odmietnutia nič nezapíšu.
#[tokio::test]
async fn wi349_rest_brana_clen_nesmie_zapis_manager_ano() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = book(&app, &shared, "wi349-rest-rola").await;
    let reader = add_member(&app, &shared, &owner, &book_id, "wi349-cital", "reader").await;
    let accountant = add_member(&app, &shared, &owner, &book_id, "wi349-uctovnik", "accountant").await;
    let member = add_member(&app, &shared, &owner, &book_id, "wi349-clen", "member").await;
    let manager = add_member(&app, &shared, &owner, &book_id, "wi349-manager", "manager").await;
    let (_f_id, foreign) = make_session(&shared, "wi349-cudzinec", &[&seed_for("wi349-cudzinec")]);

    let kola = create_asset(
        &app,
        &owner,
        &book_id,
        json!({"name": "Kolo", "asset_type": "other", "currency": "EUR",
               "value_minor": 35000, "opened_on": "2025-04-01"}),
    )
    .await;

    // (1) Čitateľ číta — 200 na zozname aj detaili
    let (status, list) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/assets"),
        Some(&reader),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "reader list: {list}");
    assert_eq!(list["count"], json!(1));
    let (status, d) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/assets/{kola}"),
        Some(&reader),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "reader detail: {d}");

    // (2) čítacie role nesmú zapisovať — 403 `not_manager` na všetkých troch
    //     write routách (mutačný dôkaz 1: bez `require_action` padá tento
    //     assert na 201)
    for (label, tok) in [("reader", &reader), ("accountant", &accountant), ("member", &member)] {
        let (status, resp) = call(
            &app,
            Method::POST,
            &format!("/m/finance/books/{book_id}/assets"),
            Some(tok),
            Some(asset_body("Pašovaný majetok")),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{label} POST: {resp}");
        assert_eq!(resp["code"], json!("not_manager"), "{label} POST kód: {resp}");

        let (status, resp) = call(
            &app,
            Method::PUT,
            &format!("/m/finance/books/{book_id}/assets/{kola}"),
            Some(tok),
            Some(json!({"note": "tajna poznnamka"})),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{label} PUT: {resp}");
        assert_eq!(resp["code"], json!("not_manager"), "{label} PUT kód: {resp}");

        let (status, resp) = call(
            &app,
            Method::DELETE,
            &format!("/m/finance/books/{book_id}/assets/{kola}"),
            Some(tok),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{label} DELETE: {resp}");
        assert_eq!(resp["code"], json!("not_manager"), "{label} DELETE kód: {resp}");
    }

    // (3) Správca zapisovať smie — create, PUT aj DELETE prejdú
    let auto = create_asset(
        &app,
        &manager,
        &book_id,
        json!({"name": "Manažérov auto", "asset_type": "vehicle", "currency": "EUR",
               "value_minor": 900000, "opened_on": "2025-05-05"}),
    )
    .await;
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/assets/{auto}"),
        Some(&manager),
        Some(json!({"note": "servis raz rocne"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "manager PUT: {resp}");
    let (status, resp) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/assets/{auto}"),
        Some(&manager),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "manager DELETE: {resp}");

    // (4) nečlen: 404 `book_not_found` — brána členstva rozhoduje pred
    //     lookupom, existencia knihy sa netvrdí ani nepopiera
    let (status, resp) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/assets"),
        Some(&foreign),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "nečlen list: {resp}");
    assert_eq!(resp["code"], json!("book_not_found"), "nečlen list kód: {resp}");
    let (status, resp) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/assets/{kola}"),
        Some(&foreign),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "nečlen detail: {resp}");
    assert_eq!(resp["code"], json!("book_not_found"), "nečlen detail kód: {resp}");

    // (5) odmietnuté zápisy nič nezapísali: v tabuli sú práve Kolo (živý) +
    //     Manažérov auto (v koši) — žiadny pašovaný majetok
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1", &[&book_id]),
        2,
        "tri odmietnuté POSTy nič nezapísali"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1 AND trashed_at IS NULL",
            &[&book_id]
        ),
        1,
        "živý je len Kolo"
    );
}

// =============================================================================
// enumerácia ROUTES / REST_RIGHTS
// =============================================================================

/// Metóda ako reťazec — `Method` nie je `Copy`, takže sa porovnáva textovo.
fn method_name(m: &Method) -> &str {
    m.as_str()
}

/// **Presný súpis, nie `contains`:** `ROUTES` a `REST_RIGHTS` musia obsahovať
/// práve päť asset-ciest a žiadnu navyše. Globálnu zhodu strážia
/// `wi203_router_and_routes_table_match_exactly_finance` a
/// `m131_route_table_and_declared_rights_match_exactly` — tento test hovorí,
/// že majetky v nich **sú** a s očakávanými právami (členstvo a rola
/// rozhodujú v handleri → `Authenticated`, D-39 už nie je interim).
#[test]
fn wi349_routes_a_rights_obsahuju_majetky_presne() {
    let want = [
        ("/m/finance/books/{b}/assets", "GET"),
        ("/m/finance/books/{b}/assets", "POST"),
        ("/m/finance/books/{b}/assets/{a}", "GET"),
        ("/m/finance/books/{b}/assets/{a}", "PUT"),
        ("/m/finance/books/{b}/assets/{a}", "DELETE"),
        // **WI 496:** obnova z koša — šiesta asset-cesta, aditívne.
        ("/m/finance/books/{b}/assets/{a}/restore", "POST"),
    ];
    for (path, m) in want {
        assert!(
            finance::ROUTES
                .iter()
                .any(|(p, rm)| *p == path && method_name(rm) == m),
            "ROUTES musí obsahovať {m} {path}"
        );
    }
    let asset_routes: Vec<&(&str, Method)> = finance::ROUTES
        .iter()
        .filter(|(p, _)| p.contains("/assets"))
        .collect();
    assert_eq!(
        asset_routes.len(),
        6,
        "majetky majú práve šesť ciest (WI 496 pridal `…/restore`): {asset_routes:?}"
    );

    let specs: Vec<_> = finance::REST_RIGHTS
        .iter()
        .filter(|s| s.path.contains("/assets"))
        .collect();
    assert_eq!(
        specs.len(),
        6,
        "REST_RIGHTS musí deklarovať šesť ciest (WI 496)"
    );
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
