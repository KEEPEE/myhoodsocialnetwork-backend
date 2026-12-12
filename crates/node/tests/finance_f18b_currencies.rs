#![cfg(feature = "module-finance")]
//! **WI 136 (F18b rez 2):** perzistencia mien a kurzov (BE).
//!
//! Karta: „registr ISO 4217 (kód, meno, exponent/scale 0..8 — JPY 0,
//! BTC 8, EUR 2), perzistencia mien + historických shortov (nové tabuľky,
//! migrácia V9), ECB parser, REST cesty pre zoznam mien a kurzy.“
//!
//! Každá nová obrana má fixture, ktorý by bez nej **falošne prešiel**:
//! - `currencies_and_rates_require_session` — bez `Authenticated` v
//!   `REST_RIGHTS` by referenčné cesty boli verejné;
//! - `v9_seed_matches_registry_no_drift` — bez stráže by register
//!   (`crates/finance/src/registry.rs`) a seed migrácie V9 mohli odbočiť
//!   a REST by vrátil iné škály, než doména používa na sumy;
//! - `scale_constraint_rejects_out_of_range` — bez `CHECK (scale BETWEEN
//!   0 AND 8)` by riadok so škálou 9 prešiel a D-35 strop bol len
//!   komentár;
//! - `ecb_import_roundtrip_canonical_text` — bez `typeof(rate)='text'`
//!   a presného reťazca by sa kurz mohol uložiť ako REAL a round-trip
//!   by stratil presnosť (D-35);
//! - `ecb_import_rejects_bad_input` — bez prísneho parsera by
//!   `1.0e5`/`ZZZ` skončili v histórii ako platné dáta;
//! - `ecb_import_requires_admin_member_403_admin_200` — bez `require_admin`
//!   v handleri by bežný člen napísal do globálnej histórie kurzov (verdict
//!   review MR !70: kurzy platia pre všetky knihy/tenanty).
//!
//! Pomôcky sú prevzaté z `finance_f18e_tags.rs` — rovnaká brána,
//! rovnaké relácie.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use finance_dom::{CurrencyRef, CUSTOM_DEFAULTS, ISO4217};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::to_hex;
use node::api::{GLOBAL_BODY_LIMIT_BYTES, SharedStore};
use node::modules::finance;
use node::modules::finance::currencies::ECB_BODY_LIMIT_BYTES;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_f18e_tags.rs`) -----------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-f18b-test-media")),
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

/// Deterministické semeno z názvu (pozri poznámku v `finance_f18e_tags.rs`:
/// rovnaké semeno = `DeviceKeyTaken`).
fn seed_for(name: &str) -> [u8; 32] {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in name.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let mut seed = [0u8; 32];
    for (i, byte) in seed.iter_mut().enumerate() {
        h ^= (i as u64) << 8;
        *byte = (h >> (i % 8 * 8)) as u8;
    }
    seed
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
    (acc.id, to_hex(&token))
}

/// Admin-relácia: `make_session` + serverová rola 2. `apply_role_change`
/// je jediná cesta ku zmene role (O8 — rovnaký postup ako testy v
/// `deletion.rs`); grant zároveň schvaľuje účet (Z2).
fn make_admin_session(shared: &SharedStore, username: &str) -> ([u8; 32], String) {
    let (id, token) = make_session(shared, username);
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.apply_role_change(&id, 2, 0, false, None)
        .expect("grant server admin");
    (id, token)
}

async fn call(
    app: &axum::Router,
    method: Method,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let bytes = match body {
        Some(b) => Body::from(b.to_string()),
        None => Body::empty(),
    };
    call_raw(app, method, path, token, bytes, "application/json").await
}

/// Raw-varianta: ECB import posiela **XML teleso**, nie JSON.
async fn call_raw(
    app: &axum::Router,
    method: Method,
    path: &str,
    token: Option<&str>,
    body: Body,
    content_type: &str,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method.clone())
        .uri(path)
        .header("content-type", content_type);
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    let req = builder.body(body).unwrap();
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

fn q_i64(shared: &SharedStore, sql: &str) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, [], |r| r.get(0))
        .unwrap_or_else(|e| panic!("q_i64({sql}): {e}"))
}

fn q_str(shared: &SharedStore, sql: &str) -> String {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, [], |r| r.get(0))
        .unwrap_or_else(|e| panic!("q_str({sql}): {e}"))
}

// --- fixtury ---------------------------------------------------------------

/// Skutočný formát ECB `eurofxref-daily.xml` (vonkajší Cube obálky,
/// dátumový Cube, kurzové Cube). EUR self-entry nie je súčasťou súboru,
/// pridávame ho zámerne — parser ho musí preskočiť, nie zhodit import.
const ECB_DAILY: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<gesmes:Envelope xmlns:gesmes="http://www.gesmes.org/xml/2002-08-01" xmlns="http://www.ecb.int/vocabulary/2002-08-01/eurofxref">
  <Cube>
    <Cube time='2026-11-20'>
      <Cube currency='EUR' rate='1'/>
      <Cube currency='USD' rate='1.0876'/>
      <Cube currency='JPY' rate='171.23'/>
      <Cube currency='CZK' rate='24.551'/>
      <Cube currency='HUF' rate='384.10'/>
    </Cube>
  </Cube>
</gesmes:Envelope>"#;

const ECB_HIST: &str = "<Cube><Cube time='2026-11-19'><Cube currency='USD' rate='1.08'/></Cube>\
                        <Cube time='2026-11-20'><Cube currency='USD' rate='1.09'/></Cube></Cube>";

// --- 1) register je perzistovaný a vracá sa cez REST -----------------------

#[tokio::test]
async fn currencies_seeded_and_persisted() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_acc, token) = make_session(&shared, "f18b-seed");

    let (status, resp) = call(&app, Method::GET, "/m/finance/currencies", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    let items = resp["currencies"].as_array().expect("currencies[]");
    // Karta: ~160 mien. Stráž na dolnú hranicu — bez nej by „register“
    // mohol byť znova dvadsať riadkov z modelového rezu.
    assert!(items.len() >= 150, "register má len {} mien", items.len());

    let find = |code: &str| -> Value {
        items
            .iter()
            .find(|c| c["code"] == json!(code))
            .unwrap_or_else(|| panic!("{code} nie je v odpovedi"))
            .clone()
    };
    // Príklady karty: JPY 0, BTC 8, EUR 2 — a CLF 4 (maximum ISO).
    assert_eq!(find("EUR")["scale"], json!(2));
    assert_eq!(find("EUR")["kind"], json!("iso"));
    assert_eq!(find("JPY")["scale"], json!(0));
    assert_eq!(find("CLF")["scale"], json!(4));
    assert_eq!(find("BTC")["scale"], json!(8));
    assert_eq!(find("BTC")["kind"], json!("custom"));
    assert_eq!(find("EUR")["name"], json!("Euro"));

    // Perzistencia: REST nevykladá konštantu z kódu — číta tabuľku.
    let rows = q_i64(&shared, "SELECT COUNT(*) FROM fin_currency");
    assert_eq!(rows as usize, items.len(), "odpoved nezodpovedá tabuľke");
}

#[tokio::test]
async fn currencies_pagination_and_filters() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_acc, token) = make_session(&shared, "f18b-pag");

    let (status, p1) = call(
        &app,
        Method::GET,
        "/m/finance/currencies?limit=10",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{p1}");
    let first = p1["currencies"].as_array().unwrap();
    assert_eq!(first.len(), 10);
    let after = p1["next_after_code"].as_str().expect("next_after_code").to_string();
    assert_eq!(after, first[9]["code"].as_str().unwrap());

    let (status, p2) = call(
        &app,
        Method::GET,
        &format!("/m/finance/currencies?limit=10&after_code={after}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{p2}");
    let second = p2["currencies"].as_array().unwrap();
    assert_eq!(second.len(), 10);
    // Kľúčové stránkovanie: druhá strana začína **za** kurzorom.
    assert!(second[0]["code"].as_str().unwrap() > after.as_str());

    // filter kind + search
    let (status, btc) = call(
        &app,
        Method::GET,
        "/m/finance/currencies?kind=custom",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{btc}");
    let customs = btc["currencies"].as_array().unwrap();
    assert_eq!(customs.len(), 1);
    assert_eq!(customs[0]["code"], json!("BTC"));

    let (_s, search) = call(
        &app,
        Method::GET,
        "/m/finance/currencies?search=koruna",
        Some(&token),
        None,
    )
    .await;
    let hits = search["currencies"].as_array().unwrap();
    assert!(
        hits.iter().any(|c| c["code"] == json!("CZK")),
        "search 'koruna' nenašiel CZK: {search}"
    );

    // zlý kind = 400 so strojovým kódom, nie tichý filter
    let (status, bad) = call(
        &app,
        Method::GET,
        "/m/finance/currencies?kind=coin",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    assert_eq!(bad["code"], json!("invalid_kind"));
}

// --- 2) obrana práv: cesty nie sú verejné ----------------------------------

#[tokio::test]
async fn currencies_and_rates_require_session() {
    // Bez `right: Authenticated` v `REST_RIGHTS` by táto trojica prešla
    // anonymne — fixture, ktorý by bez deklarácie falošne neprešiel.
    let shared = store();
    let app = router_with(shared.clone());
    for (method, path) in [
        (Method::GET, "/m/finance/currencies"),
        (Method::GET, "/m/finance/rates"),
        (Method::POST, "/m/finance/rates/ecb"),
    ] {
        let (status, _) = call(&app, method.clone(), path, None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {path}");
    }
}

// --- 2b) review MR !70: ECB import je admin-only ----------------------------

#[tokio::test]
async fn ecb_import_requires_admin_member_403_admin_200() {
    // Verdikt review (WI 136): globálne kurzy píšu do jednej tabuľky pre
    // všetky knihy/tenanty — bežný člen nesmie smieť otráviť dáta.
    // Fixture bez `require_admin` v handleri by falošne prešiel (200).
    let shared = store();
    let app = router_with(shared.clone());
    let (_member, member_token) = make_session(&shared, "f18b-clen");
    let (_admin, admin_token) = make_admin_session(&shared, "f18b-admin");

    let post = |token: &str| {
        let app = app.clone();
        let token = token.to_string();
        async move {
            call_raw(
                &app,
                Method::POST,
                "/m/finance/rates/ecb",
                Some(&token),
                Body::from(ECB_DAILY),
                "application/xml",
            )
            .await
        }
    };

    // Bežný člen: 403 s tým istým strojovým kódom ako uzlové `/admin/*`.
    let (status, resp) = post(&member_token).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{resp}");
    assert_eq!(resp["code"], json!("admin_required"), "{resp}");
    // Zamietnutý volanie nesmie napísať ani riadok.
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_rate_history"),
        0,
        "403 nesmie zanechať zápis v globálnej histórii"
    );

    // Admin: 200 a dáta sú v tabuľke (EUR self-entry preskočený → 4).
    let (status, resp) = post(&admin_token).await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    assert_eq!(resp["inserted"], json!(4), "{resp}");

    // Spätná kompatibilita: GET referenčné cesty zostávajú pre bežného
    // člena nedotknuté (sprísnená je LEN nová POST cesta tohto PR).
    let (status, _) = call(
        &app,
        Method::GET,
        "/m/finance/currencies",
        Some(&member_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "GET currencies nesmie byť admin-only");
    let (status, _) = call(
        &app,
        Method::GET,
        "/m/finance/rates",
        Some(&member_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "GET rates nesmie byť admin-only");
}

// --- 3) stráž: register a seed migrácie V9 sa nemôžu rozísť ----------------

#[tokio::test]
async fn v9_seed_matches_registry_no_drift() {
    // Register v `registry.rs` je jediný zdroj pravdy; seed V9 je jeho
    // kópia v SQL. Ak sa rozídu, REST vrátil inú škálu než doména —
    // a žiadny iný test by to nemusel chytiť.
    let sql = finance::currencies::MIGRATION_V9;
    let esc = |s: &str| s.replace('\'', "''");
    let expect_row = |e: &CurrencyRef, kind: &str| {
        let want = format!("('{}', '{}', {}, '{kind}')", e.code, esc(e.name), e.scale);
        assert!(
            sql.contains(&want),
            "seed V9 neobsahuje {want} — register a migrácia odbočili"
        );
    };
    for e in ISO4217 {
        expect_row(e, "iso");
    }
    for e in CUSTOM_DEFAULTS {
        expect_row(e, "custom");
    }
    // Presný počet hodnôt v INSERTe = veľkosť registra (žiadna duplicita).
    let values = sql.split("VALUES\n").nth(1).expect("INSERT VALUES blok");
    let rows = values.matches(",\n    (").count() + 1;
    assert_eq!(
        rows,
        ISO4217.len() + CUSTOM_DEFAULTS.len(),
        "seed V9 má {rows} riadkov, register {} + {}",
        ISO4217.len(),
        CUSTOM_DEFAULTS.len()
    );
}

// --- 4) CHECK škály: D-35 strop je vynútený, nie komentovaný ---------------

#[tokio::test]
async fn scale_constraint_rejects_out_of_range() {
    // Bez `CHECK (scale BETWEEN 0 AND 8)` by falošný riadok prešiel a
    // strop D-35 by bol len dobrý úmysel.
    let shared = store();
    let _ = router_with(shared.clone()); // migrácie sa aplikujú pri buildu routeru
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let too_big = s.module_conn().execute(
        "INSERT INTO fin_currency (code, name, scale, kind) VALUES ('TST', 'Test', 9, 'custom')",
        [],
    );
    assert!(too_big.is_err(), "scale=9 musí zamietnuť CHECK: {too_big:?}");
    let negative = s.module_conn().execute(
        "INSERT INTO fin_currency (code, name, scale, kind) VALUES ('TST', 'Test', -1, 'custom')",
        [],
    );
    assert!(negative.is_err(), "scale=-1 musí zamietnuť CHECK: {negative:?}");
    // a platný riadok prejde — CHECK nie je zámka všetkého
    let ok = s.module_conn().execute(
        "INSERT INTO fin_currency (code, name, scale, kind) VALUES ('TST', 'Test', 8, 'custom')",
        [],
    );
    assert!(ok.is_ok(), "scale=8 má prejsť: {ok:?}");
}

// --- 5) ECB import → kanonický TEXT round-trip -----------------------------

#[tokio::test]
async fn ecb_import_roundtrip_canonical_text() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_acc, token) = make_admin_session(&shared, "f18b-ecb");

    let (status, resp) = call_raw(
        &app,
        Method::POST,
        "/m/finance/rates/ecb",
        Some(&token),
        Body::from(ECB_DAILY),
        "application/xml",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    // EUR self-entry preskočený: 4 kurzy, nie 5.
    assert_eq!(resp["inserted"], json!(4), "{resp}");
    assert_eq!(resp["updated"], json!(0));

    // D-35: kurz je v úložisku TEXT a vracá sa presne ako kanonický reťazec.
    let t = q_str(
        &shared,
        "SELECT typeof(rate) FROM fin_rate_history WHERE pair='EUR/USD' AND date='2026-11-20' AND source='ecb'",
    );
    assert_eq!(t, "text", "kurz sa ukladá ako {t}, D-35 vyžaduje text");
    let raw = q_str(
        &shared,
        "SELECT rate FROM fin_rate_history WHERE pair='EUR/USD' AND date='2026-11-20' AND source='ecb'",
    );
    assert_eq!(raw, "1.0876");

    let (status, rates) = call(
        &app,
        Method::GET,
        "/m/finance/rates?pair=EUR/USD",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rates}");
    let rows = rates["rates"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["rate"], json!("1.0876"));
    assert_eq!(rows[0]["date"], json!("2026-11-20"));
    assert_eq!(rows[0]["source"], json!("ecb"));

    // JPY: pár EUR/JPY existuje aj keď má JPY škálu 0 (škála patrí mene,
    // kurz má presnosť Decimalu — D-35).
    let (_s, jpy) = call(
        &app,
        Method::GET,
        "/m/finance/rates?pair=EUR/JPY",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(jpy["rates"][0]["rate"], json!("171.23"));

    // časové okno: from/to inclusive
    let (_s, win) = call(
        &app,
        Method::GET,
        "/m/finance/rates?from=2026-11-20&to=2026-11-20",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(win["count"], json!(4), "{win}");
    let (_s, none) = call(
        &app,
        Method::GET,
        "/m/finance/rates?from=2026-11-21",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(none["count"], json!(0), "{none}");
}

#[tokio::test]
async fn ecb_import_idempotent_upsert() {
    // Rovnaký súbor dvakrát = jeden záznam na (pair, date, source).
    // Bez upsertu by druhý import buď spadol na PK, alebo duplikoval rad.
    let shared = store();
    let app = router_with(shared.clone());
    let (_acc, token) = make_admin_session(&shared, "f18b-idem");

    for _ in 0..2 {
        let (status, resp) = call_raw(
            &app,
            Method::POST,
            "/m/finance/rates/ecb",
            Some(&token),
            Body::from(ECB_HIST),
            "application/xml",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{resp}");
    }
    let rows = q_i64(&shared, "SELECT COUNT(*) FROM fin_rate_history");
    assert_eq!(rows, 2, "hist fixtúra má 2 záznamy, nie {rows}");

    let (status, resp) = call_raw(
        &app,
        Method::POST,
        "/m/finance/rates/ecb",
        Some(&token),
        Body::from(ECB_HIST),
        "application/xml",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    assert_eq!(resp["inserted"], json!(0), "tretí import nesmie pridať: {resp}");
    assert_eq!(resp["updated"], json!(2));
    let rows_after = q_i64(&shared, "SELECT COUNT(*) FROM fin_rate_history");
    assert_eq!(rows_after, 2);
}

// --- 6) prísny parser: falošné dáta sa nesmú dostať do histórie ------------

#[tokio::test]
async fn ecb_import_rejects_bad_input() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_acc, token) = make_admin_session(&shared, "f18b-bad");

    let post = |xml: &'static str| {
        let app = app.clone();
        let token = token.clone();
        async move {
            call_raw(
                &app,
                Method::POST,
                "/m/finance/rates/ecb",
                Some(&token),
                Body::from(xml),
                "application/xml",
            )
            .await
        }
    };

    // vedecký zápis = REAL-štýl, D-35 ho odmieta
    let (status, resp) = post(
        "<Cube><Cube time='2026-11-20'><Cube currency='USD' rate='1.0e5'/></Cube></Cube>",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{resp}");
    assert_eq!(resp["code"], json!("ecb_parse_failed"));

    // neznáma mena: bez registra by sa škála nedala určiť
    let (status, resp) = post(
        "<Cube><Cube time='2026-11-20'><Cube currency='ZZZ' rate='1.5'/></Cube></Cube>",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{resp}");
    assert_eq!(resp["code"], json!("ecb_parse_failed"));

    // dátum mimo YYYY-MM-DD
    let (status, resp) = post(
        "<Cube><Cube time='2026-13-40'><Cube currency='USD' rate='1.08'/></Cube></Cube>",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{resp}");
    assert_eq!(resp["code"], json!("ecb_parse_failed"));

    // ani zamietnutý import nesmie zanechať polovičný stav
    let rows = q_i64(&shared, "SELECT COUNT(*) FROM fin_rate_history");
    assert_eq!(rows, 0, "zamietnuté telá musí nechať históriu prázdnu");

    // neplatný pair/dátum vo dopyte = strojový kód, nie 500
    let (status, resp) = call(
        &app,
        Method::GET,
        "/m/finance/rates?pair=EURUSD",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{resp}");
    assert_eq!(resp["code"], json!("invalid_pair"));

    let (status, resp) = call(
        &app,
        Method::GET,
        "/m/finance/rates?from=2026-13-40",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{resp}");
    assert_eq!(resp["code"], json!("invalid_date"));
}

// --- 7) migrácia V9 je v ladderi a schéma sedí so verziou -------------------

#[tokio::test]
async fn v9_tables_exist_after_migration_ladder() {
    // `apply_module_migrations` aplikuje len `version > stored && <= binary`.
    // Ak by V9 chýbalo v ladderi alebo `FIN_SCHEMA_VERSION` nenarástlo,
    // tabuľky by nikdy nevznikli a tento test padne skôr, než dopyt.
    let shared = store();
    let _ = router_with(shared.clone());
    let n = q_i64(
        &shared,
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN ('fin_currency','fin_rate_history')",
    );
    assert_eq!(n, 2, "V9 tabuľky neexistujú — ladder alebo strop verzie nesedí");
    // **Pod, nie rovnosť.** Pevné `== 9` by sa lámalo pri každom ďalšom reze
    // (presne tá istá chyba, ktorú `finance_f18c_accounts.rs` riešil pre
    // `== 3`): WI 124 (príjemcovia) je V10 a posúva strop. Tvrdenie tohto
    // rezu je, že V9 je aplikovaná a deklarácia nie je pod ňou — to sa meria
    // v `module_schema`, nie z konštanty. Presnú výšku stropu stráža
    // `d62_finance_ladder_matches_schema_version`, ktorý trvá na
    // `1..=FIN_SCHEMA_VERSION`.
    let v9 = q_i64(
        &shared,
        "SELECT COUNT(*) FROM module_schema WHERE module_id = 'finance' AND version = 9 AND state = 'applied'",
    );
    assert_eq!(v9, 1, "migrácia V9 (meny a kurzy) musí byť aplikovaná");
    // konštantné tvrdenie patrí do `const` bloku: vyhodnotí sa pri kompilácii
    // a nie je to test, ktorý nemôže zlyhať (clippy `assertions_on_constants`)
    const _: () = assert!(
        finance::FIN_SCHEMA_VERSION >= 9,
        "deklarácia nesmie zaostať za aplikovanou V9"
    );
    let idx = q_i64(
        &shared,
        "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='fin_rate_pair_date'",
    );
    assert_eq!(idx, 1, "index (pair, date) chýba — filter by dátumom bol SCAN");
}

// --- 8) WI 152 (follow-up nity review !70): atomický import + strop tela ---

/// Raw-varianta vracejúca **text** tela: 500 z `db_err` je úmyselne
/// plain-text (`ApiError::new` nemá strojový kód, api.rs:300), takže
/// JSON-parsový `call_raw` by na nej panikoval — test potrebuje vidieť
/// SQLite správu, nie obálku.
async fn call_xml(
    app: &axum::Router,
    token: &str,
    body: Body,
) -> (StatusCode, String) {
    let req = Request::builder()
        .method(Method::POST)
        .uri("/m/finance/rates/ecb")
        .header("content-type", "application/xml")
        .header("authorization", format!("Bearer {token}"))
        .body(body)
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

/// **Nita 1 (transakcia):** import pisál viac riadkov bez transakcie —
/// zlyhanie uprostred nechalo polovičnú históriu. Fault injection:
/// `BEFORE INSERT` trigger zhodí INSERT na **poslednom** zázname
/// `ECB_DAILY` (EUR/HUF); trojica USD/JPY/CZK pred ním už bola
/// **commitnutá** (autocommit) — bez transakcie by tu zostala a test
/// padne na `COUNT = 3`. S transakciou (`currencies.rs`, vzor
/// `store.rs:1098` `create_channel`) Drop neodoslaného `tx` urobí
/// ROLLBACK a nesmie zostať **žiadny** riadok.
#[tokio::test]
async fn ecb_import_atomic_rolls_back_all_rows_on_mid_failure() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_acc, token) = make_admin_session(&shared, "f18b-atomic");

    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute(
                "CREATE TRIGGER wi152_fail_huf BEFORE INSERT ON fin_rate_history \
                 WHEN NEW.pair = 'EUR/HUF' \
                 BEGIN SELECT RAISE(ABORT, 'wi152-simulated-mid-import-failure'); END",
                [],
            )
            .expect("create fault-injection trigger");
    }

    let (status, text) = call_xml(&app, &token, Body::from(ECB_DAILY)).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{text}");
    assert!(
        text.contains("wi152-simulated-mid-import-failure"),
        "zlyhanie musí prísť zo SQLite (trigger uprostred zápisu), nie skôr: {text}"
    );
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_rate_history"),
        0,
        "zlyhanie uprostred nesmie zanechať ani jeden riadok — \
         bez transakcie by prvá trojica (EUR/USD, EUR/JPY, EUR/CZK) zostala commitnutá"
    );

    // Dôkaz **úplného** rollbacku (nie len „počet 0 hneď po chybe“):
    // trigger preč a ten istý súbor znova — keby bol čo i len jeden
    // riadok prežil, upsert by ho počítal ako update a `inserted < 4`.
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute("DROP TRIGGER wi152_fail_huf", [])
            .expect("drop fault-injection trigger");
    }
    let (status, resp) = call_raw(
        &app,
        Method::POST,
        "/m/finance/rates/ecb",
        Some(&token),
        Body::from(ECB_DAILY),
        "application/xml",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    assert_eq!(resp["inserted"], json!(4), "po rollbacke musí štvorica importovať ako nová: {resp}");
    assert_eq!(resp["updated"], json!(0), "{resp}");
}

/// **Nita 2 (strop tela):** telá nad `ECB_BODY_LIMIT_BYTES` (256 KiB)
/// dostanú 413 **existujúcim** kódom `payload_too_large` (WI 95,
/// api.rs:286) — nie nový kód; obálka hlási per-route strop, nie
/// globálny 2 MiB (vzor `finance_hex_body_limit.rs`). Pod stropom musí
/// realistiické referenčné telo prejsť až k handlerovi.
#[tokio::test]
async fn ecb_import_over_body_limit_is_413_payload_too_large() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_acc, token) = make_admin_session(&shared, "f18b-limit");

    // Nad stropom: limitná vrstva odmietne **skôr, než handler začne** —
    // obsah netreba ani držať v gramatike ECB.
    let over = "x".repeat(ECB_BODY_LIMIT_BYTES + 1);
    let (status, resp) = call_raw(
        &app,
        Method::POST,
        "/m/finance/rates/ecb",
        Some(&token),
        Body::from(over),
        "application/xml",
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{resp}");
    assert_eq!(
        resp["code"],
        json!("payload_too_large"),
        "413 musí ísť existujúcou WI 95 obálkou, nie novým kódom: {resp}"
    );
    assert_eq!(
        resp["limit_bytes"].as_u64(),
        Some(ECB_BODY_LIMIT_BYTES as u64),
        "obálka musí hlásiť strop ECB routy, nie globálny 2 MiB: {resp}"
    );
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_rate_history"),
        0,
        "413 od vrstvy nesmie napísať ani riadok"
    );

    // Pod stropom: vrstva prepustí a handler import skutočne urobí.
    // Fixtúra + XML komentár (platný `Misc` za koreňovým elementom,
    // parser skenuje len `<Cube`, komentár preskočí) na 4 KiB pod strop.
    let pad = ECB_BODY_LIMIT_BYTES - 4096 - ECB_DAILY.len() - "<!---->".len();
    let body = format!("{ECB_DAILY}<!--{}-->", "y".repeat(pad));
    assert_eq!(body.len(), ECB_BODY_LIMIT_BYTES - 4096);
    let (status, resp) = call_raw(
        &app,
        Method::POST,
        "/m/finance/rates/ecb",
        Some(&token),
        Body::from(body),
        "application/xml",
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "telo pod stropom musí prejsť až k handlerovi (import 4 kurzov): {resp}"
    );
    assert_eq!(resp["inserted"], json!(4), "{resp}");
}

/// **Stráž voľby stropu:** 256 KiB nie je magické číslo. Namerané
/// 2026-11-24 priamo z `www.ecb.europa.eu/stats/eurofxref/`:
/// `eurofxref-daily.xml` = 1 547 B, `eurofxref-hist-90days.xml` =
/// 97 747 B, `eurofxref-hist.xml` = 8 231 440 B. Strop musí pustiť
/// 90-dennú históriu s rezervou a musí ostať **pod** globálnym stropom
/// (sprísnenie, nie uvoľnenie); globálny strop tento MR nemení. Celá
/// história (8,2 MiB) neprešla ani pred týmto rezom — je nad globálnym
/// 2 MiB, takže sa ruší len to, čo rovnako nefungovalo.
#[test]
fn ecb_body_limit_is_measured_constant_not_magic() {
    const _: () = assert!(
        ECB_BODY_LIMIT_BYTES > 97_747,
        "90-denná história (97 747 B) musí stropom prejsť"
    );
    const _: () = assert!(
        ECB_BODY_LIMIT_BYTES < GLOBAL_BODY_LIMIT_BYTES,
        "per-route strop musí ostať pod globálnym — inak by routa dvíhala strop API"
    );
    const _: () = assert!(
        GLOBAL_BODY_LIMIT_BYTES == 2 * 1024 * 1024,
        "globálny strop sa týmto MR nesmie meniť"
    );
    // ~169x rezerva nad daily súborom (1 547 B) — strop je lacná obrana,
    // nie DMoSS: reálny denný súbor má pod stropom viac než dve rády priestoru.
    const _: () = assert!(
        ECB_BODY_LIMIT_BYTES / 1_547 > 100,
        "rezerva nad daily súborom (1 547 B) musí byť aspoň 100x"
    );
}
