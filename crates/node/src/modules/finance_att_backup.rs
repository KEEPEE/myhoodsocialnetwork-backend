//! **WI 101 (D-82, rez 1):** samostatný kanál zálohy a obnovy **príloh**.
//!
//! Rozhodnutie riaditeľa (WI 67, pozn. 740): archív F18p (`finbak`, D-35)
//! **nezahŕňa prílohy** — log je zdroj pravdy, ale media bloby (D-33) žijú
//! mimo neho a nezálohujú sa v ňom. Tento modul je **druhý, samostatný
//! kanál** tej istej vety: zálohuje a obnovuje bloby, na ktoré ukazuje
//! projekcia `fin_attachment` knihy. `finbak` formát sa **nemení** (žiadna
//! verzia 2, žiadne pole navyše) — karta výslovne vylučuje, aby sa rez 1
//! stal zmenou finbak archívu.
//!
//! # Formát archívu príloh (v1)
//!
//! Kanonický JSON (serde_json mapa = BTreeMap → kľúče triedené) s pevnou
//! štruktúrou, za magic headerom 16 B `MYHSN-FINATT-1P\n`:
//!
//! ```json
//! {
//!   "format_version": 1,
//!   "book_id": "<zdrojová kniha>",
//!   "entry_count": N,
//!   "checksum": "<blake3 nad adresačnou tabuľkou>",
//!   "attachments_count": "N",
//!   "attachments_bytes": "B",
//!   "entries": [
//!     { "media_id": "<hex64>", "sha256": "<hex64>", "size": "B",
//!       "mime": "…", "data_hex": "<hex obsahu>" }, …
//!   ]
//! }
//! ```
//!
//! **Obsahové adresovanie:** každý blob je adresovaný `sha256` svojho
//! obsahu; pri obnove platí `sha256(data) == sha256` pola — nesedí-li,
//! **len tento blob** sa odmietne a chyba je hlásená v `rejected`
//! (mlčanie je zakázané). `checksum` archívu pokrýva **adresačnú tabuľku**
//! (media_id ‖ sha256 ‖ mime), nie `data_hex`: keby pokrýval aj dáta,
//! jedna zmena v blobovom poli znehodnotila by celý archív a per-blobové
//! odmietanie (požiadavka karty) by nebolo možné. Manipulácia s manifestom
//! preto padá na `checksum_mismatch` ako celok, manipulácia s blobom padá
//! na `integrity_mismatch` per-entry.
//!
//! Počty a veľkosti sú **reťazce**, nie JSON čísla (D-68). Položky
//! `entries` sú zoradené podľa `media_id` — deterministický archív pri
//! nezmenenej knižnici (žiadny čas, žiadna náhoda; čas nesie audit).
//!
//! Zber prebieha nad **projekciou** `fin_attachment` (nie nad logom):
//! projekcia je čistá funkcia logu (D-35) a po obnove knihy na cudzom
//! uzli je to ona, kto definuje, ktoré bloby kniha očakáva. Zahŕňa aj
//! prílohy v koši — `attachment_remove` je trash, nie zmazanie (D-09), a
//! ich bloby na disku žijú ďalej.
//!
//! # Umiestnenie a limity
//!
//! Knižnica: `<data_dir>/finance_att_backups/<book_id>/<archive_id>.finatt`
//! (vedľa `finance_backups/` od F18p; adresár z `PRAGMA database_list`).
//! `MAX_ATT_ARCHIVE_BYTES` (512 MiB) je strop archívu ako celku — pokrýva
//! default kvótu príloh na knihu (200 MiB, `attachments.rs`) vynásobenú
//! hex kódovaním (2×) s rezervou. Hex transport (`archive_hex`) má vlastný
//! strop `MAX_ATT_HEX_ARCHIVE_BYTES` (8 MiB, rovnaká filozofia ako F18p:
//! veľké archívy idú výhradne cez knižnicu) a per-route strop tela
//! [`ATT_RESTORE_BODY_LIMIT_BYTES`].
//!
//! # Obnova a TTL (D-33)
//!
//! Blob sa vkládá do `media` s **rovnakými vlastnosťami, aké má príloha
//! za bežného života**: `class = 3` (MEDIA_CLASS_ATTACHMENT) a
//! `expires_at = i64::MAX`. Voľba je zámerná: TTL čistič (`take_expired_media`)
//! siahá len na `class = 0` a sweep trvalých blobov len na `class IN (1,2)`
//! — trieda 3 je pred obojím chránená, presne ako pri `attachment_add`,
//! ktorý blob povýši na `class = 3, expires_at = i64::MAX`. Nastaviť
//! obnovenému blobu reálny TTL by znamenalo, že sa mu začne počítať staroba
//! od obnovy (a na uzle bez prevádzky by mu vypršala skôr, než by kniha
//! prílohu opäť ukázala). `id` zostáva **pôvodné media_id**: obnovená kniha
//! (D-35 replay) odkazuje na originálne id, remap nad `data.media_id` sa
//! nerobí — archív preto viaže bloby pod týmito id a `sha256` drží ich
//! pravosť.
//!
//! # Práva (MYHSN-131 + matica rolí D-35)
//!
//! Export aj stiahnutie: **owner | manager** (akcie `attachments_backup`,
//! `attachments_backup_download`). Obnova: archív z knižnice (`archive_id` +
//! `source_book_id`) viaže na práva **zdrojovej** knihy (akcia
//! `attachments_restore_archive` — rovnaké B1 pravidlo ako F18p restore),
//! hex upload je právo zakladať — **hociktorý aktívny účet**. Dôvod je
//! rovnaký ako pri F18p: obnovená kniha má členstvo z logu (cudzie hex id
//! účtov), takže na cudzom uzli nie je lokálny člen ani vlastník a bez
//! hex cesty by sa prílohy nedali obnoviť vôbec. Cieľová kniha musí
//! existovať (jej projekcia definuje referenčnú množinu), inak 404
//! `book_not_found`.
//!
//! # Odpoveď obnovy
//!
//! `restored` / `already_present` / `rejected` + `missing_attachments`:
//! zoznam príloh, na ktoré **projekcia cieľovej knihy po obnove odkazuje**,
//! ale archív ich neobsahuje alebo ich odmietol (presný zoznam, nie len
//! počet — požiadavka karty). Reťazcové počty (D-68).

use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::PathBuf;

use axum::body::Body;
use axum::extract::{Json, Path as AxPath, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use rusqlite::params;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use myhsn_core::record::{from_hex, to_hex};

use super::finance;
use super::finance::attachments::{is_media_id, MEDIA_CLASS_ATTACHMENT};
use super::ModuleRouterState;
use crate::api::ApiError;
use crate::media::MediaRuntime;
use crate::store::{MediaRowRaw, Store};

// --- konštanty formátu a limitov --------------------------------------------

/// Verzia formátu archívu príloh. Mení sa len zlomovo (karta: vlastný
/// formát, nie prídavok do finbak).
pub const ATT_ARCHIVE_FORMAT_VERSION: i64 = 1;
/// Magic header plaintext archívu (16 B, rovnaká dĺžka ako finbak —
/// pevný offset pred JSON).
const MAGIC_ATT_PLAIN: &[u8] = b"MYHSN-FINATT-1P\n";
/// Prípona súboru knižnice archívov príloh.
const ATT_ARCHIVE_EXT: &str = "finatt";
/// Strop archívu ako celku (knižničný aj hex kanál). 512 MiB pokrýva
/// default kvótu príloh na knihu (200 MiB) × hex 2× s rezervou; archív
/// je textový JSON, v pamäti je raz (serializácia) a raz na disku.
pub const MAX_ATT_ARCHIVE_BYTES: usize = 512 * 1024 * 1024;
/// Strop archívu naslaného priamo v tele (`archive_hex`) — rovnaká
/// filozofia ako F18p: hex kanál je lifeline pre malé knižnice, veľké
/// archívy ostávajú na disku uzla a obnovujú sa cez `archive_id`.
pub const MAX_ATT_HEX_ARCHIVE_BYTES: usize = 8 * 1024 * 1024;
/// Rezerva nad `2 × MAX_ATT_HEX_ARCHIVE_BYTES` (JSON obal teľa).
pub const ATT_HEX_BODY_RESERVE_BYTES: usize = 64 * 1024;
/// **Per-route strop HTTP tela** pre `POST …/attachments/restore`
/// (rovnaký vzor ako `RESTORE_BODY_LIMIT_BYTES` od F18p/WI 95: vrstva
/// `crate::api::route_body_limit` hlási svoj `limit_bytes` v obálke 413).
pub const ATT_RESTORE_BODY_LIMIT_BYTES: usize =
    2 * MAX_ATT_HEX_ARCHIVE_BYTES + ATT_HEX_BODY_RESERVE_BYTES;

// --- knižnica archívov príloh ------------------------------------------------

/// Koreň knižnice: `<data_dir>/finance_att_backups` — adresár vedľa
/// `finance_backups/` (F18p), zistený z otvorenej úložne. In-memory
/// úložňa ho nemá → 503 `backup_dir_unavailable` (rovnaké správanie).
pub fn att_backup_root(store: &Store) -> Result<PathBuf, ApiError> {
    let db = store
        .db_file_path()
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| {
            ApiError::coded(
                StatusCode::SERVICE_UNAVAILABLE,
                "úložňa je in-memory — knižnica archívov príloh nie je dostupná",
                "backup_dir_unavailable",
            )
        })?;
    let parent = db.parent().unwrap_or_else(|| std::path::Path::new("."));
    Ok(parent.join("finance_att_backups"))
}

fn att_archive_path(store: &Store, book_id: &str, archive_id: &str) -> Result<PathBuf, ApiError> {
    if !finance::is_uuid(book_id) {
        return Err(ApiError::not_found("kniha neexistuje"));
    }
    if !finance::is_uuid(archive_id) {
        return Err(ApiError::coded(
            StatusCode::NOT_FOUND,
            "archív neexistuje",
            "archive_not_found",
        ));
    }
    Ok(att_backup_root(store)?
        .join(book_id)
        .join(format!("{archive_id}.{ATT_ARCHIVE_EXT}")))
}

fn write_att_archive(
    store: &Store,
    book_id: &str,
    archive_id: &str,
    bytes: &[u8],
) -> Result<PathBuf, ApiError> {
    let path = att_archive_path(store, book_id, archive_id)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("knižnica archívov príloh: {e}"),
            )
        })?;
    }
    std::fs::write(&path, bytes).map_err(|e| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("zápis archívu príloh: {e}"),
        )
    })?;
    Ok(path)
}

fn read_att_archive(store: &Store, book_id: &str, archive_id: &str) -> Result<Vec<u8>, ApiError> {
    let path = att_archive_path(store, book_id, archive_id)?;
    std::fs::read(&path).map_err(|_| {
        ApiError::coded(
            StatusCode::NOT_FOUND,
            "archív neexistuje",
            "archive_not_found",
        )
    })
}

// --- blobová vrstva (D-33) ----------------------------------------------------

/// Cesta k blobovému súboru — rovnaké menu ako media vrstva (`<id>.bin`),
/// lebo ide o tú istú knižnicu; obnovujeme tam, kde by blob ležal, keby
/// bol nahraný cez `POST /media`.
fn att_blob_path(rt: &MediaRuntime, id: &str) -> PathBuf {
    rt.dir.join(format!("{id}.bin"))
}

/// Atomický zápis blobu (dočasný súbor → fsync → premenovanie), rovnaký
/// vzor ako `media::store_blob_atomically`: polozápis nesmie zanechať
/// blob, ktorý by sa tváril ako kompletný.
/// **WI 354:** `pub(crate)` — import MMEX príloh v ZIP (`mmex_import::
/// insert_media_for_import`) píše bloby TOU ISTOU funkciou (D-37: jeden
/// vzor atomického zápisu, nie druhá kópia). Mení sa len viditeľnosť.
pub(crate) fn store_att_blob(rt: &MediaRuntime, id: &str, bytes: &[u8]) -> Result<(), std::io::Error> {
    std::fs::create_dir_all(&rt.dir)?;
    let tmp = rt.dir.join(format!("{id}.att.tmp"));
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, att_blob_path(rt, id))?;
    Ok(())
}

// --- zber a checksum ------------------------------------------------------------

/// Jeden blob archívu: adresa (media_id) + obsahový adres (sha256) + dáta.
struct AttEntry {
    media_id: String,
    sha256: String,
    size: i64,
    mime: Option<String>,
    data: Vec<u8>,
}

/// BLAKE3 nad adresačnou tabuľkou (media_id ‖ `\x1f` ‖ sha256 ‖ `\x1f` ‖
/// mime ‖ `\x1e`), doménový prefix ako pri `records_checksum` z F18p.
/// **Pokrýva manifest, nie `data_hex`** — per-blobovú integritu drží
/// `sha256` v každej položke (pozri hlavičku modulu).
fn entries_checksum(entries: &[(String, String, Option<String>)]) -> String {
    let mut h = blake3::Hasher::new();
    h.update(b"myhsn-finatt-archive-entries-v1\n");
    for (media_id, sha256, mime) in entries {
        h.update(media_id.as_bytes());
        h.update(b"\x1f");
        h.update(sha256.as_bytes());
        h.update(b"\x1f");
        h.update(mime.as_deref().unwrap_or("").as_bytes());
        h.update(b"\x1e");
    }
    h.finalize().to_hex().to_string()
}

/// Riadok projekcie príloh knihy (vrátane koša, D-09).
struct AttRow {
    attachment_id: String,
    tx_id: String,
    media_id: String,
    name: String,
    size: i64,
}

/// Výsledok zostavenia archívu — štruktúra namiesto šesticového navratového
/// typu (čitateľnosť + clippy `type_complexity`).
struct AttArchive {
    bytes: Vec<u8>,
    checksum: String,
    entry_count: usize,
    /// odkazy projekcie, ktorých blob sa na zdrojovom uzli nepodarilo zbaliť
    missing: Vec<Value>,
    /// všetky odkazy projekcie (manifestové počty, nie len zbalené položky)
    att_count: u64,
    att_bytes: u64,
}

fn att_rows(store: &Store, book_id: &str) -> Result<Vec<AttRow>, ApiError> {
    let mut stmt = store
        .read_conn()
        .prepare(
            "SELECT attachment_id, tx_id, media_id, name, size \
             FROM fin_attachment WHERE book_id = ?1 ORDER BY media_id, attachment_id",
        )
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let rows = stmt
        .query_map(params![book_id], |r| {
            Ok(AttRow {
                attachment_id: r.get(0)?,
                tx_id: r.get(1)?,
                media_id: r.get(2)?,
                name: r.get(3)?,
                size: r.get(4)?,
            })
        })
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

/// Postaví plaintext archív: projekcia → bloby z media vrstvy → kanonický
/// JSON. Vracia (bajty, checksum, počet položiek, chýbajúce odkazy,
/// celkový počet/veľkosť odkazovaných príloh). Chýbajúci blob na ZDROJOVOM
/// uzle sa nestratí: je hlásený v `missing_blobs` a manifestové počty
/// počítajú všetky odkazy, nie len tie, čo sa podarilo zbaliť.
fn build_att_archive(store: &Store, rt: &MediaRuntime, book_id: &str) -> Result<AttArchive, ApiError> {
    let rows = att_rows(store, book_id)?;
    let mut entries: BTreeMap<String, AttEntry> = BTreeMap::new();
    let mut missing: Vec<Value> = Vec::new();
    let mut att_count: u64 = 0;
    let mut att_bytes: u64 = 0;
    for row in rows {
        att_count += 1;
        att_bytes += row.size.max(0) as u64;
        if entries.contains_key(&row.media_id) {
            continue; // dva riadky na ten istý blob (nestáva sa) — zbalíme raz
        }
        let media = store
            .get_media(&row.media_id)
            .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let Some(media) = media else {
            missing.push(json!({
                "attachment_id": row.attachment_id,
                "tx_id": row.tx_id,
                "media_id": row.media_id,
                "name": row.name,
                "size": row.size.max(0).to_string(),
                "reason": "media_row_missing",
            }));
            continue;
        };
        let Ok(data) = std::fs::read(att_blob_path(rt, &row.media_id)) else {
            missing.push(json!({
                "attachment_id": row.attachment_id,
                "tx_id": row.tx_id,
                "media_id": row.media_id,
                "name": row.name,
                "size": row.size.max(0).to_string(),
                "reason": "blob_file_missing",
            }));
            continue;
        };
        // **M2 review (!110):** projekcia tvrdí inú veľkosť, než koľko je
        // skutočne na disku. Taký blob NEexportujeme ako platný — archív by
        // niesol záznam, ktorého `size` si protirečí s projektciou zdrojového
        // uzla. Hlásime menovito (`size_drift`) a ukážeme obe čísla, aby sa
        // rozdiel dal na zdroji vyšetriť.
        if row.size.max(0) != data.len() as i64 {
            missing.push(json!({
                "attachment_id": row.attachment_id,
                "tx_id": row.tx_id,
                "media_id": row.media_id,
                "name": row.name,
                "size": row.size.max(0).to_string(),
                "size_on_disk": data.len().to_string(),
                "reason": "size_drift",
            }));
            continue;
        }
        entries.insert(
            row.media_id.clone(),
            AttEntry {
                media_id: row.media_id.clone(),
                sha256: to_hex(&Sha256::digest(&data)),
                size: data.len() as i64,
                mime: media.mime.clone(),
                data,
            },
        );
    }
    let headers: Vec<(String, String, Option<String>)> = entries
        .values()
        .map(|e| (e.media_id.clone(), e.sha256.clone(), e.mime.clone()))
        .collect();
    let checksum = entries_checksum(&headers);
    let archive = json!({
        "format_version": ATT_ARCHIVE_FORMAT_VERSION,
        "book_id": book_id,
        "entry_count": entries.len(),
        "checksum": checksum,
        "attachments_count": att_count.to_string(),
        "attachments_bytes": att_bytes.to_string(),
        "entries": entries.values().map(|e| json!({
            "media_id": e.media_id,
            "sha256": e.sha256,
            "size": e.size.to_string(),
            "mime": e.mime,
            "data_hex": to_hex(&e.data),
        })).collect::<Vec<Value>>(),
    });
    let body = serde_json::to_vec(&archive).map_err(|e| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("serializácia archívu príloh: {e}"),
        )
    })?;
    let mut out = Vec::with_capacity(MAGIC_ATT_PLAIN.len() + body.len());
    out.extend_from_slice(MAGIC_ATT_PLAIN);
    out.extend_from_slice(&body);
    Ok(AttArchive {
        bytes: out,
        checksum,
        entry_count: entries.len(),
        missing,
        att_count,
        att_bytes,
    })
}

fn audit(store: &mut Store, action: &str, account: &[u8; 32]) -> Result<(), ApiError> {
    store
        .apply_module_change(finance::FIN_ID, action, None, Some((*account, [0u8; 32])))
        .map(|_| ())
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

// --- routy a handlerky ---------------------------------------------------------

pub fn router() -> Router<ModuleRouterState> {
    Router::new()
        .route(
            "/m/finance/books/{b}/attachments/backup",
            post(backup_attachments),
        )
        .route(
            "/m/finance/books/{b}/attachments/backup/{id}",
            get(download_attachments_backup),
        )
        // Hex kanál potrebuje väčšie telo (pozri ATT_RESTORE_BODY_LIMIT_BYTES):
        // per-route vrstva, nie DefaultBodyLimit — 413 musí niesť náš kód
        // a náš strop (WI 95).
        .route(
            "/m/finance/books/{b}/attachments/restore",
            post(restore_attachments).layer(axum::middleware::from_fn_with_state(
                ATT_RESTORE_BODY_LIMIT_BYTES,
                crate::api::route_body_limit,
            )),
        )
}

/// `POST /m/finance/books/{b}/attachments/backup` — zbalí bloby príloh
/// knihy do archívu a uloží do knižnice. Práva: **owner | manager**
/// (akcia `attachments_backup`). Odpoveď hlási aj `missing_blobs` (odkazy
/// projekcie, ktorých blob na tomto uzli nie je) — export nikdy nemlčí.
async fn backup_attachments(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    AxPath(book_id): AxPath<String>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let mut store = crate::api::lock(&st.store);
    let who = finance::caller(&store, &headers)?;
    finance::require_manager(&store, &book_id, &who.account, "attachments_backup")?;
    let built = build_att_archive(&store, &st.media_rt, &book_id)?;
    if built.bytes.len() > MAX_ATT_ARCHIVE_BYTES {
        return Err(ApiError::payload_too_large_coded(
            "archív príloh presahuje strop knižnice",
            MAX_ATT_ARCHIVE_BYTES as u64,
        ));
    }
    let archive_id = finance::uuid_v4();
    write_att_archive(&store, &book_id, &archive_id, &built.bytes)?;
    let ts = crate::api::now_secs();
    audit(
        &mut store,
        &format!("attachments_backup:{book_id}:{archive_id}:{ts}"),
        &who.account,
    )?;
    tracing::info!(
        book_id = %book_id,
        archive_id = %archive_id,
        size = built.bytes.len(),
        entries = built.entry_count,
        missing = built.missing.len(),
        "archív príloh vytvorený (WI 101)"
    );
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "archive_id": archive_id,
            "book_id": book_id,
            "checksum": built.checksum,
            "size": built.bytes.len(),
            "entry_count": built.entry_count,
            "format_version": ATT_ARCHIVE_FORMAT_VERSION,
            "attachments_count": built.att_count.to_string(),
            "attachments_bytes": built.att_bytes.to_string(),
            "missing_blobs": built.missing,
        })),
    ))
}

/// `GET /m/finance/books/{b}/attachments/backup/{id}` — stiahnutie archívu
/// (raw bajty). Práva: **owner | manager** (akcia
/// `attachments_backup_download`); každé stiahnutie píše audit.
async fn download_attachments_backup(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    AxPath((book_id, archive_id)): AxPath<(String, String)>,
) -> Result<Response, ApiError> {
    let mut store = crate::api::lock(&st.store);
    let who = finance::caller(&store, &headers)?;
    finance::require_manager(
        &store,
        &book_id,
        &who.account,
        "attachments_backup_download",
    )?;
    let bytes = read_att_archive(&store, &book_id, &archive_id)?;
    let ts = crate::api::now_secs();
    audit(
        &mut store,
        &format!("attachments_backup_download:{book_id}:{archive_id}:{ts}"),
        &who.account,
    )?;
    let resp = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{archive_id}.{ATT_ARCHIVE_EXT}\""),
        )
        .body(Body::from(bytes))
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(resp)
}

/// Telo `POST …/attachments/restore` — archív buď id z knižnice
/// (`archive_id` + `source_book_id`), alebo hex priamo (`archive_hex`).
#[derive(Debug, Deserialize, Default)]
pub struct RestoreAttachmentsRequest {
    #[serde(default)]
    pub archive_id: Option<String>,
    /// Kniha, pod ktorou bol archív uložený (export ho písal pod zdroj).
    #[serde(default)]
    pub source_book_id: Option<String>,
    #[serde(default)]
    pub archive_hex: Option<String>,
}

/// `POST /m/finance/books/{b}/attachments/restore` — vloží bloby archívu
/// do media vrstvy uzla pod **pôvodnými** media id (trieda 3, TTL vypnutý
/// — pozri hlavičku modulu) a vráti presný zoznam príloh, ktoré projekcia
/// knihy `b` očakáva a archív im nedodal. Poradie krokov je viazané:
/// magic → JSON → `format_version` → **checksum adresačnej tabuľky** (celý
/// archív) → per-entry `sha256(content) == adresa` (len blob) → vklad.
/// Chyby: 400 `invalid_archive`, `archive_format_unsupported`,
/// `checksum_mismatch`, `source_book_required`, `invalid_request`;
/// 404 `book_not_found`, `archive_not_found`; 413 `payload_too_large`.
async fn restore_attachments(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    AxPath(book_id): AxPath<String>,
    Json(req): Json<RestoreAttachmentsRequest>,
) -> Result<Json<Value>, ApiError> {
    let mut store = crate::api::lock(&st.store);
    let who = finance::caller(&store, &headers)?;
    // Cieľová kniha musí existovať: jej projekcia je referenčná množina
    // pre zoznam CHÝBAJÚCICH príloh. (Členstvo sa nevyžaduje — hex kanál
    // je právo zakladať, pozri hlavičku modulu.)
    if !finance::is_uuid(&book_id) {
        return Err(ApiError::not_found("kniha neexistuje"));
    }
    if finance::book_row(store.read_conn(), &book_id)?.is_none() {
        return Err(ApiError::coded(
            StatusCode::NOT_FOUND,
            "kniha neexistuje",
            "book_not_found",
        ));
    }
    // (1) zdroj archívu: knižnica (práva zdrojovej knihy, B1 vzor F18p),
    //     alebo hex upload (hociktorý aktívny účet).
    let (blob, archive_ref) = match (&req.archive_id, &req.archive_hex) {
        (Some(id), None) => {
            let src = req.source_book_id.as_deref().ok_or_else(|| {
                ApiError::coded(
                    StatusCode::BAD_REQUEST,
                    "archive_id vyžaduje source_book_id (kde sa archív býva)",
                    "source_book_required",
                )
            })?;
            finance::require_manager(&store, src, &who.account, "attachments_restore_archive")?;
            (read_att_archive(&store, src, id)?, id.clone())
        }
        (None, Some(hex)) => (
            from_hex(hex).ok_or_else(|| {
                ApiError::coded(
                    StatusCode::BAD_REQUEST,
                    "archive_hex nie je platný hex",
                    "invalid_archive",
                )
            })?,
            "inline".to_string(),
        ),
        _ => {
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                "telo musí niesť práve jedno z archive_id / archive_hex",
                "invalid_request",
            ))
        }
    };
    if blob.len() > MAX_ATT_ARCHIVE_BYTES {
        return Err(ApiError::payload_too_large_coded(
            "archív príloh presahuje strop",
            MAX_ATT_ARCHIVE_BYTES as u64,
        ));
    }
    // (2) obálka: magic → JSON → verzia → entries
    if !blob.starts_with(MAGIC_ATT_PLAIN) {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "neznamý formát archívu príloh (chýba magic MYHSN-FINATT-1P)",
            "invalid_archive",
        ));
    }
    let v: Value = serde_json::from_slice(&blob[MAGIC_ATT_PLAIN.len()..]).map_err(|_| {
        ApiError::coded(
            StatusCode::BAD_REQUEST,
            "archív príloh nie je platný JSON",
            "invalid_archive",
        )
    })?;
    let fmt = v.get("format_version").and_then(Value::as_i64).unwrap_or(0);
    if fmt != ATT_ARCHIVE_FORMAT_VERSION {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            format!(
                "archív má format_version {fmt}, binárka pozná len {ATT_ARCHIVE_FORMAT_VERSION}"
            ),
            "archive_format_unsupported",
        ));
    }
    let recs = v
        .get("entries")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            ApiError::coded(
                StatusCode::BAD_REQUEST,
                "archív príloh nemá pole entries",
                "invalid_archive",
            )
        })?;
    // (3) checksum adresačnej tabuľky — mení-li niekto manifest (položku,
    //     poradie, adresu), celý archív padá skôr, než sa niečo zapíše.
    let want = v.get("checksum").and_then(Value::as_str).unwrap_or("");
    let headers_tab: Vec<(String, String, Option<String>)> = recs
        .iter()
        .map(|r| {
            (
                r.get("media_id").and_then(Value::as_str).unwrap_or("").to_string(),
                r.get("sha256").and_then(Value::as_str).unwrap_or("").to_string(),
                r.get("mime").and_then(Value::as_str).map(str::to_string),
            )
        })
        .collect();
    if entries_checksum(&headers_tab) != want {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "checksum archívu príloh nesedí (adresačná tabuľka pozmenená)",
            "checksum_mismatch",
        ));
    }
    // (4) per-entry: obsahový adres rozhoduje o osude jednotlivého blobu.
    let mut restored: usize = 0;
    let mut already_present: usize = 0;
    let mut rejected: Vec<Value> = Vec::new();
    let mut rejected_reason: HashMap<String, String> = HashMap::new();
    for r in recs {
        let media_id = r.get("media_id").and_then(Value::as_str).unwrap_or("");
        let sha_field = r.get("sha256").and_then(Value::as_str).unwrap_or("");
        let mime = r.get("mime").and_then(Value::as_str);
        let data_hex = r.get("data_hex").and_then(Value::as_str).unwrap_or("");
        let reject = |reason: String, rejected: &mut Vec<Value>| {
            rejected.push(json!({ "media_id": media_id, "sha256": sha_field, "error": reason }));
        };
        if !is_media_id(media_id) {
            reject("bad_media_id".to_string(), &mut rejected);
            rejected_reason.insert(media_id.to_string(), "bad_media_id".to_string());
            continue;
        }
        let Some(data) = from_hex(data_hex) else {
            reject("bad_data_hex".to_string(), &mut rejected);
            rejected_reason.insert(media_id.to_string(), "bad_data_hex".to_string());
            continue;
        };
        let size_field = r.get("size").and_then(Value::as_str).and_then(|s| s.parse::<i64>().ok());
        if size_field != Some(data.len() as i64) {
            reject("size_mismatch".to_string(), &mut rejected);
            rejected_reason.insert(media_id.to_string(), "size_mismatch".to_string());
            continue;
        }
        let sha = to_hex(&Sha256::digest(&data));
        if sha != sha_field {
            // mutovaný blob: odmietame LEN tento, ostatné sa obnovia; chyba
            // je hlásená menovite (mlčanie zakázané)
            reject(format!("integrity_mismatch (nájdené {sha})"), &mut rejected);
            rejected_reason.insert(media_id.to_string(), "integrity_mismatch".to_string());
            continue;
        }
        let blake = blake3::hash(&data);
        let existing = store
            .get_media(media_id)
            .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        if let Some(row) = existing {
            if row.hash == *blake.as_bytes() {
                already_present += 1;
                // samoliečba: riadok sedí, ale súbor chýba (pár D-33 sa
                // rozšiel) — dopíšeme ho, idempotentná obnova
                if !att_blob_path(&st.media_rt, media_id).is_file() {
                    let _ = store_att_blob(&st.media_rt, media_id, &data);
                }
            } else {
                // pod tým istým id už sedí iný obsah — neprepisujeme
                reject("media_conflict".to_string(), &mut rejected);
                rejected_reason.insert(media_id.to_string(), "media_conflict".to_string());
            }
            continue;
        }
        if let Err(e) = store_att_blob(&st.media_rt, media_id, &data) {
            reject(format!("blob_write_failed: {e}"), &mut rejected);
            rejected_reason.insert(media_id.to_string(), "blob_write_failed".to_string());
            continue;
        }
        // **M2 review (!110):** `account_id` riadka je účet obnoviteľa, ale
        // prístup k obnovenému blobu na ownershipe NEZÁVISÍ: `GET /media/{id}`
        // (media.rs, `get_media`) kontroluje len formát id a expiráciu —
        // žiadny ownership filter tam ani nikde inde nebýva. Blob je adresný
        // obsah (neuhádnuiteľné id), nie majetok účtu; rovnaká semantika ako
        // pri živých prílohách (attachment_add povýši riadok, ale čítanie
        // stále drží len id+TTL stráž). Nie je to dziara — je to D-33 model.
        let row = MediaRowRaw {
            id: media_id,
            account_id: &who.account,
            size: data.len() as i64,
            hash: blake.as_bytes(),
            created_at: crate::api::now_secs() as i64,
            // D-33: trieda 3 + TTL vypnutý = rovnaké vlastnosti ako
            // povýšený blob pri attachment_add (pozri hlavičku modulu)
            expires_at: i64::MAX,
            class: MEDIA_CLASS_ATTACHMENT,
            mime,
        };
        if let Err(e) = store.insert_media_row_raw(&row) {
            let _ = std::fs::remove_file(att_blob_path(&st.media_rt, media_id));
            reject(format!("insert_failed: {e}"), &mut rejected);
            rejected_reason.insert(media_id.to_string(), "insert_failed".to_string());
            continue;
        }
        restored += 1;
    }
    // (5) zoznam CHÝBAJÚCICH: projekcia cieľovej knihy po obnove − to, čo
    //     uzlo reálne disponuje (riadok v `media` A súbor na disku).
    let rows = att_rows(&store, &book_id)?;
    let mut items: Vec<Value> = Vec::new();
    let mut missing_bytes: i64 = 0;
    for row in rows {
        let media = store
            .get_media(&row.media_id)
            .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        if media.is_some() && att_blob_path(&st.media_rt, &row.media_id).is_file() {
            continue;
        }
        let reason = if media.is_some() {
            "blob_file_missing".to_string()
        } else if let Some(r) = rejected_reason.get(&row.media_id) {
            r.clone()
        } else {
            "not_in_archive".to_string()
        };
        missing_bytes += row.size.max(0);
        items.push(json!({
            "attachment_id": row.attachment_id,
            "tx_id": row.tx_id,
            "media_id": row.media_id,
            "name": row.name,
            "size": row.size.max(0).to_string(),
            "reason": reason,
        }));
    }
    let ts = crate::api::now_secs();
    audit(
        &mut store,
        &format!("attachments_restore:{book_id}:{archive_ref}:{ts}"),
        &who.account,
    )?;
    tracing::info!(
        book_id = %book_id,
        archive = %archive_ref,
        restored,
        already_present,
        rejected = rejected.len(),
        missing = items.len(),
        "obnova príloh (WI 101)"
    );
    Ok(Json(json!({
        "book_id": book_id,
        "archive_id": archive_ref,
        "source_book_id": req.source_book_id,
        "entry_count": recs.len(),
        "restored": restored,
        "already_present": already_present,
        "rejected": rejected,
        "missing_attachments": {
            "attachments_excluded": false,
            "attachments_count": items.len().to_string(),
            "attachments_bytes": missing_bytes.to_string(),
            "items": items,
        },
    })))
}
