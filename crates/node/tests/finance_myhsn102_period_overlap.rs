#![cfg(feature = "module-finance")]
//! **MYHSN-102-dup / karta 570:** informačný report `period_overlap` pri CSV
//! importe — detekcia prekrývajúceho sa obdobia výpisu pri driftujúcom texte.
//!
//! Testy sú **cez REST** (celý router, JSON obálkou telom), rovnaká vrstva
//! ako `finance_wi345_csv_import_commit.rs`, pretože kartou sledované
//! pravidlo je „náhľad aj zápis hlásia prekrývajúce sa obdobie a zachovajú
//! existujúce správanie".
//!
//! # Čo strážia (mená doslovne zo zadania karty)
//!
//! * `myhsn102_nahlad_hlasi_period_overlap_a_nic_nezapise` — preview response
//!   nesie `period_overlap` (rozsah batchu, počet existujúcich transakcií,
//!   uvoľnené zhody `notes_diff`/`payee_diff`/`both_diff`), identický riadok
//!   sa do zhôd nedostáva (jeho doménou je 409 stráž) a **nič sa nezapisuje**
//!   (žiadný marker `fin_applied_op` po náhľade).
//! * `myhsn102_commit_identicky_riadok_stale_hlasi_409` — regresný pin:
//!   identický riadok naprieč súbormi ostáva hlasný
//!   `import_conflict_with_existing_data` a nič sa nezapíše.
//! * `myhsn102_commit_hlasi_rovnaky_report_co_nahlad` — zápis po importe
//!   nesie rovnaký súhrn (počty + zoznam zhôd), driftujúce riadky sa
//!   importujú a prekrývané obdobie je vidieť aj po_facto.
//! * `myhsn102_pracna_kniha_nulove_hodnoty_bez_panu` — prázdna kniha →
//!   `period_overlap` s nulami, žiadny pan.
//!
//! # Konvencie
//!
//! Sumy sú i64 minor units v miere účtu (EUR → 2): `-12,50` → `-1250`.
//! Fyzické čísla riadkov: hlavička je riadok 1, dátové riadky 2, 3, …

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use node::api::SharedStore;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (vzor `finance_wi345_csv_import_commit.rs`) -------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-myhsn102-test-media")),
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

fn make_session(shared: &SharedStore, username: &str) -> ([u8; 32], String) {
    let seed = seed_for(username);
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let acc = s.create_account(username, DUMMY_PHC, now()).unwrap();
    s.attest_device_key(&acc.id, &DevicePublicKey::from_seed(&seed), "zariadenie-0", now())
        .unwrap();
    let token = node::auth::new_session_token();
    s.put_session(&node::auth::hash_session_token(&token), &acc.id, now(), 3600)
        .unwrap();
    (acc.id, to_hex_local(&token))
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
    let (_acc, token) = make_session(shared, username);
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

async fn make_account(app: &axum::Router, token: &str, book_id: &str, body: Value) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(token),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "ucet: {resp}");
    resp["account_id"].as_str().unwrap().to_string()
}

async fn make_category(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    name: &str,
    kind: &str,
) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/categories"),
        Some(token),
        Some(json!({"name": name, "kind": kind})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kategoria {name}: {resp}");
    resp["category_id"].as_str().unwrap().to_string()
}

async fn make_payee(app: &axum::Router, token: &str, book_id: &str, name: &str) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/payees"),
        Some(token),
        Some(json!({"name": name})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "priemca {name}: {resp}");
    resp["payee_id"].as_str().unwrap().to_string()
}

/// Počty riadkov v tabuľkách, ktorých sa import dotýka — dôkaz
/// „nič sa nezapisuje" meraný na počtoch, nie na odpovedi.
fn table_counts(shared: &SharedStore) -> (i64, i64, i64) {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let q = |sql: &str| -> i64 {
        s.read_conn()
            .query_row(sql, [], |row| row.get::<_, i64>(0))
            .expect("počet riadkov")
    };
    (
        q("SELECT COUNT(*) FROM fin_transaction"),
        q("SELECT COUNT(*) FROM fin_applied_op"),
        q("SELECT COUNT(*) FROM records"),
    )
}

/// `tx_id` existujúcich transakcií knihy zoradených podľa dátumu — pre
/// asercie, že zhoda menuje tú správnu existujúcu transakciu.
fn tx_ids_by_date(shared: &SharedStore, book_id: &str) -> Vec<(String, String)> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let mut stmt = s
        .read_conn()
        .prepare(
            "SELECT date, tx_id FROM fin_transaction WHERE book_id = ?1 ORDER BY date, tx_id",
        )
        .expect("prepare");
    stmt.query_map([book_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .expect("query")
        .collect::<rusqlite::Result<Vec<_>>>()
        .expect("rows")
}

/// Obálka CSV commitu (vzor WI 345): `file` je hex, `;` oddeľovač, `,`
/// desatinná čiarka, `account_id` je cieľ účtu.
fn envelope(csv: &str, account_id: &str) -> Value {
    json!({
        "file": to_hex_local(csv.as_bytes()),
        "account_id": account_id,
        "delimiter": ";",
        "decimal_sep": ",",
    })
}

/// Obálka CSV **náhľadu** — bez `account_id` (náhľadová obálka ho zakazuje,
/// D-75); inak rovná gramatika ako commit (WI 391).
fn preview_envelope(csv: &str) -> Value {
    json!({
        "file": to_hex_local(csv.as_bytes()),
        "delimiter": ";",
        "decimal_sep": ",",
    })
}

async fn commit(app: &axum::Router, token: &str, book_id: &str, body: Value) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(token),
        Some(body),
    )
    .await
}

async fn preview(app: &axum::Router, token: &str, book_id: &str, body: Value) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/import/preview"),
        Some(token),
        Some(body),
    )
    .await
}

// --- vstupy -----------------------------------------------------------------

/// Kniha s účtom (EUR, skala 2), kategóriami `Jedlo`, `Doprava` a príjemcami
/// `Pekáreň`, `Tanko` a `Tanko NL` (druhý menovaný existuje preto, aby
/// drift príjemcu pri commite prešiel rezerváciou mena na existujúci ID).
struct Setup {
    book_id: String,
    token: String,
    account_id: String,
}

async fn setup(shared: &SharedStore, app: &axum::Router, user: &str) -> Setup {
    let (book_id, token) = create_book_as(app, shared, user).await;
    let account_id = make_account(
        app,
        &token,
        &book_id,
        json!({"name": "Bežný účet", "type": "checking", "currency": "EUR"}),
    )
    .await;
    make_category(app, &token, &book_id, "Jedlo", "expense").await;
    make_category(app, &token, &book_id, "Doprava", "expense").await;
    for p in ["Pekáreň", "Tanko", "Tanko NL"] {
        make_payee(app, &token, &book_id, p).await;
    }
    Setup {
        book_id,
        token,
        account_id,
    }
}

/// Existujúci stav knihy: tri transakcie januára 2026 (fyzické riadky 2–4
/// seed súboru).
const CSV_SEED: &str = "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
                        2026-01-10;Pekáreň;-12,50;Jedlo;rožky\n\
                        2026-01-15;Tanko;-38,00;Doprava;nafta\n\
                        2026-01-25;Tanko;-7,50;Doprava;kava\n";

/// Batch prekrývajúci January 2026 — fyzické riadky 2–6:
///
/// * riadok 2 — **identický** so seed (rožky) → doména 409 stráže;
/// * riadok 3 — **drift memo** (`naftafull` vs `nafta`, 01-15) → `notes_diff`;
/// * riadok 4 — **drift príjemcu** (`Tanko NL` vs `Tanko`, memo aj dátum aj
///   suma súhlasia so seed 01-15) → `payee_diff`;
/// * riadok 5 — **drift oboch** (`Tanko NL` + `kava2` vs `Tanko` + `kava`,
///   01-25) → `both_diff`;
/// * riadok 6 — **mimo existujúceho rozsahu** (február) → žiadna zhoda.
const CSV_BATCH: &str = "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
                         2026-01-10;Pekáreň;-12,50;Jedlo;rožky\n\
                         2026-01-15;Tanko;-38,00;Doprava;naftafull\n\
                         2026-01-15;Tanko NL;-38,00;Doprava;nafta\n\
                         2026-01-25;Tanko NL;-7,50;Doprava;kava2\n\
                         2026-02-05;Pekáreň;-5,00;Jedlo;roglik\n";

/// Batch bez identického riadku (riadok 2 plného batchu) — pre commit, ktorý
/// nemá končiť 409: driftujúce riadky sa majú importovať. Fyzické čísla sa
/// posúvajú o jeden (hlavička 1, dátové riadky 2–5).
const CSV_BATCH_NO_IDENTICAL: &str =
    "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
     2026-01-15;Tanko;-38,00;Doprava;naftafull\n\
     2026-01-15;Tanko NL;-38,00;Doprava;nafta\n\
     2026-01-25;Tanko NL;-7,50;Doprava;kava2\n\
     2026-02-05;Pekáreň;-5,00;Jedlo;roglik\n";

/// Očakávaný zoznam uvoľnených zhôd (spoločný pre náhľad aj commit —
/// commit počíta report **pred** zápisom, teda o stave knihy pred importom).
fn expected_matches(tx_nafta: &str, tx_kava: &str) -> Value {
    json!([
        {"row_no": 3, "existing_tx_id": tx_nafta, "kind": "notes_diff"},
        {"row_no": 4, "existing_tx_id": tx_nafta, "kind": "payee_diff"},
        {"row_no": 5, "existing_tx_id": tx_kava,  "kind": "both_diff"},
    ])
}

// ---------------------------------------------------------------------------
// (1) NÁHĽAD: period_overlap + nič sa nezapisuje
// ---------------------------------------------------------------------------

#[tokio::test]
async fn myhsn102_nahlad_hlasi_period_overlap_a_nic_nezapise() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "myhsn102-preview").await;

    // Existujúci stav: tri transakcie v January 2026.
    let (status, resp) = commit(
        &app,
        &s.token,
        &s.book_id,
        envelope(CSV_SEED, &s.account_id),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "seed commit: {resp}");
    let ids = tx_ids_by_date(&shared, &s.book_id);
    assert_eq!(ids.len(), 3);
    let expected = expected_matches(&ids[1].1, &ids[2].1);
    let before = table_counts(&shared);

    // Náhľad prekrývajúceho batchu — report má opisovať stav PRED importom.
    let (status, resp) = preview(
        &app,
        &s.token,
        &s.book_id,
        preview_envelope(CSV_BATCH),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "náhľad: {resp}");
    let overlap = &resp["period_overlap"];
    assert!(overlap.is_object(), "period_overlap musí byť objekt: {resp}");
    // Rozsah = dátumy batchu (min/max), nie rozsah existujúcich transakcií.
    assert_eq!(overlap["from"], json!("2026-01-10"));
    assert_eq!(overlap["to"], json!("2026-02-05"));
    // Počet existujúcich transakcií v rozsahu (book-scoped).
    assert_eq!(overlap["existing_in_range"], json!(3));
    // Zhody: notes_diff / payee_diff / both_diff; identický riadok 2 chýba
    // (jeho doménou je 409 stráž, report ho nedvojí).
    assert_eq!(
        overlap["relaxed_matches"], expected,
        "uvoľnené zhody sa líšia: {resp}"
    );
    // Riadok 6 (február, mimo existujúceho rozsahu) sa v zhodách neobjaví.
    for m in overlap["relaxed_matches"].as_array().unwrap() {
        assert_ne!(m["row_no"], json!(6), "riadok mimo rozsahu nemá zhodu: {resp}");
        assert_ne!(m["row_no"], json!(2), "identický riadok nemá byť uvoľnenou zhodou: {resp}");
    }

    // **Nič sa nezapisuje** — náhľad je READ-ONLY: žiadny marker
    // `fin_applied_op`, žiadna transakcia, žiadny ledger riadok. (Počty
    // markera sú z setupu knihy + seedu; rozhodujúci je pin `after == before`.)
    let after = table_counts(&shared);
    assert_eq!(after, before, "náhľad nesmie zapísať nič: {after:?} vs {before:?}");
}

// ---------------------------------------------------------------------------
// (2) REGRESNÝ PIN: identický riadok ostáva hlasná 409 stráž
// ---------------------------------------------------------------------------

#[tokio::test]
async fn myhsn102_commit_identicky_riadok_stale_hlasi_409() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "myhsn102-409").await;

    let (status, resp) = commit(
        &app,
        &s.token,
        &s.book_id,
        envelope(CSV_SEED, &s.account_id),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "seed commit: {resp}");
    let before = table_counts(&shared);

    // Rovnaký riadok v inom súbore (iný fingerprint, iný op_id) → rovnaký
    // derivovaný tx_id → UNIQUE projekcia → hlasný 409 a **nič** sa nezapíše.
    let (status, resp) = commit(
        &app,
        &s.token,
        &s.book_id,
        envelope(CSV_BATCH, &s.account_id),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "identický riadok: {resp}");
    assert_eq!(
        resp["code"],
        json!("import_conflict_with_existing_data"),
        "menovitý kód 409 sa nemení: {resp}"
    );
    let after = table_counts(&shared);
    assert_eq!(after, before, "409 nesmie zapísať nič: {after:?} vs {before:?}");
}

// ---------------------------------------------------------------------------
// (3) COMMIT: rovnaký report ako náhľad, driftujúce riadky sa importujú
// ---------------------------------------------------------------------------

#[tokio::test]
async fn myhsn102_commit_hlasi_rovnaky_report_co_nahlad() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "myhsn102-commit").await;

    let (status, resp) = commit(
        &app,
        &s.token,
        &s.book_id,
        envelope(CSV_SEED, &s.account_id),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "seed commit: {resp}");
    let ids = tx_ids_by_date(&shared, &s.book_id);

    // Batch bez identického riadku: driftujúce aj bežné riadky sa zapišu.
    // Fyzické čísla sa posúvajú o jeden — zhody sú na riadkoch 2–4.
    let expected_shifted = json!([
        {"row_no": 2, "existing_tx_id": ids[1].1, "kind": "notes_diff"},
        {"row_no": 3, "existing_tx_id": ids[1].1, "kind": "payee_diff"},
        {"row_no": 4, "existing_tx_id": ids[2].1, "kind": "both_diff"},
    ]);
    let (status, resp) = commit(
        &app,
        &s.token,
        &s.book_id,
        envelope(CSV_BATCH_NO_IDENTICAL, &s.account_id),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    assert_eq!(resp["applied"], json!(4), "štyri operácie aplikované: {resp}");
    assert_eq!(resp["duplicate_rows_skipped"], json!(0));

    // Odpoveď commitu nesie **rovnaký** súhrn ako náhľad rovnakého batchu
    // by niesol — commit počíta report pred zápisom. Rozsah batchu je
    // 01-15..02-05, takže v ňom ležia 2 existujúce transakcie (01-10 nie).
    let overlap = &resp["period_overlap"];
    assert_eq!(overlap["from"], json!("2026-01-15"));
    assert_eq!(overlap["to"], json!("2026-02-05"));
    assert_eq!(overlap["existing_in_range"], json!(2));
    assert_eq!(
        overlap["relaxed_matches"], expected_shifted,
        "zápisový report sa musí rovnať náhľadovému: {resp}"
    );

    // Dôkaz v úložni: 3 seed + 4 importované = 7 transakcií.
    assert_eq!(table_counts(&shared).0, 7);
}

// ---------------------------------------------------------------------------
// (4) PRÁZDNA KNIHA: nulové hodnoty, žiadny pan
// ---------------------------------------------------------------------------

#[tokio::test]
async fn myhsn102_pracna_kniha_nulove_hodnoty_bez_panu() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "myhsn102-pracdna").await;

    // Náhľad na prázdnej knihe — report existuje, ale je nulový.
    let (status, resp) = preview(
        &app,
        &s.token,
        &s.book_id,
        preview_envelope(CSV_BATCH_NO_IDENTICAL),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "náhľad: {resp}");
    let overlap = &resp["period_overlap"];
    assert_eq!(overlap["from"], json!("2026-01-15"));
    assert_eq!(overlap["to"], json!("2026-02-05"));
    assert_eq!(overlap["existing_in_range"], json!(0));
    assert_eq!(overlap["relaxed_matches"], json!([]), "prázdna kniha: {resp}");

    // Aj zápis na prázdnej knihe prejde a report ostáva nulový.
    let (status, resp) = commit(
        &app,
        &s.token,
        &s.book_id,
        envelope(CSV_BATCH_NO_IDENTICAL, &s.account_id),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    let overlap = &resp["period_overlap"];
    assert_eq!(overlap["existing_in_range"], json!(0));
    assert_eq!(overlap["relaxed_matches"], json!([]));
    assert_eq!(resp["applied"], json!(4));
}