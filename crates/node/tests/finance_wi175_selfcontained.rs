#![cfg(feature = "module-finance")]
//! **WI 175 — cross-book prevod: samostatne obnoviteľná operácia.**
//!
//! Karta (nález pri review !82; predexistujúca trieda od WI 90/123, nie
//! regresia !82): tá istá `fin.op` prevodu sa appenduje do **oboch** ledger
//! kanálov. Zrkadlená operácia v kanáli knihy B má top-level `book_id = A`.
//! `apply_txn_transfer` pritom volá `account_scale(conn, op.book_id, acc_from)`
//! — a účet A v prázdnej úložni nie je. **Obnova archívu knihy B do novej
//! úložne teda zlyhá.** Pre FX je to horšie: `minor_to` bez zdrojovej mierky
//! nie je deterministicky vypočítateľné (`fx_pair` nesie meny, nie mierky) a
//! D-35 zakazuje v apply čítať knižnicu.
//!
//! Rozhodnutie autora karty (komentár **1966** na WI 175): každá
//! `txn_transfer` ponesie v `data` aditívne kľúče **`scale_from`/`scale_to`**
//! (mierky oboch nôh, platný rozsah podľa konvencie `currency_scale`);
//! `apply_txn_transfer` uprednostní mierky z operácie, pri historických
//! operáciách bez kľúčov padne na súčasný fallback. #1788: kľúče sú aditívne
//! — čo prijala živá cesta, musí replay prejsť; živá brána sa nesprísňuje.
//!
//! Testy tu merajú **obnovu cieľovej knihy B**, presne tú cestu, ktorá dnes
//! zlyhá. `disk_store` je podmienka: v-memory úložňa odpovedá na zálohu
//! `503 backup_dir_unavailable` (F18p).
//!
//! Vzor harnessu: `finance_wi90_transfer.rs` — helpery sú zámerne identické
//! (integrčné testy zdieľajú crate, každý súbor si drží svoje helpery).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::{from_hex, to_hex};
use myhsn_core::seq::ChannelId;
use node::api::SharedStore;
use node::modules::finance;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi90_transfer.rs`) --------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

/// Úložňa na dočasnom disku — **podmienka testu**: záloha knihy vyžaduje
/// adresár, v-memory úložňa na ňu odpovedá `503 backup_dir_unavailable`.
fn disk_store(tag: &str) -> (SharedStore, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "myhsn-wi175-{}-{}",
        tag,
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    (
        Arc::new(Mutex::new(Store::open(&dir.join("myhsn.db")).unwrap())),
        dir,
    )
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi175-test-media")),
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
    let json = if bytes.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(_) => json!({"raw": String::from_utf8_lossy(&bytes).to_string()}),
        }
    };
    (status, json)
}

async fn call_raw(
    app: &axum::Router,
    method: Method,
    path: &str,
    token: Option<&str>,
) -> (StatusCode, Vec<u8>) {
    let mut builder = Request::builder().method(method).uri(path);
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    let resp = app
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 24).await.unwrap();
    (status, bytes.to_vec())
}

fn hex_of(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Deterministické semeno z názvu (FNV) — pozri poznámku v `finance_f18c`.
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

/// Založ knihu RESTom a vráti `(book_id, channel, owner_id, owner_token, owner_seed)`.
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

/// Účet s **deklarovanou mierkou** (WI 90 F18 FX).
async fn account_with_scale(
    app: &axum::Router,
    book_id: &str,
    token: &str,
    name: &str,
    currency: &str,
    scale: u8,
) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(token),
        Some(json!({
            "name": name,
            "type": "checking",
            "currency": currency,
            "currency_scale": scale,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "účet {currency}/{scale}: {resp}");
    resp["account_id"].as_str().unwrap().to_string()
}

/// Pridaj člena RESTom (owner volá).
async fn add_member(app: &axum::Router, book_id: &str, owner_token: &str, username: &str, role: &str) {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(owner_token),
        Some(json!({"account": username, "role": role})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "člen: {resp}");
}

/// Dve knihy so spoločným oprávnením: A (zdroj, volajúci je owner) a
/// B (cieľ, owner B pridá volajúceho ako `member`).
async fn two_books(
    app: &axum::Router,
    shared: &SharedStore,
    tag: &str,
) -> (
    (String, ChannelId, [u8; 32], String, [u8; 32]),
    (String, ChannelId, [u8; 32], String, [u8; 32]),
) {
    let a = book(app, shared, &format!("A-{tag}")).await;
    let b = book(app, shared, &format!("B-{tag}")).await;
    add_member(app, &b.0, &b.3, &format!("owner-A-{tag}"), "member").await;
    (a, b)
}

// --- čítanie projekcie ------------------------------------------------------

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, p, |r| r.get(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
}

fn leg_count(shared: &SharedStore, book_id: &str) -> i64 {
    q_i64(
        shared,
        "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1",
        &[&book_id],
    )
}

fn leg_amount(shared: &SharedStore, book_id: &str, tx_id: &str) -> i64 {
    q_i64(
        shared,
        "SELECT amount FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
        &[&book_id, &tx_id],
    )
}

fn checksum(shared: &SharedStore, book_id: &str) -> String {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    finance::book_checksum(s.read_conn(), book_id).unwrap()
}

/// `POST …/transfers` — telo bez `tx_id` (generuje ich uzol).
fn transfer_body(acc_from: &str, to_book: &str, acc_to: &str, date: &str, amount: &str) -> Value {
    json!({
        "account_id": acc_from,
        "to_book_id": to_book,
        "to_account_id": acc_to,
        "date": date,
        "amount": amount,
    })
}

/// Telo s kurzom a párom (WI 90 F18 FX).
fn transfer_body_fx(
    acc_from: &str,
    to_book: &str,
    acc_to: &str,
    date: &str,
    amount: &str,
    rate: &str,
    pair: &str,
) -> Value {
    let mut v = transfer_body(acc_from, to_book, acc_to, date, amount);
    v["fx_rate"] = json!(rate);
    v["fx_pair"] = json!(pair);
    v
}

// ---------------------------------------------------------------------------
// 1) uniformita: KAŽDÁ prijatá `txn_transfer` nesie obie mierky
// ---------------------------------------------------------------------------

/// Surový text operácie v logu kanála (hľadá sa podľa `op_id`).
fn log_op_text(shared: &SharedStore, ch: &ChannelId, op_id: &str) -> String {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.channel_log(ch)
        .unwrap()
        .iter()
        .map(|(_, _, raw)| String::from_utf8_lossy(raw).into_owned())
        .find(|t| t.contains(op_id))
        .expect("operácia musí byť v logu kanála")
}

/// Kľúče píše uzol do oboch appendov a ich hodnoty sú mierky účtov — nie
/// predvoľba 2. Test merá **text z logu**, nie odpoveď handleru: to, čo
/// rebuild a obnova čítajú, je log.
#[tokio::test]
async fn wi175_kazda_prevod_nesie_obie_mierky_v_oboch_kanaloch() {
    let shared = store();
    let app = router_with(shared.clone());
    let (a, b) = two_books(&app, &shared, "klice").await;
    let (book_a, ch_a, _oa, tok_a, _sa) = &a;
    let (book_b, ch_b, _ob, tok_b, _sb) = &b;
    // JPY má ISO mierku 0, vlastná mena `XTB` deklarovanú 8 — hodnoty sa
    // nemôžu pomýliť s predvoľbou 2 ani navzájom.
    let acc_a = account_with_scale(&app, book_a, tok_a, "Japoncina", "JPY", 0).await;
    let acc_b = account_with_scale(&app, book_b, tok_b, "Vlastna mena", "XTB", 8).await;

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(tok_a),
        Some(transfer_body_fx(
            &acc_a,
            book_b,
            &acc_b,
            "2026-04-01",
            "1000",
            "0.00000125",
            "JPY/XTB",
        )),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prevod: {resp}");
    let op_id = resp["op_id"].as_str().unwrap().to_string();

    for (kniha, ch) in [("zdrojová", ch_a), ("cieľová", ch_b)] {
        let text = log_op_text(&shared, ch, &op_id);
        assert!(
            text.contains(r#""scale_from":0"#),
            "{kniha} kanál: operácia nenesie scale_from=0 (mierka JPY): {text}"
        );
        assert!(
            text.contains(r#""scale_to":8"#),
            "{kniha} kanál: operácia nenesie scale_to=8 (mierka XTB): {text}"
        );
    }
}

// ---------------------------------------------------------------------------
// 2) **Jádro karty, bez kurzu:** cross-book prevod s rôznymi mierkami
//    tej istej meny — obnova cieľovej knihy B
// ---------------------------------------------------------------------------

/// Rovnaká (vlastná) mena oboch účtov, **rôzne deklarované mierky**
/// (3 vs 5): bez kurzu je desatinná hodnota invariant, čiže cieľová noha
/// je iné i64 číslo než zdrojová (`1.500` — brána vyžaduje presne 3 miesta,
/// D-75 — → −1 500 minor v A versus +150 000 minor v B).
///
/// Dva dôkazy naraz:
/// * obnova B do prázdnej úložne prejde a súčet sedí (zrkadlená noha sa
///   uzná a remapuje),
/// * v obnovenej knihe **nie je fantómová zdrojová noha** — jej účet A tu
///   nie je, a keby sa napísala, súčet by sa nezhodoval.
#[tokio::test]
async fn wi175_obnova_cielovej_knihy_b_bez_kurzu_a_fantomova_noha() {
    let (shared, _dir_src) = disk_store("nofx-b");
    let app = router_with(shared.clone());
    let (a, b) = two_books(&app, &shared, "nofx-b").await;
    let (book_a, _ch_a, _oa, tok_a, _sa) = &a;
    let (book_b, _ch_b, _ob, tok_b, _sb) = &b;
    let acc_a = account_with_scale(&app, book_a, tok_a, "Ucet A", "XTA", 3).await;
    let acc_b = account_with_scale(&app, book_b, tok_b, "Ucet B", "XTA", 5).await;

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(tok_a),
        Some(transfer_body(&acc_a, book_b, &acc_b, "2026-04-02", "1.500")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prevod: {resp}");
    let tx_from = resp["tx_id_from"].as_str().unwrap().to_string();
    let tx_to = resp["tx_id_to"].as_str().unwrap().to_string();
    assert_eq!(leg_amount(&shared, book_b, &tx_to), 150_000, "noha B v live");
    assert_eq!(leg_amount(&shared, book_a, &tx_from), -1_500, "noha A v live");
    let live_b = checksum(&shared, book_b);

    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_b}/backup"),
        Some(tok_b),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "záloha B: {body}");
    let archive_id = body["archive_id"].as_str().unwrap().to_string();
    let (status, bytes) = call_raw(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_b}/backup/{archive_id}"),
        Some(tok_b),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "download archívu B");

    let (shared_new, _dir_new) = disk_store("nofx-b-new");
    let app_new = router_with(shared_new.clone());
    let seed = seed_for("wi175-nofx-zachranka");
    let (_z, tok_z) = make_session(&shared_new, "wi175-nofx-zachranka", &[&seed]);
    let (status, body) = call(
        &app_new,
        Method::POST,
        "/m/finance/books/restore",
        Some(&tok_z),
        Some(json!({"archive_hex": hex_of(&bytes), "name": "B-nofx-b"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "obnova B: {body}");
    let new_book = body["book"]["book_id"].as_str().unwrap().to_string();
    assert_eq!(
        body["checksum"].as_str().unwrap(),
        live_b,
        "kontrolný súčet obnovenej knihy B sa nezhoduje s live B"
    );
    assert_eq!(
        leg_count(&shared_new, &new_book),
        1,
        "obnovená B má práve svoju nohu — zdrojová noha (účet A) sem nepatrí"
    );
    assert_eq!(
        q_i64(
            &shared_new,
            "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
            &[&new_book.as_str(), &tx_from.as_str()]
        ),
        0,
        "fantómová zdrojová noha sa v obnovenej knihe nesmie objaviť"
    );
    assert_eq!(
        leg_amount(&shared_new, &new_book, &tx_to),
        150_000,
        "obnovená noha B sedí (mierka 5, nie predvoľba 2)"
    );
}

// ---------------------------------------------------------------------------
// 3) **Jádro karty:** obnova archívu **cieľovej** knihy B do prázdnej úložne
// ---------------------------------------------------------------------------

/// Cross-book **FX** prevod A → B, záloha **B**, obnova do novej úložne.
/// Karta: „Test: restore B do prázdnej úložne s cross-book FX op, checksum
/// zhodný s live.“
///
/// Mierky sú zámerne krajné (JPY 0 → vlastná mena s mierkou 8), aby sa
/// nemohli pomýliť: cieľová noha `125000` je bez zdrojovej mierky
/// nedosaditeľná (1000 JPY × 0.00000125 = 0.00125 XTB = 125 000 minor).
#[tokio::test]
async fn wi175_obnova_cielovej_knihy_b_fx_do_prazdnej_ulozne() {
    let (shared, _dir_src) = disk_store("fx-b");
    let app = router_with(shared.clone());
    let (a, b) = two_books(&app, &shared, "fx-b").await;
    let (book_a, _ch_a, _oa, tok_a, _sa) = &a;
    let (book_b, _ch_b, _ob, tok_b, _sb) = &b;
    let acc_a = account_with_scale(&app, book_a, tok_a, "Japonsky ucet", "JPY", 0).await;
    let acc_b = account_with_scale(&app, book_b, tok_b, "Vecny ucet", "XTB", 8).await;

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(tok_a),
        Some(transfer_body_fx(
            &acc_a,
            book_b,
            &acc_b,
            "2026-03-10",
            "1000",
            "0.00000125",
            "JPY/XTB",
        )),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prevod: {resp}");
    let tx_to = resp["tx_id_to"].as_str().unwrap().to_string();
    assert_eq!(leg_amount(&shared, book_b, &tx_to), 125_000, "noha B v live");
    let live_b = checksum(&shared, book_b);

    // --- archív knihy B -----------------------------------------------------
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_b}/backup"),
        Some(tok_b),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "záloha B: {body}");
    let archive_id = body["archive_id"].as_str().unwrap().to_string();
    let (status, bytes) = call_raw(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_b}/backup/{archive_id}"),
        Some(tok_b),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "download archívu B");
    let archive_hex = hex_of(&bytes);

    // --- obnova do **prázdnej** úložne --------------------------------------
    let (shared_new, _dir_new) = disk_store("fx-b-new");
    let app_new = router_with(shared_new.clone());
    let seed = seed_for("wi175-zachrankyna");
    let (_z, tok_z) = make_session(&shared_new, "wi175-zachrankyna", &[&seed]);
    // **Meno knihy je súčasťou súčtu** (`compute_book_checksum` feeduje
    // `fin_book.name`) — obnova používa to isté meno ako zdroj.
    let (status, body) = call(
        &app_new,
        Method::POST,
        "/m/finance/books/restore",
        Some(&tok_z),
        Some(json!({"archive_hex": archive_hex, "name": "B-fx-b"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "obnova B do novej úložne: {body}");
    let new_book = body["book"]["book_id"].as_str().unwrap().to_string();
    assert_eq!(
        body["checksum"].as_str().unwrap(),
        live_b,
        "kontrolný súčet obnovenej knihy B sa nezhoduje s live B"
    );
    assert_eq!(
        leg_count(&shared_new, &new_book),
        1,
        "obnovená B nesie práve svoju nohu — zdrojová noha patrí do A"
    );
    assert_eq!(
        leg_amount(&shared_new, &new_book, &tx_to),
        125_000,
        "obnovená noha B musí mať sumu z live (i64 minor units)"
    );
}
