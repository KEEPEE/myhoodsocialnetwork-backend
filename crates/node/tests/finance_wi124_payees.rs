#![cfg(feature = "module-finance")]
//! **F18e rez 1 (MYHSN-80 / WI 124):** príjemcovia — slovník knihy a väzba
//! transakcie/riadku splitu na neho.
//!
//! Karta: „príjemcovia so vzormi“. **Vzory** príjemcov sú hľadané operácie,
//! nie samostatná entita — ale **príjemca ako entita entitou je** (inak
//! `payee_id` zostane voľný TEXT a transakcia bude ukazovať na niečo, čo
//! nik nevytvoril; presne ten stav bol pred touto kartou).
//!
//! Čo tento súbor dokazuje:
//! - slovník CRUD: vytvorenie, výpis, premenovanie, zrušenie (`active = 0`);
//! - pravidlá mena: 1..200 znakov, medzery **povolené** (príjemca je meno
//!   organizácie, nie štítok), riadiace znaky zakázané;
//! - unikátnosť bez ohľadu na veľkosť písmen (expresný index);
//! - **D-09:** zrušenie príjemcu nemaže minulosť — stará transakcia si
//!   zachová meno a `uses` to ukazuje;
//! - hlasné kódy pri zápise: `payee_not_found` (404), `payee_inactive`
//!   (**422** — D-126 #2232: „referencia existuje, ale je nepoužiteľná“ má
//!   jeden status s `category_trashed`; predtým 409)
//!   — pre transakciu **aj riadok splitu**;
//! - optimistic locking `expected_version` → 409;
//! - matica rolí: slovník spravuje len Vlastník/Správca;
//! - D-64: keyset stránkovanie po mene, retired mená parametrov hlasno 400;
//! - **D-69:** kľúče skutočnej odpovede sa rovnajú kľúčom fixture, ktorú si
//!   FE vendoruje;
//! - rebuild z logu zahŕňa `fin_payee` (bez feedu by súčet o príjemcoch
//!   nič netvrdil).
//!
//! Vzor harnessu: `finance_f18e_tags.rs` — pomôcky sú zámerne identické
//! (integračné testy zdieľajú crate, jeden spôsob, ako sa k ruletám pristupuje).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::{from_hex, to_hex};
use myhsn_core::seq::ChannelId;
use node::api::SharedStore;
use node::modules::finance;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_f18e_tags.rs`) ----------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi124-test-media")),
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

/// Deterministické semeno z názvu — inak si dve knihy založia ten istý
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

fn hex32(hex: &str) -> ChannelId {
    let raw = from_hex(hex).expect("hex kanála");
    let mut id = [0u8; 32];
    id.copy_from_slice(&raw);
    id
}

async fn book(
    app: &axum::Router,
    shared: &SharedStore,
    name: &str,
) -> (String, ChannelId, [u8; 32], String, [u8; 32]) {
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
    assert_eq!(status, StatusCode::CREATED, "kniha sa má vytvoriť: {resp}");
    (
        resp["book"]["book_id"].as_str().unwrap().to_string(),
        hex32(resp["channel"].as_str().unwrap()),
        owner_id,
        token,
        seed,
    )
}

async fn spawn_server() -> (std::net::SocketAddr, SharedStore) {
    let shared = store();
    let media_rt =
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi124-ws-media"));
    let app = node::build_router(shared.clone(), media_rt);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (addr, shared)
}

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, p, |r| r.get(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
}

/// Textový stĺpec, ktorý vie rozlíšiť **SQL NULL** od **žiadny riadok**.
/// `r.get::<_, String>` na NULL padne s `InvalidColumnType`, nie
/// `QueryReturnedNoRows` — a to je presne ten rozdiel, ktorý test
/// potrebuje (D-64: `null` = vymazané, riadok bez riadku = neexistuje).
fn q_text(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> Option<String> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    match s
        .read_conn()
        .query_row(sql, p, |r| r.get::<_, Option<String>>(0))
    {
        Ok(v) => v,
        Err(rusqlite::Error::QueryReturnedNoRows) => None,
        Err(e) => panic!("dotaz {sql}: {e}"),
    }
}

// --- pomôcky pre príjemcov ----------------------------------------------

/// Založ knihu s jedným účtom a vráti `(book_id, token, acc, accounts, txns, payees)`.
async fn book_with_account(
    app: &axum::Router,
    shared: &SharedStore,
    name: &str,
) -> (String, String, String, String, String, String) {
    let (book_id, _ch, _owner, token, _seed) = book(app, shared, name).await;
    let accounts = format!("/m/finance/books/{book_id}/accounts");
    let txns = format!("/m/finance/books/{book_id}/transactions");
    let payees = format!("/m/finance/books/{book_id}/payees");
    let (_s, body) = call(
        app,
        Method::POST,
        &accounts,
        Some(&token),
        Some(json!({"name": "Účet príjemcov", "type": "checking", "currency": "EUR"})),
    )
    .await;
    let acc = body["account_id"].as_str().unwrap().to_string();
    (book_id, token, acc, accounts, txns, payees)
}

/// Vytvor príjemcu RESTom a vráti jeho `payee_id`.
async fn make_payee(app: &axum::Router, token: &str, payees: &str, name: &str) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        payees,
        Some(token),
        Some(json!({"name": name})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prijemca {name}: {body}");
    body["payee_id"].as_str().unwrap().to_string()
}

/// Vytvor transakciu (voliteľne s `payee_id`) a vráti `tx_id`.
async fn make_txn(
    app: &axum::Router,
    token: &str,
    txns: &str,
    acc: &str,
    date: &str,
    amount: &str,
    payee_id: Option<&str>,
) -> String {
    let mut body = json!({"account_id": acc, "date": date, "amount": amount});
    if let Some(p) = payee_id {
        body["payee_id"] = json!(p);
    }
    let (status, resp) = call(app, Method::POST, txns, Some(token), Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "transakcia: {resp}");
    resp["tx_id"].as_str().unwrap().to_string()
}

fn sorted_keys(v: &Value) -> Vec<String> {
    let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
    k.sort();
    k
}

// --- testy ---------------------------------------------------------------

/// **Slovník CRUD + zmluva výpisu (D-69):** kľúče skutočnej odpovede sa
/// musia rovnať kľúčom fixture, ktorú si FE vendoruje. Inak by FE testoval
/// proti predstave a uzol by mu mohol ticho pridať alebo ubrať pole.
#[tokio::test]
async fn slovnik_prijemcov_crud_a_zmluva_vypisu() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_book_id, token, _acc, _a, _txns, payees) =
        book_with_account(&app, &shared, "wi124-crud").await;

    let id = make_payee(&app, &token, &payees, "Coffeina s.r.o.").await;

    let (status, body) = call(&app, Method::GET, &payees, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "výpis: {body}");
    assert_eq!(body["count"], json!(1), "{body}");
    let d = &body["items"][0];
    assert_eq!(d["payee_id"], json!(id));
    assert_eq!(d["name"], json!("Coffeina s.r.o."), "medzery sú povolené");
    assert_eq!(d["active"], json!(true));
    assert_eq!(d["version"], json!(1));
    assert_eq!(d["uses"], json!(0), "počet použití patrí do výpisu");
    assert!(d["created_at"].is_i64(), "čas dáva uzol: {body}");
    assert!(
        !body.to_string().contains("_minor"),
        "slovník príjemcov nesmie obsahovať peňažný kľúč _minor (D-68): {body}"
    );

    let fx: Value = serde_json::from_str(
        &std::fs::read_to_string("../../contracts/finance/payees_list.json")
            .expect("fixture výpisu príjemcov"),
    )
    .expect("platný JSON fixture výpisu príjemcov");
    assert_eq!(
        sorted_keys(&body),
        {
            let mut k: Vec<String> = fx["klice"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_string())
                .collect();
            k.sort();
            k
        },
        "kľúče výpisu príjemcov nesedia s fixture: {body}"
    );
    assert_eq!(
        sorted_keys(d),
        {
            let mut k: Vec<String> = fx["klice_položky"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_string())
                .collect();
            k.sort();
            k
        },
        "kľúče položky nesedia s fixture: {body}"
    );

    // premenovanie
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("{payees}/{id}"),
        Some(&token),
        Some(json!({"name": "Coffeina, a.s."})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "premenovanie: {body}");
    let (status, body) = call(&app, Method::GET, &payees, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["items"][0]["name"], json!("Coffeina, a.s."));
    assert_eq!(body["items"][0]["version"], json!(2), "verzia musí rásť");
}

/// **Pravidlá mena z karty:** 1..200 znakov, riadiace znaky zakázané.
/// Na rozdiel od štítku smú príjemcovi **medzery** — je to meno organizácie
/// a filter `TagA TagB` je semantika štítkov, nie príjemcov.
#[tokio::test]
async fn pravidla_mena_prijemcu() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_book_id, token, _acc, _a, _txns, payees) =
        book_with_account(&app, &shared, "wi124-name").await;

    // Pravidlá mena hlásia **hlasným kódom** `payee_name` a 400 — rovnaký
    // štýl ako `amount_format` či `split_overflow`: je to doménové pravidlo
    // modulu, nie neplatná JSON štruktúra requestu.
    for (label, bad) in [
        ("prazdne meno", json!("")),
        ("len medzery", json!("   ")),
        ("novline v mene", json!("Riadok1\nRiadok2")),
        ("201 znakov", json!("x".repeat(201))),
    ] {
        let (status, body) = call(
            &app,
            Method::POST,
            &payees,
            Some(&token),
            Some(json!({"name": bad})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{label}: {body}");
        assert_eq!(body["code"].as_str(), Some("payee_name"), "{label}: {body}");
    }

    // 200 znakov je hranica, ktorá musí prejsť
    let ok = "y".repeat(200);
    let (status, body) = call(
        &app,
        Method::POST,
        &payees,
        Some(&token),
        Some(json!({"name": ok})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "200 znakov musí prejst: {body}"
    );

    // medzery povolené (na rozdiel od štítku)
    let (status, body) = call(
        &app,
        Method::POST,
        &payees,
        Some(&token),
        Some(json!({"name": "Narodni sportovni arena"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "medzery su pre prijemcu legalne: {body}"
    );
}

/// **Unikátnosť bez ohľadu na veľkosť písmen** — expresný index
/// `(book_id, lower(name))`, nie collation. Daja sa dvaja „Coffeina“ =
/// dva účty v reportoch pre jedného dodávateľa.
#[tokio::test]
async fn unikatnost_prijemcu_bez_ohladu_na_velkost_pismen() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_book_id, token, _acc, _a, _txns, payees) =
        book_with_account(&app, &shared, "wi124-unique").await;

    make_payee(&app, &token, &payees, "Coffeina s.r.o.").await;
    let (status, body) = call(
        &app,
        Method::POST,
        &payees,
        Some(&token),
        Some(json!({"name": "coffeina s.r.o."})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "druhy rovnaky prijemca: {body}"
    );
    assert_eq!(body["code"].as_str(), Some("payee_exists"), "{body}");

    // druhá kniha ten istý názov smie mať — unikátnosť je per-kniha
    let (_b2, token2, _acc2, _a2, _t2, payees2) =
        book_with_account(&app, &shared, "wi124-unique2").await;
    let (status, body) = call(
        &app,
        Method::POST,
        &payees2,
        Some(&token2),
        Some(json!({"name": "Coffeina s.r.o."})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "ina kniha iny priestor: {body}"
    );
}

/// **Hlasný kód pri zápise:** transakcia nesmie ukazovať na príjemcu,
/// ktorého nik nevytvoril. Pred touto kartou bol `payee_id` len voľný TEXT.
#[tokio::test]
async fn transakcia_s_neznamym_prijemcom_hlasny_kod_404() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_book_id, token, acc, _a, txns, _payees) =
        book_with_account(&app, &shared, "wi124-unknown").await;

    let ghost = "6f0e8400-e29b-41d4-a716-446655440099";
    let mut builder = json!({"account_id": &acc, "date": "2026-05-01", "amount": "10.00"});
    builder["payee_id"] = json!(ghost);
    let (status, body) = call(&app, Method::POST, &txns, Some(&token), Some(builder)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "neznamy prijemca: {body}");
    assert_eq!(body["code"].as_str(), Some("payee_not_found"), "{body}");

    // a nič nesmie zostať zapisané (D-37: odmietnutá operácia nedieravi ledger)
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1",
            &[&_book_id]
        ),
        0,
        "odmietnuty zapis nesme nic nechat v ledgri"
    );

    // **prázdny reťazec nie je „bez príjemcu"** — `payee_id` je UUID pole a
    // platí preň to isté čo pre iné UUID: `""` nie je UUID, teda 422.
    // „bez príjemcu" je `null` alebo absencia pola. Klient, kto pošle `""`,
    // má chybu v kliende a zaslúži si 422, nie tichý zápis bez príjemcu.
    let (status, body) = call(
        &app,
        Method::POST,
        &txns,
        Some(&token),
        Some(json!({"account_id": &acc, "date": "2026-05-02", "amount": "10.00", "payee_id": ""})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "prazdny retazec nie je UUID: {body}"
    );
    // a null = bez prijemcu (platne)
    let (status, body) = call(
        &app,
        Method::POST,
        &txns,
        Some(&token),
        Some(
            json!({"account_id": &acc, "date": "2026-05-03", "amount": "10.00", "payee_id": null}),
        ),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "null payee_id = bez prijemcu: {body}"
    );
}

/// **Riadok splitu** nesie vlastný `payee_id` (`splits.rs:74`) — platí pre
///ň to isté čo pre transakciu, inak by split obišiel celú kontrolu.
#[tokio::test]
async fn riadok_splitu_s_neznamym_prijemcom_hlasny_kod() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_book_id, token, acc, _a, txns, _payees) =
        book_with_account(&app, &shared, "wi124-split").await;

    let ghost = "6f0e8400-e29b-41d4-a716-446655440098";
    let (status, body) = call(
        &app,
        Method::POST,
        &txns,
        Some(&token),
        Some(json!({
            "account_id": &acc,
            "date": "2026-05-04",
            "amount": "30.00",
            "splits": [
                {"split_id": "6f0e8400-e29b-41d4-a716-446655440101", "amount": "30.00", "payee_id": ghost}
            ]
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "neznamy prijemca v splite: {body}"
    );
    assert_eq!(body["code"].as_str(), Some("payee_not_found"), "{body}");
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_tx_split WHERE book_id = ?1",
            &[&_book_id]
        ),
        0,
        "odmietnuty split nesme nic nechat"
    );
}

/// **D-09:** zrušenie príjemcu je `active = 0`, nikdy nie zmazanie. Stará
/// transakcia si zachová meno, `uses` to ukazuje, a nové priradenie je
/// zakázané hlasným kódom.
#[tokio::test]
async fn zrusenie_prijemcu_nemaze_minulost_d36() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_book_id, token, acc, _a, txns, payees) =
        book_with_account(&app, &shared, "wi124-d36").await;

    let p = make_payee(&app, &token, &payees, "Zrušeny dodavatelia").await;
    let tx = make_txn(&app, &token, &txns, &acc, "2026-05-05", "12.00", Some(&p)).await;

    // uses = 1
    let (status, body) = call(&app, Method::GET, &payees, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["items"][0]["uses"],
        json!(1),
        "pouzitie pocitaj z transakcie: {body}"
    );

    // zrusenie
    let (status, body) = call(
        &app,
        Method::DELETE,
        &format!("{payees}/{p}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "zrusenie prijemcu: {body}");

    // riadok zostal (D-09), active = 0
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_payee WHERE book_id = ?1",
            &[&_book_id]
        ),
        1,
        "D-36: zrusenie nemaze riadok"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT active FROM fin_payee WHERE book_id = ?1 AND payee_id = ?2",
            &[&_book_id, &p]
        ),
        0,
        "zruseny prijemca je active=0"
    );

    // meno starej transakcie sa nezmenilo — projectia ju neprepisuje
    assert_eq!(
        q_text(
            &shared,
            "SELECT p.name FROM fin_transaction t JOIN fin_payee p ON p.book_id = t.book_id AND p.payee_id = t.payee_id \
             WHERE t.book_id = ?1 AND t.tx_id = ?2",
            &[&_book_id, &tx]
        ),
        Some("Zrušeny dodavatelia".to_string()),
        "minulost si zachova meno prijemcu"
    );

    // defaultny vypis ho neukazuje, include_inactive ano (D-64)
    let (_s, body) = call(&app, Method::GET, &payees, Some(&token), None).await;
    assert_eq!(
        body["count"],
        json!(0),
        "zruseny prijemca nie je v defaultnom vypise: {body}"
    );
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("{payees}?include_inactive=1"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["count"],
        json!(1),
        "include_inactive vrati zruseneho prijemcu: {body}"
    );
    assert_eq!(body["items"][0]["active"], json!(false));

    // nove priradenie zakazane
    let mut builder = json!({"account_id": &acc, "date": "2026-05-06", "amount": "9.00"});
    builder["payee_id"] = json!(&p);
    let (status, body) = call(&app, Method::POST, &txns, Some(&token), Some(builder)).await;
    // **D-126 (#2232):** neaktívny príjemca = referencia existuje, ale je
    // nepoužiteľná → **422** (predtým 409; FE vetví podľa `code`, D-68).
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "neaktivny prijemca: {body}");
    assert_eq!(body["code"].as_str(), Some("payee_inactive"), "{body}");
}

/// **Optimistic locking:** `expected_version` proti skutočnosti → 409, a
/// správna verzia prejde. Bez toho by dve okná v UI ticho prepísala
/// premenovanie toho istého príjemcu.
#[tokio::test]
async fn optimistic_locking_expected_version() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_book_id, token, _acc, _a, _txns, payees) =
        book_with_account(&app, &shared, "wi124-lock").await;

    let p = make_payee(&app, &token, &payees, "Original").await;

    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("{payees}/{p}"),
        Some(&token),
        Some(json!({"name": "Predpisany", "expected_version": 7})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "zla verzia: {body}");
    assert_eq!(body["code"].as_str(), Some("expected_version"), "{body}");

    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("{payees}/{p}"),
        Some(&token),
        Some(json!({"name": "Spravne pomenovany", "expected_version": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "spravna verzia: {body}");

    // prazdny update (ani name, ani active) je tvarova chyba — nezdvihol by
    // verziu bez zmeny, klient by videl skok, ktory si nevie vysvetlit
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("{payees}/{p}"),
        Some(&token),
        Some(json!({})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "prazdny update: {body}"
    );
}

/// **Matica rolí:** slovník príjemcov spravuje len Vlastník/Správca (doc 1018
/// §4). Účtovník, Člen ani Čitateľ nesmú; Čitateľ nesmie ani čítať mimo knihy.
#[tokio::test]
async fn matica_rol_prijemcu() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, token, _acc, _a, _txns, payees) =
        book_with_account(&app, &shared, "wi124-roles").await;

    for role in ["accountant", "member", "reader"] {
        let user = format!("wi124-{role}");
        let (_id, tok) = make_session(&shared, &user, &[]);
        let (status, body) = call(
            &app,
            Method::POST,
            &format!("/m/finance/books/{book_id}/members"),
            Some(&token),
            Some(json!({"account": user, "role": role})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{role}: {body}");

        let (status, body) = call(
            &app,
            Method::POST,
            &payees,
            Some(&tok),
            Some(json!({"name": format!("novy-{role}")})),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "{role} smie vytvorit prijemcu: {body}"
        );
        assert_eq!(body["code"].as_str(), Some("not_manager"), "{role}: {body}");

        // zrusenie tiez nie
        let (status, body) = call(
            &app,
            Method::DELETE,
            &format!("{payees}/6f0e8400-e29b-41d4-a716-446655440077"),
            Some(&tok),
            None,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "{role} smie zrusit prijemcu: {body}"
        );
        assert_eq!(body["code"].as_str(), Some("not_manager"), "{role}: {body}");

        // ale citat smie ( clen knihy)
        let (status, body) = call(&app, Method::GET, &payees, Some(&tok), None).await;
        assert_eq!(status, StatusCode::OK, "{role} smie citat slovnik: {body}");
    }
}

/// **D-64:** stránkovanie je keyset po `(name, payee_id)`, žiadny OFFSET, a
/// pomýlené mená parametrov (`after_date`, `include_trashed`) hlasno 400 —
/// tichá ignorácia by dala klientovi zlý pocit, že filter funguje.
#[tokio::test]
async fn strankovanie_po_mene_a_retirovane_mena_d64() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_book_id, token, _acc, _a, _txns, payees) =
        book_with_account(&app, &shared, "wi124-page").await;

    for n in ["Alpha", "Bravo", "Charlie", "Delta"] {
        make_payee(&app, &token, &payees, n).await;
    }

    let (_s, body) = call(
        &app,
        Method::GET,
        &format!("{payees}?limit=2"),
        Some(&token),
        None,
    )
    .await;
    let prva: Vec<String> = body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(prva, vec!["Alpha", "Bravo"], "radiť po menách: {body}");
    let after = body["items"].as_array().unwrap().last().unwrap().clone();
    let (status, body) = call(
        &app,
        Method::GET,
        &format!(
            "{payees}?limit=2&after_name={}&after_id={}",
            after["name"].as_str().unwrap(),
            after["payee_id"].as_str().unwrap()
        ),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "druha strana: {body}");
    let druha: Vec<String> = body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(druha, vec!["Charlie", "Delta"], "keyset péro: {body}");

    for retired in ["after_date=2026-01-01", "include_trashed=1"] {
        let (status, body) = call(
            &app,
            Method::GET,
            &format!("{payees}?{retired}"),
            Some(&token),
            None,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "{retired} je retired parameter: {body}"
        );
    }
}

/// **`txn_update` s `payee_id`:** mení sa len ak klient pole pošle;
/// neznáme ID je 404, `null` odpojí (D-64: absencia nie je vymazanie).
#[tokio::test]
async fn txn_update_priradi_a_odpoji_prijemcu() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_book_id, token, acc, _a, txns, payees) =
        book_with_account(&app, &shared, "wi124-update").await;

    let p = make_payee(&app, &token, &payees, "Dodávateľ elektriny").await;
    let tx = make_txn(&app, &token, &txns, &acc, "2026-05-07", "40.00", None).await;

    // priradenie
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("{txns}/{tx}"),
        Some(&token),
        Some(json!({"payee_id": &p})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "priradenie prijemcu: {body}");
    assert_eq!(
        q_text(
            &shared,
            "SELECT payee_id FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
            &[&_book_id, &tx]
        ),
        Some(p.clone()),
        "payee_id sa ulozil"
    );

    // nezname ID pri zmene
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("{txns}/{tx}"),
        Some(&token),
        Some(json!({"payee_id": "6f0e8400-e29b-41d4-a716-446655440097"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "neznamy prijemca pri zmene: {body}"
    );
    assert_eq!(body["code"].as_str(), Some("payee_not_found"), "{body}");

    // odpojenie null
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("{txns}/{tx}"),
        Some(&token),
        Some(json!({"payee_id": null})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "odpojenie null: {body}");
    assert_eq!(
        q_text(
            &shared,
            "SELECT payee_id FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
            &[&_book_id, &tx]
        ),
        None,
        "null odpoji prijemcu"
    );

    // absencia pola = nemenit (D-64)
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("{txns}/{tx}"),
        Some(&token),
        Some(json!({"note": "bez prijemcu"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "update bez payee_id: {body}");
    assert_eq!(
        q_text(
            &shared,
            "SELECT payee_id FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
            &[&_book_id, &tx]
        ),
        None,
        "absencia pola nic nezmeni"
    );
}

/// **Rebuild:** log od nuly musí dať ten istý súčet aj s príjemcami. Bez
/// feedu `fin_payee` by rebuild dal rovnaký súčet pre knihu s príjemcami aj
/// bez nich — teda súčet, ktorý o obsahu nič nevyhlasuje.
#[tokio::test]
async fn rebuild_z_logu_zahrna_prijemcov() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, token, acc, _a, txns, payees) =
        book_with_account(&app, &shared, "wi124-rebuild").await;

    let p1 = make_payee(&app, &token, &payees, "Rebuild A").await;
    let p2 = make_payee(&app, &token, &payees, "Rebuild B").await;
    make_txn(&app, &token, &txns, &acc, "2026-05-08", "10.00", Some(&p1)).await;
    make_txn(&app, &token, &txns, &acc, "2026-05-09", "20.00", Some(&p2)).await;

    let live = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &book_id).unwrap()
    };
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &book_id).unwrap();
    }
    let rebuilt = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &book_id).unwrap()
    };
    assert_eq!(
        rebuilt, live,
        "rebuild sa musí rovnať živej projekcii aj s príjemcami"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_payee WHERE book_id = ?1",
            &[&book_id]
        ),
        2,
        "po rebuildu musia byť obaja príjemcovia"
    );

    // Dôkaz, že feed nie je dekorácia: zmena príjemca (operáciou, nie SQL)
    // musí zmeniť súčet.
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("{payees}/{p1}"),
        Some(&token),
        Some(json!({"name": "Rebuild A premenovany"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "premenovanie: {body}");
    let po = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &book_id).unwrap()
    };
    assert_ne!(po, live, "súčet musí reagovať na zmenu príjemcu");
}

// --- zmluva a tvar operácie (D-69, D-74, WI 123 N3) ----------------------

fn fixture_keys(v: &Value) -> Vec<String> {
    let mut k: Vec<String> = v
        .as_array()
        .unwrap_or_else(|| panic!("ocekavam pole kľúčov: {v}"))
        .iter()
        .map(|x| x.as_str().expect("kľúč je reťazec").to_string())
        .collect();
    k.sort();
    k
}

/// **Zmluva položky (D-69):** `contracts/finance/payee.json` je to, čo si FE
/// vendoruje. Porovnávame **kľúče živej odpovede** s kľúčmi fixture — nie
/// opis v komentári. Ak uzol pridá alebo odebere pole, zmluva praskne a FE
/// to zistí skôr, než si všimne, že mu zmizlo `uses`.
#[tokio::test]
async fn fixtura_polozky_prijemcu_sedi_s_odpovedou() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_book_id, token, _acc, _a, _txns, payees) =
        book_with_account(&app, &shared, "wi124-fixture-item").await;

    let id = make_payee(&app, &token, &payees, "Coffeina s.r.o.").await;
    let (_status, body) = call(&app, Method::GET, &payees, Some(&token), None).await;
    let d = &body["items"][0];

    let fx: Value = serde_json::from_str(
        &std::fs::read_to_string("../../contracts/finance/payee.json")
            .expect("fixture položky príjemcu"),
    )
    .expect("platný JSON fixture položky príjemcu");
    assert_eq!(
        sorted_keys(d),
        fixture_keys(&fx["klice"]),
        "kľúče položky sa musia rovnať zmluve: {body}"
    );
    // `priklad` v fixture musí mať tie isté kľúče — inak FE vendoruje súbor,
    // ktorý nezodpovedá zmluve v tom istom súbore
    assert_eq!(
        sorted_keys(&fx["priklad"]),
        fixture_keys(&fx["klice"]),
        "príklad v fixture nezodpovedá kľúčom zmluvy"
    );
    assert_eq!(d["payee_id"].as_str(), Some(id.as_str()));
    assert!(d["active"].is_boolean(), "active je boolean: {body}");
    assert!(d["created_at"].is_i64(), "čas dáva uzol: {body}");
    assert!(d["version"].is_i64(), "verzia je integer: {body}");
    assert!(d["uses"].is_i64(), "počet použití je integer: {body}");
    assert!(
        d.get("created_by").is_none(),
        "karta definovala `fin_payee` bez autora — pole, ktoré nič nečíta \
         a ktoré sa hashuje v súčte, do zmluvy nepatrí: {body}"
    );
}

/// **WI 123 N3:** neznámy kľúč v `data` sa nesmie ticho prehliadnuť. Audit
/// ukázal, že `txn_create` prehlikol preklep v `category_id` — klient stratil
/// úmysel bez chyby. Príjemcovia to opakovať nesmú, a `expected_version` je
/// pole **obálky**: dať ho do `data` by znamenalo, že optimistická
/// konkurencia nebráni ničomu.
#[test]
fn neznamy_kluc_v_operacii_prijemcu_hlasny_kod() {
    let uuid = "6f0e8400-e29b-41d4-a716-446655440002";
    let obalka = |op_type: &str, data: Value| {
        json!({
            "op_id": "6f0e8400-e29b-41d4-a716-446655440001",
            "type": op_type,
            "book_id": "6f0e8400-e29b-41d4-a716-446655440000",
            "ts": 1_764_000_000_i64,
            "by": "0".repeat(64),
            "data": data,
        })
    };
    let pripady: [(&str, Value); 4] = [
        (
            "payee_create",
            json!({"payee_id": uuid, "name": "Dobry", "nazov": "preklep"}),
        ),
        (
            "payee_update",
            json!({"payee_id": uuid, "name": "Dobry", "new_name": "preklep"}),
        ),
        (
            "payee_trash",
            json!({"payee_id": uuid, "expected_version": 1}),
        ),
        (
            "payee_create",
            json!({"payee_id": uuid, "name": "Dobry", "active": true}),
        ),
    ];
    for (op_type, data) in pripady {
        let e = finance::parse_op(&obalka(op_type, data).to_string())
            .expect_err(&format!("{op_type}: neznámy kľúč musí padnúť"));
        assert!(
            e.reason.contains("unknown_field"),
            "{op_type}: očakával som unknown_field, prišlo: {e:?}"
        );
    }

    // a naopak: známe kľúče musia prejsť (inak by test len potvrdzoval,
    // že čokoľvek padá)
    for (op_type, data) in [
        ("payee_create", json!({"payee_id": uuid, "name": "Dobry"})),
        ("payee_update", json!({"payee_id": uuid, "active": false})),
        ("payee_trash", json!({"payee_id": uuid})),
    ] {
        finance::parse_op(&obalka(op_type, data).to_string())
            .unwrap_or_else(|e| panic!("{op_type}: známy tvar musel prejsť: {e:?}"));
    }
}

/// **Request fixtures (D-74):** `contracts/finance/requests/payees/` nie je
/// dokument, ale súbor príkladov, ktoré sa hrajú proti skutočnému handleru.
/// Hranica adresára je súčasť zmluvy: peňažné request fixtures v
/// `contracts/finance/requests/` vyžadujú kľúč `field` (D-74 test), preto
/// nepeňažná fixture musí mať vlastný adresár — a nesmie sa k nim zatúlať.
#[tokio::test]
async fn wi124_request_fixtures_držia_skutočný_handler() {
    let dir = std::path::Path::new("../../contracts/finance/requests/payees");
    let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("adresár fixtures {dir:?}: {e}"))
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().map(|x| x == "json").unwrap_or(false))
        .collect();
    files.sort();
    assert!(
        !files.is_empty(),
        "musia existovať request fixtures príjemcov"
    );

    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_book_id, token, _acc, _a, _txns, payees) =
        book_with_account(&app, &shared, "wi124-fixtures").await;

    for path in files {
        let raw = std::fs::read_to_string(&path).expect("čítanie fixture");
        let fx: Value = serde_json::from_str(&raw).expect("platný JSON fixture");
        // namespace: nepeňažná fixture nesmie predstierať peňažnú
        assert!(
            fx["field"].is_null(),
            "{}: nepeňažná fixture nesmie mať kľúč `field` (patrí do \
             contracts/finance/requests/)",
            path.display()
        );
        let pole = fx["pole"]
            .as_str()
            .unwrap_or_else(|| panic!("{}: chýba `pole`", path.display()));
        for (i, case) in fx["pripady"]
            .as_array()
            .unwrap_or_else(|| panic!("{}: `pripady` musí byť pole", path.display()))
            .iter()
            .enumerate()
        {
            for v in case["valid"]
                .as_array()
                .unwrap_or_else(|| panic!("{}[{i}]: `valid` musí byť pole", path.display()))
            {
                let (status, body) = call(
                    &app,
                    Method::POST,
                    &payees,
                    Some(&token),
                    Some(json!({pole: v})),
                )
                .await;
                assert_eq!(
                    status,
                    StatusCode::CREATED,
                    "{}[{i}]: platný príklad {v} musel prejsť: {body}",
                    path.display()
                );
            }
            for inv in case["invalid"]
                .as_array()
                .unwrap_or_else(|| panic!("{}[{i}]: `invalid` musí byť pole", path.display()))
            {
                let v = inv["value"].clone();
                let want_code = inv["kod"].as_str().unwrap_or("rejected");
                let want_status: u16 = inv["status"].as_u64().unwrap_or(422) as u16;
                let (status, body) = call(
                    &app,
                    Method::POST,
                    &payees,
                    Some(&token),
                    Some(json!({pole: v})),
                )
                .await;
                assert_eq!(
                    status.as_u16(),
                    want_status,
                    "{}[{i}]: neplatný príklad {v} musel byť odmietnutý inak: {body}",
                    path.display()
                );
                assert_eq!(
                    body["code"].as_str(),
                    Some(want_code),
                    "{}[{i}]: {v} — zlý kód: {body}",
                    path.display()
                );
            }
        }
    }
}

/// **Hranica namespace (D-74):** súbory v `contracts/finance/requests/`
/// číta peňažný D-74 test a od každého vyžaduje `field`. Prázdny adresár
/// `requests/payees/` by znamenal, že request fixtures príjemcov nik neoveruje.
#[test]
fn wi124_namespace_adresar_request_fixtures() {
    let penazne = std::path::Path::new("../../contracts/finance/requests");
    for entry in std::fs::read_dir(penazne).expect("adresár peňažných request fixtures") {
        let path = entry.expect("položka").path();
        if path.is_dir() {
            continue;
        }
        if path.extension().map(|x| x != "json").unwrap_or(true) {
            continue;
        }
        let fx: Value = serde_json::from_str(&std::fs::read_to_string(&path).expect("čítanie"))
            .expect("platný JSON");
        assert!(
            fx["field"].is_string(),
            "{}: priamo v requests/ smie ležať len peňažná fixture s kľúčom `field`",
            path.display()
        );
    }
    let payees_dir = std::path::Path::new("../../contracts/finance/requests/payees");
    let n = std::fs::read_dir(payees_dir)
        .unwrap_or_else(|e| panic!("adresár {payees_dir:?}: {e}"))
        .filter(|e| {
            e.as_ref()
                .ok()
                .map(|e| e.path().extension().map(|x| x == "json").unwrap_or(false))
                .unwrap_or(false)
        })
        .count();
    assert!(
        n > 0,
        "request fixtures príjemcov musia existovať v {payees_dir:?}"
    );
}

/// **Vlastné pole na príjemcovi (F18f × WI 124):** `entity: "payee"` je v
/// `ENTITY_KINDS` od F18f, ale hodnotu uzol pripojí len entite, ktorej
/// existenciu vie overiť (`LIVE_ENTITY_KINDS`). Príjemca ju vie overiť až od
/// tohto rezu — preto je v množine. Zrušenému príjemcovi pole pripojiť
/// nesmieme: bol by to nový zápis do stavu, ktorý brána odmieta aj pri
/// transakcii (`payee_inactive`, D-09).
#[tokio::test]
async fn vlastne_pole_na_prijemcovi_zije_a_po_zruseni_nie() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, token, _acc, _a, _txns, payees) =
        book_with_account(&app, &shared, "wi124-field").await;

    let p = make_payee(&app, &token, &payees, "Pole na prijemcu").await;

    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/fields"),
        Some(&token),
        Some(json!({"entity": "payee", "name": "ICO", "kind": "text"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "definícia pola na príjemcovi: {body}"
    );
    let fid = body["field_id"].as_str().unwrap().to_string();
    let url = format!("/m/finance/books/{book_id}/fields/{fid}/values");

    // živému príjemcovi pole pripojiť môžeme
    let (status, body) = call(
        &app,
        Method::PUT,
        &url,
        Some(&token),
        Some(json!({"entity_id": &p, "value": "46420871"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "hodnota na živom príjemcovi: {body}"
    );

    // zrušenému už nie (D-09)
    let (status, body) = call(
        &app,
        Method::DELETE,
        &format!("{payees}/{p}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "trash: {body}");
    let (status, body) = call(
        &app,
        Method::PUT,
        &url,
        Some(&token),
        Some(json!({"entity_id": &p, "value": "46420872"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "hodnota na zrušenom príjemcovi: {body}"
    );
    assert_eq!(body["code"].as_str(), Some("entity_not_found"), "{body}");
}
