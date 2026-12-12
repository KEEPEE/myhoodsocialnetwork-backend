#![cfg(feature = "module-finance")]
//! **WI 530 (F20.x):** aging faktúr — `GET /m/finance/books/{b}/invoices/aging`.
//!
//! Stráže karty (imená podľa zoznamu AC, slovensky ako zvyšok testov
//! modulu):
//! - `hranice_kosov_su_presne_na_30_31_60_61_90_91` — 0/30, 31/60, 61/90,
//!   91 dní od splatnosti + `not_due` bucket pre budúcu splatnosť,
//! - `prazdna_kniha_vrati_przdny_prehlad` — nie chyba,
//! - `trashed_faktura_je_mimo` — koš (D-09) von,
//! - `plne_uhradena_faktura_je_mimo` — zostatok 0 z `fin_payment_link` von,
//! - `ciastocna_uhrada_do_prehladu_ide_se_zostatkom` — nie plnou sumou,
//! - `issued_a_received_su_rozliseny` — pohľadávky vs. záväzky,
//! - `referencny_den_z_parametra_meni_vysledok` — deterministicky, žiadne
//!   hodiny; zlý formát je 400 menovitým kódom,
//! - `neclen_knihy_dostane_404` — `book_not_found` (D-126),
//! - `sumy_su_retazce_nie_json_cisla` — D-68 (typ odpovede),
//! - `meny_sa_nemiesaju_a_mierka_priide_z_registra` — D-74/D-75,
//! - `wi530_ziadna_nova_migracia_a_ziadny_bump` — pin nameraný na main.
//!
//! **Zostatok sa netvorí znova:** nohy sa zakladajú cez write path
//! (`POST …/payment-links`, brána WI 276) a prehľad musí počítať tou istou
//! cestou ako export WI 282 — `sum_paid_minor` nad živými nohami. Test
//! `ciastocna_uhrada_do_prehladu_ide_se_zostatkom` by padol pri akejkoľvek
//! druhej kópii pravidla (D-37).
//!
//! Harness je zámerne zhodný s `finance_wi281_reminder_paid_sum.rs`
//! (in-memory DB, seed cez REST operácie, žiadny priamy INSERT do
//! projekcie — fixture má prejsť tou istou bránou ako produkcia).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance::{FIN_PROJECTION_VERSION, FIN_SCHEMA_VERSION};
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi281_reminder_paid_sum.rs`) ----------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi530-test-media")),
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
    s.put_session(
        &node::auth::hash_session_token(&token),
        &acc.id,
        now(),
        3600,
    )
    .unwrap();
    (acc.id, to_hex(&token))
}

/// Deterministické semeno z názvu — inak si dve knihy založia ten istý
/// device kľúč a `attest_device_key` spadne na `DeviceKeyTaken`.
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

/// `(book_id, token)` — Vlastník knihy.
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
    (resp["book"]["book_id"].as_str().unwrap().to_string(), token)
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
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    let json: Value = if bytes.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(e) => {
                let text = String::from_utf8_lossy(&bytes).to_string();
                panic!("nie JSON pre {method} {path} (status {status}): {e} :: {text}");
            }
        }
    };
    (status, json)
}

async fn make_account(app: &axum::Router, token: &str, book_id: &str, name: &str) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(token),
        Some(json!({"name": name, "type": "checking", "currency": "EUR"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "účet {name}: {body}");
    body["account_id"].as_str().unwrap().to_string()
}

async fn make_payee(app: &axum::Router, token: &str, book_id: &str, name: &str) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/payees"),
        Some(token),
        Some(json!({"name": name})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "príjemca {name}: {body}");
    body["payee_id"].as_str().unwrap().to_string()
}

/// Transakcia; `amount` je reťazec v **hlavných jednotkách**mena účtu
/// ("-400.00" = výdaj 40000 minor pri mierke 2). `issued` faktúra sa plní
/// príjmom, `received` výdajom (#3362) — znamienko tu volá test.
async fn make_tx(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    account_id: &str,
    amount: &str,
) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(token),
        Some(json!({"account_id": account_id, "date": "2026-01-10", "amount": amount})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "transakcia {amount}: {body}");
    body["tx_id"].as_str().unwrap().to_string()
}

/// Faktúra s plnou kontrolou nad telom: druh, splatnosť, mena a suma.
/// Jedna položka s `qty_x1000 = 1000` drží účetnú invariantu
/// (`subtotal == amount_minor`, WI 262).
#[allow(clippy::too_many_arguments)]
async fn make_invoice(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    payee_id: &str,
    number: &str,
    kind: &str,
    due_date: &str,
    amount_minor: i64,
    currency: &str,
) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/invoices"),
        Some(token),
        Some(json!({
            "kind": kind,
            "number": number,
            "date": "2026-01-05",
            "due_date": due_date,
            "counterparty_id": payee_id,
            "amount_minor": amount_minor,
            "currency": currency,
            "items": [
                {"seq": 1, "description": "polozka", "qty_x1000": 1_000, "unit_price_minor": amount_minor},
            ],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "faktúra {number}: {body}");
    body["invoice_id"].as_str().unwrap().to_string()
}

/// Noha cez **write path** (rovnaká cesta ako produkcia — brána súčtov,
/// PK dvojice, deterministický `link_id`; WI 276).
async fn pay(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    tx_id: &str,
    invoice_id: &str,
    amount_minor: i64,
) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/payment-links"),
        Some(token),
        Some(json!({
            "tx_id": tx_id,
            "invoice_id": invoice_id,
            "amount_minor": amount_minor,
            "currency": "EUR",
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "noha {amount_minor} (tx {tx_id} → faktúra {invoice_id}): {resp}"
    );
    resp["payment_link"]["link_id"]
        .as_str()
        .unwrap()
        .to_string()
}

/// Faktúra do koša (PUT s `trashed_on` — F18c; koš je stav, nie absencia).
async fn trash_invoice(app: &axum::Router, token: &str, book_id: &str, invoice_id: &str) {
    let (status, body) = call(
        app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/invoices/{invoice_id}"),
        Some(token),
        Some(json!({"trashed_on": "2026-03-16"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "faktúra sa má odhodiť do koša: {body}"
    );
}

fn aging_url(book_id: &str, as_of: Option<&str>) -> String {
    let mut url = format!("/m/finance/books/{book_id}/invoices/aging");
    if let Some(d) = as_of {
        url.push_str(&format!("?as_of={d}"));
    }
    url
}

/// GET aging — 200 sa predpokladá, inak panic s telom (chybové cesty sa
/// testujú zvlášť a volajú `call` priamo).
async fn aging(app: &axum::Router, token: &str, book_id: &str, as_of: Option<&str>) -> Value {
    let (status, body) = call(
        app,
        Method::GET,
        &aging_url(book_id, as_of),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "aging prehľad: {body}");
    body
}

/// Buckety jednej meny ako mapu `label → (issued, received)` — čítač
/// overuje hranice bez toho, že by test opisoval JSON po indexoch.
fn buckets_of<'a>(resp: &'a Value, currency: &str) -> Vec<(&'a str, &'a str, &'a str)> {
    let entry = resp["currencies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["currency"].as_str() == Some(currency))
        .unwrap_or_else(|| panic!("mena {currency} nie je v prehľade: {resp}"));
    entry["buckets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| {
            (
                b["label"].as_str().unwrap(),
                b["issued_minor"].as_str().unwrap(),
                b["received_minor"].as_str().unwrap(),
            )
        })
        .collect()
}

fn bucket(resp: &Value, currency: &str, label: &str) -> (String, String) {
    buckets_of(resp, currency)
        .into_iter()
        .find(|(l, _, _)| *l == label)
        .map(|(_, i, r)| (i.to_string(), r.to_string()))
        .unwrap_or_else(|| panic!("bucket {label} meny {currency} chýba"))
}

// --- 1) hranice košov presne na 30/31, 60/61, 90/91 + not_due --------------

/// **Hranice košov.** Referenčný deň `2026-03-31`; faktúry majú splatnosti
/// presne 0, 30, 31, 60, 61, 90, 91 dní dozadu a jednu v budúcnosti.
/// Hranica je **vrátane**: deň 30 patrí `0_30`, deň 31 `31_60`, deň 60
/// `31_60`, deň 61 `61_90`, deň 90 `61_90` a `90_plus` znamená ≥ 91
/// (deň 90 by inak spadol do dvoch košov naraz). Budúca splatnosť je
/// `not_due` — inak by zmizla z prehľadu, hoci nie je zaplatená.
/// Sumy sú rozlíšiteľné, takže posun faktúry do zlého koša padne na
/// konkrétnom čísle, nie len na počte.
#[tokio::test]
async fn hranice_kosov_su_presne_na_30_31_60_61_90_91() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi530-boundaries").await;
    let cp = make_payee(&app, &token, &book_id, "ACME").await;

    // (splatnosť, počet dní od 2026-03-31, suma, očakávaný koš)
    let cases: [(&str, i64, i64, &str); 8] = [
        ("2026-03-31", 0, 1_000, "0_30"),
        ("2026-03-01", 30, 2_000, "0_30"),
        ("2026-02-28", 31, 3_000, "31_60"),
        ("2026-01-30", 60, 4_000, "31_60"),
        ("2026-01-29", 61, 5_000, "61_90"),
        ("2025-12-31", 90, 6_000, "61_90"),
        ("2025-12-30", 91, 7_000, "90_plus"),
        ("2026-04-15", -15, 8_000, "not_due"),
    ];
    for (i, (due, _days, amount, _bucket)) in cases.iter().enumerate() {
        make_invoice(
            &app,
            &token,
            &book_id,
            &cp,
            &format!("FA-2026-B{i:02}"),
            "issued",
            due,
            *amount,
            "EUR",
        )
        .await;
    }

    let resp = aging(&app, &token, &book_id, Some("2026-03-31")).await;
    assert_eq!(resp["as_of"].as_str(), Some("2026-03-31"));
    let expect = [
        ("not_due", "8000"),
        ("0_30", "3000"),    // 1000 (deň 0) + 2000 (deň 30) — hranica vrátane
        ("31_60", "7000"),   // 3000 (deň 31) + 4000 (deň 60)
        ("61_90", "11000"),  // 5000 (deň 61) + 6000 (deň 90)
        ("90_plus", "7000"), // deň 91 — 90 už patrí 61_90
    ];
    for (label, issued) in expect {
        let (got_issued, received) = bucket(&resp, "EUR", label);
        assert_eq!(got_issued, issued, "bucket {label}");
        assert_eq!(received, "0", "záväzky v koši {label}");
    }
}

// --- 2) prázdna kniha ---------------------------------------------------------

/// **Prázdna kniha nie je chyba** — prehľad vidí prázdno: `currencies: []`,
/// `as_of` sa echa. Rovnaká odpoveď aj pre knihu bez otvorených faktúr.
#[tokio::test]
async fn prazdna_kniha_vrati_przdny_prehlad() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi530-empty").await;
    let resp = aging(&app, &token, &book_id, Some("2026-03-31")).await;
    assert_eq!(resp["as_of"].as_str(), Some("2026-03-31"));
    assert_eq!(resp["currencies"].as_array().unwrap().len(), 0, "{resp}");
}

// --- 3) koš von ---------------------------------------------------------------

/// **Trashed faktúra je mimo** (D-09: koš je stav, nie absencia — štandardný
/// prehľad ho skrýva, rovnako ako výpis faktúr bez `include_trashed`).
/// Kontrolná faktúra bez koša ostáva, takže prázdny výsledok by neznamenal
/// „všetko von“, ale „len koš von“.
#[tokio::test]
async fn trashed_faktura_je_mimo() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi530-trash").await;
    let cp = make_payee(&app, &token, &book_id, "ACME").await;
    let trashed = make_invoice(
        &app,
        &token,
        &book_id,
        &cp,
        "FA-2026-T1",
        "issued",
        "2026-03-15",
        5_000,
        "EUR",
    )
    .await;
    make_invoice(
        &app,
        &token,
        &book_id,
        &cp,
        "FA-2026-T2",
        "issued",
        "2026-03-15",
        7_000,
        "EUR",
    )
    .await;
    trash_invoice(&app, &token, &book_id, &trashed).await;

    let resp = aging(&app, &token, &book_id, Some("2026-03-20")).await;
    let (issued, _) = bucket(&resp, "EUR", "0_30");
    assert_eq!(
        issued, "7000",
        "faktúra v koši smie byť len tá, čo nie je v koši: {resp}"
    );
}

// --- 4) plne uhradená von, čiastočne so zostatkom -----------------------------

/// **Plne uhradená faktúra (zostatok 0 z `fin_payment_link`) je mimo** a
/// **čiastočne uhradená ide do prehľadu so ZOSTATKOM**, nie s plnou sumou.
/// Nohy vznikli cez write path, takže test meria tú istú cestu, akou nohy
/// vznikajú v produkcii; prehľad musí počítať `sum_paid_minor` nad živými
/// nohami (D-37 — jeden zdroj ako export WI 282).
#[tokio::test]
async fn ciastocna_uhrada_do_prehladu_ide_se_zostatkom() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi530-paid").await;
    let cp = make_payee(&app, &token, &book_id, "ACME").await;
    let acct = make_account(&app, &token, &book_id, "GBA").await;

    // Plne uhradená: 1000.00 EUR príjem, noha 100000 → zostatok 0 → von.
    let full = make_invoice(
        &app,
        &token,
        &book_id,
        &cp,
        "FA-2026-P1",
        "issued",
        "2026-03-15",
        100_000,
        "EUR",
    )
    .await;
    let tx_full = make_tx(&app, &token, &book_id, &acct, "1000.00").await;
    pay(&app, &token, &book_id, &tx_full, &full, 100_000).await;

    // Čiastočne: príjem 1000.00, noha len 40000 → zostatok 60000.
    let part = make_invoice(
        &app,
        &token,
        &book_id,
        &cp,
        "FA-2026-P2",
        "issued",
        "2026-03-15",
        100_000,
        "EUR",
    )
    .await;
    let tx_part = make_tx(&app, &token, &book_id, &acct, "1000.00").await;
    pay(&app, &token, &book_id, &tx_part, &part, 40_000).await;

    let resp = aging(&app, &token, &book_id, Some("2026-03-20")).await;
    let (issued, _) = bucket(&resp, "EUR", "0_30");
    assert_eq!(
        issued, "60000",
        "do prehľadu ide zostatok 100000 − 40000, plne uhradená (P1) je von: {resp}"
    );
}

// --- 5) issued / received rozlíšenie ------------------------------------------

/// **Pohľadávky a záväzky sú stĺpce, nie jedna suma.** `issued` (pohľadávka,
/// hrubá suma 5000) a `received` (záväzok 3000) so splatnosťou v tom istom
/// koši musia stáť v `issued_minor` resp. `received_minor` — zmiešaná suma
/// by skrývala, či kniha dlhuje alebo jej dlžia.
#[tokio::test]
async fn issued_a_received_su_rozliseny() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi530-kinds").await;
    let cp = make_payee(&app, &token, &book_id, "ACME").await;
    make_invoice(
        &app,
        &token,
        &book_id,
        &cp,
        "FA-2026-I1",
        "issued",
        "2026-03-15",
        5_000,
        "EUR",
    )
    .await;
    make_invoice(
        &app,
        &token,
        &book_id,
        &cp,
        "FA-2026-R1",
        "received",
        "2026-03-15",
        3_000,
        "EUR",
    )
    .await;

    let resp = aging(&app, &token, &book_id, Some("2026-03-20")).await;
    let (issued, received) = bucket(&resp, "EUR", "0_30");
    assert_eq!(issued, "5000", "{resp}");
    assert_eq!(received, "3000", "{resp}");
}

// --- 6) referenčný deň z parametru --------------------------------------------

/// **Referenčný deň prichádza z parametru a mení výsledok deterministicky**
/// (doména nevidí hodiny — vzor `reminders.rs`). Ta istá faktúra so
/// splatnosťou 2026-03-15 je pri `as_of=2026-03-20` v `0_30`, pri
/// `as_of=2026-06-30` (107 dní) v `90_plus` a pri `as_of=2026-03-01`
/// (budúca splatnosť) v `not_due`. Zlý formát je 400 menovitým kódom
/// `invoice_aging_date_invalid`, nie prekladateľná veta; bez parametra
/// odpovedá 200 (default = dnešok uzla, jediné čítanie hodín v obale).
#[tokio::test]
async fn referencny_den_z_parametra_meni_vysledok() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi530-refday").await;
    let cp = make_payee(&app, &token, &book_id, "ACME").await;
    make_invoice(
        &app,
        &token,
        &book_id,
        &cp,
        "FA-2026-R1",
        "issued",
        "2026-03-15",
        4_000,
        "EUR",
    )
    .await;

    let early = aging(&app, &token, &book_id, Some("2026-03-20")).await;
    assert_eq!(bucket(&early, "EUR", "0_30").0, "4000", "{early}");
    let late = aging(&app, &token, &book_id, Some("2026-06-30")).await;
    assert_eq!(bucket(&late, "EUR", "90_plus").0, "4000", "{late}");
    let future = aging(&app, &token, &book_id, Some("2026-03-01")).await;
    assert_eq!(bucket(&future, "EUR", "not_due").0, "4000", "{future}");

    // Zlý formát: 400 + menovitý kód (štýl `reminder_date_invalid`).
    for bad in ["2026-13-40", "nezmysel", "2026-3-5"] {
        let (status, body) = call(
            &app,
            Method::GET,
            &aging_url(&book_id, Some(bad)),
            Some(&token),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "as_of={bad}: {body}");
        assert_eq!(
            body["code"].as_str(),
            Some("invoice_aging_date_invalid"),
            "as_of={bad}: {body}"
        );
    }

    // Bez parametra: 200 (dnešok uzla) — odpoveď má as_of kľúč.
    let (status, body) = call(
        &app,
        Method::GET,
        &aging_url(&book_id, None),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["as_of"].is_string(), "{body}");
}

// --- 7) práva -----------------------------------------------------------------

/// **Nečlen knihu nevidí:** 404 `book_not_found` (nie 403) — existencia
/// knihy sa neprezradí, rovnaké pravidlo ako na zvyšných invoice routách.
#[tokio::test]
async fn neclen_knihy_dostane_404() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _token) = book(&app, &shared, "wi530-outsider").await;
    let (_sid, tok) = make_session(&shared, "wi530-outsider-ucet", &[]);
    let (status, resp) = call(
        &app,
        Method::GET,
        &aging_url(&book_id, Some("2026-03-20")),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "cudzia kniha: {resp}");
    assert_eq!(resp["code"].as_str(), Some("book_not_found"), "{resp}");
}

// --- 8) peniaze na drôte (D-68) ------------------------------------------------

/// **Sumy sú reťazce, nie JSON čísla.** `issued_minor`/`received_minor`
/// aj `scale` nesmú byť čísla na drôte: i64/i128 minor units cestou cez
/// JSON číslo by sa mohlo zraziť na double (D-68/D-35). Test číta typ
/// každého peňažného poľa priamo z odpovede.
#[tokio::test]
async fn sumy_su_retazce_nie_json_cisla() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi530-strings").await;
    let cp = make_payee(&app, &token, &book_id, "ACME").await;
    make_invoice(
        &app,
        &token,
        &book_id,
        &cp,
        "FA-2026-S1",
        "issued",
        "2026-03-15",
        1_250,
        "EUR",
    )
    .await;

    let resp = aging(&app, &token, &book_id, Some("2026-03-20")).await;
    let entry = &resp["currencies"][0];
    assert_eq!(entry["currency"].as_str(), Some("EUR"));
    for b in entry["buckets"].as_array().unwrap() {
        assert!(
            b["issued_minor"].is_string(),
            "issued_minor musí byť reťazec (D-68): {b}"
        );
        assert!(
            b["received_minor"].is_string(),
            "received_minor musí byť reťazec (D-68): {b}"
        );
    }
    assert_eq!(entry["buckets"][1]["issued_minor"].as_str(), Some("1250"));
}

// --- 9) meny sa nemiešajú, mierka z registra (D-74/D-75) ----------------------

/// **Agregáty sa nemiešajú — grupujú sa per mena.** Kniha môže mať faktúry
/// v viacerých menách (export WI 282: „každá nesie vlastný `currency`“);
/// súčet cez meny by bol fabrikácia — presne ten dôvod, akým dashboard
/// grupuje podľa `(mena, scale)`. EUR (mierka 2), JPY (mierka 0) a kód
/// mimo registra `XXX` musia stáť v troch samostatných záznamoch
/// `currencies` (zoradené podľa kódu), každý so svojou mierkou z registra
/// `fin_currency`; `XXX` má `scale: null` — mierka sa nedomýšľa.
#[tokio::test]
async fn meny_sa_nemiesaju_a_mierka_priide_z_registra() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi530-currencies").await;
    let cp = make_payee(&app, &token, &book_id, "ACME").await;
    for (num, cur, amount) in [
        ("FA-2026-C1", "EUR", 1_250i64),
        ("FA-2026-C2", "JPY", 700),
        ("FA-2026-C3", "XXX", 500),
    ] {
        make_invoice(
            &app,
            &token,
            &book_id,
            &cp,
            num,
            "issued",
            "2026-03-15",
            amount,
            cur,
        )
        .await;
    }

    let resp = aging(&app, &token, &book_id, Some("2026-03-20")).await;
    let currencies = resp["currencies"].as_array().unwrap();
    assert_eq!(currencies.len(), 3, "{resp}");
    let codes: Vec<&str> = currencies
        .iter()
        .map(|c| c["currency"].as_str().unwrap())
        .collect();
    assert_eq!(codes, vec!["EUR", "JPY", "XXX"], "poradie per mena: {resp}");
    assert_eq!(currencies[0]["scale"].as_i64(), Some(2), "EUR mierka 2");
    assert_eq!(currencies[1]["scale"].as_i64(), Some(0), "JPY mierka 0");
    assert!(
        currencies[2]["scale"].is_null(),
        "XXX mimo registra — mierka sa nedomýšľa (D-75): {resp}"
    );
    // Žiadna mena nie je zmiešaná: každá niesie len svoju sumu.
    assert_eq!(bucket(&resp, "EUR", "0_30").0, "1250");
    assert_eq!(bucket(&resp, "JPY", "0_30").0, "700");
    assert_eq!(bucket(&resp, "XXX", "0_30").0, "500");
}

// --- 10) stráž: žiadna migrácia, žiadny bump (konvencia wi274/wi281) ----------

/// **WI 530 je bez migrácie.** `fin_payment_link` existuje od `MIGRATION_V20`
/// (WI 276) a aging je čisté čítanie — karta to výslovne zakazuje: žiadna
/// nová verzia schémy, žiadny bump `FIN_SCHEMA_VERSION`/`FIN_PROJECTION_VERSION`,
/// žiadny nový `OP_TYPES` položka. Piny sú namerané na main (`d459818`):
/// **26 / 19**. Zdrojová stráž číta súbor novej routy compile-time (`include_str!`)
/// a hlása akýkoľvek `CREATE TABLE`/`MIGRATION_V` mimo komentárov.
#[test]
fn wi530_ziadna_nova_migracia_a_ziadny_bump() {
    // Compile-time stráže: spodná hranica = „tento rez nebumpoval"
    // (konvencia `finance_wi281_reminder_paid_sum`).
    const _: () = assert!(
        FIN_SCHEMA_VERSION >= 26,
        "FIN_SCHEMA_VERSION nesmie klesnúť pod 26 (namerané na d459818); \
         WI 530 nepridal migráciu — rásť môže len cudzia migrácia"
    );
    const _: () = assert!(
        FIN_PROJECTION_VERSION >= 19,
        "FIN_PROJECTION_VERSION nesmie klesnúť pod 19 (namerané na d459818); \
         WI 530 len číta projekciu — definíciu súčtu feedu nemení"
    );
    // Zdrojová stráž: súbor novej routy neobsahuje vykonávateľné DDL ani
    // migračnú konštantu. Komentáre sa najprv odstrihnú — hlavička modulu
    // smie slovo „migrácia" spomenúť, kód v ňom nesmie having DDL.
    let src = include_str!("../src/modules/finance/rest_invoice_aging.rs");
    for line in src.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("//") {
            continue; // `//!` hlavička aj `///` dokumentácia nie sú kód
        }
        assert!(
            !trimmed.contains("CREATE TABLE") && !trimmed.contains("MIGRATION_V"),
            "WI 530 nemá žiadnu migráciu — DDL v kóde: {line}"
        );
    }
}
