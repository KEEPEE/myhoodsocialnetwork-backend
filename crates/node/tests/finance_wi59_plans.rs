#![cfg(feature = "module-finance")]
//! **F18h rez 2 (MYHSN-83 / WI 59):** plánovaná transakcia ako **bežná
//! podpísaná `fin.op`** — rovnakou write-cestou ako manuálna transakcia.
//!
//! Karta (pozn. 1960): plán sa uchováva v **existujúcej štruktúre** (log
//! operácií — `plan_create`/`plan_delete`), **nie v novej tabuľke**
//! (žiadne V14, D-100). Generovanie termínu **nevkladá nič do `fin_*`
//! priamo** — ide `rest_accounts::submit_core` (append + `parse_op` +
//! `gate_op` + `apply_op`, jedna transakcia). Idempotencia cez
//! deterministický `op_id` + existujúcu tabuľku `fin_applied_op`.
//!
//! Čo tento súbor dokazuje (každý test menuje mechanizmus, ktorý hryzie):
//! - `plan_operacia_nepotrebuje_novu_tabulku` — zápis plánu pridá riadky
//!   **len** do `fin_applied_op` + `fin_projection_meta`; rebuild z logu
//!   plán prehrá bez chyby a súčet sa nemení (plán je fakt logu, nie
//!   projekcie);
//! - `dva_behy_generovania_jeden_zaznam` — **idempotencia**: dva behy
//!   generovania ⇒ jeden riadok v `fin_transaction`, jedna noha,
//!   **rovnaký kontrolný súčet**, ten istý `op_id`;
//! - `generovanie_prejde_bez_jakejkolvek_notifikacie` — notifikácia je
//!   dôsledok, nie podmienka: write-cesta neobsahuje notifikačný krok a
//!   generovanie aplikuje termín aj s nulovými konzumentmi;
//! - `mierka_je_z_currency_scale_nie_z_tichej_dva` — JPY (škála 0)
//!   akceptuje celočíselnú sumu a odmietne `10.50`; EUR (škála 2)
//!   akceptuje `10.00` a odmietne `10.000` — mierku drží brána podľa
//!   `currency_scale` účtu, nikdy tichá `2` (D-74/D-75);
//! - `plan_v_inej_mene_nez_ucet_zlyha_hlasne` — **blocker M2 z !88:**
//!   EUR účet × CZK plán s `amount 100.00` musí padnúť už pri zápise
//!   hlasným kódom `plan_currency` (**422** — D-126 #2232: nezhoda s menou
//!   cieľového účtu, nie tvar hodnoty; predtým 400). CZK aj EUR majú škálu 2,
//!   takže
//!   stráž mierky (`amount_format`) nezhodu meny nepochytí — chýbala
//!   stráž identity meny (transakcia dedí menu účtu, D-35);
//! - `plan_v_mene_uctu_prejde_a_dedi_menu` — CZK účet × CZK plán prejde
//!   a generovaná noha má minor sumu podľa škály CZK (2) — mena aj
//!   mierka sú z účtu, plán v zhode nič nepreškálova;
//! - `plan_mieriaci_na_neexistujuci_ucet_zlyha_hlasne` — brána, nie
//!   tichý termín do nikoho;
//! - `reader_nesmie_zapisovat_plany` — matica rolí (slovník spravuje
//!   Vlastník/Správca).
//!
//! Harness je zhodný s `finance_wi124_payees.rs` (integračné testy
//! zdieľajú jeden spôsob prístupu k ruletám).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::modules::ModuleLimits;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance::{self, plans, rest_accounts};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi124_payees.rs`) ----------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(node::store::Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi59-test-media")),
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

/// Kniha + jeden účet (ľubovoľná ISO mena — škálu účtu nastavuje mena,
/// D-74; testy tu volia EUR/JPY/CZK). Vracia `(book_id, account_id, owner_id, token)`.
async fn book_with_account(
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
        Some(json!({"name": name, "template": "empty"})),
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
    let account_id = resp["account_id"].as_str().unwrap().to_string();
    (book_id, account_id, owner_id, token)
}

/// Prázdne limity = defaulty modulu (attachment kvóta pre plány/txn
/// nerozhoduje; brána dostáva `ModuleLimits` rovnako ako z REST cesty).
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

fn plan_data(plan_id: &str, account_id: &str, amount: &str, currency: &str) -> Value {
    json!({
        "plan_id": plan_id,
        "account_id": account_id,
        "frequency": "monthly",
        "day_of_month": 31,
        "amount": amount,
        "currency": currency,
    })
}

fn plan_spec(plan_id: &str, account_id: &str, amount: &str, currency: &str) -> plans::PlanSpec {
    plans::PlanSpec {
        plan_id: plan_id.into(),
        account_id: account_id.into(),
        amount: amount.into(),
        currency: currency.into(),
        note: Some("WI 59 rez 2".into()),
    }
}

// --- testy ------------------------------------------------------------------

#[tokio::test]
async fn plan_operacia_nepotrebuje_novu_tabulku() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, account_id, owner, _tok) =
        book_with_account(&app, &shared, "wi59-storage", "EUR").await;

    let count_sql = finance::COUNT_SQL;
    let before = q_i64(&shared, count_sql, &[]);
    let sum_before = checksum(&shared, &book_id);

    // plán = fin.op v logu (tou istou write-cestou, `submit_core`)
    let op_id = "0a0a0a0a-0a0a-4a0a-8a0a-0a0a0a0a0a0a";
    let ack = rest_accounts::submit_core(
        &shared,
        &limits(),
        &owner,
        &book_id,
        "plan_create",
        plan_data("11111111-1111-4111-8111-111111111111", &account_id, "1250.00", "EUR"),
        None,
        op_id,
    )
    .unwrap();
    assert_eq!(ack["op_id"], json!(op_id));

    // **Žiadna nová tabuľka:** projekcia pribudla len v `fin_applied_op`
    // (markér aplikácie; `fin_projection_meta` je riadok na knihu už od
    // jej vytvorenia — upsert, nie insert). Plán sám nematerializujeme —
    // je to fakt logu.
    let after = q_i64(&shared, count_sql, &[]);
    assert_eq!(after - before, 1, "plán nesmie pridať riadok v žiadnej projekčnej tabuľke");

    // rebuild z logu plán prehrá bez chyby a súčet je stabilný
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    finance::rebuild_projection(&mut s, &book_id).unwrap();
    drop(s);
    assert_eq!(checksum(&shared, &book_id), sum_before, "plán nemení súčet projekcie");

    // tombstone: plan_delete je aditívny fakt, nie hard delete (D-09)
    let del = rest_accounts::submit_core(
        &shared,
        &limits(),
        &owner,
        &book_id,
        "plan_delete",
        json!({"plan_id": "11111111-1111-4111-8111-111111111111"}),
        None,
        "0b0b0b0b-0b0b-4b0b-8b0b-0b0b0b0b0b0b",
    )
    .unwrap();
    assert!(del["record_hash"].is_string());
}

#[tokio::test]
async fn dva_behy_generovania_jeden_zaznam() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, account_id, owner, _tok) =
        book_with_account(&app, &shared, "wi59-idem", "EUR").await;
    let plan = plan_spec(
        "22222222-2222-4222-8222-222222222222",
        &account_id,
        "999.00",
        "EUR",
    );

    let ack1 = plans::generate_occurrence(&shared, &limits(), &owner, &book_id, &plan, "2026-01-31")
        .expect("prvý beh generovania");
    let sum1 = checksum(&shared, &book_id);
    let ack2 = plans::generate_occurrence(&shared, &limits(), &owner, &book_id, &plan, "2026-01-31")
        .expect("druhý beh generovania musí prejsť (idempotentný replay, nie conflict)");

    // determinizmus: dátum aj ID nesie operácia, nie uzol
    assert_eq!(ack1["op_id"], ack2["op_id"], "op_id musí byť derivovaný z (plan, date)");

    // **jeden záznam, jedna noha**
    let txns = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1",
        &[&book_id.as_str()],
    );
    assert_eq!(txns, 1, "dva behy generovania ⇒ jeden záznam");
    let applied = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_applied_op WHERE op_id = ?1",
        &[&ack1["op_id"].as_str().unwrap()],
    );
    assert_eq!(applied, 1, "op_id aplikovaný práve raz (fin_applied_op)");

    // **rovnaký kontrolný súčet** — druhý beh neposunul projekciu
    assert_eq!(checksum(&shared, &book_id), sum1, "druhý beh nesmie meniť súčet");
}

#[tokio::test]
async fn generovanie_prejde_bez_jakejkolvek_notifikacie() {
    // Notifikácia je **dôsledok, nie podmienka** (karta WI 59). V tomto
    // reze uzol **nemá žiadny notifikačný modul** — write-cesta
    // `submit_core` (append + brána + aplikácia) nevolá nič okrem Store.
    // Test drží, že generovanie aplikuje termín s nulovými konzumentmi;
    // ak rez 3 pridá notifikáciu, je konzumentom ack a jej zlyhanie
    // nesmie zrušiť aplikovanú operáciu (rollback by bol hard delete).
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, account_id, owner, _tok) =
        book_with_account(&app, &shared, "wi59-notify", "EUR").await;
    let plan = plan_spec(
        "33333333-3333-4333-8333-333333333333",
        &account_id,
        "42.00",
        "EUR",
    );
    let ack = plans::generate_occurrence(&shared, &limits(), &owner, &book_id, &plan, "2026-02-28")
        .expect("generovanie nesmie závisieť od notifikácie");
    assert!(ack["record_hash"].is_string(), "operácia je v logu");
    let txns = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1 AND date = '2026-02-28'",
        &[&book_id.as_str()],
    );
    assert_eq!(txns, 1, "termín aplikovaný bez akéhokoľvek notifikačného kroku");
}

#[tokio::test]
async fn mierka_je_z_currency_scale_nie_z_tichej_dva() {
    // D-74/D-75: mierku určuje `currency_scale` účtu, nikdy tichá `2`.
    // JPY má škálu 0 → `10.50` musí padnúť hlasne (nie sa zaokrúhliť).
    let shared = store();
    let app = router_with(shared.clone());
    let (jpy_book, jpy_acc, jpy_owner, _) =
        book_with_account(&app, &shared, "wi59-jpy", "JPY").await;
    let plan_ok = plan_spec("44444444-4444-4444-8444-444444444444", &jpy_acc, "1000", "JPY");
    plans::generate_occurrence(&shared, &limits(), &jpy_owner, &jpy_book, &plan_ok, "2026-03-31")
        .expect("JPY suma bez desatín musí prejsť (škála 0)");
    let plan_bad = plan_spec("55555555-5555-4555-8555-555555555555", &jpy_acc, "10.50", "JPY");
    let err = plans::generate_occurrence(&shared, &limits(), &jpy_owner, &jpy_book, &plan_bad, "2026-03-31")
        .expect_err("JPY s desatinami nesmie prejsť tichým preškálovaním");
    let msg = format!("{err:?}");
    // hlasná chyba menovite s **škálou 0** (JPY) — dôkaz, že mierku drží
    // `currency_scale` účtu, nie tichá predvoľba `2` (D-74/D-75)
    assert!(
        msg.contains("amount_format") && msg.contains("presne 0 desatinných miest"),
        "hlasná chyba s škálou 0 z meny účtu, nie tichá `2`: {msg}"
    );

    // EUR (škála 2): `10.00` áno, `10.000` nie
    let (eur_book, eur_acc, eur_owner, _) =
        book_with_account(&app, &shared, "wi59-eur", "EUR").await;
    let p1 = plan_spec("66666666-6666-4666-8666-666666666666", &eur_acc, "10.00", "EUR");
    plans::generate_occurrence(&shared, &limits(), &eur_owner, &eur_book, &p1, "2026-04-30")
        .expect("EUR 10.00 (škála 2)");
    let p2 = plan_spec("77777777-7777-4777-8777-777777777777", &eur_acc, "10.000", "EUR");
    assert!(
        plans::generate_occurrence(&shared, &limits(), &eur_owner, &eur_book, &p2, "2026-04-30")
            .is_err(),
        "3 desatinné miesta pri škále 2 musia padnúť"
    );
}

#[tokio::test]
async fn plan_v_inej_mene_nez_ucet_zlyha_hlasne() {
    // **Blocker M2 z !88 (overený na main):** EUR účet + CZK plán s
    // `amount 100.00` prešiel zápisom a generovaná transakcia mala
    // **10000 minor a menu EUR** — „sto korún = sto eur“. CZK aj EUR
    // majú škálu 2, takže stráž mierky (`amount_format`) to nepochytí;
    // chytá to brána **identity meny** pri zápise `plan_create`
    // (D-35: `fin_transaction` nemá stĺpec meny, noha dedí menu účtu —
    // plán nesmie mieriť na iný jazyk peňazí).
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, account_id, owner, _tok) =
        book_with_account(&app, &shared, "wi59-cur-mismatch", "EUR").await;
    let err = rest_accounts::submit_core(
        &shared,
        &limits(),
        &owner,
        &book_id,
        "plan_create",
        plan_data("b1b1b1b1-b1b1-4b1b-8b1b-b1b1b1b1b1b1", &account_id, "100.00", "CZK"),
        None,
        "0e0e0e0e-0e0e-4e0e-8e0e-0e0e0e0e0e0e",
    )
    .expect_err("plan v inej mene nez ucet musi padnut uz pri zapise");
    let dbg = format!("{err:?}");
    // **presný kód, nie len status** (D-68: FE sa rozhoduje podľa kódu):
    // mapped cez `reject()` na `("plan_currency", 422, "plan_currency")`.
    assert!(
        dbg.contains("code: Some(\"plan_currency\")"),
        "hlasny kod plan_currency, nie genericke rejected: {dbg}"
    );
    assert!(
        dbg.contains("status: 422"),
        "D-126 (#2232): nezhoda meny plánu s menou účtu je nepoužiteľná
         referencia (422), nie tvar hodnoty (400): {dbg}"
    );
    // hláška menuje obe meny — žiadna tichá konverzia, klient vidí
    // čo mal a čo účet je
    assert!(
        dbg.contains("menu 'CZK'") && dbg.contains("ucet 'EUR'"),
        "hláška porovnáva menu plánu s menou účtu: {dbg}"
    );
    // zápis zrolovaný: v logu ani v projekcii nič nepribudlo
    let applied = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_applied_op WHERE op_id = ?1",
        &[&"0e0e0e0e-0e0e-4e0e-8e0e-0e0e0e0e0e0e"],
    );
    assert_eq!(applied, 0, "odmietnutý plán nesmie ostať v logu (D-37)");
}

#[tokio::test]
async fn plan_v_mene_uctu_prejde_a_dedi_menu() {
    // CZK účet (škála 2) × CZK plán: brána prepustí a generovaná noha má
    // minor sumu podľa **škály účtu** (`100.00` → 10000). Mena nie je
    // stĺpec `fin_transaction` — dedí sa z účtu (D-35); dôkaz mierky je
    // súčin 100×10², ktorý sedí s CZK škálou 2 (tichú `2` z plánu vyvracia
    // JPY test vyšše, tu držíme CZK vetvu abecedy).
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, account_id, owner, _tok) =
        book_with_account(&app, &shared, "wi59-czk", "CZK").await;
    let plan = plan_spec(
        "c1c1c1c1-c1c1-4c1c-8c1c-c1c1c1c1c1c1",
        &account_id,
        "100.00",
        "CZK",
    );
    let ack = plans::generate_occurrence(&shared, &limits(), &owner, &book_id, &plan, "2026-05-31")
        .expect("CZK plan na CZK ucte (zhoda meny) musi prejst");
    assert!(ack["record_hash"].is_string(), "termín je v logu");
    let minor = q_i64(
        &shared,
        "SELECT t.amount FROM fin_transaction t WHERE t.book_id = ?1 AND t.date = '2026-05-31'",
        &[&book_id.as_str()],
    );
    assert_eq!(minor, 10_000, "CZK 100.00 → 10000 minor (škála 2 z účtu)");
    // sčítanie cez join s účtom: noha patrí pod CZK účet — mena dedená,
    // nie deklarovaná plány (fin_transaction ju nemá)
    let czk_minor = q_i64(
        &shared,
        "SELECT t.amount FROM fin_transaction t \
         JOIN fin_account a ON a.book_id = t.book_id AND a.account_id = t.account_id \
         WHERE t.book_id = ?1 AND a.currency = 'CZK'",
        &[&book_id.as_str()],
    );
    assert_eq!(czk_minor, 10_000, "noha dedí menu a mierku z CZK účtu");
}

#[tokio::test]
async fn plan_mieriaci_na_neexistujuci_ucet_zlyha_hlasne() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _account_id, owner, _tok) =
        book_with_account(&app, &shared, "wi59-ghost", "EUR").await;
    let ghost = "88888888-8888-4888-8888-888888888888";
    let err = rest_accounts::submit_core(
        &shared,
        &limits(),
        &owner,
        &book_id,
        "plan_create",
        plan_data("99999999-9999-4999-8999-999999999999", ghost, "10.00", "EUR"),
        None,
        "0c0c0c0c-0c0c-4c0c-8c0c-0c0c0c0c0c0c",
    )
    .expect_err("plán na neexistujúci účet musí padnúť pri zápise");
    assert!(format!("{err:?}").contains("account_not_found"));
}

#[tokio::test]
async fn reader_nesmie_zapisovat_plany() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, account_id, _owner, _tok) =
        book_with_account(&app, &shared, "wi59-roles", "EUR").await;
    // pridaj Čitateľa cez REST (owner token); `account` je **username**
    let seed = seed_for("reader-wi59");
    let (reader_id, _reader_tok) = make_session(&shared, "reader-wi59", &[&seed]);
    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&_tok),
        Some(json!({"account": "reader-wi59", "role": "reader"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "member add: {resp}");
    let err = rest_accounts::submit_core(
        &shared,
        &limits(),
        &reader_id,
        &book_id,
        "plan_create",
        plan_data("12121212-1212-4212-8212-121212121212", &account_id, "5.00", "EUR"),
        None,
        "0d0d0d0d-0d0d-4d0d-8d0d-0d0d0d0d0d0d",
    )
    .expect_err("Čitateľ nesmie písať plány");
    assert!(format!("{err:?}").contains("not_manager"));
}

#[tokio::test]
async fn rozne_datumy_rozne_terminy() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, account_id, owner, _tok) =
        book_with_account(&app, &shared, "wi59-multi", "EUR").await;
    let plan = plan_spec(
        "a1a1a1a1-a1a1-4a1a-8a1a-a1a1a1a1a1a1",
        &account_id,
        "7.00",
        "EUR",
    );
    let a = plans::generate_occurrence(&shared, &limits(), &owner, &book_id, &plan, "2026-01-31").unwrap();
    let b = plans::generate_occurrence(&shared, &limits(), &owner, &book_id, &plan, "2026-02-28").unwrap();
    assert_ne!(a["op_id"], b["op_id"], "iný dátum ⇒ iný op_id");
    let txns = q_i64(
        &shared,
        "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1",
        &[&book_id.as_str()],
    );
    assert_eq!(txns, 2, "dva termíny ⇒ dva záznamy");
}
