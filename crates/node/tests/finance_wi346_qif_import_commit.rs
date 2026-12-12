#![cfg(feature = "module-finance")]
//! **WI 346 (F19e, G5d):** zápis QIF importu do knihy — splity, prevody,
//! idempotencia, undo. **OFX s FITID deduplikáciou je samostatné MR** tej
//! istej karty; tento súbor ho netestuje.
//!
//! Testy sú **cez REST** (celý router, JSON obálkou telom) — rovnaká vrstva
//! ako `finance_wi345_csv_import_commit.rs`, pretože kartou sledované
//! pravidlo je „commit prijíma QIF a zapisuje tou istou atomickou write-
//! cestou ako `.mmb` a CSV“.
//!
//! # Čo strážia (akceptačné kritériá karty, mená doslovne z jej vety)
//!
//! * `wi346_split_sedi_na_sucet_headeru_v_i64` — „QIF: splity sedia na súčet
//!   (i64)“
//! * `wi346_prevod_vytvori_transfer_link_na_dva_riadky` — „prevody vytvoria
//!   `transfer_link`“
//! * `wi346_druhy_commit_tejs_isteho_suboru_nula_riadkov` — „re-import = 0
//!   nových“
//! * `wi346_import_undo_funguje_na_qif_davke` — „`import/undo` funguje“
//! * `wi346_split_nezhoda_suctu_hlasia_cislo_zaznamu_a_nezapise_sa_nic` a
//!   ďalšie `…_hlasia_cislo_zaznamu…` — „chyby menovite s číslom záznamu“
//! * `wi346_commit_qif_nepotrebuje_novu_rutu` — hranica karty (spoločná
//!   commit cesta s CSV kartou)
//! * `wi346_fixtura_qif_import_commit_drzi_zivu_odpoved` (D-69)
//!
//! # Prečo číslo **záznamu** a nie číslo riadky
//!
//! QIF záznamy oddeľuje samostatná riadka `^` a parser ticho preskakuje
//! prázdne riadky aj `!` hlavičky — fyzická línia nie je tým, čo človek v
//! editore vidí ako záznam. Náhľad (WI 224) už preto čísluje záznamy
//! (`QifRowError::record_no`), takže commit hovorí **tým istým číslom ako
//! náhľad o tom istom súbore**. Testy to pinujú: súbor, kde je chybný druhý
//! blok až na fyzickej linii 8, musí povedať „záznam 2“.
//!
//! # Prečo tento súbor neobsahuje názvy MMEX tabuliek
//!
//! Clean-room stráž D-104/D-143 skenuje celý repozitár a vyžaduje `mmex` v
//! ceste každého sledovaného súboru, ktorý nesie MMEX schémové
//! identifikátory. QIF je textový formát bez MMEX schémy — tento súbor ich
//! nepotrebuje vôbec.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use node::api::SharedStore;
use node::modules::finance::{self, ROUTES, REST_RIGHTS};
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (vzor `finance_wi345_csv_import_commit.rs`) -------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi346-test-media")),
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

fn make_session(shared: &SharedStore, username: &str) -> ([u8; 32], String) {
    let seed = seed_for(username);
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let acc = s.create_account(username, DUMMY_PHC, now()).unwrap();
    s.attest_device_key(&acc.id, &DevicePublicKey::from_seed(&seed), "zariadenie-0", now())
        .unwrap();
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
        serde_json::from_slice(&bytes).unwrap_or_else(|e| panic!("nie JSON pre {method} {path}: {e}"))
    };
    (status, json)
}

/// Volanie s **raw bajtmi** telom — testuje vetvu, ktorá obálku **nevidia**
/// (hrubý QIF text).
async fn call_raw(
    app: &axum::Router,
    path: &str,
    token: Option<&str>,
    body: Vec<u8>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header("content-type", "application/octet-stream");
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    let req = builder.body(Body::from(body)).unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 26).await.unwrap();
    let json = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|e| panic!("nie JSON pre POST {path}: {e}"))
    };
    (status, json)
}

async fn create_book_as(app: &axum::Router, shared: &SharedStore, username: &str) -> (String, String) {
    let (_acc, token) = make_session(shared, username);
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

async fn make_account(app: &axum::Router, token: &str, book_id: &str, body: Value) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(token),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "ucet: {resp}");
    resp["account_id"].as_str().unwrap().to_string()
}

async fn make_category(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    name: &str,
    kind: &str,
    parent_id: Option<&str>,
) -> String {
    let mut body = json!({"name": name, "kind": kind});
    if let Some(p) = parent_id {
        body["parent_id"] = json!(p);
    }
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/categories"),
        Some(token),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kategoria {name}: {resp}");
    resp["category_id"].as_str().unwrap().to_string()
}

async fn make_payee(app: &axum::Router, token: &str, book_id: &str, name: &str) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/payees"),
        Some(token),
        Some(json!({"name": name})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "priemca {name}: {resp}");
    resp["payee_id"].as_str().unwrap().to_string()
}

/// Počty riadkov v **každej** tabuli, do ktorej QIF import siaha — dôkaz
/// idempotencie a atómovosti meraný na úložni, nie na odpovedi.
#[derive(Debug, PartialEq, Eq)]
struct Counts {
    account: i64,
    category: i64,
    payee: i64,
    txn: i64,
    split: i64,
    link: i64,
    applied: i64,
    records: i64,
}

fn counts(shared: &SharedStore) -> Counts {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let q = |sql: &str| -> i64 {
        s.read_conn()
            .query_row(sql, [], |row| row.get::<_, i64>(0))
            .expect("pocet riadkov")
    };
    Counts {
        account: q("SELECT COUNT(*) FROM fin_account"),
        category: q("SELECT COUNT(*) FROM fin_category"),
        payee: q("SELECT COUNT(*) FROM fin_payee"),
        txn: q("SELECT COUNT(*) FROM fin_transaction"),
        split: q("SELECT COUNT(*) FROM fin_tx_split"),
        link: q("SELECT COUNT(*) FROM fin_transfer_link"),
        applied: q("SELECT COUNT(*) FROM fin_applied_op"),
        records: q("SELECT COUNT(*) FROM records"),
    }
}

/// Zapisané položky: `(date, amount, account_id, category_id)`, radené podľa
/// sumy — dôkaz, že sa nezapísala ani jedna navyše a že i64 minor units
/// sedia na mierku účtu (D-35/D-75).
fn written_txns(shared: &SharedStore, book_id: &str) -> Vec<(String, i64, String, Option<String>)> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let mut stmt = s
        .read_conn()
        .prepare(
            "SELECT date, amount, account_id, category_id FROM fin_transaction \
             WHERE book_id = ?1 ORDER BY amount, date",
        )
        .expect("prepare");
    let rows = stmt
        .query_map([book_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })
        .expect("query");
    rows.collect::<rusqlite::Result<Vec<_>>>().expect("rows")
}

/// Riadky rozdelenia `(seq, amount, category_id)` — **súčet sa počíta v
/// i64**, nie v reťazci ani vo floate.
fn written_splits(shared: &SharedStore, book_id: &str) -> Vec<(i64, i64, Option<String>)> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let mut stmt = s
        .read_conn()
        .prepare("SELECT seq, amount, category_id FROM fin_tx_split WHERE book_id = ?1 ORDER BY seq")
        .expect("prepare");
    let rows = stmt
        .query_map([book_id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, Option<String>>(2)?)))
        .expect("query");
    rows.collect::<rusqlite::Result<Vec<_>>>().expect("rows")
}

/// Nohy väzby `(tx_id, link_id, other_tx_id)` — jeden riadok na **nohu**
/// (#3243), nie jeden na pár.
fn written_links(shared: &SharedStore, book_id: &str) -> Vec<(String, String, String)> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let mut stmt = s
        .read_conn()
        .prepare("SELECT tx_id, link_id, other_tx_id FROM fin_transfer_link WHERE book_id = ?1 ORDER BY tx_id")
        .expect("prepare");
    let rows = stmt
        .query_map([book_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))
        .expect("query");
    rows.collect::<rusqlite::Result<Vec<_>>>().expect("rows")
}

// --- QIF vstupy ------------------------------------------------------------

/// `!Type:Bank`, dva záznamy. Dátum `MM/DD/YYYY` je koreň QIF a default
/// stroja (WI 224), preto ho testy neprehlasujú.
const QIF_BANK: &str = "!Type:Bank\n\
                        D12/31/2025\n\
                        T-1250.00\n\
                        PPekáreň\n\
                        Mrožky\n\
                        LPotraviny\n\
                        ^\n\
                        D01/06/2026\n\
                        T1500.00\n\
                        LPríjem\n\
                        ^\n";

/// Obálka: `file` je **hex** (precedens WI 345 a `finance_backup`). QIF
/// potrebuje `account_id` — súbor cieľový účet neobsahuje.
fn envelope(qif: &str, account_id: &str) -> Value {
    json!({
        "file": to_hex_local(qif.as_bytes()),
        "account_id": account_id,
    })
}

async fn commit(app: &axum::Router, token: &str, book_id: &str, body: Value) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(token),
        Some(body),
    )
    .await
}

async fn undo(app: &axum::Router, token: &str, book_id: &str, batch: &str) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/import/undo"),
        Some(token),
        Some(json!({"batch_id": batch})),
    )
    .await
}

/// Kniha: účty `Bežný` (EUR/2), `Termínovaný` (EUR/2 — cieľ prevodov),
/// `JPY` (JPY/0 — nezhoditeľná miera), kategórie `Potraviny`,
/// `Potraviny:Poštovné`, `Nájom`, `Príjem` a príjemca `Pekáreň`.
struct Setup {
    book_id: String,
    token: String,
}

async fn setup(shared: &SharedStore, app: &axum::Router, user: &str) -> Setup {
    let (book_id, token) = create_book_as(app, shared, user).await;
    make_account(
        app,
        &token,
        &book_id,
        json!({"name": "Bežný", "type": "checking", "currency": "EUR"}),
    )
    .await;
    make_account(
        app,
        &token,
        &book_id,
        json!({"name": "Termínovaný", "type": "term_deposit", "currency": "EUR"}),
    )
    .await;
    make_account(
        app,
        &token,
        &book_id,
        json!({"name": "JPY", "type": "checking", "currency": "JPY", "currency_scale": 0}),
    )
    .await;
    make_account(
        app,
        &token,
        &book_id,
        json!({"name": "Sporiteľňa", "type": "credit_card", "currency": "EUR"}),
    )
    .await;
    let potraviny = make_category(app, &token, &book_id, "Potraviny", "expense", None).await;
    make_category(app, &token, &book_id, "Poštovné", "expense", Some(&potraviny)).await;
    make_category(app, &token, &book_id, "Nájom", "expense", None).await;
    make_category(app, &token, &book_id, "Príjem", "income", None).await;
    make_payee(app, &token, &book_id, "Pekáreň").await;
    Setup { book_id, token }
}

/// Účet, do ktorého test zapisuje — QIF ho **vždy** menuje v obálke, lebo
/// súbor ho neobsahuje.
async fn main_account(app: &axum::Router, s: &Setup) -> String {
    let (status, resp) = call(
        app,
        Method::GET,
        &format!("/m/finance/books/{}/accounts", s.book_id),
        Some(&s.token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "zoznam účtov: {resp}");
    resp["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|a| a["name"].as_str() == Some("Bežný"))
        .unwrap_or_else(|| panic!("účet Bežný v zozname nie je: {resp}"))["account_id"]
        .as_str()
        .unwrap()
        .to_string()
}

// ---------------------------------------------------------------------------
// (1) ZÁPIS: QIF commit zapisuje tou istou atomickou write-cestou
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi346_commit_qif_zapise_transakcie_cez_rovnaku_write_cestu() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346-write").await;
    let account = main_account(&app, &s).await;
    let before = counts(&shared);

    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(QIF_BANK, &account)).await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    assert_eq!(resp["detected_format"], json!("qif"));
    assert_eq!(resp["qif_type"], json!("Bank"), "!Type: sa vracia");
    assert_eq!(resp["applied"], json!(2), "dva záznamy = dve operácie");
    assert_eq!(resp["skipped_already_applied"], json!(0));
    assert_eq!(resp["ops_total"], json!(2));
    assert_eq!(resp["per_table"]["fin_transaction"], json!(2));
    assert_eq!(resp["records_total"], json!(2));
    assert_eq!(resp["duplicate_records_skipped"], json!(0));
    assert_eq!(resp["account_id"], json!(account), "cieľový účet z obálky");
    assert_eq!(resp["currency_scale"], json!(2), "mierku diktuje účet (D-75)");
    assert_eq!(resp["not_imported"], json!({}));
    assert!(resp["batch"].as_str().unwrap().len() == 36, "batch uuid: {resp}");
    assert_eq!(resp["size_bytes"], json!(QIF_BANK.len()));

    let after = counts(&shared);
    assert_eq!(after.txn, before.txn + 2, "fin_transaction");
    assert_eq!(after.applied, before.applied + 2, "fin_applied_op per op_id");
    assert_eq!(after.records, before.records + 2, "records (ledger kanál knihy)");
    assert_eq!(after.account, before.account, "účet import nezakladá");
    assert_eq!(after.category, before.category, "kategóriu rezervuje menom");
    assert_eq!(after.payee, before.payee, "príjemcu rezervuje menom");

    // i64 **minor units v miere účtu** (D-35/D-75): −1250,00 → −125000.
    let rows = written_txns(&shared, &s.book_id);
    assert_eq!(rows.len(), 2);
    assert_eq!((rows[0].1, rows[0].0.as_str()), (-125000, "2025-12-31"));
    assert_eq!((rows[1].1, rows[1].0.as_str()), (150000, "2026-01-06"));
    assert!(rows[0].3.is_some(), "kategóriu resolve na UUID");
    assert!(
        rows.iter().all(|r| r.2 == account),
        "oba záznamy patria účtu z obálky: {rows:?}"
    );
}

#[tokio::test]
async fn wi346_cash_a_ccard_zapisuju_do_uctu_obalky() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346-types").await;
    let account = main_account(&app, &s).await;

    for (qif_type, text) in [("Cash", "-35.50"), ("CCard", "-99.90")] {
        let qif = format!("!Type:{qif_type}\nD01/05/2026\nT{text}\nLPotraviny\n^\n");
        let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(&qif, &account)).await;
        assert_eq!(status, StatusCode::OK, "{qif_type}: {resp}");
        assert_eq!(resp["qif_type"], json!(qif_type), "karta menuje Bank/Cash/CCard");
        assert_eq!(resp["applied"], json!(1), "{qif_type}: {resp}");
    }
    let rows = written_txns(&shared, &s.book_id);
    let amounts: Vec<i64> = rows.iter().map(|r| r.1).collect();
    assert_eq!(amounts, vec![-9990, -3550], "oba typy idú do účtu obálky");
    assert!(rows.iter().all(|r| r.2 == account));
}

// ---------------------------------------------------------------------------
// (2) Splity: „splity sedia na súčet (i64)“
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi346_split_sedi_na_sucet_headeru_v_i64() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346-split").await;
    let account = main_account(&app, &s).await;

    // −100,00 + −120,00 = −220,00 = T (presne, nie po floatu)
    let qif = "!Type:Bank\n\
               D01/05/2026\n\
               T-220.00\n\
               PPekáreň\n\
               SPotraviny:Poštovné\n\
               -100.00\n\
               SNájom\n\
               -120.00\n\
               ^\n";
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(qif, &account)).await;
    assert_eq!(status, StatusCode::OK, "odpoveď: {resp}");
    assert_eq!(resp["applied"], json!(1), "hlavička je JEDNA operácia");
    assert_eq!(resp["per_table"]["fin_tx_split"], json!(2));
    assert_eq!(resp["splits"], json!(2));

    let rows = written_txns(&shared, &s.book_id);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1, -22000, "hlavička v i64 minor units");
    assert_eq!(rows[0].3, None, "split XOR kategória hlavičky");

    let splits = written_splits(&shared, &s.book_id);
    assert_eq!(splits.len(), 2);
    let sum: i64 = splits.iter().map(|(_, amount, _)| amount).sum();
    assert_eq!(sum, -22000, "SUM(split.amount) == header.amount (i64)");
    assert_eq!(sum, rows[0].1, "rovnaké i64, nie dve čísla");
    assert_eq!(splits[0].0, 1, "seq je 1-based poradie zo súboru");
    assert_eq!(splits[1].0, 2);
    assert!(splits.iter().all(|(_, _, cat)| cat.is_some()), "riadok splitu má kategóriu");
    assert_eq!(counts(&shared).category, 4, "kategórie sa nezakladajú");
}

#[tokio::test]
async fn wi346_split_nezhoda_suctu_hlasia_cislo_zaznamu_a_nezapise_sa_nic() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346-split-bad").await;
    let account = main_account(&app, &s).await;
    let before = counts(&shared);

    // záznam 1 je v poriadku, záznam 2 má split, ktorý nesedí na T
    let qif = "!Type:Bank\n\
               D01/01/2026\n\
               T10.00\n\
               LPotraviny\n\
               ^\n\
               \n\
               D01/05/2026\n\
               T-220.00\n\
               SPotraviny\n\
               -100.00\n\
               SNájom\n\
               -121.00\n\
               ^\n";
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(qif, &account)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "menovitá chyba: {resp}");
    assert_eq!(resp["code"], json!("import_qif_record_invalid"));
    let error = resp["error"].as_str().unwrap();
    assert!(error.contains("záznam 2"), "číslo ZÁZNAMU, nie riadky: {error}");
    assert!(error.contains("qif_split_mismatch"), "kód zo stroja QIF: {error}");
    // **D-127:** veta je doménová, nie názov schémy.
    assert!(!error.contains("fin_"), "veta nesmie niesť názvy schémy: {error}");
    assert_eq!(counts(&shared), before, "atómovosť: nezapíše sa ani platný záznam 1");
    assert_eq!(written_txns(&shared, &s.book_id).len(), 0);
}

#[tokio::test]
async fn wi346_split_s_jednym_riadkom_hlasia_menovito_a_nezapise_sa_nic() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346-split-one").await;
    let account = main_account(&app, &s).await;
    let before = counts(&shared);

    let qif = "!Type:Bank\nD01/05/2026\nT-100.00\nSPotraviny\n-100.00\n^\n";
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(qif, &account)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{resp}");
    let error = resp["error"].as_str().unwrap();
    assert!(error.contains("záznam 1") && error.contains("qif_split_too_few"), "{error}");
    assert_eq!(counts(&shared), before);
}

#[tokio::test]
async fn wi346_split_s_nulovou_ciarou_hlasia_menovito_a_nezapise_sa_nic() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346-split-zero").await;
    let account = main_account(&app, &s).await;
    let before = counts(&shared);

    let qif = "!Type:Bank\nD01/05/2026\nT-220.00\nSNájom\n0.00\nSPotraviny\n-220.00\n^\n";
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(qif, &account)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{resp}");
    let error = resp["error"].as_str().unwrap();
    assert!(error.contains("záznam 1") && error.contains("qif_split_row_zero"), "{error}");
    assert_eq!(counts(&shared), before);
}

#[tokio::test]
async fn wi346_split_na_prevode_hlasia_menovito_s_cislom_zaznamu() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346-split-transfer").await;
    let account = main_account(&app, &s).await;
    let before = counts(&shared);

    // `L[účet]` (prevod) a zároveň `S` (rozdelenie): nohy prevodu nie sú
    // hlavička so splitmi a ticho zahodiť split je zakázané.
    let qif = "!Type:Bank\nD01/05/2026\nT-100.00\nL[Termínovaný]\nSPotraviny\n-100.00\n^\n";
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(qif, &account)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{resp}");
    let error = resp["error"].as_str().unwrap();
    assert!(
        error.contains("záznam 1") && error.contains("qif_split_on_transfer_unsupported"),
        "{error}"
    );
    assert_eq!(counts(&shared), before);
}

// ---------------------------------------------------------------------------
// (3) Prevody: „prevody vytvoria transfer_link“
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi346_prevod_vytvori_transfer_link_na_dva_riadky() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346-transfer").await;
    let account = main_account(&app, &s).await;

    let qif = "!Type:Bank\nD01/05/2026\nT-500.00\nL[Termínovaný]\nPPekáreň\n^\n";
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(qif, &account)).await;
    assert_eq!(status, StatusCode::OK, "odpoveď: {resp}");
    assert_eq!(resp["applied"], json!(2), "prevod = dva legy");
    assert_eq!(resp["transfers"], json!(1));
    assert_eq!(resp["ops_total"], json!(2));
    assert_eq!(resp["per_table"]["fin_transfer_link"], json!(2), "väzba = DVA riadky (#3243)");

    let after = counts(&shared);
    assert_eq!(after.txn, 2, "dva legy, nie jedna transakcia");
    assert_eq!(after.link, 2, "jeden pár = dva riadky nôh");

    let rows = written_txns(&shared, &s.book_id);
    assert_eq!(rows[0].1, -50000, "noha zdroja");
    assert_eq!(rows[1].1, 50000, "noha cieľa má opačné znamienko");
    assert_eq!(rows[0].2, account, "zdrojová noha patrí účtu obálky");
    assert_ne!(rows[0].2, rows[1].2, "nohy patria dvom účtom");
    assert!(rows[0].3.is_none() && rows[1].3.is_none(), "prevod nemá kategóriu");

    let links = written_links(&shared, &s.book_id);
    assert_eq!(links.len(), 2);
    assert_eq!(links[0].1, links[1].1, "pár zdieľa link_id");
    assert_eq!(links[0].2, links[1].0, "nohy sa odkazujú navzájom");
    // `link_id` je deterministické UUIDv5 zo zoradeného páru — tá istá
    // derivácia ako vo write-cestě `.mmb` (D-37).
    let expected = finance::transfer_link::link_id(&s.book_id, &links[0].0, &links[0].2);
    assert_eq!(links[0].1, expected, "kanonická derivácia väzby");
}

#[tokio::test]
async fn wi346_prevod_do_uctu_s_mierkou_0_hlasia_nezhoditelnu_mieru() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346-transfer-scale").await;
    let account = main_account(&app, &s).await;
    let before = counts(&shared);

    // JPY účet má mierku 0 — −12,50 sa v nej nedá vyjadriť bez zaokrúhlenia.
    let qif = "!Type:Bank\nD01/05/2026\nT-12.50\nL[JPY]\n^\n";
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(qif, &account)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{resp}");
    let error = resp["error"].as_str().unwrap();
    assert!(
        error.contains("záznam 1") && error.contains("qif_transfer_scale_unrepresentable"),
        "zaokrúhlenie je zakázané (D-35): {error}"
    );
    assert_eq!(counts(&shared), before, "nezapíše sa nič");
}

#[tokio::test]
async fn wi346_prevod_na_neexistujuci_ucet_hlasia_cislo_zaznamu() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346-transfer-missing").await;
    let account = main_account(&app, &s).await;
    let before = counts(&shared);

    let qif = "!Type:Bank\nD01/05/2026\nT-50.00\nL[Nejaky]\n^\n";
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(qif, &account)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{resp}");
    let error = resp["error"].as_str().unwrap();
    assert!(
        error.contains("záznam 1") && error.contains("qif_transfer_account_not_found"),
        "{error}"
    );
    assert_eq!(counts(&shared), before, "účet import nezakladá");
}

#[tokio::test]
async fn wi346_prevod_na_nejednoznaczny_nazov_uctu_hlasia_menovito() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346-transfer-ambiguous").await;
    let account = main_account(&app, &s).await;

    // Index `fin_account_name_live` je case-sensitive, hľadanie je
    // case-insensitive (rovnako ako príjemcovia) → dva živé účty, ktoré QIF
    // názvom rozlíšiť nedokáže.
    make_account(
        &app,
        &s.token,
        &s.book_id,
        json!({"name": "termínovaný", "type": "credit_card", "currency": "EUR"}),
    )
    .await;

    let before = counts(&shared);
    let qif = "!Type:Bank\nD01/05/2026\nT-50.00\nL[Termínovaný]\n^\n";
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(qif, &account)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{resp}");
    let error = resp["error"].as_str().unwrap();
    assert!(
        error.contains("záznam 1") && error.contains("qif_transfer_account_ambiguous"),
        "nejednoznačnosť nie je tichý výber: {error}"
    );
    assert_eq!(counts(&shared), before);
}

// ---------------------------------------------------------------------------
// (4) Idempotencia, duplikáty, undo
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi346_druhy_commit_tejs_isteho_suboru_nula_riadkov() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346-reimport").await;
    let account = main_account(&app, &s).await;

    let qif = "!Type:Bank\nD01/05/2026\nT-10.00\nLPotraviny\n^\n\
               D01/06/2026\nT-20.00\nL[Termínovaný]\n^\n";
    let (status, first) = commit(&app, &s.token, &s.book_id, envelope(qif, &account)).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["applied"], json!(3), "2 záznamy, prevod = 2 legy");
    let after_first = counts(&shared);
    assert_eq!(after_first.txn, 3);

    let (status, second) = commit(&app, &s.token, &s.book_id, envelope(qif, &account)).await;
    assert_eq!(status, StatusCode::OK, "re-import: {second}");
    assert_eq!(second["applied"], json!(0), "re-import = 0 nových");
    assert_eq!(second["skipped_already_applied"], json!(3), "skipped = počty, nie tvrdenie");
    assert_eq!(second["file_fingerprint"], first["file_fingerprint"], "fingerprint zdroja");
    assert_ne!(second["batch"], first["batch"], "dávka je nová, obsah nie");
    assert_eq!(counts(&shared), after_first, "žiadna tabuľa sa nezmenila");
}

#[tokio::test]
async fn wi346_duplikatny_zaznam_v_subore_sa_nezapise_druhykrat() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346-dup").await;
    let account = main_account(&app, &s).await;

    // dva úplne rovnaké záznamy + jeden odlišný
    let qif = "!Type:Bank\nD01/05/2026\nT-10.00\nPPekáreň\nMLunch\nLPotraviny\n^\n\
               D01/05/2026\nT-10.00\nPPekáreň\nMLunch\nLPotraviny\n^\n\
               D01/06/2026\nT-11.00\nPPekáreň\nMLunch\nLPotraviny\n^\n";
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(qif, &account)).await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    assert_eq!(resp["records_total"], json!(3));
    assert_eq!(resp["duplicate_records_skipped"], json!(1), "duplikát sa počíta menovito");
    assert_eq!(resp["applied"], json!(2));
    assert_eq!(counts(&shared).txn, 2);
}

#[tokio::test]
async fn wi346_duplikat_mensi_sa_len_rovnaky_vztah_duplikatu() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346-dup-key").await;
    let account = main_account(&app, &s).await;

    // Dva prevody s tou istou hlavičkou (dátum, suma, príjemca, poznámka) a
    // **rôznym cieľom** nie sú duplikát: identita QIF záznamu nesie aj cieľ
    // prevodu, inak by sa jeden stratil ticho.
    let qif = "!Type:Bank\nD01/05/2026\nT-50.00\nPPekáreň\nMx\nL[Termínovaný]\n^\n\
               D01/05/2026\nT-50.00\nPPekáreň\nMx\nL[Sporiteľňa]\n^\n";
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(qif, &account)).await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    assert_eq!(resp["duplicate_records_skipped"], json!(0), "iný cieľ = iný záznam");
    assert_eq!(resp["applied"], json!(4), "dva prevody = štyri nohy");
    assert_eq!(counts(&shared).txn, 4);
}

#[tokio::test]
async fn wi346_import_undo_funguje_na_qif_davke() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346-undo").await;
    let account = main_account(&app, &s).await;

    // jedna dávka naraz: split aj prevod — undo musí zvládnuť obe
    let qif = "!Type:Bank\nD01/05/2026\nT-220.00\nSPotraviny\n-100.00\nSNájom\n-120.00\n^\n\
               D01/06/2026\nT-500.00\nL[Termínovaný]\n^\n";
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(qif, &account)).await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    let batch = resp["batch"].as_str().unwrap().to_string();
    let after_commit = counts(&shared);
    assert_eq!(after_commit.txn, 3, "hlavička splitu + dve nohy");
    assert_eq!(after_commit.split, 2);
    assert_eq!(after_commit.link, 2);

    let (status, undone) = undo(&app, &s.token, &s.book_id, &batch).await;
    assert_eq!(status, StatusCode::OK, "undo QIF dávky: {undone}");
    assert_eq!(undone["batch"], json!(batch), "undo vráti dávku");
    assert_eq!(undone["compensated"], resp["ops_total"], "kompenzácia = všetky operácie dávky");
    assert_eq!(undone["targets"].as_array().unwrap().len(), 3);

    let after_undo = counts(&shared);
    assert_eq!(after_undo.txn, 0, "hlavička aj nohy sú preč");
    assert_eq!(after_undo.split, 0, "riadky splitu zmizeli s hlavičkou");
    assert_eq!(after_undo.link, 0, "pár nôh sa zrušil ako pár (#3243)");
    assert_eq!(written_links(&shared, &s.book_id).len(), 0);

    // druhý undo je retry, nie druhá pravda
    let (status, again) = undo(&app, &s.token, &s.book_id, &batch).await;
    assert_eq!(status, StatusCode::OK, "druhý undo: {again}");
    assert_eq!(again["compensated"], json!(0));
    assert_eq!(counts(&shared), after_undo, "úložňa sa neposunula");
}

// ---------------------------------------------------------------------------
// (5) Chyby menovite s číslom záznamu, dispatch, spätná kompatibilita
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi346_zly_datum_hlasia_cislo_zaznamu_a_nezapise_sa_nic() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346-date").await;
    let account = main_account(&app, &s).await;
    let before = counts(&shared);

    // druhý blok začína až na fyzickej linii 8, ale je to ZÁZNAM 2 —
    // prázdne riadky parser preskakuje a `^` nie je riadok záznamu
    let qif = "!Type:Bank\nD01/05/2026\nT-10.00\nLPotraviny\n^\n\n\nD 13. ledna\nT-20.00\n^\n";
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(qif, &account)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{resp}");
    assert_eq!(resp["code"], json!("import_qif_record_invalid"));
    let error = resp["error"].as_str().unwrap();
    assert!(error.contains("záznam 2") && error.contains("qif_bad_date"), "{error}");
    assert_eq!(counts(&shared), before);
}

#[tokio::test]
async fn wi346_chybajuca_kategoria_hlasia_cislo_zaznamu() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346-category").await;
    let account = main_account(&app, &s).await;
    let before = counts(&shared);

    let qif = "!Type:Bank\nD01/05/2026\nT-10.00\nLNeznama\n^\n";
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(qif, &account)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{resp}");
    let error = resp["error"].as_str().unwrap();
    assert!(error.contains("záznam 1") && error.contains("csv_category_not_found"), "{error}");
    assert_eq!(counts(&shared), before, "kategóriu import nezakladá");
}

#[tokio::test]
async fn wi346_chybajuci_prijemca_hlasia_cislo_zaznamu() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346-payee").await;
    let account = main_account(&app, &s).await;
    let before = counts(&shared);

    let qif = "!Type:Bank\nD01/05/2026\nT-10.00\nPNeznama\nLPotraviny\n^\n";
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(qif, &account)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{resp}");
    let error = resp["error"].as_str().unwrap();
    assert!(error.contains("záznam 1") && error.contains("csv_payee_not_found"), "{error}");
    assert_eq!(counts(&shared), before, "príjemcu import nezakladá");
}

#[tokio::test]
async fn wi346_hruby_qif_text_stale_hlasia_import_format_unsupported() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi346-raw").await;
    let before = counts(&shared);

    // QIF **bez obálky** nemá kanál pre cieľový účet → ostáva na vetve
    // `import_format_unsupported`, teda na tom istom mieste ako hrubý CSV
    // text (stráž WI 255/345 sa tým nemení).
    let qif = "!Type:Bank\nD01/05/2026\nT-10.00\nLPotraviny\n^\n";
    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        qif.as_bytes().to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "hrubý QIF: {resp}");
    assert_eq!(resp["code"], json!("import_format_unsupported"));
    assert!(resp["error"].as_str().unwrap().contains("qif"), "veta menuje formát: {resp}");
    assert_eq!(counts(&shared), before, "db sa nezmení");
}

#[tokio::test]
async fn wi346_csv_obalka_si_qif_vetva_neprezeme() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346-csv-coexist").await;
    let account = main_account(&app, &s).await;

    // CSV telesá ostávajú na CSV vetve: QIF `parse_envelope` vráti `None`,
    // lebo dekódovaný súbor nezačína `!Type:`.
    let csv = "Dátum;Príjemca;Suma;Kategória\n2026-01-05;Pekáreň;-12,50;Potraviny\n";
    let body = json!({
        "file": to_hex_local(csv.as_bytes()),
        "account_id": account,
        "delimiter": ";",
        "decimal_sep": ",",
    });
    let (status, resp) = commit(&app, &s.token, &s.book_id, body).await;
    assert_eq!(status, StatusCode::OK, "CSV vetva: {resp}");
    assert_eq!(resp["detected_format"], json!("csv"));
    assert_eq!(resp["applied"], json!(1));
}

#[tokio::test]
async fn wi346_obalka_odmieta_nezname_kluce_a_mierku_uctu() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346-keys").await;
    let account = main_account(&app, &s).await;
    let before = counts(&shared);

    let qif = "!Type:Bank\nD01/05/2026\nT-10.00\nLPotraviny\n^\n";
    for (key, value) in [
        ("delimiter", json!(";")),
        ("mapping", json!({"date": "D"})),
        ("header_rows", json!(1)),
        ("currency_scale", json!(4)),
    ] {
        let mut body = envelope(qif, &account);
        body[key] = value.clone();
        let (status, resp) = commit(&app, &s.token, &s.book_id, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{key}: {resp}");
        assert_eq!(resp["code"], json!("import_commit_envelope_invalid"), "{key}");
    }
    assert_eq!(counts(&shared), before);

    // Neexistujúci účet → 404 `account_not_found` (tá istá abeceda ako brána
    // a ako CSV vetva).
    let ghost = "00000000-0000-4000-8000-000000000000";
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(qif, ghost)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "cudzí účet: {resp}");
    assert_eq!(resp["code"], json!("account_not_found"));
    assert_eq!(counts(&shared), before);
}

#[tokio::test]
async fn wi346_nahlad_a_commit_hovoria_to_iste_o_tom_istom_subore() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346-parity").await;
    let account = main_account(&app, &s).await;

    // Náhľadová ruta (WI 251) a commit musia o tom istom súbore tvrdiť to
    // isté — inak náhľad klame o tom, čo import urobí.
    let qif = "!Type:Bank\nD01/05/2026\nT-220.00\nSPotraviny\n-100.00\nSNájom\n-121.00\n^\n";
    let preview_url = format!("/m/finance/books/{}/import/preview", s.book_id);
    // Náhľad (WI 251) berie **raw bajty** — to je ten istý súbor, nie obálka.
    let (status, resp) = call_raw(&app, &preview_url, Some(&s.token), qif.as_bytes().to_vec()).await;
    assert_eq!(status, StatusCode::OK, "náhľad: {resp}");
    assert_eq!(resp["detected_format"], json!("qif"));
    assert_eq!(resp["preview"]["errors"][0]["code"], json!("qif_split_mismatch"));
    assert_eq!(resp["preview"]["errors"][0]["record_no"], json!(1));

    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(qif, &account)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "commit: {resp}");
    let error = resp["error"].as_str().unwrap();
    assert!(error.contains("qif_split_mismatch"), "rovnaký kód ako náhľad: {error}");
    assert!(error.contains("záznam 1"), "rovnaké číslo záznamu ako náhľad: {error}");
}

#[tokio::test]
async fn wi346_prava_sa_nemenia_citatel_zapisovat_nemoze() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346-rights").await;
    let account = main_account(&app, &s).await;

    // Čitateľ knihy: QIF vetva je tá istá ruta s tým istým `require_manager`
    // (WI 255) — nový formát nesmie priniesť nové právo.
    let (_reader, reader_token) = make_session(&shared, "wi346-reader");
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{}/members", s.book_id),
        Some(&s.token),
        Some(json!({"account": "wi346-reader", "role": "reader"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "member reader: {body}");
    let before = counts(&shared);

    let (status, resp) = commit(
        &app,
        &reader_token,
        &s.book_id,
        envelope(QIF_BANK, &account),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "čitateľ nezapisuje: {resp}");
    assert_eq!(resp["code"], json!("not_manager"));
    assert_eq!(counts(&shared), before);
}

// ---------------------------------------------------------------------------
// (6) Kontraktová fixtúra (D-69) — generovaná z živého handleru
// ---------------------------------------------------------------------------

fn contracts_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../contracts/finance")
        .canonicalize()
        .unwrap_or_else(|_| panic!("adresár contracts/finance musí existovať"))
}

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
        std::fs::write(&path, &want).expect("zapis fixtúry");
        return;
    }
    let old = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("chýba kontraktová fixtúra {} — spusti UPDATE_CONTRACTS=1", path.display()));
    assert_eq!(old, want, "kontrakt {} sa líši od fixtúry", name);
}

/// Fixtúrny súbor obsahuje všetky tri tvary naraz: bežný záznam s `N`
/// (číslo položky, ktoré sa nezapisuje), split a prevod.
const QIF_FIXTURA: &str = "!Type:Bank\n\
                          D12/31/2025\n\
                          T-1250.00\n\
                          PPekáreň\n\
                          Mrožky\n\
                          LPotraviny\n\
                          N101\n\
                          ^\n\
                          D01/05/2026\n\
                          T-220.00\n\
                          SPotraviny:Poštovné\n\
                          -100.00\n\
                          SNájom\n\
                          -120.00\n\
                          ^\n\
                          D01/06/2026\n\
                          T-500.00\n\
                          L[Termínovaný]\n\
                          ^\n";

#[tokio::test]
async fn wi346_fixtura_qif_import_commit_drzi_zivu_odpoved() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346-fixtura").await;
    let account = main_account(&app, &s).await;

    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(QIF_FIXTURA, &account)).await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    // Aliasujú sa len UUID hodnoty; mená polí, typy a **hodnoty** sa strážia.
    let pinned = normalize_json(
        &resp,
        &[
            (s.book_id.as_str(), "<book_id>"),
            (account.as_str(), "<account_id>"),
            (resp["batch"].as_str().unwrap(), "<batch_id>"),
        ],
    );
    write_or_compare("qif_import_commit.json", &pinned);
}

// ---------------------------------------------------------------------------
// (7) Deklarácia: nová ruta **nepribudla** (stráž ROUTES/REST_RIGHTS)
// ---------------------------------------------------------------------------

#[test]
fn wi346_commit_qif_nepotrebuje_novu_rutu() {
    let paths: Vec<&str> = ROUTES.iter().map(|(p, _)| *p).collect();
    let import: Vec<&str> = paths.iter().copied().filter(|p| p.contains("/import/")).collect();
    // Nameraný stav: preview, commit, undo + **convert (WI 555, F21-B)** —
    // WI 346 nepridal žiadnu routu; WI 555 pridal `import/convert`
    // (aditívne, D-69), pin sa aktualizuje nad ním. **+ report (WI 567,
    // MYHSN-101 — aditívne, D-69; zámerná ruta per karta WI 567 / audit
    // #7126)** — mechanický posun počtu o 1, ÚČEL testu ostáva: WI 346
    // (QIF commit cez existujúcu rutu) nepridal žiadnu novú rutu.
    assert_eq!(import.len(), 5, "import routy: {import:?}");
    assert!(paths.contains(&"/m/finance/books/{b}/import/commit"));
    assert!(paths.contains(&"/m/finance/books/{b}/import/convert"));
    assert!(paths.contains(&"/m/finance/books/{b}/import/report/{batch_id}"));

    let rights: Vec<&str> = REST_RIGHTS.iter().map(|r| r.path).collect();
    assert_eq!(
        rights.iter().filter(|p| p.contains("/import/")).count(),
        5,
        "REST_RIGHTS pre import sa nesmú líšiť od ROUTES"
    );
}
