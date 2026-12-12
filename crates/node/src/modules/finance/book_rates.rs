//! **WI 389 MR1 (per-knihové kurzy z MMEX):** kurzová história knihy.
//!
//! Rovnaký vzor ako `expense_attachments` (V27) / `expense_reminder_log`
//! (V28): modul vlastní migráciu, tvar operácie, bránu, aplikáciu aj feed
//! kontrolného súčtu (D-37 — jedno pravidlo na jednom mieste).
//!
//! # Prečo per kniha a prečo op-log
//!
//! `fin_rate_history` (V9) je **globálny** ECB register bez `book_id`
//! (WI 136) — do toho tabuľky MMEX kurzy písať nesmú (cudzia dávka by
//! znehodnotila register pre všetky knihy). Karty 386/#4627 a rozhodnutie
//! director-a #6783 zveličili variant B: kurzy z MMEX sú **obsah knihy** a
//! píšu sa **iba operáciami** (`book_rate_upsert`), nikdy priamym INSERTom
//! (#6783 bod 1) — undo importu a záloha/obnova stoja na replay logu,
//! priamy zápis by ich prolomil.
//!
//! # Pevné body director-a #6783, ako ich drží tento modul
//!
//! 1. **Zápis cez ops** — jediný write-cesta je `apply` operácie
//!    `book_rate_upsert` (INSERT OR REPLACE — upsert sémantika PK);
//!    rebuild aj undo prehrávajú ten istý log (T6).
//! 2. **Kurzy = obsah knihy** — tabuľka je vo feede súčtu
//!    ([`checksum_feed`], pridaný na koniec — poradie feedov je súčasť
//!    definície súčtu) → bump `FIN_PROJECTION_VERSION` 20 → 21 a wipe vo
//!    rebuilde; bez feedu by rebuild o kurzoch mlčal a po wipe by ich
//!    stratil navždy (defekt, ktorý meria
//!    `wi124_rebuild_z_logu_zahrna_prijemcov`).
//! 3. **Smer páru** — `pair` = `CURZIK/Base` a `rate` = koľko jednotiek
//!    base meny pripadá na 1 jednotku kurzu (MMEX `CURRVALUE`; overené
//!    black-box na fixtúre `full_v19.mmb` + manuáli MMEX — viz
//!    `mmex_import.rs`, sekcia CURRENCYHISTORY). `CurrencyPair` model
//!    (`from → to`) je ten istý.
//! 4. **Chýbajúci kurz nie je tichá 1.0** — import chýbajúci mostný kurz
//!    hlási menovito (`book_rate_bridge_missing`), nulový/záporný zdrojový
//!    kurz je menovitá chyba; reportová strana (MR2) bude chýbajúci kurz
//!    označovať, neverí defaultom.
//! 5. **Zaokrúhlenie** — kurz nie je suma: nezaokrúhľuje sa na škálu meny
//!    (kurz má podľa `finance_dom::rate` ľubovoľnú presnosť do 28 miest);
//!    platí predsa F18 pravidlo pre REAL→hodnotu — kanonický TEXT
//!    (`rate_to_text`/`rate_from_text`, D-35: nikdy REAL) a jediné
//!    zaokrúhlenie tam, kde sa počíta (bridge prepočet — Decimálové
//!    delenie, half-away-from-zero do 28 miest).
//! 6. **Base súboru ≠ base knihy** — prepočet cez mostný kurz z importu
//!    (rovnaký dátum), inak menovitá chyba; nikdy tichá domnienka.
//!
//! # Schéma (D-35)
//!
//! `rate` je **kanonický desatinný TEXT**, nikdy REAL (D-35; round-trip
//! `rate_to_text`/`rate_from_text` je bez straty). PK je
//! `(book_id, pair, date, source)` — jeden kurz per kniha/pár/deň/zdroj;
//! `fetched_at` nesie čas z **operácie** (`op.ts`, D-35: apply je čistá
//! funkcia logu, nikdy `now()`).

use super::accounts::reject_unknown_keys;
use super::{is_uuid, role_allows, FinOp, ModuleOpError, ParseMode, StoreError};
use finance_dom::{rate_from_text, Date};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

/// Migrácia **V30** — per-knihová kurzová história `fin_book_rate_history`.
/// Slot 30 podľa D-62 (V29 patrí WI 539 a je v základni skôr; číslo sa
/// rezervuje až mergom — rozhodnutie director-a #6783, D-100 OK).
///
/// **Aditívne:** len nová STRICT tabuľka + lookup index, žiadny ALTER
/// existujúcich tabuliek. `rate` je kanonický desatinný TEXT, nikdy REAL
/// (D-35). Nová tabuľka je zmena schémy projekcie → rebuildne sa; feed
/// `fin_book_rate_history` mení definíciu súčtu → bump
/// `FIN_PROJECTION_VERSION` 20 → 21.
pub const MIGRATION_V30: &str = "
CREATE TABLE fin_book_rate_history (
  book_id    TEXT    NOT NULL,
  pair       TEXT    NOT NULL,
  date       TEXT    NOT NULL,
  rate       TEXT    NOT NULL,
  source     TEXT    NOT NULL DEFAULT 'mmex',
  fetched_at INTEGER NOT NULL,
  PRIMARY KEY (book_id, pair, date, source)
) STRICT;
CREATE INDEX fin_book_rate_pair_date ON fin_book_rate_history (book_id, pair, date);
";

/// **Down** k V30 — neregistrovaný v `migrations()` (rebrík je dopredu,
/// D-62; rovnaký vzor ako [`super::expense_attachments::MIGRATION_V27_DOWN`]).
pub const MIGRATION_V30_DOWN: &str = "
DROP INDEX IF EXISTS fin_book_rate_pair_date;
DROP TABLE IF EXISTS fin_book_rate_history;
";

/// Operácie rodiny — **aditívne** na konci `OP_TYPES` (D-126), 63. typ.
pub const BOOK_RATE_OP_TYPES: [&str; 1] = ["book_rate_upsert"];

pub fn is_book_rate_op(op_type: &str) -> bool {
    BOOK_RATE_OP_TYPES.contains(&op_type)
}

// --- identita riadku kurzovej history ---------------------------------------

/// Deterministická identita riadku `(pair, date, source)` v knihe —
/// derivácia cez **jediné pravidlo** [`super::mmex_import::derived_uuid_key`]
/// (D-37), kľúč je PK trojica oddelená `0x1f`. Používa sa ako `rate_id`
/// operácie (primárne id pre `op_id` deriváciu) a ako `target_id`
/// kompenzácie `import_undo`. **Nie je to stĺpec tabuľky** — schéma
/// determinovaná directorom #6783 kľučuje `(book_id, pair, date, source)`;
/// `rate_id` je identita **operácie**, nie stĺpec projekcie.
pub fn rate_row_id(book_id: &str, pair: &str, date: &str, source: &str) -> String {
    super::mmex_import::derived_uuid_key(book_id, "fin_book_rate_history", &rate_key(pair, date, source))
}

/// Kanonický kľúč riadku (PK trojica, `0x1f` separátor) — jedno miesto pre
/// deriváciu aj pre kompenzáciu (D-37).
pub fn rate_key(pair: &str, date: &str, source: &str) -> String {
    format!("{pair}\x1f{date}\x1f{source}")
}

// --- validácia tvaru (WS aj REST tou istou funkciou, D-37) -------------------

/// Tvar `book_rate_upsert`. Kľúče: `rate_id` (UUID — identita operácie/
/// kompenzácie), `pair` (`CURZIK/Base`, presne jeden lomítko), `date`
/// (ISO `YYYY-MM-DD`, strict parser domény), `rate` (**kanonický text**,
/// strict parser domény, kladný — nula ani záporný kurz je modelová chyba,
/// `RateRecord` doktrína), `source` (nenulový retazec; import píše
/// `mmex`) a `batch_id` — **aditívne pole write-knižnice `mmex_import`**,
/// ktoré vtlačí do každej operácie svojej dávky (identita importnej dávky
/// pre undo; vzor `TXN_CREATE_KEYS` v `accounts.rs`). Bez neho by
/// `reject_unknown_keys` (Live) odmietol operáciu, ktorú uzol sám appendol
/// pri commite — živo by to roztrhlo `import_commit`. Stráž neznámych
/// kľúčov rešpektuje `ParseMode` (rozhodnutie #1788): replay a archív
/// prijmú historickú operáciu tak, aká bola prijatá.
pub fn validate_shape(
    op_type: &str,
    data: &Value,
    mode: ParseMode,
) -> Result<(), ModuleOpError> {
    match op_type {
        "book_rate_upsert" => {
            // Zdieľaný helper `fields::req_str` (WI 445: req_str/name_of/
            // note_of sa definujú len v `fields.rs`) — rovnaký význam
            // (povinný reťazec z `data`), teda použijeme zdieľaný, nie
            // druhú kópiu.
            let id = super::fields::req_str(data, "rate_id")?;
            if !is_uuid(id) {
                return Err(ModuleOpError::new("rate_id: musi byt UUID (lowercase)"));
            }
            let pair = super::fields::req_str(data, "pair")?;
            valid_pair(pair)?;
            let date = super::fields::req_str(data, "date")?;
            // Ten istý strict parser ako doména kurzov — žiadna druhá
            // gramatika dátumu (D-37).
            Date::from_iso(date)
                .map_err(|e| ModuleOpError::new(format!("date: {e}")))?;
            let rate = super::fields::req_str(data, "rate")?;
            let parsed = rate_from_text(rate).map_err(|e| {
                ModuleOpError::new(format!("rate: {e} (D-35: kanonicky TEXT, nie REAL)"))
            })?;
            if parsed.is_zero() || parsed.is_sign_negative() {
                return Err(ModuleOpError::new(format!(
                    "rate: {rate} — kurz musi byt kladny (nula/záporný kurz by v reporte \
                     znamenal tichú nulu; #6783 bod 4)"
                )));
            }
            let _src = super::fields::req_str(data, "source")?;
            reject_unknown_keys(
                data,
                &["rate_id", "pair", "date", "rate", "source", "batch_id"],
                mode,
            )?;
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Tvar páru `FROM/TO`: presne jeden lomítko, obe strany nenulové, bez
/// medzier a riadiacich znakov, max 16 znakov (dĺžka ISO kódu aj vlastnej
/// meny). **Význam** strán (kurz → base knihy) drží až brána ([`gate`]:
/// strana `to` sa rovná base mene knihy) a write-cesta importu — tvar tu
/// bráni deformovaný payload, ktorý by sa inak dostal do TEXT stĺpca a
/// rozlúskol report (MR2).
fn valid_pair(pair: &str) -> Result<(), ModuleOpError> {
    let mut parts = pair.split('/');
    let from = parts.next().unwrap_or("");
    let to = parts.next().unwrap_or("");
    if parts.next().is_some() || from.is_empty() || to.is_empty() {
        return Err(ModuleOpError::new(
            "pair: ocekavam tvar KURZ/BASE (presne jedno lomitko, obe strany nenechane)",
        ));
    }
    for side in [from, to] {
        if side.len() > 16 || side.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(ModuleOpError::new(
                "pair: strana páru môže mať najviac 16 znakov bez medzier/riadiacich znakov",
            ));
        }
    }
    Ok(())
}

// --- brána (pred alloc_seq, D-37) --------------------------------------------

/// Stavová brána `book_rate_upsert`: existencia knihy, rola
/// (Vlastník/Správca — rovnaká hladina ako `import_commit`, lebo jediný
/// produkčný producent operácie je import MMEX; ručný WS zápis MR1
/// odmieta menovitým kódom) a **invarianta normalizácie**: strana `to`
/// páru sa rovná base mene knihy — kurzy sa ukladajú v mene base knihy
/// (#6783 bod 6; write-cesta importu prepočítava, brána overuje, že sa
/// aj stalo).
pub fn gate(
    conn: &Connection,
    op: &FinOp,
    author: &str,
    book_known: bool,
) -> Result<(), ModuleOpError> {
    if !is_book_rate_op(&op.op_type) {
        return Ok(());
    }
    if !book_known {
        return Err(ModuleOpError::new("book_not_found: kniha neexistuje"));
    }
    let role = super::member_role(conn, &op.book_id, author)
        .map_err(|e| ModuleOpError::new(format!("book_rate: {e}")))?
        .unwrap_or_default();
    let role = super::canonical_role(&role);
    if !role_allows(role, "book_rate_upsert") {
        return Err(ModuleOpError::new(format!(
            "not_manager: rola {role} nesmie book_rate_upsert \
             (kurzy knihy píše import — Vlastník/Správca)"
        )));
    }
    // Invarianta normalizácie: `to` strana = base mena knihy.
    let book_cur: Option<String> = conn
        .query_row(
            "SELECT currency FROM fin_book WHERE book_id = ?1",
            params![op.book_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| ModuleOpError::new(format!("book_rate: {e}")))?;
    let Some(book_cur) = book_cur else {
        return Err(ModuleOpError::new("book_not_found: kniha neexistuje"));
    };
    let pair = op
        .data
        .get("pair")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let to_side = pair.split('/').nth(1).unwrap_or("");
    if !to_side.eq_ignore_ascii_case(&book_cur) {
        return Err(ModuleOpError::new(format!(
            "book_rate_pair_base_mismatch: kurz sa ukladá v base mene knihy \
             ({book_cur}), pár {pair:?} ale mieri do {to_side:?} — import prepočítava \
             (#6783 bod 6), tichý zápis cudzieho base je zakázaný"
        )));
    }
    Ok(())
}

// --- aplikácia (čistá deterministická funkcia logu, D-35) --------------------

/// **Upsert** riadku kurzovej histórie — `INSERT OR REPLACE` kľúčom PK
/// `(book_id, pair, date, source)`. `fetched_at` nesie čas z **operácie**
/// (`op.ts`), nikdy `now()` (D-35): rebuild prehrá tú istú hodnotu čo
/// živá cesta (T6). Idempotenciu drží `fin_applied_op` vo [`super::apply_op`]
/// a REPLACE prežíva replay aj cross-file import tej istej hodnoty.
pub fn apply(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    match op.op_type.as_str() {
        "book_rate_upsert" => apply_upsert(conn, op),
        _ => Ok(()),
    }
}

fn apply_upsert(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let text = |key: &str| -> String {
        op.data
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    conn.execute(
        "INSERT OR REPLACE INTO fin_book_rate_history \
         (book_id, pair, date, rate, source, fetched_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            op.book_id,
            text("pair"),
            text("date"),
            text("rate"),
            text("source"),
            op.ts,
        ],
    )?;
    Ok(())
}

// --- feed kontrolného súčtu ---------------------------------------------------

/// Kurzy z importu sú **obsah knihy** (#6783 bod 2) — rebuild, ktorý by o
/// nich mlčal, by dal rovnaký súčet pre knihu s kurzami aj bez nich
/// (rovnaký defekt, ktorý meria `wi124_rebuild_z_logu_zahrna_prijemcov`).
/// Feed hashuje aj label prázdnej tabuľky → bump `FIN_PROJECTION_VERSION`
/// 20 → 21. Pridané **na koniec** — poradie feedov je súčasťou definície
/// súčtu. `fetched_at` je vo feede zámerne: čas zápisu je obsah operácie
/// (D-35), REPLACE z iného zdroja ho mení a súčet sa musí zmeniť tiež.
pub fn checksum_feed(
    feed: &mut dyn FnMut(&str, &str, usize) -> Result<(), StoreError>,
) -> Result<(), StoreError> {
    feed(
        "fin_book_rate_history",
        "SELECT pair, date, rate, source, fetched_at \
         FROM fin_book_rate_history WHERE book_id = ?1 ORDER BY pair, date, source",
        5,
    )
}

// --- čítacia strana reportu (WI 389 MR2) --------------------------------------
//
// Tieto dve pomôcky sú **čistý čítač** nad `fin_book_rate_history` /
// `fin_book` — žiadny zápis, žiadna operácia. Reportová suma v base mene
// knihy (aditívny opt-in `include_book_currency` na `transactions/report`)
// ich volá z handlera v `rest_accounts.rs`; orchestrácia (prevod, zaokrúhlenie
// raz, explicitné označenie chýbajúceho kurzu) žije tam, nie tu — tu je len
// čítač kurzov, aby bol zdroj kurzov na jednom mieste (D-37).

/// Base mena knihy — `(kód, škála)` z `fin_book`. `None` ak kniha neexistuje
/// (report predvolá `require_member`, takže k nemu zrejme dôjsť nemá,
/// ale čítač nesmie panikovať). Škála tu slúži len pre **vlastné** meny
/// (ISO škálu nesie register — [`finance_dom::Currency::iso`]).
pub fn book_base_currency(
    conn: &Connection,
    book_id: &str,
) -> Result<Option<(String, i64)>, StoreError> {
    let row = conn
        .query_row(
            "SELECT currency, currency_scale FROM fin_book WHERE book_id = ?1",
            params![book_id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()?;
    Ok(row)
}

/// Najnovší kurz páru `pair` (`KURZ/base`, ako ho ukladá import) k dátumu
/// `as_of` — najnovší záznam s `date <= as_of`; `as_of = None` znamená bez
/// hornej hranice (najnovší dostupný kurz). VRÁTI `(rate TEXT, date TEXT)`.
///
/// Determinizmus pri viacerých zdrojoch k tom istému dátumu: `ORDER BY date
/// DESC, source ASC LIMIT 1` — najnovší dátum, pri zhode zdroje vzostupne
/// (v praxi import píše jeden zdroj `mmex` na pár/deň, zhoda je teoretická).
/// Kurz je **kanonický TEXT** (D-35) — volajúci ho parsuje `rate_from_text`;
/// tento čítač ho neparsuje ani nezaokrúhľuje.
pub fn latest_rate_for_pair(
    conn: &Connection,
    book_id: &str,
    pair: &str,
    as_of: Option<&str>,
) -> Result<Option<(String, String)>, StoreError> {
    let get =
        |r: &rusqlite::Row| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?));
    let row = match as_of {
        Some(a) => conn
            .query_row(
                "SELECT rate, date FROM fin_book_rate_history \
                 WHERE book_id = ?1 AND pair = ?2 AND date <= ?3 \
                 ORDER BY date DESC, source ASC LIMIT 1",
                params![book_id, pair, a],
                get,
            )
            .optional()?,
        None => conn
            .query_row(
                "SELECT rate, date FROM fin_book_rate_history \
                 WHERE book_id = ?1 AND pair = ?2 \
                 ORDER BY date DESC, source ASC LIMIT 1",
                params![book_id, pair],
                get,
            )
            .optional()?,
    };
    Ok(row)
}