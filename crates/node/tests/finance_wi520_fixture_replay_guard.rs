//! **WI 520 — replay stráž clean-room syntetických fixtúr WI 374.**
//!
//! Manifest aj README fixtúr tvrdia, že `inputs/gen_wi374_fixtures.py` je
//! deterministický a replay napíše súbory zhodné s commitnutými
//! (`legacy_splits_v1.5.mmb`, `parentid_subcateg_v1.6.mmb`), „overené
//! sha256“. Pred WI 520 to bola len proza: stráž
//! `manifest_declares_synthetic_fixtures_as_not_mmex` (mmex_fixtures.rs)
//! kontrolovala EXISTENCIU generátora na diskoch, nie replay. Tento súbor
//! sľub mení na bránu (rozhodnutie riaditeľa #6187, variant (b) — Rust
//! `#[test]` v testovej bráne, `.gitlab-ci.yml` sa nemení, D-81):
//!
//! 1. `wi520_pinned_committed_fixture_sha256` — commitnuté bajty oboch
//!    syntetických fixtúr sú pinované menovitými sha256. Zmena súboru
//!    (aj generátora + regenerácia naraz) vyžaduje vedomú aktualizáciu
//!    konštánt.
//! 2. `wi520_replay_gen_wi374_fixtures_matches_committed` — spustí
//!    generátor do DOČASNÉHO adresára (reponesahuj: generátor píše vedľa
//!    seba, preto kopírujeme seba + svoje dva vstupy, nie spúšťame ho na
//!    mieste) a porovná sha256 replayu s commitnutými súbormi. Pri nezhode
//!    padá s menom súboru a očakávaným vs. skutočným hashom. Po replayi
//!    overí, že commitnuté súbory zostali nezmenené.
//!
//! Chýbajúci `python3` alebo generátor je **zlyhanie testu, nie skip**
//! (podmienka rozhodnutia #6187): žiadne `#[ignore]`, žiadny feature gate
//! (súbor beží aj v zostave `--no-default-features`, brána `test-light`).
//!
//! Jediná tolerovaná nezhoda replayu: 4-bajtové pole `SQLITE_VERSION_NUMBER`
//! v hlavičke SQLite (offset 96..100, wiki doc 1019 §2 / sqlite.org
//! fileformat2). Toto pole zapisuje knižnica, ktorá súbor naposledy
//! písala — nie generátor. Zmerané: commitnuté fixtúry niesli pečiatku
//! 3.45.1 (Ubuntu 24.04), replay v obraze CI (Debian trixie, sqlite
//! 3.46.1) sa líši PRÁVE v týchto bajtoch (zvyšok súboru byte-identický).
//! Stráž preto replay porovnáva po celom súbore; líšiť sa smú iba bajty
//! v tomto poli. Pečiatka commitnutých súborov je viazaná nepriamo cez
//! pinované sha256 v teste 1.
//!
//! Čistota D-104: tento súbor menej menuje žiadny identifikátor schémy MMEX
//! (stráž `clean-room` v CI); fixtúry sú dáta, generátor je náš.

use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Relatívna cesta generátora vnútri adresára fixtúr (rovnaký reťazec pinuje
/// stráž `manifest_declares_synthetic_fixtures_as_not_mmex`).
const GENERATOR_REL: &str = "inputs/gen_wi374_fixtures.py";

/// Výstupy generátora — dve clean-room syntetické fixtúry WI 374.
const SYNTHETIC_OUTPUTS: [&str; 2] = ["legacy_splits_v1.5.mmb", "parentid_subcateg_v1.6.mmb"];

/// Vstupy, z ktorých generátor číta DDL a `PRAGMA` hodnoty (fixtúry §7).
/// Replay beží v kópii, preto sa kopírujú do dočasného adresára.
const GENERATOR_INPUTS: [&str; 2] = ["legacy_v1.5.mmb", "legacy_v1.6.mmb"];

/// Menovité sha256 commitnutých bajtov oboch syntetických fixtúr. Pinuje
/// presne to, čo manifest sľubuje („overené sha256“). Ak sa fixtúra
/// vedome regeneruje (iná verzia SQLite, zmena generátora), konštanty sa
/// MUSIA aktualizovať spolu s ňou — to je tripwire, nie chyba stráže.
const PINNED_COMMITTED_SHA256: [(&str, &str); 2] = [
    (
        "legacy_splits_v1.5.mmb",
        "b877d63dc577bc580a359a2b5dcc09708502fd919b427c159ca50888c3d0ab74",
    ),
    (
        "parentid_subcateg_v1.6.mmb",
        "892b5a1d09d639a152dee54002f0cc1285c341fe1884348112bdeaf991050a4e",
    ),
];

/// Offset poľa `SQLITE_VERSION_NUMBER` v 100-bajtovej hlavičke plain
/// SQLite databázy (big-endian u32). Jediné pole, v ktorom smie líšiť
/// replay od commitnutého súboru, lebo ho zapisuje verzia knižnice
/// prostredia, nie generátor.
const SQLITE_VERSION_STAMP: std::ops::Range<usize> = 96..100;

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mmex")
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Big-endian u32 z hlavičky — len pre čitateľné hlásenie nezhody pečiatky.
fn header_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice: &[u8] = bytes.get(offset..offset + 4)?;
    Some(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn sqlite_version_text(raw: u32) -> String {
    format!(
        "{}.{}.{}",
        raw / 1_000_000,
        (raw / 1_000) % 1_000,
        raw % 1_000
    )
}

#[test]
fn wi520_pinned_committed_fixture_sha256() {
    let dir = fixtures_dir();
    for (name, pinned) in PINNED_COMMITTED_SHA256 {
        let path = dir.join(name);
        let bytes = fs::read(&path)
            .unwrap_or_else(|e| panic!("neviem čítať commitnutú fixtúru {name}: {e}"));
        let actual = sha256_hex(&bytes);
        assert_eq!(
            actual, pinned,
            "{name}: commitnuté bajty nezodpovedajú pinovanému sha256\n  \
             očakávaný (pinovaný): {pinned}\n  \
             skutočný (disk):     {actual}\n  \
             Ak je zmena zámerná (regenerácia), aktualizuj konštanty v \
             WI 520 strážovi SÚČASNE s generátorom a manifestom."
        );
    }
}

#[test]
fn wi520_replay_gen_wi374_fixtures_matches_committed() {
    let dir = fixtures_dir();
    let scratch = match scratch_dir() {
        Ok(s) => s,
        Err(e) => panic!("WI 520: neviem vytvoriť dočasné adresáre replayu: {e}"),
    };
    let outcome = replay_and_compare(&dir, &scratch);
    let cleanup = fs::remove_dir_all(&scratch);
    if let Err(msg) = outcome {
        panic!("WI 520 replay stráž zlyhal:\n{msg}");
    }
    if let Err(e) = cleanup {
        eprintln!("WI 520: nepodarilo sa zmazať dočasný adresáre {scratch:?}: {e}");
    }
}

/// Skopíruje generátor a jeho dva vstupy do `scratch`, spustí replay a
/// porovná výstupy s commitnutými súbormi. Vracia Err s plným textom
/// zlyhania (meno súboru + očakávaný vs. skutočný hash), nikdy nepanikáre
/// — voliteľné upratanie patrí volateľovi.
fn replay_and_compare(dir: &Path, scratch: &Path) -> Result<(), String> {
    let generator = dir.join(GENERATOR_REL);
    if !generator.is_file() {
        return Err(format!(
            "chýba generátor {} — replay nemožno spustiť. WI 520 (rozhodnutie \
             #6187) vyžaduje ZLYHANIE, nie skip.",
            generator.display()
        ));
    }
    fs::create_dir_all(scratch.join("inputs"))
        .map_err(|e| format!("neviem pripraviť dočasný adresáre: {e}"))?;
    fs::copy(&generator, scratch.join(GENERATOR_REL))
        .map_err(|e| format!("neviem skopírovať generátor: {e}"))?;
    for input in GENERATOR_INPUTS {
        fs::copy(dir.join(input), scratch.join(input))
            .map_err(|e| format!("neviem skopírovať vstup generátora {input}: {e}"))?;
    }

    // Bajty commitnutých výstupov PRED replayom — po replayi musia byť
    // nezmenené (generátor píše vedľa seba; replay beží v kópii práve preto).
    let mut committed_before = Vec::with_capacity(SYNTHETIC_OUTPUTS.len());
    for name in SYNTHETIC_OUTPUTS {
        let bytes = fs::read(dir.join(name))
            .map_err(|e| format!("neviem čítať commitnutú fixtúru {name}: {e}"))?;
        committed_before.push((name, bytes));
    }

    // `python3` MUSÍ existovať: chyba spustenia je zlyhanie stráže
    // (podmienka rozhodnutia #6187), nie dôvod na skip.
    let output = Command::new("python3")
        .arg(scratch.join(GENERATOR_REL))
        .output()
        .map_err(|e| {
            format!(
                "neviem spustiť python3 ({}): {e} — WI 520 (rozhodnutie #6187) \
                 vyžaduje ZLYHANIE, nie skip.",
                scratch.join(GENERATOR_REL).display()
            )
        })?;
    if !output.status.success() {
        return Err(format!(
            "generátor skončil neúspešne (status {:?})\n--- stdout ---\n{}\n--- stderr ---\n{}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        ));
    }

    for name in SYNTHETIC_OUTPUTS {
        let replay_path = scratch.join(name);
        let replay = fs::read(&replay_path).map_err(|e| {
            format!(
                "generátor nevytvoril {name} v dočasnom adresári {}: {e}",
                scratch.display()
            )
        })?;
        let committed = fs::read(dir.join(name))
            .map_err(|e| format!("neviem čítať commitnutú fixtúru {name}: {e}"))?;
        compare_replay(name, &replay, &committed)?;
    }

    for (name, before) in &committed_before {
        let now = fs::read(dir.join(name))
            .map_err(|e| format!("neviem znovu čítať commitnutú fixtúru {name}: {e}"))?;
        if sha256_hex(&now) != sha256_hex(before) {
            return Err(format!(
                "replay zmenil commitnutú fixtúru {name} — generátor nesmie písať \
                 do repozitára (replay beží v kópii práve preto)"
            ));
        }
    }
    Ok(())
}

/// Porovná replay s commitnutým súborom. Zhoda celého súboru je ideál;
/// tolerovaná je JEDINÁ nezhoda v poli `SQLITE_VERSION_NUMBER` (offset
/// 96..100) — pečiatka verzie knižnice, ktorá súbor písala.
fn compare_replay(name: &str, replay: &[u8], committed: &[u8]) -> Result<(), String> {
    let replay_sha = sha256_hex(replay);
    let committed_sha = sha256_hex(committed);
    if replay_sha == committed_sha {
        return Ok(());
    }
    if replay.len() == committed.len() {
        let outside_stamp: Vec<usize> = replay
            .iter()
            .zip(committed.iter())
            .enumerate()
            .filter(|(i, (a, b))| a != b && !SQLITE_VERSION_STAMP.contains(i))
            .map(|(i, _)| i)
            .collect();
        if outside_stamp.is_empty() {
            // Jediná nezhoda je pečiatka verzie — hlásime ju, nech je vidieť,
            // AKÚ verziu replay skutočne použil (na stderr: libtest vypíše
            // zachytený výpis pri zlyhaní binárky, inak je to len stopa).
            let replay_stamp = header_u32(replay, SQLITE_VERSION_STAMP.start);
            let committed_stamp = header_u32(committed, SQLITE_VERSION_STAMP.start);
            eprintln!(
                "WI 520: {name}: replay byte-identický OKREM pečiatky verzie SQLite \
                 (offset 96..100): commitnutý súbor napísala \
                 {}, replay {}.",
                committed_stamp.map(sqlite_version_text).unwrap_or_default(),
                replay_stamp.map(sqlite_version_text).unwrap_or_default(),
            );
            return Ok(());
        }
        return Err(format!(
            "{name}: replay nezodpovedá commitnutému súboru\n  \
             očakávaný sha256 (commitnutý súbor): {committed_sha}\n  \
             skutočný sha256 (replay):           {replay_sha}\n  \
             líšia sa bajty MIMO pečiatky verzie (96..100), prvých {n}: {offsets:?}",
            n = outside_stamp.len().min(16),
            offsets = &outside_stamp[..outside_stamp.len().min(16)],
        ));
    }
    Err(format!(
        "{name}: replay má inú dĺžku než commitnutý súbor\n  \
         očakávaný sha256 (commitnutý, {} B): {committed_sha}\n  \
         skutočný sha256 (replay,   {} B): {replay_sha}",
        committed.len(),
        replay.len(),
    ))
}

/// Unikátne dočasné adresáre pre replay (PID + nanosekundy), aby bežiace
/// testy navzájom nekolidovali.
fn scratch_dir() -> Result<PathBuf, std::io::Error> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(std::io::Error::other)?
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("wi520-replay-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}
