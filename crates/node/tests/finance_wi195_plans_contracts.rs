#![cfg(feature = "module-finance")]
//! **WI 195 — plans fixtúry do artifactu kontraktov (D-69).**
//!
//! Routy `GET /m/finance/books/{b}/plans` a `POST …/plans/run` existujú na
//! main od !105, ale job `contracts` (id 19219) neposielal žiadnu plans
//! fixtúru — FE si držal vlastné kópie vo FakeNode (D-81), čo je presne tá
//! trieda rozchodu, ktorú WI 181/182 odstránili. Tento súbor generuje
//! fixtúry **z živého handlera** (`write_or_compare`, vzor
//! `finance_wi61_budgets_read.rs`) a pinuje ich:
//!
//! - `plans_list.json` — kľúče obálky aj položky výpisu 200 (meria
//!   `fixtura_plans_list_d69`: status 200, `count`/`limit`/`has_more`,
//!   suma reťazec D-68). **WI 408, krok 1:** položke aditívne pribudli
//!   `amount_minor` (reťazec v najmenších jednotkách) a `currency_scale`
//!   (mierka účtu) — kľúč `amount` ostáva; hodnoty vo troch mierkach meria
//!   `plans_list_aditivne_minor_jednotky_d35` (EUR 2, JPY 0, KWD 3,
//!   proti doménovému prekladu).
//! - `plans_run.json` — kľúče 200 reportu scheduleru (meria
//!   `fixtura_run_reportu_d69`); hodnoty `reference`/`until` sú dnešok
//!   uzla, preto zmluva pinuje tvar, nie dátum — a strojové
//!   `signed_by = plan_create_author` áno;
//! - `error_invalid_reference.json` — 400 na `reference` v tele (WI 59,
//!   blocker 1 z review #2269; meria `fixtura_run_reportu_d69`);
//! - `error_invalid_cursor.json`, `error_invalid_limit.json`,
//!   `error_account_id_format.json` — 400 zlých filtrov s menovaným kódom,
//!   nikdy 422 `rejected` fallback (meria
//!   `fixtura_chybovych_obaliek_planov_d69`).
//!
//! **Čo tu zámerne NIE JE:** chybová položka `plan_currency` v `errors[]`
//! behu. Na živej ceste je nedosiahnuteľná — brána z !107 odmietne
//! nezhodný plán už pri `plan_create` (zelený test
//! `plan_v_inej_mene_nez_ucet_zlyha_hlasne`), do reportu sa dostane len
//! historickým logom spred brány a tú meria unit test
//! `run_due_plan_v_inej_mene_uctu_plan_currency_a_nic_negenerovane` na
//! úrovni `run_due` — **nevzniká pre ňu žiadne drôtové telo**. Zapisovať
//! pre ňu REST fixtúru = písať zámer, ktorý zelený test nedokazuje;
//! presne chyba, ktorú `category_trash.json` spáchal (400 oproti
//! nameraným 409/422).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance::rest_accounts;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (vzor `finance_wi59_rez3.rs`) ----------------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(node::store::Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi195-test-media")),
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

/// Kniha + jeden účet. Vracia `(book_id, account_id, owner_id, token)`.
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

/// Plán do logu **tou istou write-cestou** čo klient (rez 2).
#[allow(clippy::too_many_arguments)] // vzor finance_wi59_rez3.rs
async fn put_plan(
    shared: &SharedStore,
    owner: &[u8; 32],
    book_id: &str,
    op_id: &str,
    plan_id: &str,
    account_id: &str,
    amount: &str,
    currency: &str,
) {
    let limits = myhsn_core::modules::ModuleLimits::new(std::collections::BTreeMap::new());
    rest_accounts::submit_core(
        shared,
        &limits,
        owner,
        book_id,
        "plan_create",
        plan_data(plan_id, account_id, amount, currency),
        None,
        op_id,
    )
    .expect("plan_create cez submit_core");
}

async fn run(app: &axum::Router, book_id: &str, token: &str, body: Value) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/plans/run"),
        Some(token),
        Some(body),
    )
    .await
}

// --- zmluvy (D-69) -----------------------------------------------------------

fn contracts_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/finance")
}

/// Vzor `write_or_compare` z `finance_wi61_budgets_read.rs`: fixtúru generuje
/// test z živého handlera (`UPDATE_CONTRACTS=1`), bez neho porovnáva.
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

/// **WI 430 (D-35/D-37):** normalizácia valued fixtúry — každé id, ktoré sa
/// v odpovedi objaví, musí mať alias, inak je fixtura nedeterministická
/// (drift job by červenal bez zmeny kontraktu). Presný vzor
/// `finance_f18c_accounts.rs`.
fn normalize_json(v: &Value, ids: &[(&str, &str)]) -> Value {
    let s = serde_json::to_string_pretty(v).expect("serializacia");
    let mut s = s;
    for (real, alias) in ids {
        s = s.replace(real, alias);
    }
    serde_json::from_str(&s).expect("normalizovany json je platny")
}

/// **Zmluva výpisu plánov (D-69):** skutočná 200 odpoveď viazaná na fixtúru
/// `plans_list.json` (**WI 430: valued formát** — hodnoty aj typy, živé id a
/// generované polia ako `<placeholders>`; name-only zoznam kľúčov netvrdí
/// typy peňazí, D-35). Test zároveň meria hodnoty, na ktoré sa FE spolieha:
/// `count=1`, default `limit=100`, `has_more=false` a suma ako **reťazec**
/// (D-68: nikdy JSON číslo).
#[tokio::test]
async fn fixtura_plans_list_d69() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, account_id, owner, token) =
        book_with_account(&app, &shared, "wi195-list", "EUR").await;
    put_plan(
        &shared,
        &owner,
        &book_id,
        "0a0a0a0a-0a0a-4a0a-8a0a-0a0a0a0a0101",
        "f1a1f1a1-f1a1-4f1a-8f1a-f1a1f1a1f101",
        &account_id,
        "12.50",
        "EUR",
    )
    .await;

    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/plans"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "list: {body}");
    assert_eq!(body["count"], json!(1), "jeden aktívny plán: {body}");
    assert_eq!(body["limit"], json!(100), "default stránky je 100: {body}");
    assert_eq!(body["has_more"], json!(false), "{body}");
    assert_eq!(
        body["items"][0]["amount"],
        json!("12.50"),
        "suma ide reťazec (D-68) a WI 408 ju **neprepisuje** (aditivita): {body}"
    );
    // **WI 408, krok 1 (rozhodnutie #4837):** aditívne minor jednotky.
    // EUR účet má mierku 2, takže toto tvrdenie samo o sebe nemôže
    // rozlíšiť mierku účtu od tichej `2` — to meria
    // `plans_list_aditivne_minor_jednotky_d35` s JPY (0) a KWD (3).
    assert!(
        body["items"][0]["amount_minor"].is_string(),
        "amount_minor je reťazec, nikdy JSON číslo (D-35): {body}"
    );
    assert_eq!(
        body["items"][0]["amount_minor"],
        json!("1250"),
        "12.50 pri mierke 2 je 1250 najmenších jednotiek: {body}"
    );
    assert_eq!(
        body["items"][0]["currency_scale"],
        json!(2),
        "currency_scale je mierka účtu, ktorému plán meria: {body}"
    );

    // **WI 430 (D-35/D-37): valued fixtúra** — reálne hodnoty aj typy
    // (`amount`/`amount_minor` ako reťazce, D-35), živé id ako
    // `<placeholders>`. `created_ts` (dnesok uzla) a `created_seq`
    // (poradie záznamu v logu) sú generované serverom, preto sa
    // aliasujú kontextovým fragmentom `"kľúč": hodnota` — holý malý
    // number by v stringovej náhrade pomlel ostatné hodnoty odpovede.
    // Re-read asercie `sorted_keys` vs `want["klice"]` sú nadbytočné:
    // valued fixtura + bajt-by-bajt porovnanie `write_or_compare` ich
    // nahrádzajú.
    let item = &body["items"][0];
    let created_by = item["created_by"].as_str().expect("created_by retazec").to_string();
    let ts_frag = format!("\"created_ts\": {}", item["created_ts"]);
    let seq_frag = format!("\"created_seq\": {}", item["created_seq"]);
    let ids: Vec<(&str, &str)> = vec![
        (account_id.as_str(), "<account_id>"),
        (created_by.as_str(), "<created_by>"),
        (ts_frag.as_str(), "\"created_ts\": \"<created_ts>\""),
        (seq_frag.as_str(), "\"created_seq\": \"<created_seq>\""),
    ];
    write_or_compare("plans_list.json", &normalize_json(&body, &ids));
}

/// **Zlé filtre majú menovaný kód, nie 422 fallback** (nadväzuje na
/// `zly_filter_planov_ma_kod_nie_fallback`): `account_id_format`,
/// `invalid_cursor`, `invalid_limit` — všetky 400 a ich obálky pinujú
/// fixtúry `error_account_id_format.json`, `error_invalid_cursor.json`,
/// `error_invalid_limit.json`.
#[tokio::test]
async fn fixtura_chybovych_obaliek_planov_d69() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _account_id, _owner, token) =
        book_with_account(&app, &shared, "wi195-filter", "EUR").await;

    let (status, r) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/plans?account_id=modre"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "account_id: {r}");
    assert_eq!(r["code"].as_str(), Some("account_id_format"), "{r}");
    write_or_compare("error_account_id_format.json", &r);

    let (status, r) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/plans?after_seq=abc"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "cursor: {r}");
    assert_eq!(r["code"].as_str(), Some("invalid_cursor"), "{r}");
    write_or_compare("error_invalid_cursor.json", &r);

    let (status, r) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/plans?limit=vec"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "limit: {r}");
    assert_eq!(r["code"].as_str(), Some("invalid_limit"), "{r}");
    write_or_compare("error_invalid_limit.json", &r);
}

/// **Zmluva behu scheduleru (D-69):** `reference` z tela je 400
/// `invalid_reference` (fixtúra `error_invalid_reference.json` — WI 59,
/// blocker 1 z review #2269) a telo bez nej je 200 report, ktorého kľúče
/// pinuje `plans_run.json`. Report meria aj strojové
/// `signed_by = plan_create_author` (nit z review #2269: termíny podpisuje
/// autor `plan_create`, nie spúšťač) a `plans = 1`; `reference`/`until` sú
/// dnešok uzla, preto fixtúra pinuje tvar, nie dátum.
#[tokio::test]
async fn fixtura_run_reportu_d69() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, account_id, owner, token) =
        book_with_account(&app, &shared, "wi195-run", "EUR").await;
    put_plan(
        &shared,
        &owner,
        &book_id,
        "0a0a0a0a-0a0a-4a0a-8a0a-0a0a0a0a0102",
        "f2a2f2a2-f2a2-4f2a-8f2a-f2a2f2a2f202",
        &account_id,
        "50.00",
        "EUR",
    )
    .await;

    // referencia nie je vstup živej cesty → 400 s menovaným kódom
    let (status, r) = run(
        &app,
        &book_id,
        &token,
        json!({"reference": "2025-01-01", "horizon_days": 366}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "minula reference: {r}");
    assert_eq!(r["code"].as_str(), Some("invalid_reference"), "{r}");
    write_or_compare("error_invalid_reference.json", &r);

    // telo bez reference → 200 report; kotva = dnešok uzla
    let (status, report) = run(&app, &book_id, &token, json!({})).await;
    assert_eq!(status, StatusCode::OK, "beh: {report}");
    assert_eq!(report["plans"], json!(1), "jeden aktívny plán: {report}");
    assert_eq!(
        report["signed_by"],
        json!("plan_create_author"),
        "termíny podpisuje autor plan_create: {report}"
    );
    assert!(
        report["errors"].as_array().is_some_and(|e| e.is_empty()),
        "EUR plán na EUR účet nesmie v behu padnúť: {report}"
    );

    // **WI 430 (D-35/D-37): valued fixtúra** — `reference`/`until` je
    // dnesok uzla (doc-comment vyššie), preto idú ako `<placeholders>`;
    // zvyšok reportu (`plans`, `generated`, `already_applied`, `signed_by`,
    // `errors`) sú deterministické hodnoty tohto testu a fixtúra ich pinuje
    // v reálnej hodnote aj s typom.
    let reference = report["reference"].as_str().expect("reference retazec").to_string();
    let until = report["until"].as_str().expect("until retazec").to_string();
    let ids: &[(&str, &str)] = &[
        (reference.as_str(), "<reference>"),
        (until.as_str(), "<until>"),
    ];
    write_or_compare("plans_run.json", &normalize_json(&report, ids));
}

// --- WI 408, krok 1: aditívne minor jednotky vo výpise plánov ---------------

/// Účet v knihe navyše (popri účte z `book_with_account`). Meny sa volia
/// pre **rôzne mierky**: JPY má ISO mierku 0, KWD mierku 3 — nie EUR,
/// pretože účet s mierkou 2 by test prešiel aj keby handler dosadil tichú
/// `2`, ktorú D-35/D-75 zakazujú.
async fn create_account(
    app: &axum::Router,
    book_id: &str,
    token: &str,
    name: &str,
    currency: &str,
) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(token),
        Some(json!({"name": name, "type": "checking", "currency": currency})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "účet {currency}: {resp}");
    resp["account_id"].as_str().expect("account_id").to_string()
}

/// Položka výpisu podľa `plan_id`. Poradie items je deterministické
/// (`scan_active_plans` triedi BTreeMapom po `plan_id`), ale hľadáme menom,
/// aby tvrdenie nezáviselo od poradia.
fn item_for<'a>(body: &'a Value, plan_id: &str) -> &'a Value {
    body["items"]
        .as_array()
        .expect("items je pole")
        .iter()
        .find(|i| i["plan_id"] == json!(plan_id))
        .unwrap_or_else(|| panic!("plan {plan_id} nie je vo výpise: {body}"))
}

/// Očakávaná hodnota **doménovým prekladom** (`Money::from_decimal_rounded`
/// na mierke účtu), nie aritmetikou testu — test teda dokazuje, že drôt
/// nesie to isté čo doména. Tvrdenie o mierke je súčasťou helpera: ak by
/// doména nemala JPY 0 / KWD 3, test nemá čo dokazovať a musí padnúť.
fn domain_minor(text: &str, currency: &str, scale: u8) -> String {
    let cur = finance_dom::Currency::iso(currency).expect("ISO 4217 kód");
    assert_eq!(cur.scale, scale, "{currency}: doménová mierka nie je {scale}");
    let dec = finance_dom::rate_from_text(text).expect("kanonický desatinný text");
    finance_dom::Money::from_decimal_rounded(dec, &cur)
        .expect("doménový preklad sumy")
        .amount_minor
        .to_string()
}

/// **WI 408, krok 1 (rozhodnutie riaditeľa #4837:** „plány na
/// `amount_minor` + `currency_scale`, **aditívne**“). Tri mierky v jednej
/// knihe (EUR 2, JPY 0, KWD 3) preto, aby test nemohol prejsť náhodou:
/// tichá `2` v handlerovi (mutácia (a)) zčervenie na JPY aj KWD, JSON
/// číslo miesto reťazca (mutácia (b)) zčervenie na reťazcovom tvrdení.
/// `amount` ostáva s tou istou hodnotou — aditivita je tvrdenie o ňom.
#[tokio::test]
async fn plans_list_aditivne_minor_jednotky_d35() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, eur_account, owner, token) =
        book_with_account(&app, &shared, "wi408-minor", "EUR").await;
    let jpy_account = create_account(&app, &book_id, &token, "JPY účet", "JPY").await;
    let kwd_account = create_account(&app, &book_id, &token, "KWD účet", "KWD").await;

    put_plan(
        &shared,
        &owner,
        &book_id,
        "0a0a0a0a-0a0a-4a0a-8a0a-0a0a0a0a0201",
        "f4a4f4a4-f4a4-4f4a-8f4a-f4a4f4a4f401",
        &eur_account,
        "20.00",
        "EUR",
    )
    .await;
    put_plan(
        &shared,
        &owner,
        &book_id,
        "0a0a0a0a-0a0a-4a0a-8a0a-0a0a0a0a0202",
        "f4a4f4a4-f4a4-4f4a-8f4a-f4a4f4a4f402",
        &jpy_account,
        "20",
        "JPY",
    )
    .await;
    put_plan(
        &shared,
        &owner,
        &book_id,
        "0a0a0a0a-0a0a-4a0a-8a0a-0a0a0a0a0203",
        "f4a4f4a4-f4a4-4f4a-8f4a-f4a4f4a4f403",
        &kwd_account,
        "20.000",
        "KWD",
    )
    .await;

    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/plans"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "list: {body}");
    assert_eq!(body["count"], json!(3), "tri plány v jednej knihe: {body}");

    for (plan_id, currency, amount, scale, expected) in [
        ("f4a4f4a4-f4a4-4f4a-8f4a-f4a4f4a4f401", "EUR", "20.00", 2u8, "2000"),
        ("f4a4f4a4-f4a4-4f4a-8f4a-f4a4f4a4f402", "JPY", "20", 0u8, "20"),
        ("f4a4f4a4-f4a4-4f4a-8f4a-f4a4f4a4f403", "KWD", "20.000", 3u8, "20000"),
    ] {
        let item = item_for(&body, plan_id);
        // **aditivita:** starý kľúč žije ďalej a s tou istou hodnotou
        assert_eq!(
            item["amount"],
            json!(amount),
            "aditivita: kľúč `amount` ostáva ({currency}): {body}"
        );
        // D-35: najmenšie jednotky idú reťazec, nikdy JSON číslo
        assert!(
            item["amount_minor"].is_string(),
            "amount_minor je reťazec ({currency}): {item}"
        );
        assert_eq!(
            item["amount_minor"],
            json!(expected),
            "{amount} pri mierke {scale} ({currency}) je {expected} najmenších jednotiek: {item}"
        );
        // drôt = doménový preklad, nie vlastná aritmetika tohto testu
        assert_eq!(
            item["amount_minor"].as_str().unwrap(),
            domain_minor(amount, currency, scale).as_str(),
            "drôt sa nerovná doménovému prekladu {amount} pri mierke {scale} ({currency})"
        );
        // mierka je mierka **účtu**: tichá `2` by zlyhala na JPY (0) aj KWD (3)
        assert!(
            item["currency_scale"].is_number(),
            "currency_scale je číslo ({currency}): {item}"
        );
        assert_eq!(
            item["currency_scale"],
            json!(scale),
            "currency_scale = `currency_scale` účtu {currency}, nie tichá 2: {item}"
        );
    }
}

