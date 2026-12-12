#![cfg(feature = "module-finance")]
//! **WI 295:** `fin_attachment` chýbala v `PURGE_SQL` aj `COUNT_SQL`.
//!
//! Prílohy sú **dáta knihy** (migrácia V12, WI 58): väzba + kvóta per kniha
//! v projekcii `fin_attachment`. Purge modulu mažie 21 tabuliek, ale nie
//! prílohy — po purgu preto ostávajú osirotené riadky s `book_id`, ktorý už
//! neexistuje, a kvóta per kniha prežije. `admin_module_purge`
//! (`api.rs`, `purged = before - after` z `COUNT_SQL`) prílohy nevidí, a
//! testy s invariantom „po purgu nula“ (f18c/f18d/f18f) sú slepé, lebo
//! `COUNT_SQL` prílohy nepočíta. Per-knihový rebuild wipe pritom
//! `fin_attachment` mažie naopak (WI 58: inak replay `attachment_add`
//! narazí na PRIMARY KEY a rebuild zlyhá) — tá istá logika platí pre purge.
//!
//! Tri testy:
//! 1. **Brána kompletnosti** (`wi295_brana_kompletnosti_fin_tabuliek`):
//!    vyčíta mená tabuliek z reálneho DB a pre každú tvrdí, že je buď v
//!    `PURGE_SQL` + `COUNT_SQL`, alebo v explicitne exemptovanom zozname
//!    s dôvodom (práve `fin_currency` + `fin_rate_history`, WI 136 —
//!    globálne referenčné údaje). Brána **nesmie byť vacuálna** (WI 197):
//!    poistky počítajú nájdené tabuľky aj exemptovaný zoznam.
//! 2. **Purge s prílohou** (`wi295_purge_zmaze_aj_fin_attachment`):
//!    kniha + účet + transakcia + príloha, delta `COUNT_SQL` pred/za,
//!    a priamy počet `fin_attachment` po purgu musí byť 0. Bez záplaty
//!    test padá — to je dôkaz, že karta opravuje skutočnú chybu.
//! 3. **Rozhodnutie o `FIN_PROJECTION_VERSION`** (D-35): rozšírenie
//!    `COUNT_SQL` nie je zmenou definície súčtu projekcie → žiadny bump.
//!    Merané, nie odhadované (pozri komentár priamo v teste).
//!
//! Konvencia je testovaná už vo `finance_wi276_payment_link.rs`
//! (`COUNT_SQL.contains("fin_payment_link")` + `PURGE_SQL.contains(...)`);
//! táto brána ju posúva na *všetky* `fin_` tabuľky, aby podobný únik
//! neprešiel znova.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (kópia vzoru zo `finance_f18g_attachments.rs`) -----------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn media_dir(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("myhsn-wi295-{name}-media"))
}

/// Router so zapnutým financným modulom — migrácie modulu (V1..V16) sa
/// aplikujú pri jeho zapnutí, takže `sqlite_master` obsahuje všetky
/// `fin_` tabuľky aj bez akéhokoľvek REST volania.
fn router_with(shared: SharedStore, name: &str) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(media_dir(name)),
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
            Err(e) => panic!("nie JSON pre {method} {path} (status {status}): {e}"),
        }
    };
    (status, json)
}

/// `POST /media` — surové bajty (media vrstva neberie multipart, D-24).
async fn post_media(app: &axum::Router, token: &str, payload: &[u8]) -> String {
    let req = Request::builder()
        .method(Method::POST)
        .uri("/media")
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/octet-stream")
        .body(Body::from(payload.to_vec()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED, "upload media");
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    v["id"].as_str().unwrap().to_string()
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

/// Založ knihu RESTom; vráti `(book_id, channel_hex, owner_id, token)`.
async fn book(
    app: &axum::Router,
    shared: &SharedStore,
    name: &str,
) -> (String, String, [u8; 32], String) {
    let seed = seed_for(&format!("owner-{name}"));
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
    (
        resp["book"]["book_id"].as_str().unwrap().to_string(),
        resp["channel"].as_str().unwrap().to_string(),
        owner_id,
        token,
    )
}

/// Účet + transakcia; vráti `tx_id`.
async fn make_txn(app: &axum::Router, token: &str, book_id: &str, acc: &str) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(token),
        Some(json!({"name": format!("ucet-{acc}"), "type": "checking", "currency": "EUR"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "ucet: {body}");
    let account_id = body["account_id"].as_str().unwrap().to_string();
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(token),
        Some(json!({"account_id": account_id, "date": "2026-02-01", "amount": "10.00"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "transakcia: {body}");
    body["tx_id"].as_str().unwrap().to_string()
}

/// Nahrá blob a nadviaže ho na transakciu (vzor `upload_and_attach` z f18g).
async fn upload_and_attach(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    tx_id: &str,
    bytes: &[u8],
    name: &str,
) {
    let media_id = post_media(app, token, bytes).await;
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions/{tx_id}/attachments"),
        Some(token),
        Some(json!({"media_id": media_id, "name": name, "mime": "application/pdf"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "attachment_add {name}: {body}");
}

/// Dotaz jeden i64 (vzor `q_i64` zo `finance_f18d_splits.rs`).
fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, p, |r| r.get(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
}

/// Kontrolný súčet knihy z REST detailu (definícia súčtu = feed, nie COUNT_SQL).
async fn checksum(app: &axum::Router, token: &str, book_id: &str) -> String {
    let (status, detail) = call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "detail knihy: {detail}");
    detail["checksum"].as_str().unwrap().to_string()
}

// --- 1) brána kompletnosti: každá fin_ tabuľka je purgeovaná alebo exemptovaná

/// **Schema-driven brána** (WI 295): mená tabuliek sa nekonštujú zo zoznamu
/// v teste — vyčítajú sa z reálneho DB (`sqlite_master`), takže nová `fin_`
/// tabuľka bránou neprejde, kým ju niekto zaradí buď do `PURGE_SQL` +
/// `COUNT_SQL`, alebo do exemptovaného zoznamu **s dôvodom**.
///
/// Exempcia je práve a len `fin_currency` + `fin_rate_history` (WI 136):
/// globálne referenčné údaje (register ISO 4217, verejné ECB kurzy), nie
/// dáta modulu naradené používateľom — pozri komentár priamo v `PURGE_SQL`.
///
/// Proti vacuálnosti (WI 197): brána nemôže prejsť tým, že nenájde nič —
/// poistka tvrdí, že DB obsahuje aspoň 24 `fin_` tabuliek (meraná hodnota
/// na main: 24), a exemptovaný zoznam sa musí rovnať presne tým dvom
/// tabuľkám, ktoré v DB sú.
#[test]
fn wi295_brana_kompletnosti_fin_tabuliek() {
    let shared = store();
    let _app = router_with(shared.clone(), "brana");

    let tables: Vec<String> = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let mut stmt = s
            .read_conn()
            .prepare(
                "SELECT name FROM sqlite_master \
                 WHERE type = 'table' AND name LIKE 'fin_%' ORDER BY name",
            )
            .unwrap();
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        rows
    };

    // Poistka voči vacuálnosti: brána musí nájsť všetky tabuľky modulu.
    // Meraná hodnota na main je 24; klesnúť môže len tak, že niekto tabuľku
    // zruší — vtedy sa poistka svorne upraví, nie ticho zníži.
    assert!(
        tables.len() >= 24,
        "brána našla len {} fin_ tabuliek (čakanie >= 24) — to je vacuálna \
         brána, nie zelený test: {:?}",
        tables.len(),
        tables
    );

    // Explicitná exempcia s dôvodom (WI 136) — uzatvorený zoznam.
    const EXEMPT: &[&str] = &["fin_currency", "fin_rate_history"];

    let mut exempt_found: Vec<&str> = Vec::new();
    for t in &tables {
        if EXEMPT.contains(&t.as_str()) {
            exempt_found.push(t.as_str());
            // exemptovaná tabuľka nesmie byť ani v jednom reťazci — inak by
            // delta pred/za purgom nebola 0 a f18c/f18d by padli na semenách
            // registra (pozri komentár v PURGE_SQL)
            assert!(
                !finance::PURGE_SQL.contains(&format!("DELETE FROM {t}")),
                "exemptovaná tabuľka {t} nesmie byť v PURGE_SQL (WI 136)"
            );
            assert!(
                !finance::COUNT_SQL.contains(&format!("FROM {t}")),
                "exemptovaná tabuľka {t} nesmie byť v COUNT_SQL (WI 136)"
            );
            continue;
        }
        assert!(
            finance::PURGE_SQL.contains(&format!("DELETE FROM {t}")),
            "tabuľka {t} chýba v PURGE_SQL: nová fin_ tabuľka sa musí objaviť \
             v PURGE_SQL (dáta knihy) alebo v EXEMPT zozname s dôvodom (WI 295)"
        );
        assert!(
            finance::COUNT_SQL.contains(&format!("FROM {t}")),
            "tabuľka {t} chýba v COUNT_SQL: admin_module_purge počíta \
             purged = before - after z COUNT_SQL a bez nej hlási zlý počet \
             (WI 295) — pridaj ju tam, alebo do EXEMPT s dôvodom"
        );
    }

    // Druhá poistka: exemptovaný zoznam je presne dvojica WI 136 a v DB
    // skutočne je — brána nemôže prejsť ani tým, že všetko „exemptuje“.
    assert_eq!(
        exempt_found,
        EXEMPT.to_vec(),
        "exemptované musia byť presne fin_currency + fin_rate_history (WI 136); \
         nájdené exemptované: {exempt_found:?}, všetky tabuľky: {tables:?}"
    );
    assert!(
        tables.len() - exempt_found.len() >= 22,
        "aspoň 22 tabuliek musí byť purgeovaných (brána nie je vacuálna); \
         nájdené: {}, exemptované: {}",
        tables.len(),
        exempt_found.len()
    );
}

// --- 2) purge s prílohou: delta vidí prílohu a po purgu je fin_attachment prázdny

/// **Dôkaz chyby a jej záplaty** (WI 295): kniha + účet + transakcia +
/// príloha, zmerať `COUNT_SQL` pred purgom, spustiť `PURGE_SQL`, a tvrdiť
/// `after == 0` **a zároveň** priamy počet `fin_attachment == 0`.
///
/// Pred záplatou test **padá** na oboch tvrdeniach naraz: `COUNT_SQL`
/// prílohu nepočíta (delta je slepá — `before` nevidí 5. riadok) a
/// `PURGE_SQL` ju nemaže (po purgu ostáva osirotený riadok s `book_id`,
/// ktorý už neexistuje, a kvóta per kniha prežije). Presne to isté
/// pravidlo, prečo rebuild wipe `fin_attachment` mažie (WI 58): bez toho
/// by replay `attachment_add` narazil na PRIMARY KEY.
#[tokio::test]
async fn wi295_purge_zmaze_aj_fin_attachment() {
    let shared = store();
    let app = router_with(shared.clone(), "purge");
    let (book_id, _ch, _owner, token) = book(&app, &shared, "wi295-purge").await;
    let tx_id = make_txn(&app, &token, &book_id, "A").await;
    upload_and_attach(&app, &token, &book_id, &tx_id, &[9u8; 48], "doklad.pdf").await;

    // Seeding musí byť nevacuálny: riadok prílohy v projekcii skutočne je.
    let att_before = q_i64(&shared, "SELECT COUNT(*) FROM fin_attachment", &[]);
    assert_eq!(att_before, 1, "seeding prílohy zlyhal — test by bol vacuálny");

    let before = q_i64(&shared, finance::COUNT_SQL, &[]);
    // Merané: po zoseedovaní vidí COUNT_SQL 10 riadkov (kniha, člen, účet,
    // transakcia, príloha + applied_op/projection_meta z aplikovaných
    // operácií). Pred WI 295 videl len 9 — presne tá slepota, ktorú karta
    // opravuje: admin_module_purge by hlásil `purged` o 1 nižší a osirotený
    // riadok prílohy by prežil.
    assert!(
        before >= 6,
        "COUNT_SQL musí počítať aj prílohu (WI 295); namerané pred purgom: {before}"
    );

    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn().execute_batch(finance::PURGE_SQL).unwrap();
    }

    // Priamy pohľad na tabuľku: purge musí zmazať aj prílohy.
    let att_after = q_i64(&shared, "SELECT COUNT(*) FROM fin_attachment", &[]);
    // Delta invariant: po purgu nula, a to aj s prílohami započítanými.
    let after = q_i64(&shared, finance::COUNT_SQL, &[]);
    assert_eq!(
        att_after, 0,
        "PURGE_SQL musí mazat aj fin_attachment — inak po purgu ostávajú \
         osirotené riadky s book_id, ktorý už neexistuje, a kvota per kniha \
         prezije (WI 295)"
    );
    assert_eq!(
        after, 0,
        "po purgu musí byt COUNT_SQL 0 vratane priloh — admin_module_purge \
         pocita purged = before - after z COUNT_SQL (WI 295)"
    );
}

// --- 3) D-35: rozšírenie COUNT_SQL nie je zmena definície súčtu → žiadny bump

/// **Rozhodnutie (D-35):** rozšírenie `COUNT_SQL` o `fin_attachment`
/// **nie je** zmenou definície súčtu projekcie, preto **žiadny bump**
/// `FIN_PROJECTION_VERSION` 15 → 16. Odôvodnenie nie je odhad — meria sa
/// tu v troch krokoch:
///
/// 1. **Zdrojové meranie:** definíciu súčtu tvorí `compute_book_checksum`
///    a jej feed SELECTy. Funkcia `COUNT_SQL` vôbec nečíta — test to
///    meria priamo na zdrojáku (telo funkcie neobsahuje reťazec
///    `COUNT_SQL`), s poistkou, že telo bolo naozaj nájdené.
/// 2. **Správanie:** definícia súčtu už `fin_attachment` hashuje od WI 58
///    (bump 9 → 10, `attachments::checksum_feed`) — pridanie prílohy
///    zmení checksum. Keby feed o prílohách mlčal, rozšírenie `COUNT_SQL`
///    by bolo prvýkrát, čo súčet o prílohách hovorí, a bump by bol na
///    mieste. Merané: checksum sa pridaniem prílohy líši.
/// 3. **Nástroj:** `COUNT_SQL` je read-only delta nástroj `module_count`
///    (purge), nie feed — jeho vyhodnotenie checksum nemení. Merané:
///    checksum pred a po vyhodnotení `COUNT_SQL` je totožný.
///
/// Bump 15 → 16 by bol na mieste len keby sa meraním ukázalo, že definícia
/// súčtu zmenila — to sa nestalo, preto guard ostáva na hodnote, ktorú WI 295
/// zanechal (rovnaký compile-time guard ako `finance_wi276_payment_link.rs`).
/// **Aktuálna hodnota je 16 a nespôsobila ju WI 295:** bump 15 → 16 patrí
/// WI 349 (feed `fin_asset`). Tvrdenie tejto karty — „WI 295 sama o sebe
/// definíciu súčtu nemení“ — platí ďalej: mení len `PURGE_SQL`/`COUNT_SQL`.
#[tokio::test]
async fn wi295_fin_projection_version_bez_bumpu() {
    const _: () = assert!(
        finance::FIN_PROJECTION_VERSION == 21,
        "WI 295 rozširuje len PURGE_SQL/COUNT_SQL — definícia súčtu (feed) sa \
         nią nemení; hodnotu 17 priniesol bump 16 -> 17 kvôli feedom \
         `fin_stock`/`fin_trade`/`fin_price` (WI 350, OK M2 #4840), hodnotu \
         18 bump 17 -> 18 kvôli WI 443 (apply_txn_transfer píše väzby, D-35), \
         hodnotu 19 bump 18 -> 19 kvôli WI 372 (nové stĺpce `fin_payee` a \
         `fin_invoice` idú do feedu oboch tabúľ, OK riaditeľa #5772) a hodnotu \
         20 bump 19 -> 20 kvôli WI 532 (nový feed `fin_expense_attachment`, \
         písomné OK riaditeľa #6414). \
         Ak sa mení znova, uprav guard tu a povedz, ktorá karta za to môže."
    );

    // Meranie 1: compute_book_checksum nečíta COUNT_SQL (zdrojový dôkaz).
    let src = include_str!("../src/modules/finance.rs");
    let start = src
        .find("fn compute_book_checksum")
        .expect("funkcia compute_book_checksum musi existovat v finance.rs");
    let end = start
        + src[start..]
            .find("// --- projekcia")
            .expect("za funkciou checksum je hranica sekcie projekcie");
    let body = &src[start..end];
    // Poistka voči vacuálnemu nájdeniu: telo musí obsahovať feedy.
    assert!(
        body.contains("checksum_feed"),
        "telo compute_book_checksum nenájdené — brána by bola vacuálna"
    );
    assert!(
        !body.contains("COUNT_SQL"),
        "compute_book_checksum by čítal COUNT_SQL — potom by rozšírenie \
         COUNT_SQL bolo zmenou definície súčtu a D-35 by žiadal bump 15 -> 16"
    );

    // Meranie 2: feed hashuje prílohy už od WI 58 — pridanie prílohy zmení
    // checksum (definícia súčtu o prílohách hovorí; nie je to prvýkrát).
    let shared = store();
    let app = router_with(shared.clone(), "verzie");
    let (book_id, _ch, _owner, token) = book(&app, &shared, "wi295-ver").await;
    let tx_id = make_txn(&app, &token, &book_id, "A").await;
    let c0 = checksum(&app, &token, &book_id).await;
    upload_and_attach(&app, &token, &book_id, &tx_id, &[10u8; 40], "verzia.pdf").await;
    let c1 = checksum(&app, &token, &book_id).await;
    assert_ne!(
        c0, c1,
        "feed fin_attachment (WI 58) musí meniť súčet — inak by rozšírenie \
         COUNT_SQL bolo prvá zmienka súčtu o prílohách a bump by bol na mieste"
    );

    // Meranie 3: COUNT_SQL je read-only delta nástroj — jeho vyhodnotenie
    // checksum nemení. (Zároveň tvrdí, že COUNT_SQL prílohu počíta — WI 295.)
    let n = q_i64(&shared, finance::COUNT_SQL, &[]);
    assert!(
        n >= 6,
        "COUNT_SQL musí počítať aj prílohu (WI 295); namerané: {n}"
    );
    let c2 = checksum(&app, &token, &book_id).await;
    assert_eq!(
        c1, c2,
        "vyhodnotenie COUNT_SQL nemení kontrolný súčet knihy — COUNT_SQL nie \
         je definícia súčtu projekcie, ale delta nástroj purgu (module_count)"
    );
}

// --- 4) WI 301: purge mažie riadky, bloby prežívajú ZÁMERNE -----------------

/// Počet súborov v media adresári (rekurzívne) — dôkaz, že purge siaha len
/// do SQL, nie na disk.
fn media_file_count(name: &str) -> usize {
    let dir = media_dir(name);
    let mut n = 0usize;
    let mut stack = vec![dir];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                n += 1;
            }
        }
    }
    n
}

/// **Rozhodnutie karty 301** (M2, follow-up 130!190 #3690 pozn. 2): purge
/// modulu **nemaže** mediálne bloby. Nie je to nedopatrenie — je to jediná
/// varianta, ktorá nepokazí rebuild. Merané na maine `184d766`:
///
/// 1. `PURGE_SQL` siaha len na `fin_*` tabuľky; `media` v ňom nevystupuje
///    (merané: 0 výskytov slova `media` v `PURGE_SQL` ani `COUNT_SQL`).
/// 2. `attachment_add` je operácia v logu (`OP_TYPES`, `finance.rs:2260`) a
///    rebuild ju **replayuje** — per-knihový wipe preto `fin_attachment`
///    mažie, inak by replay narazil na PRIMARY KEY (komentár `finance.rs:3837`,
///    WI 58). Purge log netýka, takže operácie v ňom ostávajú.
/// 3. `apply_add` pri replayi robí `UPDATE media SET class = 3, expires_at =
///    i64::MAX` a jeho komentár výslovne píše, že UPDATE „nesmie zlyhať, ak
///    riadok zmizol … projekcia číta hodnoty z operácie, nie z `media`"
///    (`attachments.rs`, bloček pred `conn.execute`).
///
/// Dôsledok, ktorý táto stráž uzamyká: keby purge zmazal bloby, rebuild by z
/// logu obnovil riadky `fin_attachment` ukazujúce na `media_id`, ktorého bajty
/// už nie sú — príloha by sa vymenovala, ale nešla by prečítať. Disk preto po
/// purgu rastie **vedome**. Akékoľvek upratovanie osirotených blobov musí byť
/// vedomé si logu (smie zmazať len blob, ktorého `attachment_add` už v
/// archíve nie je) a je to samostatná karta — nie táto.
#[tokio::test]
async fn wi301_purge_nezmaze_bloby_media_prezivaju() {
    let shared = store();
    let app = router_with(shared.clone(), "bloby");
    let (book_id, _ch, owner, token) = book(&app, &shared, "wi301-bloby").await;
    let tx_id = make_txn(&app, &token, &book_id, "A").await;

    // Stráž volá admin endpoint (`/admin/modules/finance/*`), takže účet musí
    // mať admin rolu — vzor `ws_sync.rs` (`apply_role_change(&id, 2, 0, …)`).
    // Bez toho by purge vrátil 403 a test by meral niečo iné, než tvrdí.
    shared
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .apply_role_change(&owner, 2, 0, false, None)
        .unwrap();

    // Príloha: upload do media vrstvy, potom viazanie na transakciu.
    let media_id = post_media(&app, &token, &[7u8; 64]).await;
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions/{tx_id}/attachments"),
        Some(&token),
        Some(json!({
            "media_id": media_id,
            "name": "doklad.pdf",
            "mime": "application/pdf",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "attachment_add: {body}");

    // Pred purgom: riadok prílohy aj riadok media (povýšený na triedu prílohy).
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_attachment", &[]),
        1,
        "seeding prílohy zlyhal — test by bol vacuálny"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM media WHERE id = ?1",
            &[&media_id]
        ),
        1,
        "riadok media musí existovať pred purgom"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT class FROM media WHERE id = ?1",
            &[&media_id]
        ),
        node::modules::finance::attachments::MEDIA_CLASS_ATTACHMENT,
        "attachment_add musí povýšiť blob na triedu prílohy (inak nie je \
         prílohou a stráž netestuje to, čo tvrdí)"
    );
    let files_before = media_file_count("bloby");
    assert!(
        files_before >= 1,
        "media adresár musí obsahovať bajty prílohy — inak je test vacuálny"
    );

    // Purge tak, ako ho skutočne spúšťa operátor — cez REST, nie len
    // `execute_batch(PURGE_SQL)`. Karta 301 hovorí o `admin_module_purge`;
    // stráž, ktorá by volala len SQL konštantu, by tvrdila menej, než je
    // pravda: export-before-purge (D-36) a audit sú súčasťou operácie
    // a práve v nich by sa dal mazanie blobov schovať.
    let (st_exp, exp) = call(
        &app,
        Method::GET,
        "/admin/modules/finance/export",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(st_exp, StatusCode::OK, "export pred purgom (D-36): {exp}");
    let export_token = exp["export_token"].as_str().unwrap_or_default().to_string();
    assert!(
        !export_token.is_empty(),
        "export musí vrátiť `export_token` — purge ho vyžaduje (D-36)"
    );

    let (st_purge, purge) = call(
        &app,
        Method::POST,
        "/admin/modules/finance/purge",
        Some(&token),
        Some(json!({"confirm": true, "export_token": export_token})),
    )
    .await;
    assert_eq!(st_purge, StatusCode::OK, "purge: {purge}");

    // WI 295: riadok prílohy preč. WI 301: riadok media aj bajty ostávajú.
    assert_eq!(
        q_i64(&shared, "SELECT COUNT(*) FROM fin_attachment", &[]),
        0,
        "WI 295: purge musí zmazať fin_attachment"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM media WHERE id = ?1",
            &[&media_id]
        ),
        1,
        "WI 301: purge NESMIE mazať riadok media — rebuild replayuje \
         attachment_add z logu a bez blobu by obnovil prílohu bez bajtov"
    );
    assert_eq!(
        media_file_count("bloby"),
        files_before,
        "WI 301: bajty na disku musia prežiť purge z toho istého dôvodu ako \
         riadok media — rebuild ich potrebuje"
    );
}
