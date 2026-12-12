//! Príjemcovia (F18e rez 1, MYHSN-80 / WI 124).
//!
//! Karta: „príjemcovia so vzormi“ — v karte je explicitné, že **vzory
//! príjemcov sú hľadané operácie, nie samostatná entita**. To platí pre
//! *vzory* (opakované ponuky pri zápise), nie pre príjemcu ako takého:
//! bez entity by `payee_id` zostal voľný TEXT a transakcia by mohla ukazovať
//! na niečo, čo nikto nevytvoril — presne ten stav, v akom sme boli
//! (`payee_id` bol len stĺpec na `fin_transaction`, `accounts.rs:98`).
//!
//! Prečo samostatná tabuľka a nie stĺpec:
//! 1. meno príjemcu sa mení (premenovanie účtu dodávateľa) a prepisovať
//!    každú transakciu je O(n) zápis do minulosti,
//! 2. disable príjemcu musí zostať viditeľný (D-09: disable nikdy nemaže) —
//!    v stĺpci by sa dal len prepísať,
//! 3. bez entity neexistuje miesto, kde sa rozhoduje o unikátnosti mena
//!    a o tom, či je príjemca vôbec pripojiteľný k novej transakcii.
//!
//! Zásady, ktoré tento modul stráže:
//! - **D-35:** ID aj čas nesie operácia, aplikácia je čistá deterministická
//!   funkcia (`apply`), replay dá ten istý výsledok,
//! - **D-09:** `payee_trash` je `active = 0`, nikdy `DELETE`,
//! - **D-37:** tvar validuje `validate_shape` (WS aj REST tou istou funkciou),
//!   stav a rola `gate` — žiadne druhé pravidlá na REST ceste.

use super::accounts::{ensure_version, reject_unknown_keys, req_uuid, text_of};
use super::tax_data;
use super::{role_allows, FinOp, ModuleOpError, ParseMode, StoreError};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

/// Migrácia **V10**. Pôvodne si táto karta (WI 124) nárokovala deväťku, no
/// WI 136 (meny a kurzy, `currencies::MIGRATION_V9`) ju mal rezervovanú a
/// zlúčil sa skôr — a keďže D-62 viaže číslo migrácie na **poradie merge**,
/// payee patrí na desiatku. Číslo musí byť vyššie ako `currencies::MIGRATION_V9`
/// a `accounts::MIGRATION_V8` a nie je to náhoda: `apply_module_migrations`
/// aplikuje len `version > stored && version <= binary_version`, takže keby
/// táto migrácia dostala nižšie alebo duplicitné číslo, **ticho by sa
/// preskočila** a tabuľka príjemcov by nikdy nevznikla. Poradie verzií sa
/// musí rovnať poradiu zlúčení (pravidlo, nie poznámka — viď V5/V6/V7/V8).
/// Stĺpce sú presne tie, ktoré píše karta (WI 124). `created_by` v nich nie
/// je: karta ho nedefinuje a ani výpis, ani brána ho nepotrebujú — pridať
/// stĺpec, ktorý nič nečíta, by znamenalo hashovať v súčte údaj, ktorý
/// nikto nespravuje.
pub const MIGRATION_V10: &str = "
CREATE TABLE fin_payee (
  payee_id      TEXT NOT NULL,
  book_id       TEXT NOT NULL,
  name          TEXT NOT NULL,
  -- D-36: disable nikdy nemaže. `active = 0` je stav, nie absencia riadku;
  -- staré transakcie si zachovajú meno aj po zrušení príjemcu.
  active        INTEGER NOT NULL DEFAULT 1,
  created_at    INTEGER NOT NULL,
  version       INTEGER NOT NULL DEFAULT 1,
  PRIMARY KEY (book_id, payee_id)
) STRICT;
-- Unikátnosť mena bez ohľadu na veľkosť písmen (rovnaké pravidlo ako štítky):
-- expresný index, nie collation, lebo SQLite default BINARY by rozlíšil
-- 'Coffeina' od 'coffeina' a v knihe by boli dvaja tí istí príjemcovia.
--
-- Parciálny (`WHERE active = 1`) preto, lebo zrušenie riadok nemaže (D-36):
-- nepodmienený index by po zrušení príjemca **navždy** zabral jeho meno a
-- klient by nemohol vytvoriť nového príjemcu s tým istým menom — bez
-- možnosti niečo opraviť. Účty majú to isté pravidlo (brána zisťuje voľnosť
-- mena s `trashed_on IS NULL`). Brána tu overuje tú istú podmienku pred
-- appendom, aby dôvod bol menovite `payee_exists`, nie chyba indexu.
CREATE UNIQUE INDEX fin_payee_name ON fin_payee (book_id, lower(name)) WHERE active = 1;
CREATE INDEX fin_payee_book ON fin_payee (book_id, name);
";

// **WI 339 (F18e rez 4):** `payee_merge` je štvrtá operácia slovníka. Musí byť
// v `PAYEE_OP_TYPES`, lebo `parse_op`, `gate_op` aj `apply_op` dispatchujú cez
// `is_payee_op` — vlastná vetva v `finance.rs` by znamenala druhé pravidlo pre
// tú istú operáciu (D-37).
pub const PAYEE_OP_TYPES: [&str; 4] = ["payee_create", "payee_update", "payee_trash", "payee_merge"];

/// Operácie, ktoré menia samotnú entitu (nie jej použitie). Rozhodujú len o
/// **chybovom kóde** (`not_manager` vs `not_member`); matica rolí je v
/// `role_allows` — duplicovať ju tu by znamenalo dve pravdy o jednom pravidle.
/// `payee_merge` tu patrí, lebo REST musí na odmietnuté zlúčenie vrátiť
/// `not_manager` ako WS brána, nie `not_member` (`rest_accounts::require_action`).
pub const MANAGE_PAYEE_OPS: [&str; 4] = ["payee_create", "payee_update", "payee_trash", "payee_merge"];

pub fn is_payee_op(op_type: &str) -> bool {
    PAYEE_OP_TYPES.contains(&op_type)
}

pub fn is_manage_payee_op(op_type: &str) -> bool {
    MANAGE_PAYEE_OPS.contains(&op_type)
}

/// Najdlhší povolený názov príjemcu. Karta dĺžku nepíše, ale bez stropu by
/// jeden 1 MB názov znehodnotil index aj výpis (rovnaký dôvod ako pri štítkoch).
/// Príjemca je meno organizácie, preto 200 — nie 64 ako pri štítku.
const MAX_NAME: usize = 200;

fn valid_payee_name(data: &Value, key: &str) -> Result<String, ModuleOpError> {
    let Some(Value::String(s)) = data.get(key) else {
        return Err(ModuleOpError::new(format!(
            "payee_name: {key} je povinný neprázdny retazec"
        )));
    };
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_NAME {
        return Err(ModuleOpError::new(format!(
            "payee_name: {key} musi byt 1..{MAX_NAME} znakov (vratanane medzier)"
        )));
    }
    // Riadiace znaky (okrem medzery) sem nepatria: meno sa vypisuje v UI aj
    // v exporte a newline by v exporte rozpolil riadok.
    if trimmed.chars().any(char::is_control) {
        return Err(ModuleOpError::new(
            "payee_name: nazov nesmie obsahovat riadiace znaky",
        ));
    }
    Ok(trimmed.to_string())
}

/// `valid_payee_name` pre voliteľné pole: `None` = kľúč chýba alebo je null.
/// Prázdny reťazec **nie je** žiadosť o vymazanie — meno je NOT NULL, dá sa
/// len prepísať iným (D-64: absencia nie je vymazanie a nefalšujeme hodnotu,
/// ktorú klient neposlal).
fn opt_name_of(data: &Value, key: &str) -> Result<Option<String>, ModuleOpError> {
    match data.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(_)) => Ok(Some(valid_payee_name(data, key)?)),
        Some(_) => Err(ModuleOpError::new(format!(
            "payee_name: {key} musi byt retazec"
        ))),
    }
}

/// Tvar `data` **bez stavu knihy**. Volá ju `parse_op`, teda WS aj REST tou
/// istou funkciou (D-37). Dovoľné kľúče sú vypisované explicitne: neznámy
/// kľúč sa nesmie ticho prehliadnuť (chyba, ktorú WI 123 N3 chytil na
/// `txn_transfer` — preklep v kľúči bol stratený úmysel klienta bez chyby).
///
/// `mode` (WI 170, rozhodnutie riaditeľa #1788): stráž neznámych kľúčov
/// platí len v [`ParseMode::Live`], lebo rozhoduje o novom dopyte. Záznam,
/// ktorý už je v logu alebo archíve, sa prehráva tak, ako bol prijatý —
/// podrobnosti v [`reject_unknown_keys`]. Pravidlá tvaru tu ostávajú na
/// oboch režimoch.
pub fn validate_shape(
    op_type: &str,
    data: &Value,
    mode: ParseMode,
) -> Result<(), ModuleOpError> {
    match op_type {
        "payee_create" => {
            req_uuid(data, "payee_id")?;
            valid_payee_name(data, "name")?;
            // **WI 372 (časť a):** daňové údaje protistrany (#5771). Tvar
            // nestrážime tu — vlastní ho `tax_data` a voláme ho (D-37).
            // Prázdny údaj sa netlačí: kľúč chýba / je null = nič neuložené.
            tax_data::check_tax_fields(data)?;
            // **WI 300 (G5e, #3809):** `batch_id` — identita importnej
            // dávky, aditívny kľúč ktorý píše len write-knižnica
            // `mmex_import::import_mmb`. Bez neho v zozname by
            // `reject_unknown_keys` (Live) odmietol operáciu, ktorú uzol
            // sám appendol pri `import_commit`. V `ParseMode::Replay` sa
            // neznáme kľúče ignorujú, staré logy sa replaynú bez zmeny.
            reject_unknown_keys(
                data,
                &[
                    "payee_id",
                    "name",
                    "batch_id",
                    "ico",
                    "dic",
                    "ic_dph",
                    "iban",
                ],
                mode,
            )?;
        }
        "payee_update" => {
            req_uuid(data, "payee_id")?;
            if data.get("name").is_some() {
                valid_payee_name(data, "name")?;
            }
            if matches!(data.get("active"), Some(v) if !v.is_boolean()) {
                return Err(ModuleOpError::new("payee_update: active je boolean"));
            }
            // **WI 372:** na daňových stĺpcoch je `null` **vymazanie**
            // (stĺpce sú voliteľné), absencia je no-op. Prázdny retazec
            // vymazanie nie je — to je neplatná hodnota a dostane menovitý
            // kód (D-64: absencia nie je vymazanie).
            tax_data::check_tax_fields(data)?;
            // Prázdny update by zdvihol `version` bez zmeny — klient by videl
            // skok, ktorý si nevie vysvetliť (rovnaké pravidlo ako tag_update).
            // `null` tu nie je žiadosť o vymazanie: meno je NOT NULL a stav
            // `active` má východiskovú hodnotu, nedá sa „vymazať“.
            let mena = matches!(data.get("name"), Some(Value::String(_)));
            let aktivita = matches!(data.get("active"), Some(Value::Bool(_)));
            // **WI 372:** daňové pole počíta ako zmena — aj `null` (vymazanie
            // nastaveného údaja je zásah, nie no-op).
            let dany = tax_data::TAX_FIELDS.iter().any(|f| data.get(*f).is_some());
            if !mena && !aktivita && !dany {
                return Err(ModuleOpError::new(
                    "payee_update: treba aspon jedno z name | active | ico | dic | ic_dph | iban",
                ));
            }
            reject_unknown_keys(
                data,
                &[
                    "payee_id",
                    "name",
                    "active",
                    "ico",
                    "dic",
                    "ic_dph",
                    "iban",
                ],
                mode,
            )?;
        }
        "payee_trash" => {
            req_uuid(data, "payee_id")?;
            // `expected_version` je pole **operácie** (obálka), nie `data` —
            // preto v zozname nie je. Karta pre trash definuje len ID.
            // **WI 300 (G5e, #3809):** `batch_id` — vid poznámka pri
            // `payee_create`.
            reject_unknown_keys(data, &["payee_id", "batch_id"], mode)?;
        }
        // **WI 339 (F18e rez 4):** zlúčenie. Mená kľúčov sú `from_payee_id` /
        // `into_payee_id` — rovnaký vzor ako `tag_merge` (`from_tag_id` /
        // `into_tag_id`), nie `source`/`target`: dve abecedy pre tú istú
        // operáciu by znamenali, že FE a BE o zlúčení hovoria rôzne.
        // `expected_version` tu nie je: je to pole **operácie** (obálka),
        // nie `data` — číta ho `parse_op` a kontroluje `ensure_version`.
        "payee_merge" => {
            req_uuid(data, "from_payee_id")?;
            req_uuid(data, "into_payee_id")?;
            reject_unknown_keys(data, &["from_payee_id", "into_payee_id"], mode)?;
        }
        _ => {}
    }
    Ok(())
}

// --- čítanie ------------------------------------------------------------

type PayeeRow = (String, i64, i64);

fn payee_row(
    conn: &Connection,
    book_id: &str,
    payee_id: &str,
) -> Result<Option<PayeeRow>, ModuleOpError> {
    conn.query_row(
        "SELECT name, active, version FROM fin_payee WHERE book_id = ?1 AND payee_id = ?2",
        params![book_id, payee_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .optional()
    .map_err(|e| ModuleOpError::new(format!("prijemcovia: {e}")))
}

/// Príjemca podľa mena **bez ohľadu na veľkosť písmen**, len medzi
/// **aktívnymi**. Podmienka `active = 1` nie je okrasná: je to presne
/// podmienka unikátneho indexu (V10). Brána by inak pýtala niečo iné, než
/// index stráže — a to je presne druh rozdielu, ktorý sa potom prejaví ako
/// chyba indexu namiesto hlasného kódu.
/// `pub` (WI 345): CSV commit rieši príjemca **menom** z riadku a potrebuje
/// tú istú rezerváciu, akú používa brána — inak by import mal druhú,
/// mierne odlišnú definíciu „príjemca podľa mena“ (D-37). Mení sa len
/// viditeľnosť; podmienka `active = 1` ostáva tá istá.
pub fn payee_id_by_name(
    conn: &Connection,
    book_id: &str,
    name: &str,
) -> Result<Option<String>, ModuleOpError> {
    conn.query_row(
        "SELECT payee_id FROM fin_payee \
         WHERE book_id = ?1 AND lower(name) = lower(?2) AND active = 1",
        params![book_id, name],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .map_err(|e| ModuleOpError::new(format!("prijemcovia: {e}")))
}

/// Kde všade sa príjemca používa: transakcia aj riadok splitu. UI to potrebuje
/// vedieť pred zrušením a `payee_trash` to potrebuje vedieť, lebo odpájať
/// minulosť od príjemcu nesmieme (D-09).
pub fn uses(conn: &Connection, book_id: &str, payee_id: &str) -> rusqlite::Result<i64> {
    let tx: i64 = conn.query_row(
        "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1 AND payee_id = ?2",
        params![book_id, payee_id],
        |r| r.get::<_, i64>(0),
    )?;
    let split: i64 = conn.query_row(
        "SELECT COUNT(*) FROM fin_tx_split WHERE book_id = ?1 AND payee_id = ?2",
        params![book_id, payee_id],
        |r| r.get::<_, i64>(0),
    )?;
    Ok(tx + split)
}

// --- brána --------------------------------------------------------------

pub fn gate(
    conn: &Connection,
    op: &FinOp,
    author: &str,
    book_known: bool,
) -> Result<(), ModuleOpError> {
    if !is_payee_op(&op.op_type) {
        return Ok(());
    }
    if !book_known {
        return Err(ModuleOpError::new("book_not_found: kniha neexistuje"));
    }
    // rovnaké čítanie role ako `accounts::gate` a `tags::gate` — iná cesta by
    // mohla povoliť niečo, čo druhá zamietla
    let role = super::member_role(conn, &op.book_id, author)
        .map_err(|e| ModuleOpError::new(e.to_string()))?
        .unwrap_or_default();
    let role = super::canonical_role(&role);
    let action = op.op_type.as_str();
    if !role_allows(role, action) {
        return Err(ModuleOpError::new(format!(
            "not_manager: role {role} nesmie {action}"
        )));
    }

    match action {
        "payee_create" => {
            // `req_uuid` aj tu: brána nesmie veriť, že validácia tvaru
            // prebehla — volá sa aj z ciest, kde ju volal niekto iný.
            let id = req_uuid(&op.data, "payee_id")?;
            let name = valid_payee_name(&op.data, "name")?;
            // **WI 372:** tá istá re-validácia aj pre daňové údaje — brána
            // **neverí** poradím volaní (vzor `book_setting::gate`) a volá
            // ten istý `tax_data` parser, nie jeho kópiu (D-37).
            tax_data::check_tax_fields(&op.data)?;
            if payee_id_by_name(conn, &op.book_id, &name)?.is_some() {
                return Err(ModuleOpError::new(format!(
                    "payee_exists: prijemca '{name}' v knihe uz existuje (bez ohladu na velkost pismen)"
                )));
            }
            if payee_row(conn, &op.book_id, &id)?.is_some() {
                return Err(ModuleOpError::new("payee_exists: payee_id sa uz pouziva"));
            }
        }
        "payee_update" => {
            let id = req_uuid(&op.data, "payee_id")?;
            // **WI 372:** re-validácia daňových polí (pozri `payee_create`).
            tax_data::check_tax_fields(&op.data)?;
            let Some((_, active, version)) = payee_row(conn, &op.book_id, &id)? else {
                return Err(ModuleOpError::new("payee_not_found: príjemca neexistuje"));
            };
            ensure_version(op, version)?;
            if let Some(name) = opt_name_of(&op.data, "name")? {
                if let Some(other) = payee_id_by_name(conn, &op.book_id, &name)? {
                    if other != id {
                        return Err(ModuleOpError::new(format!(
                            "payee_exists: prijemca '{name}' uz ma iny prijemca"
                        )));
                    }
                }
            }
            // **Obnova vypnutého:** meno smie niesť práve jeden aktívny
            // príjemca (parciálny index). Medým časom mohol meno prevzať
            // niekto iný — SQL chyba indexu nie je dôvod, ktorému klient
            // rozumie, preto to brána povie menom a rovnakým kódom.
            let obnovuje = matches!(op.data.get("active"), Some(Value::Bool(true)));
            if obnovuje && active == 0 {
                let name = match opt_name_of(&op.data, "name")? {
                    Some(n) => n,
                    None => payee_name_of(conn, &op.book_id, &id)?,
                };
                if let Some(other) = payee_id_by_name(conn, &op.book_id, &name)? {
                    if other != id {
                        return Err(ModuleOpError::new(format!(
                            "payee_exists: meno '{name}' uz ma aktívny príjemca — obnovit sa nedá"
                        )));
                    }
                }
            }
        }
        "payee_trash" => {
            let id = req_uuid(&op.data, "payee_id")?;
            let Some((_, _, version)) = payee_row(conn, &op.book_id, &id)? else {
                return Err(ModuleOpError::new("payee_not_found: príjemca neexistuje"));
            };
            ensure_version(op, version)?;
            // D-09: zrušenie je `active = 0`, nie zmazanie — existujúce
            // transakcie si meno zachovávajú, preto sa používanie nesmie
            // kontrolovať ako pri štítkoch (tam zmazanie minulosť prepísalo).
            // Vypnutého príjemcu možno vypnúť znova: stav je idempotentný,
            // druhá operácia nie je chyba (líši sa práve `version`).
        }
        // **WI 339 (F18e rez 4):** zlúčenie príjemcu. Poradie kontrol je
        // D-126 (tvar → existencia → použiteľnosť → konflikt so stavom
        // knihy) a **prvá zlyhaná vyhráva** (WI 187): zlúčenie do
        // neexistujúceho cieľa, ktorý je navyše v koši, je 404, nie 422.
        "payee_merge" => {
            let from = req_uuid(&op.data, "from_payee_id")?;
            let into = req_uuid(&op.data, "into_payee_id")?;
            // 1. tvar: zlúčiť príjemcu so sebou nie je operácia, je to
            //    nezmysel. Tichý no-op by zdvihol `version` a klient by
            //    videl zmenu, ktorá sa nestala.
            if from == into {
                return Err(ModuleOpError::new(
                    "payee_merge_self: zdroj a cieľ zlúčenia sú ten istý príjemca",
                ));
            }
            // 2. existencia: obe strany musia byť v knihe. Kód je
            //    `payee_not_found` (404) — tá istá hlavička ako pri
            //    `payee_update`/`payee_trash`, klient sa nepýta, ktorá
            //    strana chýba, pýta sa či vôbec existuje.
            let Some((_, from_active, version)) = payee_row(conn, &op.book_id, &from)? else {
                return Err(ModuleOpError::new("payee_not_found: príjemca neexistuje"));
            };
            let Some((into_name, into_active, _)) = payee_row(conn, &op.book_id, &into)? else {
                return Err(ModuleOpError::new("payee_not_found: príjemca neexistuje"));
            };
            ensure_version(op, version)?;
            // 3. použiteľnosť cieľa: do koša zlučovať nemožno. `active = 0`
            //    je presne to, čo brána novému priradeniu zakazuje
            //    (`check_payee_id` → `payee_inactive`), a zlúčiť do neho
            //    všetku minulosť by znamenalo hromadu odkazov, ktoré uzol
            //    odmietu opäť použiť. Zdroj naopak **smie** byť v koši:
            //    práve preto zlúčenie existuje — je to spôsob, ako minulosť
            //    vyradeného príjemcu presunúť niekam, kde sa dá použiť.
            if into_active == 0 {
                return Err(ModuleOpError::new(format!(
                    "payee_inactive: neaktívny príjemca '{into_name}' sa nedá použiť ako cieľ zlúčenia"
                )));
            }
            // 4. konflikt so stavom knihy. `apply` je slepý UPDATE a
            //    SQLite by pri kolízii spadol na indexe/PK uprostred
            //    transakcie. To síce zroluje všetko (žiadny čiastočný
            //    stav), ale klient dostane `SQLite: UNIQUE constraint
            //    failed: …` — strojovo nerozlíšiteľný dôvod. Brána to
            //    povie menom **pred akýmkoľvek zápisom** (rovnaká logika
            //    ako `payee_exists` pred `fin_payee_name`).
            if invoice_number_collision(conn, &op.book_id, &from, &into)? {
                return Err(ModuleOpError::new(
                    "payee_merge_number_conflict: zlúčenie by zduplikovalo číslo prijatej faktúry pri tom istom odberateľovi",
                ));
            }
            if field_value_collision(conn, &op.book_id, &from, &into)? {
                return Err(ModuleOpError::new(format!(
                    "payee_merge_field_conflict: obe strany majú hodnotu rovnakého poľa (zdroj je {}), cieľ ju neprepíšeme",
                    if from_active == 0 { "v koši" } else { "aktívny" }
                )));
            }
        }
        _ => {}
    }
    Ok(())
}

/// Kolízia, ktorú by spôsobilo presunutie `counterparty_id` z `from` na
/// `into`: dve **živé** (`trashed_on IS NULL`) faktúry druhu `received` s
/// tým istým číslom by skončili pri jednom odberateľovi a porušili
/// parciálny unikátny index `fin_invoice_number_received` (V17).
///
/// Porovnávame `lower(number)`, teda **prísnejšie** než index (index je
/// BINARY, brána nie). Je to zámer a je to tá istá hierarchia ako
/// `fin_payee_name` vs. `payee_id_by_name`: index je poistka proti presnej
/// kolízii, brána je autorita pre case-insensitive pravidlo
/// (`invoice_id_by_number`, `invoices.rs`). Povoliť merge, ktorý by vytvoril
/// pár čísel líšiaci sa len veľkosťou písmen, by bol stav, ktorý by
/// `invoice_create` odmietol — a to je presne ten rozdiel medzi tým, čo
/// stráž sľubuje a čo stráž drží.
fn invoice_number_collision(
    conn: &Connection,
    book_id: &str,
    from: &str,
    into: &str,
) -> Result<bool, ModuleOpError> {
    let n: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM fin_invoice a \
             JOIN fin_invoice b \
               ON b.book_id = a.book_id AND b.kind = 'received' \
              AND b.counterparty_id = ?3 AND b.trashed_on IS NULL \
              AND lower(b.number) = lower(a.number) \
             WHERE a.book_id = ?1 AND a.kind = 'received' AND a.trashed_on IS NULL \
               AND a.counterparty_id = ?2",
            params![book_id, from, into],
            |r| r.get::<_, i64>(0),
        )
        .map_err(|e| ModuleOpError::new(format!("prijemcovia: {e}")))?;
    Ok(n > 0)
}

/// Kolízia v `fin_field_value`: primárny kľúč je
/// `(book_id, field_id, entity_id)`, takže presunutie hodnôt zo zdroja na
/// cieľ zlyhá na PK, ak obe strany majú hodnotu **toho istého** poľa.
///
/// `entity_id` je generické (pole viaže aj transakciu, účet, faktúru…),
/// preto množinu obmedzujeme na definície poľa s `entity = 'payee'` —
/// inak by sme siahli do hodnôt, ktoré k príjemcovi nepatria.
fn field_value_collision(
    conn: &Connection,
    book_id: &str,
    from: &str,
    into: &str,
) -> Result<bool, ModuleOpError> {
    let n: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM fin_field_value v \
             JOIN fin_field_def d ON d.book_id = v.book_id AND d.field_id = v.field_id \
             WHERE v.book_id = ?1 AND v.entity_id = ?2 AND d.entity = 'payee' \
               AND EXISTS (SELECT 1 FROM fin_field_value w \
                           WHERE w.book_id = v.book_id AND w.field_id = v.field_id \
                             AND w.entity_id = ?3)",
            params![book_id, from, into],
            |r| r.get::<_, i64>(0),
        )
        .map_err(|e| ModuleOpError::new(format!("prijemcovia: {e}")))?;
    Ok(n > 0)
}

/// Meno uloženej hodnoty (pre kontrolu kolízie pri obnove, kde operácia
/// meno neposiela).
fn payee_name_of(
    conn: &Connection,
    book_id: &str,
    payee_id: &str,
) -> Result<String, ModuleOpError> {
    conn.query_row(
        "SELECT name FROM fin_payee WHERE book_id = ?1 AND payee_id = ?2",
        params![book_id, payee_id],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .map_err(|e| ModuleOpError::new(format!("prijemcovia: {e}")))?
    .ok_or_else(|| ModuleOpError::new("payee_not_found: príjemca neexistuje"))
}

// --- validácia odkazu z transakcie --------------------------------------

/// `payee_id` z transakcie alebo riadku splitu musí existovať a byť aktívny.
///
/// Volá to `accounts::gate` pri `txn_create` aj `txn_update` aj pri riadkoch
/// splitu — **jediné miesto**, kde sa o tom rozhoduje; split je dcéra
/// transakcie a vlastnú bránu nemá. Prázdny/NULL odkaz je platný (transakcia
/// bez príjemcu je bežný stav, nie chyba).
///
/// Kódy sú samostatné (`payee_not_found` / `payee_inactive`), nie zdieľané so
/// štítkami: klient potrebuje vedieť, ktoré slovníkové pole mu nefunguje, a
/// dva rôzne dôvody (preklep v ID vs. zamietnutý stav) sa nedajú zlúčiť do
/// jedného.
pub fn check_payee_ref(
    conn: &Connection,
    book_id: &str,
    raw: Option<&Value>,
) -> Result<(), ModuleOpError> {
    let Some(v) = raw else { return Ok(()) };
    if v.is_null() {
        return Ok(());
    }
    let Some(id) = v.as_str() else {
        // tvar už overil `validate_shape` (`opt_uuid`); sem sa dostane len
        // niečo, čo nie je retazec — to je tvarová chyba, hlásime ju hlasne
        return Err(ModuleOpError::new("payee_id musi byt UUID alebo null"));
    };
    if id.is_empty() {
        return Ok(());
    }
    check_payee_id(conn, book_id, id)
}

/// Odkazy z riadkov splitu — to isté pravidlo, jeden priechod zoznamom.
/// (`None` = riadok príjemcu nemá, čo je platné.)
pub fn check_payee_ids(
    conn: &Connection,
    book_id: &str,
    ids: &[Option<String>],
) -> Result<(), ModuleOpError> {
    for id in ids.iter().flatten() {
        check_payee_id(conn, book_id, id)?;
    }
    Ok(())
}

/// Jadro: existencia a aktivita podľa ID.
fn check_payee_id(conn: &Connection, book_id: &str, id: &str) -> Result<(), ModuleOpError> {
    let Some((name, active, _)) = payee_row(conn, book_id, id)? else {
        return Err(ModuleOpError::new(format!(
            "payee_not_found: príjemca {id} v knihe neexistuje"
        )));
    };
    if active == 0 {
        return Err(ModuleOpError::new(format!(
            "payee_inactive: neaktívny príjemca '{name}' sa nedá priradiť (nové použitie je zakázané)"
        )));
    }
    Ok(())
}

// --- aplikácia (čistá deterministická funkcia, D-35) --------------------

pub fn apply(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    match op.op_type.as_str() {
        "payee_create" => apply_create(conn, op),
        "payee_update" => apply_update(conn, op),
        "payee_trash" => apply_trash(conn, op),
        "payee_merge" => apply_merge(conn, op),
        _ => Ok(()),
    }
}

/// **WI 372:** surové čítanie daňového poľa pre `apply`. Platnosť už
/// strážili `validate_shape` aj `gate` (tá istá funkcia, D-37); `apply` je
/// čistá funkcia `op` (D-35) a hodnotu len **oreže** — rovnako ako `name`.
/// Absencia aj `null` znamenajú `NULL` v stĺpci (údaj nie je).
fn tax_raw(data: &Value, field: &str) -> Option<String> {
    data.get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn apply_create(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    // Názov sa ukladá **orezaný** — brána počítala kolíziu s tou istou
    // hodnotou. Uložiť neorezaný by znamenalo, že index stráže niečo iné,
    // než brána sľúbila („Tesco “ a „Tesco“ by boli dvaja príjemcovia).
    let name = op
        .data
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    // **WI 372 (časť a):** daňové údaje protistrany (#5771) — štyri
    // voliteľné stĺpce z V26. Prázdny údaj sa netlačí: chýbajúci kľúč aj
    // `null` idú do stĺpca ako `NULL`.
    conn.execute(
        "INSERT INTO fin_payee (payee_id, book_id, name, active, created_at, version, \
                ico, dic, ic_dph, iban) \
         VALUES (?1, ?2, ?3, 1, ?4, 1, ?5, ?6, ?7, ?8)",
        params![
            text_of(op, "payee_id")?,
            op.book_id,
            name,
            op.ts,
            tax_raw(&op.data, "ico"),
            tax_raw(&op.data, "dic"),
            tax_raw(&op.data, "ic_dph"),
            tax_raw(&op.data, "iban"),
        ],
    )?;
    Ok(())
}

fn apply_update(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    // jeden UPDATE pre všetky polia: dva samostatné by zdvihli `version`
    // dvakrát a klient by videl skok, ktorý si nevie vysvetliť (rovnaký
    // dôvod ako `tags::apply_update`).
    //
    // **WI 372:** `name`/`active` majú doterajšiu semantiku `COALESCE`
    // (chýbajúci kľúč = no-op, a ani jedno sa nedá vymazať), daňové stĺpce
    // sú **voliteľné** — prítomný kľúč nastavíme, `null` ich **vymaže** na
    // NULL. `COALESCE` to nevie vysloviť, preto dynamický SET (rovnaký
    // vzor ako `invoices::apply_update` a jeho `set_opt_text`).
    let mut sets: Vec<String> = Vec::new();
    let mut vals: Vec<rusqlite::types::Value> = Vec::new();
    if let Some(name) = op
        .data
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .map(str::to_string)
    {
        sets.push(format!("name = ?{}", vals.len() + 1));
        vals.push(rusqlite::types::Value::Text(name));
    }
    if let Some(active) = op.data.get("active").and_then(Value::as_bool) {
        sets.push(format!("active = ?{}", vals.len() + 1));
        vals.push(rusqlite::types::Value::Integer(i64::from(active)));
    }
    for field in tax_data::TAX_FIELDS {
        if op.data.get(field).is_some() {
            sets.push(format!("{field} = ?{}", vals.len() + 1));
            vals.push(match tax_raw(&op.data, field) {
                Some(s) => rusqlite::types::Value::Text(s),
                None => rusqlite::types::Value::Null,
            });
        }
    }
    sets.push("version = version + 1".to_string());
    let sql = format!(
        "UPDATE fin_payee SET {} WHERE book_id = ?{} AND payee_id = ?{}",
        sets.join(", "),
        vals.len() + 1,
        vals.len() + 2
    );
    vals.push(rusqlite::types::Value::Text(op.book_id.clone()));
    vals.push(rusqlite::types::Value::Text(text_of(op, "payee_id")?));
    let refs: Vec<&dyn rusqlite::ToSql> = vals
        .iter()
        .map(|v| v as &dyn rusqlite::ToSql)
        .collect();
    conn.execute(&sql, refs.as_slice())?;
    Ok(())
}

fn apply_trash(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    // D-09: žiadny DELETE. Riadok zostáva, meno zostáva, `active` klesne.
    conn.execute(
        "UPDATE fin_payee SET active = 0, version = version + 1 \
         WHERE book_id = ?1 AND payee_id = ?2",
        params![op.book_id, text_of(op, "payee_id")?],
    )?;
    Ok(())
}

/// **WI 339 (F18e rez 4):** zlúčenie. `apply` je čistá deterministická
/// funkcia (D-35) — žiadne `now()`, žiadne čítanie stavu, ktorý by mohol
/// medzi replaymi odlišovať: všetky hodnoty pochádzajú z `op`.
///
/// # Čo všetko sa presúva (zmerané na `origin/main`, nie zo zoznamu karty)
///
/// Karta menuje transakcie, plány a vzory. Skutočné cizie kľúče na
/// `fin_payee.payee_id` sú iné — overené v DDL migráciách:
///
/// | väzba | DDL |
/// |---|---|
/// | `fin_transaction.payee_id` | `accounts.rs` (MIGRATION_V3) |
/// | `fin_tx_split.payee_id` | `splits.rs` (MIGRATION_V6) |
/// | `fin_expense.payee_id` | `expenses.rs` (MIGRATION_V19) |
/// | `fin_invoice.counterparty_id` | `invoices.rs` (MIGRATION_V17) |
/// | `fin_field_value.entity_id` (pole s `entity = 'payee'`) | `fields.rs` (MIGRATION_V7) |
///
/// **Plány a vzory kľúč na príjemcovi nemajú — a nie je čo presúvať:** plán
/// je **metadáta operácie v logu** (`plan_create`/`plan_delete`),
/// `plans::apply` je zámerne no-op a projekcia plán **nematerializuje** —
/// v celom module neexistuje žiadna tabuľka `fin_plan*` (`grep fin_plan` dá
/// nula zásahov v `src/`). `PLAN_CREATE_KEYS` (`plans.rs:105`) sú `plan_id,
/// frequency, weekday, day_of_month, month, account_id, amount, currency,
/// note` — žiadny `payee_id`. **Vzory nie sú entita:**
/// `rest_payees::search_payees` ich odvodzuje z ledgera (hľadané operácie);
/// samostatná tabuľka `fin_schedule` v projekcii nie je (objavuje sa len v
/// `finance_mmex_map.rs`, mapovanie importu z MMEx, nie v logu ani v
/// projkcii).
/// Kritérium „presunú sa plány a vzory“ je preto nad prázdnou množinou:
/// nič nepresúvame a test (`wi339_plan_a_vzor_nemaju_viazu_na_prijemcu`) to
/// dokazuje, nie to predpokladá. Vymyslieť `payee_id` do plánu by znamenalo
/// zmenit schema mimo karty.
///
/// # Prečo zdroj nemizne
///
/// Posledný UPDATE je `active = 0` — tá istá operácia ako `apply_trash`.
/// Fyzické `DELETE` by (a) porušilo D-09/D-35, (b) zanechalo cizie kľúče,
/// ktoré v SQLite nie sú vynútené (žiadny `REFERENCES`), teda tichú
/// referenčnú dziery, a (c) odlišilo by replay od živého stavu. Riadok
/// zostáva v tabuľke, len je neaktívny — presne to `payee_trash` robí.
///
/// Vedľajší účinok, ktorý treba vedieť: parciálny index `fin_payee_name`
/// platí `WHERE active = 1`, takže merge **uvoľní meno** zdrojového
/// príjemcu. Nový príjemca s tým istým menom potom vzniknúť môže — a je to
/// správne, zhodné so správaním `payee_trash`.
fn apply_merge(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let from = text_of(op, "from_payee_id")?;
    let into = text_of(op, "into_payee_id")?;
    let book = op.book_id.as_str();

    // 1. transakcie — hlavná väzba, stĺpec priamo na príjemcovi.
    conn.execute(
        "UPDATE fin_transaction SET payee_id = ?1 WHERE book_id = ?2 AND payee_id = ?3",
        params![into, book, from],
    )?;
    // 2. delenia transakcie — `payee_id` je aj v `fin_tx_split`, bez tohto
    //    kroku by časť transakcie ukazovala na mŕtveho príjemcu.
    conn.execute(
        "UPDATE fin_tx_split SET payee_id = ?1 WHERE book_id = ?2 AND payee_id = ?3",
        params![into, book, from],
    )?;
    // 3. výdavky (F20.3) — karta o nich nič nepíše, ale väzba existuje.
    conn.execute(
        "UPDATE fin_expense SET payee_id = ?1 WHERE book_id = ?2 AND payee_id = ?3",
        params![into, book, from],
    )?;
    // 4. faktúry — väzba sa volá `counterparty_id` (odberateľ/dodávateľ) a
    //    brána ju overuje v `fin_payee` (`check_counterparty`). Presúvame obe
    //    `kind`; kolíziu čísla rieši brána pred appendom, nie index tu.
    conn.execute(
        "UPDATE fin_invoice SET counterparty_id = ?1 WHERE book_id = ?2 AND counterparty_id = ?3",
        params![into, book, from],
    )?;
    // 5. vlastné polia (F18d). `entity_id` je generické — siahame len na
    //    hodnoty polí, ktorých DEFINÍCIA viaže na príjemcu, inak by sme
    //    presunuli aj hodnoty transakcie či účtu, ktoré s príjemcom nemajú
    //    nič spoločné. `value` sa nemení, preto nemeníme ani `updated_at`,
    //    `updated_by` ani `version`: mení sa vlastník hodnoty, nie hodnota,
    //    a audit tejto zmeny je operácia v logu.
    conn.execute(
        "UPDATE fin_field_value SET entity_id = ?1 \
         WHERE book_id = ?2 AND entity_id = ?3 \
           AND field_id IN (SELECT field_id FROM fin_field_def \
                            WHERE book_id = ?2 AND entity = 'payee')",
        params![into, book, from],
    )?;
    // 6. zdroj do koša (D-09). Nie DELETE — riadok zostáva a `version`
    //    rastie, aby bol merge viditeľný v súčte aj v klientskom
    //    optimistic-lock kurze.
    conn.execute(
        "UPDATE fin_payee SET active = 0, version = version + 1 WHERE book_id = ?1 AND payee_id = ?2",
        params![book, from],
    )?;
    Ok(())
}

// --- súčet a rebuild ----------------------------------------------------

/// Príjemcovia patria do súčtu knihy: rebuild, ktorý by o nich nič netvrdil,
/// by dal rovnaký súčet pre knihu s príjemcami aj bez nich.
///
/// `active` je v feede **zámerne**: vypnutý príjemca je iný obsah knihy ako
/// aktívny. Súčet, ktorý by to nerozlíšil, by tvrdil, že `payee_trash` je
/// totážny so stavom pred ním — a to nie je pravda (D-09 mení stav, nie
/// absenciu). Nový feed mení definíciu súčtu → bump `FIN_PROJECTION_VERSION`
/// (feed hashuje aj label prázdnej tabuľky, takže sa mení súčet každej knihy).
pub fn checksum_feed(
    feed: &mut dyn FnMut(&str, &str, usize) -> Result<(), StoreError>,
) -> Result<(), StoreError> {
    // **WI 372 (časť a):** štyri daňové stĺpce protistrany idú **do feedu**.
    // Dôvod nie je okrasný: `fin_payee` sa mení operáciami (`payee_create`/
    // `payee_update`), a feed, ktorý mlčí o obsahu, ktorý operácie píšu, je
    // presne ten defekt, ktorý meria `wi124_rebuild_z_logu_zahrna_prijemcov`
    // — rebuild by dal rovnaký súčet pre knihu s IČOM aj bez neho. Preto
    // bump `FIN_PROJECTION_VERSION` 18 → 19 (D-35/D-59). Poradie stĺpcov je
    // súčasťou definície súčtu: nové stĺpce sú **na konci** zoznamu a
    // `ORDER BY payee_id` sa nemení.
    feed(
        "fin_payee",
        "SELECT payee_id, name, active, created_at, version, \
                ico, dic, ic_dph, iban \
         FROM fin_payee WHERE book_id = ?1 ORDER BY payee_id",
        9,
    )
}
