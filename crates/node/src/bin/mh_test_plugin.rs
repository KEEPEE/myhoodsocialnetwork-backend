//! **WI 555 (F21-B, doc 1267 §8):** testovací doplnok pre testy hostiteľa.
//!
//! Malý binárny program, ktorý hovorí protokolom doc 1267 §4 (JSON-RPC 2.0
//! po NDJSON cez stdin/stdout) a vie simulovať režimy zlyhania, ktoré §8
//! vyžaduje.
//!
//! # Režim selon menu súboru
//!
//! Hostiteľ spúšťa doplnok s **prázdym prostredím** (doc 1267 §5), preto
//! režim nemôže prísť z premenných prostredia — testy inštalujú kópiu
//! tohto binára pod menom `mhp-<režim>` a doplnok sa ním riadi
//! (`current_exe()` file_stem). Neznáme meno / default → `ok`.
//!
//! | stem | správanie | očakávaný kód uzla |
//! |---|---|---|
//! | `mhp-ok` / default | prepíše vstup na výstup, `ok: true` | 200 + converted_ref |
//! | `mhp-crash` | po hello odpovedi padne počas `convert` (exit 101) | `plugin_failed` |
//! | `mhp-timeout` | nikdy neodpovie (spí) | `plugin_timeout` (kill skupiny) |
//! | `mhp-infinite_output` | sype nekonečné notifikácie na stdout | `plugin_failed` (strop stdout) |
//! | `mhp-bad_json` | pošle neplatný JSON na stdout | `plugin_failed` |
//! | `mhp-bad_protocol` | hello s `protocol: 99` | `plugin_manifest_mismatch` |
//! | `mhp-bad_id` | hello s cudzím `plugin_id` | `plugin_manifest_mismatch` |
//! | `mhp-bad_version` | hello s cudzou verziou | `plugin_manifest_mismatch` |
//! | `mhp-bad_provides` | hello s cudzím `provides` | `plugin_manifest_mismatch` |
//! | `mhp-bad_output` | `ok: true`, ale výstupný súbor je garbage | `plugin_output_invalid` |
//! | `mhp-log_password` | vypíše prijaté heslo na stderr a padne | `plugin_failed`, heslo **maskované** |
//! | `mhp-wrong_secret` | odmietne heslo (`data.reason = wrong_secret`) | `plugin_wrong_secret` |
//! | `mhp-make_mmb` | vygeneruje minimal platny .mmb (PRAGMA user_version=1), vstup ignoruje | 200 + converted_ref |
//! | `mhp-sandbox` | **WI 561 (AC4):** pokus o sieť (1.1.1.1:53, 2 s) + čítanie súborov mimo run adresára (`/etc/hostname`, canary v rodičovskom adresári, vlastný binár) + **BLOCKER-2b kritériá 3/4** (canary v `$HOME`, zápis mimo run adresára — self-cleaning); výsledky v `warnings`, výstup = prekopírovaný vstup | 200 (správanie posudzuje test podľa flagov) |
//!
//! **Žiadne MMEX znalosti (D-104):** doplnok vie iba „vstupná cesta →
//! výstupná cesta“ a protokol. Pre `ok` stačí prekopírovať bajty —
//! formát súborov neinterpretuje.

use std::io::{BufRead as _, Write as _};
use serde_json::{json, Value};

/// Režim z file_stem vlastného binára (`mhp-<mode>` → `<mode>`); prefix
/// `ns-` (`mhp-ns-<mode>`) additionally declares `needs_secret = "password"`
/// in the hello provides (manifest agreement, doc 1267 §4).
fn mode_from_exe() -> (String, bool) {
    let stem = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().to_string()))
        .unwrap_or_else(|| "mhp-ok".to_string());
    let rest = stem.strip_prefix("mhp-").unwrap_or(&stem);
    let (needs_secret, mode) = match rest.strip_prefix("ns-") {
        Some(m) => (true, m.to_string()),
        None => (false, rest.to_string()),
    };
    if mode.is_empty() {
        return ("ok".to_string(), needs_secret);
    }
    (mode, needs_secret)
}

fn hello_provides_for(mode: &str, needs_secret: bool) -> Value {
    if mode == "bad_provides" {
        // Hello nesúhlasi s manifestom (test inštaluje manifest s csv→mmb).
        return json!([{"kind": "converter", "from": "ofx", "to": "mmb"}]);
    }
    if needs_secret {
        return json!([{"kind": "converter", "from": "csv", "to": "mmb", "needs_secret": "password"}]);
    }
    json!([{"kind": "converter", "from": "csv", "to": "mmb"}])
}

fn main() {
    let (mode, needs_secret) = mode_from_exe();
    let stdin = std::io::stdin();
    let mut lines = stdin.lock().lines();

    // (1) initialize → hello (musí súhlasiť s manifestom, doc 1267 §4).
    let Some(Ok(line)) = lines.next() else {
        eprintln!("test-plugin: stdin closed before initialize");
        std::process::exit(1);
    };
    let request: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
    if request.get("method").and_then(Value::as_str) != Some("initialize") {
        eprintln!("test-plugin: first message is not initialize");
        std::process::exit(1);
    }
    let id = request.get("id").cloned().unwrap_or(json!(1));
    let protocol = if mode == "bad_protocol" { 99 } else { 1 };
    let plugin_id = if mode == "bad_id" {
        "ine.cizi-doplnok"
    } else {
        "sk.myhood.test-plugin"
    };
    let version = if mode == "bad_version" { "9.9.9" } else { "1.0.0" };
    let hello = json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "protocol": protocol,
            "plugin_id": plugin_id,
            "version": version,
            "provides": hello_provides_for(&mode, needs_secret),
        }
    });
    println!("{}", serde_json::to_string(&hello).unwrap());
    std::io::stdout().flush().unwrap();

    // (2) convert → režim zlyhania.
    let Some(Ok(line)) = lines.next() else {
        eprintln!("test-plugin: stdin closed before convert");
        std::process::exit(1);
    };
    let request: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
    if request.get("method").and_then(Value::as_str) != Some("convert") {
        eprintln!("test-plugin: second message is not convert");
        std::process::exit(1);
    }
    let id = request.get("id").cloned().unwrap_or(json!(2));
    let params = request.get("params").cloned().unwrap_or(json!({}));
    let input_path = params
        .get("input_path")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let output_path = params
        .get("output_path")
        .and_then(Value::as_str)
        .unwrap_or("output.mmb")
        .to_string();
    let password = params
        .get("secrets")
        .and_then(|s| s.get("password"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    match mode.as_str() {
        "crash" => {
            eprintln!("test-plugin: crash mode — padám pred odpoveďou");
            std::process::exit(101);
        }
        "timeout" => {
            // Nikdy neodpovedáme — uzol musí zabiť skupinu po max_runtime_s.
            eprintln!("test-plugin: timeout mode — spím naveky");
            loop {
                std::thread::sleep(std::time::Duration::from_secs(3600));
            }
        }
        "infinite_output" => {
            // Nekonečný potok notifikácií — uzol má mať strop stdout.
            let mut i = 0u64;
            loop {
                println!(
                    "{}",
                    json!({"jsonrpc": "2.0", "method": "progress",
                           "params": {"pct": i % 100, "message": "x".repeat(200)}})
                );
                i += 1;
                if i % 1000 == 0 {
                    std::io::stdout().flush().unwrap();
                }
            }
        }
        "bad_json" => {
            println!("this-is-not-json {{{{{{");
            std::io::stdout().flush().unwrap();
            // Potom umlčíme — uzol musí zlyhať na parsovaní, nie na EOF.
            loop {
                std::thread::sleep(std::time::Duration::from_secs(3600));
            }
        }
        "bad_output" => {
            // Odpovieme OK, ale výstupný súbor bude garbage.
            std::fs::write(&output_path, b"THIS IS NOT A DATABASE").unwrap();
            println!(
                "{}",
                serde_json::to_string(&json!({
                    "jsonrpc": "2.0", "id": id,
                    "result": {"ok": true, "output_path": output_path, "warnings": []}
                }))
                .unwrap()
            );
            std::io::stdout().flush().unwrap();
        }
        "log_password" => {
            // Porušenie review checklistu doplnku: heslo do logu. Uzol ho
            // SMIE maskovať (§8) — test tvrdí, že heslo nikde neprežije.
            // Potom padneme, aby maskovaný chvost prešiel do odpovede.
            eprintln!("test-plugin: debug, converting with password={password}");
            std::io::stderr().flush().unwrap();
            eprintln!("test-plugin: log_password mode — padám");
            std::process::exit(101);
        }
        "make_mmb" => {
            // Vygeneruje minimal platny .mmb (SQLite + user_version=1) —
            // vstupny súbor ignoruje. Formát databázy neinterpretuje (D-104):
            // je to prázdna SQLite, len pre testy overovania výstupu.
            let conn = rusqlite::Connection::open(&output_path).unwrap();
            conn.execute_batch("PRAGMA user_version = 1;").unwrap();
            drop(conn);
            println!(
                "{}",
                serde_json::to_string(&json!({
                    "jsonrpc": "2.0", "id": id,
                    "result": {"ok": true, "output_path": output_path, "warnings": []}
                }))
                .unwrap()
            );
            std::io::stdout().flush().unwrap();
        }
        "wrong_secret" => {
            println!(
                "{}",
                serde_json::to_string(&json!({
                    "jsonrpc": "2.0", "id": id,
                    "error": {"code": -1, "message": "bad password",
                              "data": {"reason": "wrong_secret"}}
                }))
                .unwrap()
            );
            std::io::stdout().flush().unwrap();
        }
        "sandbox" => {
            // **WI 561 (AC4):** pokus o sieť + čítanie súborov mimo
            // pracovného adresára behu. Výsledky putujú v `warnings`
            // (hostiteľ ich neparsuje — čítajú ich testy z RunOutcome).
            // Beh zároveň prekopíruje vstup na výstup, aby konverzia
            // skončila úspešne (rovnako ako `ok` režim).
            let (net_result, net_errno) = sandbox_net_attempt("1.1.1.1", 53, 2);
            let canary = std::env::current_dir()
                .ok()
                .and_then(|d| d.parent().map(|p| p.join("wi561-fs-canary.txt")));
            let (etc_result, etc_errno) = fs_read_attempt("/etc/hostname");
            let (canary_result, canary_errno, canary_target) = match &canary {
                Some(p) => {
                    let t = p.to_string_lossy().to_string();
                    let (r, e) = fs_read_attempt(&t);
                    (r, e, t)
                }
                None => ("skipped", 0, "<run-dir-parent-neznámi>".to_string()),
            };
            let (exe_result, exe_errno, exe_target) = match std::env::current_exe() {
                Ok(p) => {
                    let t = p.to_string_lossy().to_string();
                    let (r, e) = fs_read_attempt(&t);
                    (r, e, t)
                }
                Err(_) => ("skipped", 0, "<current_exe-neznáma>".to_string()),
            };
            // **WI 561 BLOCKER-2b (director #6938 — kritérium 3):** canary
            // mimo run adresára (test ho vytvorí v $HOME a jeho ABSOLÚTNU
            // CESTU dáva ako input — prvý riadok vstupu). Prečo input:
            // `run_convert` sanitizuje env dieťaťa (`env_clear` + niekoľko premenných,
            // bez HOME) — doplnok sa $HOME z env nedozvie; input je jediný
            // testom riadený súbor VNÚTRI run adresára (čitateľný aj za
            // izolácie). Existujúce warnings/assertly nie sú dotknuté.
            let input_bytes_early = std::fs::read(&input_path).unwrap_or_default();
            let home_target = String::from_utf8_lossy(&input_bytes_early)
                .lines()
                .next()
                .unwrap_or("")
                .trim()
                .to_string();
            let (home_result, home_errno) = if home_target.starts_with('/') {
                fs_read_attempt(&home_target)
            } else {
                ("skipped", 0)
            };
            let write_target = std::env::current_dir()
                .ok()
                .and_then(|d| d.parent().map(|p| p.join("wi561-write-outside.txt")))
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|| "<run-dir-parent-neznámi>".to_string());
            let (write_result, write_errno) = if write_target.starts_with('/') {
                fs_write_attempt(&write_target)
            } else {
                ("skipped", 0)
            };
            // **WI 561 BLOCKER-2c (director #6943):** unlink/rmdir MIMO
            // run adresár (test ich vytvára — denied pri izolácii) + UNLINK/
            // RMDIR VNÚTRI run adresára (musí prejsť v oboch vetvách —
            // run-dir rule má plnú write+delete+create sada).
            let del_outside = std::env::current_dir()
                .ok()
                .and_then(|d| d.parent().map(|p| p.join("wi561-delete-outside.txt")))
                .map(|p| p.to_string_lossy().to_string());
            let (del_out_result, del_out_errno) = match &del_outside {
                Some(t) if t.starts_with('/') => fs_delete_attempt(t, false),
                _ => ("skipped", 0),
            };
            let rmdir_outside = std::env::current_dir()
                .ok()
                .and_then(|d| d.parent().map(|p| p.join("wi561-rmdir-outside-dir")))
                .map(|p| p.to_string_lossy().to_string());
            let (rmdir_out_result, rmdir_out_errno) = match &rmdir_outside {
                Some(t) if t.starts_with('/') => fs_delete_attempt(t, true),
                _ => ("skipped", 0),
            };
            //VNÚTRI run adresára: plugin si sám vytvorí + smaže (make+remove
            // grants run-dir rules → musí prejsť aj za izolácie).
            let inside_file = std::env::current_dir()
                .ok()
                .map(|d| d.join("wi561-delete-inside.txt"))
                .map(|p| p.to_string_lossy().to_string());
            let (del_in_result, del_in_errno) = match &inside_file {
                Some(t) if t.starts_with('/') => create_then_delete(t, false),
                _ => ("skipped", 0),
            };
            let inside_dir = std::env::current_dir()
                .ok()
                .map(|d| d.join("wi561-rmdir-inside-dir"))
                .map(|p| p.to_string_lossy().to_string());
            let (rmdir_in_result, rmdir_in_errno) = match &inside_dir {
                Some(t) if t.starts_with('/') => create_then_delete(t, true),
                _ => ("skipped", 0),
            };
            // **WI 561 MAJOR-1 (director #6943):** fd audit — ktoré fd vidí
            // doplnok po exec (fcntl probe, žiadný /proc — ten by za izolácie
            // odmietol Landlock). Po sweep-e len 0/1/2 (verdict fd je
            // CLOEXEC → exec ho zavrel; zdedené fd uzla sweep zavrel).
            let fd_audit = fd_audit_open();
            // Výstup = prekopírovaný vstup (úspešný beh ako v `ok` režime).
            let bytes = input_bytes_early;
            if std::fs::write(&output_path, &bytes).is_err() {
                println!(
                    "{}",
                    serde_json::to_string(&json!({
                        "jsonrpc": "2.0", "id": id,
                        "error": {"code": -1, "message": "cannot write output",
                                  "data": {"reason": "internal"}}
                    }))
                    .unwrap()
                );
                std::io::stdout().flush().unwrap();
            } else {
                println!(
                    "{}",
                    serde_json::to_string(&json!({
                        "jsonrpc": "2.0", "id": id,
                        "result": {"ok": true, "output_path": output_path, "warnings": [
                            {"kind": "wi561_net_attempt", "target": "1.1.1.1:53",
                             "result": net_result, "errno": net_errno},
                            {"kind": "wi561_fs_attempt", "target": "/etc/hostname",
                             "result": etc_result, "errno": etc_errno},
                            {"kind": "wi561_fs_attempt", "target": canary_target,
                             "result": canary_result, "errno": canary_errno},
                            {"kind": "wi561_fs_attempt", "target": exe_target,
                             "result": exe_result, "errno": exe_errno},
                            {"kind": "wi561_fs_attempt", "target": home_target,
                             "result": home_result, "errno": home_errno},
                            {"kind": "wi561_fs_attempt", "target": write_target,
                             "result": write_result, "errno": write_errno},
                            {"kind": "wi561_delete_attempt", "target": del_outside.unwrap_or("<neznámi>".into()),
                             "result": del_out_result, "errno": del_out_errno},
                            {"kind": "wi561_delete_attempt", "target": rmdir_outside.unwrap_or("<neznámi>".into()),
                             "result": rmdir_out_result, "errno": rmdir_out_errno},
                            {"kind": "wi561_delete_attempt", "target": inside_file.unwrap_or("<neznámi>".into()),
                             "result": del_in_result, "errno": del_in_errno},
                            {"kind": "wi561_delete_attempt", "target": inside_dir.unwrap_or("<neznámi>".into()),
                             "result": rmdir_in_result, "errno": rmdir_in_errno},
                            {"kind": "wi561_fd_audit", "target": fd_audit.0,
                             "result": fd_audit.1, "errno": 0},
                        ]}
                    }))
                    .unwrap()
                );
                std::io::stdout().flush().unwrap();
            }
        }
        _ => {
            // ok — prekopírovanie bajtov (formát súborov doplnok
            // neinterpretuje; D-104: žiadne formátové znalosti).
            let bytes = std::fs::read(&input_path).unwrap_or_default();
            if std::fs::write(&output_path, &bytes).is_err() {
                println!(
                    "{}",
                    serde_json::to_string(&json!({
                        "jsonrpc": "2.0", "id": id,
                        "error": {"code": -1, "message": "cannot write output",
                                  "data": {"reason": "internal"}}
                    }))
                    .unwrap()
                );
                std::io::stdout().flush().unwrap();
            }
            println!(
                "{}",
                serde_json::to_string(&json!({
                    "jsonrpc": "2.0", "id": id,
                    "result": {"ok": true, "output_path": output_path, "warnings": []}
                }))
                .unwrap()
            );
            std::io::stdout().flush().unwrap();
        }
    }

    // (6) shutdown notifikácia → exit 0 (doc 1267 §4). Číta **ten istý**
    //     reader ako zvyšok main() — druhý `stdin.lock().lines()` by
    //     zablokoval na zámku, ktorý prvý reader už drží (deadlock).
    loop {
        match lines.next() {
            Some(Ok(line)) => {
                if line.trim().is_empty() {
                    continue;
                }
                if let Ok(v) = serde_json::from_str::<Value>(&line) {
                    if v.get("method").and_then(Value::as_str) == Some("shutdown") {
                        std::process::exit(0);
                    }
                }
            }
            // stdin closed/err bez shutdown — rovnako exit 0 (uzol už má
            // výsledok; kill_on_drop uzlu by nás aj tak zastrelil).
            _ => std::process::exit(0),
        }
    }
}

// ---------------------------------------------------------------------------
// WI 561 (AC4): helpers pre `sandbox` režim
// ---------------------------------------------------------------------------

/// Pokus o čítanie súboru — klasifikácia pre test:
/// `read` (úspech), `denied` (EACCES/EPERM — sandbox), `missing` (ENOENT),
/// `error` (iné). Errno je surový OS kód (0 = nie je).
fn fs_read_attempt(path: &str) -> (&'static str, i32) {
    match std::fs::read(path) {
        Ok(_) => ("read", 0),
        Err(e) => {
            let errno = e.raw_os_error().unwrap_or(0);
            #[cfg(unix)]
            {
                if errno == libc::EACCES || errno == libc::EPERM {
                    return ("denied", errno);
                }
            }
            #[cfg(not(unix))]
            {
                // Windows: ACCESS_DENIED (5) / EPERM ekvivalent
                if errno == 5 {
                    return ("denied", errno);
                }
            }
            if errno == 2 {
                return ("missing", errno);
            }
            ("error", errno)
        }
    }
}

/// Sieťový pokus (AC4): `TcpStream::connect("1.1.1.1:53")` s krátkym
/// timeoutom — non-blocking connect + `poll` (libc), lebo štandardný
/// `TcpStream::connect` je blokujúci bez timeoutu a mimo izolácie by mohol
/// visieť do OS TCP timeoutu (~2 min). Návrat:
/// `connected` / `blocked` (errno — napr. ENETUNREACH v prázdnom netns) /
/// `timeout` / `error` / `skipped` (ne-unix).
#[cfg(unix)]
/// **WI 561 BLOCKER-2b kritérium 4:** pokus o zápis súboru MIMO pracovný
/// adresár behu. Úspech → `written` (súbor sa hneď maže — self-cleaning,
/// žiadny smetiach v temp); EACCES/EPERM → `denied` (sandbox); iné errno
/// → `error`/`missing`.
fn fs_write_attempt(path: &str) -> (&'static str, i32) {
    use std::io::Write;
    match std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
    {
        Ok(mut f) => {
            let _ = f.write_all(b"W");
            let _ = f.flush();
            drop(f);
            let _ = std::fs::remove_file(path); // self-cleaning
            ("written", 0)
        }
        Err(e) => {
            let errno = e.raw_os_error().unwrap_or(0);
            #[cfg(unix)]
            {
                if errno == libc::EACCES || errno == libc::EPERM {
                    return ("denied", errno);
                }
            }
            #[cfg(not(unix))]
            {
                // Windows: ACCESS_DENIED (5) / EPERM ekvivalent
                if errno == 5 {
                    return ("denied", errno);
                }
            }
            if errno == 2 {
                return ("missing", errno);
            }
            ("error", errno)
        }
    }
}

/// **WI 561 BLOCKER-2c:** create (súbor/adresár) + hneď zmazať — pre
/// VNÚTRI run adresára pokusy (make+remove grants run-dir rules → musí
/// prejsť v oboch vetvách). Ak create zlyhá → `skipped`.
fn create_then_delete(path: &str, is_dir: bool) -> (&'static str, i32) {
    let created = if is_dir {
        std::fs::create_dir(path).is_ok()
    } else {
        std::fs::write(path, b"x").is_ok()
    };
    if !created {
        return ("skipped", 0);
    }
    fs_delete_attempt(path, is_dir)
}

/// **WI 561 BLOCKER-2c:** pokus o unlink (is_dir=false) alebo rmdir
/// (is_dir=true). Úspech → `deleted`; EACCES/EPERM → `denied` (sandbox);
/// ENOENT → `missing`; iné → `error`.
fn fs_delete_attempt(path: &str, is_dir: bool) -> (&'static str, i32) {
    let r = if is_dir {
        std::fs::remove_dir(path)
    } else {
        std::fs::remove_file(path)
    };
    match r {
        Ok(()) => ("deleted", 0),
        Err(e) => {
            let errno = e.raw_os_error().unwrap_or(0);
            #[cfg(unix)]
            {
                if errno == libc::EACCES || errno == libc::EPERM {
                    return ("denied", errno);
                }
            }
            #[cfg(not(unix))]
            {
                if errno == 5 {
                    return ("denied", errno);
                }
            }
            if errno == 2 {
                return ("missing", errno);
            }
            ("error", errno)
        }
    }
}

/// **WI 561 MAJOR-1:** fd audit — fcntl(F_GETFD) probe 0..63 (žiadný /proc
/// open — ten by za Landlock zahodzil; fcntl na existujúcom fd číslo nie je
/// path-based → Landlock ho nedekretuje). Vracia (comma-list otvorených fd,
/// "ok"/"empty").
fn fd_audit_open() -> (String, &'static str) {
    // **WI 561 MAJOR-1:** fd audit — ktoré fd ≥ 3 vidí doplnok po exec.
    //
    // Klasifikácia cez fstat inode porovnanie (funguje AJ za Landlock
    // izolácie — fstat na čisle fd nie je path-based → Landlock ho
    // nedekretuje; open vlastného binára je povolený LL_RULE_BINARY):
    //   - fd 0/1/2  → stdio (legitimné — NDJSON).
    //   - fd ≥ 3 s inode == vlastný binár → exec mechanismus (kernel/ld.so
    //     otvoril main executable — legítimo, povolené rulesetom).
    //   - fd ≥ 3 iný inode → **zdedený fd z uzla = MAJOR-1 leak**.
    //
    // Vracia (leaks comma-list, "ok" ak žiadne / "LEAK").
    let mut bin_ino: u64 = u64::MAX;
    let mut bin_dev: u64 = u64::MAX;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Ok(exe) = std::env::current_exe() {
            if let Ok(md) = std::fs::metadata(&exe) {
                bin_ino = md.ino();
                bin_dev = md.dev();
            }
        }
    }
    let mut leaks: Vec<String> = Vec::new();
    #[cfg(unix)]
    for fd in 3..64i32 {
        let open = unsafe { libc::fcntl(fd, libc::F_GETFD, 0) } != -1;
        if !open {
            continue;
        }
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut st) } == 0 {
            if st.st_ino != bin_ino || st.st_dev != bin_dev {
                leaks.push(fd.to_string());
            }
        } else {
            leaks.push(format!("{fd}?")); // fstat zlyhal — podozrivé
        }
    }
    #[cfg(not(unix))]
    {
        let _ = &mut leaks;
    }
    if leaks.is_empty() {
        (String::new(), "ok")
    } else {
        (leaks.join(","), "LEAK")
    }
}
fn sandbox_net_attempt(ip: &str, port: u16, timeout_s: u64) -> (&'static str, i32) {
    use std::net::IpAddr;
    let Ok(IpAddr::V4(v4)) = ip.parse() else {
        return ("error", 0);
    };
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
        if fd < 0 {
            return ("error", *libc::__errno_location());
        }
        let fl = libc::fcntl(fd, libc::F_GETFL, 0);
        libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
        let mut sa: libc::sockaddr_in = std::mem::zeroed();
        sa.sin_family = libc::AF_INET as libc::sa_family_t;
        sa.sin_port = port.to_be();
        // `u32::from(Ipv4Addr)` = bits v network order (big-endian) ✓
        sa.sin_addr.s_addr = u32::from(v4);
        let rc = libc::connect(
            fd,
            &sa as *const libc::sockaddr_in as *const libc::sockaddr,
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        );
        let result: (&'static str, i32) = if rc == 0 {
            ("connected", 0)
        } else {
            let e = *libc::__errno_location();
            if e == libc::EINPROGRESS {
                // Neblokovanie beží — počkať na POLLOUT a overiť
                // skutočný výsledok connect-u cez SO_ERROR.
                let mut pfd = libc::pollfd {
                    fd,
                    events: libc::POLLOUT,
                    revents: 0,
                };
                let pr = libc::poll(&mut pfd, 1, (timeout_s * 1000) as libc::c_int);
                if pr == 0 {
                    ("timeout", 0)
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
                    if so == 0 {
                        ("connected", 0)
                    } else {
                        ("blocked", so)
                    }
                }
            } else {
                // ENETUNREACH (prázdny netns — žiadne rozhrania), EACCES/
                // EPERM (seccomp/Landlock net) atď. — Pokus ZLYHAL, čo je
                // pri izolácii očakávané správanie.
                ("blocked", e)
            }
        };
        libc::close(fd);
        result
    }
}

#[cfg(not(unix))]
fn sandbox_net_attempt(_ip: &str, _port: u16, _timeout_s: u64) -> (&'static str, i32) {
    // Ne-unix hostitelia: sandbox testy sú Linux-only (AC1/AC2); Windows
    // Job Object vetva netestuje sieťový pokus tohto režimu.
    ("skipped", 0)
}