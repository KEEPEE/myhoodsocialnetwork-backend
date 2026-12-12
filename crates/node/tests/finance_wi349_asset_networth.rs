#![cfg(feature = "module-finance")]
//! **WI 349 (F18k) rez 2B, časť 2:** majetková hodnota — **kôš a uzávera sú
//! dva stavy, nie jeden** (rozhodnutie riaditeľa **#4581**).
//!
//! # Čo sme zmerali (a preto tento súbor vyzerá tak, ako vyzerá)
//! Karta hovorí „dashboard net-worth“. Mierka pravdy je `grep`, nie karta,
//! takže najprv meranie (vetva `wi349-asset-rest-2b`, head `14916bc`):
//!
//! * `crates/node/src/modules/finance/rest_dashboard.rs` **nepočítal hodnotu
//!   majetkov**. Odpoveď dashboardu mala 12 kľúčov (účty, súčty mesiaca, top
//!   kategórie, recent, `budgets: null`) a žiadny z nich nesie majetok;
//!   `grep -rn "fin_asset" crates/node/src/modules/finance/rest_dashboard.rs`
//!   bol prázdny. Dashboard teda **nebol** miestom, kde sa net-worth počíta —
//!   a nesmie sa ním stať ticho (D-37).
//!
//!   **WI 407: rozhodnutie prišlo (riaditeľ #4830).** Dashboard ukáže imanie
//!   k dnešku (D-46), počítané **jediným** výpočtom `AssetBook::net_worth` z
//!   domény. Zámka preto **nie je vymazaná** — prešla z „nesmie mať výpočet“
//!   na „musí počítať tou istou doménou, inak existuje druhý výpočet“. To je
//!   jediná podoba, ktorá má zmysl po rozhodnutí: bez nej by dashboard mohol
//!   ukázať číslo, ktoré nikto nevypočítal doménou.
//! * Jediný súčet majetkovej hodnoty v repozitári bol doménový
//!   `finance_dom::AssetBook::net_worth` (`crates/finance/src/asset.rs`).
//!   Uzol ho **nikam nevolal** (`grep -rn "net_worth" crates/node/` → 0).
//!   **WI 407 to mení:** uzol ho volá z dashboardu (`rest_dashboard.rs`) a
//!   nikde inde — `grep -rn "net_worth" crates/node/src/` dá práve jedno
//!   miesto, a to je ten bod, ktorý drží D-37.
//! * Čítacia cesta nad `fin_asset` je `rest_assets::list_assets`
//!   (`rest_assets.rs:208`) a tá **už filtruje** `trashed_at IS NULL` a
//!   `closed_at` **nefiltruje** — teda správa sa presne podľa #4581.
//!
//! Karta: *„zisti, či súčasný dotaz filtruje `trashed_at IS NULL`. Ak áno,
//! len to pripni testom.“* Filtruje. Časť 1 to pinula na **počte riadkov**
//! (`wi349_rest_list_leni_zive_a_uzavrety_sa_zobrazuje`). To na hodnotu
//! nestačí: súčet peňazí je to, čo dashboard raz ukáže. Tento súbor preto
//! pinuje **peniaze**, a to všetkými štyrmi kombináciami dvoch stĺpcov vedľa
//! seba — bez štvrtej kombinácie zámka nepreukazuje nič.
//!
//! # Čo pinuje
//! 1. `wi349b_sucet_zivych_majetkov_vyluci_kos_uzavera_zostava` — súčet
//!    `value_minor` nad živou množinou: kôš (`trashed_at`) von, uzávera
//!    (`closed_at`) dnu. Restlový súčet sa rovná SQL súčtu nad tou istou
//!    predikátovou množinou (D-37: jedna živá množina, jedna hodnota) a
//!    **nerovná sa** súčtu, ktorý by ako filter koša použil `closed_at` —
//!    to je tá istá chyba, ktorú sme riešili u účtov.
//! 2. `wi407_dashboard_pocita_imanie_jedinym_vypoctom` — bývalá zábrana
//!    (`wi349b_dashboard_nema_ziadny_vypocet_majetkovej_hodnoty`) po
//!    rozhodnutí #4830. Kľúčová sada je **13 mien** (pôvodných 12 +
//!    `net_worth`), pôvodných 12 sa **nesmie zmeniť** (aditivita), a hodnota
//!    na drôte sa musí rovnať výpočtu, ktorý test urobí **sám doménou**
//!    (`assets::asset_book` + `net_worth`) — to je jediná zámka, ktorá bráni
//!    druhému výpočtu (D-37). K tomu `wi407_dashboard_horizont_dranicuje_datom…`
//!    pinuje, že hranica je dátum (`as_of > closed_on`, D-46), nie prítomnosť
//!    stĺpca, a `wi407_dashboard_as_of_zly_tvar_a_buducnost_daju_kod` drží
//!    kódové mená chýb (D-127).
//! 3. `wi349b_parity_uzol_vs_domena_kos_a_uzavera` — uzol (SQL, kôš ako
//!    `trashed_at`) proti doméne (`net_worth`, uzávera ako `closed_on`,
//!    **kôš nepozná**): pred hranicou uzávery sa oba súčty rovnajú, za ňou
//!    sa líšia o pravidlo D-46. Zámka drží, že sa nerozídu dve definície
//!    tej istej hodnoty bez vedomia.
//!
//! # Mutačný dôkaz (vykonaný, D-125.2)
//! V `rest_assets.rs:210` sme predikát `(?3 = 1 OR trashed_at IS NULL)`
//! zamienili za `(?3 = 1 OR closed_at IS NULL)` — teda „čo nie je uzavreté,
//! to je v koši“, presne tá chyba, ktorú #4581 zakazuje. Zmeraný červený
//! výstup (`cargo test -p node --test finance_wi349_asset_networth`):
//!
//! ```text
//! assertion `left == right` failed: uzavrety patrí do inventúry, vyhodený nie (#4581)
//!   left: ["Vyhodene auto", "Zivy podiel"]
//!  right: ["Uzavrety byt", "Zivy podiel"]
//! ```
//!
//! `count` pritom zostal `2` — **počet riadkov túto zámenu neodhalí**, odhalila
//! ju až štvorica stavov vedľa seba. Zčervenali aj zámky rezu 2A
//! (`finance_wi349_asset_rest` 5/2: `wi349_rest_list_leni_zive_a_uzavrety_sa_zobrazuje`
//! a `wi349_rest_detail_po_kosi_zije_ako_u_uctov`). Mutáciu sme vrátili;
//! produkčný `src/` tohto MR nie je dotknutý.
//!
//! **WI 407 (krok 1):** ten istý predikát odvtedy žije v
//! `assets::LIVE_ASSET_WHERE` a `rest_assets` si ho skladuje do vety —
//! mutačný dôkaz platí ďalej, mení sa len miesto, kde sa veta skladá.
//!
//! # Mutačný dôkaz WI 407 krok 2 (vykonaný, D-125.2)
//! Krok 2 menil zábranu, preto patrí dôkaz novým testom. Obe mutácie boli
//! urobené v `rest_dashboard.rs` a vrátené; červený výstup je skutočný
//! výstup `cargo test -p node --test finance_wi349_asset_networth`.
//!
//! 1. **Horizont na skrytej hodinke** — `book.net_worth(horizon)`
//!    prepísané na dnešok uzla. Zčervenejú
//!    `wi407_dashboard_horizont_dranicuje_datom…` (2/5 tests FAILED):
//!
//!    ```text
//!    assertion `left == right` failed: imanie k 2026-01-31
//!      left: String("10000000")
//!     right: String("18000000")
//!    ```
//!
//! 2. **Druhý výpočet hodnoty v SQL** — `total_minor` dosadené z
//!    `SELECT COALESCE(SUM(value_minor),0) … AND trashed_at IS NULL`, teda
//!    inventúrny súčet namiesto imania. Zčervenejú obe nové testy, a to tou
//!    D-37 zámka, nie číslom, ktoré si test vymyslel:
//!
//!    ```text
//!    assertion `left == right` failed: D-37: imanie na drôte sa nerovná
//!    doménovému výpočtu k 2026-06-01 — niekto počítal druhý raz (SQL?)
//!      left: [... "total_minor": String("18000000")]
//!     right: [... "total_minor": String("13000000")]
//!    ```

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use finance_dom::{
    AccountBook, AssetBook, AssetDraft, AssetId, AssetOp, AssetOpKind, AssetType, BookId,
    Currency, Money, OpEnvelope, RevaluationPolicy,
};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi349_asset_rest.rs`, bez `include_`) -----

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi349-nw-test-media")),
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
        Some(b) => builder
            .header("content-type", "application/json")
            .body(Body::from(b.to_string()))
            .unwrap(),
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
            Err(e) => {
                let text = String::from_utf8_lossy(&bytes).to_string();
                panic!("nie JSON pre {method} {path} (status {status}): {e} :: {text}");
            }
        }
    };
    (status, json)
}

async fn book(app: &axum::Router, shared: &SharedStore, name: &str) -> (String, String) {
    let seed = seed_for(&format!("book-{name}"));
    let (_owner_id, token) = make_session(shared, &format!("owner-{name}"), &[&seed]);
    let (status, resp) = call(
        app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        Some(json!({"name": name, "template": "empty"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha {name}: {resp}");
    (
        resp["book"]["book_id"].as_str().unwrap().to_string(),
        token,
    )
}

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, p, |r| r.get(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
}

/// `POST …/assets` → `asset_id`. Všetky majetky tohto súboru sú **EUR**,
/// aby sa sčítali v jednej mene (D-68: minor units, nikdy súčet naprieč
/// menami).
async fn create_asset(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    name: &str,
    value_minor: i64,
) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/assets"),
        Some(token),
        Some(json!({
            "name": name,
            "asset_type": "other",
            "currency": "EUR",
            "value_minor": value_minor,
            "opened_on": "2024-01-01",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create {name}: {resp}");
    resp["asset_id"].as_str().unwrap().to_string()
}

/// Uzávera (`status: closed` + `closed_at`). Dátum nesie **operácia**, nie
/// hodiny uzla (D-35).
async fn close_asset(app: &axum::Router, token: &str, book_id: &str, id: &str, on: &str) {
    let (status, resp) = call(
        app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/assets/{id}"),
        Some(token),
        Some(json!({"status": "closed", "closed_at": on})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "uzavera {id}: {resp}");
}

/// Kôš (`DELETE`, operácia `asset_trash`, `trashed_at` z `?on=`).
async fn trash_asset(app: &axum::Router, token: &str, book_id: &str, id: &str, on: &str) {
    let (status, resp) = call(
        app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/assets/{id}?on={on}"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "kos {id}: {resp}");
}

async fn list(app: &axum::Router, token: &str, book_id: &str, query: &str) -> Value {
    let (status, resp) = call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/assets{query}"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "list{query}: {resp}");
    resp
}

/// Súčet `value_minor` nad položkami REST zoznamu. Peniaze sú na drôte
/// **reťazec** (D-68), takže sčítavame parsované minor units — nie JSON
/// číslo, lebo to by na drôte nebolo.
fn sum_items(list: &Value) -> i64 {
    list["items"]
        .as_array()
        .expect("items pole")
        .iter()
        .map(|it| {
            it["value_minor"]
                .as_str()
                .unwrap_or_else(|| panic!("value_minor ako retazec: {it}"))
                .parse::<i64>()
                .expect("minor units ako cele cislo")
        })
        .sum()
}

fn names(list: &Value) -> Vec<String> {
    let mut v: Vec<String> = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|it| it["name"].as_str().unwrap_or_default().to_string())
        .collect();
    v.sort();
    v
}

// =============================================================================
// 1) peniaze: kôš von, uzávera dnu — všetky štyri kombinácie vedľa seba
// =============================================================================

/// **Súčet živých majetkov: `trashed_at` von, `closed_at` dnu (#4581).**
///
/// Štyri majetky, štyri kombinácie dvoch stĺpcov — **vedľa seba v jednom
/// teste**, lebo dva stĺpce v dvoch testoch nedokážu, že sa nezamieňajú:
///
/// | majetok              | `trashed_at` | `closed_at`  | do súčtu? |
/// |----------------------|--------------|--------------|-----------|
/// | `Zivy podiel`        | NULL         | NULL         | **áno**   |
/// | `Uzavrety byt`       | NULL         | 2026-01-31   | **áno**   |
/// | `Vyhodene auto`      | 2026-02-01   | NULL         | nie       |
/// | `Uzavrety v kosi`    | 2026-02-01   | 2026-01-31   | nie       |
///
/// Súčet živých je `10 000 000 + 5 000 000 = 15 000 000`. Kôš nesmie svietiť
/// ani v zozname, ani v sume; uzavretý áno. Štvrtý riadok je poistka proti
/// zámene: keby filter bol `closed_at IS NULL`, súčet by bol
/// `17 000 000` (mimo!) a zoznam by ukázal vyhodené auto a skryl uzavretý byt
/// — presne tá chyba, ktorú #4581 zakazuje.
#[tokio::test]
async fn wi349b_sucet_zivych_majetkov_vyluci_kos_uzavera_zostava() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi349b-sum").await;

    let zivy = create_asset(&app, &token, &book_id, "Zivy podiel", 10_000_000).await;
    let uzavrety = create_asset(&app, &token, &book_id, "Uzavrety byt", 5_000_000).await;
    let vyhodeny = create_asset(&app, &token, &book_id, "Vyhodene auto", 7_000_000).await;
    let oboje = create_asset(&app, &token, &book_id, "Uzavrety v kosi", 9_000_000).await;

    close_asset(&app, &token, &book_id, &uzavrety, "2026-01-31").await;
    close_asset(&app, &token, &book_id, &oboje, "2026-01-31").await;
    trash_asset(&app, &token, &book_id, &vyhodeny, "2026-02-01").await;
    trash_asset(&app, &token, &book_id, &oboje, "2026-02-01").await;

    // --- REST zoznam: živá množina =========================================
    let zivy_list = list(&app, &token, &book_id, "").await;
    assert_eq!(zivy_list["count"], json!(2), "kôš nesmie svietiť v zozname: {zivy_list}");
    assert_eq!(
        names(&zivy_list),
        vec!["Uzavrety byt".to_string(), "Zivy podiel".to_string()],
        "uzavrety patrí do inventúry, vyhodený nie (#4581)"
    );
    assert_eq!(
        sum_items(&zivy_list),
        15_000_000,
        "súčet živých majetkov: kôš von, uzávera dnu"
    );

    // --- kôš existuje, len je skrytý (D-09: mäkké zmazanie) ================
    let all = list(&app, &token, &book_id, "?include_trashed=1").await;
    assert_eq!(all["count"], json!(4), "include_trashed=1 vráti aj kôš: {all}");
    assert_eq!(
        sum_items(&all),
        31_000_000,
        "všetky štyri riadky vrátane koša"
    );

    // --- D-37: REST a SQL sedia na tej istej živej množine =================
    // Jedna definícia „živý majetok“, jeden súčet. Ak by sa REST predikát
    // (`rest_assets.rs:210`) rozišiel s predikátom, ktorý by raz použil
    // dashboard, dve čísla tej istej hodnoty by sa líšili bez vedomia.
    let sql_zivy: i64 = q_i64(
        &shared,
        "SELECT COALESCE(SUM(value_minor), 0) FROM fin_asset \
         WHERE book_id = ?1 AND trashed_at IS NULL",
        &[&book_id],
    );
    assert_eq!(
        sql_zivy,
        sum_items(&zivy_list),
        "D-37: SQL súčet nad `trashed_at IS NULL` sa rovná REST súčtu"
    );
    assert_eq!(sql_zivy, 15_000_000, "hodnota živých majetkov");

    // --- tá istá veta s `closed_at` ako filterom koša = INÁ hodnota ========
    // Nie je to len iný pohľad: je to **iné číslo**. Kto by zámienil stĺpce,
    // ukáže 17 000 000 a v zozname ukáže vyhodené auto. Zámka to meria, nie
    // komentár.
    let sql_zle: i64 = q_i64(
        &shared,
        "SELECT COALESCE(SUM(value_minor), 0) FROM fin_asset \
         WHERE book_id = ?1 AND closed_at IS NULL",
        &[&book_id],
    );
    assert_eq!(sql_zle, 17_000_000, "filter `closed_at IS NULL` je iná hodnota");
    assert_ne!(
        sql_zle, sql_zivy,
        "`closed_at` NIE je filter koša (#4581): obe vety musia dať rôzne číslo"
    );

    // --- štyri kombinácie vedľa seba v tabuli ==============================
    let stavy = [
        ("trashed_at IS NULL AND closed_at IS NULL", 1_i64),
        ("trashed_at IS NULL AND closed_at IS NOT NULL", 1),
        ("trashed_at IS NOT NULL AND closed_at IS NULL", 1),
        ("trashed_at IS NOT NULL AND closed_at IS NOT NULL", 1),
    ];
    for (predikat, ocakavane) in stavy {
        let p = format!("book_id = ?1 AND {predikat}");
        let n = q_i64(
            &shared,
            &format!("SELECT COUNT(*) FROM fin_asset WHERE {p}"),
            &[&book_id],
        );
        assert_eq!(n, ocakavane, "kombinácia `{predikat}`: {n} riadkov");
    }

    // --- kôš nemeň uzáveru (stĺpce sú nezávislé) ===========================
    // Živý a otvorený majetok: oba stĺpce NULL — žiadny z nich nesmie byť
    // dosadený „pre istotu“, inak by sa dva stavy zamieňali už pri create.
    let (_s, zivy_detail) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/assets/{zivy}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(zivy_detail["closed_at"], Value::Null, "živý a otvorený: closed_at NULL");
    assert_eq!(zivy_detail["trashed_at"], Value::Null, "živý a otvorený: trashed_at NULL");

    let (status, detail) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/assets/{oboje}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "detail obojstranného: {detail}");
    assert_eq!(detail["closed_at"], json!("2026-01-31"), "uzávera zostala");
    assert_eq!(detail["trashed_at"], json!("2026-02-01"), "kôš pridaný vedľa");
    assert_eq!(detail["status"], json!("closed"), "stav sa košom nemení");

    // --- vyhodený majetok je stále v tabuli (D-09, nie hard delete) ========
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1",
            &[&book_id]
        ),
        4,
        "riadky sa mažú až purge, kôš nemazne"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1 AND trashed_at IS NULL",
            &[&book_id]
        ),
        2,
        "živé sú práve dva riadky"
    );
}

// =============================================================================
// 2) WI 407 (#4830): dashboard počíta imanie — zámka je, že počíta doménou
// =============================================================================

/// Dashboard s explicitným horizontom. Test **nikdy** nepoužije skutočný
/// dnešok uzla: `as_of` posiela vždy, inak bude o rok červený (D-35).
async fn dash(app: &axum::Router, token: &str, book_id: &str, as_of: &str) -> (StatusCode, Value) {
    call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/dashboard?month=2026-06&as_of={as_of}"),
        Some(token),
        None,
    )
    .await
}

/// Zoradená kľúčová sada odpovede dashboardu.
fn kluce(r: &Value) -> Vec<String> {
    let mut v: Vec<String> = r
        .as_object()
        .expect("dashboard je objekt")
        .keys()
        .cloned()
        .collect();
    v.sort();
    v
}

/// 12 kľúčov rezu 1 (WI 64) **+ aditívny `net_worth`** (WI 407, #4830).
const KLUCE_DASHBOARDU: [&str; 13] = [
    "accounts",
    "accounts_truncated",
    "book_id",
    "budgets",
    "budgets_note",
    "month",
    "net_worth",
    "range",
    "recent",
    "recent_truncated",
    "top_categories",
    "top_categories_truncated",
    "totals",
];

/// Pôvodných 12 — aditivita sa meria na nich: ich hodnoty sa nesmú meniť.
const KLUCE_REZ1: [&str; 12] = [
    "accounts",
    "accounts_truncated",
    "book_id",
    "budgets",
    "budgets_note",
    "month",
    "range",
    "recent",
    "recent_truncated",
    "top_categories",
    "top_categories_truncated",
    "totals",
];

fn d(s: &str) -> finance_dom::Date {
    finance_dom::Date::from_iso(s).unwrap()
}

/// **D-37: doménový výpočet, ktorý urobí TEST sám** — nie ten, čo urobí uzol.
/// `assets::asset_book` je `pub` práve preto, aby integračný test vedel
/// porovnať drôt s doménou: to je **jediná** zámka, ktorá bráni druhému
/// výpočtu (bez nej by test len opakoval čísla, ktoré uzol sám vyhlásil).
fn domena_imania(
    shared: &SharedStore,
    book_id: &str,
    as_of: &str,
) -> (finance_dom::NetWorth, usize) {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let kniha = node::modules::finance::assets::asset_book(s.read_conn(), book_id)
        .expect("loader: asset_book zlyhal");
    (kniha.net_worth(d(as_of)), kniha.asset_count())
}

/// Porovnanie drôtu s doménou **polo za polom**, vrátane `floored` /
/// `overflowed` — uzol nesmie ticho zahodiť to, čo doména priznáva.
fn assert_rovnake_sucty(rest: &Value, nw: &finance_dom::NetWorth, as_of: &str) {
    let drut = rest["net_worth"]["totals"]
        .as_array()
        .expect("totals je pole");
    let domena: Vec<Value> = nw
        .totals_by_currency
        .iter()
        .map(|(c, m)| {
            json!({
                "currency": c.code,
                "currency_scale": c.scale,
                "total_minor": m.amount_minor.to_string(),
            })
        })
        .collect();
    assert_eq!(
        drut, &domena,
        "D-37: imanie na drôte sa nerovná doménovému výpočtu k {as_of} — \
         niekto počítal druhý raz (SQL?): {rest}"
    );
    assert_eq!(
        rest["net_worth"]["floored"],
        json!(nw.floored),
        "`floored` sa nesmie zahodiť: {rest}"
    );
    assert_eq!(
        rest["net_worth"]["overflowed"],
        json!(nw.overflowed),
        "`overflowed` sa nesmie zahodiť: {rest}"
    );
}

/// Súčet EUR v doménovom `NetWorth` (tieto testy počítajú v jednej mene).
fn sucty_eur(nw: &finance_dom::NetWorth) -> i64 {
    nw.totals_by_currency
        .iter()
        .map(|(c, m)| {
            assert_eq!(c.code, "EUR", "testuje sa jednu menu: {c}");
            m.amount_minor
        })
        .sum()
}

/// **Dashboard počíta imanie jediným výpočtom — a zámka je tá istá doména.**
///
/// Bývalé znenie tohto testu bolo `wi349b_dashboard_nema_ziadny_vypocet_
/// majetkovej_hodnoty` a tvrdilo **opak**: 12 mien, žiadny majetok, odpoveď
/// sa nesmie hnúť. To bola poistka, ktorá mala schváliť rozhodnutie —
/// rozhodnutie prišlo (**riaditeľ #4830**), takže sa mení, ale **nemäkne**:
///
/// * kľúčová sada je **13 mien** (12 z rezu 1 + `net_worth`), vypísaných menom;
/// * pôvodných 12 sa **nesmie zmeniť**, keď inventúra pribudne / uzavrie sa /
///   vyhodí — aditivita: nová hodnota sa pridáva, stará sa neprepisuje;
/// * **D-37 zámka:** `net_worth` na drôte sa rovná výpočtu, ktorý urobí **test
///   sám doménou** (`assets::asset_book` + `net_worth(Date)`);
/// * sumy sú **reťazce** minor units (D-35), nie JSON čísla;
/// * `floored` / `overflowed` sa prenášajú, doména nimi priznáva, že súčet
///   nie je celý.
///
/// Štyri kombinácie vedľa seba, horizont `as_of = 2026-06-01`:
///
/// | majetok                 | `trashed_at` | `closed_at`  | do imania?     |
/// |-------------------------|--------------|--------------|----------------|
/// | `Zivy podiel`           | NULL         | NULL         | **áno**, 10 M  |
/// | `Uzavrety v minulosti`  | NULL         | 2026-01-31   | **nie** (D-46) |
/// | `Uzavrety v buducnosti` | NULL         | 2026-09-30   | **áno**, 3 M   |
/// | `Vyhodeny podiel`       | 2026-02-01   | NULL         | **nie** (#4581)|
///
/// Súčet je `13 000 000`, `assets_count` je `3` (kôš v knihe nie je vôbec,
/// uzavretý v nej **je** — len do súčtu nepatrí).
#[tokio::test]
async fn wi407_dashboard_pocita_imanie_jedinym_vypoctom() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi407-dash").await;

    // --- 1) kľúčová sada: 13 mien aj na prázdnej knihe ======================
    let (s, pred) = dash(&app, &token, &book_id, "2026-06-01").await;
    assert_eq!(s, StatusCode::OK, "dashboard: {pred}");
    assert_eq!(
        kluce(&pred),
        KLUCE_DASHBOARDU.to_vec(),
        "kľúčová sada dashboardu (WI 64 rez 1 + WI 407)"
    );
    assert_eq!(
        pred["net_worth"]["as_of"],
        json!("2026-06-01"),
        "horizont je v odpovedi povinný — bez neho nevie klient, kedy imanie platí"
    );
    assert_eq!(pred["net_worth"]["totals"], json!([]), "prázdna kniha → žiadne súčty");
    assert_eq!(pred["net_worth"]["assets_count"], json!(0), "prázdna kniha → žiadne majetky");

    // --- 2) štyri kombinácie vedľa seba ====================================
    let _zivy = create_asset(&app, &token, &book_id, "Zivy podiel", 10_000_000).await;
    let uzavrety_minulost =
        create_asset(&app, &token, &book_id, "Uzavrety v minulosti", 5_000_000).await;
    let uzavrety_buducnost =
        create_asset(&app, &token, &book_id, "Uzavrety v buducnosti", 3_000_000).await;
    let vyhodeny = create_asset(&app, &token, &book_id, "Vyhodeny podiel", 7_000_000).await;

    close_asset(&app, &token, &book_id, &uzavrety_minulost, "2026-01-31").await;
    close_asset(&app, &token, &book_id, &uzavrety_buducnost, "2026-09-30").await;
    trash_asset(&app, &token, &book_id, &vyhodeny, "2026-02-01").await;

    let (s, po) = dash(&app, &token, &book_id, "2026-06-01").await;
    assert_eq!(s, StatusCode::OK, "dashboard po mutáciách: {po}");

    // --- 3) aditivita: 12 kľúčov rezu 1 sa nehýbu, 13. je nový =============
    assert_eq!(
        kluce(&po),
        KLUCE_DASHBOARDU.to_vec(),
        "sada zostáva presne 13 mien: {po}"
    );
    for k in KLUCE_REZ1 {
        assert_eq!(
            po[k], pred[k],
            "aditivita (WI 407): kľúč `{k}` z rezu 1 sa nesmie meniť so stavom inventúry"
        );
    }
    assert_ne!(
        po["net_worth"], pred["net_worth"],
        "imanie sa so stavom inventúry MENÍ — práve to rozhodol #4830"
    );

    // --- 4) D-37 zámka: drôt = výpočet, ktorý urobil TEST ===================
    let (nw, pocet) = domena_imania(&shared, &book_id, "2026-06-01");
    assert_rovnake_sucty(&po, &nw, "2026-06-01");
    assert_eq!(
        po["net_worth"]["assets_count"],
        json!(pocet),
        "`assets_count` je veľkosť živej množiny, ktorú priniesol loader"
    );
    assert_eq!(pocet, 3, "kôš v knihe nie je (#4581), uzavretý v nej je");

    // --- 5) štyri kombinácie v číslach, nie len v rovnici ==================
    let totals = po["net_worth"]["totals"].as_array().unwrap();
    assert_eq!(totals.len(), 1, "jedna mena, jedna skupina: {po}");
    assert_eq!(totals[0]["currency"], json!("EUR"), "mena je menovitý kód");
    assert_eq!(
        totals[0]["currency_scale"],
        json!(2),
        "mierka má v celej odpovedi dashboardu jedno meno `currency_scale` \
         (accounts/totals/recent aj net_worth) — dve mená by FE bot zdedil \
         ako dve veličiny: {totals:?}"
    );
    assert!(
        totals[0].get("scale").is_none(),
        "staré meno `scale` sa nesmie objaviť popri `currency_scale`: {totals:?}"
    );
    assert!(
        totals[0]["total_minor"].is_string(),
        "D-35: minor units sú reťazec, nie JSON číslo: {totals:?}"
    );
    assert_eq!(totals[0]["total_minor"], json!("13000000"), "živý 10M + uzavretý_v_buducnosti 3M");
    assert_eq!(po["net_worth"]["floored"], json!(0), "počítadlá sa prenášajú: {po}");
    assert_eq!(po["net_worth"]["overflowed"], json!(0), "počítadlá sa prenášajú: {po}");

    // Každá zo štyroch kombinácií má vlastnú chybovú hodnotu — keby sa
    // pravidlo nepoužilo, číslo sa zmení a test to pomenuje.
    assert_eq!(sucty_eur(&nw), 13_000_000, "živý + uzavretý v budúcnosti");
    assert_ne!(
        sucty_eur(&nw),
        10_000_000,
        "uzavretý v budúcnosti (3M) do imania PATRÍ: D-46 hraničí dátumom, \
         nie prítomnosťou stĺpca `closed_at` (#4830)"
    );
    assert_ne!(
        sucty_eur(&nw),
        18_000_000,
        "uzavretý v minulosti (5M) do imania nepatrí (D-46)"
    );
    assert_ne!(
        sucty_eur(&nw),
        20_000_000,
        "vyhodený (7M) nie je v imaní ani v knihe (#4581)"
    );
    assert_ne!(sucty_eur(&nw), 25_000_000, "sčítať všetko bez predikátu je chyba");

    // --- 6) inventúrny zoznam ostáva iná otázka (#4581) ====================
    let inventura = list(&app, &token, &book_id, "").await;
    assert_eq!(inventura["count"], json!(3), "inventúra počíta aj uzavretých: {inventura}");
    assert_eq!(
        sum_items(&inventura),
        18_000_000,
        "inventúra (18M) ≠ imanie k 2026-06-01 (13M) — dve rôzne otázky"
    );
}

/// **Hranica je dátum, nie prítomnosť stĺpca — a je to dôsledok #4830 + D-46,
/// nie vymyslená voľba autora testu.**
///
/// Karta WI 407 píše „imanie k dnešku = `closed_at IS NULL AND trashed_at IS
/// NULL`“. Rozhodnutie #4830 ale viaže hodnotu na **jediný** doménový výpočet
/// a ten (D-46) filtruje uzáveru hranicou `as_of > closed_on`. Rozdiel má
/// jediná situácia: majetok uzavretý **v budúcnosti oproti horizontu**. Tento
/// test menuje práve tú a tvrdí o nej **áno** — lebo doména počíta dátumom a
/// dashboard ju nesmie prepisovať SQL (D-37). D-46 nezávisle pinuje
/// `wi349b_parity_uzol_vs_domena_kos_a_uzavera`.
///
/// Tri horizonty tej istej knihy, žiadny nie je dnešok uzla:
///
/// | `as_of`      | živý 10M | uzavretý 2026-01-31 (5M) | uzavretý 2026-09-30 (3M) | súčet |
/// |--------------|----------|----------------------------|--------------------------|-------|
/// | `2026-01-31` | áno      | **áno** — hranica `>` je ostrá | áno                  | 18 M  |
/// | `2026-06-01` | áno      | nie                        | **áno** — ešte uzavretý nie je | 13 M |
/// | `2026-12-01` | áno      | nie                        | nie                      | 10 M |
#[tokio::test]
async fn wi407_dashboard_horizont_dranicuje_datom_ne_pritomnostou_stlpca() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi407-hranica").await;
    create_asset(&app, &token, &book_id, "Zivy podiel", 10_000_000).await;
    let a = create_asset(&app, &token, &book_id, "Uzavrety v minulosti", 5_000_000).await;
    let b = create_asset(&app, &token, &book_id, "Uzavrety v buducnosti", 3_000_000).await;
    close_asset(&app, &token, &book_id, &a, "2026-01-31").await;
    close_asset(&app, &token, &book_id, &b, "2026-09-30").await;

    for (as_of, ocakavane) in [
        ("2026-01-31", "18000000"),
        ("2026-06-01", "13000000"),
        ("2026-12-01", "10000000"),
    ] {
        let (s, r) = dash(&app, &token, &book_id, as_of).await;
        assert_eq!(s, StatusCode::OK, "dashboard {as_of}: {r}");
        assert_eq!(r["net_worth"]["as_of"], json!(as_of), "horizont sa vracia v odpovedi");
        let t = r["net_worth"]["totals"].as_array().unwrap();
        assert_eq!(t.len(), 1, "jedna mena, jedna skupina: {r}");
        assert!(t[0]["total_minor"].is_string(), "D-35: reťazec, nie číslo: {t:?}");
        assert_eq!(t[0]["total_minor"], json!(ocakavane), "imanie k {as_of}");
        // Zámka platí pri každom horizonte, nie len pri jednom.
        let (nw, _) = domena_imania(&shared, &book_id, as_of);
        assert_rovnake_sucty(&r, &nw, as_of);
    }
}

/// **Kódové mená chýb horizontu sú pre klienta, nie pre človeka (D-127).**
/// Uzol nesmie ticho prijať zlý tvar ani si vybrať budúcnosť sám.
#[tokio::test]
async fn wi407_dashboard_as_of_zly_tvar_a_buducnost_daju_kod() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi407-asof").await;

    // zlý tvar (nepolstrované) → `dashboard_as_of_invalid`
    let (s, r) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/dashboard?month=2026-06&as_of=2026-6-1"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "zlý tvar: {r}");
    assert_eq!(r["code"].as_str(), Some("dashboard_as_of_invalid"), "{r}");

    // kalendárne neplatný deň je tiež zlý tvar, nie budúcnosť
    let (s, r) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/dashboard?month=2026-06&as_of=2026-02-30"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "2026-02-30: {r}");
    assert_eq!(r["code"].as_str(), Some("dashboard_as_of_invalid"), "{r}");

    // budúcnosť → `dashboard_as_of_future` (uzol netvrdí imanie k dátumu,
    // ktorý ešte nenastal)
    let (s, r) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/dashboard?month=2026-06&as_of=2999-01-01"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "budúcnosť: {r}");
    assert_eq!(r["code"].as_str(), Some("dashboard_as_of_future"), "{r}");

    // bez `as_of` uzol použije svoj dnešok a horizont **vráti** — klient musí
    // poznať pohľad. Test tu netvrdí číslo: prázdna kniha je deterministická.
    let (s, r) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/dashboard?month=2026-06"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "default horizont: {r}");
    let default_as_of = r["net_worth"]["as_of"].as_str().unwrap_or_default();
    assert!(
        finance_dom::Date::from_iso(default_as_of).is_ok(),
        "bez `as_of` vráti uzol platný horizont: {r}"
    );
    assert_eq!(r["net_worth"]["totals"], json!([]), "prázdna kniha → žiadne súčty");
}

// =============================================================================
// 3) D-37: uzol (SQL + kôš) vs. doména (net_worth + uzávera, kôš nepozná)
// =============================================================================

/// **Parita uzol ↔ doména nad tou istou hodnotou.** Uzol má kôš
/// (`trashed_at`) a uzáveru (`closed_at`) ako dva stĺpce; doména má uzáveru
/// (`closed_on`) a **kôš nepozná vôbec** — jej jediná „zmiznutá“ operácia je
/// `Delete`, ktorá majetok z knihy **vyberie** (hard delete). Preto je
/// `trashed_at IS NULL` na uzlovej strane to, čo drží hodnotu správne:
/// doména sa na to spoľhnúť nemôže.
///
/// Dva pohľady, dve čísla, oboje rozhodnuté:
/// * `as_of` **pred** uzáverou → uzol `15 000 000` = doména `15 000 000`
///   (zhoda: kôš ani uzávera ešte nehrajú rolu);
/// * `as_of` **za** uzáverou → doména `10 000 000` (D-46: uzavretý majetok
///   sa do aktuálneho imania nezapočítava), uzol `15 000 000` (inventúra
///   #4581: uzavretý majetok sa zobrazuje). Rozdiel je **D-46**, nie chyba.
#[tokio::test]
async fn wi349b_parity_uzol_vs_domena_kos_a_uzavera() {
    // --- uzol: dva majetky, jeden uzavretý =================================
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi349b-parita").await;
    create_asset(&app, &token, &book_id, "Zivy podiel", 10_000_000).await;
    let uzavrety = create_asset(&app, &token, &book_id, "Uzavrety byt", 5_000_000).await;
    close_asset(&app, &token, &book_id, &uzavrety, "2026-01-31").await;

    let uzol_zivy: i64 = q_i64(
        &shared,
        "SELECT COALESCE(SUM(value_minor), 0) FROM fin_asset \
         WHERE book_id = ?1 AND trashed_at IS NULL",
        &[&book_id],
    );
    assert_eq!(uzol_zivy, 15_000_000, "uzol: inventúra vrátane uzavretého");

    // --- doména: tá istá kniha, tá istá operácia uzávery ===================
    let bk = BookId(1);
    let eur = Currency::iso("EUR").unwrap();
    let d = |s: &str| finance_dom::Date::from_iso(s).unwrap();
    let accounts = AccountBook::new(bk, eur.clone());

    let draft = |id: u64, name: &str, value: i64| AssetDraft {
        id: AssetId(id),
        name: name.to_string(),
        asset_type: AssetType::Other,
        currency: eur.clone(),
        value: Money::new(value, eur.clone()),
        opened: d("2024-01-01"),
        account: None,
        policy: RevaluationPolicy::none(),
        notes: String::new(),
    };
    let aop = |op_id: u64, at: &str, kind: AssetOpKind| {
        AssetOp::new(OpEnvelope::new(op_id, d(at), bk), kind)
    };

    let kniha = AssetBook::new(bk)
        .apply(
            &aop(
                1,
                "2024-01-01",
                AssetOpKind::CreateAsset {
                    draft: draft(1, "Zivy podiel", 10_000_000),
                },
            ),
            &accounts,
        )
        .expect("create 1")
        .apply(
            &aop(
                2,
                "2024-01-01",
                AssetOpKind::CreateAsset {
                    draft: draft(2, "Uzavrety byt", 5_000_000),
                },
            ),
            &accounts,
        )
        .expect("create 2")
        .apply(
            &aop(
                3,
                "2026-01-31",
                AssetOpKind::Close {
                    asset: AssetId(2),
                    on: d("2026-01-31"),
                },
            ),
            &accounts,
        )
        .expect("uzavera");

    let sucty = |nw: &finance_dom::NetWorth| -> i64 {
        nw.totals_by_currency
            .iter()
            .map(|(c, m)| {
                assert_eq!(c.code, "EUR", "sčítavame len jednu menu");
                m.amount_minor
            })
            .sum()
    };

    // 1) pred hranicou uzávery: uzol a doména dávajú TO ISTÉ číslo
    let pred = kniha.net_worth(d("2025-06-01"));
    assert_eq!(
        sucty(&pred),
        uzol_zivy,
        "D-37: uzol (SQL, `trashed_at IS NULL`) a doména (`net_worth`) sa \
         pred uzáverou musia rovnať — inak existujú dve čísla tej istej hodnoty"
    );
    assert_eq!(sucty(&pred), 15_000_000);

    // 2) za hranicou: doména kráti o D-46, uzol nie (inventúra #4581)
    let po = kniha.net_worth(d("2026-06-01"));
    assert_eq!(
        sucty(&po),
        10_000_000,
        "D-46: uzavretý majetok sa do aktuálneho imania nezapočítava"
    );
    assert_ne!(
        sucty(&po),
        uzol_zivy,
        "inventúra (#4581) a aktuálne imanie (D-46) sú dve rôzne otázky — \
         rovnaké číslo by znamenalo, že jedna z pravidiel sa nepoužilo"
    );

    // 3) doména nepozná kôš: jej jediná „zmiznutá“ je hard delete
    let po_vymazani = kniha
        .apply(
            &aop(4, "2026-06-02", AssetOpKind::Delete { asset: AssetId(1) }),
            &accounts,
        )
        .expect("doména smie vymazať majetok bez histórie");
    assert_eq!(
        sucty(&po_vymazani.net_worth(d("2025-06-01"))),
        5_000_000,
        "doména nema kos — `Delete` vyberie riadok z knihy; uzol ho len \
         označí `trashed_at`, preto musí filter niesť uzol"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_asset WHERE book_id = ?1",
            &[&book_id]
        ),
        2,
        "uzol nikde nemaže (D-09): oba riadky sú v tabuli"
    );
}
