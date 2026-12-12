#![cfg(feature = "module-finance")]
//! **WI 338 (F20.7 G2a, D-178):** append-only `fin_reminder_log` (V21) +
//! doménová funkcia „vyhodnoť a zapíš" s referenčným dňom ako parametrom.
//!
//! Karta: výpočet upomienok existoval (`reminders`), ale nikde sa neukladalo,
//! že sme upomínali. Tento súbor meria **chýbajúcu časť** — stav — a drží
//! osem podmienok písomného OK M2 #4201:
//!
//! 1. **slot V21** (`wi338_ladder_v21_a_schema_pinuje_ddl_ok`) — rebrík
//!    súvislý bez dier; `FIN_SCHEMA_VERSION == 22` (21 je tento MR, 22 pridáva
//!    WI 349 — posun pinu je písomne zdokumentovaný v teste);
//! 2. **`generated_on`, nie `sent_on`** (týň istý test: stĺpec `sent_on`
//!    existuje, ale nikdo ho nezapĺňa) — dôvod je v doc komentári pri DDL,
//!    nie tu;
//! 3. **nahradená stráž** žije v `finance_wi274_reminders.rs`
//!    (`wi338_notifikacni_konzumenti_su_nulovi_a_pin_reminder_logu`);
//! 4. **WI 295** (`wi338_purge_a_count_sql_vidia_fin_reminder_log`,
//!    `wi338_rebuild_knihy_vymaze_log`) — `PURGE_SQL`, `COUNT_SQL`, rebuild
//!    wipe, **nie** `EXEMPT`;
//! 5. **žiadny checksum feed** (`wi338_sucet_knihy_sa_po_zapise_nezmeni`,
//!    `wi338_log_nieje_v_feede_suctu`) — súčet knihy sa po zápise nehýbe a
//!    `FIN_PROJECTION_VERSION` **nerastie** (15);
//! 6. **`INSERT OR IGNORE` + `changes()`** (`wi338_changes_lisi_vlozeny_od_
//!    ignorovany`) a **jediný** dosiahnuteľný constraint (test 1: žiadny
//!    `CHECK`, žiadny FK, práve jeden autoindex);
//! 7. **žiadna zmena drôtu** — tento súbor nevolá žiadnu novú routu a
//!    nepidní žiadnu odpoveď; jediná REST data, ktoré číta, je `checksum`
//!    existujúceho detailu knihy;
//! 8. **kôš (D-36)** (`wi338_trashed_faktura_nema_riadok_v_logu`) — log viaže
//!    na knihu, náhľad sa pýta len na faktúry po bráne koša.
//!
//! Testy menované `wi338_*`:
//! `wi338_ladder_v21_a_schema_pinuje_ddl_ok`,
//! `wi338_idempotencia_dva_behy_v_ten_isty_den_prave_jeden_riadok`,
//! `wi338_changes_lisi_vlozeny_od_ignorovany`,
//! `wi338_sucet_knihy_sa_po_zapise_nezmeni`,
//! `wi338_log_nieje_v_feede_suctu`,
//! `wi338_rebuild_knihy_vymaze_log`,
//! `wi338_purge_a_count_sql_vidia_fin_reminder_log`,
//! `wi338_trashed_faktura_nema_riadok_v_logu`,
//! `wi338_last_reminder_druhy_beh_v_ten_isty_den_neupomina`,
//! `wi338_ciastocne_zaplatena_pracuje_so_zostatkom`,
//! `wi338_prazdny_kanal_hlasny_reminder_channel_invalid`.
//!
//! Peniaze: i64 minor units, nikdy `f64` (D-35). V guard testoch nie je
//! `or_else` ani `unwrap_or` (WI 235).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::modules::Module;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance;
use node::modules::finance::reminders::{
    self, build_reminder, OverdueInvoice, KEY_REMINDER_OVERDUE_DAYS,
};
use node::modules::finance::reminder_log::{
    self, evaluate_and_record, message_hash, CODE_REMINDER_CHANNEL_INVALID,
};
use node::modules::finance::{FIN_PROJECTION_VERSION, FIN_SCHEMA_VERSION};
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi274_reminders.rs` / `finance_wi281`) -----

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi338-test-media")),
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
            Err(e) => panic!("nie JSON pre {method} {path} (status {status}): {e}"),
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
    assert_eq!(status, StatusCode::CREATED, "kniha: {resp}");
    (
        resp["book"]["book_id"].as_str().unwrap().to_string(),
        token,
    )
}

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap();
    s.read_conn()
        .query_row(sql, p, |r| r.get(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
}

fn q_text(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> String {
    let s = shared.lock().unwrap();
    s.read_conn()
        .query_row(sql, p, |r| r.get::<_, String>(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
}

fn q_texts(shared: &SharedStore, sql: &str) -> Vec<String> {
    let s = shared.lock().unwrap();
    let mut stmt = s
        .read_conn()
        .prepare(sql)
        .unwrap_or_else(|e| panic!("príprava {sql}: {e}"));
    stmt.query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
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
    body["payee_id"].as_str().unwrap().to_string()
}

/// Telo `issued` faktúry — invariant M1 #3237: `101000 + 20000 == 121000`.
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
        "note": "wi338",
        "items": [
            {"seq": 1, "description": "Sluzba 2h", "qty_x1000": 2_000, "unit_price_minor": 50_000},
            {"seq": 2, "description": "Naklady", "qty_x1000": 1_000, "unit_price_minor": 1_000},
        ],
    })
}

async fn invoice_id_of(app: &axum::Router, token: &str, book_id: &str, body: Value) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/invoices"),
        Some(token),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "faktúra: {resp}");
    resp["invoice_id"].as_str().unwrap().to_string()
}

/// Účet + príjem (kladná suma) — nohu platby možno viazať len na transakciu.
async fn make_income_tx(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    amount: &str,
) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(token),
        Some(json!({"name": "ucet-wi338", "type": "checking", "currency": "EUR"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "účet: {body}");
    let account_id = body["account_id"].as_str().unwrap().to_string();
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(token),
        Some(json!({"account_id": account_id, "date": "2026-01-10", "amount": amount})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "transakcia: {body}");
    body["tx_id"].as_str().unwrap().to_string()
}

/// Noha platby cez **write-cestu** (REST), nie priamy INSERT — rovnaká
/// cesta ako v produkcii (brána súčtov, deterministický `link_id`).
async fn pay(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    tx_id: &str,
    invoice_id: &str,
    amount_minor: i64,
) {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/payment-links"),
        Some(token),
        Some(json!({
            "tx_id": tx_id,
            "invoice_id": invoice_id,
            "amount_minor": amount_minor,
            "currency": "EUR",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "noha {amount_minor}: {resp}");
}

/// **Neutralný spúšťač dopočtu súčtu** (WI 278, `settings_update`). Operácia
/// je potrebná, lebo súčet je cacheovaný (D-59); `fin_setting` ale nie je vo
/// feede súčtu, takže táto operácia sama súčet neposunie.
async fn put_setting(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    key: &str,
    value: &str,
) -> (StatusCode, Value) {
    call(
        app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/book-settings"),
        Some(token),
        Some(json!({"key": key, "value": value})),
    )
    .await
}

/// Kontrolný súčet knihy z **existujúcej** REST cesty (podmienka 7:
/// nepridávame žiadnu routu ani pole, len čítame to, čo už existuje).
async fn checksum(app: &axum::Router, token: &str, book_id: &str) -> String {
    let (status, detail) = call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "detail knihy: {detail}");
    detail["checksum"].as_str().unwrap().to_string()
}

/// **Produkčná cesta** — „vyhodnoť a zapíš", referenčný deň ako parameter.
fn evaluate(
    shared: &SharedStore,
    book_id: &str,
    today: &str,
    channel: &str,
) -> Vec<reminder_log::ReminderOutcome> {
    let s = shared.lock().unwrap();
    evaluate_and_record(s.read_conn(), book_id, today, channel, 1_700_000_000)
        .unwrap_or_else(|e| panic!("evaluate_and_record({today}) zlyhalo: {e}"))
}

fn overdue(shared: &SharedStore, book_id: &str, today: &str, threshold: i64) -> Vec<OverdueInvoice> {
    let s = shared.lock().unwrap();
    reminders::overdue_invoices(s.read_conn(), book_id, today, threshold)
        .unwrap_or_else(|e| panic!("dotaz na upomienky zlyhal: {e}"))
}

fn log_rows(shared: &SharedStore, book_id: &str) -> i64 {
    q_i64(
        shared,
        "SELECT COUNT(*) FROM fin_reminder_log WHERE book_id = ?1",
        &[&book_id],
    )
}

const TODAY: &str = "2026-03-20";
const CHANNEL: &str = "ledger";

// --- 1) slot V21, DDL a jediny dosiahnuteľný constraint --------------------

/// **Podmienky 1, 2, 6 OK M2 #4201.** Rebrík je súvislý bez dier (D-62),
/// `FIN_SCHEMA_VERSION == 22` (21 je WI 338, 22 pridáva WI 349),
/// `FIN_PROJECTION_VERSION` **nerástol vďaka WI 338** (nová tabuľa nie je vo
/// feede); hodnotu 16 priniesol až bump WI 349 (feed `fin_asset`). `OP_TYPES`
/// WI 338 nedvihla (žiadny op typ) — na 52 ho posúva WI 349 a na 59 WI 350.
/// DDL je presne znenie OK: `generated_on` **nie** `sent_on` ako kľúčový
/// stĺpec, `sent_on` nullable, a **jediný** constraint, ktorý môže reálne
/// prasknúť, je PK štvorica — žiadny `CHECK`, žiadny `FOREIGN KEY`, práve
/// jeden `sqlite_autoindex`. To nie je kozmetika: `INSERT OR IGNORE` by
/// ticho prehltol chybu akéhokoľvek iného constraintu a idempotencia by
/// bola klamanie.
#[tokio::test]
async fn wi338_ladder_v21_a_schema_pinuje_ddl_ok() {
    const _: () = assert!(
        FIN_SCHEMA_VERSION == 31,
        "WI 338 obsadzuje slot 21 (V21 fin_reminder_log, písomné OK M2 #4201); \
         slot 22 patrí WI 349 (V22 fin_asset); slot 23 patrí WI 350 (V23 \
         fin_stock/fin_trade/fin_price, písomné OK M2 #4840); slot 24 patrí \
         WI 469 (V24 `tx_id` v krycoch indexoch fin_tx_cover/fin_tx_cat, \
         písomné OK riaditeľa); slot 25 patrí WI 351 (V25 fin_saved_filter, \
         písomné OK riaditeľa); slot 26 patrí WI 372 (V26 daňové údaje strán, \
         písomné OK riaditeľa #5772); slot 27 patrí WI 532 (V27 \
         fin_expense_attachment, písomné OK riaditeľa #6414); slot 28 patrí WI 536 (V28 fin_expense_reminder_log, písomné OK riaditeľa #6507); slot 29 patrí WI 539 (V29 fin_member.valid_until, písomné OK riaditeľa #6508) — rebrík 1..=29 drží stráž d62"
    );
    const _: () = assert!(
        FIN_PROJECTION_VERSION == 21,
        "WI 338 sám nepridáva feed — definícia súčtu sa ňou nemení (podmienka 5 \
         OK M2 #4201; V20 dvhol 14 -> 15 práve preto, že pridal feed). Ale \
         hodnota **nerastie len kvôli WI 338**: hodnotu 17 priniesol bump \
         16 -> 17 kvôli feedom `fin_stock`/`fin_trade`/`fin_price` (WI 350), \
         hodnotu 18 bump 17 -> 18 kvôli WI 443 (apply_txn_transfer píše väzby, \
         D-35), hodnotu 19 bump 18 -> 19 kvôli WI 372 — nové stĺpce \
         `fin_payee` a `fin_invoice` idú do feedu oboch tabúľ (D-35/D-59) \
         a hodnotu 20 bump 19 -> 20 kvôli WI 532 — nový feed \
         `fin_expense_attachment` mení definíciu súčtu (D-35). \
         Toto tvrdenie sme prepísali pri WI 372, lebo predtým končilo pri 18 a \
         tvárilo sa, že príčina rastu je zavretá."
    );

    let shared = store();
    let app = router_with(shared.clone());
    let (_book_id, _token) = book(&app, &shared, "wi338-schema").await;

    let versions: Vec<i64> = finance::FINANCE.migrations().iter().map(|m| m.version).collect();
    let expected: Vec<i64> = (1..=FIN_SCHEMA_VERSION).collect();
    assert_eq!(
        versions, expected,
        "ladder musí byť súvislý 1..={FIN_SCHEMA_VERSION} bez dier (D-62)"
    );
    assert_eq!(
        finance::FINANCE.version(),
        FIN_SCHEMA_VERSION,
        "verzia modulu = hlavička, inak `apply_module_migrations` migráciu \
         V21 ticho preskočí"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM module_schema WHERE module_id = 'finance' AND version = 21 AND state = 'applied'",
            &[]
        ),
        1,
        "migrácia V21 (fin_reminder_log) musí byť aplikovaná"
    );

    // OP_TYPES sa nesmie hýbať: tabuľa je mimo logu operácií.
    //
    // PIN 49 nesleduje tento MR, ale main: 48 → 49 lebo WI 339 pridal op
    // `payee_merge` (commit `ad4f6df`, main `d547d39`). Skutočný invariant
    // tohto MR meria až tretia assertcia — žiadny op typ s `reminder` v názve.
    // Bez nej by pin po ďalšom cudzom MR padal na niečom, čo tento MR nespravil
    // (presne to sa stalo pri rebaze na `d7134a7`).
    let src = include_str!("../src/modules/finance.rs");
    let after = src
        .split("const OP_TYPES: [&str; ")
        .nth(1)
        .expect("deklarácia `const OP_TYPES: [&str; N]`");
    let declared: usize = after
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .parse()
        .expect("dĺžka poľa je číslo");
    // telo poľa — typové `[&str; N]` obsahuje `]`, preto hľadáme až to druhé
    let body_start = after.find("= [").expect("otvorenie teľa poľa OP_TYPES") + 3;
    let body_end = body_start + after[body_start..].find(']').expect("uzavierka teľa poľa OP_TYPES");
    let names: Vec<&str> = after[body_start..body_end]
        .split('"')
        .skip(1)
        .step_by(2)
        .collect();
    assert_eq!(
        names.len(),
        declared,
        "deklarovaná dĺžka poľa OP_TYPES ({declared}) nesedí s počtom položiek v teľi ({})",
        names.len()
    );
    assert_eq!(
        declared, 66,
        "hlavička OP_TYPES je pinovaná na 66 (posun 48 → 49 spôsobil WI 339 \
         `payee_merge`, commit `ad4f6df`; posun 49 → 52 spôsobil WI 349 \
         `asset_create`/`asset_update`/`asset_trash`, karta výslovne pýta tieto \
         tri opy; posun 52 → 59 spôsobil WI 350 `stock_create`/`stock_close`/ \
         `stock_reopen`/`trade_buy`/`trade_sell`/`trade_cash`/`price_set`, \
         karta výslovne pýta sedem investičných opov, OK riaditeľa #4840; \
         posun 59 → 60 spôsobil WI 496 `asset_restore`, karta výslovne pýta \
         štvrtý operčný typ rodiny `asset_*`; posun 60 → 62 spôsobil WI 532 \
         `expense_attachment_add`/`expense_attachment_remove`, karta výslovne \
         pýta dve opy bločku, OK riaditeľa #6414; posun 62 → 63 spôsobil WI 389 \
         MR1 `book_rate_upsert`, karta výslovne pýta per-knihové kurzy z \
         MMEX, rozhodnutie director-a #6783). \
         Ak číslo posunul iný MR, prepíšte pin a pomenujte zdroj posunu v \
         komentári."
    );
    let reminder_ops: Vec<&&str> = names.iter().filter(|n| n.contains("reminder")).collect();
    assert!(
        reminder_ops.is_empty(),
        "WI 338 nesmie pridať op typ — riadok vzniká pri generovaní, nie operáciou \
         (akceptačné kritérium karty: žiadna nová položka OP_TYPES). Nájdené: {:?}",
        reminder_ops
    );

    // 7 stĺpcov podľa OK: book_id, invoice_id, generated_on, channel,
    // message_hash, sent_on, created_at.
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM pragma_table_info('fin_reminder_log')", &[]),
        7,
        "fin_reminder_log má 7 stĺpcov (DDL OK M2 #4201)"
    );
    // Kľúč je štvorica s `generated_on`, NIE so `sent_on` (voľba (b)).
    let pk = q_texts(
        &shared,
        "SELECT name FROM pragma_table_info('fin_reminder_log') WHERE pk > 0 ORDER BY pk",
    );
    assert_eq!(
        pk,
        vec![
            "book_id".to_string(),
            "invoice_id".to_string(),
            "generated_on".to_string(),
            "channel".to_string()
        ],
        "unikátny kľúč je (book_id, invoice_id, generated_on, channel) — \
         `sent_on` v ňom nie je, lebo v čase zápisu nemá hodnotu"
    );
    // `sent_on` existuje, ale je to jediná nullable hodnota — G2b si necháva
    // slot, G2a doň nesmie siahnuť.
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM pragma_table_info('fin_reminder_log') WHERE name = 'sent_on' AND \"notnull\" = 0",
            &[]
        ),
        1,
        "`sent_on` je nullable — G2a ho necháva neobsadený (voľba (b) OK)"
    );

    // **Jediný dosiahnuteľný constraint** (podmienka 6): práve jeden
    // autoindex (= PK), žiadny CHECK, žiadny FK.
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND tbl_name='fin_reminder_log' AND name LIKE 'sqlite_autoindex%'",
            &[]
        ),
        1,
        "práve jeden unikátny constraint (PK štvorica) — viac by znamenal, \
         že INSERT OR IGNORE môže ticho prehltnúť inú kolíziu"
    );
    let ddl = q_text(
        &shared,
        "SELECT sql FROM sqlite_master WHERE type='table' AND name='fin_reminder_log'",
        &[],
    );
    assert!(
        !ddl.contains("CHECK") && !ddl.contains("FOREIGN KEY"),
        "DDL nesmie mať CHECK ani FK: INSERT OR IGNORE by ticho prehltol ich \
         chybu a `changes()` by klamalo (podmienka 6 OK M2 #4201). DDL: {ddl}"
    );
    // STRICT: TEXT v INTEGER stĺpci musí SQLite odmietnuť (D-35).
    let strict = {
        let mut s = shared.lock().unwrap();
        s.module_conn()
            .execute(
                "INSERT INTO fin_reminder_log (book_id,invoice_id,generated_on,channel,message_hash,created_at) \
                 VALUES ('b','i','2026-01-01','ledger','h','včera')",
                [],
            )
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default()
    };
    assert!(
        strict.contains("INTEGER"),
        "STRICT musela odmietnuť TEXT v INTEGER stĺpci, prišlo: {strict}"
    );
}

// --- 2) idempotencia: dva behy v ten istý deň ------------------------------

/// **Akceptačné kritérium karty:** dva behy v ten istý deň nezapíšu
/// duplikát; rozdielny deň áno. Druhý beh v ten istý deň navyše ani
/// neprejde bránou `reminder_due` (pozri
/// `wi338_last_reminder_druhy_beh_v_ten_isty_den_neupomina`) — tu sa meria
/// výsledok na tabuli, nie rozhodnutie.
#[tokio::test]
async fn wi338_idempotencia_dva_behy_v_ten_isty_den_prave_jeden_riadok() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi338-idem").await;
    let cp = make_payee(&app, &token, &book_id, "Dodávateľ Idem").await;
    invoice_id_of(
        &app,
        &token,
        &book_id,
        invoice_body("FA-338-I1", "2026-01-10", "2026-02-10", &cp),
    )
    .await;

    let prvy = evaluate(&shared, &book_id, TODAY, CHANNEL);
    assert_eq!(prvy.len(), 1, "faktúra je po lehote nad prahom: {prvy:?}");
    assert_eq!(log_rows(&shared, &book_id), 1, "prvý beh zapíše riadok");

    let druhy = evaluate(&shared, &book_id, TODAY, CHANNEL);
    assert!(
        druhy.is_empty() || !druhy[0].inserted,
        "druhý beh v ten istý deň nesmie nahlásiť vložený: {druhy:?}"
    );
    assert_eq!(
        log_rows(&shared, &book_id),
        1,
        "dva behy v ten istý deň = práve jeden riadok (INSERT OR IGNORE + \
         PK štvorica, akceptačné kritérium karty)"
    );

    let invoice_id = q_text(
        &shared,
        "SELECT invoice_id FROM fin_reminder_log WHERE book_id = ?1",
        &[&book_id],
    );

    // **Pretek: dve vloženia tou istou kľúčovou štvoricou, bez brány dní.**
    // Druhý `evaluate` v ten istý deň neprejde bránou `reminder_due` — bez
    // tohto kroku by test meral len bránu, nie INSERT (negatívna kontrola
    // (d) to ukázala: s odstráneným PK ostal zelený). Tu sa pýta priamo
    // zápisovej vrstvy, teda presne scenára preteku dvoch procesov:
    // **rozhoduje `INSERT OR IGNORE`, nie kontrola pred ním.**
    let duplikat = {
        let mut s = shared.lock().unwrap();
        reminder_log::record_reminder(
            s.module_conn(),
            &book_id,
            &invoice_id,
            TODAY,
            CHANNEL,
            &message_hash("predmet", "druhý pokus o ten istý riadok"),
            1_700_000_001,
        )
        .expect("pokus o duplikát")
    };
    assert!(
        !duplikat,
        "druhý INSERT s tou istou kľúčovou štvoricou musí byť IGNOROVANÝ \
         (changes() == 0) — bez PK by to bol tichý duplikát"
    );
    assert_eq!(
        log_rows(&shared, &book_id),
        1,
        "aj pri preteku rozhoduje INSERT: práve jeden riadok"
    );

    // **Rozdielny deň = druhý riadok.** Merané na zápisovej vrstve, nie na
    // bráne dní: tá by o deň neskôr ešte nepustila (opakovanie 7 dní, to
    // meria `wi338_last_reminder_druhy_beh_v_ten_isty_den_neupomina`). Tu
    // ide o jedinú vec — že kľúč obsahuje `generated_on`, teda že deň nie je
    // do jedného riadku zlepený a append-only história vydrží.
    let iny_den = {
        let mut s = shared.lock().unwrap();
        reminder_log::record_reminder(
            s.module_conn(),
            &book_id,
            &invoice_id,
            "2026-03-21",
            CHANNEL,
            &message_hash("predmet", "druhý deň"),
            1_700_000_002,
        )
        .expect("zápis o deň neskôr")
    };
    assert!(iny_den, "líši sa generated_on → nie je to duplikát, je to vložený");
    assert_eq!(
        log_rows(&shared, &book_id),
        2,
        "rozdielny deň = druhý riadok (kľúč obsahuje generated_on)"
    );
}

// --- 3) changes(): vložený vs. ignorovaný ---------------------------------

/// **Podmienka 6 OK M2 #4201.** `INSERT OR IGNORE` sa nesmie tváriť ako
/// tichá dvadsať. Dva zápisy tou istou kľúčovou štvoricou — čo je presne
/// scenár preteku dvoch procesov, v ktorom **rozhoduje INSERT, nie
/// kontrola** — musia byť rozlíšiteľné: prvý `true` (vložený), druhý
/// `false` (ignorovaný), a na tabuli je stále jeden riadok.
#[tokio::test]
async fn wi338_changes_lisi_vlozeny_od_ignorovany() {
    let shared = store();
    // Router je potrebný: migrácie (a teda aj V21) aplikuje registrácia
    // modulu, nie `Store::open_in_memory()` samo.
    let app = router_with(shared.clone());
    let (_book_id, _token) = book(&app, &shared, "wi338-changes").await;
    let hash = message_hash("predmet", "text upomienky");

    // Zámok držíme len počas zápisov — `q_i64` si pýta ten istý zámok.
    let (prvy, druhy) = {
        let mut s = shared.lock().unwrap();
        let conn = s.module_conn();
        let prvy = reminder_log::record_reminder(
            conn, "book-a", "inv-1", "2026-03-20", CHANNEL, &hash, 1_700_000_000,
        )
        .expect("prvý zápis");
        let druhy = reminder_log::record_reminder(
            conn, "book-a", "inv-1", "2026-03-20", CHANNEL, &hash, 1_700_000_001,
        )
        .expect("druhý zápis");
        (prvy, druhy)
    };

    assert!(prvy, "prvý beh musí nahlásiť VLOŽENÝ (changes() == 1)");
    assert!(
        !druhy,
        "druhý beh musí nahlásiť IGNOROVANÝ (changes() == 0), nie tichú dvadsať"
    );

    let rows = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_reminder_log WHERE book_id='book-a' AND invoice_id='inv-1'",
        &[],
    );
    assert_eq!(rows, 1, "rozhoduje INSERT, nie kontrola — duplikát nevznikne");

    // Iný kanál je iný riadok: kľúč je štvorica, nie dvojica.
    let iny = {
        let mut s = shared.lock().unwrap();
        reminder_log::record_reminder(
            s.module_conn(),
            "book-a",
            "inv-1",
            "2026-03-20",
            "chat",
            &hash,
            1_700_000_002,
        )
        .expect("zápis do iného kanála")
    };
    assert!(iny, "iný kanál nie je duplikát");
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_reminder_log WHERE book_id='book-a'",
            &[]
        ),
        2,
        "kľúč (book_id, invoice_id, generated_on, channel) rozlišuje kanál"
    );
}

// --- 4) súčet knihy sa po zápise nezmení (podmienka 5) ---------------------

/// **Podmienka 5 OK M2 #4201 — záväzné.** Súčet knihy sa skladá z
/// per-modulových `checksum_feed()` a nová tabuľa v ňom **nie je**. Toto je
/// jediná poistka, že `FIN_PROJECTION_VERSION` nemusí rásť: keby niekto
/// pridal feed `fin_reminder_log`, súčet by sa po zápise zmenil a tento test
/// sčervenie (negatívna kontrola karty to overuje — test nie je dekorácia).
///
/// **Prečo test nemeria `GET …/books/{b}` dvakrát.** Súčet sa počíta lenivo
/// a cacheuje (D-59, `book_checksum`): po každej operácii je cache neplatná
/// (`checksum_version = 0`) a ďalší read ju dopočíta. Dva čítania bez
/// operácie medzi nimi by vrátili **tú istú uloženú hodnotu** a test by
/// tváril, že porovnáva dve definície súčtu, hoci porovnáva cache samu so
/// sebou. Práve touto chybou prvá verzia testu prešla negatívnou kontrolou
/// (c) — preto sú tu tri merané poistky:
/// 1. pridanie príjemcu **musí** súčet posunúť → meraná hodnota sa po
///    operácii skutočne dopočíta, nie je to zamrznuté číslo;
/// 2. po neutralnej operácii je `checksum_version == 0` → cache je otvorená
///    a nasledujúci read **počíta**;
/// 3. neutralný spúšťač je `settings_update`: `fin_setting` nie je vo feede
///    (nie je odvoditeľná z logu — komentár pri feedoch), takže tá operácia
///    sama súčet neposunie a jediné, čo sa v dopočítanom súčte môže objaviť,
///    je riadok upomienky.
#[tokio::test]
async fn wi338_sucet_knihy_sa_po_zapise_nezmeni() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi338-checksum").await;
    let cp = make_payee(&app, &token, &book_id, "Dodávateľ Sucet").await;
    invoice_id_of(
        &app,
        &token,
        &book_id,
        invoice_body("FA-338-C1", "2026-01-10", "2026-02-10", &cp),
    )
    .await;

    let pred = checksum(&app, &token, &book_id).await;
    // Poistka 1: po operácii sa súčet dopočíta — pridanie príjemcu ho posunie.
    make_payee(&app, &token, &book_id, "Druhy Dodávateľ").await;
    let zaklad = checksum(&app, &token, &book_id).await;
    assert_ne!(
        pred, zaklad,
        "súčet sa po operácii musí dopočítať (D-59); inak by tento test \
         porovnával cache samu so sebou a bol by slepý"
    );

    // Riadok do logu — MIMO logu operácií, takže cache sám neplatní.
    let outcomes = evaluate(&shared, &book_id, TODAY, CHANNEL);
    assert_eq!(outcomes.len(), 1, "zápis sa skutočne stal: {outcomes:?}");
    assert_eq!(
        log_rows(&shared, &book_id),
        1,
        "seeding nesmie byť vacuálny — riadok v logu je"
    );

    // Poistka 2 + 3: neutralná operácia otvorí cache; ďalší read POČÍTA.
    let (status, resp) = put_setting(&app, &token, &book_id, KEY_REMINDER_OVERDUE_DAYS, "7").await;
    assert!(status.is_success(), "nastavenie knihy: {resp}");
    assert_eq!(
        q_i64(
            &shared,
            "SELECT checksum_version FROM fin_projection_meta WHERE book_id = ?1",
            &[&book_id]
        ),
        0,
        "operácia musí neplatniť cache súčtu (D-59) — inak by nasledujúci \
         read vrátil starú hodnotu a meranie by bolo klamanie"
    );

    let po = checksum(&app, &token, &book_id).await;
    assert_eq!(
        zaklad, po,
        "súčet knihy sa nesmie zmeniť po zápise do fin_reminder_log — tabuľa \
         je MIMO logu operácií a nie je vo feede (podmienka 5 OK M2 #4201)"
    );
    // Poistka, že test nemeria prázdnu knihu: súčet je neprázdny reťazec.
    assert!(!po.is_empty(), "checksum musí byť nenulová hodnota");
}

/// **Druhý uhol tej istej podmienky:** definícia súčtu (`compute_book_checksum`)
/// nesmie o novej tabuli vôbec vedieť. Zdrojové meranie s poistkou, že telo
/// funkcie bolo naozaj nájdené — inak by bol test vacuálny.
#[test]
fn wi338_log_nieje_v_feede_suctu() {
    let src = include_str!("../src/modules/finance.rs");
    let start = src
        .find("fn compute_book_checksum")
        .expect("compute_book_checksum musí existovať v finance.rs");
    let end = start
        + src[start..]
            .find("// --- projekcia")
            .expect("za funkciou checksum je hranica sekcie projekcie");
    let body = &src[start..end];
    assert!(
        body.contains("checksum_feed"),
        "telo compute_book_checksum nenájdené — brána by bola vacuálna"
    );
    assert!(
        !body.contains("reminder_log"),
        "compute_book_checksum by čítal fin_reminder_log — potom by bol bump \
         FIN_PROJECTION_VERSION na mieste a podmienka 5 OK M2 #4201 by bola \
         porušená (V20 dvhol 14 -> 15 práve preto, že pridal feed)"
    );
}

// --- 5) WI 295: rebuild wipe, PURGE_SQL, COUNT_SQL (podmienka 4) -----------

/// **Podmienka 4 OK M2 #4201:** nová tabuľa má **wipe pri rebuilde knihy**.
/// Na rozdiel od ostatných tabúľ ju replay **neobnoví** — nie je za ňou
/// žiadna operácia (tabuľa je mimo logu). Dôsledok je zdokumentovaný v
/// kóde: po rebuildu kniha nevie, kedy naposledy upomínala. Druhá kniha sa
/// rebuildom dotknutá byť nesmie.
#[tokio::test]
async fn wi338_rebuild_knihy_vymaze_log() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_a, token_a) = book(&app, &shared, "wi338-rb-a").await;
    let (book_b, token_b) = book(&app, &shared, "wi338-rb-b").await;
    let cp_a = make_payee(&app, &token_a, &book_a, "Dodávateľ A").await;
    let cp_b = make_payee(&app, &token_b, &book_b, "Dodávateľ B").await;
    invoice_id_of(
        &app,
        &token_a,
        &book_a,
        invoice_body("FA-338-RBA", "2026-01-10", "2026-02-10", &cp_a),
    )
    .await;
    invoice_id_of(
        &app,
        &token_b,
        &book_b,
        invoice_body("FA-338-RBB", "2026-01-10", "2026-02-10", &cp_b),
    )
    .await;
    assert_eq!(evaluate(&shared, &book_a, TODAY, CHANNEL).len(), 1, "A: riadok");
    assert_eq!(evaluate(&shared, &book_b, TODAY, CHANNEL).len(), 1, "B: riadok");
    assert_eq!(log_rows(&shared, &book_a), 1, "seeding A nesmie byť vacuálny");

    let zivy = checksum(&app, &token_a, &book_a).await;
    let rebuilt = {
        let mut s = shared.lock().unwrap();
        finance::rebuild_projection(&mut s, &book_a).expect("rebuild knihy A")
    };
    assert_eq!(rebuilt, zivy, "rebuild z logu = živá projekcia (D-35)");

    assert_eq!(
        log_rows(&shared, &book_a),
        0,
        "rebuild wipe musí vymazať fin_reminder_log tejto knihy (brána WI \
         295: tabuľa je dáta knihy, nie exemptovaná)"
    );
    assert_eq!(
        log_rows(&shared, &book_b),
        1,
        "kniha B nesmie byť rebuildom A dotknutá"
    );
}

/// **Podmienka 4 OK M2 #4201:** `PURGE_SQL` aj `COUNT_SQL`, **nie** `EXEMPT`.
/// Brána WI 295 je schema-driven — keby tabuľa chýbala, zčervenie sama
/// (`wi295_brana_kompletnosti_fin_tabuliek`). Tu sa meria priamo: reálne
/// riadky v logu, delta `COUNT_SQL` pred/za purgom a nula po purgu.
#[tokio::test]
async fn wi338_purge_a_count_sql_vidia_fin_reminder_log() {
    // Konvencia z `finance_wi276_payment_link.rs`: reťazce musia obsahovať
    // presne ten dotaz, ktorý brána hľadá (`DELETE FROM <t>` / `FROM <t>`).
    assert!(
        finance::PURGE_SQL.contains("DELETE FROM fin_reminder_log"),
        "fin_reminder_log musí byť v PURGE_SQL (WI 295), nie v EXEMPT"
    );
    assert!(
        finance::COUNT_SQL.contains("FROM fin_reminder_log"),
        "fin_reminder_log musí byť v COUNT_SQL — admin_module_purge počíta \
         purged = before - after z COUNT_SQL a bez nej hlási zlý počet (WI 295)"
    );

    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi338-purge").await;
    let cp = make_payee(&app, &token, &book_id, "Dodávateľ Purge").await;
    invoice_id_of(
        &app,
        &token,
        &book_id,
        invoice_body("FA-338-P1", "2026-01-10", "2026-02-10", &cp),
    )
    .await;
    assert_eq!(evaluate(&shared, &book_id, TODAY, CHANNEL).len(), 1, "riadok");
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_reminder_log", &[]),
        1,
        "seeding nesmie byť vacuálny — purge bez riadku v tabuli nič nedokazuje"
    );

    let before = q_i64(&shared, finance::COUNT_SQL, &[]);
    {
        let mut s = shared.lock().unwrap();
        s.module_conn()
            .execute_batch(finance::PURGE_SQL)
            .expect("purge modulu");
    }
    let after = q_i64(&shared, finance::COUNT_SQL, &[]);
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_reminder_log", &[]),
        0,
        "PURGE_SQL musí zmazať aj fin_reminder_log — inak ostávajú osirotené \
         riadky s book_id, ktorý už neexistuje (WI 295)"
    );
    assert_eq!(after, 0, "po purgu musí byť COUNT_SQL 0 vrátane logu");
    assert!(
        before >= 6,
        "COUNT_SQL musí počítať aj riadok upomienky; namerané pred purgom: {before}"
    );
}

// --- 6) kôš (D-36, podmienka 8) -------------------------------------------

/// **Podmienka 8 OK M2 #4201:** skartovaná faktúra sa nesmie upomínať, a
/// preto v logu **nesmie mať riadok**. Log viaže na knihu (nie na živú
/// faktúru) a náhľad sa pýta len na faktúry, ktoré prešli bránou koša v
/// `overdue_invoices` — tu sa meria výsledok: živá faktúra riadok má,
/// vyhodená nie.
#[tokio::test]
async fn wi338_trashed_faktura_nema_riadok_v_logu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi338-kos").await;
    let cp = make_payee(&app, &token, &book_id, "Dodávateľ Koš").await;
    let id_trashed = invoice_id_of(
        &app,
        &token,
        &book_id,
        invoice_body("FA-338-T1", "2026-01-10", "2026-02-10", &cp),
    )
    .await;
    invoice_id_of(
        &app,
        &token,
        &book_id,
        invoice_body("FA-338-T2", "2026-01-10", "2026-02-10", &cp),
    )
    .await;

    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/invoices/{id_trashed}"),
        Some(&token),
        Some(json!({"trashed_on": "2026-02-15"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "vyhodenie: {resp}");

    let outcomes = evaluate(&shared, &book_id, TODAY, CHANNEL);
    let cisla: Vec<&str> = outcomes.iter().map(|o| o.number.as_str()).collect();
    assert_eq!(
        cisla,
        vec!["FA-338-T2"],
        "kôš (D-36) sa nesmie upomínať: {cisla:?}"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_reminder_log WHERE invoice_id = ?1",
            &[&id_trashed]
        ),
        0,
        "vyhodená faktúra nesmie mať riadok v logu (podmienka 8 OK M2 #4201)"
    );
    assert_eq!(log_rows(&shared, &book_id), 1, "živá faktúra riadok má");
}

// --- 7) last_reminder z logu: druhý beh v ten istý deň ---------------------

/// **Akceptačné kritérium karty:** `reminder_due` dostane `last_reminder` z
/// logu a neupomína dvakrát v ten istý deň. Pred WI 338 bol parameter
/// `last_reminder` vždy `None` — nikdo mu nedal odpoveď. Tu sa meria, že
/// odpoveď existuje: druhý beh v ten istý deň nevráti žiadny výsledok a
/// tretí beh po intervalu (predvolené opakovanie 7 dní) áno.
#[tokio::test]
async fn wi338_last_reminder_druhy_beh_v_ten_isty_den_neupomina() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi338-last").await;
    let cp = make_payee(&app, &token, &book_id, "Dodávateľ Last").await;
    let invoice_id = invoice_id_of(
        &app,
        &token,
        &book_id,
        invoice_body("FA-338-L1", "2026-01-10", "2026-02-10", &cp),
    )
    .await;

    let prvy = evaluate(&shared, &book_id, TODAY, CHANNEL);
    assert_eq!(prvy.len(), 1, "prvý beh upomína: {prvy:?}");

    // `last_reminder` sa číta z logu tou istou funkciou ako v produkcii.
    let last = {
        let s = shared.lock().unwrap();
        reminder_log::last_generated_on(s.read_conn(), &book_id, &invoice_id, CHANNEL)
            .expect("čítanie poslednej upomienky")
    };
    assert_eq!(
        last.as_deref(),
        Some(TODAY),
        "log musí vrátiť last_reminder = deň, ku ktorému upomienka vznikla"
    );

    // Druhý beh v ten istý deň: bránou `reminder_due` neprejde.
    assert!(
        evaluate(&shared, &book_id, TODAY, CHANNEL).is_empty(),
        "dva behy v ten istý deň = žiadna ďalšia upomienka"
    );
    // O tri dni neskôr: pod predvoleným opakovaním (7) stále nie.
    assert!(
        evaluate(&shared, &book_id, "2026-03-23", CHANNEL).is_empty(),
        "interval 7 dní nesmie pretnúť skôr"
    );
    // O sedem dní: áno, a je to VLOŽENÝ, nie duplikát.
    let po_intervale = evaluate(&shared, &book_id, "2026-03-27", CHANNEL);
    assert_eq!(po_intervale.len(), 1, "po intervale sa upomína znova");
    assert!(po_intervale[0].inserted, "nový kľúč = vložený");
    assert_eq!(
        log_rows(&shared, &book_id),
        2,
        "log je append-only: pribudol druhý riadok, prvý sa neprepísal"
    );
}

// --- 8) čiastočne zaplatená faktúra: zostatok (stráž WI 281) ---------------

/// **Akceptačné kritérium karty:** čiastočne zaplatená faktúra pracuje so
/// **zostatkom** (stráž WI 281 ostáva). Hash v logu je odtlačok textu
/// postaveného na `remaining_minor`, nie na celej sume — merané priamo:
/// rovnaký hash ako text zostatku, **inaký** hash ako text celej sumy.
#[tokio::test]
async fn wi338_ciastocne_zaplatena_pracuje_so_zostatkom() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi338-zostatok").await;
    let cp = make_payee(&app, &token, &book_id, "Dodávateľ Zostatok").await;
    let invoice_id = invoice_id_of(
        &app,
        &token,
        &book_id,
        invoice_body("FA-338-Z1", "2026-01-10", "2026-02-10", &cp),
    )
    .await;
    // Príjem 40 000 a noha na faktúru: zostatok 121 000 − 40 000 = 81 000.
    let tx_id = make_income_tx(&app, &token, &book_id, "400.00").await;
    pay(&app, &token, &book_id, &tx_id, &invoice_id, 40_000).await;

    let found = overdue(&shared, &book_id, TODAY, 7);
    assert_eq!(found.len(), 1, "čiastočne uhradená pohľadávka sa upomína");
    assert_eq!(
        found[0].remaining_minor, 81_000,
        "WI 281: suma v detekcii je zostatok, nie celok"
    );

    let outcomes = evaluate(&shared, &book_id, TODAY, CHANNEL);
    assert_eq!(outcomes.len(), 1, "riadok vznikne: {outcomes:?}");

    // Hash v logu = hash textu postaveného na ZOSTATKU.
    let msg_zostatok = build_reminder(
        &found[0].number,
        found[0].remaining_minor,
        &found[0].currency,
        found[0].days_overdue,
    )
    .expect("text upomienky (zostatok)");
    let msg_celok = build_reminder(
        &found[0].number,
        found[0].amount_minor,
        &found[0].currency,
        found[0].days_overdue,
    )
    .expect("text upomienky (celok)");
    let ulozene = q_text(
        &shared,
        "SELECT message_hash FROM fin_reminder_log WHERE book_id = ?1 AND invoice_id = ?2",
        &[&book_id, &invoice_id],
    );
    assert_eq!(
        ulozene,
        message_hash(&msg_zostatok.subject, &msg_zostatok.text),
        "log uchováva odtlačok textu zo ZOSTATKU (WI 281)"
    );
    assert_ne!(
        ulozene,
        message_hash(&msg_celok.subject, &msg_celok.text),
        "odtlačok textu celej sumy je iný — keby sa log zhodoval, WI 281 \
         by sa stratila (stráž WI 281 nesmie sčervenieť)"
    );
}

// --- 9) hlasný kód: prázdny kanál (D-64) ----------------------------------

/// Prázdny kanál nie je duplikát ani nevinná hodnota: bol by to kľúč, ktorý
/// nerozlišuje, kam upomienka patrí. Hlasný kód, nie tichý default (D-64).
#[tokio::test]
async fn wi338_prazdny_kanal_hlasny_reminder_channel_invalid() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _token) = book(&app, &shared, "wi338-kanal").await;
    let s = shared.lock().unwrap();
    let e = evaluate_and_record(s.read_conn(), &book_id, TODAY, "  ", 1_700_000_000)
        .expect_err("prázdny kanál musí zlyhať hlasne");
    assert!(
        e.contains(CODE_REMINDER_CHANNEL_INVALID),
        "očakávam {CODE_REMINDER_CHANNEL_INVALID}, prišlo: {e}"
    );
}
