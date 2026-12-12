#![cfg(feature = "module-finance")]
//! **WI 396, časť 1 (debt): pinujúce testy — `import/undo` MAŽE marker
//! `fin_applied_op` vrátenej dávky pre CSV a QIF (variant B).**
//!
//! # Prečo tento súbor existuje a prečo bol prepísaný (zmluva, nie detail)
//!
//! Review #4673 formuloval zmluvu a tento súbor ju pinował v podobe **variantu
//! A**: `import/undo` vráti peniaze tvrdo (`DELETE` z `fin_transaction`, nie
//! kôš), ale **marker `fin_applied_op` nemaže** — kompenzácie si nesú vlastné
//! markery a pôvodné ostávajú. Dôsledok A mal dve čísla pre dva súbory s tým
//! istým identifikátorom: ten istý súbor skončil `skipped_already_applied`
//! s nulovými riadkami, iný súbor s tou istou identitou napísal peniaze znova.
//!
//! **Rozhodnutie riaditeľa #4694 (variant B, spresnenie #4752) znie inak:**
//! *„Po vrátení importu je dávka, akoby nikdy neprebehla. Ten istý súbor sa
//! dá importovať znova s rovnakým výsledkom ako prvýkrát. Riadky dávok, ktoré
//! vrátené neboli, ostávajú chránené.“* `import/undo` preto maže dedup značky
//! **práve vrátenej dávky**. Testy, ktoré pinowali A, MUSI prepísať tento
//! rez — presne to sa tu stalo, a ich predchádzajúce znenie padlo skôr, než
//! bolo prepísané (dôkaz v MR).
//!
//! # Kde sa CSV / QIF líšia od OFX (namerané, nič sa tu nevymýšľa)
//!
//! OFX má dedup podľa `FITID` čítajúci **živú knihu**
//! (`duplicate_fitid_skipped`); CSV/QIF živú knihu pred zápisom
//! nededuplikujú. Ich identita (CSV/QIF: dátum+suma+príjemca+poznámka
//! [+ cieľ prevodu/rozdelenie]) derivuje `tx_id` deterministicky
//! (`mmex_import::derived_uuid`), preto **bez undo** by iný súbor s tou
//! istou identitou narazil hlasno na UNIQUE v projekcii
//! (`import_conflict_with_existing_data`, mmex_import.rs hlavička WI 254).
//! Po undo je riadok tvrdo preč, `tx_id` je voľný, a práve preto sa druhý
//! súbor zapíše — tvrdenie (b) platí pre oba formáty rovnakou metrikou
//! (počty riadkov, hodnota `applied`), len iným mechanizmom rozhodovania.
//!
//! # Čo strážia (tri tvrdenia na formát, merané na počtoch a `applied`)
//!
//! * `wi396_csv_po_unde_sa_riadok_s_tou_istou_identitou_z_novneho_suboru_zapise_znova`
//! * `wi396_qif_po_unde_sa_zaznam_s_tou_istou_identitou_z_novneho_suboru_zapise_znova`
//! * `wi396_csv_druha_davka_si_zachrava_svoje_markery` — druhá polovica
//!   zmluvy: značky **nevrátenej** dávky sa nesmú dotknúť.
//! * `wi396_csv_druhy_undo_davky_s_markerom_stareho_digestu_je_noop` —
//!   čítací most cez hranu zmeny: dávka vrátená **pred** WI 396 má marker
//!   kompenzácie so starým digestom (bez `batch_id`) a druhý pokus o jej
//!   vrátenie musí ostať no-op.
//!
//! Každý test vrátenia meria:
//! (a) po `import/undo` je commit **tého istého** súboru `applied N` a
//!     napíše tie isté sumy ako prvýkrát (`skipped_already_applied 0`,
//!     dedup v súbore 0 — rozhodol undo, nie náhoda);
//! (b) undo **druhej** dávky tie isté sumy vráti znova (kompenzácia kľučuje
//!     dvojicou `dávka × operácia`, inak by bola tichým no-opom);
//! (c) commit **iného** súboru s tým istým identifikátorom `applied N > 0`
//!     a riadky pribudnú (sumy zodpovedajú novému súboru).
//!
//! Počet riadkov `fin_applied_op` po undo je **rovnaký** ako po commite:
//! N markerov dávky zmizlo a N kompenzácií pribudlo. Klesnúť nesmie nikdy
//! pod kompenzačný základ (f18c stráž rebuildu) a rásť o celú dávku už
//! tiež nie — to pinuje A.
//!
//! # Prečo tu nie je `.mmb` vetva (clean-room, D-104)
//!
//! Scaffholding `.mmb` kóduje MMEX schému a trvalé pravidlo clean-roomu
//! (wiki doc 1017 §5, D-104/D-143) vyžaduje `mmex` v názve súboru — táto
//! vetva preto žije v `finance_wi396_mmex_undo_applied_op_pin.rs`. Tento
//! súbor nesmie obsahovať ani jeden MMEX schémový identifikátor. Mená
//! testov sa nepremenili.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::{Envelope, Payload, RecordKind};
use node::api::SharedStore;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (vzor `finance_wi346_ofx_import_commit.rs` / `finance_wi345_…`) ---

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi396-test-media")),
        node::calls::CallsState::off(shared.clone()),
        &node::cors::HttpConfig::default(),
        std::sync::Arc::new(node::roles::AuthConfig::default()),
        node::modules::ModulesConfig::default(),
        std::sync::Arc::new(node::caps::CreateGate::new(node::caps::ChannelsConfig::default())),
    )
}

const DUMMY_PHC: &str = "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHRzYWx0c2ExMg$c2lnbmlnLXNpZ25pZ2wtc2lnbmlnbC1zaWduaWdsLXNpZ25pZ2w";

fn now() -> u64 {
    std::time::UNIX_EPOCH.elapsed().unwrap().as_secs()
}

fn to_hex_local(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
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

fn make_session(shared: &SharedStore, username: &str) -> ([u8; 32], String) {
    let seed = seed_for(username);
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let acc = s.create_account(username, DUMMY_PHC, now()).unwrap();
    s.attest_device_key(&acc.id, &DevicePublicKey::from_seed(&seed), "zariadenie-0", now())
        .unwrap();
    let token = node::auth::new_session_token();
    s.put_session(&node::auth::hash_session_token(&token), &acc.id, now(), 3600)
        .unwrap();
    (acc.id, to_hex_local(&token))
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
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 26).await.unwrap();
    let json = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|e| panic!("nie JSON pre {method} {path}: {e}"))
    };
    (status, json)
}

async fn create_book_as(app: &axum::Router, shared: &SharedStore, username: &str) -> (String, String) {
    let (_acc, token) = make_session(shared, username);
    let (status, resp) = call(
        app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        Some(json!({"name": format!("Kniha {username}"), "template": "empty"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha: {resp}");
    (
        resp["book"]["book_id"].as_str().unwrap().to_string(),
        token,
    )
}

async fn make_account(app: &axum::Router, token: &str, book_id: &str, body: Value) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(token),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "ucet: {resp}");
    resp["account_id"].as_str().unwrap().to_string()
}

async fn make_category(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    name: &str,
    kind: &str,
    parent_id: Option<&str>,
) -> String {
    let mut body = json!({"name": name, "kind": kind});
    if let Some(p) = parent_id {
        body["parent_id"] = json!(p);
    }
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/categories"),
        Some(token),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kategoria {name}: {resp}");
    resp["category_id"].as_str().unwrap().to_string()
}

async fn make_payee(app: &axum::Router, token: &str, book_id: &str, name: &str) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/payees"),
        Some(token),
        Some(json!({"name": name})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "priemca {name}: {resp}");
    resp["payee_id"].as_str().unwrap().to_string()
}

/// Počty riadkov v tabuliach, do ktorých import siaha — dôkaz meraný na
/// úložni, nie na odpovedi. `applied` je počtom markerov `fin_applied_op`:
/// práve ten undo **nemaze** (zmluva #4673).
#[derive(Debug, PartialEq, Eq)]
struct Counts {
    txn: i64,
    applied: i64,
    records: i64,
}

fn counts(shared: &SharedStore) -> Counts {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let q = |sql: &str| -> i64 {
        s.read_conn()
            .query_row(sql, [], |row| row.get::<_, i64>(0))
            .expect("pocet riadkov")
    };
    Counts {
        txn: q("SELECT COUNT(*) FROM fin_transaction"),
        applied: q("SELECT COUNT(*) FROM fin_applied_op"),
        records: q("SELECT COUNT(*) FROM records"),
    }
}

/// Zapisané položky `(date, amount)` radené podľa sumy — dôkaz, koľko
/// riadkov skutočne stojí v `fin_transaction` a aké sumy niesú.
fn written_txns(shared: &SharedStore, book_id: &str) -> Vec<(String, i64)> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let mut stmt = s
        .read_conn()
        .prepare("SELECT date, amount FROM fin_transaction WHERE book_id = ?1 ORDER BY amount, date")
        .expect("prepare");
    let rows = stmt
        .query_map([book_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
        .expect("query");
    rows.collect::<rusqlite::Result<Vec<_>>>().expect("rows")
}

async fn commit(app: &axum::Router, token: &str, book_id: &str, body: Value) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(token),
        Some(body),
    )
    .await
}

async fn undo(app: &axum::Router, token: &str, book_id: &str, batch: &str) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/import/undo"),
        Some(token),
        Some(json!({"batch_id": batch})),
    )
    .await
}

// ---------------------------------------------------------------------------
// (1) CSV — identifikátor je identita riadku (dátum+suma+príjemca+poznámka)
// ---------------------------------------------------------------------------

/// Obálka: `file` je hex (precedens WI 345).
fn envelope(csv_or_qif: &str, account_id: &str, extra: Option<Value>) -> Value {
    let mut body = json!({
        "file": to_hex_local(csv_or_qif.as_bytes()),
        "account_id": account_id,
    });
    if let Some(e) = extra {
        for (k, v) in e.as_object().expect("extra je objekt") {
            body[k] = v.clone();
        }
    }
    body
}

struct Setup {
    book_id: String,
    token: String,
    account_id: String,
}

/// Kniha pre CSV: účet (EUR/2), kategórie `Jedlo:Raňajky`, `Príjem`,
/// `Doprava`, príjemcovia `Pekáreň`, `Zamestnávateľ`, `Tanko`.
async fn setup_csv(shared: &SharedStore, app: &axum::Router, user: &str) -> Setup {
    let (book_id, token) = create_book_as(app, shared, user).await;
    let account_id = make_account(
        app,
        &token,
        &book_id,
        json!({"name": "Bežný účet", "type": "checking", "currency": "EUR"}),
    )
    .await;
    let jedlo = make_category(app, &token, &book_id, "Jedlo", "expense", None).await;
    make_category(app, &token, &book_id, "Raňajky", "expense", Some(&jedlo)).await;
    make_category(app, &token, &book_id, "Príjem", "income", None).await;
    make_category(app, &token, &book_id, "Doprava", "expense", None).await;
    for p in ["Pekáreň", "Zamestnávateľ", "Tanko"] {
        make_payee(app, &token, &book_id, p).await;
    }
    Setup { book_id, token, account_id }
}

/// Kniha pre QIF: účet (EUR/2), kategórie `Potraviny`, `Príjem`,
/// príjemca `Pekáreň`.
async fn setup_qif(shared: &SharedStore, app: &axum::Router, user: &str) -> Setup {
    let (book_id, token) = create_book_as(app, shared, user).await;
    let account_id = make_account(
        app,
        &token,
        &book_id,
        json!({"name": "Bežný", "type": "checking", "currency": "EUR"}),
    )
    .await;
    make_category(app, &token, &book_id, "Potraviny", "expense", None).await;
    make_category(app, &token, &book_id, "Príjem", "income", None).await;
    make_payee(app, &token, &book_id, "Pekáreň").await;
    Setup { book_id, token, account_id }
}

/// Súbor A: kánon z WI 345 (`;`, `,`, `YYYY-MM-DD`).
const CSV_A: &str = "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
                     2026-01-05;Pekáreň;-12,50;Jedlo:Raňajky;rožky\n\
                     2026-01-06;Zamestnávateľ;1500,00;Príjem;plata\n\
                     2026-01-07;Tanko;-38,00;Doprava;nafta\n";

/// Súbor B: **iná bajtová sekvencia** (prehodené stĺpce — mapovanie ide po
/// menách, nie po poradí), ale **tá istá identita riadkov**
/// (`finance_csv::duplicate_key`: dátum+suma+príjemca+poznámka) →
/// ten istý derivovaný `tx_id`, iný `file_fingerprint` → iné `op_id`.
const CSV_B: &str = "Príjemca;Dátum;Suma;Kategória;Poznámky\n\
                     Pekáreň;2026-01-05;-12,50;Jedlo:Raňajky;rožky\n\
                     Zamestnávateľ;2026-01-06;1500,00;Príjem;plata\n\
                     Tanko;2026-01-07;-38,00;Doprava;nafta\n";

#[tokio::test]
async fn wi396_csv_po_unde_sa_riadok_s_tou_istou_identitou_z_novneho_suboru_zapise_znova() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup_csv(&shared, &app, "wi396-csv-undo").await;

    let (status, first) = commit(
        &app,
        &s.token,
        &s.book_id,
        envelope(CSV_A, &s.account_id, Some(json!({"delimiter": ";", "decimal_sep": ","}))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "commit A: {first}");
    assert_eq!(first["applied"], json!(3));
    let batch = first["batch"].as_str().unwrap().to_string();
    let after_commit = counts(&shared);
    assert_eq!(written_txns(&shared, &s.book_id).len(), 3, "peniaze z A sú v knihe");

    let (status, undone) = undo(&app, &s.token, &s.book_id, &batch).await;
    assert_eq!(status, StatusCode::OK, "undo: {undone}");
    assert_eq!(undone["compensated"], json!(3));
    assert!(written_txns(&shared, &s.book_id).is_empty(), "riadky sú tvrdo preč");
    // **WI 396, varianta B (rozhodnutie #4694):** undo zmaže markery
    // VRÁTENEJ dávky a pridá markery kompenzácií. Čistý výsledok je ten
    // istý počet riadkov — nie nárast, ktorý pinnul variant A. To, že
    // zmazané boli práve markery dávky (nie hocjaké iné), meria
    // `wi396_csv_druha_davka_si_zachrava_svoje_markery` nižšie.
    let after_undo = counts(&shared);
    assert_eq!(
        after_undo.applied, after_commit.applied,
        "3 markery dávky preč, 3 kompenzačné namiesto nich"
    );
    assert_eq!(after_undo.records, after_commit.records + 3, "log narástol o kompenzácie");
    assert_eq!(after_undo.txn, after_commit.txn - 3, "projekcia vrátená");

    // (1) **Ten istý súbor sa dá importovať znova s rovnakým výsledkom**
    //     (zmluva #4694). Pod B ho nepreskočí marker: `applied 3`,
    //     `skipped_already_applied 0` — a súborový dedup nerozhodoval
    //     (`duplicate_rows_skipped 0`), čiže o vrátení rozhodol undo, nie
    //     náhoda v dedupe.
    let (status, same) = commit(
        &app,
        &s.token,
        &s.book_id,
        envelope(CSV_A, &s.account_id, Some(json!({"delimiter": ";", "decimal_sep": ","}))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "re-import A po undo: {same}");
    assert_eq!(same["applied"], json!(3), "marker už operácie nepozná (B)");
    assert_eq!(same["skipped_already_applied"], json!(0), "nerozhodol marker");
    assert_eq!(same["duplicate_rows_skipped"], json!(0), "dedup v súbore nerozhodoval");
    assert_eq!(same["file_fingerprint"], first["file_fingerprint"], "ten istý súbor");
    // Rovnaký výsledok ako prvýkrát: tí istí traja, tí isté sumy.
    assert_eq!(
        written_txns(&shared, &s.book_id),
        vec![
            ("2026-01-07".to_string(), -3800),
            ("2026-01-05".to_string(), -1250),
            ("2026-01-06".to_string(), 150000),
        ],
        "re-import toho istého súboru = rovnaký výsledok ako prvýkrát"
    );
    let batch2 = same["batch"].as_str().unwrap().to_string();
    assert_ne!(batch2, batch, "re-import je NOVÁ dávka");

    // (2) **Druhé vrátenie tej istej sumy musí fungovať tiež.** `op_id`
    //     derivuje z odtlačku zdroja (WI 254), takže dávka 2 má TÍ ISTÉ
    //     `op_id` ako dávka 1 — kompenzácia preto kľučuje dvojicou
    //     `(dávka, operácia)`. Kľučovala by len `op_id`, toto undo by
    //     našlo marker kompenzácie prvej dávky a skončilo ako tichý no-op
    //     s peniazmi v knihe.
    let (status, undo2) = undo(&app, &s.token, &s.book_id, &batch2).await;
    assert_eq!(status, StatusCode::OK, "undo druhej dávky: {undo2}");
    assert_eq!(undo2["compensated"], json!(3), "vráti sa aj druhá aplikácia: {undo2}");
    assert_eq!(undo2["skipped_already_applied"], json!(0));
    assert!(written_txns(&shared, &s.book_id).is_empty(), "peniaze sú opäť von");

    // (3) Iný súbor s tou istou identitou riadkov: `tx_id` je po tvrdom
    //     `DELETE` voľný → peniaze sa napíšu znova.
    let (status, druhy) = commit(
        &app,
        &s.token,
        &s.book_id,
        envelope(CSV_B, &s.account_id, Some(json!({"delimiter": ";", "decimal_sep": ","}))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "iný súbor, tá istá identita: {druhy}");
    assert_eq!(druhy["applied"], json!(3), "undo zrušil peniaze, import ich vráti");
    assert_eq!(druhy["skipped_already_applied"], json!(0));
    assert_ne!(druhy["file_fingerprint"], first["file_fingerprint"], "iný súbor = iný odtlačok");
    // `written_txns` radí podľa sumy: −3800, −1250, 150000.
    assert_eq!(
        written_txns(&shared, &s.book_id),
        vec![
            ("2026-01-07".to_string(), -3800),
            ("2026-01-05".to_string(), -1250),
            ("2026-01-06".to_string(), 150000),
        ],
        "riadky pribudli znova"
    );
}

// ---------------------------------------------------------------------------
// (1b) Druhá dávka si zachováva svoje markery — druhá polovica zmluvy
// ---------------------------------------------------------------------------

/// Zmluva má dve polovice: *„Riadky dávok, ktoré vrátené neboli, ostávajú
/// chránené.“* Test má dve dávky v jednej knihe, vráti **len** druhú a meria,
/// že prvá ostala chránená — a to nielen na riadkoch, ale na jej dedup
/// markeri.
///
/// Rozhodujúci rozlíšovací krok je posledný: re-import **nevrátenej** dávky
/// A musí byť no-op, o ktorom rozhodol marker (`skipped_already_applied 3`,
/// 0 nových riadkov, 200 OK). Implementácia, ktorá by pri unde mazala
/// markery „navyše“ (napr. všetky markery knihy), by tu narazila na UNIQUE
/// v `fin_transaction` — ten istý derivovaný `tx_id` už v knihe stojí — a
/// odpovedala by 409 `import_conflict_with_existing_data`. Test teda nenechá
/// možnosť „zmazať markerov viac, nech je to bezpečnejšie“.
#[tokio::test]
async fn wi396_csv_druha_davka_si_zachrava_svoje_markery() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup_csv(&shared, &app, "wi396-csv-overlap").await;

    // Dávka A — kánon z WI 345.
    let (status, a) = commit(
        &app,
        &s.token,
        &s.book_id,
        envelope(CSV_A, &s.account_id, Some(json!({"delimiter": ";", "decimal_sep": ","}))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "commit A: {a}");
    assert_eq!(a["applied"], json!(3));
    let batch_a = a["batch"].as_str().unwrap().to_string();

    // Dávka B — iný súbor, INÉ identity riadkov (inak by narazila na
    // UNIQUE ešte pred unde: CSV/QIF nededuplikujú oproti živej knihe).
    // `Pekáreň` a `Tanko` sú tí istí príjemcovia — zdieľaná entita je
    // práve ten prekryv, ktorý sa nesmie dotknúť dávky A.
    const CSV_OVERLAP: &str = "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
                               2026-02-01;Pekáreň;-9,90;Jedlo:Raňajky;obed\n\
                               2026-02-02;Tanko;-4,00;Doprava;gas\n";
    let (status, b) = commit(
        &app,
        &s.token,
        &s.book_id,
        envelope(CSV_OVERLAP, &s.account_id, Some(json!({"delimiter": ";", "decimal_sep": ","}))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "commit B: {b}");
    assert_eq!(b["applied"], json!(2));
    let batch_b = b["batch"].as_str().unwrap().to_string();
    assert_ne!(batch_a, batch_b, "dve rôzne dávky — bez toho by test nemal čo prekryť");
    assert_eq!(written_txns(&shared, &s.book_id).len(), 5, "5 riadkov z dvoch dávok");
    let after_both = counts(&shared);

    // Vrátenie dávky B — A sa nesmie dotknúť.
    let (status, undone) = undo(&app, &s.token, &s.book_id, &batch_b).await;
    assert_eq!(status, StatusCode::OK, "undo B: {undone}");
    assert_eq!(undone["compensated"], json!(2), "vrátia sa operácie dávky B: {undone}");
    assert_eq!(
        written_txns(&shared, &s.book_id),
        vec![
            ("2026-01-07".to_string(), -3800),
            ("2026-01-05".to_string(), -1250),
            ("2026-01-06".to_string(), 150000),
        ],
        "riadky dávky A stoja nedotknuté"
    );
    let after_undo = counts(&shared);

    // **Rozhodujúci krok:** re-import **nevrátenej** dávky A. Jej marker je
    // nažive, teda import preskočí a nenapíše nič — 200 OK, `applied 0`.
    // Implementácia, ktorá pri unde maže aj značky cudzích dávok, tu
    // narazí na UNIQUE v `fin_transaction` (ten istý derivovaný `tx_id`
    // stále stojí) a odpovie 409 `import_conflict_with_existing_data`.
    // Tento krok je prvý, lebo práve on rozlišuje „práve vrátenej dávky“
    // od „všetky značky“ — mutácia (b) to ukazuje na jeho riadku.
    let (status, again) = commit(
        &app,
        &s.token,
        &s.book_id,
        envelope(CSV_A, &s.account_id, Some(json!({"delimiter": ";", "decimal_sep": ","}))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "re-import A (marker žije): {again}");
    assert_eq!(again["applied"], json!(0), "marker dávky A je nažive — B ho nesiahla");
    assert_eq!(again["skipped_already_applied"], json!(3), "rozhodol marker nevrátenej dávky");
    assert_eq!(again["duplicate_rows_skipped"], json!(0), "nerozhodol dedup v súbore");
    assert_eq!(
        written_txns(&shared, &s.book_id).len(),
        3,
        "ani jeden riadok navyše — A nie je duplikovaná"
    );

    // Počty značkov: značky dávky B nahradili jej kompenzácie, značky A
    // ostávajú — a re-import A nepridal ani jeden riadok nikde.
    assert_eq!(
        after_undo.applied, after_both.applied,
        "markery dávky B nahradili jej kompenzácie; markery A ostávajú"
    );
    assert_eq!(counts(&shared), after_undo, "re-import nevrátenej dávky nepridal nič");
}

// ---------------------------------------------------------------------------
// (2) QIF — identifikátor je identita záznamu (+ cieľ/rozdelenie)
// ---------------------------------------------------------------------------

/// Súbor A: dva záznamy (`!Type:Bank`), kánon z WI 346.
const QIF_A: &str = "!Type:Bank\n\
                     D12/31/2025\n\
                     T-1250.00\n\
                     PPekáreň\n\
                     Mrožky\n\
                     LPotraviny\n\
                     ^\n\
                     D01/06/2026\n\
                     T1500.00\n\
                     LPríjem\n\
                     ^\n";

/// Súbor B: **tá istá identita záznamov** (dátum+suma+príjemca+poznámka,
/// bez prevodu/rozdelenia), iné bajty — parser ticho preskakované prázdne
/// riadky menia odtlačok, nie záznamy.
const QIF_B: &str = "!Type:Bank\n\n\
                     D12/31/2025\n\
                     T-1250.00\n\
                     PPekáreň\n\
                     Mrožky\n\
                     LPotraviny\n\
                     ^\n\n\
                     D01/06/2026\n\
                     T1500.00\n\
                     LPríjem\n\
                     ^\n";

#[tokio::test]
async fn wi396_qif_po_unde_sa_zaznam_s_tou_istou_identitou_z_novneho_suboru_zapise_znova() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup_qif(&shared, &app, "wi396-qif-undo").await;

    let (status, first) = commit(&app, &s.token, &s.book_id, envelope(QIF_A, &s.account_id, None)).await;
    assert_eq!(status, StatusCode::OK, "commit A: {first}");
    assert_eq!(first["applied"], json!(2));
    let batch = first["batch"].as_str().unwrap().to_string();
    let after_commit = counts(&shared);
    assert_eq!(written_txns(&shared, &s.book_id).len(), 2, "peniaze z A sú v knihe");

    let (status, undone) = undo(&app, &s.token, &s.book_id, &batch).await;
    assert_eq!(status, StatusCode::OK, "undo: {undone}");
    assert_eq!(undone["compensated"], json!(2));
    assert!(written_txns(&shared, &s.book_id).is_empty(), "riadky sú tvrdo preč");
    // **WI 396, varianta B (rozhodnutie #4694):** markery vrátenej dávky
    // sa mažú, kompenzácie si prinášajú svoje — čistý súčet ostáva.
    let after_undo = counts(&shared);
    assert_eq!(
        after_undo.applied, after_commit.applied,
        "2 markery dávky preč, 2 kompenzačné namiesto nich"
    );
    assert_eq!(after_undo.records, after_commit.records + 2, "log narástol o kompenzácie");

    // (1) **Ten istý súbor ide znova a s rovnakým výsledkom** (zmluva
    //     #4694). Pod B nerozhoduje marker: `applied 2`,
    //     `skipped_already_applied 0`; QIF dedup (`duplicate_records_skipped`)
    //     nerozhodoval ani v jednom kroku.
    let (status, same) = commit(&app, &s.token, &s.book_id, envelope(QIF_A, &s.account_id, None)).await;
    assert_eq!(status, StatusCode::OK, "re-import A po undo: {same}");
    assert_eq!(same["applied"], json!(2), "marker už operácie nepozná (B)");
    assert_eq!(same["skipped_already_applied"], json!(0), "nerozhodol marker");
    assert_eq!(same["duplicate_records_skipped"], json!(0), "dedup v súbore nerozhodoval");
    assert_eq!(same["file_fingerprint"], first["file_fingerprint"], "ten istý súbor");
    assert_eq!(
        written_txns(&shared, &s.book_id),
        vec![("2025-12-31".to_string(), -125000), ("2026-01-06".to_string(), 150000)],
        "re-import toho istého súboru = rovnaký výsledok ako prvýkrát"
    );
    let batch2 = same["batch"].as_str().unwrap().to_string();
    assert_ne!(batch2, batch, "re-import je NOVÁ dávka");

    // (2) Druhé vrátenie — kompenzácia kľučuje `(dávka, operácia)`, inak
    //     by tu bola tichá no-op s peniazmi v knihe (pozri CSV verziu).
    let (status, undo2) = undo(&app, &s.token, &s.book_id, &batch2).await;
    assert_eq!(status, StatusCode::OK, "undo druhej dávky: {undo2}");
    assert_eq!(undo2["compensated"], json!(2), "vráti sa aj druhá aplikácia: {undo2}");
    assert_eq!(undo2["skipped_already_applied"], json!(0));
    assert!(written_txns(&shared, &s.book_id).is_empty(), "peniaze sú opäť von");

    // (3) Iný súbor s tou istou identitou záznamov: `tx_id` je po tvrdom
    //     `DELETE` voľný → peniaze sa napíšu znova.
    let (status, druhy) = commit(&app, &s.token, &s.book_id, envelope(QIF_B, &s.account_id, None)).await;
    assert_eq!(status, StatusCode::OK, "iný súbor, tá istá identita: {druhy}");
    assert_eq!(druhy["applied"], json!(2), "undo zrušil peniaze, import ich vráti");
    assert_eq!(druhy["skipped_already_applied"], json!(0));
    assert_ne!(druhy["file_fingerprint"], first["file_fingerprint"], "iné bajty = iný odtlačok");
    assert_eq!(
        written_txns(&shared, &s.book_id),
        vec![("2025-12-31".to_string(), -125000), ("2026-01-06".to_string(), 150000)],
        "riadky pribudli znova"
    );
}

// ---------------------------------------------------------------------------
// (3) Čítací most cez hranu zmeny: marker kompenzácie **pred** WI 396
// ---------------------------------------------------------------------------

/// Reprodukcia súkromnej `uuid_from_digest` (`mmex_import.rs:2935`) a
/// súkromného `format_uuid` (`finance.rs:3436`). Test ich musí mať vlastnú
/// kópiu, lebo produkcia ich neexportuje — a práve preto, že sú kópiou,
/// poistný assert v teste nesmie dovoliť, aby sa recept rozšiel s tým, čo
/// produkcia skutočne napísala. Bez tohto assertu by test porovnával
/// vlastný výmysel s vlastným výmyslom a tvrdil by niečo, čo neplatí.
fn uuid_from_digest(b: &[u8; 32]) -> String {
    let mut u = [0u8; 16];
    u.copy_from_slice(&b[..16]);
    u[6] = (u[6] & 0x0f) | 0x50;
    u[8] = (u[8] & 0x3f) | 0x80;
    format_uuid(&u)
}

fn format_uuid(b: &[u8; 16]) -> String {
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13],
        b[14], b[15]
    )
}

/// Recept `undo_op_id` (`mmex_import.rs:2963`) — digest **po** WI 396,
/// kľúč `(kniha, "import_undo", dávka, operácia)`.
fn undo_digest_new(book: &str, batch: &str, original_op_id: &str) -> String {
    let digest =
        blake3::hash(format!("{book}\x1fimport_undo\x1f{batch}\x1f{original_op_id}").as_bytes());
    uuid_from_digest(digest.as_bytes())
}

/// Recept `undo_op_id_pre_wi396` (`mmex_import.rs:2975`) — digest **pred**
/// WI 396, kľúč `(kniha, "import_undo", operácia)` bez `batch`. Existujúce
/// logy ho majú v markeri `fin_applied_op`; `undo_already_applied`
/// (`mmex_import.rs:2986`) pre neho hľadá **obe** tvary. Tento test je ten
/// jediný, ktorý to tvrdí merateľne.
fn undo_digest_pre(book: &str, original_op_id: &str) -> String {
    let digest = blake3::hash(format!("{book}\x1fimport_undo\x1f{original_op_id}").as_bytes());
    uuid_from_digest(digest.as_bytes())
}

/// FinOp záznamy logu knihy ako `(op_id, celá operácia, hex record_hash)`,
/// v poradí logu. Čítanie je ten istý vzor čo `undo_import`
/// (`records` → `Envelope::decode` → `Payload::FinOp`, mmex_import.rs:3405);
/// test si požičiava len dekodér, nie súkromné funkcie úložne.
fn ledger_ops(shared: &SharedStore, book_id: &str) -> Vec<(String, Value, String)> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let raws: Vec<Vec<u8>> = {
        let mut stmt = s
            .read_conn()
            .prepare(
                "SELECT raw FROM records \
                 WHERE channel = (SELECT id FROM channels WHERE name = ?1) \
                 ORDER BY node_epoch, node_seq",
            )
            .expect("prepare logu");
        stmt.query_map([format!("fin:{book_id}")], |r| r.get::<_, Vec<u8>>(0))
            .expect("query logu")
            .collect::<rusqlite::Result<Vec<_>>>()
            .expect("riadky logu")
    };
    raws.iter()
        .filter_map(|raw| {
            let env = Envelope::decode(raw).ok()?;
            if env.kind != RecordKind::FinOp {
                return None;
            }
            let op = match env.payload().ok()? {
                Payload::FinOp { op } => op,
                _ => return None,
            };
            let v: Value = serde_json::from_str(&op).ok()?;
            Some((
                v["op_id"].as_str()?.to_string(),
                v,
                to_hex_local(env.hash().as_slice()),
            ))
        })
        .collect()
}

/// Počet markerov `fin_applied_op` pod `op_id` — meraná veličina idempotencie.
fn applied_marker(shared: &SharedStore, op_id: &str) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(
            "SELECT COUNT(*) FROM fin_applied_op WHERE op_id = ?1",
            [op_id],
            |row| row.get::<_, i64>(0),
        )
        .expect("pocet markerov")
}

/// Súčet živých sum knihy — merateľná podoba vety „súčty knihy sa nemenia“.
fn book_sum(shared: &SharedStore, book_id: &str) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(
            "SELECT COALESCE(SUM(amount), 0) FROM fin_transaction WHERE book_id = ?1",
            [book_id],
            |row| row.get::<_, i64>(0),
        )
        .expect("sucet knihy")
}

/// **Druhý pokus o vrátenie dávky, ktorej kompenzácia je zaznamenaná STARÝM
/// digestom, je no-op.**
///
/// Most (`undo_already_applied` hľadá `undo_op_id` **aj**
/// `undo_op_id_pre_wi396`) je zdokumentovaný, ale bez tohto testu je to
/// presne tá trieda tichej peniazovej chyby, ktorú D-37 zakazuje: uzol,
/// ktorý vrátil dávku **pred** WI 396, má v `fin_applied_op` marker so
/// digestom bez `batch_id`. Keby most nefungoval, druhý pokus na takej
/// istej dávke by appendol kompenzáciu **druhýkrát**.
///
/// Prečo sa predhranový log simuluje SQL a nie importom: súkromná
/// `undo_op_id_pre_wi396` už na žiadnej živej ceste nevznikne — produkcia
/// dnes píše iba nový digest. Jediný spôsob, ako dostať do tabuľky id, ktoré
/// produkcia vyprodukovala pred hranou, je prepísať si jej vtedajší recept
/// (dokumentovaný v `mmex_import.rs:2975`) a marker vložiť priamo SQL —
/// priamu SQL zapisujú aj iné testy tohto repa
/// (`finance_f18c_accounts.rs:634`, `finance_f18b_currencies.rs:430`).
/// Krok (2) je poistka, že prepis receptu nie je výmysel: test najprv
/// overí, že jeho NOVÝ digest sedí na id, ktoré práve napísala produkcia.
#[tokio::test]
async fn wi396_csv_druhy_undo_davky_s_markerom_stareho_digestu_je_noop() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup_csv(&shared, &app, "wi396-csv-bridge").await;

    // (1) Dávka sa naimportuje a **raz** vráti bežnou cestou — produkcia
    //     napíše kompenzácie pod NOVÝM digestom `(kniha, dávka, operácia)`.
    let (status, first) = commit(
        &app,
        &s.token,
        &s.book_id,
        envelope(CSV_A, &s.account_id, Some(json!({"delimiter": ";", "decimal_sep": ","}))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "commit A: {first}");
    assert_eq!(first["applied"], json!(3));
    let batch = first["batch"].as_str().unwrap().to_string();

    let (status, undone) = undo(&app, &s.token, &s.book_id, &batch).await;
    assert_eq!(status, StatusCode::OK, "prvý undo: {undone}");
    assert_eq!(undone["compensated"], json!(3));
    assert_eq!(undone["skipped_already_applied"], json!(0));
    assert!(written_txns(&shared, &s.book_id).is_empty(), "riadky sú tvrdo preč");

    // (2) **Poistka, nie okrasa:** test si recept digestu prepisuje z
    //     produkcie, preto MUSÍ najprv dokázať, že jeho prepis sedí na id,
    //     ktoré produkcia skutočne napísala do logu aj do markerov.
    let comp: Vec<(String, String, String)> = ledger_ops(&shared, &s.book_id)
        .into_iter()
        .filter(|(_, op, _)| op["type"] == json!("import_undo"))
        .map(|(log_op_id, op, hash)| {
            (
                op["data"]["undo_of"]
                    .as_str()
                    .expect("kompenzácia nesie undo_of")
                    .to_string(),
                log_op_id,
                hash,
            )
        })
        .collect();
    assert_eq!(comp.len(), 3, "log nesie práve tri kompenzácie: {comp:?}");
    for (original, log_op_id, _hash) in &comp {
        let mine = undo_digest_new(&s.book_id, &batch, original);
        assert_eq!(
            &mine, log_op_id,
            "môj prepis receptu nesedí na op_id, ktoré napísala produkcia"
        );
        assert_eq!(
            applied_marker(&shared, &mine),
            1,
            "produkcia napísala marker kompenzácie práve pod digestom môjho receptu"
        );
        // Dva recepty musia byť dve rôzne id — inak most nemá čo čítať a
        // simulácia v kroku (3) by bola prepis toho istého riadka.
        assert_ne!(
            mine,
            undo_digest_pre(&s.book_id, original),
            "digest s `batch` a digest bez `batch` musia byť rôzne"
        );
        assert_eq!(
            applied_marker(&shared, &undo_digest_pre(&s.book_id, original)),
            0,
            "starý digest ešte v tabuľke nie je — kým ho nepoložíme my"
        );
    }

    // (3) Simuluj log, ktorý vznikol **pred** WI 396: zmaž marker nového
    //     digestu a vlož ho pod starý digest (bez `batch`). `record_hash`
    //     necháva na skutočnom hase kompenzácie z logu — mení sa iba kľúč,
    //     nie to, čo riadok dokladuje.
    {
        let mut st = shared.lock().unwrap_or_else(|p| p.into_inner());
        for (original, log_op_id, hash) in &comp {
            let deleted = st
                .module_conn()
                .execute(
                    "DELETE FROM fin_applied_op WHERE op_id = ?1",
                    [log_op_id.as_str()],
                )
                .expect("zmazanie noveho markera");
            assert_eq!(deleted, 1, "nový marker existoval — inak simulácia nenahrádza nič");
            let old = undo_digest_pre(&s.book_id, original);
            let inserted = st
                .module_conn()
                .execute(
                    "INSERT INTO fin_applied_op (op_id, record_hash) VALUES (?1, ?2)",
                    [old.as_str(), hash.as_str()],
                )
                .expect("vlozenie stareho markera");
            assert_eq!(inserted, 1, "starý digest je iný PRIMARY KEY — inak nenahrádzame pred-WI-396 log");
        }
    }
    for (original, _, _) in &comp {
        assert_eq!(
            applied_marker(&shared, &undo_digest_pre(&s.book_id, original)),
            1,
            "simulovaný marker pred-WI-396 logu stojí"
        );
        assert_eq!(
            applied_marker(&shared, &undo_digest_new(&s.book_id, &batch, original)),
            0,
            "nový digest je po simulácii preč — most MUSÍ čítať starý tvar"
        );
    }

    // (4) **Druhý pokus o vrátenie tej istej dávky.** Log je teraz v stave,
    //     v akom ho zanechal uzol pred WI 396. Bez mosta by uzol appendol
    //     kompenzáciu druhýkrát — a keby cieľ existoval, peniaze by zmizli
    //     druhýkrát; keby neexistoval (tu neexistuje), padne na bráne
    //     `txn_not_found`. Obe sú zlyhania, test meria počty.
    let before = counts(&shared);
    let sum_before = book_sum(&shared, &s.book_id);
    assert_eq!(sum_before, 0, "po prvom unde je kniha prázdna");

    let (status, second) = undo(&app, &s.token, &s.book_id, &batch).await;
    assert_eq!(
        status, StatusCode::OK,
        "druhý pokus na pred-WI-396 dávke musí byť no-op, nie chyba z neexistujúceho cieľa: {second}"
    );
    assert_eq!(
        second["compensated"],
        json!(0),
        "most našiel marker starého digestu — žiadna kompenzácia navyše: {second}"
    );
    assert_eq!(
        second["skipped_already_applied"],
        json!(3),
        "všetky tri operácie dávky sú už vrátené: {second}"
    );
    assert_eq!(second["targets"], json!([]), "aplikované ciele žiadne: {second}");

    let after = counts(&shared);
    assert_eq!(after.records, before.records, "log nepridal ani jeden záznam");
    assert_eq!(
        after.applied, before.applied,
        "počet markerov sa nemení — žiadny nový, žiadny zmazaný"
    );
    assert_eq!(after.txn, before.txn, "projekcia sa nehýbe");
    assert_eq!(
        book_sum(&shared, &s.book_id),
        sum_before,
        "súčty knihy sa nemenia"
    );
    assert!(written_txns(&shared, &s.book_id).is_empty(), "ani jeden riadok v knihe");

    // Markery po druhom pokuse: staré digesty stále sedia, nové sa
    // neobjavili — druhý undo nenapísal žiadnu kompenzáciu ani pod novým id.
    for (original, _, _) in &comp {
        assert_eq!(
            applied_marker(&shared, &undo_digest_pre(&s.book_id, original)),
            1,
            "marker starého digestu zostáva na mieste"
        );
        assert_eq!(
            applied_marker(&shared, &undo_digest_new(&s.book_id, &batch, original)),
            0,
            "most nepridal marker nového digestu"
        );
    }
}
