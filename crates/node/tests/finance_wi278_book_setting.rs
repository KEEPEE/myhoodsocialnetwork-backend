#![cfg(feature = "module-finance")]
//! **WI 278 (F20.2/F20.6):** write-cesta nastavenia knihy do `fin_setting` —
//! nová operácia `book_setting_set`, uzavretá slovná zásoba **štyroch**
//! kľúčov, ktoré modul už číta, a jedno **existujúce** právo
//! (`settings_update`).
//!
//! Stráže tohto súboru (mená **verbatim** zo karty):
//! `wi278_ziadna_nova_migracia_a_ziadny_projekcny_bump`,
//! `wi278_op_types_deklaracia_sa_rovna_poctu_poloziek`,
//! `wi278_zapís_a_návrat_politiky_sedi`,
//! `wi278_neznamy_kluc_hlasny_setting_key_unknown`,
//! `wi278_zaporna_hodnota_hlasny_expense_policy_invalid`,
//! `wi278_prah_mimo_rozsah_hlasny_reminder_days_invalid`,
//! `wi278_neclen_read_404_write_404_fail_closed`,
//! `wi278_clen_bez_role_403_not_manager`,
//! `wi278_zmena_nastavenia_nemení_checksum_súčtu`,
//! `wi278_nastavenie_prezí_rebuild`.
//!
//! **Piny namerané na `origin/main` (`b3f4c28`, tip po `130!181`):**
//! `FIN_SCHEMA_VERSION` = **20**, `FIN_PROJECTION_VERSION` = **15**,
//! `OP_TYPES` = **[&str; 46]** → táto karta dvíha posledné na **47**
//! (aditívne `book_setting_set`). Prvé dve meniť **nesmie**: tabuľku
//! `fin_setting` vytvoril `expenses::MIGRATION_V19` (slot 19) a nastavenie
//! nie je v feede súčtu. Verzie sa strážia **dolnou hranou** (`>=`), nie
//! presným číslom — cudzí rezy môžu rásť a majú; to, čo nesmie rásť, je
//! príspevok WI 278, a ten strážia zdrojové stráže (žiadna migračná
//! konštanta, žiadne `CREATE TABLE`, žiadny bump v novom module).
//!
//! **Dve invarianty, ktoré karta nedovolí narušiť** (meria 9. a 10. test):
//! `fin_setting` **nie je v feede súčtu** (konfigurácia, nie obsah — D-35)
//! a jej hodnoty **musia platiť aj po rebuilde**. Od WI 372 (rozhodnutie
//! riaditeľa #5799) rebuild tabuľu mažie a hodnoty obnovuje z logu; to, čo
//! invariant chráni, je výsledná hodnota, nie existencia riadku.
//!
//! V guard testoch nie je `or_else` ani `unwrap_or` (WI 235: `or_else`
//! prehltol chybu a test klamal). Peniaze: i64 minor units, nikdy `f64`.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::modules::{Module, ModuleLimits};
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance::book_setting::{CODE_SETTING_KEY_UNKNOWN, SETTING_KEYS};
use node::modules::finance::expenses::{
    self, DEFAULT_REQUIRED_APPROVERS, KEY_REQUIRED_APPROVERS, KEY_REQUIRED_OVER,
    required_approvers_for,
};
use node::modules::finance::reminders::{
    self, CODE_REMINDER_DAYS_INVALID, DEFAULT_REMINDER_OVERDUE_DAYS, KEY_REMINDER_OVERDUE_DAYS,
    KEY_REMINDER_REPEAT_DAYS,
};
use node::modules::finance::{self as finance, COUNT_SQL, FIN_PROJECTION_VERSION, FIN_SCHEMA_VERSION};
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi267_expenses_write.rs` / `finance_wi274`) --

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi278-test-media")),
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
            Err(e) => {
                let text = String::from_utf8_lossy(&bytes).to_string();
                panic!("nie JSON pre {method} {path} (status {status}): {e} :: {text}");
            }
        }
    };
    (status, json)
}

/// `(book_id, token, owner_hex)` — Vlastník knihy. `template: empty`:
/// nastavenie knihy nepotrebuje účet ani kategóriu.
async fn book(app: &axum::Router, shared: &SharedStore, name: &str) -> (String, String, [u8; 32]) {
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
        resp["book"]["book_id"].as_str().unwrap().to_string(),
        token,
        owner_id,
    )
}

/// Pridá člena menom a vráti jeho **token**. `role` v abecede API
/// (`manager | accountant | member | reader`).
async fn add_member(
    app: &axum::Router,
    shared: &SharedStore,
    owner_token: &str,
    book_id: &str,
    username: &str,
    role: &str,
) -> String {
    let seed = seed_for(&format!("member-{book_id}-{username}"));
    let (_id, token) = make_session(shared, username, &[&seed]);
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(owner_token),
        Some(json!({"account": username, "role": role})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "člen {username}: {resp}");
    token
}

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    match s.read_conn().query_row(sql, p, |r| r.get(0)) {
        Ok(v) => v,
        Err(e) => panic!("dotaz {sql}: {e}"),
    }
}

fn q_text(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> Option<String> {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    match s
        .read_conn()
        .query_row(sql, p, |r| r.get::<_, Option<String>>(0))
    {
        Ok(v) => v,
        Err(rusqlite::Error::QueryReturnedNoRows) => None,
        Err(e) => panic!("dotaz {sql}: {e}"),
    }
}

/// **Cesta karty:** nastavenie sa píše **operáciou**, nie priamym SQL.
/// `PUT /m/finance/books/{b}/book-settings` → `submit` → `parse_op` →
/// `gate_op` → `apply_op` v jednej transakcii (D-35/D-37).
fn settings_url(book_id: &str) -> String {
    format!("/m/finance/books/{book_id}/book-settings")
}

async fn put_setting(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    key: &str,
    value: &str,
) -> (StatusCode, Value) {
    call(
        app,
        Method::PUT,
        &settings_url(book_id),
        Some(token),
        Some(json!({"key": key, "value": value})),
    )
    .await
}

async fn get_settings(app: &axum::Router, token: &str, book_id: &str) -> (StatusCode, Value) {
    call(app, Method::GET, &settings_url(book_id), Some(token), None).await
}

fn setting_count(shared: &SharedStore, book_id: &str) -> i64 {
    q_i64(
        shared,
        "SELECT COUNT(*) FROM fin_setting WHERE book_id = ?1",
        &[&book_id.to_string()],
    )
}

fn setting_value(shared: &SharedStore, book_id: &str, key: &str) -> Option<String> {
    q_text(
        shared,
        "SELECT value FROM fin_setting WHERE book_id = ?1 AND key = ?2",
        &[&book_id.to_string(), &key.to_string()],
    )
}

/// **Tamper** s projekciou — priamo do `fin_invoice.note`, mimo operácie.
/// Test tým dokazuje, že rebuild per kniha **skutočne** mazať a prehráva
/// (tamper zmizne) — a že `fin_setting` z neho vychádza s tou istou
/// hodnotou, lebo ju obnovuje operácia `book_setting_set` z logu (WI 372).
fn tamper_invoice_note(shared: &SharedStore, book_id: &str, invoice_id: &str, note: &str) {
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.module_conn()
        .execute(
            "UPDATE fin_invoice SET note = ?3 WHERE book_id = ?1 AND invoice_id = ?2",
            rusqlite::params![book_id, invoice_id, note],
        )
        .unwrap();
}

async fn make_invoice(app: &axum::Router, token: &str, book_id: &str, number: &str) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/invoices"),
        Some(token),
        Some(json!({
            "kind": "issued",
            "number": number,
            "date": "2026-02-01",
            "due_date": "2026-02-15",
            "amount_minor": 121_000,
            "currency": "EUR",
            "tax_minor": 20_000,
            "note": "povodna poznamka",
            "items": [
                {"seq": 1, "description": "Konzultacia 2h", "qty_x1000": 2_000, "unit_price_minor": 50_000},
                {"seq": 2, "description": "Naklady", "qty_x1000": 1_000, "unit_price_minor": 1_000},
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "faktura: {resp}");
    resp["invoice_id"].as_str().unwrap().to_string()
}

async fn served_checksum(app: &axum::Router, token: &str, book_id: &str) -> String {
    let (status, resp) = call(app, Method::GET, &format!("/m/finance/books/{book_id}"), Some(token), None).await;
    assert_eq!(status, StatusCode::OK, "detail knihy: {resp}");
    resp["checksum"].as_str().unwrap().to_string()
}

// --- 1. žiadna migrácia, žiadny projekčný bump -----------------------------

/// **Karta zakazuje migráciu aj bump.** `fin_setting` existuje od
/// `expenses::MIGRATION_V19` (slot 19) a nastavenie nie je v feede súčtu —
/// bump by znamenal, že karta zmenila definíciu obsahu.
///
/// Verzie sa strážia **dolnou hranou** (precedent `wi274_ziadna_nova_migracia`):
/// presné číslo by padalo na cudzom merge, ktorý WI 278 ničím neporušila.
/// To, čo nesmie rásť, je **príspevok WI 278** — a ten strážia zdrojové
/// stráže: v novom module nie je migračná konštanta, vykonávateľný DDL ani
/// prepis verzií.
#[test]
fn wi278_ziadna_nova_migracia_a_ziadny_projekcny_bump() {
    const _: () = assert!(
        FIN_SCHEMA_VERSION >= 20,
        "FIN_SCHEMA_VERSION nesmie klesnúť pod 20 (V20 fin_payment_link, WI 276); \
         rásť môže — cudzie migrácie nie sú porušením WI 278, ktoré nepridáva slot"
    );
    const _: () = assert!(
        FIN_PROJECTION_VERSION >= 15,
        "FIN_PROJECTION_VERSION nesmie klesnúť pod 15; rásť môže — WI 278 nemení \
         definíciu súčtu (fin_setting zostáva mimo feedu), ale cudzie rezy ju meniť môžu"
    );

    // Rebrík je súvislý `1..=FIN_SCHEMA_VERSION` (D-62): keby WI 278 pridala
    // slot, medzera alebo duplicita by tu praskli skôr ako pri merge.
    let versions: Vec<i64> = finance::FINANCE
        .migrations()
        .iter()
        .map(|m| m.version)
        .collect();
    let expected: Vec<i64> = (1..=FIN_SCHEMA_VERSION).collect();
    assert_eq!(
        versions, expected,
        "rebrík migrácií musí byť súvislý 1..={} (D-62)",
        FIN_SCHEMA_VERSION
    );
    assert_eq!(
        finance::FINANCE.version(),
        FIN_SCHEMA_VERSION,
        "verzia modulu = hlavička rebríka"
    );

    // Zdrojová stráž oboch nových súborov: žiadna migračná konštanta,
    // žiadny vykonávateľný DDL, žiadny prepis verzií. `include_str!`
    // vyžaduje literál — preto makro, nie cyklus.
    macro_rules! straz_suroviny {
        ($dom_path:literal) => {{
            let dom = include_str!($dom_path);
            assert!(
                !dom.contains("const MIGRATION_V"),
                "{} nesmie obsahovať migračnú konštantu — fin_setting existuje \
                 od V19 (expenses::MIGRATION_V19), WI 278 nepotrebuje slot",
                $dom_path
            );
            assert!(
                !dom.contains("FIN_SCHEMA_VERSION:") && !dom.contains("FIN_PROJECTION_VERSION:"),
                "{} nesmie definovať ani prepisovať verzie modulu",
                $dom_path
            );
            for line in dom.lines() {
                if line.contains("CREATE TABLE") {
                    assert!(
                        line.trim_start().starts_with("//!"),
                        "CREATE TABLE mimo doc komentára je nová schéma: {line}"
                    );
                }
            }
        }};
    }
    straz_suroviny!("../src/modules/finance/book_setting.rs");
    straz_suroviny!("../src/modules/finance/rest_book_setting.rs");
}

// --- 2. deklarácia OP_TYPES == počet položiek ------------------------------

/// **Deklarácia `[&str; N]` a blok musia sedieť.** Karta žiada, aby číslo
/// (47) bolo stated a každá pin konzistentná; stráž meria dve nezávislé
/// miesta — zdroj a chybovú správu `parse_op`, ktorá typy vypisuje.
#[test]
fn wi278_op_types_deklaracia_sa_rovna_poctu_poloziek() {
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
    let entries = block.split('"').skip(1).step_by(2).count();

    assert_eq!(
        entries, declared,
        "deklarácia `OP_TYPES: [&str; {declared}]` a skutočný počet položiek v bloku sa nezhodujú"
    );
    assert!(
        declared >= 47,
        "WI 278 pridała `book_setting_set` — deklarácia je aspoň 47 (46 po WI 276 + 1); \
         klesnúť nesmie, rásť môže cudzími rezmi"
    );
    assert!(
        block.contains("book_setting_set"),
        "blok OP_TYPES musí obsahovať nový typ WI 278"
    );

    // **Druhý zdroj:** chybová správa `parse_op` vypisuje všetky typy —
    // musí ich byť rovnako veľa ako v bloku (inak by REST hlásil iný
    // alphabet, než kompilátor drží).
    let err = finance::parse_op(
        r#"{"op_id":"11111111-1111-4111-8111-111111111111","type":"__wi278_neznamy__","book_id":"11111111-1111-4111-8111-111111111111","ts":1,"by":"aa","data":{}}"#,
    )
    .map(|_| String::new())
    .unwrap_err()
    .reason;
    let listed = err
        .split_once(" (len ")
        .map(|x| x.1)
        .unwrap_or_else(|| panic!("správa má zoznam typov: {err}"));
    let listed = listed
        .strip_suffix(')')
        .unwrap_or_else(|| panic!("zoznam končí zátvorkou: {err}"));
    let listed_types: Vec<&str> = listed.split(", ").collect();
    assert_eq!(
        listed_types.len(),
        declared,
        "parse_op vypisuje {n} typov, deklarácia povie {declared}",
        n = listed_types.len()
    );
    assert!(
        listed_types.contains(&"book_setting_set"),
        "nový typ je v alfabete, ktorý hlási aj chyba"
    );
}

// --- 3. zápis a návrat politiky sedia --------------------------------------

/// **Karta: „set `expense_approval.required_approvers` = 3, read back via
/// `expenses::required_approvers_for`, assert approver count actually
/// changed.“** Návrat sa neoveruje vlastným `SELECT` — číta sa
/// `expenses::policy_raw`, teda tou istou funkciou, ktorou číta brána
/// výdavkov. Druhý čítač by bol druhá pravda.
///
/// Meria aj **delta `COUNT_SQL`** (karta: „už počíta `fin_setting`; stated
/// the measured delta“): prvá operácia pridá jeden riadok `fin_setting` **a**
/// jeden `fin_applied_op` → **+2**; druhá operácia na tom istom kľúči je
/// upsert → **+1** (log) a `fin_setting` **+0**.
#[tokio::test]
async fn wi278_zapís_a_návrat_politiky_sedi() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, _hex) = book(&app, &shared, "wi278-politika").await;

    // Pred zápisom: absencia = documented default
    // (`DEFAULT_REQUIRED_APPROVERS`; od WI 402 / rozhodnutia #4775 je 1).
    let pred = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        expenses::policy_raw(s.read_conn(), &book_id).expect("default politiky sa musí dať prečítať")
    };
    assert_eq!(
        pred.required_approvers, DEFAULT_REQUIRED_APPROVERS,
        "absencia kľúča je default {DEFAULT_REQUIRED_APPROVERS}"
    );
    assert_eq!(pred.required_over, 0, "absencia prahu je 0");

    let count_before = q_i64(&shared, COUNT_SQL, &[]);
    let setting_before = setting_count(&shared, &book_id);

    let (status, resp) = put_setting(
        &app,
        &owner,
        &book_id,
        KEY_REQUIRED_APPROVERS,
        "3",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "zápis politiky: {resp}");

    // **Návrat tou istou funkciou ako čítanie brány.**
    let po = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        expenses::policy_raw(s.read_conn(), &book_id).expect("zápis sa musí dať prečítať")
    };
    assert_eq!(po.required_approvers, 3, "hodnota sa vrátila: {po:?}");
    assert_eq!(po.required_over, 0, "druhý kľúč sa nezmenil");

    // **Počet schvaľovateľov sa skutočne zmenil** — nie len stĺpec:
    // pravidlo `amount > required_over ⇒ required_approvers`.
    let pred_count = required_approvers_for(2_500, pred);
    let po_count = required_approvers_for(2_500, po);
    // **WI 402:** pred zápisom platí východiskový počet, nie číslo 2 —
    // `DEFAULT_REQUIRED_APPROVERS` je od rozhodnutia #4775 **1**. Test
    // meria **zmenu** oproti východiskovému stavu, nie jeho hodnotu, preto
    // sa hodnota pýta konštanty (druhý zdroj by bol druhá pravda, D-64).
    assert_eq!(
        pred_count, DEFAULT_REQUIRED_APPROVERS,
        "pred zápisom: východiskový počet {DEFAULT_REQUIRED_APPROVERS}"
    );
    assert_eq!(po_count, 3, "po zápise: 3");
    assert_ne!(pred_count, po_count, "počet schvaľovateľov sa MUSÍ zmeniť");

    // **Delta `COUNT_SQL` (namerano):** +2 pre prvú operáciu
    // (1× `fin_setting` + 1× `fin_applied_op`).
    let count_po1 = q_i64(&shared, COUNT_SQL, &[]);
    assert_eq!(
        count_po1 - count_before,
        2,
        "COUNT_SQL: prvá operácia pridá riadok fin_setting A riadok fin_applied_op"
    );
    assert_eq!(
        setting_count(&shared, &book_id) - setting_before,
        1,
        "fin_setting pribudol práve jeden riadok"
    );

    // Druhý zápis **toho istého** kľúča: upsert, nie duplikát.
    let (status, resp) = put_setting(&app, &owner, &book_id, KEY_REQUIRED_APPROVERS, "4").await;
    assert_eq!(status, StatusCode::OK, "upsert rovnakého kľúča: {resp}");
    let count_po2 = q_i64(&shared, COUNT_SQL, &[]);
    assert_eq!(
        count_po2 - count_po1,
        1,
        "COUNT_SQL: upsert pridá len fin_applied_op, fin_setting ostáva 1"
    );
    assert_eq!(
        setting_count(&shared, &book_id),
        setting_before + 1,
        "kľúč má stále práve jeden riadok (PK (book_id, key))"
    );
    let po2 = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        expenses::policy_raw(s.read_conn(), &book_id).expect("upsert sa musí dať prečítať")
    };
    assert_eq!(po2.required_approvers, 4, "upsert prepísal hodnotu");

    // **Odpoveď prináša projekciu, nie echo:** `setting.effective` je to,
    // čo od teraz čítajú nástroje.
    assert_eq!(resp["setting"]["effective"], 4, "odpoveď hlási efektívnu hodnotu");
}

// --- 4. neznámy kľúč je hlasný ---------------------------------------------

/// Uzavretá zásoba: kľúč mimo ňou je odmietnutý **menom** a správa povie
/// celú zásobu. `setting_key_unknown` nie je `unknown_field` — ten rieši
/// pole dopytu, tento kľúč nastavenia.
#[tokio::test]
async fn wi278_neznamy_kluc_hlasny_setting_key_unknown() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, _hex) = book(&app, &shared, "wi278-kluc").await;

    for bad in [
        "expense_approval.approvers",
        "expense_approval.required_approver",
        "reminder.overdue",
        "book_currency",
        "",
    ] {
        let (status, resp) = put_setting(&app, &owner, &book_id, bad, "3").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "neznámy kľúč {bad:?} => 400: {resp}");
        assert_eq!(
            resp["code"], CODE_SETTING_KEY_UNKNOWN,
            "hlasný kód pre kľúč {bad:?}: {resp}"
        );
        // Správa povie celú zásobu — klient si nemá čo domýšľať.
        let msg = resp["error"].as_str().unwrap_or_else(|| panic!("chybová správa: {resp}"));
        for k in SETTING_KEYS {
            assert!(msg.contains(k), "zásoba v správe chýba {k}: {msg}");
        }
    }

    // **Aplikácia sa nekonala:** odmietnutie zneplatnilo aj append
    // (jedna SQLite transakcia) — v knihe nie je ani jeden riadok.
    assert_eq!(
        setting_count(&shared, &book_id),
        0,
        "odmietnutý kľúč nenechal riadok v fin_setting"
    );

    // **Iný kód, iná chyba:** pole, ktoré do operácie nepatrí, je
    // `unknown_field` (422) — nie `setting_key_unknown`.
    let (status, resp) = call(
        &app,
        Method::PUT,
        &settings_url(&book_id),
        Some(&owner),
        Some(json!({"key": KEY_REQUIRED_APPROVERS, "value": "3", "note": "navyk"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "neznáme pole => 422: {resp}");
    assert_eq!(resp["code"], "unknown_field", "pole nie kľúč: {resp}");
}

// --- 5. záporná hodnota politiky je hlasná ---------------------------------

/// Karta: „reuse `expense_policy_invalid` for invalid values.“ Tá istá
/// hodnota je odmietnutá **tým istým menom a statusom** pri čítaní aj zápise
/// (D-37) — 409 CONFLICT je status, ktorý pre tento kód pinuje WI 267
/// (`wi267_neplatny_kluc_fin_setting_hlasny_expense_policy_invalid`).
#[tokio::test]
async fn wi278_zaporna_hodnota_hlasny_expense_policy_invalid() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, _hex) = book(&app, &shared, "wi278-zapor").await;

    for (key, bad) in [
        (KEY_REQUIRED_OVER, "-5"),
        (KEY_REQUIRED_APPROVERS, "0"),
        (KEY_REQUIRED_APPROVERS, "dva"),
        (KEY_REQUIRED_OVER, "sto"),
        (KEY_REQUIRED_APPROVERS, "1.5"),
    ] {
        let (status, resp) = put_setting(&app, &owner, &book_id, key, bad).await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "neplatná hodnota {key}={bad} => 409 (trieda WI 267): {resp}"
        );
        assert_eq!(
            resp["code"], "expense_policy_invalid",
            "kód patrí kľúču, nie operácii: {resp}"
        );
        // Správa menuje kľúč **aj hodnotu** — aby bolo vidno, čo odmietame.
        let msg = resp["error"].as_str().unwrap_or_else(|| panic!("chybová správa: {resp}"));
        assert!(msg.contains(key), "správa menuje kľúč: {msg}");
        assert!(msg.contains(bad), "správa menuje hodnotu: {msg}");
    }

    assert_eq!(
        setting_count(&shared, &book_id),
        0,
        "žiadna odmietnutá hodnota nesmie ostať v projekcii"
    );

    // **Hranica je súčasť pravidla, nie vôľa:** `required_over = 0` je
    // platné (nezáporné), `required_approvers = 1` je platné (≥ 1).
    let (status, resp) = put_setting(&app, &owner, &book_id, KEY_REQUIRED_OVER, "0").await;
    assert_eq!(status, StatusCode::OK, "prah 0 je platná hranica: {resp}");
    let (status, resp) = put_setting(&app, &owner, &book_id, KEY_REQUIRED_APPROVERS, "1").await;
    assert_eq!(status, StatusCode::OK, "approver 1 je platná hranica: {resp}");
}

// --- 6. prah dní mimo rozsah je hlasný -------------------------------------

/// Karta: „reuse `reminder_days_invalid` for invalid values.“ Rozsah má
/// **jediného vlastníka** — `reminders::parse_days_value` — a ten istý
/// rozsah platí pri čítaní (`reminder_setting`) aj zápise. Skúška: mriežka
/// hodnôt, ktoré WI 274 pinuje pri čítaní, musí padnúť aj pri zápise.
#[tokio::test]
async fn wi278_prah_mimo_rozsah_hlasny_reminder_days_invalid() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, _hex) = book(&app, &shared, "wi278-dni").await;

    for bad in ["abc", "0", "-3", "14.5", "9999", "99999999999999999999"] {
        let (status, resp) = put_setting(&app, &owner, &book_id, KEY_REMINDER_OVERDUE_DAYS, bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "prah dní {bad} => 400: {resp}");
        assert!(
            resp["code"] == CODE_REMINDER_DAYS_INVALID,
            "hlasný kód pre {bad}: {resp}"
        );
        let msg = resp["error"].as_str().unwrap_or_else(|| panic!("chybová správa: {resp}"));
        assert!(msg.contains(bad), "správa menuje hodnotu {bad}: {msg}");
    }
    assert_eq!(
        setting_count(&shared, &book_id),
        0,
        "odmietnuté dni nenechali riadok"
    );

    // **Dve medze nie sú jedna:** `repeat_days` smie byť 0 (opakovanie
    // vypnuté), `overdue_days` nie. Kto by ich zlial, ten by vypol
    // detekciu po lehote rovnakým číslom, ktoré legalizuje vypnuté
    // opakovanie.
    let (status, resp) = put_setting(&app, &owner, &book_id, KEY_REMINDER_REPEAT_DAYS, "0").await;
    assert_eq!(status, StatusCode::OK, "repeat_days 0 je platné: {resp}");
    let (status, resp) = put_setting(&app, &owner, &book_id, KEY_REMINDER_OVERDUE_DAYS, "0").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "overdue_days 0 platné nie je: {resp}");
    assert_eq!(resp["code"], CODE_REMINDER_DAYS_INVALID, "{resp}");

    // **Návrat tou istou funkciou ako čítanie upomienok.**
    let (status, resp) = put_setting(&app, &owner, &book_id, KEY_REMINDER_OVERDUE_DAYS, "30").await;
    assert_eq!(status, StatusCode::OK, "validný prah: {resp}");
    let s = {
        let g = shared.lock().unwrap_or_else(|p| p.into_inner());
        reminders::reminder_setting(g.read_conn(), &book_id).expect("nastavenie sa musí dať prečítať")
    };
    assert_eq!(s.overdue_days, 30, "čítanie vidí zapísanú hodnotu");
    assert_eq!(s.repeat_days, 0, "druhý kľúč sedí tiež");

    // Absencia = default (WI 274): druhá kniha bez zápisu má 7/7.
    let (druha, _t, _h) = book(&app, &shared, "wi278-dni-default").await;
    let s2 = {
        let g = shared.lock().unwrap_or_else(|p| p.into_inner());
        reminders::reminder_setting(g.read_conn(), &druha).expect("default sa musí dať prečítať")
    };
    assert_eq!(s2.overdue_days, DEFAULT_REMINDER_OVERDUE_DAYS, "default prah");
    assert_eq!(s2.repeat_days, DEFAULT_REMINDER_OVERDUE_DAYS, "default opakovanie");
}

// --- 7. fail-closed: nečlen číta aj píše 404 -------------------------------

/// Doktrína WI 262/267: existencia cudzej knihy sa **netvrdí ani
/// nepopiera** — nečlen dostane 404 `book_not_found` pri čítaní aj zápise.
/// Nikdy 400/422 pre členstvo (D-64: tvarová chyba nie je odpoveď na
/// otázku „smieš to?“).
#[tokio::test]
async fn wi278_neclen_read_404_write_404_fail_closed() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, _hex) = book(&app, &shared, "wi278-neclen").await;

    // **Cudzí člen** inej knihy — má platný token, len nie do tejto knihy.
    let (_cudzi_id, cudzi) = make_session(&shared, "wi278-cudzí", &[&seed_for("wi278-cudzí")]);

    let (status, resp) = get_settings(&app, &cudzi, &book_id).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "nečlen číta => 404: {resp}");
    assert_eq!(resp["code"], "book_not_found", "hlasný kód: {resp}");

    let (status, resp) = put_setting(&app, &cudzi, &book_id, KEY_REQUIRED_APPROVERS, "3").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "nečlen píše => 404 (rovnaké odmietnutie ako pri čítaní): {resp}");
    assert_eq!(resp["code"], "book_not_found", "hlasný kód: {resp}");

    // **Ani token nikoho:** 401 je iná trieda (autentizácia), nie členstvo.
    let (status, _resp) = get_settings(&app, "", &book_id).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "bez tokenu => 401");

    // **Kniha, ktorá nie je:** rovnaký kód, rovnaký status — handler
    // neprezrádza, či id existuje niekde inde.
    let (status, resp) = put_setting(
        &app,
        &owner,
        "11111111-1111-4111-8111-111111111111",
        KEY_REQUIRED_APPROVERS,
        "3",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "neexistujúca kniha => 404: {resp}");
    assert_eq!(resp["code"], "book_not_found", "{resp}");

    // **Aplikácia sa nekonala:** skúška nečlena nenapísala ani jeden riadok.
    assert_eq!(setting_count(&shared, &book_id), 0, "nečlen nič nenapísal");
}

// --- 8. člen bez role: 403 not_manager -------------------------------------

/// 403 `not_manager` patrí **členovi** bez manažérskej role — a právo, o
/// ktoré sa opiera, je existujúci riadok matice `settings_update` (ten
/// istý, čo spravuje `book_settings_update`). Čítanie je pre hocakú rolu
/// člena (rovnako ako `GET …/settings`).
///
/// Stráž overuje **oba kanály**: REST (handler) aj WS (`gate_op`), lebo
/// D-37 zakazuje, aby dve dvere hlásili dva rôzne kódy.
#[tokio::test]
async fn wi278_clen_bez_role_403_not_manager() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, owner_hex) = book(&app, &shared, "wi278-rola").await;

    for role in ["reader", "member", "accountant"] {
        let token = add_member(&app, &shared, &owner, &book_id, &format!("wi278-{role}"), role).await;

        // Čítanie smie: člen hocakej role.
        let (status, resp) = get_settings(&app, &token, &book_id).await;
        assert_eq!(status, StatusCode::OK, "člen {role} číta nastavenie: {resp}");
        // **WI 353:** zásoba má šesť kľúčov (dva retenčné `backup.*`);
        // **WI 372 (časť a):** desať — štyri daňové kľúče `book.*` (#5771).
        // GET vypíše celú zásobu — `count` sedí na drôte.
        assert_eq!(resp["count"], 10, "odpoveď vypíše celú zásobu: {resp}");

        // Zápis nesmie: 403 `not_manager`, nie 404 (je člen) a nie 422.
        let (status, resp) = put_setting(&app, &token, &book_id, KEY_REQUIRED_APPROVERS, "5").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "člen {role} píše => 403: {resp}");
        assert_eq!(resp["code"], "not_manager", "hlasný kód matice: {resp}");
    }
    assert_eq!(
        setting_count(&shared, &book_id),
        0,
        "člen bez role nenapísal ani jeden riadok"
    );

    // **WS brána hlási ten istý kód** (D-37) — priamo `gate_op`, nie REST.
    let limits = ModuleLimits::new(std::collections::BTreeMap::new());

    // **Manager áno:** tá istá operácia s rolou, ktorá má `settings_update`.
    let mgr = add_member(&app, &shared, &owner, &book_id, "wi278-manager", "manager").await;
    let (status, resp) = put_setting(&app, &mgr, &book_id, KEY_REQUIRED_APPROVERS, "5").await;
    assert_eq!(status, StatusCode::OK, "správca píše (settings_update): {resp}");
    assert_eq!(resp["setting"]["effective"], 5, "projekcia v odpovedi: {resp}");

    // **WS brána:** operácia od Vlastníka prejde, operácia od čitateľa
    // padne na `not_manager` — ten istý kód ako REST.
    let op = finance::FinOp {
        op_id: "22222222-2222-4222-8222-222222222222".to_string(),
        op_type: "book_setting_set".to_string(),
        book_id: book_id.clone(),
        ts: 1_750_000_000,
        by: to_hex(&owner_hex),
        expected_version: None,
        data: json!({"key": KEY_REMINDER_OVERDUE_DAYS, "value": "14"}),
    };
    {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::gate_op(s.read_conn(), &op, &to_hex(&owner_hex), true, &limits)
            .expect("Vlastník smie písať nastavenie (settings_update)");
    }
    let reader_hex = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let mut rows = s
            .read_conn()
            .prepare("SELECT public_key_hex, role FROM fin_member WHERE book_id = ?1")
            .unwrap();
        let found = rows
            .query_map([book_id.clone()], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .unwrap()
            .filter_map(|x| x.ok())
            .find(|(_, role)| role == "reader")
            .map(|(account, _)| account);
        found.unwrap_or_else(|| panic!("čitateľ musí byť v fin_member"))
    };
    {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let err = finance::gate_op(s.read_conn(), &op, &reader_hex, true, &limits)
            .expect_err("čitateľ nesmie písať nastavenie");
        assert!(
            err.reason.contains("not_manager"),
            "WS brána musí hlásiť not_manager (rovnako ako REST): {err:?}"
        );
    }
    // **Fail-closed WS:** neznáma kniha = `book_not_found`, nie tvarová chyba.
    let si = finance::FinOp {
        op_id: "33333333-3333-4333-8333-333333333333".to_string(),
        op_type: "book_setting_set".to_string(),
        book_id: "44444444-4444-4444-8444-444444444444".to_string(),
        ts: 1_750_000_000,
        by: to_hex(&owner_hex),
        expected_version: None,
        data: json!({"key": KEY_REMINDER_OVERDUE_DAYS, "value": "14"}),
    };
    {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let err = finance::gate_op(s.read_conn(), &si, &to_hex(&owner_hex), false, &limits)
            .expect_err("kniha, ktorá nie je, sa nedá nastaviť");
        assert!(
            err.reason.contains("book_not_found"),
            "WS brána hlási book_not_found, nie tvarovú chybu: {err:?}"
        );
    }
}

// --- 9. nastavenie nemení súčet -------------------------------------------

/// **`fin_setting` nie je v feede súčtu** (`compute_book_checksum`): súčet
/// je definícia obsahu, nie konfigurácie. Zmena prahu preto nesmie meniť
/// súčet — inak by každé prepnutie zneplatnilo cache a vyžadovalo bump
/// `FIN_PROJECTION_VERSION`, čo karta zakazuje.
#[tokio::test]
async fn wi278_zmena_nastavenia_nemení_checksum_súčtu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, _hex) = book(&app, &shared, "wi278-sucet").await;
    let invoice = make_invoice(&app, &owner, &book_id, "F-278-1").await;

    let pred = served_checksum(&app, &owner, &book_id).await;

    for (key, value) in [
        (KEY_REQUIRED_APPROVERS, "3"),
        (KEY_REQUIRED_OVER, "15000"),
        (KEY_REMINDER_OVERDUE_DAYS, "30"),
        (KEY_REMINDER_REPEAT_DAYS, "0"),
    ] {
        let (status, resp) = put_setting(&app, &owner, &book_id, key, value).await;
        assert_eq!(status, StatusCode::OK, "zápis {key}: {resp}");
        let po = served_checksum(&app, &owner, &book_id).await;
        assert_eq!(
            pred, po,
            "nastavenie {key}={value} NESMIE zmeniť súčet knihy (nie je v feede)"
        );
    }

    // **Kontrola, že súčet nie je konštanta:** obsah knihy sa mení a súčet
    // s ním — inak by predchádzajúci assert klamal (nemenný súčet čohokoľvek
    // by bol rovnaký aj pri zmene obsahu).
    let druha = make_invoice(&app, &owner, &book_id, "F-278-2").await;
    let po_obsahu = served_checksum(&app, &owner, &book_id).await;
    assert_ne!(
        pred, po_obsahu,
        "druhá faktúra MUSÍ zmeniť súčet (inak test nemeria nič): {invoice} vs {druha}"
    );

    // **Rebuild súčet potvrdí** — projekcia je stabilná aj po prehratí logu
    // s nastavením (precedent `f18g_rebuild_z_logu_s_prilohami_sedi…`).
    let rebuilt = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &book_id).expect("rebuild prebehne")
    };
    assert_eq!(
        rebuilt, po_obsahu,
        "projekcia po rebuildoch stabilná (nastavenie je mimo feedu)"
    );
}

// --- 10. nastavenie preží rebuild -----------------------------------------

/// Rebuild per kniha **maže a prehráva** všetky tabuľky — od WI 372
/// (rozhodnutie riaditeľa **#5799**) aj `fin_setting`. Hodnota nastavenia
/// aj tak prežila, lebo ju píše operácia `book_setting_set` a replay ju
/// dostaví z logu; práve to toto meno testu tvrdí a práve to sa meria.
/// Test meria **neprázdne**: tamper v `fin_invoice` musí po rebuildu
/// zmiznúť (dôkaz, že mazanie a prehranie skutočne prebehli) a oba riadky
/// `fin_setting` musia byť po rebuildu opäť na mieste s tou istou hodnotou.
#[tokio::test]
async fn wi278_nastavenie_prezí_rebuild() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner, _hex) = book(&app, &shared, "wi278-rebuild").await;
    let invoice = make_invoice(&app, &owner, &book_id, "F-278-R").await;

    let (status, resp) = put_setting(&app, &owner, &book_id, KEY_REQUIRED_APPROVERS, "3").await;
    assert_eq!(status, StatusCode::OK, "nastavenie pred rebuildom: {resp}");
    let (status, resp) = put_setting(&app, &owner, &book_id, KEY_REMINDER_OVERDUE_DAYS, "21").await;
    assert_eq!(status, StatusCode::OK, "druhý kľúč pred rebuildom: {resp}");

    let count_pred = setting_count(&shared, &book_id);
    let value_pred = setting_value(&shared, &book_id, KEY_REQUIRED_APPROVERS);
    assert_eq!(value_pred.as_deref(), Some("3"), "hodnota pred rebuildom");

    // **Dôkaz, že rebuild má čo mazať:** tamper mimo operácie. Súčet sa
    // počíta **živo** z projekcie (`GET …/books/{b}` → `book_checksum`),
    // preto tamper v súčte vidno — a práve to robí z rebuildu tvrdenie,
    // nie tautológiu: po prehratí logu sa súčet MUSÍ vrátiť na hodnotu
    // pred tamperom.
    let checksum_pred = served_checksum(&app, &owner, &book_id).await;
    tamper_invoice_note(&shared, &book_id, &invoice, "POZOR tamper mimo operacie");
    let tampered = q_text(
        &shared,
        "SELECT note FROM fin_invoice WHERE book_id = ?1 AND invoice_id = ?2",
        &[&book_id.to_string(), &invoice.to_string()],
    );
    assert_eq!(
        tampered.as_deref(),
        Some("POZOR tamper mimo operacie"),
        "tamper je v projekcii pred rebuildom"
    );
    // **Prečo tu nie je `assert_ne!` súčtu pred a po tamperi:** súčet sa
    // počíta pri čítaní a **cacheuje** sa na `fin_projection_meta`
    // (`book_checksum`, D-59 — pri zápise sa nepočíta). Tamper mimo
    // operácie neposunul `projection_version`, takže cache vráti starú
    // hodnotu. Tvrdiť tu, že tamper súčet vidno, by znamenalo tvrdiť
    // niečo o cache, nie o projekcii — a padalo by pri inom poradí volaní.
    // Dôkaz, že rebuild niečo prepočítava, je (a): tampernutá poznámka
    // po prehratí logu zmizne.

    let rebuilt = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &book_id).expect("rebuild prebehne")
    };

    // (a) **mazanie a prehranie skutočne prebehli:** tamper je preč,
    //     faktúra je opäť z logu.
    let po_rebuild = q_text(
        &shared,
        "SELECT note FROM fin_invoice WHERE book_id = ?1 AND invoice_id = ?2",
        &[&book_id.to_string(), &invoice.to_string()],
    );
    assert_eq!(
        po_rebuild.as_deref(),
        Some("povodna poznamka"),
        "rebuild prepočítal faktúru z logu — tamper zmizol"
    );

    // (b) **nastavenie je po rebuilde opäť celé:** dva riadky, dve hodnoty.
    // Wipe ich vymazal (`finance.rs`, WI 372 #5799) a replay ich dostavil z
    // operácií `book_setting_set` — preto tu sedí rovnaký počet aj hodnoty.
    assert_eq!(
        setting_count(&shared, &book_id),
        count_pred,
        "rebuild musí obnoviť fin_setting z logu (mažie ju a replayuje book_setting_set, WI 372 #5799)"
    );
    assert_eq!(
        setting_value(&shared, &book_id, KEY_REQUIRED_APPROVERS).as_deref(),
        Some("3"),
        "hodnota politiky prežila rebuild"
    );
    assert_eq!(
        setting_value(&shared, &book_id, KEY_REMINDER_OVERDUE_DAYS).as_deref(),
        Some("21"),
        "hodnota upomienok prežila rebuild"
    );

    // (c) **Čítanie po rebuildu vidí tú istú hodnotu** tou istou funkciou
    //     ako pred ním — nie echo, nie default.
    let p = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        expenses::policy_raw(s.read_conn(), &book_id).expect("politika po rebuildu čitateľná")
    };
    assert_eq!(p.required_approvers, 3, "po rebuildu platí zapísaná politika");
    let r = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        reminders::reminder_setting(s.read_conn(), &book_id).expect("upomienky po rebuildu čitateľné")
    };
    assert_eq!(r.overdue_days, 21, "po rebuildu platí zapísaný prah dní");

    // (d) **Súčet sa vrátil na hodnotu pred tamperom** — projekcia je
    //     derivát logu (D-35) a nastavenie do neho nevstupuje: rebuild
    //     prehrál aj `book_setting_set` operácie a súčet je ten istý.
    assert_eq!(
        rebuilt, checksum_pred,
        "rebuild z logu vrátil súčet pred tamperom (nastavenie nie je v feede)"
    );
    let served = served_checksum(&app, &owner, &book_id).await;
    assert_eq!(served, checksum_pred, "živá projekcia = rebuild");
}
