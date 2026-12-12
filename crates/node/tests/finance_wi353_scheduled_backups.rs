#![cfg(feature = "module-finance")]
//! **WI 353 (F18p slice 2):** plánované zálohy kníh s retenciou.
//!
//! Rozhodnutie riaditeľa (viazané): deterministické id len pre plánované
//! zálohy `sched-<dátum>`, poradie z dátumu v id, retencia len nad `sched-*`,
//! ručné a najnovšia nikdy, bez confirm, audit každého zmazania.
//!
//! Každé kritérium má svoj test:
//! - idempotencia: dve volania `run` v ten istý deň → **jeden** súbor,
//! - `run` vytvorí id presne `sched-<dátum>` a `GET …/backup/{id}` ho stiahne,
//! - `run` routa neskončí v `…/backup/{id}` (matchit kolízia statický vs.
//!   dynamický segment),
//! - neplatný dátum → 400 `backup_date_invalid`; budúcnosť → 400
//!   `backup_reference_future` (vlastné menovité kódy, D-127),
//! - retencia zmaže staršie `sched-*` a **nikdy nie najnovšiu**,
//! - retencia **nesaiahne** na UUID (ručné) súbory,
//! - týždenné pravidlo ponechá najnovší archív v každom z posledných N týždňov,
//! - `keep_daily = 0` → žiadne mazanie,
//! - každé zmazanie má auditný záznam `backup_delete:<book>:<id>:<ts>`,
//! - report obsahuje vytvorené aj zmazané id,
//! - práva: `member` 403, `owner`/`manager` povolené (fail-closed matica),
//! - bezpečnosť cesty: `sched-../x` atď. → 404 a nič sa nevymaže mimo
//!   adresára knihy,
//! - `wi353_fixtury_d69` — kontraktové fixtúry (D-69/D-74).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::{to_hex, Envelope, Payload, RecordKind};
use node::api::SharedStore;
use node::modules::finance_backup;
use node::store::Store;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (vzor finance_backup_f18p.rs) ----------------------------------

/// File-based úložňa: knižnica záloh sa odvodzuje od cesty DB
/// (`<data_dir>/finance_backups`), takže test musí mať skutočný súbor.
fn temp_store(tag: &str) -> (SharedStore, PathBuf) {
    let dir = std::env::temp_dir().join(format!("myhsn-wi353-{}-{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let shared: SharedStore = Arc::new(Mutex::new(Store::open(&dir.join("myhsn.db")).unwrap()));
    (shared, dir)
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi353-test-media")),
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

/// `POST …/backup/run` — run plánovanej zálohy (WI 353).
async fn run_backup(
    app: &axum::Router,
    tok: &str,
    book: &str,
    body: Value,
) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book}/backup/run"),
        Some(tok),
        Some(body),
    )
    .await
}

/// `PUT …/book-settings` — nastavenie retencie cez existujúcu operáciu.
async fn put_setting(
    app: &axum::Router,
    tok: &str,
    book: &str,
    key: &str,
    value: &str,
) -> (StatusCode, Value) {
    call(
        app,
        Method::PUT,
        &format!("/m/finance/books/{book}/book-settings"),
        Some(tok),
        Some(json!({"key": key, "value": value})),
    )
    .await
}

/// Výpis súborov v adresári knihy (zoradený) — priamy pohľad na disk,
/// nezávislý od handlerov.
fn files_in_book_dir(shared: &SharedStore, book_id: &str) -> Vec<String> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let dir = finance_backup::backup_root(&s)
        .expect("knižnica záloh")
        .join(book_id);
    let mut out: Vec<String> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for e in entries.flatten() {
            out.push(e.file_name().to_string_lossy().to_string());
        }
    }
    out.sort();
    out
}

fn sched_files(shared: &SharedStore, book_id: &str) -> Vec<String> {
    files_in_book_dir(shared, book_id)
        .into_iter()
        .filter(|n| n.starts_with("sched-"))
        .collect()
}

/// Vytvorí `sched-<dátum>` archív sériou `run` volaní (retencia vtedy nesmie
/// byť zapnutá, inak maže priebežne).
async fn seed_sched_days(app: &axum::Router, tok: &str, book: &str, days: &[&str]) {
    for d in days {
        let (s, r) = run_backup(app, tok, book, json!({"reference": d})).await;
        assert_eq!(s, StatusCode::OK, "run {d}: {r}");
        assert_eq!(r["created"], true, "run {d} mal vytvoriť: {r}");
    }
}

/// Auditné záznamy `ModuleChange` zo systémového kanála (vzor f18p).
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

// --- testy ------------------------------------------------------------------

/// **Idempotencia:** dve volania `run` v ten istý deň → **jeden** súbor.
/// Druhé volanie nevytvorí druhý súbor a report povie `already_exists`.
#[tokio::test]
async fn wi353_run_dve_volania_v_ten_isty_den_vytvoria_jeden_subor() {
    let (shared, _dir) = temp_store("idem");
    let app = router_with(shared.clone());
    let (_owner, tok) = make_session(&shared, "wi353-idem-owner");
    let book = seeded_book(&app, &tok).await;

    let (s1, r1) = run_backup(&app, &tok, &book, json!({"reference": "2026-12-01"})).await;
    assert_eq!(s1, StatusCode::OK, "prvý run: {r1}");
    assert_eq!(r1["created"], true, "prvý run vytvára: {r1}");
    assert_eq!(r1["already_exists"], false, "{r1}");
    assert_eq!(r1["archive_id"], "sched-2026-12-01", "{r1}");

    let (s2, r2) = run_backup(&app, &tok, &book, json!({"reference": "2026-12-01"})).await;
    assert_eq!(s2, StatusCode::OK, "druhý run: {r2}");
    assert_eq!(r2["created"], false, "druhý run nevytvára: {r2}");
    assert_eq!(r2["already_exists"], true, "{r2}");
    assert_eq!(r2["archive_id"], "sched-2026-12-01", "{r2}");
    assert_eq!(r2["deleted"], json!([]), "bez retencie sa nemaže: {r2}");

    // na disku je **presne jeden** sched súbor
    let files = sched_files(&shared, &book);
    assert_eq!(files, vec!["sched-2026-12-01.finbak".to_string()]);
}

/// `run` vytvorí id presne `sched-<dátum>` a `GET …/backup/{id}` ho stiahne
/// (druhá vetva validácie `archive_path` — `is_uuid` sa nezmenilo).
#[tokio::test]
async fn wi353_run_vytvori_id_sched_datum_a_get_ho_stiahne() {
    let (shared, _dir) = temp_store("get");
    let app = router_with(shared.clone());
    let (_owner, tok) = make_session(&shared, "wi353-get-owner");
    let book = seeded_book(&app, &tok).await;

    let (s, r) = run_backup(&app, &tok, &book, json!({"reference": "2026-12-01"})).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["archive_id"], "sched-2026-12-01");

    let (status, bytes) = call_raw(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book}/backup/sched-2026-12-01"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "stiahnutie sched archívu");
    assert!(
        bytes.starts_with(b"MYHSN-FINBAK-1P\n"),
        "stiahnuté bajty sú platný kontajner"
    );

    // aj UUID kanál funguje ďalej (regresia prvej vetvy)
    let (su, ru) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book}/backup"),
        Some(&tok),
        Some(json!({})),
    )
    .await;
    assert_eq!(su, StatusCode::CREATED, "ručná záloha: {ru}");
    let uuid_id = ru["archive_id"].as_str().unwrap().to_string();
    let (gu, _) = call_raw(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book}/backup/{uuid_id}"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(gu, StatusCode::OK, "UUID archív sa stále dá stiahnuť");
}

/// **Matchit kolízia:** statický `run` nesmie skončiť v dynamickej
/// `{id}` routě. `POST …/backup/run` prejde do run handleru (200 + sched id);
/// `GET …/backup/run` je 405 (matchit vzal statický uzol `run`, ten nemá
/// GET) — keby vzal `{id}`, bol by z toho 404 `archive_not_found`.
#[tokio::test]
async fn wi353_run_ruta_neskonci_v_backup_id() {
    let (shared, _dir) = temp_store("matchit");
    let app = router_with(shared.clone());
    let (_owner, tok) = make_session(&shared, "wi353-matchit-owner");
    let book = seeded_book(&app, &tok).await;

    let (s, r) = run_backup(&app, &tok, &book, json!({"reference": "2026-12-01"})).await;
    assert_eq!(s, StatusCode::OK, "POST run nesmie byt 404/405 z {{id}}: {r}");
    assert_eq!(r["archive_id"], "sched-2026-12-01", "{r}");

    let (g, body) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book}/backup/run"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(
        g,
        StatusCode::METHOD_NOT_ALLOWED,
        "GET run sa priradí k statickému uzlu `run` (405), nie k {{id}} (404): {body}"
    );
}

/// Menovité kódy domény záloh (D-127): `backup_date_invalid` /
/// `backup_reference_future` — nie `reminder_*`.
#[tokio::test]
async fn wi353_run_zly_datum_400_a_buducnost_400_menovite_kody() {
    let (shared, _dir) = temp_store("kody");
    let app = router_with(shared.clone());
    let (_owner, tok) = make_session(&shared, "wi353-kody-owner");
    let book = seeded_book(&app, &tok).await;

    for bad in [
        "2026-13-45", "2026-1-1", "20260101", "pecenie", "2026-02-30", "",
    ] {
        let (s, r) = run_backup(&app, &tok, &book, json!({"reference": bad})).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "reference {bad:?} => 400: {r}");
        assert_eq!(
            r["code"], "backup_date_invalid",
            "menovitý kód pre {bad:?}: {r}"
        );
    }

    // budúcnosť vzhľadom na dnes uzla
    let tomorrow = node::modules::finance::rest_accounts::iso_from_secs(now() as i64 + 3 * 86_400);
    let (s, r) = run_backup(&app, &tok, &book, json!({"reference": tomorrow})).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "budúcnosť => 400: {r}");
    assert_eq!(r["code"], "backup_reference_future", "{r}");

    // ani jeden zlý dopyt nevytvoril súbor
    assert!(sched_files(&shared, &book).is_empty(), "žiadny archív po zlých dopytoch");

    // `deny_unknown_fields`: preklep v kľúči má strojový kód, nie tichý 200
    let (s, r) = run_backup(
        &app,
        &tok,
        &book,
        json!({"reference": "2026-12-01", "password": "x"}),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "cudzí kľúč => 422: {r}");
    assert_eq!(r["code"], "unknown_field", "{r}");
}

/// Retencia zmaže staršie `sched-*` a **nikdy nie najnovšiu** — ani keď
/// referencia behu leží v staršom ISO týždni a najnovší archív je mimo
/// oboch okien.
#[tokio::test]
async fn wi353_retencia_zmaze_starsie_sched_a_nikdy_nie_najnovsiu() {
    let (shared, _dir) = temp_store("ret-daily");
    let app = router_with(shared.clone());
    let (_owner, tok) = make_session(&shared, "wi353-ret-owner");
    let book = seeded_book(&app, &tok).await;

    // 2026-01-05..09 = W02 (pondelok..piatok), všetky v tom istom týždni
    seed_sched_days(
        &app,
        &tok,
        &book,
        &["2026-01-05", "2026-01-06", "2026-01-07", "2026-01-08", "2026-01-09"],
    )
    .await;
    assert_eq!(sched_files(&shared, &book).len(), 5);

    let (s, r) = put_setting(&app, &tok, &book, "backup.keep_daily", "2").await;
    assert_eq!(s, StatusCode::OK, "keep_daily=2: {r}");
    assert_eq!(r["setting"]["effective"], 2, "odpoveď píše efektívnu hodnotu: {r}");

    // referencia = už existujúci deň → nič nevznikne, len sa triedi retencia
    let (s, r) = run_backup(&app, &tok, &book, json!({"reference": "2026-01-09"})).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["created"], false, "archív referenčného dňa už existoval: {r}");
    assert_eq!(
        r["deleted"],
        json!([
            "sched-2026-01-05",
            "sched-2026-01-06",
            "sched-2026-01-07"
        ]),
        "denné pravidlo ponechá 2 najnovšie: {r}"
    );
    let files = sched_files(&shared, &book);
    assert_eq!(
        files,
        vec![
            "sched-2026-01-08.finbak".to_string(),
            "sched-2026-01-09.finbak".to_string()
        ]
    );

    // **najnovšia nikdy:** referencia v staršom týždni (2026-01-04 = nedeľa
    // W01), denné pravidlo vypnuté, týždenné = len W01. Najnovší archív
    // (2026-01-09, W02) je mimo okna a nesmie byť zmazaný — prežíva **strážou
    // najnovšej**, nie dôsledkom pravidla. Naopak 2026-01-08 (W02, staršia,
    // mimo okna) eligible je a zmazaná byť musí.
    let (s, r) = put_setting(&app, &tok, &book, "backup.keep_daily", "0").await;
    assert_eq!(s, StatusCode::OK, "keep_daily=0: {r}");
    let (s, r) = put_setting(&app, &tok, &book, "backup.keep_weekly", "1").await;
    assert_eq!(s, StatusCode::OK, "keep_weekly=1: {r}");

    let (s, r) = run_backup(&app, &tok, &book, json!({"reference": "2026-01-04"})).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["created"], true, "sched-2026-01-04 vznikne teraz: {r}");
    // W01: najnovší je práve 2026-01-04 (vznikol) → ponechá ho týždenné
    // pravidlo; 2026-01-08 je W02 mimo okna → zmazaná; 2026-01-09 je tiež
    // W02 mimo okna, ale je to najnovšia vôbec → stráž ju chráni
    assert_eq!(
        r["deleted"],
        json!(["sched-2026-01-08"]),
        "najnovšia (01-09) nesmie byť v zozname mazaní: {r}"
    );
    let files = sched_files(&shared, &book);
    assert_eq!(
        files,
        vec![
            "sched-2026-01-04.finbak".to_string(),
            "sched-2026-01-09.finbak".to_string()
        ],
        "najnovšia (01-09) prežila, hoci je mimo okien"
    );
}

/// Retencia **nesaiahne** na UUID súbory — ručné zálohy používateľa sa
/// nemažú nikdy, aj keď sú staršie a pravidlo by ich teoreticky zasiahlo.
#[tokio::test]
async fn wi353_retencia_nesaiahne_na_uuid_subory() {
    let (shared, _dir) = temp_store("uuid");
    let app = router_with(shared.clone());
    let (_owner, tok) = make_session(&shared, "wi353-uuid-owner");
    let book = seeded_book(&app, &tok).await;

    // ručná (UUID) záloha
    let (su, ru) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book}/backup"),
        Some(&tok),
        Some(json!({})),
    )
    .await;
    assert_eq!(su, StatusCode::CREATED, "ručná záloha: {ru}");
    let uuid_id = ru["archive_id"].as_str().unwrap().to_string();

    seed_sched_days(&app, &tok, &book, &["2026-01-05", "2026-01-06", "2026-01-07"]).await;
    let (s, r) = put_setting(&app, &tok, &book, "backup.keep_daily", "1").await;
    assert_eq!(s, StatusCode::OK, "{r}");

    let (s, r) = run_backup(&app, &tok, &book, json!({"reference": "2026-01-07"})).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(
        r["deleted"],
        json!(["sched-2026-01-05", "sched-2026-01-06"]),
        "mažú sa len sched-*: {r}"
    );

    let files = files_in_book_dir(&shared, &book);
    assert!(
        files.contains(&format!("{uuid_id}.finbak")),
        "UUID (ručný) súbor musel ostať na disku: {files:?}"
    );
    assert_eq!(
        files.iter().filter(|f| f.starts_with("sched-")).count(),
        1,
        "sched: {files:?}"
    );
}

/// Týždenné pravidlo ponechá najnovší archív v každom z posledných N
/// ISO týždňov, aj keď je starší ako denný limit.
#[tokio::test]
async fn wi353_tyzdenna_retencia_ponecha_najnovsi_archiv_v_kazdom_z_poslednych_tyzdnov() {
    let (shared, _dir) = temp_store("weekly");
    let app = router_with(shared.clone());
    let (_owner, tok) = make_session(&shared, "wi353-weekly-owner");
    let book = seeded_book(&app, &tok).await;

    // W02: 05., 07. | W03: 12., 14. | W04: 19., 21. (2026-01-01 = štvrtok)
    seed_sched_days(
        &app,
        &tok,
        &book,
        &[
            "2026-01-05", "2026-01-07", "2026-01-12", "2026-01-14", "2026-01-19", "2026-01-21",
        ],
    )
    .await;

    let (s, r) = put_setting(&app, &tok, &book, "backup.keep_daily", "1").await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let (s, r) = put_setting(&app, &tok, &book, "backup.keep_weekly", "3").await;
    assert_eq!(s, StatusCode::OK, "{r}");

    let (s, r) = run_backup(&app, &tok, &book, json!({"reference": "2026-01-21"})).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(
        r["deleted"],
        json!(["sched-2026-01-05", "sched-2026-01-12", "sched-2026-01-19"]),
        "z každého týždňa prežije práve najnovší: {r}"
    );
    let files = sched_files(&shared, &book);
    assert_eq!(
        files,
        vec![
            "sched-2026-01-07.finbak".to_string(),
            "sched-2026-01-14.finbak".to_string(),
            "sched-2026-01-21.finbak".to_string()
        ]
    );
}

/// `keep_daily = 0` (a `keep_weekly = 0`) → pravidlo je vypnuté, nemaže sa
/// nič — aj keď na disku ležia staré `sched-*`.
#[tokio::test]
async fn wi353_keep_daily_nula_nezmaze_nic() {
    let (shared, _dir) = temp_store("nula");
    let app = router_with(shared.clone());
    let (_owner, tok) = make_session(&shared, "wi353-nula-owner");
    let book = seeded_book(&app, &tok).await;

    seed_sched_days(
        &app,
        &tok,
        &book,
        &["2026-01-05", "2026-01-06", "2026-01-07", "2026-01-08"],
    )
    .await;
    let (s, r) = put_setting(&app, &tok, &book, "backup.keep_daily", "0").await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let (s, r) = put_setting(&app, &tok, &book, "backup.keep_weekly", "0").await;
    assert_eq!(s, StatusCode::OK, "{r}");

    let (s, r) = run_backup(&app, &tok, &book, json!({"reference": "2026-01-08"})).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["deleted"], json!([]), "vypnuté pravidlo nemaže: {r}");
    assert_eq!(sched_files(&shared, &book).len(), 4, "všetky súbory ostávajú");
}

/// **Každé zmazanie** má auditný záznam `backup_delete:<book>:<id>:<ts>`
/// (rovnaký kanál/štýl ako `backup:…`) a vytvorenie ten svoj.
#[tokio::test]
async fn wi353_kazde_mazanie_ma_auditny_zaznam() {
    let (shared, _dir) = temp_store("audit");
    let app = router_with(shared.clone());
    let (owner, tok) = make_session(&shared, "wi353-audit-owner");
    let book = seeded_book(&app, &tok).await;

    seed_sched_days(&app, &tok, &book, &["2026-01-05", "2026-01-06", "2026-01-07"]).await;
    let (s, r) = put_setting(&app, &tok, &book, "backup.keep_daily", "1").await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let (s, r) = run_backup(&app, &tok, &book, json!({"reference": "2026-01-07"})).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let deleted = r["deleted"].as_array().unwrap().clone();
    assert!(!deleted.is_empty(), "test potrebuje zmazania: {r}");

    let audits = module_audits(&shared);
    let actions: Vec<&str> = audits.iter().map(|(_, a, _)| a.as_str()).collect();

    // vytvorenie: backup:<book>:sched-…:<ts>
    assert!(
        actions.iter().any(|a| a.starts_with(&format!("backup:{book}:sched-"))),
        "audit vytvorenia chýba: {actions:?}"
    );
    // každé zmazanie: backup_delete:<book>:<id>:<ts>
    for id in &deleted {
        let id = id.as_str().unwrap();
        let prefix = format!("backup_delete:{book}:{id}:");
        assert!(
            actions.iter().any(|a| a.starts_with(&prefix)),
            "audit zmazania {id} chýba: {actions:?}"
        );
    }
    // audit píše účet volajúceho (kto), nie systém
    let by_owner = audits
        .iter()
        .any(|(_, a, by)| a.starts_with("backup_delete:") && *by == to_hex(&owner));
    assert!(by_owner, "audit zmazania musí niesť účet volajúceho");
}

/// Report obsahuje **vytvorené aj zmazané** id.
#[tokio::test]
async fn wi353_report_obsahuje_vytvorene_a_zmazane_id() {
    let (shared, _dir) = temp_store("report");
    let app = router_with(shared.clone());
    let (_owner, tok) = make_session(&shared, "wi353-report-owner");
    let book = seeded_book(&app, &tok).await;

    seed_sched_days(&app, &tok, &book, &["2026-01-05", "2026-01-06"]).await;
    let (s, r) = put_setting(&app, &tok, &book, "backup.keep_daily", "1").await;
    assert_eq!(s, StatusCode::OK, "{r}");

    // nové vytvorenie + mazanie v jednom behu
    let (s, r) = run_backup(&app, &tok, &book, json!({"reference": "2026-01-07"})).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["created"], true, "{r}");
    assert_eq!(r["archive_id"], "sched-2026-01-07", "{r}");
    assert_eq!(
        r["deleted"],
        json!(["sched-2026-01-05", "sched-2026-01-06"]),
        "{r}"
    );
    assert_eq!(r["retention"]["keep_daily"], 1, "{r}");
    assert_eq!(r["retention"]["keep_weekly"], 0, "{r}");
    assert_eq!(r["reference"], "2026-01-07", "{r}");
    assert_eq!(r["book_id"], book, "{r}");
}

/// Práva: `member` → 403 `not_manager`; `owner` aj `manager` → povolené;
/// nečlen → 404 (fail-closed matica, akcia `backup_run`).
#[tokio::test]
async fn wi353_prava_member_403_owner_a_manager_povolene() {
    let (shared, _dir) = temp_store("prava");
    let app = router_with(shared.clone());
    let (owner, owner_tok) = make_session(&shared, "wi353-prava-owner");
    let book = seeded_book(&app, &owner_tok).await;

    let (_, member_tok) = make_session(&shared, "wi353-prava-member");
    add_member(&app, &owner_tok, &book, "wi353-prava-member", "member").await;
    let (s, r) = run_backup(&app, &member_tok, &book, json!({"reference": "2026-12-01"})).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "member => 403: {r}");
    assert_eq!(r["code"], "not_manager", "{r}");

    let (_, mgr_tok) = make_session(&shared, "wi353-prava-mgr");
    add_member(&app, &owner_tok, &book, "wi353-prava-mgr", "manager").await;
    let (s, r) = run_backup(&app, &mgr_tok, &book, json!({"reference": "2026-12-01"})).await;
    assert_eq!(s, StatusCode::OK, "manager => povolené: {r}");

    let (s, r) = run_backup(&app, &owner_tok, &book, json!({"reference": "2026-12-02"})).await;
    assert_eq!(s, StatusCode::OK, "owner => povolené: {r}");

    // nečlen: 404, existencia knihy sa netvrdí
    let (_, stranger_tok) = make_session(&shared, "wi353-prava-cudziec");
    let (s, r) = run_backup(&app, &stranger_tok, &book, json!({"reference": "2026-12-01"})).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "nečlen => 404: {r}");
    assert_eq!(r["code"], "book_not_found", "{r}");

    // ani 403, ani 404 nevytvorili súbor
    assert_eq!(sched_files(&shared, &book).len(), 2, "len dva povolené behy: {owner:?}");
}

/// **Bezpečnosť cesty:** id je komponent cesty → prísny tvar. Pokusy o
/// traversal končia 404 `archive_not_found` a **nič sa nevymaže ani nevznikne
/// mimo adresára knihy**.
#[tokio::test]
async fn wi353_bezpecnost_cesty_traversal_404_a_mimo_adresara_nic() {
    let (shared, dir) = temp_store("path");
    let app = router_with(shared.clone());
    let (_owner, tok) = make_session(&shared, "wi353-path-owner");
    let book = seeded_book(&app, &tok).await;

    let (s, r) = run_backup(&app, &tok, &book, json!({"reference": "2026-12-01"})).await;
    assert_eq!(s, StatusCode::OK, "{r}");

    // sentinel mimo adresára knihy — musí prežiť všetky pokusy
    let backup_root = {
        let st = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance_backup::backup_root(&st).unwrap()
    };
    let sentinel = backup_root.join("sentinel.txt");
    std::fs::write(&sentinel, b"nepomaz ma").unwrap();
    let outside = dir.join("outside.txt");
    std::fs::write(&outside, b"tiez nepomaz").unwrap();
    // **dôkaz, že prísny tvar nie je kozmetika:** v koreni knižnice (o
    // úroveň vyššie ako adresár knihy) leží skutočný archív. Žiadny z
    // pokusov sa k nemu nesmie dostať — 404 `archive_not_found` padá ešte
    // pred filesystemom. (Pozn. k mutácii: router tu nedeckuje `%2F` na `/`
    // a `join("sched-../x")` je literálna komponenta `sched-..`, nie otec —
    // preto je prísny tvar **prvá** bariéra, nie jediná; test pinuje, že
    // končí 404 skôr, než sa vôbec siahne po filesysteme.)
    let root_archive = backup_root.join("x.finbak");
    std::fs::write(&root_archive, b"MYHSN-FINBAK-1P\nCUDZI ARCHIV").unwrap();

    // percent-encoded `/%2F` → parameter obsahuje `/` a `..`; handler musí
    // odmietnuť prísny tvar skôr, než sa siahne po filesysteme
    for encoded in [
        "sched-..%2Fx",
        "sched-2026-12-01%2F..",
        "sched-2026-1-1",
        "sched-20260101",
        "sched-2026-02-30",
        "sched-",
        "sched-2026-12-01.",
    ] {
        let (s, r) = call(
            &app,
            Method::GET,
            &format!("/m/finance/books/{book}/backup/{encoded}"),
            Some(&tok),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{encoded} => 404: {r}");
        assert_eq!(
            r["code"],
            "archive_not_found",
            "menovitý kód pre {encoded}: {r}"
        );
    }

    // surový `sched-../x` (nekódované): matchit nedostane `{id}` tvar vôbec →
    // 404 od routeru; dôležité je, že skončí 404 a nie zápis/mazanie
    let (s, _) = call_raw(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book}/backup/sched-../x"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND, "surový traversal => 404");

    // **restore berie `archive_id` z JSON tela** — tu nie je žiadna routovacia
    // ochrana a `read_archive` je priamo `fs::read`. Prísny tvar musí odmietnuť
    // traversal-tvarový id aj sem menom: 404 `archive_not_found` skôr, než sa
    // siahne po filesysteme. (Na tomto rozložení by aj voľná validácia skončila
    // ENOENT — komponenta `sched-..` neexistuje — ale stráž má odmietnuť **slovom
    // a pred FS**, nie náhodou na chýbajúcom adresári.)
    let (s, r) = call(
        &app,
        Method::POST,
        "/m/finance/books/restore",
        Some(&tok),
        Some(json!({
            "archive_id": "sched-../x",
            "source_book_id": book,
            "name": "LenDus"
        })),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND, "restore traversal => 404: {r}");
    assert_eq!(
        r["code"],
        "archive_not_found",
        "cudzí archív sa nesmie ani načítať: {r}"
    );

    // nič nevzniklo/mazané mimo adresára knihy — vrátane koreňového archívu
    assert_eq!(std::fs::read(&sentinel).unwrap(), b"nepomaz ma");
    assert_eq!(std::fs::read(&outside).unwrap(), b"tiez nepomaz");
    assert_eq!(
        std::fs::read(&root_archive).unwrap(),
        b"MYHSN-FINBAK-1P\nCUDZI ARCHIV",
        "koreňový archív nesmie byť ani prečítaný, ani zmazaný"
    );
    assert_eq!(
        files_in_book_dir(&shared, &book),
        vec!["sched-2026-12-01.finbak".to_string()],
        "v adresári knihy je stále len jeden archív"
    );
    // v koreni knižnice sú len adresár knihy, sentinel a koreňový archív
    let mut root_entries: Vec<String> = std::fs::read_dir(&backup_root)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    root_entries.sort();
    assert_eq!(
        root_entries,
        vec![book.clone(), "sentinel.txt".to_string(), "x.finbak".to_string()]
    );
}

// --- kontraktové fixtúry (D-69/D-74) ----------------------------------------

fn contracts_dir() -> PathBuf {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../contracts/finance");
    std::fs::create_dir_all(&p).expect("contracts/finance");
    p
}

/// Zapíše alebo porovná fixtúru bajt od bajtu (vzor WI 351 / WI 69):
/// bez `UPDATE_CONTRACTS=1` je to tvrdý kontrakt.
fn write_or_compare(name: &str, got: &Value) {
    let path = contracts_dir().join(name);
    let want = serde_json::to_string_pretty(got).expect("pretty json") + "\n";
    if std::env::var("UPDATE_CONTRACTS").is_ok() {
        std::fs::write(&path, &want).expect("zapis fixture");
        return;
    }
    let old = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("chýba kontraktový fixture {} — spusti UPDATE_CONTRACTS=1", path.display()));
    assert_eq!(
        old, want,
        "kontrakt {} sa líši od fixtureu (ak je zmena zámer, prepíš fixtures)",
        name
    );
}

/// Report `run` neobsahuje časové pečiatky — jediné premenlivé pole je
/// `book_id` (UUID). Maskovanie je preto alias, nie sentinel: report je
/// deterministický sám o sebe a to je súčasťou kontraktu.
fn alias_book(v: &Value, book_id: &str) -> Value {
    let mut s = serde_json::to_string_pretty(v).expect("serializacia");
    s = s.replace(book_id, "<book_id>");
    serde_json::from_str(&s).expect("alias json je platný")
}

/// Odpoveď `PUT …/book-settings` nesie `op_id` (UUID) a `record_hash`
/// (hash obálky s časom uzla) — maskujú sa sentinelovými aliasmi; `seq`
/// je poradie z logu a je deterministické.
fn alias_put(v: &Value, op_id: &str, record_hash: &str) -> Value {
    let mut s = serde_json::to_string_pretty(v).expect("serializacia");
    s = s.replace(op_id, "<op_id>");
    s = s.replace(record_hash, "<record_hash>");
    serde_json::from_str(&s).expect("alias json je platný")
}

#[tokio::test]
async fn wi353_fixtury_d69() {
    let (shared, _dir) = temp_store("fx");
    let app = router_with(shared.clone());
    let (_owner, tok) = make_session(&shared, "wi353-fx-owner");
    let book = seeded_book(&app, &tok).await;

    // 1) create
    let (s, run1) = run_backup(&app, &tok, &book, json!({"reference": "2026-12-01"})).await;
    assert_eq!(s, StatusCode::OK, "run1: {run1}");
    write_or_compare("backup_run_report.json", &alias_book(&run1, &book));

    // 2) idempotentné druhé volanie
    let (s, run2) = run_backup(&app, &tok, &book, json!({"reference": "2026-12-01"})).await;
    assert_eq!(s, StatusCode::OK, "run2: {run2}");
    write_or_compare("backup_run_report_idempotent.json", &alias_book(&run2, &book));

    // 3) nastavenie retencie (cez existujúcu operáciu `book_setting_set`)
    let (s, put) = put_setting(&app, &tok, &book, "backup.keep_daily", "7").await;
    assert_eq!(s, StatusCode::OK, "put keep_daily: {put}");
    let op_id = put["op_id"].as_str().unwrap_or_default().to_string();
    let record_hash = put["record_hash"].as_str().unwrap_or_default().to_string();
    write_or_compare(
        "book_setting_retention_keep_daily.json",
        &alias_put(&put, &op_id, &record_hash),
    );

    // 4) run s mazaním — zoznam `deleted` je deterministický (sched id)
    for d in ["2026-12-02", "2026-12-03", "2026-12-04", "2026-12-05"] {
        let (s, r) = run_backup(&app, &tok, &book, json!({"reference": d})).await;
        assert_eq!(s, StatusCode::OK, "run {d}: {r}");
    }
    let (s, put2) = put_setting(&app, &tok, &book, "backup.keep_daily", "2").await;
    assert_eq!(s, StatusCode::OK, "put keep_daily=2: {put2}");
    let (s, run3) = run_backup(&app, &tok, &book, json!({"reference": "2026-12-06"})).await;
    assert_eq!(s, StatusCode::OK, "run3: {run3}");
    assert_eq!(
        run3["deleted"],
        json!([
            "sched-2026-12-01",
            "sched-2026-12-02",
            "sched-2026-12-03",
            "sched-2026-12-04"
        ]),
        "denné okno 2 ponechá 12-05 a 12-06: {run3}"
    );
    write_or_compare("backup_run_report_retention.json", &alias_book(&run3, &book));
}
