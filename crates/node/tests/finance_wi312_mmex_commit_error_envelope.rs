#![cfg(feature = "module-finance")]
//! **WI 312 (D-127):** chybová obálka REST `POST /m/finance/books/{b}/import/commit`.
//!
//! Wrapper na commit ceste (`crates/node/src/modules/finance/mmex_import.rs`,
//! `map_err` po `store.transactional`) pred opravou **duplicoval menovitý kód**
//! (`{code}: ` prefix pred detailom) a niesol **interný prefix `modul: `**
//! (Display `StoreError::ModuleFailure`, `store.rs:713`) plus interné prefixy
//! etáp `brána: ` / `tvar: ` a pri konflikte aj `SQLite: ` (Display
//! `StoreError::Sql`, `store.rs:673`). D-127 (`rest_accounts.rs:1427` `reject()`,
//! „klient ho nesmie vidieť") zakazuje, aby ich klientská obálka niesla.
//!
//! # Čo stráže tvrdia (per dosiahnuteľný kód)
//!
//! * `wi312_straz_d127_commit_obalka_per_kod` — pre každý REST-dosiahnuteľný
//!   kód: (a) HTTP status + `code` sedia do pinu, (b) `error` neobsahuje
//!   `modul: ` (ani `brána: ` / `tvar: `; pri kóde
//!   `import_conflict_with_existing_data` ani `SQLite: ` — Display-prefix
//!   `StoreError::Sql`, `store.rs:673`, rozhodnutie ownera nad rámec
//!   pôvodného rozsahu: ten istý druh internej predpony ako `modul: `,
//!   precedent na maine zmeraný a nenájdený), (c) menovitý kód sa v `error`
//!   nevyskytuje ani raz (teda určite nie dvakrát — pred opravou stál na
//!   začiatku AJ vo vnútornej vete), (d) informatívna veta brány zostala
//!   celá (orezanie neuštklo hlavičku — vzor stráže `rest_accounts.rs:3055-3070`).
//! * `wi312_book_not_found_za_rolovou_branou_kniznica` — `book_not_found`
//!   knižničného wrapperu **nie je dosiahnuteľný REST dverami**: handler
//!   `commit_import` volá `require_manager` SKÔR než knižnica otvoria
//!   transakciu, a neznáma kniha → 404 `book_not_found` z `require_manager`
//!   (vlastná cesta, nie wrapper; stráž `wi255_commit_vyzaduje_managera`).
//!   Do wrapperu sa `book_not_found` dostane len priamo z knižnice — merané
//!   tu na knižničnej úrovni (`import_mmb` s neexistujúcou knihou).
//! * `wi312_fixtury_d69_commit_error_obalky` — golden fixtúry
//!   `contracts/finance/error_import_*.json` (D-69: píše ich BE golden test,
//!   `UPDATE_CONTRACTS=1`, nikto rukou). Na maine žiadne commit error fixtúry
//!   NEEXISTOVALI (`git ls-tree origin/main contracts/finance/ | grep -i import`
//!   vracia len `import_undo*.json`) — tento test ich pridáva.
//!
//! # Nedosiahnuteľné kódy wrapperu (zdokumentované, nie vymyslené)
//!
//! * `import_op_shape_rejected` (detekcia `tvar: `): `parse_op` tu beží nad
//!   `op_json`, ktoré ZOSTAVIL plánovač z validovaných riadkov — cudzím
//!   `.mmb` sa nedá vyvolať, aby plánovač emitoval operáciu, ktorú
//!   `validate_shape` jeho vlastnej produkcie odmietne. VETVA JE
//!   obranná (defense-in-depth); jej reťazec nemeriame REST dverami,
//!   lebo by to vyžadovalo mock vnútra plánovača.
//! * `import_failed_rolled_back` (fallback): všetky známe chyby tejto cesty
//!   mapujú na menovité vetvy vyššie; fallback chytá len neočakávanú
//!   `StoreError` (napr. I/O na disku). REST dvere ho nevedia vyvolať
//!   deterministicky — nedokumentujeme preň fixtúru, len stráž, že
//!   nesmie zmiznúť (fallback existuje, inak by neznáma chyba skončila
//!   bez kódu).
//!
//! Clean-room D-104: kód MMEX som nečítal; názvy tabuliek/stĺpcov scaffoldingu
//! pochádzajú z opisu formátu doc 1019 §3. Súbor má `mmex` v ceste zámerne —
//! job `clean-room` inak pri MMEX identifikátoroch exituje (D-143).
//!
//! **Syntetické vstupy (D-134):** `.mmb` stavaná testom cez rusqlite, nie
//! MMEX-om (WI 216). Žiadny `or_else`/`unwrap_or` pri čítaní výsledkov (WI 235).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use node::api::SharedStore;
use node::modules::finance::error_envelope::import_envelope_violations;
use node::modules::finance::mmex_import::import_mmb;
use node::modules::finance_import_preview::MAX_IMPORT_BYTES;
use node::modules::finance_mmex::open_mmb_readonly;
use node::store::Store;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (vzor `finance_wi255_mmex_import_commit.rs`) -------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi312-test-media")),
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

fn tmp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("myhsn-wi312-{tag}-{}", std::process::id()));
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
         CREATE TABLE SPLITTRANSACTIONS_V1 (SPLITTRANSID INTEGER PRIMARY KEY, TRANSID INTEGER, CATEGID INTEGER, SUBCATEGID INTEGER, SPLITTRANSAMOUNT REAL, NOTES TEXT, DELETEDTIME TEXT);",
    )
    .expect("schéma scaffoldingu (doc 1019 §3)");
}

fn insert_infotable_and_currency(conn: &Connection) {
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
}

fn finish(conn: &Connection) {
    conn.execute_batch("PRAGMA user_version = 19;").expect("user_version");
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").ok();
}

/// Štandardná fixtúra A (vzor wi255): 1 účet, 1 kategória, 1 príjemca,
/// 2 transakcie (TRANSID 1, 2).
fn scaffold_mmb_bytes(dir: &Path, tag: &str) -> Vec<u8> {
    let path = dir.join(format!("{tag}.mmb"));
    {
        let conn = Connection::open(&path).expect("scaffholding DB");
        create_scaffold_schema(&conn);
        insert_infotable_and_currency(&conn);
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
            "INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, CATEGID, TRANSDATE) VALUES (1, 1, -1, 1, 'Deposit', 1500.00, 1500.00, '', 1, '2026-01-06')",
            [],
        )
        .expect("transakcia 1");
        conn.execute(
            "INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, CATEGID, TRANSDATE) VALUES (2, 1, -1, 1, 'Withdrawal', -12.50, -12.50, '', 1, '2026-01-05')",
            [],
        )
        .expect("transakcia 2");
        finish(&conn);
    }
    std::fs::read(&path).expect("bajty scaffholdingu")
}

/// Fixtúra B pre **cross-file konflikt** (vzor `wi254_fixture_b` v
/// `mmex_mapping.rs`): INÉ entity (účty/kategórie/príjemcovia s inými ID aj
/// názvami — brána ich púšťa), ale **rovnaké TRANSID 1, 2** → deterministické
/// cieľové id transakcie koliduje s tým, čo zapísala fixtúra A →
/// `UNIQUE constraint` v `apply_op` → `import_conflict_with_existing_data`.
fn conflict_b_mmb_bytes(dir: &Path, tag: &str) -> Vec<u8> {
    let path = dir.join(format!("{tag}-b.mmb"));
    {
        let conn = Connection::open(&path).expect("scaffholding DB");
        create_scaffold_schema(&conn);
        insert_infotable_and_currency(&conn);
        conn.execute_batch(
            "INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, CURRENCYID, INITIALBAL) VALUES (20, 'Iny euro ucet', 'Checking', 'Open', 1, 99.99);
             INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, CURRENCYID, INITIALBAL) VALUES (21, 'Druhy iny ucet', 'Cash', 'Open', 1, 50.00);
             INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE, PARENTID) VALUES (120, 'Doprava', 1, -1);
             INSERT INTO PAYEE_V1 (PAYEEID, PAYEENAME) VALUES (220, 'Dodavatel Z');
             INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, NOTES, CATEGID, TRANSDATE) VALUES (1, 20, -1, 220, 'Withdrawal', 10.10, 10.10, '', 'iny obsah', 120, '2026-05-05');
             INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, NOTES, CATEGID, TRANSDATE) VALUES (2, 21, -1, -1, 'Deposit', 20.20, 20.20, '', 'druha ina', -1, '2026-05-06');",
        )
        .expect("fixtúra B (rovnaké TRANSID, iný obsah)");
        finish(&conn);
    }
    std::fs::read(&path).expect("bajty scaffholdingu")
}

/// Fixtúra: hlavička -50.00, splits -20.00 + -20.00 → súčet -40.00 ≠ -50.00
/// (vzor `finance_wi258_*`; nameraný trigger karty 312).
fn split_mismatch_mmb_bytes(dir: &Path, tag: &str) -> Vec<u8> {
    let path = dir.join(format!("{tag}-split.mmb"));
    {
        let conn = Connection::open(&path).expect("scaffholding DB");
        create_scaffold_schema(&conn);
        insert_infotable_and_currency(&conn);
        conn.execute(
            "INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, CURRENCYID, INITIALBAL) VALUES (10, 'Euro ucet', 'Checking', 'Open', 1, 100.0)",
            [],
        )
        .expect("účet");
        conn.execute(
            "INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE, PARENTID) VALUES (1, 'Jedlo', 1, -1)",
            [],
        )
        .expect("kategória");
        conn.execute(
            "INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, CATEGID, TRANSDATE) VALUES (100, 10, -1, -1, 'Withdrawal', -50.00, -50.00, '', -1, '2026-01-06')",
            [],
        )
        .expect("hlavička");
        conn.execute(
            "INSERT INTO SPLITTRANSACTIONS_V1 (SPLITTRANSID, TRANSID, CATEGID, SUBCATEGID, SPLITTRANSAMOUNT, NOTES, DELETEDTIME) VALUES (150, 100, 1, -1, -20.00, NULL, NULL)",
            [],
        )
        .expect("split 1");
        conn.execute(
            "INSERT INTO SPLITTRANSACTIONS_V1 (SPLITTRANSID, TRANSID, CATEGID, SUBCATEGID, SPLITTRANSAMOUNT, NOTES, DELETEDTIME) VALUES (151, 100, 1, -1, -20.00, NULL, NULL)",
            [],
        )
        .expect("split 2");
        finish(&conn);
    }
    std::fs::read(&path).expect("bajty scaffholdingu")
}

/// Fixtúra so **dvojicou účtov s rovnakým názvom** — brána `gate_op` odmietne
/// v transakcii (vzor `wi255_commit_zlyhany_rollback_*`).
fn duplicate_account_mmb_bytes(dir: &Path, tag: &str) -> Vec<u8> {
    let path = dir.join(format!("{tag}-dup.mmb"));
    {
        let conn = Connection::open(&path).expect("scaffholding DB");
        create_scaffold_schema(&conn);
        insert_infotable_and_currency(&conn);
        conn.execute_batch(
            "INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, CURRENCYID, INITIALBAL) VALUES (10, 'Raz', 'Checking', 'Open', 1, 10.0);
             INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, CURRENCYID, INITIALBAL) VALUES (11, 'Raz', 'Term', 'Open', 1, 20.0);",
        )
        .expect("duplicitný názov účtu");
        finish(&conn);
    }
    std::fs::read(&path).expect("bajty scaffholdingu")
}

// --- trigger-per-kód (jeden zdroj pre stráž aj fixtúry) ---------------------

/// Kód + status + DOSLOVNÁ `error` z REST obálky.
struct Obalka {
    status: StatusCode,
    code: String,
    error: String,
    body: Value,
}

async fn trigger_split_sum_mismatch(tag: &str) -> Obalka {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, &format!("wi312-{tag}-split")).await;
    let dir = tmp_dir(&format!("{tag}-split"));
    let bytes = split_mismatch_mmb_bytes(&dir, "mismatch");
    let (status, body) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        bytes,
    )
    .await;
    Obalka {
        status,
        code: body["code"].as_str().unwrap_or_default().to_string(),
        error: body["error"].as_str().unwrap_or_default().to_string(),
        body,
    }
}

async fn trigger_gate_rejected(tag: &str) -> Obalka {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, &format!("wi312-{tag}-gate")).await;
    let dir = tmp_dir(&format!("{tag}-gate"));
    let bytes = duplicate_account_mmb_bytes(&dir, "dup");
    let (status, body) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        bytes,
    )
    .await;
    Obalka {
        status,
        code: body["code"].as_str().unwrap_or_default().to_string(),
        error: body["error"].as_str().unwrap_or_default().to_string(),
        body,
    }
}

async fn trigger_conflict(tag: &str) -> Obalka {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, &format!("wi312-{tag}-conflict")).await;
    let dir = tmp_dir(&format!("{tag}-conflict"));
    let a = scaffold_mmb_bytes(&dir, "a");
    let (status_a, resp_a) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        a,
    )
    .await;
    assert_eq!(
        status_a,
        StatusCode::OK,
        "fixtúra A MUSÍ ísť cez commit (inak konflikt nemeráme): {resp_a}"
    );
    let b = conflict_b_mmb_bytes(&dir, "b");
    let (status, body) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        b,
    )
    .await;
    Obalka {
        status,
        code: body["code"].as_str().unwrap_or_default().to_string(),
        error: body["error"].as_str().unwrap_or_default().to_string(),
        body,
    }
}

// --- golden fixtúry (D-69: píše ich BE golden test, `UPDATE_CONTRACTS=1`) ---

fn contracts_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../contracts/finance")
        .canonicalize()
        .unwrap_or_else(|_| {
            let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/finance");
            std::fs::create_dir_all(&p).expect("create contracts/finance");
            p
        })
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
    assert_eq!(old, want, "kontrakt {} sa líši od fixtureu (ak je zmena zámer, prepíš fixtures)", name);
}

/// **D-69:** fixtúry commit error obálky. Na maine NEEXISTOVALI (žiadny
/// `error_import_*`); tento test ich pridáva generovaním z živého handlera.
/// Status+`code` pinuje aj tu — fixtúra nesmie zmiznúť pod kódom, ktorý
/// drôt neposiela.
#[tokio::test]
async fn wi312_fixtury_d69_commit_error_obalky() {
    let split = trigger_split_sum_mismatch("fx").await;
    assert_eq!(split.status, StatusCode::BAD_REQUEST, "{:?}", split.body);
    assert_eq!(split.code, "import_split_sum_mismatch", "{:?}", split.body);
    write_or_compare("error_import_split_sum_mismatch.json", &split.body);

    let gate = trigger_gate_rejected("fx").await;
    assert_eq!(gate.status, StatusCode::BAD_REQUEST, "{:?}", gate.body);
    assert_eq!(gate.code, "import_op_gate_rejected", "{:?}", gate.body);
    write_or_compare("error_import_op_gate_rejected.json", &gate.body);

    let conflict = trigger_conflict("fx").await;
    assert_eq!(conflict.status, StatusCode::CONFLICT, "{:?}", conflict.body);
    assert_eq!(
        conflict.code,
        "import_conflict_with_existing_data",
        "{:?}",
        conflict.body
    );
    write_or_compare("error_import_conflict_with_existing_data.json", &conflict.body);
}

/// **D-127 stráž per kód** (vzor `rest_accounts.rs:3055-3070`):
/// (a) status + `code` sedia, (b) žiadny interný prefix, (c) menovitý kód
/// sa v `error` neopakuje, (d) informatívna veta zostala.
#[tokio::test]
async fn wi312_straz_d127_commit_obalka_per_kod() {
    // --- import_split_sum_mismatch (400) ---------------------------------
    let o = trigger_split_sum_mismatch("straz").await;
    assert_eq!(o.status, StatusCode::BAD_REQUEST, "(a) status: {:?}", o.body);
    assert_eq!(o.code, "import_split_sum_mismatch", "(a) code: {:?}", o.body);
    assert!(
        import_envelope_violations(&o.code, &o.error).is_empty(),
        "(b)+(c) D-127 (WI 316): interný prefix nesmie byť v `error` nikde a \
         menovitý kód v `error` ani raz. Doktrína má odteraz JEDNO miesto — \
         `error_envelope::import_envelope_violations` — nie tri kópie asercií \
         (N2 z verdiktu #3938): {}",
        o.error
    );
    assert!(
        o.error.contains("split_sum_mismatch:")
            && o.error.contains("súčet riadkov")
            && o.error.contains("nesedí so sumou"),
        "(d) hlavička brány F18d + veta o súčte MUSÍ zostať (WI 258: jedna \
         pravda, jedno meno; WI 327: veta s diakritikou, bez `(minor units)`): {}",
        o.error
    );
    assert!(
        o.error.contains("celá transakcia bola vrátená"),
        "(d) veta o rollbacku MUSÍ zostať (D-64): {}",
        o.error
    );

    // --- import_op_gate_rejected (400) ------------------------------------
    let o = trigger_gate_rejected("straz").await;
    assert_eq!(o.status, StatusCode::BAD_REQUEST, "(a) status: {:?}", o.body);
    assert_eq!(o.code, "import_op_gate_rejected", "(a) code: {:?}", o.body);
    assert!(
        import_envelope_violations(&o.code, &o.error).is_empty(),
        "(b)+(c) D-127 (WI 316): interný prefix nesmie byť v `error` nikde a \
         menovitý kód v `error` ani raz. Doktrína má odteraz JEDNO miesto — \
         `error_envelope::import_envelope_violations` — nie tri kópie asercií \
         (N2 z verdiktu #3938): {}",
        o.error
    );
    assert!(
        o.error.contains("duplicate_name:") && o.error.contains("už v knihe existuje"),
        "(d) hlavička brány `duplicate_name` + veta MUSÍ zostať: {}",
        o.error
    );
    assert!(
        o.error.contains("celá transakcia bola vrátená"),
        "(d) veta o rollbacku MUSÍ zostať: {}",
        o.error
    );

    // --- import_conflict_with_existing_data (409) --------------------------
    let o = trigger_conflict("straz").await;
    assert_eq!(o.status, StatusCode::CONFLICT, "(a) status: {:?}", o.body);
    assert_eq!(
        o.code,
        "import_conflict_with_existing_data",
        "(a) code: {:?}",
        o.body
    );
    assert!(
        import_envelope_violations(&o.code, &o.error).is_empty(),
        "(b)+(c) D-127 (WI 316): interný prefix nesmie byť v `error` nikde a \
         menovitý kód v `error` ani raz. Doktrína má odteraz JEDNO miesto — \
         `error_envelope::import_envelope_violations` — nie tri kópie asercií \
         (N2 z verdiktu #3938): {}",
        o.error
    );
    // **WI 326 — prečo som toto tvrdenie zmenil.** Pôvodné (d) znelo, že
    // `UNIQUE constraint` MUSÍ zostať, lebo to bola „jediná informácia o
    // konflikte“. Zmerané inak: informáciou bolo, že záznam už existuje —
    // a to vie povedať veta, ktorú píše wrapper. Text `UNIQUE constraint
    // failed: fin_transaction.book_id, fin_transaction.tx_id` navyše niesol
    // mená tabuľky a stĺpcov, teda internú schému, a klientovi nedával žiadnu
    // prácu, ktorú by mohol urobiť. Negatívna kontrola je tu preto obojsmerná:
    // schéma MUSÍ preč, informácia MUSÍ zostať. Zvrátenie stráž WI 316
    // (`RULE_SCHEMA_LEAK`) nenechá.
    assert!(
        !o.error.contains("UNIQUE constraint") && !o.error.contains("fin_transaction"),
        "(d) WI 326: konflikt sa klientovi nesmie oznamovať menom schémy: {}",
        o.error
    );
    assert!(
        o.error.contains("už v knihe existuje"),
        "(d) informácia o konflikte MUSÍ zostať — nesmie ju nahradiť mlčanie: {}",
        o.error
    );
    assert!(
        o.error.contains("celá transakcia bola vrátená"),
        "(d) veta o rollbacku MUSÍ zostať: {}",
        o.error
    );
}

/// **`book_not_found` je za rolovou bránou** — REST dvere ho vracia z
/// `require_manager` (404, vlastná správa; stráž `wi255_commit_vyzaduje_managera`),
/// NIE z commit wrapperu. Knižničný `book_not_found` (`sql_err` na
/// `mmex_import.rs:1443`) meráme priamo na knižnici — a aj tam platí D-127:
/// žiadny `modul: `, žiadne opakovanie kódu, informatívna veta zostáva.
#[test]
fn wi312_book_not_found_za_rolovou_branou_kniznica() {
    let shared = store();
    let (author, _token) = make_session(
        &shared,
        "wi312-book-branch",
        &[&seed_for("wi312-book-branch")],
    );
    let dir = tmp_dir("book-branch");
    let bytes = scaffold_mmb_bytes(&dir, "ok");
    let path = dir.join("ok-read.mmb");
    std::fs::write(&path, &bytes).expect("zapis");
    let file = open_mmb_readonly(&path, MAX_IMPORT_BYTES as u64).expect("otvorenie");
    let limits = myhsn_core::modules::ModuleLimits::new(std::collections::BTreeMap::new());
    let err = import_mmb(
        &shared,
        &limits,
        &author,
        "55555555-5555-4555-8555-555555555555",
        &file,
        "wi312-book-branch",
    )
    .expect_err("kniha neexistuje — MUSÍ zlyhať");
    assert_eq!(err.code, "book_not_found", "(a) code (D-64): {err:?}");
    assert!(
        !err.detail.contains("modul: "),
        "(b) D-127: ani knižničný detail nesmie niesť internú predponu: {}",
        err.detail
    );
    assert!(
        !err.detail.contains("book_not_found"),
        "(c) menovitý kód sa nesmie v detaili opakovať (pred opravou: \
         `book_not_found: modul: book_not_found: kniha neexistuje ...`): {}",
        err.detail
    );
    assert!(
        err.detail.contains("kniha neexistuje")
            && err.detail.contains("celá transakcia bola vrátená"),
        "(d) informatívna veta + rollback MUSÍ zostať: {}",
        err.detail
    );
}
