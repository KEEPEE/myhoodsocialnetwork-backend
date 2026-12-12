#![cfg(feature = "module-finance")]
//! **WI 355 (F19i):** presety CSV importu pre slovenské banky — REST testy
//! rozoznania banky z hlavičky, konverzie formátov a i64 súčtov.
//!
//! # Čo strážia (mená doslovne z akceptačných kritérií karty)
//!
//! * ku každému presetu **anonymizovaný vzorový výpis** (vlastné menu,
//!   fiktívne čísla — žiadne reálne) a test, že **náhľad aj zápis** dajú
//!   očakávané sumy ako **i64 minor units** (nie f64 — D-35):
//!   `wi355_preset_slsp/…` (6 bánk),
//! * **neznámy formát = ponúkne ručné mapovanie, nie hádanie**:
//!   `wi355_neznama_hlavicka_ponukne_rucne_mapovanie`,
//!   `wi355_ambigua_dva_presety_nehadvaju`,
//! * poradie D-37 **explicitné klientske mapovanie > preset > auto**:
//!   `wi355_klientske_mapovanie_vyhraje_nad_presetom`,
//!   `wi355_klientsky_kluc_preset_potvrdi`,
//! * spätná kompatibilita: raw bajtová vetva ostáva bez presetov
//!   (`wi355_raw_vetva_bez_presetu`).
//!
//! # Prečo tento súbor neobsahuje fixtúry kontraktov
//!
//! Kontraktové fixtúry (`contracts/finance/*.json`) píšu a čítajú existujúce
//! binárky `finance_wi345_csv_import_commit.rs` a
//! `finance_wi391_csv_preview_settings.rs` (stráž inventúry WI 488); tento
//! súbor len **konzumuje** živé handlery, aby nedošlo k druhému autorovi
//! tej istej fixtúry. Aditívne pole `detected_bank` držia tie fixtúry.
//!
//! # Predpoklady formátov bánk
//!
//! Syntetické vzory tu zodpovedajú **predpokladom** presetov z
//! `finance_csv_presets` (každý preset nesie `// ASSUMPTION`). Owner overí
//! predpoklady against reálnym anonymizovaným výpisom; korekcia formátu je
//! editácia dát presetu + tohto vzoru, nie prepis stroja.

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
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi355-test-media")),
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
    s.attest_device_key(
        &acc.id,
        &DevicePublicKey::from_seed(&seed),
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
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    let json = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|e| panic!("nie JSON pre {method} {path}: {e}"))
    };
    (status, json)
}

/// Volanie s **raw bajtmi** telom — testuje vetvy, ktoré obálku nevidia.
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
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 26)
        .await
        .unwrap();
    let json = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes).expect("odpoveď je JSON")
    };
    (status, json)
}

async fn create_book_as(
    app: &axum::Router,
    shared: &SharedStore,
    username: &str,
) -> (String, String) {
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
    (resp["book"]["book_id"].as_str().unwrap().to_string(), token)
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

/// Sumy a dátumy zapisovaných položiek, zoradené — dôkaz, že sa nezapísala
/// ani jedna navyše a že i64 minor units sedí na mierku účtu.
fn written_txns(shared: &SharedStore, book_id: &str) -> Vec<(String, i64)> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let mut stmt = s
        .read_conn()
        .prepare(
            "SELECT date, amount FROM fin_transaction WHERE book_id = ?1 ORDER BY date, amount",
        )
        .expect("prepare");
    let rows = stmt
        .query_map([book_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })
        .expect("query");
    rows.collect::<rusqlite::Result<Vec<_>>>().expect("rows")
}

/// Kniha s účtom (EUR, skala 2), kategóriami `Jedlo`, `Príjem`, `Doprava`
/// a príjemcami `Pekáreň`, `Zamestnávateľ`, `Tanko` — syntetické dáta,
/// žiadne reálne čísla účtov.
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
    make_category(app, &token, &book_id, "Príjem", "income").await;
    make_category(app, &token, &book_id, "Doprava", "expense").await;
    for p in ["Pekáreň", "Zamestnávateľ", "Tanko"] {
        make_payee(app, &token, &book_id, p).await;
    }
    Setup {
        book_id,
        token,
        account_id,
    }
}

fn preview_path(book_id: &str) -> String {
    format!("/m/finance/books/{book_id}/import/preview")
}

fn commit_path(book_id: &str) -> String {
    format!("/m/finance/books/{book_id}/import/commit")
}

/// Obálka bankového výpisu: hex súbor + voliteľné ďalšie kľúče.
fn bank_envelope(csv: &str, extra: Option<Value>) -> Value {
    let mut body = json!({ "file": to_hex_local(csv.as_bytes()) });
    if let Some(e) = extra {
        for (k, v) in e.as_object().expect("extra je objekt") {
            body[k] = v.clone();
        }
    }
    body
}

/// Očakávaná dvojica (dátum `YYYY-MM-DD`, i64 suma v minor units).
type Expect<'a> = (&'a str, i64);

fn date_parts(expect: &Expect) -> (i64, u32, u32) {
    let mut parts = expect.0.split('-');
    let y: i64 = parts.next().unwrap().parse().unwrap();
    let m: u32 = parts.next().unwrap().parse().unwrap();
    let d: u32 = parts.next().unwrap().parse().unwrap();
    (y, m, d)
}

/// **Plný test presetu (karta WI 355):** náhľad aj zápis musia dať očakávané
/// sumy ako i64 minor units, banka musí byť rozpoznaná z hlavičky
/// (`detected_bank`) a dátumy musia prejsť konverziou formátu presetu.
///
/// `extra` dovoľuje obálke niesť ďalšie kľúče (napr. `preset`).
async fn check_preset(
    user: &str,
    csv: &str,
    id: &str,
    expected: &[Expect<'_>],
    extra: Option<Value>,
) {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, user).await;

    // (1) NÁHĽAD — obálka len so súborom: banka sa rozozná z hlavičky.
    let (status, resp) = call(
        &app,
        Method::POST,
        &preview_path(&s.book_id),
        Some(&s.token),
        Some(bank_envelope(csv, extra.clone())),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "náhľad: {resp}");
    assert_eq!(
        resp["detected_bank"]["id"],
        json!(id),
        "banka rozpoznaná z hlavičky: {resp}"
    );
    assert!(
        resp["preview"]["errors"].as_array().unwrap().is_empty(),
        "náhľad bez chýb riadkov: {resp}"
    );
    let rows = resp["preview"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), expected.len(), "počet riadkov: {resp}");
    for (row, exp) in rows.iter().zip(expected) {
        let (y, m, d) = date_parts(exp);
        assert_eq!(
            row["year"].as_i64().unwrap(),
            y,
            "konverzia dátumu `{}`: {row}",
            exp.0
        );
        assert_eq!(
            row["month"].as_u64().unwrap() as i64,
            m as i64,
            "konverzia dátumu `{}`: {row}",
            exp.0
        );
        assert_eq!(
            row["day"].as_u64().unwrap() as i64,
            d as i64,
            "konverzia dátumu `{}`: {row}",
            exp.0
        );
        assert_eq!(
            row["amount_i64"].as_i64().unwrap(),
            exp.1,
            "i64 suma pre {}: {row}",
            exp.0
        );
    }
    // Aditívne reťazcové súčty (D-35/D-68) musia sedieť s i64.
    let income: i64 = expected
        .iter()
        .filter(|(_, a)| *a > 0)
        .map(|(_, a)| *a)
        .sum();
    let expense: i64 = expected
        .iter()
        .filter(|(_, a)| *a < 0)
        .map(|(_, a)| *a)
        .sum();
    assert_eq!(
        resp["preview"]["income_total_minor"],
        json!(income.to_string()),
        "{resp}"
    );
    assert_eq!(
        resp["preview"]["expense_total_minor"],
        json!(expense.to_string()),
        "{resp}"
    );

    // (2) ZÁPIS — rovnaký súbor, cieľový účet; sumy v knihe sú i64 minor units.
    let (status, resp) = call(
        &app,
        Method::POST,
        &commit_path(&s.book_id),
        Some(&s.token),
        Some(bank_envelope(
            csv,
            Some(json!({ "account_id": s.account_id })),
        )),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    assert_eq!(
        resp["detected_bank"]["id"],
        json!(id),
        "commit hlási preset: {resp}"
    );
    assert_eq!(resp["applied"], json!(expected.len() as i64), "{resp}");
    let written = written_txns(&shared, &s.book_id);
    assert_eq!(
        written.len(),
        expected.len(),
        "zapísané položky: {written:?}"
    );
    for (w, exp) in written.iter().zip(expected) {
        assert_eq!(
            (w.0.as_str(), w.1),
            (exp.0, exp.1),
            "i64 suma v knihe pre {}: {w:?} ≠ {}",
            exp.0,
            exp.1
        );
    }
}

// ---------------------------------------------------------------------------
// (1) Syntetické vzorové výpisy — predpoklady presetov (viď ASSUMPTION v
// `finance_csv_presets`), vlastné menu, fiktívne čiastky, žiadne reálne
// čísla účtov.
// ---------------------------------------------------------------------------

/// SLSP — predpoklad: `;`, desatinná čiarka, `DD.MM.YYYY`, znamienko v `Suma`.
const CSV_SLSP: &str = "Dátum;Suma;Mena;Meno;Správa;Kategória\n\
                        05.01.2026;-12,50;EUR;Pekáreň;rožky;Jedlo\n\
                        06.01.2026;1500,00;EUR;Zamestnávateľ;plata;Príjem\n\
                        07.01.2026;-38,00;EUR;Tanko;nafta;Doprava\n";

/// VÚB — predpoklad: protistrana v `Protistrana`.
const CSV_VUB: &str = "Dátum;Suma;Mena;Správa;Protistrana;Kategória\n\
                       05.01.2026;-25,75;EUR;nákup;Pekáreň;Jedlo\n\
                       06.01.2026;2100,50;EUR;dobropis;Zamestnávateľ;Príjem\n\
                       07.01.2026;-99,99;EUR;poistenie;Tanko;Doprava\n";

/// Tatra banka — predpoklad: protistrana v `Názov`.
const CSV_TATRA_BANKA: &str = "Dátum;Suma;Mena;Správa;Názov;Kategória\n\
                               05.01.2026;-7,80;EUR;káva;Pekáreň;Jedlo\n\
                               06.01.2026;950,25;EUR;prevod;Zamestnávateľ;Príjem\n\
                               07.01.2026;-120,00;EUR;mytie;Tanko;Doprava\n";

/// ČSOB — predpoklad: **úvodný riadok pred hlavičkou** (`header_rows: 1`).
/// Kódovanie preset udáva ako `windows-1250`, ale stroj prijíma iba UTF-8
/// (hlavička modulu `finance_csv_presets`) — vzor je preto UTF-8; reálny
/// cp1250 súbor by končil existujúcou chybou `csv_not_utf8` (ručná cesta).
const CSV_CSOB: &str = "Výpis účtu — ukážkové dáta\n\
                        Dátum;Suma;Mena;Správa;Popis;Kategória\n\
                        05.01.2026;-33,33;EUR;nákup;Pekáreň;Jedlo\n\
                        06.01.2026;1750,00;EUR;plata;Zamestnávateľ;Príjem\n\
                        07.01.2026;-5,50;EUR;drobné;Tanko;Doprava\n";

/// mBank — predpoklad: dátum **ISO `YYYY-MM-DD`**.
const CSV_MBANK: &str = "Dátum;Suma;Mena;Správa;Opis;Kategória\n\
                         2026-01-05;-18,20;EUR;nákup;Pekáreň;Jedlo\n\
                         2026-01-06;1200,00;EUR;plata;Zamestnávateľ;Príjem\n\
                         2026-01-07;-45,00;EUR;nafta;Tanko;Doprava\n";

/// Fio — predpoklad: hlavička **bez diakritiky** (`Datum`, `Poznamka`,
/// `Prijemca`).
const CSV_FIO: &str = "Datum;Suma;Mena;Poznamka;Prijemca;Kategória\n\
                       05.01.2026;-14,14;EUR;bankovy;Pekáreň;Jedlo\n\
                       06.01.2026;880,88;EUR;plata;Zamestnávateľ;Príjem\n\
                       07.01.2026;-60,60;EUR;nafta;Tanko;Doprava\n";

#[tokio::test]
async fn wi355_preset_slsp_nahlad_a_zapis_i64_sumy() {
    check_preset(
        "wi355-slsp",
        CSV_SLSP,
        "slsp",
        &[
            ("2026-01-05", -1250),
            ("2026-01-06", 150000),
            ("2026-01-07", -3800),
        ],
        None,
    )
    .await;
}

#[tokio::test]
async fn wi355_preset_vub_nahlad_a_zapis_i64_sumy() {
    check_preset(
        "wi355-vub",
        CSV_VUB,
        "vub",
        &[
            ("2026-01-05", -2575),
            ("2026-01-06", 210050),
            ("2026-01-07", -9999),
        ],
        None,
    )
    .await;
}

#[tokio::test]
async fn wi355_preset_tatra_banka_nahlad_a_zapis_i64_sumy() {
    check_preset(
        "wi355-tb",
        CSV_TATRA_BANKA,
        "tatra_banka",
        &[
            ("2026-01-05", -780),
            ("2026-01-06", 95025),
            ("2026-01-07", -12000),
        ],
        None,
    )
    .await;
}

#[tokio::test]
async fn wi355_preset_csob_nahlad_a_zapis_i64_sumy_s_uvodom() {
    check_preset(
        "wi355-csob",
        CSV_CSOB,
        "csob",
        &[
            ("2026-01-05", -3333),
            ("2026-01-06", 175000),
            ("2026-01-07", -550),
        ],
        None,
    )
    .await;
}

#[tokio::test]
async fn wi355_preset_mbank_iso_dátum_nahlad_a_zapis_i64_sumy() {
    check_preset(
        "wi355-mbank",
        CSV_MBANK,
        "mbank",
        &[
            ("2026-01-05", -1820),
            ("2026-01-06", 120000),
            ("2026-01-07", -4500),
        ],
        None,
    )
    .await;
}

#[tokio::test]
async fn wi355_preset_fio_bez_diakritiky_nahlad_a_zapis_i64_sumy() {
    check_preset(
        "wi355-fio",
        CSV_FIO,
        "fio",
        &[
            ("2026-01-05", -1414),
            ("2026-01-06", 88088),
            ("2026-01-07", -6060),
        ],
        None,
    )
    .await;
}

// ---------------------------------------------------------------------------
// (2) Neznámy formát = ručné mapovanie, nie hádanie (akceptačné kritérium)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi355_neznama_hlavicka_ponukne_rucne_mapovanie_nie_hadanie() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi355-unknown").await;

    // Hlavička, ktorá nesedí na žiadnu signature: žiadny preset, existujúca
    // chyba mapovania, ktorá klientskému povie, čo má zmapovať ručne.
    let csv = "XXX;YYY;ZZZ\nukážka;1;2\n";
    let (status, resp) = call(
        &app,
        Method::POST,
        &preview_path(&s.book_id),
        Some(&s.token),
        Some(bank_envelope(csv, None)),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "neznáma hlavička: {resp}");
    assert!(
        resp["detected_bank"].is_null(),
        "žiadny preset nebol hádaný: {resp}"
    );
    assert_eq!(
        resp["code"],
        json!("import_csv_map_missing_field"),
        "existujúca cesta ručného mapovania: {resp}"
    );
    let err = resp["error"].as_str().unwrap();
    assert!(
        err.contains("date") && err.contains("category"),
        "veta menuje chýbajúce polia: {err}"
    );

    // Commit hlási rovnaký kód (jedna pravda, D-127) a nic nezapisuje.
    let (status, resp) = call(
        &app,
        Method::POST,
        &commit_path(&s.book_id),
        Some(&s.token),
        Some(bank_envelope(
            csv,
            Some(json!({ "account_id": s.account_id })),
        )),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "commit: {resp}");
    assert_eq!(
        resp["code"],
        json!("import_csv_map_missing_field"),
        "{resp}"
    );
    assert_eq!(
        written_txns(&shared, &s.book_id).len(),
        0,
        "nič sa nezapisalo"
    );
}

#[tokio::test]
async fn wi355_ambigua_dva_presety_nehadvaju() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi355-ambigua").await;

    // Hlavička s tokenmi SLSP aj VÚB naraz → ambigua zhoda → ručná cesta,
    // nie hádanie. Generické mapovanie pritom funguje ako doteraz.
    let csv = "Dátum;Suma;Mena;Meno;Správa;Protistrana;Kategória\n\
               2026-01-05;-12.50;EUR;Pekáreň;pozn;Pekáreň;Jedlo\n";
    let (status, resp) = call(
        &app,
        Method::POST,
        &preview_path(&s.book_id),
        Some(&s.token),
        Some(bank_envelope(csv, None)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "náhľad: {resp}");
    assert!(
        resp["detected_bank"].is_null(),
        "ambigua = žiadny preset, nie hádanie: {resp}"
    );
    // Generická cesta: Dátum/Suma/Kategória majú tokeny, suma sedí.
    let rows = resp["preview"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["amount_i64"], json!(-1250), "{resp}");
}

#[tokio::test]
async fn wi355_klientske_mapovanie_vyhraje_nad_presetom() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi355-priority").await;

    // D-37: explicitné klientske mapovanie > stĺpce presetu. Klient potvrdí
    // banku kľúčom `preset`, ale stĺpec `Správa` zmapuje na `ignore` —
    // preset, ktorý by ho mapoval na `notes`, musí ustúpiť (inak by dve
    // stĺpce mapovania tvrdili dve pravdy o tej istej bunke).
    let extra = json!({
        "preset": "slsp",
        "mapping": [{"column": "Správa", "field": "ignore"}],
    });
    let (status, resp) = call(
        &app,
        Method::POST,
        &preview_path(&s.book_id),
        Some(&s.token),
        Some(bank_envelope(CSV_SLSP, Some(extra))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "náhľad: {resp}");
    assert_eq!(resp["detected_bank"]["id"], json!("slsp"), "{resp}");
    let rows = resp["preview"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    let r0 = &rows[0];
    assert_eq!(
        r0["notes"],
        json!(""),
        "klientské `ignore` vyhrálo nad presetovým `notes`: {r0}"
    );
    // Zvyšok doplnil preset: príjemca z `Meno`, suma i64, dátum.
    assert_eq!(r0["payee"], json!("Pekáreň"), "{r0}");
    assert_eq!(r0["amount_i64"], json!(-1250), "{r0}");
    assert_eq!(r0["year"], json!(2026), "{r0}");
}

#[tokio::test]
async fn wi355_klientsky_kluc_preset_potvrdi_banku() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi355-key").await;

    // Explicitný kľúč `preset` funguje na oboch routách (tá istá abeceda,
    // D-37) — aj keby detekcia z hlavičky zlyhala, klient banku určí sám.
    let (status, resp) = call(
        &app,
        Method::POST,
        &preview_path(&s.book_id),
        Some(&s.token),
        Some(bank_envelope(CSV_FIO, Some(json!({ "preset": "fio" })))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "náhľad s kľúčom preset: {resp}");
    assert_eq!(resp["detected_bank"]["id"], json!("fio"), "{resp}");
    assert_eq!(resp["detected_bank"]["bank"], json!("Fio banka"), "{resp}");

    // Neznámy id je menovitá chyba, ktorá vymenúva dovolené id — nie tichý
    // default a nie hádanie.
    let (status, resp) = call(
        &app,
        Method::POST,
        &preview_path(&s.book_id),
        Some(&s.token),
        Some(bank_envelope(CSV_FIO, Some(json!({ "preset": "randoma" })))),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "neznámy preset: {resp}");
    assert_eq!(
        resp["code"],
        json!("import_commit_envelope_invalid"),
        "{resp}"
    );
    let err = resp["error"].as_str().unwrap();
    assert!(err.contains("randoma"), "veta menuje zlé id: {err}");
    assert!(err.contains("slsp"), "veta vymenúva dovolené id: {err}");

    // Commit má tú istú abecedu (jedna pravda, D-37).
    let (status, resp) = call(
        &app,
        Method::POST,
        &commit_path(&s.book_id),
        Some(&s.token),
        Some(bank_envelope(
            CSV_FIO,
            Some(json!({ "preset": "randoma", "account_id": s.account_id })),
        )),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "commit s neznámym presetom: {resp}"
    );
    assert_eq!(
        resp["code"],
        json!("import_commit_envelope_invalid"),
        "{resp}"
    );
    assert_eq!(
        written_txns(&shared, &s.book_id).len(),
        0,
        "nič sa nezapisalo"
    );
}

#[tokio::test]
async fn wi355_klientsky_preset_je_override_bez_tichej_zameny() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi355-override").await;

    // Klientsky `preset` je explicitný override — detekcia sa nepýta. Súbor
    // má signature SLSP, klient ale potvrdil VÚB: aplikuje sa VÚB (jeho
    // stĺpce ako explicitné mapovanie), a keďže vo výstupe chýba `Protistrana`,
    // dopyt končí MENOVITOU chybou mapovania — nikdy tichá zámena na SLSP.
    let extra = json!({ "preset": "vub" });
    let (status, resp) = call(
        &app,
        Method::POST,
        &preview_path(&s.book_id),
        Some(&s.token),
        Some(bank_envelope(CSV_SLSP, Some(extra.clone()))),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "override inak banky: {resp}"
    );
    assert_eq!(
        resp["code"],
        json!("import_csv_map_unknown_column"),
        "menovitá chyba, nie tichý fallback: {resp}"
    );
    let err = resp["error"].as_str().unwrap();
    assert!(
        err.contains("Protistrana"),
        "veta menuje stĺpec VÚB presetu: {err}"
    );

    // Commit má rovnakú semantiku (override, menovitá chyba, nič sa nezapíše).
    let (status, resp) = call(
        &app,
        Method::POST,
        &commit_path(&s.book_id),
        Some(&s.token),
        Some(bank_envelope(
            CSV_SLSP,
            Some(json!({ "preset": "vub", "account_id": s.account_id })),
        )),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "commit override: {resp}");
    assert_eq!(
        resp["code"],
        json!("import_csv_map_unknown_column"),
        "{resp}"
    );
    assert_eq!(
        written_txns(&shared, &s.book_id).len(),
        0,
        "nič sa nezapisalo"
    );
}

#[tokio::test]
async fn wi355_klientsky_preset_aplikuje_sa_bez_detekcie() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi355-nokeys").await;

    // Klientsky `preset` + súbor bez akejkoľvek signature: VÚB sa aplikuje
    // (jeho stĺpce sú explicitné mapovanie), dopyt končí menovitou chybou o
    // stĺpci VÚB presetu — nie fallthrough na ručnú cestu (tá by hlásila
    // chýbajúce povinné polia `date`/`category`/`amount`).
    let csv = "XXX;YYY\n1;2\n";
    let (status, resp) = call(
        &app,
        Method::POST,
        &preview_path(&s.book_id),
        Some(&s.token),
        Some(bank_envelope(csv, Some(json!({ "preset": "vub" })))),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "preset bez signature: {resp}"
    );
    assert_eq!(
        resp["code"],
        json!("import_csv_map_unknown_column"),
        "{resp}"
    );
    let err = resp["error"].as_str().unwrap();
    assert!(
        err.contains("Dátum"),
        "veta menuje prvý stĺpec VÚB presetu: {err}"
    );
    assert!(
        !err.contains("map_missing_field"),
        "nie je to fallthrough na ručnú cestu: {err}"
    );
}

#[tokio::test]
async fn wi355_raw_vetva_bez_presetu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi355-raw").await;

    // Raw bajty (WI 251) sa správajú bajt od bajtu ako doteraz — presety má
    // na starosť obálka; odpoveď len aditívne hlási `detected_bank: null`.
    let csv = "Dátum;Príjemca;Suma;Kategória\n2026-01-05;Pekáreň;-12.50;Jedlo\n";
    let (status, resp) = call_raw(
        &app,
        &preview_path(&book_id),
        Some(&token),
        csv.as_bytes().to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "raw náhľad: {resp}");
    assert!(
        resp["detected_bank"].is_null(),
        "raw vetva nemá presety: {resp}"
    );
    assert_eq!(
        resp["preview"]["rows"][0]["amount_i64"],
        json!(-1250),
        "{resp}"
    );
}
