#![cfg(feature = "module-finance")]
//! **F18j rez 3 (MYHSN-85 / WI 61):** čítacie cesty rozpočtu — REST
//! `GET /m/finance/books/{b}/budgets` + WS dobehnutie (read view).
//!
//! Karta: rozpočet je fakt **logu** (`fin:<book_id>`), nie projekcie —
//! rez 2 definoval `apply` ako no-op (materializácia = migrácia V15,
//! D-100, sa nerobí). Čítací pohľad teda **skenuje log** a skladá
//! posledný fakt na `budget_id` (precedent `plans::plan_from_data`,
//! WI 59). **Žiadna migrácia, žiadna nová tabuľka, žiadny nový op typ** —
//! tento súbor dokazuje, že čítanie je aditívna vrstva nad existujúcim
//! zápisom.
//!
//! Čo hryzie (každý test menuje mechanizmus):
//! - `read_view_ukazuje_poslednu_hodnotu_nie_historiu` — dva `budget_set`
//!   na ten istý `budget_id` + `budget_delete`: pohľad má **jeden** riadok
//!   s poslednou sumou; naivny sken logu by vrátil 3–4 riadky;
//! - `idempotentne_volanie_rovnaka_odpoved` — dve rovnaké GET vrátenú
//!   **tú istú** odpoveď (žiadny kurzorový drift, žiadny vedľajší efekt);
//! - `not_manager_read_hryzie_podla_matice` — accountant/member/reader
//!   čítajú 200 (read je knižný pohľad), neverejník 404 `book_not_found`
//!   — nie 403, lebo kniha pre neho neexistuje (D-36);
//! - `strop_stranky_a_has_more_keyset_cursor` — `limit=2` z troch
//!   rozpočtov: `count=2`, `has_more=true`, druhá stránka cez quadrupliu
//!   cursoru; `limit=9999` sa **láme** na strop 500 a odpoved to hlási;
//! - `zly_filter_specificky_kod_nie_422_fallback` — `month=13` →
//!   400 `budget_period`, neznáma kategória → 400 `category_not_found`,
//!   polovičný cursor → 400 `keyset_incomplete`; **nikdy** 422 `rejected`;
//! - `minor_units_s_mierkou_z_currency_scale` — EUR "1250.00" →
//!   `amount_minor "125000"` + `currency_scale 2`; JPY "1250" → "1250" +
//!   scale 0 (D-68: i64 minor units ako reťazec, mierka z knihy, nie `f64`);
//! - `ws_dobehnutie_read_rozpcty_drzi_capability_model` — člen s watermarkom
//!   na kanál dostane `budget_set`/`budget_delete` v dobehnutí (WS read),
//!   klient bez kanála (watermark nevynárajúci sa nikde — ledger kanál nie
//!   je v epochách `HelloAck`) nedostane nič;
//! - `read_menu_knihy_zmenena_operaciou_vynecha_a_nahlasi_kod_budget_currency_mismatch`,
//!   `vypis_vynecha_riadok_v_inej_mene_a_nahlasi_skipped_currency_mismatch`,
//!   `strankovanie_nahlasi_vynechany_riadok_mimo_stranky` — WI 420
//!   (rozhodnutie riaditeľa **#4894**, voľba B): riadok v inej mene než kniha
//!   sa z výpisu **vynechá** a aditívne nahlási v `skipped_currency_mismatch`
//!   (`count` + `items` s `budget_id` a kódom `budget_currency_mismatch`);
//!   status ostáva 200 a zoznam vynechaných platí pre **celú kolekciu**, nie
//!   pre stránku;
//! - `wi438_nad_stropom_items_orezu_priznak_true`,
//!   `wi438_pod_stropom_items_uplne_priznak_false`,
//!   `wi438_count_nesmie_byt_odvodzene_z_items_len` — WI 438: `items`
//!   vynechaných je orezaná **ukážka** (strop 20, pinovaný testom), `count`
//!   ostáva plný počet kolekcie (D-37) a vždy-prítomné boolean pole
//!   `items_truncated` (štýl `has_more`, D-127) hovorí, či za ukážkou
//!   nasledujú ďalšie;
//! - `wi476_na_presnej_hranici_sa_orez_zacina_az_po_dvadsiatej_polozke` —
//!   WI 476: presne **20** (= strop) vynechaných je ešte **celá** ukážka
//!   s `items_truncated == false`; orez začína až pri 21. Položka pinovala
//!   hranicu `skipped_count > SKIPPED_ITEMS_STROP` — `skipped_count` sa
//!   počíta pred orezom, bez tohto testu by posun o jednu položku
//!   neprezradila žiadna pipeline;
//! - `zmluva_vypisu_rozpctov_d69` — kľúče odpovede viazané na fixtúru
//!   `contracts/finance/budgets_list.json` + chybové fixtúry nových kódov
//!   (D-69; FE kópia sa musí synchronizovať, D-81).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use futures::{SinkExt, StreamExt};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::modules::ModuleLimits;
use myhsn_core::record::{from_hex, to_hex, Envelope, Payload, RecordKind};
use myhsn_core::wire::{self, Header, Hello, HelloWatermark, MsgType, WIRE_VERSION};
use node::api::SharedStore;
use node::modules::finance::rest_accounts;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::connect_async;
use tower::ServiceExt; // oneshot

// --- helpery (zhodné s `finance_wi61_budgets.rs`) ---------------------------

fn store() -> SharedStore {
    Arc::new(Mutex::new(node::store::Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi61r3-test-media")),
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
    let json: Value = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|e| {
            panic!("nie JSON pre {method} {path} (status {status}): {e}")
        })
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

/// Kniha + kategória; vracia `(book_id, channel_hex, category_id, owner_id, token)`.
async fn book_with_category(
    app: &axum::Router,
    shared: &SharedStore,
    name: &str,
    currency: &str,
) -> (String, String, String, [u8; 32], String) {
    let seed = seed_for(&format!("book-{name}"));
    let (owner_id, token) = make_session(shared, &format!("owner-{name}"), &[&seed]);
    let (status, resp) = call(
        app,
        Method::POST,
        "/m/finance/books",
        Some(&token),
        Some(json!({"name": name, "template": "empty", "settings": {"currency": currency}})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kniha: {resp}");
    let book_id = resp["book"]["book_id"].as_str().unwrap().to_string();
    let channel_hex = resp["channel"].as_str().unwrap().to_string();
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/categories"),
        Some(&token),
        Some(json!({"name": "Jedlo", "kind": "expense"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "kategória: {resp}");
    let category_id = resp["category_id"].as_str().unwrap().to_string();
    (book_id, channel_hex, category_id, owner_id, token)
}

/// Prázdne limity = defaulty modulu (rovnako ako WS v `ws.rs`).
fn limits() -> ModuleLimits {
    ModuleLimits::new(BTreeMap::new())
}

fn budget_data(budget_id: &str, category_id: &str, year: i64, month: i64, amount: &str, currency: &str) -> Value {
    json!({
        "budget_id": budget_id,
        "category_id": category_id,
        "year": year,
        "month": month,
        "amount": amount,
        "currency": currency,
    })
}

/// Rozpočet zapíšeme **tou istou write-cestou** ako rez 2 (`submit_core` =
/// to isté jadro, ktoré volá REST aj WS `fin.op`). Čítací test nesmie
/// zapisovať zadnými vrátkami.
fn write_budget(
    shared: &SharedStore,
    owner: &[u8; 32],
    book_id: &str,
    op_id: &str,
    data: Value,
) {
    rest_accounts::submit_core(shared, &limits(), owner, book_id, "budget_set", data, None, op_id)
        .expect("budget_set");
}

fn delete_budget(shared: &SharedStore, owner: &[u8; 32], book_id: &str, op_id: &str, budget_id: &str) {
    rest_accounts::submit_core(
        shared,
        &limits(),
        owner,
        book_id,
        "budget_delete",
        json!({"budget_id": budget_id}),
        None,
        op_id,
    )
    .expect("budget_delete");
}

// --- WS helpery (minimálna kópia `finance_f18a.rs`) -------------------------

const RECV_TIMEOUT: Duration = Duration::from_secs(5);

async fn spawn_server(shared: SharedStore) -> (SocketAddr, axum::Router) {
    let app = router_with(shared);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let served = app.clone();
    tokio::spawn(async move {
        axum::serve(listener, served).await.unwrap();
    });
    (addr, app)
}

struct Client {
    sink: futures::stream::SplitSink<tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>, Message>,
    stream: futures::stream::SplitStream<tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>>,
}

impl Client {
    async fn connect(addr: SocketAddr) -> Self {
        let (ws, _resp) = connect_async(format!("ws://{addr}/ws")).await.unwrap();
        let (sink, stream) = ws.split();
        Self { sink, stream }
    }

    async fn send(&mut self, msg_type: MsgType, payload: &[u8]) {
        let header = Header {
            version: WIRE_VERSION,
            msg_type: msg_type as u8,
            channel: 0,
            len: payload.len() as u32,
        };
        self.sink
            .send(Message::Binary(wire::encode_frame(&header, payload).into()))
            .await
            .unwrap();
    }

    async fn frame(&mut self) -> (u8, Vec<u8>) {
        loop {
            let msg = tokio::time::timeout(RECV_TIMEOUT, self.stream.next())
                .await
                .expect("timeout: sprava nedosla v casovom okne")
                .expect("stream sa zavrel predcasne")
                .expect("chyba WebSocket");
            match msg {
                Message::Binary(bytes) => {
                    let (hdr, payload) = wire::decode_frame(&bytes).expect("platny frame");
                    return (hdr.msg_type, payload.to_vec());
                }
                Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => continue,
                other => panic!("neocekavana sprava: {other:?}"),
            }
        }
    }

    async fn hello(&mut self, watermarks: Vec<HelloWatermark>) -> myhsn_core::wire::HelloAck {
        self.send(
            MsgType::Hello,
            &wire::encode_hello(&Hello {
                proto_min: 0,
                proto_max: 0,
                // **cap `"channels"` je podmienka dobehnutia group kanálov**
                // (F14c §4: ledger kanál má owner → je group; bez capu uzol
                // nedoháňa ani neohlási epochu). Kapabilitou ostáva aj naďalej
                // neuhádnuteľné channel id — cap nič nedáva zadarmo.
                caps: vec!["sync".to_string(), "channels".to_string()],
                watermarks,
                session: None,
            }),
        )
        .await;
        let (msg_type, payload) = self.frame().await;
        assert_eq!(msg_type, MsgType::HelloAck as u8, "na Hello cakame HelloAck");
        wire::decode_hello_ack(&payload).unwrap()
    }

    async fn expect_quiet(&mut self) {
        let extra = tokio::time::timeout(RECV_TIMEOUT, self.stream.next()).await;
        match extra {
            Err(_) => {}
            Ok(Some(Ok(Message::Close(_)))) | Ok(None) => {}
            Ok(other) => panic!("cakane ticho, prislo: {other:?}"),
        }
    }
}

// --- testy ------------------------------------------------------------------

#[tokio::test]
async fn read_view_ukazuje_poslednu_hodnotu_nie_historiu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, cat, owner, token) =
        book_with_category(&app, &shared, "wi61r3-fold", "EUR").await;

    // A: dva sety na ten istý budget_id (100 → 250), B: nastavený a zmazaný
    let a = "11111111-1111-4111-8111-111111111111";
    let b = "22222222-2222-4222-8222-222222222222";
    write_budget(&shared, &owner, &book_id, "61000000-0000-4000-8000-000000000011",
        budget_data(a, &cat, 2026, 1, "100.00", "EUR"));
    write_budget(&shared, &owner, &book_id, "61000000-0000-4000-8000-000000000012",
        budget_data(a, &cat, 2026, 1, "250.00", "EUR"));
    write_budget(&shared, &owner, &book_id, "61000000-0000-4000-8000-000000000013",
        budget_data(b, &cat, 2026, 2, "50.00", "EUR"));
    delete_budget(&shared, &owner, &book_id, "61000000-0000-4000-8000-000000000014", b);

    let (status, body) = call(&app, Method::GET, &format!("/m/finance/books/{book_id}/budgets"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // **Hryzie to:** log má 4 rozpočtové operácie, pohľad **1 riadok** —
    // poslednú hodnotu A; B je von. Naivny sken by vrátil 3–4 riadky.
    assert_eq!(body["count"], json!(1), "pohľad = posledný fakt, nie história: {body}");
    assert_eq!(body["items"][0]["budget_id"], json!(a));
    assert_eq!(body["items"][0]["amount_minor"], json!("25000"), "platí 250.00, nie 100.00");
}

#[tokio::test]
async fn idempotentne_volanie_rovnaka_odpoved() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, cat, owner, token) =
        book_with_category(&app, &shared, "wi61r3-idem", "EUR").await;
    write_budget(&shared, &owner, &book_id, "61000000-0000-4000-8000-000000000021",
        budget_data("11111111-1111-4111-8111-111111111111", &cat, 2026, 1, "10.00", "EUR"));

    let path = format!("/m/finance/books/{book_id}/budgets");
    let (s1, b1) = call(&app, Method::GET, &path, Some(&token), None).await;
    let (s2, b2) = call(&app, Method::GET, &path, Some(&token), None).await;
    assert_eq!(s1, StatusCode::OK);
    assert_eq!(s2, StatusCode::OK, "druhé čítanie rovnaký status");
    assert_eq!(b1, b2, "čítanie nesmie meniť odpoveď ani stav");
}

#[tokio::test]
async fn not_manager_read_hryzie_podla_matice() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, cat, owner, token) =
        book_with_category(&app, &shared, "wi61r3-roles", "EUR").await;
    write_budget(&shared, &owner, &book_id, "61000000-0000-4000-8000-000000000031",
        budget_data("11111111-1111-4111-8111-111111111111", &cat, 2026, 1, "10.00", "EUR"));

    // všetky tri ne-zapisujúce role **čítajú** — read je knižný pohľad
    for role in ["accountant", "member", "reader"] {
        let seed = seed_for(&format!("{role}-wi61r3"));
        let (_id, tok) = make_session(&shared, &format!("{role}-wi61r3"), &[&seed]);
        let (status, resp) = call(
            &app,
            Method::POST,
            &format!("/m/finance/books/{book_id}/members"),
            Some(&token),
            Some(json!({"account": format!("{role}-wi61r3"), "role": role})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "member add {role}: {resp}");
        let (status, body) = call(&app, Method::GET, &format!("/m/finance/books/{book_id}/budgets"), Some(&tok), None).await;
        assert_eq!(status, StatusCode::OK, "{role} musí čítať rozpočty: {body}");
        assert_eq!(body["count"], json!(1));
    }

    // neverejník: 404 `book_not_found` (kniha pre neho neexistuje, D-36),
    // nie 403 — a certainly nie 200 s cudzími dátami
    let seed = seed_for("cudzak-wi61r3");
    let (_id, cudzak) = make_session(&shared, "cudzak-wi61r3", &[&seed]);
    let (status, body) = call(&app, Method::GET, &format!("/m/finance/books/{book_id}/budgets"), Some(&cudzak), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "neverejník nesmie čítať: {body}");
    assert_eq!(body["code"], json!("book_not_found"));
}

#[tokio::test]
async fn strop_stranky_a_has_more_keyset_cursor() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, cat, owner, token) =
        book_with_category(&app, &shared, "wi61r3-page", "EUR").await;
    // tri rozpočty v rôznych obdobiach — zoradenie (year, month, cat, id)
    for (i, (y, m)) in [(2026u64, 1u64), (2026, 2), (2026, 3)].iter().enumerate() {
        write_budget(&shared, &owner, &book_id, &format!("61000000-0000-4000-8000-00000000004{}", i + 1),
            budget_data(&format!("11111111-1111-4111-8111-11111111111{}", i + 1), &cat, *y as i64, *m as i64, "10.00", "EUR"));
    }

    // strana 1: limit 2 z troch
    let (status, body) = call(&app, Method::GET, &format!("/m/finance/books/{book_id}/budgets?limit=2"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], json!(2), "strop stránky platí: {body}");
    assert_eq!(body["has_more"], json!(true));
    assert_eq!(body["limit"], json!(2));
    assert_eq!(body["items"][0]["month"], json!(1), "deterministické poradie: {body}");

    // strana 2: cursor = quadruplia posledného riadku strany 1
    let last = &body["items"][1];
    let q = format!(
        "/m/finance/books/{book_id}/budgets?limit=2&after_year={}&after_month={}&after_category_id={}&after_budget_id={}",
        last["year"].as_i64().expect("year cislo"),
        last["month"].as_i64().expect("month cislo"),
        last["category_id"].as_str().expect("category_id retazec"),
        last["budget_id"].as_str().expect("budget_id retazec"),
    );
    let (status, body2) = call(&app, Method::GET, &q, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{body2}");
    assert_eq!(body2["count"], json!(1), "druhá strana má zvyšok: {body2}");
    assert_eq!(body2["has_more"], json!(false));
    assert_eq!(body2["items"][0]["month"], json!(3), "žiadny prekrývaný ani stratený riadok");

    // tvrdý strop: limit nad hranicou sa **láme** a odpoved to hlási
    let (status, body) = call(&app, Method::GET, &format!("/m/finance/books/{book_id}/budgets?limit=9999"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["limit"], json!(500), "strop stránky je konštanta, nie vôľa klienta");
}

#[tokio::test]
async fn zly_filter_specificky_kod_nie_422_fallback() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, cat, owner, token) =
        book_with_category(&app, &shared, "wi61r3-codes", "EUR").await;
    write_budget(&shared, &owner, &book_id, "61000000-0000-4000-8000-000000000051",
        budget_data("11111111-1111-4111-8111-111111111111", &cat, 2026, 1, "10.00", "EUR"));

    let cases: Vec<(&str, u16, &str)> = vec![
        ("month=13", 400, "budget_period"),
        ("month=0", 400, "budget_period"),
        ("year=0", 400, "budget_period"),
        ("year=abc", 400, "budget_period"),
        ("category_id=00000000-0000-4000-8000-000000000000", 400, "category_not_found"),
        ("after_year=2026", 400, "keyset_incomplete"),
        ("after_budget_id=11111111-1111-4111-8111-111111111111", 400, "keyset_incomplete"),
    ];
    for (query, want_status, want_code) in cases {
        let (status, body) = call(&app, Method::GET, &format!("/m/finance/books/{book_id}/budgets?{query}"), Some(&token), None).await;
        assert_eq!(status.as_u16(), want_status, "filter `{query}`: {body}");
        assert_eq!(body["code"], json!(want_code), "filter `{query}` musí mať konkrétny kód, nie fallback: {body}");
        // **Hryzie to:** 422 `rejected` je fallback neznámej chyby — zlý
        // filter k nemu nikdy nesmie spadnúť
        assert_ne!(body["code"], json!("rejected"), "fallback pre `{query}`: {body}");
    }
}

#[tokio::test]
async fn minor_units_s_mierkou_z_currency_scale() {
    let shared = store();
    let app = router_with(shared.clone());

    // EUR: mierka 2 → "1250.00" = 125000 minor units
    let (book_eur, _ch, cat_eur, owner_eur, tok_eur) =
        book_with_category(&app, &shared, "wi61r3-eur", "EUR").await;
    write_budget(&shared, &owner_eur, &book_eur, "61000000-0000-4000-8000-000000000061",
        budget_data("11111111-1111-4111-8111-111111111111", &cat_eur, 2026, 1, "1250.00", "EUR"));
    let (status, body) = call(&app, Method::GET, &format!("/m/finance/books/{book_eur}/budgets"), Some(&tok_eur), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["items"][0]["amount_minor"], json!("125000"), "D-68: minor units ako reťazec");
    assert_eq!(body["items"][0]["currency_scale"], json!(2), "mierka z knihy (D-75)");
    assert!(body["items"][0]["amount_minor"].is_string(), "i64 na drôt nikdy nie JSON number");

    // JPY: mierka 0 → "1250" = 1250 minor units, žiadne desatinné miesta
    let (book_jpy, _ch, cat_jpy, owner_jpy, tok_jpy) =
        book_with_category(&app, &shared, "wi61r3-jpy", "JPY").await;
    write_budget(&shared, &owner_jpy, &book_jpy, "61000000-0000-4000-8000-000000000062",
        budget_data("11111111-1111-4111-8111-111111111111", &cat_jpy, 2026, 1, "1250", "JPY"));
    let (status, body) = call(&app, Method::GET, &format!("/m/finance/books/{book_jpy}/budgets"), Some(&tok_jpy), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["items"][0]["amount_minor"], json!("1250"), "JPY nemá minor zlomky");
    assert_eq!(body["items"][0]["currency_scale"], json!(0));
}

#[tokio::test]
async fn ws_dobehnutie_read_rozpcty_drzi_capability_model() {
    let shared = store();
    let (addr, app) = spawn_server(shared.clone()).await;
    let (book_id, channel_hex, cat, owner, _token) =
        book_with_category(&app, &shared, "wi61r3-ws", "EUR").await;
    write_budget(&shared, &owner, &book_id, "61000000-0000-4000-8000-000000000071",
        budget_data("11111111-1111-4111-8111-111111111111", &cat, 2026, 1, "10.00", "EUR"));
    write_budget(&shared, &owner, &book_id, "61000000-0000-4000-8000-000000000072",
        budget_data("11111111-1111-4111-8111-111111111111", &cat, 2026, 1, "20.00", "EUR"));
    delete_budget(&shared, &owner, &book_id, "61000000-0000-4000-8000-000000000073",
        "22222222-2222-4222-8222-222222222222");

    let ch_bytes = from_hex(&channel_hex).expect("channel hex z odpovede knihy");
    let channel: [u8; 32] = ch_bytes.try_into().expect("channel id je 32 bajtov");

    // **WS read = dobehnutie** (B5: WS relácia nemá autentizáciu, kľúčom je
    // neuhádnuteľné channel id — D-35/D-30). Člen, ktorému kniha kanál
    // vydala, si ho vyžiada watermarkom (0,0) a dostane rozpočtové operácie.
    let mut c = Client::connect(addr).await;
    let ack = c.hello(vec![HelloWatermark { channel, node_epoch: 0, node_seq: 0 }]).await;
    assert!(
        !ack.epochs.iter().any(|e| e.channel == channel),
        "ledger kanál sa nesmie objaviť v epochách — inak by bol čitateľný komukoľvek"
    );
    let mut op_types: Vec<String> = Vec::new();
    // dobehnutie chodí hneď po HelloAck ako Record frames; čítame, kým
    // neprídu dve rozpočtové operácie + delete (strop iterácie proti smyčke)
    for _ in 0..50 {
        let (msg_type, payload) = c.frame().await;
        if msg_type != MsgType::Record as u8 {
            continue;
        }
        let env = Envelope::decode(&payload).expect("platná obálka");
        if env.kind != RecordKind::FinOp {
            continue;
        }
        if let Ok(Payload::FinOp { op }) = env.payload() {
            let v: Value = serde_json::from_str(&op).expect("fin.op JSON");
            // surový fin.op má kľúč `type` (parse_op_in, finance.rs:1634) —
            // `op_type` je až meno v parsovanom štruktúre
            op_types.push(v["type"].as_str().unwrap_or_default().to_string());
        }
        if op_types.iter().filter(|t| t.starts_with("budget_")).count() >= 3 {
            break;
        }
    }
    assert!(op_types.iter().any(|t| t == "budget_set"), "WS dobehnutie musí priniesť budget_set: {op_types:?}");
    assert!(op_types.iter().any(|t| t == "budget_delete"), "WS dobehnutie prináša aj delete: {op_types:?}");

    // **Kapabilita:** klient, ktorý channel id nepozná (ledger kanál nie je
    // v epochách ani v `GET /channels`), nedostane nič — WS read je viazaný
    // na poznanie neuhádnuteľného id, nie na rolu.
    let mut c2 = Client::connect(addr).await;
    c2.hello(vec![]).await;
    c2.expect_quiet().await;
}

// --- WI 400 → WI 420: read cesta — riadok v inej mene sa vynechá a nahlási --

/// **WI 420 (rozhodnutie riaditeľa #4894, voľba B) — read cesta
/// `GET /m/finance/books/{b}/budgets`.** Pôvodný test tejto karty
/// (`read_menu_knihy_zmenena_operaciou_pinuje_kod_budget_currency`) pinoval
/// **400 + kód `budget_currency`** nad celou kolekciou. #4894 tú semantiku
/// **ruší**: jeden zlý riadok nesmie používateľovi zobrať celý zoznam, keď
/// nezhoda vznikla povolenou operáciou (zmena meny knihy). Test je prepísaný
/// na novú semantiku — **200**, vynechaný riadok aditívne nahlásený.
///
/// Write guard (`budgets::gate`) sa **nemení**: zápis v inej mene odmietne
/// brána stále kódom `budget_currency` (fixtúra
/// `contracts/finance/error_budget_currency_write.json`, WI 357; testy
/// `wi336_budget_write_rest.rs`, `finance_wi61_budgets.rs`). Read vetva
/// preto vzniká až keď **kniha zmení menu po zápise rozpočtu** — operáciou
/// `book_settings_update` (`PUT …/settings`), ktorej brána kontroluje **rolu
/// a verziu**, nie prítomnosť rozpočtov; zmenu meny neodmieta a **surový SQL
/// netreba** (precedent `finance_f18c_accounts.rs:634` zostal nepoužitý).
///
/// Čo test tvrdí:
/// 1. zápis v menu knihy prejde a výpis je **200** s nulovým
///    `skipped_currency_mismatch` (referenčný stav pred zmenou meny);
/// 2. menu knihy zmení **operácia** (`PUT …/settings`, `expected_version` z
///    `GET …/settings`); CZK má ISO škálu 2, klient ju deklarovať nemusí
///    (D-75);
/// 3. `GET …/budgets` → **200**, nie 400: odpoveď nesmie niesť chybovú
///    obálku — starý kód `budget_currency` nie je na tejto ceste dostupný;
/// 4. vynechaný riadok je nahlásený v `skipped_currency_mismatch`
///    (`count == 1`, `items[0].budget_id` menuje rozpočet, kód
///    `budget_currency_mismatch`) a **nie je** v `items[]`;
/// 5. kontraktová fixtúra read cesty s jedným vynechaným riadkom
///    (`budgets_list_skipped_currency.json`) — **nepíšem ju rukou**, generuje
///    ju tento test z živého handlera (`UPDATE_CONTRACTS=1`) a bez premennej
///    porovnáva bajt od bajtu (D-69). Pôvodná error fixtúra
///    `error_budget_currency_read.json` generoval **práve tento test** a
///    nič iné ju nečítalo — semantikou #4894 osirela, takže z kontraktov
///    mizne s ním (odstránenie kontraktovej položky; FE kópie rieši sync
///    bot, D-81/D-123);
/// 6. druhý rozpočet v NOVEJ mene (brána ho dovolí) sa servíruje normálne a
///    vynechaná riadka zostáva nahlásená vedľa neho — výpis ostáva použiteľný;
/// 7. zoznam vynechaných platí pre **kolekciu** (filter + cursor): keyset
///    cursor nad nezhodnou riadkou ju dostane mimo kolekciu a stránka ju
///    už nehlási.
#[tokio::test]
async fn read_menu_knihy_zmenena_operaciou_vynecha_a_nahlasi_kod_budget_currency_mismatch() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, cat, owner, token) =
        book_with_category(&app, &shared, "wi400-cur", "EUR").await;
    let coll = format!("/m/finance/books/{book_id}/budgets");
    // rozpočet v EUR (pôvodná menu knihy), sortuje sa ako prvý
    let stary: &str = "11111111-1111-4111-8111-111111111111";

    // --- 1) zápis v menu knihy: táto cesta prejde ---------------------------
    write_budget(
        &shared,
        &owner,
        &book_id,
        "61000000-0000-4000-8000-000000000091",
        budget_data(stary, &cat, 2026, 1, "10.00", "EUR"),
    );
    let (status, body) = call(&app, Method::GET, &coll, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "pred zmenou meny musi vypis prejst: {body}");
    assert_eq!(body["count"], json!(1), "referenčný stav: {body}");
    // aditívne pole existuje aj v referenčnom stave — nič vynechané
    assert_eq!(body["skipped_currency_mismatch"]["count"], json!(0), "referenčný stav bez vynechaných: {body}");
    assert_eq!(body["skipped_currency_mismatch"]["items"], json!([]), "referenčný stav bez vynechaných: {body}");

    // --- 2) zmenu meny robí OPERÁCIA, nie SQL -------------------------------
    let (status, settings) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/settings"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "GET settings: {settings}");
    assert_eq!(settings["settings"]["currency"], json!("EUR"), "výchozia menu: {settings}");
    let version = settings["version"].as_i64().expect("version cislo");
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/settings"),
        Some(&token),
        Some(json!({"expected_version": version, "currency": "CZK"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "book_settings_update: {resp}");
    assert_eq!(resp["book"]["currency"], json!("CZK"), "mena knihy je CZK: {resp}");
    assert_eq!(resp["book"]["currency_scale"], json!(2), "CZK ISO škála (D-75): {resp}");

    // --- 3) + 4) nová semantika (#4894 B): 200 + vynechaný riadok nahlásený --
    let (status, body) = call(&app, Method::GET, &coll, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "riadok v inej mene nesmie zničiť výpis: {body}");
    // stará 400 cesta je preč: 200 odpoveď nesmie niesť chybovú obálku
    assert!(body.get("code").is_none(), "200 odpoveď nesmie mať kód chyby: {body}");
    assert_eq!(body["count"], json!(0), "jediná riadka je v inej mene: {body}");
    assert_eq!(body["items"], json!([]), "vynechaný riadok nesmie byť v items[]: {body}");
    let sk = body["skipped_currency_mismatch"].clone();
    assert_eq!(sk["count"], json!(1), "jedna riadka vynechaná: {body}");
    assert_eq!(sk["items"][0]["budget_id"], json!(stary), "vynechaná riadka je menujúca rozpočet: {body}");
    // D-127: klient rozlišuje podľa KÓDU, nie podľa vety — pinujeme kód.
    assert_eq!(sk["items"][0]["code"], json!("budget_currency_mismatch"), "kod musi byt budget_currency_mismatch: {body}");

    // --- 4b) kontraktová fixtúra read cesty s jedným vynechaným riadkom (D-69) --
    // Fixtúru **nepíšem rukou** — píše ju tento test zo skutočnej odpovede
    // živého handlera (`UPDATE_CONTRACTS=1`) a bez premennej ju porovnáva
    // bajt od bajtu, teda v režime, v akom beží job `contracts`. Normalizácia
    // netreba: `budget_id` je v teste konštanta (`stary`) a odpoveď neobsahuje
    // žiadne generované id ani pečiatky.
    let fx = json!({
        "klice": sorted_keys(&body),
        "skipped": sk,
    });
    write_or_compare("budgets_list_skipped_currency.json", &fx);

    // --- 5) druhý rozpočet v NOVEJ mene: výpis je použiteľný ----------------
    // Brána `budgets::gate` ho dovolí (mena sedí k novej menu knihy) —
    // servíruje sa normálne a vynechaná riadka zostáva nahlásená vedľa neho.
    write_budget(
        &shared,
        &owner,
        &book_id,
        "61000000-0000-4000-8000-000000000092",
        budget_data("11111111-1111-4111-8111-111111111112", &cat, 2026, 2, "10.00", "CZK"),
    );
    let (status, body) = call(&app, Method::GET, &coll, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "zhodná riadka sa servíruje: {body}");
    assert_eq!(body["count"], json!(1), "platný riadok je vo výpise: {body}");
    assert_eq!(body["items"][0]["budget_id"], json!("11111111-1111-4111-8111-111111111112"), "obsah stránky: {body}");
    assert_eq!(body["skipped_currency_mismatch"]["count"], json!(1), "vynechaná riadka je nahlásená vedľa platných: {body}");
    for it in body["items"].as_array().expect("items array") {
        assert_ne!(it["budget_id"], json!(stary), "vynechaná riadka nesmie byť v items[]: {body}");
    }

    // --- 6) zoznam vynechaných platí pre kolekciu (filter + cursor) ---------
    // Keyset cursor nad nezhodnou riadkou ju dostane mimo kolekciu — stránka
    // ju už nehlási, lebo nie je nad čím stránkovať.
    let stranka = format!(
        "{coll}?after_year=2026&after_month=1&after_category_id={}&after_budget_id={}",
        cat, stary
    );
    let (status, ok) = call(&app, Method::GET, &stranka, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "stránka bez nezhodnej riadky: {ok}");
    assert_eq!(ok["count"], json!(1), "zbierajú sa len zhodné riadky: {ok}");
    assert_eq!(ok["items"][0]["currency"], json!("CZK"), "obsah stránky: {ok}");
    assert_eq!(ok["skipped_currency_mismatch"]["count"], json!(0), "riadok pred cursorom nie je v kolekcii, nehlási sa: {ok}");
}

// --- WI 420 (#4894 B): jeden cudzojazyčný riadok nesmie zničiť výpis --------

/// **WI 420 — rozhodnutie #4894 (B):** kniha s viacerými rozpočtami, **jeden**
/// v inej mene (menu knihy zmenená povolenou operáciou `book_settings_update`
/// po zápise). Výpis je **200**: platné riadky sa servírujú, cudzí riadok sa
/// vynechá a aditívne nahlási v `skipped_currency_mismatch` (`count` + `items`
/// s `budget_id` a kódom `budget_currency_mismatch` — klient rozlišuje podľa
/// kódu, D-127). Vynechaný riadok **nie je** v `items[]`.
#[tokio::test]
async fn vypis_vynecha_riadok_v_inej_mene_a_nahlasi_skipped_currency_mismatch() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, cat, owner, token) =
        book_with_category(&app, &shared, "wi420-one-foreign", "EUR").await;
    let coll = format!("/m/finance/books/{book_id}/budgets");

    // rozpočet v EUR — po zmene meny knihy cudzí (mesiac 1, sortuje sa prvý)
    let cudz: &str = "11111111-1111-4111-8111-111111111201";
    write_budget(
        &shared,
        &owner,
        &book_id,
        "61000000-0000-4000-8000-000000000201",
        budget_data(cudz, &cat, 2026, 1, "10.00", "EUR"),
    );
    // menu knihy zmení operácia (EUR → CZK), nie SQL
    let (status, settings) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/settings"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "GET settings: {settings}");
    let version = settings["version"].as_i64().expect("version cislo");
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/settings"),
        Some(&token),
        Some(json!({"expected_version": version, "currency": "CZK"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "book_settings_update: {resp}");

    // dva rozpočty v NOVEJ mene — brána ich dovolí, sú platné
    let dz1: &str = "11111111-1111-4111-8111-111111111202";
    let dz2: &str = "11111111-1111-4111-8111-111111111203";
    write_budget(
        &shared,
        &owner,
        &book_id,
        "61000000-0000-4000-8000-000000000202",
        budget_data(dz1, &cat, 2026, 2, "20.00", "CZK"),
    );
    write_budget(
        &shared,
        &owner,
        &book_id,
        "61000000-0000-4000-8000-000000000203",
        budget_data(dz2, &cat, 2026, 3, "30.00", "CZK"),
    );

    let (status, body) = call(&app, Method::GET, &coll, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "jeden cudzí riadok nesmie zničiť výpis: {body}");
    assert_eq!(body["count"], json!(2), "obe platné riadky sa servírujú: {body}");
    let ids: Vec<&str> = body["items"]
        .as_array()
        .expect("items array")
        .iter()
        .map(|it| it["budget_id"].as_str().expect("budget_id"))
        .collect();
    assert_eq!(ids, vec![dz1, dz2], "items obsahuje len platné riadky v poradí ORDER: {body}");
    assert!(!ids.contains(&cudz), "vynechaný riadok nesmie byť v items[]: {body}");
    let sk = &body["skipped_currency_mismatch"];
    assert_eq!(sk["count"], json!(1), "jedna riadka vynechaná: {body}");
    assert_eq!(sk["items"][0]["budget_id"], json!(cudz), "vynechaná riadka je menujúca rozpočet: {body}");
    // D-127: klient rozlišuje podľa KÓDU, nie podľa textu
    assert_eq!(sk["items"][0]["code"], json!("budget_currency_mismatch"), "kod musi byt budget_currency_mismatch: {body}");
}

/// **WI 420 — zoznam vynechaných platí pre CELÚ kolekciu, nie pre stránku
/// (#4894):** cudzí riadok sortuje sa **až za** oboma platnými (mesiac 3) a
/// stránka s `limit=1` obsahuje len prvú platnú riadku (mesiac 1). Cudzí
/// riadok nie je na stránke — a odpoveď ho stále nahlási: `count` aj `items`
/// sa počítajú nad celou kolekciou pred `truncate`. (Mutácia, ktorá počíta
/// vynechaných až po stránkovaní, tu zčervenie.)
#[tokio::test]
async fn strankovanie_nahlasi_vynechany_riadok_mimo_stranky() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, cat, owner, token) =
        book_with_category(&app, &shared, "wi420-page-skip", "EUR").await;
    let coll = format!("/m/finance/books/{book_id}/budgets");

    // cudzí riadok: EUR, mesiac 3 — po zmene meny sortuje sa AŽ ZA platné
    let cudz: &str = "11111111-1111-4111-8111-111111111211";
    write_budget(
        &shared,
        &owner,
        &book_id,
        "61000000-0000-4000-8000-000000000211",
        budget_data(cudz, &cat, 2026, 3, "10.00", "EUR"),
    );
    let (status, settings) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/settings"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "GET settings: {settings}");
    let version = settings["version"].as_i64().expect("version cislo");
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/settings"),
        Some(&token),
        Some(json!({"expected_version": version, "currency": "CZK"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "book_settings_update: {resp}");

    // platné riadky v novej mene: mesiace 1, 2 — sortujú sa pred cudzí
    let dz1: &str = "11111111-1111-4111-8111-111111111212";
    let dz2: &str = "11111111-1111-4111-8111-111111111213";
    write_budget(
        &shared,
        &owner,
        &book_id,
        "61000000-0000-4000-8000-000000000212",
        budget_data(dz1, &cat, 2026, 1, "20.00", "CZK"),
    );
    write_budget(
        &shared,
        &owner,
        &book_id,
        "61000000-0000-4000-8000-000000000213",
        budget_data(dz2, &cat, 2026, 2, "30.00", "CZK"),
    );

    // stránka = len mesiac 1; cudzí riadok (mesiac 3) na nej NIE JE
    let (status, body) = call(&app, Method::GET, &format!("{coll}?limit=1"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "stránkovanie nad platnými riadkami: {body}");
    assert_eq!(body["count"], json!(1), "stránka má jednu platnú riadku: {body}");
    assert_eq!(body["items"][0]["budget_id"], json!(dz1), "obsah stránky: {body}");
    assert_eq!(body["has_more"], json!(true), "za stránkou je ďalšia platná riadka: {body}");
    // a napriek tomu je cudzí riadok nahlásený — počítaný nad celou kolekciou
    let sk = &body["skipped_currency_mismatch"];
    assert_eq!(sk["count"], json!(1), "vynechaný riadok mimo stránky sa stále nahlási: {body}");
    assert_eq!(sk["items"][0]["budget_id"], json!(cudz), "ide práve o cudzí riadok z mesiaca 3: {body}");
    assert_eq!(sk["items"][0]["code"], json!("budget_currency_mismatch"), "kod riadky (D-127): {body}");
}

// --- WI 438: strop ukážky v skipped_currency_mismatch.items -----------------

/// Pomocník WI 438: zapíše `n` rozpočtov v EUR (pôvodná menu knihy) so
/// **zhodným** `(year, month, category_id)` — o poradie orezania teda
/// rozhoduje iba `budget_id`, ktoré generujeme vzostupne (fixná šírka,
/// nulami doplnená → lexikografické = číselné poradie, deterministické).
/// Následne **operácia** `book_settings_update` zmení menu knihy na CZK,
/// čím sa všetkých `n` riadkov stane nezhodnými (WI 420 semantika).
/// Vracia očakávané `budget_id` poradie (po `view_key`).
async fn wi438_foreign_book(
    app: &axum::Router,
    shared: &SharedStore,
    name: &str,
    n: usize,
) -> (String, String, Vec<String>) {
    let (book_id, _ch, cat, owner, token) = book_with_category(app, shared, name, "EUR").await;
    let mut ids = Vec::with_capacity(n);
    for i in 0..n {
        let budget_id = format!("11111111-1111-4111-8111-{:012}", 0x4380_0000 + i);
        let op_id = format!("61000000-0000-4000-8000-{:012}", 0x4380_0000 + i);
        write_budget(
            shared,
            &owner,
            &book_id,
            &op_id,
            budget_data(&budget_id, &cat, 2026, 1, "10.00", "EUR"),
        );
        ids.push(budget_id);
    }
    let (status, settings) = call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/settings"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "GET settings: {settings}");
    let version = settings["version"].as_i64().expect("version cislo");
    let (status, resp) = call(
        app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/settings"),
        Some(&token),
        Some(json!({"expected_version": version, "currency": "CZK"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "book_settings_update: {resp}");
    (book_id, token, ids)
}

/// **WI 438 — nad stropom:** kniha s **25** vynechanými riadkami (viac než
/// strop 20). `items` je orezaná presne na **20** (strop pinoval tento test,
/// nie komentár), `count` je **plných 25** (celá kolekcia, D-37) a
/// `items_truncated` je `true`. Orezaná ukážka je prvých 20 v
/// deterministickom poradí `view_key` — identické orezanie pri každom
/// volaní (minca by bola, keby dopyt neradil; `fold_budget_ops` triedi).
#[tokio::test]
async fn wi438_nad_stropom_items_orezu_priznak_true() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, ids) = wi438_foreign_book(&app, &shared, "wi438-over-cap", 25).await;

    let (status, body) = call(&app, Method::GET, &format!("/m/finance/books/{book_id}/budgets"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "výpis s 25 nezhodnými riadkami: {body}");
    let sk = &body["skipped_currency_mismatch"];
    // strop: presne 20 položiek (pinned hodnota — zmena konštanty tu zčervenie)
    let items = sk["items"].as_array().expect("items array");
    assert_eq!(items.len(), 20, "items je orezaná presne na strop 20: {body}");
    // count NIE je dĺžka orezaného zoznamu — platí pre celú kolekciu (D-37)
    assert_eq!(sk["count"], json!(25), "count je plný počet kolekcie, nie items.len(): {body}");
    assert!(sk["count"].as_u64().expect("count") > items.len() as u64, "count > items.len() pri orezaní: {body}");
    // vždy-prítomný boolean príznak (D-127): klient sa rozhoduje podľa pola
    assert_eq!(sk["items_truncated"], json!(true), "príznak orezania musí byt true: {body}");
    // deterministické orezanie: prvých 20 podľa view_key (rovnaké pri 2. volaní)
    let got: Vec<&str> = items.iter().map(|it| it["budget_id"].as_str().expect("budget_id")).collect();
    assert_eq!(got, ids[..20], "ukážka je prvých 20 v poradí view_key: {body}");
    for it in items {
        assert_eq!(it["code"], json!("budget_currency_mismatch"), "kod riadky (D-127): {body}");
    }
    // 21.–25. riadok v ukážke nie je — ale v count sú
    for extra in &ids[20..] {
        assert!(!got.contains(&extra.as_str()), "riadok za stropom nesmie byt v ukážke: {body}");
    }
    // stabilita: druhé volanie oreže tú istú ukážku (poradie nie je minca)
    let (_, body2) = call(&app, Method::GET, &format!("/m/finance/books/{book_id}/budgets"), Some(&token), None).await;
    let got2: Vec<&str> = body2["skipped_currency_mismatch"]["items"]
        .as_array()
        .expect("items array")
        .iter()
        .map(|it| it["budget_id"].as_str().expect("budget_id"))
        .collect();
    assert_eq!(got, got2, "orezanie musi byt deterministické medzi volaniami: {body2}");
}

/// **WI 438 — pod stropom:** kniha s **3** vynechanými riadkami (menej než
/// strop). `items` je **úplná** (3 položky), `count` sedí (3),
/// `items_truncated` je `false`. Príznak je prítomný aj v **nulovom**
/// referenčnom stave pred zmenou meny (vždy-prítomné pole, nie kľúč).
#[tokio::test]
async fn wi438_pod_stropom_items_uplne_priznak_false() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, cat, owner, token) =
        book_with_category(&app, &shared, "wi438-under-cap", "EUR").await;
    let coll = format!("/m/finance/books/{book_id}/budgets");

    // referenčný stav: 1 platný EUR rozpočet, žiadny vynechaný →
    // príznak musí byť prítomný aj tu (false), nie podmienený kľúč
    write_budget(
        &shared,
        &owner,
        &book_id,
        "61000000-0000-4000-8000-0000000438f0",
        budget_data("11111111-1111-4111-8111-0000000438f0", &cat, 2026, 6, "10.00", "EUR"),
    );
    let (status, body) = call(&app, Method::GET, &coll, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "referenčný stav: {body}");
    assert_eq!(
        body["skipped_currency_mismatch"]["items_truncated"],
        json!(false),
        "priznak je vzdy-pritomny aj pri nulovych vynechanych: {body}"
    );

    // 3 cudzie riadky v EUR (mesiace 1..=3) + zmena meny operáciou na CZK;
    // referenčný EUR rozpočet (mesiac 6) sa po zmene meny stane cudzím tiež,
    // ale ten sa do výpočtu pod stropom nepočíta — meníme ho pred GETom na
    // CZK, aby ostal platný a test meral presne 3 vynechané.
    for i in 0..3usize {
        let budget_id = format!("11111111-1111-4111-8111-{:012}", 0x4380_0000 + i);
        let op_id = format!("61000000-0000-4000-8000-{:012}", 0x4380_0000 + i);
        write_budget(
            &shared,
            &owner,
            &book_id,
            &op_id,
            budget_data(&budget_id, &cat, 2026, 1 + i as i64, "10.00", "EUR"),
        );
    }
    let (status, settings) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/settings"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "GET settings: {settings}");
    let version = settings["version"].as_i64().expect("version cislo");
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/settings"),
        Some(&token),
        Some(json!({"expected_version": version, "currency": "CZK"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "book_settings_update: {resp}");
    // referenčný rozpočet prepíš tou istou operáciou v NOVEJ mene — brána
    // ho dovolí (mena sedí) a zostane platný; vynechané sú presne 3
    write_budget(
        &shared,
        &owner,
        &book_id,
        "61000000-0000-4000-8000-0000000438f1",
        budget_data("11111111-1111-4111-8111-0000000438f0", &cat, 2026, 6, "10.00", "CZK"),
    );

    let (status, body) = call(&app, Method::GET, &coll, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "výpis pod stropom: {body}");
    let sk = &body["skipped_currency_mismatch"];
    let items = sk["items"].as_array().expect("items array");
    assert_eq!(items.len(), 3, "items je uplna — pod stropom sa neorezava: {body}");
    assert_eq!(sk["count"], json!(3), "count sedi s uplnym zoznamom: {body}");
    assert_eq!(sk["count"].as_u64().expect("count"), items.len() as u64, "pod stropom: count == items.len(): {body}");
    assert_eq!(sk["items_truncated"], json!(false), "priznak orezania musi byt false: {body}");
    // platný CZK riadok sa servíruje normálne
    assert_eq!(body["count"], json!(1), "platny riadok je vo vypise: {body}");
}

/// **WI 438 — strážca D-37:** presne **strop+1** (21) vynechaných riadkov.
/// Ak by implementácia odvodila `count` z dĺžky orezaného `items` (presne
/// tá past, D-37), `count` by bol 20 a test zčervenie — tu je `count == 21`
/// a tvrdá asercia `count > items.len()`.
#[tokio::test]
async fn wi438_count_nesmie_byt_odvodzene_z_items_len() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, token, _ids) = wi438_foreign_book(&app, &shared, "wi438-cap-plus-one", 21).await;

    let (status, body) = call(&app, Method::GET, &format!("/m/finance/books/{book_id}/budgets"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "výpis so 21 nezhodnými riadkami: {body}");
    let sk = &body["skipped_currency_mismatch"];
    let items = sk["items"].as_array().expect("items array");
    assert_eq!(items.len(), 20, "items orezaná na strop 20: {body}");
    assert_eq!(sk["count"], json!(21), "count nesmie byt odvodzene z items.len() (D-37): {body}");
    assert!(
        sk["count"].as_u64().expect("count") > items.len() as u64,
        "pri orezaní MUSI platit count > items.len(): {body}"
    );
    assert_eq!(sk["items_truncated"], json!(true), "pri orezaní musí byt príznak true: {body}");
}

/// **WI 476 — presná hranica orezu:** kniha s **presne 20** vynechanými
/// riadkami (presne `SKIPPED_ITEMS_STROP`). `count` je 20, `items` má
/// **20** položiek a `items_truncated` je **false** — orez sa začína až
/// *po* dvadsiatej položke (`skipped_count > SKIPPED_ITEMS_STROP`,
/// `rest_budgets.rs:276`). Hranica je pripnutá práve tu preto, lebo
/// `skipped_count` sa počíta **pred** orezom (`:268`) a posun porovnania
/// o jednu položku (`>` → `>=`) by inak neprezradila žiadna pipeline:
/// susedné `wi438_*` testy merajú 25/21 (nad stropom) a 3 (pod stropom),
/// presnú 20 nekontroluje nič.
#[tokio::test]
async fn wi476_na_presnej_hranici_sa_orez_zacina_az_po_dvadsiatej_polozke() {
    let shared = store();
    let app = router_with(shared.clone());
    // presne 20 cudzích riadkov: EUR rozpočty + zmena meny knihy na CZK
    // (rovnaký helper ako susedné wi438_* testy, n = 20 = presne strop)
    let (book_id, token, ids) = wi438_foreign_book(&app, &shared, "wi476-exact-cap", 20).await;

    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/budgets"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "výpis s presne 20 nezhodnými riadkami: {body}");
    let sk = &body["skipped_currency_mismatch"];
    // count: plných 20 — kolekcii nič nechýba, orez ešte nebehol
    assert_eq!(sk["count"], json!(20), "count je presne strop 20: {body}");
    // items: žiadny orez ešte nenastal — ukážka je celá kolekcia
    let items = sk["items"].as_array().expect("items array");
    assert_eq!(items.len(), 20, "pri presne 20 sa ešte neorezáva — items má 20: {body}");
    // vždy-prítomný boolean príznak (D-127): na hranici false, orez až po 20.
    assert_eq!(
        sk["items_truncated"],
        json!(false),
        "na presnej hranici 20 musí byt priznak false (orez az po dvadsiatej): {body}"
    );
    // deterministické poradie: ukážka = celá kolekcia v poradí view_key
    let got: Vec<&str> = items.iter().map(|it| it["budget_id"].as_str().expect("budget_id")).collect();
    assert_eq!(got, ids[..], "pri presne 20 je ukážka celá kolekcia v poradí view_key: {body}");
}

// --- zmluvy (D-69) -----------------------------------------------------------

fn contracts_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../contracts/finance")
}

/// Vzor `write_or_compare` z `finance_f18d_rest.rs`: fixtúru generuje test
/// z živého handlera (`UPDATE_CONTRACTS=1`), bez neho porovnáva.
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

fn sorted_keys(v: &Value) -> Vec<String> {
    let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
    k.sort();
    k
}

/// **WI 430 (D-35/D-37):** normalizácia valued fixtúry — každé id, ktoré sa
/// v odpovedi objaví, musí mať alias, inak je fixtura nedeterministická
/// (drift job by červenal bez zmeny kontraktu). Presný vzor
/// `finance_f18c_accounts.rs`.
fn normalize_json(v: &Value, ids: &[(&str, &str)]) -> Value {
    let s = serde_json::to_string_pretty(v).expect("serializacia");
    let mut s = s;
    for (real, alias) in ids {
        s = s.replace(real, alias);
    }
    serde_json::from_str(&s).expect("normalizovany json je platny")
}

/// **Zmluva výpisu rozpočtov (D-69):** skutočná odpoveď sa musí rovnať
/// fixtúre, ktorú si FE vendoruje — FE kópia sa musí synchronizovať (D-81).
/// **WI 430: valued formát** — hodnoty aj typy (`amount_minor` ako reťazec,
/// D-35), živé id ako `<placeholder>`; name-only zoznam kľúčov netvrdí
/// typy peňazí. Chybové obálky nových kódov (`keyset_incomplete`) tiež.
#[tokio::test]
async fn zmluva_vypisu_rozpctov_d69() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _ch, cat, owner, token) =
        book_with_category(&app, &shared, "wi61r3-zmluva", "EUR").await;
    write_budget(&shared, &owner, &book_id, "61000000-0000-4000-8000-000000000081",
        budget_data("11111111-1111-4111-8111-111111111111", &cat, 2026, 1, "1250.00", "EUR"));

    let (status, body) = call(&app, Method::GET, &format!("/m/finance/books/{book_id}/budgets"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // **WI 430 (D-35/D-37): valued fixtúra** — reálne hodnoty aj typy
    // (`amount_minor "125000"` ako reťazec pri mierke 2), živé id ako
    // `<placeholders>`. `budget_id` je konštanta tohto testu a ostáva v
    // reálnej hodnote; `category_id` generuje uzol, preto alias.
    // Re-read asercie `sorted_keys` vs `want["klice"]` sú nadbytočné:
    // valued fixtura + bajt-by-bajt porovnanie `write_or_compare` ich
    // nahrádzajú.
    let ids: &[(&str, &str)] = &[(cat.as_str(), "<category_id>")];
    write_or_compare("budgets_list.json", &normalize_json(&body, ids));

    // chybové obálky: FE mapuje (HTTP, kód) — bez záznamu by sťahoval
    // neoverený súbor
    let (status, err) = call(&app, Method::GET, &format!("/m/finance/books/{book_id}/budgets?month=13"), Some(&token), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    write_or_compare("error_budget_period_read.json", &err);

    let (status, err) = call(&app, Method::GET, &format!("/m/finance/books/{book_id}/budgets?after_year=2026"), Some(&token), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    write_or_compare("error_keyset_incomplete.json", &err);
}
