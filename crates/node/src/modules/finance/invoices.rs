//! Faktúry — vydané a prijaté (F20.1, WI 262; doc 1127).
//!
//! Karta: faktúry ako samostatná entita knihy s polozkami. Doteraz boli
//! «faktúrou» len transakcia — bez čísla, bez splatnosti, bez poloziek.
//! To nestaci: faktúra má **cislo** (unikátne v knihe, bez ohladu na
//! velkost pismen), **dátum a splatnost**, **odberatela/dochadzajuceho**
//! (odkaz na `fin_payee`, nie volny TEXT) a **polozky** (seq, popis,
//! mnozstvo, jednotková cena). Transakcia zostáva — faktúra je iná
//! entita a tento rez ju neprepája (žiadny `txn_id`), prepojenie je
//! nasledujúci rez.
//!
//! Zásady, ktoré tento modul stráže:
//! - **D-35:** peniaze sú **i64 v minimálnych jednotkách** (`amount_minor`,
//!   `tax_minor`, `unit_price_minor`), nikdy `f64`; aplikácia `apply` je
//!   čistá deterministická funkcia logu — žiadne `now()`, žiadny drift.
//!   **Súčet položiek je invariant** voči `amount_minor` (M1 nález #3237 —
//!   predchádzajúce rozhodnutie „nie je invariant, rieši to UI“ je **zrušené**):
//!   `amount_minor` je **suma vrátane dane**, teda bez `tax_minor`
//!   `subtotal == amount_minor`, s `tax_minor` `subtotal + tax_minor ==
//!   amount_minor`, kde `subtotal = Σ item_subtotal_i`. Nezhoda je menovitý
//!   kód `invoice_sum_mismatch` a v detailu sú **obe** hodnoty (rovnaký vzor
//!   ako `split_sum_mismatch`, `splits.rs:251`). Invariant nezamietava
//!   doklady s ROUNDovaním — zaokrúhľovanie položky je **fixné a pinované**
//!   ([`item_subtotal`]), takže UI aj brána počítajú tou istou vetou.
//! - **D-09:** koš je `trashed_on`, nikdy `DELETE`. Položky sa pri
//!   nahradení mazu — nie sú samostatnou entitou s životným cyklom,
//!   sú dcérou faktúry a ich nová verzia je nahradenie starej (rovnaké
//!   pravidlo ako `fin_tx_split` pri `txn_update`).
//! - **D-37:** tvar validuje `validate_shape` (WS aj REST tou istou
//!   funkciou), stav a rolu `gate` — žiadne druhé pravidlá na REST ceste.
//! - **D-64/D-126:** odmietnutia majú menovité kódy (`invoice_number_exists`,
//!   `counterparty_not_found`, `invoice_item_seq`, `invoice_trashed`,
//!   `invoice_counterparty_required`, `invoice_sum_mismatch`, …);
//!   statusy sú abeceda D-126 (forma dopytu 400, existencia referencie 404,
//!   konflikt so stavom knihy 409).
//! - **D-62:** číslo migrácie viaže poradie merge. Toto číslo je **dočasné**
//!   (vid komentár pri migrácii).

use super::fields::req_str;
use super::accounts::{is_iso_date, reject_unknown_keys, req_uuid, text_of};
use super::tax_data;
use super::{categories, role_allows, FinOp, ModuleOpError, ParseMode, StoreError};
use rusqlite::{params, types::Value as SqlValue, Connection, OptionalExtension};
use serde_json::Value;

/// Migrácia **V17**.
///
/// Číslo podľa poradia mergeov (D-62, #3243): V16 `fin_transfer_link` (WI 263)
/// je v maine skôr, faktúry idú na V17 — ladder `V1..=V17` bez dier.
///
/// D-62 viaže číslo na **poradie merge**, nie na poradie karty:
/// `apply_module_migrations` aplikuje len `version > stored && version <=
/// binary_version`, takže duplicitné alebo nižšie číslo by migráciu **ticho
/// preskočilo** a tabuľka faktúr by nikdy nevznikla. Ladder musí byť bez dier
/// (`1..=FIN_SCHEMA_VERSION`), merané strážou
/// `d62_finance_ladder_matches_schema_version`.
///
/// DDL presne podľa karty (doc 1127). `version` stĺpec tu **nie je** —
/// karta ho nedefinuje a optimistic locking faktúr je otvorená otázka
/// (pridanie stĺpca, ktorý nič nečíta, by znamenal hashovať v súčte údaj,
/// ktorý nikto nespravuje).
///
/// Unikátnosť čísla je **druhovo citlivá** (M1 nález #3237). Pôvodný jeden
/// index `(book_id, number)` cez `trashed_on IS NULL` bol zle dvakrát:
/// vydané „FA-1“ a prijaté „FA-1“ sú **dva rôzne doklady** a nemôžu si
/// navzájom zabrať číslo, a naopak dve prijaté faktúry **toho istého**
/// odberateľa s tým istým číslom sú duplicita, ktorú jeden kind-agnostický
/// kľúč nedokáže rozlíšiť. Preto sú indexy **dva parciálne**:
/// - `fin_invoice_number_issued (book_id, kind, number)`
///   `WHERE trashed_on IS NULL AND kind = 'issued'`,
/// - `fin_invoice_number_received (book_id, kind, counterparty_id, number)`
///   `WHERE trashed_on IS NULL AND kind = 'received'`.
///
/// Kľúč `received` nesmie byť bez `counterparty_id` — bez neho by dve
/// prijaté doklady od **rôznych** odberateľov boli kolízia. Preto je
/// odberateľ pre `received` povinný a strážia ho **dve** miesta: brána
/// menovito (`invoice_counterparty_required`, 400) a tabuľkový CHECK ako
/// poistka pri priamomápise do projekcie. To, že CHECK nie je okrasný,
/// ukazuje sám index: v unikátnom indexi SQLite `NULL` **nikdy** nesedí s
/// `NULL`, takže riadok `received` bez odberateľa by unikátnosť obišiel
/// úplne — CHECK túto dieru zaviera.
///
/// Brána overuje tú istú podmienku pred appendom a navyše bez ohľadu na
/// veľkosť písmen (`lower(number)`), aby dôvod bol menovite
/// `invoice_number_exists`, nie chyba indexu. Index rozlišuje veľkosť
/// písmen, brána nie — to je zámer: index je poistka proti presnej
/// kolízii, brána je autorita pre case-insensitive pravidlo (rovnaká
/// hierarchia ako `fin_payee_name`, kde index stráže `lower(name)`). Koš
/// číslo uvoľní (parciálna podmienka), takže sa po vyhodení faktúry dá
/// použiť znova — D-09 maže len stav, nie minulosť.
pub const MIGRATION_V17: &str = "
CREATE TABLE fin_invoice (
  book_id         TEXT NOT NULL,
  invoice_id      TEXT NOT NULL,
  kind            TEXT NOT NULL CHECK(kind IN ('issued','received')),
  counterparty_id TEXT,
  number          TEXT NOT NULL,
  date            TEXT NOT NULL,
  due_date        TEXT,
  amount_minor    INTEGER NOT NULL,
  currency        TEXT NOT NULL,
  tax_minor       INTEGER,
  note            TEXT NOT NULL DEFAULT '',
  trashed_on      TEXT,
  PRIMARY KEY (book_id, invoice_id),
  CHECK ((kind = 'issued') OR (kind = 'received' AND counterparty_id IS NOT NULL))
) STRICT;
CREATE UNIQUE INDEX fin_invoice_number_issued ON fin_invoice (book_id, kind, number) WHERE trashed_on IS NULL AND kind = 'issued';
CREATE UNIQUE INDEX fin_invoice_number_received ON fin_invoice (book_id, kind, counterparty_id, number) WHERE trashed_on IS NULL AND kind = 'received';
CREATE INDEX fin_invoice_kind ON fin_invoice (book_id, kind, date);
CREATE TABLE fin_invoice_item (
  book_id           TEXT NOT NULL,
  invoice_id        TEXT NOT NULL,
  item_id           TEXT NOT NULL,
  seq               INTEGER NOT NULL,
  description       TEXT NOT NULL,
  qty_x1000         INTEGER NOT NULL,
  unit_price_minor  INTEGER NOT NULL,
  category_id       TEXT,
  PRIMARY KEY (book_id, invoice_id, item_id)
) STRICT;
CREATE UNIQUE INDEX fin_invoice_item_seq ON fin_invoice_item (book_id, invoice_id, seq);
";

/// Ladder-entry alias (stabilné meno migrácie podľa karty, presčíslené na V17).
/// SQL je **jedina konštanta** ([`MIGRATION_V17`]); táto funkcia je len
/// stabilné meno, pod ktorým sa migrácia hľadá v reči karty.
pub fn migration_v17_invoices() -> &'static str {
    MIGRATION_V17
}

pub const INVOICE_OP_TYPES: [&str; 2] = ["invoice_create", "invoice_update"];

pub fn is_invoice_op(op_type: &str) -> bool {
    INVOICE_OP_TYPES.contains(&op_type)
}

/// Dĺžkové stropy. Karta píše 500 pre `note` a 200 pre `description`;
/// `number` strop nedáva — bez neho by 1 MB «číslo» znehodnotilo index aj
/// výpis (rovnaký dôvod ako `MAX_NAME` pri príjemcoch). Faktúra má číslo
/// krátke, storo je 100.
const MAX_NUMBER: usize = 100;
const MAX_NOTE: usize = 500;
const MAX_DESC: usize = 200;

/// **WI 372 (časť a):** menovitý kód zlého dátumu dodania. Vlastný, nie
/// `invoice_date` — klient vetví podľa kódu (D-126/D-127) a karta rozlišuje
/// lehotu od dodania. Hlavička je zároveň **posledná položka** `REJECT_CODES`
/// (`rest_accounts.rs`), D-126: vložiť doprostred môže ticho ukradnúť
/// `contains` zápas inej položke.
pub const CODE_INVOICE_DELIVERY_DATE: &str = "invoice_delivery_date";

// --- tvary (bez prístupu k DB) --------------------------------------------

/// `kind` je uzaviereny vycet. Zlyhanie ma vlastny kod (`invoice_kind`),
/// nie fallback `rejected` — FE vetvi podla kodu (D-68).
fn req_kind(data: &Value, key: &str) -> Result<String, ModuleOpError> {
    let s = req_str(data, key)?;
    if !matches!(s, "issued" | "received") {
        return Err(ModuleOpError::new(
            "invoice_kind: kind musi byt 'issued' alebo 'received'",
        ));
    }
    Ok(s.to_string())
}

/// Cislo dokladu: povinny neprazdny retazec bez riadiacych znakov, strop
/// `MAX_NUMBER`. Ulozene je **orezane** — brána pocitala kolíziu s tou
/// istou hodnotou (rovnake pravidlo ako `valid_payee_name` pri prijemcoch).
fn req_number(data: &Value, key: &str) -> Result<String, ModuleOpError> {
    let s = req_str(data, key)?;
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_NUMBER {
        return Err(ModuleOpError::new(format!(
            "invoice_number: {key} musi byt 1..{MAX_NUMBER} znakov (vratanane medzier)"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(ModuleOpError::new(
            "invoice_number: cislo nesmie obsahovat riadiace znaky",
        ));
    }
    Ok(trimmed.to_string())
}

/// Dátum s vlastným kodom (`invoice_date`), format straze `is_iso_date`.
fn req_date(data: &Value, key: &str) -> Result<String, ModuleOpError> {
    let s = req_str(data, key)?;
    if !is_iso_date(s) {
        return Err(ModuleOpError::new(format!(
            "invoice_date: {key} musi byt ISO datum YYYY-MM-DD"
        )));
    }
    Ok(s.to_string())
}

/// Volitelny datum: `None` = kľúč chýba alebo je null. Pre **update**
/// znamená null «vymaž» (stĺpec je NULL-able), pre create «nemám».
fn opt_date_of(data: &Value, key: &str) -> Result<Option<String>, ModuleOpError> {
    match data.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            if !is_iso_date(s) {
                return Err(ModuleOpError::new(format!(
                    "invoice_date: {key} musi byt ISO datum YYYY-MM-DD"
                )));
            }
            Ok(Some(s.clone()))
        }
        Some(_) => Err(ModuleOpError::new(format!(
            "invoice_date: {key} musi byt retazec alebo null"
        ))),
    }
}

/// **WI 372 (časť a):** `delivery_date` — dátum dodania/plnenia. Ten istý
/// tvar ako `due_date` (ISO `YYYY-MM-DD`, `is_iso_date`), ale **vlastný
/// menovitý kód** `invoice_delivery_date`, nie `invoice_date`. Dôvod nie je
/// okrasný: karta WI 372 chce, aby si klient rozlíšil „zlý dátum dodania“ od
/// „zlej lehoty“ (D-126/D-127: klient vetví podľa menovitého kódu, nie podľa
/// voľného textu správy). Hlavička `invoice_delivery_date` **neobsahuje**
/// `invoice_date` — po `invoice_` nasleduje `delivery` — preto ju mapovanie
/// v `REJECT_CODES` (prvý `contains` vyhráva) nesmie zmýliť ani poradie.
fn opt_date_of_code(
    data: &Value,
    key: &str,
    code: &str,
) -> Result<Option<String>, ModuleOpError> {
    match data.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            if !is_iso_date(s) {
                return Err(ModuleOpError::new(format!(
                    "{code}: {key} musi byt ISO datum YYYY-MM-DD"
                )));
            }
            Ok(Some(s.clone()))
        }
        Some(_) => Err(ModuleOpError::new(format!(
            "{code}: {key} musi byt retazec alebo null"
        ))),
    }
}

/// Mena: zrkadli pravidlo účtov — `is_currency` (3 velke ASCII pismená),
/// **nie** existenciu v `fin_currency` (účty ju tiež nekontrolujú; register
/// škál slúži na desatinné miesta, nie na validáciu kódu — D-35 drží
/// peniaze v i64, škála sa k faktúre v tomto reze nevztahuje).
fn req_currency(data: &Value, key: &str) -> Result<String, ModuleOpError> {
    let s = req_str(data, key)?;
    if s.len() != 3 || !s.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err(ModuleOpError::new(
            "invoice_currency: currency musí byť 3 veľké písmená (ISO 4217 alebo vlastná)",
        ));
    }
    Ok(s.to_string())
}

/// i64 **ako JSON integer** — `as_i64` odmieta `12.5` aj `1e9`, takže
/// plovúca čiarka sa k faktúre nedostane ani omylom (D-35). `code` je
/// menovitý kód pola (D-64): `invoice_amount` a `invoice_tax` sú dve
/// rôzne polia a klient potrebuje vedieť, ktoré.
fn req_i64(data: &Value, key: &str, code: &str) -> Result<i64, ModuleOpError> {
    data.get(key)
        .and_then(Value::as_i64)
        .ok_or_else(|| ModuleOpError::new(format!("{code}: {key} musi byt cele cislo")))
}

/// i64 na **NULL-able** stĺpci (update): absencia = no-op, `null` = vymaz,
/// integer = nastav.
fn opt_i64_clear(data: &Value, key: &str, code: &str) -> Result<(), ModuleOpError> {
    match data.get(key) {
        None | Some(Value::Null) => Ok(()),
        Some(v) if v.as_i64().is_some() => Ok(()),
        Some(_) => Err(ModuleOpError::new(format!(
            "{code}: {key} musi byt cele cislo alebo null"
        ))),
    }
}

/// i64 na **NOT NULL** stĺpci (update): `null` nie je vymazanie — stĺpec
/// sa vymazať nedá a nefalšujeme hodnotu, ktorú klient neposlal (D-64).
/// Absencia je no-op.
fn req_i64_present(data: &Value, key: &str, code: &str) -> Result<(), ModuleOpError> {
    if data.get(key).is_some() {
        req_i64(data, key, code)?;
    }
    Ok(())
}

/// `note`: voliteľná, strop 500 (karta), bez riadiacich znakov (poznamka
/// sa vypisuje v UI aj exporte). Null = vymaz na `''` (stĺpec NOT NULL
/// DEFAULT ” — nedá sa vymazať do NULL, len do prázdneho retazca).
fn invoice_note_text(data: &Value, key: &str) -> Result<String, ModuleOpError> {
    let Some(Value::String(s)) = data.get(key) else {
        return Ok(String::new());
    };
    if s.chars().count() > MAX_NOTE {
        return Err(ModuleOpError::new(format!(
            "invoice_note: {key} muze mat najviac {MAX_NOTE} znakov"
        )));
    }
    if s.chars().any(char::is_control) {
        return Err(ModuleOpError::new(
            "invoice_note: poznamka nesmie obsahovat riadiace znaky",
        ));
    }
    Ok(s.clone())
}

/// Jeden riadok polozky. `item_id` je UUID z dopytu (REST ho generuje,
/// WS ho posiela — rovnako ako `invoice_id`/`payee_id`).
fn item_shape(v: &Value) -> Result<(), ModuleOpError> {
    let Some(obj) = v.as_object() else {
        return Err(ModuleOpError::new("invoice_items: polozka musi byt objekt"));
    };
    req_uuid(v, "item_id")?;
    if obj.get("seq").and_then(Value::as_i64).is_none() {
        return Err(ModuleOpError::new(
            "invoice_item_seq: seq musi byt cele cislo",
        ));
    }
    let desc = obj
        .get("description")
        .and_then(Value::as_str)
        .ok_or_else(|| ModuleOpError::new("invoice_items: description musi byt retazec"))?;
    let trimmed = desc.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_DESC {
        return Err(ModuleOpError::new(format!(
            "invoice_items: description musi byt 1..{MAX_DESC} znakov"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(ModuleOpError::new(
            "invoice_items: description nesmie obsahovat riadiace znaky",
        ));
    }
    // `qty_x1000` muze byt zaporny (vratenie, dobropis), cena nie.
    if obj.get("qty_x1000").and_then(Value::as_i64).is_none() {
        return Err(ModuleOpError::new(
            "invoice_items: qty_x1000 musi byt cele cislo (zaporne povolene)",
        ));
    }
    match obj.get("unit_price_minor").and_then(Value::as_i64) {
        Some(n) if n >= 0 => {}
        Some(_) => {
            return Err(ModuleOpError::new(
                "invoice_items: unit_price_minor musi byt nezaporne cele cislo",
            ))
        }
        None => {
            return Err(ModuleOpError::new(
                "invoice_items: unit_price_minor musi byt cele cislo",
            ))
        }
    }
    match obj.get("category_id") {
        None | Some(Value::Null) => {}
        Some(Value::String(s)) => {
            if !super::is_uuid(s) {
                return Err(ModuleOpError::new(
                    "fin.op: data.category_id musi byt UUID (lowercase)",
                ));
            }
        }
        Some(_) => {
            return Err(ModuleOpError::new(
                "fin.op: data.category_id musi byt retazec alebo null",
            ))
        }
    }
    reject_unknown_keys(
        v,
        &[
            "item_id",
            "seq",
            "description",
            "qty_x1000",
            "unit_price_minor",
            "category_id",
        ],
        ParseMode::Live,
    )?;
    Ok(())
}

/// Zoznam poloziek: tvar kazdej + **seq unikátne a zoznam neprazdny**
/// (karta: `invoice_item_seq`). Duplicita seq je chyba dopytu (400), nie
/// konflikt so stavom knihy — rovnaká abeceda ako `split_id_duplicate`.
/// Prázdne `[]` je odmietnuté: faktúra bez poloziek je nezmysel a
/// `items: []` by ticho zmazal polozky pri update.
fn items_shape(data: &Value) -> Result<(), ModuleOpError> {
    let Some(arr) = data.get("items") else {
        return Ok(());
    };
    let Some(list) = arr.as_array() else {
        return Err(ModuleOpError::new("invoice_items: items musi byt zoznam"));
    };
    if list.is_empty() {
        return Err(ModuleOpError::new(
            "invoice_item_seq: items nesmie byt prazdny zoznam",
        ));
    }
    let mut seen: Vec<i64> = Vec::with_capacity(list.len());
    for v in list {
        item_shape(v)?;
        let seq = v.get("seq").and_then(Value::as_i64).unwrap_or_default();
        if seen.contains(&seq) {
            return Err(ModuleOpError::new(format!(
                "invoice_item_seq: seq {seq} sa v zozname opakuje"
            )));
        }
        seen.push(seq);
    }
    Ok(())
}

/// Tvar `data` **bez stavu knihy**. Volá ju `parse_op`, teda WS aj REST
/// tou istou funkciou (D-37). `mode` (WI 170, #1788): stráž neznámych
/// kľúčov beží len v `Live`; pravidlá tvaru na oboch režimoch.
pub fn validate_shape(op_type: &str, data: &Value, mode: ParseMode) -> Result<(), ModuleOpError> {
    match op_type {
        "invoice_create" => {
            req_uuid(data, "invoice_id")?;
            req_kind(data, "kind")?;
            req_number(data, "number")?;
            req_date(data, "date")?;
            opt_date_of(data, "due_date")?;
            // **WI 372 (časť a):** dátum dodania — voliteľný, vlastný kód.
            opt_date_of_code(data, "delivery_date", CODE_INVOICE_DELIVERY_DATE)?;
            match data.get("counterparty_id") {
                None | Some(Value::Null) => {}
                Some(Value::String(s)) => {
                    if !super::is_uuid(s) {
                        return Err(ModuleOpError::new(
                            "fin.op: data.counterparty_id musi byt UUID (lowercase)",
                        ));
                    }
                }
                Some(_) => {
                    return Err(ModuleOpError::new(
                        "fin.op: data.counterparty_id musi byt retazec alebo null",
                    ))
                }
            }
            let amount = req_i64(data, "amount_minor", "invoice_amount")?;
            if amount == 0 {
                return Err(ModuleOpError::new(
                    "invoice_amount: amount_minor nesmie byt nula (nulova faktura je pusta)",
                ));
            }
            req_currency(data, "currency")?;
            if let Some(t) = data.get("tax_minor") {
                if !t.is_null() {
                    let tax = req_i64(data, "tax_minor", "invoice_tax")?;
                    if tax < 0 {
                        return Err(ModuleOpError::new(
                            "invoice_tax: tax_minor musi byt nezaporne cele cislo",
                        ));
                    }
                }
            }
            invoice_note_text(data, "note")?;
            items_shape(data)?;
            reject_unknown_keys(
                data,
                &[
                    "invoice_id",
                    "kind",
                    "number",
                    "date",
                    "due_date",
                    // **WI 372 (časť a):** aditívny kľúč — bez neho v zozname
                    // by `reject_unknown_keys` (Live) odmietol platný dopyt.
                    "delivery_date",
                    "counterparty_id",
                    "amount_minor",
                    "currency",
                    "tax_minor",
                    "note",
                    "items",
                ],
                mode,
            )?;
        }
        "invoice_update" => {
            req_uuid(data, "invoice_id")?;
            // `kind` je na **update nemenný** — aplikácia ho neprepisuje a
            // brána ho odmietne, ak sa nezhoduje s uloženým (rovnaká
            // abeceda ako `type_immutable` pri účtoch a
            // `field_kind_immutable` pri poliach). Prítomný a zhodný je
            // len potvrdenie.
            if data.get("kind").is_some() {
                req_kind(data, "kind")?;
            }
            if data.get("number").is_some() {
                req_number(data, "number")?;
            }
            if data.get("date").is_some() {
                req_date(data, "date")?;
            }
            opt_date_of(data, "due_date")?;
            // **WI 372 (časť a):** `null` = vymaž (stĺpec je voliteľný),
            // absencia = žiadna zmena — tá istá abeceda ako `due_date`.
            // Snímka daňových údajov sa na updatte **neprepisuje**: vystavená
            // faktúra je právny doklad (#5772), mení sa len to, čo karta
            // pripúšťa.
            opt_date_of_code(data, "delivery_date", CODE_INVOICE_DELIVERY_DATE)?;
            match data.get("counterparty_id") {
                None | Some(Value::Null) => {}
                Some(Value::String(s)) => {
                    if !super::is_uuid(s) {
                        return Err(ModuleOpError::new(
                            "fin.op: data.counterparty_id musi byt UUID (lowercase)",
                        ));
                    }
                }
                Some(_) => {
                    return Err(ModuleOpError::new(
                        "fin.op: data.counterparty_id musi byt retazec alebo null",
                    ))
                }
            }
            req_i64_present(data, "amount_minor", "invoice_amount")?;
            if data.get("currency").is_some() {
                req_currency(data, "currency")?;
            }
            opt_i64_clear(data, "tax_minor", "invoice_tax")?;
            invoice_note_text(data, "note")?;
            items_shape(data)?;
            // `trashed_on`: koš F18c — retazec = dátum vyhodenia, null =
            // obnova, absencia = žiadna zmena koša.
            if data.get("trashed_on").is_some() {
                opt_date_of(data, "trashed_on")?;
            }
            reject_unknown_keys(
                data,
                &[
                    "invoice_id",
                    "kind",
                    "number",
                    "date",
                    "due_date",
                    // **WI 372 (časť a):** aditívny kľúč (pozri create).
                    "delivery_date",
                    "counterparty_id",
                    "amount_minor",
                    "currency",
                    "tax_minor",
                    "note",
                    "items",
                    "trashed_on",
                ],
                mode,
            )?;
        }
        _ => {}
    }
    Ok(())
}

// --- čítanie ------------------------------------------------------------

type InvoiceRow = (
    String,
    String,
    Option<String>,
    String,
    Option<String>,
    i64,
    String,
    Option<i64>,
    String,
    Option<String>,
);

fn invoice_row(
    conn: &Connection,
    book_id: &str,
    invoice_id: &str,
) -> Result<Option<InvoiceRow>, ModuleOpError> {
    conn.query_row(
        "SELECT kind, number, counterparty_id, date, due_date, amount_minor, currency, \
                tax_minor, note, trashed_on \
         FROM fin_invoice WHERE book_id = ?1 AND invoice_id = ?2",
        params![book_id, invoice_id],
        |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
                r.get(9)?,
            ))
        },
    )
    .optional()
    .map_err(|e| ModuleOpError::new(format!("faktury: {e}")))
}

/// Voľnosť čísla v knihe **bez ohľadu na veľkosť písmen**, len medzi
/// **nevyhodenými** faktúrami **toho istého druhu** — a pre `received` aj
/// **toho istého odberateľa**. Presne podmienky oboch parciálnych unikátnych
/// indexov (V17, M1 #3237): `fin_invoice_number_issued`
/// `(book_id, kind, number)` a `fin_invoice_number_received`
/// `(book_id, kind, counterparty_id, number)`. Brána by inak pýtala niečo
/// iné, než index stráže — a prejavilo by sa to ako chyba indexu namiesto
/// hlasného kódu.
///
/// `counterparty` sa posiela aj pre `issued` (tam sa ignoruje): volajúci
/// nemusí robiť dve vetvy a `require_counterparty_for_received` už predtým
/// zaistil, že pre `received` je `Some`.
fn invoice_id_by_number(
    conn: &Connection,
    book_id: &str,
    kind: &str,
    counterparty: Option<&str>,
    number: &str,
) -> Result<Option<String>, ModuleOpError> {
    let found = if kind == "received" {
        conn.query_row(
            "SELECT invoice_id FROM fin_invoice \
             WHERE book_id = ?1 AND kind = 'received' AND counterparty_id = ?2 \
               AND lower(number) = lower(?3) AND trashed_on IS NULL",
            params![book_id, counterparty, number],
            |r| r.get::<_, String>(0),
        )
        .optional()
    } else {
        conn.query_row(
            "SELECT invoice_id FROM fin_invoice \
             WHERE book_id = ?1 AND kind = 'issued' AND lower(number) = lower(?2) \
               AND trashed_on IS NULL",
            params![book_id, number],
            |r| r.get::<_, String>(0),
        )
        .optional()
    }
    .map_err(|e| ModuleOpError::new(format!("faktury: {e}")))?;
    Ok(found)
}

/// **M1 #3237:** faktúra druhu `received` **musí** mať odberateľa. Bez
/// neho nie je doklad dokončený (nie je známa druhá strana) a parciálny
/// unikátny index `fin_invoice_number_received` by nemal kľúč — `NULL` sa
/// v unikátnom indexi SQLite nezhoduje nikdy, takže by sa duplicitné
/// prijaté doklady navzájom nevideli. Brána to povie **menovito a vopred**
/// (`invoice_counterparty_required`, 400 = forma dopytu, D-126); tabuľkový
/// CHECK je poistka pre priamy zápis, nie primárne oznámenie.
fn require_counterparty_for_received(
    kind: &str,
    counterparty: Option<&str>,
) -> Result<(), ModuleOpError> {
    if kind == "received" && counterparty.is_none() {
        return Err(ModuleOpError::new(
            "invoice_counterparty_required: faktura druhu 'received' musi mat odberatela (counterparty_id)",
        ));
    }
    Ok(())
}

/// Odkaz na odberateľa/dochadzajuceho: musí existovať v `fin_payee` a
/// **nie byť v koši** (`active = 1` — F18e koš príjemcu). Karta definuje
/// pre obe vetvy **jeden** menovitý kód `counterparty_not_found`: klient
/// sa rozhoduje podľa kódu (D-68) a pre neho je rozdiel «neexistuje» vs.
/// «je v koši» jeden dôvod — odkaz sa nedá použiť. (Paralelný
/// `payee_inactive` pri transakciách je iná karta a iné meno; zlučovať
/// ich teraz nie je potrebné a karta to nežiadala.)
fn check_counterparty(conn: &Connection, book_id: &str, id: &str) -> Result<(), ModuleOpError> {
    let active: Option<i64> = conn
        .query_row(
            "SELECT active FROM fin_payee WHERE book_id = ?1 AND payee_id = ?2",
            params![book_id, id],
            |r| r.get::<_, i64>(0),
        )
        .optional()
        .map_err(|e| ModuleOpError::new(format!("faktury: {e}")))?;
    match active {
        None => Err(ModuleOpError::new(format!(
            "counterparty_not_found: odberateľ {id} v knihe neexistuje"
        ))),
        Some(0) => Err(ModuleOpError::new(format!(
            "counterparty_not_found: odberateľ {id} je v koši (zrušený príjemca sa nedá priradiť)"
        ))),
        Some(_) => Ok(()),
    }
}

/// Odkazy z položiek na kategórie — **jediné miesto** rozhoduje (existencia
/// aj koš), a to `categories::check_category_ids`; duplicovať pravidlo tu by
/// znamenalo dve pravdy o jednom pravidle (D-37).
fn check_item_categories(conn: &Connection, op: &FinOp) -> Result<(), ModuleOpError> {
    let Some(list) = op.data.get("items").and_then(Value::as_array) else {
        return Ok(());
    };
    let ids: Vec<Option<String>> = list
        .iter()
        .map(|v| {
            v.get("category_id")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    categories::check_category_ids(conn, &op.book_id, &ids)
}

// --- invariant súčtu (M1 nález #3237) -------------------------------------

/// Subtotal **jednej** položky. Vzorec je fixný a pinovaný:
///
/// ```text
/// item_subtotal_i = sign(qty_x1000) * ((abs(qty_x1000) * unit_price_minor + 500) / 1000)
/// ```
///
/// Celočíselná aritmetika, nikdy `f64` (D-35). `qty_x1000` je škála
/// (1000 = 1 kus), `+500` pred celočíselným delením je **half-up na
/// absolútnej hodnote** a znamienko nesie iba množstvo (vrátenie,
/// dobropis) — cena je nezáporná (strážená tvarom). Testy pinujú
/// dôsledky, ktoré Inak UI a brána počítali rôzne:
/// `1 × 1500 → 2` (0.001 × 1500 = 1.5 → 2), `3 × 500 → 2`
/// (0.003 × 500 = 1.5 → 2), `-1 × 1500 → -2` (znamienko sa zachová),
/// `0 × cokolvek → 0`.
///
/// Násobenie beží v `i128`, lebo `abs(qty) * price` môže prerušiť i64
/// (qty 10^15 × cena 10^6 = 10^21). Brána potom porovnáva subtotal s
/// `amount_minor` v `i128`: nikde sa nepretečie ani nepanikári v debug
/// buildu a subtotal, ktorý sa do i64 nezmestí, sa nemôže rovnať i64
/// `amount_minor` — teda je to `invoice_sum_mismatch`, nie tichá chyba.
fn item_subtotal(qty_x1000: i64, unit_price_minor: i64) -> i128 {
    let qty = i128::from(qty_x1000);
    let price = i128::from(unit_price_minor);
    let rounded = (qty.abs() * price + 500) / 1000;
    if qty < 0 {
        -rounded
    } else {
        rounded
    }
}

/// Subtotal položiek **v operácii**. Bez kľúča `items` je to 0 — a to nie je
/// voľnosť: `amount_minor` je nenulový (tvar), takže faktúra bez položiek
/// invariant nesplní a brána ju odmietne. Položky sú teda de facto
/// povinné; `items_shape` ich len nevyžaduje **tvarovo** (D-37: jedna
/// pravda na jednom mieste).
fn items_subtotal_of(data: &Value) -> i128 {
    data.get("items")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .map(|v| {
                    item_subtotal(
                        v.get("qty_x1000")
                            .and_then(Value::as_i64)
                            .unwrap_or_default(),
                        v.get("unit_price_minor")
                            .and_then(Value::as_i64)
                            .unwrap_or_default(),
                    )
                })
                .sum()
        })
        .unwrap_or(0)
}

/// Subtotal **uložených** položiek — pre update, ktorý `items` nepriniesol.
/// Invariant sa vzťahuje na stav **po** operácii, nie na to, čo operácia
/// poslala: update sumy bez položiek musí sedieť k položkám, ktoré v knihe
/// sú.
fn stored_items_subtotal(
    conn: &Connection,
    book_id: &str,
    invoice_id: &str,
) -> Result<i128, ModuleOpError> {
    let mut stmt = conn
        .prepare(
            "SELECT qty_x1000, unit_price_minor FROM fin_invoice_item \
             WHERE book_id = ?1 AND invoice_id = ?2",
        )
        .map_err(|e| ModuleOpError::new(format!("faktury: {e}")))?;
    let rows = stmt
        .query_map(params![book_id, invoice_id], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
        })
        .map_err(|e| ModuleOpError::new(format!("faktury: {e}")))?;
    let mut acc: i128 = 0;
    for row in rows {
        let (qty, price) = row.map_err(|e| ModuleOpError::new(format!("faktury: {e}")))?;
        acc += item_subtotal(qty, price);
    }
    Ok(acc)
}

/// **Invariant súčtu (M1 #3237):** `amount_minor` je **suma vrátane dane**.
/// Bez `tax_minor` (NULL alebo kľúč chýba) platí `subtotal == amount_minor`,
/// s `tax_minor` `subtotal + tax_minor == amount_minor`. Detail nesie **obe**
/// hodnoty — klient bez nich nevie, čo opraviť (rovnaký vzor ako
/// `split_sum_mismatch` pri splite, `splits.rs:251`).
fn check_sum_invariant(
    amount_minor: i64,
    tax_minor: Option<i64>,
    subtotal: i128,
) -> Result<(), ModuleOpError> {
    let total = subtotal + i128::from(tax_minor.unwrap_or(0));
    if total == i128::from(amount_minor) {
        return Ok(());
    }
    let tax_part = match tax_minor {
        Some(t) => format!(" + tax_minor {t}"),
        None => String::new(),
    };
    Err(ModuleOpError::new(format!(
        "invoice_sum_mismatch: sucet poloziek {subtotal}{tax_part} = {total} sa nerovna sume dokladu \
         (amount_minor={amount_minor} vs items_sum={subtotal}, minor units)"
    )))
}

// --- brána --------------------------------------------------------------

pub fn gate(
    conn: &Connection,
    op: &FinOp,
    author: &str,
    book_known: bool,
) -> Result<(), ModuleOpError> {
    if !is_invoice_op(&op.op_type) {
        return Ok(());
    }
    if !book_known {
        return Err(ModuleOpError::new("book_not_found: kniha neexistuje"));
    }
    // rovnaké čítanie role ako `accounts::gate`, `tags::gate`, `payees::gate`
    // — iná cesta by mohla povoliť niečo, čo druhá zamietla (D-37).
    let role = super::member_role(conn, &op.book_id, author)
        .map_err(|e| ModuleOpError::new(e.to_string()))?
        .unwrap_or_default();
    let role = super::canonical_role(&role);
    let action = op.op_type.as_str();
    if !role_allows(role, action) {
        // faktúry **nespravuje** slovník (owner+manager), ale nezapisuje ich
        // ani Člen — matica je owner|manager|accountant. Kód je `not_member`
        // (nie `not_manager`), lebo `require_action` nerozpoznáva invoice
        // operácie ako manage-op a WS aj REST musia hlásiť ten istý kód
        // (D-37).
        return Err(ModuleOpError::new(format!(
            "not_member: role {role} nesmie {action} (faktury zapisuje len Vlastnik/Spravca/Uctovnik)"
        )));
    }

    match action {
        "invoice_create" => {
            let id = req_uuid(&op.data, "invoice_id")?;
            let kind = req_kind(&op.data, "kind")?;
            let number = req_number(&op.data, "number")?;
            let counterparty = op.data.get("counterparty_id").and_then(Value::as_str);
            // **M1 #3237:** `received` bez odberateľa odmietame **skôr**, než
            // vôbec začneme riešiť stav knihy — bez druhej strany nie je
            // doklad dokončený a parciálny index
            // `(book_id, kind, counterparty_id, number)` by nemal kľúč.
            // Tabuľkový CHECK je poistka pre priamy zápis, nie oznámenie.
            require_counterparty_for_received(&kind, counterparty)?;
            if invoice_row(conn, &op.book_id, &id)?.is_some() {
                return Err(ModuleOpError::new(
                    "invoice_exists: invoice_id sa uz pouziva",
                ));
            }
            if invoice_id_by_number(conn, &op.book_id, &kind, counterparty, &number)?.is_some() {
                return Err(ModuleOpError::new(format!(
                    "invoice_number_exists: cislo '{number}' v knihe uz existuje (druh {kind}, bez ohladu na velkost pismen)"
                )));
            }
            if let Some(cp) = counterparty {
                check_counterparty(conn, &op.book_id, cp)?;
            }
            check_item_categories(conn, op)?;
            // **M1 #3237 — invariant súčtu:** `amount_minor` je suma **vrátane**
            // dane. Bez `tax_minor` (NULL alebo kľúč chýba) musí sedieť priamo
            // súčet položiek.
            let amount = req_i64(&op.data, "amount_minor", "invoice_amount")?;
            let tax = op.data.get("tax_minor").and_then(Value::as_i64);
            check_sum_invariant(amount, tax, items_subtotal_of(&op.data))?;
        }
        "invoice_update" => {
            let id = req_uuid(&op.data, "invoice_id")?;
            let Some(row) = invoice_row(conn, &op.book_id, &id)? else {
                return Err(ModuleOpError::new("invoice_not_found: faktúra neexistuje"));
            };
            let (kind, stored_number, stored_cp, _, _, stored_amount, _, stored_tax, _, trashed) =
                row;
            // **Koš (F18c):** update faktúry v koši je `invoice_trashed` —
            // okrem obnovy, ktorá je presne tá operácia, čo z koša von
            // (`trashed_on: null`).
            let obnovuje = matches!(op.data.get("trashed_on"), Some(Value::Null));
            if trashed.is_some() && !obnovuje {
                return Err(ModuleOpError::new(format!(
                    "invoice_trashed: faktúra {id} je v koši (od {}) — editácia je zakázaná, obnovte ju (trashed_on: null)",
                    trashed.unwrap_or_default()
                )));
            }
            // `kind` je nemenný: povolený len ako potvrdenie tej istej
            // hodnoty (rovnaká abeceda ako `type` pri účtoch).
            if let Some(k) = op.data.get("kind").and_then(Value::as_str) {
                if k != kind {
                    return Err(ModuleOpError::new(format!(
                        "invoice_kind_immutable: faktura je '{kind}', na update sa druh nesmie menit (vytvor novu)"
                    )));
                }
            }
            // **M1 #3237 — efektívny stav PO operácii.** `kind` je nemenný,
            // ostatné berieme z operácie vtedy, ak v nej kľúč **je** (aj
            // explicitný `null` = vymazať), inak z uloženého riadka.
            // Rozhoduje prítomnosť kľúča, nie hodnota — rovnaká konvencia
            // ako pri `trashed_on` (F18c).
            let counterparty: Option<&str> = match op.data.get("counterparty_id") {
                Some(Value::Null) => None,
                Some(v) => v.as_str(),
                None => stored_cp.as_deref(),
            };
            require_counterparty_for_received(&kind, counterparty)?;
            // Voľnosť čísla **s vylúčením seba samého** — inak by update,
            // ktorý číslo neprepisuje, alebo prepis na tou isté číslo
            // (orezanie, veľkosť písmen) padal na vlastnú kolíziu.
            if op.data.get("number").is_some() {
                let number = req_number(&op.data, "number")?;
                if number != stored_number {
                    if let Some(other) =
                        invoice_id_by_number(conn, &op.book_id, &kind, counterparty, &number)?
                    {
                        if other != id {
                            return Err(ModuleOpError::new(format!(
                                "invoice_number_exists: cislo '{number}' uz ma ina faktura (druh {kind})"
                            )));
                        }
                    }
                }
            }
            if let Some(cp) = counterparty {
                check_counterparty(conn, &op.book_id, cp)?;
            }
            check_item_categories(conn, op)?;
            // **M1 #3237 — invariant súčtu na stave PO update.** Súčet
            // berieme z položiek operácie, ak `items` priniesla, inak z
            // uložených; suma a daň z operácie, ak jej kľúč je, inak z
            // riadka. Inak by `PUT {"tax_minor": null}` zanechal doklad,
            // ktorého suma vrátane dane už nesedí.
            let amount = match op.data.get("amount_minor").and_then(Value::as_i64) {
                Some(n) => n,
                None => stored_amount,
            };
            let tax: Option<i64> = match op.data.get("tax_minor") {
                Some(Value::Null) => None,
                // tvar garantuje integer alebo null; `as_i64` tu nemôže zlyhať
                Some(v) => v.as_i64(),
                None => stored_tax,
            };
            let subtotal = if op.data.get("items").is_some() {
                items_subtotal_of(&op.data)
            } else {
                stored_items_subtotal(conn, &op.book_id, &id)?
            };
            check_sum_invariant(amount, tax, subtotal)?;
        }
        _ => {}
    }
    Ok(())
}

// --- aplikácia (čistá deterministická funkcia, D-35) --------------------

pub fn apply(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    match op.op_type.as_str() {
        "invoice_create" => apply_create(conn, op),
        "invoice_update" => apply_update(conn, op),
        _ => Ok(()),
    }
}

/// Vloží faktúru a jej položky. Všetky hodnoty prichádzajú z `op` —
/// žiadne `now()`, žiadny dopočet, ktorý by log nepopísal (D-35).
/// `due_date`/`tax_minor`/`counterparty_id` sa ukladajú ako NULL, ak
/// operácia ich nepriniesla; `note` má DEFAULT ” a ukladáme reťazec
/// (prázdny = žiadna poznámka, nie NULL).
fn apply_create(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let id = text_of(op, "invoice_id")?;
    let kind = text_of(op, "kind")?;
    let number = op
        .data
        .get("number")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    let date = text_of(op, "date")?;
    let currency = text_of(op, "currency")?;
    let counterparty: Option<String> = op
        .data
        .get("counterparty_id")
        .and_then(Value::as_str)
        .map(str::to_string);
    let due_date: Option<String> = op
        .data
        .get("due_date")
        .and_then(Value::as_str)
        .map(str::to_string);
    let amount: i64 = op
        .data
        .get("amount_minor")
        .and_then(Value::as_i64)
        .unwrap_or_default();
    let tax: Option<i64> = op.data.get("tax_minor").and_then(Value::as_i64);
    let note = op
        .data
        .get("note")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    // **WI 372 (časť a):** `delivery_date` + **snímka daňových údajov oboch
    // strán v čase vystavenia** (#5772 bod 1). Snímka sa **kopíruje** z
    // hodnôt, ktoré už platili (validoval ich `tax_data` pri zápise — D-37,
    // tu sa tvar nerozhoduje druhýkrát), a od tohto momentu sa **neprepisuje**:
    // `apply_update` siaha len na stĺpce, ktoré karta pripúšťa, a žiadny
    // `invoice_update` k snímkovým stĺpcom nemá kľúč. Vystavená faktúra je
    // právny doklad — neskornejšie IČO protistrany nesmie prepísať to, čo
    // bolo na doklade.
    //
    // **Determinizmus (D-35) — obe strany sú rebuild-safe, každá inou cestou,
    // a obe sú MERANÉ:** `apply` je funkcia `op` + vtedajšieho stavu
    // projekcie. Strana **protistrany** je istá preto, lebo wipe pred replayom
    // maže `fin_payee` aj `fin_invoice` (`finance.rs`, `DELETE FROM fin_payee
    // WHERE book_id` / `… fin_invoice …`) a replay ich stavia v poradí logu —
    // meria `wi372_snimka_prezije_rebuild`.
    // Strana **knihy** je istá wipeom: `fin_setting` sa v rebuildovom wipe
    // mažie per kniha (`finance.rs`; WI 372, rozhodnutie riaditeľa **#5799**)
    // a replay ju stavia z logu v poradí operácií, takže `invoice_create`
    // číta hodnotu, ktorá platila **v čase vystavenia**, nie konečnú hodnotu
    // na konci logu.
    // **Kde predchádzajúci komentár klamal:** tvrdil, že zmena wipe-u
    // (`DELETE FROM fin_setting`) netreba, lebo `book_setting_set` je
    // operácia v logu a replay je chronologický. To platí len pre kľúč,
    // ktorý **už pri vystavení nastavený bol** — ním meraný test
    // `wi372_snimka_neprepise_rebuild_po_zmene_nastavenia_knihy` menil
    // existujúcu hodnotu (11111111 → 99999999), ktorá v logu pred
    // `invoice_create` skutočne stojí. Pre kľúč, ktorý pri vystavení
    // **neexistoval vôbec**, replay nič nedostavil a prežitý riadok priniesol
    // finálnu hodnotu: faktúra by po rebuilde dostala IČO, ktoré pri
    // vystavení nebolo. Zmerané na báze `d8ef19d` pred týmto wipeom
    // (`left: String("99999999")`, `right: Null`) a meria to
    // `wi372_snimka_bez_nastavenia_ostane_prazdna_po_rebuilde`. Oba testy
    // zostávajú: menený kľúč a nenastavený kľúč sú dve rôzne tvrdenia a
    // kryjú rôzne chyby.
    let delivery_date: Option<String> = op
        .data
        .get("delivery_date")
        .and_then(Value::as_str)
        .map(str::to_string);
    let book_tax = tax_data::book_tax_snapshot(conn, &op.book_id)?;
    let cp_tax = match counterparty.as_deref() {
        Some(cp) => tax_data::counterparty_tax_snapshot(conn, &op.book_id, cp)?,
        None => vec![None, None, None, None],
    };
    let [book_ico, book_dic, book_ic_dph, book_iban] = fixed4(book_tax);
    let [counterparty_ico, counterparty_dic, counterparty_ic_dph, counterparty_iban] =
        fixed4(cp_tax);
    conn.execute(
        "INSERT INTO fin_invoice (book_id, invoice_id, kind, counterparty_id, number, date, \
                due_date, amount_minor, currency, tax_minor, note, trashed_on, \
                delivery_date, \
                book_ico, book_dic, book_ic_dph, book_iban, \
                counterparty_ico, counterparty_dic, counterparty_ic_dph, counterparty_iban) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, NULL, \
                 ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20)",
        params![
            op.book_id,
            id,
            kind,
            counterparty,
            number,
            date,
            due_date,
            amount,
            currency,
            tax,
            note,
            delivery_date,
            book_ico,
            book_dic,
            book_ic_dph,
            book_iban,
            counterparty_ico,
            counterparty_dic,
            counterparty_ic_dph,
            counterparty_iban
        ],
    )?;
    insert_items(conn, &op.book_id, &id, &op.data)?;
    Ok(())
}

/// Néštastná hodnota dĺžky je programova chyba, nie dátový prípad:
/// `tax_data` vracia presne toľko hodnôt, koľko je `TAX_FIELDS` (4).
/// Rozklad na pole preto **nepoužíva indexovanie** a nepadá ticho —
/// nezhoda sa oznámi menom.
fn fixed4(v: Vec<Option<String>>) -> [Option<String>; 4] {
    let arr: [Option<String>; 4] = v.try_into().unwrap_or_else(|v: Vec<Option<String>>| {
        panic!(
            "tax_data::{} vracia {} hodnôt, očakávame 4",
            "snapshot",
            v.len()
        )
    });
    arr
}

/// Vloží položky z `data.items`. Bez `items` kľúča nevloží nič (faktúra
/// bez položiek je platná — karta robí `items` voliteľné).
fn insert_items(
    conn: &Connection,
    book_id: &str,
    invoice_id: &str,
    data: &Value,
) -> Result<(), StoreError> {
    let Some(list) = data.get("items").and_then(Value::as_array) else {
        return Ok(());
    };
    for v in list {
        let item_id = v
            .get("item_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let seq = v.get("seq").and_then(Value::as_i64).unwrap_or_default();
        let description = v
            .get("description")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_string();
        let qty = v
            .get("qty_x1000")
            .and_then(Value::as_i64)
            .unwrap_or_default();
        let price = v
            .get("unit_price_minor")
            .and_then(Value::as_i64)
            .unwrap_or_default();
        let category: Option<String> = v
            .get("category_id")
            .and_then(Value::as_str)
            .map(str::to_string);
        conn.execute(
            "INSERT INTO fin_invoice_item (book_id, invoice_id, item_id, seq, description, \
                    qty_x1000, unit_price_minor, category_id) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                book_id,
                invoice_id,
                item_id,
                seq,
                description,
                qty,
                price,
                category
            ],
        )?;
    }
    Ok(())
}

/// Pomocníci dynamického SET-u. **STRICT tabuľka:** integer bindujeme ako
/// `Value::Integer`, nie `Text` — STRICT stĺpec `INTEGER` text odmietne
/// (rovnaké pravidlo ako `bind_int`/`Bind` v `accounts.rs`).
fn set_text(sets: &mut Vec<String>, vals: &mut Vec<SqlValue>, col: &str, v: String) {
    sets.push(format!("{col} = ?{}", vals.len() + 1));
    vals.push(SqlValue::Text(v));
}

fn set_opt_text(sets: &mut Vec<String>, vals: &mut Vec<SqlValue>, col: &str, v: Option<String>) {
    sets.push(format!("{col} = ?{}", vals.len() + 1));
    vals.push(match v {
        Some(s) => SqlValue::Text(s),
        None => SqlValue::Null,
    });
}

fn set_opt_int(sets: &mut Vec<String>, vals: &mut Vec<SqlValue>, col: &str, v: Option<i64>) {
    sets.push(format!("{col} = ?{}", vals.len() + 1));
    vals.push(match v {
        Some(n) => SqlValue::Integer(n),
        None => SqlValue::Null,
    });
}

/// **Parciálny update:** chýbajúci kľúč = no-op (hodnota sa neprepisuje),
/// prítomný kľúč = nastaviť; `null` vymazateľné stĺpce (`due_date`,
/// `counterparty_id`, `tax_minor`) nastaví na NULL, `note` na ” a
/// `trashed_on` na NULL (obnova z koša). `kind` sa **neprepisuje nikdy**
/// (brána povolila len potvrdenie). `items` prítomné = **nahradí** celého
/// zoznamu (DELETE + INSERT) — položky nie sú entita s vlastným košom,
/// sú dcérou faktúry (rovnaké pravidlo ako split pri `txn_update`).
fn apply_update(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let id = text_of(op, "invoice_id")?;
    let mut sets: Vec<String> = Vec::new();
    let mut vals: Vec<SqlValue> = Vec::new();

    if op.data.get("number").is_some() {
        let number = op
            .data
            .get("number")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_string();
        set_text(&mut sets, &mut vals, "number", number);
    }
    if op.data.get("date").is_some() {
        let date = text_of(op, "date")?;
        set_text(&mut sets, &mut vals, "date", date);
    }
    if op.data.get("due_date").is_some() {
        let due = op
            .data
            .get("due_date")
            .and_then(Value::as_str)
            .map(str::to_string);
        set_opt_text(&mut sets, &mut vals, "due_date", due);
    }
    // **WI 372 (časť a):** `delivery_date` — prítomný kľúč nastaví, `null`
    // vymaže (rovnaká konvencia ako `due_date`). Snímkové stĺpce tu **nie sú**:
    // `invoice_update` k nim nemá kľúč a žiadny kód ich neprepíše — snímka z
    // časa vystavenia zostáva (#5772).
    if op.data.get("delivery_date").is_some() {
        let delivery = op
            .data
            .get("delivery_date")
            .and_then(Value::as_str)
            .map(str::to_string);
        set_opt_text(&mut sets, &mut vals, "delivery_date", delivery);
    }
    if op.data.get("counterparty_id").is_some() {
        let cp = op
            .data
            .get("counterparty_id")
            .and_then(Value::as_str)
            .map(str::to_string);
        set_opt_text(&mut sets, &mut vals, "counterparty_id", cp);
    }
    if let Some(v) = op.data.get("amount_minor") {
        // NOT NULL stĺpec: `null` tu nemôže vzniknúť — tvar ho odmietol.
        if let Some(n) = v.as_i64() {
            set_opt_int(&mut sets, &mut vals, "amount_minor", Some(n));
        }
    }
    if op.data.get("currency").is_some() {
        let currency = text_of(op, "currency")?;
        set_text(&mut sets, &mut vals, "currency", currency);
    }
    if op.data.get("tax_minor").is_some() {
        let tax = op.data.get("tax_minor").and_then(Value::as_i64);
        set_opt_int(&mut sets, &mut vals, "tax_minor", tax);
    }
    if op.data.get("note").is_some() {
        let note = op
            .data
            .get("note")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        set_text(&mut sets, &mut vals, "note", note);
    }
    if op.data.get("trashed_on").is_some() {
        let trashed = op
            .data
            .get("trashed_on")
            .and_then(Value::as_str)
            .map(str::to_string);
        set_opt_text(&mut sets, &mut vals, "trashed_on", trashed);
    }

    if !sets.is_empty() {
        // Ani jeden SET = operácia nič nemení: žiadny UPDATE, žiadny
        // zásah do riadka (rovnaké správanie ako `apply_account_update`).
        let sql = format!(
            "UPDATE fin_invoice SET {} WHERE book_id = ?{} AND invoice_id = ?{}",
            sets.join(", "),
            vals.len() + 1,
            vals.len() + 2
        );
        vals.push(SqlValue::Text(op.book_id.clone()));
        vals.push(SqlValue::Text(id.clone()));
        let refs: Vec<&dyn rusqlite::ToSql> =
            vals.iter().map(|v| v as &dyn rusqlite::ToSql).collect();
        conn.execute(&sql, refs.as_slice())?;
    }
    if op.data.get("items").is_some() {
        conn.execute(
            "DELETE FROM fin_invoice_item WHERE book_id = ?1 AND invoice_id = ?2",
            params![op.book_id, id],
        )?;
        insert_items(conn, &op.book_id, &id, &op.data)?;
    }
    Ok(())
}

// --- súčet a rebuild ----------------------------------------------------

/// Faktúry patria do súčtu knihy: rebuild, ktorý by o nich nič netvrdil,
/// by dal rovnaký súčet pre knihu s faktúrami aj bez nich — presne ten
/// defekt, ktorý stráž `wi124_rebuild_z_logu_zahrna_prijemcov` meria pri
/// príjemcoch. `trashed_on` je v feede zámerne (D-09: koš je stav, nie
/// absencia). Nový feed mení definíciu súčtu → bump
/// `FIN_PROJECTION_VERSION` 12 → 13 (feed hashuje aj label prázdnej
/// tabuľky, takže sa mení súčet každej knihy; cache starých súčtov je
/// neplatná — D-59).
pub fn checksum_feed(
    feed: &mut dyn FnMut(&str, &str, usize) -> Result<(), StoreError>,
) -> Result<(), StoreError> {
    // **WI 372 (časť a):** `delivery_date` a osem snímkových stĺpcov idú
    // **do feedu** (11 → 20). Dôvod: píše ich operácia (`invoice_create`), a
    // feed, ktorý mlčí o obsahu, ktorý operácie píšu, je tá istá trieda
    // defektu, ktorú meria `wi124_rebuild_z_logu_zahrna_prijemcov` — súčet
    // by bol rovnaký pre faktúru so snímkou aj bez nej. Poradie stĺpcov je
    // súčasťou definície súčtu, preto sú nové **na konci** zoznamu v poradí
    // DDL a `ORDER BY invoice_id` sa nemení → bump
    // `FIN_PROJECTION_VERSION` 18 → 19 (D-35/D-59).
    feed(
        "fin_invoice",
        "SELECT invoice_id, kind, counterparty_id, number, date, due_date, amount_minor, \
                currency, tax_minor, note, trashed_on, \
                delivery_date, \
                book_ico, book_dic, book_ic_dph, book_iban, \
                counterparty_ico, counterparty_dic, counterparty_ic_dph, counterparty_iban \
         FROM fin_invoice WHERE book_id = ?1 ORDER BY invoice_id",
        20,
    )?;
    feed(
        "fin_invoice_item",
        "SELECT invoice_id, item_id, seq, description, qty_x1000, unit_price_minor, category_id \
         FROM fin_invoice_item WHERE book_id = ?1 ORDER BY invoice_id, item_id",
        7,
    )
}

// --- unit testy tvarovej validácie --------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn shape(op: &str, data: Value) -> Result<(), ModuleOpError> {
        validate_shape(op, &data, ParseMode::Live)
    }

    fn good_create() -> Value {
        json!({
            "invoice_id": "11111111-1111-4111-8111-111111111111",
            "kind": "issued",
            "number": "2026-0001",
            "date": "2026-01-15",
            "due_date": "2026-02-15",
            "counterparty_id": "22222222-2222-4222-8222-222222222222",
            "amount_minor": 121000,
            "currency": "EUR",
            "tax_minor": 20000,
            "note": "zaplaceno do 15 dni",
            "items": [{
                "item_id": "33333333-3333-4333-8333-333333333333",
                "seq": 1,
                "description": "Consulcia 2h",
                "qty_x1000": 2000,
                "unit_price_minor": 50000,
                "category_id": "44444444-4444-4444-8444-444444444444"
            }]
        })
    }

    fn code(e: ModuleOpError) -> String {
        e.reason
    }

    #[test]
    fn create_happy_path_prejde() {
        assert!(shape("invoice_create", good_create()).is_ok());
    }

    #[test]
    fn create_without_items_a_volitelnych_prejde() {
        let mut d = good_create();
        d.as_object_mut().unwrap().retain(|k, _| {
            !matches!(
                k.as_str(),
                "items" | "due_date" | "counterparty_id" | "tax_minor" | "note"
            )
        });
        assert!(shape("invoice_create", d).is_ok());
    }

    #[test]
    fn kind_uzaviereny_vycet() {
        let mut d = good_create();
        d["kind"] = json!("proforma");
        assert!(code(shape("invoice_create", d).unwrap_err()).starts_with("invoice_kind"));
    }

    #[test]
    fn amount_musi_byt_integer_nie_float() {
        // D-35: plovúca čiarka sa k faktúre nesmie dostať ani omylom.
        let mut d = good_create();
        d["amount_minor"] = json!(1210.0);
        assert!(code(shape("invoice_create", d).unwrap_err()).starts_with("invoice_amount"));
        let mut d = good_create();
        d["amount_minor"] = json!("121000");
        assert!(code(shape("invoice_create", d).unwrap_err()).starts_with("invoice_amount"));
    }

    #[test]
    fn amount_nula_odmietnuta() {
        let mut d = good_create();
        d["amount_minor"] = json!(0);
        assert!(code(shape("invoice_create", d).unwrap_err()).starts_with("invoice_amount"));
    }

    #[test]
    fn tax_zaporny_odmietnuty() {
        let mut d = good_create();
        d["tax_minor"] = json!(-1);
        assert!(code(shape("invoice_create", d).unwrap_err()).starts_with("invoice_tax"));
    }

    #[test]
    fn mena_zrkadli_pravidlo_uctov() {
        // 3 veľké ASCII — `is_currency`; existencia v `fin_currency` sa
        // nek kontroluje (účty to tiež nerobia).
        let mut d = good_create();
        d["currency"] = json!("eur");
        assert!(code(shape("invoice_create", d).unwrap_err()).starts_with("invoice_currency"));
        let mut d = good_create();
        d["currency"] = json!("DOPRAVA");
        assert!(code(shape("invoice_create", d).unwrap_err()).starts_with("invoice_currency"));
        let mut d = good_create();
        d["currency"] = json!("DOP");
        assert!(shape("invoice_create", d).is_ok());
    }

    #[test]
    fn datum_format_iso() {
        let mut d = good_create();
        d["date"] = json!("15.01.2026");
        assert!(code(shape("invoice_create", d).unwrap_err()).starts_with("invoice_date"));
    }

    #[test]
    fn due_date_pred_date_nieje_invariant() {
        // karta: due_date >= date **nie je** povinný
        let mut d = good_create();
        d["due_date"] = json!("2026-01-01");
        assert!(shape("invoice_create", d).is_ok());
    }

    #[test]
    fn duplicitny_seq_v_items() {
        let mut d = good_create();
        d["items"] = json!([
            {"item_id": "33333333-3333-4333-8333-333333333333", "seq": 1,
             "description": "a", "qty_x1000": 1000, "unit_price_minor": 1},
            {"item_id": "55555555-5555-4555-8555-555555555555", "seq": 1,
             "description": "b", "qty_x1000": 1000, "unit_price_minor": 1}
        ]);
        assert!(code(shape("invoice_create", d).unwrap_err()).starts_with("invoice_item_seq"));
    }

    #[test]
    fn prazdny_zoznam_poloziek_odmietnuty() {
        let mut d = good_create();
        d["items"] = json!([]);
        assert!(code(shape("invoice_create", d).unwrap_err()).starts_with("invoice_item_seq"));
    }

    #[test]
    fn qty_zaporne_povolene_cena_nie() {
        let mut d = good_create();
        d["items"][0]["qty_x1000"] = json!(-2000);
        assert!(shape("invoice_create", d).is_ok());
        let mut d = good_create();
        d["items"][0]["unit_price_minor"] = json!(-1);
        assert!(code(shape("invoice_create", d).unwrap_err()).starts_with("invoice_items"));
    }

    #[test]
    fn note_strop_500() {
        let mut d = good_create();
        d["note"] = json!("x".repeat(501));
        assert!(code(shape("invoice_create", d).unwrap_err()).starts_with("invoice_note"));
    }

    #[test]
    fn number_strop_a_prazdny() {
        let mut d = good_create();
        d["number"] = json!("");
        assert!(code(shape("invoice_create", d).unwrap_err()).starts_with("invoice_number"));
        let mut d = good_create();
        d["number"] = json!("x".repeat(101));
        assert!(code(shape("invoice_create", d).unwrap_err()).starts_with("invoice_number"));
    }

    #[test]
    fn neznamy_kluc_odmietnuty_live_povoleny_replay() {
        // WI 170 (#1788): Replay neprepína tvarové pravidlá, len stráž
        // neznámych kľúčov.
        let mut d = good_create();
        d["cena"] = json!(1);
        assert!(code(shape("invoice_create", d.clone()).unwrap_err()).starts_with("unknown_field"));
        assert!(validate_shape("invoice_create", &d, ParseMode::Replay).is_ok());
    }

    #[test]
    fn update_parcialny_a_trashed_on() {
        let d =
            json!({"invoice_id": "11111111-1111-4111-8111-111111111111", "note": "len poznamka"});
        assert!(shape("invoice_update", d).is_ok());
        let d = json!({"invoice_id": "11111111-1111-4111-8111-111111111111", "trashed_on": null});
        assert!(shape("invoice_update", d).is_ok());
        let d = json!({"invoice_id": "11111111-1111-4111-8111-111111111111", "trashed_on": "2026-02-01"});
        assert!(shape("invoice_update", d).is_ok());
        let d =
            json!({"invoice_id": "11111111-1111-4111-8111-111111111111", "trashed_on": "zajtra"});
        assert!(code(shape("invoice_update", d).unwrap_err()).starts_with("invoice_date"));
    }

    #[test]
    fn update_null_na_amount_nieje_vymaz() {
        // amount_minor je NOT NULL — null nie je žiadosť o vymazanie
        // (D-64: nefalšujeme hodnotu, ktorú klient neposlal). Brána to
        // nenechá prejst: `opt_i64_of` vráti Some(None) a apply to
        // **neprepíše**; tvar to odmietne ako zlý typ.
        let d = json!({"invoice_id": "11111111-1111-4111-8111-111111111111", "amount_minor": null});
        assert!(code(shape("invoice_update", d).unwrap_err()).starts_with("invoice_amount"));
    }

    // --- invariant súčtu (M1 #3237): pinované zaokrúhľovanie ---------------

    #[test]
    fn item_subtotal_pinuje_half_up_na_abs() {
        // **Pin, nie ilustrácia:** tieto dve hodnoty sa v kóde rozlišujú len
        // `+500` pred delením. `1 × 1500` = 0.001 × 1500 = 1.5 a
        // `3 × 500` = 0.003 × 500 = 1.5 — obe **half-up** na 2.
        assert_eq!(item_subtotal(1, 1_500), 2, "qty_x1000=1 × 1500 → 2");
        assert_eq!(item_subtotal(3, 500), 2, "qty_x1000=3 × 500 → 2");
        // presná polovička zaokrúhľuje nahor (half-up, nie banker's):
        assert_eq!(item_subtotal(1, 500), 1, "0.001 × 500 = 0.5 → 1");
        // bečné hodnoty bez zaokrúhľovania:
        assert_eq!(item_subtotal(2_000, 50_000), 100_000);
        assert_eq!(item_subtotal(1_000, 1_000), 1_000);
        // nula je nula, nie 1 (500/1000 = 0):
        assert_eq!(item_subtotal(0, 50_000), 0);
    }

    #[test]
    fn item_subtotal_znamienko_sie_mnozstvo_nie_cena() {
        // vrátená položka / dobropis: znamienko zostáva, absolútna hodnota
        // sa zaokrúhľuje rovnako (half-up na |qty|, D-35)
        assert_eq!(item_subtotal(-1, 1_500), -2, "znamienko sa zachová");
        assert_eq!(item_subtotal(-3, 500), -2);
        assert_eq!(item_subtotal(-2_000, 50_000), -100_000);
    }

    #[test]
    fn item_subtotal_nepretecie() {
        // abs(qty) * price = 10^21 by v i64 prasklo (debug build = panic).
        // Brána počíta v i128 a výsledok sa porovnáva s i64 amount_minor —
        // subtotal mimo i64 sa nemôže rovnať, teda je to invoice_sum_mismatch.
        assert_eq!(
            item_subtotal(1_000_000_000_000_000, 1_000_000),
            1_000_000_000_000_000_000i128
        );
    }

    #[test]
    fn sum_invariant_vyziada_oba_sucty() {
        // s daňou: subtotal + tax == amount (sum je **vrátane** dane)
        assert!(check_sum_invariant(121_000, Some(20_000), 101_000).is_ok());
        // bez dane: subtotal == amount
        assert!(check_sum_invariant(121_000, None, 121_000).is_ok());
        assert!(check_sum_invariant(0, Some(0), 0).is_ok());
        // off-by-one je odmietnutý a detail nesie **obe** hodnoty
        let e = check_sum_invariant(-5_000, None, -4_000)
            .unwrap_err()
            .reason;
        assert!(e.starts_with("invoice_sum_mismatch"), "{e}");
        assert!(
            e.contains("amount_minor=-5000") && e.contains("items_sum=-4000"),
            "detail musí ukázať obe hodnoty: {e}"
        );
        // daňová nezhoda je tá istá trieda chyby
        let e = check_sum_invariant(121_001, Some(20_000), 101_000)
            .unwrap_err()
            .reason;
        assert!(
            e.contains("amount_minor=121001") && e.contains("items_sum=101000"),
            "{e}"
        );
    }
}
