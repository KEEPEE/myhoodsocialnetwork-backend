#![cfg(feature = "module-finance")]
//! **WI 193 (test-only):** knižničný kanál obnovy príloh — `archive_id` +
//! `source_book_id` (routa `POST /m/finance/books/{b}/attachments/restore`).
//! Všetky testy `finance_wi101_att_backup.rs` idú cez `archive_hex`; táto
//! sestra uzamknúva vetvu, ktorú hex kanál netestuje.
//!
//! **Nález (dokumentovaný testom 1, nie opravený):** karta predpokladala
//! happy-path knižničnej obnovy **na cudzom uzle**. Skutočnosť je iná a je
//! zámerná (hlavička modulu `finance_att_backup`, B1 vzor F18p): knižničný
//! kanál viaže čítanie archívu na práva **zdrojovej knihy toho uzla, kde
//! restore beží**. Na cudzom uzli (b) neexistuje pôvodná zdrojová kniha
//! (404 `book_not_found`) a (c) ani obnovenej knihe nepatrí lokálny účet —
//! jej členstvo prichádza z replayaného logu s cudzimi `Account id`
//! (`create_account` = `random_32`, cross-node sa nikdy nezhodnú). Kto na B
//! nie je člen, ten nemá ani `attachments_restore_archive` → 404. Knižničný
//! kanál je preto **uzlovo-lokálny** a cross-node story je hex kanál (krytý
//! `finance_wi101_att_backup.rs`). Test 1 dokumentuje oba 404 stavy a
//! nasleduje skutočný happy-path kanála: obnovu stratených blobov na uzle,
//! ktorý knihu vlastní (samoliečba D-33: riadok sedí, súbor chýba → blob sa
//! dopíše pod pôvodné `media_id`).
//!
//! Ďalšie uzamknuté závery review:
//! - **403 `not_manager`** keď volajúci nemá `attachments_restore_archive`
//!   na zdrojovej knihe (member/reader), **404** pre nečlena, **200** pre
//!   manažéra — matica rolí D-35 (test 2),
//! - **mutovaný blob priamo v súbore knižnice:** blake3 checksum pokrýva LEN
//!   adresačnú tabuľku (`media_id ‖ sha256 ‖ mime`), nie `data_hex` —
//!   mutácia dáta padne až na per-entry `integrity_mismatch`, odmietnutý je
//!   LEN daný blob, HTTP 200, na disku ostáva originál (test 3),
//! - **`missing_attachments` je presný zoznam** (attachment_id, tx_id,
//!   media_id, name, size, reason) aj v vetve `blob_file_missing`, ktorú
//!   hex testy na cudzom uzli nedosiahnu (tam je `not_in_archive`) (test 4),
//! - **export ZAHŔŇA kôš (D-09)** a obnova zachováva `media_id` (žiadny
//!   remap), `class = 3`, `expires_at = i64::MAX` (D-33) — merané na fresh
//!   vložkách na cudzom uzli cez hex prenesený knižničný súbor (test 5).
//!
//! Helpery sú zámerne kópiou `finance_wi101_att_backup.rs` (rovnaký vzor
//! ako tam — testové súbory sa neimportujú).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::store::Store;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (kópia vzora z `finance_wi101_att_backup.rs`) -------------------

fn media_dir(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("myhsn-wi193-{name}-media"))
}

/// File-based úložňa: knižnica archívov príloh (`finance_att_backups/`) je
/// vedľa DB, in-memory úložňa na ňu odpovedá 503 `backup_dir_unavailable`.
fn temp_store(tag: &str) -> (SharedStore, PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "myhsn-wi193-{}-{}",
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

/// `POST /media` — surové bajty (media vrstva, D-24); vráti `media_id`.
async fn post_media(app: &axum::Router, token: &str, payload: &[u8]) -> String {
    let req = Request::builder()
        .method(Method::POST)
        .uri("/media")
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/octet-stream")
        .body(Body::from(payload.to_vec()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED, "upload media");
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    v["id"].as_str().unwrap().to_string()
}

/// `GET /media/{id}` — surové bajty; `None` = nie je 200 (blob nie je).
async fn get_media(app: &axum::Router, token: &str, media_id: &str) -> Option<Vec<u8>> {
    let req = Request::builder()
        .method(Method::GET)
        .uri(format!("/media/{media_id}"))
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    if resp.status() != StatusCode::OK {
        return None;
    }
    Some(axum::body::to_bytes(resp.into_body(), 1 << 26).await.unwrap().to_vec())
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

/// Účet + transakcia; vráti `tx_id`.
async fn make_txn(app: &axum::Router, token: &str, book_id: &str, acc: &str) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(token),
        Some(json!({"name": format!("ucet-{acc}"), "type": "checking", "currency": "EUR"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "ucet: {body}");
    let account_id = body["account_id"].as_str().unwrap().to_string();
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(token),
        Some(json!({"account_id": account_id, "date": "2026-02-01", "amount": "10.00"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "transakcia: {body}");
    body["tx_id"].as_str().unwrap().to_string()
}

/// Nahrá blob a nadviaže ho na transakciu; vráti `(media_id, attachment_id)`.
async fn upload_and_attach(
    app: &axum::Router,
    shared: &SharedStore,
    token: &str,
    book_id: &str,
    tx_id: &str,
    bytes: &[u8],
    name: &str,
) -> (String, String) {
    let media_id = post_media(app, token, bytes).await;
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions/{tx_id}/attachments"),
        Some(token),
        Some(json!({"media_id": media_id, "name": name, "mime": "application/pdf"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "attachment_add {name}: {body}");
    let attachment_id = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.read_conn()
            .query_row(
                "SELECT attachment_id FROM fin_attachment WHERE media_id = ?1",
                rusqlite::params![media_id],
                |r| r.get::<_, String>(0),
            )
            .unwrap()
    };
    (media_id, attachment_id)
}

// --- knižnica archívov príloh (predmet testu) --------------------------------

const MAGIC: &[u8] = b"MYHSN-FINATT-1P\n";

/// Cesta knižnice: `<data_dir>/finance_att_backups/<book_id>/<archive_id>.finatt`
/// (rovnaká adresa, akú počíta `att_backup_root` + `att_archive_path`).
fn library_file(dir: &Path, book_id: &str, archive_id: &str) -> PathBuf {
    dir.join("finance_att_backups")
        .join(book_id)
        .join(format!("{archive_id}.finatt"))
}

/// Prenes archív do knižnice uzla pod knihu `book_id` (simulácia: adresár
/// knižnice putoval medzi uzlami / archív bol zaregistrovaný lokálne).
fn install_in_library(dir: &Path, book_id: &str, archive_id: &str, bytes: &[u8]) {
    let d = dir.join("finance_att_backups").join(book_id);
    std::fs::create_dir_all(&d).expect("adresár knižnice");
    std::fs::write(d.join(format!("{archive_id}.finatt")), bytes).expect("archív v knižnici");
}

/// Export + stiahnutie archívu; vráti `(archive_id, parsovaný archív)`.
async fn export_attachments(app: &axum::Router, token: &str, book_id: &str) -> (String, Value) {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/attachments/backup"),
        Some(token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "export priloh: {resp}");
    let archive_id = resp["archive_id"].as_str().unwrap().to_string();
    let req = Request::builder()
        .method(Method::GET)
        .uri(format!(
            "/m/finance/books/{book_id}/attachments/backup/{archive_id}"
        ))
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "download archívu");
    let raw = axum::body::to_bytes(resp.into_body(), 1 << 26).await.unwrap();
    assert!(raw.starts_with(MAGIC), "magic MYHSN-FINATT-1P");
    let v: Value = serde_json::from_slice(&raw[MAGIC.len()..]).expect("archív je JSON");
    (archive_id, v)
}

/// finbak záloha knihy + stiahnutie → hex (pre restore na cudzom uzli).
async fn finbak_hex(app: &axum::Router, token: &str, book_id: &str) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/backup"),
        Some(token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "finbak: {resp}");
    let req = Request::builder()
        .method(Method::GET)
        .uri(format!(
            "/m/finance/books/{book_id}/backup/{}",
            resp["archive_id"].as_str().unwrap()
        ))
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "download finbak");
    to_hex(&axum::body::to_bytes(resp.into_body(), 1 << 26).await.unwrap())
}

/// Obnov knihu z finbak hex na uzol `b_app`; vráti id novej knihy.
async fn restore_book_hex(b_app: &axum::Router, token: &str, hex: &str) -> String {
    let (status, resp) = call(
        b_app,
        Method::POST,
        "/m/finance/books/restore",
        Some(token),
        Some(json!({"archive_hex": hex, "name": "Obnova"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "obnova knihy: {resp}");
    resp["book"]["book_id"].as_str().unwrap().to_string()
}

/// `POST …/attachments/restore` cez knižnicu (`archive_id` + `source_book_id`).
async fn restore_from_library(
    app: &axum::Router,
    token: &str,
    target_book: &str,
    archive_id: &str,
    source_book: &str,
) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        &format!("/m/finance/books/{target_book}/attachments/restore"),
        Some(token),
        Some(json!({"archive_id": archive_id, "source_book_id": source_book})),
    )
    .await
}

/// `POST …/attachments/restore` hex kanálom — pre WI 193 ním prenášame
/// BAJTY knižničného súboru (cross-node presun artefaktu knižnice).
async fn restore_from_hex(
    app: &axum::Router,
    token: &str,
    target_book: &str,
    archive_hex: &str,
) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        &format!("/m/finance/books/{target_book}/attachments/restore"),
        Some(token),
        Some(json!({"archive_hex": archive_hex})),
    )
    .await
}

/// Riadok `media` (class, expires_at) pod media id; `None` = riadok nie je.
fn media_row_flags(shared: &SharedStore, media_id: &str) -> Option<(i64, i64)> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(
            "SELECT class, expires_at FROM media WHERE id = ?1",
            rusqlite::params![media_id],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )
        .ok()
}

// --- testy --------------------------------------------------------------------

/// **(1) Knižničný kanál je uzlovo-lokálny — dokumentovaný skutočný stav.**
/// Na cudzom uzli B: (a) archív pod pôvodným `source_book_id` → 404
/// `book_not_found` (zdrojová kniha na B neexistuje) a (b) archív
/// zaregistrovaný pod obnovenej knihe → tiež 404 `book_not_found`, lebo
/// členstvo obnovenej knihy prichádza z replayaného logu (cudzie
/// `Account id`, `create_account` = `random_32`) a lokálny obnoviteľ nie je
/// jej člen → nemôže mať `attachments_restore_archive`. Ani v jednom
/// prípade sa nesmie vložiť jediný blob. Skutočný happy-path kanála je na
/// uzle, ktorý knihu vlastní: po strate blobov na disku samoliečba D-33
/// dopíše súbory pod pôvodné `media_id` (`already_present`, žiadny
/// duplikát, bloby opäť slúžia).
#[tokio::test]
async fn wi193_kniznicna_obnova_na_cudzom_uzle_404_a_lokalna_samoliecba_cez_kniznicu() {
    // uzol A: kniha + 2 prílohy → export odloží archív do knižnice pod book_a
    let (shared_a, dir_a) = temp_store("librt-a");
    let app_a = router_with(shared_a.clone(), "librt-a");
    let (book_a, _o, token_a) = book(&app_a, &shared_a, "Kniznicna A").await;
    let tx = make_txn(&app_a, &token_a, &book_a, "A").await;
    let blob_a = b"myhsn-wi193-librt-alfa-0011".to_vec();
    let blob_b = b"myhsn-wi193-librt-beta-2233".to_vec();
    let (media_a, _att_a) = upload_and_attach(&app_a, &shared_a, &token_a, &book_a, &tx, &blob_a, "alfa.pdf").await;
    let (media_b, _att_b) = upload_and_attach(&app_a, &shared_a, &token_a, &book_a, &tx, &blob_b, "beta.pdf").await;
    let finbak = finbak_hex(&app_a, &token_a, &book_a).await;
    let (archive_id, _archive) = export_attachments(&app_a, &token_a, &book_a).await;

    // export MUSÍ odložiť archív do knižnice: <dir>/finance_att_backups/<book>/<archive>.finatt
    let src_file = library_file(&dir_a, &book_a, &archive_id);
    assert!(src_file.is_file(), "export píše archív do knižnice pod zdrojovou knihou");
    let raw = std::fs::read(&src_file).expect("archív v knižnici");
    assert!(raw.starts_with(MAGIC), "knižničný súbor má magic obálku");

    // uzol B: obnova knihy z finbak (projekcia odkazuje na media id z A)
    let (shared_b, dir_b) = temp_store("librt-b");
    let app_b = router_with(shared_b.clone(), "librt-b");
    let (_o2, token_b) = make_session(&shared_b, "obnovitel-librt", &[&seed_for("obnovitel-librt")]);
    let new_book = restore_book_hex(&app_b, &token_b, &finbak).await;

    // (a) archív pod PÔVODNÝM source_book_id: book_a na B neexistuje →
    //     404 `book_not_found` (stráž zdrojovej knihy je uzlovo-lokálna)
    install_in_library(&dir_b, &book_a, &archive_id, &raw);
    let (status, resp) = restore_from_library(&app_b, &token_b, &new_book, &archive_id, &book_a).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "knižnica viaže práva na zdrojovú knihu DANÉHO uzla: {resp}");
    assert_eq!(resp["code"].as_str(), Some("book_not_found"));

    // (b) archív pod obnovenej knihe: volajúci nie je jej člen (členstvo =
    //     replay logu s cudzimi id) → opäť 404 `book_not_found`; na B ani
    //     jeden blob nesmie byť vložený — cross-node story je HEX kanál
    install_in_library(&dir_b, &new_book, &archive_id, &raw);
    let (status, resp) = restore_from_library(&app_b, &token_b, &new_book, &archive_id, &new_book).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "obnovenej knihe nepatrí lokálny účet B: {resp}");
    assert_eq!(resp["code"].as_str(), Some("book_not_found"));
    let n_media = {
        let s = shared_b.lock().unwrap_or_else(|p| p.into_inner());
        s.read_conn()
            .query_row("SELECT COUNT(*) FROM media", rusqlite::params![], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    assert_eq!(n_media, 0, "404 padá PRED čítaním archívu — žiadny blob nevložený");

    // (c) skutočný happy-path kanála: uzol A stratil bloby na disku (riadky
    //     `media` ostali) → knižničná obnova pod source_book_id=book_a ich
    //     samoliečbou D-33 dopíše pod pôvodné media_id
    std::fs::remove_file(media_dir("librt-a").join(format!("{media_a}.bin"))).expect("zmaz blobu alfa");
    std::fs::remove_file(media_dir("librt-a").join(format!("{media_b}.bin"))).expect("zmaz blobu beta");
    let (status, resp) = restore_from_library(&app_a, &token_a, &book_a, &archive_id, &book_a).await;
    assert_eq!(status, StatusCode::OK, "knižničná obnova na domovskom uzli: {resp}");
    assert_eq!(resp["archive_id"].as_str(), Some(archive_id.as_str()), "auditová referencia = archive_id");
    assert_eq!(resp["source_book_id"].as_str(), Some(book_a.as_str()));
    assert_eq!(resp["entry_count"].as_u64(), Some(2));
    assert_eq!(resp["restored"].as_u64(), Some(0), "riadky media existujú → nie fresh vložka");
    assert_eq!(resp["already_present"].as_u64(), Some(2), "samoliečba: riadok sedí, súbor sa doplní");
    assert_eq!(resp["rejected"].as_array().map(Vec::len), Some(0));
    assert_eq!(resp["missing_attachments"]["items"].as_array().map(Vec::len), Some(0));
    for (id, bytes) in [(&media_a, &blob_a), (&media_b, &blob_b)] {
        let got = get_media(&app_a, &token_a, id).await.expect("blob opäť slúži");
        assert_eq!(got, *bytes, "obsah blobu {id} sedí s originálom");
    }
}

/// **(2) Práva na ZDROJOVEJ knihe** (akcia `attachments_restore_archive`,
/// matica D-35): člen aj čitateľ zdrojovej knihy → 403 `not_manager`;
/// nečlen → 404 `book_not_found` (rovnaké stráženie ako F18p B1);
/// manažér → 200 (owner|manager), obnova je idempotentná (`already_present`).
#[tokio::test]
async fn wi193_kniznicna_obnova_403_bez_prava_na_zdrojovej_knihe_a_404_pre_neclena() {
    let (shared, dir) = temp_store("perm");
    let app = router_with(shared.clone(), "perm");
    let (book_id, _o, token) = book(&app, &shared, "Pravova kniha").await;
    let tx = make_txn(&app, &token, &book_id, "A").await;
    let blob = b"myhsn-wi193-perm-blob-0011".to_vec();
    let (_media, _att) = upload_and_attach(&app, &shared, &token, &book_id, &tx, &blob, "alfa.pdf").await;
    let (archive_id, _archive) = export_attachments(&app, &token, &book_id).await;
    assert!(library_file(&dir, &book_id, &archive_id).is_file(), "archív je v knižnici");

    // ČLEN zdrojovej knihy: archív by sa čítal pod jeho reláciou, ale matica
    // dáva `attachments_restore_archive` len owner|manager → 403 `not_manager`
    let seed = seed_for("clen-wi193");
    let (_cid, ctok) = make_session(&shared, "clen-wi193", &[&seed]);
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&token),
        Some(json!({"account": "clen-wi193", "role": "member"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "clen: {resp}");
    let (status, resp) = restore_from_library(&app, &ctok, &book_id, &archive_id, &book_id).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "člen nesmie knižničnú obnovu: {resp}");
    assert_eq!(resp["code"].as_str(), Some("not_manager"));

    // ČITATEĽ likewise
    let seed = seed_for("cit-wi193");
    let (_rid, rtok) = make_session(&shared, "cit-wi193", &[&seed]);
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&token),
        Some(json!({"account": "cit-wi193", "role": "reader"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "citatel: {resp}");
    let (status, resp) = restore_from_library(&app, &rtok, &book_id, &archive_id, &book_id).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "čitateľ nesmie knižničnú obnovu: {resp}");
    assert_eq!(resp["code"].as_str(), Some("not_manager"));

    // NEČLEN zdrojovej knihy: 404 `book_not_found` (B1 vzor F18p — nie je
    // čo strážiť, kniha pre volajúceho neexistuje)
    let seed = seed_for("cudz-wi193");
    let (_xid, xtok) = make_session(&shared, "cudz-wi193", &[&seed]);
    let (status, resp) = restore_from_library(&app, &xtok, &book_id, &archive_id, &book_id).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "nečlen: {resp}");
    assert_eq!(resp["code"].as_str(), Some("book_not_found"));

    // MANAŽÉR (owner|manager): 200; bloby už na uzle → idempotentná obnova
    let seed = seed_for("manag-wi193");
    let (_mid, mtok) = make_session(&shared, "manag-wi193", &[&seed]);
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&token),
        Some(json!({"account": "manag-wi193", "role": "manager"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "manazer: {resp}");
    let (status, resp) = restore_from_library(&app, &mtok, &book_id, &archive_id, &book_id).await;
    assert_eq!(status, StatusCode::OK, "manažér zdrojovej knihy smie: {resp}");
    assert_eq!(resp["restored"].as_u64(), Some(0));
    assert_eq!(resp["already_present"].as_u64(), Some(1), "blob už na uzle je — neduplikuje sa");
    assert_eq!(resp["missing_attachments"]["items"].as_array().map(Vec::len), Some(0));
}

/// **(3) Mutovaný blob priamo v súbore knižnice:** prehodím prvú hex cifru
/// `data_hex` prvej položky priamo v archíve na disku. BLAKE3 checksum
/// pokrýva LEN adresačnú tabuľku (`media_id ‖ sha256 ‖ mime`), nie dáta —
/// checksum sedí a padne to až na per-entry `integrity_mismatch`: odmietnutý
/// je LEN daný blob (HTTP 200, per-entry `rejected`), zdravá položka prejde
/// (`already_present`) a na disku ostáva ORIGINÁL — mutovaný obsah sa
/// nesmie nikam zapísať.
#[tokio::test]
async fn wi193_kniznicna_obnova_mutovany_blob_v_kniznici_odmietne_len_dany_blob() {
    let (shared_a, dir_a) = temp_store("mutlib-a");
    let app_a = router_with(shared_a.clone(), "mutlib-a");
    let (book_a, _o, token_a) = book(&app_a, &shared_a, "Mutovana kniznica").await;
    let tx = make_txn(&app_a, &token_a, &book_a, "A").await;
    let blob_a = b"myhsn-wi193-mutlib-alfa-AAAA".to_vec();
    let blob_b = b"myhsn-wi193-mutlib-beta-BBBB".to_vec();
    let (media_a, _att_a) = upload_and_attach(&app_a, &shared_a, &token_a, &book_a, &tx, &blob_a, "alfa.pdf").await;
    let (_media_b, _att_b) = upload_and_attach(&app_a, &shared_a, &token_a, &book_a, &tx, &blob_b, "beta.pdf").await;
    let (archive_id, mut archive) = export_attachments(&app_a, &token_a, &book_a).await;

    // mutácia priamo v súbore knižnice (adresačná tabuľka ostáva pravdivá)
    let first_media = archive["entries"][0]["media_id"].as_str().unwrap().to_string();
    let mut dh: Vec<char> = archive["entries"][0]["data_hex"].as_str().unwrap().chars().collect();
    dh[0] = if dh[0] == '0' { '1' } else { '0' };
    archive["entries"][0]["data_hex"] = Value::String(dh.into_iter().collect());
    let mutated = [MAGIC, serde_json::to_string(&archive).unwrap().as_bytes()].concat();
    std::fs::write(library_file(&dir_a, &book_a, &archive_id), &mutated).expect("mutácia v knižnici");

    // obnova z mutovanej knižnice na domovskom uzle (knižničný kanál tu
    // legálne funguje — volajúci je owner zdrojovej knihy)
    let (status, resp) = restore_from_library(&app_a, &token_a, &book_a, &archive_id, &book_a).await;
    assert_eq!(status, StatusCode::OK, "per-entry zlyhanie nie je 4xx: {resp}");
    assert_eq!(resp["entry_count"].as_u64(), Some(2));
    assert_eq!(resp["restored"].as_u64(), Some(0));
    assert_eq!(resp["already_present"].as_u64(), Some(1), "zdravá položka prejde");
    let rejected = resp["rejected"].as_array().unwrap().clone();
    assert_eq!(rejected.len(), 1, "odmietnutý je práve mutovaný blob");
    assert_eq!(rejected[0]["media_id"].as_str().unwrap(), first_media);
    assert!(
        rejected[0]["error"].as_str().unwrap().starts_with("integrity_mismatch"),
        "chyba musí byť hlásená menovite: {rejected:?}"
    );

    // mutovaný obsah sa NESMIE dostať na disk: blob slúži v origináli
    let original = if first_media == media_a { &blob_a } else { &blob_b };
    let got = get_media(&app_a, &token_a, &first_media).await.expect("pôvodný blob slúži");
    assert_eq!(got, *original, "na disku ostáva originál, nie mutovaný obsah");
    // projekcia nie je poškodená: žiadna príloha nechýba (riadok+súbor sedią)
    assert_eq!(resp["missing_attachments"]["items"].as_array().map(Vec::len), Some(0));
}

/// **(4) `missing_attachments` je presný zoznam** aj v vetve, ktorú hex
/// testy na cudzom uzli nedosiahnu: na domovskom uzli zmizol súbor blobu
/// beta (riadok `media` ostal) → export hlási `missing_blobs` a archív má
/// len alfa; obnova cez `archive_id` vráti presne jednu chýbajúcu prílohu
/// (attachment_id, tx_id, media_id, name, size, reason=`blob_file_missing`)
/// a zdravá alfa v zozname nie je.
#[tokio::test]
async fn wi193_kniznicna_obnova_presny_zoznam_missing_attachments_blob_file_missing() {
    let (shared_a, _dir_a) = temp_store("misslib-a");
    let app_a = router_with(shared_a.clone(), "misslib-a");
    let (book_a, _o, token_a) = book(&app_a, &shared_a, "Chybajuca kniznica").await;
    let tx = make_txn(&app_a, &token_a, &book_a, "A").await;
    let blob_a = b"myhsn-wi193-misslib-alfa".to_vec();
    let blob_b = b"myhsn-wi193-misslib-beta-XYZ".to_vec();
    let (media_a, att_a) = upload_and_attach(&app_a, &shared_a, &token_a, &book_a, &tx, &blob_a, "alfa.pdf").await;
    let (media_b, att_b) = upload_and_attach(&app_a, &shared_a, &token_a, &book_a, &tx, &blob_b, "beta.pdf").await;

    // simulácia: SÚBOR blobu beta zmizol (riadok `media` žije ďalej —
    // rozchádzajúci sa pár D-33), export to musí hlásiť a archív nesmie
    // beta obsahovať
    std::fs::remove_file(media_dir("misslib-a").join(format!("{media_b}.bin"))).expect("zmaz blobu");
    let (archive_id, archive) = export_attachments(&app_a, &token_a, &book_a).await;
    assert_eq!(archive["entries"].as_array().map(Vec::len), Some(1), "archív má len zdravý blob");

    // knižničná obnova na domovskom uzle: alfa `already_present`, beta
    // chýbajúca s menom dôvodu, ktorý na cudzom uzli nevzniká
    let (status, resp) = restore_from_library(&app_a, &token_a, &book_a, &archive_id, &book_a).await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    assert_eq!(resp["restored"].as_u64(), Some(0));
    assert_eq!(resp["already_present"].as_u64(), Some(1));
    assert_eq!(resp["rejected"].as_array().map(Vec::len), Some(0));

    // presný zoznam: práve príloha bez súboru, so všetkými adresami
    let missing = resp["missing_attachments"]["items"].as_array().unwrap().clone();
    assert_eq!(missing.len(), 1, "presný zoznam: práve príloha bez súboru");
    assert_eq!(missing[0]["media_id"].as_str().unwrap(), media_b);
    assert_eq!(missing[0]["attachment_id"].as_str().unwrap(), att_b);
    assert_eq!(missing[0]["tx_id"].as_str().unwrap(), tx);
    assert_eq!(missing[0]["name"].as_str(), Some("beta.pdf"));
    assert_eq!(missing[0]["size"].as_str().unwrap(), blob_b.len().to_string(), "D-68: veľkosť reťazcom");
    assert_eq!(missing[0]["reason"].as_str(), Some("blob_file_missing"));
    assert_eq!(resp["missing_attachments"]["attachments_count"].as_str(), Some("1"));
    assert_eq!(resp["missing_attachments"]["attachments_bytes"].as_str().unwrap(), blob_b.len().to_string());
    // zdravá alfa v zozname nie je a slúži; beta slúžiť nemôže (súbor preč)
    assert!(missing.iter().all(|m| m["attachment_id"].as_str() != Some(&att_a)));
    assert!(get_media(&app_a, &token_a, &media_a).await.is_some());
    assert!(get_media(&app_a, &token_a, &media_b).await.is_none());
}

/// **(5) Uzamknutie záverov review:** export ZAHŔŇA kôš (D-09 —
/// `attachment_remove` je trash, blob žije ďalej) a obnova zachováva
/// `media_id` (žiadny remap), `class = 3` a `expires_at = i64::MAX` (D-33).
/// Merané na fresh vložkách: bajty knižničného súboru ponesiem na cudzí
/// uzol hex kanálom (knižničný kanál je tam 404 — test 1) a sledujem
/// riadky `media` + projekciu (koš prežil replay, žiadne duplikáty).
#[tokio::test]
async fn wi193_export_zahrna_kos_a_restore_zachava_media_id_class3_a_expires_at() {
    let (shared_a, dir_a) = temp_store("koslib-a");
    let app_a = router_with(shared_a.clone(), "koslib-a");
    let (book_a, _o, token_a) = book(&app_a, &shared_a, "Kosova kniznica").await;
    let tx = make_txn(&app_a, &token_a, &book_a, "A").await;
    let blob_a = b"myhsn-wi193-koslib-alfa-zyva".to_vec();
    let blob_b = b"myhsn-wi193-koslib-beta-v-kosi".to_vec();
    let (media_a, att_a) = upload_and_attach(&app_a, &shared_a, &token_a, &book_a, &tx, &blob_a, "zyva.pdf").await;
    let (media_b, att_b) = upload_and_attach(&app_a, &shared_a, &token_a, &book_a, &tx, &blob_b, "v-kosi.pdf").await;

    // hoď beta do koša (D-09: trash, nie zmazanie)
    let (status, body) = call(
        &app_a,
        Method::DELETE,
        &format!("/m/finance/books/{book_a}/attachments/{att_b}"),
        Some(&token_a),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "attachment_remove: {body}");

    // export: kôš sa nevynecháva — obe položky sú v archíve celé
    let (archive_id, archive) = export_attachments(&app_a, &token_a, &book_a).await;
    assert_eq!(archive["entries"].as_array().map(Vec::len), Some(2), "export zahŕňa aj kôš (D-36)");
    let ids: Vec<&str> = archive["entries"].as_array().unwrap().iter().map(|e| e["media_id"].as_str().unwrap()).collect();
    assert!(ids.contains(&media_a.as_str()) && ids.contains(&media_b.as_str()), "oba media_id v archíve: {ids:?}");

    // uzol B: finbak + hex prenesené bajty knižničného súboru (fresh vložky)
    let finbak = finbak_hex(&app_a, &token_a, &book_a).await;
    let (shared_b, _db) = temp_store("koslib-b");
    let app_b = router_with(shared_b.clone(), "koslib-b");
    let (_o2, token_b) = make_session(&shared_b, "obnovitel-koslib", &[&seed_for("obnovitel-koslib")]);
    let new_book = restore_book_hex(&app_b, &token_b, &finbak).await;
    let raw = std::fs::read(library_file(&dir_a, &book_a, &archive_id)).expect("archív v knižnici A");
    let (status, resp) = restore_from_hex(&app_b, &token_b, &new_book, &to_hex(&raw)).await;
    assert_eq!(status, StatusCode::OK, "obnova bajtov knižnice na cudzom uzli: {resp}");
    assert_eq!(resp["restored"].as_u64(), Some(2), "kôš nebráni obnove blobu");
    assert_eq!(resp["rejected"].as_array().map(Vec::len), Some(0));
    assert_eq!(resp["missing_attachments"]["items"].as_array().map(Vec::len), Some(0));

    // zachované vlastnosti: pôvodné media_id, class=3, expires_at=i64::MAX
    for (id, bytes) in [(&media_a, &blob_a), (&media_b, &blob_b)] {
        let got = get_media(&app_b, &token_b, id).await.expect("blob slúži pod pôvodným id");
        assert_eq!(got, *bytes, "obsah sedí");
        let (class, expires) = media_row_flags(&shared_b, id).expect("riadok media na B");
        assert_eq!(class, 3, "trieda 3 (MEDIA_CLASS_ATTACHMENT)");
        assert_eq!(expires, i64::MAX, "TTL vypnutý (D-33)");
    }

    // projekcia B (replay logu): koš prežil, živá príloha ho nemá, žiadne duplikáty
    let (trashed_a, trashed_b) = {
        let s = shared_b.lock().unwrap_or_else(|p| p.into_inner());
        let read = |att: &str| -> Option<i64> {
            s.read_conn()
                .query_row(
                    "SELECT trashed_on FROM fin_attachment WHERE book_id = ?1 AND attachment_id = ?2",
                    rusqlite::params![new_book, att],
                    |r| r.get::<_, Option<i64>>(0),
                )
                .unwrap()
        };
        (read(&att_a), read(&att_b))
    };
    assert!(trashed_a.is_none(), "živá príloha nemá koš");
    assert!(trashed_b.unwrap_or(0) > 0, "koš (D-36) prežil replay na cudzom uzli");
    let n = {
        let s = shared_b.lock().unwrap_or_else(|p| p.into_inner());
        s.read_conn()
            .query_row("SELECT COUNT(*) FROM fin_attachment WHERE book_id = ?1", rusqlite::params![new_book], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    assert_eq!(n, 2, "žiadne duplikáty projekcie");
}
