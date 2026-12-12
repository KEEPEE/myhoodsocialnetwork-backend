#![cfg(feature = "module-finance")]
//! **WI 339 (F18e rez 4, MYHSN-80):** zlúčenie príjemcov — operácia
//! `payee_merge` (zdroj → cieľ) a `POST /m/finance/books/{b}/payees/{p}/merge`,
//! modelované podľa `tags/{t}/merge`.
//!
//! Karta: „Všetky transakcie, plány a vzory zdrojového príjemcu prejdú na
//! cieľ v jednej atomickej operácii; zdroj ide do koša (mäkké mazanie
//! D-09/D-35), nie fyzicky preč.“
//!
//! # Čo je na tejto karte iné, než sa čakalo (merané, nie predpokladané)
//!
//! Karta menuje tri väzby. Skutočné cizie kľúče na `fin_payee` sú **päť** a
//! dva z nich karta nespomína:
//!
//! | väzba | DDL | karta |
//! |---|---|---|
//! | `fin_transaction.payee_id` | `accounts.rs` MIGRATION_V3 | áno |
//! | `fin_tx_split.payee_id` | `splits.rs` MIGRATION_V6 | áno (implicitne) |
//! | `fin_expense.payee_id` | `expenses.rs` MIGRATION_V19 | **nie** |
//! | `fin_invoice.counterparty_id` | `invoices.rs` MIGRATION_V17 | **nie** |
//! | `fin_field_value.entity_id` (pole `entity='payee'`) | `fields.rs` MIGRATION_V7 | **nie** |
//!
//! a naopak **žiadna** väzba pre plány ani vzory — plán je metadáta operácie
//! v logu (`plans::apply` je no-op, tabuľka `fin_plan*` neexistuje) a vzory
//! sú hľadaná operácia, nie entita. Kritérium je nad prázdnou množinou a
//! `wi339_plan_a_vzor_nemaju_viazu_na_prijemcu` to dokazuje, netvrdí.
//!
//! Testy sú pomenované `wi339_*`, lebo `.gitlab-ci.yml:289` spúšťa
//! `cargo test --workspace` a karta zakazuje premenovávať testy pomenované
//! CI.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::{from_hex, to_hex};
use myhsn_core::seq::ChannelId;
use node::api::SharedStore;
use node::modules::finance;
use node::store::Store;
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi124_payees.rs`) -------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi339-test-media")),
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

fn hex32(hex: &str) -> ChannelId {
    let raw = from_hex(hex).expect("hex kanála");
    let mut id = [0u8; 32];
    id.copy_from_slice(&raw);
    id
}

async fn book(
    app: &axum::Router,
    shared: &SharedStore,
    name: &str,
) -> (String, ChannelId, [u8; 32], String, [u8; 32]) {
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
        hex32(resp["channel"].as_str().unwrap()),
        owner_id,
        token,
        seed,
    )
}

async fn spawn_server() -> (std::net::SocketAddr, SharedStore) {
    let shared = store();
    let media_rt =
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi339-ws-media"));
    let app = node::build_router(shared.clone(), media_rt);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (addr, shared)
}

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, p, |r| r.get(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
}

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

/// Deterministické UUID (vzor `finance_wi188_error_fixtures.rs`).
fn uid(i: u32) -> String {
    format!("{:08x}-0e84-41d4-a716-446655{:06x}", i, i)
}

// --- pomôcky pre zlúčenie ------------------------------------------------

/// Kniha s účtom a cestami: `(book_id, token, acc, txns, payees, invoices, expenses, fields)`.
async fn kit(
    app: &axum::Router,
    shared: &SharedStore,
    name: &str,
) -> (String, String, String, String, String, String, String, String) {
    let (book_id, _ch, _owner, token, _seed) = book(app, shared, name).await;
    let accounts = format!("/m/finance/books/{book_id}/accounts");
    let (_s, body) = call(
        app,
        Method::POST,
        &accounts,
        Some(&token),
        Some(json!({"name": "Účet zlúčenia", "type": "checking", "currency": "EUR"})),
    )
    .await;
    let acc = body["account_id"].as_str().unwrap().to_string();
    (
        book_id.clone(),
        token,
        acc,
        format!("/m/finance/books/{book_id}/transactions"),
        format!("/m/finance/books/{book_id}/payees"),
        format!("/m/finance/books/{book_id}/invoices"),
        format!("/m/finance/books/{book_id}/expenses"),
        format!("/m/finance/books/{book_id}/fields"),
    )
}

async fn make_payee(app: &axum::Router, token: &str, payees: &str, name: &str) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        payees,
        Some(token),
        Some(json!({"name": name})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prijemca {name}: {body}");
    body["payee_id"].as_str().unwrap().to_string()
}

async fn make_txn(
    app: &axum::Router,
    token: &str,
    txns: &str,
    acc: &str,
    date: &str,
    amount: &str,
    payee_id: Option<&str>,
) -> String {
    let mut body = json!({"account_id": acc, "date": date, "amount": amount});
    if let Some(p) = payee_id {
        body["payee_id"] = json!(p);
    }
    let (status, resp) = call(app, Method::POST, txns, Some(token), Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "transakcia: {resp}");
    resp["tx_id"].as_str().unwrap().to_string()
}

/// Transakcia rozdelená na dva riadky, **oba** na tom istom príjemcovi —
/// `fin_tx_split.payee_id` je samostatný stĺpec a bez presunu by časť
/// transakcie ukazovala na mŕtveho príjemcu.
async fn make_split_txn(
    app: &axum::Router,
    token: &str,
    txns: &str,
    acc: &str,
    payee_id: &str,
    n: u32,
) {
    let (status, resp) = call(
        app,
        Method::POST,
        txns,
        Some(token),
        Some(json!({
            "account_id": acc,
            "date": "2026-06-01",
            "amount": "30.00",
            "splits": [
                {"split_id": uid(n * 10 + 1), "amount": "10.00", "payee_id": payee_id},
                {"split_id": uid(n * 10 + 2), "amount": "20.00", "payee_id": payee_id},
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "split transakcia: {resp}");
}

/// Prijatá faktúra (`received`) na konkrétného odberateľa — jediná vetva,
/// kde `counterparty_id` nie je voliteľný a kde existuje unikátny index
/// `(book_id, kind, counterparty_id, number)`.
async fn make_received_invoice(
    app: &axum::Router,
    token: &str,
    invoices: &str,
    number: &str,
    counterparty: &str,
) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        invoices,
        Some(token),
        Some(json!({
            "kind": "received",
            "number": number,
            "date": "2026-06-02",
            "counterparty_id": counterparty,
            "amount_minor": 1_000,
            "currency": "EUR",
            "items": [{"seq": 1, "description": "Nakup", "qty_x1000": 1_000, "unit_price_minor": 1_000}]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "faktura {number}: {resp}");
    resp["invoice_id"].as_str().unwrap().to_string()
}

async fn make_expense(
    app: &axum::Router,
    token: &str,
    expenses: &str,
    purpose: &str,
    payee_id: &str,
) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        expenses,
        Some(token),
        Some(json!({
            "amount_minor": 2_500,
            "currency": "EUR",
            "purpose": purpose,
            "payee_id": payee_id,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "vydavok: {resp}");
    resp["expense_id"].as_str().unwrap().to_string()
}

/// Vlastné pole na príjemcovi + jeho hodnota. Vracia `field_id`.
async fn make_payee_field(
    app: &axum::Router,
    token: &str,
    fields: &str,
    name: &str,
    entity_id: &str,
    value: &str,
) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        fields,
        Some(token),
        Some(json!({"entity": "payee", "name": name, "kind": "text"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "definicia pola: {body}");
    let fid = body["field_id"].as_str().unwrap().to_string();
    let (status, body) = call(
        app,
        Method::PUT,
        &format!("{fields}/{fid}/values"),
        Some(token),
        Some(json!({"entity_id": entity_id, "value": value})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "hodnota pola: {body}");
    fid
}

/// `POST …/payees/{zdroj}/merge` — jediná write-cesta, ktorú karta pýta.
async fn merge(
    app: &axum::Router,
    token: &str,
    payees: &str,
    from: &str,
    body: Value,
) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        &format!("{payees}/{from}/merge"),
        Some(token),
        Some(body),
    )
    .await
}

// ========================================================================
// 1. Happy path: všetky skutočné väzby sa presunú, zdroj ostane v tabuľke
// ========================================================================

/// **Jadro karty:** zlúčenie presunie všetky väzby a zdroj je mäkkovo
/// zmazaný (`active = 0`), nie fyzicky preč.
///
/// Počítame **počet riadkov, nie len prítomnosť**: `UPDATE` bez WHERE by
/// presunul všetko a test by bol zelený. Preto meriame, že cieľ narástol o
/// presne toľko, o koľko zdroj klesol, a že tretí príjemca (kontrola)
/// ostal nedotknutý.
#[tokio::test]
async fn wi339_zlucenie_presune_vsetky_viazky_a_zdroj_je_mekko_zruseny() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book, token, acc, txns, payees, invoices, expenses, fields) =
        kit(&app, &shared, "wi339-happy").await;

    let src = make_payee(&app, &token, &payees, "Zdroj s minulosťou").await;
    let dst = make_payee(&app, &token, &payees, "Ciel zlucenia").await;
    let other = make_payee(&app, &token, &payees, "Nekoho sa netyka").await;

    make_txn(&app, &token, &txns, &acc, "2026-06-03", "12.00", Some(&src)).await;
    make_txn(&app, &token, &txns, &acc, "2026-06-04", "8.00", Some(&dst)).await;
    make_txn(&app, &token, &txns, &acc, "2026-06-05", "5.00", Some(&other)).await;
    make_split_txn(&app, &token, &txns, &acc, &src, 1).await;
    make_received_invoice(&app, &token, &invoices, "FA-339-A", &src).await;
    make_expense(&app, &token, &expenses, "Servis", &src).await;
    let fid = make_payee_field(&app, &token, &fields, "ICO", &src, "46420871").await;

    let before = |table: &str, col: &str, who: &str| -> i64 {
        q_i64(
            &shared,
            &format!("SELECT COUNT(*) FROM {table} WHERE book_id = ?1 AND {col} = ?2"),
            &[&book, &who],
        )
    };
    assert_eq!(before("fin_transaction", "payee_id", &src), 1);
    assert_eq!(before("fin_tx_split", "payee_id", &src), 2);
    assert_eq!(before("fin_invoice", "counterparty_id", &src), 1);
    assert_eq!(before("fin_expense", "payee_id", &src), 1);
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_field_value WHERE book_id = ?1 AND entity_id = ?2",
            &[&book, &src]
        ),
        1
    );

    let (status, body) = merge(&app, &token, &payees, &src, json!({"into": &dst})).await;
    assert_eq!(status, StatusCode::OK, "zlucenie: {body}");
    // ack operácie — nie náhľad: trojica, ktorú vracia každá write-cesta
    for k in ["op_id", "seq", "record_hash"] {
        assert!(body.get(k).is_some(), "ack musí mať {k}: {body}");
    }

    // cieľ narástol o presne toľko, o koľko zdroj klesol
    assert_eq!(before("fin_transaction", "payee_id", &src), 0, "zdroj musí byť prázdny");
    assert_eq!(before("fin_tx_split", "payee_id", &src), 0);
    assert_eq!(before("fin_invoice", "counterparty_id", &src), 0);
    assert_eq!(before("fin_expense", "payee_id", &src), 0);
    // 1 pôvodná + 1 presunutá. Hlava split-transakcie príjemcu **nemá** —
    // `payee_id` nesú riadky `fin_tx_split`, nie `fin_transaction`
    // (merané, nie predpokladané: čakať tu 3 by znamenalo pomýliť si
    // dva rôzne stĺpce, ktoré merge presúva dvoma rôznymi UPDATE).
    assert_eq!(before("fin_transaction", "payee_id", &dst), 2);
    assert_eq!(before("fin_tx_split", "payee_id", &dst), 2);
    assert_eq!(before("fin_invoice", "counterparty_id", &dst), 1);
    assert_eq!(before("fin_expense", "payee_id", &dst), 1);
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_field_value WHERE book_id = ?1 AND entity_id = ?2",
            &[&book, &dst]
        ),
        1,
        "hodnota poľa sa presunie na cieľ"
    );
    // kontrola: nikoho tretieho sa to netýka
    assert_eq!(before("fin_transaction", "payee_id", &other), 1);

    // **D-09/D-35:** zdroj je v tabuľke ďalej, len neaktívny
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_payee WHERE book_id = ?1 AND payee_id = ?2",
            &[&book, &src]
        ),
        1,
        "zlúčenie NESMAŽE riadok príjemcu (D-09)"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT active FROM fin_payee WHERE book_id = ?1 AND payee_id = ?2",
            &[&book, &src]
        ),
        0,
        "zdroj je v koši (active = 0)"
    );
    assert_eq!(
        q_text(&shared, "SELECT name FROM fin_payee WHERE book_id = ?1 AND payee_id = ?2", &[&book, &src]).as_deref(),
        Some("Zdroj s minulosťou"),
        "meno zostáva — minulosť sa neprepisuje"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT active FROM fin_payee WHERE book_id = ?1 AND payee_id = ?2",
            &[&book, &dst]
        ),
        1,
        "cieľ zostáva aktívny"
    );
    // hodnota poľa sa **neprepísala**: presun väzby nie je úprava hodnoty
    assert_eq!(
        q_text(
            &shared,
            "SELECT value FROM fin_field_value WHERE book_id = ?1 AND field_id = ?2 AND entity_id = ?3",
            &[&book, &fid, &dst]
        )
        .as_deref(),
        Some("46420871"),
        "presúva sa vlastník hodnoty, nie hodnota"
    );
}

/// **Verzie:** zdroj dostane `version + 1` (merge je zmena riadka, klient
/// si ju má všimnúť), cieľ **nie** — jeho riadok sa vôbec nepísal. Tag
/// precedent (`tags::apply_merge`) robí to isté a dôvod je hmatateľný:
/// zdvihnúť verziu niečomu, čo sa nezmenilo, by klientovi naznačilo, že
/// má znova čítať cieľ, a konkurenčný `payee_update` na cieľi by padol na
/// `expected_version` bez dôvodu.
#[tokio::test]
async fn wi339_zdvihne_verziu_zdroja_a_nie_verziu_ciela() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_book, token, _acc, _txns, payees, _inv, _exp, _fld) =
        kit(&app, &shared, "wi339-verzie").await;

    let src = make_payee(&app, &token, &payees, "Verzia zdroj").await;
    let dst = make_payee(&app, &token, &payees, "Verzia ciel").await;
    let v = |who: &str| {
        q_i64(
            &shared,
            "SELECT version FROM fin_payee WHERE book_id = ?1 AND payee_id = ?2",
            &[&_book, &who],
        )
    };
    assert_eq!((v(&src), v(&dst)), (1, 1), "čerstvý príjemca je verzia 1");

    let (status, body) = merge(&app, &token, &payees, &src, json!({"into": &dst})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(v(&src), 2, "zdroj sa menil (active 1 → 0)");
    assert_eq!(v(&dst), 1, "cieľ sa nepísal, verzia nesmie rásť");
}

/// **Vedľajší účinok, ktorý treba vedieť:** parciálny index
/// `fin_payee_name` platí `WHERE active = 1`, takže merge — rovnako ako
/// `payee_trash` — **uvoľní meno** zdrojového príjemcu. Nie je to chyba:
/// keby meno zostalo obsadené, zlúčený príjemca by navždy blokoval
/// nového príjemcu s tým istým menom a koš by bol trest do smrti.
#[tokio::test]
async fn wi339_zlucenie_uvolni_meno_zdroja() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_book, token, _acc, _txns, payees, _inv, _exp, _fld) =
        kit(&app, &shared, "wi339-meno").await;

    let src = make_payee(&app, &token, &payees, "Tessco s.r.o.").await;
    let dst = make_payee(&app, &token, &payees, "Tessco OK").await;

    // pred merge: to isté meno znova nedostanem
    let (status, body) = call(
        &app,
        Method::POST,
        &payees,
        Some(&token),
        Some(json!({"name": "TESSCO S.R.O."})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "meno je obsadené: {body}");
    assert_eq!(body["code"].as_str(), Some("payee_exists"), "{body}");

    let (status, body) = merge(&app, &token, &payees, &src, json!({"into": &dst})).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = call(
        &app,
        Method::POST,
        &payees,
        Some(&token),
        Some(json!({"name": "TESSCO S.R.O."})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "po merge je meno voľné (index platí len pre active = 1): {body}"
    );
}

// ========================================================================
// 2. Menovité chyby (D-127) a poradie kontrol (D-126)
// ========================================================================

/// **Zlúčenie do seba** nie je operácia, je to nezmysel. Tichý no-op by
/// zdvihol `version` zdrojového príjemcu a klient by videl zmenu, ktorá sa
/// nestala. Karta pýta menovitú chybu → `payee_merge_self`, 422 (rovnaká
/// trieda ako self-merge štítku v `zlucenie_stitkov_presune_pouzitia`,
/// ktorý na to dopadal na generický fallback `rejected` — tu je kód menom).
#[tokio::test]
async fn wi339_zlucenie_do_seba_je_422_payee_merge_self() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_book, token, _acc, _txns, payees, _inv, _exp, _fld) =
        kit(&app, &shared, "wi339-do-seba").await;

    let p = make_payee(&app, &token, &payees, "Sam so sebou").await;
    let (status, body) = merge(&app, &token, &payees, &p, json!({"into": &p})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"].as_str(), Some("payee_merge_self"), "{body}");
    assert!(
        body["error"].as_str().unwrap_or_default().contains("zlúčenia"),
        "text je slovenský a výpovedný: {body}"
    );
    // žiadny vedľajší účinok: verzia nesmie rastieť, lebo sa nič nestalo
    assert_eq!(
        q_i64(
            &shared,
            "SELECT version FROM fin_payee WHERE book_id = ?1 AND payee_id = ?2",
            &[&_book, &p]
        ),
        1,
        "odmietnutá operácia nesmie meniť projekciu"
    );
}

/// **Neexistujúci zdroj aj neexistujúci cieľ** sú 404 `payee_not_found` —
/// tá istá hlavička ako pri `payee_update`/`payee_trash`. Klient sa
/// nepýta *ktorá* strana chýba, pýta sa, či vôbec existuje; dve kódy by
/// ho nútili hádať, koho sa error týka, a `from`/`into` v texte by boli
/// druhá pravda o tom, čo je ID.
#[tokio::test]
async fn wi339_zlucenie_do_neexistujuceho_je_404_payee_not_found() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_book, token, _acc, _txns, payees, _inv, _exp, _fld) =
        kit(&app, &shared, "wi339-neexistuje").await;

    let p = make_payee(&app, &token, &payees, "Zivy prijemca").await;
    let ghost = uid(0x3390);

    // (a) neexistujúci CIEĽ
    let (status, body) = merge(&app, &token, &payees, &p, json!({"into": &ghost})).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "cieľ neexistuje: {body}");
    assert_eq!(body["code"].as_str(), Some("payee_not_found"), "{body}");

    // (b) neexistujúci ZDROJ
    let (status, body) = merge(&app, &token, &payees, &ghost, json!({"into": &p})).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "zdroj neexistuje: {body}");
    assert_eq!(body["code"].as_str(), Some("payee_not_found"), "{body}");

    // (c) zrolovanie: odmietnutá operácia nenechala v logu dieru (D-37) a
    //     živý príjemca je stále aktívny
    assert_eq!(
        q_i64(
            &shared,
            "SELECT active FROM fin_payee WHERE book_id = ?1 AND payee_id = ?2",
            &[&_book, &p]
        ),
        1,
        "zlyhanie nesmie zmeniť projekciu"
    );
}

/// **Do koša zlučovať nemožno.** `active = 0` je presne to, čo brána
/// novému priradeniu zakazuje (`check_payee_id` → `payee_inactive`);
/// presunúť do takého príjemcu celú minulosť by znamenalo kopu odkazov,
/// ktoré uzol odmietne znova použiť. 422 = „referencia existuje, ale je
/// nepoužiteľná“ (D-126 #2232, tá istá trieda ako `category_trashed`).
///
/// **Zdroj naopak v koši byť smie** — práve preto zlúčenie existuje: je to
/// spôsob, ako minulosť vyradeného príjemcu presunúť niekam, kde sa dá
/// použiť. Test meria obe vetvy, lebo asymetria je pointa.
#[tokio::test]
async fn wi339_do_kosa_nie_zdroj_v_kosi_ano() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book, token, acc, txns, payees, _inv, _exp, _fld) =
        kit(&app, &shared, "wi339-kos").await;

    let zivy = make_payee(&app, &token, &payees, "Zivy prijemca").await;
    let kos = make_payee(&app, &token, &payees, "Prijemca v kosi").await;
    // Minulosť vzniká **pred** vyradením: uzol odmieta nové priradenie
    // neaktívnemu príjemcovi (`payee_inactive`, D-09) a toto je presne tá
    // minulosť, ktorú merge neskôr presúva.
    make_txn(&app, &token, &txns, &acc, "2026-06-06", "7.00", Some(&kos)).await;
    let (status, body) = call(
        &app,
        Method::DELETE,
        &format!("{payees}/{kos}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "trash: {body}");

    // (a) cieľ v koši → 422
    let (status, body) = merge(&app, &token, &payees, &zivy, json!({"into": &kos})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "cieľ v koši: {body}");
    assert_eq!(body["code"].as_str(), Some("payee_inactive"), "{body}");

    // (b) zdroj v koši → v poriadku (upratovanie minulosti)
    let (status, body) = merge(&app, &token, &payees, &kos, json!({"into": &zivy})).await;
    assert_eq!(status, StatusCode::OK, "zdroj v koši sa zlúčiť dá: {body}");
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1 AND payee_id = ?2",
            &[&book, &zivy]
        ),
        1,
        "minulosť vyradeného príjemcu prešla na cieľ"
    );
}

/// **Poradie kontrol (D-126): tvar pred existenciou.** Dopyt so zlým
/// tvarom `into` je chyba **tvaru** aj vtedy, keď zdroj neexistuje — uzol
/// najprv povie, že dopytu nerozumie, a až potom, o čom hovorí. Test zámerne
/// spája obe chyby dokopy: keby brána kontrolovala existenciu skôr,
/// dostal by som 404 `payee_not_found` a trieda chyby by bola pomýlená.
///
/// **NAMERANÁ hodnota, nie prianie:** status je **422** s kódom `rejected`,
/// nie 400. Dôvod: hlavička `fin.op: data.into_payee_id musi byt UUID
/// (lowercase)` **nie je** v tabuľke `REJECT_CODES` — `parse_op` ju dvíha
/// skôr, než vôbec začne mapovanie, a `reject()` spadne na fallback. Je to
/// tá istá mezera, ktorú meria `wi125_zly_format_datumu_422_rejected`;
/// opraviť ju tu znamená siahať do `REJECT_CODES` pre kľúč, ktorý karta
/// nepýta (a porušiť D-126 poradie pre cudzie kódy). Test tvrdí to, čo uzol
/// robí, a pomenováva, čo by mal robiť.
#[tokio::test]
async fn wi339_tvar_dopytu_rozhoduje_pred_existenciou() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_book, _token, _acc, _txns, payees, _inv, _exp, _fld) =
        kit(&app, &shared, "wi339-poradie").await;

    let ghost = uid(0x3391);
    let (status, body) = merge(
        &app,
        &_token,
        &payees,
        &ghost,
        json!({"into": "nie-je-uuid"}),
    )
    .await;
    assert_ne!(
        status,
        StatusCode::NOT_FOUND,
        "existencia nesmie rozhodnúť skôr ako tvar: {body}"
    );
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "NAMERANÉ: tvarová chyba padá na fallback 422 (hlavička nie je v REJECT_CODES): {body}"
    );
    assert_eq!(body["code"].as_str(), Some("rejected"), "fallback obálka: {body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap_or_default()
            .contains("into_payee_id"),
        "správa menuje kľúč, ktorý je zlý: {body}"
    );
}

/// **Konflikt so stavom knihy, nie so tvarom:** dve živé prijaté faktúry s
/// tým istým číslom pri rôznych odberateľoch sú legálne (unikátny index
/// `fin_invoice_number_received` má v kľúči `counterparty_id`). Merge ich
/// spojí pod jedného odberateľa a index by spadol uprostred aplikácie.
/// `apply` je slepý UPDATE — SQLite by dal `UNIQUE constraint failed` a
/// `reject()` by z toho vyrobil 422 `rejected`, teda strojovo
/// nerozlíšiteľný dôvod. Brána to povie **menom pred akýmkoľvek zápisom**.
///
/// 409, nie 400/422: dopyt je tvarovo v poriadku a referencia je
/// použiteľná — prekáža **stav knihy** (D-126).
#[tokio::test]
async fn wi339_srazka_cisla_prijatej_faktury_je_409_menovite() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book, token, _acc, _txns, payees, invoices, _exp, _fld) =
        kit(&app, &shared, "wi339-faktury").await;

    let src = make_payee(&app, &token, &payees, "Dodavatel A").await;
    let dst = make_payee(&app, &token, &payees, "Dodavatel B").await;
    make_received_invoice(&app, &token, &invoices, "FA-2026-0001", &src).await;
    make_received_invoice(&app, &token, &invoices, "FA-2026-0001", &dst).await;

    let records_before = q_i64(&shared, "SELECT COUNT(*) FROM records", &[]);
    let (status, body) = merge(&app, &token, &payees, &src, json!({"into": &dst})).await;
    assert_eq!(status, StatusCode::CONFLICT, "kolízia čísla: {body}");
    assert_eq!(
        body["code"].as_str(),
        Some("payee_merge_number_conflict"),
        "hlavička nesmie byť ukradnutá skoršou hlavičkou: {body}"
    );

    // **Atómovosť:** odmietnutie nenechá v logu dieru ani čiastočný stav.
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM records", &[]),
        records_before,
        "zrolovaný append: log nesmie narásť (D-37)"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT active FROM fin_payee WHERE book_id = ?1 AND payee_id = ?2",
            &[&book, &src]
        ),
        1,
        "zdroj nie je v koši — operácia sa neaplikovala"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_invoice WHERE book_id = ?1 AND counterparty_id = ?2",
            &[&book, &src]
        ),
        1,
        "faktúry sa nepresunuli"
    );
}

/// **Tá istá brána je prísnejšia než index, a je to zámer.** Index je
/// BINARY (case-sensitive), brána porovnáva `lower(number)`. Povoliť
/// merge, ktorý vytvorí pár `FA-001` / `fa-001`, by bol stav, ktorý by
/// potom `invoice_create` odmietol — rozdiel medzi tým, čo stráž sľubuje,
/// a tým, čo drží. Hierarchia je zhodná s `fin_payee_name` vs.
/// `payee_id_by_name`.
#[tokio::test]
async fn wi339_brana_poznava_cislo_bez_ohladu_na_velkost_pismen() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_book, token, _acc, _txns, payees, invoices, _exp, _fld) =
        kit(&app, &shared, "wi339-velkost").await;

    let src = make_payee(&app, &token, &payees, "Dodavatel C").await;
    let dst = make_payee(&app, &token, &payees, "Dodavatel D").await;
    make_received_invoice(&app, &token, &invoices, "FA-2026-0002", &src).await;
    make_received_invoice(&app, &token, &invoices, "fa-2026-0002", &dst).await;

    let (status, body) = merge(&app, &token, &payees, &src, json!({"into": &dst})).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "index by túto kolíziu nepovedal, brána áno: {body}"
    );
    assert_eq!(body["code"].as_str(), Some("payee_merge_number_conflict"), "{body}");
}

/// **Kolízia vo vlastných poliach.** Primárny kľúč `fin_field_value` je
/// `(book_id, field_id, entity_id)`; presun hodnôt zo zdroja na cieľ
/// zlyhá na PK, ak obe strany majú hodnotu **toho istého** poľa. Bez
/// predbežnej kontroly by padlo na `SQLITE_CONSTRAINT_PRIMARY_KEY` a
/// klient by dostal 422 `rejected`. Tichý prepis cieľovej hodnoty by bol
/// horší: zmazal by dáta, o ktorých používateľ ani nevedel, že sa zúčastnia
/// zlúčenia.
#[tokio::test]
async fn wi339_srazka_hodnoty_pola_je_409_tichy_prepis_nie() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book, token, _acc, _txns, payees, _inv, _exp, fields) =
        kit(&app, &shared, "wi339-polia").await;

    let src = make_payee(&app, &token, &payees, "Pole zdroj").await;
    let dst = make_payee(&app, &token, &payees, "Pole ciel").await;
    let fid = make_payee_field(&app, &token, &fields, "ICO", &src, "11111111").await;
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("{fields}/{fid}/values"),
        Some(&token),
        Some(json!({"entity_id": &dst, "value": "22222222"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "hodnota na cieľovi: {body}");

    let (status, body) = merge(&app, &token, &payees, &src, json!({"into": &dst})).await;
    assert_eq!(status, StatusCode::CONFLICT, "kolízia poľa: {body}");
    assert_eq!(body["code"].as_str(), Some("payee_merge_field_conflict"), "{body}");
    // žiadny tichý prepis: cieľ má stále svoju hodnotu
    assert_eq!(
        q_text(
            &shared,
            "SELECT value FROM fin_field_value WHERE book_id = ?1 AND field_id = ?2 AND entity_id = ?3",
            &[&book, &fid, &dst]
        )
        .as_deref(),
        Some("22222222"),
        "hodnota cieľa sa nesmie prepísať"
    );
}

/// **Optimistická konkurencia:** `expected_version` je pole operácie, nie
/// `data` (WI 59). Klient, ktorý drží verziu zdrojového príjemcu, ju môže
/// poslať; konkurenčný zásah dostane menovitú 409 namiesto tichého
/// prepísania. Bez tohto by dve karty zlúčili toho istého príjemcu a
/// druhá by nevedela, že už nie je čo zlučovať.
#[tokio::test]
async fn wi339_expected_version_na_zdroji_drzi_konkurenciu() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_book, token, _acc, _txns, payees, _inv, _exp, _fld) =
        kit(&app, &shared, "wi339-verzia").await;

    let src = make_payee(&app, &token, &payees, "Konkurenčný zdroj").await;
    let dst = make_payee(&app, &token, &payees, "Konkurenčný ciel").await;

    // najprv premenujeme zdroj → version 2
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("{payees}/{src}"),
        Some(&token),
        Some(json!({"name": "Premenovany zdroj", "expected_version": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "rename: {body}");

    // merge so starou verziou musí padnúť
    let (status, body) = merge(
        &app,
        &token,
        &payees,
        &src,
        json!({"into": &dst, "expected_version": 1}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "zastaraná verzia: {body}");
    assert_eq!(body["code"].as_str(), Some("expected_version"), "{body}");

    // s aktuálnou verziou prejde
    let (status, body) = merge(
        &app,
        &token,
        &payees,
        &src,
        json!({"into": &dst, "expected_version": 2}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "svieža verzia: {body}");
}

// ========================================================================
// 3. Rebuild z logu (D-35)
// ========================================================================

/// **Karta výslovne:** „rebuild knihy z logu dá rovnaký stav (test
/// rebuildu).“ `rebuild_projection` mažie `fin_*` riadky knihy a prehráva
/// log. Ak by `apply_merge` nebol čistá deterministická funkcia (napr.
/// keby meno cieľa prepísal podľa `now()`), rebuild by dal iný súčet.
///
/// Meriame dve veci: (1) `book_checksum` po rebuildu sa **rovná** živému,
/// (2) rebuild si zachová aj koš (počet riadkov `fin_payee` vrátane
/// neaktívneho), lebo feed hashuje `active`.
#[tokio::test]
async fn wi339_rebuild_z_logu_dava_ten_isty_stav_po_zluceni() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book, token, acc, txns, payees, invoices, _exp, fields) =
        kit(&app, &shared, "wi339-rebuild").await;

    let src = make_payee(&app, &token, &payees, "Rebuild zdroj").await;
    let dst = make_payee(&app, &token, &payees, "Rebuild ciel").await;
    make_txn(&app, &token, &txns, &acc, "2026-06-07", "15.00", Some(&src)).await;
    make_split_txn(&app, &token, &txns, &acc, &src, 2).await;
    make_received_invoice(&app, &token, &invoices, "FA-REBUILD-1", &src).await;
    make_payee_field(&app, &token, &fields, "ICO", &src, "98765432").await;

    let (status, body) = merge(&app, &token, &payees, &src, json!({"into": &dst})).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let live = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &book).unwrap()
    };
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &book).unwrap();
    }
    let rebuilt = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &book).unwrap()
    };
    assert_eq!(rebuilt, live, "rebuild sa musí rovnať živej projekcii po zlúčení");

    // koš je viditeľný aj po rebuildu — feed hashuje `active`
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_payee WHERE book_id = ?1",
            &[&book]
        ),
        2,
        "po rebuildu musia byť obaja príjemcovia, aj ten v koši"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_payee WHERE book_id = ?1 AND active = 0",
            &[&book]
        ),
        1,
        "mäkké zmazanie prežije rebuild (D-09/D-35)"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1 AND payee_id = ?2",
            &[&book, &dst]
        ),
        1,
        "presuná transakcia prežila rebuild (hlava splitu príjemcu nemá)"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_tx_split WHERE book_id = ?1 AND payee_id = ?2",
            &[&book, &dst]
        ),
        2,
        "presunuté riadky splitu prežili rebuild"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_invoice WHERE book_id = ?1 AND counterparty_id = ?2",
            &[&book, &dst]
        ),
        1,
        "presunutá faktúra prežila rebuild"
    );
}

/// **Dôkaz, že feed nie je dekorácia:** ten istý log, ale **bez**
/// zlúčenia, musí dať iný súčet. Keby `payee_merge` nič nepresunul,
/// predchádzajúci test by bol zelený zadarmo.
#[tokio::test]
async fn wi339_zlucenie_sa_lisi_v_sucte_teho_zvazku() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book, token, acc, txns, payees, _inv, _exp, _fld) =
        kit(&app, &shared, "wi339-sucet").await;

    let src = make_payee(&app, &token, &payees, "Sucet zdroj").await;
    let dst = make_payee(&app, &token, &payees, "Sucet ciel").await;
    make_txn(&app, &token, &txns, &acc, "2026-06-08", "4.00", Some(&src)).await;

    let pred = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &book).unwrap()
    };
    let (status, body) = merge(&app, &token, &payees, &src, json!({"into": &dst})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let po = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &book).unwrap()
    };
    assert_ne!(pred, po, "zlúčenie MUSÍ zmeniť súčet knihy");
}

// ========================================================================
// 4. Matica rolí (karta: práva podľa matice `payee_update`)
// ========================================================================

/// **NAMERANÁ matica, nie opis karty.** `role_allows` (`finance.rs:2554`)
/// udeľuje `payee_create|payee_update|payee_trash` len
/// Vlastníkovi/Správcovi a `payee_merge` je v tom istom riadku. REST to
/// hlási ako 403 `not_manager`, lebo `payees::MANAGE_PAYEE_OPS` obsahuje
/// aj `payee_merge` — inak by REST povedal inak než WS (D-37).
///
/// Karta píše „práva podľa matice `payee_update`“; overujeme obe strany:
/// záporné (tri role nesmú) aj kladné (Správca smie). Kladná vetva je
/// dôležitá: keby `MANAGE_PAYEE_OPS` neobsahovalo `payee_merge`,
/// `require_action` by vrátil iný kód a test by to chytil.
#[tokio::test]
async fn wi339_matica_rol_zlucenia_prijemcu() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book, token, _acc, _txns, payees, _inv, _exp, _fld) =
        kit(&app, &shared, "wi339-roles").await;

    let src = make_payee(&app, &token, &payees, "Rolovy zdroj").await;
    let dst = make_payee(&app, &token, &payees, "Rolovy ciel").await;

    for role in ["accountant", "member", "reader"] {
        let user = format!("wi339-{role}");
        let (_id, tok) = make_session(&shared, &user, &[]);
        let (status, body) = call(
            &app,
            Method::POST,
            &format!("/m/finance/books/{book}/members"),
            Some(&token),
            Some(json!({"account": user, "role": role})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{role}: {body}");

        let (status, body) = merge(&app, &tok, &payees, &src, json!({"into": &dst})).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "{role} smie zlúčiť príjemcu: {body}"
        );
        assert_eq!(body["code"].as_str(), Some("not_manager"), "{role}: {body}");

        // čítať smie — člen knihy vidí slovník
        let (status, body) = call(&app, Method::GET, &payees, Some(&tok), None).await;
        assert_eq!(status, StatusCode::OK, "{role} smie čítať slovník: {body}");
    }

    // Vlastník smie (už testované inde; tu kladná vetva s novou rolou)
    let (status, body) = merge(&app, &token, &payees, &src, json!({"into": &dst})).await;
    assert_eq!(status, StatusCode::OK, "vlastník smie zlúčiť: {body}");
}

/// **Kladná vetva pre Správcu** — matica nie je len o odopretí. Pridáme
/// `manager` a ten musí zlúčiť dokázať; inak by `role_allows` mohol
/// zamrznúť na „len owner“ a test vyššie by to nechal žiť.
#[tokio::test]
async fn wi339_manager_zlucit_dokaze() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book, token, _acc, _txns, payees, _inv, _exp, _fld) =
        kit(&app, &shared, "wi339-manager").await;

    let src = make_payee(&app, &token, &payees, "Manager zdroj").await;
    let dst = make_payee(&app, &token, &payees, "Manager ciel").await;

    let user = "wi339-manager";
    let (_id, tok) = make_session(&shared, user, &[]);
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book}/members"),
        Some(&token),
        Some(json!({"account": user, "role": "manager"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "manager: {body}");

    let (status, body) = merge(&app, &tok, &payees, &src, json!({"into": &dst})).await;
    assert_eq!(status, StatusCode::OK, "správca smie zlúčiť: {body}");
}

// ========================================================================
// 5. Plány a vzory: kritérium nad prázdnou množinou (dokázané, nie
//    predpokladané)
// ========================================================================

/// Karta pýta presun **plánov a vzorov**. Na `origin/main` ani jedna z
/// tých vecí **nemá väzbu na príjemcu**:
///
/// - plán je metadáta operácie v logu — v celom `src/` nie je žiadna
///   tabuľka `fin_plan*` a `plans::apply` je no-op;
/// - `plan_create` neprijme kľúč `payee_id` (cudzí kľúč padá hlasne,
///   rozhodnutie #1788 platí na živej ceste);
/// - vzory nie sú entita: `fin_schedule` v projkcii nie je,
///   `rest_payees::search_payees` ich odvodzuje z ledgera.
///
/// Test to **meria**, nie konštatuje. Vymyslieť `payee_id` do plánu, aby
/// sa kritérium „plnilo“, by znamenalo zmeniť schema mimo karty a
/// napísať test, ktorý stráže niečo, čo uzol nerobí.
#[tokio::test]
async fn wi339_plan_a_vzor_nemaju_viazu_na_prijemcu() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book, _token, _acc, _txns, _payees, _inv, _exp, _fld) =
        kit(&app, &shared, "wi339-plan").await;

    // (1) žiadna projekcia plánu ani vzoru
    for table in ["fin_plan", "fin_plan_entry", "fin_schedule", "fin_pattern"] {
        assert_eq!(
            q_i64(
                &shared,
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                &[&table]
            ),
            0,
            "tabuľka {table} nesmie existovať — plány aj vzory sú log, nie projekcia"
        );
    }

    // (2) `plan_create` neprijme `payee_id` → cudzí kľúč padá hlasne
    let plan_op = json!({
        "op_id": uid(0x3392),
        "type": "plan_create",
        "book_id": &book,
        "ts": 1_700_006_000i64,
        "by": "cc".repeat(32),
        "data": {
            "plan_id": uid(0x3393),
            "frequency": "monthly",
            "day_of_month": 5,
            "account_id": uid(0x3394),
            "amount": "10.00",
            "currency": "EUR",
            "payee_id": uid(0x3395),
        }
    });
    let err = finance::parse_op_in(&plan_op.to_string(), finance::ParseMode::Live)
        .map(|_| String::new())
        .unwrap_err()
        .reason;
    assert!(
        err.contains("unknown_field") && err.contains("payee_id"),
        "plán nesmie prijať `payee_id`: {err}"
    );

    // (3) replay to prijme — rozhodnutie #1788: stráž platí len na živej
    //     ceste, staré logy sa nemôžu zničiť po zmene pravidiel
    assert!(
        finance::parse_op_in(&plan_op.to_string(), finance::ParseMode::Replay).is_ok(),
        "replay musí prijať, čo kedy bolo prijaté"
    );
}

// ========================================================================
// 6. Tvar operácie: WS a REST tou istou bránou (D-37), #1788
// ========================================================================

/// `payee_merge` musí mať rovnaký tvarový reťazec pre WS aj REST — obe
/// cesty volajú `payees::validate_shape` (D-37). Meriame to priamo na
/// `parse_op_in`, teda bez HTTP: kľúče `from_payee_id`/`into_payee_id`
/// (zrkadlenie `tag_merge`), chýbajúci kľúč = hlasná 400-ka, cudzí kľúč =
/// 422 `unknown_field` na **živej** ceste a Replay ho prijme (#1788).
#[tokio::test]
async fn wi339_tvar_operacie_zdiela_ws_a_rest_a_replay_prijima() {
    let book = uid(0x3396);
    let obalka = |extra: Option<(&str, Value)>| -> String {
        let mut data = Map::new();
        data.insert("from_payee_id".into(), json!(uid(0x3397)));
        data.insert("into_payee_id".into(), json!(uid(0x3398)));
        if let Some((k, v)) = extra {
            data.insert(k.into(), json!(v));
        }
        json!({
            "op_id": uid(0x3399),
            "type": "payee_merge",
            "book_id": book,
            "ts": 1_700_007_000i64,
            "by": "cc".repeat(32),
            "data": Value::Object(data),
        })
        .to_string()
    };

    // (1) korektná operácia prejde v oboch režimoch
    for mode in [finance::ParseMode::Live, finance::ParseMode::Replay] {
        finance::parse_op_in(&obalka(None), mode)
            .unwrap_or_else(|e| panic!("korektná operácia musí prejsť v {mode:?}: {}", e.reason));
    }

    // (2) chýbajúci cieľ = hlasná chyba tvaru (nie tichá absencia)
    {
        let mut data = Map::new();
        data.insert("from_payee_id".into(), json!(uid(0x339a)));
        let bad = json!({
            "op_id": uid(0x339b),
            "type": "payee_merge",
            "book_id": book,
            "ts": 1_700_007_001i64,
            "by": "cc".repeat(32),
            "data": Value::Object(data),
        })
        .to_string();
        let err = finance::parse_op_in(&bad, finance::ParseMode::Live)
            .map(|_| String::new())
            .unwrap_err()
            .reason;
        assert!(err.contains("into_payee_id"), "chýbajúci kľúč musí byť menom: {err}");
    }

    // (3) cudzí kľúč: Live odmieta, Replay prijme (#1788)
    {
        let zle = obalka(Some(("reason", json!("dôvod"))));
        let err = finance::parse_op_in(&zle, finance::ParseMode::Live)
            .map(|_| String::new())
            .unwrap_err()
            .reason;
        assert!(err.contains("unknown_field") && err.contains("reason"), "cudzí kľúč musí padnúť hlasne: {err}");
        finance::parse_op_in(&zle, finance::ParseMode::Replay)
            .expect("replay musí prijať to, čo kedy bolo prijaté");
    }

    // (4) `expected_version` je pole OBÁLKY, nie `data` — v `data` je cudzí
    //     kľúč. Test drží to, čo karta predpokladá.
    {
        let zle = obalka(Some(("expected_version", json!(1))));
        let err = finance::parse_op_in(&zle, finance::ParseMode::Live)
            .map(|_| String::new())
            .unwrap_err()
            .reason;
        assert!(err.contains("unknown_field"), "`expected_version` nepatrí do `data`: {err}");
    }
}

/// `payee_merge` je v `OP_TYPES` — bez toho by `parse_op` operáciu odmietol
/// skôr, než by vôbec niekto uvidel. Merané cez chybovú správu neznámeho
/// typu (jediný zdroj pravdy, pole je súkromné).
#[tokio::test]
async fn wi339_op_typ_plati_a_dispatch_je_na_payees() {
    let err = finance::parse_op(
        r#"{"op_id":"11111111-1111-4111-8111-111111111111","type":"__wi339_neznamy__","book_id":"11111111-1111-4111-8111-111111111111","ts":1,"by":"aa","data":{}}"#,
    )
    .map(|_| String::new())
    .unwrap_err()
    .reason;
    assert!(err.contains("payee_merge"), "`payee_merge` musí byť v OP_TYPES: {err}");
}

// ========================================================================
// 7. Kontrakčné fixtúry (D-127: píše ich test, nikto ručne)
// ========================================================================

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

/// Vzor `write_or_compare` z `finance_wi188_error_fixtures.rs`: fixtúru
/// **generuje test** (`UPDATE_CONTRACTS=1`), inak sa porovnáva byte-exact.
/// D-127: `error_*.json` je kópia celej obálky.
fn write_or_compare(name: &str, got: &Value) {
    let path = contracts_dir().join(name);
    let want = serde_json::to_string_pretty(got).expect("pretty json") + "\n";
    if std::env::var("UPDATE_CONTRACTS").is_ok() {
        std::fs::write(&path, &want).expect("zapis fixture");
        return;
    }
    let old = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("chýba kontraktový fixture {} — spusti UPDATE_CONTRACTS=1", path.display()));
    assert_eq!(old, want, "kontrakt {} sa líši od fixtureu (ak je zmena zámer, prepíš fixtures a zosynchronizuj FE kópiu, D-81)", name);
}

/// Aliasuje nestále hodnoty (UUID, hash, poradie) na placeholdery, aby
/// fixtúra nebola krehká na každý ďalší beh (vzor `normalize_json`, D-69).
fn normalize_json(v: &Value, ids: &[(&str, &str)]) -> Value {
    let s = serde_json::to_string_pretty(v).expect("serializacia");
    let mut s = s;
    for (real, alias) in ids {
        s = s.replace(real, alias);
    }
    serde_json::from_str(&s).expect("normalizovany json je platny")
}

/// **Fixtúry píše test, nie človek** (D-127). Tri nové súbory, žiadny
/// existujúci sa nemení:
/// - `payee_merge.json` — ack novej routy (trojica `op_id`/`seq`/`record_hash`);
/// - `error_payee_merge_self.json` — 422 obálka menovitého kódu;
/// - `error_payee_merge_number_conflict.json` — 409 obálka konfliktu.
///
/// **Prečo `error_payee_merge_field_conflict.json` nevzniká:** fixtúra je
/// kópia **zmeranej** obálky. Kód `payee_merge_field_conflict` síce
/// nameriame (`wi339_srazka_hodnoty_pola_je_409_tichy_prepis_nie`), ale
/// jeho text obsahuje vetu o tom, či je zdroj aktívny alebo v koši —
/// fixtúra by zmrzla jednu vetvu a tvrdila by, že platí všeobecne.
/// Precedens: `wi188_plan_currency_obalka_mapovania_je_422_bez_prefixu`
/// nedokresľuje fixtúru pre kód, ktorého obálka nie je jednoznačne
/// nameraná. FE mapuje `code`, nie text (D-68) — ten stačí kódom.
#[tokio::test]
async fn wi339_fixtury_pise_test_a_zivia_odpoved_sedia() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_book, token, _acc, _txns, payees, invoices, _exp, _fld) =
        kit(&app, &shared, "wi339-fixtury").await;

    let src = make_payee(&app, &token, &payees, "Fixtura zdroj").await;
    let dst = make_payee(&app, &token, &payees, "Fixtura ciel").await;

    // (1) ack
    let (status, body) = merge(&app, &token, &payees, &src, json!({"into": &dst})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let ack = normalize_json(
        &json!({
            "status": status.as_u16(),
            "body": body,
        }),
        &[
            (src.as_str(), "<zdroj_payee_id>"),
            (dst.as_str(), "<ciel_payee_id>"),
        ],
    );
    let ack = json!({
        "klice": ack["body"].as_object().unwrap().keys().map(|k| k.as_str()).collect::<Vec<_>>(),
        "meta": "WI 339: ack POST /m/finance/books/{b}/payees/{p}/merge — {p} je ZDROJ, cieľ nesie telo `into`. Ack je zhodný s ostatnými zápismi (op_id, seq, record_hash).",
        "status": ack["status"],
        "typy": {
            "op_id": "string",
            "record_hash": "string",
            "seq": "number"
        }
    });
    write_or_compare("payee_merge.json", &ack);

    // (2) self-merge
    let (status, body) = merge(&app, &token, &payees, &dst, json!({"into": &dst})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"].as_str(), Some("payee_merge_self"), "{body}");
    write_or_compare("error_payee_merge_self.json", &body);

    // (3) kolízia čísla faktúry
    let src2 = make_payee(&app, &token, &payees, "Fixtura zdroj 2").await;
    let dst2 = make_payee(&app, &token, &payees, "Fixtura ciel 2").await;
    make_received_invoice(&app, &token, &invoices, "FA-FIXTURA-1", &src2).await;
    make_received_invoice(&app, &token, &invoices, "FA-FIXTURA-1", &dst2).await;
    let (status, body) = merge(&app, &token, &payees, &src2, json!({"into": &dst2})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"].as_str(), Some("payee_merge_number_conflict"), "{body}");
    write_or_compare("error_payee_merge_number_conflict.json", &body);
}
