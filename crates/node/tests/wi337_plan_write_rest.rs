#![cfg(feature = "module-finance")]
//! **WI 337 (F18h):** REST write routy pre plánované transakcie —
//! `PUT /m/finance/books/{b}/plans` (op `plan_create`) a
//! `DELETE /m/finance/books/{b}/plans/{id}` (op `plan_delete`).
//!
//! # Rozhodnutie o tvare routy (z tvaru opu, nie naopak)
//! `plans::validate_shape` vyžaduje `plan_id` ako **UUID v `data`**
//! (`req_uuid(data, "plan_id")`) — na WS ceste ho posiela volajúci a uzol
//! ho nikde negeneruje (na rozdiel od `payee_create`). REST telo preto
//! mapuje na payload opu 1:1 a `plan_id` je pole tela → **PUT na
//! kolekcii**, nie na item ceste (item `GET …/plans/{id}` neexistuje,
//! PUT by deklaroval čitateľný item zdroj, ktorý nie je — rovnaký
//! argument ako pri `payees/{p}`). `DELETE …/plans/{id}` je v poriadku:
//! payload `plan_delete` je práve `{plan_id}`, parameter cesty mapuje 1:1
//! na celé `data`. `plan_update` neexistuje (`PLAN_OP_TYPES` sú práve
//! dva) a karta zakazuje nový op — úprava plánu si vyžaduje samostatnú
//! kartu.
//!
//! # Čo hryzie
//! - `wi337_put_vytvori_plan_a_ack_dava_op_id_seq_record_hash` — ack zmluva,
//!   suma na drôt reťazec (D-68, nikdy `f64` — D-35);
//! - `wi337_put_upsert_prepise_tenz_plan_id_druhy_riadok_nevznika` —
//!   resend PUT konverguje (posledný fakt na `plan_id` vyhráva,
//!   `scan_active_plans`);
//! - `wi337_delete_zmizuje_z_pohladu_a_druhy_delete_drzi_idempotenciu` —
//!   tombstone D-09, brána existenciu plánu nestráži;
//! - `wi337_replay_rovnakeho_op_id_jeden_marker_fin_applied_op` — replay
//!   cez to isté jadro (`submit_core`) aplikuje operáciu práve raz;
//! - `wi337_neclen_404_book_not_found_na_put_aj_delete` (D-36);
//! - `wi337_matica_rol_bez_prava_403_not_manager_na_put_aj_delete` —
//!   accountant/member/reader; kód `not_manager` je ten istý ako pri WS
//!   bráne `plans::gate` (D-37);
//! - `wi337_run_now_nepozna_kluc_422_unknown_field_a_beh_sa_nespusti` —
//!   **WI 176: klient nesmie vynútiť beh plánu**; telo s `run_now` padne
//!   hlasne (422 `unknown_field`), plán nevznikne a `fin_transaction`
//!   zostáva prázdna — scheduler má naďalej jediný vstupeň
//!   (`POST …/plans/run` / cron operátora);
//! - `wi337_zle_telo_amount_nie_kanonicky_text_422_rejected_a_nic_sa_nezapise`;
//! - `wi337_plan_v_inej_mene_nez_ucet_422_plan_currency` — menované kódové
//!   odmietnutie brány (D-126), REST dosiahne tú istú bránu čo WS;
//! - `wi337_run_po_put_vytvori_vyskyt_viazany_na_plan` — **druhá polovica
//!   akceptačného kritéria karty:** `POST …/plans/run` po REST `PUT`
//!   vygeneruje výskyt (riadok v `fin_transaction` + marker v
//!   `fin_applied_op`) a ten je viazaný na plán deterministickým
//!   `tx_id`/sumou/účtom — nie len „niečo pribudlo“;
//! - `wi337_zmluva_zapisu_d69_fixtury` — **jediné nové** súbory v
//!   `contracts/finance/`; žiadna `unknown_field` fixtúra (text neznámeho
//!   kľúča prepisuje cudzia MR 130!209 — držíme len status a kód,
//!   rozhodnutie zhodné s WI 336).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::modules::ModuleLimits;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance::{plans, rest_accounts};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (vzor `finance_wi59_rez3.rs` / `finance_wi195_plans_contracts.rs`)

fn store() -> SharedStore {
    Arc::new(Mutex::new(node::store::Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi337-media")),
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
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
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

/// Kniha + jeden účet (`currency`). Vracia `(book_id, account_id, owner_id, token)`.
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

/// Telo `PUT …/plans` — **presne** kľúče, ktoré pripúšťa DTO
/// (`deny_unknown_fields`); mení sa len to, čo test tvrdí.
fn plan_body(plan_id: &str, account_id: &str, amount: &str, currency: &str) -> Value {
    json!({
        "plan_id": plan_id,
        "account_id": account_id,
        "frequency": "monthly",
        "day_of_month": 15,
        "amount": amount,
        "currency": currency,
    })
}

const P1: &str = "33700000-0000-4000-8000-000000000001";
const P2: &str = "33700000-0000-4000-8000-000000000002";

// --- testy ------------------------------------------------------------------

/// **Vytvorenie plánu REST:** `PUT` na kolekcii volá existujúci op
/// `plan_create`; ack je `{op_id, seq, record_hash}` — žiadne pole navyše,
/// žiadne chýbajúce (rovnaká ack zmluva ako pri ostatných zápisoch). GET
/// pohľad ukáže sumu ako **reťazec** (D-68: nikdy JSON číslo / `f64` —
/// D-35) a `plan_id` zhodný s telom (kľúč volí klient, uzol negeneruje).
#[tokio::test]
async fn wi337_put_vytvori_plan_a_ack_dava_op_id_seq_record_hash() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, acc, _owner, token) =
        book_with_account(&app, &shared, "wi337-create", "EUR").await;

    let (status, ack) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/plans"),
        Some(&token),
        Some(json!({
            "plan_id": P1,
            "account_id": acc,
            "frequency": "monthly",
            "day_of_month": 15,
            "amount": "12.50",
            "currency": "EUR",
            "note": "najom",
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
        &format!("/m/finance/books/{book_id}/plans"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "GET: {body}");
    assert_eq!(body["count"], json!(1), "jeden aktívny plán: {body}");
    assert_eq!(body["items"][0]["plan_id"], json!(P1));
    assert_eq!(
        body["items"][0]["amount"],
        json!("12.50"),
        "suma ide reťazec (D-68), nie f64 (D-35): {body}"
    );
    assert_eq!(body["items"][0]["note"], json!("najom"));
}

/// **Replay/resend PUT (kolekcia):** druhý `PUT` s tým istým `plan_id`
/// plán **prepíše**, nezaloží druhý — čítací pohľad je „posledný fakt na
/// `plan_id` vyhráva“ (`scan_active_plans`), a práve preto je PUT na
/// kolekcii správne: idempotencia podľa cieľa (`plan_id`), nie podľa
/// náhodného ID uzla. (Replay na úrovni logu — tá istá `op_id` — meria
/// `wi337_replay_rovnakeho_op_id_jeden_marker_fin_applied_op`.)
#[tokio::test]
async fn wi337_put_upsert_prepise_tenz_plan_id_druhy_riadok_nevznika() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, acc, _owner, token) =
        book_with_account(&app, &shared, "wi337-upsert", "EUR").await;
    let coll = format!("/m/finance/books/{book_id}/plans");

    let (s1, a1) = call(&app, Method::PUT, &coll, Some(&token), Some(plan_body(P1, &acc, "10.00", "EUR"))).await;
    assert_eq!(s1, StatusCode::OK, "{a1}");
    let (s2, a2) = call(&app, Method::PUT, &coll, Some(&token), Some(plan_body(P1, &acc, "11.00", "EUR"))).await;
    assert_eq!(s2, StatusCode::OK, "{a2}");

    let (status, body) = call(&app, Method::GET, &coll, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], json!(1), "jeden plán, nie dva: {body}");
    assert_eq!(body["items"][0]["plan_id"], json!(P1));
    assert_eq!(body["items"][0]["amount"], json!("11.00"), "posledný fakt vyhráva: {body}");
}

/// **Zmazanie:** `DELETE …/plans/{id}` volá `plan_delete` — pohľad plán
/// od tohto faktu neukáže (tombstone D-09, história ostáva v logu).
/// Druhý DELETE je idempotentný: brána existenciu plánu nestráži
/// (`plan_delete` na neznámy `plan_id` je platná operácia, WI 59 rez 2).
#[tokio::test]
async fn wi337_delete_zmizuje_z_pohladu_a_druhy_delete_drzi_idempotenciu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, acc, _owner, token) =
        book_with_account(&app, &shared, "wi337-delete", "EUR").await;
    let coll = format!("/m/finance/books/{book_id}/plans");

    let (s, a) = call(&app, Method::PUT, &coll, Some(&token), Some(plan_body(P1, &acc, "10.00", "EUR"))).await;
    assert_eq!(s, StatusCode::OK, "{a}");

    let (s, d1) = call(&app, Method::DELETE, &format!("{coll}/{P1}"), Some(&token), None).await;
    assert_eq!(s, StatusCode::OK, "DELETE: {d1}");
    let (status, body) = call(&app, Method::GET, &coll, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], json!(0), "tombstone neviditeľný (D-09): {body}");

    let (s, d2) = call(&app, Method::DELETE, &format!("{coll}/{P1}"), Some(&token), None).await;
    assert_eq!(s, StatusCode::OK, "druhy DELETE (tombstone): {d2}");
    let (status, body) = call(&app, Method::GET, &coll, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], json!(0), "pohľad ostáva prázdny: {body}");
}

/// **Replay tej istej `op_id`:** REST `submit` generuje `op_id` sám (žiadne
/// REST DTO ju neprijíma); replay sa overuje v **tom istom jadre**, ktoré
/// handler volá — `submit_core` s `op_id` vrátenou REST ack aplikuje
/// operáciu práve raz: `fin_applied_op` má jeden marker a pohľad sa
/// nemení (D-35; vzor WI 336 / WI 61).
#[tokio::test]
async fn wi337_replay_rovnakeho_op_id_jeden_marker_fin_applied_op() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, acc, owner, token) =
        book_with_account(&app, &shared, "wi337-replay", "EUR").await;
    let coll = format!("/m/finance/books/{book_id}/plans");

    let body = plan_body(P1, &acc, "10.00", "EUR");
    let (s, ack) = call(&app, Method::PUT, &coll, Some(&token), Some(body.clone())).await;
    assert_eq!(s, StatusCode::OK, "{ack}");
    let op_id = ack["op_id"].as_str().unwrap().to_string();

    // replay tou istou op_id cez to isté jadro (submit_core je pub;
    // wi59 `dva_submit_rovnakeho_op_id_jeden_marker` je dôkaz, že to ide)
    rest_accounts::submit_core(&shared, &limits(), &owner, &book_id, "plan_create", body, None, &op_id)
        .expect("replay tej istej op_id je idempotentný, nie conflict");

    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_applied_op WHERE op_id = ?1", &[&op_id]),
        1,
        "op_id aplikovaný práve raz (fin_applied_op)"
    );
    let (status, view) = call(&app, Method::GET, &coll, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["count"], json!(1), "pohľad sa replayom nemení: {view}");
    assert_eq!(view["items"][0]["amount"], json!("10.00"));
}

/// **Nečlen:** neverejník nedostane ani 403, ale **404 `book_not_found`**
/// na PUT aj DELETE (kniha pre neho neexistuje, D-36). Kontrola členom na
/// tej istej ceste nesmie vrátiť `book_not_found` — inak by 404 pre
/// cudzinca bola fiktívna.
#[tokio::test]
async fn wi337_neclen_404_book_not_found_na_put_aj_delete() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, acc, _owner, owner_token) =
        book_with_account(&app, &shared, "wi337-outsider", "EUR").await;

    let seed = seed_for("wi337-outsider");
    let (_out_id, out_token) = make_session(&shared, "wi337-outsider", &[&seed]);

    let (s, e) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/plans"),
        Some(&out_token),
        Some(plan_body(P1, &acc, "10.00", "EUR")),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND, "nečlen PUT: {e}");
    assert_eq!(e["code"], json!("book_not_found"), "{e}");

    let (s, e) = call(&app, Method::DELETE, &format!("/m/finance/books/{book_id}/plans/{P1}"), Some(&out_token), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "nečlen DELETE: {e}");
    assert_eq!(e["code"], json!("book_not_found"), "{e}");

    // kontrola: člen (owner) na tej istej ceste `book_not_found` nedostane
    let (s, ok) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/plans"),
        Some(&owner_token),
        Some(plan_body(P1, &acc, "10.00", "EUR")),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "kontrola člena: {ok}");
    assert_ne!(ok["code"], json!("book_not_found"));
}

/// **Matica rolí:** člen bez práva (accountant, member, reader) → **403
/// `not_manager`** na PUT aj DELETE. Riadok matice je
/// `role_allows(role, "plan_create" | "plan_delete")` = owner/manager
/// (WI 59 rez 2) a kód je **ten istý** ako pri WS bráne `plans::gate`
/// (D-37: REST a WS nesmú hlasit rôzne kódy tej istej vety). Poznámka
/// ku karte: matica dáva plány Vlastníkovi/Správcovi — accountant tu
/// právo **nemá** (na rozdiel od transakcií); test merí skutočnú maticu,
/// nie jej domnelú rozšírenú verziu.
#[tokio::test]
async fn wi337_matica_rol_bez_prava_403_not_manager_na_put_aj_delete() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, acc, _owner, owner_token) =
        book_with_account(&app, &shared, "wi337-roles", "EUR").await;
    let coll = format!("/m/finance/books/{book_id}/plans");

    for (username, role) in [
        ("wi337-reader", "reader"),
        ("wi337-acct", "accountant"),
        ("wi337-member", "member"),
    ] {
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

        let (s, e) = call(&app, Method::PUT, &coll, Some(&tok), Some(plan_body(P1, &acc, "10.00", "EUR"))).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{role} PUT: {e}");
        assert_eq!(e["code"], json!("not_manager"), "{role}: {e}");

        let (s, e) = call(&app, Method::DELETE, &format!("{coll}/{P1}"), Some(&tok), None).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{role} DELETE: {e}");
        assert_eq!(e["code"], json!("not_manager"), "{role}: {e}");
    }

    // kontrola: Vlastník na tej istej ceste 403 nedostane (inak by 403
    // pre accountanta bol fiktívny)
    let (s, ok) = call(&app, Method::PUT, &coll, Some(&owner_token), Some(plan_body(P1, &acc, "10.00", "EUR"))).await;
    assert_eq!(s, StatusCode::OK, "owner kontrola: {ok}");
}

/// **WI 176 — spúšťanie zostáva serverom riadené:** klient nesmie mať
/// spôsob, ako vynútiť beh plánu. `plan_create` nepozná kľúč `run_now` a
/// žiadny ekvivalent — `deny_unknown_fields` padne hlasne na **422
/// `unknown_field`** (nie tiché ignorovanie, WI 149/D-64). Zároveň je
/// dokázané, že odmietnutie **nič nevykonalo**: plán nevznikol a
/// `fin_transaction` je prázdna — scheduler má naďalej jediný vstupeň
/// (`POST …/plans/run`, cron operátora).
///
/// Držíme **len status a kód** — text obálky neznámeho kľúča prepisuje
/// cudzia MR 130!209 (z anglickej vety serde na slovenčinu); fixtúra by
/// kolísala s cudzou MR. Kód `unknown_field` sa meniť nemá (rozhodnutie
/// zhodné s WI 336).
#[tokio::test]
async fn wi337_run_now_nepozna_kluc_422_unknown_field_a_beh_sa_nespusti() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, acc, _owner, token) =
        book_with_account(&app, &shared, "wi337-runnow", "EUR").await;

    let mut body = plan_body(P1, &acc, "10.00", "EUR");
    body["run_now"] = json!(true); // klient skúša vynútiť beh plánu

    let (s, e) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/plans"),
        Some(&token),
        Some(body),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "unknown field: {e}");
    assert_eq!(e["code"], json!("unknown_field"), "{e}");
    // D-127: obálka je {code, error} bez interných prefixov navyše
    let mut keys: Vec<String> = e.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, vec!["code", "error"], "obálka D-127: {e}");

    // nič sa nezapísalo a **nič sa nespustilo** — žiadny termín, žiadna
    // transakcia: beh plánu si klient vynútiť nedokáže (WI 176)
    let (status, view) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/plans"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["count"], json!(0), "422 nesmie zanechať plán: {view}");
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_transaction", &[]),
        0,
        "422 s `run_now` nesmie vygenerovať ani jeden termín (WI 176)"
    );
}

/// **Zlý tvar (hodnota):** `amount = "abc"` prejde DTO (typ sedí) a
/// odmietne **doména** — `plans::validate_shape` (`is_canonical_decimal`,
/// tá istá stráž čo `txn_create`), bez menovaného kódu → 422 `rejected`
/// (D-127: operáciu sme pochopili, len tvar hodnoty nepatrí do logu).
/// Validuje doména, nie DTO (D-37: jedna validácia pre WS aj REST).
/// Test zámerne **nepoužíva** neznámy kľúč — ten patrí do teritória
/// `wi337_run_now_...` a MR 130!209.
#[tokio::test]
async fn wi337_zle_telo_amount_nie_kanonicky_text_422_rejected_a_nic_sa_nezapise() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, acc, _owner, token) =
        book_with_account(&app, &shared, "wi337-badbody", "EUR").await;

    let (s, e) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/plans"),
        Some(&token),
        Some(plan_body(P1, &acc, "abc", "EUR")),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "amount=abc: {e}");
    assert_eq!(e["code"], json!("rejected"), "{e}");
    let mut keys: Vec<String> = e.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, vec!["code", "error"], "obálka D-127: {e}");

    // a nič sa nezapísalo — zamietnutie nie tichá operácia
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/plans"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], json!(0), "422 nesmie zanechať stopu v pohľade: {body}");
}

/// **WI 433 — živá cesta odmietne sumu, ktorú doména neprečíta, a kód je
/// generický `rejected`.** `amount` s **30 ciframi** celej časti je nad
/// `Decimal::MAX` (`79228162514264337593543950335`, 96-bitová mantisa) —
/// `finance_dom::rate_from_text` nad ňou vráti `RateParseError::OutOfRange`,
/// teda suma nie je ani spočítateľná, ani uložiteľná. Odmietnutie sedí v
/// `parse_op_in` **len pre `ParseMode::Live`** (WI 162: log aj archív musia
/// prijať všetko, čo živá cesta kedykoľvek prijala — test
/// `finance::tests::wi433_strop_cifer_plati_len_live_a_replay_prija_36_cifernu_sumu`).
///
/// Kód **zostáva 422 `rejected`**, nie 500 a nie nový menovaný kód: veta je
/// tá istá tvarová veta a `REJECT_CODES` pre ňu nemajú položku. Abecedu
/// kódov táto karta nemení — či sa pretečenie stane kódovanou 400, je
/// otvorená otázka u riaditeľa (OTÁZKA 716, `finance_f18d_rest.rs:778-789`).
/// Druhý účel testu je teda obranný: **500 by znamenalo, že uzol sumu pustil
/// do cesty, ktorá na nej zlyhá.**
#[tokio::test]
async fn wi433_plan_create_s_30_cifernou_sumou_422_rejected_a_nie_500() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, acc, _owner, token) =
        book_with_account(&app, &shared, "wi433-digitcap", "EUR").await;

    let suma30 = format!("{}.00", "9".repeat(30));
    assert_eq!(
        suma30.split_once('.').unwrap().0.len(),
        30,
        "premise: 30 cifer celej časti = nad `Decimal::MAX` (29 cifer)"
    );
    // stav logu PRED pokusom — až sem patrí referencia, inak by zápis z
    // odmietnutého PUT-u sám sebe kryl
    let log_pred = q_i64(&shared, "SELECT COUNT(*) FROM records", &[]);

    let (s, e) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/plans"),
        Some(&token),
        Some(plan_body(P1, &acc, &suma30, "EUR")),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "30 cifer: {e}");
    assert_eq!(e["code"], json!("rejected"), "kód musí zostať generický: {e}");
    let mut keys: Vec<String> = e.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, vec!["code", "error"], "obálka D-127: {e}");
    assert_eq!(
        e["error"],
        json!(format!("fin.op: amount '{suma30}' nie je kanonicky desatiny text")),
        "veta je tá istá tvarová veta — WI 433 nepridal nový kód"
    );

    // zamietnutie nie tichá operácia: plán nič neobsahuje a log nenarástol
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/plans"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], json!(0), "422 nesmie zanechať plán: {body}");
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM records", &[]),
        log_pred,
        "živá cesta nesmie do logu zapísať to, čo sama odmietla (WI 433)"
    );
}

/// **Mena plánu vs. mena účtu (D-126):** plán v inej mene než účet padá
/// hlasne na **422 `plan_currency`** — tá istá brána ako pri WS (blocker
/// M2 z !88: transakcia dedí menu účtu, plán nesmie mieriť na iný jazyk
/// peňazí). Menovaný kód dokazuje, že REST dosiahne tú istú bránu čo WS
/// (D-37) a nie druhú sadu pravidiel.
#[tokio::test]
async fn wi337_plan_v_inej_mene_nez_ucet_422_plan_currency() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, acc, _owner, token) =
        book_with_account(&app, &shared, "wi337-currency", "CZK").await;

    let (s, e) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/plans"),
        Some(&token),
        Some(plan_body(P1, &acc, "10.00", "EUR")), // účet je CZK
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "mena EUR vs CZK: {e}");
    assert_eq!(e["code"], json!("plan_currency"), "{e}");

    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/plans"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], json!(0), "422 nesmie zanechať plán: {body}");
}

// --- výskyt po behu scheduleru (akceptačné kritérium karty) -----------------

/// **Druhá polovica akceptačného kritéria karty WI 337:** „… a toho, že
/// `plans/run` po vytvorení vygeneruje výskyt“. Test spája obe polovice
/// vety do jednej vetvy: **REST `PUT`** vytvorí plán a **REST
/// `POST …/plans/run`** ho nechá terminovať.
///
/// # Čo je to „výskyt“ (overené v zdroji, nie domnienka)
/// Plán nemá projekčnú tabuľku — je to fakt logu (`plan_create`, D-100).
/// Termín vzniká **jediným** spôsobom v `plans::run_due`
/// (`crates/node/src/modules/finance/plans.rs:640`), ktorý každý termín
/// pošle `plans::generate_occurrence` (`plans.rs:417`) → `txn_create`
/// tou istou write-cestou čo manuálna transakcia (`submit_core`).
/// Výsledok je teda **riadok v `fin_transaction`**
/// (`accounts::apply_txn_create`, `crates/node/src/modules/finance/accounts.rs:2436`)
/// a marker v `fin_applied_op`. Nie „termín“ v nejakej tabuľke plánov —
/// taká tabuľka neexistuje.
///
/// # Prečo `daily` a horizont 1 deň
/// Routa **neprijíma `reference`** (WI 59, blocker 1 z review #2269) —
/// kotvou je vždy dnešok uzla (`rest_plans.rs:248`). Počet termínov v
/// horizonte sa teda odvíja od kalendára a test nesmie tvrdiť počet,
/// ktorý platí len v niektorý deň v mesiaci: `monthly` s ukotvením
/// `day_of_month` terminuje v horizonte 31 dní **raz aj dvakrát**
/// (30.3. → 31.3. a 30.4., 14.2. → 15.2. a 15.3.). `daily` má termíny
/// po dňoch a `next_occurrences` vracia **ostro za** referenciou
/// (`finance/src/schedule.rs:153`), takže horizont 1 deň oreže
/// `[ref+1, ref+2, …]` na **práve jeden** dátum — a to v každý deň.
/// Vďaka tomu je asercia na konkrétny počet `0 → 1`, nie „niečo pribudlo“.
///
/// # Viazanie výskytu na plán
/// `data` generovaného `txn_create` neobsahuje `plan_id` (pridanie by na
/// živej ceste odmietla `reject_unknown_keys`, `plans.rs:386-391`), takže
/// väzba nie je cudzí kľúč, ale **determinizmus ID**: `tx_id` aj `op_id`
/// termínu sú hash z `(plan_id, dátum)` (`plans::derived_ids`,
/// `plans.rs:337`). Test prečíta dátum z projekcie a tvrdí, že `tx_id`
/// riadku sa rovná `derived_ids(P1, date).1` — iný plán by dal iné ID.
/// Suma, účet a poznámka viažu riadok ďalej (12.50 EUR = 1250 minor,
/// mierka ide z `currency_scale` účtu, D-74/D-75).
///
/// # Známa hranica
/// Obe volania `run` berú kotvu zo systémových hodín uzla, takže test je
/// deterministický **v rámci jedného dňa UTC**. Ak by polnoc UTC padla
/// presne medzi prvé a druhé volanie (okno ~1 s ⇒ šanca ~10⁻⁵), druhý
/// beh uvidí inú kotvu a zlyhá. Je to dôsledok toho, že `reference` nie
/// je vstup živej cesty (WI 59, review #2269) — fixnú kotvu má len
/// interné `plans::run_due`, to ale REST vetvu nedokazuje.
#[tokio::test]
async fn wi337_run_po_put_vytvori_vyskyt_viazany_na_plan() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, acc, _owner, token) =
        book_with_account(&app, &shared, "wi337-run", "EUR").await;
    let coll = format!("/m/finance/books/{book_id}/plans");

    // --- 1) REST PUT: plán je fakt logu, NIE termín -------------------------
    // `daily` nesmie niesť `weekday`/`day_of_month`/`month`
    // (`plans::validate_shape`, `plans.rs:143-151`) — telo je preto bez
    // ukotvenia a inak zhodné s `plan_body`.
    let (s, ack) = call(
        &app,
        Method::PUT,
        &coll,
        Some(&token),
        Some(json!({
            "plan_id": P1,
            "account_id": acc,
            "frequency": "daily",
            "amount": "12.50",
            "currency": "EUR",
            "note": "najom",
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "PUT: {ack}");

    // --- 2) pred behom: žiadny výskyt (WI 176 — PUT scheduler nenabúrava) --
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1",
            &[&book_id.as_str()]
        ),
        0,
        "zápis plánu nesmie sám vytvoriť termín"
    );

    // --- 3) REST spustenie scheduleru ---------------------------------------
    let (s, r) = call(
        &app,
        Method::POST,
        &format!("{coll}/run"),
        Some(&token),
        Some(json!({"horizon_days": 1})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "plans/run: {r}");
    assert_eq!(r["plans"], json!(1), "scheduler vidí plán vytvorený REST PUT: {r}");
    assert_eq!(r["generated"], json!(1), "horizont 1 deň = práve jeden termín: {r}");
    assert_eq!(r["already_applied"], json!(0), "prvý beh nič nemá aplikované: {r}");
    assert_eq!(r["errors"], json!([]), "bez chybových záznamov: {r}");

    // --- 4) konkrétny počet: 0 → 1 ------------------------------------------
    let rows = || {
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1",
            &[&book_id.as_str()],
        )
    };
    assert_eq!(rows(), 1, "po behu pribudol práve jeden výskyt (0 → 1)");

    // --- 5) viazanie na plán, nie len prítomnosť riadku ---------------------
    let (tx_id, account_id, amount, date, note) = {
        let st = shared.lock().unwrap_or_else(|p| p.into_inner());
        st.read_conn()
            .query_row(
                "SELECT tx_id, account_id, amount, date, note FROM fin_transaction \
                 WHERE book_id = ?1",
                rusqlite::params![book_id.as_str()],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                    ))
                },
            )
            .expect("prave jeden riadok projekcie")
    };
    let (op_id, expected_tx) = plans::derived_ids(P1, &date);
    assert_eq!(
        tx_id, expected_tx,
        "tx_id výskytu je hash z (plan_id, dátum) — iný plán by dal iné ID: {date}"
    );
    assert_eq!(account_id, acc, "výskyt meria účtu, ktorému mieril plán");
    assert_eq!(amount, 1250, "12.50 EUR = 1250 minor (mierka z účtu, D-74/D-75)");
    assert_eq!(note, "najom", "poznámka plánu putuje do výskytu");
    assert_eq!(
        date,
        r["until"].as_str().unwrap_or_default(),
        "termín je ostro za kotvou a v horizonte (ref+1): {r}"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_applied_op WHERE op_id = ?1",
            &[&op_id.as_str()]
        ),
        1,
        "derivovaný op_id termínu je aplikovaný práve raz"
    );

    // --- 6) druhý beh nesmie duplikovať (derivovaný op_id + fin_applied_op) -
    let (s, r2) = call(
        &app,
        Method::POST,
        &format!("{coll}/run"),
        Some(&token),
        Some(json!({"horizon_days": 1})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "druhý run: {r2}");
    assert_eq!(r2["generated"], json!(0), "druhý beh nesmie duplikovať výskyt: {r2}");
    assert_eq!(r2["already_applied"], json!(1), "termín je už aplikovaný: {r2}");
    assert_eq!(rows(), 1, "po druhom behu stále práve jeden výskyt");
}

// --- zmluvy (D-69) -----------------------------------------------------------

fn contracts_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/finance")
}

/// Vzor `write_or_compare` z `finance_wi61_budgets_read.rs` / WI 195:
/// fixtúru generuje test z živého handlera (`UPDATE_CONTRACTS=1`), bez
/// neho porovnáva.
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

/// **Zmluva zápisu plánov (D-69):** FE si vendoruje tvar ack úspechu a
/// chybové obálky (HTTP, kód). Všetky štyri fixtúry generuje tento test z
/// živých handlerov — sú to **jediné nové** súbory v `contracts/finance/`;
/// existujúce fixtúry sa týmto testom **nemenia**. Žiadna `unknown_field`
/// fixtúra — text neznámeho kľúča prepisuje cudzia MR 130!209, držíme len
/// status a kód (rozhodnutie zhodné s WI 336).
#[tokio::test]
async fn wi337_zmluva_zapisu_d69_fixtury() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, acc, _owner, owner_token) =
        book_with_account(&app, &shared, "wi337-zmluva", "EUR").await;
    let coll = format!("/m/finance/books/{book_id}/plans");

    // --- úspech: ack PUT ---------------------------------------------------
    let (status, ack) = call(&app, Method::PUT, &coll, Some(&owner_token), Some(plan_body(P1, &acc, "1250.00", "EUR"))).await;
    assert_eq!(status, StatusCode::OK, "{ack}");
    let mut typy = serde_json::Map::new();
    for (k, v) in ack.as_object().unwrap() {
        typy.insert(k.clone(), json!(type_name(v)));
    }
    let fx = json!({
        "meta": "WI 337: ack PUT /m/finance/books/{b}/plans — uloženie plánu opom plan_create (kľúčovaný plan_id, posledný fakt vyhráva); ack je zhodný s ostatnými zápismi (op_id, seq, record_hash)",
        "status": 200,
        "klice": sorted_keys(&ack),
        "typy": typy,
    });
    write_or_compare("plans_write_ack.json", &fx);

    // --- 404: nečlen ---------------------------------------------------------
    let seed = seed_for("wi337-zmluva-neclen");
    let (_out_id, out_token) = make_session(&shared, "wi337-zmluva-neclen", &[&seed]);
    let (status, err) = call(&app, Method::PUT, &coll, Some(&out_token), Some(plan_body(P2, &acc, "1.00", "EUR"))).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{err}");
    write_or_compare("error_plan_book_not_found_write.json", &err);

    // --- 403: člen bez práva --------------------------------------------------
    let seed = seed_for("wi337-zmluva-reader");
    let (_r_id, r_token) = make_session(&shared, "wi337-zmluva-reader", &[&seed]);
    let (s, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&owner_token),
        Some(json!({"account": "wi337-zmluva-reader", "role": "reader"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{resp}");
    let (status, err) = call(&app, Method::PUT, &coll, Some(&r_token), Some(plan_body(P2, &acc, "1.00", "EUR"))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{err}");
    write_or_compare("error_plan_not_manager_write.json", &err);

    // --- 422: menovaný kód brány (mena plánu vs. mena účtu) -------------------
    let (status, err) = call(&app, Method::PUT, &coll, Some(&owner_token), Some(plan_body(P2, &acc, "1.00", "USD"))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    write_or_compare("error_plan_currency_write.json", &err);
}
