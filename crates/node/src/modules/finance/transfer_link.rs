//! WI 263 (F19e-3) — **väzba nôh prevodu**: migrácia V16 `fin_transfer_link`
//! a write cesta dvoch riadkov nad existujúcimi `txn_create` legmi.
//! WI 443 — tú istú perzistenciu (`apply_link_leg`) píše aj `txn_transfer`
//! (cross-book): dva riadky páru stoja pod knihou **svojej nohy**, `link_id`
//! sa derivuje zo zdrojovej knihy, ktorá je v oboch kanáloch tá istá.
//!
//! # Dizajn NÔH, nie párov (záväzné rozhodnutie M2 #3243 na karte WI 263)
//! Tabuľa drží **jeden riadok na nohu**: pár (A,B) sú dva riadky pod tým
//! istým `link_id` (A→B a B→A). Primárny kľúč `(book_id, tx_id)` je
//! DB-enforced a zakazuje dvojité viazanie nohy v **oboch** slotoch —
//! nie je to bránová dobrá vôľa. Párová invariant (`link_id` má práve
//! dva riadky) drží `apply_op` atomicky: obe nohy idú v jednej
//! transakcii, nikdy jedna bez druhej. Brána overí existenciu oboch
//! `txn` nôh a že `other_tx_id` nie je viazaný (PK to zachytí aj pri
//! vklade). `link_id` je deterministické UUIDv5 zo **zoradeného** páru
//! `{min,max}` — idempencia; kanonika ostáva derivácia, nie obrana
//! proti duplicite.
//!
//! # Trash (D-09)
//! `trashed_on` je aditívne hneď pri CREATE. Unlink = unlink **páru**,
//! nie nohy: `trashed_on` sadá na oba riadky naraz. Žiadny hard DELETE.
//! Návrat nohy z koša obnovuje pár inverzne (WI 443, `untrash_pair_for_tx`)
//! — bez nového viazania, PK drží slot a `link_id` je ten istý.
//!
//! # FK cez bránu, nie `FOREIGN KEY`
//! Rovnaký vzor ako `fin_tx_split` (MIGRATION_V6, `splits.rs`): existencia
//! referencií je pravidlo brány, nie DDL — SQLite bez `PRAGMA foreign_keys`
//! by klamal.
//!
//! # Clean-room (D-104)
//! Kód Money Manager Ex sme nečítali.

use rusqlite::{params, OptionalExtension};

use myhsn_core::modules::ModuleOpError;

use crate::store::StoreError;

use super::{format_uuid, is_uuid, sql_err, FinOp};

// --- migrácia V16 ----------------------------------------------------------

/// **Migrácia V16 (WI 263 / F19e-3):** tabuľa nôh `fin_transfer_link`.
/// DDL DOSLOVNE podľa záväznej úpravy M2 v rozhodnutí #3243 (karta WI 263)
/// — NEMENIŤ tvar. `trashed_on` aditívne hneď pri CREATE (D-09). Index na
/// `(book_id, link_id)` je parciálny (`WHERE trashed_on IS NULL`): živé
/// páry, nie kôš. D-62: V16 je šestnástka, poradie = poradie merge.
///
/// Nezmení čítania kníh (feed) — `FIN_PROJECTION_VERSION` nerastie
/// (karta WI 263: bump len ak sa menia feed).
pub const MIGRATION_V16: &str = "
CREATE TABLE fin_transfer_link (book_id TEXT NOT NULL, tx_id TEXT NOT NULL, link_id TEXT NOT NULL,
  other_tx_id TEXT NOT NULL, kind TEXT NOT NULL DEFAULT 'transfer' CHECK(kind IN ('transfer')),
  created_at INTEGER NOT NULL, created_by TEXT NOT NULL, trashed_on TEXT,
  PRIMARY KEY (book_id, tx_id)) STRICT;
CREATE INDEX fin_transfer_link_link ON fin_transfer_link (book_id, link_id) WHERE trashed_on IS NULL;
";

// --- vylúčenie nohy z agregátov príjmov/výdavkov (WI 443, časť B) ----------

/// **Jediná definícia vylučovacieho predikátu** (D-37: jedno pravidlo na
/// jednom mieste): prevod nie je príjem ani výdavok, preto sa noha s
/// **živou** väzbou nesmie počítať do agregátov príjmov/výdavkov. Fragment
/// patrí k tabuli [`MIGRATION_V16`] — volajú ho štyria (overené
/// `git grep -n EXCLUDE_LIVE_TRANSFER_LEGS` od WI 448): `totals_sql` a
/// `top_sql` (`rest_dashboard.rs`), `project_aggregate`
/// (`rest_projects.rs`) a `subtree_aggregate` (`categories.rs`);
/// kópiu predikátu v druhom súbore zakazuje D-37.
///
/// Fragment je kus `WHERE` nad `fin_transaction t` — predpokladá alias `t`
/// a viaže sa na `(t.book_id, t.tx_id)`, čo je presne PK tabule: riadok
/// väzby stojí pod knihou **svojej nohy** (WI 443), preto `l.book_id =
/// t.book_id` stačí pre cross-book `txn_transfer` aj pre pár z importu.
///
/// Čo fragment zámerne **ne**rieši a drží ho volajúci:
/// - noha v koši (`t.trashed_on IS NOT NULL`) — vylúčená podmienkou dopytu,
/// - `status <> 'void'` — stav nohy, nie väzby.
///
/// Čo rieši **úmyselne**: väzba v koši (`l.trashed_on IS NOT NULL`) nohu
/// **neodstraňuje** — fragment hľadá len živú väzbu (`l.trashed_on IS
/// NULL`). Noha žije a jej pár je v koši vtedy, keď bola zmazaná partnerova
/// noha (`trash_pair_for_tx` sadá `trashed_on` na oba riadky naraz); v tom
/// stave sa noha počíta normálne, lebo partnerova strana pohybu chýba a
/// pár ako prevod neexistuje. Po obnove partnera (`untrash_pair_for_tx`)
/// sú obe väzby živé a noha vylúčená je.
///
/// **WI 441 (rez 2):** „noha žije, pár v koši“ nastáva od WI 441 už len
/// **cross-book** — partnerova noha tej istej knihy ide do koša naraz so
/// svojou väzbou (REST `delete_txn`/`restore_txn` posielajú za partnera
/// vlastný `txn_delete`, rovnako ako import DELETEDTIME prevodu). Veta
/// „počíta sa normálne“ teda platí pre nohu v druhej knihe, ktorej kanál
/// rozhoduje sám (WI 90); v tej istej knihe nežije noha s väzbou v koši,
/// ktorú by fragment pustil do agregátov ako fantóma.
pub const EXCLUDE_LIVE_TRANSFER_LEGS: &str = "AND NOT EXISTS ( \
        SELECT 1 FROM fin_transfer_link l \
        WHERE l.book_id = t.book_id AND l.tx_id = t.tx_id AND l.trashed_on IS NULL)";

// --- deterministická identita páru ----------------------------------------

/// `link_id` = deterministické UUIDv5 zo **zoradeného** páru `{min,max}`
/// (#3243). Zoradenie je súčasťou definície: pár (A,B) aj pár (B,A) dostávajú
/// tú istú identitu, takže idempotentný import (WI 254 fingerprint + marker
/// `fin_applied_op`) nemôže vytvoriť druhý pár k tým istým nohám. Konštrukcia
/// verzie 5 / variantu 10 je tá istá ako `derived_uuid` v `mmex_import` a
/// `category_uuid` v otcovi — rebuild dostane tie isté id.
pub fn link_id(book_id: &str, a: &str, b: &str) -> String {
    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
    let digest = blake3::hash(format!("{book_id}\x1ffin_transfer_link\x1f{lo}\x1f{hi}").as_bytes());
    let src = digest.as_bytes();
    let mut u = [0u8; 16];
    u.copy_from_slice(&src[..16]);
    u[6] = (u[6] & 0x0f) | 0x50;
    u[8] = (u[8] & 0x3f) | 0x80;
    format_uuid(&u)
}

// --- tvar operácie (parse_op, bez prístupu k DB) ---------------------------

/// Validácia **tvaru** poľa `transfer_link` v `txn_create` — volá sa z
/// `accounts::validate_shape`, teda rovnako pre WS aj REST (D-37).
/// Pravidlá závislé od stavu (existencia nôh, viazanie) sú až v bráne.
///
/// `transfer_link` chýba → bez väzby. Explicitný `null` je to isté čo
/// chýbajúce pole (rovnaká abeceda ako `splits`, `splits.rs`).
pub fn validate_shape(data: &serde_json::Value) -> Result<(), ModuleOpError> {
    let tl = match data.get("transfer_link") {
        None | Some(serde_json::Value::Null) => return Ok(()),
        Some(v) => v,
    };
    let obj = tl
        .as_object()
        .ok_or_else(|| ModuleOpError::new("fin.op: data.transfer_link musi byt objekt alebo null"))?;
    for key in ["link_id", "other_tx_id"] {
        let v = obj
            .get(key)
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| {
                ModuleOpError::new(format!("fin.op: transfer_link.{key} musi byt UUID (lowercase)"))
            })?;
        if !is_uuid(v) {
            return Err(ModuleOpError::new(format!(
                "fin.op: transfer_link.{key} musi byt UUID (lowercase)"
            )));
        }
    }
    if let Some(k) = obj.get("kind") {
        if k.as_str() != Some("transfer") {
            return Err(ModuleOpError::new(
                "fin.op: transfer_link.kind je len 'transfer' (CHECK v DDL #3243)",
            ));
        }
    }
    Ok(())
}

// --- brána (so stavom) ------------------------------------------------------

/// Brána väzby: tvar + existencia oboch `txn` nôh + hlasné zamietnutie
/// dvojitého viazania (**ktorýkoľvek** slot). PK `(book_id, tx_id)` drží
/// oboje sloty aj pri vklade — toto je hlasný menovitý kód pred ním, nie
/// náhrada zaň (#3243).
///
/// Kódy: `transfer_leg_missing` (druhá noha nie je v knihe),
/// `transfer_leg_already_linked` (noha už viazaná — symetricky pre `tx_id`
/// aj `other_tx_id`), `transfer_link_id_not_canonical` (odpovedá derivácii
/// zoradeného páru), `transfer_leg_self_link`.
pub fn gate(conn: &rusqlite::Connection, op: &FinOp) -> Result<(), ModuleOpError> {
    let tl = match op.data.get("transfer_link") {
        None | Some(serde_json::Value::Null) => return Ok(()),
        Some(v) => v,
    };
    validate_shape(&op.data)?;
    let obj = tl
        .as_object()
        .ok_or_else(|| ModuleOpError::new("fin.op: data.transfer_link musi byt objekt"))?;
    let link = obj
        .get("link_id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let other = obj
        .get("other_tx_id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let tx_id = op
        .data
        .get("tx_id")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| ModuleOpError::new("fin.op: txn_create.tx_id chýba"))?;
    if tx_id == other {
        return Err(ModuleOpError::new(
            "transfer_leg_self_link: noha sa neda viazat sama so sebou",
        ));
    }
    // kanonika: `link_id` je derivácia zoradeného páru — kto pošle inú,
    // píše cudziu identitu a párová invariant sa rozpadne na dve polovice
    let want = link_id(&op.book_id, tx_id, other);
    if link != want {
        return Err(ModuleOpError::new(format!(
            "transfer_link_id_not_canonical: link_id {link} nezodpovedá UUIDv5 zo zoradeného páru (očakávaná {want})"
        )));
    }
    // existencia oboch `txn` nôh (#3243): väzbu nesie noha aplikovaná až po
    // druhej, takže brána vidí existovať obe
    let exists: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
            params![op.book_id, other],
            |r| r.get(0),
        )
        .map_err(|e| ModuleOpError::new(e.to_string()))?;
    if exists == 0 {
        return Err(ModuleOpError::new(format!(
            "transfer_leg_missing: noha {other} nie je transakciou knihy {}",
            op.book_id
        )));
    }
    // viazanie v ktoromkoľvek slote = hlasný kód; bez filtra `trashed_on`,
    // lebo PK drží slot aj po unlinku (noha sa nikdy znova neviaže)
    for t in [tx_id, other] {
        let hit: Option<String> = conn
            .query_row(
                "SELECT link_id FROM fin_transfer_link WHERE book_id = ?1 AND tx_id = ?2",
                params![op.book_id, t],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| ModuleOpError::new(e.to_string()))?;
        if let Some(l) = hit {
            return Err(ModuleOpError::new(format!(
                "transfer_leg_already_linked: noha {t} je už viazaná (link_id {l}) — nohu nemožné viazať dvakrát, PK (book_id, tx_id) (#3243)"
            )));
        }
    }
    Ok(())
}

// --- perzistencia -----------------------------------------------------------

/// **Jediný `INSERT` do `fin_transfer_link`** (WI 443): jeden väzbový riadok
/// **jednej nohy**. Volá ho `apply_if_linked` (dva riadky tej istej knihy,
/// #3243) aj `apply_txn_transfer` (cross-book: každý riadok pod knihou
/// **svojej nohy**, lebo PK je `(book_id, tx_id)` a čítania filtrujú
/// `t.book_id = ?1`). Žiadna druhá implementácia invariantu — rozhodnutie
/// riaditeľa na karte WI 443.
///
/// `INSERT OR IGNORE` je tá istá idempencia ako na nohách v
/// `apply_txn_transfer`: tá istá operácia sa v jednej DB aplikuje raz
/// (marker `fin_applied_op`, PK `op_id`), ale cross-book replay z dvoch
/// kanálov môže nájsť nohu aj väzbový riadok druhej knihy už zapísaný —
/// rebuild nesmie padnúť na PK ani riadok duplikovať. Hlasné zamietnutie
/// dvojitého viazania je úloha brány (`gate`,
/// `transfer_leg_already_linked`); PK `(book_id, tx_id)` ostáva v schéme
/// ako posledná poistka voči zápisu mimo `apply_op`.
pub fn apply_link_leg(
    conn: &rusqlite::Connection,
    book_id: &str,
    tx_id: &str,
    link_id: &str,
    other_tx_id: &str,
    ts: i64,
    by: &str,
) -> Result<(), StoreError> {
    conn.execute(
        "INSERT OR IGNORE INTO fin_transfer_link (book_id, tx_id, link_id, other_tx_id, kind, \
                created_at, created_by) \
         VALUES (?1, ?2, ?3, ?4, 'transfer', ?5, ?6)",
        params![book_id, tx_id, link_id, other_tx_id, ts, by],
    )?;
    Ok(())
}

/// Aplikuj väzbu, ak `txn_create` nesie `transfer_link`: **dva riadky
/// naraz** (A→B, B→A) pod tým istým `link_id` — párová invariant drží
/// táto atomická aplikácia, nikdy jedna noha bez druhej (#3243). Obe
/// nohy `txn_create` sú tej istej knihy, preto oba riadky zdedia
/// `op.book_id`; cross-book `txn_transfer` píše každý riadok pod knihu
/// svojej nohy (WI 443) — tou istou funkciou [`apply_link_leg`].
pub fn apply_if_linked(conn: &rusqlite::Connection, op: &FinOp) -> Result<(), StoreError> {
    let tl = match op.data.get("transfer_link") {
        None | Some(serde_json::Value::Null) => return Ok(()),
        Some(v) => v,
    };
    let obj = tl
        .as_object()
        .ok_or_else(|| sql_err("ucety: data.transfer_link musi byt objekt"))?;
    let link = obj
        .get("link_id")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| sql_err("ucety: transfer_link.link_id chýba"))?;
    let other = obj
        .get("other_tx_id")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| sql_err("ucety: transfer_link.other_tx_id chýba"))?;
    let tx_id = op
        .data
        .get("tx_id")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| sql_err("ucety: txn_create.tx_id chýba"))?;
    for (a, b) in [(tx_id, other), (other, tx_id)] {
        apply_link_leg(conn, &op.book_id, a, link, b, op.ts, &op.by)?;
    }
    Ok(())
}

/// **Unlink = unlink páru, nie nohy** (#3243): `trashed_on` sadá na oba
/// riadky naraz (D-09, žiadny hard DELETE). Volá sa z aplikácie
/// `txn_delete`, keď noha mieri do koša.
///
/// **WI 443:** UPDATE nepoužíva filter `book_id` — pár môže stáť v **dvoch
/// knihách** (cross-book `txn_transfer`: zdrojová noha pod `op.book_id`,
/// cieľová pod `to_book_id`). `link_id` je globálne unikátne (UUIDv5 zo
/// zoradeného páru so **vstupom** `book_id`), takže UPDATE len podľa
/// `link_id` zasiahne presne dva riadky páru v oboch knihách. Pre pár
/// jednej knihy je to ten istý výsledok ako skôr.
pub fn trash_pair_for_tx(
    conn: &rusqlite::Connection,
    book_id: &str,
    tx_id: &str,
    trashed_on: &str,
) -> Result<(), StoreError> {
    let link: Option<String> = conn
        .query_row(
            "SELECT link_id FROM fin_transfer_link \
             WHERE book_id = ?1 AND tx_id = ?2 AND trashed_on IS NULL",
            params![book_id, tx_id],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(link) = link {
        conn.execute(
            "UPDATE fin_transfer_link SET trashed_on = ?1 \
             WHERE link_id = ?2 AND trashed_on IS NULL",
            params![trashed_on, link],
        )?;
    }
    Ok(())
}

/// **Návrat nohy z koša obnovuje pár inverzne** (WI 443): `trashed_on =
/// NULL` na oboch riadkoch naraz — partner k [`trash_pair_for_tx`], tá
/// istá párová invariant obrátene. Noha sa obnovuje **bez nového
/// viazania**: PK `(book_id, tx_id)` drží slot, `link_id` je ten istý,
/// takže sa neduplikuje žiadny pár.
///
/// Pôvodné rozhodnutie #3243 („návrat z koša väzbu neobnovuje“) karta
/// WI 443 mení a je to zdokumentované aj v `apply_txn_delete`: kompenzácia
/// importu (`mmex_import::apply_undo`, arm `txn_delete`) pár obnovuje
/// inverzne už od WI 263 — živá cesta koša musela byť konzistentná s tou
/// istou inverziou, inak by `txn_delete` + `restore` zanechal väzbu v
/// koši navždy bez operácie, ktorá by ju vedela vrátiť.
pub fn untrash_pair_for_tx(
    conn: &rusqlite::Connection,
    book_id: &str,
    tx_id: &str,
) -> Result<(), StoreError> {
    let link: Option<String> = conn
        .query_row(
            "SELECT link_id FROM fin_transfer_link WHERE book_id = ?1 AND tx_id = ?2",
            params![book_id, tx_id],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(link) = link {
        conn.execute(
            "UPDATE fin_transfer_link SET trashed_on = NULL \
             WHERE link_id = ?1 AND trashed_on IS NOT NULL",
            params![link],
        )?;
    }
    Ok(())
}

/// **WI 441 (rez 3, podmienka 4) → WI 470:** patí noha `tx_id` do
/// **reálneho páru** prevodu — existuje druhý väzbový riadok tej istej
/// `link_id` a pod ním stojí partnerov riadok `fin_transaction`? Druhý
/// riadok môže stáť pod **tou istou** knihou (pár v rámci knihy, WI 441)
/// aj pod **inou** (cross-book `txn_transfer`, WI 90/443). Pôvodná verzia
/// hľadala partnera len pod tou istou `book_id` a cross-book netrefila —
/// WI 470 spravila z cross-book páru kôš/obnovu **jednu operáciu cez dve
/// knihy** a WS frame by siahol na jednu nohu páru v oboch prípadoch,
/// preto predikát rozšírený na obe knihy volá WS brána rovnako (rozhodnutie
/// #5373 bod 4: WS odmieta existujúcim kódom, lebo nepripojí dva záznamy
/// na frame).
///
/// Archív knihy (WI 443, `wi443_archiv_…`): obnovená kniha má **jeden**
/// väzbový riadok bez partnera — druhý riadok tu nestojí, predikát vráti
/// `false` a single-leg `txn_delete` cez WS prejde (partner v tejto DB nie
/// je, pár sa naraz rusiť nedá).
///
/// Nepoužívame filter na `trashed_on`: tá istá otázka rozhoduje oba
/// smery — kôš živého páru aj obnovu zmazaného páru — a polovica ktorehokoľvek
/// smeru je ten istý fantóm, ktorému rozhodnutie B na karte 441 zavrelo
/// dvere na REST. Či operácia v danom stave dáva zmysel, rozhodne až brána
/// (`accounts::gate`: `txn_not_found` / `not_trashed`); tento predikát len
/// hovorí, že WS frame by siahol na **jednu** nohu páru.
pub fn has_transfer_pair_leg(
    conn: &rusqlite::Connection,
    book_id: &str,
    tx_id: &str,
) -> Result<bool, StoreError> {
    let found: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM fin_transfer_link l \
             JOIN fin_transfer_link o \
               ON o.link_id = l.link_id \
              AND NOT (o.book_id = l.book_id AND o.tx_id = l.tx_id) \
             JOIN fin_transaction p \
               ON p.book_id = o.book_id AND p.tx_id = o.tx_id \
             WHERE l.book_id = ?1 AND l.tx_id = ?2 \
             LIMIT 1",
            params![book_id, tx_id],
            |r| r.get::<_, i64>(0),
        )
        .optional()?;
    Ok(found.is_some())
}
