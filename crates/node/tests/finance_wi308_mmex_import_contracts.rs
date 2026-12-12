#![cfg(feature = "module-finance")]
//! **WI 308 — kontrakčné fixtúry pre import rodinu rout (D-69, D-74).**
//!
//! FE si vendoruje artifact `contracts/` (D-69: odpovedové fixtúry, D-74:
//! requestové fixtúry overené voči skutočnému handleru). Import rodina
//! (`POST /m/finance/books/{b}/import/preview`, `POST …/import/commit`)
//! **fixtúru nemala** — FE by si tvar odpovede musel napísať od ruky.
//! Tento súbor to končí: fixtúry vznikajú **z behu voči skutočnému
//! handleru** (celý router, raw bajty telom — nie kópia štruktúry) a
//! porovnávajú sa byte-for-byte, rovnaký mechanizmus ako
//! `finance_f18c_accounts::write_or_compare` (D-69).
//!
//! # Fixtúry, ktoré tento súbor emituje
//!
//! * `contracts/finance/mmex/import_preview.json` — odpoveď `import/preview`
//!   (náhľad syntetickej `.mmb`),
//! * `contracts/finance/mmex/import_commit.json` — odpoveď `import/commit`
//!   (commit tej istej `.mmb`; odpoveď nesie `batch`, `file_fingerprint` a od
//!   WI 399 aj `content_fingerprint`,
//!   `finance_import_commit.rs:298-302`).
//!
//! Adresárová vrstva `mmex/` **nie je kozmetika**: náhľad `.mmb` obsahuje
//! MMEX schémové identifikátory ako **dáta** (počty per zdrojová tabuľka,
//! menovité varovania) a clean-room stráž D-104/D-143 vyžaduje `mmex` v
//! ceste každého sledovaného súboru, ktorý ich nesie (precedens #3089 —
//! súbor sa presúva, stráž sa neprispôsobuje).
//!
//! Requestové fixtúry D-74 tu **neplatia**: telom import routy sú raw
//! bajty súboru (`application/octet-stream`), nie JSON telo — adresár
//! `contracts/finance/requests/` je adresár JSON telies s kľúčom `field`
//! (peňažné request fixtúry, stráž `f18f_request_fixtures`). Kontrakt
//! vstupu importu je formát súboru, nie JSON schéma; kontrakt výstupu je
//! práve táto fixtúra.
//!
//! # Stráž (jadro karty): každá import routa má fixtúru
//!
//! `wi308_straz_kazda_import_ruta_ma_fixturu` enumeruje **ROUTES**
//! (`node::modules::finance::ROUTES`, nie kópiu v teste) a pre každú
//! cestu s `/import/` tvrdí existenciu fixtúry `import_<posledný-úsek>.json`
//! v **jednej z dvoch lokalít**: `contracts/finance/mmex/` alebo
//! `contracts/finance/`.
//!
//! Lokalitu diktuje clean-room stráž D-104/D-143, nie vkus: job skenuje
//! **celý repozitár vrátane `contracts/`** (`grep -rwE "$MMEX_TABLES" .
//! --exclude-dir='*mmex*' --exclude='*mmex*'`, .gitlab-ci.yml:693-706) a
//! pri náleze `exit 1`. Fixtúra nesúca MMEX schémové identifikátory
//! (naša preview nesie `CURRENCYFORMATS_V1_do_fin_currency` a ďalšie)
//! MUSÍ byť pod cestou s `mmex`; fixtúra bez nich (undo — namerané 0
//! výskytov v MR 130!198) môže byť plochá. Invariant „každá import routa
//! má publikovanú fixtúru" je nad oboma lokalitami totožný — stráž sa
//! nezmäkčuje, len nediktuje adresár, ktorý by clean-room pravidlo
//! rovnako porušil iným smerom.
//!
//! **`import/undo` je na maine** (130!196 zlúčené) a jeho fixtúry
//! (`import_undo.json` + chybové obálky) publikuje MR 130!198 — plochá
//! lokalita, lebo neobsahujú MMEX identifikátory. Do ich merge je
//! stráž pre undo **červená a to je správne**: vyžaduje fixtúru pre
//! routu, ktorá na maine JE, a púšťa ju až keď je publikovaná.
//!
//! # Clean-room (D-104, D-143)
//!
//! Súbor obsahuje MMEX schémové identifikátory (scaffholding rusqlite,
//! doc 1019 §3) a preto má **`mmex` v názve** (konvencia repa:
//! `finance_wi251_mmex_import_preview.rs` a pod.). **Syntetické vstupy
//! (D-134):** `.mmb` stavaná testom cez rusqlite — NIE MMEX-om generovaná
//! (WI 216). Kód MMEX som nečítal.
//!
//! # Deterministickosť (D-69)
//!
//! Nestabilné hodnoty sa aliasujú (`book_id`, `batch` uuid,
//! `source_fingerprint` / `file_fingerprint` hash) — mená polí, typy a
//! hodnoty sa **nealiasujú**: presne tie sa v kontrakte strážia.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use node::api::SharedStore;
use node::modules::finance::ROUTES;
use node::store::Store;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (vzor `finance_wi255_mmex_import_commit.rs`) -------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi308-test-media")),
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
    s.put_session(&node::auth::hash_session_token(&token), &acc.id, now(), 3600)
        .unwrap();
    (acc.id, to_hex_local(&token))
}

/// Volanie s **raw telom** (upload `.mmb`, nie JSON) — presne tá cesta,
/// ktorou reálny klient import posiela.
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

async fn create_book_as(app: &axum::Router, shared: &SharedStore, username: &str) -> (String, String) {
    let (_acc, token) = make_session(shared, username, &[&seed_for(username)]);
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

// --- syntetická `.mmb` (scaffholding, NIE MMEX fixtura — D-134, WI 216) -----
// Úplne zhodná so scaffholdingom `finance_wi255_mmex_import_commit.rs`
// (1 účet EUR scale 100, 1 kategória, 1 príjemca, 2 transakcie). Názvy
// tabuliek/stĺpcov z opisu formátu doc 1019 §3.

fn tmp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("myhsn-wi308-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dočasný adresár");
    dir
}

#[rustfmt::skip]
fn create_scaffold_schema(conn: &Connection) {
    conn.execute_batch(
        "CREATE TABLE INFOTABLE_V1 (rid INTEGER PRIMARY KEY, key TEXT, value TEXT);
         CREATE TABLE ACCOUNTLIST_V1 (ACCOUNTID INTEGER PRIMARY KEY, ACCOUNTNAME TEXT, ACCOUNTTYPE TEXT, STATUS TEXT, CURRENCYID INTEGER, ACCESSINFO TEXT, INITIALBAL REAL, DELETEDTIME TEXT);
         CREATE TABLE CURRENCYFORMATS_V1 (CURRENCYID INTEGER PRIMARY KEY, CURRENCYNAME TEXT, SCALE INTEGER, CURRENCY_SYMBOL TEXT, CURRENCY_TYPE TEXT);
         CREATE TABLE CHECKINGACCOUNT_V1 (TRANSID INTEGER PRIMARY KEY, ACCOUNTID INTEGER, TOACCOUNTID INTEGER, PAYEEID INTEGER, TRANSCODE TEXT, TRANSAMOUNT REAL, TOTRANSAMOUNT REAL, STATUS TEXT, TRANSACTIONNUMBER TEXT, NOTES TEXT, CATEGID INTEGER, TRANSDATE TEXT, DELETEDTIME TEXT);
         CREATE TABLE PAYEE_V1 (PAYEEID INTEGER PRIMARY KEY, PAYEENAME TEXT, CATEGID INTEGER);
         CREATE TABLE CATEGORY_V1 (CATEGID INTEGER PRIMARY KEY, CATEGNAME TEXT, ACTIVE INTEGER, PARENTID INTEGER);",
    )
    .expect("schéma scaffoldingu (doc 1019 §3)");
}

fn scaffold_mmb_bytes(dir: &Path, tag: &str) -> Vec<u8> {
    let path = dir.join(format!("{tag}.mmb"));
    {
        let conn = Connection::open(&path).expect("scaffholding DB");
        create_scaffold_schema(&conn);
        conn.execute(
            "INSERT INTO INFOTABLE_V1 (key, value) VALUES ('DATAVERSION', '19')",
            [],
        )
        .expect("DATAVERSION");
        conn.execute(
            "INSERT INTO CURRENCYFORMATS_V1 (CURRENCYID, CURRENCYNAME, SCALE, CURRENCY_SYMBOL, CURRENCY_TYPE) VALUES (1, 'EUR', 100, 'EUR', 'Fiat')",
            [],
        )
        .expect("mena");
        conn.execute(
            "INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, CURRENCYID, INITIALBAL) VALUES (1, 'Bežný účet', 'Checking', 'Open', 1, 100.00)",
            [],
        )
        .expect("účet");
        conn.execute(
            "INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE, PARENTID) VALUES (1, 'Jedlo', 1, -1)",
            [],
        )
        .expect("kategória");
        conn.execute(
            "INSERT INTO PAYEE_V1 (PAYEEID, PAYEENAME, CATEGID) VALUES (1, 'Pekáreň', 1)",
            [],
        )
        .expect("príjemca");
        conn.execute(
            "INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, CATEGID, TRANSDATE) VALUES (1, 1, -1, 1, 'Deposit', 1500.00, 1500.00, '', 1, '2026-01-06')",
            [],
        )
        .expect("transakcia 1");
        conn.execute(
            "INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, TOTRANSAMOUNT, STATUS, CATEGID, TRANSDATE) VALUES (2, 1, -1, 1, 'Withdrawal', -12.50, -12.50, '', 1, '2026-01-05')",
            [],
        )
        .expect("transakcia 2");
        conn.execute_batch("PRAGMA user_version = 19;").expect("user_version");
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").ok();
    }
    std::fs::read(&path).expect("bajty scaffholdingu")
}

// ---------------------------------------------------------------------------
// Mechanizmus D-69 (zhodný s `finance_f18c_accounts`): bez
// `UPDATE_CONTRACTS=1` test **porovnáva** byte-for-byte (tak beží v CI
// jobe `contracts`), s `UPDATE_CONTRACTS=1` fixtúru prepíše (lokálne,
// pri zmene kontraktu). Zmena sa commitne spolu s FE kópiou (D-69 bod 6).
// ---------------------------------------------------------------------------

fn contracts_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../contracts/finance")
        .canonicalize()
        .unwrap_or_else(|_| panic!("adresár contracts/finance musí existovať"))
}

/// Normalizácia: nahradí nestále id/hash za zástupné mená, aby sa fixtúra
/// dala diffovať. Nič iné nesiaha — typy a hodnoty zostávajú tak, ako ich
/// uzol poslal (D-69).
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
        // `mmex/` namespace (D-104) môže pri prvej generácii ešte neexistovať
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("adresár fixtúry");
        }
        std::fs::write(&path, &want).expect("zapis fixtúry");
        return;
    }
    let old = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("chýba kontraktová fixtúra {} — spusti UPDATE_CONTRACTS=1", path.display()));
    assert_eq!(old, want, "kontrakt {} sa líši od fixtúry (ak je zmena zámer, prepíš fixtúry a zosynchronizuj FE kópiu)", name);
}

// ---------------------------------------------------------------------------
// (1) emitujúca fixtúra: `import/preview` — odpoveď SKUTOČNÉHO handleru
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi308_fixtura_import_preview_drzi_zivu_odpoved() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi308-preview").await;
    let dir = tmp_dir("preview");
    let bytes = scaffold_mmb_bytes(&dir, "scaffold");
    let size_bytes = bytes.len();

    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/preview"),
        Some(&token),
        bytes,
    )
    .await;
    // Úspešná odpoveď, nie chybová obálka — inak by fixtúra emitovala
    // degenerovaný tvar (vzor wi251/wi255 strážia to isté).
    assert_eq!(status, StatusCode::OK, "náhľad .mmb: {resp}");
    assert_eq!(resp["detected_format"], "mmb", "detekcia magic SQLite: {resp}");
    assert_eq!(resp["size_bytes"], size_bytes as u64, "veľkosť uploadu: {resp}");
    let batch = resp["batch"].as_str().expect("batch je uuid").to_string();
    assert_eq!(batch.len(), 36, "batch je uuid v4: {batch}");
    let fingerprint = resp["preview"]["source_fingerprint"]
        .as_str()
        .expect("source_fingerprint v náhľade")
        .to_string();
    assert_eq!(fingerprint.len(), 64, "blake3 hex: {fingerprint}");

    let ids: &[(&str, &str)] = &[
        (&book_id, "<book_id>"),
        // `batch` sa v tele opakuje (koreň + `preview.batch`) — jedna
        // aliasácia pokrýva obe výskyty, rovnako ako u f18c
        (&batch, "<batch_id>"),
        // hash identity zdrojovej DB je hash testového vstupu, nie
        // kontrakt — aliasujeme ho (konvencia f18c: id/hash/čas)
        (&fingerprint, "<source_fingerprint>"),
    ];
    write_or_compare("mmex/import_preview.json", &normalize_json(&resp, ids));
}

// ---------------------------------------------------------------------------
// (2) emitujúca fixtúra: `import/commit` — odpoveď SKUTOČNÉHO handleru
//     (nesie `batch` aj `file_fingerprint`, finance_import_commit.rs:298-302)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi308_fixtura_import_commit_drzi_zivu_odpoved() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = create_book_as(&app, &shared, "wi308-commit").await;
    let dir = tmp_dir("commit");
    let bytes = scaffold_mmb_bytes(&dir, "scaffold");
    let size_bytes = bytes.len();

    let (status, resp) = call_raw(
        &app,
        &format!("/m/finance/books/{book_id}/import/commit"),
        Some(&token),
        bytes,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "commit .mmb: {resp}");
    assert_eq!(resp["detected_format"], "mmb", "detekcia magic SQLite: {resp}");
    assert_eq!(resp["size_bytes"], size_bytes as u64, "veľkosť uploadu: {resp}");
    // fixtúra musí vzniknúť zo ZÁPASU, nie z odmietnutia (vzor wi255)
    assert!(resp["applied"].as_u64().expect("applied") > 0, "niečo sa musí aplikovať: {resp}");
    assert_eq!(resp["skipped_already_applied"], 0, "prvý commit nič nepreskakuje: {resp}");
    let batch = resp["batch"].as_str().expect("batch je uuid").to_string();
    assert_eq!(batch.len(), 36, "batch je uuid v4: {batch}");
    let fingerprint = resp["file_fingerprint"]
        .as_str()
        .expect("file_fingerprint (blake3) v odpovedi")
        .to_string();
    assert_eq!(fingerprint.len(), 64, "blake3 hex: {fingerprint}");
    // **WI 399:** aditívne pole — odtlačok obsahu, ktorý rozhoduje o markeri
    // `fin_applied_op` (nie bajty uploadu); hash testového vstupu → alias
    let content = resp["content_fingerprint"]
        .as_str()
        .expect("content_fingerprint (blake3) v odpovedi")
        .to_string();
    assert_eq!(content.len(), 64, "blake3 hex: {content}");

    let ids: &[(&str, &str)] = &[
        (&book_id, "<book_id>"),
        (&batch, "<batch_id>"),
        (&fingerprint, "<file_fingerprint>"),
        (&content, "<content_fingerprint>"),
    ];
    write_or_compare("mmex/import_commit.json", &normalize_json(&resp, ids));
}

// ---------------------------------------------------------------------------
// (3) STRÁŽ (jadro karty): každá import routa deklarovaná v ROUTES má
//     publikovanú fixtúru. Enumeruje SKUTOČNÚ deklaráciu
//     `node::modules::finance::ROUTES` — nie kópiu zoznamu v teste,
//     preto nemôže zaostať za realitou.
//
//     Fixtúra `import_<akcia>.json` sa hľadá v JEDNEJ Z DVOCH lokalít:
//     `contracts/finance/mmex/` alebo `contracts/finance/`. Diktuje to
//     clean-room stráž D-104/D-143, ktorá skenuje celý repozitár vrátane
//     `contracts/` (`.gitlab-ci.yml:693-706`: `grep -rwE "$MMEX_TABLES" .
//     --exclude-dir='*mmex*' --exclude='*mmex*'`, pri náleze `exit 1`):
//     fixtúra s MMEX identifikátormi (preview) MUSÍ byť pod `mmex/`,
//     fixtúra bez nich (undo, namerané 0 výskytov) môže byť plochá.
//     Invariant je nad oboma lokalitami totožný — žiadne zriedenie.
//
//     Dôkaz nezdobiaľnosti (robený rodičovským agentom): dočasný záznam
//     `("/m/finance/books/{b}/import/xxx", Method::POST)` v ROUTES
//     padne na chýbajúcej `import_xxx.json`.
//
//     `import/undo` je v ROUTES na maine (130!196 zlúčené); jeho fixtúry
//     publikuje MR 130!198 (plochá lokalita). Kým 198 nesplynie s mainom,
//     stráž je pre undo ČERVENÁ — a to je správne: vyžaduje fixtúru pre
//     routu, ktorá na maine JE. Nezmäkčujeme to ignorovaním routy.
//
//     **WI 567:** pribyla import routa s DYNAMICKÝM segmentom
//     (`import/report/{batch_id}`) — fixtúra nemôže niesť lomítko v názve,
//     preto stráž berie PRED prvým `{` statický úsek akcie
//     (`report` → `import_report.json`, plocho — odpoveď reportu nemá
//     MMEX identifikátory). Statické akcie (preview/commit/undo/convert)
//     sa správajú presne ako predtým.
// ---------------------------------------------------------------------------

#[test]
fn wi308_straz_kazda_import_ruta_ma_fixturu() {
    let import_routes: Vec<&str> = ROUTES
        .iter()
        .map(|(path, _method)| *path)
        .filter(|path| path.contains("/import/"))
        .collect();

    // Proti tichej zelenote: ak by filter prestal niečo nachytať
    // (premenovaný úsek, prepidaný formát cesty), test nesmie passovať
    // nad prázdnom. Na maine sú tu preview + commit + undo + report (WI 567).
    assert!(
        import_routes.len() >= 3,
        "ROUTES musí obsahovať import rodinu (preview + commit + undo); nájdené: {import_routes:?}"
    );

    let dir = contracts_dir();
    let mut chybajuce: Vec<String> = Vec::new();
    for path in &import_routes {
        // `/m/finance/books/{b}/import/<akcia>` → `import_<akcia>.json`,
        // hľadané v mmex/ AJ plocho; lokalitu diktuje clean-room D-104.
        // **WI 567:** akcia môže niesť dynamický segment
        // (`import/report/{batch_id}`) — fixtúra nemôže mať lomítko v
        // názve, preto sa berie PRED prvým `{` statický úsek
        // (`report` → `import_report.json`). Pred WI 567 tu boli len
        // statické akcie (preview/commit/undo/convert), tie sa správajú
        // ako predtým (`split('{')` ich nezmení).
        let akcia_raw = path
            .rsplit_once("/import/")
            .unwrap_or_else(|| panic!("prekvapivá import cesta: {path}"))
            .1;
        let akcia = akcia_raw
            .split('{')
            .next()
            .unwrap_or(akcia_raw)
            .trim_end_matches('/');
        let v_mmex = dir.join(format!("mmex/import_{akcia}.json"));
        let v_plocho = dir.join(format!("import_{akcia}.json"));
        if !v_mmex.exists() && !v_plocho.exists() {
            chybajuce.push(format!(
                "{path} → contracts/finance/mmex/import_{akcia}.json (alebo contracts/finance/import_{akcia}.json)"
            ));
        }
    }
    assert!(
        chybajuce.is_empty(),
        "každá import routa z ROUTES musí mať kontraktovú fixtúru publikovanú v \
         contracts/finance (mmex/ alebo plocho — lokalitu diktuje clean-room D-104; \
         generuje ju emitujúci test v jobe `contracts`, D-69/D-74). Chýba: {chybajuce:?}"
    );
}
