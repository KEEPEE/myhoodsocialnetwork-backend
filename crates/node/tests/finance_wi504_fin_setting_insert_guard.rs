//! **WI 504 — stráž: `INSERT INTO fin_setting` sa v produkčnom kóde
//! vyskytuje práve raz.**
//!
//! Rebuild (`rebuild_projection`, WI 372 / rozhodnutie #5799) mažie
//! `fin_setting` per kniha (`DELETE FROM fin_setting WHERE book_id = ?1`)
//! a replay ju postaví znova z op-logu. To je bezpečné **len dovtedy**,
//! kým každá hodnota v tabuľke vzniká operáciou — teda kým existuje
//! práve jeden produkčný `INSERT INTO fin_setting` (dnes je ním `apply`
//! operácie `book_setting_set` v `src/modules/finance/book_setting.rs`).
//! Pridanie druhého insertu mimo operáciu (seed, „rýchla" záplata,
//! migrácia predvyplňujúca hodnoty) by **ticho stratilo dáta pri každom
//! rebuilde**: wipe ich zmaže a replay ich nevráti, lebo k nim nie je
//! operácia v logu. Behaviorálny test `wi372_snimka_bez_nastavenia_
//! ostane_prazdna_po_rebuilde` pinuje konkrétny snapshot, nie tento
//! invariant — preto karta 504 pridáva trvalú zdrojovú stráž.
//!
//! Ako to funguje (sken z disku, vzor `finance_wi521_mmex_id_read_guard.rs`):
//! 1. skenuje **produkciu**: všetky `.rs` súbory pod `crates/*/src/`
//!    (všetky crate-y workspace), **nie** `crates/*/tests/**` — testové
//!    súbory priamu repliku reťazca obsahujú zámere (tri z nich priamo
//!    píšu do `fin_setting` skrátenou cestou, nie produkčnou);
//! 2. **stripuje komentáre** (riadkové `//` vrátane `//!`, blokové
//!    `/* */` vrátane vnorenia, cez riadky) — stráž číta kód, nie text.
//!    Dôvod nie je kozmetika: stráž
//!    `wi316_straz_emisia_obalky_nesmie_menovat_tabulku` sa raz spustila
//!    sama na sebe práve preto, že jej dokument reťazec menuje (WI 331).
//!    Reťazec v reťazcovom literáli naopak počítame — produkčný insert
//!    žije práve v literáli;
//! 3. zakázaný reťazec skladá z `concat!` fragmentov, aby tento súbor
//!    neobsahoval jeho celok — ani keby sa skenoval sám (poistka v kroku 5);
//! 4. trvá na počte **presne 1** a pri nezhode vypíše **súbor a riadok
//!    každého nálezu** — kto druhý insert pridá, hneď vidí, čo zrušiť;
//! 5. **overí, že sken sám funguje**: vlastné vzorkové riadky (kód musí
//!    nájsť, komentár nájsť nesmie) a známy výskyt v
//!    `src/modules/finance/book_setting.rs`. Ak sken zrel, test padne
//!    hlasne — nie mlčí (vzor: poistka unikátnosti kotvy v
//!    `src/modules/finance/rest_stocks.rs`, WI 431 N4-3).
//!
//! Čo stráž **nechytá** (vedomé hranice, nie chyba): obfuskované tvary
//! (`insert into`, `INSERT  INTO` s dvojitou medzerou, reťazec zložený
//! za behu, `format!`-ová skladba mena tabuľe). Produkčná konvencia
//! repozitára píše SQL doslovne veľkými písmenami; dynamické skladanie
//! mena tabuľe je zakázané inými kartami (WI 372 cenzus).
//!
//! **Predloha uvádzaná v karte 504 (`UPDATE fin_stock` skenovací test)
//! v repozitári neexistuje — zmerané `git log --all -S "UPDATE fin_stock"`;
//! skutočná predloha je `finance_wi521_mmex_id_read_guard.rs`.**

use std::path::{Path, PathBuf};

/// Zakázaný reťazec — zložený z fragmentov, aby tento zdrojový súbor
/// neobsahoval jeho celok (WI 331: stráž, ktorá menuje svoj vzorek
/// doslovne, sa chytí do vlastného skenu).
const NEEDLE: &str = concat!("INSERT INTO fin_", "setting");

/// Nález: súbor, riadok (1-based) a kódový rezk riadku bez komentárov.
struct Hit {
    file: String,
    line: usize,
    code: String,
}

/// Stav stripovania, prenášaný cez riadky (blokový komentár aj reťazec
/// môžu pokračovať na ďalšom riadku).
#[derive(Default)]
struct StripState {
    in_block: bool,
    block_depth: usize,
    in_str: bool,
}

/// Vráti len kódovú časť riadku: bez `//`-komentárov (vrátane `//!`),
/// bez blokových komentárov (`/* */`, vnorené), **s** obsahom reťazcov
/// (produkčný insert žije v reťazcovom literáli). `//` vnútri reťazca
/// komentárom nie je.
fn code_only(line: &str, st: &mut StripState) -> String {
    let mut out = String::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if st.in_block {
            match c {
                '/' if chars.peek() == Some(&'*') => {
                    chars.next();
                    st.block_depth += 1;
                }
                '*' if chars.peek() == Some(&'/') => {
                    chars.next();
                    st.block_depth -= 1;
                    if st.block_depth == 0 {
                        st.in_block = false;
                    }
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
                _ => out.push(c),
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
                    st.in_block = true;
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

fn scan_text(file: &str, text: &str) -> Vec<Hit> {
    let mut st = StripState::default();
    let mut hits = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let code = code_only(line, &mut st);
        if code.contains(NEEDLE) {
            hits.push(Hit {
                file: file.to_string(),
                line: i + 1,
                code: code.trim().to_string(),
            });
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
fn wi504_straz_produkcny_insert_do_fin_setting_prave_raz() {
    // === 0) poistka, že sken funguje — vzorkové riadky ==================
    // Kód s reťazcom MUSÍ byť nájdený; komentáre ho nájsť NESMÚ. Bez
    // týchto troch riadkov by rozbitý sken znamenal tichú nulu nálezov
    // a zelenú stráž (WI 331: stráž, ktorá klame, je horšia ako žiadna).
    let sample_code = format!(
        "conn.execute(\"{NEEDLE} (book_id, key, value) VALUES (?1, ?2, ?3)\", params![b, k, v])?;"
    );
    assert_eq!(
        scan_text("vzorka", &sample_code).len(),
        1,
        "stráž nenájde vlastný vzorkový kódový riadok — sken je rozbitý"
    );
    assert!(
        scan_text("vzorka", &format!("// {NEEDLE} sa tu len menuje")).is_empty(),
        "stráž počíta riadkový komentár — stripovanie je rozbité"
    );
    assert!(
        scan_text("vzorka", &format!("//! {NEEDLE}")).is_empty(),
        "stráž počíta doc komentár — stripovanie je rozbité"
    );
    assert!(
        scan_text("vzorka", &format!("/* {NEEDLE} */")).is_empty(),
        "stráž počíta blokový komentár — stripovanie je rozbité"
    );
    assert!(
        scan_text(
            "vzorka",
            &format!("/* otvoreny {NEEDLE}\n a na druhom riadku {NEEDLE} */")
        )
        .is_empty(),
        "stráž počíta blokový komentár cez riadky — stripovanie je rozbité"
    );

    // === 1) sken produkcie: crates/*/src/**/*.rs =========================
    let crates_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates");
    assert!(
        crates_dir.is_dir(),
        "stráž nevidí adresár {} — sken je rozbitý",
        crates_dir.display()
    );
    let mut src_dirs: Vec<PathBuf> = Vec::new();
    for entry in std::fs::read_dir(&crates_dir)
        .unwrap_or_else(|e| panic!("stráž nevie čítať {}: {e}", crates_dir.display()))
    {
        let p = entry.expect("záznam crates/").path();
        if p.join("src").is_dir() {
            src_dirs.push(p.join("src"));
        }
    }
    src_dirs.sort();
    assert!(
        !src_dirs.is_empty(),
        "stráž nenašla žiadny crates/*/src — sken je rozbitý"
    );
    // Poistka proti tichej nule: crate, v ktorom produkčný insert žije,
    // musí byť v skene. Keby niekto presunul moduly, test padne a človek
    // pin aktualizuje vedome — nemlčí.
    assert!(
        src_dirs
            .iter()
            .any(|d| d.ends_with(Path::new("crates").join("node").join("src"))),
        "stráž neskenuje crates/node/src — tam žije známy produkčný insert; sken je rozbitý"
    );

    let mut files: Vec<PathBuf> = Vec::new();
    for d in &src_dirs {
        collect_rs(d, &mut files);
    }
    files.sort();
    assert!(
        !files.is_empty(),
        "stráž nenašla v crates/*/src žiadny .rs súbor — sken je rozbitý"
    );

    let mut hits: Vec<Hit> = Vec::new();
    let mut book_setting_text: Option<String> = None;
    for f in &files {
        let text = std::fs::read_to_string(f)
            .unwrap_or_else(|e| panic!("stráž nevie čítať {}: {e}", f.display()));
        let rel = f
            .strip_prefix(&crates_dir)
            .unwrap_or(f)
            .to_string_lossy()
            .to_string();
        if rel.ends_with("src/modules/finance/book_setting.rs") {
            book_setting_text = Some(text.clone());
        }
        hits.extend(scan_text(&rel, &text));
    }

    // === 2) známy výskyt: sken ho MUSÍ nájsť =============================
    // Ak by sa sken pokazil tak, že nenájde ani to, čo nájsť chce, táto
    // poistka padne skôr než početné tvrdenie — a povie iné slovo.
    let known = hits
        .iter()
        .any(|h| h.file.ends_with("src/modules/finance/book_setting.rs"));
    assert!(
        known,
        "stráž nenašla známy produkčný výskyt v src/modules/finance/book_setting.rs — \
         buď sken zrel, alebo insert presunuli inam; zistiť ktoré a aktualizovať vedome"
    );

    // === 3) stráž sa nechytá sama seba ===================================
    let myself = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/finance_wi504_fin_setting_insert_guard.rs");
    let my_text = std::fs::read_to_string(&myself)
        .unwrap_or_else(|e| panic!("stráž nevie čítať sama seba ({}): {e}", myself.display()));
    let my_hits = scan_text("tests/finance_wi504_fin_setting_insert_guard.rs", &my_text);
    assert!(
        my_hits.is_empty(),
        "stráž sa chytila sama v sebe — zakázaný reťazec nesmie byť v tomto súbore \
         v celku mimo komentárov (concat! fragmenty):\n{}",
        my_hits
            .iter()
            .map(|h| format!("  {}:{}  {}", h.file, h.line, h.code))
            .collect::<Vec<_>>()
            .join("\n")
    );

    // === 4) WI 444: komentár pridaný k invariantu nesmie tvrdiť odvodené číslo
    // Predloha: `straz_komentar_ncisluje_reject_codes` (src/modules/finance/
    // rest_accounts.rs) — tri komentáre tvrdili „52 hlavičiek", zmerané boli
    // 152. Identifikátor karty (504) odvodené číslo nie je; počty výskytov,
    // riadky ani cenzusy v komentári byť môžu, lebo ich nik neudržiava.
    // Ak komentár vôbec nie je (marker_lines = 0), nič nekontrolujeme —
    // komentár je sprievodca, nie súčasť invariantu.
    let bs = book_setting_text.expect("book_setting.rs je v skene (krok 1)");
    for line in bs.lines() {
        let t = line.trim_start();
        if !t.starts_with("//") || !t.contains("WI 504") {
            continue;
        }
        let bez_cisla_karty = t.replace("504", "");
        assert!(
            !bez_cisla_karty.chars().any(|c| c.is_ascii_digit()),
            "WI 444: komentár WI 504 v book_setting.rs tvrdí odvodené číslo — \
             počet nie je nič, čo by niekto udržiaval: {t}"
        );
    }

    // === 5) invariant: presne jeden produkčný výskyt =====================
    let listing: Vec<String> = hits
        .iter()
        .map(|h| format!("  {}:{}  {}", h.file, h.line, h.code))
        .collect();
    assert_eq!(
        hits.len(),
        1,
        "WI 504: produkčných výskytov `{NEEDLE}` je {}, očakávame presne 1.\n\
         Dôvod invariantu: rebuild mažie `fin_setting` a hodnoty vracia len z op-logu \
         (WI 372). Druhý insert mimo operácie by znamenal tichú stratu dát pri každom \
         rebuilde. Riešenie: buď druhý insert odstráň, alebo rozšír wipe + replay a \
         aktualizuj túto stráž vedome.\n\
         Nálezy (súbor:riadok — kód bez komentárov):\n{}",
        hits.len(),
        listing.join("\n")
    );

    println!(
        "wi504 straz: skenovanych produkcnich suborov = {}, produknych vyskytov = 1",
        files.len()
    );
}
