#![cfg(feature = "module-finance")]
//! **WI 499:** report builder má formát **`xlsx`** — dynamické hlavičky,
//! sumy per mierka groupy, hybrid #5748 a **round-trip cez `calamine`**.
//!
//! Čo tento súbor dokazuje (DoD karty 499, variant B z #5750):
//!
//! 1. **Jeden zdroj riadkov (D-37):** XLSX nevzniká z druhého dopytu.
//!    Bunky workbooku sa rovnajú hodnotám JSON odpovede tej istej zostavy —
//!    merané priamo (JSON ↔ calamine), nie tvrdením.
//! 2. **Dynamické hlavičky:** stĺpce sú dimenzia + **aliasy metrík** v
//!    poradí, v akom ich klient poslal. Nie CSV hlavičky transakcií —
//!    builder žiadne CSV nevydáva (zmerané #5744).
//! 3. **Mierka per groupa:** EUR (scale 2) a JPY (scale 0) v tom istom
//!    workbooku majú každá svoju hodnotu aj masku; `NumberFormats` z 352
//!    ich drží vedľa seba v tom istom stĺpci.
//! 4. **Hybrid #5748:** suma s ≤ 15 platnými ciframi je numerická bunka,
//!    suma s 16 ciframi je **textová** bunka s presným reťazcom.
//! 5. **Dátumová dimenzia:** `month`/`year` sú textové bunky. Writer z 352
//!    píše sekvenčný deň len vtedy, keď má celý dátum `(year, month, day)`;
//!    groupa mesiaca deň nemá a domýšľať ho by bol klam.
//! 6. **JSON cesta sa nesmenila (pair D-69):** absencia `format` a
//!    `format=json` dávajú bajtovo tú istú odpoveď ako pred WI 499 a
//!    `format=xlsx` ju nemení.
//! 7. **Neznámy formát má vlastný kód** `report_format_unknown` a správa
//!    menuje **len** to, čo táto cesta vie — nie množinu knižného exportu
//!    (`csv, qif, ofx, xml, mmb, invoices, xlsx`), čo by o tejto route
//!    klamalo (D-127).
//! 8. **Chyby dopytu sú na oboch cestách identické** — formát nemění, čo
//!    je chyba.
//!
//! Dáta sú syntetické; do repozitára sa nedostáva žiadny binárny súbor.
//! Kontraktovú fixtúru `error_report_format_unknown.json` **píše tento test**
//! (`UPDATE_CONTRACTS=1`), nie ruka — a jej meno rešpektuje stráž WI 310/321
//! (`wi310_straz_nazvy_error_fixtur_drzia_prefix_error`).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use calamine::{open_workbook_from_rs, Data, Range, Reader, Xlsx};
use myhsn_core::identity::DevicePublicKey;
use node::api::SharedStore;
use node::modules::finance_xlsx_export::SHEET_REPORT;
use node::store::Store;
use serde_json::{json, Value};
use std::io::Cursor;
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

/// Magic hlavička ZIP kontajnera — XLSX je OOXML = ZIP (rovnaké merítko
/// ako pri `.mmb` vo WI 252: testuje formát súboru, nie príponu).
const ZIP_MAGIC: &[u8] = b"PK\x03\x04";

// ---------------------------------------------------------------------------
// helpery: router, dáta, HTTP
// ---------------------------------------------------------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi499-test-media")),
        node::calls::CallsState::off(shared.clone()),
        &node::cors::HttpConfig::default(),
        std::sync::Arc::new(node::roles::AuthConfig::default()),
        node::modules::ModulesConfig::default(),
        std::sync::Arc::new(node::caps::CreateGate::new(
            node::caps::ChannelsConfig::default(),
        )),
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

fn make_session(shared: &SharedStore, username: &str) -> String {
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let acc = s.create_account(username, DUMMY_PHC, now()).unwrap();
    s.attest_device_key(
        &acc.id,
        &DevicePublicKey::from_seed(&seed_for(username)),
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
    token.iter().map(|b| format!("{b:02x}")).collect()
}

/// Odpoveď ako JSON (pre cesty, ktoré JSON očakávajú).
async fn call(
    app: &axum::Router,
    method: Method,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (status, _, json, _) = call_full(app, method, path, token, body).await;
    (status, json)
}

/// Odpoveď ako (status, hlavičky, JSON, bajty). Binárnu odpoveď nemožno
/// čítať cez `call` — tam telo nie je JSON.
async fn call_full(
    app: &axum::Router,
    method: Method,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, axum::http::HeaderMap, Value, Vec<u8>) {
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
    let headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 22)
        .await
        .unwrap()
        .to_vec();
    let json = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|e| {
            panic!("nie JSON pre {method} {path}: {e} — telo {} B", bytes.len())
        })
    };
    (status, headers, json, bytes)
}

async fn raw_bytes(
    app: &axum::Router,
    path: &str,
    token: &str,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let req = Request::builder()
        .method(Method::GET)
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 22)
        .await
        .unwrap()
        .to_vec();
    (status, headers, bytes)
}

async fn book(app: &axum::Router, shared: &SharedStore, name: &str) -> (String, String) {
    let token = make_session(shared, &format!("owner-{name}"));
    let (status, resp) = call(
        app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        Some(json!({"name": name, "template": "empty"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha sa má vytvoriť: {resp}");
    (resp["book"]["book_id"].as_str().unwrap().to_string(), token)
}

async fn account(
    app: &axum::Router,
    book_id: &str,
    token: &str,
    name: &str,
    currency: &str,
) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(token),
        Some(json!({"name": name, "type": "checking", "currency": currency})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "účet {name} {currency}: {resp}"
    );
    resp["account_id"].as_str().unwrap().to_string()
}

async fn category(app: &axum::Router, book_id: &str, token: &str, name: &str) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/categories"),
        Some(token),
        Some(json!({"name": name, "kind": "expense"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kategória: {resp}");
    resp["category_id"].as_str().unwrap().to_string()
}

#[allow(clippy::too_many_arguments)]
async fn txn(
    app: &axum::Router,
    book_id: &str,
    token: &str,
    account_id: &str,
    date: &str,
    amount: &str,
    category_id: Option<&str>,
    note: &str,
) {
    let mut body = json!({"account_id": account_id, "date": date, "amount": amount, "note": note});
    if let Some(c) = category_id {
        body["category_id"] = json!(c);
    }
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(token),
        Some(body),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "transakcia {amount} {date}: {resp}"
    );
}

fn build_path(book_id: &str, query: &str) -> String {
    format!("/m/finance/books/{book_id}/transactions/report/build{query}")
}

async fn build_json(app: &axum::Router, book_id: &str, token: &str, query: &str) -> Value {
    let (status, resp) = call(
        app,
        Method::GET,
        &build_path(book_id, query),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "build {query}: {resp}");
    resp
}

/// XLSX na bajtoch → workbook + list reportu pod menom `SHEET_REPORT`.
fn report_sheet(bytes: Vec<u8>) -> Range<Data> {
    assert!(
        bytes.starts_with(ZIP_MAGIC),
        "generátor nevyplil ZIP kontajner (prvých 8 bajtov: {:?})",
        &bytes[..bytes.len().min(8)]
    );
    let mut wb: Xlsx<Cursor<Vec<u8>>> = open_workbook_from_rs(Cursor::new(bytes))
        .expect("calamine nedokáže otvoriť vygenerovaný XLSX");
    wb.worksheet_range(SHEET_REPORT)
        .unwrap_or_else(|e| panic!("workbook neobsahuje list `{SHEET_REPORT}`: {e}"))
}

async fn build_xlsx(app: &axum::Router, book_id: &str, token: &str, query: &str) -> Range<Data> {
    let sep = if query.contains('?') { "&" } else { "?" };
    let (status, headers, bytes) = raw_bytes(
        app,
        &build_path(book_id, &format!("{query}{sep}format=xlsx")),
        token,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "format=xlsx musí byť 200: {}",
        String::from_utf8_lossy(&bytes)
    );
    assert_eq!(
        headers["content-type"].to_str().unwrap(),
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "binárna odpoveď musí deklarovať OOXML workbook"
    );
    report_sheet(bytes)
}

fn cell(range: &Range<Data>, row: usize, col: usize) -> Data {
    range.get((row, col)).cloned().unwrap_or(Data::Empty)
}

fn text_of(data: &Data) -> String {
    match data {
        Data::Empty => String::new(),
        Data::String(s) => s.clone(),
        other => panic!("bunka nie je text: {other:?}"),
    }
}

/// Bunka ako **číslo**. Textová bunka sem nesmie vstúpiť — preto `panic`,
/// nie `Option`: test, ktorý chce text, píše `text_of`.
fn number_of(data: &Data) -> f64 {
    match data {
        Data::Float(v) => *v,
        Data::Int(v) => *v as f64,
        other => panic!("bunka nie je numerická: {other:?}"),
    }
}

fn header_row(range: &Range<Data>) -> Vec<String> {
    (0..range.width())
        .map(|c| text_of(&cell(range, 0, c)))
        .collect()
}

// ---------------------------------------------------------------------------
// 1. round-trip: hlavičky a poradie stĺpcov
// ---------------------------------------------------------------------------

/// **Hlavičky = aliasy metrík, nie CSV hlavičky transakcií.** Poradie
/// stĺpcov je poradie, v akom klient poslal `metrics` — dimenzia a mena
/// idú pred ne, lebo ich nesie každá groupa.
#[tokio::test]
async fn wi499_xlsx_hlavicky_su_aliasy_metrik_v_poradi_klienta() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, t) = book(&app, &shared, "wi499-hlavicky").await;
    let eur = account(&app, &b, &t, "EUR", "EUR").await;
    txn(&app, &b, &t, &eur, "2026-01-05", "10.00", None, "a").await;
    txn(&app, &b, &t, &eur, "2026-01-20", "2.50", None, "b").await;

    let sheet = build_xlsx(&app, &b, &t, "?group_by=month&metrics=count,sum_amount").await;
    assert_eq!(
        header_row(&sheet),
        vec![
            "key",
            "currency",
            "currency_scale",
            "tx_count",
            "sum_amount_minor"
        ],
        "hlavička je dimenzia + aliasy metrík v poradí klienta"
    );
    assert_eq!(sheet.height(), 2, "hlavička + 1 groupa");
    assert_eq!(text_of(&cell(&sheet, 1, 0)), "2026-01");
    assert_eq!(text_of(&cell(&sheet, 1, 1)), "EUR");
    assert_eq!(number_of(&cell(&sheet, 1, 2)), 2.0, "mierka groupy");
    assert_eq!(number_of(&cell(&sheet, 1, 3)), 2.0, "tx_count");
    assert_eq!(
        number_of(&cell(&sheet, 1, 4)),
        12.50,
        "sum_amount na mierku 2"
    );
}

/// **Poradie stĺpcov sleduje `metrics`:** obrátené poradie tokenov dá
/// obrátené poradie stĺpcov aj hodnôt. Test pinuje, že poradie nie je
/// abeceda ani poradie metrickej tabuľky.
#[tokio::test]
async fn wi499_xlsx_obratene_metrics_obratia_stlpce() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, t) = book(&app, &shared, "wi499-poradie").await;
    let eur = account(&app, &b, &t, "EUR", "EUR").await;
    txn(&app, &b, &t, &eur, "2026-02-01", "7.00", None, "a").await;

    let a = build_xlsx(&app, &b, &t, "?group_by=month&metrics=sum_amount,count").await;
    let z = build_xlsx(&app, &b, &t, "?group_by=month&metrics=count,sum_amount").await;
    assert_eq!(
        header_row(&a),
        vec![
            "key",
            "currency",
            "currency_scale",
            "sum_amount_minor",
            "tx_count"
        ]
    );
    assert_eq!(
        header_row(&z),
        vec![
            "key",
            "currency",
            "currency_scale",
            "tx_count",
            "sum_amount_minor"
        ]
    );
    // stĺpce sa posunú spolu s hodnotami — nie je to len prehozená hlavička
    assert_eq!(number_of(&cell(&a, 1, 3)), 7.00);
    assert_eq!(number_of(&cell(&a, 1, 4)), 1.0);
    assert_eq!(number_of(&cell(&z, 1, 3)), 1.0);
    assert_eq!(number_of(&cell(&z, 1, 4)), 7.00);
}

/// Všetky štyri metriky: hlavičiek je 3 + 4 a aliasy sú doslovné mená z
/// metrickej tabuľky (`report_metric`), nie ich SQL fragmenty.
#[tokio::test]
async fn wi499_xlsx_stvori_metriky_dynamicky_rozsah() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, t) = book(&app, &shared, "wi499-stvori").await;
    let eur = account(&app, &b, &t, "EUR", "EUR").await;
    txn(&app, &b, &t, &eur, "2026-03-01", "1.00", None, "a").await;
    txn(&app, &b, &t, &eur, "2026-03-02", "-3.00", None, "b").await;
    txn(&app, &b, &t, &eur, "2026-03-03", "20.00", None, "c").await;

    let sheet = build_xlsx(
        &app,
        &b,
        &t,
        "?group_by=month&metrics=sum_amount,count,min_amount,max_amount",
    )
    .await;
    assert_eq!(
        header_row(&sheet),
        vec![
            "key",
            "currency",
            "currency_scale",
            "sum_amount_minor",
            "tx_count",
            "min_amount_minor",
            "max_amount_minor"
        ]
    );
    assert_eq!(number_of(&cell(&sheet, 1, 3)), 18.00);
    assert_eq!(number_of(&cell(&sheet, 1, 4)), 3.0);
    assert_eq!(
        number_of(&cell(&sheet, 1, 5)),
        -3.00,
        "min je záporné číslo"
    );
    assert_eq!(number_of(&cell(&sheet, 1, 6)), 20.00);
}

// ---------------------------------------------------------------------------
// 2. mierka per groupa (nie per súbor)
// ---------------------------------------------------------------------------

/// EUR (scale 2) a JPY (scale 0) v tej istej knihe dávajú **dve groupy** a
/// každá má svoju mierku. V JSON je to `currency_scale` riadka; v workbooku
/// je to hodnota bunky — 1234 JPY minor je 1234, nie 12.34.
#[tokio::test]
async fn wi499_xlsx_mierka_per_groupa_a_nie_per_subor() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, t) = book(&app, &shared, "wi499-mierky").await;
    let eur = account(&app, &b, &t, "EUR", "EUR").await;
    let jpy = account(&app, &b, &t, "JPY", "JPY").await;
    txn(&app, &b, &t, &eur, "2026-04-01", "12.34", None, "eur").await;
    txn(&app, &b, &t, &jpy, "2026-04-02", "1234", None, "jpy").await;

    let json = build_json(&app, &b, &t, "?group_by=month").await;
    assert_eq!(json["groups"].as_array().unwrap().len(), 2, "dve groupy");

    let sheet = build_xlsx(&app, &b, &t, "?group_by=month").await;
    assert_eq!(sheet.height(), 3, "hlavička + 2 groupy");
    let rows: Vec<(String, String, f64, f64)> = (1..sheet.height())
        .map(|r| {
            (
                text_of(&cell(&sheet, r, 1)),
                text_of(&cell(&sheet, r, 0)),
                number_of(&cell(&sheet, r, 2)),
                number_of(&cell(&sheet, r, 3)),
            )
        })
        .collect();
    let eur_row = rows.iter().find(|(c, ..)| c == "EUR").expect("EUR groupa");
    let jpy_row = rows.iter().find(|(c, ..)| c == "JPY").expect("JPY groupa");
    assert_eq!(
        (eur_row.2, eur_row.3),
        (2.0, 12.34),
        "EUR: mierka 2, suma 12.34"
    );
    assert_eq!(
        (jpy_row.2, jpy_row.3),
        (0.0, 1234.0),
        "JPY: mierka 0, suma 1234"
    );
    assert_eq!(
        eur_row.1, jpy_row.1,
        "rovnaký kľúč mesiaca, dve meny vedľa seba"
    );
}

// ---------------------------------------------------------------------------
// 3. hybrid #5748: 15 cifier číslo, 16 cifier text
// ---------------------------------------------------------------------------

/// Suma s **16 platnými ciframi** nemôže skončiť v numerickej bunke: f64
/// ju neudrží a numerická bunka by v účtovnom podklade klamala. Writer z
/// 352 ju necháva **textovú** s presným reťazcom — report to dedí.
#[tokio::test]
async fn wi499_xlsx_hybrid_16_cifier_textova_bunka_s_presnym_retezcom() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, t) = book(&app, &shared, "wi499-hybrid16").await;
    let eur = account(&app, &b, &t, "EUR", "EUR").await;
    // minor units 9 007 199 254 740 993 = 2^53 + 1 → 16 platných cifier
    txn(
        &app,
        &b,
        &t,
        &eur,
        "2026-05-01",
        "90071992547409.93",
        None,
        "hranica",
    )
    .await;

    let json = build_json(&app, &b, &t, "?group_by=month").await;
    assert_eq!(
        json["groups"][0]["sum_amount_minor"].as_str(),
        Some("9007199254740993"),
        "JSON posiela minor units reťazcom (D-68)"
    );

    let sheet = build_xlsx(&app, &b, &t, "?group_by=month").await;
    assert_eq!(
        text_of(&cell(&sheet, 1, 3)),
        "90071992547409.93",
        "16 cifier musí byť textová bunka s presným reťazcom"
    );
}

/// Suma s **15 platnými ciframi** je naopak numerická — Excel v nej počíta.
#[tokio::test]
async fn wi499_xlsx_hybrid_15_cifier_numericka_bunka() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, t) = book(&app, &shared, "wi499-hybrid15").await;
    let eur = account(&app, &b, &t, "EUR", "EUR").await;
    // minor units 100 000 000 000 000 = 10^14 → 15 platných cifier
    // (`1000000000000.00` bez bodky). 10^15 minor by už bolo 16 cifier a
    // skončil by v textovej bunke — to meria predchádzajúci test.
    txn(
        &app,
        &b,
        &t,
        &eur,
        "2026-06-01",
        "1000000000000.00",
        None,
        "pod hranicou",
    )
    .await;

    let sheet = build_xlsx(&app, &b, &t, "?group_by=month").await;
    assert_eq!(
        number_of(&cell(&sheet, 1, 3)),
        1e12,
        "15 platných cifier patrí do numerickej bunky"
    );
}

/// `tx_count` je **numerická** bunka, nie text — inak by sa počet v
/// tabuľke nedal sčítať.
#[tokio::test]
async fn wi499_xlsx_pocet_bunka_numericka_nie_textova() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, t) = book(&app, &shared, "wi499-pocet").await;
    let eur = account(&app, &b, &t, "EUR", "EUR").await;
    for i in 0..3 {
        txn(
            &app,
            &b,
            &t,
            &eur,
            &format!("2026-07-0{}", i + 1),
            "1.00",
            None,
            "t",
        )
        .await;
    }
    let sheet = build_xlsx(&app, &b, &t, "?group_by=month&metrics=count").await;
    assert_eq!(number_of(&cell(&sheet, 1, 3)), 3.0, "tx_count je číslo");
}

// ---------------------------------------------------------------------------
// 4. dátumová dimenzia: text, nie sekvenčný deň
// ---------------------------------------------------------------------------

/// `month` a `year` sú v workbooke **textové** bunky. Writer z 352 píše
/// sekvenčný deň len vtedy, keď má celý dátum `(year, month, day)`; groupa
/// mesiaca deň nemá. Test pinuje, že sa z `2026-01` nestal number 46023 a
/// z `2026` number 2026 — a že poradie, ktoré sľubuje SQL
/// (`substr(date,1,7)` lexikograficky = chronologicky), v bunke platí.
#[tokio::test]
async fn wi499_xlsx_datumova_dimenzia_zostava_text_a_nie_serial() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, t) = book(&app, &shared, "wi499-datum").await;
    let eur = account(&app, &b, &t, "EUR", "EUR").await;
    txn(&app, &b, &t, &eur, "2026-01-31", "1.00", None, "jan").await;
    txn(&app, &b, &t, &eur, "2025-12-01", "2.00", None, "dec").await;

    let month = build_xlsx(&app, &b, &t, "?group_by=month").await;
    assert_eq!(text_of(&cell(&month, 1, 0)), "2025-12");
    assert_eq!(text_of(&cell(&month, 2, 0)), "2026-01");

    let year = build_xlsx(&app, &b, &t, "?group_by=year").await;
    assert_eq!(header_row(&year)[0], "key");
    assert_eq!(text_of(&cell(&year, 1, 0)), "2025");
    assert_eq!(text_of(&cell(&year, 2, 0)), "2026");
}

/// Dimenzia `category` s NULL kľúčom („bez kategórie“) je v workbooke
/// **prázdna bunka**, nie reťazec „null“ — a v JSON je to `null`. Obe
/// tvári tej istej groupy.
#[tokio::test]
async fn wi499_xlsx_null_kluc_prazdna_bunka_a_json_null() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, t) = book(&app, &shared, "wi499-null").await;
    let eur = account(&app, &b, &t, "EUR", "EUR").await;
    let jedla = category(&app, &b, &t, "Jedlo").await;
    txn(
        &app,
        &b,
        &t,
        &eur,
        "2026-08-01",
        "5.00",
        None,
        "bez kategórie",
    )
    .await;
    txn(
        &app,
        &b,
        &t,
        &eur,
        "2026-08-02",
        "7.00",
        Some(&jedla),
        "s kategóriou",
    )
    .await;

    let json = build_json(&app, &b, &t, "?group_by=category").await;
    let null_groupy: Vec<&Value> = json["groups"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|g| g["key"].is_null())
        .collect();
    assert_eq!(null_groupy.len(), 1, "JSON má groupu s key: null");

    let sheet = build_xlsx(&app, &b, &t, "?group_by=category").await;
    let prazdne: Vec<usize> = (1..sheet.height())
        .filter(|r| matches!(cell(&sheet, *r, 0), Data::Empty))
        .collect();
    assert_eq!(prazdne.len(), 1, "XLSX má práve jednu prázdnu bunku kľúča");
    assert_eq!(
        text_of(&cell(&sheet, 1, 0)),
        jedla,
        "NULL kľúč ide naposledy (determinizmus WI 66), živá kategória prvá"
    );
}

// ---------------------------------------------------------------------------
// 5. JSON ↔ XLSX: jeden zdroj riadkov (D-37)
// ---------------------------------------------------------------------------

/// **Bunky workbooku sa rovnajú hodnotám JSON odpovede** tej istej zostavy.
/// Toto je dôkaz, že XLSX nie je druhý report: porovnáva sa výstup oboch
/// rendererov, nie dve očakávania.
#[tokio::test]
async fn wi499_xlsx_bunky_sedia_na_json_odpoved_tej_istej_zostavy() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, t) = book(&app, &shared, "wi499-par").await;
    let eur = account(&app, &b, &t, "EUR", "EUR").await;
    let jpy = account(&app, &b, &t, "JPY", "JPY").await;
    txn(&app, &b, &t, &eur, "2026-09-01", "10.10", None, "a").await;
    txn(&app, &b, &t, &eur, "2026-09-02", "20.20", None, "b").await;
    txn(&app, &b, &t, &jpy, "2026-09-03", "5000", None, "c").await;

    let q = "?group_by=month&metrics=sum_amount,count,min_amount";
    let json = build_json(&app, &b, &t, q).await;
    let sheet = build_xlsx(&app, &b, &t, q).await;

    assert_eq!(sheet.height(), 1 + json["groups"].as_array().unwrap().len());
    assert_eq!(json["count"].as_i64().unwrap() as usize + 1, sheet.height());

    for (i, g) in json["groups"].as_array().unwrap().iter().enumerate() {
        let r = i + 1;
        let scale = g["currency_scale"].as_i64().unwrap();
        assert_eq!(number_of(&cell(&sheet, r, 2)), scale as f64);
        assert_eq!(
            text_of(&cell(&sheet, r, 1)),
            g["currency"].as_str().unwrap()
        );
        for (alias, col) in [("sum_amount_minor", 3usize), ("min_amount_minor", 5usize)] {
            let minor: i64 = g[alias]
                .as_str()
                .unwrap()
                .parse()
                .expect("minor units reťazec");
            let ocakavana = minor as f64 / 10f64.powi(scale as i32);
            let bunka = number_of(&cell(&sheet, r, col));
            assert!(
                (bunka - ocakavana).abs() < 5e-7,
                "{alias} groupa {i}: bunka {bunka} ≠ {ocakavana} (minor {minor}, scale {scale})"
            );
        }
        assert_eq!(
            number_of(&cell(&sheet, r, 4)),
            g["tx_count"].as_f64().unwrap()
        );
    }
}

// ---------------------------------------------------------------------------
// 6. JSON cesta sa nesmenila (pair D-69)
// ---------------------------------------------------------------------------

/// Absencia `format`, `format=json` a koexistencia s `format=xlsx`: JSON
/// odpoveď je **bajtovo** tá istá. Karta žiada aditívnu zmenu — existujúci
/// klient, existujúce testy (WI 66) ani FE pair nesmú vidieť rozdiel.
#[tokio::test]
async fn wi499_json_cesta_sa_nesmenila_pair_d69() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, t) = book(&app, &shared, "wi499-d69").await;
    let eur = account(&app, &b, &t, "EUR", "EUR").await;
    txn(&app, &b, &t, &eur, "2026-10-01", "10.00", None, "a").await;
    txn(&app, &b, &t, &eur, "2026-11-01", "20.00", None, "b").await;

    for q in [
        "?group_by=month",
        "?group_by=month&format=json",
        "?group_by=month&metrics=count,sum_amount&order_by=-count",
        "?group_by=month&metrics=count,sum_amount&order_by=-count&format=json",
    ] {
        let (status, headers, _, bytes) =
            call_full(&app, Method::GET, &build_path(&b, q), Some(&t), None).await;
        assert_eq!(status, StatusCode::OK, "{q}");
        assert_eq!(
            headers["content-type"].to_str().unwrap(),
            "application/json",
            "{q}"
        );
        println!("WI499 JSON {q} = {} bajtov", bytes.len());
    }

    // absencia == format=json bajtovo
    let (_, _, a) = raw_bytes(
        &app,
        &build_path(&b, "?group_by=month&metrics=count,sum_amount"),
        &t,
    )
    .await;
    let (_, _, z) = raw_bytes(
        &app,
        &build_path(&b, "?group_by=month&metrics=count,sum_amount&format=json"),
        &t,
    )
    .await;
    assert_eq!(a, z, "`format=json` musí byť tá istá odpoveď ako absencia");

    // a telo je stále ten istý kontrakt: kľúče `report_builder.json`
    let v: Value = serde_json::from_slice(&a).unwrap();
    let mut klice: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
    klice.sort();
    let mut klice_groupy: Vec<String> = v["groups"][0]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    klice_groupy.sort();
    assert_eq!(
        klice,
        vec![
            "count",
            "group_by",
            "groups",
            "limit",
            "metrics",
            "order_by",
            "truncated"
        ]
    );
    assert_eq!(
        klice_groupy,
        vec![
            "currency",
            "currency_scale",
            "key",
            "sum_amount_minor",
            "tx_count"
        ]
    );
}

// ---------------------------------------------------------------------------
// 7. neznámy formát: vlastný kód, vlastná množina
// ---------------------------------------------------------------------------

/// Neznámy `format` je 400 `report_format_unknown` a správa menuje **len**
/// `json, xlsx`. Množina knižného exportu (`csv, qif, ofx, xml, mmb,
/// invoices, xlsx`) tu nesmie padnúť — táto cesta ich nevie a správa, ktorá
/// o tom tvrdí opak, by klientovi klamala (D-127).
#[tokio::test]
async fn wi499_neznamy_format_400_report_format_unknown_a_mnozina_teto_cesty() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, t) = book(&app, &shared, "wi499-format").await;

    for raw in ["csv", "qif", "ofx", "xml", "mmb", "invoices", "XLSX", ""] {
        let (status, resp) = call(
            &app,
            Method::GET,
            &build_path(&b, &format!("?group_by=month&format={raw}")),
            Some(&t),
            None,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "format={raw} musí byť 400: {resp}"
        );
        assert_eq!(
            resp["code"].as_str(),
            Some("report_format_unknown"),
            "format={raw}"
        );
        let error = resp["error"].as_str().unwrap();
        // Správa echoe požadovanú hodnotu (`format 'qif' …`), preto sa
        // porovnáva časť ZA zoznamom — inak by test obvinil vlastné echo.
        let podporovane = error
            .split("podporované: ")
            .nth(1)
            .unwrap_or_else(|| panic!("správa nemenuje podporované formáty: {error}"));
        assert_eq!(
            podporovane, "json, xlsx",
            "zoznam musí byť presne množina tejto cesty (formát '{raw}')"
        );
        for klam in ["qif", "ofx", "mmb", "invoices", "xml"] {
            assert!(
                !podporovane.contains(klam),
                "zoznam podporovaných menuje {klam}, čo táto cesta nevie: {error}"
            );
        }
    }
}

/// `format` je **známy parameter** a neznámy token sa neignoruje (D-64).
/// Pred WI 499 parameter vôbec neexistoval a hodnota sa zahodila — merané
/// na základni, pinované tu. Zároveň: iný neznámy parameter sa ignoruje
/// naďalej (`BuilderQuery` nemá `deny_unknown_fields`), teda zmena je
/// obmedzená na `format`.
#[tokio::test]
async fn wi499_format_nie_ticho_ignorovany_iny_parameter_ans() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, t) = book(&app, &shared, "wi499-ignorovanie").await;
    let eur = account(&app, &b, &t, "EUR", "EUR").await;
    txn(&app, &b, &t, &eur, "2026-12-01", "1.00", None, "a").await;

    let (status, resp) = call(
        &app,
        Method::GET,
        &build_path(&b, "?group_by=month&uplne_nezname=1"),
        Some(&t),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "neznámy parameter ostáva ignorovaný: {resp}"
    );
    assert!(resp.get("groups").is_some(), "ide o JSON odpoveď");

    // `format` sa naopak ignorovať NESMIE: neznámy token má kód
    let (status, resp) = call(
        &app,
        Method::GET,
        &build_path(&b, "?group_by=month&format=xlsxlsx"),
        Some(&t),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{resp}");
    assert_eq!(resp["code"].as_str(), Some("report_format_unknown"));

    let (status, _, _) = raw_bytes(&app, &build_path(&b, "?group_by=month&format=xlsx"), &t).await;
    assert_eq!(status, StatusCode::OK, "známy formát musí prejsť");
}

// ---------------------------------------------------------------------------
// 8. chyba dopytu sa formátom nemení
// ---------------------------------------------------------------------------

/// `bad_group_by`, `bad_metric`, `bad_order_by` a `invalid_limit` majú na
/// oboch cestách **tú istú** obálku. Formát menuje renderer, nie kontrolu
/// dopytu — inak by tá istá chyba dvakrát znamenala dve veci.
#[tokio::test]
async fn wi499_chyby_dopytu_su_na_oboch_cestach_identické() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, t) = book(&app, &shared, "wi499-chyby").await;

    for q in [
        "?group_by=dnes",
        "?group_by=month&metrics=avg_amount",
        "?group_by=month&order_by=nepoznam",
        "?group_by=month&limit=abc",
        "?group_by=month&metrics=count,count",
    ] {
        let (json_status, json_body) =
            call(&app, Method::GET, &build_path(&b, q), Some(&t), None).await;
        let (xlsx_status, xlsx_body) = call(
            &app,
            Method::GET,
            &build_path(&b, &format!("{q}&format=xlsx")),
            Some(&t),
            None,
        )
        .await;
        assert_eq!(json_status, xlsx_status, "{q}: status sa formátom nemení");
        assert_eq!(json_body, xlsx_body, "{q}: obálka sa formátom nemení");
        assert_ne!(
            json_body["code"].as_str(),
            Some("report_format_unknown"),
            "{q}"
        );
    }
}

// ---------------------------------------------------------------------------
// 9. strop, prázdny výsledok, hlavičky odpovede
// ---------------------------------------------------------------------------

/// `limit` platí aj pre workbook: XLSX má rovnaký počet riadkov ako JSON
/// `groups` a `truncated` v JSONe sedí k počtu riadkov v liste.
#[tokio::test]
async fn wi499_xlsx_limit_a_truncated_drzia_aj_workbook() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, t) = book(&app, &shared, "wi499-limit").await;
    let eur = account(&app, &b, &t, "EUR", "EUR").await;
    for m in 1..=5 {
        txn(
            &app,
            &b,
            &t,
            &eur,
            &format!("2026-{m:02}-01"),
            "1.00",
            None,
            "t",
        )
        .await;
    }

    let json = build_json(&app, &b, &t, "?group_by=month&limit=2").await;
    assert_eq!(json["count"].as_i64(), Some(2));
    assert_eq!(json["truncated"].as_bool(), Some(true));

    let sheet = build_xlsx(&app, &b, &t, "?group_by=month&limit=2").await;
    assert_eq!(sheet.height(), 3, "hlavička + 2 groupy, strop platí aj tu");
}

/// Prázdny výsledok nie je chyba: workbook s hlavičkou existuje (WI 216
/// platí aj pre report — prázdny list má platnú hlavičku).
#[tokio::test]
async fn wi499_xlsx_prazdny_vysledok_platny_workbook_s_hlavickou() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, t) = book(&app, &shared, "wi499-prazdny").await;

    let sheet = build_xlsx(&app, &b, &t, "?group_by=month").await;
    assert_eq!(sheet.height(), 1, "len hlavička");
    assert_eq!(
        header_row(&sheet),
        vec![
            "key",
            "currency",
            "currency_scale",
            "sum_amount_minor",
            "tx_count"
        ]
    );
}

/// Binárna konvencia: `Content-Type` z konštanty generátora a
/// `Content-Disposition` s príponou `xlsx` (WI 252/352).
#[tokio::test]
async fn wi499_xlsx_content_type_a_disposition() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, t) = book(&app, &shared, "wi499-hlavicky-odpovede").await;
    let eur = account(&app, &b, &t, "EUR", "EUR").await;
    txn(&app, &b, &t, &eur, "2026-01-01", "1.00", None, "a").await;

    let (status, headers, bytes) =
        raw_bytes(&app, &build_path(&b, "?group_by=year&format=xlsx"), &t).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers["content-type"].to_str().unwrap(),
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
    );
    let cd = headers["content-disposition"].to_str().unwrap();
    let id8: String = b.chars().take(8).collect();
    assert_eq!(
        cd,
        format!("attachment; filename=\"report-{id8}-year.xlsx\""),
        "meno súboru menuje túto cestu a rozmer, nie knihu"
    );
    assert!(bytes.starts_with(ZIP_MAGIC));
}

// ---------------------------------------------------------------------------
// 10. zmluva (D-81): fixtúru píše test, nie ruka
// ---------------------------------------------------------------------------

fn contracts_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/finance")
}

/// Vzor `write_or_compare` z `finance_wi66_report_builder.rs`: fixtúru
/// generuje test z živého handlera (`UPDATE_CONTRACTS=1`), bez neho
/// porovnáva bajtovo.
fn write_or_compare(name: &str, got: &Value) {
    let path = contracts_dir().join(name);
    let want = serde_json::to_string_pretty(got).expect("pretty json") + "\n";
    if std::env::var("UPDATE_CONTRACTS").is_ok() {
        std::fs::write(&path, &want).expect("zapis fixture");
        return;
    }
    let old = std::fs::read_to_string(&path).unwrap_or_else(|_| {
        panic!(
            "chýba kontraktový fixture {} — spusti UPDATE_CONTRACTS=1",
            path.display()
        )
    });
    assert_eq!(old, want, "kontrakt {} sa líši od fixtureu (ak je zmena zámer, prepíš fixtures a zosynchronizuj FE kópiu, D-81)", name);
}

/// **Zmluva WI 499 (D-81):** chybová obálka nového kódu tejto cesty.
/// Meno fixtúry rešpektuje stráž WI 310/321 — koreňové kľúče sú `code` aj
/// `error`, preto prefix `error_`.
#[tokio::test]
async fn wi499_zmluva_report_format_unknown_d81() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, t) = book(&app, &shared, "wi499-zmluva").await;

    let (status, err) = call(
        &app,
        Method::GET,
        &build_path(&b, "?group_by=month&format=qif"),
        Some(&t),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(err["code"].as_str(), Some("report_format_unknown"));
    write_or_compare("error_report_format_unknown.json", &err);
}
