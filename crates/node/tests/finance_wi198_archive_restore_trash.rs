#![cfg(feature = "module-finance")]
//! **WI 198 (test-only):** restore archivu knihy s **košovanou kategóriou** —
//! posledná medzera D-125. Export ZAHŔŇA kôš (D-09, overené WI 193 pre
//! prílohy), brána `category_trashed` platí na živej ceste pre
//! `txn_create`/`txn_update` (`accounts.rs`, kód v `REJECT_CODES` → 422).
//! CHÝBAL test, ktorý dokáže, že restore archivu s košovanou kategóriou
//! neskončí v stave, ktorý živá brána odmieta — ani že replay/restore
//! históriu prijíma (#1788).
//!
//! Čo tento súbor uzamyká:
//! - **(1)** export knihy s košovanou kategóriou a jej restore (hex kanál
//!   na cudzí uzol + knižničný kanál `archive_id`/`source_book_id`):
//!   kôš sa zachová AKO kôš (`trashed_on` sedí znak na znak), kategóriu
//!   nikto neobnoví do živého, referencia transakcie zostáva (D-09);
//! - **(2)** #1788: replay tej istej histórie na obnovenej knihe prejde
//!   (`rebuild_projection`) a súčet sa nezmení;
//! - **(3) NÁLEZ (dokumentovaný, NIE opravený):** restore **nepadá** na
//!   `category_trashed`. Skutočné správanie produktu: `restore_book`
//!   replayuje záznamy v `ParseMode::Replay` (`finance_backup.rs`,
//!   WI 162/#1788 — „stráž platí len na živej ceste“), takže obnovu
//!   neprechádza živá brána vôbec. Historická operácia `txn_create`
//!   s kategóriou navyše v logu PREDCHÁDZA `category_trash`, takže by
//!   brána nerozhodovala ani keby platila. Rozdiel oproti zneniu karty
//!   („ak restore dovozuje nové priradenie, musí padnúť na
//!   `category_trashed`“) je teda: **restore nové priradenie nedovozuje**
//!   — je to replay, nie živá cesta. Test 4 meria to, čo z toho platí:
//!   na OBNOVENEJ knihe živá brána **funguje** — nové priradenie
//!   transakcie k obnovenému košu je 422 `category_trashed` (create aj
//!   update). Restore neskončí v stave, ktorý by živá brána na zdrojovej
//!   knihe odmietala, a neskončí ani v stave, kde by brána mlčala.
//!
//! Helpery sú zámerne kópiou `finance_wi193_att_restore_library.rs` /
//! `finance_wi125_category_trash.rs` (testové súbory sa neimportujú).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance;
use node::store::Store;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (kópia vzora z `finance_wi193_att_restore_library.rs`) ---------

/// File-based úložňa: knižnica záloh (`finance_backups/`) je vedľa DB,
/// in-memory úložňa na ňu odpovedá 503 `backup_dir_unavailable`.
fn temp_store(tag: &str) -> (SharedStore, PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "myhsn-wi198-{}-{}",
        tag,
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dočasný adresár úložne");
    (
        Arc::new(Mutex::new(Store::open(&dir.join("myhsn.db")).unwrap())),
        dir,
    )
}

fn router_with(shared: SharedStore, name: &str) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join(format!(
            "myhsn-wi198-{name}-media"
        ))),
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
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 26).await.unwrap();
    let json: Value = if bytes.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(e) => panic!("nie JSON pre {method} {path} (status {status}): {e}"),
        }
    };
    (status, json)
}

/// Založ knihu RESTom; vráti `(book_id, owner_id, token)`.
async fn book(app: &axum::Router, shared: &SharedStore, name: &str) -> (String, [u8; 32], String) {
    let seed = seed_for(&format!("owner-{name}"));
    let (owner_id, token) = make_session(shared, &format!("owner-{name}"), &[&seed]);
    let (status, resp) = call(
        app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        Some(json!({"name": name, "template": "empty"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha: {resp}");
    (
        resp["book"]["book_id"].as_str().unwrap().to_string(),
        owner_id,
        token,
    )
}

/// Vytvor kategóriu RESTom a vráti jej `category_id` (vzor `finance_wi125`).
async fn make_category(app: &axum::Router, token: &str, book_id: &str, name: &str) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/categories"),
        Some(token),
        Some(json!({"name": name, "kind": "expense"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kategoria {name}: {resp}");
    resp["category_id"].as_str().unwrap().to_string()
}

/// Vytvor transakciu s kategóriou; vráti `(account_id, tx_id)`.
async fn make_txn(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    acc: &str,
    date: &str,
    amount: &str,
    category_id: &str,
) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(token),
        Some(json!({"account_id": acc, "date": date, "amount": amount, "category_id": category_id})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "transakcia {amount}: {resp}");
    resp["tx_id"].as_str().unwrap().to_string()
}

/// `DELETE …/categories/{c}?on=…` — deň koša je query parameter (WI 125).
async fn trash(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    cat: &str,
    on: &str,
) -> (StatusCode, Value) {
    call(
        app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/categories/{cat}?on={on}"),
        Some(token),
        None,
    )
    .await
}

/// Založ knihu s účtom, živou kategóriou a KOŠOVANOU kategóriou (s transakciou
/// pripnutou SKÔR, než prišla do koša — jediná sekvencia, ktorú živá brána
/// D-125 vôbec pripúšťa). Vráti `(book_id, token, acc, tx_ziva, tx_kos,
/// cat_ziva, cat_kos)`.
async fn book_with_trashed_category(
    app: &axum::Router,
    shared: &SharedStore,
    name: &str,
    trash_day: &str,
) -> (String, String, String, String, String, String, String) {
    let (book_id, _o, token) = book(app, shared, name).await;
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(&token),
        Some(json!({"name": "Účet", "type": "checking", "currency": "EUR"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "ucet: {body}");
    let acc = body["account_id"].as_str().unwrap().to_string();
    let cat_ziva = make_category(app, &token, &book_id, "Doprava").await;
    let cat_kos = make_category(app, &token, &book_id, "Energie").await;
    let tx_ziva = make_txn(app, &token, &book_id, &acc, "2026-05-01", "10.00", &cat_ziva).await;
    let tx_kos = make_txn(app, &token, &book_id, &acc, "2026-05-02", "20.00", &cat_kos).await;
    let (status, body) = trash(app, &token, &book_id, &cat_kos, trash_day).await;
    assert_eq!(status, StatusCode::OK, "kos: {body}");
    (book_id, token, acc, tx_ziva, tx_kos, cat_ziva, cat_kos)
}

// --- archív (finbak) ----------------------------------------------------------

const MAGIC_PLAIN: &[u8] = b"MYHSN-FINBAK-1P\n";

/// `POST …/backup` + `GET …/backup/{id}`; vráti `(archive_id, bajty archívu)`.
async fn backup_bytes(app: &axum::Router, token: &str, book_id: &str) -> (String, Vec<u8>) {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/backup"),
        Some(token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "backup: {resp}");
    let archive_id = resp["archive_id"].as_str().unwrap().to_string();
    let req = Request::builder()
        .method(Method::GET)
        .uri(format!(
            "/m/finance/books/{book_id}/backup/{archive_id}"
        ))
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "download archívu");
    (archive_id, axum::body::to_bytes(resp.into_body(), 1 << 26).await.unwrap().to_vec())
}

/// Cesta knižnice: `<data_dir>/finance_backups/<book_id>/<archive_id>.finbak`
/// (rovnaká adresa, akú počíta `backup_root` + `archive_path`).
fn library_file(dir: &std::path::Path, book_id: &str, archive_id: &str) -> PathBuf {
    dir.join("finance_backups")
        .join(book_id)
        .join(format!("{archive_id}.finbak"))
}

/// `POST /m/finance/books/restore` hex kanálom; vráti odpoveď (201).
async fn restore_hex(app: &axum::Router, token: &str, hex: &str, name: &str) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        "/m/finance/books/restore",
        Some(token),
        Some(json!({"archive_hex": hex, "name": name})),
    )
    .await
}

/// `POST /m/finance/books/restore` knižničným kanálom (`archive_id` +
/// `source_book_id`).
async fn restore_library(
    app: &axum::Router,
    token: &str,
    archive_id: &str,
    source_book: &str,
    name: &str,
) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        "/m/finance/books/restore",
        Some(token),
        Some(json!({"archive_id": archive_id, "source_book_id": source_book, "name": name})),
    )
    .await
}

// --- projekcia (pravda je stĺpec, nie API — vzor WI 125) ---------------------

/// `trashed_on` kategórie v projekcii danej knihy; `None` = živá.
fn cat_trashed_on(shared: &SharedStore, book_id: &str, cat: &str) -> Option<String> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(
            "SELECT trashed_on FROM fin_category WHERE book_id = ?1 AND category_id = ?2",
            rusqlite::params![book_id, cat],
            |r| r.get::<_, Option<String>>(0),
        )
        .unwrap()
}

/// Počet kategórií s daným menom, ktoré ŽIVÉ (trashed_on IS NULL) — svedectvo,
/// že restore kategóriu „neobnovil do živého“ (žiadny duplikát bez koša).
fn live_count_by_name(shared: &SharedStore, book_id: &str, name: &str) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(
            "SELECT COUNT(*) FROM fin_category \
             WHERE book_id = ?1 AND name = ?2 AND trashed_on IS NULL",
            rusqlite::params![book_id, name],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
}

/// `category_id` transakcie v projekcii danej knihy.
fn txn_category(shared: &SharedStore, book_id: &str, tx: &str) -> Option<String> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(
            "SELECT category_id FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
            rusqlite::params![book_id, tx],
            |r| r.get::<_, Option<String>>(0),
        )
        .unwrap()
}

/// `version` transakcie v projekcii — `expected_version` pre `txn_update`
/// čítame z projekcie, nie hádame (aj replay musí mať odvoditeľný verziu).
fn txn_version(shared: &SharedStore, book_id: &str, tx: &str) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(
            "SELECT version FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
            rusqlite::params![book_id, tx],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
}

// --- testy --------------------------------------------------------------------

/// **(1a) Hex kanál na cudzí uzol:** export knihy s košovanou kategóriou
/// ZAHŔŇA operáciu `category_trash` (D-09 — archív nesmie kôš vynechať) a
/// restore na uzle B zachová kôš AKO kôš: `trashed_on` sedí znak na znak,
/// živá kategória zostáva živá, referencia transakcie na košovanú kategóriu
/// zostáva (D-09) a kategóriu nikto neobnoví do živého (žiadny živý duplikát
/// mena).
#[tokio::test]
async fn wi198_export_zahrna_kos_a_hex_restore_zachava_trashed_on() {
    let trash_day = "2026-05-05";
    let (shared_a, _dir_a) = temp_store("hexrt-a");
    let app_a = router_with(shared_a.clone(), "hexrt-a");
    let (book_a, token_a, _acc, tx_ziva, tx_kos, cat_ziva, cat_kos) =
        book_with_trashed_category(&app_a, &shared_a, "Zdrojova hexrt", trash_day).await;

    let (archive_id, bytes) = backup_bytes(&app_a, &token_a, &book_a).await;
    assert!(bytes.starts_with(MAGIC_PLAIN), "magic MYHSN-FINBAK-1P");
    let v: Value = serde_json::from_slice(&bytes[MAGIC_PLAIN.len()..]).expect("archív je JSON");

    // export zahŕňa kôš: v záznamoch logu MUSÍ byť operácia `category_trash`
    let records = v["records"].as_array().unwrap().clone();
    assert_eq!(v["record_count"].as_u64(), Some(records.len() as u64));
    let has_trash_op = records.iter().any(|r| {
        let raw = myhsn_core::record::from_hex(r["record_hex"].as_str().unwrap()).unwrap();
        raw.windows(b"category_trash".len()).any(|w| w == b"category_trash")
    });
    assert!(has_trash_op, "archív MUSÍ niesť operáciu category_trash (D-36: export zahŕňa kôš)");

    // uzol B: hex restore → kôš sa zachová ako kôš
    let (shared_b, _dir_b) = temp_store("hexrt-b");
    let app_b = router_with(shared_b.clone(), "hexrt-b");
    let (_o2, token_b) = make_session(&shared_b, "obnovitel-hexrt", &[&seed_for("obnovitel-hexrt")]);
    let (status, resp) = restore_hex(&app_b, &token_b, &to_hex(&bytes), "Obnova hexrt").await;
    assert_eq!(status, StatusCode::CREATED, "hex restore: {resp}");
    // **Nález (doslovné správanie, nie chyba):** hex kanál v `archive_id`
    // NEECHOÁ source `archive_id` z exportu — hex upload nenesie id, audit
    // referencia je BLAKE3 nad uploadnutými bajtami (`finance_backup.rs`,
    // vetva `archive_hex`). Knižničný kanál (test 2) echoáva id.
    let aref = resp["archive_id"].as_str().unwrap_or_default().to_string();
    assert_eq!(aref, blake3::hash(&bytes).to_hex().to_string(), "hex kanál: archive_id = BLAKE3 nad bajtmi archívu");
    assert_ne!(aref, archive_id, "hex kanál nevracia source archive_id — referencia je obsahový hash");
    assert_eq!(resp["source_book_id"].as_str(), Some(book_a.as_str()), "zdroj knihy číta z manifestu archívu");
    let new_book = resp["book"]["book_id"].as_str().unwrap().to_string();

    assert_eq!(
        cat_trashed_on(&shared_b, &new_book, &cat_kos).as_deref(),
        Some(trash_day),
        "kôš sa zachová AKO kôš — trashed_on sedí"
    );
    assert_eq!(cat_trashed_on(&shared_b, &new_book, &cat_ziva), None, "živá kategória zostáva živá");
    assert_eq!(live_count_by_name(&shared_b, &new_book, "Energie"), 0, "nikto neobnovil košovanú kategóriu do živého");
    assert_eq!(txn_category(&shared_b, &new_book, &tx_kos).as_deref(), Some(cat_kos.as_str()), "referencia transakcie na kôš zostáva (D-36)");
    assert_eq!(txn_category(&shared_b, &new_book, &tx_ziva).as_deref(), Some(cat_ziva.as_str()));
}

/// **(1b) Knižničný kanál (`archive_id` + `source_book_id`):** export odloží
/// archív do knižnice `<dir>/finance_backups/<book>/<archive>.finbak` a
/// obnova na domovskom uzli vytvorí NOVÚ knihu, v ktorej `trashed_on` sedí,
/// živá kategória nie je košovaná a zdrojová kniha sa restorem NEZMENÍ
/// (jej kôš ostáva, nežije v nej duplikát).
#[tokio::test]
async fn wi198_kniznicna_obnova_archivu_s_kosovanou_kategoriou_zachava_kos() {
    let trash_day = "2026-06-06";
    let (shared, dir) = temp_store("librt");
    let app = router_with(shared.clone(), "librt");
    let (book_a, token, _acc, tx_ziva, tx_kos, cat_ziva, cat_kos) =
        book_with_trashed_category(&app, &shared, "Zdrojova librt", trash_day).await;

    let (archive_id, bytes) = backup_bytes(&app, &token, &book_a).await;
    let file = library_file(&dir, &book_a, &archive_id);
    assert!(file.is_file(), "export píše archív do knižnice pod zdrojovou knihou");
    assert_eq!(std::fs::read(&file).unwrap(), bytes, "knižný súbor = stiahnuté bajty");

    let (status, resp) = restore_library(&app, &token, &archive_id, &book_a, "Obnova librt").await;
    assert_eq!(status, StatusCode::CREATED, "knižničný restore: {resp}");
    assert_eq!(resp["source_book_id"].as_str(), Some(book_a.as_str()));
    let new_book = resp["book"]["book_id"].as_str().unwrap().to_string();
    assert_ne!(new_book, book_a, "restore vytvára NOVÚ knihu (D-35)");

    assert_eq!(
        cat_trashed_on(&shared, &new_book, &cat_kos).as_deref(),
        Some(trash_day),
        "knižničná obnova zachová trashed_on"
    );
    assert_eq!(cat_trashed_on(&shared, &new_book, &cat_ziva), None);
    assert_eq!(live_count_by_name(&shared, &new_book, "Energie"), 0, "žiadny živý duplikát košovanej kategórie");
    assert_eq!(txn_category(&shared, &new_book, &tx_kos).as_deref(), Some(cat_kos.as_str()));

    // zdrojová kniha sa nesmie zmeniť: kôš ostáva, žiadny živý duplikát
    assert_eq!(cat_trashed_on(&shared, &book_a, &cat_kos).as_deref(), Some(trash_day), "zdrojový kôš restore nepoškodí");
    assert_eq!(live_count_by_name(&shared, &book_a, "Energie"), 0);
    assert_eq!(txn_category(&shared, &book_a, &tx_ziva).as_deref(), Some(cat_ziva.as_str()));
}

/// **(2) #1788 — restore nesmie porušiť replay:** na ObNOVENEJ knihe (cudzí
/// uzol, log vznikol replayom archívu) MUSÍ `rebuild_projection` — replay
/// tej istej histórie od nuly, `apply_op` bez brány — prejsť a vrátiť ten
/// istý súčet; transakcia nesmie prísť o kategóriu a kôš musí ostať v
/// projekcii.
#[tokio::test]
async fn wi198_replay_teja_istej_histrie_na_obnovenej_knihe_prejde() {
    let trash_day = "2026-07-07";
    let (shared_a, _dir_a) = temp_store("replay-a");
    let app_a = router_with(shared_a.clone(), "replay-a");
    let (book_a, token_a, _acc, _tx_ziva, tx_kos, _cat_ziva, cat_kos) =
        book_with_trashed_category(&app_a, &shared_a, "Zdrojova replay", trash_day).await;
    let (_archive_id, bytes) = backup_bytes(&app_a, &token_a, &book_a).await;

    let (shared_b, _dir_b) = temp_store("replay-b");
    let app_b = router_with(shared_b.clone(), "replay-b");
    let (_o2, token_b) = make_session(&shared_b, "obnovitel-replay", &[&seed_for("obnovitel-replay")]);
    let (status, resp) = restore_hex(&app_b, &token_b, &to_hex(&bytes), "Obnova replay").await;
    assert_eq!(status, StatusCode::CREATED, "restore: {resp}");
    let new_book = resp["book"]["book_id"].as_str().unwrap().to_string();

    let pred = {
        let s = shared_b.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &new_book).unwrap()
    };
    {
        let mut s = shared_b.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &new_book)
            .expect("replay tej istej histórie MUSÍ prejsť (#1788)");
    }
    let po = {
        let s = shared_b.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &new_book).unwrap()
    };
    assert_eq!(pred, po, "rebuild obnovenej knihy musí dať ten istý súčet vrátane koša");
    assert_eq!(
        cat_trashed_on(&shared_b, &new_book, &cat_kos).as_deref(),
        Some(trash_day),
        "po rebuildu MUSÍ byť kôš stále v projekcii"
    );
    assert_eq!(txn_category(&shared_b, &new_book, &tx_kos).as_deref(), Some(cat_kos.as_str()), "replay nesmie transakciu pripraviť o kategóriu");
}

/// **(3/4) Živá brána na obnovenej knihe + doslovný nález k bodu (3):**
/// NÁLEZ (nie oprava): restore **nepadá** na `category_trashed` —
/// `restore_book` replayuje v `ParseMode::Replay` (WI 162/#1788: „stráž
/// platí len na živej ceste“) a historická `txn_create` predchádza
/// `category_trash`, takže nové priradenie restore nedovozuje. Test meria
/// SKUTOČNÉ správanie: (a) restore tej istej histórie je 201 (nie 422),
/// (b) na obnovenej knihe živá brána **funguje** — `txn_create` aj
/// `txn_update` k obnovenému košu sú 422 `category_trashed`, (c) `null`
/// (odopriatie) prejde — koš nie je klietka ani po obnove.
#[tokio::test]
async fn wi198_ziva_brana_na_obnovenej_knihe_422_category_trashed_a_restore_nie_je_ziva_cesta() {
    let trash_day = "2026-08-08";
    let (shared, dir) = temp_store("gate");
    let app = router_with(shared.clone(), "gate");
    let (book_a, token, acc, _tx_ziva, tx_kos, _cat_ziva, cat_kos) =
        book_with_trashed_category(&app, &shared, "Zdrojova gate", trash_day).await;
    let (_archive_id, bytes) = backup_bytes(&app, &token, &book_a).await;
    assert!(library_file(&dir, &book_a, &_archive_id).is_file());

    // (a) SKUTOČNÉ správanie: restore histórie s košovanou kategóriou je
    //     201 CREATED — NIE 422 `category_trashed`. Restore je replay
    //     (`ParseMode::Replay`), nie živá cesta; brána sa naň nevzťahuje
    //     (#1788). Rozdiel oproti karte: restore nové priradenie
    //     transakcie na košovanú kategóriu **nedovozuje**.
    let (status, resp) = restore_hex(&app, &token, &to_hex(&bytes), "Obnova gate").await;
    assert_eq!(status, StatusCode::CREATED, "restore histórie s košom prechádza (replay, #1788): {resp}");
    let new_book = resp["book"]["book_id"].as_str().unwrap().to_string();

    // (b) živá brána na OBNOVENEJ knihe: nové priradenie k obnovenému košu
    //     MUSÍ padnúť na 422 `category_trashed` — restore neskončí v stave,
    //     kde by brána mlčala (kôš sa zachoval ako kôš, brána to vidí)
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{new_book}/transactions"),
        Some(&token),
        Some(json!({"account_id": acc, "date": "2026-08-09", "amount": "5.00", "category_id": cat_kos})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "nové priradenie k obnovenému košu: {body}");
    assert_eq!(body["code"].as_str(), Some("category_trashed"), "{body}");

    let v_tx = txn_version(&shared, &new_book, &tx_kos);
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{new_book}/transactions/{tx_kos}"),
        Some(&token),
        Some(json!({"category_id": cat_kos, "expected_version": v_tx})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "txn_update na obnovený kôš: {body}");
    assert_eq!(body["code"].as_str(), Some("category_trashed"), "{body}");

    // (c) `null` = odopriatie MUSÍ prejsť aj na obnovenej knihe (D-125:
    //     koš nie je klietka) — a referencia potom zmizne
    let v_tx = txn_version(&shared, &new_book, &tx_kos);
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{new_book}/transactions/{tx_kos}"),
        Some(&token),
        Some(json!({"category_id": null, "expected_version": v_tx})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "odopriatie kategórie na obnovenej knihe: {body}");
    assert_eq!(txn_category(&shared, &new_book, &tx_kos), None, "odopriatie sa premietne");
}
