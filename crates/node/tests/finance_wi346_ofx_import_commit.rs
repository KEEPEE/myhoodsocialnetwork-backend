#![cfg(feature = "module-finance")]
//! **WI 346 rez 2 (F19e, G5d):** zápis OFX importu do knihy — **FITID ako
//! kľúč duplicity**, idempotencia, undo. QIF polovica tej istej karty je
//! mergenutá (MR 130!230), CSV zapisuje od WI 345; tento súbor testuje OFX
//! vetvu `import/commit`.
//!
//! Testy sú **cez REST** (celý router, JSON obálkou telom) — rovnaká vrstva
//! ako `finance_wi345_csv_import_commit.rs` a
//! `finance_wi346_qif_import_commit.rs`, pretože kartou sledované pravidlo
//! je „commit prijíma OFX a zapisuje tou istou atomickou write-cestou ako
//! `.mmb`, CSV a QIF“.
//!
//! # Čo strážia (akceptačné kritériá karty, mená doslovne z jej vety)
//!
//! * `wi346_ofx_rovaky_fitid_z_druheho_suboru_sa_nezapise` — „OFX: rovnaký
//!   FITID druhýkrát sa nezapíše“
//! * `wi346_ofx_druhy_commit_tejs_isteho_suboru_nula_riadkov` — „re-import =
//!   0 nových“ (v `fin_transaction` **aj** v logových tabuľkách)
//! * `wi346_import_undo_funguje_na_ofx_davke` — „`import/undo` funguje“
//! * `wi346_ofx_chybny_zaznam_hlasia_cislo_zaznamu_a_nezapise_sa_nic` a
//!   ďalšie `…_hlasia_cislo_zaznamu…` — „chyby menovite s číslom záznamu“
//! * `wi346_ofx_commit_nepotrebuje_novu_rutu` — hranica karty (spoločná
//!   commit cesta s CSV kartou)
//! * `wi346_ofx_fixtura_ofx_import_commit_drzi_zivu_odpoved` (D-69)
//!
//! # Prečo číslo **záznamu** a nie číslo riadky
//!
//! OFX záznam je blok `STMTTRN`, nie riadok — SGML má každý údaj na
//! samostatnej riadke a XML môže mať celý blok na jednej. Náhľad (WI 228)
//! už preto čísluje záznamy (`OfxRowError::record_no`), takže commit hovorí
//! **tým istým číslom ako náhľad o tom istom súbore**. Testy to pinujú.
//!
//! # Kde sa meria dedup (a prečo to nie je marker `fin_applied_op`)
//!
//! `wi346_ofx_rovaky_fitid_z_druheho_suboru_sa_nezapise` zámerne posiela
//! **iný súbor** (iný `DTSERVER`, iná suma) s tým istým FITID a pinuje, že
//! `file_fingerprint` sa líši. Práve tým dokazuje, že rozhodla deduplikácia
//! podľa FITID, nie idempotentný marker: marker je viazaný na odtlačok
//! obsahu (WI 254) a druhý súbor by ním nepreskočil — bez FITID dedupu by
//! padol na `UNIQUE` (doložené `mmex_mapping.rs:6439`).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use node::api::SharedStore;
use node::modules::finance::{ROUTES, REST_RIGHTS};
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (vzor `finance_wi346_qif_import_commit.rs`) -------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi346r2-test-media")),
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
/// (hrubý OFX text bez `account_id`).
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
) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/categories"),
        Some(token),
        Some(json!({"name": name, "kind": kind})),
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

/// Vlastná transakcia používateľa — dôkaz, že `import/undo` zmazalo **len**
/// dávku a nie to, čo do knihy napísal človek.
async fn make_txn(app: &axum::Router, token: &str, book_id: &str, account_id: &str) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(token),
        Some(json!({
            "account_id": account_id,
            "date": "2026-02-01",
            "amount": "-42.00",
            "note": "rucne zadana",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "transakcia: {resp}");
    resp["tx_id"].as_str().unwrap().to_string()
}

/// Počty riadkov v **každej** tabuli, do ktorej OFX import siaha — dôkaz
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

/// Riadok `fin_transaction` tak, ako ho test číta:
/// `(date, amount, account_id, category_id, payee_id, note)`. Alias nie je
/// kozmetika — šesticu by inak clippy označil za príliš zložitý typ.
type TxnRow = (String, i64, String, Option<String>, Option<String>, String);

/// Zapisané položky radené podľa sumy — dôkaz, že sa nezapísala ani jedna
/// navyše a že i64 minor units sedia na mierku účtu (D-35/D-75).
fn written_txns(shared: &SharedStore, book_id: &str) -> Vec<TxnRow> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let mut stmt = s
        .read_conn()
        .prepare(
            "SELECT date, amount, account_id, category_id, payee_id, note FROM fin_transaction \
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
                r.get::<_, Option<String>>(4)?,
                r.get::<_, String>(5)?,
            ))
        })
        .expect("query");
    rows.collect::<rusqlite::Result<Vec<_>>>().expect("rows")
}

// --- OFX vstupy -------------------------------------------------------------
//
// Textové tvary (SGML 1.x aj XML 2.x) sú **inline**, rovnako ako v
// `finance_wi228_ofx_preview.rs` — v repozitári nie sú žiadne `.ofx`
// súbory a tento rez ich nepridáva.

/// OFX 1.x (SGML) obálka; `body` sú bloky `STMTTRN`.
fn sgml(body: &str) -> String {
    format!(
        "OFXHEADER:100\nDATA:OFX SGML\nSECURITY:NONE\nENCODING:UTF-8\nVERSION:100\n\
         OLDFILEUID:NONE\nNEWFILEUID:NONE\n\n<OFX>\n<SIGNONMSGSRSV1>\n<SONRS>\n<STATUS>\n\
         <CODE>0\n<SEVERITY>INFO\n</STATUS>\n<DTSERVER>20260103120000\n<LANGUAGE>eng\n\
         </SONRS>\n</SIGNONMSGSRSV1>\n<BANKMSGSRSV1>\n<STMTTRNRQ>\n<TRNUID>1001\n<STMTRS>\n\
         <CURDEF>\n<CURSYM>EUR\n<CURRATE>1.000000\n</CURDEF>\n<BANKACCTFROM>\n<BANKID>1234\n\
         <ACCTID>5678\n<ACCTTYPE>CHECKING\n</BANKACCTFROM>\n<BANKTRANLIST>\n{body}\
         </BANKTRANLIST>\n<LEDGERBAL>\n<BALAMT>1000.00\n<DTBUSPNT>20260131\n</LEDGERBAL>\n\
         </STMTRS>\n</STMTTRNRQ>\n</BANKMSGSRSV1>\n</OFX>\n"
    )
}

/// OFX 2.x (XML) obálka.
fn xml(body: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<OFX \
         xmlns=\"http://ofx.net/types/2003/0x/2006-04-24\">\n<SIGNONMSGSRSV1><SONRS>\n\
         <STATUS><CODE>0</CODE><SEVERITY>INFO</SEVERITY></STATUS>\n\
         <DTSERVER>20260103120000</DTSERVER></SONRS></SIGNONMSGSRSV1>\n<BANKMSGSRSV1>\n\
         <STMTTRNRQ><TRNUID>1001</TRNUID><STMTRS>\n<CURDEF><CURSYM>EUR</CURSYM></CURDEF>\n\
         <BANKACCTFROM><BANKID>1234</BANKID><ACCTID>5678</ACCTID>\n</BANKACCTFROM>\n\
         <BANKTRANLIST>\n{body}</BANKTRANLIST>\n<LEDGERBAL><BALAMT>1000.00</BALAMT>\n\
         </LEDGERBAL>\n</STMTRS></STMTTRNRQ></BANKMSGSRSV1>\n</OFX>\n"
    )
}

fn trn_sgml(trntype: &str, fitid: &str, date: &str, amount: &str, extra: &str) -> String {
    format!(
        "<STMTTRN>\n<TRNTYPE>{trntype}\n<DTSTART>{date}\n<TRNAMT>{amount}\n<FITID>{fitid}\n{extra}</STMTTRN>\n"
    )
}

fn trn_xml(trntype: &str, fitid: &str, date: &str, amount: &str, extra: &str) -> String {
    format!(
        "<STMTTRN><TRNTYPE>{trntype}</TRNTYPE><DTSTART>{date}</DTSTART><TRNAMT>{amount}</TRNAMT>\
         <FITID>{fitid}</FITID>{extra}</STMTTRN>\n"
    )
}

/// Dva záznamy: výdaj s `MEMO` a príjem. Kladné/záporné znamienko je
/// konvencia OFX aj MyHood (kladné = príjem), preto import nič neprekladá.
fn ofx_basic() -> String {
    sgml(
        &(trn_sgml("DEBIT", "TX-001", "20251231", "-1250.00", "<NAME>Pekáreň\n<MEMO>rožky\n")
            + &trn_sgml("CREDIT", "TX-002", "20260106", "1500.00", "<NAME>Zamestnávateľ\n<MEMO>plata\n")),
    )
}

/// Obálka: `file` je **hex** (precedens WI 345 a WI 346 rez 1). OFX potrebuje
/// `account_id` — súbor menuje účet **exportéra**, nie účet v knihe.
fn envelope(ofx: &str, account_id: &str) -> Value {
    json!({
        "file": to_hex_local(ofx.as_bytes()),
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

struct Setup {
    book_id: String,
    token: String,
}

/// Kniha: účty `Bežný` (EUR/2) a `JPY` (JPY/0 — nezhoditeľná miera),
/// kategória `Potraviny`, príjemca `Pekáreň`.
async fn setup(shared: &SharedStore, app: &axum::Router, user: &str) -> Setup {
    let (book_id, token) = create_book_as(app, shared, user).await;
    make_account(app, &token, &book_id, json!({"name": "Bežný", "type": "checking", "currency": "EUR"})).await;
    make_account(
        app,
        &token,
        &book_id,
        json!({"name": "JPY", "type": "checking", "currency": "JPY", "currency_scale": 0}),
    )
    .await;
    make_category(app, &token, &book_id, "Potraviny", "expense").await;
    make_payee(app, &token, &book_id, "Pekáreň").await;
    Setup { book_id, token }
}

async fn account_named(app: &axum::Router, s: &Setup, name: &str) -> String {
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
        .find(|a| a["name"].as_str() == Some(name))
        .unwrap_or_else(|| panic!("účet {name} v zozname nie je: {resp}"))["account_id"]
        .as_str()
        .unwrap()
        .to_string()
}

// ---------------------------------------------------------------------------
// (1) ZÁPIS: OFX commit zapisuje tou istou atomickou write-cestou
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi346_ofx_commit_zapise_transakcie_cez_rovnaku_write_cestu() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346r2-write").await;
    let account = account_named(&app, &s, "Bežný").await;
    let file = ofx_basic();
    let before = counts(&shared);

    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(&file, &account)).await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    assert_eq!(resp["detected_format"], json!("ofx"));
    assert_eq!(resp["ofx_format"], json!("SGML"), "tvar súboru sa vracia");
    assert_eq!(resp["applied"], json!(2), "dva STMTTRN = dve operácie");
    assert_eq!(resp["skipped_already_applied"], json!(0));
    assert_eq!(resp["ops_total"], json!(2));
    assert_eq!(resp["per_table"]["fin_transaction"], json!(2));
    assert_eq!(resp["records_total"], json!(2));
    assert_eq!(resp["duplicate_fitid_skipped"], json!(0));
    assert_eq!(resp["duplicate_fitids"], json!([]));
    assert_eq!(resp["account_id"], json!(account), "cieľový účet z obálky");
    assert_eq!(resp["currency_scale"], json!(2), "mierku diktuje účet (D-75)");
    assert!(resp["batch"].as_str().unwrap().len() == 36, "batch uuid: {resp}");
    assert_eq!(resp["size_bytes"], json!(file.len()));

    let after = counts(&shared);
    assert_eq!(after.txn, before.txn + 2, "fin_transaction");
    assert_eq!(after.applied, before.applied + 2, "fin_applied_op per op_id");
    assert_eq!(after.records, before.records + 2, "records (ledger kanál knihy)");
    assert_eq!(after.account, before.account, "účet import nezakladá");
    assert_eq!(after.category, before.category, "kategóriu nezakladá");
    assert_eq!(after.payee, before.payee, "príjemca z NAME sa nezakladá");

    // i64 **minor units v miere účtu** (D-35/D-75): −1250,00 → −125000.
    let rows = written_txns(&shared, &s.book_id);
    assert_eq!(rows.len(), 2);
    assert_eq!((rows[0].1, rows[0].0.as_str()), (-125000, "2025-12-31"));
    assert_eq!((rows[1].1, rows[1].0.as_str()), (150000, "2026-01-06"));
    assert!(rows.iter().all(|r| r.2 == account), "oba záznamy patria účtu z obálky: {rows:?}");
    assert!(rows.iter().all(|r| r.3.is_none() && r.4.is_none()), "OFX nemá kategóriu ani príjemcu: {rows:?}");
    assert_eq!(rows[0].5, "rožky", "MEMO ide do poznámky doslovne");
}

#[tokio::test]
async fn wi346_ofx_xml_format_zapise_rovako() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346r2-xml").await;
    let account = account_named(&app, &s, "Bežný").await;
    let file = xml(&trn_xml("DEBIT", "X-1", "20260107", "-38.00", "<NAME>Tanko\n<MEMO>nafta\n"));

    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(&file, &account)).await;
    assert_eq!(status, StatusCode::OK, "commit XML: {resp}");
    assert_eq!(resp["ofx_format"], json!("XML"));
    assert_eq!(resp["applied"], json!(1));
    let rows = written_txns(&shared, &s.book_id);
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].1, rows[0].0.as_str()), (-3800, "2026-01-07"));
}

// ---------------------------------------------------------------------------
// (2) FITID: „rovnaký FITID druhýkrát sa nezapíše“
// ---------------------------------------------------------------------------

/// Kľúčové meranie karty. Druhý súbor je **iný** (iný `DTSERVER`, iná suma,
/// iné `NAME`) — teda iný `file_fingerprint`, a predsa sa ten istý FITID
/// nezapíše. Idempotentný marker (`fin_applied_op`) viazaný na odtlačok
/// obsahu by tu nezasiahol: bez FITID dedupu by operácia padla na `UNIQUE`
/// a celá dávka by sa vrátila (doložené `mmex_mapping.rs:6439`).
#[tokio::test]
async fn wi346_ofx_rovaky_fitid_z_druheho_suboru_sa_nezapise() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346r2-fitid").await;
    let account = account_named(&app, &s, "Bežný").await;

    let file_a = sgml(&trn_sgml("DEBIT", "TX-100", "20260105", "-100.00", "<NAME>Pekáreň\n"));
    let (status, a) = commit(&app, &s.token, &s.book_id, envelope(&file_a, &account)).await;
    assert_eq!(status, StatusCode::OK, "commit A: {a}");
    assert_eq!(a["applied"], json!(1));

    let before = counts(&shared);
    // INÝ súbor: iný DTSERVER (bajty), iná suma, iné NAME — rovnaký FITID.
    let file_b = sgml(&trn_sgml("CREDIT", "TX-100", "20260106", "-999.00", "<NAME>Iny obchodnik\n"))
        .replace("20260103120000", "20260204130000");
    assert_ne!(file_a, file_b, "súbory sa líšia bajt po bajte");

    let (status, b) = commit(&app, &s.token, &s.book_id, envelope(&file_b, &account)).await;
    assert_eq!(status, StatusCode::OK, "druhý FITID nie je chyba, to je skip: {b}");
    assert_eq!(b["applied"], json!(0), "rovnaký FITID sa druhýkrát nezapíše");
    assert_eq!(b["ops_total"], json!(0));
    assert_eq!(b["duplicate_fitid_skipped"], json!(1));
    assert_eq!(
        b["duplicate_fitids"],
        json!([{"record_no": 1, "fitid": "TX-100", "reason": "already_in_book"}]),
        "duplicita sa hlási menom s číslom záznamu a FITID"
    );
    assert_ne!(
        a["file_fingerprint"].as_str().unwrap(),
        b["file_fingerprint"].as_str().unwrap(),
        "iný súbor = iný odtlačok; rozhodol FITID, nie marker"
    );
    assert_eq!(b["skipped_already_applied"], json!(0), "rozhlo pravidlo FITID, nie marker");

    assert_eq!(counts(&shared), before, "nepridá sa ani jeden riadok");
    let rows = written_txns(&shared, &s.book_id);
    assert_eq!(rows.len(), 1, "žiadna druhá transakcia");
    assert_eq!(rows[0].1, -10000, "suma z A sa neprepísala sumou z B");
}

#[tokio::test]
async fn wi346_ofx_duplikatny_fitid_v_subore_sa_nezapise_druhykrat() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346r2-infile").await;
    let account = account_named(&app, &s, "Bežný").await;

    // Náhľad (WI 228) pred tým varuje a ukáže OBA záznamy; zápis rozhodne:
    // prvý sa plánuje, druhý preskočí — inak by sa zrazil na kľúči vnútri
    // tej istej transakcie a zrolil celú dávku.
    let file = sgml(
        &(trn_sgml("DEBIT", "DUP-1", "20260105", "-10.00", "<NAME>A\n")
            + &trn_sgml("DEBIT", "UNIQ-1", "20260106", "-20.00", "<NAME>B\n")
            + &trn_sgml("DEBIT", "DUP-1", "20260107", "-10.00", "<NAME>A znovu\n")),
    );

    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(&file, &account)).await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    assert_eq!(resp["applied"], json!(2), "DUP-1 sa píše raz");
    assert_eq!(resp["records_total"], json!(3), "náhľad vidí tri bloky");
    assert_eq!(resp["duplicate_fitid_skipped"], json!(1));
    assert_eq!(
        resp["duplicate_fitids"],
        json!([{"record_no": 3, "fitid": "DUP-1", "reason": "in_file"}]),
        "druhý výskyt v tom istom súbore má číslo záznamu náhľadu"
    );
    let rows = written_txns(&shared, &s.book_id);
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().any(|r| r.1 == -1000) && rows.iter().any(|r| r.1 == -2000));
}

#[tokio::test]
async fn wi346_ofx_dedup_plati_pre_knihu_nie_pre_subor() {
    let shared = store();
    let app = router_with(shared.clone());
    let a = setup(&shared, &app, "wi346r2-book-a").await;
    let b = setup(&shared, &app, "wi346r2-book-b").await;
    let acct_a = account_named(&app, &a, "Bežný").await;
    let acct_b = account_named(&app, &b, "Bežný").await;
    let file = sgml(&trn_sgml("DEBIT", "SAME-1", "20260105", "-10.00", "<NAME>Pekáreň\n"));

    let (sa, ra) = commit(&app, &a.token, &a.book_id, envelope(&file, &acct_a)).await;
    assert_eq!(sa, StatusCode::OK, "{ra}");
    assert_eq!(ra["applied"], json!(1));
    let (sb, rb) = commit(&app, &b.token, &b.book_id, envelope(&file, &acct_b)).await;
    assert_eq!(sb, StatusCode::OK, "{rb}");
    assert_eq!(rb["applied"], json!(1), "iná kniha, ten istý FITID — píše sa");
    assert_eq!(ra["file_fingerprint"], rb["file_fingerprint"], "ten istý súbor, ten istý odtlačok");
}

/// **Meraná interakcia dedupu s `import/undo` a s markerom — variant B
/// (rozhodnutie riaditeľa #4694, spresnenie #4752).** `undo` mažú riadok z
/// `fin_transaction` **tvrdo** (`DELETE`, nie kôš) a od tohto MR maže aj
/// dedup značky (`fin_applied_op`) **práve vrátenej dávky**. Zmluva znie:
/// *„Po vrátení importu je dávka, akoby nikdy neprebehla. Ten istý súbor sa
/// dá importovať znova s rovnakým výsledkom ako prvýkrát.“*
///
/// Pred týmto rezom test pinoval variant A — ten istý súbor po undo skončil
/// `skipped_already_applied 1` s nulou. To je zrušené správanie a test je
/// prepísaný; jeho staré znenie padlo skôr, než bolo prepísané.
///
/// OFX má oproti CSV/QIF/.mmb **dva** strážcovia a B to ukazuje na dvoch
/// rôznych číslach:
///
/// * **FITID dedup číta živú knihu** (`duplicate_fitid_skipped`,
///   `reason: already_in_book`) — ten undo nemaže a nesmie: nie je to značka
///   dávky, to je pohľad na to, čo v knihe stojí. Po vrátení je riadok preč,
///   takže dedup nemá čo nahlásiť a import peniaze vráti;
/// * **`fin_applied_op`** je druhá značka a tá sa vrátenej dávky týka priamo
///   — pod B je preč, a preto re-import toho istého súboru napíše tí isté
///   peniaze znova.
///
/// Kolíziu `(book_id, tx_id)` cez OFX **dosiahnuť nemožno** a je to
/// zámer: pred-check číta tú istú tabuľu s tým istým kľúčom, ktorým
/// vkladá. Hlasné `UNIQUE` pri `txn_create` na existujúcom `tx_id`
/// (žiadny prepis, žiadny bump verzie, rollback celej dávky) je merané a
/// pinované na zdieľanej write-ceste iných kariet —
/// `mmex_mapping.rs:6439` a `finance_wi312_mmex_commit_error_envelope.rs:288`
/// (fixtúra `error_import_conflict_with_existing_data.json`).
#[tokio::test]
async fn wi346_ofx_po_unde_sa_fitid_z_novneho_suboru_zapise_znova() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346r2-undo-refitid").await;
    let account = account_named(&app, &s, "Bežný").await;

    let file_a = sgml(&trn_sgml("DEBIT", "UN-1", "20260105", "-10.00", "<NAME>A\n"));
    let (status, a) = commit(&app, &s.token, &s.book_id, envelope(&file_a, &account)).await;
    assert_eq!(status, StatusCode::OK, "commit A: {a}");
    assert_eq!(a["applied"], json!(1));
    let batch = a["batch"].as_str().unwrap().to_string();

    let (status, undone) = undo(&app, &s.token, &s.book_id, &batch).await;
    assert_eq!(status, StatusCode::OK, "undo: {undone}");
    assert_eq!(undone["compensated"], json!(1));
    assert!(written_txns(&shared, &s.book_id).is_empty(), "riadok je tvrdo preč");

    // (1) Iný súbor s tým istým FITIDom: ani FITID dedup nemá čo nahlásiť
    //     (riadok je tvrdo preč) a ani marker nie je v ceste → peniaze sa
    //     napíšu znova.
    let file_b = sgml(&trn_sgml("DEBIT", "UN-1", "20260106", "-11.00", "<NAME>B\n"))
        .replace("20260103120000", "20260204130000");
    let (status, druhy) = commit(&app, &s.token, &s.book_id, envelope(&file_b, &account)).await;
    assert_eq!(status, StatusCode::OK, "iný súbor, ten istý FITID: {druhy}");
    assert_eq!(druhy["applied"], json!(1), "undo zrušil peniaze, import ich vráti");
    assert_eq!(druhy["duplicate_fitid_skipped"], json!(0), "FITID v knihe nie je");
    let rows = written_txns(&shared, &s.book_id);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1, -1100, "peniaze sú z nového súboru, nie zrušené staré");
    let batch_b = druhy["batch"].as_str().unwrap().to_string();

    // (2) **Ten istý súbor sa dá importovať znova s rovnakým výsledkom**
    //     (zmluva #4694). Najprv vrátime dávku B, aby bola kniha opäť
    //     prázdna, a potom importujeme `file_a` — TENT ISTÝ súbor, aký
    //     šiel prvýkrát. Pod B nerozhoduje marker: `applied 1`,
    //     `skipped_already_applied 0`, FITID dedup 0, suma −10.00.
    let (status, undo_b) = undo(&app, &s.token, &s.book_id, &batch_b).await;
    assert_eq!(status, StatusCode::OK, "undo dávky B: {undo_b}");
    assert_eq!(undo_b["compensated"], json!(1));
    assert!(written_txns(&shared, &s.book_id).is_empty(), "peniaze B sú von");

    let (status, same) = commit(&app, &s.token, &s.book_id, envelope(&file_a, &account)).await;
    assert_eq!(status, StatusCode::OK, "re-import A po undo: {same}");
    assert_eq!(same["applied"], json!(1), "marker už operáciu nepozná (B)");
    assert_eq!(same["skipped_already_applied"], json!(0), "nerozhodol marker");
    assert_eq!(same["duplicate_fitid_skipped"], json!(0), "riadok v knihe nie je");
    assert_eq!(same["file_fingerprint"], a["file_fingerprint"], "ten istý súbor");
    let rows = written_txns(&shared, &s.book_id);
    assert_eq!(rows.len(), 1, "rovnaký výsledok ako prvýkrát");
    assert_eq!(rows[0].1, -1000, "suma zodpovedá pôvodnému importu");

    // (3) **Re-import bez undo stále duplikuje nulu** — FITID dedup číta
    //     živú knihu a ten undo nemaže (nie je to značka dávky). Bez tohto
    //     kroku by test nevedel rozlíšiť „mažem značky vrátenej dávky“ od
    //     „mažem dedup všeobecne“.
    let (status, again) = commit(&app, &s.token, &s.book_id, envelope(&file_a, &account)).await;
    assert_eq!(status, StatusCode::OK, "re-import bez undo: {again}");
    assert_eq!(again["applied"], json!(0), "0 nových");
    assert_eq!(again["duplicate_fitid_skipped"], json!(1), "rozhodol FITID oproti živej knihe");
    assert_eq!(written_txns(&shared, &s.book_id).len(), 1, "žiadna duplikát");
}

// ---------------------------------------------------------------------------
// (3) „Re-import = 0 nových“ — v fin_transaction AJ v logových tabuľkách
// ---------------------------------------------------------------------------
#[tokio::test]
async fn wi346_ofx_druhy_commit_tejs_isteho_suboru_nula_riadkov() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346r2-reimport").await;
    let account = account_named(&app, &s, "Bežný").await;
    let body = envelope(&ofx_basic(), &account);

    let (status, first) = commit(&app, &s.token, &s.book_id, body.clone()).await;
    assert_eq!(status, StatusCode::OK, "prvý commit: {first}");
    assert_eq!(first["applied"], json!(2));

    let pred = counts(&shared);
    let (status, druhy) = commit(&app, &s.token, &s.book_id, body).await;
    assert_eq!(status, StatusCode::OK, "re-import nie je chyba: {druhy}");
    assert_eq!(druhy["applied"], json!(0), "0 nových");
    assert_eq!(druhy["duplicate_fitid_skipped"], json!(2));
    assert_ne!(druhy["batch"], first["batch"], "dávka je nové uuid, nie tá istá");
    assert_eq!(druhy["file_fingerprint"], first["file_fingerprint"], "ten istý súbor");

    let po = counts(&shared);
    assert_eq!(po, pred, "ani jeden riadok nikde — fin_transaction aj logové tabuľky");
    assert_eq!(written_txns(&shared, &s.book_id).len(), 2);
}

// ---------------------------------------------------------------------------
// (4) `import/undo` na OFX dávke (WI 300)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi346_import_undo_funguje_na_ofx_davke() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346r2-undo").await;
    let account = account_named(&app, &s, "Bežný").await;
    let user_txn = make_txn(&app, &s.token, &s.book_id, &account).await;

    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(&ofx_basic(), &account)).await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    let batch = resp["batch"].as_str().unwrap().to_string();
    assert_eq!(written_txns(&shared, &s.book_id).len(), 3, "2 import + 1 ručná");

    let (status, undone) = undo(&app, &s.token, &s.book_id, &batch).await;
    assert_eq!(status, StatusCode::OK, "undo: {undone}");
    assert_eq!(undone["compensated"], json!(2), "dávka mala dve operácie");
    assert_eq!(undone["skipped_already_applied"], json!(0));

    let rows = written_txns(&shared, &s.book_id);
    assert_eq!(rows.len(), 1, "z knihy zmizli práve dve importované položky");
    assert_eq!(rows[0].5, "rucne zadana", "položka používateľa stojí");
    // Zámok úložne sa uvoľní SKÔR, než test opäť awaituje volanie na router
    // (`clippy::await_holding_lock`).
    let live = {
        let s_store = shared.lock().unwrap_or_else(|p| p.into_inner());
        s_store
            .read_conn()
            .query_row(
                "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1 AND trashed_on IS NULL",
                [s.book_id.as_str()],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
    };
    assert_eq!(live, 1, "živá zostáva len ručná položka {user_txn}");

    // Undo je idempotentné — druhý pokus nepridá ani jeden riadok navyše.
    let pred2 = counts(&shared);
    let (status, druhy) = undo(&app, &s.token, &s.book_id, &batch).await;
    assert_eq!(status, StatusCode::OK, "druhý undo: {druhy}");
    assert_eq!(druhy["compensated"], json!(0));
    assert_eq!(counts(&shared), pred2, "druhý undo nepridal nič");
}

// ---------------------------------------------------------------------------
// (5) „chyby menovite s číslom záznamu“
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi346_ofx_chybny_zaznam_hlasia_cislo_zaznamu_a_nezapise_sa_nic() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346r2-fitid-chyba").await;
    let account = account_named(&app, &s, "Bežný").await;
    let before = counts(&shared);

    // Druhý blok nemá FITID — bez neho nemá F19d čo deduplikovať.
    let file = sgml(
        &(trn_sgml("DEBIT", "OK-1", "20260105", "-10.00", "<NAME>A\n")
            + "<STMTTRN>\n<TRNTYPE>DEBIT\n<DTSTART>20260106\n<TRNAMT>-20.00\n<NAME>B\n</STMTTRN>\n"),
    );

    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(&file, &account)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "chýbajúci FITID: {resp}");
    assert_eq!(resp["code"], json!("import_ofx_record_invalid"));
    let error = resp["error"].as_str().unwrap();
    assert!(error.contains("záznam 2"), "číslo záznamu ako náhľad: {error}");
    assert!(error.contains("ofx_missing_fitid"), "kód zo stroja OFX: {error}");
    assert_eq!(counts(&shared), before, "nezapíše sa nič — zápis sa nezačal");
}

#[tokio::test]
async fn wi346_ofx_zly_datum_hlasia_cislo_zaznamu() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346r2-datum").await;
    let account = account_named(&app, &s, "Bežný").await;
    let before = counts(&shared);

    let file = sgml(&trn_sgml("DEBIT", "D-1", "20261340", "-10.00", "<NAME>A\n"));
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(&file, &account)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "zlý dátum: {resp}");
    assert_eq!(resp["code"], json!("import_ofx_record_invalid"));
    let error = resp["error"].as_str().unwrap();
    assert!(error.contains("záznam 1") && error.contains("ofx_bad_date"), "{error}");
    assert_eq!(counts(&shared), before);
}

/// D-35/D-75: mierku diktuje účet. `1500.00` na účte s mierou 0 nie je
/// zaokrúhlenie — to je hlasná chyba, inak by import zmenil peniaze.
#[tokio::test]
async fn wi346_ofx_nezhoda_mierky_uctu_hlasia_cislo_zaznamu() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346r2-scale").await;
    let jpy = account_named(&app, &s, "JPY").await;
    let before = counts(&shared);

    let file = sgml(&trn_sgml("CREDIT", "S-1", "20260105", "1500.00", "<NAME>Mzda\n"));
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(&file, &jpy)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "mierka 0, dve desatinné miesta: {resp}");
    assert_eq!(resp["code"], json!("import_ofx_record_invalid"));
    let error = resp["error"].as_str().unwrap();
    assert!(error.contains("záznam 1") && error.contains("ofx_amount_precision"), "{error}");
    assert_eq!(counts(&shared), before, "nezapíše sa nič");

    // Tá istá veta na účte s mierou 2 je platná suma — rozhoduje účet.
    let euro = account_named(&app, &s, "Bežný").await;
    let (status, ok) = commit(&app, &s.token, &s.book_id, envelope(&file, &euro)).await;
    assert_eq!(status, StatusCode::OK, "EUR/2: {ok}");
    assert_eq!(ok["currency_scale"], json!(2));
    assert_eq!(written_txns(&shared, &s.book_id)[0].1, 150000);
}

/// Strop poznámky drží brána; tu je veta **s číslom záznamu** a nič sa
/// nezačne zapisovať.
#[tokio::test]
async fn wi346_ofx_dlha_poznamka_hlasia_cislo_zaznamu() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346r2-note").await;
    let account = account_named(&app, &s, "Bežný").await;
    let before = counts(&shared);

    let long_memo = "x".repeat(501);
    let file = sgml(&trn_sgml("DEBIT", "N-1", "20260105", "-10.00", &format!("<MEMO>{long_memo}\n")));
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(&file, &account)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "poznámka nad strop: {resp}");
    assert_eq!(resp["code"], json!("import_ofx_record_invalid"));
    let error = resp["error"].as_str().unwrap();
    assert!(error.contains("záznam 1") && error.contains("ofx_note_too_long"), "{error}");
    assert_eq!(counts(&shared), before);
}

// ---------------------------------------------------------------------------
// (6) Údaje, ktoré sa **nezapisujú**, sa hlásia — a `TRNTYPE` nič neodstráni
// ---------------------------------------------------------------------------

/// `TRNTYPE` je v OFX voľný údaj a banky píšu vlastné hodnoty. Import ho
/// **nikdy nepoužíva ako filter** — neznáme typy nesmú zmiznúť.
#[tokio::test]
async fn wi346_ofx_nezname_trntype_nezrazia_ziadnu_sumu() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346r2-trntype").await;
    let account = account_named(&app, &s, "Bežný").await;

    let file = sgml(
        &(trn_sgml("BANKFEE", "T-1", "20260105", "-3.00", "<NAME>Poplatok\n")
            + &trn_sgml("OTHER", "T-2", "20260106", "-4.00", "<NAME>Ine\n")
            + &trn_sgml("CREDIT", "T-3", "20260107", "5.00", "<NAME>Úrok\n")),
    );
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(&file, &account)).await;
    assert_eq!(status, StatusCode::OK, "neznámy TRNTYPE nesmie zahodiť peniaze: {resp}");
    assert_eq!(resp["applied"], json!(3), "všetky tri záznamy sa zapisujú");
    let mut sums: Vec<i64> = written_txns(&shared, &s.book_id).iter().map(|r| r.1).collect();
    sums.sort_unstable();
    assert_eq!(sums, vec![-400, -300, 500], "znamienko preberá OFX, nie TRNTYPE");
    assert_eq!(resp["not_imported"]["transaction_type"], json!(3), "prítomný údaj, ktorý sa neukladá");
}

/// `NAME` je voľný obchodný popis, nie `payee_id`. Mapovať ho na existujúceho
/// príjemcu by znamenalo, že ten istý súbor dá v rôznych knihách rôzny
/// výsledok — preto sa nezapája a hlási.
#[tokio::test]
async fn wi346_ofx_name_sa_nemapuje_na_priemcu_a_hlasi() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346r2-name").await;
    let account = account_named(&app, &s, "Bežný").await;
    let before = counts(&shared);

    let file = sgml(&trn_sgml("DEBIT", "N-1", "20260105", "-10.00", "<NAME>Pekáreň\n<MEMO>rožky\n"));
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(&file, &account)).await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    assert_eq!(resp["not_imported"]["payee_name"], json!(1));
    assert_eq!(counts(&shared).payee, before.payee, "príjemca sa nezakladá");
    let rows = written_txns(&shared, &s.book_id);
    assert_eq!(rows[0].4, None, "payee_id ostáva NULL, aj keď `Pekáreň` v knihe je");
    assert_eq!(rows[0].5, "rožky", "poznámka je MEMO, nie NAME");
}

// ---------------------------------------------------------------------------
// (7) Náhľad a commit hovoria to isté o tom istom súbore (D-37)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi346_ofx_nahlad_a_commit_hovoria_to_iste_o_tom_istom_subore() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346r2-parity").await;
    let account = account_named(&app, &s, "Bežný").await;
    let file = ofx_basic();

    let (status, nahlad) = call_raw(
        &app,
        &format!("/m/finance/books/{}/import/preview", s.book_id),
        Some(&s.token),
        file.as_bytes().to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "náhľad: {nahlad}");
    assert_eq!(nahlad["detected_format"], json!("ofx"));
    let preview = &nahlad["preview"];
    assert_eq!(preview["total_records"], json!(2));
    let fitids: Vec<&str> = preview["records"]
        .as_array()
        .expect("records")
        .iter()
        .map(|r| r["fitid"].as_str().unwrap())
        .collect();
    assert_eq!(fitids, vec!["TX-001", "TX-002"]);

    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(&file, &account)).await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    assert_eq!(resp["records_total"], preview["total_records"], "rovnaký počet záznamov");
    assert_eq!(resp["applied"], json!(2), "náhľad neukázal chybu, commit zapisuje");
}

// ---------------------------------------------------------------------------
// (8) Hraničné vstupy a obálka
// ---------------------------------------------------------------------------

/// OFX **bez obálky** (raw bajty) padá na tú istú menovitú chybu ako
/// doteraz — súbor neobsahuje cieľový účet a bez neho nie je kam zapisovať.
#[tokio::test]
async fn wi346_hruby_ofx_text_hlasia_import_format_unsupported_a_db_sa_nezmeni() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346r2-raw").await;
    let before = counts(&shared);

    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{}/import/commit", s.book_id),
        Some(&s.token),
        ofx_basic().as_bytes().to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "hrubý OFX: {resp}");
    assert_eq!(resp["code"], json!("import_format_unsupported"));
    let error = resp["error"].as_str().unwrap();
    assert!(error.contains("ofx"), "veta menuje formát: {error}");
    assert_eq!(counts(&shared), before);
}

#[tokio::test]
async fn wi346_ofx_obalka_nepripusta_currency_scale() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346r2-scale-key").await;
    let account = account_named(&app, &s, "Bežný").await;
    let before = counts(&shared);

    let mut body = envelope(&ofx_basic(), &account);
    body["currency_scale"] = json!(2);
    let (status, resp) = commit(&app, &s.token, &s.book_id, body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "mierku diktuje účet: {resp}");
    assert_eq!(resp["code"], json!("import_commit_envelope_invalid"));
    assert!(resp["error"].as_str().unwrap().contains("currency_scale"));
    assert_eq!(counts(&shared), before);
}

#[tokio::test]
async fn wi346_ofx_subor_bez_stmtrn_hlasia_import_ofx_no_rows() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346r2-empty").await;
    let account = account_named(&app, &s, "Bežný").await;
    let before = counts(&shared);

    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(&sgml(""), &account)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "súbor bez záznamov: {resp}");
    assert_eq!(resp["code"], json!("import_ofx_no_rows"));
    assert_eq!(counts(&shared), before);
}

#[tokio::test]
async fn wi346_ofx_ucet_v_kosi_hlasia_ucet_neexistuje() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346r2-trash").await;
    let account = account_named(&app, &s, "Bežný").await;
    let (status, resp) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{}/accounts/{account}", s.book_id),
        Some(&s.token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "kôš: {resp}");
    let before = counts(&shared);

    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(&ofx_basic(), &account)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "účet v koši nie je cieľ: {resp}");
    assert_eq!(resp["code"], json!("account_not_found"));
    assert_eq!(counts(&shared), before);
}

// ---------------------------------------------------------------------------
// (9) Spoločná ruta: vetvy si navzájom nevezmú obálku
// ---------------------------------------------------------------------------

/// OFX vetva beží pred QIF a CSV. Nesmie im vziať ich obálku — inak by
/// WI 345 a WI 346 rez 1 prestali fungovať na tej istej rute.
#[tokio::test]
async fn wi346_ofx_vetva_nezoberie_qif_anicsv_obalku() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346r2-coexist").await;
    let account = account_named(&app, &s, "Bežný").await;

    let qif = "!Type:Bank\nD12/31/2025\nT-10.00\nLPotraviny\n^\n";
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(qif, &account)).await;
    assert_eq!(status, StatusCode::OK, "QIF stále QIF: {resp}");
    assert_eq!(resp["detected_format"], json!("qif"));

    // CSV vetva musí stále odpovedať na CSV obsah: neznámy kľúč hlási CSV
    // abeceda (dovolené kľúče CSV obálky), nie tá OFX.
    let csv = "Dátum;Suma\n2026-01-05;-12,50\n";
    let mut body = envelope(csv, &account);
    body["delimiter"] = json!(";");
    body["decimal_sep"] = json!(",");
    body["zly_kluc"] = json!(1);
    let (status, resp) = commit(&app, &s.token, &s.book_id, body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "CSV obálka: {resp}");
    assert_eq!(resp["code"], json!("import_commit_envelope_invalid"));
    let error = resp["error"].as_str().unwrap();
    assert!(error.contains("delimiter"), "hovorí CSV abeceda, nie OFX: {error}");
}

// ---------------------------------------------------------------------------
// (10) Práva sa nemenia
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi346_ofx_prava_sa_nemenia_citatel_zapisovat_nemoze() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346r2-rights").await;
    let account = account_named(&app, &s, "Bežný").await;

    let (_reader, reader_token) = make_session(&shared, "wi346r2-reader");
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{}/members", s.book_id),
        Some(&s.token),
        Some(json!({"account": "wi346r2-reader", "role": "reader"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "member reader: {body}");
    let before = counts(&shared);

    let (status, resp) = commit(&app, &reader_token, &s.book_id, envelope(&ofx_basic(), &account)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "čitateľ nezapisuje: {resp}");
    assert_eq!(resp["code"], json!("not_manager"));
    assert_eq!(counts(&shared), before);
}

// ---------------------------------------------------------------------------
// (11) Kontraktová fixtúra (D-69) — generovaná z živého handleru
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

/// Fixtúrny súbor obsahuje naraz bežný záznam, záznam s neznámym `TRNTYPE`
/// a **duplicitný FITID** — aby fixtúra pinovala aj dedup poľa, nie len ich
/// prítomnosť.
fn ofx_fixtura() -> String {
    sgml(
        &(trn_sgml("DEBIT", "FIX-1", "20251231", "-1250.00", "<NAME>Pekáreň\n<MEMO>rožky\n")
            + &trn_sgml("BANKFEE", "FIX-2", "20260105", "-35.50", "<NAME>Poplatok\n")
            + &trn_sgml("DEBIT", "FIX-1", "20260106", "-1250.00", "<NAME>Pekáreň\n<MEMO>druhy raz\n")),
    )
}

#[tokio::test]
async fn wi346_ofx_fixtura_ofx_import_commit_drzi_zivu_odpoved() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi346r2-fixtura").await;
    let account = account_named(&app, &s, "Bežný").await;

    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(&ofx_fixtura(), &account)).await;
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
    write_or_compare("ofx_import_commit.json", &pinned);
}

// ---------------------------------------------------------------------------
// (12) Deklarácia: nová ruta **nepribudla** (stráž ROUTES/REST_RIGHTS)
// ---------------------------------------------------------------------------

#[test]
fn wi346_ofx_commit_nepotrebuje_novu_rutu() {
    let paths: Vec<&str> = ROUTES.iter().map(|(p, _)| *p).collect();
    let import: Vec<&str> = paths.iter().copied().filter(|p| p.contains("/import/")).collect();
    // Nameraný stav: preview, commit, undo + **convert (WI 555, F21-B)** —
    // WI 346 rez 2 nepridal žiadnu routu; WI 555 pridal `import/convert`
    // (aditívne, D-69), pin sa aktualizuje nad ním. **+ report (WI 567,
    // MYHSN-101 — aditívne, D-69; zámerná ruta per karta WI 567 / audit
    // #7126)** — mechanický posun počtu o 1, ÚČEL testu ostáva: WI 346 rez 2
    // (OFX commit cez existujúcu rutu) nepridal žiadnu novú rutu.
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
