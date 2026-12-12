#![cfg(feature = "module-finance")]
//! **WI 290 (kind:bug):** `rebuild_projection` nemaže `fin_project`,
//! `fin_field_def` ani `fin_field_value` — rebuild knihy, ktorá má projekt
//! alebo vlastné pole, **zlyhá na primárnom kľúči**.
//!
//! Karta: `projects::apply_create` (`projects.rs:455`) aj
//! `fields::apply_create` / `apply_value_set` (`fields.rs:810`, :895) píšu
//! **plain INSERTom**. Ak wipe v `rebuild_projection` nemaže ich riadky,
//! replay toho istého `fin.op` narazí na PK/UNIQUE a rebuild padne —
//! presne tá istá latentná chyba, ktorú WI 276 opravil pre faktúry
//! (`wi276_purge_a_rebuild_wipe_nesme_ostatne_tabulky`) a WI 267 pre
//! výdavky. Split (`fin_tx_split`) tu nie je: ten si v `apply` mazať
//! musí sám per-transakciu (`splits.rs:311`), takže replay je idempotentný
//! aj bez wipe — projekty a polia túto ochranu nemajú.
//!
//! Čo tento súbor dokazuje:
//! 1. rebuild knihy s projektom, nákladovým strediskom, definíciou pola a
//!    jeho hodnotou **prejde** a checksum sedí s živou projekciou (D-35);
//! 2. každá z troch tabuliek má po rebuilde **práve jeden** riadok —
//!    replay ich aplikoval raz, nie dvakrát (PK by druhý dovolil až po
//!    chýbajúcom wipe, a práve vtedy by rebuild padol skôr);
//! 3. susedná kniha B s vlastným projektom zostáva rebuildom A nedotknutá
//!    (wipe maže len `book_id = ?1`, D-35);
//! 4. `PURGE_SQL` (ktorý tieto tabuľky mažie už) sa nesmie pokaziť —
//!    kontrolný batch po rebuilde.
//!
//! Vzor harnessu: `finance_wi276_payment_link.rs` — pomôcky sú zámerne
//! identické. V guard testoch nie je `or_else` ani `unwrap_or` (WI 235).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi276_payment_link.rs`) ---------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi290-test-media")),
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

/// `(book_id, owner_token, owner_hex)` — Vlastník knihy.
async fn book(app: &axum::Router, shared: &SharedStore, name: &str) -> (String, String, String) {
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
        to_hex(&_owner_id),
    )
}

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, p, |r| r.get(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
}

/// Účet RESTom (cudzí jazyk matice: `type`, nie `acct_type` na drôte).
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

/// Projekt / nákladové stredisko RESTom (`kind` je uzavretý výčet,
/// `projects.rs:82` — `CHECK(kind IN ('project','cost_center'))`).
async fn make_project(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    kind: &str,
    name: &str,
) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/projects"),
        Some(token),
        Some(json!({"kind": kind, "name": name})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "projekt {kind}/{name}: {resp}");
    resp["project_id"].as_str().unwrap().to_string()
}

/// Definícia vlastného pola RESTom (F18f) a vráti `field_id`.
async fn make_field_def(app: &axum::Router, token: &str, book_id: &str, name: &str) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/fields"),
        Some(token),
        Some(json!({"entity": "account", "name": name, "kind": "text"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "definícia pola {name}: {body}");
    body["field_id"].as_str().unwrap().to_string()
}

/// Hodnota pola na účte — `PUT …/fields/{fid}/values` (F18f).
async fn set_field_value(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    field_id: &str,
    entity_id: &str,
    value: &str,
) {
    let (status, body) = call(
        app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/fields/{field_id}/values"),
        Some(token),
        Some(json!({"entity_id": entity_id, "value": value})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "hodnota pola {value}: {body}");
}

// --- 1) rebuild s projektom a vlastným poľom: pred fixom PK, po fixe OK ----

/// Karta WI 290 doslova: „rebuild knihy s projektom alebo vlastným poľom
/// zlyhá na PK“. Test je reprodukcia: kniha A má projekt, nákladové
/// stredisko, definíciu pola aj jeho hodnotu — `rebuild_projection(A)`
/// MUSÍ prejsť a replaynúť každú z tabuliek práve raz. Knihy B sa rebuild
/// nesmie dotknúť (maže len `book_id = ?1`).
#[tokio::test]
async fn wi290_rebuild_knihy_s_projektom_a_polom_zlyhal_na_pk() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_a, token_a, _hex_a) = book(&app, &shared, "wi290-a").await;
    let (book_b, token_b, _hex_b) = book(&app, &shared, "wi290-b").await;

    // kniha A: projekt + nákladové stredisko + pole + hodnota na účte
    let acct_a = make_account(&app, &token_a, &book_a, "banka-a").await;
    let _proj = make_project(&app, &token_a, &book_a, "project", "Stavba A").await;
    let _cc = make_project(&app, &token_a, &book_a, "cost_center", "Náklad A").await;
    let fid = make_field_def(&app, &token_a, &book_a, "Dodávateľské IČO").await;
    set_field_value(&app, &token_a, &book_a, &fid, &acct_a, "SK12345678").await;

    // kniha B: vlastný projekt — svedok, že rebuild A nemazie cudzie knihy
    let _proj_b = make_project(&app, &token_b, &book_b, "project", "Stavba B").await;

    // živý checksum pred rebuildom (D-35: rebuild musí vrátiť ten istý)
    let live_checksum = {
        let (_st, d) = call(
            &app,
            Method::GET,
            &format!("/m/finance/books/{book_a}"),
            Some(&token_a),
            None,
        )
        .await;
        d["checksum"].as_str().unwrap().to_string()
    };

    // **jadro karty:** rebuild z logu MUSÍ prejsť. Pred fixom tu padne
    // replay `project_create` / `field_create` / `field_value_set` na
    // PRIMARY KEY / UNIQUE (riadok z predrebuildovej projekcie tam stále leží).
    let rebuilt = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &book_a)
            .expect("WI 290: rebuild knihy s projektom/poľom nesmie zlyhať na PK")
    };
    assert_eq!(rebuilt, live_checksum, "rebuild z logu = živá projekcia (D-35)");

    // replay aplikoval každý op práve RAZ — nie dvakrát (duplikát by znamenal,
    // že sa nemazal a PK ho predsa len pustil), nie nula (vyčistené bez replay)
    for (table, want) in [
        ("fin_project", 2i64), // projekt + nákladové stredisko
        ("fin_field_def", 1),
        ("fin_field_value", 1),
    ] {
        let n = q_i64(
            &shared,
            &format!("SELECT COUNT(*) FROM {table} WHERE book_id = ?1"),
            &[&book_a],
        );
        assert_eq!(n, want, "rebuild A: {table} práve {want}× ( replay, nie duplikát)");
    }

    // kniha B nedotknutá: jej projekt žije ďalej (wipe len po `book_id`)
    let proj_b = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_project WHERE book_id = ?1",
        &[&book_b],
    );
    assert_eq!(proj_b, 1, "kniha B nesmie byť rebuildom A dotknutá");

    // PURGE_SQL tieto tabuľky mažie už — kontrolný batch sa nesmie pokaziť
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        node::modules::module_exec(&mut s, finance::PURGE_SQL).unwrap();
    }
    assert_eq!(q_i64(&shared, "SELECT COUNT(*) FROM fin_project", &[]), 0, "purge: projekty");
    assert_eq!(q_i64(&shared, "SELECT COUNT(*) FROM fin_field_def", &[]), 0, "purge: definície");
    assert_eq!(q_i64(&shared, "SELECT COUNT(*) FROM fin_field_value", &[]), 0, "purge: hodnoty");
}

// --- 2) split sa replayne bez wipe — lebo apply maže per-transakciu --------

/// Susedné riziko, ktoré sme pri karte overovali, aby fix neostal polovičný:
/// `fin_tx_split` sa vo wipe **nemazie** zámienene? Nie — split si v `apply`
/// mazať musí sám per transakcia (`splits.rs:311`), preto rebuild knihy
/// so splitom prechádza aj bez wipe. Tento test to drží ako svedomie: keby
/// niekto pridal wipe splitu, prejde tiež; keby niekto **zmazal** delete v
/// apply, rebuild splitu padne sem.
#[tokio::test]
async fn wi290_split_sa_replayne_lebo_apply_maže_per_transakciu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _hex) = book(&app, &shared, "wi290-split").await;
    let acct = make_account(&app, &token, &book_id, "banka").await;

    // split: jeden príjem 100.00 rozdelený na dve rady (F18d)
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({
            "account_id": acct,
            "date": "2026-01-10",
            "amount": "100.00",
            "splits": [
                {"amount": "60.00", "note": "materiál"},
                {"amount": "40.00", "note": "práca"}
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "split transakcia: {body}");

    let live_checksum = {
        let (_st, d) = call(
            &app,
            Method::GET,
            &format!("/m/finance/books/{book_id}"),
            Some(&token),
            None,
        )
        .await;
        d["checksum"].as_str().unwrap().to_string()
    };
    let rebuilt = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &book_id).expect("rebuild so splitom")
    };
    assert_eq!(rebuilt, live_checksum, "split: rebuild = živá projekcia");
    let splits = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_tx_split WHERE book_id = ?1",
        &[&book_id],
    );
    assert_eq!(splits, 2, "dva rady splitu po replay (delete-per-tx v apply)");
}
