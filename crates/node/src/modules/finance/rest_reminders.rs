//! **WI 344 (F20.7 G2b, D-178):** REST vstupeň upomienok —
//! `POST /m/finance/books/{b}/reminders/run` (beh pre jeden referenčný deň,
//! odpoveď v tvare `RunReport`) a `GET /m/finance/books/{b}/reminders`
//! (zoznam `fin_reminder_log` pre FE schránku).
//!
//! # Toto je vstupeň, nie druhý výpočet
//! Výpočet je WI 274 ([`super::reminders`]), stav a zápis sú WI 338
//! ([`super::reminder_log`]). Tento modul **nerozhoduje** o dňoch, prahu,
//! koši ani sume — volá `run_for_day` a `list_reminders` a len prekladá
//! ich výsledok na HTTP (D-37: druhá kópia pravidla by sa raz nezhodovala
//! s tou prvou).
//!
//! # Referenčný deň je parameter, nie hodiny domény (D-35)
//! Karta ho menuje **v tele** a G2a to istilo parametrom `today`. Doména
//! hodiny nikdy nečíta; hodiny smie čítať **len** tento REST obal, a to na
//! jedinom mieste: ak klient `reference` nešle, dosadíme dnešok uzla
//! (`now_secs()` → `iso_from_secs`), teda ten istý deň, akým pečiatkuje
//! `created_at`. Kľúč `reference` tu **nie je** zakázaný na rozdiel od
//! `plans/run` (`rest_plans.rs:221`): plán generuje *transakcie* a minulé
//! referencie by znamenali tichý backfill, upomienka je append-only audit
//! riadený dňom a minulé dni sú legitímna dobehnutá dávka (cron operátora
//! mohol neprebehnúť).
//!
//! # Budúca referencia odmietnutá (400 `reminder_reference_future`)
//! Nie je to dekorácia: `overdue_invoices` počíta `days_overdue` od
//! referenčného dňa, takže deň v budúcnosti by (a) upomínal dlh, ktorý ešte
//! nenastal, a (b) zapísal riadok s `generated_on` v budúcnosti — a
//! `reminder_due` potom povie `last >= today`, teda **žiadna** skutočná
//! upomienka by už neprešla. Jedno odmietnutie tu bráni klamstvo v audite
//! aj zablokovanú budúcnosť.
//!
//! # Práva (karta: manažér knihy)
//! `run` = Vlastník/Správca cez `require_manager(..., "reminders_run")`;
//! nečlen 404 `book_not_found`, člen bez role 403 `not_manager` — ten istý
//! kód ako WS brána, lebo rozhoduje matica `role_allows` (D-36/D-37).
//! `GET` je čítanie, teda `require_member` (aj Čitateľ), rovnako ako
//! ostatné čítacie cesty modulu.
//!
//! # Čo ide na drôt (D-68, D-127)
//! Suma zostatku je **i64 minor units ako reťazec**, nikdy JSON číslo
//! (D-35); menu je menovitý kód. Žiadne e-maily, adresy ani interné stĺpce
//! — obálka menuje polia menom a `sent_on` je `null`, lebo odosielanie
//! neexistuje (G2a, písomné OK M2 #4201 voľba (b)).

use super::error_envelope;
use super::reminder_log::{self, is_known_channel, ReminderOutcome, CHANNELS, CHANNEL_INBOX};
use super::rest_accounts::{reject, CodedJson};
use super::{
    caller, lock, now_secs, require_manager, require_member, sql_err, ApiError, ModuleRouterState,
};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

/// Strop stránky zoznamu — rovnaká úroveň ako ostatné čítacie cesty,
/// aby FE schránka nemohla vytiahnuť celú tabuľu jedným volaním.
const LIST_LIMIT_MAX: i64 = 500;
const LIST_LIMIT_DEFAULT: i64 = 100;

/// Telo `POST …/reminders/run`. `deny_unknown_fields` nie je dekorácia
/// (WI 149, D-64): preklep v kľúči by inak znamenal 200 a presvedčenie
/// klienta, že niečo nastavil.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunBody {
    /// Referenčný deň `YYYY-MM-DD`. Voliteľný — bez neho dosadí REST dnešok
    /// uzla. Budúcnosť sa odmieta (hlavička modulu).
    pub reference: Option<String>,
    /// Kanál, default [`CHANNEL_INBOX`]. Abecedu drží `reminder_log` (G2b).
    pub channel: Option<String>,
}

/// Query `GET …/reminders` — keyset kurzor je **dvojica** `(generated_on,
/// invoice_id)`, rovnako ako pri zozname transakcií a plánov; posielajú sa
/// oba alebo žiadny.
#[derive(Debug, Deserialize)]
pub struct ListQuery {
    pub channel: Option<String>,
    pub before_generated_on: Option<String>,
    pub before_invoice_id: Option<String>,
    pub limit: Option<String>,
}

/// **`POST /m/finance/books/{b}/reminders/run`** — beh nad celou knihou pre
/// jeden deň. HTTP 200 aj vtedy, keď zlyhá **jedna** faktúra: report nesie
/// chyby vedľa výsledkov (karta: jedna zlá faktúra nezruší ostatné).
///
/// Telo sa číta `CodedJson` (WI 149): preklep v kľúči musí mať strojový kód
/// `unknown_field`, nie prekladateľnú vetu axumu v plain texti (D-68).
pub async fn run_reminders(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    CodedJson(body): CodedJson<RunBody>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_manager(&store, &book_id, &who.account, "reminders_run")?;

    // Kanál: abeceda je uzatvorená, prázdny ani neznámy nepatrí na drôt.
    let channel = body.channel.as_deref().unwrap_or(CHANNEL_INBOX);
    if !is_known_channel(channel) {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            format!(
                "kanál '{channel}' nie je v abecede upomienok — poznáme {} (D-64)",
                CHANNELS.join(", ")
            ),
            "reminder_channel_invalid",
        ));
    }

    // Referenčný deň: default = dnešok uzla (jediné miesto, kde sa tu siahá
    // po hodinách), tvar overí `finance_dom::Date`, budúcnosť odmietame.
    let today = super::rest_accounts::iso_from_secs(now_secs() as i64);
    let reference = match body.reference.as_deref() {
        Some(r) => r.to_string(),
        None => today.clone(),
    };
    if finance_dom::Date::from_iso(&reference).is_err() {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            format!("reference '{reference}' nie je kalendárne platný deň YYYY-MM-DD"),
            "reminder_date_invalid",
        ));
    }
    if reference > today {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            format!(
                "reference '{reference}' je v budúcnosti — uzol nesmie upomínať dlh, ktorý \
                 ešte nenastal, a riadok s generated_on v budúcnosti by blokoval skutočnú \
                 upomienku"
            ),
            "reminder_reference_future",
        ));
    }

    // Doménové chyby idú cez `reject`: `reminder_days_invalid` je už v
    // `REJECT_CODES` (400), neznáma doménova veta padne na 422 `rejected`
    // — nie na 500, lebo uzol nepochopil stav knihy, nie sám seba.
    let run = reminder_log::run_for_day(
        store.read_conn(),
        &book_id,
        &reference,
        channel,
        now_secs() as i64,
    )
    .map_err(|e| reject(&sql_err(e)))?;

    let outcome = |o: &ReminderOutcome| {
        json!({
            "invoice_id": o.invoice_id,
            "number": o.number,
            "generated_on": o.generated_on,
            "channel": o.channel,
            "message_hash": o.message_hash,
            // D-68: minor units ako reťazec, nikdy JSON číslo (D-35).
            "remaining_minor": o.remaining_minor.to_string(),
            "currency": o.currency,
        })
    };
    let generated: Vec<Value> = run.generated.iter().map(outcome).collect();
    let already: Vec<Value> = run.already_present.iter().map(outcome).collect();
    let errors: Vec<Value> = run
        .errors
        .iter()
        .map(|(invoice_id, number, error)| {
            // **WI 344 follow-up (D-127, pozn. 1 verdiktu #4456):** toto bolo
            // jediné drôtové pole tohto MR bez poistky. `errors[].error` berie
            // text, ktorý vyprodukovala doména a ktorý môže niesť surovú vetu
            // rusqlite (`no such table: …`). `reject_detail` ponechá hlavičku
            // menovitého kódu — na tomto poli je to JEDINÉ miesto, kde kód
            // klientovi zostane (pole `code` tu nie je) — a nahradí telo
            // tvaru schémy fallbackom. Pravidlo je to isté ako na ceste
            // `reject()` (`rest_accounts.rs:1559`), volané na hranici drôtu,
            // nie v každom produkčnom mieste (D-37).
            json!({
                "invoice_id": invoice_id,
                "number": number,
                "error": error_envelope::reject_detail(error),
            })
        })
        .collect();

    Ok(Json(json!({
        "reference": reference,
        "channel": channel,
        "generated": generated,
        "already_present": already,
        "errors": errors,
    })))
}

/// **`GET /m/finance/books/{b}/reminders`** — zoznam pre FE schránku,
/// newest first. Čítanie smie akákoľvek rola knihy (`require_member`),
/// nečlen 404 `book_not_found`.
pub async fn list_reminders(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_member(&store, &book_id, &who.account)?;

    let channel = q.channel.as_deref().unwrap_or_default();
    if !channel.is_empty() && !is_known_channel(channel) {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            format!(
                "filter kanála '{channel}' nie je v abecede upomienok — poznáme {}",
                CHANNELS.join(", ")
            ),
            "reminder_channel_invalid",
        ));
    }
    let limit: i64 = match q.limit.as_deref() {
        Some(s) => s
            .parse()
            .map_err(|_| ApiError::coded(
                StatusCode::BAD_REQUEST,
                "limit musí byť číslo",
                "invalid_limit",
            ))?,
        None => LIST_LIMIT_DEFAULT,
    }
    .clamp(1, LIST_LIMIT_MAX);

    // Kurzor je dvojica: polovičný kurzor by znamenal stránkovanie, ktoré
    // nerozhoduje jednoznačne (dva riadky v ten istý deň).
    let before = match (
        q.before_generated_on.as_deref(),
        q.before_invoice_id.as_deref(),
    ) {
        (None, None) => None,
        (Some(day), Some(id)) => {
            if finance_dom::Date::from_iso(day).is_err() || id.is_empty() {
                return Err(ApiError::coded(
                    StatusCode::BAD_REQUEST,
                    "before_generated_on musí byť YYYY-MM-DD a before_invoice_id neprázdne",
                    "invalid_cursor",
                ));
            }
            Some((day, id))
        }
        _ => {
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                "kurzor je dvojica — before_generated_on aj before_invoice_id, alebo ani jeden",
                "invalid_cursor",
            ))
        }
    };

    // +1 riadok navyše je dôkaz `has_more`, nie hádanie.
    let mut rows =
        reminder_log::list_reminders(store.read_conn(), &book_id, channel, before, limit + 1)
            .map_err(|e| reject(&sql_err(e)))?;
    let has_more = rows.len() as i64 > limit;
    if has_more {
        rows.pop();
    }
    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "invoice_id": r.invoice_id,
                "number": r.number,
                "generated_on": r.generated_on,
                "channel": r.channel,
                "message_hash": r.message_hash,
                // `null` je jediná poctivá hodnota, kým odosielanie nie je.
                "sent_on": r.sent_on,
                "created_at": r.created_at,
            })
        })
        .collect();

    Ok(Json(json!({
        "reminders": items,
        // WI 65: klient bez čítania dokumentácie vie, aký strop platí a či
        // nasleduje ďalšia stránka. Kurzor sa nedostáva menom — FE ho skladá
        // z posledného riadku (dvojica `generated_on` + `invoice_id`), rovnako
        // ako pri zozname transakcií a plánov (D-37: jeden tvar stránkovania).
        "count": items.len(),
        "limit": limit,
        "has_more": has_more,
    })))
}
