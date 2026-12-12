#![cfg(feature = "module-finance")]
//! **WI 354 (F19c BE): MMEX prílohy v ZIP — import, varovania, zip-slip,
//! limit veľkosti, undo.** Testy sú **cez REST** (dispatch celého routeru),
//! rovnaký harness ako `finance_wi255_mmex_import_commit.rs`.
//!
//! Povinné stráže (mená doslovne z karty):
//! * `wi354_obalka_s_zipom_vlozi_prilohy` — párovanie podľa basename ==
//!   `ATTACHMENT_V1.FILENAME`, súbory cez existujúcu cestu príloh
//!   (media trieda 3, blob na disku, `fin_attachment` viazaný na transakciu);
//! * `wi354_chybajuci_subor_je_varovanie_nie_chyba` — chýbajúci súbor =
//!   menovité varovanie v reporte, zvyšok dávky sa napíše;
//! * `wi354_zip_slip_polozka_je_hlasne_odmietnuta` — externá cesta (`../`)
//!   odmietne celý ZIP kódom `import_attachments_zip_slip`, nič sa nezapíše;
//! * `wi354_zip_nad_limitom_je_hlasne_odmietnuty` — 413
//!   `import_attachments_zip_too_large` so `limit_bytes`;
//! * `wi354_undo_odstrani_importovane_prilohy` — `import/undo` maže
//!   `fin_attachment` aj media riadok; druhé undo je no-op; re-import po
//!   unde funguje (marker zmazaný kompenzáciou, WI 396 doktrína).
//!
//! Syntetické vstupy (D-134): `.mmb` stavaná testom cez rusqlite — **NIE je
//! to MMEX-om vygenerované**. Názvy tabuliek/stĺpcov z opisu formátu doc
//! 1019 §3. Clean-room D-104: kód MMEX som nečítal. Fixtúra
//! `full_v19.attachments.zip` + `full_v19.mmb` sú ale MMEX-om vyrobené dáta
//! (WI 216 manifest) — test `wi354_fixtura_full_v19_...` ich používa ako
//! pravdivý zdroj párovania.
//!
//! Žiadny `or_else`/`unwrap_or` pri čítaní výsledkov (WI 235).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use node::api::SharedStore;
use node::modules::finance::{ROUTES, REST_RIGHTS};
use node::modules::finance_mmex_attachments::{
    entry_base_name, is_safe_entry_path, parse_mmb_zip_envelope,
    MAX_MMEX_ATTACHMENTS_ZIP_BYTES,
};
use node::store::Store;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (vzor `finance_wi255_mmex_import_commit.rs`) ------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn media_dir(name: &str) -> PathBuf {
    let dir = media_path(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("media adresár");
    dir
}

/// Cesta k media adresáru BEZ zmazania — overenie blobov po commite nesmie
/// adresár vyprázdniť (prvýkrát ho creating router).
fn media_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("myhsn-wi354-{name}-media"))
}

fn router_with(shared: SharedStore, name: &str) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(media_dir(name)),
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
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|e| panic!("nie JSON pre POST {path}: {e}"))
    };
    (status, json)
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

// --- syntetická `.mmb` s ATTACHMENT_V1 (D-134 scaffolding) ------------------

fn tmp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("myhsn-wi354-{tag}-{}", std::process::id()));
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
         CREATE TABLE CATEGORY_V1 (CATEGID INTEGER PRIMARY KEY, CATEGNAME TEXT, ACTIVE INTEGER, PARENTID INTEGER);
         CREATE TABLE ATTACHMENT_V1 (ATTACHMENTID INTEGER NOT NULL PRIMARY KEY, REFTYPE TEXT NOT NULL, REFID INTEGER NOT NULL, DESCRIPTION TEXT, FILENAME TEXT NOT NULL);",
    )
    .expect("schéma scaffoldingu (doc 1019 §3 + ATTACHMENT_V1 §3.16)");
}

/// Štandardná fixtúra: 2 účty (EUR scale 2), 1 kategória, 1 príjemca,
/// 3 transakcie (Deposit, Withdrawal, Transfer na druhý účet) a 2 referencie
/// príloh (`ATTACHMENT_V1`) na bežné transakcie 1 a 2.
fn scaffold_mmb_bytes(dir: &Path, tag: &str) -> Vec<u8> {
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
        conn.execute_batch(
            "INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, CURRENCYID, INITIALBAL) VALUES (1, 'Bežný účet', 'Checking', 'Open', 1, 100.00);
             INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, CURRENCYID, INITIALBAL) VALUES (2, 'Sporiace', 'Checking', 'Open', 1, 0.0);",
        )
        .expect("účty");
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
        conn.execute_batch(
            "INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, CATEGID, TRANSDATE) VALUES (1, 1, -1, 1, 'Deposit', 1500.00, 1500.00, '', 1, '2026-01-06');
             INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, CATEGID, TRANSDATE) VALUES (2, 1, -1, 1, 'Withdrawal', -12.50, -12.50, '', 1, '2026-01-05');
             INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, CATEGID, TRANSDATE) VALUES (3, 1, 2, -1, 'Transfer', -50.00, 50.00, '', -1, '2026-01-04');
             INSERT INTO ATTACHMENT_V1 (ATTACHMENTID, REFTYPE, REFID, DESCRIPTION, FILENAME) VALUES (101, 'Transaction', 1, 'uctenka', 'Transaction_1_Attach1.txt');
             INSERT INTO ATTACHMENT_V1 (ATTACHMENTID, REFTYPE, REFID, DESCRIPTION, FILENAME) VALUES (102, 'Transaction', 2, NULL, 'Transaction_2_Attach1.txt');",
        )
        .expect("transakcie + prílohy");
        conn.execute_batch("PRAGMA user_version = 19;").expect("user_version");
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").ok();
    }
    std::fs::read(&path).expect("bajty scaffholdingu")
}

/// ZIP priečinka príloh s MMEX-štruktúrou (vrcholový priečinok + subpriečinok
/// `Transaction/`) — párovanie beží po basename, štruktúra je irelevantná.
fn build_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut buf: Vec<u8> = Vec::new();
    {
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, data) in entries {
            w.start_file(*name, opts).unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap();
    }
    buf
}

/// mmb obálka commit routy: `{file: hex(.mmb), attachments_zip?: hex(ZIP)}`.
fn envelope(mmb: &[u8], zip_bytes: Option<&[u8]>) -> Vec<u8> {
    let mut obj = serde_json::Map::new();
    obj.insert("file".to_string(), json!(to_hex_local(mmb)));
    if let Some(z) = zip_bytes {
        obj.insert("attachments_zip".to_string(), json!(to_hex_local(z)));
    }
    serde_json::to_vec(&Value::Object(obj)).unwrap()
}

async fn commit_envelope(
    app: &axum::Router,
    book_id: &str,
    token: &str,
    body: Vec<u8>,
) -> (StatusCode, Value) {
    call_raw(
        app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(token),
        body,
    )
    .await
}

async fn undo_batch(app: &axum::Router, book_id: &str, token: &str, batch: &str) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/import/undo"),
        Some(token),
        Some(json!({"batch_id": batch})),
    )
    .await
}

fn count(shared: &SharedStore, sql: &str) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, [], |row| row.get::<_, i64>(0))
        .expect("počet riadkov")
}

fn attachment_rows(shared: &SharedStore, book_id: &str) -> Vec<(String, String, String)> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let mut stmt = s
        .read_conn()
        .prepare(
            "SELECT attachment_id, tx_id, media_id FROM fin_attachment \
             WHERE book_id = ?1 ORDER BY attachment_id",
        )
        .unwrap();
    stmt.query_map([book_id], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

fn warnings_of(resp: &Value) -> Vec<String> {
    resp["attachments"]["warnings"]
        .as_array()
        .map(|a| a.iter().map(|v| v.as_str().unwrap().to_string()).collect())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// (a) deklarácia: ruta sa nemení (commit/undo existujú od WI 255/300)
// ---------------------------------------------------------------------------

#[test]
fn wi354_ruta_commit_existuje_a_nova_nevznikla() {
    // WI 354 je aditívna grammatica TEJ ISTej routy — žiadna nová ruta.
    let path = "/m/finance/books/{b}/import/commit";
    assert!(
        ROUTES.iter().any(|(p, m)| *p == path && *m == axum::http::Method::POST),
        "ROUTES musí obsahovať POST {path}"
    );
    assert!(
        REST_RIGHTS
            .iter()
            .any(|s| s.path == path && s.method == "POST"),
        "REST_RIGHTS musí obsahovať POST {path}"
    );
}

// ---------------------------------------------------------------------------
// (b) HAPPY PATH: obálka s ZIPom vloží prílohy existujúcou cestou
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi354_obalka_s_zipom_vlozi_prilohy() {
    let shared = store();
    let app = router_with(shared.clone(), "happy");
    let (book_id, token) = create_book_as(&app, &shared, "wi354-happy").await;
    let dir = tmp_dir("happy");
    let mmb = scaffold_mmb_bytes(&dir, "scaffold");
    let zip = build_zip(&[
        ("MMEX_Attachments/readme.txt", b"MMEX attachment folder readme"),
        (
            "MMEX_Attachments/Transaction/Transaction_1_Attach1.txt",
            b"uctenka tesco 12.50",
        ),
        (
            "MMEX_Attachments/Transaction/Transaction_2_Attach1.txt",
            b"faktura cerpadlo",
        ),
    ]);

    let (status, resp) = commit_envelope(&app, &book_id, &token, envelope(&mmb, Some(&zip))).await;
    assert_eq!(status, StatusCode::OK, "commit mmb+zip: {resp}");
    assert_eq!(resp["detected_format"], "mmb", "formát ostáva mmb: {resp}");
    assert_eq!(resp["attachments"]["referenced"], 2, "2 referencie: {resp}");
    assert_eq!(resp["attachments"]["imported"], 2, "2 importy: {resp}");
    assert_eq!(resp["attachments"]["entries"], 3, "3 položiek v ZIP: {resp}");
    assert_eq!(resp["per_table"]["fin_attachment"], 2, "per_table: {resp}");
    let warns = warnings_of(&resp);
    assert!(
        warns.iter().any(|w| w.starts_with("attachment_unpaired")),
        "readme ZIP položky bez referencie = varovanie unpaired: {warns:?}"
    );

    // projekcia: 2 riadky fin_attachment, oba viazané na transakcie dávky
    let rows = attachment_rows(&shared, &book_id);
    assert_eq!(rows.len(), 2, "fin_attachment: {rows:?}");
    let tx_ids: std::collections::HashSet<String> =
        count_tx_ids(&shared, &book_id);
    for (_, tx, media) in &rows {
        assert!(
            tx_ids.contains(tx),
            "príloha {tx} viaže na transakciu tej istej dávky"
        );
        assert_eq!(media.len(), 64, "media_id je hex 64: {media}");
    }

    // media vrstva: oba bloby povýšené na triedu 3, súbory na disku
    assert_eq!(
        count(&shared, "SELECT COUNT(*) FROM media WHERE class = 3"),
        2,
        "media trieda 3"
    );
    assert_eq!(
        count(&shared, "SELECT COUNT(*) FROM media WHERE class = 0"),
        0,
        "po importe nezostáva pominuteľný riadok"
    );
    let mdir = media_path("happy");
    for (_, _, media) in &rows {
        let path = mdir.join(format!("{media}.bin"));
        let data = std::fs::read(&path).unwrap_or_else(|e| {
            panic!("blob {} na disku: {e}", path.display())
        });
        assert!(!data.is_empty(), "blob nie je prázdny");
    }
    // obsah blobov = súbory z ZIP (integrita cesty; per-súborové mapovanie
    // dokazuje fixture test dole — tu stačí množina oboch blobov)
    let mut blobs: Vec<Vec<u8>> = rows
        .iter()
        .map(|(_, _, media)| std::fs::read(mdir.join(format!("{media}.bin"))).unwrap())
        .collect();
    blobs.sort();
    let mut expected = vec![b"uctenka tesco 12.50".to_vec(), b"faktura cerpadlo".to_vec()];
    expected.sort();
    assert_eq!(blobs, expected, "bloby = súbory ZIP položiek");
}

fn count_tx_ids(shared: &SharedStore, book_id: &str) -> std::collections::HashSet<String> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let mut stmt = s
        .read_conn()
        .prepare("SELECT tx_id FROM fin_transaction WHERE book_id = ?1")
        .unwrap();
    stmt.query_map([book_id], |r| r.get::<_, String>(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

// ---------------------------------------------------------------------------
// (c) CHÝBAJÚCI Súbor = varovanie, nie chyba (karta, kritérium 2)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi354_chybajuci_subor_je_varovanie_nie_chyba() {
    let shared = store();
    let app = router_with(shared.clone(), "missing");
    let (book_id, token) = create_book_as(&app, &shared, "wi354-missing").await;
    let dir = tmp_dir("missing");
    let mmb = scaffold_mmb_bytes(&dir, "scaffold");
    // ZIP obsahuje len prvý súbor — druhá referencia (102) nemá súbor v ZIP
    let zip = build_zip(&[(
        "MMEX_Attachments/Transaction/Transaction_1_Attach1.txt",
        b"uctenka tesco 12.50",
    )]);

    let (status, resp) = commit_envelope(&app, &book_id, &token, envelope(&mmb, Some(&zip))).await;
    assert_eq!(status, StatusCode::OK, "commit prežije chýbajúci súbor: {resp}");
    assert_eq!(resp["attachments"]["referenced"], 2, "{resp}");
    assert_eq!(resp["attachments"]["imported"], 1, "importuje sa lenPAIR: {resp}");
    let warns = warnings_of(&resp);
    let missing: Vec<&String> = warns
        .iter()
        .filter(|w| w.starts_with("attachment_file_missing"))
        .collect();
    assert_eq!(missing.len(), 1, "práve jedno varovanie missing: {warns:?}");
    assert!(
        missing[0].contains("102"),
        "varovanie niesie ATTACHMENTID chýbajúceho súboru: {}",
        missing[0]
    );
    assert!(
        missing[0].contains("Transaction_2_Attach1.txt"),
        "varovanie niesie meno súboru: {}",
        missing[0]
    );
    // zvyšok dávky sa napísal: transakcie ÁNO, príloha len jedna
    assert_eq!(attachment_rows(&shared, &book_id).len(), 1);
    assert!(count(&shared, "SELECT COUNT(*) FROM fin_transaction") >= 3);
}

// ---------------------------------------------------------------------------
// (d) ZIP-SLIP: externá cesta odmietne celý ZIP hlasno (karta, kritérium 3)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi354_zip_slip_polozka_je_hlasne_odmietnuta() {
    let shared = store();
    let app = router_with(shared.clone(), "slip");
    let (book_id, token) = create_book_as(&app, &shared, "wi354-slip").await;
    let dir = tmp_dir("slip");
    let mmb = scaffold_mmb_bytes(&dir, "scaffold");
    let zip = build_zip(&[
        (
            "MMEX_Attachments/Transaction/Transaction_1_Attach1.txt",
            b"uctenka",
        ),
        ("../evil.txt", b"zip slip pokus"),
    ]);

    let pred_att = count(&shared, "SELECT COUNT(*) FROM fin_attachment");
    let pred_tx = count(&shared, "SELECT COUNT(*) FROM fin_transaction");
    let (status, resp) = commit_envelope(&app, &book_id, &token, envelope(&mmb, Some(&zip))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "slip = 400: {resp}");
    assert_eq!(
        resp["code"], "import_attachments_zip_slip",
        "menovitý kód D-64: {resp}"
    );
    assert_eq!(
        count(&shared, "SELECT COUNT(*) FROM fin_attachment"),
        pred_att,
        "nič sa nezapísalo"
    );
    assert_eq!(
        count(&shared, "SELECT COUNT(*) FROM fin_transaction"),
        pred_tx,
        "nič sa nezapísalo"
    );
    assert_eq!(
        count(&shared, "SELECT COUNT(*) FROM media WHERE class = 3"),
        0,
        "žiadny blob sa nezdvihol"
    );
}

#[tokio::test]
async fn wi354_zip_absolutna_cesta_je_slip() {
    let shared = store();
    let app = router_with(shared.clone(), "slip-abs");
    let (book_id, token) = create_book_as(&app, &shared, "wi354-slip-abs").await;
    let dir = tmp_dir("slip-abs");
    let mmb = scaffold_mmb_bytes(&dir, "scaffold");
    let zip = build_zip(&[("/etc/evil.txt", b"absolutna cesta")]);
    let (status, resp) = commit_envelope(&app, &book_id, &token, envelope(&mmb, Some(&zip))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{resp}");
    assert_eq!(resp["code"], "import_attachments_zip_slip", "{resp}");
}

// ---------------------------------------------------------------------------
// (e) Veľkosť ZIP: limit payloadu (karta, kritérium 4)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi354_zip_nad_limitom_je_hlasne_odmietnuty() {
    let shared = store();
    let app = router_with(shared.clone(), "toolarge");
    let (book_id, token) = create_book_as(&app, &shared, "wi354-toolarge").await;
    let dir = tmp_dir("toolarge");
    let mmb = scaffold_mmb_bytes(&dir, "scaffold");
    // 8 MiB + 1 B komprimovaného payloadu — deterministický nekomprimovateľný
    // obsah (LCG bajty), stored meta aby veľkosť sedala presne
    let big: Vec<u8> = {
        let mut h: u32 = 0x2545_F491;
        (0..MAX_MMEX_ATTACHMENTS_ZIP_BYTES + 1)
            .map(|_| {
                h = h.wrapping_mul(1664525).wrapping_add(1013904223);
                (h >> 24) as u8
            })
            .collect()
    };
    let mut zbuf: Vec<u8> = Vec::new();
    {
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(&mut zbuf));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        w.start_file("big.bin", opts).unwrap();
        w.write_all(&big).unwrap();
        w.finish().unwrap();
    }
    assert!(
        zbuf.len() > MAX_MMEX_ATTACHMENTS_ZIP_BYTES,
        "test fixtura musí byť nad limitom ({} B)",
        zbuf.len()
    );

    let (status, resp) =
        commit_envelope(&app, &book_id, &token, envelope(&mmb, Some(&zbuf))).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "413: {resp}");
    assert_eq!(
        resp["code"], "import_attachments_zip_too_large",
        "menovitý kód: {resp}"
    );
    assert_eq!(
        count(&shared, "SELECT COUNT(*) FROM fin_attachment"),
        0,
        "nič sa nezapísalo"
    );
}

// ---------------------------------------------------------------------------
// (f) UNDO: importované prílohy sa odstraňia (karta, kritérium 5)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi354_undo_odstrani_importovane_prilohy() {
    let shared = store();
    let app = router_with(shared.clone(), "undo");
    let (book_id, token) = create_book_as(&app, &shared, "wi354-undo").await;
    let dir = tmp_dir("undo");
    let mmb = scaffold_mmb_bytes(&dir, "scaffold");
    let zip = build_zip(&[
        (
            "MMEX_Attachments/Transaction/Transaction_1_Attach1.txt",
            b"uctenka",
        ),
        (
            "MMEX_Attachments/Transaction/Transaction_2_Attach1.txt",
            b"faktura",
        ),
    ]);
    let (status, resp) = commit_envelope(&app, &book_id, &token, envelope(&mmb, Some(&zip))).await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    let batch = resp["batch"].as_str().unwrap().to_string();
    assert_eq!(attachment_rows(&shared, &book_id).len(), 2);

    let (status, undo) = undo_batch(&app, &book_id, &token, &batch).await;
    assert_eq!(status, StatusCode::OK, "undo: {undo}");
    // kompenzácie obsahujú prílohy
    let att_targets: Vec<&Value> = undo["targets"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["target_type"] == "attachment_add")
        .collect();
    assert_eq!(att_targets.len(), 2, "2 kompenzácie príloh: {undo}");

    // projekcia aj media sú prázdne (tvrdé zmazanie, #3809 doktrína)
    assert_eq!(
        count(&shared, "SELECT COUNT(*) FROM fin_attachment"),
        0,
        "fin_attachment zmazané"
    );
    assert_eq!(
        count(&shared, "SELECT COUNT(*) FROM media"),
        0,
        "media riadky zmazané"
    );
    assert_eq!(
        count(&shared, "SELECT COUNT(*) FROM fin_transaction"),
        0,
        "transakcie dávky tiež"
    );

    // druhé undo je no-op (idempotencia T2)
    let (status, undo2) = undo_batch(&app, &book_id, &token, &batch).await;
    assert_eq!(status, StatusCode::OK, "druhé undo: {undo2}");
    assert_eq!(undo2["compensated"], 0, "{undo2}");
    assert!(
        undo2["skipped_already_applied"].as_u64().unwrap() > 0,
        "preskočené kompenzácie: {undo2}"
    );

    // re-import po unde funguje: markery sú zmazané kompenzáciou (WI 396)
    let (status, resp2) =
        commit_envelope(&app, &book_id, &token, envelope(&mmb, Some(&zip))).await;
    assert_eq!(status, StatusCode::OK, "re-import po unde: {resp2}");
    assert!(
        resp2["applied"].as_u64().unwrap() > 0,
        "re-import napíše znova: {resp2}"
    );
    assert_eq!(attachment_rows(&shared, &book_id).len(), 2, "prílohy sú späť");
}

// ---------------------------------------------------------------------------
// (g) Idempotencia: druhý commit tej istej obálky nič nepridá
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi354_druhy_commit_tejs_istej_obalky_nova_riadkov() {
    let shared = store();
    let app = router_with(shared.clone(), "idemp");
    let (book_id, token) = create_book_as(&app, &shared, "wi354-idemp").await;
    let dir = tmp_dir("idemp");
    let mmb = scaffold_mmb_bytes(&dir, "scaffold");
    let zip = build_zip(&[(
        "MMEX_Attachments/Transaction/Transaction_1_Attach1.txt",
        b"uctenka",
    )]);
    let body = envelope(&mmb, Some(&zip));

    let (status, first) = commit_envelope(&app, &book_id, &token, body.clone()).await;
    assert_eq!(status, StatusCode::OK, "prvý commit: {first}");
    let (status, second) = commit_envelope(&app, &book_id, &token, body).await;
    assert_eq!(status, StatusCode::OK, "druhý commit: {second}");
    assert_eq!(second["applied"], 0, "druhý commit nič neaplikuje: {second}");
    assert!(
        second["skipped_already_applied"].as_u64().unwrap()
            == first["ops_total"].as_u64().unwrap(),
        "všetko preskočené: {second}"
    );
    assert_eq!(
        count(&shared, "SELECT COUNT(*) FROM fin_attachment"),
        1,
        "príloha ostáva jedna"
    );
    assert_eq!(
        count(&shared, "SELECT COUNT(*) FROM media"),
        1,
        "media riadok ostáva jeden"
    );
}

// ---------------------------------------------------------------------------
// (h) Varovania mimo happy path: reftype, transfer, kôš, prasknutá ref
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi354_reftype_mimo_transakciu_varovanie() {
    let shared = store();
    let app = router_with(shared.clone(), "reftype");
    let (book_id, token) = create_book_as(&app, &shared, "wi354-reftype").await;
    let dir = tmp_dir("reftype");
    let mut mmb = scaffold_mmb_bytes(&dir, "scaffold");
    // pragma: pridaj referenciu na Payee (cieľ, ktorý fin_attachment nemá)
    {
        let path = dir.join("reftype.mmb");
        std::fs::write(&path, &mmb).unwrap();
        let conn = Connection::open(&path).unwrap();
        conn.execute(
            "INSERT INTO ATTACHMENT_V1 (ATTACHMENTID, REFTYPE, REFID, DESCRIPTION, FILENAME) \
             VALUES (201, 'Payee', 1, 'letak', 'Payee_1_Attach1.txt')",
            [],
        )
        .unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").ok();
        drop(conn);
        mmb = std::fs::read(&path).unwrap();
    }
    let zip = build_zip(&[("Payee_1_Attach1.txt", b"letak subor")]);
    let (status, resp) = commit_envelope(&app, &book_id, &token, envelope(&mmb, Some(&zip))).await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    let warns = warnings_of(&resp);
    assert!(
        warns
            .iter()
            .any(|w| w.starts_with("attachment_reftype_unsupported") && w.contains("201")),
        "varovanie reftype s ID: {warns:?}"
    );
    assert_eq!(resp["attachments"]["imported"], 0, "{resp}");
}

#[tokio::test]
async fn wi354_transfer_priloha_varovanie_unbound() {
    let shared = store();
    let app = router_with(shared.clone(), "transfer");
    let (book_id, token) = create_book_as(&app, &shared, "wi354-transfer").await;
    let dir = tmp_dir("transfer");
    let mut mmb = scaffold_mmb_bytes(&dir, "scaffold");
    {
        let path = dir.join("transfer.mmb");
        std::fs::write(&path, &mmb).unwrap();
        let conn = Connection::open(&path).unwrap();
        // referencia na TRANSFER (transakcia 3) — dve nohy, karta nevedí ktorá
        conn.execute(
            "INSERT INTO ATTACHMENT_V1 (ATTACHMENTID, REFTYPE, REFID, DESCRIPTION, FILENAME) \
             VALUES (301, 'Transaction', 3, 'prevod', 'Transaction_3_Attach1.txt')",
            [],
        )
        .unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").ok();
        drop(conn);
        mmb = std::fs::read(&path).unwrap();
    }
    let zip = build_zip(&[
        ("Transaction_1_Attach1.txt", b"uctenka"),
        ("Transaction_2_Attach1.txt", b"faktura"),
        ("Transaction_3_Attach1.txt", b"prevod subor"),
    ]);
    let (status, resp) = commit_envelope(&app, &book_id, &token, envelope(&mmb, Some(&zip))).await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    let warns = warnings_of(&resp);
    assert!(
        warns
            .iter()
            .any(|w| w.starts_with("attachment_transfer_unbound") && w.contains("301")),
        "varovanie transfer unbound: {warns:?}"
    );
    // prílohy na bežné transakcie (101, 102) sa napriek tomu importujú
    assert_eq!(resp["attachments"]["imported"], 2, "{resp}");
}

#[tokio::test]
async fn wi354_kos_a_prasknuta_referencia_varovania() {
    let shared = store();
    let app = router_with(shared.clone(), "trash-dangling");
    let (book_id, token) = create_book_as(&app, &shared, "wi354-trash").await;
    let dir = tmp_dir("trash");
    let mut mmb = scaffold_mmb_bytes(&dir, "scaffold");
    {
        let path = dir.join("trash.mmb");
        std::fs::write(&path, &mmb).unwrap();
        let conn = Connection::open(&path).unwrap();
        // transakcia v koši + prasknutá referencia
        conn.execute(
            "INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, CATEGID, TRANSDATE, DELETEDTIME) \
             VALUES (4, 1, -1, 1, 'Withdrawal', -5.00, -5.00, '', 1, '2026-01-03', '2026-02-01T10:00:00')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO ATTACHMENT_V1 (ATTACHMENTID, REFTYPE, REFID, DESCRIPTION, FILENAME) \
             VALUES (401, 'Transaction', 4, 'kos', 'Transaction_4_Attach1.txt')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO ATTACHMENT_V1 (ATTACHMENTID, REFTYPE, REFID, DESCRIPTION, FILENAME) \
             VALUES (402, 'Transaction', 999, 'dangling', 'Transaction_999_Attach1.txt')",
            [],
        )
        .unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").ok();
        drop(conn);
        mmb = std::fs::read(&path).unwrap();
    }
    let zip = build_zip(&[
        ("Transaction_1_Attach1.txt", b"uctenka"),
        ("Transaction_2_Attach1.txt", b"faktura"),
        ("Transaction_4_Attach1.txt", b"kos subor"),
        ("Transaction_999_Attach1.txt", b"dangling subor"),
    ]);
    let (status, resp) = commit_envelope(&app, &book_id, &token, envelope(&mmb, Some(&zip))).await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    let warns = warnings_of(&resp);
    assert!(
        warns
            .iter()
            .any(|w| w.starts_with("attachment_tx_trashed") && w.contains("401")),
        "varovanie kos: {warns:?}"
    );
    assert!(
        warns
            .iter()
            .any(|w| w.starts_with("attachment_tx_not_found") && w.contains("402")),
        "varovanie prasknuta referenca: {warns:?}"
    );
    // importujú sa len pôvodné dve (101, 102)
    assert_eq!(resp["attachments"]["imported"], 2, "{resp}");
}

// ---------------------------------------------------------------------------
// (i) Obálka bez ZIP = raw import (odpoveď bez `attachments`)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi354_obalka_bez_zip_sa_sprava_ako_raw_mmb() {
    let shared = store();
    let app = router_with(shared.clone(), "nozip");
    let (book_id, token) = create_book_as(&app, &shared, "wi354-nozip").await;
    let dir = tmp_dir("nozip");
    let mmb = scaffold_mmb_bytes(&dir, "scaffold");
    let (status, resp) = commit_envelope(&app, &book_id, &token, envelope(&mmb, None)).await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    assert!(
        resp.get("attachments").is_none(),
        "obálka bez ZIP pole attachments nemá (D-69): {resp}"
    );
    assert_eq!(
        count(&shared, "SELECT COUNT(*) FROM fin_attachment"),
        0,
        "žiadne prílohy"
    );
    assert!(count(&shared, "SELECT COUNT(*) FROM fin_transaction") >= 3);
}

// ---------------------------------------------------------------------------
// (j) Parser obálky: csv/qif/ofx obálky sa nesmú stratiť (spätná kompat.)
// ---------------------------------------------------------------------------

#[test]
fn wi354_parser_obalky_baje_na_bajty_kompatibilny() {
    // csv obálka (file nie je SQLite) → None (padne do csv vetvy)
    let csv_env = serde_json::to_vec(&json!({
        "file": to_hex_local(b"Datum;Suma\n2026-01-01;-10,00\n"),
        "account_id": "0e6f1f2c-3a4b-4c5d-8e9f-0a1b2c3d4e5f",
    }))
    .unwrap();
    let out = parse_mmb_zip_envelope(&csv_env).unwrap();
    assert!(out.is_none(), "csv obálka nie je mmb obálka");

    // raw text (nie JSON) → None
    assert!(parse_mmb_zip_envelope(b"Datum;Suma\n").unwrap().is_none());
    // JSON bez kľúča file → None
    assert!(parse_mmb_zip_envelope(br#"{"batch_id": "x"}"#).unwrap().is_none());

    // mmb obálka → Some
    let mut mmb_bytes = b"SQLite format 3\0".to_vec();
    mmb_bytes.extend_from_slice(&[0u8; 64]);
    let env = serde_json::to_vec(&json!({"file": to_hex_local(&mmb_bytes)})).unwrap();
    let out = parse_mmb_zip_envelope(&env).unwrap().expect("mmb obálka");
    assert_eq!(out.file, mmb_bytes);
    assert!(out.zip.is_none());

    // mmb obálka s ZIP → Some + zip
    let env = serde_json::to_vec(&json!({
        "file": to_hex_local(&mmb_bytes),
        "attachments_zip": to_hex_local(b"PK\x03\x04fake"),
    }))
    .unwrap();
    let out = parse_mmb_zip_envelope(&env).unwrap().expect("mmb+zip obálka");
    assert_eq!(out.zip.as_deref(), Some(&b"PK\x03\x04fake"[..]));

}

/// Chybové kódy obálky sa merajú CEZ REST (kódy `ApiError` sú internally —
/// testy ich vidia len z odpovede routy, rovnako ako všetky existujúce
/// stráže importu).
#[tokio::test]
async fn wi354_obalka_neznamy_kluc_a_neplatny_hex_menovite_chyby() {
    let shared = store();
    let app = router_with(shared.clone(), "env-err");
    let (book_id, token) = create_book_as(&app, &shared, "wi354-env-err").await;
    let mut mmb_bytes = b"SQLite format 3\0".to_vec();
    mmb_bytes.extend_from_slice(&[0u8; 64]);

    // neznámy kľúč → menovitá chyba obálky (WI 162)
    let env = serde_json::to_vec(&json!({
        "file": to_hex_local(&mmb_bytes),
        "mapping": [],
    }))
    .unwrap();
    let (status, resp) = commit_envelope(&app, &book_id, &token, env).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{resp}");
    assert_eq!(resp["code"], "import_commit_envelope_invalid", "{resp}");

    // neplatný hex `file` → menovitá chyba dekódovania
    let env = serde_json::to_vec(&json!({"file": "zzz-not-hex"})).unwrap();
    let (status, resp) = commit_envelope(&app, &book_id, &token, env).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{resp}");
    assert_eq!(resp["code"], "import_commit_file_undecodable", "{resp}");

    // neplatný hex `attachments_zip` → tá istá abeceda
    let env = serde_json::to_vec(&json!({
        "file": to_hex_local(&mmb_bytes),
        "attachments_zip": "not-hex",
    }))
    .unwrap();
    let (status, resp) = commit_envelope(&app, &book_id, &token, env).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{resp}");
    assert_eq!(resp["code"], "import_commit_file_undecodable", "{resp}");
}

#[test]
fn wi354_zip_slip_straz_jednotkovo() {
    // bezpečné cesty
    assert!(is_safe_entry_path("readme.txt"));
    assert!(is_safe_entry_path("MMEX_Attachments/Transaction/Transaction_1_Attach1.txt"));
    assert!(is_safe_entry_path("a/./b.txt"));
    // externé cesty
    assert!(!is_safe_entry_path("../evil.txt"));
    assert!(!is_safe_entry_path("a/../../evil.txt"));
    assert!(!is_safe_entry_path("/etc/passwd"));
    assert!(!is_safe_entry_path("\\windows\\system32"));
    assert!(!is_safe_entry_path("C:/evil.txt"));
    assert!(!is_safe_entry_path(""));
    // basename
    assert_eq!(entry_base_name("a/b/Transaction_1_Attach1.txt"), "Transaction_1_Attach1.txt");
    assert_eq!(entry_base_name("Transaction_1_Attach1.txt"), "Transaction_1_Attach1.txt");
    assert_eq!(entry_base_name("a\\b.txt"), "b.txt");
}

// ---------------------------------------------------------------------------
// (k) Pravdivá fixtúra: full_v19.mmb + full_v19.attachments.zip (MMEX dáta)
// ---------------------------------------------------------------------------

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mmex")
}

/// Kópia `full_v19.mmb` bez jediného riadku účtu `Shares` — presne ten istý
/// postup ako `finance_wi255_mmex_import_commit.rs::full_v19_no_shares_bytes`
/// (write-cesta typ `Shares` menovite odmieta, WI 247; účet nemá transakcie,
/// takže kópia nemění import ostatných tabuliek). Príloha fixtúry viaže na
/// bežnú Withdrawal transakciu bežného účtu — kópiou nedotknutá.
fn full_v19_no_shares_bytes(dir: &Path) -> Vec<u8> {
    let path = dir.join("full_v19-no-shares.mmb");
    std::fs::write(&path, std::fs::read(fixtures_dir().join("full_v19.mmb")).expect("fixtúra"))
        .expect("kópia fixtúry");
    {
        let conn = Connection::open(&path).expect("kópia full_v19");
        let n = conn
            .execute("DELETE FROM ACCOUNTLIST_V1 WHERE ACCOUNTTYPE = 'Shares'", [])
            .expect("vyňatie Shares účtu");
        assert_eq!(n, 1, "vo fixtúre je práve jeden účet typu 'Shares'");
        let refs: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM CHECKINGACCOUNT_V1                  WHERE ACCOUNTID = 1796229945417843 OR TOACCOUNTID = 1796229945417843",
                [],
                |r| r.get(0),
            )
            .expect("referencie na Shares účet");
        assert_eq!(refs, 0, "Shares účet nesmie mať transakcie");
        // príloha fixtúry musí prežiť kópiu (párovacie dáta)
        let atts: i64 = conn
            .query_row("SELECT COUNT(*) FROM ATTACHMENT_V1", [], |r| r.get(0))
            .expect("ATTACHMENT_V1");
        assert_eq!(atts, 1, "fixtúra má práve jednu referenciu prílohy");
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").ok();
    }
    std::fs::read(&path).expect("bajty kópie")
}

#[tokio::test]
async fn wi354_fixtura_full_v19_parovanie_s_realnym_zipom() {
    let shared = store();
    let app = router_with(shared.clone(), "fixture");
    let (book_id, token) = create_book_as(&app, &shared, "wi354-fixture").await;
    let dir = tmp_dir("fixture");
    let mmb = full_v19_no_shares_bytes(&dir);
    let zip = std::fs::read(fixtures_dir().join("full_v19.attachments.zip"))
        .expect("fixtúra full_v19.attachments.zip");

    let (status, resp) = commit_envelope(&app, &book_id, &token, envelope(&mmb, Some(&zip))).await;
    assert_eq!(status, StatusCode::OK, "commit fixtúry s prílohami: {resp}");
    // ATTACHMENT_V1 fixtúry má 1 referenciu (Transaction, Withdrawal)
    assert_eq!(resp["attachments"]["referenced"], 1, "{resp}");
    assert_eq!(resp["attachments"]["imported"], 1, "{resp}");
    let warns = warnings_of(&resp);
    assert!(
        warns.iter().any(|w| w.starts_with("attachment_unpaired")),
        "readme.txt položky ZIP bez referencie: {warns:?}"
    );
    // presné párovanie: basename Transaction_1796235501319836_Attach1.txt
    let rows = attachment_rows(&shared, &book_id);
    assert_eq!(rows.len(), 1, "{rows:?}");
    let media_id = &rows[0].2;
    let blob = std::fs::read(media_path("fixture").join(format!("{media_id}.bin")))
        .expect("blob na disku");
    assert_eq!(blob.len(), 51, "blob má veľkosť súboru z fixtúry (51 B)");
    // media riadok je trieda 3 (povýšený viazbou)
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let cls: i64 = s
        .read_conn()
        .query_row(
            "SELECT class FROM media WHERE id = ?1",
            rusqlite::params![media_id],
            |r| r.get(0),
        )
        .expect("media riadok prílohy");
    assert_eq!(cls, 3, "blob povýšený na triedu 3");
}