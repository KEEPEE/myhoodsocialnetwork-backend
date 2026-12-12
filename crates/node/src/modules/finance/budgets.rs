//! **F18j rez 2 (WI 61 / MYHSN-85):** rozpočet ako **bežná podpísaná
//! operácia** — bez novej tabuľky, bez migrácie V15, bez obídenia brány.
//!
//! # Kde žije rozpočet (aditívna cesta, nie V15)
//! Rozpočet (kategória + obdobie + suma + mena) je **metadáta operácie v
//! existujúcej štruktúre**: `fin.op` typu `budget_set` / `budget_delete`,
//! appendnutá do ledger kanála knihy `fin:<book_id>` — do logu operácií,
//! ktorý už existuje a je append-only. **Žiadna nová tabuľka, žiadny
//! `ALTER TABLE`, teda žiadne V15 (D-100).** Rozhodnutie je vedomé po
//! precedentu WI 59 rez 2 ([`super::plans`]): projekcia rozpočet v tomto
//! reze **nematerializuje** (nemá kam — materializácia by bola nová
//! tabuľka = migrácia). Skutočnosť (`actual`) už v projekcii je —
//! `fin_transaction`; čerpanie počíta doména rez 1
//! ([`myhsn_finance::budget::budget_period_sums`]) z transakcií, nikdy ho
//! neukladá klient. Čítací pohľad na plány rozpočtu je sken logu (rebuild
//! ho predsa prehráva); routa a FE súpis prídu v reze 3. `apply` je preto
//! **no-op projekcie**: rozpočet je fakt v logu, log je autorita (D-35).
//!
//! # Write-cesta = tá istá ako pri manuálnej transakcii (D-35/D-37)
//! `rest_accounts::submit_core` = append + `parse_op` Live + `gate_op` +
//! `apply_op` v **jednej SQLite transakcii**; WS cesta ide cez
//! `pre_append_check` → `gate_op` — ten istý rozcestník, jedna matica rolí.
//! Idempotencia: `op_id` + `fin_applied_op` (`INSERT OR IGNORE`), druhá
//! aplikácia tej istej operácie je no-op.
//!
//! # Peniaze (D-35/D-74/D-75)
//! Suma rozpočtu je **kanonický desatinný text** (tá istá stráž
//! `is_canonical_decimal` ako `txn_create`/`plan_create`) — žiadne `f64`.
//! Mierku neurčuje operácia ani tichá `2`: brána ju vynucuje voči
//! **`currency_scale` knihy** (`check_amount_canonical` → 400
//! `amount_format`) a mena rozpočtu sa musí rovnať **mene knihy** — rez 1
//! uzavrel, že riadok v inej mene než mena knihy je chyba
//! (`CurrencyMismatch`), nie tichá konverzia; rozpočet na tom stojí.
//!
//! # ParseMode (rozhodnutie riaditeľa #1788)
//! Stráž neznámych kľúčov beží len na živej ceste — replay (`rebuild_projection`)
//! aj restore (archív) prijmú historickú rozpočtovú operáciu tak, ako bola
//! prijatá. Pravidlá **tvaru** platia v oboch režimoch: replay nie je režim
//! „všetko prejde“.

use super::accounts::{reject_unknown_keys, req_uuid};
use super::{
    check_amount_canonical, is_canonical_decimal, is_currency, FinOp, ModuleOpError, ParseMode,
    StoreError,
};
use myhsn_core::record::{Envelope, Payload, RecordKind};
use rusqlite::Connection;
use serde_json::Value;
use std::collections::HashMap;

/// Typy rozpočtov — **aditívne**, existujúce typy sa nepremenovali.
pub const BUDGET_OP_TYPES: [&str; 2] = ["budget_set", "budget_delete"];

pub fn is_budget_op(t: &str) -> bool {
    BUDGET_OP_TYPES.contains(&t)
}

/// Kľúče `budget_set` — stráž neznámych kľúčov beží len na živej ceste
/// (rozhodnutie #1788): replay a restore prijmú historický záznam tak,
/// ako bol prijatý.
///
/// `batch_id` (WI 348): import dávkových operácií pečiatkuje identitu
/// dávky do `data` každej operácie — rovnako ako to robia `account_create`
/// a ďalšie (accounts.rs:694, 764, 807, 822). Bez tohto kľúča by živá stráž
/// odmietla každú importovanú rozpočovú operáciu (`import_op_shape_rejected`)
/// a undo by nemal čo nájsť. Kompenzácia (`budget_delete`) kľúč NENESIE —
/// kompenzácia nepatrí do žiadnej dávky (WI 300, #3809).
const BUDGET_SET_KEYS: &[&str] = &[
    "budget_id",
    "category_id",
    "year",
    "month",
    "amount",
    "currency",
    "note",
    "batch_id",
];
/// **WI 396 (rozhodnutie #4694, B):** `undo_of` je voliteľný kľúč
/// **kompenzácie** — davková cesta `import/undo` ním menuje operáciu, ktorej
/// dedup marker (`fin_applied_op`) má aplikácia kompenzácie zmazať, aby
/// re-import toho istého súboru rozpočet napísal znova. Ručný
/// `budget_delete` z REST ho NEPÍŠE (marker sa nim nemaže) a WS ho odmieta
/// menovitým kódom (`finance::pre_append_check`).
const BUDGET_DELETE_KEYS: &[&str] = &["budget_id", "undo_of"];

fn req_text<'a>(data: &'a Value, key: &str) -> Result<&'a str, ModuleOpError> {
    data.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ModuleOpError::new(format!("budget: chýba reťazec '{key}'")))
}

/// Tvar rozpočtovej operácie. **Živá cesta** (stráž neznámych kľúčov
/// rešpektuje `ParseMode`); pravidlá tvaru platia v oboch režimoch.
///
/// Rozpočet je **nový typ** — žiadna historická operácia tohto typu v
/// logoch existovať nemôže, preto pravidlá obdobia (rozsahy `year`/
/// `month`) môžu platiť v oboch režimoch bez rizika, že sprísnime
/// minulosť (pravidlo [`ParseMode`]).
pub fn validate_shape(op_type: &str, data: &Value, mode: ParseMode) -> Result<(), ModuleOpError> {
    match op_type {
        "budget_set" => {
            req_uuid(data, "budget_id")?;
            req_uuid(data, "category_id")?;
            // Obdobie = kalendárny mesiac, tie isté rozsahy ako doména
            // rez 1 (`BudgetPeriod { year: i32, month: u8 1..=12 }`).
            // Kód `budget_period` je v tabuľke `REJECT_CODES` (400) —
            // zlý tvar hodnoty, nie konflikt so stavom knihy.
            data.get("year")
                .and_then(Value::as_i64)
                .filter(|y| (1..=9999).contains(y))
                .ok_or_else(|| {
                    ModuleOpError::new("budget_period: year musi byt cele cislo 1..=9999")
                })?;
            data.get("month")
                .and_then(Value::as_i64)
                .filter(|m| (1..=12).contains(m))
                .ok_or_else(|| {
                    ModuleOpError::new("budget_period: month musi byt cele cislo 1..=12")
                })?;
            // Suma: tá istá stráž kanonického desatinného textu ako
            // `txn_create`/`plan_create` (D-35). Mierku voči škále knihy
            // rieši až brána — tu nesmie vzniknúť tichá predpokladaná `2`.
            match data.get("amount") {
                Some(Value::String(s)) if is_canonical_decimal(s) => {}
                Some(Value::String(s)) => {
                    return Err(ModuleOpError::new(format!(
                        "budget: amount '{s}' nie je kanonicky desatiny text"
                    )));
                }
                Some(_) => {
                    return Err(ModuleOpError::new(
                        "budget: amount musi byt retazec s desatinnou sumou",
                    ));
                }
                None => return Err(ModuleOpError::new("budget: chýba amount")),
            }
            let cur = req_text(data, "currency")?;
            if !is_currency(cur) {
                return Err(ModuleOpError::new(format!(
                    "budget: currency musi byt ISO 4217 kod, nie '{cur}'"
                )));
            }
            if let Some(n) = data.get("note") {
                let n = n
                    .as_str()
                    .ok_or_else(|| ModuleOpError::new("budget: note musi byt retazec"))?;
                if n.chars().count() > 500 {
                    return Err(ModuleOpError::new("budget: note ma max 500 znakov"));
                }
            }
            reject_unknown_keys(data, BUDGET_SET_KEYS, mode)?;
        }
        "budget_delete" => {
            req_uuid(data, "budget_id")?;
            // **WI 396 (#4694 B):** `undo_of` je nepovinný a len pre
            // kompenzáciu davky. Je to UUID operácie — nedokonalý tvar
            // odmietame menovito, lebo by znamenal marker, ktorý sa nikdy
            // nenájde, teda tiché nemazanie.
            if data.get("undo_of").is_some() {
                req_uuid(data, "undo_of")?;
            }
            reject_unknown_keys(data, BUDGET_DELETE_KEYS, mode)?;
        }
        other => {
            return Err(ModuleOpError::new(format!("budget: neznamy typ '{other}'")));
        }
    }
    Ok(())
}

/// Aplikácia rozpočtu na projekciu: **vedomé no-op** (precedent [`super::plans::apply`]).
/// Rozpočet žije v logu (append-only, rebuild ho prehráva); materializácia
/// do tabuľky by bola nová tabuľka = migrácia V15 (D-100), ktorú tento rez
/// zámerne nerobí. `fin_applied_op` (idempotencia) a hashovací reťazec
/// kanála platia aj pre rozpočtové operácie — miznutie rozpočtu z logu by
/// znamenalo zlomený reťazec, nie tichú stratu.
pub fn apply(_conn: &Connection, _op: &FinOp) -> Result<(), StoreError> {
    Ok(())
}

/// Brána rozpočtových operácií: rola (Vlastník/Správca — slovník spravuje
/// rovnako ako slovník príjemcov/štítkov), existencia knihy a pri
/// `budget_set` aj **existencia kategórie**, **zhoda meny s menou knihy** a
/// **mierka sumy voči `currency_scale` knihy**.
///
/// Existencia kategórie tu, nie až pri čítaní: rozpočet mieriaci na
/// neexistujúcu kategóriu by prešiel zápisom a pri každom reporte by
/// doména rez 1 hlásila nesúlad — hlasná chyba pri zápise je korektnejšia
/// (rovnaké rozhodnutie ako `account_not_found` pri `plan_create`).
///
/// Existencia rozpočtu sa nestrážia: log je append-only a jeho čítací
/// pohľad (posledný fakt na `budget_id`) patrí rezu 3. `budget_delete` na
/// neznámy `budget_id` je idempotentný tombstone, nie chyba.
pub fn gate(
    conn: &Connection,
    op: &FinOp,
    author: &str,
    book_known: bool,
) -> Result<(), ModuleOpError> {
    if !is_budget_op(&op.op_type) {
        return Ok(());
    }
    if !book_known {
        return Err(ModuleOpError::new("book_not_found: kniha neexistuje"));
    }
    // rovnaké čítanie role ako `accounts::gate` / `plans::gate` — iná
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
    if op.op_type == "budget_set" {
        let category_id = req_uuid(&op.data, "category_id")?;
        let exists: bool = conn
            .query_row(
                "SELECT 1 FROM fin_category WHERE book_id = ?1 AND category_id = ?2",
                rusqlite::params![op.book_id, category_id],
                |_| Ok(true),
            )
            .unwrap_or(false);
        if !exists {
            return Err(ModuleOpError::new(
                "category_not_found: kategória neexistuje (rozpočet nesmie mieriac na nikoho)",
            ));
        }
        // Mena a mierka **knihy** (D-74): rozpočet je knižný fakt, rez 1
        // definoval riadok v inej mene ako chybu, nie tichú konverziu.
        let (book_cur, scale): (String, u8) = conn
            .query_row(
                "SELECT currency, currency_scale FROM fin_book WHERE book_id = ?1",
                rusqlite::params![op.book_id],
                |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u8)),
            )
            .map_err(|_| ModuleOpError::new("book_not_found: kniha neexistuje"))?;
        let cur = req_text(&op.data, "currency")?;
        if cur != book_cur {
            return Err(ModuleOpError::new(format!(
                "budget_currency: kniha pouziva menu '{book_cur}', rozpočet nemaze pisat v menu '{cur}'"
            )));
        }
        // Mierka: presne `scale` desatinných miest (D-75) — tá istá
        // funkcia a ten istý kód `amount_format` ako pri `txn_create`.
        let amount = req_text(&op.data, "amount")?;
        check_amount_canonical(amount, scale)?;
    }
    Ok(())
}

/// Minimálny pohľad na rozpočet pre čítací sken logu (rez 3). Tvar už
/// strážila [`validate_shape`] pri zápise — tu len vyberieme polia;
/// neplatný záznam vráti `None` (volajúci preskočí, nikdy nepadá).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetSpec {
    pub budget_id: String,
    pub category_id: String,
    pub year: i32,
    pub month: u8,
    /// Kanonický desatinný text (D-35) — mierku pri zápise strážila brána
    /// voči `currency_scale` knihy.
    pub amount: String,
    pub currency: String,
    pub note: Option<String>,
}

pub fn budget_from_data(data: &Value) -> Option<BudgetSpec> {
    Some(BudgetSpec {
        budget_id: data.get("budget_id")?.as_str()?.to_string(),
        category_id: data.get("category_id")?.as_str()?.to_string(),
        year: data.get("year")?.as_i64()? as i32,
        month: data.get("month")?.as_i64()? as u8,
        amount: data.get("amount")?.as_str()?.to_string(),
        currency: data.get("currency")?.as_str()?.to_string(),
        note: data.get("note").and_then(Value::as_str).map(str::to_string),
    })
}

// --- čítací pohľad (F18j rez 3, WI 61) --------------------------------------

/// Kľúč deterministického zoradenia aj keyset cursora zároveň:
/// `(year, month, category_id, budget_id)` vzostupne. Ten istý reťazec
/// poradia vidí ORDER v pamäti aj porovnanie cursora — dve pravidlá, ktoré
/// sa nemôžu rozísť, lebo je jedno.
pub fn view_key(s: &BudgetSpec) -> (i32, u8, &str, &str) {
    (s.year, s.month, s.category_id.as_str(), s.budget_id.as_str())
}

/// Zloží log rozpočtových operácií do **aktuálneho stavu**: `budget_set`
/// prepíše záznam na `budget_id` (posledná hodnota vyhráva), `budget_delete`
/// ho vyradí. Čítací pohľad teda neukazuje históriu — len posledný fakt,
/// čo karta vyžaduje. Operácie mimo rozpočtového typu sa ignorujú;
/// nečitateľný záznam sa **preskočí**, nikdy nepadá (precedent
/// [`budget_from_data`] a `plans::plan_from_data`, WI 59).
///
/// Zoradenie je deterministické podľa [`view_key`] — bez neho by stránkovanie
/// nemalo stabilný cursor a dve rovnaké volania vrátili rôzne odpovede.
pub fn fold_budget_ops(ops: impl IntoIterator<Item = FinOp>) -> Vec<BudgetSpec> {
    let mut current: HashMap<String, BudgetSpec> = HashMap::new();
    for op in ops {
        if !is_budget_op(&op.op_type) {
            continue;
        }
        match op.op_type.as_str() {
            "budget_set" => {
                if let Some(spec) = budget_from_data(&op.data) {
                    current.insert(spec.budget_id.clone(), spec);
                }
            }
            "budget_delete" => {
                if let Some(id) = op.data.get("budget_id").and_then(Value::as_str) {
                    current.remove(id);
                }
            }
            _ => {}
        }
    }
    let mut rows: Vec<BudgetSpec> = current.into_values().collect();
    rows.sort_by(|a, b| view_key(a).cmp(&view_key(b)));
    rows
}

/// **Čítací pohľad na rozpočty = sken logu `fin:<book_id>`** (rez 3).
/// Rozpočet sa nematerializuje (rez 2: `apply` je no-op, materializácia by
/// bola migrácia V15 — D-100), takže autoritou je jediný zdroj: ledger
/// kanál knihy. Sken parsuje operácie v `ParseMode::Replay` — **rovnakom
/// režime ako `rebuild_projection`** (WI 162, rozhodnutie #1788): čo
/// rebuild prijíma, to musí vidieť aj čitateľ; čo rebuild odmietne, pre
/// knihu neexistuje. Kniha bez kanála nemá log ani rozpočty → prázdna
/// množina, nie chyba.
pub fn current_budgets(
    store: &crate::store::Store,
    book_id: &str,
) -> Result<Vec<BudgetSpec>, StoreError> {
    let channel = {
        let conn = store.read_conn();
        super::book_channel_id(conn, book_id)?
    };
    let Some(channel) = channel else {
        return Ok(Vec::new());
    };
    let log = store.channel_log(&channel)?;
    let mut ops: Vec<FinOp> = Vec::new();
    for (_, _, raw) in &log {
        let Ok(env) = Envelope::decode(raw) else {
            continue; // nepočitateľná veta logu nepatrí do čítacieho pohľadu
        };
        if env.kind != RecordKind::FinOp {
            continue;
        }
        let Ok(Payload::FinOp { op }) = env.payload() else {
            continue;
        };
        let Ok(parsed) = super::parse_op_in(&op, ParseMode::Replay) else {
            continue;
        };
        // obranná vrstva: ledger kanál patrí jednej knihe a brána to
        // stráž pri zápise, ale čítací sken sa nesmie nechať zasiahnúť
        // operáciou z inej knihy, keby niekedy niečo povolila iná vrstva
        if parsed.book_id != book_id {
            continue;
        }
        ops.push(parsed);
    }
    Ok(fold_budget_ops(ops))
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::is_uuid;

    fn ok_data() -> Value {
        serde_json::json!({
            "budget_id": "11111111-1111-4111-8111-111111111111",
            "category_id": "22222222-2222-4222-8222-222222222222",
            "year": 2026,
            "month": 1,
            "amount": "1250.00",
            "currency": "EUR",
        })
    }

    #[test]
    fn tvar_rozpoctu_hryze() {
        let ok = ok_data();
        assert!(validate_shape("budget_set", &ok, ParseMode::Live).is_ok());
        // neznámy kľúč: živá cesta hlasne (`unknown_field`), replay ho
        // prijme (#1788) — presne to drží fixtúra historickej op
        let mut bad = ok.clone();
        bad["amunt"] = serde_json::json!("1.00");
        let live_err = validate_shape("budget_set", &bad, ParseMode::Live).unwrap_err();
        assert!(live_err.reason.starts_with("unknown_field:"), "{live_err:?}");
        assert!(validate_shape("budget_set", &bad, ParseMode::Replay).is_ok());
        // obdobie mimo rozsahu padá v oboch režimoch — nový typ, žiadna
        // história, a bez toho by rez 3 dostal rozpočet, ktorý nikdy
        // nenaviguje report (doména rez 1 má mesiac 1..=12)
        let mut m = ok.clone();
        m["month"] = serde_json::json!(13);
        let e = validate_shape("budget_set", &m, ParseMode::Live).unwrap_err();
        assert!(e.reason.starts_with("budget_period:"), "{e:?}");
        assert!(validate_shape("budget_set", &m, ParseMode::Replay).is_err());
        let mut y = ok.clone();
        y["year"] = serde_json::json!(0);
        assert!(validate_shape("budget_set", &y, ParseMode::Live).is_err());
        // suma nie je kanonický desatinný text → žiadne tiché float
        let mut f = ok.clone();
        f["amount"] = serde_json::json!("1250,00");
        assert!(validate_shape("budget_set", &f, ParseMode::Live).is_err());
        let mut g = ok.clone();
        g["amount"] = serde_json::json!(1250.0);
        assert!(validate_shape("budget_set", &g, ParseMode::Live).is_err());
        // mena musí byť ISO 4217
        let mut c = ok.clone();
        c["currency"] = serde_json::json!("euro");
        assert!(validate_shape("budget_set", &c, ParseMode::Live).is_err());
        // delete: len budget_id
        assert!(validate_shape(
            "budget_delete",
            &serde_json::json!({"budget_id": "11111111-1111-4111-8111-111111111111"}),
            ParseMode::Live
        )
        .is_ok());
    }

    #[test]
    fn read_pohlad_sedi_s_tvarom() {
        let spec = budget_from_data(&ok_data()).expect("fixtura je platný rozpočet");
        assert_eq!(spec.year, 2026);
        assert_eq!(spec.month, 1);
        assert_eq!(spec.amount, "1250.00");
        assert!(is_uuid(&spec.budget_id) && is_uuid(&spec.category_id));
        // neplatný záznam: None, nikdy panika (čítací sken preskočí)
        assert!(budget_from_data(&serde_json::json!({"budget_id": "x"})).is_none());
    }

    /// FinOp s daným typom/telom — dosť na zloženie čítacieho pohľadu.
    fn op(op_type: &str, data: serde_json::Value) -> FinOp {
        FinOp {
            op_id: "aaaaaaaa-0000-4000-8000-000000000000".to_string(),
            op_type: op_type.to_string(),
            book_id: "bbbbbbbb-0000-4000-8000-000000000000".to_string(),
            ts: 1,
            by: "c".repeat(64),
            expected_version: None,
            data,
        }
    }

    fn set(budget_id: &str, year: i64, month: i64, amount: &str) -> FinOp {
        op(
            "budget_set",
            serde_json::json!({
                "budget_id": budget_id,
                "category_id": "cccccccc-0000-4000-8000-000000000001",
                "year": year,
                "month": month,
                "amount": amount,
                "currency": "EUR",
            }),
        )
    }

    /// **Karta: čítací pohľad vidí len aktuálnu hodnotu, nie históriu.**
    /// Dva `budget_set` na ten istý `budget_id` + jeden `budget_delete`:
    /// po zložení ostáva jedna položka s **poslednou** sumou; delete ju
    /// vyradí. Naivny sken logu by vrátil 3–4 riadky — test hryzie práve
    /// toto.
    #[test]
    fn fold_vidi_poslednu_hodnotu_nie_historiu() {
        let rows = fold_budget_ops(vec![
            set("11111111-1111-4111-8111-111111111111", 2026, 1, "100.00"),
            set("11111111-1111-4111-8111-111111111111", 2026, 1, "250.00"),
            set("22222222-2222-4222-8222-222222222222", 2026, 2, "50.00"),
        ]);
        assert_eq!(rows.len(), 2, "dva sety na ten istý id = jeden fakt");
        assert_eq!(rows[0].amount, "250.00", "platí posledná hodnota");

        let rows = fold_budget_ops(vec![
            set("11111111-1111-4111-8111-111111111111", 2026, 1, "250.00"),
            op(
                "budget_delete",
                serde_json::json!({"budget_id": "11111111-1111-4111-8111-111111111111"}),
            ),
        ]);
        assert!(rows.is_empty(), "delete vyradí rozpočet z pohľadu");
        // delete na neznámy id je idempotentný tombstone, nie chyba
        let rows = fold_budget_ops(vec![op(
            "budget_delete",
            serde_json::json!({"budget_id": "99999999-9999-4999-8999-999999999999"}),
        )]);
        assert!(rows.is_empty());
    }

    /// Zoradenie je deterministické podľa `(year, month, category_id,
    /// budget_id)` — insert v ľubovoľnom poradí dá rovnakú odpoveď,
    /// inak by keyset cursor nemal stabilnú pozíciu.
    #[test]
    fn fold_zoradi_deterministicky() {
        let a = set("aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa", 2026, 3, "1.00");
        let b = set("bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb", 2025, 12, "2.00");
        let c = set("cccccccc-cccc-4ccc-8ccc-cccccccccccc", 2026, 1, "3.00");
        let mut v1 = fold_budget_ops(vec![a.clone(), b.clone(), c.clone()]);
        let v2 = fold_budget_ops(vec![c, b, a]);
        v1.sort_by(|x, y| view_key(x).cmp(&view_key(y)));
        assert_eq!(v2, v1, "poradie nesmie závisieť od poradia v logu");
        assert_eq!(
            v2.iter().map(|s| (s.year, s.month)).collect::<Vec<_>>(),
            vec![(2025, 12), (2026, 1), (2026, 3)]
        );
    }

    /// Operácia mimo rozpočtového typu (a nečitateľné telo) nesmie v
    /// pohľade vzniknúť ani ho rozhodiť.
    #[test]
    fn fold_preskoci_cudzoe_a_necitatelne() {
        let mut broken = ok_data();
        broken["amount"] = serde_json::json!(1250.0); // nie retazec -> None
        let rows = fold_budget_ops(vec![
            op("txn_create", serde_json::json!({"tx_id": "x"})),
            op("budget_set", broken),
            set("11111111-1111-4111-8111-111111111111", 2026, 1, "10.00"),
        ]);
        assert_eq!(rows.len(), 1, "cudzie typy a broken záznam von");
    }
}
