//! Konfigurácia uzla zo TOML (D-29: konfigurácia mimo kódu).
//!
//! Presun z `main.rs` (MYHSN-128): binárka je samostatný crate, takže
//! integrné testy vedeli overiť **skutočný** TOML operátora tým istým
//! typom, aký používa `main` — inak by test „reálny `node.toml` sa naštartuje
//! bez zmeny“ bol len replika štruktúry a nevypovedal by nič.
//!
//! **MYHSN-124 + WI-84 (tvrdé zlyhanie, exit 78):** presun sa MUSÍ riadiť
//! sprísnenou veriou z hlavnej vetvy, nie starou. Stará vercia tu ticho
//! vrátila východzie hodnoty pri akejkoľvek chybe — presne ten defekt,
//! ktorý MYHSN-124 opravil. Preto `load_config` vracia `Result` a volajúci
//! (binárka) končí kódom 78 `EX_CONFIG`.
//!
//! Každá sekcia je **voliteľná** (`#[serde(default)]`), takže starý
//! `node.toml` naštartuje bez zásahu operátora.

use serde::Deserialize;
use std::path::PathBuf;

/// Konfigurácia uzla zo TOML súboru (D-29: konfigurácia mimo kódu).
///
/// MYHSN-124: `deny_unknown_fields` — preklep v mene kľúča (`listenn`)
/// nesmie skončiť ako „ignoruje sa“ a ticho prepne uzol na východzie
/// hodnoty. WI-84 nález 2: prísna kontrola už **nie je len na vrchole** —
/// `deny_unknown_fields` má aj `[media]` (`media::MediaConfig`),
/// `[calls]` (`calls::CallsConfig`) a `[http]` (`cors::HttpConfig`);
/// `[auth]` (`roles::AuthConfig`) bolo prísne už od F14a. Preklep kľúča
/// **vnútri** ktorejkoľvek sekcie je tvrdá chyba (78), nie tiché
/// ignorovanie.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeConfig {
    /// Adresa, na ktorej uzol počúva (default 0.0.0.0:8123 — pilot).
    #[serde(default = "default_listen")]
    pub listen: String,
    /// Adresár s dátami (SQLite + media; B2).
    #[serde(default = "default_data_dir")]
    pub data_dir: String,
    /// Sekcia `[media]` (B7/MYHSN-9, D-33): kvóty a TTL pominuteľných blobov.
    /// **Voliteľná** — jej absencia znamená defaulty (spätná kompatibilita).
    #[serde(default)]
    pub media: crate::media::MediaConfig,
    /// Sekcia `[calls]` (F10a): hovory cez LiveKit SFU — `mode = off |
    /// managed | external`. **Voliteľná** — absencia = `off`.
    #[serde(default)]
    pub calls: crate::calls::CallsConfig,
    /// Sekcia `[http]` (F12d, MYHSN-47): webové originy pre CORS a
    /// pripustené `Origin` pri WebSocket handshate. **Voliteľná** —
    /// absencia znamená defaulty [`crate::cors::default_allowed_origins`]
    /// (spätná kompatibilita: starý `node.toml` bez `[http]` naštartuje
    /// a web funguje bez zásahu operátora).
    #[serde(default)]
    pub http: crate::cors::HttpConfig,
    /// Sekcia `[auth]` (F14a, MYHSN-56): politika registrácie a bootstrap
    /// prvého admina. **Voliteľná** — absencia znamená `open` a žiadny
    /// bootstrap, teda správanie presne ako pred F14a.
    #[serde(default)]
    pub auth: crate::roles::AuthConfig,
    /// Sekcia `[modules]` (F17a, MYHSN-71, D-36): per-modul default
    /// (`[modules.hello] enabled = true/false`). **Voliteľná** — absencia
    /// znamená zapnuté všetky moduly, ktoré sú v binárke. Runtime zmena cez
    /// `POST /admin/modules/{id}/enable|disable` má prednosť pred TOML a
    /// perzistuje sa v DB, takže prežije reštart.
    /// Sekcia `[channels]` (MYHSN-128): strop group kanálov na účet a
    /// rate-limit `POST /channels`. **Voliteľná** — absencia znamená
    /// defaulty 50 / 10 / 20 (spätná kompatibilita: existujúci
    /// `node.toml` sa spustí bez zmeny).
    #[serde(default)]
    pub channels: crate::caps::ChannelsConfig,
    /// Sekcia `[mmex]` (WI 217 / F19.1): read-only čítačka `.mmb` —
    /// doc 1019 §1 žiada „limit veľkosti z konfigurácie uzla“. **Voliteľná**
    /// — absencia znamená default (spätná kompatibilita: starý `node.toml`
    /// naštartuje bez zásahu operátora).
    #[serde(default)]
    pub mmex: MmexConfig,
    /// Sekcia `[web]` (MYHSN-147, WI 584): voliteľné servírovanie
    /// statického Flutter web buildu, aby web apka aj API bežali na JEDNOM
    /// origine (CORS pre web apku odpadá). **Voliteľná** — absencia sekcie
    /// (`root` prázdny) znamená servírovanie VYPNUTÉ a správanie uzla je
    /// bajt za bajt rovnaké ako pred MYHSN-147 (spätná kompatibilita).
    #[serde(default)]
    pub web: WebConfig,
    #[serde(default)]
    pub modules: crate::modules::ModulesConfig,
}

pub fn default_listen() -> String {
    "0.0.0.0:8123".to_string()
}

pub fn default_data_dir() -> String {
    "./data".to_string()
}

/// Default `[mmex] max_file_bytes` (WI 217): 64 MiB. Rozhodnutie karty —
/// fixtura `big_50k.mmb` (50 000 transakcií, doc 1019 §7) sa musí zmestiť;
/// MMEX DB s 50k transakciami má v praxi jednotky MiB, 64 MiB je s rezervou.
pub const DEFAULT_MAX_MMB_FILE_BYTES: u64 = 64 * 1024 * 1024;

fn default_mmex_max_file_bytes() -> u64 {
    DEFAULT_MAX_MMB_FILE_BYTES
}

/// TOML sekcia `[mmex]` (WI 217): limity pre read-only čítačku `.mmb`.
/// Prísne ako ostatné sekcie (`deny_unknown_fields`) — preklep kľúča
/// nesmie ticho spadnúť na default (MYHSN-124).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MmexConfig {
    /// Strop veľkosti otváraného `.mmb`/`.bak` súboru v bajtoch.
    /// Čítačka ho meria **pred** otvorením (doc 1019 §1).
    #[serde(default = "default_mmex_max_file_bytes")]
    pub max_file_bytes: u64,
}

impl Default for MmexConfig {
    fn default() -> Self {
        Self {
            max_file_bytes: default_mmex_max_file_bytes(),
        }
    }
}

/// Defaultný mount bod webovej apky — koreň.
pub fn default_web_mount() -> String {
    "/".to_string()
}

/// TOML sekcia `[web]` (MYHSN-147, WI 584): voliteľné servírovanie
/// statického Flutter web buildu z adresára, ktorý sem operátor/CI zapíše
/// (preložený výstup `flutter build web`, najčastejšie obsah `build/web`).
///
/// Prísne ako ostatné sekcie (`deny_unknown_fields`) — preklep kľúča nesmie
/// ticho spadnúť na default (MYHSN-124). Kľúč `root` **nemá default**:
/// `[web]` bez `root` je chyba konfigurácie (exit 78), nie tiché vypnutie —
/// operátor, ktorý sekciu otvorí, myslí tým, že chce servírovať. Vypnutie
/// sa zadáva absenciou celej sekcie ( prípadne prázdnym `root`).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebConfig {
    /// Adresár so statickými súborami web apky (obsah `build/web`:
    /// `index.html`, `flutter_bootstrap.js`, `main.dart.js`, `assets/`,
    /// fonty, ikony…). Slúži ako koreň — cesty mimoň ho nemôžu opustiť
    /// (path traversal blokuje servírovacia vrstva, viz [`crate::web`]).
    pub root: String,
    /// Cesta, pod ktorá sa web apka servíruje (default `/`). Aplikácia aj
    /// API potom bežia na jednom origine a pre web apku odpadá CORS
    /// (hlavičky `[http]` ostávajú pre cross-origin klientov).
    #[serde(default = "default_web_mount")]
    pub mount: String,
}

impl Default for WebConfig {
    fn default() -> Self {
        Self {
            // prázdny root = servírovanie vypnuté (spätná kompatibilita:
            // starý `node.toml` bez `[web]` sa správa identicky)
            root: String::new(),
            mount: default_web_mount(),
        }
    }
}

impl WebConfig {
    /// Je servírovanie web apky zapnuté? Zapnuté je len s vyplneným `root`
    /// (sekcia `[web]` bez `root` neprejde parserom, ale programovo môže
    /// dôjsť k defaultu — prázdny root = vypnuté).
    pub fn is_enabled(&self) -> bool {
        !self.root.trim().is_empty()
    }

    /// Normovaný mount bod: vždy začíná lomítkom, bez koncového lomítka
    /// (koreň zostáva `/`). Preklepy operátora (`app`, `/app/`) sa tak
    /// spracujú jednoznačne.
    pub fn normalized_mount(&self) -> String {
        let m = self.mount.trim();
        if m.is_empty() || m == "/" {
            return "/".to_string();
        }
        let with_slash = if m.starts_with('/') {
            m.to_string()
        } else {
            format!("/{m}")
        };
        let trimmed = with_slash.trim_end_matches('/');
        if trimmed.is_empty() {
            "/".to_string()
        } else {
            trimmed.to_string()
        }
    }
}

impl Default for NodeConfig {
    fn default() -> Self {
        Self {
            listen: default_listen(),
            data_dir: default_data_dir(),
            media: crate::media::MediaConfig::default(),
            calls: crate::calls::CallsConfig::default(),
            http: crate::cors::HttpConfig::default(),
            auth: crate::roles::AuthConfig::default(),
            channels: crate::caps::ChannelsConfig::default(),
            mmex: MmexConfig::default(),
            web: WebConfig::default(),
            modules: crate::modules::ModulesConfig::default(),
        }
    }
}

impl NodeConfig {
    /// Cesta k databázovému súboru uzla.
    pub fn db_path(&self) -> PathBuf {
        PathBuf::from(&self.data_dir).join("myhsn.db")
    }
}

/// Fatálna chyba konfigurácie uzla (MYHSN-124). Text **vždy** menuje
/// cestu k súboru aj presnú parse chybu, aby operátor vedel čo opraviť
/// bez čítania zdrojáku.
#[derive(Debug)]
pub struct ConfigError {
    pub path: String,
    pub message: String,
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "neplatná konfigurácia v {}: {}", self.path, self.message)
    }
}

impl std::error::Error for ConfigError {}

/// Načítaj konfiguráciu z danej cesty (MYHSN-124 — tvrdé zlyhanie):
///
/// * súbor **existuje a je neplatný** → `Err(ConfigError)`. Predtým
///   (`main.rs:82-85` na `main`) tento prípad ticho spadol na
///   `NodeConfig::default()` — jeden preklep v TOML resetoval bind
///   adresu aj dátový adresár, uzol slúžil na inej adrese s prázdnu
///   novou databázou a proces skončil s nulovým kódom. To je presne
///   tá chyba, ktorú toto rieši: existujúci súbor je úmysel operátora,
///   jeho poškodenie nesmie byť tolerované.
/// * cesta **neexistuje** (`ErrorKind::NotFound`) → tolerantné východzie
///   hodnoty (čerstvá inštalácia), ale ako `warn` (nie `info`) — operátor
///   musí v logu jasne vidieť, že uzol beží na východzich hodnotách.
/// * súbor existuje, ale **nedá sa prečítať** (WI-84 nález 1: `EACCES`
///   zlé práva, `EISDIR` cesta na adresár, `ENOTDIR`, `EIO` chyba disku…)
///   → `Err(ConfigError)` s **reálnou** chybovou reťazcou. Predtým
///   akákoľvek chyba čítania prešla vetvou, ktorá tvrdila „súbor
///   nenájdený“, a uzol naskočil na defaultoch — klamná správa a
///   presne ten defekt, ktorý MYHSN-124 rieši. Matchuje sa výhradne
///   `NotFound` (stabilné API; `IsADirectory` a pod. sú unstable a
///   nepoužívajú sa), všetko ostatné padá do prísnej vetvy → exit 78.
pub fn load_config_from(path: &str) -> Result<NodeConfig, ConfigError> {
    match std::fs::read_to_string(path) {
        Ok(text) => match toml::from_str::<NodeConfig>(&text) {
            Ok(cfg) => {
                tracing::info!(path = %path, "konfigurácia načítaná z TOML");
                Ok(cfg)
            }
            Err(e) => Err(ConfigError {
                path: path.to_string(),
                message: e.to_string(),
            }),
        },
        // WI-84 nález 1: tolerantná je LEN skutočne chýbajúca cesta
        // (NotFound = čerstvá inštalácia). Iná chyba čítania znamená,
        // že súbor/cesta existujú, len sa nedajú prečítať — to je
        // tvrdé zlyhanie, nie východzie hodnoty.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            tracing::warn!(path = %path, error = %e, "súbor konfigurácie nenájdený — používam VÝCHODZIE hodnoty (pozri riadok `efektívna konfigurácia` nižšie)");
            Ok(NodeConfig::default())
        }
        Err(e) => Err(ConfigError {
            path: path.to_string(),
            message: format!("súbor konfigurácie sa nedá prečítať: {e}"),
        }),
    }
}

/// Cesta k konfigurácii: env `MYHSN_NODE_CONFIG`, inak `config/node.toml`
/// relatívne k CWD.
pub fn load_config() -> Result<NodeConfig, ConfigError> {
    let path = std::env::var("MYHSN_NODE_CONFIG").unwrap_or_else(|_| "config/node.toml".into());
    load_config_from(&path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Dočasný súbor s unikátnym menom (testy bežia paralelne).
    fn tmp_toml(tag: &str, content: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "myhsn124-{}-{}-{}.toml",
            tag,
            std::process::id(),
            uuid_like_suffix()
        ));
        std::fs::write(&path, content).expect("write tmp toml");
        path
    }

    fn uuid_like_suffix() -> String {
        // bez novej závislosti: nanosekundy + id vlákna stačia na unikátnosť
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        format!("{:08x}-{:?}", nanos, std::thread::current().id())
    }

    /// Kritérium 1 + 3: poškodený TOML (existujúci súbor) → chyba, ktorá
    /// menuje **cestu k súboru** aj **presnú chybu parse**. Dve varianty:
    /// typová chyba (`listen = 8123` bez úvodzoviek) aj syntaktická
    /// (ukončený stredník v stred súboru).
    #[test]
    fn poskodeny_toml_vrati_chybu_cestu_a_parse_chybu() {
        let type_err = tmp_toml("type", "listen = 8123\ndata_dir = \"/x\"\n");
        let e = load_config_from(type_err.to_str().unwrap())
            .expect_err("typovo neplatny TOML MUSI byt chyba, nie defaulty");
        assert!(
            e.to_string().contains(type_err.to_str().unwrap()),
            "chyba musí menovat súbor: {e}"
        );
        assert!(
            e.message.contains("invalid type") && e.message.contains("8123"),
            "chyba musí menovat presnu parse chybu: {}",
            e.message
        );

        let syntax_err = tmp_toml("syntax", "listen = \"0.0.0.0:9\"\ndata_dir = ;\n[media]\n");
        let e2 = load_config_from(syntax_err.to_str().unwrap())
            .expect_err("syntakticky neplatny TOML MUSI byt chyba");
        assert!(
            e2.to_string().contains(syntax_err.to_str().unwrap()),
            "chyba musí menovat súbor: {e2}"
        );
        assert!(
            e2.message.contains("TOML parse error"),
            "chyba musí obsahovat parse error: {}",
            e2.message
        );

        let _ = std::fs::remove_file(type_err);
        let _ = std::fs::remove_file(syntax_err);
    }

    /// Kritérium 4: existujúci, ale neplatný TOML **nikdy** nepoužije
    /// východzie `listen` ani `data_dir`. `load_config_from` vracia `Err`
    /// — žiadna cesta k `NodeConfig::default()` pri parse zlyhaní neexistuje
    /// (dôkaz je v type: `Result`, nie default; spawn test v
    /// `tests/config_hardfail.rs` dokazuje aj absenciu `./data` na disk).
    #[test]
    fn neplatny_toml_nikdy_nepouzije_vychozie_hodnoty() {
        let bad = tmp_toml(
            "nodefault",
            "listen = 8123 # uplne ina hodnota ako default_listen()\ndata_dir = \"/uplne-iny-adresar\"\n",
        );
        let result = load_config_from(bad.to_str().unwrap());
        assert!(result.is_err(), "nesmie vratit ziadny NodeConfig, a uz vobec nic default");
        // poistka: keby sa niekedy vrátil Ok, nesmú sedieť východzie hodnoty
        if let Ok(cfg) = &result {
            assert_ne!(cfg.listen, default_listen());
            assert_ne!(cfg.data_dir, default_data_dir());
        }
        let _ = std::fs::remove_file(bad);
    }

    /// Kritérium 5: neznámy kľúč na vrchole (preklep `listenn`) → chyba,
    /// nie tiché ignorovanie.
    #[test]
    fn neznamy_kluc_na_vrchu_je_chyba() {
        let typo = tmp_toml("typo", "listenn = \"0.0.0.0:8123\"\ndata_dir = \"./d\"\n");
        let e = load_config_from(typo.to_str().unwrap())
            .expect_err("preklep v kluči nesmie byt ticho ignorovany");
        assert!(
            e.to_string().contains("listenn"),
            "chyba musí menovat neznámy kľúč: {e}"
        );
        let _ = std::fs::remove_file(typo);
    }

    /// Kritérium 2: chýbajúci súbor zostáva tolerantný (čerstvá inštalácia)
    /// — vrátí východzie hodnoty, nie chybu. (Že ide o `warn` a nie `info`
    /// a že sa tlačia efektívne hodnoty, je v `main()`; log úmyselne
    /// netestujeme tvrdým assertion — mení sa formát, ne správanie.)
    #[test]
    fn chybajuci_subor_zostava_tolerantny_s_vychodzimi_hodnotami() {
        let missing = std::env::temp_dir().join(format!(
            "myhsn124-missing-{}-{}.toml",
            std::process::id(),
            uuid_like_suffix()
        ));
        assert!(!missing.exists(), "test predpoklada neexistujuci subor");
        let cfg = load_config_from(missing.to_str().unwrap())
            .expect("chybajuci subor ma byt tolerantny (cerstva instalacia)");
        assert_eq!(cfg.listen, default_listen());
        assert_eq!(cfg.data_dir, default_data_dir());
    }

    /// Regresná poistka ukážkovej konfigurácie: `config/node.toml` v
    /// repozitári sa MUSÍ parsovať aj po sprísnení parsera
    /// (`deny_unknown_fields`) — inak by ukážka ticho zhnila.
    #[test]
    fn repo_config_node_toml_prejde_prisnym_parserom() {
        let sample = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/node.toml");
        let cfg = load_config_from(sample).expect("ukážkový config/node.toml sa MUSÍ parsovať");
        assert_eq!(cfg.listen, "0.0.0.0:8123");
        assert_eq!(cfg.data_dir, "./data");
        // MYHSN-147: ukážka NESMIE zapnúť servírovanie web apky — sekcia
        // [web] je v dodávanej konfigurácii zakomentovaná (vypnutá), inak by
        // pilot po debute tejto verzie raz náhodou začal servírovať
        // adresár, ktorý na hosti neexistuje.
        assert!(
            !cfg.web.is_enabled(),
            "dodávaný config/node.toml NESMIE zapnúť [web] servírovanie"
        );
    }

    /// Regresná poistka nasadenia: **reálny nasadený `node.toml`** (fixtúra
    /// `tests/fixtures/node_selfhost.toml`, IP v docs rozsahu) sa MUSÍ sparsovať bez
    /// chyby aj po sprísnení parsera — inak by ďalšie nasadenie znemožnilo
    /// štart uzla, čo je horšie ako chyba, ktorú MYHSN-124 opravuje.
    #[test]
    fn realny_selfhost_toml_prejde_a_hodnoty_sedia() {
        let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/node_selfhost.toml");
        let cfg = load_config_from(fixture).expect("realny node.toml (docs rozsah) sa MUSI parsovat");
        assert_eq!(cfg.listen, "0.0.0.0:8123");
        assert_eq!(cfg.data_dir, "/data");
        // sekcie, ktoré fixtúra obsahuje, sa musia naliať do správnych structov
        assert_eq!(cfg.media.cover_max_bytes, 2_097_152);
        assert_eq!(cfg.media.avatar_max_bytes, 524_288);
        assert_eq!(cfg.calls.mode.as_str(), "managed");
        assert_eq!(cfg.calls.public_host.as_deref(), Some("192.0.2.20"));
        assert_eq!(cfg.auth.registration_policy.as_str(), "open");
        assert_eq!(cfg.auth.bootstrap_admin.as_deref(), Some("manager_test"));
        // [http] v fixtúre nie je → defaulty (spätná kompatibilita)
        assert_eq!(
            cfg.http.origins(),
            crate::cors::default_allowed_origins()
        );
        // [mmex] v fixtúre nie je → default (WI 217: spätná kompatibilita)
        assert_eq!(cfg.mmex.max_file_bytes, DEFAULT_MAX_MMB_FILE_BYTES);
    }

    /// **WI 217 (F19.1):** `[mmex] max_file_bytes` je konfiguračný limit
    /// uzla pre read-only čítačku `.mmb` (doc 1019 §1: „limit veľkosti z
    /// konfigurácie uzla“). Absencia sekcie = default (spätná kompatibilita),
    /// vyplnená sekcia = skutočná hodnota, preklep kľúča vnútri sekcie =
    /// tvrdá chyba (MYHSN-124, `deny_unknown_fields`).
    #[test]
    fn mmex_sekcia_max_file_bytes_default_a_hodnota() {
        let dir = std::env::temp_dir().join(format!("myhsn-wi217-cfg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        let absent = dir.join("absent.toml");
        std::fs::write(&absent, "listen = \"127.0.0.1:9999\"\n").unwrap();
        let cfg = load_config_from(absent.to_str().unwrap())
            .expect("node.toml bez [mmex] sa MUSÍ parsovať (spätná kompatibilita)");
        assert_eq!(cfg.mmex.max_file_bytes, DEFAULT_MAX_MMB_FILE_BYTES);

        let filled = dir.join("filled.toml");
        std::fs::write(&filled, "[mmex]\nmax_file_bytes = 4096\n").unwrap();
        let cfg = load_config_from(filled.to_str().unwrap()).expect("[mmex] sa MUSÍ parsovať");
        assert_eq!(cfg.mmex.max_file_bytes, 4096);

        let typo = dir.join("typo.toml");
        std::fs::write(&typo, "[mmex]\nmax_file_byte = 4096\n").unwrap();
        assert!(
            load_config_from(typo.to_str().unwrap()).is_err(),
            "preklep kľúča vnútri [mmex] MUSÍ byť tvrdá chyba, nie tichý default"
        );
    }

    /// **MYHSN-147 (WI 584):** `[web]` je voliteľná sekcia — rovnaká matica
    /// ako `[mmex]`: absencia = vypnuté (spätná kompatibilita, správanie
    /// uzla sa nemení), vyplnená sekcia = skutočné hodnoty, chýbajúci `root`
    /// a preklep kľúča vnútri sekcie = tvrdá chyba (MYHSN-124,
    /// `deny_unknown_fields`).
    #[test]
    fn web_sekcia_default_vypnuta_hodnota_zapnuta_preklep_chyba() {
        let dir = std::env::temp_dir().join(format!("myhsn-147-cfg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        // absencia sekcie = servírovanie vypnuté, správanie uzla nezmenené
        let absent = dir.join("absent.toml");
        std::fs::write(&absent, "listen = \"127.0.0.1:9999\"\n").unwrap();
        let cfg = load_config_from(absent.to_str().unwrap())
            .expect("node.toml bez [web] sa MUSÍ parsovať (spätná kompatibilita)");
        assert!(
            !cfg.web.is_enabled(),
            "bez [web] je servírovanie vypnuté (default root = prázdny)"
        );
        assert_eq!(cfg.web.normalized_mount(), "/");

        // vyplnená sekcia = hodnoty operátora; mount defaultuje na /
        let filled = dir.join("filled.toml");
        std::fs::write(&filled, "[web]\nroot = \"/srv/myhood/web\"\n").unwrap();
        let cfg = load_config_from(filled.to_str().unwrap()).expect("[web] sa MUSÍ parsovať");
        assert!(cfg.web.is_enabled());
        assert_eq!(cfg.web.root, "/srv/myhood/web");
        assert_eq!(cfg.web.mount, "/");
        assert_eq!(cfg.web.normalized_mount(), "/");

        // mount je voliteľný kľúč — preklepy operátora normalizuje
        let mount = dir.join("mount.toml");
        std::fs::write(&mount, "[web]\nroot = \"/w\"\nmount = \"app/\"\n").unwrap();
        let cfg =
            load_config_from(mount.to_str().unwrap()).expect("[web] s mount sa MUSÍ parsovať");
        assert_eq!(cfg.web.normalized_mount(), "/app");

        // [web] bez root = chyba konfigurácie (exit 78), nie tiché vypnutie
        let noroot = dir.join("noroot.toml");
        std::fs::write(&noroot, "[web]\nmount = \"/app\"\n").unwrap();
        assert!(
            load_config_from(noroot.to_str().unwrap()).is_err(),
            "[web] bez root MUSÍ byť tvrdá chyba, nie tichý default"
        );

        // preklep kľúča vnútri [web] = tvrdá chyba (MYHSN-124)
        let typo = dir.join("typo.toml");
        std::fs::write(&typo, "[web]\nroo = \"/srv/myhood/web\"\n").unwrap();
        assert!(
            load_config_from(typo.to_str().unwrap()).is_err(),
            "preklep kľúča vnútri [web] MUSÍ byť tvrdá chyba, nie tichý default"
        );
    }
}
