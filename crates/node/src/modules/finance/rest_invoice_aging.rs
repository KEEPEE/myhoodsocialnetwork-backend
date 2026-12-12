//! **WI 530 (F20.x):** aging faktúr — prehľad pohľadávok a záväzkov
//! (`GET /m/finance/books/{b}/invoices/aging`).
//!
//! # Čo to je a prečo samostatná read-only cesta
//! Karta chce vedieť, koľko kniha **dlhuje** (záväzky, `received`) a koľko
//! jej **dlžia** (pohľadávky, `issued`) rozložené do košov omeškania od
//! `due_date`. Je to čisté čítanie projekcie: žiadny `fin.op`, žiadna
//! migrácia, žiadný bump verzií — rovnaká trieda ako výpis faktúr
//! ([`super::rest_invoices::list_invoices`]) a zoznam upomienok
//! ([`super::rest_reminders`]).
//!
//! # Zostatok: jeden zdroj pravdy (D-37)
//! Zostatok faktúry sa počíta **tou istou cestou ako export WI 282**:
//! súčet magnitúd **živých** nôh (`fin_payment_link`,
//! `trashed_on IS NULL`) cez [`sum_paid_minor`] (i128 akumulátor, hlasný
//! `pairing_amount_overflow`) a `remaining = amount − paid` v i128. Druhá
//! kópia pravidla by sa raz rozšla s exportom a s upomienkami (WI 281),
//! ktoré témuž súčtu už veril vierohodne. Do prehľadu idú len faktúry so
//! **zostatkom > 0**: plne uhradená (aj preplatená, aj nulová) faktúra
//! nemá čo starnúť — aging je prehľad **otvorených** pohľadávok a
//! záväzkov, nie denník dokladov.
//!
//! # Doména nevidí hodiny — referenčný deň z parametru
//! Rovnaký vzor ako [`super::reminders`]: doména počíta dni z
//! **referenčného dňa**, ktorý dostáva ako parameter; hodiny číta len
//! tento REST obal a to na jedinom mieste — ak klient `as_of` neposlal,
//! dosadí dnešok uzla (`iso_from_secs(now_secs())`), presne ako
//! `reminders/run`. Testy sú preto deterministické bez mockovania hodín.
//! Budúca referencia je tu **platná** (na rozdiel od `reminders/run`):
//! aging je read-only prehľad a nikam sa nic nezapíše, takže „čo bude
//! po lehote o 30 dní“ je legitímna otázka, nie klamstvo v audite.
//!
//! # Koše a hranice (karta: 0–30 / 31–60 / 61–90 / 90+)
//! `days = as_of − due_date` v **celých dňoch** (kalendárna aritmetika
//! [`super::reminders::date_days`] — tá istá funkcia, žiadna druhá
//! kópia; žiadne `julianday`, ktoré vracia float — D-35). Hranice sú
//! **vrátane** oboch strán: `0_30` = 0..=30, `31_60` = 31..=60,
//! `61_90` = 61..=90. Karta mení „90+“ po „61–90“ — keby 90+ vrátalo
//! deň 90, buckety by sa prekrývaly; deň 90 preto patrí `61_90` a
//! `90_plus` znamená **≥ 91**, čo je presne hranica existujúceho
//! [`super::payment_pairing::aging_bucket`]
//! (`61-90`, `91+`) — tie isté medze, iné pomenovanie slotu pre zjednotenie
//! nuly do `0_30` podľa karty.
//!
//! **`not_due` bucket:** záporné dni (splatnosť v budúcnosti) inak zmiznú
//! z prehľadu, hoci faktúra nie je zaplatená — a práve tie treba vidieť
//! ako „ešte nie je po lehote“. [`super::payment_pairing::aging_bucket`]
//! záporné dni odmieta hlasným kódom (záporné „omeškanie“ neverí do
//! kôša 0); aging má pre ne vlastný slot `not_due`, preto bucket funkciu
//! nepoužíva a hranicu `days < 0` má tu — zdokumentované, nie tichý default.
//!
//! # Meny sa nemiešajú (D-74/D-75)
//! Faktúra má **vlastnú** menu (export WI 282: „každá nesie vlastný
//! `currency`“), takže súčet naprieč menami by bol fabrikácia — presne
//! ten dôvod, akým [`super::rest_dashboard`] grupuje agregáty podľa
//! `(mena, scale)` a platí „minor units rôznych mierok sa nesčítavajú“.
//! Odpoveď teda grupuje **per mena**: každá položka `currencies[]` má
//! päť bucketov. Mierka meny je z registra `fin_currency` (D-75); kód
//! mimo registra je platný stav (brána faktúry kontroluje tvar, nie
//! existenciu) → `scale: null`, mierka sa **nedomýšľa** — sumy ostávajú
//! surové minor units a klient vie, prečo.
//!
//! # Peniaze na drôte (D-68)
//! `issued_minor` / `received_minor` sú **reťazce** i64/i128 minor units,
//! nikdy JSON číslo. Akumulátory sú i128 (súčet viacerých faktúr bežne
//! presiahne i64::MAX — rovnaký dôvod ako
//! [`super::payment_pairing::receivables_total`]); na drôt idú ako
//! reťazec, takže ani desatinné miesto 2^53 ich nepopsuje.
//!
//! # Faktúra bez `due_date`
//! Von. Aging meria omeškanie **od splatnosti**; doklad bez splatnosti
//! nemá, od čoho by meral (rovnaká voľba ako [`super::reminders`]:
//! „faktúra bez due_date — niet omeškania“). Nie je to strata: výpis
//! faktúr ju ukáže a `include_trashed`/filter si rieši FE.
//!
//! # Práva
//! Rovnaké dvere ako čítanie faktúr: [`super::require_member`] — číta
//! aj Čitateľ, nečlen 404 `book_not_found` (existencia knihy sa
//! neprezradí, D-126). Žiadne `require_action`: nie je čo zapisovať.

use super::payment_pairing::{sum_paid_minor, PairedLeg};
use super::reminders::date_days;
use super::rest_accounts::iso_from_secs;
use super::{caller, db_err, lock, now_secs, ApiError, ModuleRouterState};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use rusqlite::{params, Connection};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Menovitý kód zlého referenčného dňa — štýl existujúcich kódov tvaru
/// (`reminder_date_invalid`): klient dostane strojový dôvod, nie vetu na
/// preklad. Tvar overuje [`finance_dom::Date::from_iso`] (kalendárna
/// platnosť, nie len `YYYY-MM-DD` reťazec).
pub const CODE_AGING_DATE_INVALID: &str = "invoice_aging_date_invalid";

/// Query parametre. `as_of` je **referenčný deň** `YYYY-MM-DD`; bez neho
/// ho REST obal dosadí dneškom uzla (vzor `reminders/run` — jediné miesto,
/// kde sa tu siahne po hodinách).
#[derive(Debug, Deserialize)]
pub struct AgingQuery {
    #[serde(default)]
    pub as_of: Option<String>,
}

/// päť košov v **pevnom poradí** (FE si poradie netvorí samo):
/// `(label, from_days, to_days)`; `None` = neohraničené. Hranice vrátane
/// oboch strán (0..=30 atď.), `90_plus` = ≥ 91 — pozri hlavičku modulu.
const BUCKETS: [(&str, Option<i64>, Option<i64>); 5] = [
    ("not_due", None, None),
    ("0_30", Some(0), Some(30)),
    ("31_60", Some(31), Some(60)),
    ("61_90", Some(61), Some(90)),
    ("90_plus", Some(91), None),
];

/// Index koša pre počet dní od splatnosti. `days < 0` = splatnosť v
/// budúcnosti → `not_due` (slot, inak by zmizli z prehľadu — pozri
/// hlavičku). Čiste celočíselné (D-35): žiadne sekundy, žiadne floaty.
fn bucket_index(days: i64) -> usize {
    match days {
        i64::MIN..=-1 => 0,
        0..=30 => 1,
        31..=60 => 2,
        61..=90 => 3,
        _ => 4,
    }
}

/// Jedna bunka aggregátu: jedna mena × (issued, received) v minor units.
/// **i128**, nie i64 — súčet viacerých faktúr môže prebehnúť i64 a tichý
/// wrap by bol presne to, čomu sa D-35 venuje (rovnaký akumulátor ako
/// [`super::payment_pairing::receivables_total`]).
#[derive(Debug, Default, Clone, Copy)]
struct Cell {
    issued: i128,
    received: i128,
}

/// **`GET /m/finance/books/{b}/invoices/aging?as_of=YYYY-MM-DD`** —
/// prehľad otvorených pohľadávok a záväzkov v košoch omeškania.
pub async fn invoice_aging(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Query(q): Query<AgingQuery>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    // Rovnaké dvere ako čítanie faktúr (aj Čitateľ); nečlen 404
    // `book_not_found` — existencia knihy sa neprezradí (D-126).
    super::require_member(&store, &book_id, &who.account)?;
    let conn = store.read_conn();

    // Referenčný deň: parameter, inak dnešok uzla (jediné čítanie hodín).
    let as_of = match q.as_of.as_deref() {
        Some(s) => s.to_string(),
        None => iso_from_secs(now_secs() as i64),
    };
    if finance_dom::Date::from_iso(&as_of).is_err() {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            format!("as_of '{as_of}' nie je kalendárne platný deň YYYY-MM-DD"),
            CODE_AGING_DATE_INVALID,
        ));
    }
    // `from_iso` je prísnejšie než `is_iso_date`, takže tu `None` prakticky
    // nemôže vzniknúť; ak vznikne, je to chyba programu — hlasne, nie nula.
    let as_of_days = date_days(&as_of).ok_or_else(|| {
        ApiError::coded(
            StatusCode::BAD_REQUEST,
            format!("as_of '{as_of}' sa neprevedie na deň od epochy"),
            CODE_AGING_DATE_INVALID,
        )
    })?;

    // Miera meny z registra (D-75) — celý register naraz, lebo kniha môže
    // mať faktúry v viacerých menách; lookup je per kód riadka.
    let scales = read_scales(conn)?;

    // Živé faktúry so splatnosťou. Koš von (D-09) a `due_date IS NULL` von
    // (niet omeškania — pozri hlavičku); triedenie je deterministické
    // (`BTreeMap` nižšie per menu poradie aj tak dáva), poradie riadkov tu
    // nič nerozhoduje.
    let mut stmt = conn
        .prepare(
            "SELECT invoice_id, kind, amount_minor, currency, due_date \
             FROM fin_invoice \
             WHERE book_id = ?1 AND trashed_on IS NULL AND due_date IS NOT NULL",
        )
        .map_err(db_err)?;
    // Nohy tou istou vetou ako export WI 282 / upomienky WI 281: živé
    // (`trashed_on IS NULL`), parciálny index `fin_payment_link_invoice`
    // je presne na tento dotaz.
    let mut leg_stmt = conn
        .prepare(
            "SELECT tx_id, link_id, amount_minor \
             FROM fin_payment_link \
             WHERE book_id = ?1 AND invoice_id = ?2 AND trashed_on IS NULL",
        )
        .map_err(db_err)?;

    let rows = stmt
        .query_map(params![book_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        })
        .map_err(db_err)?;

    // `BTreeMap`, nie `HashMap`: poradie `currencies[]` na drôte nesmie
    // závisieť od hashovania (rovnaký dôvod ako `currency_scales` exportu).
    let mut by_currency: BTreeMap<String, [Cell; 5]> = BTreeMap::new();
    for row in rows {
        let (invoice_id, kind, amount_minor, currency, due_date) = row.map_err(db_err)?;
        let due_days = date_days(&due_date).ok_or_else(|| {
            // `due_date` overuje brána faktúry pri zápise; riadok mimo
            // tohto tvaru je poškodená projekcia — hlasne, nie tichý presun.
            ApiError::coded(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("due_date '{due_date}' faktúry {invoice_id} nie je ISO YYYY-MM-DD"),
                "invoice_aging_due_date_invalid",
            )
        })?;
        // Zostatok tou istou cestou ako export WI 282 (D-37): živé nohy →
        // `sum_paid_minor` (i128, hlasný overflow) → `amount − paid` v i128.
        let legs: Vec<PairedLeg> = leg_stmt
            .query_map(params![&book_id, &invoice_id], |r| {
                Ok(PairedLeg {
                    tx_id: r.get(0)?,
                    link_id: r.get(1)?,
                    amount_minor: r.get(2)?,
                })
            })
            .map_err(db_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(db_err)?;
        let paid_minor = sum_paid_minor(&legs).map_err(|e| {
            ApiError::coded(
                StatusCode::CONFLICT,
                "súčet úhrad presahuje rozsah dokladu",
                e.code,
            )
        })?;
        let remaining = i128::from(amount_minor) - i128::from(paid_minor);
        // Len otvorené doklady: zostatok > 0. Plne uhradená (aj preplatená,
        // aj nulová) faktúra niet čo starnúť — pozri hlavičku.
        if remaining <= 0 {
            continue;
        }
        let idx = bucket_index(as_of_days - due_days);
        let cells = by_currency.entry(currency).or_default();
        let cell = &mut cells[idx];
        match kind.as_str() {
            "issued" => cell.issued += remaining,
            "received" => cell.received += remaining,
            // Abecedu `kind` strážila brána pri zápise (`issued|received`);
            // iná hodnota je poškodená projekcia, nie dôvod ticho zahodiť.
            other => {
                return Err(ApiError::coded(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("kind '{other}' faktúry {invoice_id} nie je issued/received"),
                    "invoice_aging_kind_invalid",
                ))
            }
        }
    }

    let currencies: Vec<Value> = by_currency
        .iter()
        .map(|(code, cells)| {
            json!({
                "currency": code,
                // D-75: mierka z registra; kód mimo registra = null (mierka
                // sa nedomýšľa, sumy ostávajú surové minor units).
                "scale": scales.get(code).copied(),
                "buckets": BUCKETS
                    .iter()
                    .enumerate()
                    .map(|(i, (label, from, to))| json!({
                        "label": label,
                        "from_days": from,
                        "to_days": to,
                        // D-68: peniaze ako reťazec, nikdy JSON číslo.
                        "issued_minor": cells[i].issued.to_string(),
                        "received_minor": cells[i].received.to_string(),
                    }))
                    .collect::<Vec<_>>(),
            })
        })
        .collect();

    Ok(Json(json!({
        "as_of": as_of,
        // Prázdna kniha (alebo kniha bez otvorených faktúr) → prázdne
        // pole, nie chyba: prehľad nevidí nič, čo by mal vidieť.
        "currencies": currencies,
    })))
}

/// Register mien `{code → scale}` na jeden SELECT. Chýbajúca mena nie je
/// chyba (rovnaký dôvod ako export: kód mimo registra je platný stav).
fn read_scales(conn: &Connection) -> Result<BTreeMap<String, i64>, ApiError> {
    let mut stmt = conn
        .prepare("SELECT code, scale FROM fin_currency")
        .map_err(db_err)?;
    let rows = stmt
        .query_map(params![], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })
        .map_err(db_err)?;
    rows.collect::<Result<BTreeMap<_, _>, _>>().map_err(db_err)
}
