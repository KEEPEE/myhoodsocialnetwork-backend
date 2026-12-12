#![cfg(feature = "module-finance")]
//! **WI 345 (F19d, G5d):** zápis CSV importu do knihy s mapovaním stĺpcov.
//!
//! Testy sú **cez REST** (celý router, JSON obálkou telom), nie cez
//! knižnicu — rovnaká vrstva ako `finance_wi255_mmex_import_commit.rs`,
//! pretože kartou sledované pravidlo je „commit prijíma CSV a zapisuje tou
//! istou atomickou cestou ako `.mmb`".
//!
//! # Čo strážia (mená doslovne zo zadania karty)
//!
//! * `wi345_commit_csv_zapise_transakcie_cez_rovnaku_write_cestu`
//! * `wi345_druhy_commit_tejs_isteho_suboru_nula_riadkov_v_ziadnej_tabulke`
//! * `wi345_duplikatny_riadok_v_subore_sa_nezapise_druhykrat`
//! * `wi345_neparsovatelna_suma_hlasia_cislo_riadku_a_nezapise_sa_nic` (D-127)
//! * `wi345_zle_mapovanie_hlasia_menovito_a_db_sa_nezmeni`
//! * `wi345_chybajuca_kategoria_hlasia_cislo_riadku`
//! * `wi345_mierku_meny_dictuje_cielovy_ucet` (D-75, žiadne f64)
//! * `wi345_import_undo_funguje_na_csv_davke` (WI 300)
//! * `wi345_raw_mmb_telo_je_stale_na_vetve_mmb` (spätná kompatibilita)
//! * `wi345_hruby_csv_text_stale_hlasia_import_format_unsupported`
//! * `wi345_obalka_odmieta_nezname_kluce_a_mierku_uctu`
//! * `wi345_fixtura_csv_import_commit_drzi_zivu_odpoved` (D-69)
//!
//! # Prečo tento súbor neobsahuje názvy MMEX tabuliek
//!
//! Clean-room stráž D-104/D-143 skenuje celý repozitár a vyžaduje `mmex` v
//! ceste každého sledovaného súboru, ktorý nesie MMEX schémové
//! identifikátory. Tento súbor ich **nepotrebuje**: CSV vstup je text, a
//! dôkaz, že `.mmb` write-cesta sa nezmenila, merajú iné ciele —
//! `finance_wi255_mmex_import_commit.rs` (zapisuje `.mmb` cez REST) a
//! `finance_wi308_mmex_import_contracts.rs` (pinuje odpoveď `.mmb` commitu
//! bajt od bajtu). Názov súboru preto obsahuje `csv` (pravidlo karty: nový
//! testovací terget len s `csv` v názve) a nie `mmex`.
//!
//! # Kontraktová fixtúra (D-69)
//!
//! `contracts/finance/csv_import_commit.json` — **plochá lokalita**, nie
//! `mmex/`: odpoveď CSV commitu neobsahuje ani jeden MMEX schémový
//! identifikátor (namerané: `not_imported` kľúče sú `transaction_number` a
//! `tags`, nie zdrojové tabuľky). Fixtúra vzniká z behu voči skutočnému
//! handleru a porovnáva sa bajt od bajtu (`UPDATE_CONTRACTS=1` ju prepíše).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use node::api::SharedStore;
use node::modules::finance::{ROUTES, REST_RIGHTS};
use node::store::Store;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (vzor `finance_wi255_mmex_import_commit.rs`) -------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi345-test-media")),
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
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    let json = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|e| panic!("nie JSON pre {method} {path}: {e}"))
    };
    (status, json)
}

/// Volanie s **raw bajtmi** telom (hlavička `application/octet-stream`) —
/// testuje vetvy, ktoré obálku **nevidia**.
async fn call_raw(
    app: &axum::Router,
    path: &str,
    token: Option<&str>,
    body: Vec<u8>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header("content-type", "application/octet-stream");
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    let req = builder.body(Body::from(body)).unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 26).await.unwrap();
    let json = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|e| panic!("nie JSON pre POST {path}: {e}"))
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

/// Počty riadkov v **každej** zapísanej tabuľke + v logu. Karta žiada
/// dôkaz idempotencie meraný na počtoch, nie na odpovedi.
fn table_counts(shared: &SharedStore) -> (i64, i64, i64, i64, i64, i64) {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let q = |sql: &str| -> i64 {
        s.read_conn()
            .query_row(sql, [], |row| row.get::<_, i64>(0))
            .expect("počet riadkov")
    };
    (
        q("SELECT COUNT(*) FROM fin_account"),
        q("SELECT COUNT(*) FROM fin_category"),
        q("SELECT COUNT(*) FROM fin_payee"),
        q("SELECT COUNT(*) FROM fin_transaction"),
        q("SELECT COUNT(*) FROM fin_applied_op"),
        q("SELECT COUNT(*) FROM records"),
    )
}

/// Sumy a dátumy zapisovaných položok, zoradené — dôkaz, že sa nezapísala
/// ani jedna navyše a že i64 minor units sedí na mierku účtu.
fn written_txns(shared: &SharedStore, book_id: &str) -> Vec<(String, i64, String, Option<String>)> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let mut stmt = s
        .read_conn()
        .prepare(
            "SELECT date, amount, note, category_id FROM fin_transaction \
             WHERE book_id = ?1 ORDER BY date, amount",
        )
        .expect("prepare");
    let rows = stmt
        .query_map([book_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })
        .expect("query");
    rows.collect::<rusqlite::Result<Vec<_>>>().expect("rows")
}

// --- CSV vstupy ------------------------------------------------------------

/// Štandardný vstup: `;` oddeľovač, `,` desatinná čiarka, `YYYY-MM-DD`.
/// Tri dátové riadky (fyzicky riadky 2–4), všetky kategórie aj príjemcovia
/// existujú.
const CSV_OK: &str = "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
                     2026-01-05;Pekáreň;-12,50;Jedlo:Raňajky;rožky\n\
                     2026-01-06;Zamestnávateľ;1500,00;Príjem;plata\n\
                     2026-01-07;Tanko;-38,00;Doprava;nafta\n";

/// Obálka: `file` je **hex** (precedens `finance_backup`, `base64` je v
/// `crates/node/Cargo.toml` len dev-dependency).
fn envelope(csv: &str, account_id: &str, extra: Option<Value>) -> Value {
    let mut body = json!({
        "file": to_hex_local(csv.as_bytes()),
        "account_id": account_id,
        "delimiter": ";",
        "decimal_sep": ",",
    });
    if let Some(e) = extra {
        for (k, v) in e.as_object().expect("extra je objekt") {
            body[k] = v.clone();
        }
    }
    body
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

/// Kniha s účtom (EUR, skala 2), kategóriami `Jedlo:Raňajky`, `Príjem`,
/// `Doprava` a príjemcami `Pekáreň`, `Zamestnávateľ`, `Tanko`.
struct Setup {
    book_id: String,
    token: String,
    account_id: String,
}

async fn setup(shared: &SharedStore, app: &axum::Router, user: &str) -> Setup {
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
    Setup {
        book_id,
        token,
        account_id,
    }
}

// ---------------------------------------------------------------------------
// (1) ZÁPIS: CSV commit zapisuje tou istou write-cestou ako `.mmb`
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi345_commit_csv_zapise_transakcie_cez_rovnaku_write_cestu() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi345-write").await;
    let before = table_counts(&shared);

    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(CSV_OK, &s.account_id, None)).await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    assert_eq!(resp["detected_format"], json!("csv"));
    assert_eq!(resp["applied"], json!(3), "tri operácie aplikované: {resp}");
    assert_eq!(resp["skipped_already_applied"], json!(0));
    assert_eq!(resp["ops_total"], json!(3));
    assert_eq!(resp["per_table"]["fin_transaction"], json!(3));
    assert_eq!(resp["duplicate_rows_skipped"], json!(0));
    assert_eq!(resp["currency_scale"], json!(2), "mierka účta EUR = 2");
    assert_eq!(resp["account_id"], json!(s.account_id));
    assert_eq!(resp["rows_total"], json!(3));
    assert_eq!(resp["not_imported"], json!({}));
    // `batch` je UUID dávky — bez neho by `import/undo` (WI 300) nemal čo hľadať.
    assert!(resp["batch"].as_str().unwrap().len() == 36, "batch uuid: {resp}");
    assert_eq!(resp["size_bytes"], json!(CSV_OK.len()));

    // Dôkaz **v úložni**: 3 položky, log má 3 operácie + 3 markery.
    let after = table_counts(&shared);
    assert_eq!(after.3, before.3 + 3, "fin_transaction");
    assert_eq!(after.4, before.4 + 3, "fin_applied_op");
    assert_eq!(after.5, before.5 + 3, "records (ledger kanál knihy)");
    assert_eq!(after.0, before.0, "účtov pribudnúť nesmie");
    assert_eq!(after.1, before.1, "kategórií pribudnúť nesmie");
    assert_eq!(after.2, before.2, "príjemcov pribudnúť nesmie");

    // Sumy sú i64 **minor units v miere účtu** (D-35/D-75): −12,50 → −1250.
    // `written_txns` radí po dátume, preto riadok 01-05, potom 01-06, 01-07.
    let rows = written_txns(&shared, &s.book_id);
    assert_eq!(rows.len(), 3);
    assert_eq!((rows[0].0.as_str(), rows[0].1), ("2026-01-05", -1250), "Jedlo:Raňajky −12,50 → −1250");
    assert_eq!((rows[1].0.as_str(), rows[1].1), ("2026-01-06", 150000), "Príjem 1500,00 → 150000");
    assert_eq!((rows[2].0.as_str(), rows[2].1), ("2026-01-07", -3800), "Doprava −38,00 → −3800");
    // Kategória sa rezervovala **menom** na existujúce ID (hĺbka 2).
    assert!(!rows[0].3.as_deref().unwrap_or_default().is_empty());
}

// ---------------------------------------------------------------------------
// (2) Idempotencia: re-import toho istého súboru = 0 nových riadkov
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi345_druhy_commit_tejs_isteho_suboru_nula_riadkov_v_ziadnej_tabulke() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi345-idem").await;

    let (status, first) = commit(&app, &s.token, &s.book_id, envelope(CSV_OK, &s.account_id, None)).await;
    assert_eq!(status, StatusCode::OK, "prvý commit: {first}");
    let after_first = table_counts(&shared);

    let (status, second) = commit(&app, &s.token, &s.book_id, envelope(CSV_OK, &s.account_id, None)).await;
    assert_eq!(status, StatusCode::OK, "druhý commit: {second}");
    assert_eq!(second["applied"], json!(0), "nula aplikovaných: {second}");
    assert_eq!(second["skipped_already_applied"], json!(3), "všetky preskočené: {second}");
    assert_eq!(second["per_table"]["fin_transaction"], json!(3), "plán je ten istý");
    // Ten istý súbor = ten istý odtlačok, a ten vstupuje do `op_id`.
    assert_eq!(second["file_fingerprint"], first["file_fingerprint"]);

    // **Nula nových riadkov v každej tabuľke** — nie len v projekcii.
    let after_second = table_counts(&shared);
    assert_eq!(after_second, after_first, "žiadna tabuľka sa neposunula");
    assert_eq!(written_txns(&shared, &s.book_id).len(), 3);
}

// ---------------------------------------------------------------------------
// (3) Duplicitný riadok v jednom súbore sa nezapíše druhýkrát
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi345_duplikatny_riadok_v_subore_sa_nezapise_druhykrat() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi345-dup").await;
    let before = table_counts(&shared);

    // Riadok 2 sa opakuje ako riadok 4 (dátum+suma+príjemca+poznámka).
    let csv = "Dátum;Príjemca;Suma;Kategória;Poznámky\n\
               2026-02-01;Pekáreň;-12,50;Jedlo;rožky\n\
               2026-02-02;Tanko;-8,00;Doprava;nafta\n\
               2026-02-01;Pekáreň;-12,50;Jedlo;rožky\n";
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(csv, &s.account_id, None)).await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    assert_eq!(resp["rows_total"], json!(3), "tri riadky načítané");
    assert_eq!(resp["ops_total"], json!(2), "plánované dve operácie: {resp}");
    assert_eq!(resp["applied"], json!(2));
    assert_eq!(resp["duplicate_rows_skipped"], json!(1), "jeden duplikát preskočený: {resp}");

    let after = table_counts(&shared);
    assert_eq!(after.3, before.3 + 2, "len dve položky");
    assert_eq!(after.4, before.4 + 2, "len dva markery");
    assert_eq!(written_txns(&shared, &s.book_id).len(), 2);
}

// ---------------------------------------------------------------------------
// (4) Neparsovateľná suma = menovitá chyba s číslom riadku, nič sa nezapíše
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi345_neparsovatelna_suma_hlasia_cislo_riadku_a_nezapise_sa_nic() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi345-suma").await;
    let before = table_counts(&shared);

    // Riadok 4 (fyzicky) má sumu so zlým grupovaním: `1.234,560` má
    // tri desatinné miesta pri mierke 2 → `csv_amount_precision`.
    let csv = "Dátum;Príjemca;Suma;Kategória\n\
               2026-03-01;Pekáreň;-12,50;Jedlo\n\
               2026-03-02;Tanko;-8,00;Doprava\n\
               2026-03-03;Zamestnávateľ;1.234,560;Príjem\n";
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(csv, &s.account_id, None)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "zlá suma: {resp}");
    assert_eq!(resp["code"], json!("import_csv_row_invalid"));
    let error = resp["error"].as_str().unwrap();
    assert!(error.contains("riadok 4"), "číslo riadku v vete: {error}");
    assert!(error.contains("csv_amount_precision"), "menovitý kód riadku: {error}");
    // D-127: interné názvy schémy sa do vety nedostanú.
    assert!(!error.contains("fin_"), "veta nesmie niesť názvy schémy: {error}");

    // **Atómové:** ani jeden riadok sa nezapísal, hoci prvé dva boli platné.
    let after = table_counts(&shared);
    assert_eq!(after, before, "nezapíše sa nič: {after:?} vs {before:?}");
    assert_eq!(written_txns(&shared, &s.book_id).len(), 0);
}

// ---------------------------------------------------------------------------
// (5) Zlé mapovanie = menovitá chyba, db sa nemení
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi345_zle_mapovanie_hlasia_menovito_a_db_sa_nezmeni() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi345-map").await;
    let before = table_counts(&shared);

    // `pole` nie je v uzavretej množine `Field::parse`.
    let (status, resp) = commit(
        &app,
        &s.token,
        &s.book_id,
        envelope(
            CSV_OK,
            &s.account_id,
            Some(json!({"mapping": [{"column": "Suma", "field": "pole"}]})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "zlé mapovanie: {resp}");
    // **WI 390 (D-127):** mapa má vlastný menovitý kód — klient nesmie
    // rozlišovať variant `MapError` z reťazca.
    assert_eq!(resp["code"], json!("import_csv_map_unknown_field"), "{resp}");
    let error = resp["error"].as_str().unwrap();
    assert!(error.contains("map_unknown_field"), "menovitý kód mapovania: {error}");
    assert!(error.contains("pole"), "veta menuje pole: {error}");

    let after = table_counts(&shared);
    assert_eq!(after, before, "db sa nemení");
}

/// Explicitné mapovanie **iného** stĺpca je kanál, ktorý automatická
/// tokenová tabuľka nepozná: stĺpec `Odber` by automaticky skončil ako
/// `ignored_column` a mapa by nemala pole sumy → `map_missing_field`.
#[tokio::test]
async fn wi345_explicitne_mapovanie_stlpcov_prepise_automaticke() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi345-mapok").await;

    let csv = "Dátum;Príjemca;Odber;Kategória;Poznámky\n\
               2026-04-01;Pekáreň;3,50;Jedlo;rožky\n";
    let body = envelope(csv, &s.account_id, None);

    // Bez mapovania: `Odber` sa neignoruje ticho, mapa nemá sumu.
    let (status, resp) = commit(&app, &s.token, &s.book_id, body.clone()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "bez mapovania: {resp}");
    // **WI 390 (D-127):** chýbajúce pole mapovania má vlastný menovitý kód.
    assert_eq!(resp["code"], json!("import_csv_map_missing_field"));
    assert!(
        resp["error"].as_str().unwrap().contains("map_missing_field"),
        "veta menuje chýbajúce pole: {resp}"
    );

    // S explicitným mapovaním ten istý súbor zapíše.
    let mapped = envelope(
        csv,
        &s.account_id,
        Some(json!({"mapping": [{"column": "Odber", "field": "withdrawal"}]})),
    );
    let (status, resp) = commit(&app, &s.token, &s.book_id, mapped).await;
    assert_eq!(status, StatusCode::OK, "s mapovaním: {resp}");
    assert_eq!(resp["applied"], json!(1));
    let rows = written_txns(&shared, &s.book_id);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1, -350, "stĺpec `withdrawal` → záporná suma");
    assert_eq!(rows[0].0, "2026-04-01");
}

// ---------------------------------------------------------------------------
// (6) Chýbajúca kategória = chyba riadku (import ju nezakladá)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi345_chybajuca_kategoria_hlasia_cislo_riadku() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi345-kat").await;
    let before = table_counts(&shared);

    let csv = "Dátum;Príjemca;Suma;Kategória\n\
               2026-05-01;Pekáreň;-12,50;Jedlo\n\
               2026-05-02;Tanko;-8,00;Neexistuje:Podkategória\n";
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(csv, &s.account_id, None)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "chýbajúca kategória: {resp}");
    assert_eq!(resp["code"], json!("import_csv_row_invalid"));
    let error = resp["error"].as_str().unwrap();
    assert!(error.contains("riadok 3"), "číslo riadku: {error}");
    assert!(error.contains("csv_category_not_found"), "menovitý kód: {error}");
    assert!(error.contains("nezakladá"), "veta povie, prečo: {error}");

    let after = table_counts(&shared);
    assert_eq!(after, before, "ani kategória, ani položka sa nevytvorí");
}

// ---------------------------------------------------------------------------
// (7) Mierku meny diktuje cieľový účet (D-75), nie default a nie klient
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi345_mierku_meny_dictuje_cielovy_ucet() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi345-scale").await;

    // Druhý účet v JPY — ISO 4217 skala **0** (`iso_currency_scale`,
    // finance.rs). Ten istý text súboru sa musí previesť inak.
    let jpy = make_account(
        &app,
        &s.token,
        &s.book_id,
        json!({"name": "JPY účet", "type": "checking", "currency": "JPY"}),
    )
    .await;
    let csv = "Dátum;Príjemca;Suma;Kategória\n2026-06-01;Pekáreň;-12,50;Jedlo\n";

    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(csv, &jpy, None)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "JPY skala 0 neprijme 2 miesta: {resp}");
    assert_eq!(resp["code"], json!("import_csv_row_invalid"));
    let error = resp["error"].as_str().unwrap();
    assert!(error.contains("riadok 2"), "číslo riadku: {error}");
    assert!(error.contains("csv_amount_precision"), "mierka účta diktuje počet miest: {error}");
    assert_eq!(written_txns(&shared, &s.book_id).len(), 0, "nezapíše sa nič");

    // Celá čísla v JPY: minor units sa rovnajú hlavným jednotkám (scale 0).
    let csv_jpy = "Dátum;Príjemca;Suma;Kategória\n2026-06-01;Pekáreň;-1250;Jedlo\n";
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(csv_jpy, &jpy, None)).await;
    assert_eq!(status, StatusCode::OK, "JPY commit: {resp}");
    assert_eq!(resp["currency_scale"], json!(0), "mierka prišla z účta: {resp}");
    let rows = written_txns(&shared, &s.book_id);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1, -1250, "i64 minor units pri scale 0 = −1250");
}

// ---------------------------------------------------------------------------
// (8) `import/undo` funguje aj na CSV dávke (WI 300)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi345_import_undo_funguje_na_csv_davke() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi345-undo").await;
    let before = table_counts(&shared);

    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(CSV_OK, &s.account_id, None)).await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    let batch = resp["batch"].as_str().unwrap().to_string();
    let after_commit = table_counts(&shared);
    assert_eq!(after_commit.3, before.3 + 3);

    let undo_url = format!("/m/finance/books/{}/import/undo", s.book_id);
    let (status, undo) = call(
        &app,
        Method::POST,
        &undo_url,
        Some(&s.token),
        Some(json!({"batch_id": batch})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "undo CSV dávky: {undo}");
    assert_eq!(undo["compensated"], json!(3), "tri kompenzované: {undo}");
    assert_eq!(undo["skipped_already_applied"], json!(0));
    assert_eq!(undo["targets"].as_array().unwrap().len(), 3);
    assert_eq!(undo["targets"][0]["target_type"], json!("txn_create"));

    // Kompenzácia `txn_create` je `txn_delete` (uzavretá množina
    // `UNDO_TARGET_TYPES`, mmex_import.rs:1930-1942) — importované položky
    // sa **vrátia** z úložne, nie odhlásia do koša: koš (D-09) je stav
    // používateľa, návrat dávky je stav pred importom. Log rástol o
    // kompenzačné operácie, nič sa z neho nemazalo.
    let after_undo = table_counts(&shared);
    assert_eq!(after_undo.3, before.3, "počet položiek je späť pred importom");
    // **WI 396 (rozhodnutie riaditeľa #4694, variant B):** undo maže dedup
    // markery **vrátenej dávky** a kompenzácie si prinášajú svoje. Počet
    // markerov je preto **rovnaký** ako po commite — nie o 3 vyšší, čo tu
    // pinował variant A (`after_commit.4 + 3`).
    assert_eq!(
        after_undo.4, after_commit.4,
        "3 markery dávky zmazané, 3 kompenzačné pribudnuté"
    );
    assert_eq!(after_undo.5, after_commit.5 + 3, "log narástol, nemazal sa");
    let s2 = shared.lock().unwrap_or_else(|p| p.into_inner());
    let live: i64 = s2
        .read_conn()
        .query_row(
            "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1 AND trashed_on IS NULL",
            [s.book_id.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(live, 0, "žiadna živá položka po undo");
}

/// Undo je idempotentné aj pre CSV dávku (druhý undo nič nedoplní).
#[tokio::test]
async fn wi345_undo_csv_davky_druhykrat_prida_nulu() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi345-undo2").await;
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(CSV_OK, &s.account_id, None)).await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    let batch = resp["batch"].as_str().unwrap().to_string();
    let url = format!("/m/finance/books/{}/import/undo", s.book_id);

    let (first_status, first) = call(&app, Method::POST, &url, Some(&s.token), Some(json!({"batch_id": batch}))).await;
    assert_eq!(first_status, StatusCode::OK, "{first}");
    let after_first = table_counts(&shared);

    let (second_status, second) = call(&app, Method::POST, &url, Some(&s.token), Some(json!({"batch_id": batch}))).await;
    assert_eq!(second_status, StatusCode::OK, "{second}");
    assert_eq!(second["compensated"], json!(0), "druhý undo nič nekompenzuje: {second}");
    assert_eq!(second["skipped_already_applied"], json!(3));
    assert_eq!(table_counts(&shared), after_first, "úložňa sa neposunula");
}

// ---------------------------------------------------------------------------
// (9) Spätná kompatibilita: `.mmb` vetva a hrubý CSV text sa nemení
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi345_hruby_csv_text_stale_hlasia_import_format_unsupported() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi345-raw").await;
    let before = table_counts(&shared);

    // Presne telo zo stráže `wi255_commit_csv_hlasia_import_format_unsupported`:
    // hrubý CSV text **nie je** JSON objekt s kľúčom `file`, takže padá do
    // tretej vetvy rozhodovania a správanie routy sa mu nemení.
    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        b"Datum;Suma;Prijemca\n2026-01-01;-10,00;Albert\n".to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "hrubý CSV: {resp}");
    assert_eq!(resp["code"], json!("import_format_unsupported"));
    assert!(resp["error"].as_str().unwrap().contains("csv"), "veta menuje formát: {resp}");
    assert_eq!(table_counts(&shared), before, "db sa nezmení");
}

/// Telo s `SQLite format 3\0` **nesmie** byť CSV vetva: musí zostať na
/// `.mmb` vetve (otvorenie read-only → verijná stena). Dôkaz, že
/// dispatch neprečítal raw `.mmb` ako obálku.
#[tokio::test]
async fn wi345_raw_mmb_telo_je_stale_na_vetve_mmb() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi345-magic").await;

    // Platná prázdna SQLite databáza (bez MMEX tabuliek — clean-room D-104):
    // magic sedí, read-only otvorenie prejde, verziu nájsť nedokáže.
    let path = std::env::temp_dir().join(format!("wi345-empty-{}.sqlite", std::process::id()));
    {
        let conn = Connection::open(&path).expect("prázdna SQLite");
        conn.execute_batch("PRAGMA user_version = 0;").expect("user_version");
    }
    let bytes = std::fs::read(&path).expect("bajty");
    let _ = std::fs::remove_file(&path);
    assert_eq!(&bytes[..16], b"SQLite format 3\0", "magic");

    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        bytes,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "prázdna .mmb: {resp}");
    // Kód z `.mmb` vetvy (`open_mmb_readonly` → verijná stena), NIE z CSV
    // vetvy a nie `import_format_unsupported`.
    assert_eq!(resp["code"], json!("import_file_unreadable"), "{resp}");
}

// ---------------------------------------------------------------------------
// (10) Obálka: neznámy kľúč a mierka účta sú menovité chyby
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi345_obalka_odmieta_nezname_kluce_a_mierku_uctu() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi345-keys").await;
    let before = table_counts(&shared);

    // `currency_scale` klient neposielava — mierku diktuje účet (D-75).
    let (status, resp) = commit(
        &app,
        &s.token,
        &s.book_id,
        envelope(CSV_OK, &s.account_id, Some(json!({"currency_scale": 4}))),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "mierka od klienta: {resp}");
    assert_eq!(resp["code"], json!("import_commit_envelope_invalid"));
    assert!(resp["error"].as_str().unwrap().contains("currency_scale"), "{resp}");

    // Preklep v kľúči nesmie zmiznúť ticho (WI 162).
    let (status, resp) = commit(
        &app,
        &s.token,
        &s.book_id,
        envelope(CSV_OK, &s.account_id, Some(json!({"acount_id": s.account_id}))),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "preklep kľúča: {resp}");
    assert_eq!(resp["code"], json!("import_commit_envelope_invalid"));
    assert!(resp["error"].as_str().unwrap().contains("acount_id"), "{resp}");

    // Neplatný hex.
    let (status, resp) = commit(
        &app,
        &s.token,
        &s.book_id,
        json!({"file": "zzz", "account_id": s.account_id}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "zlý hex: {resp}");
    assert_eq!(resp["code"], json!("import_commit_file_undecodable"));

    // Neexistujúci účet → 404 `account_not_found` (tá istá abeceda ako brána).
    let ghost = "00000000-0000-4000-8000-000000000000";
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(CSV_OK, ghost, None)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "cudzí účet: {resp}");
    assert_eq!(resp["code"], json!("account_not_found"));

    assert_eq!(table_counts(&shared), before, "ani jedna chyba nič nezapísala");
}

// ---------------------------------------------------------------------------
// (11) `číslo` a `tagy` sa nezapisujú a nie sú ticho: `not_imported`
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi345_cislo_a_tagy_hlasia_not_imported_a_nespadnu() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi345-notimp").await;

    let csv = "Dátum;Príjemca;Suma;Kategória;Číslo;Tagy\n\
               2026-07-01;Pekáreň;-12,50;Jedlo;UV-001;dovozi\n";
    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(csv, &s.account_id, None)).await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    assert_eq!(resp["applied"], json!(1));
    // Karta menuje `číslo` medzi mapovanými poliami; stĺpec na položke nie je
    // (migrácia bez OK M2 = D-100) a prítomnosť sa nesmie ticho prejsť.
    assert_eq!(resp["not_imported"]["transaction_number"], json!(1), "{resp}");
    assert_eq!(resp["not_imported"]["tags"], json!(1), "{resp}");
}

// ---------------------------------------------------------------------------
// (12) Kontraktová fixtúra (D-69): tvar odpovede drží živý handler
// ---------------------------------------------------------------------------

fn contracts_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../contracts/finance")
        .canonicalize()
        .unwrap_or_else(|_| panic!("adresár contracts/finance musí existovať"))
}

fn normalize_json(v: &Value, ids: &[(&str, &str)]) -> Value {
    let s = serde_json::to_string_pretty(v).expect("serializacia");
    let mut s = s;
    for (real, alias) in ids {
        s = s.replace(real, alias);
    }
    serde_json::from_str(&s).expect("normalizovany json je platny")
}

fn write_or_compare(name: &str, got: &Value) {
    let path = contracts_dir().join(name);
    let want = serde_json::to_string_pretty(got).expect("pretty json") + "\n";
    if std::env::var("UPDATE_CONTRACTS").is_ok() {
        std::fs::write(&path, &want).expect("zapis fixtúry");
        return;
    }
    let old = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("chýba kontraktová fixtúra {} — spusti UPDATE_CONTRACTS=1", path.display()));
    assert_eq!(old, want, "kontrakt {} sa líši od fixtúry", name);
}

#[tokio::test]
async fn wi345_fixtura_csv_import_commit_drzi_zivu_odpoved() {
    let shared = store();
    let app = router_with(shared.clone());
    let s = setup(&shared, &app, "wi345-fixtura").await;

    let (status, resp) = commit(&app, &s.token, &s.book_id, envelope(CSV_OK, &s.account_id, None)).await;
    assert_eq!(status, StatusCode::OK, "commit: {resp}");
    // Aliasujú sa len UUID hodnoty; mená polí, typy a **hodnoty** sa strážia.
    let pinned = normalize_json(
        &resp,
        &[
            (s.book_id.as_str(), "<book_id>"),
            (s.account_id.as_str(), "<account_id>"),
            (resp["batch"].as_str().unwrap(), "<batch_id>"),
        ],
    );
    write_or_compare("csv_import_commit.json", &pinned);
}

// ---------------------------------------------------------------------------
// (13) Deklarácia: nová ruta **nepribudla** (stráž ROUTES/REST_RIGHTS)
// ---------------------------------------------------------------------------

#[test]
fn wi345_commit_csv_nepotrebuje_novu_rutu() {
    let paths: Vec<&str> = ROUTES.iter().map(|(p, _)| *p).collect();
    let import: Vec<&str> = paths.iter().copied().filter(|p| p.contains("/import/")).collect();
    // Nameraný stav: preview, commit, undo + **convert (WI 555, F21-B)** —
    // WI 345 nepridal žiadnu; WI 555 pridal `import/convert` (aditívne,
    // D-69) a pin sa aktualizuje nad ním. **+ report (WI 567, MYHSN-101 —
    // aditívne, D-69; zámerná ruta per karta WI 567 / audit #7126)** —
    // mechanický posun počtu o 1, ÚČEL testu ostáva: WI 345 (CSV commit cez
    // existujúcu rutu) nepridal žiadnu novú rutu.
    assert_eq!(import.len(), 5, "import routy: {import:?}");
    assert!(paths.contains(&"/m/finance/books/{b}/import/commit"));
    assert!(paths.contains(&"/m/finance/books/{b}/import/convert"));
    assert!(paths.contains(&"/m/finance/books/{b}/import/report/{batch_id}"));

    let rights: Vec<&str> = REST_RIGHTS.iter().map(|r| r.path).collect();
    assert_eq!(
        rights.iter().filter(|p| p.contains("/import/")).count(),
        5,
        "REST_RIGHTS pre import sa nesmú líšiť od ROUTES"
    );
}
