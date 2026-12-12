#![cfg(feature = "module-finance")]
//! **WI 495:** finbak záloha neukladá dáta mimo ops logu (`fin_saved_filter`
//! V25 / WI 351, `fin_reminder_log` V21 / WI 338 — D-35) a už o tom nie je
//! ticho: manifest archívu aj odpoveď obnovy nesú aditívne pole
//! `out_of_log_excluded: true`.
//!
//! Každé kritérium má svoj test:
//! - manifest hlási `out_of_log_excluded: true` a staré polia
//!   (`attachments_*`, `checksum`, `records`, `format_version: 1`) sú
//!   nedotknuté (aditivita D-82 platí aj pre toto pole),
//! - odpoveď obnovy hlási to isté pole a `missing_attachments` ostáva,
//! - archív **bez** poľa (build pred týmto rezom — dnes shipping main) sa
//!   obnoví a odpoveď hlási `true` defaultom (štruktúrna pravda, nie odhad),
//! - riadky mimo logu **nemenia bajty archívu**: pole je konštanta, nie
//!   odvodzený počet — deterministický kontrakt (rovnaký log + rovnaký stav
//!   `media` → byte-identický archív) ostáva nedotknutý.
//!
//! Helpery sú kópia vzoru `finance_backup_f18p.rs` (D-82 sekcia je priama
//! predloha tohto rezu).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::store::Store;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (vzor finance_backup_f18p.rs) ----------------------------------

/// File-based úložňa: knižnica záloh sa odvodzuje od cesty DB
/// (`<data_dir>/finance_backups`), takže test musí mať skutočný súbor.
fn temp_store(tag: &str) -> (SharedStore, PathBuf) {
    let dir = std::env::temp_dir().join(format!("myhsn-wi495-{}-{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let shared: SharedStore = Arc::new(Mutex::new(Store::open(&dir.join("myhsn.db")).unwrap()));
    (shared, dir)
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi495-test-media")),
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

/// Kniha s členom: `book_create` v logu — replay má čo prehrávať.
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

/// owner backup + stiahnuté bajty archívu (vzor `finance_backup_f18p.rs`).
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

/// Obálka archívu: magic + upravený JSON (kánony nie je potrebné držať —
/// checksum pokrýva záznamy, nie text JSON).
fn wrap_archive(v: &Value) -> Vec<u8> {
    let mut out = b"MYHSN-FINBAK-1P\n".to_vec();
    out.extend_from_slice(&serde_json::to_vec(v).unwrap());
    out
}

// --- testy ------------------------------------------------------------------

/// **Manifest hlási vylúčené dáta mimo logu.** `out_of_log_excluded: true`
/// je JSON boolean (rovnaký tvar ako `attachments_excluded` — nie reťazec,
/// nie číslo; D-68 sa týma polí netýka, je to konštanta). Staré polia
/// manifestu sú nedotknuté: `format_version` ostáva 1, prílohové trojice
/// sedia, checksum je 64 hex znakov, `records` je pole.
#[tokio::test]
async fn wi495_manifest_hlasi_out_of_log_excluded() {
    let (shared, _dir) = temp_store("manifest");
    let app = router_with(shared.clone());
    let (_, tok) = make_session(&shared, "wi495-manifest");
    let book = seeded_book(&app, &tok).await;
    let (_, bytes) = backup_bytes(&app, &tok, &book).await;
    let v: Value = serde_json::from_slice(&bytes[16..]).expect("JSON archívu");

    assert_eq!(
        v["out_of_log_excluded"].as_bool(),
        Some(true),
        "manifest musí aditívne hlásiť vylúčenie dát mimo logu (WI 495): {v}"
    );
    // existujúce správanie nie je dotknuté (aditivita, vzor D-82)
    assert_eq!(
        v["format_version"].as_i64(),
        Some(1),
        "WI 495 je aditívne pole, formát ostáva v1: {v}"
    );
    assert_eq!(
        v["attachments_excluded"].as_bool(),
        Some(true),
        "attachments_excluded musí ostať: {v}"
    );
    assert_eq!(
        v["attachments_count"].as_str(),
        Some("0"),
        "attachments_count musí ostať reťazec (D-68): {v}"
    );
    assert_eq!(
        v["attachments_bytes"].as_str(),
        Some("0"),
        "attachments_bytes musí ostať reťazec (D-68): {v}"
    );
    assert_eq!(
        v["record_count"].as_u64(),
        Some(1),
        "staré pole manifestu musí ostať (seeded_book = 1 záznam logu)"
    );
    assert_eq!(v["checksum"].as_str().unwrap().len(), 64);
    assert!(v["records"].is_array());
}

/// **Odpoveď obnovy hlási to isté pole.** Obnova z knižnice (archív id +
/// zdrojová kniha) vráti `out_of_log_excluded: true` vedľa
/// `missing_attachments` — FE tak vie povedať, že obnova neprinesie uložené
/// filtre ani log pripomienok (WI 495, možnosť b).
#[tokio::test]
async fn wi495_restore_odpoved_hlasi_out_of_log_excluded() {
    let (shared, _dir) = temp_store("restore");
    let app = router_with(shared.clone());
    let (_, tok) = make_session(&shared, "wi495-restore");
    let book = seeded_book(&app, &tok).await;
    let (archive_id, _bytes) = backup_bytes(&app, &tok, &book).await;

    let (status, body) = call(
        &app,
        Method::POST,
        "/m/finance/books/restore",
        Some(&tok),
        Some(json!({
            "archive_id": archive_id,
            "source_book_id": book,
            "name": "Obnova"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "restore: {body}");
    assert_eq!(
        body["out_of_log_excluded"].as_bool(),
        Some(true),
        "odpoveď obnovy musí hlásiť vylúčenie dát mimo logu (WI 495): {body}"
    );
    // existujúca disclosedinka nie je dotknutá
    let ma = &body["missing_attachments"];
    assert_eq!(
        ma["attachments_excluded"].as_bool(),
        Some(true),
        "missing_attachments musí ostať: {body}"
    );
    assert_eq!(ma["attachments_count"].as_str(), Some("0"), "{body}");
    assert_eq!(ma["attachments_bytes"].as_str(), Some("0"), "{body}");
    assert_eq!(body["replayed"].as_u64(), Some(1), "seeded_book = 1 záznam logu");
}

/// **Aditivita je skutočná, nie tvrdenie.** Archív postavený pred týmto
/// rezom (dnes shipping main: má D-82 polia, `out_of_log_excluded` ešte
/// nie) sa musí načítať **a obnoviť** bezchybne; odpoveď obnovy hlási
/// `true` defaultom. Nie je to odhad: záznamy archívu sú len obálky
/// `fin.op`, takže žiadny archív v1 — ani starý — data mimo logu niesť
/// nemohol. Checksum pokrýva len záznamy logu, preto úprava manifestu
/// súčet nezhorší (rovnaký trik ako `..._d82` stráž).
#[tokio::test]
async fn wi495_stary_archiv_bez_pola_sa_obnovi_a_hlasi_true() {
    let (shared, _dir) = temp_store("stary");
    let app = router_with(shared.clone());
    let (_, tok) = make_session(&shared, "wi495-stary");
    let book = seeded_book(&app, &tok).await;
    let (_, bytes) = backup_bytes(&app, &tok, &book).await;
    let mut v: Value = serde_json::from_slice(&bytes[16..]).expect("JSON archívu");

    // simuluj archív pred WI 495: pole v ňom nie je, ostatné áno
    let obj = v.as_object_mut().unwrap();
    assert!(
        obj.remove("out_of_log_excluded").is_some(),
        "manifest musí pole `out_of_log_excluded` niesť, inak tento test nesimuluje starý archív"
    );
    assert!(obj.contains_key("attachments_excluded"));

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
        "starý archív (bez `out_of_log_excluded`) sa musí obnoviť — aditivita: {body}"
    );
    assert_eq!(
        body["out_of_log_excluded"].as_bool(),
        Some(true),
        "default pre starý archív je štruktúrna pravda (žiadny archív v1 data mimo log niesť nemohol): {body}"
    );
    let ma = &body["missing_attachments"];
    assert_eq!(
        ma["attachments_excluded"].as_bool(),
        Some(true),
        "missing_attachments ostáva aj pri starom archíve: {body}"
    );

    // obnovena kniha je plnohodnotná — rovnaká projekcia ako zdroj
    let new_book = body["book"]["book_id"].as_str().unwrap().to_string();
    let c_old = book_checksum(&app, &tok, &book).await;
    let c_new = book_checksum(&app, &tok, &new_book).await;
    assert_eq!(c_old, c_new, "obnova starého archívu musí dať tú istú projekciu");
}

/// **Riadky mimo logu nemenia bajty archívu.** Koncepcia vylúčenia mala
/// lákadlo „pridaj aj počty vylúčených riadkov" — test nižšie ukazuje, prečo
/// sme zostali pri konštante: keby sa do archívu počítali riadky
/// `fin_saved_filter` / `fin_reminder_log`, bajty by menil aj samotný zápis
/// filtra pri nezmenenom logu. Test to meria negatívne: záloha → vlož riadok
/// do oboch tabuliek mimo logu (priamo cez `module_conn`, rovnaký vzor ako
/// `finance_f18b_currencies.rs`) → záloha → bajty sú byte-identické.
/// Deterministický kontrakt (rovnaký log + rovnaký stav `media`) ostáva
/// presne tak, ako ho hlavička modulu hlási.
#[tokio::test]
async fn wi495_riadky_mimo_logu_nemenia_bajty_archivu() {
    let (shared, _dir) = temp_store("bytes");
    let app = router_with(shared.clone());
    let (owner, tok) = make_session(&shared, "wi495-bytes");
    let book = seeded_book(&app, &tok).await;
    let owner_hex = to_hex(&owner);

    let (_id1, bytes1) = backup_bytes(&app, &tok, &book).await;

    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute(
                "INSERT INTO fin_saved_filter (filter_id, book_id, owner_hex, name, params_json, created_at, last_used_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL)",
                rusqlite::params![
                    "49500000-0000-4000-8000-000000000001",
                    &book,
                    owner_hex,
                    "Filter testovací",
                    "{}",
                    1_700_000_000i64
                ],
            )
            .unwrap();
        s.module_conn()
            .execute(
                "INSERT INTO fin_reminder_log (book_id, invoice_id, generated_on, channel, message_hash, sent_on, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6)",
                rusqlite::params![
                    &book,
                    "49500000-0000-4000-8000-000000000002",
                    "2026-01-01",
                    "email",
                    "a".repeat(64),
                    1_700_000_000i64
                ],
            )
            .unwrap();
    }

    let (_id2, bytes2) = backup_bytes(&app, &tok, &book).await;
    assert_eq!(
        bytes1, bytes2,
        "zápis mimo logu (filtr + reminder log) nesmie zmeniť bajty archívu — \
         `out_of_log_excluded` je konštanta, deterministický kontrakt platí"
    );
    // a po vložení riadkov manifest stále hlási vylúčenie
    let v: Value = serde_json::from_slice(&bytes2[16..]).expect("JSON archívu");
    assert_eq!(v["out_of_log_excluded"].as_bool(), Some(true), "{v}");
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