//! **WI 437 — `GET /members/accounts`: jeden riadok na účet.**
//!
//! `GET /members` vracia riadok na **aktívny device kľúč** (kryptovrstva
//! potrebuje mapu `kľúč → meno`, deduplikácia by tam bola chyba). Zoznam
//! členov v UI však potrebuje `účet → meno + avatar` a pri dvoch zariadeniach
//! videl dva rovnaké riadky. Rozhodnutie riaditeľa #6405: **samostatný
//! endpoint** `GET /members/accounts` (jedna cesta = jeden tvar odpovede),
//! `GET /members` sa nemení.
//!
//! Člen = účet s aspoň jedným **nerevokovaným** kľúčom (tá istá definícia
//! ako v `/members`, len zhlukovaná kódom na strane uzla — D-37: klient
//! nezhlukuje podľa mena). `device_count` = počet nerevokovaných kľúčov.
//!
//! Fixtúra `contracts/members/members_accounts.json` (D-69) — píše ju test
//! `wi437_fixtura_d69_members_accounts` zo živého handlera, binárka je
//! menovaná v jobe `contracts`; FE kópiu prenesie bot sync (D-151).

use axum::body::Body;
use axum::http::{Request, StatusCode};
use myhsn_core::identity::DevicePublicKey;
use node::api::{api_router, SharedStore};
use node::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt; // oneshot

const NOW: u64 = 1_765_000_000;

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().expect("in-memory store")))
}

fn key(seed: u8) -> DevicePublicKey {
    DevicePublicKey::from_seed(&[seed; 32])
}

/// Účet s `devices` kľúčmi (seedy `first_seed..`); vráti id účtu a id
/// device riadkov.
fn account(shared: &SharedStore, name: &str, first_seed: u8, devices: u8) -> ([u8; 32], Vec<i64>) {
    let mut s = shared.lock().unwrap();
    let acc = s.create_account(name, "hash-netreba", NOW).expect("ucet");
    let mut ids = Vec::new();
    for i in 0..devices {
        let d = s
            .attest_device_key(&acc.id, &key(first_seed + i), &format!("dev{i}"), NOW)
            .expect("kluc");
        ids.push(d.id);
    }
    (acc.id, ids)
}

async fn get(shared: &SharedStore, uri: &str) -> (StatusCode, Value) {
    let resp = api_router(shared.clone())
        .oneshot(Request::get(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn by_username<'a>(rows: &'a [Value], name: &str) -> &'a Value {
    rows.iter()
        .find(|r| r["username"] == json!(name))
        .unwrap_or_else(|| panic!("{name} chyba v {rows:?}"))
}

/// Jadro karty: účet s dvoma zariadeniami je v `/members` dvakrát (tvar sa
/// nemení), v `/members/accounts` raz s `device_count: 2`.
#[tokio::test]
async fn wi437_ucet_s_dvoma_zariadeniami_je_jeden_riadok_s_device_count() {
    let shared = store();
    let (alice, _) = account(&shared, "alice", 0x10, 2);
    account(&shared, "bob", 0x20, 1);
    shared.lock().unwrap().set_display_name(&alice, Some("Alica")).unwrap();

    let (st, members) = get(&shared, "/members").await;
    assert_eq!(st, StatusCode::OK);
    let members = members["members"].as_array().unwrap().clone();
    assert_eq!(members.len(), 3, "/members ostava riadok na kluc: {members:?}");

    let (st, body) = get(&shared, "/members/accounts").await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let rows = body["accounts"].as_array().expect("pole accounts");
    assert_eq!(rows.len(), 2, "riadok na ucet: {rows:?}");
    let a = by_username(rows, "alice");
    assert_eq!(a["device_count"], json!(2));
    assert_eq!(a["display_name"], json!("Alica"));
    assert_eq!(a["avatar"], Value::Null);
    let b = by_username(rows, "bob");
    assert_eq!(b["device_count"], json!(1));
    assert_eq!(b["display_name"], Value::Null);
    // poradie podľa username ako v /members
    assert_eq!(rows[0]["username"], json!("alice"));
    assert_eq!(rows[1]["username"], json!("bob"));
}

/// Dvaja ľudia s rovnakým zobrazovaným menom sú dva riadky — zhlukuje sa
/// podľa účtu, nie podľa mena (dôvod, prečo to nesmie robiť FE).
#[tokio::test]
async fn wi437_rovnake_display_name_dvoch_uctov_su_dva_riadky() {
    let shared = store();
    let (a, _) = account(&shared, "jana1", 0x30, 1);
    let (b, _) = account(&shared, "jana2", 0x40, 1);
    {
        let mut s = shared.lock().unwrap();
        s.set_display_name(&a, Some("Jana")).unwrap();
        s.set_display_name(&b, Some("Jana")).unwrap();
    }
    let (_, body) = get(&shared, "/members/accounts").await;
    let rows = body["accounts"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{rows:?}");
}

/// Revokované kľúče sa nepočítajú; účet bez aktívneho kľúča nie je člen
/// (rovnaká definícia ako `/members`).
#[tokio::test]
async fn wi437_revokovane_kluce_sa_nepocitaju_a_ucet_bez_kluca_chyba() {
    let shared = store();
    let (alice, alice_dev) = account(&shared, "alice", 0x50, 2);
    let (carol, carol_dev) = account(&shared, "carol", 0x60, 1);
    account(&shared, "dano", 0x70, 0);
    {
        let mut s = shared.lock().unwrap();
        assert!(s.revoke_device(&alice, alice_dev[0], NOW + 1).unwrap());
        assert!(s.revoke_device(&carol, carol_dev[0], NOW + 1).unwrap());
    }
    let (_, body) = get(&shared, "/members/accounts").await;
    let rows = body["accounts"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "len alice ma aktivny kluc: {rows:?}");
    assert_eq!(by_username(rows, "alice")["device_count"], json!(1));

    // zhoda s /members: tie isté mená, žiadne navyše
    let (_, m) = get(&shared, "/members").await;
    let names: Vec<&Value> = m["members"].as_array().unwrap().iter().map(|r| &r["username"]).collect();
    assert_eq!(names, vec![&json!("alice")]);
}

/// Avatar má rovnaký tvar ako v `/members` (`{url, hash}`).
#[tokio::test]
async fn wi437_avatar_ma_rovnaky_tvar_ako_members() {
    let shared = store();
    let (alice, _) = account(&shared, "alice", 0x80, 2);
    shared
        .lock()
        .unwrap()
        .put_account_avatar(&alice, "wi437-avatar", "image/png", 10, &[7u8; 32], NOW as i64)
        .unwrap();
    let (_, m) = get(&shared, "/members").await;
    let (_, body) = get(&shared, "/members/accounts").await;
    let row = by_username(body["accounts"].as_array().unwrap(), "alice");
    assert_eq!(row["avatar"], m["members"][0]["avatar"]);
    assert_eq!(row["avatar"]["url"], json!("/media/wi437-avatar"));
}

/// Prázdny uzol: prázdne pole, nie chyba.
#[tokio::test]
async fn wi437_prazdny_uzol_je_prazdne_pole() {
    let shared = store();
    let (st, body) = get(&shared, "/members/accounts").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body, json!({ "accounts": [] }));
}

fn contracts_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/members")
}

fn write_or_compare(name: &str, got: &Value) {
    let dir = contracts_dir();
    let path = dir.join(name);
    let want = serde_json::to_string_pretty(got).expect("pretty json") + "\n";
    if std::env::var("UPDATE_CONTRACTS").is_ok() {
        std::fs::create_dir_all(&dir).expect("adresar fixtur");
        std::fs::write(&path, &want).expect("zapis fixture");
        return;
    }
    let old = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!("fixtúra {}: {e} (generuj UPDATE_CONTRACTS=1)", path.display())
    });
    assert_eq!(old, want, "fixtúra {name} sa nezhoduje so živou odpoveďou");
}

/// **Fixtúra D-69:** `contracts/members/members_accounts.json` — tvar
/// odpovede zo živého handlera (účet s dvoma zariadeniami a avatarom, účet
/// s jedným zariadením bez mena). Dáta sú deterministické (pevné seedy,
/// pevné id média), takže fixtúra nepotrebuje aliasy.
#[tokio::test]
async fn wi437_fixtura_d69_members_accounts() {
    let shared = store();
    let (alice, _) = account(&shared, "alice", 0x90, 2);
    account(&shared, "bob", 0xA0, 1);
    {
        let mut s = shared.lock().unwrap();
        s.set_display_name(&alice, Some("Alica")).unwrap();
        s.put_account_avatar(&alice, "avatar-alice", "image/png", 10, &[7u8; 32], NOW as i64)
            .unwrap();
    }
    let (st, body) = get(&shared, "/members/accounts").await;
    assert_eq!(st, StatusCode::OK);
    write_or_compare("members_accounts.json", &body);
}
