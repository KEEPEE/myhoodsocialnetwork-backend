#![cfg(feature = "module-finance")]
//! **WI 310 (D-69):** kontraktové fixtúry pre dve rodiny rout, ktoré sú na
//! `main` integrálne otestované, ale **bez `contracts/` fixtúr** — bez nich
//! môže byť FE test roky v neporiadku a job `contracts` to nevšimne (porovnáva
//! len fixtúry, ktoré existujú). Táto karta fixtúry **publikuje**:
//!
//! 1. per-transakčné prílohy (WI 58 / F18g, handler
//!    `crates/node/src/modules/finance/rest_attachments.rs`),
//! 2. vrátenie importnej dávky (WI 300, handler
//!    `crates/node/src/modules/finance_import_undo.rs`).
//!
//! **Žiadna zmena správania, žiadna migrácia, žiadne nové kódy** —
//! `FIN_SCHEMA_VERSION` (20) a `FIN_PROJECTION_VERSION` (15) nedotknuté.
//! Fixtúry píše **test** (`UPDATE_CONTRACTS=1`), bez tohto premenného prostredia
//! porovnávajú byte-for-byte. Mechanizmus je kópia bloku
//! `finance_wi101_att_backup.rs:943-975` (ten je kópiou
//! `finance_f18c_accounts.rs`, D-69/D-74) a aliasovanie číselných hodnôt
//! `alias_num`/`alias_refs` je kópia `finance_wi276_payment_link.rs`.
//!
//! | fixtúra | čo pinuje (handler) |
//! |---|---|
//! | `media_upload.json` | `POST /media` raw bajty → 201 `{id,url,expires_at,hash}` (`media.rs:307-316`) |
//! | `attachment_add.json` | `POST …/transactions/{t}/attachments` → 201 ack `{op_id,seq,record_hash}` (`rest_attachments.rs:91`) |
//! | `attachments_list.json` | `GET …/transactions/{t}/attachments` → 200 `{items,count}` (`rest_attachments.rs:204`, polozázky `:187-199`) |
//! | `attachments_list_book.json` | `GET …/attachments?tx_id=` → ten istý obálkový tvar knižného zoznamu (`rest_attachments.rs:119`) |
//! | `attachment_remove.json` | `DELETE …/attachments/{a}` → 200 ack (`rest_attachments.rs:209-211`) |
//! | `attachment_remove_again.json` | druhý DELETE — idempotentný, len zdvihne `version` (`rest_attachments.rs:211`) |
//! | `import_undo.json` | `POST …/import/undo` → 200 `{book_id,batch,compensated,skipped_already_applied,targets}` (`finance_import_undo.rs:133-140`) |
//! | `import_undo_idempotent.json` | druhé undo → `compensated: 0`, `skipped_already_applied: N`, `targets: []` |
//! | `error_import_undo_batch_not_found.json` | neznáma dávka → 404 `code: import_batch_not_found` (`finance_import_undo.rs:70-81`) |
//! | `error_import_undo_has_dependents.json` | cudzia viazba → 409 `code: import_undo_has_dependents` |
//!
//! Chybová obálka `{error, code}` je `api.rs:330-345`. Peniaze sú na drôte
//! reťazce v minor jednotkách (D-35) — v týchto fixtúrach žiadne peniaze nie
//! sú; číselné polia (`size`, `version`, `count`, `seq`) sú JSON čísla presne
//! tak, ako ich vracia handler.
//!
//! **WI 311 (D-127):** k súboru pribudla stráž
//! `wi310_straz_undo_error_obalka_d127_bez_duplikacie_a_modul_prefixu` —
//! chybová obálka `import/undo` nesmie duplicovať menovitý kód ani niesť
//! interný prefix `modul: ` (fixtúry `error_import_undo_batch_not_found.json` a
//! `error_import_undo_has_dependents.json` boli pred opravou presne týmto
//! defektom, preto sú regenerované).
//!
//! **WI 321 (konvencia pomenovania):** tieto dve fixtúry boli jediné dve zo
//! 45 obálok `{code, error}`, ktoré **nemali** prefix `error_`. Prefix je to,
//! podľa čoho `ls contracts/finance/error_*` vôbec nie je úplný zoznam chybových
//! kontraktov, preto sú premenované a konvenciu odtiaľ drží stráž
//! `wi310_straz_nazvy_error_fixtur_drzia_prefix_error` v tomto súbore.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance::error_envelope;
// Scaffholding `.mmb` (D-134): knižnica exportu postaví platný SQLite `.mmb`
// zo syntetických doménových dát — tento súbor preto nepotrebuje MMEX
// schémové literály (D-143 clean-room).
use node::modules::finance_mmex_export::{
    write_mmb_v19, ExportAccount, ExportCategory, ExportCurrency, ExportPayee, ExportTxn,
    MmbExportData,
};
use node::store::Store;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (kópia vzora `finance_wi101_att_backup.rs` / `finance_f18g`) ---

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn media_dir(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("myhsn-wi310-{name}-media"))
}

fn router_with(shared: SharedStore, name: &str) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(media_dir(name)),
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
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 26).await.unwrap();
    let json: Value = if bytes.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(e) => panic!("nie JSON pre {method} {path} (status {status}): {e}"),
        }
    };
    (status, json)
}

/// `POST /media` — **raw bajty** (`application/octet-stream`, žiadny
/// multipart; handler `media.rs:235`). Vracia celý 201 objekt, nie len id —
/// fixtúra pinuje celú odpoveď.
async fn post_media_full(app: &axum::Router, token: &str, payload: &[u8]) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(Method::POST)
        .uri("/media")
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/octet-stream")
        .body(Body::from(payload.to_vec()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    let v: Value = serde_json::from_slice(&bytes).expect("media upload JSON");
    (status, v)
}

/// `POST` s **raw telom** (import `.mmb`, nie JSON) — vzor `finance_wi300`.
async fn post_raw(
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
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 26).await.unwrap();
    let json = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|e| panic!("nie JSON pre POST {path}: {e}"))
    };
    (status, json)
}

/// Založ knihu RESTom; vráti `(book_id, owner_hex, token)`.
async fn book(app: &axum::Router, shared: &SharedStore, name: &str) -> (String, [u8; 32], String) {
    let seed = seed_for(&format!("owner-{name}"));
    let (owner_id, token) = make_session(shared, &format!("owner-{name}"), &[&seed]);
    let (status, resp) = call(
        app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        Some(json!({"name": name, "template": "empty"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha: {resp}");
    (
        resp["book"]["book_id"].as_str().unwrap().to_string(),
        owner_id,
        token,
    )
}

// --- fixtúrovacia mechanika (kópia `finance_wi101_att_backup.rs:943-975`,
//     D-69/D-74; aliasy číselných hodnôt `alias_num`/`alias_refs` kópia
//     `finance_wi276_payment_link.rs`) ---------------------------------------

fn contracts_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../contracts/finance")
        .canonicalize()
        .unwrap_or_else(|_| {
            let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/finance");
            std::fs::create_dir_all(&p).expect("create contracts/finance");
            p
        })
}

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
    assert_eq!(old, want, "kontrakt {} sa líši od fixtureu (ak je zmena zámer, prepíš fixtures)", name);
}

/// Alias **číselnej** hodnoty pod kľúčom `key` (časové pečate, seq-time).
/// Vzor `finance_wi276_payment_link.rs:1068`: pár mieri na pretty-tvar
/// `"key": 1234`, čiže nenahrádza náhodné podreťazce inde v dokumente.
fn alias_num(key: &str, value: &str) -> (String, String) {
    (format!("\"{key}\": {value}"), format!("\"{key}\": \"<{key}>\""))
}

fn alias_refs(pairs: &[(String, String)]) -> Vec<(&str, &str)> {
    pairs.iter().map(|(real, alias)| (real.as_str(), alias.as_str())).collect()
}

// --- rodina 1: per-transakčné prílohy (WI 58 / F18g) ------------------------

/// Fixtúry `media_upload` → `attachment_add` → `attachments_list` →
/// `attachments_list_book` → `attachment_remove` → `attachment_remove_again`.
/// Každá fixtúra je **jedna odpoveď jednej routy**; id-like hodnoty idú cez
/// `normalize_json`, časové pečate cez `alias_num`, aby bola fixtúra
/// reprodukovateľná (druhý beh porovnáva, neprepisuje).
#[tokio::test]
async fn wi310_fixtury_d69_pertransakcne_prilohy() {
    let shared = store();
    let app = router_with(shared.clone(), "wi310-att");
    let (book_id, owner_id, token) = book(&app, &shared, "wi310-prilohy").await;

    // účet + transakcia (príloha sa viaže na transakciu — WI 58)
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(&token),
        Some(json!({"name": "Bežný účet", "type": "checking", "currency": "EUR"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "ucet: {body}");
    let account_id = body["account_id"].as_str().unwrap().to_string();
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({"account_id": account_id, "date": "2026-02-01", "amount": "10.00"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "transakcia: {body}");
    let tx_id = body["tx_id"].as_str().unwrap().to_string();

    // (1) POST /media — raw bajty, 201 {id,url,expires_at,hash} (media.rs:307-316)
    let blob: &[u8] = b"%PDF-1.4 myhsn wi310 contract fixture alfa\n";
    let (status, media) = post_media_full(&app, &token, blob).await;
    assert_eq!(status, StatusCode::CREATED, "media upload: {media}");
    let media_id = media["id"].as_str().unwrap().to_string();
    {
        let pairs: Vec<(String, String)> = vec![
            (media_id.clone(), "<media_id>".into()),
            alias_num("expires_at", media["expires_at"].as_i64().expect("expires_at").to_string().as_str()),
        ];
        write_or_compare("media_upload.json", &normalize_json(&media, &alias_refs(&pairs)));
    }

    // (2) POST …/transactions/{t}/attachments — JSON `NewAttachment`
    //     (`rest_attachments.rs:26-39`), 201 ack {op_id,seq,record_hash} (`:91`)
    let (status, add) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions/{tx_id}/attachments"),
        Some(&token),
        Some(json!({"media_id": media_id, "name": "faktura-alfa.pdf", "mime": "application/pdf"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "attachment_add: {add}");
    {
        let pairs: Vec<(String, String)> = vec![
            (add["op_id"].as_str().expect("op_id").to_string(), "<op_id>".into()),
            (add["record_hash"].as_str().expect("record_hash").to_string(), "<record_hash>".into()),
        ];
        write_or_compare("attachment_add.json", &normalize_json(&add, &alias_refs(&pairs)));
    }

    // attachment_id si uzol generuje sám (odpoveď ack ho nevracia) — čítame ho
    // z projekcie, presne ako to robí `finance_wi101_att_backup.rs:239-248`
    let attachment_id = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.read_conn()
            .query_row(
                "SELECT attachment_id FROM fin_attachment WHERE media_id = ?1",
                rusqlite::params![media_id],
                |r| r.get::<_, String>(0),
            )
            .expect("riadok fin_attachment po attachment_add")
    };

    // pomocné aliasy pre oba zoznamy
    let list_pairs = |resp: &Value| -> Vec<(String, String)> {
        let mut pairs: Vec<(String, String)> = vec![
            (book_id.clone(), "<book_id>".into()),
            (tx_id.clone(), "<tx_id>".into()),
            (media_id.clone(), "<media_id>".into()),
            (attachment_id.clone(), "<attachment_id>".into()),
            (to_hex(&owner_id), "<created_by>".into()),
        ];
        for item in resp["items"].as_array().expect("items") {
            if let Some(ts) = item["created_at"].as_i64() {
                pairs.push(alias_num("created_at", ts.to_string().as_str()));
            }
        }
        pairs
    };

    // (3) GET …/transactions/{t}/attachments — 200 {items,count}
    //     (`rest_attachments.rs:204`, polozázky `:187-199`)
    let (status, list) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions/{tx_id}/attachments"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "zoznam priloh: {list}");
    assert_eq!(list["count"], 1, "jedna priloha: {list}");
    write_or_compare("attachments_list.json", &normalize_json(&list, &alias_refs(&list_pairs(&list))));

    // (4) GET …/attachments?tx_id= — knižný zoznam filtrovaný na transakciu
    //     (`rest_attachments.rs:119`); ten istý obálkový tvar, iná dvere
    let (status, book_list) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/attachments?tx_id={tx_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "knižny zoznam priloh: {book_list}");
    assert_eq!(book_list["count"], 1, "jedna priloha: {book_list}");
    write_or_compare(
        "attachments_list_book.json",
        &normalize_json(&book_list, &alias_refs(&list_pairs(&book_list))),
    );

    // (5) DELETE …/attachments/{a} — 200 ack; D-09 trash, nie hard delete
    //     (`rest_attachments.rs:209-211`)
    let (status, rm) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/attachments/{attachment_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "attachment_remove: {rm}");
    {
        let pairs: Vec<(String, String)> = vec![
            (rm["op_id"].as_str().expect("op_id").to_string(), "<op_id>".into()),
            (rm["record_hash"].as_str().expect("record_hash").to_string(), "<record_hash>".into()),
        ];
        write_or_compare("attachment_remove.json", &normalize_json(&rm, &alias_refs(&pairs)));
    }

    // (6) druhý DELETE — idempotentný, len zdvihne `version` (`:211`); ack má
    //     iný `op_id`/`record_hash` a o jedno vyššie `seq`
    let (status, rm2) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/attachments/{attachment_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "attachment_remove druhy: {rm2}");
    {
        let pairs: Vec<(String, String)> = vec![
            (rm2["op_id"].as_str().expect("op_id").to_string(), "<op_id>".into()),
            (rm2["record_hash"].as_str().expect("record_hash").to_string(), "<record_hash>".into()),
        ];
        write_or_compare("attachment_remove_again.json", &normalize_json(&rm2, &alias_refs(&pairs)));
    }
    let version_after = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.read_conn()
            .query_row(
                "SELECT version FROM fin_attachment WHERE attachment_id = ?1",
                rusqlite::params![attachment_id],
                |r| r.get::<_, i64>(0),
            )
            .expect("riadok fin_attachment po druhom remove")
    };
    assert_eq!(version_after, 2, "druhy remove len zdvihne version (D-36)");
}

// --- rodina 2: vrátenie importnej dávky (WI 300) ----------------------------

/// Aliasy cieľov undo odpovede podľa typu operácie (`target_type` →
/// sémantický alias id). Druhý a ďalší rovnaký typ dostávajú príponu `_2`…
fn target_aliases(targets: &Value) -> Vec<(String, String)> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut pairs = Vec::new();
    for t in targets.as_array().expect("targets") {
        let tt = t["target_type"].as_str().expect("target_type").to_string();
        let id = t["target_id"].as_str().expect("target_id").to_string();
        let base = match tt.as_str() {
            "account_create" => "account_id",
            "category_create" => "category_id",
            "payee_create" => "payee_id",
            "txn_create" => "tx_id",
            other => other,
        };
        let n = counts.entry(tt.clone()).or_insert(0);
        *n += 1;
        let alias = if *n == 1 {
            format!("<{base}>")
        } else {
            format!("<{base}_{n}>")
        };
        pairs.push((id, alias));
    }
    pairs
}

/// Import cez REST: scaffholding `.mmb` sa napojí do **cudzej** knihy cez
/// `POST …/import/commit` — dávka teda vzniká tou istou dverami ako u klienta
/// a test nevkladá do tohto súboru MMEX schémové literály (D-143 clean-room).
async fn import_batch(app: &axum::Router, token: &str, mmb: &[u8], book_id: &str) -> String {
    let (status, resp) = post_raw(
        app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(token),
        mmb.to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "import commit: {resp}");
    resp["batch"].as_str().unwrap().to_string()
}

async fn undo(app: &axum::Router, book_id: &str, token: &str, batch: &str) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/import/undo"),
        Some(token),
        Some(json!({"batch_id": batch})),
    )
    .await
}

/// Zdrojová `.mmb` pre import: **scaffholding knižnicou exportu**
/// (`finance_mmex_export::write_mmb_v19`, D-134 — syntetický vstup, nie MMEX
/// fixtúra). Kostra je zhodná so scaffholdingom
/// `finance_wi300_mmex_import_undo.rs`: 1 účet, 1 kategória, 1 príjemca,
/// 2 transakcie → plán 5 operácií → 5 kompenzácií pri undo.
///
/// Prečo nie `GET …/export?format=mmb` z vlastnej knihy: pri prvom pokuse
/// sme zistili, že **náš export si náš import sám nevezme**, kým meno meny
/// nie je ISO 4217 kód — export píše `CURRENCYNAME` zobrazové meno ("Euro")
/// a importer ho overuje proti ISO zoznamu
/// (`mmex_currency_not_iso`, 400). Zistenie je hlásované na karte WI 310;
/// fixtúry undo ho nezapracúvajú, lebo nesúvisia s tvarom odpovede undo.
/// Scaffholding preto píše `CURRENCYNAME = "EUR"`.
fn scaffold_mmb_bytes(tag: &str) -> Vec<u8> {
    let dir = std::env::temp_dir().join(format!("myhsn-wi310-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("docasny adresar scaffholdingu");
    let path = dir.join("zdroj.mmb");
    let data = MmbExportData {
        book_name: "Zdroj WI310".to_string(),
        base_currency_id: Some(1),
        currencies: vec![ExportCurrency {
            id: 1,
            name: "EUR".into(),
            symbol: "EUR".into(),
            scale: 2,
            currency_type: "Fiat".into(),
        }],
        accounts: vec![ExportAccount {
            id: 1,
            name: "Bežný účet".into(),
            account_type: "Checking".into(),
            status: "Open".into(),
            currency_id: 1,
            initial_bal_minor: 0,
            initial_date: None,
            favorite: false,
            notes: None,
        }],
        categories: vec![ExportCategory { id: 1, name: "Jedlo".into(), active: true, parent_id: None }],
        payees: vec![ExportPayee { id: 1, name: "Pekáreň".into(), active: true, category_id: Some(1) }],
        txns: vec![
            ExportTxn {
                id: 1,
                account_id: 1,
                to_account_id: None,
                payee_id: Some(1),
                trans_code: "Deposit".into(),
                amount_minor: 150_000,
                to_amount_minor: 0,
                status: "unreconciled".into(),
                category_id: Some(1),
                date: "2026-01-06".into(),
                deleted_time: None,
                notes: None,
                splits: vec![],
            },
            ExportTxn {
                id: 2,
                account_id: 1,
                to_account_id: None,
                payee_id: Some(1),
                trans_code: "Withdrawal".into(),
                amount_minor: 1_250,
                to_amount_minor: 0,
                status: "unreconciled".into(),
                category_id: Some(1),
                date: "2026-01-05".into(),
                deleted_time: None,
                notes: None,
                splits: vec![],
            },
        ],
        ..Default::default()
    };
    write_mmb_v19(&path, &data).expect("scaffholding .mmb");
    std::fs::read(&path).expect("bajty scaffholdingu")
}

/// Fixtúry `import_undo` → `import_undo_idempotent` →
/// `import_undo_batch_not_found` → `import_undo_has_dependents`. Dávka vzniká
/// skutočným `import/commit` (scaffholding `.mmb`, D-134), undo beží cez
/// skutočné REST dvere — žiadna simulácia priamym SQL.
#[tokio::test]
async fn wi310_fixtury_d69_import_undo() {
    let shared = store();
    let app = router_with(shared.clone(), "wi310-undo");

    // zdroj: scaffholding `.mmb` (D-134) — dávka potom vznikne skutočným
    // `POST …/import/commit`
    let mmb = scaffold_mmb_bytes("wi310-mmb");
    assert!(
        mmb.starts_with(b"SQLite format 3\0"),
        "scaffholding .mmb musí byť SQLite súbor"
    );

    // (1) import do cudzej knihy + prvé undo — 200 s počtami a cieľmi
    //     (`finance_import_undo.rs:133-140`)
    let (book_id, _owner, token) = book(&app, &shared, "wi310-ciarel").await;
    let batch = import_batch(&app, &token, &mmb, &book_id).await;
    let (status, resp) = undo(&app, &book_id, &token, &batch).await;
    assert_eq!(status, StatusCode::OK, "undo: {resp}");
    assert!(resp["compensated"].as_u64().expect("compensated") > 0, "prvé undo kompenzuje: {resp}");
    assert_eq!(resp["skipped_already_applied"], 0, "prvé undo nepreskakuje: {resp}");
    {
        let mut pairs: Vec<(String, String)> = vec![
            (book_id.clone(), "<book_id>".into()),
            (batch.clone(), "<batch_id>".into()),
        ];
        pairs.extend(target_aliases(&resp["targets"]));
        write_or_compare("import_undo.json", &normalize_json(&resp, &alias_refs(&pairs)));
    }

    // (2) druhé undo — idempotencia: `compensated: 0`,
    //     `skipped_already_applied: N`, `targets: []` (kniznica `undo_import`,
    //     marker `fin_applied_op` pred appendom)
    let (status, resp2) = undo(&app, &book_id, &token, &batch).await;
    assert_eq!(status, StatusCode::OK, "druhe undo musi byt 200 no-op: {resp2}");
    assert_eq!(resp2["compensated"], 0, "druhe undo nic nekompenzuje: {resp2}");
    {
        let pairs: Vec<(String, String)> = vec![
            (book_id.clone(), "<book_id>".into()),
            (batch.clone(), "<batch_id>".into()),
        ];
        write_or_compare("import_undo_idempotent.json", &normalize_json(&resp2, &alias_refs(&pairs)));
    }

    // (3) neznáma dávka — 404 `import_batch_not_found`; `batch_id` je fixné
    //     UUID, takže text chyby je deterministický bez aliasovania
    //     (`finance_import_undo.rs:70-81`)
    const FAKE_BATCH: &str = "11111111-1111-4111-8111-111111111111";
    let (status, err) = undo(&app, &book_id, &token, FAKE_BATCH).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "neznama davka: {err}");
    assert_eq!(err["code"], "import_batch_not_found", "menovity kod: {err}");
    {
        let pairs: Vec<(String, String)> = vec![(book_id.clone(), "<book_id>".into())];
        write_or_compare(
            "error_import_undo_batch_not_found.json",
            &normalize_json(&err, &alias_refs(&pairs)),
        );
    }

    // (4) cudzia viazba — 409 `import_undo_has_dependents`: po commite pridáme
    //     pohyb **mimo** dávky, ktorý visí na účte dávky; guard beží pred
    //     prvým appendom, celá transakcia sa vráti
    let (book_c, _owner_c, token_c) = book(&app, &shared, "wi310-zavislost").await;
    let batch_c = import_batch(&app, &token_c, &mmb, &book_c).await;
    let (status, accounts) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_c}/accounts"),
        Some(&token_c),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "ucty po importe: {accounts}");
    let imported_account = accounts["items"][0]["account_id"]
        .as_str()
        .expect("uct davky")
        .to_string();
    let (status, dep) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_c}/transactions"),
        Some(&token_c),
        Some(json!({"account_id": imported_account, "date": "2026-02-01", "amount": "9.90"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "pohyb po importe: {dep}");
    let dependent_tx = dep["tx_id"].as_str().expect("tx_id").to_string();

    let (status, err) = undo(&app, &book_c, &token_c, &batch_c).await;
    assert_eq!(status, StatusCode::CONFLICT, "cudzia viazba: {err}");
    assert_eq!(err["code"], "import_undo_has_dependents", "menovity kod: {err}");
    {
        let pairs: Vec<(String, String)> = vec![
            (batch_c.clone(), "<batch_id>".into()),
            (dependent_tx.clone(), "<dependent_tx_id>".into()),
        ];
        write_or_compare(
            "error_import_undo_has_dependents.json",
            &normalize_json(&err, &alias_refs(&pairs)),
        );
    }
}

// --- rodina 3: stráž D-127 na chybovej obálke import/undo (WI 311) ---------

/// Jeden radec stráže: **status + pole `code` sedia** a `error` je jedna
/// veta bez interného prefixu a bez duplicácie kódu. Inšpirované testom
/// `reject_oreze_predponu_modul_d127` (`rest_accounts.rs:3055-3070`), ale
/// meria naväc: na ceste import/undo sa `modul: ` objavoval **uprostred**
/// (wrapper `{code}: ` + Display `modul: ` + vnútorná veta s kódom), preto
/// test kontroluje aj `contains`, nielen `starts_with`.
fn straz_obalka(
    ocekavany_status: StatusCode,
    kod: &str,
    status: StatusCode,
    resp: &Value,
    hlavna_veta: &str,
) {
    assert_eq!(status, ocekavany_status, "HTTP status pre {kod}: {resp}");
    assert_eq!(resp["code"], kod, "pole code pre {kod}: {resp}");
    let error = resp["error"].as_str().unwrap_or_default();
    // **WI 316 (N2 z verdiktu #3938):** doktrína D-127 má odteraz JEDNO
    // miesto — `error_envelope::import_envelope_violations`. Pred tým tu
    // stála polovica doktríny vlastnými asertmi (interný prefix, hlavička
    // kódu, `count <= 1`) a druhú polovicu mal
    // `finance_wi312_mmex_commit_error_envelope.rs` (`!error.contains(kod)`).
    // Zväzok oboch tvrdení je **prienik, nie priemer**: importová obálka
    // nesmie interný prefix nikde a menovitý kód v `error` ani raz. Ten
    // istý predicate prechádza celý kontrakt naraz vo
    // `wi316_straz_d127_vsetky_fixtovane_obalky`.
    let porusenia = error_envelope::import_envelope_violations(kod, error);
    assert!(
        porusenia.is_empty(),
        "D-127: import obálka porušená {porusenia:?}: {error}"
    );
    assert!(
        error.contains(hlavna_veta),
        "orezanie nesmie ušknúť informatívnu vetu z vnútornej vrstvy (WI 311): {error}"
    );
}

/// **WI 311 (D-127):** chybová obálka REST cesty `import/undo` nesmie
/// duplicovať menovitý kód ani niesť interný prefix `modul: `.
///
/// Meraná podoba pred opravou (fixtúra na maine, 130!198):
/// `error = "import_batch_not_found: modul: import_batch_not_found: davka …"`
/// — kód dvakrát, `modul: ` uprostred. Zdroj: wrapper v map_err
/// (`mmex_import.rs` `{code}: {detail}`) + vnútorná veta, ktorá už kód
/// nesie (`:1949`, `:2118`), + `StoreError::ModuleFailure` Display
/// (`store.rs:713`).
///
/// Kódy dosiahnuteľné REST dverami `import/undo` sú práve tieto tri;
/// `import_undo_ws_unsupported` REST obálku nemá — WS odmieta v
/// `finance::pre_append_check` (`finance.rs:4312`) a na REST ceste sa
/// nevyskytuje (merané: `undo_error` ho nemapuje, `pre_append_check`
/// volá len WS cesta). `book_not_found` sem nepatrí: to je slovník
/// rolovej brány (`require_manager`), nie obálka knižnice undo.
#[tokio::test]
async fn wi310_straz_undo_error_obalka_d127_bez_duplikacie_a_modul_prefixu() {
    let shared = store();
    let app = router_with(shared.clone(), "wi310-d127");

    // (1) 404 `import_batch_not_found` — neznáma dávka (fixné UUID,
    //     správa je deterministická bez aliasovania)
    let (book_id, _owner, token) = book(&app, &shared, "wi310-d127-neplatna").await;
    const FAKE_BATCH: &str = "11111111-1111-4111-8111-111111111111";
    let (status, resp) = undo(&app, &book_id, &token, FAKE_BATCH).await;
    straz_obalka(
        StatusCode::NOT_FOUND,
        "import_batch_not_found",
        status,
        &resp,
        "neexistuje",
    );

    // (2) 400 `import_undo_batch_required` — telo bez `batch_id`
    //     (handlerová chyba, `finance_import_undo.rs:105-111`)
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/import/undo"),
        Some(&token),
        Some(json!({})),
    )
    .await;
    straz_obalka(
        StatusCode::BAD_REQUEST,
        "import_undo_batch_required",
        status,
        &resp,
        "batch_id",
    );

    // (3) 409 `import_undo_has_dependents` — cudzia viazba mimo dávky
    //     (guard pred prvým appendom, knižnica `undo_import`)
    let mmb = scaffold_mmb_bytes("wi310-d127-mmb");
    let (book_c, _owner_c, token_c) = book(&app, &shared, "wi310-d127-cudzia").await;
    let batch_c = import_batch(&app, &token_c, &mmb, &book_c).await;
    let (status, accounts) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_c}/accounts"),
        Some(&token_c),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "ucty po importe: {accounts}");
    let imported_account = accounts["items"][0]["account_id"]
        .as_str()
        .expect("uct davky")
        .to_string();
    let (status, dep) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_c}/transactions"),
        Some(&token_c),
        Some(json!({"account_id": imported_account, "date": "2026-02-01", "amount": "9.90"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "pohyb po importe: {dep}");
    let (status, resp) = undo(&app, &book_c, &token_c, &batch_c).await;
    straz_obalka(
        StatusCode::CONFLICT,
        "import_undo_has_dependents",
        status,
        &resp,
        "nadväzuje",
    );
}

/// **WI 321 — konvencia pomenovania error fixtúr.**
///
/// Karta zmerala, že práve dve zo 45 obálok `{code, error}` **nemali** prefix
/// `error_`. Následok nie je kozmetický: `ls contracts/finance/error_*` potom
/// nie je úplný zoznam chybových kontraktov a človek, ktorý podľa toho grepu
/// hľadá, či nejaká chyba kontrakt má, dostane falošné „nie je“ (D-37, jeden
/// zdroj pravdy). Premenovať ich bez stráže by znamenalo, že o pol roka tam
/// budú dve ďalšie — presne takto to vzniklo aj teraz (WI 310).
///
/// **Čo táto stráž NIE JE:** je to linter dát, nie test správania. Vrátenie
/// handleru by ju nerozsvietilo; správanie drží `write_or_compare` (bytové
/// porovnanie s fixtúrou) a stráž WI 316. Konvencia pomenovania je však dátová
/// vlastnosť, tak patrí sem — a nie do `.gitlab-ci.yml`, kde by ju nikto
/// nečítal.
#[test]
fn wi310_straz_nazvy_error_fixtur_drzia_prefix_error() {
    let dir = contracts_dir();
    let mut obálky: Vec<String> = Vec::new();
    let mut iných_tvarov = 0usize;
    for entry in std::fs::read_dir(&dir).expect("contracts/finance je čitateľný adresár") {
        let path = entry.expect("položka adresára").path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("fixtúra sa dá prečítať");
        let hodnota: Value = serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("fixtúra {} nie je platný JSON: {e}", path.display()));
        let je_obálka = hodnota
            .as_object()
            .map(|o| o.contains_key("code") && o.contains_key("error"))
            .unwrap_or(false);
        let meno = path
            .file_name()
            .expect("súbor má meno")
            .to_string_lossy()
            .into_owned();
        if je_obálka {
            obálky.push(meno);
        } else {
            iných_tvarov += 1;
        }
    }
    // Protimedvedí assert: bez neho by stráž prešla aj vtedy, keď by adresár
    // bol prázdny alebo keby sa čítal zlý path.
    assert!(
        obálky.len() >= 40,
        "stráž je podozrivo prázdna: obálok je {}, iných tvarov {} — očakávam 40+ obálok, \
         niečo číta zlý adresár",
        obálky.len(),
        iných_tvarov
    );
    let bez: Vec<&String> = obálky.iter().filter(|n| !n.starts_with("error_")).collect();
    assert!(
        bez.is_empty(),
        "WI 321: error obálka bez prefixu `error_` → `ls contracts/finance/error_*` \
         nie je úplný zoznam chybových kontraktov. Nájdené: {bez:?} \
         (obálok {}, iných tvarov {})",
        obálky.len(),
        iných_tvarov
    );
}
