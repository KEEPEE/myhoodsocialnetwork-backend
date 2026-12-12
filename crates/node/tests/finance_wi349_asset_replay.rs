#![cfg(feature = "module-finance")]
//! WI 349 (F18k) **rez 2, časť B** — replay po reštarte uzla (N4 z review M2 #4759).
//!
//! Karta WI 349, rez 2B: uzol sa reštartuje (druhý `Store::open` na **tom
//! istom súbore** — precedent `finance_f18p_restore_rebuild.rs:776` a
//! `finance_backup_f18p.rs::temp_store`) a majetková projekcia MUSÍ ostať
//! identická: create → úprava (precenenie) → uzávera → kôš, a po reštarte
//! tie isté `asset_id`, `name`, sumy, `currency`, `closed_at`, `trashed_at`.
//! Druhý pár tvrdení patrí idempotencii: `fin_applied_op` nesmie dovoliť,
//! aby sa tá istá `op_id` aplikovala dvakrát — replay celého ledger kanála
//! (presne to, čo robí `rebuild_projection`, len **bez** wipe-u markerov)
//! je no-op a projekcia sa nepohne.
//!
//! Prečo je to testované **cez REST** a nie cez WS: 2A (`finance_wi349_asset_rest.rs`)
//! ukotvila REST ako dvere, ktoré klient reálne volá; replay stráža, že to,
//! čo REST napísal, prežije reštart procesu bez zmeny.
//!
//! Mutačný dôkaz (D-125.2), vykonaný pri vývoji: po reštarte sme nechali
//! **vymazať markery `fin_applied_op`** a replay spustili znova — zlyhal na
//! `UNIQUE constraint failed: fin_book.book_id` (SQLite 1555), lebo bez
//! markerov sa operácia logu skúsila aplikovať druhýkrát. Tvrdenie
//! „replay je no-op“ teda netvrdí prázdnu množinu: bez idempotencie by sa
//! tá istá `op_id` aplikovala znova. (Po zmeraní sme mutáciu vrátili.)

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::{to_hex, Envelope, Payload, RecordKind};
use node::api::SharedStore;
use node::modules::finance;
use node::store::Store;
use rusqlite::params;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery ---------------------------------------------------------------

/// File-based úložňa: reštart uzla znamená **druhý `Store::open` na tom
/// istom súbore**, takže test nemôže byť in-memory (in-memory DB umrie
/// spolu s prvým `Store`). Vzor: `finance_backup_f18p.rs::temp_store`.
fn file_store(tag: &str) -> (SharedStore, PathBuf) {
    let dir = std::env::temp_dir().join(format!("myhsn-wi349-replay-{}-{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let shared: SharedStore = Arc::new(Mutex::new(Store::open(&dir.join("myhsn.db")).unwrap()));
    (shared, dir)
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi349-replay-test-media")),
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

/// `(book_id, token)` — Vlastník knihy (rovnaký helper ako 2A).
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
    assert_eq!(status, StatusCode::CREATED, "kniha {name}: {resp}");
    (
        resp["book"]["book_id"].as_str().unwrap().to_string(),
        token,
    )
}

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, p, |r| r.get(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
}

/// Snímka **celej projekcie** majetku: všetkých 19 stĺpcov `fin_asset` ako
/// text, NULL viditeľný (`rusqlite::types::Value`-Debug). Porovnanie dvoch
/// takýchto snímok je tvrdenie „projekcia je identická“ — nie výber troch
/// polí, ktoré mi práve prešli.
fn asset_row(shared: &SharedStore, book_id: &str, asset_id: &str) -> Vec<(String, String)> {
    const COLS: [&str; 19] = [
        "asset_id", "name", "asset_type", "status", "currency", "currency_scale",
        "value_minor", "opened_on", "anchor_on", "closed_at", "account_id",
        "policy_mode", "policy_method", "annual_rate", "note", "created_at",
        "created_by", "version", "trashed_at",
    ];
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    COLS.iter()
        .map(|c| {
            let v: rusqlite::types::Value = s
                .read_conn()
                .query_row(
                    &format!("SELECT {c} FROM fin_asset WHERE book_id = ?1 AND asset_id = ?2"),
                    params![book_id, asset_id],
                    |r| r.get(0),
                )
                .unwrap_or_else(|e| panic!("stĺpec {c}: {e}"));
            (c.to_string(), format!("{v:?}"))
        })
        .collect()
}

/// Počet markerov `fin_applied_op` pre `op_id` — práve táto tabuľka drží
/// idempotenciu (`apply_op`: `INSERT OR IGNORE` → `seen == 0` → no-op).
fn applied_count(shared: &SharedStore, op_id: &str) -> i64 {
    q_i64(
        shared,
        "SELECT COUNT(*) FROM fin_applied_op WHERE op_id = ?1",
        &[&op_id.to_string()],
    )
}

/// ID ledger kanála knihy — `book_channel_id` je `pub(crate)`, test číta
/// tú istú vetu (vzor `finance_wi304_pointer_rowcount.rs::ledger_channel`).
fn ledger_channel(shared: &SharedStore, book_id: &str) -> [u8; 32] {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let raw: Vec<u8> = s
        .read_conn()
        .query_row(
            "SELECT id FROM channels WHERE name = ?1",
            params![format!("fin:{book_id}")],
            |r| r.get::<_, Vec<u8>>(0),
        )
        .unwrap();
    let mut a = [0u8; 32];
    a.copy_from_slice(&raw);
    a
}

/// **Replay ledger kanála** — presne tá istá práca, čo robí
/// `rebuild_projection` (čítanie logu, `Envelope::decode`, `parse_op_in`
/// v `Replay` režime, `apply_op` s pôvodným `record_hash`), len **bez**
/// wipe-u projekcie a markerov: testuje, že markery `fin_applied_op`
/// zabraňujú dvojitej aplikácii, nie že rebuild niečo postaví od nuly.
/// Vracia počet `fin.op` záznamov, ktoré replay prešiel.
fn replay_log(shared: &SharedStore, book_id: &str) -> usize {
    let channel = ledger_channel(shared, book_id);
    let log = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.channel_log(&channel).expect("log kanála")
    };
    let mut applied = 0;
    for (_epoch, _seq, raw) in &log {
        let env = Envelope::decode(raw).expect("záznam je obálka");
        if env.kind != RecordKind::FinOp {
            continue;
        }
        let op = match env.payload().expect("payload FinOp") {
            Payload::FinOp { op } => op,
            _ => continue,
        };
        let parsed = finance::parse_op_in(&op, finance::ParseMode::Replay)
            .expect("operácia v prijatom logu musí ísť parsovať v Replay režime");
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::apply_op(s.read_conn(), &parsed, &env.hash())
            .expect("replay tej istej op_id musí byť no-op (fin_applied_op)");
        applied += 1;
    }
    applied
}

// =============================================================================

/// **Reštart uzla nič nestratí a replay nic nedvójnásobí** (N4 z review M2
/// #4759): create → precenenie → uzávera → kôš cez REST; druhý `Store::open`
/// na tom istom súbore; projekcia (všetky stĺpce `fin_asset`) je po reštarte
/// bajt-od-bajtu tá istá aj cez REST detail; replay celého logu je no-op a
/// `fin_applied_op` drží práve jeden marker na `op_id`.
#[tokio::test]
async fn wi349c_replay_po_restarte_projekcia_identicka_a_op_id_nedvaji_dvakrat() {
    let (shared, dir) = file_store("restart");
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi349-restart").await;
    let assets = format!("/m/finance/books/{book_id}/assets");

    // --- 1) create (REST) --------------------------------------------------
    let (status, ack) = call(
        &app,
        Method::POST,
        &assets,
        Some(&token),
        Some(json!({
            "name": "Diamant",
            "asset_type": "jewellery",
            "currency": "EUR",
            "value_minor": 1000000,
            "opened_on": "2024-01-01",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create: {ack}");
    let asset_id = ack["asset_id"].as_str().expect("asset_id").to_string();
    let op_create = ack["op_id"].as_str().expect("op_id create").to_string();

    // --- 2) úprava: precenenie (dvojica `value_minor` + `anchor_on`) -------
    let (status, ack) = call(
        &app,
        Method::PUT,
        &format!("{assets}/{asset_id}"),
        Some(&token),
        Some(json!({"value_minor": 1250000, "anchor_on": "2025-06-01"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "precenenie: {ack}");
    let op_update = ack["op_id"].as_str().expect("op_id update").to_string();

    // --- 3) uzávera: `closed_at` nesie operácia (D-35), nie hodiny ---------
    let (status, ack) = call(
        &app,
        Method::PUT,
        &format!("{assets}/{asset_id}"),
        Some(&token),
        Some(json!({"status": "closed", "closed_at": "2026-01-31"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "uzávera: {ack}");

    // --- 4) kôš: dátum nesie operácia (?on=), nie hodiny uzla (D-35) -------
    let (status, ack) = call(
        &app,
        Method::DELETE,
        &format!("{assets}/{asset_id}?on=2026-02-01"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "kôš: {ack}");
    let op_trash = ack["op_id"].as_str().expect("op_id trash").to_string();

    // --- snímka PRED reštartom: SQL projekcia + REST detail ----------------
    let before_sql = asset_row(&shared, &book_id, &asset_id);
    let (status, before_rest) = call(
        &app,
        Method::GET,
        &format!("{assets}/{asset_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "detail pred reštartom: {before_rest}");
    // kontrola, že snímka skutočne zachytila všetky štyri fázy — inak by
    // „identická po reštarte“ mohla znamenať „identická s polovičným stavom“.
    // V TABULI je `value_minor` INTEGER (STRICT) — reťazec je len na drôte
    // (D-68), snímka je zo SQL, nie z HTTP.
    let field = |name: &str| {
        before_sql
            .iter()
            .find(|(c, _)| c == name)
            .map(|(_, v)| v.clone())
            .expect("stĺpec v snímke")
    };
    assert_eq!(field("value_minor"), "Integer(1250000)", "precenenie v snímke: {before_sql:?}");
    assert_eq!(field("closed_at"), r#"Text("2026-01-31")"#, "uzávera v snímke: {before_sql:?}");
    assert_eq!(field("trashed_at"), r#"Text("2026-02-01")"#, "kôš v snímke: {before_sql:?}");
    // create=1 a každá ďalšia operácia (precenenie, uzávera, kôš) zdvihne
    // verziu — 4 operácie = verzia 4
    assert_eq!(field("version"), "Integer(4)", "štyri operácie = verzia 4: {before_sql:?}");

    // markery idempotencie pred reštartom: práve jeden na op_id
    let all_ops: [&String; 3] = [&op_create, &op_update, &op_trash];
    for op_id in &all_ops {
        assert_eq!(applied_count(&shared, op_id), 1, "marker pred reštartom: {op_id}");
    }

    // --- 5) REŠTART: zahodíme Store (a router) a otvoríme TEN ISTÝ súbor --
    drop(app);
    drop(shared);
    let shared2: SharedStore =
        Arc::new(Mutex::new(Store::open(&dir.join("myhsn.db")).expect("druhý Store::open")));
    let app2 = router_with(shared2.clone());

    // --- 6) projekcia po reštarte je IDENTICKÁ (SQL aj REST) ---------------
    let after_sql = asset_row(&shared2, &book_id, &asset_id);
    assert_eq!(
        after_sql, before_sql,
        "projekcia fin_asset sa reštartom nesmie pohnúť (asset_id, name, sumy, currency, closed_at, trashed_at)"
    );
    // relácia prežila reštart (session je v DB) — klient vidí tú istú projekciu
    let (status, after_rest) = call(
        &app2,
        Method::GET,
        &format!("{assets}/{asset_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "detail po reštarte: {after_rest}");
    assert_eq!(after_rest, before_rest, "REST projekcia po reštarte je identická");
    // peniaze stále reťazec minor units (D-35) — reštart nesmie zmeniť typ
    assert!(after_rest["value_minor"].is_string(), "peniaze ako reťazec aj po reštarte: {after_rest}");
    assert_eq!(after_rest["closed_at"], json!("2026-01-31"), "closed_at po reštarte: {after_rest}");
    assert_eq!(after_rest["trashed_at"], json!("2026-02-01"), "trashed_at po reštarte: {after_rest}");

    // --- 7) replay celého logu: tá istá op_id sa znova NEAPLIKUJE ----------
    let replayed = replay_log(&shared2, &book_id);
    assert!(replayed >= 4, "log nesie aspoň 4 fin.op (book + 3 mutácie majetku): {replayed}");
    // projekcia sa replayom nepohla (žiadna druhá aplikácia)
    let after_replay_sql = asset_row(&shared2, &book_id, &asset_id);
    assert_eq!(after_replay_sql, before_sql, "replay nesmie pohnúť projekciou (verzia, sumy, kôš)");
    // a markery sú stále práve jeden na op_id — `fin_applied_op` nedovolil duplikát
    for op_id in &all_ops {
        assert_eq!(applied_count(&shared2, op_id), 1, "fin_applied_op nesmie niesť duplikát op_id {op_id}");
    }
    // riadok je stále práve jeden — keby sa `asset_create` aplikoval znova,
    // narazil by na PK (book_id, asset_id) a replay by zlyhal už v kroku 7
    assert_eq!(
        q_i64(
            &shared2,
            "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1",
            &[&book_id]
        ),
        1,
        "replay nepridal druhý riadok"
    );
}
