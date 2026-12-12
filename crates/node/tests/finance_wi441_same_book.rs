#![cfg(feature = "module-finance")]
//! **WI 441 (rez 1):** prevod medzi dvoma účtami **tej istej** knihy —
//! `txn_transfer` s `to_book_id` rovnakým ako kniha v ceste.
//!
//! Karta (AC 1, AC 3, AC 6) a mechanizmus, ktorý sa meria:
//! - **AC 1:** jedna logová operácia, **dva** riadky `fin_transaction` s
//!   **rôznymi** `tx_id` (kľúč je `(book_id, tx_id)` — dve rôzne UUID sa
//!   v jednej knihe nezrazia);
//! - **AC 3:** zostatok A klesne o odoslanú sumu, zostatok B stúpne o
//!   prijatú; pri rovnakej mene sú čísla zhodné (minor jednotky, D-35);
//! - **AC 6:** kanál knihy neobsahuje tú istú operáciu dvakrát — počet
//!   záznamov `FinOp` s danou `op_id` v kanáli je **pinovaný na 1**.
//!   (`submit_transfer` pred WI 441 appendoval tú istú `fin.op` do
//!   zdrojového aj cieľového kanála; pri jednej knihe sú kanály totožné a
//!   druhý append sa **preskakuje** — inak by log klamal o počte
//!   operácií a rebuild by dostal operáciu dvakrát.)
//!
//! **Nie je to mechanizmus importu:** `txn_transfer` (operácia, WI 90) a
//! dvojica `txn_create` + `transfer_link` (importy, WI 263) sú dva rôzne
//! mechanizmy. Tento súbor merá **výhradne** `txn_transfer`. Väzbové
//! riadky v `fin_transfer_link` píše `txn_transfer` od WI 443 tou istou
//! write-cestou (`transfer_link::apply_link_leg`) — test 1 overuje, že
//! obe nohy majú živú väzbu.
//!
//! Flaky pasca (karta): id vznikajú `uuid_v4()`. Testy neporovnávajú
//! `Vec` proti DB v poradí bez triedenia — `link_rows` sú zoradené na oboch
//! stranách a nohy sa hľadajú podľa `tx_id` z odpovede.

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

// --- helpery (zhodné s `finance_wi90_transfer.rs`, WS časť netreba) --------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi441-test-media")),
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

/// Bežná transakcia (`txn_create`) — nie prevod; dashboard ju počíta.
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

// --- čítanie projekcie a logov ---------------------------------------------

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

/// Počet záznamov logu kanála.
fn log_len(shared: &SharedStore, ch: &ChannelId) -> usize {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.channel_log(ch).unwrap().len()
}

/// **AC 6 — pinované počítadlo:** koľkokrát stojí operácia s `op_id` v
/// kanáli. raw obálka nesie `fin.op` reťazec doslova; očakávame **1**.
/// (Pred WI 441 tu cross-book cesta appendovala dvakrát — pri jednej
/// knihe by to bola tá istá `fin.op` v tom istom logu dvakrát.)
fn log_op_count(shared: &SharedStore, ch: &ChannelId, op_id: &str) -> usize {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.channel_log(ch)
        .unwrap()
        .iter()
        .filter(|(_, _, raw)| String::from_utf8_lossy(raw).contains(op_id))
        .count()
}

fn checksum(shared: &SharedStore, book_id: &str) -> String {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    finance::book_checksum(s.read_conn(), book_id).unwrap()
}

fn rebuild(shared: &SharedStore, book_id: &str) {
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    finance::rebuild_projection(&mut s, book_id).unwrap();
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

/// Zostatok účtu cez `GET …/accounts/{a}/balance` (vypočítaný z logu,
/// D-35: nie stĺpec) ako i64 minor jednotiek.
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

/// `totals[]` z dashboardu za mesiac — celá príjemová skupina ako JSON,
/// aby sa dal porovnať **celý** náhľad pred a po prevode.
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
// 1) AC 1: jedna operácia, dva riadky s rôznymi tx_id, väzba oboch nôh
// ---------------------------------------------------------------------------

/// **AC 1 + väzba (WI 443):** prevod 25.00 medzi dvoma účtami tej istej
/// knihy vytvorí **jednu** logovú operáciu a **dva** riadky
/// `fin_transaction` s **rôznymi** `tx_id`; oba riadky majú živú väzbu v
/// `fin_transfer_link` (pár pod tým istým `link_id`, `other_tx_id` sa
/// kríži). Dôkaz D-35: rebuild z toho istého logu dá tú istú projekciu —
/// pri jednej knihe ju rebuilduje **jeden** záznam (oba účty stoja v
/// tejto DB, `apply_txn_transfer` píše obe nohy).
#[tokio::test]
async fn prevod_v_ramci_knihy_vytvori_dve_nohy_s_roznymi_tx_id() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_a, ch_a, _owner, tok_a, _seed) = book(&app, &shared, "WI441-nohy").await;
    let acc_a = account(&app, &book_a, &tok_a, "Účet A", "EUR").await;
    let acc_b = account(&app, &book_a, &tok_a, "Účet B", "EUR").await;

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(&tok_a),
        Some(transfer_body(&acc_a, &book_a, &acc_b, "2026-03-10", "25.00")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prevod v rámci knihy: {resp}");
    let op_id = resp["op_id"].as_str().expect("op_id").to_string();
    let tx_from = resp["tx_id_from"].as_str().expect("tx_id_from").to_string();
    let tx_to = resp["tx_id_to"].as_str().expect("tx_id_to").to_string();
    assert_ne!(tx_from, tx_to, "dve nohy musia mať rôzne tx_id (AC 1): {resp}");

    // **AC 1:** dva riadky projekcie, oporné znamienko (D-35).
    assert_eq!(leg_count(&shared, &book_a), 2, "dva riadky fin_transaction");
    assert_eq!(leg_amount(&shared, &book_a, &tx_from), -2500, "noha A: 25.00 von");
    assert_eq!(leg_amount(&shared, &book_a, &tx_to), 2500, "noha B: 25.00 dnu");

    // **AC 6 pinovaná aj tu:** tá istá `FinOp` stojí v kanáli práve raz.
    assert_eq!(
        log_op_count(&shared, &ch_a, &op_id),
        1,
        "kanál knihy nesmie obsahovať tú istú operáciu dvakrát"
    );

    // **WI 443:** živá väzba oboch nôh — dva riadky páru pod knihou nohy,
    // ten istý `link_id`, `other_tx_id` kríži nohy, `trashed_on` NULL.
    let rows = link_rows(&shared);
    assert_eq!(rows.len(), 2, "väzbové riadky práve dva: {rows:?}");
    let link = rows[0].2.clone();
    assert_eq!(rows[1].2, link, "pár zdieľa link_id: {rows:?}");
    let mut want = vec![
        (book_a.clone(), tx_from.clone(), link.clone(), tx_to.clone(), None),
        (book_a.clone(), tx_to.clone(), link.clone(), tx_from.clone(), None),
    ];
    want.sort();
    // `rows` prichádzajú zoradené (`ORDER BY book_id, tx_id`), `want`
    // triedíme tiež — poradie uuid nesmie nikdy rozhodovať (pasca z karty).
    assert_eq!(rows, want, "živá väzba oboch nôh (other_tx_id kríži): {rows:?}");

    // **D-35 (rebuild = recompute):** rebuild číta kanál raz a píše obe
    // nohy z jedného záznamu — kontrolný súčet sa nesmie zmeniť.
    let before = checksum(&shared, &book_a);
    rebuild(&shared, &book_a);
    assert_eq!(checksum(&shared, &book_a), before, "rebuild z jedného záznamu sedí (D-35)");
    assert_eq!(leg_count(&shared, &book_a), 2, "po rebuildu stále dve nohy");
    assert_eq!(link_rows(&shared).len(), 2, "po rebuildu stále dve väzby");
}

// ---------------------------------------------------------------------------
// 2) AC 3 (+ kontrola AC 2): zostatok A −S, B +S; dashboard sa nemení
// ---------------------------------------------------------------------------

/// **AC 3:** zostatok A klesne o odoslanú sumu, zostatok B stúpne o
/// prijatú; pri rovnakej mene sú čísla zhodné (2500 minor na oboch
/// stranách). **AC 2 len overujeme** (vylúčenie nohy robí WI 443,
/// `transfer_link::EXCLUDE_LIVE_TRANSFER_LEGS`): dashboard
/// `income_minor`/`expense_minor`/`tx_count` sa prevodom **nezmenia**.
#[tokio::test]
async fn prevod_v_ramci_knihy_posune_zostatky_a_nemeni_pocet_pohybov() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_a, _ch_a, _owner, tok_a, _seed) = book(&app, &shared, "WI441-zostatky").await;
    let acc_a = account(&app, &book_a, &tok_a, "Účet A", "EUR").await;
    let acc_b = account(&app, &book_a, &tok_a, "Účet B", "EUR").await;

    // Bežné pohyby, aby dashboardové čísla neboli nuly a `tx_count` mal
    // čo počítať: príjem +1500, výdavok −200 (vzor `finance_wi64_dashboard`).
    txn(&app, &book_a, &tok_a, &acc_a, "2026-11-05", "1500.00", "výplata").await;
    txn(&app, &book_a, &tok_a, &acc_a, "2026-11-10", "-200.00", "nájom").await;

    let dash_before = totals(&app, &book_a, &tok_a, "2026-11").await;
    assert_eq!(dash_before[0]["income_minor"], json!("150000"), "pred: {dash_before}");
    assert_eq!(dash_before[0]["expense_minor"], json!("-20000"), "pred: {dash_before}");
    assert_eq!(dash_before[0]["tx_count"], json!(2), "pred: {dash_before}");

    let bal_a_before = balance_minor(&app, &book_a, &tok_a, &acc_a).await;
    let bal_b_before = balance_minor(&app, &book_a, &tok_a, &acc_b).await;
    assert_eq!(bal_a_before, 130000, "A pred prevodom: +1500 −200");
    assert_eq!(bal_b_before, 0, "B pred prevodom: nula");

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(&tok_a),
        Some(transfer_body(&acc_a, &book_a, &acc_b, "2026-11-07", "25.00")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prevod: {resp}");

    // **AC 3:** A −2500, B +2500 — rovnaká mena, zhodné čísla (D-35).
    assert_eq!(
        balance_minor(&app, &book_a, &tok_a, &acc_a).await,
        bal_a_before - 2500,
        "zostatok A klesne o odoslanú sumu"
    );
    assert_eq!(
        balance_minor(&app, &book_a, &tok_a, &acc_b).await,
        bal_b_before + 2500,
        "zostatok B stúpne o prijatú sumu"
    );

    // **AC 2 (len kontrola, neimplementujeme):** nohy s živou väzbou sa
    // do agregátov nepočítajú — náhľad mesiaca je pred a po prevode
    // **identický** (príjem, výdavok aj `tx_count`).
    let dash_after = totals(&app, &book_a, &tok_a, "2026-11").await;
    assert_eq!(
        dash_after, dash_before,
        "dashboard sa prevodom v rámci knihy nesmie zmeniť (WI 443 predikát)"
    );
}

// ---------------------------------------------------------------------------
// 3) AC 6: kanál nesmie obsahovať tú istú operáciu dvakrát
// ---------------------------------------------------------------------------

/// **AC 6 — pinované počtom záznamov:** po prevode v rámci jednej knihy
/// pribudne v kanáli **práve jeden** záznam a operácia s danou `op_id` v
/// ňom stojí **práve raz**. (Cross-book cesta appenduje do dvoch kanálov
/// — to je v poriadku, každý kanál ju vidí raz. Chyba by bola appendnúť
/// druhýkrát do toho istého kanála: `submit_transfer` to od WI 441
/// preskakuje, keď sa kanály zhodujú.)
///
/// Ack pravdivosť: `to_seq` je pri jednej knihe poradie **tej istej**
/// položky v tom istom kanáli, teda `seq == to_seq` — nie klam o druhom
/// appende.
#[tokio::test]
async fn kanal_knihy_nesmie_obsahovat_tu_istu_operaciu_dvakrat() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_a, ch_a, _owner, tok_a, _seed) = book(&app, &shared, "WI441-kanal").await;
    let acc_a = account(&app, &book_a, &tok_a, "Účet A", "EUR").await;
    let acc_b = account(&app, &book_a, &tok_a, "Účet B", "EUR").await;

    let before = log_len(&shared, &ch_a);

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_a}/transfers"),
        Some(&tok_a),
        Some(transfer_body(&acc_a, &book_a, &acc_b, "2026-03-10", "25.00")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prevod: {resp}");
    let op_id = resp["op_id"].as_str().expect("op_id").to_string();

    // Kanál pribudol o **jeden** záznam — nie o dva.
    assert_eq!(log_len(&shared, &ch_a), before + 1, "kanál: práve jeden nový záznam");
    // **AC 6:** počet záznamov `FinOp` s tou istou `op_id` v kanáli == 1.
    assert_eq!(
        log_op_count(&shared, &ch_a, &op_id),
        1,
        "tá istá operácia nesmie stáť v kanáli dvakrát"
    );

    // Ack hovorí pravdu: pri jednom kanáli je `to_seq` poradie tej istej
    // položky, teda sa rovná `seq`.
    assert_eq!(
        resp["seq"], resp["to_seq"],
        "to_seq musí pravdivo ukazovať na tú istú položku v tom istom kanáli: {resp}"
    );
}
