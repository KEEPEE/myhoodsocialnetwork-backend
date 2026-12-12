//! **WI 445 — stráž: helpery `req_str` / `name_of` / `note_of` sa smú
//! definovať len v zdieľanom module `src/modules/finance/fields.rs`, a to
//! najviac raz.**
//!
//! Pred WI 445 malo `req_str` 8 definícií, `name_of` 5 a `note_of` 4 — a
//! `note_of` znamenalo na rôznych miestach tri rôzne veci (len overí /
//! vráti hodnotu / číta pevný kľúč bez parametra). Pri čítaní
//! `note_of(data, "note")?` sa nedalo vedieť, ktorý význam platí, a presun
//! riadku medzi modulmi menil správanie bez zmeny textu. Karta 445 to
//! upratala: rovnaký význam = jedna definícia vo `fields.rs`, iný význam =
//! iné meno. Táto stráž drží, aby sa kópia nevrátila.
//!
//! Ako to funguje (vzor `finance_wi504_fin_setting_insert_guard.rs`):
//! 1. skenuje všetky `.rs` pod `crates/*/src/` (produkcia, nie testy);
//! 2. stripuje komentáre (`//`, `//!`, `///`, `/* */` vnorené, cez riadky)
//!    **aj obsah reťazcových literálov** — hľadá sa definícia v kóde, nie
//!    text;
//! 3. definícia = token `fn`, medzery, meno helpera a hneď `(` alebo `<`;
//! 4. každý nález mimo `fields.rs` a každá druhá definícia toho istého mena
//!    sa vypíše so súborom a riadkom;
//! 5. poistka: vzorkové riadky (kód nájsť musí, komentár a reťazec nesmie)
//!    a známa definícia `req_str` vo `fields.rs` musí byť nájdená práve raz
//!    — rozbitý sken nesmie dať tichú zelenú.

use std::path::{Path, PathBuf};

/// Mená helperov, ktoré smú žiť len vo `fields.rs`.
const NAMES: [&str; 3] = ["req_str", "name_of", "note_of"];

/// Jediný povolený domov (relatívne k `crates/`).
const HOME: &str = "node/src/modules/finance/fields.rs";

#[derive(Default)]
struct StripState {
    block_depth: usize,
    in_str: bool,
}

/// Kódová časť riadku: bez komentárov a bez obsahu reťazcov (úvodzovky
/// ostanú, aby sa tokeny nezlepili).
fn code_only(line: &str, st: &mut StripState) -> String {
    let mut out = String::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if st.block_depth > 0 {
            match c {
                '/' if chars.peek() == Some(&'*') => {
                    chars.next();
                    st.block_depth += 1;
                }
                '*' if chars.peek() == Some(&'/') => {
                    chars.next();
                    st.block_depth -= 1;
                }
                _ => {}
            }
            continue;
        }
        if st.in_str {
            match c {
                '\\' => {
                    chars.next();
                }
                '"' => {
                    st.in_str = false;
                    out.push(c);
                }
                _ => {}
            }
            continue;
        }
        match c {
            '"' => {
                st.in_str = true;
                out.push(c);
            }
            '/' => match chars.peek() {
                Some('*') => {
                    chars.next();
                    st.block_depth = 1;
                }
                Some('/') => break,
                _ => out.push(c),
            },
            _ => out.push(c),
        }
    }
    out
}

/// Vráti meno helpera, ak kódový riadok obsahuje jeho definíciu.
fn defines(code: &str) -> Vec<&'static str> {
    let mut found = Vec::new();
    for name in NAMES {
        let mut rest = code;
        while let Some(pos) = rest.find("fn ") {
            let before_ok = pos == 0
                || !rest[..pos]
                    .chars()
                    .last()
                    .map(|c| c.is_alphanumeric() || c == '_')
                    .unwrap_or(false);
            let after = rest[pos + 3..].trim_start();
            if before_ok {
                if let Some(tail) = after.strip_prefix(name) {
                    if tail.starts_with('(') || tail.starts_with('<') {
                        found.push(name);
                    }
                }
            }
            rest = &rest[pos + 3..];
        }
    }
    found
}

fn scan_text(text: &str) -> Vec<(usize, &'static str)> {
    let mut st = StripState::default();
    let mut hits = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let code = code_only(line, &mut st);
        for name in defines(&code) {
            hits.push((i + 1, name));
        }
    }
    hits
}

fn collect_rs(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("stráž nevie čítať adresár {}: {e}", dir.display()))
    {
        let p = entry
            .unwrap_or_else(|e| panic!("adresár {}: chybný záznam: {e}", dir.display()))
            .path();
        if p.is_dir() {
            collect_rs(&p, out);
        } else if p.extension().map(|e| e == "rs").unwrap_or(false) {
            out.push(p);
        }
    }
}

#[test]
fn helpery_parnia_len_v_fields() {
    // === 0) poistka, že sken funguje ======================================
    assert_eq!(
        scan_text("fn req_str<'a>(data: &'a Value, key: &str) -> Result<&'a str, E> {"),
        vec![(1, "req_str")],
        "stráž nenájde vzorovú definíciu — sken je rozbitý"
    );
    assert_eq!(scan_text("pub(crate) fn note_of(data: &Value) {").len(), 1);
    assert!(
        scan_text("// fn name_of(data: &Value)").is_empty(),
        "riadkový komentár"
    );
    assert!(
        scan_text("/// fn name_of(data: &Value)").is_empty(),
        "doc komentár"
    );
    assert!(
        scan_text("/* fn name_of(\n fn note_of( */").is_empty(),
        "blokový komentár"
    );
    assert!(scan_text("let s = \"fn req_str(\";").is_empty(), "reťazec");
    assert!(
        scan_text("fn req_string(data: &Value)").is_empty(),
        "iné meno s prefixom"
    );
    assert!(
        scan_text("fn check_note_of(data: &Value)").is_empty(),
        "iné meno so sufixom"
    );
    assert!(
        scan_text("let x = req_str(data, \"k\")?;").is_empty(),
        "volanie nie je definícia"
    );

    // === 1) sken produkcie ================================================
    let crates_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files = Vec::new();
    for entry in std::fs::read_dir(&crates_dir).expect("crates/") {
        let src = entry.expect("crates/ záznam").path().join("src");
        if src.is_dir() {
            collect_rs(&src, &mut files);
        }
    }
    files.sort();
    assert!(
        files
            .iter()
            .any(|p| p.ends_with("modules/finance/fields.rs")),
        "stráž nevidí {HOME} — sken je rozbitý"
    );

    let mut outside = Vec::new();
    let mut in_home = Vec::new();
    for p in &files {
        let rel = p
            .strip_prefix(&crates_dir)
            .unwrap_or(p)
            .to_string_lossy()
            .replace('\\', "/");
        let text = std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{rel}: {e}"));
        for (line, name) in scan_text(&text) {
            if rel == HOME {
                in_home.push((line, name));
            } else {
                outside.push(format!("{rel}:{line} fn {name}"));
            }
        }
    }

    // === 2) poistka: známa definícia vo fields.rs ========================
    assert_eq!(
        in_home.iter().filter(|(_, n)| *n == "req_str").count(),
        1,
        "{HOME} musí mať práve jednu definíciu req_str (zdieľaný helper), \
         nájdené: {in_home:?}"
    );

    // === 3) invariant =====================================================
    assert!(
        outside.is_empty(),
        "helpery req_str/name_of/note_of sa smú definovať len v {HOME} (WI 445). \
         Ak má funkcia iný význam, daj jej iné meno; ak rovnaký, použi \
         `super::fields::…`. Nálezy:\n{}",
        outside.join("\n")
    );
    for name in NAMES {
        let lines: Vec<usize> = in_home
            .iter()
            .filter(|(_, n)| *n == name)
            .map(|(l, _)| *l)
            .collect();
        assert!(
            lines.len() <= 1,
            "{HOME}: {name} je definované {}× (riadky {lines:?}) — jedno meno, jeden význam",
            lines.len()
        );
    }
}
