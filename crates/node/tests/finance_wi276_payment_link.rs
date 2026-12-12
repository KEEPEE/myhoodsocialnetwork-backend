#![cfg(feature = "module-finance")]
//! **WI 276 (F20.4 rez 2):** prepojenie faktúr s platbami — write path.
//! Migrácia **V20** na slote 20 (písomné OK M2 **#3365**, druhý manažér),
//! operácie `payment_link_create`/`payment_link_unlink`, REST
//! `GET|POST /m/finance/books/{b}/payment-links`, `DELETE …/{id}`.
//!
//! Karta (#3365): noha je **dvojica** (platba, faktúra) — PK
//! `(book_id, tx_id, invoice_id)`, nie `(book_id, tx_id)`: jedna platba
//! uhrádza viac faktúr, čiastočné úhrady pridávajú nohy. `link_id` je
//! deterministická derivácia **zoradeného páru** (D-35) — klient ho
//! nedefinuje. Súčtové invarianty (a) `SUM(legs of tx) <= |amount tx|` a
//! (b) `SUM(legs of invoice) <= amount invoice` nedokáže viazať DB `CHECK`
//! (sčítať cez iné riadky nevie) — stráži ich **výhradne brána** pred
//! zápisom, menovité kódy (D-64). Menová invarianta: noha = mena
//! transakcie = mena faktúry, **žiadny FX** v tomto reze. Unlink je kôš na
//! všetky živé riadky `link_id` naraz (D-09); PK drží slot navždy (#3243).
//!
//! Čo tento súbor dokazuje (mená testov sú **verbatim** zo karty):
//! - jedna platba uhradí viac faktúr (trojsĺpcový PK, nie dvoj);
//! - čiastočná úhrada z viacerých platieb sedí;
//! - overalokácia transakcie je 409 `payment_link_overallocates_transaction`;
//! - preplatenie faktúry je 409 `payment_link_overpays_invoice`;
//! - nulová/záporná magnitúda je 400 `payment_link_amount_positive`;
//! - mena nohy sa musí rovnať mene transakcie **aj** faktúry — 422
//!   `payment_link_currency_mismatch`;
//! - `link_id` je deterministický zo zoradeného páru;
//! - fail-closed: nečlen 404 `book_not_found` (čítanie aj zápis), člen bez
//!   manažérskej role 403 `not_manager`;
//! - ladder presne `1..=20` bez dier, `FIN_SCHEMA_VERSION == 20`, V20
//!   aplikovaná, tabuľka STRICT s 9 stĺpcami a parciálnymi indexmi;
//! - `FIN_PROJECTION_VERSION == 16`: feed, `COUNT_SQL` a `PURGE_SQL` sedia
//!   (checksum sa pridaním nohy zmení, počet nohy rastie, purge ju zmaže);
//! - purge a rebuild wipe nesmú ostatné tabuľky (ani iné knihy);
//! - unlink prepíše sumy (živé nohy = 0) a status sa **derivuje** z sumy,
//!   nie zo stĺpca.
//!
//! Vzor harnessu: `finance_wi267_expenses_write.rs` — pomôcky sú zámerne
//! identické. V guard testoch nie je `or_else` ani `unwrap_or` (WI 235).
//! Peniaze: i64 minor units (D-35), na drôte reťazec (D-68).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::modules::Module;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance;
use node::modules::finance::payment_pairing;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi267_expenses_write.rs`) --------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi276-test-media")),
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
        token,
        to_hex(&owner_id),
    )
}

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, p, |r| r.get(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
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

/// Faktúra `issued` s pevnou sumou v minor units. Položka je jedna,
/// `qty_x1000 = 1000` ⇒ subtotal = `amount_minor` — inak by účetná
/// invarianta faktúry (`subtotal == amount_minor`, WI 262) odmietla telo
/// skôr, než sa vôbec dostaneme k prepojeniu.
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
    amount_minor: Value,
    currency: &str,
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
            "currency": currency,
        })),
    )
    .await
}

// --- kontraktové fixtúry (D-69): copy pomôcok z `finance_f18c_accounts.rs` ---
//
// Každý integračný test je vlastný crate, preto sa pomôcky `kontraktove_fixtures_d69`
// nezdieľajú — kopírujú sa, rovnako ako si `finance_f18d_rest.rs` kopíruje svoje.
// Režim: bez `UPDATE_CONTRACTS=1` test **porovnáva** (tak beží v CI), s
// `UPDATE_CONTRACTS=1` fixtures prepíše (lokálne, pri zmene kontraktu).

fn contracts_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../contracts/finance")
        .canonicalize()
        .unwrap_or_else(|_| {
            // pri prvej generácii adresár ešte existuje, ale nech je istý
            let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/finance");
            std::fs::create_dir_all(&p).expect("create contracts/finance");
            p
        })
}

/// Normalizácia: nahradí nestále id/pečiatky za zástupné mená, aby sa fixture
/// dal diffovať. Nič iné nesiaha — mená kľúčov, TYPY a hodnoty zostávajú tak,
/// ako ich uzol poslal (D-68: `amount_minor` reťazec sa nesmie „normalizovať“).
fn normalize_json(v: &Value, ids: &[(&str, &str)]) -> Value {
    let s = serde_json::to_string_pretty(v).expect("serializacia");
    let mut s = s;
    for (real, alias) in ids {
        s = s.replace(real, alias);
    }
    serde_json::from_str(&s).expect("normalizovany json je platny")
}

fn write_or_compare(name: &str, got: &Value) {
    let path = contracts_dir().join(name);
    let want = serde_json::to_string_pretty(got).expect("pretty json") + "\n";
    if std::env::var("UPDATE_CONTRACTS").is_ok() {
        std::fs::write(&path, &want).expect("zapis fixture");
        return;
    }
    let old = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("chýba kontraktový fixture {} — spusti UPDATE_CONTRACTS=1", path.display()));
    assert_eq!(old, want, "kontrakt {} sa líši od fixtureu (ak je zmena zámer, prepíš fixtures a zosynchronizuj FE kópiu)", name);
}

// --- 1) trojsĺpcový PK: jedna platba, viac faktúr ---------------------------

/// **#3365:** noha je dvojica (platba, faktúra) — PK
/// `(book_id, tx_id, invoice_id)`. Dve nohy tej istej platby na rôzne
/// faktúry MUSIA sedieť vedľa seba; keby PK bol `(book_id, tx_id)`,
/// druhá vložka by bola 409 `payment_link_exists`.
#[tokio::test]
async fn wi276_jedna_platba_uhradi_viacer_faktur() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _hex) = book(&app, &shared, "wi276-multi").await;
    let acct = make_account(&app, &token, &book_id, "banka").await;
    let payee = make_payee(&app, &token, &book_id, "odberatel").await;
    let inv_a = make_invoice(&app, &token, &book_id, &payee, "FA-1", 60_000).await;
    let inv_b = make_invoice(&app, &token, &book_id, &payee, "FA-2", 40_000).await;
    let tx = make_income_tx(&app, &token, &book_id, &acct, "1000.00").await;

    let (s1, r1) = create_link(&app, &token, &book_id, &tx, &inv_a, json!(60_000), "EUR").await;
    assert_eq!(s1, StatusCode::CREATED, "noha A: {r1}");
    let (s2, r2) = create_link(&app, &token, &book_id, &tx, &inv_b, json!(40_000), "EUR").await;
    assert_eq!(
        s2,
        StatusCode::CREATED,
        "druhá noha tej istej platby musí sedieť — PK je trojica (#3365): {r2}"
    );

    let legs = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_payment_link WHERE book_id = ?1 AND tx_id = ?2",
        &[&book_id, &tx],
    );
    assert_eq!(legs, 2, "jedna platba, dve nohy");
    let distinct_invoices = q_i64(
        &shared,
        "SELECT COUNT(DISTINCT invoice_id) FROM fin_payment_link WHERE book_id = ?1 AND tx_id = ?2",
        &[&book_id, &tx],
    );
    assert_eq!(distinct_invoices, 2, "nohy mieria na rôzne faktúry");
    let distinct_links = q_i64(
        &shared,
        "SELECT COUNT(DISTINCT link_id) FROM fin_payment_link WHERE book_id = ?1 AND tx_id = ?2",
        &[&book_id, &tx],
    );
    assert_eq!(distinct_links, 2, "každá dvojica má vlastný link_id");
    // súčet nohy nesmie presiahnuť magnitúdu platby — 60k + 40k = 100k = |1000.00|
    let sum = q_i64(
        &shared,
        "SELECT SUM(amount_minor) FROM fin_payment_link WHERE book_id = ?1 AND tx_id = ?2",
        &[&book_id, &tx],
    );
    assert_eq!(sum, 100_000, "súčet nohy = magnitúda platby (presne na hranici je OK)");
}

// --- 2) čiastočná úhrada z viacerých platieb --------------------------------

/// Jedna faktúra, dve partial úhrady z dvoch platieb — PK drží obe nohy
/// (rôzny `tx_id`, rovnaký `invoice_id`) a súčet sedí pod stropom faktúry.
#[tokio::test]
async fn wi276_ciastocna_uhrada_viacer_nozmy_sedi() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _hex) = book(&app, &shared, "wi276-partial").await;
    let acct = make_account(&app, &token, &book_id, "banka").await;
    let payee = make_payee(&app, &token, &book_id, "odberatel").await;
    let inv = make_invoice(&app, &token, &book_id, &payee, "FA-9", 100_000).await;
    let tx1 = make_income_tx(&app, &token, &book_id, &acct, "400.00").await;
    let tx2 = make_income_tx(&app, &token, &book_id, &acct, "350.00").await;

    let (s1, r1) = create_link(&app, &token, &book_id, &tx1, &inv, json!(40_000), "EUR").await;
    assert_eq!(s1, StatusCode::CREATED, "noha 1: {r1}");
    let (s2, r2) = create_link(&app, &token, &book_id, &tx2, &inv, json!(35_000), "EUR").await;
    assert_eq!(s2, StatusCode::CREATED, "noha 2: {r2}");

    let sum = q_i64(
        &shared,
        "SELECT SUM(amount_minor) FROM fin_payment_link WHERE book_id = ?1 AND invoice_id = ?2",
        &[&book_id, &inv],
    );
    assert_eq!(sum, 75_000, "čiastočná úhrada: 40k + 35k");

    // list filteruje podľa faktúry a vráti obe nohy
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("{}?invoice_id={inv}", links_url(&book_id)),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "list: {body}");
    assert_eq!(body["count"], json!(2), "dve nohy faktúry: {body}");
    // peniaze na drôte sú reťazec (D-68); list radí (tx_id, invoice_id) a
    // tx_id je UUID → poradie nedefinujeme, porovnávame **množinu** sumiek
    let mut amounts: Vec<String> = body["payment_links"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["amount_minor"].as_str().unwrap().to_string())
        .collect();
    amounts.sort();
    assert_eq!(
        amounts,
        vec!["35000".to_string(), "40000".to_string()],
        "obe nohy, sumy ako reťazce (D-68): {body}"
    );
}

// --- 3) súčtová invarianta (a): magnitúda platby ----------------------------

/// `SUM(živé nohy tej istej platby) <= |amount transakcie|` — DB `CHECK`
/// nevie sčítať cez iné riadky, preto rozhoduje **brána** a hlási menovitý
/// kód (#3365).
#[tokio::test]
async fn wi276_overalokacia_tx_hlasny_payment_link_overallocates_transaction() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _hex) = book(&app, &shared, "wi276-overtx").await;
    let acct = make_account(&app, &token, &book_id, "banka").await;
    let payee = make_payee(&app, &token, &book_id, "odberatel").await;
    let inv_a = make_invoice(&app, &token, &book_id, &payee, "FA-A", 60_000).await;
    let inv_b = make_invoice(&app, &token, &book_id, &payee, "FA-B", 60_000).await;
    let tx = make_income_tx(&app, &token, &book_id, &acct, "1000.00").await;

    let (s1, r1) = create_link(&app, &token, &book_id, &tx, &inv_a, json!(60_000), "EUR").await;
    assert_eq!(s1, StatusCode::CREATED, "prvá noha v limite: {r1}");

    let (status, resp) = create_link(&app, &token, &book_id, &tx, &inv_b, json!(60_000), "EUR").await;
    assert_eq!(status, StatusCode::CONFLICT, "60k + 60k > 100k: {resp}");
    assert_eq!(
        resp["code"], "payment_link_overallocates_transaction",
        "HLASNÝ menovitý kód, nie všeobecná brána: {resp}"
    );
    let legs = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_payment_link WHERE book_id = ?1",
        &[&book_id],
    );
    assert_eq!(legs, 1, "odmietnutá noha sa nesmie zapísať (brána pred zápisom)");
}

// --- 4) súčtová invarianta (b): suma faktúry --------------------------------

/// `SUM(živé nohy tej istej faktúry) <= amount faktúry` — preplatenie je
/// konflikt so stavom knihy, 409 `payment_link_overpays_invoice`.
#[tokio::test]
async fn wi276_preplatenie_faktury_hlasny_payment_link_overpays_invoice() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _hex) = book(&app, &shared, "wi276-overinv").await;
    let acct = make_account(&app, &token, &book_id, "banka").await;
    let payee = make_payee(&app, &token, &book_id, "odberatel").await;
    let inv = make_invoice(&app, &token, &book_id, &payee, "FA-C", 50_000).await;
    let tx1 = make_income_tx(&app, &token, &book_id, &acct, "1000.00").await;
    let tx2 = make_income_tx(&app, &token, &book_id, &acct, "100.00").await;

    let (s1, r1) = create_link(&app, &token, &book_id, &tx1, &inv, json!(50_000), "EUR").await;
    assert_eq!(s1, StatusCode::CREATED, "noha presne na sumu faktúry: {r1}");

    let (status, resp) = create_link(&app, &token, &book_id, &tx2, &inv, json!(10_000), "EUR").await;
    assert_eq!(status, StatusCode::CONFLICT, "50k + 10k > 50k faktúra: {resp}");
    assert_eq!(
        resp["code"], "payment_link_overpays_invoice",
        "HLASNÝ menovitý kód: {resp}"
    );
}

// --- 5) magnitúda nohy je kladná --------------------------------------------

/// `amount_minor > 0` je jediné DB `CHECK` tabuľky (analógia
/// `expense_amount_positive`); nulová aj záporná magnitúda sú 400
/// `payment_link_amount_positive` ešte pred bránou (tvar, D-37).
#[tokio::test]
async fn wi276_nulova_zaporna_magnituda_hlasny() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _hex) = book(&app, &shared, "wi276-zeroamount").await;
    let acct = make_account(&app, &token, &book_id, "banka").await;
    let payee = make_payee(&app, &token, &book_id, "odberatel").await;
    let inv = make_invoice(&app, &token, &book_id, &payee, "FA-Z", 50_000).await;
    let tx = make_income_tx(&app, &token, &book_id, &acct, "1000.00").await;

    let (status, resp) = create_link(&app, &token, &book_id, &tx, &inv, json!(0), "EUR").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "nula nie je úhrada: {resp}");
    assert_eq!(resp["code"], "payment_link_amount_positive", "nulová magnitúda: {resp}");

    let (status, resp) = create_link(&app, &token, &book_id, &tx, &inv, json!(-5), "EUR").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "záporná magnitúda: {resp}");
    assert_eq!(
        resp["code"], "payment_link_amount_positive",
        "znamienko nesie transakcia, noha je magnitúda (#3362): {resp}"
    );
    let legs = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_payment_link WHERE book_id = ?1",
        &[&book_id],
    );
    assert_eq!(legs, 0, "ani jedna odmietnutá noha sa nezapísala");
}

// --- 6) menová invarianta: noha = tx = faktúra ------------------------------

/// #3365: noha musí mať **tú istú** menu ako transakcia **aj** faktúra —
/// v tomto reze nie je FX, preto je rozdiel 422
/// `payment_link_currency_mismatch` (referencia existuje, ale nedáva
/// zmysel voči knihe — tá istá trieda ako `expense_currency_mismatch`).
#[tokio::test]
async fn wi276_mena_nohy_rovna_sa_musi_mena_tx_aj_faktury_payment_link_currency_mismatch() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _hex) = book(&app, &shared, "wi276-currency").await;
    let acct = make_account(&app, &token, &book_id, "banka").await; // EUR
    let payee = make_payee(&app, &token, &book_id, "odberatel").await;
    let inv = make_invoice(&app, &token, &book_id, &payee, "FA-M", 50_000).await; // EUR
    let tx = make_income_tx(&app, &token, &book_id, &acct, "1000.00").await; // účet EUR

    let (status, resp) = create_link(&app, &token, &book_id, &tx, &inv, json!(10_000), "CZK").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "CZK noha do EUR knihy: {resp}");
    assert_eq!(
        resp["code"], "payment_link_currency_mismatch",
        "HLASNÝ menovitý kód, nie 400 tvar: {resp}"
    );

    // zhodná mena prejde — dôkaz, že kód nie je zakázať, ale chrániť pred FX
    let (status, resp) = create_link(&app, &token, &book_id, &tx, &inv, json!(10_000), "EUR").await;
    assert_eq!(status, StatusCode::CREATED, "EUR noha sedí: {resp}");
}

// --- 7) link_id je deterministický zo zoradeného páru -----------------------

/// Klient `link_id` **neposiela** — derivuje ho `apply` z
/// `link_id(book, {invoice_id, tx_id} zoradený)`. Rovnaký pár ⇒ rovnaké
/// ID v projkcii aj v odpovedi; zamenanie argumentov nesmie meniť výsledok.
#[tokio::test]
async fn wi276_link_id_deterministicky_zzoradeneho_paru() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _hex) = book(&app, &shared, "wi276-linkid").await;
    let acct = make_account(&app, &token, &book_id, "banka").await;
    let payee = make_payee(&app, &token, &book_id, "odberatel").await;
    let inv = make_invoice(&app, &token, &book_id, &payee, "FA-D", 50_000).await;
    let tx = make_income_tx(&app, &token, &book_id, &acct, "1000.00").await;

    // čistá funkcia: poradie argumentov nerozhoduje (zoradený pár)
    let expected = payment_pairing::link_id(&book_id, &inv, &tx);
    let reversed = payment_pairing::link_id(&book_id, &tx, &inv);
    assert_eq!(expected, reversed, "link_id je zo ZORADENÉHO páru");

    let (status, resp) = create_link(&app, &token, &book_id, &tx, &inv, json!(50_000), "EUR").await;
    assert_eq!(status, StatusCode::CREATED, "noha: {resp}");
    assert_eq!(
        resp["payment_link"]["link_id"].as_str().unwrap(),
        expected,
        "odpoveď prináša derivovanú identitu, nie náhodné UUID"
    );
    let stored = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.read_conn()
            .query_row(
                "SELECT link_id FROM fin_payment_link WHERE book_id = ?1 AND tx_id = ?2 AND invoice_id = ?3",
                rusqlite::params![book_id, tx, inv],
                |r| r.get::<_, String>(0),
            )
            .unwrap()
    };
    assert_eq!(stored, expected, "projekcia nesie tú istú deriváciu (D-35)");
}

// --- 8) fail-closed: nečlen 404, člen bez manažéra 403 ----------------------

/// Karta: nečlen knihu **nevidí** — čítanie aj zápis 404 `book_not_found`
/// (existencia sa neprezrádza; nikdy 400/422 pre členstvo). 403
/// `not_manager` patrí členovi bez manažérskej role — obe operácie sú
/// manage-op (zrkadlo výdavkov, accountant nesmie).
#[tokio::test]
async fn wi276_neclen_404_read_403_write_fail_closed() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner_token, _hex) = book(&app, &shared, "wi276-failclosed").await;
    let outsider_seed = seed_for("wi276-outsider");
    let (_oid, outsider) = make_session(&shared, "wi276-outsider", &[&outsider_seed]);

    let (status, resp) = call(&app, Method::GET, &links_url(&book_id), Some(&outsider), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "nečlen nečíta: {resp}");
    assert_eq!(resp["code"], "book_not_found", "fail-closed kód: {resp}");

    let (status, resp) = create_link(&app, &outsider, &book_id, "00000000-0000-4000-8000-000000000001", "00000000-0000-4000-8000-000000000002", json!(1), "EUR").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "nečlen nepíše — kniha pre neho nie je: {resp}");
    assert_eq!(resp["code"], "book_not_found", "rovnaké odmietnutie ako pri čítaní: {resp}");

    // Čitateľ **číta**, ale nespáruje ani neunlinkuje.
    let acct = make_account(&app, &owner_token, &book_id, "banka").await;
    let payee = make_payee(&app, &owner_token, &book_id, "odberatel").await;
    let inv = make_invoice(&app, &owner_token, &book_id, &payee, "FA-FC", 50_000).await;
    let tx = make_income_tx(&app, &owner_token, &book_id, &acct, "1000.00").await;
    let (s, r) = create_link(&app, &owner_token, &book_id, &tx, &inv, json!(50_000), "EUR").await;
    assert_eq!(s, StatusCode::CREATED, "noha ownskeho: {r}");
    let link_id = r["payment_link"]["link_id"].as_str().unwrap().to_string();

    let reader = add_member(&app, &shared, &owner_token, &book_id, "wi276-reader", "reader").await;
    let (status, _resp) = call(&app, Method::GET, &links_url(&book_id), Some(&reader), None).await;
    assert_eq!(status, StatusCode::OK, "čitateľ číta");
    let (status, resp) = create_link(&app, &reader, &book_id, &tx, &inv, json!(1), "EUR").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "čitateľ nespáruje: {resp}");
    assert_eq!(resp["code"], "not_manager", "rolová abeceda (D-126): {resp}");
    let (status, resp) = call(
        &app,
        Method::DELETE,
        &format!("{}/{}", links_url(&book_id), link_id),
        Some(&reader),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "čitateľ neunlinkuje: {resp}");
    assert_eq!(resp["code"], "not_manager", "unlink je manage-op tiež: {resp}");
}

// --- 9) ladder V20 bez dier + DDL tabuľky -----------------------------------

/// D-62: rebrík je presne `1..=FIN_SCHEMA_VERSION` bez dier; V20 je
/// aplikovaná; tabuľka je STRICT so 9 stĺpcami, trojsĺpcovým PK
/// (#3365) a dvoma parciálnymi indexmi — parciálna podmienka je súčasťou
/// kontraktu (bez `WHERE trashed_on IS NULL` by koš zostal v indexe).
#[tokio::test]
async fn wi276_ladder_v20_bez_dier() {
    // konštantné tvrdenie patrí do `const` bloku — kompilátor, nie runtime
    const _: () = assert!(
        finance::FIN_SCHEMA_VERSION == 31,
        "WI 276 obsadzuje slot 20 (V20 fin_payment_link, OK #3365); WI 338 \
         obsadzuje 21 (V21 fin_reminder_log, písomné OK M2 #4201); WI 349 \
         obsadzuje 22 (V22 fin_asset); WI 350 obsadzuje 23 (V23 \
         fin_stock/fin_trade/fin_price, písomné OK M2 #4840); WI 469 obsadzuje \
         24 (V24 `tx_id` v krycoch indexoch fin_tx_cover/fin_tx_cat, písomné \
         OK riaditeľa); WI 351 obsadzuje 25 (V25 fin_saved_filter, písomné OK \
         riaditeľa); WI 372 obsadzuje 26 (V26 daňové údaje strán, písomné OK \
         riaditeľa #5772); WI 532 obsadzuje 27 (V27 fin_expense_attachment, \
         písomné OK riaditeľa #6414); WI 536 obsadzuje 28 (V28 fin_expense_reminder_log, písomné OK riaditeľa #6507); WI 539 obsadzuje 29 (V29 fin_member.valid_until, písomné OK riaditeľa #6508) — rebrík 1..=29 drží stráž d62"
    );

    let shared = store();
    let app = router_with(shared.clone());
    let (_book_id, _token, _hex) = book(&app, &shared, "wi276-ladder").await;

    let versions: Vec<i64> = finance::FINANCE.migrations().iter().map(|m| m.version).collect();
    let expected: Vec<i64> = (1..=finance::FIN_SCHEMA_VERSION).collect();
    assert_eq!(
        versions, expected,
        "ladder musí byť súvislý 1..={} bez dier (D-62)",
        finance::FIN_SCHEMA_VERSION
    );
    assert_eq!(finance::FINANCE.version(), finance::FIN_SCHEMA_VERSION, "verzia modulu = hlavička");

    let applied = q_i64(
        &shared,
        "SELECT COUNT(*) FROM module_schema WHERE module_id = 'finance' AND version = 20 AND state = 'applied'",
        &[],
    );
    assert_eq!(applied, 1, "migrácia V20 (fin_payment_link) musí byť aplikovaná");

    // 9 stĺpcov podľa DDL #3365
    let cols = q_i64(
        &shared,
        "SELECT COUNT(*) FROM pragma_table_info('fin_payment_link')",
        &[],
    );
    assert_eq!(cols, 9, "fin_payment_link musí mať 9 stĺpcov (DDL #3365)");

    // PK je TROJICA (book_id, tx_id, invoice_id) — nie dvojica
    let pk: Vec<String> = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let mut stmt = s
            .read_conn()
            .prepare("SELECT name FROM pragma_table_info('fin_payment_link') WHERE pk > 0 ORDER BY pk")
            .unwrap();
        stmt.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    assert_eq!(
        pk,
        vec!["book_id".to_string(), "tx_id".to_string(), "invoice_id".to_string()],
        "#3365: PRIMARY KEY (book_id, tx_id, invoice_id)"
    );

    // STRICT: TEXT v INTEGER stĺpci musí SQLite odmietnuť (D-35)
    let strict = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute(
                "INSERT INTO fin_payment_link (book_id,tx_id,link_id,invoice_id,amount_minor,kind,created_at,created_by) \
                 VALUES ('b','t','l','i','dva','payment',1,'r')",
                [],
            )
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default()
    };
    assert!(strict.contains("INTEGER"), "STRICT musela odmietnuť TEXT v INTEGER stĺpci, prišlo: {strict}");

    // dva parciálne indexy z DDL — podmienka je kontrakt
    for name in ["fin_payment_link_leg_live", "fin_payment_link_invoice"] {
        let sql = {
            let s = shared.lock().unwrap_or_else(|p| p.into_inner());
            s.read_conn()
                .query_row(
                    "SELECT sql FROM sqlite_master WHERE type='index' AND name = ?1",
                    rusqlite::params![name],
                    |r| r.get::<_, String>(0),
                )
                .unwrap_or_else(|_| panic!("index {name} chýba"))
        };
        assert!(sql.contains("WHERE trashed_on IS NULL"), "{name} musí byť parciálny: {sql}");
    }
    let uniq = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.read_conn()
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type='index' AND name = 'fin_payment_link_leg_live'",
                [],
                |r| r.get::<_, String>(0),
            )
            .unwrap()
    };
    assert!(uniq.contains("UNIQUE"), "živá noha (book, link, tx) je unikátna: {uniq}");
}

// --- 10) bump 14→15: feed, COUNT_SQL, PURGE_SQL ------------------------------

/// D-35: zmena definície súčtu = bump `FIN_PROJECTION_VERSION`. Karta
/// #3365 vyžadovala feed + COUNT_SQL + PURGE SQL v **tom istom commite**.
/// Meriame všetky tri: checksum sa pridaním nohy **zmení** (feed ju hashuje),
/// `module_count` nad `COUNT_SQL` vzrastie o 1, purge nohu zmaže.
#[tokio::test]
async fn wi276_projection_bump_sedi_feed_count_purge() {
    const _: () = assert!(
        finance::FIN_PROJECTION_VERSION == 21,
        "feed fin_payment_link (WI 276) mení definíciu súčtu — bump 14 -> 15; \
         feed fin_asset (WI 349) — bump 15 -> 16; feedy \
         fin_stock/fin_trade/fin_price (WI 350) — bump 16 -> 17; WI 443 — \
         bump 17 -> 18 (apply_txn_transfer píše väzby, D-35); WI 372 — \
         bump 18 -> 19 (nové stĺpce fin_payee a fin_invoice idú do feedu \
         oboch tabúľ, D-35/D-59); WI 532 — bump 19 -> 20 (nový feed \
         fin_expense_attachment, D-35)"
    );

    // zdrojové tvrdenia: COUNT_SQL aj PURGE_SQL poznajú novú tabuľku
    assert!(
        finance::COUNT_SQL.contains("fin_payment_link"),
        "COUNT_SQL musí počítať aj nohy prepojenia"
    );
    assert!(
        finance::PURGE_SQL.contains("DELETE FROM fin_payment_link"),
        "PURGE_SQL musí mazat aj nohy prepojenia"
    );

    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _hex) = book(&app, &shared, "wi276-proj").await;

    let (_status, detail) = call(&app, Method::GET, &format!("/m/finance/books/{book_id}"), Some(&token), None).await;
    assert_eq!(
        detail["projection_version"],
        json!(finance::FIN_PROJECTION_VERSION),
        "detail knihy hlási verziu projekcie"
    );
    let checksum_before = detail["checksum"].as_str().unwrap().to_string();

    let acct = make_account(&app, &token, &book_id, "banka").await;
    let payee = make_payee(&app, &token, &book_id, "odberatel").await;
    let inv = make_invoice(&app, &token, &book_id, &payee, "FA-P", 50_000).await;
    let tx = make_income_tx(&app, &token, &book_id, &acct, "1000.00").await;

    // delta meraný **okolo samotnej nohy** — inak do neho vlezú účty,
    // príjemcovia, faktúry aj ich op-markery a číslo nič nehovorí
    let count_before = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        node::modules::module_count(&mut s, finance::COUNT_SQL).unwrap()
    };
    let (s, r) = create_link(&app, &token, &book_id, &tx, &inv, json!(50_000), "EUR").await;
    assert_eq!(s, StatusCode::CREATED, "noha: {r}");

    // (feed) checksum sa MUSÍ zmeniť — rebuild, ktorý by o nohách nič
    // nevedel, by dal rovnakú hodnotu pre knihu s prepojením aj bez neho
    let (_status, detail) = call(&app, Method::GET, &format!("/m/finance/books/{book_id}"), Some(&token), None).await;
    let checksum_after = detail["checksum"].as_str().unwrap().to_string();
    assert_ne!(
        checksum_before, checksum_after,
        "feed `fin_payment_link` musí vstupovať do checksumu (bump 14→15)"
    );

    // (COUNT_SQL) delta = +2: riadok nohy **a** marker `fin_applied_op`
    // (ten COUNT_SQL počíta tiež) — bez nohy v COUNT_SQL by delta bolo 1
    let count_after = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        node::modules::module_count(&mut s, finance::COUNT_SQL).unwrap()
    };
    assert_eq!(
        count_after - count_before,
        2,
        "COUNT_SQL počíta nohu + jej op-marker (delta +2)"
    );

    // (PURGE_SQL) purge zmaže nohu spolu so zvyškom — batch nesmie
    // zlyhať na novom statemente
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        node::modules::module_exec(&mut s, finance::PURGE_SQL).unwrap();
    }
    let legs = q_i64(&shared, "SELECT COUNT(*) FROM fin_payment_link", &[]);
    assert_eq!(legs, 0, "PURGE_SQL zmazal nohy");
}

// --- 11) purge a rebuild wipe nesmú ostatné tabuľky -------------------------

/// Rebuild maže **len** projekciu svojej knihy: nohy sa replaynú (PK by
/// inak zlyhal na plain INSERTe), susedné tabuľky (transakcie, faktúry,
/// príjemcovia) a **iné knihy** zostávajú nedotknuté. Purge je kontrakt
/// modulu — mažú sa všetky fin tabuľky naraz.
#[tokio::test]
async fn wi276_purge_a_rebuild_wipe_nesme_ostatne_tabulky() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_a, token_a, _hex_a) = book(&app, &shared, "wi276-rb-a").await;
    let (book_b, token_b, _hex_b) = book(&app, &shared, "wi276-rb-b").await;

    let acct_a = make_account(&app, &token_a, &book_a, "banka-a").await;
    let payee_a = make_payee(&app, &token_a, &book_a, "odb-a").await;
    let inv_a = make_invoice(&app, &token_a, &book_a, &payee_a, "FA-RBA", 50_000).await;
    let tx_a = make_income_tx(&app, &token_a, &book_a, &acct_a, "1000.00").await;
    let (s, r) = create_link(&app, &token_a, &book_a, &tx_a, &inv_a, json!(50_000), "EUR").await;
    assert_eq!(s, StatusCode::CREATED, "noha A: {r}");

    let acct_b = make_account(&app, &token_b, &book_b, "banka-b").await;
    let payee_b = make_payee(&app, &token_b, &book_b, "odb-b").await;
    let inv_b = make_invoice(&app, &token_b, &book_b, &payee_b, "FA-RBB", 50_000).await;
    let tx_b = make_income_tx(&app, &token_b, &book_b, &acct_b, "1000.00").await;
    let (s, r) = create_link(&app, &token_b, &book_b, &tx_b, &inv_b, json!(50_000), "EUR").await;
    assert_eq!(s, StatusCode::CREATED, "noha B: {r}");

    // rebuild knihy A: noha sa replayne (nie je duplikát ani PK konflikt),
    // checksum rebuildu = živý checksum (D-35)
    let live_checksum = {
        let (_st, d) = call(&app, Method::GET, &format!("/m/finance/books/{book_a}"), Some(&token_a), None).await;
        d["checksum"].as_str().unwrap().to_string()
    };
    let rebuilt = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &book_a).unwrap()
    };
    assert_eq!(rebuilt, live_checksum, "rebuild z logu = živá projekcia (D-35)");
    let legs_a = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_payment_link WHERE book_id = ?1",
        &[&book_a],
    );
    assert_eq!(legs_a, 1, "rebuild replaynul nohu práve raz");
    let legs_b = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_payment_link WHERE book_id = ?1",
        &[&book_b],
    );
    assert_eq!(legs_b, 1, "kniha B nesmie byť rebuildom A dotknutá");
    for (table, want) in [
        ("fin_transaction", 1i64),
        ("fin_invoice", 1),
        ("fin_invoice_item", 1),
        ("fin_payee", 1),
        ("fin_account", 1),
    ] {
        let n = q_i64(
            &shared,
            &format!("SELECT COUNT(*) FROM {table} WHERE book_id = ?1"),
            &[&book_a],
        );
        assert_eq!(n, want, "rebuild A nesmie poškodiť {table} (ani zduplikovať)");
    }

    // purge modulu: všetky fin dáta naraz — nový statement batch nepokazil
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        node::modules::module_exec(&mut s, finance::PURGE_SQL).unwrap();
    }
    assert_eq!(q_i64(&shared, "SELECT COUNT(*) FROM fin_payment_link", &[]), 0, "purge: nohy");
    assert_eq!(q_i64(&shared, "SELECT COUNT(*) FROM fin_transaction", &[]), 0, "purge: transakcie");
    assert_eq!(q_i64(&shared, "SELECT COUNT(*) FROM fin_invoice", &[]), 0, "purge: faktúry");
    assert_eq!(q_i64(&shared, "SELECT COUNT(*) FROM fin_book", &[]), 0, "purge: knihy");
}

// --- 12) unlink prepíše sumy; status sa derivuje ----------------------------

/// Unlink je kôš na všetky živé nohy `link_id` naraz (D-09). Od toho
/// momentu **živé sumy** hľadajú len živé nohy — faktúra je opäť
/// neuhradená a nová platba ju môže uhradiť celou sumou. Status
/// **nikdy nečítame zo stĺpca** — derivujeme ho z sumy nôh
/// (`derive_pairing_status`, WI 270).
#[tokio::test]
async fn wi276_unlink_prepise_sumy_a_status_sa_derivuje() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _hex) = book(&app, &shared, "wi276-unlink").await;
    let acct = make_account(&app, &token, &book_id, "banka").await;
    let payee = make_payee(&app, &token, &book_id, "odberatel").await;
    let inv = make_invoice(&app, &token, &book_id, &payee, "FA-U", 100_000).await;
    let tx1 = make_income_tx(&app, &token, &book_id, &acct, "1000.00").await;
    let (s, r) = create_link(&app, &token, &book_id, &tx1, &inv, json!(100_000), "EUR").await;
    assert_eq!(s, StatusCode::CREATED, "plná úhrada: {r}");
    let link_id = r["payment_link"]["link_id"].as_str().unwrap().to_string();

    // status PRED unlinkom: derivácia zo sumy živých nôh = Paid
    let paid_before = q_i64(
        &shared,
        "SELECT COALESCE(SUM(amount_minor),0) FROM fin_payment_link WHERE book_id = ?1 AND invoice_id = ?2 AND trashed_on IS NULL",
        &[&book_id, &inv],
    );
    assert_eq!(
        payment_pairing::derive_pairing_status(100_000, paid_before, Some("2026-02-15"), "2026-03-01"),
        payment_pairing::PairingStatus::Paid,
        "plne uhradená faktúra"
    );

    // unlink: kôš sadá na všetky živé riadky linku naraz
    let (status, resp) = call(
        &app,
        Method::DELETE,
        &format!("{}/{}", links_url(&book_id), link_id),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "unlink: {resp}");
    assert_eq!(resp["legs"].as_array().unwrap().len(), 1, "unlink zasiahol nohy linku");

    // D-09: žiadny hard DELETE — riadok zostáva, má trashed_on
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
    let trashed_on: String = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.read_conn()
            .query_row(
                "SELECT trashed_on FROM fin_payment_link WHERE book_id = ?1 AND link_id = ?2",
                rusqlite::params![book_id, link_id],
                |r| r.get::<_, String>(0),
            )
            .unwrap()
    };
    assert!(
        node::modules::finance::accounts::is_iso_date(&trashed_on),
        "trashed_on je ISO dátum (konvencia `trashed_on`): {trashed_on}"
    );

    // status PO unlinku: živá suma = 0 → derivácia je Unpaired (nie Paid)
    let paid_after = q_i64(
        &shared,
        "SELECT COALESCE(SUM(amount_minor),0) FROM fin_payment_link WHERE book_id = ?1 AND invoice_id = ?2 AND trashed_on IS NULL",
        &[&book_id, &inv],
    );
    assert_eq!(paid_after, 0, "živé sumy hľadajú len živé nohy");
    assert_eq!(
        payment_pairing::derive_pairing_status(100_000, paid_after, Some("2026-02-15"), "2026-02-01"),
        payment_pairing::PairingStatus::Unpaired,
        "status sa derivuje zo sumy, nie zo stĺpca"
    );

    // unlink uvoľní súčtové stropy: druhá platba uhradí faktúru celou sumou
    let tx2 = make_income_tx(&app, &token, &book_id, &acct, "1000.00").await;
    let (status, resp) = create_link(&app, &token, &book_id, &tx2, &inv, json!(100_000), "EUR").await;
    assert_eq!(status, StatusCode::CREATED, "po unlinku môže nová platba uhradiť celkom: {resp}");

    // ale PK drží slot navždy (#3243/#3365): ten istý pár sa znova nespáruje
    let (status, resp) = create_link(&app, &token, &book_id, &tx1, &inv, json!(10_000), "EUR").await;
    assert_eq!(status, StatusCode::CONFLICT, "slot dvojice drží PK aj po unlinku: {resp}");
    assert_eq!(resp["code"], "payment_link_exists", "HLASNÝ menovitý kód: {resp}");
}

// --- 13) WI 291: kontraktové fixtúry payment-link routes (D-69) -------------
//
// Nález N8 z review MR 129!143: v `contracts/finance/` nebol ani jeden súbor
// pre `payment|link`, takže FE `contracts_drift` job dokazoval len že
// vendorovaná kópia = zdroj pravdy — nie že zdroj pravdy vôbec existuje. Tri
// payment-link routes (`GET|POST …/payment-links`, `DELETE …/{id}`) boli na FE
// strážené len `test/wi285_payment_link_api_test.dart` + FakeNode, teda druhým
// zdrojom pravdy bez zdieľanej fixtúry.
//
// Vzor: `kontraktove_fixtures_d69` (byte-exact golden, `write_or_compare`).
// Test **poženie živú route** a fixtúru porovná s tým, čo uzol poslal (bez
// `UPDATE_CONTRACTS=1` — tak beží v CI). Fixtúra preto nie je dekorácia:
// prepísanie akéhokoľvek jej poľa na zlú hodnotu test rozbije (merané
// `assert_eq!(old, want)` v `write_or_compare`).
//
// Determinizmus (podľa vzoru `restore_book.json`): nestále hodnoty sa aliasujú
// — `book_id`/`tx_id`/`invoice_id`/`link_id`/`account_id` (uuid_v4),
// `created_by` (hex id účtu), `created_at`/`ts` (wall-clock), `trashed_on`
// (dnes), `op_id` (uuid_v4) a `record_hash` (hash závislý od `ts`). Mená
// kľúčov, TYPY (`amount_minor` je na drôte **reťazec**, D-68) a strojové kódy
// aliasované NIE SU — presne tie sa týmto kontraktom strážia.
//
// Mená kódov sú PREČÍTANÉ z kódu (`payment_pairing::CODE_*` +
// `rest_accounts::REJECT_CODES`), nie prepísané z karty. Kde sa karta mýlila,
// kóduje sa to, čo vracia uzol: `payment_link_overallocates_transaction`
// (karta písala `payment_link_overallocates`), `payment_link_overpays_invoice`
// (karta `payment_link_overpays`), `tx_trashed` / `invoice_trashed` (karta
// `payment_link_tx_trashed`), `txn_not_found` / `invoice_not_found` (karta
// `payment_link_txn_not_found` / `payment_link_invoice_not_found`).

/// Zostaví požičaný `(reálna hodnota, alias)` slice z vlastnených pairov, aby
/// `normalize_json` mohol reťazce požičať bez kopírovania.
fn alias_refs(pairs: &[(String, String)]) -> Vec<(&str, &str)> {
    pairs.iter().map(|(real, alias)| (real.as_str(), alias.as_str())).collect()
}

/// Alias pre number-poľo typu `created_at`: reťazec sa vkladá už s kľúčom, aby
/// normalizovaný súbor zostal platný JSON (rovnaký trik ako `restore_book.json`).
fn alias_num(key: &str, value: &str) -> (String, String) {
    (format!("\"{key}\": {value}"), format!("\"{key}\": \"<{key}>\""))
}

/// Alias pre string-poľo typu `trashed_on` (dnes = wall-clock): hľadá sa
/// `"key": "value"`, nahrádza sa `"key": "<key>"`.
fn alias_str(key: &str, value: &str) -> (String, String) {
    (format!("\"{key}\": \"{value}\""), format!("\"{key}\": \"<{key}>\""))
}

#[tokio::test]
async fn wi291_kontraktove_fixtury_payment_link_d69() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, owner_hex) = book(&app, &shared, "wi291-fixtury").await;
    let links = links_url(&book_id);

    let acct = make_account(&app, &token, &book_id, "banka").await;
    let payee = make_payee(&app, &token, &book_id, "odberatel").await;

    // Fixné UUID pre „neexistuje" príklady: uzol ich negeneruje, takže text
    // chyby je deterministický bez aliasovania (len `book_id` sa aliasuje).
    const FAKE_TX: &str = "00000000-0000-4000-8000-0000000000aa";
    const FAKE_INV: &str = "00000000-0000-4000-8000-0000000000bb";
    const FAKE_LINK: &str = "00000000-0000-4000-8000-0000000000cc";

    // --- 1) 201 create + projekcia --------------------------------------
    let inv = make_invoice(&app, &token, &book_id, &payee, "FA-FX", 50_000).await;
    let tx = make_income_tx(&app, &token, &book_id, &acct, "1000.00").await;
    let (status, resp) = create_link(&app, &token, &book_id, &tx, &inv, json!(50_000), "EUR").await;
    assert_eq!(status, StatusCode::CREATED, "create fixture: {resp}");
    let link = resp["payment_link"]["link_id"].as_str().expect("link_id").to_string();
    // D-68: `amount_minor` je na drôte reťazec, nie JSON číslo.
    assert!(
        resp["payment_link"]["amount_minor"].is_string(),
        "D-68: amount_minor musí byť reťazec: {resp}"
    );
    {
        let pairs: Vec<(String, String)> = vec![
            (book_id.clone(), "<book_id>".into()),
            (tx.clone(), "<tx_id>".into()),
            (inv.clone(), "<invoice_id>".into()),
            (link.clone(), "<link_id>".into()),
            (owner_hex.clone(), "<created_by>".into()),
            (resp["op_id"].as_str().expect("op_id").to_string(), "<op_id>".into()),
            (resp["record_hash"].as_str().expect("record_hash").to_string(), "<record_hash>".into()),
            alias_num("created_at", resp["payment_link"]["created_at"].as_i64().expect("created_at").to_string().as_str()),
        ];
        write_or_compare("payment_link_create.json", &normalize_json(&resp, &alias_refs(&pairs)));
    }

    // --- 2) 200 list: envelope kľúč `payment_links`, `items` ABSENTNY ----
    let (status, list) = call(&app, Method::GET, &links, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "list fixture: {list}");
    assert!(list.get("payment_links").is_some(), "envelope MUSÍ mať kľúč `payment_links`: {list}");
    assert!(list.get("items").is_none(), "envelope NESMIE mať kľúč `items`: {list}");
    {
        let pairs: Vec<(String, String)> = vec![
            (tx.clone(), "<tx_id>".into()),
            (inv.clone(), "<invoice_id>".into()),
            (link.clone(), "<link_id>".into()),
            (owner_hex.clone(), "<created_by>".into()),
            alias_num("created_at", list["payment_links"][0]["created_at"].as_i64().expect("created_at").to_string().as_str()),
        ];
        write_or_compare("payment_links_list.json", &normalize_json(&list, &alias_refs(&pairs)));
    }

    // --- 3) 400 keyset_incomplete (polovičný cursor) ---------------------
    let (status, e) = call(&app, Method::GET, &format!("{links}?after_tx_id={tx}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "polovičný cursor: {e}");
    assert_eq!(e["code"], "keyset_incomplete", "{e}");
    write_or_compare("error_payment_link_keyset_incomplete.json", &e);

    // --- 4) 422 payment_link_currency_mismatch (noha ≠ mena tx/inv) ------
    let inv_cm = make_invoice(&app, &token, &book_id, &payee, "FA-CM", 50_000).await;
    let (status, e) = create_link(&app, &token, &book_id, &tx, &inv_cm, json!(10_000), "CZK").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "CZK noha do EUR knihy: {e}");
    assert_eq!(e["code"], "payment_link_currency_mismatch", "{e}");
    write_or_compare("error_payment_link_currency_mismatch.json", &e);

    // --- 5) 400 payment_link_amount_positive (nulová magnitúda) ----------
    let (status, e) = create_link(&app, &token, &book_id, &tx, &inv, json!(0), "EUR").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "nula nie je úhrada: {e}");
    assert_eq!(e["code"], "payment_link_amount_positive", "{e}");
    write_or_compare("error_payment_link_amount_positive.json", &e);

    // --- 6) 400 payment_link_currency (tvar: nie 3 veľké písmená) --------
    let (status, e) = create_link(&app, &token, &book_id, &tx, &inv, json!(10_000), "eu").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "zlý tvar meny: {e}");
    assert_eq!(e["code"], "payment_link_currency", "{e}");
    write_or_compare("error_payment_link_currency.json", &e);

    // --- 7) 409 payment_link_exists (dvojica už viazaná) -----------------
    let (status, e) = create_link(&app, &token, &book_id, &tx, &inv, json!(10_000), "EUR").await;
    assert_eq!(status, StatusCode::CONFLICT, "dvojica už viazaná: {e}");
    assert_eq!(e["code"], "payment_link_exists", "{e}");
    {
        let pairs: Vec<(String, String)> = vec![
            (tx.clone(), "<tx_id>".into()),
            (inv.clone(), "<invoice_id>".into()),
            (link.clone(), "<link_id>".into()),
        ];
        write_or_compare("error_payment_link_exists.json", &normalize_json(&e, &alias_refs(&pairs)));
    }

    // --- 8) 409 payment_link_overallocates_transaction -------------------
    let tx_oa = make_income_tx(&app, &token, &book_id, &acct, "1000.00").await;
    let inv_oa1 = make_invoice(&app, &token, &book_id, &payee, "FA-OA1", 60_000).await;
    let inv_oa2 = make_invoice(&app, &token, &book_id, &payee, "FA-OA2", 60_000).await;
    let (s, r) = create_link(&app, &token, &book_id, &tx_oa, &inv_oa1, json!(60_000), "EUR").await;
    assert_eq!(s, StatusCode::CREATED, "prvá noha v limite: {r}");
    let (status, e) = create_link(&app, &token, &book_id, &tx_oa, &inv_oa2, json!(60_000), "EUR").await;
    assert_eq!(status, StatusCode::CONFLICT, "60k + 60k > 100k: {e}");
    assert_eq!(e["code"], "payment_link_overallocates_transaction", "{e}");
    {
        let pairs: Vec<(String, String)> = vec![(tx_oa.clone(), "<tx_id>".into())];
        write_or_compare("error_payment_link_overallocates_transaction.json", &normalize_json(&e, &alias_refs(&pairs)));
    }

    // --- 9) 409 payment_link_overpays_invoice ----------------------------
    let inv_op = make_invoice(&app, &token, &book_id, &payee, "FA-OP", 50_000).await;
    let tx_op1 = make_income_tx(&app, &token, &book_id, &acct, "1000.00").await;
    let tx_op2 = make_income_tx(&app, &token, &book_id, &acct, "100.00").await;
    let (s, r) = create_link(&app, &token, &book_id, &tx_op1, &inv_op, json!(50_000), "EUR").await;
    assert_eq!(s, StatusCode::CREATED, "noha presne na sumu faktúry: {r}");
    let (status, e) = create_link(&app, &token, &book_id, &tx_op2, &inv_op, json!(10_000), "EUR").await;
    assert_eq!(status, StatusCode::CONFLICT, "50k + 10k > 50k faktúra: {e}");
    assert_eq!(e["code"], "payment_link_overpays_invoice", "{e}");
    {
        let pairs: Vec<(String, String)> = vec![(inv_op.clone(), "<invoice_id>".into())];
        write_or_compare("error_payment_link_overpays_invoice.json", &normalize_json(&e, &alias_refs(&pairs)));
    }

    // --- 10) 409 tx_trashed (platba v koši) ------------------------------
    let tx_tt = make_income_tx(&app, &token, &book_id, &acct, "1000.00").await;
    let inv_tt = make_invoice(&app, &token, &book_id, &payee, "FA-TT", 50_000).await;
    let (s, r) = call(&app, Method::DELETE, &format!("/m/finance/books/{book_id}/transactions/{tx_tt}"), Some(&token), None).await;
    assert_eq!(s, StatusCode::OK, "kôš platby: {r}");
    let (status, e) = create_link(&app, &token, &book_id, &tx_tt, &inv_tt, json!(10_000), "EUR").await;
    assert_eq!(status, StatusCode::CONFLICT, "k transakcii v koši nohu nedám: {e}");
    assert_eq!(e["code"], "tx_trashed", "{e}");
    {
        let pairs: Vec<(String, String)> = vec![(tx_tt.clone(), "<tx_id>".into())];
        write_or_compare("error_payment_link_tx_trashed.json", &normalize_json(&e, &alias_refs(&pairs)));
    }

    // --- 11) 409 invoice_trashed (faktúra v koši) ------------------------
    let inv_it = make_invoice(&app, &token, &book_id, &payee, "FA-IT", 50_000).await;
    let tx_it = make_income_tx(&app, &token, &book_id, &acct, "1000.00").await;
    let (s, r) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/invoices/{inv_it}"),
        Some(&token),
        Some(json!({"trashed_on": "2026-02-01"})),
    ).await;
    assert_eq!(s, StatusCode::OK, "kôš faktúry: {r}");
    let (status, e) = create_link(&app, &token, &book_id, &tx_it, &inv_it, json!(10_000), "EUR").await;
    assert_eq!(status, StatusCode::CONFLICT, "faktúra v koši — prepojenie zakázané: {e}");
    assert_eq!(e["code"], "invoice_trashed", "{e}");
    {
        let pairs: Vec<(String, String)> = vec![(inv_it.clone(), "<invoice_id>".into())];
        write_or_compare("error_payment_link_invoice_trashed.json", &normalize_json(&e, &alias_refs(&pairs)));
    }

    // --- 12) 404 txn_not_found (platba nie je transakciou knihy) ---------
    let (status, e) = create_link(&app, &token, &book_id, FAKE_TX, &inv, json!(10_000), "EUR").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "neexistujúca platba: {e}");
    assert_eq!(e["code"], "txn_not_found", "{e}");
    {
        let pairs: Vec<(String, String)> = vec![(book_id.clone(), "<book_id>".into())];
        write_or_compare("error_payment_link_txn_not_found.json", &normalize_json(&e, &alias_refs(&pairs)));
    }

    // --- 13) 404 invoice_not_found (faktúra nie je faktúrou knihy) -------
    let (status, e) = create_link(&app, &token, &book_id, &tx, FAKE_INV, json!(10_000), "EUR").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "neexistujúca faktúra: {e}");
    assert_eq!(e["code"], "invoice_not_found", "{e}");
    {
        let pairs: Vec<(String, String)> = vec![(book_id.clone(), "<book_id>".into())];
        write_or_compare("error_payment_link_invoice_not_found.json", &normalize_json(&e, &alias_refs(&pairs)));
    }

    // --- 14) 404 payment_link_not_found (unlink nad neživým linkom) ------
    let (status, e) = call(&app, Method::DELETE, &format!("{links}/{FAKE_LINK}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "unlink neživého linku: {e}");
    assert_eq!(e["code"], "payment_link_not_found", "{e}");
    write_or_compare("error_payment_link_not_found.json", &e);

    // --- 15) 403 not_manager (člen bez manažérskej role) -----------------
    let reader = add_member(&app, &shared, &token, &book_id, "wi291-reader", "reader").await;
    let (status, e) = create_link(&app, &reader, &book_id, &tx, &inv, json!(1), "EUR").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "čitateľ nespáruje: {e}");
    assert_eq!(e["code"], "not_manager", "{e}");
    write_or_compare("error_payment_link_not_manager.json", &e);

    // --- 16) 404 book_not_found pre NEČLENA: čítanie aj zápis (D-64) -----
    // Identické odmietnutie na oboch stranách — existencia sa neprezrádza,
    // nikdy ≥400/422 pre členstvo.
    let outsider_seed = seed_for("wi291-outsider");
    let (_oid, outsider) = make_session(&shared, "wi291-outsider", &[&outsider_seed]);
    let (status, e_read) = call(&app, Method::GET, &links, Some(&outsider), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "nečlen nečíta: {e_read}");
    assert_eq!(e_read["code"], "book_not_found", "{e_read}");
    let (status, e_write) = create_link(&app, &outsider, &book_id, &tx, &inv, json!(10_000), "EUR").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "nečlen nepíše: {e_write}");
    assert_eq!(e_write["code"], "book_not_found", "{e_write}");
    // D-64: čítanie aj zápis odmietnu TOU ISTOU obálkou — fixtúry sa musia
    // rovnať, inak by sa existencia knihy prezrádzala rozdielnou odpoveďou.
    assert_eq!(e_read, e_write, "nečlen: read aj write musia odmietnuť identicky (D-64)");
    write_or_compare("error_payment_link_book_not_found_read.json", &e_read);
    write_or_compare("error_payment_link_book_not_found_write.json", &e_write);

    // --- 17) 422 unknown_field (klient poslal link_id v tele) ------------
    let (status, e) = call(
        &app,
        Method::POST,
        &links,
        Some(&token),
        Some(json!({
            "tx_id": tx,
            "invoice_id": inv,
            "amount_minor": 10_000,
            "currency": "EUR",
            "link_id": link,
        })),
    ).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "link_id v tele: {e}");
    assert_eq!(e["code"], "unknown_field", "{e}");
    write_or_compare("error_payment_link_unknown_field.json", &e);

    // --- 18) 200 unlink ack: `link_id` + `legs` (vrátane koša) -----------
    let inv_del = make_invoice(&app, &token, &book_id, &payee, "FA-DEL", 50_000).await;
    let tx_del = make_income_tx(&app, &token, &book_id, &acct, "1000.00").await;
    let (s, r) = create_link(&app, &token, &book_id, &tx_del, &inv_del, json!(50_000), "EUR").await;
    assert_eq!(s, StatusCode::CREATED, "noha na unlink: {r}");
    let link_del = r["payment_link"]["link_id"].as_str().expect("link_id").to_string();
    let (status, ack) = call(&app, Method::DELETE, &format!("{links}/{link_del}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "unlink ack: {ack}");
    assert_eq!(ack["link_id"].as_str().expect("link_id"), link_del, "ack nesie link_id: {ack}");
    assert_eq!(ack["legs"].as_array().expect("legs").len(), 1, "unlink zasiahol nohy linku: {ack}");
    {
        let pairs: Vec<(String, String)> = vec![
            (tx_del.clone(), "<tx_id>".into()),
            (inv_del.clone(), "<invoice_id>".into()),
            (link_del.clone(), "<link_id>".into()),
            (owner_hex.clone(), "<created_by>".into()),
            (ack["op_id"].as_str().expect("op_id").to_string(), "<op_id>".into()),
            (ack["record_hash"].as_str().expect("record_hash").to_string(), "<record_hash>".into()),
            alias_num("created_at", ack["legs"][0]["created_at"].as_i64().expect("created_at").to_string().as_str()),
            alias_str("trashed_on", ack["legs"][0]["trashed_on"].as_str().expect("trashed_on").to_string().as_str()),
        ];
        write_or_compare("payment_link_delete.json", &normalize_json(&ack, &alias_refs(&pairs)));
    }
}
