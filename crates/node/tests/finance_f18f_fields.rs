#![cfg(feature = "module-finance")]
//! **F18f rez 1 (MYHSN-81):** vlastné polia entít — REST end-to-end.
//!
//! Test ide výhradne tou istou cestou ako produkcia: `call` → axum router →
//! `rest_fields` → `submit` → `fields::validate_shape` → `fields::gate` →
//! `fields::apply`. Žiadny priamy zápis do SQLite (ten by nechal bránu
//! neošpecenú) a žiadne tvrdenia o formáte, ktoré by nepochádzali zo
//! skutočnej odpovede uzla.
//!
//! Dôkazy, nie tvrdenia:
//! - definícia aj hodnota prejdú RESTom a čítanie vráti **typ**, ktorý
//!   klient poslal (boolean dostane boolean, nie "1"),
//! - formát hodnoty sa riadi typom poľa a každé odmietnutie má kód
//!   `field_value_format` — **nie** `amount_format` (peniaze majú vlastnú
//!   definíciu, D-75; majiteľ rozhodol, že vlastné desatinné pole nie je
//!   mena),
//! - názov poľa je unikátny v rámci entity bez ohľadu na veľkosť písmen,
//! - typ a presnosť poľa sú po založení nemenné,
//! - pole sa nedá zmazať, kým má hodnoty, a vypnuté pole neprijíma hodnoty,
//! - voľbu výčtu nemožno zrušiť, kým ju používa hodnota,
//! - hodnotu dostane len entita, ktorá v knihe skutočne je (a len entita s
//!   perzistenciou),
//! - rolová matica: slovník polí spravuje Vlastník/Správca, hodnoty píše
//!   Účtovník/Člen, Čitateľ nesmie ani jedno,
//! - kontrolný súčet knihy **rozlíši** knihu s vlastným poľom od tej istej
//!   knihy bez neho (mutačná stráž feedu — keby `checksum_feed` na pole
//!   zabudol, tento test sčervenie),
//! - request fixtures v `contracts/finance/requests/` sú zmluva: každý
//!   príklad sa posiela do skutočného handleru a musí skončiť presne tým,
//!   čo fixture tvrdí (D-74).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::{from_hex, to_hex};
use myhsn_core::seq::ChannelId;
use node::api::SharedStore;
use node::modules::finance;
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_f18c_accounts.rs`) -------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-f18f-test-media")),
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
        String::from_utf8_lossy(&bytes).to_string()
            .parse::<Value>()
            .unwrap_or_else(|e| panic!(
                "nie JSON pre {method} {path} (status {status}): {e} :: telo={:?}",
                String::from_utf8_lossy(&bytes)
            ))
    };
    (status, json)
}

/// Deterministické semeno z názvu — dve knižky s rovnako dlhým názvom by si
/// inak založili ten istý kľúč a `attest_device_key` by spadol.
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

fn hex32(hex: &str) -> ChannelId {
    let raw = from_hex(hex).expect("hex kanála");
    let mut id = [0u8; 32];
    id.copy_from_slice(&raw);
    id
}

fn uuid(n: u8) -> String {
    format!("{:02x}0e8400-e29b-41d4-a716-4466554400{:02x}", n, n)
}

async fn book(
    app: &axum::Router,
    shared: &SharedStore,
    name: &str,
) -> (String, ChannelId, [u8; 32], String, [u8; 32]) {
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
        hex32(resp["channel"].as_str().unwrap()),
        owner_id,
        token,
        seed,
    )
}

/// Účet, na ktorý viažeme hodnoty. Všetky testy F18f používajú entitu
/// `account`, lebo tá má dnes perzistenciu a jej existencia sa dá overiť.
async fn account(app: &axum::Router, token: &str, book_id: &str, name: &str) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(token),
        Some(json!({"name": name, "type": "checking", "currency": "EUR"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "účet {name}: {body}");
    body["account_id"].as_str().unwrap().to_string()
}

/// Vytvorí definíciu pola a vráti jej `field_id`.
async fn field(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    def: Value,
) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/fields"),
        Some(token),
        Some(def),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "definícia poľa: {body}");
    body["field_id"].as_str().unwrap().to_string()
}

// --- definícia + hodnota cez REST -----------------------------------------

#[tokio::test]
async fn f18f_def_a_hodnota_prejdú_restom_a_čítanie_vráti_typ_klienta() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, token, _seed) = book(&app, &shared, "f18f-crud").await;
    let acc = account(&app, &token, &book_id, "F18f účet").await;
    let fields = format!("/m/finance/books/{book_id}/fields");

    let fid = field(
        &app,
        &token,
        &book_id,
        json!({
            "entity": "account",
            "name": "Dodávateľské IČO",
            "kind": "text",
            "tooltip": "DIČ odberateľa na faktúre",
            "show_column": true
        }),
    )
    .await;

    // výpis: pozícia je definícia registra, počet hodnôt patrí do výpisu
    let (status, body) = call(&app, Method::GET, &fields, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "výpis: {body}");
    assert_eq!(body["count"], json!(1), "{body}");
    let d = &body["items"][0];
    assert_eq!(d["field_id"], json!(fid));
    assert_eq!(d["kind"], json!("text"));
    assert_eq!(d["position"], json!(1), "pozíciu dáva uzol, nie klient");
    assert_eq!(d["active"], json!(true));
    assert_eq!(d["show_column"], json!(true));
    assert_eq!(d["values_in_use"], json!(0));
    assert_eq!(d["tooltip"], json!("DIČ odberateľa na faktúre"));

    // **Zmluva výpisu (D-69):** kľúče skutočnej odpovede sa musia rovnať
    // kľúčom fixture, ktorú si FE vendoruje. Inak by FE testoval proti
    // predstave a uzol mu mohol ticho pridať alebo ubrať pole.
    let fx: Value = serde_json::from_str(
        &std::fs::read_to_string("../../contracts/finance/fields_list.json").expect("fixture výpisu polí"),
    )
    .expect("platný JSON fixture výpisu polí");
    let mut klice = body.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    klice.sort();
    let mut klice_fx = fx["klice"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect::<Vec<_>>();
    klice_fx.sort();
    assert_eq!(klice, klice_fx, "kľúče výpisu polí nesedia s fixture: {body}");
    let mut klice_p = body["items"][0].as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    klice_p.sort();
    let mut klice_p_fx = fx["klice_položky"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect::<Vec<_>>();
    klice_p_fx.sort();
    assert_eq!(klice_p, klice_p_fx, "kľúče položky nesedia s fixture: {body}");
    assert!(
        !body.to_string().contains("_minor"),
        "výpis vlastných polí nesmie obsahovať peňažný kľúč _minor (D-68): {body}"
    );

    // nastavenie hodnoty
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/fields/{fid}/values"),
        Some(&token),
        Some(json!({"entity_id": acc, "value": "SK1234567890"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "nastavenie hodnoty: {body}");
    assert!(body["op_id"].is_string(), "operácia musí byť v logu: {body}");

    // čítanie hodnôt entity — jeden dotaz, nie N
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/field-values?entity_id={acc}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "hodnoty: {body}");
    assert_eq!(body["count"], json!(1), "{body}");
    assert_eq!(body["items"][0]["value"], json!("SK1234567890"));
    assert_eq!(body["items"][0]["name"], json!("Dodávateľské IČO"));

    // zmluva výpisu hodnôt
    let fxv: Value = serde_json::from_str(
        &std::fs::read_to_string("../../contracts/finance/field_value.json").expect("fixture hodnôt"),
    )
    .expect("platný JSON fixture hodnôt");
    let mut klice = body.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    klice.sort();
    let mut klice_fx = fxv["klice"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect::<Vec<_>>();
    klice_fx.sort();
    assert_eq!(klice, klice_fx, "kľúče výpisu hodnôt nesedia s fixture: {body}");
    let mut klice_p = body["items"][0].as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    klice_p.sort();
    let mut klice_p_fx = fxv["klice_položky"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect::<Vec<_>>();
    klice_p_fx.sort();
    assert_eq!(klice_p, klice_p_fx, "kľúče položky hodnôt nesedia s fixture: {body}");

    // hodnoty_in_use sa muselo zdvihnúť — UI sa na to spolieha pri mazaní
    let (_, body) = call(&app, Method::GET, &fields, Some(&token), None).await;
    assert_eq!(body["items"][0]["values_in_use"], json!(1));

    // vymazanie hodnoty → pole je znova bez hodnôt a ide zmazať
    let (status, body) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/fields/{fid}/values?entity_id={acc}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "zmazanie hodnoty: {body}");
    let (status, body) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/fields/{fid}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "zmazanie poľa bez hodnôt: {body}");
    let (_, body) = call(&app, Method::GET, &fields, Some(&token), None).await;
    assert_eq!(body["count"], json!(0), "pole je preč: {body}");
}

// --- formát hodnoty podľa typu --------------------------------------------

#[tokio::test]
async fn f18f_formát_hodnoty_sedí_typu_poľa_a_kód_nieje_peňažný() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, token, _seed) = book(&app, &shared, "f18f-kinds").await;
    let acc = account(&app, &token, &book_id, "F18f druhy ucet").await;

    struct Case {
        name: &'static str,
        def: Value,
        ok: Vec<Value>,
        bad: Vec<Value>,
        /// ako sa hodnota vráti navonok: **posledná** platná hodnota
        /// (nastavenie je UPSERT, nie história) a pre multichoice zoradená
        /// tak, ako ju uloží uzol; boolean ako boolean, nie "1"
        expect: Value,
    }
    let cases = [
        Case {
            name: "Suma",
            def: json!({"entity":"account","name":"Suma","kind":"decimal","precision":2}),
            ok: vec![json!("10.00"), json!("-2.50"), json!("0.00")],
            bad: vec![json!("1000"), json!("10"), json!("10.5"), json!("10.005"), json!(1000)],
            expect: json!("0.00"),
        },
        Case {
            name: "Poradie",
            def: json!({"entity":"account","name":"Poradie","kind":"integer"}),
            ok: vec![json!("42"), json!("-7"), json!("0")],
            bad: vec![json!("042"), json!("4.0"), json!(42), json!("")],
            expect: json!("0"),
        },
        Case {
            name: "Preplatené",
            def: json!({"entity":"account","name":"Preplatené","kind":"bool"}),
            ok: vec![json!(true), json!(false)],
            bad: vec![json!("true"), json!(0)],
            expect: json!(false),
        },
        Case {
            name: "Splatnosť",
            def: json!({"entity":"account","name":"Splatnosť","kind":"date"}),
            ok: vec![json!("2026-02-28"), json!("2024-02-29")],
            bad: vec![json!("2026-02-30"), json!("2026-13-01"), json!("26-02-28")],
            expect: json!("2024-02-29"),
        },
        Case {
            name: "Čas",
            def: json!({"entity":"account","name":"Čas","kind":"time"}),
            ok: vec![json!("07:05"), json!("23:59:59")],
            bad: vec![json!("24:00"), json!("7:05")],
            expect: json!("23:59:59"),
        },
        Case {
            name: "Stav",
            def: json!({"entity":"account","name":"Stav","kind":"choice",
                        "options":["Koncept","Export","Zaplatene"]}),
            ok: vec![json!("Export")],
            bad: vec![json!("export"), json!("Ine")],
            expect: json!("Export"),
        },
        Case {
            name: "Štítky",
            def: json!({"entity":"account","name":"Štítky","kind":"multichoice",
                        "options":["A","B","C"]}),
            ok: vec![json!(["C","A"])],
            bad: vec![json!(["A","A"]), json!(["D"]), json!("A")],
            // poradie výberu je jedno: uložené aj vrátené je zoradené
            expect: json!(["A","C"]),
        },
    ];

    for c in cases {
        let fid = field(&app, &token, &book_id, c.def.clone()).await;
        let url = format!("/m/finance/books/{book_id}/fields/{fid}/values");
        for v in &c.ok {
            let (status, body) = call(
                &app,
                Method::PUT,
                &url,
                Some(&token),
                Some(json!({"entity_id": acc, "value": v})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{}: hodnota {v} musela prejsť: {body}", c.name);
        }
        for v in &c.bad {
            let (status, body) = call(
                &app,
                Method::PUT,
                &url,
                Some(&token),
                Some(json!({"entity_id": acc, "value": v})),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::BAD_REQUEST,
                "{}: hodnota {v} musela byť odmietnutá: {body}",
                c.name
            );
            assert_eq!(
                body["code"],
                json!("field_value_format"),
                "{}: {v} — vlastné pole nesmie dostať peňažný kód amount_format: {body}",
                c.name
            );
        }
        // návratová hodnota je typ, ktorý klient poslal
        let (status, body) = call(
            &app,
            Method::GET,
            &format!("/m/finance/books/{book_id}/field-values?entity_id={acc}"),
            Some(&token),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let got = body["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|it| it["name"] == json!(c.def["name"]))
            .unwrap_or_else(|| panic!("chýba hodnota poľa {}: {body}", c.def["name"]));
        assert_eq!(got["value"], c.expect, "{}: spätné čítanie: {body}", c.name);
    }
}

// --- názov, nemennosť typu, mazanie, vypínanie, voľby ----------------------

#[tokio::test]
async fn f18f_názov_uniká_typ_nemennej_mazanie_len_bez_hodnôt() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, token, _seed) = book(&app, &shared, "f18f-pravidla").await;
    let acc = account(&app, &token, &book_id, "F18f pravidla ucet").await;
    let fields = format!("/m/finance/books/{book_id}/fields");

    let fid = field(
        &app,
        &token,
        &book_id,
        json!({"entity":"account","name":"Poznamka","kind":"text"}),
    )
    .await;

    // rovnaký názov, iné písmeno → rovnaký konflikt (unikátnosť je bez
    // ohľadu na veľkosť, nie o dvoch rôznych poliach)
    let (status, body) = call(
        &app,
        Method::POST,
        &fields,
        Some(&token),
        Some(json!({"entity":"account","name":"poznamka","kind":"text"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "duplicity: {body}");
    assert_eq!(body["code"], json!("duplicate_name"), "{body}");

    // typ poľa sa meniť nedá — pod poľom už môžu ležať hodnoty
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/fields/{fid}"),
        Some(&token),
        Some(json!({"kind": "integer"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "typ poľa: {body}");
    assert_eq!(
        body["code"],
        json!("field_kind_immutable"),
        "spravodlivá príčina odmietnutia, nie chyba 'treba aspoň jedno z…': {body}"
    );

    // hodnota → pole sa nedá zmazať
    let (status, _) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/fields/{fid}/values"),
        Some(&token),
        Some(json!({"entity_id": acc, "value": "x"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/fields/{fid}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "mazanie použitého: {body}");
    assert_eq!(body["code"], json!("field_in_use"), "{body}");

    // vypnutie: hodnoty už neprijíma, ale výpis ich stále vidí
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/fields/{fid}"),
        Some(&token),
        Some(json!({"active": false, "expected_version": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "vypnutie: {body}");
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/fields/{fid}/values"),
        Some(&token),
        Some(json!({"entity_id": acc, "value": "y"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "vypnuté pole: {body}");
    assert_eq!(body["code"], json!("field_inactive"), "{body}");

    // expected_version na definícii: druhý pokus o ten istý update padne
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/fields/{fid}"),
        Some(&token),
        Some(json!({"active": true, "expected_version": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "zastaralá verzia: {body}");
    assert_eq!(body["code"], json!("expected_version"), "{body}");
}

#[tokio::test]
async fn f18f_voľbu_použitú_v_hodnote_nemožno_zrušiť() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, token, _seed) = book(&app, &shared, "f18f-volby").await;
    let acc = account(&app, &token, &book_id, "F18f volby ucet").await;
    let fid = field(
        &app,
        &token,
        &book_id,
        json!({"entity":"account","name":"Kategoria","kind":"choice","options":["A","B"]}),
    )
    .await;
    let (status, _) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/fields/{fid}/values"),
        Some(&token),
        Some(json!({"entity_id": acc, "value": "B"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // skrátenie zoznamu o voľbu, ktorá sa používa → konflikt, nie tiché
    // zmiznutie hodnoty
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/fields/{fid}"),
        Some(&token),
        Some(json!({"options": ["A"]})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "zrušenie použitej voľby: {body}");
    assert_eq!(body["code"], json!("option_in_use"), "{body}");

    // rozšírenie zoznamu je v poriadku
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/fields/{fid}"),
        Some(&token),
        Some(json!({"options": ["A", "B", "C"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "rozšírenie volieb: {body}");
}

// --- entita ---------------------------------------------------------------

#[tokio::test]
async fn f18f_hodnota_len_pre_zijúcu_entitu_s_perzistenciou() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, token, _seed) = book(&app, &shared, "f18f-entita").await;
    let acc = account(&app, &token, &book_id, "F18f entita ucet").await;

    // neexistujúca entita
    let fid = field(
        &app,
        &token,
        &book_id,
        json!({"entity":"account","name":"Cislo zmluvy","kind":"text"}),
    )
    .await;
    let ghost = uuid(7);
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/fields/{fid}/values"),
        Some(&token),
        Some(json!({"entity_id": ghost, "value": "X"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "duch: {body}");
    assert_eq!(body["code"], json!("entity_not_found"), "{body}");

    // entita bez perzistencie (majetok príde až F18k) — definícia smie byť,
    // hodnota nie, a uzol to povie do tváre namiesto tichého uloženia
    let asset_field = field(
        &app,
        &token,
        &book_id,
        json!({"entity":"asset","name":"VIN","kind":"text"}),
    )
    .await;
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/fields/{asset_field}/values"),
        Some(&token),
        Some(json!({"entity_id": acc, "value": "X"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "entita bez perzistencie: {body}");
    assert_eq!(body["code"], json!("entity_kind_unsupported"), "{body}");

    // neznáma entita v definícii
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/fields"),
        Some(&token),
        Some(json!({"entity":"zvieracie","name":"Druh","kind":"text"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "neznáma entita je chyba **tvaru** operácie, nie stavu knihy: {body}"
    );
    assert_eq!(body["code"], json!("rejected"), "{body}");
    assert!(
        body["error"].as_str().unwrap_or_default().contains("unknown_entity_kind"),
        "dôvod musí byť menovite unknown_entity_kind: {body}"
    );

    // field-values bez entity_id je dopyt po celej tabuľke hodnôt
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/field-values"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "bez entity_id: {body}");
    assert_eq!(body["code"], json!("entity_id_required"), "{body}");
}

// --- roly ------------------------------------------------------------------

#[tokio::test]
async fn f18f_slovník_spravuje_správca_hodnoty_píše_účtovník_a_člen() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, token, _seed) = book(&app, &shared, "f18f-roles").await;
    let acc = account(&app, &token, &book_id, "F18f roly ucet").await;
    let fid = field(
        &app,
        &token,
        &book_id,
        json!({"entity":"account","name":"Referencia","kind":"text"}),
    )
    .await;

    let mut roles: Vec<(&str, String)> = Vec::new();
    for role in ["accountant", "member", "reader"] {
        let user = format!("f18f-{role}");
        let (_id, tok) = make_session(&shared, &user, &[]);
        let (status, body) = call(
            &app,
            Method::POST,
            &format!("/m/finance/books/{book_id}/members"),
            Some(&token),
            Some(json!({"account": user, "role": role})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{role}: {body}");
        roles.push((role, tok));
    }

    for (role, tok) in &roles {
        let (status, body) = call(
            &app,
            Method::GET,
            &format!("/m/finance/books/{book_id}/fields"),
            Some(tok),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{role} musí čítať pole: {body}");

        let (status, body) = call(
            &app,
            Method::POST,
            &format!("/m/finance/books/{book_id}/fields"),
            Some(tok),
            Some(json!({"entity":"account","name":format!("nove {role}"),"kind":"text"})),
        )
        .await;
        if *role == "reader" {
            assert_eq!(status, StatusCode::FORBIDDEN, "{role}: {body}");
            assert_eq!(body["code"], json!("not_manager"), "{body}");
        } else {
            // accountant a member spravovať slovník nesmú — matica rolí
            // (doc 1018 §4) dáva slovník Vlastníkovi a Správcovi
            assert_eq!(status, StatusCode::FORBIDDEN, "{role} nesmie spravovať: {body}");
            assert_eq!(body["code"], json!("not_manager"), "{body}");
        }

        let (status, body) = call(
            &app,
            Method::PUT,
            &format!("/m/finance/books/{book_id}/fields/{fid}/values"),
            Some(tok),
            Some(json!({"entity_id": acc, "value": format!("hodnota {role}")})),
        )
        .await;
        if *role == "reader" {
            assert_eq!(status, StatusCode::FORBIDDEN, "{role} nesmie písať: {body}");
            assert_eq!(body["code"], json!("not_member"), "{body}");
        } else {
            assert_eq!(status, StatusCode::OK, "{role} musí písať hodnotu: {body}");
        }
    }
}

// --- kontrolný súčet: mutaná stráž feedu ----------------------------------

#[tokio::test]
async fn f18f_súčet_knihy_sa_zmení_pridaním_pola_a_inak_je_stabilný() {
    // Keby `checksum_feed` na vlastné polia zabudol, súčet by sa pridaním
    // poľa **nezmenil** a rebuild by tvrdil, že o poliach nič nevie. Preto
    // meráme tú istú knihu pred a po — nie dve knižky, ktoré sa líšia
    // názvom (tam by rozdiel vychádzal aj bez polí, čo nie je dôkaz).
    let shared = store();
    let app = router_with(shared.clone());
    let (b1, _c1, _o1, t1, _s1) = book(&app, &shared, "f18f-sucet").await;
    let a1 = account(&app, &t1, &b1, "Sucet A").await;

    let pred = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &b1).expect("súčet")
    };
    // ten istý obsah dvakrát: súčet nesmie závisieť od času ani od poradia
    // volania
    let ten_isty = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &b1).expect("súčet")
    };
    assert_eq!(pred, ten_isty, "súčet tej istej knihy musí byť stabilný");

    let f1 = field(&app, &t1, &b1, json!({"entity":"account","name":"X","kind":"text"})).await;
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{b1}/fields/{f1}/values"),
        Some(&t1),
        Some(json!({"entity_id": a1, "value": "hodnota"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "hodnota: {body}");

    let po = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        finance::book_checksum(s.read_conn(), &b1).expect("súčet")
    };
    assert_ne!(
        pred, po,
        "pridanie vlastného pola a hodnoty MUSÍ zmeniť súčet knihy \
         (inak `checksum_feed` na pole zabudol a rebuild o ňom nič netvrdí)"
    );
}

/// **PURGE zmaže aj vlastné polia** (D-36): `COUNT_SQL` zahŕňa
/// `fin_field_def` aj `fin_field_value`, takže purge s nesmazanou tabuľkou
/// by nechal count > 0 a záchrana dát by bola klam.
#[tokio::test]
async fn f18f_purge_zmazá_aj_vlastné_polia() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, token, _seed) = book(&app, &shared, "f18f-purge").await;
    let acc = account(&app, &token, &book_id, "Purge ucet").await;
    let fid = field(
        &app,
        &token,
        &book_id,
        json!({"entity":"account","name":"Purge pole","kind":"text"}),
    )
    .await;
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/fields/{fid}/values"),
        Some(&token),
        Some(json!({"entity_id": acc, "value": "doležité"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "hodnota: {body}");

    let pred = count_rows(&shared);
    assert!(pred >= 2, "pred purgom musia byť definícia aj hodnota: {pred}");
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute_batch(finance::PURGE_SQL)
            .expect("purge musí prejsť (SQL komentáre sú --, nie //)");
    }
    let po = count_rows(&shared);
    assert_eq!(po, 0, "purge musí zmazať aj fin_field_def a fin_field_value");
}

fn count_rows(shared: &SharedStore) -> i64 {
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.module_conn()
        .query_row(finance::COUNT_SQL, [], |r| r.get::<_, i64>(0))
        .expect("count")
}

// --- request fixtures sú zmluva (D-74) -------------------------------------

#[tokio::test]
async fn f18f_request_fixtures_držia_skutočný_handler() {
    // Adresár je namespace, nie meno súboru. Peňažné request fixtures žijú v
    // `contracts/finance/requests/` a číta ich D-74 test, ktorý od každého
    // súboru vyžaduje kľúč `field` (peňažné pole). Keby som sem dal
    // nepeňažný fixture vedľa nich, D-74 test na ňom spadne — a naopak.
    // Presne toto sa stalo pri rebaze na F18d: `field_value.json` ležal
    // vedľa peňažných a `d74_request_fixtures_drzi_actual_handler` panikol
    // na `fx["field"].as_str().unwrap()`. Namespace adresára je teda
    // … a namespace adresára je teda zámok, nie kozmetika.
    let dir = std::path::Path::new("../../contracts/finance/requests/fields");
    let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("adresár fixtures {dir:?}: {e}"))
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().map(|x| x == "json").unwrap_or(false))
        .collect();
    files.sort();
    assert!(
        !files.is_empty(),
        "musia existovať fixtures vlastných polí v {dir:?}"
    );

    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, token, _seed) = book(&app, &shared, "f18f-fixtures").await;
    let acc = account(&app, &token, &book_id, "Fixture ucet").await;

    for path in files {
        let raw = std::fs::read_to_string(&path).expect("čítanie fixture");
        let fx: Value = serde_json::from_str(&raw).expect("platný JSON fixture");
        let cases = fx["pripady"]
            .as_array()
            .unwrap_or_else(|| panic!("{}: pripady musí byť pole", path.display()));
        for (i, case) in cases.iter().enumerate() {
            let def = case["def"].clone();
            let fid = field(&app, &token, &book_id, def.clone())
                .await;
            let url = format!("/m/finance/books/{book_id}/fields/{fid}/values");
            for v in case["valid"].as_array().unwrap() {
                let (status, body) = call(
                    &app,
                    Method::PUT,
                    &url,
                    Some(&token),
                    Some(json!({"entity_id": acc, "value": v})),
                )
                .await;
                assert_eq!(
                    status,
                    StatusCode::OK,
                    "{}[{i}]: platný príklad {v} musel prejsť: {body}",
                    path.display()
                );
            }
            for inv in case["invalid"].as_array().unwrap() {
                let v = inv["value"].clone();
                let want = inv["code"].as_str().unwrap_or("field_value_format");
                let (status, body) = call(
                    &app,
                    Method::PUT,
                    &url,
                    Some(&token),
                    Some(json!({"entity_id": acc, "value": v})),
                )
                .await;
                assert_eq!(
                    status,
                    StatusCode::BAD_REQUEST,
                    "{}[{i}]: neplatný príklad {v} musel byť odmietnutý: {body}",
                    path.display()
                );
                assert_eq!(
                    body["code"],
                    json!(want),
                    "{}: {v} — chybný kód: {body}",
                    path.display()
                );
            }
        }
    }
}

// --- namespace adresárov (D-74) -------------------------------------------

/// Adresárový namespace je zmluva, nie organizácia práce. D-74 test
/// (`d74_request_fixtures_drzi_actual_handler`) si vezme **všetky** súbory
/// v `contracts/finance/requests/` a od každého vyžaduje kľúč `field` —
/// lebo peňažná zmluva definuje pole. Nepeňažná fixture (hodnota vlastného
/// poľa) tam nemá čo robiť: pri rebaze na F18d sme to vyskúšali na vlastnej
/// červenej, `fx["field"].as_str().unwrap()` prasklo a CI tvárnilo, že
/// nezlyhalo moje pole, ale cudzie. Tento test drží hranicu obojsmerne,
/// aby sa to nedalo opakovať ticho.
#[test]
fn d74_namespace_adresarov_drzi_penazne_a_nepenazne_fixtury_od_seba() {
    let penazne = std::path::Path::new("../../contracts/finance/requests");
    let polia = std::path::Path::new("../../contracts/finance/requests/fields");

    let mut penazne_count = 0usize;
    for entry in std::fs::read_dir(penazne)
        .unwrap_or_else(|e| panic!("adresár {penazne:?}: {e}"))
    {
        let path = entry.expect("položka").path();
        if path.extension().map(|x| x != "json").unwrap_or(true) {
            continue;
        }
        penazne_count += 1;
        let fx: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("čítanie"))
                .expect("platný JSON");
        assert!(
            fx["field"].is_string(),
            "{}: v peňažnom namespace musí mať fixture kľúč `field`              (inak ju D-74 test nevie použiť). Nepeňažné patrí do              contracts/finance/requests/fields/.",
            path.display()
        );
    }
    assert!(
        penazne_count > 0,
        "peňažný namespace {penazne:?} je prázdny — D-74 vyžaduje request fixtures"
    );

    let mut polia_count = 0usize;
    for entry in std::fs::read_dir(polia)
        .unwrap_or_else(|e| panic!("adresár {polia:?}: {e}"))
    {
        let path = entry.expect("položka").path();
        if path.extension().map(|x| x != "json").unwrap_or(true) {
            continue;
        }
        polia_count += 1;
        let fx: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("čítanie"))
                .expect("platný JSON");
        assert!(
            fx["pripady"].is_array(),
            "{}: fixture vlastných polí musí mať `pripady`",
            path.display()
        );
        assert!(
            !fx["field"].is_string(),
            "{}: v namespace polí nesmie byť kľúč `field` (peňažný kľúč), inak by D-74 test považoval túto fixture za peňažnú zmluvu.",
            path.display()
        );
    }
    assert!(
        polia_count > 0,
        "namespace {polia:?} je prázdny — F18f bez request fixtures je dekorácia"
    );
}

// --- F18f rez 2: filter transakcií podľa hodnoty poľa ----------------------

/// Transakcia, na ktorú viažeme hodnoty. Suma je v major jednotkách s presnou
/// škálou meny (D-74/D-75) — inak by uzol odpovedal 400 `amount_format` a
/// test by zlyhal na niečom inom, než skúma.
async fn txn(app: &axum::Router, token: &str, book_id: &str, acct: &str, date: &str) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(token),
        Some(json!({"account_id": acct, "date": date, "amount": "10.00", "note": "rez 2"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "transakcia {date}: {body}");
    body["tx_id"].as_str().unwrap().to_string()
}

async fn attach(app: &axum::Router, token: &str, book_id: &str, fid: &str, entity: &str, value: Value) {
    let (status, body) = call(
        app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/fields/{fid}/values"),
        Some(token),
        Some(json!({"entity_id": entity, "value": value})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "hodnota k {entity}: {body}");
}

fn tx_ids(body: &Value) -> Vec<String> {
    body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["tx_id"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn f18f_rez2_filter_transakcií_podľa_hodnoty_poľa() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, token, _seed) = book(&app, &shared, "rez2a").await;
    let acc = account(&app, &token, &book_id, "Hlavný").await;
    let t1 = txn(&app, &token, &book_id, &acc, "2026-01-01").await;
    let t2 = txn(&app, &token, &book_id, &acc, "2026-01-02").await;
    let _t3 = txn(&app, &token, &book_id, &acc, "2026-01-03").await;

    let fid = field(
        &app,
        &token,
        &book_id,
        json!({"entity": "transaction", "name": "Projekt", "kind": "text"}),
    )
    .await;
    attach(&app, &token, &book_id, &fid, &t1, json!("Dovoz")).await;
    attach(&app, &token, &book_id, &fid, &t2, json!("Export")).await;

    let list = |q: String| {
        let app = app.clone();
        let token = token.clone();
        let book_id = book_id.clone();
        async move {
            call(
                &app,
                Method::GET,
                &format!("/m/finance/books/{book_id}/transactions?{q}"),
                Some(&token),
                None,
            )
            .await
        }
    };

    let (status, body) = list("fields=Projekt=Dovoz".into()).await;
    assert_eq!(status, StatusCode::OK, "filter podľa hodnoty: {body}");
    assert_eq!(tx_ids(&body), vec![t1.clone()], "presná hodnota vráti práve jednu");

    // Názov poľa sa hľadá bez ohľadu na veľkosť písmen (index je na
    // lower(name)), hodnota **presne** — a treba to testovať, lebo inak by sa
    // dalo tvrdiť, že sa obe strany normalizujú.
    let (status, body) = list("fields=projekt=dovoz".into()).await;
    assert_eq!(status, StatusCode::OK, "názov bez ohľadu na veľkosť: {body}");
    assert_eq!(
        tx_ids(&body),
        Vec::<String>::new(),
        "hodnota 'dovoz' nie je 'Dovoz' — porovnáva sa presne"
    );

    let (_, body) = list("fields=Projekt".into()).await;
    assert_eq!(tx_ids(&body).len(), 2, "má hodnotu: {body}");

    // negácia: bez transakcie s hodnotou Dovoz
    let (_, body) = list("fields=!Projekt=Dovoz".into()).await;
    assert_eq!(tx_ids(&body).len(), 2, "negácia vynechá zhodu: {body}");
    assert!(
        !tx_ids(&body).contains(&t1),
        "negácia musí vynechať zhodu, nie ju pridať: {body}"
    );

    let (_, body) = list("fields=Projekt=Neexistuje".into()).await;
    assert_eq!(tx_ids(&body), Vec::<String>::new(), "žiadna zhoda: {body}");

    // dva termíny naraz (AND) — ten istý term dvakrát, aby sa overilo, že
    // viazanie neposunulo parametre za štítkový filter
    let (_, body) = list("fields=Projekt=Export%20Projekt=Export".into()).await;
    assert_eq!(tx_ids(&body), vec![t2.clone()], "rovnaký term dvakrát = AND: {body}");

    let (status, body) = list("fields=Nepozname=x".into()).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "neznáme pole nesmie byť tiché: {body}"
    );
    assert_eq!(body["code"], "field_not_found", "{body}");
}

#[tokio::test]
async fn f18f_rez2_filteržiadakanonickej_hodnoty_a_odmietne_miesta_kde_neplatí() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, token, _seed) = book(&app, &shared, "rez2b").await;
    let acc = account(&app, &token, &book_id, "Hlavný").await;
    let _t1 = txn(&app, &token, &book_id, &acc, "2026-01-01").await;

    let dec = field(
        &app,
        &token,
        &book_id,
        json!({"entity": "transaction", "name": "Mnozstvo", "kind": "decimal", "precision": 2}),
    )
    .await;
    let multi = field(
        &app,
        &token,
        &book_id,
        json!({"entity": "transaction", "name": "Volba", "kind": "multichoice", "options": ["A", "B"]}),
    )
    .await;
    assert!(!dec.is_empty() && !multi.is_empty());

    // Nekanonická hodnota: 1.5 má jedno desatinné miesto, pole vyžaduje dve.
    // Tichá nezhoda by vyzerala ako „také pole nikto nepoužil“.
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions?fields=Mnozstvo=1.5"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "nekanonická hodnota: {body}");
    assert_eq!(body["code"], "field_value_format", "{body}");

    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions?fields=Mnozstvo=1.50"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "kanonická hodnota musí prejsť: {body}");
    assert_eq!(tx_ids(&body), Vec::<String>::new(), "bez hodnoty nič nesedí");

    // multichoice: rovnosť neznamená „obsahuje“, takže radšej 400 ako zlý
    // výsledok
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions?fields=Volba=A"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "multichoice filter: {body}");
    assert_eq!(body["code"], "field_filter_unsupported", "{body}");

    // účty: filter v tomto reze neplatí — tiché ignorovanie by klamalo
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/accounts?fields=Projekt=x"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "filter na účtoch: {body}");
    assert_eq!(body["code"], "field_filter_unsupported", "{body}");
}

#[tokio::test]
async fn f18f_rez2_d60_filter_podľa_hodnoty_používa_index() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, _owner, token, _seed) = book(&app, &shared, "rez2c").await;
    let fid = field(
        &app,
        &token,
        &book_id,
        json!({"entity": "transaction", "name": "Projekt", "kind": "text"}),
    )
    .await;
    assert!(!fid.is_empty());
    // Druhý term potrebuje vlastné pole: filter_sql neznáme meno odmieta
    // (400 field_not_found), takže dva termíny nad jedným poľom tu nie sú
    // platný podklad.
    let fid2 = field(
        &app,
        &token,
        &book_id,
        json!({"entity": "transaction", "name": "Mnozstvo", "kind": "decimal", "precision": 2}),
    )
    .await;
    assert!(!fid2.is_empty());

    let terms = finance::fields::parse_filter("Projekt=Dovoz Mnozstvo");
    let guard = shared.lock().unwrap_or_else(|p| p.into_inner());
    // start = 2, lebo v tomto testovanom dotaze je pred fragmentom len
    // `book_id` (?1). V reálnom liste predchádzajú štítkové parametre, a
    // práve preto `filter_sql` berie start ako argument — nie konštantu.
    let (frag, vals) =
        finance::fields::filter_sql(guard.read_conn(), &book_id, &terms, 2).expect("fragment");
    assert!(
        frag.contains(finance::fields::FILTER_EXISTS),
        "test plánuje ten istý fragment, ktorý generuje filter_sql"
    );
    // bez LIMITu: ide o tvar plánu filtra, nie o stránkovanie. Pevné
    // číslo v LIMITu by tu len pridalo ďalší placeholder a mätlo počet
    // viazaných parametrov.
    let sql = format!(
        "SELECT tx_id FROM fin_transaction t WHERE book_id = ?1 {frag} \
         ORDER BY date DESC, tx_id DESC"
    );
    let mut plan: Vec<String> = Vec::new();
    {
        // EXPLAIN QUERY PLAN má stĺpce (id, parent, notused, detail) —
        // bez neho by sa čítal výsledok dotazu, nie plán, a test by
        // prešiel na prázdnom vstupe. To je presne ten typ zelenej lode.
        let mut stmt = guard
            .read_conn()
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .expect("prepare");
        // parametre presne v poradí, ako ich fragment vygeneroval
        let rows = stmt
            .query_map(
                rusqlite::params![book_id, &vals[0], &vals[1], &vals[2]],
                |r| r.get::<_, String>(3),
            )
            .expect("query plan");
        for r in rows {
            plan.push(r.expect("riadok plánu"));
        }
    }
    let joined = plan.join(" | ");
    println!("EQP filter polí: {joined}");
    assert!(
        joined.contains("USING INDEX") || joined.contains("USING COVERING INDEX"),
        "D-60: filter musí ísť cez index, plán: {joined}"
    );
    assert!(
        !joined.contains("SCAN"),
        "D-60: plán nesmie obsahovať SCAN, plán: {joined}"
    );
    assert_eq!(vals.len(), 3, "field_id + hodnota + druhý term bez hodnoty");
}
