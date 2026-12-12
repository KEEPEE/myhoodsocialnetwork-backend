//! MYHSN-124: návratový kód a stderr binárky pri neplatnej konfigurácii.
//!
//! Test spúšťa **skutočnú binárku** (`CARGO_BIN_EXE_myhsn-node`) s
//! `MYHSN_NODE_CONFIG` namiereným na poškodený súbor a overuje, že:
//! 1. proces skončí **nenulovým** kódom (78 = EX_CONFIG zo sysexits.h),
//! 2. chyba na stderr menuje **súbor** aj **presnú parse chybu**,
//! 3. uzol **nikdy** nespadne na východzie hodnoty — dôkaz: v CWD nevznikne
//!    východzí dátový adresár `./data` (keby config ticho spadol na
//!    `NodeConfig::default()`, uzol by ho otvoril a spustil server).
//!
//! CWD spawnu je dočasný adresár, takže aj keby niečo vytvoril, nepoškodí
//! repozitár. Test **neštartuje** uzol s platným configom — bind na
//! 0.0.0.0:8123 by v CI kolidoval.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Spustí binárku s daným configom v dočasnom CWD; vráti (exit code, stderr).
/// Sleduje aj **stdout**: ak by uzol regrese spustil server (fallback na
/// defaulty), watchdog ho zabije a test spadne s celým zachyteným výstupom.
fn spawn_node_with_config(fixture_dir: &Path, config_path: &Path) -> (Option<i32>, String, String) {
    let bin = env!("CARGO_BIN_EXE_myhsn-node");
    let mut child = Command::new(bin)
        .env("MYHSN_NODE_CONFIG", config_path)
        .env("RUST_LOG", "info")
        .current_dir(fixture_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spustit myhsn-node");

    // stderr/stdout čítame v vláknach, aby watchdog (`try_wait`) nemohol
    // blokovať na plnej pipe a naopak.
    let err_pipe = child.stderr.take().expect("stderr pipe");
    let out_pipe = child.stdout.take().expect("stdout pipe");
    let err_h = std::thread::spawn(move || {
        let mut buf = Vec::new();
        std::io::Read::read_to_end(&mut { err_pipe }, &mut buf).unwrap();
        String::from_utf8_lossy(&buf).into_owned()
    });
    let out_h = std::thread::spawn(move || {
        let mut buf = Vec::new();
        std::io::Read::read_to_end(&mut { out_pipe }, &mut buf).unwrap();
        String::from_utf8_lossy(&buf).into_owned()
    });

    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(st) = child.try_wait().expect("try_wait") {
            break st;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            let stderr = err_h.join().unwrap_or_default();
            let stdout = out_h.join().unwrap_or_default();
            panic!(
                "uzol neskoncil do 10s — pravdepodobne spadol na vychozie \
                 hodnoty a spustil server.\n--- stderr ---\n{stderr}\n--- stdout ---\n{stdout}"
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let stderr = err_h.join().expect("stderr thread");
    let stdout = out_h.join().expect("stdout thread");
    (status.code(), stderr, stdout)
}

/// Dočasný adresár: CWD spawnu + miesto pre config a dôkaz o `./data`.
fn scratch_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "myhsn124-spawn-{}-{}-{}",
        tag,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

/// Kritérium 3 (trvalá verzia): poškodený TOML → nenulový návratový kód,
/// správa menuje súbor aj chybu. Nulový kód je tu priamo zakázaný.
#[test]
fn broken_config_exits_nonzero_naming_file_and_parse_error() {
    let dir = scratch_dir("broken");
    let cfg = dir.join("node.toml");
    std::fs::write(&cfg, "listen = 8123\ndata_dir = \"/x\"\n").unwrap();

    let (code, stderr, stdout) = spawn_node_with_config(&dir, &cfg);

    assert_ne!(code, Some(0), "neplatny TOML NESMIE skoncit s nulovym kodom");
    assert_eq!(
        code,
        Some(78),
        "kod musi byt 78 (EX_CONFIG); stderr:\n{stderr}"
    );
    assert!(
        stderr.contains(cfg.to_str().unwrap()),
        "stderr musí menovať cestu k súboru:\n{stderr}"
    );
    assert!(
        stderr.contains("invalid type") && stderr.contains("8123"),
        "stderr musí menovať presnú parse chybu:\n{stderr}"
    );
    // žiadny server výstup — uzol neštartoval
    assert!(
        !stdout.contains("uzol spusteny"),
        "uzol nesmel spustiť server:\n{stdout}"
    );
    // dôkaz, že NIKDY nepoužil východzie hodnoty: default data_dir=./data
    // by pri starte vytvoril ./data/myhsn.db v CWD spawnu
    assert!(
        !dir.join("data").exists(),
        "v CWD nesmel vzniknúť východzí ./data adresár"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Ukončený stredník v stred súboru (syntaktická chyba, nie typová) —
/// rovnaké správanie: 78, súbor aj chyba menované.
#[test]
fn truncated_toml_exits_78_naming_file() {
    let dir = scratch_dir("truncated");
    let cfg = dir.join("node.toml");
    std::fs::write(&cfg, "listen = \"0.0.0.0:8123\"\ndata_dir = \n[media]\n").unwrap();

    let (code, stderr, _stdout) = spawn_node_with_config(&dir, &cfg);
    assert_eq!(code, Some(78), "stderr:\n{stderr}");
    assert!(
        stderr.contains(cfg.to_str().unwrap()) && stderr.contains("TOML parse error"),
        "stderr musí menovať súbor aj parse chybu:\n{stderr}"
    );
    assert!(!dir.join("data").exists(), "nesmel vzniknúť východzí ./data");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Kritérium 5 cez skutočnú binárku: preklep `listenn` → 78, chyba menuje
/// neznámy kľúč (nie „ignoruje sa“).
#[test]
fn unknown_key_exits_78_naming_the_key() {
    let dir = scratch_dir("unknown-key");
    let cfg = dir.join("node.toml");
    std::fs::write(&cfg, "listenn = \"0.0.0.0:8123\"\ndata_dir = \"./d\"\n").unwrap();

    let (code, stderr, _stdout) = spawn_node_with_config(&dir, &cfg);
    assert_eq!(code, Some(78), "stderr:\n{stderr}");
    assert!(
        stderr.contains("listenn"),
        "stderr musí menovať neznámy kľúč `listenn`:\n{stderr}"
    );
    assert!(!dir.join("data").exists(), "nesmel vzniknúť východzí ./data");
    let _ = std::fs::remove_dir_all(&dir);
}

/// MYHSN-128 (pripomienka M1, handoff 383): sekcia `[channels]` bola jediná
/// tolerentná časť konfigurácie. Preklep v jej kľúči sa **nesmie** ticho
/// prehliadnuť — inak nastúpia východzie limity 50/10/20 namiesto zamýšľaných
/// a operátor si myslí, že uzol je chránený prísnejším stropom, a nebol by.
///
/// Test je zámerne cez binárku a zámerne na kľúči, ktorý je **blízko**
/// skutočného (`per_acount` místo `per_account`): presne taký preklep sa v
/// TOML súbore hľadá ťažko, lebo súbor vyzerá správne.
#[test]
fn typo_inside_channels_section_exits_78() {
    let dir = scratch_dir("channels-typo");
    let cfg = dir.join("node.toml");
    std::fs::write(
        &cfg,
        "[channels]\nmax_group_channels_per_account = 3\ncreate_per_minute_acount = 1\n",
    )
    .unwrap();

    let (code, stderr, _stdout) = spawn_node_with_config(&dir, &cfg);
    assert_eq!(code, Some(78), "stderr:\n{stderr}");
    assert!(
        stderr.contains("create_per_minute_acount"),
        "stderr musí menovať neznámy kľúč `create_per_minute_acount`:\n{stderr}"
    );
    assert!(!dir.join("data").exists(), "nesmel vzniknúť východzí ./data");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// WI-84 nález 1: nečítateľný, no existujúci konfig sa nesmie tváriť
// „nenájdený“ — tolerantná je LEN ErrorKind::NotFound, ostatné chyby
// čítania (EISDIR, ENOTDIR, EACCES, EIO…) musia skončiť 78 s reálnou
// chybovou reťazcou.
// ---------------------------------------------------------------------------

/// EISDIR: `MYHSN_NODE_CONFIG` ukazuje na **adresár**. `read_to_string`
/// zlyhá na `Is a directory (os error 21)` — nie NotFound. Na baze
/// (267b29b) táto chyba prešla vetvou „súbor konfigurácie nenájdený“
/// a uzol naskočil na defaultoch (`listen 0.0.0.0:8123`, `./data`).
/// Tu musí padnúť 78, stderr musí menovať súbor aj SKUTOČNÚ chybu a
/// log nesmie klamať slovom „nenájdený“.
#[test]
fn config_path_is_directory_exits_78_naming_real_error() {
    let dir = scratch_dir("eisdir");
    let cfg_dir = dir.join("config-adresar");
    std::fs::create_dir(&cfg_dir).unwrap();

    let (code, stderr, stdout) = spawn_node_with_config(&dir, &cfg_dir);

    assert_eq!(
        code,
        Some(78),
        "EISDIR musí byť 78 (EX_CONFIG), nie fallback na defaulty; stderr:\n{stderr}"
    );
    assert!(
        stderr.contains(cfg_dir.to_str().unwrap()),
        "stderr musí menovať cestu (adresár): {stderr}"
    );
    assert!(
        stderr.contains("Is a directory (os error 21)"),
        "stderr musí menovať skutočnú chybu (EISDIR), nie ju maskovať: {stderr}"
    );
    // klamná správa zakázaná: tracing ide na stdout, pri EISDIR tam
    // nesmie padnúť slovo „nenájdený“
    assert!(
        !stdout.contains("nenájdený"),
        "log nesmie tvrdiť „nenájdený“, keď súbor (adresár) existuje:\n{stdout}"
    );
    assert!(!dir.join("data").exists(), "nesmel vzniknúť východzí ./data");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Nedostupný, no existujúci konfig → 78. Pôvodné DoD chcelo EACCES
/// (`chmod 000`), ale testový proces beží ako **root** (uid 0,
/// CAP_DAC_OVERRIDE) — root číta aj súbor s `chmod 000`, takže EACCES
/// sa tu nedá vyvolať a `chmod 000` by nebol dôkaz (otvorene reportované
/// na karte WI-84). Nahrádzame ho chybovým kindom, ktorý reálne
/// vzniká aj pod rootom: **ENOTDIR** — cesta `subor.toml/inner.toml`,
/// kde `subor.toml` je bežný súbor. Obe vetvy (EACCES aj ENOTDIR) idú
/// v kóde rovnakou cestou: `kind() != NotFound` → prísna vetva.
#[test]
fn config_path_through_regular_file_exits_78_naming_real_error() {
    let dir = scratch_dir("enotdir");
    let regular = dir.join("subor.toml");
    std::fs::write(&regular, "listen = \"127.0.0.1:0\"\n").unwrap();
    // cesta cez bežný súbor → ENOTDIR (súbor existuje, len sa nedá čítať)
    let cfg = regular.join("inner.toml");

    let (code, stderr, stdout) = spawn_node_with_config(&dir, &cfg);

    assert_eq!(
        code,
        Some(78),
        "ENOTDIR musí byť 78 (EX_CONFIG), nie fallback; stderr:\n{stderr}"
    );
    assert!(
        stderr.contains(cfg.to_str().unwrap()),
        "stderr musí menovať celú cestu: {stderr}"
    );
    assert!(
        stderr.contains("Not a directory (os error 20)"),
        "stderr musí menovať skutočnú chybu (ENOTDIR): {stderr}"
    );
    assert!(
        !stdout.contains("nenájdený"),
        "log nesmie tvrdiť „nenájdený“ pri existujúcej ceste:\n{stdout}"
    );
    assert!(!dir.join("data").exists(), "nesmel vzniknúť východzí ./data");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// WI-84 nález 2: `deny_unknown_fields` aj vo vnútri sekcií — preklep
// kľúča v `[media]`/`[calls]`/`[http]`/`[auth]` musí byť 78 a chyba
// musí menovať kľúč. Na baze sa preklep vnútri sekcie ticho ignoroval
// (`[auth]` bolo prísne už od F14a — jeho test je regresná poistka).
// ---------------------------------------------------------------------------

/// Commona asercia pre všetky štyri sekcie: preklep vnútri sekcie → 78,
/// stderr menuje kľúč, žiadny ./data, žiadny server.
fn assert_section_typo_exits_78(tag: &str, toml_content: &str, typo_key: &str) {
    let dir = scratch_dir(tag);
    let cfg = dir.join("node.toml");
    std::fs::write(&cfg, toml_content).unwrap();

    let (code, stderr, stdout) = spawn_node_with_config(&dir, &cfg);
    assert_eq!(
        code,
        Some(78),
        "preklep `{typo_key}` vnútri sekcie musí byť 78, nie tiché ignorovanie; stderr:\n{stderr}\nstdout:\n{stdout}"
    );
    assert!(
        stderr.contains(typo_key),
        "stderr musí menovať preklepnutý kľúč `{typo_key}`:\n{stderr}"
    );
    assert!(
        stderr.contains(cfg.to_str().unwrap()),
        "stderr musí menovať aj súbor:\n{stderr}"
    );
    assert!(!dir.join("data").exists(), "nesmel vzniknúť východzí ./data");
    assert!(
        !stdout.contains("uzol spusteny"),
        "uzol nesmel spustiť server:\n{stdout}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn typo_inside_media_section_exits_78_naming_key() {
    assert_section_typo_exits_78("typo-media", "[media]\nmax_upload_bytez = 123\n", "max_upload_bytez");
}

#[test]
fn typo_inside_calls_section_exits_78_naming_key() {
    assert_section_typo_exits_78("typo-calls", "[calls]\nmode = \"off\"\napi_keyy = \"x\"\n", "api_keyy");
}

#[test]
fn typo_inside_http_section_exits_78_naming_key() {
    assert_section_typo_exits_78("typo-http", "[http]\nallowed_originz = [\"http://x.example\"]\n", "allowed_originz");
}

/// `[auth]` bolo prísne už na baze (MYHSN-56) — tento test je regresná
/// poistka, že WI-84 to nepokazilo.
#[test]
fn typo_inside_auth_section_exits_78_naming_key() {
    assert_section_typo_exits_78("typo-auth", "[auth]\nbootstrap_adminn = \"admin\"\n", "bootstrap_adminn");
}
