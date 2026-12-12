//! **WI 351:** uložené filtre transakcií — tabuľa `fin_saved_filter`
//! (migrácia V25, písomné OK riaditeľa) a doménové funkcie
//! „vypíš / ulož / zmaž / vyrieš kritériá". REST dvere sú v
//! [`super::rest_saved_filters`]; tento modul drží **schému, stropy a
//! SQL** — pravidlá kritérií nie (D-37, pozri nižšie).
//!
//! # mimo logu operácií (podmienka 5 karty, D-35)
//! Riadok **nevzniká operáciou**: žiadna nová položka `OP_TYPES` (59),
//! žiadny `apply_op`, žiadny `fin_applied_op` marker, žiadny feed súčtu.
//! **Filter sa nesynchronizuje op logom (D-35)** — preto
//! `FIN_PROJECTION_VERSION` **nerastie** (18 ostáva) a kontrolný súčet
//! knihy sa tým istým argumentom nemení, akým WI 338 odôvodnila
//! nemennosť súčtu pre `fin_reminder_log`: súčet je definícia toho, čo
//! log obsahuje, a riadok mimo logu do nej patríť nemôže.
//!
//! Na rozdiel od `fin_reminder_log` (WI 338) tabuľa **nie je vo wipe-liste
//! per-knihového rebuildu** a je to rozhodnutie, nie zabudnutie: log
//! nevie filtre obnoviť, `book_id` rebuild prežíva a riadky nie sú
//! osirotené — sú to používateľské dáta, ktoré rebuild nemaže. Dôsledok
//! je zdokumentovaný a zmeraný (`wi351_filter_nieje_op_a_projekcia_nerastie`):
//! po rebuildu filtre prežijú; do finbak-zálohy logu patria len dáta,
//! ktoré log nesie, a to je vlastnosť dáta mimo logu, nie defekt. **WI 495:**
//! voči zálohe to už nie je tiché — manifest finbak aj odpoveď obnovy nesú
//! aditívne pole `out_of_log_excluded` (D-35), takže klient vie povedať,
//! že obnova uložené filtre neprinesie (`finance_backup.rs`, hlavička
//! „Dáta mimo logu operácií — disclosure (WI 495)").
//!
//! # kritériá validuje TEN ISTÝ parser (podmienka 1, D-37)
//! `rest_accounts::txn_filter_sql` je jediný zdroj pravdy dynamických
//! predikátov (zoznam WI 65 rez 1, report WI 65 rez 2, builder WI 66 a
//! od WI 351 aj **uloženie filtra**). POST volá tú istú validáciu a SQL
//! zahodí; neplatné kritériá dostávajú **existujúce** kódy
//! (`bad_date_filter`, `inverted_date_range`, `category_not_found`) —
//! nie nový kód. `From<&SavedFilterParams>` impl je v `rest_accounts`
//! (precedent WI 66), nie kópia logiky tu; kópiu parsera sem nesmie
//! nikto dopísať.
//!
//! # stropy (podmienka 2, D-127)
//! Max **50** filtrov na `(book_id, owner_hex)` a `params_json` max
//! **4 KiB**. Kódy sú menovité, klient sa rozhoduje podľa nich, nie
//! podľa vety: `saved_filter_limit` (409 — konflikt so stavom, vzor
//! `already_member`) a `saved_filter_params_too_large` (413 +
//! `limit_bytes`, vzor `import_file_too_large`, WI 251). Duplicita mena
//! v tom istom `(book_id, owner_hex)` je konflikt s **existujúcim**
//! kódom `duplicate_name` (abeceda slovníkov — účty, polia): D-126
//! žiada nový kód len tam, kde existujúci nie je.
//!
//! # filter s mŕtvym id sa pri použití neodmietne (podmienka 3)
//! Parser viaže kritériá na **existenciu** kategórie (trashing riadok v
//! `fin_category` prežíva, D-36) a účet vôbec neskúma — to je vlastnosť
//! zdieľaného parsera, nie chyba. Pri **použití** (výpis, z ktorého FE
//! filter berie) sa `account_id`/`category_id` preverujú na **živé**
//! riadky (`trashed_on IS NULL`): mŕtve id sa z kritérií **vynechá** a
//! odpoveď to povie poľom `dropped_ids`. Tichá prázdna množina aj
//! odmietnutie celého filtra sú zakázané — klient musí vedieť, že
//! použitý filter dostal inú množinu, než uložil.
//!
//! # odchod člena (podmienka 4)
//! `apply_member_remove` maže riadky tohto `(book_id, owner_hex)` v tej
//! istej transakcii ako `DELETE FROM fin_member` — projekcia nikdy
//! neobsahuje filter člena, ktorý v knihe nie je. Pri purgu knihy o
//! riadky dbá `PURGE_SQL` (WI 295, podmienka 6).
//!
//! # WI 295 (podmienka 6)
//! Tabuľa je dáta knihy: `PURGE_SQL` aj `COUNT_SQL` ju počítajú. Brána
//! `wi295_brana_kompletnosti_fin_tabuliek` je schema-driven — bez týchto
//! riadkov by zčervenala sama.
//!
//! # Clean-room (D-104)
//! Implementácia číta len komentáre tohto repa a schému schválenú
//! písomným OK riaditeľa; žiadny cudzí zdroj.

use rusqlite::{params, Connection, ErrorCode};
use serde::{Deserialize, Serialize};

/// Strop počtu filtrov na `(book_id, owner_hex)` (podmienka 2 karty).
pub const MAX_FILTERS_PER_OWNER: i64 = 50;
/// Strop `params_json` v bajtoch (podmienka 2 karty).
pub const MAX_PARAMS_JSON_BYTES: usize = 4096;

/// Menovité kódy novej rodiny (D-127): klient rozlišuje podľa kódu.
/// `duplicate_name` a `empty_name` **nie sú** tu — to sú existujúce kódy
/// modulu (slovniková abeceda), D-126 zakazuje druhý kód pre ten istý
/// dôvod.
pub const CODE_SAVED_FILTER_LIMIT: &str = "saved_filter_limit";
pub const CODE_SAVED_FILTER_PARAMS_TOO_LARGE: &str = "saved_filter_params_too_large";
pub const CODE_SAVED_FILTER_NOT_FOUND: &str = "saved_filter_not_found";

/// **V25 (WI 351):** tabuľa uložených filtrov. DDL je **presne znenie
/// písomného OK riaditeľa** (karta WI 351) — bez vlastných vylepšení:
/// žiadny `STRICT` (schválený tvar ho neobsahuje, doplniť ho môže len
/// ďalšie písomné OK), žiadne `CHECK`, žiadny FK. `last_used_at` je
/// zámerne **neobsadený** (`NULL`): karta nedefinuje udalosť „použitie"
/// s istotou, ktorú by sme smeli písať (GET výpis nie je použitie —
/// filter sa môže použiť viackrát bez výpisu), a `NULL` je jediná
/// poctivá hodnota, kým použitie nebudeme merať explicitne (rovnaké
/// rozhodnutie ako `sent_on` v `fin_reminder_log`, písomné OK M2 #4201
/// voľba (b)).
pub const MIGRATION_V25: &str = "
-- WI 351: ulozene filtre su data knihy MIMO logu operacii a op logom sa
-- nesynchronizuju (D-35) -- FIN_PROJECTION_VERSION preto nerastie (18).
CREATE TABLE fin_saved_filter (
    filter_id    TEXT NOT NULL PRIMARY KEY,
    book_id      TEXT NOT NULL,
    owner_hex    TEXT NOT NULL,
    name         TEXT NOT NULL,
    params_json  TEXT NOT NULL,
    created_at   INTEGER NOT NULL,
    last_used_at INTEGER,
    UNIQUE (book_id, owner_hex, name)
);
CREATE INDEX fin_saved_filter_owner ON fin_saved_filter (book_id, owner_hex);
";

/// Kritériá filtra. Množina kľúčov = **kritériá zdieľaného parsera**
/// (`tags`, `fields`, `from`, `to`, `category_id`) plus `account_id`,
/// ktorý podmienka 3 menuje menom (účet je statický predikát oboch
/// čítacích ciest — parser ho nevaliduje, preto ho ani uloženie
/// neskúma; životnosť rozhoduje až `resolve_params` pri použití).
/// `deny_unknown_fields`: preklep v kľúči musí mať strojový kód
/// `unknown_field` (WI 149), nie tiché zahodenie — inak by FE uložil
/// filter, ktorý ticho ignoruje polovicu kritérií.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SavedFilterParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fields: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
}

/// Riadok tabule tak, ho potrebuje REST vrstva.
pub struct SavedFilterRow {
    pub filter_id: String,
    pub name: String,
    pub params_json: String,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
}

/// Počet filtrov tohto používateľa v knihe — rozhoduje strop 50
/// (podmienka 2). Volá sa pred INSERTom; preteku vzdorné nie je, lebo
/// celá REST vrstva drží `Store` pod jedným mutexom (`lock`).
pub fn count_filters(
    conn: &Connection,
    book_id: &str,
    owner_hex: &str,
) -> Result<i64, rusqlite::Error> {
    conn.query_row(
        "SELECT COUNT(*) FROM fin_saved_filter WHERE book_id = ?1 AND owner_hex = ?2",
        params![book_id, owner_hex],
        |r| r.get(0),
    )
}

/// `filter_id` nesie uzol (UUID v4, precedent `uuid_v4()` všade v
/// module), nie klient — D-35. `created_at` je parameter volajúceho
/// (REST), doména nečíta hodiny.
pub fn insert_filter(
    conn: &Connection,
    filter_id: &str,
    book_id: &str,
    owner_hex: &str,
    name: &str,
    params_json: &str,
    created_at: i64,
) -> Result<(), rusqlite::Error> {
    conn.execute(
        "INSERT INTO fin_saved_filter \
         (filter_id, book_id, owner_hex, name, params_json, created_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![filter_id, book_id, owner_hex, name, params_json, created_at],
    )?;
    Ok(())
}

/// Kolíziu mena rozhoduje **UNIQUE constraint** (jediný dosiahnuteľný
/// okrem PK, a PK tu cudzie id netvorí), nie kontrola pred INSERTom —
/// SQLite ho hlási strojovo nerozlíšiteľne, preto ho volajúci mapuje
/// cez tento predikát na existujúci kód `duplicate_name`.
pub fn is_unique_violation(e: &rusqlite::Error) -> bool {
    matches!(e.sqlite_error_code(), Some(ErrorCode::ConstraintViolation))
}

/// Mazanie je viazané na **owner**: filter patrí používateľovi, Správca
/// nemaže filter člena (a člen filter Správcu). Vráti počet zmazaných
/// riadkov — nula znamená neexistenciu (404 `saved_filter_not_found`).
pub fn delete_filter(
    conn: &Connection,
    filter_id: &str,
    book_id: &str,
    owner_hex: &str,
) -> Result<usize, rusqlite::Error> {
    conn.execute(
        "DELETE FROM fin_saved_filter WHERE filter_id = ?1 AND book_id = ?2 AND owner_hex = ?3",
        params![filter_id, book_id, owner_hex],
    )
}

/// **Podmienka #5690/5: história = `last_used_at`.** Bez tohto zápisu by
/// stĺpec existoval a nikdy nemal hodnotu — teda by to nebol žiadny
/// história, len dekorácia v DDL. Čas dodáva **uzol** (`now_secs`), nie
/// klient: táto tabuľa je mimo logu operácií, takže nemá `op.ts`, a
/// `created_at` má tiež uzolový čas (D-35: čas nediktuje predloha).
/// Vráti počet zasiahnutých riadkov; nula = filter nepatrí tomuto
/// používateľovi (alebo neexistuje) → 404, rovnako ako mazanie.
pub fn mark_used(
    conn: &Connection,
    filter_id: &str,
    book_id: &str,
    owner_hex: &str,
    used_at: i64,
) -> Result<usize, rusqlite::Error> {
    conn.execute(
        "UPDATE fin_saved_filter SET last_used_at = ?1 \
         WHERE filter_id = ?2 AND book_id = ?3 AND owner_hex = ?4",
        params![used_at, filter_id, book_id, owner_hex],
    )
}

/// Výpis filtrov tohto používateľa v knihe. Bez stránkovania: strop 50
/// na `(book_id, owner_hex)` je v tabuli, nie v odpovedi — odpoveď je
/// vždy kompletná. `ORDER BY created_at, name`: `created_at` má
/// rozlíšenie sekunda, bez druhého kľúča by dve vloženia v tej istej
/// sekunde nemala deterministické poradie (D-35). Druhým kľúčom je
/// `name`, nie `filter_id`: meno je na `(book_id, owner_hex)` unikátne
/// (UNIQUE), takže poradie je deterministické a zároveň čitateľné
/// (abecedne v rámci sekundy) — `filter_id` je náhodne UUID a poradie
/// podľa neho by sa menilo pri každom prečítaní.
pub fn list_filters(
    conn: &Connection,
    book_id: &str,
    owner_hex: &str,
) -> Result<Vec<SavedFilterRow>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT filter_id, name, params_json, created_at, last_used_at \
         FROM fin_saved_filter WHERE book_id = ?1 AND owner_hex = ?2 \
         ORDER BY created_at, name",
    )?;
    let rows = stmt.query_map(params![book_id, owner_hex], |r| {
        Ok(SavedFilterRow {
            filter_id: r.get(0)?,
            name: r.get(1)?,
            params_json: r.get(2)?,
            created_at: r.get(3)?,
            last_used_at: r.get(4)?,
        })
    })?;
    rows.collect()
}

/// Živý účet (D-36: kôš je `trashed_on`, riadok prežíva).
fn live_account(conn: &Connection, book_id: &str, id: &str) -> Result<bool, rusqlite::Error> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM fin_account \
         WHERE book_id = ?1 AND account_id = ?2 AND trashed_on IS NULL)",
        params![book_id, id],
        |r| r.get(0),
    )
}

/// Živá kategória — tá istá brána koša ako pri účte.
fn live_category(conn: &Connection, book_id: &str, id: &str) -> Result<bool, rusqlite::Error> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM fin_category \
         WHERE book_id = ?1 AND category_id = ?2 AND trashed_on IS NULL)",
        params![book_id, id],
        |r| r.get(0),
    )
}

/// **Podmienka 3:** uložené kritériá sa pri **použití** (výpis) preložia
/// na živé id. Mŕtve id (zmazané, archivované, nikdy neexistujúce) sa
/// vynechá a volajúci ho vráti v `dropped_ids` — filter sa neodmieta.
/// Kritériá prichádzajú **už parserom** (`SavedFilterParams`): REST vrstva
/// deserializuje kanonický `params_json` (píše ho POST z tohto typu) a
/// serde chybu nahlási sama; táto funkcia rozhoduje len životnosť.
pub fn resolve_params(
    conn: &Connection,
    book_id: &str,
    p: SavedFilterParams,
) -> Result<(SavedFilterParams, Vec<String>), rusqlite::Error> {
    let mut p = p;
    let mut dropped: Vec<String> = Vec::new();
    if let Some(id) = &p.account_id {
        if !live_account(conn, book_id, id)? {
            dropped.push(id.to_string());
            p.account_id = None;
        }
    }
    if let Some(id) = &p.category_id {
        if !live_category(conn, book_id, id)? {
            dropped.push(id.to_string());
            p.category_id = None;
        }
    }
    Ok((p, dropped))
}
