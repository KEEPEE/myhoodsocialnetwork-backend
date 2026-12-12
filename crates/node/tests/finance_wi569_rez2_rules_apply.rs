#![cfg(feature = "module-finance")]
//! **WI 569 rez 2 (MYHSN-102):** aplikácia pravidiel pri CSV importe —
//! normalizácia, zhoda, poradie, `use_count`.
//!
//! Rez 1 (`finance_wi569_rules_store.rs`) meral úložisko + REST API.
//! Tento súbor meria to, čo prináša rez 2 (dizajn doc #7135):
//!
//! 1. **normalizácia** (`normalize_for_match`) — malé písmená, bez
//!    diakritiky, bez čísiel/VS/dátumov; rovnaká funkcia pre vzor aj
//!    popis; vzor bez písmen (čisto číselný) nemeria;
//! 2. **doplnenie chýbajúcich buniek** — prázdny stĺpec príjemca/kategó
//!    +zhodujúce sa pravidlo → operácia nesie cieľ pravidla;
//! 3. **záchrana nepririesiteľného textu príjemca** — bunka s bankovým
//!    textom, ktorý v knihe nie je, pravidlo premostí; bez pravidla
//!    ostáva hlasná chyba `csv_payee_not_found` (D-64);
//! 4. **záchrana kategórie** — text stĺpca kategórie, ktorý sa v knihe
//!    nezhoduje, pravidlo premostí; bez pravidla ostáva hlasná chyba
//!    `csv_category_not_found` (D-64). Parser pritom vyžaduje
//!    neprázdny stĺpec kategórie na riadok (`csv_missing_category`,
//!    doc 1019 §6) — „vyplniť prázdnu kategóriu" teda nikdy nevzniká;
//! 5. **poriadok zhody** — manual → learned, priorita DESC, dĺžka
//!    vzoru DESC, vzor ASC (plná deterministickosť, D-35);
//! 6. **`use_count`** — rastie pri aplikácii importu, idempotentne cez
//!    `fin_applied_op` (druhý commit tej istej dávky nepriráta);
//! 7. **neplatné ciele** — pravidlo s mŕtvym payee_id/category_id
//!    nemeria (import nesmie zapísať dangling id).
//!
//! `learned` pravidlá vznikajú v teste priamo v DB (produkčne ich
//! zatiaľ nevytvára nič — rez 3; REST cesta `learned` zámerne odmieta,
//! vid `finance_wi569_rules_store.rs`). Fixture priamo v DB je v poriadku:
//! test strojí vstup, nie meria produkčnú cestu creation.
//!
//! Helpery sú vedome duplikované z `finance_wi345_csv_import_commit.rs` /
//! `finance_wi569_rules_store.rs` — rovnaký vzor: jeden rozbitý súbor
//! sa nestáva zámienkou na zrušenie stráže druhého.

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
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi569r2-media")),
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
/// `finance_wi569_rules_store.rs`.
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

/// `learned` pravidlo priamo v DB — produkčnému RESTu cesta `learned`
/// je zavretá (rez 3 ho ešte neotvára), porovnanie poradia
/// manual→learned ale bez learned pravidla niet čo merať.
fn insert_learned_rule(shared: &SharedStore, book_id: &str, rule_id: &str, pattern: &str, payee_id: Option<&str>, category_id: Option<&str>, priority: i64) {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .execute(
            "INSERT INTO fin_rule (rule_id, book_id, pattern, payee_id, category_id, \
             priority, enabled, source, use_count, created_at, updated_at, version) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, 'learned', 0, ?7, ?7, 1)",
            rusqlite::params![rule_id, book_id, pattern, payee_id, category_id, priority, now() as i64],
        )
        .expect("insert learned rule");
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

/// Zapísané transakcie s cieľmi: `(date, amount, note, payee_id, category_id)`.
/// Zapísaná transakcia: (date, amount, note, payee_id, category_id).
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
// (1) NORMALIZÁCIA — malé písmená, bez diakritiky, bez čísiel/VS
// ---------------------------------------------------------------------------

#[test]
fn wi569_rez2_normalizacia_mala_pismena_bez_diakritiky_bez_cisiel() {
    // Diakritika preč, veľkosť preč, interpunkcia + číslice = oddelovače.
    assert_eq!(
        payee_rules::normalize_for_match("Obchodný reťazec TESCO #1234, Praha"),
        "obchodny retazec tesco praha"
    );
    // Čisto číselný vstup (VS, dátum) sa skráti na prázdno — taký vzor
    // potom nemeria (stráž nižšie).
    assert_eq!(payee_rules::normalize_for_match("10. 1. 2024 VS 200001"), "vs");
    assert_eq!(payee_rules::normalize_for_match("200001"), "");
    assert_eq!(payee_rules::normalize_for_match(""), "");
    // Viac medzier splynie do jednej; zmiešaná veľkosť aj diakritika.
    assert_eq!(payee_rules::normalize_for_match("  AÄ  ČČ ž Ž  "), "aa cc z z");
}

// ---------------------------------------------------------------------------
// (2) DOPLNENIE CHÝBAJÚCICH BUNIEK
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi569_rez2_pracny_payee_bunka_pravidlo_doplni() {
    let shared = store();
    let app = router_with(shared.clone());
    let st = setup(&shared, &app, "wi569r2-fill").await;

    let rule = make_rule(
        &app,
        &st.token,
        &st.book_id,
        json!({"pattern": "TESCO #", "payee_id": st.tesco, "category_id": st.jedlo, "priority": 5}),
    )
    .await;

    // Príjemcova bunka PRÁZDNA (parser vyžaduje kategóriu, nie príjemcu —
    // `csv_missing_payee` neexistuje); popis je v Poznámky.Kategória
    // riadku je platná — vyhráva výslovné dáta riadku.
    let csv = "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
               2026-01-05;;-12,50;Jedlo;TESCO #1234 PRAHA\n";
    let (status, resp) = commit(&app, &st.token, &st.book_id, envelope(csv, &st.account_id)).await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    assert_eq!(resp["applied"], json!(1), "riadok sa má zapísať: {resp}");

    let txns = written_txns(&shared, &st.book_id);
    assert_eq!(txns.len(), 1);
    assert_eq!(txns[0].3.as_deref(), Some(st.tesco.as_str()), "payee doplnené pravidlom");
    assert_eq!(txns[0].4.as_deref(), Some(st.jedlo.as_str()), "kategória z riadku");

    let (use_count, _) = rule_stats(&shared, &st.book_id, &rule);
    assert_eq!(use_count, 1, "use_count +1 pri aplikácii");
}

#[tokio::test]
async fn wi569_rez2_riadok_s_vlastnymi_udajmi_pravidlo_neprepise() {
    let shared = store();
    let app = router_with(shared.clone());
    let st = setup(&shared, &app, "wi569r2-own").await;
    let pekaren = make_payee(&app, &st.token, &st.book_id, "Pekáreň").await;

    let rule = make_rule(
        &app,
        &st.token,
        &st.book_id,
        json!({"pattern": "tesco", "payee_id": st.tesco, "category_id": st.jedlo}),
    )
    .await;

    // Riadok má VLASTNÉ platné údaje (príjemca aj kategória v knihe) —
    // výslovné dáta riadku vyhrávajú, pravidlo sa ani neaplikuje.
    let csv = "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
               2026-01-05;Pekáreň;-12,50;Jedlo;TESCO #1234 PRAHA\n";
    let (status, resp) = commit(&app, &st.token, &st.book_id, envelope(csv, &st.account_id)).await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");

    let txns = written_txns(&shared, &st.book_id);
    assert_eq!(txns[0].3.as_deref(), Some(pekaren.as_str()), "payee z riadku, nie z pravidla");
    let (use_count, _) = rule_stats(&shared, &st.book_id, &rule);
    assert_eq!(use_count, 0, "pravidlo nepoužité — use_count 0");
}

// ---------------------------------------------------------------------------
// (3) ZÁCHRANA NEPRIRIEŠITEĽNÉHO TEXTU PRÍJEMCA
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi569_rez2_zachrani_bankovy_text_payee_regulou() {
    let shared = store();
    let app = router_with(shared.clone());
    let st = setup(&shared, &app, "wi569r2-rescue").await;

    let rule = make_rule(
        &app,
        &st.token,
        &st.book_id,
        json!({"pattern": "tesco", "payee_id": st.tesco}),
    )
    .await;

    // Bunka príjemca obsahuje bankový text, ktorý v knihe nie je;
    // bez pravidla by to bol chyba `csv_payee_not_found`.
    let csv = "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
               2026-01-05;TESCO #1234;-12,50;Jedlo;nákup\n";
    let (status, resp) = commit(&app, &st.token, &st.book_id, envelope(csv, &st.account_id)).await;
    assert_eq!(status, StatusCode::OK, "pravidlo má zachrániť riadok: {resp}");

    let txns = written_txns(&shared, &st.book_id);
    assert_eq!(txns[0].3.as_deref(), Some(st.tesco.as_str()), "payee premostené pravidlom");
    let (use_count, _) = rule_stats(&shared, &st.book_id, &rule);
    assert_eq!(use_count, 1);
}

#[tokio::test]
async fn wi569_rez2_bez_pravidla_chyba_payee_not_found_ostava() {
    let shared = store();
    let app = router_with(shared.clone());
    let st = setup(&shared, &app, "wi569r2-noerr").await;
    // Žiadne pravidlo — správanie z rezu pred 2 sa nemení (D-64).
    let csv = "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
               2026-01-05;NEZNÁMY.obchod;-12,50;Jedlo;náhodný text\n";
    let (status, resp) = commit(&app, &st.token, &st.book_id, envelope(csv, &st.account_id)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "bez pravidla chyba ostáva: {resp}");
    let detail = resp.to_string();
    assert!(detail.contains("csv_payee_not_found"), "menovitý kód: {detail}");
    assert!(written_txns(&shared, &st.book_id).is_empty(), "nič sa nezapíše");
}

// ---------------------------------------------------------------------------
// (4) ZÁCHRANA KATEGÓRIE — text stĺpca, ktorý sa v knihe nezhoduje,
//     pravidlo premostí; bez pravidla ostáva hlasná chyba
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi569_rez2_zachrani_kategoriu_regulou() {
    let shared = store();
    let app = router_with(shared.clone());
    let st = setup(&shared, &app, "wi569r2-catrescue").await;

    let rule = make_rule(
        &app,
        &st.token,
        &st.book_id,
        json!({"pattern": "energia", "category_id": st.jedlo}),
    )
    .await;

    // Stĺpec kategórie obsahuje bankový text, ktorý v knihe nie je;
    // popis v Poznámky ho pravidlo premostí. Príjemca `TESCO` sa
    // vyhodnotí case-insensitive (kniha má `Tesco`) — výslovné dáta
    // riadku vyhrávajú, pravidlo zachránilo iba kategóriu.
    let csv = "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
               2026-01-05;TESCO;-12,50;NEEXISTUJÚCA;ENERGIA Východoslovenská\n";
    let (status, resp) = commit(&app, &st.token, &st.book_id, envelope(csv, &st.account_id)).await;
    assert_eq!(status, StatusCode::OK, "pravidlo má zachrániť kategóriu: {resp}");
    let txns = written_txns(&shared, &st.book_id);
    assert_eq!(txns[0].3.as_deref(), Some(st.tesco.as_str()), "payee z riadku (case-insensitive)");
    assert_eq!(txns[0].4.as_deref(), Some(st.jedlo.as_str()), "kategória z pravidla");
    let (use_count, _) = rule_stats(&shared, &st.book_id, &rule);
    assert_eq!(use_count, 1);
}

#[tokio::test]
async fn wi569_rez2_bez_pravidla_chyba_category_not_found_ostava() {
    let shared = store();
    let app = router_with(shared.clone());
    let st = setup(&shared, &app, "wi569r2-catnoerr").await;
    // Žiadne pravidlo — správanie z rezu pred 2 sa nemení (D-64).
    let csv = "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
               2026-01-05;TESCO;-12,50;NEEXISTUJÚCA;TESCO #1234\n";
    let (status, resp) = commit(&app, &st.token, &st.book_id, envelope(csv, &st.account_id)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "bez pravidla chyba ostáva: {resp}");
    let detail = resp.to_string();
    assert!(detail.contains("csv_category_not_found"), "menovitý kód: {detail}");
    assert!(written_txns(&shared, &st.book_id).is_empty(), "nič sa nezapíše");
}

// ---------------------------------------------------------------------------
// (5) PORADIE ZHODY: manual → learned, priorita DESC, dĺžka vzoru DESC
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi569_rez2_poradie_manual_pred_learned() {
    let shared = store();
    let app = router_with(shared.clone());
    let st = setup(&shared, &app, "wi569r2-order").await;
    let inico = make_payee(&app, &st.token, &st.book_id, "INCO").await;

    // learned s VYŠŠOU prioritou — manual predsa vyhrá (zdroj je prvý
    // kľúč poradia).
    let manual = make_rule(
        &app,
        &st.token,
        &st.book_id,
        json!({"pattern": "tesco", "payee_id": st.tesco, "priority": 1}),
    )
    .await;
    let learned_id = "00000001-0e84-41d4-a716-446655ee0001";
    insert_learned_rule(&shared, &st.book_id, learned_id, "tesco", Some(&inico), None, 99);

    let csv = "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
               2026-01-05;;-12,50;Jedlo;TESCO #1\n";
    let (status, resp) = commit(&app, &st.token, &st.book_id, envelope(csv, &st.account_id)).await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    let txns = written_txns(&shared, &st.book_id);
    assert_eq!(txns[0].3.as_deref(), Some(st.tesco.as_str()), "manual vyhráva learned aj s prioritou 99");
    let (mc, _) = rule_stats(&shared, &st.book_id, &manual);
    let (lc, _) = rule_stats(&shared, &st.book_id, learned_id);
    assert_eq!((mc, lc), (1, 0), "use_count len na víťazovi");
}

#[tokio::test]
async fn wi569_rez2_poradie_priorita_desc_a_dlzka_vzoru_desc() {
    let shared = store();
    let app = router_with(shared.clone());
    let st = setup(&shared, &app, "wi569r2-prio").await;
    let inico = make_payee(&app, &st.token, &st.book_id, "INCO").await;

    // Rovnaký zdroj (manual): vyššia priorita vyhráva.
    let nizka = make_rule(
        &app,
        &st.token,
        &st.book_id,
        json!({"pattern": "tesco", "payee_id": st.tesco, "priority": 1}),
    )
    .await;
    let vysoka = make_rule(
        &app,
        &st.token,
        &st.book_id,
        json!({"pattern": "tesco", "payee_id": inico, "priority": 9}),
    )
    .await;
    let csv = "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
               2026-01-05;;-12,50;Jedlo;TESCO #1\n";
    let (status, _) = commit(&app, &st.token, &st.book_id, envelope(csv, &st.account_id)).await;
    assert_eq!(status, StatusCode::OK);
    let txns = written_txns(&shared, &st.book_id);
    assert_eq!(txns[0].3.as_deref(), Some(inico.as_str()), "priorita 9 > 1");
    let (c1, _) = rule_stats(&shared, &st.book_id, &nizka);
    let (c9, _) = rule_stats(&shared, &st.book_id, &vysoka);
    assert_eq!((c1, c9), (0, 1));

    // Rovnaká priorita: dlhší (konkrétnejší) normalizovaný vzor vyhráva.
    let st2 = setup(&shared, &app, "wi569r2-prio2").await;
    let inico2 = make_payee(&app, &st2.token, &st2.book_id, "INCO").await;
    let kratky = make_rule(
        &app,
        &st2.token,
        &st2.book_id,
        json!({"pattern": "tesco", "payee_id": st2.tesco, "priority": 5}),
    )
    .await;
    let dlhy = make_rule(
        &app,
        &st2.token,
        &st2.book_id,
        json!({"pattern": "tesco prah", "payee_id": inico2, "priority": 5}),
    )
    .await;
    let csv2 = "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
                2026-01-05;;-12,50;Jedlo;TESCO PRAHA\n";
    let (status, _) = commit(&app, &st2.token, &st2.book_id, envelope(csv2, &st2.account_id)).await;
    assert_eq!(status, StatusCode::OK);
    let txns2 = written_txns(&shared, &st2.book_id);
    assert_eq!(txns2[0].3.as_deref(), Some(inico2.as_str()), "dlhší vzor (tesco praha) vyhráva tesco");
    let (ck, _) = rule_stats(&shared, &st2.book_id, &kratky);
    let (cd, _) = rule_stats(&shared, &st2.book_id, &dlhy);
    assert_eq!((ck, cd), (0, 1));
}

// ---------------------------------------------------------------------------
// (6) VYPNUTÉ PRAVIDLO / ČÍSLOVANÝ VZOR / MRTVÉ CIELE
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi569_rez2_vypnute_pravidlo_nemieri() {
    let shared = store();
    let app = router_with(shared.clone());
    let st = setup(&shared, &app, "wi569r2-off").await;

    let rule = make_rule(
        &app,
        &st.token,
        &st.book_id,
        json!({"pattern": "tesco", "payee_id": st.tesco, "enabled": false}),
    )
    .await;
    let csv = "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
               2026-01-05;;-12,50;Jedlo;TESCO #1\n";
    let (status, resp) = commit(&app, &st.token, &st.book_id, envelope(csv, &st.account_id)).await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    let txns = written_txns(&shared, &st.book_id);
    assert_eq!(txns[0].3, None, "vypnuté pravidlo neplní");
    let (use_count, enabled) = rule_stats(&shared, &st.book_id, &rule);
    assert_eq!((use_count, enabled), (0, false));
}

#[tokio::test]
async fn wi569_rez2_cisto_cislicny_vzor_nemeri_nic() {
    let shared = store();
    let app = router_with(shared.clone());
    let st = setup(&shared, &app, "wi569r2-num").await;

    // Vzor „123456" sa po normalizácii skráti na prázdno — nemeriať na
    // všetko (tiché uniesenie každého riadku by bol hazard).
    let rule = make_rule(
        &app,
        &st.token,
        &st.book_id,
        json!({"pattern": "123456", "payee_id": st.tesco}),
    )
    .await;
    let csv = "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
               2026-01-05;;-12,50;Jedlo;TESCO 123456 PRAHA\n";
    let (status, resp) = commit(&app, &st.token, &st.book_id, envelope(csv, &st.account_id)).await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    let txns = written_txns(&shared, &st.book_id);
    assert_eq!(txns[0].3, None, "číslovaný vzor nesmie plniť");
    let (use_count, _) = rule_stats(&shared, &st.book_id, &rule);
    assert_eq!(use_count, 0);
}

#[tokio::test]
async fn wi569_rez2_mrtve_ciele_pravidlo_nemieri() {
    let shared = store();
    let app = router_with(shared.clone());
    let st = setup(&shared, &app, "wi569r2-dangling").await;

    // Pravidlo s payee_id, ktorý v knihe nie je — import nesmie zapísať
    // dangling id; pravidlo sa teda nemeria a riadok ostane bez payee.
    // Platný tvar UUID, ale taký príjemca v knihe nie je.
    let mrtve_id = "deadbeef-0e84-41d4-a716-446655ee0000";
    let rule = make_rule(
        &app,
        &st.token,
        &st.book_id,
        json!({"pattern": "tesco", "payee_id": mrtve_id}),
    )
    .await;
    let csv = "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
               2026-01-05;;-12,50;Jedlo;TESCO #1\n";
    let (status, resp) = commit(&app, &st.token, &st.book_id, envelope(csv, &st.account_id)).await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    let txns = written_txns(&shared, &st.book_id);
    assert_eq!(txns[0].3, None, "dangling cieľ sa nezapíše");
    let (use_count, _) = rule_stats(&shared, &st.book_id, &rule);
    assert_eq!(use_count, 0, "pravidlo, ktoré neplnilo, nie je použité");
}

// ---------------------------------------------------------------------------
// (7) IDEMPOTENCIA use_count (fin_applied_op, D-35)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi569_rez2_use_count_idempotentia_druhej_davky() {
    let shared = store();
    let app = router_with(shared.clone());
    let st = setup(&shared, &app, "wi569r2-idem").await;

    let rule = make_rule(
        &app,
        &st.token,
        &st.book_id,
        json!({"pattern": "tesco", "payee_id": st.tesco}),
    )
    .await;
    let csv = "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
               2026-01-05;;-12,50;Jedlo;TESCO #1\n";

    let (status, resp) = commit(&app, &st.token, &st.book_id, envelope(csv, &st.account_id)).await;
    assert_eq!(status, StatusCode::OK, "prvý commit: {resp}");
    assert_eq!(resp["applied"], json!(1));
    let (c1, _) = rule_stats(&shared, &st.book_id, &rule);
    assert_eq!(c1, 1, "use_count +1 pri prvej aplikácii");

    // Druhý commit tej istej dávky: idempotencia `fin_applied_op`
    // preskočí operáciu PRED appendom — `use_count` sa preto
    // nepriráta dvakrát (D-35).
    let (status, resp) = commit(&app, &st.token, &st.book_id, envelope(csv, &st.account_id)).await;
    assert_eq!(status, StatusCode::OK, "druhý commit: {resp}");
    assert_eq!(resp["applied"], json!(0), "dávka sa už raz zapísala");
    assert_eq!(resp["skipped_already_applied"], json!(1));
    let (c2, _) = rule_stats(&shared, &st.book_id, &rule);
    assert_eq!(c2, 1, "replay nepriráta dvakrát");
    assert_eq!(written_txns(&shared, &st.book_id).len(), 1, "ani riadok navyše");
}