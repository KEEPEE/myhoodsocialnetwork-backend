#![cfg(feature = "module-finance")]
//! **WI 567 (MYHSN-101, bod 1):** testy reportu zhody per dávka + exportu
//! CSV/PDF (`GET /m/finance/books/{b}/import/report/{batch_id}`).
//!
//! # Čo sa tu viaže a prečo
//!
//! Report je **derivácia** z logu knihy (`mmex_import::import_report`,
//! D-100 — žiadna druhá kópia pravdy, žiadna migrácia; rozhodnutie auditu
//! #7126). Testy stoja na **malej** fixtúre `min_v19.mmb` (1 účet, 3
//! transakcie, MMEX 1.9.4) — `big_50k` je drahý a jeho rozpočty viaže
//! `finance_wi369_mmex_fixture_parity.rs` (MR1 tejto karty).
//!
//! Viažu sa:
//! 1. **kontraktová fixtúra** `contracts/finance/import_report.json`
//!    (D-69) — píše ju živý handler (`write_or_compare`, vzor wi308);
//!    nestále hodnoty (batch_id, book_id, generated_at, id entít) sú
//!    normalizované na aliasy, poradie entity je deterministické
//!    (derivácia triedi — D-09), preto je fixtúra opakovateľná;
//! 2. **počty per tabuľka + súčty** proti MERANÉJ pravde fixtúry
//!    (`min_v19.expected.json`: zostatok 230450 = initial 100000 + suma
//!    130450; categories summary 2025: -65000, -4550, +200000 → suma
//!    transakcií 130450 minor units EUR, mierka 2);
//! 3. **CSV export** — rozloženie `section,key,value` (hlavička modulu
//!    `finance_import_report.rs`), parsovanie riadkov a hodnoty;
//! 4. **PDF export** — tvar (magic `%PDF-`, `%%EOF`, content-type,
//!    content-disposition) podľa precedensu `wi340_invoice_pdf`;
//! 5. **chyby** — 404 `import_batch_not_found` (UUID, ktorý kniha nemá),
//!    400 `import_batch_invalid` (nie UUID), 400 `export_format_unknown`
//!    (neznámy `format`) — rovnaká abeceda ako undo (D-127);
//! 6. **rolová matica** — člen 403 `not_manager`, nečlen 404
//!    `book_not_found` (zrkadlo `t10` vo wi300);
//! 7. **správanie po `undo_import`** (DOKUMENTOVANÁ VOĽBA): kompenzované
//!    operácie sa do reportu **počítajú meno** — plne vrátená dávka vracia
//!    200 s **nulovými počtami** (dávka v logu BOLA; 404 by klamala, že
//!    nikdy neexistovala). Test `wi567_report_po_undo_nulove_pocty` to
//!    viaže; polovičná kompenzácia nevzniká (undo je all-or-nothing v onej
//!    transakcii, WI 300).
//!
//! Clean-room D-104: kód MMEX čítaný nebol; testy používajú len hotové
//! fixtúry repa a produkčné REST routy.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use node::api::SharedStore;
use node::store::Store;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (vzor `finance_wi300_mmex_import_undo.rs`) ---------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi567-test-media")),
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
    let mut seed = [0u8; 32];
    for (i, b) in name.bytes().enumerate() {
        seed[i % 32] = b;
    }
    seed
}

fn make_session(shared: &SharedStore, username: &str, seeds: &[&[u8; 32]]) -> ([u8; 32], String) {
    let mut s = shared.lock().unwrap();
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
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 22).await.unwrap();
    let json = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|e| {
            panic!(
                "nie JSON (status {status}) pre {method} {path}: {e}; telo: {}",
                String::from_utf8_lossy(&bytes[..bytes.len().min(300)])
            )
        })
    };
    (status, json)
}

/// GET s Telom → (status, content-type, bajty). Pre CSV/PDF export.
async fn call_get_raw(
    app: &axum::Router,
    path: &str,
    token: &str,
) -> (StatusCode, Option<String>, Vec<u8>) {
    let req = Request::builder()
        .method(Method::GET)
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let ctype = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 24).await.unwrap();
    (status, ctype, bytes.to_vec())
}

/// POST `.mmb` raw bajtmi na `import/commit` → batch_id z odpovede.
async fn import_commit_fixture(
    app: &axum::Router,
    book_id: &str,
    owner: &str,
    fixture: &str,
) -> String {
    let bytes = std::fs::read(fixture).unwrap_or_else(|e| panic!("fixtúra {fixture}: {e}"));
    let req = Request::builder()
        .method(Method::POST)
        .uri(format!("/m/finance/books/{book_id}/import/commit"))
        .header("authorization", format!("Bearer {owner}"))
        .header("content-type", "application/octet-stream")
        .body(Body::from(bytes))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let body = axum::body::to_bytes(resp.into_body(), 1 << 22).await.unwrap();
    let json: Value = serde_json::from_slice(&body)
        .unwrap_or_else(|e| panic!("commit odpoveď nie JSON: {e}"));
    assert_eq!(status, StatusCode::OK, "import {fixture}: {json}");
    json["batch"]
        .as_str()
        .unwrap_or_else(|| panic!("commit odpoveď nemá batch: {json}"))
        .to_string()
}

async fn create_book_as(app: &axum::Router, shared: &SharedStore, username: &str) -> (String, String) {
    let (_acc, token) = make_session(shared, username, &[&seed_for(username)]);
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

fn report_path(book_id: &str, batch: &str, query: &str) -> String {
    let q = if query.is_empty() {
        String::new()
    } else {
        format!("?{query}")
    };
    format!("/m/finance/books/{book_id}/import/report/{batch}{q}")
}

/// Kniha + owner + import `min_v19` — spoločný základ testov.
async fn book_with_min_v19(username: &str) -> (SharedStore, axum::Router, String, String, String) {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = create_book_as(&app, &shared, username).await;
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/mmex/min_v19.mmb");
    let batch = import_commit_fixture(&app, &book_id, &owner, fixture.to_str().unwrap()).await;
    (shared, app, book_id, owner, batch)
}

// --- kontraktová fixtúra (D-69, vzor wi308) ----------------------------------

fn contracts_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../contracts/finance")
        .canonicalize()
        .unwrap_or_else(|_| panic!("adresár contracts/finance musí existovať"))
}

/// Normalizácia fixtúry: nestále hodnoty → aliasy. Poradie entít je
/// deterministické (derivácia reportu ich triedi — D-09), preto sú aliasy
/// `<entity_N>` stabilné medzi behmi. Zostávajú tam TYPY a HODNOTY, aké
/// uzol poslal (D-69) — počty, súčty, mená.
fn normalize_report(v: &mut Value) {
    v["batch_id"] = json!("<batch_id>");
    v["book_id"] = json!("<book_id>");
    v["generated_at"] = json!("<generated_at>");
    let created = v.get_mut("created").and_then(Value::as_object_mut);
    let Some(created) = created else { return };
    // (1) aliasylastných id entít — poradie je deterministické (derivácia
    //     entity triedi), preto <entity_N> je stabilné medzi behmi.
    let mut cat_alias: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    for (section, prefix, id_key) in [
        ("accounts", "account", "account_id"),
        ("categories", "category", "category_id"),
        ("payees", "payee", "payee_id"),
    ] {
        if let Some(rows) = created.get_mut(section).and_then(Value::as_array_mut) {
            for (i, row) in rows.iter_mut().enumerate() {
                let alias = format!("<{prefix}_{i}>");
                if section == "categories" {
                    if let Some(id) = row[id_key].as_str() {
                        cat_alias.insert(id.to_string(), alias.clone());
                    }
                }
                row[id_key] = json!(alias);
            }
        }
    }
    // (2) referencie medzi entitami tiež aliasovať — `parent_id`
    //     kategórie ukazuje na inú kategóriu tej istej dávky; holé UUID
    //     by robilo fixtúru nestálu (iný book = iné derived UUID).
    if let Some(rows) = created
        .get_mut("categories")
        .and_then(Value::as_array_mut)
    {
        for row in rows.iter_mut() {
            if let Some(parent) = row["parent_id"].as_str() {
                let alias = cat_alias
                    .get(parent)
                    .cloned()
                    .unwrap_or_else(|| "<external_parent>".to_string());
                row["parent_id"] = json!(alias);
            }
        }
    }
}

fn write_or_compare(name: &str, got: &Value) {
    let path = contracts_dir().join(name);
    let want = serde_json::to_string_pretty(got).expect("pretty json") + "\n";
    if std::env::var("UPDATE_CONTRACTS").is_ok() {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("adresár fixtúry");
        }
        std::fs::write(&path, &want).expect("zapis fixtúry");
        return;
    }
    let old = std::fs::read_to_string(&path).unwrap_or_else(|_| {
        panic!("chýba kontraktová fixtúra {} — spusti UPDATE_CONTRACTS=1", path.display())
    });
    assert_eq!(old, want, "kontrakt {} sa líši od fixtúry (ak je zmena zámer, prepíš fixtúry a zosynchronizuj FE kópiu)", name);
}

/// **Fixtúra `import_report.json` drží živú odpoveď** handlera (D-69/D-74):
/// fixtúru píše tento test z behu nad SKUTOČNOM routeri (celá cesta REST,
/// raw bajty telom), preto musí byť overená v tom istom jobe, ktorý
/// artifact zverejňuje — filter jobu `contracts` v `.gitlab-ci.yml` menuje
/// tento test menom (stráž `finance_wi488`).
#[tokio::test]
async fn wi567_fixtura_import_report_drzi_zivu_odpoved() {
    let (_shared, app, book_id, owner, batch) = book_with_min_v19("wi567-fixture").await;
    let (status, resp) = call(
        &app,
        Method::GET,
        &report_path(&book_id, &batch, ""),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "report: {resp}");
    let mut normalized = resp.clone();
    normalize_report(&mut normalized);
    write_or_compare("import_report.json", &normalized);
}

// --- parita so známou pravdou fixtúry -----------------------------------------

/// **Počty per tabuľka + súčty proti známym hodnotám `min_v19`.**
/// Pravda fixtúry (zmeraná na súbore `min_v19.mmb` a v
/// `min_v19.expected.json`): 1 účet ('Bezny ucet', Checking, EUR, mierka 2,
/// počiatočný zostatok 1000.00), 3 príjemcovia
/// (Potraviny/Zamestnavatel/Prenajimatel), 67 kategórií (strom s rodičmi),
/// 3 transakcie 2025 (výber 45.50 + výber 650.00 + vklad 2000.00 → suma
/// 130450 minor units; categories summary 2025 v expected.json: -65000,
/// -4550, +200000 — súčet 130450 súhlasí so zostatkom 230450 = 100000 + 130450).
/// (Mena tabuliek schémy `.mmb` sú tu zámerne neuvedené — clean-room
/// stráž D-143 chce MMEX identifikátory len v cestách s 'mmex'; pravda
/// fixtúry je tu opísaná po našky.)
#[tokio::test]
async fn wi567_report_min_v19_pocty_sucty_a_created() {
    let (_shared, app, book_id, owner, batch) = book_with_min_v19("wi567-parita").await;
    let (status, resp) = call(
        &app,
        Method::GET,
        &report_path(&book_id, &batch, ""),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "report: {resp}");

    assert_eq!(resp["batch_id"], json!(batch));
    assert_eq!(resp["book_id"], json!(book_id));
    // generated_at je ISO 8601 UTC (date + čas) — tvar, nie hodnota.
    let gen = resp["generated_at"].as_str().expect("generated_at");
    assert!(
        gen.len() == 20 && gen.ends_with('Z') && gen.as_bytes()[4] == b'-' && gen.as_bytes()[10] == b'T',
        "generated_at nie je ISO 8601 UTC: {gen}"
    );

    // Počty per tabuľka — MERANÉ na fixtúre (vid. doc testu).
    let counts = resp["counts"].as_object().expect("counts");
    assert_eq!(counts.get("fin_account").and_then(Value::as_i64), Some(1), "counts: {counts:?}");
    assert_eq!(counts.get("fin_transaction").and_then(Value::as_i64), Some(3), "counts: {counts:?}");
    assert_eq!(counts.get("fin_category").and_then(Value::as_i64), Some(67), "counts: {counts:?}");
    assert_eq!(counts.get("fin_payee").and_then(Value::as_i64), Some(3), "counts: {counts:?}");
    // log-only entity: min_v19 nemá rozpočty ani plány
    assert_eq!(resp["log_ops"].as_object().expect("log_ops").len(), 0);

    // Transakcie: 3 živé, jeden rok, jedna miena, suma 130450 minor units.
    assert_eq!(resp["transactions"]["count"], json!(3));
    let by_year = resp["transactions"]["by_year"].as_array().expect("by_year");
    assert_eq!(by_year.len(), 1, "by_year: {by_year:?}");
    let y = &by_year[0];
    assert_eq!(y["year"], json!(2025));
    assert_eq!(y["currency"], json!("EUR"));
    assert_eq!(y["currency_scale"], json!(2));
    assert_eq!(y["count"], json!(3));
    // D-68: minor units na drôte ako reťazec.
    assert_eq!(y["sum_amount_minor"], json!("130450"));

    // Vytvorené entity — mená against fixtúrou (poradie deterministické).
    let accounts = resp["created"]["accounts"].as_array().expect("accounts");
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0]["name"], json!("Bezny ucet"));
    // `type` je INTERNÝ názov typu účtu — op `account_create` nesie MyHood
    // typ ("checking"), nie MMEX display meno z `.mmb`; report derivuje z
    // dát operácie, preto je viazaný interný názov.
    assert_eq!(accounts[0]["type"], json!("checking"));
    assert_eq!(accounts[0]["currency"], json!("EUR"));
    assert_eq!(accounts[0]["currency_scale"], json!(2));

    let payees = resp["created"]["payees"].as_array().expect("payees");
    let payee_names: Vec<&str> = payees.iter().map(|p| p["name"].as_str().unwrap()).collect();
    assert_eq!(payee_names, vec!["Potraviny", "Prenajimatel", "Zamestnavatel"]);

    let categories = resp["created"]["categories"].as_array().expect("categories");
    assert_eq!(categories.len(), 67);
    // Zoradenie podľa mena je viazané (D-09 determinizmus exportu).
    let cat_names: Vec<&str> = categories.iter().map(|c| c["name"].as_str().unwrap()).collect();
    let mut sorted = cat_names.clone();
    sorted.sort();
    assert_eq!(cat_names, sorted, "kategórie musia byť zoradené podľa mena");
    // Strom: 'Rent' má rodiča (Bills) — parent_id nie je null pre podradené.
    let rent = categories.iter().find(|c| c["name"] == "Rent").expect("Rent");
    assert!(rent["parent_id"].is_string(), "Rent má rodiča: {rent}");
    let bills = categories.iter().find(|c| c["name"] == "Bills").expect("Bills");
    assert!(bills["parent_id"].is_null(), "Bills je koreň: {bills}");
}

// --- exporty ------------------------------------------------------------------

/// **CSV export drží rozloženie `section,key,value`** a hodnoty parity
/// reportu. Parsovanie: každý riadok má presne 3 bunky (min_v19 report nemá ani v
/// jednej bunke oddeľovač `,` — mená sú bez čiarky; escaping by ich
/// quoteol, test by zlyhal nahlas).
#[tokio::test]
async fn wi567_report_csv_export_parses() {
    let (_shared, app, book_id, owner, batch) = book_with_min_v19("wi567-csv").await;
    let (status, ctype, bytes) =
        call_get_raw(&app, &report_path(&book_id, &batch, "format=csv"), &owner).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ctype.as_deref(), Some("text/csv; charset=utf-8"), "content-type");
    let text = String::from_utf8(bytes).expect("CSV je UTF-8 text");
    let mut rows: Vec<Vec<&str>> = Vec::new();
    for line in text.lines() {
        let cells: Vec<&str> = line.split(',').collect();
        assert_eq!(cells.len(), 3, "riadok musí mať 3 bunky ({line}): {text}");
        rows.push(cells);
    }
    assert_eq!(rows[0], vec!["section", "key", "value"], "hlavička");
    let find = |section: &str, key: &str| {
        rows.iter()
            .find(|r| r[0] == section && r[1] == key)
            .unwrap_or_else(|| panic!("riadok {section}/{key} chýba v CSV"))[2]
            .to_string()
    };
    assert_eq!(find("batch", "batch_id"), batch);
    assert_eq!(find("batch", "book_id"), book_id);
    assert_eq!(find("count", "fin_transaction"), "3");
    assert_eq!(find("count", "fin_account"), "1");
    assert_eq!(find("transactions", "count"), "3");
    assert_eq!(
        find("tx_year", "2025|EUR"),
        "sum_minor=130450;count=3;currency_scale=2"
    );
    // účet created_account má kľúč = account_id (UUID) — nájdi podľa sekcie
    let acct_row = rows
        .iter()
        .find(|r| r[0] == "created_account")
        .expect("created_account riadok");
    assert_eq!(acct_row[2], "Bezny ucet;checking;EUR;2");
    let payee_rows: Vec<&Vec<&str>> = rows.iter().filter(|r| r[0] == "created_payee").collect();
    assert_eq!(payee_rows.len(), 3);
    // generated_at prítomný (tvar ISO)
    let gen = find("meta", "generated_at");
    assert!(gen.ends_with('Z') && gen.contains('T'), "generated_at v CSV: {gen}");
}

/// **PDF export má tvar PDF** (magic, EOF, content-type, attachment
/// meno) — precedens `wi340_invoice_pdf` (tvar, nie bajty; mechanika
/// strán je ta istá `render_pdf_lines`, ktorú testujú testy faktúr wi340/wi372/wi375).
#[tokio::test]
async fn wi567_report_pdf_export_shape() {
    let (_shared, app, book_id, owner, batch) = book_with_min_v19("wi567-pdf").await;
    let (status, ctype, bytes) =
        call_get_raw(&app, &report_path(&book_id, &batch, "format=pdf"), &owner).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ctype.as_deref(), Some("application/pdf"), "content-type");
    assert!(bytes.starts_with(b"%PDF-"), "PDF magic");
    let tail = String::from_utf8_lossy(&bytes[bytes.len().saturating_sub(64)..]);
    assert!(tail.contains("%%EOF"), "PDF EOF značky: {tail}");
    // vložkový Roboto asset (~515 KB) — preto je výstup veľký
    assert!(bytes.len() > 100_000, "PDF s vloženým fontom musí byť veľké: {} B", bytes.len());
}

// --- chyby a role (rovnaká abeceda ako undo, D-127) ---------------------------

/// **404 `import_batch_not_found`** — UUID, ktoré kniha nemá (žiadna
/// operácia v logu ju nenašla). Rovnaký kód a tvar ako undo.
#[tokio::test]
async fn wi567_report_neznama_davka_404() {
    let (_shared, app, book_id, owner, _batch) = book_with_min_v19("wi567-404").await;
    let ghost = "11111111-1111-4111-8111-111111111111";
    let (status, resp) = call(
        &app,
        Method::GET,
        &report_path(&book_id, ghost, ""),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "neznama davka: {resp}");
    assert_eq!(resp["code"], json!("import_batch_not_found"), "abeceda modulu: {resp}");
}

/// **400 `import_batch_invalid`** — batch_id nie je UUID (dávku hľadáme
/// presne, nie po časti). Rovnaký kód ako undo.
#[tokio::test]
async fn wi567_report_neplatne_uuid_400() {
    let (_shared, app, book_id, owner, _batch) = book_with_min_v19("wi567-400").await;
    let (status, resp) = call(
        &app,
        Method::GET,
        &report_path(&book_id, "nie-uuid", ""),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "neplatne uuid: {resp}");
    assert_eq!(resp["code"], json!("import_batch_invalid"), "abeceda modulu: {resp}");
}

/// **400 `export_format_unknown`** — neznámy `format` (uzavretá tabuľka
/// json|csv|pdf; D-64: uzol si ticho nevyberá). Kód je ten istý ako WI 252
/// export — neznáma voľba exportu.
#[tokio::test]
async fn wi567_report_neznamy_format_400() {
    let (_shared, app, book_id, owner, batch) = book_with_min_v19("wi567-fmt").await;
    let (status, resp) = call(
        &app,
        Method::GET,
        &report_path(&book_id, &batch, "format=xls"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "neznamy format: {resp}");
    assert_eq!(resp["code"], json!("export_format_unknown"), "abeceda modulu: {resp}");
}

/// **Rolová matica (zrkadlo `t10` vo wi300):** report je dvere
/// Vlastníka/Spravcu — člen knihy 403 `not_manager`, nečlen 404
/// `book_not_found` (existencia cudzej knihy sa neprezrádza).
#[tokio::test]
async fn wi567_report_clen_403_a_neclen_404() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = create_book_as(&app, &shared, "wi567-role-owner").await;
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/mmex/min_v19.mmb");
    let batch = import_commit_fixture(&app, &book_id, &owner, fixture.to_str().unwrap()).await;

    // člen knihy (nie Správca)
    let seed = seed_for("member-wi567");
    let (_id, member_token) = make_session(&shared, "wi567-clen", &[&seed]);
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&owner),
        Some(json!({"account": "wi567-clen", "role": "member"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "clen: {resp}");

    let (status, resp) = call(
        &app,
        Method::GET,
        &report_path(&book_id, &batch, ""),
        Some(&member_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "clen: {resp}");
    assert_eq!(resp["code"], json!("not_manager"), "slovna zasoba modulu: {resp}");

    // nečlen: 404 (existencia knihy sa neprezrádza)
    let (_id2, outsider) = make_session(&shared, "wi567-neclen", &[&seed_for("wi567-neclen")]);
    let (status, resp) = call(
        &app,
        Method::GET,
        &report_path(&book_id, &batch, ""),
        Some(&outsider),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "neclen: {resp}");
    assert_eq!(resp["code"], json!("book_not_found"), "slovna zasoba modulu: {resp}");
}

/// **Správanie po `undo_import` (dokumentovaná voľba):** kompenzované
/// operácie sa do reportu nepočítajú — plne vrátená dávka vracia **200 s
/// nulovými počtami** (dávka v logu BOLA, 404 by klamala, že nikdy
/// neexistovala). Polovičná kompenzácia nevzniká: undo je all-or-nothing
/// v onej transakcii (WI 300).
#[tokio::test]
async fn wi567_report_po_undo_nulove_pocty() {
    let (_shared, app, book_id, owner, batch) = book_with_min_v19("wi567-undo").await;

    // pred undo: report má dáta (control)
    let (status, resp) = call(
        &app,
        Method::GET,
        &report_path(&book_id, &batch, ""),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(resp["transactions"]["count"], json!(3));

    // undo celej dávky (owner = Správca)
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/import/undo"),
        Some(&owner),
        Some(json!({"batch_id": batch})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "undo: {resp}");
    assert_eq!(resp["compensated"].as_i64(), Some(74), "undo kompenzuje všetky operácie dávky (1 účet + 67 kategórií + 3 príjemcovia + 3 transakcie)");

    // report po undo: 200, nulové počty, prázdne entity
    let (status, resp) = call(
        &app,
        Method::GET,
        &report_path(&book_id, &batch, ""),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "report po undo musi byt 200 (dávka v logu bola): {resp}");
    assert_eq!(resp["transactions"]["count"], json!(0));
    assert_eq!(resp["transactions"]["by_year"].as_array().unwrap().len(), 0);
    assert_eq!(resp["counts"].as_object().unwrap().len(), 0, "counts po undo: {resp}");
    assert_eq!(resp["created"]["accounts"].as_array().unwrap().len(), 0);
    assert_eq!(resp["created"]["categories"].as_array().unwrap().len(), 0);
    assert_eq!(resp["created"]["payees"].as_array().unwrap().len(), 0);
}