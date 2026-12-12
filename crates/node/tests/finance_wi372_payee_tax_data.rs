#![cfg(feature = "module-finance")]
//! **WI 372 (časť a):** daňové údaje oboch strán — príjemcov, nastavenia
//! knihy, validácia na jednom mieste a **snímka na faktúre v čase
//! vystavenia**. PDF dokladu je **mimo tohto rezu** (rozhodnutie riaditeľa
//! #5772: dva MR, (a) migrácia + zápis + validácia, (b) PDF).
//!
//! Karta: #5771 — vlastné daňové údaje idú do `fin_setting` (kľúče `book.*`,
//! **bez migrácie**), údaje protistrany do stĺpcov `fin_payee`. IČO = 8
//! číslic, IČ DPH = `SK` + 10 číslic alebo iný EU tvar (len tvar, žiadna
//! online kontrola), IBAN = mod-97 (ISO 13616). Neplatná hodnota → **menovitý
//! kód** + fixtúra. Prázdne údaje sa nikdy netlačia a nikdy sa nedopĺňajú
//! údajmi druhej strany.
//!
//! Čo tento súbor dokazuje (každé tvrdenie je **merané na tejto binárke**):
//! - REST zápis a čítanie štyroch daňových polí príjemcu (`POST/PUT
//!   /payees`, `GET /payees`);
//! - **menuje sa pole, nie prepravca:** `tax_ico_invalid`, `tax_dic_invalid`,
//!   `tax_ic_dph_invalid`, `tax_iban_invalid` (400) — rovnaké kódy pre
//!   príjemcu aj pre kľúče `book.*`;
//! - `null` = **vymaž**, `""` = neplatná hodnota (D-64: absencia nie je
//!   vymazanie a vymazanie musí byť vyslovené);
//! - preklep v kľúči ostáva hlasný (`deny_unknown_fields` nepovolilo);
//! - **snímka:** faktúra si po vystavení drží daňové údaje tak, ako vyzerali
//!   v čase vystavenia — zmena IČO príjemcu **ani nastavenia knihy** ju
//!   neprepíše (#5772 bod 2, test `wi372_snimka_sa_pri_zmene_stran_nemeni`);
//! - snímka **prežije rebuild z logu** (`fin_payee` je vo feede súčtu);
//! - `delivery_date` faktúry má vlastný menovitý kód `invoice_delivery_date`;
//! - **stráž feedu:** nové stĺpce sú skutočne v `checksum_feed` oboch tabúľ a
//!   `FIN_PROJECTION_VERSION` je preto 19 (D-35/D-59) — bez bumpu by táto
//!   binárka sčerveniela;
//! - **fixtúry D-74/D-127:** päť nových kódov má `contracts/finance/
//!   error_<kod>.json`, byte-exact so živou obálkou, a **píše ich tento test**.
//!
//! Vzor harnessu: `finance_wi262_invoices.rs` — pomôcky sú zámerne zhodné.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi262_invoices.rs`) -----------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi372-test-media")),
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
            Err(_) => {
                // **Merané, nie dekorácia:** časť telu nie je JSON (axum
                // rejection na `Json` extractore). Text vrátime ako hodnotu,
                // aby test mohol tvrdiť to, čo vidí, a nie to, čo čaká.
                Value::String(String::from_utf8_lossy(&bytes).to_string())
            }
        }
    };
    (status, json)
}

/// Deterministické semeno z názvu (FNV) — inak si dve knihy založia ten istý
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

fn payees_url(book_id: &str) -> String {
    format!("/m/finance/books/{book_id}/payees")
}

fn invoices_url(book_id: &str) -> String {
    format!("/m/finance/books/{book_id}/invoices")
}

fn settings_url(book_id: &str) -> String {
    format!("/m/finance/books/{book_id}/book-settings")
}

async fn make_payee(app: &axum::Router, token: &str, book_id: &str, body: Value) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &payees_url(book_id),
        Some(token),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "príjemca: {resp}");
    resp["payee_id"].as_str().unwrap().to_string()
}

/// Faktúra s položkou tak, ako ju posiela FE; `counterparty_id` je príjemca.
/// Súčet sedí: položky 2 × 50 000 = 100 000, `tax_minor` 20 000,
/// `amount_minor` 120 000 — inak odmietne doména (`invoice_sum_mismatch`) a
/// test by meral niečo iné, než chce.
fn invoice_body(number: &str, cp: &str) -> Value {
    json!({
        "kind": "issued",
        "number": number,
        "date": "2026-03-10",
        "counterparty_id": cp,
        "amount_minor": 120_000,
        "currency": "EUR",
        "tax_minor": 20_000,
        "note": "wi372",
        "items": [
            {"seq": 1, "description": "Konzultacia", "qty_x1000": 2_000, "unit_price_minor": 50_000}
        ]
    })
}

async fn make_invoice(app: &axum::Router, token: &str, book_id: &str, body: Value) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &invoices_url(book_id),
        Some(token),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "faktúra: {resp}");
    resp["invoice_id"].as_str().unwrap().to_string()
}

async fn get_invoice(app: &axum::Router, token: &str, book_id: &str, id: &str) -> Value {
    let (status, resp) = call(
        app,
        Method::GET,
        &format!("{}/{}", invoices_url(book_id), id),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "detail faktúry: {resp}");
    resp
}

async fn list_payees(app: &axum::Router, token: &str, book_id: &str) -> Vec<Value> {
    let (status, resp) = call(app, Method::GET, &payees_url(book_id), Some(token), None).await;
    assert_eq!(status, StatusCode::OK, "výpis príjemcov: {resp}");
    resp["items"].as_array().cloned().unwrap_or_default()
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

// --- golden mechanizmus fixtúr (D-127: fixtúru píše BE test, nikto ručne) --

fn contracts_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../contracts/finance")
        .canonicalize()
        .unwrap_or_else(|_| {
            let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/finance");
            std::fs::create_dir_all(&p).expect("create contracts/finance");
            p
        })
}

/// Vzor `write_or_compare` z `finance_wi188_error_fixtures.rs`: fixtúru
/// **generuje test** (`UPDATE_CONTRACTS=1`), inak sa porovnáva byte-exact.
fn write_or_compare(name: &str, got: &Value) {
    let path = contracts_dir().join(name);
    let want = serde_json::to_string_pretty(got).expect("pretty json") + "\n";
    if std::env::var("UPDATE_CONTRACTS").is_ok() {
        std::fs::write(&path, &want).expect("zapis fixture");
        return;
    }
    let old = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("chýba kontraktový fixture {} — spusti UPDATE_CONTRACTS=1", path.display()));
    assert_eq!(old, want, "kontrakt {} sa líši od fixtureu (ak je zmena zámer, prepíš fixtures a zosynchronizuj FE kópiu, D-81)", name);
}

/// Aliasuje premenlivé hodnoty (konkrétne zamietnuté hodnoty) na placeholder,
/// aby fixtúra nebola krehká na každý ďalší beh.
fn normalize_json(v: &Value, ids: &[(&str, &str)]) -> Value {
    let s = serde_json::to_string_pretty(v).expect("serializacia");
    let mut s = s;
    for (real, alias) in ids {
        s = s.replace(real, alias);
    }
    serde_json::from_str(&s).expect("normalizovany json je platny")
}

// ===========================================================================
// 1) zápis a čítanie daňových údajov príjemcu (REST)
// ===========================================================================

#[tokio::test]
async fn wi372_prijemca_zapis_a_ctenie_danovych_udajov() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi372-crud").await;

    let pid = make_payee(
        &app,
        &token,
        &book_id,
        json!({
            "name": "Firma s r. o.",
            "ico": "44047771",
            "dic": "2020440477",
            "ic_dph": "SK2020440477",
            "iban": "SK8411000000099700000006"
        }),
    )
    .await;

    // Čítanie: výpis vráti všetky štyri polia (nie len `name`).
    let items = list_payees(&app, &token, &book_id).await;
    assert_eq!(items.len(), 1, "jeden príjemca: {items:?}");
    assert_eq!(items[0]["ico"].as_str(), Some("44047771"), "{:?}", items[0]);
    assert_eq!(items[0]["dic"].as_str(), Some("2020440477"), "{:?}", items[0]);
    assert_eq!(items[0]["ic_dph"].as_str(), Some("SK2020440477"), "{:?}", items[0]);
    assert_eq!(
        items[0]["iban"].as_str(),
        Some("SK8411000000099700000006"),
        "{:?}",
        items[0]
    );

    // Projekcia, nie echo: stĺpce skutočne existujú a nesú hodnoty.
    assert_eq!(
        q_text(
            &shared,
            "SELECT ico FROM fin_payee WHERE book_id = ?1 AND payee_id = ?2",
            &[&book_id, &pid]
        ),
        Some("44047771".to_string()),
        "stĺpec `fin_payee.ico` nesie hodnotu"
    );

    // Absencia poľa = NULL, nie prázdny reťazec (D-64, #5771: prázdne sa
    // netlačí). Druhý príjemca bez daňových údajov.
    let pid2 = make_payee(&app, &token, &book_id, json!({"name": "Bez dani"})).await;
    for field in ["ico", "dic", "ic_dph", "iban"] {
        let sql = format!("SELECT {field} FROM fin_payee WHERE book_id = ?1 AND payee_id = ?2");
        assert_eq!(
            q_text(&shared, &sql, &[&book_id, &pid2]),
            None,
            "`{field}` je SQL NULL, nie ''"
        );
    }
    let items = list_payees(&app, &token, &book_id).await;
    let druhy = items.iter().find(|i| i["payee_id"] == json!(pid2)).unwrap();
    assert_eq!(druhy["ico"], Value::Null, "absencia sa vráti ako null: {druhy}");
}

// ===========================================================================
// 2) menovité kódy: menuje sa pole, nie prepravca
// ===========================================================================

#[tokio::test]
async fn wi372_zly_tvar_daneho_udaja_menuje_pole() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi372-kody").await;
    let url = payees_url(&book_id);

    // (pole, zamietnutá hodnota, očakávaný kód)
    let zle: [(&str, &str, &str); 4] = [
        ("ico", "1234567", "tax_ico_invalid"),
        ("dic", "2020440", "tax_dic_invalid"),
        ("ic_dph", "SK202044047", "tax_ic_dph_invalid"),
        ("iban", "SK8511000000099700000006", "tax_iban_invalid"),
    ];
    for (field, value, code) in zle {
        let body = json!({"name": format!("Zly {field}"), field: value});
        let (status, resp) = call(&app, Method::POST, &url, Some(&token), Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{field}={value}: {resp}");
        assert_eq!(resp["code"].as_str(), Some(code), "menovitý kód: {resp}");
        let error = resp["error"].as_str().unwrap_or_default();
        assert!(
            error.starts_with(&format!("{code}: {field}")),
            "kód menuje **pole**, nie prepravcu: {error:?}"
        );
        assert!(!error.contains("  "), "dvojmedzera = lomený format!: {error:?}");
    }

    // IBAN s medzerou a IBAN s nesúladom mod-97: **tá istá** hláška. Medzera
    // nie je ošetrená orezaním — ISO 13616 sa kontroluje nad celým reťazcom.
    let (status, resp) = call(
        &app,
        Method::POST,
        &url,
        Some(&token),
        Some(json!({"name": "Medzera", "iban": "SK84 1100 0000 0099 7000 0006"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{resp}");
    assert_eq!(resp["code"].as_str(), Some("tax_iban_invalid"), "{resp}");

    // Platná hodnota prijatá: kontrola nie je zamietavá default.
    let (status, resp) = call(
        &app,
        Method::POST,
        &url,
        Some(&token),
        Some(json!({"name": "Platna", "iban": "GB82WEST12345698765432", "ic_dph": "DE12345678"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "EU tvar IČ DPH a GB IBAN: {resp}");
}

#[tokio::test]
async fn wi372_null_vymaze_a_prazdny_retazec_je_neplatny() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi372-null").await;

    let pid = make_payee(
        &app,
        &token,
        &book_id,
        json!({"name": "Pretlaceny", "ico": "44047771", "iban": "SK8411000000099700000006"}),
    )
    .await;

    // `null` = vymaž (stĺpce sú voliteľné).
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("{url}/{pid}", url = payees_url(&book_id)),
        Some(&token),
        Some(json!({"ico": null})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "vymazanie null: {resp}");
    assert_eq!(
        q_text(
            &shared,
            "SELECT ico FROM fin_payee WHERE book_id = ?1 AND payee_id = ?2",
            &[&book_id, &pid]
        ),
        None,
        "`null` vymazal hodnotu na SQL NULL"
    );
    // IBAN sme neposlali → absencia nie je vymazanie (D-64).
    assert_eq!(
        q_text(
            &shared,
            "SELECT iban FROM fin_payee WHERE book_id = ?1 AND payee_id = ?2",
            &[&book_id, &pid]
        ),
        Some("SK8411000000099700000006".to_string()),
        "absencia kľúča nemaže"
    );

    // `""` nie je žiadosť o vymazanie: je to neplatná hodnota, hlasne.
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("{url}/{pid}", url = payees_url(&book_id)),
        Some(&token),
        Some(json!({"ico": ""})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "prázdny reťazec: {resp}");
    assert_eq!(resp["code"].as_str(), Some("tax_ico_invalid"), "{resp}");

    // Prázdny update bez čohokoľvek je hlasný no-op, nie tichý súhlas.
    // **Zmerané (nie novelita WI 372):** táto doménová správa nemá v
    // `REJECT_CODES` hlavičku (jej reťazec nezačína menom kódu), preto
    // `reject()` spadne na default **422 `rejected`**. Nové polia to
    // nemenia — mení sa len zoznam polí v správe, a ten testujeme.
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("{url}/{pid}", url = payees_url(&book_id)),
        Some(&token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "prázdny update: {resp}");
    assert_eq!(resp["code"].as_str(), Some("rejected"), "default mapovania: {resp}");
    let error = resp["error"].as_str().unwrap_or_default();
    for k in ["name", "active", "ico", "dic", "ic_dph", "iban"] {
        assert!(error.contains(k), "správa menuje všetky polia, chýba `{k}`: {error:?}");
    }
}

#[tokio::test]
async fn wi372_preklep_v_kluci_na_prijemcovi_zostava_hlasny() {
    // **Zmerané, nie očakávané:** `rest_payees.rs` používa `Json<T>` (nie
    // `CodedJson<T>`), takže `deny_unknown_fields` odpovie 422 s telom, ktoré
    // **nie je JSON** a neobsahuje kľúč `code`. Test pinuje skutočnosť a
    // zároveň povie, čo by malo platiť (WI 149): kod `unknown_field`.
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi372-unknown").await;

    let (status, resp) = call(
        &app,
        Method::POST,
        &payees_url(&book_id),
        Some(&token),
        Some(json!({"name": "Preklep", "ico2": "44047771"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "422: {resp}");
    let text = match &resp {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    assert!(
        text.contains("unknown field `ico2`"),
        "preklep musí zostať hlasný a menovať kľúč: {text}"
    );

    // Na úrovni operácie je to menovitý `unknown_field` (D-64) — to drží
    // aj pre nové kľúče: `expected_version` nepatrí do `data`.
    let obalka = |op_type: &str, data: Value| {
        json!({
            "op_id": "6f0e8400-e29b-41d4-a716-446655440001",
            "type": op_type,
            "book_id": "6f0e8400-e29b-41d4-a716-446655440000",
            "ts": 1_764_000_000_i64,
            "by": "0".repeat(64),
            "data": data,
        })
    };
    let e = finance::parse_op(
        &obalka(
            "payee_update",
            json!({"payee_id": "6f0e8400-e29b-41d4-a716-446655440002", "ico": "44047771", "expected_version": 3}),
        )
        .to_string(),
    )
    .expect_err("cudzí kľúč v `data` musí padnúť hlasne");
    assert!(e.reason.contains("unknown_field"), "{e:?}");

    // Nové kľúče sú naopak známe — inak by test len potvrdzoval, že
    // čokoľvek padá.
    finance::parse_op(
        &obalka(
            "payee_create",
            json!({
                "payee_id": "6f0e8400-e29b-41d4-a716-446655440003",
                "name": "Zname kluce",
                "ico": "44047771",
                "dic": "2020440477",
                "ic_dph": "SK2020440477",
                "iban": "SK8411000000099700000006"
            }),
        )
        .to_string(),
    )
    .expect("štyri daňové kľúče sú známe");
}

// ===========================================================================
// 3) daňové údaje knihy: kľúče `book.*` cez book-settings REST
// ===========================================================================

#[tokio::test]
async fn wi372_kniha_danove_udaje_slovna_zasoba_10_a_effektivna_hodnota() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi372-book").await;
    let url = settings_url(&book_id);

    // GET vypíše **celú** zásobu: 6 numerických + 4 daňové = 10.
    let (status, resp) = call(&app, Method::GET, &url, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "čítanie nastavenia: {resp}");
    assert_eq!(resp["count"], 10, "zásoba má 10 kľúčov: {resp}");
    let polozky = resp["settings"].as_array().cloned().unwrap_or_default();
    let ico = polozky.iter().find(|i| i["key"] == json!("book.ico")).expect("book.ico je v zásobe");
    assert_eq!(ico["set"], false, "zatiaľ nenastavené: {ico}");
    // **Daňový kľúč nemá default:** efektívna hodnota je uložená alebo null.
    assert_eq!(ico["effective"], Value::Null, "žiadny default: {ico}");

    // Zápis: manager (Vlastník) smie.
    let (status, resp) = call(
        &app,
        Method::PUT,
        &url,
        Some(&token),
        Some(json!({"key": "book.ico", "value": "44047771"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "zápis book.ico: {resp}");

    let (status, resp) = call(&app, Method::GET, &url, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    let ico = resp["settings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["key"] == json!("book.ico"))
        .unwrap();
    assert_eq!(ico["set"], true, "nastavené: {ico}");
    assert_eq!(ico["value"], json!("44047771"), "uložená hodnota: {ico}");
    assert_eq!(ico["effective"], json!("44047771"), "efektívna = uložená: {ico}");

    // **Ten istý kód ako pri príjemcovi:** pravidlo rozhoduje tá istá funkcia
    // (D-37), preto kódy nemajú dve mená podľa prepravcu.
    for (key, value, code) in [
        ("book.ico", "12", "tax_ico_invalid"),
        ("book.dic", "!", "tax_dic_invalid"),
        ("book.ic_dph", "SK123", "tax_ic_dph_invalid"),
        ("book.iban", "SK8511000000099700000006", "tax_iban_invalid"),
    ] {
        let (status, resp) = call(
            &app,
            Method::PUT,
            &url,
            Some(&token),
            Some(json!({"key": key, "value": value})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{key}={value}: {resp}");
        assert_eq!(resp["code"].as_str(), Some(code), "{resp}");
    }

    // Numerické kľúče si naďalej držia svoj kód — dispatch nesmie zamieňať
    // triedy hodnôt (textová hodnota na číselnom kľúči ≠ daňový kód).
    let (status, resp) = call(
        &app,
        Method::PUT,
        &url,
        Some(&token),
        Some(json!({"key": "reminder.overdue_days", "value": "SK8411000000099700000006"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "text na numerickom kľúči: {resp}");
    assert_eq!(
        resp["code"].as_str(),
        Some("reminder_days_invalid"),
        "kód patrí doméne kľúča: {resp}"
    );
}

// ===========================================================================
// 4) snímka na faktúre: v čase vystavenia, nemení sa, prežije rebuild
// ===========================================================================

#[tokio::test]
async fn wi372_snimka_sa_pri_zmene_stran_nemeni() {
    // **#5772 bod 2 (test, ktorý si riaditeľ vyžiadal):** zmena IČO príjemcu
    // po vystavení nesmie prepísať to, čo faktúra hovorí o druhej strane.
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi372-snimka").await;

    // Kniha má daňové údaje **až po** vystavení — snímka musí ostať null.
    let pid = make_payee(
        &app,
        &token,
        &book_id,
        json!({"name": "Povodna", "ico": "11111111", "dic": "1111111111", "iban": "SK8411000000099700000006"}),
    )
    .await;
    let iid = make_invoice(&app, &token, &book_id, invoice_body("FA-2026-0372", &pid)).await;

    let faktura = get_invoice(&app, &token, &book_id, &iid).await;
    assert_eq!(faktura["counterparty_ico"].as_str(), Some("11111111"), "{faktura}");
    assert_eq!(faktura["counterparty_dic"].as_str(), Some("1111111111"), "{faktura}");
    assert_eq!(
        faktura["counterparty_iban"].as_str(),
        Some("SK8411000000099700000006"),
        "{faktura}"
    );
    assert_eq!(faktura["counterparty_ic_dph"], Value::Null, "nenastavený údaj je null, nie ''");
    assert_eq!(faktura["book_ico"], Value::Null, "kniha vtedy IČO nemala: {faktura}");

    // 1) zmena príjemcu **po** vystavení
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("{url}/{pid}", url = payees_url(&book_id)),
        Some(&token),
        Some(json!({"ico": "22222222", "iban": null})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "zmena príjemcu: {resp}");

    // 2) nastavenie knihy **po** vystavení
    let (status, resp) = call(
        &app,
        Method::PUT,
        &settings_url(&book_id),
        Some(&token),
        Some(json!({"key": "book.ico", "value": "99999999"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "book.ico nastavené: {resp}");

    // Snímka **nesmie** odrážať súčasný stav.
    let po = get_invoice(&app, &token, &book_id, &iid).await;
    assert_eq!(
        po["counterparty_ico"].as_str(),
        Some("11111111"),
        "IČO druhej strany na faktúre je to, čo platilo pri vystavení"
    );
    assert_eq!(
        po["counterparty_iban"].as_str(),
        Some("SK8411000000099700000006"),
        "vymazanie IBAN u príjemcu nemaže snímku"
    );
    assert_eq!(po["book_ico"], Value::Null, "knižná snímka sa nedopĺňa spätne");

    // A živý príjemca ukazuje novú hodnotu — dve pravdy na dvoch miestach,
    // každá na tom svojom (súčasný stav vs. doklad).
    let items = list_payees(&app, &token, &book_id).await;
    assert_eq!(items[0]["ico"].as_str(), Some("22222222"), "{:?}", items[0]);
    assert_eq!(items[0]["iban"], Value::Null, "vymazané u príjemcu: {:?}", items[0]);

    // Nová faktúra už novú hodnotu dostane: snímka je **čas vystavenia**,
    // nie zamrznutá prvá verzia.
    let iid2 = make_invoice(&app, &token, &book_id, invoice_body("FA-2026-0373", &pid)).await;
    let nova = get_invoice(&app, &token, &book_id, &iid2).await;
    assert_eq!(nova["counterparty_ico"].as_str(), Some("22222222"), "{nova}");
    assert_eq!(nova["book_ico"].as_str(), Some("99999999"), "{nova}");
}

#[tokio::test]
async fn wi372_snimka_prezije_rebuild() {
    // Rebuild je **prepočet z logu** (D-35), nie prepis dát. Snímka musí
    // zostať tá istá a súčet knihy sa musí rovnať živému — práve preto idú
    // nové stĺpce do feedu (`checksum_feed`), inak by súčet o obsahu
    // nič nevyhlásil.
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi372-rebuild").await;

    let pid = make_payee(
        &app,
        &token,
        &book_id,
        json!({"name": "Rebuild", "ico": "33333333", "ic_dph": "SK1234567890"}),
    )
    .await;
    let iid = make_invoice(&app, &token, &book_id, invoice_body("FA-2026-0374", &pid)).await;
    let pred = get_invoice(&app, &token, &book_id, &iid).await;

    let zivy = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &book_id).expect("súčet živej projekcie")
    };
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &book_id).expect("rebuild");
    }
    let rebuilt = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &book_id).expect("súčet po rebuilde")
    };
    assert_eq!(rebuilt, zivy, "rebuild sa musí rovnať živej projekcii aj so snímkou");

    let po = get_invoice(&app, &token, &book_id, &iid).await;
    assert_eq!(po["counterparty_ico"], pred["counterparty_ico"], "snímka po rebuildu: {po}");
    assert_eq!(po["counterparty_ic_dph"], pred["counterparty_ic_dph"], "{po}");
    assert_eq!(po["counterparty_ico"].as_str(), Some("33333333"), "{po}");
}

// ===========================================================================
// 5) delivery_date faktúry
// ===========================================================================

#[tokio::test]
async fn wi372_delivery_date_tvar_a_vlastny_kod() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi372-delivery").await;
    let pid = make_payee(&app, &token, &book_id, json!({"name": "Dodavatelska"})).await;

    let mut body = invoice_body("FA-2026-0375", &pid);
    body["delivery_date"] = json!("2026-03-18");
    let iid = make_invoice(&app, &token, &book_id, body).await;
    let f = get_invoice(&app, &token, &book_id, &iid).await;
    assert_eq!(f["delivery_date"].as_str(), Some("2026-03-18"), "{f}");

    // Zlý tvar → **vlastný** menovitý kód, nie `invoice_date`.
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("{url}/{iid}", url = invoices_url(&book_id)),
        Some(&token),
        Some(json!({"delivery_date": "18.03.2026"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "zly datum: {resp}");
    assert_eq!(resp["code"].as_str(), Some("invoice_delivery_date"), "{resp}");

    // `null` vymaže (stĺpec je voliteľný, rovnako ako `due_date`).
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("{url}/{iid}", url = invoices_url(&book_id)),
        Some(&token),
        Some(json!({"delivery_date": null})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "vymazanie: {resp}");
    let f = get_invoice(&app, &token, &book_id, &iid).await;
    assert_eq!(f["delivery_date"], Value::Null, "{f}");

    // Preklep v kľúči faktúry: `Json<Value>` + zoznam povolených kľúčov,
    // teda hlasný `unknown_field` (422) — neznámy kľúč sa nesmie stať
    // tichým no-opom ani novým stĺpcom.
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("{url}/{iid}", url = invoices_url(&book_id)),
        Some(&token),
        Some(json!({"delivery_datee": "2026-03-18"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "cudzí kľúč: {resp}");
    assert_eq!(resp["code"].as_str(), Some("unknown_field"), "{resp}");
}

// ===========================================================================
// 6) stráž feedu a verzie projekcie (D-35/D-59)
// ===========================================================================

/// Konštantné tvrdenie patrí do `const` bloku — praskne pri kompilácii, nie
/// za behu. Ak niekdo pridá stĺpec do feedu a **nezdvihne** verziu (alebo
/// naopak), táto binárka nesčervenie len priamo, ale ani pri kompilácii.
const _: () = assert!(
    finance::FIN_PROJECTION_VERSION == 21,
    "WI 372 (časť a) dvíha FIN_PROJECTION_VERSION 18 -> 19, lebo nové stĺpce \
     `fin_payee` a `fin_invoice` idú do feedu súčtu oboch tabúľ (D-35/D-59); \
     hodnotu 20 priniesol až WI 532 (nový feed fin_expense_attachment, D-35)"
);

#[tokio::test]
async fn wi372_feed_obsahuje_nove_stlpce_a_projekcia_19() {
    // Zdrojová stráž (rovnaký vzor ako `wi338_log_nieje_v_feede_suctu`):
    // select feedu musí niesť nové stĺpce. Bez nich by rebuild dal rovnaký
    // súčet pre knihu so snímkou aj bez nej — teda súčet, ktorý o obsahu
    // nič nevyhlasuje.
    //
    // Zdroj sa normalizuje (spojenie riadkov pomocou `\\` + medzery): select
    // je v ZDROJI zalomený a stráž má chytiť zoznam stĺpcov, nie formátovanie.
    let normal = |src: &str| -> String {
        src.replace('\\', " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    let payees_src = normal(include_str!("../src/modules/finance/payees.rs"));
    let invoices_src = normal(include_str!("../src/modules/finance/invoices.rs"));

    let kuse_payee = "SELECT payee_id, name, active, created_at, version, ico, dic, ic_dph, iban FROM fin_payee";
    assert!(
        payees_src.contains(kuse_payee),
        "`payees::checksum_feed` musí hashovať aj daňové stĺpce: {kuse_payee}"
    );
    // Dva kusy, nie jeden: `delivery_date` + knižná snímka a snímka
    // protistrany. Normalizácia je rovnaká ako pri zdroji — select je v
    // ZDROJI zalomený a stráž má chytiť zoznam stĺpcov, nie formátovanie.
    for kus in [
        "delivery_date, book_ico, book_dic, book_ic_dph, book_iban,",
        "counterparty_ico, counterparty_dic, counterparty_ic_dph, counterparty_iban FROM fin_invoice",
    ] {
        assert!(
            invoices_src.contains(kus),
            "`invoices::checksum_feed` musí hashovať `{kus}`"
        );
    }

    // Verzia sedí k zmene definície súčtu (D-59): bump je **jedna** hodnota
    // pre obe tabule, lebo obe zmeny idú v tom istom reze. Hodnoty 20/27/28 už
    // priniesli neskoršie karty (WI 532: feed fin_expense_attachment; V27; WI 536: V28
    // fin_expense_reminder_log — mimo feedu, projekcia ostáva 20).
    assert_eq!(finance::FIN_PROJECTION_VERSION, 21);
    assert_eq!(finance::FIN_SCHEMA_VERSION, 31);
}

// ===========================================================================
// 7) fixtúry nových kódov (D-74 / D-127) — píše ich tento test
// ===========================================================================

/// Päť nových kódov má fixtúru byte-exact so živou obálkou. **Poradie:**
/// najprv golden zápis (`UPDATE_CONTRACTS=1`), potom byte-exact čítanie
/// z disku — inak by stráž bránila regenerácii, ktorú je test povinný písať
/// (WI 327).
#[tokio::test]
async fn wi372_fixtury_novych_kodov_drzia_zivu_odpoved() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi372-fixtury").await;

    // (subor, cesta, telo, placeholder-hodnota, alias, kód)
    let pripady: [(&str, &str, Value, &str, &str, &str); 5] = [
        (
            "error_tax_ico_invalid.json",
            "payee",
            json!({"name": "Fixtura ICO", "ico": "12"}),
            "12",
            "<ico>",
            "tax_ico_invalid",
        ),
        (
            "error_tax_dic_invalid.json",
            "payee",
            json!({"name": "Fixtura DIC", "dic": "2020440"}),
            "2020440",
            "<dic>",
            "tax_dic_invalid",
        ),
        (
            "error_tax_ic_dph_invalid.json",
            "payee",
            json!({"name": "Fixtura ICDPH", "ic_dph": "SK123"}),
            "SK123",
            "<ic_dph>",
            "tax_ic_dph_invalid",
        ),
        (
            "error_tax_iban_invalid.json",
            "payee",
            json!({"name": "Fixtura IBAN", "iban": "SK8511000000099700000006"}),
            "SK8511000000099700000006",
            "<iban>",
            "tax_iban_invalid",
        ),
        (
            "error_invoice_delivery_date.json",
            "invoice",
            json!({"delivery_date": "18.03.2026"}),
            "18.03.2026",
            "<delivery_date>",
            "invoice_delivery_date",
        ),
    ];

    for (subor, prepravca, telo, _real, alias, kod) in pripady {
        let (status, body) = if prepravca == "payee" {
            call(
                &app,
                Method::POST,
                &payees_url(&book_id),
                Some(&token),
                Some(telo),
            )
            .await
        } else {
            // faktúra: vytvor príjemca, potom PUT na faktúre s zlým dátumom
            let pid = make_payee(&app, &token, &book_id, json!({"name": "Fixtura odberatel"})).await;
            let iid = make_invoice(
                &app,
                &token,
                &book_id,
                invoice_body("FA-2026-0376", &pid),
            )
            .await;
            call(
                &app,
                Method::PUT,
                &format!("{url}/{iid}", url = invoices_url(&book_id)),
                Some(&token),
                Some(telo),
            )
            .await
        };
        assert_eq!(status, StatusCode::BAD_REQUEST, "{subor}: {body}");
        assert_eq!(body["code"].as_str(), Some(kod), "kód obálky: {body}");

        // golden zápis (píše test, nikto ručne — D-127)
        write_or_compare(subor, &normalize_json(&body, &[(_real, alias)]));

        // byte-exact so živou obálkou: fixtúra opisuje TO, ČO klient dostane
        let fixtura = {
            let path = contracts_dir().join(subor);
            let raw = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path:?}: {e}"));
            serde_json::from_str::<Value>(&raw).unwrap_or_else(|e| panic!("{path:?}: {e}"))
        };
        assert_eq!(fixtura["code"].as_str(), Some(kod), "kód fixtúry: {fixtura}");
        let ocakavana = fixtura["error"]
            .as_str()
            .unwrap_or_default()
            .replace(alias, _real);
        let ziva = body["error"].as_str().unwrap_or_default();
        assert_eq!(ziva, ocakavana, "živá obálka sedí s fixtúrou po znak ({subor})");
        assert!(
            !ziva.starts_with("modul: "),
            "interná predpona sa nesmie vrátiť klientovi (D-127): {ziva:?}"
        );
        assert!(!ziva.contains("  "), "dvojmedzera v hláške (lomený format!): {ziva:?}");
    }
}

// ===========================================================================
// 7) DIČ: hranice tvaru podľa rozhodnutia riaditeľa #5794
// ===========================================================================

#[tokio::test]
async fn wi372_dic_hranica_poctu_znakov_a_medzera() {
    // **Rozhodnutie #5794 (A):** DIČ = 8 až 10 ASCII alfanumerických znakov bez
    // medzier. Dôvod riaditeľa: protistrany nie sú len slovenské (kniha už má
    // české kategórie), B by odmietlo české DIČ a C pridáva kontrolný algoritmus
    // bez precedensu — DIČ sa na faktúre len tlačí, nič sa ním nepáruje.
    // Podmienky #5794: 7 znakov padá, 8 a 10 prechádza, 11 znakov padá,
    // medzera vnútri padá. Existujúci validátor (`validate_dic`) to robí;
    // tento test uzatvára **hranice**, nie len jeden zamietnutý príklad.
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi372-dic-hranice").await;
    let url = payees_url(&book_id);

    // (hodnota, prečo je zamietnutá)
    let zle: [(&str, &str); 3] = [
        ("2020440", "7 znakov"),
        ("20204404771", "11 znakov"),
        ("20204 4047", "medzera vnútri (10 znakov, ale nie alfanumerický)"),
    ];
    for (value, dovod) in zle {
        let (status, resp) = call(
            &app,
            Method::POST,
            &url,
            Some(&token),
            Some(json!({"name": format!("DIC {dovod}"), "dic": value})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "dic={value} ({dovod}): {resp}");
        assert_eq!(resp["code"].as_str(), Some("tax_dic_invalid"), "{resp}");
    }

    // (hodnota, prečo prechádza) — 8 znakov je české DIČ, 10 je slovenské.
    let dobre: [(&str, &str); 2] = [("20204404", "8 znakov"), ("2020440477", "10 znakov")];
    for (value, dovod) in dobre {
        let (status, resp) = call(
            &app,
            Method::POST,
            &url,
            Some(&token),
            Some(json!({"name": format!("DIC {dovod}"), "dic": value})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "dic={value} ({dovod}): {resp}");
        // `POST /payees` vracia len `{op_id, payee_id}` — hodnotu treba
        // prečítať späť, inak by test tvrdil niečo, čo REST nedáva.
        let pid = resp["payee_id"].as_str().unwrap_or_default().to_string();
        let polozka = list_payees(&app, &token, &book_id)
            .await
            .into_iter()
            .find(|i| i["payee_id"] == json!(pid))
            .unwrap_or_else(|| panic!("príjemca {pid} nie je v zozname: {resp}"));
        assert_eq!(polozka["dic"].as_str(), Some(value), "{polozka}");
    }
}

// ===========================================================================
// 8) snímka a rebuild: chronologický replay drží hodnotu z času vystavenia
// ===========================================================================

#[tokio::test]
async fn wi372_snimka_neprepise_rebuild_po_zmene_nastavenia_knihy() {
    // Karta #5772: „neskoršia zmena adresára nesmie prepísať vystavenú faktúru".
    // `wi372_snimka_prezije_rebuild` mení **protistranu** (wipe ju maže, replay ju
    // stavia v poradí logu). Toto meria **stranu knihy**, ktorá je iná: wipe
    // `fin_setting` **nemaže** (`finance.rs`, rebuild wipe má `fin_account`,
    // `fin_transaction`, `fin_payee`, `fin_invoice`, …, ale nie `fin_setting`),
    // takže do replaya vstupuje finálna hodnota kľúča. Rozhoduje druhá
    // skutočnosť: `book_setting_set` je **operácia v logu** a replay je
    // chronologický — skôr než sa replayuje `invoice_create`, replay nastaví
    // `fin_setting` na hodnotu z času vystavenia.
    //
    // Test tvrdí **obe** veci, lebo bez tej druhej by nevylúčil, že replay
    // nastavenia vôbec zahodil: (i) snímka na faktúre ostáva historická,
    // (ii) živé `book.ico` je po rebuilde finálna hodnota.
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi372-rebuild-knihu").await;
    let url = settings_url(&book_id);

    let (status, resp) = call(
        &app,
        Method::PUT,
        &url,
        Some(&token),
        Some(json!({"key": "book.ico", "value": "11111111"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "book.ico=11111111: {resp}");

    let pid = make_payee(
        &app,
        &token,
        &book_id,
        json!({"name": "Rebuild knihy", "ico": "33333333"}),
    )
    .await;
    let iid = make_invoice(&app, &token, &book_id, invoice_body("FA-2026-0375", &pid)).await;
    let pred = get_invoice(&app, &token, &book_id, &iid).await;
    assert_eq!(pred["book_ico"].as_str(), Some("11111111"), "{pred}");
    assert_eq!(pred["counterparty_ico"].as_str(), Some("33333333"), "{pred}");

    // nastavenie knihy **po** vystavení
    let (status, resp) = call(
        &app,
        Method::PUT,
        &url,
        Some(&token),
        Some(json!({"key": "book.ico", "value": "99999999"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "book.ico=99999999: {resp}");

    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &book_id).expect("rebuild");
    }

    // (i) snímka je historická — rebuild ju neprepísal finálnou hodnotou
    let po = get_invoice(&app, &token, &book_id, &iid).await;
    assert_eq!(
        po["book_ico"].as_str(),
        Some("11111111"),
        "rebuild prepísal snímku knihy finálnou hodnotou: {po}"
    );
    assert_eq!(po["counterparty_ico"].as_str(), Some("33333333"), "{po}");

    // (ii) živé nastavenie je finálna hodnota — replay ho nezahodil
    let (status, resp) = call(&app, Method::GET, &url, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    let polozky = resp["settings"].as_array().cloned().unwrap_or_default();
    let ico = polozky
        .iter()
        .find(|r| r["key"].as_str() == Some("book.ico"))
        .unwrap_or_else(|| panic!("book.ico nie je v nastaveniach: {resp}"));
    assert_eq!(
        ico["effective"].as_str(),
        Some("99999999"),
        "živé book.ico po rebuilde: {ico}"
    );
}

// ===========================================================================
// 9) migrácia V26 na **reálnom súbore** (nie in-memory)
// ===========================================================================

/// V popise MR 130!277 som priznal medzeru: migrácia sa overovala len na
/// in-memory úložni. Tento test ju uzatvára a meria tri veci, ktoré in-memory
/// test merať nemôže:
/// 1. rebrík **1..=25** na súbore, potom V26 nad ním — teda skutočný upgrade
///    existujúcej inštalácie, nie vytvorenie od nuly;
/// 2. **starý riadok prežije** a nové stĺpce sú v ňom SQL `NULL`, nie `''`
///    (inak by starí príjemcovia dostali prázdny IČO a validácia by im ho
///    zamietla pri každom ďalšom zápise);
/// 3. **druhé otvorenie toho istého súboru** je idempotentné — rebrík sa
///    neaplikuje znova a počet stĺpcov sa nezdvojnásobí (`ALTER TABLE …
///    ADD COLUMN` bez strážby by pri druhom behu zlyhal, alebo horšie, pridal
///    duplikát).
#[test]
fn wi372_migracia_v26_na_realnom_subore_a_druhy_otvorenie() {
    use myhsn_core::modules::{Module as _, ModuleMigration};

    fn stlpce(conn: &rusqlite::Connection, tabula: &str) -> Vec<String> {
        let sql = format!("PRAGMA table_info({tabula})");
        let mut st = conn.prepare(&sql).expect("PRAGMA table_info");
        let rows = st
            .query_map([], |r| r.get::<_, String>(1))
            .expect("čítať stĺpce")
            .collect::<Result<Vec<_>, _>>()
            .expect("riadky stĺpcov");
        rows
    }

    let dir = std::env::temp_dir().join(format!("myhsn-wi372-file-db-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dočasný adresár");
    let path = dir.join("myhsn.db");
    let _ = std::fs::remove_file(&path);

    // --- (1) inštalácia na V25: binárka, ktorá pozná len 25 -----------------
    let v25: Vec<ModuleMigration> = finance::FINANCE
        .migrations()
        .into_iter()
        .filter(|m| m.version <= 25)
        .collect();
    assert_eq!(v25.len(), 25, "rebrík 1..=25 musí byť súvislý (D-62)");
    {
        let mut store = Store::open(&path).expect("otvoriť súbor s DB");
        let got = store
            .apply_module_migrations(finance::FINANCE.id(), 25, &v25)
            .expect("rebrík 1..=25");
        assert_eq!(got, 25, "hlava schémy po rebríku 1..=25");
        // DDL `fin_payee` na V25 má práve šesť stĺpcov — starý riadok vložíme
        // nimi, lebo inak by sme testovali prázdnu tabuľu.
        store
            .module_conn()
            .execute_batch(
                "INSERT INTO fin_payee (payee_id, book_id, name, active, created_at, version)
                 VALUES ('p-stary', 'b-stary', 'Stary prijemca', 1, 1700000000, 1);",
            )
            .expect("vložiť starý riadok na V25");
        assert_eq!(
            stlpce(store.module_conn(), "fin_payee").len(),
            6,
            "na V25 má `fin_payee` šesť stĺpcov"
        );
    }

    // --- (2) upgrade na V26 nad existujúcim súborom -------------------------
    {
        let mut store = Store::open(&path).expect("otvoriť ten istý súbor");
        let got = store
            .apply_module_migrations(
                finance::FINANCE.id(),
                finance::FIN_SCHEMA_VERSION,
                &finance::FINANCE.migrations(),
            )
            .expect("V26 nad V25");
        // Hlava je **aktuálna** hlava schémy: táto karta meria V26, ale
        // rebrík už obsahuje aj neskoršie migrácie (WI 532: V27) a
        // `apply_module_migrations` aplikuje všetko do hlavy.
        assert_eq!(
            got,
            finance::FIN_SCHEMA_VERSION,
            "hlava schémy po V26 (+ neskorší rebrík, naposledy WI 532: V27)"
        );

        let payee = stlpce(store.module_conn(), "fin_payee");
        for k in ["ico", "dic", "ic_dph", "iban"] {
            assert!(payee.iter().any(|c| c == k), "`fin_payee` postráda `{k}`: {payee:?}");
        }
        assert_eq!(payee.len(), 10, "6 + 4 stĺpce: {payee:?}");

        let inv = stlpce(store.module_conn(), "fin_invoice");
        for k in [
            "delivery_date",
            "book_ico",
            "book_dic",
            "book_ic_dph",
            "book_iban",
            "counterparty_ico",
            "counterparty_dic",
            "counterparty_ic_dph",
            "counterparty_iban",
        ] {
            assert!(inv.iter().any(|c| c == k), "`fin_invoice` postráda `{k}`");
        }

        // (2b) starý riadok prežil a nové stĺpce sú NULL, nie prázdný reťazec
        let (name, ico): (String, Option<String>) = store
            .module_conn()
            .query_row(
                "SELECT name, ico FROM fin_payee WHERE payee_id = 'p-stary'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .expect("starý riadok musí existovať aj po migrácii");
        assert_eq!(name, "Stary prijemca", "migrácia neprepísala meno");
        assert_eq!(ico, None, "nový stĺpec je SQL NULL, nie ''");
    }

    // --- (3) tretie otvorenie: idempotencia --------------------------------
    {
        let mut store = Store::open(&path).expect("tretie otvorenie");
        let got = store
            .apply_module_migrations(
                finance::FINANCE.id(),
                finance::FIN_SCHEMA_VERSION,
                &finance::FINANCE.migrations(),
            )
            .expect("druhý beh rebríka");
        // Druhý beh nesmie dvihnúť hlavu **za** aktuálnu hlavičku rebríka
        // (27 od WI 532) — idempotencia znamená „sa nezmení“, nie „26“.
        assert_eq!(got, finance::FIN_SCHEMA_VERSION, "druhý beh nesmie dvihnúť hlavu");
        assert_eq!(
            stlpce(store.module_conn(), "fin_payee").len(),
            10,
            "druhý beh nesmie pridať duplikáty stĺpcov"
        );
        assert_eq!(
            store
                .module_schema_rows(finance::FINANCE.id())
                .expect("riadky rebríka")
                .iter()
                .filter(|(_, state)| state == "applied")
                .count(),
            finance::FIN_SCHEMA_VERSION as usize,
            "rebrík musí mať presne FIN_SCHEMA_VERSION aplikovaných verzií, nie N+N"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

// ===========================================================================
// 10) #5799: kľúč **ešte nenastavený** pri vystavení, nastavený neskôr
// ===========================================================================

/// **Rozhodnutie #5799.** Predchádzajúci test menil **existujúci** kľúč. Toto je
/// druhá strana mince: pri vystavení `book.ico` vôbec nebol nastavený a až potom
/// ho niekto nastaví. Hypotéza riaditeľa: keďže wipe `fin_setting` nemaže, pri
/// replayi `invoice_create` už v tabuľke stojí finálna hodnota a snímka by
/// dostala IČO, ktoré pri vystavení neexistovalo — čo je presne porušenie vety
/// z #5772.
///
/// Test tvrdí **tri** veci naraz, lebo každá vylúči inú chybu:
/// - snímka `book_ico` ostáva **NULL** aj po rebuilde (historická absencia),
/// - snímka protistrany ostáva nedotknutá (rebuild nič nestratil),
/// - živé `book.ico` je po rebuilde finálna hodnota (replay nastavenia **nezahodil**
///   — inak by prvá časka bola pravdivá len náhodou, lebo nastavenie vôbec neexistuje).
#[tokio::test]
async fn wi372_snimka_bez_nastavenia_ostane_prazdna_po_rebuilde() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi372-rebuild-bez-ico").await;
    let url = settings_url(&book_id);

    // (1) faktúra **bez** `book.ico` — kľúč nikdy nastavený nebol
    let pid = make_payee(
        &app,
        &token,
        &book_id,
        json!({"name": "Protistrana bez IČa knihy", "ico": "33333333"}),
    )
    .await;
    let iid = make_invoice(&app, &token, &book_id, invoice_body("FA-2026-0376", &pid)).await;
    let pred = get_invoice(&app, &token, &book_id, &iid).await;
    assert_eq!(pred["book_ico"], Value::Null, "pri vystavení kľúč nie je: {pred}");
    assert_eq!(pred["counterparty_ico"].as_str(), Some("33333333"), "{pred}");

    // (2) kľúč sa nastaví **až po** vystavení
    let (status, resp) = call(
        &app,
        Method::PUT,
        &url,
        Some(&token),
        Some(json!({"key": "book.ico", "value": "99999999"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "book.ico=99999999 až po vystavení: {resp}");

    // (3) rebuild z logu
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::rebuild_projection(&mut s, &book_id).expect("rebuild");
    }

    // snímka nesmie dostať IČO, ktoré pri vystavení neexistovalo
    let po = get_invoice(&app, &token, &book_id, &iid).await;
    assert_eq!(
        po["book_ico"],
        Value::Null,
        "rebuild doplnil do snímky IČO, ktoré pri vystavení neexistovalo: {po}"
    );
    assert_eq!(po["counterparty_ico"].as_str(), Some("33333333"), "{po}");

    // živé nastavenie je finálne — prvá časka nie je pravdivá len náhodou
    let (status, resp) = call(&app, Method::GET, &url, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    let polozky = resp["settings"].as_array().cloned().unwrap_or_default();
    let ico = polozky
        .iter()
        .find(|r| r["key"].as_str() == Some("book.ico"))
        .unwrap_or_else(|| panic!("book.ico nie je v nastaveniach po rebuilde: {resp}"));
    assert_eq!(
        ico["effective"].as_str(),
        Some("99999999"),
        "živé book.ico po rebuilde: {ico}"
    );
}
