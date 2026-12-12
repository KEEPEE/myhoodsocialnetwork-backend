//! REST vrstva vydavkov (F20.2 rez 2, **WI 267**).
//!
//! Žiadna perzistencia tu nie je — každá mutácia ide cez
//! [`rest_accounts::submit`], teda append + `gate_op` + `apply_op` v **tej
//! istej SQLite transakcii**. REST nepozná iné pravidlá ako WS:
//! `expenses::validate_shape` a `expenses::gate` sú **tá istá funkcia**,
//! ktorú volá WS cesta (D-37). Telá dopytov **nedefinujú vlastné DTO** —
//! telo sa posiela na operáciu 1:1 a jediná stráž neznámych kľúčov je
//! `reject_unknown_keys` v `validate_shape` (WI 170).
//!
//! Abeceda statusov (D-126): rola 403 (`not_manager`, `expense_self_approval_forbidden`),
//! existencia referencie 404 (`expense_not_found`, `payee_not_found`,
//! `category_not_found`), konflikt so stavom knihy 409
//! (`expense_version_conflict`, `expense_duplicate_approver`,
//! `expense_status_terminal`, `expense_trashed`, `expense_exists`,
//! `expense_policy_invalid`), forma dopytu 400/422 (`expense_amount_positive`,
//! `expense_decision`, `unknown_field`). **Fail-closed pre nečlena:** čítanie
//! 404 `book_not_found`, zápis 403 `not_manager` — nikdy 400/422 pre
//! členstvo (karta).
//!
//! **Peniaze na drôt (D-68):** `amount_minor` ide ako **reťazec**, nie JSON
//! číslo — rovnaké pravidlo ako pri faktúrach. V operácii prichádza ako
//! **i64** (karta definuje minor units integer); na drôte ten istý údaj bez
//! rizika, že JSON číslo cestou zrazí na double.
//!
//! **`expected_version` je parameter obálky, nie `data`:** REST ho číta z
//! tela, vyberie ho *pred* odoslaním a posiela `submit` ako voľbu obálky —
//! `validate_shape` preto nesmie `expected_version` medzi kľúčmi `data`
//! (bol by to druhý kanál tej istej voľby, D-64).
//!
//! # WI 286 (F20.4): počty schvaľovania na drôte a fronta „čaká na mňa“
//!
//! **Aditívne:** položky výpisu aj detail nesú päť nových polí
//! (`approved_count`, `rejected_count`, `required_approvers`,
//! `approvals_remaining`, `caller_is_requester`). Existujúce polia sa
//! nemenia. Všetky počty idú **jedinou definíciou** —
//! `expenses::decision_counts` (tá istá SQL, ktorú číta brána aj aplikácia)
//! a politiku `expenses::policy_raw` + `expenses::required_approvers_for`
//! (tá istá čítačka prahu ako brána). Druhý sčítač by bol druhá pravda
//! (D-64); stráž `wi286_pocty_sedi_v_zozname_aj_v_detaili` meria, že
//! výpis a detail hovoria to isté číslo.
//!
//! **Fronta:** `?status=awaiting_me` je nová hodnota existujúceho
//! parametra `status` (nie nový parameter — stráž
//! `wi286_stary_status_filter_funguje_dalej` pinuje, že pôvodná množina
//! hodnôt a 400 `expense_status` pre neplatnú hodnotu zostávajú; chybová
//! správa menuje rozšírenú množinu). Výber je: derivovaný `pending`,
//! suma **nad** `expense_approval.required_over` (strictly greater, ten
//! istý prah ako `required_approvers_for`), volajúci **nie je** zadávateľ
//! (samoschválenie je zakázané, preto si vo svojej fronte vlastný výdavok
//! nesmie ukazovať) a volajúci **už nerozhodol** (append-only: kto
//! rozhodol, v fronte nemá čo hľadať).
//!
//! **Čítanie po WI 286 číta politiku:** výpis aj detail odpovedajú na
//! neplatnú hodnotu kľúča 409 `expense_policy_invalid` — rovnaký kód a
//! trieda ako pri zápise. Uzol nesmie na drôt vyslať `required_approvers`,
//! ktoré si musel domyslieť (D-64: tichý východzí pri **prítomnej, ale
//! neplatnej** hodnote nie je možný).

use super::rest_accounts::{reject, require_action, submit, truthy};
use super::{
    caller, db_err, expenses, lock, require_member, sql_err, to_hex, uuid_v4, ApiError,
    ModuleRouterState,
};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{json, Value};

/// Strop stránky. Rovnaká voľba ako faktúry: keyset, nikdy `OFFSET`.
const DEFAULT_LIMIT: u32 = 100;
const MAX_LIMIT: u32 = 500;

#[derive(Debug, Deserialize)]
pub struct ExpenseListQuery {
    /// `pending` | `approved` | `rejected` | `cancelled` | `awaiting_me`
    /// (**WI 286**: fronta „čaká na mňa“). Bez neho všetky — filter je
    /// voliteľný, nie povinný.
    #[serde(default)]
    pub status: Option<String>,
    /// Podreťazec v **účele** alebo v **referencii dokladu**. `q`, nie
    /// `search`: D-64 chce krátke a presné meno parametra.
    #[serde(default)]
    pub q: Option<String>,
    /// `1` vráti aj výdavky v koši (D-09: koš je stav, nie absencia).
    /// `Option<String>`, nie `Option<bool>`: axum by pre „1“ vrátil
    /// plain-text 400 (rovnaký dôvod ako pri faktúrach).
    #[serde(default)]
    pub include_trashed: Option<String>,
    /// Keyset péro: `(created_at, expense_id)` **zostupne** — najnovšie
    /// výdavky prvé. `created_at` je epoch sekunda (INTEGER, nie dátum),
    /// preto `String` a parsujeme sami: axum by pri zlej hodnote vrátil
    /// plain-text 400 bez menovitého kódu.
    #[serde(default)]
    pub after_created_at: Option<String>,
    #[serde(default)]
    pub after_id: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
}

/// Spoločný SELECT výdavku (detail aj výpis). `p.name` je príjemca — UI
/// potrebuje **meno**, nie len ID (rovnaký dôvod ako pri faktúrach).
const EXPENSE_SELECT: &str = "SELECT e.expense_id, e.requester_id, e.amount_minor, e.currency, \
        e.category_id, e.payee_id, e.purpose, e.receipt_ref, e.status, e.tx_id, e.trashed_on, \
        e.created_at, e.created_by, e.version, p.name \
 FROM fin_expense e \
 LEFT JOIN fin_payee p ON p.book_id = e.book_id AND p.payee_id = e.payee_id";

fn expense_row_json(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    Ok(json!({
        "expense_id": r.get::<_, String>(0)?,
        "requester_id": r.get::<_, String>(1)?,
        // D-68: peniaze ako reťazec (pozri hlavičku modulu).
        "amount_minor": r.get::<_, i64>(2)?.to_string(),
        "currency": r.get::<_, String>(3)?,
        // D-64: absencia nie je prázdny reťazec — FE rozlišuje „bez
        // kategórie“ od „kategória s prázdnym ID“.
        "category_id": r.get::<_, Option<String>>(4)?,
        "payee_id": r.get::<_, Option<String>>(5)?,
        "payee_name": r.get::<_, Option<String>>(14)?,
        "purpose": r.get::<_, String>(6)?,
        "receipt_ref": r.get::<_, Option<String>>(7)?,
        // **Cache odvodená z rozhodnutí** — karta: stĺpec je cache, zdroj
        // pravdy je `fin_expense_approval`. Detail preto prináša aj
        // `approvals`: klient vidí, *prečo* je status taký, aký je.
        "status": r.get::<_, String>(8)?,
        "tx_id": r.get::<_, Option<String>>(9)?,
        "trashed_on": r.get::<_, Option<String>>(10)?,
        "created_at": r.get::<_, i64>(11)?,
        "created_by": r.get::<_, String>(12)?,
        "version": r.get::<_, i64>(13)?,
    }))
}

/// Riadok čítania (detail aj výpis): zverejnené JSON **plus** typované
/// hodnoty, ktoré potrebuje WI 286. Čítať ich spätne z JSON by znamenalo
/// parsovať to, čo sme práve serializovali; typované čítanie z toho istého
/// riadku je tá istá pravda bez okruhu cez drôt.
struct ExpenseWire {
    json: Value,
    expense_id: String,
    requester_id: String,
    amount_minor: i64,
    stored_status: String,
}

/// **Jediné miesto, ktoré dáva schvaľovacie fakty na drôt** (WI 286).
/// Výpis aj detail volajú túto funkciu — dve miesta by boli druhá pravda
/// (D-64). Fakty:
/// - `approved_count` / `rejected_count` — z `expenses::decision_counts`,
///   tej istej SQL, ktorú číta brána (`gate`) aj aplikácia (`apply_approve`);
/// - `required_approvers` — z `expenses::required_approvers_for` nad
///   `expenses::policy_raw`, teda ten istý čítač prahu ako pri zápise
///   (nikdy sa tu prah neprevádza znova, D-35/D-64);
/// - `approvals_remaining` — koľko schválení ešte chýba. Nula mimo stavu
///   `pending`, pričom samotný `pending` určuje **tá istá derivácia** ako
///   pri bráne (`derive_status_from_counts`): zamietnutie aj zrušenie sú
///   koncové, v koncovom stave nič nečakáme. Pri `pending` platí
///   `approved < required`, teda odčítanie je vždy kladné — žiadny tichý
///   clamp (D-35);
/// - `caller_is_requester` — pravidlo samoschválenia (`approver_id ==
///   requester_id` → 403) platí aj pre zobrazenie: zadávateľ nie je svoj
///   vlastný schvaľovateľ.
///
/// `amount_minor` ostáva na drôte reťazec (D-68); počty sú malé nezáporné
/// i64 counts, nie peniaze — tie idú číselne (rovnako ako `version`).
fn attach_approval_facts(
    conn: &Connection,
    book_id: &str,
    w: &mut ExpenseWire,
    policy: expenses::Policy,
    caller_hex: &str,
) -> Result<(), ApiError> {
    let (approved, rejected) =
        expenses::decision_counts(conn, book_id, &w.expense_id).map_err(db_err)?;
    let required = expenses::required_approvers_for(w.amount_minor, policy);
    let derived =
        expenses::derive_status_from_counts(&w.stored_status, approved, rejected, required);
    let remaining = if derived == "pending" {
        required - approved
    } else {
        0
    };
    let obj = w.json.as_object_mut().ok_or_else(|| {
        ApiError::coded(
            StatusCode::INTERNAL_SERVER_ERROR,
            "polozka vyspisu nie je objekt — serializacia klame",
            "projection_missing",
        )
    })?;
    obj.insert("approved_count".to_string(), json!(approved));
    obj.insert("rejected_count".to_string(), json!(rejected));
    obj.insert("required_approvers".to_string(), json!(required));
    obj.insert("approvals_remaining".to_string(), json!(remaining));
    obj.insert(
        "caller_is_requester".to_string(),
        json!(caller_hex == w.requester_id),
    );
    Ok(())
}

/// Politika knihy pre REST čítanie: **tá istá čítačka** ako pri zápise
/// (`expenses::policy_raw`). Neplatná hodnota je 409 `expense_policy_invalid`
/// — rovnaký kód a trieda ako pri bráne; výpis ani detail nesmie vyslať
/// `required_approvers`, ktoré si uzol domyslel (D-64).
fn policy_for_read(conn: &Connection, book_id: &str) -> Result<expenses::Policy, ApiError> {
    expenses::policy_raw(conn, book_id).map_err(|e| reject(&sql_err(e)))
}

/// Rozhodnutia **jedného** výdavku (detail, odpoveď po zápise). Poradie podľa
/// `(expense_id, approver_id)` — deterministické, rovnaké ako feed súčtu.
fn approvals_of(conn: &Connection, book_id: &str, expense_id: &str) -> Result<Vec<Value>, ApiError> {
    let mut stmt = conn
        .prepare(
            "SELECT approver_id, decision, reason, decided_at \
             FROM fin_expense_approval WHERE book_id = ?1 AND expense_id = ?2 \
             ORDER BY approver_id",
        )
        .map_err(db_err)?;
    let rows = stmt
        .query_map(rusqlite::params![book_id, expense_id], |r| {
            Ok(json!({
                "approver_id": r.get::<_, String>(0)?,
                "decision": r.get::<_, String>(1)?,
                "reason": r.get::<_, String>(2)?,
                "decided_at": r.get::<_, i64>(3)?,
            }))
        })
        .map_err(db_err)?;
    rows.collect::<Result<_, _>>().map_err(db_err)
}

/// `GET /m/finance/books/{b}/expenses`
///
/// Kľúčové stránkovanie je row-value `(created_at, expense_id) < (?, ?)`
/// **DESC** (rovnaký vzor ako faktúry, žiadne `OFFSET`).
pub async fn list_expenses(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Query(q): Query<ExpenseListQuery>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    // **Čítanie smie každý člen knihy** — nečlen 404 `book_not_found`
    // (fail-closed, karta: nikdy ≥400/422 pre členstvo).
    super::require_member(&store, &book_id, &who.account)?;
    let status = match q.status.as_deref() {
        None | Some("") => String::new(),
        Some(s) if matches!(s, "pending" | "approved" | "rejected" | "cancelled") => s.to_string(),
        // **WI 286:** nová hodnota existujúceho parametra, nie nový
        // parameter. Pôvodná množina aj 400 `expense_status` pre neplatnú
        // hodnotu ostávajú (stráž `wi286_stary_status_filter_funguje_dalej`);
        // chybová správa menuje rozšírenú množinu.
        Some(s @ "awaiting_me") => s.to_string(),
        Some(s) => {
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                format!(
                    "status je len 'pending'/'approved'/'rejected'/'cancelled'/'awaiting_me' (dostali ste '{s}')"
                ),
                "expense_status",
            ))
        }
    };
    let awaiting_me = i64::from(status == "awaiting_me");
    // Pre `awaiting_me` sa klasický statusový filter nezapína — klauzula
    // fronty si `e.status = 'pending'` viaza sama (a viaže ho na tou istou
    // cache, po ktorej filtruje aj `?status=pending`).
    let status_sql = if awaiting_me == 1 {
        String::new()
    } else {
        status
    };
    let needle = q.q.unwrap_or_default().trim().to_string();
    let show_trashed = truthy(&q.include_trashed);
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT) as i64;
    let after_created_at = q.after_created_at.unwrap_or_default();
    let after_id = q.after_id.unwrap_or_default();
    if after_created_at.is_empty() != after_id.is_empty() {
        // Cursor je **dvojica**: jedna hranica by vrátila časť množiny
        // dvakrát (duplikát medzi stranami), čo keyset nesmie nikdy urobiť.
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "cursor je dvojica (after_created_at, after_id) — chýba druhá časť",
            "keyset_incomplete",
        ));
    }
    let after_ts = if after_created_at.is_empty() {
        0i64
    } else {
        after_created_at.parse::<i64>().map_err(|_| {
            ApiError::coded(
                StatusCode::BAD_REQUEST,
                "after_created_at musi byt epoch sekunda (integer)",
                "keyset_incomplete",
            )
        })?
    };
    let has_cursor = i64::from(!after_created_at.is_empty());
    // **WI 286:** politika sa číta aj pri čítaní — počty idú na drôt a
    // uzol nesmie vyslať `required_approvers`, ktoré si domyslel (D-64).
    // Neplatná hodnota → 409 `expense_policy_invalid`, ten istý kód ako
    // pri zápise.
    let policy = policy_for_read(store.read_conn(), &book_id)?;
    // `+1` riadok navyše: `has_more` bez `COUNT(*)` nad celou množinou.
    let sql = format!(
        "{EXPENSE_SELECT} \
       WHERE e.book_id = ?1 \
         AND (?2 = '' OR e.status = ?2) \
         AND (?3 = 1 OR e.trashed_on IS NULL) \
         AND (?4 = '' OR instr(lower(e.purpose), lower(?4)) > 0 \
                        OR instr(lower(IFNULL(e.receipt_ref, '')), lower(?4)) > 0) \
         AND (?5 = 0 OR (e.created_at, e.expense_id) < (?6, ?7)) \
         AND (?9 = 0 OR ( \
               e.status = 'pending' \
               AND e.amount_minor > ?10 \
               AND e.requester_id <> ?11 \
               AND NOT EXISTS (SELECT 1 FROM fin_expense_approval a \
                                WHERE a.book_id = e.book_id \
                                  AND a.expense_id = e.expense_id \
                                  AND a.approver_id = ?11))) \
       ORDER BY e.created_at DESC, e.expense_id DESC \
       LIMIT ?8"
    );
    let mut stmt = store.read_conn().prepare(&sql).map_err(db_err)?;
    let rows = stmt
        .query_map(
            rusqlite::params![
                book_id,
                status_sql,
                i64::from(show_trashed),
                needle,
                has_cursor,
                after_ts,
                after_id,
                limit + 1,
                awaiting_me,
                // Prah aj identita fronty: `required_over` z tej istej
                // `policy_raw` ako brána; `strictly greater` je ten istý
                // vzťah ako v `required_approvers_for` (sumy presne na
                // prahu nepotrebujú nadštandardný počet schvaľovateľov).
                policy.required_over,
                to_hex(&who.account)
            ],
            |r| {
                Ok(ExpenseWire {
                    json: expense_row_json(r)?,
                    expense_id: r.get::<_, String>(0)?,
                    requester_id: r.get::<_, String>(1)?,
                    amount_minor: r.get::<_, i64>(2)?,
                    stored_status: r.get::<_, String>(8)?,
                })
            },
        )
        .map_err(db_err)?;
    let mut items: Vec<ExpenseWire> = rows.collect::<Result<_, _>>().map_err(db_err)?;
    drop(stmt);
    let has_more = (items.len() as i64) > limit;
    if has_more {
        items.truncate(limit as usize);
    }
    // **Počty na drôte (WI 286):** každá položka dostane fakty tou istou
    // funkciou ako detail — `expenses::decision_counts` (PK prefix
    // `(book_id, expense_id)`, takže N malých indexových čítaní na stranu
    // ≤ 500, žiadny COUNT nad celou tabuľkou). FE tak nepotrebuje N+1
    // HTTP requestov; to bol predmet karty.
    let caller_hex = to_hex(&who.account);
    let mut out: Vec<Value> = Vec::with_capacity(items.len());
    for mut w in items {
        attach_approval_facts(store.read_conn(), &book_id, &mut w, policy, &caller_hex)?;
        out.push(w.json);
    }
    Ok(Json(json!({
        "expenses": out,
        "count": out.len(),
        "limit": limit,
        "has_more": has_more,
    })))
}

/// `GET /m/finance/books/{b}/expenses/{id}` — výdavok s rozhodnutiami.
pub async fn get_expense(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, expense_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    super::require_member(&store, &book_id, &who.account)?;
    let v = read_expense(store.read_conn(), &book_id, &expense_id, &to_hex(&who.account))?.ok_or_else(|| {
        // 404 menovitým kódom — rovnaký kód ako brána (D-126: existencia
        // referencie je 404, nie 400).
        ApiError::coded(StatusCode::NOT_FOUND, "výdavok neexistuje", "expense_not_found")
    })?;
    Ok(Json(v))
}

/// `POST /m/finance/books/{b}/expenses`
///
/// Telo = `data` operácie **1:1** (pozri hlavičku modulu). `expense_id`
/// generuje uzol, ak ho klient neposlal, a `requester_id` doplní na
/// volajúceho: D-35 vyžaduje, aby ID niesla operácia — inak by replay
/// vytvoril iné ID. Klient, kto *posiela* `requester_id`, dosadzuje ho
/// bránou (`expense_requester` tvar, `expense_self_approval_forbidden` až pri
/// schvaľovaní — zadávateľ môže byť iný člen, to je celý zmysel procesu).
pub async fn create_expense(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "expense_create")?;
    drop(store);
    let mut data = match body {
        Value::Object(m) => m,
        _ => return Err(non_object_body()),
    };
    let id = match data.get("expense_id").and_then(Value::as_str) {
        Some(given) => given.to_string(),
        None => {
            let id = uuid_v4();
            data.insert("expense_id".into(), json!(&id));
            id
        }
    };
    if !data.contains_key("requester_id") {
        data.insert("requester_id".into(), json!(to_hex(&who.account)));
    }
    let mut ack = submit(
        &st,
        &book_id,
        &who,
        "expense_create",
        Value::Object(data),
        None,
    )?;
    ack["expense_id"] = json!(id);
    // Vrátený výdavok je **projekcia**, nie echo tela: klient vidí, čo sa
    // uložilo (trimnutá účasť, odvodený `status`), a nie to, čo poslal.
    ack["expense"] = json!(read_expense_projection(&st, &book_id, &id, &to_hex(&who.account))?);
    Ok((StatusCode::CREATED, Json(ack)))
}

/// `PUT /m/finance/books/{b}/expenses/{id}`
///
/// **Parciálne:** kľúč, ktorý v tele nie je, sa nemení. `null` vymažiteľné
/// stĺpce (`receipt_ref`, `category_id`, `payee_id`) vymaže, `trashed_on`
/// s dátumom vyhodí do koša a `null` obnoví (F18c/D-09). `status` len
/// `'cancelled'` — `approved`/`rejected` sa **odvádzajú z rozhodnutí**,
/// vynútiť ich cez update by znamenalo klamať o zdroji pravdy (karta).
/// `expected_version` sa **berie z tela** a posiela sa ako voľba obálky
/// (hlavička modulu); chýba → brána hlási `expense_version_conflict` (409).
pub async fn update_expense(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, expense_id)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "expense_update")?;
    drop(store);
    let mut data = match body {
        Value::Object(m) => m,
        _ => return Err(non_object_body()),
    };
    // ID v ceste je autorita. Telu, ktoré pošle iné, nedôverujeme ticho
    // ani na jednej strane (D-64): 400 pomenuje rozpor.
    if let Some(given) = data.get("expense_id") {
        if given.as_str() != Some(expense_id.as_str()) {
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                "expense_id v tele sa nelisi s ID v ceste",
                "id_mismatch",
            ));
        }
    }
    data.insert("expense_id".into(), json!(expense_id.clone()));
    // `expected_version` je parameter **obálky**, nie `data` — vyberieme ho
    // pred odoslaním, aby `reject_unknown_keys` v `validate_shape` nemohol
    // vidieť ten istý údaj dvakrát z dvoch kanálov (D-64).
    let expected_version = match data.remove("expected_version") {
        None | Some(Value::Null) => None,
        Some(v @ Value::Number(_)) => v.as_i64(),
        Some(_) => {
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                "expected_version musi byt cele cislo",
                "expected_version",
            ))
        }
    };
    let mut ack = submit(
        &st,
        &book_id,
        &who,
        "expense_update",
        Value::Object(data),
        expected_version,
    )?;
    ack["expense"] = json!(read_expense_projection(&st, &book_id, &expense_id, &to_hex(&who.account))?);
    Ok(Json(ack))
}

/// `POST /m/finance/books/{b}/expenses/{id}/approve`
///
/// Telo: `decision` (`approved`/`rejected`), `reason` (povinný pri
/// zamietnutí), `account_id` (povinný, ak rozhodnutie **dovŕša** schválenie
/// — vtedy vzniká `fin_transaction`, inak by doklad bol bez pohybu).
/// **Schvaľovateľ nie je v tele:** ním je podpisovateľ operácie (`by`),
/// iný údaj by bol druhý kanál identity (D-64) a priamočiara cesta k
/// falšovaniu rozhodnutia.
pub async fn approve_expense(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, expense_id)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "expense_approve")?;
    drop(store);
    let mut data = match body {
        Value::Object(m) => m,
        _ => return Err(non_object_body()),
    };
    if let Some(given) = data.get("expense_id") {
        if given.as_str() != Some(expense_id.as_str()) {
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                "expense_id v tele sa nelisi s ID v ceste",
                "id_mismatch",
            ));
        }
    }
    data.insert("expense_id".into(), json!(expense_id.clone()));
    let mut ack = submit(
        &st,
        &book_id,
        &who,
        "expense_approve",
        Value::Object(data),
        None,
    )?;
    ack["expense"] = json!(read_expense_projection(&st, &book_id, &expense_id, &to_hex(&who.account))?);
    Ok(Json(ack))
}

fn non_object_body() -> ApiError {
    ApiError::coded(
        StatusCode::UNPROCESSABLE_ENTITY,
        "telo dopytu musi byt JSON objekt",
        "rejected",
    )
}

/// Výdavok + rozhodnutia z projekcie. `None` = v projekcii nie je.
/// `caller_hex` je volajúci (hex účtu): WI 286 počty zahŕňajú
/// `caller_is_requester`, a ten má zmysel len vzťahovo k tomu, kto práve
/// číta. Detail nesie **rovnaké** počty ako výpis (tá istá funkcia,
/// stráž `wi286_pocty_sedi_v_zozname_aj_v_detaili`) a navyše pole
/// `approvals` — pole `approvals` sa nemení, aditívne k nemu pribudli
/// počty.
fn read_expense(
    conn: &Connection,
    book_id: &str,
    expense_id: &str,
    caller_hex: &str,
) -> Result<Option<Value>, ApiError> {
    let sql = format!("{EXPENSE_SELECT} WHERE e.book_id = ?1 AND e.expense_id = ?2");
    let mut stmt = conn.prepare(&sql).map_err(db_err)?;
    let found = stmt
        .query_map(rusqlite::params![book_id, expense_id], |r| {
            Ok(ExpenseWire {
                json: expense_row_json(r)?,
                expense_id: r.get::<_, String>(0)?,
                requester_id: r.get::<_, String>(1)?,
                amount_minor: r.get::<_, i64>(2)?,
                stored_status: r.get::<_, String>(8)?,
            })
        })
        .map_err(db_err)?
        .next()
        .transpose()
        .map_err(db_err)?;
    drop(stmt);
    let Some(mut w) = found else { return Ok(None) };
    let policy = policy_for_read(conn, book_id)?;
    attach_approval_facts(conn, book_id, &mut w, policy, caller_hex)?;
    w.json["approvals"] = Value::Array(approvals_of(conn, book_id, &w.expense_id)?);
    Ok(Some(w.json))
}

/// Čítanie **projekcie** po zápise. `submit` už aplikoval `apply_op` v tej
/// istej transakcii, takže riadok tu je — ak nie, write-cesta klame a je to
/// 500, nie 404 (404 by tvrdilo, že výdavok neexistuje, hoci operácia
/// prešla).
fn read_expense_projection(
    st: &ModuleRouterState,
    book_id: &str,
    expense_id: &str,
    caller_hex: &str,
) -> Result<Value, ApiError> {
    let store = lock(&st.store);
    read_expense(store.read_conn(), book_id, expense_id, caller_hex)?.ok_or_else(|| {
        ApiError::coded(
            StatusCode::INTERNAL_SERVER_ERROR,
            "operacia prebehla, ale vydavok v projekcii nie je — write-cesta nesmie ticho klamat",
            "projection_missing",
        )
    })
}

// --- WI 532 (D-100, rozhodnutie #6414 — návrh A): bločky k výdavku ----------

/// Telo `POST /m/finance/books/{b}/expenses/{id}/attachments`.
/// `attachment_id` si klient nevynúti — generuje uzol (rovnaká konvencia
/// ako `rest_attachments::add_attachment`); `size` tu nie je: dopĺňa sa
/// z media riadka a brána ho porovná, takže klient nemôže klamať o tom,
/// koľko zaberie v zdieľanej kvóte knihy.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewExpenseAttachment {
    /// `media.id` z predchádzajúceho `POST /media` (hex 64 znakov).
    pub media_id: String,
    /// zobrazované meno súboru (1..=255 znakov)
    pub name: String,
    /// voliteľný `type/subtype`; absent → `application/octet-stream`
    #[serde(default)]
    pub mime: Option<String>,
    /// optimistic locking (pole OPERÁCIE, nie `data` — pozri `submit`)
    #[serde(default)]
    pub expected_version: Option<i64>,
}

/// Dotaz na zoznam príloh výdavku (`GET .../expenses/{id}/attachments`).
/// Bez keyset cursora — fronta bločekov jedného výdavku je krátka, stačí
/// `limit` + `include_trashed` (rovnaký zmysel ako
/// `rest_attachments::AttachmentListQuery`).
#[derive(Debug, Deserialize)]
pub struct ExpenseAttachmentListQuery {
    /// Maximum riadkov (default 200, clamp 1..1000) — vzor `list_body`.
    #[serde(default)]
    pub limit: Option<u32>,
    /// `1` vráti aj prílohy v koši (D-09: koš je stav, nie absencia).
    /// `Option<String>`, nie `Option<bool>`: axum by pre „1“ vrátil
    /// plain-text 400 (rovnaký dôvod ako `ExpenseListQuery`).
    #[serde(default)]
    pub include_trashed: Option<String>,
}

/// `GET /m/finance/books/{b}/expenses/{id}/attachments` — WI 551, čítacia
/// cesta pre FE 533 (AC2: zobrazenie bločekov v schvaľovacej fronte).
///
/// Read-only zrkadlí `rest_attachments::list_body`, ale nad
/// `fin_expense_attachment` (V27, WI 532) filtrovanom na výdavok. Práva:
/// **čítanie smie každý člen knihy** (`require_member`, fail-closed 404
/// `book_not_found`) — rovnaká konvencia ako `list_expenses`. Neexistujúci
/// výdavok dá 404 `expense_not_found` (ten istý kód ako brána `gate_add`,
/// D-64). Žiadna operácia, žiadny zápis — čistý SELECT.
pub async fn list_expense_attachments(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, expense_id)): Path<(String, String)>,
    Query(q): Query<ExpenseAttachmentListQuery>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_member(&store, &book_id, &who.account)?;
    // výdavok musí existovať — inak 404 `expense_not_found` (rovnaký kód
    // ako `gate_add`); `.ok()` vzor ako `size` check v `add_expense_attachment`.
    let exp_exists: Option<i64> = store
        .read_conn()
        .query_row(
            "SELECT 1 FROM fin_expense WHERE book_id = ?1 AND expense_id = ?2",
            rusqlite::params![book_id.as_str(), expense_id.as_str()],
            |r| r.get(0),
        )
        .ok();
    if exp_exists.is_none() {
        return Err(ApiError::coded(
            StatusCode::NOT_FOUND,
            format!("expense_not_found: vydavok {expense_id} v knihe neexistuje"),
            "expense_not_found",
        ));
    }
    let limit = q.limit.unwrap_or(200).clamp(1, 1000) as i64;
    let live_only = !truthy(&q.include_trashed);
    let mut stmt = store
        .read_conn()
        .prepare(
            "SELECT attachment_id, expense_id, media_id, name, mime, size, created_at, created_by, version, trashed_on \
             FROM fin_expense_attachment \
             WHERE book_id = ?1 AND expense_id = ?2 AND (?3 = 0 OR trashed_on IS NULL) \
             ORDER BY created_at DESC, attachment_id DESC LIMIT ?4",
        )
        .map_err(db_err)?;
    let rows = stmt
        .query_map(
            rusqlite::params![
                book_id.as_str(),
                expense_id.as_str(),
                live_only as i64,
                limit
            ],
            |r| {
                Ok(json!({
                    "attachment_id": r.get::<_, String>(0)?,
                    "expense_id": r.get::<_, String>(1)?,
                    "media_id": r.get::<_, String>(2)?,
                    "url": format!("/media/{}", r.get::<_, String>(2)?),
                    "name": r.get::<_, String>(3)?,
                    "mime": r.get::<_, String>(4)?,
                    "size": r.get::<_, i64>(5)?,
                    "created_at": r.get::<_, i64>(6)?,
                    "created_by": r.get::<_, String>(7)?,
                    "version": r.get::<_, i64>(8)?,
                    "trashed_on": r.get::<_, Option<i64>>(9)?,
                }))
            },
        )
        .map_err(db_err)?;
    let items: Vec<Value> = rows.collect::<Result<_, _>>().map_err(db_err)?;
    Ok(Json(json!({"items": items, "count": items.len()})))
}

/// `POST /m/finance/books/{b}/expenses/{id}/attachments` — WI 532.
///
/// Viazanie blobu na výdavok: `fin.op expense_attachment_add` + projekcia
/// (`fin_expense_attachment` + povýšenie media riadka na triedu 3) v tej
/// istej transakcii. Práva (add = requester výdavku alebo manažér knihy;
/// do uzavretia výdavku) stráži **rovnaká** brána ako WS (`gate_op` →
/// `expense_attachments::gate`, D-37); tu je len fail-closed 404 pre
/// nečlena a doplnenie `size` z media riadka.
pub async fn add_expense_attachment(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, expense_id)): Path<(String, String)>,
    Json(req): Json<NewExpenseAttachment>,
) -> Result<impl IntoResponse, ApiError> {
    if !super::attachments::is_media_id(&req.media_id) {
        return Err(ApiError::bad_request("media_id musi byt hex 64 znakov (media.id)"));
    }
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    // fail-closed pre nečlena: 404 `book_not_found` — rovnaká konvencia
    // ako ostatné finance REST; rola/requester až brána operácie.
    require_member(&store, &book_id, &who.account)?;
    // veľkosť berieme z media riadka, nie od klienta (rovnaký dôvod ako
    // `rest_attachments::add_attachment`): kvóta per kniha sa počíta zo
    // `size` projekcie a tá sa musí rovnať skutočným bajtom na disku.
    let size: Option<i64> = store
        .read_conn()
        .query_row(
            "SELECT size FROM media WHERE id = ?1",
            rusqlite::params![req.media_id.as_str()],
            |r| r.get(0),
        )
        .ok();
    let Some(size) = size else {
        return Err(ApiError::coded(
            StatusCode::NOT_FOUND,
            format!(
                "media_not_found: media {} neexistuje (nahraj cez POST /media)",
                req.media_id
            ),
            "media_not_found",
        ));
    };
    // **lock uvoľni pred `submit`:** tá znova zamkne store (Mutex nie je
    // reentrantný — vzor `rest_attachments.rs`).
    drop(store);
    let mut data = json!({
        "attachment_id": uuid_v4(),
        "expense_id": expense_id,
        "media_id": req.media_id,
        "name": req.name,
        "size": size,
    });
    if let Some(m) = req.mime.as_deref() {
        data["mime"] = json!(m);
    }
    let ack = submit(
        &st,
        &book_id,
        &who,
        "expense_attachment_add",
        data,
        req.expected_version,
    )?;
    Ok((StatusCode::CREATED, Json(ack)))
}

/// `DELETE /m/finance/books/{b}/expenses/{id}/attachments/{a}` — WI 532.
///
/// Remove je **trash** (D-36): riadok aj blob ostávajú, `trashed_on` nesie
/// čas z operácie. Práva stráži brána — **po schválení výdavku len
/// manažér knihy** (D-100), pred schválením requester alebo manažér;
/// nečlen 404 `book_not_found` (fail-closed cez `require_member`).
pub async fn remove_expense_attachment(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, expense_id, attachment_id)): Path<(String, String, String)>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_member(&store, &book_id, &who.account)?;
    // **lock uvoľni pred `submit`** (Mutex nie je reentrantný).
    drop(store);
    let data = json!({
        "attachment_id": attachment_id,
        "expense_id": expense_id,
    });
    let ack = submit(
        &st,
        &book_id,
        &who,
        "expense_attachment_remove",
        data,
        None,
    )?;
    Ok(Json(ack))
}
