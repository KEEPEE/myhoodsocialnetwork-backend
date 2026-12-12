#![cfg(feature = "module-finance")]
//! **F18e rez 3 (MYHSN-80):** štítky — slovník, priradenie, filter AND/OR.
//!
//! Karta: „viac na transakciu, pravidlá mena (bez medzier, bez `:` `/`,
//! unikátne bez ohľadu na veľkosť písmen), aktívne/neaktívne, premenovať,
//! zlúčiť, mazať nepoužité; filter `TagA TagB` = AND, `TagA|TagB` = OR.“
//!
//! Testy sú cez REST, lebo tou istou cestou ide produkcia aj UI; pravidlá
//! drží `tags::gate`, takže WS a REST sa k nim správajú identicky (jeden
//! zdroj pravdy). Pomôcky sú prevzaté z `finance_f18c_accounts.rs` —
//! rovnaká kniha, rovnaké relácie, rovnaké `op_id` pomôcky.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::{from_hex, to_hex};
use myhsn_core::seq::ChannelId;
use node::api::SharedStore;
use node::modules::finance;
use node::store::Store;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_f18a.rs`, integračné testy zdieľajú crate) --

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-f18c-test-media")),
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
            // telo odpovede patrí do hlášky: bez neho test povie len „nie JSON“
            // a človek nevie, či šlo o 400 od axumu alebo 500 zo SQL
            Err(e) => {
                let text = String::from_utf8_lossy(&bytes).to_string();
                panic!("nie JSON pre {method} {path} (status {status}): {e} :: {text}");
            }
        }
    };
    (status, json)
}

/// Platné UUID v4: tretia skupina začína `4` (verzia), štvrtá `a`/// Deterministické semeno z názvu. Dve knihy s rovnakou dĺžkou názvu si
/// inak založia **tú istú device kľúčovú dvojicu** a `attest_device_key`
/// spadne na `DeviceKeyTaken` — chyba, ktorá by vyzerala ako chyba kódu.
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

/// Založ knihu RESTom a vráti `(book_id, channel, owner_id, owner_token, owner_seed)`.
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

async fn spawn_server() -> (SocketAddr, SharedStore) {
    let shared = store();
    let media_rt =
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-f18c-ws-media"));
    let app = node::build_router(shared.clone(), media_rt);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (addr, shared)
}

// --- čítanie projekcie ----------------------------------------------------

/// `p` je **pole** parametrov, nie zložený kľúč: dotaz na zostatok má tri
/// `?` a rusqlite trvá na troch viazaných hodnotách.
fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, p, |r| r.get(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
}

// --- pomôcky pre štítky --------------------------------------------------

/// Vytvor transakciu RESTom a vráti jej `tx_id`.
async fn make_txn(
    app: &axum::Router,
    token: &str,
    txns: &str,
    acc: &str,
    date: &str,
    amount: &str,
) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        txns,
        Some(token),
        Some(json!({"account_id": acc, "date": date, "amount": amount})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "transakcia: {body}");
    body["tx_id"].as_str().unwrap().to_string()
}

/// Vytvor štítok RESTom a vráti jeho `tag_id`.
async fn make_tag(app: &axum::Router, token: &str, tags: &str, name: &str) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        tags,
        Some(token),
        Some(json!({"name": name})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "stitok {name}: {body}");
    body["tag_id"].as_str().unwrap().to_string()
}

/// ID štítkov z výpisu zoznamu transakcií (podľa poradia, ktoré vracia uzol).
fn listed_ids(body: &Value) -> Vec<String> {
    body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["tx_id"].as_str().unwrap().to_string())
        .collect()
}

/// Založ knihu s jedným účtom a vráti `(book_id, token, ucet_id, cesty)`.
async fn book_with_account(
    app: &axum::Router,
    shared: &SharedStore,
    name: &str,
) -> (String, String, String, String, String, String) {
    let (book_id, _ch, _owner, token, _seed) = book(app, shared, name).await;
    let accounts = format!("/m/finance/books/{book_id}/accounts");
    let txns = format!("/m/finance/books/{book_id}/transactions");
    let tags = format!("/m/finance/books/{book_id}/tags");
    let (_s, body) = call(
        app,
        Method::POST,
        &accounts,
        Some(&token),
        Some(json!({"name": "Účet štítkov", "type": "checking", "currency": "EUR"})),
    )
    .await;
    let acc = body["account_id"].as_str().unwrap().to_string();
    (book_id, token, acc, accounts, txns, tags)
}

// --- testy ---------------------------------------------------------------

/// **Pravidlá mena z karty:** bez medzier, bez `:` a `/`. `|` je operátor
/// filtera, teda tiež zakázaný — inak by `A|B` šlo rozobrať na dva termíny
/// a používateľ by dostal výsledok, ktorý nechal napísať.
#[tokio::test]
async fn pravidla_mena_stitku() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_b, token, _acc, _a, _t, tags) = book_with_account(&app, &shared, "tag-mena").await;

    let bad: Vec<String> = vec![
        "Dovoz potravin".into(),
        "Byle:Telefon".into(),
        "Cesta/Krok".into(),
        "A|B".into(),
        String::new(),
        "x".repeat(65),
    ];
    for bad in &bad {
        let (status, body) = call(
            &app,
            Method::POST,
            &tags,
            Some(&token),
            Some(json!({"name": bad})),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "menu {bad:?} treba odmietnuť: {body}");
        assert_eq!(body["code"].as_str(), Some("rejected"), "{body}");
        assert!(
            body["error"].as_str().unwrap_or_default().contains("tag_name"),
            "odmietnutie musi povedat, ktore pravidlo porusilo: {body}"
        );
    }
    // povolené: bez medzier, s diakritikou, s pomlckou
    let (status, body) = call(&app, Method::POST, &tags, Some(&token), Some(json!({"name": "Dovoz-potraviny"}))).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

/// **Unikátnosť bez ohľadu na veľkosť písmen** (karta). Robí to expresný
/// index na `lower(name)`, nie collation — SQLite default je BINARY a
/// rozlíšil by `Dovoz` od `dovoz`.
#[tokio::test]
async fn unikatnost_stitku_bez_ohladu_na_velkost_pismen() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_b, token, _acc, _a, _t, tags) = book_with_account(&app, &shared, "tag-uniq").await;
    let id = make_tag(&app, &token, &tags, "Dovoz").await;
    assert!(!id.is_empty());

    let (status, body) = call(&app, Method::POST, &tags, Some(&token), Some(json!({"name": "dovoz"}))).await;
    assert_eq!(status, StatusCode::CONFLICT, "mal by to byt konflikt: {body}");
    assert_eq!(body["code"].as_str(), Some("duplicate_name"), "{body}");

    // premenovanie na obsadené meno tiež nesmie prejsť
    let second = make_tag(&app, &token, &tags, "Byvanie").await;
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("{tags}/{second}"),
        Some(&token),
        Some(json!({"name": "DOVOZ"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "premenovanie na obsadené: {body}");
    assert_eq!(body["code"].as_str(), Some("duplicate_name"), "{body}");
}

/// **Filter `A B` = AND, `A|B` = OR** (karta). Tri transakcie: prvá má A aj
/// B, druhá len A, tretia len B. AND musí dať len prvú, OR všetky tri.
/// Toto je jediné miesto, kde sa rozhoduje, či medzera znamená medzeru v
/// názve alebo operátor — karta ju robí operátorom, preto pravidlá mena
/// medzeru zakazujú.
#[tokio::test]
async fn filter_and_vyzaduje_vsetky_stitky_or_stacii_jeden() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_book_id, token, acc, _a, txns, tags) = book_with_account(&app, &shared, "tag-filter").await;
    let a = make_tag(&app, &token, &tags, "A").await;
    let b = make_tag(&app, &token, &tags, "B").await;

    let t1 = make_txn(&app, &token, &txns, &acc, "2026-05-01", "1.00").await;
    let t2 = make_txn(&app, &token, &txns, &acc, "2026-05-02", "2.00").await;
    let t3 = make_txn(&app, &token, &txns, &acc, "2026-05-03", "3.00").await;
    for (tx, tag) in [(&t1, &a), (&t1, &b), (&t2, &a), (&t3, &b)] {
        let (status, body) = call(
            &app,
            Method::POST,
            &format!("{txns}/{tx}/tags"),
            Some(&token),
            Some(json!({"tag_id": tag})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "priradenie: {body}");
    }

    let sorted = |mut v: Vec<String>| {
        v.sort();
        v
    };

    // AND: medzera percent-encoded ako %20
    let (_s, body) = call(&app, Method::GET, &format!("{txns}?tags=A%20B"), Some(&token), None).await;
    assert_eq!(sorted(listed_ids(&body)), vec![t1.clone()], "AND musí vrátiť len spoločnú: {body}");

    // OR: zvislíka percent-encoded ako %7C
    let (_s, body) = call(&app, Method::GET, &format!("{txns}?tags=A%7CB"), Some(&token), None).await;
    assert_eq!(
        sorted(listed_ids(&body)),
        sorted(vec![t1.clone(), t2.clone(), t3.clone()]),
        "OR musí vrátiť všetky: {body}"
    );

    // jeden termín bez operátora = AND jedného termínu
    let (_s, body) = call(&app, Method::GET, &format!("{txns}?tags=A"), Some(&token), None).await;
    assert_eq!(sorted(listed_ids(&body)), sorted(vec![t1.clone(), t2.clone()]), "A: {body}");

    // kombinácia s keyset stránkovaním: filter sa nesmie hodiť cez stránkovanie
    let (_s, body) = call(
        &app,
        Method::GET,
        &format!("{txns}?tags=A%7CB&after_date=2026-05-03&after_id={t3}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(
        sorted(listed_ids(&body)),
        sorted(vec![t1, t2]),
        "filter + keyset: {body}"
    );
}

/// **Zlúčiť:** použitia sa presunú, zdroj zmizne. Karta vyžaduje dôkaz
/// počtami pred a po. Test obsahuje aj prípad, kedy transakcia má oba
/// štítky už pred zlúčením — bez `INSERT OR IGNORE` by tam primárny kľúč
/// padol na operácii, ktorá je inak úplne platná.
#[tokio::test]
async fn zlucenie_stitkov_presune_pouzitia() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, token, acc, _a, txns, tags) = book_with_account(&app, &shared, "tag-merge").await;
    let src = make_tag(&app, &token, &tags, "Stary").await;
    let dst = make_tag(&app, &token, &tags, "Novy").await;

    let t1 = make_txn(&app, &token, &txns, &acc, "2026-05-01", "1.00").await;
    let t2 = make_txn(&app, &token, &txns, &acc, "2026-05-02", "2.00").await;
    let t3 = make_txn(&app, &token, &txns, &acc, "2026-05-03", "3.00").await;
    for (tx, tag) in [(&t1, &src), (&t2, &src), (&t2, &dst), (&t3, &dst)] {
        call(&app, Method::POST, &format!("{txns}/{tx}/tags"), Some(&token), Some(json!({"tag_id": tag}))).await;
    }

    let pred = q_i64(&shared, "SELECT COUNT(*) FROM fin_tx_tag WHERE book_id = ?1 AND tag_id = ?2", &[&book_id, &src]);
    assert_eq!(pred, 2, "zdroj mal mať 2 použitia");

    let (status, body) = call(
        &app,
        Method::POST,
        &format!("{tags}/{src}/merge"),
        Some(&token),
        Some(json!({"into": dst})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "zlúčenie: {body}");

    let po_src = q_i64(&shared, "SELECT COUNT(*) FROM fin_tx_tag WHERE book_id = ?1 AND tag_id = ?2", &[&book_id, &src]);
    let po_dst = q_i64(&shared, "SELECT COUNT(*) FROM fin_tx_tag WHERE book_id = ?1 AND tag_id = ?2", &[&book_id, &dst]);
    assert_eq!(po_src, 0, "zdroj nesmie mať žiadne použitie");
    // t2 mal oba štítky, takže z 2+2 sú len 3 väzby — nie 4
    assert_eq!(po_dst, 3, "cieľ má 3 použitia (t2 už mal oba): {po_dst}");
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_tag WHERE book_id = ?1", &[&book_id]),
        1,
        "zdrojový štítok musí zmizť zo slovníka"
    );

    // zlúčenie so samým sebou je nezmysel, nie tichá operácia
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("{tags}/{dst}/merge"),
        Some(&token),
        Some(json!({"into": dst})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "sám do seba: {body}");
}

/// **Mazať len nepoužité** (karta). Mazanie použitého štítku by ticho
/// prepísalo minulosť transakcií — presne to, čomu sa projekcia bráni.
#[tokio::test]
async fn zmazat_sa_da_len_stitok_bez_pouzitia() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, token, acc, _a, txns, tags) = book_with_account(&app, &shared, "tag-del").await;
    let t = make_tag(&app, &token, &tags, "Docasny").await;
    let tx = make_txn(&app, &token, &txns, &acc, "2026-05-01", "1.00").await;
    call(&app, Method::POST, &format!("{txns}/{tx}/tags"), Some(&token), Some(json!({"tag_id": t}))).await;

    let (status, body) = call(&app, Method::DELETE, &format!("{tags}/{t}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "použitý štítok sa mazť nesmie: {body}");
    assert_eq!(body["code"].as_str(), Some("tag_in_use"), "{body}");

    // odpojenie a potom už mazanie ide
    let (status, body) = call(&app, Method::DELETE, &format!("{txns}/{tx}/tags/{t}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "odpojenie: {body}");
    let (status, body) = call(&app, Method::DELETE, &format!("{tags}/{t}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "mazanie nepoužitého: {body}");
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_tag WHERE book_id = ?1", &[&book_id]),
        0,
        "štítok musí byť preč"
    );

    // odpojiť dvakrát nie je úspech druhýkrát — klient musí vedieť,
    // že mu nič neodstránilo
    let (status, body) = call(&app, Method::DELETE, &format!("{txns}/{tx}/tags/{t}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "dvojité odpojenie: {body}");
    assert_eq!(body["code"].as_str(), Some("tag_not_attached"), "{body}");
}

/// **Aktívny/neaktívny:** neaktívny štítok sa nedá priradiť novej transakcii,
/// ale už existujúce použitia zostávajú — inak by prepínač ticho menil
/// minulosť. Karta hovorí aktívne/neaktívne, nie zmazané.
#[tokio::test]
async fn neaktivny_stitok_neda_nove_pouzitie_minulost_nemeni() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, token, acc, _a, txns, tags) = book_with_account(&app, &shared, "tag-active").await;
    let t = make_tag(&app, &token, &tags, "Sezona").await;
    let old = make_txn(&app, &token, &txns, &acc, "2026-01-01", "1.00").await;
    call(&app, Method::POST, &format!("{txns}/{old}/tags"), Some(&token), Some(json!({"tag_id": t}))).await;

    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("{tags}/{t}"),
        Some(&token),
        Some(json!({"active": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "vypnutie: {body}");
    // ack vráti `op_id`/`seq`/`hash`, nie verziu — verziu si overujeme v
    // projekcii, lebo to je jediný zdroj pravdy
    assert_eq!(
        q_i64(&shared, "SELECT version FROM fin_tag WHERE book_id = ?1 AND tag_id = ?2", &[&book_id, &t]),
        2,
        "verzia štítku musí narásť"
    );

    let novy = make_txn(&app, &token, &txns, &acc, "2026-02-01", "2.00").await;
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("{txns}/{novy}/tags"),
        Some(&token),
        Some(json!({"tag_id": t})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "neaktívny štítok: {body}");
    assert_eq!(body["code"].as_str(), Some("tag_inactive"), "{body}");

    // minulosť ostáva: stará transakcia má stále štítok a filter ju nájde
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_tx_tag WHERE book_id = ?1 AND tag_id = ?2", &[&book_id, &t]),
        1,
        "použitie z minulosti nesmie zmiznúť"
    );
    let (_s, body) = call(&app, Method::GET, &format!("{txns}?tags=Sezona"), Some(&token), None).await;
    assert_eq!(listed_ids(&body), vec![old], "filter nájde staré použitie: {body}");

    // zapnutie späť: nové priradenie už prejde
    call(&app, Method::PUT, &format!("{tags}/{t}"), Some(&token), Some(json!({"active": true}))).await;
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("{txns}/{novy}/tags"),
        Some(&token),
        Some(json!({"tag_id": t})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "po zapnutí: {body}");
}

/// **Matica rolí:** slovník štítkov spravuje Vlastník/Správca; priradenie je
/// súčasť zápisu transakcie, teda aj Účtovník a Člen. Čitateľ nesmie ani
/// priradiť. Kód chyby je ten istý ako pri účtoch (`not_manager`), aby
/// klient nerozlišoval dve miesta, kde platí jedno pravidlo.
#[tokio::test]
async fn matica_rol_stitkov_sedi_s_ucetmi() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, token, acc, _a, txns, tags) = book_with_account(&app, &shared, "tag-roles").await;
    let tag = make_tag(&app, &token, &tags, "Rola").await;

    let mut roles: Vec<(&str, String)> = Vec::new();
    for role in ["accountant", "member", "reader"] {
        let user = format!("tag-{role}");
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
        roles.push((role, tok));
    }

    for (idx, (role, tok)) in roles.iter().enumerate() {
        // slovník: uctovnik ani clen nesmu
        let (status, body) = call(&app, Method::POST, &tags, Some(tok), Some(json!({"name": format!("novy-{role}")}))).await;
        // žiadna z troch rolí nesmie spravovať slovník — preto jeden assert,
        // nie dve rovnaké vetvy (dve rovnaké vetvy clippy oprávnene volá
        // mŕtva vetva: test by nechal prejsť aj keby sa jedna zmenila)
        assert_eq!(status, StatusCode::FORBIDDEN, "{role} smie vytvoriť štítok: {body}");
        assert_eq!(body["code"].as_str(), Some("not_manager"), "{role}: {body}");

        // priradenie: uctovnik a clen ano, citatel nie. Transakciu vytvara
        // vlastnik — Čitateľ ju nevytvorí a test by potom meral inú vec,
        // než tvrdí jeho názov.
        let tx = make_txn(
            &app,
            &token,
            &txns,
            &acc,
            &format!("2026-06-0{}", idx + 1),
            "5.00",
        )
        .await;
        let (status, body) = call(
            &app,
            Method::POST,
            &format!("{txns}/{tx}/tags"),
            Some(tok),
            Some(json!({"tag_id": &tag})),
        )
        .await;
        if *role == "reader" {
            assert_eq!(status, StatusCode::FORBIDDEN, "{role} smie priradiť: {body}");
            assert_eq!(body["code"].as_str(), Some("not_member"), "{body}");
        } else {
            assert_eq!(status, StatusCode::CREATED, "{role} musí priradiť: {body}");
        }
    }
}

/// **Rebuild:** log od nuly musí dať ten istý súčet aj so štítkami a štítky
/// sa musia v projekcii objaviť znova. Bez feedu `fin_tag`/`fin_tx_tag` by
/// rebuild dal rovnaký súčet pre knihu so štítkami aj bez nich — teda
/// súčet, ktorý o obsahu nič nevyhlasuje.
#[tokio::test]
async fn rebuild_z_logu_zahrna_stitky() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (book_id, token, acc, _a, txns, tags) = book_with_account(&app, &shared, "tag-rebuild").await;
    let a = make_tag(&app, &token, &tags, "RebuildA").await;
    let b = make_tag(&app, &token, &tags, "RebuildB").await;
    let t1 = make_txn(&app, &token, &txns, &acc, "2026-04-01", "10.00").await;
    let t2 = make_txn(&app, &token, &txns, &acc, "2026-04-02", "20.00").await;
    call(&app, Method::POST, &format!("{txns}/{t1}/tags"), Some(&token), Some(json!({"tag_id": a}))).await;
    call(&app, Method::POST, &format!("{txns}/{t1}/tags"), Some(&token), Some(json!({"tag_id": b}))).await;
    call(&app, Method::POST, &format!("{txns}/{t2}/tags"), Some(&token), Some(json!({"tag_id": a}))).await;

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
    assert_eq!(rebuilt, live, "rebuild sa musí rovnať živej projekcii aj so štítkami");
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_tx_tag WHERE book_id = ?1", &[&book_id]),
        3,
        "po rebuildu musia byť všetky väzby"
    );
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_tag WHERE book_id = ?1", &[&book_id]),
        2,
        "po rebuildu musia byť oba štítky"
    );

    // Dôkaz, že feed nie je dekorácia: bez neho by súčet nezhodnotil väzby.
    // Odstránime jednu väzbu **operáciou** (`tag_detach`), nie priamym SQL.
    //
    // Prečo nie SQL: od D-59 je uložený súčet cacheovaná hodnota viazaná na
    // `projection_version` a tá sa mení len pri operácii. `DELETE` cez
    // `read_conn` nie je prechod doménového stavu — cache si toho právom
    // nevšimne a test by meral vlastné obídenie invariantu, nie feed.
    // (Invariant: projekcia sa mení len operáciami; výnimkou je purge, ktorý
    // mažeme aj `fin_projection_meta`, takže cache zmizí spolu s ňou.)
    let (status, body) = call(
        &app,
        Method::DELETE,
        &format!("{txns}/{t2}/tags/{a}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "detach sa má podariť: {body}");
    let po = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &book_id).unwrap()
    };
    assert_ne!(po, live, "súčet musí reagovať na zmenu väzby");
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_tx_tag WHERE book_id = ?1", &[&book_id]),
        2,
        "odpojením ubudla práve jedna väzba"
    );
}

/// **Filter ide po indexoch** — štrukturálny dôkaz, nie meranie.
///
/// SQL stavia produkčná funkcia `tags::filter_sql`, nie kópia v teste:
/// test tak sleduje presne tú reťaz, ktorou ide dopyt z RESTu. (Prvý
/// pokus mal vlastnú kópiu SQL a tvrdil niečo o indexe, ktorý produkcia
/// nepoužívala — to je presne ten typ dôkazu, ktorý nič nedokazuje.)
///
/// Dve smerové tvrdenia:
/// 1. zoznam transakcií s filtrom sa nesmie triediť a prípojková tabuľka
///    sa nesmie skenovať — SQLite pre korelovaný `EXISTS` siaha po
///    auto-indexe primárneho kľúča `(book_id, tx_id, tag_id)`, čo je pre
///    tento smer správna voľba;
/// 2. opačný dopyt (transakcie štítku, a OR tvar) ide po
///    `fin_tx_tag_tag (book_id, tag_id, tx_id)` — to je to, pre čo ten
///    index vôbec existuje.
#[tokio::test]
async fn filter_stitkov_ide_po_indexoch() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_book_id, _token, _acc, _a, _t, _tags) = book_with_account(&app, &shared, "tag-eqp").await;

    // `EXPLAIN QUERY PLAN` si necháva pôvodný počet placeholdrov, teda
    // viazať sa musí rovnaký počet hodnôt — inak rusqlite padne na
    // InvalidParameterCount a test nameria nie plán, ale vlastnú chybu.
    let plan_of = |sql: &str, n: usize| -> String {
        let dummies: Vec<String> = (1..=n).map(|i| format!("hodnota{i}")).collect();
        let bound: Vec<&dyn rusqlite::ToSql> =
            dummies.iter().map(|d| d as &dyn rusqlite::ToSql).collect();
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let mut stmt = s
            .read_conn()
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let mut rows = stmt.query(bound.as_slice()).unwrap();
        let mut out = Vec::new();
        while let Some(r) = rows.next().unwrap() {
            out.push(r.get::<_, String>(3).unwrap());
        }
        out.join(" | ")
    };

    // 1) produkčný AND filter: dva termíny, placeholcery od ?8 (7 ich už
    //    zaberá zoznam transakcií)
    let (frag, _vals) = finance::tags::filter_sql(&["A".into(), "B".into()], false, 8);
    let and_sql = format!(
        "SELECT tx_id FROM fin_transaction t WHERE book_id = ?1 {frag} ORDER BY date DESC, tx_id DESC LIMIT 100"
    );
    let plan = plan_of(&and_sql, 9);
    assert!(plan.contains("fin_tx_list"), "zoznam musí ísť po indexe poradia: {plan}");
    assert!(!plan.contains("TEMP B-TREE"), "výsledok sa nesmie triediť: {plan}");
    assert!(
        !plan.contains("SCAN tt") && !plan.contains("SCAN fin_tx_tag"),
        "prípojková tabuľka sa nesmie skenovať: {plan}"
    );

    // 2) opačný smer: všetky transakcie jedného štítku — tu pomáha
    //    `fin_tx_tag_tag`, nie primárny kľúč
    let rev = plan_of("SELECT tx_id FROM fin_tx_tag WHERE book_id = ?1 AND tag_id = ?2", 2);
    assert!(rev.contains("fin_tx_tag_tag"), "opačný dopyt musí ísť po fin_tx_tag_tag: {rev}");

    // 3) OR tvar: jeden EXISTS so zoznamom, opäť bez skenu a bez triedenia
    let (or_frag, _) = finance::tags::filter_sql(&["A".into(), "B".into()], true, 8);
    let or_sql = format!(
        "SELECT tx_id FROM fin_transaction t WHERE book_id = ?1 {or_frag} ORDER BY date DESC, tx_id DESC LIMIT 100"
    );
    let plan_or = plan_of(&or_sql, 9);
    assert!(!plan_or.contains("TEMP B-TREE"), "OR sa nesmie triediť: {plan_or}");
    assert!(
        !plan_or.contains("SCAN fin_tx_tag"),
        "OR nesmie skenovať prípojkovú tabuľku: {plan_or}"
    );
}

// --- D-64: meno parametra musí opisovať jeho obsah ------------------------

/// **D-64 — štítky stránkujú po mene** (`after_name`) a neaktívne sa
/// pripájajú prepínačom `include_inactive`. Obe cesty boli bez testu,
/// takže premenovanie by dopadlo na netestované správanie.
#[tokio::test]
async fn strankovanie_stitkov_po_mene_d64() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_b, token, _acc, _a, _t, tags) = book_with_account(&app, &shared, "tag keyset").await;
    for n in ["Delta", "Alfa", "Charlie", "Bravo"] {
        make_tag(&app, &token, &tags, n).await;
    }

    let mut seen: Vec<String> = Vec::new();
    let (mut after_name, mut after_id) = (String::new(), String::new());
    for _ in 0..10 {
        let (status, body) = call(
            &app,
            Method::GET,
            &format!("{tags}?limit=2&after_name={after_name}&after_id={after_id}"),
            Some(&token),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "strana: {body}");
        let items = body["items"].as_array().cloned().unwrap_or_default();
        if items.is_empty() {
            break;
        }
        for it in &items {
            seen.push(it["name"].as_str().unwrap().to_string());
        }
        let last = items.last().unwrap();
        after_name = last["name"].as_str().unwrap().to_string();
        after_id = last["tag_id"].as_str().unwrap().to_string();
        if items.len() < 2 {
            break;
        }
    }
    assert_eq!(
        seen,
        vec!["Alfa", "Bravo", "Charlie", "Delta"],
        "keyset po mene, bez duplicít a medzier: {seen:?}"
    );
}

/// **D-64 — `include_inactive` je správne meno pre štítky.** Štítok nemá
/// kôš, má príznak `active`. Pôvodné `include_trashed` hovorilo o koši,
/// ktorý tu neexistuje.
#[tokio::test]
async fn include_inactive_d64_vrati_neaktivny_stitok() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_b, token, _acc, _a, _t, tags) = book_with_account(&app, &shared, "tag inactive").await;
    let _aktivny = make_tag(&app, &token, &tags, "Aktivny").await;
    let skryty = make_tag(&app, &token, &tags, "Skryty").await;
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("{tags}/{skryty}"),
        Some(&token),
        Some(json!({"active": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "vypnutie: {body}");

    let (_s, bez) = call(&app, Method::GET, &tags, Some(&token), None).await;
    let mena_bez: Vec<&str> = bez["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["name"].as_str().unwrap())
        .collect();
    assert_eq!(mena_bez, vec!["Aktivny"], "výchozí výpis neaktívny skrýva: {bez}");

    let (status, s) = call(
        &app,
        Method::GET,
        &format!("{tags}?include_inactive=1"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "include_inactive: {s}");
    let mena_s: Vec<&str> = s["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["name"].as_str().unwrap())
        .collect();
    assert_eq!(mena_s, vec!["Aktivny", "Skryty"], "vrátane neaktívneho: {s}");
}

/// **D-64 — zrušené mená na routách štítkov hlásia 400 s kódom**, nie
/// tiché ignorovanie. `after_date` by bol cursor podľa dátumu, ktorý pre
/// štítky nedáva zmysel; `include_trashed` hovorí o koši, ktorý štítok nemá.
#[tokio::test]
async fn retirovane_mena_na_stitkoch_hlasia_400_d64() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_b, token, _acc, _a, _t, tags) = book_with_account(&app, &shared, "tag retirovane").await;
    make_tag(&app, &token, &tags, "Alfa").await;

    for (param, nove) in [("after_date", "after_name"), ("include_trashed", "include_inactive")] {
        let (status, resp) = call(
            &app,
            Method::GET,
            &format!("{tags}?{param}=1"),
            Some(&token),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "`{param}`: {resp}");
        assert_eq!(resp["code"].as_str(), Some("unknown_query_param"), "{resp}");
        assert!(
            resp["error"].as_str().unwrap_or_default().contains(nove),
            "400 musí povedať nové meno `{nove}`: {resp}"
        );
    }

    // platné mená na tej istej routě zostávajú
    let (status, resp) = call(
        &app,
        Method::GET,
        &format!("{tags}?after_name=Alfa&after_id=&include_inactive=1"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "platné mená: {resp}");
}

// ---------------------------------------------------------------------------
// WI 115: detail transakcie nesie `tags` — `tags_of` volá detail handler
// (D-74: komentár helpera sľuboval pole, ktoré kód neposielal)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn detail_transakcie_nesie_stitky_attach_a_detach() {
    let (_addr, shared) = spawn_server().await;
    let app = router_with(shared.clone());
    let (_book_id, token, acc, _a, txns, tags) = book_with_account(&app, &shared, "tag-detail").await;
    let tx = make_txn(&app, &token, &txns, &acc, "2026-04-01", "12.00").await;
    let detail_url = format!("{txns}/{tx}");

    // bez štítkov: pole existuje a je prázdne (nie chýbajúce kľúče)
    let (s, d) = call(&app, Method::GET, &detail_url, Some(&token), None).await;
    assert_eq!(s, StatusCode::OK, "{d}");
    assert_eq!(d["tags"], json!([]), "prázdne tags, nie absencia: {d}");

    // attach: dva štítky, v detailu zoradené podľa mena
    let t1 = make_tag(&app, &token, &tags, "dovoz").await;
    let t2 = make_tag(&app, &token, &tags, "osobné").await;
    for tid in [&t2, &t1] {
        let (s, r) = call(
            &app,
            Method::POST,
            &format!("{txns}/{tx}/tags"),
            Some(&token),
            Some(json!({"tag_id": tid})),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "attach: {r}");
    }
    let (s, d) = call(&app, Method::GET, &detail_url, Some(&token), None).await;
    assert_eq!(s, StatusCode::OK, "{d}");
    assert_eq!(d["tags"], json!(["dovoz", "osobné"]), "tags v detailu: {d}");

    // detach: štítok z detailu zmizne
    let (s, r) = call(
        &app,
        Method::DELETE,
        &format!("{txns}/{tx}/tags/{t1}"),
        Some(&token),
        None,
    )
    .await;
    assert!(s.is_success(), "detach: {s} {r}");
    let (s, d) = call(&app, Method::GET, &detail_url, Some(&token), None).await;
    assert_eq!(s, StatusCode::OK, "{d}");
    assert_eq!(d["tags"], json!(["osobné"]), "po detach: {d}");
}
