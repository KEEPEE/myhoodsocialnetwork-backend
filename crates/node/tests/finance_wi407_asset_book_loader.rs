#![cfg(feature = "module-finance")]
//! **WI 407 krok 1:** loader `assets::asset_book` — doménový `AssetBook`
//! z riadkov `fin_asset` pre jednu knihu, s predikátom živého majetku na
//! jednom mieste (`LIVE_ASSET_WHERE`, D-37).
//!
//! # Prečo tieto štyri testy
//! Loader je most medzi skladom (UUID, TEXT dátumy, kôš) a doménou
//! (`u64` id, `Date`, uzávera, kôš **nepozná**). Každý test menuje
//! mechanizmus, ktorý sa dá pokaziť a doména ho neodhalí sama:
//!
//! 1. `kos_sa_nacita_nedostane` — filter `trashed_at IS NULL` nesmie vypadnúť:
//!    doména kôš nepozná (jej jediná „zmiznutá“ je hard `Delete`, D-09),
//!    takže množinu vyberá **loader** (#4581).
//! 2. `uzavera_sa_mapuje_a_domena_ju_drzi` — `closed_at` → `closed_on`;
//!    uzavretý majetok sa načíta (#4581: živý je), ale `net_worth` k dátumu
//!    za uzáverou ho neobsahuje (D-46, hranica `as_of > closed_on`).
//! 3. `politika_sa_mapuje_bez_tichej_zmeny` — `policy_mode`/`policy_method`/
//!    `annual_rate` sa mapujú presne na `RevaluationPolicy`; tichý fallback
//!    na východiská (mode `none`, sadzba `0`) by znamenal, že imanie počíta
//!    inú politiku, než kniha tvrdí.
//! 4. `prazdna_kniha_dava_prazdy_assetbook` — žiadne riadky → prázdna kniha,
//!    nie kniha s jedným vymysleným majetkom; `net_worth` má prázdne súčty.
//!
//! # Harness
//! Súbor prepisuje harness `finance_wi349_asset_networth.rs` — kniha aj
//! majetky vznikajú **reálnou write-cestou** cez REST (`POST /m/finance/books`,
//! `POST …/assets`, `PUT …/assets/{id}`, `DELETE …?on=`). Priame SQL `INSERT`
//! do `fin_asset` tu **nie je potrebné**: write-cesta vygeneruje UUID id,
//! dosadí `anchor_on = opened_on` aj východiská politiky presne tak, ako ich
//! loader má nájsť — testovať loader na ručne vložených riadkoch by testovalo
//! mapovanie na dátach, ktoré write-cesta nikdy nevyprodukuje. (Priame SQL
//! by bolo na mieste len pre stĺpce, ktoré REST nedokáže nastaviť — tu to
//! netreba na nič.)

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use finance_dom::{
    rate_from_text, AssetBook, AssetStatus, RevaluationMethod, RevaluationMode, RevaluationPolicy,
};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (prepísané z `finance_wi349_asset_networth.rs`, D-37: ten istý
// harness, nevynachádzame druhý štart kníh) --------------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi407-loader-test-media")),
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
        Some(b) => builder
            .header("content-type", "application/json")
            .body(Body::from(b.to_string()))
            .unwrap(),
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

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, p, |r| r.get(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
}

/// `POST …/assets` → `asset_id`. `extra` mieša do tela voliteľné polia
/// (`policy_mode`, `policy_method`, `annual_rate`) — REST ich pozná
/// (`NewAsset`) a posielava ich ako reťazce (D-68).
async fn create_asset_full(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    name: &str,
    value_minor: i64,
    extra: Value,
) -> String {
    let mut body = json!({
        "name": name,
        "asset_type": "other",
        "currency": "EUR",
        "value_minor": value_minor,
        "opened_on": "2024-01-01",
    });
    if let (Some(base), Some(add)) = (body.as_object_mut(), extra.as_object()) {
        base.extend(add.clone());
    }
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/assets"),
        Some(token),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create {name}: {resp}");
    resp["asset_id"].as_str().unwrap().to_string()
}

async fn create_asset(app: &axum::Router, token: &str, book_id: &str, name: &str, value_minor: i64) -> String {
    create_asset_full(app, token, book_id, name, value_minor, json!({})).await
}

/// Uzávera (`status: closed` + `closed_at`) — dátum nesie operácia (D-35).
async fn close_asset(app: &axum::Router, token: &str, book_id: &str, id: &str, on: &str) {
    let (status, resp) = call(
        app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/assets/{id}"),
        Some(token),
        Some(json!({"status": "closed", "closed_at": on})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "uzavera {id}: {resp}");
}

/// Kôš (`DELETE`, operácia `asset_trash`, `trashed_at` z `?on=`).
async fn trash_asset(app: &axum::Router, token: &str, book_id: &str, id: &str, on: &str) {
    let (status, resp) = call(
        app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/assets/{id}?on={on}"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "kos {id}: {resp}");
}

/// **Testovaný objekt:** loader nad čítacím spojením uzla.
fn load_book(shared: &SharedStore, book_id: &str) -> AssetBook {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    node::modules::finance::assets::asset_book(s.read_conn(), book_id)
        .expect("loader: asset_book zlyhal")
}

fn d(s: &str) -> finance_dom::Date {
    finance_dom::Date::from_iso(s).unwrap()
}

/// Súčet EUR v `NetWorth` (testy počítajú v jednej mene).
fn sucty_eur(nw: &finance_dom::NetWorth) -> i64 {
    nw.totals_by_currency
        .iter()
        .map(|(c, m)| {
            assert_eq!(c.code, "EUR", "testuje sa jednu menu: {c}");
            m.amount_minor
        })
        .sum()
}

// =============================================================================
// 1) kôš: loader ho nevydá — doména ho nepozná, filter musí niesť most
// =============================================================================

#[tokio::test]
async fn kos_sa_nacita_nedostane() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi407-kos").await;
    create_asset(&app, &token, &book_id, "Zivy podiel", 10_000_000).await;
    let auto = create_asset(&app, &token, &book_id, "Vyhodene auto", 7_000_000).await;
    trash_asset(&app, &token, &book_id, &auto, "2026-02-01").await;

    let kniha = load_book(&shared, &book_id);
    assert_eq!(kniha.asset_count(), 1, "kôš sa v AssetBook neobjaví");
    assert_eq!(kniha.assets()[0].name, "Zivy podiel");

    // Riadok v tabuli zostáva (D-09: mäkké zmazanie) — vylúčil ho PREDIKÁT
    // loadera, nie mazanie. Bez `LIVE_ASSET_WHERE` by tu boli dva majetky.
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1",
            &[&book_id]
        ),
        2,
        "riadky sa nemažú, filtruje ich loader"
    );

    // Imanie počíta len živý riadok — keby sa kôš dostal do knihy,
    // súčet by bol 17 000 000.
    let nw = kniha.net_worth(d("2026-06-01"));
    assert_eq!(sucty_eur(&nw), 10_000_000, "kôš nesmie svietiť v imaní");
}

// =============================================================================
// 2) uzávera: `closed_at` → `closed_on`, a doména ju drží von z imania
// =============================================================================

#[tokio::test]
async fn uzavera_sa_mapuje_a_domena_ju_drzi() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi407-uzavera").await;
    let byt = create_asset(&app, &token, &book_id, "Uzavrety byt", 5_000_000).await;
    close_asset(&app, &token, &book_id, &byt, "2026-01-31").await;

    let kniha = load_book(&shared, &book_id);
    // #4581: uzavretý majetok nie je vyhodený — loader ho načíta.
    assert_eq!(kniha.asset_count(), 1, "uzavretý je živý, patrí do knihy");
    let a = &kniha.assets()[0];
    assert_eq!(a.closed_on, Some(d("2026-01-31")), "closed_at → closed_on");
    assert_eq!(a.status, AssetStatus::Closed, "status → AssetStatus");

    // D-46: k dátumu za uzáverou doména majetok neobsahuje (hranica
    // `as_of > closed_on`). Bez mapovania `closed_at` by tu stálo 5 000 000.
    let nw = kniha.net_worth(d("2026-06-01"));
    assert!(
        nw.totals_by_currency.is_empty(),
        "as_of > closed_on: majetok v imaní nie je (D-46): {nw:?}"
    );
    assert_eq!(nw.overflowed, 0, "vylúčený majetok nesmie skončiť v počítadlách");

    // Na samotnej hrane ešte započítaný je — hranica je ostrá, nie mäkká.
    let hrana = kniha.net_worth(d("2026-01-31"));
    assert_eq!(sucty_eur(&hrana), 5_000_000, "as_of == closed_on ešte započítava");
}

// =============================================================================
// 3) politika: mapovanie presne, žiadny tichý fallback na východiská
// =============================================================================

#[tokio::test]
async fn politika_sa_mapuje_bez_tichej_zmeny() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi407-politika").await;
    create_asset_full(
        &app,
        &token,
        &book_id,
        "Auto linearny",
        10_000_000,
        json!({
            "policy_mode": "appreciates",
            "policy_method": "linear",
            "annual_rate": "0.05",
        }),
    )
    .await;
    // druhý majetok bez politiky: DDL východiská (`none`/`compound`/`0`)
    // musia mapovať na doménové východiská — loader nič nedomýšľa ani
    // neprepisuje.
    create_asset(&app, &token, &book_id, "Bez politiky", 3_000_000).await;

    let kniha = load_book(&shared, &book_id);
    let a = kniha
        .find_by_name("Auto linearny")
        .expect("auto linearny v knihe");
    assert_eq!(a.policy.mode, RevaluationMode::Appreciates, "policy_mode");
    assert_eq!(a.policy.method, RevaluationMethod::Linear, "policy_method");
    assert_eq!(
        a.policy.annual_rate,
        rate_from_text("0.05").expect("0.05 je kanonicka sadzba"),
        "annual_rate presne 0.05 — tichý fallback na 0 by znil politiku"
    );
    assert!(a.policy.is_active(), "appreciates + 0.05 je aktívna politika");

    let b = kniha.find_by_name("Bez politiky").expect("bez politiky v knihe");
    assert_eq!(
        b.policy,
        RevaluationPolicy::none(),
        "DDL východiská (none/compound/0) → doménové východiská"
    );
}

// =============================================================================
// 4) prázdna kniha: prázdny AssetBook, nie vymyslený majetok
// =============================================================================

#[tokio::test]
async fn prazdna_kniha_dava_prazdy_assetbook() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _token) = book(&app, &shared, "wi407-prazdna").await;

    let kniha = load_book(&shared, &book_id);
    assert_eq!(kniha.asset_count(), 0, "žiadne riadky → žiadne majetky");
    assert!(kniha.assets().is_empty());
    assert!(kniha.links().is_empty(), "read-bridge nepreklada väzby (rez 1 ich nepíše)");

    let nw = kniha.net_worth(d("2026-06-01"));
    assert!(nw.totals_by_currency.is_empty(), "prázdna kniha → žiadne súčty");
    assert_eq!(nw.floored, 0);
    assert_eq!(nw.overflowed, 0);
}
