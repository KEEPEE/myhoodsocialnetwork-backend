#![cfg(feature = "module-finance")]
//! **WI 286 (F20.4):** fronta schvaľovania výdavkov pre FE — počty v
//! **výpise** a filter „čaká na mňa“.
//!
//! Karta merala dve medzery: (1) položky výpisu nesli len `status`,
//! počty rozhodnutí boli len v detaili → FE by pre N výdavkov poslal
//! N+1 requestov; (2) `?status=pending` vrátil aj výdavky, ktoré som
//! zadávateľ (samoschválenie je zakázané), aj výdavky pod prahom
//! `expense_approval.required_over`, aj tie, kde som už rozhodol —
//! FE teda nevedel zobraziť „čo môžem schváliť ja“.
//!
//! Rozhodnutie karty (ad 2): fronta je **nová hodnota existujúceho
//! parametra** `?status=awaiting_me`, nie nový parameter — a stráž
//! `wi286_stary_status_filter_funguje_dalej` pinuje, že pôvodné hodnoty
//! aj 400 `expense_status` pre neplatnú hodnotu zostávajú v platnosti;
//! chybová správa menuje rozšírenú množinu.
//!
//! Jedna definícia počtov (D-64): `expenses::decision_counts` je jediná
//! SQL dvojica `COUNT(*)` — číta ju brána, aplikácia aj REST (výpis aj
//! detail). `wi286_pocty_sedi_v_zozname_aj_v_detaili` meria, že výpis a
//! detail hovoria **tú istú** číslicu.
//!
//! Konštanty (schema/projection/OP_TYPES) sú tu **dolné medze** — karta
//! WI 286 nepridal migráciu ani bump (`fin_expense`/`fin_expense_approval`
//! existujú od V19); cudzie testy `wi264`/`wi265`/`wi267` pinujú presné
//! hodnoty a nesmieme ich editovať. Ak by tento rez predsa len pridal
//! migračný slot bez bumpu, rebrík `1..=FIN_SCHEMA_VERSION` dostane dieru
//! a ladderová stráž zčervenie.
//!
//! Vydavky, rozhodnutia aj politika vznikajú **reálnou REST write-cestou**
//! (`POST …/expenses`, `POST …/approve`, `PUT …/book-settings` — WI 278),
//! nie priamym SQL — pravidlo karty. Jediné SQL, ktoré test píše, je
//! čítanie ladderu migrácií v strážnom teste.
//!
//! Vzor harnessu: `finance_wi267_expenses_write.rs` — pomôcky sú zámerne
//! identické.
//!
//! **WI 402 (rozhodnutie directora #4775):** tu žijú aj dva testy
//! východiskového počtu schvaľovateľov (`wi402_*`, spodok súboru) — karta
//! mení `DEFAULT_REQUIRED_APPROVERS` z 2 na 1. Nie je to nový harness:
//! schvaľovací obvod (REST `expenses` → `approve` → `book-settings`) už
//! tento súbor má a druhý by bol druhá pravda. Testy, ktoré si politiku
//! **explicitne** nastavia (`wi286_fronta_reaguje_na_politiku`), sa menili
//! **nedotkli**; testy, ktoré predpokladali, že kniha **bez kľúčov** potrebuje
//! dvoch, dostali politiku explicitne (`wi286_zoznam_nesie_pocty_schvalovania`,
//! `wi286_fronta_vynecha_ked_uz_som_rozhodol`, `wi286_pocty_sedi_v_zozname_aj_v_detaili`,
//! `wi286_fronta_vynecha_pod_prahom`) — ich predmetom nie je východiskový
//! stav, ale fronta/počty, a ten predmet sa novým defaultom nesmie stratiť.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::modules::Module;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi267_expenses_write.rs`) -------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi286-test-media")),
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

/// Deterministické semeno z názvu — inak si dvaja užívatelia založia ten
/// istý device kľúč a `attest_device_key` spadne na `DeviceKeyTaken`.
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

/// `(book_id, owner_token, owner_hex)` — Vlastník knihy. `template: empty`:
/// výdavok **nepotrebuje účet** (je to žiadanka; účet až pri schválení).
async fn book(app: &axum::Router, shared: &SharedStore, name: &str) -> (String, String, String) {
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
        token,
        to_hex(&owner_id),
    )
}

/// Pridá člena menom a vráti jeho **token**. `role` v abecede API
/// (`manager | accountant | member | reader`).
async fn add_member(
    app: &axum::Router,
    shared: &SharedStore,
    owner_token: &str,
    book_id: &str,
    username: &str,
    role: &str,
) -> String {
    let seed = seed_for(&format!("member-{book_id}-{username}"));
    let (_id, token) = make_session(shared, username, &[&seed]);
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(owner_token),
        Some(json!({"account": username, "role": role})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "člen {username}: {resp}");
    token
}

/// Telo výdavku tak, ako ho posiela FE: `expense_id` ani `requester_id`
/// **bez** — uzol ich doplní (D-35: ID nesie operácia, nie klient).
fn expense_body(amount_minor: i64, purpose: &str) -> Value {
    json!({
        "amount_minor": amount_minor,
        "currency": "EUR",
        "purpose": purpose,
    })
}

/// Vydavok **reálnou REST write-cestou** (`POST …/expenses` → `submit` →
/// `expense_create`). Vracia `expense_id`.
async fn make_expense(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    amount: i64,
    purpose: &str,
) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/expenses"),
        Some(token),
        Some(expense_body(amount, purpose)),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "vydavok: {resp}");
    assert_eq!(resp["expense"]["status"], "pending", "čerstvý výdavok je pending: {resp}");
    resp["expense_id"].as_str().unwrap().to_string()
}

/// Rozhodnutie **reálnou REST write-cestou** (`POST …/approve`).
async fn approve(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    expense_id: &str,
    body: Value,
) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/expenses/{expense_id}/approve"),
        Some(token),
        Some(body),
    )
    .await
}

/// `GET …/expenses?<query>` — **jeden** request; počty musia byť v položke.
async fn list(app: &axum::Router, token: &str, book_id: &str, query: &str) -> (StatusCode, Value) {
    call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/expenses?{query}"),
        Some(token),
        None,
    )
    .await
}

/// `PUT …/book-settings` — **WI 278 REST cesta** politiky (op/submit),
/// nie priamy SQL do `fin_setting`.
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

/// Vytvorí účet RESTom a vráti jeho `account_id`. Schvaľovanie ho potrebuje
/// len v tom rozhodnutí, ktoré výdavok **dovŕša** (`expense_account_required`)
/// — bez účtu nie je vytvoriteľný pohyb.
async fn make_account(app: &axum::Router, token: &str, book_id: &str, name: &str) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(token),
        Some(json!({"name": name, "type": "checking", "currency": "EUR"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "účet {name}: {body}");
    body["account_id"].as_str().unwrap().to_string()
}

/// `GET …/expenses/{id}` — detail; testuje ním `tx_id` (doklad → pohyb).
async fn detail(app: &axum::Router, token: &str, book_id: &str, expense_id: &str) -> Value {
    let (status, resp) = call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/expenses/{expense_id}"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "detail {expense_id}: {resp}");
    resp
}

/// Položka výpisu podľa `expense_id` — **musí** existovať, inak test
/// zlyhá hlasne (žiadne `unwrap_or`, žiadne tiché vynechanie).
fn item_by_id<'a>(resp: &'a Value, expense_id: &str) -> &'a Value {
    let items = resp["expenses"].as_array().unwrap();
    match items
        .iter()
        .find(|it| it["expense_id"].as_str() == Some(expense_id))
    {
        Some(it) => it,
        None => panic!("položka {expense_id} nie vo výpise: {resp}"),
    }
}

fn ids(resp: &Value) -> Vec<String> {
    resp["expenses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|it| it["expense_id"].as_str().unwrap().to_string())
        .collect()
}

// --- strážne konštanty: **dolné medze**, nie presné piny --------------------
//
// Karta WI 286: žiadna migrácia, žiadny bump. Namerané hodnoty na
// `origin/main` pred rezom: FIN_SCHEMA_VERSION 20, FIN_PROJECTION_VERSION
// 15, OP_TYPES 47. Test ich pinuje ako **dolnú medzu** (pred/po rovnaké;
// cudzie piny v `wi264`/`wi265`/`wi267` sa nedotýkajú) a ladderová stráž
// v strážnom teste dole chytí akýkoľvek podvod (slot navyše, diera,
// bump bez migrácie).

const _: () = assert!(
    finance::FIN_SCHEMA_VERSION >= 20,
    "WI 286 nesmie znížiť FIN_SCHEMA_VERSION; nameraná hodnota na main je 20"
);
const _: () = assert!(
    finance::FIN_PROJECTION_VERSION >= 15,
    "WI 286 nesmie znížiť FIN_PROJECTION_VERSION; nameraná hodnota na main je 15"
);

// --- testy (mená verbatim z karty) ------------------------------------------

/// Karta: „the LIST item reports approved=1, required=2, remaining=1
/// (no second request)“. Jeden `GET …/expenses` — počty sú **v položke
/// výpisu**, FE nemusel volať detail.
#[tokio::test]
async fn wi286_zoznam_nesie_pocty_schvalovania() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, _) = book(&app, &shared, "wi286-pocty").await;
    let mgr = add_member(&app, &shared, &owner, &book_id, "wi286-pocty-mgr", "manager").await;

    // **WI 402:** počet schvaľovateľov si test nastaví **explicitne**. Pred
    // WI 402 tu stačilo nič nenastaviť a default bol 2; východiskový default
    // je dnes 1 a to merí `wi402_kniha_bez_politiky_*`. Predmet tohto testu
    // sú počty v položke výpisu, nie východiskový stav — ten sa novým
    // defaultom nesmie stratiť.
    let (status, resp) =
        put_setting(&app, &owner, &book_id, "expense_approval.required_approvers", "2").await;
    assert_eq!(status, StatusCode::OK, "required_approvers=2: {resp}");

    let id = make_expense(&app, &owner, &book_id, 2_500, "servis kotle").await;
    let (status, resp) = approve(&app, &mgr, &book_id, &id, json!({"decision": "approved"})).await;
    assert_eq!(status, StatusCode::OK, "prvé schválenie (required=2): {resp}");

    // **Jeden request** — výpis, nie detail.
    let (status, resp) = list(&app, &owner, &book_id, "").await;
    assert_eq!(status, StatusCode::OK, "zoznam: {resp}");
    assert_eq!(resp["count"].as_i64().unwrap(), 1, "jeden vydavok: {resp}");
    let it = item_by_id(&resp, &id);
    assert_eq!(it["approved_count"].as_i64().unwrap(), 1, "approved=1: {it}");
    assert_eq!(it["rejected_count"].as_i64().unwrap(), 0, "rejected=0: {it}");
    assert_eq!(it["required_approvers"].as_i64().unwrap(), 2, "required=2 (nastavená politika): {it}");
    assert_eq!(it["approvals_remaining"].as_i64().unwrap(), 1, "remaining=1: {it}");
    assert!(it["caller_is_requester"].as_bool().unwrap(), "volajúci je zadávateľ: {it}");

    // **Aditívne:** existujúce polia a tvary sa nemenia (karta: „Keep
    // existing field names and shapes intact“).
    assert_eq!(it["status"].as_str().unwrap(), "pending", "status cache: {it}");
    assert_eq!(it["amount_minor"].as_str().unwrap(), "2500", "D-68: peniaze reťazec: {it}");
    assert_eq!(it["expense_id"].as_str().unwrap(), id.as_str(), "id: {it}");
    // Verzia 2: `expense_approve` je operácia nad výdavkom, bump ju
    // zdokumentoval (WI 267) — počty sa menia, verzia s nimi.
    assert_eq!(it["version"].as_i64().unwrap(), 2, "verzia po schválení: {it}");

    // Schvaľovateľ (nie zadávateľ) vidí tie isté počty, len
    // `caller_is_requester` je pre neho false — pole je vzťah k volajúcemu.
    let (status, resp) = list(&app, &mgr, &book_id, "").await;
    assert_eq!(status, StatusCode::OK, "zoznam schvaľovateľa: {resp}");
    let it = item_by_id(&resp, &id);
    assert_eq!(it["approved_count"].as_i64().unwrap(), 1, "approved=1: {it}");
    assert_eq!(it["approvals_remaining"].as_i64().unwrap(), 1, "remaining=1: {it}");
    assert!(!it["caller_is_requester"].as_bool().unwrap(), "schvaľovateľ nie je zadávateľ: {it}");
}

/// Karta: „the requester does not see their own expense in the waiting
/// for me selection.“ Samoschválenie je zakázaný skutok (403
/// `expense_self_approval_forbidden`), preto si vlastný výdavok nemôže
/// ukazovať vo vlastnej fronte — ani keby si ho chcel schváliť sám.
#[tokio::test]
async fn wi286_fronta_vynecha_vlastny_vydavok() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, _) = book(&app, &shared, "wi286-vlastny").await;
    let mgr = add_member(&app, &shared, &owner, &book_id, "wi286-vlastny-mgr", "manager").await;

    let id = make_expense(&app, &owner, &book_id, 2_500, "dovoz").await;

    // Fronta očami zadávateľa: prázdna.
    let (status, resp) = list(&app, &owner, &book_id, "status=awaiting_me").await;
    assert_eq!(status, StatusCode::OK, "fronta zadávateľa: {resp}");
    assert_eq!(resp["count"].as_i64().unwrap(), 0, "vlastný výdavok nie je v mojej fronte: {resp}");
    assert!(ids(&resp).is_empty(), "prázdna fronta: {resp}");

    // Fronta očami schvaľovateľa: tam je — filter nezmizol, len vylúčil
    // zadávateľa.
    let (status, resp) = list(&app, &mgr, &book_id, "status=awaiting_me").await;
    assert_eq!(status, StatusCode::OK, "fronta schvaľovateľa: {resp}");
    assert_eq!(ids(&resp), vec![id.clone()], "výdavok čaká na schvaľovateľa: {resp}");
}

/// Karta: „an expense at/below `required_over` needs no approval and is
/// not in the queue.“ Prah je **strictly greater** — výdavok presne na
/// prahu nie je nad ním, a `required_approvers_for` pre neho vráti 1,
/// nie dvoch nadštandardných schvaľovateľov. Fronta eskalácie ho
/// neukazuje; položka to hlásne číselne rozlišuje (`required_approvers`
/// 1 vs 2).
#[tokio::test]
async fn wi286_fronta_vynecha_pod_prahom() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, _) = book(&app, &shared, "wi286-prah").await;
    let mgr = add_member(&app, &shared, &owner, &book_id, "wi286-prah-mgr", "manager").await;

    // Politika **WI 278 REST cestou** (`PUT …/book-settings`), nie SQL.
    let (status, resp) = put_setting(
        &app,
        &owner,
        &book_id,
        "expense_approval.required_over",
        "100000",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "nastavenie prahu: {resp}");
    // **WI 402:** aj počet schvaľovateľov je tu explicitný 2. Eskalácia
    // „nad prahom dvaja, pod prahom jeden“ je predmet testu a pri
    // východiskovom počte 1 by eskalácia nemala čo eskalovať — prah sám
    // o počte nerozhoduje, rozhoduje ním nastavený `required_approvers`.
    let (status, resp) =
        put_setting(&app, &owner, &book_id, "expense_approval.required_approvers", "2").await;
    assert_eq!(status, StatusCode::OK, "required_approvers=2: {resp}");

    let at = make_expense(&app, &owner, &book_id, 100_000, "presne na prahu").await;
    let below = make_expense(&app, &owner, &book_id, 50_000, "pod prahom").await;
    let above = make_expense(&app, &owner, &book_id, 100_001, "nad prahom").await;

    // Fronta: jedine ten nad prahom.
    let (status, resp) = list(&app, &mgr, &book_id, "status=awaiting_me").await;
    assert_eq!(status, StatusCode::OK, "fronta: {resp}");
    assert_eq!(ids(&resp), vec![above.clone()], "fronta pozná len sumy **nad** prahom: {resp}");

    // Počty v bežnom výpise číselne rozlišujú, čo prah znamena:
    // pod/at prahom → required=1, nad → required=2 (nastavený počet).
    let (status, resp) = list(&app, &mgr, &book_id, "").await;
    assert_eq!(status, StatusCode::OK, "zoznam: {resp}");
    assert_eq!(item_by_id(&resp, &at)["required_approvers"].as_i64().unwrap(), 1, "at prah: {resp}");
    assert_eq!(item_by_id(&resp, &below)["required_approvers"].as_i64().unwrap(), 1, "pod prahom: {resp}");
    assert_eq!(item_by_id(&resp, &above)["required_approvers"].as_i64().unwrap(), 2, "nad prahom: {resp}");
}

/// Karta: „after I approved once, it leaves my queue.“ Rozhodnutie je
/// **append-only** (WI 267: jedno rozhodnutie per schvaľovateľ, PK
/// `(book_id, expense_id, approver_id)`), takže kto rozhodol, v mojej
/// fronte nemá čo hľadať — pre druhého schvaľovateľa ale výdavok
/// zostáva.
#[tokio::test]
async fn wi286_fronta_vynecha_ked_uz_som_rozhodol() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, _) = book(&app, &shared, "wi286-rozhodol").await;
    let m1 = add_member(&app, &shared, &owner, &book_id, "wi286-rozh-m1", "manager").await;
    let m2 = add_member(&app, &shared, &owner, &book_id, "wi286-rozh-m2", "manager").await;

    // **WI 402:** explicitné 2 — test meria, že kto už rozhodol, zmizne z
    // jeho fronty a **pre druhého schvaľovateľa zostane**. Pri východiskovom
    // počte 1 by druhý schvaľovateľ neexistoval a tvrdenie by sa vyprázdnilo.
    let (status, resp) =
        put_setting(&app, &owner, &book_id, "expense_approval.required_approvers", "2").await;
    assert_eq!(status, StatusCode::OK, "required_approvers=2: {resp}");

    let id = make_expense(&app, &owner, &book_id, 2_500, "revízia").await;
    let (status, resp) = approve(&app, &m1, &book_id, &id, json!({"decision": "approved"})).await;
    assert_eq!(status, StatusCode::OK, "rozhodnutie m1 (required=2 → still pending): {resp}");

    // m1 už rozhodol → vo fronte nie je (ani keby chcel zmeniť názor —
    // append-only).
    let (status, resp) = list(&app, &m1, &book_id, "status=awaiting_me").await;
    assert_eq!(status, StatusCode::OK, "fronta m1: {resp}");
    assert_eq!(resp["count"].as_i64().unwrap(), 0, "kto rozhodol, nie je vo fronte: {resp}");

    // m2 nerozhodol → pre neho tam je.
    let (status, resp) = list(&app, &m2, &book_id, "status=awaiting_me").await;
    assert_eq!(status, StatusCode::OK, "fronta m2: {resp}");
    assert_eq!(ids(&resp), vec![id.clone()], "druhý schvaľovateľ vidí výdavok: {resp}");

    // Zamietnutie je rozhodnutie tiež — po ňom likewise zmizne z mojej
    // fronty (a one-rejection-wins uzavrie celý výdavok, takže nie je
    // vo fronte ani pre m2).
    let id2 = make_expense(&app, &owner, &book_id, 3_000, "likvidácia").await;
    let (status, resp) = approve(&app, &m1, &book_id, &id2, json!({"decision": "rejected", "reason": "účet sedí inak"})).await;
    assert_eq!(status, StatusCode::OK, "zamietnutie m1: {resp}");
    let (status, resp) = list(&app, &m1, &book_id, "status=awaiting_me").await;
    assert_eq!(status, StatusCode::OK, "fronta m1 po zamietnutí: {resp}");
    assert_eq!(resp["count"].as_i64().unwrap(), 0, "zamietnuté nie je v mojej fronte: {resp}");
    let (status, resp) = list(&app, &m2, &book_id, "status=awaiting_me").await;
    assert_eq!(status, StatusCode::OK, "fronta m2 po zamietnutí: {resp}");
    assert_eq!(ids(&resp), vec![id.clone()], "m2 čaká na prvom; zamietnutý druhý je koncový: {resp}");
}

/// Karta: „set `expense_approval.required_approvers=3` via the WI 278
/// op/REST path and the queue/remaining counts move accordingly.“
/// Politika sa číta **tou istou čítačkou** ako brána (`policy_raw`),
/// preto sa fronta aj počty hýbu s ňou — nie s odhadom REST vrstvy.
#[tokio::test]
async fn wi286_fronta_reaguje_na_politiku() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, _) = book(&app, &shared, "wi286-politika").await;
    let m1 = add_member(&app, &shared, &owner, &book_id, "wi286-pol-m1", "manager").await;
    let m2 = add_member(&app, &shared, &owner, &book_id, "wi286-pol-m2", "manager").await;

    // WI 278 REST cesta: required_approvers=3.
    let (status, resp) = put_setting(
        &app,
        &owner,
        &book_id,
        "expense_approval.required_approvers",
        "3",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "required_approvers=3: {resp}");

    let id = make_expense(&app, &owner, &book_id, 2_500, "strecha").await;

    // Počty sedeli s novou politikou hneď: required=3, remaining=3.
    let (status, resp) = list(&app, &m2, &book_id, "").await;
    assert_eq!(status, StatusCode::OK, "zoznam: {resp}");
    let it = item_by_id(&resp, &id);
    assert_eq!(it["required_approvers"].as_i64().unwrap(), 3, "required=3 po politike: {it}");
    assert_eq!(it["approvals_remaining"].as_i64().unwrap(), 3, "remaining=3: {it}");

    // Jedno schválenie → remaining klesne na 2, fronta pre m2 trvá.
    let (status, resp) = approve(&app, &m1, &book_id, &id, json!({"decision": "approved"})).await;
    assert_eq!(status, StatusCode::OK, "schválenie m1: {resp}");
    let (status, resp) = list(&app, &m2, &book_id, "").await;
    assert_eq!(status, StatusCode::OK, "zoznam po schválení: {resp}");
    let it = item_by_id(&resp, &id);
    assert_eq!(it["approved_count"].as_i64().unwrap(), 1, "approved=1: {it}");
    assert_eq!(it["approvals_remaining"].as_i64().unwrap(), 2, "remaining=2 po politike 3: {it}");
    let (status, resp) = list(&app, &m2, &book_id, "status=awaiting_me").await;
    assert_eq!(status, StatusCode::OK, "fronta m2: {resp}");
    assert_eq!(ids(&resp), vec![id.clone()], "pri required=3 výdavok čaká ďalej: {resp}");

    // Druhý prah — `required_over` — hýbe frontou tiež: 10 000 > 2 500,
    // výdavok je pod prahom eskalácie a z fronty **odíde**.
    let (status, resp) = put_setting(&app, &owner, &book_id, "expense_approval.required_over", "10000").await;
    assert_eq!(status, StatusCode::OK, "required_over=10000: {resp}");
    let (status, resp) = list(&app, &m2, &book_id, "status=awaiting_me").await;
    assert_eq!(status, StatusCode::OK, "fronta po prahu: {resp}");
    assert_eq!(resp["count"].as_i64().unwrap(), 0, "pod prahom eskalácie nie je vo fronte: {resp}");
}

/// Proti D-64: **rovnaké čísla** vo výpise aj v detaili — jediný čítač
/// (`expenses::decision_counts` + `required_approvers_for` +
/// `derive_status_from_counts`). Dva čítače by sa raz rozšli a FE by
/// súbojoval s dvoma pravdami.
#[tokio::test]
async fn wi286_pocty_sedi_v_zozname_aj_v_detaili() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, _) = book(&app, &shared, "wi286-stejne").await;
    let m1 = add_member(&app, &shared, &owner, &book_id, "wi286-stejne-m1", "manager").await;

    // **WI 402:** explicitné 2 — test meria **zhodu** počtov vo výpise
    // a v detaili (jeden čítač, D-64), nie východiskový počet.
    let (status, resp) =
        put_setting(&app, &owner, &book_id, "expense_approval.required_approvers", "2").await;
    assert_eq!(status, StatusCode::OK, "required_approvers=2: {resp}");

    let id = make_expense(&app, &owner, &book_id, 2_500, "kotol").await;
    let (status, resp) = approve(&app, &m1, &book_id, &id, json!({"decision": "approved"})).await;
    assert_eq!(status, StatusCode::OK, "schválenie: {resp}");

    let (status, lresp) = list(&app, &owner, &book_id, "").await;
    assert_eq!(status, StatusCode::OK, "zoznam: {lresp}");
    let (status, dresp) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/expenses/{id}"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "detail: {dresp}");

    let it = item_by_id(&lresp, &id);
    for field in [
        "approved_count",
        "rejected_count",
        "required_approvers",
        "approvals_remaining",
        "caller_is_requester",
    ] {
        assert_eq!(
            it[field], dresp[field],
            "{field}: výpis hovorí {}, detail {} — druhá pravda (D-64): {lresp} vs {dresp}",
            it[field], dresp[field]
        );
    }
    // Skutočná hodnota, nie len zhoda dvoch klamstrov.
    assert_eq!(it["approved_count"].as_i64().unwrap(), 1, "approved=1: {it}");
    assert_eq!(it["approvals_remaining"].as_i64().unwrap(), 1, "remaining=1: {it}");
    // Detail si zachováva aj pole `approvals` (rozhodnutia) — WI 286 je
    // aditívne, neuberá existujúce.
    assert_eq!(dresp["approvals"].as_array().unwrap().len(), 1, "rozhodnutia v detaili: {dresp}");
}

/// Fail-closed (D-64): nečlen číta → 404 `book_not_found`; nečlen píše →
/// **totožné** 404 `book_not_found`. Nová hodnota `awaiting_me` nesmie
/// existenciu cudzej knihy prezradiť ani potvrdiť — nikdy ≥400/422 pre
/// členstvo.
#[tokio::test]
async fn wi286_neclen_404_read_404_write_fail_closed() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _owner, _) = book(&app, &shared, "wi286-neclen").await;
    let seed = seed_for("wi286-neclen-outsider");
    let (_outsider_id, out) = make_session(&shared, "wi286-neclen-outsider", &[&seed]);

    let (rs, rj) = list(&app, &out, &book_id, "").await;
    let (qs, qj) = list(&app, &out, &book_id, "status=awaiting_me").await;
    let (ws, wj) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/expenses"),
        Some(&out),
        Some(expense_body(2_500, "cudzia kniha")),
    )
    .await;

    assert_eq!(rs, StatusCode::NOT_FOUND, "nečlen číta → 404: {rj}");
    assert_eq!(rj["code"], "book_not_found", "kód čítania: {rj}");
    assert_eq!(qs, StatusCode::NOT_FOUND, "nečlen číta frontu → 404: {qj}");
    assert_eq!(qj["code"], "book_not_found", "fronta neprezradí existenciu: {qj}");
    assert_eq!(ws, StatusCode::NOT_FOUND, "nečlen píše → 404: {wj}");
    assert_eq!(wj["code"], "book_not_found", "kód zápisu: {wj}");
    assert_eq!(rs, qs, "čítanie aj fronta rovnako: {rs} vs {qs}");
    assert_eq!(rs, ws, "read aj write rovnako: {rs} vs {ws}");
    assert_eq!(rj["code"], wj["code"], "totožné odmietnutie (D-64): {rj} vs {wj}");
}

/// Abeceda rolí (D-126): člen bez manažérskej role **číta frontu**
/// (čítanie zostáva `require_member`, nie manager-only — karta), ale
/// neschvaľuje: 403 `not_manager`.
#[tokio::test]
async fn wi286_clen_bez_role_403_not_manager() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, _) = book(&app, &shared, "wi286-role").await;
    let reader = add_member(&app, &shared, &owner, &book_id, "wi286-role-reader", "reader").await;
    let id = make_expense(&app, &owner, &book_id, 2_500, "stavba").await;

    // Čitateľ **číta** frontu — 200, nie 403: filter je čítanie.
    let (status, resp) = list(&app, &reader, &book_id, "status=awaiting_me").await;
    assert_eq!(status, StatusCode::OK, "čitateľ číta frontu: {resp}");
    assert_eq!(ids(&resp), vec![id.clone()], "fronta je čítanie pre hocjakého člena: {resp}");

    // …ale neschvaľuje — 403 menovite `not_manager`.
    let (status, resp) = approve(&app, &reader, &book_id, &id, json!({"decision": "approved"})).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "čitateľ neschvaľuje: {resp}");
    assert_eq!(resp["code"], "not_manager", "rolová abeceda (D-126): {resp}");
}

/// Karta: „žiadna migrácia, žiadny bump“ — `fin_expense` a
/// `fin_expense_approval` existujú od V19. Konštanty sú **dolné medze**
/// (compile-time stráže vyššie); rebrík migrácií je súvislý
/// `1..=FIN_SCHEMA_VERSION` bez novej diery aj po tomto reze a
/// migračný slot nad 20 v ňom nie je. `const MIGRATION_V` v zmenených
/// súboroch nepribudol (merané v diffu rezu, hlásené na karte).
#[tokio::test]
async fn wi286_ziadna_nova_migracia_a_ziadny_bump() {
    // Konštanty strážia **compile-time** `const _: () = assert!(…)` bloky
    // vyššie — runtime `assert!` na konštante by bol mŕtvy kód, nie test.
    // Tu meriame to, čo sa kompilátorom zistiť nedá: rebrík a dĺžku OP_TYPES.

    // Rebrík súvislý `1..=FIN_SCHEMA_VERSION`, žiadny slot navyše, žiadna
    // diera: presne tá stráž, ktorú porušuje nová migrácia bez bumpu aj
    // bump bez migrácie.
    let versions: Vec<i64> = finance::FINANCE.migrations().iter().map(|m| m.version).collect();
    let expected: Vec<i64> = (1..=finance::FIN_SCHEMA_VERSION).collect();
    assert_eq!(versions, expected, "rebrík migrácií je súvislý 1..=FIN_SCHEMA_VERSION");
    // **WI 338 (F20.7 G2a, písomné OK M2 #4201):** medza 20 → 21.
    // **WI 349 (F18k rez 1):** medza 21 → 22.
    // **WI 350 (F18l rez 1, písomné OK M2 #4840):** medza 22 → 23.
    // **WI 469 (agregáty dokazujú, písomné OK riaditeľa #5456):** medza
    // 23 → 24. **WI 351 (uložené filtre, písomné OK riaditeľa #5690):**
    // medza 24 → 25 — nová tabuľa `fin_saved_filter` **mimo logu
    // operácií** (filter nie je finančný fakt, `FIN_PROJECTION_VERSION`
    // preto nerastie). **WI 372 (časť a, písomné OK riaditeľa #5772):**
    // medza 25 → 26 — aditívne stĺpce `fin_payee` (údaje protistrany) a
    // `fin_invoice` (`delivery_date` + 8 snímkových); na rozdiel od WI 351
    // idú obe tabule do feedu súčtu, preto `FIN_PROJECTION_VERSION`
    // **rastie 18 → 19**. WI 286 si trvá na tom, že **sám** migračný slot
    // nepridal — a to platí bez zmeny: rebrík je súvislý a každý slot
    // navyše sa v ňom musí priznať.
    // Nechávať tu 20 by znamenalo, že WI 286 zakazuje
    // budúcim kartam migrovať vôbec — a to jeho tvrdenie nie je
    // (WI 276 dvhol 19 → 20 a flipol rovnakú medzu v
    // `finance_wi267_expenses_write.rs`, WI 338 flipol 20 → 21 tu).
    // **WI 569 (učiace sa rules, AC director-a #7135):** medza 30 → 31 —
    // nová tabuľa `fin_rule` (BE úložisko + API, prísna lane).
    assert!(
        versions.iter().all(|v| *v <= 31),
        "WI 286 nepridal migračný slot nad 20; slot 21 pridáva WI 338 \
         (fin_reminder_log, OK M2 #4201), slot 22 pridáva WI 349 (fin_asset, \
         rozhodnutie #4581), slot 23 pridáva WI 350 (fin_stock/fin_trade/ \
         fin_price, písomné OK M2 #4840), slot 24 pridáva WI 469 (kryce \
         indexy fin_tx_cover/fin_tx_cat s tx_id, indexová migrácia, písomné \
         OK riaditeľa #5456), slot 25 pridáva WI 351 (fin_saved_filter, \
         písomné OK riaditeľa #5690), slot 26 pridáva WI 372 (danyove udaje \
         stran — fin_payee a fin_invoice, písomné OK riaditeľa #5772) a slot \
         27 pridáva WI 532 (fin_expense_attachment — bloček k výdavku, \
         písomné OK riaditeľa #6414) a slot 28 pridáva WI 536 \
         (fin_expense_reminder_log — upomienky schvaľovania, písomné OK \
         riaditeľa #6507) a slot 29 pridáva WI 539 (fin_member.valid_until \
         — časovo obmedzený prístup Účtovníka, písomné OK riaditeľa \
         #6508) a slot 30 pridáva WI 389 MR1 (fin_book_rate_history — \
         per-knihové kurzy z MMEX, písomné OK riaditeľa #6783) a slot 31 pridáva \
         WI 569 (fin_rule — učiace sa rules rozpoznania príjemcu/kategórie, \
         AC director-a #7135): {versions:?}"
    );
    assert_eq!(
        versions.iter().filter(|v| **v > 20).count(),
        11,
        "nad 20 je desať migračných slotov (21 WI 338, 22 WI 349, 23 WI 350, \
         24 WI 469 — indexová migrácia, nie nový stĺpec ani tabuľa; 25 WI 351 \
         — nová tabuľa mimo logu operácií, OK riaditeľa #5690; 26 WI 372 — \
         aditívne stĺpce dvoch existujúcich tabúľ, OK riaditeľa #5772; 27 WI \
         532 — nová tabuľa `fin_expense_attachment` S opami v logu, OK \
         riaditeľa #6414; 28 WI 536 — nová tabuľa `fin_expense_reminder_log` \
         MIMO logu operácií, OK riaditeľa #6507; 29 WI 539 — stĺpec `valid_until` \
         na existujúcej tabuľke `fin_member`, OK riaditeľa #6508; 30 WI 389 \
         MR1 — nová tabuľa `fin_book_rate_history` S opom v logu \
         (`book_rate_upsert`), per-knihové kurzy z MMEX, OK riaditeľa \
         #6783; 31 WI 569 — nová tabuľa `fin_rule` S opami v logu (\
         `rule_create`/`rule_update`/`rule_delete`), AC director-a #7135 — \
         výhrada WI 286 ostáva meraná"
    );

    // Tretia konštanta: dĺžka `OP_TYPES` — WI 286 nepridal operáciu,
    // len REST čítanie. Dolná medza = nameraných 47 na main. Pole je
    // súkromné, meriame ho cez chybovú správu `parse_op` (jediný zdroj).
    let err = finance::parse_op(
        r#"{"op_id":"11111111-1111-4111-8111-111111111111","type":"__wi286_neznamy__","book_id":"11111111-1111-4111-8111-111111111111","ts":1,"by":"aa","data":{}}"#,
    )
    .map(|_| String::new())
    .unwrap_err()
    .reason;
    let listed = err
        .split_once(" (len ")
        .map(|x| x.1)
        .unwrap_or_else(|| panic!("správa má zoznam typov: {err}"));
    let listed = listed.strip_suffix(')').unwrap_or(listed);
    let types: Vec<&str> = listed.split(", ").collect();
    assert!(
        types.len() >= 47,
        "OP_TYPES nesmie byť kratšia ako 47 (WI 286 nepridal operáciu): {}",
        types.len()
    );
    for t in ["expense_create", "expense_update", "expense_approve", "book_setting_set"] {
        assert!(types.contains(&t), "{t} musí byť v OP_TYPES");
    }
}

/// Kontrakt pôvodného filtra sa nesmie pokaziť: `?status=pending` funguje
/// ďalej, neplatná hodnota je stále 400 `expense_status` a správa menuje
/// povolenú množinu — teraz vrátane novej hodnoty.
#[tokio::test]
async fn wi286_stary_status_filter_funguje_dalej() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, _) = book(&app, &shared, "wi286-kontrakt").await;
    let id = make_expense(&app, &owner, &book_id, 2_500, "origin").await;

    // Pôvodné hodnoty fungujú ako predtým.
    let (status, resp) = list(&app, &owner, &book_id, "status=pending").await;
    assert_eq!(status, StatusCode::OK, "pending: {resp}");
    assert_eq!(ids(&resp), vec![id.clone()], "pending vráti čakajúci výdavok: {resp}");
    let (status, resp) = list(&app, &owner, &book_id, "status=approved").await;
    assert_eq!(status, StatusCode::OK, "approved: {resp}");
    assert_eq!(resp["count"].as_i64().unwrap(), 0, "approved: nič: {resp}");
    let (status, resp) = list(&app, &owner, &book_id, "status=cancelled").await;
    assert_eq!(status, StatusCode::OK, "cancelled: {resp}");
    let (status, resp) = list(&app, &owner, &book_id, "status=rejected").await;
    assert_eq!(status, StatusCode::OK, "rejected: {resp}");

    // Nová hodnota je platná.
    let (status, resp) = list(&app, &owner, &book_id, "status=awaiting_me").await;
    assert_eq!(status, StatusCode::OK, "awaiting_me je platná hodnota: {resp}");

    // Neplatná hodnota: stále 400, stále kód `expense_status`, správa
    // menuje množinu vrátane novej hodnoty.
    let (status, resp) = list(&app, &owner, &book_id, "status=cekal").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "neplatná hodnota → 400: {resp}");
    assert_eq!(resp["code"], "expense_status", "kód sa nemení: {resp}");
    // Coded obálka je `{"error": ..., "code": ...}` (F14a) — textová
    // časť je pod kľúčom `error`.
    let msg = resp["error"].as_str().unwrap();
    for allowed in ["'pending'", "'approved'", "'rejected'", "'cancelled'", "'awaiting_me'"] {
        assert!(msg.contains(allowed), "správa musí menovať {allowed}: {msg}");
    }

    // Keyset dvojica: jedna hranica je stále 400 `keyset_incomplete`.
    let (status, resp) = list(&app, &owner, &book_id, "after_created_at=1").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "jedna hranica → 400: {resp}");
    assert_eq!(resp["code"], "keyset_incomplete", "keyset kontrakt: {resp}");
}

// --- WI 402: východiskový počet schvaľovateľov je 1 (rozhodnutie #4775) -----
//
// Karta mení **východiskový stav** knihy: `DEFAULT_REQUIRED_APPROVERS` 2 → 1.
// Dôvod je merateľný, nie názor: kniha vlastník + jeden zamestnanec nemá
// druhého schvaľovateľa (samoschválenie je zakázaný skutok), takže pri 2 sa
// v nej nikdy nič neschváli. Tieto dva testy žiada karta a žijú tu, lebo
// tento súbor už má harness celého schvaľovacieho obvodu (REST `expenses`,
// `approve`, `book-settings`) — druhý harness by bol druhá pravda.
//
// Test (a) zámerne **nenastavuje žiadny kľúč politiky** — meria presne ten
// stav, ktorý M2 nameral na jobe 27495 (main `612e801`): výdavok 12,50
// schválený vlastníkovým zamestnancom zostal `Pending`.
// Test (b) meria, že sa tým **nesmazal** eskalačný rebrík: kniha, ktorá si
// prah aj počet nastaví, ich stále rešpektuje a hranica je `>` nie `>=`
// (stráž `wi264_hranicna_suma_limitu_nezmeni_pocet_schvalovatelov_o_1`).

/// **(a) Východiskový stav bez nastavenia:** kniha **bez** kľúčov
/// `expense_approval.*` (v teste sa **nikde** nevolá `put_setting`),
/// vlastník + jeden zamestnanec. Tvrdenia:
/// 1. výpčet hlásí `required_approvers = 1` a `approvals_remaining = 1`
///    pred akýmkoľvek verdiktom — to je ten východiskový počet, nie hádanie
///    testu;
/// 2. **jedno** schválenie zamestnancom výdavok **dovŕši**: status je
///    `approved`, nie `pending`;
/// 3. dovŕšujúce schválenie **bez** `account_id` je odmietnuté
///    `expense_account_required` (400) — brána platí aj pri defaulte 1,
///    a práve preto je prvé schválenie dovŕšujúce;
/// 4. schválenie s `account_id` vytvorí pohyb: detail nesie `tx_id`
///    (pointer na `fin_transaction`).
#[tokio::test]
async fn wi402_kniha_bez_politiky_dovrsi_jedno_schvalenie_a_vytvori_pohyb() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, _) = book(&app, &shared, "wi402-default").await;
    let zamestnanec =
        add_member(&app, &shared, &owner, &book_id, "wi402-default-zam", "manager").await;
    let account = make_account(&app, &owner, &book_id, "Pokladna").await;

    // 12,50 v minor units — presne suma, ktorú meral M2 na jobe 27495.
    let id = make_expense(&app, &owner, &book_id, 1_250, "servis kotla").await;

    // (1) Východiskový počet **bez nastavenia** — čítaný z výpisu, nie
    // z konštanty v teste: required=1, remaining=1.
    let (status, resp) = list(&app, &zamestnanec, &book_id, "").await;
    assert_eq!(status, StatusCode::OK, "zoznam: {resp}");
    let it = item_by_id(&resp, &id);
    assert_eq!(
        it["required_approvers"].as_i64().unwrap(),
        1,
        "kniha bez kľúčov politiky má východiskový počet 1 (WI 402): {it}"
    );
    assert_eq!(
        it["approvals_remaining"].as_i64().unwrap(),
        1,
        "chýba jeden hlas, nie dva: {it}"
    );
    assert_eq!(
        ids(&list(&app, &zamestnanec, &book_id, "status=awaiting_me").await.1),
        vec![id.clone()],
        "výdavok čaká na zamestnanca: {resp}"
    );

    // (3) Prvé schválenie **už dovŕša**, preto vyžaduje účet — brána
    // `expense_account_required` platí aj pri východiskovom počte 1.
    let (status, resp) =
        approve(&app, &zamestnanec, &book_id, &id, json!({"decision": "approved"})).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "dovŕšujúce schválenie bez účtu je 400 (default 1 ⇒ prvé schválenie dovŕša): {resp}"
    );
    assert_eq!(resp["code"], "expense_account_required", "hlasný kód: {resp}");

    // (2) To isté schválenie s účtom výdavok **dovŕši** — nie je `pending`.
    let (status, resp) = approve(
        &app,
        &zamestnanec,
        &book_id,
        &id,
        json!({"decision": "approved", "account_id": account}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "jediné schválenie musí prejsť: {resp}");
    assert_eq!(
        resp["expense"]["status"], "approved",
        "vlastník + jeden zamestnanec: jedno schválenie uzavrie výdavok (WI 402): {resp}"
    );

    // (4) Dovŕšujúce schválenie vytvorilo pohyb — `tx_id` je pointer na
    // `fin_transaction` (brána bez účtu by k nemu nepustila).
    let det = detail(&app, &owner, &book_id, &id).await;
    assert!(
        det["tx_id"].as_str().map(|s| !s.is_empty()).unwrap_or(false),
        "schválený výdavok MUSÍ mať účetný pohyb (tx_id): {det}"
    );

    // Počty v výpise sedia s dovŕšeným stavom: remaining=0, fronta prázdna.
    let (status, resp) = list(&app, &zamestnanec, &book_id, "").await;
    assert_eq!(status, StatusCode::OK, "zoznam po schválení: {resp}");
    let it = item_by_id(&resp, &id);
    assert_eq!(it["approved_count"].as_i64().unwrap(), 1, "approved=1: {it}");
    assert_eq!(it["approvals_remaining"].as_i64().unwrap(), 0, "remaining=0: {it}");
    let (status, resp) = list(&app, &zamestnanec, &book_id, "status=awaiting_me").await;
    assert_eq!(status, StatusCode::OK, "fronta po dovŕšení: {resp}");
    assert!(ids(&resp).is_empty(), "dovŕšený výdavok nie je vo fronte: {resp}");
}

/// **(b) Politika nastavená explicitne:** kniha s
/// `expense_approval.required_over` (prah v minor units) a
/// `expense_approval.required_approvers = 2`. Tvrdenia:
/// 1. výdavok **nad** prahom ostáva po jednom schválení `pending`
///    (`required_approvers = 2`, `approvals_remaining = 1`) a zavrie ho až
///    druhé schválenie;
/// 2. hranica je **`>` nie `>=`** — suma presne na prahom potrebuje jedného
///    (rovnaká konvencia ako stráž
///    `wi264_hranicna_suma_limitu_nezmeni_pocet_schvalovatelov_o_1`);
/// 3. suma **pod** prahom potrebuje jedného a prvý hlas ju dovŕši.
#[tokio::test]
async fn wi402_nastaveny_prah_dvaja_schvalovatelia_nad_prahom_jeden_pod() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, _) = book(&app, &shared, "wi402-prah").await;
    let m1 = add_member(&app, &shared, &owner, &book_id, "wi402-prah-m1", "manager").await;
    let m2 = add_member(&app, &shared, &owner, &book_id, "wi402-prah-m2", "manager").await;
    let account = make_account(&app, &owner, &book_id, "Pokladna").await;

    // Oba kľúče **explicitne** WI 278 REST cestou — test nemerí východiskový
    // stav, ten meria test (a).
    let (status, resp) = put_setting(&app, &owner, &book_id, "expense_approval.required_over", "100000").await;
    assert_eq!(status, StatusCode::OK, "required_over=100000: {resp}");
    let (status, resp) =
        put_setting(&app, &owner, &book_id, "expense_approval.required_approvers", "2").await;
    assert_eq!(status, StatusCode::OK, "required_approvers=2: {resp}");

    let above = make_expense(&app, &owner, &book_id, 100_001, "nad prahom").await;
    let at = make_expense(&app, &owner, &book_id, 100_000, "presne na prahom").await;
    let below = make_expense(&app, &owner, &book_id, 50_000, "pod prahom").await;

    // Počty pred verdiktom: nad prahom 2, na prahom a pod prahom 1.
    let (status, resp) = list(&app, &m1, &book_id, "").await;
    assert_eq!(status, StatusCode::OK, "zoznam: {resp}");
    assert_eq!(
        item_by_id(&resp, &above)["required_approvers"].as_i64().unwrap(),
        2,
        "nad prahom: nastavený počet 2: {resp}"
    );
    assert_eq!(
        item_by_id(&resp, &at)["required_approvers"].as_i64().unwrap(),
        1,
        "presne na prahom: hranica je `>`, nie `>=`: {resp}"
    );
    assert_eq!(
        item_by_id(&resp, &below)["required_approvers"].as_i64().unwrap(),
        1,
        "pod prahom: jeden: {resp}"
    );

    // (1) Nad prahom: prvý hlas **nedovŕša** → `pending`, chýba druhý.
    let (status, resp) = approve(&app, &m1, &book_id, &above, json!({"decision": "approved"})).await;
    assert_eq!(status, StatusCode::OK, "prvý hlas nad prahom: {resp}");
    assert_eq!(
        resp["expense"]["status"], "pending",
        "1 z 2 nad prahom ostáva pending (WI 402 maže len východiskový default): {resp}"
    );
    let (status, resp) = list(&app, &m2, &book_id, "").await;
    assert_eq!(status, StatusCode::OK, "zoznam: {resp}");
    let it = item_by_id(&resp, &above);
    assert_eq!(it["approved_count"].as_i64().unwrap(), 1, "approved=1: {it}");
    assert_eq!(it["approvals_remaining"].as_i64().unwrap(), 1, "remaining=1: {it}");
    assert_eq!(
        ids(&list(&app, &m2, &book_id, "status=awaiting_me").await.1),
        vec![above.clone()],
        "druhý schvaľovateľ vidí výdavok nad prahom: {resp}"
    );

    // Druhý hlas ho dovŕši (a preto nesie účet).
    let (status, resp) = approve(
        &app,
        &m2,
        &book_id,
        &above,
        json!({"decision": "approved", "account_id": account}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "druhý hlas nad prahom: {resp}");
    assert_eq!(resp["expense"]["status"], "approved", "2/2 nad prahom: {resp}");

    // (2) Suma **presne na prahom** — strictly-greater hranica: stačí jeden
    // hlas a prvý hlas dovŕši (s účtom, lebo dovŕša).
    let (status, resp) = approve(
        &app,
        &m1,
        &book_id,
        &at,
        json!({"decision": "approved", "account_id": account}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "hlas presne na prahom: {resp}");
    assert_eq!(
        resp["expense"]["status"], "approved",
        "100000 nie je > 100000 → required 1, jeden hlas dovŕši: {resp}"
    );

    // (3) Suma **pod** prahom — jeden hlas.
    let (status, resp) = approve(
        &app,
        &m2,
        &book_id,
        &below,
        json!({"decision": "approved", "account_id": account}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "hlas pod prahom: {resp}");
    assert_eq!(resp["expense"]["status"], "approved", "pod prahom required 1: {resp}");
}
