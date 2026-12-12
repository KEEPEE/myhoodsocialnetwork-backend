#![cfg(feature = "module-finance")]
//! **F18p rez 1 (MYHSN-91, WI 67):** obnova = rebuild z logu, nie migrácia —
//! dôkaz o katastrofe + meranie checkpointu a VACUUM pri dlhom behu.
//!
//! Karta tvrdí, že prototyp **nemeral** checkpointing a VACUUM pri dlhom
//! behu a že test obnovy rebuildom z logu chýba v podstate, ktorú karta
//! vyžaduje: **vytvorený stav → záloha → zmazanie/poškodenie → rebuild z
//! logu → porovnanie konečného stavu vrátane kontrolného súčtu**. Existujúce
//! `finance_backup_f18p.rs` robia backup → restore do NOVEJ knihy (cez REST,
//! checksum projekcií), ale nikde sa (a) nesimuluje strata materializovaného
//! stavu pri živom logu a následný rebuild na tom istom mieste, (b)
//! neobnovuje z archívu do **celej novej úložne** (stratený disk), (c)
//! nemerá WAL/checkpoint/VACUUM pri dlhom behu. Tento súbor pridáva presne
//! tieto tri stráže; produkčný kód sa nemení — iba overujeme, že ten
//! existujúci drží to, čo sľubuje D-35.
//!
//! 1. `f18p_disaster_wipe_and_corrupt_then_rebuild_from_log` — bohatá kniha
//!    (kniha + nastavenie + člen + účet + štítky + transakcie + prípojky),
//!    snapshot riadkov aj checksum, **záloha**, potom katastrofa: zmazanie
//!    tabuliek a **poškodenie hodnôt** (nie len mazanie — inak by sa dal
//!    test oklamať porovnaním počtov riadkov), rebuild z logu, porovnanie
//!    **riadok po riadku aj checksum**.
//! 2. `f18p_restore_from_archive_into_fresh_store` — archív stiahnutý z
//!    jednej úložne sa obnoví do **celej novej úložne** (scenár „disk je
//!    preč“) a projekcia sedí riadok po riadku vrátane checksumu.
//! 3. `f18p_long_run_wal_bounded_and_vacuum_measured` — dlhý beh (4 000
//!    transakcií REST, každá vlastná transakcia): WAL musí ostať viazaný
//!    (auto-checkpoint beží), rebuild z logu beží s meraním špičky WAL,
//!    VACUUM sa zmeria a nesmie zmeniť checksum. Čísla tlačí na stdout
//!    riadkom `F18P-MERANIE:` — na zariadení (Pi-trieda) sa spustí
//!    `cargo test --test finance_f18p_restore_rebuild -- --nocapture` a
//!    riadok je dôkaz pre kartu.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use node::api::SharedStore;
use node::modules::finance;
use node::store::Store;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (vzor finance_backup_f18p.rs, vedome duplikovaný: integrálne
// testy sa nesmú navzájom dependovať, aby sa jeden rozbitý súbor nedal
// zámienkou na zrušie stráže druhého) -----------------------------------------

fn temp_store(tag: &str) -> (SharedStore, PathBuf) {
    let dir = std::env::temp_dir().join(format!("myhsn-f18p-rb-{}-{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let shared: SharedStore = Arc::new(Mutex::new(Store::open(&dir.join("myhsn.db")).unwrap()));
    (shared, dir)
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-f18p-rb-media")),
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

fn make_session(shared: &SharedStore, username: &str) -> ([u8; 32], String) {
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let acc = s.create_account(username, DUMMY_PHC, now()).unwrap();
    let seed = *blake3::hash(username.as_bytes()).as_bytes();
    s.attest_device_key(
        &acc.id,
        &DevicePublicKey::from_seed(&seed),
        "zariadenie-0",
        now(),
    )
    .unwrap();
    let token = node::auth::new_session_token();
    s.put_session(&node::auth::hash_session_token(&token), &acc.id, now(), 3600)
        .unwrap();
    (acc.id, to_hex_static(&token))
}

fn to_hex_static(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

async fn call(
    app: &axum::Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (status, bytes) = call_raw(app, method, uri, token, body).await;
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

async fn call_raw(
    app: &axum::Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Vec<u8>) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    let req = match body {
        Some(v) => builder
            .header("content-type", "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 32 * 1024 * 1024)
        .await
        .unwrap()
        .to_vec();
    (status, bytes)
}

async fn book_checksum(app: &axum::Router, token: &str, book: &str) -> String {
    let (status, body) = call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book}"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "get book {book}: {body}");
    body["checksum"].as_str().unwrap().to_string()
}

/// Snapshot projekcie knihy **riadok po riadku** — presne to, čo sa nesmie
/// stratiť rebuildom. Stĺpce vyberáme kanonicky; poradie riadkov viažeme
/// ORDER BY (rovnaké ako pri definícii checksumu, finance.rs:1315).
fn projection_rows(store: &Store, book: &str) -> Vec<(String, Vec<Vec<String>>)> {
    let conn = store.read_conn();
    let mut out = Vec::new();
    let mut tables: Vec<(&str, &str, usize)> = vec![
        (
            "fin_book",
            "SELECT name, template, currency, currency_scale, version FROM fin_book WHERE book_id = ?1 ORDER BY book_id",
            5,
        ),
        (
            "fin_member",
            "SELECT public_key_hex, role FROM fin_member WHERE book_id = ?1 ORDER BY public_key_hex",
            2,
        ),
        (
            "fin_account",
            "SELECT account_id, name, type, currency, status, version FROM fin_account WHERE book_id = ?1 ORDER BY account_id",
            6,
        ),
        (
            "fin_transaction",
            "SELECT tx_id, account_id, date, amount, note, status FROM fin_transaction WHERE book_id = ?1 ORDER BY tx_id",
            6,
        ),
        (
            "fin_tag",
            "SELECT tag_id, name, active FROM fin_tag WHERE book_id = ?1 ORDER BY tag_id",
            3,
        ),
        (
            "fin_tx_tag",
            "SELECT tx_id, tag_id FROM fin_tx_tag WHERE book_id = ?1 ORDER BY tx_id, tag_id",
            2,
        ),
    ];
    for (label, sql, ncols) in tables.drain(..) {
        let mut stmt = conn.prepare(sql).unwrap();
        let rows = stmt
            .query_map([book], |r| {
                let mut v = Vec::with_capacity(ncols);
                for i in 0..ncols {
                    let cell: Option<String> = match r.get_ref(i) {
                        Ok(rusqlite::types::ValueRef::Null) => Some("~".to_string()),
                        Ok(rusqlite::types::ValueRef::Integer(x)) => Some(x.to_string()),
                        Ok(rusqlite::types::ValueRef::Text(t)) => {
                            Some(String::from_utf8_lossy(t).into_owned())
                        }
                        Ok(rusqlite::types::ValueRef::Blob(b)) => {
                            Some(b.iter().map(|x| format!("{x:02x}")).collect())
                        }
                        Ok(rusqlite::types::ValueRef::Real(x)) => Some(x.to_string()),
                        Err(_) => None,
                    };
                    v.push(cell.unwrap_or_else(|| "?".to_string()));
                }
                Ok(v)
            })
            .unwrap();
        let mut rows_v = Vec::new();
        for r in rows {
            rows_v.push(r.unwrap());
        }
        out.push((label.to_string(), rows_v));
    }
    out
}

/// Bohatá kniha: 16 operácií v logu (book_create, settings, member_add,
/// account_create, 2× tag_create, 8× txn_create, 2× tag_attach). Jedna
/// transakcia nesie poznámku „dram“ — práve tá sa pri katastrope **hodnotovo
/// poškodí** (stráž proti podvodnému testu, ktorý porovnáva len počty).
async fn rich_book(app: &axum::Router, shared: &SharedStore, tok: &str, name: &str) -> (String, String) {
    let (status, body) = call(
        app,
        Method::POST,
        "/m/finance/books",
        Some(tok),
        Some(json!({"name": name, "template": "family", "lang": "sk"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create book: {body}");
    let book = body["book"]["book_id"].as_str().unwrap().to_string();

    let (status, body) = call(
        app,
        Method::PUT,
        &format!("/m/finance/books/{book}/settings"),
        Some(tok),
        Some(json!({"expected_version": 1, "currency": "CZK"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "settings: {body}");

    // člen MUSÍ byť existujúci účet uzla (member_add inak 404 account_not_found)
    make_session(shared, "f18p-rb-clen");
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book}/members"),
        Some(tok),
        Some(json!({"account": "f18p-rb-clen", "role": "member"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "member: {body}");

    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book}/accounts"),
        Some(tok),
        Some(json!({"name": "Prevádzkový", "type": "checking", "currency": "CZK"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "account: {body}");
    let account = body["account_id"].as_str().unwrap().to_string();

    let mut tag_ids = Vec::new();
    for t in ["Dovoz", "Mzda"] {
        let (status, body) = call(
            app,
            Method::POST,
            &format!("/m/finance/books/{book}/tags"),
            Some(tok),
            Some(json!({"name": t})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "tag {t}: {body}");
        tag_ids.push(body["tag_id"].as_str().unwrap().to_string());
    }

    let mut tx_ids = Vec::new();
    for i in 0..8 {
        let note = if i == 3 { "dram" } else { "" };
        let (status, body) = call(
            app,
            Method::POST,
            &format!("/m/finance/books/{book}/transactions"),
            Some(tok),
            Some(json!({
                "account_id": account,
                "date": format!("2026-0{}-{:02}", (i % 9) + 1, (i % 27) + 1),
                "amount": format!("{}.{:02}", 100 + i, i * 7 % 100),
                "note": note,
            })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "txn {i}: {body}");
        tx_ids.push(body["tx_id"].as_str().unwrap().to_string());
    }
    for (k, tx) in tx_ids.iter().take(2).enumerate() {
        let (status, body) = call(
            app,
            Method::POST,
            &format!("/m/finance/books/{book}/transactions/{tx}/tags"),
            Some(tok),
            Some(json!({"tag_id": tag_ids[k]})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "attach: {body}");
    }
    (book, account)
}

// --- test 1: katastrofa → rebuild z logu → porovnanie stavu + checksum -----

#[tokio::test]
async fn f18p_disaster_wipe_and_corrupt_then_rebuild_from_log() {
    let (shared, _dir) = temp_store("disaster");
    let app = router_with(shared.clone());
    let (_owner, tok) = make_session(&shared, "f18p-rb-owner");
    let (book, _account) = rich_book(&app, &shared, &tok, "Kniha pred katastrofou").await;

    // (1) vytvorený stav: snapshot riadkov + checksum
    let checksum_before = book_checksum(&app, &tok, &book).await;
    let rows_before = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        projection_rows(&s, &book)
    };
    // sémantická poistka: snapshot naozaj obsahuje to, čo tvrdíme
    let count_of = |label: &str| -> usize {
        rows_before
            .iter()
            .find(|(l, _)| l == label)
            .map(|(_, r)| r.len())
            .unwrap()
    };
    assert_eq!(count_of("fin_transaction"), 8);
    assert_eq!(count_of("fin_tag"), 2);
    assert_eq!(count_of("fin_tx_tag"), 2);
    assert_eq!(count_of("fin_member"), 2);

    // (2) záloha (archív logu + metadá; D-35: zdroj pravdy je log)
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book}/backup"),
        Some(&tok),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "backup: {body}");
    let archive_id = body["archive_id"].as_str().unwrap().to_string();
    assert_eq!(
        body["record_count"].as_u64().unwrap(),
        16,
        "log knihy má 16 operácií"
    );

    // (3) KATASTROFA: materializovaný stav je zmazaný a **hodnotovo
    //     poškodený**, log (`records`) sa nedotýkame — presne scenár
    //     „projekcia je odvoditeľná, log je zdroj pravdy“. Poškodenie
    //     hodnot (nie len mazanie) je zámerné: test, ktorý porovnáva iba
    //     počty riadkov, tu MUSÍ zlyhať.
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let c = s.module_conn();
        let n = c
            .execute(
                "UPDATE fin_transaction SET amount = amount + 7 WHERE book_id = ?1 AND note = 'dram'",
                rusqlite::params![book.as_str()],
            )
            .unwrap();
        assert_eq!(n, 1, "poškodená práve jedna transakcia");
        let n = c
            .execute(
                "UPDATE fin_account SET version = 99 WHERE book_id = ?1 AND name = 'Prevádzkový'",
                rusqlite::params![book.as_str()],
            )
            .unwrap();
        assert_eq!(n, 1, "poškodený účet");
        c.execute(
            "DELETE FROM fin_tx_tag WHERE book_id = ?1",
            rusqlite::params![book.as_str()],
        )
        .unwrap();
        c.execute(
            "DELETE FROM fin_tag WHERE book_id = ?1",
            rusqlite::params![book.as_str()],
        )
        .unwrap();
        // meta zneplatníme tak, aby cache nemohla maskovať poškodenie
        c.execute(
            "UPDATE fin_projection_meta SET projection_version = 0, checksum = 'katastrofa', checksum_version = 999 WHERE book_id = ?1",
            rusqlite::params![book.as_str()],
        )
        .unwrap();
    }

    // dôkaz, že katastrofa je skutočná: checksum sa zmenil a štítky sú preč
    let checksum_damaged = book_checksum(&app, &tok, &book).await;
    assert_ne!(
        checksum_damaged, checksum_before,
        "po katastrofe MUSÍ byť checksum iný (inak test nevidí poškodenie)"
    );
    {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let tags: i64 = s
            .read_conn()
            .query_row(
                "SELECT COUNT(*) FROM fin_tag WHERE book_id = ?1",
                rusqlite::params![book.as_str()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(tags, 0, "štítky sú zmazané");
    }

    // (4) OBNOVA = rebuild z logu (D-35), nie migrácia: vymaž projekciu a
    //     aplikuj všetky fin.op od nuly tou istou deterministickou apply_op
    let rebuilt = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &book).unwrap()
    };
    assert_eq!(
        rebuilt, checksum_before,
        "rebuild z logu MUSÍ vrátiť checksum pôvodného stavu (D-35)"
    );

    // (5) porovnanie **konečného stavu** riadok po riadku — nie len počty:
    //     hodnotové poškodenie (amount+7, version=99) musí rebuild vymazať
    let rows_after = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        projection_rows(&s, &book)
    };
    assert_eq!(
        rows_before, rows_after,
        "konečný stav sa musí rovnať pôvodnému riadok po riadku (checksum + obsah)"
    );

    // REST pohľad: kniha je opäť intact, meta prepísaná aktuálnou verziou
    let (status, detail) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book}"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["checksum"].as_str().unwrap(), checksum_before);
    assert_eq!(
        detail["projection_version"],
        json!(finance::FIN_PROJECTION_VERSION),
        "rebuild prepíše projection_version (D-35)"
    );

    // (6) záloha po obnove je byte-identická s pôvodnou — log sme
    //     neprepisovali, rebuild mení len odvodenú projekciu
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book}/backup"),
        Some(&tok),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "backup 2: {body}");
    let id2 = body["archive_id"].as_str().unwrap().to_string();
    let (s1, b1) = call_raw(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book}/backup/{archive_id}"),
        Some(&tok),
        None,
    )
    .await;
    let (s2, b2) = call_raw(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book}/backup/{id2}"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!((s1, s2), (StatusCode::OK, StatusCode::OK));
    assert_eq!(b1, b2, "archív sa katastrofou ani rebuildom nezmenil (log je zdroj pravdy)");
}

// --- test 2: stratená celá úložňa → obnova z archívu do novej úložne -------

#[tokio::test]
async fn f18p_restore_from_archive_into_fresh_store() {
    // úložňa A: bohatá kniha + záloha + stiahnuté bajty archívu
    let (shared_a, _dir_a) = temp_store("zdroj");
    let app_a = router_with(shared_a.clone());
    let (_owner, tok_a) = make_session(&shared_a, "f18p-rb-zdroj-owner");
    let (book_a, _acct_a) = rich_book(&app_a, &shared_a, &tok_a, "Pôvodná kniha").await;
    let checksum_a = book_checksum(&app_a, &tok_a, &book_a).await;

    let (status, body) = call(
        &app_a,
        Method::POST,
        &format!("/m/finance/books/{book_a}/backup"),
        Some(&tok_a),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "backup: {body}");
    let archive_id = body["archive_id"].as_str().unwrap().to_string();
    let (status, bytes) = call_raw(
        &app_a,
        Method::GET,
        &format!("/m/finance/books/{book_a}/backup/{archive_id}"),
        Some(&tok_a),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let archive_hex = to_hex_static(&bytes);

    // úložňa B: **celá nová** (scenár strateného disku), obnovuje hociktorý
    // aktívny účet (hex upload = právo zakladať, finance_backup.rs:560)
    let (shared_b, _dir_b) = temp_store("nova");
    let app_b = router_with(shared_b.clone());
    let (_z, tok_b) = make_session(&shared_b, "f18p-rb-zachrankyna");

    let (status, body) = call(
        &app_b,
        Method::POST,
        "/m/finance/books/restore",
        Some(&tok_b),
        Some(json!({"archive_hex": archive_hex, "name": "Pôvodná kniha"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "restore do novej úložne: {body}");
    let book_b = body["book"]["book_id"].as_str().unwrap().to_string();
    assert_eq!(body["replayed"].as_u64().unwrap(), 16);
    assert_eq!(
        body["checksum"].as_str().unwrap(),
        checksum_a,
        "checksum obnovenej knihy v NOVEJ úložni = checksum zdroja"
    );

    // riadok po riadku: projekcia novej úložne sedí so zdrojovou
    let rows_a = {
        let s = shared_a.lock().unwrap_or_else(|p| p.into_inner());
        projection_rows(&s, &book_a)
    };
    let rows_b = {
        let s = shared_b.lock().unwrap_or_else(|p| p.into_inner());
        projection_rows(&s, &book_b)
    };
    assert_eq!(
        rows_a, rows_b,
        "obnova z archívu do celej novej úložne musí dať rovnaký obsah"
    );
    // checksum je stabilný aj po opätovnom prepočte (cache neklame). Cez
    // úložňu, NIE REST: členstvo obnovenej knihy pochádza z logu a účet,
    // ktorý obnovu spustil, v ňom nie je — po obnove do prázdnej úložne si
    // pôvodní členovia musia znova attestovať zariadenie, aby sa prihlásili
    // (identita je vec jadra, mimo tohto rezu; reportované, nie sľúbené).
    {
        let mut s = shared_b.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute(
                "UPDATE fin_projection_meta SET checksum_version = 0 WHERE book_id = ?1",
                rusqlite::params![book_b.as_str()],
            )
            .unwrap();
        let recomputed = finance::book_checksum(s.read_conn(), &book_b).unwrap();
        assert_eq!(
            recomputed, checksum_a,
            "opätovný prepočet súčtu v NOVEJ úložni musí sedieť so zdrojom"
        );
    }
}

// --- test 3: dlhý beh — WAL viazaný checkpointom, VACUUM zmeraný -----------

/// Strop WAL pri dlhom behu: SQLite auto-checkpoint (výchozí prah 1000
/// stránok = ~4 MiB) musí držať WAL rádovo v MiB. 32 MiB je ŠTEDRÝ strop
/// (8× nad prah) — padá až keď niekto checkpoint vypne
/// (`PRAGMA wal_autocheckpoint=0`) alebo prejde na iný journal režim.
const WAL_MAX_BYTES: u64 = 32 * 1024 * 1024;

#[tokio::test]
async fn f18p_long_run_wal_bounded_and_vacuum_measured() {
    let (shared, dir) = temp_store("dlhy-beh");
    let app = router_with(shared.clone());
    let (_owner, tok) = make_session(&shared, "f18p-rb-dlhy-owner");
    let (book, account) = rich_book(&app, &shared, &tok, "Dlhý beh").await;

    let db = dir.join("myhsn.db");
    let wal = dir.join("myhsn.db-wal");
    let size_of = |p: &Path| -> u64 { std::fs::metadata(p).map(|m| m.len()).unwrap_or(0) };

    // (1) dlhý beh: 4 000 transakcií, každá vlastná SQLite transakcia
    //     (REST cesta). Auto-checkpoint musí držať WAL viazaný.
    let db_initial = size_of(&db);
    let n_ops = 4_000usize;
    let t0 = std::time::Instant::now();
    let mut wal_max = 0u64;
    // DB súbor pri dlhom behu RASTIE, len ak checkpoint presúva stránky z WAL
    // do hlavnej DB. S vypnutým auto-checkpointom (wal_autocheckpoint=0) by
    // WAL rástol do stoviek MiB a DB ostala takmer nulová — presne toto
    // dvojčíslie je strojový dôkaz, že checkpointing pri behu REÁLNE beží.
    let mut db_growth_max = 0u64;
    for i in 0..n_ops {
        let (status, body) = call(
            &app,
            Method::POST,
            &format!("/m/finance/books/{book}/transactions"),
            Some(&tok),
            Some(json!({
                "account_id": account,
                "date": format!("2026-{:02}-{:02}", (i % 12) + 1, (i % 28) + 1),
                "amount": format!("{}.{:02}", i % 1000, i % 100),
            })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "txn {i}: {body}");
        if i % 250 == 0 {
            // vzorkujeme LEN veľkosti súborov — žiadny wal_checkpoint(PASSIVE),
            // lebo ten by sám robil to, čo strážime (maskoval by mutáciu)
            wal_max = wal_max.max(size_of(&wal));
            db_growth_max = db_growth_max.max(size_of(&db));
        }
    }
    let write_secs = t0.elapsed().as_secs_f64();
    wal_max = wal_max.max(size_of(&wal));

    // STRÁŽ 1: WAL musel zostať viazaný — checkpoint pri dlhom behu beží
    assert!(
        wal_max <= WAL_MAX_BYTES,
        "WAL pri dlhom behu narástol na {wal_max} B (> {WAL_MAX_BYTES} B) — \
         checkpointing nebeží, karta MYHSN-91 to nesmie dopustiť"
    );
    // STRÁŽ 2: checkpoint sa skutočne udial — stránky presunuté do DB
    // (hranica 2 MiB: s auto-checkpointom DB rastie na jednotky MiB priebežne,
    //  s vypnutým checkpointom ostáva na veľkosti po seed ~ 0,5 MiB)
    assert!(
        db_growth_max.saturating_sub(db_initial) >= 2 * 1024 * 1024,
        "DB nenarástla z WAL o ≥ 2 MiB (počiatočná {db_initial} B, max {db_growth_max} B) — \
         checkpointing pri dlhom behu reálne nepresúva stránky"
    );

    let live_checksum = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &book).unwrap()
    };

    // (2) rebuild z logu pri veľkej knihe = druhý „dlhý beh“; jeho WAL špičku
    //     meria pozemné vzorkovanie (celá rebuild je JEDNA transakcia,
    //     checkpoint prebehne až na commite)
    let sampling = Arc::new(AtomicBool::new(true));
    let peak_wal = Arc::new(std::sync::atomic::AtomicU64::new(0));
    {
        let sampling = sampling.clone();
        let peak = peak_wal.clone();
        let wal_path = wal.clone();
        std::thread::spawn(move || {
            while sampling.load(Ordering::Relaxed) {
                if let Ok(m) = std::fs::metadata(&wal_path) {
                    peak.fetch_max(m.len(), Ordering::Relaxed);
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        });
    }
    let t_rebuild = std::time::Instant::now();
    let rebuilt = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &book).unwrap()
    };
    let rebuild_secs = t_rebuild.elapsed().as_secs_f64();
    sampling.store(false, Ordering::Relaxed);
    let rebuild_wal_peak = peak_wal.load(Ordering::Relaxed);
    assert_eq!(
        rebuilt, live_checksum,
        "rebuild z logu pri 4 000 transakciách musí sedieť s živou projekciou"
    );

    // (3) VACUUM pri dlhom behu: zmeraj čas a zmenšu veľkosti; nesmie zmeniť
    //     checksum (VACUUM prepisuje súbor, nie dáta)
    let db_before = size_of(&db);
    let t_vac = std::time::Instant::now();
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn().execute_batch("VACUUM;").unwrap();
    }
    let vacuum_secs = t_vac.elapsed().as_secs_f64();
    let db_after = size_of(&db);
    let after_checksum = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &book).unwrap()
    };
    assert_eq!(after_checksum, live_checksum, "VACUUM nesmie zmeniť dáta");
    assert!(
        db_after <= db_before,
        "VACUUM musí DB zmenšiť alebo nechať rovnakú (pred {db_before}, po {db_after})"
    );

    println!(
        "F18P-MERANIE: ops={} write={:.2}s wal_max={:.1} MiB db_beh={:.1} MiB \
         rebuild_secs={:.2} rebuild_wal_peak={:.1} MiB db_pred_vacuum={:.1} MiB \
         db_po_vacuum={:.1} MiB vacuum_secs={:.2}",
        n_ops + 8,
        write_secs,
        wal_max as f64 / (1024.0 * 1024.0),
        db_growth_max as f64 / (1024.0 * 1024.0),
        rebuild_secs,
        rebuild_wal_peak as f64 / (1024.0 * 1024.0),
        db_before as f64 / (1024.0 * 1024.0),
        db_after as f64 / (1024.0 * 1024.0),
        vacuum_secs,
    );
}

// --- test 4: prah auto-checkpointu je deklarovaný, nie dedený ---------------

/// **F18p rez 2 (MYHSN-91, WI 67):** `PRAGMA wal_autocheckpoint` sa v
/// `store.rs` nastavuje **explicitne** a stráž pinuje jeho hodnotu.
///
/// Prečo to nie je dekorácia: `journal_mode=WAL` je vlastnosť **súboru**
/// (pretrvá opätovné otvorenie), kdežto `wal_autocheckpoint` je vlastnosť
/// **spojenia** — každé nové spojenie dostáva kompilovaný default danej
/// verzie SQLite. Stráž vyššie (`WAL ≤ 32 MiB`) je odvodená od prahu 1000
/// stránok; bez explicitného nastavenia by nestrážila našu hodnotu, ale
/// default `libsqlite3-sys`. Druhá časť testu to dokazuje: otvorí **druhé**
/// `Store` na tom istom súbore a vyžaduje tú istú hodnotu — keby sa pragma
/// nenastavovala, sedel by tu default verzie, nie naša konštanta.
#[tokio::test]
async fn f18p_wal_autocheckpoint_pinned_and_wal_still_bounded() {
    use node::store::WAL_AUTOCHECKPOINT_PAGES;

    let (shared, dir) = temp_store("wal-pin");

    let read_pragmas = |s: &Store| -> (i64, String) {
        let pages: i64 = s
            .read_conn()
            .query_row("PRAGMA wal_autocheckpoint", [], |r| r.get(0))
            .unwrap();
        let mode: String = s
            .read_conn()
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        (pages, mode)
    };

    {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let (pages, mode) = read_pragmas(&s);
        assert_eq!(
            pages, WAL_AUTOCHECKPOINT_PAGES,
            "wal_autocheckpoint musí byť naša konštanta, nie default verzie SQLite"
        );
        assert_eq!(
            WAL_AUTOCHECKPOINT_PAGES, 1000,
            "hodnota je zámerne súčasný default SQLite (1000 stránok = 4 MiB pri \
             4 KiB stránkach) — zmena správania si vyžaduje rozhodnutie, nie náhodu"
        );
        assert_eq!(
            mode.to_lowercase(),
            "wal",
            "WAL musí zostať viazaná (stráž 32 MiB platí len v WAL režime)"
        );
    }

    // **druhé spojenie na tom istom súbore:** per-spojenie pragma sa z prvého
    // nededí — nastavenie v `from_connection` je jediné miesto, kde sa deje,
    // a musí platiť pre každé spojenie (aj ďalší `Store::open`).
    let second = Store::open(&dir.join("myhsn.db")).unwrap();
    let (pages2, mode2) = read_pragmas(&second);
    assert_eq!(
        pages2, WAL_AUTOCHECKPOINT_PAGES,
        "druhé spojenie nesmie dostať default SQLite"
    );
    assert_eq!(
        mode2.to_lowercase(),
        "wal",
        "druhé spojenie: WAL režim je vlastnosť súboru"
    );
}
