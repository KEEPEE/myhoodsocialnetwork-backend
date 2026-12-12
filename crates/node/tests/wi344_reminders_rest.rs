#![cfg(feature = "module-finance")]
//! **WI 344 (F20.7 G2b, D-178):** REST vstupeň upomienok —
//! `POST /m/finance/books/{b}/reminders/run` (beh pre referenčný deň) a
//! `GET /m/finance/books/{b}/reminders` (zoznam pre FE schránku).
//!
//! # Čo karta pýta a kde to meria
//! - **referenčný deň v tele, nie `now()` v doméne** → `wi344_run_druhy_deň…`
//!   (druhý beh o deň neskôr vytvorí druhý riadok, lebo deň prišiel z tela);
//! - **dva behy v ten istý deň** → `wi344_dva_behy_v_ten_isty_den…`
//!   (druhý report povie „už existuje", v tabuli je stále jeden riadok);
//! - **čiastočné zlyhanie, jedna zlá faktúra nezruší ostatné, HTTP 200** →
//!   `wi344_ciastocne_zlyhanie…` (jadro testu je presne táto veta);
//! - **práva: manažér knihy** → `wi344_prava…` (nečlen 404 `book_not_found`,
//!   accountant/member/reader 403 `not_manager` — ten istý kód ako WS brána,
//!   D-37; čítanie smie aj Čitateľ);
//! - **suma zostatku i64 minor ako reťazec (D-68), žiadne e-maily/adresy** →
//!   `wi344_run_report_tvar_obalky…` (`.is_string()`, žiadny kľúč s adresou);
//! - **HTTP 200 pri chýbe jednej faktúry** a **žiadny `fin.op`/zápis do logu
//!   operácií (D-178)** → `wi344_run_nezapise_operaciu…`.
//!
//! # Prečo je čiastočné zlyhanie dosiahnuteľné vôbec
//! `record_one` (kroky 3–5 nad jednou faktúrou) zlyhá na `<kod>: …` vety.
//! Cesta, ktorú viem vytvoriť deterministicky bez mockovania: riadok v
//! `fin_reminder_log` má `generated_on` ako TEXT a `reminder_due` ho parsuje
//! — **pokazená hodnota v jednom riadku** teda zavolá
//! `reminder_date_invalid` pre **jednu** faktúru. Neukazujeme tak chybu v
//! produkčnom kóde; ukazujeme, že `run_for_day` zbiera chybu vedľa výsledkov
//! a **neprepíše** zvyšok knihy. Bez guardu by tá istá veta zrušila celý beh
//! (vrátila by Err) — to meria druhá polovica toho istého testu.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance::error_envelope;
use node::modules::finance::reminder_log;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (vzor `wi337_plan_write_rest.rs` / `finance_wi274_reminders.rs`)

fn store() -> SharedStore {
    Arc::new(Mutex::new(node::store::Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi344-media")),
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
    s.put_session(&node::auth::hash_session_token(&token), &acc.id, now(), 3600)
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
            Err(e) => {
                let text = String::from_utf8_lossy(&bytes).to_string();
                panic!("nie JSON pre {method} {path} (status {status}): {e} :: {text}");
            }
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

/// `(book_id, owner_token)` — Vlastník knihy. `template: empty`: faktúra
/// nepotrebuje účet (je to doklad, nie pohyb peňazí).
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

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap();
    match s.read_conn().query_row(sql, p, |r| r.get(0)) {
        Ok(v) => v,
        Err(e) => panic!("dotaz {sql}: {e}"),
    }
}

/// **Priamy zápis** do `fin_setting` — skrátená cesta testu, nie produkčná
/// write-cesta (tou je od WI 278 operácia `book_setting_set`). Tento súbor
/// **nevolá** `rebuild_projection`; keby volal, hodnota mimo logu by po
/// wipeu zmizla (WI 372, rozhodnutie riaditeľa #5799) a test by musel písať
/// cez operáciu.
fn set_setting(shared: &SharedStore, book_id: &str, key: &str, value: &str) {
    let mut s = shared.lock().unwrap();
    s.module_conn()
        .execute(
            "INSERT INTO fin_setting (book_id, key, value) VALUES (?1, ?2, ?3) \
             ON CONFLICT(book_id, key) DO UPDATE SET value = excluded.value",
            rusqlite::params![book_id, key, value],
        )
        .unwrap();
}

/// Priamy zásah do `fin_reminder_log` — **len** pre deterministickú poruchu
/// jedného riadku (test čiastočného zlyhania). Produkčná cesta k tomuto
/// zápisu neexistuje: G2b píše `generated_on` z overeného ISO dňa.
fn poison_log_row(shared: &SharedStore, book_id: &str, invoice_id: &str, value: &str) {
    let mut s = shared.lock().unwrap();
    let n = s
        .module_conn()
        .execute(
            "UPDATE fin_reminder_log SET generated_on = ?3 \
             WHERE book_id = ?1 AND invoice_id = ?2",
            rusqlite::params![book_id, invoice_id, value],
        )
        .unwrap();
    assert_eq!(n, 1, "jadro testu sa nenašiel jeden riadok upomienky");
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
    assert_eq!(status, StatusCode::CREATED, "prijemca {name}: {body}");
    body["payee_id"].as_str().unwrap().to_string()
}

/// `issued` faktúra s invariantným súčtom (M1 #3237):
/// `101000 (položky) + 20000 (tax) == 121000 (amount_minor)`.
fn invoice_body(number: &str, date: &str, due: &str, cp: &str) -> Value {
    json!({
        "kind": "issued",
        "number": number,
        "date": date,
        "due_date": due,
        "counterparty_id": cp,
        "amount_minor": 121_000,
        "currency": "EUR",
        "tax_minor": 20_000,
        "note": "wi344",
        "items": [
            {"seq": 1, "description": "Sluzba 2h", "qty_x1000": 2_000, "unit_price_minor": 50_000},
            {"seq": 2, "description": "Naklady", "qty_x1000": 1_000, "unit_price_minor": 1_000},
        ],
    })
}

async fn make_invoice(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    number: &str,
    due: &str,
    cp: &str,
) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/invoices"),
        Some(token),
        Some(invoice_body(number, "2026-01-10", due, cp)),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "faktúra {number}: {resp}");
    resp["invoice_id"].as_str().unwrap().to_string()
}

fn run_url(book_id: &str) -> String {
    format!("/m/finance/books/{book_id}/reminders/run")
}
fn list_url(book_id: &str) -> String {
    format!("/m/finance/books/{book_id}/reminders")
}

/// Kniha + jedna preplatená faktúra s lehotou pred referenčným dňom.
/// `(book_id, token, invoice_id)`.
async fn book_with_overdue(
    app: &axum::Router,
    shared: &SharedStore,
    name: &str,
    number: &str,
    due: &str,
) -> (String, String, String) {
    let (book_id, token) = book(app, shared, name).await;
    let cp = make_payee(app, &token, &book_id, &format!("odberatel-{name}")).await;
    let invoice_id = make_invoice(app, &token, &book_id, number, due, &cp).await;
    (book_id, token, invoice_id)
}

// --- kontraktové fixtúry (D-127; karta: „kontrakčné fixtúry testom“) -------

/// `contracts/finance/` je zdroj pravdy (D-69/D-123); FE kópiu synchronizuje
/// bot až **po** merge (D-151), preto sa tu nič neprepisuje nasilu.
fn contracts_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/finance")
}

fn write_or_compare(name: &str, got: &Value) {
    let path = contracts_dir().join(name);
    let want = serde_json::to_string_pretty(got).expect("pretty json") + "\n";
    if std::env::var("UPDATE_CONTRACTS").is_ok() {
        std::fs::write(&path, &want).expect("zapis fixture");
        return;
    }
    let old = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("chýba kontraktový fixture {} — UPDATE_CONTRACTS=1", path.display()));
    assert_eq!(old, want, "kontrakt {} sa líši od fixtureu (D-69)", name);
}

// --- 1) beh vytvorí riadok a report sedí so skutočnosťou --------------------

#[tokio::test]
async fn wi344_run_vytvori_riadok_a_report_sedí() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, invoice_id) =
        book_with_overdue(&app, &shared, "wi344-run", "FA-344-1", "2026-02-10").await;

    let (status, resp) = call(
        &app,
        Method::POST,
        &run_url(&book_id),
        Some(&token),
        Some(json!({"reference": "2026-03-20"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "beh: {resp}");
    assert_eq!(resp["reference"], json!("2026-03-20"), "{resp}");
    assert_eq!(resp["channel"], json!(reminder_log::CHANNEL_INBOX), "{resp}");
    assert_eq!(resp["errors"], json!([]), "bez chýb: {resp}");
    assert_eq!(resp["already_present"], json!([]), "prvý beh: {resp}");

    let gen = resp["generated"].as_array().unwrap();
    assert_eq!(gen.len(), 1, "jedna pohľadávka nad prahom: {resp}");
    let g = &gen[0];
    assert_eq!(g["invoice_id"], json!(invoice_id), "{g}");
    assert_eq!(g["number"], json!("FA-344-1"), "{g}");
    assert_eq!(g["generated_on"], json!("2026-03-20"), "{g}");
    assert_eq!(g["currency"], json!("EUR"), "{g}");
    // D-68: suma je reťazec minor units, NIE JSON číslo (D-35).
    assert!(
        g["remaining_minor"].is_string(),
        "suma musí byť reťazec, nie JSON číslo: {g}"
    );
    assert_eq!(g["remaining_minor"], json!("121000"), "{g}");
    let hash = g["message_hash"].as_str().unwrap_or_default();
    assert_eq!(hash.len(), 64, "blake3 hex 64 znakov: {g}");
    assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()), "{g}");

    // Riadok naozaj vznikol a `sent_on` je NULL (odosielanie neexistuje).
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_reminder_log WHERE book_id = ?1 AND invoice_id = ?2",
            &[&book_id.as_str(), &invoice_id.as_str()]
        ),
        1,
        "riadok v fin_reminder_log"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_reminder_log WHERE book_id = ?1 AND sent_on IS NOT NULL",
            &[&book_id.as_str()]
        ),
        0,
        "sent_on zostáva NULL (G2a, voľba (b))"
    );
}

// --- 2) dva behy v ten istý deň -------------------------------------------

#[tokio::test]
async fn wi344_dva_behy_v_ten_isty_den_druhy_len_nahlasi_existujuci() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, invoice_id) =
        book_with_overdue(&app, &shared, "wi344-twoways", "FA-344-2", "2026-02-10").await;

    let body = json!({"reference": "2026-03-20"});
    let (s1, r1) = call(
        &app,
        Method::POST,
        &run_url(&book_id),
        Some(&token),
        Some(body.clone()),
    )
    .await;
    assert_eq!(s1, StatusCode::OK, "prvý beh: {r1}");
    assert_eq!(r1["generated"].as_array().unwrap().len(), 1, "{r1}");

    let (s2, r2) = call(&app, Method::POST, &run_url(&book_id), Some(&token), Some(body)).await;
    assert_eq!(s2, StatusCode::OK, "druhý beh: {r2}");
    assert_eq!(r2["generated"], json!([]), "druhý beh nič nevytvoril: {r2}");
    let already = r2["already_present"].as_array().unwrap();
    assert_eq!(already.len(), 1, "druhý beh povie „už existuje“: {r2}");
    assert_eq!(already[0]["invoice_id"], json!(invoice_id), "{already:?}");
    assert_eq!(
        already[0]["message_hash"],
        r1["generated"][0]["message_hash"],
        "rovnaký text = rovnaký odtlačok (determinizmus, D-35)"
    );

    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_reminder_log WHERE book_id = ?1",
            &[&book_id.as_str()]
        ),
        1,
        "riadok je stále práve jeden"
    );
}

// --- 3) referenčný deň je parameter: o interval neskôr príde druhý riadok --

#[tokio::test]
async fn wi344_run_druhy_den_po_intervali_vytvori_druhy_riadok() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _inv) =
        book_with_overdue(&app, &shared, "wi344-interval", "FA-344-3", "2026-02-10").await;
    set_setting(&shared, &book_id, "reminder.repeat_days", "3");

    // 20. 3. — prvá upomienka
    let (s, r) = call(
        &app,
        Method::POST,
        &run_url(&book_id),
        Some(&token),
        Some(json!({"reference": "2026-03-20"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["generated"].as_array().unwrap().len(), 1, "{r}");

    // 22. 3. — ubehli len 2 dni z intervalu 3: žiadny riadok, žiadna chyba
    let (s, r) = call(
        &app,
        Method::POST,
        &run_url(&book_id),
        Some(&token),
        Some(json!({"reference": "2026-03-22"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["generated"], json!([]), "interval ešte neprebehol: {r}");
    assert_eq!(r["already_present"], json!([]), "nie je to dnešný deň: {r}");
    assert_eq!(r["errors"], json!([]), "{r}");

    // 23. 3. — interval uplynul: deň prišiel z TELA, nie z hodín
    let (s, r) = call(
        &app,
        Method::POST,
        &run_url(&book_id),
        Some(&token),
        Some(json!({"reference": "2026-03-23"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["generated"].as_array().unwrap().len(), 1, "{r}");
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_reminder_log WHERE book_id = ?1",
            &[&book_id.as_str()]
        ),
        2,
        "dva dni = dva riadky"
    );
}

// --- 4) čiastočné zlyhanie: jedna zlá faktúra nezruší ostatné --------------

#[tokio::test]
async fn wi344_ciastocne_zlyhanie_jedna_faktura_nezrusi_ostatne() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, invoice_a) =
        book_with_overdue(&app, &shared, "wi344-part", "FA-344-A", "2026-02-10").await;
    let cp = make_payee(&app, &token, &book_id, "odberatel-B").await;
    let invoice_b = make_invoice(&app, &token, &book_id, "FA-344-B", "2026-02-12", &cp).await;

    // prvý beh zapíše obe
    let (s, r) = call(
        &app,
        Method::POST,
        &run_url(&book_id),
        Some(&token),
        Some(json!({"reference": "2026-03-20"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["generated"].as_array().unwrap().len(), 2, "both: {r}");

    // poruchový riadok: `generated_on` nie je ISO deň → `reminder_due`
    // odpovie `reminder_date_invalid` pre FAKTÚRU A.
    set_setting(&shared, &book_id, "reminder.repeat_days", "7");
    poison_log_row(&shared, &book_id, &invoice_a, "neskor");

    let (s, r) = call(
        &app,
        Method::POST,
        &run_url(&book_id),
        Some(&token),
        Some(json!({"reference": "2026-03-27"})),
    )
    .await;
    // **Karta: HTTP 200**, nie 500 — časť knihy sa spracovala.
    assert_eq!(s, StatusCode::OK, "čiastočné zlyhanie je 200: {r}");
    let errors = r["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1, "chyba práve jednej faktúry: {r}");
    assert_eq!(errors[0]["invoice_id"], json!(invoice_a), "{errors:?}");
    assert_eq!(errors[0]["number"], json!("FA-344-A"), "{errors:?}");
    assert!(
        errors[0]["error"]
            .as_str()
            .unwrap_or_default()
            .contains("reminder_date_invalid"),
        "chyba je menovitá, nie surová veta: {errors:?}"
    );
    // **Ostatné faktúry spracované zostali** — to je jadro akceptačného kritéria.
    let gen = r["generated"].as_array().unwrap();
    assert_eq!(gen.len(), 1, "B dostala upomienku: {r}");
    assert_eq!(gen[0]["invoice_id"], json!(invoice_b), "{gen:?}");
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_reminder_log WHERE book_id = ?1 AND invoice_id = ?2",
            &[&book_id.as_str(), &invoice_b.as_str()]
        ),
        2,
        "riadok B za druhý deň vznikol"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_reminder_log WHERE book_id = ?1 AND invoice_id = ?2",
            &[&book_id.as_str(), &invoice_a.as_str()]
        ),
        1,
        "poruchová A nedostala druhý riadok"
    );
}

// --- 5) práva: nečlen 404, accountant/member/reader 403 not_manager --------

#[tokio::test]
async fn wi344_prava_neclen_404_a_rola_bez_prava_403_not_manager() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner_token, _inv) =
        book_with_overdue(&app, &shared, "wi344-rights", "FA-344-R", "2026-02-10").await;

    // nečlen: 404 `book_not_found` (D-36, existencia knihy sa neprezrádza)
    let (_n_id, n_token) = make_session(&shared, "wi344-cudzinec", &[&seed_for("cudzinec")]);
    let (s, e) = call(
        &app,
        Method::POST,
        &run_url(&book_id),
        Some(&n_token),
        Some(json!({"reference": "2026-03-20"})),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND, "nečlen run: {e}");
    assert_eq!(e["code"], json!("book_not_found"), "{e}");
    let (s, e) = call(&app, Method::GET, &list_url(&book_id), Some(&n_token), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "nečlen list: {e}");
    assert_eq!(e["code"], json!("book_not_found"), "{e}");
    write_or_compare("error_reminders_book_not_found_read.json", &e);

    // accountant/member/reader: 403 `not_manager` — ten istý kód ako WS brána
    for role in ["accountant", "member", "reader"] {
        let account = format!("wi344-{role}");
        let (_id, tok) = make_session(&shared, &account, &[&seed_for(&account)]);
        let (s, resp) = call(
            &app,
            Method::POST,
            &format!("/m/finance/books/{book_id}/members"),
            Some(&owner_token),
            Some(json!({"account": account, "role": role})),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "member add {role}: {resp}");

        let (s, e) = call(
            &app,
            Method::POST,
            &run_url(&book_id),
            Some(&tok),
            Some(json!({"reference": "2026-03-20"})),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{role} run: {e}");
        assert_eq!(e["code"], json!("not_manager"), "{role}: {e}");
        if role == "reader" {
            // Čitateľ je najmenšia rola — jej veta je kontrakt (D-127).
            write_or_compare("error_reminders_not_manager_write.json", &e);
        }

        // čítanie smie akákoľvek rola knihy (aj Čitateľ)
        let (s, l) = call(&app, Method::GET, &list_url(&book_id), Some(&tok), None).await;
        assert_eq!(s, StatusCode::OK, "{role} list: {l}");
    }

    // Vlastník smie spustiť
    let (s, r) = call(
        &app,
        Method::POST,
        &run_url(&book_id),
        Some(&owner_token),
        Some(json!({"reference": "2026-03-20"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "owner run: {r}");
}

// --- 6) GET zoznam pre FE schránku + keyset stránkovanie -------------------

#[tokio::test]
async fn wi344_get_list_najnovsie_prve_a_strankovanie() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, invoice_a) =
        book_with_overdue(&app, &shared, "wi344-list", "FA-344-L1", "2026-02-10").await;
    let cp = make_payee(&app, &token, &book_id, "odberatel-L2").await;
    let invoice_b = make_invoice(&app, &token, &book_id, "FA-344-L2", "2026-02-11", &cp).await;

    for day in ["2026-03-20", "2026-03-27"] {
        let (s, r) = call(
            &app,
            Method::POST,
            &run_url(&book_id),
            Some(&token),
            Some(json!({"reference": day})),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{day}: {r}");
        assert_eq!(r["generated"].as_array().unwrap().len(), 2, "{day}: {r}");
    }
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_reminder_log WHERE book_id = ?1",
            &[&book_id.as_str()]
        ),
        4,
        "2 faktúry × 2 dni"
    );

    // prvá stránka: limit 2, newest first
    let (s, l) = call(
        &app,
        Method::GET,
        &format!("{}?limit=2", list_url(&book_id)),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{l}");
    let items = l["reminders"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{l}");
    assert_eq!(l["has_more"], json!(true), "{l}");
    assert_eq!(items[0]["generated_on"], json!("2026-03-27"), "{l}");
    assert!(
        items[0]["invoice_id"].as_str() == Some(invoice_b.as_str())
            || items[1]["invoice_id"].as_str() == Some(invoice_b.as_str()),
        "riadky 27. marca: {items:?}"
    );
    for it in items {
        assert!(it["sent_on"].is_null(), "sent_on je NULL: {it}");
        assert!(it["message_hash"].as_str().unwrap().len() == 64, "{it}");
        assert!(it["number"].as_str().unwrap().starts_with("FA-344-"), "{it}");
        assert!(it["created_at"].is_i64(), "created_at je časové razítko: {it}");
    }

    // druhá stránka: FE skladá kurzor z posledného riadku (dvojica),
    // rovnako ako pri zozname transakcií — odpoveď ho nedáva menom (D-37)
    let last = &items[1];
    let (s, l2) = call(
        &app,
        Method::GET,
        &format!(
            "{}?limit=2&before_generated_on={}&before_invoice_id={}",
            list_url(&book_id),
            last["generated_on"].as_str().unwrap(),
            last["invoice_id"].as_str().unwrap()
        ),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{l2}");
    let page2 = l2["reminders"].as_array().unwrap();
    assert_eq!(page2.len(), 2, "druhá stránka: {l2}");
    assert_eq!(l2["count"], json!(2), "{l2}");
    assert_eq!(l2["limit"], json!(2), "{l2}");
    assert_eq!(page2[0]["generated_on"], json!("2026-03-20"), "{l2}");
    assert_eq!(l2["has_more"], json!(false), "žiadna ďalšia stránka: {l2}");
    // stránkovanie je disjunktné: štyri riadky, žiadny sa neopakoval
    let mut seen: Vec<String> = items
        .iter()
        .chain(page2.iter())
        .map(|it| {
            format!(
                "{}|{}",
                it["generated_on"].as_str().unwrap_or_default(),
                it["invoice_id"].as_str().unwrap_or_default()
            )
        })
        .collect();
    let total = seen.len();
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), total, "stránky sa prekrývajú: {seen:?}");

    // filter kanála
    let (s, l3) = call(
        &app,
        Method::GET,
        &format!("{}?channel=inbox", list_url(&book_id)),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{l3}");
    assert_eq!(l3["reminders"].as_array().unwrap().len(), 4, "{l3}");
    let (s, e) = call(
        &app,
        Method::GET,
        &format!("{}?channel=email", list_url(&book_id)),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");
    assert_eq!(e["code"], json!("reminder_channel_invalid"), "{e}");
    // abeceda je uzatvorená: `ledger` z testu WI 338 nie je kanál G2b
    assert!(!reminder_log::is_known_channel("ledger"));
    assert!(reminder_log::is_known_channel("inbox"));
    let _ = invoice_a;
}

// --- 7) zlé vstupy majú menovitý kód --------------------------------------

#[tokio::test]
async fn wi344_zle_vstupy_maju_menovity_kod() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _inv) =
        book_with_overdue(&app, &shared, "wi344-bad", "FA-344-B1", "2026-02-10").await;

    // referencia v budúcnosti: uzol nesmie upomínať dlh, ktorý nenastal.
    // **Pevný deň, nie `now()+1`:** odpoveď ide do kontraktovej fixtúry a
    // tá nesmie závisieť od hodín — inak by CI zčervenal zajtra.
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
    write_or_compare("error_reminders_reference_future.json", &e);

    // kalendárne neplatný deň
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

    // kanál mimo abecedy
    let (s, e) = call(
        &app,
        Method::POST,
        &run_url(&book_id),
        Some(&token),
        Some(json!({"reference": "2026-03-20", "channel": "email"})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");
    assert_eq!(e["code"], json!("reminder_channel_invalid"), "{e}");
    write_or_compare("error_reminders_channel_invalid.json", &e);

    // neznámy kľúč v tele: strojový kód (WI 149), nie plain text axumu
    let (s, e) = call(
        &app,
        Method::POST,
        &run_url(&book_id),
        Some(&token),
        Some(json!({"refernce": "2026-03-20"})),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{e}");
    assert_eq!(e["code"], json!("unknown_field"), "{e}");

    // polovičný kurzor a nečíselný limit
    let (s, e) = call(
        &app,
        Method::GET,
        &format!("{}?before_generated_on=2026-03-20", list_url(&book_id)),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");
    assert_eq!(e["code"], json!("invalid_cursor"), "{e}");
    let (s, e) = call(
        &app,
        Method::GET,
        &format!("{}?limit=abc", list_url(&book_id)),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");
    assert_eq!(e["code"], json!("invalid_limit"), "{e}");
}

// --- 8) upomienka nie je operácia (D-178) a default kanála/dňa -------------

#[tokio::test]
async fn wi344_run_nezapise_operaciu_a_default_je_inbox_dnesok() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _inv) =
        book_with_overdue(&app, &shared, "wi344-noop", "FA-344-N1", "2026-02-10").await;

    let channels_before = q_i64(&shared, "SELECT COUNT(*) FROM channels", &[]);
    let records_before = q_i64(&shared, "SELECT COUNT(*) FROM records", &[]);
    // `fin_applied_op` už naplnili `invoice_create`/`payee_create`; meriame,
    // že **beh upomienok** do neho nesiahne (D-178: riadený zápis mimo operácií).
    let ops_before = q_i64(&shared, "SELECT COUNT(*) FROM fin_applied_op", &[]);

    // prázdne telo: kanál = inbox, referencia = dnešok uzla (jediné miesto,
    // kde REST siaha po hodinách; doména ich nevidí)
    let before = node::modules::finance::rest_accounts::iso_from_secs(now() as i64);
    let (s, r) = call(
        &app,
        Method::POST,
        &run_url(&book_id),
        Some(&token),
        Some(json!({})),
    )
    .await;
    let after = node::modules::finance::rest_accounts::iso_from_secs(now() as i64);
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["channel"], json!("inbox"), "{r}");
    // Dnešok uzla, merané z oboch strán požiadavky. Dva prípady nie sú
    // váhanie: test môže pretnúť polnoc UTC a uzol má iné hodiny ako test.
    assert!(
        r["reference"] == json!(before) || r["reference"] == json!(after),
        "default referencie je dnešok uzla ({before}..{after}): {r}"
    );
    assert_eq!(r["generated"].as_array().unwrap().len(), 1, "{r}");

    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM channels", &[]),
        channels_before,
        "upomienka nesmie vytvoriť kanál"
    );
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM records", &[]),
        records_before,
        "`fin_reminder_log` je riadený zápis MIMO logu operácií (D-178)"
    );
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_applied_op", &[]),
        ops_before,
        "beh upomienok nesmie aplikovať operáciu — G2b nepridáva typ `fin.op` (D-178, D-100)"
    );
}

// --- 9) preteky: dva behy naraz vytvoria práve jeden riadok ----------------

/// Karta vyžaduje test na **preteky**. Mechanizmus je primárny kľúč
/// `(book_id, invoice_id, generated_on, channel)` + `INSERT OR IGNORE`
/// (WI 338), nie zámkovanie: dva HTTP požiadavky naraz sa síce na
/// `Mutex<Store>` zoraadia, ale **oba** prejdú celou cestou a oba sa
/// pokúsia zapísať ten istý deň. Výsledok musí byť jeden riadok a jeden
/// report povie „vytvorené“, druhý „už existuje“.
#[tokio::test]
async fn wi344_preteky_dva_behy_sucasne_vytvoria_jeden_riadok() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, invoice_id) =
        book_with_overdue(&app, &shared, "wi344-race", "FA-344-X", "2026-02-10").await;

    let body = json!({"reference": "2026-03-20"});
    let url = run_url(&book_id);
    let first = call(&app, Method::POST, &url, Some(&token), Some(body.clone()));
    let second = call(&app, Method::POST, &url, Some(&token), Some(body));
    let ((s1, r1), (s2, r2)) = tokio::join!(first, second);

    assert_eq!(s1, StatusCode::OK, "beh A: {r1}");
    assert_eq!(s2, StatusCode::OK, "beh B: {r2}");

    let created = r1["generated"].as_array().unwrap().len()
        + r2["generated"].as_array().unwrap().len();
    let existed = r1["already_present"].as_array().unwrap().len()
        + r2["already_present"].as_array().unwrap().len();
    assert_eq!(created, 1, "práve jeden beh vytvoril: {r1} // {r2}");
    assert_eq!(existed, 1, "druhý beh priznal existujúci: {r1} // {r2}");
    assert_eq!(
        r1["errors"].as_array().unwrap().len() + r2["errors"].as_array().unwrap().len(),
        0,
        "{r1} // {r2}"
    );

    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_reminder_log WHERE book_id = ?1 AND invoice_id = ?2 \
             AND generated_on = '2026-03-20'",
            &[&book_id.as_str(), &invoice_id.as_str()]
        ),
        1,
        "preteky nesmú vytvoriť dva riadky v ten istý deň"
    );
}

// --- 10) WI 344 follow-up: D-127 na poli `errors[].error` ------------------
//
// **Pozn. 1 verdiktu #4456 (M2):** `errors[].error` bolo jediné drôtové pole
// tohto MR bez D-127 poistky — `record_one` zbieralo chyby ako
// `{kod}: … {rusqlite veta}` a text putoval do teľa odpovede priamo, bez
// `client_detail` aj bez `reject()`. Dovtedy nedosiahnuteľné (tabuľa
// existuje, STRICT typy sedia), ale presne tá trieda, ktorú uzatvára 130!220.
// Test má dve polovice a obe meria:
//   (a) produkčná veta je **doménová** aj v stave, keď tabuľa naozaj chýba —
//       interné mená (meno tabule, SQL príkaz, surová veta) na drôt idú len
//       cez `tracing`, nie cez odpoveď;
//   (b) **poistka na hranici drôtu** (`error_envelope::reject_detail`)
//       nahradí telo tvaru schémy fallbackom, keby ho niekdo v budúcnosti
//       zabudol ošetriť na produkčnom mieste.

#[tokio::test]
async fn wi344_d127_produkcna_chyba_zpisu_nesie_doménovú_vetu() {
    let shared = store();
    let app = router_with(shared.clone());
    // Fintová schéma (V21) vzniká až pri prvej fintovej ceste — kniha ju
    // založí, preto tu nerobíme druhú kópiu DDL (D-100/D-37).
    let (book_id, _token) = book(&app, &shared, "wi344-d127-unit").await;
    let raw = {
        let mut s = shared.lock().unwrap();
        let conn = s.module_conn();
        conn.execute("DROP TABLE fin_reminder_log", []).unwrap();
        reminder_log::record_reminder(
            conn,
            &book_id,
            "i-344",
            "2026-03-20",
            "inbox",
            "hash-344",
            1_774_000_000,
        )
        .expect_err("po zrušení tabule musí zápis zlyhať")
    };
    assert!(
        raw.starts_with("reminder_log_write_failed: "),
        "chyba musí niesť menovitý kód: {raw}"
    );
    for interne in ["fin_reminder_log", "INSERT", "no such table", "SQLite", "rusqlite"] {
        assert!(
            !raw.contains(interne),
            "produkčná veta nesie interné {interne}: {raw}"
        );
    }

    // (b) poistka: surová veta, ktorú by budúci autor nezabalil, sa na drôt
    // nedostane — `reject_detail` ponechá hlavičku kódu a nahradí telo.
    let guarded =
        error_envelope::reject_detail("reminder_log_write_failed: no such table: fin_reminder_log");
    assert_eq!(
        guarded,
        format!(
            "reminder_log_write_failed: {}",
            error_envelope::SCHEMA_FALLBACK
        ),
        "schémové telo musí na drôte nahradiť fallback"
    );
}

#[tokio::test]
async fn wi344_d127_run_sie_na_drote_chybu_bez_internych_men() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _invoice) =
        book_with_overdue(&app, &shared, "wi344-d127", "FA-344-D127", "2026-02-10").await;

    // Deterministická porucha: log upomienok neexistuje → `last_generated_on`
    // zlyhá pre každú faktúru a `run_for_day` chybu zozbiera (HTTP 200).
    {
        let mut s = shared.lock().unwrap();
        s.module_conn()
            .execute("DROP TABLE fin_reminder_log", [])
            .unwrap();
    }

    let (status, body) = call(
        &app,
        Method::POST,
        &run_url(&book_id),
        Some(&token),
        Some(json!({"reference": "2026-03-20"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "zlyhanie jednej faktúry je 200: {body}");
    let errors = body["errors"].as_array().unwrap();
    assert!(
        !errors.is_empty(),
        "porucha musí byť viditeľná v errors[]: {body}"
    );
    let text = errors[0]["error"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(
        text.starts_with("reminder_log_write_failed: "),
        "drôt nesie menovitý kód: {text}"
    );
    for interne in ["fin_reminder_log", "INSERT", "no such table", "SQLite", "rusqlite"] {
        assert!(
            !text.contains(interne),
            "drôt nesie interné {interne}: {text}"
        );
    }
    // Pinuje, KTORÁ z dvoch poistiek hovorila: produkčná veta je doménová,
    // takže `reject_detail` na hranici drôtu nemal čo nahrádzať. (Fallback
    // na drôte by znamenal, že niekto vrátil surovú vetu a zachránila ho až
    // poistka — to je iný stav a patrí do logu, nie do odpovede.)
    assert_eq!(
        text, "reminder_log_write_failed: zistenie poslednej upomienky zlyhalo",
        "na drôte je presne doménová veta produkčného miesta"
    );
}

// --- 11) WI 387: né štyri chýbajúce chybové fixtúry upomienok (D-69 medzera
//         z #4563) ----------------------------------------------------------
//
// M2 v #4563 zmeral, že pre reminders sú vendrované len 4 chybové fixtúry.
// Tieto tri vstupy som **najprv zmeral na uzle** (sonda pred assertmi) a test
// píše presne namerané správanie, nie to, čo karta očakáva:
//   * `reference: "2026-02-30"` → 400 `reminder_date_invalid`;
//   * `limit=abc` → 400 `invalid_limit`, ale **len nečíselná hodnota**:
//     `limit=0` a `limit=99999` sú 200 s orezaním na 1 a 500 (`.clamp` v
//     `rest_reminders.rs`) — obe polovice pinujem, inak by fixtúra
//     `invalid_limit` sľubovala odmietanie rozsahu, ktoré uzol nerobí;
//   * polovičný kurzor → 400 `invalid_cursor` (kurzor je dvojica);
//   * neznámy kľúč v tele → 422 `unknown_field` a to **pred bránou role**:
//     `CodedJson` je extraktor, beží pred `require_manager`, takže Čitateľ
//     bez práva spustiť dostáva 422, nie 403. Pinujem to na Čitateľovi a
//     pridávam kontrolu, že ten istý Čitateľ s platným telom dostáva 403
//     `not_manager` — 422 teda nie je maskované 403, brána za ním žije.
//
// Názvy `error_reminders_*` sú menovité pre modul: ploché
// `error_invalid_limit.json` / `error_invalid_cursor.json` už patria iným
// modulom a `error_unknown_field_reconcile.json` /
// `error_payment_link_unknown_field.json` iným routám (D-69: neprepisovať).
// Stabilnosť vety drží samotný kontrakt: `write_or_compare` bez
// `UPDATE_CONTRACTS` porovnáva odpoveď uzla s commitnutou fixtúrou po bajtoch,
// takže fixtúra JE stabilný pin (D-69).

#[tokio::test]
async fn wi387_fixtúry_chýbajúcich_chýb_upomienok() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _inv) =
        book_with_overdue(&app, &shared, "wi387-fix", "FA-387-F1", "2026-02-10").await;

    // (a) kalendárne neplatný deň: 400 `reminder_date_invalid`. Pevná hodnota
    //     — veta ju cituje a fixtúra nesmie závisieť od hodín (rovnaké
    //     pravidlo ako pri `reference_future` vyššie).
    let (s, e) = call(
        &app,
        Method::POST,
        &run_url(&book_id),
        Some(&token),
        Some(json!({"reference": "2026-02-30"})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "reference 2026-02-30: {e}");
    assert_eq!(e["code"], json!("reminder_date_invalid"), "{e}");
    assert!(
        e["error"].as_str().is_some_and(|v| !v.is_empty()),
        "veta musí byť neprázdna: {e}"
    );
    write_or_compare("error_reminders_reminder_date_invalid.json", &e);

    // (b) nečíselný limit: 400 `invalid_limit`.
    let (s, e) = call(
        &app,
        Method::GET,
        &format!("{}?limit=abc", list_url(&book_id)),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "limit=abc: {e}");
    assert_eq!(e["code"], json!("invalid_limit"), "{e}");
    assert!(
        e["error"].as_str().is_some_and(|v| !v.is_empty()),
        "veta musí byť neprázdna: {e}"
    );
    write_or_compare("error_reminders_invalid_limit.json", &e);

    // (b') mimo rozsahu sa **orezáva**, neodmieta — druhá polovica karty.
    //      Bez tohto pinu by fixtúra (b) znela ako "limit sa kontroluje".
    for (zadaný, orezaný) in [("0", 1), ("99999", 500)] {
        let (s, l) = call(
            &app,
            Method::GET,
            &format!("{}?limit={zadaný}", list_url(&book_id)),
            Some(&token),
            None,
        )
        .await;
        assert_eq!(
            s,
            StatusCode::OK,
            "limit={zadaný} sa orezáva, neodmieta: {l}"
        );
        assert_eq!(l["limit"], json!(orezaný), "orezanie limit={zadaný}: {l}");
    }

    // (c) polovičný kurzor: 400 `invalid_cursor` — dvojica, nie polovica.
    let (s, e) = call(
        &app,
        Method::GET,
        &format!("{}?before_generated_on=2026-03-20", list_url(&book_id)),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "polovičný kurzor: {e}");
    assert_eq!(e["code"], json!("invalid_cursor"), "{e}");
    assert!(
        e["error"].as_str().is_some_and(|v| !v.is_empty()),
        "veta musí byť neprázdna: {e}"
    );
    write_or_compare("error_reminders_invalid_cursor.json", &e);

    // (d) neznámy kľúč v tele: 422 `unknown_field` PRED bránou role.
    //     Fixtúru generujem z požiadavky Čitateľa — uzol na ňu odpovie
    //    rovnakou obálkou ako na Vlastníkovi (zmerané v sonde), a tým je
    //     poradie pred bránou súčasťou cesty, ktorá fixtúru vyrobila.
    let (_r_id, r_tok) = make_session(&shared, "wi387-reader", &[&seed_for("wi387-reader")]);
    let (s, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&token),
        Some(json!({"account": "wi387-reader", "role": "reader"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "pridať Čitateľa: {resp}");

    let (s, e) = call(
        &app,
        Method::POST,
        &run_url(&book_id),
        Some(&r_tok),
        Some(json!({"refernce": "2026-03-20"})),
    )
    .await;
    assert_eq!(
        s,
        StatusCode::UNPROCESSABLE_ENTITY,
        "Čitateľ + neznámy kľúč: 422 pred bránou role, nie 403: {e}"
    );
    assert_eq!(e["code"], json!("unknown_field"), "{e}");
    assert!(
        e["error"].as_str().is_some_and(|v| !v.is_empty()),
        "veta musí byť neprázdna: {e}"
    );
    write_or_compare("error_reminders_unknown_field.json", &e);

    // kontrola poradia: ten istý Čitateľ s platným telom narazí na bránu
    // role → 403 `not_manager`. Keby 422 v (d) bolo len maskované 403,
    // táto kontrola by zčervenala.
    let (s, e403) = call(
        &app,
        Method::POST,
        &run_url(&book_id),
        Some(&r_tok),
        Some(json!({"reference": "2026-03-20"})),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "Čitateľ s platným telom: {e403}");
    assert_eq!(e403["code"], json!("not_manager"), "{e403}");
}
