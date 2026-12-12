//! # WI 469 — stráže migrácie **V24** (kryce indexy s `tx_id`)
//!
//! Migrácia V24 (`accounts::MIGRATION_V24`, písomné OK riaditeľa) mení **len
//! indexy**: `fin_tx_cover` (V3) a `fin_tx_cat` (V14) dostávajú `tx_id`, lebo
//! predikát `transfer_link::EXCLUDE_LIVE_TRANSFER_LEGS` (karty 443/448) je
//! korelovaný na `(l.book_id, l.tx_id)` a agregát preto potrebuje `t.tx_id`.
//! Tento súbor stráže tri veci, ktoré bez nej idú mimo záznam:
//!
//! 1. **štruktúru** oboch indexov presne (poradie stĺpcov je súčasť definície),
//! 2. **down migráciu** — tá sa neregistruje do rebríka (D-62: rebrík je
//!    dopredu), takže by sa rozšla so zdrojom potichu. Stráž ju porovnáva s
//!    DDL, ktoré vytvorili **pôvodné** konštanty V3/V14, nie sopísaným
//!    reťazcom, a vracia migráciu späť, aby dokázala, že návrat je presný,
//! 3. **plán** dashboardu (`dashboard_totals_sql`, `dashboard_top_sql`) a
//!    agregátu projektov (`project_aggregate_sql`) — vety, ktoré od kariet
//!    443/448 platia tú istú daň ako reporty, ale doteraz **žiadnu** stráž
//!    plánu nemali.
//!
//! ## Zistenie, ktoré stráž sčítava a nerieši (hlásené riaditeľovi)
//!
//! Karta predpokladala, že dashboard a projekty platia daň **chýbajúcim
//! `tx_id` v krycom indexe**. Namerané `EXPLAIN QUERY PLAN` nad produktovými
//! vetami (prázdna knižnica aj 1 000 000 riadkov, pred migráciou aj po nej —
//! plán sa **nezmenil**) ukazuje inak:
//!
//! ```text
//! dashboard totals_sql / top_sql:
//!   SEARCH t USING INDEX fin_tx_list (book_id=? AND date>? AND date<?)
//! project_aggregate:
//!   SEARCH t USING INDEX fin_tx_cat (book_id=?)
//! ```
//!
//! Dashboard sa **nikdy** nedíval na `fin_tx_cover`: filtruje rozsah dátumu a
//! v `fin_tx_cover` je `date` až za `account_id`, takže prefix nedokáže
//! rozsah obslúžiť — planner si vyberie `fin_tx_list (book_id, date DESC,
//! tx_id DESC)`. Agregát projektov filtruje `project_id`, ktorý **nie je v
//! žiadnom indexe** (V18 ho len pridal ako stĺpec). `tx_id` v krycom indexe
//! teda týmto dvom vetám daň neznižuje; daň im robí korelovaný `NOT EXISTS`
//! nad `fin_transfer_link` a dopĺňanie riadkov z tabule. Čo by ich kryté
//! spravilo (index `(book_id, date, …, tx_id)` pre dashboard, index
//! `(book_id, project_id, …)` pre projekty) je **rozhodnutie riaditeľa**, nie
//! táto karta — preto tu stráž asertuje triedu regresie, ktorú skutočne
//! držíme (žiadny plný SCAN, väzba hľadaná indexom), a **nie** krycie, ktoré
//! v pláne nie je. Písať do testu `USING COVERING INDEX`, keď plán hovorí
//! niečo iné, by stráž zrušilo.
//!
//! Stráž `finance_wi184_plan.rs` (report kategórií) a `finance_wi66_report_builder.rs`
//! (builder) ostávajú autoritou pre krycie cesty reportov; táto súbor im
//! nerozporuje ani ich neprepisuje.

#![cfg(feature = "module-finance")]

use node::api::SharedStore;
use node::modules::finance::{accounts, rest_dashboard, rest_projects};
use node::store::Store;
use std::sync::{Arc, Mutex};

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

/// Router je tu preto, lebo modulové migrácie viaže `start_modules` na
/// stavebník routeru — bez neho by `fin_*` tabuľky a indexy neexistovali a
/// plán by sa počítal na prázdnej schéme (rovnaký postup ako
/// `finance_wi184_plan.rs`).
fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi469-guards-media")),
        node::calls::CallsState::off(shared.clone()),
        &node::cors::HttpConfig::default(),
        std::sync::Arc::new(node::roles::AuthConfig::default()),
        node::modules::ModulesConfig::default(),
        std::sync::Arc::new(node::caps::CreateGate::new(node::caps::ChannelsConfig::default())),
    )
}

/// Jednosĺpcový výber ako `Vec<String>` (poradie riadkov = poradie stĺpcov
/// indexu; `seq` tento build v `pragma_index_info` nemá).
fn q_text(shared: &SharedStore, sql: &str) -> Vec<String> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let mut stmt = s
        .read_conn()
        .prepare(sql)
        .unwrap_or_else(|e| panic!("prepare {sql}: {e}"));
    let mut rows = stmt.query([]).unwrap();
    let mut out = Vec::new();
    while let Some(r) = rows.next().unwrap() {
        out.push(r.get::<_, String>(0).unwrap());
    }
    out
}

/// `EXPLAIN QUERY PLAN` ako jeden reťazec oddelený `|` (rovnaká konvencia
/// ako `finance_wi184_plan.rs`, aby sa asercie dali čítať rovnako).
/// `prepare` (nie `prepare_cached`): po `DROP`/`CREATE INDEX` sa plán musí
/// prepočítať, nie vrátiť zo cache.
fn plan(shared: &SharedStore, sql: &str, binds: &[&dyn rusqlite::ToSql]) -> String {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let mut stmt = s
        .read_conn()
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .unwrap();
    let rows = stmt.query_map(binds, |r| r.get::<_, String>(3)).unwrap();
    let mut out = Vec::new();
    for r in rows {
        out.push(r.unwrap());
    }
    out.join(" | ")
}

/// Riadok `CREATE INDEX <index> …` z migračnej konštanty, bez bodkočiarky.
/// Stráž ním viaže DDL v databáze na **zdroj** (konštantu), nie na vlastnú
/// kópiu reťazca — inak by sa definícia rozšla so zdrojom a test by to
/// nechal prejsť.
fn create_line(migration_sql: &str, index: &str) -> String {
    migration_sql
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with(&format!("CREATE INDEX {index}")))
        .unwrap_or_else(|| panic!("konštanta neobsahuje CREATE INDEX {index}: {migration_sql}"))
        .trim_end_matches(';')
        .trim()
        .to_string()
}

fn ddl_of(shared: &SharedStore, index: &str) -> String {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let mut stmt = s
        .read_conn()
        .prepare("SELECT sql FROM sqlite_master WHERE type = 'index' AND name = ?1")
        .unwrap();
    let sql: String = stmt
        .query_row([index], |r| r.get(0))
        .unwrap_or_else(|e| panic!("index {index} neexistuje v sqlite_master: {e}"));
    sql.trim().trim_end_matches(';').trim().to_string()
}

// ---------------------------------------------------------------------------
// 1) štruktúra: oba indexy po V24 presne podľa definície
// ---------------------------------------------------------------------------

/// Oba kryce indexy musia po migrácii niesť **rovnaké stĺpce ako pred ňou +
/// `tx_id` na konci**. Poradie je súčasť definície: mení, ktorý prefix planner
/// môže použiť, preto sa nedá kontrolovať množinou stĺpcov.
#[test]
fn wi469_v24_kryce_indexy_obsahuju_tx_id_na_konci() {
    let shared = store();
    let _app = router_with(shared.clone());

    for (index, expected) in [
        (
            "fin_tx_cover",
            vec!["book_id", "account_id", "date", "amount", "trashed_on", "status", "tx_id"],
        ),
        (
            "fin_tx_cat",
            vec!["book_id", "category_id", "trashed_on", "account_id", "amount", "tx_id"],
        ),
    ] {
        let cols = q_text(&shared, &format!("SELECT name FROM pragma_index_info('{index}')"));
        assert_eq!(
            cols, expected,
            "{index} musí mať stĺpce {expected:?} — definícia V3/V14 + `tx_id` z V24"
        );
    }
}

// ---------------------------------------------------------------------------
// 2) down migrácia: návrat je presne stará definícia
// ---------------------------------------------------------------------------

/// Down migrácia sa **neregistruje** do rebríka (D-62: rebrík je dopredu,
/// `apply_module_migrations` nepozná spätný chod), takže by sa rozšla so
/// zdrojom potichu. Stráž ju porovná s DDL, ktoré vytvorili **pôvodné**
/// konštanty — `accounts::MIGRATION_V3` (`fin_tx_cover`) a
/// `accounts::MIGRATION_V14_TX_CAT_INDEX` (`fin_tx_cat`) — a potom vráti V24
/// späť, aby dokázala, že round-trip je identický.
#[test]
fn wi469_v24_down_migracia_vracia_presne_stare_indexy() {
    let shared = store();
    let _app = router_with(shared.clone());

    // (a) po V24: DDL v databáze = CREATE riadok konštanty V24
    for index in ["fin_tx_cover", "fin_tx_cat"] {
        assert_eq!(
            ddl_of(&shared, index),
            create_line(accounts::MIGRATION_V24, index),
            "DDL indexu {index} po V24 nezodpovedá konštante MIGRATION_V24"
        );
    }

    // (b) down: DDL = CREATE riadok PÔVODNEJ konštanty (V3 / V14), nie kópia
    {
        let mut g = shared.lock().unwrap_or_else(|p| p.into_inner());
        g.module_conn()
            .execute_batch(accounts::MIGRATION_V24_DOWN)
            .expect("MIGRATION_V24_DOWN musí ísť bez konfliktu");
    }
    assert_eq!(
        ddl_of(&shared, "fin_tx_cover"),
        create_line(accounts::MIGRATION_V3, "fin_tx_cover"),
        "down migrácia nevrátila fin_tx_cover do definície migrácie V3"
    );
    assert_eq!(
        ddl_of(&shared, "fin_tx_cat"),
        create_line(accounts::MIGRATION_V14_TX_CAT_INDEX, "fin_tx_cat"),
        "down migrácia nevrátila fin_tx_cat do definície migrácie V14"
    );
    // Down nesmie zanechať `tx_id` v štruktúre — inak by bol návrat len
    // premenovaný, nie vrátený.
    for index in ["fin_tx_cover", "fin_tx_cat"] {
        let cols = q_text(&shared, &format!("SELECT name FROM pragma_index_info('{index}')"));
        assert!(
            !cols.iter().any(|c| c == "tx_id"),
            "po down migrácii {index} stále obsahuje tx_id: {cols:?}"
        );
    }

    // (c) round-trip: V24 znova a DDL je opäť definícia V24
    {
        let mut g = shared.lock().unwrap_or_else(|p| p.into_inner());
        g.module_conn()
            .execute_batch(accounts::MIGRATION_V24)
            .expect("MIGRATION_V24 musí ísť znova po down migrácii");
    }
    for index in ["fin_tx_cover", "fin_tx_cat"] {
        assert_eq!(
            ddl_of(&shared, index),
            create_line(accounts::MIGRATION_V24, index),
            "po round-tripe down→V24 nie je DDL indexu {index} identický s V24"
        );
    }
}

// ---------------------------------------------------------------------------
// 3) plán dashboardu a projektov
// ---------------------------------------------------------------------------

/// Vety dashboardu (`WI 443`/`WI 448`) platia tú istú daň ako reporty, ale
/// doteraz nemali stráž. Stráž drží triedu regresie, ktorú skutočne držíme:
/// **žiadny plný SCAN transakcií** a **korelovaná noha hľadaná indexom**
/// (PK `fin_transfer_link`). Krycie indexy tu nie sú — vidí to plán a
/// dokumentuje to úvod súboru; asertovať ich by znamenalo písať do testu
/// niečo, čo plán nerobí.
#[test]
fn wi469_dashboard_totals_a_top_nespadaju_na_scan_a_no_hy_hlada_indexom() {
    let shared = store();
    let _app = router_with(shared.clone());
    let empty = String::new();
    let one: i64 = 1;

    for (label, sql, binds) in [
        (
            "dashboard totals_sql",
            rest_dashboard::dashboard_totals_sql(),
            vec![&empty as &dyn rusqlite::ToSql, &empty, &one],
        ),
        (
            "dashboard top_sql",
            rest_dashboard::dashboard_top_sql(),
            vec![&empty as &dyn rusqlite::ToSql, &empty, &one, &one],
        ),
    ] {
        let p = plan(&shared, &sql, &binds);
        eprintln!("{label}: {p}");
        assert!(
            !p.contains("SCAN fin_transaction") && !p.contains("SCAN t "),
            "{label} obsahuje plný SCAN transakcií: {p}"
        );
        assert!(
            p.contains("SEARCH l USING INDEX sqlite_autoindex_fin_transfer_link_1"),
            "{label}: noha prevodu sa nehľadá indexom PK fin_transfer_link — \
             predikát EXCLUDE_LIVE_TRANSFER_LEGS je drahý pri každom riadku: {p}"
        );
        assert!(
            !p.contains("SCAN l "),
            "{label}: korelovaný NOT EXISTS skenuje fin_transfer_link: {p}"
        );
    }
}

/// Agregát projektov (detail projektu, `WI 443` časť B) — tá istá stráž pre
/// tretieho platcu. `project_id` nie je v žiadnom indexe (V18 ho len pridal
/// ako stĺpec), preto ani tu stráž neasertuje krycie; drží SCAN-preč a
/// indexovanú nohu.
#[test]
fn wi469_project_agregat_nespada_na_scan_a_no_hy_hlada_indexom() {
    let shared = store();
    let _app = router_with(shared.clone());
    let empty = String::new();

    let sql = rest_projects::project_aggregate_sql();
    let p = plan(&shared, &sql, &[&empty as &dyn rusqlite::ToSql, &empty]);
    eprintln!("project_aggregate: {p}");
    assert!(
        !p.contains("SCAN fin_transaction") && !p.contains("SCAN t "),
        "agregát projektov obsahuje plný SCAN transakcií: {p}"
    );
    assert!(
        p.contains("SEARCH l USING INDEX sqlite_autoindex_fin_transfer_link_1"),
        "agregát projektov: noha prevodu sa nehľadá indexom PK fin_transfer_link: {p}"
    );
    assert!(
        !p.contains("SCAN l "),
        "agregát projektov: korelovaný NOT EXISTS skenuje fin_transfer_link: {p}"
    );
}
