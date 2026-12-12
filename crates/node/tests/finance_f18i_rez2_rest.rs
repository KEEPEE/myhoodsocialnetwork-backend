#![cfg(feature = "module-finance")]
//! **F18i rez 2 (WI 60):** REST dvere pre `txn_reconcile` —
//! `POST /m/finance/books/{b}/transactions/reconcile`.
//!
//! Rez 1 (WI 60, v `main`) priniesol operáciu `txn_reconcile` do logu,
//! validácie, brány aj aplikácie a stráže nad ňou **cez WS**. Táto karta
//! pridáva iba HTTP dvere, preto tento súbor **nemeria operáciu odznova** —
//! meria to, čo je na dverách nové:
//!
//! 1. **dvere fungujú a nič neprepisujú** —
//!    `f18i_rez2_rest_odsuhlasenie_dvch_poloziek_zmeni_stav_a_verziu`:
//!    dve položky → 200, obe majú nový stav, verzia +1, **follow-up pole sa
//!    nezmenilo** (D-64: absencia pole nie je vymazanie) a súčet knihy sa
//!    prerátal;
//! 2. **tri prípustné stavy prejdú aj RESTom** —
//!    `f18i_rez2_rest_vsetky_tri_stavy_prejdu_restom`
//!    (`reconciled` | `followup` | `unreconciled` = `RECONCILE_STATUSES`);
//! 3. **mať mapovanie znamená vedieť ho meno** — každý kód samostatne a s
//!    presným `code` v tele, nie len „nejaké 400“:
//!    `f18i_rez2_prazdny_zoznam_400_empty_tx_ids`,
//!    `f18i_rez2_strop_501_400_too_many_tx_ids`,
//!    `f18i_rez2_duplicitny_id_400_tx_id_duplicate`,
//!    `f18i_rez2_zly_stav_400_invalid_status`,
//!    `f18i_rez2_followup_meta_400_too_long_a_control_chars`;
//! 4. **404 nie je 400** — `f18i_rez2_chybajuca_polozka_404_txn_not_found_a_atomicita`
//!    (chybajúca položka = 404 `txn_not_found` a **žiadna** položka sa
//!    nezmenila — atómovosť je vlastnosť celej operácie, nie WS) a
//!    `f18i_rez2_polozka_v_kosi_404_txn_not_found`;
//! 5. **rozhodnutie manažéra o oprávnení je merateľné** —
//!    `f18i_rez2_uctovnik_smie_citatel_nesmie`: Účtovník 200, Čitateľ 403
//!    `not_member`. Dvere strážime akciou `txn_update` (nie novou akciou), a
//!    test to **uzamyká** aj na texte odmietnutia, aby sa zmena nedala
//!    uskutočniť potichu;
//! 6. **klient dostane strojový kód aj pri tvare tela** —
//!    `f18i_rez2_nezname_pole_422_unknown_field` (karta písala 400, repo
//!    konvencia WI 149 je **422 `unknown_field`** — test tvrdí to, čo uzol
//!    reálne robí, a MR to deklaruje) a
//!    `f18i_rez2_chybajuci_stav_422_text_plain_bez_kodu` (chýbajúce pole
//!    `status` nevie CodedJson ozvláštniť, ide priamo cez axum: 422,
//!    `text/plain`, **bez** kľúča `code` — deklarované, nie zametené);
//! 7. **routa sa nesráža s parametrom `{t}`** —
//!    `f18i_rez2_routa_sa_nezrazava_s_parametrom_t`;
//! 8. **M1 review (WI 60, komentár 1924, bod 1): obnova z archívu do novej
//!    úložne s `txn_reconcile` a follow-up v logu** —
//!    `f18i_rez2_obnova_z_archivu_do_novej_ulozne_s_reconcile_a_followup`
//!    (vzor `f18p_restore_from_archive_into_fresh_store`): projekcia musí
//!    sedieť **riadok po riadku** vrátane stavov, verzií a follow-upu a
//!    súčet knihy sa musí rovnať aj po opätovnom prepočte;
//! 9. **kontraktová fixtúra je záväzok, nie poznámka** —
//!    `f18i_rez2_fixtura_reconcile_drzi_zivu_odpoved` viaže
//!    `contracts/finance/reconcile.json` na živú odpoveď (status, množina
//!    kľúčov, typy, `priklad`) a `f18i_rez2_chybove_fixtury_d69` robí
//!    totéž pre chybové obálky (`write_or_compare`, vzor D-69 v
//!    `finance_f18d_rest.rs`).
//!
//! **Prečo nie WS helpery zo `finance_f18i_reconcile.rs`:** tento rez je
//! REST-only, takže kopírujem len to, čo dvere potrebujú (`store`,
//! `router_with`, `make_session`, `call`, `seed_for`, `uid`, `book`,
//! `make_account_rest`, `make_txn`, `q_txn`, `live_checksum`). `book()` tu
//! nevracia `ChannelId` — kanál v REST-only teste nikto nepotrebuje a
//! neprenášať nepoužitú hodnotu je súčasť vzoru (helpery sa vedome
//! duplikujú, aby sa jeden rozbitý súbor nestal zámienkou na zrušenie
//! stráže druhého).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use myhsn_core::record::to_hex;
use node::api::SharedStore;
use node::modules::finance;
use node::store::Store;
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

// --- helpery (kópia zo `finance_f18i_reconcile.rs`, REST-only podmnožina) ---

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

/// **Súborová** úložňa — needs ju testy, ktoré pracujú s archívom: knižnica
/// záloh je adresár pri úložni a in-memory úložňa ho nemá, preto `backup`
/// vráti 503 `backup_dir_unavailable` (nie 500 — uzol to vie a pomenuje to).
/// Vzor `temp_store` z `finance_f18p_restore_rebuild.rs`.
fn temp_store(tag: &str) -> (SharedStore, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "myhsn-f18i-rez2-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dočasný adresár úložne");
    let shared: SharedStore =
        Arc::new(Mutex::new(Store::open(&dir.join("myhsn.db")).expect("otvoriť úložňu")));
    (shared, dir)
}

fn router_with(shared: SharedStore) -> axum::Router {
    node::build_router_with_modules(
        shared.clone(),
        node::media::MediaRuntime::with_dir(std::env::temp_dir().join("myhsn-f18i-rez2-media")),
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
        .expect("systémové hodiny")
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

/// `call` z `finance_f18i_reconcile.rs` + **návrat content-type**. Dve
/// odmietnutia tela (chýbajúce pole, zlý typ) idú v repo priamo cez axum a
/// ich telo **nie je JSON** — bez content-type by test nevedel rozlíšiť
/// „uzol odpovedal strojovým kódom“ od „odpovedal axum textom“.
async fn call_raw(
    app: &axum::Router,
    method: Method,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, String, Vec<u8>) {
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
    let ct = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let bytes = axum::body::to_bytes(resp.into_body(), 32 * 1024 * 1024)
        .await
        .unwrap()
        .to_vec();
    (status, ct, bytes)
}

async fn call(
    app: &axum::Router,
    method: Method,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (status, _ct, bytes) = call_raw(app, method.clone(), path, token, body).await;
    let json: Value = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|e| panic!("nie JSON pre {method} {path} (status {status}): {e}"))
    };
    (status, json)
}

/// Deterministické semeno z názvu (F18c): dve mená s rovnakou dĺžkou by si
/// inak založili tú istú kľúčovú dvojicu a `attest_device_key` by spadol.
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

/// Platné UUID v4 (verzia `4`, variant `a`) — uzol overuje tvar, takže
/// syntetické id musia byť platné, inak test nesleduje to, čo sleduje
/// produkcia (napr. `too_many_tx_ids` musí padnúť na **počte**, nie na tvare).
fn uid(i: u32) -> String {
    format!("{:08x}-0e84-41d4-a716-446655{:06x}", i, i)
}

fn to_hex_static(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Založ knihu RESTom; vráti `(book_id, owner_id, owner_token, owner_seed)`.
/// Oproti WS verzii tu chýba `ChannelId` — REST ho nepotrebuje.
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

/// Vytvor účet RESTom; vráti `account_id`.
async fn make_account_rest(app: &axum::Router, token: &str, book_id: &str, name: &str) -> String {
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

/// Vytvor transakciu RESTom (voliteľný follow-up); vráti `tx_id`.
async fn make_txn(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    account_id: &str,
    date: &str,
    followup: Option<&str>,
) -> String {
    let mut body = json!({"account_id": account_id, "date": date, "amount": "10.00"});
    if let Some(f) = followup {
        body["followup"] = json!(f);
    }
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(token),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "transakcia {date}: {resp}");
    resp["tx_id"].as_str().unwrap().to_string()
}

/// Pridaj člena RESTom (rovnaká cesta ako v `finance_f18i_reconcile.rs`);
/// vráti jeho **session token** — bez neho by test nemohol volať dvere za
/// konkrétnu rolu.
async fn add_member(
    app: &axum::Router,
    shared: &SharedStore,
    owner_token: &str,
    book_id: &str,
    username: &str,
    role: &str,
) -> String {
    let seed = seed_for(username);
    let (_id, token) = make_session(shared, username, &[&seed]);
    let (status, resp) = call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/members"),
        Some(owner_token),
        Some(json!({"account": username, "role": role})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "pridanie {role}: {resp}");
    token
}

/// Nové REST dvere. `body` nechávame ako `Value`, nie ako typ — chybové
/// testy potrebujú poslať telo, ktoré **nesedí** DTO (prázdny zoznam,
/// neznámy kľúč, chýbajúce pole).
async fn reconcile(app: &axum::Router, token: &str, book_id: &str, body: Value) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions/reconcile"),
        Some(token),
        Some(body),
    )
    .await
}

// --- čítanie projekcie -----------------------------------------------------

/// `(status, version, followup)` transakcie v projekcii.
fn q_txn(shared: &SharedStore, book_id: &str, tx_id: &str) -> (String, i64, Option<String>) {
    let s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.read_conn()
        .query_row(
            "SELECT status, version, followup FROM fin_transaction \
             WHERE book_id = ?1 AND tx_id = ?2",
            rusqlite::params![book_id, tx_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap_or_else(|e| panic!("dotaz na transakciu {tx_id}: {e}"))
}

/// Súčet knihy z REST detailu (živá projekcia).
async fn live_checksum(app: &axum::Router, token: &str, book_id: &str) -> String {
    let (_s, detail) = call(
        app,
        Method::GET,
        &format!("/m/finance/books/{book_id}"),
        Some(token),
        None,
    )
    .await;
    detail["checksum"].as_str().unwrap().to_string()
}

/// Snapshot projekcie **riadok po riadku** (vzor `projection_rows` z
/// `finance_f18p_restore_rebuild.rs`). Oproti nemu pridávame `version`,
/// `followup` a `trashed_on` do `fin_transaction`: práve tie nesmie
/// odsúhlasenie a follow-up v logu pri obnove stratiť. `book_id` nie je
/// stĺpec výpisu — obnovenej knihy je iné id a porovnávať ho by znamenalo
/// testovať adresáciu, nie obsah.
fn projection_rows(store: &Store, book: &str) -> Vec<(String, Vec<Vec<String>>)> {
    let conn = store.read_conn();
    let mut out = Vec::new();
    let mut tables: Vec<(&str, &str, usize)> = vec![
        (
            "fin_book",
            "SELECT name, template, currency, currency_scale, version FROM fin_book WHERE book_id = ?1 ORDER BY book_id",
            5,
        ),
        (
            "fin_member",
            "SELECT public_key_hex, role FROM fin_member WHERE book_id = ?1 ORDER BY public_key_hex",
            2,
        ),
        (
            "fin_account",
            "SELECT account_id, name, type, currency, status, version FROM fin_account WHERE book_id = ?1 ORDER BY account_id",
            6,
        ),
        (
            "fin_transaction",
            "SELECT tx_id, account_id, date, amount, note, status, version, followup, trashed_on \
             FROM fin_transaction WHERE book_id = ?1 ORDER BY tx_id",
            9,
        ),
    ];
    for (label, sql, ncols) in tables.drain(..) {
        let mut stmt = conn.prepare(sql).unwrap();
        let rows = stmt
            .query_map([book], |r| {
                let mut v = Vec::with_capacity(ncols);
                for i in 0..ncols {
                    let cell: Option<String> = match r.get_ref(i) {
                        Ok(rusqlite::types::ValueRef::Null) => Some("~".to_string()),
                        Ok(rusqlite::types::ValueRef::Integer(x)) => Some(x.to_string()),
                        Ok(rusqlite::types::ValueRef::Text(t)) => {
                            Some(String::from_utf8_lossy(t).into_owned())
                        }
                        Ok(rusqlite::types::ValueRef::Blob(b)) => {
                            Some(b.iter().map(|x| format!("{x:02x}")).collect())
                        }
                        Ok(rusqlite::types::ValueRef::Real(x)) => Some(x.to_string()),
                        Err(_) => None,
                    };
                    v.push(cell.unwrap_or_else(|| "?".to_string()));
                }
                Ok(v)
            })
            .unwrap();
        let mut rows_v = Vec::new();
        for r in rows {
            rows_v.push(r.unwrap());
        }
        out.push((label.to_string(), rows_v));
    }
    out
}

// --- 1) dvere fungujú a nič neprepisujú ------------------------------------

#[tokio::test]
async fn f18i_rez2_rest_odsuhlasenie_dvch_poloziek_zmeni_stav_a_verziu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _owner, token, _seed) = book(&app, &shared, "rez2-happy").await;
    let acc = make_account_rest(&app, &token, &book_id, "Účet dve položky").await;
    let t1 = make_txn(&app, &token, &book_id, &acc, "2026-05-02", Some("FU-1")).await;
    let t2 = make_txn(&app, &token, &book_id, &acc, "2026-05-03", None).await;

    // východiskový stav: obe `unreconciled`, verzia 1 (inak by test o verziách
    // nerozhodoval — „+1“ sa dá overiť len voči zmeranému základu)
    for t in [&t1, &t2] {
        let (st, ver, _) = q_txn(&shared, &book_id, t);
        assert_eq!((st.as_str(), ver), ("unreconciled", 1), "východiskový stav {t}");
    }
    let sum_pred = live_checksum(&app, &token, &book_id).await;

    let (status, ack) = reconcile(
        &app,
        &token,
        &book_id,
        json!({"tx_ids": [t1.as_str(), t2.as_str()], "status": "reconciled"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "odsúhlasenie: {ack}");

    // ack je **ten istý** tvar ako pri iných operáciách (D-37: REST
    // neprepisuje operáciu, len ju otvára) — žiadne nové pole, žiadne
    // `tx_id` navyše (to vstrekuje `create_txn`, nie táto cesta)
    let mut klice: Vec<String> = ack.as_object().unwrap().keys().cloned().collect();
    klice.sort();
    assert_eq!(klice, ["op_id", "record_hash", "seq"], "tvar acku: {ack}");
    assert!(ack["op_id"].is_string(), "`op_id` reťazec: {ack}");
    assert!(ack["seq"].is_number(), "`seq` číslo (pečiatka uzla): {ack}");
    assert_eq!(
        ack["record_hash"].as_str().unwrap().len(),
        64,
        "`record_hash` je hex 64 znakov: {ack}"
    );

    for t in [&t1, &t2] {
        let (st, ver, _) = q_txn(&shared, &book_id, t);
        assert_eq!(st, "reconciled", "stav {t}: {ack}");
        assert_eq!(ver, 2, "verzia musí narásť o 1 (nie je dekorácia): {t}");
    }
    // **D-64:** odsúhlasenie **nemeň** follow-up — absencia pole v operácii
    // nie je vymazanie. Bez tohto riadku by implementácia, ktorá pri
    // reconcile prepíše follow-up na NULL, prešla všetkými ostatnými testami.
    assert_eq!(
        q_txn(&shared, &book_id, &t1).2.as_deref(),
        Some("FU-1"),
        "follow-up sa odsúhlasením nesmie meniť (D-64)"
    );
    assert_eq!(q_txn(&shared, &book_id, &t2).2, None, "follow-up {t2}");

    // súčet knihy sa prerátal — projekcia nie je len vedľajší produkt
    assert_ne!(
        live_checksum(&app, &token, &book_id).await,
        sum_pred,
        "odsúhlasenie musí zmeniť súčet knihy (projekcia sa počítava znova)"
    );
}

#[tokio::test]
async fn f18i_rez2_rest_vsetky_tri_stavy_prejdu_restom() {
    // `RECONCILE_STATUSES` = reconciled | followup | unreconciled. Karta
    // písala „confirmed“ — ten v slovníku **nie je** a test na neho je v
    // `f18i_rez2_zly_stav_400_invalid_status`.
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _owner, token, _seed) = book(&app, &shared, "rez2-stavy").await;
    let acc = make_account_rest(&app, &token, &book_id, "Účet stavov").await;
    let t = make_txn(&app, &token, &book_id, &acc, "2026-05-04", None).await;

    for (want, ver) in [("followup", 2), ("unreconciled", 3), ("reconciled", 4)] {
        let (status, resp) = reconcile(
            &app,
            &token,
            &book_id,
            json!({"tx_ids": [t.as_str()], "status": want}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "stav {want}: {resp}");
        let (st, v, _) = q_txn(&shared, &book_id, &t);
        assert_eq!((st.as_str(), v), (want, ver), "postupnosť stavov cez REST");
    }
}

// --- 2) mapovanie: každý kód samostatne, s presným `code` ------------------

/// Pomocník: trvaj na `status` + `code` a vráti telo (kvôli fixtúram).
async fn expect_code(
    app: &axum::Router,
    token: &str,
    book_id: &str,
    body: Value,
    status: StatusCode,
    code: &str,
) -> Value {
    let (got_status, resp) = reconcile(app, token, book_id, body).await;
    assert_eq!(got_status, status, "očekávaný {status}: {resp}");
    assert_eq!(
        resp["code"].as_str(),
        Some(code),
        "očakávaný kód `{code}` (FE mapuje `(HTTP, kód)`, D-68): {resp}"
    );
    assert!(
        resp["error"].is_string() && !resp["error"].as_str().unwrap().is_empty(),
        "chyba musí mať aj prekladateľný text, nie len kód: {resp}"
    );
    resp
}

#[tokio::test]
async fn f18i_rez2_prazdny_zoznam_400_empty_tx_ids() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _owner, token, _seed) = book(&app, &shared, "rez2-prazdny").await;
    let err = expect_code(
        &app,
        &token,
        &book_id,
        json!({"tx_ids": [], "status": "reconciled"}),
        StatusCode::BAD_REQUEST,
        "empty_tx_ids",
    )
    .await;
    // 400, nie 409: operácia by neschválila nič — je to chyba dopytu, nie
    // konflikt so stavom knihy. (Text chyby má **diakritiku** od WI 327:
    // klientská veta obálky sa píše po slovensky s háčikmi; FE aj tak
    // mapuje `code`, nie text — D-68 platí pre mapovanie, D-127 pre text.)
    assert!(
        err["error"].as_str().unwrap().contains("neschválila"),
        "text chyby hovorí prečo: {err}"
    );
}

#[tokio::test]
async fn f18i_rez2_strop_501_400_too_many_tx_ids() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _owner, token, _seed) = book(&app, &shared, "rez2-strop").await;
    // 501 **platných** UUID: stráž musí padnúť na počte, nie na tvare id.
    // Skutočných 501 transakcií tu netreba — `validate_shape` beží pred
    // bránou (D-37) a to je presne to, čo táto karta o dverách tvrdí.
    let ids: Vec<String> = (1..=501).map(uid).collect();
    expect_code(
        &app,
        &token,
        &book_id,
        json!({"tx_ids": ids, "status": "reconciled"}),
        StatusCode::BAD_REQUEST,
        "too_many_tx_ids",
    )
    .await;
}

#[tokio::test]
async fn f18i_rez2_duplicitny_id_400_tx_id_duplicate() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _owner, token, _seed) = book(&app, &shared, "rez2-dup").await;
    let acc = make_account_rest(&app, &token, &book_id, "Účet duplicity").await;
    let t = make_txn(&app, &token, &book_id, &acc, "2026-05-05", None).await;
    expect_code(
        &app,
        &token,
        &book_id,
        json!({"tx_ids": [t.as_str(), t.as_str()], "status": "reconciled"}),
        StatusCode::BAD_REQUEST,
        "tx_id_duplicate",
    )
    .await;
    // duplicitný id by bez stráže znamenal **dve** zvýšenia verzie tej istej
    // položky z jednej operácie
    assert_eq!(q_txn(&shared, &book_id, &t).1, 1, "odmietnutá operácia nesiahla na verziu");
}

#[tokio::test]
async fn f18i_rez2_zly_stav_400_invalid_status() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _owner, token, _seed) = book(&app, &shared, "rez2-zly-stav").await;
    let acc = make_account_rest(&app, &token, &book_id, "Účet zlého stavu").await;
    let t = make_txn(&app, &token, &book_id, &acc, "2026-05-06", None).await;

    // `confirmed` je slovo z karty — v slovníku **nie je**. `void` a
    // `duplicate` sú stavové kódy transakcie, ale nie kódy odsúhlasenia
    // (zrušenie je iný úmysel a patrí na `txn_update`, rez 1).
    for bad in ["confirmed", "void", "duplicate", ""] {
        expect_code(
            &app,
            &token,
            &book_id,
            json!({"tx_ids": [t.as_str()], "status": bad}),
            StatusCode::BAD_REQUEST,
            "invalid_status",
        )
        .await;
    }
    assert_eq!(
        q_txn(&shared, &book_id, &t),
        ("unreconciled".to_string(), 1, None),
        "zamietnutý stav nesmie na položke zanechať stopu"
    );
}

/// `followup_too_long` / `followup_control_chars` nevznikajú z odsúhlasenia
/// (to `followup` nesiaha, D-64) ale z `check_meta_text` na `txn_create` /
/// `txn_update`. Mapujeme ich, lebo FE (D-68) potrebuje rozlíšiť „follow-up
/// je príliš dlhý“ od „uzol odmietol niečo neznáme“ — a tento test zároveň
/// dokazuje, že mapovanie **nepokazilo** create/update.
#[tokio::test]
async fn f18i_rez2_followup_meta_400_too_long_a_control_chars() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _owner, token, _seed) = book(&app, &shared, "rez2-meta").await;
    let acc = make_account_rest(&app, &token, &book_id, "Účet follow-upu").await;

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({
            "account_id": acc, "date": "2026-05-07", "amount": "10.00",
            "followup": "x".repeat(65)
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "followup 65 znakov: {resp}");
    assert_eq!(resp["code"], json!("followup_too_long"), "{resp}");

    let (status, resp) = call(
        &app,
        Method::POST,
        &format!("/m/finance/books/{book_id}/transactions"),
        Some(&token),
        Some(json!({
            "account_id": acc, "date": "2026-05-07", "amount": "10.00",
            "followup": "bad\u{7}value"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "followup s riadiacim znakom: {resp}");
    assert_eq!(resp["code"], json!("followup_control_chars"), "{resp}");

    // rovnaké dve chyby na `txn_update` — mapovanie platí pre obe cesty
    let t = make_txn(&app, &token, &book_id, &acc, "2026-05-08", Some("v pohode")).await;
    let (status, resp) = call(
        &app,
        Method::PUT,
        &format!("/m/finance/books/{book_id}/transactions/{t}"),
        Some(&token),
        Some(json!({"followup": "y".repeat(65)})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "update follow-upu: {resp}");
    assert_eq!(resp["code"], json!("followup_too_long"), "{resp}");
    assert_eq!(
        q_txn(&shared, &book_id, &t).2.as_deref(),
        Some("v pohode"),
        "zamietnutý update nenechá stopu (D-64)"
    );
}

// --- 3) 404 nie je 400; atómovosť platí aj na dverách ----------------------

#[tokio::test]
async fn f18i_rez2_chybajuca_polozka_404_txn_not_found_a_atomicita() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _owner, token, _seed) = book(&app, &shared, "rez2-404").await;
    let acc = make_account_rest(&app, &token, &book_id, "Účet 404").await;
    let t1 = make_txn(&app, &token, &book_id, &acc, "2026-05-09", None).await;
    let ghost = uid(0x1234);

    let err = expect_code(
        &app,
        &token,
        &book_id,
        json!({"tx_ids": [t1.as_str(), ghost.as_str()], "status": "reconciled"}),
        StatusCode::NOT_FOUND,
        "txn_not_found",
    )
    .await;

    // **atómovosť na RESTe:** jedna chýbajúca položka zamietne celú
    // operáciu. Bez tohto riadku by implementácia, ktorá overuje položky až
    // pri aplikácii, prešla — prvá položka by bola odsúhlasená a test by
    // tvrdil, že dvere len preniesli 404.
    assert_eq!(
        q_txn(&shared, &book_id, &t1),
        ("unreconciled".to_string(), 1, None),
        "zamietnutá dávka nesmie zmeniť ani jednu položku: {err}"
    );
}

#[tokio::test]
async fn f18i_rez2_polozka_v_kosi_404_txn_not_found() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _owner, token, _seed) = book(&app, &shared, "rez2-kos").await;
    let acc = make_account_rest(&app, &token, &book_id, "Účet koša").await;
    let t = make_txn(&app, &token, &book_id, &acc, "2026-05-10", None).await;
    let (status, resp) = call(
        &app,
        Method::DELETE,
        &format!("/m/finance/books/{book_id}/transactions/{t}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "zmazanie: {resp}");
    // **Kôš je operácia ako každá iná** — verziu zdvihne (D-64: kôš nie je
    // vymazanie riadka, je to stav). Základ si zmeráme: „odmietnuté
    // odsúhlasenie nesiahlo na položku“ sa dá tvrdiť len voči zmeranému
    // základu, nie voči hodnote, ktorú si test vymyslel.
    let ver_po_kosi = q_txn(&shared, &book_id, &t).1;
    assert_eq!(ver_po_kosi, 2, "kôš je operácia a verziu zdvihne o 1");

    let err = expect_code(
        &app,
        &token,
        &book_id,
        json!({"tx_ids": [t.as_str()], "status": "reconciled"}),
        StatusCode::NOT_FOUND,
        "txn_not_found",
    )
    .await;
    // Text je **s diakritikou** („v koši“) a líši koš od neexistencie —
    // klient má položku obnoviť, nie vymazať. (Dôvody operácií sa
    // canonicalizujú bez diakritiky, texty brány nie: toto je veta pre
    // človeka, `code` je identifikátor, D-68.)
    assert!(
        err["error"].as_str().unwrap().contains("koši"),
        "text líši kos od neexistencie (klient ju má obnoviť): {err}"
    );
    assert!(
        err["error"].as_str().unwrap().contains("obnov"),
        "text hovorí, čo má klient urobiť: {err}"
    );
    let (st, ver, _) = q_txn(&shared, &book_id, &t);
    assert_eq!(
        (st.as_str(), ver),
        ("unreconciled", ver_po_kosi),
        "odmietnuté odsúhlasenie nesiahlo na položku v koši (ani verziu)"
    );
}

// --- 4) oprávnenie: rozhodnutie manažéra je merateľné ----------------------

#[tokio::test]
async fn f18i_rez2_uctovnik_smie_citatel_nesmie() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _owner, token, _seed) = book(&app, &shared, "rez2-roles").await;
    let acc = make_account_rest(&app, &token, &book_id, "Účet rolí").await;
    let t1 = make_txn(&app, &token, &book_id, &acc, "2026-05-11", None).await;
    let t2 = make_txn(&app, &token, &book_id, &acc, "2026-05-12", None).await;

    let tok_accountant = add_member(&app, &shared, &token, &book_id, "clen-accountant", "accountant").await;
    let tok_reader = add_member(&app, &shared, &token, &book_id, "clen-reader", "reader").await;

    // Účtovník **smie** odsúhlasovať (doc 1018 §4) — na dverách, nie len v
    // matici operácie.
    let (status, resp) = reconcile(
        &app,
        &tok_accountant,
        &book_id,
        json!({"tx_ids": [t1.as_str()], "status": "reconciled"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "účtovník smie odsúhlasovať: {resp}");
    assert_eq!(q_txn(&shared, &book_id, &t1).0, "reconciled");

    // Čitateľ nesmie. Kód je `not_member` (nie `not_manager`): ani
    // `txn_update`, ani `txn_reconcile` nie sú v `MANAGE_OP_TYPES`.
    let (status, resp) = reconcile(
        &app,
        &tok_reader,
        &book_id,
        json!({"tx_ids": [t2.as_str()], "status": "reconciled"}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "čitateľ nesmie: {resp}");
    assert_eq!(resp["code"], json!("not_member"), "{resp}");
    // **Uzamykáme aj text:** dvere strážime akciou `txn_update` (rozhodnutie
    // manažéra, WI 60), takže odmietnutie menuje `txn_update`. Zmena na
    // `txn_reconcile` by bola jedno slovo a **nezmenila by právomoc**
    // (`role_allows` má obe akcie na tom istom riadku) — mení len text, preto
    // je tu tento riadok, aby sa nedala uskutočniť potichu. Deklarované v MR.
    assert!(
        resp["error"].as_str().unwrap().contains("txn_update"),
        "text odmietnutia menuje akciu, ktorou strážime dvere: {resp}"
    );
    assert_eq!(
        q_txn(&shared, &book_id, &t2),
        ("unreconciled".to_string(), 1, None),
        "odmietnutie nesmie na položke zanechať stopu"
    );
}

// --- 5) tvar tela: strojový kód, alebo aj nie (deklarovane) ---------------

#[tokio::test]
async fn f18i_rez2_nezname_pole_422_unknown_field() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _owner, token, _seed) = book(&app, &shared, "rez2-kluc").await;
    let acc = make_account_rest(&app, &token, &book_id, "Účet kľúča").await;
    let t = make_txn(&app, &token, &book_id, &acc, "2026-05-13", None).await;

    // Karta písala **400**. Repo konvencia je **422 `unknown_field`**
    // (WI 149 / D-64, `CodedJson`): status meria axum 0.8 a mení ho len
    // vlastný extractor. Test tvrdí to, čo uzol reálne robí, a MR to
    // deklaruje — nie to, čo kartu napísali.
    let (status, resp) = reconcile(
        &app,
        &token,
        &book_id,
        json!({"tx_ids": [t.as_str()], "status": "reconciled", "txid": "preklep"}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "neznámy kľúč: {resp}");
    assert_eq!(resp["code"], json!("unknown_field"), "{resp}");
    assert!(
        resp["error"]
            .as_str()
            .unwrap_or("")
            .contains("kľúč „txid“ v tejto operácii nepatrí (dovolené: tx_ids, status)"),
        "WI 330: znenie je spoločné s modulovou cestou (`accounts::unknown_field_veta`) a \
         zoznam povolených sa vyberá zo serde textu tvaru `expected \\`a\\` or \\`b\\``: {resp}"
    );
    assert!(
        !resp["error"].as_str().unwrap_or("").contains("Failed to deserialize"),
        "surová serde veta so súradnicou `at line 1 column 79` patrí do logu, nie do \
         klientského poľa `error` (WI 330): {resp}"
    );
    assert_eq!(q_txn(&shared, &book_id, &t).1, 1, "odmietnuté telo nesiahlo na položku");
}

#[tokio::test]
async fn f18i_rez2_chybajuci_stav_422_text_plain_bez_kodu() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _owner, token, _seed) = book(&app, &shared, "rez2-chyba-tvar").await;
    let acc = make_account_rest(&app, &token, &book_id, "Účet tvaru").await;
    let t = make_txn(&app, &token, &book_id, &acc, "2026-05-14", None).await;

    // **Deklarovaná medzera, nie zametená:** `CodedJson` ozvláštni len
    // odmietnutia, ktorých text obsahuje „unknown field“ (WI 149). Chýbajúce
    // pole `status` odmietne axum a jeho telo je `text/plain` **bez kľúča
    // `code`**. Status zostáva 422, strojový kód klient nedostane. (Karta
    // volá po 400; repo konvencia je 422 a toto je jej dôsledok — MR.)
    for body in [
        json!({"tx_ids": [t.as_str()]}),
        json!({"status": "reconciled"}),
        json!({"tx_ids": t.as_str(), "status": "reconciled"}),
    ] {
        let (status, ct, bytes) = call_raw(
            &app,
            Method::POST,
            &format!("/m/finance/books/{book_id}/transactions/reconcile"),
            Some(&token),
            Some(body.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "telo {body}: {status}");
        assert!(ct.starts_with("text/plain"), "obsah typ pre {body}: {ct}");
        let text = String::from_utf8_lossy(&bytes).into_owned();
        assert!(
            !text.contains("\"code\""),
            "toto odmietnutie vedome NIE JE kódované (WI 149 len unknown field): {text}"
        );
    }
    assert_eq!(q_txn(&shared, &book_id, &t).1, 1, "odmietnuté telá nesiahli na položku");
}

/// Neplatný tvar **vnútri** platného DTO (UUID nesedí) ide do modulu a ten
/// ho vie oznámiť len všeobecným `rejected`. Pinujeme súčasný stav — či sa z
/// toho stane kódovaná 400, rozhoduje riaditeľ (rovnaký vzor ako
/// `error_rejected_split_overflow.json` vo WI 116, OTÁZKA 716).
#[tokio::test]
async fn f18i_rez2_zle_uuid_422_rejected_pinned() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _owner, token, _seed) = book(&app, &shared, "rez2-uuid").await;
    let err = expect_code(
        &app,
        &token,
        &book_id,
        json!({"tx_ids": ["nie-uuid"], "status": "reconciled"}),
        StatusCode::UNPROCESSABLE_ENTITY,
        "rejected",
    )
    .await;
    assert!(
        err["error"].as_str().unwrap().contains("UUID"),
        "text hovorí, čo je na id zle: {err}"
    );
}

// --- 6) routa sa nesráža s parametrom `{t}` --------------------------------

#[tokio::test]
async fn f18i_rez2_routa_sa_nezrazava_s_parametrom_t() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _owner, token, _seed) = book(&app, &shared, "rez2-koliduje").await;
    let acc = make_account_rest(&app, &token, &book_id, "Účet kolízie").await;
    let t = make_txn(&app, &token, &book_id, &acc, "2026-05-15", None).await;

    // (a) detail pod parametrom `{t}` funguje ďalej — nová statická vetva
    //     `reconcile` nesmú parameter zahltiť
    let (status, resp) = call(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions/{t}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "detail transakcie: {resp}");

    // (b) GET na novej ceste **neprepadáne** na detail s `t = "reconcile"`:
    //     matchit 0.8 uprednostní statický segment a axum na ňom GET nemá
    //     registrovaný → 405, nie 404 `txn_not_found`. (Klient, ktorý by
    //     dostal 404 s `txn_not_found`, by si myslel, že mu chýba transakcia
    //     s id „reconcile“.)
    let (status, _ct, bytes) = call_raw(
        &app,
        Method::GET,
        &format!("/m/finance/books/{book_id}/transactions/reconcile"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "GET na novej ceste: {status}");
    // axum 0.8 odpovie na `MethodRouter` **bez tela** (nemá čo povedať). To
    // je v poriadku — podstatné je, že to **nie je** 404 s `txn_not_found`:
    // klient by si inak myslel, že mu chýba transakcia s id „reconcile“, a
    // začal by ju hľadať v koši.
    let text = String::from_utf8_lossy(&bytes).into_owned();
    assert!(
        !text.contains("txn_not_found"),
        "405 sa nesmie tváriť ako 404 `txn_not_found`: {text}"
    );
}

// --- 6b) WI 177: oprava E0061 musí držať **obe** polovice rozhodnutia #1788 --

/// **Behaviorálny test opravy, ktorú táto MR prináša** (E0061,
/// `accounts.rs:1038` — main @ `1ccb31f` sa **nekomplikoval**).
///
/// Vetva `txn_reconcile` (WI 60 rez 1, `!80`) volala tvarovú bránu
/// `reject_unknown_keys` bez parametra `ParseMode`, ktorý jej pridala WI 170
/// (`!81`). Sčítanie oboch MR bolo sémantický konflikt, ktorý trial merge
/// nevidel a cargo áno. Oprava je **jedna hodnota** (`mode`), ale rozhodnutie
/// riaditeľa **#1788** má dve polovice a obe sa musia udržať — inak by oprava
/// bola len prepísaním jedného režimu:
///
/// 1. **živá cesta** (WS aj REST) neznámy kľúč odmietne; hlavička
///    `unknown_field:` je zdroj 422 (mapovanie drží `rest_accounts::REJECT_CODES`);
/// 2. **replay logu aj obnova archívu** to prijmú — inak by sa log, ktorý na
///    uzle bez stráže WI 149 oprávnene vznikol, nedal prečítať ani obnoviť.
///
/// Test je na úrovni `parse_op` / `parse_op_in`, lebo práve tam sa režim dedí
/// od volajúceho. REST dvere tú istú vetvu uzatvárajú o úroveň vyššie (DTO s
/// `deny_unknown_fields` ⇒ 422 `unknown_field` skôr, ako sa k bráne vôbec
/// dôjde) — to meria `f18i_rez2_nezname_pole_422_unknown_field`. Test preto
/// nie je duplikát: bez neho by sa dal parameter `mode` vymeniť za
/// `ParseMode::Live` natvrdo a všetky REST testy by zostali zelené, pričom by
/// sa pokazila obnova archívu.
#[test]
fn f18i_rez2_parsemode_vetva_reconcile_zije_422_replay_prijima() {
    let book = uid(0x1770);
    let tx = uid(0x1772);
    let obalka = |extra: Option<(&str, Value)>| -> String {
        let mut data = Map::new();
        data.insert("tx_ids".into(), json!([tx]));
        data.insert("status".into(), json!("reconciled"));
        if let Some((k, v)) = extra {
            data.insert(k.into(), v);
        }
        json!({
            "op_id": uid(0x1773),
            "type": "txn_reconcile",
            "book_id": book,
            "ts": 1_700_002_000i64,
            "by": "bb".repeat(32),
            "data": Value::Object(data),
        })
        .to_string()
    };

    // (1) korektná operácia prejde v **oboch** režimoch — inak by nasledujúce
    //     dve tvrdenia padlo na niečom úplne inom a test by nerozhodoval
    for mode in [finance::ParseMode::Live, finance::ParseMode::Replay] {
        finance::parse_op_in(&obalka(None), mode)
            .unwrap_or_else(|e| panic!("korektná operácia musí prejsť v režime {mode:?}: {}", e.reason));
    }

    // (2) živá cesta odmietne kľúč, ktorý táto operácia nikdy nemala (`note`
    //     patrí na `txn_create`/`txn_update`)
    {
        let zle = obalka(Some(("note", json!("túto operácia nepatrí"))));
        let e = match finance::parse_op(&zle) {
            Ok(_) => panic!("živá cesta MUSÍ odmietnuť neznámy kľúč — inak je oprava len prepísanie režimu"),
            Err(e) => e,
        };
        assert!(
            e.reason.contains("unknown_field"),
            "hlavička `unknown_field:` je zdroj 422, bez nej by REST padol na všeobecné `rejected`: {}",
            e.reason
        );
        assert!(
            e.reason.contains("tx_ids, status"),
            "hláška menuje povolené kľúče, aby preklep dal zmysel: {}",
            e.reason
        );
    }

    // (3) **replay** to prijme — log aj archív sa musia dať obnoviť (#1788).
    //     Presne toto sa rozbije, ak niekto doplní `ParseMode::Live` natvrdo.
    finance::parse_op_in(&obalka(Some(("note", json!("túto operácia nepatrí")))), finance::ParseMode::Replay)
        .unwrap_or_else(|e| panic!("replay MUSÍ prijať to, čo v logu oprávnene je: {}", e.reason));
}

// --- 7) M1 review (komentár 1924, bod 1): obnova z archívu ---------------

#[tokio::test]
async fn f18i_rez2_obnova_z_archivu_do_novej_ulozne_s_reconcile_a_followup() {
    // **Úložňa A:** kniha, v ktorej log obsahuje `txn_reconcile` **aj**
    // follow-up (pole nastavené operáciou `txn_update`). Presne tento log
    // M1 žiada obnoviť — rez 1 mal test, rez 2 ho musí mať po dverách.
    // Úložňa je **súborová**: archív sa ukladá do adresára pri úložni a
    // in-memory úložňa knižnicu záloh nemá (503 `backup_dir_unavailable`).
    let (shared_a, _dir_a) = temp_store("obnova-a");
    let app_a = router_with(shared_a.clone());
    let (book_a, _owner_a, tok_a, _seed_a) = book(&app_a, &shared_a, "rez2-obnova").await;
    let acc = make_account_rest(&app_a, &tok_a, &book_a, "Účet obnovy").await;
    let t1 = make_txn(&app_a, &tok_a, &book_a, &acc, "2026-04-01", Some("FU-42")).await;
    let t2 = make_txn(&app_a, &tok_a, &book_a, &acc, "2026-04-02", None).await;

    // follow-up pole nastavené **operáciou**, nie len pri vkladaní — aby sa
    // v logu objavila aj cesta `txn_update.followup`
    let (status, resp) = call(
        &app_a,
        Method::PUT,
        &format!("/m/finance/books/{book_a}/transactions/{t2}"),
        Some(&tok_a),
        Some(json!({"followup": "FU-77"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "follow-up update: {resp}");

    // dve odsúhlasenia RESTom: jedno na `reconciled`, druhé na `followup`
    for (tx, want) in [(&t1, "reconciled"), (&t2, "followup")] {
        let (status, ack) = reconcile(
            &app_a,
            &tok_a,
            &book_a,
            json!({"tx_ids": [tx.as_str()], "status": want}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "odsúhlasenie na {want}: {ack}");
    }
    let checksum_a = live_checksum(&app_a, &tok_a, &book_a).await;

    // **záloha** a stiahnuté bajty archívu (rovnaká cesta ako f18p)
    let (status, body) = call(
        &app_a,
        Method::POST,
        &format!("/m/finance/books/{book_a}/backup"),
        Some(&tok_a),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "backup: {body}");
    let archive_id = body["archive_id"].as_str().unwrap().to_string();
    let (status, _ct, bytes) = call_raw(
        &app_a,
        Method::GET,
        &format!("/m/finance/books/{book_a}/backup/{archive_id}"),
        Some(&tok_a),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "archív: {status}");
    assert!(!bytes.is_empty(), "archív nesmie byť prázdny");
    let archive_hex = to_hex_static(&bytes);

    // **Úložňa B:** celá nová (scenár strateného disku). Obnovuje hociktorý
    // aktívny účet — hex upload je právo zakladať (`finance_backup.rs`).
    let (shared_b, _dir_b) = temp_store("obnova-b");
    let app_b = router_with(shared_b.clone());
    let (_z, tok_b) = make_session(
        &shared_b,
        "zachranka-rez2",
        &[&seed_for("zachranka-rez2")],
    );
    let (status, body) = call(
        &app_b,
        Method::POST,
        "/m/finance/books/restore",
        Some(&tok_b),
        // **rovnaké meno** ako zdroj: inak by porovnanie projekcie zistilo
        // rozdiel v `fin_book.name`, ktorý nie je stratou dát
        Some(json!({"archive_hex": archive_hex, "name": "rez2-obnova"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "restore do novej úložne: {body}");
    let book_b = body["book"]["book_id"].as_str().unwrap().to_string();
    assert!(
        body["replayed"].as_u64().unwrap() >= 7,
        "log musí obsahovať knihu + účet + 2 transakcie + update + 2× reconcile: {body}"
    );
    assert_eq!(
        body["checksum"].as_str().unwrap(),
        checksum_a,
        "súčet obnovenej knihy v NOVEJ úložni = súčet zdroja"
    );

    // **riadok po riadku** — a najprv dôkaz, že porovnávame niečo netriviálne:
    // projekcia zdroja musí skutočne niesť stavy z odsúhlasenia a follow-up.
    let rows_a = {
        let s = shared_a.lock().unwrap_or_else(|p| p.into_inner());
        projection_rows(&s, &book_a)
    };
    let tx_rows = rows_a
        .iter()
        .find(|(label, _)| label == "fin_transaction")
        .map(|(_, rows)| rows.clone())
        .unwrap_or_default();
    assert_eq!(tx_rows.len(), 2, "v projekcii musia byť obe položky: {tx_rows:?}");
    let po_tx = |tx: &str| -> Vec<String> {
        tx_rows
            .iter()
            .find(|r| r[0] == tx)
            .unwrap_or_else(|| panic!("položka {tx} nie v projekcii: {tx_rows:?}"))
            .clone()
    };
    // stĺpce: tx_id, account_id, date, amount, note, status, version, followup, trashed_on
    // `t1` = create (v1) + reconcile (v2); `t2` = create (v1) + follow-up
    // update (v2) + reconcile (v3). Verzie nie sú dekorácia — každá operácia
    // v logu je zdvihne, a presne tento počet operácií obnovuje replay.
    assert_eq!(&po_tx(&t1)[5..9], &["reconciled", "2", "FU-42", "~"], "zdrojová projekcia t1");
    assert_eq!(
        &po_tx(&t2)[5..9],
        &["followup", "3", "FU-77", "~"],
        "zdrojová projekcia t2 (create + follow-up update + reconcile)"
    );

    let rows_b = {
        let s = shared_b.lock().unwrap_or_else(|p| p.into_inner());
        projection_rows(&s, &book_b)
    };
    assert_eq!(
        rows_a, rows_b,
        "obnova z archívu s `txn_reconcile` a follow-upom musí dať rovnakú projekciu"
    );

    // súčet je stabilný aj po **opätovnom prepočte** (cache neklame). Cez
    // úložňu, nie REST: členstvo obnovenej knihy pochádza z logu a účet,
    // ktorý obnovu spustil, v ňom nie je (identita je vec jadra, mimo rezu).
    {
        let mut s = shared_b.lock().unwrap_or_else(|p| p.into_inner());
        s.module_conn()
            .execute(
                "UPDATE fin_projection_meta SET checksum_version = 0 WHERE book_id = ?1",
                rusqlite::params![book_b.as_str()],
            )
            .unwrap();
        let recomputed = finance::book_checksum(s.read_conn(), &book_b).unwrap();
        assert_eq!(
            recomputed, checksum_a,
            "opätovný prepočet súčtu v NOVEJ úložni musí sedieť so zdrojom"
        );
    }
}

// --- 8) kontraktové fixtúry (D-69: BE fixture = zdroj pravdy) -------------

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

/// Vzor `write_or_compare` z `finance_f18d_rest.rs`: fixtúru **generuje test
/// z živého handlera** (`UPDATE_CONTRACTS=1`) a bez tohto nastavenia ju
/// **porovnáva**. Fixtúra teda nemôže zaostať za kódom.
fn write_or_compare(name: &str, got: &Value) {
    let path = contracts_dir().join(name);
    let want = serde_json::to_string_pretty(got).expect("pretty json") + "\n";
    if std::env::var("UPDATE_CONTRACTS").is_ok() {
        std::fs::write(&path, &want).expect("zapis fixture");
        return;
    }
    let old = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("chýba kontraktový fixture {} — spusti UPDATE_CONTRACTS=1", path.display()));
    assert_eq!(
        old,
        want,
        "kontrakt {} sa líši od fixtureu (ak je zmena zámer, prepíš fixtures a zosynchronizuj FE kópiu)",
        name
    );
}

/// Chybové obálky nových kódov (D-69): FE mapuje `(HTTP, kód)` a bez
/// záznamu by sťahoval neoverený súbor.
#[tokio::test]
async fn f18i_rez2_chybove_fixtury_d69() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _owner, token, _seed) = book(&app, &shared, "rez2-fixtury").await;
    let acc = make_account_rest(&app, &token, &book_id, "Účet fixtúr").await;
    let t = make_txn(&app, &token, &book_id, &acc, "2026-06-01", None).await;

    /// `(názov fixtúry, telo dopytu, aliasy)`. Aliasy sú potrebné všade, kde
    /// uzol do textu **píše hodnotu**, ktorá nie je deterministická (id
    /// položky): fixtúra by inak obsahovala náhodné UUID a porovnanie by
    /// padlo na ďalšom behu — nie preto, že by sa niečo zmenilo.
    type ChybovyPripad<'a> = (&'static str, Value, Vec<(&'a str, &'a str)>);
    let cases: Vec<ChybovyPripad<'_>> = vec![
        (
            "error_empty_tx_ids.json",
            json!({"tx_ids": [], "status": "reconciled"}),
            vec![],
        ),
        (
            "error_tx_id_duplicate.json",
            json!({"tx_ids": [t.as_str(), t.as_str()], "status": "reconciled"}),
            vec![(t.as_str(), "<tx_id>")],
        ),
        (
            "error_invalid_status.json",
            json!({"tx_ids": [t.as_str()], "status": "confirmed"}),
            vec![(t.as_str(), "<tx_id>")],
        ),
        (
            "error_reconcile_txn_not_found.json",
            json!({"tx_ids": [uid(0x42).as_str()], "status": "reconciled"}),
            vec![],
        ),
        (
            "error_unknown_field_reconcile.json",
            json!({"tx_ids": [t.as_str()], "status": "reconciled", "txid": "preklep"}),
            vec![(t.as_str(), "<tx_id>")],
        ),
    ];
    for (name, body, aliases) in cases {
        let (_status, resp) = reconcile(&app, &token, &book_id, body).await;
        write_or_compare(name, &normalize_json(&resp, &aliases));
    }
    // `too_many_tx_ids` má v texte počet — fixtúra by s číslom 501 bola
    // krehká na zmenu stropu, preto ju pinujeme samostatne a **normalizujeme**
    // počet na alias (rovnaké právo ako `normalize_json` v D-69).
    let ids: Vec<String> = (1..=501).map(uid).collect();
    let (_status, resp) = reconcile(
        &app,
        &token,
        &book_id,
        json!({"tx_ids": ids, "status": "reconciled"}),
    )
    .await;
    let normalized = normalize_json(&resp, &[("501", "<n>"), ("500", "<strop>")]);
    write_or_compare("error_too_many_tx_ids.json", &normalized);
}

fn normalize_json(v: &Value, ids: &[(&str, &str)]) -> Value {
    let s = serde_json::to_string_pretty(v).expect("serializacia");
    let mut s = s;
    for (real, alias) in ids {
        s = s.replace(real, alias);
    }
    serde_json::from_str(&s).expect("normalizovany json je platny")
}

/// `contracts/finance/reconcile.json` je **záväzok**: status, množina
/// kľúčov, typy aj `priklad` musia sedieť na živú odpoveď (vzor
/// `wi123_fixtura_transfer_drzi_zivu_odpoved`).
#[tokio::test]
async fn f18i_rez2_fixtura_reconcile_drzi_zivu_odpoved() {
    let shared = store();
    let app = router_with(shared.clone());
    let (book_id, _owner, token, _seed) = book(&app, &shared, "rez2-fixtura").await;
    let acc = make_account_rest(&app, &token, &book_id, "Účet kontraktu").await;
    let t1 = make_txn(&app, &token, &book_id, &acc, "2026-06-02", None).await;
    let t2 = make_txn(&app, &token, &book_id, &acc, "2026-06-03", None).await;

    let (status, resp) = reconcile(
        &app,
        &token,
        &book_id,
        json!({"tx_ids": [t1.as_str(), t2.as_str()], "status": "reconciled"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "odsúhlasenie: {resp}");

    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/finance/reconcile.json");
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("chýba kontraktová fixtúra {:?}: {e}", path));
    let fx: Value = serde_json::from_str(&raw).expect("reconcile.json je platný JSON");

    // 1) status, ktorý fixtúra sľubuje
    assert_eq!(
        fx["status"].as_i64().unwrap() as u16,
        status.as_u16(),
        "fixtúra sľubuje iný status, než uzol vracia: {fx}"
    );

    // 2) kľúče živej odpovede = kľúče fixtúry (presne tá istá množina)
    let mut live: Vec<String> = resp.as_object().unwrap().keys().cloned().collect();
    let mut want: Vec<String> = fx["klice"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    live.sort();
    want.sort();
    assert_eq!(live, want, "kľúče odpovede nesedia s fixtúrou: {resp}");

    // 3) `priklad` musí mať tie isté kľúče ako `klice`
    let mut priklad: Vec<String> = fx["priklad"].as_object().unwrap().keys().cloned().collect();
    priklad.sort();
    assert_eq!(priklad, want, "`priklad` neobsahuje presne kľúče z `klice`: {fx}");

    // 4) typy: `seq` je číslo (pečiatka uzla, D-25), id a hash reťazce
    assert!(resp["seq"].is_number(), "`seq` musí byť číslo: {resp}");
    for k in ["op_id", "record_hash"] {
        assert!(resp[k].is_string(), "`{k}` musí byť reťazec: {resp}");
    }
    assert_eq!(resp["record_hash"].as_str().unwrap().len(), 64, "`record_hash` hex 64: {resp}");

    // 5) odpoveď **nie je peňažný náhľad** — žiadny `_minor` kľúč (D-68/D-75)
    for k in live.iter() {
        assert!(!k.ends_with("_minor"), "potvrdenie nesmie niesť `_minor`: {resp}");
    }

    // 6) fixtúra tvrdí, **čo** sa stalo s každou položkou — nech to dokáže
    //    ten istý test, nie opis karty.
    for t in [&t1, &t2] {
        let (st, ver, _) = q_txn(&shared, &book_id, t);
        assert_eq!((st.as_str(), ver), ("reconciled", 2), "tvrdenie fixtúry o stavu a verzii: {t}");
    }

    // 7) `request.priklad` nie je opis — je to telo, ktoré uzol **dnes
    //    akceptuje**. Skontrolujeme množinu kľúčov requestu, dosadíme živé
    //    `tx_id` za zástupné symboly a pošleme ho.
    let rq = fx["request"].as_object().unwrap();
    let mut priklad_klice: Vec<String> = rq["priklad"].as_object().unwrap().keys().cloned().collect();
    let mut want_klice: Vec<String> = rq["klice"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    priklad_klice.sort();
    want_klice.sort();
    assert_eq!(
        priklad_klice, want_klice,
        "`request.priklad` neobsahuje presne kľúče z `request.klice`: {fx}"
    );
    let status_v_priklade = rq["priklad"]["status"].as_str().unwrap();
    assert!(
        matches!(status_v_priklade, "reconciled" | "followup" | "unreconciled"),
        "fixtúra sľubuje stav mimo `RECONCILE_STATUSES`: {status_v_priklade}"
    );
    let mut telo = rq["priklad"].as_object().unwrap().clone();
    telo.insert("tx_ids".into(), json!([t1.as_str(), t2.as_str()]));
    let (status2, resp2) = reconcile(&app, &token, &book_id, Value::Object(telo)).await;
    assert_eq!(
        status2,
        StatusCode::OK,
        "request príklad fixtúry musí byť akceptovateľné telo: {resp2}"
    );
}
