//! **WI 217 (F19.1):** read-only čítačka `.mmb` — doc 1019 §1–§2 (clean-room, D-104).
//!
//! Čo tento modul **je**: čítačka, nie importér. Otvorí MMEX databázu
//! (`.mmb`, `*.bak`) **len na čítanie** (doc 1019 §1: `SQLITE_OPEN_READ_ONLY`,
//! nikdy zápis do zdroja), urobí `PRAGMA integrity_check` pred akýmkoľvek
//! importom, zamuruje verziu schémy a číta ID ako **i64** (doc 1019 §2:
//! 64-bit SUID od 1.9.0). Nezapisuje do zdroja nič — nežiadna indexy,
//! žiadny `WITH RECURSIVE`, žiadny `OFFSET`: cudzia DB je cudzia.
//!
//! # Rozhodnutia tohto rezu (doslovne zapísané na kartu WI 217)
//!
//! - **`.emb` nie je plain SQLite.** F19.1 nešifruje (schému a parametre
//!   rozhoduje až F19b spike — doc 1019 §1 „⚠ overiť presnú schému a
//!   parametre“). Súbor s príponou `.emb` odmieta **menovitou chybou**
//!   `EncryptedNotSupported` skôr, než vôbec skúsi otvoriť — aj keby jeho
//!   obsah vyzeral ako plain SQLite. Súbor bez magic plain SQLite 3 hlavičky
//!   (hocijaká prípona) je `NotPlainSqlite`.
//! - **Limit veľkosti z konfigurácie uzla** (doc 1019 §1): TOML sekcia
//!   `[mmex] max_file_bytes` (`config.rs`, default 64 MiB — rozhodnutie
//!   karty, `big_50k.mmb` s 50 000 transakciami sa do nej musí zmestiť).
//!   Čítačka dostáva limit ako parameter a meria veľkosť súboru **pred**
//!   otvorením.
//! - **Verzia (doc 1019 §2: „⚠ overiť, ktorý je smerodajný“):** čítačka číta
//!   **oboje** — `PRAGMA user_version` aj riadok `DATAVERSION` v
//!   `INFOTABLE_V1` — a obe hlási v `MmbProbe`. Smerodajný je pri oboch
//!   prítomných `DATAVERSION` (aplikačná verzia), `user_version` je
//!   kontrola; nezhoda je varovanie v probe, nikdy tichá precedencia.
//!   Otázka smerodajnosti **sa nedá zmerať bez MMEX fixtúry** (WI 216:
//!   všetkých 8 slotov je prázdnych) — toto je východzie rozhodnutie, nie
//!   meranie, a ako také je napísané na karte.
//! - **Neznáma vyššia verzia → odmietnuť menovito** (`NewerVersionUnsupported`,
//!   hláška doslovne z doc 1019 §2: „súbor je z novšieho MMEX, ktorý ešte
//!   nepodporujeme“), nikdy tichý pokus.
//! - **Peniaze:** čítačka neprevádza sumy — vracia surové hodnoty. Prevod
//!   na minor units podľa `SCALE` (half away from zero, každé zaokrúhlenie
//!   > 0 do reportu importu) je úloha importéru; do `fin_*` nikdy `f64` (D-35).
//!
//! Clean-room D-104: kód MMEX som nečítal. Názvy tabuliek a kľúčov pochádzajú
//! z doc 1019 (opis formátu, nie kód). Názvy **stĺpcov** `INFOTABLE_V1` doc
//! 1019 neuvádza (§2/§3.8 ich označuje „⚠ overiť“), preto čítačka číta riadok
//! **schema-agnosticky**: hľadá bunku s hodnotou `DATAVERSION` a preberá
//! hodnotu z inej bunky toho istého riadka. Žiadne mená stĺpcov nevymýšľame.

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OpenFlags};
use std::fs::File;
use std::io::Read;
use std::path::Path;

/// Magic plain SQLite 3 súboru (doc 1019 §1: `.mmb` = bežný SQLite 3 súbor).
const SQLITE_MAGIC: &[u8; 16] = b"SQLite format 3\0";

/// Najvyššia podporovaná verzia schémy (doc 1019 §2: aktuálna DB je **v19**,
/// MMEX 1.8–1.9.4). Vyššia verzia sa odmieta menovitou chybou, nie tichým
/// pokusom. Verzie pod ňou sú best-effort (doc 1019 §2: 1.4–1.7).
pub const MAX_SUPPORTED_DB_VERSION: i64 = 19;

/// Ktorý zdroj dal smerodajnú verziu (doc 1019 §2 — ⚠ nedoverené fixtúrou).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionSource {
    /// Len `PRAGMA user_version` dodal použiteľnú verziu.
    UserVersion,
    /// Len riadok `DATAVERSION` v `INFOTABLE_V1` dodal použiteľnú verziu.
    InfoTable,
    /// Oba zdroje prítomné a zhodné.
    Both,
}

/// Výsledok merania verzie — čítačka **vždy** hlási obe namerané hodnoty,
/// aby sa otázka smerodajnosti dala zodpovedať meraním, až vzniknú MMEX
/// fixtúry (WI 216 manifest).
#[derive(Debug)]
pub struct MmbProbe {
    /// Nameraná hodnota `PRAGMA user_version` (0 = nenastavená).
    pub user_version: i64,
    /// Nameraná hodnota riadka `DATAVERSION` v `INFOTABLE_V1`
    /// (`None` = riadok chýba alebo nie je celočíselne čitateľný).
    pub dataversion: Option<i64>,
    /// Smerodajná verzia, podľa ktorej čítačka muruje podporu.
    pub db_version: i64,
    pub version_source: VersionSource,
    /// `true` = verzia < 19: best-effort podpora (doc 1019 §2).
    pub best_effort: bool,
    /// Varovania, ktorá importér MUSÍ preniesť do reportu importu.
    pub warnings: Vec<String>,
}

/// Menovité chyby čítačky (D-64: kódy sú mená, nie číselné fallbacky).
#[derive(Debug)]
pub enum MmbReaderError {
    /// Súbor je väčší ako konfiguračný limit uzla (`[mmex] max_file_bytes`).
    FileTooLarge {
        path: String,
        size_bytes: u64,
        limit_bytes: u64,
    },
    /// `.emb` je šifrovaný súbor (doc 1019 §1) — F19.1 nešifruje.
    EncryptedNotSupported { path: String },
    /// Obsah nemá magic plain SQLite 3 — nie je to plain `.mmb`.
    NotPlainSqlite { path: String },
    /// `PRAGMA integrity_check` nevrátil `ok` (doc 1019 §1).
    IntegrityCheckFailed { path: String, report: String },
    /// Verzia je vyššia než podporovaná (doc 1019 §2 — nie tichý pokus).
    NewerVersionUnsupported {
        path: String,
        version: i64,
        max_supported: i64,
    },
    /// Verziu nezistiť z `user_version` ani z `INFOTABLE_V1`.
    VersionUnknown { path: String },
    /// I/O zlyhanie pri ceste k súboru.
    Io { path: String, message: String },
    /// SQLite zlyhanie pri otváraní / čítaní.
    Sqlite { path: String, message: String },
}

impl std::fmt::Display for MmbReaderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::FileTooLarge {
                path,
                size_bytes,
                limit_bytes,
            } => write!(
                f,
                "{path}: súbor je príliš veľký ({size_bytes} B > limit uzla {limit_bytes} B, sekcia [mmex] max_file_bytes)"
            ),
            Self::EncryptedNotSupported { path } => write!(
                f,
                "{path}: .emb je šifrovaný súbor (doc 1019 §1) — F19.1 nešifruje; import šifrovaných súborov čaká na F19b spike"
            ),
            Self::NotPlainSqlite { path } => write!(
                f,
                "{path}: chýba hlavička plain SQLite 3 — nie je to plain .mmb (šifrovaný alebo necudzí SQLite obsah)"
            ),
            Self::IntegrityCheckFailed { path, report } => write!(
                f,
                "{path}: PRAGMA integrity_check nevrátil ok: {report}"
            ),
            Self::NewerVersionUnsupported {
                path,
                version,
                max_supported,
            } => write!(
                f,
                "{path}: súbor je z novšieho MMEX, ktorý ešte nepodporujeme (verzia DB {version} > podporovaná {max_supported})"
            ),
            Self::VersionUnknown { path } => write!(
                f,
                "{path}: neviem zistiť verziu DB (PRAGMA user_version ani riadok DATAVERSION v INFOTABLE_V1 nedal použiteľnú hodnotu)"
            ),
            Self::Io { path, message } => write!(f, "{path}: I/O chyba: {message}"),
            Self::Sqlite { path, message } => write!(f, "{path}: SQLite chyba: {message}"),
        }
    }
}

impl std::error::Error for MmbReaderError {}

/// Otvorená a overená `.mmb`/`.bak` databáza: pripojenie je **len na čítanie**
/// a `probe` obsahuje namerané verzie + varovania.
#[derive(Debug)]
pub struct MmbFile {
    conn: Connection,
    pub probe: MmbProbe,
    path: String,
}

impl MmbFile {
    /// Pripojenie len na čítanie. Akákoľvek write operácia na ňom zlyhá
    /// (SQLite READ_ONLY) — to je záruka, nie slušnosť (doc 1019 §1).
    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    /// `ACCOUNTID` z `ACCOUNTLIST_V1` ako **i64** (doc 1019 §2: 64-bit SUID
    /// od 1.9.0 → ID čítať ako i64, nikdy i32).
    pub fn account_ids(&self) -> Result<Vec<i64>, MmbReaderError> {
        let mut stmt = self
            .conn
            .prepare("SELECT ACCOUNTID FROM ACCOUNTLIST_V1")
            .map_err(|e| MmbReaderError::Sqlite {
                path: self.path.clone(),
                message: e.to_string(),
            })?;
        let ids = stmt
            .query_map([], |row| row.get::<_, i64>(0))
            .map_err(|e| MmbReaderError::Sqlite {
                path: self.path.clone(),
                message: e.to_string(),
            })?
            .collect::<Result<Vec<i64>, _>>()
            .map_err(|e| MmbReaderError::Sqlite {
                path: self.path.clone(),
                message: e.to_string(),
            })?;
        Ok(ids)
    }
}

/// Otvor `.mmb`/`.bak` len na čítanie a over ho podľa doc 1019 §1–§2:
/// prípona → limit veľkosti → magic → READ_ONLY otvorenie →
/// `PRAGMA integrity_check` → verzia (oboje zdroje) → mur podporu.
pub fn open_mmb_readonly(
    path: &Path,
    max_file_bytes: u64,
) -> Result<MmbFile, MmbReaderError> {
    let shown = path.display().to_string();

    // 1) `.emb` je šifrovaný (doc 1019 §1) — F19.1 nešifruje. Odmieta sa
    //    skôr, než vôbec skúsime otvoriť: `.emb` NESMIE prejsť ako plain
    //    SQLite, aj keby jeho obsah plain SQLite bol.
    if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("emb"))
    {
        return Err(MmbReaderError::EncryptedNotSupported { path: shown });
    }

    // 2) Limit veľkosti z konfigurácie uzla (doc 1019 §1) — meriame PRED
    //    otvorením, aby príliš veľký súbor ani nebol otvorený.
    let meta = std::fs::metadata(path).map_err(|e| MmbReaderError::Io {
        path: shown.clone(),
        message: e.to_string(),
    })?;
    if meta.len() > max_file_bytes {
        return Err(MmbReaderError::FileTooLarge {
            path: shown,
            size_bytes: meta.len(),
            limit_bytes: max_file_bytes,
        });
    }

    // 3) Magic plain SQLite 3 (doc 1019 §1). Šifrovaný aj necudzí obsah
    //    magic nemá — `.bak` s cudzím obsahom padá tu, nie neskôr.
    let mut head = [0u8; 16];
    let mut file = File::open(path).map_err(|e| MmbReaderError::Io {
        path: shown.clone(),
        message: e.to_string(),
    })?;
    if file.read_exact(&mut head).is_err() || &head != SQLITE_MAGIC {
        return Err(MmbReaderError::NotPlainSqlite { path: shown });
    }
    drop(file);

    // 4) Otvorenie LEN na čítanie — nikdy zápis do zdroja (doc 1019 §1).
    //    Bez CREATE flagu: čítačka nesmie vytvoriť ani vedľajší súbor.
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| MmbReaderError::Sqlite {
            path: shown.clone(),
            message: e.to_string(),
        })?;

    // 5) `PRAGMA integrity_check` pred importom (doc 1019 §1).
    match conn.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0)) {
        Ok(report) if report == "ok" => {}
        Ok(report) => {
            return Err(MmbReaderError::IntegrityCheckFailed {
                path: shown,
                report,
            })
        }
        Err(e) => {
            return Err(MmbReaderError::IntegrityCheckFailed {
                path: shown.clone(),
                report: e.to_string(),
            })
        }
    }

    // 6) Verzia: čítame OBOJE zdroje a hlásime OBOJE (doc 1019 §2, ⚠).
    let user_version = conn
        .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
        .map_err(|e| MmbReaderError::Sqlite {
            path: shown.clone(),
            message: e.to_string(),
        })?;
    let (dataversion, raw_dataversion) = read_dataversion(&conn);

    let mut warnings: Vec<String> = Vec::new();
    if let Some(raw) = &raw_dataversion {
        if dataversion.is_none() {
            warnings.push(format!(
                "DATAVERSION '{raw}' nie je celočíselne čitateľná verzia — smerodajný je user_version (doc 1019 §2 ⚠)"
            ));
        }
    }

    let (db_version, version_source) = match (dataversion, user_version) {
        (Some(dv), uv) if uv > 0 && uv != dv => {
            warnings.push(format!(
                "nezhoda verzií: user_version={uv} != DATAVERSION={dv} — smerodajný je DATAVERSION (rozhodnutie WI 217, nedoverené MMEX fixtúrou)"
            ));
            (dv, VersionSource::InfoTable)
        }
        (Some(dv), uv) if uv == dv => (dv, VersionSource::Both),
        (Some(dv), _) => (dv, VersionSource::InfoTable),
        (None, uv) if uv > 0 => (uv, VersionSource::UserVersion),
        (None, _) => return Err(MmbReaderError::VersionUnknown { path: shown }),
    };

    // 7) Mur podporu (doc 1019 §2): vyššia verzia = menovité odmietnutie,
    //    nie tichý pokus; nižšia = best-effort s varovaním.
    if db_version > MAX_SUPPORTED_DB_VERSION {
        return Err(MmbReaderError::NewerVersionUnsupported {
            path: shown,
            version: db_version,
            max_supported: MAX_SUPPORTED_DB_VERSION,
        });
    }
    if db_version < 1 {
        return Err(MmbReaderError::VersionUnknown { path: shown });
    }
    let best_effort = db_version < MAX_SUPPORTED_DB_VERSION;
    if best_effort {
        warnings.push(format!(
            "verzia DB {db_version} < {MAX_SUPPORTED_DB_VERSION}: best-effort podpora (doc 1019 §2; staršie verzie majú napr. SUBCATEGORY_V1 namiesto vnorených kategórií)"
        ));
    }

    Ok(MmbFile {
        conn,
        probe: MmbProbe {
            user_version,
            dataversion,
            db_version,
            version_source,
            best_effort,
            warnings,
        },
        path: shown,
    })
}

/// Načíta riadok `DATAVERSION` z `INFOTABLE_V1` **schema-agnosticky**:
/// hľadá bunku s hodnotou `DATAVERSION` (case-insensitive) a preberá hodnotu
/// z najbližšej nasledujúcej bunky toho istého riadka. Mená stĺpcov
/// `INFOTABLE_V1` doc 1019 neuvádza (§2/§3.8: „⚠ overiť“) — nevymýšľame ich
/// a nepreberáme ich z knowledge kódu MMEX (D-104).
///
/// Vracia `(parsovaná verzia, surový text bunky)`; oboje `None`, ak tabuľka
/// neexistuje alebo riadok nenájde.
fn read_dataversion(conn: &Connection) -> (Option<i64>, Option<String>) {
    let Ok(mut stmt) = conn.prepare("SELECT * FROM INFOTABLE_V1") else {
        return (None, None);
    };
    // počet stĺpcov berieme zo `Statement` (nie z `Row` — E0599 na rusqlite 0.41)
    let ncols = stmt.column_count();
    let Ok(rows) = stmt.query_map([], move |row| {
        let mut cells: Vec<Option<String>> = Vec::with_capacity(ncols);
        for i in 0..ncols {
            let v: SqlValue = row.get::<_, SqlValue>(i).unwrap_or(SqlValue::Null);
            cells.push(match v {
                SqlValue::Text(s) => Some(s),
                SqlValue::Integer(n) => Some(n.to_string()),
                _ => None,
            });
        }
        Ok(cells)
    }) else {
        return (None, None);
    };
    for cells in rows.flatten() {
        let Some(key_idx) = cells
            .iter()
            .position(|c| c.as_deref().is_some_and(|s| s.eq_ignore_ascii_case("DATAVERSION")))
        else {
            continue;
        };
        // hodnota = najbližšia nasledujúca neprázdna bunka (cyklicky),
        // aby fungoval tvar (kľúč, hodnota) aj (id, kľúč, hodnota)
        let n = cells.len();
        let raw = (1..n)
            .map(|step| cells[(key_idx + step) % n].clone())
            .find_map(|c| c.filter(|s| !s.trim().is_empty()));
        let Some(raw) = raw else { continue };
        let parsed = raw.trim().parse::<i64>().ok();
        return (parsed, Some(raw));
    }
    (None, None)
}

// ---------------------------------------------------------------------------
// WI 218 (F19b spike): rozhranie pre BUDÚCI dešifrovač `.emb`.
//
// Prísny režim kryptografie (D-120): tento rez **neimplementuje dešifrovanie**
// a nepridáva kryptografickú knižnicu. Voľba knižnice (rusqlite `sqlcipher`
// feature vs. samostatný `sqlcipher` crate) je NAPÍSANÁ ako rozhodnutie na
// karte WI 218 pre M2/ownera — nie dependency tohto MR.
//
// Dôkazná hranica: stráž `citatka_prijme_bak_a_odmieta_emb_aj_s_plain_sqlite_obsahom`
// (WI 217) a testy `mmex_emb_spike.rs` držia, že `.emb` je odmietnutý skôr,
// než čítačka niečo dešifruje. Toto rozhranie tú hranicu neposúva: volá sa
// iba vedľa nej, nikdy namiesto nej.
//
// Clean-room D-104: kód MMEX som nečítal. Parametre nižšie sú pole na
// hodnoty zistené analýzou FORMÁTOV (dokumentácia wxSQLite3/SQLCipher,
// doslovné citácie na karte WI 218), NIE na hodnoty odpozorované z kódu MMEX.
// Fixtúra `encrypted.emb` neexistuje (WI 216: 8 slotov, 0 binárnych súborov),
// preto nič z toho nie je v tomto reze namerané — a preto je `probe_scheme`
// `todo!()` a nie funkcia s odhadom.

/// Ktorá šifrovacia schéma SQLite je `.emb` — rozlíšenie rozhoduje spike
/// (doc 1019 §1: „kompatibilné so šifrovacími schémami SQLite
/// (wxSQLite3 / SQLCipher) ⚠ overiť presnú schému a parametre“).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbSchemeKind {
    /// wxSQLite3 (MMEX je postavený na wxWidgets; doc 1019 §1 menuje wxSQLite3).
    WxSqlite3,
    /// SQLCipher — kompatibilná schéma, ktorú wxSQLite3 vie emulovať.
    SqlCipher,
}

/// Režim šifry stránky. doc 1019 §1: „šifrovaný AES-256 (od MMEX 1.8.1;
/// staršie verzie AES-128)“.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbCipher {
    Aes128Cbc,
    Aes256Cbc,
}

/// Kľúčová odvodzovacia funkcia. Algortimus aj iterácie sú PARAMETRE schémy —
/// ich hodnoty nesie karta WI 218 s citáciami zdrojov, nie tento kód.
///
/// Spike WI 218 zistil (dokumentácia schém, doslovné citácie na karte):
/// wxSQLite3 AES-256 nepoužíva PBKDF2 — „The encryption key is derived from
/// the passphrase using an SHA256 hash function.“ (kdf_iter default 4001);
/// wxSQLite3 AES-128 „…using the MD5 hash function and the RC4 algorithm.“;
/// PBKDF2 je až SQLCipher („the standardized PBKDF2 algorithm with an SHA1,
/// SHA256, or SHA512 hash function“, v4 kdf_iter 256000).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbKdf {
    /// wxSQLite3 aes256cbc: iterovaný SHA-256 (kdf_iter default 4001).
    Sha256Iterated,
    /// wxSQLite3 aes128cbc: MD5 + RC4 podľa PDF špecifikácie SQLite codec.
    Md5Rc4Pdf,
    /// SQLCipher legacy v1–v3: PBKDF2 so SHA-1.
    Pbkdf2HmacSha1,
    /// SQLCipher v4: PBKDF2 so SHA-512 (kdf_iter default 256000).
    Pbkdf2HmacSha512,
}

/// MAC nad stránkou (HMAC). Schémy sa líšia algoritmom aj dĺžkou.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbHmac {
    HmacSha1,
    HmacSha512,
}

/// Parametre schémy `.emb`, ktoré musí budúci dešifrovač poznať skôr, než
/// otvorí prvú stránku. Žiadne pole nie je v tomto reze osadené nameranou
/// hodnotou — fixtúra chýba. `probe_scheme` preto vracia menovitú
/// chybu, nikdy `todo!()` (poznámka N1, review #2723).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmbCipherParams {
    pub scheme: EmbSchemeKind,
    pub cipher: EmbCipher,
    pub kdf: EmbKdf,
    /// Iterácie KDF — počet, nie odhad: mení výsledný kľúč.
    pub kdf_iterations: u32,
    /// Veľkosť stránky; šifrované schémy ju menia oproti plain SQLite.
    pub page_size: u32,
    /// MAC nad stránkou; `None` = schéma bez HMAC (len staré konfigurácie).
    pub hmac: Option<EmbHmac>,
    /// Rezervované bajty v hlavičke/stránke (salt + MAC + IV). Bez nich nie
    /// je možné prečítať ani prvú stránku.
    pub reserve_bytes: u32,
}

/// Menovité chyby dešifrovacej cesty (D-64: kódy sú mená). Heslo NIKDY
/// nevstupuje do textu chyby — pravidlo ownera „heslá nevypisovať“.
#[derive(Debug)]
pub enum EmbDecryptorError {
    /// Dešifrovač nie je implementovaný — WI 218 pripravil len rozhranie.
    /// Menovitá chyba namiesto tichého pokusu alebo falošnej implementácie.
    NotImplemented {
        scheme: EmbSchemeKind,
        reason: &'static str,
    },
    /// Heslo nesedí (MAC/KDF kontrola zlyhá). Vracia meno chyby, nie kľúč.
    WrongKey { path: String },
    /// Schému nie je možné zistiť bez fixtúry alebo bez dešifrovania.
    SchemeUnknown { path: String },
    /// Zlyhanie I/O pri ceste k súboru.
    Io { path: String, message: String },
}

impl std::fmt::Display for EmbDecryptorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotImplemented { scheme, reason } => write!(
                f,
                "dešifrovanie .emb nie je implementované (schéma {scheme:?}): {reason}"
            ),
            Self::WrongKey { path } => write!(
                f,
                "{path}: heslo neodsúhlasilo MAC/KDF kontrolu — dešifrovanie zlyhalo (heslo nezobrazujeme)"
            ),
            Self::SchemeUnknown { path } => write!(
                f,
                "{path}: schému .emb nie je možné zistiť (wxSQLite3 vs SQLCipher, KDF, page size, reserve) — čaká na fixtúru encrypted.emb (WI 216 slot 6)"
            ),
            Self::Io { path, message } => write!(f, "{path}: I/O chyba: {message}"),
        }
    }
}

impl std::error::Error for EmbDecryptorError {}

/// Kontrakt budúceho dešifrovača. Implementácia PRÍDE s fixtúrou
/// `encrypted.emb` a s rozhodnutím M2 o knižnici — nie s týmto MR.
pub trait EmbDecryptor {
    /// Zistí schému a parametre zo súboru (analýza hlavičky, bez hesla).
    /// Dnes nedokázateľné: neexistuje žiadny skutočný `.emb` (WI 216).
    fn probe_scheme(&self, path: &Path) -> Result<EmbCipherParams, EmbDecryptorError>;

    /// Otvorí `.emb` dešifrovaný `key` a vráti to isté READ_ONLY overenie
    /// ako `open_mmb_readonly`. `key` sa nikam nepíše a nikdy nevstúpi do
    /// chybového textu.
    fn open_decrypted(
        &self,
        path: &Path,
        key: &str,
        max_file_bytes: u64,
    ) -> Result<MmbFile, EmbDecryptorError>;
}

/// Inštalovateľný placeholder: existuje, aby hranica „kto smie skúsiť
/// dešifrovať“ bola typovo uzavretá už dnes. Každá cesta končí menovitou
/// chybou — falošná implementácia ani panic nie sú povolené (WI 218,
/// poznámka N1 review #2723).
pub struct PendingEmbDecryptor;

impl EmbDecryptor for PendingEmbDecryptor {
    fn probe_scheme(&self, _path: &Path) -> Result<EmbCipherParams, EmbDecryptorError> {
        // Poznámka N1 (review #2723): `todo!()` sem nesmie — po napojení na
        // volateľnú (REST) cestu by panic znamenal 500. Odhad parametrov bez
        // fixtúry by bol falošná implementácia, a tá je zakázaná (WI 218);
        // panika je zakázaná (D-64). Jediná hranica je menovitá chyba. Čaká sa
        // na fixtúru `encrypted.emb` (WI 216: 8 slotov, 0 binárnych súborov);
        // parametre schémy sú ROZHODNUTIE na karte WI 218, nie kód tohto rezu.
        Err(EmbDecryptorError::SchemeUnknown {
            path: _path.display().to_string(),
        })
    }

    fn open_decrypted(
        &self,
        _path: &Path,
        _key: &str,
        _max_file_bytes: u64,
    ) -> Result<MmbFile, EmbDecryptorError> {
        Err(EmbDecryptorError::NotImplemented {
            scheme: EmbSchemeKind::WxSqlite3,
            reason: "WI 218: spike pripravil len rozhranie; knižnica (rusqlite sqlcipher feature vs sqlcipher crate) je rozhodnutie M2 na karte, dependency sa v tomto reze nepridáva",
        })
    }
}
