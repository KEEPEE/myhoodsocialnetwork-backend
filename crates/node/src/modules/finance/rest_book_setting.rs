//! **WI 278 (F20.2/F20.6):** REST cesta nastavenia knihy v `fin_setting`.
//!
//! `GET|PUT /m/finance/books/{b}/book-settings` — **aditívne**: existujúca
//! ruta `…/settings` (osem stĺpcov `fin_book`, verziovaných `expected_version`)
//! sa **nemení**. Tieto dve cesty sú sesterské, nie totožné: `fin_book`
//! nastavuje tvar knihy, `fin_setting` nastavuje správanie nástrojov
//! (prah politiky výdavkov, prah a opakovanie upomienok) a nemá vlastnú
//! verziu — preto `PUT` nepoužíva `expected_version` a `GET` neodpovedá
//! rovnaký objekt.
//!
//! **Jediná validácia (D-37):** `PUT` neprepisuje žiadne pravidlo — telo
//! ide 1:1 do `data` operácie a strážia ho `book_setting::validate_shape` a
//! `book_setting::gate`, **tá istá funkcia** ako pre WS. Kto obmedzí rozsah
//! tu, rozíde sa s WS; preto tu nie je jediná kontrola hodnoty.
//!
//! **Fail-closed pre nečlena:** čítanie aj zápis 404 `book_not_found`
//! (existencia cudzej knihy sa netvrdí ani nepopiera; nikdy 400/422 pre
//! členstvo, D-64). 403 `not_manager` patrí **členovi** bez manažérskej
//! role — a právo, o ktoré sa opiera, je existujúci riadok matice
//! `settings_update`, nie druhé právo pre druhé nastavenie.
//!
//! **Čítanie je ten istý parser ako zápis:** odpoveď `GET` aj odpoveď `PUT`
//! skladá z hodnôt, ktoré vracia `expenses::policy_raw` a
//! `reminders::reminder_setting`. Vlastný `SELECT` by bol druhá pravda o
//! tom, čo kniha má.

use super::book_setting::SETTING_KEYS;
use super::rest_accounts::{reject, submit};
use super::tax_data;
use super::{caller, db_err, expenses, lock, reminders, require_manager, require_member, sql_err, ApiError, ModuleRouterState};
use crate::modules::finance_backup;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use rusqlite::OptionalExtension;
use serde_json::{json, Value};

/// Jeden kľúč v odpovedi: čo je **uložené**, či vôbec je, a čo z toho
/// **efektívne je** (default, ak riadok nie je). `effective` počíta ten
/// istý parser ako zápis — odpoveď teda nikdy netvrdí niečo, čo brána
/// odmietne.
fn setting_view(conn: &rusqlite::Connection, book_id: &str, key: &str) -> Result<Value, ApiError> {
    let stored: Option<String> = conn
        .query_row(
            "SELECT value FROM fin_setting WHERE book_id = ?1 AND key = ?2",
            rusqlite::params![book_id, key],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(db_err)?;
    // **WI 372 (časť a):** `effective` už nie je `i64` — daňové kľúče `book.*`
    // nemajú číselnú efektívnu hodnotu a **nemajú default**: efektívna
    // hodnota je uložená hodnota, alebo `null` (= údaj nie je, prázdny sa
    // netlačí, #5771). Typ preto prechádza na `Value`; numerické vetvy
    // zostávajú na `i64` (serde ich dostane ako číslo, formát odpovede sa
    // pre ne nemení).
    let effective: Value = if key == expenses::KEY_REQUIRED_OVER
        || key == expenses::KEY_REQUIRED_APPROVERS
    {
        let p = expenses::policy_raw(conn, book_id).map_err(|e| reject(&sql_err(e)))?;
        json!(if key == expenses::KEY_REQUIRED_OVER {
            p.required_over
        } else {
            p.required_approvers
        })
    } else if key == finance_backup::KEY_BACKUP_KEEP_DAILY
        || key == finance_backup::KEY_BACKUP_KEEP_WEEKLY
    {
        // **WI 353 — pastička, ktorú tento branch zatvára:** else-branch
        // nižšie siahne pre hocaký ne-expense kľúč po
        // `reminders::reminder_setting` a vrátil by **ticho zlú** efektívnu
        // hodnotu (upomienkový default pre retenčný kľúč). Retenčné kľúče
        // preto musia mať vlastný branch; číta ich ten istý parser ako
        // zápis (D-37).
        let r = finance_backup::retention_setting(conn, book_id)
            .map_err(|e| reject(&sql_err(e)))?;
        json!(if key == finance_backup::KEY_BACKUP_KEEP_DAILY {
            r.keep_daily
        } else {
            r.keep_weekly
        })
    } else if tax_data::tax_field_for_key(key).is_some() {
        // **WI 372 — tá istá pastička, druhý kľúč:** bez tohto branchu by
        // else siahlo po `reminders::reminder_setting` a vrátilo číslo 7 pre
        // `book.ico`. Daňový kľúč nemá doménu, ktorá by ho „interpretowała“
        // — efektívna hodnota je **uložená hodnota** a nič iné. Čítame tou
        // istou cestou ako snímka na faktúre (`tax_data::book_tax_snapshot`
        // číta ten istý riadok), takže GET a faktúra nemôžu hlásať dve pravdy.
        stored.clone().map(Value::String).unwrap_or(Value::Null)
    } else {
        let s = reminders::reminder_setting(conn, book_id).map_err(|e| reject(&sql_err(e)))?;
        json!(if key == reminders::KEY_REMINDER_OVERDUE_DAYS {
            s.overdue_days
        } else {
            s.repeat_days
        })
    };
    Ok(json!({
        "key": key,
        "set": stored.is_some(),
        "value": stored,
        "effective": effective,
    }))
}

/// `GET /m/finance/books/{b}/book-settings`
///
/// Vypíše **celú uzavretú slovnú zásobu** — aj kľúče, ktoré nastavené nie
/// sú. Tajiť absenciu by znamenalo, že klient nevie rozlíšiť default od
/// hodnoty; `set` a `effective` to rozlišujú bez hádania.
///
/// Dvere: člen hocakej role (rovnako ako `GET …/settings`); nečlen 404
/// `book_not_found`.
pub async fn get_book_settings(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_member(&store, &book_id, &who.account)?;
    let conn = store.read_conn();
    let settings = SETTING_KEYS
        .iter()
        .map(|k| setting_view(conn, &book_id, k))
        .collect::<Result<Vec<Value>, ApiError>>()?;
    drop(store);
    Ok(Json(json!({
        "book_id": book_id,
        "settings": settings,
        "count": settings.len(),
    })))
}

/// `PUT /m/finance/books/{b}/book-settings`
///
/// Telo = `data` operácie **1:1**: `key` (kľúč zo zásoby) a `value`
/// (reťazec, ktorý ukladá `fin_setting` a ktorý parsuje čítanie). Žiadne
/// `expected_version`: `fin_setting` nemá verziu riadka — je to upsert
/// per `(book_id, key)` a posledná aplikovaná operácia logu vyhráva
/// (poradie určuje log, nie hodiny klienta, D-35).
///
/// Odpoveď prináša **projekciu**: klient vidí hodnotu, ktorú od teraz čítajú
/// nástroje, nie echo svojho tela (rovnaká doktrína ako `payment_link`).
pub async fn update_book_setting(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    // **Existujúce právo, nie druhé:** `settings_update` je riadok matice,
    // ktorý už spravuje `book_settings_update` a správu členstva.
    require_manager(&store, &book_id, &who.account, "settings_update")?;
    drop(store);
    let data = match body {
        Value::Object(m) => m,
        _ => {
            return Err(ApiError::coded(
                StatusCode::UNPROCESSABLE_ENTITY,
                "telo dopytu musi byt JSON objekt",
                "rejected",
            ))
        }
    };
    // ID kľúča si handler číta len pre odpoveď — neznámy kľúč aj neplatnú
    // hodnotu odmietne `validate_shape` v `submit` (tá istá funkcia ako WS).
    let key = data
        .get("key")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let ack = submit(&st, &book_id, &who, "book_setting_set", Value::Object(data), None)?;
    let store = lock(&st.store);
    let view = setting_view(store.read_conn(), &book_id, &key)?;
    drop(store);
    let mut ack = ack;
    ack["setting"] = view;
    Ok(Json(ack))
}
