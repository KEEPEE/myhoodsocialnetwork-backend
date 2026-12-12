#![cfg(feature = "module-finance")]
//! **WI 207 (trieda follow-upu WI 203, rozhodnutie riaditeľa #2495):**
//! audit **ne-člena** na všetkých čítacích routách knihy, ktoré doteraz
//! test ne-člena **nemali** — transactions list + `{t}`, categories list +
//! `{c}/aggregate`, payees list + search, tags, fields, field-values, plans,
//! attachments list, accounts `{a}` + balance.
//!
//! **WI 208 (doplnok rozhodnutia riaditeľa #2495):** rozhodnutie počítalo
//! **13** rout, ale audit bolo o jednu rutu podhodnotený —
//! `GET /m/finance/books/{b}/transactions/{t}/attachments` nemala test
//! ne-člena **nikde** (f18g rieši len 403 `media_foreign`, wi193 len
//! `attachments/backup/{id}`). Pridaním do matice je audit kompletný na
//! **14** routách a stráž nižšie drží, že sa rut z matice znova nestratí.
//!
//! **WI 220 (audit nariadený riaditeľom #2494, 27.11.):** inventúra všetkých
//! 24 čítacích rout `books/{b}` v `ROUTES` overila, že 14 v matici + 7
//! "majú inde" skutočne sedia (každý súbor obsahuje `book_not_found`
//! assertion), ale **`GET …/transactions/report/build`** (WI 66, merge
//! 27.11. 13:38) prišiel PO audit a test ne-člena nemal nikde. Pridaním do
//! matice je audit kompletný na **15** routách.
//!
//! Kontrakt, ktorý test uzatvára (overený v `finance.rs::require_member`):
//! autentizovaný **ne-člen** dostane **404 `book_not_found`** — kniha je pre
//! cudzinca neviditeľná; uzol **netecie existenciu** (403 by ju potvrdil).
//! Kontrola členom na tej istej routie nesmie vrátiť `book_not_found` — inak
//! by 404 pre cudzinca bola fiktívna (routa by vôbec neexistovala).
//!
//! Routy, ktoré test ne-člena už majú inde, sa tu **neopakujú** (pozri
//! `finance_f18a` books/settings/members, `finance_f18c` accounts list,
//! `finance_backup_f18p` backup/{id}, `finance_wi61_budgets_read` budgets,
//! `finance_wi64_dashboard` dashboard, `finance_wi65_report` report,
//! `finance_wi193_att_restore_library` attachments/backup/{id}).
//!
//! Test-only, žiadna produkčná zmena, žiadna migrácia.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use node::api::SharedStore;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (vzor `finance_wi64_dashboard.rs`) -----------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi207-test-media")),
        node::calls::CallsState::off(shared.clone()),
        &node::cors::HttpConfig::default(),
        std::sync::Arc::new(node::roles::AuthConfig::default()),
        node::modules::ModulesConfig::default(),
        std::sync::Arc::new(node::caps::CreateGate::new(node::caps::ChannelsConfig::default())),
    )
}

const DUMMY_PHC: &str = "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHRzYWx0c2ExMg$c2lnbmlnLXNpZ25pZ2wtc2lnbmlnbC1zaWduaWdsLXNpZ25pZ2w";

fn now() -> u64 {
    std::time::UNIX_EPOCH
        .elapsed()
        .unwrap()
        .as_secs()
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
    (acc.id, to_hex_local(&token))
}

fn to_hex_local(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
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
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|e| panic!("nie JSON pre {method} {path}: {e}"))
    };
    (status, json)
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
    assert_eq!(status, StatusCode::CREATED, "kniha sa má vytvoriť: {resp}");
    (
        resp["book"]["book_id"].as_str().unwrap().to_string(),
        token,
    )
}

// ---------------------------------------------------------------------------
// audit: každá čítacia routa bez testu ne-člena — cudzinec 404 book_not_found,
// člen **nie** book_not_found (404 nesmie byť fikcia)
// ---------------------------------------------------------------------------

/// `(prípona cesty, popis)` — prípony za `…/books/{b}`. Parametrické routy
/// používajú neexistujúce UUID: pre ne-člena rozhoduje **brána členstva**
/// (404 `book_not_found`), pre člena až potom lookup (iný kód/200).
const CITACIE_ROUTY: &[(&str, &str)] = &[
    ("/transactions", "zoznam transakcií"),
    (
        "/transactions/550e8400-e29b-41d4-a716-446655440001",
        "detail transakcie",
    ),
    // **WI 208:** prílohy transakcie — routa v `ROUTES` (finance.rs:780),
    // handler `list_attachments_for_tx` volá `require_member` **pred**
    // lookupom, teda ne-člen rozhoduje brána členstva (404
    // `book_not_found`), člen sa dostane na keyset sken (200 aj pre
    // neexistujúce `{t}` — zoznam je prázdny, nie fikcia).
    (
        "/transactions/550e8400-e29b-41d4-a716-446655440004/attachments",
        "prílohy transakcie",
    ),
    ("/categories", "zoznam kategórií"),
    (
        "/categories/550e8400-e29b-41d4-a716-446655440002/aggregate",
        "agregácia kategórie",
    ),
    ("/payees", "zoznam príjemcov"),
    ("/payees/search?q=x", "hľadanie príjemcu"),
    ("/tags", "štítky"),
    ("/fields", "vlastné polia"),
    ("/field-values", "hodnoty polí"),
    ("/plans", "plány"),
    ("/attachments", "prílohy knihy"),
    (
        "/accounts/550e8400-e29b-41d4-a716-446655440003",
        "detail účtu",
    ),
    (
        "/accounts/550e8400-e29b-41d4-a716-446655440003/balance",
        "zostatok účtu",
    ),
    // **WI 220 (audit nariadený riaditeľom #2494):** `report/build` (WI 66)
    // bol mergnutý 27.11. 13:38 — PO WI 207/208 auditom. Brána je
    // `require_member` pred akýmkoľvek lookupom (rest_report_builder.rs),
    // takže ne-člen rozhoduje brána členstva (404 `book_not_found`) — presne
    // tvar, ktorý matica testuje. Kým nebol v matici, nová čítacia routa
    // existovala bez testu ne-člena; stráž nižšie teraz drží 15.
    ("/transactions/report/build?group_by=month", "report builder"),
];

/// **Stráž (WI 208, rozšírená WI 220):** matica auditu musí mať presne **15**
/// čítacích rout. Rozhodnutie riaditeľa #2495 počítalo 13 a bolo o jednu rutu
/// podhodnotené (`GET …/transactions/{t}/attachments` bez testu ne-člena
/// nikde); WI 220 (audit nariadený riaditeľom #2494) pridáva `report/build`,
/// ktorý bol mergnutý až po audite. Klesnutie počtu = niekto rut z auditu
/// stratil; nárast bez nariadenia riaditeľa = matica sa mení bez jeho vedomia.
#[test]
fn wi220_straz_matica_auditu_ma_15_citacich_rout() {
    assert_eq!(
        CITACIE_ROUTY.len(),
        15,
        "audit čítacích rout knihy má 15 položiek (WI 207: 13 + WI 208: attachments transakcie + WI 220: report/build)"
    );
    assert!(
        CITACIE_ROUTY
            .iter()
            .any(|(suffix, _)| suffix.starts_with("/transactions/")
                && suffix.ends_with("/attachments")),
        "rut GET …/books/{{b}}/transactions/{{t}}/attachments musí ostať v matici auditu (WI 208)"
    );
    assert!(
        CITACIE_ROUTY
            .iter()
            .any(|(suffix, _)| suffix.starts_with("/transactions/report/build")),
        "rut GET …/books/{{b}}/transactions/report/build musí ostať v matici auditu (WI 220)"
    );
}

#[tokio::test]
async fn wi207_neclen_dostane_book_not_found_na_vsetkych_citacich_routach() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner_token) = book(&app, &shared, "audit-neclen").await;
    let (_acc, foreign_token) = make_session(&shared, "cudzinec-207", &[&seed_for("cudzinec-207")]);

    for (suffix, label) in CITACIE_ROUTY {
        let path = format!("/m/finance/books/{book_id}{suffix}");

        // 1) ne-člen: 404 book_not_found — brána členstva rozhoduje pred lookupom
        let (status, body) = call(&app, Method::GET, &path, Some(&foreign_token), None).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "ne-člen, {label} ({path}): {body}"
        );
        assert_eq!(
            body["code"].as_str(),
            Some("book_not_found"),
            "ne-člen, {label} ({path}) — kód musí byť book_not_found (netečie existenciu): {body}"
        );

        // 2) člen: tá istá routa NESMIE vrátiť book_not_found — inak by 404
        //    vyššie bola fiktívna (routa neexistuje, nie o členstve)
        let (mstatus, mbody) = call(&app, Method::GET, &path, Some(&owner_token), None).await;
        assert_ne!(
            mbody["code"].as_str(),
            Some("book_not_found"),
            "člen, {label} ({path}) — routa existuje, 404 nesmie prísť od brány členstva: {mbody}"
        );
        // člen buď 200, alebo vecná chyba (txn/category/account_not_found),
        // nikdy 401/403 (routy sú Authenticated, člen je volajúci)
        assert!(
            mstatus == StatusCode::OK
                || mstatus == StatusCode::NOT_FOUND
                || mstatus == StatusCode::BAD_REQUEST,
            "člen, {label} ({path}): neočakávaný status {mstatus}: {mbody}"
        );
    }
}

/// Kontrola, že routy skutočne slúžia data členovi (nie sú to prázdné
/// 404 fikcie): zoznamy v prázdnej knihe vracajú 200 s prázdnu množinu.
#[tokio::test]
async fn wi207_clen_cita_zoznamy_prazdnej_knihy() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, owner_token) = book(&app, &shared, "audit-clen").await;

    for suffix in [
        "/transactions",
        "/categories",
        "/payees",
        "/tags",
        "/fields",
        "/plans",
        "/attachments",
        // WI 208: aj prílohy neexistujúcej transakcie sú pre člena
        // 200 s prázdnu množinou — keyset sken bez riadkov, nie 404
        "/transactions/550e8400-e29b-41d4-a716-446655440004/attachments",
        // WI 220: builder v prázdnej knihe = 200 s prázdnu `groups`
        // (truncated false), nie fikcia — s povinným `group_by`
        "/transactions/report/build?group_by=month",
    ] {
        let path = format!("/m/finance/books/{book_id}{suffix}");
        let (status, body) = call(&app, Method::GET, &path, Some(&owner_token), None).await;
        assert_eq!(status, StatusCode::OK, "člen, prázdna kniha ({path}): {body}");
    }

    // `field-values` má vlastný validátor: vyžaduje `entity_id` (kód
    // `entity_id_required`, 400) — brána členstva prešla, ide o vecnú
    // validáciu, nie o fikciu routy
    let path = format!("/m/finance/books/{book_id}/field-values");
    let (status, body) = call(&app, Method::GET, &path, Some(&owner_token), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "field-values bez entity_id: {body}");
    assert_eq!(body["code"].as_str(), Some("entity_id_required"), "{body}");
}
