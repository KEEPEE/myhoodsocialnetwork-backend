#![cfg(feature = "module-finance")]
//! **WI 215 (MYHSN-80 follow-up):** REST obnova kategórie
//! `POST /m/finance/books/{b}/categories/{c}/restore`.
//!
//! Pravda, z ktorej karta vychádza (dokumentované v `rest_categories.rs` a
//! v `contracts/finance/category_trash.json`, kľúč `pozor_kluc_poviny`):
//! **obnovenie = `category_trash` s `trashed_on: null`** — invertibilita
//! D-09 v operácii aj v projekcii (`apply_trash`) existovala, chýbala len
//! REST ruta. Vo WI 205 to bolo zmerané na FE strane: riadok v koši nemá
//! tlačidlo obnovy, lebo ruta neexistuje.
//!
//! Čo tento súbor dokazuje:
//! - **obnova existujúcej:** `trashed_on` z dátumu koša sa vráti na `null`,
//!   riadok, meno, hĺbka ani materiálovaná cesta sa nemenia (D-09);
//! - **idempotencia:** druhá obnova nad už obnovenou kategóriou je hladká
//!   200 a stav sa nemení — idempotencia je vo výslednom stave, nie v počte
//!   operácií (každá operácia je záznam v logu, D-25; výsledok projekcie je
//!   jeden);
//! - **rovnaká práva ako koš:** Účtovník/Člen/Čitateľ 403 `not_manager`,
//!   Správca 200 (handler volá `require_action(…, "category_trash")`);
//! - **404 `category_not_found`** pre kategóriu, ktorá v knihe nie je;
//! - **anti-fikcia (vzor WI 203):** sonda `POST …/restore` bez tokenu
//!   vracia **401, nie 404** — 401 dokazuje, že routu slúži router;
//!   kontrolná sonda na neexistujúcu cestu vráti 404, takže test rozlíši
//!   routu od fikcie;
//! - **D-81 / D-69:** fixtúra `contracts/finance/category_restore.json`
//!   vzniká `write_or_compare` z živého handlera (vzor
//!   `contracts/finance/report_builder.json`), nie z opisu karty.
//!
//! **Nepredjíma rozhodnutie o agregácii koša** (otvorená konvencia z
//! WI 125, dotaz #2041): obnova nemení agregáciu rovnako ako koš sám.
//!
//! Vzor harnessu: `finance_wi125_category_trash.rs` — pomôcky sú zámerne
//! identické, aby sa dal diff dvoch rezov čítať ako diff.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi125_category_trash.rs`) -----------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi215-test-media")),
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

/// Kniha s jedným účtom (zhodné s WI 125 — kvôli symetrii diffu).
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

fn uid(i: u32) -> String {
    format!("{:08x}-0e84-41d4-a716-446655{:06x}", i, i)
}

async fn trash(
    app: &axum::Router,
    token: &str,
    cats: &str,
    id: &str,
    on: &str,
) -> (StatusCode, Value) {
    call(
        app,
        Method::DELETE,
        &format!("{cats}/{id}?on={on}"),
        Some(token),
        None,
    )
    .await
}

/// `POST …/categories/{id}/restore` — predmet karty WI 215.
async fn restore(app: &axum::Router, token: &str, cats: &str, id: &str) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        &format!("{cats}/{id}/restore"),
        Some(token),
        None,
    )
    .await
}

/// Skutočný stav riadka v projekcii — **nie** cez API (rovnaký dôvod ako
/// WI 125: pravda je stĺpec, API je len jeho projekcia).
fn projection_row(shared: &SharedStore, book_id: &str, cat: &str) -> (String, Option<String>, i64, String) {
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

// --- 1) obnova existujúcej kategórie --------------------------------------

#[tokio::test]
async fn wi215_obnova_existujucej_kategorie_vytiahne_riadok_z_kosa() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _acc, _txns, cats) =
        book_with_account(&app, &shared, "wi215-obnova").await;
    let parent = make_category(&app, &token, &cats, "Doprava", None).await;
    let child = make_category(&app, &token, &cats, "Palivo", Some(&parent)).await;
    let pred = projection_row(&shared, &book_id, &child);
    assert_eq!(pred.1, None, "pred košom nič v koši nie je");

    let (status, body) = trash(&app, &token, &cats, &child, "2026-11-25").await;
    assert_eq!(status, StatusCode::OK, "prázdny podstrom smie do koša: {body}");
    assert_eq!(
        projection_row(&shared, &book_id, &child).1.as_deref(),
        Some("2026-11-25"),
        "kôš musí byť v projekcii, inak obnova netestuje nič"
    );

    let (status, body) = restore(&app, &token, &cats, &child).await;
    assert_eq!(status, StatusCode::OK, "obnova existujúcej kategórie: {body}");
    // ack operácie — trojica z `submit_core` (D-25), nie náhľad na kategóriu
    assert!(body["op_id"].is_string(), "ack nesie op_id: {body}");
    assert!(body["seq"].is_i64(), "ack nesie seq: {body}");
    let hash = body["record_hash"].as_str().unwrap_or_default();
    assert_eq!(hash.len(), 64, "record_hash je hex 64 znakov: {body}");

    let po = projection_row(&shared, &book_id, &child);
    assert_eq!(po.1, None, "trashed_on musí byť NULL — obnova je invertencia koša");
    assert_eq!(po.0, pred.0, "meno sa obnovou nemení (D-36: riadok nikdy nezmizol)");
    assert_eq!(po.2, pred.2, "hĺbka sa nemení (koreň=1, dieťa=2 — konvencia V11)");
    assert_eq!(po.3, pred.3, "materiálovaná cesta zostáva: {} vs {}", po.3, pred.3);

    // Čítanie (WI 189) ukáže `trashed_on: null` — FE tlačidlo sa má otočiť
    // späť práve na tento kľúč, nie na text odpovede.
    let (status, list) = call(&app, Method::GET, &cats, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "výpis: {list}");
    let polozka = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["category_id"].as_str() == Some(child.as_str()))
        .expect("položka výpisu pre obnovenu kategorii");
    assert_eq!(polozka["trashed_on"], Value::Null, "čítanie povie `null` = nie je v koši: {polozka}");
}

// --- 2) idempotencia: obnova už obnovenej kategórie -----------------------

#[tokio::test]
async fn wi215_obnova_uz_obnovenej_idempotencia() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _acc, _txns, cats) =
        book_with_account(&app, &shared, "wi215-idem").await;
    let c = make_category(&app, &token, &cats, "Darčeky", None).await;

    let (status, _b) = trash(&app, &token, &cats, &c, "2026-11-25").await;
    assert_eq!(status, StatusCode::OK);
    let (status, body1) = restore(&app, &token, &cats, &c).await;
    assert_eq!(status, StatusCode::OK, "prvá obnova: {body1}");
    assert_eq!(projection_row(&shared, &book_id, &c).1, None);

    // Druhý dopyt nad živou kategóriou: hladká 200, **žiadna zmena stavu**.
    // Idempotencia je vo výslednom stave — nie v počte operácií v logu.
    let (status, body2) = restore(&app, &token, &cats, &c).await;
    assert_eq!(status, StatusCode::OK, "druhá obnova musí byť hladká 200: {body2}");
    assert_eq!(projection_row(&shared, &book_id, &c).1, None, "stav sa nemení");
    assert_eq!(projection_row(&shared, &book_id, &c).0, "Darčeky");

    // Replay tej istej operácie (D-35) nie je táto cesta — tá appenduje
    // vždy nový záznam; overíme aspoň, že oba acky sú rôzne id a oba
    // nechávajú projekciu identickú (žiadny tichý rozdiel).
    assert_ne!(body1["op_id"], body2["op_id"], "každý dopyt je samostatná operácia");
}

// --- 3) matica rolí: rovnaká práva ako koš --------------------------------

#[tokio::test]
async fn wi215_matica_rol_ucetnik_a_citatel_nesmu_obnovit() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _acc, _txns, cats) =
        book_with_account(&app, &shared, "wi215-roles").await;
    let c = make_category(&app, &token, &cats, "Zábava", None).await;
    let (status, _b) = trash(&app, &token, &cats, &c, "2026-11-25").await;
    assert_eq!(status, StatusCode::OK, "kôš musí byť, aby sme testovali obnovu");

    for role in ["reader", "accountant", "member"] {
        let user = format!("wi215-{role}");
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

        let (status, body) = restore(&app, &tok, &cats, &c).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{role} NESMIE obnoviť: {body}");
        assert_eq!(body["code"].as_str(), Some("not_manager"), "{role}: {body}");
    }
    assert_eq!(
        projection_row(&shared, &book_id, &c).1.as_deref(),
        Some("2026-11-25"),
        "odmietnutie nesmie nič zmeniť — kategória zostáva v koši"
    );

    // Správca áno — obnovuje ten, kto smel zrušiť (dok 1018 §4).
    let (_id, mgr) = make_session(&shared, "wi215-manager", &[]);
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(&token),
        Some(json!({"account": "wi215-manager", "role": "manager"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "manager: {body}");
    let (status, body) = restore(&app, &mgr, &cats, &c).await;
    assert_eq!(status, StatusCode::OK, "manager smie obnoviť: {body}");
    assert_eq!(projection_row(&shared, &book_id, &c).1, None);
}

// --- 4) neexistujúca kategória = 404 category_not_found -------------------

#[tokio::test]
async fn wi215_obnova_neexistujucej_kategorie_404_category_not_found() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_book_id, token, _acc, _txns, cats) =
        book_with_account(&app, &shared, "wi215-404").await;

    let (status, body) = restore(&app, &token, &cats, &uid(999)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "kategória v knihe nie je: {body}");
    assert_eq!(body["code"].as_str(), Some("category_not_found"), "{body}");
}

// --- 5) anti-fikcia (vzor WI 203): routu slúži router ---------------------

/// Sonda bez tokenu: **401 dokazuje, že routu slúži router; 404 by bola
/// fikcia** (rovnaká logika ako sonda v `wi203_router_vs_routes.rs`).
/// Kontrolná sonda na cestu, ktorá neexistuje, musí vrátiť 404 — inak by
/// test nevedel rozlíšiť routu od nejakej chyby, ktorá len „nezahlasí 404“.
#[tokio::test]
async fn wi215_sonda_restore_routa_nesluzi_404() {
    let shared = store();
    let app = router_with(shared.clone());

    let (status, _body) = call(
        &app,
        Method::POST,
        &format!(
            "/m/finance/books/{}/categories/{}/restore",
            uid(1),
            uid(2)
        ),
        None,
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "401 = brána pred handlerom: routu slúži router; 404 by znamenalo fikciu"
    );

    // Kontrola: neexistujúca cesta pod tou istou vetvou = 404.
    let (status, _body) = call(
        &app,
        Method::POST,
        &format!(
            "/m/finance/books/{}/categories/{}/neexistuje",
            uid(1),
            uid(2)
        ),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "kontrolná sonda musí rozlíšiť 404");
}

// --- 6) D-81: kontraktová fixtúra z živého handlera -----------------------

fn contracts_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/finance")
}

/// Vzor `write_or_compare` z `finance_wi66_report_builder.rs` (D-81):
/// fixtúru generuje test z živého handlera (`UPDATE_CONTRACTS=1`),
/// bez neho porovnáva.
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

fn uuid_v4_shape(id: &str) {
    assert_eq!(id.len(), 36, "uuid má 36 znakov: {id}");
    assert_eq!(&id[14..15], "4", "verzia 4: {id}");
}

/// **Zmluva obnovy (D-81):** fixtúru `category_restore.json` generuje test
/// zo skutočnej odpovede — kľúče, typy a pravidlá sú merané, nie prepísané
/// z opisu karty (D-69/D-74).
#[tokio::test]
async fn wi215_fixtura_restore_drzi_zivu_odpoved_d81() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_book_id, token, _acc, _txns, cats) =
        book_with_account(&app, &shared, "wi215-fixtura").await;
    let c = make_category(&app, &token, &cats, "Oblečenie", None).await;
    let (status, _b) = trash(&app, &token, &cats, &c, "2026-11-25").await;
    assert_eq!(status, StatusCode::OK);

    let (status, resp) = restore(&app, &token, &cats, &c).await;
    assert_eq!(status, StatusCode::OK, "obnova: {resp}");

    // typy z fixtúry nie sú próza: `record_hash` hex 64, `seq` integer,
    // `op_id` uuid v4 — to všetko platí o SKUTOČNEJ odpovedi.
    let hash = resp["record_hash"].as_str().unwrap_or_default();
    assert_eq!(hash.len(), 64, "record_hash je hex 64 znakov: {resp}");
    assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()), "record_hash je hex: {hash}");
    assert!(resp["seq"].is_i64(), "seq je integer: {resp}");
    uuid_v4_shape(resp["op_id"].as_str().unwrap_or_default());

    let fx = json!({
        "endpoint": "POST /m/finance/books/{b}/categories/{c}/restore",
        "klice": sorted_keys(&resp),
        "pozor_idempotencia": "Druhý dopyt nad už obnovenou kategóriou je hladká 200 a stav sa nemení (`trashed_on` ostáva null): brána strážkuje podstrom len pri dátume koša, `apply_trash` nastaví null znova. Idempotencia je vo výslednom stave, nie v počte operácií — každý dopyt appendne záznam do logu (D-25), výsledok projekcie je jeden. Merané: `wi215_obnova_uz_obnovenej_idempotencia`.",
        "pozor_odmietnutia": "Kódy, ktoré táto cesta reálne vracia (merané v `crates/node/tests/finance_wi215_category_restore.rs`): **404** `category_not_found` (kategória v knihe nie je), **403** `not_manager` (Účtovník/Člen/Čitateľ — obnovuje len ten, kto smel zrušiť), **401** bez tokenu. Sonda `POST …/restore` bez tokenu vracia 401, NIE 404 — 401 dokazuje, že routu slúži router (anti-fikcia, vzor WI 203). Obálka `error` + `code` — FE mapuje `code`, nie text (D-68).",
        "pozor_operacia": "Obnova neprináša nový OP_TYPE: `category_trash` s `trashed_on: null` je invertibilný koš (D-36; kľúč `pozor_kluc_poviny` v `category_trash.json`, `apply_trash`: null = obnovenie). Ruta len ponúka existujúcu operáciu RESTom — presne to chýbalo FE (WI 205: riadok v koši bez tlačidla obnovy, lebo ruta neexistovala). Predcedent: `POST …/transactions/{t}/restore` posiela `txn_delete` s null. Rozhodnutie o agregácii koša (WI 125, dotaz #2041) táto ruta nepredjíma. Merané: `wi215_obnova_existujucej_kategorie_vytiahne_riadok_z_kosa`.",
        "pozor_role": "Obnoviť smie Vlastník a Správca — handler volá `require_action(…, category_trash)`, teda tú istú maticu rolí ako koš. Účtovník, Člen, Čitateľ: 403 `not_manager`. Merané: `wi215_matica_rol_ucetnik_a_citatel_nesmu_obnovit`.",
        "request": {
            "endpoint": "POST /m/finance/books/{b}/categories/{c}/restore",
            "pravidla": [
                "`category_id` sa berie z **cesty**, nie z tela — dve pravdy o tom, ktorá kategória sa obnovuje, nie sú prípustné",
                "telo sa neposiela; `trashed_on: null` dopĺňa handler do operácie — kľúč musí byť prítomný (D-64: absencia nie je null)",
                "query parametre sa nepoužívajú a neznámy query parameter sa ignoruje (na tejto ceste nie je `Query` extractor)"
            ],
            "telo": "žiadne"
        },
        "status": 200,
        "typy": {
            "op_id": "string uuid — id operácie `category_trash` s `trashed_on: null` appendnutej do ledger kanála knihy; opakované odoslanie toho istého `op_id` je idempotentný replay (D-35) s jedným efektom",
            "record_hash": "string hex 64 znakov — dôkaz, že obnova je v logu, nie len v projekcii",
            "seq": "integer — poradie záznamu v ledger kanáli knihy (D-25); klient ju neposiela ani nesmie hádať"
        }
    });
    write_or_compare("category_restore.json", &fx);

    // kľúče fixtúry musia sedieť so živou odpoveďou aj po prečítaní zo disku
    let want: Value = serde_json::from_str(
        &std::fs::read_to_string(contracts_dir().join("category_restore.json")).expect("fixture"),
    )
    .expect("platný JSON");
    assert_eq!(
        want["klice"],
        Value::Array(sorted_keys(&resp).iter().map(|k| Value::String(k.clone())).collect()),
        "fixtúra menuje kľúče, ktoré uzol reálne vracia"
    );
}
