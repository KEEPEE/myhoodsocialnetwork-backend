#![cfg(feature = "module-finance")]
//! **WI 281 (F20.6 nadväznosť):** upomienky musia počítať skutočný súčet
//! uhradeného z `fin_payment_link` — dovtedy bol v `overdue_invoices`
//! **hardcodovaný `paid_sum = 0`**, lebo pri vzniku WI 274 nebola V20 na
//! maine. Následok bol dvojitý: čiastočne uhradená faktúra sa hlásila ako
//! nehradená (text upomienky pisoval zlú sumu) a plne uhradená sa stále
//! upomínala ako dlh. Medzitým `payment_pairing::derive_pairing_status`
//! už správne derivuje status — main teda držal **dve odpovede na tú istú
//! otázku** (D-37: druhé pravidlo). Tento rez ich zjednotí: súčet ide cez
//! `sum_paid_minor` (i128 akumulácia, hlasný `pairing_amount_overflow`,
//! D-35) a status cez zdieľanú `derive_pairing_status`.
//!
//! Stráže tohto súboru (mená **verbatim** zo karty; posledné dve slová
//! karty `wi281_unlinked_leg_sa nepocita` obsahujú medzeru, čo nie je
//! platný identifikátor — použité je `wi281_unlinked_leg_sa_nepocita`):
//! `wi281_ciastocna_uhrada_znizi_sumu_upomienky`,
//! `wi281_uplna_uhrada_upomienku_vynecha` (hlavná oprava: plne uhradená
//! faktúra v zozname **nie je**),
//! `wi281_jedna_platba_na_viacer_faktur_upomienka_zohlada_vsetky`,
//! `wi281_unlinked_leg_sa_nepocita`,
//! `wi281_ziadna_nova_migracia_a_ziadny_bump`,
//! `wi281_status_sa_derivuje_nie_uklada`.
//!
//! **Piny namerané na `origin/main` (`61eeb5963`, tip pred týmto rezom):**
//! `FIN_SCHEMA_VERSION` = **20**, `FIN_PROJECTION_VERSION` = **15**,
//! `OP_TYPES` = **[&str; 47]**. WI 281 nesmie pridať migráciu, bump ani
//! op typ — `fin_payment_link` existuje od `MIGRATION_V20` (WI 276,
//! #3365). Piny sú **spodnou hranicou** (N1, learned the hard way —
//! zdôvodnenie v `finance_wi274_reminders::wi274_ziadna_nova_migracia`):
//! tvrdenie je „WI 281 nepridal migráciu/bump“, nie „rebríček má 20“.
//!
//! V guard testoch nie je `or_else` ani `unwrap_or` (WI 235: `or_else`
//! prehltol chybu a test klamal). Peniaze: i64 minor units, akumulácia
//! v i128, nikdy `f64` (D-35). Status je **derivovaný, nikdy uložený**
//! (rozhodnutie M2 vo WI 262).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::modules::Module;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance::payment_pairing::{self, PairingStatus};
use node::modules::finance::reminders::{self, build_reminder, OverdueInvoice};
use node::modules::finance::{FIN_PROJECTION_VERSION, FIN_SCHEMA_VERSION};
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
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi281-test-media")),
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
    let mut s = shared.lock().unwrap();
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

/// Deterministické semeno z názvu — inak si dve knihy založia ten istý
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
    assert_eq!(status, StatusCode::CREATED, "kniha sa má vytvoriť: {resp}");
    (
        resp["book"]["book_id"].as_str().unwrap().to_string(),
        token,
    )
}

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap();
    match s.read_conn().query_row(sql, p, |r| r.get(0)) {
        Ok(v) => v,
        Err(e) => panic!("dotaz {sql}: {e}"),
    }
}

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

async fn make_payee(app: &axum::Router, token: &str, book_id: &str, name: &str) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/payees"),
        Some(token),
        Some(json!({"name": name})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "príjemca {name}: {body}");
    body["payee_id"].as_str().unwrap().to_string()
}

/// Príjem (income) — kladná suma; `issued` faktúra patrí príjmu (#3362).
async fn make_income_tx(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    account_id: &str,
    amount: &str,
) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(token),
        Some(json!({"account_id": account_id, "date": "2026-01-10", "amount": amount})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "transakcia {amount}: {body}");
    body["tx_id"].as_str().unwrap().to_string()
}

/// Faktúra `issued` s pevnou sumou; jedna položka drží účetnú invariantu
/// (`subtotal == amount_minor`, WI 262). Splatnosť `2026-02-15` — testy
/// merajú omeškanie k `2026-03-20` (33 dní, nad prahom 7, kôš `31-60`).
async fn make_invoice(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    payee_id: &str,
    number: &str,
    amount_minor: i64,
) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/invoices"),
        Some(token),
        Some(json!({
            "kind": "issued",
            "number": number,
            "date": "2026-01-05",
            "due_date": "2026-02-15",
            "counterparty_id": payee_id,
            "amount_minor": amount_minor,
            "currency": "EUR",
            "items": [
                {"seq": 1, "description": "polozka", "qty_x1000": 1_000, "unit_price_minor": amount_minor},
            ],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "faktúra {number}: {body}");
    body["invoice_id"].as_str().unwrap().to_string()
}

fn links_url(book_id: &str) -> String {
    format!("/m/finance/books/{book_id}/payment-links")
}

async fn create_link(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    tx_id: &str,
    invoice_id: &str,
    amount_minor: i64,
) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        &links_url(book_id),
        Some(token),
        Some(json!({
            "tx_id": tx_id,
            "invoice_id": invoice_id,
            "amount_minor": amount_minor,
            "currency": "EUR",
        })),
    )
    .await
}

/// Nohy vytvárame **cez write path** (REST), nie priamým INSERT: testuje
/// sa rovnaká cesta, akou nohy vznikajú v produkcii — brána súčtov, PK
/// dvojice, deterministický `link_id` (WI 276).
async fn pay(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    tx_id: &str,
    invoice_id: &str,
    amount_minor: i64,
) -> String {
    let (status, resp) = create_link(app, token, book_id, tx_id, invoice_id, amount_minor).await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "noha {amount_minor} (tx {tx_id} → faktúra {invoice_id}): {resp}"
    );
    resp["payment_link"]["link_id"].as_str().unwrap().to_string()
}

/// Súčet **živých** nôh faktúry — rovnaký dotaz, aký má oprava v kóde.
fn live_paid(shared: &SharedStore, book_id: &str, invoice_id: &str) -> i64 {
    q_i64(
        shared,
        "SELECT COALESCE(SUM(amount_minor),0) FROM fin_payment_link \
         WHERE book_id = ?1 AND invoice_id = ?2 AND trashed_on IS NULL",
        &[&book_id, &invoice_id],
    )
}

/// Čítanie detekcie cez **rovnakú funkciu** ako produkčná cesta.
fn overdue(shared: &SharedStore, book_id: &str, today: &str, threshold: i64) -> Vec<OverdueInvoice> {
    let s = shared.lock().unwrap();
    match reminders::overdue_invoices(s.read_conn(), book_id, today, threshold) {
        Ok(v) => v,
        Err(e) => panic!("dotaz na upomienky zlyhal: {e}"),
    }
}

const TODAY: &str = "2026-03-20";
const THRESHOLD: i64 = 7;

// --- 1) čiastočná úhrada: text píše zostatok, faktúra zostáva ---------------

/// **Čiastočná úhrada znižuje sumu upomienky.** Noha 40 000 z faktúry
/// 100 000: faktúra je stále v zozname (`PartiallyPaid` prepustená je —
/// zvyšok po lehote sa dohaduje), ale `paid_minor` je skutočný súčet
/// živých nôh a text píše **zostatok 60 000**, nie hrubých 100 000.
/// Pred WI 281 bol `paid_sum` hardcodovaná nula a text žiadal celých
/// 100 000 — peniaze, ktoré kniha už dostala.
#[tokio::test]
async fn wi281_ciastocna_uhrada_znizi_sumu_upomienky() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi281-ciast").await;
    let acct = make_account(&app, &token, &book_id, "banka").await;
    let payee = make_payee(&app, &token, &book_id, "odberatel").await;
    let inv = make_invoice(&app, &token, &book_id, &payee, "FA-281-C1", 100_000).await;
    let tx = make_income_tx(&app, &token, &book_id, &acct, "1000.00").await;
    pay(&app, &token, &book_id, &tx, &inv, 40_000).await;

    assert_eq!(
        live_paid(&shared, &book_id, &inv),
        40_000,
        "živá noha 40 000 je v projekcii"
    );

    let found = overdue(&shared, &book_id, TODAY, THRESHOLD);
    assert_eq!(
        found.len(),
        1,
        "čiastočne uhradená pohľadávka zostáva v zozname: {found:?}"
    );
    assert_eq!(found[0].number, "FA-281-C1");
    assert_eq!(found[0].amount_minor, 100_000, "hrubá suma ostáva dokladom");
    assert_eq!(
        found[0].paid_minor, 40_000,
        "paid_minor je skutočný súčet živých nôh (WI 281), nie nula"
    );
    assert_eq!(
        found[0].remaining_minor, 60_000,
        "zostatok = total − paid (i128 aritmetika, D-35)"
    );
    assert_eq!(
        found[0].status,
        PairingStatus::PartiallyPaid,
        "status derivuje zdieľaná derive_pairing_status — nie druhé pravidlo"
    );
    assert_eq!(found[0].days_overdue, 33);
    assert_eq!(found[0].bucket, "31-60");

    let msg = build_reminder(
        &found[0].number,
        found[0].remaining_minor,
        &found[0].currency,
        found[0].days_overdue,
    )
    .expect("text upomienky");
    assert!(
        msg.text.contains("60000"),
        "text píše zostatok 60000 minor units: {}",
        msg.text
    );
    assert!(
        !msg.text.contains("100000"),
        "text nesmie žiadať hrubú sumu 100000 — 40000 už bolo uhradených: {}",
        msg.text
    );
}

// --- 2) plná úhrada: upomienka vôbec (hlavná oprava) ------------------------

/// **Plná úhrada upomienku vynechá.** Faktúra uhradená celou sumou živou
/// nohou derivuje `Paid` a filter `status != Paid` ju **musí** vynechať —
/// pred WI 281 bola `paid_sum` nula a plne uhradená faktúra sa upomínala
/// ako dlh. Kontrolná neuhradená faktúra v zozname zostáva.
#[tokio::test]
async fn wi281_uplna_uhrada_upomienku_vynecha() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi281-uplna").await;
    let acct = make_account(&app, &token, &book_id, "banka").await;
    let payee = make_payee(&app, &token, &book_id, "odberatel").await;
    let inv_paid = make_invoice(&app, &token, &book_id, &payee, "FA-281-U1", 100_000).await;
    let inv_open = make_invoice(&app, &token, &book_id, &payee, "FA-281-U2", 100_000).await;
    let tx = make_income_tx(&app, &token, &book_id, &acct, "1000.00").await;
    pay(&app, &token, &book_id, &tx, &inv_paid, 100_000).await;

    assert_eq!(
        live_paid(&shared, &book_id, &inv_paid),
        100_000,
        "plná úhrada je v projekcii"
    );
    // ten istý odvod, akým filtruje produkčná cesta — jeden zdroj pravdy
    assert_eq!(
        payment_pairing::derive_pairing_status(100_000, 100_000, Some("2026-02-15"), TODAY),
        PairingStatus::Paid,
        "derivácia povedie Paid, filter musí vynechať"
    );

    let found = overdue(&shared, &book_id, TODAY, THRESHOLD);
    let numbers: Vec<&str> = found.iter().map(|o| o.number.as_str()).collect();
    assert_eq!(
        numbers,
        vec!["FA-281-U2"],
        "plne uhradená FA-281-U1 sa nesmie upomínať ako dlh: {numbers:?}"
    );
    assert_eq!(found[0].invoice_id, inv_open, "v zozname je kontrolná faktúra");
    assert_eq!(found[0].paid_minor, 0, "kontrolná faktúra nemá nohy");
    assert_eq!(found[0].remaining_minor, 100_000);
    assert_eq!(found[0].status, PairingStatus::Overdue);
}

// --- 3) jedna platba, viac faktúr: každá faktúra len svoju nohu -------------

/// **Jedna platba viazaná na viac faktúr: súčet každej faktúry počíta
/// len jej vlastnú nohu.** Platba 150 000 má nohy 60 000 (FA-281-M1) a
/// 90 000 (FA-281-M2). M1 musí mať `paid_minor` 60 000 (nie 150 000) a
/// M2 90 000 — súčet sa viaže na `invoice_id`, nie na `tx_id`.
#[tokio::test]
async fn wi281_jedna_platba_na_viacer_faktur_upomienka_zohlada_vsetky() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi281-viac").await;
    let acct = make_account(&app, &token, &book_id, "banka").await;
    let payee = make_payee(&app, &token, &book_id, "odberatel").await;
    let inv1 = make_invoice(&app, &token, &book_id, &payee, "FA-281-M1", 100_000).await;
    let inv2 = make_invoice(&app, &token, &book_id, &payee, "FA-281-M2", 100_000).await;
    let tx = make_income_tx(&app, &token, &book_id, &acct, "1500.00").await;
    pay(&app, &token, &book_id, &tx, &inv1, 60_000).await;
    pay(&app, &token, &book_id, &tx, &inv2, 90_000).await;

    let found = overdue(&shared, &book_id, TODAY, THRESHOLD);
    assert_eq!(found.len(), 2, "obe pohľadávky sú len čiastočne uhradené: {found:?}");
    let m1 = found
        .iter()
        .find(|o| o.number == "FA-281-M1")
        .expect("FA-281-M1 v zozname");
    let m2 = found
        .iter()
        .find(|o| o.number == "FA-281-M2")
        .expect("FA-281-M2 v zozname");
    assert_eq!(
        m1.paid_minor, 60_000,
        "súčet M1 počíta len nohu M1 — nie celú platbu 150 000"
    );
    assert_eq!(m1.remaining_minor, 40_000);
    assert_eq!(m2.paid_minor, 90_000, "súčet M2 počíta len nohu M2");
    assert_eq!(m2.remaining_minor, 10_000);
    assert_eq!(m1.status, PairingStatus::PartiallyPaid);
    assert_eq!(m2.status, PairingStatus::PartiallyPaid);
}

// --- 4) unlink: noha v koši sa nepočíta, dlh je znova v plnej výške ---------

/// **Unlinked leg sa nepočíta.** Po unlinku sadá `trashed_on` na všetky
/// riadky `link_id` naraz (D-09: kôš je stav, nie hard DELETE) a súčet
/// hľadá len živé nohy — faktúra je znova upomienkovaná **v plnej výške**.
#[tokio::test]
async fn wi281_unlinked_leg_sa_nepocita() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi281-unlink").await;
    let acct = make_account(&app, &token, &book_id, "banka").await;
    let payee = make_payee(&app, &token, &book_id, "odberatel").await;
    let inv = make_invoice(&app, &token, &book_id, &payee, "FA-281-L1", 100_000).await;
    let tx = make_income_tx(&app, &token, &book_id, &acct, "1000.00").await;
    let link_id = pay(&app, &token, &book_id, &tx, &inv, 100_000).await;

    // plne uhradená: vôbec nie je v zozname (hlavná oprava, test 2)
    assert!(
        overdue(&shared, &book_id, TODAY, THRESHOLD).is_empty(),
        "plne uhradená faktúra sa pred unlinkom neupomína"
    );

    let (status, resp) = call(
        &app,
        Method::DELETE,
        &format!("{}/{}", links_url(&book_id), link_id),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "unlink: {resp}");

    // D-09: riadok zostáva, kôš na ňom sadá; živá noha už nie je
    let live = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_payment_link WHERE book_id = ?1 AND link_id = ?2 AND trashed_on IS NULL",
        &[&book_id, &link_id],
    );
    assert_eq!(live, 0, "po unlinku nie sú živé nohy");
    let rows = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_payment_link WHERE book_id = ?1 AND link_id = ?2",
        &[&book_id, &link_id],
    );
    assert_eq!(rows, 1, "riadok zostáva v projekcii (kôš je stav, nie absencia)");
    assert_eq!(
        live_paid(&shared, &book_id, &inv),
        0,
        "súčet hľadá len živé nohy (trashed_on IS NULL)"
    );

    let found = overdue(&shared, &book_id, TODAY, THRESHOLD);
    assert_eq!(
        found.len(),
        1,
        "po unlinku je faktúra znova dlhom v plnej výške: {found:?}"
    );
    assert_eq!(found[0].number, "FA-281-L1");
    assert_eq!(found[0].paid_minor, 0, "noha v koši sa nepočíta");
    assert_eq!(found[0].remaining_minor, 100_000, "dlh je znova celých 100 000");
    assert_eq!(found[0].status, PairingStatus::Overdue);

    let msg = build_reminder(
        &found[0].number,
        found[0].remaining_minor,
        &found[0].currency,
        found[0].days_overdue,
    )
    .expect("text upomienky");
    assert!(
        msg.text.contains("100000"),
        "text po unlinku píše plných 100000: {}",
        msg.text
    );
}

// --- 5) zápor migrácie: piny + zdrojové stráže ------------------------------

/// **Namerané na `origin/main` (`61eeb5963`, tip pred týmto rezom):**
/// `FIN_SCHEMA_VERSION` = 20, `FIN_PROJECTION_VERSION` = 15,
/// `OP_TYPES` = 47. WI 281 **nepridáva migráciu, nebumpuje verzie a
/// nepridáva op typ** — `fin_payment_link` existuje od `MIGRATION_V20`
/// (WI 276, #3365) a čítanie nôh je read-only zmena dotazu. Piny sú
/// **spodnou hranicou** (N1): tvrdenie je „WI 281 nepridal migráciu/bump“,
/// nie „rebríček má 20“ — presný pin by sa lámal pri každom cudzom
/// merge (zdôvodnenie `wi274_ziadna_nova_migracia`). Ladder bez dier
/// (D-62) a zdrojová stráž, že `reminders.rs` neobsahuje migračnú
/// konštantu ani `CREATE TABLE` mimo `//!` riadkov.
#[test]
fn wi281_ziadna_nova_migracia_a_ziadny_bump() {
    // Compile-time stráže: spodná hranica = „tento rez nebumpoval“.
    const _: () = assert!(
        FIN_SCHEMA_VERSION >= 20,
        "FIN_SCHEMA_VERSION nesmie klesnúť pod 20 (V20 fin_payment_link, WI 276 #3365); \
         WI 281 nepridal migráciu — rásť môže len cudzia migrácia"
    );
    const _: () = assert!(
        FIN_PROJECTION_VERSION >= 15,
        "FIN_PROJECTION_VERSION nesmie klesnúť pod 15; WI 281 nemení definíciu súčtu \
         feedu — len čítanie existujúcej tabuľe"
    );

    // OP_TYPES je súkromná konštanta otca — dĺžku strážime zo zdroja
    // (precedens `finance_wi274_reminders::wi274_ziadna_nova_migracia`).
    let src = include_str!("../src/modules/finance.rs");
    let after = src
        .split("const OP_TYPES: [&str; ")
        .nth(1)
        .expect("deklarácia `const OP_TYPES: [&str; N]` musí existovať");
    let declared: usize = after
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .parse()
        .expect("dĺžka poľa je číslo");
    assert!(
        declared >= 47,
        "OP_TYPES nesmie klesnúť pod 47 (namerano na `61eeb5963`); WI 281 nepridal op typ \
         — upomienky sú read-only; rásť môže len cudzí rez s vlastnými operáciami"
    );
    let block = after
        .split_once("= [")
        .expect("inicializátor OP_TYPES")
        .1
        .split(']')
        .next()
        .expect("blok OP_TYPES");
    let entries = block.split('"').skip(1).step_by(2).count();
    assert_eq!(
        entries, declared,
        "deklarácia `OP_TYPES: [&str; N]` a skutočný počet položiek v bloku sa nezhodujú"
    );

    // ladder bez dier: migrácie sú presne 1..=FIN_SCHEMA_VERSION (D-62)
    let versions: Vec<i64> = node::modules::finance::FINANCE
        .migrations()
        .iter()
        .map(|m| m.version)
        .collect();
    let expected: Vec<i64> = (1..=FIN_SCHEMA_VERSION).collect();
    assert_eq!(
        versions, expected,
        "ladder musí byť súvislý 1..={FIN_SCHEMA_VERSION} bez dier (D-62)"
    );
    assert_eq!(
        node::modules::finance::FINANCE.version(),
        FIN_SCHEMA_VERSION,
        "verzia modulu sa musí rovnať FIN_SCHEMA_VERSION"
    );

    // reminders.rs: žiadna migračná konštanta, žiadny vykonávateľný DDL
    let dom = include_str!("../src/modules/finance/reminders.rs");
    assert!(
        !dom.contains("const MIGRATION_V"),
        "WI 281 nesmie obsahovať migračnú konštantu — fin_payment_link existuje \
         od MIGRATION_V20 (WI 276), tento rez len číta"
    );
    for line in dom.lines() {
        if line.contains("CREATE TABLE") {
            assert!(
                line.trim_start().starts_with("//!"),
                "CREATE TABLE mimo doc komentára je nová schéma: {line}"
            );
        }
    }
}

// --- 6) status sa derivuje, neukladá ----------------------------------------

/// **Status sa derivuje, neukladá.** `fin_invoice` nesmie mať stĺpec
/// `status` (rozhodnutie M2 vo WI 262: status je derivácia, uložený
/// stĺpec by bol druhá kópia tej istej skutočnosti) a cesta upomienok
/// **musí volať** zdieľanú `derive_pairing_status` + `sum_paid_minor`
/// z `payment_pairing` — nesmie si stavať druhý vzorec. Zdrojová stráž
/// cez `include_str!` (preferovaný spôsob, precedens WI 274).
#[tokio::test]
async fn wi281_status_sa_derivuje_nie_uklada() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_book_id, _token) = book(&app, &shared, "wi281-derivacia").await;

    // žiadny stĺpec `status` v `fin_invoice` — PRAGMA, nie dôvera v DDL
    let cols: Vec<String> = {
        let s = shared.lock().unwrap();
        let mut stmt = s
            .read_conn()
            .prepare("SELECT name FROM pragma_table_info('fin_invoice')")
            .unwrap();
        stmt.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    assert!(
        !cols.iter().any(|c| c == "status"),
        "fin_invoice nesmie mať stĺpec status (derivovaný, M2 vo WI 262): {cols:?}"
    );

    // reminders.rs VOLÁ zdieľanú deriváciu aj sčítanie — neduplikuje pravidlo
    let dom = include_str!("../src/modules/finance/reminders.rs");
    assert!(
        dom.contains("derive_pairing_status("),
        "reminders.rs musí VOLAŤ derive_pairing_status z payment_pairing (D-37)"
    );
    assert!(
        dom.contains("sum_paid_minor("),
        "reminders.rs musí VOLAŤ sum_paid_minor z payment_pairing (i128 akumulácia, D-35)"
    );
    // a nesmie si status sám skladať: jediná výkonná referencia na variant
    // PairingStatus je filter `== PairingStatus::Paid`
    for line in dom.lines() {
        let t = line.trim_start();
        if t.starts_with("//") {
            continue;
        }
        if line.contains("PairingStatus::") {
            assert!(
                line.contains("PairingStatus::Paid"),
                "reminders.rs nesmie konštruovať ani porovnávať iný variant statusu — \
                 derivuje payment_pairing, nie druhé pravidlo: {line}"
            );
        }
    }
}
