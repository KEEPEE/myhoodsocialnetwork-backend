#![cfg(feature = "module-finance")]
//! **WI 369 (F19):** testy zhody importu na **skutočných MMEX fixtúrach** —
//! matcher `*.expected.json` ↔ výsledok importu (náhľad aj zápis).
//!
//! Karta to píše doslovne: hodnoty v `expected.json` sú odčítané z MMEX
//! reportov (manifest `honesty`), ale doteraz ich **žiadny test neviazal**
//! na výsledok nášho importu — `full_v19_covers_spec_or_lists_omitted`
//! porovnával SQL počty len s hardcodovanými minimami v zdrojáku testu
//! (`got >= min`) a jediné skutočné porovnanie (`big_50k_full_integrity`)
//! bolo `#[ignore]`. Tento súbor to uzatvára: **asercia je
//! `expected == actual`, nikdy `actual >= minimum`**, sumy ako **i64 minor
//! units** (D-35), žiadne f64. Jediná výnimka z pôvodného „žiadne
//! `#[ignore]`" je výkonový rozpočet `big_50k` — `#[ignore]` per **D-60**
//! (rozhodnutie directora 2026-12-11; precedens M2 !320/4eacb64 pre
//! `wi564_big_50k`): absolútna wall-time sekunda nesmie byť blokujúci CI
//! gate na zdieľaných runneroch. Funkčné parity asercie všetkých ostatných
//! fixtúr zostávajú blokujúce.
//!
//! Priebeh na každej fixtúre:
//! 1. **náhľad** — `plan_import` (DRY-RUN: `preview_mmb` + plán zápisu,
//!    WI 258) — ten istý vchod ako existujúce testy, nevynájdzam druhý;
//! 2. **zápis** — `import_mmb` do `Store` (kniha vzniká REST route, vzor
//!    `finance_wi263_...`);
//! 3. porovnanie s `expected.json`: **zostatky účtov k `as_of`**
//!    (súčet stavia na produkčnom `balance_sql(Basis::All)` +
//!    `initial_balance`, D-37: jedna definícia zostatku), **súčty kategórií
//!    po rokoch** (predikát živosti z produkčnej `LIVE_TX`, cesty kategórií
//!    `Rodič:Dieťa` z reťazca `fin_category.parent_id`, top-level bez
//!    dvojbodky) a **počty** (`fin_account`, `fin_transaction`).
//!
//! Fixtúry: `min_v19`, `legacy_v1.5` (`SUBCATEGORY_V1`), `legacy_v1.6`
//! (`CATEGORY_V1.PARENTID`), `big_50k`. `encrypted.emb` je VYNECHANÝ (F19b,
//! WI 356). `shares_v1_18*` — write-cesta odmieta MMEX typ účtu `Shares`
//! menovitým kódom `account_type_shares_unsupported` (WI 247: tichá
//! konverzia na `investment` je zakázaná). Test to viaže menovito; **zhoda
//! s ich `expected.json` (zostatky, počty, súčty) nie je viazaná** —
//! nález v správe karty, rozhoduje owner.
//!
//! Clean-room D-104: kód MMEX čítaný nebol. Názvy tabúľ/stĺpcov pochádzajú
//! z doc 1019 (opis formátu) a z dát fixtúr. `.mmb` sa otvára len na
//! čítanie (`open_mmb_readonly`).
//!
//! **WI 374** pridáva dve clean-room **syntetické** fixtúry —
//! `legacy_splits_v1.5` a `parentid_subcateg_v1.6`. Nevyrobil ich MMEX:
//! ich `CREATE TABLE` príkazy sú DOSLOVNÉ DDL odčítané z `sqlite_master`
//! existujúcich fixtúr (`legacy_v1.5.mmb`, `legacy_v1.6.mmb`) a nemajú
//! `expected.json` — ich pravdu viažu menovité asercie v sekcii WI 374
//! dole, nie MMEX report. Existujú preto, lebo §7 fixtúry nespustia dve
//! vetvy importu (legacy vetvu splitov a PARENTID vetvu `SUBCATEGID`);
//! dôkaz sa meria v `wi374_fixture_shape_proves_both_branches_are_live`.
//!
//! **MYHSN-101 (WI 567, bod 2)** pridal do tohto súboru **výkonové rozpočty**
//! pre fixtúru `big_50k`: write-cesta importu (`import_mmb`, 50 000 transakcií)
//! a reportový dopyt nad importovanou knihou (produkčné `report_sql` — meria
//! sa to isté SQL, aké stavia handler, vzor wi65).
//!
//! **Rozpočty a ich nastavenie (rozhodnutie M1 pri review MR1):**
//! * cieľ karty MYHSN-101/WI 567 je import < 60 s a report < 10 s;
//! * namerané (debug build, 10 jadier, 7 GB RAM): import **56.12 s**, report
//!   **86 ms**; manifest fixtúr uvádza ~57 s celého parity testu v MR CI —
//!   CI teda meria zhruba rovnako ako lokálny debug build, rezervu nevidno;
//! * tvrdý 60 s assert by mal len ~6.5 % rezervu — na pomalších/zaťažených
//!   runneroch je to flake bomba; precedens repa (`finance_wi65_perf.rs`)
//!   hovorí, že zakvitnutá brána stráca meranie celé („flake bench sa vypína
//!   a o meranie prichádzame znova"). Importový rozpočet preto je **120 s**
//!   (≈ 2.1× nameraného) — regresiu ≥ 2× stále zachytí;
//! * reportový rozpočet ostáva **10 s** (card-literal): nameraných 86 ms =
//!   ~116× rezerva, flake riziko nie je;
//! * **owner option:** ak owner chce tvrdú 60 s bránu, čistá oprava je
//!   release-mode beh tohto testu v CI (release build bude zrejme výrazne
//!   rýchlejší; tu nemeraný, mimo rozsahu test-only MR).
//! * **D-60 rework (rozhodnutie directora 2026-12-11, precedens M2 !320):**
//!   absolútne wall-time asserty nesmú blokovať CI na zdieľaných runneroch
//!   (dôkaz: pipeline 5928 — susedný `wi564_big_50k` test 83 s > 60 s pri
//!   inak zdravom kóde, runner-level šum). Test
//!   `wi369_big_50k_import_parity_expected_json`, ktorý nesie rozpočty, je
//!   preto `#[ignore]`. **Meranie, `println!` čísla aj asercie rozpočtov
//!   sú nedotknuté** — čísla zostávajú cenné (dôkaz pri ručnom/perf behu,
//!   nie gate). Beh ručne alebo perf jobom:
//!   `cargo test -p node --test finance_wi369_mmex_fixture_parity
//!   wi369_big_50k -- --ignored --nocapture`. Blokujúce funkčné krytie
//!   write-cesty ostáva v parity testoch malých fixtúr (`min_v19`,
//!   `legacy_v1.5`, `legacy_v1.6` — tá istá `assert_parity` mechanika).
//!
//! Rozpočty sú **voliteľný parameter** `assert_parity_with_perf` a viažu sa
//! len na test `big_50k`; ostatné fixtúry volajú `assert_parity` bez
//! rozpočtov (`None`) — žiadne merania navyše, minimálny diff. Import sa
//! meria VNÚTRI jedného existujúceho importu fixtúry (žiadny druhý import
//! 9,5 MiB súboru).
//!
//! **Kde sú čísla (voľba harnessu):** namerané časy aj rozpočty sú (a) v
//! správach panic asercií — pri prekročení rozpočtu sú v stope CI hneď — a
//! (b) potlačené `println!` pred každou aserciou, takže beh s `--nocapture`
//! (alebo hocikde, kde libtest capture nie) ich vidí. Tento test-target má
//! predvolený libtest harness — `harness = false` má v `crates/node/Cargo.toml`
//! LEN `finance_wi65_perf` a jeho vlastný runner je zámerný dizajn WI 200
//! (mimo rozsahu tejto karty, nemení sa); job `test` v `.gitlab-ci.yml` behá
//! `cargo test --workspace --locked` bez `--nocapture`, takže pri zelenom
//! behu capture stdout v stope zahodí — je to dôsledok harnessu, nie tichá
//! strata čísla (panic cesta čísla vždy nesie).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::modules::ModuleLimits;
use node::api::SharedStore;
use node::modules::finance::accounts::{balance_sql, Basis, LIVE_TX};
use node::modules::finance::mmex_import::{import_mmb, plan_import, ImportError};
use node::modules::finance::rest_accounts::{report_dim, report_sql};
use node::modules::finance_mmex::{open_mmb_readonly, MmbFile};
use node::store::Store;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tower::ServiceExt; // oneshot

// --- REST helpery (vzor `finance_wi263_mmex_splits_transfers_write.rs`) ----

const PHC: &str =
    "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHRzYWx0c2ExMg$c2lnbmlnLXNpZ25pZ2wtc2lnbmlnbC1zaWduaWdsLXNpZ25pZ2w";

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().expect("úložňa")))
}

fn router(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi369-test-media")),
        node::calls::CallsState::off(shared.clone()),
        &node::cors::HttpConfig::default(),
        std::sync::Arc::new(node::roles::AuthConfig::default()),
        node::modules::ModulesConfig::default(),
        std::sync::Arc::new(node::caps::CreateGate::new(
            node::caps::ChannelsConfig::default(),
        )),
    )
}

fn session(shared: &SharedStore, username: &str) -> ([u8; 32], String) {
    let now = std::time::UNIX_EPOCH.elapsed().expect("hodiny").as_secs();
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let acc = s.create_account(username, PHC, now).expect("účet");
    let token = node::auth::new_session_token();
    s.put_session(&node::auth::hash_session_token(&token), &acc.id, now, 3600)
        .expect("session");
    (acc.id, myhsn_core::record::to_hex(&token))
}

async fn call(
    app: &axum::Router,
    method: Method,
    path: &str,
    token: Option<&str>,
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value) {
    let mut builder = Request::builder().method(method.clone()).uri(path);
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    let req = match body {
        Some(b) => {
            builder = builder.header("content-type", "application/json");
            builder.body(Body::from(b.to_string())).expect("request")
        }
        None => builder.body(Body::empty()).expect("request"),
    };
    let resp = app.clone().oneshot(req).await.expect("oneshot");
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .expect("telo");
    let json: serde_json::Value = if bytes.is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_slice(&bytes).expect("JSON odpoveď")
    };
    (status, json)
}

/// (autor = Vlastník knihy, book_id) — kniha vzniká REST route, teda
/// tou istou produkčnou write-cestou ako iné finance testy (D-37).
fn setup_book(shared: &SharedStore, tag: &str) -> ([u8; 32], String) {
    let app = router(shared.clone());
    let (author, token) = session(shared, &format!("wi369-{tag}"));
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let (status, resp) = rt.block_on(call(
        &app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        Some(serde_json::json!({"name": format!("kniha-{tag}"), "template": "empty"})),
    ));
    assert_eq!(status, StatusCode::CREATED, "kniha sa má vytvoriť: {resp}");
    let book_id = resp["book"]["book_id"].as_str().expect("book_id").to_string();
    (author, book_id)
}

fn limits() -> ModuleLimits {
    ModuleLimits::new(std::collections::BTreeMap::new())
}

// --- fixtúry a expected.json ----------------------------------------------

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mmex")
}

fn read_json(path: &Path) -> Value {
    let text = fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("neviem čítať {}: {e}", path.display()));
    serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("neviem parsovať JSON {}: {e}", path.display()))
}

/// Strop zhodný s existujúcimi testami importu (wi258/wi263: 64 MiB).
/// `big_50k.mmb` má 9,5 MiB — merané, nie odhadnuté.
fn open_fixture(file: &str) -> MmbFile {
    open_mmb_readonly(&fixtures_dir().join(file), 64 * 1024 * 1024)
        .unwrap_or_else(|e| panic!("fixtúra {file} sa otvorí read-only: {e}"))
}

fn expected_for(file: &str) -> Value {
    read_json(&fixtures_dir().join(file.replace(".mmb", ".expected.json")))
}

// --- čítania projekcie (produkčné definície, D-37) --------------------------

fn count_table(shared: &SharedStore, table: &str) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let sql = format!("SELECT COUNT(*) FROM {table}");
    s.read_conn()
        .query_row(&sql, [], |r| r.get::<_, i64>(0))
        .unwrap_or_else(|e| panic!("počet {table}: {e}"))
}

/// Cesty kategórií `Rodič:Dieťa` z reťazca `fin_category.parent_id`
/// (top-level bez dvojbodky — formát `expected.json`, karta WI 369).
/// Cyklus v reťazci je panika, nie tiché orezanie. Jedna funkcia,
/// používaná oboma čítaniami (D-37).
fn category_paths(conn: &rusqlite::Connection, book_id: &str) -> HashMap<String, String> {
    let mut stmt = conn
        .prepare(
            "SELECT category_id, name, parent_id FROM fin_category \
             WHERE book_id = ?1 AND (trashed_on IS NULL)",
        )
        .expect("fin_category");
    let rows: Vec<(String, String, Option<String>)> = stmt
        .query_map(params![book_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })
        .expect("riadky fin_category")
        .map(|r| r.expect("riadok"))
        .collect();
    let by_id: HashMap<&str, (&str, Option<&str>)> = rows
        .iter()
        .map(|(id, name, parent)| (id.as_str(), (name.as_str(), parent.as_deref())))
        .collect();
    let mut out = HashMap::new();
    for (id, _, _) in &rows {
        let mut parts: Vec<&str> = Vec::new();
        let mut cur: Option<&str> = Some(id.as_str());
        while let Some(c) = cur {
            let (name, parent) = *by_id.get(c).unwrap_or_else(|| {
                panic!("kategória {c} nie je v projekcii — reťazec rodičov je prerušený")
            });
            parts.push(name);
            cur = parent;
            if parts.len() > 64 {
                panic!("reťazec rodičov kategórie {id} presiahol 64 — cyklus?");
            }
        }
        parts.reverse();
        out.insert(id.clone(), parts.join(":"));
    }
    out
}

/// (cesta kategórie → (rok → súčet)) z projekcie, **produkčným predikátom
/// živosti** (`LIVE_TX`) a vylúčením `void` — zhodné s definíciou zostatku
/// (`balance_sql`), nie kópia definície (D-37). Sumy sú i64 minor units.
fn category_totals_by_year(
    shared: &SharedStore,
    book_id: &str,
    as_of: &str,
) -> BTreeMap<(String, i64), i64> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let paths = category_paths(s.read_conn(), book_id);
    // `LIVE_TX` referencuje `?3` (rozhoduje dátum pohľadu) — parametre sú
    // `(book, as_of, as_of)`, ?2 je nevyužitý len preto, že konštanta
    // definuje `?3 < trashed_on`. Definícia sa nekopíruje.
    let sql = format!(
        "SELECT category_id, substr(date,1,4), SUM(amount) FROM fin_transaction \
         WHERE book_id = ?1 AND category_id IS NOT NULL AND date <= ?2 \
           AND status <> 'void' AND ({LIVE_TX}) \
         GROUP BY category_id, substr(date,1,4)"
    );
    let mut stmt = s.read_conn().prepare(&sql).expect("súčty kategórií");
    let mut out = BTreeMap::new();
    let rows = stmt
        .query_map(params![book_id, as_of, as_of], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })
        .expect("riadky súčtov");
    for row in rows {
        let (cid, year, sum) = row.expect("riadok súčtu");
        let path = paths
            .get(&cid)
            .unwrap_or_else(|| panic!("transakcia ukazuje na kategóriu {cid}, ktorá nie je v projekcii"))
            .clone();
        let year: i64 = year.parse().expect("rok z date");
        let prev = out.insert((path, year), sum);
        assert!(prev.is_none(), "dvojity súčet pre tú istú kategóriu/rok");
    }
    out
}

fn account_scale_digits(shared: &SharedStore, book_id: &str) -> Vec<i64> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let mut stmt = s
        .read_conn()
        .prepare("SELECT DISTINCT currency_scale FROM fin_account WHERE book_id = ?1 AND trashed_on IS NULL")
        .expect("fin_account");
    stmt.query_map(params![book_id], |r| r.get::<_, i64>(0))
        .expect("mierky")
        .map(|r| r.expect("mierka"))
        .collect()
}

// --- výkonové rozpočty big_50k (MYHSN-101 / WI 567, bod 2) -------------------

/// Importový výkonový rozpočet `big_50k` — **120 s**, nie tvrdých 60 s karty.
/// Cieľ karty MYHSN-101 (WI 567) je 60 s, no namerané 56.12 s (debug build,
/// 10 jadier; manifest meria ~57 s celého parity testu v MR CI) by pri tvrdých
/// 60 s nechalo len ~6.5 % rezervu — flake bomba na pomalších/zaťažených
/// runneroch (precedens `finance_wi65_perf.rs`: zakvitnutá brána stráca
/// meranie celé). 120 s ≈ 2.1× nameraného a regresiu ≥ 2× stále zachytí.
/// Rozhodnutie M1 pri review MR1; owner option (tvrdá 60 s = release-mode beh
/// v CI) je zdokumentovaná v hlavičke súboru a v popise MR.
/// **D-60 (2026-12-11):** číslo ostáva platným meradlom regresie pri ručnom
/// /perf behu, ale už nie je blokujúcim CI gate — test, ktorý rozpočet nesie,
/// je `#[ignore]` (vid. hlavičku súboru aprecedens M2 !320).
const BIG_50K_IMPORT_BUDGET_SECS: u64 = 120;

/// Reportový výkonový rozpočet `big_50k` — **10 s** (card-literal, MYHSN-101
/// / WI 567): nameraných 86 ms = ~116× rezerva, flake riziko nie je, preto
/// sa tu karte nedá veriť inak ako doslovne. **D-60 (2026-12-11):** rovnako
/// ako importový rozpočet — informatívne číslo pre ručný/perf beh, nie
/// blokujúci CI gate (test je `#[ignore]`, vid. hlavičku súboru).
const BIG_50K_REPORT_BUDGET_SECS: u64 = 10;

/// Voliteľné výkonové rozpočty testu parity (vid. `assert_parity_with_perf`).
/// `None` = fixtúra bez rozpočtov (dnes všetky okrem `big_50k`).
struct PerfBudgets {
    import: Duration,
    report: Duration,
}

/// Reportový dopyt nad importovanou knihou — **presne SQL, aké stavia
/// handler** `report_transactions` (rovnaká uzavretá tabuľka rozmerov
/// `report_dim`, rovnaký `report_sql`, rovnaké väzby: kniha, prázdny filter
/// účtu, default `include_trashed` = 0, strop `STROP_SKUPIN + 1 = 201`).
/// Kópia SQL by merala niečo iné, než reálne beží — princíp wi65
/// (`wi65_bench_meri_tezistu_sql_handlera`). Meranie zahŕňa aj zostavenie
/// odpovede (`query_map` + JSON per skupina), nie len samotný EXECUTE.
fn measure_report(shared: &SharedStore, book_id: &str) -> Duration {
    let (expr, order) = report_dim("month").expect("rozmer reportu month");
    let sql = report_sql(expr, order, "", 4);
    let t0 = Instant::now();
    let groups = {
        let g = shared.lock().unwrap_or_else(|p| p.into_inner());
        let mut stmt = g.read_conn().prepare(&sql).expect("report sql");
        let fetch: i64 = 201; // STROP_SKUPIN + 1 — rovnako ako handler
        let empty = String::new();
        let trashed_i: i64 = 0; // default požiadavky bez `include_trashed`
        let bound: Vec<&dyn rusqlite::ToSql> = vec![&book_id, &empty, &trashed_i, &fetch];
        stmt.query_map(bound.as_slice(), |r| {
            Ok(json!({
                "key": r.get::<_, Option<String>>(0)?,
                "currency": r.get::<_, String>(1)?,
                "currency_scale": r.get::<_, i64>(2)?,
                "amount_minor": r.get::<_, i64>(3)?.to_string(),
                "tx_count": r.get::<_, i64>(4)?,
            }))
        })
        .expect("riadky reportu")
        .collect::<Result<Vec<_>, _>>()
        .expect("skupiny reportu")
    };
    assert!(
        !groups.is_empty(),
        "report nad importovanou knihou musí mať aspoň jednu skupinu"
    );
    t0.elapsed()
}

// --- matcher ---------------------------------------------------------------

fn err_line(e: &ImportError) -> String {
    format!("{}: {}", e.code, e.detail)
}

/// Jadro karty: **náhľad aj zápis** a porovnanie `expected == actual`.
/// Bez výkonových rozpočtov — volajú ho fixtúry, ktoré ich nemajú
/// (minimálny diff: rozpočty MYHSN-101 viaže len `big_50k` dole).
fn assert_parity(tag: &str, fixture: &str) {
    assert_parity_with_perf(tag, fixture, None);
}

/// Rovnaké jadro ako `assert_parity`, ale s voliteľnými výkonovými
/// rozpočtami (MYHSN-101 / WI 567): meria write-cestu importu a reportový
/// dopyt produkčným `report_sql`; namerané čísla sú v panic správach aj
/// potlačené pred aserciami (vid. hlavičku súboru — voľba harnessu).
fn assert_parity_with_perf(tag: &str, fixture: &str, perf: Option<PerfBudgets>) {
    let expected = expected_for(fixture);
    let as_of = expected["as_of"].as_str().expect("as_of v expected.json");

    let shared = store();
    let (author, book_id) = setup_book(&shared, tag);
    let file = open_fixture(fixture);

    // (1) NÁHĽAD — ten istý vchod čo existujúce testy (WI 258).
    let (_preview, plan) = plan_import(&file, &book_id, &format!("{tag}-preview"), "EUR")
        .unwrap_or_else(|e| panic!("{tag}: náhľad `plan_import` zlyhal — {}", err_line(&e)));

    // (2) ZÁPIS — produkčná write-cesta. Čas sa meria OKOLO tohto volania
    //     (nie okolo celého testu): rozpočet MYHSN-101/WI 567 sa viaže na
    //     write-cestu importu, nie na porovnávania s expected.json.
    let t_import = Instant::now();
    let outcome = import_mmb(&shared, &limits(), &author, &book_id, &file, &format!("{tag}-commit"))
        .unwrap_or_else(|e| panic!("{tag}: zápis `import_mmb` zlyhal — {}", err_line(&e)));
    let import_dt = t_import.elapsed();
    assert_eq!(
        outcome.skipped_already_applied, 0,
        "{tag}: prvý zápis nesmie preskočiť ani jednu operáciu"
    );

    // --- VÝKON (len fixtúry s rozpočtom — dnes jediná `big_50k`) -----------
    // Namerané čísla sú (a) v správach panic asercií a (b) potlačené
    // `println!` pred každou aserciou — beh s `--nocapture` ich vidí; v CI
    // jobe `test` (bez `--nocapture`) ich pri zlyhaní nesie panic správa.
    if let Some(b) = perf {
        println!(
            "{tag}: write-cesta importu {fixture} — namerané {import_dt:?}, rozpočet {} s",
            b.import.as_secs()
        );
        assert!(
            import_dt < b.import,
            "{tag}: write-cesta importu {fixture} trvala {import_dt:?} — \
             výkonový rozpočet karty MYHSN-101 (WI 567; cieľ 60 s, viazaných \
             120 s kvôli rezerve — viz hlavičku súboru) je {} s",
            b.import.as_secs()
        );
        let report_dt = measure_report(&shared, &book_id);
        println!(
            "{tag}: reportový dopyt (report_sql, month) {fixture} — namerané {report_dt:?}, \
             rozpočet {} s",
            b.report.as_secs()
        );
        assert!(
            report_dt < b.report,
            "{tag}: reportový dopyt (produkčné report_sql, rozmer month) nad {fixture} \
             trval {report_dt:?} — výkonový rozpočet karty MYHSN-101 (WI 567) je {} s",
            b.report.as_secs()
        );
    }

    // --- POČTY: expected == actual (nie `>= minimum` — presne anti-vzor,
    //     ktorý karta lieči). Neznámy kľúč `counts.*` = hlasná chyba,
    //     aby budúci expected.json neprešiel ticho.
    let counts = expected["counts"].as_object().expect("counts je objekt");
    for (key, want_v) in counts {
        let want = want_v
            .as_i64()
            .unwrap_or_else(|| panic!("{tag}: counts.{key} nie je integer: {want_v}"));
        match key.as_str() {
            "accounts" => {
                let got = count_table(&shared, "fin_account");
                assert_eq!(want, got, "{tag}: counts.accounts (expected.json ← MMEX) vs import fin_account");
            }
            "transactions" => {
                let got = count_table(&shared, "fin_transaction");
                assert_eq!(want, got, "{tag}: counts.transactions (expected.json ← MMEX) vs import fin_transaction");
                // náhľad viaže tú istú pravdu: plánovaný počet = expected
                let planned = plan
                    .per_table
                    .iter()
                    .find(|(t, _)| *t == "fin_transaction")
                    .map(|(_, n)| *n as i64)
                    .expect("plán obsahuje fin_transaction");
                assert_eq!(want, planned, "{tag}: náhľad (plán) počtu transakcií vs expected.json");
            }
            other => panic!(
                "{tag}: expected.json má counts.{other}, ale import nemá cieľovú tabuľku pre {other} — \
                 pridaj väzbu vedome, nenechaj ju ticho neporovnanú"
            ),
        }
    }

    // --- ZOSTATKY K `as_of`: initial_balance + produkčný súčet (D-37) ----
    let balances = expected["account_balances"].as_array().expect("account_balances je pole");
    assert!(!balances.is_empty(), "{tag}: expected.json nemá account_balances — prázdna pravda nie je pravda");
    for row in balances {
        let name = row["account"].as_str().expect("account_balances[].account");
        let want = row["balance_minor"]
            .as_i64()
            .unwrap_or_else(|| panic!("{tag}: balance_minor nie je integer: {row}"));
        let want_scale = row["scale"].as_i64().expect("balance scale");
        let want_ccy = row["currency"].as_str().expect("balance currency");
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let found = s
            .read_conn()
            .query_row(
                "SELECT account_id, initial_balance, currency_scale, currency \
                 FROM fin_account WHERE book_id = ?1 AND name = ?2 AND trashed_on IS NULL",
                params![book_id, name],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?)),
            )
            .optional()
            .expect("fin_account dotaz");
        let (aid, initial, scale_digits, ccy) =
            found.unwrap_or_else(|| panic!("{tag}: účet {name:?} import nevytvoril — expected.json ho očakáva"));
        assert_eq!(want_ccy, ccy, "{tag}: menu účtu {name:?}");
        assert_eq!(
            want_scale,
            10i64.pow(scale_digits as u32),
            "{tag}: mierka účtu {name:?} (expected.json scale vs fin_account.currency_scale)"
        );
        // produkčný dotaz na zostatky — `balance_as_of_sql()` (Basis::All):
        // `date <= as_of` (D-56 vrátane hranice), `status <> 'void'`, LIVE_TX.
        let sum: Option<i64> = s
            .read_conn()
            .query_row(&balance_sql(Basis::All), params![book_id, aid, as_of], |r| {
                r.get::<_, Option<i64>>(0)
            })
            .expect("súčet transakcií");
        let got = initial + sum.unwrap_or(0);
        assert_eq!(
            want, got,
            "{tag}: zostatok účtu {name:?} k {as_of} — expected.json (MMEX report) vs import (i64 minor units)"
        );
    }

    // --- SÚČTY KATEGÓRIÍ PO ROKOCH: celá množina expected == actual ------
    // (porovnanie množiny zachytí aj chýbajúci, aj nadbytočný riadok).
    let scales = account_scale_digits(&shared, &book_id);
    assert_eq!(scales.len(), 1, "{tag}: zmes mieriek v knihe — matcher by nemal jednu pravdu v minor units");
    let scale10 = 10i64.pow(scales[0] as u32);
    let cat_rows = expected["category_totals_by_year"].as_array().expect("category_totals_by_year je pole");
    let mut want_map: BTreeMap<(String, i64), i64> = BTreeMap::new();
    for row in cat_rows {
        let cat = row["category"].as_str().expect("category_totals[].category");
        let year = row["year"].as_i64().expect("category_totals[].year");
        let want = row["total_minor"].as_i64().unwrap_or_else(|| panic!("{tag}: total_minor nie je integer: {row}"));
        let row_scale = row["scale"].as_i64().expect("category_totals[].scale");
        assert_eq!(row_scale, scale10, "{tag}: mierka riadku kategórie {cat}/{year} vs mierka účtu");
        let prev = want_map.insert((cat.to_string(), year), want);
        assert!(prev.is_none(), "{tag}: expected.json má duplicitný riadok {cat}/{year}");
    }
    let got_map = category_totals_by_year(&shared, &book_id, as_of);
    assert_eq!(
        want_map, got_map,
        "{tag}: súčty kategórií po rokoch (expected.json ← MMEX Categories Summary) vs import — i64 minor units"
    );
}

// --- testy menom `wi369_*` --------------------------------------------------

/// `min_v19.mmb` — MMEX 1.9.4, PARENTID model kategórií.
#[test]
fn wi369_min_v19_import_parity_expected_json() {
    assert_parity("min_v19", "min_v19.mmb");
}

/// `legacy_v1.5.mmb` — `user_version` 7, podkategórie v `SUBCATEGORY_V1`
/// (doc 1019 §2; karta WI 369 bod 2: importér musí zvládnuť tento tvar).
#[test]
fn wi369_legacy_v1_5_subcategory_shape_parity() {
    assert_parity("legacy_v1_5", "legacy_v1.5.mmb");
}

/// `legacy_v1.6.mmb` — `user_version` 18, podkategórie v
/// `CATEGORY_V1.PARENTID` (druhý tvar tej istej pravdy, karta bod 2).
#[test]
fn wi369_legacy_v1_6_parentid_shape_parity() {
    assert_parity("legacy_v1_6", "legacy_v1.6.mmb");
}

/// `big_50k.mmb` — 50 000 transakcií; manifest `ci_policy` hovorí
/// `header_only` pre MR CI. **MYHSN-101 (WI 567, bod 2):** tento test nesie
/// aj výkonové rozpočty — write-cesta importu < 120 s (cieľ karty 60 s,
/// viazaných 120 s kvôli rezerve — viz konštantu a hlavičku súboru),
/// reportový dopyt produkčným `report_sql` < 10 s. Namerané čísla sú v panic
/// správach aj potlačené `println!` (vid. hlavičku súboru).
///
/// **`#[ignore]` — D-60 (rozhodnutie directora 2026-12-11, precedens M2
/// !320/4eacb64 pre `wi564_big_50k`):** časy sú informatívne, záväzná je
/// funkčná zhoda a asymptotika/plán, nie absolútna wall-time sekunda na
/// zdieľaných runneroch — taký gate flakuje (dôkaz: pipeline 5928, susedný
/// `wi564` test 83 s > 60 s pri inak zdravom kóde). Pôvodná poznámka „karta
/// WI 369 zakazuje `#[ignore]`" platila pre funkčnú zhodu; rozhodnutie
/// D-60 director-a mení tu len wall-time rozpočtovú vetvu. **Meranie,
/// `println!` čísla aj asercie sú nedotknuté** — čísla sú dôkaz, nie gate;
/// test sa spúšťa ručne alebo perf jobom:
/// `cargo test -p node --test finance_wi369_mmex_fixture_parity
/// wi369_big_50k -- --ignored --nocapture`. Blokujúce funkčné krytie
/// write-cesty ostáva v parity testoch malých fixtúr (`min_v19` a pod. —
/// tá istá `assert_parity` mechanika).
#[ignore = "D-60: wall-time rozpočty big_50k sú informatívne, nie blokujúce CI gate (precedens M2 !320 pre wi564); spúšťa sa ručne/perf jobom"]
#[test]
fn wi369_big_50k_import_parity_expected_json() {
    assert_parity_with_perf(
        "big_50k",
        "big_50k.mmb",
        Some(PerfBudgets {
            import: Duration::from_secs(BIG_50K_IMPORT_BUDGET_SECS),
            report: Duration::from_secs(BIG_50K_REPORT_BUDGET_SECS),
        }),
    );
}

// --- shares: write-cesta odmieta typ `Shares` menom (WI 247) ---------------

/// `shares_v1_18.mmb` aj `shares_v1_18_upgraded_1_9_4.mmb` obsahujú účet
/// `Akcie ACME` s `ACCOUNTTYPE='Shares'`. Write-cesta ho odmieta menovitým
/// kódom (WI 247: tichá konverzia na `investment` je zakázaná). Tento test
/// viaže **túto skutočnosť** menovito — nie zhodu s `expected.json`:
/// zostatky/počty/súčty týchto fixtúr (a `counts.stocks`) nie sú viazané
/// žiadnym testom, kým rozhodnutie o Shares modeli nepadne. Nález karty.
fn assert_shares_named_rejection(tag: &str, fixture: &str) {
    let shared = store();
    let (author, book_id) = setup_book(&shared, tag);
    let file = open_fixture(fixture);

    let err = plan_import(&file, &book_id, &format!("{tag}-preview"), "EUR")
        .expect_err("{tag}: náhľad MUSÍ zlyhať menovito (typ účtu Shares), nie ticho prejsť");
    assert_eq!(err.code, "account_type_shares_unsupported", "{tag}: náhľad — {detail}", detail = err.detail);

    let err = import_mmb(&shared, &limits(), &author, &book_id, &file, &format!("{tag}-commit"))
        .expect_err("{tag}: zápis MUSÍ zlyhať menovito (typ účtu Shares)");
    assert_eq!(err.code, "account_type_shares_unsupported", "{tag}: zápis — {detail}", detail = err.detail);

    // hlasné odmietnutie = nič nezapísané (žiadny polozápis)
    assert_eq!(count_table(&shared, "fin_account"), 0, "{tag}: odmietnutý import nezapísal účty");
    assert_eq!(count_table(&shared, "fin_transaction"), 0, "{tag}: odmietnutý import nezapísal transakcie");
    assert_eq!(count_table(&shared, "fin_category"), 0, "{tag}: odmietnutý import nezapísal kategórie");
}

#[test]
fn wi369_shares_v1_18_import_rejects_shares_type_by_name() {
    assert_shares_named_rejection("shares_v1_18", "shares_v1_18.mmb");
}

#[test]
fn wi369_shares_v1_18_upgraded_import_rejects_shares_type_by_name() {
    assert_shares_named_rejection("shares_v1_18_upgraded", "shares_v1_18_upgraded_1_9_4.mmb");
}

// =============================================================================
// WI 374 — fixtúry prekryjú mŕtve vetvy MMEX importu
// =============================================================================
//
// Karta (poznámka M2 #4359 pri recenzii 130!217): dve vetvy produkčného
// importu boli v testoch **mŕtve** — zelená CI ich nepreukazovala:
//
//   * **legacy vetva splitov** — split blok `mmex_import.rs:1394`/`:1400`
//     číta `splits_preview`; nad legacy fixtúrou sa nevolal, lebo
//     `SPLITTRANSACTIONS_V1` mala v legacy modeloch 0 riadkov;
//   * **PARENTID vetva `SUBCATEGID`** — `mmex_import.rs:1215` vyžaduje
//     zdroj, ktorý má `CATEGORY_V1.PARENTID` (PARENTID model) **a zároveň**
//     stĺpec `SUBCATEGID` v `CHECKINGACCOUNT_V1`. Taký súbor v repozitári
//     nebol. (Druhý tvar tej istej pravdy, ktorým MMEX ukladá podkategórie.)
//
// Mŕtvosť tu nie je opakované tvrdenie karty — `
// wi374_fixture_shape_proves_both_branches_are_live` ju meria priamo na
// `.mmb` súboroch (počty riadkov, prítomnosť stĺpca) a viaže menovito.
//
// Nové fixtúry `legacy_splits_v1.5.mmb` a `parentid_subcateg_v1.6.mmb` sú
// **clean-room SYNTHETICKÉ** (D-104): ich `CREATE TABLE` príkazy sú
// DOSLOVNÉ DDL odčítané z `sqlite_master` existujúcich fixtúr
// (`legacy_v1.5.mmb`, `legacy_v1.6.mmb`) — nie z cudzieho zdroja. Nie sú
// vyrobené MMEX-om, preto nemajú `expected.json`: ich pravdu definuje
// menovitá asercia v tomto súbore, nie MMEX report. Manifest ich eviduje
// pod `origin: wi374-clean-room-synthetic` a stráž
// `manifest_declares_synthetic_fixtures_as_not_mmex` viaže, že sa za
// MMEX-om vyrobené nevydávajú.

/// Stĺpce tabuľky priamo zo schémy `.mmb` (prázdne = tabuľka neexistuje).
fn mmb_columns(file: &str, table: &str) -> Vec<String> {
    let f = open_fixture(file);
    let mut stmt = f
        .connection()
        .prepare(&format!("PRAGMA table_info({table})"))
        .unwrap_or_else(|e| panic!("{file}: PRAGMA table_info({table}): {e}"));
    stmt.query_map([], |r| r.get::<_, String>(1))
        .unwrap_or_else(|e| panic!("{file}: {table}: {e}"))
        .map(|r| r.expect("názov stĺpca"))
        .collect()
}

/// Počet riadkov tabuľky priamo v `.mmb` (dáta, nie plán importu).
fn mmb_count(file: &str, table: &str) -> i64 {
    let f = open_fixture(file);
    f.connection()
        .query_row(
            &format!("SELECT count(*) FROM {table}"),
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or_else(|e| panic!("{file}: count({table}): {e}"))
}

/// (suma v minor units, cesta kategórie) z projekcie — transakcie.
/// Cesta je z `category_paths` (produkčný reťazec `fin_category.parent_id`);
/// `None` = transakcia bez kategórie (hlavička splitu).
fn tx_amount_and_category_path(
    shared: &SharedStore,
    book_id: &str,
) -> Vec<(i64, Option<String>)> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let paths = category_paths(s.read_conn(), book_id);
    let mut stmt = s
        .read_conn()
        .prepare("SELECT amount, category_id FROM fin_transaction WHERE book_id = ?1 ORDER BY amount")
        .expect("fin_transaction");
    let rows = stmt
        .query_map(params![book_id], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
        })
        .expect("riadky fin_transaction");
    rows.map(|r| {
        let (amount, cat) = r.expect("riadok");
        (
            amount,
            cat.map(|cid| {
                paths
                    .get(&cid)
                    .unwrap_or_else(|| panic!("kategória {cid} nie je v projekcii"))
                    .clone()
            }),
        )
    })
    .collect()
}

/// To isté pre `fin_tx_split` — riadky, ktoré SKUTOČNE vznikli zápisom.
fn split_amount_and_category_path(
    shared: &SharedStore,
    book_id: &str,
) -> Vec<(i64, Option<String>)> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let paths = category_paths(s.read_conn(), book_id);
    let mut stmt = s
        .read_conn()
        .prepare("SELECT amount, category_id FROM fin_tx_split WHERE book_id = ?1 ORDER BY amount")
        .expect("fin_tx_split");
    let rows = stmt
        .query_map(params![book_id], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
        })
        .expect("riadky fin_tx_split");
    rows.map(|r| {
        let (amount, cat) = r.expect("riadok");
        (
            amount,
            cat.map(|cid| {
                paths
                    .get(&cid)
                    .unwrap_or_else(|| panic!("kategória {cid} nie je v projekcii"))
                    .clone()
            }),
        )
    })
    .collect()
}

/// Menovitá hodnota `not_imported` pre kľúč — nikdy len „niečo stúplo“.
fn not_imported(
    plan: &node::modules::finance::mmex_import::ImportPlan,
    key: &str,
) -> Option<usize> {
    plan.not_imported
        .iter()
        .find(|(t, _)| *t == key)
        .map(|(_, n)| *n)
}

/// Otvorí scaffholding `.mmb` z ľubovoľnej cesty (rovnaký strop ako fixtúry).
fn open_scaffold(path: &Path) -> MmbFile {
    open_mmb_readonly(path, 64 * 1024 * 1024)
        .unwrap_or_else(|e| panic!("scaffholding {} sa otvorí read-only: {e}", path.display()))
}

// --- dôkaz mŕtvosti + tvar nových fixtúr ------------------------------------

/// **Dôkaz mŕtvosti oboch vetiev na fixtúrach** a tvar nových fixtúr.
/// Meria schému a počty riadkov priamo v `.mmb` — to je vstupná podmienka
/// vetvy, nie jej dôsledok.
#[test]
fn wi374_fixture_shape_proves_both_branches_are_live() {
    // (1) legacy vetva splitov: MMEX-om vyrobené legacy fixtúry mali
    //     split tabuľku PRÁZDNU, takže split blok sa nad nimi nevolal.
    assert_eq!(mmb_count("legacy_v1.5.mmb", "SPLITTRANSACTIONS_V1"), 0);
    assert_eq!(mmb_count("legacy_v1.6.mmb", "SPLITTRANSACTIONS_V1"), 0);
    //   moderné fixtúry split riadky majú, ale nie v legacy modeli
    assert_eq!(mmb_count("full_v19.mmb", "SPLITTRANSACTIONS_V1"), 2);
    assert_eq!(mmb_count("min_v19.mmb", "SPLITTRANSACTIONS_V1"), 0);
    assert_eq!(mmb_count("big_50k.mmb", "SPLITTRANSACTIONS_V1"), 0);

    // (2) PARENTID vetva `SUBCATEGID`: stĺpec `SUBCATEGID` v
    //     `CHECKINGACCOUNT_V1` má z MMEX-om vyrobených fixtúr LEN
    //     `legacy_v1.5.mmb` — a tá je legacy model (`SUBCATEGORY_V1`), teda
    //     berie legacy vetvu. PARENTID model so stĺpcom `SUBCATEGID`
    //     (scaffholding po 1.6.4, `mmex_import.rs:184-188`) nemal vstup.
    assert!(
        mmb_columns("legacy_v1.5.mmb", "CHECKINGACCOUNT_V1").contains(&"SUBCATEGID".to_string()),
        "legacy_v1.5.mmb: čakám stĺpec SUBCATEGID (inak nie je čo porovnávať)"
    );
    for f in [
        "full_v19.mmb",
        "legacy_v1.6.mmb",
        "min_v19.mmb",
        "shares_v1_18.mmb",
        "shares_v1_18_upgraded_1_9_4.mmb",
        "big_50k.mmb",
    ] {
        assert!(
            !mmb_columns(f, "CHECKINGACCOUNT_V1").contains(&"SUBCATEGID".to_string()),
            "{f}: čakám, že SUBCATEGID v CHECKINGACCOUNT_V1 NIE JE — inak vetva nie je mŕtva"
        );
    }

    // (3) nové fixtúry: legacy split rows + PARENTID model so stĺpcom
    //     SUBCATEGID. Počty sú MERANÉ na súboroch, ktoré tu ležia.
    assert_eq!(mmb_count("legacy_splits_v1.5.mmb", "SPLITTRANSACTIONS_V1"), 3);
    assert_eq!(
        mmb_count("parentid_subcateg_v1.6.mmb", "SPLITTRANSACTIONS_V1"),
        3
    );
    assert!(
        mmb_columns("legacy_splits_v1.5.mmb", "CHECKINGACCOUNT_V1").contains(&"SUBCATEGID".to_string())
    );
    assert!(
        mmb_columns("parentid_subcateg_v1.6.mmb", "CHECKINGACCOUNT_V1").contains(&"SUBCATEGID".to_string())
    );

    // (4) model zdroja rozhoduje, nie prítomnosť stĺpca (WI 369): legacy
    //     fixtúra má `SUBCATEGORY_V1`, PARENTID fixtúra nie a má
    //     `CATEGORY_V1.PARENTID`.
    assert!(mmb_columns("legacy_splits_v1.5.mmb", "SUBCATEGORY_V1").contains(&"SUBCATEGNAME".to_string()));
    assert!(!mmb_columns("parentid_subcateg_v1.6.mmb", "SUBCATEGORY_V1").contains(&"SUBCATEGNAME".to_string()));
    assert!(mmb_columns("parentid_subcateg_v1.6.mmb", "CATEGORY_V1").contains(&"PARENTID".to_string()));
    assert!(!mmb_columns("legacy_splits_v1.5.mmb", "CATEGORY_V1").contains(&"PARENTID".to_string()));
}

// --- legacy vetva splitov ---------------------------------------------------

/// **Legacy vetva splitov je živá.** `legacy_splits_v1.5.mmb` má tri riadky
/// `SPLITTRANSACTIONS_V1`: dva viazané na hlavičku 100 (60 + 40 = 100) a
/// jeden prasknutý (`TRANSID=999`, nie je v `CHECKINGACCOUNT_V1`). Import
/// VIDÍ dva plánovateľné riadky a ZAPÍŠE dva; nepoužitý detail sa hlási
/// menovito.
#[test]
fn wi374_legacy_split_branch_plans_and_writes_split_rows_by_name() {
    let shared = store();
    let (author, book_id) = setup_book(&shared, "wi374_legacy_splits");
    let file = open_fixture("legacy_splits_v1.5.mmb");

    // NÁHĽAD: koľko riadkov import vidí a plánuje
    let (_preview, plan) = plan_import(&file, &book_id, "wi374-legacy-preview", "EUR")
        .unwrap_or_else(|e| panic!("legacy splits náhľad zlyhal — {}", err_line(&e)));
    assert_eq!(
        plan.splits_transfers.split_rows.len(),
        2,
        "náhľad: plánované riadky splitu (z troch riadkov v `.mmb` je jeden prasknutý)"
    );
    assert_eq!(
        not_imported(&plan, "SPLITTRANSACTIONS_V1_detail"),
        Some(1),
        "náhľad: nepoužitý detail splitu sa hlási MENOVITE (3 riadky − 2 pripojené)"
    );

    // ZÁPIS: koľko riadkov import SKUTOČNE vytvoril
    let out = import_mmb(&shared, &limits(), &author, &book_id, &file, "wi374-legacy-commit")
        .unwrap_or_else(|e| panic!("legacy splits zápis zlyhal — {}", err_line(&e)));
    assert_eq!(out.skipped_already_applied, 0, "prvý zápis nič nepreskakuje");
    // `build_plan` NEplní `splits_transfers` (plní ich len `plan_import`,
    // viď dokument štruktúry) — pravdou zápisu je počet v projekcii, nie
    // počet v pláne.
    assert_eq!(
        not_imported(&out.plan, "SPLITTRANSACTIONS_V1_detail"),
        Some(1),
        "zápis: `not_imported` účtuje nepoužitý detail menovite (`mmex_import.rs:2294-2296`)"
    );
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let written: i64 = s
        .read_conn()
        .query_row(
            "SELECT count(*) FROM fin_tx_split WHERE book_id = ?1",
            params![book_id],
            |r| r.get(0),
        )
        .expect("počet fin_tx_split");
    drop(s);
    assert_eq!(written, 2, "projekcia: presne 2 riadky `fin_tx_split`");

    // **Legacy ID priestor:** `SUBCATEGID` splitu ukazuje do
    // `SUBCATEGORY_V1`, NIE do koreňov `CATEGORY_V1`. Fixtúra má zámerne
    // koreň `CATEGID=7` ('Koren-sedem') AJ podradené `SUBCATEGID=7`
    // ('Pod-sedem') — ak by import siahol do zlého priestoru, dostaneme
    // 'Koren-sedem'. (Presne trieda chyby, ktorú liečil WI 369.)
    assert_eq!(
        split_amount_and_category_path(&shared, &book_id),
        vec![
            (-6000, Some("Doprava:Pod-sedem".to_string())),
            (-4000, Some("Doprava:Pod-osem".to_string())),
        ],
        "legacy split: kategória je PODRADENÁ z `SUBCATEGORY_V1`, nie koreň"
    );
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let on_root: i64 = s
        .read_conn()
        .query_row(
            "SELECT count(*) FROM fin_tx_split sp JOIN fin_category c \
             ON c.category_id = sp.category_id \
             WHERE sp.book_id = ?1 AND c.name = 'Koren-sedem'",
            params![book_id],
            |r| r.get(0),
        )
        .expect("dotaz na koreň");
    drop(s);
    assert_eq!(on_root, 0, "žiadny split nesmie ukazovať na koreň 'Koren-sedem'");

    // hlavička splitu je bez kategórie; druhá transakcia berie legacy
    // `SUBCATEGID` z `SUBCATEGORY_V1` (ten istý priestor ako splity)
    assert_eq!(
        tx_amount_and_category_path(&shared, &book_id),
        vec![
            (-10000, None),
            (-3000, Some("Doprava:Pod-sedem".to_string())),
        ],
        "legacy: hlavička splitu bez kategórie, transakcia so SUBCATEGID → podradená"
    );
}

// --- PARENTID vetva SUBCATEGID ----------------------------------------------

/// **PARENTID vetva `SUBCATEGID` (`mmex_import.rs:1215`) je živá.**
/// `parentid_subcateg_v1.6.mmb` je PARENTID model (`CATEGORY_V1.PARENTID`,
/// žiadny `SUBCATEGORY_V1`) a jeho `CHECKINGACCOUNT_V1` MÁ stĺpec
/// `SUBCATEGID`. Transakcia 200 má `CATEGID=1` (koreň 'Doprava') a
/// `SUBCATEGID=2` (podradený riadok 'Palivo') — výsledná kategória MUSÍ byť
/// podradená, nie koreň. Transakcia 201 (`SUBCATEGID=-1`) je kontrola, že
/// koreň sa berie aj naďalej z `CATEGID`.
#[test]
fn wi374_parentid_subcateg_branch_resolves_child_category_not_root() {
    let shared = store();
    let (author, book_id) = setup_book(&shared, "wi374_parentid_subcateg");
    let file = open_fixture("parentid_subcateg_v1.6.mmb");

    let (_preview, plan) = plan_import(&file, &book_id, "wi374-parentid-preview", "EUR")
        .unwrap_or_else(|e| panic!("parentid_subcateg náhľad zlyhal — {}", err_line(&e)));
    assert_eq!(
        plan.splits_transfers.split_rows.len(),
        2,
        "náhľad: PARENTID split rows (dva z troch, jeden prasknutý)"
    );
    assert_eq!(
        not_imported(&plan, "SPLITTRANSACTIONS_V1_detail"),
        Some(1),
        "náhľad: nepoužitý detail splitu menovite"
    );

    let out = import_mmb(&shared, &limits(), &author, &book_id, &file, "wi374-parentid-commit")
        .unwrap_or_else(|e| panic!("parentid_subcateg zápis zlyhal — {}", err_line(&e)));
    assert_eq!(out.skipped_already_applied, 0, "prvý zápis nič nepreskakuje");
    assert_eq!(
        not_imported(&out.plan, "SPLITTRANSACTIONS_V1_detail"),
        Some(1),
        "zápis: `not_imported` menovite"
    );

    // kategórie transakcií: -5000 je transakcia so SUBCATEGID → PODRADENÁ
    // ('Doprava:Palivo'), NIE koreň 'Doprava'; -8000 je kontrola koreňa
    assert_eq!(
        tx_amount_and_category_path(&shared, &book_id),
        vec![
            (-10000, None),
            (-8000, Some("Jedlo".to_string())),
            (-5000, Some("Doprava:Palivo".to_string())),
        ],
        "PARENTID vetva: SUBCATEGID ukazuje na riadok CATEGORY_V1 (podradený), \
         koreň z CATEGID sa nepoužil"
    );

    // tá istá voľba priestoru platí aj pre split riadky
    // (`mmex_import.rs:1422-1429`): split so `SUBCATEGID=2` patrí do
    // rovnakého priestoru ako korene
    assert_eq!(
        split_amount_and_category_path(&shared, &book_id),
        vec![
            (-6000, Some("Doprava:Palivo".to_string())),
            (-4000, Some("Jedlo".to_string())),
        ],
        "PARENTID split: SUBCATEGID → CATEGORY_V1, CATEGID → CATEGORY_V1"
    );
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let written: i64 = s
        .read_conn()
        .query_row(
            "SELECT count(*) FROM fin_tx_split WHERE book_id = ?1",
            params![book_id],
            |r| r.get(0),
        )
        .expect("počet fin_tx_split");
    drop(s);
    assert_eq!(written, 2, "projekcia: presne 2 riadky `fin_tx_split`");
}

// --- syntetické scaffholdingy pre obe error vetvy ---------------------------

/// Adresár dočasného scaffholdingu (vzor WI 256/258/263).
fn scaffold_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("myhsn-wi374-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("dočasný adresár");
    dir
}

/// Schéma scaffholdingu — DDL odčítané z existujúcich fixtúr
/// (`sqlite_master` nad `legacy_v1.5.mmb` / `legacy_v1.6.mmb`), NIE z
/// cudzieho zdroja (D-104). `txn_id_first` mení PORADIE stĺpcov
/// `CHECKINGACCOUNT_V1`: náhľad (`finance_mmex_map.rs`) číta ID transakcie
/// z POZÍCIE (stĺpec 0), plán (`mmex_import.rs`) z NÁZVU `TRANSID`.
#[rustfmt::skip]
fn scaffold_schema(conn: &rusqlite::Connection, txn_id_first: bool) {
    let checking = if txn_id_first {
        "CREATE TABLE CHECKINGACCOUNT_V1 (TRANSID INTEGER PRIMARY KEY, ACCOUNTID INTEGER NOT NULL, TOACCOUNTID INTEGER, PAYEEID INTEGER, TRANSCODE TEXT NOT NULL, TRANSAMOUNT NUMERIC NOT NULL, STATUS TEXT, TRANSACTIONNUMBER TEXT, NOTES TEXT, CATEGID INTEGER, SUBCATEGID INTEGER, TRANSDATE TEXT, FOLLOWUPID INTEGER, TOTRANSAMOUNT NUMERIC);"
    } else {
        "CREATE TABLE CHECKINGACCOUNT_V1 (ACCOUNTID INTEGER NOT NULL, TRANSID INTEGER PRIMARY KEY, TOACCOUNTID INTEGER, PAYEEID INTEGER, TRANSCODE TEXT NOT NULL, TRANSAMOUNT NUMERIC NOT NULL, STATUS TEXT, TRANSACTIONNUMBER TEXT, NOTES TEXT, CATEGID INTEGER, SUBCATEGID INTEGER, TRANSDATE TEXT, FOLLOWUPID INTEGER, TOTRANSAMOUNT NUMERIC);"
    };
    conn.execute_batch(&format!(
        "CREATE TABLE INFOTABLE_V1 (INFOID INTEGER NOT NULL PRIMARY KEY, INFONAME TEXT NOT NULL UNIQUE, INFOVALUE TEXT NOT NULL);
         CREATE TABLE ACCOUNTLIST_V1 (ACCOUNTID INTEGER PRIMARY KEY, ACCOUNTNAME TEXT NOT NULL UNIQUE, ACCOUNTTYPE TEXT NOT NULL, ACCOUNTNUM TEXT, STATUS TEXT NOT NULL, NOTES TEXT, HELDAT TEXT, WEBSITE TEXT, CONTACTINFO TEXT, ACCESSINFO TEXT, INITIALBAL NUMERIC, FAVORITEACCT TEXT NOT NULL, CURRENCYID INTEGER NOT NULL);
         CREATE TABLE CURRENCYFORMATS_V1 (CURRENCYID INTEGER PRIMARY KEY, CURRENCYNAME TEXT NOT NULL UNIQUE, PFX_SYMBOL TEXT, SFX_SYMBOL TEXT, DECIMAL_POINT TEXT, GROUP_SEPARATOR TEXT, UNIT_NAME TEXT, CENT_NAME TEXT, SCALE INTEGER, BASECONVRATE NUMERIC, CURRENCY_SYMBOL TEXT NOT NULL UNIQUE, CURRENCY_TYPE TEXT NOT NULL);
         {checking}
         CREATE TABLE SPLITTRANSACTIONS_V1 (SPLITTRANSID INTEGER PRIMARY KEY, TRANSID INTEGER NOT NULL, CATEGID INTEGER, SUBCATEGID INTEGER, SPLITTRANSAMOUNT NUMERIC);
         CREATE TABLE CATEGORY_V1 (CATEGID INTEGER PRIMARY KEY, CATEGNAME TEXT NOT NULL UNIQUE, ACTIVE INTEGER, PARENTID INTEGER);
         CREATE TABLE PAYEE_V1 (PAYEEID INTEGER PRIMARY KEY, PAYEENAME TEXT NOT NULL UNIQUE, CATEGID INTEGER, NUMBER TEXT, WEBSITE TEXT, NOTES TEXT, ACTIVE INTEGER, PATTERN TEXT);"
    ))
    .expect("scaffholding schéma");
    conn.execute(
        "INSERT INTO INFOTABLE_V1 (INFONAME, INFOVALUE) VALUES ('DATAVERSION','3')",
        [],
    )
    .expect("DATAVERSION");
    conn.execute(
        "INSERT INTO CURRENCYFORMATS_V1 (CURRENCYID, CURRENCYNAME, DECIMAL_POINT, SCALE, BASECONVRATE, CURRENCY_SYMBOL, CURRENCY_TYPE) VALUES (2,'European euro','.',100,1,'EUR','Fiat')",
        [],
    )
    .expect("mena");
    conn.execute(
        "INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, INITIALBAL, FAVORITEACCT, CURRENCYID) VALUES (1,'Účet A','Checking','Open',500.0,'FALSE',2)",
        [],
    )
    .expect("účet A");
    conn.execute(
        "INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE, PARENTID) VALUES (1,'Doprava',1,-1)",
        [],
    )
    .expect("kategória");
    conn.execute(
        "INSERT INTO PAYEE_V1 (PAYEEID, PAYEENAME, CATEGID) VALUES (1,'Tankovanie',-1)",
        [],
    )
    .expect("príjemca");
    conn.execute_batch("PRAGMA user_version = 18;")
        .expect("user_version");
}

/// **Error vetva 1 (`mmex_import.rs:1394`): split na prevode.**
/// Riadok `SPLITTRANSACTIONS_V1` ukazuje na `TRANSCODE='Transfer'`. Nohy
/// prevodu nie sú hlavička so splitmi — import MUSÍ prasknúť menovito,
/// tiché zahodenie je zakázané. Vstup je syntetický scaffholding, lebo
/// žiadna MMEX-om vyrobená fixtúra túto kombináciu neobsahuje (merané:
/// `SPLITTRANSACTIONS_V1` má riadky len `full_v19.mmb`, ten nemá Transfer
/// so splitom).
#[test]
fn wi374_split_on_transfer_is_named_error_in_preview_and_commit() {
    let dir = scaffold_dir("split-on-transfer");
    let db = dir.join("split_on_transfer.mmb");
    {
        let conn = rusqlite::Connection::open(&db).expect("scaffholding DB");
        scaffold_schema(&conn, true);
        conn.execute(
            "INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, STATUS, INITIALBAL, FAVORITEACCT, CURRENCYID) VALUES (2,'Účet B','Checking','Open',100.0,'FALSE',2)",
            [],
        )
        .expect("účet B");
        conn.execute(
            "INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, STATUS, NOTES, CATEGID, SUBCATEGID, TRANSDATE, FOLLOWUPID, TOTRANSAMOUNT) VALUES (300, 1, 2, 1, 'Transfer', 25.0, '', '', -1, -1, '2025-05-05', -1, 25.0)",
            [],
        )
        .expect("prevod");
        conn.execute(
            "INSERT INTO SPLITTRANSACTIONS_V1 (SPLITTRANSID, TRANSID, CATEGID, SUBCATEGID, SPLITTRANSAMOUNT) VALUES (3001, 300, 1, -1, 25.0)",
            [],
        )
        .expect("split na prevode");
        drop(conn);
    }

    let shared = store();
    let (author, book_id) = setup_book(&shared, "wi374_split_on_transfer");
    let file = open_scaffold(&db);

    const WANT: &str = "SPLITTRANSACTIONS_V1 TRANSID=300: split na prevode — nohy prevodu nie sú hlavička so splitmi; tiché zahodenie je zakázané";

    let err = plan_import(&file, &book_id, "wi374-transfer-preview", "EUR")
        .expect_err("náhľad MUSÍ zlyhať menovito (split na prevode), nie ticho prejsť");
    assert_eq!(err.code, "import_split_on_transfer_unsupported", "detail: {}", err.detail);
    assert_eq!(err.detail, WANT, "hláška splitu na prevode je viazaná DOSLOVNE");

    let err = import_mmb(&shared, &limits(), &author, &book_id, &file, "wi374-transfer-commit")
        .expect_err("zápis MUSÍ zlyhať menovito (split na prevode)");
    assert_eq!(err.code, "import_split_on_transfer_unsupported", "detail: {}", err.detail);
    assert_eq!(err.detail, WANT, "zápis hlási tú istú hlášku");

    // hlasné odmietnutie = nič nezapísané
    assert_eq!(count_table(&shared, "fin_account"), 0, "odmietnutý import nezapísal účty");
    assert_eq!(count_table(&shared, "fin_transaction"), 0, "odmietnutý import nezapísal transakcie");
    assert_eq!(count_table(&shared, "fin_tx_split"), 0, "odmietnutý import nezapísal splity");
}

/// **WI 516 (rozhodnutie riaditeľa #6017, variant A) mení dosiahnuteľnosť
/// tejto vetvy — a preto aj tento test.** Pôvodná dosiahnuteľnosť
/// `import_split_header_missing` bola postavená VÝHRADNE na divergencii
/// čítania ID transakcie: náhľad čítal POZÍCIU 0
/// (`finance_mmex_map.rs:1649` na `main`), plán NÁZOV `TRANSID`
/// (`mmex_import.rs:1166` na `main`). Preto bola táto fixtúra scaffholding
/// s `ACCOUNTID` ako prvým stĺpcom — split `TRANSID=1` náhľad pustil dnu
/// (1 je ACCOUNTID čítaný z pozície) a plán ho nenájde (hlavička má
/// `TRANSID=400`).
///
/// Variant A číta ID transakcie na oboch stranách JEDNOU funkciou z mena
/// stĺpca (`finance_mmex_map::txn_id_of`, `txn_id_column`), takže tá
/// divergencia v kóde nie je — odstránili sme ju ÚMYSELNE, nie náhodou.
/// Nameraná realita po zjednotení (tá istá fixtúra, vetva WI 516):
/// `plan_import` **prejde**, prasknutý split menuje náhľad menovito
/// (`mmex_dangling_ref`, WI 232 / D-135) a do plánu sa nedostane
/// (`split_rows=[]`, `unplannable_splits=[]`). Duch testu ostáva:
/// prasknutý split NIE JE tichý skip — mení sa len miesto, kde sa menuje.
///
/// Obranná vetva `import_split_header_missing` (na vetve WI 516
/// `mmex_import.rs:1433/1440/1447` a počítadlo `2498`; na `main` `13f9e084`
/// `1399/1406/1413` a `2464`) **zostáva v produkcii** — nemaže sa (hranica
/// karty 516). Po zjednotení sa nepodarilo zostrojiť vstup, ktorý by ju
/// dosiahol (v hlavičkovej slučke plánu nie je `continue`), je to interná
/// poistka konzistencie plánu.
#[test]
fn wi374_split_bez_hlavicky_menovite_dangling_v_nahlade_import_prejde() {
    let dir = scaffold_dir("split-header-missing");
    let db = dir.join("split_header_missing.mmb");
    {
        let conn = rusqlite::Connection::open(&db).expect("scaffholding DB");
        scaffold_schema(&conn, false);
        conn.execute(
            "INSERT INTO CHECKINGACCOUNT_V1 (ACCOUNTID, TRANSID, TOACCOUNTID, PAYEEID, TRANSCODE, TRANSAMOUNT, STATUS, NOTES, CATEGID, SUBCATEGID, TRANSDATE, FOLLOWUPID, TOTRANSAMOUNT) VALUES (1, 400, -1, 1, 'Withdrawal', 100.0, '', '', 1, -1, '2025-06-05', -1, 0)",
            [],
        )
        .expect("hlavička");
        conn.execute(
            "INSERT INTO SPLITTRANSACTIONS_V1 (SPLITTRANSID, TRANSID, CATEGID, SUBCATEGID, SPLITTRANSAMOUNT) VALUES (4001, 1, 1, -1, 10.0)",
            [],
        )
        .expect("split bez hlavičky v pláne");
        drop(conn);
    }

    let shared = store();
    let (author, book_id) = setup_book(&shared, "wi374_split_header_missing");
    let file = open_scaffold(&db);

    // (1) náhľad: ID transakcie je 400 — čítané MENOM, poradie stĺpcov
    // už nerozdieli náhľad od plánu (WI 516)
    let (preview, plan) = plan_import(&file, &book_id, "wi374-header-preview", "EUR")
        .expect("po WI 516 MUSÍ náhľad prejsť — prasknutý split menuje náhľad, nie plán");
    let txn_ids: Vec<i64> = preview
        .map_records
        .iter()
        .filter(|r| r.source_table == "CHECKINGACCOUNT_V1" && r.target_table == "fin_transaction")
        .map(|r| r.source_id)
        .collect();
    assert_eq!(
        txn_ids,
        vec![400],
        "náhľad musí vidieť TRANSID=400, nie ACCOUNTID=1"
    );

    // (2) prasknutý split = menovitá chyba náhľadu (WI 232), NIE tichý skip
    let dangling: Vec<(i64, String, String)> = preview
        .errors
        .iter()
        .filter(|e| e.source_table == "SPLITTRANSACTIONS_V1")
        .map(|e| (e.source_id, e.code.to_string(), e.detail.clone()))
        .collect();
    assert_eq!(
        dangling.len(),
        1,
        "prasknutý split musí ostať menovitý (D-135): {dangling:?}"
    );
    assert_eq!(dangling[0].0, 4001, "source_id prasknutého splitu");
    assert_eq!(dangling[0].1, "mmex_dangling_ref", "kód prasknutého splitu");
    assert_eq!(
        dangling[0].2,
        "TRANSID Some(1) nie je v CHECKINGACCOUNT_V1 — split bez transakcie (karta WI 232: menovito, nie ticho)",
        "hláška prasknutého splitu je viazaná DOSLOVNE"
    );

    // (3) plán: split nikam nepretečie — ani do riadkov, ani do počítadla
    assert!(
        plan.splits_transfers.split_rows.is_empty(),
        "prasknutý split sa nesmie plánovať: {:?}",
        plan.splits_transfers.split_rows
    );
    assert!(
        plan.splits_transfers.unplannable_splits.is_empty(),
        "po WI 516 ho zamietol náhľad, nie plán: {:?}",
        plan.splits_transfers.unplannable_splits
    );

    // (4) zápis: hlavička áno, split nie (pred WI 516 padol celý import)
    import_mmb(
        &shared,
        &limits(),
        &author,
        &book_id,
        &file,
        "wi374-header-commit",
    )
    .expect("zápis MUSÍ po WI 516 prejsť — prasknutá vec je menovito zamietnutá v náhľade");
    assert_eq!(
        count_table(&shared, "fin_transaction"),
        1,
        "hlavička 400 sa zapíše"
    );
    assert_eq!(
        count_table(&shared, "fin_tx_split"),
        0,
        "prasknutý split sa nezapíše"
    );
}
