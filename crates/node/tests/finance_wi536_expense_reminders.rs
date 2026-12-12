#![cfg(feature = "module-finance")]
//! **WI 536 (D-100 OK #6507, možnosť B):** notifikácie schvaľovania —
//! append-only tabuľka `fin_expense_reminder_log` (migrácia **V28**), beh
//! `POST /m/finance/books/{b}/expense-reminders/run` a `RunReport` rovnakého
//! tvaru ako fakturačný beh WI 344.
//!
//! Každá podmienka directora (#6507) a karty (AC1–AC5) má svoj test (mená
//! testov sú dôkaz):
//!
//! 1. **Číslo migrácie = nasledujúce voľné pri merge:** `FIN_SCHEMA_VERSION`
//!    27 → **28**, `FIN_PROJECTION_VERSION` **BEZ ZMENY** (20 — tabuľa nie
//!    je vo feede, nie je v op-logu), rebrík súvislý `1..=28`, `OP_TYPES`
//!    ostáva 62 — `wi536_ladder_a_piny_sedia`,
//!    `wi536_migracia_v28_up_na_prazdnej_db`.
//! 2. **Idempotencia dňa** (AC1, G2): dva behy v ten istý deň = **1 záznam**
//!    per (book, expense, channel); rozhoduje `INSERT OR IGNORE` +
//!    `changes()` v {0, 1}, nie predkontrolný SELECT —
//!    `wi536_idempotencia_dva_behy_v_ten_isty_den_jeden_riadok`
//!    (REST aj doménová cesta `record_expense_reminder`).
//! 3. **Prah politiky** (AC2, D-37): výdavok pod/na prahu
//!    `expense_approval.required_over` → žiadna upomienka; nad → upomienka;
//!    `required_approvers` rešpektovaný (default 1, WI 402), žiadne druhé
//!    pravidlo — `wi536_prah_politiky_a_required_approvers`.
//! 4. **finbak restore tabuľku zámerne neobnoví** (director #6507): obnova
//!    je replay LOGu, tabuľa je mimo op-logu (rovnako `fin_reminder_log`) —
//!    `wi536_finbak_restore_neobnovi_riadky` (dokumentované v teste).
//! 5. **Down path** (director #6507): up aj down na prázdnej aj naplnenej
//!    DB; down dropne čisto (`MIGRATION_V28_DOWN`, neregistrovaný — rebrík
//!    je dopredu, D-62) — `wi536_up_down_na_naplnej_db`.
//! 6. **Rebuild po wipe** (G4): tabuľka PATRÍ do wipe listu → rebuild ju
//!    vyprázdni a replay ju neobnoví (nie je v op-logu); run ju regeneruje —
//!    `wi536_rebuild_po_wipe_vymaze_a_run_obnovi`.
//! 7. **PURGE/COUNT brána** (WI 295): tabuľka je v `PURGE_SQL`/`COUNT_SQL`;
//!    schema-driven brána `wi295_brana_kompletnosti_fin_tabuliek` by bez
//!    týchto riadkov zčervenala sama —
//!    `wi536_purge_count_brana_pozna_tabulku`.
//! 8. **Preteky** (AC5): dva concurrently behy ten istý deň → stále 1
//!    záznam (PK + `INSERT OR IGNORE` rozhoduje) —
//!    `wi536_preteky_dva_behy_jeden_riadok`.
//! 9. **Práva** (AC4): manažér knihy; nie-člen 404 `book_not_found`;
//!    člen bez role 403 `not_manager` —
//!    `wi536_prava_neclen_404_a_rola_403_not_manager`.
//! 10. **Zlý referenčný deň → hlasný kód** (AC3, D-64) —
//!     `wi536_zle_vstupy_maju_menovity_kod`.
//! 11. **Jedna zlá položka nezruší ostatné** (AC3) —
//!     `wi536_jedna_zla_polozka_nezrusi_ostatne`.
//! 12. **Žiadne e-mailové adresy v logu** (AC4) —
//!     `wi536_text_upomienky_bez_emailu`.
//! 13. **Súčet knihy sa po zápise nezmení** (tabuľa nie je vo feede →
//!     `FIN_PROJECTION_VERSION` nerastie) —
//!     `wi536_sucet_knihy_sa_po_zapise_nezmeni`.
//!
//! Vzor harnessu: `finance_wi532_expense_attachment.rs` (vydavky a migrácie)
//! a `wi344_reminders_rest.rs` (REST beh upomienok) — pomôcky sú zámerne
//! identické (integrčné testy sa nesmú navzájom dependovať).
//!
//! **Tento test nepíše fixtúry** (žiaden `write_or_…` helper) — Stráž WI 488
//! preto nežiada riadok v jobe `contracts` (D-151: kontrakty len bot sync).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::modules::Module as _;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance;
use node::store::Store;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Barrier, Mutex};
use std::time::Duration;
use tower::ServiceExt; // oneshot

/// Referenčný deň testov — **pevný, minulý** (odpoveď nesmie závisieť od
/// hodín; rovnaká úvaha ako `wi344_zle_vstupy_maju_menovity_kod`).
const DAY: &str = "2026-03-20";

// --- helpery (vzor finance_wi532_expense_attachment.rs) ---------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

/// Úložňa s adresárom (finbak záloha potrebuje `<data_dir>/finance_backups`
/// — in-memory úložňa nemá adresár, vzor `finance_wi532::temp_store`).
fn temp_store(tag: &str) -> (SharedStore, PathBuf) {
    let dir =
        std::env::temp_dir().join(format!("myhsn-wi536-{}-{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let shared: SharedStore = Arc::new(Mutex::new(Store::open(&dir.join("myhsn.db")).unwrap()));
    (shared, dir)
}

fn media_dir(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("myhsn-wi536-{name}-media"))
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
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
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

/// Založ knihu RESTom; vráti `(book_id, channel_hex, owner_hex, token)`.
async fn book(
    app: &axum::Router,
    shared: &SharedStore,
    name: &str,
) -> (String, String, String, String) {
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
        resp["channel"].as_str().unwrap().to_string(),
        to_hex(&owner_id),
        token,
    )
}

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> Option<i64> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, p, |r| r.get(0))
        .ok()
}

fn q_text(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> Option<String> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    match s.read_conn().query_row(sql, p, |r| r.get::<_, Option<String>>(0)) {
        Ok(v) => v,
        Err(rusqlite::Error::QueryReturnedNoRows) => None,
        Err(e) => panic!("dotaz {sql}: {e}"),
    }
}

/// Pridá člena menom a vráti jeho **token** (vzor `finance_wi532`).
async fn add_member(
    app: &axum::Router,
    shared: &SharedStore,
    owner_token: &str,
    book_id: &str,
    username: &str,
    role: &str,
) -> String {
    let seed = seed_for(&format!("member-{book_id}-{username}"));
    let (_id, token) = make_session(shared, username, &[&seed]);
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(owner_token),
        Some(json!({"account": username, "role": role})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "člen {username}: {resp}");
    token
}

/// Vytvorí výdavok dannej sumy (minor units); vráti `expense_id`.
async fn make_expense_with(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    amount_minor: i64,
) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/expenses"),
        Some(token),
        Some(json!({
            "amount_minor": amount_minor,
            "currency": "EUR",
            "purpose": "test upomienok 536",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "vydavok: {body}");
    body["expense_id"].as_str().unwrap().to_string()
}

/// Priamy zásah do `fin_setting` — test len (produkčnou cestou je
/// `book_setting_set`, WI 278). Rovnaký vzor ako `wi344::set_setting`.
fn set_setting(shared: &SharedStore, book_id: &str, key: &str, value: &str) {
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.module_conn()
        .execute(
            "INSERT INTO fin_setting (book_id, key, value) VALUES (?1, ?2, ?3) \
             ON CONFLICT(book_id, key) DO UPDATE SET value = excluded.value",
            rusqlite::params![book_id, key, value],
        )
        .unwrap();
}

/// Priamy zásah do riadku výdavku — **len** pre deterministickú poruchu
/// jedného riadku (test čiastočného zlyhania, brána koša a statusu).
/// Produkčná cesta k takémuto stavu neexistuje (REST validuje menu pri
/// create; status menia len rozhodnutia).
fn poison_expense(shared: &SharedStore, expense_id: &str, column: &str, value: &str) {
    assert!(
        matches!(column, "currency" | "status" | "trashed_on"),
        "test poškodzuje len známe stĺpce, nie {column}"
    );
    let sql = format!("UPDATE fin_expense SET {column} = ?1 WHERE expense_id = ?2");
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let n = s
        .module_conn()
        .execute(&sql, rusqlite::params![value, expense_id])
        .unwrap();
    assert_eq!(n, 1, "jadro testu sa nenašiel výdavok {expense_id}");
}

/// Počet riadkov `fin_expense_reminder_log` knihy.
fn reminder_rows(shared: &SharedStore, book_id: &str) -> i64 {
    q_i64(
        shared,
        "SELECT COUNT(*) FROM fin_expense_reminder_log WHERE book_id = ?1",
        &[&book_id],
    )
    .expect("tabuľka musí existovať")
}

fn run_url(book_id: &str) -> String {
    format!("/m/finance/books/{book_id}/expense-reminders/run")
}

/// Beh RESTom pre referenčný deň `DAY` (default kanál `inbox`).
async fn run_day(app: &axum::Router, token: &str, book_id: &str) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        &run_url(book_id),
        Some(token),
        Some(json!({"reference": DAY})),
    )
    .await
}

// ===========================================================================
// 1) migrácia V28 — up na prázdnej DB (podmienka directora: číslo + bumpy)
// ===========================================================================

#[test]
fn wi536_migracia_v28_up_na_prazdnej_db() {
    // Konštantné tvrdenia — prasknú pri kompilácii (vzor wi532).
    const _: () = assert!(
        finance::FIN_SCHEMA_VERSION == 31,
        "WI 536 zdvíha schému na 28 (V28 fin_expense_reminder_log, písomné OK \
         riaditeľa #6507 možnosť B); slot 29 patrí WI 539 (V29 fin_member.valid_until, písomné OK riaditeľa #6508) — rebrík 1..=29 drží stráž d62"
    );
    const _: () = assert!(
        finance::FIN_PROJECTION_VERSION == 21,
        "WI 536 NEDVÍHA projekciu — tabuľa fin_expense_reminder_log nie je \
         vo feede súčtu (nie je v op-logu; presne ten istý argument ako \
         fin_reminder_log vo WI 338)"
    );

    let shared = store();
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.apply_module_migrations(
            finance::FIN_ID,
            finance::FIN_SCHEMA_VERSION,
            &finance::FINANCE.migrations(),
        )
        .unwrap();
    }

    // rebrík súvislý 1..=29 (D-62)
    let versions: Vec<i64> = finance::FINANCE
        .migrations()
        .iter()
        .map(|m| m.version)
        .collect();
    assert_eq!(
        versions,
        (1..=31).collect::<Vec<i64>>(),
        "rebrík musí byť súvislý 1..=31"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM module_schema WHERE module_id = 'finance' AND version = 28 AND state = 'applied'",
            &[],
        ),
        Some(1),
        "migrácia V28 musí byť aplikovaná"
    );

    // DDL: STRICT, PK per deň, tvar zrkadlí fin_reminder_log (7 stĺpcov)
    let ddl = q_text(
        &shared,
        "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'fin_expense_reminder_log'",
        &[],
    )
    .expect("tabuľka fin_expense_reminder_log musí vzniknúť");
    assert!(ddl.contains("STRICT"), "tabuľka musí byť STRICT: {ddl}");
    assert!(
        ddl.contains("PRIMARY KEY (book_id, expense_id, generated_on, channel)"),
        "PK musí byť (book_id, expense_id, generated_on, channel): {ddl}"
    );
    let cols = q_i64(
        &shared,
        "SELECT COUNT(*) FROM pragma_table_info('fin_expense_reminder_log')",
        &[],
    );
    assert_eq!(
        cols,
        Some(7),
        "fin_expense_reminder_log má 7 stĺpcov — zrkadlí fin_reminder_log"
    );
    // lookup index zrkadlí fin_reminder_log_lookup
    let idx = q_text(
        &shared,
        "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = 'fin_expense_reminder_log_lookup'",
        &[],
    );
    assert!(idx.is_some(), "index fin_expense_reminder_log_lookup musí vzniknúť");

    // **G2 abeceda:** žiadny iný dosiahnuteľný constraint — `sent_on` je
    // jediná možná NULL stĺpce a STRICT odmietne zlý typ (inak by
    // `INSERT OR IGNORE` prehltol ich chybu ticho).
    let strict = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute(
                "INSERT INTO fin_expense_reminder_log (book_id, expense_id, generated_on, channel, message_hash, created_at) \
                 VALUES ('b','e','2026-03-20','inbox','h','necele_cislo')",
                [],
            )
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default()
    };
    assert!(
        strict.contains("integer") || strict.contains("INTEGER"),
        "STRICT musela odmietnuť reťazec v INTEGER stĺpci created_at: {strict}"
    );
}

// ===========================================================================
// 2) down path (podmienka directora #6507): prázdna aj naplnená DB
// ===========================================================================

#[tokio::test]
async fn wi536_up_down_na_naplnej_db() {
    let shared = store();
    let app = router_with(shared.clone(), "wi536-updown");
    let (book_id, _channel, _owner, token) = book(&app, &shared, "wi536-updown").await;
    let expense_id = make_expense_with(&app, &token, &book_id, 70_00).await;

    // napln tabuľku behom (default politika: prah 0, výdavok 7000 nad ním)
    let (status, body) = run_day(&app, &token, &book_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(reminder_rows(&shared, &book_id), 1, "jeden riadok pred DOWNom");

    // DOWN na NAPLNENEJ DB — tabuľka s riadkami sa zníže (down je
    // neregistrovaný, rebrík je dopredu, D-62).
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute_batch(finance::expense_reminder_log::MIGRATION_V28_DOWN)
            .unwrap();
    }
    assert!(
        q_text(
            &shared,
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'fin_expense_reminder_log'",
            &[],
        )
        .is_none(),
        "po DOWN tabuľka neexistuje"
    );
    assert!(
        q_text(
            &shared,
            "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = 'fin_expense_reminder_log_lookup'",
            &[],
        )
        .is_none(),
        "po DOWN musí zmiznúť aj lookup index (dropuje čisto)"
    );

    // UP znova — tabuľka existuje, PRÁZDNA: log upomienok je operačná
    // história mimo op-logu, down/up je operačný návrat a dáta z nej
    // neprepisuje replay (rovnaký vzor ako `wi532_up_down_na_naplnej_db`).
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute_batch(finance::expense_reminder_log::MIGRATION_V28)
            .unwrap();
    }
    assert_eq!(
        reminder_rows(&shared, &book_id),
        0,
        "po UP znova je tabuľka prázdna"
    );
    let _ = expense_id;

    // DOWN na PRÁZDNEJ DB — `IF EXISTS` nestihne zlyhať.
    let empty = store();
    {
        let mut s = empty.lock().unwrap_or_else(|p| p.into_inner());
        s.apply_module_migrations(
            finance::FIN_ID,
            finance::FIN_SCHEMA_VERSION,
            &finance::FINANCE.migrations(),
        )
        .unwrap();
        s.module_conn()
            .execute_batch(finance::expense_reminder_log::MIGRATION_V28_DOWN)
            .unwrap();
        s.module_conn()
            .execute_batch(finance::expense_reminder_log::MIGRATION_V28)
            .unwrap();
    }
    assert!(
        q_text(
            &empty,
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'fin_expense_reminder_log'",
            &[],
        )
        .is_some(),
        "up/down na prázdnej DB je stabilné"
    );
}

// ===========================================================================
// 3) idempotencia dňa (AC1 + G2 + AC5)
// ===========================================================================

#[tokio::test]
async fn wi536_idempotencia_dva_behy_v_ten_isty_den_jeden_riadok() {
    let shared = store();
    let app = router_with(shared.clone(), "wi536-idem");
    let (book_id, _channel, _owner, token) = book(&app, &shared, "wi536-idem").await;
    let expense_id = make_expense_with(&app, &token, &book_id, 70_00).await;

    // prvý beh: riadok vznikol
    let (s1, r1) = run_day(&app, &token, &book_id).await;
    assert_eq!(s1, StatusCode::OK, "{r1}");
    assert_eq!(r1["generated"].as_array().unwrap().len(), 1, "{r1}");
    assert_eq!(r1["generated"][0]["expense_id"], json!(expense_id), "{r1}");
    assert_eq!(r1["generated"][0]["generated_on"], json!(DAY), "{r1}");
    assert_eq!(r1["generated"][0]["channel"], json!("inbox"), "{r1}");
    // D-68: suma je reťazec minor units, nikdy JSON číslo.
    assert_eq!(
        r1["generated"][0]["amount_minor"],
        json!("7000"),
        "D-68: amount_minor ako reťazec: {r1}"
    );
    assert_eq!(r1["generated"][0]["currency"], json!("EUR"), "{r1}");
    assert_eq!(reminder_rows(&shared, &book_id), 1, "prvý beh: 1 riadok");

    // druhý beh ten istý deň: **už existuje**, žiadny druhý riadok.
    // Rozhoduje INSERT OR IGNORE + changes() (G2), nie predkontrolný SELECT.
    let (s2, r2) = run_day(&app, &token, &book_id).await;
    assert_eq!(s2, StatusCode::OK, "{r2}");
    assert_eq!(r2["generated"].as_array().unwrap().len(), 0, "druhý beh nevytvorí: {r2}");
    assert_eq!(
        r2["already_present"].as_array().unwrap().len(),
        1,
        "druhý beh nahlási existujúci riadok: {r2}"
    );
    assert_eq!(
        r2["already_present"][0]["expense_id"], json!(expense_id),
        "{r2}"
    );
    assert_eq!(reminder_rows(&shared, &book_id), 1, "dva behy = 1 záznam (AC1)");

    // Doménová cesta tej istej idempotencie: `record_expense_reminder`
    // rozlíšava vložené (true) od ignorovaného (false) cez `changes()`.
    let first = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::expense_reminder_log::record_expense_reminder(
            s.read_conn(),
            &book_id,
            &expense_id,
            DAY,
            "inbox",
            "a".repeat(64).as_str(),
            1_700_000_000,
        )
        .unwrap()
    };
    let second = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::expense_reminder_log::record_expense_reminder(
            s.read_conn(),
            &book_id,
            &expense_id,
            DAY,
            "inbox",
            "b".repeat(64).as_str(),
            1_700_000_001,
        )
        .unwrap()
    };
    assert!(!first && !second, "kľúč už existoval: oba behy ignorované");
    assert_eq!(reminder_rows(&shared, &book_id), 1, "ani doménový duplicate nepridal");
}

// ===========================================================================
// 4) prah politiky + required_approvers (AC2, D-37 — žiadne druhé pravidlo)
// ===========================================================================

#[tokio::test]
async fn wi536_prah_politiky_a_required_approvers() {
    let shared = store();
    let app = router_with(shared.clone(), "wi536-prah");
    let (book_id, _channel, _owner, token) = book(&app, &shared, "wi536-prah").await;

    // --- default politika: required_over absent → 0, approvers default 1 (WI 402)
    let e_default = make_expense_with(&app, &token, &book_id, 50_00).await;
    let (s, r) = run_day(&app, &token, &book_id).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(
        r["generated"].as_array().unwrap().len(),
        1,
        "default prah 0: výdavok 5000 nad ním → upomienka: {r}"
    );

    // --- prah 100_00: pod prahom a presne na prahu žiadna upomienka,
    // nad prahom áno (strictly greater — konvencia `required_approvers_for`).
    set_setting(&shared, &book_id, finance::expenses::KEY_REQUIRED_OVER, "10000");
    let e_under = make_expense_with(&app, &token, &book_id, 50_00).await;
    let e_edge = make_expense_with(&app, &token, &book_id, 10_000).await;
    let e_over = make_expense_with(&app, &token, &book_id, 10_001).await;
    // vyprázdni log a začni od nuly (beh z predchádzajúcej politiky)
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute(
                "DELETE FROM fin_expense_reminder_log WHERE book_id = ?1",
                rusqlite::params![book_id.as_str()],
            )
            .unwrap();
    }
    let (s, r) = run_day(&app, &token, &book_id).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let gen = r["generated"].as_array().unwrap().clone();
    assert_eq!(gen.len(), 1, "len výdavok nad prahom: {r}");
    assert_eq!(gen[0]["expense_id"], json!(e_over), "nad prahom: {r}");
    let ids: Vec<&str> = gen.iter().map(|g| g["expense_id"].as_str().unwrap()).collect();
    assert!(!ids.contains(&e_under.as_str()), "pod prahom: {r}");
    assert!(!ids.contains(&e_edge.as_str()), "presne na prahu: {r}");
    assert_eq!(reminder_rows(&shared, &book_id), 1);

    // --- required_approvers rešpektovaný, žiadne druhé pravidlo: výdavok
    // nad prahom sa upomína aj pri 3 schvaľovateľoch (gate je suma, nie
    // počet); text/hash sa LEN zmenia, lebo sa zmenil počet v texte.
    let hash_pred = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.read_conn()
            .query_row(
                "SELECT message_hash FROM fin_expense_reminder_log WHERE book_id = ?1 AND expense_id = ?2",
                rusqlite::params![book_id.as_str(), e_over.as_str()],
                |r| r.get::<_, String>(0),
            )
            .unwrap()
    };
    set_setting(
        &shared,
        &book_id,
        finance::expenses::KEY_REQUIRED_APPROVERS,
        "3",
    );
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute(
                "DELETE FROM fin_expense_reminder_log WHERE book_id = ?1",
                rusqlite::params![book_id.as_str()],
            )
            .unwrap();
    }
    let (s, r) = run_day(&app, &token, &book_id).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let gen = r["generated"].as_array().unwrap().clone();
    assert_eq!(gen.len(), 1, "nad prahom sa upomína vždy: {r}");
    assert_eq!(gen[0]["expense_id"], json!(e_over), "{r}");
    let hash_po = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.read_conn()
            .query_row(
                "SELECT message_hash FROM fin_expense_reminder_log WHERE book_id = ?1 AND expense_id = ?2",
                rusqlite::params![book_id.as_str(), e_over.as_str()],
                |r| r.get::<_, String>(0),
            )
            .unwrap()
    };
    assert_ne!(
        hash_pred, hash_po,
        "počet schvaľovateľov v texte sa zmenil → hash iný (ten istý hashovač, D-37)"
    );
    let _ = e_default;
}

#[tokio::test]
async fn wi536_nie_pending_a_kos_sa_neupominaju() {
    // D-09 + status brána: upomienka patí len `pending` mimo koša.
    let shared = store();
    let app = router_with(shared.clone(), "wi536-status");
    let (book_id, _channel, _owner, token) = book(&app, &shared, "wi536-status").await;
    let e_pending = make_expense_with(&app, &token, &book_id, 70_00).await;
    let e_approved = make_expense_with(&app, &token, &book_id, 80_00).await;
    let e_trashed = make_expense_with(&app, &token, &book_id, 90_00).await;

    // test-only priamy zásah: status/trash mimo REST (produkčná cesta ich
    // mení len rozhodnutiami / expense_update).
    poison_expense(&shared, &e_approved, "status", "approved");
    poison_expense(&shared, &e_trashed, "trashed_on", "2026-03-01");

    let (s, r) = run_day(&app, &token, &book_id).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let gen = r["generated"].as_array().unwrap().clone();
    assert_eq!(gen.len(), 1, "len pending mimo koša: {r}");
    assert_eq!(gen[0]["expense_id"], json!(e_pending), "{r}");
    assert_eq!(reminder_rows(&shared, &book_id), 1);
}

// ===========================================================================
// 5) jedna zlá položka nezruší ostatné (AC3)
// ===========================================================================

#[tokio::test]
async fn wi536_jedna_zla_polozka_nezrusi_ostatne() {
    let shared = store();
    let app = router_with(shared.clone(), "wi536-part");
    let (book_id, _channel, _owner, token) = book(&app, &shared, "wi536-part").await;
    let e_good = make_expense_with(&app, &token, &book_id, 70_00).await;
    let e_bad = make_expense_with(&app, &token, &book_id, 80_00).await;

    // poruchový riadok: výdavok bez meny — text upomienky by niesol sumu
    // bez jednotky (D-127). REST sem taký riadok nedá (`expense_currency_
    // mismatch` pri create), ale doména má naň hlasný per-položkový kód.
    poison_expense(&shared, &e_bad, "currency", "");

    let (s, r) = run_day(&app, &token, &book_id).await;
    // **Karta: HTTP 200**, nie 500 — časť knihy sa spracovala.
    assert_eq!(s, StatusCode::OK, "čiastočné zlyhanie je 200: {r}");
    let errors = r["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1, "chyba práve jednej položky: {r}");
    assert_eq!(errors[0]["expense_id"], json!(e_bad), "{errors:?}");
    assert!(
        errors[0]["error"]
            .as_str()
            .unwrap_or_default()
            .contains(finance::expense_reminder_log::CODE_EXPENSE_REMINDER_CURRENCY_INVALID),
        "chyba je menovitá, nie surová veta: {errors:?}"
    );
    // **Ostatné položky spracované zostali** — jadro akceptačného kritéria.
    let gen = r["generated"].as_array().unwrap();
    assert_eq!(gen.len(), 1, "dobrá položka dostala upomienku: {r}");
    assert_eq!(gen[0]["expense_id"], json!(e_good), "{gen:?}");
    assert_eq!(reminder_rows(&shared, &book_id), 1);
}

// ===========================================================================
// 6) finbak restore tabuľku zámerne NEOBNOVÍ (podmienka directora #6507)
// ===========================================================================

#[tokio::test]
async fn wi536_finbak_restore_neobnovi_riadky() {
    // **Dokumentácia zámeru (director #6507):** obnova archívu je **replay
    // LOGu** tou istou deterministickou `apply_op` do novej knihy. Tabuľka
    // `fin_expense_reminder_log` je **mimo logu operácií** (rovnako
    // `fin_reminder_log`, D-178) — žiadna operácia, ktorú by replay aplikoval,
    // teda neexistuje. Restore teda riadky upomienok **zámerne neobnoví**:
    // log upomienok je operačná história, nie obsah knihy. Dôsledok je menšia
    // chyba než obnoviť riadky viazané na `book_id`, ktorý replay nepozná.
    let (shared, _dir) = temp_store("wi536-finbak");
    let app = router_with(shared.clone(), "wi536-finbak");
    let (book_id, _channel, _owner, token) = book(&app, &shared, "wi536-finbak").await;
    let _expense_id = make_expense_with(&app, &token, &book_id, 70_00).await;
    let (s, r) = run_day(&app, &token, &book_id).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(reminder_rows(&shared, &book_id), 1, "seed: riadok pred zálohou");

    // záloha (archív = log + metadáta; obnova = replay tou istou apply_op)
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/backup"),
        Some(&token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "backup: {body}");
    let archive_id = body["archive_id"].as_str().unwrap().to_string();

    // obnova do NOVEJ knihy
    let (status, body) = call(
        &app,
        Method::POST,
        "/m/finance/books/restore",
        Some(&token),
        Some(json!({
            "archive_id": archive_id,
            "source_book_id": book_id,
            "name": "wi536-finbak"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "restore: {body}");
    let new_book = body["book"]["book_id"].as_str().unwrap().to_string();
    assert_ne!(new_book, book_id, "restore musí vytvoriť NOVÚ knihu");

    // **ZÁMERNE NEOBNOVÍ:** v novej knihe 0 riadkov upomienok — replay LOGu
    // ich nemá odkiaľ prevziať (tabuľa je mimo op-logu). Zdrojová kniha si
    // svoje riadky drží (rebuild/obnova cudziu knihu nemaže).
    assert_eq!(
        reminder_rows(&shared, &new_book),
        0,
        "restore nesmie obnoviť fin_expense_reminder_log — tabuľa je mimo \
         op-logu, operačná história sa preniesť nedá (rovnako fin_reminder_log)"
    );
    assert_eq!(
        reminder_rows(&shared, &book_id),
        1,
        "zdrojová kniha prichádza o riadky len rebuildom, nie cudzie obnovou"
    );
}

// ===========================================================================
// 7) rebuild po wipe (G4): tabuľka PATRÍ do wipe listu
// ===========================================================================

#[tokio::test]
async fn wi536_rebuild_po_wipe_vymaze_a_run_obnovi() {
    let shared = store();
    let app = router_with(shared.clone(), "wi536-rebuild");
    let (book_id, _channel, _owner, token) = book(&app, &shared, "wi536-rebuild").await;
    let _expense_id = make_expense_with(&app, &token, &book_id, 70_00).await;
    let (s, r) = run_day(&app, &token, &book_id).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(reminder_rows(&shared, &book_id), 1, "seed");

    let zivy = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &book_id).expect("checksum pred")
    };
    let rebuilt = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &book_id).expect("rebuild")
    };
    assert_eq!(
        rebuilt, zivy,
        "rebuild z logu = živá projekcia — tabuľa nie je vo feede, súčet sa \
         nemení (FIN_PROJECTION_VERSION 20 ostáva)"
    );

    // **G4 ponaučenie:** keby tabuľka nebola vo wipe liste, rebuild by o nej
    // prišiel (osirotene riadky) — teraz ju mažie a replay ju neobnoví
    // (nie je v op-logu). Dôsledok je zdokumentovaný a zmeraný: po rebuildu
    // kniha nevie, kedy naposledy upomínala.
    assert_eq!(
        reminder_rows(&shared, &book_id),
        0,
        "rebuild wipe musí vymazať fin_expense_reminder_log tejto knihy \
         (rovnaký vzor ako fin_reminder_log, wi338_rebuild_knihy_vymaze_log)"
    );

    // ...a beh ju **regeneruje** — upomienky sú opakovateľné.
    let (s, r) = run_day(&app, &token, &book_id).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(
        r["generated"].as_array().unwrap().len(),
        1,
        "po rebuildu beh vygeneruje znova: {r}"
    );
    assert_eq!(reminder_rows(&shared, &book_id), 1, "riadok znova existuje");
}

// ===========================================================================
// 8) PURGE/COUNT brána (WI 295)
// ===========================================================================

#[tokio::test]
async fn wi536_purge_count_brana_pozna_tabulku() {
    // Zdrojové tvrdenia: PURGE_SQL maže, COUNT_SQL počíta. Schema-driven
    // brána `wi295_brana_kompletnosti_fin_tabuliek` by bez týchto riadkov
    // zčervenala sama — tu je priamy dôkaz oboch strán.
    assert!(
        finance::PURGE_SQL.contains("DELETE FROM fin_expense_reminder_log"),
        "PURGE_SQL musí mazať fin_expense_reminder_log (WI 295)"
    );
    assert!(
        finance::COUNT_SQL.contains("FROM fin_expense_reminder_log"),
        "COUNT_SQL musí počítať fin_expense_reminder_log — admin_module_purge \
         počíta purged = before - after z COUNT_SQL (WI 295)"
    );

    let shared = store();
    let app = router_with(shared.clone(), "wi536-purge");
    let (book_id, _channel, _owner, token) = book(&app, &shared, "wi536-purge").await;
    let _expense_id = make_expense_with(&app, &token, &book_id, 70_00).await;
    let (s, r) = run_day(&app, &token, &book_id).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(reminder_rows(&shared, &book_id), 1, "seed nesmie byť vacuálny");

    let before = q_i64(&shared, finance::COUNT_SQL, &[]).expect("COUNT_SQL pred");
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute_batch(finance::PURGE_SQL)
            .expect("PURGE_SQL");
    }
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_expense_reminder_log", &[]),
        Some(0),
        "po purgu nesmú byť osirotené riadky upomienok (WI 295)"
    );
    assert_eq!(
        q_i64(&shared, finance::COUNT_SQL, &[]),
        Some(0),
        "delta pred/za purgom musí byť 0"
    );
    assert!(before > 0, "COUNT_SQL pred purgom musí byť kladný: {before}");
}

// ===========================================================================
// 9) súčet knihy sa po zápise nezmení (tabuľa nie je vo feede)
// ===========================================================================

#[tokio::test]
async fn wi536_sucet_knihy_sa_po_zapise_nezmeni() {
    // Rovnaký dôkaz ako `wi338_sucet_knihy_sa_po_zapise_nezmeni`: riadok
    // mimo op-logu do súčtu knihy patríť nemôže — inak by rebuild klamal.
    let shared = store();
    let app = router_with(shared.clone(), "wi536-sucet");
    let (book_id, _channel, _owner, token) = book(&app, &shared, "wi536-sucet").await;
    let _expense_id = make_expense_with(&app, &token, &book_id, 70_00).await;

    let pred = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &book_id).expect("checksum pred")
    };
    let (status, body) = run_day(&app, &token, &book_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(reminder_rows(&shared, &book_id), 1, "seed");
    let po = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &book_id).expect("checksum po")
    };
    assert_eq!(
        pred, po,
        "zápis upomienky nesmie zmeniť súčet knihy — tabuľa nie je vo feede \
         (FIN_PROJECTION_VERSION 20 ostáva)"
    );
}

// ===========================================================================
// 10) preteky (AC5): dva concurrently behy ten istý deň → 1 záznam
// ===========================================================================

#[tokio::test]
async fn wi536_preteky_dva_behy_jeden_riadok() {
    // Dva behy v **samostatných spojeniach** tej istej DB (WAL), synchr. na
    // bariére — PK + `INSERT OR IGNORE` musia rozhodnúť, nie poradie.
    let (shared, dir) = temp_store("wi536-race");
    let app = router_with(shared.clone(), "wi536-race");
    let (book_id, _channel, _owner, token) = book(&app, &shared, "wi536-race").await;
    let _expense_id = make_expense_with(&app, &token, &book_id, 70_00).await;
    let db_path = dir.join("myhsn.db");

    let barrier = Arc::new(Barrier::new(2));
    let mut handles = Vec::new();
    for _ in 0..2 {
        let p = db_path.clone();
        let b = book_id.clone();
        let bar = barrier.clone();
        handles.push(std::thread::spawn(move || {
            let conn = rusqlite::Connection::open(&p).expect("druhé spojenie");
            conn.busy_timeout(Duration::from_secs(10)).unwrap();
            bar.wait();
            finance::expense_reminder_log::run_for_day(&conn, &b, DAY, "inbox", 1_700_000_000)
        }));
    }
    let r1 = handles.remove(0).join().expect("vlákno 1").expect("beh 1");
    let r2 = handles.remove(0).join().expect("vlákno 2").expect("beh 2");

    let generated = r1.generated.len() + r2.generated.len();
    let already = r1.already_present.len() + r2.already_present.len();
    assert_eq!(
        generated, 1,
        "práve jeden beh vložil riadok: r1={:?} r2={:?}",
        r1.generated, r2.generated
    );
    assert_eq!(
        already, 1,
        "druhý beh ho ignoroval (changes() == 0): r1={:?} r2={:?}",
        r1.already_present, r2.already_present
    );
    assert_eq!(reminder_rows(&shared, &book_id), 1, "PK + INSERT OR IGNORE rozhodli");
}

// ===========================================================================
// 11) práva (AC4): nie-člen 404, člen bez role 403, manažér 200
// ===========================================================================

#[tokio::test]
async fn wi536_prava_neclen_404_a_rola_403_not_manager() {
    let shared = store();
    let app = router_with(shared.clone(), "wi536-prava");
    let (book_id, _channel, _owner, owner_token) = book(&app, &shared, "wi536-prava").await;
    let _expense_id = make_expense_with(&app, &owner_token, &book_id, 70_00).await;

    // nie-člen: 404 `book_not_found` — fail-closed, existencia knihy sa
    // neprezrádza (rovnaký kód ako fakturačný beh).
    let cudzy_seed = seed_for("cudzy-uzivatel-536");
    let (_cudzy_id, cudzy_token) = make_session(&shared, "cudzy-536", &[&cudzy_seed]);
    let (s, e) = run_day(&app, &cudzy_token, &book_id).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{e}");
    assert_eq!(e["code"], json!("book_not_found"), "{e}");

    // členovia bez manažérskej role: 403 `not_manager` (matica
    // `expense_reminders_run` = owner | manager, D-36/D-37).
    for role in ["reader", "member", "accountant"] {
        let t = add_member(&app, &shared, &owner_token, &book_id, role, role).await;
        let (s, e) = run_day(&app, &t, &book_id).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "rola {role}: {e}");
        assert_eq!(e["code"], json!("not_manager"), "rola {role}: {e}");
    }

    // vlastník (manažér knihy): 200.
    let (s, r) = run_day(&app, &owner_token, &book_id).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["generated"].as_array().unwrap().len(), 1, "{r}");
}

// ===========================================================================
// 12) zlé vstupy → hlasné menovité kódy (AC3, D-64)
// ===========================================================================

#[tokio::test]
async fn wi536_zle_vstupy_maju_menovity_kod() {
    let shared = store();
    let app = router_with(shared.clone(), "wi536-bad");
    let (book_id, _channel, _owner, token) = book(&app, &shared, "wi536-bad").await;

    // referencia v budúcnosti — rovnaký kód ako fakturačný beh (D-37).
    let (s, e) = call(
        &app,
        Method::POST,
        &run_url(&book_id),
        Some(&token),
        Some(json!({"reference": "2999-01-01"})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");
    assert_eq!(e["code"], json!("reminder_reference_future"), "{e}");

    // kalendárne neplatné dni — hlasný `reminder_date_invalid`.
    for bad in ["2026-02-30", "2026-13-01", "20.3.2026", ""] {
        let (s, e) = call(
            &app,
            Method::POST,
            &run_url(&book_id),
            Some(&token),
            Some(json!({"reference": bad})),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "reference {bad:?}: {e}");
        assert_eq!(e["code"], json!("reminder_date_invalid"), "{bad:?}: {e}");
    }

    // kanál mimo abecedy — `reminder_channel_invalid` (abeceda je zdieľaná
    // s fakturami, žiadna druhá, D-37).
    let (s, e) = call(
        &app,
        Method::POST,
        &run_url(&book_id),
        Some(&token),
        Some(json!({"reference": DAY, "channel": "email"})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");
    assert_eq!(e["code"], json!("reminder_channel_invalid"), "{e}");

    // neznámy kľúč v tele: strojový kód `unknown_field` (WI 149, D-64).
    let (s, e) = call(
        &app,
        Method::POST,
        &run_url(&book_id),
        Some(&token),
        Some(json!({"refernce": DAY})),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{e}");
    assert_eq!(e["code"], json!("unknown_field"), "{e}");
}

// ===========================================================================
// 13) rebrík a piny (D-62, D-35)
// ===========================================================================

#[tokio::test]
async fn wi536_ladder_a_piny_sedia() {
    let shared = store();
    let app = router_with(shared.clone(), "wi536-ladder");
    let (_book_id, _channel, _owner, _token) = book(&app, &shared, "wi536-ladder").await;

    // rebrík súvislý 1..=FIN_SCHEMA_VERSION (D-62)
    let versions: Vec<i64> = finance::FINANCE
        .migrations()
        .iter()
        .map(|m| m.version)
        .collect();
    assert_eq!(
        versions,
        (1..=finance::FIN_SCHEMA_VERSION).collect::<Vec<i64>>(),
        "ladder musí byť súvislý (D-62)"
    );
    assert_eq!(finance::FINANCE.version(), finance::FIN_SCHEMA_VERSION);
    // projekcia BEZ ZMENY (podmienka directora #6507): tabuľa nie je vo feede
    assert_eq!(finance::FIN_PROJECTION_VERSION, 21);

    // OP_TYPES NEMEŇ (62) — žiadne nové op: zoznam povolených typov v chybe
    // parse_op neobsahuje upomienkové typy a obsah `fin_expense_reminder_`.
    let err = finance::parse_op(
        r#"{"op_id":"11111111-1111-4111-8111-111111111111","type":"__wi536_neznamy__","book_id":"11111111-1111-4111-8111-111111111111","ts":1,"by":"aa","data":{}}"#,
    )
    .map(|_| String::new())
    .unwrap_err()
    .reason;
    assert!(
        !err.contains("reminder"),
        "OP_TYPES nesmie obsahovať upomienkové opy: {err}"
    );

    // down konštanta existuje a dropuje obe objekty (D-62: neregistrovaná).
    let down = finance::expense_reminder_log::MIGRATION_V28_DOWN;
    assert!(down.contains("DROP TABLE IF EXISTS fin_expense_reminder_log"));
    assert!(down.contains("DROP INDEX IF EXISTS fin_expense_reminder_log_lookup"));
    assert!(
        !finance::FINANCE
            .migrations()
            .iter()
            .any(|m| m.sql.contains("DROP TABLE")),
        "down nesmie byť v rebríku (rebrík je dopredu, D-62)"
    );
}

// ===========================================================================
// 14) text upomienky neobsahuje e-mailovú adresu (AC4)
// ===========================================================================

#[test]
fn wi536_text_upomienky_bez_emailu() {
    let (subject, text) =
        finance::expense_reminder_log::build_expense_reminder_text("e-536-abc", 70_00, "EUR", 2);
    for (name, s) in [("subject", &subject), ("text", &text)] {
        assert!(
            !s.contains('@'),
            "{name} nesmie obsahovať e-mailovú adresu (AC4): {s}"
        );
        assert!(
            !s.to_lowercase().contains("mailto"),
            "{name} nesmie obsahovať mailto: {s}"
        );
    }
    // suma je celé číslo minor units (D-35), nie float
    assert!(text.contains("7000"), "suma v texte: {text}");
    assert!(!text.contains("70.00"), "žiaden float tvar sumy: {text}");
}

#[tokio::test]
async fn wi536_log_riedok_bez_emailu_a_hash_hex() {
    let shared = store();
    let app = router_with(shared.clone(), "wi536-noemail");
    let (book_id, _channel, _owner, token) = book(&app, &shared, "wi536-noemail").await;
    let _expense_id = make_expense_with(&app, &token, &book_id, 70_00).await;
    let (s, r) = run_day(&app, &token, &book_id).await;
    assert_eq!(s, StatusCode::OK, "{r}");

    // report aj tabuľa: žiadny '@' nikde, hash je hex64 (blake3).
    let hash = q_text(
        &shared,
        "SELECT message_hash FROM fin_expense_reminder_log WHERE book_id = ?1",
        &[&book_id.as_str()],
    )
    .expect("riadok");
    assert_eq!(hash.len(), 64, "blake3 hex: {hash}");
    assert!(hash.chars().all(|c| c.is_ascii_hexdigit()), "hex: {hash}");
    let dump = r.to_string();
    assert!(!dump.contains('@'), "report nesie e-mailovú adresu: {dump}");
    // sent_on je NULL — odosielanie neexistuje (logika M2 #4201).
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_expense_reminder_log WHERE book_id = ?1 AND sent_on IS NOT NULL",
            &[&book_id.as_str()],
        ),
        Some(0),
        "sent_on zostáva NULL"
    );
}
