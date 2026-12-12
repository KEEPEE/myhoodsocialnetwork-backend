#![cfg(feature = "module-finance")]
//! **WI 282 (F20.5):** export pre účtovníka ukazuje, čo sa na faktúre
//! **skutočne zaplatilo** — `Uhradené` a `Zostatok` počítané z
//! `fin_payment_link` (V20, na `main` od merge `b3f4c2848`).
//!
//! Karta (rozhodnutie **A** — aditívne stĺpce v `invoices`, nie nový
//! formát; zdôvodnenie v `finance_invoice_export`):
//! - `wi282_export_ukazuje_skutocnu_uhradu` — faktúra 100000, jedna živá
//!   noha 60000 → export píše uhradené 60000 a zostatok 40000;
//! - `wi282_uplne_uhradena_faktura_lisi_sa_od_nezaplatenej` — headline:
//!   plne uhradená faktúra je v exporte **rozlíšiteľná** od nezaplatenej;
//! - `wi282_unlinked_leg_sa_nepocita` — po unlinku (`trashed_on` na
//!   všetkých riadkoch `link_id`, D-09) export opäť hlási uhradené 0;
//! - `wi282_jedna_platba_na_viacer_faktur_per_faktura` — jedna platba
//!   viazaná na dve faktúry (trojsĺpcový PK #3365): každý riadok počíta
//!   len svoju nohu;
//! - `wi282_neznama_miera_pise_surove_minor_units` — D-75: neznámy kód
//!   meny = surové minor units + varovanie, nikdy vynájdená miera 2;
//! - `wi282_strojove_tokeny_sa_neprekladaju` — strojové tokeny sú
//!   identické bez ohľadu na locale;
//! - `wi282_ziadna_nova_migracia_a_ziadny_bump` — `FIN_SCHEMA_VERSION`
//!   (≥ 20), `FIN_PROJECTION_VERSION` (≥ 15) a `OP_TYPES` (≥ 47) sú
//!   **LOWER BOUNDS** identické pred aj po zmene; rebrík migrácií bez
//!   dier; v zmenených súboroch nie je `const MIGRATION_V`;
//! - `wi282_riadkovanie_a_escaping_sedi` — protistrana s čiarkou a
//!   uvozovkou prešla **zdieľaným** escaperom (byte-exact), zoradenie
//!   `(date, source_id)` sedí.
//!
//! Peniaze (D-35): i64 minor units, akumulácia v i128, hlasný prekročenie
//! (`pairing_amount_overflow` v doméne, `invoice_export_remaining_overflow`
//! v generátore), nikdy `f64`, nikdy tichý clamp. Status je **derivovaný**
//! — v exporte ho nesú čísla, nie stĺpec.
//!
//! **Nohy vznikajú výhradne reálnou REST write path**
//! (`POST /m/finance/books/{b}/payment-links`, `DELETE …/{link_id}`) —
//! žiadny priamy SQL zápis. Vzor harnessu: `finance_wi271_invoices_export_rest.rs`
//! a `finance_wi276_payment_link.rs` (pomôcky zámerne identické).
//!
//! V guard testoch nie je `or_else` ani `unwrap_or` (WI 235) — zlyhanie
//! musí byť hlasné.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::modules::Module; // FINANCE.migrations() / .version()
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance;
use node::modules::finance_csv::{parse_csv, CsvSettings};
use node::modules::finance_invoice_export::{
    export_invoices, ExportInvoice, InvoiceExportSettings, ERR_REMAINING_OVERFLOW, HEADERS,
    KIND_ISSUED, KIND_RECEIVED, WARN_CURRENCY_UNKNOWN,
};
use node::store::Store;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi271_invoices_export_rest.rs` / `wi276`) ----

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi282-test-media")),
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

/// Deterministické semeno z názvu (rovnaký dôvod ako vo WI 276).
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

async fn call_raw(
    app: &axum::Router,
    method: Method,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Vec<u8>) {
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
    (status, bytes.to_vec())
}

async fn call(
    app: &axum::Router,
    method: Method,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (status, bytes) = call_raw(app, method.clone(), path, token, body).await;
    let json = if bytes.is_empty() {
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

/// `(book_id, owner_token)` — Vlastník knihy.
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
        resp["book"]["book_id"].as_str().expect("book_id").to_string(),
        token,
    )
}

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, p, |r| r.get(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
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
    body["account_id"].as_str().expect("account_id").to_string()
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
    body["payee_id"].as_str().expect("payee_id").to_string()
}

/// Príjem (income) — kladná suma; `issued` faktúru plní príjem (#3365).
async fn make_income_tx(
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
    body["tx_id"].as_str().expect("tx_id").to_string()
}

/// Faktúra `issued` (EUR) s pevnou sumou v minor units — **reálnou REST
/// write path**. Položka je jedna, `qty_x1000 = 1000` ⇒ subtotal =
/// `amount_minor` (účetná invarianta WI 262 / M1 #3237).
async fn make_invoice(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    payee_id: &str,
    number: &str,
    amount_minor: i64,
) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/invoices"),
        Some(token),
        Some(json!({
            "kind": "issued",
            "number": number,
            "date": "2026-01-05",
            "due_date": "2026-02-15",
            "counterparty_id": payee_id,
            "amount_minor": amount_minor,
            "currency": "EUR",
            "items": [
                {"seq": 1, "description": "polozka", "qty_x1000": 1_000, "unit_price_minor": amount_minor},
            ],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "faktúra {number}: {body}");
    body["invoice_id"].as_str().expect("invoice_id").to_string()
}

fn links_url(book_id: &str) -> String {
    format!("/m/finance/books/{book_id}/payment-links")
}

/// **Noha cez skutočný write path** (WI 276): `POST …/payment-links`.
/// Žiadny priamy SQL — karta to výslovne zakazuje.
async fn create_link(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    tx_id: &str,
    invoice_id: &str,
    amount_minor: i64,
    currency: &str,
) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        &links_url(book_id),
        Some(token),
        Some(json!({
            "tx_id": tx_id,
            "invoice_id": invoice_id,
            "amount_minor": amount_minor,
            "currency": currency,
        })),
    )
    .await
}

/// Unlink = kôš na všetky živé riadky `link_id` naraz (D-09).
async fn unlink(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    link_id: &str,
) -> (StatusCode, Value) {
    call(
        app,
        Method::DELETE,
        &format!("{}/{}", links_url(book_id), link_id),
        Some(token),
        None,
    )
    .await
}

async fn export_csv_text(app: &axum::Router, path: &str, token: &str) -> (StatusCode, String) {
    let (status, bytes) = call_raw(app, Method::GET, path, Some(token), None).await;
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// Riadky CSV rozdelené podľa čiarky (testové hodnoty tu neobsahujú čiarku
/// okrem escapovaného testu, ten ide parserom).
fn rows(csv: &str) -> Vec<Vec<String>> {
    csv.lines()
        .map(|l| l.split(',').map(str::to_string).collect())
        .collect()
}

/// Nájdi riadok s daným číslom dokladu (stĺpec `Číslo`). Bez `unwrap_or`:
/// chýbajúci riadok je **hlasné** paniku s celým CSV.
fn row_with_number(csv: &str, number: &str) -> Vec<String> {
    for r in rows(csv) {
        if r.get(2).map(String::as_str) == Some(number) {
            return r;
        }
    }
    panic!("riadok s číslom {number} chýba v:\n{csv}");
}

fn invoices_url(book_id: &str) -> String {
    format!("/m/finance/books/{book_id}/export?format=invoices")
}

// --- generátorové pomôcky (čistý text bez DB) -------------------------------

/// Register mier pre generátorové testy: EUR 2 (register má JPY 0, BTC 8).
fn scales() -> BTreeMap<String, usize> {
    BTreeMap::from([("EUR".to_string(), 2usize)])
}

fn settings() -> InvoiceExportSettings {
    InvoiceExportSettings {
        currency_scales: scales(),
        ..Default::default()
    }
}

fn gen_inv(
    source_id: i64,
    kind: &str,
    number: &str,
    counterparty: &str,
    currency: &str,
    amount_minor: i64,
    paid_minor: i64,
) -> ExportInvoice {
    ExportInvoice {
        source_id,
        year: 2026,
        month: 1,
        day: 5,
        kind: kind.to_string(),
        number: number.to_string(),
        counterparty: counterparty.to_string(),
        currency: currency.to_string(),
        tax_minor: None,
        amount_minor,
        paid_minor,
    }
}

/// Rozparsovaný výstup parserom WI 222 — export musí byť čitateľný tým
/// istým kódom, ktorým ho bude čítať import.
fn cells_of(csv: &str, delimiter: char) -> Vec<Vec<String>> {
    let cs = CsvSettings {
        delimiter: Some(delimiter),
        ..CsvSettings::default()
    };
    let (parsed, _detected) =
        parse_csv(csv.as_bytes(), &cs).expect("export musí prečítať parser WI 222");
    parsed.into_iter().map(|r| r.cells).collect()
}

// ---------------------------------------------------------------------------
// 1) skutočná úhrada v exporte (cez REST write path)
// ---------------------------------------------------------------------------

/// Karta: faktúra **100000**, jedna živá noha **60000** → export ukáže
/// uhradené 60000 a zostatok 40000 (EUR miera 2 → `600.00` / `400.00`).
/// Noha vzniká `POST …/payment-links` — nie SQL.
#[tokio::test]
async fn wi282_export_ukazuje_skutocnu_uhradu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = book(&app, &shared, "wi282-paid").await;
    let acct = make_account(&app, &owner, &book_id, "banka").await;
    let payee = make_payee(&app, &owner, &book_id, "ACME s.r.o.").await;
    let inv = make_invoice(&app, &owner, &book_id, &payee, "FA-PAID", 100_000).await;
    let tx = make_income_tx(&app, &owner, &book_id, &acct, "600.00").await;

    let (status, resp) = create_link(&app, &owner, &book_id, &tx, &inv, 60_000, "EUR").await;
    assert_eq!(status, StatusCode::CREATED, "noha cez write path: {resp}");

    // export je čítacia cesta: počítadlá pred aj po (WI 271 (e))
    let before = q_i64(&shared, "SELECT COUNT(*) FROM fin_applied_op", &[]);
    let (status, csv) = export_csv_text(&app, &invoices_url(&book_id), &owner).await;
    assert_eq!(status, StatusCode::OK, "export faktúr: {csv}");
    let after = q_i64(&shared, "SELECT COUNT(*) FROM fin_applied_op", &[]);
    assert_eq!(before, after, "export nič nenapísal do úložne");

    let row = row_with_number(&csv, "FA-PAID");
    assert_eq!(row.len(), HEADERS.len(), "deväť buniek, vždy");
    assert_eq!(row[6], "1000.00", "Suma = hrubá suma (WI 271)");
    assert_eq!(row[7], "600.00", "Uhradené = živá noha 60000 minor units");
    assert_eq!(row[8], "400.00", "Zostatok = Suma − Uhradené (i128, D-35)");
    assert_eq!(
        csv.lines().nth(1).expect("riadok"),
        "2026-01-05,Issued,FA-PAID,ACME s.r.o.,EUR,,1000.00,600.00,400.00",
        "byte-exact riadok exportu"
    );
}

// ---------------------------------------------------------------------------
// 2) headline: plne uhradená ≠ nezaplatená
// ---------------------------------------------------------------------------

/// Dve faktúry tej istej sumy: jedna **plne uhradená**, druhá **bez nohy**.
/// Účtovník ich musí v exporte rozlíšiť — v tom je celá medzera F20.5
/// (WI 281 ukázal, že bez tohto sa uhradená faktúra hlási ako dlh).
#[tokio::test]
async fn wi282_uplne_uhradena_faktura_lisi_sa_od_nezaplatenej() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = book(&app, &shared, "wi282-headline").await;
    let acct = make_account(&app, &owner, &book_id, "banka").await;
    let payee = make_payee(&app, &owner, &book_id, "ACME").await;
    let paid = make_invoice(&app, &owner, &book_id, &payee, "FA-FULL", 100_000).await;
    let _open = make_invoice(&app, &owner, &book_id, &payee, "FA-OPEN", 100_000).await;
    let tx = make_income_tx(&app, &owner, &book_id, &acct, "1000.00").await;

    let (status, resp) = create_link(&app, &owner, &book_id, &tx, &paid, 100_000, "EUR").await;
    assert_eq!(status, StatusCode::CREATED, "plná úhrada: {resp}");

    let (status, csv) = export_csv_text(&app, &invoices_url(&book_id), &owner).await;
    assert_eq!(status, StatusCode::OK, "export: {csv}");

    let full = row_with_number(&csv, "FA-FULL");
    let unpaid = row_with_number(&csv, "FA-OPEN");
    assert_eq!(full[6], unpaid[6], "Suma je u oboch rovnaká — doklady líšia úhrady");
    assert_eq!(full[7], "1000.00", "uhradená: Uhradené = celá suma");
    assert_eq!(full[8], "0.00", "uhradená: Zostatok 0.00");
    assert_eq!(unpaid[7], "0.00", "nezaplatená: Uhradené 0.00 je FAKT, nie absencia");
    assert_eq!(unpaid[8], "1000.00", "nezaplatená: Zostatok = celá suma");
    assert_ne!(full[7], unpaid[7], "riadky sú v stĺpci Uhradené rozlíšiteľné");
    assert_ne!(full[8], unpaid[8], "riadky sú v stĺpci Zostatok rozlíšiteľné");
}

// ---------------------------------------------------------------------------
// 3) unlink: noha sa nepočíta (D-09)
// ---------------------------------------------------------------------------

/// Po unlinku má `trashed_on` **všetky** riadky `link_id` naraz (D-09) —
/// export sa vracia k `Uhradené 0.00`. Riadok v tabuli **zostáva**
/// (žiadny hard DELETE), len nie je živý.
#[tokio::test]
async fn wi282_unlinked_leg_sa_nepocita() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = book(&app, &shared, "wi282-unlink").await;
    let acct = make_account(&app, &owner, &book_id, "banka").await;
    let payee = make_payee(&app, &owner, &book_id, "ACME").await;
    let inv = make_invoice(&app, &owner, &book_id, &payee, "FA-UNLINK", 100_000).await;
    let tx = make_income_tx(&app, &owner, &book_id, &acct, "1000.00").await;

    let (status, resp) = create_link(&app, &owner, &book_id, &tx, &inv, 100_000, "EUR").await;
    assert_eq!(status, StatusCode::CREATED, "noha: {resp}");
    let link_id = resp["payment_link"]["link_id"]
        .as_str()
        .expect("link_id")
        .to_string();

    let (_s, csv) = export_csv_text(&app, &invoices_url(&book_id), &owner).await;
    assert_eq!(row_with_number(&csv, "FA-UNLINK")[7], "1000.00", "pred unlinkom");

    let (status, resp) = unlink(&app, &owner, &book_id, &link_id).await;
    assert_eq!(status, StatusCode::OK, "unlink: {resp}");

    // D-09: riadok zostáva, len nie je živý
    let total = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_payment_link WHERE book_id = ?1",
        &[&book_id],
    );
    let live = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_payment_link WHERE book_id = ?1 AND trashed_on IS NULL",
        &[&book_id],
    );
    assert_eq!(total, 1, "unlink nie je hard DELETE (D-36)");
    assert_eq!(live, 0, "po unlinku nie sú živé nohy");

    let (_s, csv) = export_csv_text(&app, &invoices_url(&book_id), &owner).await;
    let row = row_with_number(&csv, "FA-UNLINK");
    assert_eq!(row[7], "0.00", "unlinkovaná noha sa nepočíta");
    assert_eq!(row[8], "1000.00", "zostatok je opäť celá suma");
}

// ---------------------------------------------------------------------------
// 4) jedna platba, dve faktúry: každý riadok len svoju nohu
// ---------------------------------------------------------------------------

/// Trojsĺpcový PK `(book_id, tx_id, invoice_id)` (#3365): jedna platba
/// viaže dve faktúry. Export MUSÍ pripočítať kaorej faktúre len jej nohu —
/// keby sa sčítaval cez `tx_id`, obe riadky by niesli 1000.00.
#[tokio::test]
async fn wi282_jedna_platba_na_viacer_faktur_per_faktura() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner) = book(&app, &shared, "wi282-split").await;
    let acct = make_account(&app, &owner, &book_id, "banka").await;
    let payee = make_payee(&app, &owner, &book_id, "ACME").await;
    let inv_a = make_invoice(&app, &owner, &book_id, &payee, "FA-A", 40_000).await;
    let inv_b = make_invoice(&app, &owner, &book_id, &payee, "FA-B", 60_000).await;
    let tx = make_income_tx(&app, &owner, &book_id, &acct, "1000.00").await;

    let (status, resp) = create_link(&app, &owner, &book_id, &tx, &inv_a, 40_000, "EUR").await;
    assert_eq!(status, StatusCode::CREATED, "noha A: {resp}");
    let (status, resp) = create_link(&app, &owner, &book_id, &tx, &inv_b, 60_000, "EUR").await;
    assert_eq!(status, StatusCode::CREATED, "noha B tej istej platby: {resp}");

    let (_s, csv) = export_csv_text(&app, &invoices_url(&book_id), &owner).await;
    let a = row_with_number(&csv, "FA-A");
    let b = row_with_number(&csv, "FA-B");
    assert_eq!(a[7], "400.00", "FA-A počíta len svoju nohu 40000");
    assert_eq!(a[8], "0.00", "FA-A je z jej pohľadu uhradená");
    assert_eq!(b[7], "600.00", "FA-B počíta len svoju nohu 60000");
    assert_eq!(b[8], "0.00", "FA-B je z jej pohľadu uhradená");
    assert_ne!(a[7], b[7], "sčítanie je per faktúra, nie per platba");
}

// ---------------------------------------------------------------------------
// 5) D-75: neznáma miera = surové minor units + varovanie
// ---------------------------------------------------------------------------

/// Generátorová rovina (varovanie je súčasťou reportu): mena `XAU` nie je
/// v registri → všetky tri peňažné stĺpce idú v **surových minor units**
/// (mierka 0) a report nesie `invoice_export_currency_unknown`. Miera sa
/// **nedomýšľa na 2** — vo WI 282 to platí aj pre `Uhradené`/`Zostatok`.
#[test]
fn wi282_neznama_miera_pise_surove_minor_units() {
    let xau = gen_inv(1, "issued", "ZL-1", "Zlaták", "XAU", 12_345, 777);
    let report = export_invoices(&[xau], &InvoiceExportSettings::default())
        .expect("bez registra sa exportuje");
    let cells = cells_of(&report.csv, ',');
    assert_eq!(cells[1][6], "12345", "Suma: surové minor units (mierka 0)");
    assert_eq!(cells[1][7], "777", "Uhradené: surové minor units, tá istá miera");
    assert_eq!(cells[1][8], "11568", "Zostatok: 12345 − 777 v i128, surovo");
    assert_ne!(
        cells[1][6], "123.45",
        "mierka sa **nedomýšľa na 2** (D-75) — ani pri Suma"
    );
    assert_ne!(cells[1][7], "7.77", "D-75 platí aj pre Uhradené");
    assert_ne!(cells[1][8], "115.68", "D-75 platí aj pre Zostatok");
    let warning = match report
        .warnings
        .iter()
        .find(|w| w.starts_with(WARN_CURRENCY_UNKNOWN))
    {
        Some(w) => w.clone(),
        None => panic!("varovanie chýba: {:?}", report.warnings),
    };
    assert!(warning.contains("XAU"), "varovanie menuje menu: {warning}");
    assert_eq!(report.rows_written, 1, "doklad sa neodstráni, len varuje");
    assert!(report.errors.is_empty(), "{:?}", report.errors);
}

// ---------------------------------------------------------------------------
// 6) strojové tokeny sa neprekladajú
// ---------------------------------------------------------------------------

/// `Druh` je uzavretá dvojica `Issued`/`Received` (WI 271) a peňažné
/// stĺpce sú len cifry a oddelovače — export je čitateľný bez ohľadu na
/// jazyk hlavičky. Hlavička sama je kontrakt: slovenské kľúče, WI 282
/// aditívne `Uhradené`/`Zostatok` na konci.
#[test]
fn wi282_strojove_tokeny_sa_neprekladaju() {
    let rows = [
        gen_inv(1, "issued", "A", "ACME", "EUR", 10_000, 4_000),
        gen_inv(2, "received", "B", "ACME", "EUR", 10_000, 0),
    ];
    let report = export_invoices(&rows, &settings()).expect("export prejde");
    let cells = cells_of(&report.csv, ',');
    assert_eq!(cells[1][1], KIND_ISSUED);
    assert_eq!(cells[2][1], KIND_RECEIVED);
    assert_eq!(KIND_ISSUED, "Issued", "token je strojový, nie preklad");
    assert_eq!(KIND_RECEIVED, "Received");
    assert_eq!(
        report.csv.lines().next().expect("hlavička"),
        "Dátum,Druh,Číslo,Protistrana,Mena,Daň,Suma,Uhradené,Zostatok",
        "hlavička je byte-pin kontraktu (9 stĺpcov, WI 282 aditívne)"
    );
    // hodnoty sa neprekladajú — slovenské sú len kľúče hlavičky
    // (`Uhradené`/`Zostatok` sú kontrakt, nie preložený token)
    for line in report.csv.lines() {
        for slovensky in ["Vydaná", "Prijatá", "Príjem", "Výdaj"] {
            assert!(
                !line.contains(slovensky),
                "strojová hodnota sa neprekladá: {line}"
            );
        }
    }
    // peňažné bunky (Suma/Uhradené/Zostatok) sú ASCII cifry + oddelovače
    for row in &cells[1..] {
        for idx in [6usize, 7, 8] {
            assert!(
                row[idx]
                    .chars()
                    .all(|c| c.is_ascii_digit() || c == '.' || c == '-'),
                "peňažná bunka je strojová: {}",
                row[idx]
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 7) žiadna migrácia, žiadny bump — LOWER BOUNDS identické pred aj po
// ---------------------------------------------------------------------------

/// `fin_payment_link` existuje od V20 (merge `b3f4c2848`) — WI 282 je
/// **čítacia** zmena: žiadna migrácia, žiadny bump `FIN_SCHEMA_VERSION`
/// (20), `FIN_PROJECTION_VERSION` (15), žiadna nová položka v `OP_TYPES`
/// (47). Piny sú LOWER BOUNDS (karta): aditívna budúca karta ich nesmie
/// rozbiť, ale pokles alebo diera v rebríku áno.
#[tokio::test]
async fn wi282_ziadna_nova_migracia_a_ziadny_bump() {
    // konštantné tvrdenia patrí do `const` bloku — kompilátor, nie runtime
    const _: () = assert!(
        finance::FIN_SCHEMA_VERSION >= 20,
        "WI 282 nepridáva migráciu: `fin_payment_link` je od V20"
    );
    const _: () = assert!(
        finance::FIN_PROJECTION_VERSION >= 15,
        "WI 282 nemení definíciu súčtu projekcie: read-only rez"
    );

    // generátor ani ruta nesmú obsahovať ďalšiu migráciu
    const GEN: &str = include_str!("../src/modules/finance_invoice_export.rs");
    const ROUTE: &str = include_str!("../src/modules/finance_book_export.rs");
    assert!(
        !GEN.contains("const MIGRATION_V"),
        "generátor nesmie definovať migráciu (WI 282 je read-only)"
    );
    assert!(
        !ROUTE.contains("const MIGRATION_V"),
        "ruta nesmie definovať migráciu (WI 282 je read-only)"
    );

    // rebrík presne 1..=FIN_SCHEMA_VERSION bez dier (D-62)
    let versions: Vec<i64> = finance::FINANCE.migrations().iter().map(|m| m.version).collect();
    let expected: Vec<i64> = (1..=finance::FIN_SCHEMA_VERSION).collect();
    assert_eq!(
        versions, expected,
        "ladder musí byť súvislý 1..={} bez dier (D-62)",
        finance::FIN_SCHEMA_VERSION
    );

    // `OP_TYPES` je súkromné — meriame ho cez chybovú správu `parse_op`
    // (jediný zdroj pravdy). WI 282 nepridáva op typ: lower bound 47.
    let err = finance::parse_op(
        r#"{"op_id":"11111111-1111-4111-8111-111111111111","type":"__wi282_neznamy__","book_id":"11111111-1111-4111-8111-111111111111","ts":1,"by":"aa","data":{}}"#,
    )
    .map(|_| String::new())
    .unwrap_err()
    .reason;
    let listed = match err.split_once(" (len ") {
        Some((_, rest)) => rest,
        None => panic!("správa má zoznam typov: {err}"),
    };
    let listed = match listed.strip_suffix(')') {
        Some(t) => t,
        None => panic!("zoznam končí zátvorkou: {listed}"),
    };
    let types: Vec<&str> = listed.split(", ").collect();
    assert!(
        types.len() >= 47,
        "OP_TYPES má lower bound 47 (nameraná hodnota pred WI 282), prišlo {}",
        types.len()
    );
    for t in ["payment_link_create", "payment_link_unlink"] {
        assert!(types.contains(&t), "{t} musí byť v OP_TYPES (V20, WI 276)");
    }
    assert!(
        !types.iter().any(|t| t.contains("export") || t.contains("invoice_export")),
        "WI 282 je čítacia zmena — žiadny nový op typ: {types:?}"
    );
}

// ---------------------------------------------------------------------------
// 8) riadkovanie a escaping cez ZDIEĽANÝ escaper
// ---------------------------------------------------------------------------

/// Protistrana s čiarkou **a** uvozovkou musí prejsť zdieľaným escaperom
/// (`push_row`/`write_escaped` z `finance_csv_export`, WI 271) — byte-exact
/// a spätne čitateľné parserom WI 222. Zoradenie je `(date, source_id)`.
#[test]
fn wi282_riadkovanie_a_escaping_sedi() {
    let tricky = gen_inv(1, "issued", "FA-1", "Acme, Inc. \"X\"", "EUR", 100_000, 60_000);
    let report = export_invoices(&[tricky], &settings()).expect("export prejde");
    assert_eq!(
        report.csv.lines().nth(1).expect("riadok"),
        "2026-01-05,Issued,FA-1,\"Acme, Inc. \"\"X\"\"\",EUR,,1000.00,600.00,400.00",
        "byte-exact: čiarka v bunke → úvodzovky, vnútorná \" zdvojnásobená"
    );
    let cells = cells_of(&report.csv, ',');
    assert_eq!(cells.len(), 2, "escapovaná bunkka neroztrhla riadok");
    assert_eq!(cells[1][3], "Acme, Inc. \"X\"", "parser WI 222 vrátil pôvodnú hodnotu");
    assert_eq!(cells[1][7], "600.00");
    assert_eq!(cells[1][8], "400.00");

    // zoradenie: dátum rozhoduje, pri rovnakom dátume source_id
    let rows = [
        gen_inv(3, "issued", "C", "ACME", "EUR", 100, 0),
        gen_inv(1, "issued", "A", "ACME", "EUR", 100, 0),
        gen_inv(2, "issued", "B", "ACME", "EUR", 100, 0),
    ];
    let report = export_invoices(&rows, &settings()).expect("export prejde");
    let cells = cells_of(&report.csv, ',');
    assert_eq!(
        cells[1..]
            .iter()
            .map(|r| r[2].as_str())
            .collect::<Vec<_>>(),
        ["A", "B", "C"],
        "zoradenie (date, source_id) — vstup bol 3, 1, 2"
    );
}

// ---------------------------------------------------------------------------
// 9) hlasná obrana: Zostatok mimo i64 = menovitá chyba riadka (D-35)
// ---------------------------------------------------------------------------

/// `amount_minor = i64::MIN` a `paid_minor = i64::MAX`: rozdiel sa do i64
/// nezmestí. Generátor **nesmie** sekať potichu — riadok padá na
/// `invoice_export_remaining_overflow` a export pokračuje. Cez bránu
/// nedosiahnuteľné (nohy viazané ≤ suma), obrana priamej zapisovacej
/// cesty do projekcie.
#[test]
fn wi282_preteceni_zostatku_hlasny_riadok_nezapise() {
    let bad = gen_inv(1, "issued", "MIN", "ACME", "EUR", i64::MIN, i64::MAX);
    let ok = gen_inv(2, "issued", "OK", "ACME", "EUR", 100, 0);
    let report = export_invoices(&[bad, ok], &settings()).expect("nastavenia sú platné");
    assert_eq!(report.errors.len(), 1, "{:?}", report.errors);
    assert_eq!(report.errors[0].code, ERR_REMAINING_OVERFLOW);
    assert_eq!(report.errors[0].source_id, 1);
    assert_eq!(report.rows_written, 1, "riadok mimo i64 sa nezapíše, export pokračuje");
    let cells = cells_of(&report.csv, ',');
    assert_eq!(cells.len(), 2, "odmietnutý doklad v súbore nie je");
    assert!(!report.csv.contains("MIN"));
}
