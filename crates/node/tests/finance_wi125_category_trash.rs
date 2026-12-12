#![cfg(feature = "module-finance")]
//! **WI 125 (F18e rez 2):** operácia `category_trash` — koš kategórie (D-09).
//!
//! Karta: „vnorené kategórie — chýba `category_trash`; D-36: disable nikdy
//! nemaže, do koša smie len prázdny podstrom, inak hlasné zamietnutie.“
//!
//! Čo tento súbor dokazuje (každý test má fixtúru, bez ktorej by falošne
//! prešiel):
//! - **D-09 hmotne:** koš je UPDATE stĺpca — riadok, `category_id`, `name`,
//!   `path` aj `depth` ostávajú; referencia minulých transakcií nevedie do
//!   nikam a meno zrušenej kategórie nie je navždy spálené;
//! - **D-64, nie ticho:** absencia `trashed_on` je hlasná, zlý formát je
//!   hlasný, neznámy kľúč (`cascade`, `expected_version`) je 422;
//! - **D-09 bez kaskády:** podstrom s deťmi dostane `category_not_empty`
//!   **s počtom**, nie tiché zrušenie N entít jednou operáciou;
//! - **#1788 (rozhodnutie riaditeľa):** stráž platí len na živej ceste —
//!   replay a rebuild prijímajú, čo kedy bolo prijaté;
//! - **D-35:** rebuild z logu dá ten istý strom vrátane koša a súčet sedí
//!   (`FIN_PROJECTION_VERSION` 11 → 12, lebo feed `fin_category` má stĺpec navyše);
//! - **agregácia sa zatiaľ nehýbe** — zámerné; konvencia je otvorená na karte
//!   (dotaz #2041). Test to uzamyká, aby sa nemohla zmeniť „popri ceste“;
//! - **matica rolí:** Vlastník/Správca áno, Účtovník/Člen/Čitateľ nie;
//! - **D-69 / D-74:** fixtúra odpovede sedí so živou odpoveďou a request
//!   fixtúra sa prehráva proti skutočnému handleru.
//!
//! Vzor harnessu: `finance_wi168_category_rename.rs` / `finance_wi56_categories.rs`
//! — pomôcky sú zámerne identické, aby sa dal diff dvoch rezov čítať ako diff.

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

// --- helpery (zhodné s `finance_wi168_category_rename.rs`) -----------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi125-test-media")),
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

fn uid(i: u32) -> String {
    format!("{:08x}-0e84-41d4-a716-446655{:06x}", i, i)
}

// --- koš (WI 125) ----------------------------------------------------------

/// `DELETE …/categories/{c}` — `on` je query parameter, nie telo (kategória
/// nemá vlastný dátum; deň koša sa posiela do operácie, D-35).
async fn trash(
    app: &axum::Router,
    token: &str,
    cats: &str,
    id: &str,
    on: Option<&str>,
) -> (StatusCode, Value) {
    let path = match on {
        Some(d) => format!("{cats}/{id}?on={d}"),
        None => format!("{cats}/{id}"),
    };
    call(app, Method::DELETE, &path, Some(token), None).await
}

/// Skutočný stav riadka v projekcii — **nie** cez API. Dôvod: testuje D-09
/// priamo na stĺpci, o ktorom karta hovorí, a nesmie sa sám sebe opierať.
/// (Pôvodný dôvod z WI 125 — „výpis stromu `trashed_on` nevracia“ — bol
/// **chyba**, nie dizajn: opravuje ju WI 189 a hryzie to test
/// `wi189_kos_v_citani_list_a_detail`. Helper ostáva: pravda je stĺpec,
/// API je len jeho projekcia.)
fn projection_row(
    shared: &SharedStore,
    book_id: &str,
    cat: &str,
) -> (String, Option<String>, i64, String) {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(
            "SELECT name, trashed_on, depth, path FROM fin_category \
             WHERE book_id = ?1 AND category_id = ?2",
            rusqlite::params![book_id, cat],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap()
}

// --- 1) D-09: koš nemaže riadok, meno, cestu ani hĺbku ---------------------

#[tokio::test]
async fn wi125_trash_nemaze_riadok_a_nemeni_cestu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _acc, _txns, cats) = book_with_account(&app, &shared, "wi125-riadok").await;
    let parent = make_category(&app, &token, &cats, "Doprava", None).await;
    let child = make_category(&app, &token, &cats, "Palivo", Some(&parent)).await;

    let pred = projection_row(&shared, &book_id, &child);
    assert_eq!(pred.1, None, "pred zrušením nič v koši nie je");

    let (status, body) = trash(&app, &token, &cats, &child, Some("2026-11-25")).await;
    assert_eq!(status, StatusCode::OK, "prázdny podstrom smie do koša: {body}");

    let po = projection_row(&shared, &book_id, &child);
    assert_eq!(po.0, pred.0, "meno sa nesmie zmeniť (D-36: disable nemaže)");
    assert_eq!(po.2, pred.2, "hĺbka sa nesmie zmeniť");
    assert_eq!(po.3, pred.3, "materiálovaná cesta sa nesmie zmeniť");
    assert_eq!(po.1.as_deref(), Some("2026-11-25"), "trashed_on musí niesť deň z operácie: {po:?}");

    // Riadok **existuje** — to je celý rozdiel oproti DELETE.
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let pocet: i64 = s
        .read_conn()
        .query_row(
            "SELECT COUNT(*) FROM fin_category WHERE book_id = ?1 AND category_id = ?2",
            rusqlite::params![book_id, child],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(pocet, 1, "riadok musí ostať v tabuľke — koš nie je zmazanie");
    drop(s);

    // Rodič sa zrušením dieťaťa nemení.
    let rodic = projection_row(&shared, &book_id, &parent);
    assert_eq!(rodic.1, None, "rodič sa nesám do koša nedostane");
}

// --- 2) D-09 bez kaskády: podstrom = hlasné zamietnutie s počtom -----------

#[tokio::test]
async fn wi125_podstrom_nedostane_kos_hlasny_kod_s_poctom() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _acc, _txns, cats) = book_with_account(&app, &shared, "wi125-kaskada").await;
    let root = make_category(&app, &token, &cats, "Domácnosť", None).await;
    let a = make_category(&app, &token, &cats, "Energie", Some(&root)).await;
    let _b = make_category(&app, &token, &cats, "Voda", Some(&root)).await;
    let _c = make_category(&app, &token, &cats, "Elektrina", Some(&a)).await;

    let (status, body) = trash(&app, &token, &cats, &root, Some("2026-11-25")).await;
    // **409, nie 400:** kategória existuje a dopytu rozumieme — prekáža jej
    // **stav** (má deti). Analógia: `tag_in_use` / `payee_in_use` sú 409.
    assert_eq!(status, StatusCode::CONFLICT, "podstrom nesmie ticho zrušiť: {body}");
    assert_eq!(body["code"].as_str(), Some("category_not_empty"), "{body}");
    // Počet potomkov je súčasťou hlášky — bez neho by klient nevedel, koľko
    // entít mu bráni, a oprava by bola hádanie.
    let err = body["error"].as_str().unwrap_or_default();
    assert!(err.contains('3'), "hláška musí povedať počet podkategórií (3): {err}");

    // Nič sa nestalo — ani root, ani deti.
    assert_eq!(projection_row(&shared, &book_id, &root).1, None, "root nesmie byť v koši");
    assert_eq!(projection_row(&shared, &book_id, &a).1, None, "dieťa nesmie byť v koši");
}

// --- 3) D-64: zlý formát dátumu je hlasný ----------------------------------

#[tokio::test]
async fn wi125_zly_format_datumu_422_rejected() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _acc, _txns, cats) = book_with_account(&app, &shared, "wi125-format").await;
    let c = make_category(&app, &token, &cats, "Knihy", None).await;

    // Žiadna hodnota s medzerou: `?on=2026-11-25 ` nie je platná URI,
    // request by ani neodoslal (`InvalidUriChar`) a test by nemeral uzol.
    for zly in ["2026-11-25T12:00:00", "25.11.2026"] {
        let (status, body) = trash(&app, &token, &cats, &c, Some(zly)).await;
        // **ZMERANÉ, nie želanie:** 422 so strojovým kódom `rejected`.
        // Hlavička „musi byt ISO datum" NIE JE v tabuľke `REJECT_CODES`,
        // takže padne na fallback. Text správny je, kód výpovedný nie je —
        // existujúca medzira (tá istá ako `icon_too_long`), nie chyba tejto
        // karty; evidujem ju samostatne a test uzamyká skutočné správanie.
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "formát {zly:?} musí byť hlasný: {body}");
        assert_eq!(body["code"].as_str(), Some("rejected"), "fallback kód (nezmapovaná hlavička) {zly:?}: {body}");
        let err = body["error"].as_str().unwrap_or_default();
        assert!(err.contains("ISO datum"), "hláška menuje očakávaný formát {zly:?}: {err}");
        assert_eq!(projection_row(&shared, &book_id, &c).1, None, "po odmietnutí nič v koši nie je ({zly:?})");
    }
}

// --- 3b) ZMERANÉ správanie: `?on=` prázdne = dnes v UTC -------------------

/// Prázdna hodnota query `on` **nie je** odmietnutie: `ListQuery::expected_on()`
/// ju vyfiltruje a handler doplní dnešok v UTC — tá istá cesta ako
/// `trash_account`. Test to uzamyká tak, ako to je, lebo fixtúra by inak
/// klamala (prázdny reťazec by skončil medzi neplatnými hodnotami, ktoré
/// uzol naozaj odmieta). Spornosť (D-64: explicitne prázdna hodnota ticho
/// znamená „dnes") rieši samostatná karta — na tejto sa správanie nemení,
/// lebo by to zmenilo aj koš účtov.
#[tokio::test]
async fn wi125_prazdne_on_dnes_v_utc() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _acc, _txns, cats) = book_with_account(&app, &shared, "wi125-dnes").await;
    let c = make_category(&app, &token, &cats, "Dočasné", None).await;

    let (status, body) = trash(&app, &token, &cats, &c, Some("")).await;
    assert_eq!(status, StatusCode::OK, "prázdne `on` nie je chyba (zmerané): {body}");

    let dnes: String = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.read_conn()
            .query_row("SELECT date('now')", [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(projection_row(&shared, &book_id, &c).1.as_deref(), Some(dnes.as_str()), "fallback je dnes v UTC ({dnes})");
}

// --- 4) matica rolí --------------------------------------------------------

#[tokio::test]
async fn wi125_matica_rol_ucetnik_a_citatel_nesmu_zrusit() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _acc, _txns, cats) = book_with_account(&app, &shared, "wi125-roles").await;
    let c = make_category(&app, &token, &cats, "Zábava", None).await;

    for role in ["reader", "accountant", "member"] {
        let user = format!("wi125-{role}");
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

        let (status, body) = trash(&app, &tok, &cats, &c, Some("2026-11-25")).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{role} NESMIE zrušiť: {body}");
        assert_eq!(body["code"].as_str(), Some("not_manager"), "{role}: {body}");
    }
    assert_eq!(projection_row(&shared, &book_id, &c).1, None, "odmietnutie nesmie nič zmeniť");

    // Správca áno — slovník kategórií spravuje Vlastník/Správca (dok 1018 §4).
    let (_id, mgr) = make_session(&shared, "wi125-manager", &[]);
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&token),
        Some(json!({"account": "wi125-manager", "role": "manager"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "manager: {body}");
    let (status, body) = trash(&app, &mgr, &cats, &c, Some("2026-11-25")).await;
    assert_eq!(status, StatusCode::OK, "manager smie zrušiť: {body}");
}

// --- 5) agregácia sa zatiaľ nehýbe (otvorená konvencia, dotaz #2041) -------

#[tokio::test]
async fn wi125_trash_zatial_nemeni_agregaciu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, acc, txns, cats) = book_with_account(&app, &shared, "wi125-agregacia").await;
    let c = make_category(&app, &token, &cats, "Potraviny", None).await;
    make_txn(&app, &token, &txns, &acc, "2026-01-10", "45.00", &c).await;
    make_txn(&app, &token, &txns, &acc, "2026-02-11", "12.50", &c).await;

    let agg = format!("/m/finance/books/{book_id}/categories/{c}/aggregate");
    let (s1, pred) = call(&app, Method::GET, &agg, Some(&token), None).await;
    assert_eq!(s1, StatusCode::OK, "agregácia: {pred}");
    assert_eq!(pred["tx_count"].as_i64(), Some(2), "kniha musí mať čo sčítať, inak test klame: {pred}");

    let (status, body) = trash(&app, &token, &cats, &c, Some("2026-06-01")).await;
    assert_eq!(status, StatusCode::OK, "zrušenie: {body}");

    let (s2, po) = call(&app, Method::GET, &agg, Some(&token), None).await;
    assert_eq!(s2, StatusCode::OK, "agregácia po koši: {po}");
    // **WI 189:** detail uzla od tohto MR nesie kľúč `trashed_on` — whole-body
    // equality `pred == po` by narazilo na kľúč, ktorý SA meniť MUSÍ (je to
    // stav uzla, nie číslo). Tvrdenie testu je o ČÍSLACH: tie sa nehýbu.
    // Test je po zmene silnejší: (a) päť číselných kľúčov je pred/po zhodných,
    // (b) `trashed_on` sa zmenil z `null` na deň z operácie — dôkaz, že WI 189
    // nepridal koš do agregácie, len do čítania.
    for k in ["tx_count", "tx_total", "split_count", "split_total", "total"] {
        assert_eq!(pred[k], po[k], "koš nesmie meniť číslo `{k}`: pred={pred} po={po}");
    }
    assert_eq!(pred["trashed_on"], Value::Null, "pred košom: detail hlási null (WI 189): {pred}");
    assert_eq!(po["trashed_on"].as_str(), Some("2026-06-01"), "po koši: detail hlási deň z operácie (WI 189): {po}");
}

// --- 6) D-35: rebuild z logu dá ten istý strom vrátane koša ----------------

#[tokio::test]
async fn wi125_rebuild_z_logu_dava_ten_isty_strom_vratane_kosa() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _acc, _txns, cats) = book_with_account(&app, &shared, "wi125-rebuild").await;
    let c = make_category(&app, &token, &cats, "Oblečenie", None).await;
    let (status, body) = trash(&app, &token, &cats, &c, Some("2026-03-03")).await;
    assert_eq!(status, StatusCode::OK, "zrušenie: {body}");

    let pred = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &book_id).unwrap()
    };
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &book_id).unwrap();
    }
    let po = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &book_id).unwrap()
    };
    assert_eq!(pred, po, "rebuild musí zopakovať koš aj súčet (feed `fin_category` má stĺpec navyše)");
    assert_eq!(projection_row(&shared, &book_id, &c).1.as_deref(), Some("2026-03-03"), "po rebuildu musí byť koš stále v projekcii");
}

// --- 6b) D-35: koš sa MUSÍ premietnuť do súčtu -----------------------------

/// Test, bez ktorého je rebuild-test vyššie falošný. Rebuild porovnáva súčet
/// so sebou samým v tom istom procese — ak by feed `fin_category` o koši
/// nič nevedel (6 stĺpcov), rebuild by **prešiel** a tvrdenie o
/// `FIN_PROJECTION_VERSION` 11 → 12 by bolo proza. Tu sa meria **ten istý
/// zväzok** pred a po zrušení: líšiť sa MUSIA, lebo inak je koš pre súčet
/// neviditeľný a uzol by tvrdil, že projekcia ho zohľadňuje.
///
/// (Prvá verzia tohto testu porovnávala dva zväzky — tie sa líšia už pre
/// rôzny `book_id`, takže by prešla aj s 6-stĺpcovým feedom. Chyté a
/// prepísané pred merge, D-74.)
#[tokio::test]
async fn wi125_kos_sa_lisi_v_sucte_teho_zvazku() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _acc, _txns, cats) = book_with_account(&app, &shared, "wi125-sucet").await;
    let c = make_category(&app, &token, &cats, "Potraviny", None).await;

    let pred = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &book_id).unwrap()
    };
    let (status, body) = trash(&app, &token, &cats, &c, Some("2026-05-05")).await;
    assert_eq!(status, StatusCode::OK, "zrušenie: {body}");
    let po = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &book_id).unwrap()
    };
    assert_ne!(pred, po, "súčet toho istého zväzku sa MUSÍ zmeniť, inak feed `fin_category` o koši nič netvrdí a bump `FIN_PROJECTION_VERSION` 11 → 12 je proza");
}

// --- 7) #1788: stráž len na živej ceste ------------------------------------

#[test]
fn wi125_ziva_cesta_odmieta_replay_a_rebuild_prijimaju() {
    let book = uid(0x1251);
    let cat = uid(0x1252);
    let obalka = |extra: Option<(&str, Value)>| -> String {
        let mut data = Map::new();
        data.insert("category_id".into(), json!(cat));
        data.insert("trashed_on".into(), json!("2026-11-25"));
        if let Some((k, v)) = extra {
            data.insert(k.into(), v);
        }
        json!({
            "op_id": uid(0x1253),
            "type": "category_trash",
            "book_id": book,
            "ts": 1_700_004_000i64,
            "by": "cc".repeat(32),
            "data": Value::Object(data),
        })
        .to_string()
    };

    // (1) korektná operácia prejde v **oboch** režimoch — inak by ďalšie
    //     dve tvrdenia padlo na niečom úplne inom a test by nerozhodoval.
    for mode in [finance::ParseMode::Live, finance::ParseMode::Replay] {
        finance::parse_op_in(&obalka(None), mode)
            .unwrap_or_else(|e| panic!("korektná operácia musí prejsť v režime {mode:?}: {}", e.reason));
    }

    // (2) `null` = obnova z koša — kľúč prítomný, hodnota null, platné.
    {
        let ok = obalka(Some(("trashed_on", Value::Null)));
        finance::parse_op(&ok)
            .unwrap_or_else(|e| panic!("trashed_on: null je platná operácia (D-36 invertibilita): {}", e.reason));
    }

    // (3) živá cesta odmietne kľúč, ktorý táto operácia nikdy nemala.
    for klic in ["cascade", "expected_version", "name"] {
        let zle = obalka(Some((klic, json!(1))));
        let e = match finance::parse_op(&zle) {
            Ok(_) => panic!("živá cesta MUSÍ odmietnuť kľúč {klic} — inak je oprava len prepísanie režimu"),
            Err(e) => e,
        };
        assert!(e.reason.contains("unknown_field"), "hlavička `unknown_field:` je zdroj 422 ({klic}): {}", e.reason);
        // #1788: replay a rebuild prijímajú, čo kedy bolo prijaté — nová
        // stráž sa nesmie aplikovať spätne na log ani na archív.
        finance::parse_op_in(&zle, finance::ParseMode::Replay)
            .unwrap_or_else(|e| panic!("replay MUSÍ prijať kľúč {klic} (rozhodnutie #1788): {}", e.reason));
    }

    // (4) absencia kľúča: živá cesta hlasne povie, replay prijme (#1788).
    {
        let bez = {
            let mut data = Map::new();
            data.insert("category_id".into(), json!(cat));
            json!({
                "op_id": uid(0x1257),
                "type": "category_trash",
                "book_id": book,
                "ts": 1_700_004_000i64,
                "by": "cc".repeat(32),
                "data": Value::Object(data),
            })
            .to_string()
        };
        let e = match finance::parse_op(&bez) {
            Ok(_) => panic!("živá cesta MUSÍ odmietnuť absenciu `trashed_on` — inak D-64 platí len na papieri"),
            Err(e) => e,
        };
        assert!(e.reason.contains("trashed_on_required"), "kód menuje chýbajúce pole: {}", e.reason);
        finance::parse_op_in(&bez, finance::ParseMode::Replay)
            .unwrap_or_else(|e| panic!("replay MUSÍ prijať historickú operáciu bez kľúča (rozhodnutie #1788): {}", e.reason));
    }

    // (5) zlý formát dátumu je hlasný v **oboch** režimoch: nie je to nová
    //     stráž, toto pravidlo platilo pre `trashed_on` vždy (account_trash).
    let zly = obalka(Some(("trashed_on", json!("25.11.2026"))));
    for mode in [finance::ParseMode::Live, finance::ParseMode::Replay] {
        let e = match finance::parse_op_in(&zly, mode) {
            Ok(_) => panic!("zlý formát dátumu musí byť hlasný aj v {mode:?}"),
            Err(e) => e,
        };
        assert!(e.reason.contains("ISO datum"), "hláška menuje formát: {}", e.reason);
    }
}

// --- 8) D-69: fixtúra odpovede sedí so živou odpoveďou ---------------------

#[tokio::test]
async fn wi125_fixtura_trash_drzi_zivu_odpoved() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_book_id, token, _acc, _txns, cats) = book_with_account(&app, &shared, "wi125-fixtura").await;
    let c = make_category(&app, &token, &cats, "Darčeky", None).await;

    let (status, body) = trash(&app, &token, &cats, &c, Some("2026-11-25")).await;
    assert_eq!(status, StatusCode::OK, "zrušenie: {body}");

    let fixtura: Value = {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../contracts/finance/category_trash.json");
        let text = std::fs::read_to_string(path).expect("fixtúra category_trash.json musí existovať");
        serde_json::from_str(&text).expect("fixtúra je platný JSON")
    };
    let ocakavane: Vec<String> = fixtura["klice"]
        .as_array()
        .expect("fixtúra má kľúč `klice`")
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    let mut nasy: Vec<String> = body.as_object().expect("odpoveď je objekt").keys().cloned().collect();
    nasy.sort();
    let mut ocakavane_s = ocakavane.clone();
    ocakavane_s.sort();
    assert_eq!(nasy, ocakavane_s, "fixtúra menuje kľúče odpovede, ktoré uzol reálne vracia");

    // typy z fixtúry nie sú proza: `record_hash` je hex 64, `seq` integer.
    let hash = body["record_hash"].as_str().unwrap_or_default();
    assert_eq!(hash.len(), 64, "record_hash je hex 64 znakov: {body}");
    assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()), "record_hash je hex: {hash}");
    assert!(body["seq"].is_i64(), "seq je integer: {body}");
    uuid_v4_shape(body["op_id"].as_str().unwrap_or_default());
}

fn uuid_v4_shape(id: &str) {
    assert_eq!(id.len(), 36, "uuid má 36 znakov: {id}");
    assert_eq!(&id[14..15], "4", "verzia 4: {id}");
}

// --- 9) D-74: request fixtúra sa prehráva proti handleru -------------------

#[tokio::test]
async fn wi125_request_fixtury_trash_drzia_skutocny_handler() {
    let fixtura: Value = {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../contracts/finance/requests/category_trash/category_trash_on.json"
        );
        let text = std::fs::read_to_string(path).expect("request fixtúra musí existovať");
        serde_json::from_str(&text).expect("request fixtúra je platný JSON")
    };
    let pripad = &fixtura["pripady"][0];

    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _acc, _txns, cats) = book_with_account(&app, &shared, "wi125-reqfix").await;

    for hodnota in pripad["valid"].as_array().expect("valid") {
        let h = hodnota.as_str().unwrap();
        let c = make_category(&app, &token, &cats, &format!("platna-{h}"), None).await;
        let (status, body) = trash(&app, &token, &cats, &c, Some(h)).await;
        assert_eq!(status, StatusCode::OK, "fixtúra volá platné {h:?}: {body}");
        assert_eq!(projection_row(&shared, &book_id, &c).1.as_deref(), Some(h), "deň koša sedí s fixtúrou {h:?}");
    }

    for pripad in pripad["invalid"].as_array().expect("invalid") {
        let h = pripad["value"].as_str().unwrap();
        let ocakavana = pripad["status"].as_i64().unwrap() as u16;
        let kod = pripad["kod"].as_str().unwrap();
        let hlaska = pripad["hlaska_obsahuje"].as_str().unwrap();
        let c = make_category(&app, &token, &cats, &format!("neplatna-{h}"), None).await;
        let (status, body) = trash(&app, &token, &cats, &c, Some(h)).await;
        assert_eq!(status, StatusCode::from_u16(ocakavana).unwrap(), "fixtúra volá neplatné {h:?}: {body}");
        assert_eq!(body["code"].as_str(), Some(kod), "fixtúra menuje kód, ktorý uzol reálne vracia ({h:?}): {body}");
        let err = body["error"].as_str().unwrap_or_default();
        assert!(err.contains(hlaska), "fixtúra menuje podslovu hlášky ({h:?}): {err}");
        assert_eq!(projection_row(&shared, &book_id, &c).1, None, "po odmietnutí nič v koši nie je ({h:?})");
    }
}

// --- 10) 404 a 405: cesta existuje, kategória nie --------------------------

#[tokio::test]
async fn wi125_neexistujuca_kategoria_404_a_zla_metoda_405() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_book_id, token, _acc, _txns, cats) = book_with_account(&app, &shared, "wi125-404").await;

    let (status, body) = trash(&app, &token, &cats, &uid(0x1259), Some("2026-11-25")).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "kategória v knihe nie je: {body}");
    assert_eq!(body["code"].as_str(), Some("category_not_found"), "{body}");

    // `POST …/categories/{c}` na ceste nie je — 405, nie 404: metóda tam je,
    // len nie tá, čo klient poslal (D-68: FE mapuje kód, nie text).
    let (status, _body) = call(&app, Method::POST, &format!("{cats}/x"), Some(&token), Some(json!({}))).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "metóda na ceste nie je");
}

// --- 9) D-125 (#2043): nové priradenie k košu = 422 `category_trashed` -----
//
// Riaditeľ to zadefinoval ako podmienku follow-up MR: „**nové** priradenie
// transakcie (txn_create/txn_update) k zrušenej kategórii vracia 422
// `category_trashed` na živej ceste, replay starých op prijíma." Obe polovice
// sa merajú — bez druhej by bola stráž retroaktívna, čo #1788 zakazuje.

/// Živá cesta, `txn_create`: kategória v koši = 422 `category_trashed`.
/// Fixtúra, bez ktorej by test prešiel falošne: kategória sa **najprv**
/// použije, až potom ide do koša — inak by test netestoval koš ale existenciu.
#[tokio::test]
async fn wi125_d125_txn_create_k_kosu_422_category_trashed() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_book_id, token, acc, txns, cats) = book_with_account(&app, &shared, "wi125-d125-a").await;
    let c = make_category(&app, &token, &cats, "Stravovanie", None).await;
    // najprv legálne priradenie — dokazuje, že kategória bola použitelná
    make_txn(&app, &token, &txns, &acc, "2026-04-01", "12.50", &c).await;

    let (status, body) = trash(&app, &token, &cats, &c, Some("2026-04-02")).await;
    assert_eq!(status, StatusCode::OK, "zrušenie: {body}");

    let (status, body) = call(
        &app,
        Method::POST,
        &txns,
        Some(&token),
        Some(json!({"account_id": acc, "date": "2026-04-03", "amount": "9.90", "category_id": c})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "nové priradenie k košu: {body}");
    assert_eq!(body["code"].as_str(), Some("category_trashed"), "{body}");

    // **D-69/D-74 + D-127 (#2235):** kontrakt nie je text, ktorý si FE
    // vysvetlí po svojom. Fixtúra je **byte-exact kópia celej obálky**, ktorú
    // klient naozaj dostane — píše ju BE golden test
    // (`wi188_error_category_trashed_zapisuje_golden_test`), nie človek.
    // `error` v obálke je celá hláška brány (`reject()` posiela `msg.clone()`
    // **bez** interného prefixu `modul: `, ten orezáva mapovanie modulovej
    // chyby, D-127), preto sa dosadzujú placeholdery. FE (D-68) rozlišuje
    // podľa `code`, text je informačný — ale ak sa text zmení bez zmeny
    // fixtúry, drift to povie.
    let fixtura = contract_error_fixture("error_category_trashed.json");
    let ocakavana = fixtura
        .replace("<category_id>", &c)
        .replace("<date>", "2026-04-02");
    let ziva = body["error"].as_str().unwrap_or_default();
    assert_eq!(ziva, ocakavana.as_str(), "živá odpoveď sedí s kontraktom po znak");
    assert!(!ziva.contains("  "), "hláška nesmie obsahovať beh medzier (lomili sme reťazec v bráne): {ziva:?}");
}

/// Text z `contracts/finance/<subor>` — bez parsovania, aby sa porovnával
/// presne ten reťazec, ktorý vidí FE po auto-synci.
fn contract_error_fixture(subor: &str) -> String {
    let path = format!(
        "{}/../../contracts/finance/{}",
        env!("CARGO_MANIFEST_DIR"),
        subor
    );
    let text = std::fs::read_to_string(&path).expect("chybová fixtúra musí existovať");
    let v: Value = serde_json::from_str(&text).expect("fixtúra je platný JSON");
    v["error"].as_str().expect("fixtúra má `error`").to_string()
}

/// Živá cesta, `txn_update`: priradenie k košu = 422, ale **`null` prejde** —
/// koš nesmie brániť tomu, aby sa transakcia koša zbavila. A absencia poľa
/// nesmie znamenať vymazanie (D-64).
#[tokio::test]
async fn wi125_d125_txn_update_k_kosu_422_a_null_prejde() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, acc, txns, cats) = book_with_account(&app, &shared, "wi125-d125-b").await;
    let c = make_category(&app, &token, &cats, "Doprava", None).await;
    let tx = make_txn(&app, &token, &txns, &acc, "2026-05-01", "3.00", &c).await;

    let (status, body) = trash(&app, &token, &cats, &c, Some("2026-05-02")).await;
    assert_eq!(status, StatusCode::OK, "zrušenie: {body}");

    // (a) priradenie inej transakcie k košu = 422
    // **WI 186:** tx2 dostáva **skutočnú** kategóriu, nie vymyslené UUID.
    // Dovtedy existencia nekontrolovaná, takže `uid(0x125a)` prešlo; teraz
    // je to 404 a test by meral niečo iné, než tvrdí jeho meno.
    let c2 = make_category(&app, &token, &cats, "Potraviny", None).await;
    let tx2 = make_txn(&app, &token, &txns, &acc, "2026-05-03", "4.00", &c2).await;
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("{txns}/{tx2}"),
        Some(&token),
        Some(json!({"category_id": c, "expected_version": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "priradenie k košu: {body}");
    assert_eq!(body["code"].as_str(), Some("category_trashed"), "{body}");

    // (b) `null` = odopriatie — MUSÍ prejsť, koš nie je klietka
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("{txns}/{tx}"),
        Some(&token),
        Some(json!({"category_id": null, "expected_version": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "odopriatie kategórie: {body}");

    // (c) absencia poľa = „ nemením " (D-64): meníme len sumu, kategória
    // ostáva aj keď je v koši — stará referencia sa neprepisuje.
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("{txns}/{tx2}"),
        Some(&token),
        Some(json!({"amount": "5.00", "expected_version": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "zmena sumy bez kategórie: {body}");
    let po = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.read_conn()
            .query_row(
                "SELECT category_id FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
                rusqlite::params![book_id, tx2],
                |r| r.get::<_, Option<String>>(0),
            )
            .unwrap()
    };
    // Očakávanie tu bolo najprv **mylne**: tvrdilo, že kategória bude `c`.
    // Priradenie k `c` sme práve odmietli, takže transakcia ostáva pri tej,
    // čo mala od vytvorenia. To je silnejšie tvrdenie: odmietnutie D-125
    // **nemení nič** — žiadny čiastočný zápis, žiadne tiché prepísanie.
    assert_eq!(po.as_deref(), Some(c2.as_str()),
               "odmietnuté priradenie nesmie zmeniť kategóriu ani jej absencia poľa (D-64)");
}

/// **Druhá polovica D-125 — bez nej by bola stráž retroaktívna (#1788).**
/// Operácia, ktorá bola prijatá skôr, než kategória prišla do koša, MUSÍ
/// replay/prepočet prijať: rebuild z logu nesmie transakciu pripraviť o
/// kategóriu ani zlyhať.
#[tokio::test]
async fn wi125_d125_replay_prijima_priradenie_z_pred_kosom() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, acc, txns, cats) = book_with_account(&app, &shared, "wi125-d125-c").await;
    let c = make_category(&app, &token, &cats, "Energie", None).await;
    let tx = make_txn(&app, &token, &txns, &acc, "2026-06-01", "44.00", &c).await;

    let (status, body) = trash(&app, &token, &cats, &c, Some("2026-06-02")).await;
    assert_eq!(status, StatusCode::OK, "zrušenie: {body}");

    // rebuild = replay logu od nuly (`apply_op`, bez brány). Musí prejsť a
    // transakcia musí mať stále tú istú kategóriu.
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &book_id)
            .expect("rebuild MUSÍ prijať operáciu, ktorá bola v čase zápisu platná (#1788)");
    }
    let po = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.read_conn()
            .query_row(
                "SELECT category_id FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
                rusqlite::params![book_id, tx],
                |r| r.get::<_, Option<String>>(0),
            )
            .unwrap()
    };
    assert_eq!(po.as_deref(), Some(c.as_str()), "replay nesmie transakciu pripraviť o kategóriu");
    assert_eq!(projection_row(&shared, &book_id, &c).1.as_deref(), Some("2026-06-02"), "koš ostáva, referencia ostáva — D-36");
}

/// Uzamyká to, čo MR **zámerne nerobí**: existencia kategórie pri priradení
/// sa nestrážka (neznáme UUID prešlo aj pred týmto MR). Pridať tu kontrolu
/// by bola zmena správania mimo D-125 — je to nález na vlastnú kartu. Test
/// nie je svedectvo o správnosti, je to zámok, aby sa to stalo vedomým
/// rozhodnutím a nie vedľajším efektom.
#[tokio::test]
async fn wi125_d125_neznama_kategoria_404_po_wi186() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_book_id, token, acc, txns, _cats) = book_with_account(&app, &shared, "wi125-d125-d").await;
    let (status, body) = call(
        &app,
        Method::POST,
        &txns,
        Some(&token),
        Some(json!({"account_id": acc, "date": "2026-07-01", "amount": "1.00", "category_id": uid(0x125b)})),
    )
    .await;
    // **Zámok bol otvorený kartou WI 186** (príkaz karty, nie náhoda):
    // existencia kategórie sa na živej ceste strážke a neznáme UUID je
    // 404 `category_not_found`. Pôvodné `CREATED` tu bolo svedectvom o
    // chýbajúcej stráži, nie o správnosti.
    assert_eq!(status, StatusCode::NOT_FOUND, "neznáma kategória: {body}");
    assert_eq!(body["code"].as_str(), Some("category_not_found"), "{body}");
}

// --- split riadky (blocker z review #2200) --------------------------------
//
// `fin_tx_split` má **vlastné** `category_id` (`splits.rs:73`). Kým brána
// kontrolovala len `op.data.category_id` transakcie, transakcia so splitom
// pripnutým na kategóriu v koši sa zapísala bez 422 a D-125 bolo obídené.
// Tieto štyri testy sú akceptancia blockeru: create, update, `null`, replay.

#[tokio::test]
async fn wi125_d125_split_create_k_kosu_422() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, acc, txns, cats) = book_with_account(&app, &shared, "wi125-d125-e").await;
    let c = make_category(&app, &token, &cats, "Byvanie", None).await;
    let (status, body) = trash(&app, &token, &cats, &c, Some("2026-04-01")).await;
    assert_eq!(status, StatusCode::OK, "zrušenie: {body}");

    let (status, body) = call(
        &app,
        Method::POST,
        &txns,
        Some(&token),
        Some(json!({
            "account_id": acc,
            "date": "2026-04-05",
            "amount": "10.00",
            "splits": [
                {"split_id": uid(0x1f01), "amount": "6.00", "category_id": c},
                {"split_id": uid(0x1f02), "amount": "4.00"},
            ],
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "split na kategóriu v koši musí byť 422 (blocker #2200): {body}"
    );
    assert_eq!(
        body["code"].as_str(),
        Some("category_trashed"),
        "kód musí byť category_trashed, nie generické rejected: {body}"
    );
    // zápis zrolovaný: v projekcii nesmie ostať ani transakcia, ani split
    let (txy, spl) = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        (
            s.read_conn()
                .query_row(
                    "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1",
                    rusqlite::params![book_id],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap(),
            s.read_conn()
                .query_row(
                    "SELECT COUNT(*) FROM fin_tx_split WHERE book_id = ?1",
                    rusqlite::params![book_id],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap(),
        )
    };
    assert_eq!((txy, spl), (0, 0), "odmietnutý split nesmie zanechať riadky (D-37)");
}

#[tokio::test]
async fn wi125_d125_split_update_k_kosu_422() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_book_id, token, acc, txns, cats) = book_with_account(&app, &shared, "wi125-d125-f").await;
    let ziva = make_category(&app, &token, &cats, "Jedlo", None).await;
    let kos = make_category(&app, &token, &cats, "Dovoz", None).await;
    let tx = make_txn(&app, &token, &txns, &acc, "2026-05-01", "10.00", &ziva).await;
    let (status, body) = trash(&app, &token, &cats, &kos, Some("2026-05-02")).await;
    assert_eq!(status, StatusCode::OK, "zrušenie: {body}");

    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("{txns}/{tx}"),
        Some(&token),
        Some(json!({
            "expected_version": 1,
            "splits": [
                {"split_id": uid(0x1f03), "amount": "7.00", "category_id": kos},
                {"split_id": uid(0x1f04), "amount": "3.00", "category_id": ziva},
            ],
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "split pri zmene na kategóriu v koši musí byť 422 (blocker #2200): {body}"
    );
    assert_eq!(body["code"].as_str(), Some("category_trashed"), "{body}");
}

#[tokio::test]
async fn wi125_d125_split_null_a_absencia_pole_prejde() {
    // D-64: `category_id: null` aj absencia poľa sú platný riadok bez
    // kategórie. Stráž nesmie odmietať to, čo koš nebráni.
    let shared = store();
    let app = router_with(shared.clone());
    let (_book_id, token, acc, txns, _cats) = book_with_account(&app, &shared, "wi125-d125-g").await;
    for (i, row) in [json!({"split_id": uid(0x1f05), "amount": "6.00", "category_id": null}),
                     json!({"split_id": uid(0x1f06), "amount": "4.00"})]
        .into_iter()
        .enumerate()
    {
        let mut splits = vec![row];
        splits.push(json!({"split_id": uid(0x1f10 + i as u32), "amount": "4.00"}));
        if i == 1 {
            splits[0]["amount"] = json!("6.00");
        }
        let (status, body) = call(
            &app,
            Method::POST,
            &txns,
            Some(&token),
            Some(json!({"account_id": acc, "date": "2026-05-03", "amount": "10.00", "splits": splits})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "riadok bez kategórie musí prejsť: {body}");
    }
}

#[tokio::test]
async fn wi125_d125_replay_prijima_split_z_pred_kosom() {
    // Druhá polovica D-125 na splite: replay/rebuild ide bez brány, preto
    // split pripnutý **pred** košom musí prežiť rebuild a nesmie prísť o
    // kategóriu. Bez tohto testu by live-only invariant držal len do
    // prvého refaktoru, ktorý by bránu dostal aj do apply cesty.
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, acc, txns, cats) = book_with_account(&app, &shared, "wi125-d125-h").await;
    let c = make_category(&app, &token, &cats, "Odev", None).await;
    let (status, body) = call(
        &app,
        Method::POST,
        &txns,
        Some(&token),
        Some(json!({
            "account_id": acc,
            "date": "2026-07-01",
            "amount": "10.00",
            "splits": [
                {"split_id": uid(0x1f07), "amount": "6.00", "category_id": c},
                {"split_id": uid(0x1f08), "amount": "4.00"},
            ],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "zapis kým je kategoria ziva: {body}");

    let (status, body) = trash(&app, &token, &cats, &c, Some("2026-07-02")).await;
    assert_eq!(status, StatusCode::OK, "zrušenie: {body}");

    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &book_id)
            .expect("rebuild MUSÍ prijať split, ktorý bol v čase zápisu platný (#1788)");
    }
    let po = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.read_conn()
            .query_row(
                "SELECT category_id FROM fin_tx_split WHERE book_id = ?1 AND split_id = ?2",
                rusqlite::params![book_id, uid(0x1f07)],
                |r| r.get::<_, Option<String>>(0),
            )
            .unwrap()
    };
    assert_eq!(po.as_deref(), Some(c.as_str()), "replay nesmie split pripraviť o kategóriu");
}

// --- 11) WI 189 (bug, D-125 bod 3): koš je viditeľný v čítaní ---------------
//
// Karta: `trashed_on` sa nevracia v čítaní kategórií. Stĺpec existuje od
// migrácie V15 (WI 125), ale SELECT routy ho neobsahoval — klient nemohol
// cez API rozlíšiť „v koši“ od „nie je v koši“. Test hryzie obojsmerne:
// bez opravy chýba kľúč (prvé `is_some` padne a dátumové tvrdenie tiež),
// s opravou má zrušená kategória deň a živá `null` — v **listi aj detaili**.

/// Položka výpisu podľa `category_id`. Rozlišujeme **prítomnosť kľúča** od
/// jeho hodnoty: chýbajúci kľúč a `null` sú dva rôzne stavy zmluvy a tento
/// bug bol presne o tom rozdieli (D-64: absencia nie je hodnota).
fn list_item(body: &Value, id: &str) -> Value {
    body["items"]
        .as_array()
        .expect("vy_pis ma items")
        .iter()
        .find(|i| i["category_id"] == id)
        .cloned()
        .unwrap_or_else(|| panic!("kategoria {id} nie je vo vypise: {body}"))
}

#[tokio::test]
async fn wi189_kos_v_citani_list_a_detail() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_book_id, token, _acc, _txns, cats) = book_with_account(&app, &shared, "wi189-read").await;
    let ziva = make_category(&app, &token, &cats, "Jedlo", None).await;
    let kos = make_category(&app, &token, &cats, "Dovoz", None).await;

    // (1) PRED košom: obe kategórie živé — kľúč existuje a je null.
    let (status, body) = call(&app, Method::GET, &cats, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "vy_pis: {body}");
    for id in [ziva.as_str(), kos.as_str()] {
        let it = list_item(&body, id);
        assert!(it.get("trashed_on").is_some(), "polozka vy_pisu nesie kľúč trashed_on (WI 189): {it}");
        assert_eq!(it["trashed_on"], Value::Null, "pred kosom: trashed_on je null: {it}");
    }

    let (status, body) = trash(&app, &token, &cats, &kos, Some("2026-11-25")).await;
    assert_eq!(status, StatusCode::OK, "kos: {body}");

    // (2) LIST po koši: zrušená kategória **ostáva** v odpovedi (D-09: koš
    // nemaže) a nesie deň z operácie; živá stále null. Bez aditívneho
    // stĺpca v SELECT-e routy tu test hryzie — kľúč chýba a deň je preč.
    let (status, body) = call(&app, Method::GET, &cats, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "vy_pis po kosu: {body}");
    let kos_it = list_item(&body, &kos);
    assert_eq!(kos_it["trashed_on"].as_str(), Some("2026-11-25"), "kos je viditelny v vy_pise: {kos_it}");
    let ziva_it = list_item(&body, &ziva);
    assert!(ziva_it.get("trashed_on").is_some(), "ziva polozka tiez nesie kľúč: {ziva_it}");
    assert_eq!(ziva_it["trashed_on"], Value::Null, "ziva kategoria ostava v vy_pise s null: {ziva_it}");

    // (3) DETAIL (aggregate): ten istý kľúč, tá istá hodnota. Čísla sa
    // nehýbu — to uzamyká `wi125_trash_zatial_nemeni_agregaciu`.
    let (status, det) = call(&app, Method::GET, &format!("{cats}/{kos}/aggregate"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "detail zrusenej: {det}");
    assert_eq!(det["trashed_on"].as_str(), Some("2026-11-25"), "kos je viditelny v detaile: {det}");
    let (status, det) = call(&app, Method::GET, &format!("{cats}/{ziva}/aggregate"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "detail zivej: {det}");
    assert!(det.get("trashed_on").is_some(), "detail nesie kľúč trashed_on (WI 189): {det}");
    assert_eq!(det["trashed_on"], Value::Null, "ziva kategoria ma v detaile null: {det}");

    // (4) Pravda na stĺpci sedí s pravdou v odpovedi — inak by test meral
    // len zhodu dvoch projekcií tej istej chyby.
    assert_eq!(projection_row(&shared, &_book_id, &kos).1.as_deref(), Some("2026-11-25"), "stĺpec sedí s výpisom");
    assert_eq!(projection_row(&shared, &_book_id, &ziva).1, None, "stĺpec zivej sedí s null vo výpise");
}
