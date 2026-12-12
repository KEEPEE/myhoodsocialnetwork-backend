#![cfg(feature = "module-finance")]
//! WI 349 (F18k) **rez 2, časť B** — kontraktové fixtúry asset REST (D-69).
//!
//! Karta WI 349, rez 2B: fixtúry pre päť asset-ciest z rezu 2A
//! (`GET|POST …/assets`, `GET|PUT|DELETE …/assets/{a}`). Tvar fixtúr
//! **neprepisujeme z karty** — píše ich živý handler: test bez
//! `UPDATE_CONTRACTS=1` porovnáva bajt od bajtu (`write_or_compare`),
//! s `UPDATE_CONTRACTS=1` prepíše (lokálne, pri zmene kontraktu).
//! Presne tento vzor drží `finance_wi276_payment_link.rs::wi291_kontraktove_fixtury_payment_link_d69`
//! a `finance_f18c_accounts.rs::kontraktove_fixtures_d69` — pomôcky sa
//! kopírujú, lebo každý integračný test je vlastný crate.
//!
//! Pokrytie (karta rez 2B, výčet (a)–(e)):
//! * (a) `asset_create.json` — 201 ack create (tvar odpovede: `op_id`,
//!   `seq`, `record_hash`, `asset_id`) a `asset_detail.json` — 200 detail,
//!   kde sú peniaze **reťazec minor units** + `currency` + `currency_scale`
//!   (D-35/D-68, review M2 #4759); `annual_rate` reťazec (skladovaný TEXT).
//! * (b) `error_asset_unknown_field.json` — 422 `unknown_field`: neznámy
//!   kľúč v tele je hlasný strojový kód (WI 149/162, `CodedJson`),
//!   nie plain-text od axumu.
//! * (c) `error_asset_name_exists.json` — 409 `asset_name_exists`: živý
//!   unikát `fin_asset_name_live` (bez ohľadu na veľkosť písmen).
//!   (`asset_exists` cez REST vytvoriť nemožno — `asset_id` generuje uzol,
//!   karta pripúšťa jeden z dvoch kódov.)
//! * (d) `error_asset_not_found.json` — 404 `asset_not_found` na detaili
//!   riadku, ktorý nikdy neexistoval.
//! * (e) `error_asset_currency_mismatch.json` — 422 `asset_currency_mismatch`:
//!   majetok viazaný na majetkový účet v inej mene (brána
//!   `assets::check_account_ref`).
//!
//! Jedna fixtúra = jeden strojový kód; veta sa pinuje len ako ilustrácia,
//! kľúč pre klienta je pole `code` (D-127). Nestále hodnoty (UUID, hex-id,
//! wall-clock `created_at`, `record_hash`) sa aliasujú — mená kľúčov, TYPY
//! (`value_minor` je na drôte **reťazec**) a strojové kódy aliasované nie sú:
//! presne tie sa týmto kontraktom strážia.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (kopírované z `finance_wi349_asset_rest.rs`, rez 2A) ----------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi349-contracts-test-media")),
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

/// Deterministické semeno z názvu — inak si dva účty založia ten istý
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

/// `(book_id, token, owner_hex)` — Vlastník knihy. `owner_hex` treba
/// aliasovať v `created_by` (fixtúra sa nesmie meniť pri každom behu).
async fn book(
    app: &axum::Router,
    shared: &SharedStore,
    name: &str,
) -> (String, String, String) {
    let seed = seed_for(&format!("book-{name}"));
    let (owner_id, token) = make_session(shared, &format!("owner-{name}"), &[&seed]);
    let (status, resp) = call(
        app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        Some(json!({"name": name, "template": "empty"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha {name}: {resp}");
    (
        resp["book"]["book_id"].as_str().unwrap().to_string(),
        token,
        to_hex(&owner_id),
    )
}

// --- kontraktové fixtúry (D-69): copy pomôcok z `finance_wi276_payment_link.rs` ---

fn contracts_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../contracts/finance")
        .canonicalize()
        .unwrap_or_else(|_| {
            // pri prvej generácii adresár ešte existuje, ale nech je istý
            let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/finance");
            std::fs::create_dir_all(&p).expect("create contracts/finance");
            p
        })
}

/// Normalizácia: nahradí nestále id/pečiatky za zástupné mená, aby sa fixture
/// dal diffovať. Nič iné nesiaha — mená kľúčov, TYPY a hodnoty zostávajú tak,
/// ako ich uzol poslal (D-68: `value_minor` reťazec sa nesmie „normalizovať“).
fn normalize_json(v: &Value, ids: &[(&str, &str)]) -> Value {
    let s = serde_json::to_string_pretty(v).expect("serializacia");
    let mut s = s;
    for (real, alias) in ids {
        s = s.replace(real, alias);
    }
    serde_json::from_str(&s).expect("normalizovany json je platny")
}

fn write_or_compare(name: &str, got: &Value) {
    let path = contracts_dir().join(name);
    let want = serde_json::to_string_pretty(got).expect("pretty json") + "\n";
    if std::env::var("UPDATE_CONTRACTS").is_ok() {
        std::fs::write(&path, &want).expect("zapis fixture");
        return;
    }
    let old = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("chýba kontraktový fixture {} — spusti UPDATE_CONTRACTS=1", path.display()));
    assert_eq!(old, want, "kontrakt {} sa líši od fixtureu (ak je zmena zámer, prepíš fixtures a zosynchronizuj FE kópiu)", name);
}

/// Zostaví požičaný `(reálna hodnota, alias)` slice z vlastnených pairov, aby
/// `normalize_json` mohol reťazce požičať bez kopírovania.
fn alias_refs(pairs: &[(String, String)]) -> Vec<(&str, &str)> {
    pairs.iter().map(|(real, alias)| (real.as_str(), alias.as_str())).collect()
}

/// Alias pre number-poľo typu `created_at`: reťazec sa vkladá už s kľúčom, aby
/// normalizovaný súbor zostal platný JSON (rovnaký trik ako `restore_book.json`).
fn alias_num(key: &str, value: &str) -> (String, String) {
    (format!("\"{key}\": {value}"), format!("\"{key}\": \"<{key}>\""))
}

// =============================================================================
// (a)–(e) fixtúry asset REST — generované zo SKUTOČNÉHO volania handleru
// =============================================================================

#[tokio::test]
async fn wi349c_fixtury_asset_rest_d69() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, owner_hex) = book(&app, &shared, "wi349c-fixtury").await;
    let assets = format!("/m/finance/books/{book_id}/assets");

    // --- (a1) 201 create: ack obálka (op_id, seq, record_hash, asset_id) ----
    // Peniaze v TELE sú integer minor units (M2 #4759); na drôte odpovede
    // ich ukazuje detail (a2) ako reťazec. `seq` je poradie z pečiatky uzla
    // (D-25): book_create=1, tento create=2 — deterministické, lebo
    // odmietnuté operácie append zrolujú a seq nespotrebujú (D-37).
    let body = json!({
        "name": "Byt 3+1",
        "asset_type": "real_estate",
        "currency": "EUR",
        "value_minor": 15000000,
        "opened_on": "2024-05-01",
        "policy_mode": "appreciates",
        "policy_method": "compound",
        "annual_rate": "0.055",
        "note": "tehlovka, kolaudacia 1974",
    });
    let (status, ack) = call(&app, Method::POST, &assets, Some(&token), Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "create fixture: {ack}");
    let asset_id = ack["asset_id"].as_str().expect("asset_id").to_string();
    assert!(
        ack["op_id"].is_string() && ack["seq"].is_number() && ack["record_hash"].is_string(),
        "ack nesie potvrdenie appendu: {ack}"
    );
    {
        let pairs: Vec<(String, String)> = vec![
            (asset_id.clone(), "<asset_id>".into()),
            (ack["op_id"].as_str().expect("op_id").to_string(), "<op_id>".into()),
            (ack["record_hash"].as_str().expect("record_hash").to_string(), "<record_hash>".into()),
        ];
        write_or_compare("asset_create.json", &normalize_json(&ack, &alias_refs(&pairs)));
    }

    // --- (a2) 200 detail: peniaze ako REŤAZCE minor units (D-35/D-68) -------
    let (status, detail) = call(
        &app,
        Method::GET,
        &format!("{assets}/{asset_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "detail fixture: {detail}");
    // D-68/M2 #4759: `value_minor` je na drôte reťazec, NIE JSON číslo —
    // fixtúra to pinuje typom, nie len hodnotou.
    assert!(detail["value_minor"].is_string(), "peniaze musia byť reťazec: {detail}");
    assert!(detail["annual_rate"].is_string(), "sadzba (TEXT z rezu 1) je reťazec: {detail}");
    assert!(detail["currency_scale"].is_number(), "scale je číslo, nie peniaze: {detail}");
    {
        let pairs: Vec<(String, String)> = vec![
            (asset_id.clone(), "<asset_id>".into()),
            (owner_hex.clone(), "<created_by>".into()),
            alias_num(
                "created_at",
                detail["created_at"].as_i64().expect("created_at").to_string().as_str(),
            ),
        ];
        write_or_compare("asset_detail.json", &normalize_json(&detail, &alias_refs(&pairs)));
    }

    // --- (b) 422 unknown_field: neznámy kľúč v tele = hlasný strojový kód ---
    // `CodedJson` + `deny_unknown_fields` (WI 149/162/330): plain-text od
    // axumu nesmie uniknúť, klient sa rozhoduje podľa poľa `code` (D-127).
    let mut bad = json!({
        "name": "Auto Škoda",
        "asset_type": "vehicle",
        "currency": "EUR",
        "value_minor": 4200000,
        "opened_on": "2023-03-10",
    });
    bad["farba"] = json!("modra");
    let (status, e) = call(&app, Method::POST, &assets, Some(&token), Some(bad)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "farba v tele: {e}");
    assert_eq!(e["code"], "unknown_field", "strojový kód: {e}");
    write_or_compare("error_asset_unknown_field.json", &e);

    // --- (c) 409 asset_name_exists: živý unikát mena (bez ohľadu na veľkosť)
    // `fin_asset_name_live` (assets.rs). `asset_exists` cez REST vyvolať
    // nemožno — `asset_id` generuje uzol a telo ho neprijíma (2A), karta
    // rez 2B pripúšťa jeden z oboch kódov.
    let (status, e) = call(
        &app,
        Method::POST,
        &assets,
        Some(&token),
        Some(json!({
            "name": "byt 3+1", // menšie písmená — unikát je lower(name)
            "asset_type": "vehicle",
            "currency": "EUR",
            "value_minor": 1,
            "opened_on": "2024-05-01",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "dvojité meno: {e}");
    assert_eq!(e["code"], "asset_name_exists", "strojový kód: {e}");
    write_or_compare("error_asset_name_exists.json", &e);

    // --- (d) 404 asset_not_found: detail riadku, ktorý nikdy neexistoval ---
    // Fixné UUID: uzol ho negeneruje, takže veta je deterministická bez
    // aliasovania (rovnaký trik ako FAKE_LINK vo wi291).
    const FAKE_ASSET: &str = "00000000-0000-4000-8000-0000000000dd";
    let (status, e) = call(&app, Method::GET, &format!("{assets}/{FAKE_ASSET}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "neexistujúci majetok: {e}");
    assert_eq!(e["code"], "asset_not_found", "strojový kód: {e}");
    write_or_compare("error_asset_not_found.json", &e);

    // --- (e) 422 asset_currency_mismatch: majetok ≠ mena viazaného účtu ----
    // Brána `assets::check_account_ref`: účet musí byť majetkový (`type =
    // "asset"`) a v tej istej mene ako majetok. Majetkový účet EUR + majetok
    // CZK = 422. Účet je appendnutý pred týmto volaním, ale odmietnutý
    // create nič neappende (D-37), takže `seq` vyššie ostáva platné.
    let (status, acc) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(&token),
        Some(json!({"name": "Majetok EUR", "type": "asset", "currency": "EUR"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "majetkový účet: {acc}");
    let acc_id = acc["account_id"].as_str().expect("account_id").to_string();
    let (status, e) = call(
        &app,
        Method::POST,
        &assets,
        Some(&token),
        Some(json!({
            "name": "Lod CZK",
            "asset_type": "other",
            "currency": "CZK",
            "value_minor": 100000,
            "opened_on": "2024-05-01",
            "account_id": acc_id,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "CZK majetok na EUR účte: {e}");
    assert_eq!(e["code"], "asset_currency_mismatch", "strojový kód: {e}");
    // Veta mení účet menom, nie id — alias nie je potrebný; `account_id` sa
    // do obálky nedostane a fixtúra tak neprezrádza UUID.
    write_or_compare("error_asset_currency_mismatch.json", &e);
}
