#![cfg(feature = "module-finance")]
//! **WI 345 (F19d, G5d):** zápis CSV importu do knihy s mapovaním stĺpcov.
//!
//! # Čo tento rez pridáva a čoho sa nedotýka
//!
//! `POST /m/finance/books/{b}/import/commit` prijal doteraz **len raw bajty
//! `.mmb`** (WI 255); CSV mal len náhľad (`finance_import_preview`, WI 251).
//! Tento rez rozširuje **tú istú routu** o CSV a **žiadnu novú routu
//! nepridáva** — preto sa `ROUTES`, `REST_RIGHTS` ani stráž
//! `m131_route_table_and_declared_rights_match_exactly` nemenia.
//!
//! Knižnica tohto modulu **nezapisuje sama**. Každá operácia ide cez
//! [`mmex_import::apply_plan`] — tú istú write-cestu, ktorou píše `.mmb`:
//! append do ledger kanála knihy → `parse_op` → `gate_op` → `apply_op` v
//! **jednej** SQLite transakcii, idempotencia cez deterministické `op_id` +
//! marker `fin_applied_op`, rollback pri akejkoľvek chybe. Tento súbor
//! neobsahuje ani jeden `INSERT` ani jedno `transactional`.
//!
//! # D-37: žiadny druhý parser, druhá suma, druhý dátum, druhé mapovanie
//!
//! CSV stroj je [`finance_csv`] a volá sa **priamo**:
//! [`finance_csv::preview_csv`] je jediné miesto, ktoré z bajtov vyrába
//! kanonické riadky (parser → mapovanie → dátum → suma → smer → kategória).
//! Náhľad aj zápis preto **nutne** hovoria to isté o tom istom súbore;
//! rozdiel je len v tom, že náhľad nič nezapíše. Pravidlá sumy drží
//! `parse_amount_i64` (i64, nikdy `f64`), pravidlo duplikátu drží
//! `finance_csv::duplicate_key` (ten istý kľúč, na ktorom náhľad varuje),
//! pravidlo derivácie deterministického UUID drží
//! `mmex_import::derived_uuid`, pravidlo „kanonický desatinný text s presne
//! mierkou účtu“ drží `mmex_import::decimal_from_minor` a mapa chýb
//! write-knižnice je `finance_import_commit::import_error`.
//!
//! # Obálka tela (rozhodnutie, nie vkus)
//!
//! `import/commit` má telom **súbor**. CSV commit potrebuje navyše mapovanie
//! stĺpcov, kódovanie a cieľový účet. Merania, ktoré rozhodli:
//!
//! * `MAX_IMPORT_BYTES` = 32 MiB (strop routy),
//!   `IMPORT_TRANSPORT_LIMIT_BYTES` = 33 MiB, globálny
//!   `GLOBAL_BODY_LIMIT_BYTES` = 2 MiB — globálny strop sa **nezvyšuje**;
//! * náhľad **neposielava nastavenia vôbec**: `preview_import` volá
//!   `preview_csv(&body, &CsvSettings::default(), None)`, t.j. žiadny kanál
//!   pre mapovanie dnes neexistuje a nie je čo opakovať;
//! * precedent „súbor vnútri JSON tela“ v repozitári **je** —
//!   `finance_backup` posiela archív kódovaným reťazcom v JSON a
//!   `MAX_HEX_ARCHIVE_BYTES = 2 * MAX_ARCHIVE_BYTES` mu dáva meraný základ.
//!
//! Voľba: **JSON obálka** (`file` hex, `account_id`, `mapping`,
//! `delimiter`, `decimal_sep`, `date_format`, `header_rows`, `invert_sign`;
//! **WI 355 aditívne** aj `preset` — id bankového presetu, resp. rozpoznanie
//! banky z hlavičky).
//! Karta menuje presne tieto položky („telo nesie súbor + mapovanie stĺpcov
//! … kódovanie a cieľový účet“); query parametre by mapovanie stĺpcov s
//! diakritikou a medzerami dostali do URL, kde sa ťažko čítajú a ľahko
//! skreslia. Kódovanie súboru je **hex**, nie base64, a dôvod je nameraný,
//! nie vkusový: `base64` je v `crates/node/Cargo.toml` len
//! `[dev-dependencies]` (riadok 143 — používa ho len testovací LiveKit
//! webhook), takže produkčná cesta by vyžadovala novú závislosť a zmenu
//! lockfile. `hex` už produkčná cesta má (`myhsn_core::record::from_hex`,
//! `to_hex`) a `finance_backup` ním rieši tou istú otázku („súbor vnútri
//! JSON tela“) vrátom zdvojnásobeného stropu `MAX_HEX_ARCHIVE_BYTES =
//! 2 * MAX_ARCHIVE_BYTES`. 2× overhead pri 32 MiB strope routy ponecháva
//! 16 MiB CSV — strop dátových riadkov je `DEFAULT_MAX_CSV_ROWS` = 100 000
//! (~6 MB textu → 12 MB v obálke), takže limit nepoškodzuje reálny import.
//!
//! # Spätná kompatibilita `.mmb` (meraná, nie sľúbená)
//!
//! Rozhodovanie je **z obsahu**, rovnako ako `detect_format` (WI 251):
//!
//! 1. `SQLite format 3\0` → existujúca raw-bajtová vetva, **bajt od bajtu
//!    bez zmeny**;
//! 2. inak: telo je JSON **objekt s kľúčom `file`** → CSV vetva tohto
//!    modulu;
//! 3. inak: existujúca menovitá chyba `import_format_unsupported`.
//!    Stráž `wi255_commit_csv_hlasia_import_format_unsupported_a_db_sa_nezmeni`
//!    musí zostať zelená: hrubý CSV text nie je JSON objekt, takže padá
//!    presne do tretej vetvy.
//!
//! `Content-Type` sa ako rozhodnutie **nečíta**: WI 251 zdokumentoval, že
//! hlavička uploadu nie je dôveryhodná (prípona ani hlavička nerozhodujú o
//! obsahu), a dvoje dvere s rôznym slovníkom by boli dve pravdy o jednom
//! súbore.
//!
//! # Mierka meny (D-75, D-135)
//!
//! Mierku **nikdy neposielava klient** a nikdy sa nededí z defaultu `2`.
//! Berie sa z riadka cieľového účtu (`fin_account.currency_scale`) čítačom
//! `accounts::account_row` — tým istým, ktorým ju číta brána `txn_create`.
//! `CsvSettings.currency_scale` sa ním **prepíše**; kľúč `currency_scale` v
//! obálke je zakázaný kľúč → menovitá chyba. Suma sa parsovala v tejto
//! miere (`parse_amount_i64`) a na drôt ide
//! `decimal_from_minor(minor, scale)`, teda reťazec s **presne** toľkými
//! miestami, koľko `check_amount_canonical` (D-75) od klienta vyžaduje.
//!
//! # Znamienko a `Direction`
//!
//! `preview_csv` už rozhodol na jedinom mieste: `Výber` → záporné, `Vklad`
//! → kladné, stĺpec `Typ`/`Type` (`Direction::Withdrawal`/`Deposit`) musí
//! súhlasiť so znamienkom v bunke, inak `csv_direction_conflict`;
//! `invert_sign` sa aplikuje naposledy. Zápis preto **neprekladá smer** —
//! píše kanonickú sumu. Zhoduje sa to so `.mmb` write-cestou, ktorá robí
//! `Withdrawal → −TRANSAMOUNT`, `Deposit → +TRANSAMOUNT`; dva prevody tej
//! istej domény by sa raz rozišli.
//!
//! # Duplicitné riadky (pravidlo, ktoré treba vedieť pred importom)
//!
//! Identita riadku je `finance_csv::duplicate_key` = dátum + suma +
//! príjemca + poznámka (MMEX 1.9.2; príjemca a poznámka case-insensitive).
//! `tx_id` sa z nej derivuje deterministicky spolu s cieľovým účtom, preto:
//!
//! * **dva rovnaké riadky v jednom súbore** → tá istá identita → **druhý sa
//!   nezapíše** a odpoveď ho spočíta v `duplicate_rows_skipped` (karta:
//!   „duplicitné riadky (rovnaký fingerprint) sa nezapíšu druhýkrát“);
//!   náhľad pred tým istým kľúčom varuje (`duplicate_row`), takže náhľad
//!   neklame o tom, čo zápis urobí;
//! * **re-import toho istého súboru** → rovnaké bajty → rovnaký
//!   `file_fingerprint` → rovnaké `op_id` → marker `fin_applied_op`
//!   preskočí **pred** appendom → **0 nových riadkov** v `records`,
//!   `fin_applied_op` aj `fin_transaction`;
//! * **iný súbor s rovnakým riadkom v tom istom účte** → iný fingerprint →
//!   iné `op_id`, ale ten istý `tx_id` → UNIQUE v projekcii → hlasný
//!   `import_conflict_with_existing_data` a **nič** sa nezapíše.
//!
//! # MYHSN-102-dup (karta 570): prekrývajúce sa obdobia — report, nie stráž
//!
//! Vyššie pravidlo chráni **identické** riadky. Keď ale banka znova vydá
//! výpis a text riadka driftne (memo alebo príjemca iný pravopis),
//! `duplicate_key` je iný → `tx_id` iný → duplikát prejde ticho. Odpoveď
//! commitu preto nesie **aditívne** pole `period_overlap` — informačný
//! report prekrývajúceho sa obdobia (počty + zoznam uvoľnených zhôd),
//! ktorý počíta [`finance_csv_overlap`] tou istou funkciou ako náhľad
//! (D-37) a **pred** zápisom. Zámerne **nie** chyba a **nie** auto-skip: znovuvydaný
//! výpis môže byť aj legitímna korekcia a tichý skip by ju zahodil; hlasná
//! 409 stráž identických riadkov ostáva bez zmeny. Detail pravidiel a
//! odôvodnenie sú v hlavičke modulu `finance_csv_overlap`.
//!
//! # Atómovosť a D-127
//!
//! Ktorákoľvek chyba riadka (neparsovateľná suma, zlý dátum, neznámy smer,
//! neexistujúca kategória, nejednoznačná kategória, neexistujúci príjemca,
//! príliš dlhá poznámka) ukončí commit **skôr, než sa otvorí transakcia** —
//! zápis sa nikdy nezačne, takže nie čo vracať. Veta menovito povie
//! **číslo riadku** (`RowError.row_no` je fyzická línia začiatku riadku,
//! 1-based, ktorú počíta parser v `finance_csv`) a menovitý kód riadka.
//! Interné názvy schémy sa do vety nedostávajú: write-cesta používa
//! `error_envelope::client_detail` a tento súbor pridáva len vlastné vety.
//!
//! # Čo rez zámerne **nezapisuje**
//!
//! * `číslo` (`Field::Number`) — `fin_transaction` nemá stĺpec pre číslo
//!   transakcie (MIGRATION_V1 v `finance/accounts.rs` má `note`, `status`,
//!   …; V8 pridáva `account_number` **na účte** a V13 `followup`, nie číslo
//!   položky). Pridať by ho znamenalo **migráciu bez OK M2 (D-100)** →
//!   nepíše sa a jeho prítomnosť sa **nehltá**: odpoveď ju hlási v
//!   `not_imported` (vzor WI 235/239 a `.mmb` commit).
//! * `tagy` (`Field::Tags`) — CSV nesie názvy štítkov, `fin_tx_tag` kľučuje
//!   `(book_id, tx_id, tag_id)` a vytváranie štítkov z CSV je samostatné
//!   rozhodnutie o identite štítka. Oznámené v `not_imported`.
//! * zakladanie chýbajúcich kategórií a príjemcov — vyriešenie mena na ID je
//!   tu **rezervácia existujúceho** záznamu. Zakladanie by vyžadovalo
//!   pravidlo identity pre názov v strome (unikátny index na tom nie je) a
//!   to je rozhodnutie pre samostatný rez, nie tichá domnienka tohto.

use std::collections::HashSet;

use axum::http::StatusCode;
use myhsn_core::modules::ModuleLimits;
use myhsn_core::record::from_hex;
use rusqlite::Connection;
use serde_json::{json, Map, Value};

use crate::api::{ApiError, SharedStore};

use super::finance;
use super::finance::mmex_import::{self, OpSpec};
use super::finance_csv::{self, ColumnMap, CsvPreview, CsvSettings, DateFormat, PreviewRow};
use super::finance_csv_overlap;
use super::finance_csv_presets::{self, BankPreset, PresetMatch, SETTING_ENVELOPE_KEYS};
use super::finance_import_commit::import_error;
use super::finance_import_preview::{clip, MAX_IMPORT_BYTES};

/// Kľúč obálky, ktorým sa CSV commit **rozozná** od raw `.mmb` tela.
/// **WI 346:** `pub(crate)` — QIF vetva tej istej routy používa tú istú
/// obálku aj ten istý kľúč; dve mená pre tú istú zložku tela by boli druhá
/// pravda o tom istom tele (D-37).
pub(crate) const ENVELOPE_FILE_KEY: &str = "file";

/// Povolené kľúče obálky. Neznámy kľúč je menovitá chyba, nie tiché
/// prehltnutie (rovnaká doktrína ako `reject_unknown_keys`, WI 162).
/// **WI 355 (aditívne):** `preset` — id bankového presetu
/// ([`finance_csv_presets`](super::finance_csv_presets)); existujúce kľúče
/// aj ich zoznam v chybách zostávajú bez zmeny.
const ENVELOPE_KEYS: [&str; 10] = [
    ENVELOPE_FILE_KEY,
    "account_id",
    "mapping",
    "delimiter",
    "decimal_sep",
    "date_format",
    "header_rows",
    "invert_sign",
    "preset",
    // **WI 569 rez 3 (MYHSN-102, AC #7135):** opravy riadkov z náhľadu
    // importu — aditívny kľúč (absencia = správanie pred rezom 3).
    "row_overrides",
];

/// Kľúče, ktoré klient **nesmie** poslať: mierku diktuje účet (D-75).
const FORBIDDEN_KEYS: [&str; 1] = ["currency_scale"];

/// Rozšírené telo `import/commit` pre CSV.
#[derive(Debug)]
pub struct CsvCommitRequest {
    /// Dekódované bajty CSV súboru — presne to, z čoho sa počíta
    /// `file_fingerprint` aj identita riadkov.
    pub file: Vec<u8>,
    /// Cieľový účet (UUID). Menom sa účet v CSV ceste nehľadá. Pôvodný
    /// komentár tu tvrdil, že `fin_account` nemá unikátny index na názov —
    /// to nebola pravda: existuje `fin_account_name_live` UNIQUE na
    /// `(book_id, name) WHERE trashed_on IS NULL` (`finance/accounts.rs:91`).
    /// Rozhodnutie platí z iného dôvodu: index je **case-sensitive**, teda
    /// `Termínovaný` a `termínovaný` sú dva živé účty a hľadanie menom by
    /// bolo nejednoznačné. QIF vetva (WI 346) menom hľadá preto, že `L[Názov]`
    /// iný identifikátor nenesie — a nejednoznačnosť odmieta
    /// (`qif_transfer_account_ambiguous`).
    pub account_id: String,
    /// Explicitné mapovanie stĺpcov; prázdne = automatické z hlavičky
    /// (tokenová tabuľka `finance_csv::HEADER_TOKENS`).
    pub mapping: Vec<ColumnMap>,
    /// Kódovanie / oddeľovač / dátum. `currency_scale` sa prepíše mierkou
    /// účtu — klient k nemu nemá kanál.
    pub settings: CsvSettings,
    /// **WI 355 (aditívne):** bankový preset, ktorý obálka použila — buď
    /// z explicitného kľúča `preset`, alebo z rozoznania hlavičky
    /// ([`resolve_preset`]). `None` = existujúca cesta ručného mapovania.
    /// Slúži len aditívnemu poľu `detected_bank` odpovede; stroj
    /// `finance_csv` o ňom nevie nič (D-37).
    pub preset: Option<&'static BankPreset>,
    /// **WI 569 rez 3 (MYHSN-102, AC #7135):** opravy riadkov z náhľadu
    /// importu — používateľ zmenil príjemcu/kategóriu; `remember`
    /// (default true) udelí učenie `learned` pravidla z tej opravy.
    /// Prázdne = správanie pred rezom 3 (spätná kompatibilita).
    pub row_overrides: Vec<RowOverride>,
}

/// **WI 569 rez 3:** jedna oprava riadku náhľadu. `row_no` je číslo
/// riadku z náhľadu (`PreviewRow.row_no`); cieľe sú id živých záznamov
/// knihy (validujú sa pri commite — rovnaký pohľad ako cieľ pravidla:
/// príjemca `active = 1`, kategória mimo koša); `remember = None`
/// znamená default `true` (AC: „voľba zapamätať — predvolene zapnutá").
#[derive(Debug, Clone)]
pub struct RowOverride {
    pub row_no: usize,
    pub payee_id: Option<String>,
    pub category_id: Option<String>,
    pub remember: Option<bool>,
}

/// Pole `row_overrides`: pole objektov `{row_no, payee_id?, category_id?,
/// remember?}`. Absencia = prázdne (spätná kompatibilita). Neznámy kľúč
/// v položke je chyba obálky (WI 162 — rovnaká disciplína ako `mapping`).
pub(crate) fn parse_row_overrides(value: Option<&Value>) -> Result<Vec<RowOverride>, ApiError> {
    let rows = match value {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(rows)) => rows,
        Some(_) => return Err(envelope_invalid("`row_overrides` je pole objektov")),
    };
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let Some(obj) = row.as_object() else {
            return Err(envelope_invalid("položka `row_overrides` je objekt"));
        };
        for key in obj.keys() {
            if !["row_no", "payee_id", "category_id", "remember"].contains(&key.as_str()) {
                return Err(envelope_invalid(format!(
                    "neznámy kľúč `{key}` v `row_overrides` (dovolené: row_no, payee_id, category_id, remember)"
                )));
            }
        }
        let row_no = obj.get("row_no").and_then(Value::as_u64).ok_or_else(|| {
            envelope_invalid("`row_overrides[].row_no` je celé číslo")
        })? as usize;
        let opt_str = |key: &str| -> Result<Option<String>, ApiError> {
            match obj.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(s)) => Ok(Some(s.clone())),
                Some(_) => Err(envelope_invalid(format!(
                    "`row_overrides[].{key}` je reťazec alebo null"
                ))),
            }
        };
        let remember = match obj.get("remember") {
            None | Some(Value::Null) => None,
            Some(Value::Bool(b)) => Some(*b),
            Some(_) => return Err(envelope_invalid("`row_overrides[].remember` je boolean")),
        };
        out.push(RowOverride {
            row_no,
            payee_id: opt_str("payee_id")?,
            category_id: opt_str("category_id")?,
            remember,
        });
    }
    Ok(out)
}

/// Chyba obálky (D-64: meno, nie číslo). **WI 346:** zdieľaná aj QIF vetvou
/// — tá istá obálka tela má aj tú istú abecedu chýb (D-37).
pub(crate) fn envelope_invalid(detail: impl Into<String>) -> ApiError {
    ApiError::coded(
        StatusCode::BAD_REQUEST,
        detail.into(),
        "import_commit_envelope_invalid",
    )
}

/// Rozpoznanie CSV obálky **z tela** `import/commit`.
///
/// `Ok(None)` je kľúčové pre spätnú kompatibilitu: telo, ktoré nie je JSON
/// objekt s kľúčom `file`, nie je naša vec a handler s ním naloží presne
/// ako doteraz. `Ok(Some)` už znamená, že klient chce CSV cestu — od tohto
/// miesta sú všetky defekty menovité chyby, nikdy tichý fallback.
pub fn parse_envelope(body: &[u8]) -> Result<Option<CsvCommitRequest>, ApiError> {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return Ok(None);
    };
    let Some(object) = value.as_object() else {
        return Ok(None);
    };
    if !object.contains_key(ENVELOPE_FILE_KEY) {
        return Ok(None);
    }
    // Od tu je obálka naša: neznámy kľúč nesmie zmiznúť ticho (WI 162).
    for key in object.keys() {
        if ENVELOPE_KEYS.contains(&key.as_str()) {
            continue;
        }
        if FORBIDDEN_KEYS.contains(&key.as_str()) {
            return Err(envelope_invalid(format!(
                "kľúč `{key}` obálka nepripúšťa — mierku meny diktuje cieľový účet, nie klient (D-75)"
            )));
        }
        return Err(envelope_invalid(format!(
            "neznámy kľúč obálky `{key}` (dovolené: {})",
            ENVELOPE_KEYS.join(", ")
        )));
    }

    let file_hex = string_field(object, ENVELOPE_FILE_KEY)?;
    let file = from_hex(file_hex.trim()).ok_or_else(|| {
        ApiError::coded(
            StatusCode::BAD_REQUEST,
            format!("`{ENVELOPE_FILE_KEY}` nie je platný hex (očakáva sa hex-reťazec bajtov súboru)"),
            "import_commit_file_undecodable",
        )
    })?;
    if file.is_empty() {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "súbor v obálke je prázdny",
            "import_empty_body",
        ));
    }

    let account_id = string_field(object, "account_id")?.to_string();
    let mut mapping = parse_mapping(object.get("mapping"))?;
    let mut settings = parse_settings(object)?;
    // **WI 355:** preset z kľúča `preset` alebo z rozoznania hlavičky — to
    // isté miesto prenáša do presetu aj náhľad (D-37).
    let preset = resolve_preset(object, &file, &mut settings, &mut mapping)?;
    // **WI 569 rez 3:** opravy riadkov — tent istý princíp ako `mapping`
    // (WI 391): jeden parser na jednom mieste, neznámy kľúč nehlasí ticho.
    let row_overrides = parse_row_overrides(object.get("row_overrides"))?;

    Ok(Some(CsvCommitRequest {
        file,
        account_id,
        mapping,
        settings,
        preset,
        row_overrides,
    }))
}

/// Pole `mapping`: pole objektov `{column, field}`. Absencia = automatické
/// mapovanie z hlavičky.
///
/// **WI 391:** `pub(crate)` — náhľadová ruta (`finance_import_preview`) číta
/// mapovanie **tou istou funkcou** ako commit (D-37: žiadny druhý parser).
/// Mení sa len viditeľnosť, správanie je bez zmeny.
pub(crate) fn parse_mapping(value: Option<&Value>) -> Result<Vec<ColumnMap>, ApiError> {
    let rows = match value {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(rows)) => rows,
        Some(_) => return Err(envelope_invalid("`mapping` je pole objektov")),
    };
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let Some(row) = row.as_object() else {
            return Err(envelope_invalid("položka `mapping` je objekt {column, field}"));
        };
        for key in row.keys() {
            if !["column", "field"].contains(&key.as_str()) {
                return Err(envelope_invalid(format!(
                    "neznámy kľúč mapovania `{key}` (dovolené: column, field)"
                )));
            }
        }
        out.push(ColumnMap {
            column: string_field(row, "column")?.to_string(),
            field: string_field(row, "field")?.to_string(),
        });
    }
    Ok(out)
}

/// Nastavenia kódovania. Mierka meny tu nie je — diktuje ju účet.
///
/// **WI 391:** `pub(crate)` — náhľadová ruta číta nastavenie **tou istou
/// funkcou** ako commit (D-37: žiadny druhý parser). Mení sa len
/// viditeľnosť, správanie je bez zmeny.
pub(crate) fn parse_settings(object: &Map<String, Value>) -> Result<CsvSettings, ApiError> {
    let mut settings = CsvSettings::default();
    if let Some(d) = object.get("delimiter") {
        settings.delimiter = Some(one_char(d, "delimiter")?);
    }
    if let Some(d) = object.get("decimal_sep") {
        settings.decimal_sep = one_char(d, "decimal_sep")?;
    }
    if let Some(f) = object.get("date_format") {
        let token = f.as_str().ok_or_else(|| {
            envelope_invalid("`date_format` je reťazec (YYYY-MM-DD | DD.MM.YYYY | MM/DD/YYYY)")
        })?;
        settings.date_format = DateFormat::parse(token).map_err(|e| envelope_invalid(e.to_string()))?;
    }
    if let Some(h) = object.get("header_rows") {
        settings.header_rows = h
            .as_u64()
            .ok_or_else(|| envelope_invalid("`header_rows` je nezáporné celé číslo"))?
            as usize;
    }
    if let Some(i) = object.get("invert_sign") {
        settings.invert_sign = i
            .as_bool()
            .ok_or_else(|| envelope_invalid("`invert_sign` je true/false"))?;
    }
    Ok(settings)
}

/// **WI 355:** rozpoznanie a aplikácia bankového presetu pre CSV obálku —
/// **jedno miesto pre náhľad aj commit** (D-37: žiadny druhý parser, žiadne
/// druhé pravidlo; volá ho `parse_envelope` commitu aj
/// `parse_preview_envelope` náhľadu).
///
/// Poradie (hlavička modulu `finance_csv_presets`, D-37):
///
/// 1. Kľúč `preset` v obálke — **explicitný override**: klient banku
///    výslovne potvrdzuje a detekcia sa vôbec nepýta (preset sa aplikuje,
///    aj keby hlavička sedela na inú banku alebo na žiadnu). Neznámy id je
///    menovitá chyba, ktorá vymenúva dovolené id (nie tichý default). Ak
///    súbor nezapadá do presetu, dopyt končí menovitou chybou mapovania —
///    nikdy tichý fallback na detekciu či ručnú cestu.
/// 2. Bez kľúča a bez klientskeho `mapping` — detekcia z hlavičky
///    ([`finance_csv_presets::detect_preset`]): presne jedna zhoda → preset;
///    žiadna alebo ambigúna → existujúca cesta ručného mapovania, **nikdy
///    hádanie**.
/// 3. Klientske `mapping` prítomné (a bez kľúča `preset`) — ručná cesta,
///    detekcia sa nedotýka mapovania, ktoré klient prevzal.
///
/// `detected_bank` odpovede hlási **to, čo sa reálne aplikovalo** (pri
/// prítomnom kľúči klientskú voľbu, nie hádanú detekciu) — jeden zdroj
/// pravdy pre FE.
///
/// Rozpoznaný preset **preplní** nastavenia a stĺpce (explicitný klientsky
/// kľúč vyhráva — `apply_preset`); prepíše iba to, čo klient nedefinoval.
pub(crate) fn resolve_preset(
    object: &Map<String, Value>,
    file: &[u8],
    settings: &mut CsvSettings,
    mapping: &mut Vec<ColumnMap>,
) -> Result<Option<&'static BankPreset>, ApiError> {
    let preset = match object.get("preset") {
        None => {
            // Bez explicitného kľúča: detekcia beží len vtedy, keď si klient
            // neprevzal mapovanie sám — jeho `mapping` je ručná cesta a
            // detekcia ju nemá kedy prepisovať.
            if !mapping.is_empty() {
                return Ok(None);
            }
            match finance_csv_presets::detect_preset(file) {
                PresetMatch::Unique(p) => Some(p),
                // Ambigua alebo žiadna zhoda — existujúca ručná cesta, nie hádanie.
                PresetMatch::Ambiguous { .. } | PresetMatch::None => None,
            }
        }
        Some(value) => {
            let id = value
                .as_str()
                .ok_or_else(|| envelope_invalid("`preset` je reťazec — id banky (napr. `slsp`)"))?;
            Some(finance_csv_presets::preset_by_id(id).ok_or_else(|| {
                envelope_invalid(format!(
                    "neznámy preset `{id}` (dovolené: {})",
                    finance_csv_presets::preset_ids().join(", ")
                ))
            })?)
        }
    };
    if let Some(p) = preset {
        let client_sent: Vec<&str> = object
            .keys()
            .map(String::as_str)
            .filter(|key| SETTING_ENVELOPE_KEYS.contains(key))
            .collect();
        finance_csv_presets::apply_preset(p, settings, mapping, &client_sent);
    }
    Ok(preset)
}

/// **WI 355 (aditívne):** hodnota poľa `detected_bank` odpovede — preset ako
/// `{id, bank}`, inak `null` (ručná cesta). Rovnaký tvar na oboch routách.
pub(crate) fn detected_bank_json(preset: Option<&'static BankPreset>) -> Value {
    match preset {
        Some(p) => json!({ "id": p.id, "bank": p.bank }),
        None => Value::Null,
    }
}

/// Povinný reťazcový kľúč objektu.
pub(crate) fn string_field<'a>(object: &'a Map<String, Value>, key: &str) -> Result<&'a str, ApiError> {
    object
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| envelope_invalid(format!("kľúč `{key}` je povinný reťazec")))
}

/// Jednoznakový kľúč (oddeľovač, desatinný znak).
pub(crate) fn one_char(value: &Value, key: &str) -> Result<char, ApiError> {
    let text = value
        .as_str()
        .ok_or_else(|| envelope_invalid(format!("kľúč `{key}` je reťazec jedného znaku")))?;
    let mut chars = text.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => Ok(c),
        _ => Err(envelope_invalid(format!(
            "kľúč `{key}` je práve jeden znak, nie `{text}`"
        ))),
    }
}

/// **WI 390 (D-127):** menovitý kód vo vete **presne raz**. `RowError.detail`
/// stavia v `finance_csv` `Display` chyby (`DateError`, `AmountError`) a ten
/// už kód nesie na začiatku (`csv_bad_date: …`). Veta ho pridáva sama, bez
/// orezu by klient čítal `csv_bad_date: csv_bad_date:`. Ak `detail` kód
/// nenesie (väčšina volaní), orez sa neaplikuje a veta sa nemení.
fn once_code<'a>(code: &str, detail: &'a str) -> &'a str {
    detail
        .strip_prefix(code)
        .and_then(|rest| rest.strip_prefix(": "))
        .unwrap_or(detail)
}

/// Menovitá veta o chybnom riadku **s číslom riadku** (D-127). Kód riadka
/// je kód zo stroja CSV (`csv_amount_precision`, `csv_bad_date`, …) alebo
/// kód tohto rezu (`csv_category_not_found`, …).
fn row_invalid(row_no: usize, code: &str, detail: &str) -> ApiError {
    ApiError::coded(
        StatusCode::BAD_REQUEST,
        format!("riadok {row_no}: {code}: {}", clip(once_code(code, detail), 300)),
        "import_csv_row_invalid",
    )
}

/// Zlyhanie **štruktúry** CSV — tá istá obálka ako náhľadová ruta
/// (`import_parse_failed`, `csv: <Display>`). **WI 390:** chyby mapovania
/// sem nepatria — majú vlastné menovité kódy ([`preview_error`]), lebo
/// klient nesmie rozlišovať variant `MapError` z reťazca (D-127).
fn parse_failed(detail: &str) -> ApiError {
    ApiError::coded(
        StatusCode::BAD_REQUEST,
        format!("csv: {}", clip(detail, 300)),
        "import_parse_failed",
    )
}

/// **WI 390 (D-127):** zlyhanie `preview_csv` sa mapuje **podľa typu**, nie
/// parsovaním reťazca. `PreviewError::Map(MapError::…)` má pre každý variant
/// vlastný menovitý kód; `PreviewError::Csv` (skutočná parse chyba súboru)
/// ostáva na `import_parse_failed` ako na náhľadovej rute. Veta si zachováva
/// tvar `csv: <Display>` — `Display` je doménová veta a interné názvy schémy
/// neobsahuje.
///
/// **WI 391:** `pub(crate)` — náhľadová ruta volá **tú istú funkciu**, takže
/// commit a náhľad o tom istom defekte hovoria rovnakým kódom a rovnakou
/// vetou (M2 pozn. 3 k 130!234: dva slovníky pre jednu pravdu sú D-127
/// porušené dvakrát, nie raz). `PreviewError::Csv` ostáva bajtovo identická
/// so starou náhľadovou vetvou `parse_failed("csv", …)`.
pub(crate) fn preview_error(e: finance_csv::PreviewError) -> ApiError {
    let code = match &e {
        finance_csv::PreviewError::Csv(_) => return parse_failed(&e.to_string()),
        finance_csv::PreviewError::Map(me) => match me {
            finance_csv::MapError::UnknownField { .. } => "import_csv_map_unknown_field",
            finance_csv::MapError::UnknownColumn { .. } => "import_csv_map_unknown_column",
            finance_csv::MapError::DuplicateField { .. } => "import_csv_map_duplicate_field",
            finance_csv::MapError::AmountModeConflict => "import_csv_map_amount_mode_conflict",
            finance_csv::MapError::MissingField { .. } => "import_csv_map_missing_field",
        },
    };
    ApiError::coded(
        StatusCode::BAD_REQUEST,
        format!("csv: {}", clip(&e.to_string(), 300)),
        code,
    )
}

/// Deterministické `source_id` pre [`mmex_import::derived_uuid`] z identity
/// riadku. blake3, žiadna náhoda — rebuild musí dostať tie isté id
/// (rovnaká veta ako pri `derived_uuid` v otcovi). `\x1f` sa v CSV bunkách
/// nevyskytuje (riadiaci znak), preto sa zložky nedajú zameniť posunom.
fn row_source_id(account_id: &str, row: &PreviewRow) -> i64 {
    let key = {
        let (year, month, day, amount, payee, notes) = finance_csv::duplicate_key(row);
        format!("{account_id}\u{1f}{year:04}-{month:02}-{day:02}\u{1f}{amount}\u{1f}{payee}\u{1f}{notes}")
    };
    let digest = blake3::hash(key.as_bytes());
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&digest.as_bytes()[..8]);
    i64::from_le_bytes(bytes)
}

/// Výsledok hľadania kategórie (**WI 569 rez 2**): `resolved` =
/// rezervované ID (`None` = cesta prázdna alebo segment sa v knihe
/// nenašiel); `failed_segment` = prvý segment, pre ktorý v
/// knihe kategória nie je — menovitá chyba menuje segment aj celú cestu.
#[derive(Debug)]
pub(crate) struct CategoryLookup {
    pub resolved: Option<String>,
    pub failed_segment: Option<String>,
}

/// Menovitá chyba „kategória v knihe neexistuje" — jedna veta na jedno
/// miesto (D-37); volá ju [`resolve_category`] aj CSV `build_plan` po
/// tom, čo pravidlo neprinieslo kategóriu.
fn category_not_found(
    segment: &str,
    row: &PreviewRow,
    invalid: &dyn Fn(&str, &str) -> ApiError,
) -> ApiError {
    invalid(
        "csv_category_not_found",
        &format!(
            "kategória `{segment}` v knihe neexistuje (cesta `{}`) — import ju nezakladá",
            row.category_path.join(":")
        ),
    )
}

/// **WI 569 rez 2 (MYHSN-102):** tá istá rezervácia ako
/// [`resolve_category`], ale not-found nie je chyba — volajúci (CSV
/// `build_plan`) má príležitosť premostiť bankový text pravidlom;
/// chyba sa konštruuje až po pravidlách ([`category_not_found`],
/// jedna veta — D-37). Nejednoznačnosť a zlyhanie hľadania zostávajú
/// hlasné chyby aj tu — pravidlo nesmie ticho vybrať z rovných.
///
/// **WI 346:** `pub(crate)` a `invalid` je konštruktorka chyby. Pravidlo
/// rezervácie (krok po kroku, nejednoznačnosť = hlasná chyba, nič sa
/// nezakladá) je **jedno miesto** (D-37); líši sa len veta, ktorou ktorý
/// formát menuje svoj záznam — CSV hovorí `riadok N`, QIF `záznam N`.
pub(crate) fn resolve_category_soft(
    conn: &Connection,
    book_id: &str,
    row: &PreviewRow,
    invalid: &dyn Fn(&str, &str) -> ApiError,
) -> Result<CategoryLookup, ApiError> {
    let mut parent: Option<String> = None;
    for segment in &row.category_path {
        let candidates =
            finance::categories::category_ids_by_name(conn, book_id, segment, parent.as_deref())
                .map_err(|e| {
                    // **D-127:** `ModuleOpError.reason` vie niesť SQL úryvok.
                    // Ten patrí do logu, nie na drôt — klient dostane
                    // doménovú vetu (rovnaké rozhodnutie ako WI 344
                    // follow-up, `reminder_log.rs`).
                    tracing::warn!(reason = %e.reason, "csv import: hľadanie kategórie zlyhalo");
                    invalid(
                        "csv_category_lookup_failed",
                        "hľadanie kategórie v knihe zlyhalo",
                    )
                })?;
        match candidates.len() {
            0 => {
                return Ok(CategoryLookup {
                    resolved: None,
                    failed_segment: Some(segment.clone()),
                });
            }
            1 => parent = candidates.into_iter().next(),
            n => {
                return Err(invalid(
                    "csv_category_ambiguous",
                    &format!(
                        "kategória `{segment}` nie je jednoznačná — pod rovnakým rodičom je {n} s tým istým názvom"
                    ),
                ));
            }
        }
    }
    Ok(CategoryLookup {
        resolved: parent,
        failed_segment: None,
    })
}

/// Kategória: cesta názvov z CSV sa rezervuje na existujúce ID krok po kroku.
/// `csv_category_not_found` a `csv_category_ambiguous` sú chyby riadku —
/// ticho vytvoriť chýbajúcu kategóriu by znamenalo vymyslieť identitu,
/// ktorú tento rez nedostal ako rozhodnutie, a ticho vybrať prvú z dvoch
/// rovnako pomenovaných to isté. QIF vetva volá túto funkciu a jej
/// správanie sa nemení; CSV `build_plan` volá [`resolve_category_soft`],
/// aby medzi lookupom a chybou stihlo pravidlo (F18e vzory).
pub(crate) fn resolve_category(
    conn: &Connection,
    book_id: &str,
    row: &PreviewRow,
    invalid: &dyn Fn(&str, &str) -> ApiError,
) -> Result<Option<String>, ApiError> {
    let lk = resolve_category_soft(conn, book_id, row, invalid)?;
    if lk.resolved.is_none() {
        if let Some(seg) = lk.failed_segment {
            return Err(category_not_found(&seg, row, invalid));
        }
    }
    Ok(lk.resolved)
}

/// Príjemca: menom, tou istou rezerváciou ako brána
/// (`payees::payee_id_by_name` — case-insensitive, len aktívni).
/// Prázdna bunka = bez príjemcu. `invalid` má rovnaké odôvodnenie ako pri
/// kategórii: jedno pravidlo, dva slovníky viet (WI 346).
///
/// **WI 569 rez 2 (MYHSN-102):** not-found tu stále bola chyba; od rezu 2
/// má lookup dve polovice — [`resolve_payee_soft`] (nájdenie, nie chyba)
/// a táto funkcia (soft + menovitá chyba, keď príjemca nie je v knihe).
/// QIF vetva volí túto funkciu a jej správanie sa nemení; CSV `build_plan`
/// volí soft vetvu, aby medzi lookupom a chybou stihlo pravidlo
/// (F18e vzory). Veta Chyby je v jednom mieste ([`payee_not_found`]) —
/// D-37.
pub(crate) fn resolve_payee(
    conn: &Connection,
    book_id: &str,
    row: &PreviewRow,
    invalid: &dyn Fn(&str, &str) -> ApiError,
) -> Result<Option<String>, ApiError> {
    let found = resolve_payee_soft(conn, book_id, row, invalid)?;
    if found.is_none() && !row.payee.is_empty() {
        return Err(payee_not_found(row, invalid));
    }
    Ok(found)
}

/// Menovitá chyba „príjemca nie je v knihe" — jedna veta na jedno miesto
/// (D-37), volá ju [`resolve_payee`] aj CSV `build_plan` po tom, čo
/// pravidlo neprinieslo payee.
fn payee_not_found(row: &PreviewRow, invalid: &dyn Fn(&str, &str) -> ApiError) -> ApiError {
    invalid(
        "csv_payee_not_found",
        &format!("príjemca `{}` v knihe neexistuje — import ho nezakladá", row.payee),
    )
}

/// **WI 569 rez 2 (MYHSN-102):** lookup príjemcu bez not-found chyby —
/// nájdený príjemca = `Some(id)`; prázdna bunka aj nenájdený text =
/// `Ok(None)`. DB chyba lookupu ostáva hlasnou chybou (`csv_payee_lookup_failed`,
/// D-64). Volá ju CSV `build_plan`, ktoré po `None` skúsi pravidlá a
/// chybu `csv_payee_not_found` vyhodí až vtedy, keď pravidlo neprinieslo
/// payee; QIF vetva ju voliť nemusí ([`resolve_payee`] je nad ňou).
pub(crate) fn resolve_payee_soft(
    conn: &Connection,
    book_id: &str,
    row: &PreviewRow,
    invalid: &dyn Fn(&str, &str) -> ApiError,
) -> Result<Option<String>, ApiError> {
    if row.payee.is_empty() {
        return Ok(None);
    }
    finance::payees::payee_id_by_name(conn, book_id, &row.payee)
        .map_err(|e| {
            // **D-127:** rovnako ako pri kategórii — interný dôvod do logu,
            // klientovi doménová veta.
            tracing::warn!(reason = %e.reason, "csv import: hľadanie príjemcu zlyhalo");
            invalid(
                "csv_payee_lookup_failed",
                "hľadanie príjemcu v knihe zlyhalo",
            )
        })
}

/// Náhľad → plán operácií + počty. **Všetko čítanie** prebieha v bloku,
/// ktorý drží zámok; write-cesta si vezme zámok až potom (inak deadlock —
/// rovnaké poradie ako `finance_import_commit::commit_import`).
///
/// Duplikát (karta: „rovnaký fingerprint“) sa **neplánuje druhýkrát**:
/// kľúč je `finance_csv::duplicate_key`, teda ten istý, na ktorom náhľad
/// varuje.
///
/// **WI 569 rez 2 (MYHSN-102):** vedľa počtov vracia aj `rule_uses` —
/// zoznam `(index operácie, rule_id)` pravidiel, ktoré pri riadku
/// zohrali rolu (vyplnili chýbajúci príjemca/kategóriu, alebo záchránili
/// nepririesiteľný text príjemcu). `apply_plan` po idempotentnom preskoku
/// (`fin_applied_op`) inkrementuje `use_count` — replay dávky preto
/// nepriráta dvakrát (D-35).
/// Návrat [`build_plan`]: operácie + `rule_uses` (index operácie →
/// rule_id, WI 569 rez 2) + počty (duplikáty, čísla, tagy).
// **WI 569 rez 3:** šiesta položka = počet `learned` pravidiel vytvorených
// učením z opráv (aditívne pole odpovede `rules_learned`).
type PlanOut = (Vec<OpSpec>, Vec<(usize, String)>, usize, usize, usize, usize);

fn build_plan(
    conn: &Connection,
    book_id: &str,
    req: &CsvCommitRequest,
    preview: &CsvPreview,
    scale: u8,
) -> Result<PlanOut, ApiError> {
    let mut ops: Vec<OpSpec> = Vec::with_capacity(preview.rows.len());
    let mut rule_uses: Vec<(usize, String)> = Vec::new();
    let mut planned: HashSet<finance_csv::DuplicateKey> = HashSet::new();
    let mut duplicates = 0usize;
    let mut n_numbers = 0usize;
    let mut n_tags = 0usize;
    // **WI 569 rez 3:** opravy z náhľadu — mapa podľa row_no. Neznámy
    // riadok alebo duplačný row_no je chyba obálky (klient poslal nesúvis
    // s plánom), nie chyba riadku — hlási sa skôr, než sa čokoľvek číta.
    let valid_rows: HashSet<usize> = preview.rows.iter().map(|r| r.row_no).collect();
    let mut overrides: std::collections::HashMap<usize, &RowOverride> =
        std::collections::HashMap::new();
    for o in &req.row_overrides {
        if !valid_rows.contains(&o.row_no) {
            return Err(envelope_invalid(format!(
                "`row_overrides` obsahujú neznámy riadok {}",
                o.row_no
            )));
        }
        if overrides.insert(o.row_no, o).is_some() {
            return Err(envelope_invalid(format!(
                "`row_overrides` obsahujú riadok {} viackrát",
                o.row_no
            )));
        }
    }
    // In-plan deduplikačný kľúč učenia: dva opravy rovnakého vzoru v jednej
    // dávke — vyhrá prvá (idempotenciu naprieč dávkami drží DB dedup v
    // `plan_correction`; duplicita v rámci jedného planu je zriedkavý edge,
    // vedome zdokumentovaný).
    let mut planned_learn: HashSet<String> = HashSet::new();
    let mut rules_learned = 0usize;

    for row in &preview.rows {
        if !row.number.is_empty() {
            n_numbers += 1;
        }
        if !row.tags.is_empty() {
            n_tags += 1;
        }
        // Strop poznámky stráže aj brána, ale tá nepozná číslo riadku. Tu
        // je veta s číslom (D-127) a zápis sa vôbec nezačne.
        if row.notes.chars().count() > 500 {
            return Err(row_invalid(
                row.row_no,
                "csv_note_too_long",
                "poznámka má viac ako 500 znakov",
            ));
        }
        if !planned.insert(finance_csv::duplicate_key(row)) {
            duplicates += 1;
            continue;
        }
        let invalid = |code: &str, detail: &str| row_invalid(row.row_no, code, detail);
        // **WI 569 rez 2 (MYHSN-102):** lookupy bez not-found chyby —
        // pravidlá (F18e vzory) vedia bankový text („TESCO #1234",
        // kategória „Energia") premostiť na príjemca/kategóriu v knihe.
        // Menovité chyby prichádzajú AŽ po pravidlách, rovnaké vety
        // (D-37: jeden zdroj chýb).
        let cat_lk = resolve_category_soft(conn, book_id, row, &invalid)?;
        let mut category_id = cat_lk.resolved;
        let mut payee_id = resolve_payee_soft(conn, book_id, row, &invalid)?;
        // **WI 569 rez 3 (AC #7135):** oprava z náhľadu — explicitný
        // truth používateľa prežíva nad lookupom riadku (výslovná oprava
        // vyhráva nad bankovým textom aj nad pravidlom). Cieľ sa validuje
        // živý (rovnaký pohľad ako cieľ pravidla: príjemca `active = 1`,
        // kategória mimo koša); neplatný cieľ je menovitá chyba riadku.
        let ov = overrides.get(&row.row_no).copied();
        if let Some(o) = ov {
            if let Some(pid) = o.payee_id.as_deref() {
                if !finance::payee_rules::payee_live(conn, book_id, pid).map_err(|e| {
                    tracing::warn!(reason = %e.reason, "csv import: override look-up payee zlyhal");
                    invalid(
                        "csv_payee_lookup_failed",
                        "hľadanie príjemcu v knihe zlyhalo",
                    )
                })? {
                    return Err(invalid(
                        "csv_override_target_invalid",
                        &format!(
                            "cieľ opravy `payee_id` ({pid}) v knihe neexistuje alebo je v koši"
                        ),
                    ));
                }
            }
            if let Some(cid) = o.category_id.as_deref() {
                if !finance::payee_rules::category_live(conn, book_id, cid).map_err(|e| {
                    tracing::warn!(reason = %e.reason, "csv import: override look-up category zlyhal");
                    invalid(
                        "csv_category_lookup_failed",
                        "hľadanie kategórie v knihe zlyhalo",
                    )
                })? {
                    return Err(invalid(
                        "csv_override_target_invalid",
                        &format!(
                            "cieľ opravy `category_id` ({cid}) v knihe neexistuje alebo je v koši"
                        ),
                    ));
                }
            }
            payee_id = o.payee_id.clone().or(payee_id);
            category_id = o.category_id.clone().or(category_id);
        }
        // Pravidlá záchráňajú, čo sa v knihe nerazhodí: príjemca aj
        // kategória. Ak sa riadok PLNO vyhodnotí (platný príjemca aj
        // kategória), pravidlo sa nevolá — výslovné dáta riadku vyhrávajú.
        let mut rule_used: Option<String> = None;
        if payee_id.is_none() || category_id.is_none() {
            if let Some(m) = finance::payee_rules::match_rule_for_descriptions(
                conn,
                book_id,
                &[&row.payee, &row.notes],
            )
            .map_err(|e| {
                tracing::warn!(reason = %e.reason, "csv import: hľadanie pravidiel zlyhalo");
                invalid("csv_rule_lookup_failed", "hľadanie pravidiel v knihe zlyhalo")
            })? {
                let mut used = false;
                if payee_id.is_none() {
                    if let Some(pid) = m.payee_id {
                        payee_id = Some(pid);
                        used = true;
                    }
                }
                if category_id.is_none() {
                    if let Some(cid) = m.category_id {
                        category_id = Some(cid);
                        used = true;
                    }
                }
                if used {
                    rule_used = Some(m.rule_id);
                }
            }
        }
        if payee_id.is_none() && !row.payee.is_empty() {
            return Err(payee_not_found(row, &invalid));
        }
        if category_id.is_none() {
            if let Some(seg) = cat_lk.failed_segment {
                return Err(category_not_found(&seg, row, &invalid));
            }
        }
        ops.push(OpSpec {
            op_type: "txn_create",
            data: json!({
                "tx_id": mmex_import::derived_uuid(
                    book_id,
                    "fin_tx_csv",
                    row_source_id(&req.account_id, row)
                ),
                "account_id": req.account_id,
                "date": format!("{:04}-{:02}-{:02}", row.year, row.month, row.day),
                // D-35/D-75: suma ide na drôt ako **reťazec** s presne
                // mierkou účtu; i64 minor units vznikli v `parse_amount_i64`.
                "amount": mmex_import::decimal_from_minor(row.amount_i64, u32::from(scale)),
                "category_id": category_id.map(Value::from).unwrap_or(Value::Null),
                "payee_id": payee_id.map(Value::from).unwrap_or(Value::Null),
                "note": row.notes,
            }),
        });
        if let Some(rid) = rule_used {
            rule_uses.push((ops.len() - 1, rid));
        }
        // **WI 569 rez 3 (AC #7135):** učenie z opravy — `remember`
        // (default true) udelí `learned` pravidlo z cieľov opravy.
        // Operácie putujú v pláne (`rule_create`, prípadne `rule_delete`
        // + `rule_create` pri náhrade cieľa) — nie priamy INSERT: operácie
        // v logu prežijú rebuild projekcie a dorazia do ostatných uzlov
        // (poznámka (1) #7189 — „aby sa uzly nerozišli"), undo dávky ich
        // kompenzuje (`UNDO_TARGET_TYPES` v `mmex_import`).
        if let Some(o) = ov {
            if o.remember.unwrap_or(true)
                && (o.payee_id.is_some() || o.category_id.is_some())
            {
                if let Some(pattern_key) =
                    finance::payee_rules::extract_learn_pattern(&row.payee, &row.notes)
                {
                    if !planned_learn.contains(&pattern_key) {
                        let plan = finance::payee_rules::plan_correction(
                            conn,
                            book_id,
                            &row.payee,
                            &row.notes,
                            o.payee_id.as_deref(),
                            o.category_id.as_deref(),
                        )
                        .map_err(|e| {
                            tracing::warn!(reason = %e.reason, "csv import: planovanie učenia zlyhalo");
                            invalid("csv_rule_lookup_failed", "hľadanie pravidiel v knihe zlyhalo")
                        })?;
                        if let Some(plan) = plan {
                            if let Some(old) = plan.trash_old {
                                // Náhrada: staré learned pravidlo (rovnaký
                                // vzor, iný cieľ) do koša — undo má obe
                                // inverzie čisté (kôš → enabled = 1).
                                ops.push(OpSpec {
                                    op_type: "rule_delete",
                                    data: json!({ "rule_id": old }),
                                });
                            }
                            ops.push(OpSpec {
                                op_type: "rule_create",
                                data: json!({
                                    "rule_id": finance::uuid_v4(),
                                    "pattern": plan.pattern,
                                    "payee_id": plan.payee_id.map(Value::from).unwrap_or(Value::Null),
                                    "category_id": plan.category_id.map(Value::from).unwrap_or(Value::Null),
                                    "priority": 0,
                                    "enabled": true,
                                    "source": "learned",
                                }),
                            });
                            planned_learn.insert(pattern_key);
                            rules_learned += 1;
                        }
                    }
                }
            }
        }
    }
    Ok((ops, rule_uses, duplicates, n_numbers, n_tags, rules_learned))
}

/// **ZÁPIS:** CSV → plán → [`mmex_import::apply_plan`] — tá istá atomická
/// write-cesta ako `.mmb`.
pub fn commit_csv(
    store: &SharedStore,
    limits: &ModuleLimits,
    author: &[u8; 32],
    book_id: &str,
    req: &CsvCommitRequest,
) -> Result<Value, ApiError> {
    // (1) Miera meny cieľového účtu — jediný zdroj mierky (D-75/D-135).
    // (2) `preview_csv` — celý stroj náhľadu. Per-riadkové chyby sa zberajú;
    //     ak je čo i len jedna, commit končí skôr, než sa otvorí transakcia.
    // (3) Plán + rezervácia odkazov (kategória, príjemca).
    // (3.5) **MYHSN-102-dup (karta 570):** informačný report prekrývajúceho
    //     sa obdobia — tou istou funkciou ako náhľad (D-37), počíta sa
    //     **pred** zápisom, takže opisuje stav knihy, s ktorým sa batch
    //     kríži (nie stav po importe).
    let (scale, preview, ops, rule_uses, duplicates, n_numbers, n_tags, rules_learned, overlap) = {
        let guard = crate::api::lock(store);
        let conn = guard.read_conn();
        let (_, scale, _, trashed) = finance::accounts::account_row(conn, book_id, &req.account_id)
            .map_err(|e| {
                // D-127: `e.reason` je rusqlite text, ktorý môže niesť vnútorné
                // meno schémy (`fin_account`). Interný dôvod ide do logu, klient
                // dostane doménovú vetu — rovnako ako QIF vetva (D-37).
                tracing::warn!(reason = %e.reason, "csv import: čítanie cieľového účtu zlyhalo");
                ApiError::coded(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "cieľový účet sa nepodarilo prečítať",
                    "import_account_unreadable",
                )
            })?
            .ok_or_else(|| account_not_found(&req.account_id))?;
        if trashed.is_some() {
            return Err(account_not_found(&req.account_id));
        }
        let mut settings = req.settings.clone();
        settings.currency_scale = scale as usize;
        let mapping = (!req.mapping.is_empty()).then_some(req.mapping.as_slice());
        let preview = finance_csv::preview_csv(&req.file, &settings, mapping)
            .map_err(preview_error)?;
        if let Some(first) = preview.errors.first() {
            let mut detail = format!(
                "riadok {}: {}: {}",
                first.row_no,
                first.code,
                clip(once_code(first.code, &first.detail), 300)
            );
            if preview.errors.len() > 1 {
                detail.push_str(&format!(
                    " (chybných riadkov je {} — nezapíše sa nič)",
                    preview.errors.len()
                ));
            }
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                detail,
                "import_csv_row_invalid",
            ));
        }
        let (ops, rule_uses, duplicates, n_numbers, n_tags, rules_learned) =
            build_plan(conn, book_id, req, &preview, scale)?;
        // **MYHSN-102-dup (karta 570):** jeden SELECT existujúcich
        // transakcií v rozsahu batchu, stret v pamäti (žiadne per-riadkové
        // dopyty). Počíta sa pred `apply_plan`, takže report hovorí o tom,
        // čo v knihe už bolo — nie o tom, čo batch práve zapísal.
        let overlap =
            finance_csv_overlap::compute_period_overlap(conn, book_id, &preview.rows, scale as usize)?;
        (
            scale,
            preview,
            ops,
            rule_uses,
            duplicates,
            n_numbers,
            n_tags,
            rules_learned,
            overlap,
        )
    };

    if ops.is_empty() {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            format!(
                "súbor neobsahuje ani jeden zapisovateľný riadok ({} riadkov, {} duplikátov)",
                preview.total_rows, duplicates
            ),
            "import_csv_no_rows",
        ));
    }

    // (4) ZÁPIS — append → parse_op → gate_op → apply_op v jednej
    //     transakcii, idempotencia cez `fin_applied_op` (WI 250/345).
    //     `rule_uses` (WI 569 rez 2) putuje s plánom — write-cesta po
    //     idempotentnom preskoku inkrementuje `use_count` pravidiel.
    let batch = finance::uuid_v4();
    let fingerprint = blake3::hash(&req.file).to_hex().to_string();
    let (applied, skipped) = mmex_import::apply_plan(
        store,
        limits,
        author,
        book_id,
        &batch,
        &ops,
        &fingerprint,
        None,
        &rule_uses,
    )
    .map_err(import_error)?;

    // (5) Odpoveď: tvar `.mmb` commitu (rovnaké kľúče, rovnaký význam)
    //     plus aditívne polia CSV.
    let mut per_table = Map::new();
    // **WI 569 rez 3:** počet operácií na tabuľku — bez opráv je to vždy
    // `txn_create` (= pôvodná hodnota `ops.len()`); s učením z opráv
    // pribudá `fin_rule` (learned pravidlá dávky). `applied`/`ops_total`
    // ostávajú počet operácií (rovnaká význam ako .mmb commit — D-37).
    let n_txn = ops.iter().filter(|o| o.op_type == "txn_create").count();
    per_table.insert("fin_transaction".to_string(), json!(n_txn));
    let n_rule = ops
        .iter()
        .filter(|o| o.op_type == "rule_create" || o.op_type == "rule_delete")
        .count();
    if n_rule > 0 {
        per_table.insert("fin_rule".to_string(), json!(n_rule));
    }
    let mut not_imported = Map::new();
    if n_numbers > 0 {
        not_imported.insert("transaction_number".to_string(), json!(n_numbers));
    }
    if n_tags > 0 {
        not_imported.insert("tags".to_string(), json!(n_tags));
    }
    Ok(json!({
        "book_id": book_id,
        "batch": batch,
        "detected_format": "csv",
        // **WI 355 (aditívne):** ktorý bankový preset sa použil
        // (`null` = existujúca cesta ručného mapovania).
        "detected_bank": detected_bank_json(req.preset),
        "size_bytes": req.file.len(),
        "limit_bytes": MAX_IMPORT_BYTES,
        "file_fingerprint": fingerprint,
        "applied": applied,
        "skipped_already_applied": skipped,
        "ops_total": ops.len(),
        "per_table": per_table,
        "not_imported": not_imported,
        "account_id": req.account_id,
        "currency_scale": scale,
        "rows_total": preview.total_rows,
        "duplicate_rows_skipped": duplicates,
        // **MYHSN-102-dup (karta 570, aditívne):** informačný report
        // prekrývajúceho sa obdobia — rovnaký tvar ako v náhľade; operator
        // vidí po importe, že batch prekrýval existujúce transakcie.
        "period_overlap": overlap.to_json(),
        // **WI 569 rez 3 (aditívne):** koľko `learned` pravidiel vzniklo
        // učením z opráv tohto commitu (0 bez `row_overrides` — spätná
        // kompatibilita); FE wizard po importe vie, čo sa naučilo.
        "rules_learned": rules_learned,
    }))
}

/// Účet nenájdený alebo v koši — tá istá abeceda ako brána `txn_create`
/// (`account_not_found`), nie nový slovník pre import. **WI 346:** zdieľaná
/// aj QIF vetvou — cieľový účet menuje obálka v oboch formátoch.
pub(crate) fn account_not_found(account_id: &str) -> ApiError {
    ApiError::coded(
        StatusCode::NOT_FOUND,
        format!("cieľový účet `{account_id}` v knihe neexistuje alebo je v koši"),
        "account_not_found",
    )
}
