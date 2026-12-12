#![cfg(feature = "module-finance")]
//! **WI 336 (F18j):** REST **zápis** rozpočtov — `PUT /m/finance/books/{b}/budgets`
//! a `DELETE /m/finance/books/{b}/budgets/{id}` nad **existujúcimi** opmi
//! `budget_set` / `budget_delete` (WI 61). Žiadny nový op, žiadna migrácia,
//! žiadna nová tabuľka — handler je len tenká brána nad `submit` (append +
//! `parse_op` Live + `gate_op` + `apply_op` v jednej SQLite transakcii).
//!
//! **Rozhodnutie tvaru cesty** (karta vyžadovala zdôvodnenie z dôkazov, nie
//! zo sympatie): `PUT` stojí na **kolekcii**, nie na `/{id}`. (1) Existujúci
//! GET je len kolekciový — item cesta `GET …/budgets/{id}` neexistuje, takže
//! `PUT …/budgets/{id}` by deklaroval item zdroj, ktorý sa nedá prečítať.
//! (2) `budget_set` je upsert kľúčovaný `budget_id` a ten **nesie operácia
//! sama v `data`** (`budgets::validate_shape` → `req_uuid`); REST telo mapuje
//! na payload opu 1:1 (D-37 — druhá definícia tvaru na HTTP vrstve zakázaná).
//! `DELETE …/{id}` naopak je: payload `budget_delete` je práve `{budget_id}`,
//! parameter cesty je celé `data` (vzor `DELETE …/payees/{p}`).
//!
//! Čo tento súbor dokazuje (každý test menuje mechanizmus, ktorý hryzie):
//! - `wi336_put_vytvori_rozpocet_a_ack_dava_op_id_seq_record_hash` — PUT
//!   zavolá `budget_set`; ack je `{op_id, seq, record_hash}` ako pri
//!   ostatných zápisoch a GET pohľad ukáže `amount_minor` reťazec i64 (D-68);
//! - `wi336_put_upsert_prepise_tenz_budget_id_druhy_riadok_nevznika` —
//!   druhý PUT s tým istým `budget_id` **prepíše** plán (fold logu),
//!   nevzniká druhý riadok — kľúč operácie, nie HTTP metóda, rozhoduje;
//! - `wi336_delete_zmizuje_z_pohladu_a_druhy_delete_drzi_idempotenciu` —
//!   DELETE volá `budget_delete`; pohľad ho už neukáže, história ostáva v
//!   logu; opakovaný DELETE je platný tombstone, pohľad ostáva prázdny;
//! - `wi336_neclen_404_book_not_found_na_put_aj_delete` — autentizovaný
//!   nečlen nedostane 403 ale **404** (kniha pre neho neexistuje, D-36);
//! - `wi336_matica_rol_bez_prava_403_not_manager_na_put_aj_delete` —
//!   accountant aj reader (členovia) → **403 `not_manager`**, ten istý kód
//!   ako WS brána `budgets::gate` (D-37: REST a WS hlásia to isté);
//! - `wi336_zle_telo_month_mimo_rozsah_400_budget_period` — neplatná
//!   **hodnota** (month=13) je doménová chyba s konkrétnym kódom 400, nie
//!   422 fallback; validuje `validate_shape`, nie DTO (D-37);
//! - `wi336_replay_rovnakeho_op_id_jeden_marker_fin_applied_op` — replay
//!   tej istej `op_id` (vrátanej REST ackom) cez to isté jadro `submit_core`
//!   aplikuje operáciu **práve raz** (`fin_applied_op`, D-35);
//! - `wi336_deny_unknown_fields_422_code_unknown_field_len_drzime` — preklep
//!   v kľúči nesmie byť tichý (D-64); držíme **len kód a status**, text
//!   fixtúrou nie je (MR 130!209 ho prepisuje na slovenčinu — kolízia
//!   zámernie sa);
//! - `wi336_zmluva_zapisu_d69_fixtury` — kontrakt (D-69): ack úspechu +
//!   chybové obálky 404/403/400 (`budget_period`, `budget_currency`)
//!   generované testom do `contracts/finance/`.
//!
//! Harness je zhodný s `finance_wi61_budgets.rs` / `finance_wi61_budgets_read.rs`.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::modules::ModuleLimits;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance::rest_accounts;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi61_budgets.rs`) ----------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(node::store::Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi336-test-media")),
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
        serde_json::from_slice(&bytes).unwrap_or_else(|e| {
            panic!("nie JSON pre {method} {path} (status {status}): {e}")
        })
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

/// Kniha + kategória; vracia `(book_id, category_id, owner_id, owner_token)`.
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
        Some(json!({"name": name, "template": "empty", "settings": {"currency": currency}})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha: {resp}");
    let book_id = resp["book"]["book_id"].as_str().unwrap().to_string();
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

/// Telo `PUT …/budgets` — **presne** kľúče, ktoré pripúšťa DTO
/// (`deny_unknown_fields`); mení sa len to, čo test tvrdí.
fn budget_body(budget_id: &str, category_id: &str, year: i64, month: i64, amount: &str) -> Value {
    json!({
        "budget_id": budget_id,
        "category_id": category_id,
        "year": year,
        "month": month,
        "amount": amount,
        "currency": "EUR",
    })
}

const B1: &str = "33600000-0000-4000-8000-000000000001";
const B2: &str = "33600000-0000-4000-8000-000000000002";

// --- testy ------------------------------------------------------------------

/// **Vytvorenie:** `PUT` na kolekcii zavolá existujúci op `budget_set`; ack
/// je `{op_id, seq, record_hash}` — žiadne pole navyše, žiadne chýbajúce
/// (rovnaká ack zmluva ako pri ostatných zápisoch). GET pohľad ukáže sumu
/// ako `amount_minor` **reťazec i64 minor** (D-68), nie `f64` (D-35).
#[tokio::test]
async fn wi336_put_vytvori_rozpocet_a_ack_dava_op_id_seq_record_hash() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, cat, _owner, token) = book_with_category(&app, &shared, "wi336-create", "EUR").await;

    let (status, ack) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/budgets"),
        Some(&token),
        Some(json!({
            "budget_id": B1,
            "category_id": cat,
            "year": 2026,
            "month": 1,
            "amount": "250.00",
            "currency": "EUR",
            "note": "mesacny plan",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "PUT: {ack}");
    let mut keys: Vec<String> = ack.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, vec!["op_id", "record_hash", "seq"], "ack = {ack}");
    assert!(ack["op_id"].is_string(), "op_id pritomne (idempotencia cez op_id)");
    assert!(ack["seq"].as_i64().unwrap_or(0) >= 1, "seq priradeny: {ack}");

    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/budgets"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "GET: {body}");
    assert_eq!(body["count"], json!(1), "jeden riadok: {body}");
    assert_eq!(body["items"][0]["budget_id"], json!(B1));
    assert_eq!(body["items"][0]["amount_minor"], json!("25000"), "peniaze ako reťazec i64 minor (D-68)");
    assert_eq!(body["items"][0]["note"], json!("mesacny plan"));
}

/// **Úprava (upsert):** druhý `PUT` s tým istým `budget_id` a inou sumou
/// **prepíše** plán — v pohľade je stále **jeden** riadok s novou hodnotou.
/// Kľúčom je `budget_id` niesolý operáciou (WS kontrakt), nie HTTP metóda;
/// keby handler generoval id sám (vzor `payee_create`), úprava by bola
/// nemožná a vznikol by druhý rozpočet.
#[tokio::test]
async fn wi336_put_upsert_prepise_tenz_budget_id_druhy_riadok_nevznika() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, cat, _owner, token) = book_with_category(&app, &shared, "wi336-upsert", "EUR").await;
    let path = format!("/m/finance/books/{book_id}/budgets");

    let (s1, a1) = call(&app, Method::PUT, &path, Some(&token), Some(budget_body(B1, &cat, 2026, 1, "250.00"))).await;
    assert_eq!(s1, StatusCode::OK, "{a1}");
    let (s2, a2) = call(&app, Method::PUT, &path, Some(&token), Some(budget_body(B1, &cat, 2026, 1, "300.00"))).await;
    assert_eq!(s2, StatusCode::OK, "{a2}");
    assert_ne!(a1["op_id"], a2["op_id"], "každý REST submit má vlastný op_id (server ho generuje)");

    let (status, body) = call(&app, Method::GET, &path, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], json!(1), "upsert kľúčovaný budget_id, nie duplikát: {body}");
    assert_eq!(body["items"][0]["amount_minor"], json!("30000"), "platí posledný fakt");
}

/// **Zmazanie:** `DELETE …/budgets/{id}` volá `budget_delete` — pohľad riadok
/// odvolá, log ho necháva (D-35, nie fyzické zmazanie). **Opakovaný** DELETE
/// je idempotentný tombstone: druhá operácia je platná (200) a pohľad ostáva
/// prázdny — identita operácie je `budget_id` z cesty, nie stav pohľadu.
#[tokio::test]
async fn wi336_delete_zmizuje_z_pohladu_a_druhy_delete_drzi_idempotenciu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, cat, _owner, token) = book_with_category(&app, &shared, "wi336-delete", "EUR").await;
    let coll = format!("/m/finance/books/{book_id}/budgets");

    let (s, a) = call(&app, Method::PUT, &coll, Some(&token), Some(budget_body(B2, &cat, 2026, 2, "50.00"))).await;
    assert_eq!(s, StatusCode::OK, "{a}");

    let (s, d1) = call(&app, Method::DELETE, &format!("{coll}/{B2}"), Some(&token), None).await;
    assert_eq!(s, StatusCode::OK, "DELETE: {d1}");
    assert!(d1["op_id"].is_string(), "ack aj pri DELETE: {d1}");

    let (status, body) = call(&app, Method::GET, &coll, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], json!(0), "volaný budget_delete: {body}");

    let (s, d2) = call(&app, Method::DELETE, &format!("{coll}/{B2}"), Some(&token), None).await;
    assert_eq!(s, StatusCode::OK, "druhy DELETE (tombstone): {d2}");
    let (status, body) = call(&app, Method::GET, &coll, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], json!(0), "pohľad ostáva prázdny: {body}");
}

/// **Nečlen:** autentizovaný účet bez členstva v knihe dostane na PUT aj
/// DELETE **404 `book_not_found`** — uzol netecie existenciu (403 by ju
/// potvrdil, D-36). Kontrola členom na tej istej ceste nesmie vrátiť
/// `book_not_found` — inak by 404 pre cudzinca bola fiktívna.
#[tokio::test]
async fn wi336_neclen_404_book_not_found_na_put_aj_delete() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, cat, _owner, owner_token) = book_with_category(&app, &shared, "wi336-outsider", "EUR").await;

    let seed = seed_for("wi336-outsider");
    let (_out_id, out_token) = make_session(&shared, "wi336-outsider", &[&seed]);

    let (s, e) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/budgets"),
        Some(&out_token),
        Some(budget_body(B1, &cat, 2026, 1, "10.00")),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND, "nečlen PUT: {e}");
    assert_eq!(e["code"], json!("book_not_found"), "{e}");

    let (s, e) = call(&app, Method::DELETE, &format!("/m/finance/books/{book_id}/budgets/{B1}"), Some(&out_token), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "nečlen DELETE: {e}");
    assert_eq!(e["code"], json!("book_not_found"), "{e}");

    // kontrola: člen (owner) na tej istej ceste `book_not_found` nedostane —
    // inak by 404 pre cudzinca nevypovedal o členstve, ale o neexistencii
    let (s, ok) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/budgets"),
        Some(&owner_token),
        Some(budget_body(B1, &cat, 2026, 1, "10.00")),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "kontrola člena: {ok}");
    assert_ne!(ok["code"], json!("book_not_found"));
}

/// **Matica rolí:** člen bez práva (accountant, reader) → **403
/// `not_manager`** na PUT aj DELETE. Kód je **ten istý** ako pri WS bráne
/// `budgets::gate` (D-37: REST a WS nesmú hlasit rôzne kódy tej istej vety)
/// a zodpovedá riadku matice `role_allows` pre `budget_set`/`budget_delete`
/// (Vlastník/Správca).
#[tokio::test]
async fn wi336_matica_rol_bez_prava_403_not_manager_na_put_aj_delete() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, cat, _owner, owner_token) = book_with_category(&app, &shared, "wi336-roles", "EUR").await;
    let coll = format!("/m/finance/books/{book_id}/budgets");

    for (username, role) in [("wi336-reader", "reader"), ("wi336-acct", "accountant")] {
        let seed = seed_for(username);
        let (_id, tok) = make_session(&shared, username, &[&seed]);
        let (s, resp) = call(
            &app,
            Method::POST,
            &format!("/m/finance/books/{book_id}/members"),
            Some(&owner_token),
            Some(json!({"account": username, "role": role})),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "member add {role}: {resp}");

        let (s, e) = call(&app, Method::PUT, &coll, Some(&tok), Some(budget_body(B1, &cat, 2026, 1, "10.00"))).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{role} PUT: {e}");
        assert_eq!(e["code"], json!("not_manager"), "{role}: {e}");

        let (s, e) = call(&app, Method::DELETE, &format!("{coll}/{B1}"), Some(&tok), None).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{role} DELETE: {e}");
        assert_eq!(e["code"], json!("not_manager"), "{role}: {e}");
    }

    // kontrola: Vlastník na tej istej ceste 403 nedostane (inak by 403
    // pre accountanta bol fiktívny)
    let (s, ok) = call(&app, Method::PUT, &coll, Some(&owner_token), Some(budget_body(B1, &cat, 2026, 1, "10.00"))).await;
    assert_eq!(s, StatusCode::OK, "owner kontrola: {ok}");
}

/// **Zlé telo (neplatná hodnota):** `month = 13` prejde DTO (typ sedí) a
/// odmietne **doména** — `validate_shape` → kód `budget_period`, HTTP 400.
/// Test zámerne **nepoužíva** neznámy kľúč: text `unknown_field` prepisuje
/// MR 130!209 (karta varovala pred kolíziou fixtúr), tu strážime chybu, ktorú
/// 209 nemení. Validuje doména, nie DTO (D-37: jedna validácia pre WS aj REST).
#[tokio::test]
async fn wi336_zle_telo_month_mimo_rozsah_400_budget_period() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, cat, _owner, token) = book_with_category(&app, &shared, "wi336-badbody", "EUR").await;

    let (s, e) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/budgets"),
        Some(&token),
        Some(budget_body(B1, &cat, 2026, 13, "10.00")),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "month=13: {e}");
    assert_eq!(e["code"], json!("budget_period"), "{e}");
    // D-127: obálka je {code, error} bez interných prefixov navyše
    let mut keys: Vec<String> = e.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, vec!["code", "error"], "obálka D-127: {e}");

    // a nič sa nezapísalo — zamietnutie nie tichá operácia
    let (status, body) = call(&app, Method::GET, &format!("/m/finance/books/{book_id}/budgets"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], json!(0), "400 nesmie zanechať stopu v logu pohľadu: {body}");
}

/// **Replay rovnakého `op_id`:** REST `submit` generuje `op_id` sám (žiadne
/// REST DTO ju neprijíma — idempotencia OTHER writes je rovnaká); replay sa
/// overuje v **tom istom jadre**, ktoré handler volá: `submit_core` s
/// `op_id` vrátenou REST ack aplikuje operáciu práve raz —
/// `fin_applied_op` má jeden marker a pohľad sa nemení (D-35).
#[tokio::test]
async fn wi336_replay_rovnakeho_op_id_jeden_marker_fin_applied_op() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, cat, owner, token) = book_with_category(&app, &shared, "wi336-replay", "EUR").await;
    let coll = format!("/m/finance/books/{book_id}/budgets");

    let body = budget_body(B1, &cat, 2026, 1, "250.00");
    let (s, ack) = call(&app, Method::PUT, &coll, Some(&token), Some(body.clone())).await;
    assert_eq!(s, StatusCode::OK, "{ack}");
    let op_id = ack["op_id"].as_str().unwrap().to_string();

    // replay tou istou op_id cez to isté jadro (submit_core je pub; wi61
    // `dva_submit_rovnakeho_op_id_jeden_marker` je dôkaz, že to ide)
    rest_accounts::submit_core(&shared, &limits(), &owner, &book_id, "budget_set", body, None, &op_id)
        .expect("replay tej istej op_id je idempotentný, nie conflict");

    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_applied_op WHERE op_id = ?1", &[&op_id]),
        1,
        "op_id aplikovaný práve raz (fin_applied_op)"
    );
    let (status, view) = call(&app, Method::GET, &coll, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["count"], json!(1), "pohľad sa replayom nemení: {view}");
    assert_eq!(view["items"][0]["amount_minor"], json!("25000"));
}

/// **Preklep v kľúči nesmie byť tichý** (WI 149, D-64): DTO má
/// `deny_unknown_fields` → 422 s kódom `unknown_field`. Držíme **len kód a
/// status** — text obálky zámernie nie je fixtúrou, lebo MR 130!209 (karta
/// 330) ho prepisuje z anglickej vety serde na slovenčinu; fixtúra by
/// kolísala s cudzou MR. Kód `unknown_field` sa meniť nemá.
#[tokio::test]
async fn wi336_deny_unknown_fields_422_code_unknown_field_len_drzime() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, cat, _owner, token) = book_with_category(&app, &shared, "wi336-unknown", "EUR").await;

    let mut body = budget_body(B1, &cat, 2026, 1, "10.00");
    body["amunt"] = json!("999.00"); // preklep: `amount`

    let (s, e) = call(&app, Method::PUT, &format!("/m/finance/books/{book_id}/budgets"), Some(&token), Some(body)).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "unknown field: {e}");
    assert_eq!(e["code"], json!("unknown_field"), "{e}");

    // a nič sa nezapísalo — hlasné odmietnutie, nie tichá operácia (WI 149)
    let (status, view) = call(&app, Method::GET, &format!("/m/finance/books/{book_id}/budgets"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["count"], json!(0), "422 nesmie zanechať rozpočet: {view}");
}

// --- zmluvy (D-69) -----------------------------------------------------------

fn contracts_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/finance")
}

/// Vzor `write_or_compare` z `finance_wi61_budgets_read.rs`: fixtúru
/// generuje test z živého handlera (`UPDATE_CONTRACTS=1`), bez neho porovnáva.
fn write_or_compare(name: &str, got: &Value) {
    let path = contracts_dir().join(name);
    let want = serde_json::to_string_pretty(got).expect("pretty json") + "\n";
    if std::env::var("UPDATE_CONTRACTS").is_ok() {
        std::fs::write(&path, &want).expect("zapis fixture");
        return;
    }
    let old = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("chýba kontraktový fixture {} — spusti UPDATE_CONTRACTS=1", path.display()));
    assert_eq!(old, want, "kontrakt {} sa líši od fixtureu (ak je zmena zámer, prepíš fixtures a zosynchronizuj FE kópiu, D-81)", name);
}

fn sorted_keys(v: &Value) -> Vec<String> {
    let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
    k.sort();
    k
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// **Zmluva zápisu rozpočtov (D-69):** FE si vendoruje tvar ack úspechu a
/// chybové obálky (HTTP, kód). Všetkých päť fixtúr generuje tento test z
/// živých handlerov — sú to **jediné nové** súbory v `contracts/finance/`;
/// existujúce fixtúry sa týmto testom **nemenia** (žiadny `unknown_field`
/// záznam — ten patrí do teritória MR 130!209). Piatu dopĺňa WI 357 ako dlh
/// z code review: uzol produkuje kód `budget_currency` od WI 61, ale bez
/// fixtúry si ho FE nemôže nadviazať (D-69 je pár BE fixtúra + FE kópia).
#[tokio::test]
async fn wi336_zmluva_zapisu_d69_fixtury() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, cat, _owner, owner_token) = book_with_category(&app, &shared, "wi336-zmluva", "EUR").await;
    let coll = format!("/m/finance/books/{book_id}/budgets");

    // --- úspech: ack PUT ---------------------------------------------------
    let (status, ack) = call(&app, Method::PUT, &coll, Some(&owner_token), Some(budget_body(B1, &cat, 2026, 1, "1250.00"))).await;
    assert_eq!(status, StatusCode::OK, "{ack}");
    let mut typy = serde_json::Map::new();
    for (k, v) in ack.as_object().unwrap() {
        typy.insert(k.clone(), json!(type_name(v)));
    }
    let fx = json!({
        "meta": "WI 336: ack PUT /m/finance/books/{b}/budgets — upsert opu budget_set; ack je zhodný s ostatnými zápismi (op_id, seq, record_hash)",
        "status": 200,
        "klice": sorted_keys(&ack),
        "typy": typy,
    });
    write_or_compare("budget_write_ack.json", &fx);

    // --- 404: nečlen ---------------------------------------------------------
    let seed = seed_for("wi336-zmluva-neclen");
    let (_out_id, out_token) = make_session(&shared, "wi336-zmluva-neclen", &[&seed]);
    let (status, err) = call(&app, Method::PUT, &coll, Some(&out_token), Some(budget_body(B2, &cat, 2026, 1, "1.00"))).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{err}");
    write_or_compare("error_budget_book_not_found_write.json", &err);

    // --- 403: člen bez práva --------------------------------------------------
    let seed = seed_for("wi336-zmluva-reader");
    let (_r_id, r_token) = make_session(&shared, "wi336-zmluva-reader", &[&seed]);
    let (s, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&owner_token),
        Some(json!({"account": "wi336-zmluva-reader", "role": "reader"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{resp}");
    let (status, err) = call(&app, Method::PUT, &coll, Some(&r_token), Some(budget_body(B2, &cat, 2026, 1, "1.00"))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{err}");
    write_or_compare("error_budget_not_manager_write.json", &err);

    // --- 400: zlé telo (neplatná hodnota, month mimo rozsahu) -----------------
    let (status, err) = call(&app, Method::PUT, &coll, Some(&owner_token), Some(budget_body(B2, &cat, 2026, 13, "1.00"))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    write_or_compare("error_budget_period_write.json", &err);

    // --- 400: mena rozpočtu ≠ mena knihy (WI 357, dlh z code review) ----------
    // `budget_body` drží `"currency": "EUR"` (mena knihy); mení sa len to, čo
    // test tvrdí — rovnaký vzor ako `wi336_deny_unknown_fields_...`. Odmieta to
    // brána `budgets::gate` (D-74: riadok v inej mene je chyba, nie tichá
    // konverzia) a `REJECT_CODES` mapuje jej hlavičku na **400**, nie 422 ako
    // `plan_currency` (D-126: tu je zlý tvar hodnoty, nie nezhoda referencie).
    let mut zle_menu = budget_body(B2, &cat, 2026, 1, "1.00");
    zle_menu["currency"] = json!("CZK");
    let (status, err) = call(&app, Method::PUT, &coll, Some(&owner_token), Some(zle_menu)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(err["code"], json!("budget_currency"), "{err}");
    write_or_compare("error_budget_currency_write.json", &err);
}
