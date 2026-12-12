#![cfg(feature = "module-finance")]
//! **WI 350 (F18l rez 1, krok 1):** investície — schéma `fin_stock`,
//! `fin_trade`, `fin_price` (migrácia **V23**, písomné OK riaditeľa
//! **#4840**, variant A: LOT ako stĺpec riadku nákupu s parciálnym unikátnym
//! indexom, žiadna tabuľa `fin_lot`; `closed_at` na `fin_stock` vynechaný,
//! lebo doménový `CloseStock` dátum nenesie).
//!
//! **Krok 1 je len schéma + feede + bump verzií.** Operácie (`OP_TYPES`),
//! brána (`gate_op`, `pre_append_check`, `validate_shape`) a `apply_op`
//! patria druhému rezu karty — preto tento súbor **nevola žiadnu operáciu**:
//! riadky vkládá priamo SQL (`module_exec`) a kontroluje miesta, ktoré sa
//! musia meniť spolu (rebrík, `PURGE_SQL`, `COUNT_SQL`, feede, wipe rebuildu).
//!
//! Dôkazy:
//! - **doména diktuje abecedu** (`wi350_ddl_kody_sedia_s_doménou`):
//!   `CHECK`-zoznamy sa vyberajú priamo z migračného DDL a porovnávajú s
//!   `as_str()`/`ALL` doménových enumov (`CashEffect`, `PriceSource`) —
//!   presne toto pri WI 349 chýbalo, teraz to doména umožňuje (D-37);
//! - **WI 295** (`wi350_purge_a_count_sql_vidia_fin_stock_fin_trade_fin_price`):
//!   tri nové tabule sú dáta knihy → `PURGE_SQL` aj `COUNT_SQL`, merané aj
//!   deltou nad `COUNT_SQL`, nie len reťazcami;
//! - **rebrík** drží stráž `d62_finance_ladder_matches_schema_version` v
//!   `finance.rs` (unit test, beží v `--lib`); tento súbor ju **neduplikuje**
//!   a namiesto toho meria to, čo d62 nemeria: **wipe rebuildu**
//!   (`wi350_wipe_rebuildu_vymaze_nove_tabule_a_nesmie_riadky_inych_knih`)
//!   mažie per kniha aj tri nové tabule — inak by replay druhého rezu
//!   narazil na PRIMARY KEY (tá istá logika ako WI 276 pre `fin_payment_link`);
//! - **feede** (`wi350_feed_sedi_s_projekcia_verzie`): súčet sa zmení, keď
//!   tabule nie sú prázdne — preto `FIN_PROJECTION_VERSION` rastie 16 → 17
//!   (D-35: rebuild = recompute, nie prepis dát).
//!
//! Peniaze: i64 minor units s príponou `_minor` (D-68); kusy a ceny `TEXT`,
//! nikdy REAL (D-35 / `price.rs:5-11`). `ts` hodnoty sú pevné čísla, nikdy
//! `now()` — test musí byť deterministický.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use finance_dom::{CashEffect, PriceSource};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance;
use node::modules::finance::investments;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (vzor `finance_wi349_asset_ops.rs` / `finance_wi295`) ---------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi350-test-media")),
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
            Err(e) => panic!("nie JSON pre {method} {path} (status {status}): {e}"),
        }
    };
    (status, json)
}

/// Založ knihu RESTom; vráti `(book_id, token, author_hex)`.
async fn book_rest(app: &axum::Router, shared: &SharedStore, name: &str) -> (String, String, String) {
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

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, p, |r| r.get(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
}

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

/// **Krok 1 ešte nepozná operácie** (`apply_op` pre investície doplní druhý
/// rez), takže riadky vkládame priamo SQL — `module_exec` je `execute_batch`
/// na spojením modulu, teda tými istými dverami, akými beží `PURGE_SQL`.
/// Vkladuje jednu akciu, jeden NÁKUP s LOTom (vetva `CHECK` pre
/// `buy`/`sell`) a jeden manuaálny cenový bod — po jednom riadku v každej
/// zo troch tabúľ. `created_at` je pevné číslo, nikdy `now()`.
fn insert_investment_rows(shared: &SharedStore, book_id: &str, key: &str) {
    let stock_id = format!("f3f3f3f3-0000-4000-8000-{key}00000001");
    let trade_id = format!("f3f3f3f3-0000-4000-8000-{key}00000002");
    let lot_id = format!("f3f3f3f3-0000-4000-8000-{key}00000003");
    let sql = format!(
        "INSERT INTO fin_stock (book_id, stock_id, account_id, name, symbol, note, opened_on, created_at, created_by, version) \
         VALUES ('{book_id}', '{stock_id}', 'a1a1a1a1-1111-4111-8111-111111111111', 'ACME', 'ACME', '', '2026-01-01', 1767225600, 'aa', 1);
         INSERT INTO fin_trade (book_id, trade_id, stock_id, lot_id, trade_type, date, units, unit_price, gross_minor, commission_minor, amount_minor, created_at, created_by) \
         VALUES ('{book_id}', '{trade_id}', '{stock_id}', '{lot_id}', 'buy', '2026-01-05', '10', '1234.5', 12345, 100, NULL, 1767225601, 'aa');
         INSERT INTO fin_price (book_id, stock_id, date, price, source, provider, created_at, created_by) \
         VALUES ('{book_id}', '{stock_id}', '2026-01-06', '1234.5', 'manual', NULL, 1767225602, 'aa');"
    );
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    node::modules::module_exec(&mut s, &sql).expect("vlož riadky do fin_stock/fin_trade/fin_price");
}

fn count_table(shared: &SharedStore, table: &str, book_id: &str) -> i64 {
    q_i64(
        shared,
        &format!("SELECT COUNT(*) FROM {table} WHERE book_id = ?1"),
        &[&book_id],
    )
}

// ===========================================================================
// 1) abecedu diktuje doména (D-37)
// ===========================================================================

/// **Kódy diktuje doména, nie DDL** (D-37). Vyberáme `CHECK`-zoznamy priamo
/// z migračného reťazca a porovnávame s `as_str()`/`ALL` enumov
/// `finance_dom`. Presne toto meranie pri WI 349 chýbalo — teraz ho doména
/// umožňuje (`CashEffect::as_str()`/`ALL`, `PriceSource::as_str()`/`ALL`).
/// Ak niekto pridá kód do domény a zabudne na DDL (alebo napíše do DDL kód,
/// ktorý doména nepozná), test padne na oboch smeroch.
#[test]
fn wi350_ddl_kody_sedia_s_doménou() {
    fn check_codes(needle: &str) -> Vec<String> {
        let at = investments::MIGRATION_V23
            .find(needle)
            .unwrap_or_else(|| panic!("DDL musí obsahovať `{needle}`: {}", investments::MIGRATION_V23));
        let rest = &investments::MIGRATION_V23[at + needle.len()..];
        let close = rest.find(')').expect("uzavretie zoznamu CHECK");
        rest[..close]
            .split(',')
            .map(|s| s.trim().trim_matches('\'').to_string())
            .collect()
    }
    fn sorted(mut v: Vec<String>) -> Vec<String> {
        v.sort();
        v
    }

    // `trade_type`: kusové obchody (buy/sell/transfer) + peňažné pohyby,
    // a tie diktuje `CashEffect` — DDL nesmie niesť vlastný zoznam (D-37).
    let trade = check_codes("CHECK (trade_type IN (");
    let mut expected: Vec<String> = vec!["buy".to_string(), "sell".to_string(), "transfer".to_string()];
    expected.extend(CashEffect::ALL.iter().map(|e| e.as_str().to_string()));
    assert_eq!(
        sorted(trade.clone()),
        sorted(expected),
        "`CHECK(trade_type …)` musí byť abeceda domény: buy/sell/transfer + `CashEffect::ALL`"
    );
    // Oba smery pre peňažnú časť abecedy.
    for code in &trade {
        if matches!(code.as_str(), "buy" | "sell" | "transfer") {
            continue;
        }
        assert!(
            CashEffect::ALL.iter().any(|e| e.as_str() == code),
            "doména nepozná peňažný kód `{code}` z DDL"
        );
    }
    for e in CashEffect::ALL {
        assert!(
            trade.iter().any(|c| c.as_str() == e.as_str()),
            "DDL neobsahuje peňažný kód domény `{}`",
            e.as_str()
        );
    }

    // `source`: abeceda `PriceSource` (dva diskriminátory; meno
    // poskytovateľa patrí do stĺpca `provider`, nie do abecedy).
    let source = check_codes("CHECK (source IN (");
    assert_eq!(
        sorted(source.clone()),
        sorted(PriceSource::ALL.iter().map(|s| s.to_string()).collect()),
        "`CHECK(source …)` musí byť abeceda domény `PriceSource`"
    );
    for code in &source {
        assert!(
            PriceSource::ALL.contains(&code.as_str()),
            "doména nepozná zdroj ceny `{code}` z DDL"
        );
    }

    // Východisková hodnota `source` je doménový kód `Manual` — inak by
    // `apply` druhého rezu musel duplicovať to, čo doména považuje za
    // východisko (doc 1018 §2.12: »„default ručne“«). DDL je zosúladený
    // medzernikmi, preto porovnávame normalizovaný text.
    let ddl_spaced: String = investments::MIGRATION_V23
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        ddl_spaced.contains(&format!(
            "source TEXT NOT NULL DEFAULT '{}'",
            PriceSource::Manual.as_str()
        )),
        "východisko stĺpca source musí byť doménový kód `manual`: {ddl_spaced}"
    );
}

// ===========================================================================
// 2) WI 295: PURGE/COUNTvidia tri nové tabule
// ===========================================================================

/// **WI 295 (brána wipe/PURGE/COUNT):** nové `fin_` tabule sú dáta knihy,
/// preto musia byť v `PURGE_SQL` **aj** `COUNT_SQL`. Meriame nielen
/// reťazce: delta nad `COUNT_SQL` okolo vloženia troch riadkov je +3 a
/// purge riadky skutočne zmaže. (Replifikácia vzoru
/// `wi349_purge_a_count_sql_vidia_fin_asset`.)
#[tokio::test]
async fn wi350_purge_a_count_sql_vidia_fin_stock_fin_trade_fin_price() {
    for table in ["fin_stock", "fin_trade", "fin_price"] {
        assert!(
            finance::COUNT_SQL.contains(&format!("FROM {table}")),
            "COUNT_SQL musí počítať aj {table} (WI 295)"
        );
        assert!(
            finance::PURGE_SQL.contains(&format!("DELETE FROM {table};")),
            "PURGE_SQL musí mazat aj {table} (WI 295)"
        );
    }

    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _token, _hex) = book_rest(&app, &shared, "wi350-purge").await;

    let pred = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        node::modules::module_count(&mut s, finance::COUNT_SQL).unwrap()
    };
    insert_investment_rows(&shared, &book_id, "1111");
    let po = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        node::modules::module_count(&mut s, finance::COUNT_SQL).unwrap()
    };
    assert_eq!(
        po - pred,
        3,
        "delta = tri riadky (stock + trade + price); bez tabúl v COUNT_SQL \
         by bola 0 a počet by klamal (krok 1 nepíše `fin_applied_op`, lebo \
         neexistuje operácia)"
    );

    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        node::modules::module_exec(&mut s, finance::PURGE_SQL).expect("purge musí prejsť");
    }
    for table in ["fin_stock", "fin_trade", "fin_price"] {
        assert_eq!(
            q_i64(&shared, &format!("SELECT COUNT(*) FROM {table}"), &[]),
            0,
            "purge zmaže aj {table} (WI 295)"
        );
    }
}

// ===========================================================================
// 3) wipe rebuildu: rebrík drží d62, tu meriame wipe
// ===========================================================================

/// Rebrík `1..=FIN_SCHEMA_VERSION` drží stráž
/// `d62_finance_ladder_matches_schema_version` priamo v `finance.rs`
/// (unit test, beží v `--lib`) — tento súbor ju **neduplikuje**. Namiesto
/// toho meria to, čo d62 nemeria: **wipe rebuildu** mažie per kniha aj tri
/// nové tabule a nesmie sa dotknúť riadkov inej knihy (vzor
/// `wi349_wipe_rebuildu_nesme_riadky_inych_knih`).
///
/// Krok 1 ešte nepozná operácie, ktoré by tabule replayom obnovili — preto
/// po rebuildu knihy A sú jej riadky **preč** (wipe funguje, replay je
/// zatiaľ prázdny) a riadky knihy B musia zostať nedotknuté. Druhý rez
/// pridaním `apply_op` obráti stranu dôkazu pre A (riadky sa postavia
/// znova); tento test drží istotu, že wipe je per kniha a pripravený.
#[tokio::test]
async fn wi350_wipe_rebuildu_vymaze_nove_tabule_a_nesmie_riadky_inych_knih() {
    let shared = store();
    let app = router_with(shared.clone());
    let (kniha_a, _t_a, _h_a) = book_rest(&app, &shared, "wi350-wipe-a").await;
    let (kniha_b, _t_b, _h_b) = book_rest(&app, &shared, "wi350-wipe-b").await;

    insert_investment_rows(&shared, &kniha_a, "2222");
    insert_investment_rows(&shared, &kniha_b, "3333");
    for table in ["fin_stock", "fin_trade", "fin_price"] {
        assert_eq!(count_table(&shared, table, &kniha_a), 1, "{table}: A má riadok — wipe má čo mazať");
        assert_eq!(count_table(&shared, table, &kniha_b), 1, "{table}: B má riadok — svedok");
    }

    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &kniha_a).expect("rebuild A musí prejsť");
    }
    for table in ["fin_stock", "fin_trade", "fin_price"] {
        assert_eq!(
            count_table(&shared, table, &kniha_a),
            0,
            "wipe rebuildu musí zmažiť aj {table} (inak replay druhého rezu narazí na PK)"
        );
        assert_eq!(
            count_table(&shared, table, &kniha_b),
            1,
            "rebuild knihy A sa nesmie dotknúť riadkov knihy B v {table}"
        );
    }
}

// ===========================================================================
// 4) feede: bump 16 → 17 nie je dekorácia
// ===========================================================================

/// **Feed hashuje aj label prázdnej tabuľky → definícia súčtu sa zmenila
/// pre každú knihu**, preto `FIN_PROJECTION_VERSION` rastie 16 → 17 a nie
/// je to len schema bump. Súčet sa **musí zmeniť**, keď tabule nie sú
/// prázdne (vzor `wi349_feed_fin_asset_zmeni_sucet`).
#[tokio::test]
async fn wi350_feed_sedi_s_projekcia_verzie() {
    assert_eq!(
        finance::FIN_SCHEMA_VERSION, 31,
        "krok 1 dvíha schému na 23; WI 469 pridáva V24 (`tx_id` v krycoch \
         indexoch, písomné OK riaditeľa) → 24; WI 351 pridáva V25 \
         (fin_saved_filter, písomné OK riaditeľa) → 25; WI 372 pridáva V26 \
         (daňové údaje strán, písomné OK riaditeľa #5772) → 26; WI 532 pridáva \
         V27 (fin_expense_attachment, písomné OK riaditeľa #6414) → 27; WI 536 pridáva V28 (fin_expense_reminder_log, písomné OK riaditeľa #6507) → 28; WI 539 pridáva V29 (fin_member.valid_until, písomné OK riaditeľa #6508) → 29"
    );
    assert_eq!(
        finance::FIN_PROJECTION_VERSION, 21,
        "tri nové feedy menia definíciu súčtu → bump 16 → 17 (D-35); WI 443 \
         dvíha 17 → 18 (apply_txn_transfer píše väzby, D-35); WI 372 dvíha \
         18 → 19 (nové stĺpce fin_payee a fin_invoice idú do feedu oboch \
         tabúľ, D-35/D-59); WI 532 dvíha 19 → 20 (nový feed \
         fin_expense_attachment, D-35)"
    );

    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _hex) = book_rest(&app, &shared, "wi350-feed").await;

    let pred = checksum(&app, &token, &book_id).await;
    insert_investment_rows(&shared, &book_id, "4444");
    // Krok 1 ešte nemá operáciu, ktorá by cache zneplatnila sama; robíme to
    // presne tak, ako to po zápise robí `apply_op` (`checksum = ''`,
    // `checksum_version = 0`) — read potom súčet dopočíta.
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        node::modules::module_exec(
            &mut s,
            &format!(
                "UPDATE fin_projection_meta SET checksum = '', checksum_version = 0 WHERE book_id = '{book_id}';"
            ),
        )
        .expect("zneplatni cache súčtu");
    }
    let po = checksum(&app, &token, &book_id).await;
    assert_ne!(
        pred, po,
        "feedy `fin_stock`/`fin_trade`/`fin_price` musia vstupovať do súčtu knihy"
    );

    // Zdrojový dôkaz: feede sú naozaj zapojené v `compute_book_checksum`
    // (inak bump 16→17 klame) a `investments::checksum_feed` nesie všetky
    // tri labely.
    let src = include_str!("../src/modules/finance.rs");
    let start = src
        .find("fn compute_book_checksum")
        .expect("compute_book_checksum existuje");
    let end = src[start..]
        .find("Ok(h.finalize()")
        .map(|i| start + i)
        .expect("koniec compute_book_checksum");
    assert!(
        src[start..end].contains("investments::checksum_feed"),
        "`fin_stock`/`fin_trade`/`fin_price` musia byť vo feede súčtu (inak bump 16→17 klame)"
    );
    let inv = include_str!("../src/modules/finance/investments.rs");
    for label in ["\"fin_stock\"", "\"fin_trade\"", "\"fin_price\""] {
        assert!(
            inv.contains(label),
            "investments::checksum_feed musí hashovať label {label}"
        );
    }
}
