#![cfg(feature = "module-finance")]
//! **F20.1 rez 1 (WI 262):** faktúry vydané a prijaté — migrácia V17
//! (docasné číslo), operácie `invoice_create`/`invoice_update`, REST
//! `GET|POST /m/finance/books/{b}/invoices` a `GET|PUT …/{id}`.
//!
//! Karta: faktúra je **doklad**, nie pohyb peňazí — preto vlastná tabuľka a
//! vlastné operácie, nie further `txn_create`. Peniaze sú **i64 minor
//! units** (D-35), nikdy float.
//!
//! Čo tento súbor dokazuje:
//! - **ladder (D-62):** verzie migrácií sú súvislé `1..=FIN_SCHEMA_VERSION`,
//!   V17 je aplikovaná, tabuľky existujú s počtom stĺpcov podľa karty a sú
//!   **STRICT** (TEXT v INTEGER stĺpci SQLite odmietne — dôkaz, že sumy sa
//!   nedajú uložiť ako reťazec);
//! - happy path: položky prejdú perzistenciou, `seq` je poradie na doklade a
//!   unikátny index `(book_id, invoice_id, seq)` stráži kolíziu aj pri
//!   priamomápise do projekcie — teda aj keby niekto obišiel operácie;
//! - **D-35:** i64 suma, ktorá je za presnosťou `f64`, sa vráti **presne**;
//! - číslo dokladu je unikátne **bez ohľadu na veľkosť písmen** (409
//!   `invoice_number_exists`) a po koši sa uvoľní (D-09: koš je stav);
//! - referencia na odberateľa: 404 `counterparty_not_found`; referencia na
//!   kategóriu v položke: 404 `category_not_found` (tá istá brána ako pri
//!   transakcii, D-37);
//! - kolízia `seq` a prázdny zoznam položiek sú **400** `invoice_item_seq`
//!   (tvar dopytu, nie konflikt so stavom knihy — D-126);
//! - `kind` je nemenný (409 `invoice_kind_immutable`);
//! - koš a obnova (F18c): `trashed_on` nastaviť/vymazať, editácia v koši
//!   409 `invoice_trashed`, obnova `trashed_on: null`;
//! - parciálny update: `null` vymaže voliteľný stĺpec, `null` na NOT NULL
//!   stĺpec je 400 (`invoice_amount`);
//! - matica rolí (D-37): Účtovník **zapisuje**, Člen **nie** (403
//!   `not_member`), Čitateľ **číta** (200) ale nezapisuje (403);
//! - `ROUTES` a `REST_RIGHTS` obsahujú práve tieto cesty (presný súpis, nie
//!   `contains`; od WI 340 je ich päť — vrátane PDF),
//! - keyset stránkovanie `(date, invoice_id)` DESC bez prekryvu strán,
//!   filter `kind` a `q` (číslo **alebo** názov odberateľa).
//!
//! Vzor harnessu: `finance_wi124_payees.rs` — pomôcky sú zámerne identické
//! (integračné testy zdieľajú crate, jeden spôsob, ako sa k ruletám pristupuje).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::modules::{Module, RestRight};
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi124_payees.rs`) ----------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi262-test-media")),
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
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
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

/// Deterministické semeno z názvu — inak si dve knihy založia ten istý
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

/// `(book_id, token)` — Vlastník knihy. `template: empty`: faktúra
/// **nepotrebuje účet** (je to doklad, nie pohyb peňazí), a práve to je
/// dôvod, prečo je faktúra samostatná entita.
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
    (resp["book"]["book_id"].as_str().unwrap().to_string(), token)
}

fn q_i64(shared: &SharedStore, sql: &str, p: &[&dyn rusqlite::ToSql]) -> i64 {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(sql, p, |r| r.get(0))
        .unwrap_or_else(|e| panic!("dotaz {sql}: {e}"))
}

/// Textový stĺpec, ktorý rozlíši **SQL NULL** od **žiadny riadok**.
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

// --- pomôcky pre faktúry ---------------------------------------------------

fn invoices_url(book_id: &str) -> String {
    format!("/m/finance/books/{book_id}/invoices")
}

/// Vytvor príjemcu RESTom a vráti jeho `payee_id`. Odberateľ faktúry je
/// **tou istou entitou** ako príjemca transakcie — jedna pravda o tom, kto
/// je druhá strana (D-37).
async fn make_payee(app: &axum::Router, token: &str, book_id: &str, name: &str) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/payees"),
        Some(token),
        Some(json!({"name": name})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prijemca {name}: {body}");
    body["payee_id"].as_str().unwrap().to_string()
}

/// Úplné telo faktúry tak, ako ho posiela FE: `item_id` **bez** — uzol ho
/// doplní (D-35: ID nesie operácia, nie klient).
fn invoice_body(number: &str, date: &str, cp: &str) -> Value {
    json!({
        "kind": "issued",
        "number": number,
        "date": date,
        "due_date": "2026-02-15",
        "counterparty_id": cp,
        "amount_minor": 121_000,
        "currency": "EUR",
        "tax_minor": 20_000,
        "note": "splatnost do 15 dni",
        "items": [
            {"seq": 1, "description": "Konzultacia 2h", "qty_x1000": 2_000, "unit_price_minor": 50_000},
            {"seq": 2, "description": "Naklady", "qty_x1000": 1_000, "unit_price_minor": 1_000},
        ]
    })
}

async fn make_invoice(
    app: &axum::Router,
    token: &str,
    url: &str,
    body: Value,
) -> (StatusCode, Value) {
    call(app, Method::POST, url, Some(token), Some(body)).await
}

/// Vytvor faktúru a vráti jej `invoice_id` (pádne s telom odpovede, ak to
/// nie je 201 — testy potom nemusia opakovať assert).
async fn invoice_id_of(app: &axum::Router, token: &str, url: &str, body: Value) -> String {
    let (status, resp) = make_invoice(app, token, url, body).await;
    assert_eq!(status, StatusCode::CREATED, "faktura: {resp}");
    resp["invoice_id"].as_str().unwrap().to_string()
}

// --- migrácia --------------------------------------------------------------

/// **Ladder (D-62) + V17 + STRICT.** Dve veci, ktoré sa lámu pri každom
/// ďalšom reze, tu držia spolu: súvislosť verzií a to, že V17 skutočne
/// vytvorila obe tabuľky so správnym počtom stĺpcov.
#[tokio::test]
async fn ladder_v16_a_tabulky_strict() {
    let shared = store();
    let app = router_with(shared.clone());
    let (_book_id, _token) = book(&app, &shared, "wi262-migracia").await;

    let versions: Vec<i64> = finance::FINANCE
        .migrations()
        .iter()
        .map(|m| m.version)
        .collect();
    let expected: Vec<i64> = (1..=finance::FIN_SCHEMA_VERSION).collect();
    assert_eq!(
        versions,
        expected,
        "ladder musí byť súvislý 1..={} (D-62): {versions:?}",
        finance::FIN_SCHEMA_VERSION
    );
    // Konštantné tvrdenie patrí do `const` bloku: vyhodnotí sa pri
    // kompilácii a nie je to test, ktorý nemože zlyhať.
    const _: () = assert!(
        finance::FIN_SCHEMA_VERSION >= 16,
        "deklarácia nesmie zaostať za aplikovanou V17 (faktúry)"
    );

    let applied = q_i64(
        &shared,
        "SELECT COUNT(*) FROM module_schema WHERE module_id = 'finance' AND version = 16 AND state = 'applied'",
        &[],
    );
    assert_eq!(applied, 1, "migrácia V17 (faktúry) musí byť aplikovaná");

    // **WI 372 (časť a):** `fin_invoice` má po migrácii V26 **21** stĺpcov —
    // 12 z DDL karty F20.1 plus `delivery_date` a 8 stĺpcov snímky daňových
    // údajov oboch strán (#5772, variant A rozšírený). Pôvodné číslo 12 bolo
    // merané na DDL karty a platilo do V25; nechávame ho tu zdokumentované,
    // lebo práve ono je dôkaz, že sa počet zmenil **o 9** a nie o inú hodnotu.
    // `fin_invoice_item` sa V26 nedotýka — ostáva 8.
    for (t, want) in [("fin_invoice", 21i64), ("fin_invoice_item", 8)] {
        let cols = q_i64(
            &shared,
            "SELECT COUNT(*) FROM pragma_table_info(?1)",
            &[&t.to_string()],
        );
        assert_eq!(cols, want, "{t} musí mať {want} stĺpcov (karta F20.1)");
    }

    // **STRICT:** SQLite odmietne TEXT v INTEGER stĺpci — dôkaz, že sumy sa
    // nedajú uložiť ako reťazec (D-35).
    let strict = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute(
                "INSERT INTO fin_invoice (book_id,invoice_id,kind,number,date,amount_minor,currency) \
                 VALUES ('b','i','issued','X','2026-01-01','tri','EUR')",
                [],
            )
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default()
    };
    assert!(
        strict.contains("INTEGER"),
        "STRICT tabuľka musela odmietnuť TEXT v INTEGER stĺpci, prišlo: {strict}"
    );

    // Unikátne indexy z karty: **dva** parciálne na číslo dokladu (M1 nález
    // #3237 — kind-split) a `seq` položky. Starý kind-agnostický
    // `(book_id, number)` nesmie ostať: vydané a prijaté doklad so tým istým
    // číslom si nesmú zabrať číslo a dve prijaté od rôznych odberateľov nie
    // sú kolízia.
    for name in ["fin_invoice_number_issued", "fin_invoice_number_received"] {
        let uniq = q_i64(
            &shared,
            "SELECT COUNT(*) FROM pragma_index_list('fin_invoice') WHERE \"unique\" = 1 AND name = ?1",
            &[&name.to_string()],
        );
        assert_eq!(uniq, 1, "unikátny index na číslo dokladu ({name}) chýba");
    }
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='fin_invoice_number'",
            &[]
        ),
        0,
        "starý kind-agnostický index `fin_invoice_number` musí byť preč (M1 #3237)"
    );
    // Parciálna podmienka je súčasťou kontraktu: bez `kind` vo WHERE by
    // druh v kľúči bol dekorácia a bez `trashed_on IS NULL` by koš
    // číslo neuvoľnil (D-09).
    let idx_ddl = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let mut stmt = s
            .read_conn()
            .prepare("SELECT sql FROM sqlite_master WHERE type='index' AND tbl_name='fin_invoice'")
            .unwrap();
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .flatten()
            .collect::<Vec<String>>();
        rows.join("\n")
    };
    for needle in [
        "fin_invoice_number_issued ON fin_invoice (book_id, kind, number) WHERE trashed_on IS NULL AND kind = 'issued'",
        "fin_invoice_number_received ON fin_invoice (book_id, kind, counterparty_id, number) WHERE trashed_on IS NULL AND kind = 'received'",
    ] {
        assert!(
            idx_ddl.contains(needle),
            "index DDL neobsahuje \"{needle}\":\n{idx_ddl}"
        );
    }
    // **Tabuľkový CHECK (M1 #3237):** `received` bez odberateľa je zakázaný
    // už v DDL. Nie je okrasný — v unikátnom indexi SQLite sa `NULL`
    // nezhoduje nikdy, takže riadok `received` bez odberateľa by unikátnosť
    // obišiel úplne.
    let table_ddl = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.read_conn()
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type='table' AND name='fin_invoice'",
                [],
                |r| r.get::<_, String>(0),
            )
            .unwrap()
    };
    assert!(
        table_ddl
            .contains("(kind = 'issued') OR (kind = 'received' AND counterparty_id IS NOT NULL)"),
        "tabuľkový CHECK pre `received` + odberateľ chýba: {table_ddl}"
    );
    let uniq_seq = q_i64(
        &shared,
        "SELECT COUNT(*) FROM pragma_index_list('fin_invoice_item') WHERE \"unique\" = 1 AND name = 'fin_invoice_item_seq'",
        &[],
    );
    assert_eq!(uniq_seq, 1, "unikátny index na seq položky chýba");
}

// --- happy path ------------------------------------------------------------

/// **Položky prejdú perzistenciou** a `seq` je poradie na doklade. Unikátny
/// index `(book_id, invoice_id, seq)` stráži kolíziu aj pri **priamom**ápise
/// do projekcie — operácie sa dajú obísť, index nie.
#[tokio::test]
async fn happy_path_polozky_a_seq_index() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi262-happy").await;
    let url = invoices_url(&book_id);
    let cp = make_payee(&app, &token, &book_id, "Coffeina s.r.o.").await;

    let (status, resp) = make_invoice(
        &app,
        &token,
        &url,
        invoice_body("FA-2026-0001", "2026-01-15", &cp),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "faktura: {resp}");
    let id = resp["invoice_id"].as_str().unwrap().to_string();
    assert_eq!(resp["invoice"]["number"], json!("FA-2026-0001"));
    assert_eq!(resp["invoice"]["kind"], json!("issued"));
    assert_eq!(
        resp["invoice"]["counterparty_name"],
        json!("Coffeina s.r.o."),
        "UI potrebuje meno odberateľa, nie len ID"
    );
    assert_eq!(resp["invoice"]["items"].as_array().unwrap().len(), 2);
    assert!(resp["op_id"].is_string(), "ack nesie op_id: {resp}");

    // Detail: položky zoradené podľa `seq`, nie podľa vkladania.
    let (status, d) = call(
        &app,
        Method::GET,
        &format!("{url}/{id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "detail: {d}");
    let seqs: Vec<i64> = d["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["seq"].as_i64().unwrap())
        .collect();
    assert_eq!(seqs, vec![1, 2], "polozky maju byt zoradene po seq: {d}");
    assert_eq!(d["items"][0]["description"], json!("Konzultacia 2h"));
    assert_eq!(
        d["items"][0]["item_id"].as_str().unwrap().len(),
        36,
        "item_id doplnil uzol, nie klient"
    );

    // **D-35:** suma je i64 minor units a vracia sa **presne** — táto
    // hodnota je za presnosťou `f64` (2^53); float by ju pokazil.
    // **M1 #3237:** aj tento doklad má odberateľa a položku, ktorej súčet
    // sedí presne (1.000 × 9 007 199 254 740 993 = 9 007 199 254 740 993) —
    // invariant súčtu platí aj mimo presnosť floatu, aritmetika je i64/i128.
    let big = json!({
        "kind": "received",
        "number": "FA-2026-BIG",
        "date": "2026-01-16",
        "counterparty_id": cp,
        "amount_minor": 9_007_199_254_740_993i64,
        "currency": "EUR",
        "items": [
            {"seq": 1, "description": "Velky doklad", "qty_x1000": 1_000, "unit_price_minor": 9_007_199_254_740_993i64}
        ]
    });
    let id_big = invoice_id_of(&app, &token, &url, big).await;
    let (_s, d) = call(
        &app,
        Method::GET,
        &format!("{url}/{id_big}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(
        d["amount_minor"],
        json!("9007199254740993"),
        "suma sa nesmie za round-tripom zmenit (D-35): {d}"
    );

    // Projekcia: tri riadky položiek (2 + 1), dve faktúry.
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_invoice_item WHERE book_id = ?1",
            &[&book_id]
        ),
        3,
        "polozky musia byt v projekcii"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_invoice WHERE book_id = ?1",
            &[&book_id]
        ),
        2
    );

    // Unikátny `seq` index pri priamomápise.
    let dup = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute(
                "INSERT INTO fin_invoice_item (book_id,invoice_id,item_id,seq,description,qty_x1000,unit_price_minor) \
                 VALUES (?1,?2,'item-dup',1,'duplicitna polozka',1000,100)",
                rusqlite::params![book_id, id],
            )
            .is_err()
    };
    assert!(
        dup,
        "unikátny index (book_id, invoice_id, seq) musel odmietnuť duplicitný seq"
    );
}

// --- číslo dokladu ---------------------------------------------------------

/// **Číslo je unikátne bez ohľadu na veľkosť písmen** (index na
/// `lower(number)` s `WHERE trashed_on IS NULL`) a kolízia je konflikt so
/// stavom knihy → 409 (D-126). Karta: `invoice_number_exists`.
#[tokio::test]
async fn cislo_unikatne_bez_velkosti_pismen() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi262-number").await;
    let url = invoices_url(&book_id);
    let cp = make_payee(&app, &token, &book_id, "ACME").await;

    let _ = invoice_id_of(
        &app,
        &token,
        &url,
        invoice_body("FA-2026-A1", "2026-01-15", &cp),
    )
    .await;

    let (status, resp) = make_invoice(
        &app,
        &token,
        &url,
        invoice_body("FA-2026-A1", "2026-01-16", &cp),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "presná duplicita: {resp}");
    assert_eq!(
        resp["code"].as_str(),
        Some("invoice_number_exists"),
        "{resp}"
    );

    let (status, resp) = make_invoice(
        &app,
        &token,
        &url,
        invoice_body("fa-2026-a1", "2026-01-17", &cp),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "veľkosť písmen nerozhoduje: {resp}"
    );
    assert_eq!(
        resp["code"].as_str(),
        Some("invoice_number_exists"),
        "{resp}"
    );

    // Iná kniha tú istú voľnosť má — unikátnosť je **per kniha**.
    let (b2, t2) = book(&app, &shared, "wi262-number-b").await;
    let cp2 = make_payee(&app, &t2, &b2, "ACME").await;
    let (status, resp) = make_invoice(
        &app,
        &t2,
        &invoices_url(&b2),
        invoice_body("FA-2026-A1", "2026-01-15", &cp2),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "druhá kniha: {resp}");
}

/// **D-09:** vyhodenie nie je zmazanie — číslo sa uvoľní, lebo unikátny
/// index platí len pre `trashed_on IS NULL`. Nová faktúra s tou istou voľbou
/// prejde; stará zostáva v projekcii.
#[tokio::test]
async fn cislo_sa_uvolni_po_kosi() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi262-trash-number").await;
    let url = invoices_url(&book_id);
    let cp = make_payee(&app, &token, &book_id, "ACME").await;

    let id = invoice_id_of(
        &app,
        &token,
        &url,
        invoice_body("FA-2026-0007", "2026-01-15", &cp),
    )
    .await;
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("{url}/{id}"),
        Some(&token),
        Some(json!({"trashed_on": "2026-02-01"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "vyhodenie: {resp}");

    let (status, resp) = make_invoice(
        &app,
        &token,
        &url,
        invoice_body("FA-2026-0007", "2026-03-01", &cp),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "číslo po koši musí byť voľné (D-36): {resp}"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_invoice WHERE book_id = ?1 AND number = 'FA-2026-0007'",
            &[&book_id]
        ),
        2,
        "vyhodená faktúra nesmie byť zmazaná (D-36)"
    );
}

// --- referencie ------------------------------------------------------------

/// Referencia na odberateľa, ktorý v knihe nie je: **404**
/// `counterparty_not_found` (D-126: existencia referencie, nie tvar).
#[tokio::test]
async fn counterparty_neexistuje_je_404() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi262-cp").await;
    let url = invoices_url(&book_id);

    let body = json!({
        "kind": "issued",
        "number": "FA-2026-0100",
        "date": "2026-01-15",
        "counterparty_id": "6f0e8400-e29b-41d4-a716-446655440077",
        "amount_minor": 1_000,
        "currency": "EUR"
    });
    let (status, resp) = make_invoice(&app, &token, &url, body).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "odberateľ: {resp}");
    assert_eq!(
        resp["code"].as_str(),
        Some("counterparty_not_found"),
        "{resp}"
    );
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_invoice WHERE book_id = ?1",
            &[&book_id]
        ),
        0,
        "odmietnutý zápis nesmie nechať riadok"
    );
}

/// Referencia z položky na neexistujúcu kategóriu: 404 `category_not_found`
/// — **tá istá brána** ako pri transakcii (`categories::check_category_ids`),
/// nie duplikát pravidla (D-37).
#[tokio::test]
async fn polozka_s_neexistujucou_kategoriou_je_404() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi262-cat").await;
    let url = invoices_url(&book_id);

    let body = json!({
        "kind": "issued",
        "number": "FA-2026-0101",
        "date": "2026-01-15",
        "amount_minor": 1_000,
        "currency": "EUR",
        "items": [{
            "seq": 1,
            "description": "Sluzba",
            "qty_x1000": 1_000,
            "unit_price_minor": 1_000,
            "category_id": "6f0e8400-e29b-41d4-a716-446655440077"
        }]
    });
    let (status, resp) = make_invoice(&app, &token, &url, body).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "kategória: {resp}");
    assert_eq!(resp["code"].as_str(), Some("category_not_found"), "{resp}");
}

// --- tvar dopytu -----------------------------------------------------------

/// `seq` sa v položkách nesmie opakovať a prázdny zoznam nie je faktúra.
/// Oboje je **tvar dopytu** → 400 `invoice_item_seq` (D-126), nie konflikt
/// so stavom knihy. `qty_x1000` smie byť záporný (vrátenie, dobropis),
/// `unit_price_minor` nie.
#[tokio::test]
async fn seq_kolizia_a_prazdne_items_su_400() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi262-seq").await;
    let url = invoices_url(&book_id);

    let dup = json!({
        "kind": "issued",
        "number": "FA-2026-0200",
        "date": "2026-01-15",
        "amount_minor": 1_000,
        "currency": "EUR",
        "items": [
            {"seq": 1, "description": "A", "qty_x1000": 1_000, "unit_price_minor": 500},
            {"seq": 1, "description": "B", "qty_x1000": 1_000, "unit_price_minor": 500}
        ]
    });
    let (status, resp) = make_invoice(&app, &token, &url, dup).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "duplicitný seq: {resp}");
    assert_eq!(resp["code"].as_str(), Some("invoice_item_seq"), "{resp}");

    let empty = json!({
        "kind": "issued",
        "number": "FA-2026-0201",
        "date": "2026-01-15",
        "amount_minor": 1_000,
        "currency": "EUR",
        "items": []
    });
    let (status, resp) = make_invoice(&app, &token, &url, empty).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "prázdne items: {resp}");
    assert_eq!(resp["code"].as_str(), Some("invoice_item_seq"), "{resp}");

    let neg_qty = json!({
        "kind": "issued",
        "number": "FA-2026-0202",
        "date": "2026-01-15",
        "amount_minor": -1_000,
        "currency": "EUR",
        "items": [{"seq": 1, "description": "Vratenie", "qty_x1000": -1_000, "unit_price_minor": 1_000}]
    });
    let (status, resp) = make_invoice(&app, &token, &url, neg_qty).await;
    assert_eq!(status, StatusCode::CREATED, "záporný qty: {resp}");

    let neg_price = json!({
        "kind": "issued",
        "number": "FA-2026-0203",
        "date": "2026-01-15",
        "amount_minor": 1_000,
        "currency": "EUR",
        "items": [{"seq": 1, "description": "Spatna cena", "qty_x1000": 1_000, "unit_price_minor": -1}]
    });
    let (status, resp) = make_invoice(&app, &token, &url, neg_price).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "záporná cena: {resp}");
    assert_eq!(resp["code"].as_str(), Some("invoice_items"), "{resp}");
}

/// **Nulová suma** nie je faktúra (karta: `amount_minor` je nenulová) a
/// `null` na NOT NULL stĺpci nie je vymazanie — je to zlý dopyt (D-64).
#[tokio::test]
async fn suma_nula_a_null_na_amount_su_400() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi262-amount").await;
    let url = invoices_url(&book_id);

    let zero = json!({"kind": "issued", "number": "FA-2026-0300", "date": "2026-01-15", "amount_minor": 0, "currency": "EUR"});
    let (status, resp) = make_invoice(&app, &token, &url, zero).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "nulová suma: {resp}");
    assert_eq!(resp["code"].as_str(), Some("invoice_amount"), "{resp}");

    let id = invoice_id_of(
        &app,
        &token,
        &url,
        // **M1 #3237:** položka, ktorej súčet sedí so sumou — inak by sem
        // zabludil `invoice_sum_mismatch` a test by nemeril `invoice_amount`.
        json!({"kind": "issued", "number": "FA-2026-0301", "date": "2026-01-15", "amount_minor": 5_000, "currency": "EUR",
               "items": [{"seq": 1, "description": "Polozka", "qty_x1000": 1_000, "unit_price_minor": 5_000}]}),
    )
    .await;
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("{url}/{id}"),
        Some(&token),
        Some(json!({"amount_minor": null})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "null na NOT NULL: {resp}");
    assert_eq!(resp["code"].as_str(), Some("invoice_amount"), "{resp}");
}

// --- nemennosť a koš -------------------------------------------------------

/// `kind` je nemenný: faktúra buď je, alebo nie je vydaná. Zmena by prepísala
/// minulosť dokladu → 409 `invoice_kind_immutable` (rovnaká abeceda ako
/// `type_immutable` pri účtoch). Potvrdenie tej istej hodnoty nie je zmena.
#[tokio::test]
async fn kind_je_nemenny() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi262-kind").await;
    let url = invoices_url(&book_id);
    let cp = make_payee(&app, &token, &book_id, "ACME").await;

    let id = invoice_id_of(
        &app,
        &token,
        &url,
        invoice_body("FA-2026-0400", "2026-01-15", &cp),
    )
    .await;
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("{url}/{id}"),
        Some(&token),
        Some(json!({"kind": "received"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "zmena kindu: {resp}");
    assert_eq!(
        resp["code"].as_str(),
        Some("invoice_kind_immutable"),
        "{resp}"
    );

    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("{url}/{id}"),
        Some(&token),
        Some(json!({"kind": "issued", "note": "overene"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "rovnaký kind: {resp}");
    assert_eq!(resp["invoice"]["note"], json!("overene"));
}

/// **Koš a obnova (F18c):** `trashed_on` nastaviť → faktúra zmizne zo
/// štandardného výpisu, `include_trashed=1` ju ukáže, editácia v koši je
/// 409 `invoice_trashed`, obnova `trashed_on: null` ju vráti a potom sa
/// zasa dá editovať.
#[tokio::test]
async fn trash_a_obnova() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi262-trash").await;
    let url = invoices_url(&book_id);
    let cp = make_payee(&app, &token, &book_id, "ACME").await;

    let id = invoice_id_of(
        &app,
        &token,
        &url,
        invoice_body("FA-2026-0500", "2026-01-15", &cp),
    )
    .await;

    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("{url}/{id}"),
        Some(&token),
        Some(json!({"trashed_on": "2026-02-01"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "vyhodenie: {resp}");
    assert_eq!(resp["invoice"]["trashed_on"], json!("2026-02-01"));

    let (_s, l) = call(&app, Method::GET, &url, Some(&token), None).await;
    assert_eq!(l["count"], json!(0), "kôš je vo výpise skrytý: {l}");
    let (_s, l) = call(
        &app,
        Method::GET,
        &format!("{url}?include_trashed=1"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(
        l["count"],
        json!(1),
        "include_trashed=1 musí ukázať kôš: {l}"
    );

    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("{url}/{id}"),
        Some(&token),
        Some(json!({"note": "editacia v kosu"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "editácia v koši: {resp}");
    assert_eq!(resp["code"].as_str(), Some("invoice_trashed"), "{resp}");

    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("{url}/{id}"),
        Some(&token),
        Some(json!({"trashed_on": null})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "obnova z koša: {resp}");
    assert_eq!(resp["invoice"]["trashed_on"], Value::Null);
    let (_s, l) = call(&app, Method::GET, &url, Some(&token), None).await;
    assert_eq!(l["count"], json!(1), "obnovená faktúra je späť: {l}");

    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("{url}/{id}"),
        Some(&token),
        Some(json!({"note": "po obnove"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "editácia po obnove: {resp}");
}

/// **Parciálny update:** kľúč, ktorý v tele nie je, sa nemení; `null`
/// vymazateľný stĺpec vymaže. Presne toto chýbalo prvému rezu REST.
#[tokio::test]
async fn parcialny_update_null_vymaze_volitelny_stlpec() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi262-partial").await;
    let url = invoices_url(&book_id);
    let cp = make_payee(&app, &token, &book_id, "ACME").await;

    let id = invoice_id_of(
        &app,
        &token,
        &url,
        invoice_body("FA-2026-0600", "2026-01-15", &cp),
    )
    .await;
    let (_s, d) = call(
        &app,
        Method::GET,
        &format!("{url}/{id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(d["due_date"], json!("2026-02-15"));
    assert_eq!(d["counterparty_id"], json!(cp));

    // **M1 #3237 — invariant na stave PO update:** `amount_minor` je suma
    // **vrátane** dane. Vymazať daň a nesiahnuť na sumu znamená, že súčet
    // položiek (101 000) zrazu nesedí so sumou dokladu (121 000). Brána to
    // odmietne a detail ukáže **obe** hodnoty — tu konkrétne ceste, ktorá
    // sčítava kľúče dopytu so stavom knihy (kľúč `tax_minor: null` =
    // vymazať, kľúč `amount_minor` chýba = ponechať 121 000).
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("{url}/{id}"),
        Some(&token),
        Some(json!({"tax_minor": null})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "vymazať daň bez sumy: {resp}"
    );
    assert_eq!(
        resp["code"].as_str(),
        Some("invoice_sum_mismatch"),
        "{resp}"
    );
    let detail = resp["error"].as_str().unwrap_or_default().to_string();
    assert!(
        detail.contains("amount_minor=121000") && detail.contains("items_sum=101000"),
        "detail musí ukázať obe hodnoty: {detail}"
    );

    // Správna verzia: daň sa vymaže **a** suma presunie na súčet položiek.
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("{url}/{id}"),
        Some(&token),
        Some(json!({"due_date": null, "counterparty_id": null, "tax_minor": null, "amount_minor": 101_000})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "vymazanie voliteľných: {resp}");
    assert_eq!(resp["invoice"]["due_date"], Value::Null);
    assert_eq!(resp["invoice"]["counterparty_id"], Value::Null);
    assert_eq!(resp["invoice"]["tax_minor"], Value::Null);
    // Netknuté pole zostalo.
    assert_eq!(resp["invoice"]["number"], json!("FA-2026-0600"));
    assert_eq!(resp["invoice"]["amount_minor"], json!("101000"));
    assert_eq!(
        q_text(
            &shared,
            "SELECT note FROM fin_invoice WHERE book_id = ?1 AND invoice_id = ?2",
            &[&book_id, &id]
        ),
        Some("splatnost do 15 dni".to_string()),
        "note sa nemení, kým v tele nie je"
    );
}

// --- práva -----------------------------------------------------------------

/// **Matica rolí (D-37):** faktúry zapisuje Vlastník/Správca/**Účtovník**;
/// Člen ani Čitateľ nie. Čitateľ **číta** — karta F20.1 to vyžaduje, inak by
/// sa faktúra nedala ukázať niekomu, kto do nej nesmie siahnuť.
#[tokio::test]
async fn matica_rol_faktury() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi262-roles").await;
    let url = invoices_url(&book_id);
    let cp = make_payee(&app, &token, &book_id, "ACME").await;
    let id = invoice_id_of(
        &app,
        &token,
        &url,
        invoice_body("FA-2026-0700", "2026-01-15", &cp),
    )
    .await;

    for role in ["accountant", "member", "reader"] {
        let user = format!("wi262-{role}");
        let (_sid, tok) = make_session(&shared, &user, &[]);
        let (status, body) = call(
            &app,
            Method::POST,
            &format!("/m/finance/books/{book_id}/members"),
            Some(&token),
            Some(json!({"account": user, "role": role})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{role}: {body}");

        let (status, body) = make_invoice(
            &app,
            &tok,
            &url,
            invoice_body(&format!("FA-2026-{role}"), "2026-01-20", &cp),
        )
        .await;
        if role == "accountant" {
            assert_eq!(
                status,
                StatusCode::CREATED,
                "účtovník smie zapisovať: {body}"
            );
        } else {
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "{role} nesmie zapisovať: {body}"
            );
            assert_eq!(body["code"].as_str(), Some("not_member"), "{role}: {body}");
        }

        // PUT rovnaká matica.
        let (status, body) = call(
            &app,
            Method::PUT,
            &format!("{url}/{id}"),
            Some(&tok),
            Some(json!({"note": format!("poznamka-{role}")})),
        )
        .await;
        if role == "accountant" {
            assert_eq!(status, StatusCode::OK, "účtovník smie updatovať: {body}");
        } else {
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "{role} nesmie updatovať: {body}"
            );
            assert_eq!(body["code"].as_str(), Some("not_member"), "{role}: {body}");
        }

        // Čítanie: Čitateľ áno, ostatní tiež.
        let (status, body) = call(&app, Method::GET, &url, Some(&tok), None).await;
        assert_eq!(status, StatusCode::OK, "{role} smie čítať faktúry: {body}");
        let (status, body) =
            call(&app, Method::GET, &format!("{url}/{id}"), Some(&tok), None).await;
        assert_eq!(status, StatusCode::OK, "{role} smie čítať detail: {body}");
    }
}

// --- tabuľky trás ----------------------------------------------------------

/// Metóda ako reťazec — `Method` nie je `Copy`, takže sa porovnáva textovo.
fn method_name(m: &Method) -> &str {
    m.as_str()
}

/// **Presný súpis, nie `contains`:** `ROUTES` a `REST_RIGHTS` musia obsahovať
/// práve invoice-cesty WI 262 (štyri), WI 340 (PDF) a WI 530 (aging) a
/// žiadnu navyše.
/// Globálnu zhodu strážia
/// `wi203_router_and_routes_table_match_exactly_finance` a
/// `m131_route_table_and_declared_rights_match_exactly` — tento test hovorí,
/// že faktúry v nich **sú** a s očakávanými právami.
#[test]
fn routes_a_rights_obsahuju_faktury_presne() {
    let want = [
        ("/m/finance/books/{b}/invoices", "GET"),
        ("/m/finance/books/{b}/invoices", "POST"),
        ("/m/finance/books/{b}/invoices/{id}", "GET"),
        ("/m/finance/books/{b}/invoices/{id}", "PUT"),
        // **WI 340:** PDF dokladu — piata invoice-cesta, aditívne.
        ("/m/finance/books/{b}/invoices/{id}/pdf", "GET"),
        // **WI 530:** aging faktúr — šiesta invoice-cesta, aditívne.
        ("/m/finance/books/{b}/invoices/aging", "GET"),
    ];
    for (path, m) in want {
        assert!(
            finance::ROUTES
                .iter()
                .any(|(p, rm)| *p == path && method_name(rm) == m),
            "ROUTES musí obsahovať {m} {path}"
        );
    }
    let invoice_routes: Vec<&(&str, Method)> = finance::ROUTES
        .iter()
        .filter(|(p, _)| p.contains("/invoices"))
        .collect();
    assert_eq!(
        invoice_routes.len(),
        6,
        "faktúry majú práve šesť ciest (WI 262 štyri + WI 340 PDF + WI 530 aging): {invoice_routes:?}"
    );

    let specs: Vec<_> = finance::REST_RIGHTS
        .iter()
        .filter(|s| s.path.contains("/invoices"))
        .collect();
    assert_eq!(
        specs.len(),
        6,
        "REST_RIGHTS musí deklarovať šesť ciest (WI 262 + WI 340 + WI 530)"
    );
    for s in &specs {
        assert!(
            matches!(s.right, RestRight::Authenticated),
            "právo cesty {} je Authenticated (o roli v knihe rozhoduje modul): {:?}",
            s.path,
            s.right
        );
    }
    for (path, m) in want {
        assert!(
            specs.iter().any(|s| s.path == path && s.method == m),
            "REST_RIGHTS musí deklarovať {m} {path}"
        );
    }
}

// --- výpis -----------------------------------------------------------------

/// Filtre `kind` a `q` (podreťazec v **čísle** alebo v **názve** odberateľa)
/// a keyset stránkovanie `(date, invoice_id)` DESC **bez prekryvu** strán.
#[tokio::test]
async fn filter_kind_q_a_keyset_strankovanie() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi262-list").await;
    let url = invoices_url(&book_id);
    let cp1 = make_payee(&app, &token, &book_id, "Albatros Alpha").await;
    let cp2 = make_payee(&app, &token, &book_id, "Beta Trading").await;

    let mut b = invoice_body("FA-2026-001", "2026-01-10", &cp1);
    b["kind"] = json!("issued");
    invoice_id_of(&app, &token, &url, b).await;
    let mut b = invoice_body("FA-2026-002", "2026-02-10", &cp2);
    b["kind"] = json!("issued");
    invoice_id_of(&app, &token, &url, b).await;
    let mut b = invoice_body("PR-2026-001", "2026-03-10", &cp1);
    b["kind"] = json!("received");
    invoice_id_of(&app, &token, &url, b).await;

    let (_s, l) = call(&app, Method::GET, &url, Some(&token), None).await;
    assert_eq!(l["count"], json!(3), "základný výpis: {l}");
    // Najnovšia prvá (keyset DESC).
    assert_eq!(l["invoices"][0]["number"], json!("PR-2026-001"), "{l}");

    let (_s, l) = call(
        &app,
        Method::GET,
        &format!("{url}?kind=received"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(l["count"], json!(1), "filter kind: {l}");
    assert_eq!(l["invoices"][0]["kind"], json!("received"));

    // `q` mieri na číslo **alebo** názov odberateľa, bez ohľadu na veľkosť.
    let (_s, l) = call(
        &app,
        Method::GET,
        &format!("{url}?q=fa-2026"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(l["count"], json!(2), "q cez číslo: {l}");
    let (_s, l) = call(
        &app,
        Method::GET,
        &format!("{url}?q=beta"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(l["count"], json!(1), "q cez názov odberateľa: {l}");
    assert_eq!(l["invoices"][0]["counterparty_name"], json!("Beta Trading"));

    // Zlý `kind` je hlasných 400, nie tichý filter na prázdno (D-64).
    let (status, resp) = call(
        &app,
        Method::GET,
        &format!("{url}?kind=foo"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "zlý kind: {resp}");
    assert_eq!(resp["code"].as_str(), Some("invoice_kind"), "{resp}");

    // Keyset: strana 1 (limit 2) → cursor → strana 2 bez duplikátu.
    let (_s, p1) = call(
        &app,
        Method::GET,
        &format!("{url}?limit=2"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(p1["count"], json!(2), "strana 1: {p1}");
    assert_eq!(
        p1["has_more"],
        json!(true),
        "strana 1 má pokračovanie: {p1}"
    );
    let last = &p1["invoices"][1];
    let cursor = format!(
        "?limit=2&after_date={}&after_id={}",
        last["date"].as_str().unwrap(),
        last["invoice_id"].as_str().unwrap()
    );
    let (_s, p2) = call(
        &app,
        Method::GET,
        &format!("{url}{cursor}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(p2["count"], json!(1), "strana 2: {p2}");
    assert_eq!(p2["has_more"], json!(false), "strana 2 je posledná: {p2}");
    let ids1: Vec<&str> = p1["invoices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["invoice_id"].as_str().unwrap())
        .collect();
    let ids2: Vec<&str> = p2["invoices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["invoice_id"].as_str().unwrap())
        .collect();
    for id in &ids2 {
        assert!(
            !ids1.contains(id),
            "stránky sa nesmú prekrývať: {ids1:?} vs {ids2:?}"
        );
    }
    // Cursor bez druhej hranice je hlasných 400 (keyset je dvojica).
    let (status, resp) = call(
        &app,
        Method::GET,
        &format!("{url}?after_date=2026-02-10"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "cursor bez after_id: {resp}"
    );
}

/// **Cudzí účet knihu nevidí:** 404 `book_not_found` (nie 403) — existencia
/// knihy sa neprezradí (rovnaké pravidlo ako pri zvyšku modulu).
#[tokio::test]
async fn necit_knihy_dostane_404() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi262-outsider").await;
    let url = invoices_url(&book_id);
    let cp = make_payee(&app, &token, &book_id, "ACME").await;
    invoice_id_of(
        &app,
        &token,
        &url,
        invoice_body("FA-2026-0800", "2026-01-15", &cp),
    )
    .await;

    let (_sid, tok) = make_session(&shared, "wi262-outsider-ucet", &[]);
    let (status, resp) = call(&app, Method::GET, &url, Some(&tok), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "cudzia kniha: {resp}");
    assert_eq!(resp["code"].as_str(), Some("book_not_found"), "{resp}");
    let (status, resp) = make_invoice(
        &app,
        &tok,
        &url,
        invoice_body("FA-2026-0801", "2026-01-15", &cp),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "zápis do cudzej knihy: {resp}"
    );
}

// --- M1 nález #3237: dva parciálne unikátne indexy + CHECK -----------------

/// Telo **prijatej** faktúry. Dve veci, ktoré M1 #3237 vyžaduje: odberateľ
/// (kľúč parciálneho indexu `fin_invoice_number_received`) a položka, ktorej
/// súčet sedí so sumou (invariant súčtu).
fn received_body(number: &str, date: &str, cp: &str) -> Value {
    json!({
        "kind": "received",
        "number": number,
        "date": date,
        "counterparty_id": cp,
        "amount_minor": 1_000,
        "currency": "EUR",
        "items": [{"seq": 1, "description": "Nakup", "qty_x1000": 1_000, "unit_price_minor": 1_000}]
    })
}

/// **Druh a odberateľ sú súčasťou unikátnosti čísla** (M1 #3237): dve
/// prijaté faktúry s tým istým číslom od **rôznych** odberateľov nie sú
/// kolízia — kľúč `fin_invoice_number_received` obsahuje `counterparty_id`.
/// U **tého istého** odberateľa kolízia je a brána ju hlási menovito
/// (409 `invoice_number_exists`), a to aj bez ohľadu na veľkosť písmen.
#[tokio::test]
async fn received_cislo_unikatne_az_po_odberatela() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi262-cp-number").await;
    let url = invoices_url(&book_id);
    let cp1 = make_payee(&app, &token, &book_id, "Albatros").await;
    let cp2 = make_payee(&app, &token, &book_id, "Beta").await;

    let (status, resp) = make_invoice(
        &app,
        &token,
        &url,
        received_body("PR-2026-0001", "2026-01-10", &cp1),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "prva prijata: {resp}");
    let (status, resp) = make_invoice(
        &app,
        &token,
        &url,
        received_body("PR-2026-0001", "2026-01-11", &cp2),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "rozdny odberatel: to iste cislo nie je kolizia: {resp}"
    );

    let (status, resp) = make_invoice(
        &app,
        &token,
        &url,
        received_body("PR-2026-0001", "2026-01-12", &cp1),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "ten isty odberatel + to iste cislo: {resp}"
    );
    assert_eq!(
        resp["code"].as_str(),
        Some("invoice_number_exists"),
        "{resp}"
    );

    // Velkost pismen nerozhoduje ani v druhu `received` (brána je autorita,
    // index strazi presnu koliziu).
    let (status, resp) = make_invoice(
        &app,
        &token,
        &url,
        received_body("pr-2026-0001", "2026-01-13", &cp2),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "velkost pismen u prijatej: {resp}"
    );
    assert_eq!(
        resp["code"].as_str(),
        Some("invoice_number_exists"),
        "{resp}"
    );

    // Projekcia: práve dve faktúry s číslom PR-2026-0001 (oba druhy `received`).
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_invoice WHERE book_id = ?1 AND number = 'PR-2026-0001'",
            &[&book_id]
        ),
        2,
        "dva odberatelia smú mat to iste cislo"
    );
}

/// **Vydaná a prijatá faktúra si nesmú zabrať číslo** (M1 #3237): indexy sú
/// parciálne po druhu, takže `issued` a `received` s tou istou voľbou sú dva
/// nezávislé doklady. V rámci druhu `issued` naopak odberateľ nerozhoduje —
/// kľúč `fin_invoice_number_issued` neobsahuje `counterparty_id`.
#[tokio::test]
async fn issued_a_received_rovnake_cislo_prejdu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi262-kind-number").await;
    let url = invoices_url(&book_id);
    let cp1 = make_payee(&app, &token, &book_id, "Albatros").await;
    let cp2 = make_payee(&app, &token, &book_id, "Beta").await;

    let (status, resp) = make_invoice(
        &app,
        &token,
        &url,
        invoice_body("SPOL-2026-001", "2026-01-10", &cp1),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "vydana: {resp}");
    let (status, resp) = make_invoice(
        &app,
        &token,
        &url,
        received_body("SPOL-2026-001", "2026-01-10", &cp1),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "prijata s tou istou volbou (iný druh): {resp}"
    );

    // `issued` index odberateľa nepozná: druhá vydaná s tou istou voľbou
    // padne aj pri druhom odberateľovi.
    let (status, resp) = make_invoice(
        &app,
        &token,
        &url,
        invoice_body("spol-2026-001", "2026-01-12", &cp2),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "druhy odberatel v druhu issued nerozhoduje: {resp}"
    );
    assert_eq!(
        resp["code"].as_str(),
        Some("invoice_number_exists"),
        "{resp}"
    );
}

/// **Odberateľ pre `received` je povinný** (M1 #3237). Brána to povie
/// menovito (400 `invoice_counterparty_required`) — chýbajúci kľúč,
/// explicitný `null`, aj update, ktorý ho vymaže. Tabuľkový CHECK je
/// poistka: pri priamomápise do projekcie bez odberateľa zlyhá, pretože
/// parciálny unikátny index by taký riadok nevidel (SQLite v unikátnom
/// indexi `NULL` nikdy nezhoduje).
#[tokio::test]
async fn received_bez_odberatela_je_400_a_check_zabri_dieru() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi262-cp-required").await;
    let url = invoices_url(&book_id);
    let cp = make_payee(&app, &token, &book_id, "Albatros").await;

    // (a) kľúč chýba
    let mut b = received_body("PR-2026-0100", "2026-01-10", &cp);
    b.as_object_mut().unwrap().remove("counterparty_id");
    let (status, resp) = make_invoice(&app, &token, &url, b).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "received bez odberateľa: {resp}"
    );
    assert_eq!(
        resp["code"].as_str(),
        Some("invoice_counterparty_required"),
        "{resp}"
    );

    // (b) explicitný `null` — tvar to prepustí (voliteľný stĺpec), brána nie
    let mut b = received_body("PR-2026-0101", "2026-01-10", &cp);
    b["counterparty_id"] = Value::Null;
    let (status, resp) = make_invoice(&app, &token, &url, b).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "null odberateľ: {resp}");
    assert_eq!(
        resp["code"].as_str(),
        Some("invoice_counterparty_required"),
        "{resp}"
    );

    // (c) update, ktorý odberateľa vymaže — efektívny stav PO operácii
    let id = invoice_id_of(
        &app,
        &token,
        &url,
        received_body("PR-2026-0102", "2026-01-10", &cp),
    )
    .await;
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("{url}/{id}"),
        Some(&token),
        Some(json!({"counterparty_id": null})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "vymazať odberateľa: {resp}"
    );
    assert_eq!(
        resp["code"].as_str(),
        Some("invoice_counterparty_required"),
        "{resp}"
    );

    // (d) referencia, ktorú klient poslal a neexistuje, je stále 404 —
    // povinnosť (400, tvar) a existencia (404, referencia) sú dve rôzne
    // chyby (D-126).
    let mut b = received_body("PR-2026-0103", "2026-01-10", &cp);
    b["counterparty_id"] = json!("6f0e8400-e29b-41d4-a716-446655440077");
    let (status, resp) = make_invoice(&app, &token, &url, b).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "cudzí odberateľ: {resp}");
    assert_eq!(
        resp["code"].as_str(),
        Some("counterparty_not_found"),
        "{resp}"
    );

    // Odmietnuté zápisy nenechali riadok: práve jedna prijatá (z (c)).
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_invoice WHERE book_id = ?1 AND kind = 'received'",
            &[&book_id]
        ),
        1,
        "odmietnutý zápis nesmie nechať riadok"
    );

    // (e) **CHECK** zaberne aj pri priamomápise: `received` bez odberateľa.
    let check_err = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute(
                "INSERT INTO fin_invoice (book_id,invoice_id,kind,number,date,amount_minor,currency) \
                 VALUES (?1,'raw-received','received','RAW-1','2026-01-01',1000,'EUR')",
                rusqlite::params![book_id],
            )
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default()
    };
    assert!(
        check_err.contains("CHECK constraint failed"),
        "tabuľkový CHECK musel odmietnuť `received` bez odberateľa, prišlo: {check_err}"
    );

    // (f) smer CHECKu je správny: `issued` bez odberateľa je v poriadku.
    let issued_ok = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute(
                "INSERT INTO fin_invoice (book_id,invoice_id,kind,number,date,amount_minor,currency) \
                 VALUES (?1,'raw-issued','issued','RAW-2','2026-01-01',1000,'EUR')",
                rusqlite::params![book_id],
            )
            .is_ok()
    };
    assert!(issued_ok, "issued bez odberateľa je platný riadok");
}

// --- M1 nález #3237: invariant súčtu --------------------------------------

/// Telo faktúry s ľubovoľnou sumou, daňou a položkami — invariant súčtu sa
/// testuje na dvojici (suma, súčet položiek), nie na konkrétnom doklade.
fn sum_body(number: &str, amount: i64, tax: Option<i64>, items: Value) -> Value {
    let mut b = json!({
        "kind": "issued",
        "number": number,
        "date": "2026-01-15",
        "amount_minor": amount,
        "currency": "EUR",
        "items": items,
    });
    if let Some(t) = tax {
        b["tax_minor"] = json!(t);
    }
    b
}

/// **`amount_minor` je suma VRÁTANE dane** (M1 #3237): bez `tax_minor`
/// musí sedieť súčet položiek, s `tax_minor` súčet + daň. Off-by-one je
/// 400 `invoice_sum_mismatch` a v detailu sú **obe** hodnoty — klient bez
/// nich nevie, čo opraviť (rovnaký vzor ako `split_sum_mismatch`).
#[tokio::test]
async fn sucet_poloziek_musi_sediet_s_sumou() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi262-sum").await;
    let url = invoices_url(&book_id);
    let cp = make_payee(&app, &token, &book_id, "ACME").await;

    // presné sedenie s daňou (101 000 + 20 000 = 121 000) — `invoice_body`
    let (status, resp) = make_invoice(
        &app,
        &token,
        &url,
        invoice_body("FA-2026-0900", "2026-01-15", &cp),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "presny sucet s danou: {resp}");

    // presné sedenie bez dane
    let items =
        json!([{"seq": 1, "description": "A", "qty_x1000": 1_000, "unit_price_minor": 1_000}]);
    let (status, resp) = make_invoice(
        &app,
        &token,
        &url,
        sum_body("FA-2026-0901", 1_000, None, items.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "presny sucet bez dane: {resp}");

    // off-by-one v sume → 400 a OBE hodnoty v detailu
    let (status, resp) = make_invoice(
        &app,
        &token,
        &url,
        sum_body("FA-2026-0902", 1_001, None, items.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "off-by-one: {resp}");
    assert_eq!(
        resp["code"].as_str(),
        Some("invoice_sum_mismatch"),
        "{resp}"
    );
    let detail = resp["error"].as_str().unwrap_or_default().to_string();
    assert!(
        detail.contains("amount_minor=1001") && detail.contains("items_sum=1000"),
        "detail musí ukázať obe hodnoty: {detail}"
    );

    // daňová nezhoda je tá istá trieda
    let (status, resp) = make_invoice(
        &app,
        &token,
        &url,
        sum_body("FA-2026-0903", 1_000, Some(1), items.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "dana nesedi: {resp}");
    assert_eq!(
        resp["code"].as_str(),
        Some("invoice_sum_mismatch"),
        "{resp}"
    );
    let detail = resp["error"].as_str().unwrap_or_default().to_string();
    assert!(
        detail.contains("amount_minor=1000") && detail.contains("items_sum=1000"),
        "detail nesmie tvrdit, ze sucet je druha hodnota, ked nesedi dana: {detail}"
    );

    // klasika: suma vrátane dane, ale daň sa v tele neobjavila
    let (status, resp) = make_invoice(&app, &token, &url, sum_body("FA-2026-0904", 121_000, None, json!([
        {"seq": 1, "description": "Konzultacia 2h", "qty_x1000": 2_000, "unit_price_minor": 50_000},
        {"seq": 2, "description": "Naklady", "qty_x1000": 1_000, "unit_price_minor": 1_000}
    ])))
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "suma s danou bez tax_minor: {resp}"
    );
    assert_eq!(
        resp["code"].as_str(),
        Some("invoice_sum_mismatch"),
        "{resp}"
    );
    let detail = resp["error"].as_str().unwrap_or_default().to_string();
    assert!(
        detail.contains("amount_minor=121000") && detail.contains("items_sum=101000"),
        "{detail}"
    );

    // odmietnuté zápisy nenechali riadok
    assert_eq!(
        q_i64(
            &shared,
            "SELECT COUNT(*) FROM fin_invoice WHERE book_id = ?1",
            &[&book_id]
        ),
        2,
        "len dve faktúry prešli invariantom"
    );
}

/// **Pinované zaokrúhľovanie je súčasťou invariantu** (M1 #3237): UI aj
/// brána musia počítať tou istou vetou, inak invariant zamietne legálny
/// doklad. `qty_x1000=1 × 1500 → 2` a `qty_x1000=3 × 500 → 2` (half-up na
/// absolútnej hodnote), záporné množstvo si znamienko zachová.
#[tokio::test]
async fn sum_invariant_pnuje_rounding_poloziek() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token) = book(&app, &shared, "wi262-rounding").await;
    let url = invoices_url(&book_id);

    let pins = json!([
        {"seq": 1, "description": "Polovicka hore", "qty_x1000": 1, "unit_price_minor": 1_500},
        {"seq": 2, "description": "Tri kusy po 500", "qty_x1000": 3, "unit_price_minor": 500},
    ]);
    // 2 + 2 = 4 — keby sa zaokrúhľovalo inak (truncation), súčet by bol 0.
    let (status, resp) = make_invoice(
        &app,
        &token,
        &url,
        sum_body("FA-2026-0910", 4, None, pins.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "pinned rounding: {resp}");

    let (status, resp) = make_invoice(
        &app,
        &token,
        &url,
        sum_body("FA-2026-0911", 0, None, pins.clone()),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "truncation by dal sumu 0: {resp}"
    );
    assert_eq!(resp["code"].as_str(), Some("invoice_amount"), "{resp}");

    let (status, resp) = make_invoice(
        &app,
        &token,
        &url,
        sum_body("FA-2026-0912", 3, None, pins.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "sucet 4 vs suma 3: {resp}");
    assert_eq!(
        resp["code"].as_str(),
        Some("invoice_sum_mismatch"),
        "{resp}"
    );
    let detail = resp["error"].as_str().unwrap_or_default().to_string();
    assert!(
        detail.contains("amount_minor=3") && detail.contains("items_sum=4"),
        "{detail}"
    );

    // znamienko nesie množstvo: -1 × 1500 → -2
    let neg =
        json!([{"seq": 1, "description": "Dobropis", "qty_x1000": -1, "unit_price_minor": 1_500}]);
    let (status, resp) = make_invoice(
        &app,
        &token,
        &url,
        sum_body("FA-2026-0913", -2, None, neg.clone()),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "zaporny qty so znamienkom: {resp}"
    );
    assert_eq!(resp["invoice"]["amount_minor"], json!("-2"));

    let (status, resp) =
        make_invoice(&app, &token, &url, sum_body("FA-2026-0914", -1, None, neg)).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "zaporny off-by-one: {resp}"
    );
    assert_eq!(
        resp["code"].as_str(),
        Some("invoice_sum_mismatch"),
        "{resp}"
    );
    let detail = resp["error"].as_str().unwrap_or_default().to_string();
    assert!(
        detail.contains("amount_minor=-1") && detail.contains("items_sum=-2"),
        "detail o záporných hodnotách: {detail}"
    );
}
