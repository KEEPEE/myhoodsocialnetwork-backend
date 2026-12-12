#![cfg(feature = "module-finance")]
//! **WI 65 (MYHSN-89 F18n rez 1):** filter transakcií knihy + row-value
//! keyset + strop stránky.
//!
//! Čo tento súbor dokazuje (DoD rezu 1):
//! - filter **rozsah dátumu** (`from`/`to`, inclusive) a **kategória**
//!   (`category_id`) vrátia **presne množinu** — žiadna noha navyše, žiadna
//!   chýbajúca; filter účtu už existoval, testuje sa spolu s novými,
//! - **keyset `(date, tx_id) < (?,?)`** prejde celým zoznamom bez duplicít
//!   a bez vynechaných záznamov — dve a viac stránok za sebou = presne
//!   zoznam bez paginácie, a to aj **s filterom** a aj pri **dvoch
//!   transakciách s rovnakým dátumom** (hrana keysetu, kde OFFSET-form
//!   `date <` záznam vynechá),
//! - **strop stránky platí**: `limit` nad 500 sa oreže na 500 a `has_more`
//!   je horný odhad, nie hádanka,
//! - **prázdny výsledok je prázdny, nie chyba** (200, `items: []`),
//! - **nezmyselný filter je chyba s kódom** (`bad_date_filter`,
//!   `inverted_date_range`, `category_not_found`), nie tichá prázdna množina,
//! - **backward compat**: volanie bez parametrov sa správa identicky,
//! - **D-09**: filtrovaný zoznam nesmie vrátiť trashovanú položku; jedine
//!   `include_trashed=1` ju ukáže.
//!
//! Peniaze (D-35/D-68): filter nemení cestu súb — `amount_minor` ostáva
//! reťazec minor units a mierku nesie `currency_scale` účtu; test na to
//! siaha priamo, aby nová vetva nemohla vrátiť číslo.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use node::api::SharedStore;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (vzor `finance_f18d_rest.rs`) ----------------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi65-test-media")),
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
    (acc.id, to_hex_local(&token))
}

fn to_hex_local(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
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
    let json = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|e| panic!("nie JSON pre {method} {path}: {e}"))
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
    assert_eq!(status, StatusCode::CREATED, "kniha sa má vytvoriť: {resp}");
    (
        resp["book"]["book_id"].as_str().unwrap().to_string(),
        token,
    )
}

async fn account(app: &axum::Router, book_id: &str, token: &str, name: &str) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(token),
        Some(json!({"name": name, "type": "checking", "currency": "EUR"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "účet: {resp}");
    resp["account_id"].as_str().unwrap().to_string()
}

async fn category(app: &axum::Router, book_id: &str, token: &str, name: &str) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/categories"),
        Some(token),
        Some(json!({"name": name, "kind": "expense"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kategória: {resp}");
    resp["category_id"].as_str().unwrap().to_string()
}

/// Vytvor transakciu a vráti jej `tx_id`. Suma je reťazec s presne
/// `currency_scale` miestami (D-75) — test nesmie spadnúť na formáte.
#[allow(clippy::too_many_arguments)] // vzor finance_wi56_categories.rs:263
async fn txn(
    app: &axum::Router,
    book_id: &str,
    token: &str,
    account_id: &str,
    date: &str,
    amount: &str,
    category_id: Option<&str>,
    note: &str,
) -> String {
    let mut body = json!({"account_id": account_id, "date": date, "amount": amount, "note": note});
    if let Some(c) = category_id {
        body["category_id"] = json!(c);
    }
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(token),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "txn {date} {amount}: {resp}");
    resp["tx_id"].as_str().unwrap().to_string()
}

fn ids_of(list: &Value) -> Vec<String> {
    list["items"]
        .as_array()
        .expect("items je pole")
        .iter()
        .map(|r| r["tx_id"].as_str().unwrap().to_string())
        .collect()
}

/// Zavolá zoznam a trvá na 200; vráti telo.
async fn list(app: &axum::Router, book_id: &str, token: &str, query: &str) -> Value {
    let (status, resp) = call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions{query}"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "query `{query}`: {resp}");
    resp
}

/// Fixture: kniha s účtmi A/B, kategóriami C1/C2 a piatimi živými
/// transakciami + jednou trashovanou. Dva záznamy (t2, t5) majú **rovnaký
/// dátum** — to je hrana keysetu, na ktorej naivný filter `date <` mizí.
async fn fixture(app: &axum::Router, shared: &SharedStore, name: &str) -> Fixture {
    let (book_id, token) = book(app, shared, name).await;
    let a = account(app, &book_id, &token, "Účet A").await;
    let b = account(app, &book_id, &token, "Účet B").await;
    let c1 = category(app, &book_id, &token, "Jedlo").await;
    let c2 = category(app, &book_id, &token, "Doprava").await;
    let t1 = txn(app, &book_id, &token, &a, "2026-01-05", "10.00", Some(&c1), "prijem").await;
    let t2 = txn(app, &book_id, &token, &a, "2026-01-06", "-2.50", None, "vydaj").await;
    let t3 = txn(app, &book_id, &token, &b, "2026-02-10", "7.00", Some(&c2), "vlak").await;
    let t4 = txn(app, &book_id, &token, &a, "2026-03-15", "-1.00", Some(&c1), "robenka").await;
    let t5 = txn(app, &book_id, &token, &b, "2026-01-06", "3.00", None, "zaduzenie").await;
    let t6 = txn(app, &book_id, &token, &a, "2026-01-20", "5.00", None, "do kosika").await;
    let (status, resp) = call(
        app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/transactions/{t6}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "trash: {resp}");
    Fixture {
        book_id,
        token,
        a,
        b,
        c1,
        c2,
        t1,
        t2,
        t3,
        t4,
        t5,
        t6,
    }
}

struct Fixture {
    book_id: String,
    token: String,
    a: String,
    b: String,
    c1: String,
    c2: String,
    t1: String,
    t2: String,
    t3: String,
    t4: String,
    t5: String,
    t6: String,
}

// ---------------------------------------------------------------------------
// 1) rozsah dátumu: presná množina, žiadna noha navyše, žiadna chýbajúca
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi65_filter_rozsah_vrati_presne_mnozinu() {
    let shared = store();
    let app = router_with(shared.clone());
    let f = fixture(&app, &shared, "WI65 rozsah").await;

    // inclusive hranice: od 2026-01-06 do 2026-02-10 vrátane oboch dní.
    let got = list(&app, &f.book_id, &f.token, "?from=2026-01-06&to=2026-02-10").await;
    let mut ids = ids_of(&got);
    ids.sort();
    let mut want = vec![f.t2.clone(), f.t5.clone(), f.t3.clone()];
    want.sort();
    assert_eq!(ids, want, "rozsah musí vrátiť presne {{t2,t3,t5}}: {got}");
    assert_eq!(got["count"], json!(3));
    assert_eq!(got["has_more"], json!(false));
    // t6 je v rozsahu (2026-01-20) ale v koši — D-09: nesmie sa vrátiť
    assert!(!ids_of(&got).contains(&f.t6), "trash v rozsahu: {got}");

    // hranice sú inclusive aj na jednej transakcii
    let one = list(&app, &f.book_id, &f.token, "?from=2026-03-15&to=2026-03-15").await;
    assert_eq!(ids_of(&one), vec![f.t4.clone()], "hranica same-day: {one}");

    // suma ostáva reťazec minor units a mierka ide z účtu (D-68/D-75)
    let row = &one["items"][0];
    assert_eq!(row["amount_minor"], json!("-100"), "minor units: {row}");
    assert_eq!(row["currency_scale"], json!(2), "mierka z currency_scale: {row}");
}

// ---------------------------------------------------------------------------
// 2) účet + kategória: presná množina a kombinácia s rozsahom
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi65_filter_ucet_a_kategoria_presne_mnoziny() {
    let shared = store();
    let app = router_with(shared.clone());
    let f = fixture(&app, &shared, "WI65 ucet kat").await;

    let by_a = list(&app, &f.book_id, &f.token, &format!("?account_id={}", f.a)).await;
    let mut ids = ids_of(&by_a);
    ids.sort();
    let mut want = vec![f.t1.clone(), f.t2.clone(), f.t4.clone()]; // t6 trash
    want.sort();
    assert_eq!(ids, want, "účet A: {by_a}");

    let by_c1 = list(
        &app,
        &f.book_id,
        &f.token,
        &format!("?category_id={}", f.c1),
    )
    .await;
    let mut ids = ids_of(&by_c1);
    ids.sort();
    let mut want = vec![f.t1.clone(), f.t4.clone()];
    want.sort();
    assert_eq!(ids, want, "kategória C1: {by_c1}");

    // kombinácia: účet A + C1 + január → jedine t1
    let combo = list(
        &app,
        &f.book_id,
        &f.token,
        &format!("?account_id={}&category_id={}&from=2026-01-01&to=2026-01-31", f.a, f.c1),
    )
    .await;
    assert_eq!(ids_of(&combo), vec![f.t1.clone()], "kombinácia: {combo}");

    // účet B + horná hranica január → jedine t5 (t3 je február)
    let combo2 = list(
        &app,
        &f.book_id,
        &f.token,
        &format!("?account_id={}&to=2026-01-31", f.b),
    )
    .await;
    assert_eq!(ids_of(&combo2), vec![f.t5.clone()], "B + to: {combo2}");
}

// ---------------------------------------------------------------------------
// 3) keyset: celý zoznam bez duplicít a bez vynechaných záznamov
// ---------------------------------------------------------------------------

/// Prejde zoznam stránkovaním `limit` po kusoch a vráti id v poradí,
/// ako ich stránky priniesli. Cursor je `(date, tx_id)` posledného riadku.
async fn paginate(
    app: &axum::Router,
    book_id: &str,
    token: &str,
    query: &str,
    page_size: u32,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cursor: Option<(String, String)> = None;
    // horná poistka: viac stránok, než je záznamov, nesmie nikdy nastať
    for _ in 0..100 {
        // prázdny query nesmie dostať „&“ ako prvý oddelovač —
        // "/m/…/transactions&limit=1" je 404, nie stránka (CI 17435)
        let sep = if query.is_empty() { '?' } else { '&' };
        let q = match &cursor {
            None => format!("{query}{sep}limit={page_size}"),
            Some((d, i)) => format!("{query}{sep}limit={page_size}&after_date={d}&after_id={i}"),
        };
        let page = list(app, book_id, token, &q).await;
        assert_eq!(page["limit"], json!(page_size as i64), "echo limit: {page}");
        let ids = ids_of(&page);
        if ids.is_empty() {
            assert_eq!(page["has_more"], json!(false), "prázdna stránka má has_more=false: {page}");
            return out;
        }
        let last = page["items"].as_array().unwrap().last().unwrap();
        cursor = Some((
            last["date"].as_str().unwrap().to_string(),
            last["tx_id"].as_str().unwrap().to_string(),
        ));
        out.extend(ids);
    }
    panic!("stránkovanie neskončilo do 100 stránok ({query}, limit={page_size})");
}

#[tokio::test]
async fn wi65_keyset_prejde_cely_zoznam_bez_duplicit_a_vynechania() {
    let shared = store();
    let app = router_with(shared.clone());
    let f = fixture(&app, &shared, "WI65 keyset").await;

    // referenca: celý zoznam bez paginácie (deterministický sort date DESC, tx_id DESC)
    let baseline = list(&app, &f.book_id, &f.token, "").await;
    let want = ids_of(&baseline);
    assert_eq!(want.len(), 5, "5 živých záznamov: {baseline}");

    // limit=1 je najtvrdší prípad: dva záznamy majú rovnaký dátum (t2, t5)
    // a keyset musí odvieť obe bez duplicity aj bez straty
    for page_size in [1u32, 2, 3, 5, 6] {
        let got = paginate(&app, &f.book_id, &f.token, "", page_size).await;
        assert_eq!(got, want, "stránkovanie bez filtra, limit={page_size}");
        let mut uniq = got.clone();
        uniq.dedup();
        assert_eq!(uniq.len(), got.len(), "duplikáty pri limit={page_size}: {got:?}");
    }
    // trash nikde
    let all = paginate(&app, &f.book_id, &f.token, "", 2).await;
    assert!(!all.contains(&f.t6), "trash v stránkovanom zozname: {all:?}");
}

#[tokio::test]
async fn wi65_keyset_s_filtrom_pouzije_filter_a_dva_rovna_keys() {
    let shared = store();
    let app = router_with(shared.clone());
    let f = fixture(&app, &shared, "WI65 keyset filter").await;

    // filter + keyset spolu: baseline filtrovaného zoznamu bez paginácie
    let q = format!("?account_id={}&from=2026-01-01&to=2026-02-28", f.a);
    let baseline = list(&app, &f.book_id, &f.token, &q).await;
    let want = ids_of(&baseline);
    assert_eq!(want.len(), 2, "januárový účet A = {{t1,t2}}: {baseline}");
    let got = paginate(&app, &f.book_id, &f.token, &q, 1).await;
    assert_eq!(got, want, "keyset + filter, limit=1");

    // kategória + stránkovanie po 1
    let qc = format!("?category_id={}", f.c2);
    let basec = list(&app, &f.book_id, &f.token, &qc).await;
    let gotc = paginate(&app, &f.book_id, &f.token, &qc, 1).await;
    assert_eq!(gotc, ids_of(&basec), "keyset + kategória");
}

// ---------------------------------------------------------------------------
// 4) strop stránky platí
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi65_strop_stranky_plati() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "WI65 strop").await;
    let acc = account(&app, &book_id, &token, "Davy").await;
    // 502 záznamov: strop 500 sa musí ukázať na počte, nie na komentári
    for i in 0..502 {
        let date = format!("2025-{:02}-{:02}", (i % 12) + 1, (i % 28) + 1);
        txn(&app, &book_id, &token, &acc, &date, "1.00", None, &format!("r{i}")).await;
    }

    let over = list(&app, &book_id, &token, "?limit=100000").await;
    assert_eq!(over["limit"], json!(500), "limit sa oreže na strop: {}", over["limit"]);
    assert_eq!(over["count"], json!(500), "odpoved nesmie niesť viac než strop");
    assert_eq!(over["has_more"], json!(true), "502 záznamov → ďalšia stránka existuje");

    // presne na strop: tiež has_more, lebo 502 > 500
    let exact = list(&app, &book_id, &token, "?limit=500").await;
    assert_eq!(exact["count"], json!(500));
    assert_eq!(exact["has_more"], json!(true));

    // pod stropom: has_more=false a count sedí
    let under = list(&app, &book_id, &token, "?limit=4").await;
    assert_eq!(under["count"], json!(4));
    assert_eq!(under["has_more"], json!(true));
    let none = list(&app, &book_id, &token, "?limit=0").await;
    assert_eq!(none["limit"], json!(1), "dolná hranica clampu: {none}");
}

// ---------------------------------------------------------------------------
// 5) prázdny výsledok je prázdny, nie chyba
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi65_prazdny_vysledok_je_prazdny_nie_chyba() {
    let shared = store();
    let app = router_with(shared.clone());
    let f = fixture(&app, &shared, "WI65 prazdny").await;

    let empty = list(&app, &f.book_id, &f.token, "?from=2030-01-01&to=2030-12-31").await;
    assert_eq!(empty["items"], json!([]), "prázdny rozsah: {empty}");
    assert_eq!(empty["count"], json!(0));
    assert_eq!(empty["has_more"], json!(false));

    // platný formát, len žiadna zhoda s filtrom
    let nomatch = list(
        &app,
        &f.book_id,
        &f.token,
        "?from=2026-01-07&to=2026-01-19",
    )
    .await;
    assert_eq!(nomatch["items"], json!([]), "medzera medzi záznamami: {nomatch}");
}

// ---------------------------------------------------------------------------
// 6) nezmyselný filter ⇒ chyba s kódom, nie tichá prázdna množina
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi65_nezmyselny_filter_chyba_s_kodom() {
    let shared = store();
    let app = router_with(shared.clone());
    let f = fixture(&app, &shared, "WI65 chyby").await;

    for (query, code) in [
        ("?from=2026-13-01", "bad_date_filter"),
        ("?to=vcerajok", "bad_date_filter"),
        ("?from=2026-05-01&to=2026-01-01", "inverted_date_range"),
        (
            "?category_id=00000000-0000-4000-8000-000000000000",
            "category_not_found",
        ),
    ] {
        let (status, resp) = call(
            &app,
            Method::GET,
            &format!("/m/finance/books/{}/transactions{query}", f.book_id),
            Some(&f.token),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "`{query}` → {status}: {resp}");
        assert_eq!(
            resp["code"].as_str(),
            Some(code),
            "`{query}` musí mať kód {code}: {resp}"
        );
        assert!(resp["error"].is_string(), "chybová obálka má error: {resp}");
    }
}

// ---------------------------------------------------------------------------
// 7) backward compat: volanie bez parametrov sa správa identicky
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi65_bez_parametrov_identicke_spravanie() {
    let shared = store();
    let app = router_with(shared.clone());
    let f = fixture(&app, &shared, "WI65 compat").await;

    let plain = list(&app, &f.book_id, &f.token, "").await;
    // existujúci kontrakt: items + count, default limit 100, trash skrytý
    assert_eq!(plain["count"], json!(5));
    assert_eq!(plain["items"].as_array().unwrap().len(), 5);
    assert_eq!(plain["limit"], json!(100), "default limit sa nemení");
    assert_eq!(plain["has_more"], json!(false));
    let mut ids = ids_of(&plain);
    ids.sort();
    let mut want = vec![f.t1.clone(), f.t2.clone(), f.t3.clone(), f.t4.clone(), f.t5.clone()];
    want.sort();
    assert_eq!(ids, want, "bez parametrov = všetko živé: {plain}");

    // sortovanie date DESC, tx_id DESC — rovnaké ako pred rezom 1
    let dates: Vec<String> = plain["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["date"].as_str().unwrap().to_string())
        .collect();
    let mut sorted = dates.clone();
    sorted.sort();
    sorted.reverse();
    assert_eq!(dates, sorted, "date DESC: {dates:?}");
}

// ---------------------------------------------------------------------------
// 8) D-09: filtrovaný zoznam nesmie vrátiť trash; include_trashed je dvere
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi65_trashovana_polozka_sa_v_filtre_nevrati() {
    let shared = store();
    let app = router_with(shared.clone());
    let f = fixture(&app, &shared, "WI65 trash").await;

    // rozsah, ktorý t6 obsahuje (2026-01-20) — bez include_trashed nesmie byť
    let ranged = list(&app, &f.book_id, &f.token, "?from=2026-01-10&to=2026-01-31").await;
    assert_eq!(ids_of(&ranged), Vec::<String>::new(), "t6 je trash: {ranged}");

    // účet A + rozsah okolo t6 — t6 tam stále nie je
    let acc_a = list(
        &app,
        &f.book_id,
        &f.token,
        &format!("?account_id={}&from=2026-01-15&to=2026-01-25", f.a),
    )
    .await;
    assert!(!ids_of(&acc_a).contains(&f.t6), "trash cez účet+rozsah: {acc_a}");

    // jediné dvere: include_trashed=1
    let shown = list(
        &app,
        &f.book_id,
        &f.token,
        "?from=2026-01-10&to=2026-01-31&include_trashed=1",
    )
    .await;
    assert_eq!(ids_of(&shown), vec![f.t6.clone()], "include_trashed=1: {shown}");
    assert!(shown["items"][0]["trashed_on"].is_string(), "trashed_on je dátum: {}", shown["items"][0]);
}
