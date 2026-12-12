#![cfg(feature = "module-finance")]
//! **WI 65 (MYHSN-89 F18n rezu 2):** agregácie/reporty **nad existujúcim
//! filtrom** — súčet podľa mesiaca, kategórie a účtu.
//!
//! Čo tento súbor dokazuje (DoD rezu 2):
//! - **súčet podľa mesiaca = súčet riadkov** tej istej množiny: report
//!   nesmie klamať oproti zoznamu, ktorý klient vidí (zhoda meraná
//!   priamo z `items[].amount_minor`, nie z hardcodovaných čísel),
//! - **filter mení agregáciu presne**: kategória, rozsah aj účet sa na
//!   reporte prejavia rovnako ako na zozname (ten istý zdroj predikátov,
//!   `txn_filter_sql`),
//! - **strop skupín platí** (`STROP_SKUPIN` = 200) a je deterministický:
//!   zoradenie vzostupne, `truncated: true` pri prekročení,
//! - **prázdna množina ⇒ prázdna agregácia, nie chyba** (200, `groups: []`),
//! - **nezmyselný filter ⇒ kód** (`bad_group_by`, `bad_date_filter`,
//!   `inverted_date_range`, `category_not_found`), nie tichá prázdna množina,
//! - **D-09**: trash záznamy do agregácie nepatria; jedine
//!   `include_trashed=1` ich prinavráti,
//! - **mierka z `currency_scale`** (nikdy tichá `2`): JPY účet (scale 0)
//!   má vlastnú skupinu s `currency_scale: 0`, suma ostáva reťazec minor
//!   units (D-68), žiadne `f64`,
//! - **zhoda s keyset pagináciou**: agregácia celej doby ≠ súčet stránok,
//!   ak strop orezal skupiny — a odpoved to povie sama (`truncated`),
//!   takže sa to nedá ticho pomiešať.
//!
//! Bez migrácie, bez novej tabuľky: report je SQL nad tou istou
//! projekciou `fin_transaction JOIN fin_account`.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use node::api::SharedStore;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (vzor `finance_wi65_filter.rs`) --------------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi65r-test-media")),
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
    (acc.id, to_hex_local(&token))
}

fn to_hex_local(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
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
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|e| panic!("nie JSON pre {method} {path}: {e}"))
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

async fn book(app: &axum::Router, shared: &SharedStore, name: &str) -> (String, String) {
    let seed = seed_for(&format!("book-{name}"));
    let (_owner_id, token) = make_session(shared, &format!("owner-{name}"), &[&seed]);
    let (status, resp) = call(
        app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        Some(json!({"name": name, "template": "empty"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha sa má vytvoriť: {resp}");
    (
        resp["book"]["book_id"].as_str().unwrap().to_string(),
        token,
    )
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
    assert_eq!(status, StatusCode::CREATED, "účet: {resp}");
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

#[allow(clippy::too_many_arguments)] // vzor finance_wi65_filter.rs
async fn txn(
    app: &axum::Router,
    book_id: &str,
    token: &str,
    account_id: &str,
    date: &str,
    amount: &str,
    category_id: Option<&str>,
    note: &str,
) -> String {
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
    assert_eq!(status, StatusCode::CREATED, "txn {date} {amount}: {resp}");
    resp["tx_id"].as_str().unwrap().to_string()
}

/// Zoznam: 200 a telo (kvôli porovnaniu súčtov s reportom).
async fn list(app: &axum::Router, book_id: &str, token: &str, query: &str) -> Value {
    let (status, resp) = call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions{query}"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "list `{query}`: {resp}");
    resp
}

/// Report: vráti `(status, telo)` — testy so chybou si status vyberajú sami.
async fn report(app: &axum::Router, book_id: &str, token: &str, query: &str) -> (StatusCode, Value) {
    call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions/report{query}"),
        Some(token),
        None,
    )
    .await
}

/// Report: trvá na 200 a vráti telo.
async fn report_ok(app: &axum::Router, book_id: &str, token: &str, query: &str) -> Value {
    let (status, resp) = report(app, book_id, token, query).await;
    assert_eq!(status, StatusCode::OK, "report `{query}`: {resp}");
    resp
}

/// `(kľúč groupy, minor units)` — report vracia `amount_minor` ako
/// reťazec (D-68); test to trvá explicitne, aby sa nedal prepočiť na číslo.
fn groups_pairs(resp: &Value) -> Vec<(Value, i64)> {
    resp["groups"]
        .as_array()
        .expect("groups je pole")
        .iter()
        .map(|g| {
            let s = g["amount_minor"]
                .as_str()
                .unwrap_or_else(|| panic!("amount_minor musí byť reťazec minor units: {g}"));
            (g["key"].clone(), s.parse::<i64>().expect("i64 minor units"))
        })
        .collect()
}

/// Súčet minor units zo **zoznamu** riadkov — nezávislý základ porovnania.
fn list_sum_by_month(resp: &Value) -> Vec<(String, i64)> {
    let mut acc: Vec<(String, i64)> = Vec::new();
    for row in resp["items"].as_array().expect("items") {
        let month = row["date"].as_str().unwrap()[..7].to_string();
        let minor: i64 = row["amount_minor"]
            .as_str()
            .unwrap_or_else(|| panic!("amount_minor reťazec: {row}"))
            .parse()
            .unwrap();
        if let Some((_, v)) = acc.iter_mut().find(|(m, _)| *m == month) {
            *v += minor;
        } else {
            acc.push((month, minor));
        }
    }
    acc.sort();
    acc
}

/// Fixture: kniha s účtami A/B (EUR), kategóriami C1/C2, piatimi živými
/// transakciami a jednou trashovanou (D-09). Sumy v minor units:
/// t1 +1000 (C1, 2026-01), t2 −250 (—, 2026-01), t3 +700 (C2, 2026-02),
/// t4 −100 (C1, 2026-03), t5 +300 (—, 2026-01), t6 +500 (trash, 2026-01).
async fn fixture(app: &axum::Router, shared: &SharedStore, name: &str) -> Fixture {
    let (book_id, token) = book(app, shared, name).await;
    let a = account(app, &book_id, &token, "Účet A", "EUR").await;
    let b = account(app, &book_id, &token, "Účet B", "EUR").await;
    let c1 = category(app, &book_id, &token, "Jedlo").await;
    let c2 = category(app, &book_id, &token, "Doprava").await;
    let t1 = txn(app, &book_id, &token, &a, "2026-01-05", "10.00", Some(&c1), "prijem").await;
    let t2 = txn(app, &book_id, &token, &a, "2026-01-06", "-2.50", None, "vydaj").await;
    let t3 = txn(app, &book_id, &token, &b, "2026-02-10", "7.00", Some(&c2), "vlak").await;
    let t4 = txn(app, &book_id, &token, &a, "2026-03-15", "-1.00", Some(&c1), "robenka").await;
    let t5 = txn(app, &book_id, &token, &b, "2026-01-06", "3.00", None, "zaduzenie").await;
    let t6 = txn(app, &book_id, &token, &a, "2026-01-20", "5.00", None, "do kosika").await;
    let (status, resp) = call(
        app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/transactions/{t6}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "trash: {resp}");
    Fixture {
        book_id,
        token,
        a,
        b,
        c1,
        c2,
        t1,
        t2,
        t3,
        t4,
        t5,
        t6,
    }
}

struct Fixture {
    book_id: String,
    token: String,
    a: String,
    b: String,
    c1: String,
    c2: String,
    #[allow(dead_code)] // id riadkov nie sú v reporte kľúče; fixture ich drží pre prehľadnosť
    t1: String,
    #[allow(dead_code)]
    t2: String,
    #[allow(dead_code)]
    t3: String,
    #[allow(dead_code)]
    t4: String,
    #[allow(dead_code)]
    t5: String,
    #[allow(dead_code)]
    t6: String,
}

// ---------------------------------------------------------------------------
// 1) súčet podľa mesiaca = súčet riadkov tej istej množiny
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi65_report_mesacny_sucet_sedi_so_suctom_riadkov() {
    let shared = store();
    let app = router_with(shared.clone());
    let f = fixture(&app, &shared, "WI65R mesiac").await;

    let rep = report_ok(&app, &f.book_id, &f.token, "?group_by=month").await;
    // porovnanie s **nezávislým** súčtom zo zoznamu (ten istý filter,
    // žiadny parameter): ak sa agregácia rozíde so zoznamom, test padne
    let rows = list_sum_by_month(&list(&app, &f.book_id, &f.token, "").await);
    let mut from_report: Vec<(String, i64)> = groups_pairs(&rep)
        .into_iter()
        .map(|(k, v)| (k.as_str().expect("mesiac je reťazec").to_string(), v))
        .collect();
    from_report.sort();
    assert_eq!(
        from_report, rows,
        "mesačné súčty reportu sa musia rovnať súčtom riadkov zoznamu: report={rep}"
    );
    // známe sumy: 2026-01 = 1000-250+300 = 1050 (t6 v koši nepatrí),
    // 2026-02 = 700, 2026-03 = -100
    assert_eq!(
        from_report,
        vec![
            ("2026-01".to_string(), 1050),
            ("2026-02".to_string(), 700),
            ("2026-03".to_string(), -100),
        ],
        "sumy fixture: {rep}"
    );
    // deterministické zoradenie: kľúče vzostupne
    let keys: Vec<&str> = rep["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["key"].as_str().unwrap())
        .collect();
    assert_eq!(keys, vec!["2026-01", "2026-02", "2026-03"], "zoradenie: {rep}");
    // mierka ide z currency_scale, suma je reťazec (D-68/D-75)
    assert_eq!(rep["groups"][0]["currency_scale"], json!(2), "mierka: {rep}");
    assert_eq!(rep["groups"][0]["currency"], json!("EUR"), "mena: {rep}");
    assert_eq!(rep["groups"][0]["tx_count"], json!(3), "3 živé v 2026-01: {rep}");
    // report je deterministický: dva rovnaké dopyty = rovnaké telo
    let again = report_ok(&app, &f.book_id, &f.token, "?group_by=month").await;
    assert_eq!(rep, again, "dva rovnaké reporty sa musia rovnať");
}

// ---------------------------------------------------------------------------
// 2) filter mení agregáciu presne (kategória, rozsah, účet)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi65_report_filter_meni_agregaciu_presne() {
    let shared = store();
    let app = router_with(shared.clone());
    let f = fixture(&app, &shared, "WI65R filter").await;

    // kategória C1: report = súčty riadkov C1 (2026-01: 1000, 2026-03: -100)
    let rep = report_ok(
        &app,
        &f.book_id,
        &f.token,
        &format!("?group_by=month&category_id={}", f.c1),
    )
    .await;
    let rows = list_sum_by_month(
        &list(&app, &f.book_id, &f.token, &format!("?category_id={}", f.c1)).await,
    );
    let mut got: Vec<(String, i64)> = groups_pairs(&rep)
        .into_iter()
        .map(|(k, v)| (k.as_str().unwrap().to_string(), v))
        .collect();
    got.sort();
    assert_eq!(got, rows, "report C1 ≠ zoznam C1: {rep}");
    assert_eq!(
        got,
        vec![("2026-01".to_string(), 1000), ("2026-03".to_string(), -100)],
        "C1 sumy: {rep}"
    );

    // rozsah 2026-01-06..2026-02-10 (inclusive): 2026-01 = -250+300 = 50,
    // 2026-02 = 700 — trash t6 (2026-01-20) v rozsahu je, ale nepatrí dovnútra
    let rep = report_ok(
        &app,
        &f.book_id,
        &f.token,
        "?group_by=month&from=2026-01-06&to=2026-02-10",
    )
    .await;
    let rows = list_sum_by_month(
        &list(&app, &f.book_id, &f.token, "?from=2026-01-06&to=2026-02-10").await,
    );
    let mut got: Vec<(String, i64)> = groups_pairs(&rep)
        .into_iter()
        .map(|(k, v)| (k.as_str().unwrap().to_string(), v))
        .collect();
    got.sort();
    assert_eq!(got, rows, "report rozsah ≠ zoznam rozsah: {rep}");
    assert_eq!(
        got,
        vec![("2026-01".to_string(), 50), ("2026-02".to_string(), 700)],
        "rozsah sumy: {rep}"
    );

    // účet B: jediná groupa s key = account_id, súčet 700+300 = 1000
    let rep = report_ok(
        &app,
        &f.book_id,
        &f.token,
        &format!("?group_by=account&account_id={}", f.b),
    )
    .await;
    let pairs = groups_pairs(&rep);
    assert_eq!(pairs.len(), 1, "len účet B: {rep}");
    assert_eq!(pairs[0].0, json!(f.b), "key = account_id: {rep}");
    assert_eq!(pairs[0].1, 1000, "súčet B: {rep}");
}

// ---------------------------------------------------------------------------
// 3) kategória (NULL groupa naposledy) a účet ako rozmer
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi65_report_kategoria_null_a_ucet_dimension() {
    let shared = store();
    let app = router_with(shared.clone());
    let f = fixture(&app, &shared, "WI65R kat").await;

    let rep = report_ok(&app, &f.book_id, &f.token, "?group_by=category").await;
    let pairs = groups_pairs(&rep);
    // tri groupy: C1, C2, NULL (bez kategórie) — NULL je skutočná groupa
    assert_eq!(pairs.len(), 3, "C1, C2, bez-kategorie: {rep}");
    let find = |k: &str| -> i64 {
        pairs
            .iter()
            .find(|(key, _)| key.as_str() == Some(k))
            .unwrap_or_else(|| panic!("groupa {k} chýba: {rep}"))
            .1
    };
    assert_eq!(find(&f.c1), 900, "C1 = 1000-100: {rep}");
    assert_eq!(find(&f.c2), 700, "C2: {rep}");
    // NULL groupa musí byť viditeľná (nie ticho preč) a naposledy
    assert!(pairs.last().unwrap().0.is_null(), "NULL kategória naposledy: {rep}");
    assert_eq!(pairs.last().unwrap().1, 50, "bez kategórie = -250+300: {rep}");

    let rep = report_ok(&app, &f.book_id, &f.token, "?group_by=account").await;
    let pairs = groups_pairs(&rep);
    assert_eq!(pairs.len(), 2, "účty A, B: {rep}");
    let find = |k: &str| -> i64 {
        pairs
            .iter()
            .find(|(key, _)| key.as_str() == Some(k))
            .unwrap_or_else(|| panic!("účet {k} chýba: {rep}"))
            .1
    };
    assert_eq!(find(&f.a), 650, "A = 1000-250-100: {rep}");
    assert_eq!(find(&f.b), 1000, "B = 700+300: {rep}");
    // účet A: kľúče idú vzostupne podľa account_id — porovnaj s zoradením
    let keys: Vec<&str> = pairs.iter().map(|(k, _)| k.as_str().unwrap()).collect();
    let mut sorted = keys.clone();
    sorted.sort_unstable();
    assert_eq!(keys, sorted, "deterministické zoradenie účtov: {rep}");
}

// ---------------------------------------------------------------------------
// 4) D-09: trash do agregácie nepatrí; include_trashed=1 ho vráti
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi65_report_trash_nepatri_d36() {
    let shared = store();
    let app = router_with(shared.clone());
    let f = fixture(&app, &shared, "WI65R trash").await;

    // t6 (+500) je v 2026-01 v koši: bez príznaku nesmie byť v súčte
    let rep = report_ok(&app, &f.book_id, &f.token, "?group_by=month").await;
    let jan = groups_pairs(&rep)
        .into_iter()
        .find(|(k, _)| k.as_str() == Some("2026-01"))
        .expect("2026-01");
    assert_eq!(jan.1, 1050, "trash nesmie byť v súčte: {rep}");

    // s include_trashed=1 sa t6 objaví: 1050 + 500 = 1550
    let rep = report_ok(
        &app,
        &f.book_id,
        &f.token,
        "?group_by=month&include_trashed=1",
    )
    .await;
    let jan = groups_pairs(&rep)
        .into_iter()
        .find(|(k, _)| k.as_str() == Some("2026-01"))
        .expect("2026-01");
    assert_eq!(jan.1, 1550, "include_trashed=1 musí vrátiť aj t6: {rep}");
    assert_eq!(rep["groups"][0]["tx_count"], json!(4), "4 vrátane trash: {rep}");
}

// ---------------------------------------------------------------------------
// 5) prázdna množina ⇒ prázdna agregácia, nie chyba
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi65_report_prazdna_mnozina_nie_chyba() {
    let shared = store();
    let app = router_with(shared.clone());
    let f = fixture(&app, &shared, "WI65R prazdna").await;

    let (status, rep) = report(
        &app,
        &f.book_id,
        &f.token,
        "?group_by=month&from=2030-01-01&to=2030-12-31",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "prázdny rozsah je 200: {rep}");
    assert_eq!(rep["groups"], json!([]), "prázdna agregácia: {rep}");
    assert_eq!(rep["count"], json!(0));
    assert_eq!(rep["truncated"], json!(false));
}

// ---------------------------------------------------------------------------
// 6) nezmyselný filter ⇒ kód, nie tichá prázdna množina
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi65_report_nezmyselny_filter_ma_kod() {
    let shared = store();
    let app = router_with(shared.clone());
    let f = fixture(&app, &shared, "WI65R kody").await;

    for (query, code) in [
        // rozmer je uzatvorený zoznam; tichý výber výchozieho je D-64 zakázaný
        ("?group_by=zoo", "bad_group_by"),
        ("", "bad_group_by"),
        ("?group_by=month&from=2026-13-99", "bad_date_filter"),
        ("?group_by=month&from=2026-05-01&to=2026-01-01", "inverted_date_range"),
        (
            "?group_by=month&category_id=00000000-0000-4000-8000-000000000000",
            "category_not_found",
        ),
    ] {
        let (status, resp) = report(&app, &f.book_id, &f.token, query).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "`{query}` → 400: {resp}");
        assert_eq!(
            resp["code"].as_str(),
            Some(code),
            "`{query}` musí mať kód `{code}`: {resp}"
        );
    }
}

// ---------------------------------------------------------------------------
// 7) mierka z currency_scale — nikdy tichá 2 (JPY scale 0)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi65_report_mierka_z_currency_scale_nie_ticha() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "WI65R meny").await;
    let eur = account(&app, &book_id, &token, "EUR účet", "EUR").await;
    let jpy = account(&app, &book_id, &token, "JPY účet", "JPY").await;
    txn(&app, &book_id, &token, &eur, "2026-04-01", "10.00", None, "eur").await;
    // JPY má scale 0: suma bez desatín, minor units = 5
    txn(&app, &book_id, &token, &jpy, "2026-04-02", "5", None, "jpy").await;

    let rep = report_ok(&app, &book_id, &token, "?group_by=month").await;
    // dva účty s rôznou mierkou = dve skupiny mesiaca, nie jedna zmetka
    let apr = rep["groups"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|g| g["key"] == json!("2026-04"))
        .collect::<Vec<_>>();
    assert_eq!(apr.len(), 2, "EUR a JPY groupa zvlášť: {rep}");
    let eur_g = apr.iter().find(|g| g["currency"] == json!("EUR")).unwrap();
    let jpy_g = apr.iter().find(|g| g["currency"] == json!("JPY")).unwrap();
    assert_eq!(eur_g["currency_scale"], json!(2), "EUR scale: {rep}");
    assert_eq!(eur_g["amount_minor"], json!("1000"), "EUR minor: {rep}");
    // tichá `2` by z JPY urobila 0.05 — tu je scale 0 a suma 5
    assert_eq!(jpy_g["currency_scale"], json!(0), "JPY scale musí byť 0: {rep}");
    assert_eq!(jpy_g["amount_minor"], json!("5"), "JPY minor units: {rep}");
    // D-68: suma je reťazec, nie JSON číslo (žiadne f64 na drôte)
    assert!(jpy_g["amount_minor"].is_string(), "reťazec minor units: {rep}");
}

// ---------------------------------------------------------------------------
// 8) strop skupín + neslúčiteľnosť agregácie a stránok
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi65_report_strop_skupin_a_neslutitelna_agregacia() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "WI65R strop").await;
    let a = account(&app, &book_id, &token, "Účet", "EUR").await;

    // 201 mesiacov = 201 groupa > strop 200
    let mut dates: Vec<String> = Vec::new();
    for y in 2000..=2016 {
        for m in 1..=12 {
            dates.push(format!("{y:04}-{m:02}-15"));
        }
    }
    dates.truncate(201);
    for d in &dates {
        txn(&app, &book_id, &token, &a, d, "1.00", None, "mesac").await;
    }

    let rep = report_ok(&app, &book_id, &token, "?group_by=month").await;
    assert_eq!(rep["limit"], json!(200), "strop je súčasť odpovede: {rep}");
    assert_eq!(rep["count"], json!(200), "strop orezal: {rep}");
    assert_eq!(rep["truncated"], json!(true), "truncated musí byť true: {rep}");
    // deterministické zoradenie: prvé groupy sú najstaršie mesiace
    let keys: Vec<&str> = rep["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["key"].as_str().unwrap())
        .collect();
    assert_eq!(keys[0], "2000-01", "zoradenie vzostupne: {rep}");
    assert_eq!(keys.len(), 200);

    // **neslúčiteľnosť:** súčet stránok zoznamu (celá množina) je 201×100,
    // súčet orezanej agregácie je 200×100. Lišia sa a odpoved to povie sama
    // (`truncated: true`) — klient nemôže agregáciu zamieňať so súčtom
    // stránok, ani by to nešlo ticho.
    let rep_sum: i64 = groups_pairs(&rep).into_iter().map(|(_, v)| v).sum();
    assert_eq!(rep_sum, 200 * 100, "orezaná agregácia: {rep}");
    let mut pages_sum = 0i64;
    let mut after_date = String::new();
    let mut after_id = String::new();
    loop {
        let q = if after_date.is_empty() {
            "?limit=100".to_string()
        } else {
            format!("?limit=100&after_date={after_date}&after_id={after_id}")
        };
        let page = list(&app, &book_id, &token, &q).await;
        for row in page["items"].as_array().unwrap() {
            pages_sum += row["amount_minor"].as_str().unwrap().parse::<i64>().unwrap();
        }
        if !page["has_more"].as_bool().unwrap() {
            break;
        }
        let last = page["items"].as_array().unwrap().last().unwrap().clone();
        after_date = last["date"].as_str().unwrap().to_string();
        after_id = last["tx_id"].as_str().unwrap().to_string();
    }
    assert_eq!(pages_sum, 201 * 100, "keyset prejde všetkých 201: {pages_sum}");
    assert_ne!(
        rep_sum, pages_sum,
        "orezaná agregácia sa nesmie rovnať súčtu stránok — a `truncated` to hlási"
    );
}

// ---------------------------------------------------------------------------
// 9) WI 203 follow-up (riaditeľ #2472): ne-člen knihy nesmie čítať report
// ---------------------------------------------------------------------------

/// **WI 203 follow-up (poznámka riaditeľa #2472):** autentizovaný **ne-člen**
/// knihy nesmie cez report nazrieť do cudzích dát. Skutočný kontrakt modulu:
/// `require_member` fail-closes **404 `book_not_found`** — kniha je pre
/// cudzinca neviditeľná, uzol netečie existenciu (rovnaký kód ako ostatné
/// knižné cesty; nie 403, lebo 403 by potvrdil, že kniha existuje).
/// Test asertuje pravdu, nie domnienku — presne túto triedu omylu uzatvára
/// stráž z WI 203.
#[tokio::test]
async fn wi65_report_neclen_necita_book_not_found() {
    let shared = store();
    let app = router_with(shared.clone());
    let fx = fixture(&app, &shared, "cudzia-kniha").await;

    // druhý autentizovaný účet BEZ členstva v knihe
    let (_acc, foreign_token) = make_session(&shared, "cudzinec", &[&seed_for("cudzinec")]);

    // report: ne-člen → 404 book_not_found (nie 200 prázdne, nie 403)
    let (status, body) = report(&app, &fx.book_id, &foreign_token, "?group_by=month").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "ne-člen musí dostať 404: {body}");
    assert_eq!(
        body["code"].as_str(),
        Some("book_not_found"),
        "kód musí byť book_not_found (netečie existenciu): {body}"
    );

    // sonda: ani konkrétny filter nesmie pustiť dnu
    let (status2, body2) = report(
        &app,
        &fx.book_id,
        &foreign_token,
        &format!("?group_by=account&account_id={}", fx.a),
    )
    .await;
    assert_eq!(status2, StatusCode::NOT_FOUND, "filter tiež 404: {body2}");

    // kontrola, že kniha skutočne existuje a report pre člena funguje
    // (inak by 404 bola fiktívna)
    let ok = report_ok(&app, &fx.book_id, &fx.token, "?group_by=month").await;
    assert!(
        !ok["groups"].as_array().unwrap().is_empty(),
        "člen číta report — 404 pre cudzinca je o členstve, nie o neexistencii"
    );
}

// ---------------------------------------------------------------------------
// 10) WI 469 bod 1 (rozhodnutie riaditeľa #5421): report vylúči nohu prevodu
// ---------------------------------------------------------------------------
//
// **Rozhodnutie riaditeľa #5421** vedome zrušilo vetu „Reporty `sum_amount` /
// `rest_report_builder`: nechať" z #5237: report (`GET …/transactions/report`)
// ani builder (`…/report/build`) nesmú do súčtu ani počtu započítať nohu s
// **živou** väzbou `fin_transfer_link` — prevod nie je príjem ani výdavok
// (#5097). Predikát sa **neprepisuje** (D-37): `report_sql` dostáva
// `transfer_link::EXCLUDE_LIVE_TRANSFER_LEGS`, alias transakcie je v ňom už
// `t`, takže ide o vloženie fragmentu, nie o nové pravidlo.
//
// **Fixtúra zrkadlí produkčný `.mmb` import** (`mmex_import.rs` dáva
// `category_id` na **zápornú zdrojovú** nohu a `Null` na cieľovú). Keby test
// kategorizoval obe nohy, sumy páru (−500 +500) by sa v mesačnom súčte
// vykrátili a aserty na peniaze by boli vakuentné — hryžal by len `tx_count`.
// S kategóriou na jednej nohe sa bez predikátu hýbu peniaze aj počet:
// mesiac získa groupu s `tx_count: 2`, kategória vzrastie o −50000.

// --- priamy prístup k projekcii (stráže fixtúry, nie aserty na odpoveď) -----

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, p, |r| r.get(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
}

fn q_text(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> Option<String> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    match s
        .read_conn()
        .query_row(sql, p, |r| r.get::<_, Option<String>>(0))
    {
        Ok(v) => v,
        Err(rusqlite::Error::QueryReturnedNoRows) => None,
        Err(e) => panic!("dotaz {sql}: {e}"),
    }
}

/// `tx_id` nohy podľa sumy — import neodpovedá id, suma je vo fixtúre
/// unikátna. Jednoriadkový lookup, žiadne `Vec` proti `ORDER BY uuid`.
fn q_txid(shared: &SharedStore, book_id: &str, amount: i64) -> String {
    q_text(
        shared,
        "SELECT tx_id FROM fin_transaction WHERE book_id = ?1 AND amount = ?2",
        &[&book_id.to_string(), &amount],
    )
    .unwrap_or_else(|| panic!("noha {amount} v knihe {book_id} neexistuje"))
}

/// Stráž fixtúry: noha MUSÍ mať živú väzbu — inak test dokazuje len
/// absenciu údajov, nie účinok predikátu.
fn assert_live_link(shared: &SharedStore, book_id: &str, tx: &str) {
    assert_eq!(
        q_i64(
            shared,
            "SELECT COUNT(*) FROM fin_transfer_link WHERE book_id = ?1 AND tx_id = ?2 AND trashed_on IS NULL",
            &[&book_id.to_string(), &tx.to_string()],
        ),
        1,
        "noha {tx} MUSÍ mať živú väzbu"
    );
}

/// QIF commit s prevodom `L[Názov]` — dve nohy + dva väzbové riadky
/// (mechanizmus `txn_create` + `transfer_link`, jedna kniha; vzor
/// `finance_wi56_categories.rs`). Vráti telo commitu.
async fn qif_transfer_pair(
    app: &axum::Router,
    book_id: &str,
    token: &str,
    account_id: &str,
    amount: &str,
) -> Value {
    let qif = format!("!Type:Bank\nD02/02/2026\nT{amount}\nL[Termínovaný]\n^\n");
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(token),
        Some(json!({"file": to_hex_local(qif.as_bytes()), "account_id": account_id})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "QIF commit: {body}");
    body
}

/// `(kľúč groupy, amount_minor, tx_count)` — merané čísla, nie text správy.
/// Test ich vypisuje do stopy, aby red proof ukázal **skutočné hodnoty**.
fn report_rows(resp: &Value) -> Vec<(String, i64, i64)> {
    resp["groups"]
        .as_array()
        .expect("groups je pole")
        .iter()
        .map(|g| {
            (
                g["key"].as_str().unwrap_or("<null>").to_string(),
                g["amount_minor"].as_str().unwrap_or("?").parse().unwrap_or(i64::MIN),
                g["tx_count"].as_i64().unwrap_or(-1),
            )
        })
        .collect()
}

/// `GET …/accounts/{a}/balance` → `balance_minor` (reťazec minor units, D-68).
async fn balance_minor(app: &axum::Router, book_id: &str, token: &str, account_id: &str) -> i64 {
    let (status, resp) = call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/accounts/{account_id}/balance"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "balance: {resp}");
    resp["balance_minor"]
        .as_str()
        .unwrap_or_else(|| panic!("balance_minor musí byť reťazec: {resp}"))
        .parse()
        .expect("i64 minor units")
}

/// **Meraný red proof (WI 469 bod 1):** report sa po importe prevodu s
/// kategorizovanou **zápornou zdrojovou** nohou nesmie zmeniť — ani suma, ani
/// počet, a nesmie v ňom vzniknúť nova groupa. Bez `{nohy}` v `report_sql`:
/// mesiac `2026-02` získa groupu `(0, tx_count 2)` a kategória `Dovoz`
/// `(−80000, 2)` — test zlyhá na číslach, nie na komentári.
#[tokio::test]
async fn wi469_report_vyluci_kategorizovanu_nohu_importneho_paru() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, token) = book(&app, &shared, "wi469-report-par").await;
    let a = account(&app, &b, &token, "Účet A", "EUR").await;
    // cieľový účet QIF prevodu (`L[Termínovaný]`)
    let term = account(&app, &b, &token, "Termínovaný", "EUR").await;
    let dovoz = category(&app, &b, &token, "Dovoz").await;
    // regresný základ: skutočný výdavok −300 € s kategóriou, marec 2026
    txn(&app, &b, &token, &a, "2026-03-01", "-300.00", Some(&dovoz), "dovoz").await;

    let base_month = report_ok(&app, &b, &token, "?group_by=month").await;
    let base_cat = report_ok(&app, &b, &token, "?group_by=category").await;
    println!("WI469-BASE month={:?} category={:?}", report_rows(&base_month), report_rows(&base_cat));
    assert_eq!(report_rows(&base_month), vec![("2026-03".into(), -30000, 1)], "základ mesiaca");
    assert_eq!(report_rows(&base_cat), vec![(dovoz.clone(), -30000, 1)], "základ kategórie");

    // pár z importu: −500 (zdrojová, účet A) / +500 (cieľová, Termínovaný),
    // obe nohy s živou väzbou
    let pair = qif_transfer_pair(&app, &b, &token, &a, "-500.00").await;
    assert_eq!(pair["per_table"]["fin_transfer_link"], json!(2), "väzba oboch nôh: {pair}");
    let neg = q_txid(&shared, &b, -50000);
    let pos = q_txid(&shared, &b, 50000);
    assert_live_link(&shared, &b, &neg);
    assert_live_link(&shared, &b, &pos);

    // kategória LEN na zdrojovej nohe — ako to robí `.mmb` import
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{b}/transactions/{neg}"),
        Some(&token),
        Some(json!({"category_id": dovoz})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "kategória na nohe {neg}: {resp}");
    // stráž fixtúry: zdrojová noha kategóriu MÁ …
    assert_eq!(
        q_text(&shared, "SELECT category_id FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2", &[&b, &neg]).as_deref(),
        Some(dovoz.as_str()),
        "stráž: zdrojová noha {neg} MUSÍ mať kategóriu"
    );
    // … a cieľová ju NEMÁ (inak by sa sumy páru vykrátili, WI 469)
    assert_eq!(
        q_text(&shared, "SELECT category_id FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2", &[&b, &pos]).as_deref(),
        None,
        "stráž: cieľová noha {pos} NESMIE mať kategóriu (zrkadlí .mmb import)"
    );

    // --- MERANIE PO importe: čísla sa nesmú hýbať ---------------------------
    let after_month = report_ok(&app, &b, &token, "?group_by=month").await;
    let after_cat = report_ok(&app, &b, &token, "?group_by=category").await;
    println!("WI469-AFTER month={:?} category={:?}", report_rows(&after_month), report_rows(&after_cat));
    assert_eq!(
        report_rows(&after_month),
        vec![("2026-03".into(), -30000, 1)],
        "noha prevodu nesmie v reporte zmeniť sumu ani počet (mesiac): {after_month}"
    );
    assert_eq!(
        report_rows(&after_cat),
        vec![(dovoz.clone(), -30000, 1)],
        "kategorizovaná noha prevodu nesmie čerpať kategóriu: {after_cat}"
    );
    // celá odpoveď bajt od bajtu — groupa `2026-02` v nej vôbec nesmie byť
    assert_eq!(after_month, base_month, "report mesiaca sa nesmie zmeniť: {after_month}");
    assert_eq!(after_cat, base_cat, "report kategórie sa nesmie zmeniť: {after_cat}");

    // --- podmienka 2 (hranica): účetový FILTER nie je register --------------
    // `report_sql` vie filtrovať podľa účtu (`(?2 = '' OR t.account_id = ?2)`),
    // ale report zostáva agregát príjmov/výdavkov — nie zoznam pohybov. Preto
    // nohy vylučujeme aj s `account_id`; pohyby na účte dokazuje test
    // `wi469_register_a_zostatok_nohe_prevodu_zahrnuju`.
    let acc_month = report_ok(&app, &b, &token, &format!("?group_by=month&account_id={a}")).await;
    println!("WI469-AFTER-UCET month={:?}", report_rows(&acc_month));
    assert_eq!(acc_month, base_month, "report jedného účtu nesmie započítať nohu prevodu: {acc_month}");
    let acc_cat = report_ok(&app, &b, &token, &format!("?group_by=category&account_id={a}")).await;
    assert_eq!(acc_cat, base_cat, "report kategórie jedného účtu nesmie započítať nohu prevodu: {acc_cat}");

    // regresia: bežné transakcie sa počítajú rovnako ako predtým
    assert_eq!(report_rows(&after_month).iter().map(|r| r.2).sum::<i64>(), 1, "tx_count základu");
    let _ = term;
}

/// **Podmienka 2 (hranica, merané):** zostatok účtu a **pohyby na účte**
/// (register = `GET …/transactions`) nohy prevodu **zahŕňať musia** — tam ide
/// o reálny pohyb peňazí. Report aj builder meníme, tieto dvere nie. Test
/// meria, že po importe páru register obe nohy ukazuje a zostatky sa hybu
/// o −50000 / +50000.
#[tokio::test]
async fn wi469_register_a_zostatok_nohe_prevodu_zahrnuju() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, token) = book(&app, &shared, "wi469-register-par").await;
    let a = account(&app, &b, &token, "Účet A", "EUR").await;
    let term = account(&app, &b, &token, "Termínovaný", "EUR").await;

    let base_bal_a = balance_minor(&app, &b, &token, &a).await;
    let base_bal_t = balance_minor(&app, &b, &token, &term).await;
    let base_list = list(&app, &b, &token, &format!("?account_id={a}")).await;
    println!(
        "WI469-BASE-UCET balance_a={base_bal_a} balance_term={base_bal_t} list_a={}",
        base_list["items"].as_array().map(|v| v.len()).unwrap_or(999)
    );

    let pair = qif_transfer_pair(&app, &b, &token, &a, "-500.00").await;
    assert_eq!(pair["per_table"]["fin_transfer_link"], json!(2), "väzba oboch nôh: {pair}");

    // register (zoznam pohybov) nohy **zahŕňa** — obe, na svojich účtoch
    let list_a = list(&app, &b, &token, &format!("?account_id={a}")).await;
    let amounts_a: Vec<i64> = list_a["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|r| r["amount_minor"].as_str().unwrap().parse().unwrap())
        .collect();
    assert_eq!(amounts_a, vec![-50000], "register účtu A MUSÍ obsahovať zdrojovú nohu −50000: {list_a}");
    let list_t = list(&app, &b, &token, &format!("?account_id={term}")).await;
    let amounts_t: Vec<i64> = list_t["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|r| r["amount_minor"].as_str().unwrap().parse().unwrap())
        .collect();
    assert_eq!(amounts_t, vec![50000], "register cieľového účtu MUSÍ obsahovať cieľovú nohu +50000: {list_t}");

    // zostatky sa hybú o skutočné pohyby peňazí
    let bal_a = balance_minor(&app, &b, &token, &a).await;
    let bal_t = balance_minor(&app, &b, &token, &term).await;
    println!("WI469-AFTER-UCET balance_a={bal_a} balance_term={bal_t}");
    assert_eq!(bal_a, base_bal_a - 50000, "zostatok A musí klesnúť o nohu prevodu: {bal_a}");
    assert_eq!(bal_t, base_bal_t + 50000, "zostatok cieľového účtu musí vzrásť o nohu prevodu: {bal_t}");

    // a ten istý pár v reporte NEZMENÍ nič (porovnanie s registerom je ten
    // rozdiel, ktorý podmienka 2 vyžaduje: pohyb áno, príjem/výdavok nie)
    let rep = report_ok(&app, &b, &token, "?group_by=month").await;
    assert_eq!(rep["groups"].as_array().map(|v| v.len()), Some(0), "report musí ostať prázdny: {rep}");
}

/// **Negatívna kontrola po koši partnera (WI 469 + WI 441):** kôš **partnerovej**
/// nohy je v merged stave (vetva `wi441-rez3-atomic`, MR 130!260) košom
/// **celého páru** — `submit_pair_delete` sadí `trashed_on` na obe nohy aj obe
/// väzby. Kategorizovaná noha sa preto nesmie vrátiť do reportu: je v koši.
///
/// **Tento test je na tejto vetve ČERVENÝ a to je správny stav** — bez 441
/// kôš partnerovej nohy sadí len väzbové riadky, kategorizovaná noha žije,
/// jej väzba už nie je živá a `EXCLUDE_LIVE_TRANSFER_LEGS` ju nevynechá
/// (fantóm −500 €). Green je nad merge `wi441-rez3-atomic`; overené v
/// worktree (rovnaká disciplína ako `wi469_kos_nohe_prevodu_…` v
/// `finance_wi56_categories.rs` a `finance_wi64_dashboard.rs`).
#[tokio::test]
async fn wi469_report_kos_partnerovej_nohe_nesmie_vratit_nohu_do_reportu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (b, token) = book(&app, &shared, "wi469-report-kos").await;
    let a = account(&app, &b, &token, "Účet A", "EUR").await;
    let _term = account(&app, &b, &token, "Termínovaný", "EUR").await;
    let dovoz = category(&app, &b, &token, "Dovoz").await;
    txn(&app, &b, &token, &a, "2026-03-01", "-300.00", Some(&dovoz), "dovoz").await;

    let base_cat = report_ok(&app, &b, &token, "?group_by=category").await;
    assert_eq!(report_rows(&base_cat), vec![(dovoz.clone(), -30000, 1)], "základ kategórie");

    let pair = qif_transfer_pair(&app, &b, &token, &a, "-500.00").await;
    assert_eq!(pair["per_table"]["fin_transfer_link"], json!(2), "väzba oboch nôh: {pair}");
    let neg = q_txid(&shared, &b, -50000);
    let pos = q_txid(&shared, &b, 50000);
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{b}/transactions/{neg}"),
        Some(&token),
        Some(json!({"category_id": dovoz})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "kategória na nohe {neg}: {resp}");
    // živá väzba → noha nie je v reporte ani pred košom
    assert_eq!(
        report_ok(&app, &b, &token, "?group_by=category").await,
        base_cat,
        "živá väzba: noha v reporte nie je"
    );

    // --- kôš PARTNEROVEJ (cieľovej) nohy -----------------------------------
    trash_txn(&app, &b, &token, &pos).await;
    let po_kosi = report_ok(&app, &b, &token, "?group_by=category").await;
    println!(
        "WI469-PO-KOSI category={:?} neg_trashed={:?} pos_trashed={:?} neg_zive_vazby={}",
        report_rows(&po_kosi),
        q_text(&shared, "SELECT trashed_on FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2", &[&b, &neg]),
        q_text(&shared, "SELECT trashed_on FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2", &[&b, &pos]),
        q_i64(&shared, "SELECT COUNT(*) FROM fin_transfer_link WHERE book_id = ?1 AND tx_id = ?2 AND trashed_on IS NULL", &[&b, &neg]),
    );
    assert_eq!(
        report_rows(&po_kosi),
        vec![(dovoz.clone(), -30000, 1)],
        "po koši partnerovej nohy sa kategorizovaná noha NESMIE objaviť v reporte: {po_kosi}"
    );
    assert_eq!(po_kosi, base_cat, "report po koši páru sa nesmie zmeniť: {po_kosi}");
}

/// Soft-delete nohy (vzor `finance_wi66_report_builder.rs:284`).
async fn trash_txn(app: &axum::Router, book_id: &str, token: &str, tx_id: &str) {
    let (status, resp) = call(
        app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/transactions/{tx_id}"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "trash txn: {resp}");
}

