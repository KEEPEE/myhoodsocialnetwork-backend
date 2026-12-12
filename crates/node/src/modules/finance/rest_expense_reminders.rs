//! **WI 536 (D-100 OK #6507):** REST vstupeň upomienok schvaľovania —
//! `POST /m/finance/books/{b}/expense-reminders/run` (beh nad čakajúcimi
//! výdavkami pre jeden referenčný deň, odpoveď v tvare `RunReport` rovnakého
//! tvaru ako fakturačný `POST …/reminders/run`).
//!
//! # Samostatná ruta, nie rozširenie `reminders/run` (rozhodnutie karty)
//! Karta 536 povoľuje „POST /reminders/run (alebo samostatný run)". Voľba
//! **samostatnej** trasy `expense-reminders/run` je zámer:
//! - fakturačný beh má **vlastnú** reportovú zmluvu pinovanú testami WI 344
//!   (`generated[].invoice_id`, `number`, `remaining_minor`…) — rozširenie
//!   jeho odpovede o výdavky by zmenilo kontrakt, ktorý FE schránka faktúr
//!   už číta;
//! - predmety upomínania sú rôzne (dlžník vs. schvaľovateľ) a karta 538
//!   (FE schránka) bude mať propria zobrazenia;
//! - `reminders/run` ostáva **bez zmeny** — tá istá aditívnosť, akú má
//!   migrácia (V28 nepridáva do V21).
//!
//! # Toto je vstupeň, nie druhé pravidlo (D-37)
//! Gate „čaká na schválenie" je `expenses::required_approvers_for` v doméne
//! ([`super::expense_reminder_log`]); tento modul **nerozhoduje** o prahu,
//! počte schvaľovateľov ani sume — volá `run_for_day` a len prekladá jeho
//! výsledok na HTTP.
//!
//! # Referenčný deň je parameter, nie hodiny domény (D-35)
//! Rovnaký vzor ako `rest_reminders` (WI 344): karta ho menuje **v tele**,
//! doména hodiny nikdy nečíta; hodiny smie čítať **len** tento REST obal,
//! a to na jedinom mieste: ak klient `reference` nešle, dosadíme dnešok uzla
//! (`now_secs()` → `iso_from_secs`), teda ten istý deň, akým pečiatkuje
//! `created_at`.
//!
//! # Budúca referencia odmietnutá (400 `reminder_reference_future`)
//! Ten istý dôvod ako pri faktúrach: deň v budúcnosti by zapísal riadok s
//! `generated_on` v budúcnosti a audit by klamal, kedy k upomínaniu došlo.
//! Kódy sú **tie isté** ako pri fakturačnom behu (`reminder_date_invalid`,
//! `reminder_reference_future`, `reminder_channel_invalid`) — rovnaká
//! odmietnutá chyba má jedno meno (D-37/D-64).
//!
//! # Práva (karta AC4: manažér knihy)
//! `run` = Vlastník/Správca cez `require_manager(..., "expense_reminders_run")`;
//! nečlen 404 `book_not_found` (fail-closed), člen bez role 403 `not_manager`
//! — presne hladina ako fakturačný `reminders_run` (rovnaký riadok matice,
//! D-36/D-37). **Žiadne e-mailové adresy** nedostane klient ani z tohto
//! reportu: upomienky niesú identitu výdavku, id výdavku a dátum (AC4).

use super::error_envelope;
use super::expense_reminder_log::{self, ExpenseReminderOutcome};
use super::reminder_log::{is_known_channel, CHANNELS, CHANNEL_INBOX};
use super::rest_accounts::{reject, CodedJson};
use super::{caller, lock, now_secs, require_manager, sql_err, ApiError, ModuleRouterState};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

/// Telo `POST …/expense-reminders/run`. `deny_unknown_fields` nie je
/// dekorácia (WI 149, D-64): preklep v kľúči by inak znamenal 200 a
/// presvedčenie klienta, že niečo nastavil. Rovnaký tvar ako
/// `rest_reminders::RunBody` — jedna zmluva behu, dva predmety.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunBody {
    /// Referenčný deň `YYYY-MM-DD`. Voliteľný — bez neho dosadí REST dnešok
    /// uzla. Budúcnosť sa odmieta (hlavička modulu).
    pub reference: Option<String>,
    /// Kanál, default [`CHANNEL_INBOX`]. Abecedu drží `reminder_log` (G2b) —
    /// upomienky výdavkov používajú tú istú abecedu, žiadna druhá (D-37).
    pub channel: Option<String>,
}

/// **`POST /m/finance/books/{b}/expense-reminders/run`** — beh nad čakajúcimi
/// výdavkami knihy pre jeden deň. HTTP 200 aj vtedy, keď zlyhá **jedna**
/// položka: report nesie chyby vedľa výsledkov (AC3: jedna zlá položka
/// nezruší ostatné — presne ten istý tvar ako fakturačný beh).
///
/// Telo sa číta `CodedJson` (WI 149): preklep v kľúči musí mať strojový kód
/// `unknown_field`, nie prekladateľnú vetu axumu v plain texti (D-68).
pub async fn run_expense_reminders(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    CodedJson(body): CodedJson<RunBody>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    // AC4: manažér knihy; nečlen 404 `book_not_found` (fail-closed),
    // člen bez role 403 `not_manager` — rovnaká brána ako `reminders/run`.
    require_manager(&store, &book_id, &who.account, "expense_reminders_run")?;

    // Kanál: abeceda je uzatvorená a zdieľaná s fakturačnými upomienkami
    // (žiadna druhá abeceda, D-37).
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
    // po hodinách), tvar overí `finance_dom::Date`, budúcnosť odmietame —
    // rovnaké kódy ako fakturačný beh (D-37: rovnaká chyba, jedno meno).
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
                "reference '{reference}' je v budúcnosti — uzol nesmie upomínať schválenie, \
                 ktoré ešte nenastalo, a riadok s generated_on v budúcnosti by klamal audit \
                 o čase upomienky"
            ),
            "reminder_reference_future",
        ));
    }

    // Doménové chyby idú cez `reject`: `expense_policy_invalid` je už v
    // `REJECT_CODES` (409), neznáma doménova veta padne na 422 `rejected`
    // — nie na 500, lebo uzol nepochopil stav knihy, nie sám seba
    // (rovnaký argument ako `rest_reminders::run_reminders`).
    let run = expense_reminder_log::run_for_day(
        store.read_conn(),
        &book_id,
        &reference,
        channel,
        now_secs() as i64,
    )
    .map_err(|e| reject(&sql_err(e)))?;

    let outcome = |o: &ExpenseReminderOutcome| {
        json!({
            "expense_id": o.expense_id,
            "generated_on": o.generated_on,
            "channel": o.channel,
            "message_hash": o.message_hash,
            // D-68: minor units ako reťazec, nikdy JSON číslo (D-35).
            "amount_minor": o.amount_minor.to_string(),
            "currency": o.currency,
        })
    };
    let generated: Vec<Value> = run.generated.iter().map(outcome).collect();
    let already: Vec<Value> = run.already_present.iter().map(outcome).collect();
    let errors: Vec<Value> = run
        .errors
        .iter()
        .map(|(expense_id, error)| {
            // Rovnaká poistka ako `rest_reminders::run_reminders` (D-127,
            // pozn. 1 verdiktu #4456): `reject_detail` ponechá hlavičku
            // menovitého kódu a nahradí telo schéme zodpovedajúcim fallbackom.
            json!({
                "expense_id": expense_id,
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