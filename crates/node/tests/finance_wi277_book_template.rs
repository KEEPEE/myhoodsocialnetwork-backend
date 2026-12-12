#![cfg(feature = "module-finance")]
//! **WI 277 (F20-T, doc 1127 §6):** šablóna knihy „Firma“ — seed kategórií a
//! predvolený projekt, vyjadrené **sledom existujúcich operácií**.
//!
//! Karta: koreň `Dohadné účty`, deti `DPH základne` a `DPH sadzby`, projekt
//! `Firma` (`kind = 'project'`). **Žiadna migrácia, žiadny bump
//! `FIN_SCHEMA_VERSION` ani `FIN_PROJECTION_VERSION`, žiadna nová položka v
//! `OP_TYPES`** — to je záväzok karty a prvý test ho stráže.
//!
//! Čo tento súbor dokazuje:
//! - **žiadna nová migrácia a žiadny bump:** konštantné stráže spodnou
//!   hranicou (presný pin by sa lámal pri každom cudzom merge — poučenie N1
//!   z `finance_wi274_reminders.rs` a `finance_wi264_expense_domain.rs`),
//!   rebrík migrácií súvislý `1..=FIN_SCHEMA_VERSION`, deklarácia
//!   `OP_TYPES: [&str; N]` sa rovná počtu položiek v bloku, a zdrojová stráž
//!   `book_template.rs`: žiadna `const MIGRATION_V`, žiadne `CREATE TABLE`
//!   mimo `//!` riadkov, žiadny `rusqlite` a žiadne `INSERT INTO` (modul je
//!   čisté dáta — sľub v hlavičke, nie poznámka);
//! - **strom sedí:** koreň s `parent_id IS NULL` a `depth = 1`, deti s
//!   `parent_id` = id koreňa a `depth = 2`, `path` skladané podľa
//!   `categories::child_path`; hĺbku strážila **brána** (`category_depth_exceeded`),
//!   nie číslo v tomto teste — `MAX_DEPTH` je súkromná konštanta
//!   `categories.rs` a duplikovať ju tu by bolo druhé pravidlo;
//! - **idempotencia je v id:** dve derivácie dajú bajtovo identické id;
//!   druhý priechod sledom cez produkčnú bránu je odmietnutý menovito
//!   (`category_exists`, `project_exists`) a v projekcii je **stále práve
//!   jeden** riadok na id. Duplicitné **mená** kategórií sú legálne
//!   (rozhodnutie #1788), preto asertcia nesmie byť na mene;
//! - **poradie:** rodič pred dieťaťom — a obrátené poradie zlyhá hlasne
//!   (`category_not_found`), čo je dôkaz, že poradie nie je kozmetika;
//! - každý op typ sledu je položkou **skutočného** poľa `OP_TYPES`
//!   (parse zdroja, nie hardcodovaný zoznam).
//!
//! Prečo `parse_op_in` → `gate_op` → `apply_op` a nie REST: REST
//! `create_category` si generuje `category_id` sám (`rest_categories.rs:147`,
//! `NewCategory` ho neprijíma), takže by cez neho deterministické id
//! nešlo odovzdať. Karta preto píše tú istú trojicu, ktorou volá WS
//! `fin.op` — produkčná doménová cesta (precedent `finance_f18d_splits.rs`:
//! „`pre_append_check` → `gate_op` → brána“).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::modules::{Module, ModuleLimits};
use myhsn_core::record::{to_hex, RecordHash};
use node::api::SharedStore;
use node::modules::finance::{self, book_template, ParseMode};
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi276_payment_link.rs` / `finance_wi278`) ---

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().expect("otvorenie Store")))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi277-test-media")),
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

/// Deterministické semeno z názvu — inak si dva účty založia ten istý
/// device kľúč a `attest_device_key` spadne na `DeviceKeyTaken`.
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
    let mut s = shared.lock().expect("zámok Store");
    let acc = s
        .create_account(username, DUMMY_PHC, now())
        .expect("vytvorenie účtu");
    for (i, seed) in seeds.iter().enumerate() {
        s.attest_device_key(
            &acc.id,
            &DevicePublicKey::from_seed(seed),
            &format!("zariadenie-{i}"),
            now(),
        )
        .expect("attestácia kľúča");
    }
    let token = node::auth::new_session_token();
    s.put_session(
        &node::auth::hash_session_token(&token),
        &acc.id,
        now(),
        3600,
    )
    .expect("session token");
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
            builder.body(Body::from(b.to_string())).expect("telo dopytu")
        }
        None => builder.body(Body::empty()).expect("prázdne telo"),
    };
    let resp = app.clone().oneshot(req).await.expect("oneshot");
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .expect("telo odpovede");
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

/// `(book_id, token, owner_hex)` — Vlastník knihy. `template: "empty"`,
/// aby kniha **nemala** žiadne kategórie z `book_create`: test potom
/// počítá iba riadky, ktoré spôsobil sled šablóny.
async fn book(app: &axum::Router, shared: &SharedStore, name: &str) -> (String, String, String) {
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
        resp["book"]["book_id"]
            .as_str()
            .expect("book_id v odpovedi")
            .to_string(),
        token,
        to_hex(&owner_id),
    )
}

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().expect("zámok Store");
    s.read_conn()
        .query_row(sql, p, |r| r.get(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
}

fn q_opt_string(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> Option<String> {
    let s = shared.lock().expect("zámok Store");
    s.read_conn()
        .query_row(sql, p, |r| r.get::<_, Option<String>>(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
}

// --- write-cesta: parse_op_in → gate_op → apply_op -------------------------

/// Deterministické `op_id` (UUID v4 tvar, lowercase). `parse_op_in` vyžaduje
/// UUID; obálka **nie je** predmetom karty — čas a autor sú údaje operácie,
/// nie údaje šablóny (D-35), preto si ich skladá volajúci.
fn op_id(n: u64) -> String {
    let h = (n ^ 0x5def_567b_d4a9_d4ed).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let g1 = ((h >> 40) & 0xffff_ffff) as u32;
    let g2 = ((h >> 24) & 0x0fff) as u32;
    let g3 = ((h >> 12) & 0x0fff) as u32;
    let g4 = (h & 0xffff) as u32;
    let g5 = h.wrapping_mul(0xbf58_476d_1ce4_e5b9) & 0x0000_ffff_ffff_ffff;
    format!("{g1:08x}-4{g2:03x}-8{g3:03x}-{g4:04x}-{g5:012x}")
}

/// Jeden krok šablóny **produkčnou doménovou cestou**: `parse_op_in(Live)` →
/// `gate_op` → `apply_op`. `Err` je plné znenie odmietnutia — volajúci
/// asertuje jeho menovitú hlavičku, nič sa nehlta.
fn apply_step(
    shared: &SharedStore,
    book_id: &str,
    author_hex: &str,
    step: &book_template::TemplateOp,
    n: u64,
) -> Result<(), String> {
    let envelope = json!({
        "op_id": op_id(n),
        "type": step.op_type,
        "book_id": book_id,
        "ts": 1_700_000_000_i64 + n as i64,
        "by": author_hex,
        "data": step.data,
    });
    let s = shared.lock().expect("zámok Store");
    // `book_known` počítá volajúci tak, ako ho počítajú WS aj REST — nie
    // hardcodované `true`, inak by test nechal bránu bez jediného dôvodu.
    let book_known = s
        .read_conn()
        .query_row(
            "SELECT COUNT(*) FROM fin_book WHERE book_id = ?1",
            [book_id],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or_else(|e| panic!("fin_book: {e}"))
        > 0;
    let parsed = finance::parse_op_in(&envelope.to_string(), ParseMode::Live)
        .map_err(|e| e.reason)?;
    let limits = ModuleLimits::default();
    finance::gate_op(s.read_conn(), &parsed, author_hex, book_known, &limits)
        .map_err(|e| e.reason)?;
    finance::apply_op(s.read_conn(), &parsed, &RecordHash([n as u8; 32])).map_err(|e| e.to_string())
}

/// Skontroluje celý sled a **trvá na tom, že prešiel**.
fn replay(
    shared: &SharedStore,
    book_id: &str,
    author_hex: &str,
    steps: &[book_template::TemplateOp],
    base: u64,
) {
    for (i, step) in steps.iter().enumerate() {
        let n = base + i as u64;
        apply_step(shared, book_id, author_hex, step, n)
            .unwrap_or_else(|e| panic!("krok {i} ({}): {e}", step.op_type));
    }
}

/// Menovitý kód = hlavička správy pred prvou `:` (rovnaká abeceda ako
/// `REJECT_CODES` na REST ceste).
fn code_of(reason: &str) -> String {
    reason.split(':').next().expect("hlavička kódu").to_string()
}

// ==========================================================================
// 1) žiadna nová migrácia, žiadny bump, žiadny nový op typ
// ==========================================================================

/// **Záväzok karty:** šablóna je sled existujúcich operácií. Preto nesmie
/// rásť `FIN_SCHEMA_VERSION`, `FIN_PROJECTION_VERSION` ani dĺžka `OP_TYPES`,
/// rebrík migrácií musí ostať súvislý a `book_template.rs` nesmie obsahovať
/// migračnú konštantu ani vykonávateľný DDL.
///
/// **Prečo spodnou hranicou a nie presným pinom (N1, poučenie z `130!172` a
/// `130!180`):** tvrdenie tohto testu je „WI 277 nepridala migráciu, bump ani
/// op typ“, nie „rebríček má 20 a `OP_TYPES` má 47“. Presný pin sa láme pri
/// každom cudzom merge, ktorý rebríček navýši — a to nie je porušenie WI 277.
/// Namerané hodnoty **pred** zmenou: `FIN_SCHEMA_VERSION = 20`,
/// `FIN_PROJECTION_VERSION = 15`, `OP_TYPES = [&str; 47]` (na `61eeb5963`).
/// **Po** zmene: tie isté tri hodnoty — a stráž to drží, lebo hranice sú
/// presne tieto namerané hodnoty a rásť smie len cudzím rezy.
#[test]
fn wi277_ziadna_nova_migracia_a_ziadny_bump() {
    // Konštantné tvrdenie patrí do `const` bloku: vyhodnotí sa pri
    // kompilácii a nie je to test, ktorý nemože zlyhať.
    const _: () = assert!(
        finance::FIN_SCHEMA_VERSION >= 20,
        "FIN_SCHEMA_VERSION nesmie klesnúť pod 20 (V20 fin_payment_link, WI 276); \
         rásť môže — cudzie migrácie nie sú porušením WI 277, ktorá žiadnu nepridala"
    );
    const _: () = assert!(
        finance::FIN_PROJECTION_VERSION >= 15,
        "FIN_PROJECTION_VERSION nesmie klesnúť pod 15; rásť môže — WI 277 nemení \
         definíciu súčtu (do projekcie nič nepridáva, len opisuje existujúce operácie)"
    );

    // `OP_TYPES` je súkromná konštanta otca — dĺžku strážime zo zdroja
    // (precedent `finance_wi56_categories.rs`, `finance_wi274_reminders.rs`).
    let src = include_str!("../src/modules/finance.rs");
    let after = src
        .split("const OP_TYPES: [&str; ")
        .nth(1)
        .expect("deklarácia `const OP_TYPES: [&str; N]` musí existovať");
    let declared: usize = after
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .parse()
        .expect("dĺžka poľa je číslo");
    assert!(
        declared >= 47,
        "OP_TYPES nesmie klesnúť pod 47 — WI 277 nepridala op typ (seed je sled \
         existujúcich operácií); rásť môže — cudzie rezy pridávajú vlastné typy"
    );
    let block = after
        .split_once("= [")
        .expect("inicializátor OP_TYPES")
        .1
        .split(']')
        .next()
        .expect("blok OP_TYPES");
    let entries = block.split('"').skip(1).step_by(2).count();
    assert_eq!(
        entries, declared,
        "deklarácia `OP_TYPES: [&str; N]` a skutočný počet položiek v bloku sa nezhodujú"
    );
    assert!(
        entries >= 47,
        "v bloku OP_TYPES je aspoň 47 položiek (namerano na `61eeb5963`); WI 277 \
         do nej nepridala žiadny op typ"
    );

    // Rebrík je súvislý `1..=FIN_SCHEMA_VERSION` (D-62): keby WI 277 pridala
    // migráciu, pribudne slot a rebrík zostane súvislý — preto táto časť
    // sama nestačí a je doplnená zdrojovou strážou modulu nižšie.
    let versions: Vec<i64> = finance::FINANCE.migrations().iter().map(|m| m.version).collect();
    let expected: Vec<i64> = (1..=finance::FIN_SCHEMA_VERSION).collect();
    assert_eq!(
        versions, expected,
        "ladder musí byť súvislý 1..={} bez dier (D-62): {versions:?}",
        finance::FIN_SCHEMA_VERSION
    );
    assert_eq!(
        finance::FINANCE.version(),
        finance::FIN_SCHEMA_VERSION,
        "verzia modulu sa musí rovnať hlavičke schémy"
    );

    // --- zdrojová stráž nového modulu -------------------------------------
    let dom = include_str!("../src/modules/finance/book_template.rs");
    assert!(
        !dom.contains("const MIGRATION_V"),
        "WI 277 nesmie obsahovať migračnú konštantu — šablóna je sled \
         existujúcich operácií, nie nová schéma"
    );
    for line in dom.lines() {
        if line.contains("CREATE TABLE") {
            assert!(
                line.trim_start().starts_with("//!"),
                "CREATE TABLE mimo doc komentára je nová schéma: {line}"
            );
        }
    }
    // Modul sľubuje, že je **čisté dáta**: nesahá po SQL. Sľub bez stráže je
    // poznámka, ktorá sa raz rozíde s kódom.
    assert!(
        !dom.contains("rusqlite"),
        "book_template.rs je čisté dáta — nesmie importovať rusqlite"
    );
    assert!(
        !dom.contains("INSERT INTO"),
        "book_template.rs nesmie písať do projekcie — seed ide write-cestou \
         (parse_op_in → gate_op → apply_op), inak by rebuild stratil to, čo log nespôsobil (D-35)"
    );
    // `TEMPLATES` pri `book_create` zostáva trojica — „Firma“ nie je kľúč
    // šablóny knihy, ale sled operácií (aditivita, viď hlavička modulu).
    assert!(
        src.contains(r#"const TEMPLATES: [&str; 3] = ["empty", "family", "business"];"#),
        "WI 277 nesmie meniť validáciu existujúcej operácie `book_create`"
    );
}

// ==========================================================================
// 2) strom kategórií
// ==========================================================================

#[tokio::test]
async fn wi277_strom_kategorii_sedi() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _token, owner) = book(&app, &shared, "wi277-strom").await;

    let ops = book_template::seed_ops(&book_id);
    assert_eq!(ops.len(), 3 + 1, "3 kategórie + 1 projekt");
    replay(&shared, &book_id, &owner, &ops, 1);

    let ids = book_template::category_ids(&book_id);
    let (root, base, rates) = (ids[0].as_str(), ids[1].as_str(), ids[2].as_str());

    // koreň: bez rodiča, hĺbka 1, meno podľa karty
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_category WHERE book_id = ?1 AND category_id = ?2",
            &[&book_id, &root]
        ),
        1,
        "koreň `Dohadné účty` musí existovať práve raz"
    );
    assert_eq!(
        q_opt_string(
            &shared,
            "SELECT name FROM fin_category WHERE book_id = ?1 AND category_id = ?2",
            &[&book_id, &root]
        ),
        Some("Dohadné účty".to_string()),
        "meno koreňa podľa karty (doc 1127 §6, F20-T)"
    );
    assert_eq!(
        q_opt_string(
            &shared,
            "SELECT parent_id FROM fin_category WHERE book_id = ?1 AND category_id = ?2",
            &[&book_id, &root]
        ),
        None,
        "koreň nemá rodiča"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT depth FROM fin_category WHERE book_id = ?1 AND category_id = ?2",
            &[&book_id, &root]
        ),
        1,
        "koreň je v hĺbke 1"
    );

    // deti: parent_id = id koreňa, hĺbka 2, path =/<koreň>/<dieťa>/
    for (child, name) in [(base, "DPH základne"), (rates, "DPH sadzby")] {
        assert_eq!(
            q_opt_string(
                &shared,
                "SELECT name FROM fin_category WHERE book_id = ?1 AND category_id = ?2",
                &[&book_id, &child]
            ),
            Some(name.to_string()),
            "meno `{name}` podľa karty"
        );
        assert_eq!(
            q_opt_string(
                &shared,
                "SELECT parent_id FROM fin_category WHERE book_id = ?1 AND category_id = ?2",
                &[&book_id, &child]
            ),
            Some(root.to_string()),
            "`{name}` visí pod koreňom podľa **id**, nie podľa mena"
        );
        assert_eq!(
            q_i64(
                &shared,
                "SELECT depth FROM fin_category WHERE book_id = ?1 AND category_id = ?2",
                &[&book_id, &child]
            ),
            2,
            "`{name}` je v hĺbke 2 — strop `MAX_DEPTH` strážila brána \
             (`category_depth_exceeded`); `MAX_DEPTH` je súkromná konštanta \
             categories.rs a opisovať ju tu by bolo druhé pravidlo"
        );
        assert_eq!(
            q_opt_string(
                &shared,
                "SELECT path FROM fin_category WHERE book_id = ?1 AND category_id = ?2",
                &[&book_id, &child]
            ),
            Some(format!("/{root}/{child}/")),
            "`path` je materializovaná cesta z id (`categories::child_path`)"
        );
    }

    // v knihe sú práve tri kategórie — šablóna nepridala nič navyše
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_category WHERE book_id = ?1",
            &[&book_id]
        ),
        3,
        "seed vytvorí presne tri kategórie"
    );
}

// ==========================================================================
// 3) idempotencia: derivácia id
// ==========================================================================

#[test]
fn wi277_idempotentnost_id_sedi_pri_opakovani() {
    let book_id = "3f2a1b6c-0d4e-4a11-8b7c-1a2b3c4d5e6f";
    let prvy = book_template::seed_ops(book_id);
    let druhy = book_template::seed_ops(book_id);

    assert_eq!(prvy.len(), druhy.len());
    for (a, b) in prvy.iter().zip(druhy.iter()) {
        assert_eq!(a.op_type, b.op_type);
        assert_eq!(
            a.data, b.data,
            "derivácia nie je deterministická — dva priechody tej istej knihy \
             by dali rôzne id a seed by duplikoval"
        );
    }

    // iná kniha = iné id (digest nesie `book_id`)
    let ina = book_template::seed_ops("00000000-0000-4000-8000-000000000000");
    assert_ne!(
        prvy[0].data, ina[0].data,
        "id je viazané na knihu — inak by dve knihy zdieľali identity"
    );

    // `template_key` je v digeste: dva sloty ani dve šablóny sa nemôžu
    // zraziť (testované priamo na derivácii, nie na domysle)
    let a = book_template::derived_id(book_id, book_template::TEMPLATE_FIRMA, "x/y");
    let b = book_template::derived_id(book_id, "ina-firma", "x/y");
    assert_ne!(a, b, "kľúč šablóny je súčasťou identity");
    let c = book_template::derived_id(book_id, book_template::TEMPLATE_FIRMA, "x/z");
    assert_ne!(a, c, "slot je súčasťou identity");
    assert_eq!(
        a,
        book_template::derived_id(book_id, book_template::TEMPLATE_FIRMA, "x/y"),
        "derivácia je čistá funkcia — rovnaké vstupy, rovný výstup"
    );
}

// ==========================================================================
// 4) dva priechody neduplikujú
// ==========================================================================

#[tokio::test]
async fn wi277_seed_dva_razy_neduplikuje() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _token, owner) = book(&app, &shared, "wi277-dvakrat").await;

    let ops = book_template::seed_ops(&book_id);
    replay(&shared, &book_id, &owner, &ops, 1);

    // Druhý priechod s **novými** `op_id` — inak by o idempotencii
    // rozhodovala `fin_applied_op` (no-op pri rovnakej `op_id`) a nie to,
    // čo karta vyžaduje: deterministické id entity.
    let mut odmietnutia: Vec<String> = Vec::new();
    for (i, step) in ops.iter().enumerate() {
        match apply_step(&shared, &book_id, &owner, step, 100 + i as u64) {
            Ok(()) => panic!(
                "krok {i} ({}) musel byť odmietnutý — id je deterministické, \
                 druhý priechod je tá istá entita",
                step.op_type
            ),
            Err(e) => odmietnutia.push(code_of(&e)),
        }
    }
    assert_eq!(
        odmietnutia,
        vec![
            "category_exists".to_string(),
            "category_exists".to_string(),
            "category_exists".to_string(),
            "project_exists".to_string(),
        ],
        "druhý priechod odmieta brána menovito (PK), nie tichým spojením podľa mena"
    );

    // Projekcia: stále práve jeden riadok na id. **Na id, nie na mene** —
    // duplicitné mená kategórií sú legálne (rozhodnutie #1788), takže
    // asertcia na mene by nič nedokázala.
    for id in book_template::category_ids(&book_id) {
        assert_eq!(
            q_i64(
                &shared,
                "SELECT COUNT(*) FROM fin_category WHERE book_id = ?1 AND category_id = ?2",
                &[&book_id, &id]
            ),
            1,
            "kategória {id} je v projekcii práve raz"
        );
    }
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_category WHERE book_id = ?1",
            &[&book_id]
        ),
        3,
        "dva priechody neduplikujú kategórie"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_project WHERE book_id = ?1 AND project_id = ?2",
            &[&book_id, &book_template::project_id(&book_id)]
        ),
        1,
        "predvolený projekt je práve raz"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_project WHERE book_id = ?1",
            &[&book_id]
        ),
        1,
        "dva priechody neduplikujú projekt"
    );
}

// ==========================================================================
// 5) predvolený projekt
// ==========================================================================

#[tokio::test]
async fn wi277_vychodzi_projekt_ma_kind_project() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _token, owner) = book(&app, &shared, "wi277-projekt").await;

    let ops = book_template::seed_ops(&book_id);
    let projekt = ops.last().expect("posledný krok je projekt");
    assert_eq!(projekt.op_type, "project_create");
    assert_eq!(
        projekt.data["kind"].as_str(),
        Some("project"),
        "karta: predvolený **projekt**, nie nákladové stredisko"
    );
    assert_eq!(projekt.data["name"].as_str(), Some("Firma"));

    replay(&shared, &book_id, &owner, &ops, 1);

    let id = book_template::project_id(&book_id);
    let s = shared.lock().expect("zámok Store");
    let row: (String, String, String) = s
        .read_conn()
        .query_row(
            "SELECT kind, name, note FROM fin_project WHERE book_id = ?1 AND project_id = ?2",
            [&book_id, &id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap_or_else(|e| panic!("projekt {id} musí existovať: {e}"));
    drop(s);
    assert_eq!(row.0, "project", "uložený `kind` je 'project'");
    assert_eq!(row.1, "Firma", "uložené meno je 'Firma'");
    assert_eq!(row.2, "", "bez poznámky — NOT NULL DEFAULT '', nie NULL");

    // `kind` je v uzle uzavretý výčet; `cost_center` by odmietol už tvar
    // (`project_kind`). Test to drží na dátach, nie na domnenke.
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_project WHERE book_id = ?1 AND kind = 'cost_center'",
            &[&book_id]
        ),
        0,
        "šablóna nevzniká nákladové stredisko"
    );
}

// ==========================================================================
// 6) poradie: rodič pred dieťaťom
// ==========================================================================

#[tokio::test]
async fn wi277_poradie_rodic_pred_dietatom() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _token, owner) = book(&app, &shared, "wi277-poradie").await;

    let ops = book_template::seed_ops(&book_id);
    let root = book_template::category_ids(&book_id)[0].clone();

    // 1) v sledu je koreň skôr než každé dieťa a dieťa nesie id koreňa
    let pozicia_korena = ops
        .iter()
        .position(|o| o.data["category_id"].as_str() == Some(root.as_str()))
        .expect("koreň je v sledu");
    for (i, step) in ops.iter().enumerate() {
        if step.op_type != "category_create" {
            continue;
        }
        if let Some(parent) = step.data["parent_id"].as_str() {
            assert_eq!(parent, root, "dieťa visí pod koreňom");
            assert!(
                pozicia_korena < i,
                "koreň je na pozícii {pozicia_korena}, dieťa na {i} — \
                 poradie je súčasťou kontraktu"
            );
        }
    }
    assert!(
        ops[0].data["parent_id"].is_null(),
        "koreň má explicitný `parent_id: null` (D-64: null je zámer, \
         absencia by bola zabudnutie)"
    );

    // 2) obrátené poradie **zlyhá hlasne** — dôkaz, že poradie nie je
    //    kozmetika: brána hľadá rodičovský riadok (`category_not_found`)
    //    a `apply` skladá `path` z cesty rodiča.
    //
    //    Otáčame **len kategórie** (projekt rodiča nepotrebuje, v obrátenom
    //    slede by len maskoval, čo sa stalo so stromom). Očakávanie je
    //    presné: obe deti padnú na `category_not_found`, koreň až na konci
    //    prejde — a v projekcii preto zostane práve on.
    let obratene: Vec<book_template::TemplateOp> = ops
        .iter()
        .filter(|o| o.op_type == "category_create")
        .rev()
        .cloned()
        .collect();
    assert_eq!(obratene.len(), 3, "otáčame tri kategórie");
    let mut vysledky: Vec<Option<String>> = Vec::new();
    for (i, step) in obratene.iter().enumerate() {
        match apply_step(&shared, &book_id, &owner, step, 200 + i as u64) {
            Ok(()) => vysledky.push(None),
            Err(e) => vysledky.push(Some(code_of(&e))),
        }
    }
    assert_eq!(
        vysledky,
        vec![
            Some("category_not_found".to_string()),
            Some("category_not_found".to_string()),
            None,
        ],
        "deti bez rodiča musia byť odmietnuté menovito, koreň až na konci prejde"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_category WHERE book_id = ?1",
            &[&book_id]
        ),
        1,
        "bez rodiča nevznikne dieťa — v projekcii zostal len koreň"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_project WHERE book_id = ?1",
            &[&book_id]
        ),
        0,
        "obrátený sled kategórií nesmie vytvoriť projekt"
    );
}

// ==========================================================================
// 7) sled používa len existujúce op typy
// ==========================================================================

#[test]
fn wi277_sekvencia_pouziva_len_existujuce_op_typy() {
    // Skutočné pole zo zdroja — nie hardcodovaný zoznam, inak by test strážil
    // vlastný výmysel a nie to, čo uzol naozaj pripúšťa.
    let src = include_str!("../src/modules/finance.rs");
    let after = src
        .split("const OP_TYPES: [&str; ")
        .nth(1)
        .expect("deklarácia `const OP_TYPES: [&str; N]` musí existovať");
    let declared: usize = after
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .parse()
        .expect("dĺžka poľa je číslo");
    let block = after
        .split_once("= [")
        .expect("inicializátor OP_TYPES")
        .1
        .split(']')
        .next()
        .expect("blok OP_TYPES");
    let typy: Vec<String> = block.split('"').skip(1).step_by(2).map(String::from).collect();
    assert_eq!(
        typy.len(),
        declared,
        "deklarácia `OP_TYPES: [&str; N]` a skutočný počet položiek sa nezhodujú"
    );

    let book_id = "3f2a1b6c-0d4e-4a11-8b7c-1a2b3c4d5e6f";
    let ops = book_template::seed_ops(book_id);
    assert!(!ops.is_empty(), "šablóna nesmie byť prázdna");
    for step in &ops {
        assert!(
            typy.iter().any(|t| t == step.op_type),
            "op typ '{}' nie je v `OP_TYPES` — šablóna smie používať \
             len existujúce operácie (karta zakazuje nový OP_TYPE aj bulk-op)",
            step.op_type
        );
    }
    // Sled je **nepriemerný**: práve tieto dva existujúce typy, nič iné.
    let nepouzite: Vec<&str> = ops
        .iter()
        .map(|s| s.op_type)
        .filter(|t| *t != "category_create" && *t != "project_create")
        .collect();
    assert!(
        nepouzite.is_empty(),
        "šablóna očakáva len `category_create` a `project_create`, prišlo: {nepouzite:?}"
    );
}
