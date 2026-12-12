#![cfg(feature = "module-finance")]
//! **WI 391 (F19, D-37):** náhľad CSV importu prijíma obálku s nastavením a
//! mapovaním — **jeden parser s commitom** — a odpoveď vracia `columns`,
//! efektívny `header_rows` / `delimiter`, menovitý `currency_scale` a
//! reťazcové súčty minor units (D-35/D-68).
//!
//! # Čo strážia (mená doslovne zo zadania karty)
//!
//! * `wi391_obalka_pouzije_nastavenie_a_mapovanie` — obálka s plochými
//!   kľúčmi nastavenia a `mapping` sa **prejaví** v náhľade (hlavička až po
//!   `header_rows`, mapovanie `Popis → payee`, sumy pri default mierke),
//! * `wi391_odpoved_vracia_columns_header_rows_delimiter_a_scale` — nové
//!   aditívne kľúče odpovede,
//! * `wi391_sumy_minor_retazce_sedia_k_i64` — `*_minor` = `i64::to_string`
//!   (D-35/D-68), staré `*_i64` nemažané,
//! * `wi391_raw_bajty_sa_spravaju_ako_doteraz` — **dôkaz spätnej
//!   kompatibility**: telo, ktoré nie je obálka, parsovaný defaultom,
//!   existujúce polia a hodnoty bez zmeny (aditívne polia navyše),
//! * `wi391_kompaktova_obalka_nieje_neznamy_format` — istota, že JSON
//!   obálka sa dostane do CSV vetvy a nie do `unknown` (detekcia z obsahu
//!   by kompaktový JSON bez nového riadka neoznámila),
//! * `wi391_json_bez_kluca_file_nieje_obalka` — JSON bez `file` kráči
//!   detekciou ako doteraz,
//! * `wi391_raw_mmb_telo_zostava_na_mmb_vetve` — obálkové rozhodnutie
//!   neukorzne `.mmb` upload do CSV vetvy,
//! * `wi391_obalka_odmieta_account_id` / `wi391_obalka_odmieta_currency_scale`
//!   / `wi391_obalka_odmieta_nezname_kluce` — menovité vety (WI 162, D-75),
//! * `wi391_chyba_nastavenia_a_hexu_ide_tou_istou_cestou_jako_commit` —
//!   nastavenie aj hex číta **ten istý parser** (D-37): chyby majú kód
//!   `import_commit_envelope_invalid` a vety commitu,
//! * `wi391_fixtura_csv_import_preview_drzi_zivu_odpoved` (D-69) —
//!   fixtúra `contracts/finance/csv_import_preview.json` z živého handlera,
//!   bajt od bajtu (`UPDATE_CONTRACTS=1` píše, bez premennej porovnáva).
//!
//! # Kontraktová fixtúra (D-69) a clean-room (D-104/D-143)
//!
//! `contracts/finance/csv_import_preview.json` — **plochá lokalita**:
//! odpoveď CSV náhľadu neobsahuje ani jeden MMEX schémový identifikátor
//! (žiadny z tokenov `MMEX_TABLES` v clean-room jobe sa v nej nevyskytuje),
//! preto nepotrebuje `mmex/` namespace. Testovací súbor ich tiež
//! neobsahuje — CSV vstup je text.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use node::api::SharedStore;
use node::modules::finance::ROUTES;
use node::store::Store;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (vzor `finance_wi345_csv_import_commit.rs`) --------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi391-test-media")),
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

fn make_session(shared: &SharedStore, username: &str) -> String {
    let seed = seed_for(username);
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let acc = s.create_account(username, DUMMY_PHC, now()).unwrap();
    s.attest_device_key(&acc.id, &DevicePublicKey::from_seed(&seed), "zariadenie-0", now())
        .unwrap();
    let token = node::auth::new_session_token();
    s.put_session(&node::auth::hash_session_token(&token), &acc.id, now(), 3600)
        .unwrap();
    to_hex_local(&token)
}

async fn call(
    app: &axum::Router,
    path: &str,
    token: Option<&str>,
    body: Value,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header("content-type", "application/json");
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    let req = builder.body(Body::from(body.to_string())).unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 26).await.unwrap();
    let json = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes).expect("odpoveď je JSON")
    };
    (status, json)
}

/// Volanie s **raw bajtmi** telom — testuje vetvy, ktoré obálku nedostávajú
/// (raw upload, ale aj presne definovaný JSON reťazec bez upravovania).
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
        serde_json::from_slice(&bytes).expect("odpoveď je JSON")
    };
    (status, json)
}

async fn create_book_as(app: &axum::Router, shared: &SharedStore, username: &str) -> (String, String) {
    let token = make_session(shared, username);
    let (status, resp) = call(
        app,
        "/m/finance/books",
        Some(&token),
        json!({"name": format!("Kniha {username}"), "template": "empty"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha: {resp}");
    (
        resp["book"]["book_id"].as_str().unwrap().to_string(),
        token,
    )
}

fn preview_path(book_id: &str) -> String {
    format!("/m/finance/books/{book_id}/import/preview")
}

/// Náhľadová obálka: `file` hex + ploché kľúče nastavenia v `extra`.
fn envelope(csv: &str, extra: Value) -> Value {
    let mut body = json!({ "file": to_hex_local(csv.as_bytes()) });
    for (k, v) in extra.as_object().expect("extra je objekt") {
        body[k] = v.clone();
    }
    body
}

/// Dva úvodné riadky, ktoré nie sú hlavičkou (`header_rows = 2`), oddeľovač
/// `;` sa **deteguje** z prvej riadky, dátumy `DD.MM.YYYY`, sumy s ciarkou.
/// Stĺpec `Popis` nemá token → bez mapovania by bol neznámy; mapovanie ho
/// priväzuje na `payee`.
const CSV_PREAMBLE: &str = "Banka;Moja banka\n\
                            Účet;1234\n\
                            Dátum;Popis;Suma;Kategória\n\
                            01.07.2026;Pekáreň;-12,50;Jedlo\n\
                            02.07.2026;Výplata;1500,00;Príjem\n";

fn preamble_envelope_extra() -> Value {
    json!({
        "header_rows": 2,
        "decimal_sep": ",",
        "date_format": "DD.MM.YYYY",
        "mapping": [{"column": "Popis", "field": "payee"}]
    })
}

// ---------------------------------------------------------------------------
// (1) obálka: nastavenie aj mapovanie sa prejavia v náhľade
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi391_obalka_pouzije_nastavenie_a_mapovanie() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi391-obalka").await;

    let (status, resp) = call(
        &app,
        &preview_path(&book_id),
        Some(&token),
        envelope(CSV_PREAMBLE, preamble_envelope_extra()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "náhľad obálky: {resp}");
    assert_eq!(resp["detected_format"], "csv", "obálka je CSV vetva: {resp}");
    // **WI 391:** pri obálke `size_bytes` = veľkosť dekódovaného súboru
    // (rovnaký význam ako pri commite), nie dĺžka hex tela.
    assert_eq!(
        resp["size_bytes"],
        json!(CSV_PREAMBLE.len()),
        "size_bytes dekódovaného súboru: {resp}"
    );

    let preview = &resp["preview"];
    assert_eq!(preview["total_rows"], json!(2), "dva dátové riadky: {preview}");
    let rows = preview["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    // mapovanie `Popis → payee` sa uplatnilo (bez neho by `Popis` bol
    // neznámy stĺpec a payee prázdny)
    assert_eq!(rows[0]["payee"], json!("Pekáreň"), "mapovanie stĺpcov: {rows:?}");
    assert_eq!(rows[0]["row_no"], json!(4), "fyzický riadok hlavičky+1: {rows:?}");
    // dátum `01.07.2026` parsovaný maskou `DD.MM.YYYY`
    assert_eq!(rows[0]["year"], json!(2026), "date_format: {rows:?}");
    assert_eq!(rows[0]["month"], json!(7), "DD.MM.YYYY: {rows:?}");
    assert_eq!(rows[0]["day"], json!(1), "DD.MM.YYYY: {rows:?}");
    // suma s desatinnou ciarkou pri default mierke 2
    assert_eq!(rows[0]["amount_i64"], json!(-1250), "decimal_sep ',': {rows:?}");
}

// ---------------------------------------------------------------------------
// (2) aditívne kľúče odpovede: columns / header_rows / delimiter / scale
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi391_odpoved_vracia_columns_header_rows_delimiter_a_scale() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi391-kluce").await;

    let (status, resp) = call(
        &app,
        &preview_path(&book_id),
        Some(&token),
        envelope(CSV_PREAMBLE, preamble_envelope_extra()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "náhľad: {resp}");
    let preview = &resp["preview"];

    // mená stĺpcov **tak, ako ich vidí uzol**: po preskočení 2 riadkov a pri
    // detekovanom oddeľovači `;` (v prvej riadke je práve `;` kandidát)
    assert_eq!(
        preview["columns"],
        json!(["Dátum", "Popis", "Suma", "Kategória"]),
        "columns z uzlovej hlavičky: {preview}"
    );
    assert_eq!(preview["header_rows"], json!(2), "efektívny header_rows: {preview}");
    assert_eq!(preview["delimiter"], json!(";"), "detekovaný oddeľovač: {preview}");
    // D-75 v náhľade: klient mierku neposielava, náhľad počíta pri default
    // a **hlási ju menovito**, aby FE vedel, z akej mierky sumy číta
    assert_eq!(preview["currency_scale"], json!(2), "mierka náhľadu: {preview}");
}

// ---------------------------------------------------------------------------
// (3) D-35/D-68: sumy ako reťazec minor units, staré i64 nemažané
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi391_sumy_minor_retazce_sedia_k_i64() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi391-minor").await;

    let (status, resp) = call(
        &app,
        &preview_path(&book_id),
        Some(&token),
        envelope(CSV_PREAMBLE, preamble_envelope_extra()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "náhľad: {resp}");
    let preview = &resp["preview"];

    // staré polia **nesmú byť odstránené** (aditivita karty)
    assert_eq!(preview["income_total_i64"], json!(150000), "deprecated i64 ostáva: {preview}");
    assert_eq!(preview["expense_total_i64"], json!(-1250), "deprecated i64 ostáva: {preview}");
    // nové reťazce = ten istý súčet, `i64::to_string` (JSON reťazec, nie číslo)
    assert_eq!(preview["income_total_minor"], json!("150000"), "minor reťazec: {preview}");
    assert_eq!(preview["expense_total_minor"], json!("-1250"), "minor reťazec so znamienkom: {preview}");
    let income = preview["income_total_minor"].as_str().expect("reťazec");
    let expense = preview["expense_total_minor"].as_str().expect("reťazec");
    assert_eq!(income, preview["income_total_i64"].as_i64().unwrap().to_string());
    assert_eq!(expense, preview["expense_total_i64"].as_i64().unwrap().to_string());
}

// ---------------------------------------------------------------------------
// (4) invert_sign + date_format: nastavenie obálky mení kanonické hodnoty
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi391_invert_sign_a_date_format_sa_prenasaju() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi391-invert").await;

    let csv = "Date,Amount,Payee,Category\n07/04/2026,-5.00,Albert,Jedlo\n";
    let (status, resp) = call(
        &app,
        &preview_path(&book_id),
        Some(&token),
        envelope(csv, json!({"date_format": "MM/DD/YYYY", "invert_sign": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "náhľad: {resp}");
    let preview = &resp["preview"];
    assert_eq!(preview["delimiter"], json!(","), "detekovaná čiarka: {preview}");
    let row = &preview["rows"].as_array().unwrap()[0];
    assert_eq!(row["month"], json!(7), "MM/DD/YYYY: {row}");
    assert_eq!(row["day"], json!(4), "MM/DD/YYYY: {row}");
    // `-5.00` → −500, `invert_sign` naposledy → +500
    assert_eq!(row["amount_i64"], json!(500), "invert_sign: {row}");
    assert_eq!(preview["income_total_minor"], json!("500"), "invert súčet: {preview}");
    assert_eq!(preview["expense_total_minor"], json!("0"), "invert súčet: {preview}");
}

// ---------------------------------------------------------------------------
// (5) SPÄTNÁ KOMPATIBILITA: raw bajty sa správajú ako doteraz
// ---------------------------------------------------------------------------

/// Telo, ktoré **nie je obálka** (ani JSON), sa parsovaný defaultom a
/// existujúce polia a hodnoty odpovede sa **nezmenili ani o bajt**. Nové
/// aditívne polia sa objavujú s default hodnotami — to je aditivita karty,
/// nie zmena správania. Pinuje to aj `wi251_textove_formaty_csv_qif_ofx_xml`
/// a `wi222_*` (knižničná vrstva).
#[tokio::test]
async fn wi391_raw_bajty_sa_spravaju_ako_doteraz() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi391-raw").await;

    let raw = "Dátum;Suma;Príjemca;Kategória\n2026-07-01;-12.50;Pekáreň;Jedlo\n";
    let (status, resp) = call_raw(&app, &preview_path(&book_id), Some(&token), raw.as_bytes().to_vec()).await;
    assert_eq!(status, StatusCode::OK, "raw náhľad: {resp}");
    assert_eq!(resp["detected_format"], "csv", "raw bajty: {resp}");
    // raw vetva: `size_bytes` je dĺžka tela ako doteraz (telo je súbor)
    assert_eq!(resp["size_bytes"], json!(raw.len()), "raw size_bytes bez zmeny: {resp}");

    let preview = &resp["preview"];
    // existujúce polia a hodnoty — bez zmeny od WI 222/251
    assert_eq!(preview["total_rows"], json!(1), "raw default: {preview}");
    let row = &preview["rows"].as_array().unwrap()[0];
    assert_eq!(row["amount_i64"], json!(-1250), "raw default suma: {row}");
    assert_eq!(preview["income_total_i64"], json!(0), "raw default súčet: {preview}");
    assert_eq!(preview["expense_total_i64"], json!(-1250), "raw default súčet: {preview}");
    // aditívne polia s defaultmi: žiadne nastavenie prišlo, hlavička je 1.
    // riadok, oddeľovač detekovaný, mierka defaultná
    assert_eq!(preview["header_rows"], json!(0), "aditívne, default: {preview}");
    assert_eq!(preview["delimiter"], json!(";"), "aditívne, detekcia: {preview}");
    assert_eq!(preview["currency_scale"], json!(2), "aditívne, default: {preview}");
    assert_eq!(
        preview["columns"],
        json!(["Dátum", "Suma", "Príjemca", "Kategória"]),
        "aditívne columns aj pre raw: {preview}"
    );
    assert_eq!(preview["expense_total_minor"], json!("-1250"), "aditívne minor: {preview}");
}

// ---------------------------------------------------------------------------
// (6) istota: JSON obálka padne do CSV vetvy, nie do inej vetvy
// ---------------------------------------------------------------------------

/// **Kompaktový JSON bez nového riadka** by `detect_format` vyhodnotil ako
/// `unknown` (jeden riadok → podmienka `head.contains('\n')` neplatí).
/// Rozhodnutie o obálke preto predchádza detekcii — tento test pinuje, že
/// takové telo je 200 CSV náhľad, nie 400 `import_format_unknown`.
#[tokio::test]
async fn wi391_kompaktova_obalka_nieje_neznamy_format() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi391-kompakt").await;

    let csv = "Dátum;Suma;Príjemca;Kategória\n2026-07-01;-12.50;Pekáreň;Jedlo\n";
    let compact = format!("{{\"file\":\"{}\",\"delimiter\":\";\"}}", to_hex_local(csv.as_bytes()));
    assert!(!compact.contains('\n'), "telo je jeden riadok: {compact}");

    let (status, resp) = call_raw(&app, &preview_path(&book_id), Some(&token), compact.into_bytes()).await;
    assert_eq!(status, StatusCode::OK, "kompaktná obálka: {resp}");
    assert_eq!(resp["detected_format"], "csv", "obálka → CSV vetva: {resp}");
    assert_eq!(resp["preview"]["total_rows"], json!(1), "náhľad prešiel: {resp}");
}

/// JSON objekt **bez kľúča `file`** nie je obálka — kráči detekciou z
/// obsahu ako doteraz (kompaktový JSON → `unknown`).
#[tokio::test]
async fn wi391_json_bez_kluca_file_nieje_obalka() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi391-nofile").await;

    let (status, resp) = call_raw(
        &app,
        &preview_path(&book_id),
        Some(&token),
        b"{\"delimiter\":\";\"}".to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "JSON bez `file`: {resp}");
    assert_eq!(resp["code"], json!("import_format_unknown"), "detekcia rozhoduje: {resp}");
}

/// Raw `.mmb` telo (magic SQLite) nesmie obálkové rozhodnutie ukorznúť do
/// CSV vetvy — ostáva na `.mmb` vetve a jej kódoch.
#[tokio::test]
async fn wi391_raw_mmb_telo_zostava_na_mmb_vetve() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi391-mmb").await;

    // Platná prázdna SQLite databáza (bez MMEX tabuliek — clean-room D-104):
    // magic sedí, read-only otvorenie prejde, verziu nájsť nedokáže →
    // kód `.mmb` vetvy (`open_mmb_readonly` → verijná stena).
    let path = std::env::temp_dir().join(format!("wi391-empty-{}.sqlite", std::process::id()));
    {
        let conn = Connection::open(&path).expect("prázdna SQLite");
        conn.execute_batch("PRAGMA user_version = 0;").expect("user_version");
    }
    let bytes = std::fs::read(&path).expect("bajty");
    let _ = std::fs::remove_file(&path);
    assert_eq!(&bytes[..16], b"SQLite format 3\0", "magic");

    let (status, resp) = call_raw(&app, &preview_path(&book_id), Some(&token), bytes).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "prázdna .mmb: {resp}");
    assert_eq!(
        resp["code"],
        json!("import_file_unreadable"),
        "kód z .mmb vetvy, nie z CSV vetvy ani `import_format_unknown`: {resp}"
    );
}

// ---------------------------------------------------------------------------
// (7) menovité chyby obálky: account_id / currency_scale / neznámy kľúč
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi391_obalka_odmieta_account_id() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi391-accid").await;

    let mut extra = preamble_envelope_extra();
    extra["account_id"] = json!("00000000-0000-4000-8000-000000000000");
    let (status, resp) = call(
        &app,
        &preview_path(&book_id),
        Some(&token),
        envelope(CSV_PREAMBLE, extra),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "account_id v náhľade: {resp}");
    assert_eq!(resp["code"], json!("import_commit_envelope_invalid"), "jeden slovník obálky (D-37): {resp}");
    let err = resp["error"].as_str().unwrap_or_default();
    assert!(err.contains("account_id"), "veta menuje kľúč: {err}");
    assert!(err.contains("náhľad nemá cieľový účet"), "veta vysvetľuje dôvod: {err}");
    assert!(err.contains("dovolené:"), "veta vymenúva dovolené kľúče: {err}");
    assert!(err.contains("header_rows"), "zoznam dovolených je úplný: {err}");
}

#[tokio::test]
async fn wi391_obalka_odmieta_currency_scale() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi391-scale").await;

    let mut extra = preamble_envelope_extra();
    extra["currency_scale"] = json!(4);
    let (status, resp) = call(
        &app,
        &preview_path(&book_id),
        Some(&token),
        envelope(CSV_PREAMBLE, extra),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "currency_scale: {resp}");
    assert_eq!(resp["code"], json!("import_commit_envelope_invalid"), "rovnaká doktrína ako commit: {resp}");
    let err = resp["error"].as_str().unwrap_or_default();
    assert!(err.contains("currency_scale"), "veta menuje kľúč: {err}");
    assert!(err.contains("D-75"), "veta cituje doktrínu mierky: {err}");
}

#[tokio::test]
async fn wi391_obalka_odmieta_nezname_kluce() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi391-unknown").await;

    let mut extra = preamble_envelope_extra();
    extra["encoding"] = json!("windows-1250");
    let (status, resp) = call(
        &app,
        &preview_path(&book_id),
        Some(&token),
        envelope(CSV_PREAMBLE, extra),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "neznámy kľúč: {resp}");
    assert_eq!(resp["code"], json!("import_commit_envelope_invalid"), "{resp}");
    let err = resp["error"].as_str().unwrap_or_default();
    assert!(err.contains("neznámy kľúč obálky `encoding`"), "WI 162: {err}");
    assert!(err.contains("dovolené:"), "veta vymenúva dovolené kľúče: {err}");
}

/// **Stráž navyše, ktorú karta nediktovala.** Obálka je CSV prenos, nie
/// univerzálny obal. Keďže rozhodnutie o obálke predchádza `detect_format`,
/// klient by inak dostal chybu `csv_*` o súbore, o ktorom uzol vie, že je
/// OFX či QIF — klamná veta vo zmysle WI 316. Náhľad to pomenuje.
#[tokio::test]
async fn wi391_obalka_odmieta_cudzi_format() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi391-cudzi-format").await;

    // OFX 1.x SGML: `OFXHEADER:` je prvý riadok, detekcia ho pozná.
    let ofx = "OFXHEADER:100\nDATA:OFXSGML\nVERSION:102\nSECURITY:NONE\n";
    let (status, resp) = call(
        &app,
        &preview_path(&book_id),
        Some(&token),
        envelope(ofx, json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "ofx v obálke: {resp}");
    assert_eq!(resp["code"], json!("import_preview_envelope_format"), "{resp}");
    let err = resp["error"].as_str().unwrap_or_default();
    assert!(err.contains("`ofx`"), "veta menuje skutočný formát: {err}");
    assert!(err.contains("raw"), "veta hovorí, čo s tým: {err}");
    // D-69: fixtúru píše test, nie ruka — presne tento pár kódu a vety
    // uvidí FE, ak si omylom zabalí OFX do náhľadovej obálky.
    write_or_compare(
        "error_import_preview_envelope_format.json",
        &json!({"code": resp["code"].clone(), "error": resp["error"].clone()}),
    );

    // QIF: prvá riadka `!Type:`.
    let qif = "!Type:Bank\nHeader:Dátum\n";
    let (status, resp) = call(
        &app,
        &preview_path(&book_id),
        Some(&token),
        envelope(qif, json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "qif v obálke: {resp}");
    assert_eq!(resp["code"], json!("import_preview_envelope_format"), "{resp}");
    assert!(
        resp["error"]
            .as_str()
            .unwrap_or_default()
            .contains("`qif`"),
        "veta menuje skutočný formát: {resp}"
    );

    // Text bez oddeľovača je `unknown`, nie cudzí formát — ten smie ostať
    // v obálke a povie o ňom menovite až `preview_csv`.
    let (status, resp) = call(
        &app,
        &preview_path(&book_id),
        Some(&token),
        envelope("len jeden riadok bez oddeľovača", json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "unknown text: {resp}");
    assert_eq!(
        resp["code"],
        json!("import_parse_failed"),
        "skutočná parse chyba CSV ostáva na svojom kóde aj po zjednotení: {resp}"
    );
    assert!(
        resp["error"]
            .as_str()
            .unwrap_or_default()
            .starts_with("csv: "),
        "veta náhľadu má rovnaký tvar ako doteraz: {resp}"
    );
}

/// **D-127 dokončené (M2 pozn. 3 k 130!234).** Náhľad viac nemieša chyby
/// mapovania do `import_parse_failed` — volá ten istý mapovací stôl ako
/// commit, takže o tom istom defekte hovoria rovnakým kódom a rovnakou
/// vetou. Fixtúru preto píše aj číta **ten istý súbor** ako commit z WI 390:
/// jedna pravda, jeden pár kódu a vety, dvaja výrobcovia.
#[tokio::test]
async fn wi391_nahlad_hlasia_map_chybu_tym_istym_kodom_jako_commit() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi391-d127").await;

    let mut extra = preamble_envelope_extra();
    extra["mapping"] = json!([{"column": "Neexistuje", "field": "amount"}]);
    let (status, resp) = call(
        &app,
        &preview_path(&book_id),
        Some(&token),
        envelope(CSV_PREAMBLE, extra),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "map chyba: {resp}");
    assert_eq!(
        resp["code"],
        json!("import_csv_map_unknown_column"),
        "náhľad musí pomenovať variant `MapError` kódom, nie vetou (D-127)"
    );
    let err = resp["error"].as_str().unwrap_or_default();
    assert!(err.contains("Neexistuje"), "veta menuje stĺpec: {err}");
    write_or_compare(
        "error_import_csv_map_unknown_column.json",
        &json!({"code": resp["code"].clone(), "error": resp["error"].clone()}),
    );
}

// ---------------------------------------------------------------------------
// (8) D-37: nastavenie aj hex číta ten istý parser ako commit
// ---------------------------------------------------------------------------

/// Chyby nastavenia aj hex dekódovania majú **kód aj vety commitu**
/// (`parse_settings` / `string_field` / `from_hex` cesta) — náhľad nemá
/// druhý slovník pre tú istú gramatiku.
#[tokio::test]
async fn wi391_chyba_nastavenia_a_hexu_ide_tou_istou_cestou_jako_commit() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi391-parser").await;

    // (a) zlé `header_rows` → veta `parse_settings` z commitu
    let (status, resp) = call(
        &app,
        &preview_path(&book_id),
        Some(&token),
        envelope(CSV_PREAMBLE, json!({"header_rows": "dva"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "header_rows: {resp}");
    assert_eq!(resp["code"], json!("import_commit_envelope_invalid"), "{resp}");
    assert!(
        resp["error"].as_str().unwrap_or_default().contains("nezáporné celé číslo"),
        "veta patrí parse_settings: {resp}"
    );

    // (b) neplatný hex → menovitá veta o hex-reťazci
    let (status, resp) = call(
        &app,
        &preview_path(&book_id),
        Some(&token),
        json!({"file": "zz"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "hex: {resp}");
    assert_eq!(resp["code"], json!("import_commit_envelope_invalid"), "{resp}");
    assert!(
        resp["error"].as_str().unwrap_or_default().contains("hex"),
        "veta menuje hex: {resp}"
    );

    // (c) prázdny súbor v obálke → tá istá abeceda ako commit (`import_empty_body`)
    let (status, resp) = call(
        &app,
        &preview_path(&book_id),
        Some(&token),
        json!({"file": ""}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "prázdny file: {resp}");
    assert_eq!(resp["code"], json!("import_empty_body"), "{resp}");
}

// ---------------------------------------------------------------------------
// (9) deklarácia: nová ruta nepribudla (WI 391 mení telá, nie ROUTES)
// ---------------------------------------------------------------------------

#[test]
fn wi391_preview_ruta_nepotrebuje_novu_rutu() {
    let import: Vec<&str> = ROUTES
        .iter()
        .map(|(p, _)| *p)
        .filter(|p| p.contains("/import/"))
        .collect();
    // preview + commit + undo + **convert (WI 555, F21-B — aditívne, D-69)**
    // + **report (WI 567, MYHSN-101 — aditívne, D-69; zámerná ruta per karta
    // WI 567 / audit #7126)**. Mechanický posun počtu o 1 rovnako, ako pin
    // posunul WI 555, keď pribudol convert; ÚČEL testu ostáva: WI 391 mení
    // telá, nie ROUTES — žiadna iná ruta neprirastla.
    assert_eq!(import.len(), 5, "preview + commit + undo + convert + report: {import:?}");
    assert!(import.contains(&"/m/finance/books/{b}/import/preview"));
    assert!(import.contains(&"/m/finance/books/{b}/import/convert"));
    assert!(import.contains(&"/m/finance/books/{b}/import/report/{batch_id}"));
}

// ---------------------------------------------------------------------------
// (10) Kontraktová fixtúra (D-69): tvar odpovede drží živý handler
// ---------------------------------------------------------------------------

fn contracts_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../contracts/finance")
        .canonicalize()
        .unwrap_or_else(|_| panic!("adresár contracts/finance musí existovať"))
}

fn normalize_json(v: &Value, ids: &[(&str, &str)]) -> Value {
    let s = serde_json::to_string_pretty(v).expect("serializacia");
    let mut s = s;
    for (real, alias) in ids {
        s = s.replace(real, alias);
    }
    serde_json::from_str(&s).expect("normalizovany json je platny")
}

/// `UPDATE_CONTRACTS=1` píše, bez premennej porovnáva bajt od bajtu
/// (vzor `finance_wi345_csv_import_commit.rs:846`).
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

#[tokio::test]
async fn wi391_fixtura_csv_import_preview_drzi_zivu_odpoved() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi391-fixtura").await;

    let (status, resp) = call(
        &app,
        &preview_path(&book_id),
        Some(&token),
        envelope(CSV_PREAMBLE, preamble_envelope_extra()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "náhľad: {resp}");
    // Aliasujú sa len UUID hodnoty; mená polí, typy a **hodnoty** sa strážia.
    let pinned = normalize_json(
        &resp,
        &[
            (book_id.as_str(), "<book_id>"),
            (resp["batch"].as_str().unwrap(), "<batch_id>"),
        ],
    );
    write_or_compare("csv_import_preview.json", &pinned);
}
