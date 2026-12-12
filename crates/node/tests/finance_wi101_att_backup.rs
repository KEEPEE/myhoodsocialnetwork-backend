#![cfg(feature = "module-finance")]
//! **WI 101 (D-82, rez 1):** samostatný kanál zálohy a obnovy **príloh**
//! (`finance_att_backup`). `finbak` archív (F18p) sa v tomto rezne **nepopíše**
//! — karta výslovne žiada druhý kanál, nie verziu 2 finbak.
//!
//! Kritériá karty, každé má svoj test:
//! - export zozbiera bloby z projekcie `fin_attachment` a **adresuje ich
//!   SHA-256** — `wi101_export_adresuje_bloby_hashom_a_strazi_prava`,
//! - **mutovaný blob → odmietnuť LEN ten blob** a chybu hlásiť menovite
//!   (mlčanie zakázané) — `wi101_obnova_mutovany_blobovy_obsah_odmietne_len_dany_blob`,
//! - **chýbajúca príloha → presný zoznam** v odpovedi obnovy (id + hash +
//!   dôvod), nie len počet — `wi101_obnova_archiv_s_chybajucim_blobom_presny_zoznam`,
//! - **roundtrip export → obnova na cudzom uzle**: prílohy dostupné, adresa
//!   sedí, obnova idempotentná — `wi101_roundtrip_na_cudzom_uzle_prilohy_dostupne_a_idempotentne`,
//! - D-69/D-74 fixtures `attachments_backup.json` / `attachments_restore.json`
//!   generované **testom** (nie písané rukou) —
//!   `wi101_fixtury_d69_export_a_obnova` (súčasť CI jobu `contracts`).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::{from_hex, to_hex};
use node::api::SharedStore;
use node::store::Store;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (kópia vzora z `finance_f18g_attachments.rs` / `finance_f18c`) --

fn media_dir(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("myhsn-wi101-{name}-media"))
}

/// File-based úložňa: knižnica archívov príloh (`finance_att_backups/`) je
/// vedľa DB, in-memory úložňa na ňu odpovedá 503 `backup_dir_unavailable`.
fn temp_store(tag: &str) -> (SharedStore, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "myhsn-wi101-{}-{}",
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

/// Nahrá blob a nadviaže ho na transakciu; vráti `(media_id, attachment_id)`
/// (attachment_id čítame z projekcie — odpoveď ho samostatne nevracia).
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

// --- kanál príloh (predmet testu) --------------------------------------------

const MAGIC: &[u8] = b"MYHSN-FINATT-1P\n";

fn sha256_hex(bytes: &[u8]) -> String {
    to_hex(&Sha256::digest(bytes))
}

/// `GET …/attachments/backup/{id}` — raw bajty archívu.
async fn download_raw(app: &axum::Router, path: &str, token: &str) -> Vec<u8> {
    let req = Request::builder()
        .method(Method::GET)
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "download {path}");
    axum::body::to_bytes(resp.into_body(), 1 << 26).await.unwrap().to_vec()
}

/// Export + stiahnutie archívu; vráti (odpoveď exportu, parsovaný archív).
async fn export_and_download(
    app: &axum::Router,
    token: &str,
    book_id: &str,
) -> (Value, Value) {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/attachments/backup"),
        Some(token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "export priloh: {resp}");
    let raw = download_raw(
        app,
        &format!(
            "/m/finance/books/{book_id}/attachments/backup/{}",
            resp["archive_id"].as_str().unwrap()
        ),
        token,
    )
    .await;
    assert!(raw.starts_with(MAGIC), "archív musí začínať magic MYHSN-FINATT-1P");
    let v: Value = serde_json::from_slice(&raw[MAGIC.len()..]).expect("archív je JSON");
    (resp, v)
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
    let raw = download_raw(
        app,
        &format!(
            "/m/finance/books/{book_id}/backup/{}",
            resp["archive_id"].as_str().unwrap()
        ),
        token,
    )
    .await;
    to_hex(&raw)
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

// --- testy --------------------------------------------------------------------

/// **Export:** zozbiera bloby odkazované projekciou a adresuje ich SHA-256;
/// manifest počíta všetky odkazy (aj keď sa blob nepodarilo zbaliť);
/// práva stráži matica (owner|manager) a 401 bez relácie.
#[tokio::test]
async fn wi101_export_adresuje_bloby_hashom_a_strazi_prava() {
    let (shared, _dir) = temp_store("exp");
    let app = router_with(shared.clone(), "exp");
    let (book_id, _owner, token) = book(&app, &shared, "Exportova kniha").await;
    let tx = make_txn(&app, &token, &book_id, "A").await;
    let blob_a = b"myhsn-wi101-blob-alfa-0123456789".to_vec();
    let blob_b = b"myhsn-wi101-blob-beta".to_vec();
    let (media_a, _att_a) = upload_and_attach(&app, &shared, &token, &book_id, &tx, &blob_a, "alfa.pdf").await;
    let (_media_b, _att_b) = upload_and_attach(&app, &shared, &token, &book_id, &tx, &blob_b, "beta.pdf").await;

    // práva: bez relácie 401, člen 403 `not_manager` (matica rolí D-35)
    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/attachments/backup"),
        None,
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "bez relácie 401");
    let seed = seed_for("clen-exp");
    let (_cid, ctok) = make_session(&shared, "clen-exp", &[&seed]);
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&token),
        Some(json!({"account": "clen-exp", "role": "member"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "clen: {resp}");
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/attachments/backup"),
        Some(&ctok),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "clen nesmie export: {resp}");
    assert_eq!(resp["code"].as_str(), Some("not_manager"));
    let (status, _) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/attachments/backup/{}", "0e8400e2-9b41-41d4-a716-446655440000"),
        Some(&ctok),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "clen nesmie stiahnuť archív");

    // export ownera
    let (resp, archive) = export_and_download(&app, &token, &book_id).await;
    assert_eq!(resp["entry_count"].as_u64(), Some(2));
    assert_eq!(resp["format_version"].as_i64(), Some(1));
    assert_eq!(resp["attachments_count"].as_str(), Some("2"));
    assert_eq!(
        resp["attachments_bytes"].as_str(),
        Some((blob_a.len() + blob_b.len()).to_string().as_str()),
        "D-68: počty ako reťazce"
    );
    assert_eq!(resp["missing_blobs"].as_array().map(Vec::len), Some(0));
    let checksum = resp["checksum"].as_str().unwrap().to_string();
    assert_eq!(checksum.len(), 64, "checksum je hex64");
    assert!(resp["size"].as_u64().unwrap() > MAGIC.len() as u64, "archív je aspoň magic+JSON");

    // archív: položky zoradené podľa media_id, adresa = sha256 obsahu
    let entries = archive["entries"].as_array().unwrap().clone();
    assert_eq!(entries.len(), 2);
    let ids: Vec<&str> = entries.iter().map(|e| e["media_id"].as_str().unwrap()).collect();
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    assert_eq!(ids, sorted, "entries zoradené podľa media_id (determinizmus)");
    for e in &entries {
        let id = e["media_id"].as_str().unwrap();
        let data = from_hex(e["data_hex"].as_str().unwrap()).unwrap();
        let original = if id == media_a { &blob_a } else { &blob_b };
        assert_eq!(data, *original, "blob {id} sa vrátil v plnom obsahu");
        assert_eq!(e["sha256"].as_str().unwrap(), sha256_hex(original), "adresa = sha256 obsahu");
        assert_eq!(e["size"].as_str().unwrap(), original.len().to_string(), "D-68: veľkosť reťazcom");
        // mime archív **zrkadlí media riadok**, nie projekciu: media vrstva
        // ho pri `POST /media` nesnífuje (prílohy majú mime NULL aj za
        // živého života) — obnovený uzol sa má správať identicky
        assert!(e["mime"].is_null(), "mime z media riadka (null ako na zdroji): {e}");
    }
    // manifest sedí s odpoveďou
    assert_eq!(archive["checksum"].as_str().unwrap(), checksum);
    assert_eq!(archive["book_id"].as_str().unwrap(), book_id);
    assert_eq!(archive["attachments_count"].as_str(), Some("2"));
}

/// **Mutovaný blob:** zmena v `data_hex` padne na per-entry `integrity_mismatch`
/// — ostatné bloby sa obnovia, chyba je hlásená menovite a chýbajúca príloha
/// sa objaví v presnom zozname. (Checksum archívu pokrýva adresačnú tabuľku,
/// nie dáta — preto mutácia dáta nepadne skôr, než sa vôbec niečo obnoví.)
#[tokio::test]
async fn wi101_obnova_mutovany_blobovy_obsah_odmietne_len_dany_blob() {
    // uzol A: kniha + 2 prílohy, finbak aj archív príloh
    let (shared_a, _da) = temp_store("mut-a");
    let app_a = router_with(shared_a.clone(), "mut-a");
    let (book_a, _o, token_a) = book(&app_a, &shared_a, "Mutova kniha").await;
    let tx = make_txn(&app_a, &token_a, &book_a, "A").await;
    let blob_a = b"myhsn-wi101-mut-alfa-AAAA".to_vec();
    let blob_b = b"myhsn-wi101-mut-beta-BBBB".to_vec();
    let (media_a, _att_a) = upload_and_attach(&app_a, &shared_a, &token_a, &book_a, &tx, &blob_a, "alfa.pdf").await;
    let (media_b, _att_b) = upload_and_attach(&app_a, &shared_a, &token_a, &book_a, &tx, &blob_b, "beta.pdf").await;
    let finbak = finbak_hex(&app_a, &token_a, &book_a).await;
    let (_resp, mut archive) = export_and_download(&app_a, &token_a, &book_a).await;

    // mutácia: prehoď prvú hex cifru prvej položky (obsah sa zmení, adresa nie)
    let first_media = archive["entries"][0]["media_id"].as_str().unwrap().to_string();
    let mut dh: Vec<char> = archive["entries"][0]["data_hex"].as_str().unwrap().chars().collect();
    dh[0] = if dh[0] == '0' { '1' } else { '0' };
    archive["entries"][0]["data_hex"] = Value::String(dh.into_iter().collect());
    let mutated_hex = to_hex(
        &[MAGIC, serde_json::to_string(&archive).unwrap().as_bytes()].concat(),
    );

    // uzol B: obnova knihy (projekcia odkazuje na originálne media id)
    let (shared_b, _db) = temp_store("mut-b");
    let app_b = router_with(shared_b.clone(), "mut-b");
    let (_o2, token_b) = make_session(&shared_b, "obnovitel-mut", &[&seed_for("obnovitel-mut")]);
    let new_book = restore_book_hex(&app_b, &token_b, &finbak).await;

    let (status, resp) = call(
        &app_b,
        Method::POST,
        &format!("/m/finance/books/{new_book}/attachments/restore"),
        Some(&token_b),
        Some(json!({"archive_hex": mutated_hex})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "obnova prebehne, per-entry zlyhanie nie je 4xx: {resp}");
    assert_eq!(resp["entry_count"].as_u64(), Some(2));
    assert_eq!(resp["restored"].as_u64(), Some(1), "zdravý blob sa obnoví");
    assert_eq!(resp["already_present"].as_u64(), Some(0));
    let rejected = resp["rejected"].as_array().unwrap().clone();
    assert_eq!(rejected.len(), 1, "odmietnutý je práve mutovaný blob");
    assert_eq!(rejected[0]["media_id"].as_str().unwrap(), first_media);
    assert!(
        rejected[0]["error"].as_str().unwrap().starts_with("integrity_mismatch"),
        "chyba musí byť hlásená menovite: {rejected:?}"
    );

    // presný zoznam chýbajúcich: príloha viazaná na mutovaný blob
    let missing = resp["missing_attachments"]["items"].as_array().unwrap().clone();
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0]["media_id"].as_str().unwrap(), first_media);
    assert_eq!(missing[0]["reason"].as_str(), Some("integrity_mismatch"));
    assert_eq!(missing[0]["tx_id"].as_str().unwrap(), tx);
    assert!(!missing[0]["attachment_id"].as_str().unwrap().is_empty());
    let expect_size = if first_media == media_a { blob_a.len() } else { blob_b.len() };
    assert_eq!(missing[0]["size"].as_str().unwrap(), expect_size.to_string());
    assert_eq!(
        resp["missing_attachments"]["attachments_count"].as_str(),
        Some("1")
    );

    // zdravý blob je na B dostupný a adresa sedí
    let healthy = if first_media == media_a { &media_b } else { &media_a };
    let healthy_bytes = if first_media == media_a { &blob_b } else { &blob_a };
    let got = get_media(&app_b, &token_b, healthy).await.expect("zdravý blob slúži");
    assert_eq!(got, *healthy_bytes);
    assert_eq!(sha256_hex(&got), sha256_hex(healthy_bytes));
    // mutovaný pod id nenávratne nevložený: GET 404
    assert!(get_media(&app_b, &token_b, &first_media).await.is_none());
}

/// **Chýbajúca príloha:** na zdrojovom uzle zmizol blobový súbor (riadok v
/// `media` ostal) — export to hlási v `missing_blobs` a archív obsahuje len
/// zdravý blob; obnova na cudzom uzli vráti **presný zoznam** chýbajúcich
/// príloh (id, hash-less odkaz, veľkosť, dôvod `not_in_archive`).
#[tokio::test]
async fn wi101_obnova_archiv_s_chybajucim_blobom_presny_zoznam() {
    let (shared_a, _da) = temp_store("miss-a");
    let app_a = router_with(shared_a.clone(), "miss-a");
    let (book_a, _o, token_a) = book(&app_a, &shared_a, "Chybajuca kniha").await;
    let tx = make_txn(&app_a, &token_a, &book_a, "A").await;
    let blob_a = b"myhsn-wi101-miss-alfa".to_vec();
    let blob_b = b"myhsn-wi101-miss-beta-XYZ".to_vec();
    let (media_a, att_a) = upload_and_attach(&app_a, &shared_a, &token_a, &book_a, &tx, &blob_a, "alfa.pdf").await;
    let (media_b, att_b) = upload_and_attach(&app_a, &shared_a, &token_a, &book_a, &tx, &blob_b, "beta.pdf").await;

    // simulácia: blob B na disku zmizol (D-33 pár riadok↔súbor sa rozšiel)
    let gone = media_dir("miss-a").join(format!("{media_b}.bin"));
    std::fs::remove_file(&gone).expect("zmaz blobu");

    let finbak = finbak_hex(&app_a, &token_a, &book_a).await;
    let (resp, archive) = export_and_download(&app_a, &token_a, &book_a).await;
    // export mlčí len keby naozaj nič nechýba — tu musí hlásiť
    assert_eq!(resp["entry_count"].as_u64(), Some(1));
    assert_eq!(resp["attachments_count"].as_str(), Some("2"), "manifest počíta všetky odkazy");
    let missing_src = resp["missing_blobs"].as_array().unwrap().clone();
    assert_eq!(missing_src.len(), 1);
    assert_eq!(missing_src[0]["media_id"].as_str().unwrap(), media_b);
    assert_eq!(missing_src[0]["reason"].as_str(), Some("blob_file_missing"));
    assert_eq!(missing_src[0]["attachment_id"].as_str().unwrap(), att_b);
    assert_eq!(archive["entries"].as_array().unwrap().len(), 1);

    // uzol B
    let (shared_b, _db) = temp_store("miss-b");
    let app_b = router_with(shared_b.clone(), "miss-b");
    let (_o2, token_b) = make_session(&shared_b, "obnovitel-miss", &[&seed_for("obnovitel-miss")]);
    let new_book = restore_book_hex(&app_b, &token_b, &finbak).await;
    let archive_hex = to_hex(
        &[MAGIC, serde_json::to_string(&archive).unwrap().as_bytes()].concat(),
    );
    let (status, resp) = call(
        &app_b,
        Method::POST,
        &format!("/m/finance/books/{new_book}/attachments/restore"),
        Some(&token_b),
        Some(json!({"archive_hex": archive_hex})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    assert_eq!(resp["restored"].as_u64(), Some(1));
    assert_eq!(resp["rejected"].as_array().map(Vec::len), Some(0));
    let missing = resp["missing_attachments"]["items"].as_array().unwrap().clone();
    assert_eq!(missing.len(), 1, "presný zoznam: práve príloha bez blobu");
    assert_eq!(missing[0]["media_id"].as_str().unwrap(), media_b);
    assert_eq!(missing[0]["attachment_id"].as_str().unwrap(), att_b);
    assert_eq!(missing[0]["tx_id"].as_str().unwrap(), tx);
    assert_eq!(missing[0]["name"].as_str(), Some("beta.pdf"));
    assert_eq!(missing[0]["size"].as_str().unwrap(), blob_b.len().to_string());
    assert_eq!(missing[0]["reason"].as_str(), Some("not_in_archive"));
    assert_eq!(
        resp["missing_attachments"]["attachments_bytes"].as_str().unwrap(),
        blob_b.len().to_string()
    );
    // zdravá príloha (alfa) chýbajúca nie je
    assert!(get_media(&app_b, &token_b, &media_a).await.is_some());
    assert!(get_media(&app_b, &token_b, &media_b).await.is_none());
    // a att_a nie je v zozname
    assert!(missing.iter().all(|m| m["attachment_id"].as_str() != Some(&att_a)));
}

/// **Roundtrip na cudzom uzle:** export na A → finbak + att archív → obnova
/// knihy aj príloh na B → bloby dostupné cez `GET /media`, adresa sedí,
/// zoznam chýbajúcich prázdny; druhá obnova je idempotentná
/// (`already_present`, žiadne duplikáty).
#[tokio::test]
async fn wi101_roundtrip_na_cudzom_uzle_prilohy_dostupne_a_idempotentne() {
    let (shared_a, _da) = temp_store("rt-a");
    let app_a = router_with(shared_a.clone(), "rt-a");
    let (book_a, _o, token_a) = book(&app_a, &shared_a, "Roundtrip kniha").await;
    let tx = make_txn(&app_a, &token_a, &book_a, "A").await;
    let blob_a = b"myhsn-wi101-rt-alfa-001100".to_vec();
    let blob_b = b"myhsn-wi101-rt-beta-112233".to_vec();
    let (media_a, _att_a) = upload_and_attach(&app_a, &shared_a, &token_a, &book_a, &tx, &blob_a, "alfa.pdf").await;
    let (media_b, _att_b) = upload_and_attach(&app_a, &shared_a, &token_a, &book_a, &tx, &blob_b, "beta.pdf").await;
    let finbak = finbak_hex(&app_a, &token_a, &book_a).await;
    let (_resp, archive) = export_and_download(&app_a, &token_a, &book_a).await;
    let archive_hex = to_hex(
        &[MAGIC, serde_json::to_string(&archive).unwrap().as_bytes()].concat(),
    );

    let (shared_b, _db) = temp_store("rt-b");
    let app_b = router_with(shared_b.clone(), "rt-b");
    let (_o2, token_b) = make_session(&shared_b, "obnovitel-rt", &[&seed_for("obnovitel-rt")]);
    let new_book = restore_book_hex(&app_b, &token_b, &finbak).await;

    let (status, resp) = call(
        &app_b,
        Method::POST,
        &format!("/m/finance/books/{new_book}/attachments/restore"),
        Some(&token_b),
        Some(json!({"archive_hex": archive_hex.clone()})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    assert_eq!(resp["restored"].as_u64(), Some(2));
    assert_eq!(resp["already_present"].as_u64(), Some(0));
    assert_eq!(resp["rejected"].as_array().map(Vec::len), Some(0));
    assert_eq!(resp["missing_attachments"]["items"].as_array().map(Vec::len), Some(0));
    assert_eq!(resp["missing_attachments"]["attachments_count"].as_str(), Some("0"));

    // prílohy dostupné: media vrstva B ich slúži, obsah aj adresa sedia
    for (id, bytes) in [(&media_a, &blob_a), (&media_b, &blob_b)] {
        let got = get_media(&app_b, &token_b, id).await.expect("blob slúži");
        assert_eq!(got, *bytes, "obsah blobu {id} sedí s originálom");
        let entry = archive["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["media_id"].as_str() == Some(id.as_str()))
            .expect("entry v archíve");
        assert_eq!(sha256_hex(&got), entry["sha256"].as_str().unwrap(), "adresa sedí");
    }
    // projekcia obnenej knihy odkazuje na obe obnovené bloby
    let n = {
        let s = shared_b.lock().unwrap_or_else(|p| p.into_inner());
        s.read_conn()
            .query_row(
                "SELECT COUNT(*) FROM fin_attachment WHERE book_id = ?1",
                rusqlite::params![new_book],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
    };
    assert_eq!(n, 2);

    // idempotencia: druhá obnova neduplikuje (already_present, nie insert)
    let (status, resp) = call(
        &app_b,
        Method::POST,
        &format!("/m/finance/books/{new_book}/attachments/restore"),
        Some(&token_b),
        Some(json!({"archive_hex": archive_hex})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "idempotentná obnova: {resp}");
    assert_eq!(resp["restored"].as_u64(), Some(0));
    assert_eq!(resp["already_present"].as_u64(), Some(2));
    assert_eq!(resp["missing_attachments"]["items"].as_array().map(Vec::len), Some(0));
}

/// **M2 review (!110) — `media_conflict`:** pod rovnakým `media_id` už na
/// cieľovom uzle sedí **iný obsah** (riadok `media` iný BLAKE3 hash).
/// Obnova ho NESmie prepísať — odmietne menovite (`media_conflict`) a na
/// uzle zostane to, čo tam bolo pred obnovou. Simulácia je poctivá: zmeníme
/// súbor NA DISKU aj riadok v DB (hash+size), teda presne stav, kedy id
/// nesie iný obsah — nie len rozchádzajúci sa pár D-33 (to je vetva
/// samoliečby, krytá roundtrip testom).
#[tokio::test]
async fn wi101_obnova_media_conflict_iny_obsah_pod_roakym_id_sa_neprepise() {
    let (shared_a, _da) = temp_store("conf-a");
    let app_a = router_with(shared_a.clone(), "conf-a");
    let (book_a, _o, token_a) = book(&app_a, &shared_a, "Konfliktova kniha").await;
    let tx = make_txn(&app_a, &token_a, &book_a, "A").await;
    let blob = b"myhsn-wi101-conf-povodny-obsah".to_vec();
    let (media_id, _att) = upload_and_attach(&app_a, &shared_a, &token_a, &book_a, &tx, &blob, "alfa.pdf").await;
    let finbak = finbak_hex(&app_a, &token_a, &book_a).await;
    let (_resp, archive) = export_and_download(&app_a, &token_a, &book_a).await;
    let archive_hex = to_hex(
        &[MAGIC, serde_json::to_string(&archive).unwrap().as_bytes()].concat(),
    );

    let (shared_b, _db) = temp_store("conf-b");
    let app_b = router_with(shared_b.clone(), "conf-b");
    let (_o2, token_b) = make_session(&shared_b, "obnovitel-conf", &[&seed_for("obnovitel-conf")]);
    let new_book = restore_book_hex(&app_b, &token_b, &finbak).await;
    let (status, resp) = call(
        &app_b,
        Method::POST,
        &format!("/m/finance/books/{new_book}/attachments/restore"),
        Some(&token_b),
        Some(json!({"archive_hex": archive_hex.clone()})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "prvá obnova: {resp}");
    assert_eq!(resp["restored"].as_u64(), Some(1));

    // na B pod tým istým id pristane INÝ obsah: súbor na disku + riadok
    // v `media` (hash/size) — id teda adresuje iný obsah, nie len orfaný pár
    let rival = b"myhsn-wi101-conf-cudzii-obsah-999".to_vec();
    std::fs::write(media_dir("conf-b").join(format!("{media_id}.bin")), &rival).expect("zápis rivala");
    let rival_hash = *blake3::hash(&rival).as_bytes();
    {
        let mut s = shared_b.lock().unwrap_or_else(|p| p.into_inner());
        let n = s
            .module_conn()
            .execute(
                "UPDATE media SET hash = ?1, size = ?2 WHERE id = ?3",
                rusqlite::params![rival_hash.as_slice(), rival.len() as i64, media_id],
            )
            .unwrap();
        assert_eq!(n, 1, "riadok media existuje");
    }

    // druhá obnova toho istého archívu → odmietnutie menovite, žiadny prepis
    let (status, resp) = call(
        &app_b,
        Method::POST,
        &format!("/m/finance/books/{new_book}/attachments/restore"),
        Some(&token_b),
        Some(json!({"archive_hex": archive_hex})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "conflict nie je 4xx: {resp}");
    assert_eq!(resp["restored"].as_u64(), Some(0));
    assert_eq!(resp["already_present"].as_u64(), Some(0));
    let rejected = resp["rejected"].as_array().unwrap().clone();
    assert_eq!(rejected.len(), 1);
    assert_eq!(rejected[0]["media_id"].as_str().unwrap(), media_id);
    assert_eq!(rejected[0]["error"].as_str(), Some("media_conflict"));
    // na uzle NIEČO NEZMENILO: slúži stále rival, nie archív
    let got = get_media(&app_b, &token_b, &media_id).await.expect("rival slúži");
    assert_eq!(got, rival, "obsah na cieľovom uzle ostáva nedotknutý");
    // projekcia má k dispozícii blob (iný, ale existuje) → nie je v chýbajúcich
    assert_eq!(resp["missing_attachments"]["items"].as_array().map(Vec::len), Some(0));
}

/// **M2 review (!110) — `size_mismatch`:** pole `size` v archíve nesedí s
/// počtom bajtov v `data_hex`. Test MUSÍ postaviť nový archív: `size` je
/// zámerne MIMO doménu checksumu (ten pokrýva adresačnú tabuľku
/// media_id‖sha256‖mime — keby pokrýval aj size, per-entry kontrola veľkosti
/// bola zbytočná). Ručná zmena `size` teda checksum nepoškodí a padne to až
/// na per-entry `size_mismatch`; zmena `sha256` by hodila skôr
/// `checksum_mismatch` (kryté inou vetvou). Blob sa nesmie vložiť.
#[tokio::test]
async fn wi101_obnova_size_mismatch_per_entry_odmietnutie_a_bez_vlozenia() {
    let (shared_a, _da) = temp_store("szm-a");
    let app_a = router_with(shared_a.clone(), "szm-a");
    let (book_a, _o, token_a) = book(&app_a, &shared_a, "Size kniha").await;
    let tx = make_txn(&app_a, &token_a, &book_a, "A").await;
    let blob = b"myhsn-wi101-szm-obsah".to_vec();
    let (media_id, _att) = upload_and_attach(&app_a, &shared_a, &token_a, &book_a, &tx, &blob, "alfa.pdf").await;
    let finbak = finbak_hex(&app_a, &token_a, &book_a).await;
    let (_resp, mut archive) = export_and_download(&app_a, &token_a, &book_a).await;

    // nový archív so zlým `size` (dáta aj adresa zostávajú pravdivé)
    archive["entries"][0]["size"] = json!("999999");
    let bad_hex = to_hex(
        &[MAGIC, serde_json::to_string(&archive).unwrap().as_bytes()].concat(),
    );

    let (shared_b, _db) = temp_store("szm-b");
    let app_b = router_with(shared_b.clone(), "szm-b");
    let (_o2, token_b) = make_session(&shared_b, "obnovitel-szm", &[&seed_for("obnovitel-szm")]);
    let new_book = restore_book_hex(&app_b, &token_b, &finbak).await;
    let (status, resp) = call(
        &app_b,
        Method::POST,
        &format!("/m/finance/books/{new_book}/attachments/restore"),
        Some(&token_b),
        Some(json!({"archive_hex": bad_hex})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "per-entry zlyhanie nie je 4xx: {resp}");
    assert_eq!(resp["restored"].as_u64(), Some(0));
    let rejected = resp["rejected"].as_array().unwrap().clone();
    assert_eq!(rejected.len(), 1);
    assert_eq!(rejected[0]["media_id"].as_str().unwrap(), media_id);
    assert_eq!(rejected[0]["error"].as_str(), Some("size_mismatch"));
    // blob sa NEvložil: ani riadok, ani súbor
    assert!(get_media(&app_b, &token_b, &media_id).await.is_none());
    // a príloha je v presnom zozname chýbajúcich s tým istým dôvodom
    let missing = resp["missing_attachments"]["items"].as_array().unwrap().clone();
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0]["media_id"].as_str().unwrap(), media_id);
    assert_eq!(missing[0]["reason"].as_str(), Some("size_mismatch"));
}

/// **M2 review (!110) — kôš (D-09):** tvrdenie „export zahŕňa aj prílohy v
/// koši" musím mať pod testom. `attachment_remove` je koš, nie zmazanie —
/// riadok ostáva s `trashed_on`; jeho blob JE v archíve a je celý.
#[tokio::test]
async fn wi101_export_zahrnuje_prilohy_v_kosi_d36() {
    let (shared, _dir) = temp_store("kos");
    let app = router_with(shared.clone(), "kos");
    let (book_id, _o, token) = book(&app, &shared, "Kosova kniha").await;
    let tx = make_txn(&app, &token, &book_id, "A").await;
    let blob = b"myhsn-wi101-kos-obsah-123".to_vec();
    let (media_id, att_id) = upload_and_attach(&app, &shared, &token, &book_id, &tx, &blob, "v-kosi.pdf").await;

    // hoď do koša (D-09: trash, nie delete)
    let (status, body) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/attachments/{att_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "attachment_remove: {body}");
    let trashed = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.read_conn()
            .query_row(
                "SELECT trashed_on FROM fin_attachment WHERE attachment_id = ?1",
                rusqlite::params![att_id],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
    };
    assert!(trashed > 0, "riadok je v koši (trashed_on nastavený)");

    // export: košový blob je v archíve celý — kôš je STAV, nie strata
    let (resp, archive) = export_and_download(&app, &token, &book_id).await;
    assert_eq!(resp["entry_count"].as_u64(), Some(1), "kôš sa nevynecháva");
    assert_eq!(resp["attachments_count"].as_str(), Some("1"));
    assert_eq!(resp["missing_blobs"].as_array().map(Vec::len), Some(0));
    let entry = &archive["entries"].as_array().unwrap()[0];
    assert_eq!(entry["media_id"].as_str().unwrap(), media_id);
    assert_eq!(entry["sha256"].as_str().unwrap(), sha256_hex(&blob));
    assert_eq!(from_hex(entry["data_hex"].as_str().unwrap()).unwrap(), blob);
}

/// **M2 review (!110) — `size_drift` (export):** projekcia `fin_attachment`
/// tvrdí inú veľkosť, než koľko je skutočne na disku (blob sa po attach
/// zmenil mimo log). Export taký blob NEzbalí ako platný a hlási menovito
/// `size_drift` s oboma číslami v `missing_blobs`.
#[tokio::test]
async fn wi101_export_size_drift_hlasi_menovite_a_neexportuje() {
    let (shared, _dir) = temp_store("drift");
    let app = router_with(shared.clone(), "drift");
    let (book_id, _o, token) = book(&app, &shared, "Drift kniha").await;
    let tx = make_txn(&app, &token, &book_id, "A").await;
    let blob = b"myhsn-wi101-drift-povodnych-26b".to_vec();
    let (media_id, _att) = upload_and_attach(&app, &shared, &token, &book_id, &tx, &blob, "alfa.pdf").await;

    // blob na disku sa po attach zmenil (mimo logu) → projekcia už neplatí
    let grown = [blob.as_slice(), b"-PRISTUPKOVANYM-OBSAHOM".as_slice()].concat();
    std::fs::write(media_dir("drift").join(format!("{media_id}.bin")), &grown).expect("zápis driftu");

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/attachments/backup"),
        Some(&token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "export: {resp}");
    assert_eq!(resp["entry_count"].as_u64(), Some(0), "driftovaný blob sa neexportuje ako platný");
    let missing = resp["missing_blobs"].as_array().unwrap().clone();
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0]["media_id"].as_str().unwrap(), media_id);
    assert_eq!(missing[0]["reason"].as_str(), Some("size_drift"));
    assert_eq!(missing[0]["size"].as_str().unwrap(), blob.len().to_string(), "projekcia");
    assert_eq!(
        missing[0]["size_on_disk"].as_str().unwrap(),
        grown.len().to_string(),
        "skutočnosť na disku"
    );
    // manifestové počty počítajú všetky odkazy aj pri driftu
    assert_eq!(resp["attachments_count"].as_str(), Some("1"));
}

/// **D-69/D-74 fixtures (generované testom, nie písané rukou):**
/// `contracts/finance/attachments_backup.json` (odpoveď exportu) a
/// `attachments_restore.json` (odpoveď obnovy na cudzom uzle s jednou
/// chýbajúcou prílohou — fixtúra tak kotví aj tvar `missing_attachments.items`).
/// Determinizmus: pevné bajty príloh; id a checksum sa normalizujú na aliasy.
#[tokio::test]
async fn wi101_fixtury_d69_export_a_obnova() {
    let (shared_a, _da) = temp_store("fix-a");
    let app_a = router_with(shared_a.clone(), "fix-a");
    let (book_a, _o, token_a) = book(&app_a, &shared_a, "Fixtacna kniha").await;
    let tx = make_txn(&app_a, &token_a, &book_a, "A").await;
    let blob_a = b"myhsn-wi101-fixture-blob-alfa".to_vec();
    let blob_b = b"myhsn-wi101-fixture-blob-beta".to_vec();
    let (media_a, att_a) = upload_and_attach(&app_a, &shared_a, &token_a, &book_a, &tx, &blob_a, "fix-alfa.pdf").await;
    let (media_b, att_b) = upload_and_attach(&app_a, &shared_a, &token_a, &book_a, &tx, &blob_b, "fix-beta.pdf").await;
    // fixtúra kotví aj vetvu chýbajúceho blobu: súbor B zmizne pred exportom
    std::fs::remove_file(media_dir("fix-a").join(format!("{media_b}.bin"))).expect("zmaz blobu");

    let (status, resp) = call(
        &app_a,
        Method::POST,
        &format!("/m/finance/books/{book_a}/attachments/backup"),
        Some(&token_a),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "export: {resp}");
    let archive_id = resp["archive_id"].as_str().unwrap().to_string();
    let checksum = resp["checksum"].as_str().unwrap().to_string();
    let aliases: &[(&str, &str)] = &[
        (&book_a, "<book_id>"),
        (&archive_id, "<archive_id>"),
        (&checksum, "<checksum>"),
        (&media_a, "<media_id_alfa>"),
        (&media_b, "<media_id_beta>"),
        (&att_a, "<attachment_id_alfa>"),
        (&att_b, "<attachment_id_beta>"),
        (&tx, "<tx_id>"),
    ];
    write_or_compare("attachments_backup.json", &normalize_json(&resp, aliases));

    // obnova na cudzom uzle
    let finbak = finbak_hex(&app_a, &token_a, &book_a).await;
    let raw = download_raw(
        &app_a,
        &format!("/m/finance/books/{book_a}/attachments/backup/{archive_id}"),
        &token_a,
    )
    .await;
    let archive_hex = to_hex(&raw);
    let (shared_b, _db) = temp_store("fix-b");
    let app_b = router_with(shared_b.clone(), "fix-b");
    let (_o2, token_b) = make_session(&shared_b, "obnovitel-fix", &[&seed_for("obnovitel-fix")]);
    let new_book = restore_book_hex(&app_b, &token_b, &finbak).await;
    let (status, r2) = call(
        &app_b,
        Method::POST,
        &format!("/m/finance/books/{new_book}/attachments/restore"),
        Some(&token_b),
        Some(json!({"archive_hex": archive_hex})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "obnova: {r2}");
    let mut al: Vec<(&str, &str)> = aliases.to_vec();
    al.push((&new_book, "<new_book_id>"));
    write_or_compare("attachments_restore.json", &normalize_json(&r2, &al));
}

// --- fixture machinery (kópia `finance_f18c_accounts.rs`, D-69/D-74) ---------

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
    assert_eq!(old, want, "kontrakt {} sa líši od fixtureu (ak je zmena zámer, prepíš fixtures)", name);
}
