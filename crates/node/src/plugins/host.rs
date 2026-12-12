//! **WI 555 (F21-B, doc 1267 §4–§5):** hostiteľ doplnkov — spawn jedného
//! behu, protokol JSON-RPC 2.0 po NDJSON (stdin/stdout), limity, timeout,
//! maskovanie tajomstiev v logoch doplnku.
//!
//! # Každý beh v novom procese (doc 1267 §5)
//!
//! - **Prázdne prostredie** — iba minimálne `PATH` + `LANG`.
//! - **Pracovný adresár** je dočasný a maže sa v **každej** vetve
//!   ([`RunDir`] v `Drop` — úspech, chyba, pád, timeout).
//! - **Žiadne zdedené deskriptory** — `Stdio::piped` len pre stdin/stdout/
//!   stderr; `setsid` v `pre_exec` odpojí dieťa od session rodica.
//! - **Limity (Linux):** `RLIMIT_AS` (`max_memory_mb`), `RLIMIT_FSIZE`
//!   (`max_output_mb`), `RLIMIT_NPROC` (stice 512, viď [`NPROC_CEILING`])
//!   cez `pre_exec`. **Windows:** Job Object s limitom pamäte a
//!   kill-on-close — best-effort vetva (uzly sú Linux; kód je
//!   compilable a zdokumentovaný, netestovaný, F21-B2).
//! - **Timeout** `max_runtime_s` → kill **celej skupiny procesov**
//!   (`killpg`) → `plugin_timeout`.
//! - **Sieť + súbory (WI 561, F21-B2):** stav izolácie počíta **jedno
//!   miesto** — [`super::sandbox`] (D-37): probe `unshare(CLONE_NEWNET)` +
//!   Landlock ABI, latch pri zlyhaní vykonávania a verdict z `pre_exec`
//!   dieťaťa (pipe). Hostiteľ len plánuje ([`super::sandbox::SandboxPlan`]),
//!   vykonáva a reportuje; flagy `network_isolation` / `fs_isolation` žijú
//!   v `GET /plugins` (aditívny kontrakt, D-69; FE vetu z doc 1267 §7).
//!
//! # Správy (doc 1267 §4)
//!
//! 1. uzol → `initialize {protocol: 1, platform, locale}`
//! 2. doplnok → `{protocol: 1, plugin_id, version, provides:[…]}` — musí
//!    súhlasiť s manifestom, inak `plugin_manifest_mismatch`
//! 3. uzol → `convert {from, to, input_path, output_path, secrets:{password}}`
//! 4. doplnok → voliteľne `progress {pct, message}` (notifikácie)
//! 5. doplnok → `{ok: true, output_path, warnings: []}` alebo JSON-RPC
//!    chyba s `data.reason ∈ {wrong_secret, unsupported_input,
//!    corrupt_input, internal}`
//! 6. uzol → `shutdown`, doplnok končí s kódom 0.
//!
//! # Tajomstvá (doc 1267 §4)
//!
//! Heslo cestuje **iba** v `convert.secrets`. Hostiteľ ho nikdy neloguje
//! (žiadny `tracing::` výstup s telom správy), stderr doplnku **maskuje**
//! ([`mask_secret_bytes`] — ak by doplnok heslo vypísal do logu, uzol ho
//! neprežije v žiadnom perzistentnom stave) a reže na 64 KiB. Volajúci
//! (finance vrstva) po behu prepíše vlastnú kópiu hesla v pamäti
//! (manuelný overwrite — crate `zeroize` nie je v workspace priamou
//! závislosťou; zadať ho kvôli jednej funkcii by menilo licenčný graf, a
//! zadanie to výslovne dovoľuje: „else document the manual overwrite").
//!
//! # Výstup doplnku je nedôveryhodný
//!
//! Hostiteľ len prečíta bajty `output_path` (so stropom `max_output_mb`,
//! `plugin_output_invalid` pri prekročení) a overí, že cesta leží v
//! pracovnom adresári behu (doplnok nesmie donútiť uzol čítať ľubovoľný
//! súbor). **Detekcia formátu a `open_mmb_readonly`** existujúcou cestou
//! patrí finance vrstve (`modules::finance_plugin_convert`) — D-37: jedno
//! pravidlo, jedno miesto; `plugins` nezná import.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use axum::http::StatusCode;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt};

use super::package::{PluginManifest, SUPPORTED_PROTOCOLS};

/// Strop stderr logov doplnku (doc 1267 §4: „Uzol ich oreže na 64 KiB").
pub const STDERR_CAP_BYTES: usize = 64 * 1024;

/// Strop tela správ na stdout — „nekonečný výstup" na stdout musí mať
/// koniec, inak by útočiaci doplnok žral pamäť uzla. 1 MiB NDJSON je
/// oveľa viac, než protokol potrebuje.
const STDOUT_CAP_BYTES: usize = 1024 * 1024;

/// Maximálny počet riadkov stdout (poistka proti tlaku krátkych riadkov).
const STDOUT_MAX_LINES: usize = 100_000;

/// Timeout na `shutdown` → exit 0 (doc 1267 §4, správa 6).
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// Strop `RLIMIT_NPROC` pre beh doplnku. NPROC platí **per real UID**, teda
/// zdieľaný s uzlom samotným — preto len strop, nikdy zvýšenie: ak je
/// súčasný soft limit nižší, nechá sa byť. 512 je dostatočné na akýkoľvek
/// konvertor a bráni fork bomb.
#[cfg(unix)]
const NPROC_CEILING: libc::rlim_t = 512;

/// Chyba behu doplnku — menovaný kód D-64 + status + správa pre klienta.
/// Kódy sú **presne** tie z doc 1267 §6 (žiadne ďalšie).
pub struct HostError {
    pub code: &'static str,
    pub status: StatusCode,
    pub message: String,
}

impl HostError {
    /// **WI 555:** pripojí maskovaný stderr chvost k chybovej správe
    /// (heslo doplnku, ktoré prelialo do logu, nesmie prežiť ani v odpovedi
    /// uzla — doc 1267 §8).
    fn with_tail(mut self, tail: String) -> Self {
        if !tail.is_empty() {
            self.message.push_str(&tail);
        }
        self
    }

    fn new(code: &'static str, status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            code,
            status,
            message: message.into(),
        }
    }
    /// Prevod na API chybu (obálka `{"error":…, "code":…}`).
    pub fn into_api(self) -> crate::api::ApiError {
        crate::api::ApiError::coded(self.status, self.message, self.code)
    }
}

/// Jedinečný request na beh doplnku.
pub struct RunRequest<'a> {
    pub binary: &'a Path,
    pub manifest: &'a PluginManifest,
    /// Bajty vstupného súboru (uložia sa do pracovného adresára behu).
    pub input: &'a [u8],
    /// Prípona vstupu podľa rozoznaného formátu (`mmb`, `emb`, `csv`, …).
    pub input_ext: &'a str,
    /// `from` — rozpoznaný formát vstupu (label `detect_format`).
    pub from: &'a str,
    /// `to` — cieľový formát z manifestu (`provides.to`).
    pub to: &'a str,
    /// Heslo z `convert.secrets` — iba sem cestuje; hostiteľ ho neloguje.
    pub password: Option<&'a [u8]>,
    pub platform: &'a str,
    pub locale: &'a str,
}

/// Úspešný beh: bajty výstupu doplnku + varovania + **maskovaný** stderr.
pub struct RunOutcome {
    pub output: Vec<u8>,
    pub warnings: Vec<Value>,
    pub stderr_tail: String,
}

// ---------------------------------------------------------------------------
// Pracovný adresár behu — Drop v každej vetve (doc 1267 §5)
// ---------------------------------------------------------------------------

struct RunDir {
    path: PathBuf,
}

impl RunDir {
    fn new(tag: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("myhsn-wi555-run-{tag}-{pid}-{nanos}"));
        std::fs::create_dir_all(&path)?;
        Ok(Self { path })
    }
}

impl Drop for RunDir {
    fn drop(&mut self) {
        // Každá vetva: úspech, chyba, pád, timeout — adresár zmizne.
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

// ---------------------------------------------------------------------------
// Maskovanie tajomstiev v stderr (doc 1267 §4 + §8 test)
// ---------------------------------------------------------------------------

/// Nahradí všetky výskyty `needle` v `haystack` reťazcom `replacement`
/// (bytovo; jedno prechádzanie, neprekrýva sa).
fn replace_all_bytes(haystack: &mut Vec<u8>, needle: &[u8], replacement: &[u8]) {
    if needle.is_empty() || haystack.is_empty() {
        return;
    }
    let mut out = Vec::with_capacity(haystack.len());
    let mut i = 0;
    while i < haystack.len() {
        if haystack[i..].starts_with(needle) {
            out.extend_from_slice(replacement);
            i += needle.len();
        } else {
            out.push(haystack[i]);
            i += 1;
        }
    }
    *haystack = out;
}

/// **Maskovanie + rezanie stderr doplnku.** Ak doplnok vypíše heslo do
/// logu (porušenie review checklistu doplnku, doc 1267 §4), uzol ho
/// **neprežije**: každý výskyt hesla sa zmení na `[REDACTED]` a chvost sa
/// oreže na [`STDERR_CAP_BYTES`].
pub fn mask_secret_bytes(raw: &[u8], password: Option<&[u8]>) -> String {
    let mut buf = raw.to_vec();
    if let Some(pw) = password {
        if !pw.is_empty() {
            replace_all_bytes(&mut buf, pw, b"[REDACTED]");
        }
    }
    let truncated = buf.len() > STDERR_CAP_BYTES;
    buf.truncate(STDERR_CAP_BYTES);
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if truncated {
        text.push_str("… (strhnuté na 64 KiB)");
    }
    text
}

// ---------------------------------------------------------------------------
// Probe sieťovej/fs izolácie — WI 561: presunuté do `super::sandbox` (D-37:
// jedno miesto počíta stav izolácie; hostiteľ ho len konzumuje cez
// `sandbox::network_isolation()` / `sandbox::fs_isolation()` pri stavbe
// [`super::sandbox::SandboxPlan`]).
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Spawn + limity
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn configure_child(
    cmd: &mut tokio::process::Command,
    m: &PluginManifest,
    plan: &super::sandbox::SandboxPlan,
) {
    let mem = m.permissions.max_memory_mb.saturating_mul(1024 * 1024);
    let fsize = m.permissions.max_output_mb.saturating_mul(1024 * 1024);
    let want_netns = plan.want_netns;
    let want_landlock = plan.want_landlock;
    let landlock_attr_size = plan.landlock_attr_size;
    let binary = plan.binary.clone();
    let work_dir = plan.work_dir.clone();
    let verdict_fd = plan.verdict_write_fd;
    let fs_selftest = plan.fs_selftest_path.clone();
    unsafe {
        cmd.pre_exec(move || {
            // Vlastná session + process group → killpg zabije aj deti.
            libc::setsid();
            // Keby uzol zomrel, doplnok zomrie s ním (vzor calls/process.rs).
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0);
            // RLIMIT_AS — strop pamäte z manifestu.
            set_rlimit(libc::RLIMIT_AS, mem);
            // RLIMIT_FSIZE — strop veľkosti súborov (výstup doplnku).
            set_rlimit(libc::RLIMIT_FSIZE, fsize);
            // RLIMIT_NPROC — len strop, nikdy nezvyšovanie (zdieľaný per UID).
            nproc_ceiling();

            // **WI 561 review (director override — štandardný landlock postup):**
            // `landlock_restrict_self` vyžaduje `no_new_privs` alebo
            // `CAP_SYS_ADMIN`; na neprivilegovaných uzloch (CI runnery /
            // #19) nie je ani jedno, takže bez nnp by restrict_self vrátilo
            // EPERM a fs izolácia by sa nedala vykonať. nnp sa staví **raz**
            // v `pre_exec` — raz pre obe vetvy (director: netns vetva nnp
            // nepotrebuje, no je pre ňu neškodné — zabáni len privilege gain
            // pri exec). Zlyhanie prctl = „cannot enforce" → fs bit verdict
            // dole (poctivo); netns continues (unshare nnp nepotrebuje).
            #[cfg(target_os = "linux")]
            let nnp_ok = libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0;
            #[cfg(target_os = "linux")]
            let nnp_errno = if nnp_ok { 0 } else { *libc::__errno_location() };

            // **WI 561 MAJOR-1 (director #6943):** fd sweep — zavrie všetky
            // zdedené fd ≥ 3 OKREM verdict fd (bypass vektor: doplnok by
            // cez zdedený fd uzla mohol obísť netns/Landlock). PRED
            // enforcementom (fallback /proc/self/fd potrebuje /proc, ktoré
            // nie je v Landlock allowliste). 0/1/2 prežijú (doplnok ich
            // potrebuje pre NDJSON); verdict fd je explicitne zachovaný.
            // Fork-safe (close_range syscall alebo /proc slučka — bez malloc).
            #[cfg(target_os = "linux")]
            super::sandbox::sweep_inherited_fds(verdict_fd);

            // WI 561 (AC1/AC2): sieťová + fs izolácia. Verdict (aj s errno)
            // ide dieťa do pipe rodičovi — rodič poctivo zloguje zlyhanie
            // (`plugin_sandbox_unavailable`) a stiahne flag; beh beží ďalej
            // bez izolácie (degrade-honesty: nikdy nehlásime izoláciu,
            // ktorú sme nevykonali).
            let mut verdict = 0u8;
            let mut netns_errno = 0i32;
            let mut fs_errno = 0i32;
            #[cfg(target_os = "linux")]
            {
                if want_netns {
                    let rc = libc::unshare(libc::CLONE_NEWNET);
                    if rc == 0 {
                        // WI 561 review: symetrický self-test. rc == 0 je
                        // ground truth jadra (nová sieť bola vytvorená), ale
                        // ak by po unshare ostala loopback dosiahnuteľná,
                        // bit stiahneme (signature nie je new-netns).
                        // Unverifiable výsledky veria rc == 0.
                        match super::sandbox::netns_self_test() {
                            super::sandbox::SelfTest::NotEnforced => {
                                netns_errno = super::sandbox::SELFTEST_NET_IFACES;
                            }
                            _ => verdict |= 1,
                        }
                    } else {
                        netns_errno = *libc::__errno_location();
                    }
                }
                if want_landlock {
                    // WI 561 review (director): flag = skutočne
                    // vykonaná politika, nie dostupnosť Landlocku. `restrict_self`
                    // úspech AND dieťa prežilo open MIMO run adresára
                    // (EACCES/EPERM) → bit hore; čokoľvek iné (open prešiel,
                    // chýba súbor, neočakávané errno) → bit dole + menovaný
                    // diagnostický kód — trieda bugu aarch64 CI (maska/layout
                    // zlá, restrict_self aj napriek tomu úspešný) sa tak nemôže
                    // stať nekalou izoláciou.
                    if !nnp_ok {
                        // prctl zlyhalo → Landlock nie je vykonateľný →
                        // poctivo dole (nikdy nehlásme true).
                        fs_errno = nnp_errno;
                    } else {
                        match super::sandbox::apply_landlock_in_child(
                            landlock_attr_size,
                            &binary,
                            &work_dir,
                        ) {
                            Ok(()) => match &fs_selftest {
                                Some(path) => match super::sandbox::fs_self_test_enforced(path) {
                                    super::sandbox::SelfTest::Enforced => verdict |= 2,
                                    super::sandbox::SelfTest::NotEnforced => {
                                        fs_errno = super::sandbox::SELFTEST_FS_OPENED;
                                    }
                                    super::sandbox::SelfTest::Unverifiable(e) => {
                                        fs_errno = if e == 0 {
                                            super::sandbox::SELFTEST_FS_UNVERIFIABLE
                                        } else {
                                            e
                                        };
                                    }
                                },
                                None => fs_errno = super::sandbox::SELFTEST_FS_NO_PATH,
                            },
                            Err(e) => fs_errno = e,
                        }
                    }
                }
            }
            if let Some(fd) = verdict_fd {
                let buf = super::sandbox::encode_verdict(
                    verdict & 1 != 0,
                    verdict & 2 != 0,
                    netns_errno,
                    fs_errno,
                );
                // Write do pipe je async-signal-safe; fd uzavrieme, aby rodič
                // dostal EOF po bajtoch (i keby dieťa zomrelo skôr).
                let mut off = 0usize;
                while off < buf.len() {
                    let n = libc::write(
                        fd,
                        buf[off..].as_ptr() as *const libc::c_void,
                        buf.len() - off,
                    );
                    if n <= 0 {
                        break;
                    }
                    off += n as usize;
                }
                libc::close(fd);
            }
            Ok(())
        });
    }
}

/// Verdict z `pre_exec` dieťaťa — blocking read 9 bajtov (pipe; dieťa píše
/// skôr, než sa execne, takže read sa skončí vždy — aj EOF, ak dieťa zomrelo
/// pred `pre_exec`). Volá sa cez `spawn_blocking` (nie na runtime vlákne).
#[cfg(target_os = "linux")]
fn read_verdict_blocking(read_fd: libc::c_int) -> Option<[u8; 9]> {
    unsafe {
        let mut buf = [0u8; 9];
        let mut got = 0usize;
        while got < buf.len() {
            let n = libc::read(
                read_fd,
                &mut buf[got] as *mut u8 as *mut libc::c_void,
                buf.len() - got,
            );
            if n <= 0 {
                break;
            }
            got += n as usize;
        }
        libc::close(read_fd);
        if got == buf.len() {
            Some(buf)
        } else {
            None
        }
    }
}

#[cfg(unix)]
fn set_rlimit(resource: u32, value: u64) {
    unsafe {
        let lim = libc::rlimit {
            rlim_cur: value as libc::rlim_t,
            rlim_max: value as libc::rlim_t,
        };
        libc::setrlimit(resource, &lim);
    }
}

#[cfg(unix)]
fn nproc_ceiling() {
    unsafe {
        let mut lim = std::mem::zeroed::<libc::rlimit>();
        if libc::getrlimit(libc::RLIMIT_NPROC, &mut lim) != 0 {
            return;
        }
        let current = if lim.rlim_cur == libc::RLIM_INFINITY {
            NPROC_CEILING
        } else {
            lim.rlim_cur.min(NPROC_CEILING)
        };
        let new = libc::rlimit {
            rlim_cur: current,
            rlim_max: lim.rlim_max,
        };
        libc::setrlimit(libc::RLIMIT_NPROC, &new);
    }
}

/// Kill celej process skupiny dieťaťa (doc 1267 §5: „kill celej skupiny
/// procesov"). `setsid` v `pre_exec` robí z dieťaťa vedúceho skupiny, takže
/// pgid == pid dieťaťa.
#[cfg(unix)]
fn kill_process_group(pid: u32) {
    unsafe {
        libc::killpg(pid as libc::pid_t, libc::SIGKILL);
    }
}

#[cfg(not(unix))]
fn kill_process_group(_pid: u32) {
    // Windows: terminácia vedie cez Job Object (KILL_ON_JOB_CLOSE) —
    // best-effort vetva, viď configure_child_windows.
}

/// Minimalistické prostredie behu (doc 1267 §5: „iba PATH minimum, LANG").
fn minimal_env(cmd: &mut tokio::process::Command) {
    cmd.env_clear();
    cmd.env(
        "PATH",
        std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string()),
    );
    cmd.env(
        "LANG",
        std::env::var("LANG").unwrap_or_else(|_| "C.UTF-8".to_string()),
    );
}

// ---------------------------------------------------------------------------
// Beh (initialize → convert → result → shutdown)
// ---------------------------------------------------------------------------

/// Spustí jeden beh doplnku a prevedie `convert`. Volá sa **už držiac**
/// permit semaforu (concurrency = 2, doc 1267 §5) — permit uvoľní volajúci.
pub async fn run_convert(req: &RunRequest<'_>) -> Result<RunOutcome, HostError> {
    let m = req.manifest;
    let timeout = Duration::from_secs(m.permissions.max_runtime_s.max(1));

    // WI 561 (AC1/AC2): stav izolácie počíta `super::sandbox` (probe raz na
    // proces + latch + verdict z `pre_exec`). Ak je aspoň jedna izolácia
    // dostupná, vytvoríme verdict pipe — dieťa v `pre_exec` ním hlási, či
    // izoláciu SKUTOČNIE vykonalo. Poctivé flagy: rodič pri akomkoľvek
    // nejasnom výsledku (errno, EOF, timeout) zloguje `plugin_sandbox_
    // unavailable` a stiahne flag na false — beh beží ďalej bez izolácie.
    #[cfg(target_os = "linux")]
    let mut verdict_pipe: [libc::c_int; 2] = [-1; 2];
    #[cfg(target_os = "linux")]
    if super::sandbox::network_isolation() || super::sandbox::fs_isolation() {
        // SAFETY: pipe2 do vlastného polia; O_CLOEXEC, aby fd nevliezli
        // do doplnku (aj keby dieťa zabudlo uzavrieť).
        let rc = unsafe { libc::pipe2(verdict_pipe.as_mut_ptr(), libc::O_CLOEXEC) };
        if rc != 0 {
            // Bez pipe nevieme verifikovať vykonanie → nedeklarujeme
            // izoláciu (latch), beh beží ako doteraz.
            let e = unsafe { *libc::__errno_location() };
            tracing::error!(
                code = "plugin_sandbox_unavailable",
                errno = e,
                "doplnky: verdict pipe sa nedá vytvoriť — beh beží bez izolácie, flagy stiahnuté na false"
            );
            super::sandbox::mark_netns_unavailable();
            super::sandbox::mark_fs_unavailable();
        }
    }

    let work = RunDir::new(&m.id).map_err(|e| {
        HostError::new(
            "plugin_failed",
            StatusCode::INTERNAL_SERVER_ERROR,
            format!(
                "pracovný adresár behu sa nedá vytvoriť: {}",
                super::clip(&e.to_string(), 200)
            ),
        )
    })?;

    // Vstupný súbor do pracovného adresára (doplnok dostane iba tieto cesty).
    let input_path = work.path.join(format!("input.{}", req.input_ext));
    std::fs::write(&input_path, req.input).map_err(|e| {
        HostError::new(
            "plugin_failed",
            StatusCode::INTERNAL_SERVER_ERROR,
            format!(
                "vstup sa nepodarilo zapísať: {}",
                super::clip(&e.to_string(), 200)
            ),
        )
    })?;
    let output_path = work.path.join(format!("output.{}", req.to));

    let mut cmd = tokio::process::Command::new(req.binary);
    cmd.current_dir(&work.path);
    cmd.stdin(Stdio::piped());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    cmd.kill_on_drop(true);
    minimal_env(&mut cmd);

    // WI 561: plán sandboxu (unix: `pre_exec` vykoná netns/Landlock a napíše
    // verdict do pipe; ne-linux: Windows job sa rieši po spawn-e).
    #[cfg(target_os = "linux")]
    let verdict_write_fd: Option<libc::c_int> = if verdict_pipe[0] >= 0 {
        Some(verdict_pipe[1])
    } else {
        None
    };
    #[cfg(all(unix, not(target_os = "linux")))]
    let verdict_write_fd: Option<libc::c_int> = None;
    // WI 561 review: fs self-test súbor MIMO pracovný adresár behu — dieťa
    // v `pre_exec` ním dokáže (alebo vyvráti), že Landlock skutočne platí.
    // Guard držíme do konca funkcie (Drop maže v KAŽDEJ vetve — rovnaká
    // doktrína ako RunDir); dieťa ho otvorí v `pre_exec`, skôr než sa
    // execne, takže žiadne preteky s mazaním nie sú.
    #[cfg(target_os = "linux")]
    let selftest_file = if super::sandbox::fs_isolation() {
        match super::sandbox::SelfTestFile::new(&m.id) {
            Some(f) => Some(f),
            None => {
                tracing::warn!(
                    code = "plugin_sandbox_unavailable",
                    "doplnky: self-test súbor sa nedá vytvoriť — Landlock vykonanie nemožné dokázať, fs flag bude stiahnutý"
                );
                None
            }
        }
    } else {
        None
    };
    #[cfg(target_os = "linux")]
    let fs_selftest_path: Option<&Path> = selftest_file.as_ref().map(|f| f.path());
    #[cfg(all(unix, not(target_os = "linux")))]
    let fs_selftest_path: Option<&Path> = None;
    #[cfg(unix)]
    let plan = super::sandbox::SandboxPlan::new(
        req.binary,
        &work.path,
        verdict_write_fd,
        fs_selftest_path,
    );
    #[cfg(unix)]
    configure_child(&mut cmd, m, &plan);
    #[cfg(not(unix))]
    configure_child_windows(&mut cmd, m);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            // Spawn zlyhal — pipe fds uvoľni (žiadny únik pri chybe).
            #[cfg(target_os = "linux")]
            if verdict_pipe[0] >= 0 {
                unsafe {
                    libc::close(verdict_pipe[0]);
                    libc::close(verdict_pipe[1]);
                }
            }
            return Err(HostError::new(
                "plugin_failed",
                StatusCode::INTERNAL_SERVER_ERROR,
                format!(
                    "doplnok sa nedá spustiť: {}",
                    super::clip(&e.to_string(), 200)
                ),
            ));
        }
    };
    let pid = child.id().unwrap_or(0);

    // WI 561 (Windows AC3): spawn prebehol CREATE_SUSPENDED → priradiť do
    // Job Objectu a resume-núť primary thread. Guard držíme do konca behu
    // (Drop = CloseHandle = KILL_ON_JOB_CLOSE pre preživšie procesy).
    #[cfg(windows)]
    let _job_guard = windows_attach_job(&child, m);

    // WI 561: verdict z `pre_exec` dieťaťa. Write-end musí byť zavretý aj v
    // rodičovi (inak pri smrti dieťaťa EOF nepríde); read beží cez
    // `spawn_blocking` (nie na runtime vlákne) s poistným timeoutom —
    // dieťa píše verdict skôr, než sa execne, takže read sa skončí vždy.
    #[cfg(target_os = "linux")]
    {
        if verdict_pipe[0] >= 0 {
            unsafe {
                libc::close(verdict_pipe[1]);
            }
            let want_netns = plan.want_netns;
            let want_landlock = plan.want_landlock;
            if want_netns || want_landlock {
                let read_fd = verdict_pipe[0];
                let verdict = tokio::time::timeout(
                    Duration::from_secs(10),
                    tokio::task::spawn_blocking(move || read_verdict_blocking(read_fd)),
                )
                .await;
                let decoded = match verdict {
                    Ok(Ok(Some(buf))) => Some(super::sandbox::decode_verdict(&buf)),
                    _ => None,
                };
                match decoded {
                    Some(v) => {
                        if want_netns && !v.netns_ok {
                            let note = super::sandbox::verdict_errno_note(v.netns_errno);
                            tracing::error!(
                                code = "plugin_sandbox_unavailable",
                                plugin = %m.id,
                                errno = v.netns_errno,
                                note,
                                "doplnky: sieťová izolácia sa v pre_exec behu nevykonala ({note}) — beh pokračuje bez izolácie (flag network_isolation stiahnutý na false)"
                            );
                            super::sandbox::mark_netns_unavailable();
                        }
                        if want_landlock && !v.landlock_ok {
                            let note = super::sandbox::verdict_errno_note(v.landlock_errno);
                            tracing::error!(
                                code = "plugin_sandbox_unavailable",
                                plugin = %m.id,
                                errno = v.landlock_errno,
                                note,
                                "doplnky: fs izolácia sa v pre_exec behu nevykonala ({note}) — beh pokračuje bez izolácie (flag fs_isolation stiahnutý na false)"
                            );
                            super::sandbox::mark_fs_unavailable();
                        }
                    }
                    None => {
                        // EOF / join chyba / timeout — nevieme, či by izolácia
                        // držala → poctivo stiahneme flagy (dieťa pravdepodobne
                        // zomrelo skôr, než verdict napísalo; konverzácia aj tak
                        // na EOF dopadne vlastnou chybou).
                        let reason = match verdict {
                            Ok(Ok(None)) => "EOF (dieťa zomrelo skôr než verdict)",
                            Ok(Err(_)) => "spawn_blocking join chyba",
                            Err(_) => "timeout 10 s",
                            _ => "neznámy",
                        };
                        tracing::error!(
                            code = "plugin_sandbox_unavailable",
                            plugin = %m.id,
                            reason,
                            "doplnky: verdict sa nedostal ({reason}) — flagy izolácie stiahnuté na false, beh pokračuje"
                        );
                        if want_netns {
                            super::sandbox::mark_netns_unavailable();
                        }
                        if want_landlock {
                            super::sandbox::mark_fs_unavailable();
                        }
                    }
                }
            } else {
                // Latch stiahol flagy medzi vytvorením pipe a stavbou plánu
                // (súbežný beh) — dieťa verdict napísať nebude; read-end len
                // uzavrieme (žiadny únik fd, žiadne oneskorenie).
                unsafe {
                    libc::close(verdict_pipe[0]);
                }
            }
        }
    }

    let stdout = child.stdout.take().expect("stdout piped");
    let stdin = child.stdin.take().expect("stdin piped");
    let stderr = child.stderr.take().expect("stderr piped");

    // stderr: drainujeme priebežne (inak plná rúra zablokuje doplnok), ale
    // ukladáme prvé 64 KiB do zdieľaného buffera — chybové cesty konverzácie
    // (EOF, zlý JSON, strop) k nemu môžu pripojiť **maskovaný** chvost, aby
    // heslo doplnku, ktoré prelialo do logu, neprežilo ani v odpovedi uzla.
    let stderr_buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let stderr_task = {
        let stderr_buf = std::sync::Arc::clone(&stderr_buf);
        tokio::spawn(async move {
            use tokio::io::AsyncReadExt as _;
            let mut reader = tokio::io::BufReader::new(stderr);
            let mut chunk = [0u8; 4096];
            loop {
                match reader.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let mut kept = stderr_buf.lock().unwrap_or_else(|p| p.into_inner());
                        if kept.len() < STDERR_CAP_BYTES {
                            let room = STDERR_CAP_BYTES - kept.len();
                            kept.extend_from_slice(&chunk[..n.min(room)]);
                        }
                    }
                }
            }
        })
    };

    // Maskovaný stderr chvost (prázdny, ak doplnok nic nevypísal).
    let tail = |password: Option<&[u8]>| -> String {
        let kept = stderr_buf.lock().unwrap_or_else(|p| p.into_inner());
        if kept.is_empty() {
            return String::new();
        }
        let masked = mask_secret_bytes(&kept, password);
        format!(" — stderr doplnku: {}", super::clip(&masked, 300))
    };

    let conversation = async {
        let mut reader = tokio::io::BufReader::new(stdout);
        let mut stdin = stdin;

        // (1) initialize {protocol: 1, platform, locale}
        let init = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocol": SUPPORTED_PROTOCOLS[0],
                "platform": req.platform,
                "locale": req.locale
            }
        });
        write_line(&mut stdin, &init)
            .await
            .map_err(|e| e.with_tail(tail(req.password)))?;

        // (2) hello doplnku — musí súhlasiť s manifestom.
        let line = read_line(&mut reader).await?.ok_or_else(|| {
            HostError::new(
                "plugin_failed",
                StatusCode::INTERNAL_SERVER_ERROR,
                format!(
                    "doplnok neskončil initialize odpoveď (EOF na stdout){}",
                    tail(req.password)
                ),
            )
        })?;
        let hello = parse_rpc_response(&line, 1)?;
        check_hello_against_manifest(&hello, m)?;

        // (3) convert {from, to, input_path, output_path, secrets}
        let mut params = json!({
            "from": req.from,
            "to": req.to,
            "input_path": input_path.display().to_string(),
            "output_path": output_path.display().to_string(),
        });
        if let Some(pw) = req.password {
            params["secrets"] = json!({ "password": String::from_utf8_lossy(pw) });
        } else {
            params["secrets"] = json!({});
        }
        let convert = json!({ "jsonrpc": "2.0", "id": 2, "method": "convert", "params": params });
        write_line(&mut stdin, &convert)
            .await
            .map_err(|e| e.with_tail(tail(req.password)))?;

        // (4)+(5) notifikácie progress + výsledok/chyba.
        let mut total_bytes = 0usize;
        let mut lines = 0usize;
        loop {
            let line = read_line(&mut reader)
                .await
                .map_err(|e| e.with_tail(tail(req.password)))?
                .ok_or_else(|| {
                    HostError::new(
                        "plugin_failed",
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!(
                            "doplnok skončil bez odpovede na convert (EOF na stdout){}",
                            tail(req.password)
                        ),
                    )
                })?;
            total_bytes += line.len();
            lines += 1;
            if total_bytes > STDOUT_CAP_BYTES || lines > STDOUT_MAX_LINES {
                return Err(HostError::new(
                    "plugin_failed",
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!(
                        "doplnok prevýšil strop stdout (nekonečný výstup){}",
                        tail(req.password)
                    ),
                ));
            }
            let v: Value = serde_json::from_str(&line).map_err(|_| {
                HostError::new(
                    "plugin_failed",
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!(
                        "doplnok vyslal neplatný JSON na stdout{}",
                        tail(req.password)
                    ),
                )
            })?;
            if v.get("id").and_then(Value::as_i64) == Some(2) {
                // (6) shutdown — doplnok má skončiť s kódom 0.
                let shutdown = json!({ "jsonrpc": "2.0", "method": "shutdown" });
                let _ = write_line(&mut stdin, &shutdown).await;
                let _ = stdin.shutdown().await;
                drop(stdin);
                return Ok(v);
            }
            // Notifikácia (progress …) — nepotrebuje odpoveď.
        }
    };

    let response = match tokio::time::timeout(timeout, conversation).await {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => {
            kill_process_group(pid);
            // Exit status doplnku prikladáme k chybe (diagnostika: signál 9
            // = niekto zabil, 1 = doplnok sam, atď.).
            let status = child.wait().await.ok();
            // Krátke oneskorenje, nech stderr drain task stihne nazbierať
            // chvost skôr, než ho maskovaný pripojíme.
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            let tail = tail(req.password);
            let status_part = match status {
                Some(st) => format!(" (exit: {st})"),
                None => String::new(),
            };
            return Err(e.with_tail(format!("{status_part}{tail}")));
        }
        Err(_) => {
            // Timeout max_runtime_s → kill celej skupiny (doc 1267 §5).
            kill_process_group(pid);
            let _ = child.wait().await;
            return Err(HostError::new(
                "plugin_timeout",
                StatusCode::GATEWAY_TIMEOUT,
                format!(
                    "doplnok `{}` prekročil limit `max_runtime_s = {}` — procesová skupina bola zabitá",
                    m.id, m.permissions.max_runtime_s
                ),
            ));
        }
    };

    // JSON-RPC chyba doplnku?
    if let Some(err) = response.get("error") {
        let reason = err
            .get("data")
            .and_then(|d| d.get("reason"))
            .and_then(Value::as_str)
            .unwrap_or("internal");
        let detail = err.get("message").and_then(Value::as_str).unwrap_or("");
        kill_process_group(pid);
        let _ = child.wait().await;
        return Err(match reason {
            "wrong_secret" => HostError::new(
                "plugin_wrong_secret",
                StatusCode::BAD_REQUEST,
                format!(
                    "doplnok `{}` odmieta zadané heslo ({})",
                    m.id,
                    super::clip(detail, 200)
                ),
            ),
            // unsupported_input / corrupt_input / internal — zoznam kódov
            // D-64 nemá samostatný kód pre každú reason hodnotu; všetky
            // tri → `plugin_failed`, reason patrí do správy.
            other => HostError::new(
                "plugin_failed",
                StatusCode::INTERNAL_SERVER_ERROR,
                format!(
                    "doplnok `{}` hlási chybu ({other}): {}",
                    m.id,
                    super::clip(detail, 300)
                ),
            ),
        });
    }

    let result = response.get("result").ok_or_else(|| {
        HostError::new(
            "plugin_failed",
            StatusCode::INTERNAL_SERVER_ERROR,
            "odpoveď doplnku nemá ani `result`, ani `error`",
        )
    })?;
    let ok = result.get("ok").and_then(Value::as_bool).unwrap_or(false);
    if !ok {
        kill_process_group(pid);
        let _ = child.wait().await;
        return Err(HostError::new(
            "plugin_failed",
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("doplnok `{}` vrátil `ok: false`", m.id),
        ));
    }

    let warnings = result
        .get("warnings")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    // Výstupný súbor: musí ležať v pracovnom adresári behu (doplnok nesmie
    // donútiť uzol čítať ľubovoľnú cestu) a nesmie prevýšiť max_output_mb.
    let reported = result
        .get("output_path")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            HostError::new(
                "plugin_failed",
                StatusCode::INTERNAL_SERVER_ERROR,
                "výsledok doplnku neobsahuje `output_path`",
            )
        })?;
    let reported_path = Path::new(reported);
    let resolved = if reported_path.is_absolute() {
        reported_path.to_path_buf()
    } else {
        work.path.join(reported_path)
    };
    if !resolved.starts_with(&work.path) {
        return Err(HostError::new(
            "plugin_output_invalid",
            StatusCode::INTERNAL_SERVER_ERROR,
            "doplnok vrátil výstupný súbor mimo pracovného adresára behu",
        ));
    }
    let final_path: &Path = if resolved.exists() {
        &resolved
    } else {
        &output_path
    };
    let cap = m.permissions.max_output_mb.saturating_mul(1024 * 1024);
    let meta = std::fs::metadata(final_path).map_err(|_| {
        HostError::new(
            "plugin_output_invalid",
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("doplnok `{}` nevytvoril výstupný súbor", m.id),
        )
    })?;
    if meta.len() > cap {
        return Err(HostError::new(
            "plugin_output_invalid",
            StatusCode::INTERNAL_SERVER_ERROR,
            format!(
                "výstup doplnku `{}` má {} B, limit je `max_output_mb = {}`",
                m.id,
                meta.len(),
                m.permissions.max_output_mb
            ),
        ));
    }
    let output = std::fs::read(final_path).map_err(|e| {
        HostError::new(
            "plugin_output_invalid",
            StatusCode::INTERNAL_SERVER_ERROR,
            format!(
                "výstupný súbor sa nedá prečítať: {}",
                super::clip(&e.to_string(), 200)
            ),
        )
    })?;

    // Exit code po shutdown (doc 1267 §4: doplnok končí s kódom 0).
    match tokio::time::timeout(SHUTDOWN_TIMEOUT, child.wait()).await {
        Ok(Ok(status)) if status.success() => {}
        Ok(Ok(status)) => {
            let _ = stderr_task.await;
            let stderr_tail = {
                let kept = stderr_buf.lock().unwrap_or_else(|p| p.into_inner());
                mask_secret_bytes(&kept, req.password)
            };
            return Err(HostError::new(
                "plugin_failed",
                StatusCode::INTERNAL_SERVER_ERROR,
                format!(
                    "doplnok `{}` po shutdown skončil s kódom {status:?} (stderr: {})",
                    m.id,
                    super::clip(&stderr_tail, 300)
                ),
            ));
        }
        Ok(Err(e)) => {
            return Err(HostError::new(
                "plugin_failed",
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("exit status doplnku sa nedá zistiť: {}", super::clip(&e.to_string(), 200)),
            ));
        }
        Err(_) => {
            kill_process_group(pid);
            let _ = child.wait().await;
            return Err(HostError::new(
                "plugin_failed",
                StatusCode::INTERNAL_SERVER_ERROR,
                format!(
                    "doplnok `{}` neskončil do {SHUTDOWN_TIMEOUT:?} po shutdown{}",
                    m.id,
                    tail(req.password)
                ),
            ));
        }
    }

    let _ = stderr_task.await;
    let stderr_tail = {
        let kept = stderr_buf.lock().unwrap_or_else(|p| p.into_inner());
        mask_secret_bytes(&kept, req.password)
    };
    // `work` dropne v každej vetve (doc 1267 §5).
    Ok(RunOutcome {
        output,
        warnings,
        stderr_tail,
    })
}

async fn write_line<W>(writer: &mut W, value: &Value) -> Result<(), HostError>
where
    W: AsyncWriteExt + Unpin,
{
    let mut line = serde_json::to_vec(value).map_err(|e| {
        HostError::new(
            "plugin_failed",
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("{e}"),
        )
    })?;
    line.push(b'\n');
    writer.write_all(&line).await.map_err(|e| {
        HostError::new(
            "plugin_failed",
            StatusCode::INTERNAL_SERVER_ERROR,
            format!(
                "doplnok nečíta stdin (zrejme padol): {}",
                super::clip(&e.to_string(), 200)
            ),
        )
    })?;
    writer.flush().await.map_err(|e| {
        HostError::new(
            "plugin_failed",
            StatusCode::INTERNAL_SERVER_ERROR,
            format!(
                "doplnok nečíta stdin: {}",
                super::clip(&e.to_string(), 200)
            ),
        )
    })
}

async fn read_line<R>(reader: &mut tokio::io::BufReader<R>) -> Result<Option<String>, HostError>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut line = String::new();
    let n = reader.read_line(&mut line).await.map_err(|e| {
        HostError::new(
            "plugin_failed",
            StatusCode::INTERNAL_SERVER_ERROR,
            format!(
                "stdout doplnku sa nedá čítať: {}",
                super::clip(&e.to_string(), 200)
            ),
        )
    })?;
    Ok(if n == 0 { None } else { Some(line) })
}

/// Odpoveď na request `id` — JSON-RPC 2.0 tvar.
fn parse_rpc_response(line: &str, expected_id: i64) -> Result<Value, HostError> {
    let v: Value = serde_json::from_str(line).map_err(|_| {
        HostError::new(
            "plugin_failed",
            StatusCode::INTERNAL_SERVER_ERROR,
            "doplnok vyslal neplatný JSON na stdout",
        )
    })?;
    if v.get("id").and_then(Value::as_i64) != Some(expected_id) {
        return Err(HostError::new(
            "plugin_failed",
            StatusCode::INTERNAL_SERVER_ERROR,
            format!(
                "doplnok odpovedal na iný request (očakávaný id {expected_id})"
            ),
        ));
    }
    if v.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(HostError::new(
            "plugin_manifest_mismatch",
            StatusCode::INTERNAL_SERVER_ERROR,
            "doplnok neovláda JSON-RPC 2.0 (`jsonrpc: \"2.0\"` chýba)",
        ));
    }
    Ok(v)
}

/// Normalizácia `provides` na porovnateľné trojice+secret (pole v JSON
/// môže mať iné poradie kľúčov; `needs_secret: null` == chýbajúci kľúč).
fn provides_key(p: &Value) -> (String, String, String, Option<String>) {
    (
        p.get("kind").and_then(Value::as_str).unwrap_or("").to_string(),
        p.get("from").and_then(Value::as_str).unwrap_or("").to_string(),
        p.get("to").and_then(Value::as_str).unwrap_or("").to_string(),
        p.get("needs_secret")
            .filter(|v| !v.is_null())
            .and_then(Value::as_str)
            .map(str::to_string),
    )
}

/// Hello musí súhlasiť s manifestom (doc 1267 §4, správa 2).
fn check_hello_against_manifest(hello: &Value, m: &PluginManifest) -> Result<(), HostError> {
    let result = hello.get("result").ok_or_else(|| {
        HostError::new(
            "plugin_manifest_mismatch",
            StatusCode::INTERNAL_SERVER_ERROR,
            "initialize odpoveď doplnku neobsahuje `result`",
        )
    })?;
    let proto = result.get("protocol").and_then(Value::as_i64);
    if proto != Some(SUPPORTED_PROTOCOLS[0]) {
        return Err(HostError::new(
            "plugin_manifest_mismatch",
            StatusCode::INTERNAL_SERVER_ERROR,
            format!(
                "doplnok `{}` deklaruje v hello protokol {proto:?}, manifest aj uzol {:?}",
                m.id, SUPPORTED_PROTOCOLS
            ),
        ));
    }
    if result.get("plugin_id").and_then(Value::as_str) != Some(m.id.as_str()) {
        return Err(HostError::new(
            "plugin_manifest_mismatch",
            StatusCode::INTERNAL_SERVER_ERROR,
            format!(
                "doplnok hlási plugin_id {:?}, manifest `{}`",
                result.get("plugin_id"),
                m.id
            ),
        ));
    }
    if result.get("version").and_then(Value::as_str) != Some(m.version.as_str()) {
        return Err(HostError::new(
            "plugin_manifest_mismatch",
            StatusCode::INTERNAL_SERVER_ERROR,
            format!(
                "doplnok hlási verziu {:?}, manifest `{}`",
                result.get("version"),
                m.version
            ),
        ));
    }
    let hello_provides: Vec<(String, String, String, Option<String>)> = result
        .get("provides")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().map(provides_key).collect())
        .unwrap_or_default();
    let manifest_provides: Vec<(String, String, String, Option<String>)> = m
        .provides
        .iter()
        .map(|p| {
            (
                p.kind.clone(),
                p.from.clone(),
                p.to.clone(),
                p.needs_secret.clone(),
            )
        })
        .collect();
    if hello_provides != manifest_provides {
        return Err(HostError::new(
            "plugin_manifest_mismatch",
            StatusCode::INTERNAL_SERVER_ERROR,
            format!(
                "doplnok `{}` hlási iné `provides` než manifest (hello: {hello_provides:?}, manifest: {manifest_provides:?})",
                m.id
            ),
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Windows (AC3, WI 561 / F21-B2) — best-effort; uzly sú Linux, kód je
// compilable a zdokumentovaný, na tomto hosťovi sa nedá otestovať
// (cross-target std offline nedostupný). Počítaná časť limitov
// (`sandbox::windows_job_limits`) je unit-testovateľná všade.
// ---------------------------------------------------------------------------

/// Windows: spawn **suspended** (+ bez konzolového okna) — do momentu
/// resume (po assign do jobu, viď [`windows_attach_job`]) nebeží žiadny
/// kód doplnku, takže Job Object stíha všetko (žiadne dieťa neutečie skôr,
/// než job existuje).
#[cfg(not(unix))]
fn configure_child_windows(cmd: &mut tokio::process::Command, _m: &PluginManifest) {
    use std::os::windows::process::CommandExt as _;
    const CREATE_SUSPENDED: u32 = 0x0000_0004;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.as_std_mut()
        .creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW);
}

/// Windows (AC3): po spawn-e priradiť proces do Job Objectu
/// (pamäťový limit z `max_memory_mb` + `KILL_ON_JOB_CLOSE`, **bez**
/// breakaway — deti nemôžu utiecť a zaniknú s jobom) a resume-núť primary
/// thread. Best-effort: zlyhanie čohokoľvek iba hlasno zloguje
/// (`plugin_sandbox_unavailable`), beh beží ďalej — rovnaká doktrína ako
/// pri `unshare`/Landlock probe. Vracia `Some(job)` len keď assign prebehol
/// (guard držíme do konca behu; Drop = CloseHandle = kill-on-close).
#[cfg(windows)]
fn windows_attach_job(
    child: &tokio::process::Child,
    m: &PluginManifest,
) -> Option<super::sandbox::win_job::Job> {
    let Some(pid) = child.id() else {
        return None;
    };
    let limits = super::sandbox::windows_job_limits(m.permissions.max_memory_mb);
    let job = match super::sandbox::win_job::Job::new(&limits) {
        Ok(j) => j,
        Err(e) => {
            tracing::error!(
                code = "plugin_sandbox_unavailable",
                pid,
                error = %e,
                "doplnky: Job Object sa nedá vytvoriť — beh beží bez job limitov (Windows vetva best-effort)"
            );
            return None;
        }
    };
    let assigned = job.assign_pid(pid);
    // Resume aj pri zlyhaní assign — inak by proces zostal suspendnutý naveky
    // (timeout behu ho zabije, ale bez dôvodu).
    if let Err(e) = job.resume_primary_thread(pid) {
        tracing::error!(
            code = "plugin_sandbox_unavailable",
            pid,
            error = %e,
            "doplnky: primary thread sa nedá resume — doplnok zostáva suspendnutý (timeout behu ho zabije)"
        );
    }
    match assigned {
        Ok(()) => Some(job),
        Err(e) => {
            tracing::error!(
                code = "plugin_sandbox_unavailable",
                pid,
                error = %e,
                "doplnky: proces sa nedá priradiť do Job Objectu — beh beží bez job limitov (Windows vetva best-effort)"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::package::Provides;

    fn test_manifest() -> PluginManifest {
        PluginManifest {
            id: "sk.myhood.t".into(),
            name: "T".into(),
            version: "1.0.0".into(),
            author: "MyHood".into(),
            license: "MIT".into(),
            source_url: None,
            protocol: 1,
            provides: vec![Provides {
                kind: "converter".into(),
                from: "csv".into(),
                to: "mmb".into(),
                needs_secret: None,
            }],
            permissions: Default::default(),
            binaries: Default::default(),
        }
    }

    #[test]
    fn wi555_mask_secret_replaces_all_occurrences() {
        let raw = b"start password=heslo123 middle heslo123 end";
        let masked = mask_secret_bytes(raw, Some(b"heslo123"));
        assert!(!masked.contains("heslo123"));
        assert_eq!(masked.matches("[REDACTED]").count(), 2);
        assert!(masked.contains("start"));
    }

    #[test]
    fn wi555_mask_secret_truncates_at_64kib() {
        let raw = vec![b'x'; 100 * 1024];
        let masked = mask_secret_bytes(&raw, None);
        assert!(masked.contains("strhnuté"));
        let body_len = masked.len() - "… (strhnuté na 64 KiB)".len();
        assert_eq!(body_len, STDERR_CAP_BYTES);
    }

    #[test]
    fn wi555_mask_secret_no_password_noop() {
        let raw = b"clean log line";
        assert_eq!(mask_secret_bytes(raw, None), "clean log line");
        assert_eq!(mask_secret_bytes(raw, Some(b"")), "clean log line");
    }

    #[test]
    fn wi555_hello_mismatch_detection() {
        let m = test_manifest();
        let good = json!({
            "jsonrpc": "2.0", "id": 1,
            "result": {
                "protocol": 1, "plugin_id": "sk.myhood.t", "version": "1.0.0",
                "provides": [{"kind": "converter", "from": "csv", "to": "mmb"}]
            }
        });
        assert!(check_hello_against_manifest(&good, &m).is_ok());

        let wrong_proto = json!({
            "jsonrpc": "2.0", "id": 1,
            "result": { "protocol": 99, "plugin_id": "sk.myhood.t", "version": "1.0.0", "provides": [] }
        });
        let err = check_hello_against_manifest(&wrong_proto, &m).unwrap_err();
        assert_eq!(err.code, "plugin_manifest_mismatch");

        let wrong_id = json!({
            "jsonrpc": "2.0", "id": 1,
            "result": { "protocol": 1, "plugin_id": "ine", "version": "1.0.0", "provides": [] }
        });
        assert_eq!(
            check_hello_against_manifest(&wrong_id, &m).unwrap_err().code,
            "plugin_manifest_mismatch"
        );

        let wrong_provides = json!({
            "jsonrpc": "2.0", "id": 1,
            "result": {
                "protocol": 1, "plugin_id": "sk.myhood.t", "version": "1.0.0",
                "provides": [{"kind": "converter", "from": "ofx", "to": "mmb"}]
            }
        });
        assert_eq!(
            check_hello_against_manifest(&wrong_provides, &m).unwrap_err().code,
            "plugin_manifest_mismatch"
        );
    }

    #[test]
    fn wi555_provides_normalization_null_eq_missing() {
        let a = json!({"kind": "converter", "from": "csv", "to": "mmb", "needs_secret": null});
        let b = json!({"kind": "converter", "from": "csv", "to": "mmb"});
        assert_eq!(provides_key(&a), provides_key(&b));
    }

    /// **WI 561:** verdict pipe end-to-end — dieťa v `pre_exec` napíše
    /// verdict (aj pri zlyhaní unshare), rodič ho prečíta a dekóduje. Test
    /// netvrdí kernel feature (na tomto hosťovi netns vracia EPERM), len
    /// že protokol funguje a verdict sedí so skutočnou dostupnosťou netns v
    /// prostredí.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn wi561_verdict_pipe_end_to_end() {
        let mut pipe = [-1i32; 2];
        // SAFETY: pipe2 do vlastného poľa; O_CLOEXEC, aby fd nevliezol
        // do spawnnutého programu.
        let rc = unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) };
        assert_eq!(rc, 0, "pipe2 zlyhalo");

        // Plán s VYNÚTENÝM pokusom o netns (nezávisle od probe latch-u —
        // pole sú pub, test simuluje prostredie s dostupnou izoláciou).
        let plan = super::super::sandbox::SandboxPlan {
            want_netns: true,
            want_landlock: false,
            landlock_attr_size: 0,
            binary: std::ffi::CString::new("/bin/true").unwrap(),
            work_dir: std::ffi::CString::new("/tmp").unwrap(),
            verdict_write_fd: Some(pipe[1]),
            fs_selftest_path: None,
        };
        let mut cmd = tokio::process::Command::new("/bin/true");
        cmd.stdin(Stdio::null());
        cmd.stdout(Stdio::null());
        cmd.stderr(Stdio::null());
        configure_child(&mut cmd, &test_manifest(), &plan);
        let mut child = cmd.spawn().expect("spawn /bin/true");

        // Rodič uzavrie write-end (inak by pri smrti dieťaťa EOF nepršiel).
        unsafe {
            libc::close(pipe[1]);
        }
        let read_fd = pipe[0];
        let verdict = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            tokio::task::spawn_blocking(move || read_verdict_blocking(read_fd)),
        )
        .await
        .expect("verdict timeout — pipe protokol zlyhal")
        .expect("join chyba");
        let buf = verdict.expect("verdict musel prísť (dieťa píše pred execom)");
        let v = super::super::sandbox::decode_verdict(&buf);
        let _ = child.wait().await;

        // Verdict musí sedieť so skutočnou dostupnosťou CLONE_NEWNET tohto
        // prostredia (probe beží raz na proces; latch v tomto teste nie je
        // dotknutý — mark_* nevoláme).
        let probe_available = super::super::sandbox::network_isolation();
        assert_eq!(
            v.netns_ok, probe_available,
            "verdict netns_ok={} sa nezhoduje s probe {} (errno={})",
            v.netns_ok, probe_available, v.netns_errno
        );
        if !v.netns_ok {
            assert_ne!(v.netns_errno, 0, "zlyhanie bez errno?");
        }
        // Landlock neželaný → bit musí byť prázdny.
        assert!(!v.landlock_ok, "landlock bit nesmie svietiť (nežiadaný)");
    }

    /// **WI 561 review:** `want_landlock` vetva pre_exec + self-test None
    /// downgrade. Na hostiteľoch bez Landlocku (ENOSYS — tento development
    /// host) `apply_landlock_in_child` zlyhá na create_ruleset → bit dole +
    /// errno; na hostiteľoch S Landlockom restrict_self prejde, ale self-test
    /// súbor chýba (None) → `SELFTEST_FS_NO_PATH` → bit tiež dole (vykonanie
    /// nemožné dokázať → poctivo nedeklarujeme). Obe hosty musia dodať
    /// verdict bez hang-u a bit ⟺ errno == 0.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn wi561_verdict_pipe_landlock_downgrade_without_selftest_file() {
        let mut pipe = [-1i32; 2];
        let rc = unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) };
        assert_eq!(rc, 0, "pipe2 zlyhalo");

        // Pracovný adresár behu: čerstvý prázdny podadresár (self-test súbor
        // by mimo neho — tu None).
        let work = std::env::temp_dir().join(format!("myhsn-wi561-ut-work-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(&work).unwrap();

        let plan = super::super::sandbox::SandboxPlan {
            want_netns: false,
            want_landlock: true,
            landlock_attr_size: 16,
            binary: std::ffi::CString::new("/bin/true").unwrap(),
            work_dir: std::ffi::CString::new(work.to_str().unwrap()).unwrap(),
            verdict_write_fd: Some(pipe[1]),
            fs_selftest_path: None,
        };
        let mut cmd = tokio::process::Command::new("/bin/true");
        cmd.stdin(Stdio::null());
        cmd.stdout(Stdio::null());
        cmd.stderr(Stdio::null());
        configure_child(&mut cmd, &test_manifest(), &plan);
        let mut child = cmd.spawn().expect("spawn /bin/true");

        unsafe {
            libc::close(pipe[1]);
        }
        let read_fd = pipe[0];
        let verdict = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            tokio::task::spawn_blocking(move || read_verdict_blocking(read_fd)),
        )
        .await
        .expect("verdict timeout")
        .expect("join chyba");
        let buf = verdict.expect("verdict musel prísť");
        let v = super::super::sandbox::decode_verdict(&buf);
        let _ = child.wait().await;
        let _ = std::fs::remove_dir_all(&work);

        // Bez self-test súboru LZE landlock bit nevyhlásiť (konštantná
        // poctivosť): bit dole + menovaný errno (ENOSYS bez Landlocku alebo
        // SELFTEST_FS_NO_PATH s Landlockom).
        assert!(!v.landlock_ok, "bez self-test súboru sa izolácia nedeklaruje");
        assert_ne!(v.landlock_errno, 0, "downgrade musí niesť diagnostický errno");
        assert!(
            v.landlock_errno == libc::ENOSYS
                || v.landlock_errno == super::super::sandbox::SELFTEST_FS_NO_PATH,
            "neočakávaný errno {}: verdict musí niesť ENOSYS (bez Landlocku) alebo SELFTEST_FS_NO_PATH",
            v.landlock_errno
        );
        // netns neželaný → bit prázdny, errno 0.
        assert!(!v.netns_ok && v.netns_errno == 0);
    }
}