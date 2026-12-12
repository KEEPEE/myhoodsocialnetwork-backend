#![cfg(feature = "module-finance")]
//! **WI 441 (rez 2):** undo/mazanie a obnova zálohy transferu **v rámci
//! jednej knihy** (AC 5 karty + prekážka 3: „Undo a mazanie dvoch nôh v
//! jednej knihe").
//!
//! Čo sa meria:
//! - **kôš/obnova páru na projekcii (prekážka 3):** `txn_delete` cieľovej
//!   nohy prevodu tej istej knihy nesmie zanechať partnerovu nohu živú —
//!   kôš sadá na **obe** `fin_transaction` nohy naraz (druhý `txn_delete`
//!   za partnera posielame z REST cesty `delete_txn`/`restore_txn`, lebo
//!   import tou istou reprezentáciou mazať pár už dnes pracuje:
//!   `mmex_import` emituje `txn_delete` pre obe nohy DELETEDTIME prevodu).
//!   Návrat z koša je inverzný: **oba** riadky naraz. Väzbové riadky
//!   (`fin_transfer_link`) pair-trash riešil už WI 443 — tu je pinuté,
//!   že k nim pribudli aj nohy.
//! - **AC 5 (obnova zo zálohy):** `finance_backup.rs` remapuje pri obnove
//!   aj `data.to_book_id` (`mirrored_transfer`); pri prevode tej istej
//!   knihy je `to_book_id` totožný so zdrojovou knihou, takže remap
//!   prebehne a replay napíše obe nohy + obe väzby. Kontrolný súčet
//!   obnovenej knihy sa rovná live (WI 162).
//! - **replay od nuly:** jeden záznam v kanáli musí rebuild napísať **dve**
//!   nohy a **dve** väzby (počty riadkov pred a po).
//!
//! Flaky pasca (karta): id sú `uuid_v4()`. Porovnávame množiny triedené na
//! oboch stranách, nohy hľadáme podľa `tx_id` z odpovede.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::to_hex;
use myhsn_core::seq::ChannelId;
use node::api::SharedStore;
use node::modules::finance;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi441_same_book.rs`, + disk/raw pre backup) -

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

/// Úložňa **na disku**: knižnica záloh je viazaná na cestu DB — in-memory
/// úložňa na `POST …/backup` odpovie 503 `backup_dir_unavailable` (vzor
/// `finance_wi90_transfer.rs::disk_store`).
fn disk_store(tag: &str) -> (SharedStore, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "myhsn-wi441ub-{}-{}",
        tag,
        std::time::UNIX_EPOCH.elapsed().unwrap().as_micros()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    (
        Arc::new(Mutex::new(Store::open(&dir.join("myhsn.db")).unwrap())),
        dir,
    )
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi441ub-media")),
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
    let raw = myhsn_core::record::from_hex(hex).expect("hex kanála");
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

/// Vytvor účet a vráti jeho id.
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

/// Bežná transakcia (`txn_create`) — nie prevod.
async fn txn(
    app: &axum::Router,
    book_id: &str,
    token: &str,
    account_id: &str,
    date: &str,
    amount: &str,
    note: &str,
) -> String {
    let (st, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(token),
        Some(json!({"account_id": account_id, "date": date, "amount": amount, "note": note})),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "txn {date} {amount}: {resp}");
    resp["tx_id"].as_str().unwrap().to_string()
}

/// Telo `POST …/transfers` — **WI 441:** `to_book_id` je tá istá kniha.
fn transfer_body(acc_from: &str, to_book: &str, acc_to: &str, date: &str, amount: &str) -> Value {
    json!({
        "account_id": acc_from,
        "to_book_id": to_book,
        "to_account_id": acc_to,
        "date": date,
        "amount": amount,
    })
}

/// Vytvor prevod v rámci knihy a vráti `(op_id, tx_from, tx_to)`.
async fn same_book_transfer(
    app: &axum::Router,
    book_id: &str,
    token: &str,
    acc_from: &str,
    acc_to: &str,
    date: &str,
    amount: &str,
) -> (String, String, String) {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transfers"),
        Some(token),
        Some(transfer_body(acc_from, book_id, acc_to, date, amount)),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prevod v rámci knihy: {resp}");
    (
        resp["op_id"].as_str().expect("op_id").to_string(),
        resp["tx_id_from"].as_str().expect("tx_id_from").to_string(),
        resp["tx_id_to"].as_str().expect("tx_id_to").to_string(),
    )
}

// --- čítanie projekcie -----------------------------------------------------

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, p, |r| r.get(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
}

/// Počet nôh v knihe — `COUNT(*)` na `fin_transaction`.
fn leg_count(shared: &SharedStore, book_id: &str) -> i64 {
    q_i64(
        shared,
        "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1",
        &[&book_id],
    )
}

/// Suma nohy (`amount` v najmenších jednotkách); panic ak noha nie je.
fn leg_amount(shared: &SharedStore, book_id: &str, tx_id: &str) -> i64 {
    q_i64(
        shared,
        "SELECT amount FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
        &[&book_id, &tx_id],
    )
}

/// `trashed_on` nohy: `None` = živá, `Some(d)` = kôš od dňa `d`; panic ak
/// riadok vôbec nie je (to je iný defekt ako kôš — hlasný).
fn leg_trashed(shared: &SharedStore, book_id: &str, tx_id: &str) -> Option<String> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(
            "SELECT trashed_on FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
            rusqlite::params![book_id, tx_id],
            |r| r.get::<_, Option<String>>(0),
        )
        .unwrap_or_else(|e| panic!("noha {tx_id} v knihe {book_id} neexistuje: {e}"))
}

/// Všetky riadky `fin_transfer_link` v celej DB ako
/// `(book_id, tx_id, link_id, other_tx_id, trashed_on)` — zoradené, aby
/// porovnanie neporážalo flaky poradie uuid (pasca z karty).
fn link_rows(shared: &SharedStore) -> Vec<(String, String, String, String, Option<String>)> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let conn = s.read_conn();
    let mut stmt = conn
        .prepare(
            "SELECT book_id, tx_id, link_id, other_tx_id, trashed_on \
             FROM fin_transfer_link ORDER BY book_id, tx_id",
        )
        .expect("prepare");
    stmt.query_map(rusqlite::params![], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
    })
    .expect("riadky")
    .collect::<Result<_, _>>()
    .expect("riadky")
}

fn checksum(shared: &SharedStore, book_id: &str) -> String {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    finance::book_checksum(s.read_conn(), book_id).unwrap()
}

/// Počet záznamov v ledger kanáli knihy — dôkaz, že odmietnutie nenechalo
/// v logu dieru ani čiastočný append (D-37).
fn log_len(shared: &SharedStore, ch: &ChannelId) -> usize {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.channel_log(ch).unwrap().len()
}

fn rebuild(shared: &SharedStore, book_id: &str) {
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    finance::rebuild_projection(&mut s, book_id).unwrap();
}

/// Zostatok účtu cez `GET …/accounts/{a}/balance` ako i64 minor jednotiek.
async fn balance_minor(app: &axum::Router, book_id: &str, token: &str, account_id: &str) -> i64 {
    let (status, resp) = call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/accounts/{account_id}/balance"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "zostatok: {resp}");
    resp["balance_minor"]
        .as_str()
        .unwrap_or_else(|| panic!("balance_minor je reťazec: {resp}"))
        .parse::<i64>()
        .unwrap_or_else(|e| panic!("balance_minor: {e}: {resp}"))
}

/// `totals[]` z dashboardu za mesiac — celý náhľad ako JSON, porovnanie
/// pred a po nesmie ukázať fantóma.
async fn totals(app: &axum::Router, book_id: &str, token: &str, month: &str) -> Value {
    let (status, resp) = call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/dashboard?month={month}"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "dashboard {month}: {resp}");
    resp["totals"].clone()
}

// ---------------------------------------------------------------------------
// 1) kôš/obnova páru na projekcii: zmazanie jednej nohy = zmazanie oboch
// ---------------------------------------------------------------------------

/// **Prekážka 3 karty:** `DELETE …/transactions/{tx_from}` nad nohou prevodu
/// tej istej knihy nesmie zanechať partnerovu nohu živú. Main pred WI 441
/// rez 2 smazal len cielenú nohu + väzbový pár (`trash_pair_for_tx`, WI 443)
/// — partnerova `fin_transaction` zostala živá a po zneživotení väzby sa
/// **počítala do agregátov** (fantómny príjem +25.00, zostatok B o 25.00
/// vyššie). Očakávanie: kôš sadá na **obe** nohy naraz (druhý `txn_delete`
/// za partnera, rovnaká reprezentácia ako pri importe DELETEDTIME prevodu,
/// `mmex_import`), a návrat z koša je inverzný.
#[tokio::test]
async fn vratenie_transferu_v_ramci_knihy_zmaze_obe_nohy() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_a, _ch_a, _owner, tok_a, _seed) = book(&app, &shared, "WI441-undo").await;
    let acc_a = account(&app, &book_a, &tok_a, "Účet A", "EUR").await;
    let acc_b = account(&app, &book_a, &tok_a, "Účet B", "EUR").await;

    let (_op, tx_from, tx_to) =
        same_book_transfer(&app, &book_a, &tok_a, &acc_a, &acc_b, "2026-03-10", "25.00")
            .await;

    // výchozí stav: obe nohy živé, dashboard mesiaca bez prevodu (nohy s
    // živou väzbou sa nepočítajú — WI 443).
    let dash_pred = totals(&app, &book_a, &tok_a, "2026-03").await;
    assert_eq!(balance_minor(&app, &book_a, &tok_a, &acc_a).await, -2500);
    assert_eq!(balance_minor(&app, &book_a, &tok_a, &acc_b).await, 2500);

    // kôš jednej nohy (bez `?on=` → deň koša = dátum transakcie)
    let (status, resp) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_a}/transactions/{tx_from}"),
        Some(&tok_a),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "kôš nohy: {resp}");

    // **OBE nohy** v koši naraz — partner nie je fantóm.
    assert_eq!(
        leg_trashed(&shared, &book_a, &tx_from).as_deref(),
        Some("2026-03-10"),
        "cielená noha v koši"
    );
    assert_eq!(
        leg_trashed(&shared, &book_a, &tx_to).as_deref(),
        Some("2026-03-10"),
        "partnerova noha tej istej knihy MUSÍ byť v koši naraz (prekážka 3)"
    );

    // väzbový pár v koši (WI 443 — pinujeme, aby k noham nepribudla driftujúca
    // reprezentácia)
    let rows = link_rows(&shared);
    assert_eq!(rows.len(), 2, "riadky páru žijú (D-09: žiadny hard DELETE)");
    assert!(
        rows.iter().all(|r| r.4.as_deref() == Some("2026-03-10")),
        "kôš väzieb na oboch riadkoch: {rows:?}"
    );

    // žiadny fantóm: zostatky sa vrátili na nulu a dashboard mesiaca je
    // **identický** ako pred prevodom
    assert_eq!(balance_minor(&app, &book_a, &tok_a, &acc_a).await, 0);
    assert_eq!(balance_minor(&app, &book_a, &tok_a, &acc_b).await, 0);
    assert_eq!(
        totals(&app, &book_a, &tok_a, "2026-03").await,
        dash_pred,
        "zmazanie prevodu nesmie v náhľade zanechať fantóma"
    );

    // **návrat z koša = inverzia páru:** obnova jednej nohy vráti obe
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transactions/{tx_from}/restore"),
        Some(&tok_a),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "návrat z koša: {resp}");
    assert_eq!(leg_trashed(&shared, &book_a, &tx_from), None, "noha A živá");
    assert_eq!(leg_trashed(&shared, &book_a, &tx_to), None, "noha B živá");
    assert!(
        link_rows(&shared).iter().all(|r| r.4.is_none()),
        "obnova = obnova PÁRU aj na väzbách"
    );
    assert_eq!(balance_minor(&app, &book_a, &tok_a, &acc_a).await, -2500);
    assert_eq!(balance_minor(&app, &book_a, &tok_a, &acc_b).await, 2500);

    // D-35: log (prevod + kôš + obnova) musí po rebuildu od nuly dať ten
    // istý stav — súčet, nohy aj väzby.
    let sum_zivy = checksum(&shared, &book_a);
    rebuild(&shared, &book_a);
    assert_eq!(checksum(&shared, &book_a), sum_zivy, "rebuild = živá projekcia po koši a obnove");
    assert_eq!(leg_count(&shared, &book_a), 2, "po rebuildu dve nohy");
    assert_eq!(link_rows(&shared).len(), 2, "po rebuildu dve väzby");
}

// ---------------------------------------------------------------------------
// 2) AC 5: obnova zo zálohy spracuje prevod tej istej knihy bez zmeny
// ---------------------------------------------------------------------------

/// **AC 5 (WI 162):** export → obnova do novej úložne. `finance_backup.rs`
/// pri obnove remapuje `data.to_book_id` (`mirrored_transfer` +
/// `remap_op`); pri prevode tej istej knihy je `to_book_id` totožný so
/// zdrojovou knihou, takže remap prebehne a replay napíše **obe** nohy aj
/// **obe** väzby. Kontrolný súčet obnovenej knihy sa rovná live (rovnaké
/// meno knihy — `fin_book.name` je súčasťou súčtu).
#[tokio::test]
async fn obnova_zalohy_transferu_v_ramci_knihy_sedi() {
    let (shared, _dir) = disk_store("wi441ub-backup");
    let app = router_with(shared.clone());
    let (book_a, _ch_a, _owner, tok_a, _seed) = book(&app, &shared, "WI441-zaloha").await;
    let acc_a = account(&app, &book_a, &tok_a, "Účet A", "EUR").await;
    let acc_b = account(&app, &book_a, &tok_a, "Účet B", "EUR").await;
    let (_op, tx_from, tx_to) =
        same_book_transfer(&app, &book_a, &tok_a, &acc_a, &acc_b, "2026-03-10", "25.00").await;
    // bežný pohyb, aby obnova nemerala len prevod
    let tx_plain = txn(&app, &book_a, &tok_a, &acc_a, "2026-03-12", "1500.00", "výplata").await;

    let live_sum = checksum(&shared, &book_a);
    assert_eq!(leg_count(&shared, &book_a), 3, "2 nohy + 1 bežná");
    assert_eq!(link_rows(&shared).len(), 2, "živý pár väzieb");

    // export
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/backup"),
        Some(&tok_a),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "backup: {body}");
    let archive_id = body["archive_id"].as_str().unwrap().to_string();
    let (status, bytes) = call_raw(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_a}/backup/{archive_id}"),
        Some(&tok_a),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "archív: {status}");
    let archive_hex = hex_of(&bytes);

    // obnova do celej novej úložne (rovnaké meno — súčet zahŕňa `fin_book.name`)
    let (shared_new, _dir_new) = disk_store("wi441ub-restore");
    let app_new = router_with(shared_new.clone());
    let seed = seed_for("wi441ub-zachrana");
    let (_z, tok_z) = make_session(&shared_new, "wi441ub-zachrana", &[&seed]);
    let (status, body) = call(
        &app_new,
        Method::POST,
        "/m/finance/books/restore",
        Some(&tok_z),
        Some(json!({"archive_hex": archive_hex, "name": "WI441-zaloha"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "obnova: {body}");
    let new_book = body["book"]["book_id"].as_str().unwrap().to_string();
    assert_ne!(new_book, book_a, "obnova tvorí novú knihu");
    assert_eq!(
        body["checksum"].as_str().unwrap(),
        live_sum,
        "súčet obnovenej knihy = live (AC 5: prevod tej istej knihy nesmie obnovu rozhodiť)"
    );

    // **rovnaké nohy:** tri riadky, sumy pod tými istými `tx_id`
    assert_eq!(leg_count(&shared_new, &new_book), 3, "2 nohy + 1 bežná po obnove");
    assert_eq!(leg_amount(&shared_new, &new_book, &tx_from), -2500, "noha A");
    assert_eq!(leg_amount(&shared_new, &new_book, &tx_to), 2500, "noha B");
    assert_eq!(leg_amount(&shared_new, &new_book, &tx_plain), 150000, "bežná");

    // **rovnaké väzby:** pár stojí pod obnovenu knihu, `other_tx_id` kríži,
    // `link_id` je derivovaný z novej knihy (identita páru je viazaná na
    // knihu — vzor `wi443_archiv_knihy_a_nepise_fantomovu_vazbu_…`)
    let rows = link_rows(&shared_new);
    assert_eq!(rows.len(), 2, "pár väzieb po obnove: {rows:?}");
    for r in &rows {
        assert_eq!(r.0, new_book, "riadok stojí pod obnovenu knihu: {rows:?}");
        assert_eq!(r.4, None, "obnova z archívu nie je kôš");
    }
    let mut want = vec![
        (new_book.clone(), tx_from.clone(), rows[0].2.clone(), tx_to.clone(), None),
        (new_book.clone(), tx_to.clone(), rows[0].2.clone(), tx_from.clone(), None),
    ];
    want.sort();
    assert_eq!(rows, want, "väzby po obnove krížia obe nohy: {rows:?}");

    // replay od nuly v obnovenej knihe: súčet sa nesmie zmeniť
    let sum_po_obnove = checksum(&shared_new, &new_book);
    rebuild(&shared_new, &new_book);
    assert_eq!(checksum(&shared_new, &new_book), sum_po_obnove, "rebuild obnovenej knihy sedí");
}

// ---------------------------------------------------------------------------
// 3) replay kanála od nuly: jeden záznam → dve nohy + dve väzby
// ---------------------------------------------------------------------------

/// **AC 5 (replay/rebuild):** kanál obsahuje prevod **jeden** raz (pinované
/// v reze 1), ale rebuild z nuly z neho musí napísať **dve** nohy
/// `fin_transaction` a **dve** väzby `fin_transfer_link`. Počty riadkov
/// pred a po rebuildu sa rovnajú — jeden záznam, dve nohy, nič navyše.
#[tokio::test]
async fn replay_kanala_pise_obe_nohy_transferu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_a, _ch_a, _owner, tok_a, _seed) = book(&app, &shared, "WI441-replay").await;
    let acc_a = account(&app, &book_a, &tok_a, "Účet A", "EUR").await;
    let acc_b = account(&app, &book_a, &tok_a, "Účet B", "EUR").await;
    let (_op, tx_from, tx_to) =
        same_book_transfer(&app, &book_a, &tok_a, &acc_a, &acc_b, "2026-03-10", "25.00").await;
    txn(&app, &book_a, &tok_a, &acc_a, "2026-03-11", "-30.00", "výdavok").await;

    // živá projekcia: 2 nohy prevodu + 1 bežná; väzby práve dve
    let legs_pred = leg_count(&shared, &book_a);
    let links_pred = link_rows(&shared).len();
    assert_eq!(legs_pred, 3, "dve nohy + jedna bežná");
    assert_eq!(links_pred, 2, "väzbový pár");

    let sum_pred = checksum(&shared, &book_a);
    rebuild(&shared, &book_a);

    // rebuild od nuly: rovnaké počty aj súčet — jeden záznam v kanáli
    // napísal obe nohy a obe väzby
    assert_eq!(leg_count(&shared, &book_a), legs_pred, "počty fin_transaction pred/po");
    assert_eq!(link_rows(&shared).len(), links_pred, "počty fin_transfer_link pred/po");
    assert_eq!(checksum(&shared, &book_a), sum_pred, "súčet po replayi od nuly");
    assert_eq!(leg_amount(&shared, &book_a, &tx_from), -2500, "noha A po replayi");
    assert_eq!(leg_amount(&shared, &book_a, &tx_to), 2500, "noha B po replayi");
}

// ---------------------------------------------------------------------------
// 4) WI 441 rez 3 (podmienka 2): kôš páru v tej istej knihe nesmie byť polovičný
// ---------------------------------------------------------------------------

/// **Podmienka 2 rozhodnutia B na karte 441 (riaditeľ):** „obe operácie
/// prejdú, alebo neprejde žiadna (jedna transakcia alebo dávka)… Napoly
/// zmazaný pár nesmie ostať ticho ležať. Pridaj na to test.“
///
/// Rez 2 posielal kôš oboch nôh ako **dve sekvenčné `submit()`** volania —
/// každé vo vlastnej transakcii. Zlyhanie druhého opu nechalo prvú nohu v
/// koši a druhú živú: fantómny pár, presne to, čo podmienka zakazuje.
///
/// **Páka (zmeraná v tomto teste):** D-43 zámok výpisu (`statement_locked`)
/// na účte **partnerovej** nohy. Cielená noha (`tx_from`, účet A) zámok
/// nemá — jej brána prejde; partnerova noha (`tx_to`, účet B, deň
/// 2026-03-10) stojí pod zámkom od 2026-03-10 vrátane — jej brána zlyhá.
/// To je presne „druhý op“ podmienky. (Páka `?on=` nie je: `expected_on`
/// len nastaví `trashed_on` obom operáciám a žiadne zlyhanie nespôsobuje —
/// overené, REST ho neoveruje voči projektu.)
///
/// Očakávanie rezu 3 (`submit_pair_delete`, jedna SQLite transakcia):
/// REST vráti 409 `statement_locked` a **ani jedna noha nie je zmenená** —
/// žiadny kôš, žiadna väzba v koši, žiadna diera v logu.
#[tokio::test]
async fn kos_paru_v_ramci_knihy_nesmie_byt_polovicny() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_a, ch_a, _owner, tok_a, _seed) = book(&app, &shared, "WI441-atomicita").await;
    let acc_a = account(&app, &book_a, &tok_a, "Účet A", "EUR").await;
    let acc_b = account(&app, &book_a, &tok_a, "Účet B", "EUR").await;
    let (_op, tx_from, tx_to) =
        same_book_transfer(&app, &book_a, &tok_a, &acc_a, &acc_b, "2026-03-10", "25.00").await;

    // D-43: uzamknúť výpis účtu B (účet partnerovej nohy) od 2026-03-10
    // vrátane — deň nohy `tx_to` je v zamknutej minulosti, účet A nie.
    let (status, acct) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_a}/accounts/{acc_b}"),
        Some(&tok_a),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "čítanie účtu B: {acct}");
    let version = acct["version"].as_i64().unwrap();
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_a}/accounts/{acc_b}"),
        Some(&tok_a),
        Some(json!({"lock_from": "2026-03-10", "expected_version": version})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "zámok účtu B: {resp}");

    let log_pred = log_len(&shared, &ch_a);

    // kôš cielené nohy — brána partnerovej nohy MUSÍ zlyhať na zámku
    let (status, resp) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_a}/transactions/{tx_from}"),
        Some(&tok_a),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "zámok partnerovho účta musí odmietnuť celý pár: {resp}"
    );
    assert_eq!(resp["code"].as_str(), Some("statement_locked"), "kód: {resp}");

    // **ani jedna noha nie je v koši** — napoly zmazaný pár neexistuje
    assert_eq!(
        leg_trashed(&shared, &book_a, &tx_from),
        None,
        "cielená noha nesmie ostať v koši (rez 2 tu nechával Some(\"2026-03-10\"))"
    );
    assert_eq!(leg_trashed(&shared, &book_a, &tx_to), None, "partnerova noha živá");
    let rows = link_rows(&shared);
    assert_eq!(rows.len(), 2, "väzbový pár stojí (D-09)");
    assert!(
        rows.iter().all(|r| r.4.is_none()),
        "väzby nesmú byť v koši: {rows:?}"
    );

    // žiadne peniaze z ničoho: zostatky presne ako pred dopytom
    assert_eq!(balance_minor(&app, &book_a, &tok_a, &acc_a).await, -2500);
    assert_eq!(balance_minor(&app, &book_a, &tok_a, &acc_b).await, 2500);

    // D-37: odmietnutie je nedieravé — zrolovaný append zanechal log bez
    // zmeny (rez 2 sem pripojil prvú operáciu, kým druhá zlyhala)
    assert_eq!(
        log_len(&shared, &ch_a),
        log_pred,
        "zamietnutý pár nesmie v logu zanechať ani jeden záznam"
    );
}
