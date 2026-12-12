#![cfg(feature = "module-finance")]
//! **WI 370 — strojovo čitateľná FX fixtúra `contracts/finance/fx_rules.json`.**
//!
//! FE testy doposiaľ merajú FX pravidlá prevodov len voči **próze** `pozor_fx`
//! v `contracts/finance/transfer.json`. Próza sa aserovať nedá — FE si z nej
//! môže len opsúť vetu a zelený beh potom nič nedokazuje. Tento test preto
//! **zmerá každé pravidlo na živom handlerovi** a uloží ho ako strojovo
//! čitateľnú fixtúru cez `write_or_compare` (presne ten istý vzor ako
//! `finance_f18d_rest.rs` / `finance_wi195_plans_contracts.rs` — fixtúru
//! generuje test, bez `UPDATE_CONTRACTS=1` ju porovnáva).
//!
//! Merané prípady (abeceda `pozor_fx`; žiadne číslo ani kód nie je prepísaný
//! z karty, všetky sú odpoveďou živého handlera):
//!
//! - **rovnaká mena bez `fx_*`** → 201 (dve nohy, oporné znamienko, D-35);
//! - **rovnaká mena a poslaný `fx_rate`/`fx_pair`** → 422 `fx_rate_unneeded`
//!   (kurz, ktorý nič nepremení, je klamstvo o operácii, nie tiché ignorovanie);
//! - **rôzne meny bez `fx_rate`** → 422 `rate_unavailable` (uzol si kurz
//!   neprečíta z `fin_rate_history` a neodvodzuje z predvolenia, D-35/D-64);
//! - **rôzne meny s kurzom bez páru / so prehodeným párom** → 422
//!   `fx_pair_mismatch` (smer kurzu je súčasť operácie; prehodený smer by bol
//!   tichá stonásobná chyba);
//! - **nulový / záporný / nekanonický kurz** → 400 `fx_rate_invalid`
//!   (a žiadna noha nikde — odmietnutie bez stopy, D-37);
//! - **rôzne mierky** (`currency_scale` oboch účtov, JPY 0 → EUR 2 a
//!   EUR 2 → BTC 8) → 201 so **zmeranými sumami oboch nôh**, vrátane
//!   prípadu, kde sa polovica zaokrúhli `round_half_away_from_zero` **od nuly**
//!   (62,5 → 63 a −62,5 → −63; orezávanie by dalo 62 / −62 a tvárilo by sa,
//!   že prevod prebehol).
//!
//! **Sumy sú reťazce v najmenších jednotkách** (D-68/D-75) — a nie preto, že
//! by to test tvrdil: fixtúra berie `amount_minor` priamo z odpovede
//! `GET /m/finance/books/{book_id}/transactions` a stráž
//! `straz_strojovej_citatelnosti` (volaná na fixtúre prečítanej z disku)
//! kontroluje, že je to reťazec, nie JSON číslo. Mierku nesie `currency_scale`
//! tej istej odpovede (WI 116, D-75), takže fixtúra má aj `scale_from`/`scale_to`
//! zmerané, nie odhadnuté z ISO tabuľky.
//!
//! **Čo tu zámerne NIE JE:** texty `error`. D-68: text sa prekladá a nie je
//! stabilný identifikátor — FE rozlišuje strojovým kódom, preto fixtúra pinuje
//! `skutocny_kod` a status, nie vetu. Prózu `pozor_fx` v `transfer.json` tento
//! test **neprepisuje**; ak sa uzol správa inak, než próza opisuje, ukáže to
//! červený assert tu a nález sa reportuje, nie zapíše do prózy.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (vzor `finance_wi90_transfer.rs` / `finance_wi195_plans_contracts.rs) ---

fn store() -> SharedStore {
    Arc::new(Mutex::new(node::store::Store::open_in_memory().unwrap()))
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-wi370-test-media")),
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

/// Deterministické semeno z názvu (FNV) — pozri poznámku v `finance_f18c`.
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

/// Založ knihu RESTom a vráti `(book_id, owner_id, token, seed)`.
async fn book(
    app: &axum::Router,
    shared: &SharedStore,
    name: &str,
) -> (String, [u8; 32], String, [u8; 32]) {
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
        owner_id,
        token,
        seed,
    )
}

/// Pridaj člena RESTom (owner volá). `username` je prihlasovacie meno.
async fn add_member(app: &axum::Router, book_id: &str, owner_token: &str, username: &str, role: &str) {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(owner_token),
        Some(json!({"account": username, "role": role})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "člen: {resp}");
}

/// Účet s **deklarovanou** mierkou (D-35: vlastná mena ju musí niesť, D-75:
/// ISO mena ju musí mať zhodnú). Test si mierku vyberá zámerne, aby fixtúra
/// dokazovala, že uzol číta `currency_scale` účtu a nikde ju nedopĺňa tichou
/// dvojkou.
async fn account_with_scale(
    app: &axum::Router,
    book_id: &str,
    token: &str,
    name: &str,
    currency: &str,
    scale: u8,
) -> String {
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/accounts"),
        Some(token),
        Some(json!({
            "name": name,
            "type": "checking",
            "currency": currency,
            "currency_scale": scale,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "účet {currency}/{scale}: {resp}");
    resp["account_id"].as_str().unwrap().to_string()
}

/// Telo `POST …/transfers` — `tx_id` oboch nôh generuje **uzol**, preto v tele
/// nie sú (pozri `contracts/finance/transfer.json`).
fn transfer_body(acc_from: &str, to_book: &str, acc_to: &str, date: &str, amount: &str) -> Value {
    json!({
        "account_id": acc_from,
        "to_book_id": to_book,
        "to_account_id": acc_to,
        "date": date,
        "amount": amount,
    })
}

/// Telo s kurzom: `fx_rate` je **text** (D-68: nikdy JSON číslo), `fx_pair`
/// je `ZDROJ/CIEĽ` a dáva kurzu smer.
fn transfer_body_fx(
    acc_from: &str,
    to_book: &str,
    acc_to: &str,
    date: &str,
    amount: &str,
    rate: &str,
    pair: &str,
) -> Value {
    let mut v = transfer_body(acc_from, to_book, acc_to, date, amount);
    v["fx_rate"] = json!(rate);
    v["fx_pair"] = json!(pair);
    v
}

/// Telo s kurzom **bez páru** — číslo bez smeru je pri peniazoch polovica vety.
fn transfer_body_rate_only(
    acc_from: &str,
    to_book: &str,
    acc_to: &str,
    date: &str,
    amount: &str,
    rate: &str,
) -> Value {
    let mut v = transfer_body(acc_from, to_book, acc_to, date, amount);
    v["fx_rate"] = json!(rate);
    v
}

// --- zmluvy (D-69) -----------------------------------------------------------

fn contracts_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/finance")
}

/// Vzor `write_or_compare` z `finance_f18d_rest.rs`: fixtúru generuje test z
/// živého handlera (`UPDATE_CONTRACTS=1`), bez neho porovnáva. Práve toto
/// porovnanie je dôvod, prečo fixtúra nemôže zostať opis: uzol ju buď potvrdí,
/// alebo test zčervenie.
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

/// UUID kníh a účtov sú náhodné — fixtúra, ktorá by ich niesla, by sa pri
/// každom behu líšila. Nahrádzajú sa aliasmi (rovnaký vzor ako
/// `normalize_json` v `finance_f18d_rest.rs`), aby bola čitateľná aj diffu.
fn normalize(v: &Value, alias: &[(&str, &str)]) -> Value {
    let mut s = serde_json::to_string(v).expect("serializacia");
    for (real, name) in alias {
        s = s.replace(real, name);
    }
    serde_json::from_str(&s).expect("normalizovany json je platny")
}

// --- meranie -----------------------------------------------------------------

/// Zadanie jedného prípadu: čo pošlem a čo **očakávam**, aby červený beh
/// znamenal zmenu uzla — nie to, že fixtúra niekoho nenapadla.
struct Pripad {
    id: &'static str,
    popis: &'static str,
    /// kniha v ceste (`POST /m/finance/books/{book_id}/transfers`)
    src_book: String,
    body: Value,
    ocakavany_status: u16,
    /// strojový kód; `None` = 2xx odpoveď bez kódu
    ocakavany_kod: Option<&'static str>,
    /// očakávané sumy nôh (len pri 2xx) — kvôli zaokrúhleniu a mierkam
    ocakavana_zdroj: Option<&'static str>,
    ocakavana_ciel: Option<&'static str>,
}

/// Zmeraný prípad: odpoveď uzla a to, čo po nej skutočne leží v oboch knihách.
struct Zamer {
    id: &'static str,
    popis: &'static str,
    src_book: String,
    request: Value,
    status: u16,
    kod: Option<String>,
    /// koľko nohô pribudlo v oboch knihách dohromady (2xx = 2, odmietnutie = 0)
    pridane_nohy: i64,
    scale_from: Option<i64>,
    scale_to: Option<i64>,
    nohy: Vec<Value>,
}

/// Položky `GET /m/finance/books/{book}/transactions` — **jediný zdroj sumy**
/// (potvrdenie prevodu žiadnu `_minor` nesie, D-68/D-75).
async fn legs_of(app: &axum::Router, token: &str, book_id: &str) -> Vec<Value> {
    let (status, body) = call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions?limit=100"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "výpis transakcií {book_id}: {body}");
    body["items"].as_array().expect("items[] je pole").clone()
}

/// Nájdi nohu podľa `tx_id` a dokáž, že suma je **reťazec** (D-68/D-75) a že
/// item nesie mierku (WI 116). Test si typ overuje na živej odpovedi,
/// nepredpokladá ho.
fn find_leg(legs: &[Value], tx_id: &str, book_id: &str, role: &str) -> Value {
    let row = legs
        .iter()
        .find(|r| r["tx_id"].as_str() == Some(tx_id))
        .unwrap_or_else(|| panic!("noha {tx_id} ({role}) nie je vo výpise knihy {book_id}: {legs:?}"));
    assert!(
        row["amount_minor"].is_string(),
        "`amount_minor` je reťazec v najmenších jednotkách (D-68/D-75), nie JSON číslo: {row}"
    );
    assert!(
        row["currency_scale"].is_number(),
        "položka nesie `currency_scale` účtu (WI 116, D-75): {row}"
    );
    row.clone()
}

/// Zavolaj jednu prevodovú operáciu na živom handlerovi a **zmeraj** ju:
/// status, strojový kód, sumy oboch nôh aj mierky. Očakávania sú assert,
/// hodnoty v `Zamer` sú odpoveď uzla.
async fn zmer(app: &axum::Router, token: &str, p: &Pripad) -> Zamer {
    let dst_book = p.body["to_book_id"]
        .as_str()
        .expect("telo nesie to_book_id")
        .to_string();
    let pred = legs_of(app, token, &p.src_book).await.len()
        + legs_of(app, token, &dst_book).await.len();

    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{}/transfers", p.src_book),
        Some(token),
        Some(p.body.clone()),
    )
    .await;
    assert_eq!(
        status.as_u16(),
        p.ocakavany_status,
        "prípad {}: uzol odpovedal inak, než karta opisuje — {resp}",
        p.id
    );
    match p.ocakavany_kod {
        Some(k) => assert_eq!(
            resp["code"].as_str(),
            Some(k),
            "prípad {} musí mať strojový kód `{k}` (FE rozlišuje kódom, D-68): {resp}",
            p.id
        ),
        None => assert!(
            resp.get("code").is_none(),
            "2xx odpoveď prevodu nesmie niesť strojový kód: {resp}"
        ),
    }

    let po = legs_of(app, token, &p.src_book).await.len()
        + legs_of(app, token, &dst_book).await.len();
    let pridane_nohy = (po - pred) as i64;
    assert_eq!(
        pridane_nohy,
        if (200..300).contains(&status.as_u16()) { 2 } else { 0 },
        "prípad {}: odmietnutý prevod nenechá nohu v žiadnej knihe, 2xx nechá obe (D-37)",
        p.id
    );

    let mut nohy: Vec<Value> = Vec::new();
    let mut scale_from = None;
    let mut scale_to = None;
    if (200..300).contains(&status.as_u16()) {
        let tx_from = resp["tx_id_from"].as_str().expect("tx_id_from").to_string();
        let tx_to = resp["tx_id_to"].as_str().expect("tx_id_to").to_string();
        let legs_a = legs_of(app, token, &p.src_book).await;
        let legs_b = legs_of(app, token, &dst_book).await;
        let from = find_leg(&legs_a, &tx_from, &p.src_book, "zdroj");
        let to = find_leg(&legs_b, &tx_to, &dst_book, "ciel");
        if let Some(v) = p.ocakavana_zdroj {
            assert_eq!(from["amount_minor"].as_str(), Some(v), "zdrojová noha, prípad {}", p.id);
        }
        if let Some(v) = p.ocakavana_ciel {
            assert_eq!(to["amount_minor"].as_str(), Some(v), "cieľová noha, prípad {}", p.id);
        }
        scale_from = from["currency_scale"].as_i64();
        scale_to = to["currency_scale"].as_i64();
        nohy.push(json!({
            "rola": "zdroj",
            "kniha": p.src_book,
            "ucet": from["account_id"],
            "amount_minor": from["amount_minor"],
            "currency_scale": from["currency_scale"],
        }));
        nohy.push(json!({
            "rola": "ciel",
            "kniha": dst_book,
            "ucet": to["account_id"],
            "amount_minor": to["amount_minor"],
            "currency_scale": to["currency_scale"],
        }));
    }

    Zamer {
        id: p.id,
        popis: p.popis,
        src_book: p.src_book.clone(),
        request: p.body.clone(),
        status: status.as_u16(),
        kod: resp["code"].as_str().map(str::to_string),
        pridane_nohy,
        scale_from,
        scale_to,
        nohy,
    }
}

/// Abeceda FX odmietnutí, ktorú fixtúra smie obsahovať (D-68: FE rozlišuje
/// strojovým kódom, text sa prekladá).
const FX_KODY: [&str; 4] = [
    "fx_rate_unneeded",
    "rate_unavailable",
    "fx_pair_mismatch",
    "fx_rate_invalid",
];

/// **Stráž strojovej čitateľnosti fixtúry.** Kontroluje tvar, nie hodnoty —
/// hodnoty drží `write_or_compare`. Bez nej by fixtúra mohla byť opís a FE by
/// to nepoznal: vyžaduje menované kľúče, rozdiel medzi 2xx a chybou, dve nohy
/// pri 2xx, sumu ako **reťazec** (D-68/D-75) a mierku 0..=8 (D-35).
fn straz_strojovej_citatelnosti(fx: &Value) {
    for k in ["zdroj_rozhodnutia", "vysvetlenie", "pripady"] {
        assert!(fx.get(k).is_some(), "fixtúra nesmie stratiť kľúč `{k}`: {fx}");
        if k != "pripady" {
            assert!(
                fx[k].as_str().is_some_and(|s| s.len() > 20),
                "kľúč `{k}` musí byť neprázdny text, nie placeholder: {fx}"
            );
        }
    }
    let pripady = fx["pripady"].as_array().expect("`pripady` je pole");
    // Protimedvedí assert: bez neho by stráž prešla aj s prázdnych zoznamom.
    assert!(
        pripady.len() >= 12,
        "stráž je podozrivo prázdna: prípadov je {}, očakávam 12+ — niečo nemerá",
        pripady.len()
    );

    let mut kody: Vec<String> = Vec::new();
    let mut uspesnych = 0usize;
    let mut rozdielne_mierky = false;
    for p in pripady {
        for k in [
            "id",
            "popis",
            "request",
            "skutocny_status",
            "skutocny_kod",
            "pridane_nohy",
            "nohy",
            "scale_from",
            "scale_to",
        ] {
            assert!(p.get(k).is_some(), "prípad {:?} nemá kľúč `{k}`: {p}", p["id"]);
        }
        assert!(p["id"].as_str().is_some_and(|s| !s.is_empty()), "prípad musí mať id: {p}");
        assert!(p["popis"].as_str().is_some_and(|s| !s.is_empty()), "prípad {:?} musí mať popis", p["id"]);
        for k in ["account_id", "to_book_id", "to_account_id", "date", "amount"] {
            assert!(
                p["request"].get(k).is_some(),
                "request prípadu {:?} nemá kľúč `{k}`: {}",
                p["id"],
                p["request"]
            );
        }
        let status = p["skutocny_status"].as_i64().expect("skutocny_status je číslo");
        let nohy = p["nohy"].as_array().expect("nohy je pole");
        if (200..300).contains(&status) {
            assert!(p["skutocny_kod"].is_null(), "2xx nesmie niesť strojový kód: {p}");
            assert_eq!(nohy.len(), 2, "2xx prevod má práve dve nohy: {p}");
            assert_eq!(p["pridane_nohy"].as_i64(), Some(2), "2xx pridá obie nohy: {p}");
            for n in nohy {
                assert!(
                    n["amount_minor"].is_string(),
                    "suma nohy je reťazec minor jednotiek (D-68/D-75): {n}"
                );
                let scale = n["currency_scale"].as_i64().expect("currency_scale je číslo");
                assert!((0..=8).contains(&scale), "mierka je 0..=8 (D-35): {n}");
            }
            let sf = p["scale_from"].as_i64().expect("scale_from je číslo");
            let st = p["scale_to"].as_i64().expect("scale_to je číslo");
            assert_eq!(Some(sf), nohy[0]["currency_scale"].as_i64(), "scale_from = mierka zdrojovej nohy: {p}");
            assert_eq!(Some(st), nohy[1]["currency_scale"].as_i64(), "scale_to = mierka cieľovej nohy: {p}");
            if sf != st {
                rozdielne_mierky = true;
            }
            uspesnych += 1;
        } else {
            let kod = p["skutocny_kod"]
                .as_str()
                .unwrap_or_else(|| panic!("prípad {:?}: chybová odpoveď bez strojového kódu: {p}", p["id"]));
            assert!(
                FX_KODY.contains(&kod),
                "prípad {:?}: kód `{kod}` nie je z abecedy FX {FX_KODY:?}: {p}",
                p["id"]
            );
            assert!(nohy.is_empty(), "odmietnutý prevod nenechal nohy (D-37): {p}");
            assert_eq!(p["pridane_nohy"].as_i64(), Some(0), "odmietnutie nepridá nohu: {p}");
            assert!(p["scale_from"].is_null() && p["scale_to"].is_null(), "mierky sa merajú len pri 2xx: {p}");
            kody.push(kod.to_string());
        }
    }
    // Každé pravidlo z `pozor_fx` musí byť v fixtúre **zmerané**, nie len
    // spomenuté — inak sa FE vráti k próze a zelený beh nebude znamenať nič.
    for k in FX_KODY {
        assert!(
            kody.iter().any(|c| c == k),
            "pravidlo `{k}` nie je v fixtúre zmerané — FE by ho musel opisovať z prózy"
        );
    }
    assert!(uspesnych >= 4, "fixtúra musí merať aj úspešné prevody (2xx), je ich {uspesnych}");
    assert!(
        rozdielne_mierky,
        "fixtúra musí merať prevod medzi rôznymi mierkami (scale_from != scale_to)"
    );
}

// ---------------------------------------------------------------------------
// 1) fixtúra: všetky FX pravidlá zmerané zo živého handlera
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wi370_fixtura_fx_pravidiel_zmerana_z_live_handlera() {
    let shared = store();
    let app = router_with(shared.clone());

    // Dve knihy: A je zdroj (volajúci je jej owner), B cieľ (owner B pridá
    // ownera A ako `member`, aby druhá kontrola role prešla).
    let (book_a, _oa, tok_a, _sa) = book(&app, &shared, "A-wi370").await;
    let (book_b, _ob, tok_b, _sb) = book(&app, &shared, "B-wi370").await;
    add_member(&app, &book_b, &tok_b, "owner-A-wi370", "member").await;

    // Mierky sú z **účtov**, nie z ISO tabuľky: JPY 0, EUR 2, BTC 8 (vlastná
    // mena s deklaráciou). Práve táto trojica dáva rôzne `scale_from`/`scale_to`.
    let a_eur = account_with_scale(&app, &book_a, &tok_a, "A EUR 2", "EUR", 2).await;
    let a_jpy = account_with_scale(&app, &book_a, &tok_a, "A JPY 0", "JPY", 0).await;
    let b_eur = account_with_scale(&app, &book_b, &tok_b, "B EUR 2", "EUR", 2).await;
    let b_btc = account_with_scale(&app, &book_b, &tok_b, "B BTC 8", "BTC", 8).await;

    let alias: Vec<(&str, &str)> = vec![
        (book_a.as_str(), "<kniha_zdroj>"),
        (book_b.as_str(), "<kniha_ciel>"),
        (a_eur.as_str(), "<ucet_A_EUR_scale2>"),
        (a_jpy.as_str(), "<ucet_A_JPY_scale0>"),
        (b_eur.as_str(), "<ucet_B_EUR_scale2>"),
        (b_btc.as_str(), "<ucet_B_BTC_scale8>"),
    ];

    // --- zadania -----------------------------------------------------------
    let zadania: Vec<Pripad> = vec![
        // (a) rovnaká mena, `fx_*` neposlané → 201; nohy majú oporné znamienko
        // (D-35) a suma cieľa je tá istá hodnota, lebo sa neprepočítava.
        Pripad {
            id: "a_rovnaka_mena_bez_fx",
            popis: "oba účty EUR (mierka 2), bez fx_rate/fx_pair → 201; zdrojová noha je záporná, cieľová kladná (D-35)",
            src_book: book_a.clone(),
            body: transfer_body(&a_eur, &book_b, &b_eur, "2026-03-10", "10.00"),
            ocakavany_status: 201,
            ocakavany_kod: None,
            ocakavana_zdroj: Some("-1000"),
            ocakavana_ciel: Some("1000"),
        },
        // (b) rovnaká mena a poslaný kurz → 422 `fx_rate_unneeded`. Kurz,
        // ktorý nič nepremení, nie je chybná suma ale klamstvo o operácii.
        Pripad {
            id: "b_rovnaka_mena_poslany_kurz",
            popis: "oba účty EUR a predsa fx_rate + fx_pair → 422 fx_rate_unneeded; uzol to netlčí a nič nezapíše",
            src_book: book_a.clone(),
            body: transfer_body_fx(&a_eur, &book_b, &b_eur, "2026-03-10", "10.00", "1.00", "EUR/EUR"),
            ocakavany_status: 422,
            ocakavany_kod: Some("fx_rate_unneeded"),
            ocakavana_zdroj: None,
            ocakavana_ciel: None,
        },
        // (c) rôzne meny bez kurzu → 422 `rate_unavailable`: uzol si kurz
        // neprečíta z `fin_rate_history` a neodvodzuje ho z predvolenia.
        Pripad {
            id: "c_rzne_meny_bez_kurzu",
            popis: "JPY (0) → BTC (8) bez fx_rate → 422 rate_unavailable; žiadny predvolený kurz, žiadna noha",
            src_book: book_a.clone(),
            body: transfer_body(&a_jpy, &book_b, &b_btc, "2026-03-10", "1000"),
            ocakavany_status: 422,
            ocakavany_kod: Some("rate_unavailable"),
            ocakavana_zdroj: None,
            ocakavana_ciel: None,
        },
        // (d) kurz bez páru: číslo bez smeru je polovica vety.
        Pripad {
            id: "d1_kurz_bez_paru",
            popis: "JPY → BTC s fx_rate ale bez fx_pair → 422 fx_pair_mismatch; pár dáva kurzu smer",
            src_book: book_a.clone(),
            body: transfer_body_rate_only(&a_jpy, &book_b, &b_btc, "2026-03-10", "1000", "0.00000125"),
            ocakavany_status: 422,
            ocakavany_kod: Some("fx_pair_mismatch"),
            ocakavana_zdroj: None,
            ocakavana_ciel: None,
        },
        // (d) prehodený pár: číslo sedí na JPY→BTC, pár tvrdí BTC→JPY. Bez
        // stráže by to bola tichá stonásobná chyba.
        Pripad {
            id: "d2_prehodeny_par",
            popis: "fx_pair BTC/JPY pri prevode JPY → BTC → 422 fx_pair_mismatch; prehodený smer sa neodpustí",
            src_book: book_a.clone(),
            body: transfer_body_fx(&a_jpy, &book_b, &b_btc, "2026-03-10", "1000", "0.00000125", "BTC/JPY"),
            ocakavany_status: 422,
            ocakavany_kod: Some("fx_pair_mismatch"),
            ocakavana_zdroj: None,
            ocakavana_ciel: None,
        },
        // (e) nulový / záporný / nekanonický kurz → 400 `fx_rate_invalid`.
        // `0` a `-1.50` prejdú tvarom a zamietne ich výpočet; `1e5` (exponent)
        // a `abc` zamietne tvar — všetky štyri majú ten istý strojový kód.
        Pripad {
            id: "e1_nulovy_kurz",
            popis: "fx_rate \"0\" → 400 fx_rate_invalid; nulový kurz by zmazal hodnotu oboch nôh",
            src_book: book_a.clone(),
            body: transfer_body_fx(&a_jpy, &book_b, &b_btc, "2026-03-10", "1000", "0", "JPY/BTC"),
            ocakavany_status: 400,
            ocakavany_kod: Some("fx_rate_invalid"),
            ocakavana_zdroj: None,
            ocakavana_ciel: None,
        },
        Pripad {
            id: "e2_zaporny_kurz",
            popis: "fx_rate \"-1.50\" → 400 fx_rate_invalid; záporný kurz nie je výsledok, je to chyba dopytu",
            src_book: book_a.clone(),
            body: transfer_body_fx(&a_jpy, &book_b, &b_btc, "2026-03-10", "1000", "-1.50", "JPY/BTC"),
            ocakavany_status: 400,
            ocakavany_kod: Some("fx_rate_invalid"),
            ocakavana_zdroj: None,
            ocakavana_ciel: None,
        },
        Pripad {
            id: "e3_nekanonicky_kurz_exponent",
            popis: "fx_rate \"1e5\" → 400 fx_rate_invalid; exponent nie je kanonický desatinný text (D-68)",
            src_book: book_a.clone(),
            body: transfer_body_fx(&a_jpy, &book_b, &b_btc, "2026-03-10", "1000", "1e5", "JPY/BTC"),
            ocakavany_status: 400,
            ocakavany_kod: Some("fx_rate_invalid"),
            ocakavana_zdroj: None,
            ocakavana_ciel: None,
        },
        Pripad {
            id: "e4_nekanonicky_kurz_text",
            popis: "fx_rate \"abc\" → 400 fx_rate_invalid; nie je to číslo vôbec",
            src_book: book_a.clone(),
            body: transfer_body_fx(&a_jpy, &book_b, &b_btc, "2026-03-10", "1000", "abc", "JPY/BTC"),
            ocakavany_status: 400,
            ocakavany_kod: Some("fx_rate_invalid"),
            ocakavana_zdroj: None,
            ocakavana_ciel: None,
        },
        // (f) rôzne mierky: JPY 0 → EUR 2. 100 JPY × 0,00625 = 0,625 EUR,
        // pri mierke 2 je to 62,5 najmenšej jednotky → **jediné** zaokrúhlenie
        // je `round_half_away_from_zero` (od nuly), teda 63. Orezávanie alebo
        // f64 by dalo 62 a tvárilo by sa, že prevod prebehol.
        Pripad {
            id: "f1_jpy0_na_eur2_polovica_od_nuly",
            popis: "JPY (mierka 0) → EUR (mierka 2), 100 × 0.00625 = 62,5 minor → 63 (round_half_away_from_zero, nie dole)",
            src_book: book_a.clone(),
            body: transfer_body_fx(&a_jpy, &book_b, &b_eur, "2026-03-10", "100", "0.00625", "JPY/EUR"),
            ocakavany_status: 201,
            ocakavany_kod: None,
            ocakavana_zdroj: Some("-100"),
            ocakavana_ciel: Some("63"),
        },
        // (f) EUR 2 → BTC 8: 100,00 EUR × 0,0000125 = 0,00125 BTC = 125 000
        // najmenších jednotiek. Presne; keby uzol použil tichú mierku 2, vyšlo
        // by 0 a test by to chytil.
        Pripad {
            id: "f2_eur2_na_btc8",
            popis: "EUR (mierka 2) → BTC (mierka 8), 100.00 × 0.0000125 = 125000 minor; mierka je z účtu, nie predvoľba 2",
            src_book: book_a.clone(),
            body: transfer_body_fx(&a_eur, &book_b, &b_btc, "2026-03-10", "100.00", "0.0000125", "EUR/BTC"),
            ocakavany_status: 201,
            ocakavany_kod: None,
            ocakavana_zdroj: Some("-10000"),
            ocakavana_ciel: Some("125000"),
        },
        // (f) tá istá polovica pri **zápornej** sume: −62,5 ide **od nuly**
        // na −63. Trunkácia (`as i64`) by dala −62, čo je v opačnom smere —
        // presne preto D-35 zakazuje orezávanie, nie len nesprávny smer.
        Pripad {
            id: "f3_zaporny_prevod_polovica_od_nuly",
            popis: "JPY → EUR so sumou -100 × 0.00625 = -62,5 minor → -63 (od nuly, nie dole); nohy prehodia znamienko (D-35)",
            src_book: book_a.clone(),
            body: transfer_body_fx(&a_jpy, &book_b, &b_eur, "2026-03-10", "-100", "0.00625", "JPY/EUR"),
            ocakavany_status: 201,
            ocakavany_kod: None,
            ocakavana_zdroj: Some("100"),
            ocakavana_ciel: Some("-63"),
        },
    ];

    let mut zamery: Vec<Zamer> = Vec::new();
    for z in &zadania {
        zamery.push(zmer(&app, &tok_a, z).await);
    }

    // --- fixtúra -----------------------------------------------------------
    // Kľúče `zdroj_rozhodnutia` a `vysvetlenie` hovoria to isté čo pri
    // `transfer.json`: hodnoty sú merané, nie prepísané.
    let fx = json!({
        "zdroj_rozhodnutia": "WI 370 (FE testy merajú FX pravidlá len voči próze `pozor_fx` v contracts/finance/transfer.json), WI 90 F18 FX rez 1 (kurz je súčasť operácie), D-35 (jediné zaokrúhlenie round_half_away_from_zero, mierka z účtu), D-68/D-75 (suma reťazcom v najmenších jednotkách), D-69 (BE fixtúra je zdroj pravdy, FE si ju vendoruje)",
        "vysvetlenie": "Každý `skutocny_status`, `skutocny_kod`, suma nohy aj `currency_scale` v `pripadoch` je ZMERANÝ zo živého handlera testom `wi370_fixtura_fx_pravidiel_zmerana_z_live_handlera` (crates/node/tests/finance_wi370_fx_contracts.rs, write_or_compare) — nie je prepísaný z karty ani z prózy `pozor_fx`. Sumy sa čítajú z `amount_minor` odpovede GET /m/finance/books/{book_id}/transactions, lebo potvrdenie prevodu žiadnu sumu nesie (D-68/D-75).",
        "endpoint": "POST /m/finance/books/{book_id}/transfers",
        "test": "crates/node/tests/finance_wi370_fx_contracts.rs",
        "sumy": "amount_minor je reťazec v najmenších jednotkách (D-68/D-75); mierku nôh nesie scale_from/scale_to, zmerané z currency_scale tej istej odpovede (WI 116)",
        "pripady": zamery.iter().map(|z| json!({
            "id": z.id,
            "popis": z.popis,
            "endpoint_kniha": normalize(&json!(z.src_book), &alias),
            "request": normalize(&z.request, &alias),
            "skutocny_status": z.status,
            "skutocny_kod": z.kod,
            "pridane_nohy": z.pridane_nohy,
            "scale_from": z.scale_from,
            "scale_to": z.scale_to,
            "nohy": normalize(&Value::from(z.nohy.clone()), &alias),
        })).collect::<Vec<Value>>(),
    });
    write_or_compare("fx_rules.json", &fx);

    // Fixtúra sa číta **späť z disku** a kontroluje sa jej tvar — teda to isté,
    // čo uvidí FE, nie to, čo test mal v pamäti. Stráž je zámerne v tom istom
    // teste ako writer: samostatný test by čítal súbor, ktorý práve vzniká
    // (parallelné testy), a v `UPDATE_CONTRACTS=1` behu by mohol nájsť prázdny
    // alebo polovičný súbor. Takto číta vždy presne tú fixtúru, ktorú práve
    // zmeral a zapísal/porovnal tento test.
    let raw = std::fs::read_to_string(contracts_dir().join("fx_rules.json"))
        .expect("fx_rules.json je na disku");
    let z_disku: Value = serde_json::from_str(&raw).expect("fx_rules.json je platný JSON");
    straz_strojovej_citatelnosti(&z_disku);
    // `write_or_compare` bez UPDATE_CONTRACTS porovnáva reťazce — tu je
    // rovnaká istota pre čitateľa: to, čo je na disku, je presne tá zmeraná
    // hodnota.
    assert_eq!(
        serde_json::to_string_pretty(&z_disku).expect("pretty"),
        serde_json::to_string_pretty(&fx).expect("pretty"),
        "fixtúra na disku nie je to, čo zmeral handler"
    );
}
