#![cfg(feature = "module-finance")]
//! **WI 303 (F20):** peniažny pohyb MUSÍ byť operácia v logu, nie vedľajší
//! účinok schválenia. Dôvod je meraný: `apply_approve` si politiku číta v čase
//! aplikovania a pohyb vytvorí len ak `new_status == "approved"`. V dobe,
//! kedy tento súbor vznikol, rebuildový wipe **nemazal `fin_setting`**, takže
//! replay hodnotil schválenie proti **konečnej** politike, nie dobovej — a
//! pohyb sa nevytvoril, hoci živá projekcia ho má.
//!
//! Krok 1 rozhodnutia **D-173** (#3710): tento súbor bol **červený test**
//! akceptačného kritéria „živá projekcia = rebuild". Smer opravy bol (c)
//! (`txn_create` ako operácia pri dovŕšení). Očakávaný stav pred fixom:
//! `fin_transaction` 1 → 0 a kontrolné súčty rôzne.
//!
//! **WI 372 (rozhodnutie riaditeľa #5799)** odstránil druhú polovicu tej
//! istej príčiny: rebuildový wipe mažie aj `fin_setting` a každú hodnotu
//! obnovuje z logu, takže replay hodnotí operácie proti politike, ktorá
//! platila v ich čase. Testy tu zostávajú a musia prejsť aj s týmto wipeom —
//! `wi303_pohyb_preziva_rebuild_po_zvysseni_prahu` je priame meranie
//! scenára 303 (2/2 dovŕšené, potom prah na 3, rebuild).
#![cfg(feature = "module-finance")]

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance::expenses::KEY_REQUIRED_APPROVERS;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi267_expenses_write.rs` / `finance_wi278`) --

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi289-test-media")),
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

/// `(book_id, owner_token, owner_hex)` — Vlastník knihy. `template: empty`:
/// výdavok nepotrebuje účet (je to žiadanka; účet až pri dovŕšení schválenia).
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

/// Vytvorí účet RESTom a vráti jeho `account_id` — povinný pri rozhodnutí,
/// ktoré schválenie **dovŕša** (`expense_account_required`).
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


// --- REST cesty karty --------------------------------------------------------

fn expenses_url(book_id: &str) -> String {
    format!("/m/finance/books/{book_id}/expenses")
}

/// **Cesta politiky (WI 278):** politika sa mení **operáciou** `book_setting_set`,
/// nie SQL — `PUT …/book-settings` → `submit` → `gate_op` → `apply_op`.
fn settings_url(book_id: &str) -> String {
    format!("/m/finance/books/{book_id}/book-settings")
}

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
        &settings_url(book_id),
        Some(token),
        Some(json!({"key": key, "value": value})),
    )
    .await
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
        &expenses_url(book_id),
        Some(token),
        Some(json!({
            "amount_minor": amount_minor,
            "currency": "EUR",
            "purpose": purpose,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "vydavok: {resp}");
    assert_eq!(resp["expense"]["status"], "pending", "čerstvý výdavok je pending: {resp}");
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


// --- akceptačné kritérium D-173 -------------------------------------------

fn tx_rows(shared: &SharedStore, book_id: &str) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let mut stmt = s
        .read_conn()
        .prepare_cached("SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1")
        .unwrap();
    stmt.query_row((book_id,), |r| r.get::<_, i64>(0)).unwrap()
}

/// **Akceptačné kritérium (D-173 krok 1):** po zvýšení `required_approvers`
/// **po** dovŕšení schválenia (a) MUSÍ účetný pohyb prežiť rebuild a (b) živá
/// projekcia sa MUSÍ rovnať rebuildu z logu.
///
/// Pred fixom bol test **červený** a padal na prvej z týchto dvoch vecí:
/// `apply_approve` čítal politiku v čase aplikovania a rebuildový wipe vtedy
/// `fin_setting` **nemazal**, takže replay videl prah 3 už pri schvaľovaní,
/// ktoré prebehlo pod prahom 2 — pohyb sa nevytvoril. Merané na `8456268`:
/// `fin_transaction` 1 → 0, `tx_id` nastavený → `null`, súčty `404aa503…` vs
/// `fb1cb2a6…`. Od WI 372 (#5799) wipe mažie aj `fin_setting`, takže aj
/// politika sa replayuje v čase svojej platnosti; test musí prejsť aj s tým.
#[tokio::test]
async fn wi303_pohyb_preziva_rebuild_po_zvysseni_prahu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, _hex) = book(&app, &shared, "wi303-raise").await;
    let m2 = add_member(&app, &shared, &owner, &book_id, "wi303-m2", "manager").await;
    let m3 = add_member(&app, &shared, &owner, &book_id, "wi303-m3", "manager").await;
    let account = make_account(&app, &owner, &book_id, "Pokladna").await;

    // **WI 402:** kvórum 2 si test nastaví **explicitne**. Dovtedy ho držal
    // východiskový default 2; ten je od rozhodnutia #4775 **1** (meria ho
    // `wi402_kniha_bez_politiky_*` vo WI 286). Predmet tohto testu je, že
    // účetný pohyb prezije rebuild po zvýšení prahu — a ten predmet
    // vyžaduje dovŕšené 2/2, nie východiskový stav.
    let (st, resp) = put_setting(&app, &owner, &book_id, KEY_REQUIRED_APPROVERS, "2").await;
    assert_eq!(st, StatusCode::OK, "required_approvers=2: {resp}");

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
    assert_eq!(pred["status"], "approved", "pred politikou: {pred}");
    assert!(
        pred["tx_id"].as_str().map(|s| !s.is_empty()).unwrap_or(false),
        "dovŕšené schválenie MUSÍ mať účetný pohyb (tx_id): {pred}"
    );
    assert_eq!(tx_rows(&shared, &book_id), 1, "pohyb musí byť v účtovníctve");

    let (st, resp) = put_setting(&app, &owner, &book_id, KEY_REQUIRED_APPROVERS, "3").await;
    assert_eq!(st, StatusCode::OK, "zdvihnutie na 3: {resp}");

    let zivy = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        node::modules::finance::book_checksum(s.read_conn(), &book_id).unwrap()
    };
    let rebuilt = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        node::modules::finance::rebuild_projection(&mut s, &book_id).unwrap()
    };

    let po = get_expense(&app, &owner, &book_id, &id).await;
    assert_eq!(
        tx_rows(&shared, &book_id),
        1,
        "WI 303: rebuild NESMIE zničiť účetný pohyb. Pred rebuildom 1 riadok, \
         po rebuildu {}, `tx_id` = {}. Príčina pôvodného zlyhania: `apply_approve` \
         vytváral pohyb len pri `new_status == \"approved\"` a replay čítal \
         politiku z prežívajúcej `fin_setting` — teda KONEČNÝ prah, nie dobový. \
         Od WI 303 je pohyb operácia v logu a od WI 372 (#5799) sa `fin_setting` \
         mažie a replayuje, takže ani politika nie je konečná.",
        tx_rows(&shared, &book_id),
        po["tx_id"]
    );
    assert_eq!(
        zivy, rebuilt,
        "WI 303: živá projekcia sa musí rovnať rebuildu z logu (doktrína WI 267). \
         živý={zivy} rebuild={rebuilt}"
    );
}

// --- D-174: idempotencia a invariant „maximálne jeden pohyb na výdavok" ----

/// **D-174 bod 2 (idempotencia) + invariant manažéra „maximálne jeden účetný
/// pohyb na výdavok, navždy":** výdavok dovŕšený 2/2 má pohyb. Zvýšenie prahu
/// na 3 (WI 289) vráti status do `pending` — pohyb **zostáva** — a tretie
/// schválenie prah dovŕši znova. Dovŕšenie MUSÍ prebehnúť (brána púšťa,
/// derivovaný stav je `pending`) a MUSÍ nevzniknúť druhý pohyb: sonda
/// `tx_id IS NULL` v `expenses::completing_movement_op` je stráž posunutá na
/// submit layer. `op_id` pohybu je derivovaný od `op_id` schválenia
/// (`movement_op_id`), nie od `(book_id, expense_id)` — keby sonda chýbala,
/// druhý `txn_create` by mal iné `op_id` (`fin_applied_op` ho nededuplikuje)
/// a padne hlasne na PK `(book_id, tx_id)`; test to zachytí ako zlyhanie
/// schvaľovania, nikdy ako druhý riadok potichu.
///
/// **Nevacuita:** po dočasnom odstránení sondy (marker `WI303-UNCONDITIONAL`)
/// tento test padá — dôkaz v karte WI 303.
#[tokio::test]
async fn wi303_druhe_dovrseni_nevytvori_druhy_pohyb() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, _hex) = book(&app, &shared, "wi303-retry").await;
    let m2 = add_member(&app, &shared, &owner, &book_id, "wi303-r-m2", "manager").await;
    let m3 = add_member(&app, &shared, &owner, &book_id, "wi303-r-m3", "manager").await;
    let m4 = add_member(&app, &shared, &owner, &book_id, "wi303-r-m4", "manager").await;
    let account = make_account(&app, &owner, &book_id, "Pokladna").await;

    // **WI 402:** prvá kvóta 2 je tu **explicitná politika** (dovtedy ju
    // držal východiskový default 2, dnes je 1). Test meria, že druhé
    // dovŕšenie nevytvorí druhý pohyb — potrebuje 2/2 a potom 3/3, čiže
    // nastavené kvórum, nie východiskový stav.
    let (st, resp) = put_setting(&app, &owner, &book_id, KEY_REQUIRED_APPROVERS, "2").await;
    assert_eq!(st, StatusCode::OK, "required_approvers=2: {resp}");

    let id = create_expense(&app, &owner, &book_id, 2_500, "servis auta").await;
    let (st, resp) = approve(&app, &m2, &book_id, &id, json!({"decision": "approved"})).await;
    assert_eq!(st, StatusCode::OK, "1/2 (explicitná politika): {resp}");
    let (st, resp) = approve(
        &app,
        &m3,
        &book_id,
        &id,
        json!({"decision": "approved", "account_id": account}),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "2/2 dovŕšené: {resp}");
    // **D-174 „bez zmeny tvaru odpovede":** ack + projekcia, žiadne nové polia.
    let mut keys: Vec<&str> = resp.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["expense", "op_id", "record_hash", "seq"],
        "tvar odpovede expense_approve sa nesmie meniť (D-174): {resp}"
    );
    let tx_first = resp["expense"]["tx_id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(!tx_first.is_empty(), "dovŕšenie musí nastaviť tx_id: {resp}");
    assert_eq!(tx_rows(&shared, &book_id), 1, "prvý pohyb vo fin_transaction");

    // WI 289: prah 2 → 3 reopenuje status na `pending`, pohyb zostáva.
    let (st, resp) = put_setting(&app, &owner, &book_id, KEY_REQUIRED_APPROVERS, "3").await;
    assert_eq!(st, StatusCode::OK, "zdvihnutie na 3: {resp}");
    let medzi = get_expense(&app, &owner, &book_id, &id).await;
    assert_eq!(medzi["status"], "pending", "WI 289 reopen: {medzi}");
    assert_eq!(medzi["tx_id"].as_str(), Some(tx_first.as_str()), "pohyb prežíva zmenu prahu: {medzi}");

    // Tretie schválenie dovŕši prah 3 znova — bránou prejde (derivovaný stav
    // je `pending`) a MUSÍ vrátiť 200: keby sa pohyb apendoval bez sondy,
    // narazí na PK `(book_id, tx_id)` a celá transakcia padne.
    let (st, resp) = approve(
        &app,
        &m4,
        &book_id,
        &id,
        json!({"decision": "approved", "account_id": account}),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::OK,
        "WI 303 retry: dovŕšenie po reopeni MUSÍ prejsť bez kolízie pohybu \
         (druhý `txn_create` nesmie vôbec vzniknúť): {resp}"
    );
    let po = get_expense(&app, &owner, &book_id, &id).await;
    assert_eq!(po["status"], "approved", "3/3 opäť dovŕšené: {po}");
    assert_eq!(
        tx_rows(&shared, &book_id),
        1,
        "WI 303 retry: maximálne jeden účetný pohyb na výdavok, navždy — \
         po druhom dovŕšení je riadkov {}, očakávaný 1 (tx_id={tx_first})",
        tx_rows(&shared, &book_id)
    );
    assert_eq!(
        po["tx_id"].as_str(),
        Some(tx_first.as_str()),
        "WI 303 retry: `tx_id` sa druhým dovŕšením nesmie meniť: {po}"
    );

    // Rebuild aj po druhom dovŕšení = živá projekcia.
    let zivy = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        node::modules::finance::book_checksum(s.read_conn(), &book_id).unwrap()
    };
    let rebuilt = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        node::modules::finance::rebuild_projection(&mut s, &book_id).unwrap()
    };
    assert_eq!(
        zivy, rebuilt,
        "WI 303 retry: živá projekcia sa musí rovnať rebuildu aj po druhom \
         dovŕšení. živý={zivy} rebuild={rebuilt}"
    );
    assert_eq!(tx_rows(&shared, &book_id), 1, "pohyb prežíva rebuild");
}

/// **Korekcia predpokladu D-174 (karta 303):** D-174 počíta s tým, že
/// „výdavok sa po zamietnutí a novom schválení môže dovŕšiť znova". Cez REST
/// to **nedokážeme** — jedno zamietnutie je terminálne:
/// `derive_status_from_counts` (`expenses.rs:555`) dáva `rejected > 0` →
/// `rejected` bez ohľadu na počet schválení a brána ďalej nepustí žiadne
/// rozhodnutie (`CODE_STATUS_TERMINAL`, `expenses.rs:165`; prechody z
/// koncového stavu nie sú, `:295`/`:311`). Pinované testom
/// `wi267_jeden_zamietnuty_znamena_zamietnuty_cely_vydavok`
/// (`finance_wi267_expenses_write.rs:477`). Tento test meria a uzamyká
/// skutočné správanie: (1) zamietnutie neprodukuje žiadny pohyb,
/// (2) ďalšie schválenie zamietnutého výdavku je 409 `expense_status_terminal`
/// a pohyb nevznikne ani potom, (3) nový výdavok dovŕšený v tej istej knihe
/// dostane **práve jeden** pohyb, (4) rebuild sa rovna živej projekcii.
#[tokio::test]
async fn wi303_zamietnuty_vydavok_nedovrsi_a_nasledne_dovrseni_ma_prave_jeden_pohyb() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, _hex) = book(&app, &shared, "wi303-reject").await;
    let m2 = add_member(&app, &shared, &owner, &book_id, "wi303-x-m2", "manager").await;
    let m3 = add_member(&app, &shared, &owner, &book_id, "wi303-x-m3", "manager").await;
    let account = make_account(&app, &owner, &book_id, "Pokladna").await;

    // **WI 402:** explicitné 2 — test meria terminálnosť zamietnutia a že
    // dovŕšenie nového výdavku dá **práve jeden** pohyb. Dovŕšenie 2/2
    // je nastavené kvórum, nie východiskový default (ten je od #4775 1).
    let (st, resp) = put_setting(&app, &owner, &book_id, KEY_REQUIRED_APPROVERS, "2").await;
    assert_eq!(st, StatusCode::OK, "required_approvers=2: {resp}");

    // (1) zamietnutie → terminálny stav, žiadny pohyb.
    let id_a = create_expense(&app, &owner, &book_id, 2_500, "nepotrebny nakup").await;
    let (st, resp) = approve(
        &app,
        &m2,
        &book_id,
        &id_a,
        json!({"decision": "rejected", "reason": "zamietnuté"}),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "1/2 zamietnutie: {resp}");
    let po_a = get_expense(&app, &owner, &book_id, &id_a).await;
    assert_eq!(po_a["status"], "rejected", "jeden zamietnutý = zamietnutý: {po_a}");
    assert!(
        po_a["tx_id"].is_null(),
        "zamietnutý výdavok nesmie mať účetný pohyb: {po_a}"
    );
    assert_eq!(tx_rows(&shared, &book_id), 0, "zamietnutie = 0 pohybov");

    // (2) „nové schválenie" terminálneho výdavku: brána ho odmietne —
    // D-174 predpokladá opak, zmeraný stav je tento (korekcia v karte).
    let (st, resp) = approve(
        &app,
        &m3,
        &book_id,
        &id_a,
        json!({"decision": "approved", "account_id": account}),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "zamietnutý je terminálny: {resp}");
    assert_eq!(resp["code"], "expense_status_terminal", "kód terminálneho stavu: {resp}");
    assert_eq!(
        tx_rows(&shared, &book_id),
        0,
        "WI 303: ani pokus o schválenie terminálneho výdavku nesmie vytvoriť pohyb"
    );

    // (3) nový výdavok v tej istej knihe: dovŕšenie = práve jeden pohyb.
    let id_b = create_expense(&app, &owner, &book_id, 2_500, "servis auta").await;
    let (st, resp) = approve(&app, &m2, &book_id, &id_b, json!({"decision": "approved"})).await;
    assert_eq!(st, StatusCode::OK, "B 1/2: {resp}");
    let (st, resp) = approve(
        &app,
        &m3,
        &book_id,
        &id_b,
        json!({"decision": "approved", "account_id": account}),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "B 2/2 dovŕšené: {resp}");
    assert_eq!(tx_rows(&shared, &book_id), 1, "dovŕšený výdavok B: práve jeden pohyb");

    // (4) rebuild = živá projekcia (pohyb je v logu, nie v vedľajšom účinku).
    let zivy = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        node::modules::finance::book_checksum(s.read_conn(), &book_id).unwrap()
    };
    let rebuilt = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        node::modules::finance::rebuild_projection(&mut s, &book_id).unwrap()
    };
    assert_eq!(
        zivy, rebuilt,
        "WI 303 reject: živá projekcia sa musí rovnať rebuildu. živý={zivy} rebuild={rebuilt}"
    );
    assert_eq!(tx_rows(&shared, &book_id), 1, "pohyb B prežíva rebuild");
    let po_b = get_expense(&app, &owner, &book_id, &id_b).await;
    assert!(
        po_b["tx_id"].as_str().map(|s| !s.is_empty()).unwrap_or(false),
        "pointer tx_id nastavuje aplikácia `txn_create`, nie politika: {po_b}"
    );
}
