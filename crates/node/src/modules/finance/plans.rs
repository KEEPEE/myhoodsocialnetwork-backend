//! **F18h rez 2 (WI 59 / MYHSN-83):** plánovaná transakcia ako **bežná
//! operácia** — bez novej tabuľky, bez migrácie, bez obídenia brány.
//!
//! # Kde žije plán (aditívna cesta, nie V14)
//! Plán (frekvencia + ukotvenie + účet + suma + mena) je **metadáta operácie
//! v existujúcej štruktúre**: `fin.op` typu `plan_create` / `plan_delete`,
//! appendnutá do ledger kanála knihy `fin:<book_id>` — teda do **logu
//! operácií**, ktorý už existuje a je append-only. **Žiadna nová tabuľka,
//! žiadny `ALTER TABLE`, teda žiadne V14 (D-100).** Rozhodnutie je vedomé:
//! projekcia plán v tomto reze **nematerializuje** (nemá kam — materializácia
//! by bola nová tabuľka = migrácia). Čítací pohľad na plány je sken logu
//! (`rebuild_projection` už predsa prehráva celý log); routa a scheduler
//! prídu v reze 3. `apply` je preto **no-op projekcie**: plán je fakt v logu,
//! log je autorita (D-35: log je zdroj pravdy, projekcia je odvodená).
//!
//! # Generovanie = rovnaká write-cesta ako manuálna transakcia (D-35)
//! [`generate_occurrence`] **nevkladá nič do `fin_*` priamo**. Zostaví
//! `txn_create` operáciu s **deterministickým `op_id`** odvodeným z
//! `(plan_id, dátum termínu)` a pošle ju **tou istou cestou čo REST
//! `create_txn`** — `rest_accounts::submit_core` = append + `parse_op` +
//! `gate_op` + `apply_op` v jednej SQLite transakcii. Dátum aj ID nesie
//! operácia, nie uzol: `op_id` ani `tx_id` sa negenerujú náhodne, obidva
//! sú hash z `(plan_id, date)`.
//!
//! # Idempotencia cez existujúcu tabuľku aplikovaných operácií
//! Druhý beh generovania má **týn istý `op_id`** → `gate_op` ho pozná z
//! `fin_applied_op` (skratka replay, žiadny conflict) a `apply_op`
//! (`INSERT OR IGNORE`) je no-op. Test `dva_behy_generovania_jeden_zaznam`
//! meria: jeden riadok v `fin_transaction`, jedna noha, rovnaký kontrolný
//! súčet.
//!
//! # Notifikácia je dôsledok, nie podmienka
//! Generovanie je celá transakcia append+brána+aplikácia. V tomto reze
//! **neexistuje žiadny notifikačný hák** a generovanie na ňom nemôže
//! závisieť, lebo v write-ceste žiadny nie je — test
//! `generovanie_prejde_bez_jakejkolvek_notifikacie` drží, že aplikácia
//! prebehne s nulovými notifikačnými konzumentmi. Ak rez 3 pridá
//! notifikáciu, je **konzument ack** (po aplikácii), nie podmienka appendu.
//!
//! # Peniaze (D-35/D-74/D-75)
//! Suma plánu je **kanonický desatinný text** (tá istá stráž
//! `is_canonical_decimal` čo `txn_create`) — žiadne `f64`, žiadne mince v
//! JSON. Mierku neurčuje plán ani tichá `2`: mierku vynucuje **brána podľa
//! `currency_scale` účtu** pri aplikácii `txn_create` (rovnako ako pri
//! manuálnej transakcii). Plan `currency` nie je len deklarácia: brána ju
//! pri zápise `plan_create` **porovnáva s menou účtu** a nezhoda padá
//! hlasným `plan_currency` (422, D-126: nezhoda s menou cieľového účtu,
//! nie tvar hodnoty) — žiadna tichá konverzia ani preškálovanie
//! (WI 59, blocker M2 z !88: transakcia dedí menu účtu, plán nesmie mieriť
//! na iný jazyk peňazí).

use super::accounts::{reject_unknown_keys, req_uuid};
use super::{is_canonical_decimal, is_currency, FinOp, ModuleOpError, ParseMode, StoreError};
use rusqlite::Connection;
use serde_json::Value;

/// Typy plánov — aditívne, existujúce typy sa nepremenovali.
pub const PLAN_OP_TYPES: [&str; 2] = ["plan_create", "plan_delete"];

pub fn is_plan_op(t: &str) -> bool {
    PLAN_OP_TYPES.contains(&t)
}

/// Frekvencia plánu — **textová abeceda logu**, z ktorej rez 3 skladá
/// [`finance_dom::Frequency`]. Tu je vedomo reťazec: log musí
/// zostať čitateľný späť (D-38) a doménový typ sa nesmie stať formátom
/// záznamu.
const FREQUENCIES: [&str; 4] = ["daily", "weekly", "monthly", "yearly"];
const WEEKDAYS: [&str; 7] = [
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
    "sunday",
];

/// Meno dňa v **textovej abecede logu** — inverzia k
/// [`PlanEntry::domain_frequency`]. Jediné miesto, ktoré premieňa doménový
/// [`finance_dom::Weekday`] na reťazec z `WEEKDAYS` (D-37): import `.mmb`
/// (WI 348 rez 2) potrebuje presne ten istý reťazec, aký `domain_frequency`
/// číta späť — vlastná kópia mapy v importnom module by bola druhá definícia
/// tej istej abecedy a rozísť sa môže ticho. Reťazce nie sú napísané
/// dvakrát: vyberáme ich z `WEEKDAYS`, ktoré sú v poradí pondelok…nedeľa
/// (test `wi348_weekday_name_drzi_poradie_weekdays`).
pub fn weekday_name(day: finance_dom::Weekday) -> &'static str {
    let i = match day {
        finance_dom::Weekday::Monday => 0,
        finance_dom::Weekday::Tuesday => 1,
        finance_dom::Weekday::Wednesday => 2,
        finance_dom::Weekday::Thursday => 3,
        finance_dom::Weekday::Friday => 4,
        finance_dom::Weekday::Saturday => 5,
        finance_dom::Weekday::Sunday => 6,
    };
    WEEKDAYS[i]
}

/// Kľúče `plan_create` — stráž neznámych kľúčov beží len na živej ceste
/// (rozhodnutie #1788): replay a restore prijmú historický záznam tak,
/// ako bol prijatý.
///
/// **WI 197 — D-125 bod 2 sa na plány nevzťahuje (vacuity, nie pokrytie).**
/// Brána D-125.2 z `!108` odmieta nové `txn_create` (`accounts.rs:1633`) a
/// `txn_update` (`accounts.rs:1743`) priraďujúce kategóriu v koši — kód
/// `category_trashed`, 422 (`REJECT_CODES`, `rest_accounts.rs:767-768`).
/// Pre `plan_create` je táto veta **vacuou**: tento zoznam neobsahuje kľúč
/// `category_id` (ani iný referenčný kľúč na kategóriu) — plán kategóriu
/// vôbec nereferencuje. Telo s `category_id` preto nedorazí do kategórovej
/// brány a padá na `unknown_field` (422, `reject_unknown_keys`); test
/// „plan priraďuje košovanú kategóriu“ sa ani nedá napísať. Kto číta D-125,
/// nesmie predpokladať, že plány sú bránou pokryté — nie sú, lebo nemajú
/// čo kryť.
///
/// **Ak sa sem kedy pridá referenčný kľúč na kategóriu**, D-125.2 sa na
/// plány okamžite vzťahuje a v TOM ISTOM MR musí pribudnúť brána Live-only
/// podľa vzora `!108`: `super::categories::check_category_ref` (ako pri
/// `txn_create` vyššie), replay bez nej (#1788), kód `category_trashed` v
/// `REJECT_CODES`. Test `wi197_plan_create_keys_obsahuju_nol_category_referencii`
/// drží, že tento zoznam taký kľúč neobsahuje — pridanie bez brány rozbije
/// CI, neprejde potichu. Test
/// `wi197_plan_create_category_id_unknown_field_422` drží poistku, že si
/// nik `category_id` na pláne nesmyšlí: cudzí kľúč padá hlasne.
/// **WI 348 rez 2 (G5b, plány z importu):** `batch_id` — import dávkových
/// operácií pečiatkuje identitu dávky do `data` každej operácie, presne ako
/// to robia `account_create` (accounts.rs:694, 764, 807, 822) a `budget_set`
/// (`BUDGET_SET_KEYS`, budgets.rs:74). Bez tohto kľúča by živá stráž
/// `reject_unknown_keys` odmietla každú importovanú plánovú operáciu
/// (`import_op_shape_rejected`) a `undo_import` by v logu nenašiel, čo má
/// kompenzovať. Kompenzácia (`plan_delete`) kľúč NENESIE — kompenzácia
/// nepatrí do žiadnej dávky (WI 300, #3809).
const PLAN_CREATE_KEYS: &[&str] = &[
    "plan_id",
    "frequency",
    "weekday",
    "day_of_month",
    "month",
    "account_id",
    "amount",
    "currency",
    "note",
    "batch_id",
];
/// **WI 396 (rozhodnutie #4694, B):** `undo_of` je voliteľný kľúč
/// **kompenzácie** — davková cesta `import/undo` ním menuje operáciu, ktorej
/// dedup marker (`fin_applied_op`) má aplikácia kompenzácie zmazať, aby
/// re-import toho istého súboru plán napísal znova. Ručný `plan_delete`
/// z REST ho NEPÍŠE a WS ho odmieta menovitým kódom
/// (`finance::pre_append_check`).
const PLAN_DELETE_KEYS: &[&str] = &["plan_id", "undo_of"];

fn req_text<'a>(data: &'a Value, key: &str) -> Result<&'a str, ModuleOpError> {
    data.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ModuleOpError::new(format!("plan: chýba reťazec '{key}'")))
}

/// Tvar operácie plánu. **Živá cesta** (stráž neznámych kľúčov rešpektuje
/// `ParseMode`); pravidlá tvaru platia v oboch režimoch — replay nie je
/// režim „všetko prejde“.
pub fn validate_shape(op_type: &str, data: &Value, mode: ParseMode) -> Result<(), ModuleOpError> {
    match op_type {
        "plan_create" => {
            req_uuid(data, "plan_id")?;
            req_uuid(data, "account_id")?;
            let freq = req_text(data, "frequency")?;
            if !FREQUENCIES.contains(&freq) {
                return Err(ModuleOpError::new(format!(
                    "plan: frequency je len {}",
                    FREQUENCIES.join(" | ")
                )));
            }
            // Ukotvenie musí dávať zmysel pre frekvenciu — inak by rez 3
            // dostal plán, ktorý nikdy neterminuje (alebo terminuje inam,
            // než autor mienil).
            match freq {
                "daily" => {
                    for k in ["weekday", "day_of_month", "month"] {
                        if data.get(k).is_some() {
                            return Err(ModuleOpError::new(format!(
                                "plan: daily nepotrebuje '{k}'"
                            )));
                        }
                    }
                }
                "weekly" => {
                    let wd = req_text(data, "weekday")?;
                    if !WEEKDAYS.contains(&wd) {
                        return Err(ModuleOpError::new(
                            "plan: weekday je len monday..sunday (lowercase)",
                        ));
                    }
                    if data.get("day_of_month").is_some() || data.get("month").is_some() {
                        return Err(ModuleOpError::new(
                            "plan: weekly nepotrebuje day_of_month/month",
                        ));
                    }
                }
                "monthly" => {
                    req_day_of_month(data)?;
                    if data.get("weekday").is_some() || data.get("month").is_some() {
                        return Err(ModuleOpError::new(
                            "plan: monthly nepotrebuje weekday/month",
                        ));
                    }
                }
                "yearly" => {
                    let m = data
                        .get("month")
                        .and_then(Value::as_i64)
                        .filter(|m| (1..=12).contains(m))
                        .ok_or_else(|| {
                            ModuleOpError::new("plan: month musi byt 1..=12")
                        })?;
                    let d = req_day_of_month(data)?;
                    // 30.2./31.2. neexistuje nikdy — rez 1 to uzavrel
                    // (`ScheduleError::OutOfRange`); tu to musí padnúť už
                    // pri zápise plánu, nie ticho pri generovaní.
                    if m == 2 && d > 29 {
                        return Err(ModuleOpError::new(
                            "plan: 29.2. je max pre yearly v mesiaci 2",
                        ));
                    }
                    if data.get("weekday").is_some() {
                        return Err(ModuleOpError::new("plan: yearly nepotrebuje weekday"));
                    }
                }
                _ => {}
            }
            // Suma: tá istá stráž kanonického desatinného textu ako
            // `txn_create` (D-35). Mierku rieši až brána podľa škály
            // účtu — tu nesmie vzniknúť tichá predpokladaná `2`.
            match data.get("amount") {
                Some(Value::String(s)) if is_canonical_decimal(s) => {}
                Some(Value::String(s)) => {
                    return Err(ModuleOpError::new(format!(
                        "plan: amount '{s}' nie je kanonicky desatiny text"
                    )));
                }
                Some(_) => {
                    return Err(ModuleOpError::new(
                        "plan: amount musi byt retazec s desatinnou sumou",
                    ));
                }
                None => return Err(ModuleOpError::new("plan: chýba amount")),
            }
            let cur = req_text(data, "currency")?;
            if !is_currency(cur) {
                return Err(ModuleOpError::new(format!(
                    "plan: currency musi byt ISO 4217 kod, nie '{cur}'"
                )));
            }
            if let Some(n) = data.get("note") {
                let n = n.as_str().ok_or_else(|| ModuleOpError::new("plan: note musi byt retazec"))?;
                if n.chars().count() > 500 {
                    return Err(ModuleOpError::new("plan: note ma max 500 znakov"));
                }
            }
            reject_unknown_keys(data, PLAN_CREATE_KEYS, mode)?;
        }
        "plan_delete" => {
            req_uuid(data, "plan_id")?;
            // **WI 396 (#4694 B):** nepovinný `undo_of` — kľúč kompenzácie
            // davky (pozri [`PLAN_DELETE_KEYS`]). UUID, inak by marker
            // vrátenej operácie ostal nedotknutý bez jedinej hlášky.
            if data.get("undo_of").is_some() {
                req_uuid(data, "undo_of")?;
            }
            reject_unknown_keys(data, PLAN_DELETE_KEYS, mode)?;
        }
        other => {
            return Err(ModuleOpError::new(format!("plan: neznamy typ '{other}'")));
        }
    }
    Ok(())
}

fn req_day_of_month(data: &Value) -> Result<i64, ModuleOpError> {
    data.get("day_of_month")
        .and_then(Value::as_i64)
        .filter(|d| (1..=31).contains(d))
        .ok_or_else(|| ModuleOpError::new("plan: day_of_month musi byt 1..=31"))
}

/// Aplikácia plánu na projekciu: **vedomé no-op**. Plán žije v logu
/// (append-only, rebuild ho prehráva); materializácia do tabuľky by bola
/// nová tabuľka = migrácia V14 (D-100), ktorú tento rez zámerne nerobí.
/// `fin_applied_op` (idempotencia) a hashovací reťazec kanála (log je
/// pokrytý ním) platia aj pre plánové operácie — miznutie plánu z logu by
/// znamenalo zlomený reťazec, nie tichú stratu.
pub fn apply(_conn: &Connection, _op: &FinOp) -> Result<(), StoreError> {
    Ok(())
}

/// Brána plánových operácií: rola (Vlastník/Správca — slovník spravuje
/// rovnako ako slovník príjemcov), existencia knihy a **existencia + mena
/// účtu** pri `plan_create`. Existencia účtu tu, nie až pri generovaní: plán
/// mieriaci na neexistujúci účet by prešiel zápisom a zlyhával by pri
/// každom termíne — hlasná chyba pri zápise je korektnejšia. Rovnaké
/// opodstatnenie má stráž **meny** (WI 59, blocker M2 z !88): plan_create
/// je posledný moment, kedy poznáme deklarovanú menu plánu; pri generovaní
/// už `txn_create` menu nenesie — dedí ju z účtu (D-35).
///
/// Existencia plánu sa nestrážia: log je append-only a jeho čítací pohľad
/// (posledný fakt na `plan_id`) patrí rezu 3. `plan_delete` na neznámy
/// `plan_id` je idempotentný tombstone, nie chyba.
pub fn gate(
    conn: &Connection,
    op: &FinOp,
    author: &str,
    book_known: bool,
) -> Result<(), ModuleOpError> {
    if !is_plan_op(&op.op_type) {
        return Ok(());
    }
    if !book_known {
        return Err(ModuleOpError::new("book_not_found: kniha neexistuje"));
    }
    // rovnaké čítanie role ako `accounts::gate` / `payees::gate` — iná
    // cesta by mohla povoliť niečo, čo druhá zamietla
    let role = super::member_role(conn, &op.book_id, author)
        .map_err(|e| ModuleOpError::new(e.to_string()))?
        .unwrap_or_default();
    let role = super::canonical_role(&role);
    if !super::role_allows(role, op.op_type.as_str()) {
        return Err(ModuleOpError::new(format!(
            "not_manager: role {role} nesmie {}",
            op.op_type
        )));
    }
    if op.op_type == "plan_create" {
        let account_id = req_uuid(&op.data, "account_id")?;
        // **WI 59 — blocker M2 z !88:** existencia účtu sa číta spolu s jeho
        // **menou**. Dôvod (D-35): `fin_transaction` nemá stĺpec meny —
        // transakcia **dedí menu z účtu**. Plán preto nesmie mieriť na účet
        // v inom „jazyku peňazí“, než deklaruje: EUR účet + CZK plán s
        // `amount 100.00` prešiel a generovaná noha mala 10000 minor a menu
        // EUR — „sto korún = sto eur“. CZK aj EUR majú škálu 2, takže
        // existujúca stráž `amount_format` (mierka) to nepochytí; chýbala
        // stráž ** identity meny**. Mena sa **porovnáva, nikdy nepreškáluje**
        // — tichá konverzia by klamala autora plánu (D-35: uzol nič nededukuje
        // za používateľa). `plan_delete` menu nekontroluje: je to tombstone,
        // žiadna nová noha z neho nevzniká.
        let account_currency: Option<String> = conn
            .query_row(
                "SELECT currency FROM fin_account WHERE book_id = ?1 AND account_id = ?2",
                rusqlite::params![op.book_id, account_id],
                |r| r.get(0),
            )
            .ok();
        let acc_cur = match account_currency {
            Some(cur) => cur,
            None => {
                return Err(ModuleOpError::new(
                    "account_not_found: účet neexistuje (plán nesmie mieriac na nikoho)",
                ));
            }
        };
        let plan_cur = req_text(&op.data, "currency")?;
        if plan_cur != acc_cur {
            return Err(ModuleOpError::new(format!(
                "plan_currency: plan pouziva menu '{plan_cur}', ucet '{acc_cur}'"
            )));
        }
    }
    Ok(())
}

// --- deterministické ID (D-35: dátum aj ID nesie operácia, nie uzol) -----
/// Deterministické `(op_id, tx_id)` pre termín plánu. Hash z
/// `(plan_id, date)` s doménovou značkou; z 16 bajtov sa poskladá UUID
/// **tvaru v4** (verzia/variant nibble), lebo brána `is_uuid` strážia
/// tvar, nie náhodnosť — a práve absencia náhodnosti je pointou tohto
/// rezu: **idempotencia generovania je determinizmus, nie súboj s UUID**.
/// Značky `fin-plan-op` / `fin-plan-tx` sedia v hashi, aby sa `op_id`
/// termínu nikdy nemohol rovnať `tx_id` toho istého termínu.
pub fn derived_ids(plan_id: &str, date: &str) -> (String, String) {
    let mk = |label: &str| -> String {
        let digest = blake3::hash(format!("{label}\x1f{plan_id}\x1f{date}").as_bytes());
        let b = digest.as_bytes();
        let mut hex = String::with_capacity(36);
        for (i, byte) in b.iter().enumerate().take(16) {
            if matches!(i, 4 | 6 | 8 | 10) {
                hex.push('-');
            }
            hex.push_str(&format!("{:02x}", byte));
        }
        // verzia 4 + variant RFC 4122 — tvar, ktorý `is_uuid` vyžaduje.
        hex.replace_range(14..15, "4");
        let v = (b[8] & 0x0f) | 0x80;
        hex.replace_range(19..21, &format!("{v:02x}"));
        hex
    };
    (mk("fin-plan-op"), mk("fin-plan-tx"))
}

/// Minimálny pohľad na plán pre generovanie. Rez 3 ho zostaví zo skenu
/// logu ([`plan_from_data`]); testy a volajúci ho môžu postaviť priamo.
#[derive(Debug, Clone)]
pub struct PlanSpec {
    pub plan_id: String,
    pub account_id: String,
    /// Kanonický desatinný text (D-35) — putuje do `txn_create` bez
    /// preškálovania; mierku strážia brána pri aplikácii.
    pub amount: String,
    pub currency: String,
    pub note: Option<String>,
}

impl PlanSpec {
    /// Parsovanie plánu z `plan_create` operácie (čítací pohľad z logu).
    /// Tvar už strážila `validate_shape` pri zápise — tu len vyberieme
    /// polia; neplatný záznam vráti `None` (volajúci preskočí, nikdy
    /// nepadá).
    pub fn plan_from_data(data: &Value) -> Option<PlanSpec> {
        Some(PlanSpec {
            plan_id: data.get("plan_id")?.as_str()?.to_string(),
            account_id: data.get("account_id")?.as_str()?.to_string(),
            amount: data.get("amount")?.as_str()?.to_string(),
            currency: data.get("currency")?.as_str()?.to_string(),
            note: data.get("note").and_then(Value::as_str).map(str::to_string),
        })
    }
}

/// Tvar `txn_create` pre termín plánu — **rovnaké kľúče ako manuálna
/// transakcia** (`TXN_CREATE_KEYS`), žiadne súkromné kľúče navyše:
/// pôvod termínu nesie deterministický `op_id`, nie marker v `data`
/// (pridanie `plan_id` do `data` by na živej ceste odmietla
/// `reject_unknown_keys` a replay by dostal zmyslomennú históriu, ktorú
/// nik nevyskladá).
pub fn occurrence_txn_data(plan: &PlanSpec, date: &str, tx_id: &str) -> serde_json::Map<String, Value> {
    let mut data = serde_json::Map::new();
    data.insert("tx_id".into(), serde_json::json!(tx_id));
    data.insert("account_id".into(), serde_json::json!(plan.account_id));
    data.insert("date".into(), serde_json::json!(date));
    data.insert("amount".into(), serde_json::json!(plan.amount));
    if let Some(n) = &plan.note {
        data.insert("note".into(), serde_json::json!(n));
    }
    data
}

/// **Generovanie termínu plánu (jadro rezu 2).** Zostaví `txn_create` s
/// deterministickým `(op_id, tx_id)` a pošle ju **tou istou write-cestou
/// ako manuálna transakcia** — `rest_accounts::submit_core` (append +
/// `parse_op` Live + `gate_op` + `apply_op`, jedna SQLite transakcia).
///
/// Autor operácie je účet plánu (`by` = podpisovateľ; brána strážia
/// `author_mismatch`, scheduler v reze 3 podpisuje operačným kľúčom uzla
/// a `by` nesie účet plánu — F14c precedent ako pri `book_create`).
///
/// **Notifikácia tu nie je:** generovanie končí ack aplikovanej operácie.
/// Ak rez 3 pridá notifikáciu, je konzumentom tohto ack — jej zlyhanie
/// nemôže zrušiť už aplikovanú transakciu (append je v logu, projekcia
/// aplikovaná; rollback by bol hard delete, D-09 zakazuje).
pub fn generate_occurrence(
    store: &crate::api::SharedStore,
    limits: &myhsn_core::modules::ModuleLimits,
    author_account: &[u8; 32],
    book_id: &str,
    plan: &PlanSpec,
    date: &str,
) -> Result<serde_json::Value, crate::api::ApiError> {
    let (op_id, tx_id) = derived_ids(&plan.plan_id, date);
    let data = serde_json::Value::Object(occurrence_txn_data(plan, date, &tx_id));
    super::rest_accounts::submit_core(
        store,
        limits,
        author_account,
        book_id,
        "txn_create",
        data,
        None,
        &op_id,
    )
}

// --- čítací pohľad na plány z logu (rez 3, WI 59) --------------------------
//
// Plán nemá projekčnú tabuľku (rez 2: žiadne V14, D-100), takže čítacia
// cesta **skenuje log** `fin:<book_id>` — ten istý zdroj pravdy, čo
// `rebuild_projection`. Sken parsoval v `ParseMode::Replay`: číta záznamy,
// ktoré už log prijal (rozhodnutie #1788 — nová stráž nesmie rozhodovať o
// minulosti). Posledný fakt na `plan_id` rozhoduje: `plan_create` plán
// zakladá (opätovný `plan_create` s rovnakým ID ho prepíše — log je
// append-only, čítací pohľad je projekcia faktu, nie hard delete, D-35),
// `plan_delete` je tombstone.

/// Row čítacieho pohľadu: plán tak, ako ho log dnes drží.
#[derive(Debug, Clone)]
pub struct PlanEntry {
    pub plan_id: String,
    pub account_id: String,
    pub amount: String,
    pub currency: String,
    pub note: Option<String>,
    /// Textová abeceda logu (`FREQUENCIES`) — doménový typ sa nesmie stať
    /// formátom záznamu (rez 2).
    pub frequency: String,
    pub weekday: Option<String>,
    pub day_of_month: Option<i64>,
    pub month: Option<i64>,
    /// `node_seq` záznamu `plan_create` v kanáli — kľúč keyset stránkovania.
    pub created_seq: u64,
    pub created_ts: i64,
    /// Hex podpisovateľa `plan_create` (`by`) — scheduler ním podpisuje
    /// `by` termínu (F14c: uzol podpisuje kanál, účet konania nesie `by`).
    pub created_by: String,
}

impl PlanEntry {
    /// Zostavenie row z parsutej `plan_create` operácie. Neplatný záznam
    /// (chýbajúce povinné pole) vráti `None` — čítací pohľad **nikdy
    /// nepadá** na histórii, ktorú log už raz prijal.
    fn from_op(op: &crate::modules::finance::FinOp, created_seq: u64) -> Option<PlanEntry> {
        let spec = PlanSpec::plan_from_data(&op.data)?;
        Some(PlanEntry {
            plan_id: spec.plan_id,
            account_id: spec.account_id,
            amount: spec.amount,
            currency: spec.currency,
            note: spec.note,
            frequency: op.data.get("frequency")?.as_str()?.to_string(),
            weekday: op.data.get("weekday").and_then(Value::as_str).map(str::to_string),
            day_of_month: op.data.get("day_of_month").and_then(Value::as_i64),
            month: op.data.get("month").and_then(Value::as_i64),
            created_seq,
            created_ts: op.ts,
            created_by: op.by.clone(),
        })
    }

    /// Doménová frekvencia z textovej abecedy logu. `None` = zadanie, ktoré
    /// doména nepozná (historický alebo rukou písaný záznam) — scheduler ho
    /// ohlási chybovým záznamom, nikdy netipuje.
    pub fn domain_frequency(&self) -> Option<finance_dom::Frequency> {
        use finance_dom::{Frequency, Weekday};
        match self.frequency.as_str() {
            "daily" => Some(Frequency::Daily),
            "weekly" => {
                let wd = self.weekday.as_deref()?;
                let day = match wd {
                    "monday" => Weekday::Monday,
                    "tuesday" => Weekday::Tuesday,
                    "wednesday" => Weekday::Wednesday,
                    "thursday" => Weekday::Thursday,
                    "friday" => Weekday::Friday,
                    "saturday" => Weekday::Saturday,
                    "sunday" => Weekday::Sunday,
                    _ => return None,
                };
                Some(Frequency::Weekly(day))
            }
            "monthly" => Some(Frequency::Monthly {
                day_of_month: u8::try_from(self.day_of_month?).ok()?,
            }),
            "yearly" => Some(Frequency::Yearly {
                month: u8::try_from(self.month?).ok()?,
                day: u8::try_from(self.day_of_month?).ok()?,
            }),
            _ => None,
        }
    }

    pub fn spec(&self) -> PlanSpec {
        PlanSpec {
            plan_id: self.plan_id.clone(),
            account_id: self.account_id.clone(),
            amount: self.amount.clone(),
            currency: self.currency.clone(),
            note: self.note.clone(),
        }
    }
}

/// Sken aktívnych plánov knihy z jej ledger kanála, zoradené
/// `(created_seq, plan_id)` vzostupne — deterministické poradie, ktoré
/// stránkovacia routa používa ako keyset bez `OFFSET`.
pub fn scan_active_plans(
    store: &crate::store::Store,
    book_id: &str,
) -> Result<Vec<PlanEntry>, crate::store::StoreError> {
    use myhsn_core::record::{Envelope, Payload, RecordKind};
    let channel = super::book_channel_id(store.read_conn(), book_id)?;
    let Some(channel) = channel else {
        return Ok(Vec::new()); // kniha bez kanála = plány nie sú (404 rieši routa)
    };
    let log = store.channel_log(&channel)?;
    // BTreeMap, nie HashMap: poradie vložené do výsledku je deterministické
    // aj pred triedením a posledný fakt vyhráva (log ide od najstaršieho).
    let mut facts: std::collections::BTreeMap<String, Option<PlanEntry>> = Default::default();
    for (_node_epoch, node_seq, raw) in &log {
        let Ok(env) = Envelope::decode(raw) else {
            continue; // neprečítateľný záznam: čítací pohľad preskočí, rebuild zomrie hlasne
        };
        if env.kind != RecordKind::FinOp {
            continue;
        }
        let Ok(Payload::FinOp { op }) = env.payload() else {
            continue;
        };
        // **Replay:** čítame históriu, ktorú log už prijal; živá stráž
        // neznámych kľúčov tu nesmie rozhodovať (#1788).
        let Ok(parsed) = super::parse_op_in(&op, ParseMode::Replay) else {
            continue;
        };
        match parsed.op_type.as_str() {
            "plan_create" => {
                facts.insert(
                    parsed.data.get("plan_id").and_then(Value::as_str).unwrap_or_default().to_string(),
                    PlanEntry::from_op(&parsed, *node_seq),
                );
            }
            "plan_delete" => {
                facts.insert(
                    parsed.data.get("plan_id").and_then(Value::as_str).unwrap_or_default().to_string(),
                    None,
                );
            }
            _ => {}
        }
    }
    let mut out: Vec<PlanEntry> = facts.into_values().flatten().collect();
    out.sort_by(|a, b| {
        (a.created_seq, &a.plan_id).cmp(&(b.created_seq, &b.plan_id))
    });
    Ok(out)
}

// --- scheduler (rez 3, WI 59) ----------------------------------------------
//
// **Žiadny časovač v procese** (zadanie rezu 3): scheduler je funkcia,
// ktorú spúšťa operátor (cron na dev node) cez REST routu. Dátum
// referencie dostáva ako parameter — doménová `next_occurrences` nesmie
// vidieť systémové hodiny (rez 1) a uzol si ich neposvieti sám.
//
// **Idempotencia má dve vrstvy a obe sú potrebné:**
// 1. pred generovaním sa pýta `fin_applied_op` na derivovaný `op_id` —
//    druhý beh **nevadí logu** (žiadny duplicitný append záznamu),
// 2. autorita je stále atomická write-cesta: `generate_occurrence` →
//    `submit_core` (append + brána + aplikácia v jednej SQLite
//    transakcii) a `apply_op` cez `INSERT OR IGNORE` na `fin_applied_op`
//    — pri preteku dvoch schedulerov medzi kontrolou a zápisom rozhoduje
//    táto vrstva, nie kontrola (preto kontrola nesmie byť jediná).
//
// Termíny **minulosti** sa nedotvárajú: `next_occurrences` vracia termíny
// ostro za referenciou (rez 1) a scheduler generuje len do horizontu
// `until`. Minulý termín, ktorý uzol zmeškal, sa nevracia späť tichým
// backfillom — operátor to vidí v reporte (plan generuje od ďalšieho).

/// Report jedného behu scheduleru pre jednu knihu.
#[derive(Debug, Default)]
pub struct RunReport {
    pub plans: usize,
    pub generated: usize,
    pub already_applied: usize,
    /// `(plan_id, dôvod)` — čiastkové zlyhanie jedného plána nesmie zrušiť
    /// beh ostatných (každý plán je samostatná write-cesta).
    pub errors: Vec<(String, String)>,
}

/// Spusť scheduler pre knihu: pre každý aktívny plán vygeneruj termíny
/// doménou `next_occurrences` (referencia ostro za, strop
/// `MAX_OCCURRENCES`), odfiltruj nad horizont `until` a každý termín
/// pošli `generate_occurrence` → `submit_core`.
///
/// **Kotva je parameter, nie systémové hodiny** — na živej REST ceste ju
/// volajúci dostáva ako dnešok uzla (`rest_plans::run_plans`); minulosť
/// sem patrí len cez **interné** volanie (deterministické testy), nie cez
/// API (WI 59, blocker 1 z review #2269).
///
/// **Pred generovaním** sa plán kontroluje na zhodu meny s účtom
/// (`plan_currency`, blocker 2 z review #2269) — historické plány
/// zapísané pred strážou z !107 nesmú generovať peniaze v inej mene,
/// než účet hovorí.
///
/// **Autor termínu (`by`) je podpisovateľ `plan_create`** (`created_by`
/// z logu), nie ten, kto beh spustil — F14c; spúšťač je operátor.
pub fn run_due(
    store: &crate::api::SharedStore,
    limits: &myhsn_core::modules::ModuleLimits,
    book_id: &str,
    reference: finance_dom::Date,
    until: finance_dom::Date,
) -> Result<RunReport, crate::store::StoreError> {
    use finance_dom::{next_occurrences, MAX_OCCURRENCES};
    let mut report = RunReport::default();

    // 1) sken logu — jedna uzamknutá fáza, zámok držať cez generovanie
    //    by blokovalo write-cestu (submit_core si lockne sám).
    let plans = {
        let s = crate::api::lock(store);
        scan_active_plans(&s, book_id)?
    };
    report.plans = plans.len();

    // 2) termíny + kontrola `fin_applied_op` (vrstva 1 idempotencie)
    let mut todo: Vec<(PlanEntry, String)> = Vec::new();
    {
        let s = crate::api::lock(store);
        for plan in plans {
            // **WI 59 — blocker 2 z review #2269:** menová stráž PRIAMO
            // PRI generovaní. Brána `plan_currency` (z !107) platí len pre
            // NOVÉ `plan_create`; plán, ktorý je v logu už spred nej (EUR
            // účet × CZK plán), by inak generoval `txn_create` v mene
            // účtu — D-35: transakcia menu účtu **dedí** a `plan.currency`
            // sa pri generovaní nikde nečíta. Peniaze v zlom jazyku sú
            // tichá korupcia, nie formát. Nezhoda = chybový záznam s
            // kódom `plan_currency` v reporte a **nič sa negeneruje**.
            // Je to správanie GENEROVANIA, nie validácia operácie:
            // kontrola nežije v `parse_op` ani `gate`, takže replay,
            // rebuild aj restore históriu prijímajú naďalej (#1788).
            let acc_cur: Option<String> = s
                .read_conn()
                .query_row(
                    "SELECT currency FROM fin_account WHERE book_id = ?1 AND account_id = ?2",
                    rusqlite::params![book_id, plan.account_id],
                    |r| r.get(0),
                )
                .ok();
            if let Some(acc_cur) = acc_cur {
                if plan.currency != acc_cur {
                    report.errors.push((
                        plan.plan_id.clone(),
                        format!(
                            "plan_currency: plan pouziva menu '{}', ucet '{}'",
                            plan.currency, acc_cur
                        ),
                    ));
                    continue;
                }
            }
            // účet bez projekčného riadku (zmazaný) ošetrí brána pri
            // generovaní (`account_not_found`); menu tu netipujeme.
            let Some(freq) = plan.domain_frequency() else {
                report
                    .errors
                    .push((plan.plan_id, "plan: neplatna frekvencia v logu".into()));
                continue;
            };
            let dates = match next_occurrences(reference, freq, MAX_OCCURRENCES) {
                Ok(d) => d,
                Err(e) => {
                    report.errors.push((plan.plan_id, format!("plan: {e}")));
                    continue;
                }
            };
            for d in dates {
                let iso = d.to_iso();
                if d > until {
                    break; // ostro rastúci zoznam: za horizontom už nič nie je
                }
                let (op_id, _) = derived_ids(&plan.plan_id, &iso);
                let applied: bool = s
                    .read_conn()
                    .query_row(
                        "SELECT 1 FROM fin_applied_op WHERE op_id = ?1",
                        rusqlite::params![op_id],
                        |_| Ok(true),
                    )
                    .unwrap_or(false);
                if applied {
                    report.already_applied += 1; // vrstva 1: log sa neduplikuje
                    continue;
                }
                todo.push((plan.clone(), iso));
            }
        }
    }

    // 3) generovanie — atomická write-cesta (vrstva 2 rozhoduje pri preteku)
    for (plan, iso) in todo {
        let Some(author) = decode_author(&plan.created_by) else {
            report
                .errors
                .push((plan.plan_id, "plan: by nie je hex 32-bytove ID".into()));
            continue;
        };
        match generate_occurrence(store, limits, &author, book_id, &plan.spec(), &iso) {
            Ok(_) => report.generated += 1,
            Err(e) => report.errors.push((plan.plan_id, e.message().to_string())),
        }
    }
    Ok(report)
}

/// `by` z logu (hex) → 32-bytové ID autora. Neuveriteľný tvar = `None`
/// (chybový záznam v reporte), nie panika.
fn decode_author(hex: &str) -> Option<[u8; 32]> {
    myhsn_core::record::from_hex(hex).and_then(|b| <[u8; 32]>::try_from(b).ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::is_uuid;

    /// **Blocker 2 z review #2269 — menová nezhoda pri generovaní.**
    /// Historická `plan_create` v logu (EUR účet × CZK plán, zápis spred
    /// !107, kde stráž `plan_currency` v bráne ešte nebola) musí scheduler
    /// odmietnuť chybovým záznamom s kódom `plan_currency` a **nič
    /// negenerovať** — žiadny riadok v `fin_transaction`. Zároveň MUSÍ
    /// replay tej istej operácie zostať čistý: kontrola žije v `run_due`
    /// (správanie generovania), nie v `parse_op`/`gate`, takže rebuild
    /// minulosť naďalej prijíma (#1788).
    #[test]
    fn run_due_plan_v_inej_mene_uctu_plan_currency_a_nic_negenerovane() {
        use super::super::{
            hist_plan_op_wrong_currency, parse_op_in, rebuild_projection, sql_err, apply_op,
            uuid_v4, FIN_ID, FIN_SCHEMA_VERSION, FINANCE, HIST_PLAN_WRONG_CURRENCY_PLAN_ID,
            LEDGER_PREFIX,
        };
        use crate::store::Store;
        use myhsn_core::channel::ChannelKind;
        use myhsn_core::modules::Module as _;
        use myhsn_core::record::{to_hex, Payload};
        use std::sync::{Arc, Mutex};

        let mut store = Store::open_in_memory().unwrap();
        store
            .apply_module_migrations(
                FIN_ID,
                FIN_SCHEMA_VERSION,
                &FINANCE.migrations(),
            )
            .unwrap();
        let acc = store
            .create_account("wi59-zla-mena", "$argon2id$v=19$m=1,t=1,p=1$x$y", 1_700_003_000)
            .unwrap();
        let book_id = uuid_v4();
        // log stavaný to istou cestou čo rebuild/restore: append uzlom
        // podpísanej obálky + **Replay** parse + apply — presne to, čo
        // urobil uzol pred !107
        let ops = hist_plan_op_wrong_currency(&book_id, &to_hex(&acc.id));
        store
            .transactional(|tx| {
                let ch = Store::create_channel_in(
                    tx,
                    &format!("{}{book_id}", LEDGER_PREFIX),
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
                    let parsed = parse_op_in(op, ParseMode::Replay)
                        .map_err(|e| sql_err(e.reason))?;
                    apply_op(tx, &parsed, &env.hash())?;
                }
                Ok(())
            })
            .unwrap();

        // **scheduler:** menová nezhoda = chybový záznam, nič negenerovať
        let shared: crate::api::SharedStore = Arc::new(Mutex::new(store));
        let limits = myhsn_core::modules::ModuleLimits::new(std::collections::BTreeMap::new());
        let reference = finance_dom::Date::from_iso("2026-01-01").unwrap();
        let until = finance_dom::add_days(reference, 180).unwrap();
        let report = run_due(&shared, &limits, &book_id, reference, until).unwrap();
        assert_eq!(report.plans, 1, "historicka plan op je aktivny plan (read path #1788)");
        assert_eq!(report.generated, 0, "menova nezhoda NESMIE nic generovat: {:?}", report.errors);
        assert_eq!(report.already_applied, 0);
        assert_eq!(report.errors.len(), 1, "prave jeden chybovy zaznam: {:?}", report.errors);
        assert_eq!(report.errors[0].0, HIST_PLAN_WRONG_CURRENCY_PLAN_ID);
        assert!(
            report.errors[0].1.starts_with("plan_currency:"),
            "chybovy zaznam musi nest kod plan_currency: {:?}",
            report.errors[0].1
        );
        {
            let s = crate::api::lock(&shared);
            let rows: i64 = s
                .read_conn()
                .query_row(
                    "SELECT COUNT(*) FROM fin_transaction WHERE book_id = ?1",
                    rusqlite::params![book_id.as_str()],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(rows, 0, "projekcia musi ostat prazdna (ziadny tichy backfill)");
        }

        // **replay starej plan op nepokazeny:** rebuild prehra tu istu
        // historicku operaciu bez chyby — kontrola meny NIE je validacia
        // operacie, zivotny cyk logu ju nesmie vidiet
        {
            let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
            let sucet = rebuild_projection(&mut s, &book_id).unwrap();
            assert!(!sucet.is_empty(), "rebuild s historickou plan op v inej mene prechadza");
        }
    }

    #[test]
    fn derived_ids_sú_deterministické_a_uuid_tvaru() {
        let (a1, t1) = derived_ids("11111111-1111-4111-8111-111111111111", "2026-01-31");
        let (a2, t2) = derived_ids("11111111-1111-4111-8111-111111111111", "2026-01-31");
        assert_eq!(a1, a2, "rovnaký (plan, date) musí dať rovnaký op_id");
        assert_eq!(t1, t2);
        assert_ne!(a1, t1, "op_id a tx_id toho istého termínu sa nesú rovnať");
        assert!(is_uuid(&a1) && is_uuid(&t1), "tvar musí prejsť bránou is_uuid");
        let (b1, _) = derived_ids("11111111-1111-4111-8111-111111111111", "2026-02-28");
        assert_ne!(a1, b1, "iný dátum musí dať iný op_id");
        let (c1, _) = derived_ids("22222222-2222-4222-8222-222222222222", "2026-01-31");
        assert_ne!(a1, c1, "iný plán musí dať iný op_id");
    }

    #[test]
    fn tvar_plánu_hryze() {
        let ok = serde_json::json!({
            "plan_id": "11111111-1111-4111-8111-111111111111",
            "account_id": "22222222-2222-4222-8222-222222222222",
            "frequency": "monthly",
            "day_of_month": 31,
            "amount": "1250.00",
            "currency": "EUR",
        });
        assert!(validate_shape("plan_create", &ok, ParseMode::Live).is_ok());
        // neznámy kľúč: živá cesta hlasne, replay ho prijme (#1788)
        let mut bad = ok.clone();
        bad["amunt"] = serde_json::json!("1.00");
        assert!(validate_shape("plan_create", &bad, ParseMode::Live).is_err());
        assert!(validate_shape("plan_create", &bad, ParseMode::Replay).is_ok());
        // 31. február padá už pri zápise, nie ticho pri generovaní
        let mut feb = ok.clone();
        feb["frequency"] = serde_json::json!("yearly");
        feb["month"] = serde_json::json!(2);
        assert!(validate_shape("plan_create", &feb, ParseMode::Live).is_err());
        // suma nie je kanonický desatinný text → žiadne tiché float
        let mut f = ok.clone();
        f["amount"] = serde_json::json!("1250,00");
        assert!(validate_shape("plan_create", &f, ParseMode::Live).is_err());
        let mut g = ok.clone();
        g["amount"] = serde_json::json!(1250.0);
        assert!(validate_shape("plan_create", &g, ParseMode::Live).is_err());
    }

    /// **WI 197 — vacuity D-125.2: `plan_create` s `category_id` padá na
    /// `unknown_field` (422), nie na kategórovú bránu.**
    ///
    /// Brána D-125.2 (`!108`) kryje `txn_create`/`txn_update`; plány kľúč
    /// `category_id` nemajú, tak sa ani nedá testovať „plan priraďuje
    /// košovanú kategóriu“. Tento test je poistka, že si nik kľúč nesmyšlí:
    /// cudzie telo odmietne Live cesta hlasným `unknown_field` a REST to
    /// namapuje na **422** (merané priamo na `reject()`, ktorá o tom
    /// rozhoduje — `REJECT_CODES`, `rest_accounts.rs:697`). Replay kľúč
    /// prijme, brána ani stráž sú Live-only architektúra (#1788).
    #[tokio::test]
    async fn wi197_plan_create_category_id_unknown_field_422() {
        use super::super::rest_accounts::reject;
        use super::super::sql_err;
        use axum::http::StatusCode;
        use axum::response::IntoResponse as _;

        let ok = serde_json::json!({
            "plan_id": "11111111-1111-4111-8111-111111111111",
            "account_id": "22222222-2222-4222-8222-222222222222",
            "frequency": "monthly",
            "day_of_month": 31,
            "amount": "1250.00",
            "currency": "EUR",
        });
        // platné UUID — keby padlo na tvar UUID, nebola by to dôkaz o
        // neznámom kľúči; padnúť musí na kľúč, nie na hodnotu
        let mut with_cat = ok.clone();
        with_cat["category_id"] =
            serde_json::json!("33333333-3333-4333-8333-333333333333");

        let live = validate_shape("plan_create", &with_cat, ParseMode::Live)
            .expect_err("plan_create s category_id NESMIE prejsť živou cestou");
        assert!(
            live.reason.starts_with("unknown_field: kľúč „category_id“"),
            "cudzí kľúč musí padnúť na unknown_field, nie na kategórovú bránu: {live:?}"
        );
        // Live-only architektúra (#1788): replay prijme záznam tak, ako bol
        // prijatý — minulosť sa spätne nesprísňuje
        assert!(
            validate_shape("plan_create", &with_cat, ParseMode::Replay).is_ok(),
            "replay nesmie spätne odmietať historickú operáciu"
        );

        // 422 nie je predpoklad: meriame na funkcii, ktorá o nej rozhoduje.
        // **D-127:** surovú hlavičku brány podávame bez predpony — `sql_err`
        // (= `StoreError::ModuleFailure`) ju pridá v Display presne raz a
        // `reject()` ju oreže skôr, než správa uvidí klienta.
        let resp = reject(&sql_err(live.reason)).into_response();
        assert_eq!(
            resp.status(),
            StatusCode::UNPROCESSABLE_ENTITY,
            "neznámy kľúč je 422, nie 409/400"
        );
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            v["code"].as_str(),
            Some("unknown_field"),
            "strojový kód odpovede: {v}"
        );
    }

    /// **WI 197 — pin: `PLAN_CREATE_KEYS` neobsahuje žiadny referenčný kľúč
    /// na kategóriu.**
    ///
    /// D-125.2 je pre `plan_create` vacuou práve preto, že tento zoznam
    /// `category_id` (ani podobný) neobsahuje. Ak by niekto taký kľúč pridal
    /// bez brány, vacuity by sa ticho zmenila na nekrytú referenciu — tento
    /// test vtedy rozbije CI a vynúti aj bránu Live-only podľa vzora `!108`
    /// (`check_category_ref`, kód `category_trashed`). Pozri dokumentačný
    /// komentár priamo pri `PLAN_CREATE_KEYS`.
    #[test]
    fn wi197_plan_create_keys_obsahuju_nol_category_referencii() {
        for keys in [PLAN_CREATE_KEYS, PLAN_DELETE_KEYS] {
            for k in keys {
                assert!(
                    !k.contains("category"),
                    "kľúč '{k}' referuje na kategóriu: D-125.2 sa tým vzťahuje \
                     na plány a v tom istom MR musí pribudnúť brána Live-only \
                     podľa vzora !108 (check_category_ref, category_trashed)"
                );
            }
        }
    }

    /// **WI 348 rez 2 — `weekday_name` je inverzia k `WEEKDAYS`.** Abeceda
    /// dňa v logu je jedno pravidlo na jednom mieste (D-37): import píše
    /// reťazec, `domain_frequency` ho číta späť na `Weekday`. Test drží,
    /// že poradie `WEEKDAYS` (pondelok…nedeľa) je skutočne poradie, ktoré
    /// `weekday_name` predpokladá — inak by import posunul každý týždenný
    /// plán o deň a nič by to nehlasilo.
    #[test]
    fn wi348_weekday_name_drzi_poradie_weekdays() {
        use finance_dom::Weekday;
        let dni = [
            Weekday::Monday,
            Weekday::Tuesday,
            Weekday::Wednesday,
            Weekday::Thursday,
            Weekday::Friday,
            Weekday::Saturday,
            Weekday::Sunday,
        ];
        for (i, d) in dni.iter().enumerate() {
            assert_eq!(weekday_name(*d), WEEKDAYS[i], "poradie {i}");
            assert!(WEEKDAYS.contains(&weekday_name(*d)), "abeceda logu");
        }
        // round-trip: meno → doména → meno (inverzia je obojsmerná)
        for w in WEEKDAYS {
            let entry = PlanEntry {
                plan_id: String::new(),
                account_id: String::new(),
                amount: String::new(),
                currency: String::new(),
                note: None,
                frequency: "weekly".to_string(),
                weekday: Some(w.to_string()),
                day_of_month: None,
                month: None,
                created_seq: 0,
                created_ts: 0,
                created_by: String::new(),
            };
            let back = entry
                .domain_frequency()
                .unwrap_or_else(|| panic!("'{w}' nie je doménová frekvencia"));
            match back {
                finance_dom::Frequency::Weekly(d) => assert_eq!(weekday_name(d), w),
                other => panic!("weekly sa vrátilo ako {other:?}"),
            }
        }
    }

    /// **WI 348 rez 2 — `batch_id` je kľúč `plan_create`, nie `plan_delete`.**
    /// Import pečiatkuje dávku do každej operácie plánu; kompenzácia
    /// (`plan_delete`) ju nesmie niesť (#3809 — inak by sa undo kompenzovalo
    /// samo). Merané na `validate_shape` v **Live** režime, lebo práve živá
    /// stráž neznámych kľúčov by operáciu importu zamietla.
    #[test]
    fn wi348_plan_create_niesie_batch_id_plan_delete_nie() {
        let create = serde_json::json!({
            "plan_id": "0f5d4a92-3c1e-4c0a-9b7f-2a6e0b7c1d21",
            "account_id": "0f5d4a92-3c1e-4c0a-9b7f-2a6e0b7c1d22",
            "frequency": "weekly",
            "weekday": "monday",
            "amount": "-15.00",
            "currency": "EUR",
            "batch_id": "0f5d4a92-3c1e-4c0a-9b7f-2a6e0b7c1d23",
        });
        validate_shape("plan_create", &create, ParseMode::Live)
            .expect("importovaný plan_create s batch_id prejde živou strážou");
        let delete = serde_json::json!({
            "plan_id": "0f5d4a92-3c1e-4c0a-9b7f-2a6e0b7c1d21",
            "batch_id": "0f5d4a92-3c1e-4c0a-9b7f-2a6e0b7c1d23",
        });
        let e = validate_shape("plan_delete", &delete, ParseMode::Live)
            .expect_err("kompenzácia nesmie niesť batch_id (#3809)");
        assert!(e.reason.contains("batch_id"), "menovitý kľúč: {}", e.reason);
    }
}
