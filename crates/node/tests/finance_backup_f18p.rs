#![cfg(feature = "module-finance")]
//! **F18p (MYHSN-91):** integračné testy zálohy a obnovy knihy financií.
//!
//! Kritériá zo zadania, každé má svoj test:
//! - backup → stiahni → restore do **novej** knihy → **projekcie oboch
//!   kníh majú rovnaký checksum** (checksum fin_* tabuliek, D-35),
//! - **deterministický archív**: 2× backup → byte-identické súbory,
//! - šifrovaný backup → restore so správnym heslom OK, so zlým → 400
//!   `bad_password`, bez hesla → 400 `password_required`,
//! - práva: member/reader zálohu nespustí ani nestiahne (403
//!   `not_manager`), nečlen 404; **restore z knižnice je manager-úroveň na
//!   ZDROJOVEJ knihe** (B1/M2, pozn. 1028: nečlen 404, member/reader 403
//!   `not_manager`), hex upload zostáva právo zakladať (hociktorý aktívny
//!   účet),
//! - stráže B2 (verdikt M2, 0 výskytov → doplnené): `source_book_required`,
//!   `archive_format_unsupported` (+ zlá magic → `invalid_archive`),
//!   `projection_version_too_new`, `archive_foreign_op`,
//!   `payload_too_large` (`MAX_ARCHIVE_BYTES`),
//! - **audit záznam existuje** po stiahnutí (kto/kedy/ktorý archív) aj po
//!   vytvorení zálohy a obnove (kind 13, systémový kanál),
//! - obnova **nezmení zdrojovú knihu** (checksum pred/po),
//! - tampernutý archív → 400 `checksum_mismatch` (skôr než replay začne),
//! - replay rešpektuje idempotenciu `op_id` (2× restore téhož archívu →
//!   dve knihy s rovnakým checksumom; derivované `op_id` sa nezrážajú).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::{to_hex, Envelope, Payload, RecordKind};
use node::api::SharedStore;
use node::modules::finance;
use node::store::Store;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery ---------------------------------------------------------------

/// File-based úložňa: knižnica záloh sa odvodzuje od cesty DB
/// (`<data_dir>/finance_backups`), takže test musí mať skutočný súbor.
fn temp_store(tag: &str) -> (SharedStore, PathBuf) {
    let dir = std::env::temp_dir().join(format!("myhsn-f18p-{}-{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let shared: SharedStore = Arc::new(Mutex::new(Store::open(&dir.join("myhsn.db")).unwrap()));
    (shared, dir)
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-f18p-test-media")),
        node::calls::CallsState::off(shared.clone()),
        &node::cors::HttpConfig::default(),
        std::sync::Arc::new(node::roles::AuthConfig::default()),
        node::modules::ModulesConfig::default(),
        std::sync::Arc::new(node::caps::CreateGate::new(node::caps::ChannelsConfig::default())),
    )
}

/// Fiktívny PHC retestec — session token vytvárame priamo v úložni
/// (vzor `finance_f18a.rs`), Argon2 hesiel netreba platiť.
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
    // seed zariadenia derivovaný od mena — každý účet vlastný kľúč
    // (`DeviceKeyTaken` inak kríži účty v jednej úložni)
    let seed = *blake3::hash(username.as_bytes()).as_bytes();
    s.attest_device_key(
        &acc.id,
        &DevicePublicKey::from_seed(&seed),
        "zariadenie-0",
        now(),
    )
    .unwrap();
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
    let bytes = axum::body::to_bytes(resp.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap()
        .to_vec();
    (status, bytes)
}

/// Kniha s členom a nastavením: tri `fin.op` v logu (book_create,
/// member_add, book_settings_update) — replay má čo prehrávať.
async fn seeded_book(app: &axum::Router, owner_tok: &str) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        "/m/finance/books",
        Some(owner_tok),
        Some(json!({"name": "Domacnost", "template": "family", "lang": "sk"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create book: {body}");
    body["book"]["book_id"].as_str().unwrap().to_string()
}

async fn add_member(app: &axum::Router, owner_tok: &str, book: &str, acct: &str, role: &str) {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book}/members"),
        Some(owner_tok),
        Some(json!({"account": acct, "role": role})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "add member {acct}: {body}");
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

/// Načítaj auditné záznamy `ModuleChange` zo systémového kanála priamo z
/// úložne (rovnaký zdroj, ako píše `apply_module_change`).
fn module_audits(shared: &SharedStore) -> Vec<(String, String, String)> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let sys: Vec<u8> = s
        .read_conn()
        .query_row(
            "SELECT value FROM meta WHERE key = ?1",
            [b"system_channel_id".as_slice()],
            |r| r.get(0),
        )
        .unwrap();
    let mut stmt = s
        .read_conn()
        .prepare("SELECT raw FROM records WHERE channel = ?1 ORDER BY node_seq")
        .unwrap();
    let rows = stmt
        .query_map([sys.as_slice()], |r| r.get::<_, Vec<u8>>(0))
        .unwrap();
    let mut out = Vec::new();
    for raw in rows {
        let env = Envelope::decode(&raw.unwrap()).unwrap();
        if env.kind != RecordKind::ModuleChange {
            continue;
        }
        if let Ok(Payload::ModuleChange {
            module, action, by, ..
        }) = env.payload()
        {
            out.push((module, action, to_hex(&by)));
        }
    }
    out
}

// --- testy -----------------------------------------------------------------

/// **Hlavná cesta:** backup → stiahni → restore do novej knihy →
/// projekcie oboch kníh majú rovnaký checksum (D-35: rebuild z logu
/// deterministickou apply funkciou). Overí aj zhodu členov a kategórií.
#[tokio::test]
async fn f18p_backup_download_restore_checksums_match() {
    let (shared, _dir) = temp_store("roundtrip");
    let app = router_with(shared.clone());
    let (owner, tok) = make_session(&shared, "f18p-owner");
    let (_, mem_tok) = make_session(&shared, "f18p-member");
    let book = seeded_book(&app, &tok).await;
    add_member(&app, &tok, &book, "f18p-member", "member").await;
    // settings update → druhá verzie (expected_version 1)
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book}/settings"),
        Some(&tok),
        Some(json!({"expected_version": 1, "currency": "CZK"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "settings: {body}");

    // backup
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
    assert_eq!(body["record_count"].as_u64().unwrap(), 3);
    assert!(!body["encrypted"].as_bool().unwrap());
    let checksum = body["checksum"].as_str().unwrap().to_string();
    assert_eq!(checksum.len(), 64);

    // stiahni — raw bajty, magic header plaintext archívu
    let (status, bytes) = call_raw(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book}/backup/{archive_id}"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(&bytes[..16], b"MYHSN-FINBAK-1P\n");

    // restore do NOVEJ knihy (rovnaké meno → porovnateľný checksum)
    let (status, body) = call(
        &app,
        Method::POST,
        "/m/finance/books/restore",
        Some(&tok),
        Some(json!({
            "archive_id": archive_id,
            "source_book_id": book,
            "name": "Domacnost"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "restore: {body}");
    let new_book = body["book"]["book_id"].as_str().unwrap().to_string();
    assert_ne!(new_book, book, "restore musí vytvoriť NOVÚ knihu");
    assert_eq!(body["replayed"].as_u64().unwrap(), 3);

    // **rovnaký checksum projekcií** (fin_book/fin_category/fin_member)
    let c_old = book_checksum(&app, &tok, &book).await;
    let c_new = book_checksum(&app, &tok, &new_book).await;
    assert_eq!(
        c_old, c_new,
        "projekcie sa musia rovnať (checksum fin_* tabuliek)"
    );
    // (checksum archívu je BLAKE3 nad záznamami logu — iná veličina než
    //  checksum projekcie; porovnávame projekcie navzájom)
    assert_ne!(
        checksum, c_new,
        "checksum logu ≠ checksum projekcie (iné vstupy)"
    );

    // členovia novej knihy pochádzajú z logu (owner + member)
    let (status, members) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{new_book}/members"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(members["members"].as_array().unwrap().len(), 2);
    // member vidí novú knihu (členstvo prišlo z replayaného logu)
    let c_mem = book_checksum(&app, &mem_tok, &new_book).await;
    assert_eq!(c_mem, c_new);
    let _ = owner;
}

/// **Determinizmus archívu (podmienený, D-98/N2):** dva backupy toho istého
/// logu **za rovnakého stavu tabuľky `media`** sú byte-identické súbory
/// (archív neobsahuje čas ani náhodu; manifestové `attachments_*` ale
/// čítajú z `media`). Podmienku drží
/// `f18p_archive_bytes_change_when_media_changes_n2`.
#[tokio::test]
async fn f18p_backup_is_deterministic() {
    let (shared, _dir) = temp_store("determinism");
    let app = router_with(shared.clone());
    let (_, tok) = make_session(&shared, "f18p-det");
    let book = seeded_book(&app, &tok).await;

    let (_, b1) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book}/backup"),
        Some(&tok),
        Some(json!({})),
    )
    .await;
    let (_, b2) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book}/backup"),
        Some(&tok),
        Some(json!({})),
    )
    .await;
    let id1 = b1["archive_id"].as_str().unwrap().to_string();
    let id2 = b2["archive_id"].as_str().unwrap().to_string();
    assert_ne!(id1, id2, "id archívu je identifikátor uloženia, nie hash");
    assert_eq!(b1["checksum"], b2["checksum"]);

    let (s1, f1) = call_raw(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book}/backup/{id1}"),
        Some(&tok),
        None,
    )
    .await;
    let (s2, f2) = call_raw(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book}/backup/{id2}"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!((s1, s2), (StatusCode::OK, StatusCode::OK));
    assert_eq!(f1, f2, "rovnaký log → byte-identický archív");
}

/// **Šifrovanie heslom:** encrypted backup → restore so správnym heslom
/// OK (checksum sedí), so zlým → 400 `bad_password`, bez hesla → 400
/// `password_required`.
#[tokio::test]
async fn f18p_encrypted_backup_roundtrip_and_wrong_password() {
    let (shared, _dir) = temp_store("crypto");
    let app = router_with(shared.clone());
    let (_, tok) = make_session(&shared, "f18p-crypto");
    let book = seeded_book(&app, &tok).await;

    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book}/backup"),
        Some(&tok),
        Some(json!({"password": "tajne-heslo-123"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "backup: {body}");
    assert!(body["encrypted"].as_bool().unwrap());
    let archive_id = body["archive_id"].as_str().unwrap().to_string();
    let checksum = body["checksum"].as_str().unwrap().to_string();
    assert_eq!(checksum.len(), 64, "checksum archívu (hex blake3)");

    let (status, bytes) = call_raw(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book}/backup/{archive_id}"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        &bytes[..16],
        b"MYHSN-FINBAK-1E\n",
        "magic šifrovaného kontajnera"
    );

    // zlé heslo → jasná 400 chyba
    let (status, body) = call(
        &app,
        Method::POST,
        "/m/finance/books/restore",
        Some(&tok),
        Some(json!({
            "archive_id": archive_id,
            "source_book_id": book,
            "password": "zle-heslo",
            "name": "Domacnost"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "zle heslo: {body}");
    assert_eq!(body["code"].as_str().unwrap(), "bad_password");

    // bez hesla → password_required
    let (status, body) = call(
        &app,
        Method::POST,
        "/m/finance/books/restore",
        Some(&tok),
        Some(json!({"archive_id": archive_id, "source_book_id": book, "name": "Domacnost"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"].as_str().unwrap(), "password_required");

    // správne heslo → OK, checksum projekcie sedí
    let (status, body) = call(
        &app,
        Method::POST,
        "/m/finance/books/restore",
        Some(&tok),
        Some(json!({
            "archive_id": archive_id,
            "source_book_id": book,
            "password": "tajne-heslo-123",
            "name": "Domacnost"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "restore: {body}");
    let new_book = body["book"]["book_id"].as_str().unwrap().to_string();
    let c_old = book_checksum(&app, &tok, &book).await;
    let c_new = book_checksum(&app, &tok, &new_book).await;
    assert_eq!(
        c_new, c_old,
        "obnova šifrovaného archívu: projekcie sa rovnajú"
    );
}

/// **Upload archívu (hex) + tamper:** restore prijme aj priamo bajty;
/// upravený záznam → 400 `checksum_mismatch` skôr, než replay začne.
#[tokio::test]
async fn f18p_restore_from_upload_and_tamper_rejected() {
    let (shared, _dir) = temp_store("upload");
    let app = router_with(shared.clone());
    let (_, tok) = make_session(&shared, "f18p-upload");
    let book = seeded_book(&app, &tok).await;

    let (_, b) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book}/backup"),
        Some(&tok),
        Some(json!({})),
    )
    .await;
    let archive_id = b["archive_id"].as_str().unwrap().to_string();
    let (_, bytes) = call_raw(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book}/backup/{archive_id}"),
        Some(&tok),
        None,
    )
    .await;
    let hex = myhsn_core::record::to_hex(&bytes);

    // upload v poriadku → 201 (meno zadané → iné meno, iný book_id)
    let (status, body) = call(
        &app,
        Method::POST,
        "/m/finance/books/restore",
        Some(&tok),
        Some(json!({"archive_hex": hex, "name": "Obnovena kniha"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "restore upload: {body}");
    assert_eq!(body["book"]["name"].as_str().unwrap(), "Obnovena kniha");

    // tamper: prehoď jeden hex znak v zázname → checksum nesedí
    let marker = b"\"record_hex\":\"";
    let pos = bytes
        .windows(marker.len())
        .rposition(|w| w == marker)
        .expect("record_hex v archíve")
        + marker.len();
    let mut tampered = bytes.clone();
    tampered[pos] = if tampered[pos] == b'a' { b'b' } else { b'a' };
    let tam_hex = myhsn_core::record::to_hex(&tampered);
    let (status, body) = call(
        &app,
        Method::POST,
        "/m/finance/books/restore",
        Some(&tok),
        Some(json!({"archive_hex": tam_hex, "name": "Tamper"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "tamper: {body}");
    assert_eq!(body["code"].as_str().unwrap(), "checksum_mismatch");
}

/// **Práva:** member a reader ( accountant ) nespustia zálohu ani
/// nestiahnu archív (403 `not_manager`); nečlen dostane 404. Restore z
/// knižnice je od B1/M2 to isté (manager na zdrojovej knihe); hex upload
/// je naďalej právo zakladať — member v ňom nie je viazaný.
#[tokio::test]
async fn f18p_permissions_backup_and_download() {
    let (shared, _dir) = temp_store("perms");
    let app = router_with(shared.clone());
    let (_, tok) = make_session(&shared, "f18p-perm-owner");
    let (_, mem_tok) = make_session(&shared, "f18p-perm-member");
    let (_, rd_tok) = make_session(&shared, "f18p-perm-reader");
    let (_, out_tok) = make_session(&shared, "f18p-perm-outsider");
    let book = seeded_book(&app, &tok).await;
    add_member(&app, &tok, &book, "f18p-perm-member", "member").await;
    add_member(&app, &tok, &book, "f18p-perm-reader", "reader").await;

    // member/reader: zálohu nespustia
    for t in [&mem_tok, &rd_tok] {
        let (status, body) = call(
            &app,
            Method::POST,
            &format!("/m/finance/books/{book}/backup"),
            Some(t),
            Some(json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "member backup: {body}");
        assert_eq!(body["code"].as_str().unwrap(), "not_manager");
    }
    // owner vytvorí archív pre ďalšie kroky
    let (_, b) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book}/backup"),
        Some(&tok),
        Some(json!({})),
    )
    .await;
    let archive_id = b["archive_id"].as_str().unwrap().to_string();
    // member/reader: nestiahnu ho
    for t in [&mem_tok, &rd_tok] {
        let (status, body) = call_raw(
            &app,
            Method::GET,
            &format!("/m/finance/books/{book}/backup/{archive_id}"),
            Some(t),
            None,
        )
        .await;
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(status, StatusCode::FORBIDDEN, "member download: {v}");
        assert_eq!(v["code"].as_str().unwrap(), "not_manager");
    }
    // nečlen: existenciu cudzej knihy netvrdíme (404)
    let (status, _) = call_raw(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book}/backup/{archive_id}"),
        Some(&out_tok),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // B1 (M2, pozn. 1028): restore z knižnice je manager-úroveň na
    // ZDROJOVEJ knihe — member (nie manager) nesmie obnovovať archív
    // cudzej knihy (403 `not_manager`, ten istý verdikt ako backup).
    let (status, body) = call(
        &app,
        Method::POST,
        "/m/finance/books/restore",
        Some(&mem_tok),
        Some(json!({"archive_id": archive_id, "source_book_id": book, "name": "Obnova memberom"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "restore memberom: {body}");
    assert_eq!(body["code"].as_str().unwrap(), "not_manager");
    let (status, body) = call(
        &app,
        Method::POST,
        "/m/finance/books/restore",
        Some(&rd_tok),
        Some(json!({"archive_id": archive_id, "source_book_id": book, "name": "Obnova readerom"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "restore readerom: {body}");
    assert_eq!(body["code"].as_str().unwrap(), "not_manager");
    // hex upload zostáva právo zakladať: member smie obnovovať vlastný
    // upload — žiadna zdrojová kniha sa necita (bajty má v rukách)
    let (_, bytes) = call_raw(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book}/backup/{archive_id}"),
        Some(&tok),
        None,
    )
    .await;
    let hex = to_hex(&bytes);
    let (status, body) = call(
        &app,
        Method::POST,
        "/m/finance/books/restore",
        Some(&mem_tok),
        Some(json!({"archive_hex": hex, "name": "Obnova memberom"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "restore memberom (upload): {body}");
}

/// **Audit:** po stiahnutí existuje záznam `ModuleChange` (kto, kedy,
/// ktorý archív) — a rovnako po vytvorení zálohy a obnove. Heslo sa v
/// audite nikdy neobjaví.
#[tokio::test]
async fn f18p_audit_records_for_backup_download_restore() {
    let (shared, _dir) = temp_store("audit");
    let app = router_with(shared.clone());
    let (owner, tok) = make_session(&shared, "f18p-audit-owner");
    let book = seeded_book(&app, &tok).await;

    let (_, b) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book}/backup"),
        Some(&tok),
        Some(json!({"password": "audit-heslo"})),
    )
    .await;
    let archive_id = b["archive_id"].as_str().unwrap().to_string();
    call_raw(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book}/backup/{archive_id}"),
        Some(&tok),
        None,
    )
    .await;
    let (_, r) = call(
        &app,
        Method::POST,
        "/m/finance/books/restore",
        Some(&tok),
        Some(json!({"archive_id": archive_id, "source_book_id": book, "password": "audit-heslo", "name": "Audit obnova"})),
    )
    .await;
    let new_book = r["book"]["book_id"].as_str().unwrap().to_string();

    let audits = module_audits(&shared);
    let owner_hex = to_hex(&owner);
    let has = |prefix: &str| {
        audits.iter().any(|(module, action, by)| {
            module == "finance" && action.starts_with(prefix) && by == &owner_hex
        })
    };
    assert!(
        has(&format!("backup:{book}:{archive_id}:")),
        "audit backup: {audits:?}"
    );
    assert!(
        has(&format!("backup_download:{book}:{archive_id}:")),
        "audit stiahnutia: {audits:?}"
    );
    assert!(
        has(&format!("restore:{book}:{archive_id}:{new_book}:")),
        "audit obnovy: {audits:?}"
    );
    // heslo NIKAM v audite
    assert!(
        !audits
            .iter()
            .any(|(_, action, _)| action.contains("audit-heslo")),
        "heslo sa nesmie objaviť v audite"
    );
}

/// **Obnova nezmení zdrojovú knihu:** checksum, verzia aj dĺžka logu
/// zdroja sú pred a po obnove identické.
#[tokio::test]
async fn f18p_restore_does_not_touch_source_book() {
    let (shared, _dir) = temp_store("nosource");
    let app = router_with(shared.clone());
    let (_, tok) = make_session(&shared, "f18p-nosrc");
    let book = seeded_book(&app, &tok).await;
    make_session(&shared, "f18p-nosrc-m");
    add_member(&app, &tok, &book, "f18p-nosrc-m", "reader").await;

    let c_before = book_checksum(&app, &tok, &book).await;
    let (_, b) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book}/backup"),
        Some(&tok),
        Some(json!({})),
    )
    .await;
    let archive_id = b["archive_id"].as_str().unwrap().to_string();
    let (_, r) = call(
        &app,
        Method::POST,
        "/m/finance/books/restore",
        Some(&tok),
        Some(json!({"archive_id": archive_id, "source_book_id": book})),
    )
    .await;
    assert_eq!(r["book"]["name"].as_str().unwrap(), "Domacnost (obnova)");
    let c_after = book_checksum(&app, &tok, &book).await;
    assert_eq!(c_before, c_after, "zdrojová kniha sa nesmie meniť");

    // 2× restore téhož archívu: derivované op_id sú per-nová-kniha,
    // globálna idempotencia fin_applied_op sa nezasekne (D-35)
    let (_, r2) = call(
        &app,
        Method::POST,
        "/m/finance/books/restore",
        Some(&tok),
        Some(json!({"archive_id": archive_id, "source_book_id": book, "name": "Domacnost"})),
    )
    .await;
    assert_eq!(r2["replayed"].as_u64().unwrap(), 2);
    let new2 = r2["book"]["book_id"].as_str().unwrap().to_string();
    let c_new2 = book_checksum(&app, &tok, &new2).await;
    assert_eq!(c_new2, c_before, "druhá obnova má ten istý checksum");
}

/// **Vypnutý modul:** aj nové routy F18p kryje `module_gate` (404
/// `module_disabled`) — zoznam `finance::ROUTES` je jediný zdroj.
#[tokio::test]
async fn f18p_new_routes_are_gated_when_module_disabled() {
    let (shared, _dir) = temp_store("gate");
    let mut map = std::collections::HashMap::new();
    map.insert(
        "finance".to_string(),
        node::modules::ModuleEntry {
            enabled: false,
            limits: Default::default(),
        },
    );
    let app = node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-f18p-gate-media")),
        node::calls::CallsState::off(shared.clone()),
        &node::cors::HttpConfig::default(),
        std::sync::Arc::new(node::roles::AuthConfig::default()),
        node::modules::ModulesConfig(map),
        std::sync::Arc::new(node::caps::CreateGate::new(node::caps::ChannelsConfig::default())),
    );
    for (path, method) in finance::ROUTES {
        if !path.contains("backup") && !path.contains("restore") {
            continue;
        }
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method.clone())
                    .uri(*path)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{method} {path}");
        let bytes = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        assert_eq!(
            &bytes[..],
            br#"{"error":"module_disabled"}"#.as_ref(),
            "{method} {path}"
        );
    }
}

// --- stráže B2 (verdikt M2, pozn. 1028: 0 výskytov → doplnené) --------------

/// owner backup + stiahnuté bajty archívu — spoločný základ testov stráží.
async fn backup_bytes(app: &axum::Router, tok: &str, book: &str) -> (String, Vec<u8>) {
    let (_, b) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book}/backup"),
        Some(tok),
        Some(json!({})),
    )
    .await;
    let archive_id = b["archive_id"].as_str().unwrap().to_string();
    let (_, bytes) = call_raw(
        app,
        Method::GET,
        &format!("/m/finance/books/{book}/backup/{archive_id}"),
        Some(tok),
        None,
    )
    .await;
    (archive_id, bytes)
}

/// BLAKE3 nad kanonickým poradím záznamov — recept z hlavičky modulu
/// (`myhsn-fin-archive-records-v1\n`, per záznam seq 8B LE ‖ raw ‖ `\x1e`).
/// Test si ho prepočítava, aby tampernutý archív **prešiel** checksumom a
/// stráž pod testom musela udrieť sama (nie `checksum_mismatch`).
fn archive_checksum(records: &[(u64, Vec<u8>)]) -> String {
    let mut h = blake3::Hasher::new();
    h.update(b"myhsn-fin-archive-records-v1\n");
    for (seq, raw) in records {
        h.update(&seq.to_le_bytes());
        h.update(raw);
        h.update(b"\x1e");
    }
    h.finalize().to_hex().to_string()
}

/// Obálka archívu: magic + upravený JSON (kánony nie je potrebné držať —
/// checksum pokrýva záznamy, nie text JSON).
fn wrap_archive(v: &Value) -> Vec<u8> {
    let mut out = b"MYHSN-FINBAK-1P\n".to_vec();
    out.extend_from_slice(&serde_json::to_vec(v).unwrap());
    out
}

/// **B1 (M2, pozn. 1028):** restore z knižnice je strážený na **zdrojovej**
/// knihe — `read_archive` sám o sebe je len `fs::read`. Nečlen dostane 404
/// `book_not_found` (existenciu cudzej knihy netvrdíme), member 403
/// `not_manager` (manager-úroveň je zámerná: rebuild projekcie zdroja).
/// Owner obnovu zablokovaná nie je (regresia).
#[tokio::test]
async fn f18p_restore_foreign_source_book_rejected() {
    let (shared, _dir) = temp_store("b1src");
    let app = router_with(shared.clone());
    let (_, tok) = make_session(&shared, "f18p-b1-owner");
    let (_, mem_tok) = make_session(&shared, "f18p-b1-member");
    let (_, out_tok) = make_session(&shared, "f18p-b1-outsider");
    let book = seeded_book(&app, &tok).await;
    add_member(&app, &tok, &book, "f18p-b1-member", "member").await;
    let (archive_id, _) = backup_bytes(&app, &tok, &book).await;

    // nečlen: 404 — ani nevieme, či kniha/archív existujú
    let (status, body) = call(
        &app,
        Method::POST,
        "/m/finance/books/restore",
        Some(&out_tok),
        Some(json!({"archive_id": archive_id, "source_book_id": book, "name": "Cudzia obnova"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "neclen restore: {body}");
    assert_eq!(body["code"].as_str().unwrap(), "book_not_found");

    // member (nie manager): 403 not_manager — ten istý verdikt ako backup
    let (status, body) = call(
        &app,
        Method::POST,
        "/m/finance/books/restore",
        Some(&mem_tok),
        Some(json!({"archive_id": archive_id, "source_book_id": book, "name": "Cudzia obnova"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "member restore: {body}");
    assert_eq!(body["code"].as_str().unwrap(), "not_manager");

    // regresia: owner (manager-úroveň spĺňa) obnovu zvládne
    let (status, body) = call(
        &app,
        Method::POST,
        "/m/finance/books/restore",
        Some(&tok),
        Some(json!({"archive_id": archive_id, "source_book_id": book, "name": "Owner obnova"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "owner restore: {body}");
}

/// **Stráž `source_book_required`:** `archive_id` bez `source_book_id` →
/// 400 — handler nevie, pod ktorou knihou hľadať, a nesmie hádať.
#[tokio::test]
async fn f18p_restore_source_book_required_rejected() {
    let (shared, _dir) = temp_store("srcbook");
    let app = router_with(shared.clone());
    let (_, tok) = make_session(&shared, "f18p-srcreq");
    let book = seeded_book(&app, &tok).await;
    let (archive_id, _) = backup_bytes(&app, &tok, &book).await;

    let (status, body) = call(
        &app,
        Method::POST,
        "/m/finance/books/restore",
        Some(&tok),
        Some(json!({"archive_id": archive_id, "name": "Bez zdroja"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "bez zdroja: {body}");
    assert_eq!(body["code"].as_str().unwrap(), "source_book_required");
}

/// **Stráž `archive_format_unsupported`:** `format_version` ≠ 1 → 400 s
/// týmto kódom. Iné **magic bytes** (nie `MYHSN-FINBAK-1P`/`1E`) je iná
/// stráž — 400 `invalid_archive` (kód rozlišuje „nie je to archív“ od
/// „nepodporovaná verzia archívu“; obe vetvy kryté).
#[tokio::test]
async fn f18p_archive_format_unsupported_and_bad_magic_rejected() {
    let (shared, _dir) = temp_store("fmtver");
    let app = router_with(shared.clone());
    let (_, tok) = make_session(&shared, "f18p-fmt");
    let book = seeded_book(&app, &tok).await;
    let (_, bytes) = backup_bytes(&app, &tok, &book).await;
    assert_eq!(&bytes[..16], b"MYHSN-FINBAK-1P\n");

    // (a) format_version 2 → archive_format_unsupported
    let mut v: Value = serde_json::from_slice(&bytes[16..]).unwrap();
    v["format_version"] = json!(2);
    let (status, body) = call(
        &app,
        Method::POST,
        "/m/finance/books/restore",
        Some(&tok),
        Some(json!({"archive_hex": to_hex(&wrap_archive(&v)), "name": "Format v2"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "format version: {body}");
    assert_eq!(body["code"].as_str().unwrap(), "archive_format_unsupported");

    // (b) iná magic hlavička → invalid_archive
    let mut bad_magic = bytes.clone();
    bad_magic[..16].copy_from_slice(b"NOTANARCHIVE-XX!");
    let (status, body) = call(
        &app,
        Method::POST,
        "/m/finance/books/restore",
        Some(&tok),
        Some(json!({"archive_hex": to_hex(&bad_magic), "name": "Zla magic"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "zla magic: {body}");
    assert_eq!(body["code"].as_str().unwrap(), "invalid_archive");
}

/// **Stráž `projection_version_too_new`:** archív z novejšej projekcie,
/// než pozná binárka → 400 skôr, než sa začne replay (checksum záznamov
/// ostáva platný — stráž musí udrieť sama).
#[tokio::test]
async fn f18p_restore_projection_version_too_new_rejected() {
    let (shared, _dir) = temp_store("projver");
    let app = router_with(shared.clone());
    let (_, tok) = make_session(&shared, "f18p-proj");
    let book = seeded_book(&app, &tok).await;
    let (_, bytes) = backup_bytes(&app, &tok, &book).await;
    let mut v: Value = serde_json::from_slice(&bytes[16..]).unwrap();
    assert_eq!(
        v["projection_version"].as_i64().unwrap(),
        finance::FIN_PROJECTION_VERSION,
        "archív zodpovedá projekcii binárky"
    );
    v["projection_version"] = json!(finance::FIN_PROJECTION_VERSION + 7);

    let (status, body) = call(
        &app,
        Method::POST,
        "/m/finance/books/restore",
        Some(&tok),
        Some(json!({"archive_hex": to_hex(&wrap_archive(&v)), "name": "Nova projekcia"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "proj verzia: {body}");
    assert_eq!(body["code"].as_str().unwrap(), "projection_version_too_new");
}

/// **Stráž `archive_foreign_op`:** operácia v archíve s `book_id` iným,
/// než deklaruje `book_meta.book_id` archívu → 400. Checksum sa prepočíta
/// nad upraveným záznamom, aby archív prešiel checksumovou fázou a stráž
/// musela udrieť v replayi (nie `checksum_mismatch`).
#[tokio::test]
async fn f18p_restore_foreign_op_rejected() {
    let (shared, _dir) = temp_store("foreignop");
    let app = router_with(shared.clone());
    let (_, tok) = make_session(&shared, "f18p-fop");
    let book = seeded_book(&app, &tok).await;
    let (_, bytes) = backup_bytes(&app, &tok, &book).await;
    let mut v: Value = serde_json::from_slice(&bytes[16..]).unwrap();

    // cudzie UUID (rovnakej dlzky → CBOR string v obalke zostava decodovatelny)
    let foreign = "00000000-0000-4000-8000-0000000000f1";
    let mut records: Vec<(u64, Vec<u8>)> = Vec::new();
    for (i, r) in v["records"].as_array().unwrap().iter().enumerate() {
        let seq = r["seq"].as_u64().unwrap();
        let mut raw = myhsn_core::record::from_hex(r["record_hex"].as_str().unwrap()).unwrap();
        if i == 0 {
            // prvý záznam (book_create): book_id v op JSON nahradí cudzím UUID
            let pos = raw
                .windows(book.len())
                .position(|w| w == book.as_bytes())
                .expect("book_id UUID v zázname");
            raw[pos..pos + book.len()].copy_from_slice(foreign.as_bytes());
        }
        records.push((seq, raw));
    }
    // patch record_hex + checksum → checksum fáza prejde, replay musí odmietnuť
    v["records"] = Value::Array(
        records
            .iter()
            .map(|(seq, raw)| json!({"seq": seq, "record_hex": to_hex(raw)}))
            .collect(),
    );
    v["checksum"] = json!(archive_checksum(&records));

    let (status, body) = call(
        &app,
        Method::POST,
        "/m/finance/books/restore",
        Some(&tok),
        Some(json!({"archive_hex": to_hex(&wrap_archive(&v)), "name": "Foreign op"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "foreign op: {body}");
    assert_eq!(body["code"].as_str().unwrap(), "archive_foreign_op");
}

/// **Stráž `payload_too_large` (B4):** archív nad `MAX_ARCHIVE_BYTES`
/// (64 MiB) → 413 v coded obálke. Súbor sa píše priamo do knižnice cez
/// `write_archive`: hex upload k stráži nedosiahne (telové maximum axumu
/// 2 MiB odmietne skôr, než handler vôbec začne).
#[tokio::test]
async fn f18p_restore_archive_too_large_rejected() {
    let (shared, _dir) = temp_store("toolarge");
    let app = router_with(shared.clone());
    let (_, tok) = make_session(&shared, "f18p-big");
    let book = seeded_book(&app, &tok).await;

    // WI 95: konštanta je `pub` v `finance_backup.rs` — test sa viaže na ňu,
    // nie na magické číslo (a rovnaká konštanta ide do `limit_bytes`).
    use node::modules::finance_backup::MAX_ARCHIVE_BYTES;
    let fake_id = "f18e0000-0000-4000-8000-000000000001";
    let mut big = b"MYHSN-FINBAK-1P\n".to_vec();
    big.resize(MAX_ARCHIVE_BYTES + 1, b'p');
    {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        node::modules::finance_backup::write_archive(&s, &book, fake_id, &big).unwrap();
    }

    let (status, body) = call_raw(
        &app,
        Method::POST,
        "/m/finance/books/restore",
        Some(&tok),
        Some(json!({"archive_id": fake_id, "source_book_id": book, "name": "Velka obnova"})),
    )
    .await;
    let text = String::from_utf8_lossy(&body).to_string();
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "too large: {text}");
    // M2 (pozn. 1028): stráž sa zasahuje MENOM chybového kódu — guard je
    // coded forma `{"error": ..., "code": "payload_too_large"}` (rovnako
    // ako ostatné archívové stráže).
    let v: Value = serde_json::from_slice(&body).expect("JSON chyba");
    assert_eq!(
        v["code"].as_str().unwrap(),
        "payload_too_large",
        "meno stráže v odpovedi: {text}"
    );
    // **WI 95 b3:** obálka nesie aj `limit_bytes` = strop, ktorý skutočne
    // zasiahol. Stráž v handleri hlási SVOJ strop archívu, nie globálny
    // strop tela — a obálková vrstva ju neprepisuje (príznak obálky).
    assert_eq!(
        v["limit_bytes"].as_u64(),
        Some(MAX_ARCHIVE_BYTES as u64),
        "limit_bytes v obálke archívovej stráže: {text}"
    );
    assert!(text.contains("prevyšuje"), "text chyby: {text}");
}

// --- D-82 (WI 67): aditívny manifest + `missing_attachments` ----------------

/// **D-82, prázdny prípad:** manifest hlási prílohy **aditívne** —
/// `attachments_excluded: true`, počty **0 ako reťazce** (D-68: na drôte
/// nikdy JSON číslo, žiadny float). `format_version` ostáva **1**: archív
/// v1 sa neláme, žiadna verzia 2, žiadna migrácia.
#[tokio::test]
async fn f18p_manifest_declares_excluded_attachments_d82() {
    let (shared, _dir) = temp_store("d82-empty");
    let app = router_with(shared.clone());
    let (_, tok) = make_session(&shared, "f18p-d82-empty");
    let book = seeded_book(&app, &tok).await;
    let (_, bytes) = backup_bytes(&app, &tok, &book).await;
    let v: Value = serde_json::from_slice(&bytes[16..]).expect("JSON archívu");

    assert_eq!(
        v["format_version"].as_i64(),
        Some(1),
        "D-82: formát archívu ostáva v1"
    );
    assert_eq!(
        v["attachments_excluded"].as_bool(),
        Some(true),
        "archív v1 VŽDY vylučuje prílohy — manifest to musí povedať: {v}"
    );
    // D-68: počet aj veľkosť sú reťazce, NIE JSON čísla
    assert_eq!(
        v["attachments_count"].as_str(),
        Some("0"),
        "počet príloh musí byť reťazec (D-68): {v}"
    );
    assert_eq!(
        v["attachments_bytes"].as_str(),
        Some("0"),
        "bajty príloh musia byť reťazec (D-68): {v}"
    );
    assert!(
        v["attachments_count"].as_u64().is_none() && v["attachments_bytes"].as_u64().is_none(),
        "D-68: JSON číslo na drôte: {v}"
    );
    // aditivita: staré polia manifestu nie sú dotknuté
    assert_eq!(
        v["record_count"].as_u64(),
        Some(1),
        "staré pole manifestu musí ostať (seeded_book = 1 záznam logu)"
    );
    assert_eq!(v["checksum"].as_str().unwrap().len(), 64);
    assert!(v["records"].is_array());
}

/// **D-82: aditivita je skutočná, nie tvrdenie.** Archív bez aditívnych
/// polí (build pred týmto rezom) sa musí načítať **a obnoviť** bez chyby.
/// `checksum` archívu pokrýva len záznamy logu, preto odstránenie polí
/// mení manifest, nie súčet — a obnova je aj tak platná.
#[tokio::test]
async fn f18p_old_archive_without_attachment_fields_still_restores_d82() {
    let (shared, _dir) = temp_store("d82-old");
    let app = router_with(shared.clone());
    let (_, tok) = make_session(&shared, "f18p-d82-old");
    let book = seeded_book(&app, &tok).await;
    let (_, bytes) = backup_bytes(&app, &tok, &book).await;
    let mut v: Value = serde_json::from_slice(&bytes[16..]).expect("JSON archívu");

    // simuluj archív z pred-D-82 buildu: aditívne polia v ňom nie sú
    let obj = v.as_object_mut().unwrap();
    for k in [
        "attachments_excluded",
        "attachments_count",
        "attachments_bytes",
    ] {
        assert!(
            obj.remove(k).is_some(),
            "manifest musí pole `{k}` niesť, inak tento test nesimuluje starý archív"
        );
    }

    let (status, body) = call(
        &app,
        Method::POST,
        "/m/finance/books/restore",
        Some(&tok),
        Some(json!({"archive_hex": to_hex(&wrap_archive(&v)), "name": "Domacnost"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "starý archív (bez aditívnych polí) sa musí obnoviť — aditivita: {body}"
    );
    assert_eq!(body["replayed"].as_u64(), Some(1), "seeded_book = 1 záznam logu");
    // odpoveď obnovy hlási chýbajúce prílohy aj pri starom archíve: počty
    // nevznikajú z manifestu (ten ich nemá), ale z logu + tabuľky `media`
    let ma = &body["missing_attachments"];
    assert_eq!(ma["attachments_excluded"].as_bool(), Some(true), "missing_attachments: {body}");
    assert_eq!(ma["attachments_count"].as_str(), Some("0"), "missing_attachments: {body}");
    assert_eq!(ma["attachments_bytes"].as_str(), Some("0"), "missing_attachments: {body}");

    // obnovena kniha je plnohodnotná — rovnaká projekcia ako zdroj
    let new_book = body["book"]["book_id"].as_str().unwrap().to_string();
    let c_old = book_checksum(&app, &tok, &book).await;
    let c_new = book_checksum(&app, &tok, &new_book).await;
    assert_eq!(c_old, c_new, "obnova starého archívu musí dať tú istú projekciu");
}

/// **D-82: počty nie sú konštanta 0.** Knižnica uzla (tabuľka `media`,
/// D-33) má dve prílohy, na ktoré log odkazuje → manifest aj odpoveď
/// obnovy musia sedieť s reálnymi veľkosťami. Log s odkazom dostavíme
/// archívom (hex upload), lebo F18g prílohy ešte nezapisujú — tým je
/// dôkaz, že inventár číta skutočný obsah logu a knižnice. **D-98 (N3):**
/// obnovovaný archív nesie v manifeste `(2, 3500)` — presne čo by doň
/// napísal zálohovací uzol s týmito blobmi; odpoveď obnovy číta z
/// manifestu, nie z lokálnej knižnice.
#[tokio::test]
async fn f18p_attachments_in_node_library_are_reported_d82() {
    let (shared, _dir) = temp_store("d82-att");
    let app = router_with(shared.clone());
    let (owner, tok) = make_session(&shared, "f18p-d82-att");
    let book = seeded_book(&app, &tok).await;

    // účet, aby `txn_create` prešiel replayom (archív musí byť platný)
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book}/accounts"),
        Some(&tok),
        Some(json!({"name": "Bežný", "type": "checking", "currency": "EUR", "initial_balance": "10.00"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "účet: {body}");
    let account_id = body["account_id"].as_str().unwrap().to_string();

    // dve prílohy v knižnici uzla — `media.id` je hex 32 B (D-33)
    let m1 = "a1".repeat(32);
    let m2 = "b2".repeat(32);
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let t = now() as i64;
        s.insert_media(&m1, &owner, 1000, &[1u8; 32], t, t + 3600).unwrap();
        s.insert_media(&m2, &owner, 2500, &[2u8; 32], t, t + 3600).unwrap();
    }

    // archív knihy + jeden záznam navyše, ktorý na prílohy odkazuje
    let (_, bytes) = backup_bytes(&app, &tok, &book).await;
    let mut v: Value = serde_json::from_slice(&bytes[16..]).expect("JSON archívu");
    let mut records: Vec<(u64, Vec<u8>)> = v["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["seq"].as_u64().unwrap(),
                myhsn_core::record::from_hex(r["record_hex"].as_str().unwrap()).unwrap(),
            )
        })
        .collect();
    // kanál prevezmeme zo stampu existujúceho záznamu (obnova podpis
    // neoveruje, ale obálka musí byť korektná a patrí do toho istého kanála)
    let ch = Envelope::decode(&records[0].1).unwrap().stamp.channel;
    let next_seq = records.iter().map(|(s, _)| *s).max().unwrap() + 1;
    let op = json!({
        "op_id": "11111111-1111-4111-8111-111111111111",
        "type": "txn_create",
        "book_id": book,
        "ts": 1_700_000_000,
        "by": to_hex(&owner),
        "data": {
            "tx_id": "22222222-2222-4222-8222-222222222222",
            "account_id": account_id,
            "date": "2026-01-05",
            "amount": "10.00",
            "attachment_ids": [m1, m2],
        },
    })
    .to_string();
    let env = Envelope::build(
        &[7u8; 32],
        &Payload::FinOp { op },
        myhsn_core::record::NodeStamp::new(ch, 0, next_seq, [9u8; 32]),
        b"salt",
        None,
    );
    records.push((next_seq, env.encode()));
    v["records"] = Value::Array(
        records
            .iter()
            .map(|(seq, raw)| json!({"seq": seq, "record_hex": to_hex(raw)}))
            .collect(),
    );
    // checksum prepočítame, aby archív prešiel checksumovou fázou a
    // stráž pod testom musela udrieť sama (nie `checksum_mismatch`)
    v["checksum"] = json!(archive_checksum(&records));
    // **D-98 (N3):** manifest nesie `(2, 3500)` — čísla, ktoré by do archívu
    // napísal zálohovací uzol s týmito dvoma blobmi. Restore ich číta
    // z manifestu, nie z lokálnej knižnice.
    v["attachments_count"] = json!("2");
    v["attachments_bytes"] = json!("3500");

    let (status, body) = call(
        &app,
        Method::POST,
        "/m/finance/books/restore",
        Some(&tok),
        Some(json!({"archive_hex": to_hex(&wrap_archive(&v)), "name": "Obnova s prilohami"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "obnova s prílohami: {body}");
    let ma = &body["missing_attachments"];
    assert_eq!(ma["attachments_excluded"].as_bool(), Some(true), "missing_attachments: {body}");
    assert_eq!(
        ma["attachments_count"].as_str(),
        Some("2"),
        "dve prílohy v knižnici musia byť hlásené: {body}"
    );
    assert_eq!(
        ma["attachments_bytes"].as_str(),
        Some("3500"),
        "1000 + 2500 B z tabuľky media: {body}"
    );

    // manifest zálohy obnovenej knihy sedí s odpovedou obnovy — jeden zdroj,
    // jeden význam (žiadne dve interpretácie toho istého čísla)
    let new_book = body["book"]["book_id"].as_str().unwrap().to_string();
    let (_, bytes2) = backup_bytes(&app, &tok, &new_book).await;
    let m: Value = serde_json::from_slice(&bytes2[16..]).expect("JSON archívu");
    assert_eq!(m["attachments_excluded"].as_bool(), Some(true));
    assert_eq!(m["attachments_count"].as_str(), Some("2"), "manifest: {m}");
    assert_eq!(m["attachments_bytes"].as_str(), Some("3500"), "manifest: {m}");
}

/// **D-98 (N3): obnova na cudzom uzli hlási count/bytes z MANIFESTU.**
/// Archív vytvoril uzol A, ktorý mal v knižnici dva bloby (1000 + 2500 B)
/// — manifest nesie `(2, 3500)`. Uzol B ich nemá (žiadne `media` rows).
/// Odpoveď obnovy musí hlásiť čísla z manifestu: keby restore počítal
/// `bytes` nad lokálnou knižnicou B (pôvodné správanie, N3), dostaneme
/// `attachments_bytes: "0"` — N príloh neznámej veľkosti by to tvrdilo,
/// že „nič netreba siahnuť“. Tvar odpovede sa nemení (trojica polí,
/// reťazce — D-68).
#[tokio::test]
async fn f18p_restore_on_foreign_node_reports_manifest_counts_n3() {
    // --- uzol A: kniha + účet + dva bloby, archív s odkazmi v logu -------
    let (shared_a, _dir_a) = temp_store("n3-src");
    let app_a = router_with(shared_a.clone());
    let (owner_a, tok_a) = make_session(&shared_a, "f18p-n3-src");
    let book = seeded_book(&app_a, &tok_a).await;
    let (status, body) = call(
        &app_a,
        Method::POST,
        &format!("/m/finance/books/{book}/accounts"),
        Some(&tok_a),
        Some(json!({"name": "Bežný", "type": "checking", "currency": "EUR", "initial_balance": "10.00"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "účet: {body}");
    let account_id = body["account_id"].as_str().unwrap().to_string();
    let m1 = "c3".repeat(32);
    let m2 = "d4".repeat(32);
    {
        let mut s = shared_a.lock().unwrap_or_else(|p| p.into_inner());
        let t = now() as i64;
        s.insert_media(&m1, &owner_a, 1000, &[1u8; 32], t, t + 3600).unwrap();
        s.insert_media(&m2, &owner_a, 2500, &[2u8; 32], t, t + 3600).unwrap();
    }
    // archív tak, ako by ho napísal uzol A: log s odkazmi + manifest (2, 3500)
    let (_, bytes) = backup_bytes(&app_a, &tok_a, &book).await;
    let mut v: Value = serde_json::from_slice(&bytes[16..]).expect("JSON archívu");
    let mut records: Vec<(u64, Vec<u8>)> = v["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["seq"].as_u64().unwrap(),
                myhsn_core::record::from_hex(r["record_hex"].as_str().unwrap()).unwrap(),
            )
        })
        .collect();
    let ch = Envelope::decode(&records[0].1).unwrap().stamp.channel;
    let next_seq = records.iter().map(|(s, _)| *s).max().unwrap() + 1;
    let op = json!({
        "op_id": "33333333-3333-4333-8333-333333333333",
        "type": "txn_create",
        "book_id": book,
        "ts": 1_700_000_000,
        "by": to_hex(&owner_a),
        "data": {
            "tx_id": "44444444-4444-4444-8444-444444444444",
            "account_id": account_id,
            "date": "2026-01-06",
            "amount": "12.50",
            "attachment_ids": [m1, m2],
        },
    })
    .to_string();
    let env = Envelope::build(
        &[7u8; 32],
        &Payload::FinOp { op },
        myhsn_core::record::NodeStamp::new(ch, 0, next_seq, [9u8; 32]),
        b"salt",
        None,
    );
    records.push((next_seq, env.encode()));
    v["records"] = Value::Array(
        records
            .iter()
            .map(|(seq, raw)| json!({"seq": seq, "record_hex": to_hex(raw)}))
            .collect(),
    );
    v["checksum"] = json!(archive_checksum(&records));
    v["attachments_count"] = json!("2");
    v["attachments_bytes"] = json!("3500");
    let archive = wrap_archive(&v);

    // --- uzol B: cudzia úložňa, prázdna knižnica `media` ------------------
    let (shared_b, _dir_b) = temp_store("n3-foreign");
    let app_b = router_with(shared_b.clone());
    let (_, tok_b) = make_session(&shared_b, "f18p-n3-foreign");
    let (status, body) = call(
        &app_b,
        Method::POST,
        "/m/finance/books/restore",
        Some(&tok_b),
        Some(json!({"archive_hex": to_hex(&archive), "name": "Cudzía obnova"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "obnova na cudzom uzli: {body}");
    // book_create + account_create + txn_create
    assert_eq!(body["replayed"].as_u64(), Some(3), "replay na uzli B: {body}");
    let ma = &body["missing_attachments"];
    assert_eq!(ma["attachments_excluded"].as_bool(), Some(true), "missing_attachments: {body}");
    assert_eq!(
        ma["attachments_count"].as_str(),
        Some("2"),
        "cudzí uzol musí hlásiť počet z MANIFESTU (D-98): {body}"
    );
    assert_eq!(
        ma["attachments_bytes"].as_str(),
        Some("3500"),
        "cudzí uzol musí hlásiť bajty z MANIFESTU, nie \"0\" z prázdnej lokálnej knižnice (D-98): {body}"
    );
    // tvar odpovede sa D-98 nemení: žiadne nové kľúče, trojica polí
    assert_eq!(ma.as_object().unwrap().len(), 3, "missing_attachments ostáva trojica: {ma}");
    // replay na cudzom uzli prebehol — projekcia je čistá funkcia logu
    assert_eq!(body["book"]["name"].as_str(), Some("Cudzía obnova"), "book: {body}");
}

/// **D-98 (N2): determinizmus archívu je podmienený tabuľkou `media`, nie
/// len logom.** Medzi dva backupy toho istého logu vložíme `media` záznam,
/// na ktorý log odkazuje → archívy sa **líšia bajtmi** (manifest
/// `attachments_bytes` rastie), hoci `checksum` logu ani checksum knihy
/// (projekcie) sa nezmenili. Bez tohto testu by bezpodmienečný sľub
/// „rovnaký log → byte-identický archív“ bol nepravdivý: F18g prílohy +
/// D-33 TTL expirácia menia inventár medzi zálohami.
#[tokio::test]
async fn f18p_archive_bytes_change_when_media_changes_n2() {
    let (shared, _dir) = temp_store("n2-media");
    let app = router_with(shared.clone());
    let (owner, tok) = make_session(&shared, "f18p-n2-media");
    let book = seeded_book(&app, &tok).await;
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book}/accounts"),
        Some(&tok),
        Some(json!({"name": "Bežný", "type": "checking", "currency": "EUR", "initial_balance": "10.00"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "účet: {body}");
    let account_id = body["account_id"].as_str().unwrap().to_string();

    // log s odkazom na prílohu dostaneme obnovou hex archívu (F18g ešte
    // nezapisuje odkazy cez API); blob m1 v knižnici zatiaľ NIE JE
    let m1 = "e5".repeat(32);
    let (_, bytes) = backup_bytes(&app, &tok, &book).await;
    let mut v: Value = serde_json::from_slice(&bytes[16..]).expect("JSON archívu");
    let mut records: Vec<(u64, Vec<u8>)> = v["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["seq"].as_u64().unwrap(),
                myhsn_core::record::from_hex(r["record_hex"].as_str().unwrap()).unwrap(),
            )
        })
        .collect();
    let ch = Envelope::decode(&records[0].1).unwrap().stamp.channel;
    let next_seq = records.iter().map(|(s, _)| *s).max().unwrap() + 1;
    let op = json!({
        "op_id": "55555555-5555-4555-8555-555555555555",
        "type": "txn_create",
        "book_id": book,
        "ts": 1_700_000_001,
        "by": to_hex(&owner),
        "data": {
            "tx_id": "66666666-6666-4666-8666-666666666666",
            "account_id": account_id,
            "date": "2026-01-07",
            "amount": "7.00",
            "attachment_ids": [m1],
        },
    })
    .to_string();
    let env = Envelope::build(
        &[7u8; 32],
        &Payload::FinOp { op },
        myhsn_core::record::NodeStamp::new(ch, 0, next_seq, [9u8; 32]),
        b"salt",
        None,
    );
    records.push((next_seq, env.encode()));
    v["records"] = Value::Array(
        records
            .iter()
            .map(|(seq, raw)| json!({"seq": seq, "record_hex": to_hex(raw)}))
            .collect(),
    );
    v["checksum"] = json!(archive_checksum(&records));
    let (status, body) = call(
        &app,
        Method::POST,
        "/m/finance/books/restore",
        Some(&tok),
        Some(json!({"archive_hex": to_hex(&wrap_archive(&v)), "name": "N2 kniha"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "restore: {body}");
    let n2book = body["book"]["book_id"].as_str().unwrap().to_string();
    let c_before = book_checksum(&app, &tok, &n2book).await;

    // backup 1: blob v knižnici nie je → inventár (1, 0)
    let (id1, f1) = backup_bytes(&app, &tok, &n2book).await;
    let m1v: Value = serde_json::from_slice(&f1[16..]).expect("JSON archívu");
    assert_eq!(m1v["attachments_count"].as_str(), Some("1"), "manifest 1: {m1v}");
    assert_eq!(m1v["attachments_bytes"].as_str(), Some("0"), "manifest 1: {m1v}");

    // MEDZI backupy pribudne media row (predtým neexistujúci/expirovaný)
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let t = now() as i64;
        s.insert_media(&m1, &owner, 4242, &[3u8; 32], t, t + 3600).unwrap();
    }

    // backup 2: ten istý log, iná `media` → archív SA LÍŠI bajtmi.
    // Presne toto je podmienka determinizmu (D-98/N2): bezpodmienečný
    // sľub „rovnaký log → byte-identický archív“ by bol nepravdivý.
    let (id2, f2) = backup_bytes(&app, &tok, &n2book).await;
    assert_ne!(id1, id2, "id archívu je identifikátor uloženia");
    assert_ne!(
        f1, f2,
        "zmena `media` medzi backupmi MUSÍ meniť bajty archívu — determinizmus je podmienený (D-98/N2)"
    );
    let m2v: Value = serde_json::from_slice(&f2[16..]).expect("JSON archívu");
    assert_eq!(m2v["attachments_bytes"].as_str(), Some("4242"), "manifest 2: {m2v}");

    // `checksum` archívu pokrýva len log → sedí naďalej; checksum KNIHY
    // (projekcie) sa zmenou `media` vôbec nezmení
    assert_eq!(
        m1v["checksum"].as_str(),
        m2v["checksum"].as_str(),
        "checksum logu sa zmenou media nemení"
    );
    let c_after = book_checksum(&app, &tok, &n2book).await;
    assert_eq!(c_before, c_after, "checksum knihy (projekcie) sa zmenou media nemení");
}

