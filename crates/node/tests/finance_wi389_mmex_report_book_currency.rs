#![cfg(feature = "module-finance")]
//! **WI 389 MR2 — súčet reportu v base mene knihy (aditívny opt-in).**
//!
//! Testy držia aditívny sľub MR2 a pevné body director-a #6783, ktoré sa
//! na report vzťahujú:
//!
//! | test | tvrdenie |
//! |------|----------|
//! | T1 | opt-in VYPNUTÝ (chýba / `0` / `false`) → odpoveď **bajt od bajtu** identická a bez kľúča `book_currency` |
//! | T2 | opt-in ZAPNUTÝ → **pridá** sekciu `book_currency` so správnym prevodom; per-mena `groups` ostávajú |
//! | T3 | chýbajúci kurz → **explicitné označenie** v `excluded` (kód `book_rate_missing`), nikdy tichá 1.0 (#6783 bod 4) |
//! | T4 | zaokrúhlenie **raz na finálnom súčte**, nie po transakciách (navigatorová doktrína; #6783 bod 5) |
//! | T5 | per-mena skupiny (`groups`, `count`, `limit`, `truncated`) sú OFF == ON **bajt od bajtu** |
//! | T6 | dôkaz na `full_v19.mmb`: import → report opt-in ON → súčet v base mene = ručnespočítaná očakávaná hodnota (USD/CZK/BTC) |
//!
//! # Prečo pri T2–T4 kurzy vkladamo priamo do tabuľky
//! T2–T4 testujú **čítaciu/prepočítaciu** stranu reportu (konverzia,
//! zaokrúhlenie, označenie chýbajúceho kurzu), nie write-cestu kurzov.
//! Jediná produkčná write-cesta do `fin_book_rate_history` je operácia
//! `book_rate_upsert` z MMEX importu (MR1) — tú strážia testy MR1
//! (`finance_wi389_mmex_book_rates.rs`) a brána, nie čítacia strana reportu.
//! Pre presnú kontrolu (špecifické kurzy ako `0.333333`) scaffolding
//! vkladá riadky priamo; checksum/rebuild sa pri reportu nepočíta, teda
//! to na odpovedi nic nemení. T6 (dôkaz) používa **skutočnú** import cestu.
//!
//! Neočakávaná zhoda = test padá; žiadne „pravdepodobne".

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use node::api::SharedStore;
use node::store::Store;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- lešenie (vzor `finance_wi389_mmex_book_rates.rs` / `finance_wi65_report.rs`) ---

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi389-mr2-media")),
        node::calls::CallsState::off(shared.clone()),
        &node::cors::HttpConfig::default(),
        std::sync::Arc::new(node::roles::AuthConfig::default()),
        node::modules::ModulesConfig::default(),
        std::sync::Arc::new(node::caps::CreateGate::new(node::caps::ChannelsConfig::default())),
    )
}

const DUMMY_PHC: &str = "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHRzYWx0c2ExMg$c2lnbmlnLXNpZ25pZ2wtc2lnbmlnbC1zaWduaWdsLXNpZ25pZ2w";

fn now() -> u64 {
    std::time::UNIX_EPOCH.elapsed().unwrap().as_secs()
}

fn to_hex_local(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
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
    (acc.id, to_hex_local(&token))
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
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|e| panic!("nie JSON pre {method} {path}: {e}"))
    };
    (status, json)
}

async fn call_raw(
    app: &axum::Router,
    path: &str,
    token: &str,
    body: Vec<u8>,
) -> (StatusCode, Value) {
    let builder = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header("content-type", "application/octet-stream")
        .header("authorization", format!("Bearer {token}"));
    let req = builder.body(Body::from(body)).unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 26).await.unwrap();
    let json = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|e| panic!("nie JSON pre POST {path}: {e}"))
    };
    (status, json)
}

/// Kniha base EUR (`template: empty` bez `settings` dáva EUR).
async fn create_book_as(app: &axum::Router, shared: &SharedStore, username: &str) -> (String, String) {
    let (_acc, token) = make_session(shared, username, &[&seed_for(username)]);
    let (status, resp) = call(
        app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        Some(json!({"name": format!("Kniha {username}"), "template": "empty"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha: {resp}");
    (
        resp["book"]["book_id"].as_str().unwrap().to_string(),
        token,
    )
}

async fn account(
    app: &axum::Router,
    book_id: &str,
    token: &str,
    name: &str,
    currency: &str,
) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(token),
        Some(json!({"name": name, "type": "checking", "currency": currency})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "účet: {resp}");
    resp["account_id"].as_str().unwrap().to_string()
}

async fn txn(
    app: &axum::Router,
    book_id: &str,
    token: &str,
    account_id: &str,
    date: &str,
    amount: &str,
    note: &str,
) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(token),
        Some(json!({"account_id": account_id, "date": date, "amount": amount, "note": note})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "txn {date} {amount}: {resp}");
    resp["tx_id"].as_str().unwrap().to_string()
}

async fn report(app: &axum::Router, book_id: &str, token: &str, query: &str) -> (StatusCode, Value) {
    call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions/report{query}"),
        Some(token),
        None,
    )
    .await
}

async fn report_ok(app: &axum::Router, book_id: &str, token: &str, query: &str) -> Value {
    let (status, resp) = report(app, book_id, token, query).await;
    assert_eq!(status, StatusCode::OK, "report `{query}`: {resp}");
    resp
}

/// Scaffolding kurzov: priamy zápis riadku do `fin_book_rate_history`
/// (vid hore — T2–T4 testujú čítaciu stranu, nie write-cestu kurzov).
fn insert_rate(shared: &SharedStore, book_id: &str, pair: &str, date: &str, rate: &str) {
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.module_conn()
        .execute(
            "INSERT INTO fin_book_rate_history (book_id, pair, date, rate, source, fetched_at) \
             VALUES (?1, ?2, ?3, ?4, 'mmex', ?5)",
            params![book_id, pair, date, rate, now() as i64],
        )
        .expect("scaffolding: vloženie kurzu");
}

fn tmp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("myhsn-wi389-mr2-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dočasný adresár");
    dir
}

fn fixture_bytes(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/mmex")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("fixtúra {path:?}: {e}"))
}

/// `full_v19.mmb` bez účtu `Shares` (write-cesta typ `Shares` odmieta — WI 247);
/// identické s MR1 `finance_wi389_mmex_book_rates.rs`.
fn full_v19_no_shares_bytes(dir: &Path) -> Vec<u8> {
    let path = dir.join("full_v19-no-shares.mmb");
    std::fs::write(&path, fixture_bytes("full_v19.mmb")).expect("kópia fixtúry");
    {
        let conn = Connection::open(&path).expect("kópia full_v19");
        let n = conn
            .execute("DELETE FROM ACCOUNTLIST_V1 WHERE ACCOUNTTYPE = 'Shares'", [])
            .expect("vyňatie Shares účtu");
        assert_eq!(n, 1, "vo fixtúre je práve jeden účet typu 'Shares'");
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").ok();
    }
    std::fs::read(&path).expect("bajty kópie")
}

async fn import_commit_raw(app: &axum::Router, book_id: &str, token: &str, bytes: Vec<u8>) -> (StatusCode, Value) {
    call_raw(
        app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        token,
        bytes,
    )
    .await
}

// ---------------------------------------------------------------------------
// T1 — opt-in VYPNUTÝ: bajt od bajtu identická odpoveď, bez `book_currency`
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi389_mr2_t1_off_default_byte_identical() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi389-mr2-t1").await;
    let eur = account(&app, &book_id, &token, "EUR účet", "EUR").await;
    let usd = account(&app, &book_id, &token, "USD účet", "USD").await;
    txn(&app, &book_id, &token, &eur, "2025-01-05", "100.00", "príjem").await;
    txn(&app, &book_id, &token, &usd, "2025-01-06", "50.00", "USD").await;
    // kurz existuje, ale opt-in je dole — odpoveď sa nesmie zmeniť
    insert_rate(&shared, &book_id, "USD/EUR", "2025-01-01", "0.85");

    let base = "?group_by=month";
    let (_, default) = report(&app, &book_id, &token, base).await;
    let (_, zero) = report(&app, &book_id, &token, &format!("{base}&include_book_currency=0")).await;
    let (_, false_) = report(&app, &book_id, &token, &format!("{base}&include_book_currency=false")).await;

    // bajt od bajtu identické (serIALIZovaný JSON)
    let sd = serde_json::to_string(&default).unwrap();
    assert_eq!(sd, serde_json::to_string(&zero).unwrap(), "0 sa rovná chýbajúci parametru");
    assert_eq!(sd, serde_json::to_string(&false_).unwrap(), "false sa rovná chýbajúci parametru");
    // a žiadny z nich nemá sekciu book_currency
    assert!(default.get("book_currency").is_none(), "OFF nesmie prideť book_currency: {default}");
    assert!(zero.get("book_currency").is_none());
    assert!(false_.get("book_currency").is_none());
}

// ---------------------------------------------------------------------------
// T2 — opt-in ZAPNUTÝ: pridá sekciu `book_currency` so správnym prevodom
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi389_mr2_t2_on_adds_book_group() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi389-mr2-t2").await;
    let eur = account(&app, &book_id, &token, "EUR účet", "EUR").await;
    let usd = account(&app, &book_id, &token, "USD účet", "USD").await;
    // 2025-01: EUR +100.00, USD +50.00
    txn(&app, &book_id, &token, &eur, "2025-01-05", "100.00", "príjem").await;
    txn(&app, &book_id, &token, &usd, "2025-01-06", "50.00", "USD").await;
    insert_rate(&shared, &book_id, "USD/EUR", "2025-01-01", "0.85");

    let rep = report_ok(&app, &book_id, &token, "?group_by=month&include_book_currency=1").await;
    let bc = rep.get("book_currency").expect("opt-in ON musí pridať book_currency");

    // base mena knihy = EUR
    assert_eq!(bc["currency"], json!("EUR"), "base mena knihy: {bc}");
    assert_eq!(bc["currency_scale"], json!(2), "EUR škála 2: {bc}");
    assert_eq!(bc["rate_source"], json!("fin_book_rate_history"), "{bc}");

    // Ručný výpočet (as_of=None → najnovší kurz; USD/EUR = 0.85):
    //   EUR skupina: 100.00 EUR  → 100.00 (identita, rate 1)
    //   USD skupina: 50.00 USD × 0.85 = 42.50 EUR
    //   presný súčet = 142.50 EUR → raz zaokrúhliť na 2 miesta = 142.50
    //   = 14250 minor units
    assert_eq!(bc["total_minor"], json!("14250"), "100.00 + 50.00×0.85 = 142.50 EUR: {bc}");

    // converted: EUR (rate 1) + USD (rate 0.85)
    let conv = bc["converted"].as_array().expect("converted pole");
    assert_eq!(conv.len(), 2, "dve prevoditeľné skupiny: {bc}");
    let eur_c = conv.iter().find(|c| c["currency"] == json!("EUR")).expect("EUR converted");
    assert_eq!(eur_c["rate"], json!("1"), "base mena identita rate 1: {eur_c}");
    assert_eq!(eur_c["amount_minor"], json!("10000"), "{eur_c}");
    let usd_c = conv.iter().find(|c| c["currency"] == json!("USD")).expect("USD converted");
    assert_eq!(usd_c["rate"], json!("0.85"), "{usd_c}");
    assert_eq!(usd_c["amount_minor"], json!("5000"), "{usd_c}");
    assert!(bc["excluded"].as_array().unwrap().is_empty(), "žiadny vylúčený: {bc}");
}

// ---------------------------------------------------------------------------
// T3 — chýbajúci kurz: explicitné označenie, nikdy tichá 1.0 (#6783 bod 4)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi389_mr2_t3_missing_rate_explicit_marking() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi389-mr2-t3").await;
    let eur = account(&app, &book_id, &token, "EUR účet", "EUR").await;
    let usd = account(&app, &book_id, &token, "USD účet", "USD").await;
    txn(&app, &book_id, &token, &eur, "2025-01-05", "100.00", "príjem").await;
    txn(&app, &book_id, &token, &usd, "2025-01-06", "50.00", "USD").await;
    // ZÁMERNE žiadny USD/EUR kurz (len CZK/EUR, ktorý sa tu nepoužije)
    insert_rate(&shared, &book_id, "CZK/EUR", "2025-01-01", "0.041");

    let rep = report_ok(&app, &book_id, &token, "?group_by=month&include_book_currency=1").await;
    let bc = rep.get("book_currency").expect("book_currency");

    // USD skupina sa NPREPOČÍTA (chýba kurz) → excluded s menovitým dôvodom.
    let excl = bc["excluded"].as_array().expect("excluded pole");
    assert_eq!(excl.len(), 1, "práve USD skupina chýba kurz: {bc}");
    let e = &excl[0];
    assert_eq!(e["currency"], json!("USD"), "{e}");
    assert_eq!(e["reason"], json!("book_rate_missing"), "menovitý kód dôvodu (D-64): {e}");
    assert_eq!(e["pair"], json!("USD/EUR"), "{e}");
    assert_eq!(e["amount_minor"], json!("5000"), "pôvodná suma sa označí, nie zahodí: {e}");

    // Súčet zahŕňa LEN EUR (100.00) — USD nie je ticho pribratý ako ×1.0.
    // Keby handler použil tichú 1.0, total by bol 150.00 EUR = 15000.
    assert_eq!(bc["total_minor"], json!("10000"), "len EUR 100.00, nie tichá 1.0 (15000): {bc}");
    assert_ne!(bc["total_minor"], json!("15000"), "nikdy tichá 1.0 pre chýbajúci kurz");
}

// ---------------------------------------------------------------------------
// T4 — zaokrúhlenie RAZ na finálnom súčte, nie po transakciách (#6783 bod 5)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi389_mr2_t4_rounding_once_on_total() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi389-mr2-t4").await;
    let usd = account(&app, &book_id, &token, "USD účet", "USD").await;
    // tri transakcie po 0.10 USD v tom istom mesiaci = 0.30 USD
    txn(&app, &book_id, &token, &usd, "2025-01-05", "0.10", "a").await;
    txn(&app, &book_id, &token, &usd, "2025-01-06", "0.10", "b").await;
    txn(&app, &book_id, &token, &usd, "2025-01-07", "0.10", "c").await;
    // kurz, ktorý nedelí presne: 0.333333
    insert_rate(&shared, &book_id, "USD/EUR", "2025-01-01", "0.333333");

    let rep = report_ok(&app, &book_id, &token, "?group_by=month&include_book_currency=1").await;
    let bc = rep.get("book_currency").expect("book_currency");

    // Round once na súčte: 0.30 × 0.333333 = 0.0999999 → 0.10 EUR = 10 minor.
    // Po-čiastkové (per transakcii) zaokrúhlenie by dalo 3 × round(0.0333333)
    // = 3 × 0.03 = 0.09 EUR = 9 minor — presne ten rozdiel, ktorý doktrína
    // Σround ≠ round(Σ) meria.
    assert_eq!(bc["total_minor"], json!("10"), "round once = 10 minor, nie 9: {bc}");
    assert_ne!(bc["total_minor"], json!("9"), "nie per-transakcie zaokrúhlenie");
}

// ---------------------------------------------------------------------------
// T5 — per-mena skupiny OFF == ON bajt od bajtu (GROUP BY sa nemení)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi389_mr2_t5_per_currency_groups_unchanged() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi389-mr2-t5").await;
    let eur = account(&app, &book_id, &token, "EUR účet", "EUR").await;
    let usd = account(&app, &book_id, &token, "USD účet", "USD").await;
    let jpy = account(&app, &book_id, &token, "JPY účet", "JPY").await;
    txn(&app, &book_id, &token, &eur, "2025-01-05", "100.00", "a").await;
    txn(&app, &book_id, &token, &usd, "2025-01-06", "50.00", "b").await;
    txn(&app, &book_id, &token, &jpy, "2025-01-07", "5000", "c").await;
    insert_rate(&shared, &book_id, "USD/EUR", "2025-01-01", "0.85");
    insert_rate(&shared, &book_id, "JPY/EUR", "2025-01-01", "0.006");

    let (_, off) = report(&app, &book_id, &token, "?group_by=month").await;
    let (_, on) = report(&app, &book_id, &token, "?group_by=month&include_book_currency=1").await;

    // per-mena groups bajt od bajtu identické (GROUP BY gk, currency, scale)
    assert_eq!(
        serde_json::to_string(&off["groups"]).unwrap(),
        serde_json::to_string(&on["groups"]).unwrap(),
        "groups sa opt-inom meniť nesmie"
    );
    assert_eq!(off["count"], on["count"], "count");
    assert_eq!(off["limit"], on["limit"], "limit");
    assert_eq!(off["truncated"], on["truncated"], "truncated");
    assert_eq!(off["group_by"], on["group_by"], "group_by");
    // OFF bez sekcie, ON s sekciou
    assert!(off.get("book_currency").is_none());
    assert!(on.get("book_currency").is_some());
}

// ---------------------------------------------------------------------------
// T6 — dôkaz na `full_v19.mmb` (USD/CZK/BTC), import → report opt-in ON
// ---------------------------------------------------------------------------

/// Súčet per-mena skupín reportu naprieč všetkými mesiacmi: `{mena: minor}`.
/// Nezávislý základ pre ručný výpočet súčtu v base mene.
fn sum_groups_by_currency(resp: &Value) -> Vec<(String, i64)> {
    let mut acc: Vec<(String, i64)> = Vec::new();
    for g in resp["groups"].as_array().expect("groups pole") {
        let cur = g["currency"].as_str().expect("currency").to_string();
        let minor: i64 = g["amount_minor"]
            .as_str()
            .expect("amount_minor reťazec")
            .parse()
            .expect("i64");
        match acc.iter_mut().find(|(c, _)| *c == cur) {
            Some((_, v)) => *v += minor,
            None => acc.push((cur, minor)),
        }
    }
    acc.sort();
    acc
}

#[tokio::test]
async fn wi389_mr2_t6_full_v19_proof() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi389-mr2-t6").await;
    let dir = tmp_dir("t6");
    let bytes = full_v19_no_shares_bytes(&dir);
    let (status, resp) = import_commit_raw(&app, &book_id, &token, bytes).await;
    assert_eq!(status, StatusCode::OK, "commit full_v19: {resp}");
    assert_eq!(
        resp["per_table"]["fin_book_rate_history"], 8,
        "8 kurzových riadkov (USD×3, CZK×3, BTC×2): {resp}"
    );

    // === RUČNÝ VÝPOČET Z DÁT FIXTÚRY (CHECKINGACCOUNT_V1, prevodové nohy
    //     sú von — EXCLUDE_LIVE_TRANSFER_LEGS — a transaction v koši von — D-09;
    //     BILLSDEPOSITS nie sú transakcie, teda nie sú v reporte) ===
    //
    // EUR účty (CURRENCYID 2): Checking, Credit Card, Term, Investment.
    //   Checking:  +2000.00 (Deposit 2025-01-15)
    //              −85.40 (Withdrawal 2025-02-10)
    //              −50.00 (Withdrawal 2025-06-01, status V — import prijme aj void)
    //              −30.00 (Withdrawal 2025-07-01, status F)
    //              −30.00 (Withdrawal 2025-07-02, status D)
    //              −120.00 (Withdrawal 2025-03-05)
    //              (−99.00 2025-10-01 je v koši DELETEDTIME → von; prevody von)
    //   CreditCard:−200.00 (Withdrawal 2025-08-10)
    //   Term:      +150.00 (Deposit 2025-12-31)
    //   Investment:+458.00 (Deposit 2025-11-03), +15.00 (Deposit 2025-09-30),
    //              −1005.00 (Withdrawal 2025-01-15), −1003.00 (2025-03-10),
    //              −527.00 (Withdrawal 2025-05-01)
    //   EUR súčet = 2000 − 85.40 − 50 − 30 − 30 − 120 − 200 + 150 + 458 + 15
    //               − 1005 − 1003 − 527 = −427.40 EUR  (= −42740 minor)
    // USD účet (CURRENCYID 1): Checking.
    //   −45.50 (Withdrawal 2025-08-15)  →  −45.50 USD (= −4550 minor)
    // CZK účet (CURRENCYID 44): Cash.
    //   −350.00 (Withdrawal 2025-09-20) →  −350.00 CZK (= −35000 minor)
    // BTC účet (CURRENCYID 153): Krypto BTC.
    //   +0.1 BTC (Deposit 2025-03-01)   →  0.1 BTC (= 10000000 minor, škála 8)
    //
    // Kurzy (as_of = None, lebo report bez `to` → najnovší dostupný kurz páru;
    //        všetky najnovšie sú k 2025-12-31):
    //   USD/EUR = 0.85, CZK/EUR = 0.041, BTC/EUR = 80000.
    //
    // Súčet v base mene EUR — presné súčiny, RAZ zaokrúhlené na konci:
    //   EUR: −427.40 × 1     = −427.40
    //   USD:  −45.50 × 0.85  =  −38.675
    //   CZK: −350.00 × 0.041 =  −14.35
    //   BTC:    0.1 × 80000  = 8000.00
    //   presný súčet = −427.40 − 38.675 − 14.35 + 8000.00 = 7519.575
    //   raz zaokrúhliť (half-away-from-zero, 2 miesta) = 7519.58 EUR
    //   = 751958 minor units.
    let off = report_ok(&app, &book_id, &token, "?group_by=month").await;
    let by_cur = sum_groups_by_currency(&off);
    let get = |c: &str| by_cur.iter().find(|(m, _)| m == c).map(|(_, v)| *v).unwrap_or(0);
    assert_eq!(get("EUR"), -42740, "EUR súčet naprieč mesiacmi: {by_cur:?}");
    assert_eq!(get("USD"), -4550, "USD súčet: {by_cur:?}");
    assert_eq!(get("CZK"), -35000, "CZK súčet: {by_cur:?}");
    assert_eq!(get("BTC"), 10_000_000, "BTC súčet (0.1 BTC, škála 8): {by_cur:?}");

    // opt-in ON → sekcia book_currency so súčtom 751958 minor (EUR).
    let on = report_ok(&app, &book_id, &token, "?group_by=month&include_book_currency=1").await;
    let bc = on.get("book_currency").expect("book_currency");
    assert_eq!(bc["currency"], json!("EUR"), "base mena knihy full_v19 = EUR: {bc}");
    assert_eq!(bc["currency_scale"], json!(2));
    assert_eq!(bc["as_of"], Value::Null, "bez `to` filtera je as_of neohraničený: {bc}");
    assert_eq!(
        bc["total_minor"], json!("751958"),
        "ručný výpočet 7519.575 → 7519.58 EUR = 751958 minor: {bc}"
    );
    assert!(
        bc["excluded"].as_array().unwrap().is_empty(),
        "full_v19 má kurzy pre USD/CZK/BTC — nič sa vylučuje: {bc}"
    );

    // USD / CZK / BTC každý prešiel prevodom so svojím kurzom (cover prípady z #4627).
    let conv = bc["converted"].as_array().expect("converted");
    let rate_of = |cur: &str| {
        conv.iter()
            .filter(|c| c["currency"] == json!(cur))
            .map(|c| c["rate"].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    assert!(rate_of("USD").contains(&"0.85".to_string()), "USD kurz 0.85: {conv:?}");
    assert!(rate_of("CZK").contains(&"0.041".to_string()), "CZK kurz 0.041: {conv:?}");
    assert!(rate_of("BTC").contains(&"80000".to_string()), "BTC kurz 80000: {conv:?}");
    // EUR identita (rate 1) — base mena nepotrebuje kurz.
    assert!(rate_of("EUR").iter().all(|r| r == "1"), "EUR identita rate 1: {conv:?}");
}