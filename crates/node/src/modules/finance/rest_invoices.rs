//! REST vrstva faktúr (F20.1 rez 1, **WI 262**).
//!
//! Žiadna perzistencia tu nie je — každá mutácia ide cez
//! [`rest_accounts::submit`], teda append + `gate_op` + `apply_op` v **tej
//! istej SQLite transakcii**. REST nepozná iné pravidlá ako WS:
//! `invoices::validate_shape` a `invoices::gate` sú **tá istá funkcia**,
//! ktorú volá WS cesta (D-37). Dve sady pravidiel by sa rozšli a test by to
//! nemusel chytiť — preto telá dopytov **nedefinujú vlastné DTO** s vlastným
//! zoznamom poľov: telo sa posiela na operáciu 1:1 a jediná stráž neznámych
//! kľúčov je `reject_unknown_keys` v `validate_shape` (WI 170). Vlastné DTO
//! by znamenalo druhú kópiu kontraktu, ktorá sa raz rozíde.
//!
//! Abeceda statusov (D-126): rola 403, existencia referencie 404
//! (`invoice_not_found`, `counterparty_not_found`), konflikt so stavom
//! knihy 409 (`invoice_number_exists`, `invoice_trashed`), forma dopytu
//! 400/422 (`invoice_kind`, `invoice_item_seq`, `unknown_field`).
//!
//! **Peniaze na drôt (D-68):** `amount_minor`, `tax_minor` a
//! `unit_price_minor` idú ako **reťazec**, nie JSON číslo — rovnaké
//! pravidlo ako `initial_balance_minor` pri účtoch
//! (`rest_accounts.rs::account_json`) a `SUM()` v reportoch. V operácii
//! prichádzajú ako **i64** (karta F20.1 definuje `amount_minor` ako integer
//! v minor units); na drôte je to ten istý údaj v tej istej mierke, len bez
//! rizika, že JSON číslo cestou zrazí na double. `seq` a `qty_x1000` peniaze
//! nie sú — tie idú ako číslo.

use super::payment_pairing::{sum_paid_minor, PairedLeg};
use super::rest_accounts::{require_action, submit, truthy};
use super::{caller, db_err, lock, uuid_v4, ApiError, ModuleRouterState};
use crate::modules::finance_csv::DateFormat;
use crate::modules::finance_csv_export::format_date;
use crate::modules::finance_invoice_pdf;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use rusqlite::{Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::HashMap;

/// Strop stránky. Rovnaká voľba ako zoznam transakcií (`list_transactions`):
/// faktúr je v knihe menej než transakcií, ale stránkovanie musí byť
/// pripravené aj na desiatky tisíc — keyset, nikdy `OFFSET`.
const DEFAULT_LIMIT: u32 = 100;
const MAX_LIMIT: u32 = 500;

#[derive(Debug, Deserialize)]
pub struct InvoiceListQuery {
    /// `issued` | `received`. Bez neho obe druhy — karta robí filter
    /// voliteľným, nie povinným.
    #[serde(default)]
    pub kind: Option<String>,
    /// Podreťazec v **čísle** dokladu alebo v **názve** odberateľa.
    /// `q`, nie `search`: D-64 chce krátke a presné meno parametra.
    #[serde(default)]
    pub q: Option<String>,
    /// `1` vráti aj faktúry v koši (D-09: koš je stav, nie absencia —
    /// štandardný výpis ich skrýva, aby nik neukazoval vyhodené doklady).
    /// `Option<String>`, nie `Option<bool>`: axum by pre „1“ vrátil
    /// plain-text 400 a klient by nevedel, čo pokazil (rovnaký dôvod ako
    /// pri účtoch).
    #[serde(default)]
    pub include_trashed: Option<String>,
    /// Keyset péro: `(date, invoice_id)` **zostupne** — najnovšie doklady
    /// prvé, lebo faktúry sa prehľadávajú od najnovšieho.
    #[serde(default)]
    pub after_date: Option<String>,
    #[serde(default)]
    pub after_id: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
}

/// Spoločný SELECT faktúry (detail aj výpis). `p.name` je príjemca — UI
/// potrebuje **meno**, nie len ID (rovnaký dôvod ako `payees::payee_name`).
///
/// **WI 372 (časť a):** nové stĺpce (`delivery_date` a osem snímkových) sú
/// **za** existujúcimi, aby existujúce indexy 0..11 ostali nedotknuté —
/// volajúci čítajú po indexoch (`get(1)`, `get(11)`, …) a presun by bol tichá
/// zmena formátu. Odpoveď ich vracia (detail aj výpis), lebo snímka je
/// súčasť dokladu: klient, ktorý si faktúru prehliada, musí vidieť to, čo na
/// nej bolo v čase vystavenia (#5772).
const INVOICE_SELECT: &str = "SELECT i.invoice_id, i.kind, i.number, i.date, i.due_date, \
        i.counterparty_id, i.amount_minor, i.currency, i.tax_minor, i.note, i.trashed_on, \
        p.name, \
        i.delivery_date, \
        i.book_ico, i.book_dic, i.book_ic_dph, i.book_iban, \
        i.counterparty_ico, i.counterparty_dic, i.counterparty_ic_dph, i.counterparty_iban \
 FROM fin_invoice i \
 LEFT JOIN fin_payee p ON p.book_id = i.book_id AND p.payee_id = i.counterparty_id";

fn invoice_row_json(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let tax: Option<i64> = r.get(8)?;
    Ok(json!({
        "invoice_id": r.get::<_, String>(0)?,
        "kind": r.get::<_, String>(1)?,
        "number": r.get::<_, String>(2)?,
        "date": r.get::<_, String>(3)?,
        "due_date": r.get::<_, Option<String>>(4)?,
        // D-64: absencia nie je prázdny reťazec — FE rozlišuje „bez
        // odberateľa“ od „odberateľ s prázdnym menom“.
        "counterparty_id": r.get::<_, Option<String>>(5)?,
        "counterparty_name": r.get::<_, Option<String>>(11)?,
        // D-68: peniaze ako reťazec (pozri hlavičku modulu).
        "amount_minor": r.get::<_, i64>(6)?.to_string(),
        "currency": r.get::<_, String>(7)?,
        "tax_minor": tax.map(|v| v.to_string()),
        "note": r.get::<_, String>(9)?,
        "trashed_on": r.get::<_, Option<String>>(10)?,
        // **WI 372 (časť a):** dátum dodania a **snímka daňových údajov oboch
        // strán z časa vystavenia**. `null` = údaj nebol nastavený (prázdny sa
        // netlačí, #5771) — nie prázdny reťazec (D-64).
        "delivery_date": r.get::<_, Option<String>>(12)?,
        "book_ico": r.get::<_, Option<String>>(13)?,
        "book_dic": r.get::<_, Option<String>>(14)?,
        "book_ic_dph": r.get::<_, Option<String>>(15)?,
        "book_iban": r.get::<_, Option<String>>(16)?,
        "counterparty_ico": r.get::<_, Option<String>>(17)?,
        "counterparty_dic": r.get::<_, Option<String>>(18)?,
        "counterparty_ic_dph": r.get::<_, Option<String>>(19)?,
        "counterparty_iban": r.get::<_, Option<String>>(20)?,
    }))
}

/// Položka faktúry. **`seq` je poradie na doklade**, nie poradie vkladania;
/// unikátny index `fin_invoice_item_seq` stráži, že sa neopakuje, a
/// zoradenie podľa neho je to, čo človek vidí na faktúre.
fn item_json(r: &rusqlite::Row<'_>, base: usize) -> rusqlite::Result<Value> {
    Ok(json!({
        "item_id": r.get::<_, String>(base)?,
        "seq": r.get::<_, i64>(base + 1)?,
        "description": r.get::<_, String>(base + 2)?,
        "qty_x1000": r.get::<_, i64>(base + 3)?,
        "unit_price_minor": r.get::<_, i64>(base + 4)?.to_string(),
        "category_id": r.get::<_, Option<String>>(base + 5)?,
    }))
}

/// Položky **jednej** faktúry (detail, odpoveď po zápise).
fn items_of(conn: &Connection, book_id: &str, invoice_id: &str) -> Result<Vec<Value>, ApiError> {
    let mut stmt = conn
        .prepare(
            "SELECT item_id, seq, description, qty_x1000, unit_price_minor, category_id \
             FROM fin_invoice_item WHERE book_id = ?1 AND invoice_id = ?2 ORDER BY seq",
        )
        .map_err(db_err)?;
    let rows = stmt
        .query_map(rusqlite::params![book_id, invoice_id], |r| item_json(r, 0))
        .map_err(db_err)?;
    rows.collect::<Result<_, _>>().map_err(db_err)
}

/// Položky **celej stránky** jedným dotazom, nie N dotazmi za sebou.
/// Dôvod nie je len rýchlosť: N+1 v slučke nad stránkou je presne ten
/// vzor, ktorý modul meria a zakazuje (keyset namiesto OFFSET). Vracia
/// mapu `invoice_id → položky` zoradené vnútri mapy podľa `seq`.
fn items_by_invoice(
    conn: &Connection,
    book_id: &str,
    ids: &[String],
) -> Result<HashMap<String, Vec<Value>>, ApiError> {
    let mut map: HashMap<String, Vec<Value>> = HashMap::new();
    if ids.is_empty() {
        return Ok(map);
    }
    let ph = ids.iter().map(|_| "?").collect::<Vec<_>>().join(", ");
    let sql = format!(
        "SELECT invoice_id, item_id, seq, description, qty_x1000, unit_price_minor, category_id \
         FROM fin_invoice_item WHERE book_id = ?1 AND invoice_id IN ({ph}) \
         ORDER BY invoice_id, seq"
    );
    let mut stmt = conn.prepare(&sql).map_err(db_err)?;
    let mut args: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(ids.len() + 1);
    args.push(&book_id);
    for id in ids {
        args.push(id);
    }
    let rows = stmt
        .query_map(args.as_slice(), |r| {
            let invoice_id: String = r.get(0)?;
            item_json(r, 1).map(|v| (invoice_id, v))
        })
        .map_err(db_err)?;
    for (invoice_id, v) in rows.collect::<Result<Vec<_>, _>>().map_err(db_err)? {
        map.entry(invoice_id).or_default().push(v);
    }
    Ok(map)
}

/// `GET /m/finance/books/{b}/invoices`
///
/// Kľúčové stránkovanie je row-value `(date, invoice_id) < (?, ?)` **DESC**
/// (rovnaký vzor ako `list_transactions`, žiadne `OFFSET`). Odpoveď má
/// `invoices`, nie `items`: každá faktúra má **vlastné** `items` a
/// `resp["items"][i]["items"]` by boli dve rôzne veci pod jedným menom
/// (D-64: meno pojmu opisuje jeho obsah).
pub async fn list_invoices(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Query(q): Query<InvoiceListQuery>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    // **Čítanie smie aj Čitateľ** — karta F20.1: faktúry sa v knihe
    // pozerajú bez práva zapisovať. Rovnaké dvere ako `list_payees`.
    super::require_member(&store, &book_id, &who.account)?;
    let kind = match q.kind.as_deref() {
        None | Some("") => String::new(),
        Some(k) if matches!(k, "issued" | "received") => k.to_string(),
        Some(k) => {
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                format!("kind je len 'issued' alebo 'received' (dostali ste '{k}')"),
                "invoice_kind",
            ))
        }
    };
    let needle = q.q.unwrap_or_default().trim().to_string();
    let show_trashed = truthy(&q.include_trashed);
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT) as i64;
    let after_date = q.after_date.unwrap_or_default();
    let after_id = q.after_id.unwrap_or_default();
    if after_date.is_empty() != after_id.is_empty() {
        // Cursor je **dvojica**: jedna hranica by vrátila časť množiny
        // dvakrát (duplikát medzi stranami), čo keyset nesmie nikdy urobiť.
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "cursor je dvojica (after_date, after_id) — chýba druhá časť",
            "keyset_incomplete",
        ));
    }
    let has_cursor = i64::from(!after_date.is_empty());
    // `+1` riadok navyše: `has_more` bez `COUNT(*)` nad celou množinou.
    let sql = format!(
        "{INVOICE_SELECT} \
       WHERE i.book_id = ?1 \
         AND (?2 = '' OR i.kind = ?2) \
         AND (?3 = 1 OR i.trashed_on IS NULL) \
         AND (?4 = '' OR instr(lower(i.number), lower(?4)) > 0 \
                        OR instr(lower(IFNULL(p.name, '')), lower(?4)) > 0) \
         AND (?5 = 0 OR (i.date, i.invoice_id) < (?6, ?7)) \
       ORDER BY i.date DESC, i.invoice_id DESC \
       LIMIT ?8"
    );
    let mut stmt = store.read_conn().prepare(&sql).map_err(db_err)?;
    let rows = stmt
        .query_map(
            rusqlite::params![
                book_id,
                kind,
                i64::from(show_trashed),
                needle,
                has_cursor,
                after_date,
                after_id,
                limit + 1
            ],
            invoice_row_json,
        )
        .map_err(db_err)?;
    let mut items: Vec<Value> = rows.collect::<Result<_, _>>().map_err(db_err)?;
    drop(stmt);
    let has_more = (items.len() as i64) > limit;
    if has_more {
        items.truncate(limit as usize);
    }
    let ids: Vec<String> = items
        .iter()
        .filter_map(|v| v["invoice_id"].as_str().map(str::to_string))
        .collect();
    let grouped = items_by_invoice(store.read_conn(), &book_id, &ids)?;
    for it in &mut items {
        let id = it["invoice_id"].as_str().unwrap_or_default();
        let page = grouped.get(id).cloned().unwrap_or_default();
        it["items"] = Value::Array(page);
    }
    Ok(Json(json!({
        "invoices": items,
        "count": items.len(),
        "limit": limit,
        "has_more": has_more,
    })))
}

/// `GET /m/finance/books/{b}/invoices/{id}` — faktúra s položkami.
pub async fn get_invoice(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, invoice_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    super::require_member(&store, &book_id, &who.account)?;
    let v = read_invoice(store.read_conn(), &book_id, &invoice_id)?.ok_or_else(|| {
        // 404 menovitým kódom — rovnaký kód ako brána (D-126: existencia
        // referencie je 404, nie 400).
        ApiError::coded(
            StatusCode::NOT_FOUND,
            "faktúra neexistuje",
            "invoice_not_found",
        )
    })?;
    Ok(Json(v))
}

/// `POST /m/finance/books/{b}/invoices`
///
/// Telo = `data` operácie **1:1** (pozri hlavičku modulu). `invoice_id`
/// generuje uzol, ak ho klient neposlal: D-35 vyžaduje, aby ID niesla
/// operácia — inak by replay vytvoril iné ID.
pub async fn create_invoice(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "invoice_create")?;
    drop(store);
    let mut data = match body {
        Value::Object(m) => m,
        _ => return Err(non_object_body()),
    };
    let id = match data.get("invoice_id").and_then(Value::as_str) {
        Some(given) => given.to_string(),
        None => {
            let id = uuid_v4();
            data.insert("invoice_id".into(), json!(&id));
            id
        }
    };
    fill_item_ids(&mut data);
    let mut ack = submit(
        &st,
        &book_id,
        &who,
        "invoice_create",
        Value::Object(data),
        None,
    )?;
    ack["invoice_id"] = json!(id);
    // Vrátená faktúra je **projekcia**, nie echo tela: klient tak vidí, čo
    // sa skutočne uložilo (trimnuté číslo, doplnené `note`), a nie to, čo
    // poslal.
    ack["invoice"] = json!(read_invoice_projection(&st, &book_id, &id)?);
    Ok((StatusCode::CREATED, Json(ack)))
}

/// `PUT /m/finance/books/{b}/invoices/{id}`
///
/// **Parciálne:** kľúč, ktorý v tele nie je, sa nemení. `null` vymažiteľné
/// stĺpce (`due_date`, `counterparty_id`, `tax_minor`) vymaže, `note` na
/// prázdy reťazec a `trashed_on` obnoví z koša. `trashed_on` s dátumom
/// faktúru vyhodí (F18c). `kind` je nemenný — stráži to brána, nie táto
/// vrstva.
pub async fn update_invoice(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, invoice_id)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "invoice_update")?;
    drop(store);
    let mut data = match body {
        Value::Object(m) => m,
        _ => return Err(non_object_body()),
    };
    // ID v ceste je autorita. Telu, ktoré pošle iné, nedôverujeme ticho
    // ani na jednej strane (D-64): 400 pomenuje rozpor.
    if let Some(given) = data.get("invoice_id") {
        if given.as_str() != Some(invoice_id.as_str()) {
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                "invoice_id v tele sa nelisi s ID v ceste",
                "id_mismatch",
            ));
        }
    }
    data.insert("invoice_id".into(), json!(invoice_id.clone()));
    fill_item_ids(&mut data);
    let mut ack = submit(
        &st,
        &book_id,
        &who,
        "invoice_update",
        Value::Object(data),
        None,
    )?;
    ack["invoice"] = json!(read_invoice_projection(&st, &book_id, &invoice_id)?);
    Ok(Json(ack))
}

fn non_object_body() -> ApiError {
    ApiError::coded(
        StatusCode::UNPROCESSABLE_ENTITY,
        "telo dopytu musi byt JSON objekt",
        "rejected",
    )
}

/// `item_id` dopĺňa uzol, ak ho klient neposlal. Dôvod nie je pohodlie:
/// D-35 vyžaduje, aby **ID niesla operácia** — generovať ho až pri aplikácii
/// by znamenalo, že replay vytvorí iné ID a projekcia prestane byť
/// deterministickou funkciou logu. REST klient UUID nemusí vymýšľať, ale
/// log ich má a replays sú zhodné.
fn fill_item_ids(data: &mut Map<String, Value>) {
    let Some(list) = data.get_mut("items").and_then(Value::as_array_mut) else {
        return;
    };
    for it in list.iter_mut() {
        let Some(obj) = it.as_object_mut() else {
            continue;
        };
        if !obj.contains_key("item_id") {
            obj.insert("item_id".into(), json!(uuid_v4()));
        }
    }
}

/// Faktúra + položky z projekcie. `None` = v projekcii nie je.
fn read_invoice(
    conn: &Connection,
    book_id: &str,
    invoice_id: &str,
) -> Result<Option<Value>, ApiError> {
    let sql = format!("{INVOICE_SELECT} WHERE i.book_id = ?1 AND i.invoice_id = ?2");
    let mut stmt = conn.prepare(&sql).map_err(db_err)?;
    let found = stmt
        .query_map(rusqlite::params![book_id, invoice_id], invoice_row_json)
        .map_err(db_err)?
        .next()
        .transpose()
        .map_err(db_err)?;
    drop(stmt);
    let Some(mut v) = found else { return Ok(None) };
    v["items"] = Value::Array(items_of(conn, book_id, invoice_id)?);
    Ok(Some(v))
}

/// Čítanie **projekcie** po zápise. `submit` už aplikoval `apply_op` v tej
/// istej transakcii, takže riadok tu je — ak nie, write-cesta klame a je to
/// 500, nie 404 (404 by tvrdilo, že faktúra neexistuje, hoci operácia
/// prešla).
fn read_invoice_projection(
    st: &ModuleRouterState,
    book_id: &str,
    invoice_id: &str,
) -> Result<Value, ApiError> {
    let store = lock(&st.store);
    read_invoice(store.read_conn(), book_id, invoice_id)?.ok_or_else(|| {
        ApiError::coded(
            StatusCode::INTERNAL_SERVER_ERROR,
            "operacia prebehla, ale faktura v projekcii nie je — write-cesta nesmie ticho klamat",
            "projection_missing",
        )
    })
}

// ---------------------------------------------------------------------------
// **WI 340 (F20.6, D-179):** PDF faktúry
// ---------------------------------------------------------------------------

/// `GET /m/finance/books/{b}/invoices/{id}/pdf` — doklad na papier. Práva
/// **tá istá dvere ako detail** (`require_member`: číta aj Čitateľ, D-37;
/// nečlen 404 `book_not_found`, neexistujúca faktúra 404 `invoice_not_found`).
/// **D-09:** čisté generovanie (test WI 340 počíta log pred a po). **D-37:**
/// uhradené sčítava [`sum_paid_minor`] nad živými nohami `fin_payment_link`
/// — tá istá definícia ako export WI 282 (`SQL_PAYMENT_LEGS`); zostatok v
/// **i128** s hlasnou obranou (vzor `finance_invoice_export`). **D-75:**
/// mierka z registra; kód mimo registra = surové minor units (nedomýšľa sa).
pub async fn get_invoice_pdf(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, invoice_id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    super::require_member(&store, &book_id, &who.account)?;
    let conn = store.read_conn();

    // Hlavička tou istou `INVOICE_SELECT` ako detail — jedna pravda (D-37).
    let sql = format!("{INVOICE_SELECT} WHERE i.book_id = ?1 AND i.invoice_id = ?2");
    let (kind, number, date_iso, due_iso, amount_minor, currency, tax_minor, note, payee,
         trashed_on, delivery_iso, book_tax, cp_tax) = conn
        .query_row(&sql, rusqlite::params![&book_id, &invoice_id], |r| {
            Ok((r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?, r.get::<_, i64>(6)?, r.get::<_, String>(7)?,
                r.get::<_, Option<i64>>(8)?, r.get::<_, String>(9)?, r.get::<_, Option<String>>(11)?,
                // **WI 375:** koš je stĺpec tej istej vety (D-37) — PDF sa
                // nedotazuje znova, len preberie to, čo vidí detail.
                r.get::<_, Option<String>>(10)?,
                // **WI 372 (časť b):** dátum dodania + osem snímkových
                // stĺpcov z časti (a) — poradie viaže `INVOICE_SELECT`
                // (12 `delivery_date`, 13..16 `book_*`, 17..20
                // `counterparty_*`). PDF tlačí snímku na faktúre, nie živé
                // hodnoty (#5772).
                r.get::<_, Option<String>>(12)?,
                finance_invoice_pdf::TaxSnapshot {
                    ico: r.get(13)?, dic: r.get(14)?, ic_dph: r.get(15)?, iban: r.get(16)?,
                },
                finance_invoice_pdf::TaxSnapshot {
                    ico: r.get(17)?, dic: r.get(18)?, ic_dph: r.get(19)?, iban: r.get(20)?,
                },
            ))
        })
        .optional()
        .map_err(db_err)?
        .ok_or_else(|| ApiError::coded(StatusCode::NOT_FOUND, "faktúra neexistuje", "invoice_not_found"))?;

    let (book_name, date_format) = conn
        .query_row("SELECT name, date_format FROM fin_book WHERE book_id = ?1",
            rusqlite::params![&book_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .optional()
        .map_err(db_err)?
        .ok_or_else(|| ApiError::coded(StatusCode::NOT_FOUND, "kniha neexistuje", "book_not_found"))?;

    // Miera meny z registra (D-75) — kód mimo registra je platný stav.
    let scale = conn
        .query_row("SELECT scale FROM fin_currency WHERE code = ?1", rusqlite::params![&currency], |r| r.get::<_, i64>(0))
        .optional()
        .map_err(db_err)?
        .unwrap_or(0) as usize;

    // **D-37:** nohy ako export WI 282 — živé (`trashed_on IS NULL`).
    let legs = conn
        .prepare("SELECT tx_id, link_id, amount_minor FROM fin_payment_link \
                  WHERE book_id = ?1 AND invoice_id = ?2 AND trashed_on IS NULL ORDER BY tx_id")
        .map_err(db_err)?
        .query_map(rusqlite::params![&book_id, &invoice_id], |r| {
            Ok(PairedLeg { tx_id: r.get(0)?, link_id: r.get(1)?, amount_minor: r.get(2)? })
        })
        .map_err(db_err)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(db_err)?;
    let paid_minor = sum_paid_minor(&legs)
        .map_err(|e| ApiError::coded(StatusCode::CONFLICT, "súčet úhrad presahuje rozsah dokladu", e.code))?;
    let remaining_minor = i64::try_from(amount_minor as i128 - paid_minor as i128).map_err(|_| {
        ApiError::coded(StatusCode::CONFLICT, "zostatok presahuje rozsah dokladu", finance_invoice_pdf::ERR_OVERFLOW)
    })?;

    let items = conn
        .prepare("SELECT seq, description, qty_x1000, unit_price_minor \
                  FROM fin_invoice_item WHERE book_id = ?1 AND invoice_id = ?2 ORDER BY seq")
        .map_err(db_err)?
        .query_map(rusqlite::params![&book_id, &invoice_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .map_err(db_err)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(db_err)?;

    // `received` (záväzok): druhá strana je dodávateľ, my odberateľ (D-179).
    let payee_name = payee.unwrap_or_default();
    let (supplier, customer) = if kind == "received" { (payee_name, book_name) } else { (book_name, payee_name) };
    // **WI 372 (časť b, #5771 C):** daňové snímky idú tou istou výmenou čo
    // mená — strana patrí k bloku dokladu, nie k menu stĺpca.
    let (supplier_tax, customer_tax) =
        if kind == "received" { (cp_tax, book_tax) } else { (book_tax, cp_tax) };
    let fmt = DateFormat::parse(&date_format).unwrap_or(DateFormat::Ymd);
    let input = finance_invoice_pdf::InvoicePdfInput {
        book_name: supplier, payee_name: customer, number: number.clone(),
        date_text: iso_to_text(&date_iso, fmt),
        due_date_text: due_iso.as_deref().map(|d| iso_to_text(d, fmt)),
        // **WI 372 (b):** snímka na faktúre, nie živé hodnoty (#5772);
        // dátum dodania tou istou maskou ako ostatné dátumy dokladu (D-37).
        supplier_tax, customer_tax,
        delivery_date_text: delivery_iso.as_deref().map(|d| iso_to_text(d, fmt)),
        currency, scale, amount_minor, tax_minor, paid_minor, remaining_minor,
        items, note: if note.is_empty() { None } else { Some(note) },
        // **WI 375:** dátum koša sa formátuje tou istou knihovou konvenciou
        // ako ostatné dátumy dokladu (`iso_to_text`, D-37) — nie ISO reťazec
        // vedľa formátovaného dátumu vystavenia.
        trashed_on: trashed_on.as_deref().map(|d| iso_to_text(d, fmt)),
    };
    let bytes = finance_invoice_pdf::render_invoice_pdf(&input).map_err(|e| {
        tracing::warn!(code = e.code, reason = %e.message, "PDF faktúry zlyhal (WI 340)");
        // D-127: navonok len menovitý kód + veta; `e.message` ostáva v logu.
        let status = if e.code == finance_invoice_pdf::ERR_OVERFLOW { StatusCode::CONFLICT } else { StatusCode::INTERNAL_SERVER_ERROR };
        ApiError::coded(status, "doklad sa nepodarilo vygenerovať", e.code)
    })?;

    // Filename len [A-Za-z0-9._-] z čísla (inak UUID z cesty — ASCII-safe).
    let safe: String = number.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')).collect();
    let name = if safe.is_empty() { invoice_id.as_str() } else { safe.as_str() };
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/pdf")
        .header(header::CONTENT_DISPOSITION, format!("inline; filename=\"faktura-{name}.pdf\""))
        .body(Body::from(bytes))
        .map_err(|_| ApiError::coded(StatusCode::INTERNAL_SERVER_ERROR, "odpoveď sa nepodarilo zostaviť", finance_invoice_pdf::ERR_FAILED))
}

/// ISO dátum (bránou overený) → maska sľúbená knihe; neplatný sa vráti ako
/// prišiel — PDF nezrca dáta, len nevie formátovať (D-64).
fn iso_to_text(iso: &str, fmt: DateFormat) -> String {
    let mut parts = iso.split('-');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(y), Some(m), Some(d)) => {
            let (Ok(y), Ok(m), Ok(d)) = (y.parse::<i64>(), m.parse::<u32>(), d.parse::<u32>()) else {
                return iso.to_string();
            };
            format_date(y, m, d, fmt).unwrap_or_else(|| iso.to_string())
        }
        _ => iso.to_string(),
    }
}
