//! **F18p (MYHSN-91, D-35):** záloha a obnova knihy financií (on-demand).
//!
//! Záväzné rozhodnutie D-35 + wiki 67: **obnova = rebuild z logu, nie
//! migrácia**. Log (`fin.op` záznamy v ledger kanáli `fin:<book_id>`) je
//! zdroj pravdy; projekčné tabuľky `fin_*` sú čistá funkcia logu. Záloha
//! je preto **archív logu + metádát** (nie dump projekcie) a obnova je
//! **replay logu tou istou deterministickou `apply_op`** do NOVEJ knihy.
//!
//! # Formát archívu (v1)
//!
//! Kanonický JSON (serde_json mapa = BTreeMap → kľúče triedené, pole
//! `records` v poradí `node_seq`) s pevnou štruktúrou:
//!
//! ```json
//! {
//!   "format_version": 1,
//!   "projection_version": 2,
//!   "schema_version": 2,
//!   "book_meta": { …13 stĺpcov fin_book + book_id… },
//!   "record_count": N,
//!   "checksum": "<blake3 nad kanonickým poradím záznamov>",
//!   "records": [ { "seq": 1, "record_hex": "<hex celého Envelope>" }, … ]
//! }
//! ```
//!
//! `checksum` = BLAKE3 nad `b"myhsn-fin-archive-records-v1\n"`, potom pre
//! každý záznam v poradí logu: `node_seq` (8B LE) ‖ raw bajty obálky ‖
//! `\x1e`. **Deterministický výstup — podmienený (D-98/N2):** rovnaký log
//! **a rovnaký stav tabuľky `media`** → byte-identický archív. Archív
//! neobsahuje čas ani náhodu (čas nesie súborový systém a auditný záznam),
//! ale manifestové polia `attachments_*` sa odvodzujú z `media.size` (D-33):
//! pribudnutie blobu alebo jeho expirácia (TTL čistič) medzi dvoma zálohami
//! toho istého logu **mení bajty archívu**, hoci `checksum` pokrýva len log
//! a sedí naďalej. Test `f18p_backup_is_deterministic` drží rovnosť pri
//! rovnakom stave `media`; podmienku drží test
//! `f18p_archive_bytes_change_when_media_changes_n2`.
//!
//! Prílohy (`fin_attachment` → media) **mimo tento rez** — archív obsahuje
//! len log a metadá; entity mimo ledger logu (media) sa nezálohujú
//! (reportované ako CHÝBA, F18g prílohy ešte neexistujú).
//!
//! ## Manifest: aditívne polia D-82 (WI 67)
//!
//! Rozhodnutie riaditeľa (WI 67, pozn. 740/741): **archív v1 ostáva bez
//! príloh, formát sa neláme** — žiadna verzia 2, žiadna migrácia. Manifest
//! preto priberá **aditívne** polia, ktorá to hovoria nahlas:
//!
//! ```json
//!   "attachments_excluded": true,
//!   "attachments_count": "0",
//!   "attachments_bytes": "0"
//! ```
//!
//! Aditivita je záväzná v oboch smeroch:
//! - **starý archív** (bez týchto polí) sa musí načítať a obnoviť bez
//!   chyby — čítajú sa ako `Option`, neverejujú sa, netvrdia nič
//!   (test `f18p_old_archive_without_attachment_fields_still_restores`);
//! - `checksum` archívu pokrýva **len záznamy logu** (`records_checksum`),
//!   nie manifest — preto pridanie polí nemení kontrolný súčet;
//!   determinizmus archívu platí za rovnakého stavu `media` (podmienka
//!   vyššie, D-98/N2).
//!
//! Počty a veľkosti sú **reťazce**, nie JSON čísla (D-68: na drôte nikdy
//! JSON číslo, žiadny float). `attachments_count`/`attachments_bytes`
//! počítajú bloby uzla (tabuľka `media`, D-33), na ktoré log knihy
//! odkazuje — nie sú to konštanty 0. F18g prílohy ešte nie sú v produkte,
//! preto je inventár dnes prázdny; keď prílohy pribudnú, číslo sa samo
//! naplní bez zmeny formátu.
//!
//! **Obnova** vráti `missing_attachments` (rovnaké tri polia), aby klient
//! vedel, čo archív neobsahuje, namiesto toho, aby to mlčala — FE `!46`
//! tak z vety „Nie je to úplná záloha.“ dostane merateľné tvrdenie na
//! drôte. **D-98 (fix-forward N3):** pri obnove sa `attachments_count`/
//! `attachments_bytes` berú z **manifestu obnovovaného archívu**, nie z
//! knižnice `media` uzla, ktorý obnovuje — archív mohol vytvoriť iný uzol
//! a ten má o svojich bloboch pravdu len v manifeste. Starý archív polia
//! nemá: inventár tohto uzla je best-effort fallback a je **hlásený**
//! (`tracing::warn`); obnova starého archívu zlyhať nesmie. Tvar odpovede
//! sa D-98 nemení — žiadne nové kľúče, nič sa nepremenováva.
//!
//! Rovnaký vzor nižšie nesie aj pole `out_of_log_excluded` (WI 495).
//!
//! # Dáta mimo logu operácií — disclosure (WI 495)
//!
//! Niektoré tabuľky knihy **žijú mimo ops logu**, preto v archíve finbak
//! nie sú a vŕtať sa tam nemá: `fin_saved_filter` (uložené filtre
//! transakcií, V25 / WI 351) a `fin_reminder_log` (log vyhodnotených
//! pripomienok, V21 / WI 338). Filter nie je finančný fakt (D-35),
//! `FIN_PROJECTION_VERSION` preň nerastie a rebuild z logu ho nevie
//! obnoviť — sú to používateľské dáta mimo logu, nie chyba v ňom.
//!
//! **Rozhodnutie (WI 495, možnosť b): tieto tabuľky sa do archívu
//! nezachraňujú, ale vynechanie už nie je tiché.** Manifest aj odpoveď
//! obnovy teraz nesú aditívne pole
//!
//! ```json
//!   "out_of_log_excluded": true
//! ```
//!
//! aby klient (FE) vedel povedať používateľovi, že obnova z tohto archívu
//! neprinesie uložené filtre ani log pripomienok — rovnaký vzor ako
//! `attachments_excluded` / `missing_attachments` (D-82), kde uzol už
//! drží doktrínu „obnova povie, čo v archíve nie je".
//!
//! Pole je **konštanta** `true`, nie odvodzený počet: dáta mimo logu
//! nikdy neboli v žiadnom archíve v1 (záznamy archívu sú len obálky
//! `fin.op`), takže je to štruktúrna pravda, nie obsah. Práve to, že je
//! konštanta, chráni deterministický kontrakt: keby sa do archívu počítali
//! riadky z premenlivých tabuľiek, bajty archívu by menil aj samotný
//! zápis filtra pri nezmenenom logu a kontrakt vyššie (rovnaký log +
//! rovnaký stav `media` → byte-identický archív) by platil menej, ako
//! hlási. `checksum` pokrýva len záznamy logu a nemení sa.
//!
//! Aditivita obojmi smermi (vzor D-82): starý archív bez poľa sa načíta aj
//! obnoví — odpoveď obnovy vtedy hlási `true` defaultom (štruktúrna pravda
//! platí aj preň, nie je to odhad). `format_version` ostáva **1**, žiadna
//! migrácia, žiadny druhý kanál. Ak by owner chcel, aby tieto tabuľky po
//! obnove skutočne prežili, je to rozhodnutie o formáte (možnosť a) — mimo
//! rozsah tohto rezu a viazané na rozhodnutie directora.
//!
//! Stráž: `finance_wi495_finbak_disclosure.rs` (manifest aj odpoveď obnovy,
//! starý archív bez poľa, a bajty archívu nezmenené riadkami mimo logu).
//!
//! # Šifrovanie heslom (voliteľné)
//!
//! Kontajner má magic header 16 B:
//! - plaintext:  `MYHSN-FINBAK-1P\n` + JSON archívu
//! - šifrovaný:  `MYHSN-FINBAK-1E\n` + salt(16) + nonce(12) + AES-256-GCM
//!
//! KDF: **argon2id** (Parametre `m=19456 KiB, t=2, p=1` — zhodné s
//! parametrami hesiel účtov v uzli, žiadny nový crate: `argon2` už v
//! strome, AEAD `aes-gcm` pridané, odôvodnenie v `Cargo.toml`). Heslo sa
//! **nikam neloguje** (ani do auditu, ani do tracingu). Zlé heslo →
//! GCM auth zlyhanie → 400 `bad_password`; šifrovaný archív bez hesla →
//! 400 `password_required`.
//!
//! # Umiestnenie súborov
//!
//! Knižnica záloh je **vedľa DB**: `<data_dir>/finance_backups/<book_id>/<archive_id>.finbak`
//! (`data_dir` je adresár súboru `myhsn.db`; zisťuje sa z úložne cez
//! `PRAGMA database_list`, teda bez novej konfigurácie). In-memory úložňa
//! (testy) nemá adresár → 503 `backup_dir_unavailable`. `book_id` je
//! validované UUID; `archive_id` je UUID (ručné zálohy) **alebo** prísny
//! tvar `sched-YYYY-MM-DD` ([`is_sched_archive_id`], WI 353) — obe vetvy
//! uzúko vyčerpávajú povolené komponenty cesty → žiadny path traversal.
//!
//! # Audit
//!
//! Existujúci mechanizmus F17a: `Store::apply_module_change` píše audit
//! `Payload::ModuleChange` (kind 13) do systémového kanála podpísaný
//! uzlom — `by` = účet (kto), čas nesie `ts` v akcii (records nemajú
//! časové pečiatky), detail v `action` (voľný reťazec, precedent `purge`):
//! - `backup:<book_id>:<archive_id>:<ts>`
//! - `backup_download:<book_id>:<archive_id>:<ts>` (povinný pri stiahnutí)
//! - `restore:<source_book_id>:<archive_id>:<new_book_id>:<ts>`
//! Nový druh záznamu sa nepridáva — D-38 (jadro sa neprerába) a kind 13
//! už je modulový audit s voľným `action`.
//!
//! # Obnova: remap id, nie kopírovanie obálok
//!
//! Operácie v logu nesú `book_id` a `op_id` zdrojovej knihy. Priamu
//! repliku obálok do nového kanála aplikovať nemožno: `apply_op` by
//! písal do zdrojovej knihy a `fin_applied_op` (globálne PK `op_id`)
//! by každú operáciu znehodnotil no-opom. Replay preto **derivuje**
//! nové kľúče deterministicky: `book_id` := nová kniha,
//! `op_id` := BLAKE3(new_book_id ‖ old_op_id) → UUID (rovnaký vzor ako
//! `category_uuid` — derivované, nie náhodné). Duplikát `op_id`
//! v archíve sa zmapuje na ten istý derivovaný id → `apply_op`
//! zostáva idempotentný no-op (D-35). Obálky znova podpisuje uzol
//! (`append_node_record_in`) — rovnaký vzor ako REST cesty F18a
//! (F14c precedent: autor logu je operačný kľúč uzla, konanie nesie `by`).
//!
//! # Plánované zálohy a retencia — WI 353 (F18p slice 2)
//!
//! Rozhodnutie riaditeľa (viazané): **deterministické id len pre plánované
//! zálohy `sched-<dátum>`, poradie z dátumu v id, retencia len nad
//! `sched-*`, ručné a najnovšia nikdy, bez confirm, audit každého zmazania.**
//!
//! - `POST …/backup/run` vytvorí archív s id `sched-<YYYY-MM-DD>` (referenčný
//!   deň v tele, default dnešok uzla — vzor `rest_reminders.rs`, **nie**
//!   `rest_plans.rs`, ktorý referenciu odmieta). Druhé volanie v ten istý deň
//!   nevytvorí druhý súbor: id je deterministické a zápis je exkluzívny
//!   ([`write_archive_new`], `create_new`).
//! - **Žiadny časovač v procese** — routu volá cron operátora (rovnaká
//!   doktrína ako `plans/run`, `finance.rs` pri `rest_plans`).
//! - Poradie archívov wynika **z dátumu v id** (ISO je lexikograficky =
//!   chronologicky). `mtime` sa nepoužíva nikde — je nespoľahlivý.
//! - Retencia siaha **len** na `sched-*`; UUID súbory (ručné zálohy
//!   používateľa) sa nemažú nikdy. Najnovšia záloha vôbec sa nemaže nikdy.
//! - Kľúče retencie sú dva, v `fin_setting` cez existujúcu operáciu
//!   `book_setting_set` (žiadna migrácia, žiadny nový `OP_TYPES` záznam):
//!   `backup.keep_daily` = počet najnovších denných `sched` archívov,
//!   `backup.keep_weekly` = navyše ponechaj najnovší `sched` archív z každého
//!   z posledných N ISO týždňov (relatívne k referenčnému dňu behu, aktuálny
//!   týždeň počítaný). `0` = pravidlo je vypnuté; absencia kľúča = `0`.
//!   Parser je [`parse_retention_value`] — vlastní ho **tento modul**, lebo
//!   tento modul retenciu číta (D-37: jeden parser, nie kópia rozsahu).
//! - Každé zmazanie píše audit `backup_delete:<book_id>:<archive_id>:<ts>`
//!   (rovnaký kanál/štýl ako `backup:…`).

use std::path::{Path, PathBuf};

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use argon2::{Algorithm, Argon2, Params, Version};
use axum::body::Body;
use axum::extract::{Path as AxPath, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use myhsn_core::channel::ChannelKind;
use myhsn_core::record::{from_hex, to_hex, Envelope, Payload, RecordKind};

use crate::api::ApiError;
use crate::store::Store;

use super::finance;
use super::ModuleRouterState;

/// Verzia formátu archívu (nie schémy, nie projekcie — tá je vnútri).
pub const ARCHIVE_FORMAT_VERSION: i64 = 1;

/// Magic header plaintext archívu (16 B, presne).
const MAGIC_PLAIN: &[u8; 16] = b"MYHSN-FINBAK-1P\n";
/// Magic header šifrovaného kontajnera (16 B, presne).
const MAGIC_ENC: &[u8; 16] = b"MYHSN-FINBAK-1E\n";
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 12;
/// Strop veľkosti archívu pri obnove (64 MiB — log knihy má per-op strop
/// 64 KiB; archív nad tento strop je podozrivý a odpoveď by rovnako
/// neprešla telom REST).
///
/// **WI 95:** `pub` — 413 z tejto stráže hlási `limit_bytes` a test sa viaže
/// na konštantu, nie na magické číslo v teste.
pub const MAX_ARCHIVE_BYTES: usize = 64 * 1024 * 1024;
/// **WI 95 (MYHSN-91, D-61 (a) upravený):** strop archívu posielaného
/// priamo cez `archive_hex` — 8 MiB. Vymáha sa per-route stropom tela
/// restore routy ([`RESTORE_BODY_LIMIT_BYTES`]), nie v handleri: hex
/// zdvojnásobí objem, takže limitná vrstva vidí 2×8 MiB hex znakov.
/// Archívy nad 8 MiB idú výhradne cez `archive_id` (knižnica), kde
/// `MAX_ARCHIVE_BYTES` (64 MiB) dosiahnuteľný je (cesta neopúšťa disk).
/// Konštanty sú `pub`, lebo testy viažú prah na ne, nie na magické čísla.
pub const MAX_HEX_ARCHIVE_BYTES: usize = 8 * 1024 * 1024;
/// Rezerva nad `2 × MAX_HEX_ARCHIVE_BYTES`: JSON obal teľa
/// (`archive_hex`, `name`, `password`, úvodzovky, čiarky) — reálne
/// desiatky bajtov, rezervujeme 64 KiB.
pub const HEX_BODY_RESERVE_BYTES: usize = 64 * 1024;
/// **Per-route strop HTTP tela** pre `POST /m/finance/books/restore`
/// (WI 95). Vymáhaný vrstvou [`crate::api::route_body_limit`] na tejto
/// routy — tá okrem stropu hlási aj svoj `limit_bytes` v obálke 413;
/// všetky ostatné routy uzla ostávajú na globálnom limite
/// ([`crate::api::GLOBAL_BODY_LIMIT_BYTES`], 2 MiB) — veta je testovaná,
/// nie komentovaná (`tests/finance_hex_body_limit.rs`).
pub const RESTORE_BODY_LIMIT_BYTES: usize = 2 * MAX_HEX_ARCHIVE_BYTES + HEX_BODY_RESERVE_BYTES;
/// Prípona súboru knižnice záloh.
const ARCHIVE_EXT: &str = "finbak";

// --- WI 353: plánované zálohy a retencia -----------------------------------

/// Predpona deterministického id plánovanej zálohy. Id je `sched-<ISO dátum>`
/// a je to **komponent cesty** — preto je jeho tvar validovaný prísne
/// ([`is_sched_archive_id`]), nie voľným prefixovým testom.
pub const SCHED_PREFIX: &str = "sched-";
/// Kľúč retencie v `fin_setting`: koľko najnovších denných `sched` archívov
/// ponechať. `0` = pravidlo je vypnuté; absencia kľúča = `0`.
pub const KEY_BACKUP_KEEP_DAILY: &str = "backup.keep_daily";
/// Kľúč retencie v `fin_setting`: navyše ponechaj najnovší `sched` archív z
/// každého z posledných N ISO týždňov (relatívne k referenčnému dňu behu).
/// `0` = pravidlo je vypnuté; absencia kľúča = `0`.
pub const KEY_BACKUP_KEEP_WEEKLY: &str = "backup.keep_weekly";
/// Strop oboch retenčných kľúčov. Nie je to dekorácia: `keep_daily = 10^9`
/// by bol tichý spôsob, ako si vypnúť mazanie a zároveň si to mýliť s
/// nastavením; rozsah má hornú hranicu rovnako ako ostatní vlastníci
/// `fin_setting` kľúčov (`MAX_REMINDER_DAYS`).
pub const MAX_KEEP: i64 = 1000;
/// Menovitý kód neplatnej retenčnej hodnoty (D-127: vlastná abeceda modulu,
/// nie `reminder_days_invalid`). Rovnaký kód pri zápise aj pri čítaní —
/// parser je jeden (D-37).
pub const CODE_BACKUP_RETENTION_INVALID: &str = "backup_retention_invalid";

/// Prísny povolený tvar id plánovanej zálohy: `sched-YYYY-MM-DD` s kalendárne
/// platným dátumom. **Prísnosť nie je kozmetika** — id je komponent cesty a
/// voľný test (`starts_with("sched-")`) by pustil `sched-../x` do
/// `join()`-u. `is_uuid` sa **nemení**: táto funkcia je druhá, vedľa nej.
pub fn is_sched_archive_id(s: &str) -> bool {
    let Some(rest) = s.strip_prefix(SCHED_PREFIX) else {
        return false;
    };
    // presne 10 bajtov `4-2-2` s pomlčkami — rovnaká abeceda ako
    // `finance_dom::Date::from_iso`, ale tvar triedime aj pred ním, aby
    // `sched-2026-1-1` ani `sched-20260101` nedostali šancu.
    let b = rest.as_bytes();
    if b.len() != 10
        || !b[..4].iter().all(u8::is_ascii_digit)
        || b[4] != b'-'
        || !b[5..7].iter().all(u8::is_ascii_digit)
        || b[7] != b'-'
        || !b[8..].iter().all(u8::is_ascii_digit)
    {
        return false;
    }
    finance_dom::Date::from_iso(rest).is_ok()
}

/// Dátum z id plánovanej zálohy. Volajúci **musí** ísť cez
/// [`is_sched_archive_id`] / [`list_sched_archives`]; panika je hlasná
/// poistka, nie tichý default.
fn sched_date(archive_id: &str) -> finance_dom::Date {
    finance_dom::Date::from_iso(&archive_id[SCHED_PREFIX.len()..])
        .expect("id prešlo is_sched_archive_id — dátum je platný")
}

/// Dní od 1970-01-01 pre civilný dátum (Hinnantov `days_from_civil`) —
/// inverzia k `rest_accounts::iso_from_secs`. Vlastná implementácia je
/// zámer (rovnaký dôvod ako pri `iso_from_secs`: žiadny datetime crate
/// len pre jeden výpočet).
fn days_from_civil(year: i32, month: u8, day: u8) -> i64 {
    let y = if month <= 2 { year - 1 } else { year } as i64;
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719_468
}

/// ISO deň v týždni: 1 = pondelok .. 7 = nedeľa. 1970-01-01 bola štvrtok.
fn iso_weekday(days: i64) -> i64 {
    (days + 3).rem_euclid(7) + 1
}

/// Pondelok ISO týždňa, v ktorom leží `days`. ISO týždeň identifikuje jeho
/// pondelok — bez ISO-roka, lebo groupovanie aj okno «posledných N týždňov»
/// sa počítajú v dňoch a roku v id sa nedôveruje viac, než je nutné.
fn iso_week_start(days: i64) -> i64 {
    days - (iso_weekday(days) - 1)
}

/// Retenčné nastavenie knihy (efektívne hodnoty; absencia kľúča = 0 = vypnuté).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retention {
    pub keep_daily: i64,
    pub keep_weekly: i64,
}

/// **Vlastný parser retencie** (D-37: jeden parser, vlastní ho modul, ktorý
/// retenciu číta — sem, nie do `book_setting`). Oba kľúče zdieľajú rozsah
/// `0..=MAX_KEEP`; `0` znamená, že pravidlo je vypnuté, nie «maž všetko».
pub fn parse_retention_value(key: &str, value: &str) -> Result<i64, String> {
    if key != KEY_BACKUP_KEEP_DAILY && key != KEY_BACKUP_KEEP_WEEKLY {
        return Err(format!(
            "{CODE_BACKUP_RETENTION_INVALID}: kľúč '{key}' nie je kľúč retencie \
             (len {KEY_BACKUP_KEEP_DAILY} a {KEY_BACKUP_KEEP_WEEKLY})"
        ));
    }
    value
        .parse::<i64>()
        .ok()
        .filter(|n| *n >= 0 && *n <= MAX_KEEP)
        .ok_or_else(|| {
            format!(
                "{CODE_BACKUP_RETENTION_INVALID}: kľúč {key} má hodnotu '{value}' — očakávam celé \
                 číslo 0..={MAX_KEEP}; 0 znamená, že pravidlo je vypnuté"
            )
        })
}

/// Prečíta efektívnu retenciu knihy. **Čítanie je ten istý parser ako
/// zápis** ([`parse_retention_value`]) — kniha nemôže mať riadok, ktorý sama
/// nevie prečítať; neplatná uložená hodnota je hlasná, nie tichý default.
pub fn retention_setting(
    conn: &rusqlite::Connection,
    book_id: &str,
) -> Result<Retention, String> {
    let read = |key: &str| -> Result<i64, String> {
        let stored: Option<String> = conn
            .query_row(
                "SELECT value FROM fin_setting WHERE book_id = ?1 AND key = ?2",
                rusqlite::params![book_id, key],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(|e| format!("fin_setting: {e}"))?;
        match stored {
            Some(v) => parse_retention_value(key, &v),
            None => Ok(0),
        }
    };
    Ok(Retention {
        keep_daily: read(KEY_BACKUP_KEEP_DAILY)?,
        keep_weekly: read(KEY_BACKUP_KEEP_WEEKLY)?,
    })
}

/// Id `sched-*` archívov v adresári knihy, **zostupne** triedené (ISO dátum
/// v id je lexikograficky = chronologicky, `mtime` sa nepoužíva nikde).
/// UUID súbory (ručné zálohy) v zozname nie sú — retencia do nich nevidí,
/// takže ich ani nemôže zmazať. Neplatné mená (poškodené súbory) preskočí.
fn list_sched_archives(dir: &Path) -> Vec<String> {
    let suffix = format!(".{ARCHIVE_EXT}");
    let mut ids: Vec<String> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if let Some(id) = name.strip_suffix(suffix.as_str()) {
                if is_sched_archive_id(id) {
                    ids.push(id.to_string());
                }
            }
        }
    }
    ids.sort();
    ids.reverse();
    ids
}

/// Naplánuje zmazanie. `ids` sú `sched` id **klesajúco** (najnovšie prvé).
/// Pravidlá (rozhodnutie riaditeľa, doslova):
/// - najnovšia záloha vôbec sa nemaže **nikdy** (aj keby ležala mimo okien),
/// - denné: ponechaj najnovších `keep_daily`; `0` = vypnuté,
/// - týždenné: navyše ponechaj najnovší archív z každého z posledných
///   `keep_weekly` ISO týždňov relatívne k `reference` (aktuálny týždeň
///   počítaný); `0` = vypnuté.
///
/// Oba kľúče `0` = retencia je vypnutá ako celok — vráti prázdny zoznam.
/// Vráti id na zmazanie, vzostupne triedené (deterministický report).
fn plan_retention(
    ids: &[String],
    reference: &finance_dom::Date,
    keep_daily: i64,
    keep_weekly: i64,
) -> Vec<String> {
    if ids.is_empty() {
        return Vec::new();
    }
    // **oba kľúče `0` = retencia je vypnutá ako celok** (karta: `keep_daily =
    // 0` → žiadne mazanie). Vypnuté pravidlo nemaže pre seba nič; ak nie je
    // zapnuté žiadne, eligible množina je prázdna — nie «všetko mimo
    // najnovšej».
    if keep_daily <= 0 && keep_weekly <= 0 {
        return Vec::new();
    }
    let mut keep = vec![false; ids.len()];
    // najnovšia nikdy — stráž nad pravidlami, nie ich dôsledok: pri
    // referencii v staršom týždni môže byť najnovší archív mimo oboch okien
    keep[0] = true;
    if keep_daily > 0 {
        let n = (keep_daily as usize).min(ids.len());
        for slot in keep.iter_mut().take(n) {
            *slot = true;
        }
    }
    if keep_weekly > 0 {
        let ref_week = iso_week_start(days_from_civil(reference.year, reference.month, reference.day));
        for i in 0..keep_weekly {
            let week = ref_week - 7 * i;
            // `ids` sú klesajúco → prvý nález v týždni je jeho najnovší;
            // ak už je ponechaný iným pravidlom, týždeň satisfied je a
            // druhý archív z toho istého týždňa sa ponechať **nesmie**
            for (idx, id) in ids.iter().enumerate() {
                let d = sched_date(id);
                if iso_week_start(days_from_civil(d.year, d.month, d.day)) == week {
                    keep[idx] = true;
                    break;
                }
            }
        }
    }
    let mut deleted: Vec<String> = ids
        .iter()
        .zip(keep)
        .filter(|(_, k)| !*k)
        .map(|(id, _)| id.clone())
        .collect();
    deleted.sort();
    deleted
}

// --- knižnica záloh ---------------------------------------------------------

/// Koreň knižnice záloh: `<data_dir>/finance_backups` — adresár vedľa
/// súboru `myhsn.db`. Zisťuje sa z otvorenej úložne (`PRAGMA database_list`),
/// takže produkčný uzol ani test nemusia nič konfigurovať.
pub fn backup_root(store: &Store) -> Result<PathBuf, ApiError> {
    let db = store
        .db_file_path()
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| {
            ApiError::coded(
                StatusCode::SERVICE_UNAVAILABLE,
                "úložňa je in-memory — knižnica záloh nie je dostupná",
                "backup_dir_unavailable",
            )
        })?;
    let parent = db.parent().unwrap_or_else(|| Path::new("."));
    Ok(parent.join("finance_backups"))
}

/// Adresár jednej knihy (per-book zámok na cestu: `book_id` je validované
/// UUID, teda bezpečný komponent cesty).
fn book_backup_dir(store: &Store, book_id: &str) -> Result<PathBuf, ApiError> {
    if !finance::is_uuid(book_id) {
        return Err(ApiError::not_found("kniha neexistuje"));
    }
    Ok(backup_root(store)?.join(book_id))
}

/// Cesta k archívu. `archive_id` je buď UUID (ručná záloha), alebo prísny
/// tvar `sched-YYYY-MM-DD` (WI 353) — **druhá vetva je viazaná na regex-
/// prísny test, nie na prefix**: id je komponent cesty a čokoľvek iné
/// (`sched-../x`, `sched-2026-1-1`, `sched-20260101`) končí 404
/// `archive_not_found` skôr, než sa siahne po filesysteme. `is_uuid` sa
/// nemení.
fn archive_path(store: &Store, book_id: &str, archive_id: &str) -> Result<PathBuf, ApiError> {
    if !finance::is_uuid(archive_id) && !is_sched_archive_id(archive_id) {
        return Err(ApiError::coded(
            StatusCode::NOT_FOUND,
            "archív neexistuje",
            "archive_not_found",
        ));
    }
    Ok(book_backup_dir(store, book_id)?.join(format!("{archive_id}.{ARCHIVE_EXT}")))
}

/// Zapíše archív do knižnice. **Pozor:** `fs::write` prepisuje existujúci
/// súbor — pre deterministické `sched-<dátum>` id je to nežiaduce, run cesta
/// preto volá [`write_archive_new`] (exkluzívny zápis).
pub fn write_archive(
    store: &Store,
    book_id: &str,
    archive_id: &str,
    bytes: &[u8],
) -> Result<PathBuf, ApiError> {
    let path = archive_path(store, book_id, archive_id)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("knižnica záloh: {e}"),
            )
        })?;
    }
    std::fs::write(&path, bytes).map_err(|e| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("zápis archívu: {e}"),
        )
    })?;
    Ok(path)
}

/// Zapíše archív **exkluzívne**: existujúci súbor neprepíše
/// (`OpenOptions::create_new`). Run cesta (WI 353) to potrebuje preto, lebo
/// id `sched-<dátum>` je deterministické: dve volania v ten istý deň nesmú
/// vytvoriť dva súbory ani prepísať ten prvý. Vráti `true`, ak súbor
/// vznikol teraz; `false`, ak už existoval (idempotentné druhé volanie).
///
/// **Čo to nerieši ( priznané):** `create_new` je atómová operácia creation,
/// ale zápis bajtov do ňou vytvoreného súboru áno — proces, ktorý zomrie
/// medzi `create_new` a `write_all`, zanechá skrátený súbor. Komplexnejší
/// atomic-write (dočasný súbor + rename) je mimo tento rez; ručná cesta
/// (`write_archive`) má tú istú vlastnosť a mení sa len v samostatnej karte.
pub fn write_archive_new(
    store: &Store,
    book_id: &str,
    archive_id: &str,
    bytes: &[u8],
) -> Result<bool, ApiError> {
    let path = archive_path(store, book_id, archive_id)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("knižnica záloh: {e}"),
            )
        })?;
    }
    let mut file = match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Ok(false),
        Err(e) => {
            return Err(ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("zápis archívu: {e}"),
            ))
        }
    };
    std::io::Write::write_all(&mut file, bytes).map_err(|e| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("zápis archívu: {e}"),
        )
    })?;
    Ok(true)
}

/// Prečíta archív knihy (404 `archive_not_found`).
pub fn read_archive(store: &Store, book_id: &str, archive_id: &str) -> Result<Vec<u8>, ApiError> {
    let path = archive_path(store, book_id, archive_id)?;
    std::fs::read(&path).map_err(|_| {
        ApiError::coded(
            StatusCode::NOT_FOUND,
            "archív neexistuje",
            "archive_not_found",
        )
    })
}

// --- checksum a stavebné kamene archívu -------------------------------------

/// BLAKE3 nad kanonickým poradím záznamov logu (seq 8B LE ‖ raw ‖ `\x1e`).
/// Toto je `checksum` archívu — overuje sa pri obnove **pred** replayom.
fn records_checksum(records: &[(u64, Vec<u8>)]) -> String {
    let mut h = blake3::Hasher::new();
    h.update(b"myhsn-fin-archive-records-v1\n");
    for (seq, raw) in records {
        h.update(&seq.to_le_bytes());
        h.update(raw);
        h.update(b"\x1e");
    }
    h.finalize().to_hex().to_string()
}

/// Záznamy logu knihy v poradiu (`node_epoch`, `node_seq`) — zdroj pravdy
/// (D-35). Ledger kanál je jeden epoch; poradie drží ORDER BY v `channel_log`.
fn book_log(store: &Store, book_id: &str) -> Result<Vec<(u64, Vec<u8>)>, ApiError> {
    let channel = finance::book_channel_id(store.read_conn(), book_id)?.ok_or_else(|| {
        ApiError::coded(StatusCode::NOT_FOUND, "kniha neexistuje", "book_not_found")
    })?;
    Ok(store
        .channel_log(&channel)
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .into_iter()
        .map(|(_epoch, seq, raw)| (seq, raw))
        .collect())
}

// --- inventár príloh (D-82, WI 67) ------------------------------------------

/// Kľúče `data` operácie, v ktorých `fin.op` nesie odkaz na blob uzla
/// (prílohu). Prísny vzor D-25: referencia na blob je **v tele záznamu**,
/// blob žije mimo logu (`media`, D-33) — archív logu ho preto nenesie.
/// F18g (prílohy financií) tieto kľúče prinesie; dnes ich nepíše nik,
/// preto je inventár prázdny. Nie je to konštanta 0: počítá sa z logu.
///
/// **WI 149:** `pub(crate)` nie je kozmetika. Tvarová brána `validate_shape`
/// (`finance/accounts.rs`) berie tento zoznam odtiaľ, aby sa povolené kľúče
/// `txn_create`/`txn_update` a archívový inventár nemohli rozísť. Kľúč, ktorý
/// archív pripúšťa, nesmie tvarová brána odmietnuť — inak uzol odmietne
/// obnoviť archív, ktorý sám vytvoril (testy `finance_backup_f18p`).
pub(crate) const ATTACHMENT_REF_KEYS: &[&str] = &["attachment_id", "attachment_ids", "media_id"];

/// `media.id` je hex 32 náhodných bajtov = 64 hex znakov (D-33).
fn is_media_id(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()) && s == s.to_lowercase()
}

/// Inventár príloh pre archív: koľko blobov uzla log knihy obsahuje a koľko
/// bajtov vážia. Zdroj je **log** (záznamy archívu) a **tabuľka `media`**
/// (veľkosť blobu), nie hádaná konštanta:
/// - id zberáme z `data` operácií pod [`ATTACHMENT_REF_KEYS`] (string alebo
///   pole reťazcov), deduplikujeme (rovnaká príloha vo viacerých op),
/// - veľkosť berieme z `media.size`; blob, ktorý uzol už nemá (expirovaný,
///   D-33 TTL), sa počíta ako príloha s 0 bajtmi — **chýba** totiž dvakrát.
///
/// Vracia `(počet, bajty)`. Volá sa pri zálohe (manifest) a pri obnove len
/// ako **fallback pre starý archív bez manifestových polí** (D-98): ak má
/// archív manifest, čísla odpovede obnovy čítame z neho — `media` tohto
/// uzla nevypovedá o bloboch uzla, ktorý archív vytvoril.
fn attachment_inventory(store: &Store, records: &[(u64, Vec<u8>)]) -> Result<(u64, u64), ApiError> {
    let mut ids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for (_seq, raw) in records {
        // záznam, ktorý nie je fin.op, nemôže niesť prílohu — replay by ho
        // zamietol (`archive_foreign_op`), tu ho len preskočíme
        let Ok(env) = Envelope::decode(raw) else {
            continue;
        };
        let op_text = match env.payload() {
            Ok(Payload::FinOp { op }) => op,
            _ => continue,
        };
        let Ok(v) = serde_json::from_str::<Value>(&op_text) else {
            continue;
        };
        let Some(data) = v.get("data").and_then(Value::as_object) else {
            continue;
        };
        for key in ATTACHMENT_REF_KEYS {
            match data.get(*key) {
                Some(Value::String(s)) if is_media_id(s) => {
                    ids.insert(s.clone());
                }
                Some(Value::Array(arr)) => {
                    for x in arr {
                        if let Some(s) = x.as_str().filter(|s| is_media_id(s)) {
                            ids.insert(s.to_string());
                        }
                    }
                }
                _ => {}
            }
        }
    }
    let mut count: u64 = 0;
    let mut bytes: u64 = 0;
    for id in &ids {
        count += 1;
        let m = store.get_media(id).map_err(|e| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("inventár príloh: {e}"),
            )
        })?;
        if let Some(m) = m {
            bytes += m.size.max(0) as u64;
        }
    }
    Ok((count, bytes))
}

/// Manifestové polia D-82 — jeden zdroj pre archív aj odpoveď obnovy.
/// Reťazce, nie JSON čísla (D-68).
fn missing_attachments_value(count: u64, bytes: u64) -> Value {
    json!({
        "attachments_excluded": true,
        "attachments_count": count.to_string(),
        "attachments_bytes": bytes.to_string(),
    })
}

/// **D-98 (fix-forward N3):** číta `attachments_count`/`attachments_bytes`
/// z manifestu obnovovaného archívu. Polia sú reťazce (D-68); chýbajúce
/// alebo neplatné → `None` = starý archív pred D-82, volajúci použije
/// hlásený fallback. `count` z logu je prenosný (log je v archíve), ale
/// `bytes` z `media` tohto uzla prenosné nie je — na cudzom uzli by N
/// príloh neznámej veľkosti odpovedalo `"0"` („nič netreba siahnuť“),
/// čo je lež. Manifest je jediný zdroj, ktorý cestuje s archívom.
fn manifest_attachment_counts(v: &Value) -> Option<(u64, u64)> {
    let count = v
        .get("attachments_count")
        .and_then(Value::as_str)?
        .parse()
        .ok()?;
    let bytes = v
        .get("attachments_bytes")
        .and_then(Value::as_str)?
        .parse()
        .ok()?;
    Some((count, bytes))
}

/// Postaví plaintext archív (magic + kanonický JSON). Deterministický
/// **pri nezmenenom stave `media`** (D-98/N2): žiadny čas, žiadna náhoda,
/// kľúče JSON triedené (BTreeMap), záznamy v poradí logu — ale inventár
/// príloh číta `media.size`, takže zmena knižnice (pribudnutie blobu alebo
/// TTL expirácia, D-33) medzi dvoma zálohami toho istého logu mení aj
/// bajty archívu; `checksum` logu sa tým nemení.
fn build_archive(store: &Store, book_id: &str) -> Result<(Vec<u8>, String, usize), ApiError> {
    let records = book_log(store, book_id)?;
    let checksum = records_checksum(&records);
    let meta = finance::book_row(store.read_conn(), book_id)?.ok_or_else(|| {
        ApiError::coded(StatusCode::NOT_FOUND, "kniha neexistuje", "book_not_found")
    })?;
    let recs: Vec<Value> = records
        .iter()
        .map(|(seq, raw)| json!({ "seq": seq, "record_hex": to_hex(raw) }))
        .collect();
    // **D-82 (WI 67):** aditívne polia manifestu. Archív v1 **nezmenil
    // formát** — `format_version` ostáva 1 a `checksum` naďalej pokrýva len
    // záznamy logu, nie manifest, takže pridanie polí nemení súčet ani
    // determinizmus. Starý archív bez nich je platný (čítajú sa ako
    // voliteľné), nie verzia 2.
    let (att_count, att_bytes) = attachment_inventory(store, &records)?;
    let archive = json!({
        "format_version": ARCHIVE_FORMAT_VERSION,
        "projection_version": finance::FIN_PROJECTION_VERSION,
        "schema_version": finance::FIN_SCHEMA_VERSION,
        "book_meta": meta,
        "record_count": recs.len(),
        "checksum": checksum,
        "attachments_excluded": true,
        "attachments_count": att_count.to_string(),
        "attachments_bytes": att_bytes.to_string(),
        // **WI 495:** dáta mimo logu (`fin_saved_filter`, `fin_reminder_log`)
        // v archíve nie sú (D-35) — pole je konštanta, hlavička modulu
        // „Dáta mimo logu operácií — disclosure (WI 495)".
        "out_of_log_excluded": true,
        "records": recs,
    });
    let body = serde_json::to_vec(&archive).map_err(|e| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("serializácia archívu: {e}"),
        )
    })?;
    let mut out = Vec::with_capacity(MAGIC_PLAIN.len() + body.len());
    out.extend_from_slice(MAGIC_PLAIN);
    out.extend_from_slice(&body);
    let n = recs.len();
    Ok((out, checksum, n))
}

// --- šifrovanie heslom -------------------------------------------------------

/// KDF: argon2id, parametre zhodné s heslami účtov uzla (m=19456 KiB,
/// t=2, p=1), výstup 32 B = kľúč AES-256-GCM. Heslo nikam neprepisujeme.
fn kdf_key(password: &str, salt: &[u8]) -> Result<[u8; 32], ApiError> {
    let argon = Argon2::new(
        Algorithm::Argon2id,
        Version::V0x13,
        Params::new(19456, 2, 1, Some(32))
            .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?,
    );
    let mut key = [0u8; 32];
    argon
        .hash_password_into(password.as_bytes(), salt, &mut key)
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(key)
}

/// Zabalí archív do šifrovaného kontajnera (salt+nonce z OS RNG — dva
/// šifrované archívy toho istého logu **nie sú** byte-identické, to je
/// správne: determinizmus platí pre plaintext formát).
fn encrypt_archive(plain: &[u8], password: &str) -> Result<Vec<u8>, ApiError> {
    let salt_full = crate::auth::random_32();
    let nonce_full = crate::auth::random_32();
    let salt = &salt_full[..SALT_LEN];
    let nonce_bytes = &nonce_full[..NONCE_LEN];
    let key = kdf_key(password, salt)?;
    let cipher = Aes256Gcm::new_from_slice(&key)
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let ct = cipher
        .encrypt(Nonce::from_slice(nonce_bytes), plain)
        .map_err(|_| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "šifrovanie zlyhalo (dĺžka)".to_string(),
            )
        })?;
    let mut out = Vec::with_capacity(MAGIC_ENC.len() + SALT_LEN + NONCE_LEN + ct.len());
    out.extend_from_slice(MAGIC_ENC);
    out.extend_from_slice(salt);
    out.extend_from_slice(nonce_bytes);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Rozbalí kontajner podľa magic headeru. Zlé heslo = GCM auth zlyhanie →
/// 400 `bad_password` (strojový kód; správa nehovorí nič o obsahu).
fn open_container(blob: &[u8], password: Option<&str>) -> Result<Vec<u8>, ApiError> {
    if blob.len() >= MAGIC_ENC.len() && &blob[..MAGIC_ENC.len()] == MAGIC_ENC {
        let rest = &blob[MAGIC_ENC.len()..];
        if rest.len() < SALT_LEN + NONCE_LEN + 16 {
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                "skrátený šifrovaný archív",
                "invalid_archive",
            ));
        }
        let pw = password.ok_or_else(|| {
            ApiError::coded(
                StatusCode::BAD_REQUEST,
                "archív je šifrovaný — vyžaduje sa heslo",
                "password_required",
            )
        })?;
        let salt = &rest[..SALT_LEN];
        let nonce = &rest[SALT_LEN..SALT_LEN + NONCE_LEN];
        let ct = &rest[SALT_LEN + NONCE_LEN..];
        let key = kdf_key(pw, salt)?;
        let cipher = Aes256Gcm::new_from_slice(&key)
            .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let decrypted = cipher.decrypt(Nonce::from_slice(nonce), ct).map_err(|_| {
            ApiError::coded(
                StatusCode::BAD_REQUEST,
                "heslo sa nezhoduje s archívom",
                "bad_password",
            )
        })?;
        // vnútri šifrovaného kontajnera je PLAIN kontajner (ten istý
        // formát, len zamknutý) — odstrihni jeho magic, JSON nasleduje
        if decrypted.len() >= MAGIC_PLAIN.len() && &decrypted[..MAGIC_PLAIN.len()] == MAGIC_PLAIN {
            Ok(decrypted[MAGIC_PLAIN.len()..].to_vec())
        } else {
            Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                "rozšifrovaný obsah nie je archív (chýba magic header)",
                "invalid_archive",
            ))
        }
    } else if blob.len() >= MAGIC_PLAIN.len() && &blob[..MAGIC_PLAIN.len()] == MAGIC_PLAIN {
        if password.is_some() {
            // heslo zadané, ale archív nie je šifrovaný — nie je chyba,
            // len zbytočnosť; ignorujeme (klient môže posielať heslo
            // uniformne pre všetky archívy)
            tracing::debug!("restore: heslo zadané pre nešifrovaný archív — ignoruje sa");
        }
        Ok(blob[MAGIC_PLAIN.len()..].to_vec())
    } else {
        Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "neznamý formát archívu (chýba magic header MYHSN-FINBAK-1)",
            "invalid_archive",
        ))
    }
}

// --- audit (existujúci mechanizmus F17a, kind 13) ---------------------------

/// Audit cesty F18a: `apply_module_change` s `new_state = None` píše len
/// audit `ModuleChange` do systémového kanála (rovnaký vzor ako `purge`).
/// `action` nesie strojové detaily; čas `ts` je v akcii, lebo záznamy
/// uzla nemajú časovú pečiatku (poradie drží `node_seq`). Heslo sa tu
/// **nikdy** neobjaví.
fn audit(store: &mut Store, action: &str, account: &[u8; 32]) -> Result<(), ApiError> {
    store
        .apply_module_change(finance::FIN_ID, action, None, Some((*account, [0u8; 32])))
        .map(|_| ())
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

// --- routy a handlerky -------------------------------------------------------

pub fn router() -> Router<ModuleRouterState> {
    Router::new()
        .route("/m/finance/books/{b}/backup", post(backup_book))
        // **WI 353 (F18p slice 2):** run plánovanej zálohy — statický úsek
        // `run` vedľa dynamickej `{id}` (matchit 0.8 dáva statickému
        // prednosť, kolízia nenastáva; drží test
        // `wi353_run_ruta_neskonci_v_backup_id`).
        .route("/m/finance/books/{b}/backup/run", post(run_scheduled_backup))
        .route("/m/finance/books/{b}/backup/{id}", get(download_backup))
        // **WI 95 (D-61 (a) upravený):** hex restore potrebuje väčšie
        // telo než zvyšok API. Strop nastavujeme cez
        // `crate::api::route_body_limit`, NIE cez surové
        // `DefaultBodyLimit::max`: táto vrstva okrem stropu prepíše aj
        // `BodyLimitReport`, takže 413 z limitnej vrstvy ide do našej
        // obálky s `code=payload_too_large` a `limit_bytes` = STROP
        // TOUTO ROUTY (~16,5 MiB), nie globálne číslo. Vrstva na
        // MethodRouter platí len pre túto routu, takže
        // `/m/finance/books/{b}/backup*` aj zvyšok uzla ostávajú na
        // globálnom limite (`api::GLOBAL_BODY_LIMIT_BYTES`). Strop je
        // konštanta (`RESTORE_BODY_LIMIT_BYTES`), nie magické číslo.
        .route(
            "/m/finance/books/restore",
            post(restore_book).layer(axum::middleware::from_fn_with_state(
                RESTORE_BODY_LIMIT_BYTES,
                crate::api::route_body_limit,
            )),
        )
}

/// Telo `POST .../backup` — voliteľné heslo pre šifrovaný archív.
#[derive(Debug, Deserialize, Default)]
pub struct BackupRequest {
    #[serde(default)]
    pub password: Option<String>,
}

/// `POST /m/finance/books/{b}/backup` — spustí zálohu: log + metadá do
/// kanonického archívu, voliteľne šifrované heslom, uloží do knižnice
/// vedľa DB. Práva: **owner | manager** (matica §4 — akcia `backup`;
/// member/reader 403 `not_manager`, nečlen 404).
async fn backup_book(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    AxPath(book_id): AxPath<String>,
    body: Option<Json<BackupRequest>>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let mut store = crate::api::lock(&st.store);
    let who = finance::caller(&store, &headers)?;
    finance::require_manager(&store, &book_id, &who.account, "backup")?;

    let (plain, checksum, record_count) = build_archive(&store, &book_id)?;
    let password = body
        .and_then(|Json(r)| r.password)
        .filter(|p| !p.is_empty());
    let stored = if let Some(pw) = password.as_deref() {
        encrypt_archive(&plain, pw)?
    } else {
        plain
    };
    let archive_id = finance::uuid_v4();
    write_archive(&store, &book_id, &archive_id, &stored)?;
    let ts = crate::api::now_secs();
    audit(
        &mut store,
        &format!("backup:{book_id}:{archive_id}:{ts}"),
        &who.account,
    )?;
    tracing::info!(
        book_id = %book_id,
        archive_id = %archive_id,
        size = stored.len(),
        encrypted = password.is_some(),
        "záloha knihy vytvorená (F18p)"
    );
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "archive_id": archive_id,
            "book_id": book_id,
            "checksum": checksum,
            "size": stored.len(),
            "encrypted": password.is_some(),
            "record_count": record_count,
            "format_version": ARCHIVE_FORMAT_VERSION,
            "projection_version": finance::FIN_PROJECTION_VERSION,
        })),
    ))
}

/// `GET /m/finance/books/{b}/backup/{id}` — stiahnutie archívu (raw bajty,
/// `application/octet-stream`). Práva: **owner | manager** (akcia
/// `backup_download`). **Každé stiahnutie píše audit** (kto, kedy, ktorý
/// archív) — povinná podmienka zadania.
async fn download_backup(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    AxPath((book_id, archive_id)): AxPath<(String, String)>,
) -> Result<Response, ApiError> {
    let mut store = crate::api::lock(&st.store);
    let who = finance::caller(&store, &headers)?;
    finance::require_manager(&store, &book_id, &who.account, "backup_download")?;
    let bytes = read_archive(&store, &book_id, &archive_id)?;
    let ts = crate::api::now_secs();
    audit(
        &mut store,
        &format!("backup_download:{book_id}:{archive_id}:{ts}"),
        &who.account,
    )?;
    tracing::info!(
        book_id = %book_id,
        archive_id = %archive_id,
        by = %to_hex(&who.account),
        "archív zálohy stiahnutý (F18p)"
    );
    let resp = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{archive_id}.{ARCHIVE_EXT}\""),
        )
        .body(Body::from(bytes))
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(resp)
}

/// Telo `POST …/backup/run` (WI 353). `deny_unknown_fields` nie je
/// dekorácia (vzor `rest_reminders::RunBody`, WI 149): preklep v kľúči
/// by inak znamenal 200 a presvedčenie klienta, že niečo nastavil.
#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct RunBackupRequest {
    /// Referenčný deň `YYYY-MM-DD`. Voliteľný — bez neho dosadíme dnešok
    /// uzla (jediné miesto, kde sa tu siaha po hodinách). Budúcnosť sa
    /// odmieta. Na rozdiel od `plans/run` tu referencia **prijíma**:
    /// plánovaná záloha je audit riadený dňom a minulý deň je legitímna
    /// dobehnutá dávka cronu operátora (okno mohlo neprebehnúť).
    #[serde(default)]
    pub reference: Option<String>,
}

/// `POST /m/finance/books/{b}/backup/run` — **plánovaná záloha** (WI 353).
///
/// Id archívu je deterministické: `sched-<referenčný dátum>`. Druhé volanie
/// v ten istý deň nevytvorí druhý súbor — report povie `already_exists`.
/// **Žiadny časovač v procese:** routu volá cron operátora uzla (rovnaká
/// doktrína ako `plans/run`). Po vytvorení (alebo zistení, že archív už
/// existuje) beží retencia: maže len `sched-*`, poradie z dátumu v id,
/// najnovšia nikdy, ručné UUID archívy nikdy, každé zmazanie píše audit
/// `backup_delete:<book>:<id>:<ts>`.
///
/// Práva: **owner | manager** (akcia `backup_run`, fail-closed matica).
/// Kódy chýb sú vlastné menovité kódy domény záloh (D-127), nie `reminder_*`:
/// `backup_date_invalid`, `backup_reference_future`.
async fn run_scheduled_backup(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    AxPath(book_id): AxPath<String>,
    finance::rest_accounts::CodedJson(body): finance::rest_accounts::CodedJson<RunBackupRequest>,
) -> Result<Json<Value>, ApiError> {
    let mut store = crate::api::lock(&st.store);
    let who = finance::caller(&store, &headers)?;
    finance::require_manager(&store, &book_id, &who.account, "backup_run")?;

    // Referenčný deň: tvar overí `finance_dom::Date` (rovnaká validácia ako
    // vzor v `rest_reminders`), **abeceda chýb je naša** (D-127).
    let today = finance::rest_accounts::iso_from_secs(crate::api::now_secs() as i64);
    let reference = body.reference.unwrap_or_else(|| today.clone());
    let reference_date = finance_dom::Date::from_iso(&reference).map_err(|_| {
        ApiError::coded(
            StatusCode::BAD_REQUEST,
            format!("reference '{reference}' nie je kalendárne platný deň YYYY-MM-DD"),
            "backup_date_invalid",
        )
    })?;
    if reference > today {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            format!(
                "reference '{reference}' je v budúcnosti — plánovaná záloha sa nedá \
                 vytvoriť pre deň, ktorý ešte nenastal"
            ),
            "backup_reference_future",
        ));
    }

    // Deterministické id: `sched-<ISO dátum>`. Lexikografické poradie id je
    // chronologické — `mtime` sa nepoužíva nikde.
    let archive_id = format!("{SCHED_PREFIX}{reference}");
    let (plain, _checksum, _record_count) = build_archive(&store, &book_id)?;
    let created = write_archive_new(&store, &book_id, &archive_id, &plain)?;
    let ts = crate::api::now_secs();
    if created {
        audit(
            &mut store,
            &format!("backup:{book_id}:{archive_id}:{ts}"),
            &who.account,
        )?;
    }

    // Retencia (rozhodnutie riaditeľa): eligible sú len `sched-*`; UUID
    // súbory sa nemažú nikdy; najnovšia vôbec nikdy; `0` vypína pravidlo.
    let retention = retention_setting(store.read_conn(), &book_id).map_err(|e| {
        ApiError::coded(StatusCode::BAD_REQUEST, e, CODE_BACKUP_RETENTION_INVALID)
    })?;
    let dir = book_backup_dir(&store, &book_id)?;
    let sched_ids = list_sched_archives(&dir);
    let to_delete = plan_retention(
        &sched_ids,
        &reference_date,
        retention.keep_daily,
        retention.keep_weekly,
    );
    let mut deleted: Vec<String> = Vec::new();
    for id in &to_delete {
        let path = archive_path(&store, &book_id, id)?;
        match std::fs::remove_file(&path) {
            Ok(()) => {
                // audit každého zmazania — povinná podmienka rozhodnutia
                audit(
                    &mut store,
                    &format!("backup_delete:{book_id}:{id}:{ts}"),
                    &who.account,
                )?;
                deleted.push(id.clone());
            }
            // súbežné zmazanie (druhý beh cronu) nie je chyba: súbor už nie je
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(ApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("zmazanie archívu: {e}"),
                ))
            }
        }
    }
    tracing::info!(
        book_id = %book_id,
        archive_id = %archive_id,
        created,
        deleted = deleted.len(),
        keep_daily = retention.keep_daily,
        keep_weekly = retention.keep_weekly,
        "plánovaná záloha knihy (WI 353)"
    );
    Ok(Json(json!({
        "book_id": book_id,
        "reference": reference,
        "archive_id": archive_id,
        "created": created,
        "already_exists": !created,
        "deleted": deleted,
        "retention": {
            "keep_daily": retention.keep_daily,
            "keep_weekly": retention.keep_weekly,
        },
    })))
}

/// Telo `POST /m/finance/books/restore` — archív buď id z knižnice
/// (`archive_id` + `source_book_id`), alebo hex priamo (`archive_hex`);
/// voliteľne heslo a meno novej knihy.
#[derive(Debug, Deserialize, Default)]
pub struct RestoreRequest {
    #[serde(default)]
    pub archive_id: Option<String>,
    /// Kniha, pod ktorou bol archív uložený (ceste `…/backup/{id}` patrí).
    #[serde(default)]
    pub source_book_id: Option<String>,
    #[serde(default)]
    pub archive_hex: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
}

/// `POST /m/finance/books/restore` — obnova do **novej** knihy (D-35:
/// replay logu deterministickou `apply_op`, nikdy neprepísať existujúcu).
/// Práva (B1/M2, pozn. 1028): archív z knižnice (`archive_id` +
/// `source_book_id`) vyžaduje **owner | manager** na ZDROJOVEJ knihe
/// (akcia `restore` — archív patrí pod práva zdroja); hex upload
/// (`archive_hex`) je právo zakladať — **hociktorý aktívny účet**
/// (zakladateľ nie je viazaný na členstvo v zdrojovej knihe; členstvo
/// novej knihy pochádza z replayaného logu).
///
/// Kontrolné kroky: magic header → (šifrovaný: heslo) → JSON →
/// `format_version` → `projection_version` nesmie byť novšia ako binárka →
/// **checksum nad záznamami** → replay. Chyby: 400 `invalid_archive`,
/// `password_required`, `bad_password`, `archive_format_unsupported`,
/// `projection_version_too_new`, `checksum_mismatch`, `archive_foreign_op`,
/// 413 `payload_too_large`.
async fn restore_book(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Json(req): Json<RestoreRequest>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let mut store = crate::api::lock(&st.store);
    let who = finance::caller(&store, &headers)?;

    // (1) zdroj archívu: uložený id, alebo hex upload
    let (blob, archive_ref) = match (&req.archive_id, &req.archive_hex) {
        (Some(id), None) => {
            let src = req.source_book_id.as_deref().ok_or_else(|| {
                ApiError::coded(
                    StatusCode::BAD_REQUEST,
                    "archive_id vyžaduje source_book_id (kde sa archív býva)",
                    "source_book_required",
                )
            })?;
            // B1 (M2 re-review, pozn. 1028): archív v knižnici patrí pod
            // práva ZDROJOVEJ knihy — `read_archive` je len `fs::read` a
            // bez tohto stráženia by hociktorý aktívny účet prečítal cudzí
            // archív (dnes 404 len preto, že nepozná `archive_id`).
            // **Manager-úroveň je zámerná:** restore rebuilduje/prepisuje
            // projekciu odvodenú od zdrojového logu — rovnaká správcovská
            // operácia ako `backup`/`backup_download` (matica §4, akcia
            // `restore`). Nečlen 404 `book_not_found`, member/reader 403
            // `not_manager` — ten istý pattern ako `backup_book` (:420).
            finance::require_manager(&store, src, &who.account, "restore")?;
            let bytes = read_archive(&store, src, id)?;
            (bytes, id.clone())
        }
        (None, Some(hex)) => {
            let bytes = from_hex(hex.trim()).ok_or_else(|| {
                ApiError::coded(
                    StatusCode::BAD_REQUEST,
                    "archive_hex nie je platný hex",
                    "invalid_archive",
                )
            })?;
            // referencia pre audit: BLAKE3 nad uploadnutými bajtami
            let id = blake3::hash(&bytes).to_hex().to_string();
            (bytes, id)
        }
        _ => {
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                "telelo musí niesť práve jedno z archive_id / archive_hex",
                "invalid_request",
            ));
        }
    };
    if blob.len() > MAX_ARCHIVE_BYTES {
        // coded forma ako všetky ostatné archívové stráže — M2 (pozn. 1028)
        // chce každú stráž zasiahnuť MENOM kódu; plain-text 413 meno kódu
        // neobsahuje. **WI 95 b3** pridáva druhú polovicu vety: obálka nesie
        // aj `limit_bytes` = strop, ktorý skutočne zasiahol (nie globálny
        // strop tela — táto stráž beží v handleri nad blobom z knižnice).
        return Err(ApiError::payload_too_large_coded(
            format!("archív prevyšuje {MAX_ARCHIVE_BYTES} bajtov"),
            MAX_ARCHIVE_BYTES as u64,
        ));
    }

    // (2) kontajner → plaintext JSON
    let plain = open_container(&blob, req.password.as_deref())?;

    // (3) štruktúra archívu
    let v: Value = serde_json::from_slice(&plain).map_err(|_| {
        ApiError::coded(
            StatusCode::BAD_REQUEST,
            "archív nie je platný JSON",
            "invalid_archive",
        )
    })?;
    let fmt = v.get("format_version").and_then(Value::as_i64);
    if fmt != Some(ARCHIVE_FORMAT_VERSION) {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            format!("formát archívu {fmt:?} nepodporovaný (len {ARCHIVE_FORMAT_VERSION})"),
            "archive_format_unsupported",
        ));
    }
    let proj = v
        .get("projection_version")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if proj > finance::FIN_PROJECTION_VERSION {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            format!(
                "archív je z projekcie v{proj}, táto binárka pozná v{}",
                finance::FIN_PROJECTION_VERSION
            ),
            "projection_version_too_new",
        ));
    }
    let source_book = v
        .get("book_meta")
        .and_then(|m| m.get("book_id"))
        .and_then(Value::as_str)
        .filter(|s| finance::is_uuid(s))
        .ok_or_else(|| {
            ApiError::coded(
                StatusCode::BAD_REQUEST,
                "archív nemá book_meta.book_id (UUID)",
                "invalid_archive",
            )
        })?
        .to_string();
    let source_name = v
        .get("book_meta")
        .and_then(|m| m.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("kniha")
        .to_string();
    let want_checksum = v
        .get("checksum")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let recs = v.get("records").and_then(Value::as_array).ok_or_else(|| {
        ApiError::coded(
            StatusCode::BAD_REQUEST,
            "archív nemá pole records[]",
            "invalid_archive",
        )
    })?;

    // (4) checksum nad kanonickým poradím — PRED replayom (celá škoda
    //     musí byť zamietnutá skôr, než niečo aplikujeme)
    let mut records: Vec<(u64, Vec<u8>)> = Vec::with_capacity(recs.len());
    for r in recs {
        let seq = r.get("seq").and_then(Value::as_u64).ok_or_else(|| {
            ApiError::coded(
                StatusCode::BAD_REQUEST,
                "záznam archívu nemá seq",
                "invalid_archive",
            )
        })?;
        let hex = r.get("record_hex").and_then(Value::as_str).ok_or_else(|| {
            ApiError::coded(
                StatusCode::BAD_REQUEST,
                "záznam archívu nemá record_hex",
                "invalid_archive",
            )
        })?;
        let raw = from_hex(hex).ok_or_else(|| {
            ApiError::coded(
                StatusCode::BAD_REQUEST,
                "record_hex nie je platný hex",
                "invalid_archive",
            )
        })?;
        records.push((seq, raw));
    }
    if records_checksum(&records) != want_checksum {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "checksum archívu nesedí so záznamami (poškodený/upravený archív)",
            "checksum_mismatch",
        ));
    }

    // (5) nová kniha: id od uzla, meno voliteľné (default prípona
    //     „(obnova)“ — existujúcu knihu NIKDY neprepisujeme)
    let new_book_id = finance::uuid_v4();
    let new_name = match req.name.as_deref().map(str::trim) {
        Some(n) if !n.is_empty() && n.chars().count() <= 100 => n.to_string(),
        Some(_) => {
            return Err(ApiError::bad_request(
                "name novej knihy je povinny 1..=100 znakov",
            ));
        }
        None => {
            let mut n = format!("{source_name} (obnova)");
            if n.chars().count() > 100 {
                n = n.chars().take(92).collect();
                n.push_str(" (obnova)");
            }
            n
        }
    };

    // (6) replay: rovnaká deterministická `apply_op` (D-35), obálky znova
    //     podpisuje uzol, kľúče sa derivujú (modulová hlavička: remap)
    let mut replayed = 0usize;
    store
        .transactional(|tx| {
            let ch = Store::create_channel_in(
                tx,
                &format!("{}{new_book_id}", finance::LEDGER_PREFIX),
                ChannelKind::Ledger,
                Some(&who.account),
                true,
            )?;
            for (_seq, raw) in &records {
                let env = Envelope::decode(raw).map_err(not_envelope_err)?;
                if env.kind != RecordKind::FinOp {
                    return Err(finance::sql_err(
                        "archive_foreign_op: archív nesmie niesť iný druh ako fin.op",
                    ));
                }
                let op_text = match env.payload() {
                    Ok(Payload::FinOp { op }) => op,
                    _ => return Err(finance::sql_err("archive_foreign_op: payload nie je FinOp")),
                };
                // **WI 162 (rozhodnutie riaditeľa #1788): Replay režim.**
                // Toto je záznam, ktorý už v logu zdroja bol — archív sa
                // obnovuje presne tak, ako bol prijatý. Stráž
                // `expected_version_conflict` je súčasťou **živého** vstupu
                // (`parse_op`), nie obnovy; keby tu platila, uzol by
                // odmietol obnoviť archív, ktorý sám vytvoril (a nevidíme
                // archívy na uzloch používateľov, takže nemôžeme tvrdiť, že
                // taký archív neexistuje).
                let parsed = finance::parse_op_in(&op_text, finance::ParseMode::Replay)
                    .map_err(|e| finance::sql_err(format!("invalid_archive: {}", e.reason)))?;
                if parsed.book_id != source_book && !mirrored_transfer(&parsed, &source_book) {
                    return Err(finance::sql_err(
                        "archive_foreign_op: operácia patrí inej knihe ako archív deklaruje",
                    ));
                }
                let new_op_json = remap_op(&parsed, &new_book_id, &new_name, &source_book);
                let env_new = Store::append_node_record_in(
                    tx,
                    &ch.id,
                    &Payload::FinOp {
                        op: new_op_json.clone(),
                    },
                )?;
                // Aj tento parse je **Replay** — a nie je to kozmetika:
                // `remap_op` píše `expected_version` do obálky a v `data`
                // mení len `book_create.name` a `to_book_id` zrkadleného
                // cross-book prevodu, takže remapovaná veta historickej
                // operácie má v obálke 1 a v `data` stále 2. Živá stráž by
                // tu operáciu odmietla a obnova by zlyhala na operácii,
                // ktorú uzol sám práve zapísal do nového logu.
                let parsed_new = finance::parse_op_in(&new_op_json, finance::ParseMode::Replay)
                    .map_err(|e| finance::sql_err(e.reason))?;
                finance::apply_op(tx, &parsed_new, &env_new.hash())?;
                replayed += 1;
            }
            Ok(())
        })
        .map_err(|e| match e {
            // chyby replayu, ktoré sú vecnou klientovej strany (poškodený
            // archív prešiel checksumom, ale nesedí mu obsah) → 400
            crate::store::StoreError::ModuleFailure(ref m)
                if m.starts_with("archive_foreign_op") || m.starts_with("invalid_archive") =>
            {
                let code = if m.starts_with("archive_foreign_op") {
                    "archive_foreign_op"
                } else {
                    "invalid_archive"
                };
                ApiError::coded(StatusCode::BAD_REQUEST, m.clone(), code)
            }
            e => finance::store_err(e),
        })?;

    let ts = crate::api::now_secs();
    audit(
        &mut store,
        &format!("restore:{source_book}:{archive_ref}:{new_book_id}:{ts}"),
        &who.account,
    )?;

    let book = finance::book_row(store.read_conn(), &new_book_id)?.ok_or_else(|| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "obnova prebehla, projekcia knihu neobsahuje",
        )
    })?;
    let meta = finance::projection_meta(store.read_conn(), &new_book_id)?;
    let channel = finance::book_channel_id(store.read_conn(), &new_book_id)?;
    tracing::info!(
        source_book = %source_book,
        new_book = %new_book_id,
        archive_ref = %archive_ref,
        replayed,
        "kniha obnovená z archívu (F18p)"
    );
    // **D-98 (fix-forward N3):** obnova povie, čo v archíve **nie je**, a
    // čísla berie z **manifestu obnovovaného archívu** — nie z knižnice
    // tohto uzla. `attachment_inventory` nad týmto uzlom merala dva rôzne
    // časové okamihy naraz: `count` z logu (prenosný — log je v archíve)
    // a `bytes` z `media` uzla, ktorý archív **obnovuje** (neprenosný). Na
    // cudzom uzli nie sú žiadne `media` rows → N príloh neznámej veľkosti
    // by odpovedalo `attachments_bytes: "0"`, čo sa číta ako „nič netreba
    // siahnuť“. Manifest je jediný zdroj, ktorý cestuje s archívom.
    // Starý archív pred D-82 polia nemá: fallback na lokálny inventár je
    // best-effort a **hlásený** (warn), obnova starého archívu zlyhať
    // nesmie (test `f18p_old_archive_without_attachment_fields_still_restores_d82`).
    // Tvar odpovede sa nemení — `missing_attachments` ostáva rovnaká
    // trojica polí, reťazce (D-68).
    let (att_count, att_bytes) = match manifest_attachment_counts(&v) {
        Some(pair) => pair,
        None => {
            tracing::warn!(
                source_book = %source_book,
                archive_ref = %archive_ref,
                "restore: archív nemá platné manifestové polia attachments_count/attachments_bytes \
                 (starý archív pred D-82) — inventár je best-effort z logu a lokálnej knižnice"
            );
            attachment_inventory(&store, &records)?
        }
    };
    // **WI 495:** dáta mimo logu (`fin_saved_filter`, `fin_reminder_log`) v
    // archíve nie sú (D-35) — odpoveď to hlasí aditívnym poľom, rovnaký vzor
    // ako `missing_attachments` vyššie. Pole sa číta z **manifestu obnovovaného
    // archívu** (D-98: manifest je jediný zdroj, ktorý cestuje s archívom);
    // starý archív pole nemá — default `true` nie je odhad, ale štruktúrna
    // pravda: žiadny archív v1 nikdy data mimo logu niesť nemohol (záznamy
    // archívu sú len obálky `fin.op`).
    let out_of_log_excluded = v
        .get("out_of_log_excluded")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "book": book,
            "channel": channel.as_ref().map(|c| to_hex(c)),
            "projection_version": meta.as_ref().map(|m| m.0),
            "checksum": Some(finance::book_checksum(store.read_conn(), &new_book_id)?),
            "checksum_cache_hit": meta.as_ref().map(|m| m.2 == m.0 && !m.1.is_empty()),
            "source_book_id": source_book,
            "archive_id": archive_ref,
            "record_count": records.len(),
            "replayed": replayed,
            "missing_attachments": missing_attachments_value(att_count, att_bytes),
            "out_of_log_excluded": out_of_log_excluded,
        })),
    ))
}

/// Most cez typovanie: `transactional` vracia `StoreError`, `Envelope::decode`
/// `EnvelopeError` — preložíme na `StoreError::NotEnvelope` (replay beží
/// v tx; von ide StoreError a handler ho zmapuje na 400/500).
fn not_envelope_err(e: myhsn_core::record::EnvelopeError) -> crate::store::StoreError {
    crate::store::StoreError::NotEnvelope(e)
}

/// **Cross-book prevod: zrkadlená noha patrí do tohto archívu** (WI 175).
///
/// Tá istá `txn_transfer` žije v ledger kanáli **oboch** kníh (WI 90 —
/// rebuild ktorejkoľvek z nich ju musí nájsť) a jej top-level `book_id` je
/// vždy *zdrojová* kniha. Archív cieľovej knihy B ju teda nesie s
/// `book_id = A`: nie je to operácia „inej knihy“, je to noha tejto knihy,
/// appendnutá do jej kanála zámerne. Bez tohto uznania by archív každej
/// knihy, v ktorej raz prebehol cross-book prevod, bol neobnoviteľný
/// (`archive_foreign_op` 400 skôr, než sa vôbec dostaneme k aplikácii).
///
/// Uznávame ju **len** ak `data.to_book_id` sedí presne na knihu archívu.
/// To je jediná skutočnosť, ktorá odlišuje zrkadlenú nohu tohto archívu od
/// operácie, do ktorej archív právo nemá: rukou písaný archív s cudzím
/// `book_id` *aj* cudzím `to_book_id` sa zamietne presne ako predtým.
/// Žiadne iné povolnenie tu nie je — ostatné typy operácií majú pravidlo
/// bez zmeny.
fn mirrored_transfer(parsed: &finance::FinOp, source_book: &str) -> bool {
    parsed.op_type == "txn_transfer"
        && parsed.data.get("to_book_id").and_then(Value::as_str) == Some(source_book)
}

/// Remap operácie pre replay do novej knihy: `book_id` := nová kniha,
/// `op_id` := derivované UUID z (new_book_id ‖ old_op_id) — deterministické
/// (rovnaký archív + rovnaká nová kniha = rovnaké id; duplikát v archíve
/// sa zmapuje na ten istý id → `apply_op` no-op, D-35 idempotencia).
/// `book_create` nesie meno knihy — prepíšeme ho na meno novej knihy,
/// aby projekcia aj log boli konzistentné (rebuild novej knihy musí
/// vrátiť to isté meno).
///
/// **WI 175:** u zrkadleného cross-book prevodu prepíšeme aj
/// `data.to_book_id`. Top-level `book_id` sa remapuje pri každej operácii;
/// `to_book_id` je druhá polovica tej istej vety a bez remapu by aplikácia
/// hľadala cieľový účet v starej — v tejto databáze neexistujúcej — knihe,
/// cieľová noha by sa nezapísala ani raz a kontrolný súčet obnovenej knihy
/// by sa nezhodoval s live.
fn remap_op(
    parsed: &finance::FinOp,
    new_book_id: &str,
    new_name: &str,
    source_book: &str,
) -> String {
    let mut m = Map::new();
    m.insert(
        "op_id".into(),
        json!(derived_op_id(new_book_id, &parsed.op_id)),
    );
    m.insert("type".into(), json!(parsed.op_type));
    m.insert("book_id".into(), json!(new_book_id));
    m.insert("ts".into(), json!(parsed.ts));
    m.insert("by".into(), json!(parsed.by));
    if let Some(ev) = parsed.expected_version {
        m.insert("expected_version".into(), json!(ev));
    }
    let mut data = parsed.data.clone();
    if parsed.op_type == "book_create" {
        if let Some(obj) = data.as_object_mut() {
            obj.insert("name".into(), json!(new_name));
        }
    }
    if mirrored_transfer(parsed, source_book) {
        if let Some(obj) = data.as_object_mut() {
            obj.insert("to_book_id".into(), json!(new_book_id));
        }
    }
    m.insert("data".into(), data);
    Value::Object(m).to_string()
}

/// Derivované UUID (v5 štýl, BLAKE3) — rovnaký vzor ako `category_uuid`
/// v F18a: deterministické, žiadna náhoda, rebuild je čistá funkcia.
fn derived_op_id(new_book_id: &str, old_op_id: &str) -> String {
    let digest = blake3::hash(format!("{new_book_id}\x1f{old_op_id}").as_bytes());
    let b = digest.as_bytes();
    let mut u = [0u8; 16];
    u.copy_from_slice(&b[..16]);
    u[6] = (u[6] & 0x0f) | 0x50;
    u[8] = (u[8] & 0x3f) | 0x80;
    finance::format_uuid(&u)
}

// --- unit testy modulu -------------------------------------------------------
//
// Sú **vnútri crate**, nie v `tests/`, lebo `Store::create_channel_in` a
// `Store::append_node_record_in` sú `pub(crate)`. Integrný test by si musel
// vypomôcť WS reláciou a meral by prepravu, nie obnovu — tu voláme priamo
// ten istý handler, čo visí na `POST /m/finance/books/restore`.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::ModulesState;
    use axum::http::header::HeaderValue;
    use myhsn_core::modules::Module as _;
    use std::sync::{Arc, Mutex};

    /// **Obnova archívu musí prijať to, čo živá cesta odmieta** (test 2 z
    /// rozhodnutia riaditeľa #1788).
    ///
    /// Archív obsahuje historickú operáciu s konfliktom `expected_version`
    /// (obálka 1, `data` 2) — tú istú fixtúru ako test rebuildu
    /// (`finance::hist_ops_with_expected_version_conflict`), aby sa obnova
    /// nemeirala na inej ukážke. Dôkaz má dve časti:
    /// 1. `restore_book` neskončí `invalid_archive` (pred Replay režimom tu
    ///    spadol — overlené mutáciou),
    /// 2. konfliktná operácia sa v obnovenej knihe **skutočne aplikovala**
    ///    (suma 11.00, verzia riadka 2) — replay ju teda neodignoroval.
    ///
    /// Voláme skutočný handler so skutočnou `Authorization` hlavičkou a
    /// hex telom; archív stavia `build_archive`, teda ten istý kód, čo
    /// zakladá zálohu používateľovi.
    #[tokio::test]
    async fn wi162_restore_prija_archiv_s_konfliktom_expected_version() {
        let mut store = Store::open_in_memory().unwrap();
        store
            .apply_module_migrations(
                finance::FIN_ID,
                finance::FIN_SCHEMA_VERSION,
                &finance::FINANCE.migrations(),
            )
            .unwrap();
        // aktívny účet + relácia: `caller` chce Bearer token, ktorého BLAKE3
        // hash sedí v `sessions`, a účet so `status = 0`
        let acc = store
            .create_account("wi162-obnova", "$argon2id$v=19$m=1,t=1,p=1$x$y", 1_700_000_000)
            .unwrap();
        let token = [9u8; crate::auth::SESSION_TOKEN_LEN];
        let token_hash = crate::auth::hash_session_token(&token);
        store
            .put_session(&token_hash, &acc.id, crate::api::now_secs(), 3_600)
            .unwrap();

        // log knihy s historickou konfliktnou op; aplikujeme ho, lebo archív
        // potrebuje `book_meta` z projekcie (presne ako pri skutočnej zálohe)
        let book_id = finance::uuid_v4();
        let ops = finance::hist_ops_with_expected_version_conflict(&book_id, &to_hex(&acc.id));
        store
            .transactional(|tx| {
                let ch = Store::create_channel_in(
                    tx,
                    &format!("{}{book_id}", finance::LEDGER_PREFIX),
                    ChannelKind::Ledger,
                    Some(&acc.id),
                    true,
                )?;
                for op in &ops {
                    let env = Store::append_node_record_in(
                        tx,
                        &ch.id,
                        &Payload::FinOp { op: op.clone() },
                    )?;
                    let parsed = finance::parse_op_in(op, finance::ParseMode::Replay)
                        .map_err(|e| finance::sql_err(e.reason))?;
                    finance::apply_op(tx, &parsed, &env.hash())?;
                }
                Ok(())
            })
            .unwrap();

        // archív tou istou cestou, akou vzniká záloha používateľa
        let (blob, _sucet, pocet) = build_archive(&store, &book_id).unwrap();
        assert_eq!(pocet, 4, "archív musí niesť všetky štyri operácie");

        // skutočný handler: State + Authorization + hex telo
        let shared: crate::api::SharedStore = Arc::new(Mutex::new(store));
        let st = ModuleRouterState {
            store: shared.clone(),
            modules: ModulesState::default(),
            // WI 101: routy modulu teraz nesú aj media runtime (kanál
            // príloh); testy F18p ho nepoužívajú, ale štruktúra ho vyžaduje
            media_rt: std::sync::Arc::new(crate::media::MediaRuntime::with_dir(
                std::env::temp_dir().join("myhsn-f18p-test-media"),
            )),
        };
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {}", to_hex(&token))).unwrap(),
        );
        let req = RestoreRequest {
            archive_id: None,
            source_book_id: None,
            archive_hex: Some(to_hex(&blob)),
            password: None,
            name: Some("Obnovena kniha".into()),
        };
        let (status, Json(body)) = restore_book(State(st), headers, Json(req))
            .await
            .expect("obnova historickej op s konfliktom nesmie spadnúť na invalid_archive");
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(body["replayed"], json!(4), "replay musí aplikovať všetky operácie");
        assert_eq!(body["record_count"], json!(4), "archív mal štyri záznamy");

        // konfliktná operácia sa v obnovenej knihe **aplikovala**
        let nova = body["book"]["book_id"]
            .as_str()
            .expect("odpoveď musí niesť book.book_id")
            .to_string();
        let (amount, version): (i64, i64) = crate::api::lock(&shared)
            .read_conn()
            .query_row(
                "SELECT amount, version FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
                rusqlite::params![nova.as_str(), finance::HIST_OPS_TX_ID],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            amount, 1100,
            "obnovená kniha musí niesť sumu z historickej op (11.00 = 1100 minor)"
        );
        assert_eq!(version, 2, "verzia riadka musí zodpovedať txn_update");
    }

    /// **Obnova archívu musí prijať aj operáciu s neznámym kľúčom** (test 2
    /// z #1788 aplikovaný na stráž z !75 / WI 149).
    ///
    /// Archív obsahuje historickú `txn_create` s kľúčom `amounte` — tú istú
    /// fixtúru ako test rebuildu (`finance::hist_ops_with_unknown_key`), aby
    /// sa obnova nemeirala na inej ukážke. Dôkaz má dve časti:
    /// 1. `restore_book` neskončí `invalid_archive` (s `reject_unknown_keys`
    ///    v Replay režime by tu spadol — overlené mutáciou),
    /// 2. operácia sa v obnovenej knihe **skutočne aplikovala** (suma 12.00),
    ///    replay ju teda neodignoroval.
    #[tokio::test]
    async fn wi170_restore_prija_archiv_s_neznamym_klucom() {
        let mut store = Store::open_in_memory().unwrap();
        store
            .apply_module_migrations(
                finance::FIN_ID,
                finance::FIN_SCHEMA_VERSION,
                &finance::FINANCE.migrations(),
            )
            .unwrap();
        let acc = store
            .create_account("wi170-obnova", "$argon2id$v=19$m=1,t=1,p=1$x$y", 1_700_000_000)
            .unwrap();
        let token = [8u8; crate::auth::SESSION_TOKEN_LEN];
        let token_hash = crate::auth::hash_session_token(&token);
        store
            .put_session(&token_hash, &acc.id, crate::api::now_secs(), 3_600)
            .unwrap();

        // poistka: archív staviame z operácie, ktorú živá cesta odmieta
        let book_id = finance::uuid_v4();
        let ops = finance::hist_ops_with_unknown_key(&book_id, &to_hex(&acc.id));
        let zivy_err = finance::parse_op(&ops[finance::HIST_UNKNOWN_KEY_OP_INDEX]).unwrap_err();
        assert!(
            zivy_err.reason.starts_with("unknown_field:"),
            "fixtura musí byť neznámy kľúč: {}",
            zivy_err.reason
        );

        store
            .transactional(|tx| {
                let ch = Store::create_channel_in(
                    tx,
                    &format!("{}{book_id}", finance::LEDGER_PREFIX),
                    ChannelKind::Ledger,
                    Some(&acc.id),
                    true,
                )?;
                for op in &ops {
                    let env = Store::append_node_record_in(
                        tx,
                        &ch.id,
                        &Payload::FinOp { op: op.clone() },
                    )?;
                    let parsed = finance::parse_op_in(op, finance::ParseMode::Replay)
                        .map_err(|e| finance::sql_err(e.reason))?;
                    finance::apply_op(tx, &parsed, &env.hash())?;
                }
                Ok(())
            })
            .unwrap();

        let (blob, _sucet, pocet) = build_archive(&store, &book_id).unwrap();
        assert_eq!(pocet, 4, "archív musí niesť všetky štyri operácie");

        let shared: crate::api::SharedStore = Arc::new(Mutex::new(store));
        let st = ModuleRouterState {
            store: shared.clone(),
            modules: ModulesState::default(),
            // WI 101: routy modulu teraz nesú aj media runtime (kanál
            // príloh); testy F18p ho nepoužívajú, ale štruktúra ho vyžaduje
            media_rt: std::sync::Arc::new(crate::media::MediaRuntime::with_dir(
                std::env::temp_dir().join("myhsn-f18p-test-media"),
            )),
        };
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {}", to_hex(&token))).unwrap(),
        );
        let req = RestoreRequest {
            archive_id: None,
            source_book_id: None,
            archive_hex: Some(to_hex(&blob)),
            password: None,
            name: Some("Obnovena kniha 170".into()),
        };
        let (status, Json(body)) = restore_book(State(st), headers, Json(req))
            .await
            .expect("obnova historickej op s neznámym kľúčom nesmie spadnúť na invalid_archive");
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(body["replayed"], json!(4), "replay musí aplikovať všetky operácie");

        let nova = body["book"]["book_id"]
            .as_str()
            .expect("odpoveď musí niesť book.book_id")
            .to_string();
        let amount: i64 = crate::api::lock(&shared)
            .read_conn()
            .query_row(
                "SELECT amount FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
                rusqlite::params![nova.as_str(), finance::HIST_UNKNOWN_KEY_TX_ID],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            amount, 1200,
            "obnovená kniha musí niesť sumu z historickej op (12.00 = 1200 minor)"
        );
    }

    /// **WI 61 rez 2 (MYHSN-85 / F18j):** archív s **historickou
    /// rozpočtovou operáciou** (neznámy kľúč `amunt`) sa obnoví bez chyby a
    /// obnovenej knihe sedí kontrolný súčet so zdrojom. Tá istá operácia
    /// naživo padá s kódom (`unknown_field`) — poistka je vo fixture.
    ///
    /// Druhá strana pravidla #1788: obnova číta archív, ktorý uzol sám
    /// vytvoril. Keby restore uplatnil živú validáciu rozpočtov, uzol by
    /// nedokázal obnoviť vlastnú knihu a používateľ by prišiel o dáta.
    #[tokio::test]
    async fn wi61_restore_prija_archiv_s_hist_rozpctom() {
        let mut store = Store::open_in_memory().unwrap();
        store
            .apply_module_migrations(
                finance::FIN_ID,
                finance::FIN_SCHEMA_VERSION,
                &finance::FINANCE.migrations(),
            )
            .unwrap();
        let acc = store
            .create_account("wi61-obnova", "$argon2id$v=19$m=1,t=1,p=1$x$y", 1_700_000_000)
            .unwrap();
        let token = [9u8; crate::auth::SESSION_TOKEN_LEN];
        let token_hash = crate::auth::hash_session_token(&token);
        store
            .put_session(&token_hash, &acc.id, crate::api::now_secs(), 3_600)
            .unwrap();

        // poistka: archív staviame z operácie, ktorú živá cesta odmieta
        let book_id = finance::uuid_v4();
        let ops = finance::hist_ops_budget_unknown_key(&book_id, &to_hex(&acc.id));
        let zivy_err = finance::parse_op(&ops[finance::HIST_BUDGET_OP_INDEX]).unwrap_err();
        assert!(
            zivy_err.reason.starts_with("unknown_field:"),
            "fixtura musí byť neznámy kľúč: {}",
            zivy_err.reason
        );

        store
            .transactional(|tx| {
                let ch = Store::create_channel_in(
                    tx,
                    &format!("{}{book_id}", finance::LEDGER_PREFIX),
                    ChannelKind::Ledger,
                    Some(&acc.id),
                    true,
                )?;
                for op in &ops {
                    let env = Store::append_node_record_in(
                        tx,
                        &ch.id,
                        &Payload::FinOp { op: op.clone() },
                    )?;
                    let parsed = finance::parse_op_in(op, finance::ParseMode::Replay)
                        .map_err(|e| finance::sql_err(e.reason))?;
                    finance::apply_op(tx, &parsed, &env.hash())?;
                }
                Ok(())
            })
            .unwrap();
        let sucet_zdroj = finance::book_checksum(store.read_conn(), &book_id).unwrap();

        let (blob, _sucet, pocet) = build_archive(&store, &book_id).unwrap();
        assert_eq!(pocet, 3, "archív musí niesť všetky tri operácie");

        let shared: crate::api::SharedStore = Arc::new(Mutex::new(store));
        let st = ModuleRouterState {
            store: shared.clone(),
            modules: ModulesState::default(),
            // WI 101: routy modulu teraz nesú aj media runtime (kanál
            // príloh); testy F18p ho nepoužívajú, ale štruktúra ho vyžaduje
            media_rt: std::sync::Arc::new(crate::media::MediaRuntime::with_dir(
                std::env::temp_dir().join("myhsn-f18p-test-media"),
            )),
        };
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {}", to_hex(&token))).unwrap(),
        );
        let req = RestoreRequest {
            archive_id: None,
            source_book_id: None,
            archive_hex: Some(to_hex(&blob)),
            password: None,
            // rovnaké meno ako zdroj: `remap_op` prepisuje `book_create.name`
            // a kontrolný súčet feeduje aj meno — iné meno by porovnanie
            // súčtov zmazalo (nie je to slabosť testu, je to kontrakt súčtu)
            name: Some("Historicka kniha 61".into()),
        };
        let (status, Json(body)) = restore_book(State(st), headers, Json(req))
            .await
            .expect("obnova historickej rozpočtovej op nesmie spadnúť na invalid_archive");
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(body["replayed"], json!(3), "replay musí aplikovať všetky operácie");

        let nova = body["book"]["book_id"]
            .as_str()
            .expect("odpoveď musí niesť book.book_id")
            .to_string();
        let sucet_obnova = finance::book_checksum(crate::api::lock(&shared).read_conn(), &nova).unwrap();
        assert_eq!(
            sucet_obnova, sucet_zdroj,
            "obnovená kniha s historickými rozpočtovými op musí mať rovnaký kontrolný súčet ako zdroj"
        );
    }

    /// **WI 59 rezu 3 (rozhodnutie #1788 aplikované na plány):** historická
    /// `plan_create` s neznámym kľúčom `amunt` musí prejsť **rebuildom aj
    /// restorem** a kontrolný súčet obnovenej knihy sa musí rovnať zdroju.
    /// Tá istá veta **naživo padne** s kódom `unknown_field` — dôkaz, že
    /// Replay nie je tichá amnézia: živá stráž platí na živej ceste,
    /// minulosť sa neprepisuje. Plán navyše **nemení súčet** (apply je
    /// no-op projekcie, D-35), takže rebuild je merateľne transparentný.
    #[tokio::test]
    async fn wi59_restore_prija_historicky_plan_a_ziva_cesta_padne_s_kodom() {
        let mut store = Store::open_in_memory().unwrap();
        store
            .apply_module_migrations(
                finance::FIN_ID,
                finance::FIN_SCHEMA_VERSION,
                &finance::FINANCE.migrations(),
            )
            .unwrap();
        let acc = store
            .create_account("wi59-obnova-plan", "$argon2id$v=19$m=1,t=1,p=1$x$y", 1_700_000_000)
            .unwrap();
        let token = [7u8; crate::auth::SESSION_TOKEN_LEN];
        let token_hash = crate::auth::hash_session_token(&token);
        store
            .put_session(&token_hash, &acc.id, crate::api::now_secs(), 3_600)
            .unwrap();

        let book_id = finance::uuid_v4();
        let ops = finance::hist_plan_op_with_unknown_key(&book_id, &to_hex(&acc.id));

        // **živá cesta padne s kódom:** tá istá veta, ktorú replay prijme
        let zivy_err = finance::parse_op(&ops[finance::HIST_PLAN_UNKNOWN_KEY_OP_INDEX])
            .unwrap_err();
        assert!(
            zivy_err.reason.starts_with("unknown_field:"),
            "fixtura musí byť neznámy kľúč: {}",
            zivy_err.reason
        );

        // log: append + Replay parse + apply — presne to, čo urobil starý uzol
        store
            .transactional(|tx| {
                let ch = Store::create_channel_in(
                    tx,
                    &format!("{}{book_id}", finance::LEDGER_PREFIX),
                    ChannelKind::Ledger,
                    Some(&acc.id),
                    true,
                )?;
                for op in &ops {
                    let env = Store::append_node_record_in(
                        tx,
                        &ch.id,
                        &Payload::FinOp { op: op.clone() },
                    )?;
                    let parsed = finance::parse_op_in(op, finance::ParseMode::Replay)
                        .map_err(|e| finance::sql_err(e.reason))?;
                    finance::apply_op(tx, &parsed, &env.hash())?;
                }
                Ok(())
            })
            .unwrap();

        // **rebuild:** prehrá historickú plan op bez chyby a súčet je
        // transparentný (plán nemení projekciu — D-35)
        let sucet_zdroja = finance::book_checksum(store.read_conn(), &book_id).unwrap();
        finance::rebuild_projection(&mut store, &book_id).unwrap();
        assert_eq!(
            finance::book_checksum(store.read_conn(), &book_id).unwrap(),
            sucet_zdroja,
            "rebuild s historickou plan op nesmie zmeniť kontrolný súčet"
        );

        let (blob, _sucet_zaznamov, pocet) = build_archive(&store, &book_id).unwrap();
        assert_eq!(pocet, 3, "archív musí niesť všetky tri operácie");

        // **čítacia cesta rezu 3** (sken logu v `ParseMode::Replay`) vidí
        // historickú plan op — nová živá stráž nesmie zahodiť minulosť ani
        // pri čítaní (#1788 platí pre read path rovnako ako pre rebuild)
        let plany_zdroja = finance::plans::scan_active_plans(&store, &book_id).unwrap();
        assert_eq!(plany_zdroja.len(), 1, "historická plan op je aktívny plán");
        assert_eq!(
            plany_zdroja[0].plan_id,
            finance::HIST_PLAN_UNKNOWN_KEY_PLAN_ID,
            "čítací pohľad nesmie historickú op s neznámym kľúčom zahodiť"
        );

        let shared: crate::api::SharedStore = Arc::new(Mutex::new(store));
        let st = ModuleRouterState {
            store: shared.clone(),
            modules: ModulesState::default(),
            // WI 101 (!110): routy modulu nesú aj media runtime (kanál
            // príloh); test WI 59 ho nepoužíva, ale štruktúra ho vyžaduje
            // (f18p vzor) — po rebaze na main aj táto inicializácia
            media_rt: std::sync::Arc::new(crate::media::MediaRuntime::with_dir(
                std::env::temp_dir().join("myhsn-wi59r3-test-media"),
            )),
        };
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {}", to_hex(&token))).unwrap(),
        );
        let req = RestoreRequest {
            archive_id: None,
            source_book_id: None,
            archive_hex: Some(to_hex(&blob)),
            password: None,
            // **rovnaké meno** ako zdroj: checksum projekcie zahŕňa riadok
            // `fin_book` (aj `name`), takže porovnanie je fér (vzor f18p)
            name: Some("Historicka kniha plan 59".into()),
        };
        let (status, Json(body)) = restore_book(State(st), headers, Json(req))
            .await
            .expect("obnova historickej plan op nesmie spadnúť na invalid_archive");
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(
            body["replayed"],
            json!(3),
            "replay musí aplikovať všetky operácie"
        );

        // **kontrolný súčet obnovenej projekcie = súčet zdroja** (f18p
        // vzor: porovnávame projekcie dvoch kníh, nie checksum archívu —
        // ten je BLAKE3 nad záznamami logu, iná veličina)
        let nova = body["book"]["book_id"].as_str().unwrap().to_string();
        let sucet_novej = {
            let g = crate::api::lock(&shared);
            finance::book_checksum(g.read_conn(), &nova).unwrap()
        };
        assert_eq!(
            sucet_novej, sucet_zdroja,
            "súčet obnovenej knihy musí rovnať zdroju (historická plan op nemení projekciu)"
        );

        // plan op **nezmizla**: obnovená kniha má v logu všetky tri operácie
        // (restore remapuje `op_id`, takže dôkaz nie je fixný id — ale počet
        // záznamov kanála; keby replay plan op odmietol, restore by spadol
        // už vyššie na `invalid_archive`)
        let pocet_zaznamov = {
            let g = crate::api::lock(&shared);
            let kanal = finance::book_channel_id(g.read_conn(), &nova)
                .unwrap()
                .expect("obnovená kniha musí mať ledger kanál");
            g.channel_log(&kanal).unwrap().len()
        };
        assert_eq!(
            pocet_zaznamov, 3,
            "log obnovenej knihy musí niesť aj historickú plan op"
        );

        // a čítací pohľad obnovenej knihy plán drží (jeden aktívny fakt)
        let plany_novej = {
            let g = crate::api::lock(&shared);
            finance::plans::scan_active_plans(&g, &nova).unwrap()
        };
        assert_eq!(
            plany_novej.len(),
            1,
            "obnovená kniha musí mať čítateľný plán z historickej op"
        );
    }

    /// **WI 175:** dve knihy a **historický** cross-book prevod — taký, aký
    /// v logoch existuje pred týmto fixom: uzol appendol tú istú
    /// `txn_transfer` do kanála A **aj B**, top-level `book_id` je vždy **A**,
    /// a operácia nenesie kľúče `scale_from`/`scale_to`.
    ///
    /// Fixtúra je v tomto module (nie v integračnom súbore) zámerne:
    /// historickú operáciu **nie je možné** dostať do logu spoza uzla. REST
    /// `NewTransfer` má `deny_unknown_fields` — klient nemôže požiadať o
    /// operáciu bez mieriek, uzol ich dopĺňa sám — a WS `txn_transfer` je
    /// odmietnutá `transfer_ws_unsupported`. Jediná cesta, ako minu skutočne
    /// namerať, je napísať ju priamo do kanála, a `create_channel_in` /
    /// `append_node_record_in` sú `pub(crate)`, teda dostupné len odtiaľto.
    ///
    /// `cudzia` pridá do kanála B navyše **prevod s cudzím knižným id**
    /// (top-level `book_id` aj `data.to_book_id`) — fixtúra pre test, že
    /// uznanie zrkadlenej nohy nie je diera: operácia, ktorá nepatrí ani
    /// zdrojovej knihe archívu, ani knihe archívu, sa zamietne presne ako
    /// predtým.
    ///
    /// Vráti `(store, book_b, tx_to, token)` — archív B si volajúci zostaví
    /// `build_archive`, tou istou cestou, akou vzniká skutočná záloha.
    fn historicke_dve_knihy(
        amount: &str,
        cur_a: &str,
        scale_a: Option<u8>,
        cur_b: &str,
        scale_b: Option<u8>,
        fx: Option<(&str, &str)>,
        cudzia: Option<(&str, &str)>,
    ) -> (Store, String, String, [u8; crate::auth::SESSION_TOKEN_LEN]) {
        let mut store = Store::open_in_memory().unwrap();
        store
            .apply_module_migrations(
                finance::FIN_ID,
                finance::FIN_SCHEMA_VERSION,
                &finance::FINANCE.migrations(),
            )
            .unwrap();
        let acc = store
            .create_account("wi175-historicka", "$argon2id$v=19$m=1,t=1,p=1$x$y", 1_700_000_000)
            .unwrap();
        let token = [7u8; crate::auth::SESSION_TOKEN_LEN];
        let token_hash = crate::auth::hash_session_token(&token);
        store
            .put_session(&token_hash, &acc.id, crate::api::now_secs(), 3_600)
            .unwrap();
        let by = to_hex(&acc.id);
        let book_a = finance::uuid_v4();
        let book_b = finance::uuid_v4();
        let acc_a = "a1a1a1a1-0000-4000-8000-00000000000a";
        let acc_b = "b2b2b2b2-0000-4000-8000-00000000000b";
        let tx_from = "c3c3c3c3-0000-4000-8000-000000000001";
        let tx_to = "d4d4d4d4-0000-4000-8000-000000000002";

        let op = |i: u8, book: &str, t: &str, data: Value| -> String {
            let mut m = Map::new();
            m.insert(
                "op_id".into(),
                json!(format!("f1750000-0000-4000-8000-0000000000{i:02x}")),
            );
            m.insert("type".into(), json!(t));
            m.insert("book_id".into(), json!(book));
            m.insert("ts".into(), json!(1_700_002_000i64 + i as i64));
            m.insert("by".into(), json!(&by));
            m.insert("data".into(), data);
            Value::Object(m).to_string()
        };
        let account = |name: &str, cur: &str, scale: Option<u8>, id: &str| -> Value {
            let mut d = json!({
                "account_id": id,
                "name": name,
                "type": "checking",
                "currency": cur,
            });
            if let Some(sc) = scale {
                d["currency_scale"] = json!(sc);
            }
            d
        };
        // **historická prevodová op:** žiadne `scale_from`/`scale_to` —
        // presne to, čo uzol vytvoril pred WI 175. Kurz a pár mien nesie,
        // lebo tie už F18 vyžadoval.
        let mut transfer = json!({
            "tx_id_from": tx_from,
            "tx_id_to": tx_to,
            "account_id": acc_a,
            "to_book_id": book_b,
            "to_account_id": acc_b,
            "date": "2026-01-05",
            "amount": amount,
        });
        if let Some((rate, pair)) = fx {
            transfer["fx_rate"] = json!(rate);
            transfer["fx_pair"] = json!(pair);
        }

        store
            .transactional(|tx| {
                // `i` je **jednoznačné číslo operácie** (op_id je per-op UUID,
                // nie per-kniha): dve knihy s rovnakými op_id by druhá
                // záložka minula cez `INSERT OR IGNORE INTO fin_applied_op`
                // a aplikácia by ju vôbec neaplikovala.
                for (zaklad, book, nazov, mena, skala, ucet, noha) in [
                    (1u8, book_a.as_str(), "Historicka A", cur_a, scale_a, acc_a, "A"),
                    (3u8, book_b.as_str(), "Historicka B", cur_b, scale_b, acc_b, "B"),
                ] {
                    let ch = Store::create_channel_in(
                        tx,
                        &format!("{}{book}", finance::LEDGER_PREFIX),
                        ChannelKind::Ledger,
                        Some(&acc.id),
                        true,
                    )?;
                    let mut ops = vec![
                        op(zaklad, book, "book_create", json!({"name": nazov, "template": "empty"})),
                        op(
                            zaklad + 1,
                            book,
                            "account_create",
                            account(&format!("Ucet {noha}"), mena, skala, ucet),
                        ),
                    ];
                    // **zrkadlená noha v kanáli B** — top-level `book_id` = A
                    if book == book_b.as_str() {
                        ops.push(op(5, &book_a, "txn_transfer", transfer.clone()));
                        if let Some((kniha_op, kniha_ciel)) = cudzia {
                            // **cudzia prevodová op:** top-level `book_id` ani
                            // `to_book_id` nie je kniha archívu ani jej zdroj —
                            // účty neexistujú, čiže aplikácia z nej napíše nula
                            // riadkov; dôležitá je až pre replay archívu.
                            let mut cudzo = transfer.clone();
                            let obj = cudzo.as_object_mut().unwrap();
                            obj.insert("to_book_id".into(), json!(kniha_ciel));
                            obj.insert("to_account_id".into(), json!("cccccccc-0000-4000-8000-00000000000c"));
                            obj.insert("tx_id_from".into(), json!("e5e5e5e5-0000-4000-8000-00000000000e"));
                            obj.insert("tx_id_to".into(), json!("f6f6f6f6-0000-4000-8000-00000000000f"));
                            ops.push(op(6, kniha_op, "txn_transfer", cudzo));
                        }
                    }
                    for o in ops {
                        let env =
                            Store::append_node_record_in(tx, &ch.id, &Payload::FinOp { op: o.clone() })?;
                        let parsed = finance::parse_op_in(&o, finance::ParseMode::Replay)
                            .map_err(|e| finance::sql_err(e.reason))?;
                        finance::apply_op(tx, &parsed, &env.hash())?;
                    }
                }
                Ok(())
            })
            .unwrap();
        (store, book_b, tx_to.to_string(), token)
    }

    /// Suma nohy v knihe (žiadny riadok → `None`).
    fn sucet_nohy(shared: &crate::api::SharedStore, book: &str, tx: &str) -> Option<i64> {
        crate::api::lock(shared)
            .read_conn()
            .query_row(
                "SELECT amount FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
                rusqlite::params![book, tx],
                |r| r.get(0),
            )
            .ok()
    }

    /// **Historická operácia bez mieriek sa musí dať obnoviť** — fallback na
    /// účetové lookupy funguje presne tam, kde účet v databáze je.
    ///
    /// Archív knihy B s historickým prevodom XTA (mierka 3) → XTA (mierka 5),
    /// bez kurzu. Dôkaz má dve časti:
    /// 1. v **zdrojovej** úložni noha B sedí (`1.500` pri mierke 5 =
    ///    150 000 minor) — aplikácia siahla na mierku cieľového účtu, nie na
    ///    predvoľbu 2,
    /// 2. obnova prejde (nie `archive_foreign_op`, nie `invalid_archive`) a
    ///    noha je v obnovenej knihe **rovnaká** — replay historickej miny má
    ///    to isté číslo ako živá aplikácia (D-35).
    #[tokio::test]
    async fn wi175_obnova_historickeho_prevodu_bez_mieriek_z_fallbacku() {
        let (store, book_b, tx_to, token) =
            historicke_dve_knihy("1.500", "XTA", Some(3), "XTA", Some(5), None, None);
        let shared: crate::api::SharedStore = Arc::new(Mutex::new(store));
        assert_eq!(
            sucet_nohy(&shared, &book_b, &tx_to),
            Some(150_000),
            "noha B v zdrojovej úložni: 1.5 pri mierke 5 = 150 000 minor"
        );
        let (blob, _sucet, pocet) = {
            let guard = crate::api::lock(&shared);
            build_archive(&guard, &book_b).unwrap()
        };
        assert_eq!(pocet, 3, "archív B: book_create, account_create a zrkadlená op");

        let st = ModuleRouterState {
            store: shared.clone(),
            modules: ModulesState::default(),
            // WI 101: routy modulu teraz nesú aj media runtime (kanál
            // príloh); testy F18p ho nepoužívajú, ale štruktúra ho vyžaduje
            media_rt: std::sync::Arc::new(crate::media::MediaRuntime::with_dir(
                std::env::temp_dir().join("myhsn-f18p-test-media"),
            )),
        };
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {}", to_hex(&token))).unwrap(),
        );
        let req = RestoreRequest {
            archive_id: None,
            source_book_id: None,
            archive_hex: Some(to_hex(&blob)),
            password: None,
            name: Some("Historicka B".into()),
        };
        let (status, Json(body)) = restore_book(State(st), headers, Json(req))
            .await
            .expect("obnova historickej prevodovej op nesmie spadnúť na invalid_archive");
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(body["replayed"], json!(3), "replay aplikuje všetky tri operácie");
        let nova = body["book"]["book_id"]
            .as_str()
            .expect("odpoveď musí niesť book.book_id")
            .to_string();
        assert_eq!(
            sucet_nohy(&shared, &nova, &tx_to),
            Some(150_000),
            "obnovená noha B musí mať to isté číslo ako živá aplikácia (D-35)"
        );
    }

    /// **Historická FX operácia bez zdrojovej mierky sa obnoviť nedá a uzol
    /// to povie hlasne** — nevynájde mierku, nenapíše zlú sumu.
    ///
    /// `fx_pair` nesie meny, nie mierky (D-68), a D-35 zakazuje v aplikácii
    /// čítať knižnicu mien. Pri obnove knihy B zdrojový účet (JPY, mierka 0)
    /// v tejto databáze nie je a kľúč `scale_from` historická op nenesie ⇒
    /// suma cieľa sa deterministicky vypočítať nedá. Rozhodnutie 1966:
    /// „pri historických op bez kľúčov padne na súčasný fallback“ — a ten tu
    /// niet čoho chytiť. Dôkaz má tri časti:
    /// 1. v zdrojovej úložni noha B sedí (1 000 JPY → 125 000 minor pri
    ///    mierke 8), lebo tam účet A **je** — fallback funguje,
    /// 2. obnova zlyhá na chybe, ktorá menuje príčinu (chýbajúca mierka),
    /// 3. zlyhanie je **atomické** (D-35): žiadna nová kniha, žiadna
    ///    čiastočne aplikovaná noha.
    #[tokio::test]
    async fn wi175_obnova_historickeho_fx_prevodu_bez_mierky_hlasne_zlyha() {
        let (store, book_b, tx_to, token) = historicke_dve_knihy(
            "1000",
            "JPY",
            None,
            "XTB",
            Some(8),
            Some(("0.00000125", "JPY/XTB")),
            None,
        );
        let shared: crate::api::SharedStore = Arc::new(Mutex::new(store));
        assert_eq!(
            sucet_nohy(&shared, &book_b, &tx_to),
            Some(125_000),
            "živá aplikácia v zdrojovej úložni: 1 000 JPY → 125 000 minor (mierka 8)"
        );
        let (blob, _sucet, pocet) = {
            let guard = crate::api::lock(&shared);
            build_archive(&guard, &book_b).unwrap()
        };
        assert_eq!(pocet, 3);
        let knih_pred = {
            let guard = crate::api::lock(&shared);
            guard
                .read_conn()
                .query_row("SELECT COUNT(*) FROM fin_book", rusqlite::params![], |r| {
                    r.get::<_, i64>(0)
                })
                .unwrap()
        };

        let st = ModuleRouterState {
            store: shared.clone(),
            modules: ModulesState::default(),
            // WI 101: routy modulu teraz nesú aj media runtime (kanál
            // príloh); testy F18p ho nepoužívajú, ale štruktúra ho vyžaduje
            media_rt: std::sync::Arc::new(crate::media::MediaRuntime::with_dir(
                std::env::temp_dir().join("myhsn-f18p-test-media"),
            )),
        };
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {}", to_hex(&token))).unwrap(),
        );
        let req = RestoreRequest {
            archive_id: None,
            source_book_id: None,
            archive_hex: Some(to_hex(&blob)),
            password: None,
            name: Some("Historicka B".into()),
        };
        let err = restore_book(State(st), headers, Json(req))
            .await
            .expect_err("historická FX op bez zdrojovej mierky sa nedá prepočítať");
        // `ApiError` nemá prístup na `message`; `Debug` ho obsahuje a text
        // chyby je to, čo treba pinovať — hlasne menujuca príčina, nie číslo.
        let text = format!("{err:?}");
        assert!(
            text.contains("chýba zdrojová mierka"),
            "chyba musí menuvať príčinu, nie len spadnúť: {text}"
        );
        let guard = crate::api::lock(&shared);
        let knih_po = guard
            .read_conn()
            .query_row("SELECT COUNT(*) FROM fin_book", rusqlite::params![], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap();
        assert_eq!(knih_po, knih_pred, "neplatná obnova nesmie zanechať novú knihu");
        let noh = guard
            .read_conn()
            .query_row(
                "SELECT COUNT(*) FROM fin_transaction WHERE tx_id = ?1",
                rusqlite::params![tx_to.as_str()],
                |r| r.get::<_, i64>(0),
            )
            .unwrap();
        assert_eq!(noh, 1, "rollback nesmie zanechať čiastočne aplikovanú nohu");
    }
    /// **Uznanie zrkadlenej nohy nie je diera (WI 175).** `mirrored_transfer`
    /// uvoľňuje `archive_foreign_op` len pre `txn_transfer`, ktorej
    /// `data.to_book_id` sedí **presne** na knihu archívu. Tento test pinuje
    /// druhú stranu pravidla: prevod v kanáli B, ktorý zrkadlenou nohou tohto
    /// archívu nie je (cudzí top-level `book_id` **aj** cudzí `to_book_id`),
    /// sa zamietne presne ako predtým — aditívne kľúče mieriek neuvoľnia nič,
    /// čo nepatrí do archívu.
    #[tokio::test]
    async fn wi175_cudzi_prevod_v_archive_stale_zamietnuty() {
        let cudzia_kniha = "9d9d9d9d-0000-4000-8000-000000000009";
        let (store, book_b, _tx_to, token) = historicke_dve_knihy(
            "1.500",
            "XTA",
            Some(3),
            "XTA",
            Some(5),
            None,
            Some((cudzia_kniha, cudzia_kniha)),
        );
        let shared: crate::api::SharedStore = Arc::new(Mutex::new(store));
        let (blob, _sucet, pocet) = {
            let guard = crate::api::lock(&shared);
            build_archive(&guard, &book_b).unwrap()
        };
        assert_eq!(
            pocet, 4,
            "archív nesie aj cudziu operáciu — práve tá musí v replayi padnúť"
        );

        let st = ModuleRouterState {
            store: shared.clone(),
            modules: ModulesState::default(),
            // WI 101: routy modulu teraz nesú aj media runtime (kanál
            // príloh); testy F18p ho nepoužívajú, ale štruktúra ho vyžaduje
            media_rt: std::sync::Arc::new(crate::media::MediaRuntime::with_dir(
                std::env::temp_dir().join("myhsn-f18p-test-media"),
            )),
        };
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {}", to_hex(&token))).unwrap(),
        );
        let req = RestoreRequest {
            archive_id: None,
            source_book_id: None,
            archive_hex: Some(to_hex(&blob)),
            password: None,
            name: Some("Historicka B".into()),
        };
        let err = restore_book(State(st), headers, Json(req))
            .await
            .expect_err("cudzia operácia v archíve musí byť zamietnutá");
        let text = format!("{err:?}");
        assert!(
            text.contains("archive_foreign_op"),
            "stráž musí udrieť presne tou istou chybou ako predtým: {text}"
        );
        let guard = crate::api::lock(&shared);
        let knih = guard
            .read_conn()
            .query_row("SELECT COUNT(*) FROM fin_book", rusqlite::params![], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap();
        assert_eq!(knih, 2, "zamietnutý archív nesmie zanechať novú knihu");
    }

    // --- WI 353: unit testy čistých funkcií (plánovanie, tvar id) ----------

    #[test]
    fn wi353_is_sched_archive_id_prisny_tvar() {
        assert!(is_sched_archive_id("sched-2026-12-06"));
        assert!(is_sched_archive_id("sched-2026-01-01"));
        // kalendárna platnosť tiež: tvar `4-2-2` sám o sebe nestačí
        assert!(!is_sched_archive_id("sched-2026-02-30"));
        assert!(!is_sched_archive_id("sched-2026-13-01"));
        //Traversal a voľné tvary — id je komponent cesty
        assert!(!is_sched_archive_id("sched-../x"));
        assert!(!is_sched_archive_id("sched-2026-12-06/.."));
        assert!(!is_sched_archive_id("sched-2026-1-1"));
        assert!(!is_sched_archive_id("sched-20260101"));
        assert!(!is_sched_archive_id("sched-"));
        assert!(!is_sched_archive_id("sched"));
        assert!(!is_sched_archive_id(""));
        assert!(!is_sched_archive_id("2026-12-06"));
        // ani UUID sem nepatrí (druhá vetva je `is_uuid`)
        assert!(!is_sched_archive_id(&finance::uuid_v4()));
    }

    #[test]
    fn wi353_days_from_civil_inverzia_k_iso_from_secs() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2026, 1, 1), 20454);
        // prestupný rok — práve tam ručné počítanie najčastejšie klame
        assert_eq!(days_from_civil(2024, 3, 1) - days_from_civil(2024, 2, 28), 2);
        assert_eq!(days_from_civil(2026, 3, 1) - days_from_civil(2026, 2, 28), 1);
        // 2026-01-04 bola nedeľa, 2026-01-05 pondelok (ISO týždeň 2)
        assert_eq!(iso_weekday(days_from_civil(2026, 1, 4)), 7);
        assert_eq!(iso_weekday(days_from_civil(2026, 1, 5)), 1);
        // pondelok ISO týždňa 2026-W02 je 2026-01-05; nedeľa 2026-01-04
        // patrí do W01, ktorej pondelok je 2025-12-29
        assert_eq!(
            iso_week_start(days_from_civil(2026, 1, 4)),
            days_from_civil(2025, 12, 29)
        );
        assert_eq!(
            iso_week_start(days_from_civil(2026, 1, 5)),
            days_from_civil(2026, 1, 5)
        );
    }

    #[test]
    fn wi353_parse_retention_rozsah_a_vypnutie_nulou() {
        assert_eq!(parse_retention_value(KEY_BACKUP_KEEP_DAILY, "0").unwrap(), 0);
        assert_eq!(parse_retention_value(KEY_BACKUP_KEEP_WEEKLY, "7").unwrap(), 7);
        assert_eq!(parse_retention_value(KEY_BACKUP_KEEP_DAILY, "1000").unwrap(), 1000);
        let e = parse_retention_value(KEY_BACKUP_KEEP_DAILY, "-1").unwrap_err();
        assert!(e.starts_with(CODE_BACKUP_RETENTION_INVALID), "{e}");
        assert!(parse_retention_value(KEY_BACKUP_KEEP_DAILY, "1001").is_err());
        assert!(parse_retention_value(KEY_BACKUP_KEEP_DAILY, "sedem").is_err());
        // cudzí kľúč odmietne tento parser (cudzí kľúč nepatrí do retencie)
        let e = parse_retention_value("reminder.overdue_days", "3").unwrap_err();
        assert!(e.starts_with(CODE_BACKUP_RETENTION_INVALID), "{e}");
    }

    #[test]
    fn wi353_plan_retention_najnovsia_nikdy_a_okna() {
        let ids: Vec<String> = [
            "sched-2026-01-21",
            "sched-2026-01-19",
            "sched-2026-01-14",
            "sched-2026-01-12",
            "sched-2026-01-07",
            "sched-2026-01-05",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let reference = finance_dom::Date::from_iso("2026-01-21").unwrap();

        // obe pravidlá vypnuté → nemaž sa nič
        assert!(plan_retention(&ids, &reference, 0, 0).is_empty());

        // denné: ponechaj 2 najnovšie (21. a 19.), týždenné vypnuté
        let del = plan_retention(&ids, &reference, 2, 0);
        assert_eq!(
            del,
            vec![
                "sched-2026-01-05",
                "sched-2026-01-07",
                "sched-2026-01-12",
                "sched-2026-01-14"
            ]
        );

        // denné 1 + týždenné 3: z W04 (21.,19.) zostáva 21., z W03 (14.,12.)
        // 14., z W02 (07.,05.) 07. — 19., 12., 05. idú preč
        let del = plan_retention(&ids, &reference, 1, 3);
        assert_eq!(
            del,
            vec!["sched-2026-01-05", "sched-2026-01-12", "sched-2026-01-19"]
        );

        // najnovšia mimo okien: referencia v staršom týždni (W01, nedeľa
        // 2026-01-04), najnovší archív 2026-01-05 je v W02 — mimo denného
        // (vypnuté) aj týždenného okna (len W01). Nesmie byť zmazaný.
        let ids2 = vec![
            "sched-2026-01-05".to_string(),
            "sched-2026-01-04".to_string(),
            "sched-2026-01-03".to_string(),
        ];
        let reference2 = finance_dom::Date::from_iso("2026-01-04").unwrap();
        let del = plan_retention(&ids2, &reference2, 0, 1);
        assert_eq!(del, vec!["sched-2026-01-03"]);
    }
}
