//! **WI 251 (F19, D-64):** `POST /m/finance/books/{b}/import/preview` —
//! upload súboru, **rozpoznanie formátu**, štruktúrovaný **náhľad** a
//! **NIČ sa nezapisuje**.
//!
//! # Prečo lokálna vetva, nie proxy
//!
//! Karta žiada rozhodnúť sa podľa kódu. `finance::router()` stavia všetky
//! routy modulu **lokálne** (handler v binárke uzla); `calls/manager.rs`
//! neobsahuje jediný reťazec `finance` — žiadna proxy vetva pre
//! `/m/finance/*` teda neexistuje a nebolo čo napájať. Rozhodnutie:
//! **lokálny handler**, payload ide telom requestu (raw bajty, nie hex/JSON
//! obálka — import je upload súboru, nie zápis operácie).
//!
//! # Nič sa nezapisuje
//!
//! Handler **nepoužíva** `Store` na zápis (žiadny `fin.op`, žiadny INSERT,
//! žiadna projekčná tabuľka). Jediný zápis na disku je dočasný súbor
//! uploadu v dočasnom adresári procesa, ktorý sa maže pri opustení
//! handlerova ( [`MmbTempFile::drop`] ) — dôvod: `.mmb` sa otvára cez
//! [`open_mmb_readonly`], jedinou overenou cestou k SQLite (magic →
//! READ_ONLY → `PRAGMA integrity_check` → verijná stena, doc 1019 §1–§2).
//! Vlastná bytes-verzia tej istej kontroly by bola druhá kópia, ktorú
//! nikto nestrážil. Kniha ani úložn sa **nezmenia** — strážia to testy
//! `wi251_*` (porovnanie DB pred/po a absencia nového záznamu v logu).
//!
//! # Limity (dve rôzne stráže, dva rôzne kódy)
//!
//! Globálny strop `api::GLOBAL_BODY_LIMIT_BYTES` (2 MiB) sa **nezvyšuje**.
//! Route dostáva vlastný strop `IMPORT_TRANSPORT_LIMIT_BYTES` cez
//! `crate::api::route_body_limit` (NIE surové `DefaultBodyLimit::max` —
//! táto vrstva prepíše aj `BodyLimitReport`, takže 413 z vrstvy ide do
//! našej obálky s `limit_bytes` = stropom TÉTO routy, vzor WI 95 pre
//! `…/books/restore`). Telo sa číta s týmto stropom, teda **dôvera na
//! `Content-Length` nie je potrebná**: axum kráti telo počas čítania.
//!
//! 1. `MAX_IMPORT_BYTES` je strop **routy**; stráž v handleri ho kontroluje
//!    na prečítaných bajtoch a odpovedá **`import_file_too_large`** +
//!    `limit_bytes`. Medzera medzi ním a transportným stropom
//!    (`IMPORT_BODY_RESERVE_BYTES`) je práve to, aby sa k stráži routy
//!    dalo vôbec dostať — inak by telo odmietla vrstva skôr, než handler
//!    zistí, o akú routu ide.
//!    **Väzbnosť pre .mmb na tejto rute (M1 N1, #3076):** `.mmb` súbory
//!    tu otvára `open_mmb_readonly(&tmp, MAX_IMPORT_BYTES)` — teda **32 MiB
//!    strop routy je záväzný**, nie `[mmex] max_file_bytes` (64 MiB,
//!    default `config.rs`), ktorý platí pre ostatné .mmb vstupy uzla
//!    (cesta WI 223). Prísnejší limit vyhráva zámerné: upload cez HTTP
//!    platí za prenos aj za parsovanie naraz.
//! 2. Nad transportným stropom rozhoduje limitná vrstva a kód je
//!    `payload_too_large` (WI 95). To nie je tá istá chyba ako (1):
//!    (1) hovorí „telo prepustila vrstva, odmietla ho route“,
//!    (2) hovorí „telo odmietla vrstva“.
//!
//! # Formáty a kódy
//!
//! Detekcia je **z obsahu**, nie z názvu súboru (upload cez HTTP nemá
//! dôveryhodnú príponu): magic `SQLite format 3\0` → `mmb`, inak textový
//! obsah → `ofx` / `qif` / `xml` / `csv`, inak `unknown`.
//!
//! Menovité kódy (D-64): `import_empty_body`, `import_file_too_large`,
//! `import_format_unknown`, `import_file_unreadable`,
//! `import_version_unsupported`, `import_parse_failed`. Práva a existencia
//! knihy používajú **existujúcu slovnú zásobu modulu** (`not_manager`,
//! `book_not_found`) — ten istý pattern ako zvyšok `/m/finance/*`; nie je
//! to import-specific kód, lebo jedna pravda nesmie mať dva názvy.
//!
//! # WI 256 (F19e-preview): štruktúrovaný obsah `.mmb` náhľadu
//!
//! Pre formát `mmb` pridáva [`super::finance_mmex_map::preview_mmb`] do
//! JSON náhľadu dve **aditívne** polia — `splits_preview` (obsah riadkov
//! rozdelenia zdroja s platnou hlavičkou transakcie, sumy v i64 minor
//! units, kôš so značkou `in_trash`) a `transfers_preview` (páry prenosu
//! prepojené linkom zdroja, sumy oboch nôh v i64 minor units, mierka
//! menovito — nikdy tiché `2`). Zmluva routy sa tým **nezmení**: stále
//! platí „nič sa nezapisuje“ (žiadny `fin.op`, INSERT, projekcia,
//! migrácia) a existujúce polia náhľadu (počty, guardy, varovania)
//! ostávajú bez zmeny — test `wi251_nahlad_nezapise_log_ni_projekciu`
//! musí zostať zelený. (Názvy cudzích tabuliek sa tu zámerne
//! nevypisujú — clean-room stráž D-104/D-143 grepuje repo mimo ciest
//! s `mmex` v názve.)
//!
//! # WI 391 (F19, D-37): náhľad prijíma obálku s nastavením a mapovaním
//!
//! Ak je telo **JSON objekt s kľúčom `file`** (hex bajtov), je to obálka s
//! **plochými** kľúčmi nastavenia (`delimiter`, `decimal_sep`, `date_format`,
//! `header_rows`, `invert_sign`) a `mapping`. Nastavenie aj mapovanie číta
//! **tou istou funkciou ako commit** (`parse_settings`, `parse_mapping`) —
//! žiadny druhý parser (D-37). `account_id` je v náhľadovej obálke zakázaný
//! (náhľad nemá cieľový účet), `currency_scale` ostáva zakázaný (D-75):
//! náhľad počíta pri default mierke a **hlási ju menovito** v
//! `preview.currency_scale`. Telo, ktoré obálka nie je, sa správa **bajt od
//! bajtu ako doteraz** (raw bajty, WI 251); rozhodnutie o obálke predchádza
//! `detect_format`, lebo kompaktový JSON by detekcia z obsahu neoznámila.
//! Odpoveď je aditívne bohatšia o `columns`, `header_rows`, `delimiter`,
//! `currency_scale` a reťazcové `*_minor` súčty (D-35/D-68).
//!
//! # WI 355 (F19i, aditívne): bankové presety v obálke
//!
//! Rovnaká obálka ako commit prijíma kľúč `preset` (id banky); bez neho sa
//! banka rozpozná z hlavičky podľa
//! [`finance_csv_presets`](super::finance_csv_presets).
//! Preset len **preplní** existujúce vstupy stroja (`CsvSettings` +
//! `ColumnMap`) — žiadny druhý parser (D-37); explicitné klientske
//! nastavenia aj mapovanie vyhrávajú. Odpoveď **formátu `csv`** je aditívne
//! bohatšia o `detected_bank` (`{id, bank}` alebo `null` = ručná cesta);
//! odpovede mmb/qif/ofx/xml ostávajú bajtovo identické (stráž `wi308_*`).
//! Raw bajtová vetva (WI 251) sa nemení — presety má na starosť obálka.
//!
//! # MYHSN-102-dup (karta 570, aditívne): `period_overlap` v náhľade CSV
//!
//! Odpoveď **formátu `csv`** (obálka aj raw bajty) nesie aditívne pole
//! `period_overlap` — informačný report, koľko existujúcich transakcií
//! knihy leží v rozsahu dátumov batchu a ktoré riadky batchu sa s nimi
//! **krížia pri driftujúcom texte** (iné memo/príjemca → iný
//! `duplicate_key`). Počíta ho [`super::finance_csv_overlap`] tou istou
//! funkciou ako CSV commit (D-37); je to READ-ONLY čítanie, „nič sa
//! nezapisuje" platí bez zmeny. Detail pravidiel a prečo je report
//! informačný (nie chyba, nie auto-skip) je v hlavičke onoho modulu.

use std::path::PathBuf;

use axum::body::Bytes;
use axum::extract::{Extension, Path as AxPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use myhsn_core::record::from_hex;
use serde_json::{json, Value};

use crate::api::ApiError;

use super::finance;
use super::finance_csv::{preview_csv, ColumnMap, CsvSettings};
use super::finance_csv_import::{
    // **WI 569 rez 3:** `resolve_category_soft`/`resolve_payee_soft` —
    // dry-run resolution pre `rule_matches` náhľadu, tie isté funkcie ako
    // `build_plan` commitu (D-37).
    detected_bank_json, envelope_invalid, parse_mapping, parse_settings, preview_error,
    resolve_category_soft, resolve_payee_soft, resolve_preset, string_field, ENVELOPE_FILE_KEY,
};
use super::finance_csv_overlap;
use super::finance_csv_presets::BankPreset;
use super::finance_mmex::{open_mmb_readonly, MmbReaderError};
use super::finance_mmex_map::preview_mmb;
use super::finance_ofx::{preview_ofx, OfxSettings};
use super::finance_qif::{preview_qif, QifSettings};
use super::finance_xml::{preview_xml, XmlSettings};
use super::ModuleRouterState;

/// **Strop routy (karta WI 251: „mmb bežne prekračuje 2 MiB“).** 32 MiB je
/// zámerný strop *routy*, nie globálny strop uzla: globálka
/// (`api::GLOBAL_BODY_LIMIT_BYTES`) ostáva 2 MiB a stráž
/// `wi95_*`/`finance_hex_body_limit` to chytá, keby niekto siahol po
/// globálnom zvýšení.
pub const MAX_IMPORT_BYTES: usize = 32 * 1024 * 1024;

/// Rezerva **nad** stropom routy, ktorú ešte prepustí limitná vrstva.
/// Bez nej by telo väčšie než `MAX_IMPORT_BYTES` odmietla vrstva skôr, než
/// by handler stihol odpovedať vlastným menovitým kódom
/// (`import_file_too_large`) — rovnaký dôvod, pre ktorý má `finance_backup`
/// `HEX_BODY_RESERVE_BYTES` nad `MAX_ARCHIVE_BYTES`.
pub const IMPORT_BODY_RESERVE_BYTES: usize = 1024 * 1024;

/// Transportný strop tela pre túto routu (`route_body_limit` ho nastavuje
/// a zároveň ním kráti čítanie tela).
pub const IMPORT_TRANSPORT_LIMIT_BYTES: usize = MAX_IMPORT_BYTES + IMPORT_BODY_RESERVE_BYTES;

/// Magic hlavička plain SQLite 3 — presne 16 bajtov (doc 1019 §1).
const SQLITE_MAGIC: &[u8] = b"SQLite format 3\0";

/// Routa modulu. Vrstva `route_body_limit` platí len pre tento
/// `MethodRouter`, takže zvyšok `/m/finance/*` ostáva na globálnom stope.
pub fn router() -> Router<ModuleRouterState> {
    Router::new().route(
        "/m/finance/books/{b}/import/preview",
        post(preview_import).layer(axum::middleware::from_fn_with_state(
            IMPORT_TRANSPORT_LIMIT_BYTES,
            crate::api::route_body_limit,
        )),
    )
}

/// Rozpoznaný formát uploadu. `Unknown` je hodnota, nie výnimka — karta
/// žiada `detected=unknown` v menovite chybe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportFormat {
    /// Plain SQLite 3 (`.mmb`/`.bak`) — MMEX databáza.
    Mmb,
    /// **WI 547:** šifrovaný MMEX `.emb` — binárny obsah bez plain-SQLite
    /// magic s veľkosťou násobkom 512 B (stránková granularita SQLite;
    /// skutočné `.emb` sú bajtovo stránkovo zarovnané). Import šifrovaných
    /// MMEX databáz nie je podporovaný (owner #6667/#6668; WI 356: schéma
    /// nie je verejne špecifikovaná, dešifrovať ju teda ani nejde) — odmietne
    /// sa menovito kódom `emb_unsupported`; FE návod zobrazí na karte 548.
    EncryptedMmb,
    /// OFX 1.x SGML alebo OFX 2.x XML.
    Ofx,
    /// QIF (`!Type:` na prvom riadku).
    Qif,
    /// XML Spreadsheet 2003 (export MMEX).
    Xml,
    /// Delimited text — jediná forma bez magic, rozpoznáva sa tvarom.
    Csv,
    /// Nerozpoznané.
    Unknown,
}

impl ImportFormat {
    /// Kánonský názov pre `detected_format` v JSON.
    pub fn label(self) -> &'static str {
        match self {
            Self::Mmb => "mmb",
            Self::EncryptedMmb => "encrypted-mmex",
            Self::Ofx => "ofx",
            Self::Qif => "qif",
            Self::Xml => "xml",
            Self::Csv => "csv",
            Self::Unknown => "unknown",
        }
    }
}

/// **Detekcia z obsahu** (prípona uploadu nie je dôveryhodná). Poradie nie
/// je ľubovoľné: SQLite magic skôr, než sa text vôbec dekóduje; OFX pred
/// XML, lebo OFX 1.x je SGML, ktorý XML parser odmietne; QIF pred CSV,
/// lebo `!Type:` je text ako každý iný; CSV je posledská hypotéza, nie
/// predvolený výber — neštruktúrovaný text zostáva `unknown`.
pub fn detect_format(bytes: &[u8]) -> ImportFormat {
    if bytes.starts_with(SQLITE_MAGIC) {
        return ImportFormat::Mmb;
    }
    let body = bytes.strip_prefix("\u{feff}".as_bytes()).unwrap_or(bytes);
    // Necudzí (binárny) obsah bez SQLite magic: **WI 547** binárny content
    // stránkovo zarovnaný (násobok 512 B, aspoň jedna strana) je šifrovaný
    // MMEX `.emb` — menovitá chyba `emb_unsupported` v handleroch (skutočné
    // `.emb` sú bajtovo stránkovo zarovnané; WI 356). Iný binárny content
    // zostáva `unknown` — netvrdíme, že to je poškodený CSV.
    let Ok(text) = std::str::from_utf8(body) else {
        if bytes.len() >= 512 && bytes.len() % 512 == 0 {
            return ImportFormat::EncryptedMmb;
        }
        return ImportFormat::Unknown;
    };
    let head = text.trim_start_matches(['\u{feff}', ' ', '\t', '\r', '\n']);
    if head.is_empty() {
        return ImportFormat::Unknown;
    }
    // OFX 1.x: buď textová hlavička `OFX:`, alebo blok `OFXHEADER:100`
    // (SGML súbory ho majú ako prvý riadok — `OFX:` by ich nerozpoznalo).
    if head.starts_with("OFX:") || head.starts_with("OFXHEADER:") {
        return ImportFormat::Ofx;
    }
    if let Some(first) = first_line(head) {
        if first.starts_with("!Type:") {
            return ImportFormat::Qif;
        }
    }
    if head.starts_with('<') {
        let window = head_window(head, 4096);
        if window.contains("<OFX") {
            return ImportFormat::Ofx;
        }
        if window.contains("schemas-microsoft-com:office:spreadsheet")
            || window.contains("<Workbook")
        {
            return ImportFormat::Xml;
        }
        return ImportFormat::Unknown;
    }
    if let Some(first) = first_line(head) {
        let delimited = first
            .bytes()
            .any(|b| matches!(b, b',' | b';' | b'\t' | b'|'));
        if delimited && head.contains('\n') {
            return ImportFormat::Csv;
        }
    }
    ImportFormat::Unknown
}

/// Prvý neprázdny riadok (orezaný).
fn first_line(text: &str) -> Option<&str> {
    text.lines().map(str::trim).find(|line| !line.is_empty())
}

/// Začiatok textu o najviac `max` bajtoch, orezaný po **hranici znaku** —
/// okno na detekciu sa nesmie zaříznuť do prostriedku UTF-8.
fn head_window(text: &str, max: usize) -> &str {
    let mut end = max.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Skrátenie cudzej správy (SQLite/integrity report) na rozumnú dĺžku.
/// Strháva sa na konci a **strhnutie je povedané** — odpoveď netvrdí, že
/// videla celý report.
///
/// `pub(crate)` (WI 345): CSV commit oznamuje rovnaké cudzie správy a
/// potrebuje tú istú skratku; druhá implementácia by sa raz rozšla
/// (D-37). Mení sa len viditeľnosť.
pub(crate) fn clip(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}… (strhnuté)", &text[..end])
}

/// Dočasný súbor uploadu. Maže sa pri opustení handlerova **v každej
/// vetve** (vrátane skorého returnu s chybou), takže upload nezanecháva
/// stopu na disku. Prípona `.mmb` je zámerná: `open_mmb_readonly` odmieta
/// `.emb` (šifrovaný súbor, doc 1019 §1) podľa prípony a inak príponu
/// nijak nevysvetľuje — content rozhoduje.
struct MmbTempFile {
    path: PathBuf,
}

impl MmbTempFile {
    fn new(name: &str, bytes: &[u8]) -> Result<Self, ApiError> {
        let path = std::env::temp_dir().join(format!("myhsn-wi251-{name}.mmb"));
        std::fs::write(&path, bytes).map_err(|e| {
            ApiError::coded(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!(
                    "upload sa nepodarilo dočasne uložiť: {}",
                    clip(&e.to_string(), 200)
                ),
                "import_file_unreadable",
            )
        })?;
        Ok(Self { path })
    }
}

impl Drop for MmbTempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

// ---------------------------------------------------------------------------
// **WI 391:** náhľadová obálka — jeden parser s commitom (D-37)
// ---------------------------------------------------------------------------

/// Kľúče náhľadovej obálky: **rovnaká gramatika ako commit** (WI 345), len
/// bez `account_id` — náhľad nemá cieľový účet. Neznámy kľúč je menovitá
/// chyba (WI 162), `currency_scale` je zakázaný (D-75). **WI 355 (aditívne):**
/// `preset` — rovnaký kľúč ako v commit obálke (jedna gramatika, D-37).
const PREVIEW_ENVELOPE_KEYS: [&str; 8] = [
    ENVELOPE_FILE_KEY,
    "mapping",
    "delimiter",
    "decimal_sep",
    "date_format",
    "header_rows",
    "invert_sign",
    "preset",
];

/// Dekódovaná náhľadová obálka. `settings` a `mapping` vznikli **tou istou
/// funkciou** ako pri commite (D-37: žiadny druhý parser).
struct PreviewEnvelope {
    file: Vec<u8>,
    settings: CsvSettings,
    mapping: Vec<ColumnMap>,
    /// **WI 355 (aditívne):** bankový preset obálky (`None` = ručná cesta);
    /// aditívne pole `detected_bank` odpovede.
    preset: Option<&'static BankPreset>,
}

/// Rozpoznanie náhľadovej obálky **z tela**.
///
/// `Ok(None)` je kľúčové pre spätnú kompatibilitu (rovnaká doktrína ako
/// `parse_envelope` commitu): telo, ktoré nie je JSON objekt s kľúčom
/// `file`, sa správa **bajt od bajtu ako doteraz** — raw bajty (WI 251).
/// `Ok(Some)` znamená, že klient chce obálku; od tohto miesta sú všetky
/// defekty menovité chyby, nikdy tichý fallback. Chybová abeceda je **tá
/// istá ako pri commite** (`envelope_invalid`): jeden parser číta jednu
/// gramatiku a jedna pravda nesmie mať dva názvy (D-37).
fn parse_preview_envelope(body: &[u8]) -> Result<Option<PreviewEnvelope>, ApiError> {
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
        if PREVIEW_ENVELOPE_KEYS.contains(&key.as_str()) {
            continue;
        }
        if key == "account_id" {
            return Err(envelope_invalid(format!(
                "kľúč `{key}` náhľadová obálka nepripúšťa — náhľad nemá cieľový účet (dovolené: {})",
                PREVIEW_ENVELOPE_KEYS.join(", ")
            )));
        }
        if key == "currency_scale" {
            // D-75: mierku diktuje cieľový účet, nie klient; náhľad účet
            // nemá → počíta pri default a mierku hlási v `preview.currency_scale`.
            return Err(envelope_invalid(
                "kľúč `currency_scale` obálka nepripúšťa — mierku meny diktuje cieľový účet, nie klient (D-75); náhľad počíta pri default mierke a hlási ju v odpovedi",
            ));
        }
        return Err(envelope_invalid(format!(
            "neznámy kľúč obálky `{key}` (dovolené: {})",
            PREVIEW_ENVELOPE_KEYS.join(", ")
        )));
    }

    let file_hex = string_field(object, ENVELOPE_FILE_KEY)?;
    let file = from_hex(file_hex.trim()).ok_or_else(|| {
        envelope_invalid(format!(
            "`{ENVELOPE_FILE_KEY}` nie je platný hex (očakáva sa hex-reťazec bajtov súboru)"
        ))
    })?;
    if file.is_empty() {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "súbor v obálke je prázdny",
            "import_empty_body",
        ));
    }
    // **WI 391 (stráž, ktorú karta nediktovala):** obálka nesie **CSV**.
    // Bez nej by klient, ktorý do `file` vloží OFX či QIF, dostal chybu
    // `csv_*` o súbore, o ktorom uzol vie, že CSV nie je — a to je presne
    // ten druh klamnej vety, ktorú WI 316 zakazuje. `Unknown` povolený je:
    // CSV bez oddeľovača v prvej riadke detekcia nepozná a o tom povie
    // menovite až `preview_csv`.
    let inner = detect_format(&file);
    if !matches!(inner, ImportFormat::Csv | ImportFormat::Unknown) {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            format!(
                "obálka nesie súbor formátu `{}` — náhľadová obálka patrí CSV, iné formáty posielaj raw bajtmi tela",
                inner.label()
            ),
            "import_preview_envelope_format",
        ));
    }
    let mut mapping = parse_mapping(object.get("mapping"))?;
    let mut settings = parse_settings(object)?;
    // **WI 355:** preset z kľúča `preset` alebo z rozoznania hlavičky — to
    // isté miesto ako commit (D-37).
    let preset = resolve_preset(object, &file, &mut settings, &mut mapping)?;
    Ok(Some(PreviewEnvelope {
        file,
        settings,
        mapping,
        preset,
    }))
}

/// `POST /m/finance/books/{b}/import/preview` — raw bajty súboru telom.
///
/// Poradie krokov nie je kozmetika: **práva skôr než práca s telom**
/// (rovnaké poradie ako `media::upload_media` — auth → veľkosť → práca),
/// aby neoprávnený volajúci nespúšťal parsovanie cudzieho súboru.
async fn preview_import(
    State(st): State<ModuleRouterState>,
    Extension(rt): Extension<crate::plugins::PluginRuntime>,
    headers: HeaderMap,
    AxPath(book_id): AxPath<String>,
    body: Bytes,
) -> Result<Response, ApiError> {
    // (1) Kniha + rola. Nečlen / neznáma kniha → 404 `book_not_found`;
    //     rola bez práva spravovať → 403 `not_manager` (matica §4, akcia
    //     `import_preview` = Vlastník + Správca, rovnako ako `backup`).
    let account = {
        let store = crate::api::lock(&st.store);
        let who = finance::caller(&store, &headers)?;
        finance::require_manager(&store, &book_id, &who.account, "import_preview")?;
        who.account
    };

    // (2) Veľkosť: vlastná stráž routy s menom kódu. Telo už prišlo
    //     ostromované vrstvou (`IMPORT_TRANSPORT_LIMIT_BYTES`), takže
    //     toto je presne to pásmo, kde rozhoduje route.
    if body.is_empty() {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "telo uploadu je prázdne",
            "import_empty_body",
        ));
    }
    if body.len() > MAX_IMPORT_BYTES {
        return Err(ApiError::too_large_with_code(
            format!(
                "upload {} B prekráča limit routy {MAX_IMPORT_BYTES} B",
                body.len()
            ),
            "import_file_too_large",
            MAX_IMPORT_BYTES as u64,
        ));
    }

    // (2.5) **WI 555 (F21-B, aditívne — D-69):** obálka s `converted_ref`
    //     (namiesto `file`) — súbor už prešiel doplnkom a uzol ho overil
    //     existujúcou cestou (`detect_format` + `open_mmb_readonly`, vid'
    //     `finance_plugin_convert::validate_plugin_output`). Náhľad je nad
    //     ref súborom tou istou `mmb_preview` cestou; ref spotrebovaný
    //     (TTL 10 min, viazaný na knihu aj volajúceho — cudzí/cudzia kniha
    //     dostanú `converted_ref_expired`). Telo, ktoré túto obálku nie
    //     je, ide ďalej **bajt od bajtu ako doteraz**.
    if let Some(ref_id) =
        super::finance_plugin_convert::parse_converted_ref_envelope(&body)?
    {
        // preview len NAHLIADNA (ref nemaže) — jednorazovosť stráže až
        // commit; FE môže náhľad opakovať (doc 1267 §6).
        let bytes = rt.peek_converted_ref(&ref_id, &book_id, &account)?;
        let batch = finance::uuid_v4();
        let preview = mmb_preview(&batch, &bytes)?;
        return Ok(Json(json!({
            "book_id": book_id,
            "batch": batch,
            "detected_format": ImportFormat::Mmb.label(),
            "size_bytes": bytes.len(),
            "limit_bytes": MAX_IMPORT_BYTES,
            "preview": preview,
        }))
        .into_response());
    }

    // (3) **WI 391:** rozhodnutie, či je telo obálka, je **pred**
    //     `detect_format` — kompaktový JSON bez nového riadka by detekcia
    //     z obsahu vyhodnotila ako `unknown`. Telo, ktoré obálka nie je,
    //     kráči detekciou aj spracovaním **bajt od bajtu ako doteraz**
    //     (pinujú `wi391_raw_*` a existujúce `wi251_*`/`wi222_*`).
    let envelope = parse_preview_envelope(&body)?;
    let format = if envelope.is_some() {
        ImportFormat::Csv
    } else {
        detect_format(&body)
    };

    // (4) Náhľad podľa formátu. `Unknown` je
    //     hodnota matchu, nie skorý return — vyčerpateľnosť potom drží
    //     kompilátor a žiadna vetva sa nedostane k parseru. `batch` je
    //     identifikátor, ktorý by neskorší zápisový rez niesol; náhľad ho
    //     len vyrába a vracia — nikam sa neukladá.
    let batch = finance::uuid_v4();
    // **MYHSN-102-dup (karta 570):** `period_overlap` — informačný report
    // prekrývajúceho sa obdobia výpisu; existuje len pre formát `csv`
    // (rovnaké pole nesie aj CSV commit, D-37: jedno pravidlo).
    let mut period_overlap: Option<Value> = None;
    // **WI 569 rez 3 (AC #7135, medzera rezu 2):** `rule_matches` — ktoré
    // pravidlo by sa pri commite použilo; existuje len pre formát `csv`
    // (mmb/qif/ofx/xml odpovede ostávajú bajtovo identické).
    let mut rule_matches: Option<Value> = None;
    let preview = match format {
        ImportFormat::Mmb => mmb_preview(&batch, &body)?,
        // **WI 547:** šifrovaný `.emb` — menovitá chyba pred akýmkoľvek
        // otvorením či pokusom o dešifrovanie; nič sa nezapíše a heslo sa
        // nikam nedostane (súbor sa vôbec nečíta ako databáza).
        // **WI 555 (F21-B, doc 1267 §6):** ak existuje **zapnutý**
        // converter `encrypted-mmex`, FE vie vypýtať heslo a zavolať
        // `import/convert` — namiesto mŕtvej vety ponuka (`data.plugin_id`).
        // Bez zapnutého doplnku ostáva `emb_unsupported` (bajtovo rovnaká
        // odpoveď ako doteraz).
        ImportFormat::EncryptedMmb => {
            return Err(match super::finance_plugin_convert::enabled_plugin_for_encrypted(
                &st.store,
            ) {
                Some(plugin_id) => {
                    super::finance_plugin_convert::emb_plugin_available_error(&plugin_id)
                }
                None => emb_unsupported(),
            });
        }
        ImportFormat::Csv => {
            // **WI 391:** obálka — nastavenie aj mapovanie číta ten istý
            // parser ako commit (D-37) a sumy ráta ten istý stroj
            // (`preview_csv`). Mierka je default (2): klient ju nesmie
            // poslať (D-75) a náhľad nemá účet, z ktorého by sa čítala —
            // odpoveď ju preto menovito hlási v `preview.currency_scale`.
            //
            // **Chyby mapovania idú cez `preview_error`** — ten istý
            // mapovací stôl ako commit (M2 pozn. 3 k 130!234, D-127):
            // náhľad už neposiela `import_parse_failed` pre defekt v
            // mapovaní. Pre skutočnú parse chybu CSV ostáva dvojica kódu
            // a vety bajtovo rovnaká ako doteraz.
            let parsed = match &envelope {
                Some(env) => {
                    let mapping = (!env.mapping.is_empty()).then_some(env.mapping.as_slice());
                    preview_csv(&env.file, &env.settings, mapping).map_err(preview_error)?
                }
                // raw bajty — vetva bez zmeny od WI 251 (spätná kompatibilita),
                // nastavenia default, mapovanie automatické z hlavičky.
                None => preview_csv(&body, &CsvSettings::default(), None).map_err(preview_error)?,
            };
            // **MYHSN-102-dup (karta 570):** informačný report
            // prekrývajúceho sa obdobia — tou istou funkciou ako CSV commit
            // (D-37): jeden SELECT existujúcich transakcií v rozsahu
            // dátumov batchu (book-scoped), stret v pamäti. Čítanie je
            // READ-ONLY — zámok sa uvoľní pred odpoveďou a „nič sa
            // nezapisuje" platí aj cez tento report. Mierka sumov batchu je
            // tá, akú použil `preview_csv` (nastavenia obálky, default 2).
            let scale = envelope.as_ref().map_or(
                CsvSettings::default().currency_scale,
                |e| e.settings.currency_scale,
            );
            let overlap_json = {
                let guard = crate::api::lock(&st.store);
                finance_csv_overlap::compute_period_overlap(
                    guard.read_conn(),
                    &book_id,
                    &parsed.rows,
                    scale,
                )
                .map(|o| o.to_json())?
            };
            period_overlap = Some(overlap_json);
            // **WI 569 rez 3:** dry-run which rule would apply — tou istou
            // funkčnou postupnosťou ako `build_plan` (resolve_*_soft →
            // match_rule_for_descriptions; D-37 na úrovni funkcií). Čítanie
            // je READ-ONLY — zámok sa uvoľní pred odpoveďou, „nič sa
            // nezapisuje" platí aj cez tento report.
            let rule_matches_value = {
                let guard = crate::api::lock(&st.store);
                let conn = guard.read_conn();
                // Dry-run lookup DB errors are exceptional; `ApiError` code
                // is `&'static str`, so the runtime code parameter cannot be
                // forwarded — the node's detail text carries the meaning
                // (D-127: shown verbatim), the code is a static hint.
                let invalid = |_code: &str, detail: &str| {
                    ApiError::coded(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        detail.to_string(),
                        "csv_rule_lookup_failed",
                    )
                };
                let mut matches = Vec::new();
                for row in &parsed.rows {
                    let cat_lk = resolve_category_soft(conn, &book_id, row, &invalid)?;
                    let payee_found = resolve_payee_soft(conn, &book_id, row, &invalid)?;
                    if payee_found.is_some() && cat_lk.resolved.is_some() {
                        continue; // riadok sa plno vyhodnotí — pravidlo sa nevolá
                    }
                    let m = finance::payee_rules::match_rule_for_descriptions(
                        conn,
                        &book_id,
                        &[&row.payee, &row.notes],
                    )
                    .map_err(|_| {
                        ApiError::coded(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "hľadanie pravidiel v knihe zlyhalo",
                            "csv_rule_lookup_failed",
                        )
                    })?;
                    if let Some(m) = m {
                        let fills_payee = m.payee_id.is_some() && payee_found.is_none();
                        let fills_cat = m.category_id.is_some() && cat_lk.resolved.is_none();
                        if fills_payee || fills_cat {
                            matches.push(json!({
                                "row_no": row.row_no,
                                "rule_id": m.rule_id,
                                "pattern": m.pattern,
                                "payee_id": m.payee_id,
                                "category_id": m.category_id,
                            }));
                        }
                    }
                }
                Value::Array(matches)
            };
            rule_matches = Some(rule_matches_value);
            to_value(&parsed)?
        }
        ImportFormat::Qif => to_value(
            preview_qif(&body, &QifSettings::default())
                .map_err(|e| parse_failed("qif", &e.to_string()))?,
        )?,
        ImportFormat::Ofx => to_value(
            preview_ofx(&body, &OfxSettings::default())
                .map_err(|e| parse_failed("ofx", &e.to_string()))?,
        )?,
        ImportFormat::Xml => to_value(
            preview_xml(&body, &XmlSettings::default())
                .map_err(|e| parse_failed("xml", &e.to_string()))?,
        )?,
        ImportFormat::Unknown => return Err(format_unknown()),
    };

    let mut response = json!({
        "book_id": book_id,
        "batch": batch,
        "detected_format": format.label(),
        // **WI 391:** pri obálke je `size_bytes` veľkosť **dekódovaného
        // súboru** (rovnaký význam ako `size_bytes` odpovede commitu, D-37);
        // pri raw bajtoch je to dĺžka tela ako doteraz — telo tam súborom je.
        "size_bytes": envelope.as_ref().map_or(body.len(), |e| e.file.len()),
        "limit_bytes": MAX_IMPORT_BYTES,
        "preview": preview,
    });
    // **WI 355 (aditívne, LEN CSV):** ktorý bankový preset sa použil
    // (`null` = existujúca cesta ručného mapovania; raw bajtová CSV vetva
    // presety nemá — spätná kompatibilita WI 251). Pole nepridávame mmb /
    // qif / ofx / xml náhľadom: bankové presety sú réžiou CSV importu a tie
    // kontrakty majú ostať bajtovo identické (stráž `wi308_*` pinuje mmb
    // fixtúru).
    if format == ImportFormat::Csv {
        response["detected_bank"] =
            envelope.as_ref().map_or(Value::Null, |e| detected_bank_json(e.preset));
        // **MYHSN-102-dup (karta 570, aditívne):** informačný report
        // prekrývajúceho sa obdobia výpisu — rovnaký tvar nesie aj CSV
        // commit; mmb/qif/ofx/xml odpovede ostávajú bajtovo identické.
        if let Some(overlap) = period_overlap {
            response["period_overlap"] = overlap;
        }
        // **WI 569 rez 3 (aditívne):** AC #7135 rez 2 medzera — „náhľad
        // nanečisto ukáže, ktoré pravidlo sa použilo". FE wizard označí
        // riadky „podľa pravidla X" a ponúkne opravy (učenie = rez 3).
        if let Some(rm) = rule_matches {
            response["rule_matches"] = rm;
        }
    }
    Ok(Json(response).into_response())
}

/// Náhľad `.mmb`: dočasný súbor → `open_mmb_readonly` → `preview_mmb`.
/// Otvorenie je READ_ONLY a `preview_mmb` je iba `SELECT` (doc 1019 §4);
/// dočasný súbor sa maže v `Drop`.
fn mmb_preview(batch: &str, body: &[u8]) -> Result<Value, ApiError> {
    let tmp = MmbTempFile::new(batch, body)?;
    let file = open_mmb_readonly(&tmp.path, MAX_IMPORT_BYTES as u64).map_err(mmb_error)?;
    let preview = preview_mmb(&file, batch);
    to_value(preview)
}

/// **WI 547:** šifrovaný MMEX `.emb` — import šifrovaných MMEX databáz nie
/// je podporovaný (owner #6667/#6668; WI 356: schéma `.emb` nie je verejne
/// špecifikovaná, clean-room dešifrovač teda nemôže existovať). Menovaný
/// kód `emb_unsupported` je kontrakt pre FE (karta 548: zobrazí návod
/// „v MMEX Uložiť ako .mmb"). Správa neobsahuje cestu uzla ani heslo —
/// súbor sa vôbec neotvára a heslo sa nikam neukladá ani neloguje.
pub(crate) fn emb_unsupported() -> ApiError {
    ApiError::coded(
        StatusCode::BAD_REQUEST,
        ".emb je šifrovaný MMEX súbor — import šifrovaných MMEX databáz nie je podporovaný; v MMEX otvorte túto databázu, uložte ju ako .mmb (File > Save Database As…, typ „MMEX Database (*.mmb)” a nahrajte .mmb",
        "emb_unsupported",
    )
}

/// Menovité kódy chýb čítačky `.mmb` (D-64). Cesty **neposielame** — sú to
/// cesty uzla, nie informácia o knihe; reporty strhávame na rozumnú dĺžku.
fn mmb_error(e: MmbReaderError) -> ApiError {
    match e {
        MmbReaderError::FileTooLarge {
            size_bytes,
            limit_bytes,
            ..
        } => ApiError::too_large_with_code(
            format!("súbor {size_bytes} B prekráča limit {limit_bytes} B"),
            "import_file_too_large",
            limit_bytes,
        ),
        // **WI 547:** brána prípony `.emb` zdieľa ten istý menovaný kód
        // ako obsahová detekcia `EncryptedMmb` — jedna pravda, jeden názov.
        MmbReaderError::EncryptedNotSupported { .. } => emb_unsupported(),
        MmbReaderError::NotPlainSqlite { .. } => ApiError::coded(
            StatusCode::BAD_REQUEST,
            "súbor neobsahuje hlavičku plain SQLite 3 — nie je to .mmb",
            "import_file_unreadable",
        ),
        MmbReaderError::IntegrityCheckFailed { report, .. } => ApiError::coded(
            StatusCode::BAD_REQUEST,
            format!(
                "poškodená .mmb databáza (PRAGMA integrity_check): {}",
                clip(&report, 300)
            ),
            "import_file_unreadable",
        ),
        MmbReaderError::NewerVersionUnsupported {
            version,
            max_supported,
            ..
        } => ApiError::coded(
            StatusCode::BAD_REQUEST,
            format!("súbor je z novšieho MMEX: verzia DB {version} > podporovaná {max_supported}"),
            "import_version_unsupported",
        ),
        MmbReaderError::VersionUnknown { .. } => ApiError::coded(
            StatusCode::BAD_REQUEST,
            "verziu .mmb nie je zistiť (PRAGMA user_version ani údaj DATAVERSION v informačnej tabuľke)",
            "import_file_unreadable",
        ),
        MmbReaderError::Io { message, .. } | MmbReaderError::Sqlite { message, .. } => {
            ApiError::coded(
                StatusCode::BAD_REQUEST,
                format!("súbor sa nedá prečítať: {}", clip(&message, 300)),
                "import_file_unreadable",
            )
        }
    }
}

/// Nerozpoznaný formát. Karta žiada `detected=unknown` — saying to ide
/// do správy, lebo obálka chyby má jedno pole `code` a to je samostatné
/// meno (`import_format_unknown`), nie číselný fallback (D-64).
fn format_unknown() -> ApiError {
    ApiError::coded(
        StatusCode::BAD_REQUEST,
        "formát súboru sa nedá rozpoznať z obsahu (detected=unknown)",
        "import_format_unknown",
    )
}

/// Štrukturálne zlyhanie textového importéra (kódovanie, hlavička, strop
/// riadkov). Per-riadkové zlyhania **nie sú** táto chyba — tie náhľad
/// zbiera do `errors` a vracia 200.
fn parse_failed(format: &str, detail: &str) -> ApiError {
    ApiError::coded(
        StatusCode::BAD_REQUEST,
        format!("{format}: {}", clip(detail, 300)),
        "import_parse_failed",
    )
}

/// Serializácia náhľadu. Zlyhanie je vnútorná chyba uzla (štruktúra je
/// naša), nie chyba vstupu — preto 500 a nie 400.
fn to_value<T: serde::Serialize>(value: T) -> Result<Value, ApiError> {
    serde_json::to_value(value).map_err(|e| {
        ApiError::coded(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!(
                "náhľad sa nepodarilo serializovať: {}",
                clip(&e.to_string(), 200)
            ),
            "import_preview_unserializable",
        )
    })
}

// ---------------------------------------------------------------------------
// Jednotkové testy detekcie (REST testy sú v `tests/finance_wi251_import_preview.rs`)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wi251_detect_mmb_magic() {
        let mut bytes = b"SQLite format 3\0".to_vec();
        bytes.extend_from_slice(&[0u8; 40]);
        assert_eq!(detect_format(&bytes), ImportFormat::Mmb);
    }

    /// M1 N2 (#3076): `.mmb` je binárny SQLite — kontrola UTF-8 smie bežať
    /// až **za** magic vetvou. Telo s SQLite magic a neplatnými UTF-8
    /// bajtmi musí zostať `Mmb` (a binárny obsah bez magic `Unknown`,
    /// nie „poškodený CSV“).
    #[test]
    fn wi251_detect_binarna_mmb_telo_neprechadza_utf8_kontrolou() {
        let mut bytes = b"SQLite format 3\0".to_vec();
        // neplatné UTF-8: osamotené continuation bajty + nečakané 0xFF
        bytes.extend_from_slice(&[0xC3, 0x28, 0xA0, 0xFF, 0xFE, 0x00, 0x80]);
        assert_eq!(detect_format(&bytes), ImportFormat::Mmb);
        let mut no_magic = b"PK\x03\x04".to_vec();
        no_magic.extend_from_slice(&[0xC3, 0x28, 0xFF, 0xFE]);
        assert_eq!(detect_format(&no_magic), ImportFormat::Unknown);
    }

    #[test]
    fn wi251_detect_ofx_sgml_a_xml() {
        assert_eq!(
            detect_format(b"OFX:1.0\n\n<OFX><BANKMSGSRSV1>"),
            ImportFormat::Ofx
        );
        assert_eq!(
            detect_format(b"<?xml version=\"1.0\"?>\n<OFX><SIGNONMSGSRSV1>"),
            ImportFormat::Ofx
        );
    }

    #[test]
    fn wi251_detect_qif_pred_csv() {
        assert_eq!(
            detect_format(b"!Type:Bank\nD01/01/2024\nN1\nT-10.00\n^\n"),
            ImportFormat::Qif
        );
    }

    #[test]
    fn wi251_detect_xml_spreadsheet_2003() {
        let doc = b"<?xml version=\"1.0\"?>\n<?mso-application progid=\"Excel.Sheet\"?>\n\
                    <Workbook xmlns=\"urn:schemas-microsoft-com:office:spreadsheet\">\n\
                    <Worksheet><Table><Row><Cell><Data ss:Type=\"String\">Datum</Data></Cell></Row></Table></Worksheet></Workbook>\n";
        assert_eq!(detect_format(doc), ImportFormat::Xml);
    }

    #[test]
    fn wi251_detect_csv_a_unknown() {
        assert_eq!(
            detect_format(b"Datum;Suma;Prijemca\n2024-01-01;-10,00;Albert\n"),
            ImportFormat::Csv
        );
        // binárny obsah bez SQLite magic → unknown, nie «poškodené CSV»
        assert_eq!(
            detect_format(&[0x00, 0x01, 0x02, 0xff, 0xfe]),
            ImportFormat::Unknown
        );
        // text bez oddeľovačov a bez magic → unknown (CSV nie je predvolený výber)
        assert_eq!(
            detect_format(b"leno slovo\ndruhe slovo\n"),
            ImportFormat::Unknown
        );
    }

    #[test]
    fn wi251_head_window_nezarezava_utf8() {
        let s = "éééé";
        // orezanie uprostriedku 2-bajtového znaku musí klesnúť na hranicu
        assert_eq!(head_window(s, 3), "é");
        assert_eq!(head_window(s, 100), s);
    }

    #[test]
    fn wi251_clip_povedia_strhnutie() {
        let long = "x".repeat(50);
        let c = clip(&long, 10);
        assert!(c.len() < long.len() && c.ends_with("(strhnuté)"));
        assert_eq!(clip("krátke", 10), "krátke");
    }
}
