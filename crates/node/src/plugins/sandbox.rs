//! **WI 561 (F21-B2, doc 1267 §5):** tvrdší sandbox doplnkov — jeden zdroj
//! pravdy pre stav izolácie (D-37), ktorý konzumujú [`super::host`] (spawn
//! behu) a `GET /plugins` (aditívne flagy kontraktu, D-69).
//!
//! # Tri mechanizmy, tri vetvy
//!
//! 1. **Sieť — `unshare(CLONE_NEWNET)` (AC1, Linux):** beh doplnku prebehne
//!    v novom network namespace, kde nie sú žiadne rozhrania (ani `lo`) —
//!    nulová konektivita. `pre_exec` dieťaťa je single-threaded, čo `unshare`
//!    vyžaduje; žiadna závislosť na bwrap. Ak jadro/povolenia nedovolia
//!    (EPERM — napr. kontajner bez CAP_SYS_ADMIN alebo so seccomp filtrom,
//!    ENOSYS, odmietnutie seccomp), uzol to **hlasno zaloguje** a beh beží
//!    ďalej **bez** izolácie; flag `network_isolation=false` povie FE vetu
//!    z doc 1267 §7.
//! 2. **Súbory — Landlock (AC2, Linux ≥ 5.13 + LSM):** ruleset v `pre_exec`
//!    dieťaťa **pred** exec: čítať smie iba binárka doplnku + vstup (vstupy
//!    ležia v pracovnom adresári behu), písať smie iba pracovný adresár
//!    behu. Bez Landlocku (ENOSYS/EOPNOTSUPP/EINVAL na všetky ABI) fallback
//!    ako doteraz + flag `fs_isolation=false`.
//!
//!    **`no_new_privs` (director override, WI 561 review):** `restrict_self`
//!    vyžaduje nnp alebo CAP_SYS_ADMIN — `pre_exec` dieťa staví
//!    `PR_SET_NO_NEW_PRIVS` **raz, pred obomi enchmi** (štandardný landlock
//!    postup; netns vetvu nnp netreba, no je pre ňu neškodné). Bez nnp by
//!    na neprivilegovaných uzloch restrict_self vrátilo EPERM a fs izolácia
//!    by nebola vykonateľná. Po stave nnp platí continue poctivá degradácia:
//!    ak restrict_self (alebo self-test) zlyhá → `fs_isolation=false`,
//!    **nikdy nie true**.
//!
//!    **BLOCKER-2c (director #6943) — deletion bypass:** pôvodná maska
//!    `handled_access_fs` (ABI-1 subset `0x18F`) nenášala `REMOVE_FILE` /
//!    `REMOVE_DIR` → mazanie mimo pracovného adresára behu Landlockom
//!    nesprostredkované (unlinked cez DAC). Teraz sú **všetky zápisové
//!    práva, ktoré jadro pozná, handled** (`ll_handled_for_abi` — maskované
//!    podľa zisteného ABI: REFER ≥ 2, TRUNCATE ≥ 3, IOCTL_DEV ≥ 5) a **plná
//!    write+delete+create sada sa udeľuje iba pravidlu pracovného adresára
//!    behu** (`ll_run_dir_rule_for_abi`). Pravidlá knižnicových adresárov
//!    (`LL_RULE_LIB_DIR`) ostávajú read+execute **bez** write/delete/create
//!    (invariant z M3 review rozšírený o všetky nové práva).
//!
//!    **MAJOR-1 (director #6943) — fd sweep:** zdedené fd z uzla = bypass
//!    vektor (doplnok by cez ne mohol obísť netns/Landlock). `pre_exec`
//!    dieťa **pred** enforcementom zavrie všetky fd ≥ 3 okrem verdict pipe
//!    fd ([`sweep_inherited_fds`]): `close_range` (jadro ≥ 5.9) alebo
//!    fallback slučka cez `/proc/self/fd` (ENOSYS — staré jadro / seccomp).
//!    0/1/2 prežijú (NDJSON), verdict fd je explicitne zachovaný. Jediné
//!    fd ≥ 3, ktoré po exec ostáva, je vlastný binár doplnku (otvorený
//!    exec mechanizmom — legítimo, povolené `LL_RULE_BINARY`).
//! 3. **Windows — Job Object (AC3):** limit pamäte (`PROCESS_MEMORY` +
//!    `JOB_MEMORY` z `max_memory_mb`), `KILL_ON_JOB_CLOSE`, **bez**
//!    breakaway (`JOB_OBJECT_LIMIT_BREAKAWAY_OK` ani
//!    `JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK` nastavnené nie sú → deti
//!    nemôžu utiecť z jobu a KILL_ON_JOB_CLOSE ich zabije spolu s jobom —
//!    tak sa na Windows interpretuje „žiadne child processes"). Spawn je
//!    `CREATE_SUSPENDED`, assign do jobu, až potom resume.
//!
//! # Doktrína poctivého ubúdania (degrade-honesty)
//!
//! Uzol **nikdy netvrdí izoláciu, ktorú nemá**. Flagy vznikajú z probe
//! (raz na proces, `OnceLock` — nie per beh) a ** jednosmerne sa stiahnu**
//! (`AtomicBool` latch), ak vykonávanie v konkrétnom behu zlyhá
//! (`plugin_sandbox_unavailable` — D-64 menovaný kód v logu; nie je to kód
//! API obálky, 16 kódov doc 1267 §6 zostáva nedotknutých, FE sa dozvie cez
//! flagy). Verdict o vykonaní behu prichádza z `pre_exec` dieťaťa pipe-om
//! (bajty verdict + errno), aby flag odrážal **skutočnosť tohto behu**, nie
//! len možnosť jadra.
//!
//! # Landlock ABI (prečo surové syscalls)
//!
//! Crate `landlock` nie je v `Cargo.lock` a `rustix` 1.x landlock modul
//! nemá — pridávať sieťovou dependenciu kvôli jednému rulesetu by lámal
//! offline `--locked` buildy. Používajú sa proto surové syscalls cez
//! `libc::syscall` (`SYS_landlock_create_ruleset` / `_add_rule` /
//! `_restrict_self` — konštanty sú v libc pre linux gnu ciele).
//!
//! **Dvojkrokový probe (2c — director #6943):** (1) `landlock_create_ruleset`
//! s flagom `LANDLOCK_CREATE_RULESET_VERSION` vráti **číslo ABI verzie**
//! (kladné, nie fd) — z neho sa maskuje `handled_access_fs`
//! (`ll_handled_for_abi`: REFER ≥ 2, TRUNCATE ≥ 3, IOCTL_DEV ≥ 5).
//! (2) Probe veľkostí attr (16 B = ABI ≥ 2, 8 B = ABI 1, 4 B = najstarší
//! layout), od najnovšej — prvá, ktorá vráti fd, vyhráva; fd sa hneď zavrie
//! (probe nemá vedľajšie účinky — obmedzuje až `restrict_self`, ktoré volá
//! iba dieťa v `pre_exec`).
//!
//! Migrácia: **žiadna** — flagy sú runtime výsledky probeov, nie
//! perzistentný stav (karta WI 561 to výslovne preferuje).

use std::ffi::{CStr, CString};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

// ---------------------------------------------------------------------------
// Landlock uapi konštanty (include/uapi/linux/landlock.h; subset ABI v1)
// ---------------------------------------------------------------------------

/// `LANDLOCK_ACCESS_FS_EXECUTE` — exec súboru.
#[cfg(target_os = "linux")]
const LL_EXECUTE: u64 = 1 << 0;
/// `LANDLOCK_ACCESS_FS_WRITE_FILE` — open na zápis.
#[cfg(target_os = "linux")]
const LL_WRITE_FILE: u64 = 1 << 1;
/// `LANDLOCK_ACCESS_FS_READ_FILE` — open na čítanie.
#[cfg(target_os = "linux")]
const LL_READ_FILE: u64 = 1 << 2;
/// `LANDLOCK_ACCESS_FS_READ_DIR` — open/list adresára.
#[cfg(target_os = "linux")]
const LL_READ_DIR: u64 = 1 << 3;
/// `LANDLOCK_ACCESS_FS_MAKE_DIR` — create adresára (v pracovnom adresári).
#[cfg(target_os = "linux")]
const LL_MAKE_DIR: u64 = 1 << 7;
/// `LANDLOCK_ACCESS_FS_MAKE_REG` — create regular file (výstup doplnku).
#[cfg(target_os = "linux")]
const LL_MAKE_REG: u64 = 1 << 8;
/// `LANDLOCK_ACCESS_FS_REMOVE_DIR` — rmdir / rename adresára (**2c**).
#[cfg(target_os = "linux")]
const LL_REMOVE_DIR: u64 = 1 << 4;
/// `LANDLOCK_ACCESS_FS_REMOVE_FILE` — unlink / rename súboru (**2c**).
#[cfg(target_os = "linux")]
const LL_REMOVE_FILE: u64 = 1 << 5;
/// `LANDLOCK_ACCESS_FS_MAKE_CHAR` — create char device (2c create set).
#[cfg(target_os = "linux")]
const LL_MAKE_CHAR: u64 = 1 << 6;
/// `LANDLOCK_ACCESS_FS_MAKE_SOCK` — create UNIX socket (2c create set).
#[cfg(target_os = "linux")]
const LL_MAKE_SOCK: u64 = 1 << 9;
/// `LANDLOCK_ACCESS_FS_MAKE_FIFO` — create pomenovaná rúra (2c create set).
#[cfg(target_os = "linux")]
const LL_MAKE_FIFO: u64 = 1 << 10;
/// `LANDLOCK_ACCESS_FS_MAKE_BLOCK` — create block device (2c create set).
#[cfg(target_os = "linux")]
const LL_MAKE_BLOCK: u64 = 1 << 11;
/// `LANDLOCK_ACCESS_FS_MAKE_SYM` — create symlink (2c create set).
#[cfg(target_os = "linux")]
const LL_MAKE_SYM: u64 = 1 << 12;
/// `LANDLOCK_ACCESS_FS_REFER` — link/rename naprieč hierarchiami (ABI ≥ 2).
#[cfg(target_os = "linux")]
const LL_REFER: u64 = 1 << 13;
/// `LANDLOCK_ACCESS_FS_TRUNCATE` — truncate súboru (ABI ≥ 3).
#[cfg(target_os = "linux")]
const LL_TRUNCATE: u64 = 1 << 14;
/// `LANDLOCK_ACCESS_FS_IOCTL_DEV` — ioctl na zariadení (ABI ≥ 5). Bit nie
/// je v starších uapi hlavičkách — mapa directora #6943, gated ABI probe-om.
#[cfg(target_os = "linux")]
const LL_IOCTL_DEV: u64 = 1 << 15;

/// Základné práva ABI 1 (bit 0–12) — jadro 5.13+ (director #6943: **všetky
/// zápisové práva, ktoré jadro pozná, sú handled** — maskované podľa ABI).
#[cfg(target_os = "linux")]
const LL_RIGHTS_ABI1: u64 = LL_EXECUTE | LL_WRITE_FILE | LL_READ_FILE | LL_READ_DIR
    | LL_REMOVE_DIR | LL_REMOVE_FILE | LL_MAKE_CHAR | LL_MAKE_DIR | LL_MAKE_REG
    | LL_MAKE_SOCK | LL_MAKE_FIFO | LL_MAKE_BLOCK | LL_MAKE_SYM;

/// **WI 561 BLOCKER-2c (director #6943):** `handled_access_fs` maska podľa
/// zisteného ABI — všetky zápisové práva jadra sú HANDLED (deny-by-default),
/// gated minimálnym ABI každého práva: REFER (ABI ≥ 2), TRUNCATE (ABI ≥ 3),
/// IOCTL_DEV (ABI ≥ 5). Mimo run-dir tak unlink/rmdir/create/truncate sa
/// odmietajú Landlockom (nie len DAC gate-om) — 2c diera je zacaná.
///
/// Starý dizajn (ABI-1 subset 0x18F, REFER/TRUNCATE nenášené) bol presne
/// tá diera: REMOVE_FILE/REMOVE_DIR handled neboli → mazanie mimo run-dir
/// Landlockom nesprostredkované.
#[cfg(target_os = "linux")]
const fn ll_handled_for_abi(abi: u32) -> u64 {
    let mut m = LL_RIGHTS_ABI1;
    if abi >= 2 {
        m |= LL_REFER;
    }
    if abi >= 3 {
        m |= LL_TRUNCATE;
    }
    if abi >= 5 {
        m |= LL_IOCTL_DEV;
    }
    m
}

/// **WI 561 BLOCKER-2c (director #6943):** pravidlo pracovného adresára behu
/// s **plnou write+delete+create sadou** („v run-dir ich povoliť, mimo nie")
/// plus čítanie. TRUNCATE je gated podľa ABI (≥ 3), lebo práva pravidla musia
/// byť podmnožinou handled masky (inak `add_rule` vráti EINVAL). REFER a
/// IOCTL_DEV sú handled, ale nedelujú sa — cross-hierarchický rename/link a
/// device ioctl v run-dir nie sú potrebné (konzervatívne). EXECUTE ostáva
/// mimo, rovnako ako predtým (binárka doplnku má vlastné pravidlo).
#[cfg(target_os = "linux")]
const fn ll_run_dir_rule_for_abi(abi: u32) -> u64 {
    let mut m = LL_READ_DIR | LL_READ_FILE | LL_WRITE_FILE | LL_MAKE_CHAR | LL_MAKE_DIR
        | LL_MAKE_REG | LL_MAKE_SOCK | LL_MAKE_FIFO | LL_MAKE_BLOCK | LL_MAKE_SYM
        | LL_REMOVE_DIR | LL_REMOVE_FILE;
    if abi >= 3 {
        m |= LL_TRUNCATE;
    }
    m
}

/// Pravidlo pre binárku doplnku: exec + čítanie (loader).
#[cfg(target_os = "linux")]
const LL_RULE_BINARY: u64 = LL_EXECUTE | LL_READ_FILE;

/// **WI 561 BLOCKER-2b (director #6938 — broad allowlist):** read-only rule
/// pre adresáre systémových knižníc — dynamický linker ich prechádza
/// (EXECUTE), vypisuje (READ_DIR) a číta (READ_FILE); **zápis never**
/// (director: „bez zápisu").
const LL_RULE_LIB_DIR: u64 = LL_READ_FILE | LL_READ_DIR | LL_EXECUTE;

/// **WI 561 BLOCKER-2b:** fixné cesty systémových knižníc (director #6938 —
/// ŽIADNE ELF parsovanie: „dlopen a transitívne závislosti ho rozbijú").
/// PATH_BENEATH je hierarchický — rule na `/lib` pokrýva celý strom pod ním
/// (vrátane multiarch vetiev ako `/lib/x86_64-linux-gnu`), takže fixná
/// päťica pokryje interpret + DT_NEEDED knižnice na oboch archách.
/// Neexistujúce cesty sa preskočia (rule sa dá ukotviť len na existujúci
/// inode — O_PATH open vráti ENOENT; director: „len ak existujú").
const LL_LIB_DIRS: [&str; 5] =
    ["/lib", "/lib64", "/usr/lib", "/usr/lib64", "/usr/local/lib"];

/// **WI 561 BLOCKER-2b:** fixné systémové súbory — iba čítanie (READ_FILE):
/// `/etc/ld.so.cache` (mapovanie mien knižníc pre linker) a `/dev/null` +
/// `/dev/urandom` (doplnok ich môže legítimo potrebovať).
const LL_SYSTEM_FILES: [&str; 3] = ["/etc/ld.so.cache", "/dev/null", "/dev/urandom"];

/// `LANDLOCK_RULE_PATH_BENEATH` (enum landlock_rule_type).
#[cfg(target_os = "linux")]
const LL_RULE_PATH_BENEATH: i32 = 1;

// ---------------------------------------------------------------------------
// Probe stavu (raz na proces; latch pri zlyhaní vykonávania)
// ---------------------------------------------------------------------------

/// Probe `unshare(CLONE_NEWNET)` — raz na proces (`OnceLock`), výsledok sa
/// loguje pri prvej probe (nie pri každom behu). Fork → unshare → `_exit` je
/// async-signal-safe sekvencia (dieťa nealokuje).
#[cfg(target_os = "linux")]
fn probe_netns_impl() -> bool {
    let available = unsafe {
        let pid = libc::fork();
        if pid == 0 {
            // Dieťa: len unshare + _exit (nič ďalšie).
            let rc = libc::unshare(libc::CLONE_NEWNET);
            libc::_exit(if rc == 0 { 0 } else { 1 });
        } else if pid > 0 {
            let mut status: i32 = 0;
            libc::waitpid(pid, &mut status, 0);
            libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0
        } else {
            false
        }
    };
    if available {
        tracing::info!(
            code = "plugin_sandbox",
            "doplnky: sieťová izolácia CLONE_NEWNET je dostupná — behy doplnkov pôjdu v izolovanej sieti"
        );
    } else {
        tracing::warn!(
            code = "plugin_sandbox_unavailable",
            "doplnky: sieťová izolácia CLONE_NEWNET nie je dostupná (EPERM/ENOSYS/seccomp) — behy doplnkov pôjdu bez izolácie sieť; GET /plugins hlási network_isolation=false (doc 1267 §7 veta pre FE)"
        );
    }
    available
}

/// Probe Landlock — najvyššie použiteľné ABI cez veľkosť attr (16/8/4 B).
/// Vracia veľkosť layoutu, ktorá funguje, alebo `None` (ENOSYS/EOPNOTSUPP/
/// EINVAL na všetky). Probe iba VYTVÁRA ruleset a hneď ho zaviera — obmedzi
/// dieťa až `restrict_self` v `pre_exec`.
#[cfg(target_os = "linux")]
fn probe_landlock_impl() -> Option<(u8, u32)> {
    // **2c (director #6943):** najprv ABI verzia (LANDLOCK_CREATE_RULESET_VERSION
    // — syscall vracia verziu ako kladné číslo, nie fd), potom attr layout
    // probe s ABI-maskovanou handled maskou (práva, ktoré jadro nepozná,
    // by spôsobili EINVAL).
    let abi = probe_landlock_abi()?;
    let handled = ll_handled_for_abi(abi);
    for size in [16usize, 8, 4] {
        let rc = unsafe { create_ruleset_raw(size, handled) };
        if rc >= 0 {
            unsafe { libc::close(rc as i32) };
            tracing::info!(
                code = "plugin_sandbox",
                abi,
                abi_attr_size = size,
                "doplnky: Landlock je dostupný (ABI {abi}, attr {size} B) — behy doplnkov dostanú fs ruleset (čítať binárka+vstup, písať+mazať+tvoriť pracovný adresár)"
            );
            return Some((size as u8, abi));
        }
    }
    tracing::warn!(
        code = "plugin_sandbox_unavailable",
        "doplnky: Landlock nie je dostupný (ENOSYS/EOPNOTSUPP — jadro < 5.13 alebo LSM vypnuté) — behy doplnkov pôjdu bez fs izolácie; GET /plugins hlási fs_isolation=false"
    );
    None
}

/// `landlock_create_ruleset(attr, size, 0)` pre danú veľkosť layoutu.
/// `size` 16 = ABI ≥ 2 ({u64 fs, u64 net}), 8 = ABI 1 ({u64 fs}),
/// 4 = najstarší layout ({u32 fs}).
#[cfg(target_os = "linux")]
unsafe fn create_ruleset_raw(size: usize, handled: u64) -> libc::c_long {
    #[repr(C)]
    struct Attr16 {
        handled_access_fs: u64,
        handled_access_net: u64,
    }
    #[repr(C)]
    struct Attr8 {
        handled_access_fs: u64,
    }
    #[repr(C)]
    struct Attr4 {
        handled_access_fs: u32,
    }
    match size {
        16 => {
            let a = Attr16 {
                handled_access_fs: handled,
                handled_access_net: 0,
            };
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                &a as *const Attr16,
                16usize,
                0u64,
            )
        }
        8 => {
            let a = Attr8 {
                handled_access_fs: handled,
            };
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                &a as *const Attr8,
                8usize,
                0u64,
            )
        }
        _ => {
            let a = Attr4 {
                handled_access_fs: handled as u32,
            };
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                &a as *const Attr4,
                4usize,
                0u64,
            )
        }
    }
}

static NETNS_PROBE: OnceLock<bool> = OnceLock::new();
static LANDLOCK_PROBE: OnceLock<Option<(u8, u32)>> = OnceLock::new();
/// Jednosmerne stiahnutie flagu, ak vykonávanie v behu zlyhalo (D-37: jeden
/// zdroj pravdy; „nikdy netvrdíme izoláciu, ktorú nemáme").
static NETNS_LATCHED_OFF: AtomicBool = AtomicBool::new(false);
static FS_LATCHED_OFF: AtomicBool = AtomicBool::new(false);

/// Je sieťová izolácia (CLONE_NEWNET) na tomto uzle dostupná **a**
/// zatiaľ bez zlyhania vykonávania? Konzumuje [`super::host`] (spawn) aj
/// `GET /plugins` (kontrakt).
pub fn network_isolation() -> bool {
    #[cfg(target_os = "linux")]
    {
        let probe = *NETNS_PROBE.get_or_init(probe_netns_impl);
        probe && !NETNS_LATCHED_OFF.load(Ordering::Relaxed)
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Je fs izolácia (Landlock) na tomto uzle dostupná **a** zatiaľ bez
/// zlyhania vykonávania?
pub fn fs_isolation() -> bool {
    #[cfg(target_os = "linux")]
    {
        let probe = LANDLOCK_PROBE.get_or_init(probe_landlock_impl);
        probe.is_some() && !FS_LATCHED_OFF.load(Ordering::Relaxed)
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Landlock layout, ktorý probe našiel (niektorý z 16/8/4) — pre
/// vykonávanie v [`SandboxPlan`]. `None` = Landlock nedostupný.
#[cfg(target_os = "linux")]
/// Landlock ABI verzia (`LANDLOCK_CREATE_RULESET_VERSION` = 1 v uapi; attr
/// = NULL, size = 0 → syscall vracia najvyššiu podporovanú ABI verziu ako
/// kladné číslo). `None` = Landlock nie je dostupný (ENOSYS/EOPNOTSUPP).
#[cfg(target_os = "linux")]
fn probe_landlock_abi() -> Option<u32> {
    let rc = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<u8>(),
            0usize,
            1u64, // LANDLOCK_CREATE_RULESET_VERSION
        )
    };
    if rc >= 0 {
        Some(rc as u32)
    } else {
        None
    }
}

fn landlock_probe_size() -> Option<u8> {
    LANDLOCK_PROBE
        .get_or_init(probe_landlock_impl)
        .as_ref()
        .map(|(size, _)| *size)
}

/// Zistená Landlock ABI verzia (z probe cache). `0` ak Landlock nie je
/// dostupný (vtedy `want_landlock=false` — enforcement sa nevykoná).
fn landlock_abi() -> u32 {
    LANDLOCK_PROBE
        .get_or_init(probe_landlock_impl)
        .as_ref()
        .map(|(_, abi)| *abi)
        .unwrap_or(0)
}

/// Zahriatie probeov pri štarte uzla (stavebník routrov) — probe beží raz
/// na proces aj tak (`OnceLock`), warmup len posunie prvý (hlasný) log do
/// štartu, nie prvého behu. Volá [`super::apply_registry_migrations`]
/// sused v [`crate::build_router_with_modules_state`].
pub fn warmup_probes() {
    #[cfg(target_os = "linux")]
    {
        // Fork v multithreaded procese: dieťa robí iba unshare+_exit /
        // create_ruleset+close (async-signal-safe), teda rovnaký profil
        // ako doterajší probe v `host.rs` (tam volaný cez spawn_blocking).
        let _ = network_isolation();
        let _ = fs_isolation();
    }
    #[cfg(not(target_os = "linux"))]
    {
        tracing::info!(
            code = "plugin_sandbox_unavailable",
            "doplnky: sieťová aj fs izolácia nie sú na tejto platforme dostupné — behy doplnkov pôjdu bez izolácie (GET /plugins: oba flagy false)"
        );
    }
}

/// Označiť sieťovú izoláciu ako nedostupnú (zlyhanie vykonávania v behu) —
/// jednosmerne; flagy odteraz tvrdia „nemáme".
pub fn mark_netns_unavailable() {
    NETNS_LATCHED_OFF.store(true, Ordering::Relaxed);
}

/// Označiť fs izoláciu ako nedostupnú (zlyhanie vykonávania v behu).
pub fn mark_fs_unavailable() {
    FS_LATCHED_OFF.store(true, Ordering::Relaxed);
}

// ---------------------------------------------------------------------------
// Plán sandboxu pre beh (host.rs → pre_exec dieťaťa)
// ---------------------------------------------------------------------------

/// Plán izolácie jedného behu — stavba v [`super::host`] (z probeov + ciest
/// behu), vykonanie v `pre_exec` dieťaťa. **unix-only**: `pre_exec` +
/// verdict pipe + `libc` sú unix koncepty; Windows beh sandboxuje [`win_job`]
/// (Job Object) po spawn-e.
#[cfg(unix)]
pub struct SandboxPlan {
    /// Chcieť `unshare(CLONE_NEWNET)` pre tento beh.
    pub want_netns: bool,
    /// Chcieť Landlock ruleset pre tento beh.
    pub want_landlock: bool,
    /// Layout attr, ktorý Landlock probe našiel (platí ak `want_landlock`).
    pub landlock_attr_size: u8,
    /// Binárka doplnku (Landlock pravidlo exec+read).
    pub binary: CString,
    /// Pracovný adresár behu (Landlock pravidlo read+write).
    pub work_dir: CString,
    /// Pipe write-end pre verdict dieťaťa (uzavrie ho dieťa v `pre_exec`);
    /// `None` = žiadna izolácia neželaná → pipe nie je.
    pub verdict_write_fd: Option<libc::c_int>,
    /// **WI 561 review:** existujúci súbor MIMO pracovného adresára behu pre
    /// fs self-test dieťaťa (rodič ho vytvorí — [`SelfTestFile`] — a zahodí
    /// po verdict-e). `None` pri žiadacom Landlocku = vykonanie nemožné
    /// dokázať → dieťa flag stiahne (poctivá degradácia).
    pub fs_selftest_path: Option<CString>,
}

#[cfg(unix)]
impl SandboxPlan {
    /// Zostaví plán z probeov + ciest behu. `verdict_write_fd` pass-uje
    /// volajúci (host.rs vytvorí pipe pred spawn-om), `fs_selftest_path`
    /// je cesta k self-test súboru (viď [`SelfTestFile`]). Cesty sa budujú
    /// na `CString` TU (v rodičovi) — dieťa v `pre_exec` už nesmie alokovať
    /// (fork z multithreaded procesu; malloc lock môže byť obsadený).
    pub fn new(
        binary: &Path,
        work_dir: &Path,
        verdict_write_fd: Option<libc::c_int>,
        fs_selftest_path: Option<&Path>,
    ) -> Self {
        let binary = CString::new(binary.as_os_str().as_bytes())
            .unwrap_or_else(|_| CString::new("").expect("prázdny CString"));
        let work_dir = CString::new(work_dir.as_os_str().as_bytes())
            .unwrap_or_else(|_| CString::new("").expect("prázdny CString"));
        #[cfg(target_os = "linux")]
        let (want_netns, want_landlock, landlock_attr_size) = {
            let netns = network_isolation();
            let fs = fs_isolation();
            let ll_size = if fs { landlock_probe_size().unwrap_or(0) } else { 0 };
            (netns, fs && ll_size != 0, ll_size)
        };
        #[cfg(not(target_os = "linux"))]
        let (want_netns, want_landlock, landlock_attr_size) = (false, false, 0);
        let fs_selftest_path = fs_selftest_path
            .map(|p| CString::new(p.as_os_str().as_bytes()))
            .transpose()
            .unwrap_or_else(|_| CString::new("").ok());
        Self {
            want_netns,
            want_landlock,
            landlock_attr_size,
            binary,
            work_dir,
            verdict_write_fd,
            fs_selftest_path,
        }
    }
}

/// Verdict z `pre_exec` dieťaťa — 9 bajtov: `[verdict: u8, net_err: i32 LE,
/// fs_err: i32 LE]`. Bit 0 verdict = netns vykonaný, bit 1 = Landlock
/// vykonaný.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Verdict {
    pub netns_ok: bool,
    pub landlock_ok: bool,
    pub netns_errno: i32,
    pub landlock_errno: i32,
}

/// Dekódovanie verdict bajtov — čistá funkcia (unit-testovateľná).
pub fn decode_verdict(buf: &[u8; 9]) -> Verdict {
    let v = buf[0];
    Verdict {
        netns_ok: v & 1 != 0,
        landlock_ok: v & 2 != 0,
        netns_errno: i32::from_le_bytes([buf[1], buf[2], buf[3], buf[4]]),
        landlock_errno: i32::from_le_bytes([buf[5], buf[6], buf[7], buf[8]]),
    }
}

/// Zakódovanie verdict pre zápis dieťaťom do pipe (čistá funkcia).
pub fn encode_verdict(netns_ok: bool, landlock_ok: bool, netns_errno: i32, landlock_errno: i32) -> [u8; 9] {
    let mut buf = [0u8; 9];
    buf[0] = (netns_ok as u8) | ((landlock_ok as u8) << 1);
    buf[1..5].copy_from_slice(&netns_errno.to_le_bytes());
    buf[5..9].copy_from_slice(&landlock_errno.to_le_bytes());
    buf
}

// ---------------------------------------------------------------------------
// Linux: vykonanie v pre_exec dieťaťa
// ---------------------------------------------------------------------------

/// `landlock_add_rule(ruleset_fd, PATH_BENEATH, &attr, sizeof(attr), 0)`.
#[cfg(target_os = "linux")]
unsafe fn add_path_beneath_rule(ruleset_fd: i32, parent_fd: i32, allowed: u64) -> libc::c_long {
    #[repr(C, packed)]
    struct PathBeneathAttr {
        allowed_access: u64,
        parent_fd: i32,
    }
    let a = PathBeneathAttr {
        allowed_access: allowed,
        parent_fd,
    };
    // **WI 561 review (aarch64 CI fix):** UAPI definícia je
    // `landlock_add_rule(ruleset_fd, rule_type, attr, flags)` — **4 argumenty,
    // ŽIADNY size** (veľkosť attr pozná jadro z `rule_type`; struct je
    // packed 12 B). Pôvodná verzia posielala 5 argumentov a `size` (12)
    // skončilo v registri, kde jadro číta `flags` → nenulové flags →
    // jadro pravidlo odmietlo (EINVAL) → `apply_landlock_in_child` zlyhalo
    // skôr, než stihol `restrict_self` → dieťa bežalo bez izolácie.
    libc::syscall(
        libc::SYS_landlock_add_rule,
        ruleset_fd as libc::c_long,
        LL_RULE_PATH_BENEATH as libc::c_long,
        &a as *const PathBeneathAttr,
        0u64, // flags — musí byť 0 (UAPI; „future extensions")
    )
}

/// Kopírovanie reťazca do stack buffer-u (NUL-terminated) — **žiadna
/// alokácia** (fork-safety v `pre_exec`; `CString` by malloc-ol).
/// `false`, ak sa reťazec nezmestí do bufferu (vrátane NUL).
#[cfg(target_os = "linux")]
fn cstr_into_stack(src: &str, buf: &mut [libc::c_char]) -> bool {
    let b = src.as_bytes();
    if b.len() + 1 > buf.len() {
        return false;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(
            b.as_ptr() as *const libc::c_char,
            buf.as_mut_ptr(),
            b.len(),
        );
        buf[b.len()] = 0;
    }
    true
}


/// Landlock sandbox jedného behu — volá sa **iba** v `pre_exec` dieťaťa
/// (single-threaded, pred exec; AC2: čítať binárka + vstup, písať pracovný
/// adresár). Vracia `Err(errno)` pri akomkoľvek zlyhaní — volajúci ho zapíše
/// do verdict pipe a poctivo zloguje a stiahne flag.
///
/// # Safety
///
/// Volajúci musí zaručiť, že (a) beží v `pre_exec` dieťaťa — single-threaded
/// kontekste (pred exec), (b) `binary`/`work_dir` sú platné CStr cesty,
/// (c) `attr_size` je 16, 8 alebo 4 (layout z probeu) **a (d) proces má
/// už nastavený `no_new_privs`** (`pre_exec` to robí cez
/// `prctl(PR_SET_NO_NEW_PRIVS, 1)` pred týmto volaním — bez nnp
/// `restrict_self` vráti EPERM na neprivilegovaných procesoch; CAP_SYS_ADMIN
/// je druhá cesta — tú uzol zámerne nestavuje). Funkcia sama nedelá nič zdieľané —
/// všetky fd otvára, používa a zatvára vo svojom rozsahu; po `restrict_self`
/// volá už len close na vlastné fd.
///
/// Poradie: O_PATH fd na binárku + pracovný adresár (otvorené TU, nie
/// zdedené — doc 1267 §5 „žiadne zdedené deskriptory"), ruleset, pravidlá,
/// `restrict_self`, zatvorenie fd. Po `restrict_self` sa volajú už len
/// close/write na existujúcich fd (Landlock neobmedzuje operácie na
/// otvorených fd, iba open/exec path operácie).
#[cfg(target_os = "linux")]
pub unsafe fn apply_landlock_in_child(attr_size: u8, binary: &CStr, work_dir: &CStr) -> Result<(), i32> {
    let errno_now = || *libc::__errno_location();
    let bin_fd = libc::open(binary.as_ptr(), libc::O_PATH | libc::O_CLOEXEC);
    if bin_fd < 0 {
        return Err(errno_now());
    }
    let work_fd = libc::open(work_dir.as_ptr(), libc::O_PATH | libc::O_CLOEXEC);
    if work_fd < 0 {
        let e = errno_now();
        libc::close(bin_fd);
        return Err(e);
    }

    // Ruleset (layout + handled maska podľa probe-ovaného ABI — 2c).
    let abi = landlock_abi();
    let ruleset_fd = create_ruleset_raw(attr_size as usize, ll_handled_for_abi(abi));
    if ruleset_fd < 0 {
        let e = errno_now();
        libc::close(bin_fd);
        libc::close(work_fd);
        return Err(e);
    }

    // Pravidlá: pracovný adresár behu (plná write+delete+create sada — 2c)
    // + binárka (exec+read).
    let rc = add_path_beneath_rule(ruleset_fd as i32, work_fd, ll_run_dir_rule_for_abi(abi));
    if rc < 0 {
        let e = errno_now();
        libc::close(ruleset_fd as i32);
        libc::close(bin_fd);
        libc::close(work_fd);
        return Err(e);
    }
    let rc = add_path_beneath_rule(ruleset_fd as i32, bin_fd, LL_RULE_BINARY);
    if rc < 0 {
        let e = errno_now();
        libc::close(ruleset_fd as i32);
        libc::close(bin_fd);
        libc::close(work_fd);
        return Err(e);
    }

    // **WI 561 BLOCKER-2b (director #6938 — broad allowlist):** fixné
    // read rules pre adresáre knižníc + systémové súbory. Bez nich
    // dynamicky linkovaný doplnok nemôže exec-ovať, keď ruleset aktívne
    // sa (jadro pri execve otvára ELF interpret → EACCES — empiricky
    // confirmed na CI runneri: `spawn /bin/true: code 13`). Fixné
    // cesty (ŽIADNE ELF parsovanie — dlopen a transitívne závislosti by
    // per-binary allowlist rozbili); neexistujúce cesty sa preskočia.
    // Stack buffer (32 B) — žiadna alokácia v pre_exec.
    let mut path_buf = [0 as libc::c_char; 32];
    for dir in LL_LIB_DIRS {
        if !cstr_into_stack(dir, &mut path_buf) {
            continue;
        }
        let fd = libc::open(path_buf.as_ptr(), libc::O_PATH | libc::O_CLOEXEC);
        if fd < 0 {
            continue; // neexistujúca (ENOENT) alebo nedostupná → preskočiť
        }
        let rc = add_path_beneath_rule(ruleset_fd as i32, fd, LL_RULE_LIB_DIR);
        libc::close(fd);
        if rc < 0 {
            let e = errno_now();
            libc::close(ruleset_fd as i32);
            libc::close(bin_fd);
            libc::close(work_fd);
            return Err(e);
        }
    }
    for file in LL_SYSTEM_FILES {
        if !cstr_into_stack(file, &mut path_buf) {
            continue;
        }
        let fd = libc::open(path_buf.as_ptr(), libc::O_PATH | libc::O_CLOEXEC);
        if fd < 0 {
            continue;
        }
        let rc = add_path_beneath_rule(ruleset_fd as i32, fd, LL_READ_FILE);
        libc::close(fd);
        if rc < 0 {
            let e = errno_now();
            libc::close(ruleset_fd as i32);
            libc::close(bin_fd);
            libc::close(work_fd);
            return Err(e);
        }
    }

    // Restrict self — od tohto momentu platí ruleset (aj pre exec binárky).
    let rc = libc::syscall(libc::SYS_landlock_restrict_self, ruleset_fd as libc::c_long, 0u64);
    libc::close(ruleset_fd as i32);
    libc::close(bin_fd);
    libc::close(work_fd);
    if rc < 0 {
        return Err(errno_now());
    }
    Ok(())
}

/// non-linux: Landlock neexistuje — volanie sa nespustí (`want_landlock`
/// je false), ale funkcia musí existovať kvôli compilation.
#[cfg(not(target_os = "linux"))]
pub unsafe fn apply_landlock_in_child(_attr_size: u8, _binary: &CStr, _work_dir: &CStr) -> Result<(), i32> {
    Err(libc::ENOSYS)
}

// ---------------------------------------------------------------------------
// WI 561 review: self-test vykonania (flag = skutočne vykonaná politika)
// ---------------------------------------------------------------------------
//
// Kľúčová úvaha (director, review !312): `landlock_restrict_self`,
// ktoré vráti 0, ešte neznamená, že obmedzenie SKUTOČNIE platí — ak ruleset
// nesie nesprávnu masku/layout (tá trieda bugu, ktorú zachytil aarch64 CI),
// `restrict_self` uspie a proces beží neobmedzene. Flag `fs_isolation`
// preto musí odrážať **vykonanú** politiku, nie dostupnosť Landlocku:
//
//   1. primárny signál: `restrict_self` (cez `apply_landlock_in_child`)
//      úspešný, AND
//   2. backstop poctivosti: dieťa si v `pre_exec` skúsi open súbor MIMO
//      pracovný adresár behu — open ÚSPECH = nevykonané → bit verdict
//      stiahneme dole (jednosmerný latch + hlasný log).
//
// Symetricky pre netns: `unshare` rc == 0 je ground truth jadra (nová
// sieť bola vytvorená alebo nie), ale self-test (loopback probe) môže
// bit stiahnuť, ak by po unshare ostala živá loopback (žiadny reálny
// new-netns signature). Unverifiable výsledky netns bit nestiahnu (veríme
// rc == 0); fs bit stiahnu tiež (Landlock má známe ABI úskalia — radšej stratiť
// claim než falošne tvrdiť).

/// Výsledok self-testu vykonania — čistá logika (unit-testovateľná všade).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelfTest {
    /// Obmedzenie SKUTOČNE platí (open vonku odmietnutý / loopback nedosiahnuteľná).
    Enforced,
    /// Obmedzenie neplatí (open vonku prešiel / loopback živá) → flag dole.
    NotEnforced,
    /// Nedá sa posúdiť (neočakávané errno, timeout) — fs: berieme ako
    /// nevykonané (konzervatívne), netns: berieme ground truth unshare.
    Unverifiable(i32),
}

/// Diagnostické kódy do `errno` poľa verdictu (nie skutočné errno — D-64
/// menované hodnoty; zdokumentované aj v MR):
/// open súboru vonku PREŠLO → izolácia nevykonaná.
pub const SELFTEST_FS_OPENED: i32 = 1001;
/// Self-test súbor chýba v pláne → vykonanie nemožné dokázať.
pub const SELFTEST_FS_NO_PATH: i32 = 1002;
/// Self-test open zlyhal neočakávaným errno (napr. ENOENT) → výsledok
/// neoveriteľný → konzervatívne nedeklarujeme izoláciu.
pub const SELFTEST_FS_UNVERIFIABLE: i32 = 1003;
/// Po úspešnom unshare je loopback dostupná → sieťová izolácia nevykonaná.
pub const SELFTEST_NET_IFACES: i32 = 1004;

/// Ľudský popis diagnostického kódu do logu (D-64: hlasný menovaný kód +
/// zrozumiteľná veta); pre bežné errno vracia prázdny string.
pub fn verdict_errno_note(errno: i32) -> &'static str {
    match errno {
        SELFTEST_FS_OPENED => "self-test: open mimo pracovného adresára PREŠOL — fs izolácia nevykonaná",
        SELFTEST_FS_NO_PATH => "self-test: chýba self-test súbor — vykonanie Landlocku nemožné dokázať",
        SELFTEST_FS_UNVERIFIABLE => "self-test: open zlyhal neočakávaným errno — výsledok neoveriteľný",
        SELFTEST_NET_IFACES => "self-test: loopback dostupná po unshare — sieťová izolácia nevykonaná",
        _ => "",
    }
}

/// Klasifikácia open výsledku (čistá — testovateľná): úspech = NotEnforced;
/// EACCES/EPERM = Enforced; čokoľvek iné = Unverifiable.
#[cfg(unix)]
fn classify_open_result(opened: bool, errno: i32) -> SelfTest {
    if opened {
        return SelfTest::NotEnforced;
    }
    match errno {
        libc::EACCES | libc::EPERM => SelfTest::Enforced,
        e => SelfTest::Unverifiable(e),
    }
}

/// FS self-test (beží v `pre_exec` dieťaťa PO `restrict_self`): open
/// `path` O_RDONLY. Cesta ukazuje na súbor MIMO pracovný adresár behu
/// (vytvorí ho rodič — [`SelfTestFile`], maže po verdict-e).
///
/// # Safety
///
/// Volajúci musí zaručiť, že `path` je platná CStr (ukončená NUL, žiadne
/// vnútorné NUL). Funkcia sama nic zdieľaného nedelí — otvorí svoj fd,
/// výsledok zaklasifikuje a fd vždy uzavrie (aj pri úspechu).
#[cfg(target_os = "linux")]
pub unsafe fn fs_self_test_enforced(path: &CStr) -> SelfTest {
    let fd = libc::open(path.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC);
    if fd >= 0 {
        libc::close(fd);
        return classify_open_result(true, 0);
    }
    classify_open_result(false, *libc::__errno_location())
}

/// Klasifikácia connect výsledku pre netns self-test (čistá — testovateľná):
/// loopback živá (ECONNREFUSED / úspech) = NotEnforced; žiadna route k
/// loopback (ENETUNREACH a príbuzné — signature čerstvého netns, kde nie
/// sú ani rozhrania) = Enforced; iné = Unverifiable.
#[cfg(unix)]
fn classify_connect_result(errno: i32) -> SelfTest {
    match errno {
        0 | libc::ECONNREFUSED => SelfTest::NotEnforced,
        libc::ENETUNREACH
        | libc::ENETDOWN
        | libc::EADDRNOTAVAIL
        | libc::EHOSTUNREACH
        | libc::EACCES
        | libc::EPERM => SelfTest::Enforced,
        e => SelfTest::Unverifiable(e),
    }
}

/// Netns self-test (beží v `pre_exec` dieťaťa PO úspešnom `unshare`):
/// non-blocking connect na 127.0.0.1:1 + poll 200 ms. V čerstvom netns
/// nie sú žiadne rozhrania → ENETUNREACH okamžite (Enforced). Na bežacom
/// hostiteľovi je lo nahore → ECONNREFUSED/úspech (NotEnforced). Žiadny
/// malloc (socket/connect/poll syscalls — fork-safe v `pre_exec`).
///
/// # Safety
///
/// Bez vstupných argumentov; funkcia nealokuje a delí sa o nič zdieľané —
/// otvorí socket, použije ho a vždy uzavrie (vo všetkých vetvách).
#[cfg(target_os = "linux")]
pub unsafe fn netns_self_test() -> SelfTest {
    let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
    if fd < 0 {
        return SelfTest::Unverifiable(*libc::__errno_location());
    }
    let fl = libc::fcntl(fd, libc::F_GETFL, 0);
    libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
    let mut sa: libc::sockaddr_in = std::mem::zeroed();
    sa.sin_family = libc::AF_INET as libc::sa_family_t;
    sa.sin_port = 1u16.to_be();
    // `u32::from(Ipv4Addr)` = bits v network order (127.0.0.1 = 0x7f000001 LE).
    sa.sin_addr.s_addr = u32::from(std::net::Ipv4Addr::LOCALHOST);
    let rc = libc::connect(
        fd,
        &sa as *const libc::sockaddr_in as *const libc::sockaddr,
        std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
    );
    let result = if rc == 0 {
        SelfTest::NotEnforced
    } else {
        let e = *libc::__errno_location();
        if e == libc::EINPROGRESS {
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLOUT,
                revents: 0,
            };
            let pr = libc::poll(&mut pfd, 1, 200);
            if pr == 0 {
                SelfTest::Unverifiable(0)
            } else {
                let mut so: libc::c_int = 0;
                let mut len: libc::socklen_t =
                    std::mem::size_of::<libc::c_int>() as libc::socklen_t;
                libc::getsockopt(
                    fd,
                    libc::SOL_SOCKET,
                    libc::SO_ERROR,
                    &mut so as *mut libc::c_int as *mut libc::c_void,
                    &mut len,
                );
                classify_connect_result(so)
            }
        } else {
            classify_connect_result(e)
        }
    };
    libc::close(fd);
    result
}

/// Dočasný súbor MIMO pracovného adresára behu pre fs self-test — rodič ho
/// vytvorí pred spawn-om (ak je Landlock dostupný) a zahodí po verdict-e
/// (Drop). Dieťa v `pre_exec` ho otvorí ako proof-or-disproof vykonania.
#[cfg(unix)]
pub struct SelfTestFile {
    path: PathBuf,
}

#[cfg(unix)]
impl SelfTestFile {
    pub fn new(tag: &str) -> Option<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "myhsn-wi561-selftest-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::write(&path, b"wi561-selftest").ok()?;
        Some(Self { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(unix)]
impl Drop for SelfTestFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

// ---------------------------------------------------------------------------
// WI 561 MAJOR-1 (director #6943): fd sweep v pre_exec dieťaťa
// ---------------------------------------------------------------------------
//
// Zdedené fd z uzla = bypass vektor (doplnok by cez ne mohol obísť
// netns/Landlock). `pre_exec` dieťa zavrie všetky fd ≥ 3 OKREM verdict
// pipe fd (do ktorého dieťa píše verdict po sweep-e). 0/1/2 prežijú vždy
// (close_range začína od 3; doplnok ich potrebuje pre NDJSON).
//
// Dve cesty (empiricky overené na dev hoste — Seccomp mode 2 blokuje
// `close_range` → ENOSYS → fallback):
// 1. `close_range(3, verdict-1)` + `close_range(verdict+1, MAX)` — jadro
//    ≥ 5.9 bez seccomp bloku.
// 2. Fallback (ENOSYS): slučka cez `/proc/self/fd` (open + getdents64 do
//    stack buffer-u), close každého fd ≥ 3 okrem verdict + dirfd.
//
// Sweep sa volá PRED enforcementom (fallback potrebuje /proc, ktoré nie
// je v Landlock allowliste). Obe cesty sú fork-safe (raw syscalls, stack
// buffery, žiadny malloc).

/// **WI 561 MAJOR-1:** fd sweep — zavrie všetky zdedené fd ≥ 3 okrem
/// verdict fd. `verdict_fd = None` (žiadny verdict pipe) → zavrie všetko ≥ 3.
///
/// # Safety
///
/// Volajúci musí zaručiť, že (a) beží v `pre_exec` dieťaťa (single-threaded,
/// pred exec), (b) `verdict_fd` je buď platný otvorený fd, alebo `None`
/// (funkcia ho zavrieť nebude), (c) žiadny iný fd ≥ 3 dieťa už nepotrebuje
/// (0/1/2 + verdict prežijú; Landlock/setup fd sa otvárajú AŽ PO sweep-e).
/// Funkcia sama nic zdieľané nedelí — open/getdents64/close syscalls,
/// stack buffery, žiadna alokácia.
#[cfg(target_os = "linux")]
pub unsafe fn sweep_inherited_fds(verdict_fd: Option<libc::c_int>) {
    let vfd = verdict_fd.unwrap_or(-1);
    // (1) close_range — dva segmenty okrem verdict fd.
    let ok = if vfd < 0 {
        libc::close_range(3, u32::MAX, 0) == 0
    } else if vfd > 3 {
        libc::close_range(3, (vfd - 1) as u32, 0) == 0
            && libc::close_range((vfd + 1) as u32, u32::MAX, 0) == 0
    } else {
        // vfd == 3: prvý segment prázdny, druhý 4..MAX.
        libc::close_range(4, u32::MAX, 0) == 0
    };
    if ok {
        return;
    }
    // (2) Fallback (ENOSYS — staré jadro alebo seccomp): /proc/self/fd slučka.
    let path = b"/proc/self/fd\0";
    let dirfd = libc::open(
        path.as_ptr() as *const libc::c_char,
        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
    );
    if dirfd < 0 {
        return; // /proc nedostupný — sweep nemožný
    }
    let mut buf = [0u8; 2048];
    loop {
        let n = libc::syscall(
            libc::SYS_getdents64,
            dirfd as libc::c_long,
            buf.as_mut_ptr() as *mut libc::c_void,
            buf.len() as libc::size_t,
        );
        if n <= 0 {
            break;
        }
        let n = n as usize;
        let mut off = 0usize;
        while off + 19 <= n {
            // struct linux_dirent64: d_ino(8) d_off(8) d_reclen(2) d_type(1) d_name[]
            let reclen = u16::from_le_bytes([buf[off + 16], buf[off + 17]]) as usize;
            if reclen < 19 || off + reclen > n {
                break;
            }
            let mut name_end = off + 19;
            while name_end < off + reclen && buf[name_end] != 0 {
                name_end += 1;
            }
            if let Ok(name) = std::str::from_utf8(&buf[off + 19..name_end]) {
                if let Ok(fdnum) = name.parse::<i32>() {
                    if fdnum >= 3 && fdnum != vfd && fdnum != dirfd {
                        libc::close(fdnum);
                    }
                }
            }
            off += reclen;
        }
    }
    libc::close(dirfd);
}

// ---------------------------------------------------------------------------
// Windows: Job Object (AC3) — clean počítateľná časť + FFI vetva
// ---------------------------------------------------------------------------

/// `JOB_OBJECT_LIMIT_PROCESS_MEMORY` — limit pamäte pre procesy v jobe.
pub const JOB_OBJECT_LIMIT_PROCESS_MEMORY: u32 = 0x0000_0100;
/// `JOB_OBJECT_LIMIT_JOB_MEMORY` — limit pamäte pre job ako celok.
pub const JOB_OBJECT_LIMIT_JOB_MEMORY: u32 = 0x0000_0200;
/// `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` — zavretie posledného handlu jobu
/// zabije všetky procesy v ňom.
pub const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
/// `JOB_OBJECT_LIMIT_BREAKAWAY_OK` — **nikdy** nastavovať (AC3: deti
/// nemôžu utiecť).
pub const JOB_OBJECT_LIMIT_BREAKAWAY_OK: u32 = 0x0000_0800;
/// `JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK` — **nikdy** nastavovať.
pub const JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK: u32 = 0x0000_1000;
/// `JobObjectExtendedLimitInformation` — information class pre
/// `SetInformationJobObject` (pamäťové limity bývajú v extended štruktúre).
pub const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: u32 = 9;

/// Počítané limity Job Objectu pre beh doplnku — **čistá funkcia**
/// (unit-testovateľná na ľubovoľnom hostiteľovi, nie len Windows).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowsJobLimits {
    pub limit_flags: u32,
    pub process_memory_limit: usize,
    pub job_memory_limit: usize,
}

/// Limity jobu z `max_memory_mb` manifestu (AC3). Breakaway flagy sú
/// zámerne **nie** nastavnené — bez nich dieťa doplnku nemôže opustiť job
/// a `KILL_ON_JOB_CLOSE` ho zabije spolu s ním.
pub fn windows_job_limits(max_memory_mb: u64) -> WindowsJobLimits {
    // usize je 32-bit na niektorých cieloch — saturácia hore, aby limit
    // nikdy nepretekol (Job Object limit je SIZE_T = usize).
    let bytes = max_memory_mb
        .saturating_mul(1024 * 1024)
        .min(usize::MAX as u64) as usize;
    WindowsJobLimits {
        limit_flags: JOB_OBJECT_LIMIT_PROCESS_MEMORY
            | JOB_OBJECT_LIMIT_JOB_MEMORY
            | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        process_memory_limit: bytes,
        job_memory_limit: bytes,
    }
}

/// Windows FFI vetva — `windows-sys` 0.59 je už v lockfile ako
/// `cfg(windows)` závislosť uzla (rovnaký vzor ako `calls/process.rs` —
/// D-37: jedna domáca šablóna Job Objectu). Kód je `cfg(windows)`
/// compilable; na linux hosťovi sa **nedá skompilovať ani otestovať**
/// (cross-target std offline nedostupný) — best-effort vetva, uzly sú
/// Linux (doktrína pretrvávajúca z WI 555). Počítateľná časť limitov
/// ([`windows_job_limits`]) je však unit-testovateľná všade.
#[cfg(windows)]
pub mod win_job {
    use std::io;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, THREADENTRY32, TH32CS_SNAPTHREAD,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, OpenThread, ResumeThread, PROCESS_ALL_ACCESS, THREAD_SUSPEND_RESUME,
    };

    /// Vlastnený handle Job Objectu; drop = CloseHandle = pri
    /// `KILL_ON_JOB_CLOSE` zabitie všetkého v jobe (AC3).
    pub struct Job(HANDLE);

    // SAFETY: HANDLE je len identifikátor kernel objektu; používame ho z
    // jedného tasku naraz a zatvárame raz (Drop) — rovnaký vzor ako
    // `calls/process.rs::win::Job`.
    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: handle vlastníme a zatvárame práve raz.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    impl Job {
        /// Vytvorí job s limitami z [`super::windows_job_limits`]
        /// (pamäť + kill-on-close; breakaway flagy nie sú nastavnené).
        ///
        /// SAFETY: štandardné Win32 volania s platnými argumentmi; výsledok
        /// kontrolujeme a pri chybe handle jobu zatvoríme (žiadny leak).
        pub fn new(limits: &super::WindowsJobLimits) -> io::Result<Self> {
            unsafe {
                let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if job.is_null() {
                    return Err(io::Error::last_os_error());
                }
                let job = Job(job);
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = limits.limit_flags;
                info.ProcessMemoryLimit = limits.process_memory_limit;
                info.JobMemoryLimit = limits.job_memory_limit;
                let ok = SetInformationJobObject(
                    job.0,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const core::ffi::c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                if ok == 0 {
                    let e = io::Error::last_os_error();
                    CloseHandle(job.0);
                    return Err(e);
                }
                Ok(job)
            }
        }

        /// Priradí proces `pid` do jobu (open cez `OpenProcess` — tokio
        /// `Child` handle tu nie je potrebný; `PROCESS_ALL_ACCESS` na
        /// vlastného potomka rovnakého používania prejde).
        ///
        /// SAFETY: OpenProcess/AssignProcessToJobObject s platnými
        /// argumentmi; process handle sa zatvára vždy.
        pub fn assign_pid(&self, pid: u32) -> io::Result<()> {
            unsafe {
                let proc = OpenProcess(PROCESS_ALL_ACCESS, 0, pid);
                if proc.is_null() {
                    return Err(io::Error::last_os_error());
                }
                let ok = AssignProcessToJobObject(self.0, proc as HANDLE);
                CloseHandle(proc);
                if ok == 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            }
        }

        /// Resume primary threadu proces `pid` (spawn prebehol s
        /// `CREATE_SUSPENDED`). Pri suspended spawn-e je v procese jediný
        /// thread (primary), takže prvý snapshot záznam s owner == pid je
        /// on. Ak sa nájde, resume + close; chyba = proces zostáva
        /// suspendnutý (timeout behu ho aj tak zabije).
        ///
        /// SAFETY: Toolhelp snapshot + OpenThread/ResumeThread s platnými
        /// argumentmi; všetky handly sa zatvárajú.
        pub fn resume_primary_thread(&self, pid: u32) -> io::Result<()> {
            unsafe {
                let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
                if snap.is_null() {
                    return Err(io::Error::last_os_error());
                }
                let mut te: THREADENTRY32 = std::mem::zeroed();
                te.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
                let mut result = Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "primary thread sa nenašiel",
                ));
                if Thread32First(snap, &mut te) != 0 {
                    loop {
                        if te.th32OwnerProcessID == pid {
                            let th = OpenThread(THREAD_SUSPEND_RESUME, 0, te.th32ThreadID);
                            if !th.is_null() {
                                ResumeThread(th);
                                CloseHandle(th);
                                result = Ok(());
                                break;
                            }
                        }
                        if Thread32Next(snap, &mut te) == 0 {
                            break;
                        }
                    }
                }
                CloseHandle(snap);
                result
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Unit testy (čistá logika — bežia na ľubovoľnom hosťovi)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wi561_verdict_roundtrip() {
        let buf = encode_verdict(true, false, 0, 1);
        let v = decode_verdict(&buf);
        assert!(v.netns_ok);
        assert!(!v.landlock_ok);
        assert_eq!(v.netns_errno, 0);
        assert_eq!(v.landlock_errno, 1);

        let buf = encode_verdict(false, true, 101, 38);
        let v = decode_verdict(&buf);
        assert!(!v.netns_ok);
        assert!(v.landlock_ok);
        assert_eq!(v.netns_errno, 101);
        assert_eq!(v.landlock_errno, 38);

        let buf = encode_verdict(true, true, 0, 0);
        let v = decode_verdict(&buf);
        assert_eq!(buf[0], 3);
        assert!(v.netns_ok && v.landlock_ok);
    }

    #[test]
    fn wi561_windows_job_limits_memory_and_kill_on_close() {
        let l = windows_job_limits(512);
        assert_eq!(l.process_memory_limit, 512 * 1024 * 1024);
        assert_eq!(l.job_memory_limit, 512 * 1024 * 1024);
        assert_ne!(l.limit_flags & JOB_OBJECT_LIMIT_PROCESS_MEMORY, 0);
        assert_ne!(l.limit_flags & JOB_OBJECT_LIMIT_JOB_MEMORY, 0);
        assert_ne!(l.limit_flags & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, 0);
    }

    #[test]
    fn wi561_windows_job_limits_no_breakaway_ever() {
        // AC3: deti nemôžu utiecť z jobu — breakaway flagy musia ostať
        // off pri akejkoľvek hodnote limitu.
        for mb in [0u64, 1, 512, u64::MAX] {
            let l = windows_job_limits(mb);
            assert_eq!(l.limit_flags & JOB_OBJECT_LIMIT_BREAKAWAY_OK, 0, "{mb} MB");
            assert_eq!(
                l.limit_flags & JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK,
                0,
                "{mb} MB"
            );
        }
    }

    #[test]
    fn wi561_windows_job_limits_saturating_no_overflow() {
        let l = windows_job_limits(u64::MAX);
        assert_eq!(l.process_memory_limit, u64::MAX.saturating_mul(1024 * 1024) as usize);
    }

    #[cfg(target_os = "linux")]
    /// **WI 561 BLOCKER-2c (director #6943):** handled maska je function
    /// zisteného ABI — všetky zápisové práva jadra HANDLED, gated minimálnym
    /// ABI (REFER ≥ 2, TRUNCATE ≥ 3, IOCTL_DEV ≥ 5). Nahradza pôvodný test
    /// `wi561_landlock_masks_are_abi1_subset`, ktorý pinoval starý (priestrielný
    /// na únik) ABI-1 subset dizajn — #6943 ten dizajn zámerne mení.
    #[test]
    fn wi561c_handled_mask_per_abi() {
        // Žiadne neznáme bity (handled ⊆ 0xFFFF) + zmestí sa do u32 attr.
        for abi in 1..=5u32 {
            let h = ll_handled_for_abi(abi);
            assert_eq!(h & !0xFFFF, 0, "abi {abi}: handled nesmie mať neznáme bity");
            assert!(h < (1u64 << 32), "abi {abi}: handled musí byť < 2^32");
            // Základ (bits 0-12) vždy.
            assert_eq!(h & LL_RIGHTS_ABI1, LL_RIGHTS_ABI1, "abi {abi}: base rights");
            // Gating: REFER/TRUNCATE/IOCTL_DEV presne podľa ABI.
            assert_eq!(h & LL_REFER != 0, abi >= 2, "abi {abi}: REFER gating");
            assert_eq!(h & LL_TRUNCATE != 0, abi >= 3, "abi {abi}: TRUNCATE gating");
            assert_eq!(h & LL_IOCTL_DEV != 0, abi >= 5, "abi {abi}: IOCTL_DEV gating");
        }
        // Binárka (EXECUTE|READ_FILE) je handled už v base (abi 1).
        assert_eq!(LL_RULE_BINARY & !ll_handled_for_abi(1), 0, "binary rule ⊆ base handled");
    }

    /// **2c invariant:** rule práva musia byť ⊆ handled maska (inak add_rule
    /// vráti EINVAL) — pre každé ABI run-dir rule.
    #[test]
    fn wi561c_run_dir_rule_subset_of_handled() {
        for abi in 1..=5u32 {
            let rule = ll_run_dir_rule_for_abi(abi);
            let handled = ll_handled_for_abi(abi);
            assert_eq!(rule & !handled, 0, "abi {abi}: run-dir rule ⊆ handled");
            // Plná write+delete+create sada v run-dir (director #6943).
            assert_ne!(rule & LL_REMOVE_FILE, 0, "abi {abi}: run-dir musí mať REMOVE_FILE");
            assert_ne!(rule & LL_REMOVE_DIR, 0, "abi {abi}: run-dir musí mať REMOVE_DIR");
            assert_ne!(rule & LL_MAKE_SYM, 0, "abi {abi}: run-dir musí mať MAKE_SYM");
            // TRUNCATE len od ABI 3.
            assert_eq!(rule & LL_TRUNCATE != 0, abi >= 3, "abi {abi}: TRUNCATE gating v run-dir");
            // REFER + IOCTL_DEV handled, ale nedelované (konzervatívne).
            assert_eq!(rule & LL_REFER, 0, "REFER sa v run-dir nedeluje");
            assert_eq!(rule & LL_IOCTL_DEV, 0, "IOCTL_DEV sa v run-dir nedeluje");
            // EXECUTE ostáva mimo run-dir rule (ako predtým).
            assert_eq!(rule & LL_EXECUTE, 0, "run-dir rule bez EXECUTE");
        }
    }

    /// **2c + M3 invariant:** lib-dir rules NESMÚ dostať žiadne write/
    /// delete/create práva (M3 pin `LL_RULE_LIB_DIR & LL_WRITE_FILE == 0`
    /// rozšírený na všetky nové práva — director #6943: „lib dirs must NOT
    /// gain write/delete").
    #[test]
    fn wi561c_lib_dir_rule_no_write_delete() {
        let write_delete_create = LL_WRITE_FILE | LL_REMOVE_DIR | LL_REMOVE_FILE
            | LL_MAKE_CHAR | LL_MAKE_DIR | LL_MAKE_REG | LL_MAKE_SOCK | LL_MAKE_FIFO
            | LL_MAKE_BLOCK | LL_MAKE_SYM | LL_TRUNCATE | LL_REFER | LL_IOCTL_DEV;
        assert_eq!(
            LL_RULE_LIB_DIR & write_delete_create,
            0,
            "lib dirs smú byť len read+execute (2c/M3 invariant)"
        );
    }

    #[cfg(unix)]
    #[test]
    fn wi561_selftest_classify_open_result() {
        // Open ÚSPECH vonku = izolácia nevykonaná (tá trieda bugu, ktorú
        // zachytil aarch64 CI: restrict_self úspešný, maska zlá).
        assert_eq!(classify_open_result(true, 0), SelfTest::NotEnforced);
        assert_eq!(classify_open_result(true, 13), SelfTest::NotEnforced);
        // EACCES/EPERM = Landlock zamietol = vykonané.
        assert_eq!(classify_open_result(false, libc::EACCES), SelfTest::Enforced);
        assert_eq!(classify_open_result(false, libc::EPERM), SelfTest::Enforced);
        // Čokoľvek iné (ENOENT, ELOOP…) = neoveriteľné.
        assert_eq!(classify_open_result(false, libc::ENOENT), SelfTest::Unverifiable(libc::ENOENT));
        assert_eq!(classify_open_result(false, 99), SelfTest::Unverifiable(99));
    }

    #[cfg(unix)]
    #[test]
    fn wi561_selftest_classify_connect_result() {
        // Živá loopback = nie čerstvý netns.
        assert_eq!(classify_connect_result(0), SelfTest::NotEnforced);
        assert_eq!(classify_connect_result(libc::ECONNREFUSED), SelfTest::NotEnforced);
        // Signature čerstvého netns: žiadna route k loopback.
        assert_eq!(classify_connect_result(libc::ENETUNREACH), SelfTest::Enforced);
        assert_eq!(classify_connect_result(libc::ENETDOWN), SelfTest::Enforced);
        assert_eq!(classify_connect_result(libc::EADDRNOTAVAIL), SelfTest::Enforced);
        // Iné = neoveriteľné.
        assert_eq!(classify_connect_result(libc::EINPROGRESS), SelfTest::Unverifiable(libc::EINPROGRESS));
    }

    #[test]
    fn wi561_verdict_carries_selftest_downgrade() {
        // Verdict musí uniesť downgrade z self-testu: restrict_self úspešný,
        // ale self-test odhalil open vonku → fs bit dole + menovaný kód.
        let buf = encode_verdict(true, false, 0, SELFTEST_FS_OPENED);
        let v = decode_verdict(&buf);
        assert!(v.netns_ok);
        assert!(!v.landlock_ok, "fs bit musí byť stiahnutý self-testom");
        assert_eq!(v.landlock_errno, SELFTEST_FS_OPENED);
        assert!(!verdict_errno_note(v.landlock_errno).is_empty(), "kód musí mať popis do logu");

        let buf = encode_verdict(false, false, SELFTEST_NET_IFACES, 0);
        let v = decode_verdict(&buf);
        assert!(!v.netns_ok);
        assert_eq!(v.netns_errno, SELFTEST_NET_IFACES);
        assert!(!verdict_errno_note(v.netns_errno).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn wi561_selftest_file_lifecycle() {
        // SelfTestFile: existuje po vytvorení, mizne po Drop (rovnako ako
        // RunDir — údržba v každej vetve).
        let tag = format!("ut-{}", std::process::id());
        let f = SelfTestFile::new(&tag).expect("self-test súbor sa má vytvoriť");
        assert!(f.path().exists());
        assert_eq!(std::fs::read(f.path()).unwrap(), b"wi561-selftest");
        let path = f.path().to_path_buf();
        drop(f);
        assert!(!path.exists(), "Drop musí súbor zmazať");
    }

    #[cfg(target_os = "linux")]
    #[test]
    // c_char = i8 (x86_64) / u8 (aarch64): `as u8` je na x86_64 reálny cast
    // (i8→u8), na aarch64 redundantný (u8→u8) — clippy::unnecessary_cast ho
    // flaguje len na aarch64. #[allow] je korektný na oboch arches (zámerný
    // cast; M3 re-review #5302).
    #[allow(clippy::unnecessary_cast)]
    fn wi561b_cstr_into_stack() {
        // Stack-buffer kópia (fork-safety v pre_exec): NUL-terminated,
        // presné bajty; príliš dlhý reťazec → false (buffer nedotknutý).
        let mut buf = [0 as libc::c_char; 32];
        assert!(cstr_into_stack("/usr/local/lib", &mut buf));
        let bytes: Vec<u8> = buf.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
        assert_eq!(bytes, b"/usr/local/lib");
        assert_eq!(buf[14], 0, "NUL terminator");
        // Príliš dlhý reťazec (33 znakov > 31 B buffer-u s NUL).
        let long = "x".repeat(33);
        assert!(!cstr_into_stack(&long, &mut buf));
    }

    #[test]
    fn wi561b_broad_allowlist_masks_and_paths() {
        // MASKY: broad allowlist práva ⊆ handled (base ABI — D-37 invariant
        // platí aj po 2c premenu LL_HANDLED na ll_handled_for_abi()).
        assert_eq!(
            LL_RULE_LIB_DIR & !ll_handled_for_abi(1),
            0,
            "lib-dir maska musí byť subset handled"
        );
        assert_eq!(LL_READ_FILE & !ll_handled_for_abi(1), 0);
        // Lib-dir maska = READ_FILE|READ_DIR|EXECUTE, ŽIADEN write bit.
        assert_eq!(LL_RULE_LIB_DIR & LL_WRITE_FILE, 0, "knižnice sa NESMÚ písať (director #6938)");
        assert_ne!(LL_RULE_LIB_DIR & LL_READ_DIR, 0);
        assert_ne!(LL_RULE_LIB_DIR & LL_EXECUTE, 0);
        // CESTY: všetky absoltú (fixed allowlist — director #6938).
        for d in LL_LIB_DIRS {
            assert!(d.starts_with('/'), "lib dir {} musí byť absolútna", d);
        }
        for f in LL_SYSTEM_FILES {
            assert!(f.starts_with('/'), "system file {} musí byť absolútna", f);
        }
        assert!(LL_LIB_DIRS.contains(&"/lib") && LL_LIB_DIRS.contains(&"/usr/lib"));
    }

    #[test]
    fn wi561_flags_are_honest_booleans() {
        // Flagy sú vždy pravdivé booly probe stavu (na tomto hosťovi môže
        // byť ktorákoľvek kombinácia — test netvrdí kernel feature, len
        // konzistenciu zdroja pravdy).
        let _ = network_isolation();
        let _ = fs_isolation();
        assert!(network_isolation() == network_isolation());
        assert!(fs_isolation() == fs_isolation());
    }
}