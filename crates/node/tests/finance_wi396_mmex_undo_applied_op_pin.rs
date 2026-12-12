#![cfg(feature = "module-finance")]
//! **WI 396, časť 1 (debt): pinujúci test — `import/undo` MAŽE marker
//! `fin_applied_op` vrátenej dávky pre `.mmb` (variant B).**
//!
//! # Prečo tento súbor existuje a prečo bol prepísaný (zmluva, nie detail)
//!
//! Review #4673 formuloval zmluvu a tento súbor ju pinował v podobe **variantu
//! A**: `import/undo` vráti peniaze tvrdo (`DELETE` z `fin_transaction`, nie
//! kôš), ale **marker `fin_applied_op` nemaže** — kompenzácie si nesú vlastné
//! markery (`undo_op_id`) a pôvodné ostávajú. Dôsledok A mal dve čísla pre dva
//! súbory s tým istým identifikátorom: ten istý súbor skončil
//! `skipped_already_applied` s nulovými riadkami, iný súbor s tou istou
//! `TRANSID` napísal peniaze znova.
//!
//! **Rozhodnutie riaditeľa #4694 (variant B, spresnenie #4752) znie inak:**
//! *„Po vrátení importu je dávka, akoby nikdy neprebehla. Ten istý súbor sa
//! dá importovať znova s rovnakým výsledkom ako prvýkrát. Riadky dávok, ktoré
//! vrátené neboli, ostávajú chránené.“* `import/undo` preto maže dedup značky
//! **práve vrátenej dávky**. Test, ktorý pinował A, MUSÍ prepísať tento rez —
//! presne to sa tu stalo a jeho predchádzajúce znenie padlo skôr, než bolo
//! prepísané (dôkaz v MR).
//!
//! # Kde sa `.mmb` líši od OFX (namerané, nič sa tu nevymýšľa)
//!
//! OFX má dedup podľa `FITID` čítajúci **živú knihu**
//! (`duplicate_fitid_skipped`); `.mmb` živú knihu pred zápisom
//! nededuplikuje. Jeho identita (`TRANSID`) derivuje `tx_id`
//! deterministicky (`mmex_import::derived_uuid`), preto **bez undo** by iný
//! súbor s tou istou `TRANSID` narazil hlasno na UNIQUE v projekcii
//! (`import_conflict_with_existing_data`, mmex_import.rs hlavička WI 254).
//! Po undo je riadok tvrdo preč, `tx_id` je voľný, a práve preto sa druhý
//! súbor zapíše — tvrdenie (b) platí rovnakou metrikou (počty riadkov,
//! hodnota `applied`), len iným mechanizmom rozhodovania.
//!
//! # Čo stráži (tri tvrdenia, merané na počtoch a `applied`)
//!
//! * `wi396_mmb_po_unde_sa_transakcia_s_tym_istym_transid_z_noveho_suboru_zapise_znova`
//!
//! Test meria:
//! (a) po `import/undo` je commit **tého istého** súboru `applied 5` a
//!     napíše tí istí dva riadky s tými istými sumami ako prvýkrát
//!     (`skipped_already_applied 0` — rozhodol undo, nie marker);
//! (b) undo **druhej** dávky vráti sumy znova (kompenzácia kľučuje dvojicou
//!     `dávka × operácia`; `.mmb` má na to najviac citlivý test, lebo
//!     `op_id` derivuje z odtlačku súboru a ten sa pri re-importe nezmění);
//! (c) commit **iného** súboru s tou istou `TRANSID` `applied N > 0`
//!     a riadky pribudnú (sumy zodpovedajú novému súboru).
//!
//! Počet riadkov `fin_applied_op` po undo je **rovnaký** ako po commite:
//! 5 markerov dávky zmizlo, 5 kompenzácií pribudlo.
//!
//! # Prečo je `.mmb` v samostatnom súbore (clean-room, D-104)
//!
//! Scaffholding `.mmb` kóduje MMEX schému (`CREATE TABLE …_V1`) a trvalé
//! pravidlo clean-roomu (wiki doc 1017 §5, D-104/D-143) vyžaduje, aby každý
//! sledovaný súbor s MMEX schémovým identifikátorom mal `mmex` v názve —
//! preto je táto vetva oddelená od CSV/QIF polovice, ktorá žije v
//! `finance_wi396_undo_applied_op_pin.rs`. Mená testov sa nepremenili.
//! Vzor scaffholdingu: `finance_wi300_mmex_import_undo.rs`.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use node::api::SharedStore;
use node::store::Store;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (vzor `finance_wi346_ofx_import_commit.rs` / `finance_wi345_…`) ---

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi396-test-media")),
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
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 26).await.unwrap();
    let json = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|e| panic!("nie JSON pre {method} {path}: {e}"))
    };
    (status, json)
}

/// `.mmb` vetva berie **raw bajty** telom (žiadna obálka) — vzor
/// `finance_wi300_mmex_import_undo.rs::import_commit`.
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

/// Počty riadkov v tabuliach, do ktorých import siaha — dôkaz meraný na
/// úložni, nie na odpovedi. `applied` je počtom markerov `fin_applied_op`:
/// práve ten undo **nemaze** (zmluva #4673).
#[derive(Debug, PartialEq, Eq)]
struct Counts {
    txn: i64,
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
        txn: q("SELECT COUNT(*) FROM fin_transaction"),
        applied: q("SELECT COUNT(*) FROM fin_applied_op"),
        records: q("SELECT COUNT(*) FROM records"),
    }
}

/// Zapisané položky `(date, amount)` radené podľa sumy — dôkaz, koľko
/// riadkov skutočne stojí v `fin_transaction` a aké sumy niesú.
fn written_txns(shared: &SharedStore, book_id: &str) -> Vec<(String, i64)> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let mut stmt = s
        .read_conn()
        .prepare("SELECT date, amount FROM fin_transaction WHERE book_id = ?1 ORDER BY amount, date")
        .expect("prepare");
    let rows = stmt
        .query_map([book_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
        .expect("query");
    rows.collect::<rusqlite::Result<Vec<_>>>().expect("rows")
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

// ---------------------------------------------------------------------------
// `.mmb` — identifikátor je `TRANSID` (CHECKINGACCOUNT_V1)
// ---------------------------------------------------------------------------

// Scaffholding `.mmb` (NIE MMEX fixtúra — D-134, WI 216), vzor
// `finance_wi300_mmex_import_undo.rs`. Dva súbory A/B zdieľajú `TRANSID`
// 1 a 2 a líšia sa v sumách: `source_fingerprint` (WI 254) je blake3 z
// kanonickej serializácie tabuliek, preto rôzne sumy = rôzny fingerprint =
// rôzne `op_id`, ale `tx_id` (= derived_uuid z TRANSID) ostáva ten istý.

fn tmp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("myhsn-wi396-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dočasný adresár");
    dir
}

#[rustfmt::skip]
fn create_scaffold_schema(conn: &Connection) {
    conn.execute_batch(
        "CREATE TABLE INFOTABLE_V1 (rid INTEGER PRIMARY KEY, key TEXT, value TEXT);
         CREATE TABLE ACCOUNTLIST_V1 (ACCOUNTID INTEGER PRIMARY KEY, ACCOUNTNAME TEXT, ACCOUNTTYPE TEXT, STATUS TEXT, CURRENCYID INTEGER, ACCESSINFO TEXT, INITIALBAL REAL, DELETEDTIME TEXT);
         CREATE TABLE CURRENCYFORMATS_V1 (CURRENCYID INTEGER PRIMARY KEY, CURRENCYNAME TEXT, SCALE INTEGER, CURRENCY_SYMBOL TEXT, CURRENCY_TYPE TEXT);
         CREATE TABLE CHECKINGACCOUNT_V1 (TRANSID INTEGER PRIMARY KEY, ACCOUNTID INTEGER, TOACCOUNTID INTEGER, PAYEEID INTEGER, TRANSCODE TEXT, TRANSAMOUNT REAL, TOTRANSAMOUNT REAL, STATUS TEXT, TRANSACTIONNUMBER TEXT, NOTES TEXT, CATEGID INTEGER, TRANSDATE TEXT, DELETEDTIME TEXT);
         CREATE TABLE PAYEE_V1 (PAYEEID INTEGER PRIMARY KEY, PAYEENAME TEXT, CATEGID INTEGER);
         CREATE TABLE CATEGORY_V1 (CATEGID INTEGER PRIMARY KEY, CATEGNAME TEXT, ACTIVE INTEGER, PARENTID INTEGER);",
    )
    .expect("schéma scaffoldingu (doc 1019 §3)");
}

/// Rovnaká kostra ako wi300 (1 účet, 1 kategória, 1 príjemca, 2 transakcie
/// → 5 operácií plánu), ale sumy transakcií sú parameter: súbory A a B
/// líšia sa obsahom (fingerprint), nie `TRANSID`.
fn scaffold_mmb_bytes(dir: &Path, tag: &str, deposit: &str, withdrawal: &str) -> Vec<u8> {
    let path = dir.join(format!("{tag}.mmb"));
    {
        let conn = Connection::open(&path).expect("scaffholding DB");
        create_scaffold_schema(&conn);
        conn.execute(
            "INSERT INTO INFOTABLE_V1 (key, value) VALUES ('DATAVERSION', '19')",
            [],
        )
        .expect("DATAVERSION");
        conn.execute(
            "INSERT INTO CURRENCYFORMATS_V1 (CURRENCYID, CURRENCYNAME, SCALE, CURRENCY_SYMBOL, CURRENCY_TYPE) VALUES (1, 'EUR', 100, 'EUR', 'Fiat')",
            [],
        )
        .expect("mena");
        conn.execute(
            "INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, CURRENCYID, INITIALBAL) VALUES (1, 'Bežný účet', 'Checking', 'Open', 1, 100.00)",
            [],
        )
        .expect("účet");
        conn.execute(
            "INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE, PARENTID) VALUES (1, 'Jedlo', 1, -1)",
            [],
        )
        .expect("kategória");
        conn.execute(
            "INSERT INTO PAYEE_V1 (PAYEEID, PAYEENAME, CATEGID) VALUES (1, 'Pekáreň', 1)",
            [],
        )
        .expect("príjemca");
        conn.execute(
            &format!("INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, CATEGID, TRANSDATE) VALUES (1, 1, -1, 1, 'Deposit', {deposit}, {deposit}, '', 1, '2026-01-06')"),
            [],
        )
        .expect("transakcia 1");
        conn.execute(
            &format!("INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, CATEGID, TRANSDATE) VALUES (2, 1, -1, 1, 'Withdrawal', {withdrawal}, {withdrawal}, '', 1, '2026-01-05')"),
            [],
        )
        .expect("transakcia 2");
        conn.execute_batch("PRAGMA user_version = 19;").expect("user_version");
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").ok();
    }
    std::fs::read(&path).expect("bajty scaffholdingu")
}

async fn commit_mmb(app: &axum::Router, token: &str, book_id: &str, bytes: &[u8]) -> (StatusCode, Value) {
    call_raw(
        app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(token),
        bytes.to_vec(),
    )
    .await
}

#[tokio::test]
async fn wi396_mmb_po_unde_sa_transakcia_s_tym_istym_transid_z_noveho_suboru_zapise_znova() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi396-mmb-undo").await;
    let dir = tmp_dir("mmb");
    // Znamienko: MMEX `TRANSAMOUNT` je kladné, smer nesie `TRANSCODE`
    // (`Withdrawal → −TRANSAMOUNT`, hlavička mmex_import.rs) — v knihe
    // preto stoja −1250 / +150000 v minor units.
    let file_a = scaffold_mmb_bytes(&dir, "a", "1500.00", "12.50");
    let file_b = scaffold_mmb_bytes(&dir, "b", "1501.00", "12.51");

    let (status, first) = commit_mmb(&app, &token, &book_id, &file_a).await;
    assert_eq!(status, StatusCode::OK, "commit A: {first}");
    assert_eq!(first["applied"], json!(5), "5 operácií plánu: {first}");
    let batch = first["batch"].as_str().unwrap().to_string();
    let after_commit = counts(&shared);
    assert_eq!(
        written_txns(&shared, &book_id),
        vec![("2026-01-05".to_string(), -1250), ("2026-01-06".to_string(), 150000)],
        "peniaze z A sú v knihe"
    );

    let (status, undone) = undo(&app, &token, &book_id, &batch).await;
    assert_eq!(status, StatusCode::OK, "undo: {undone}");
    assert_eq!(undone["compensated"], json!(5));
    assert!(written_txns(&shared, &book_id).is_empty(), "riadky sú tvrdo preč");
    // **WI 396, varianta B (rozhodnutie #4694):** undo zmaže 5 markerov
    // vrátenej dávky a pridá 5 markerov kompenzácií — čistý súčet ostáva
    // rovnaký. (Variant A tu pinował nárast o 5.)
    let after_undo = counts(&shared);
    assert_eq!(
        after_undo.applied, after_commit.applied,
        "5 markerov dávky preč, 5 kompenzačných namiesto nich"
    );
    assert_eq!(after_undo.records, after_commit.records + 5, "log narástol o kompenzácie");

    // (1) **Ten istý súbor sa dá importovať znova s rovnakým výsledkom**
    //     (zmluva #4694). Pod B ho nepreskočí marker: `applied 5`,
    //     `skipped_already_applied 0` — rozhodol vrátený import.
    let (status, same) = commit_mmb(&app, &token, &book_id, &file_a).await;
    assert_eq!(status, StatusCode::OK, "re-import A po undo: {same}");
    assert_eq!(same["applied"], json!(5), "marker už operácie nepozná (B)");
    assert_eq!(same["skipped_already_applied"], json!(0), "nerozhodol marker");
    assert_eq!(same["file_fingerprint"], first["file_fingerprint"], "ten istý súbor");
    assert_eq!(
        written_txns(&shared, &book_id),
        vec![("2026-01-05".to_string(), -1250), ("2026-01-06".to_string(), 150000)],
        "re-import toho istého súboru = rovnaký výsledok ako prvýkrát"
    );
    let batch2 = same["batch"].as_str().unwrap().to_string();
    assert_ne!(batch2, batch, "re-import je NOVÁ dávka");

    // (2) **Druhé vrátenie tej istej sumy musí fungovať tiež** — `.mmb` je
    //     najcitlivejší dôkaz: `op_id` derivuje z odtlačku súboru (WI 254)
    //     a `file_a` je ten istý, takže dávka 2 má TÍ ISTÉ `op_id` ako
    //     dávka 1. Kompenzácia preto kľučuje dvojicou `(dávka, operácia)`
    //     (`undo_op_id`); kľučovať len `op_id` by tu znamenalo tichý no-op
    //     s peniazmi v knihe.
    let (status, undo2) = undo(&app, &token, &book_id, &batch2).await;
    assert_eq!(status, StatusCode::OK, "undo druhej dávky: {undo2}");
    assert_eq!(undo2["compensated"], json!(5), "vráti sa aj druhá aplikácia: {undo2}");
    assert_eq!(undo2["skipped_already_applied"], json!(0));
    assert!(written_txns(&shared, &book_id).is_empty(), "peniaze sú opäť von");

    // (3) Iný súbor s tým istým `TRANSID`: `tx_id` je po tvrdom `DELETE`
    //     voľný → peniaze sa napíšu znova, tentokrát z nového súboru.
    let (status, druhy) = commit_mmb(&app, &token, &book_id, &file_b).await;
    assert_eq!(status, StatusCode::OK, "iný súbor, ten istý TRANSID: {druhy}");
    assert_eq!(druhy["applied"], json!(5), "undo zrušil peniaze, import ich vráti");
    assert_eq!(druhy["skipped_already_applied"], json!(0));
    assert_ne!(druhy["file_fingerprint"], first["file_fingerprint"], "iný obsah = iný odtlačok");
    assert_eq!(
        written_txns(&shared, &book_id),
        vec![("2026-01-05".to_string(), -1251), ("2026-01-06".to_string(), 150100)],
        "peniaze sú z nového súboru, nie zrušené staré"
    );
}
