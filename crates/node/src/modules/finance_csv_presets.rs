#![cfg(feature = "module-finance")]
//! **WI 355 (F19i):** presety CSV importu pre slovenské banky — **dáta, nie
//! kód**.
//!
//! # Čo je preset
//!
//! Preset je jeden záznam [`BankPreset`] v poli [`BANK_PRESETS`]: hotové
//! mapovanie stĺpcov pre výpis jednej banky — kódovanie, oddeľovač, formát
//! dátumu, formát sumy (znamienko, oddeľovač tisícov, desatinná čiarka) a
//! **hlavičková signature**, podľa ktorej sa banka rozpozná. Import spotrebuje
//! preset tak, že ním **preplní existujúce vstupy stroja**
//! ([`CsvSettings`](super::finance_csv::CsvSettings) a
//! [`ColumnMap`](super::finance_csv::ColumnMap)) — žiadny druhý parser, žiadna
//! druhá suma, žiadne iné mapovanie (**D-37**: jediné miesto, ktoré z bajtov
//! vyrába kanonické riadky, ostáva [`finance_csv::preview_csv`
//! ](super::finance_csv::preview_csv)).
//!
//! # Poradie mapovania (jedno pravidlo, jedno miesto — D-37)
//!
//! **Explicitné klientske mapovanie > stĺpce presetu > automatická
//! tokenová tabuľka `HEADER_TOKENS`.** Preset svoje `columns` vpúšťa do
//! existujúcej `map_columns` **tou istou vetvou ako explicitné klientske
//! mapovanie** — append-om za klientsky `mapping`, pričom stĺpec, ktorý
//! klient už zmapoval, presetom sa neprepíše (preset len preplní, čo klient
//! nedefinoval). Klient tak môže preset vždy prebiť (vlastným `mapping`)
//! alebo potvrdiť (kľúčom `preset` v obálke). Stráž
//! `wi355_apply_preset_klientske_mapovanie_vyhraje` to drží aj na úrovni
//! dát.
//!
//! Nastavenia majú to isté pravidlo: preset preplní len tie kľúče
//! ([`SETTING_ENVELOPE_KEYS`]), ktoré klient v obálke **neposlal**;
//! explicitný klientsky kľúč vyhráva.
//!
//! # Explicitný kľúč `preset` vs. detekcia — nikdy ticho
//!
//! Klientsky kľúč `preset` je **explicitný override**: detekcia sa vôbec
//! **nepýta** (beží len vtedy, keď kľúč chýba) — preset sa aplikuje aj vtedy,
//! keď by hlavička sedela na inú banku, alebo na žiadnu. `detected_bank`
//! odpovede hlási **to, čo sa reálne aplikovalo** (pri prítomnom kľúči
//! klientskú voľbu, nie hádanú detekciu), takže FE nevidí dva zdroje pravdy.
//! Ak súbor nezapadá do explicitne žiadaného presetu (stĺpec presetu nie je
//! v hlavičke), dopyt končí **menovitou chybou mapovania**
//! (`import_csv_map_unknown_column` / `import_csv_map_missing_field`) —
//! nikdy tichý fallback na detekciu či ručnú cestu a nikdy tichá zámena.
//! Neznáme id → menovitá chyba vymenúvajúca dovolené id, na oboch routách.
//!
//! # Rozpoznanie banky podľa hlavičky — nikdy hádanie
//!
//! [`detect_preset`] porovná hlavičku výpisu s signature každého presetu
//! (**AND**: všetky tokeny signature musia byť v hlavičke; porovnanie je
//! trim + case-insensitive, presne ako `HEADER_TOKENS` — diakritika sa
//! neprekladá, `datum` nie je `dátum`). Presne **jedna** zhoda → preset sa
//! použije. **Žiadna alebo ambigúna** (dvaja a viac presetov) zhoda →
//! existujúca cesta ručného mapovania, **nikdy hádanie** (karta WI 355).
//!
//! Detekcia číta prvých `DETECT_WINDOW_BYTES` bajtov súboru (končí sa na
//! hranici riadku), skúša **každého z oddeľovačov uzavretej množiny**
//! [`CSV_DELIMITERS`](super::finance_csv::CSV_DELIMITERS) (úvodné riadky
//! výpisu nemusia mať oddeľovač — hlavička ho mať musí) a hľadá hlavičku na
//! pozícii `header_rows` presetu (rovnaké počítanie neprázdnych riadkov ako
//! `preview_csv`). Čokoľvek zlyhá (ne-UTF-8, úvodzovka, prázdny vstup) →
//! `None` → ručné mapovanie.
//!
//! # Kódovanie — dáta podľa karty, stroj necháva striktne ako dnes
//!
//! Pole [`BankPreset::encoding`] **udáva kódovanie,
//! v akom banka výpis generuje** — je to dáta karty (mapovania vrátane
//! kódovania). Import však prijíma **iba UTF-8 (BOM sa strpí)**; súbor v
//! inom kódovaní končí existujúcou menovitou chybou `csv_not_utf8`
//! (rozhodnutie WI 222) a cestou ručného spracovania. Preklad kódovania
//! (napr. `encoding_rs`) je **samostatné rozhodnutie ownera** — tento modul
//! ho nerobí.
//!
//! # Predpoklady formátov (ASSUMPTION)
//!
//! Presné formáty exportov bánk nie sú kanonicky špecifikované (každá banka
//! exporty sa líšia podľa nastavení klienta). Každý preset preto nesie
//! `// ASSUMPTION` komentár, čím sa odlišuje **istota** od **odhadu**;
//! syntetické vzorové výpisy v testoch zodpovedajú predpokladom presetov a
//! používajú **vlastné/syntetické dáta — žiadne reálne čísla účtov**.
//! Owner overí predpoklady against reálnym (anonymizovaným) výpisom; korekcia
//! formátu je editácia dát tohto súboru, nie prepis kódu.
//!
//! # Čo tento modul nie je
//!
//! Nie je to ruta, nie tabuľka, nie migrácia, nie je druhý parser. Je to
//! **dátová vrstva**, ktorú konzumujú existujúce cesty preview/commit
//! (`finance_csv_import`, `finance_import_preview`) — aditívny kľúč obálky
//! `preset` a aditívne pole odpovede `detected_bank`.

use super::finance_csv::{
    parse_csv, ColumnMap, CsvSettings, DateFormat, PhysicalRow, CSV_DELIMITERS,
};

/// Horná hranica bajtov, ktoré detekcia číta (končí na hranici riadku).
/// Hlavička výpisu je vždy na začiatku; 64 KiB pokrýva aj dlhý úvod.
pub const DETECT_WINDOW_BYTES: usize = 64 * 1024;

/// Koľko prvých neprázdnych riadkov window prechádza pozíciou hlavičky
/// presetu. `header_rows` všetkých presetov je omnoho menšie.
const DETECT_SCAN_ROWS: usize = 16;

/// Kľúče obálky, ktoré nesú nastavenia formátu. Preset preplní len tie,
/// ktoré klient v obálke neposlal (explicitný klientsky kľúč vyhráva).
pub const SETTING_ENVELOPE_KEYS: [&str; 5] = [
    "delimiter",
    "decimal_sep",
    "date_format",
    "header_rows",
    "invert_sign",
];

/// Preset jednej banky — **dáta**, nie kód (WI 355).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BankPreset {
    /// Stabilné id pre kľúč `preset` obálky a pole `detected_bank` odpovede
    /// (`slsp`, `vub`, …). Mení sa len spolu s rozhodnutím ownera.
    pub id: &'static str,
    /// Ľudový názov banky (do `detected_bank.bank`).
    pub bank: &'static str,
    /// Kódovanie, v akom banka výpis generuje (viz hlavička modulu — stroj
    /// prijíma iba UTF-8/BOM; preklad je samostatné rozhodnutie ownera).
    pub encoding: &'static str,
    /// Koľko riadkov pred hlavičkou má výpis (úvod účtu atď.).
    pub header_rows: usize,
    /// Oddeľovač (uzavretá množina [`CSV_DELIMITERS`]).
    pub delimiter: char,
    /// Desatinný znak; grupovací znak tisícov je ten druhý z dvojice
    /// (grupy musia mať presne 3 číslice — pravidlo `parse_amount_i64`).
    pub decimal_sep: char,
    /// Formát dátumu — uzavretá trojica `DateFormat::parse`.
    pub date_format: &'static str,
    /// Otočenie znamienka (rovnaký význam ako v `CsvSettings`).
    pub invert_sign: bool,
    /// Hlavičková signature: **všetky** tokeny sa musia vyskytnúť v hlavičke
    /// (trim + case-insensitive; diakritika sa neprekladá). Tokeny sú uložené
    /// už normalizované (lowercase) — stráž `wi355_presety_sú_platné_dáta`.
    pub signature: &'static [&'static str],
    /// Mapovanie stĺpcov banky na kanonické polia (`Field::parse`). Preset
    /// ich vpúšťa do `map_columns` tou istou vetvou ako explicitné
    /// klientské mapovanie (hlavička modulu, D-37).
    pub columns: &'static [(&'static str, &'static str)],
}

/// Šesť presetov (karta WI 355: SLSP, VÚB, Tatra banka, ČSOB, mBank, Fio).
///
/// **Každý preset nesie `// ASSUMPTION`** — presné formátové exporty bánk
/// nie sú verejne kanonicky špecifikované, preto je formát každého presetu
/// best-effort predpoklad na overenie ownerom against reálnym
/// (anonymizovaným) výpisom. Syntetické vzory v testoch tomuto predpokladu
/// zodpovedajú a sú fiktívne.
pub const BANK_PRESETS: &[BankPreset] = &[
    // ASSUMPTION (slsp): export internet bankingu SLSP — oddeľovač `;`,
    // desatinná čiarka, dátum `DD.MM.YYYY`, suma s vodivým znamienkom v
    // `Suma`, príjemca v `Meno`, poznámka v `Správa`. ISNÉ: nič — názvy
    // stĺpcov aj formáty sú odhad; overiť against reálnym výpisom.
    // Stĺpec `Mena` stroj nepotrebuje a ignoruje ho (warning
    // `ignored_column`).
    BankPreset {
        id: "slsp",
        bank: "Slovenská sporiteľňa",
        encoding: "utf-8",
        header_rows: 0,
        delimiter: ';',
        decimal_sep: ',',
        date_format: "DD.MM.YYYY",
        invert_sign: false,
        signature: &["dátum", "suma", "mena", "meno"],
        columns: &[
            ("Dátum", "date"),
            ("Suma", "amount"),
            ("Meno", "payee"),
            ("Správa", "notes"),
            ("Kategória", "category"),
        ],
    },
    // ASSUMPTION (vub): export eBanky VÚB — oddeľovač `;`, desatinná
    // čiarka, dátum `DD.MM.YYYY`, suma s vodivým znamienkom; protistrana v
    // `Protistrana`, poznámka v `Správa`. ISNÉ: nič — najmä názov stĺpca
    // protistrany je odhad; overiť against reálnym výpisom.
    BankPreset {
        id: "vub",
        bank: "Všeobecná úverová banka (VÚB)",
        encoding: "utf-8",
        header_rows: 0,
        delimiter: ';',
        decimal_sep: ',',
        date_format: "DD.MM.YYYY",
        invert_sign: false,
        signature: &["dátum", "suma", "protistrana"],
        columns: &[
            ("Dátum", "date"),
            ("Suma", "amount"),
            ("Protistrana", "payee"),
            ("Správa", "notes"),
            ("Kategória", "category"),
        ],
    },
    // ASSUMPTION (tatra_banka): export TB — oddeľovač `;`, desatinná
    // čiarka, dátum `DD.MM.YYYY`, suma s vodivým znamienkom; názov
    // protistrany v `Názov`, poznámka v `Správa`. ISNÉ: nič — odhad;
    // overiť against reálnym výpisom.
    BankPreset {
        id: "tatra_banka",
        bank: "Tatra banka",
        encoding: "utf-8",
        header_rows: 0,
        delimiter: ';',
        decimal_sep: ',',
        date_format: "DD.MM.YYYY",
        invert_sign: false,
        signature: &["dátum", "suma", "názov"],
        columns: &[
            ("Dátum", "date"),
            ("Suma", "amount"),
            ("Názov", "payee"),
            ("Správa", "notes"),
            ("Kategória", "category"),
        ],
    },
    // ASSUMPTION (csob): export ČSOB — **prvý riadok výpisu nie je
    // hlavička** (`header_rows: 1`, úvod účtu), oddeľovač `;`, desatinná
    // čiarka, dátum `DD.MM.YYYY`, suma s vodivým znamienkom; popis v
    // `Popis`, poznámka v `Správa`. Kódovanie výpisu býva podľa nastavenia
    // exportu aj `windows-1250` — preset ho udáva, ale stroj prijíma iba
    // UTF-8 (hlavička modulu); ne-UTF-8 súbor končí `csv_not_utf8`.
    // ISNÉ: nič — počet úvodných riadkov aj kódovanie sú odhad; overiť
    // against reálnym výpisom.
    BankPreset {
        id: "csob",
        bank: "ČSOB",
        encoding: "windows-1250",
        header_rows: 1,
        delimiter: ';',
        decimal_sep: ',',
        date_format: "DD.MM.YYYY",
        invert_sign: false,
        signature: &["dátum", "suma", "popis"],
        columns: &[
            ("Dátum", "date"),
            ("Suma", "amount"),
            ("Popis", "payee"),
            ("Správa", "notes"),
            ("Kategória", "category"),
        ],
    },
    // ASSUMPTION (mbank): export mBank — oddeľovač `;`, desatinná čiarka,
    // dátum **ISO `YYYY-MM-DD`** (mBank exportáva ISO — odhad, overiť),
    // suma s vodivým znamienkom; popis v `Opis`, poznámka v `Správa`.
    // ISNÉ: nič — najmä ISO dátum je odhad; overiť against reálnym výpisom.
    BankPreset {
        id: "mbank",
        bank: "mBank",
        encoding: "utf-8",
        header_rows: 0,
        delimiter: ';',
        decimal_sep: ',',
        date_format: "YYYY-MM-DD",
        invert_sign: false,
        signature: &["dátum", "suma", "opis"],
        columns: &[
            ("Dátum", "date"),
            ("Suma", "amount"),
            ("Opis", "payee"),
            ("Správa", "notes"),
            ("Kategória", "category"),
        ],
    },
    // ASSUMPTION (fio): export Fio — oddeľovač `;`, desatinná čiarka, dátum
    // `DD.MM.YYYY`, suma s vodivým znamienkom. Fio exportuje hlavičku
    // **bez diakritiky** (`Datum`, `Poznamka`, `Prijemca`) — preto má
    // signature odlišné tokeny a preset musí mapovať aj `Datum`/`Prijemca`
    // (automatická tabuľka `HEADER_TOKENS` diakritiku neprekladá). ISNÉ:
    // nič — odhad; overiť against reálnym výpisom.
    BankPreset {
        id: "fio",
        bank: "Fio banka",
        encoding: "utf-8",
        header_rows: 0,
        delimiter: ';',
        decimal_sep: ',',
        date_format: "DD.MM.YYYY",
        invert_sign: false,
        signature: &["datum", "poznamka"],
        columns: &[
            ("Datum", "date"),
            ("Suma", "amount"),
            ("Prijemca", "payee"),
            ("Poznamka", "notes"),
            ("Kategória", "category"),
        ],
    },
];

/// Preset podľa id z obálky (`None` = neznámy id — volajúci z toho urobí
/// menovitú chybu, nie tichý default).
pub fn preset_by_id(id: &str) -> Option<&'static BankPreset> {
    BANK_PRESETS.iter().find(|p| p.id == id)
}

/// Id všetkých presetov — do viet chýb (`neznámy preset … dovolené: …`).
pub fn preset_ids() -> Vec<&'static str> {
    BANK_PRESETS.iter().map(|p| p.id).collect()
}

/// Výsledok porovnania hlavičky s signatures presetov.
#[derive(Debug, PartialEq, Eq)]
pub enum PresetMatch {
    /// Presne jedna zhoda — možno použiť preset.
    Unique(&'static BankPreset),
    /// Zhodujú sa aspoň dva presety — **ručné mapovanie, nie hádanie**;
    /// `ids` mení, ktoré presety sú v hre.
    Ambiguous { ids: Vec<&'static str> },
    /// Žiadna zhoda — existujúca cesta ručného mapovania.
    None,
}

/// Signature platí práve vtedy, keď **všetky** jej tokeny sú
/// bunkami hlavičky (trim + case-insensitive — presne ako
/// `match_header` v `finance_csv`).
fn signature_matches(header: &PhysicalRow, preset: &BankPreset) -> bool {
    let cells: Vec<String> = header
        .cells
        .iter()
        .map(|c| c.trim().to_lowercase())
        .collect();
    preset
        .signature
        .iter()
        .all(|token| cells.iter().any(|cell| cell == token))
}

/// Neprázdny riadok rovnako ako v `preview_csv` (jediná bunka, ktorá je
/// biely znak, nie je obsah).
fn is_content(row: &PhysicalRow) -> bool {
    !(row.cells.len() == 1 && row.cells[0].trim().is_empty())
}

/// Rozpoznanie banky podľa hlavičky výpisu (WI 355).
///
/// Číta prvých `DETECT_WINDOW_BYTES` bajtov (končí na hranici riadku),
/// skúša uzavretú množinu oddeľovačov a hľadá hlavičku presetu na jeho
/// `header_rows`. **Hádanie zakázané:** čokoľvek sa nepodarí alebo sa zhoduje
/// nejednoznačne → `PresetMatch::None` / `Ambiguous` → volajúci použije
/// existujúcu cestu ručného mapovania.
pub fn detect_preset(bytes: &[u8]) -> PresetMatch {
    let window: &[u8] = if bytes.len() <= DETECT_WINDOW_BYTES {
        bytes
    } else {
        // Rez sa robí na hranici riadku, aby sa napoly riadok neparsol.
        let head = &bytes[..DETECT_WINDOW_BYTES];
        match head.iter().rposition(|b| *b == b'\n') {
            Some(pos) => &bytes[..pos],
            // Jeden obrovský riadok bez novely — niet čo skúmať.
            None => &bytes[..0],
        }
    };
    for delimiter in CSV_DELIMITERS {
        let settings = CsvSettings {
            delimiter: Some(delimiter),
            ..CsvSettings::default()
        };
        let Ok((rows, _)) = parse_csv(window, &settings) else {
            // Neplatné UTF-8, úvodzovky, prázdny vstup — skúša sa ďalší oddeľovač.
            continue;
        };
        let content: Vec<&PhysicalRow> = rows
            .iter()
            .filter(|r| is_content(r))
            .take(DETECT_SCAN_ROWS)
            .collect();
        let hits: Vec<&'static BankPreset> = BANK_PRESETS
            .iter()
            .filter(|p| {
                content
                    .get(p.header_rows)
                    .is_some_and(|h| signature_matches(h, p))
            })
            .collect();
        match hits.len() {
            1 => return PresetMatch::Unique(hits[0]),
            n if n > 1 => {
                return PresetMatch::Ambiguous {
                    ids: hits.iter().map(|p| p.id).collect(),
                };
            }
            _ => continue,
        }
    }
    PresetMatch::None
}

/// Preset **preplní** nastavenia a mapovanie, ktoré klient v obálke
/// neposlal:
///
/// * nastavenie — preset preplní kľúč len vtedy, keď ho klient v obálke
///   neposlal (`client_sent_keys`); explicitný klientsky kľúč vyhráva;
/// * stĺpce — presetove `columns` sa pridávajú za klientsky `mapping` (tou istou
///   vetvou `map_columns` ako explicitné mapovanie), ale stĺpec, ktorý
///   klient už zmapoval, zostáva jeho (preset neprepíše, len preplní).
///
/// Poradie **explicitné klientske mapovanie > preset > `HEADER_TOKENS` auto**
/// je v hlavičke modulu; stráž `wi355_apply_preset_klientske_mapovanie_vyhraje`.
pub fn apply_preset(
    preset: &BankPreset,
    settings: &mut CsvSettings,
    mapping: &mut Vec<ColumnMap>,
    client_sent_keys: &[&str],
) {
    if !client_sent_keys.contains(&"delimiter") {
        settings.delimiter = Some(preset.delimiter);
    }
    if !client_sent_keys.contains(&"decimal_sep") {
        settings.decimal_sep = preset.decimal_sep;
    }
    if !client_sent_keys.contains(&"date_format") {
        // Const dáta tohto súboru; platnosť masky stráži
        // `wi355_presety_sú_platné_dáta`, takže zlyhanie by bol bug v dátach,
        // nie vstup klienta.
        settings.date_format = DateFormat::parse(preset.date_format)
            .expect("date_format presetu je platná maska (stráž integrity presetov)");
    }
    if !client_sent_keys.contains(&"header_rows") {
        settings.header_rows = preset.header_rows;
    }
    if !client_sent_keys.contains(&"invert_sign") {
        settings.invert_sign = preset.invert_sign;
    }
    let client_columns: Vec<String> = mapping
        .iter()
        .map(|m| m.column.trim().to_lowercase())
        .collect();
    for (column, field) in preset.columns {
        if client_columns.contains(&column.trim().to_lowercase()) {
            continue; // klient zmapoval tento stĺpec — vyhráva on
        }
        mapping.push(ColumnMap {
            column: (*column).to_string(),
            field: (*field).to_string(),
        });
    }
}

// ---------------------------------------------------------------------------
// Unit testy dát a detekcie (REST testy sú v `tests/finance_wi355_csv_bank_presets.rs`)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::super::finance_csv::{Field, CSV_DECIMAL_SEPS};
    use super::*;

    /// Syntetický súbor zodpovedajúci predpokladom presetu: `header_rows`
    /// úvodných riadkov + hlavička z tokenov signature + dátový riadok.
    /// Vlastné dáta — žiadne reálne čísla účtov.
    fn synthetic_file(preset: &BankPreset) -> String {
        let mut out = String::new();
        for i in 1..=preset.header_rows {
            out.push_str(&format!("úvodný riadok {i}\n"));
        }
        out.push_str(&preset.signature.join(";"));
        out.push('\n');
        out.push_str("ukážkové dáta;1;2\n");
        out
    }

    #[test]
    fn wi355_presety_sú_platné_dáta() {
        assert_eq!(BANK_PRESETS.len(), 6, "karta menuje šesť bánk");
        let mut ids: Vec<&str> = Vec::new();
        for p in BANK_PRESETS {
            assert!(!p.id.is_empty() && !p.bank.is_empty());
            assert!(
                !ids.contains(&p.id),
                "id `{}` sa opakuje — presety musia mať jedinečné id",
                p.id
            );
            ids.push(p.id);
            assert!(
                CSV_DELIMITERS.contains(&p.delimiter),
                "{}: oddeľovač mimo uzavretej množiny",
                p.id
            );
            assert!(
                CSV_DECIMAL_SEPS.contains(&p.decimal_sep),
                "{}: desatinný znak mimo uzavretej množiny",
                p.id
            );
            assert!(
                DateFormat::parse(p.date_format).is_ok(),
                "{}: date_format `{}` nie je platná maska",
                p.id,
                p.date_format
            );
            assert!(!p.signature.is_empty(), "{}: prázdna signature", p.id);
            for token in p.signature {
                // Porovnanie v `detect_preset` normalizuje hlavičku na
                // lowercase — tokeny musia byť už normalizované, inak by
                // zhoda nikdy neošetrila.
                assert_eq!(
                    *token,
                    token.trim().to_lowercase(),
                    "{}: token signature `{token}` nie je normalizovaný",
                    p.id
                );
            }
            assert!(!p.columns.is_empty(), "{}: prázdne stĺpce", p.id);
            for (column, field) in p.columns {
                assert!(
                    Field::parse(field).is_some(),
                    "{}: stĺpec `{column}` mapuje na nekanonické pole `{field}`",
                    p.id
                );
                assert!(!column.trim().is_empty());
            }
            assert!(
                p.header_rows < DETECT_SCAN_ROWS,
                "{}: header_rows mimo dosah detekcie",
                p.id
            );
            assert!(!p.encoding.is_empty(), "{}: chýba kódovanie", p.id);
        }
    }

    #[test]
    fn wi355_detekcia_rozozna_kazdy_preset_z_hlavicky() {
        for expected in BANK_PRESETS {
            let file = synthetic_file(expected);
            match detect_preset(file.as_bytes()) {
                PresetMatch::Unique(p) => assert_eq!(
                    p.id, expected.id,
                    "syntetická hlavička {} musí dať preset {}",
                    expected.id, expected.id
                ),
                other => panic!("preset {} → {other:?}, chýba Unique", expected.id),
            }
        }
    }

    #[test]
    fn wi355_ambigua_zhoda_je_ambigua_nie_hádanie() {
        // Hlavička s tokenmi SLSP aj VÚB naraz — dve presety v hre, teda
        // ručné mapovanie, nie hádanie (karta WI 355).
        let file = "dátum;suma;mena;meno;protistrana; Kategória\nukážka;1;2\n";
        assert_eq!(
            detect_preset(file.as_bytes()),
            PresetMatch::Ambiguous {
                ids: vec!["slsp", "vub"]
            }
        );
    }

    #[test]
    fn wi355_neznáma_hlavicka_je_none() {
        let file = "xxx;yyy;zzz\n1;2;3\n";
        assert_eq!(detect_preset(file.as_bytes()), PresetMatch::None);
    }

    #[test]
    fn wi355_neutf8_a_zlá_úvodzovka_sú_none() {
        // Neplatné UTF-8 bajty — detekcia vráti `None` (stroj aj tak odmietne
        // `csv_not_utf8`).
        let bad = [0xC3, 0x28, b';', 0xFF, b'\n'];
        assert_eq!(detect_preset(&bad), PresetMatch::None);
        // Nezavretá úvodzovka — parse zlyhá pre každého oddeľovača.
        let quote = "dátum;suma\n\"nezavretá\n";
        assert_eq!(detect_preset(quote.as_bytes()), PresetMatch::None);
        // Prázdny vstup.
        assert_eq!(detect_preset(b""), PresetMatch::None);
    }

    #[test]
    fn wi355_hlavicka_musí_byť_na_pozícii_header_rows() {
        // ČSOB má `header_rows: 1` — hlavička na nultej pozícii (bez úvodu)
        // sa počíta za obsah nesprávnej pozície → žiadna zhoda, ručné
        // mapovanie.
        let no_preamble = "dátum;suma;popis\n1;2;3\n";
        assert_eq!(detect_preset(no_preamble.as_bytes()), PresetMatch::None);
        // S úvodom ten istý obsah ano.
        let with_preamble = format!("úvod účtu\n{no_preamble}");
        assert!(matches!(
            detect_preset(with_preamble.as_bytes()),
            PresetMatch::Unique(p) if p.id == "csob"
        ));
    }

    #[test]
    fn wi355_apply_preset_klientske_mapovanie_vyhraje() {
        // Poradie D-37: explicitné klientske mapovanie > preset columns.
        let preset = preset_by_id("slsp").expect("slsp existuje");
        let mut settings = CsvSettings {
            delimiter: Some('|'),
            ..CsvSettings::default()
        };
        // Klient zmapoval `Meno` na `notes` a poslal vlastný oddeľovač.
        let mut mapping = vec![ColumnMap {
            column: "Meno".to_string(),
            field: "notes".to_string(),
        }];
        apply_preset(preset, &mut settings, &mut mapping, &["delimiter"]);

        // Explicitný klientsky oddeľovač vyhráva; preset preplní zvyšok.
        assert_eq!(settings.delimiter, Some('|'));
        assert_eq!(settings.decimal_sep, ',');
        assert_eq!(settings.date_format, DateFormat::Dmy);
        // `Meno` si klient necháva na `notes` — preset ho neprepíše na
        // `payee`; zvyšné stĺpce preset doplní.
        assert_eq!(mapping.len(), 5, "1 klientsky + 4 presetové: {mapping:?}");
        assert!(mapping
            .iter()
            .any(|m| m.column == "Meno" && m.field == "notes"));
        assert!(!mapping
            .iter()
            .any(|m| m.column == "Meno" && m.field == "payee"));
        assert!(mapping
            .iter()
            .any(|m| m.column == "Suma" && m.field == "amount"));
        assert!(mapping
            .iter()
            .any(|m| m.column == "Kategória" && m.field == "category"));
    }

    #[test]
    fn wi355_apply_preset_preplní_len_čo_klient_neposlal() {
        let preset = preset_by_id("mbank").expect("mbank existuje");
        let mut settings = CsvSettings::default();
        let mut mapping = Vec::new();
        apply_preset(preset, &mut settings, &mut mapping, &[]);
        assert_eq!(settings.delimiter, Some(';'));
        assert_eq!(settings.decimal_sep, ',');
        assert_eq!(
            settings.date_format,
            DateFormat::Ymd,
            "mbank je ISO predpoklad"
        );
        assert_eq!(mapping.len(), 5);
    }

    #[test]
    fn wi355_preset_by_id_zná_a_neznámy() {
        assert!(preset_by_id("fio").is_some());
        assert!(preset_by_id("randoma_bank").is_none());
        assert_eq!(preset_ids().len(), 6);
    }
}
