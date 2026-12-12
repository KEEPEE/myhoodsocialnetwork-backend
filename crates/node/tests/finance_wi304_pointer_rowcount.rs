#![cfg(feature = "module-finance")]
//! **WI 304 (F20):** zápis `tx_id` pointeru v `apply_txn_create` kontroluje
//! rows-affected. Dosiaľ sa návratová hodnota `UPDATE fin_expense SET tx_id…`
//! zahadzovala (`accounts.rs:2410`): ak log niesol `txn_create` s
//! `expense_id`, ktorého výdavok v projekcii neexistuje, UPDATE zasiahol
//! **0 riadkov ticho** — pohyb `fin_transaction` existuje, väzba
//! `fin_expense.tx_id` nie, nič neselže. (Pozor na premisu: `tx_id` **je** v
//! feede kontrolného súčtu, 14 stĺpcov vrátane `tx_id` — absencia pointeru
//! nie je neviditeľná pre feed; neviditeľná je preto, lebo keď riadok
//! výdavku chýba, celý riadok z feedu vypadne a živá aj rebuildovaná
//! projekcia sa zhodujú na oboch absenciách.)
//!
//! Kód je **existujúci** `expense_not_found` — ten istý ako brána
//! (`accounts::gate`, arm `txn_create`) aj REST abeceda 404
//! (`rest_expenses::…`). Nový kód by znovu otvoril FE/BE paritu odmietnutí,
//! ktorú M2 písomne uzavrel na karte 303.
//!
//! Stráž platí na **oboch** cestách zámerne — `apply_txn_create` je
//! spoločná živému submitu aj replayu. Log s pohybom pre výdavok, ktorý
//! nikdy nevznikol, je korupcia a rebuild musí zlyhať hlasne (D-37: nikdy
//! ticho). Syntetický `txn_create` z dovŕšenia kvóra (WI 303 / D-174) bránou
//! **neprechádza** — `expense_not_found` v bráne stráži len klientské WS
//! `txn_create`; táto stráž je druhá polovica, platná aj pri replayi.
//!
//! Dôkazy:
//! - **T1** hlasné zlyhanie: `apply_op` s `txn_create` nesúcim `expense_id`
//!   výdavku, ktorý v projekcii nie je → `Err` s `expense_not_found`
//!   (`StoreError::ModuleFailure`, nie SQL chyba). T1b to isté end-to-end:
//!   reálny log knihy sa SQL zásahom pripraví o `expense_create` +
//!   `expense_approve` záznamy (simulácia cudzieho/poškodeného logu —
//!   `Store::append_node_record_in` je `pub(crate)`, inak sa do logu z
//!   integračného testu nedá) a `rebuild_projection` MUSÍ zlyhať s
//!   `expense_not_found` — a MUSÍ ísť o pointerovú stráž, nie o skoré
//!   zlyhanie `apply_approve` („rozhodnutie k neexistujucemu vydavku“).
//! - **T2** žiadna regresia na skutočnej ceste: kvórum 2/2, pointer nastavený,
//!   práve jeden riadok `fin_transaction`, živý súčet == rebuildovaný súčet,
//!   po rebuildu opäť 1 riadok a pointer stojí.
//! - **T3** kôš nie je zmazanie: výdavok s `trashed_on` má riadok, pohyb do
//!   neho sa aplikuje a pointer nastaví (stráž nesmie legálny stav pokaziť).
//!
//! **Nevacuita (T1):** po dočasnom odstránenia stráže (marker
//! `WI304-ROWCOUNT`) T1a aj T1b padnú na `expect_err` — rebuild vráti `Ok`
//! checksum a pohyb zostane bez pointeru. To je presne ten defekt karty.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::{to_hex, Envelope, Payload, RecordHash};
use node::api::SharedStore;
use node::modules::finance;
use node::store::{Store, StoreError};
use rusqlite::params;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi303_replay_policy_stability.rs`) ----------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi304-test-media")),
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

/// `(book_id, owner_token, owner_hex)` — Vlastník knihy. `template: empty`.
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

async fn create_expense(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    amount_minor: i64,
    purpose: &str,
) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/expenses"),
        Some(token),
        Some(json!({
            "amount_minor": amount_minor,
            "currency": "EUR",
            "purpose": purpose,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "vydavok: {resp}");
    resp["expense_id"].as_str().unwrap().to_string()
}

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

async fn get_expense(app: &axum::Router, token: &str, book_id: &str, expense_id: &str) -> Value {
    let (status, body) = call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/expenses/{expense_id}"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "detail vydavku: {body}");
    body
}

/// **WI 402:** kvórum 2 si test nastaví **explicitne**. Dovted ho držal
/// východiskový default `DEFAULT_REQUIRED_APPROVERS = 2`; od rozhodnutia
/// #4775 je východiskový počet **1** (meria ho `wi402_kniha_bez_politiky_*`
/// vo WI 286). Tieto testy nemerujú východiskový stav, ale pointer a
/// rows-affected stráž pri **dvoch** schváleniach — bez explicitnej politiky
/// by druhé schválenie vôbec nevzniklo.
///
/// **Kanál je operácia `book_setting_set`** (REST `PUT …/book-settings`),
/// nie priamy SQL: oba testy, ktoré politiku nastavujú, volajú
/// `rebuild_projection`, a ten od WI 372 (rozhodnutie riaditeľa **#5799**)
/// mažie aj `fin_setting`. Hodnota napísaná mimo logu by po replayi zmizela
/// a kvórum by sa pri rebuildu rozhodoval podľa východiskovej 1 — presne tá
/// zámena, ktorú tento test nesmie maskovať.
async fn set_required_approvers(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    value: &str,
) {
    let (status, resp) = call(
        app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/book-settings"),
        Some(token),
        Some(json!({
            "key": "expense_approval.required_approvers",
            "value": value,
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "book_setting_set required_approvers={value}: {resp}"
    );
}

fn tx_rows(shared: &SharedStore, book_id: &str) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let mut stmt = s
        .read_conn()
        .prepare_cached("SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1")
        .unwrap();
    stmt.query_row((book_id,), |r| r.get::<_, i64>(0)).unwrap()
}

fn expense_ptr(shared: &SharedStore, book_id: &str, expense_id: &str) -> Option<String> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(
            "SELECT tx_id FROM fin_expense WHERE book_id = ?1 AND expense_id = ?2",
            params![book_id, expense_id],
            |r| r.get::<_, Option<String>>(0),
        )
        .unwrap_or(None)
}

/// ID ledger kanála knihy — `book_channel_id` je `pub(crate)`, test číta
/// tú istú vetu (`channels.name = fin:<book_id>`).
fn ledger_channel(shared: &SharedStore, book_id: &str) -> [u8; 32] {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let raw: Vec<u8> = s
        .read_conn()
        .query_row(
            "SELECT id FROM channels WHERE name = ?1",
            params![format!("fin:{book_id}")],
            |r| r.get::<_, Vec<u8>>(0),
        )
        .unwrap();
    let mut a = [0u8; 32];
    a.copy_from_slice(&raw);
    a
}

/// `(node_epoch, node_seq)` záznamov logu, ktorých `fin.op` má typ v `types`
/// a `data.expense_id == expense_id`. Decoduje obálky verejným API
/// (`Envelope`/`Payload`) — presne tak, ako to robí rebuild.
fn log_positions_of(
    shared: &SharedStore,
    channel: &[u8; 32],
    types: &[&str],
    expense_id: &str,
) -> Vec<(i64, i64)> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let log = s.channel_log(channel).unwrap();
    log.iter()
        .filter_map(|(epoch, seq, raw)| {
            let env = Envelope::decode(raw).ok()?;
            let payload = env.payload().ok()?;
            let op = match payload {
                Payload::FinOp { op } => op,
                _ => return None,
            };
            let v: Value = serde_json::from_str(&op).ok()?;
            let t = v.get("type")?.as_str()?;
            if types.contains(&t) && v["data"].get("expense_id").and_then(Value::as_str) == Some(expense_id) {
                Some((*epoch as i64, *seq as i64))
            } else {
                None
            }
        })
        .collect()
}

// --- T1a: hlasné zlyhanie na spoločnej aplikácii (unit úroveň) -------------

/// `txn_create` s `expense_id` výdavku, ktorý v projekcii nie je, MUSÍ na
/// `apply_op` — **tej istej funkcii, ktorú volá živý submit aj replay** —
/// zlyhať hlasne s `expense_not_found`. Kód je `StoreError::ModuleFailure`
/// (modulové pravidlo, nie SQL chyba): test rozlišuje, že padlo doménové
/// pravidlo, nie vnútorné SQL zlyhanie.
#[tokio::test]
async fn wi304_apply_txn_create_s_dangling_expense_id_padne_expense_not_found() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, owner_hex) = book(&app, &shared, "wi304-t1a").await;
    let account = make_account(&app, &owner, &book_id, "Pokladna").await;

    // `expense_id` tvarovo prejde (UUID), existuje len v fantázii logu.
    let ghost_expense = "0f0f0f0f-1111-4222-8333-444444444444";
    let tx_id = "1a1a1a1a-2b2b-4c3c-9d4d-5e5e5e5e5e5e";
    let op_json = json!({
        "op_id": "2c2c2c2c-3d3d-4e4e-8f5f-6a6a6a6a6a6a",
        "type": "txn_create",
        "book_id": book_id,
        "ts": now() as i64,
        "by": owner_hex,
        "data": {
            "tx_id": tx_id,
            "account_id": account,
            "date": "2026-01-15",
            "amount": "25.00",
            "expense_id": ghost_expense,
        },
    })
    .to_string();
    let parsed = finance::parse_op(&op_json).expect("tvar operácie musí platíť (Live parse)");

    let err = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::apply_op(s.read_conn(), &parsed, &RecordHash([9u8; 32]))
            .expect_err(
                "WI 304: apply_txn_create s expense_id neexistujúceho výdavku MUSÍ \
                 zlyhať — bez stráže vráti Ok(()) a pohyb ostane bez pointeru (ticho)",
            )
    };
    // Druh dôkazu: doménové pravidlo (`ModuleFailure`), NIE vnútorná SQL chyba.
    assert!(
        matches!(err, StoreError::ModuleFailure(_)),
        "očakávame ModuleFailure s expense_not_found, prišlo: {err:?}"
    );
    let msg = format!("{err}");
    assert!(
        msg.contains("expense_not_found"),
        "chyba MUSÍ použiť existujúci kód expense_not_found (FE/BE parita, karta 303 M2): {msg}"
    );
    assert!(
        msg.contains(ghost_expense),
        "chyba MUSÍ menovať vydavok, ku ktorému sa pohyb viazal: {msg}"
    );
}

// --- T1b: hlasné zlyhanie end-to-end cez rebuild ---------------------------

/// Reálny log knihy (book → account → expense → 2× approve → syntetický
/// `txn_create` s `expense_id`) sa SQL zásahom pripraví o `expense_create` +
/// `expense_approve` záznamy — v logu zostane **len** pohyb viazaný na
/// výdavok, ktorý log nikdy nevytvoril. To je presne scenár karty: cudzí /
/// skrátený log, nad ktorým replay nemá existenčnú kontrolu z brány.
/// `rebuild_projection` MUSÍ zlyhať s `expense_not_found` a MUSÍ ísť o
/// pointerovú stráž (nie o skoré zlyhanie `apply_approve`). Zlyhanie rebuildu
/// je celá SQLite transakcia → projekcia knihy zostáva nedotčená.
#[tokio::test]
async fn wi304_rebuild_s_pohybom_pre_neexistujuci_vydavok_zlyha_expense_not_found() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, _hex) = book(&app, &shared, "wi304-t1b").await;
    let m2 = add_member(&app, &shared, &owner, &book_id, "wi304-t1b-m2", "manager").await;
    let m3 = add_member(&app, &shared, &owner, &book_id, "wi304-t1b-m3", "manager").await;
    let account = make_account(&app, &owner, &book_id, "Pokladna").await;

    // **WI 402:** 2/2 je tu explicitná politika (dovted default). Log musí
    // niesť dve `expense_approve` položky, inak T1b neskúma to, čo má.
    set_required_approvers(&app, &owner, &book_id, "2").await;

    let id = create_expense(&app, &owner, &book_id, 2_500, "servis auta").await;
    let (st, resp) = approve(&app, &m2, &book_id, &id, json!({"decision": "approved"})).await;
    assert_eq!(st, StatusCode::OK, "1/2: {resp}");
    let (st, resp) = approve(
        &app,
        &m3,
        &book_id,
        &id,
        json!({"decision": "approved", "account_id": account}),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "2/2 dovŕšené: {resp}");
    assert!(expense_ptr(&shared, &book_id, &id).is_some(), "živá projekcia má pointer");
    assert_eq!(tx_rows(&shared, &book_id), 1, "živá projekcia má pohyb");

    // --- korupcia logu: vymaž expense_create + expense_approve záznamy -----
    let channel = ledger_channel(&shared, &book_id);
    let doomed = log_positions_of(
        &shared,
        &channel,
        &["expense_create", "expense_approve"],
        &id,
    );
    assert_eq!(
        doomed.len(),
        3,
        "v logu musia byť práve 3 záznamy (1× expense_create, 2× expense_approve): {doomed:?}"
    );
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        for (epoch, seq) in &doomed {
            let n = s
                .module_conn()
                .execute(
                    "DELETE FROM records WHERE channel = ?1 AND node_epoch = ?2 AND node_seq = ?3",
                    params![channel.as_slice(), epoch, seq],
                )
                .unwrap();
            assert_eq!(n, 1, "mazanie záznamu ({epoch},{seq})");
        }
    }
    // `txn_create` s `expense_id` MUSÍ v logu ostať — inak test nedokazuje
    // pointerovú stráž, len prázdny zvyšok logu.
    let kept = log_positions_of(&shared, &channel, &["txn_create"], &id);
    assert_eq!(kept.len(), 1, "pohyb s expense_id musí v logu zostať: {kept:?}");

    // --- rebuild MUSÍ zlyhať hlasne -----------------------------------------
    let err = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &book_id).expect_err(
            "WI 304: rebuild logu s pohybom pre neexistujúci výdavok MUSÍ zlyhať — \
             bez stráže vráti Ok(checksum) a živá projekcia sa rozíde s pointerom (ticho)",
        )
    };
    assert!(
        matches!(err, StoreError::ModuleFailure(_)),
        "očakávame ModuleFailure s expense_not_found, prišlo: {err:?}"
    );
    let msg = format!("{err}");
    assert!(
        msg.contains("expense_not_found"),
        "zlyhanie MUSÍ byť pointerová stráž s kódom expense_not_found: {msg}"
    );
    assert!(
        !msg.contains("rozhodnutie k neexistujucemu vydavku"),
        "zlyhanie NESMIE prísť z apply_approve — tie záznamy sme vymazali, \
         dôkaz je na zápise pointeru: {msg}"
    );

    // Zlyhanie rebuildu je celá transakcia → projekcia zostáva nedotčená
    // (ani wipe, ani čiastočný replay v nej neprežili).
    assert_eq!(tx_rows(&shared, &book_id), 1, "projekcia po zlyhaní rebuildu stojí");
    assert!(expense_ptr(&shared, &book_id, &id).is_some(), "pointer po zlyhaní rebuildu stojí");
}

// --- T2: žiadna regresia na skutočnej ceste --------------------------------

/// Skutočný tok: kvórum 2/2 pri prahu 2. Pointer MUSÍ byť nastavený,
/// `fin_transaction` MUSÍ mať práve jeden riadok a živý kontrolný súčet sa
/// MUSÍ rovnať súčtu po rebuilde (vzor `finance_f18c_accounts.rs:519-532`).
/// Po rebuilde MUSÍ byť pointer aj riadok stále na mieste — stráž nesmie
/// rozhodiť platný log.
#[tokio::test]
async fn wi304_kvorum_dve_schvalenia_pointer_pohyb_a_checksum_sedi() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, _hex) = book(&app, &shared, "wi304-t2").await;
    let m2 = add_member(&app, &shared, &owner, &book_id, "wi304-t2-m2", "manager").await;
    let m3 = add_member(&app, &shared, &owner, &book_id, "wi304-t2-m3", "manager").await;
    let account = make_account(&app, &owner, &book_id, "Pokladna").await;

    // **WI 402:** kvórum 2/2 je predmet názvu tohto testu — nastavuje sa
    // explicitne, lebo východiskový default je od #4775 1.
    set_required_approvers(&app, &owner, &book_id, "2").await;

    let id = create_expense(&app, &owner, &book_id, 2_500, "servis auta").await;
    let (st, resp) = approve(&app, &m2, &book_id, &id, json!({"decision": "approved"})).await;
    assert_eq!(st, StatusCode::OK, "1/2: {resp}");
    let (st, resp) = approve(
        &app,
        &m3,
        &book_id,
        &id,
        json!({"decision": "approved", "account_id": account}),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "2/2 dovŕšené: {resp}");

    let pred = get_expense(&app, &owner, &book_id, &id).await;
    assert_eq!(pred["status"], "approved", "dovŕšené kvórum: {pred}");
    let ptr = pred["tx_id"].as_str().unwrap_or_default().to_string();
    assert!(!ptr.is_empty(), "dovŕšené schválenie MUSÍ mať pointer tx_id: {pred}");
    assert_eq!(tx_rows(&shared, &book_id), 1, "práve jeden pohyb vo fin_transaction");

    let zivy = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &book_id).unwrap()
    };
    let rebuilt = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &book_id)
            .expect("WI 304: rebuild platného logu MUSÍ prejsť — stráž ho nesmie zabiť")
    };
    assert_eq!(zivy, rebuilt, "živá projekcia sa musí rovnať rebuildu (doktrína WI 267)");
    assert_eq!(tx_rows(&shared, &book_id), 1, "po rebuildu stále práve jeden pohyb");
    assert_eq!(
        expense_ptr(&shared, &book_id, &id).as_deref(),
        Some(ptr.as_str()),
        "rebuild MUSÍ obnoviť pointer tx_id (WI 303) — stráž ho nesmie zahodiť"
    );
}

// --- T3: kôš nie je zmazanie ------------------------------------------------

/// Výdavok v koši (`trashed_on` nastavený) **má stále riadok** — row-level
/// removal je soft (D-09). Pohyb viazaný na taký výdavok sa MUSÍ aplikovať
/// a MUSÍ nastaviť pointer: stráž počíta **riadky**, nie „riadky mimo koša“.
/// Urobené na úrovni `apply_op` (kde stráž sídli), lebo REST/WS brána
/// `txn_create` s `expense_id` pripúšťa len `approved` výdavok bez pohybu a
/// schvaľovanie koša je zamietnuté — log s pohybom do koša je doména replaye,
/// nie klienta.
#[tokio::test]
async fn wi304_vydavok_v_kosi_ma_riadok_a_pohyb_mu_nastavi_pointer() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, owner_hex) = book(&app, &shared, "wi304-t3").await;
    let account = make_account(&app, &owner, &book_id, "Pokladna").await;

    let id = create_expense(&app, &owner, &book_id, 2_500, "pokoj upratovanie").await;
    // Do koša RESTom (`trashed_on` s dátumom, F18c/D-09).
    let (st, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/expenses/{id}"),
        Some(&owner),
        Some(json!({"trashed_on": "2026-01-20", "expected_version": 1})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "vyhadzenie do koša: {resp}");
    {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let trashed: Option<String> = s
            .read_conn()
            .query_row(
                "SELECT trashed_on FROM fin_expense WHERE book_id = ?1 AND expense_id = ?2",
                params![&book_id, &id],
                |r| r.get::<_, Option<String>>(0),
            )
            .unwrap();
        assert_eq!(trashed.as_deref(), Some("2026-01-20"), "riadok v koši existuje: {trashed:?}");
    }

    // Pohyb viazaný na výdavok v koši — tá istá aplikácia ako pri replayi.
    let tx_id = "3b3b3b3b-4c4c-4d5d-9e6e-7f7f7f7f7f7f";
    let op_json = json!({
        "op_id": "4d4d4d4d-5e5e-4f6f-8a7a-8b8b8b8b8b8b",
        "type": "txn_create",
        "book_id": book_id,
        "ts": now() as i64,
        "by": owner_hex,
        "data": {
            "tx_id": tx_id,
            "account_id": account,
            "date": "2026-01-21",
            "amount": "25.00",
            "expense_id": id,
        },
    })
    .to_string();
    let parsed = finance::parse_op(&op_json).expect("tvar operácie musí platíť (Live parse)");
    {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::apply_op(s.read_conn(), &parsed, &RecordHash([8u8; 32]))
            .expect("WI 304/T3: výdavok v koši MÁ riadok — pohyb sa musí aplikovať a pointer nastaviť");
    }
    assert_eq!(
        expense_ptr(&shared, &book_id, &id).as_deref(),
        Some(tx_id),
        "pointer MUSÍ byť nastavený aj pre výdavok v koši (kôš nie je zmazanie)"
    );
    assert_eq!(tx_rows(&shared, &book_id), 1, "pohyb je vo fin_transaction");
}
