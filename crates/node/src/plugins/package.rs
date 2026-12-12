//! **WI 555 (F21-B, doc 1267 §3):** balík doplnku `.myhp` — ZIP s
//! `plugin.toml` + `bin/<platform>/<exe>` + LICENSE + README — a jeho
//! validácia pri inštalácii.
//!
//! # Pravidlá inštalácie (doc 1267 §3;Every code is a loud D-64 code)
//!
//! - `id` je unikátne (PRIMARY KEY registra; re-inštalácia prepíše manifest),
//! - `protocol` musí byť podporovaný (`1`), inak `plugin_protocol_mismatch`,
//! - `sha256` sa overí pre binárku **aktuálnej platformy**, inak
//!   `plugin_checksum_mismatch`,
//! - pri copyleft licencii (GPL/AGPL/LGPL) je `source_url` povinná,
//! - `network = true` sa vo v1 odmietne — `plugin_permission_denied`,
//! - chýbajúci záznam binárky pre aktuálnu platformu →
//!   `plugin_platform_unsupported`,
//! - zlé/neplatné `plugin.toml`, chýbajúce povinné súbory balíka, šupinatá
//!   cesta (`..`, abs. cesta) → `plugin_manifest_invalid`.
//!
//! # Čo balík NIE JE
//!
//! Hostiteľ o doplnku nevie nič okrem manifestu a protokolu — **žiadne
//! znalosti o konkrétnom formáte** (D-104: MMEX je budúci doplnok vo
//! vlastnom repozitári, WI 558). `from`/`to` v `provides` sú reťazce z
//! verejnej zásobníky `ImportFormat::label()` (`mmb`, `csv`, `ofx`, `qif`,
//! `xml`, `encrypted-mmex`) — uzol ich porovnáva s výsledkom `detect_format`,
//! nikde ich neinterpretuje.
//!
//! # Sandbox inštalácie (v1)
//!
//! Cesty ZIP entry aj `[binaries].path` sa validujú (`bin/…`, bez `..`,
//! bez absolútnej cesty) — inak by inštalácia mohla zapísať mimo
//! `data_dir/plugins/<id>/<version>/`. Proti zip bombám stojí aspoň strop
//! tela balíka (64 MiB, `super::PLUGIN_PACKAGE_LIMIT_BYTES`). Tvrdý sandbox
//! (Landlock/AppContainer, podpisy balíkov) je karta **F21-B2**.

use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::{Component, Path};

use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::api::ApiError;

/// Podporované verzie protokolu doplnkov (doc 1267 §4 — verzia 1).
pub const SUPPORTED_PROTOCOLS: &[i64] = &[1];

/// Kánonická platformová zásobníka `[binaries]` kľúčov (doc 1267 §3).
pub const PLATFORM_KEYS: &[&str] = &[
    "linux-x86_64",
    "linux-aarch64",
    "windows-x86_64",
    "macos-aarch64",
];

/// Aktuálna platforma tohto uzla v zásobníke manifestu.
pub fn current_platform() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "linux-x86_64",
        ("linux", "aarch64") => "linux-aarch64",
        ("windows", "x86_64") => "windows-x86_64",
        ("macos", "aarch64") => "macos-aarch64",
        _ => "unknown",
    }
}

/// `[[provides]]` záznam manifestu (doc 1267 §3).
#[derive(Debug, Clone, Deserialize, PartialEq, Serialize)]
pub struct Provides {
    pub kind: String,
    pub from: String,
    pub to: String,
    /// `password` — FE si vypýta heslo; iné hodnoty v1 nepodporované.
    #[serde(default)]
    pub needs_secret: Option<String>,
}

/// `[permissions]` manifestu. V1: `network` je vždy `false` (inštalácia
/// `true` odmietne); limity behu má hostiteľ (`super::host`).
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Permissions {
    pub network: bool,
    #[serde(default = "default_max_runtime_s")]
    pub max_runtime_s: u64,
    #[serde(default = "default_max_memory_mb")]
    pub max_memory_mb: u64,
    #[serde(default = "default_max_output_mb")]
    pub max_output_mb: u64,
}

fn default_max_runtime_s() -> u64 {
    120
}
fn default_max_memory_mb() -> u64 {
    // 2 GiB — nie 512 MiB: na hostiteľoch s prekladovou vrstvou binárok
    // (Rosetta/QEMU-typeslim) RLIMIT_AS 512 MiB občas zabije už bežiaci
    // translate runtime (`rosetta error: mmap_anonymous_rw mmap failed`,
    // SIGTRAP) — overené na WI 555 testoch. Manifest si môže určiť nižšiu
    // hodnotu, ale default musí prežiť aj translovanú binárku.
    2048
}
fn default_max_output_mb() -> u64 {
    64
}

/// `[binaries."<platform>"]` záznam manifestu.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct BinaryEntry {
    pub path: String,
    pub sha256: String,
}

/// `plugin.toml` — manifest doplnku.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: String,
    pub license: String,
    /// Povinná pri copyleft licencii (stráž hliadkuje [`validate_manifest`]).
    #[serde(default)]
    pub source_url: Option<String>,
    pub protocol: i64,
    pub provides: Vec<Provides>,
    #[serde(default)]
    pub permissions: Permissions,
    #[serde(default)]
    pub binaries: BTreeMap<String, BinaryEntry>,
}

impl Default for Permissions {
    fn default() -> Self {
        Self {
            network: false,
            max_runtime_s: default_max_runtime_s(),
            max_memory_mb: default_max_memory_mb(),
            max_output_mb: default_max_output_mb(),
        }
    }
}

/// Menovitá chyba s kódom D-64 — balíkové chyby majú spoločný status 400
/// (klient poslal zlý balík; nie je to chyba uzla).
fn bad_package(code: &'static str, detail: impl Into<String>) -> ApiError {
    ApiError::coded(StatusCode::BAD_REQUEST, detail, code)
}

/// Copyleft licencia vyžaduje `source_url` (doc 1267 §3). Rozpoznanie je
/// hrubé a konzervatívne: SPDX id začínajúce GPL/AGPL/LGPL (case
/// insensitive). MPL je slabá copyleft — v1 ju nevyžaduje (nie je to
/// GPL-rodina); zoznam rodín je jedna funkcia, nie roztrúsené `contains`.
fn license_is_copyleft(license: &str) -> bool {
    let l = license.trim().to_ascii_uppercase();
    l.starts_with("GPL") || l.starts_with("AGPL") || l.starts_with("LGPL")
}

/// Platný `id`/`version` pre uloženie do cesty `data_dir/plugins/<id>/<version>/`:
/// žiadne separátory, žiadne `..`. Bodky a pomlčky sú povolené.
fn is_safe_path_component(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
        && !s.contains("..")
}

/// Cesta ZIP entry musí byť relatívna, bez `..` a bezCurrentDir komponentov.
fn safe_relative_path(entry: &str) -> Option<&Path> {
    let p = Path::new(entry);
    if p.is_absolute() {
        return None;
    }
    let mut has_component = false;
    for c in p.components() {
        match c {
            Component::Normal(_) => has_component = true,
            Component::ParentDir | Component::RootDir | Component::Prefix(_) | Component::CurDir => {
                return None;
            }
        }
    }
    has_component.then_some(p)
}

/// Validácia manifestu proti pravidlám inštalácie (doc 1267 §3).
pub fn validate_manifest(m: &PluginManifest) -> Result<(), ApiError> {
    if !SUPPORTED_PROTOCOLS.contains(&m.protocol) {
        return Err(bad_package(
            "plugin_protocol_mismatch",
            format!(
                "doplnok `{}` deklaruje protokol {}, uzol podporuje {:?} (doc 1267 §4)",
                m.id, m.protocol, SUPPORTED_PROTOCOLS
            ),
        ));
    }
    if !is_safe_path_component(&m.id) || !is_safe_path_component(&m.version) {
        return Err(bad_package(
            "plugin_manifest_invalid",
            "`id` aj `version` musia byť bezpečné cesta komponenty ([A-Za-z0-9._-], bez `..`)",
        ));
    }
    if m.provides.is_empty() {
        return Err(bad_package(
            "plugin_manifest_invalid",
            "manifest musí mať aspoň jeden `[[provides]]` záznam",
        ));
    }
    for p in &m.provides {
        // V1 pozná len converter (doc 1267 §2); importer/exporter/bank-sync
        // sú budúce karty — ich kind tu musí padnúť hlasno.
        if p.kind != "converter" {
            return Err(bad_package(
                "plugin_manifest_invalid",
                format!(
                    "v1 podporuje len `kind = \"converter\"`, doplnok `{}` deklaruje `{}`",
                    m.id, p.kind
                ),
            ));
        }
        if p.from.trim().is_empty() || p.to.trim().is_empty() {
            return Err(bad_package(
                "plugin_manifest_invalid",
                "`provides.from`/`provides.to` nesmú byť prázdne",
            ));
        }
        if let Some(secret) = &p.needs_secret {
            if secret != "password" {
                return Err(bad_package(
                    "plugin_manifest_invalid",
                    format!("`needs_secret = \"{secret}\"` — v1 pozná len `password`"),
                ));
            }
        }
    }
    if m.permissions.network {
        // Doc 1267 §3: „network = true sa vo v1 odmietne." Sieťová izolácia
        // je F21-B2; dovtedy slovo `network` v manifeste = odmietnutie.
        return Err(bad_package(
            "plugin_permission_denied",
            "doplnok si vyžaduje sieť (`network = true`) — inštalácia doplnkov so sieťou nie je v v1 povolená",
        ));
    }
    // Limity behu musia byť kladné — 0 by znamenal „pamäť/čas/výstup zakázané"
    // a beh by zlyhával nezmyselne (RLIMIT_AS=0 zabíja malloc okamžite).
    if m.permissions.max_runtime_s == 0
        || m.permissions.max_memory_mb == 0
        || m.permissions.max_output_mb == 0
    {
        return Err(bad_package(
            "plugin_manifest_invalid",
            "`permissions.max_runtime_s` / `max_memory_mb` / `max_output_mb` musia byť kladné",
        ));
    }
    if license_is_copyleft(&m.license)
        && m
            .source_url
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .is_empty()
    {
        return Err(bad_package(
            "plugin_manifest_invalid",
            format!(
                "copyleft licencia `{}` vyžaduje `source_url` (doc 1267 §3)",
                m.license
            ),
        ));
    }
    if m.binaries.is_empty() {
        return Err(bad_package(
            "plugin_manifest_invalid",
            "manifest neobsahuje žiadny `[binaries]` záznam",
        ));
    }
    for (platform, entry) in &m.binaries {
        if !PLATFORM_KEYS.contains(&platform.as_str()) {
            return Err(bad_package(
                "plugin_manifest_invalid",
                format!(
                    "neznáma platforma `{platform}` v `[binaries]` (powolené: {:?})",
                    PLATFORM_KEYS
                ),
            ));
        }
        match safe_relative_path(&entry.path) {
            Some(p) if p.starts_with("bin") => {}
            _ => {
                return Err(bad_package(
                    "plugin_manifest_invalid",
                    format!(
                        "`[binaries.{platform}].path` musí byť relatívna cesta pod `bin/` (dostali sme `{}`)",
                        entry.path
                    ),
                ));
            }
        }
        if entry.sha256.len() != 64 || !entry.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(bad_package(
                "plugin_manifest_invalid",
                format!("[binaries.{platform}].sha256 nie je 64-miestny hex reťazec"),
            ));
        }
    }
    Ok(())
}

fn read_zip_entry(
    archive: &mut zip::ZipArchive<std::io::Cursor<&[u8]>>,
    path: &str,
) -> Option<Vec<u8>> {
    let mut file = archive.by_name(path).ok()?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).ok()?;
    Some(buf)
}

/// Overenie sha256 binárky aktuálnej platformy (doc 1267 §3: „sha256 sa
/// overí pre binárku aktuálnej platformy"). Vracia bajty binárky.
fn verify_platform_binary(
    archive: &mut zip::ZipArchive<std::io::Cursor<&[u8]>>,
    m: &PluginManifest,
) -> Result<(), ApiError> {
    let platform = current_platform();
    let entry = m.binaries.get(platform).ok_or_else(|| {
        bad_package(
            "plugin_platform_unsupported",
            format!(
                "balík `{}` neobsahuje binárku pre túto platformu (`{platform}`);available: {:?}",
                m.id,
                m.binaries.keys().collect::<Vec<_>>()
            ),
        )
    })?;
    let bytes = read_zip_entry(archive, &entry.path).ok_or_else(|| {
        bad_package(
            "plugin_manifest_invalid",
            format!(
                "manifest udáva `[binaries.{platform}].path = {}`, ale súbor v balíku chýba",
                entry.path
            ),
        )
    })?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    let sum = hasher.finalize();
    let actual: String = sum.iter().map(|b| format!("{b:02x}")).collect();
    if !actual.eq_ignore_ascii_case(&entry.sha256) {
        return Err(bad_package(
            "plugin_checksum_mismatch",
            format!(
                "sha256 binárky `{}` pre `{platform}` nesedí: manifest {}, skutočnosť {}",
                entry.path, entry.sha256, actual
            ),
        ));
    }
    Ok(())
}

fn find_case_insensitive<'a>(
    mut names: impl Iterator<Item = &'a String>,
    wanted: &str,
) -> Option<String> {
    names.find(|n| n.eq_ignore_ascii_case(wanted)).cloned()
}

/// Validácia balíka `.myhp` **bez rozbalenia**: ZIP → `plugin.toml` →
/// pravidlá inštalácie (doc 1267 §3) → sha256 binárky aktuálnej platformy.
/// Volá sa skôr, než sa pozná cieľové uložisko (registr potrebuje
/// `id`/`version` z manifestu skôr, než vieme, kam balík rozbalit).
pub fn parse_package(package: &[u8]) -> Result<PluginManifest, ApiError> {
    let cursor = std::io::Cursor::new(package);
    let mut archive = zip::ZipArchive::new(cursor).map_err(|e| {
        bad_package(
            "plugin_manifest_invalid",
            format!(
                "balík `.myhp` nie je platný ZIP: {}",
                crate::plugins::clip(&e.to_string(), 200)
            ),
        )
    })?;

    // (1) plugin.toml — povinný, platný TOML, platný manifest.
    let names: Vec<String> = archive.file_names().map(str::to_string).collect();
    let manifest_name = find_case_insensitive(names.iter(), "plugin.toml").ok_or_else(|| {
        bad_package("plugin_manifest_invalid", "balík neobsahuje `plugin.toml`")
    })?;
    let mut manifest_file = archive.by_name(&manifest_name).map_err(|e| {
        bad_package(
            "plugin_manifest_invalid",
            format!(
                "`plugin.toml` sa nedá prečítať: {}",
                crate::plugins::clip(&e.to_string(), 200)
            ),
        )
    })?;
    let mut manifest_text = String::new();
    manifest_file.read_to_string(&mut manifest_text).map_err(|e| {
        bad_package(
            "plugin_manifest_invalid",
            format!(
                "`plugin.toml` nie je text: {}",
                crate::plugins::clip(&e.to_string(), 200)
            ),
        )
    })?;
    // `ZipFile` drží požičaný archív — uvoľniť skôr, než doň siaha
    // `verify_platform_binary`.
    drop(manifest_file);
    let manifest: PluginManifest = toml::from_str(&manifest_text).map_err(|e| {
        bad_package(
            "plugin_manifest_invalid",
            format!(
                "`plugin.toml` nie je platný TOML manifest: {}",
                crate::plugins::clip(&e.to_string(), 200)
            ),
        )
    })?;
    validate_manifest(&manifest)?;

    // (2) LICENSE + README.md povinné (doc 1267 §3 layout).
    if find_case_insensitive(names.iter(), "LICENSE").is_none() {
        return Err(bad_package(
            "plugin_manifest_invalid",
            "balík neobsahuje `LICENSE` (doc 1267 §3: package = plugin.toml + bin/ + LICENSE + README)",
        ));
    }
    if find_case_insensitive(names.iter(), "README.md").is_none() {
        return Err(bad_package(
            "plugin_manifest_invalid",
            "balík neobsahuje `README.md` (doc 1267 §3)",
        ));
    }

    // (3) sha256 aktuálnej platformy.
    verify_platform_binary(&mut archive, &manifest)?;
    Ok(manifest)
}

/// Rozbalí binárky deklarované manifestom do `storage_dir`
/// (`data_dir/plugins/<id>/<version>/`). Volá sa **až po** [`parse_package`]
/// a po zložení cieľovej cesty z `id`/`version` manifestu. Sha256 je
/// overený aspoň pre aktuálnu platformu (doc 1267 §3); zvyšné archy sa
/// overia pri inštalácii na tej ktorej platforme.
pub fn extract_binaries(
    package: &[u8],
    manifest: &PluginManifest,
    storage_dir: &Path,
) -> Result<(), ApiError> {
    let cursor = std::io::Cursor::new(package);
    let mut archive = zip::ZipArchive::new(cursor).map_err(|e| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("balík sa nedá otvoriť: {}", crate::plugins::clip(&e.to_string(), 200)),
        )
    })?;
    std::fs::create_dir_all(storage_dir).map_err(|e| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!(
                "adresár uložiska sa nedá vytvoriť: {}",
                crate::plugins::clip(&e.to_string(), 200)
            ),
        )
    })?;
    for entry in manifest.binaries.values() {
        let Some(bytes) = read_zip_entry(&mut archive, &entry.path) else {
            // Chýbajúca binárka inej platformy nie je chyba inštalácie tu.
            continue;
        };
        let dest = storage_dir.join(&entry.path);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        }
        std::fs::write(&dest, &bytes).map_err(|e| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!(
                    "binárku sa nepodarilo uložiť: {}",
                    crate::plugins::clip(&e.to_string(), 200)
                ),
            )
        })?;
        // Exec bit — bez neho hostiteľ nedokáže binárku spustiť
        // (Permission denied); `fs::write` created súbor v móde 0644.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o755))
                .map_err(|e| {
                    ApiError::new(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!(
                            "exec bit sa nepodarilo nastaviť: {}",
                            crate::plugins::clip(&e.to_string(), 200)
                        ),
                    )
                })?;
        }
    }
    Ok(())
}

/// Manifest → JSON (registr ukladá JSON — jeden zdroj pravdy).
pub fn manifest_to_json(m: &PluginManifest) -> Result<Value, ApiError> {
    serde_json::to_value(m).map_err(|e| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("manifest sa nepodarilo serializovať: {e}"),
        )
    })
}

/// Cesta k binárke doplnku pre aktuálnu platformu v uložisku
/// (`None` = balík tuto platformu nemá / súbor chýba).
pub fn platform_binary_path(storage_dir: &Path, m: &PluginManifest) -> Option<std::path::PathBuf> {
    let entry = m.binaries.get(current_platform())?;
    let path = storage_dir.join(&entry.path);
    path.exists().then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest_toml(network: bool, license: &str, platform: &str, sha: &str) -> String {
        format!(
            r#"id = "sk.myhood.test-plugin"
name = "Test"
version = "1.0.0"
author = "MyHood"
license = "{license}"
protocol = 1

[[provides]]
kind = "converter"
from = "csv"
to = "mmb"

[permissions]
network = {network}
max_runtime_s = 120
max_memory_mb = 512
max_output_mb = 64

[binaries]
"{platform}" = {{ path = "bin/{platform}/test-plugin", sha256 = "{sha}" }}
"#
        )
    }

    fn build_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
        use std::io::Write as _;
        use zip::write::SimpleFileOptions;
        let mut buf = Vec::new();
        {
            let mut w = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
            for (name, bytes) in files {
                w.start_file(*name, SimpleFileOptions::default()).unwrap();
                w.write_all(bytes).unwrap();
            }
            w.finish().unwrap();
        }
        buf
    }

    fn sha256_of(bytes: &[u8]) -> String {
        let mut h = Sha256::new();
        h.update(bytes);
        h.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }

    fn tmpdir(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("myhsn-wi555-{tag}-{nanos}"))
    }

    #[test]
    fn wi555_license_copyleft_detection() {
        assert!(license_is_copyleft("GPL-2.0-or-later"));
        assert!(license_is_copyleft("AGPL-3.0"));
        assert!(license_is_copyleft("LGPL-3.0-only"));
        assert!(!license_is_copyleft("MIT"));
        assert!(!license_is_copyleft("Apache-2.0"));
        assert!(!license_is_copyleft("MPL-2.0"));
    }

    #[test]
    fn wi555_safe_path_components() {
        assert!(is_safe_path_component("sk.myhood.test-1"));
        assert!(is_safe_path_component("1.0.0"));
        assert!(!is_safe_path_component(""));
        assert!(!is_safe_path_component("../etc"));
        assert!(!is_safe_path_component("a/b"));
        assert!(!is_safe_path_component("a\\b"));
        assert!(safe_relative_path("bin/linux-x86_64/x").is_some());
        assert!(safe_relative_path("../bin/x").is_none());
        assert!(safe_relative_path("/bin/x").is_none());
        assert!(safe_relative_path("./bin/x").is_none());
    }

    #[test]
    fn wi555_install_ok() {
        let dir = tmpdir("pkg-ok");
        let bin = b"binary";
        let toml = manifest_toml(false, "MIT", current_platform(), &sha256_of(bin));
        let pkg = build_zip(&[
            ("plugin.toml", toml.as_bytes()),
            ("LICENSE", b"MIT"),
            ("README.md", b"# test"),
            (
                &format!("bin/{}/test-plugin", current_platform()),
                bin as &[u8],
            ),
        ]);
        let m = parse_package(&pkg).unwrap();
        let json = manifest_to_json(&m).unwrap();
        extract_binaries(&pkg, &m, &dir).unwrap();
        assert_eq!(m.id, "sk.myhood.test-plugin");
        assert_eq!(json["id"], "sk.myhood.test-plugin");
        assert!(!m.permissions.network);
        assert!(dir
            .join(format!("bin/{}/test-plugin", current_platform()))
            .exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wi555_install_bad_sha256() {
        let dir = tmpdir("pkg-sha");
        let pkg = build_zip(&[
            (
                "plugin.toml",
                manifest_toml(false, "MIT", current_platform(), &"0".repeat(64)).as_bytes(),
            ),
            ("LICENSE", b"MIT"),
            ("README.md", b"# test"),
            (
                &format!("bin/{}/test-plugin", current_platform()),
                b"ine ine bajty",
            ),
        ]);
        let err = parse_package(&pkg).unwrap_err();
        assert_eq!(err.code(), Some("plugin_checksum_mismatch"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wi555_install_network_true_denied() {
        let dir = tmpdir("pkg-net");
        let bin = b"binary";
        let toml = manifest_toml(true, "MIT", current_platform(), &sha256_of(bin));
        let pkg = build_zip(&[
            ("plugin.toml", toml.as_bytes()),
            ("LICENSE", b"MIT"),
            ("README.md", b"# test"),
            (
                &format!("bin/{}/test-plugin", current_platform()),
                bin as &[u8],
            ),
        ]);
        let err = parse_package(&pkg).unwrap_err();
        assert_eq!(err.code(), Some("plugin_permission_denied"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wi555_install_wrong_platform() {
        let dir = tmpdir("pkg-plat");
        let pkg = build_zip(&[
            (
                "plugin.toml",
                manifest_toml(false, "MIT", "sparrow-x86_64", &"0".repeat(64)).as_bytes(),
            ),
            ("LICENSE", b"MIT"),
            ("README.md", b"# test"),
        ]);
        let err = parse_package(&pkg).unwrap_err();
        // Neznáma platforma v [binaries] padne skôr ako chýbajúca
        // aktuálna — hlasne oboje je v poriadku, ale musí to byť
        // balíková chyba, nie panika.
        assert!(
            err.code() == Some("plugin_manifest_invalid")
                || err.code() == Some("plugin_platform_unsupported"),
            "neočakávaný kód: {:?}",
            err.code()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wi555_install_no_binary_for_current_platform() {
        let dir = tmpdir("pkg-nobin");
        let pkg = build_zip(&[
            (
                "plugin.toml",
                manifest_toml(false, "MIT", "windows-x86_64", &"0".repeat(64)).as_bytes(),
            ),
            ("LICENSE", b"MIT"),
            ("README.md", b"# test"),
        ]);
        let err = parse_package(&pkg).unwrap_err();
        assert_eq!(err.code(), Some("plugin_platform_unsupported"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wi555_install_gpl_without_source_url() {
        let dir = tmpdir("pkg-gpl");
        let pkg = build_zip(&[
            (
                "plugin.toml",
                manifest_toml(false, "GPL-2.0-or-later", current_platform(), &"0".repeat(64))
                    .as_bytes(),
            ),
            ("LICENSE", b"GPL"),
            ("README.md", b"# test"),
        ]);
        let err = parse_package(&pkg).unwrap_err();
        assert_eq!(err.code(), Some("plugin_manifest_invalid"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wi555_install_bad_toml_and_missing_files() {
        let dir = tmpdir("pkg-badtoml");
        let pkg = build_zip(&[
            ("plugin.toml", b"id = = broken"),
            ("LICENSE", b"MIT"),
            ("README.md", b"# test"),
        ]);
        let err = parse_package(&pkg).unwrap_err();
        assert_eq!(err.code(), Some("plugin_manifest_invalid"));

        // chýbajúci LICENSE
        let pkg2 = build_zip(&[
            ("plugin.toml", manifest_toml(false, "MIT", current_platform(), &"0".repeat(64)).as_bytes()),
            ("README.md", b"# test"),
        ]);
        let err2 = parse_package(&pkg2).unwrap_err();
        assert_eq!(err2.code(), Some("plugin_manifest_invalid"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}