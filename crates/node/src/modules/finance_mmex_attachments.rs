#![cfg(feature = "module-finance")]
//! **WI 354 (F19c BE): MMEX prílohy v ZIP — čítačka ZIP + mmb obálka commitu.**
//!
//! MMEX ukladá súbory príloh **mimo** databázu (priečinok vedľa `.mmb`,
//! doc 1019 §3.16); v `ATTACHMENT_V1` sú len referencie (REFTYPE/REFID/
//! FILENAME). Karta WI 354 chce pri importe `.mmb` prijať aj ZIP priečinka
//! príloh, spárovať položky ZIP s riadkami `ATTACHMENT_V1` a súbory uložiť
//! existujúcou cestou príloh (media trieda 3, kvóta knihy — brána
//! [`super::finance::attachments`], WI 58).
//!
//! # Čo tento modul JE a ČO NIE JE
//!
//! - **JE:** (1) parser + validátor ZIP payloadu (veľkosť, zip-slip),
//!   (2) rozpoznanie **mmb obálky** commit routy (`file` = hex `.mmb`,
//!   voliteľne `attachments_zip` = hex ZIP), (3) menovité kódy chýb ZIP
//!   (D-64). Párovanie a zápis má svoje miesto v [`super::finance::mmex_import`]
//!   (jedno pravidlo párovania na jednom mieste, D-37 — druhá kópia by
//!   sa raz rozšla).
//! - **NIE JE:** druhá upload ruta, druhá kvóta, druhý parser obálky pre
//!   csv/qif/ofx (tá istá gramatika kľúča `file` platí ďalej — táto vetva
//!   berie len obálky, ktorých `file` je plain SQLite; ostatné padajú
//!   späť do existujúcich vetiev bajt od bajtu).
//!
//! # Limity (konvencie existujúceho uploadu)
//!
//! - `MAX_MMEX_ATTACHMENTS_ZIP_BYTES` = **8 MiB** — strop komprimovaného
//!   ZIP payloadu; rovnaký rádu ako strop jedného blobu prílohy
//!   (`attachments::DEFAULT_ATTACHMENT_MAX_BYTES`, 8 MiB) — ZIP väčší než
//!   najväčšia prípustná príloha single-file tu nemá čo robiť. Prenosový
//!   strop routy (`IMPORT_TRANSPORT_LIMIT_BYTES`, 33 MiB) ostáva platný a
//!   je tím, kto odmietne telá nad sebou (kód `payload_too_large`, vrstva).
//! - `MAX_MMEX_ATTACHMENTS_ZIP_TOTAL_BYTES` = **64 MiB** — strop
//!   **dekompakovaného** súčtu položiek (zip bomb guard: 8 MiB komprimovaného
//!   obsahu môže rozbaliť gigabyty; čítame s `take` stropom, takže bomba
//!   nemôže obsadiť pamäť uzla).
//! - Veľkosť **jednej** prílohy stráži až brána `attachment_add`
//!   (`attachment_max_bytes` z `ModuleLimits`) — import ju predbežne
//!   prevedie na menovité VAROVANIE v reporte (nie rollback celej dávky):
//!   karta chce: chýbajúci súbor = varovanie, nie chyba; nadrozmerný súbor
//!   je tej istej rodiny stavov, nie porucha ZIP.
//!
//! # zip-slip (D-64)
//!
//! Položka s **externou cestou** (`..` komponent, absolútna cesta
//! `/…` alebo `X:…`) odmietne **celý ZIP** hlasno kódom
//! `import_attachments_zip_slip` — nič sa nečíta, nič sa nezapíše.
//! Zip-slip nie je stav jednej dávky (varovanie), ale pokus o útek cesty:
//! tiché preskočenie položky by tvárilo malý ZIP ako celý.
//!
//! # Menovité kódy (D-64; aditívne do slovníka importu)
//!
//! `import_attachments_zip_too_large` (413, payload alebo dekompakovaný
//! súčet), `import_attachments_zip_slip` (400), `import_attachments_zip_unreadable`
//! (400 — poškodený / nie-ZIP obsah). Obálkové kódy sú tie isté ako csv/qif/ofx
//! (`import_commit_envelope_invalid`, `import_commit_file_undecodable`,
//! `import_empty_body`) — jedna pravda, jeden názov (D-37).
//!
//! Clean-room D-104: kód MMEX sa nečítal; tvar `ATTACHMENT_V1` a priečinok
//! príloh pochádzajú z doc 1019 §3.16 a z fixtúry `full_v19.attachments.zip`
//! (dáta formátu, nie kód).

use std::io::Read as _;

use axum::http::StatusCode;
use myhsn_core::record::from_hex;
use serde_json::Value;

use crate::api::ApiError;

use super::finance_csv_import::{envelope_invalid, string_field, ENVELOPE_FILE_KEY};

/// **Strop komprimovaného ZIP payloadu** príloh (8 MiB — rádu stropu jedného
/// blobu prílohy, `attachments::DEFAULT_ATTACHMENT_MAX_BYTES`).
pub const MAX_MMEX_ATTACHMENTS_ZIP_BYTES: usize = 8 * 1024 * 1024;

/// **Strop dekompakovaného súčtu** položiek ZIP (zip bomb guard, 64 MiB).
/// Čítanie položiek ide s `take` týmto stropom + 1 bajt, takže ani KLAMNÁ
/// hlavička (deklarovaná veľkosť malá, realita veľká) nemôže obsadiť
/// pamäť uzla.
pub const MAX_MMEX_ATTACHMENTS_ZIP_TOTAL_BYTES: u64 = 64 * 1024 * 1024;

/// Menovité kódy chýb ZIP (D-64: kód je meno, nie číslo).
pub const CODE_ZIP_TOO_LARGE: &str = "import_attachments_zip_too_large";
pub const CODE_ZIP_SLIP: &str = "import_attachments_zip_slip";
pub const CODE_ZIP_UNREADABLE: &str = "import_attachments_zip_unreadable";

/// Kľúč obálky, ktorým `.mmb` commit nesie ZIP priečinka príloh.
pub const ENVELOPE_ATTACHMENTS_ZIP_KEY: &str = "attachments_zip";

/// Menovitá chyba čítačky ZIP (D-64). `limit_bytes` niesie strop, ktorý
/// zasiahol (REST vrstva z neho staví 413 obálku s `limit_bytes`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentsZipError {
    pub code: &'static str,
    pub detail: String,
    pub limit_bytes: u64,
}

impl AttachmentsZipError {
    fn new(code: &'static str, detail: impl Into<String>, limit_bytes: u64) -> Self {
        Self {
            code,
            detail: detail.into(),
            limit_bytes,
        }
    }
}

impl std::fmt::Display for AttachmentsZipError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.detail)
    }
}

impl std::error::Error for AttachmentsZipError {}

/// Jedna súborová položka ZIP (adresárové položky sa preskakujú —
/// priečinková štruktúra priečinka príloh nie je informácia, s ktorou by
/// niekto pracoval; páruje sa podľa **basename** proti
/// `ATTACHMENT_V1.FILENAME`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MmexZipEntry {
    /// Cesta položky tak, ako ju niesol ZIP (stabilná pre report varovaní).
    pub path: String,
    pub bytes: Vec<u8>,
}

/// Rozbalený a **overený** ZIP priečinka príloh.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MmexAttachmentsZip {
    pub entries: Vec<MmexZipEntry>,
}

/// **Zip-slip stráž:** cesta položky smie byť len relatívna a bez `..`
/// komponentu — absolútne cesty (`/…`, `\…`, `X:…`) a akýkoľvek komponent
/// `..` sú externá cesta. Spätné lomítko berieme ako separátor tiež (ZIPy
/// tvorené na Windows ho niekedy nesú; pri basename párovaní ho berieme
/// tiež). Bezpečnostné posúdenie znáša obe zlé varianty: `..\evil` aj
/// `a/../../evil` odmietne.
pub fn is_safe_entry_path(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let b = name.as_bytes();
    // absolútna cesta: /… alebo \…
    if b[0] == b'/' || b[0] == b'\\' {
        return false;
    }
    // Windows drive letter: X:…
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        return false;
    }
    !name.split(['/', '\\']).any(|c| c == "..")
}

/// **Basename** cesty položky (posledný komponent po `/` alebo `\`) — kľúč
/// párovania s `ATTACHMENT_V1.FILENAME` (MMEX ukladá v DB basename, nie
/// cestu; ZIP je zbalený priečinok s vlastnou vnútornou štruktúrou).
pub fn entry_base_name(path: &str) -> &str {
    match path.rfind(['/', '\\']) {
        Some(i) => &path[i + 1..],
        None => path,
    }
}

/// Prečítaj a over ZIP payload príloh: veľkosť → zip-slip každej položky
/// (skôr, než čítame jej bajty) → dekompakovaný súčet pod stropom.
///
/// Poradie nie je kozmetika: **slip odmietne celý ZIP skôr, než sa čokoľvek
/// číta** (pokús o útek cesty nie je stav jednej položky, ktorú možno
/// preskočiť). Poškodený / nie-ZIP obsah je menovitá `unreadable` chyba.
pub fn parse_attachments_zip(bytes: &[u8]) -> Result<MmexAttachmentsZip, AttachmentsZipError> {
    if bytes.len() > MAX_MMEX_ATTACHMENTS_ZIP_BYTES {
        return Err(AttachmentsZipError::new(
            CODE_ZIP_TOO_LARGE,
            format!(
                "ZIP príloh má {} B — limit payloadu je {MAX_MMEX_ATTACHMENTS_ZIP_BYTES} B",
                bytes.len()
            ),
            MAX_MMEX_ATTACHMENTS_ZIP_BYTES as u64,
        ));
    }
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|e| {
        AttachmentsZipError::new(
            CODE_ZIP_UNREADABLE,
            format!(
                "ZIP priečinok príloh sa nedá prečítať: {}",
                clip_detail(&e.to_string())
            ),
            0,
        )
    })?;
    let mut entries: Vec<MmexZipEntry> = Vec::new();
    let mut total: u64 = 0;
    for i in 0..archive.len() {
        let mut file = archive.by_index(i).map_err(|e| {
            AttachmentsZipError::new(
                CODE_ZIP_UNREADABLE,
                format!(
                    "ZIP položka #{i} sa nedá prečítať: {}",
                    clip_detail(&e.to_string())
                ),
                0,
            )
        })?;
        let path = file.name().to_string();
        if file.is_dir() {
            continue;
        }
        // (1) zip-slip skôr, než čítame bajty položky
        if !is_safe_entry_path(&path) {
            return Err(AttachmentsZipError::new(
                CODE_ZIP_SLIP,
                format!(
                    "ZIP položka `{path}` má externú cestu (`..` alebo absolútna cesta) — import príloh odmieta ZIP s takouto položkou celkom"
                ),
                0,
            ));
        }
        // (2) čítanie s tvrdým stropom (bomb guard)
        let mut buf = Vec::new();
        file.by_ref()
            .take(MAX_MMEX_ATTACHMENTS_ZIP_TOTAL_BYTES.saturating_add(1))
            .read_to_end(&mut buf)
            .map_err(|e| {
                AttachmentsZipError::new(
                    CODE_ZIP_UNREADABLE,
                    format!(
                        "ZIP položka `{path}` sa nedá prečítať: {}",
                        clip_detail(&e.to_string())
                    ),
                    0,
                )
            })?;
        total = total.saturating_add(buf.len() as u64);
        if total > MAX_MMEX_ATTACHMENTS_ZIP_TOTAL_BYTES {
            return Err(AttachmentsZipError::new(
                CODE_ZIP_TOO_LARGE,
                format!(
                    "dekompakovaný súčet ZIP príloh prekračuje limit {MAX_MMEX_ATTACHMENTS_ZIP_TOTAL_BYTES} B (zip bomb guard)"
                ),
                MAX_MMEX_ATTACHMENTS_ZIP_TOTAL_BYTES,
            ));
        }
        entries.push(MmexZipEntry { path, bytes: buf });
    }
    Ok(MmexAttachmentsZip { entries })
}

/// Skrátenie cudzej správy — ten istý helper ako `clip` vo WI 251
/// (`pub(crate)` v `finance_import_preview`); druhá kópia by bola druhá
/// pravda o skracovaní (D-37).
fn clip_detail(text: &str) -> String {
    super::finance_import_preview::clip(text, 200)
}

// ---------------------------------------------------------------------------
// **WI 354:** mmb obálka commit routy — `file` (hex `.mmb`) + voliteľne
// `attachments_zip` (hex ZIP). Jedna gramatika, jeden zdroj pravdy pre
// kódy chýb (D-37: `envelope_invalid` / `import_commit_file_undecodable`
// sú tie isté kódy ako csv/qif/ofx vetvy).
// ---------------------------------------------------------------------------

/// Povolené kľúče mmb obálky. Neznámy kľúč je menovitá chyba, nie tichý
/// prehltnutie (rovnaká doktrína ako csv obálka, WI 162).
const MMEX_ZIP_ENVELOPE_KEYS: [&str; 2] = [ENVELOPE_FILE_KEY, ENVELOPE_ATTACHMENTS_ZIP_KEY];

/// Dekódovaná mmb obálka.
#[derive(Debug)]
pub struct MmbZipEnvelope {
    /// Dekódované bajty `.mmb` (plain SQLite magic overený parserom).
    pub file: Vec<u8>,
    /// Dekódovaný ZIP payload (`None` = obálka bez príloh — import sa
    /// správa ako raw `.mmb`, odpoveď bez poľa `attachments`).
    pub zip: Option<Vec<u8>>,
}

/// Rozpoznanie **mmb obálky** z tela `import/commit`.
///
/// `Ok(None)` je kľúčové pre spätnú kompatibilitu: telo, ktoré nie je JSON
/// objekt s kľúčom `file`, alebo ktorého `file` **nie je** plain SQLite,
/// nie je naša vec — handler s ním naloží presne ako doteraz (csv/qif/ofx
/// obálky a raw bajty ostávajú bajt od bajtu rovnaké). `Ok(Some)` už
/// znamená, že klient chce mmb cestu (voľne s prílohami) — od tohto miesta
/// sú všetky defekty menovité chyby, nikdy tichý fallback.
pub fn parse_mmb_zip_envelope(body: &[u8]) -> Result<Option<MmbZipEnvelope>, ApiError> {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return Ok(None);
    };
    let Some(object) = value.as_object() else {
        return Ok(None);
    };
    if !object.contains_key(ENVELOPE_FILE_KEY) {
        return Ok(None);
    }
    let file_hex = string_field(object, ENVELOPE_FILE_KEY)?;
    let file = from_hex(file_hex.trim()).ok_or_else(|| {
        ApiError::coded(
            StatusCode::BAD_REQUEST,
            format!("`{ENVELOPE_FILE_KEY}` nie je platný hex (očakáva sa hex-reťazec bajtov súboru)"),
            "import_commit_file_undecodable",
        )
    })?;
    // Vetva patrí mmb len keď `file` je plain SQLite — inak padneme späť do
    // existujúcich vetiev (csv obálka dnes berie akúkoľvek JSON s kľúčom
    // `file`; jej správanie sa nesmie zmeniť).
    if !file.starts_with(b"SQLite format 3\0") {
        return Ok(None);
    }
    // Od tu je obálka naša: neznámy kľúč nesmie zmiznúť ticho (WI 162).
    for key in object.keys() {
        if MMEX_ZIP_ENVELOPE_KEYS.contains(&key.as_str()) {
            continue;
        }
        return Err(envelope_invalid(format!(
            "neznámy kľúč obálky `{key}` (dovolené: {})",
            MMEX_ZIP_ENVELOPE_KEYS.join(", ")
        )));
    }
    let zip = match object.get(ENVELOPE_ATTACHMENTS_ZIP_KEY) {
        None | Some(Value::Null) => None,
        Some(v) => {
            let s = v.as_str().ok_or_else(|| {
                envelope_invalid(format!(
                    "`{ENVELOPE_ATTACHMENTS_ZIP_KEY}` musí byť hex-reťazec bajtov ZIP súboru"
                ))
            })?;
            let decoded = from_hex(s.trim()).ok_or_else(|| {
                ApiError::coded(
                    StatusCode::BAD_REQUEST,
                    format!("`{ENVELOPE_ATTACHMENTS_ZIP_KEY}` nie je platný hex"),
                    "import_commit_file_undecodable",
                )
            })?;
            Some(decoded)
        }
    };
    Ok(Some(MmbZipEnvelope { file, zip }))
}

/// Preklad menovitej chyby ZIP do REST obálky (D-64: status len rozlišuje,
/// kód je meno; 413 nesie `limit_bytes` rovnako ako `import_file_too_large`
/// WI 251).
pub(crate) fn zip_error(e: AttachmentsZipError) -> ApiError {
    match e.code {
        CODE_ZIP_TOO_LARGE => {
            ApiError::too_large_with_code(e.detail, CODE_ZIP_TOO_LARGE, e.limit_bytes)
        }
        CODE_ZIP_SLIP => ApiError::coded(StatusCode::BAD_REQUEST, e.detail, CODE_ZIP_SLIP),
        _ => ApiError::coded(StatusCode::BAD_REQUEST, e.detail, CODE_ZIP_UNREADABLE),
    }
}