//! WI 488 — stráž inventúry jobu `contracts` (diera D-74).
//!
//! # Prečo táto stráž existuje
//!
//! Job `contracts` v `.gitlab-ci.yml` je **manuálny zoznam** riadkov
//! `cargo test -p node --test <binárka> --locked -- <test…>`. Fixtúry do
//! `contracts/finance/` pisujú alebo porovnávajú testy cez pomôcku
//! `write_or_…compare` (bez `UPDATE_CONTRACTS` porovnávajú bajt od bajtu).
//! Nič v repozitári nestrážilo, že množina binárok, ktoré fixtúry pisujú, a
//! množina binárok menovaných v jobe sedia dokopy. Namerané na maine
//! (cenzus pred WI 485): |A| = 26 binárok s pomôckou, |B| = 22 menovaných v
//! jobe, **A \\ B = 9**. Tých 9 fixtúr ležalo v artifacte `contracts-finance`,
//! ale v danej pipeline ich nikto neoveril — presne tá diera, ktorú D-74
//! opisuje (FE stahuje súbor, ktorý v tejto pipeline nikto nevidel).
//!
//! # Čo stráž kontroluje
//!
//! 1. **A ⊆ B.** A = súbory `crates/node/tests/*.rs`, ktorých zdroj obsahuje
//!    reťazec definovaný ako `POMOCKA` (t.j. autor fixtúry). B = mená binárok
//!    v `cargo test -p node --test <meno>` v bloku jobu `contracts`. Na
//!    nenulovom rozdiele zlyhá a vypíše **chýbajúce mená zoradené**, aby trace
//!    hneď povedal, čo doplniť.
//! 2. **Každý menovaný filter trafí meno testu.** Druhá polovica tej istej
//!    triedy chyby: `cargo test -- <filter>`, ktorý netrafí žiadne meno,
//!    **nespadne** — len ticho spustí o test menej (`0 passed; 0 failed`).
//!    Pre každý filter riadok overí, že v danej binárke existuje aspoň jedno
//!    **spustiteľné** `#[test]` / `#[tokio::test]` meno, ktoré filter obsahuje
//!    (cargo filtruje substringom, preto substring — nie rovnosť; filter
//!    `fixtura` v `finance_wi195_plans_contracts` je meraný príklad, že
//!    rovnosť by bola zle). Ak filter trafí iba test označený `#[ignore]`,
//!    počíta sa tiež ako miss: cargo pri nom spustí 0 testov.
//! 3. **B ⊆ existujúce binárky.** Riadok jobu nesmie mieriť na `<meno>`, pre
//!    ktoré neexistuje `crates/node/tests/<meno>.rs` (inak `cargo test --test`
//!    zlyhá až v jobe, nie tu).
//! 4. **Stráž sa sama nevyradí.** Tento súbor nesmie obsahovať literál
//!    `POMOCKY` — inak by sa sám dostal do A a vyžadoval riadok v jobe.
//!    Overuje sa to, nie len tvrdí.
//! 5. **Parsovanie jobu neselže.** Prázdne B by znamenalo, že stráž 1 padá,
//!    ale stráže 2 a 3 by prešli prázdne (vacuously). Stráž preto tvrdí, že
//!    blok jobu sa našiel a obsahuje riadky aj menované filtre.
//!
//! # Čo priznane NIE je pokryté (rozsah, nie sľub)
//!
//! * A je definovaná cez prítomnosť `POMOCKY`, **nie** cez „siahne do
//!   `contracts/`“. Dôvod je meraný: `finance_wi186_category_exists` číta
//!   `contracts/finance/error_category_not_found.json` (helper
//!   `contract_error_fixture`, riadky 208-211, volanie 491), ale fixtúru
//!   **nepisuje** — jej autorom je `finance_wi188_error_fixtures`, ktorý v jobe
//!   je. Konzument teda nie je autor a stráž pre neho riadok nežiada.
//! * Existuje **druhý mechanizmus** porovnania: `finance_wi125_category_trash`
//!   a `finance_wi168_category_rename` čítajú fixtúru priamym
//!   `fs::read_to_string` a porovnávajú kľúče so živou odpoveďou bez
//!   `POMOCKY`. Mechanicky ich od konzumenta (wi186) **odlíšiť neviem** — oba
//!   čítajú fixtúru a oba ju porovnávajú so živým handlerom; líšia sa len v
//!   tom, či fixtúru aj vypíšu, a to sa z textu zdroja spoľahlivo nezisťuje.
//!   Preto generalizovaný census nad týmto mechanizmom **nerobím** a namiesto
//!   neho držíme len explicitný **pin** (stráž 6): tieto dve binárky musia
//!   zostať menované v jobe. Pin chytí ich ubratie z jobu; **nechytí** novú
//!   binárku, ktorá porovnáva fixtúru týmto druhým mechanizmom a nebola v jobe
//!   nikdy. To je uznaná medzera.
//! * Stráž nepokryje binárky mimo `crates/node/tests/` (napr. unit testy v
//!   `src/`), ani iné joby ako `contracts`.
//!
//! # Hraničné veci, ktoré stráž zámerne nerobí
//!
//! * Nepoužíva `git` (CI má `GIT_DEPTH: 20` a test beží v checkoute) — číta
//!   `std::fs`, koreň rezy z `env!("CARGO_MANIFEST_DIR")` (`crates/node` →
//!   o dve úrovne vyššie).
//! * Nepoužíva YAML parser a nepridáva závislosť (`Cargo.lock` sa nesmie meniť
//!   — cache jobov `contracts` / `test` je keyovaná na `Cargo.lock`). Blok jobu
//!   sa parsuje riadkovým skenom: riadok `contracts:` v stĺpci 0, potom
//!   odsadené riadky, kým nenarazí na ďalší top-level kľúč bez odsadenia.
//! * Deterministická: všetky množiny sú `BTreeSet`, žiadna závislosť na poradí
//!   adresára.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Reťazec, ktorý definuje množinu A. V tomto súbore **nesmie** byť napísaný
/// ako literál (inak sa stráž sama dostane do A a vyžadovala by riadok v jobe)
/// — preto `concat!`, ktoré ho zloží až v binárke. Stráž 5 to overuje.
const POMOCKA: &str = concat!("write_or_", "compare");

/// Meno tejto binárky (bez `.rs`).
const VLASTNA_BINARKA: &str = "finance_wi488_contracts_inventory_guard";

/// Pin, nie census: binárky, ktoré porovnávajú fixtúru iným mechanizmom než
/// `POMOCKA` a ktoré preto A nechytí. Musia zostať menované v jobe `contracts`
/// (pridala ich MR 130!270 / WI 485). Význam a medzera sú opísané v hlavičke.
const PIN_BEZ_POMOCKY: [&str; 2] = [
    "finance_wi125_category_trash",
    "finance_wi168_category_rename",
];

/// Koreň repozitára: `crates/node` → o dve úrovne vyššie. Normalizácia bez
/// `..` v ceste, aby `fs` operácie nefungovali cez symbolické odkazy nahmatky.
fn koren_repozitara() -> PathBuf {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut vysledok = PathBuf::new();
    for komponent in manifest.join("..").join("..").components() {
        match komponent {
            Component::Prefix(p) => vysledok.push(p.as_os_str()),
            Component::RootDir => vysledok.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::Normal(s) => vysledok.push(s),
            Component::ParentDir => {
                if !vysledok.pop() {
                    panic!("cesta `../..` z CARGO_MANIFEST_DIR prechádza mimo koreňa");
                }
            }
        }
    }
    vysledok
}

fn citaj(cesta: &Path) -> String {
    fs::read_to_string(cesta).unwrap_or_else(|e| panic!("čítanie {}: {e}", cesta.display()))
}

/// GitLab-CI štruktúrne stráže (WI 488, stráž 1–3 a 5–6) parsovali job
/// `contracts` v `.gitlab-ci.yml` z koreňa stromu. Publikovaný snapshot
/// (GitHub) `.gitlab-ci.yml` nemá — allowlist ho vylučuje (publikuje sa
/// `.github/workflows/ci.yml`). V takom strome niet čo strážiť → stráže
/// skip-ujú. V GitLab source strome + GitLab CI súbor existuje → stráže
/// bežia PLNE (guard pri prítomnom súbore nič nemení).
fn gitlab_ci_chyba(koren: &Path) -> bool {
    let chyba = !koren.join(".gitlab-ci.yml").exists();
    if chyba {
        eprintln!("skip: .gitlab-ci.yml chýba (publikovaný snapshot bez GitLab CI)");
    }
    chyba
}

fn adresar_testov(koren: &Path) -> PathBuf {
    koren.join("crates/node/tests")
}

/// A: mená binárok `crates/node/tests/<meno>.rs`, ktorých zdroj obsahuje
/// `POMOCKA`. Meno je definované mechanicky prítomnosťou pomôcky — nie tým, že
/// test „siahne do `contracts/`“ (konzument wi186 by inak bol mylne autorom).
fn mnozina_a(koren: &Path) -> BTreeSet<String> {
    let adresar = adresar_testov(koren);
    let mut nazvy: Vec<String> = Vec::new();
    for polozka in fs::read_dir(&adresar).unwrap_or_else(|e| panic!("adresár {}: {e}", adresar.display())) {
        let polozka = polozka.unwrap_or_else(|e| panic!("výpis {}: {e}", adresar.display()));
        let cesta = polozka.path();
        if !cesta.is_file() {
            continue;
        }
        let Some(meno) = cesta.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if meno.ends_with(".rs") {
            nazvy.push(meno.to_string());
        }
    }
    // poradie read_dir je ľubovoľné — triedime pred čítaním, výsledok je
    // BTreeSet, takže stráž je deterministická aj bez tohto kroku.
    nazvy.sort();
    let mut a = BTreeSet::new();
    for nazov in nazvy {
        let zdroj = citaj(&adresar.join(&nazov));
        if zdroj.contains(POMOCKA) {
            a.insert(nazov.trim_end_matches(".rs").to_string());
        }
    }
    a
}

/// Jeden riadok `script:` jobu `contracts`.
struct RiadokJobu {
    binarka: String,
    filtre: Vec<String>,
}

/// Riadky bloku jobu `contracts`: od riadka `contracts:` v stĺpci 0 po
/// nasledujúci top-level kľúč bez odsadenia. Riadkový sken — bez YAML parsera.
fn blok_jobu_contracts(ci: &str) -> Vec<String> {
    let mut blok: Vec<String> = Vec::new();
    let mut vidime_job = false;
    for link in ci.lines() {
        if !vidime_job {
            if link.trim_end() == "contracts:" {
                vidime_job = true;
            }
            continue;
        }
        if link.trim().is_empty() {
            continue;
        }
        if !link.starts_with(' ') && !link.starts_with('\t') {
            break;
        }
        blok.push(link.to_string());
    }
    assert!(
        vidime_job,
        ".gitlab-ci.yml neobsahuje riadok `contracts:` v stĺpci 0 — stráž nevie \
         nájsť job, ktorého inventúru má strážiť."
    );
    blok
}

/// Z bloku vyberie `- cargo test -p node --test <meno> …` a rozdelí meno
/// binárky a menové filtre za samostatným `--`.
fn riadky_jobu(blok: &[String]) -> Vec<RiadokJobu> {
    let mut riadky: Vec<RiadokJobu> = Vec::new();
    for link in blok {
        let skrateny = link.trim();
        let Some(dalej) = skrateny.strip_prefix("- cargo test -p node --test ") else {
            continue;
        };
        let mut tokeny = dalej.split_whitespace();
        let Some(binarka) = tokeny.next() else { continue };
        let mut filtre: Vec<String> = Vec::new();
        let mut za_dvojzlomkou = false;
        for token in tokeny {
            if !za_dvojzlomkou {
                if token == "--" {
                    za_dvojzlomkou = true;
                }
                continue;
            }
            if token.starts_with('#') {
                break;
            }
            if token.starts_with('-') {
                continue;
            }
            filtre.push(token.to_string());
        }
        riadky.push(RiadokJobu {
            binarka: binarka.to_string(),
            filtre,
        });
    }
    riadky
}

fn mnozina_b(riadky: &[RiadokJobu]) -> BTreeSet<String> {
    riadky.iter().map(|r| r.binarka.clone()).collect()
}

/// Testové mená binárky, rozdelené na spustiteľné a označené `#[ignore]`.
/// Sken je rýdzovo textový: atribút `#[test]` / `#[tokio::test]` na vlastnom
/// riadku, potom (cez dokumentáciu a ďalšie atribúty) `fn <meno>`. Merané:
/// všetky testy v `crates/node/tests/` používajú práve tieto dva atribúty na
/// vlastnom riadku a žiadna z binárok jobu `contracts` nepoužíva `macro_rules!`
/// na generovanie testov — preto sken neprehliada meno, ktoré cargo vidí.
fn testove_mena(zdroj: &str) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut spustitelne = BTreeSet::new();
    let mut ignorovane = BTreeSet::new();
    let leticky = ["pub ", "async ", "unsafe ", "const ", "extern "];
    let mut cakame_fn = false;
    let mut ignorovany = false;
    for link in zdroj.lines() {
        let t = link.trim();
        if cakame_fn {
            if t == "#[ignore]" {
                ignorovany = true;
                continue;
            }
            if t.is_empty() || t.starts_with("//") || t.starts_with("#[") {
                continue;
            }
            let mut hlava = t;
            for k in leticky {
                if let Some(o) = hlava.strip_prefix(k) {
                    hlava = o;
                }
            }
            if let Some(zvysok) = hlava.strip_prefix("fn ") {
                // `is_alphanumeric` je Unicode-aware — mená so diakritikou
                // (wi168_request_fixtury_rename_drzia_skutočný_handler,
                // wi387_fixtúry_chýbajúcich_chýb_upomienok) musia zostať celé.
                let meno: String = zvysok
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                if !meno.is_empty() {
                    if ignorovany {
                        ignorovane.insert(meno);
                    } else {
                        spustitelne.insert(meno);
                    }
                }
            }
            cakame_fn = false;
            ignorovany = false;
            continue;
        }
        if t == "#[test]" || t == "#[tokio::test]" {
            cakame_fn = true;
            ignorovany = false;
        }
    }
    (spustitelne, ignorovane)
}

fn zoznam(položky: &[&String]) -> String {
    položky
        .iter()
        .map(|p| format!("\n  - {p}"))
        .collect::<String>()
}

// ---------------------------------------------------------------------------
// stráž 5: parsovanie neselže (bez toho by 2 a 3 mohli prejsť prázdne)
// ---------------------------------------------------------------------------

#[test]
fn wi488_straz_parsovanie_jobu_neselze() {
    let koren = koren_repozitara();
    if gitlab_ci_chyba(&koren) { return; }
    let riadky = riadky_jobu(&blok_jobu_contracts(&citaj(&koren.join(".gitlab-ci.yml"))));
    assert!(
        !riadky.is_empty(),
        "v bloku jobu `contracts` nie je ani jeden riadok \
         `- cargo test -p node --test …` — stráž by nemala čo porovnávať."
    );
    let s_filtrom = riadky.iter().filter(|r| !r.filtre.is_empty()).count();
    assert!(
        s_filtrom > 0,
        "žiadny riadok jobu `contracts` nemá menový filter (za `--`) — stráž 2 \
         by bola prázdna. Zmenil sa formát riadkov jobu?"
    );
    assert!(
        riadky.iter().any(|r| r.binarka == "finance_f18c_accounts"),
        "parsovaný blok jobu `contracts` neobsahuje kotvu `finance_f18c_accounts` \
         ({n} riadkov) — sken pravdepodobne vzal iný blok.",
        n = riadky.len()
    );
}

// ---------------------------------------------------------------------------
// stráž 1: A ⊆ B
// ---------------------------------------------------------------------------

#[test]
fn wi488_straz_kazda_pisuca_binarka_menovana_v_jobe() {
    let koren = koren_repozitara();
    if gitlab_ci_chyba(&koren) { return; }
    let a = mnozina_a(&koren);
    let b = mnozina_b(&riadky_jobu(&blok_jobu_contracts(&citaj(
        &koren.join(".gitlab-ci.yml"),
    ))));

    let chybajuce: Vec<&String> = a.iter().filter(|meno| !b.contains(*meno)).collect();
    assert!(
        chybajuce.is_empty(),
        "D-74: {n_a} binárok v `crates/node/tests/` píše/porovnáva fixtúru cez \
         pomôcku, job `contracts` menuje len {n_b}. Chýbajúce riadky (zoradené):\
         {zoznam}\n\
         Každá taká binárka musí mať v `script:` jobu `contracts` riadok \
         `cargo test -p node --test <meno> --locked -- <test>`, inak je fixtúra \
         síce v artifacte `contracts-finance`, ale v tejto pipeline ju nikto \
         neoveril (presne diera, ktorú popisuje D-74).",
        n_a = a.len(),
        n_b = b.len(),
        zoznam = zoznam(&chybajuce),
    );
}

// ---------------------------------------------------------------------------
// stráž 2: menovaný filter musí trafiť meno testu
// ---------------------------------------------------------------------------

#[test]
fn wi488_straz_menovany_filter_trafia_meno_testu() {
    let koren = koren_repozitara();
    if gitlab_ci_chyba(&koren) { return; }
    let adresar = adresar_testov(&koren);
    let riadky = riadky_jobu(&blok_jobu_contracts(&citaj(&koren.join(".gitlab-ci.yml"))));

    let zlyhania: Vec<String> = zozbieraj_zlyhania_filtrov(&riadky, &adresar);
    assert!(
        zlyhania.is_empty(),
        "D-74: {n} filtrov v jobe `contracts` netrafí žiadne spustiteľné meno \
         testu. `cargo test -- <filter>`, ktorý netrafí meno, **nespadne** — \
         ticho spustí o test menej (`0 passed; 0 failed`), takže job zostane \
         zelený a fixtúra sa neporovná (zoznam zoradený):\
         {zoznam}\n\
         Oprava: meno filtra musí byť substringom skutočného `fn <meno>` v danej \
         binárke (cargo filtruje substringom, preto stačí prefix ako `wi188_`).",
        n = zlyhania.len(),
        zoznam = zlyhania
            .iter()
            .map(|z| format!("\n  - {z}"))
            .collect::<String>(),
    );
}

fn zozbieraj_zlyhania_filtrov(riadky: &[RiadokJobu], adresar: &Path) -> Vec<String> {
    let mut zlyhania: Vec<String> = Vec::new();
    for riadok in riadky {
        let cesta = adresar.join(format!("{}.rs", riadok.binarka));
        if !cesta.is_file() {
            // chýbajúcu binárku hlási stráž 3, tu by to bola duplicitná hláška
            continue;
        }
        let (spustitelne, ignorovane) = testove_mena(&citaj(&cesta));
        for filter in &riadok.filtre {
            if spustitelne.iter().any(|meno| meno.contains(filter.as_str())) {
                continue;
            }
            let iba_ignorovany = ignorovane.iter().any(|meno| meno.contains(filter.as_str()));
            let dovod = if iba_ignorovany {
                "trafí len test označený `#[ignore]` — cargo spustí 0 testov"
            } else {
                "netrafí žiadne `fn <meno>` označené `#[test]` / `#[tokio::test]`"
            };
            zlyhania.push(format!(
                "`--test {} -- {}`: {dovod}",
                riadok.binarka, filter
            ));
        }
    }
    zlyhania.sort();
    zlyhania
}

// ---------------------------------------------------------------------------
// stráž 3: B ⊆ existujúce binárky
// ---------------------------------------------------------------------------

#[test]
fn wi488_straz_menovana_binarka_existuje() {
    let koren = koren_repozitara();
    if gitlab_ci_chyba(&koren) { return; }
    let adresar = adresar_testov(&koren);
    let riadky = riadky_jobu(&blok_jobu_contracts(&citaj(&koren.join(".gitlab-ci.yml"))));

    let chybajuce: Vec<&String> = riadky
        .iter()
        .map(|r| &r.binarka)
        .filter(|meno| !adresar.join(format!("{}.rs", meno)).is_file())
        .collect();
    let chybajuce: Vec<&String> = {
        let mut v = chybajuce;
        v.sort();
        v.dedup();
        v
    };
    assert!(
        chybajuce.is_empty(),
        "job `contracts` menuje binárku, pre ktorú nie je \
         `crates/node/tests/<meno>.rs` (zoradené):\
         {zoznam}\n\
         `cargo test -p node --test <meno>` na neexistujúcu binárku zlyhá až v \
         jobe — stráž to má povedať tu, v menách a zoradené.",
        zoznam = zoznam(&chybajuce),
    );
}

// ---------------------------------------------------------------------------
// stráž 4: stráž sa sama nevyradí
// ---------------------------------------------------------------------------

#[test]
fn wi488_straz_sa_sama_nevyradi() {
    let koren = koren_repozitara();
    let vlastna = adresar_testov(&koren).join(format!("{VLASTNA_BINARKA}.rs"));
    let zdroj = citaj(&vlastna);
    assert!(
        !zdroj.contains(POMOCKA),
        "tento súbor obsahuje literál pomôcky ({POMOCKA}) — dostal by sa do A a \
         stráž by po sebe sama vyžadovala riadok v jobu `contracts`. Napiš to \
         rozbité (`write_or_…compare`) alebo cez `concat!`.",
    );
    let a = mnozina_a(&koren);
    assert!(
        !a.contains(VLASTNA_BINARKA),
        "stráž je v množine A (píše fixtúry), ale nie je menovaná v jobe — \
         sama sa vyradila. Pôvod: {VLASTNA_BINARKA}.rs",
    );
}

// ---------------------------------------------------------------------------
// stráž 6: pin binárok porovnávajúcich iným mechanizmom (nie census)
// ---------------------------------------------------------------------------

#[test]
fn wi488_straz_pin_binarky_porovnavajuce_inym_mechanizmom() {
    let koren = koren_repozitara();
    if gitlab_ci_chyba(&koren) { return; }
    let b = mnozina_b(&riadky_jobu(&blok_jobu_contracts(&citaj(
        &koren.join(".gitlab-ci.yml"),
    ))));
    let vypadle: Vec<&&str> = PIN_BEZ_POMOCKY.iter().filter(|m| !b.contains(**m)).collect();
    assert!(
        vypadle.is_empty(),
        "z jobu `contracts` vypadla binárka, ktorá porovnáva fixtúru priamym \
         čítaním (bez pomôcky) a preto nie je v A — pin ju chráni (zoradené):\
         {zoznam}\n\
         Toto je PIN, nie census: novú binárku s týmto mechanizmom stráž 1 \
         nechytí (pozri hlavičku súboru, oddiel „čo priznane nie je pokryté“).",
        zoznam = vypadle
            .iter()
            .map(|p| format!("\n  - {p}"))
            .collect::<String>(),
    );
}
