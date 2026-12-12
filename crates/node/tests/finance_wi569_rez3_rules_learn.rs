//! **WI 569 rez 3 (MYHSN-102):** učenie z opráv importu — AC #7135 rez 3.
//!
//! Rez 1 (`finance_wi569_rules_store.rs`) meral úložisko + REST API,
//! rez 2 (`finance_wi569_rez2_rules_apply.rs`) aplikáciu pri importe.
//! Tento súbor meria rez 3: keď používateľ v náhľade importu zmení
//! príjemcu/kategóriu riadku (`row_overrides` v obálke commitu), vznikne
//! alebo aktualizuje sa `learned` pravidlo (vzor = najvýznamnejšia
//! časť popisu — prvé slovo s dĺžkou ≥ 3 z normalizovaného textu
//! príjemcu, fallback poznámky).
//!
//! Tvrdenia súboru:
//!
//! 1. **oprava → learned pravidlo** — `rule_create` v importovom pláne
//!    (`source: learned`), nie priamy INSERT: operácie v logu prežijú
//!    rebuild projekcie a dorazia do ostatných uzlov (poznámka (1)
//!    #7189 — „aby sa uzly nerozišli");
//! 2. **idempotencia** — rovnaká oprava 2× (rôzne dávky) = 1 pravidlo
//!    (DB dedup v `plan_correction`: rovnaký vzor aj cieľ → skip);
//! 3. **manual sa nikdy neprepíše** — manual pravidlo s rovnakým
//!    vzorom blokuje učenie (AC);
//! 4. **náhrada cieľa** — learned s rovnakým vzorom a iným cieľom →
//!    `rule_delete` (kôš) + `rule_create` (nový cieľ); undo má obe
//!    inverzie čisté (`rule_create` → tvrdé zmazanie, `rule_delete` →
//!    `enabled = 1, version - 1`);
//! 5. **`remember`** — default true (AC: „predvolene zapnutá");
//!    `remember: false` nepoučí, ale opravu aplikuje;
//! 6. **oprava prežíva nad riadkom** — explicitný truth používateľa
//!    vyhráva nad bankovým textom riadku aj nad pravidlom;
//! 7. **neznámy riadok v `row_overrides`** = chyba obálky (400
//!    `import_commit_envelope_invalid`), nie chyba riadku;
//! 8. **in-plan dedup** — dve opravy rovnakého vzoru v jednej dávke
//!    vyhrá prvá (1 pravidlo);
//! 9. **`rule_matches` v náhľade** — AC #7135 rez 2 medzera: „náhľad
//!    nanečisto ukáže, ktoré pravidlo sa použilo" (aditívne pole,
//!    fixtúry `csv_import_preview.json` / `csv_import_commit.json`
//!    aktualizované vedome — `UPDATE_CONTRACTS=1`);
//! 10. **undo dávky** — learned pravidlá dávky sa kompenzujú (`UNDO_TARGET_TYPES`: `rule_create`/`rule_delete`);
//! 11. **round-trip (DoD)** — import s opravou → learned; druhý import s rovnakým popisom → pravidlo vyplní príjemcu + `use_count` +1;
//! 12. **spätná kompatibilita** — commit bez `row_overrides` sa nemení (`rules_learned: 0`).
//!
//! Helpery sú vedome duplikované z `finance_wi569_rez2_rules_apply.rs` —
//! rovnaký vzor: jeden rozbitý súbor sa nestáva zámienkou na zrušenie
//! stráže druhého.
#![cfg(feature = "module-finance")]

use axum::body::Body;
use axum::http::{Method, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance::payee_rules;
use node::store::Store;
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi569r3-media")),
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
        .expect("systémové hodiny")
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
    let mut builder = axum::http::Request::builder()
        .method(method.clone())
        .uri(path);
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
    let bytes = axum::body::to_bytes(resp.into_body(), 32 * 1024 * 1024)
        .await
        .unwrap()
        .to_vec();
    let json: Value = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|e| panic!("nie JSON pre {method} {path} (status {status}): {e}"))
    };
    (status, json)
}

/// Deterministické semeno z názvu (FNV-1a) — rovnaký vzor ako v
/// `finance_wi569_rez2_rules_apply.rs`.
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

/// Založ knihu RESTom; vráti `(book_id, owner_token)`.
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

async fn make_account(app: &axum::Router, token: &str, book_id: &str) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(token),
        Some(json!({"name": "Bežný účet", "type": "checking", "currency": "EUR"})),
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
) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/categories"),
        Some(token),
        Some(json!({"name": name, "kind": "expense"})),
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

/// Pravidlo cez REST (manual; REST `learned` zámerne odmieta — vid
/// `finance_wi569_rules_store.rs`). Vráti `rule_id`.
async fn make_rule(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    body: Value,
) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/rules"),
        Some(token),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "pravidlo: {resp}");
    resp["rule_id"].as_str().unwrap().to_string()
}

/// `learned` pravidlo priamo v DB — pre testy, ktoré potrebujú learned
/// vstup bez produkčnej cesty (rez 3 ju otvára, ale fixture dáva vstupu
/// jasnejšie než import).
#[allow(dead_code)]
fn insert_learned_rule(
    shared: &SharedStore,
    book_id: &str,
    rule_id: &str,
    pattern: &str,
    payee_id: Option<&str>,
    category_id: Option<&str>,
) {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .execute(
            "INSERT INTO fin_rule (rule_id, book_id, pattern, payee_id, category_id, \
             priority, enabled, source, use_count, created_at, updated_at, version) \
             VALUES (?1, ?2, ?3, ?4, ?5, 0, 1, 'learned', 0, ?6, ?6, 1)",
            rusqlite::params![rule_id, book_id, pattern, payee_id, category_id, now() as i64],
        )
        .expect("insert learned rule");
}

/// Jeden riadok pravidla z DB:
/// `(rule_id, pattern, source, enabled, version, payee_id, category_id)`.
type RuleRow = (String, String, String, bool, i64, Option<String>, Option<String>);

/// Všetky pravidlá knihy priamo z DB.
fn rule_rows(shared: &SharedStore, book_id: &str) -> Vec<RuleRow> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let mut stmt = s
        .read_conn()
        .prepare(
            "SELECT rule_id, pattern, source, enabled, version, payee_id, category_id \
             FROM fin_rule WHERE book_id = ?1 ORDER BY rule_id",
        )
        .expect("prepare");
    let rows = stmt
        .query_map([book_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)? != 0,
                r.get::<_, i64>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
            ))
        })
        .expect("query");
    rows.collect::<rusqlite::Result<Vec<_>>>().expect("rows")
}

/// `use_count` + `enabled` pravidla priamo v DB.
fn rule_stats(shared: &SharedStore, book_id: &str, rule_id: &str) -> (i64, bool) {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(
            "SELECT use_count, enabled FROM fin_rule WHERE book_id = ?1 AND rule_id = ?2",
            rusqlite::params![book_id, rule_id],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)? != 0)),
        )
        .optional()
        .expect("query")
        .unwrap_or_else(|| panic!("pravidlo {rule_id} neexistuje"))
}

type WrittenTxn = (String, i64, String, Option<String>, Option<String>);

fn written_txns(shared: &SharedStore, book_id: &str) -> Vec<WrittenTxn> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let mut stmt = s
        .read_conn()
        .prepare(
            "SELECT date, amount, note, payee_id, category_id FROM fin_transaction \
             WHERE book_id = ?1 ORDER BY date, amount",
        )
        .expect("prepare");
    let rows = stmt
        .query_map([book_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
            ))
        })
        .expect("query");
    rows.collect::<rusqlite::Result<Vec<_>>>().expect("rows")
}

/// Obálka CSV commitu — rovnaký tvar ako `finance_wi345_csv_import_commit.rs`.
fn envelope(csv: &str, account_id: &str) -> Value {
    json!({
        "file": to_hex(csv.as_bytes()),
        "account_id": account_id,
        "delimiter": ";",
        "decimal_sep": ",",
    })
}

/// Obálka s opravami riadkov (WI 569 rez 3).
fn envelope_overrides(csv: &str, account_id: &str, overrides: Value) -> Value {
    let mut env = envelope(csv, account_id);
    env["row_overrides"] = overrides;
    env
}

async fn commit(app: &axum::Router, token: &str, book_id: &str, body: Value) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(token),
        Some(body),
    )
    .await
}

async fn undo(app: &axum::Router, token: &str, book_id: &str, batch_id: &str) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/import/undo"),
        Some(token),
        Some(json!({"batch_id": batch_id})),
    )
    .await
}

/// Obálka náhľadu — bez `account_id` (náhľad nemá cieľový účet).
fn envelope_preview(csv: &str) -> Value {
    json!({
        "file": to_hex(csv.as_bytes()),
        "delimiter": ";",
        "decimal_sep": ",",
    })
}

async fn preview(app: &axum::Router, token: &str, book_id: &str, body: Value) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/import/preview"),
        Some(token),
        Some(body),
    )
    .await
}

/// Kniha s účtom (EUR, skala 2), kategóriou `Jedlo` a príjemcom `Tesco`.
struct Setup {
    book_id: String,
    token: String,
    account_id: String,
    jedlo: String,
    tesco: String,
}

async fn setup(shared: &SharedStore, app: &axum::Router, user: &str) -> Setup {
    let (book_id, token) = book(app, shared, user).await;
    let account_id = make_account(app, &token, &book_id).await;
    let jedlo = make_category(app, &token, &book_id, "Jedlo").await;
    let tesco = make_payee(app, &token, &book_id, "Tesco").await;
    Setup { book_id, token, account_id, jedlo, tesco }
}

// ---------------------------------------------------------------------------
// (1) EXTRAKCIA VZORU — najvýznamnejšia časť popisu
// ---------------------------------------------------------------------------

#[test]
fn wi569_rez3_extrakcia_vzoru_prve_slope_z_norm_textu() {
    // Meno obchodníka = prvé slovo s dĺžkou ≥ 3 z normalizovaného textu.
    assert_eq!(
        payee_rules::extract_learn_pattern("TESCO #1234 PRAHA", ""),
        Some("tesco".to_string())
    );
    // Čisto číselný popis (dátum + VS) — vzor sa extrahovať nedá.
    assert_eq!(payee_rules::extract_learn_pattern("10. 1. 2024 VS 123", ""), None);
    // Príliš krátke slová (pod 3 znaky) sa preskakujú.
    assert_eq!(payee_rules::extract_learn_pattern("ab 123", ""), None);
    // Fallback: prázdny stĺpec príjemca → poznámky.
    assert_eq!(
        payee_rules::extract_learn_pattern("", "LIDL PRAHA"),
        Some("lidl".to_string())
    );
    // Diakritika preč (rovnaká normalizácia ako zhoda, D-37).
    assert_eq!(
        payee_rules::extract_learn_pattern("ŠARIŠ SK", ""),
        Some("saris".to_string())
    );
    // Prvé slovo ≥ 3 znakov, nie najkratšie.
    assert_eq!(
        payee_rules::extract_learn_pattern("Obchodný reťazec TESCO", ""),
        Some("obchodny".to_string())
    );
}

// ---------------------------------------------------------------------------
// (2) OPRAVA → LEARNED PRAVIDLO
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi569_rez3_oprava_vytvori_learned_pravidlo() {
    let shared = store();
    let app = router_with(shared.clone());
    let st = setup(&shared, &app, "wi569r3-learn").await;

    // Príjemcova bunka prázdna, bankový text v poznámkách; používateľ
    // opraví riadok na príjemcu `Tesco` (remember default = true).
    let csv = "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
               2026-01-05;;-12,50;Jedlo;TESCO #1234 PRAHA\n";
    let (status, resp) = commit(
        &app,
        &st.token,
        &st.book_id,
        envelope_overrides(
            csv,
            &st.account_id,
            json!([{"row_no": 2, "payee_id": st.tesco}]),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    // `applied`/`ops_total` = počet operácií (txn + learned pravidlo) —
    // rovnaká význam ako .mmb commit; `per_table` rozpisáva po tabuľkách.
    assert_eq!(resp["applied"], json!(2), "riadok + pravidlo: {resp}");
    assert_eq!(resp["per_table"]["fin_transaction"], json!(1), "{resp}");
    assert_eq!(resp["per_table"]["fin_rule"], json!(1), "{resp}");
    assert_eq!(
        resp["rules_learned"],
        json!(1),
        "učenie z opravy reportované commitu: {resp}"
    );

    let txns = written_txns(&shared, &st.book_id);
    assert_eq!(txns.len(), 1);
    assert_eq!(txns[0].3.as_deref(), Some(st.tesco.as_str()), "oprava aplikovaná");

    let rules = rule_rows(&shared, &st.book_id);
    assert_eq!(rules.len(), 1, "jedno learned pravidlo: {rules:?}");
    let (rule_id, pattern, source, enabled, version, payee_id, category_id) = &rules[0];
    assert_eq!(pattern, "tesco", "vzor = prvé slovo ≥ 3 znakov z poznámok");
    assert_eq!(source, "learned", "zdroj learned (REST cesta learned ostáva zavretá)");
    assert!(*enabled, "nové pravidlo je zapnuté");
    assert_eq!(*version, 1);
    assert_eq!(payee_id.as_deref(), Some(st.tesco.as_str()));
    assert_eq!(category_id.as_deref(), None, "oprava menila len príjemcu");
    let (use_count, _) = rule_stats(&shared, &st.book_id, rule_id);
    assert_eq!(use_count, 0, "use_count štartuje na 0 (učenie nie je aplikácia)");
}

// ---------------------------------------------------------------------------
// (3) IDEMPOTENCIA — ROVNAKÁ OPRAVA 2× = 1 PRAVIDLO (AC)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi569_rez3_idempotencia_rovnaka_oprava_v_dvoch_davkach() {
    let shared = store();
    let app = router_with(shared.clone());
    let st = setup(&shared, &app, "wi569r3-idem").await;

    // Dve RÔZNE dávky (iný dátum/suma → iný fingerprint) s tou istou
    // opravou — DB dedup v `plan_correction` (rovnaký vzor aj cieľ)
    // zabráni druhému pravidlu.
    let csv1 = "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
                2026-01-05;;-12,50;Jedlo;TESCO #1234 PRAHA\n";
    let csv2 = "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
                2026-01-06;;-13,00;Jedlo;TESCO #1234 PRAHA\n";
    let ov = json!([{"row_no": 2, "payee_id": st.tesco}]);

    let (s1, r1) = commit(&app, &st.token, &st.book_id, envelope_overrides(csv1, &st.account_id, ov.clone())).await;
    assert_eq!(s1, StatusCode::OK, "commit 1: {r1}");
    assert_eq!(r1["rules_learned"], json!(1));

    let (s2, r2) = commit(&app, &st.token, &st.book_id, envelope_overrides(csv2, &st.account_id, ov)).await;
    assert_eq!(s2, StatusCode::OK, "commit 2: {r2}");
    assert_eq!(r2["applied"], json!(1), "druhá dávka sa zapíše (iný riadok)");
    assert_eq!(
        r2["rules_learned"],
        json!(0),
        "druhá oprava rovnakého vzoru a cieľa = 1 pravidlo (AC idempotencia): {r2}"
    );

    let rules = rule_rows(&shared, &st.book_id);
    assert_eq!(rules.len(), 1, "learned pravidlo ostáva jediné: {rules:?}");
    let txns = written_txns(&shared, &st.book_id);
    assert_eq!(txns.len(), 2, "obe transakcie sú v knihe");
}

// ---------------------------------------------------------------------------
// (4) MANUAL SA NIKDY NEPREPÍŠE (AC)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi569_rez3_manual_sa_nikdy_neprepise() {
    let shared = store();
    let app = router_with(shared.clone());
    let st = setup(&shared, &app, "wi569r3-manual").await;
    let pekaren = make_payee(&app, &st.token, &st.book_id, "Pekáreň").await;

    // Manual pravidlo s rovnakým vzorom (do iného cieľa).
    let manual = make_rule(
        &app,
        &st.token,
        &st.book_id,
        json!({"pattern": "tesco", "payee_id": pekaren}),
    )
    .await;

    let csv = "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
               2026-01-05;;-12,50;Jedlo;TESCO #1234 PRAHA\n";
    let (status, resp) = commit(
        &app,
        &st.token,
        &st.book_id,
        envelope_overrides(csv, &st.account_id, json!([{"row_no": 2, "payee_id": st.tesco}])),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    assert_eq!(
        resp["rules_learned"],
        json!(0),
        "manual s rovnakým vzorom blokuje učenie (AC): {resp}"
    );

    let rules = rule_rows(&shared, &st.book_id);
    assert_eq!(rules.len(), 1, "žiadne learned neprirastlo: {rules:?}");
    assert_eq!(rules[0].0, manual, "manual pravidlo je nedotknuté");
    assert_eq!(rules[0].2, "manual");
    assert_eq!(rules[0].5.as_deref(), Some(pekaren.as_str()), "cieľ manual sa nemení");
    // Oprava sa aplikuje na riadok (explicitný truth), učeniu neublíža.
    let txns = written_txns(&shared, &st.book_id);
    assert_eq!(txns[0].3.as_deref(), Some(st.tesco.as_str()));
}

// ---------------------------------------------------------------------------
// (5) NÁHRADA CIEĽA — staré learned do kôša, nové s cieľom opravy + undo
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi569_rez3_nahrada_ciele_stare_do_kosa_nove_a_undo() {
    let shared = store();
    let app = router_with(shared.clone());
    let st = setup(&shared, &app, "wi569r3-replace").await;
    let pekaren = make_payee(&app, &st.token, &st.book_id, "Pekáreň").await;

    // Learned s rovnakým vzorom, ale iným cieľom (Pekáreň).
    const OLD_RULE: &str = "00000000-0000-4000-9000-0000000000a1";
    insert_learned_rule(&shared, &st.book_id, OLD_RULE, "tesco", Some(&pekaren), None);

    // Oprava na Tesco → náhrada: staré do kôša + nové s cieľom opravy.
    let csv = "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
               2026-01-05;;-12,50;Jedlo;TESCO #1234 PRAHA\n";
    let (status, resp) = commit(
        &app,
        &st.token,
        &st.book_id,
        envelope_overrides(csv, &st.account_id, json!([{"row_no": 2, "payee_id": st.tesco}])),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    assert_eq!(resp["rules_learned"], json!(1), "náhrada počíta ako learned: {resp}");

    let rules = rule_rows(&shared, &st.book_id);
    assert_eq!(rules.len(), 2, "staré (kôš) + nové: {rules:?}");
    let old = rules.iter().find(|r| r.0 == OLD_RULE).expect("staré pravidlo");
    assert!(!old.3, "staré learned je v koši (enabled = 0)");
    let new = rules.iter().find(|r| r.0 != OLD_RULE).expect("nové pravidlo");
    assert!(new.3, "nové learned je zapnuté");
    assert_eq!(new.5.as_deref(), Some(st.tesco.as_str()), "nový cieľ = oprava");

    // Undo dávky: transakcia preč, nové pravidlo tvrdé zmazané, staré
    // vrátené do živého stavu (inverzia kôša: enabled = 1).
    let batch = resp["batch"].as_str().unwrap().to_string();
    let (s_undo, u) = undo(&app, &st.token, &st.book_id, &batch).await;
    assert_eq!(s_undo, StatusCode::OK, "undo: {u}");
    let rules2 = rule_rows(&shared, &st.book_id);
    assert_eq!(rules2.len(), 1, "nové pravidlo zmazané undo: {rules2:?}");
    let old2 = rules2.iter().find(|r| r.0 == OLD_RULE).expect("staré pravidlo");
    assert!(old2.3, "staré pravidlo vrátené z kôša (enabled = 1)");
    assert!(written_txns(&shared, &st.book_id).is_empty(), "transakcia preč");
}

// ---------------------------------------------------------------------------
// (6) remember = false — nepoučí, ale opravu aplikuje
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi569_rez3_remember_false_neuci_ale_opravu_aplikuje() {
    let shared = store();
    let app = router_with(shared.clone());
    let st = setup(&shared, &app, "wi569r3-remember").await;

    let csv = "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
               2026-01-05;;-12,50;Jedlo;TESCO #1234 PRAHA\n";
    let (status, resp) = commit(
        &app,
        &st.token,
        &st.book_id,
        envelope_overrides(
            csv,
            &st.account_id,
            json!([{"row_no": 2, "payee_id": st.tesco, "remember": false}]),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    assert_eq!(resp["rules_learned"], json!(0), "remember=false = žiadne učenie: {resp}");
    let txns = written_txns(&shared, &st.book_id);
    assert_eq!(txns[0].3.as_deref(), Some(st.tesco.as_str()), "oprava sa aplikuje");
    assert!(rule_rows(&shared, &st.book_id).is_empty(), "žiadne pravidlo nevzniklo");
}

// ---------------------------------------------------------------------------
// (7) OPRAVA PREŽÍVA NAD RIADKOM
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi569_rez3_oprava_presi_riadok_dat() {
    let shared = store();
    let app = router_with(shared.clone());
    let st = setup(&shared, &app, "wi569r3-preisi").await;

    // Riadok má VLASTNÝ platný príjemca (Pekáreň v knihe) — explicitná
    // oprava používateľa na Tesco nad ním vyhráva.
    let csv = "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
               2026-01-05;Pekáreň;-12,50;Jedlo;TESCO #1234 PRAHA\n";
    let (status, resp) = commit(
        &app,
        &st.token,
        &st.book_id,
        envelope_overrides(csv, &st.account_id, json!([{"row_no": 2, "payee_id": st.tesco}])),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    let txns = written_txns(&shared, &st.book_id);
    assert_eq!(txns[0].3.as_deref(), Some(st.tesco.as_str()), "oprava prežíva nad riadkom");
    // Vzor vzniká z textu riadku (Pekáreň → pekaren) — dokumentovaná
    // heuristika AC („najvýznamnejšia časť popisu").
    let rules = rule_rows(&shared, &st.book_id);
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].1, "pekaren");
    assert_eq!(rules[0].5.as_deref(), Some(st.tesco.as_str()));
}

// ---------------------------------------------------------------------------
// (8) NEZNÁMY RIADOK = CHYBA OBLÁKY
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi569_rez3_neznamy_riadok_v_overrides_chyba_obalky() {
    let shared = store();
    let app = router_with(shared.clone());
    let st = setup(&shared, &app, "wi569r3-riadok").await;

    let csv = "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
               2026-01-05;;-12,50;Jedlo;TESCO #1234 PRAHA\n";
    let (status, resp) = commit(
        &app,
        &st.token,
        &st.book_id,
        envelope_overrides(csv, &st.account_id, json!([{"row_no": 999, "payee_id": st.tesco}])),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "neznámy riadok: {resp}");
    assert_eq!(resp["code"], json!("import_commit_envelope_invalid"), "{resp}");
    assert!(written_txns(&shared, &st.book_id).is_empty(), "nič sa nezapíše");
}

// ---------------------------------------------------------------------------
// (9) IN-PLAN DEDUP — DVE OPRAVY ROVNAKÉHO VZORU V JEDNEJ DÁVKE
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi569_rez3_inplan_dedup_dva_riadky_jedno_pravidlo() {
    let shared = store();
    let app = router_with(shared.clone());
    let st = setup(&shared, &app, "wi569r3-dedup").await;

    // Dva riadky s rovnakým popisom (rôzne dátumy → rôzne duplicate keys,
    // oba sa zapíšu) — obe opravy učia ten istý vzor: vyhrá prvá.
    let csv = "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
               2026-01-05;;-12,50;Jedlo;TESCO #1234 PRAHA\n\
               2026-01-06;;-13,00;Jedlo;TESCO #1234 PRAHA\n";
    let (status, resp) = commit(
        &app,
        &st.token,
        &st.book_id,
        envelope_overrides(
            csv,
            &st.account_id,
            json!([
                {"row_no": 2, "payee_id": st.tesco},
                {"row_no": 3, "payee_id": st.tesco},
            ]),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    assert_eq!(resp["applied"], json!(3), "2 riadky + 1 pravidlo: {resp}");
    assert_eq!(resp["per_table"]["fin_transaction"], json!(2), "{resp}");
    assert_eq!(resp["rules_learned"], json!(1), "jedna oprava per vzor: {resp}");
    let rules = rule_rows(&shared, &st.book_id);
    assert_eq!(rules.len(), 1, "jedno learned pravidlo: {rules:?}");
    assert_eq!(written_txns(&shared, &st.book_id).len(), 2);
}

// ---------------------------------------------------------------------------
// (10) NÁHĽAD — rule_matches (AC #7135 rez 2 medzera)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi569_rez3_preview_rule_matches_ukaze_pouzite_pravidlo() {
    let shared = store();
    let app = router_with(shared.clone());
    let st = setup(&shared, &app, "wi569r3-preview").await;

    const RULE_ID: &str = "00000000-0000-4000-9000-0000000000b2";
    insert_learned_rule(&shared, &st.book_id, RULE_ID, "tesco", Some(&st.tesco), Some(&st.jedlo));

    // Fyzický riadok 2 (prvý dátový): príjemca prázdna + bankový text
    // → pravidlo vyplní. Fyzický riadok 3: platný príjemca z riadku.
    let csv = "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
               2026-01-05;;-12,50;Jedlo;TESCO #1234 PRAHA\n\
               2026-01-06;Pekáreň;-13,00;Jedlo;LIDL\n";
    let (status, resp) = preview(&app, &st.token, &st.book_id, envelope_preview(csv)).await;
    assert_eq!(status, StatusCode::OK, "preview: {resp}");

    let matches = resp["rule_matches"].as_array().expect("rule_matches pole");
    assert_eq!(matches.len(), 1, "len prvý dátový riadok má pravidlo: {resp}");
    let m = &matches[0];
    assert_eq!(m["row_no"], json!(2), "prvý dátový riadok = fyzický riadok 2 (hlavička = 1)");
    assert_eq!(m["rule_id"], json!(RULE_ID));
    assert_eq!(m["pattern"], json!("tesco"));
    assert_eq!(m["payee_id"], json!(st.tesco));
    assert_eq!(m["category_id"], json!(st.jedlo));
}

// ---------------------------------------------------------------------------
// (11) UNDO DÁVKY — learned pravidlá sa kompenzujú
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi569_rez3_undo_davky_zrusi_learned_pravidlo() {
    let shared = store();
    let app = router_with(shared.clone());
    let st = setup(&shared, &app, "wi569r3-undo").await;

    let csv = "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
               2026-01-05;;-12,50;Jedlo;TESCO #1234 PRAHA\n";
    let (status, resp) = commit(
        &app,
        &st.token,
        &st.book_id,
        envelope_overrides(csv, &st.account_id, json!([{"row_no": 2, "payee_id": st.tesco}])),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    let batch = resp["batch"].as_str().unwrap().to_string();
    assert_eq!(rule_rows(&shared, &st.book_id).len(), 1, "pravidlo vzniklo");

    let (s_undo, u) = undo(&app, &st.token, &st.book_id, &batch).await;
    assert_eq!(s_undo, StatusCode::OK, "undo: {u}");
    assert!(
        rule_rows(&shared, &st.book_id).is_empty(),
        "learned pravidlo dávky zmazané undo (tvrdé zmazanie — UNDO_TARGET_TYPES)"
    );
    assert!(written_txns(&shared, &st.book_id).is_empty(), "transakcie preč");

    // Druhé undo je no-op (idempotencia cez deterministické op_id — WI 300).
    let (s2, u2) = undo(&app, &st.token, &st.book_id, &batch).await;
    assert_eq!(s2, StatusCode::OK, "druhé undo: {u2}");
    assert_eq!(u2["compensated"], json!(0), "druhé undo nepridá nič");
}

// ---------------------------------------------------------------------------
// (12) ROUND-TRIP (DoD) — druhý import využije learned pravidlo
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi569_rez3_roundtrip_druhy_import_pouzije_learned() {
    let shared = store();
    let app = router_with(shared.clone());
    let st = setup(&shared, &app, "wi569r3-roundtrip").await;

    // Import 1: oprava → learned pravidlo.
    let csv1 = "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
                2026-01-05;;-12,50;Jedlo;TESCO #1234 PRAHA\n";
    let (s1, r1) = commit(
        &app,
        &st.token,
        &st.book_id,
        envelope_overrides(csv1, &st.account_id, json!([{"row_no": 2, "payee_id": st.tesco}])),
    )
    .await;
    assert_eq!(s1, StatusCode::OK, "commit 1: {r1}");
    let rules = rule_rows(&shared, &st.book_id);
    assert_eq!(rules.len(), 1);
    let rule_id = rules[0].0.clone();

    // Import 2: BEZ opráv — learned pravidlo samo vybaví bankový text.
    let csv2 = "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
                2026-02-05;;-20,00;Jedlo;TESCO #5678 BRATISLAVA\n";
    let (s2, r2) = commit(&app, &st.token, &st.book_id, envelope(csv2, &st.account_id)).await;
    assert_eq!(s2, StatusCode::OK, "commit 2: {r2}");
    assert_eq!(r2["rules_learned"], json!(0), "učenie nie — pravidlo už bolo");

    let txns = written_txns(&shared, &st.book_id);
    assert_eq!(txns.len(), 2);
    let second = txns.iter().find(|t| t.0 == "2026-02-05").expect("druhý riadok");
    assert_eq!(
        second.3.as_deref(),
        Some(st.tesco.as_str()),
        "learned pravidlo vyplnilo príjemcu (round-trip DoD)"
    );
    let (use_count, enabled) = rule_stats(&shared, &st.book_id, &rule_id);
    assert_eq!(use_count, 1, "use_count +1 pri aplikácii learned pravidla");
    assert!(enabled);
}

// ---------------------------------------------------------------------------
// (13) SPÄTNÁ KOMPATIBILITA — commit bez row_overrides
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi569_rez3_bez_row_overrides_spatecna_kompatibilita() {
    let shared = store();
    let app = router_with(shared.clone());
    let st = setup(&shared, &app, "wi569r3-kompat").await;

    // Rovnaký CSV ako rez 2 test (prázdna bunka príjemca + pravidlo) —
    // bez `row_overrides` sa správanie nemení, `rules_learned` = 0.
    let _rule = make_rule(
        &app,
        &st.token,
        &st.book_id,
        json!({"pattern": "TESCO #", "payee_id": st.tesco, "category_id": st.jedlo}),
    )
    .await;
    let csv = "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
               2026-01-05;;-12,50;Jedlo;TESCO #1234 PRAHA\n";
    let (status, resp) = commit(&app, &st.token, &st.book_id, envelope(csv, &st.account_id)).await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    assert_eq!(resp["applied"], json!(1));
    assert_eq!(resp["rules_learned"], json!(0), "bez opráv sa neučí");
    let rules = rule_rows(&shared, &st.book_id);
    assert_eq!(rules.len(), 1, "len manual pravidlo z REST");
    assert_eq!(rules[0].2, "manual");
}