#![cfg(feature = "module-finance")]
//! **WI 274 (F20.6, D-156):** upomienky faktúr — nastavenie z `fin_setting`,
//! detekcia po lehote **nad** prah len pre `issued`, čistý rozvrh
//! `reminder_due` a text upomienky. **Odoslanie nie je zapojené:** uzol na
//! maine nemá žiadny notifikačný systém (`plans.rs`: „neexistuje žiadny
//! notifikačný hák“; `finance_wi59_plans::generovanie_prejde_bez_jakejkolvek_notifikacie`:
//! „reze uzol **nemá žiadny notifikačný modul**“; `ChannelKind` len
//! `wall|chat|mixed|ledger`). Karta výslovne zakazuje stavať paralelný
//! mechanizmus — tento rez je preto **read-only** a stráž
//! `wi274_notifikacni_konzumenti_su_nulovi` drží, že generovanie upomienok
//! nevytvorí kanál, záznam v logu ani outbox tabuľu.
//!
//! **WI 338 (F20.7 G2a, D-178):** táto hlavička platí pre `reminders` —
//! ten modul je stále read-only bez migrácie. **Posledná stráž nižšie bola
//! nahradená** (`wi338_notifikacni_konzumenti_su_nulovi_a_pin_reminder_logu`),
//! lebo od migrácie V21 už nie je pravdou, že neexistuje žiadna reminder
//! tabuľa: existuje práve jedna (`fin_reminder_log`) a nič v nej netvrdí,
//! že bolo odoslané. Dve nuly (`channels`, `records`) ostávajú nedotknuté.
//!
//! Stráže tohto súboru (mená **verbatim** zo karty):
//! `wi274_prah_dni_z_fin_setting_a_hlasny_reminder_days_invalid`,
//! `wi274_default_prah_plati_ked_setting_nieje_zapiseny`,
//! `wi274_detekcia_len_nad_prah_a_len_issued`,
//! `wi274_hranica_prah_presne_nedetekuje`,
//! `wi274_negativne_dni_hlasny_aging_negative_days`,
//! `wi274_druha_upomienka_v_ten_isty_den_nieje`,
//! `wi274_interval_zaporny_hlasny_reminder_negative_interval`,
//! `wi274_text_obsahuje_cislo_sumu_kosik`,
//! `wi274_ziadna_nova_migracia`,
//! `wi274_trashed_faktura_sa_neupomina`,
//! plus **`wi338_notifikacni_konzumenti_su_nulovi_a_pin_reminder_logu`**,
//! ktorá v tom istom commite **nahradzuje**
//! `wi274_notifikacni_konzumenti_su_nulovi` (písomné OK M2 #4201
//! podmienka 3). Nadväzuje na WI 59 stráže
//! `generovanie_prejde_bez_jakejkolvek_notifikacie` a
//! `scheduler_generuje_s_nulovymi_notifikacnymi_konzumentmi` a pinuje obe
//! polovice: dve nuly (`channels`, `records`) a pozitívne to, čo WI 338
//! zaviedla (práve jedna reminder tabuľa, žiadny riadok netvrdí odoslanie).
//!
//! **Piny namerané na `origin/main` (`9de3573`, tip po `130!177`):**
//! `FIN_SCHEMA_VERSION` = **19**, `FIN_PROJECTION_VERSION` = **14**,
//! `OP_TYPES` = **[&str; 44]**. Tento rez nesmie meniť ani jedno —
//! nastavenie ide aditívne do existujúcej `fin_setting`
//! (`book_id`/`key`/`value` TEXT, PK `(book_id, key)`; `MIGRATION_V19`,
//! WI 269), bez migrácie, bez bumpu, bez nového op typu.
//!
//! V guard testoch nie je `or_else` ani `unwrap_or` (WI 235: `or_else`
//! prehltol chybu a test klamal). Peniaze: i64 minor units, nikdy `f64`
//! (D-35). Aging a status **nikdy nie sú kópia** — idú cez
//! `payment_pairing` (WI 270, `130!177`), druhý zdroj pravdy je zakázaný.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance::payment_pairing::{self, aging_bucket, PairingStatus};
use node::modules::finance::reminders::{
    self, build_reminder, reminder_due, OverdueInvoice, ReminderSetting, CODE_REMINDER_DAYS_INVALID,
    CODE_REMINDER_NEGATIVE_INTERVAL, DEFAULT_REMINDER_OVERDUE_DAYS, DEFAULT_REMINDER_REPEAT_DAYS,
    KEY_REMINDER_OVERDUE_DAYS,
};
use node::modules::finance::reminder_log;
use node::modules::finance::{FIN_PROJECTION_VERSION, FIN_SCHEMA_VERSION};
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi262_invoices.rs` / `finance_wi267`) ------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi274-test-media")),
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

/// `(book_id, token)` — Vlastník knihy. `template: empty`: faktúra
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

// --- pomôcky pre faktúry a upomienky ---------------------------------------

fn invoices_url(book_id: &str) -> String {
    format!("/m/finance/books/{book_id}/invoices")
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

/// Telo `issued` faktúry: invariant súčtu (M1 #3237) drží,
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
        "note": "wi274",
        "items": [
            {"seq": 1, "description": "Sluzba 2h", "qty_x1000": 2_000, "unit_price_minor": 50_000},
            {"seq": 2, "description": "Naklady", "qty_x1000": 1_000, "unit_price_minor": 1_000},
        ],
    })
}

/// Telo `received` faktúry (záväzok) — protistrana je povinná (DDL CHECK).
fn received_body(number: &str, date: &str, due: &str, cp: &str) -> Value {
    json!({
        "kind": "received",
        "number": number,
        "date": date,
        "due_date": due,
        "counterparty_id": cp,
        "amount_minor": 121_000,
        "currency": "EUR",
        "tax_minor": 20_000,
        "note": "wi274-zavazok",
        "items": [
            {"seq": 1, "description": "Sluzba 2h", "qty_x1000": 2_000, "unit_price_minor": 50_000},
            {"seq": 2, "description": "Naklady", "qty_x1000": 1_000, "unit_price_minor": 1_000},
        ],
    })
}

async fn invoice_id_of(app: &axum::Router, token: &str, url: &str, body: Value) -> String {
    let (status, resp) = call(app, Method::POST, url, Some(token), Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "faktura: {resp}");
    resp["invoice_id"].as_str().unwrap().to_string()
}

/// Čítanie nastavenia cez **rovnakú funkciu** ako produkčná cesta.
fn setting(shared: &SharedStore, book_id: &str) -> ReminderSetting {
    let s = shared.lock().unwrap();
    match reminders::reminder_setting(s.read_conn(), book_id) {
        Ok(v) => v,
        Err(e) => panic!("citanie nastavenia upomienok zlyhalo: {e}"),
    }
}

/// Guard: neplatná hodnota **musí** zlyhať hlasne — tichý default je
/// narušenie D-64 a tento helper pri ňom páda.
fn setting_err(shared: &SharedStore, book_id: &str) -> String {
    let s = shared.lock().unwrap();
    match reminders::reminder_setting(s.read_conn(), book_id) {
        Ok(v) => panic!("neplatna hodnota nesmie dostat tichy default: {v:?}"),
        Err(e) => e,
    }
}

fn overdue(shared: &SharedStore, book_id: &str, today: &str, threshold: i64) -> Vec<OverdueInvoice> {
    let s = shared.lock().unwrap();
    match reminders::overdue_invoices(s.read_conn(), book_id, today, threshold) {
        Ok(v) => v,
        Err(e) => panic!("dotaz na upomienky zlyhal: {e}"),
    }
}

fn overdue_err(shared: &SharedStore, book_id: &str, today: &str, threshold: i64) -> String {
    let s = shared.lock().unwrap();
    match reminders::overdue_invoices(s.read_conn(), book_id, today, threshold) {
        Ok(v) => panic!("zaporny prah nesmie vratit vysledok: {v:?}"),
        Err(e) => e,
    }
}

// --- nastavenie: prah z `fin_setting`, hlasný `reminder_days_invalid` ------

/// **Prah sa číta z `fin_setting`** (kľúč `reminder.overdue_days`) a
/// **neplatná hodnota je hlasná**: nečíselná, nulová, záporná ani
/// absurdne veľká nedostane tichý default (D-64, vzor
/// `expense_policy_invalid`). Chyba menuje kľúč aj hodnotu.
#[tokio::test]
async fn wi274_prah_dni_z_fin_setting_a_hlasny_reminder_days_invalid() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _token) = book(&app, &shared, "wi274-prah").await;

    set_setting(&shared, &book_id, KEY_REMINDER_OVERDUE_DAYS, "14");
    assert_eq!(
        setting(&shared, &book_id).overdue_days,
        14,
        "prah 14 dní sa musí čítať z fin_setting"
    );

    for bad in ["abc", "0", "-3", "14.5", "9999", "99999999999999999999"] {
        set_setting(&shared, &book_id, KEY_REMINDER_OVERDUE_DAYS, bad);
        let err = setting_err(&shared, &book_id);
        assert!(
            err.contains(CODE_REMINDER_DAYS_INVALID),
            "hodnota '{bad}' musí byť hlasná reminder_days_invalid: {err}"
        );
        assert!(
            err.contains(bad),
            "chyba musí menovať hodnotu '{bad}', nie len kód: {err}"
        );
    }

    // aj priamy dotaz so záporným prahom je ten istý kód — brána a query
    // hovoria rovnako (D-37)
    let err = overdue_err(&shared, &book_id, "2026-03-10", -1);
    assert!(
        err.contains(CODE_REMINDER_DAYS_INVALID),
        "záporný prah v dotaze: {err}"
    );
}

/// **Absencia kľúča je iný stav ako neplatná hodnota:** bez zápisu platí
/// documented default (7 dní) a detekcia ním meria.
#[tokio::test]
async fn wi274_default_prah_plati_ked_setting_nieje_zapiseny() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi274-default").await;

    let s = setting(&shared, &book_id);
    assert_eq!(
        s,
        ReminderSetting {
            overdue_days: DEFAULT_REMINDER_OVERDUE_DAYS,
            repeat_days: DEFAULT_REMINDER_REPEAT_DAYS,
        },
        "bez zápisu platia documented defaults"
    );
    assert_eq!(DEFAULT_REMINDER_OVERDUE_DAYS, 7, "default prah je 7 dní");

    let cp = make_payee(&app, &token, &book_id, "Dodávateľ Default").await;
    let url = invoices_url(&book_id);
    invoice_id_of(
        &app,
        &token,
        &url,
        invoice_body("FA-274-D1", "2026-02-01", "2026-03-01", &cp),
    )
    .await;

    // 5 dní po lehote: pod default prahom → nie
    assert!(
        overdue(&shared, &book_id, "2026-03-06", s.overdue_days).is_empty(),
        "5 dní nie je nad default prah 7"
    );
    // 8 dní: nad prahom → áno
    let found = overdue(&shared, &book_id, "2026-03-09", s.overdue_days);
    assert_eq!(found.len(), 1, "8 dní je nad default prah 7: {found:?}");
    assert_eq!(found[0].number, "FA-274-D1");
}

// --- detekcia: len NAD prah a len `issued` ----------------------------------

/// **Len omeškanie nad prah a len pohľadávky.** `received` (záväzok) sa
/// neupomína — upomienka patrí dlžníkovi, nie knihe sama sebe — a
/// podprahová faktúra vypadáva. Status aj kôš sú hodnoty z
/// `payment_pairing` (jeden zdroj pravdy).
#[tokio::test]
async fn wi274_detekcia_len_nad_prah_a_len_issued() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi274-detekcia").await;
    set_setting(&shared, &book_id, KEY_REMINDER_OVERDUE_DAYS, "7");

    let cp = make_payee(&app, &token, &book_id, "Dodávateľ Detekcia").await;
    let url = invoices_url(&book_id);
    // 11 dní po lehote → nad prah
    invoice_id_of(
        &app,
        &token,
        &url,
        invoice_body("FA-274-A", "2026-02-01", "2026-03-01", &cp),
    )
    .await;
    // 4 dni po lehote → pod prah
    invoice_id_of(
        &app,
        &token,
        &url,
        invoice_body("FA-274-B", "2026-03-01", "2026-03-08", &cp),
    )
    .await;
    // záväzok 11 dní po lehote → kind 'received' sa neupomína
    invoice_id_of(
        &app,
        &token,
        &url,
        received_body("FA-274-C", "2026-02-01", "2026-03-01", &cp),
    )
    .await;

    let found = overdue(&shared, &book_id, "2026-03-12", 7);
    let numbers: Vec<&str> = found.iter().map(|o| o.number.as_str()).collect();
    assert_eq!(
        numbers,
        vec!["FA-274-A"],
        "nad prahom a issued musí byť práve FA-274-A"
    );
    assert_eq!(found[0].days_overdue, 11, "11 dní omeškania");
    assert_eq!(found[0].amount_minor, 121_000, "i64 minor units (D-35)");
    assert_eq!(
        found[0].status,
        PairingStatus::Overdue,
        "status derivuje derive_pairing_status (WI 270)"
    );
    assert_eq!(found[0].bucket, "1-30", "kôš počíta aging_bucket (WI 270)");
}

/// **Hranica: presne na prahu sa nedetekuje.** `days_overdue == prah`
/// ešte prah neprekročil (strictly greater — rovnaká konvencia ako
/// `required_approvers_for` vo WI 269 a `today > due_date` v
/// `derive_pairing_status`). O deň neskôr už áno.
#[tokio::test]
async fn wi274_hranica_prah_presne_nedetekuje() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi274-hranica").await;
    set_setting(&shared, &book_id, KEY_REMINDER_OVERDUE_DAYS, "7");

    let cp = make_payee(&app, &token, &book_id, "Dodávateľ Hranica").await;
    let url = invoices_url(&book_id);
    invoice_id_of(
        &app,
        &token,
        &url,
        invoice_body("FA-274-H1", "2026-02-01", "2026-03-01", &cp),
    )
    .await;

    // presne 7 dní: hranica NEfires
    assert!(
        overdue(&shared, &book_id, "2026-03-08", 7).is_empty(),
        "days_overdue == prah (7) nesmie firesnúť"
    );
    // 8 dní: nad prahom
    let found = overdue(&shared, &book_id, "2026-03-09", 7);
    assert_eq!(found.len(), 1, "8 dní je nad prahom 7: {found:?}");
    assert_eq!(found[0].days_overdue, 8);
}

// --- aging patrí payment_pairing (žiadna kópia) -----------------------------

/// **Záporné dni sú hlasný kód `aging_negative_days` z `payment_pairing`**
/// — nie miestna kópia. `build_reminder` volá `aging_bucket` priamo:
/// rovnaký kód, rovná správa. Zdrojová stráž drží, že `reminders.rs`
/// obsahuje volanie `aging_bucket(` a nemá vlastný kôš (žiadny
/// literál `"91+"` mimo `//!`).
#[test]
fn wi274_negativne_dni_hlasny_aging_negative_days() {
    let err = aging_bucket(-1).expect_err("záporné dni musia zlyhať hlasne (WI 270)");
    assert_eq!(err.code, payment_pairing::CODE_AGING_NEGATIVE_DAYS);
    assert_eq!(err.code, "aging_negative_days");
    assert!(
        err.message.starts_with("aging_negative_days"),
        "správa začína kódom (D-64): {err:?}"
    );

    let err2 = build_reminder("FA-274-NEG", 1_000, "EUR", -5)
        .expect_err("build_reminder musí ísť cez aging_bucket, nie okolo neho");
    assert_eq!(
        err2.code,
        payment_pairing::CODE_AGING_NEGATIVE_DAYS,
        "upomienka preberá kód aging_bucket — druhý zdroj pravdy je zakázaný"
    );

    let src = include_str!("../src/modules/finance/reminders.rs");
    assert!(
        src.contains("aging_bucket("),
        "reminders.rs musí VOLAŤ aging_bucket z payment_pairing"
    );
    for line in src.lines() {
        if line.contains("\"91+\"") {
            assert!(
                line.trim_start().starts_with("//!"),
                "kópia koša omeškania mimo doc komentára: {line}"
            );
        }
    }
}

// --- kedy upomienku poslať --------------------------------------------------

/// **Dvakrát v ten istý deň nikdy** — aj pri intervale 0. Interval
/// sa rešpektuje ako „aspoň toľko dní“: presne 7 dní od poslednej
/// upomienky už ďalšia patrí.
#[test]
fn wi274_druha_upomienka_v_ten_isty_den_nieje() {
    assert_eq!(reminder_due(Some("2026-03-10"), 7, "2026-03-10"), Ok(false));
    assert_eq!(
        reminder_due(Some("2026-03-10"), 0, "2026-03-10"),
        Ok(false),
        "ani interval 0 nesmie upomnúť dvakrát v ten istý deň"
    );
    assert_eq!(
        reminder_due(Some("2026-03-03"), 7, "2026-03-10"),
        Ok(true),
        "7 dní uplynulo → ďalšia upomienka patrí"
    );
    assert_eq!(
        reminder_due(Some("2026-03-05"), 7, "2026-03-10"),
        Ok(false),
        "len 5 dní → ešte nie"
    );
    assert_eq!(
        reminder_due(None, 7, "2026-03-10"),
        Ok(true),
        "prvá upomienka: nič ešte nebolo odoslané"
    );
}

/// **Záporný interval je hlasný `reminder_negative_interval`.**
#[test]
fn wi274_interval_zaporny_hlasny_reminder_negative_interval() {
    let err = reminder_due(None, -1, "2026-03-10").expect_err("záporný interval musí byť hlasný");
    assert_eq!(err.code, CODE_REMINDER_NEGATIVE_INTERVAL);
    assert_eq!(err.code, "reminder_negative_interval");
    assert!(
        err.message.starts_with("reminder_negative_interval"),
        "správa začína kódom (D-64): {err:?}"
    );
    let err2 = reminder_due(Some("2026-03-01"), -7, "2026-03-10")
        .expect_err("záporný interval aj s last_reminder");
    assert_eq!(err2.code, CODE_REMINDER_NEGATIVE_INTERVAL);
}

// --- text upomienky ----------------------------------------------------------

/// **Text obsahuje číslo, sumu v minor units a kôš.** Suma je celé číslo
/// (`125000`), nikdy formátovaná ako `f64` (D-35); kôš je hodnota z
/// `aging_bucket` (45 dní → `31-60`).
#[test]
fn wi274_text_obsahuje_cislo_sumu_kosik() {
    let msg = build_reminder("FA-2026-0042", 125_000, "EUR", 45).expect("text upomienky");
    assert!(
        msg.subject.contains("FA-2026-0042"),
        "predmet nesie číslo: {:?}",
        msg.subject
    );
    assert!(msg.text.contains("FA-2026-0042"), "číslo: {}", msg.text);
    assert!(
        msg.text.contains("125000"),
        "suma v minor units ako celé číslo: {}",
        msg.text
    );
    assert!(
        !msg.text.contains("125000.0") && !msg.text.contains("1250.00"),
        "peniaze sa nesmú formátovať ako f64 (D-35): {}",
        msg.text
    );
    assert!(msg.text.contains("45"), "dni omeškania: {}", msg.text);
    assert!(msg.text.contains("31-60"), "kôš z aging_bucket: {}", msg.text);
}

// --- zápor migrácie: piny + zdrojové stráže ---------------------------------

/// **Namerané na `origin/main` (`9de3573`, tip po `130!177`):**
/// `FIN_SCHEMA_VERSION` = 19, `FIN_PROJECTION_VERSION` = 14,
/// `OP_TYPES` = 44. Tento rez nesmie pridať migráciu ani op typ —
/// nastavenie ide aditívne do existujúcej `fin_setting` (V19, WI 269).
/// Zdrojová stráž `OP_TYPES` je precedent `finance_wi56_categories.rs`
/// (`include_str!`); navyď stráž, že `reminders.rs` neobsahuje
/// `const MIGRATION_V` a žiadne `CREATE TABLE` mimo `//!` riadkov.
/// **Prečo sú piny spodnou hranicou a nie presnou hodnotou (N1, learned
/// the hard way twice):** tvrdenie tohto testu je „WI 274 nepridal
/// migráciu“, nie „rebríček má 19“. Presný pin na 19 sa láme pri KAŽDOM
/// cudzom merge, ktorý rebríček navýši — stalo sa to po `130!172` (V17)
/// a znova po `130!180` (V20 `fin_payment_link`, WI 276), kedy tento
/// test zlyhal na cudzej vetve, hoci WI 274 nič nepokazila. Cudzí
/// rebríček rásť MÔŽE a má; to, čo nesmie rásť, je príspevok WI 274,
/// a ten strážia zdrojové stráže nižšie (žiadna migračná konštanta,
/// žiadne `CREATE TABLE` mimo `//!`), ktoré to strážia presnejšie než
/// číslo. Rovnaké rozhodnutie má `finance_wi264_expense_domain` (N1).
#[test]
fn wi274_ziadna_nova_migracia() {
    // Compile-time stráž (precedens `finance_wi267_expenses_write.rs`):
    // `assert!` priamo v teste by bol `clippy::assertions_on_constants`.
    const _: () = assert!(
        FIN_SCHEMA_VERSION >= 19,
        "FIN_SCHEMA_VERSION nesmie klesnúť pod 19 (V19 fin_expense/fin_setting, WI 269); \
         rásť môže — cudzie migrácie (V20 fin_payment_link, WI 276) nie sú porušením WI 274"
    );
    const _: () = assert!(
        FIN_PROJECTION_VERSION >= 14,
        "FIN_PROJECTION_VERSION nesmie klesnúť pod 14; rásť môže — WI 274 nemení definíciu \
         súčtu, ale cudzie migrácie ju meniť môžu"
    );
    // OP_TYPES je súkromná konštanta otca — dĺžku strážime zo zdroja.
    let src = include_str!("../src/modules/finance.rs");
    let after = src
        .split("const OP_TYPES: [&str; ")
        .nth(1)
        .expect("deklarácia `const OP_TYPES: [&str; N]` musí existovať");
    let declared: usize = after
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .parse()
        .expect("dĺžka poľa je číslo");
    assert!(
        declared >= 44,
        "OP_TYPES nesmie klesnúť pod 44 — WI 274 nepridal op typ (upomienky sú read-only); \
         rásť môže — cudzie rezy pridávajú vlastné op typy (WI 276: payment_link_*)"
    );
    let block = after
        .split_once("= [")
        .expect("inicializátor OP_TYPES")
        .1
        .split(']')
        .next()
        .expect("blok OP_TYPES");
    let entries = block.split('"').skip(1).step_by(2).count();
    assert_eq!(
        entries, declared,
        "deklarácia `OP_TYPES: [&str; N]` a skutočný počet položiek v bloku sa nezhodujú"
    );
    assert!(
        entries >= 44,
        "v bloku OP_TYPES je aspoň 44 položiek (namerano na `9de3573`); rásť môže — \
         WI 274 do nej nepridala žiadny op typ"
    );

    // reminders.rs: žiadna migračná konštanta, žiadny vykonávateľný DDL
    let dom = include_str!("../src/modules/finance/reminders.rs");
    assert!(
        !dom.contains("const MIGRATION_V"),
        "WI 274 nesmie obsahovať migračnú konštantu — nastavenie je kľúč v \
         existujúcej fin_setting (V19), bez novej migrácie"
    );
    for line in dom.lines() {
        if line.contains("CREATE TABLE") {
            assert!(
                line.trim_start().starts_with("//!"),
                "CREATE TABLE mimo doc komentára je nová schéma: {line}"
            );
        }
    }
}

// --- koš (D-09) ---------------------------------------------------------------

/// **Faktura v koši sa neupomína.** `trashed_on IS NOT NULL` vypadáva z
/// detekcie (D-09: koš maže stav, nie minulosť — ale upomienka patrí len
/// živému dokladu). Kontrolná živá faktúra detekovaná je.
#[tokio::test]
async fn wi274_trashed_faktura_sa_neupomina() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi274-kos").await;
    set_setting(&shared, &book_id, KEY_REMINDER_OVERDUE_DAYS, "7");

    let cp = make_payee(&app, &token, &book_id, "Dodávateľ Koš").await;
    let url = invoices_url(&book_id);
    let id = invoice_id_of(
        &app,
        &token,
        &url,
        invoice_body("FA-274-T1", "2026-01-10", "2026-02-10", &cp),
    )
    .await;
    invoice_id_of(
        &app,
        &token,
        &url,
        invoice_body("FA-274-T2", "2026-01-10", "2026-02-10", &cp),
    )
    .await;

    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("{url}/{id}"),
        Some(&token),
        Some(json!({"trashed_on": "2026-02-15"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "vyhodenie: {resp}");

    let found = overdue(&shared, &book_id, "2026-03-20", 7);
    let numbers: Vec<&str> = found.iter().map(|o| o.number.as_str()).collect();
    assert_eq!(
        numbers,
        vec!["FA-274-T2"],
        "koš (D-36) sa nesmie upomínať: {numbers:?}"
    );
}

// --- nuloví notifikační konzumenti (nadväznosť na WI 59 stráže) -------------

/// **WI 338: táto stráž nahradzuje `wi274_notifikacni_konzumenti_su_nulovi`
/// (v tom istom commite, písomné OK M2 #4201 podmienka 3).**
///
/// Pôvodná asercia počítala tabule `LIKE '%notif%' OR '%outbox%' OR
/// '%reminder%'` a tvrdila **nula**. Po migrácii V21 je to nepravda:
/// `fin_reminder_log` existuje a je to riadený zápis **mimo logu
/// operácií** (D-178). Nahradiť stráž tichým vymazaním by bolo horšie, než
/// ju nechať padnúť — preto pinuje naraz obe polovice:
///
/// **(a) dve nesúvisiace nuly, ktoré sa nesmú hýbať.** Generovanie ani
/// zápis nesmie vytvoriť kanál (`channels`) ani záznam v jadrovom logu
/// (`records`). `records` je presne to, čo robí tabuľu „mimo logu": keby
/// zápis pridal riadok do `records`, bol by to operácia a karta ju
/// zakazuje (žiadna nová položka `OP_TYPES`).
///
/// **(b) pozitívny pin toho, čo WI 338 skutočne zaviedla.** Práve **jedna**
/// reminder tabuľa, a v nej práve **jeden** riadok, ktorý **netvrdí, že bol
/// odoslaný** — `sent_on IS NOT NULL` je nula. Nula tabúľ už nie je správne
/// tvrdenie; správne je, že tabuľa je práve jedna a ani jeden jej riadok
/// nelže o odoslaní (odosielanie je G2b).
#[tokio::test]
async fn wi338_notifikacni_konzumenti_su_nulovi_a_pin_reminder_logu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi338-nonotify").await;
    let cp = make_payee(&app, &token, &book_id, "Dodávateľ NoNotify").await;
    let url = invoices_url(&book_id);
    invoice_id_of(
        &app,
        &token,
        &url,
        invoice_body("FA-274-N1", "2026-01-10", "2026-02-10", &cp),
    )
    .await;

    let channels_before = q_i64(&shared, "SELECT COUNT(*) FROM channels", &[]);
    let records_before = q_i64(&shared, "SELECT COUNT(*) FROM records", &[]);

    // Produkčná cesta: vyhodnoť a zapíš, referenčný deň ako parameter.
    let outcomes = {
        let s = shared.lock().unwrap();
        reminder_log::evaluate_and_record(s.read_conn(), &book_id, "2026-03-20", "ledger", 1_700_000_000)
            .unwrap_or_else(|e| panic!("vyhodnoť a zapíš zlyhalo: {e}"))
    };
    assert_eq!(outcomes.len(), 1, "faktúra je nad prahom: {outcomes:?}");
    assert!(outcomes[0].inserted, "prvý beh musí nahlásiť VLOŽENÝ");

    // --- (a) dve nesúvisiace nuly -------------------------------------------
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM channels", &[]),
        channels_before,
        "upomienka nesmie vytvoriť kanál"
    );
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM records", &[]),
        records_before,
        "upomienka nesmie zapísať záznam do logu — `fin_reminder_log` je \
         riadený zápis MIMO logu operácií (D-178); riadok v `records` by z \
         neho urobil operáciu, ktorú karta zakazuje"
    );
    // `channels.kind` je INTEGER kód (store.rs DDL); ChannelKind pozná len
    // 0 wall | 1 chat | 2 mixed | 3 ledger — žiadny notifikačný druh.
    let kinds = q_i64(
        &shared,
        "SELECT COUNT(*) FROM channels WHERE kind NOT IN (0,1,2,3)",
        &[],
    );
    assert_eq!(kinds, 0, "abeceda kanálov je wall|chat|mixed|ledger — žiadny notifikačný druh");

    // --- (b) pozitívny pin zavedeného ---------------------------------------
    // Paralelný notifikačný/outbox mechanizmus je stále zakázaný (STOP nález
    // WI 274). **WI 536 (písomné OK riaditeľa #6507, možnosť B)** pridalo
    // druhú schválenú reminder tabuľku `fin_expense_reminder_log` (V28) —
    // rovnaký vzor ako V21, iný predmet upomínania (čakávajúci výdavok).
    // Pin teda meria: dve schválené reminder tabule a žiadna
    // notifikačná/outbox tabuľa — paralelný mechanizmus aj naďalej padne.
    let tables: Vec<String> = {
        let s = shared.lock().unwrap();
        let mut stmt = s
            .read_conn()
            .prepare(
                "SELECT name FROM sqlite_master WHERE type='table' \
                 AND (name LIKE '%notif%' OR name LIKE '%outbox%' OR name LIKE '%reminder%') \
                 ORDER BY name",
            )
            .unwrap();
        stmt.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    };
    assert_eq!(
        tables,
        vec![
            "fin_expense_reminder_log".to_string(),
            "fin_reminder_log".to_string(),
        ],
        "presne dve schválené reminder tabule (`fin_reminder_log`, V21, OK \
         M2 #4201; `fin_expense_reminder_log`, V28, OK riaditeľa #6507) a \
         žiadna notifikačná/outbox tabuľa — uzol nemá notifikačný systém \
         (WI 274 STOP nález) a paralelný mechanizmus je zakázaný"
    );
    // Riadok v nej je, ale NETVRDÍ, že bol odoslaný: `sent_on` je neobsadený
    // pre G2b (voľba (b) OK M2 #4201).
    let rows = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_reminder_log WHERE book_id = ?1",
        &[&book_id],
    );
    assert_eq!(rows, 1, "generovanie zapíše práve jeden riadok stavu");
    let claimed_sent = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_reminder_log WHERE sent_on IS NOT NULL",
        &[],
    );
    assert_eq!(
        claimed_sent, 0,
        "žiaden riadok nesmie tvrdiť odoslanie — odosielanie je mimo karty \
         (G2b) a `sent_on` zostáva neobsadený"
    );
}
