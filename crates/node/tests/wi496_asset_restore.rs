#![cfg(feature = "module-finance")]
//! **WI 496 (F18k): obnova majetku z koša** — `asset_restore` ako **štvrtý**
//! operčný typ rodiny `asset_*` a routa `POST …/assets/{a}/restore`.
//!
//! # Prečo samostatný op typ a nie `asset_update`
//! `asset_update` odmieta koš kódom `asset_trashed` (`assets.rs`, vetva
//! `asset_update`) a REST DTO `AssetUpdate` má `deny_unknown_fields` a žiadne
//! `trashed_at` — kôš teda nie je pole, ktoré update pozná. Karta pýta
//! variant A: `asset_restore` ako 4. typ (`ASSET_OP_TYPES` 3 → 4), ktorého
//! `apply` **vymaže** `trashed_at` (NULL je výsledok operácie, nie jej vstup —
//! na rozdiel od `asset_trash`, kde dátum nesie operácia, D-35).
//!
//! # Dve veci, ktoré tento súbor drží od seba
//! 1. **kôš ≠ uzávera** (rozhodnutie rezu 1, #4581): `trashed_at` a `closed_at`
//!    sú dva stĺpce a dve skutočnosti. Obnova z koša **nesmie** siahnuť na
//!    `closed_at` — uzavretý majetok sa obnovuje do inventúry ako uzavretý.
//!    Meria `wi496_obnova_nesmie_zrusit_uzaveru`.
//! 2. **jeden kód nesmie niesť dve pravdy** (D-127): `asset_trashed` už znamená
//!    „položka v koši sa nedá meniť“. Obnova niečoho, čo v koši **nie je**,
//!    preto dostáva menovitý kód `asset_not_trashed` (409), nie ten istý kód.
//!
//! # Živý unikát a obnova mena
//! DDL `fin_asset` má `CREATE UNIQUE INDEX fin_asset_name_live ON fin_asset
//! (book_id, lower(name)) WHERE trashed_at IS NULL`. Kým je majetok v koši,
//! jeho meno môže obsadiť iný živý majetok — obnova by vletela do indexu a
//! SQLite by ju hlásil ako `UNIQUE constraint failed`, strojovo
//! nerozlíšiteľne. Brána preto povie kolíziu **pred** zápisom (tá istá veta a
//! ten istý kód `asset_name_exists` ako `asset_update`). Meria
//! `wi496_obnova_obsadeneho_mena_je_409_asset_name_exists`.
//!
//! # Právo
//! Handler volá `require_action(…, "asset_trash")` — **tú istú akciu ako kôš**,
//! lebo obnovuje to, čo smel vyhodiť (rovnaké péro ako `restore_txn`, ktoré
//! zdieľa `txn_delete`). Rola bez práva → 403 `not_manager`.
//!
//! # Rebuild z logu
//! `fin_asset` je vo feede súčtu a `trashed_at` je v feede zámerne, takže
//! `rebuild_projection` asset operácie prehráva (merané: `wi349_rebuild…` v
//! `finance_wi349_asset_ops.rs`). Tento súbor pridáva druhú polovicu: po
//! rebuilde musí byť obnovený majetok stále **živý** (`trashed_at IS NULL`) a
//! uzávera stále platná — rebuild nesmie obnovu spracovať ako kôš.
//!
//! # Dva vyhodené majetky s rovnakým menom
//! `fin_asset_name_live` je parciálny index nad živými, takže sa nebránia
//! mená v koši. Merané (nie predpokladané): obnova do mena, ktoré drží
//! **živý** majetok, je 409 `asset_name_exists`; obnova do mena, ktoré drží
//! len **vyhodený** majetok, je 200; potom sa ten druhý neobnoví (409).
//! `wi496_dva_vyhodene_majetky_rovnakeho_mena_sa_nebrania_a_druhy_sa_neobnovi`.
//!
//! # Strop tela
//! `MAX_OP_BYTES` je 64 KiB (`finance.rs:608`) a `route_body_limit` je na
//! novej ceste pripojený (`finance.rs:2761-2768`). Merané: telo nad 64 KiB
//! → **413** `payload_too_large` s `limit_bytes: 65536`; telo pod 64 KiB
//! s neznámym kľúčom ide až k handlerovi → 422 `unknown_field`. Teda strop
//! je per-route, nie globálny axum (2 MiB).
//! `wi496_telo_nad_max_op_bytes_je_413_a_strop_plati_aj_na_obnove`.
//!
//! # WS dvere
//! WS submit `asset_*` **pripúšťa** — `ws_kinds()` vracia `RecordKind::FinOp`
//! a `parse_op` pripúšťa celý `OP_TYPES`; pred týmto MR to bolo doložené len
//! pre `asset_create` (`finance_wi349_asset_ops.rs:1542` na tejto vetve,
//! `:1535` na `cc66854` — test `wi349_rebuild_projekcie_sedi_s_zivou_projekciou`).
//! Merané pre
//! `asset_restore`: round-trip prejde a vymaže `trashed_at`, rola bez práva
//! `asset_trash` dostane `Reject` s `not_manager` — brána platí aj cez WS.
//! `wi496_ws_round_trip_asset_restore_obnovi_a_razitkuje_do_logu`,
//! `wi496_ws_brana_rola_bez_prava_je_reject_not_manager`.
//!
//! `expected_version` WS **prenáša** — `parse_op` beží v `ParseMode::Live`
//! (`finance.rs:3509-3511`) a číta ho z obálky operácie (`finance.rs:3595-3611`);
//! nezhoda je `Reject` s celou vetou `expected_version: riadok je na verzii …,
//! operacia cakala …` a majetok ostane v koši s nezvýšenou verziou
//! (`wi496_ws_expected_version_nezhoda_je_reject_a_nic_nesmeni`).
//!
//! Strop `MAX_OP_BYTES` platí aj cez WS — `validate_op` (`finance.rs:1115-1119`)
//! volá jadro pred stavovou bránou (`ws.rs:759-764`). Mierané: operácia nad
//! 64 KiB → `Reject` s celou vetou `fin.op: prevadzkuje 65536 bajtov`; tá istá
//! operácia pod 64 KiB padne na `unknown_field` (teda rozhodla veľkosť, nie
//! tvar); korektná operácia pod stropom prejde.
//! `wi496_ws_operacia_nad_max_op_bytes_je_reject_a_pod_stropom_prejde`.
//!
//! # Query parameter `?on=`
//! `trash_asset` berie `Query<AssetListQuery>`, kde `on` je dátum koša
//! (`rest_assets.rs:366-370`, pole `:81`); `restore_asset` **žiaden `Query`
//! extraktor nemá** (`rest_assets.rs:419-424`). Mierané: `?on=2026-01-01`
//! na obnove → **200**, obnova prebehne a dekodovaný záznam logu nenesie
//! žiadne `on` (`data` majú práve kľúč `asset_id`); obnova bez parametra
//! funguje rovnako.
//! `wi496_obnova_s_query_parametrom_on_prejde_a_parameter_sa_ignoruje`.
//!
//! # Dve obnovy za sebou a poradie brán
//! Merané: obnova s platnou verziou je 200; obnova so **zastaranou** verziou
//! na **živom** majetku je 409 `asset_not_trashed` — brána koša rozhoduje
//! **pred** porovnaním verzií (`assets.rs:751-782`: existencia → kôš → verzia
//! → meno), takže `expected_version` sa vtedy vôbec neporovnáva. 409
//! `expected_version` prichádza až pri obnove **skutočne v koši** so
//! zastaranou verziou. Verzia rastie o dva inkrementy (obnova + druhý trash),
//! v logu kanála je práve jeden `asset_restore`.
//! `wi496_dve_obnovy_s_tou_istou_verziou_rozhoduje_kos_a_log_ma_jeden_zaznam`.
//!
//! # `COUNT_SQL` a export knihy
//! `COUNT_SQL` počíta `fin_asset` **bez ohľadu na kôš** (`finance.rs:1254`,
//! `SELECT COUNT(*) FROM fin_asset` bez `WHERE`) — merané prírastkami
//! **2 / 1 / 1** (create = riadok + marker `fin_applied_op`, trash a obnova už
//! len marker). Export `GET …/export?format=csv|xml|qif` majetok **neobsahuje**
//! (`finance_book_export.rs:1337`, `assets: Vec::new()`). Obnova mení **ten
//! istý** riadok: `COUNT(*)` pre daný `asset_id` je 1 pred obnovou aj po nej.
//! `wi496_pocet_vidia_aj_vyhodeny_majetok_a_export_majetok_neobsahuje`.
//!
//! # Round-trip koš → obnova → koš
//! Dva inkrementy verzie navyše, druhý kôš má **vlastný** dátum (nie ten
//! pôvodný), majetok je mimo živého zoznamu a tabuľa má stále jeden riadok.
//! `wi496_kos_obnova_kos_rastie_verziu_a_druhy_kos_ma_vlastny_datum`.
//!
//! # Fixtúry (D-69/D-74)
//! `contracts/finance/asset_restore.json` (tvar odpovede) a
//! `contracts/finance/error_asset_not_trashed.json` (chybová obálka) — píše ich
//! test `wi496_fixtury_d69_pise_test_a_zivia_odpoved_sedia` z živého handlera
//! (`write_or_compare`), binárka je menovaná v jobe `contracts`.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use futures::{SinkExt, StreamExt};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::{from_hex, to_hex, Envelope, NodeStamp, Payload, RecordKind};
use myhsn_core::seq::ChannelId;
use myhsn_core::wire::{self, Ack, Header, Hello, MsgType, REJECT_RECORD, WIRE_VERSION};
use node::api::SharedStore;
use node::modules::finance;
use node::store::Store;
use rusqlite::params;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};
use tower::ServiceExt; // oneshot

// --- helpery (vzor `finance_wi349_asset_rest.rs` / `finance_wi349_asset_networth.rs`)

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi496-test-media")),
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
        Some(b) => builder
            .header("content-type", "application/json")
            .body(Body::from(b.to_string()))
            .unwrap(),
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
    (resp["book"]["book_id"].as_str().unwrap().to_string(), token)
}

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

/// TEXT stĺpec riadku `fin_asset` — `None` je (a) riadok neexistuje,
/// (b) stĺpec je NULL. Testy to rozlišujú vlastným dotazom na existenciu.
fn text_col(shared: &SharedStore, column: &str, book_id: &str, asset_id: &str) -> Option<String> {
    let sql = format!(
        "SELECT {column} FROM fin_asset WHERE book_id = ?1 AND asset_id = ?2 \
         AND {column} IS NOT NULL"
    );
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(&sql, params![book_id, asset_id], |r| r.get::<_, String>(0))
        .ok()
}

fn version(shared: &SharedStore, book_id: &str, asset_id: &str) -> i64 {
    q_i64(
        shared,
        "SELECT version FROM fin_asset WHERE book_id = ?1 AND asset_id = ?2",
        &[&book_id, &asset_id],
    )
}

/// `POST …/assets` → `asset_id` (id generuje uzol).
async fn create_asset(app: &axum::Router, token: &str, book_id: &str, name: &str) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/assets"),
        Some(token),
        Some(json!({
            "name": name,
            "asset_type": "other",
            "currency": "EUR",
            "value_minor": 35000,
            "opened_on": "2024-01-01",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create {name}: {resp}");
    resp["asset_id"].as_str().unwrap().to_string()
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

/// **Nová cesta tohto MR:** `POST …/assets/{a}/restore`. Telo je povinné
/// (`CodedJson`), smie byť prázdny objekt — `expected_version` je jediné
/// pole, ktoré DTO pozná.
async fn restore_asset(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    id: &str,
    body: Value,
) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/assets/{id}/restore"),
        Some(token),
        Some(body),
    )
    .await
}

async fn list(app: &axum::Router, token: &str, book_id: &str, query: &str) -> Value {
    let (status, resp) = call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/assets{query}"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "list{query}: {resp}");
    resp
}

fn names(list: &Value) -> Vec<String> {
    list["items"]
        .as_array()
        .expect("items pole")
        .iter()
        .map(|it| it["name"].as_str().unwrap_or_default().to_string())
        .collect()
}

// ===========================================================================
// 1) kôš → obnova
// ===========================================================================

/// **Základ karty:** `trash` → `restore` = 200, `trashed_at` je `NULL` a
/// majetok je opäť v zozname živých (`trashed_at IS NULL`), nie len v
/// zozname s `include_trashed=1`.
#[tokio::test]
async fn wi496_obnova_po_kosi_vyrazi_trashed_at_a_majetok_sa_vracia_do_zoznamu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = book(&app, &shared, "wi496-zaklad").await;
    let id = create_asset(&app, &owner, &book_id, "Kolo").await;

    trash_asset(&app, &owner, &book_id, &id, "2026-05-05").await;
    assert_eq!(
        text_col(&shared, "trashed_at", &book_id, &id).as_deref(),
        Some("2026-05-05"),
        "kôš musí byť v projekcii — inak obnova neobnovuje nič"
    );
    assert_eq!(
        names(&list(&app, &owner, &book_id, "").await),
        Vec::<String>::new(),
        "vyhodený majetok v živom zozname nie je"
    );

    let (status, ack) = restore_asset(&app, &owner, &book_id, &id, json!({})).await;
    assert_eq!(status, StatusCode::OK, "obnova: {ack}");
    for k in ["op_id", "record_hash", "seq"] {
        assert!(ack.get(k).is_some(), "ack nesie {k}: {ack}");
    }

    // **jadro karty:** `trashed_at IS NULL`
    assert_eq!(
        text_col(&shared, "trashed_at", &book_id, &id),
        None,
        "obnova musí vymazať trashed_at (NULL je výsledok, nie prepis dátumom)"
    );
    // riadok **nezostal** — kôš je mäkké zmazanie (D-09), obnova je prepne späť
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1 AND asset_id = ?2",
            &[&book_id, &id]
        ),
        1,
        "riadok žije ďalej (D-09, žiadny hard delete)"
    );
    // create=1, trash=2, restore=3 — verzia rastie o každú operáciu
    assert_eq!(version(&shared, &book_id, &id), 3, "verzia po obnove");
    // a majetok je opäť v živom zozname
    assert_eq!(
        names(&list(&app, &owner, &book_id, "").await),
        vec!["Kolo".to_string()]
    );
}

// ===========================================================================
// 2) kôš ≠ uzávera (#4581)
// ===========================================================================

/// **Podmienka karty:** obnova **nesmie** zrušiť uzáveru. `closed_at` ani
/// `status` sa obnovou nemenia — kôš a uzávera sú dve rôzne skutočnosti.
#[tokio::test]
async fn wi496_obnova_nesmie_zrusit_uzaveru() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = book(&app, &shared, "wi496-uzavera").await;
    let id = create_asset(&app, &owner, &book_id, "Byt 3+1").await;

    close_asset(&app, &owner, &book_id, &id, "2025-06-30").await;
    assert_eq!(
        text_col(&shared, "closed_at", &book_id, &id).as_deref(),
        Some("2025-06-30"),
        "uzávera pred košom"
    );
    trash_asset(&app, &owner, &book_id, &id, "2026-01-10").await;
    assert_eq!(
        text_col(&shared, "closed_at", &book_id, &id).as_deref(),
        Some("2025-06-30"),
        "kôš sám uzáveru nemení (#4581)"
    );

    let (status, ack) = restore_asset(&app, &owner, &book_id, &id, json!({})).await;
    assert_eq!(status, StatusCode::OK, "obnova uzavretého majetku: {ack}");

    assert_eq!(
        text_col(&shared, "closed_at", &book_id, &id).as_deref(),
        Some("2025-06-30"),
        "obnova z koša NESMIE siahnuť na closed_at — uzávera pretrváva"
    );
    assert_eq!(
        text_col(&shared, "trashed_at", &book_id, &id),
        None,
        "kôš vymazaný"
    );
    assert_eq!(
        text_col(&shared, "status", &book_id, &id).as_deref(),
        Some("closed"),
        "stav `closed` sa obnovou nemení"
    );
    // aj na drôte: detail hovorí to isté
    let (status, detail) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/assets/{id}"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "detail: {detail}");
    assert_eq!(detail["closed_at"], json!("2025-06-30"), "uzávera na drôte");
    assert_eq!(detail["status"], json!("closed"), "stav na drôte");
    assert!(detail["trashed_at"].is_null(), "kôš na drôte je null");
}

// ===========================================================================
// 3) obnova niečoho, čo v koši nie je
// ===========================================================================

/// **409 `asset_not_trashed`** — nie `asset_trashed`. Ten už znamená „položka
/// v koši sa nedá meniť“ a jeden kód by niesol dve pravdy (D-127). Odmietnutie
/// nič nezapíše.
#[tokio::test]
async fn wi496_obnova_ziveho_majetku_je_409_asset_not_trashed() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = book(&app, &shared, "wi496-nieje-v-kosi").await;
    let id = create_asset(&app, &owner, &book_id, "Auto").await;

    let (status, resp) = restore_asset(&app, &owner, &book_id, &id, json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT, "živý majetok: {resp}");
    assert_eq!(
        resp["code"].as_str(),
        Some("asset_not_trashed"),
        "kód je asset_not_trashed, nie asset_trashed (D-127): {resp}"
    );
    assert_eq!(
        version(&shared, &book_id, &id),
        1,
        "odmietnutie nič nezapíše"
    );
    assert_eq!(text_col(&shared, "trashed_at", &book_id, &id), None);

    // druhá polovica tej istej vety: obnova už obnovenej položky je totiež
    // „nie je v koši“ — idempotencia je vo výslednom stave, nie v počte operácií
    trash_asset(&app, &owner, &book_id, &id, "2026-02-02").await;
    let (status, _) = restore_asset(&app, &owner, &book_id, &id, json!({})).await;
    assert_eq!(status, StatusCode::OK, "prvá obnova: {status}");
    let (status, resp) = restore_asset(&app, &owner, &book_id, &id, json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT, "druhá obnova: {resp}");
    assert_eq!(resp["code"].as_str(), Some("asset_not_trashed"), "{resp}");
}

// ===========================================================================
// 4) neexistujúci majetok
// ===========================================================================

/// Neexistujúci `asset_id` = existujúci kód `asset_not_found` (404), nie nový
/// kód — existencia riadku je tá istá trieda ako pri `GET`/`PUT`/`DELETE`.
#[tokio::test]
async fn wi496_obnova_neexistujuceho_je_404_asset_not_found() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = book(&app, &shared, "wi496-neexistuje").await;
    let cudzie = "bbbbbbbb-0000-4000-8000-000000000496";

    let (status, resp) = restore_asset(&app, &owner, &book_id, cudzie, json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "neexistujúci: {resp}");
    assert_eq!(resp["code"].as_str(), Some("asset_not_found"), "{resp}");
}

// ===========================================================================
// 5) expected_version (D-64)
// ===========================================================================

/// `expected_version` je pole **tela** (D-64) a putuje do obálky operácie;
/// nezhoda má existujúci kód `expected_version` (409) — žiadny nový kód.
#[tokio::test]
async fn wi496_expected_version_nezhoda_je_409_expected_version() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = book(&app, &shared, "wi496-verzia").await;
    let id = create_asset(&app, &owner, &book_id, "Lodica").await;
    trash_asset(&app, &owner, &book_id, &id, "2026-03-03").await;
    assert_eq!(version(&shared, &book_id, &id), 2, "create + trash = 2");

    // stará verzia: klient čaká 1, riadok je na 2
    let (status, resp) =
        restore_asset(&app, &owner, &book_id, &id, json!({"expected_version": 1})).await;
    assert_eq!(status, StatusCode::CONFLICT, "nezhoda verzie: {resp}");
    assert_eq!(resp["code"].as_str(), Some("expected_version"), "{resp}");
    assert_eq!(
        text_col(&shared, "trashed_at", &book_id, &id).as_deref(),
        Some("2026-03-03"),
        "odmietnutá obnova nesmie majetok vytiahnuť z koša"
    );

    // správna verzia prejde
    let (status, resp) =
        restore_asset(&app, &owner, &book_id, &id, json!({"expected_version": 2})).await;
    assert_eq!(status, StatusCode::OK, "správna verzia: {resp}");
    assert_eq!(text_col(&shared, "trashed_at", &book_id, &id), None);
}

/// Telo s neznámym kľúčom má strojový kód `unknown_field` (422) — DTO má
/// `deny_unknown_fields`, rovnako ako `AssetUpdate`.
#[tokio::test]
async fn wi496_telo_s_neznamym_klucom_je_422_unknown_field() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = book(&app, &shared, "wi496-telo").await;
    let id = create_asset(&app, &owner, &book_id, "Strom").await;
    trash_asset(&app, &owner, &book_id, &id, "2026-04-04").await;

    let (status, resp) =
        restore_asset(&app, &owner, &book_id, &id, json!({"trashed_at": null})).await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "neznámy kľúč: {resp}"
    );
    assert_eq!(resp["code"].as_str(), Some("unknown_field"), "{resp}");
    assert_eq!(
        text_col(&shared, "trashed_at", &book_id, &id).as_deref(),
        Some("2026-04-04"),
        "odmietnuté telo nič nezapíše"
    );
}

// ===========================================================================
// 6) živý unikát `fin_asset_name_live`
// ===========================================================================

/// Kým bol majetok v koši, jeho meno obsadil iný živý majetok (parciálny
/// index `WHERE trashed_at IS NULL` to dovoľuje). Obnova by vletela do indexu —
/// brána musí povedať 409 `asset_name_exists` **pred** zápisom, nie
/// `UNIQUE constraint failed` z SQLite.
#[tokio::test]
async fn wi496_obnova_obsadeneho_mena_je_409_asset_name_exists() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = book(&app, &shared, "wi496-meno").await;
    let prvy = create_asset(&app, &owner, &book_id, "Byt 3+1").await;
    trash_asset(&app, &owner, &book_id, &prvy, "2026-05-05").await;

    // meno obsadí nový živý majetok — index ho nepustí, kým je prvý v koši
    let druhy = create_asset(&app, &owner, &book_id, "Byt 3+1").await;
    assert_ne!(prvy, druhy);
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1 AND lower(name) = lower('byt 3+1') AND trashed_at IS NULL",
            &[&book_id]
        ),
        1,
        "obsadené meno má práve jedného živého majiteľa"
    );

    let (status, resp) = restore_asset(&app, &owner, &book_id, &prvy, json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT, "kolízia mena: {resp}");
    assert_eq!(resp["code"].as_str(), Some("asset_name_exists"), "{resp}");
    assert_eq!(
        resp["error"].as_str(),
        Some("asset_name_exists: meno 'Byt 3+1' uz ma iny majetok"),
        "presné znenie správy (merané na odpovedi handleru) — rovnaké ako pri \
         `asset_update`, D-127: {resp}"
    );
    assert_eq!(
        text_col(&shared, "trashed_at", &book_id, &prvy).as_deref(),
        Some("2026-05-05"),
        "odmietnutá obnova nechá majetok v koši — inak by sme porušili index"
    );
    assert_eq!(
        version(&shared, &book_id, &prvy),
        2,
        "ani verzia sa nepohne"
    );
}

// ===========================================================================
// 7) rolová brána
// ===========================================================================

/// Obnovuje len ten, kto smel vyhodiť: `require_action(…, "asset_trash")`.
/// Accountant/Member/Reader → 403 `not_manager`, Manager → 200. Nečlen → 404
/// `book_not_found` (existencia knihy netečie).
#[tokio::test]
async fn wi496_brana_rola_bez_prava_asset_trash_je_403_not_manager() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = book(&app, &shared, "wi496-rola").await;
    let reader = add_member(&app, &shared, &owner, &book_id, "wi496-cital", "reader").await;
    let accountant = add_member(
        &app,
        &shared,
        &owner,
        &book_id,
        "wi496-uctovnik",
        "accountant",
    )
    .await;
    let member = add_member(&app, &shared, &owner, &book_id, "wi496-clen", "member").await;
    let manager = add_member(&app, &shared, &owner, &book_id, "wi496-manager", "manager").await;
    let (_fid, foreign) = make_session(&shared, "wi496-cudzinec", &[&seed_for("wi496-cudzinec")]);

    let id = create_asset(&app, &owner, &book_id, "Kotol").await;
    trash_asset(&app, &owner, &book_id, &id, "2026-06-06").await;

    for (meno, token) in [
        ("reader", &reader),
        ("accountant", &accountant),
        ("member", &member),
    ] {
        let (status, resp) = restore_asset(&app, token, &book_id, &id, json!({})).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{meno}: {resp}");
        assert_eq!(resp["code"].as_str(), Some("not_manager"), "{meno}: {resp}");
    }
    let (status, resp) = restore_asset(&app, &foreign, &book_id, &id, json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "nečlen: {resp}");
    assert_eq!(
        resp["code"].as_str(),
        Some("book_not_found"),
        "nečlen: {resp}"
    );

    assert_eq!(
        text_col(&shared, "trashed_at", &book_id, &id).as_deref(),
        Some("2026-06-06"),
        "odmietnutia rolou nič nezapíšu"
    );

    let (status, resp) = restore_asset(&app, &manager, &book_id, &id, json!({})).await;
    assert_eq!(status, StatusCode::OK, "správca obnoví: {resp}");
    assert_eq!(text_col(&shared, "trashed_at", &book_id, &id), None);
}

// ===========================================================================
// 8) rebuild z logu
// ===========================================================================

/// `fin_asset` je vo feede súčtu a `trashed_at` je v feede zámerne, takže
/// `rebuild_projection` asset operácie prehráva. Druhá polovica: obnova sa
/// **nesmie** správať ako kôš — po replayi musí byť `trashed_at` stále `NULL`,
/// `closed_at` stále platný a súčet knihy ten istý.
#[tokio::test]
async fn wi496_rebuild_z_logu_nesmie_obnovu_brat_kos() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = book(&app, &shared, "wi496-rebuild").await;
    let id = create_asset(&app, &owner, &book_id, "Chata").await;
    close_asset(&app, &owner, &book_id, &id, "2025-09-09").await;
    trash_asset(&app, &owner, &book_id, &id, "2026-07-07").await;
    let (status, ack) = restore_asset(&app, &owner, &book_id, &id, json!({})).await;
    assert_eq!(status, StatusCode::OK, "obnova: {ack}");

    let ziva = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &book_id).expect("súčet živá projekcia")
    };
    let ziva_version = version(&shared, &book_id, &id);
    assert_eq!(ziva_version, 4, "create + close + trash + restore = 4");

    let rebuilt = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &book_id).expect("rebuild musí pustiť asset_restore")
    };
    assert_eq!(
        rebuilt, ziva,
        "rebuild musí dať tú istú projekciu aj súčet (D-35)"
    );
    assert_eq!(
        text_col(&shared, "trashed_at", &book_id, &id),
        None,
        "po rebuilde musí byť obnovený majetok stále živý — rebuild nesmie \
         obnovu spracovať ako kôš"
    );
    assert_eq!(
        text_col(&shared, "closed_at", &book_id, &id).as_deref(),
        Some("2025-09-09"),
        "uzávera prežije rebuild aj obnovu"
    );
    assert_eq!(
        version(&shared, &book_id, &id),
        ziva_version,
        "verzia sa replayom nesmie posunúť (deterministická aplikácia)"
    );
    assert_eq!(
        names(&list(&app, &owner, &book_id, "").await),
        vec!["Chata".to_string()],
        "po rebuilde je majetok opäť v živom zozname"
    );
}

// ===========================================================================
// 9) fixtúry (D-69/D-74)
// ===========================================================================

fn contracts_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/finance")
}

fn sorted_keys(v: &Value) -> Vec<String> {
    let mut k: Vec<String> = v.as_object().expect("objekt").keys().cloned().collect();
    k.sort();
    k
}

/// Vzor `write_or_compare` z `finance_wi66_report_builder.rs` (D-81):
/// fixtúru generuje test zo skutočnej odpovede (`UPDATE_CONTRACTS=1`),
/// bez neho porovnáva bajt od bajtu.
fn write_or_compare(name: &str, got: &Value) {
    let path = contracts_dir().join(name);
    let want = serde_json::to_string_pretty(got).expect("pretty json") + "\n";
    if std::env::var("UPDATE_CONTRACTS").is_ok() {
        std::fs::write(&path, &want).expect("zapis fixture");
        return;
    }
    let old = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "fixtúra {}: {e} (generuj UPDATE_CONTRACTS=1)",
            path.display()
        )
    });
    assert_eq!(old, want, "fixtúra {name} sa nezhoduje so živou odpoveďou");
}

/// **Fixtúry tohto MR:** `asset_restore.json` (tvar odpovede obnovy) a
/// `error_asset_not_trashed.json` (chybová obálka kódu `asset_not_trashed`).
/// Obidve píše test z **živého handlera** — kľúče, `code` aj text `error` sú
/// merané, nie prepísané z karty (D-69/D-81). Prefix `error_` drží stráž
/// `wi310_straz_nazvy_error_fixtur_drzia_prefix_error`: každá obálka
/// `{code, error}` v `contracts/finance/` ho musí mať, inak `ls
/// contracts/finance/error_*` nie je úplný zoznam chybových kontraktov.
#[tokio::test]
async fn wi496_fixtury_d69_pise_test_a_zivia_odpoved_sedia() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = book(&app, &shared, "wi496-fixtury").await;
    let id = create_asset(&app, &owner, &book_id, "Pokladna").await;

    // (a) chybová obálka — živé odmietnutie živého majetku
    let (status, err) = restore_asset(&app, &owner, &book_id, &id, json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT, "živý majetok: {err}");
    assert_eq!(err["code"].as_str(), Some("asset_not_trashed"), "{err}");
    write_or_compare(
        "error_asset_not_trashed.json",
        &json!({"code": err["code"], "error": err["error"]}),
    );

    // (b) tvar odpovede obnovy
    trash_asset(&app, &owner, &book_id, &id, "2026-08-08").await;
    let (status, ack) = restore_asset(&app, &owner, &book_id, &id, json!({})).await;
    assert_eq!(status, StatusCode::OK, "obnova: {ack}");
    let hash = ack["record_hash"].as_str().unwrap_or_default();
    assert_eq!(hash.len(), 64, "record_hash je hex 64 znakov: {ack}");
    assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()), "hex: {hash}");
    assert!(ack["seq"].is_i64(), "seq je integer: {ack}");
    let op_id = ack["op_id"].as_str().unwrap_or_default();
    assert_eq!(op_id.len(), 36, "op_id je uuid: {op_id}");
    assert_eq!(&op_id[14..15], "4", "uuid verzia 4: {op_id}");

    write_or_compare(
        "asset_restore.json",
        &json!({
            "endpoint": "POST /m/finance/books/{b}/assets/{a}/restore",
            "klice": sorted_keys(&ack),
            "pozor_operacia": "Obnova je samostatný OP_TYPE `asset_restore` (WI 496, variant A karty) — nie `asset_trash` s null ako u transakcií a kategórií. `apply` vymaže `trashed_at` (NULL je výsledok, nie vstup operácie) a **nesiahne** na `closed_at`: kôš a uzávera sú dve rôzne skutočnosti (#4581). Merané: `wi496_obnova_po_kosi_vyrazi_trashed_at_a_majetok_sa_vracia_do_zoznamu`, `wi496_obnova_nesmie_zrusit_uzaveru`.",
            "pozor_odmietnutia": "Kódy, ktoré táto cesta reálne vracia (merané v `crates/node/tests/wi496_asset_restore.rs`): **409** `asset_not_trashed` (majetok nie je v koši — obnovovať sa nedá), **404** `asset_not_found` (riadok neexistuje), **409** `asset_name_exists` (meno medzitým obsadil iný živý majetok; parciálny index `fin_asset_name_live`), **409** `expected_version` (nezhoda optimistického zámku), **403** `not_manager` (rola bez práva `asset_trash`), **404** `book_not_found` (nečlen), **422** `unknown_field` (neznámy kľúč tela). Obálka `error` + `code` — FE mapuje `code`, nie text (D-68).",
            "pozor_role": "Handler volá `require_action(…, asset_trash)` — tú istú akciu ako kôš, lebo obnovuje to, čo smel vyhodiť (rovnaké péro ako `restore_txn` zdieľajúce `txn_delete`). Vlastník a Správca 200; Účtovník/Člen/Čitateľ 403 `not_manager`. Merané: `wi496_brana_rola_bez_prava_asset_trash_je_403_not_manager`.",
            "request": {
                "endpoint": "POST /m/finance/books/{b}/assets/{a}/restore",
                "pravidla": [
                    "`asset_id` sa berie z **cesty**, nie z tela — dve pravdy o tom, ktorá položka sa obnovuje, nie sú prípustné",
                    "telo je povinné (`CodedJson`), prázdny objekt `{}` je platný",
                    "`expected_version` je voliteľné pole tela a putuje do **obálky** operácie, nie do `data` (D-64)",
                    "`trashed_at` sa v tele neposiela — obnova nemaže dátum, ona ho vymaže"
                ],
                "telo": {"expected_version": "voliteľné, integer"}
            },
            "status": 200,
            "typy": {
                "op_id": "string uuid v4 — id operácie `asset_restore` appendnutej do ledger kanála knihy",
                "record_hash": "string hex 64 znakov — dôkaz, že obnova je v logu, nie len v projekcii",
                "seq": "integer — poradie záznamu v ledger kanáli knihy (D-25); klient ho neposiela"
            }
        }),
    );

    // kľúče fixtúry musia sedieť so živou odpoveďou aj po prečítaní zo disku
    let want: Value = serde_json::from_str(
        &std::fs::read_to_string(contracts_dir().join("asset_restore.json")).expect("fixture"),
    )
    .expect("platný JSON");
    assert_eq!(
        want["klice"],
        Value::Array(
            sorted_keys(&ack)
                .iter()
                .map(|k| Value::String(k.clone()))
                .collect()
        ),
        "fixtúra menuje kľúče, ktoré uzol reálne vracia"
    );
    let err_fx: Value = serde_json::from_str(
        &std::fs::read_to_string(contracts_dir().join("error_asset_not_trashed.json"))
            .expect("fixture"),
    )
    .expect("platný JSON");
    assert_eq!(err_fx["code"], err["code"], "fixtúra menuje ten istý kód");
}

// ===========================================================================
// 12) dva **vyhodené** majetky s rovnakým menom (parciálny index) — merané
// ===========================================================================

/// `fin_asset_name_live` je parciálny index `WHERE trashed_at IS NULL`, takže
/// sa navzájom nebránia **živé** mená. Test meria tri veci, nedokóduje ich:
/// 1. majetok s rovnakým menom sa dá založiť, kým je prvý v koši (a je živý),
/// 2. obnova majetku, ktorého meno práve drží **živý** iný majetok, je
///    409 `asset_name_exists` (brána sa pýta `asset_id_by_name`, ktorý číta
///    len živé — `assets.rs:397-408`),
/// 3. keď sú **oba** v koši, obnova prvého prejde (200) a obnova druhého
///    potom **nie** — meno už drží prvý obnovený.
#[tokio::test]
async fn wi496_dva_vyhodene_majetky_rovnakeho_mena_sa_nebrania_a_druhy_sa_neobnovi() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = book(&app, &shared, "wi496-dva-kos").await;

    let prvy = create_asset(&app, &owner, &book_id, "Chata").await;
    trash_asset(&app, &owner, &book_id, &prvy, "2026-05-05").await;

    // (1) druhé založenie s rovnakým menom prejde — prvý je v koši
    let druhy = create_asset(&app, &owner, &book_id, "Chata").await;
    assert_ne!(prvy, druhy, "musí ísť o dva rôzne riadky");
    assert_eq!(
        text_col(&shared, "trashed_at", &book_id, &druhy),
        None,
        "druhý majetok MUSÍ byť živý — inak test nemerí kolíziu s živým menom"
    );
    assert_eq!(
        names(&list(&app, &owner, &book_id, "").await),
        vec!["Chata".to_string()],
        "v živom zozname je práve jeden majetok tohto mena"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1 AND lower(name) = lower('chata')",
            &[&book_id]
        ),
        2,
        "riadky sú dva (jeden živý, jeden v koši) — index nezmazal nič"
    );

    // (2) obnova prvého narazí na živé meno
    let (status, resp) = restore_asset(&app, &owner, &book_id, &prvy, json!({})).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "kolízia s živým menom: {resp}"
    );
    assert_eq!(resp["code"].as_str(), Some("asset_name_exists"), "{resp}");
    assert_eq!(
        text_col(&shared, "trashed_at", &book_id, &prvy).as_deref(),
        Some("2026-05-05"),
        "odmietnutá obnova nechá prvého v koši"
    );

    // (3) oba v koši → obnova prvého prejde; obnova druhého už nie
    trash_asset(&app, &owner, &book_id, &druhy, "2026-05-06").await;
    assert_eq!(
        names(&list(&app, &owner, &book_id, "").await),
        Vec::<String>::new(),
        "obidva sú v koši, živý zoznam je prázdny"
    );
    let (status, resp) = restore_asset(&app, &owner, &book_id, &prvy, json!({})).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "obnova do obsadeného mena **iným vyhodeným** majetkom musí prejsť: {resp}"
    );
    assert_eq!(
        text_col(&shared, "trashed_at", &book_id, &prvy),
        None,
        "prvý je po obnove živý"
    );

    let (status, resp) = restore_asset(&app, &owner, &book_id, &druhy, json!({})).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "druhý sa neobnoví, lebo meno práve drží prvý obnovený: {resp}"
    );
    assert_eq!(resp["code"].as_str(), Some("asset_name_exists"), "{resp}");
    assert_eq!(
        resp["error"].as_str(),
        Some("asset_name_exists: meno 'Chata' uz ma iny majetok"),
        "rovnaké znenie ako pri `asset_update` — jeden kód jedna správa (D-127): {resp}"
    );
    assert_eq!(
        text_col(&shared, "trashed_at", &book_id, &druhy).as_deref(),
        Some("2026-05-06"),
        "druhý ostáva v koši"
    );
    assert_eq!(
        names(&list(&app, &owner, &book_id, "").await),
        vec!["Chata".to_string()],
        "živé meno má po celom slede práve jeden majetok — index neporušený"
    );
}

// ===========================================================================
// 13) strop tela na novej ceste (`MAX_OP_BYTES`, 64 KiB) — merané
// ===========================================================================

/// Volanie s **surovým** telom (nie `Value`), aby test vedel presnú dĺžku
/// a dostal aj ne-JSON odpoveď vrstvy.
async fn call_raw(
    app: &axum::Router,
    method: Method,
    path: &str,
    token: Option<&str>,
    raw: &str,
) -> (StatusCode, Vec<u8>) {
    let mut builder = Request::builder().method(method.clone()).uri(path);
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    let req = builder
        .header("content-type", "application/json")
        .body(Body::from(raw.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 22)
        .await
        .unwrap()
        .to_vec();
    (status, bytes)
}

/// `MAX_OP_BYTES` je **64 KiB** (`finance.rs:608`) a na novej ceste je
/// pripojený `route_body_limit` (`finance.rs:2761-2768`), teda rovnako ako
/// na `DELETE …/assets/{a}` (`finance.rs:2738-2746`). Test meria, či sa
/// strop uplatňuje aj tu, a pinuje **súčasný** stav: 413 + obálka.
#[tokio::test]
async fn wi496_telo_nad_max_op_bytes_je_413_a_strop_plati_aj_na_obnove() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = book(&app, &shared, "wi496-limit").await;
    let id = create_asset(&app, &owner, &book_id, "Strop").await;
    trash_asset(&app, &owner, &book_id, &id, "2026-05-05").await;
    let path = format!("/m/finance/books/{book_id}/assets/{id}/restore");

    // (a) telo **pod** 64 KiB s neznámym kľúčom: až k handlerovi → 422
    //     `unknown_field`. Toto dokazuje, že 413 v (b) nerobí handler ani
    //     globálny axum strop (2 MiB), ale per-route vrstva s 64 KiB.
    let pod = format!(r#"{{"vypln":"{}"}}"#, "x".repeat(60 * 1024));
    assert!(
        pod.len() < 64 * 1024 && pod.len() > 60 * 1024,
        "kontrolné telo musí byť pod 64 KiB: {} B",
        pod.len()
    );
    let (status, bytes) = call_raw(&app, Method::POST, &path, Some(&owner), &pod).await;
    let text = String::from_utf8_lossy(&bytes).to_string();
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "pod stropom: {text}"
    );
    let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    assert_eq!(v["code"].as_str(), Some("unknown_field"), "{text}");

    // (b) telo **nad** 64 KiB: vrstva odpovie skôr, než sa handler zavolá
    let nad = format!(
        r#"{{"expected_version":1,"vypln":"{}"}}"#,
        "x".repeat(70 * 1024)
    );
    assert!(nad.len() > 64 * 1024, "telá nad stropom: {} B", nad.len());
    let (status, bytes) = call_raw(&app, Method::POST, &path, Some(&owner), &nad).await;
    let text = String::from_utf8_lossy(&bytes).to_string();
    assert_eq!(
        status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "nad 64 KiB musí byť 413 (per-route strop `MAX_OP_BYTES`): {text}"
    );
    let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    assert_eq!(
        v["code"].as_str().unwrap_or(""),
        "payload_too_large",
        "413 musí byť v obálke s kódom payload_too_large: {text}"
    );
    assert_eq!(
        v["limit_bytes"].as_u64(),
        Some(64 * 1024),
        "obálka musí hlásiť per-route strop 65536 B, nie globálny: {text}"
    );

    // (c) odmietnutá obnova **nič** nespraví — majetok je stále v koši
    assert_eq!(
        text_col(&shared, "trashed_at", &book_id, &id).as_deref(),
        Some("2026-05-05"),
        "413 nesmie obnoviť majetok"
    );
}

// ===========================================================================
// 11) WS dvere (merané, nie odhadnuté)
// ===========================================================================
//
// `Modules::ws_kinds()` pre finance vracia `RecordKind::FinOp` a `validate_op`
// ide cez `parse_op`, ktorý pripúšťa **celý** `OP_TYPES` — teda aj `asset_*`.
// Dôkaz, že asset operácia cez WS prešla už pred touto kartou, je
// `finance_wi349_asset_ops.rs:1542` (`ok(…, "asset_create", …)` v teste
// `wi349_rebuild_projekcie_sedi_s_zivou_projekciou`; na `cc66854` je ten
// riadok `:1535`). Tento blok pridáva druhú polovicu:
// `asset_restore` cez WS, tou istou cestou ako REST (`pre_append_check` →
// `gate_op` → `apply_op`, D-37).

const RECV_TIMEOUT: Duration = Duration::from_secs(10);
type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Uzol na náhodnom portu **nad tou istou** `SharedStore`, akú čítajú REST
/// volania a SQL dotazy testu.
async fn spawn(shared: &SharedStore) -> SocketAddr {
    let app = router_with(shared.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    addr
}

struct Ws {
    sink: futures::stream::SplitSink<WsStream, Message>,
    stream: futures::stream::SplitStream<WsStream>,
}

impl Ws {
    async fn connect(addr: SocketAddr) -> Self {
        let (ws, _resp) = connect_async(format!("ws://{addr}/ws")).await.unwrap();
        let (sink, stream) = ws.split();
        Self { sink, stream }
    }

    async fn send_raw(&mut self, msg_type: MsgType, payload: &[u8]) {
        let header = Header {
            version: WIRE_VERSION,
            msg_type: msg_type as u8,
            channel: 0,
            len: payload.len() as u32,
        };
        self.sink
            .send(Message::Binary(wire::encode_frame(&header, payload).into()))
            .await
            .unwrap();
    }

    async fn hello(&mut self) {
        self.send_raw(
            MsgType::Hello,
            &wire::encode_hello(&Hello {
                proto_min: 0,
                proto_max: 0,
                caps: vec!["sync".to_string()],
                watermarks: vec![],
                session: None,
            }),
        )
        .await;
        let (mt, _) = self.frame().await;
        assert_eq!(mt, MsgType::HelloAck as u8, "na Hello čakáme HelloAck");
    }

    async fn frame(&mut self) -> (u8, Vec<u8>) {
        loop {
            let msg = tokio::time::timeout(RECV_TIMEOUT, self.stream.next())
                .await
                .expect("timeout: správa nedošla v časovom okne")
                .expect("stream sa zavrel predčasne")
                .expect("chyba WebSocket");
            match msg {
                Message::Binary(bytes) => {
                    let (hdr, payload) = wire::decode_frame(&bytes).expect("platný frame");
                    return (hdr.msg_type, payload.to_vec());
                }
                Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => continue,
                other => panic!("neočakávaná správa: {other:?}"),
            }
        }
    }

    /// Pošli `fin.op` a vráť buď `Ack`, alebo dôvod Rejectu.
    async fn append(
        &mut self,
        seed: &[u8; 32],
        channel: ChannelId,
        op: &Value,
    ) -> Result<Ack, (u16, String)> {
        self.send_raw(MsgType::Record, &fin_envelope(seed, channel, op))
            .await;
        self.read_result().await
    }

    async fn read_result(&mut self) -> Result<Ack, (u16, String)> {
        loop {
            let (mt, payload) = self.frame().await;
            match MsgType::from_u8(mt) {
                Some(MsgType::Record)
                | Some(MsgType::RoleUpdate)
                | Some(MsgType::ChannelRoleUpdate) => continue,
                Some(MsgType::Ack) => return Ok(wire::decode_ack(&payload).unwrap()),
                Some(MsgType::Reject) => {
                    let r = wire::decode_reject(&payload).unwrap();
                    return Err((r.code, r.reason));
                }
                other => panic!("očakávaný Ack/Reject, prišiel typ {other:?}"),
            }
        }
    }
}

fn fin_envelope(seed: &[u8; 32], channel: ChannelId, op: &Value) -> Vec<u8> {
    Envelope::build(
        seed,
        &Payload::FinOp { op: op.to_string() },
        NodeStamp::new(channel, 0, 0, [0u8; 32]),
        b"",
        None,
    )
    .encode()
}

fn hex32(hex: &str) -> ChannelId {
    let raw = from_hex(hex).expect("hex kanála");
    let mut id = [0u8; 32];
    id.copy_from_slice(&raw);
    id
}

/// `ts` je pevné číslo, nie `now()` — `apply` nepozná hodiny (D-35).
const TS: i64 = 1_767_225_600;

fn op_value(op_id: &str, kind: &str, book_id: &str, by: &str, data: Value) -> Value {
    json!({
        "op_id": op_id,
        "type": kind,
        "book_id": book_id,
        "ts": TS,
        "by": by,
        "data": data,
    })
}

/// Kniha + **kanál a seed** vlastníka: WS append razítkuje záznam do logu
/// kanála, preto potrebuje seed podpisujúceho zariadenia aj id kanála.
async fn book_ws(
    app: &axum::Router,
    shared: &SharedStore,
    name: &str,
) -> (String, ChannelId, String, [u8; 32], String) {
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
    assert_eq!(status, StatusCode::CREATED, "kniha {name}: {resp}");
    (
        resp["book"]["book_id"].as_str().unwrap().to_string(),
        hex32(resp["channel"].as_str().unwrap()),
        to_hex(&owner_id),
        seed,
        token,
    )
}

/// Hex account id podľa mena — `by` operácie musí byť **account id**, nie token.
fn account_hex(shared: &SharedStore, username: &str) -> String {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(
            "SELECT hex(id) FROM accounts WHERE username = ?1",
            params![username],
            |r| r.get::<_, String>(0),
        )
        .unwrap_or_else(|e| panic!("ucet {username}: {e}"))
        .to_lowercase()
}

/// WS round-trip `asset_restore`: REST založí a vyhodí, **WS obnoví**.
/// Ak by WS dvere `asset_*` nepripúšťali, prišiel by `Reject` a test to
/// povie menom — nie je to predpoklad, je to meranie.
#[tokio::test]
async fn wi496_ws_round_trip_asset_restore_obnovi_a_razitkuje_do_logu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, channel, owner_hex, owner_seed, owner) = book_ws(&app, &shared, "wi496-ws").await;

    let id = create_asset(&app, &owner, &book_id, "Studna").await;
    trash_asset(&app, &owner, &book_id, &id, "2026-05-05").await;
    assert_eq!(
        text_col(&shared, "trashed_at", &book_id, &id).as_deref(),
        Some("2026-05-05"),
        "pred WS obnovou musí byť majetok v koši"
    );
    let pred = version(&shared, &book_id, &id);

    let addr = spawn(&shared).await;
    let mut ws = Ws::connect(addr).await;
    ws.hello().await;

    let op = op_value(
        "cccccccc-0000-4000-8000-000000000001",
        "asset_restore",
        &book_id,
        &owner_hex,
        json!({"asset_id": id}),
    );
    let ack = match ws.append(&owner_seed, channel, &op).await {
        Ok(a) => a,
        Err((code, reason)) => panic!(
            "WS submit `asset_restore` bol zamietnutý code={code} reason={reason} — \
             WS dvere túto operáciu nepripúšťajú: {op}"
        ),
    };

    // projekcia: kôš vymazaný, verzia posunutá
    assert_eq!(
        text_col(&shared, "trashed_at", &book_id, &id),
        None,
        "WS obnova musí vymazať `trashed_at`"
    );
    assert_eq!(
        version(&shared, &book_id, &id),
        pred + 1,
        "WS obnova posunie verziu o 1"
    );
    // log: záznam je v kanáli knihy (Ack nesie seq), nie len v projekcii
    assert!(ack.node_seq >= 1, "Ack musí nesť seq záznamu: {ack:?}");
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1 AND asset_id = ?2 \
             AND trashed_at IS NULL",
            &[&book_id, &id]
        ),
        1,
        "po WS obnove je majetok živý"
    );
}

/// Druhá polovica merania WS dverí: **brána platí aj cez WS** — rola bez práva
/// `asset_trash` dostane `Reject`, nie tiché preskočenie.
#[tokio::test]
async fn wi496_ws_brana_rola_bez_prava_je_reject_not_manager() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, channel, _owner_hex, _owner_seed, owner) =
        book_ws(&app, &shared, "wi496-ws-brana").await;
    let reader_hex = {
        add_member(&app, &shared, &owner, &book_id, "wi496-ws-cital", "reader").await;
        account_hex(&shared, "wi496-ws-cital")
    };
    let reader_seed = seed_for(&format!("member-{book_id}-wi496-ws-cital"));

    let id = create_asset(&app, &owner, &book_id, "Kotol").await;
    trash_asset(&app, &owner, &book_id, &id, "2026-06-06").await;

    let addr = spawn(&shared).await;
    let mut ws = Ws::connect(addr).await;
    ws.hello().await;

    let op = op_value(
        "cccccccc-0000-4000-8000-000000000002",
        "asset_restore",
        &book_id,
        &reader_hex,
        json!({"asset_id": id}),
    );
    match ws.append(&reader_seed, channel, &op).await {
        Ok(ack) => panic!(
            "reader obnovil majetok cez WS na seq {} — brána `asset_trash` neplatí",
            ack.node_seq
        ),
        Err((code, reason)) => {
            assert_eq!(code, REJECT_RECORD, "kód rejectu: {reason}");
            assert!(
                reason.contains("not_manager"),
                "dôvod rejectu neobsahuje „not_manager“: {reason}"
            );
        }
    }
    assert_eq!(
        text_col(&shared, "trashed_at", &book_id, &id).as_deref(),
        Some("2026-06-06"),
        "zamietnutá WS obnova nechá majetok v koši"
    );
}

// ===========================================================================
// 14) `expected_version` a strop `MAX_OP_BYTES` cez WS — merané
// ===========================================================================

/// `expected_version` je pole **operácie** (D-64) a WS ho **prenáša**:
/// `parse_op` beží v `ParseMode::Live` (`finance.rs:3509-3511`) a ten číta
/// `obj["expected_version"]` (`finance.rs:3595-3611); brána ho porovná
/// `ensure_version` (`accounts.rs:2380-2389`) a pri nezhode vráti
/// `expected_version: riadok je na verzii …, operacia cakala …`, čo WS
/// vráti ako `Reject` (`ws.rs:781-790`).
///
/// Druhá polovica je kontrola, nie dekorácia: tou istou cestou pošleme
/// operáciu so **správnou** verziou a tá musí prejsť — inak by test
/// dokazoval len to, že WS je pokazený.
#[tokio::test]
async fn wi496_ws_expected_version_nezhoda_je_reject_a_nic_nesmeni() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, channel, owner_hex, owner_seed, owner) =
        book_ws(&app, &shared, "wi496-ws-ev").await;
    let id = create_asset(&app, &owner, &book_id, "Garáž").await;
    trash_asset(&app, &owner, &book_id, &id, "2026-05-05").await;
    let stored = version(&shared, &book_id, &id);

    let addr = spawn(&shared).await;
    let mut ws = Ws::connect(addr).await;
    ws.hello().await;

    let mut spat = op_value(
        "dddddddd-0000-4000-8000-000000000001",
        "asset_restore",
        &book_id,
        &owner_hex,
        json!({"asset_id": id}),
    );
    spat["expected_version"] = json!(stored + 7);
    match ws.append(&owner_seed, channel, &spat).await {
        Ok(ack) => panic!(
            "WS prijala `asset_restore` so zámerne zlým `expected_version` na seq {}: {spat}",
            ack.node_seq
        ),
        Err((code, reason)) => {
            assert_eq!(code, REJECT_RECORD, "kód rejectu: {reason}");
            assert_eq!(
                reason,
                format!(
                    "expected_version: riadok je na verzii {stored}, operacia cakala {}",
                    stored + 7
                ),
                "celé znenie dôvodu rejectu (merané na WS odpovedi)"
            );
        }
    }
    assert_eq!(
        text_col(&shared, "trashed_at", &book_id, &id).as_deref(),
        Some("2026-05-05"),
        "zamietnutá operácia nechá majetok v koši"
    );
    assert_eq!(
        version(&shared, &book_id, &id),
        stored,
        "zamietnutá operácia nesmie zvýšiť verziu"
    );

    // kontrola: **správna** verzia tou istou WS cestou prejde
    let good = op_value_ev(
        "dddddddd-0000-4000-8000-000000000002",
        "asset_restore",
        &book_id,
        &owner_hex,
        json!({"asset_id": id}),
        stored,
    );
    match ws.append(&owner_seed, channel, &good).await {
        Ok(_) => {}
        Err((code, reason)) => panic!(
            "operácia so správnym `expected_version` bola zamietnutá code={code} reason={reason}: {good}"
        ),
    }
    assert_eq!(
        text_col(&shared, "trashed_at", &book_id, &id),
        None,
        "kontrola s platnou verziou musí majetok obnoviť"
    );
    assert_eq!(
        version(&shared, &book_id, &id),
        stored + 1,
        "obnova posunie verziu o 1"
    );
}

fn op_value_ev(
    op_id: &str,
    kind: &str,
    book_id: &str,
    by: &str,
    data: Value,
    expected_version: i64,
) -> Value {
    let mut op = op_value(op_id, kind, book_id, by, data);
    op["expected_version"] = json!(expected_version);
    op
}

/// Strop `MAX_OP_BYTES` (`finance.rs:608`) platí aj na WS ceste:
/// `validate_op` ho kontroluje pred `pre_append_check`
/// (`finance.rs:1115-1119`, volané z `ws.rs:759-764`) a dôvod rejectu je
/// presne táto veta. Merané v troch krokoch, aby test dokazoval veľkosť a
/// nie niečo iné:
/// (a) operácia **nad** 64 KiB → `Reject` s vietou o veľkosti (rozhoduje
///     veľkosť **skôr** ako tvar — v `data` je zámerne neznámy kľúč),
/// (b) tá istá operácia **pod** 64 KiB → `Reject` s `unknown_field`
///     teda (a) nespôsobil neznámy kľúč, ale veľkosť),
/// (c) korektná operácia pod stropom → **prejde** a obnoví (inak by (a)
///     dokazoval len pokazenú WS cestu).
#[tokio::test]
async fn wi496_ws_operacia_nad_max_op_bytes_je_reject_a_pod_stropom_prejde() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, channel, owner_hex, owner_seed, owner) =
        book_ws(&app, &shared, "wi496-ws-limit").await;
    let id = create_asset(&app, &owner, &book_id, "Podkrovie").await;
    trash_asset(&app, &owner, &book_id, &id, "2026-05-05").await;
    let stored = version(&shared, &book_id, &id);

    let addr = spawn(&shared).await;
    let mut ws = Ws::connect(addr).await;
    ws.hello().await;

    // (a) nad stropom
    let velka = op_value(
        "eeeeeeee-0000-4000-8000-000000000001",
        "asset_restore",
        &book_id,
        &owner_hex,
        json!({"asset_id": id, "vypln": "x".repeat(70 * 1024)}),
    );
    assert!(
        velka.to_string().len() > 64 * 1024,
        "operácia musí byť nad 64 KiB: {} B",
        velka.to_string().len()
    );
    match ws.append(&owner_seed, channel, &velka).await {
        Ok(ack) => panic!(
            "WS prijala operáciu {} B (strop je 65536 B) na seq {}",
            velka.to_string().len(),
            ack.node_seq
        ),
        Err((code, reason)) => {
            assert_eq!(code, REJECT_RECORD, "kód rejectu: {reason}");
            assert_eq!(
                reason, "fin.op: prevadzkuje 65536 bajtov",
                "celé znenie dôvodu rejectu (merané na WS odpovedi)"
            );
        }
    }
    assert_eq!(
        text_col(&shared, "trashed_at", &book_id, &id).as_deref(),
        Some("2026-05-05"),
        "operácia nad stropom nič nezmení"
    );
    assert_eq!(version(&shared, &book_id, &id), stored, "verzia ostáva");

    // (b) pod stropom, ten istý neznámy kľúč → padne na **tvar**
    let mala = op_value(
        "eeeeeeee-0000-4000-8000-000000000002",
        "asset_restore",
        &book_id,
        &owner_hex,
        json!({"asset_id": id, "vypln": "x".repeat(1024)}),
    );
    assert!(
        mala.to_string().len() < 64 * 1024,
        "kontrolná operácia musí byť pod 64 KiB: {} B",
        mala.to_string().len()
    );
    match ws.append(&owner_seed, channel, &mala).await {
        Ok(ack) => panic!(
            "operácia s neznámym kľúčom v `data` prešla na seq {} — tvarová brána neplatí",
            ack.node_seq
        ),
        Err((code, reason)) => {
            assert_eq!(code, REJECT_RECORD, "kód rejectu: {reason}");
            assert!(
                reason.contains("unknown_field"),
                "pod stropom musí rozhodnúť tvar, nie veľkosť: {reason}"
            );
        }
    }
    assert_eq!(
        text_col(&shared, "trashed_at", &book_id, &id).as_deref(),
        Some("2026-05-05"),
        "odmietnutá operácia pod stropom nič nezmení"
    );

    // (c) korektná operácia pod stropom prejde
    let korektna = op_value(
        "eeeeeeee-0000-4000-8000-000000000003",
        "asset_restore",
        &book_id,
        &owner_hex,
        json!({"asset_id": id}),
    );
    match ws.append(&owner_seed, channel, &korektna).await {
        Ok(_) => {}
        Err((code, reason)) => panic!(
            "korektná operácia pod stropom bola zamietnutá code={code} reason={reason}: {korektna}"
        ),
    }
    assert_eq!(
        text_col(&shared, "trashed_at", &book_id, &id),
        None,
        "korektná WS operácia majetok obnoví"
    );
    assert_eq!(version(&shared, &book_id, &id), stored + 1, "verzia +1");
}

// ===========================================================================
// 15) `?on=` query parameter na ceste `POST …/assets/{a}/restore` — merané
// ===========================================================================

/// Počet záznamov v logu kanála knihy.
fn log_len(shared: &SharedStore, channel: &ChannelId) -> usize {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.channel_log(channel).expect("log kanála").len()
}

/// `raw` záznamu na pozícii `index` (poradie podľa `node_epoch, node_seq`).
fn log_raw_at(shared: &SharedStore, channel: &ChannelId, index: usize) -> Vec<u8> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let log = s.channel_log(channel).expect("log kanála");
    assert!(
        index < log.len(),
        "log kanála má len {} záznamov, pýtam sa na index {}",
        log.len(),
        index
    );
    log[index].2.clone()
}

/// `trash_asset` berie `Query<AssetListQuery>` a `?on=` je **dátum koša**
/// (`rest_assets.rs:370`, pole `on` je `rest_assets.rs:79-81`). Handler
/// `restore_asset` **žiaden `Query` extraktor nemá** (`rest_assets.rs:419-424`)
/// a `asset_restore` nemá
/// v `data` žiadny dátumový kľúč (`assets.rs:339-347` — povolený je len
/// `asset_id`).
///
/// **Namerané správanie:** axum parameter **ticho prehltne** — 200, obnova
/// prebehne, a v zázname logu žiadne `on` nie je (ani v obálke, ani v `data`).
/// Test pinuje súčasný stav, **nič neopravuje**. Kontrolný krok bez `?on=`
/// dokazuje, že cesta nefunguje len pre parametre ignorované.
#[tokio::test]
async fn wi496_obnova_s_query_parametrom_on_prejde_a_parameter_sa_ignoruje() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, channel, _owner_hex, _owner_seed, owner) =
        book_ws(&app, &shared, "wi496-on").await;
    let id = create_asset(&app, &owner, &book_id, "Balón").await;
    trash_asset(&app, &owner, &book_id, &id, "2026-05-05").await;
    let pred = version(&shared, &book_id, &id);
    let log_pred = log_len(&shared, &channel);

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/assets/{id}/restore?on=2026-01-01"),
        Some(&owner),
        Some(json!({})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "?on= na ceste bez `Query` extraktora — namerané, nie predpoklad: {resp}"
    );
    assert_eq!(
        text_col(&shared, "trashed_at", &book_id, &id),
        None,
        "obnova s `?on=` prebehla a vymazala kôš"
    );
    assert_eq!(
        version(&shared, &book_id, &id),
        pred + 1,
        "obnova posunie verziu o 1"
    );

    // log: pribudol práve jeden záznam a je to `asset_restore` **bez dátumu**
    assert_eq!(
        log_len(&shared, &channel),
        log_pred + 1,
        "obnova appendne práve jeden záznam"
    );
    let env = Envelope::decode(&log_raw_at(&shared, &channel, log_pred)).expect("raw je obálka");
    assert_eq!(env.kind, RecordKind::FinOp, "druh záznamu");
    let op_text = match env.payload().expect("payload") {
        Payload::FinOp { op } => op,
        _ => panic!("čakal som FinOp, prišiel druh {:?}", env.kind),
    };
    let op: Value = serde_json::from_str(&op_text).expect("op je JSON");
    assert_eq!(op["type"].as_str(), Some("asset_restore"), "{op_text}");
    assert_eq!(
        op["data"]
            .as_object()
            .expect("data je objekt")
            .keys()
            .cloned()
            .collect::<Vec<String>>(),
        vec!["asset_id".to_string()],
        "`data` operácie nesmú niesť `on` ani dátum koša — {op_text}"
    );
    assert!(
        op.get("on").is_none(),
        "obálka operácie nesmie niesť kľúč `on`: {op_text}"
    );
    assert!(
        op["data"].get("on").is_none(),
        "`data` nesmú niesť kľúč `on`: {op_text}"
    );
    assert!(
        op["data"].get("trashed_at").is_none(),
        "`data` nesmú niesť `trashed_at` — to by bol iný prípad (dátum nesie \
         operácia, D-35): {op_text}"
    );

    // kontrola: korektná obnova **bez** `?on=` prejde rovnako
    let druhy = create_asset(&app, &owner, &book_id, "Lodnica").await;
    trash_asset(&app, &owner, &book_id, &druhy, "2026-05-06").await;
    let (status2, resp2) = restore_asset(&app, &owner, &book_id, &druhy, json!({})).await;
    assert_eq!(status2, StatusCode::OK, "obnova bez parametra: {resp2}");
    assert_eq!(
        text_col(&shared, "trashed_at", &book_id, &druhy),
        None,
        "obnova bez parametra tiež vymazala kôš"
    );
}

// ===========================================================================
// 16) dve obnovy za sebou (súbež na jednej karte) — merané
// ===========================================================================

/// Typy operácií v logu kanála knihy, v poradí `node_epoch, node_seq`.
fn op_types_in_log(shared: &SharedStore, channel: &ChannelId) -> Vec<String> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let log = s.channel_log(channel).expect("log kanála");
    log.iter()
        .map(|(_, _, raw)| {
            let env = Envelope::decode(raw).expect("obálka");
            match env.payload() {
                Ok(Payload::FinOp { op }) => {
                    let v: Value = serde_json::from_str(&op).expect("op je JSON");
                    v["type"].as_str().unwrap_or("?").to_string()
                }
                _ => format!("druh-{}", env.kind.code()),
            }
        })
        .collect()
}

/// Majetok v koši, obnova so správnou verziou, potom obnova s **tou istou**
/// (zastaranou) verziou, potom bez verzie, a nakoniec **znova v koši** obnova
/// so zastaranou verziou.
///
/// **Namerané:** prvá obnova 200; druhá **409 `asset_not_trashed`** — brána
/// koša rozhoduje **skôr** ako porovnanie verzií, takže `expected_version` sa
/// vtedy vôbec neporovnáva; tretia tiež `asset_not_trashed`; až obnova
/// **skutočne v koši** so zastaranou verziou je 409 `expected_version`.
/// Verzia vyrastie o dva inkrementy (obnova + druhý trash), žiadny navyše, a
/// v logu kanála je **práve jeden** `asset_restore` — zamietnuté obnovy do
/// logu nič nedajú.
#[tokio::test]
async fn wi496_dve_obnovy_s_tou_istou_verziou_rozhoduje_kos_a_log_ma_jeden_zaznam() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, channel, _owner_hex, _owner_seed, owner) =
        book_ws(&app, &shared, "wi496-dve-ev").await;
    let id = create_asset(&app, &owner, &book_id, "Výťah").await;
    trash_asset(&app, &owner, &book_id, &id, "2026-05-05").await;
    let stored = version(&shared, &book_id, &id);
    let restore_types_pred = op_types_in_log(&shared, &channel)
        .iter()
        .filter(|t| t.as_str() == "asset_restore")
        .count();

    // (1) prvá obnova so **správnou** verziou
    let (status, resp) = restore_asset(
        &app,
        &owner,
        &book_id,
        &id,
        json!({"expected_version": stored}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "prvá obnova: {resp}");
    assert_eq!(
        text_col(&shared, "trashed_at", &book_id, &id),
        None,
        "prvá obnova vymazala kôš"
    );
    assert_eq!(version(&shared, &book_id, &id), stored + 1, "verzia +1");

    // (2) druhá obnova s **tou istou** (už zastaranou) verziou — majetok je
    //     už živý. **Namerané: rozhoduje brána koša skôr ako verzia**, teda
    //    prichádza `asset_not_trashed` a `expected_version` sa vôbec
    //    neporovnáva (poradie v `gate`: existencia → kôš → verzia → meno).
    let (status, resp) = restore_asset(
        &app,
        &owner,
        &book_id,
        &id,
        json!({"expected_version": stored}),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "druhá obnova so zastaranou verziou: {resp}"
    );
    assert_eq!(
        resp["code"].as_str(),
        Some("asset_not_trashed"),
        "namerané poradie brán: kôš pred verziou — {resp}"
    );

    // (3) tretia obnova **bez** `expected_version` — tiež živý majetok
    let (status, resp) = restore_asset(&app, &owner, &book_id, &id, json!({})).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "tretia obnova živého majetku: {resp}"
    );
    assert_eq!(resp["code"].as_str(), Some("asset_not_trashed"), "{resp}");

    // (4) aby test nemeral len kôš: majetok **znova do koša** a obnova so
    //     **zámerne zastaranou** verziou — teraz brána verzie dosiahne slovo
    trash_asset(&app, &owner, &book_id, &id, "2026-06-06").await;
    let v_po_druhom_kosi = version(&shared, &book_id, &id);
    assert_eq!(v_po_druhom_kosi, stored + 2, "trash je ďalšia operácia");
    let (status, resp) = restore_asset(
        &app,
        &owner,
        &book_id,
        &id,
        json!({"expected_version": stored}),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "obnova v koši so zastaranou verziou: {resp}"
    );
    assert_eq!(resp["code"].as_str(), Some("expected_version"), "{resp}");

    // stav po celej trilógii: **dva** inkrementy (obnova + druhý trash),
    // žiadny inkrement navyše; majetok je v koši s novým dátumom
    assert_eq!(
        text_col(&shared, "trashed_at", &book_id, &id).as_deref(),
        Some("2026-06-06"),
        "zamietnuté obnovy nesmú majetok vrátiť z koša"
    );
    assert_eq!(
        version(&shared, &book_id, &id),
        stored + 2,
        "zamietnuté obnovy nesmú pridať ďalší inkrement"
    );
    let restore_types_po = op_types_in_log(&shared, &channel)
        .iter()
        .filter(|t| t.as_str() == "asset_restore")
        .count();
    assert_eq!(
        restore_types_po - restore_types_pred,
        1,
        "log kanála musí niesť práve jeden `asset_restore` — {restore_types_po} vs {restore_types_pred}"
    );
}

// ===========================================================================
// 17) obnova voči `COUNT_SQL` a exportu knihy — merané
// ===========================================================================

/// GET vráti surové bajty (export nie je JSON).
async fn get_raw(app: &axum::Router, path: &str, token: &str) -> (StatusCode, Vec<u8>) {
    let req = Request::builder()
        .method(Method::GET)
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    (
        status,
        axum::body::to_bytes(resp.into_body(), 1 << 22)
            .await
            .unwrap()
            .to_vec(),
    )
}

fn module_count(shared: &SharedStore) -> i64 {
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    node::modules::module_count(&mut s, finance::COUNT_SQL).expect("COUNT_SQL")
}

/// `COUNT_SQL` počíta riadky `fin_asset` **bez ohľadu na kôš**
/// (`finance.rs:1254` — `SELECT COUNT(*) FROM fin_asset` bez `WHERE`), a
/// export knihy (`GET …/export?format=…`) majetok **vôbec neexportuje**
/// (`finance_book_export.rs:1337`, `assets: Vec::new()`). Oboje je **merané**
/// a test pinuje súčasný stav, nič neopravuje.
#[tokio::test]
async fn wi496_pocet_vidia_aj_vyhodeny_majetok_a_export_majetok_neobsahuje() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = book(&app, &shared, "wi496-count").await;

    // `asset_id` generuje uzol — telom ho posielať nemožno (narazí na
    // `unknown_field`, merané na prvom behu tohto testu).
    let pred = module_count(&shared);
    let z = create_asset(&app, &owner, &book_id, "Kotol").await;
    let po_create = module_count(&shared);
    // Presné prírastky, nie len „väčšie“: create pridá riadok `fin_asset` **a**
    // marker `fin_applied_op` (rovnaké počítanie ako `wi349_purge_a_count_sql_
    // vidia_fin_asset`), ďalšia operácia pridáva už len marker.
    assert_eq!(
        po_create - pred,
        2,
        "živý majetok je v `COUNT_SQL`: riadok + marker — {pred} → {po_create}"
    );

    // kôš: riadok `fin_asset` **nemizne**, preto count prirastie len o marker
    // (keby kôš z COUNT_SQL vypadol, prírastok by bol 0)
    trash_asset(&app, &owner, &book_id, &z, "2026-05-05").await;
    let po_trash = module_count(&shared);
    assert_eq!(
        po_trash - po_create,
        1,
        "vyhodený majetok je v `COUNT_SQL` stále — {po_create} → {po_trash}"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1 AND trashed_at IS NOT NULL",
            &[&book_id]
        ),
        1,
        "riadok v tabuli je pri koši stále — práve preto ho `COUNT_SQL` počíta"
    );

    // obnova: **ten istý riadok**, nie nový
    let (status, resp) = restore_asset(&app, &owner, &book_id, &z, json!({})).await;
    assert_eq!(status, StatusCode::OK, "obnova: {resp}");
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1 AND asset_id = ?2",
            &[&book_id, &z]
        ),
        1,
        "obnova nevytvára nový riadok — mení `trashed_at`"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1",
            &[&book_id]
        ),
        1,
        "v tabuli je stále práve jeden majetok"
    );
    assert_eq!(
        module_count(&shared) - po_trash,
        1,
        "obnova nepridá riadok — len marker operácie"
    );
    assert_eq!(
        text_col(&shared, "trashed_at", &book_id, &z),
        None,
        "po obnove je riadok živý"
    );

    // export: žiadny z troch formátov majetok neobsahuje (merané na tele)
    for format in ["csv", "xml", "qif"] {
        let (status, bytes) = get_raw(
            &app,
            &format!("/m/finance/books/{book_id}/export?format={format}"),
            &owner,
        )
        .await;
        let text = String::from_utf8_lossy(&bytes).to_string();
        assert_eq!(status, StatusCode::OK, "export {format}: {text}");
        assert!(
            !text.contains("Kotol"),
            "export `{format}` neobsahuje majetok (súčasný stav, \
             `finance_book_export.rs:1337`): {text}"
        );
    }
}

// ===========================================================================
// 18) round-trip koš → obnova → koš — merané
// ===========================================================================

#[tokio::test]
async fn wi496_kos_obnova_kos_rastie_verziu_a_druhy_kos_ma_vlastny_datum() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = book(&app, &shared, "wi496-roundtrip").await;
    let id = create_asset(&app, &owner, &book_id, "Kôlňa").await;
    let v0 = version(&shared, &book_id, &id);

    trash_asset(&app, &owner, &book_id, &id, "2026-05-05").await;
    let v1 = version(&shared, &book_id, &id);
    assert_eq!(v1, v0 + 1, "trash je ďalšia operácia");
    assert_eq!(
        text_col(&shared, "trashed_at", &book_id, &id).as_deref(),
        Some("2026-05-05"),
        "prvý kôš"
    );

    let (status, resp) = restore_asset(&app, &owner, &book_id, &id, json!({})).await;
    assert_eq!(status, StatusCode::OK, "obnova: {resp}");
    let v2 = version(&shared, &book_id, &id);
    assert_eq!(v2, v1 + 1, "obnova je ďalšia operácia");
    assert_eq!(
        text_col(&shared, "trashed_at", &book_id, &id),
        None,
        "po obnove nie je majetok v koši"
    );

    trash_asset(&app, &owner, &book_id, &id, "2026-06-06").await;
    let v3 = version(&shared, &book_id, &id);
    assert_eq!(v3, v2 + 1, "druhý trash je ďalšia operácia");
    assert_eq!(
        text_col(&shared, "trashed_at", &book_id, &id).as_deref(),
        Some("2026-06-06"),
        "druhý kôš nesie **nový** dátum, nie ten pôvodný"
    );
    assert_eq!(
        names(&list(&app, &owner, &book_id, "").await),
        Vec::<String>::new(),
        "majetok je opäť mimo živého zoznamu"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1 AND asset_id = ?2",
            &[&book_id, &id]
        ),
        1,
        "celý sled mení ten istý riadok"
    );
}
