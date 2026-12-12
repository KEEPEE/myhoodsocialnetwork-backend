//! Prílohy transakcií (F18g rez 1, MYHSN-82 / WI 58).
//!
//! Karta: „prílohy transakcií ako **ďalšia trieda existujúcej media vrstvy**,
//! kvóta per kniha.“ Príloha teda **nie je nový subsystém**: binárny obsah
//! žije v media vrstve (`crates/node/src/media.rs`, tabuľka `media`, bloby
//! na disku) ako **trieda 3** — popri 0 (pominuteľný chat), 1 (avatar),
//! 2 (obálka). Tento modul drží len to, čo media vrstva o knihe nevie:
//! väzbu `príloha → transakcia`, meno, typ a **kvótu per kniha**.
//!
//! Dve pravdy, dve miesta — a neprekrývajú sa:
//! - `media` (jadro/media vrstva): bajty, hash, veľkosť, trieda, expirácia.
//!   Upload je existujúce `POST /media` (D-24/D-25) — žiadny nový upload
//!   mechanizmus. Blob prichádza ako trieda 0 (pominuteľný) a **operácia ho
//!   povýši na triedu 3** (trvalý, `expires_at = i64::MAX`); tým končí TTL
//!   cleanup a začína život prílohy.
//! - `fin_attachment` (projekcia, táto migrácia V12): väzba na transakciu,
//!   meno, mime, veľkosť pre **kvótu per kniha**. Kvóta sa počíta z
//!   projekcie, nie z `media`, lebo `media.account_id` je účet uploadujúceho
//!   — kvóta knihy musí sčítavať naprieč **účtami všetkých členov**.
//!
//! Zásady, ktoré tento modul stráže (rovnako ako `payees`):
//! - **D-35:** zápis je `fin.op` v ledger kanáli, projekcia v **tej istej
//!   SQLite transakcii**; ID (`attachment_id`, `op_id`) aj čas (`ts`) nesie
//!   operácia; `apply` je čistá deterministická funkcia logu — veľkosť aj
//!   mime berieme z **operácie**, nie z tabuľky `media` (rebuild z logu nesmie
//!   závisieť od toho, či blob medzitým zmizol);
//! - **idempotencia:** `op_id` v `fin_applied_op` (finance.rs) — dvojité
//!   odoslanie tej istej operácie aplikuje projekciu raz; navyše blob je po
//!   prvej aplikácii trieda 3, takže druhá aplikácia *iného* `op_id` nad tým
//!   istým blobom padá na `media_attached` (jeden blob = jedna príloha);
//! - **D-09:** `attachment_remove` je **trash** (`trashed_on = ts`), nikdy
//!   `DELETE` z `fin_attachment` ani zmazanie blobu — retention koša rieši
//!   až ďalší rez (karta), hard delete by zmazal dôkaz z minulosti;
//! - **D-37:** tvar validuje `validate_shape` (WS aj REST tou istou
//!   funkciou), stav a rola `gate` — limity (`attachment_max_bytes`,
//!   `attachment_max_bytes_per_book`) podáva uzol cez `ModuleLimits` (F17b),
//!   modul ich len deklaruje;
//! - **peniaze tu nie sú** (D-35/D-74/D-75): kvóta je v bajtoch, `i64`,
//!   žiadne `f64`.

use super::accounts::{ensure_version, reject_unknown_keys};
use super::{role_allows, FinOp, ModuleOpError, ParseMode, StoreError};
use myhsn_core::modules::ModuleLimits;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

/// Trieda media riadka pre prílohu (media vrstva: 0 chat, 1 avatar,
/// 2 obálka — pridávame **3**, paralelný mechanizmus nepíšeme).
pub const MEDIA_CLASS_ATTACHMENT: i64 = 3;

/// Migrácia **V12**. Rebríček V1..V11 neprepisujeme (D-62: poradie verzií =
/// poradie merge); V12 je voľná a je rezervovaná na WI 58 pred prvým
/// commitom. **D-100: táto migrácia potrebuje OK druhého manažéra pred
/// merge** — hlásime to v MR aj v handoffe. Aditívna: pridáva len novú
/// tabuľku + indexy, žiadny publikovaný formát sa nemení, `media` ani
/// `fin_transaction` sa ALTERom nesahajú.
///
/// Pozn. k D-35: nová tabuľka je **zmena schémy projekcie** — tá sa
/// ne-migruje, ona sa **rebuildne** (`rebuild_projection`); migrácia sem
/// patrí len preto, že tabuľka vôbec musí vzniknúť (prvé nasadenie).
/// Definícia súčtu sa mení (feed `fin_attachment`) → bump
/// `FIN_PROJECTION_VERSION` 9 → 10, cache starých súčtov je neplatná.
pub const MIGRATION_V12: &str = "
CREATE TABLE fin_attachment (
  book_id       TEXT    NOT NULL,
  attachment_id TEXT    NOT NULL,
  tx_id         TEXT    NOT NULL,
  media_id      TEXT    NOT NULL,
  name          TEXT    NOT NULL,
  mime          TEXT    NOT NULL,
  -- veľkosť v bajtoch z OPERÁCIE (nie z `media`): rebuild je čistá funkcia
  -- logu a kvóta per kniha sa počíta odtiaľto, naprieč účtami členov knihy.
  size          INTEGER NOT NULL,
  -- D-36: remove je trash, nie hard delete. Riadok zostáva, blob zostáva.
  trashed_on    INTEGER,
  created_at    INTEGER NOT NULL,
  created_by    TEXT    NOT NULL,
  version       INTEGER NOT NULL DEFAULT 1,
  PRIMARY KEY (book_id, attachment_id)
) STRICT;
CREATE INDEX fin_attachment_tx ON fin_attachment (book_id, tx_id);
-- poradie presne podľa zoznamu (created_at DESC, attachment_id DESC) —
-- keyset stránkovanie ide po indexe, žiadny OFFSET (spike F18.0).
CREATE INDEX fin_attachment_list ON fin_attachment (book_id, created_at DESC, attachment_id DESC);
";

pub const ATTACHMENT_OP_TYPES: [&str; 2] = ["attachment_add", "attachment_remove"];

pub fn is_attachment_op(op_type: &str) -> bool {
    ATTACHMENT_OP_TYPES.contains(&op_type)
}

/// Kľúče limitov (F17b): uzol ich číta z TOML/override a **podáva** ich
/// bráne; modul ich len deklaruje. `attachment_max_bytes` je strop jedného
/// blobu pri viazaní, `attachment_max_bytes_per_book` je kvóta knihy —
/// sčítava naprieč účtami (nie per účet, to je kvóta media vrstvy pre
/// triedu 0).
pub const LIMIT_MAX_BYTES: &str = "attachment_max_bytes";
pub const LIMIT_MAX_BYTES_PER_BOOK: &str = "attachment_max_bytes_per_book";

/// Výchozí strop jedného blobu: 8 MiB (zhodný s media vrstvou — upload
/// prešiel `max_upload_bytes`, viazanie nesmie byť lacnejšie).
pub const DEFAULT_ATTACHMENT_MAX_BYTES: i64 = 8 * 1024 * 1024;
/// Výchozí kvóta knihy: 200 MiB (rovnaká rádová hodnota ako kvóta účtu v
/// media vrstve, ale **per kniha**).
pub const DEFAULT_ATTACHMENT_MAX_BYTES_PER_BOOK: i64 = 200 * 1024 * 1024;

const MAX_NAME: usize = 255;
const MAX_MIME: usize = 127;

fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// UUID v4 (lowercase) — rovnaké pravidlo ako `is_uuid` na vrchole
/// `parse_op`; tu ho opakujeme len preto, aby `validate_shape` dokázala
/// odpovedať sama o sebe (D-37: tvar nezávisí od toho, kto ju volal).
fn is_uuid_v4(s: &str) -> bool {
    s.len() == 36
        && [8, 13, 18, 23].iter().all(|i| s.as_bytes()[*i] == b'-')
        && s.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => true,
            14 => b == b'4',
            19 => matches!(b, b'8'..=b'b'), // variant 10xx: 8|9|a|b
            _ => b.is_ascii_hexdigit(),
        })
}

// --- validácia tvaru (WS aj REST, D-37) ------------------------------------

/// `mode` (WI 170, rozhodnutie riaditeľa #1788): stráž neznámych kľúčov
/// platí len v [`ParseMode::Live`]. Archív aj log sa hrajú tak, ako boli
/// prijaté — dôvod v [`reject_unknown_keys`].
pub fn validate_shape(
    op_type: &str,
    data: &Value,
    mode: ParseMode,
) -> Result<(), ModuleOpError> {
    match op_type {
        "attachment_add" => {
            let id = data
                .get("attachment_id")
                .and_then(Value::as_str)
                .ok_or_else(|| ModuleOpError::new("attachment_id: ocakavam UUID retazec"))?;
            if !is_uuid_v4(id) {
                return Err(ModuleOpError::new("attachment_id: musi byt UUID v4 (lowercase)"));
            }
            let tx = data
                .get("tx_id")
                .and_then(Value::as_str)
                .ok_or_else(|| ModuleOpError::new("tx_id: ocakavam UUID retazec"))?;
            // **WI 354 (F19c):** `tx_id` pripúšťa UUID ľubovoľnej **verzie** —
            // transakcie importované z MMEX niesajú deterministické id v tvare
            // verzie 5 (`mmex_import::derived_uuid`) a stráž tvaru ich nesmie
            // odmietnuť (existenciu transakcie v knihe aj koš stráži až brána
            // `tx_not_found`/`tx_trashed`; verzný nibbel id nie je semantický).
            // Rovnaká kontrola ako v ostatných doménach (`accounts::req_uuid`
            // → `is_uuid`). `attachment_id` ostáva prísne v4 — uzol ho buď
            // generuje náhodne (REST), alebo derivuje v tvare v4
            // (`mmex_import::derived_uuid_v4`, import ZIP príloh).
            if !super::is_uuid(tx) {
                return Err(ModuleOpError::new("tx_id: musi byt UUID (lowercase)"));
            }
            let media = data
                .get("media_id")
                .and_then(Value::as_str)
                .ok_or_else(|| ModuleOpError::new("media_id: ocakavam hex 64 znakov (media.id)"))?;
            if !is_hex64(media) {
                return Err(ModuleOpError::new("media_id: musi byt hex 64 znakov (media.id)"));
            }
            valid_attachment_name(data, "name")?;
            mime_of(data)?;
            let size = data
                .get("size")
                .and_then(Value::as_i64)
                .ok_or_else(|| ModuleOpError::new("size: ocakavam cele cislo v bajtoch"))?;
            if size <= 0 || size > i64::from(u32::MAX) {
                return Err(ModuleOpError::new(
                    "size: musi byt kladne cislo do 4 GiB (bajty, i64 — nie plovuce cislo)",
                ));
            }
            // **WI 354 (F19c):** `batch_id` je aditívny kľúč identity
            // importnej dávky (WI 300) — pripúšťa ho len write-knižnica
            // `mmex_import::import_mmb`, ktorá ho vracia do `data` každej
            // operácie svojej dávky (import MMEX príloh v ZIP ich má tiež).
            // Rovnaký dôvod ako u ostatných importovateľných typov
            // (`accounts.rs` TXN_CREATE_KEYS): bez neho by `reject_unknown_keys`
            // (Live) odmietol operáciu, ktorú uzol sám appendol pri commite.
            // REST DTO (`NewAttachment`) kľúč nepozná — klienti ho nesmú
            // posielať; v `ParseMode::Replay` sa neznáme kľúče ignorujú, takže
            // staré logy bez neho sa replaynú bez zmeny.
            reject_unknown_keys(
                data,
                &["attachment_id", "tx_id", "media_id", "name", "mime", "size", "batch_id"],
                mode,
            )?;
            Ok(())
        }
        "attachment_remove" => {
            let id = data
                .get("attachment_id")
                .and_then(Value::as_str)
                .ok_or_else(|| ModuleOpError::new("attachment_id: ocakavam UUID retazec"))?;
            if !is_uuid_v4(id) {
                return Err(ModuleOpError::new("attachment_id: musi byt UUID v4 (lowercase)"));
            }
            reject_unknown_keys(data, &["attachment_id"], mode)?;
            Ok(())
        }
        _ => Ok(()),
    }
}

/// **WI 532:** `pub(super)` — bločky k výdavkom (`expense_attachments`)
/// validujú meno/mime **tou istou funkciou**; druhá kópia pravidiel tvaru
/// by sa raz rozšla s touto (D-37). **WI 445:** meno `valid_attachment_name`
/// (iný význam ako zdieľaný `fields::name_of` — stráž
/// `wi445_helpers_only_in_fields_guard` drží jedno meno = jeden význam).
pub(super) fn valid_attachment_name(data: &Value, key: &str) -> Result<String, ModuleOpError> {
    let Some(Value::String(s)) = data.get(key) else {
        return Err(ModuleOpError::new(format!(
            "attachment_name: {key} je povinny neprazdny retazec"
        )));
    };
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_NAME {
        return Err(ModuleOpError::new(format!(
            "attachment_name: {key} musi byt 1..{MAX_NAME} znakov"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(ModuleOpError::new(
            "attachment_name: nazov nesmie obsahovat riadiace znaky",
        ));
    }
    Ok(trimmed.to_string())
}

/// `mime` je voliteľné: absent/NULL → `application/octet-stream` (rovnaký
/// fallback ako `GET /media/{id}` pri riadku bez `mime`). Hodnota musí mať
/// tvar `type/subtype` bez riadiacich znakov — `GET /media` ho posiela ako
/// header a nelegálny typ by rozbil odpoveď.
/// **WI 532:** `pub(super)` — zdieľaný s `expense_attachments` (D-37).
pub(super) fn mime_of(data: &Value) -> Result<String, ModuleOpError> {
    match data.get("mime") {
        None | Some(Value::Null) => Ok("application/octet-stream".to_string()),
        Some(Value::String(s)) => {
            let s = s.trim();
            let slash = s.find('/');
            let ok = !s.is_empty()
                && s.len() <= MAX_MIME
                && s.bytes().all(|b| b.is_ascii_graphic())
                && !s.contains(char::is_whitespace)
                && slash.is_some_and(|i| i > 0 && i + 1 < s.len());
            if !ok {
                return Err(ModuleOpError::new(
                    "attachment_mime: ocakavam tvar type/subtype (max 127 znakov, bez medzier)",
                ));
            }
            Ok(s.to_string())
        }
        Some(_) => Err(ModuleOpError::new("attachment_mime: musi byt retazec")),
    }
}

// --- kvóta per kniha --------------------------------------------------------

/// Súčet bajtov **nekošových** príloh knihy. Sčítava naprieč **účtami**:
/// `fin_attachment` nemá stĺpec `account_id` — kvótu počítame za knihu,
/// nie za uploadujúci účet. To je rozdiel oproti kvóte media vrstvy
/// (`active_media_bytes`, per účet, len trieda 0) a presne to karta žiada.
///
/// **WI 532 (D-100 #6414):** kvóta per kniha je **zdieľaná** medzi blokmi
/// transakcií a bločkmi výdavkov — obe sú media trieda 3 a kvóta meria
/// úložisko knihy, nie rodinu tabuliek. Jedina definícia (D-37): brány
/// oboch rodín volajú túto funkciu; druhý sčítač by sa raz rozšiel s prvým.
pub fn book_bytes_used(conn: &Connection, book_id: &str) -> Result<i64, StoreError> {
    let sum: i64 = conn.query_row(
        "SELECT COALESCE(SUM(size), 0) FROM fin_attachment \
         WHERE book_id = ?1 AND trashed_on IS NULL",
        params![book_id],
        |r| r.get(0),
    )?;
    let blocky: i64 = conn.query_row(
        "SELECT COALESCE(SUM(size), 0) FROM fin_expense_attachment \
         WHERE book_id = ?1 AND trashed_on IS NULL",
        params![book_id],
        |r| r.get(0),
    )?;
    Ok(sum + blocky)
}

// --- brána (pred alloc_seq, D-37) -------------------------------------------

pub fn gate(
    conn: &Connection,
    op: &FinOp,
    author: &str,
    book_known: bool,
    limits: &ModuleLimits,
) -> Result<(), ModuleOpError> {
    if !is_attachment_op(&op.op_type) {
        return Ok(());
    }
    if !book_known {
        return Err(ModuleOpError::new("book_not_found: kniha neexistuje"));
    }
    let role = super::member_role(conn, &op.book_id, author)
        .map_err(|e| ModuleOpError::new(e.to_string()))?
        .unwrap_or_default();
    let role = super::canonical_role(&role);
    // príloha je súčasť obsahu transakcie → rovnaké právo ako zápis
    // transakcie (Vlastník/Správca/Účtovník/Člen; Čitateľ nie).
    if !role_allows(role, &op.op_type) {
        return Err(ModuleOpError::new(format!(
            "not_member: role {role} nesmie {}",
            op.op_type
        )));
    }

    match op.op_type.as_str() {
        "attachment_add" => {
            let id = req_string(&op.data, "attachment_id")?;
            let tx_id = req_string(&op.data, "tx_id")?;
            let media_id = req_string(&op.data, "media_id")?;
            let size = op
                .data
                .get("size")
                .and_then(Value::as_i64)
                .ok_or_else(|| ModuleOpError::new("size: ocakavam cele cislo"))?;

            // 1) transakcia existuje a nie je v koši (príloha patrí k živému záznamu)
                        let tx_trashed: Option<Option<String>> = conn
                .query_row(
                    "SELECT trashed_on FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
                    params![op.book_id, tx_id],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()
                .map_err(|e| ModuleOpError::new(format!("attachment: {e}")))?;            match tx_trashed {
                None => {
                    return Err(ModuleOpError::new(format!(
                        "tx_not_found: transakcia {tx_id} v knihe neexistuje"
                    )))
                }
                Some(Some(_)) => {
                    return Err(ModuleOpError::new(
                        "tx_trashed: k transakcii v kososi nedam novu prilohu (D-36)",
                    ))
                }
                Some(None) => {}
            }

            // 2) media riadok existuje, je to pominuteľný blob z `POST /media`
            //    a nahral ho **autor operácie** (viažem len svoj upload —
            //    inak by ktokoľvek člen pripojil cudzí blob a platil zaň kvótu
            //    knihy; prenos vlastníctva blobu je ďalší rez)
            struct MediaRow {
                account_hex: String,
                size: i64,
                class: i64,
                expires_at: i64,
            }
            let media: Option<MediaRow> = conn
                .query_row(
                    "SELECT hex(account_id), size, class, expires_at FROM media WHERE id = ?1",
                    params![media_id],
                    |r| {
                        Ok(MediaRow {
                            account_hex: r.get(0)?,
                            size: r.get(1)?,
                            class: r.get(2)?,
                            expires_at: r.get(3)?,
                        })
                    },
                )
                .optional()
                .map_err(|e| ModuleOpError::new(format!("attachment: {e}")))?;
            let Some(media) = media else {
                return Err(ModuleOpError::new(format!(
                    "media_not_found: media {media_id} neexistuje (upload cez POST /media)"
                )));
            };
            if media.class != 0 {
                return Err(ModuleOpError::new(format!(
                    "media_attached: media {media_id} uz nie je pominutelny blob (trieda {})",
                    media.class
                )));
            }
            let now = super::now_secs() as i64;
            if media.expires_at <= now {
                return Err(ModuleOpError::new(
                    "media_expired: blob expiroval (TTL media vrstvy), nahraj ho znova",
                ));
            }
            if !media.account_hex.eq_ignore_ascii_case(author) {
                return Err(ModuleOpError::new(
                    "media_foreign: prilohu moze viazat len ucet, ktory blob nahral",
                ));
            }

            // 3) veľkosť v operácii musí sedieť k media riadku — inak by
            //    klient klamal o tom, koľko miesta zaberie v kvóte knihy
            if media.size != size {
                return Err(ModuleOpError::new(format!(
                    "size_mismatch: operacia tvrdi {size} B, media riadok ma {} B",
                    media.size
                )));
            }

            // 4) limity uzla (F17b): jeden blob, potom kvóta knihy.
            let max_bytes = limits
                .get(LIMIT_MAX_BYTES)
                .unwrap_or(DEFAULT_ATTACHMENT_MAX_BYTES);
            if size > max_bytes {
                return Err(ModuleOpError::new(format!(
                    "attachment_too_large: {size} B prekraca limit prilohy {max_bytes} B"
                )));
            }
            let per_book = limits
                .get(LIMIT_MAX_BYTES_PER_BOOK)
                .unwrap_or(DEFAULT_ATTACHMENT_MAX_BYTES_PER_BOOK);
            let used = book_bytes_used(conn, &op.book_id).map_err(|e| ModuleOpError::new(e.to_string()))?;
            if used.saturating_add(size) > per_book {
                return Err(ModuleOpError::new(format!(
                    "quota_exceeded: kvota knihy {used} B uz ulozenych, limit {per_book} B (pocet s ucetmi clenov)"
                )));
            }

            // 5) attachment_id je kľúč — kolíziu povieme menom, nie chybou indexu
            let exists: Option<String> = conn
                .query_row(
                    "SELECT attachment_id FROM fin_attachment WHERE book_id = ?1 AND attachment_id = ?2",
                    params![op.book_id, id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| ModuleOpError::new(format!("attachment: {e}")))?;
            if exists.is_some() {
                return Err(ModuleOpError::new("attachment_exists: attachment_id sa uz pouziva"));
            }
            Ok(())
        }
        "attachment_remove" => {
            let id = req_string(&op.data, "attachment_id")?;
            let row: Option<(i64, Option<i64>)> = conn
                .query_row(
                    "SELECT version, trashed_on FROM fin_attachment WHERE book_id = ?1 AND attachment_id = ?2",
                    params![op.book_id, id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(|e| ModuleOpError::new(format!("attachment: {e}")))?;
            let Some((version, trashed)) = row else {
                return Err(ModuleOpError::new(format!(
                    "attachment_not_found: priloha {id} v knihe neexistuje"
                )));
            };
            ensure_version(op, version)?;
            // D-09: idempotentný trash — druhé odstránenie nie je chyba
            // (rovnako ako `payee_trash`); líši sa práve `version`.
            let _ = trashed;
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Povinný reťazec ako **vlastnený** `String`, hláška `{key}: ocakavam
/// retazec` — iný typ aj hláška ako `fields::req_str` (WI 445).
fn req_string(data: &Value, key: &str) -> Result<String, ModuleOpError> {
    data.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| ModuleOpError::new(format!("{key}: ocakavam retazec")))
}

// --- aplikácia (čistá deterministická funkcia logu, D-35) -------------------

pub fn apply(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    match op.op_type.as_str() {
        "attachment_add" => apply_add(conn, op),
        "attachment_remove" => apply_remove(conn, op),
        _ => Ok(()),
    }
}

fn apply_add(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let id = op
        .data
        .get("attachment_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let tx_id = op
        .data
        .get("tx_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let media_id = op
        .data
        .get("media_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let name = op
        .data
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    let mime = match op.data.get("mime") {
        Some(Value::String(s)) => s.trim().to_string(),
        _ => "application/octet-stream".to_string(),
    };
    let size = op.data.get("size").and_then(Value::as_i64).unwrap_or(0);

    // **Povýšenie blobu v media vrstve:** trieda 0 → 3, TTL vypneme
    // (`expires_at = i64::MAX`, rovnako ako avatar/obálka). Je to UPDATE
    // na `media` v tej istej transakcii ako append. Rebuild: UPDATE je
    // idempotentný (bez filtru triedy) a nesmie zlyhať, ak riadok zmizol
    // (retention ďalšieho rezu) — projekcia číta hodnoty z operácie,
    // nie z `media`, preto čistota logu ostáva zachovaná.
    conn.execute(
        "UPDATE media SET class = ?2, expires_at = ?3 WHERE id = ?1",
        params![
            media_id,
            MEDIA_CLASS_ATTACHMENT,
            i64::MAX,
        ],
    )?;

    conn.execute(
        "INSERT INTO fin_attachment \
         (book_id, attachment_id, tx_id, media_id, name, mime, size, trashed_on, created_at, created_by, version) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8, ?9, 1)",
        params![
            op.book_id,
            id,
            tx_id,
            media_id,
            name,
            mime,
            size,
            op.ts,
            op.by,
        ],
    )?;
    Ok(())
}

fn apply_remove(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let id = op
        .data
        .get("attachment_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    // **D-09: trash, nie hard delete.** Riadok ostáva (história), blob na
    // disku ostáva (retention koša je ďalší rez), `trashed_on` nesie čas z
    // OPERÁCIE (D-35: čas nesie operácia, nie uzol).
    conn.execute(
        "UPDATE fin_attachment \
         SET trashed_on = ?2, version = version + 1 \
         WHERE book_id = ?1 AND attachment_id = ?3 AND trashed_on IS NULL",
        params![op.book_id, op.ts, id],
    )?;
    Ok(())
}


/// Prílohy patria do súčtu knihy: rebuild, ktorý by o nich nič netvrdil, by
/// dal rovnaký súčet pre knihu s prílohami aj bez nich. Feed hashuje aj
/// label prázdnej tabuľky → definícia súčtu sa mení pre každú knihu → bump
/// `FIN_PROJECTION_VERSION` 9 → 10 (cache starých súčtov je zlý).
/// `trashed_on` je v feede zámerne: koš je stav, nie absencia (D-09).
pub fn checksum_feed(
    feed: &mut dyn FnMut(&str, &str, usize) -> Result<(), StoreError>,
) -> Result<(), StoreError> {
    feed(
        "fin_attachment",
        "SELECT attachment_id, tx_id, media_id, name, mime, size, trashed_on, \
                created_at, created_by, version \
         FROM fin_attachment WHERE book_id = ?1 ORDER BY attachment_id",
        10,
    )
}

/// Tvar `media.id` (hex 64 znakov) — kontrola pred dotazom, aby zle
/// id bolo 400 (`bad_request`), nie 404 z indexu.
pub fn is_media_id(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}
