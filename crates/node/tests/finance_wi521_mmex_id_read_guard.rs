//! **WI 521 — stráž: náhľad ani plán nesmie čítať ID riadku `.mmb` po
//! pozícii** (KROK 2, rozhodnutie riaditeľa #6017).
//!
//! Dva súbory v repozitári čítajú riadky `.mmb`: náhľad
//! `src/modules/finance_mmex_map.rs` a plán
//! `src/modules/finance/mmex_import.rs`. Karta 521 zjednotila 10 miest,
//! kde náhľad čítal ID po **pozícii 0**, na čítanie z **mena**
//! (`row_id_of` / `mmex_id_column`). Stráž istí, že sa to nevráti a že
//! nikto nepridá nové pozíčné čítanie.
//!
//! Ako to funguje (sken oboch súborov z disku, nie makro):
//! 1. riadky začínajúce `//` sa VYNECHÁVAJÚ — stráž číta kód, nie text.
//!    (Dôvod je zdokumentovaný inde v repozitári: prvá verzia stráže
//!    `wi316_straz_emisia_obalky_nesmie_menovat_tabulku` mala svoj
//!    vzorek vo vlastnom dokumente a spustila sa sama na sebe. Táto
//!    stráž si preto zakázané reťazce skladá z `concat!` fragmentov,
//!    aby sa nemohla chytiť ani keby skenovala sama seba.)
//! 2. hľadajú sa tri tvary pozíčného čítania riadku zdroja:
//!    `cell_<helper>(&row, <ciferník>)`, `.vals.get(<ciferník>)` a
//!    `.get::<…>(<ciferník>)`;
//! 3. každý nález sa okrukuje **kľúčom**: meno tabuľky z najbližšieho
//!    predchádzajúceho `rows_of(conn, "…")` / `open_table(conn, "…")`,
//!    alebo meno funkcie, v ktorej sa nález nachádza (pomocníci čítajúci
//!    `PRAGMA table_info` a `SELECT COUNT(*)` nemajú tabuľkový kontext);
//! 4. multiset kľúčov sa porovná s **mrazeným baseline**. Baseline je
//!    zoznam povolených miest kľúčovaný tabuľkou/funkciou a stráž trvá na
//!    tom, aby sa počet nálezov rovnal veľkosti baseline — teda baseline sa
//!    **skracuje, nikdy nerastie**. Pridanie nového pozíčného čítania
//!    znamená nález navyše a test padne; odstránenie znamená, že baseline
//!    treba skrátiť, inak test padne tiež.
//!
//! Čo baseline obsahuje (merané na tejto vetve):
//! * 11 náhľadových miest tabuliek, ktoré majú JEDNO čítanie ID — druhý
//!   čítač neexistuje, preto ich karta 521 nerieši, ale stráž ich drží:
//!   `CURRENCYHISTORY_V1`, `SPLITTRANSACTIONS_V1`,
//!   `ASSETS_V1`, `STOCK_V1`, `STOCKHISTORY_V1`, `SHAREINFO_V1`,
//!   `TRANSLINK_V1`, `CUSTOMFIELD_V1`, `CUSTOMFIELDDATA_V1`,
//!   `ATTACHMENT_V1`, `REPORT_V1`;
//! * náhľadové a plánové miesta v pomocníkoch, ktorí čítajú
//!   `PRAGMA table_info` / `SELECT COUNT(*)` — tam pozícia číslo stĺpca
//!   výsledku PRAGMA, nie stĺpec `.mmb` entity;
//! * plánových 8 miest, ktoré nečítajú `.mmb` ale vlastnú DB MyHood
//!   (`fin_applied_op`, `records`) — tam je poradie stĺpcov naša SQL, nie
//!   cudzia schéma.
//!
//! WI 526 (KROK 3) skrátila baseline o jedno miesto:
//! * `BUDGETSPLITTRANSACTIONS_V1` — ID riadku sa čítalo POZÍCIOU v mapovacej
//!   slučke a MENOM v sekcii 7 (`id_set_silent`); pozícia bola redundantná,
//!   zahodená a zostáva jedno `row_id_of` (kandidát `SPLITTRANSID`).
//!
//! Náhľadové čítania výsledku `PRAGMA table_info` v baseline ZOSTÁVAJÚ —
//! patria funkcii `discover_id_column`. Od WI 526 nie je druhou definíciou
//! ID mapovaných tabuliek: `source_id_column` sa jej pýta až keď schéma
//! zdroja neobsahuje žiadneho kandidáta z `MMEX_ID_COLUMN_CANDIDATES`
//! (WI 242 N4). Per-riadkové čítanie (`row_id_of`) fallback na pozíciu ani
//! na objavovanie nemá vôbec — to je ten ratchet, ktorý karta drží.
//!
//! Baseline neobsahuje ŽIADNU z 12 tabuliek, ktorých ID sa číta z mena
//! (`ACCOUNTLIST_V1`, `CHECKINGACCOUNT_V1`, `PAYEE_V1`, `CATEGORY_V1`,
//! `SUBCATEGORY_V1`, `TAG_V1`, `TAGLINK_V1`, `BILLSDEPOSITS_V1`,
//! `BUDGETSPLITTRANSACTIONS_V1`, `BUDGETYEAR_V1`, `BUDGETTABLE_V1`,
//! `CURRENCYFORMATS_V1`) — to je ten skratovaný koniec ratchetu.

use std::path::Path;

/// Dva súbory, ktoré čítajú riadky `.mmb`.
const FILES: [(&str, &str); 2] = [
    ("nahlad", "src/modules/finance_mmex_map.rs"),
    ("plan", "src/modules/finance/mmex_import.rs"),
];

/// Zakázané tvary — zložené z fragmentov, aby sa tento zdrojový súbor
/// nedal chytiť do vlastného skenu (WI 331).
const P_ROW_CALL: &str = concat!("(", "&row", ", ");
const P_CELL: &str = "cell_";
const P_VALS_GET: &str = concat!(".vals", ".get(");
const P_GET_TURBOFISH: &str = concat!(".get", "::<");

/// Kotvy na okrukovanie nálezu.
const A_ROWS_OF: &str = concat!("rows_of", "(conn, \"");
const A_OPEN_TABLE: &str = concat!("open_table", "(conn, \"");
const A_PRAGMA: &str = "PRAGMA table_info";

/// Mrazený baseline: každá položka je `súbor|kľúč` jedného povoleného
/// pozíčného čítania. Počet nálezov sa musí rovnať tejto veľkosti.
const BASELINE: &[&str] = &[
    // --- náhľad: 11 tabuliek s jediným čítačom ID (karta 521 ich nerieši)
    "nahlad|table:ASSETS_V1",
    "nahlad|table:ATTACHMENT_V1",
    "nahlad|table:CURRENCYHISTORY_V1",
    "nahlad|table:CUSTOMFIELD_V1",
    "nahlad|table:CUSTOMFIELDDATA_V1",
    "nahlad|table:REPORT_V1",
    "nahlad|table:SHAREINFO_V1",
    "nahlad|table:SPLITTRANSACTIONS_V1",
    "nahlad|table:STOCKHISTORY_V1",
    "nahlad|table:STOCK_V1",
    "nahlad|table:TRANSLINK_V1",
    // --- náhľad: pomocníci čítajúci PRAGMA / COUNT(*)
    // (`pragma:table_info` = `discover_id_column`, fallback množinového
    //  čítania ID — WI 242 N4)
    "nahlad|fn:count_not_null",
    "nahlad|fn:count_rows",
    "nahlad|fn:id_set_silent",
    "nahlad|fn:name_map_silent",
    "nahlad|fn:name_map_silent",
    "nahlad|pragma:table_info",
    "nahlad|pragma:table_info",
    "nahlad|pragma:table_info",
    // --- plán: PRAGMA / COUNT(*) pomocníci
    "plan|fn:count_rows",
    "plan|fn:table_exists",
    "plan|pragma:table_info",
    // --- plán: čítanie vlastnej DB MyHood (nie riadok `.mmb`)
    "plan|fn:applied_op_exists",
    "plan|fn:batch_target_id",
    "plan|fn:batch_target_id",
    // **WI 354:** kľúč sa nepremenúval čítaním, len obalom funkcie — pozíčné
    // čítanie markeru idempotencie (`SELECT 1 FROM fin_applied_op`) predtým
    // sedelo v tele `apply_plan` (kmeň `pub(crate) fn` stráž za `fn ` anchor
    // nepozná, takže kľúč spadol na najbližšiu viditeľnú funkciu
    // `import_mmb`); po WI 354 je to istý riadok v tele
    // `apply_plan_with_media`, ktorého kmeň je `pub(crate)` a anchor
    // spadol na `import_mmb_with_attachments`. Počet čítaní sa nezmenil.
    // **WI 564:** write-cesta dostala progress wrapper
    // `import_mmb_with_attachments_progress` (priebeh % cez WS, karta 564);
    // ten istý riadok v tele `apply_plan_with_media` má teraz najbližší
    // viditeľný kmeň práve neho, takže anchor padol sem. Ide len o menu
    // funkcie v plán ceste — počet pozíčných čítaní aj bezpečnostná vlastnosť
    // (náhľad nečíta id MMEX riadku po pozícii) sú nedotknuté; diff proti
    // baseline bol výhradne `fn:import_mmb_with_attachments -1` /
    // `fn:import_mmb_with_attachments_progress +1`, žiadny nový `nahlad`
    // READ. Baseline sa aktualizuje v tom istom MR ako zmena write-cesty.
    "plan|fn:import_mmb_with_attachments_progress",
    "plan|fn:undo_import",
    "plan|fn:undo_import",
    "plan|fn:undo_import",
    "plan|fn:undo_import",
    // **WI 567 (MYHSN-101):** report derivácia `import_report` číta pozíčne
    // ŠTYRI RIADKY VLASTNEJ DB MyHood — `records` log kanála knihy (1×) a
    // projekciu `fin_account` (3×: account_id, currency, currency_scale).
    // Je to presne tá istá kategória ako štyri `fn:undo_import` riadky vyššie
    // (undo tiež číta pozíčne `records` + `fin_applied_op`): poradie stĺpcov
    // tu určila NAŠA SQL, nie cudzia schéma `.mmb`. Bezpečnostná vlastnosť
    // stráže (náhľad ani plán nečíta ID MMEX riadku po pozícii) nie je
    // dotknutá — `import_report` nečíta žiadnu tabuľku `.mmb`. Baseline sa
    // aktualizuje v tom istom MR ako zmena (precedens WI 564: anchor menu
    // write-cesty); ide o rozšírenie o novú funkciu, nie o potichu prihraté
    // pozíčné čítanie cudzej schémy.
    "plan|fn:import_report",
    "plan|fn:import_report",
    "plan|fn:import_report",
    "plan|fn:import_report",
];

fn is_digit(c: Option<char>) -> bool {
    matches!(c, Some(c) if c.is_ascii_digit())
}

/// Návrat: nájdené pozície ako `(riadok, kľúč)`.
fn scan(text: &str) -> Vec<(usize, String)> {
    let lines: Vec<&str> = text.lines().collect();
    let mut found = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        // komentáre sa čítajú len ľuďom, nie stráži
        if line.trim_start().starts_with("//") {
            continue;
        }
        let mut hits = 0usize;
        // 1) cell_<helper>(&row, <ciferník>)
        let mut from = 0usize;
        while let Some(k) = line[from..].find(P_ROW_CALL) {
            let at = from + k;
            let ident: String = line[..at]
                .chars()
                .rev()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            let after = &line[at + P_ROW_CALL.len()..];
            if ident.starts_with(P_CELL) && is_digit(after.trim_start().chars().next()) {
                hits += 1;
            }
            from = at + P_ROW_CALL.len();
        }
        // 2) .vals.get(<ciferník>)
        from = 0;
        while let Some(k) = line[from..].find(P_VALS_GET) {
            let at = from + k;
            if is_digit(line[at + P_VALS_GET.len()..].chars().next()) {
                hits += 1;
            }
            from = at + P_VALS_GET.len();
        }
        // 3) .get::<…>(<ciferník>)
        from = 0;
        while let Some(k) = line[from..].find(P_GET_TURBOFISH) {
            let at = from + k;
            let rest = &line[at + P_GET_TURBOFISH.len()..];
            if let Some(c) = rest.find(">(") {
                if !rest[..c].contains('(') && is_digit(rest[c + 2..].chars().next()) {
                    hits += 1;
                }
            }
            from = at + P_GET_TURBOFISH.len();
        }
        for _ in 0..hits {
            found.push((i + 1, key_of(&lines, i)));
        }
    }
    found
}

/// Kľúč nálezu: tabuľka najbližšieho kontextu, inak funkcia, inak PRAGMA.
fn key_of(lines: &[&str], i: usize) -> String {
    for j in (0..=i).rev() {
        let l = lines[j];
        for anchor in [A_ROWS_OF, A_OPEN_TABLE] {
            if let Some(k) = l.find(anchor) {
                let rest = &l[k + anchor.len()..];
                if let Some(end) = rest.find('"') {
                    if end > 0 {
                        return format!("table:{}", &rest[..end]);
                    }
                }
            }
        }
        if l.contains(A_PRAGMA) {
            return "pragma:table_info".to_string();
        }
        let t = l.trim_start();
        let t = t.strip_prefix("pub ").unwrap_or(t);
        let t = t.strip_prefix("async ").unwrap_or(t);
        if let Some(rest) = t.strip_prefix("fn ") {
            let name: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            if !name.is_empty() {
                return format!("fn:{name}");
            }
        }
    }
    "file-top".to_string()
}

#[test]
fn wi521_straz_nahlad_necita_id_mmex_riadku_po_pozicii() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut nalenia: Vec<String> = Vec::new();
    let mut detail: Vec<String> = Vec::new();
    for (tag, rel) in FILES {
        let path = root.join(rel);
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("stráž nevie čítať {}: {e}", path.display()));
        let hits = scan(&text);
        for (line, key) in hits {
            nalenia.push(format!("{tag}|{key}"));
            detail.push(format!("  {tag}:{line}  {key}"));
        }
    }

    let mut expected: Vec<&str> = BASELINE.to_vec();
    expected.sort_unstable();
    let mut actual = nalenia.clone();
    actual.sort_unstable();

    // Ratchet: baseline sa skracuje, nikdy nerastie.
    assert_eq!(
        actual.len(),
        BASELINE.len(),
        "WI 521: pozíčných čítaní riadku je {}, baseline povoľuje {}. \
         Nové čítanie po pozícii je zakázané — ID riadku `.mmb` sa číta z MENA \
         (`row_id_of` v náhľade, `mmex_id_column` + `row_id_of` v pláne). \
         Ak si naopak pozíčné čítanie odstránil, skráť BASELINE v tomto súbore.\n\
         Nálezy:\n{}",
        actual.len(),
        BASELINE.len(),
        detail.join("\n")
    );

    // Multiset musí sedieť po kľúčoch, nie len po počte — inak by sa dal
    // nález presunúť do iného kontextu a počet zachovať.
    let mut delta: std::collections::BTreeMap<String, i64> = std::collections::BTreeMap::new();
    for k in &actual {
        *delta.entry(k.clone()).or_insert(0) += 1;
    }
    for k in expected {
        *delta.entry(k.to_string()).or_insert(0) -= 1;
    }
    let nerovnovaha: Vec<String> = delta
        .iter()
        .filter(|(_, n)| **n != 0)
        .map(|(k, n)| format!("  {k}: {n:+}"))
        .collect();
    assert!(
        nerovnovaha.is_empty(),
        "WI 521: baseline pozíčných čítaní nesedí kľúč po kľúči\n{}\nNálezy:\n{}",
        nerovnovaha.join("\n"),
        detail.join("\n")
    );

    // Poistka unikátnosti kotvy: každá zakázaná vzorka musí v skene
    // fungovať — inak stráž mlčí preto, že nenájdeme ani to, čo nájsť
    // chceme (WI 331: stráž, ktorá klame, je horšia ako žiadna).
    let sample = format!("let id = match {P_CELL}i64{P_ROW_CALL}0) {{");
    assert!(
        !scan(&sample).is_empty(),
        "stráž nenájde vlastný vzorkový riadok — sken je rozbitý"
    );
    let sample_vals = format!("row{P_VALS_GET}3)");
    assert!(
        !scan(&sample_vals).is_empty(),
        "stráž nenájde vzorku .vals.get(<ciferník>) — sken je rozbitý"
    );
    let sample_turbo = format!("r{P_GET_TURBOFISH}_, i64>(0)");
    assert!(
        !scan(&sample_turbo).is_empty(),
        "stráž nenájde vzorku .get::<…>(<ciferník>) — sken je rozbitý"
    );

    println!(
        "wi521 straz: povolenych pozicnych citani = {}, z toho tabuliek s jednym citacom = {}",
        actual.len(),
        actual
            .iter()
            .filter(|k| k.starts_with("nahlad|table:"))
            .count()
    );
}
