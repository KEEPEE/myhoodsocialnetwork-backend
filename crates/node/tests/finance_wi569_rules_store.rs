#![cfg(feature = "module-finance")]
//! **WI 569 (MYHSN-102, F18i učiace sa rules):** rez 1 — úložisko + REST API.
//!
//! Tento súbor meria to, čo prináša rez 1: tabuľku `fin_rule` (migrácia
//! V31), tri operácie (`rule_create` / `rule_update` / `rule_delete`) a
//! štyri REST dvere pod knihou. Rezy 2–3 (aplikácia pri importe, učenie z
//! opráv) tu nemeriame — ešte neexistujú; ich stráže (normalizácia, poradie
//! manual→learned→priorita→vzor, idempotencia učenia) pribudnú s nimi.
//!
//! 1. **CRUD round-trip** — create → 201 + všetky polia vo výpise (zdroj
//!    `manual`, priority, enabled, use_count 0, version 1); update →
//!    version +1 a zmena polí, zdroj sa nemení; delete → **D-09 trash**
//!    (`enabled = 0`, riadok prežíva);
//! 2. **poradie výpisu** — `(enabled DESC, priority DESC)`;
//! 3. **oprávnenia** — zápis len Owner/Manager (Účtovník, Člen, Čitateľ →
//!    403 `not_manager`, rovnaký riadok ako payee slovník); čítanie
//!    ktokoľvek z členov (Čitateľ → 200);
//! 4. **tvar (D-37)** — create bez cieľa odmietnutý; REST nesmie falšovať
//!    zdroj `learned` (`deny_unknown_fields` → 422 `unknown_field`,
//!    konvencia WI 149); prázdny update odmietnutý a `version` pri ňom
//!    nezodvihne.
//! 5. **WI 572 (nález M1 z review !317)** — PUT/DELETE neexistujúceho
//!    rule → 404 `rule_not_found`, nie generické 422 `rejected` (D-127:
//!    klient rozlišuje podľa strojového kódu).
//!
//! Helpery sú vedome duplikované z `finance_f18i_rez2_rest.rs` — rovnaký
//! vzor: jeden rozbitý súbor sa nestáva zámienkou na zrušenie stráže
//! druhého.

use axum::body::Body;
use axum::http::{Method, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::store::Store;
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (kópia zo `finance_f18i_rez2_rest.rs`) ------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi569-media")),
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
        .expect("systémové hodiny")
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
    let mut builder = axum::http::Request::builder()
        .method(method.clone())
        .uri(path);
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
    let bytes = axum::body::to_bytes(resp.into_body(), 32 * 1024 * 1024)
        .await
        .unwrap()
        .to_vec();
    let json: Value = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|e| panic!("nie JSON pre {method} {path} (status {status}): {e}"))
    };
    (status, json)
}

/// Deterministické semeno z názvu (FNV-1a) — rovnaký vzor ako v
/// `finance_f18i_rez2_rest.rs` (dve rovnaké mená by si inak založili tú
/// istú kľúčovú dvojicu a `attest_device_key` by spadol).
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

/// Platné UUID v4 (verzia `4`, variant `a`) — uzol overuje tvar, takže
/// syntetické id musia byť platné (inokedy by test meraval tvar, nie
/// správanie).
fn uid(i: u32) -> String {
    format!("{:08x}-0e84-41d4-a716-446655{:06x}", i, i)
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

/// Pridaj člena RESTom; vráti jeho session token.
async fn add_member(
    app: &axum::Router,
    shared: &SharedStore,
    owner_token: &str,
    book_id: &str,
    username: &str,
    role: &str,
) -> String {
    let seed = seed_for(username);
    let (_id, token) = make_session(shared, username, &[&seed]);
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(owner_token),
        Some(json!({"account": username, "role": role})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "pridanie {role}: {resp}");
    token
}

/// Riadok `fin_rule` priamo v projekcii — rez 1 je úložisko, takže meriame
/// SQL, nie len odpoveď dverí. Návrat:
/// `(pattern, priority, enabled, source, use_count, version)`; `None` =
/// riadok neexistuje (pri D-09 trash smie byť `None` jedine po tvrdom
/// DELETE, ktorý entity neexistuje — tu trash riadok ponecháva).
fn q_rule(
    shared: &SharedStore,
    book_id: &str,
    rule_id: &str,
) -> Option<(String, i64, bool, String, i64, i64)> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(
            "SELECT pattern, priority, enabled, source, use_count, version \
             FROM fin_rule WHERE book_id = ?1 AND rule_id = ?2",
            rusqlite::params![book_id, rule_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)? != 0,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            },
        )
        .optional()
        .unwrap()
}

// --- testy -------------------------------------------------------------------

#[tokio::test]
async fn wi569_rule_crud_roundtrip_a_d09_trash() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = book(&app, &shared, "wi569-crud").await;
    let payee = uid(7);

    // create → 201 + ack s op_id (D-35: ID aj čas nesie operácia)
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/rules"),
        Some(&owner),
        Some(json!({"pattern": "tesco", "payee_id": payee, "priority": 3})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "pravidlo sa má vytvoriť: {resp}");
    let rule_id = resp["rule_id"].as_str().expect("rule_id v acke").to_string();
    assert!(
        resp["op_id"].as_str().is_some(),
        "ack obsahuje op_id: {resp}"
    );

    // výpis: všetky polia rez 1
    let (status, list) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/rules"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "výpis: {list}");
    assert_eq!(list["count"], json!(1));
    let item = &list["items"][0];
    assert_eq!(item["rule_id"], json!(rule_id));
    assert_eq!(item["pattern"], json!("tesco"));
    assert_eq!(item["payee_id"], json!(payee));
    assert_eq!(item["category_id"], Value::Null);
    assert_eq!(item["priority"], json!(3));
    assert_eq!(item["enabled"], json!(true));
    assert_eq!(item["source"], json!("manual"));
    assert_eq!(item["use_count"], json!(0));
    assert_eq!(item["version"], json!(1));

    // priamo v projekcii
    let row = q_rule(&shared, &book_id, &rule_id).expect("riadok v projekcii");
    assert_eq!(row.0, "tesco");
    assert_eq!(row.1, 3);
    assert!(row.2);
    assert_eq!(row.3, "manual");
    assert_eq!(row.4, 0);
    assert_eq!(row.5, 1);

    // update → zmena polí, version +1, zdroj sa nemení (identita pravidla)
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/rules/{rule_id}"),
        Some(&owner),
        Some(json!({"pattern": "tesco svy", "priority": 5})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "update: {resp}");
    let row = q_rule(&shared, &book_id, &rule_id).expect("riadok");
    assert_eq!(row.0, "tesco svy");
    assert_eq!(row.1, 5);
    assert_eq!(row.5, 2, "version stúpla raz");
    assert_eq!(row.3, "manual", "zdroj sa updateom nemení");

    // delete → D-09 trash: `enabled = 0`, riadok NEMIZNE
    let (status, resp) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/rules/{rule_id}"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "delete: {resp}");
    let row = q_rule(&shared, &book_id, &rule_id).expect("D-09: riadok prežíva trash");
    assert!(!row.2, "enabled = 0 po trash");
    assert_eq!(row.5, 3, "version stúpla aj pri trash");
}

#[tokio::test]
async fn wi569_rule_list_order_enabled_priority() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = book(&app, &shared, "wi569-order").await;

    for (pat, prio, en) in [("alpha", 1, true), ("beta", 9, true), ("gamma", 5, false)] {
        let (status, resp) = call(
            &app,
            Method::POST,
            &format!("/m/finance/books/{book_id}/rules"),
            Some(&owner),
            Some(json!({"pattern": pat, "category_id": uid(3), "priority": prio, "enabled": en})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "create {pat}: {resp}");
    }

    let (status, list) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/rules"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let pats: Vec<&str> = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["pattern"].as_str().unwrap())
        .collect();
    // enabled DESC (beta, alpha pred gamma), v aktívnych priority DESC (beta 9 > alpha 1)
    assert_eq!(pats, vec!["beta", "alpha", "gamma"], "poradie: {pats:?}");
}

#[tokio::test]
async fn wi569_rules_write_only_manager_read_every_member() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = book(&app, &shared, "wi569-rights").await;

    // zápis: Účtovník, Člen, Čitateľ → 403 `not_manager` (rovnaký riadok
    // matice ako payee slovník — AC: „zápis len rola s právom upravovať
    // knihu"); kód meriame Menovite, aby sa verdikt nedal potichu zmeniť.
    for role in ["accountant", "member", "reader"] {
        let token = add_member(&app, &shared, &owner, &book_id, &format!("u-{role}"), role).await;
        let (status, resp) = call(
            &app,
            Method::POST,
            &format!("/m/finance/books/{book_id}/rules"),
            Some(&token),
            Some(json!({"pattern": "x", "payee_id": uid(9)})),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{role} nesmie písať: {resp}");
        assert_eq!(resp["code"], json!("not_manager"), "{role} → not_manager: {resp}");
    }

    // čítanie: Čitateľ → 200 (čítaľský dverí sa netýka zápisová matica)
    let reader = add_member(&app, &shared, &owner, &book_id, "u-reader2", "reader").await;
    let (status, list) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/rules"),
        Some(&reader),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "čítanie čitateľa: {list}");

    // owner píše → 201
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/rules"),
        Some(&owner),
        Some(json!({"pattern": "vlastnov", "payee_id": uid(9)})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "owner píše: {resp}");
}

#[tokio::test]
async fn wi569_rule_shape_bez_ciela_a_falsovany_zdroj() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = book(&app, &shared, "wi569-shape").await;

    // create bez cieľa (ani payee, ani kategória) → odmietnuté; pravidlo
    // bez cieľa nicomu nepriradí. Status presne určí až správanie uzla
    // (400 schema vs 422 telo) — meriame, že to NEPRIJME a dôvod menuje
    // chýbajúci cieľ.
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/rules"),
        Some(&owner),
        Some(json!({"pattern": "bezlenna"})),
    )
    .await;
    assert!(
        status == StatusCode::BAD_REQUEST || status == StatusCode::UNPROCESSABLE_ENTITY,
        "bez cieľa: {status} {resp}"
    );
    let reason = resp.to_string();
    assert!(
        reason.contains("aspon jeden") || reason.contains("payee_id") || reason.contains("category_id"),
        "dôvod menuje chýbajúci cieľ: {reason}"
    );

    // REST nesmie falšovať zdroj `learned` — `deny_unknown_fields` →
    // 422 `unknown_field` (konvencia WI 149). Učenie je interná cesta
    // rezu 3, nie klientské volanie.
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/rules"),
        Some(&owner),
        Some(json!({"pattern": "falosum", "payee_id": uid(4), "source": "learned"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "falšovaný zdroj: {resp}");
    assert_eq!(resp["code"], json!("unknown_field"), "422 unknown_field: {resp}");

    // prázzdný update → odmietnutý a `version` pri ňom nezodvihne
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/rules"),
        Some(&owner),
        Some(json!({"pattern": "platne", "payee_id": uid(5)})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "platne pravidlo: {resp}");
    let rule_id = resp["rule_id"].as_str().unwrap().to_string();
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/rules/{rule_id}"),
        Some(&owner),
        Some(json!({})),
    )
    .await;
    assert!(
        status == StatusCode::BAD_REQUEST || status == StatusCode::UNPROCESSABLE_ENTITY,
        "prázdny update: {status} {resp}"
    );
    let row = q_rule(&shared, &book_id, &rule_id).expect("riadok");
    assert_eq!(row.5, 1, "version sa pri odmietnutí nezvýši");
}

/// **WI 572 (nález M1 z review !317):** PUT/DELETE neexistujúceho rule musí
/// vrátiť 404 `rule_not_found`, nie generické 422 `rejected` (D-127: klient
/// rozlišuje odmietnutia podľa strojového kódu, nie prekladateľnej vety).
/// Pred fixom hlavička `rule_not_found` chýbala v `REJECT_CODES`, takže
/// `reject()` padal na fallback — mapovanie meria táto integráčna cesta
/// (REST → submit → brána → `reject()`), nie len tabuľka.
#[tokio::test]
async fn wi572_put_delete_neexistujuce_pravidlo_404_rule_not_found() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = book(&app, &shared, "wi572-notfound").await;

    // Platný tvar UUID, ale také pravidlo neexistuje — test meria cestu
    // „neexistujúci id", nie tvar validácie.
    let missing = uid(42);

    // PUT neexistujúceho rule → 404 `rule_not_found` (nie 422 `rejected`)
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/rules/{missing}"),
        Some(&owner),
        Some(json!({"pattern": "x", "priority": 2})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "PUT neexistujúce: {resp}");
    assert_eq!(
        resp["code"],
        json!("rule_not_found"),
        "kód D-127 menuje dôvod: {resp}"
    );

    // DELETE neexistujúceho rule → 404 `rule_not_found`
    let (status, resp) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/rules/{missing}"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "DELETE neexistujúce: {resp}");
    assert_eq!(
        resp["code"],
        json!("rule_not_found"),
        "kód D-127 menuje dôvod: {resp}"
    );
}