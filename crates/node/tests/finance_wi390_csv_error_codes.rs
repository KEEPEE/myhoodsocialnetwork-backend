#![cfg(feature = "module-finance")]
//! **WI 390 (D-127, D-69):** menovité kódy chýb CSV mapovania, kód vo vete
//! presne raz, chybové kontraktové fixtúry a `currency_scale` aj v `.mmb`
//! odpovedi.
//!
//! # Čo strážia (mená doslovne zo zadania karty)
//!
//! * `wi390_map_chyby_maju_pet_vlastnych_menovitych_kodov` — päť variantov
//!   `MapError` má päť vlastných kódov (`import_csv_map_*`); klient
//!   nerozlišuje variant z reťazca (D-127: kód, nie veta).
//! * `wi390_parse_failed_zostava_pre_skutocnu_parse_chybu_csv` —
//!   `import_parse_failed` ostáva pre štrukturálne chyby CSV (parser),
//!   nie pre mapovanie.
//! * `wi390_veta_riadku_nesie_menovity_kod_presne_raz` — presné znenie vety
//!   `import_csv_row_invalid` (nie len `contains`); pred opravou niesla
//!   `csv_bad_date:` dvakrát.
//! * `wi390_fixtury_d69_chybovych_obalok_importu` — fixtúry **generované
//!   testom** (`UPDATE_CONTRACTS=1` píše, bez nej porovnáva bajt od bajtu):
//!   `import_commit_envelope_invalid` (obe vety), `import_commit_file_
//!   _undecodable`, `import_empty_body`, `account_not_found` (import veta —
//!   existujúca `error_account_not_found.json` patrí bráne `txn_create` a
//!   má inú vetu), päť `import_csv_map_*`, `import_csv_row_invalid`,
//!   `import_csv_no_rows`.
//! * `wi390_straz_mmb_commit_odpoved_obsahuje_currency_scale` — `.mmb`
//!   odpoveď `import/commit` dostáva aditívne pole `currency_scale`
//!   (mierka meny knihy); byte-pinned fixtúra WI 308
//!   (`contracts/finance/mmex/import_commit.json`) ho drží bajt od bajtu,
//!   táto stráž menuje pole explicitne.
//!
//! # Dve vety `import_commit_envelope_invalid`
//!
//! Kód je jeden, vety sú dve rôzne rozhodnutia (zakázaný kľúč `currency_
//! scale` vs. neznámy kľúč) — karta žiada obe fixtúry, preto
//! `error_import_commit_envelope_invalid.json` (zakázaný kľúč) a
//! `error_import_commit_envelope_invalid_unknown_key.json` (preklep).
//!
//! Helpery sú kópiou vzora `finance_wi345_csv_import_commit.rs` (test cez
//! REST, celý router), scaffholding `.mmb` vzor
//! `finance_wi310_contracts_attachments_undo.rs` (D-134: syntetický vstup
//! knižnicou exportu, nie MMEX fixtúra).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use node::api::SharedStore;
// Scaffholding `.mmb` (D-134): knižnica exportu postaví platný `.mmb` zo
// syntetických doménových dát — D-143 clean-room: tento súbor nesie len
// názvy našej knižnice, žiadne MMEX schémové literály.
use node::modules::finance_mmex_export::{
    write_mmb_v19, ExportAccount, ExportCategory, ExportCurrency, ExportPayee, ExportTxn,
    MmbExportData,
};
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
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi390-test-media")),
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

/// Volanie s **raw bajtmi** telom (`.mmb` vetva) — vzor `finance_wi345`.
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
        serde_json::from_slice(&bytes).unwrap_or_else(|e| panic!("nie JSON pre POST {path}: {e}"))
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
    parent_id: Option<&str>,
) -> String {
    let mut body = json!({"name": name, "kind": kind});
    if let Some(p) = parent_id {
        body["parent_id"] = json!(p);
    }
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/categories"),
        Some(token),
        Some(body),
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

/// Štandardný vstup (vzor WI 345): `;` oddeľovač, `,` desatinná čiarka.
const CSV_OK: &str = "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
                     2026-01-05;Pekáreň;-12,50;Jedlo:Raňajky;rožky\n\
                     2026-01-06;Zamestnávateľ;1500,00;Príjem;plata\n";

fn envelope(csv: &str, account_id: &str, extra: Option<Value>) -> Value {
    let mut body = json!({
        "file": to_hex_local(csv.as_bytes()),
        "account_id": account_id,
        "delimiter": ";",
        "decimal_sep": ",",
    });
    if let Some(e) = extra {
        for (k, v) in e.as_object().expect("extra je objekt") {
            body[k] = v.clone();
        }
    }
    body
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

/// Kniha s účtom (EUR, skala 2), kategóriami a príjemcami ako vo WI 345.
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
    let jedlo = make_category(app, &token, &book_id, "Jedlo", "expense", None).await;
    make_category(app, &token, &book_id, "Raňajky", "expense", Some(&jedlo)).await;
    make_category(app, &token, &book_id, "Príjem", "income", None).await;
    make_category(app, &token, &book_id, "Doprava", "expense", None).await;
    for p in ["Pekáreň", "Zamestnávateľ", "Tanko"] {
        make_payee(app, &token, &book_id, p).await;
    }
    Setup {
        book_id,
        token,
        account_id,
    }
}

// --- fixtúry (vzor `finance_wi345` / `finance_wi312`) ----------------------

fn contracts_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../contracts/finance")
        .canonicalize()
        .unwrap_or_else(|_| panic!("adresár contracts/finance musí existovať"))
}

/// D-69: `UPDATE_CONTRACTS=1` píše generovanú fixtúru, bez premennej
/// porovnáva **bajt od bajtu**.
fn write_or_compare(name: &str, got: &Value) {
    let path = contracts_dir().join(name);
    let want = serde_json::to_string_pretty(got).expect("pretty json") + "\n";
    if std::env::var("UPDATE_CONTRACTS").is_ok() {
        std::fs::write(&path, &want).expect("zapis fixtúry");
        return;
    }
    let old = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("chýba kontraktová fixtúra {} — spusti UPDATE_CONTRACTS=1", path.display()));
    assert_eq!(old, want, "kontrakt {} sa líši od fixtúry", name);
}

/// Chybová obálka ako fixtúra: presne to, čo posiela drôt (`code` + `error`).
fn err_fixture(resp: &Value) -> Value {
    json!({
        "code": resp["code"],
        "error": resp["error"],
    })
}

// ---------------------------------------------------------------------------
// (1) Päť variantov `MapError` = päť vlastných menovitých kódov (D-127)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi390_map_chyby_maju_pet_vlastnych_menovitych_kodov() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi390-map").await;

    // (a) `pole` nie je v uzavretej množine `Field::parse`.
    let (status, resp) = commit(
        &app,
        &s.token,
        &s.book_id,
        envelope(
            CSV_OK,
            &s.account_id,
            Some(json!({"mapping": [{"column": "Suma", "field": "pole"}]})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "unknown field: {resp}");
    assert_eq!(resp["code"], json!("import_csv_map_unknown_field"));
    let error = resp["error"].as_str().unwrap();
    assert!(error.contains("map_unknown_field"), "veta menuje príčinu: {error}");
    assert!(error.contains("pole"), "veta menuje pole: {error}");
    write_or_compare("error_import_csv_map_unknown_field.json", &err_fixture(&resp));

    // (b) mapovanie menuje stĺpec, ktorý nie je v hlavičke.
    let (status, resp) = commit(
        &app,
        &s.token,
        &s.book_id,
        envelope(
            CSV_OK,
            &s.account_id,
            Some(json!({"mapping": [{"column": "Neexistuje", "field": "amount"}]})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "unknown column: {resp}");
    assert_eq!(resp["code"], json!("import_csv_map_unknown_column"));
    assert!(
        resp["error"].as_str().unwrap().contains("Neexistuje"),
        "veta menuje stĺpec: {resp}"
    );
    write_or_compare("error_import_csv_map_unknown_column.json", &err_fixture(&resp));

    // (c) dva stĺpce mapujú na to isté pole `amount`.
    let csv_dup = "Dátum;Príjemca;Suma;Suma2;Kategória\n\
                   2026-01-05;Pekáreň;-12,50;-3,00;Jedlo\n";
    let (status, resp) = commit(
        &app,
        &s.token,
        &s.book_id,
        envelope(
            csv_dup,
            &s.account_id,
            Some(json!({"mapping": [
                {"column": "Suma", "field": "amount"},
                {"column": "Suma2", "field": "amount"}
            ]})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "duplicate field: {resp}");
    assert_eq!(resp["code"], json!("import_csv_map_duplicate_field"));
    let error = resp["error"].as_str().unwrap();
    assert!(error.contains("Suma, Suma2"), "veta menuje stĺpce: {error}");
    write_or_compare("error_import_csv_map_duplicate_field.json", &err_fixture(&resp));

    // (d) `Suma` a zároveň `Výber` — dve pravdy o jednom peniazi.
    let csv_conflict = "Dátum;Suma;Výber;Kategória\n2026-01-05;-12,50;3,00;Jedlo\n";
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(csv_conflict, &s.account_id, None)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "amount mode conflict: {resp}");
    assert_eq!(resp["code"], json!("import_csv_map_amount_mode_conflict"));
    assert!(
        resp["error"].as_str().unwrap().contains("režim sumy"),
        "veta povie, čo zvoliť: {resp}"
    );
    write_or_compare("error_import_csv_map_amount_mode_conflict.json", &err_fixture(&resp));

    // (e) bez kategórie — povinné pole chýba.
    let csv_missing = "Dátum;Príjemca;Suma\n2026-01-05;Pekáreň;-12,50\n";
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(csv_missing, &s.account_id, None)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "missing field: {resp}");
    assert_eq!(resp["code"], json!("import_csv_map_missing_field"));
    assert!(
        resp["error"].as_str().unwrap().contains("category"),
        "veta menuje chýbajúce pole: {resp}"
    );
    write_or_compare("error_import_csv_map_missing_field.json", &err_fixture(&resp));
}

// ---------------------------------------------------------------------------
// (2) `import_parse_failed` ostáva pre skutočnú parse chybu CSV
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi390_parse_failed_zostava_pre_skutocnu_parse_chybu_csv() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi390-parse").await;

    // Neuzavretá úvodzovka → štrukturálna chyba parsera (`csv_bad_quote`),
    // nie mapovanie: kód MUSÍ zostať `import_parse_failed`.
    let csv = "Dátum;Príjemca;Suma;Kategória\n\
               2026-01-05;\"Pekáreň;-12,50;Jedlo\n";
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(csv, &s.account_id, None)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "štrukturálna chyba: {resp}");
    assert_eq!(resp["code"], json!("import_parse_failed"));
    let error = resp["error"].as_str().unwrap();
    assert!(error.contains("csv_bad_quote"), "veta menuje chybu: {error}");
    // D-127: interné názvy schémy sa do vety nedostanú.
    assert!(!error.contains("fin_"), "veta nesmie niesť názvy schémy: {error}");
}

// ---------------------------------------------------------------------------
// (3) Veta o chybnom riadku nesie menovitý kód **presne raz** (presné znenie)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi390_veta_riadku_nesie_menovity_kod_presne_raz() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi390-riadok").await;

    // Riadok 3 (fyzicky) má mesiac 13 → `csv_bad_date`. `DateError::Display`
    // už kód nesie na začiatku detailu; veta ho pridáva sama — pred opravou
    // WI 390 stál `csv_bad_date:` dvakrát.
    let csv = "Dátum;Príjemca;Suma;Kategória\n\
               2026-01-05;Pekáreň;-12,50;Jedlo\n\
               2026-13-01;Tanko;-8,00;Doprava\n";
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(csv, &s.account_id, None)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "zlý dátum: {resp}");
    assert_eq!(resp["code"], json!("import_csv_row_invalid"));
    // **Presné znenie**, nie len `contains`:
    assert_eq!(
        resp["error"].as_str().unwrap(),
        "riadok 3: csv_bad_date: `2026-13-01` — mesiac mimo 1..12",
        "kód musí stáť vo vete presne raz"
    );
    let error = resp["error"].as_str().unwrap();
    assert_eq!(
        error.matches("csv_bad_date").count(),
        1,
        "kód sa v vete nesmie opakovať: {error}"
    );
    write_or_compare("error_import_csv_row_invalid.json", &err_fixture(&resp));
}

// ---------------------------------------------------------------------------
// (4) Chybové kontraktové fixtúry (D-69) — generované testom
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi390_fixtury_d69_chybovych_obalok_importu() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi390-fixtury").await;

    // (a) `import_commit_envelope_invalid` — veta 1: zakázaný kľúč mierky.
    let (status, resp) = commit(
        &app,
        &s.token,
        &s.book_id,
        envelope(CSV_OK, &s.account_id, Some(json!({"currency_scale": 4}))),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "mierka od klienta: {resp}");
    assert_eq!(resp["code"], json!("import_commit_envelope_invalid"));
    write_or_compare("error_import_commit_envelope_invalid.json", &err_fixture(&resp));

    // (a) veta 2: neznámy kľúč (preklep) — iná veta, ten istý kód.
    let (status, resp) = commit(
        &app,
        &s.token,
        &s.book_id,
        envelope(CSV_OK, &s.account_id, Some(json!({"acount_id": s.account_id}))),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "preklep kľúča: {resp}");
    assert_eq!(resp["code"], json!("import_commit_envelope_invalid"));
    write_or_compare(
        "error_import_commit_envelope_invalid_unknown_key.json",
        &err_fixture(&resp),
    );

    // (b) `import_commit_file_undecodable` — neplatný hex.
    let (status, resp) = commit(
        &app,
        &s.token,
        &s.book_id,
        json!({"file": "zzz", "account_id": s.account_id}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "zlý hex: {resp}");
    assert_eq!(resp["code"], json!("import_commit_file_undecodable"));
    write_or_compare("error_import_commit_file_undecodable.json", &err_fixture(&resp));

    // (c) `import_empty_body` — prázdny súbor v obálke.
    let (status, resp) = commit(
        &app,
        &s.token,
        &s.book_id,
        json!({"file": "", "account_id": s.account_id}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "prázdny súbor: {resp}");
    assert_eq!(resp["code"], json!("import_empty_body"));
    write_or_compare("error_import_empty_body.json", &err_fixture(&resp));

    // (d) `account_not_found` — **import veta**: existujúca
    // `error_account_not_found.json` patrí bráne `txn_create` („účet
    // neexistuje") a mení sa zámerne nedotkla; táto fixtúra pinuje vetvu
    // importu, ktorá menuje cieľový účet.
    let ghost = "00000000-0000-4000-8000-000000000000";
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(CSV_OK, ghost, None)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "cudzí účet: {resp}");
    assert_eq!(resp["code"], json!("account_not_found"));
    write_or_compare("error_import_account_not_found.json", &err_fixture(&resp));

    // (e) `import_csv_no_rows` — hlavička bez dátových riadkov.
    let csv_header_only = "Dátum;Príjemca;Suma;Kategória\n";
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(csv_header_only, &s.account_id, None)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "bez riadkov: {resp}");
    assert_eq!(resp["code"], json!("import_csv_no_rows"));
    write_or_compare("error_import_csv_no_rows.json", &err_fixture(&resp));
}

// ---------------------------------------------------------------------------
// (5) `.mmb` odpoveď `import/commit` má aditívne pole `currency_scale`
// ---------------------------------------------------------------------------

/// Zdrojová `.mmb`: scaffholding knižnicou exportu (D-134), kostra vzor
/// `finance_wi310_contracts_attachments_undo.rs` — 1 účet (EUR, skala 2),
/// 1 kategória, 1 príjemca, 2 transakcie.
fn scaffold_mmb_bytes(tag: &str) -> Vec<u8> {
    let dir = std::env::temp_dir().join(format!("myhsn-wi390-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("docasny adresar scaffholdingu");
    let path = dir.join("zdroj.mmb");
    let data = MmbExportData {
        book_name: "Zdroj WI390".to_string(),
        base_currency_id: Some(1),
        currencies: vec![ExportCurrency {
            id: 1,
            name: "EUR".into(),
            symbol: "EUR".into(),
            scale: 2,
            currency_type: "Fiat".into(),
        }],
        accounts: vec![ExportAccount {
            id: 1,
            name: "Bežný účet".into(),
            account_type: "Checking".into(),
            status: "Open".into(),
            currency_id: 1,
            initial_bal_minor: 0,
            initial_date: None,
            favorite: false,
            notes: None,
        }],
        categories: vec![ExportCategory { id: 1, name: "Jedlo".into(), active: true, parent_id: None }],
        payees: vec![ExportPayee { id: 1, name: "Pekáreň".into(), active: true, category_id: Some(1) }],
        txns: vec![ExportTxn {
            id: 1,
            account_id: 1,
            to_account_id: None,
            payee_id: Some(1),
            trans_code: "Deposit".into(),
            amount_minor: 150_000,
            to_amount_minor: 0,
            status: "unreconciled".into(),
            category_id: Some(1),
            date: "2026-01-06".into(),
            deleted_time: None,
            notes: None,
            splits: vec![],
        }],
        ..Default::default()
    };
    write_mmb_v19(&path, &data).expect("scaffholding .mmb");
    std::fs::read(&path).expect("bajty scaffholdingu")
}

#[tokio::test]
async fn wi390_straz_mmb_commit_odpoved_obsahuje_currency_scale() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi390-mmb").await;

    let mmb = scaffold_mmb_bytes("mmb");
    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        mmb,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "commit .mmb: {resp}");
    assert_eq!(resp["detected_format"], json!("mmb"));
    // **WI 390:** aditívne pole — CSV ho posielalo, `.mmb` ho teraz tiež
    // drží (mierka meny knihy; byte-pinned fixtúra WI 308
    // `contracts/finance/mmex/import_commit.json` ho pinuje bajt od bajtu).
    assert_eq!(resp["currency_scale"], json!(2), "mierka knihy EUR = 2: {resp}");
    // Aditivita: existujúce kľúče odpovede zostávajú.
    for key in [
        "book_id",
        "batch",
        "detected_format",
        "size_bytes",
        "limit_bytes",
        "file_fingerprint",
        "applied",
        "skipped_already_applied",
        "ops_total",
        "per_table",
        "not_imported",
    ] {
        assert!(resp.get(key).is_some(), "kľúč {key} nesmie zmiznúť: {resp}");
    }
}
