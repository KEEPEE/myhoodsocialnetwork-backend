#![cfg(feature = "module-finance")]
//! **WI 565 (Jira MYHSN-98 medzera):** QIF/OFX import/export fixtures v tvare
//! schémy MMEX + banková OFX varianta. Karta 565 má akceptačné kritérium
//! „správanie overiť na exporte z MMEX a z bánk" — doteraz nebolo overené,
//! lebo fixtúry WI 346/WI 224/WI 228 boli syntetické inline reťazce (hlavička
//! WI 346 rez 1 sama priznáva „QIF bez MMEX schémy"). Tento súbor ich
//! dopĺňa fixtúrami v `tests/fixtures/qif_ofx/`, ktoré zrkadia
//! **dokumentované schémy** formátov.
//!
//! # Upozornenie (rovnaký text má README fixtúr aj popis MR)
//!
//! Fixtúry sú **zrkadlom dokumentovaných schém** (QIF koreň / doc 1019 §6,
//! OFX 1.x SGML a OFX 2.x XML podla ofx.net), nie skutočných exportov. Reálny
//! export z MMEX desktop app aj z konkrétnych bánk vyžaduje owner's Windows
//! build VM (momentálne vypnutá). Kód MMEX sa nečítal (clean-room D-104) —
//! QIF/OFX sú verejné formáty. Nahradenie fixtúry reálnym exportom je
//! fixture-only zmena.
//!
//! # Čo strážia testy (akceptačné body karty 565)
//!
//! * `wi565_mmex_qif_import_mapuje_kategorie_a_priemcov_podla_knihy` —
//!   MMEX-QIF mapuje kategórie (ajcestné `Parent:Child`) a príjemcov podla
//!   knihy; `N` číslo dokladu sa len hlási v `not_imported` (D-100).
//! * `wi565_mmex_qif_reimport_tejs_isteho_suboru_nula_riadkov` — QIF nemá
//!   FITID; re-import **tej istej** súboru preskočí idempotentný marker
//!   `fin_applied_op` (fingerprint obsahu) — existujúca semantika WI 346.
//! * `wi565_mmex_qif_rovny_zaznam_z_ineho_suboru_hlasi_konflikt_409` —
//!   rovnaký záznam z **iného** súboru (iný fingerprint) padne hlasno na
//!   `UNIQUE` derivovaného `tx_id` → `import_conflict_with_existing_data`
//!   (409) s rollbackom — existujúca semantika, nevymýšľa sa nová.
//! * `wi565_mmex_qif_datum_ddmmyyyy_hlasi_qif_bad_date_a_obalka_ho_prije` —
//!   záznam v maske dátumu `DD.MM.YYYY` (vetva cz/sk locales) defaultná
//!   obálka odmietne menovito `qif_bad_date` a nezapíše nič; obálka s
//!   `date_format` ho prijme (formát volí používateľ, WI 224).
//! * `wi565_mmex_qif_type_tx_hlasi_menovity_unsupported_type` — `!Type: Tx`
//!   (varianta, o ktorej hovorí karta) je menovitá `qif_unsupported_type`
//!   v obálke `import_parse_failed` — importér pozná uzavretú trojicu
//!   Bank/Cash/CCard; **žiadny nový kód sa nevymýšľa**.
//! * `wi565_mmex_ofx_import_zapise_a_fitid_dedup_na_reimport` — MMEX-OFX
//!   (SGML bez uzavieracích značiek) sa zapíše a re-import toho istého
//!   súboru prebehne cez FITID dedup (`already_in_book`), nie cez marker —
//!   pred-check FITID dedupu predbehne `fin_applied_op` (doktrína WI 346
//!   rez 2: `skipped_already_applied` ostáva 0).
//! * `wi565_mmex_ofx_rovny_fitid_z_ineho_suboru_sa_nezapise` — iný súbor
//!   (iný `DTSERVER`, iný fingerprint) s tým istým FITIDom: 0 riadkov,
//!   duplicity menovito.
//! * `wi565_mmex_ofx_chybajuci_fitid_hlasi_menovity_error` — blok bez FITID
//!   je menovitá `ofx_missing_fitid` s číslom záznamu, zápis sa nezačne.
//! * `wi565_bank_ofx_import_mapuje_podla_dokumentovanej_schema` — banková
//!   OFX 2.x XML varianta: znamienka `TRNAMT`, dátumy, `MEMO`→poznámka,
//!   rozbalenie entít `&amp;`, `NAME`/`PAYEE`/`TRNTYPE` len v `not_imported`
//!   (import príjemcu nekladie), záznam bez `NAME` s `PAYEE` pinuje
//!   dokumentované „prázdne NAME sa neprepisuje PAYEE".
//! * `wi565_qif_export_book_roundtrip_pocet_a_sucty` a
//!   `wi565_ofx_export_book_roundtrip_pocet_a_sucty` — export knihy
//!   (`GET /export?format=qif|ofx`) → re-import do novej knihy dá rovnaký
//!   počet transakcií, súčty, dátumy, príjemcov, kategórie a poznámky.
//!
//! # Číslo záznamu, nie riadky (rozhodnutie WI 346, tu preberané)
//!
//! Chybové vety nesú číslo **záznamu** rovnaké ako náhľad (QIF blok medzi
//! `^`, OFX blok `STMTTRN`), nie fyzický riadok.
//!
//! # Clean-room (D-104/D-143)
//!
//! Súbor neobsahuje MMEX schémové identifikátory — QIF/OFX sú textové
//! formáty bez nich; fixtúry stoja na dokumentácii formátov, nie na GPL
//! zdrojáku MMEX. Cesta `qif_ofx/` je zámerná: `fixtures/mmex/` rezervované
//! pre `.mmb` s manifestom (WI 216/369).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use node::api::SharedStore;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- fixtúry WI 565 (tests/fixtures/qif_ofx/) --------------------------------
//
// `include_str!` — fixtúry sú textové a verzia pod gitom je ich pravdou;
// nahradenie reálnym exportom (MMEX desktop / banka) je fixture-only zmena
// tohto adresára (viď README.md vedľa fixtúr).

const MMEX_QIF: &str = include_str!("fixtures/qif_ofx/mmex_qif_export.qif");
const MMEX_QIF_MALFORMED: &str = include_str!("fixtures/qif_ofx/mmex_qif_malformed.qif");
const MMEX_OFX: &str = include_str!("fixtures/qif_ofx/mmex_ofx_export.ofx");
const MMEX_OFX_MALFORMED: &str = include_str!("fixtures/qif_ofx/mmex_ofx_malformed.ofx");
const BANK_OFX: &str = include_str!("fixtures/qif_ofx/bank_ofx_export.ofx");

// --- helpery (vzor `finance_wi346_qif_import_commit.rs`) ---------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi565-test-media")),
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
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 22).await.unwrap();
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

/// Počty riadkov v tabuľach, do ktorých import siaha — dôkaz idempotencie a
/// atómovosti meraný na úložni, nie na odpovedi (vzor WI 346).
#[derive(Debug, PartialEq, Eq)]
struct Counts {
    account: i64,
    category: i64,
    payee: i64,
    txn: i64,
    split: i64,
    link: i64,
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
        account: q("SELECT COUNT(*) FROM fin_account"),
        category: q("SELECT COUNT(*) FROM fin_category"),
        payee: q("SELECT COUNT(*) FROM fin_payee"),
        txn: q("SELECT COUNT(*) FROM fin_transaction"),
        split: q("SELECT COUNT(*) FROM fin_tx_split"),
        link: q("SELECT COUNT(*) FROM fin_transfer_link"),
        applied: q("SELECT COUNT(*) FROM fin_applied_op"),
        records: q("SELECT COUNT(*) FROM records"),
    }
}

/// Zapisaná položka: `(date, amount, category_id, payee_id, note)` — alias
/// kvôli zložitosti typu (vzor WI 346 rez 2).
type TxnRow = (String, i64, Option<String>, Option<String>, String);

fn written_txns(shared: &SharedStore, book_id: &str) -> Vec<TxnRow> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let mut stmt = s
        .read_conn()
        .prepare(
            "SELECT date, amount, category_id, payee_id, note FROM fin_transaction \
             WHERE book_id = ?1 ORDER BY amount, date",
        )
        .expect("prepare");
    let rows = stmt
        .query_map([book_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, String>(4)?,
            ))
        })
        .expect("query");
    rows.collect::<rusqlite::Result<Vec<_>>>().expect("rows")
}

/// Súhrn knihy pre porovnanie round-tripu: `(date, amount, meno príjemcu,
/// meno kategórie, poznámka)`, radený podľa `(date, amount)`. Mená, nie UUID
/// — UUID sú odvodené per kniha, mená sú to, čo import mapuje.
fn txn_summary(shared: &SharedStore, book_id: &str) -> Vec<(String, i64, String, String, String)> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let mut stmt = s
        .read_conn()
        .prepare(
            "SELECT t.date, t.amount, COALESCE(p.name, ''), COALESCE(c.name, ''), t.note \
             FROM fin_transaction t \
             LEFT JOIN fin_payee p ON p.payee_id = t.payee_id AND p.book_id = t.book_id \
             LEFT JOIN fin_category c ON c.category_id = t.category_id AND c.book_id = t.book_id \
             WHERE t.book_id = ?1 ORDER BY t.date, t.amount",
        )
        .expect("prepare");
    let rows = stmt
        .query_map([book_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        })
        .expect("query");
    rows.collect::<rusqlite::Result<Vec<_>>>().expect("rows")
}

/// Obálka `import/commit`: `file` je **hex** (precedens WI 345/346). Cieľový
/// účet menuje obálka — súbor (QIF ani OFX) účet knihy neobsahuje.
fn envelope(file: &str, account_id: &str) -> Value {
    json!({
        "file": to_hex_local(file.as_bytes()),
        "account_id": account_id,
    })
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

/// Export knihy (`GET /export?format=…`) — vráti bajty súboru (vzor WI 252).
async fn export_bytes(app: &axum::Router, token: &str, book_id: &str, format: &str) -> (StatusCode, Vec<u8>) {
    let req = Request::builder()
        .method(Method::GET)
        .uri(format!("/m/finance/books/{book_id}/export?format={format}"))
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 22).await.unwrap();
    (status, bytes.to_vec())
}

// --- kniha WI 565 ------------------------------------------------------------

/// Kniha: účet `Bežný` (EUR/2), kategórie `Potraviny`, `Ovocie` (pod
/// `Potraviny`), `Príjem`, príjemcovia `Pekáreň`, `Zamestnávateľ` — presne
/// tie, na ktoré fixtúry mapujú.
struct Setup {
    book_id: String,
    token: String,
    bezny: String,
    potraviny: String,
    ovocie: String,
    prijem: String,
    pekaren: String,
    zamestnavatel: String,
}

async fn setup(shared: &SharedStore, app: &axum::Router, user: &str) -> Setup {
    let (book_id, token) = create_book_as(app, shared, user).await;
    let bezny =
        make_account(app, &token, &book_id, json!({"name": "Bežný", "type": "checking", "currency": "EUR"})).await;
    let potraviny = make_category(app, &token, &book_id, "Potraviny", "expense", None).await;
    let ovocie = make_category(app, &token, &book_id, "Ovocie", "expense", Some(&potraviny)).await;
    let prijem = make_category(app, &token, &book_id, "Príjem", "income", None).await;
    let pekaren = make_payee(app, &token, &book_id, "Pekáreň").await;
    let zamestnavatel = make_payee(app, &token, &book_id, "Zamestnávateľ").await;
    Setup {
        book_id,
        token,
        bezny,
        potraviny,
        ovocie,
        prijem,
        pekaren,
        zamestnavatel,
    }
}

// ---------------------------------------------------------------------------
// (1) MMEX QIF: mapovanie podla knihy
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi565_mmex_qif_import_mapuje_kategorie_a_priemcov_podla_knihy() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi565-qif-map").await;
    let before = counts(&shared);

    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(MMEX_QIF, &s.bezny)).await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    assert_eq!(resp["detected_format"], json!("qif"));
    assert_eq!(resp["qif_type"], json!("Bank"));
    assert_eq!(resp["applied"], json!(3), "tri záznamy = tri operácie");
    assert_eq!(resp["records_total"], json!(3));
    assert_eq!(resp["per_table"]["fin_transaction"], json!(3));
    assert_eq!(resp["duplicate_records_skipped"], json!(0));
    assert_eq!(resp["transfers"], json!(0));
    assert_eq!(resp["splits"], json!(0));
    // `N` (číslo dokladu) nemá kam ísť (D-100) — hlási sa, nie ticho.
    assert_eq!(
        resp["not_imported"]["transaction_number"],
        json!(1),
        "záznam 2 niesol N1042: {resp}"
    );
    assert_eq!(resp["currency_scale"], json!(2));

    let after = counts(&shared);
    assert_eq!(after.txn, before.txn + 3);
    assert_eq!(after.applied, before.applied + 3);
    assert_eq!(after.records, before.records + 3);
    assert_eq!(after.category, before.category, "kategórie sa nezakladajú");
    assert_eq!(after.payee, before.payee, "príjemcovia sa nezakladajú");

    // i64 minor units v miere účtu (D-35/D-75) + mapovanie podla knihy.
    // `written_txns` radí podľa (amount, date): -125000, -9990, 150000.
    let rows = written_txns(&shared, &s.book_id);
    assert_eq!(rows.len(), 3);
    assert_eq!(
        rows[0],
        ("2025-12-31".to_string(), -125000, Some(s.potraviny.clone()), Some(s.pekaren.clone()), "rožky".to_string()),
        "bežný výdaj: kategória aj príjemca resolve na UUID"
    );
    assert_eq!(
        rows[1],
        ("2026-01-08".to_string(), -9990, Some(s.ovocie.clone()), Some(s.pekaren.clone()), "Nákup ovocia".to_string()),
        "cesta Potraviny:Ovocie resolve na list Ovocie"
    );
    assert_eq!(
        rows[2],
        ("2026-01-06".to_string(), 150000, Some(s.prijem.clone()), Some(s.zamestnavatel.clone()), "plata".to_string()),
        "príjem mapuje kategóriu Príjem"
    );
}

// ---------------------------------------------------------------------------
// (2) QIF dedup bez FITID: idempotencia markeru + hlasný konflikt cross-file
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi565_mmex_qif_reimport_tejs_isteho_suboru_nula_riadkov() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi565-qif-reimport").await;

    let (status, first) = commit(&app, &s.token, &s.book_id, envelope(MMEX_QIF, &s.bezny)).await;
    assert_eq!(status, StatusCode::OK, "prvý commit: {first}");
    assert_eq!(first["applied"], json!(3));
    let after_first = counts(&shared);

    // Re-import tej istej súboru: QIF nemá FITID, rozhoduje idempotentný
    // marker `fin_applied_op` viazaný na fingerprint obsahu (WI 254/346).
    let (status, second) = commit(&app, &s.token, &s.book_id, envelope(MMEX_QIF, &s.bezny)).await;
    assert_eq!(status, StatusCode::OK, "re-import: {second}");
    assert_eq!(second["applied"], json!(0), "re-import = 0 nových");
    assert_eq!(second["skipped_already_applied"], json!(3), "rozhli marker, nie duplicita záznamu");
    assert_eq!(second["duplicate_records_skipped"], json!(0));
    assert_eq!(second["file_fingerprint"], first["file_fingerprint"], "ten istý súbor");
    assert_ne!(second["batch"], first["batch"], "dávka je nová, obsah nie");
    assert_eq!(counts(&shared), after_first, "ani jedna tabuľa sa neposunula");
}

#[tokio::test]
async fn wi565_mmex_qif_rovny_zaznam_z_ineho_suboru_hlasi_konflikt_409() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi565-qif-conflict").await;

    let (status, first) = commit(&app, &s.token, &s.book_id, envelope(MMEX_QIF, &s.bezny)).await;
    assert_eq!(status, StatusCode::OK, "prvý commit: {first}");
    let before = counts(&shared);
    let rows_before = written_txns(&shared, &s.book_id);

    // INÝ súbor (iný bajt — komentar na konci), záznamy identické: iný
    // fingerprint → iný `op_id` → marker nepreskočí; derivované `tx_id` je
    // však to isté (identita QIF záznamu bez FITID) → UNIQUE v projekcii →
    // hlasný konflikt s rollbackom. Takto existujúca semantika funguje —
    // fixture ju pinuje, nevymýšľa novú.
    let variant = format!(
        "{MMEX_QIF}\n!WI 565: variant s inými bajtmi pri identických záznamoch\n"
    );
    assert_ne!(variant, MMEX_QIF, "variant sa musí líšiť bajt po bajte");
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(&variant, &s.bezny)).await;
    assert_eq!(status, StatusCode::CONFLICT, "rovnaký záznam z iného súboru: {resp}");
    assert_eq!(resp["code"], json!("import_conflict_with_existing_data"));
    assert_eq!(counts(&shared), before, "rollback: nič sa nezmenilo");
    assert_eq!(written_txns(&shared, &s.book_id), rows_before, "prvý import ostáva ako bol");
}

// ---------------------------------------------------------------------------
// (3) MMEX QIF s lokálnym dátumom + !Type: mimo trojice
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi565_mmex_qif_datum_ddmmyyyy_hlasi_qif_bad_date_a_obalka_ho_prije() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi565-qif-datefmt").await;
    let before = counts(&shared);

    // Defaultná obálka (MM/DD/YYYY — koreň QIF) odmietne DD.MM.YYYY vetvu
    // menovito, s číslom záznamu, a nezapíše nič (atomicita).
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(MMEX_QIF_MALFORMED, &s.bezny)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "defaultná maska: {resp}");
    assert_eq!(resp["code"], json!("import_qif_record_invalid"));
    let error = resp["error"].as_str().unwrap();
    assert!(error.contains("záznam 1") && error.contains("qif_bad_date"), "{error}");
    assert_eq!(counts(&shared), before, "nezapíše sa nič");

    // Formát dátumu volí používateľ (WI 224) — obálka s date_format prijme.
    let mut body = envelope(MMEX_QIF_MALFORMED, &s.bezny);
    body["date_format"] = json!("DD.MM.YYYY");
    let (status, resp) = commit(&app, &s.token, &s.book_id, body).await;
    assert_eq!(status, StatusCode::OK, "obálka s date_format: {resp}");
    assert_eq!(resp["applied"], json!(2));
    let rows = written_txns(&shared, &s.book_id);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].0, "2025-12-31");
    assert_eq!(rows[1].0, "2026-01-06");
}

#[tokio::test]
async fn wi565_mmex_qif_type_tx_hlasi_menovity_unsupported_type() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi565-qif-type-tx").await;
    let before = counts(&shared);

    // Karta 565 spomína `!Type: Tx` (prípadne Cat/Xfor hlavičky) — importer
    // pozná uzavretú trojicu Bank/Cash/CCard; iný typ je menovitá chyba
    // `qif_unsupported_type` v obálke `import_parse_failed`. Žiadny nový
    // kód sa nevymýšľa.
    let qif = "!Type: Tx\nD12/31/2025\nT-10.00\nLPotraviny\n^\n";
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(qif, &s.bezny)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{resp}");
    assert_eq!(resp["code"], json!("import_parse_failed"));
    let error = resp["error"].as_str().unwrap();
    assert!(error.contains("qif_unsupported_type"), "kód stroja QIF vo vete: {error}");
    assert!(error.contains("Tx"), "veta menuje typ, ktorý súbor niesol: {error}");
    assert_eq!(counts(&shared), before);
}

// ---------------------------------------------------------------------------
// (4) MMEX OFX: zápis + FITID dedup
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi565_mmex_ofx_import_zapise_a_fitid_dedup_na_reimport() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi565-ofx-basic").await;
    let before = counts(&shared);

    let (status, first) = commit(&app, &s.token, &s.book_id, envelope(MMEX_OFX, &s.bezny)).await;
    assert_eq!(status, StatusCode::OK, "commit: {first}");
    assert_eq!(first["detected_format"], json!("ofx"));
    assert_eq!(first["ofx_format"], json!("SGML"), "fixture je OFX 1.x SGML");
    assert_eq!(first["applied"], json!(3));
    assert_eq!(first["records_total"], json!(3));
    assert_eq!(first["duplicate_fitid_skipped"], json!(0));
    assert_eq!(first["duplicate_fitids"], json!([]));
    // NAME/TRNTYPE sú údaje súboru, ktoré sa nikam neukladajú — hlásia sa.
    assert_eq!(first["not_imported"]["payee_name"], json!(3));
    assert_eq!(first["not_imported"]["transaction_type"], json!(3));

    let after_first = counts(&shared);
    assert_eq!(after_first.txn, before.txn + 3);
    let rows = written_txns(&shared, &s.book_id);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].1, -125000, "výdaj -1250.00 pri mierke 2");
    assert_eq!(rows[1].1, -3550, "poplatok -35.50");
    assert_eq!(rows[2].1, 150000, "príjem 1500.00");
    assert!(rows.iter().all(|r| r.2.is_none() && r.3.is_none()), "OFX ne mapuje kategóriu ani príjemcu");
    assert_eq!(rows[0].4, "rožky", "MEMO ide do poznámky");

    // Re-import toho istého súboru: pred-check FITID dedupu predbehne
    // marker `fin_applied_op` — duplicity počíta `duplicate_fitid_skipped`,
    // `skipped_already_applied` zostáva 0 (doktrína WI 346 rez 2).
    let (status, second) = commit(&app, &s.token, &s.book_id, envelope(MMEX_OFX, &s.bezny)).await;
    assert_eq!(status, StatusCode::OK, "re-import: {second}");
    assert_eq!(second["applied"], json!(0), "rovnaký FITID sa druhýkrát nezapíše");
    assert_eq!(second["duplicate_fitid_skipped"], json!(3));
    assert_eq!(second["skipped_already_applied"], json!(0), "rozhli pravidlo FITID, nie marker");
    assert_eq!(
        second["duplicate_fitids"],
        json!([
            {"record_no": 1, "fitid": "MMEX-OFX-0001", "reason": "already_in_book"},
            {"record_no": 2, "fitid": "MMEX-OFX-0002", "reason": "already_in_book"},
            {"record_no": 3, "fitid": "MMEX-OFX-0003", "reason": "already_in_book"},
        ]),
        "duplicity menovito s číslom záznamu a FITID"
    );
    assert_eq!(second["file_fingerprint"], first["file_fingerprint"], "ten istý súbor");
    assert_ne!(second["batch"], first["batch"], "dávka je nová, obsah nie");
    assert_eq!(counts(&shared), after_first, "ani jedna tabuľa sa neposunula");
}

#[tokio::test]
async fn wi565_mmex_ofx_rovny_fitid_z_ineho_suboru_sa_nezapise() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi565-ofx-fitid").await;
    let account = s.bezny.clone();

    let (status, first) = commit(&app, &s.token, &s.book_id, envelope(MMEX_OFX, &account)).await;
    assert_eq!(status, StatusCode::OK, "commit A: {first}");
    assert_eq!(first["applied"], json!(3));
    let before = counts(&shared);

    // INÝ súbor: iný DTSERVER (iné bajty, iný fingerprint) — rovnaké FITID.
    let variant = MMEX_OFX.replace("20260103120000", "20260204130000");
    assert_ne!(variant, MMEX_OFX, "variant sa musí líšiť bajt po bajte");

    let (status, second) = commit(&app, &s.token, &s.book_id, envelope(&variant, &account)).await;
    assert_eq!(status, StatusCode::OK, "druhý FITID nie je chyba, to je skip: {second}");
    assert_eq!(second["applied"], json!(0), "rovnaký FITID sa druhýkrát nezapíše");
    assert_eq!(second["ops_total"], json!(0));
    assert_eq!(second["duplicate_fitid_skipped"], json!(3));
    assert_eq!(second["skipped_already_applied"], json!(0), "rozhlo pravidlo FITID, nie marker");
    assert_ne!(
        first["file_fingerprint"].as_str().unwrap(),
        second["file_fingerprint"].as_str().unwrap(),
        "iný súbor = iný odtlačok; rozhodol FITID, nie marker"
    );
    assert_eq!(counts(&shared), before, "nepridá sa ani jeden riadok");
    assert_eq!(written_txns(&shared, &s.book_id).len(), 3, "žiadne navyše transakcie");
}

#[tokio::test]
async fn wi565_mmex_ofx_chybajuci_fitid_hlasi_menovity_error() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi565-ofx-malformed").await;
    let before = counts(&shared);

    // Druhý blok STMTTRN neobsahuje FITID — bez neho nieto čo deduplikovať.
    // Chyba končí commit skôr, než sa otvorí transakcia (atomicita).
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(MMEX_OFX_MALFORMED, &s.bezny)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "chýbajúci FITID: {resp}");
    assert_eq!(resp["code"], json!("import_ofx_record_invalid"));
    let error = resp["error"].as_str().unwrap();
    assert!(error.contains("záznam 2") && error.contains("ofx_missing_fitid"), "{error}");
    assert_eq!(counts(&shared), before, "nezapíše sa nič");
    assert!(written_txns(&shared, &s.book_id).is_empty());
}

// ---------------------------------------------------------------------------
// (5) Banková OFX varianta (OFX 2.x XML, stredoeurópska banka)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi565_bank_ofx_import_mapuje_podla_dokumentovanej_schema() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi565-ofx-bank").await;

    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(BANK_OFX, &s.bezny)).await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    assert_eq!(resp["detected_format"], json!("ofx"));
    assert_eq!(resp["ofx_format"], json!("XML"), "fixture je OFX 2.x XML");
    assert_eq!(resp["applied"], json!(4));
    assert_eq!(resp["records_total"], json!(4));
    assert_eq!(resp["duplicate_fitid_skipped"], json!(0));
    assert_eq!(resp["currency_scale"], json!(2));
    // NAME/PAYEE/TRNTYPE sú voľné údaje — import príjemcu nekladie, TRNTYPE
    // nie je filter; prítomnosť sa hlási v not_imported (WI 346 rez 2).
    assert_eq!(
        resp["not_imported"]["payee_name"],
        json!(3),
        "štyri záznamy, tri s NAME — PAYEE sa nepočíta (prázne NAME sa neprepisuje)"
    );
    assert_eq!(resp["not_imported"]["transaction_type"], json!(4), "TRNTYPE je voľný údaj, hlási sa");

    // Mapovanie: znamienko TRNAMT priamo, dátum z DTSTART, MEMO → poznámka
    // (s rozbalenými entitami `&amp;`), bez kategórie a príjemcu.
    let rows = written_txns(&shared, &s.book_id);
    assert_eq!(rows.len(), 4);
    assert_eq!(
        rows[0],
        ("2025-12-05".to_string(), -1250, None, None, "Platba za tovar & doprava".to_string()),
        "entity &amp; rozbalená v poznámke"
    );
    assert_eq!(
        rows[1],
        ("2025-12-15".to_string(), -500, None, None, "hotovostný výdaj".to_string()),
        "záznam s PAYEE bez NAME"
    );
    assert_eq!(
        rows[2],
        ("2025-12-31".to_string(), -90, None, None, "december 2025".to_string()),
        "poplatok BANKFEE sa napísať má (TRNTYPE nie je filter)"
    );
    assert_eq!(
        rows[3],
        ("2025-12-24".to_string(), 150000, None, None, "plata".to_string()),
        "kladná suma = príjem"
    );
}

// ---------------------------------------------------------------------------
// (6) Round-trip: export knihy → re-import
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi565_qif_export_book_roundtrip_pocet_a_sucty() {
    let shared = store();
    let app = router_with(shared.clone());
    let a = setup(&shared, &app, "wi565-rt-qif-a").await;

    let (status, resp) = commit(&app, &a.token, &a.book_id, envelope(MMEX_QIF, &a.bezny)).await;
    assert_eq!(status, StatusCode::OK, "import do A: {resp}");
    assert_eq!(resp["applied"], json!(3));

    let (status, bytes) = export_bytes(&app, &a.token, &a.book_id, "qif").await;
    assert_eq!(status, StatusCode::OK, "export qif: {bytes:?}");
    let exported = String::from_utf8(bytes).expect("UTF-8");
    assert!(exported.starts_with("!Type:Bank"), "export začína `!Type:`:\n{exported}");
    assert!(exported.contains("^"), "záznamy QIF oddeluje ^:\n{exported}");

    // Re-import do novej knihy tej istej schémy; kniha exportuje dátumy v
    // svojom maske (default `YYYY-MM-DD`), obálka ju menuje.
    let b = setup(&shared, &app, "wi565-rt-qif-b").await;
    let mut body = envelope(&exported, &b.bezny);
    body["date_format"] = json!("YYYY-MM-DD");
    let (status, resp) = commit(&app, &b.token, &b.book_id, body).await;
    assert_eq!(status, StatusCode::OK, "re-import do B: {resp}");
    assert_eq!(resp["applied"], json!(3), "export round-tripuje počet");
    assert_eq!(resp["duplicate_records_skipped"], json!(0));

    let sum_a: i64 = txn_summary(&shared, &a.book_id).iter().map(|r| r.1).sum();
    let sum_b: i64 = txn_summary(&shared, &b.book_id).iter().map(|r| r.1).sum();
    assert_eq!(sum_a, sum_b, "rovnaký súčet");
    assert_eq!(
        txn_summary(&shared, &a.book_id),
        txn_summary(&shared, &b.book_id),
        "rovnaký počet, dátumy, sumy, príjemcovia, kategórie aj poznámky"
    );
}

#[tokio::test]
async fn wi565_ofx_export_book_roundtrip_pocet_a_sucty() {
    let shared = store();
    let app = router_with(shared.clone());
    let a = setup(&shared, &app, "wi565-rt-ofx-a").await;

    let (status, resp) = commit(&app, &a.token, &a.book_id, envelope(MMEX_OFX, &a.bezny)).await;
    assert_eq!(status, StatusCode::OK, "import do A: {resp}");
    assert_eq!(resp["applied"], json!(3));

    let (status, bytes) = export_bytes(&app, &a.token, &a.book_id, "ofx").await;
    assert_eq!(status, StatusCode::OK, "export ofx: {bytes:?}");
    let exported = String::from_utf8(bytes).expect("UTF-8");
    assert!(exported.starts_with("OFXHEADER:"), "export začína OFX hlavičkou:\n{exported}");
    assert!(exported.contains("<FITID>MYHSN-"), "FITID export derivuje zo source_id:\n{exported}");

    // Re-import do novej knihy: FITID dedup má prázdnu knihu, takže sa
    // zapíše všetko; OFX poznámku round-tripuje cez MEMO (NAME sa neukladá).
    let b = setup(&shared, &app, "wi565-rt-ofx-b").await;
    let (status, resp) = commit(&app, &b.token, &b.book_id, envelope(&exported, &b.bezny)).await;
    assert_eq!(status, StatusCode::OK, "re-import do B: {resp}");
    assert_eq!(resp["applied"], json!(3), "export round-tripuje počet");
    assert_eq!(resp["duplicate_fitid_skipped"], json!(0), "kniha B je prázdna");

    let sum_a: i64 = txn_summary(&shared, &a.book_id).iter().map(|r| r.1).sum();
    let sum_b: i64 = txn_summary(&shared, &b.book_id).iter().map(|r| r.1).sum();
    assert_eq!(sum_a, sum_b, "rovnaký súčet");
    assert_eq!(
        txn_summary(&shared, &a.book_id),
        txn_summary(&shared, &b.book_id),
        "rovnaký počet, dátumy, sumy aj poznámky"
    );
}