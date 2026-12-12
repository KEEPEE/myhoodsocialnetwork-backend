#![cfg(feature = "module-finance")]
//! **WI 168 (MYHSN-80):** operácia `category_update` — premenovanie kategórie.
//!
//! Karta: „operáciu rename kategórie uzol nepozná — `CATEGORY_OP_TYPES`
//! obsahuje len create/move, žiadna REST route na premenovanie neexistuje.
//! FE sa zachoval korektne: hlasne povie preloženú vetu a **nepošle nič**.“
//!
//! Čo tento súbor dokazuje (každý test má fixtúru, bez ktorej by falošne
//! prešiel):
//! - **rename mení len `name`:** `category_id`, `path` aj `depth` ostávajú
//!   nedotknuté — materializovaná cesta je z ID, nie z mien, a to je celá
//!   pointa, prečo rename nepotrebuje migráciu ani prepočet podstromu;
//! - **peniaze sa nehýbu:** agregácia podstromu dá pred rename a po ňom
//!   **tý istý** súčet (test meria obe čísla, nie len status);
//! - **D-64, nie ticho:** neznámy kľúč (preklep `nmae`) a `expected_version`
//!   (ktorý `fin_category` nemá) idú na 422 `unknown_field`, nie na 200;
//! - **#1788 (rozhodnutie riaditeľa):** nová stráž platí len na živej ceste —
//!   replay a rebuild prijímajú, čo kedy bolo prijaté;
//! - **D-35:** rebuild z logu dá ten istý strom s premenovaným menom;
//! - **matica rolí:** Vlastník/Správca áno, Účtovník/Čitateľ nie;
//! - **D-69 / D-74:** fixtúra odpovede sedí so živou odpoveďou a request
//!   fixtúra sa prehráva proti skutočnému handleru.
//!
//! Vzor harnessu: `finance_wi56_categories.rs` — pomôcky sú zámerne identické.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance;
use node::store::Store;
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi56_categories.rs`) -------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi168-test-media")),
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

/// Založ knihu RESTom; vráti `(book_id, owner_id, owner_token)`.
async fn book(
    app: &axum::Router,
    shared: &SharedStore,
    name: &str,
) -> (String, [u8; 32], String) {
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
        owner_id,
        token,
    )
}

/// Kniha s jedným účtom. Transakcia potrebuje účet — bez neho by test
/// agregácie nemal čo sčítať a prešiel by falošne na nule.
async fn book_with_account(
    app: &axum::Router,
    shared: &SharedStore,
    name: &str,
) -> (String, String, String, String, String) {
    let (book_id, _owner, token) = book(app, shared, name).await;
    let txns = format!("/m/finance/books/{book_id}/transactions");
    let cats = format!("/m/finance/books/{book_id}/categories");
    let (_s, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(&token),
        Some(json!({"name": "Účet", "type": "checking", "currency": "EUR"})),
    )
    .await;
    let acc = body["account_id"].as_str().unwrap().to_string();
    (book_id, token, acc, txns, cats)
}

/// Vytvor kategóriu RESTom a vráti jej `category_id`.
async fn make_category(
    app: &axum::Router,
    token: &str,
    cats: &str,
    name: &str,
    parent_id: Option<&str>,
) -> String {
    let mut body = json!({"name": name, "kind": "expense"});
    if let Some(p) = parent_id {
        body["parent_id"] = json!(p);
    }
    let (status, resp) = call(app, Method::POST, cats, Some(token), Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "kategoria {name}: {resp}");
    resp["category_id"].as_str().unwrap().to_string()
}

/// Vytvor transakciu s kategóriou a vráti `tx_id`.
async fn make_txn(
    app: &axum::Router,
    token: &str,
    txns: &str,
    acc: &str,
    date: &str,
    amount: &str,
    category_id: &str,
) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        txns,
        Some(token),
        Some(json!({"account_id": acc, "date": date, "amount": amount, "category_id": category_id})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "transakcia {amount}: {resp}");
    resp["tx_id"].as_str().unwrap().to_string()
}

/// **WI 168:** premenovanie RESTom; vráti `(status, telo)`.
async fn rename(
    app: &axum::Router,
    token: &str,
    cats: &str,
    category_id: &str,
    body: Value,
) -> (StatusCode, Value) {
    call(
        app,
        Method::PUT,
        &format!("{cats}/{category_id}"),
        Some(token),
        Some(body),
    )
    .await
}

fn q_text(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> Option<String> {
    let s = shared.lock().unwrap_or_else(|e| e.into_inner());
    s.read_conn()
        .query_row(sql, p, |r| r.get::<_, String>(0))
        .ok()
}

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap_or_else(|e| e.into_inner());
    s.read_conn()
        .query_row(sql, p, |r| r.get::<_, i64>(0))
        .unwrap_or(-1)
}

fn uid(i: u32) -> String {
    format!("{:08x}-0e84-41d4-a716-446655{:06x}", i, i)
}

// --- 1) jádro: mení sa meno, nie strom --------------------------------------

#[tokio::test]
async fn wi168_rename_premenuje_meno_a_nesiahne_na_id_cestu_hlbku() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _o, token) = book(&app, &shared, "wi168-core").await;
    let cats = format!("/m/finance/books/{book_id}/categories");

    let root = make_category(&app, &token, &cats, "Domy", None).await;
    let child = make_category(&app, &token, &cats, "Opravy", Some(&root)).await;

    let pred_path = q_text(
        &shared,
        "SELECT path FROM fin_category WHERE book_id=?1 AND category_id=?2",
        &[&book_id, &child],
    )
    .unwrap();
    assert_eq!(pred_path, format!("/{root}/{child}/"), "pred: materializovaná cesta");

    let (status, body) = rename(&app, &token, &cats, &child, json!({"name": "Opravy a servis"})).await;
    assert_eq!(status, StatusCode::OK, "rename: {body}");

    let po = q_text(
        &shared,
        "SELECT name FROM fin_category WHERE book_id=?1 AND category_id=?2",
        &[&book_id, &child],
    )
    .unwrap();
    assert_eq!(po, "Opravy a servis", "meno sa MUSÍ zmeniť");

    // **Jadro karty:** meno nie je súčasť cesty, takže strom ostáva identický.
    let po_path = q_text(
        &shared,
        "SELECT path FROM fin_category WHERE book_id=?1 AND category_id=?2",
        &[&book_id, &child],
    )
    .unwrap();
    assert_eq!(po_path, pred_path, "rename NESMIE meniť materializovanú cestu");
    assert_eq!(
        q_i64(
            &shared,
            "SELECT depth FROM fin_category WHERE book_id=?1 AND category_id=?2",
            &[&book_id, &child]
        ),
        2,
        "rename NESMIE meniť hĺbku"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_category WHERE book_id=?1",
            &[&book_id]
        ),
        2,
        "rename NESMIE vytvoriť ani zmazať riadok (nie je to create+mazanie)"
    );

    // výpis stromu ukazuje nové meno (FE kreslí tento zoznam; kľúč je `items`,
    // nie `categories` — zmluva v `contracts/finance/categories_list.json`)
    let (status, list) = call(&app, Method::GET, &cats, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "list: {list}");
    let rows = list["items"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "výpis musí mať obe kategórie: {list}");
    assert_eq!(list["count"].as_i64(), Some(2), "kľúč `count` je zmluva: {list}");
    let r = rows
        .iter()
        .find(|x| x["category_id"].as_str() == Some(&child))
        .unwrap_or_else(|| panic!("kategória {child} nie je vo výpise: {list}"));
    assert_eq!(r["name"].as_str(), Some("Opravy a servis"));
    assert_eq!(r["path"].as_str(), Some(pred_path.as_str()));
}

// --- 2) peniaze: agregácia sa nesmie hýbať ----------------------------------

#[tokio::test]
async fn wi168_rename_nemeni_agregaciu_podstromu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_book_id, token, acc, txns, cats) = book_with_account(&app, &shared, "wi168-agreg").await;

    let root = make_category(&app, &token, &cats, "Doprava", None).await;
    let child = make_category(&app, &token, &cats, "Palivo", Some(&root)).await;
    make_txn(&app, &token, &txns, &acc, "2026-07-05", "45.00", &child).await;
    make_txn(&app, &token, &txns, &acc, "2026-07-06", "12.50", &child).await;

    let agg_url = format!("{cats}/{root}/aggregate");
    let (status, pred) = call(&app, Method::GET, &agg_url, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "agregácia pred: {pred}");

    let (status, _b) = rename(&app, &token, &cats, &child, json!({"name": "Palivo nafta"})).await;
    assert_eq!(status, StatusCode::OK, "rename: {_b}");

    let (status, po) = call(&app, Method::GET, &agg_url, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "agregácia po: {po}");

    // Karta F18e: agregácia ide po **ceste**, nie po mene. Ak by rename siahol
    // na cestu, tieto čísla sa rojdú.
    for k in ["tx_count", "tx_total", "split_count", "split_total", "total"] {
        assert_eq!(
            po[k], pred[k],
            "rename zmenil agregáciu na kľúči `{k}`: pred={pred} po={po}"
        );
    }
    // Fixtúra musí mať skutočné peniaze, inak test nerozhoduje.
    assert_eq!(pred["tx_count"].as_i64(), Some(2), "dve transakcie v podstromu");
    assert_eq!(pred["tx_total"].as_i64(), Some(5750), "45.00 + 12.50 = 5750 minor units (D-35)");
}

// --- 3) 404: premenovať niečo, čo nie je ------------------------------------

#[tokio::test]
async fn wi168_rename_neexistujucej_kategorie_404_category_not_found() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _o, token) = book(&app, &shared, "wi168-404").await;
    let cats = format!("/m/finance/books/{book_id}/categories");
    let duch = uid(0x1680);

    let (status, body) = rename(&app, &token, &cats, &duch, json!({"name": "Duch"})).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "neexistujúca kategória: {body}");
    assert_eq!(body["code"].as_str(), Some("category_not_found"), "strojový kód: {body}");

    // **D-35:** odmietnutá operácia MUSÍ ostať mimo logu — inak by rebuild
    // videl operáciu, ktorú projekcia nereflektuje.
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_category WHERE book_id=?1 AND category_id=?2",
            &[&book_id, &duch]
        ),
        0,
        "odmietnutý rename nesmie nič zapísať do projekcie"
    );
}

// --- 4) meno: rovnaké pravidlá ako pri create (D-37) ------------------------

#[tokio::test]
async fn wi168_meno_prazdne_len_medzery_riadiaci_znak_a_201_znakov_400() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _o, token) = book(&app, &shared, "wi168-name").await;
    let cats = format!("/m/finance/books/{book_id}/categories");
    let c = make_category(&app, &token, &cats, "Pôvodné", None).await;

    let dvesto1 = "x".repeat(201);
    for (popis, hodnota) in [
        ("prázdne meno", ""),
        ("len medzery", "    "),
        ("riadiaci znak", "Riadok1\nRiadok2"),
        ("201 znakov > MAX_NAME 200", dvesto1.as_str()),
    ] {
        let (status, body) = rename(&app, &token, &cats, &c, json!({"name": hodnota})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{popis}: {body}");
        assert_eq!(
            body["code"].as_str(),
            Some("category_name"),
            "{popis}: kód category_name, nie všeobecné rejected"
        );
    }

    // 200 znakov je hranica **vrátane** — test bez nej by nepoznal, či
    // stráž používa `<` alebo `<=`.
    let dvesto = "y".repeat(200);
    let (status, body) = rename(&app, &token, &cats, &c, json!({"name": &dvesto})).await;
    assert_eq!(status, StatusCode::OK, "200 znakov je platných: {body}");

    // meno sa nesmie zmeniť ani pri jednom odmietnutí
    let meno = q_text(
        &shared,
        "SELECT name FROM fin_category WHERE book_id=?1 AND category_id=?2",
        &[&book_id, &c],
    )
    .unwrap();
    assert_eq!(meno, dvesto, "po odmietnutiach ostáva posledná platná hodnota");
}

// --- 5) D-64: preklep v kľúči nesmie skončiť ako úspech ---------------------

#[tokio::test]
async fn wi168_nezname_pole_422_unknown_field_a_nemeni_nic() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _o, token) = book(&app, &shared, "wi168-unknown").await;
    let cats = format!("/m/finance/books/{book_id}/categories");
    let c = make_category(&app, &token, &cats, "Jedlo", None).await;

    // `nmae` — klasický preklep. Bez `deny_unknown_fields` by uzol odpovedal
    // 200 a klient by si odniesol, že meno sa zmenilo.
    let (status, body) = rename(&app, &token, &cats, &c, json!({"nmae": "Jedlo a pitie"})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "preklep v kľúči: {body}");
    assert_eq!(body["code"].as_str(), Some("unknown_field"), "strojový kód: {body}");
    assert!(
        body["error"].as_str().unwrap_or("").contains("name"),
        "hláška menuje očakávané pole, aby preklep dal zmysel: {body}"
    );

    let meno = q_text(
        &shared,
        "SELECT name FROM fin_category WHERE book_id=?1 AND category_id=?2",
        &[&book_id, &c],
    )
    .unwrap();
    assert_eq!(meno, "Jedlo", "odmietnutý dopyt nesmie meniť projekciu");
}

// --- 6) D-64 asymetria: expected_version tu nie je a nesmie sa prijať -------

#[tokio::test]
async fn wi168_expected_version_sa_prijat_nedostane_422() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _o, token) = book(&app, &shared, "wi168-ver").await;
    let cats = format!("/m/finance/books/{book_id}/categories");
    let c = make_category(&app, &token, &cats, "Oblečenie", None).await;

    // `fin_category` **nemá** stĺpec verzie. Prijať `expected_version` a
    // neporovnávať ho by bola tá istá tichá lživosť, ktorú #1730 opravila pri
    // `txn_update` — klient by veril, že je chránený voči strate zápisu.
    let (status, body) = rename(
        &app,
        &token,
        &cats,
        &c,
        json!({"name": "Oblečenie a obuv", "expected_version": 3}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "expected_version: {body}");
    assert_eq!(body["code"].as_str(), Some("unknown_field"), "strojový kód: {body}");

    let meno = q_text(
        &shared,
        "SELECT name FROM fin_category WHERE book_id=?1 AND category_id=?2",
        &[&book_id, &c],
    )
    .unwrap();
    assert_eq!(meno, "Oblečenie", "odmietnutie musí byť úplné");
}

// --- 7) matica rolí ---------------------------------------------------------

#[tokio::test]
async fn wi168_matica_rol_ucetnik_a_citatel_nesmu_premenovat() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _acc, _txns, cats) = book_with_account(&app, &shared, "wi168-roles").await;
    let c = make_category(&app, &token, &cats, "Zábava", None).await;

    for role in ["reader", "accountant", "member"] {
        let user = format!("wi168-{role}");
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

        let (status, body) = rename(&app, &tok, &cats, &c, json!({"name": format!("cez-{role}")})).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{role} NESMIE premenovať: {body}");
        assert_eq!(body["code"].as_str(), Some("not_manager"), "{role}: {body}");
    }

    // Správca áno — slovník kategórií spravuje Vlastník/Správca (dok 1018 §4).
    let (_id, mgr) = make_session(&shared, "wi168-manager", &[]);
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&token),
        Some(json!({"account": "wi168-manager", "role": "manager"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "manager: {body}");
    let (status, body) = rename(&app, &mgr, &cats, &c, json!({"name": "Zábava a kultúra"})).await;
    assert_eq!(status, StatusCode::OK, "manager smie premenovať: {body}");

    // Čitateľ čítať smie — rename mu nezavrel výpis stromu.
    let (_id, reader) = make_session(&shared, "wi168-reader2", &[]);
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&token),
        Some(json!({"account": "wi168-reader2", "role": "reader"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "reader2: {body}");
    let (status, body) = call(&app, Method::GET, &cats, Some(&reader), None).await;
    assert_eq!(status, StatusCode::OK, "reader smie čítať strom: {body}");
}

// --- 8) #1788: stráž platí len na živej ceste -------------------------------

#[test]
fn wi168_ziva_cesta_odmieta_replay_a_rebuild_prijimaju() {
    let book = uid(0x1681);
    let cat = uid(0x1682);
    let obalka = |extra: Option<(&str, Value)>| -> String {
        let mut data = Map::new();
        data.insert("category_id".into(), json!(cat));
        data.insert("name".into(), json!("Nové meno"));
        if let Some((k, v)) = extra {
            data.insert(k.into(), v);
        }
        json!({
            "op_id": uid(0x1683),
            "type": "category_update",
            "book_id": book,
            "ts": 1_700_003_000i64,
            "by": "cc".repeat(32),
            "data": Value::Object(data),
        })
        .to_string()
    };

    // (1) korektná operácia prejde v **oboch** režimoch — inak by nasledujúce
    //     dve tvrdenia padlo na niečom úplne inom a test by nerozhodoval.
    for mode in [finance::ParseMode::Live, finance::ParseMode::Replay] {
        finance::parse_op_in(&obalka(None), mode)
            .unwrap_or_else(|e| panic!("korektná operácia musí prejsť v režime {mode:?}: {}", e.reason));
    }

    // (2) živá cesta odmietne kľúč, ktorý táto operácia nikdy nemala.
    {
        let zle = obalka(Some(("kind", json!("income"))));
        let e = match finance::parse_op(&zle) {
            Ok(_) => panic!("živá cesta MUSÍ odmietnuť neznámy kľúč — inak je oprava len prepísanie režimu"),
            Err(e) => e,
        };
        assert!(
            e.reason.contains("unknown_field"),
            "hlavička `unknown_field:` je zdroj 422: {}",
            e.reason
        );
        assert!(
            e.reason.contains("category_id, name"),
            "hláška menuje povolené kľúče: {}",
            e.reason
        );
    }

    // (3) **rozhodnutie riaditeľa #1788:** replay a rebuild idú pôvodným
    //     správaním. Logy a archívy na uzloch používateľov nevidíme, takže
    //     nová validácia sa nesmie aplikovať spätne — uzol, ktorý by dnes
    //     odmietol vlastný starší log, by používateľa pripravil o knihu.
    for (k, v) in [
        ("kind", json!("income")),
        ("expected_version", json!(2)),
        ("poznamka", json!("historické pole")),
    ] {
        let ok = finance::parse_op_in(&obalka(Some((k, v))), finance::ParseMode::Replay)
            .unwrap_or_else(|e| panic!("replay MUSÍ prijať kľúč `{k}`: {}", e.reason));
        assert_eq!(ok.op_type, "category_update", "replay: {k}");
    }
}

// --- 9) D-35: rebuild z logu dá ten istý strom s novým menom ----------------

#[tokio::test]
async fn wi168_rebuild_z_logu_dava_ten_isty_strom_s_premenovanym_menom() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _acc, _txns, cats) = book_with_account(&app, &shared, "wi168-rebuild").await;

    let root = make_category(&app, &token, &cats, "Starý koreň", None).await;
    let child = make_category(&app, &token, &cats, "Staré dieťa", Some(&root)).await;
    let (status, b) = rename(&app, &token, &cats, &child, json!({"name": "Nové dieťa"})).await;
    assert_eq!(status, StatusCode::OK, "rename: {b}");
    let (status, b) = rename(&app, &token, &cats, &root, json!({"name": "Nový koreň"})).await;
    assert_eq!(status, StatusCode::OK, "rename koreňa: {b}");

    let live = {
        let s = shared.lock().unwrap_or_else(|e| e.into_inner());
        finance::book_checksum(s.read_conn(), &book_id).unwrap()
    };
    {
        let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
        finance::rebuild_projection(&mut s, &book_id).unwrap();
    }
    let rebuilt = {
        let s = shared.lock().unwrap_or_else(|e| e.into_inner());
        finance::book_checksum(s.read_conn(), &book_id).unwrap()
    };
    assert_eq!(rebuilt, live, "rebuild musí zopakovať aj rename (checksum súčtu)");
    assert_eq!(
        q_text(
            &shared,
            "SELECT name FROM fin_category WHERE book_id=?1 AND category_id=?2",
            &[&book_id, &child]
        )
        .unwrap(),
        "Nové dieťa",
        "po rebuildu musí strom niesť premenované meno (rename je v logu, nie len v projekcii)"
    );
    assert_eq!(
        q_text(
            &shared,
            "SELECT path FROM fin_category WHERE book_id=?1 AND category_id=?2",
            &[&book_id, &child]
        )
        .unwrap(),
        format!("/{root}/{child}/"),
        "cesta ostáva z ID — rebuild ju počíta z logu rovnako"
    );
}

// --- 10) hygiena rúty: PUT nepatrí na move cestu a naopak -------------------

#[tokio::test]
async fn wi168_put_nieje_na_move_ceste_a_post_nieje_na_ceste_zdroja() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _o, token) = book(&app, &shared, "wi168-routa").await;
    let cats = format!("/m/finance/books/{book_id}/categories");
    let c = make_category(&app, &token, &cats, "Routa", None).await;

    // `PUT …/categories/{c}/move` — metóda na tejto ceste nie je; 405, nie
    // 404 (zdroj existuje) a nie tichý úspech.
    let (status, _b) = call(
        &app,
        Method::PUT,
        &format!("{cats}/{c}/move"),
        Some(&token),
        Some(json!({"name": "X"})),
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "PUT na move ceste: {_b}");

    // `POST …/categories/{c}` — zdroj neprijíma create; 405.
    let (status, _b) = call(
        &app,
        Method::POST,
        &format!("{cats}/{c}"),
        Some(&token),
        Some(json!({"name": "X"})),
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "POST na ceste zdroja: {_b}");

    // a skutočná cesta funguje — test by inak prešiel aj na preklepe v URI
    let (status, b) = rename(&app, &token, &cats, &c, json!({"name": "Routa sedí"})).await;
    assert_eq!(status, StatusCode::OK, "rename: {b}");
}

// --- 11) D-69: fixtúra odpovede sedí so živou odpoveďou ---------------------

#[tokio::test]
async fn wi168_fixtura_rename_drzi_zivu_odpoved() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _o, token) = book(&app, &shared, "wi168-fixture").await;
    let cats = format!("/m/finance/books/{book_id}/categories");
    let c = make_category(&app, &token, &cats, "Fixtúra", None).await;

    let (status, ziva) = rename(&app, &token, &cats, &c, json!({"name": "Fixtúra v2"})).await;
    assert_eq!(status, StatusCode::OK, "rename: {ziva}");

    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/finance/category_rename.json");
    let raw = std::fs::read_to_string(&p)
        .unwrap_or_else(|e| panic!("fixtúra {} musí existovať (D-69): {e}", p.display()));
    let fx: Value = serde_json::from_str(&raw).expect("platný JSON fixtúry");

    // kľúče fixtúry = kľúče živej odpovede, presne (D-69: fixtúra je zmluva)
    let ocakavane: Vec<&str> = fx["klice"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    let zite: Vec<&str> = ziva.as_object().unwrap().keys().map(|s| s.as_str()).collect();
    assert_eq!(
        zite.len(),
        ocakavane.len(),
        "počet kľúčov sedí: fixtúra={ocakavane:?} živá={zite:?}"
    );
    for k in &ocakavane {
        assert!(
            zite.contains(k),
            "fixtúra sľubuje kľúč `{k}`, živá odpoveď ho nemá: {ziva}"
        );
    }

    // typy: `seq` integer, `record_hash` hex 64, `op_id` uuid
    assert!(ziva["seq"].is_i64(), "seq musí byť integer: {ziva}");
    let hash = ziva["record_hash"].as_str().unwrap_or("");
    assert_eq!(hash.len(), 64, "record_hash je hex 64 znakov: {hash}");
    assert!(
        hash.chars().all(|c| c.is_ascii_hexdigit()),
        "record_hash hex: {hash}"
    );
    let op = ziva["op_id"].as_str().unwrap_or("");
    assert_eq!(op.len(), 36, "op_id je uuid: {op}");

    // status z fixtúry = zmeraný status
    assert_eq!(fx["status"].as_i64(), Some(200), "fixtúra píše status 200");
}

// --- 12) D-74: request fixtúra sa prehráva proti skutočnému handleru --------

#[tokio::test]
async fn wi168_request_fixtury_rename_drzia_skutočný_handler() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/finance/requests/category_rename");
    let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(dir)
        .expect("adresár requests/category_rename musí existovať (D-74)")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().map(|x| x == "json").unwrap_or(false))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "musia existovať request fixtures pre rename");

    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _o, token) = book(&app, &shared, "wi168-reqfx").await;
    let cats = format!("/m/finance/books/{book_id}/categories");
    let c = make_category(&app, &token, &cats, "ReqFix", None).await;

    for path in files {
        let raw = std::fs::read_to_string(&path).expect("čítanie fixtúry");
        let fx: Value = serde_json::from_str(&raw).expect("platný JSON fixtúry");
        assert!(
            fx["field"].is_null(),
            "{}: nepeňažná fixtúra nesmie mať kľúč `field`",
            path.display()
        );
        let pole = fx["pole"]
            .as_str()
            .unwrap_or_else(|| panic!("{}: chýba `pole`", path.display()));
        assert_eq!(pole, "name", "{}: fixtúra menuje pole", path.display());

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
                let (status, body) = rename(&app, &token, &cats, &c, json!({ "name": v })).await;
                assert_eq!(
                    status,
                    StatusCode::OK,
                    "{}[{i}]: platná hodnota {v} zamietnutá: {body}",
                    path.display()
                );
            }
            for inv in case["invalid"]
                .as_array()
                .unwrap_or_else(|| panic!("{}[{i}]: `invalid` musí byť pole", path.display()))
            {
                let (status, body) = rename(&app, &token, &cats, &c, json!({ "name": &inv["value"] })).await;
                let oc = inv["status"].as_i64().unwrap() as u16;
                assert_eq!(
                    status.as_u16(),
                    oc,
                    "{}[{i}]: {} — očakávaný {oc}: {body}",
                    path.display(),
                    inv["dovod"].as_str().unwrap_or("?")
                );
                assert_eq!(
                    body["code"].as_str(),
                    inv["kod"].as_str(),
                    "{}[{i}]: strojový kód sa nezhoduje: {body}",
                    path.display()
                );
            }
        }
    }
}
