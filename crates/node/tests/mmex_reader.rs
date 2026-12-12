#![cfg(feature = "module-finance")]
//! **WI 217 (F19.1):** integračné testy read-only čítačky `.mmb` (doc 1019 §1–§2).
//!
//! **NIE JE TO MMEX-OM VYGENEROVANÉ.** Každá databáza v tomto súbore je
//! SQLite databáza, ktorú test sám postavil cez rusqlite — je to
//! **testový scaffholding** čítačky, NIE MMEX fixtura a NIE pravda pre
//! testy zhody. Pravidlo WI 216 platí ďalej: skutočné fixtúry sa robia
//! ručne v MMEX na win-build VM a všetkých 8 slotov v
//! `tests/fixtures/mmex/manifest.json` je stále prázdnych. ⚠ otázky
//! doc 1019 (smerodajnosť verzie, SCALE, formát času) sa na scaffoldingu
//! **merať nedajú** — testy merajú správanie čítačky a jej rozhodnutia.
//!
//! Čo strážia (kritériá karty WI 217):
//! 1. otvorenie len na čítanie + `PRAGMA integrity_check` (doc 1019 §1),
//! 2. `.emb` nesmie prejsť ako plain SQLite (menovitá chyba, ani keby mal
//!    obsah vzhľad plain SQLite),
//! 3. neznáma vyššia verzia = menovité odmietnutie s hláškou z doc 1019 §2,
//!    nie tichý pokus,
//! 4. limit veľkosti z konfigurácie uzla (`[mmex] max_file_bytes`) platí
//!    pred otvorením,
//! 5. ID sa čítajú ako i64 (64-bit SUID od 1.9.0, doc 1019 §2),
//! 6. zápis do zdroja zlyhá a zdroj sa nezmení (žiadne vedľajšie súbory),
//! 7. čítačka hlási **oboje** (`user_version` aj `DATAVERSION`) a nezhodu
//!    rieši varovaním, nie tichou precedenciou.
//!
//! Clean-room D-104: kód MMEX som nečítal. Názvy tabuliek sú z doc 1019;
//! mená stĺpcov `INFOTABLE_V1` v scaffoldingu sú **naše neutrálne**
//! (`rid`/`key`/`value`) — doc 1019 ich neuvádza a čítačka ich nečíta
//! podľa mien, ale schema-agnosticky.

use node::modules::finance_mmex::{
    open_mmb_readonly, MmbReaderError, VersionSource, MAX_SUPPORTED_DB_VERSION,
};
use rusqlite::Connection;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

fn tmp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("myhsn-wi217-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dočasný adresár");
    dir
}

/// Postaví **scaffholdingovú** SQLite DB — NIE je to MMEX-om vygenerovaný
/// súbor. `INFOTABLE_V1` má neutrálne stĺpce (id, kľúč, hodnota): ich
/// skutočné mená v MMEX sú doc 1019 §2/§3.8 „⚠ overiť“ a čítačka ich
/// nepoužíva.
fn scaffold_db(path: &Path, user_version: i64, dataversion: Option<&str>, account_ids: &[i64]) {
    let conn = Connection::open(path).expect("viem vytvoriť scaffolding DB");
    conn.execute_batch(
        "CREATE TABLE INFOTABLE_V1 (rid INTEGER PRIMARY KEY, key TEXT, value TEXT);
         CREATE TABLE ACCOUNTLIST_V1 (ACCOUNTID INTEGER PRIMARY KEY, ACCOUNTNAME TEXT NOT NULL);",
    )
    .expect("schéma scaffoldingu");
    if let Some(dv) = dataversion {
        conn.execute(
            "INSERT INTO INFOTABLE_V1 (key, value) VALUES ('DATAVERSION', ?1)",
            rusqlite::params![dv],
        )
        .expect("DATAVERSION riadok");
    }
    conn.execute(
        "INSERT INTO INFOTABLE_V1 (key, value) VALUES ('USERNAME', 'scaffold-nie-mmex')",
        [],
    )
    .expect("USERNAME riadok");
    for id in account_ids {
        conn.execute(
            "INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME) VALUES (?1, ?2)",
            rusqlite::params![id, "účet"],
        )
        .expect("účtový riadok");
    }
    // dosť riadkov na to, aby súbor mal viac strán (test integrity_check)
    for i in 0..200 {
        conn.execute(
            "INSERT INTO INFOTABLE_V1 (key, value) VALUES (?1, ?2)",
            rusqlite::params![format!("k{i}"), "x".repeat(200)],
        )
        .expect("výplňový riadok");
    }
    conn.execute_batch(&format!("PRAGMA user_version = {user_version};"))
        .expect("PRAGMA user_version");
    drop(conn);
}

fn read_bytes(path: &Path) -> Vec<u8> {
    std::fs::read(path).expect("čítanie bajtov")
}

#[test]
fn citatka_otvori_v19_scaffold_len_na_citanie_a_hlasi_obidve_verzie() {
    let dir = tmp_dir("v19");
    let db = dir.join("min_v19.mmb");
    // NIE je to MMEX-om vygenerované — scaffholding s oboma zdrojmi verzie.
    scaffold_db(&db, 19, Some("19"), &[1, 2]);

    let file = open_mmb_readonly(&db, 64 * 1024 * 1024).expect("v19 scaffholding sa otvorí");
    let p = &file.probe;
    assert_eq!(p.user_version, 19, "PRAGMA user_version musí byť nameraný");
    assert_eq!(p.dataversion, Some(19), "riadok DATAVERSION musí byť nameraný");
    assert_eq!(p.db_version, 19);
    assert_eq!(p.version_source, VersionSource::Both);
    assert!(!p.best_effort, "v19 je povinná podpora (doc 1019 §2)");
    assert!(p.warnings.is_empty(), "zhodné zdroje → žiadne varovania");

    // `*.bak` má rovnaký formát → importér ho prijme tiež (doc 1019 §1)
    let bak = dir.join("min_v19.bak");
    std::fs::copy(&db, &bak).expect("kopírovať .bak");
    let bak_file = open_mmb_readonly(&bak, 64 * 1024 * 1024).expect(".bak sa MUSÍ prijať");
    assert_eq!(bak_file.probe.db_version, 19);
}

#[test]
fn citatka_prijme_bak_a_odmieta_emb_aj_s_plain_sqlite_obsahom() {
    let dir = tmp_dir("emb");
    let db = dir.join("zdroj.mmb");
    scaffold_db(&db, 19, Some("19"), &[1]);
    // `.emb` s DOSLOVNE plain SQLite obsahom — aj tak MUSÍ spadnúť:
    // F19.1 nešifruje a `.emb` nesmie prejsť ako plain SQLite (doc 1019 §1).
    let emb = dir.join("encrypted.emb");
    std::fs::copy(&db, &emb).expect("kopírovať .emb");

    let err = open_mmb_readonly(&emb, 64 * 1024 * 1024)
        .expect_err("plain SQLite v .emb NESMIE prejsť ako plain SQLite");
    assert!(
        matches!(err, MmbReaderError::EncryptedNotSupported { .. }),
        "čakám EncryptedNotSupported, prišlo: {err:?}"
    );
    assert!(
        err.to_string().contains("šifrovaný"),
        "hláška musí povedať, prečo: {err}"
    );
}

#[test]
fn citatka_odmieta_subbor_bez_sqlite_magic() {
    let dir = tmp_dir("magic");
    let bogus = dir.join("bogus.mmb");
    std::fs::write(&bogus, b"toto nie je SQLite vobec").expect("zapíš bogus");
    let err = open_mmb_readonly(&bogus, 64 * 1024 * 1024)
        .expect_err("bogus obsah sa nesmie otvoriť");
    assert!(
        matches!(err, MmbReaderError::NotPlainSqlite { .. }),
        "čakám NotPlainSqlite, prišlo: {err:?}"
    );
}

#[test]
fn citatka_odmieta_novsiu_verziu_menovitou_chybou() {
    let dir = tmp_dir("novsia");
    let db = dir.join("buducnost.mmb");
    // NIE je to MMEX-om vygenerované — scaffholding s verziou nad 19.
    scaffold_db(&db, MAX_SUPPORTED_DB_VERSION + 1, Some("20"), &[1]);

    let err = open_mmb_readonly(&db, 64 * 1024 * 1024)
        .expect_err("neznáma vyššia verzia sa MUSÍ odmietnuť menovito (doc 1019 §2)");
    // hláška doslovne z doc 1019 §2 — nie tichý pokus
    let msg = err.to_string();
    match err {
        MmbReaderError::NewerVersionUnsupported {
            version,
            max_supported,
            ..
        } => {
            assert_eq!(version, 20);
            assert_eq!(max_supported, MAX_SUPPORTED_DB_VERSION);
        }
        other => panic!("čakám NewerVersionUnsupported, prišlo: {other:?}"),
    }
    assert!(
        msg.contains("súbor je z novšieho MMEX, ktorý ešte nepodporujeme"),
        "hláška musí znieť ako doc 1019 §2: {msg}"
    );
}

#[test]
fn citatka_uplatni_limit_velkosti_z_konfiguracie_uzla() {
    let dir = tmp_dir("limit");
    let db = dir.join("velky.mmb");
    scaffold_db(&db, 19, Some("19"), &[1]);
    let size = read_bytes(&db).len() as u64;
    assert!(size > 1024, "scaffholding musí byť väčší ako testovací limit");

    // limit z TOML sekcie `[mmex]` (config.rs) — čítačka ho berie ako parameter
    let toml_path = dir.join("node.toml");
    std::fs::write(&toml_path, "[mmex]\nmax_file_bytes = 1024\n").expect("node.toml");
    let cfg = node::config::load_config_from(toml_path.to_str().unwrap())
        .expect("[mmex] sa MUSÍ parsovať");
    assert_eq!(cfg.mmex.max_file_bytes, 1024);

    let err = open_mmb_readonly(&db, cfg.mmex.max_file_bytes)
        .expect_err("limit musí platiť PRED otvorením");
    match err {
        MmbReaderError::FileTooLarge {
            size_bytes,
            limit_bytes,
            ..
        } => {
            assert_eq!(size_bytes, size, "hláška musí meniť skutočnú veľkosť");
            assert_eq!(limit_bytes, 1024, "hláška musí meniť limit uzla");
        }
        other => panic!("čakám FileTooLarge, prišlo: {other:?}"),
    }
}

#[test]
fn citatka_cita_id_ako_i64_nad_rozsah_i32() {
    let dir = tmp_dir("i64");
    let db = dir.join("suid.mmb");
    // 64-bit SUID od 1.9.0 (doc 1019 §2): ID nad rozsah i32 MUSÍ prejsť.
    let ids: Vec<i64> = vec![1, 8_589_934_592, i64::MAX - 1];
    scaffold_db(&db, 19, Some("19"), &ids);

    let file = open_mmb_readonly(&db, 64 * 1024 * 1024).expect("otvorí");
    let mut got = file.account_ids().expect("ACCOUNTID ako i64");
    got.sort_unstable();
    let mut want = ids.clone();
    want.sort_unstable();
    assert_eq!(got, want, "ID sa MUSIA čítať ako i64 (nikdy i32)");
}

#[test]
fn citatka_nikdy_nezapise_zdroju() {
    let dir = tmp_dir("readonly");
    let db = dir.join("zdroj.mmb");
    scaffold_db(&db, 19, Some("19"), &[7]);
    let before = read_bytes(&db);

    let file = open_mmb_readonly(&db, 64 * 1024 * 1024).expect("otvorí len-na-čítanie");
    // akákoľvek write operácia MUSÍ zlyhať (SQLITE_READONLY) — nie je to slušnosť
    let w1 = file
        .connection()
        .execute_batch("CREATE TABLE pokus_o_zapis (a INTEGER);");
    assert!(w1.is_err(), "zápis do zdroja MUSÍ zlyhať: {w1:?}");
    let w2 = file.connection().execute(
        "INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME) VALUES (99, 'pokus')",
        [],
    );
    assert!(w2.is_err(), "INSERT do zdroja MUSÍ zlyhať: {w2:?}");
    drop(file);

    // zdroj sa nezmenil a nevznikli žiadne vedľajšie súbory
    assert_eq!(read_bytes(&db), before, "bajty zdroja sa NESMÚ zmeniť");
    for suffix in ["-wal", "-shm", "-journal"] {
        let side = dir.join(format!("zdroj.mmb{suffix}"));
        assert!(!side.exists(), "čítačka nesmie vytvoriť {}", side.display());
    }
}

#[test]
fn nezhoda_verzii_dataversion_smerodajny_a_varovanie() {
    let dir = tmp_dir("nezhoda");
    let db = dir.join("nezhoda.mmb");
    // NIE je to MMEX-om vygenerované — nasmerované na nezhodu zdrojov.
    scaffold_db(&db, 19, Some("18"), &[1]);

    let file = open_mmb_readonly(&db, 64 * 1024 * 1024).expect("otvorí");
    let p = &file.probe;
    assert_eq!(p.user_version, 19, "obe hodnoty sa MUSIA hlásiť");
    assert_eq!(p.dataversion, Some(18), "obe hodnoty sa MUSIA hlásiť");
    assert_eq!(
        p.db_version, 18,
        "smerodajný je DATAVERSION (rozhodnutie WI 217, nedoverené fixtúrou)"
    );
    assert_eq!(p.version_source, VersionSource::InfoTable);
    assert!(p.best_effort, "18 < 19 → best-effort (doc 1019 §2)");
    assert!(
        p.warnings
            .iter()
            .any(|w| w.contains("user_version=19 != DATAVERSION=18")),
        "nezhoda MUSÍ byť varovanie, nie tichá precedencia: {:?}",
        p.warnings
    );
}

#[test]
fn dataversion_neciselna_varovanie_a_user_version_smerodajny() {
    let dir = tmp_dir("datatvar");
    let db = dir.join("tvar.mmb");
    // NIE je to MMEX-om vygenerované — DATAVERSION vo formáte, ktorý
    // doc 1019 §2 nenaznačuje („1.9.4“): čítačka nesmie hádať.
    scaffold_db(&db, 19, Some("1.9.4"), &[1]);

    let file = open_mmb_readonly(&db, 64 * 1024 * 1024).expect("otvorí");
    let p = &file.probe;
    assert_eq!(p.dataversion, None, "nečitateľná DATAVERSION → None");
    assert_eq!(p.db_version, 19);
    assert_eq!(p.version_source, VersionSource::UserVersion);
    assert!(
        p.warnings.iter().any(|w| w.contains("nie je celočíselne čitateľná")),
        "musí to hlásiť varovanie: {:?}",
        p.warnings
    );
}

#[test]
fn bez_verzie_z_oboch_zdrojov_version_unknown() {
    let dir = tmp_dir("bezverzie");
    let db = dir.join("bez.mmb");
    // user_version = 0 (nenastavená) a žiadny DATAVERSION riadok
    scaffold_db(&db, 0, None, &[1]);
    let err = open_mmb_readonly(&db, 64 * 1024 * 1024)
        .expect_err("bez verzie sa nesmie ticho skúšať import");
    assert!(
        matches!(err, MmbReaderError::VersionUnknown { .. }),
        "čakám VersionUnknown, prišlo: {err:?}"
    );
}

#[test]
fn poskodeny_subbor_zlyha_na_integrity_check() {
    let dir = tmp_dir("poskodeny");
    let db = dir.join("pokazený.mmb");
    scaffold_db(&db, 19, Some("19"), &[1]);

    // prepíš typový bajt strany 2 → SQLite to musí odhaliť pri integrity_check
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&db)
        .expect("otvorí čítanie+zápis (test korekcie)");
    let head = {
        let mut h = [0u8; 18];
        f.seek(SeekFrom::Start(0)).expect("seek 0");
        f.read_exact(&mut h).expect("prečítaj hlavičku");
        h
    };
    let page_size = u16::from_be_bytes([head[16], head[17]]) as u64;
    let page_size = if page_size == 1 { 65536 } else { page_size };
    f.seek(SeekFrom::Start(page_size)).expect("seek strana 2");
    f.write_all(&[0xFFu8]).expect("prepíš typ strany");
    f.flush().expect("flush");
    drop(f);

    let err = open_mmb_readonly(&db, 64 * 1024 * 1024)
        .expect_err("poškodený súbor MUSÍ zlyhať na integrity_check (doc 1019 §1)");
    assert!(
        matches!(err, MmbReaderError::IntegrityCheckFailed { .. }),
        "čakám IntegrityCheckFailed, prišlo: {err:?}"
    );
}
