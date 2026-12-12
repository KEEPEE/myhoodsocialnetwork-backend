#![cfg(feature = "module-finance")]
//! **F18j rez 2 (MYHSN-85 / WI 61):** rozpočet ako **bežná podpísaná
//! `fin.op`** — rovnakou write-cestou ako manuálna transakcia, **bez novej
//! tabuľky** (žiadne V15, D-100).
//!
//! Karta: rozpočet sa uchováva v **existujúcej štruktúre** (log operácií —
//! `budget_set`/`budget_delete`), append + `parse_op` Live + `gate_op` +
//! `apply_op` v **jednej SQLite transakcii** (`rest_accounts::submit_core`).
//! Skutočnosť (`actual`) už materializovaná je — `fin_transaction`;
//! čerpanie počíta doména rez 1 z transakcií, nikdy ho neukladá klient.
//!
//! Čo tento súbor dokazuje (každý test menuje mechanizmus, ktorý hryzie):
//! - `budget_set_nepotrebuje_novu_tabulku` — zápis pridá riadok **len** do
//!   `fin_applied_op`; rebuild z logu rozpočet prehrá bez chyby a súčet sa
//!   nemení (rozpočet je fakt logu, nie projekcie — materializácia by bola
//!   migrácia V15);
//! - `dva_submit_rovnakeho_op_id_jeden_marker` — **idempotencia** cez
//!   `fin_applied_op`: druhý submit tej istej `op_id` neposunie súčet;
//! - `reader_nesmie_zapisovat_rozpocet` — matica rolí (knižný fakt
//!   spravuje Vlastník/Správca, accountant/member/reader nie);
//! - `rozpocet_na_neexistujucu_kategoriu_zlyha_hlasne` — brána, nie tichý
//!   rozpočet do nikoho (`category_not_found`);
//! - `rozpocet_v_inej_mene_nez_kniha_zlyha_hlasne` — rez 1 uzavrel, že
//!   riadok v inej mene než mena knihy je chyba, nie tichá konverzia;
//!   rozpočet na tom stojí a brána to drží kódom `budget_currency`;
//! - `mierka_je_z_currency_scale_knihy_nie_z_tichej_dva` — JPY (škála 0)
//!   akceptuje celočíselnú sumu a odmietne `10.50`; EUR (škála 2) odmietne
//!   `10.000` — mierku drží brána podľa `currency_scale` knihy (D-74/D-75);
//! - `ziva_cesta_hist_rozpctu_pada_s_kodom_unknown_field` — tá istá
//!   operácia, ktorú rebuild a restore prijmú (unit testy
//!   `wi61_rebuild_prija_hist_rozpocet_a_zivo_padne_s_kodom` v `finance.rs`
//!   a `wi61_restore_prija_archiv_s_hist_rozpctom` v `finance_backup.rs`),
//!   padne naživo s konkrétnym kódom, nie s fallbackom `rejected`.
//!
//! Harness je zhodný s `finance_wi59_plans.rs` (integračné testy zdieľajú
//! jeden spôsob prístupu k ruletám).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::modules::ModuleLimits;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance::{self, budgets, rest_accounts};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi59_plans.rs`) ----------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(node::store::Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi61-test-media")),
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

/// Kniha + účet + **jedna kategória** (rozpočet meria po kategóriách —
/// rez 1). Vracia `(book_id, category_id, owner_id, token)`.
async fn book_with_category(
    app: &axum::Router,
    shared: &SharedStore,
    name: &str,
    currency: &str,
) -> (String, String, [u8; 32], String) {
    let seed = seed_for(&format!("book-{name}"));
    let (owner_id, token) = make_session(shared, &format!("owner-{name}"), &[&seed]);
    let (status, resp) = call(
        app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        // **mena knihy** (nie len účtu): brána rozpočtu stráži menu a mierku
        // voči `fin_book.currency`/`currency_scale` — rozpočet je knižný
        // fakt, nie účetový (rez 1: riadok v inej mene než mena knihy = chyba)
        Some(json!({"name": name, "template": "empty", "settings": {"currency": currency}})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha: {resp}");
    let book_id = resp["book"]["book_id"].as_str().unwrap().to_string();
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(&token),
        Some(json!({"name": "Hlavný účet", "type": "checking", "currency": currency})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "účet: {resp}");
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/categories"),
        Some(&token),
        Some(json!({"name": "Jedlo", "kind": "expense"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kategória: {resp}");
    let category_id = resp["category_id"].as_str().unwrap().to_string();
    (book_id, category_id, owner_id, token)
}

/// Prázdne limity = defaulty modulu (rovnako ako WS v `ws.rs`).
fn limits() -> ModuleLimits {
    ModuleLimits::new(BTreeMap::new())
}

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, p, |r| r.get(0))
        .unwrap_or(0)
}

fn checksum(shared: &SharedStore, book_id: &str) -> String {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    finance::book_checksum(s.read_conn(), book_id).unwrap()
}

fn budget_data(budget_id: &str, category_id: &str, amount: &str, currency: &str) -> Value {
    json!({
        "budget_id": budget_id,
        "category_id": category_id,
        "year": 2026,
        "month": 1,
        "amount": amount,
        "currency": currency,
    })
}

// --- testy ------------------------------------------------------------------

#[tokio::test]
async fn budget_set_nepotrebuje_novu_tabulku() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, category_id, owner, _tok) =
        book_with_category(&app, &shared, "wi61-storage", "EUR").await;

    let count_sql = finance::COUNT_SQL;
    let before = q_i64(&shared, count_sql, &[]);
    let sum_before = checksum(&shared, &book_id);

    // rozpočet = fin.op v logu (tou istou write-cestou, `submit_core`)
    let op_id = "61000000-0000-4000-8000-000000000001";
    let ack = rest_accounts::submit_core(
        &shared,
        &limits(),
        &owner,
        &book_id,
        "budget_set",
        budget_data("11111111-1111-4111-8111-111111111111", &category_id, "120.00", "EUR"),
        None,
        op_id,
    )
    .unwrap();
    assert_eq!(ack["op_id"], json!(op_id));

    // **Žiadna nová tabuľka:** projekcia pribudla len v `fin_applied_op`
    // (markér aplikácie; `fin_projection_meta` je riadok na knihu už od
    // jej vytvorenia — upsert, nie insert). Rozpočet sám nematerializujeme
    // — materializácia by bola nová tabuľka, teda migrácia V15 (D-100).
    let after = q_i64(&shared, count_sql, &[]);
    assert_eq!(after - before, 1, "rozpočet nesmie pridať riadok v žiadnej projekčnej tabuľke");

    // rebuild z logu rozpočet prehrá bez chyby a súčet je stabilný
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    finance::rebuild_projection(&mut s, &book_id).unwrap();
    drop(s);
    assert_eq!(checksum(&shared, &book_id), sum_before, "rozpočet nemení súčet projekcie");

    // tombstone: budget_delete je aditívny fakt, nie hard delete (D-09)
    let del = rest_accounts::submit_core(
        &shared,
        &limits(),
        &owner,
        &book_id,
        "budget_delete",
        json!({"budget_id": "11111111-1111-4111-8111-111111111111"}),
        None,
        "61000000-0000-4000-8000-000000000002",
    )
    .unwrap();
    assert!(del["record_hash"].is_string());
    assert_eq!(checksum(&shared, &book_id), sum_before, "tombstone nemení súčet");
}

#[tokio::test]
async fn dva_submit_rovnakeho_op_id_jeden_marker() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, category_id, owner, _tok) =
        book_with_category(&app, &shared, "wi61-idem", "EUR").await;
    let data = budget_data("22222222-2222-4222-8222-222222222222", &category_id, "99.00", "EUR");
    let op_id = "61000000-0000-4000-8000-000000000003";

    let ack1 = rest_accounts::submit_core(
        &shared, &limits(), &owner, &book_id, "budget_set", data.clone(), None, op_id,
    )
    .unwrap();
    let sum1 = checksum(&shared, &book_id);
    rest_accounts::submit_core(&shared, &limits(), &owner, &book_id, "budget_set", data, None, op_id)
        .expect("druhý submit tej istej op_id musí prejsť (idempotencia, nie conflict)");

    assert_eq!(ack1["op_id"], json!(op_id));
    let applied = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_applied_op WHERE op_id = ?1",
        &[&op_id],
    );
    assert_eq!(applied, 1, "op_id aplikovaný práve raz (fin_applied_op)");
    assert_eq!(checksum(&shared, &book_id), sum1, "druhý submit nesmie meniť súčet");
}

#[tokio::test]
async fn reader_nesmie_zapisovat_rozpocet() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, category_id, _owner, _tok) =
        book_with_category(&app, &shared, "wi61-roles", "EUR").await;
    // pridaj Čitateľa cez REST (owner token); `account` je **username**
    let seed = seed_for("reader-wi61");
    let (reader_id, _reader_tok) = make_session(&shared, "reader-wi61", &[&seed]);
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&_tok),
        Some(json!({"account": "reader-wi61", "role": "reader"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "member add: {resp}");
    let err = rest_accounts::submit_core(
        &shared,
        &limits(),
        &reader_id,
        &book_id,
        "budget_set",
        budget_data("12121212-1212-4212-8212-121212121212", &category_id, "5.00", "EUR"),
        None,
        "61000000-0000-4000-8000-000000000004",
    )
    .expect_err("Čitateľ nesmie písať rozpočet");
    assert!(format!("{err:?}").contains("not_manager"));
}

#[tokio::test]
async fn accountant_nesmie_zapisovat_rozpocet() {
    // rozpočet je knižný plánovací fakt — matica ho stavia na riadok
    // Vlastník/Správca (rovnako ako plány), nie na transakčný riadok,
    // ktorý Účtovníkovi patrí
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, category_id, _owner, _tok) =
        book_with_category(&app, &shared, "wi61-acct", "EUR").await;
    let seed = seed_for("acct-wi61");
    let (acct_id, _acct_tok) = make_session(&shared, "acct-wi61", &[&seed]);
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&_tok),
        Some(json!({"account": "acct-wi61", "role": "accountant"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "member add: {resp}");
    let err = rest_accounts::submit_core(
        &shared,
        &limits(),
        &acct_id,
        &book_id,
        "budget_set",
        budget_data("13131313-1313-4313-8313-131313131313", &category_id, "5.00", "EUR"),
        None,
        "61000000-0000-4000-8000-000000000005",
    )
    .expect_err("Účtovník nesmie písať rozpočet (správa knižného plánu)");
    assert!(format!("{err:?}").contains("not_manager"));
}

#[tokio::test]
async fn rozpozet_na_neexistujucu_kategoriu_zlyha_hlasne() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _category_id, owner, _tok) =
        book_with_category(&app, &shared, "wi61-ghost", "EUR").await;
    let ghost = "88888888-8888-4888-8888-888888888888";
    let err = rest_accounts::submit_core(
        &shared,
        &limits(),
        &owner,
        &book_id,
        "budget_set",
        budget_data("99999999-9999-4999-8999-999999999999", ghost, "10.00", "EUR"),
        None,
        "61000000-0000-4000-8000-000000000006",
    )
    .expect_err("rozpočet na neexistujúcu kategóriu musí padnúť pri zápise");
    assert!(format!("{err:?}").contains("category_not_found"));
}

#[tokio::test]
async fn rozpozet_v_inej_mene_nez_kniha_zlyha_hlasne() {
    // rez 1: riadok v inej mene než mena knihy je chyba (CurrencyMismatch),
    // nie tichá konverzia — rozpočet na tom stojí a brána to drží kódom
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, category_id, owner, _tok) =
        book_with_category(&app, &shared, "wi61-currency", "EUR").await;
    let err = rest_accounts::submit_core(
        &shared,
        &limits(),
        &owner,
        &book_id,
        "budget_set",
        budget_data("14141414-1414-4414-8414-141414141414", &category_id, "2500.00", "CZK"),
        None,
        "61000000-0000-4000-8000-000000000007",
    )
    .expect_err("rozpočet v inej mene než mena knihy musí padnúť");
    let text = format!("{err:?}");
    assert!(text.contains("budget_currency"), "kód musí byť budget_currency: {text}");
}

#[tokio::test]
async fn mierka_je_z_currency_scale_knihy_nie_z_tichej_dva() {
    // JPY: škála 0 — celočíselná suma prejde, `10.50` padá na amount_format
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, category_id, owner, _tok) =
        book_with_category(&app, &shared, "wi61-jpy", "JPY").await;
    rest_accounts::submit_core(
        &shared,
        &limits(),
        &owner,
        &book_id,
        "budget_set",
        budget_data("15151515-1515-4515-8515-151515151515", &category_id, "1000", "JPY"),
        None,
        "61000000-0000-4000-8000-000000000008",
    )
    .expect("JPY: celočíselná suma (škála 0) musí prejsť");
    let err = rest_accounts::submit_core(
        &shared,
        &limits(),
        &owner,
        &book_id,
        "budget_set",
        budget_data("16161616-1616-4616-8616-161616161616", &category_id, "10.50", "JPY"),
        None,
        "61000000-0000-4000-8000-000000000009",
    )
    .expect_err("JPY: `10.50` nesmie prejsť — mierka je z currency_scale");
    let text = format!("{err:?}");
    assert!(text.contains("amount_format"), "kód musí byť amount_format: {text}");
    assert!(
        text.contains("presne 0 desatinných miest"),
        "JPY kniha nesmie dostať tichú škálu 2: {text}"
    );

    // EUR: škála 2 — `10.00` prejde, `10.000` padá
    let (book_id, category_id, owner, _tok) =
        book_with_category(&app, &shared, "wi61-eur", "EUR").await;
    rest_accounts::submit_core(
        &shared,
        &limits(),
        &owner,
        &book_id,
        "budget_set",
        budget_data("17171717-1717-4717-8717-171717171717", &category_id, "10.00", "EUR"),
        None,
        "61000000-0000-4000-8000-00000000000a",
    )
    .expect("EUR: kanonická suma musí prejsť");
    let err = rest_accounts::submit_core(
        &shared,
        &limits(),
        &owner,
        &book_id,
        "budget_set",
        budget_data("18181818-1818-4818-8818-181818181818", &category_id, "10.000", "EUR"),
        None,
        "61000000-0000-4000-8000-00000000000b",
    )
    .expect_err("3 desatinné miesta pri škále 2 musia padnúť");
    assert!(format!("{err:?}").contains("amount_format"));
}

#[tokio::test]
async fn ziva_cesta_hist_rozpctu_pada_s_kodom_unknown_field() {
    // Druhá strana pravidla #1788: tú istú operáciu, ktorú rebuild
    // (`wi61_rebuild_prija_hist_rozpocet_a_zivo_padne_s_kodom`) a restore
    // (`wi61_restore_prija_archiv_s_hist_rozpctom`) prijmú so zhodným
    // súčtom, musí živá REST/WS cesta odmietnuť s **konkrétnym kódom** —
    // nie s fallbackom `rejected` (pravidlo REJECT_CODES, D-68).
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, category_id, owner, _tok) =
        book_with_category(&app, &shared, "wi61-hist", "EUR").await;
    let mut data = budget_data("19191919-1919-4919-8919-191919191919", &category_id, "120.00", "EUR");
    data["amunt"] = json!("120.00"); // kľúč, ktorý živá cesta odmieta
    let envelope = data.clone(); // Replay kontrola až po odoslaní — bez kópie by to bol use-after-move
    let err = rest_accounts::submit_core(
        &shared,
        &limits(),
        &owner,
        &book_id,
        "budget_set",
        data,
        None,
        "61000000-0000-4000-8000-00000000000c",
    )
    .expect_err("živá cesta MUSÍ odmietnuť neznámy kľúč");
    let text = format!("{err:?}");
    assert!(text.contains("unknown_field"), "kód musí byť unknown_field: {text}");
    assert!(!text.contains("\"rejected\""), "nesmie to byť fallback rejected: {text}");
    // a Replay ten istý tvar prijme — presne to rebuild/restore testy tvrdia
    assert!(
        budgets::validate_shape("budget_set", &envelope, finance::ParseMode::Replay).is_ok(),
        "Replay musí prijať to, čo Live odmietol"
    );
}
