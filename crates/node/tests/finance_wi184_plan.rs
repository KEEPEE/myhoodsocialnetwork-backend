#![cfg(feature = "module-finance")]
//! **WI 184 — plan assert pre covering index `fin_tx_cat` (neignorovaný).**
//!
//! Karta WI 65 rez 3 pridala migráciou V14 index
//! `fin_tx_cat (book_id, category_id, trashed_on, account_id, amount)`, aby
//! agregácia podľa kategórie nešla cez nedokrývajúci `fin_tx_list` a
//! nedopĺňala riadky z tabuľky (merané 1 399 → 439 ms). 1M bench je
//! `#[ignore]` — jeho čísla teda v CI nie sú a po indexe nik sľubne
//! nepátra. Tento súbor pridáva to, čo v CI chýbalo: **štrukturálnu** a
//! **plánovú** stráž nad produkčnou SQL reportu, bez benchu a bez dát.
//!
//! Rozsah stráže je vzor `d60_zostatok_plan_covering_index_bez_temp_btree_a_scanu`
//! (`finance_f18c_accounts.rs`), ale viazaný na report podľa kategórie:
//! SQL berieme priamo z produkčného zdroja — `report_dim("category")` +
//! `report_sql(...)` z `rest_accounts` — teda tú istú, akú stavia handler
//! (rovnaké puto ako pri benchi; vlastný reťazec by strážil niečo iné,
//! než reálne beží).
//!
//! **Jedna klauzula karty je nad produkčnou SQL neuspokojiteľná a test to
//! otvorene dokumentuje:** `USE TEMP B-TREE` v pláne reportu nie je stopa
//! dopĺňania riadkov, dôsledok agregácie a zoradenia: `GROUP BY` má tri
//! stĺpce naprieč joinom (`t.category_id, a.currency, a.currency_scale`) a
//! `ORDER BY` obsahuje výraz `(gk IS NULL)` — ten nemôže ísť po žiadnom
//! indexe, meniť produkčné SQL karta zakazuje. Trieda chyby, ktorú karta
//! zakazuje (a ktorú V14 opravila), je **dopĺňanie riadkov z tabuľky**:
//! `SEARCH t USING INDEX fin_tx_list` bez `COVERING`, plný `SCAN` a
//! `TABLE ACCESS TO`. Tie test vylučuje doslovne. Zostatné temp B-stromy
//! test pripúšťa **len** nad agregátom (`FOR GROUP BY` / `FOR ORDER BY`) —
//! tie triedia najviac `STROP_SKUPIN + 1 = 201` skupín, nie 1M riadkov.
//! Doslovný riadok plánu tlačí do stopy CI (`WI184-PLAN`), aby rozhodnutie
//! nepoložilo na tvrdení.
//!
//! **Negatívna kontrola je test, nie tvrdenie:** druhý test index v testovej
//! úložni dočasne odstráni (`DROP INDEX`) a tvrdí, že asertcia plánu potom
//! spadnú — plán sa vráti na nedokrývajúci index (po V24 `fin_tx_cover`,
//! pred ňou `fin_tx_list`, rozhodnutie **#5497**), presne na regressiu, ktorú
//! V14 opravila. Bez tohto testu by karta (c) bola len slovo.
//!
//! Clean-room: kód MMEX som nečítal.

use node::api::SharedStore;
use node::modules::finance::rest_accounts::{report_dim, report_sql};
use node::store::Store;
use std::sync::{Arc, Mutex};

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

/// Router je tu preto, lebo modulové migrácie viaže `start_modules` na
/// stavebník routeru (`modules/mod.rs`) — bez neho by `fin_*` tabuľky
/// neexistovali a plán by sa počítal na prázdnej schéme. Dáta netreba:
/// bez `ANALYZE` sú odhady plannera statické, plán je nad prázdnu aj
/// nad 1M knižnicou ten istý (overené na 100k riadkoch).
fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi184-test-media")),
        node::calls::CallsState::off(shared.clone()),
        &node::cors::HttpConfig::default(),
        std::sync::Arc::new(node::roles::AuthConfig::default()),
        node::modules::ModulesConfig::default(),
        std::sync::Arc::new(node::caps::CreateGate::new(node::caps::ChannelsConfig::default())),
    )
}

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

/// Plán produkčného kategóriového reportu: `report_dim("category")` +
/// `report_sql(...)` — tá istá SQL, akú stavia `report_transactions`
/// (prázdny filter fragment, `LIMIT ?4` = `STROP_SKUPIN + 1`, rovnako
/// ako bench `finance_wi65_perf.rs`). Väzby sú ľubovoľné: EXPLAIN sa
/// nevykonáva, planner ich nepotrebuje na výber plánu.
fn category_report_plan(shared: &SharedStore) -> String {
    let (expr, order) = report_dim("category").expect("rozmer category existuje");
    let sql = report_sql(expr, order, "", 4);
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    // `prepare` (nie `prepare_cached`): rusqlite nesmie vrátiť starý
    // statement po `DROP INDEX` — plán sa musí prepočítať.
    let mut stmt = s
        .read_conn()
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .unwrap();
    let book = String::new();
    let account = String::new();
    let trashed_i: i64 = 1;
    let fetch: i64 = 201;
    let bound: Vec<&dyn rusqlite::ToSql> = vec![&book, &account, &trashed_i, &fetch];
    let lines: Vec<String> = stmt
        .query_map(bound.as_slice(), |r| r.get::<_, String>(3))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    // Dôkaz v stope CI: karta chce plán, nie tvrdenie.
    for l in &lines {
        println!("WI184-PLAN {l}");
    }
    lines.join(" | ")
}

/// (a) + (b): štruktúra indexu a plán produkčnej SQL naraz.
#[test]
fn wi184_report_kategore_pouziva_covering_index_fin_tx_cat() {
    let shared = store();
    let _app = router_with(shared.clone());

    // (a) Štruktúra: migrácia V14 definuje index presne v tomto poradí,
    // **WI 469 (V24)** k nemu pridáva `tx_id` — krycie stĺpce, nie filter.
    // Poradie riadkov `pragma_index_info` je poradím stĺpcov indexu
    // (rovnaké predpoklady ako d60-stráž; `seq` tento build nepoužíva).
    let cols = q_text(&shared, "SELECT name FROM pragma_index_info('fin_tx_cat')");
    assert_eq!(
        cols,
        vec!["book_id", "category_id", "trashed_on", "account_id", "amount", "tx_id"],
        "fin_tx_cat musí mať stĺpce (book_id, category_id, trashed_on, account_id, amount, tx_id) — definícia V14 + V24"
    );

    // (b) Plán produkčnej agregácie podľa kategórie.
    let plan = category_report_plan(&shared);
    assert!(
        plan.contains("USING COVERING INDEX fin_tx_cat"),
        "report podľa kategórie neide cez covering index fin_tx_cat: {plan}"
    );
    assert!(
        !plan.contains("SCAN fin_transaction") && !plan.contains("SCAN t "),
        "report podľa kategórie obsahuje plný SCAN transakcií: {plan}"
    );
    assert!(
        !plan.contains("TABLE ACCESS TO"),
        "report podľa kategórie dopĺňa riadky z tabuľky, teda nie je covering: {plan}"
    );
    // Temp B-stromy: povolené len nad agregátom (≤ 201 skupín), zakázané
    // kdekoľvek inokedy — zdôvodnenie v úvode súboru.
    for line in plan.split(" | ") {
        if line.contains("USE TEMP B-TREE") {
            assert!(
                line == "USE TEMP B-TREE FOR GROUP BY" || line == "USE TEMP B-TREE FOR ORDER BY",
                "plán obsahuje temp B-strom nad riadkami, nie len nad skupinami: {line} (plán: {plan})"
            );
        }
    }
}

/// (c) Negatívna kontrola: stráž hryzie. Index odstránime priamo v
/// testovej úložni a plánu sa covering cesta vytratí — keby prvý test
/// aseroval niečo, čo plán robí aj bez indexu, tento test by to odhalil.
#[test]
fn wi184_plan_assert_hryzie_po_odstraneni_fin_tx_cat() {
    let shared = store();
    let _app = router_with(shared.clone());

    let before = category_report_plan(&shared);
    assert!(
        before.contains("USING COVERING INDEX fin_tx_cat"),
        "pred odstránením indexu musí plán ukazovať fin_tx_cat: {before}"
    );

    // Dočasné vypnutie indexu — priamo v testovej (in-memory) úložni.
    {
        let mut g = shared.lock().unwrap_or_else(|p| p.into_inner());
        g.module_conn()
            .execute("DROP INDEX fin_tx_cat", [])
            .expect("DROP INDEX v testovej úložni");
    }

    let after = category_report_plan(&shared);
    assert!(
        !after.contains("USING COVERING INDEX fin_tx_cat"),
        "po DROP INDEX fin_tx_cat plán stále ukazuje fin_tx_cat — asercia prvého testu nehryzie: {after}"
    );
    // Fallback je presne tá regressia, ktorú V14 opravila: nedokrývajúci
    // index (V14 komentár v `accounts.rs` cituje ten istý plán).
    //
    // Meno fallbacku sa zmenilo kvôli migrácii V24 (rozhodnutie **#5497**):
    // `fin_tx_cover` v nej dostáva `tx_id`, a preto si ho po `DROP INDEX
    // fin_tx_cat` vyberie planner namiesto `fin_tx_list`.
    assert!(
        after.contains("fin_tx_cover"),
        "po odstránení fin_tx_cat očakávame návrat na nedokrývajúci fin_tx_cover: {after}"
    );
    // MENO nestačí — musí byť dokázané, že fallback NIE JE krytý. Plán po
    // `DROP INDEX fin_tx_cat` nesmie obsahovať `USING COVERING INDEX` vôbec
    // (žiadny index), inak by stráž púšťala dopĺňanie riadkov z tabule.
    assert!(
        !after.contains("USING COVERING INDEX"),
        "po DROP INDEX fin_tx_cat plán nesmie byť USING COVERING INDEX — fallback dopĺňa riadky z tabuľky: {after}"
    );
}
