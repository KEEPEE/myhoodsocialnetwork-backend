//! **F18h rez 3 (WI 59 / MYHSN-83):** REST čítacia cesta plánov a spúšť
//! scheduleru.
//!
//! # Prečo sken logu, nie tabuľka
//! Plán nemá projekčnú tabuľku (rez 2: žiadne V14, D-100 — plán je fakt
//! logu). Čítacia cesta teda skenuje ledger kanál `fin:<book_id>` tou
//! istou autoritou, čo `rebuild_projection` — `plans::scan_active_plans`.
//! Inšpirácia vzorom read view (MR !101 `current_budgets`): sken +
//! posledný fakt vyhráva; **kópia** to nie je, čítací model plánov má
//! vlastnú semantiku tombstonu (`plan_delete`).
//!
//! # Stránkovanie: row-value keyset, nikdy `OFFSET`
//! Kľúč je `(created_seq, plan_id)` — `created_seq` je `node_seq` záznamu
//! `plan_create` v kanáli (D-25: poradie pečiatkuje uzol). Kurzor
//! `after_seq`/`after_id` posúja hranicu a filter je porovnanie **dvojice**
//! `(seq, id) > (?, ?)`, nie `OFFSET`: stránka sa správa rovnako pri
//! ľubovoľnej veľkosti logu a odpoved má strop + `has_more` (WI 65).
//!
//! # Zlý filter má konkrétny kód
//! Každé neplatné zadanie (filter nie UUID, kurzor nie číslo, limit nie
//! číslo, dátum mimo kalendára) vracia `400`/`422` **s menovaným kódom** —
//! nikdy fallback `rejected` z `reject()`: tie kódy nemajú čo mapovať,
//! lebo nevznikajú v bráne operácie, ale pri parsovaní dopytu.
//!
//! # Spúšť scheduleru: POST, nie časovač
//! Zadanie rezu 3 zakazuje časovač v procese. Scheduler je funkcia
//! (`plans::run_due`) a routa je jej **jediný** vstupeň: operátor na dev
//! node ju volá z cronu. Právo spustiť = právo spravovať plány
//! (`role_allows(role, "plan_create")` — tá istá matica ako pri
//! `plan_create`); Čitateľ ani Účtovník scheduler nespustí.
//!
//! # Zápisová cesta (WI 337) — prečo PUT na kolekcii, nie na `/{id}`
//! `plan_create` **nesie `plan_id` v `data`** (`plans::validate_shape` →
//! `req_uuid`): na WS ceste ho volajúci posiela sám a uzol ho nikde
//! negeneruje (na rozdiel od `payee_create`, kde ID dáva uzol). REST telo
//! preto mapuje na payload opu **1:1** (D-37 — druhá definícia tvaru na
//! HTTP vrstve je zakázaná) a `plan_id` je pole tela, nie cesta. Existujúci
//! GET je navyše **len kolekciový** — item cesta `GET …/plans/{id}`
//! neexistuje, takže `PUT …/plans/{id}` by deklaroval item zdroj, ktorý sa
//! nedá prečítať (rovnaký argument ako pri `payees/{p}`, kde item GET tiež
//! nie je). `DELETE …/plans/{id}` naopak je: payload `plan_delete` je práve
//! `{plan_id}`, parameter cesty mapuje 1:1 na celé `data` a telo DELETE
//! nepotrebuje (rovnaký vzor ako `DELETE …/payees/{p}`). Práva rozhodujú
//! **tá istá matica** ako pri WS bráne (`role_allows`, owner/manager) —
//! handler predkontrolou `require_manager` vráti neverejníkovi 404
//! `book_not_found` a členovi bez práva 403 `not_manager`; `plans::gate` v
//! `submit_core` to istý pravidlo znova v transakcii (D-37: REST ani WS sa
//! nemôžu rozísť).
//!
//! # Spúšťanie zostáva serverom riadené (WI 176)
//! Zápisová routa **nenabúrava scheduler**: `plan_create` je metadáta v
//! logu, termín vznikne len `run_due` (jediný vstupeň je `POST …/plans/run`
//! alebo cron operátora). Telo PUT preto nepozná žiadny kľúč `run_now` a
//! podobné — `deny_unknown_fields` padne hlasne na 422 `unknown_field`
//! (merané testom `wi337_run_now_nepozna_kluc_422_unknown_field_a_beh_sa_nespusti`;
//! fixtúru tu **nedržíme**: text neznámeho kľúča mení cudzia MR 130!209,
//! držíme len status a kód — rozhodnutie zhodné s WI 336).

use super::accounts;
use super::error_envelope::LIMIT_MUSI_BYT_CISLO;
use super::plans::{self, PlanEntry};
use super::rest_accounts::{submit, CodedJson};
use super::{
    caller, db_err, is_uuid, lock, now_secs, require_manager, ApiError, ModuleRouterState,
};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use rusqlite::params;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::HashMap;

/// Strop stránky — tá istá hodnota ako pri zozname transakcií (WI 65):
/// stránka bez stropu je nedokončená funkcia.
const STROP: i64 = 500;

/// Query čítacej cesty. **Všetky polia sú `String` a parsujú sa ručne:**
/// deserializačná chyba axumu vracia 400 bez kódu, a karta vyžaduje, aby
/// zlý filter dostal konkrétny kód, nie fallback.
#[derive(Debug, Default, Deserialize)]
pub struct PlansQuery {
    #[serde(default)]
    after_seq: Option<String>,
    #[serde(default)]
    after_id: Option<String>,
    #[serde(default)]
    limit: Option<String>,
    #[serde(default)]
    account_id: Option<String>,
}

/// `GET /m/finance/books/{b}/plans` — aktívne plány knihy (tombstone
/// `plan_delete` neviditeľný), row-value keyset `(created_seq, plan_id)`,
/// strop + `has_more`.
pub async fn list_plans(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Query(q): Query<PlansQuery>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    super::require_member(&store, &book_id, &who.account)?;

    // zlý filter = konkrétny kód (nie 422 `rejected` fallback)
    if let Some(acc) = q.account_id.as_deref() {
        if !is_uuid(acc) {
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                "account_id filter musí byť UUID",
                "account_id_format",
            ));
        }
    }
    let after_seq: i64 = match q.after_seq.as_deref() {
        Some(s) => s
            .parse()
            .map_err(|_| ApiError::coded(
                StatusCode::BAD_REQUEST,
                "after_seq musí byť číslo (node_seq posledného riadku)",
                "invalid_cursor",
            ))?,
        None => -1,
    };
    let after_id = q.after_id.as_deref().unwrap_or_default();
    let limit: i64 = match q.limit.as_deref() {
        Some(s) => s
            .parse()
            .map_err(|_| ApiError::coded(
                StatusCode::BAD_REQUEST,
                LIMIT_MUSI_BYT_CISLO,
                "invalid_limit",
            ))?,
        None => 100,
    }
    .clamp(1, STROP);

    let scanned = plans::scan_active_plans(&store, &book_id).map_err(super::store_err)?;
    // **WI 431 N2 (rez 3 — druhý výskyt defektu):** mierky všetkých účtov
    // knihy načítame **jedným dopytom** do mapy, nie per-položkovým
    // volaním `account_scale_opt` v slučke — pri stropi `STROP` to bolo až
    // 500 point-query dopytov na jednu odpoveď (ten istý vzorec, čo
    // MR 130!259 odstránil v `list_stocks`). Mapa je len čítací cache
    // riadkov účtu: účet, ktorý v tabuľke nie je, nie je ani v mape a
    // row dostane `null` mierku (WI 408: mierku nevynájame, D-35/D-75);
    // chyba SQL naopak padá hlasne na 500 cez `db_err` — nikdy sa
    // netvári ako chýbajúca mierka.
    let scales: HashMap<String, u8> = {
        let conn = store.read_conn();
        let mut stmt = conn
            .prepare("SELECT account_id, currency_scale FROM fin_account WHERE book_id = ?1")
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![book_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u8))
            })
            .map_err(db_err)?;
        rows.collect::<Result<HashMap<String, u8>, _>>().map_err(db_err)?
    };
    // row-value keyset: porovnávame **dvojicu**, nie stĺpec — rovnaké
    // sémantiky ako SQL `(a, b) > (?, ?)` pri zozname transakcií.
    let mut items: Vec<Value> = Vec::new();
    let mut has_more = false;
    for e in scanned {
        if let Some(acc) = q.account_id.as_deref() {
            if e.account_id != acc {
                continue;
            }
        }
        if (e.created_seq as i64, e.plan_id.as_str()) <= (after_seq, after_id) {
            continue;
        }
        if (items.len() as i64) >= limit {
            has_more = true;
            break;
        }
        // **WI 408:** mierku čítame z riadka účtu, nie z plánu — plán ju
        // nenosí (D-100: žiadna projekčná tabuľka) a `fin_account` je
        // jediné miesto, kde je mierka fakt. `None` je platný výsledok
        // (účet už v tabuľke nie je) a row z neho dostane `null`, nie
        // vymyslenú škálu; SQL chyba naopak padá hlasne, lebo bez
        // databázy nie je čo zmierniť. **WI 431 N2:** riadok účtu sa
        // čítal per-položka, teraz raz pred slučkou — lookup v mape má
        // tú istú semantiku ako `.optional()` v `account_scale_opt`:
        // účet mimo tabuľky nie je v mape, a teda `None`.
        let scale = scales.get(&e.account_id).copied();
        items.push(entry_json(&e, scale));
    }
    Ok(Json(json!({
        "items": items,
        "count": items.len(),
        "limit": limit,
        "has_more": has_more,
    })))
}

/// Row čítacieho pohľadu na drôt. Suma ide **reťazec** (kanonický
/// desatinný text plánu, D-68: nikdy JSON číslo); mierku nesie účet,
/// ktorému plán meria — ten si klient overí cez `account_id`.
///
/// **WI 408, krok 1 (rozhodnutie riaditeľa #4837):** k tomu **aditívne**
/// pribudnú `amount_minor` (reťazec v najmenších jednotkách) a
/// `currency_scale` (mierka toho účtu). Kľúč `amount` **ostáva** a nemení
/// hodnotu — žiadna migrácia, žiadne prepínanie FE, nič sa nemaže.
/// `scale` tu nie je `conn`: plány nemajú projekčnú tabuľku ani stĺpec
/// mierky (rez 2, D-100), takže mierku číta **volajúci** z riadka účtu
/// ([`accounts::account_scale_opt`] v `list_plans`) — handler ju má kde
/// previesť na error cestu a row zostáva infallible.
fn entry_json(e: &PlanEntry, scale: Option<u8>) -> Value {
    let (amount_minor, currency_scale) = minor_units_pair(e, scale);
    json!({
        "plan_id": e.plan_id,
        "account_id": e.account_id,
        "amount": e.amount,
        // **aditívne (WI 408):** `amount` vyššie je stále kanonický text a
        // stále autoritatívna hodnota; tieto dva kľúče sú odvodený doplnok.
        "amount_minor": amount_minor,
        "currency_scale": currency_scale,
        "currency": e.currency,
        "note": e.note,
        "frequency": e.frequency,
        "weekday": e.weekday,
        "day_of_month": e.day_of_month,
        "month": e.month,
        "created_seq": e.created_seq,
        "created_ts": e.created_ts,
        "created_by": e.created_by,
    })
}

/// Dva aditívne kľúče WI 408: suma v najmenších jednotkách a mierka, ktorá
/// k nim patrí. Vracajú sa **spolu**, alebo ani jeden — `2000` bez mierky
/// je číslo bez významu a mierka bez sumy je odpoveď na otázku, ktorú nik
/// nepoložil.
///
/// Mierku **neurčujeme sami**: prichádza z riadka účtu, ktorému plán meria
/// ([`accounts::account_scale_opt`] v `list_plans`). Tichá `2` by bola
/// číslo vymyslené uzlom, nie fakt o mene — presne ten defekt držia D-35 a
/// D-75 (tichá dvojka preto v strome existuje jedine ako pomenovaná replay
/// vetva `resolve_currency_scale_accepted`, nie ako defaultka čítania).
/// Sumu prekladá **doménový** parser
/// [`finance_dom::Money::from_decimal_rounded`] cez tú istú
/// [`accounts::domain_currency`] ako write-cesta — uzol si nevynáša vlastný
/// parser desatinného textu (D-37) a `rust_decimal` jeho závislosťou nie
/// je; text na `Decimal` preto nosí doménový prísny parser `rate_from_text`
/// (ten istý, čo volá `fx_minor_units`).
///
/// **Prečo `null`, keď mierku nevieme zistiť — a prečo nie chybu:** účet
/// môže z tabuľky zmiznúť až po zápise plánu (tvrdé `DELETE FROM
/// fin_account` robí maze knihy aj `.mmb` import) a čítací pohľad plánov
/// nesmie zlyhať na histórii, ktorú log už raz prijal — tú istú invariantu
/// drží [`PlanEntry::from_op`], ktorý neplatný záznam preskočí namiesto
/// pádu. Chybová cesta by z jedného takého plánu urobila chybu pre **celý
/// výpis** inak platnej knihy, hoci `amount` v ňom stále je a FE ho číta
/// bez zmeny. `null` hovorí presnú pravdu: minor tvar tu nie je
/// odvodeniteľný a klient si mierku overí sám cez `account_id` — tá istá
/// veta, akou sa riadi `account_scale_opt` pri rebuildu a obnove z archívu.
/// (SQL chyba dátový prípad nie je — tú volajúci mapuje na `store_err`,
/// lebo bez funkčnej databázy nie je čo zmierniť.)
fn minor_units_pair(e: &PlanEntry, scale: Option<u8>) -> (Value, Value) {
    let scale = match scale {
        Some(s) => s,
        // účet v tejto databáze nie je — mierku nevynájame (D-35/D-75)
        None => return (Value::Null, Value::Null),
    };
    let (currency, decimal) = match (
        accounts::domain_currency(&e.currency, scale),
        finance_dom::rate_from_text(&e.amount),
    ) {
        (Ok(c), Ok(d)) => (c, d),
        // sumu, ktorú doména neprečíta, ani menu so škálou mimo D-35
        // neprekladáme vlastnou aritmetikou a nedomýšľame
        _ => return (Value::Null, Value::Null),
    };
    match finance_dom::Money::from_decimal_rounded(decimal, &currency) {
        // minor units idú **reťazec** (D-35): JSON číslo by pri škálách
        // 5..8 prešlo cez IEEE-754 a vrátilo sumu, ktorá nesedí
        Ok(m) => (json!(m.amount_minor.to_string()), json!(u64::from(scale))),
        // i64 minor units by pretiekli — povie to doména a my nič
        // nevynásobujeme naslepo; row ostane bez tvrdenia
        Err(_) => (Value::Null, Value::Null),
    }
}

/// Telo spustenia scheduleru. **`reference` NIE je vstup živej cesty**
/// (WI 59, blocker 1 z review #2269): kotva je na REST **vždy dnešok
/// uzla**. Klientom dodaná minulosť + `horizon_days` až 366 by z plánu
/// vygenerovala celý rok MINULÝCH transakciá — tichý backfill, ktorý
/// `run_due` výslovne zakazuje (termíny minulosti sa nedotvárajú).
/// Prítomnosť `reference` v tele preto odmietame hlasne `400
/// invalid_reference` — tiché ignorovanie by klamalo klienta, ktorý si
/// myslel, že kotvu poslal. Deterministický kotvový dátum (testy) nosí
/// **interné** volanie [`plans::run_due`], nie API.
/// `horizon_days` určuje, koľko dní dopredu sa generujú termíny
/// (default 31 — denný cron s týždňovou rezervou neprešvihnú termín).
#[derive(Debug, Default, Deserialize)]
pub struct RunBody {
    #[serde(default)]
    reference: Option<String>,
    #[serde(default)]
    horizon_days: Option<i64>,
}

/// `POST /m/finance/books/{b}/plans/run` — spusti scheduler pre knihu.
/// Idempotentné: opakovanie behu nevytvorí duplikát (derivovaný `op_id` +
/// `fin_applied_op`, plány v reporte ako `already_applied`).
///
/// **Kto je `by` generovaných termínov (nit z review #2269):** `run_plans`
/// podpisuje termíny **autorom `plan_create`** (`created_by` z logu —
/// F14c: uzol podpisuje kanál operačným kľúčom, konanie nesie `by`
/// autora plánu), NIE účtom, ktorý scheduler spustil. Spúšťač je
/// operátor: jeho konaním je *spustenie behu*, nie vlastnenie peňažného
/// faktov. Odpoveď to hovorí strojovo v `signed_by`.
///
/// **Kódy `invalid_reference` nie sú v `REJECT_CODES`:** nevznikajú z
/// brány operácie cez reject obálku (`reject()`), ale z parsovania tela
/// dopytu — priamo `ApiError::coded`, tá istá abeceda ako `invalid_cursor`
/// / `invalid_limit` / `account_id_format`, ktoré v tabuľke tiež nie sú.
/// `plan_currency` v tabuľke **je** (z !107, brána `plan_create`);
/// menová nezhoda v behu scheduleru ide do `errors[]` 200 reportu, nie
/// cez reject obálku, a jej reťazec začína kódom `plan_currency:`.
pub async fn run_plans(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Json(body): Json<RunBody>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    // právo spustiť = právo spravovať plány (tá istá matica rolí)
    require_manager(&store, &book_id, &who.account, "plan_create")?;
    let limits = st.modules.limits(&store, super::FIN_ID);
    // zámok **nesmie** stáť cez `run_due`: generovanie si lockne samo a
    // držaný zámok by zablokoval write-cestu (deadlock proti sebe samému).
    drop(store);

    // **WI 59 — blocker 1 z review #2269:** referencia nie je klientom
    // riadený parameter. Na živej ceste je kotva VŽDY dnešok uzla;
    // `reference` z tela odmietame `400 invalid_reference`. Minulá
    // referencia + horizont 366 by znamenali tichý backfill celého roka
    // minulých transakcií — presne to, čo `run_due` zakazuje.
    if body.reference.is_some() {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "reference z tela sa neprijíma — na živej ceste je referencia vždy dnesok uzla (dotváranie minulých termínov zakázané)",
            "invalid_reference",
        ));
    }
    let reference = finance_dom::Date::from_iso(&super::rest_accounts::iso_from_secs(
        now_secs() as i64,
    ))
    .expect("vlastny iso_from_secs produkuje platny datum");
    let horizon_days = body.horizon_days.unwrap_or(31).clamp(1, 366);
    let until = finance_dom::add_days(reference, horizon_days)
        .map_err(|_| ApiError::coded(
            StatusCode::BAD_REQUEST,
            "horizon mimo kalendara 0..=9999",
            "invalid_reference",
        ))?;

    let report = plans::run_due(&st.store, &limits, &book_id, reference, until)
        .map_err(super::store_err)?;
    let errors: Vec<Value> = report
        .errors
        .iter()
        .map(|(plan_id, reason)| json!({ "plan_id": plan_id, "error": reason }))
        .collect();
    Ok(Json(json!({
        "reference": reference.to_iso(),
        "until": until.to_iso(),
        "plans": report.plans,
        "generated": report.generated,
        "already_applied": report.already_applied,
        // nit z review #2269: generované termíny podpisuje autor
        // `plan_create`, nie spúšťač behu — odpoveď to hovorí strojovo
        "signed_by": "plan_create_author",
        "errors": errors,
    })))
}

// ============================================================================
// Zápisová cesta (WI 337) — tenká REST brána nad existujúcimi opmi
// `plan_create` / `plan_delete` (WI 59 rez 2). Žiadny nový op, žiadna
// migrácia, žiadna perzistencia tu: každá mutácia ide cez `submit` =
// append + `parse_op` Live + `gate_op` + `apply_op` v jednej SQLite
// transakcii (D-35/D-37). `plan_update` neexistuje (PLAN_OP_TYPES sú práve
// dva) — úprava plánu nie je predmetom tejto karty.
// ============================================================================

/// Telo `PUT /m/finance/books/{b}/plans` — mapuje na `data` operácie
/// `plan_create` **1:1** (D-37: REST netvorí druhú definíciu tvaru; tvar
/// `plan_id`/`account_id` (UUID), frekvenciu a jej ukotvenie, kanonickú
/// sumu a menu strážia `plans::validate_shape` a `plans::gate`, nie DTO).
///
/// `plan_id` je **kľúč, ktorého vlastníka volí klient** — presne tak, ako
/// to vyžaduje `validate_shape` (`req_uuid(data, "plan_id")`) na WS ceste.
/// Uzol ho negeneruje: druhý `PUT` s tým istým `plan_id` plán **prepíše**
/// (čítací pohľad: posledný fakt na `plan_id` vyhráva, `scan_active_plans`),
/// nezaloží druhý — a to je presne PUT-sémantika idempotencie podľa cieľa.
///
/// `deny_unknown_fields` nie je dekorácia (WI 149, D-64): preklep v kľúči
/// by inak znamenal 200 a presvedčenie klienta, že plán uložil. Je to aj
/// **hranica WI 176**: kľúč `run_now` (alebo čokoľvek, čo by vynucovalo
/// beh) tu nie je a padne na 422 `unknown_field` — spúšťanie zostáva
/// serverom riadené (`POST …/plans/run`, cron operátora).
///
/// `expected_version` tu **nie je**: plán nemá materializovaný riadok
/// s verziou (`apply` je no-op, D-100), takže prijať kľúč, ktorý nik
/// neporovnáva, by tvrdilo optimistickú kontrolu, ktorá neexistuje
/// (rozhodnutie #1730, precedent `category_rename` / WI 336).
///
/// Peniaze: `amount` je **kanonický desatinný text** (tá istá definícia
/// ako `txn_create`, D-35 — nikdy JSON číslo / `f64`, D-68). Mierku
/// neurčuje telo ani tichá `2` — brána ju vynucuje voči `currency_scale`
/// **účtu** (D-74/D-75) a kontroluje **identitu meny** plánu vs. účtu
/// (`plan_currency`, blocker M2 z !88).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanPutBody {
    /// UUID plánu — kľúč, volí ho klient (vyžaduje ho `validate_shape`).
    pub plan_id: String,
    /// UUID účtu, ktorému plán meria — existencia + mena v bráne.
    pub account_id: String,
    /// `daily` | `weekly` | `monthly` | `yearly` (abeceda logu).
    pub frequency: String,
    /// Ukotvenie pre `weekly` (monday..sunday, lowercase).
    #[serde(default)]
    pub weekday: Option<String>,
    /// Ukotvenie pre `monthly`/`yearly` (1..=31).
    #[serde(default)]
    pub day_of_month: Option<i64>,
    /// Ukotvenie pre `yearly` (1..=12).
    #[serde(default)]
    pub month: Option<i64>,
    /// Suma hlavnej jednotky ako kanonický desatinný text (D-68).
    pub amount: String,
    /// Musí sa rovnať **mene účtu** — inak brána hlasno `plan_currency`
    /// (D-35: transakcia dedí menu účtu, plán nesmie mieriť na iný
    /// „jazyk peňazí“).
    pub currency: String,
    /// Voľná poznámka ≤ 500 znakov (stráž `validate_shape`). Pri PUT platí
    /// absencia = **bez poznámky** (celý plán sa nahrádza, nie patchuje).
    #[serde(default)]
    pub note: Option<String>,
}

/// `PUT /m/finance/books/{b}/plans` — založí **alebo prepíše** plán
/// (kľúčovaný `plan_id`, ktorý nesie operácia; posledný fakt na `plan_id`
/// vyhráva v čítacom pohľade).
///
/// Status je **200** aj pri prvom zápise: uzol nedokáže bez ďalšieho
/// čítania a bez súbežnej istoty rozlíšiť „zakladám“ od „prepíšem“ (log je
/// append-only a `plan_delete` medzi dvomi `plan_create` je legálna
/// sekvencia) — 201 by tvrdilo vec, ktorú uzol nepozná (rovnaké
/// rozhodnutie ako WI 336). Ack je `{op_id, seq, record_hash}`; plány si
/// klient prečíta `GET …/plans`.
pub async fn put_plan(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    CodedJson(req): CodedJson<PlanPutBody>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    // neverejník → 404 `book_not_found` (kniha pre neho neexistuje, D-36);
    // accountant/member/reader → 403 `not_manager` (matica `role_allows`,
    // ten istý kód ako WS brána `plans::gate`, D-37)
    require_manager(&store, &book_id, &who.account, "plan_create")?;
    drop(store);
    let mut data = Map::new();
    data.insert("plan_id".into(), json!(req.plan_id));
    data.insert("account_id".into(), json!(req.account_id));
    data.insert("frequency".into(), json!(req.frequency));
    if let Some(v) = req.weekday {
        data.insert("weekday".into(), json!(v));
    }
    if let Some(v) = req.day_of_month {
        data.insert("day_of_month".into(), json!(v));
    }
    if let Some(v) = req.month {
        data.insert("month".into(), json!(v));
    }
    data.insert("amount".into(), json!(req.amount));
    data.insert("currency".into(), json!(req.currency));
    if let Some(v) = req.note {
        data.insert("note".into(), json!(v));
    }
    // `expected_version` = `None`: operácia ho nad plánom nikde nečíta
    // (D-74 — nečítaný parameter by tvrdil kontrolu, ktorá neexistuje).
    Ok(Json(submit(
        &st,
        &book_id,
        &who,
        "plan_create",
        Value::Object(data),
        None,
    )?))
}

/// `DELETE /m/finance/books/{b}/plans/{id}` — odvolá plán (operácia
/// `plan_delete`, `apply` no-op; čítací pohľad ho od tohto faktu už
/// neukáže — D-09 tombstone, história zostáva v logu, nie hard delete).
///
/// `plan_id` berieme z **cesty**: payload `plan_delete` je práve
/// `{plan_id}`, takže parameter mapuje 1:1 na celé `data` a dve pravdy o
/// tom, ktorý plán sa maže, nevznikajú (rovnaký argument ako
/// `DELETE …/payees/{p}`). Opakovaný DELETE je idempotentný tombstone —
/// brána existenciu plánu nestráži (`plan_delete` na neznámy `plan_id` je
/// platná operácia) a pohľad ostáva prázdny.
pub async fn delete_plan(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, plan_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_manager(&store, &book_id, &who.account, "plan_delete")?;
    drop(store);
    let mut data = Map::new();
    data.insert("plan_id".into(), json!(plan_id));
    Ok(Json(submit(
        &st,
        &book_id,
        &who,
        "plan_delete",
        Value::Object(data),
        None,
    )?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(amount: &str, currency: &str) -> PlanEntry {
        PlanEntry {
            plan_id: "f4a4f4a4-f4a4-4f4a-8f4a-f4a4f4a4f409".into(),
            account_id: "e5b5b5b5-b5b5-4b5b-8b5b-b5b5b5b5b509".into(),
            amount: amount.into(),
            currency: currency.into(),
            note: None,
            frequency: "monthly".into(),
            weekday: None,
            day_of_month: Some(31),
            month: None,
            created_seq: 7,
            created_ts: 1_700_000_000,
            created_by: "00".into(),
        }
    }

    /// **WI 408 — čo robíme, keď `account_scale_opt` vráti `None`:**
    /// aditívne kľúče idú na `null`, **mierku nedomýšľame** (D-35/D-75:
    /// tichá `2` je vymyslené číslo, nie fakt) a row ani výpis nepadá —
    /// rovnaká invarianta ako `PlanEntry::from_op`, ktoré históriu
    /// preskočí namiesto zrútenia celého čítania. Kľúče **zostávajú
    /// prítomné**, aby sa množina kľúčov nemeňila podľa dátového prípadu
    /// (fixtúra `plans_list.json` pinuje kľúče, nie ich prítomnosť).
    #[test]
    fn row_bez_mierky_nedomysla_skalu_a_nepadne() {
        let row = entry_json(&entry("20.00", "EUR"), None);
        assert_eq!(row["amount"], json!("20.00"), "aditivita: `amount` ostáva");
        assert_eq!(row["amount_minor"], Value::Null, "bez mierky nič netvrdíme: {row}");
        assert_eq!(row["currency_scale"], Value::Null, "mierku nevynájame: {row}");
        let obj = row.as_object().expect("row je objekt");
        let klice = obj.keys().cloned().collect::<Vec<_>>();
        assert!(
            obj.contains_key("amount_minor") && obj.contains_key("currency_scale"),
            "kľúče sú prítomné, len bez hodnoty: {klice:?}"
        );
    }

    /// Mierka 0 a 3 v unit rovine (na drôte to isté meria
    /// `plans_list_aditivne_minor_jednotky_d35`): `currency_scale` je
    /// mierka účtu a `amount_minor` je doménový preklad pri nej.
    #[test]
    fn row_s_mierkou_0_a_3_preklada_domena() {
        let row = entry_json(&entry("20", "JPY"), Some(0));
        assert_eq!(row["amount_minor"], json!("20"), "JPY @ 0: {row}");
        assert_eq!(row["currency_scale"], json!(0), "mierka účtu, nie 2: {row}");
        let row = entry_json(&entry("20.000", "KWD"), Some(3));
        assert_eq!(row["amount_minor"], json!("20000"), "KWD @ 3: {row}");
        assert_eq!(row["currency_scale"], json!(3), "mierka účtu, nie 2: {row}");
        assert!(row["amount_minor"].is_string(), "minor jednotky sú reťazec (D-35): {row}");
    }

    /// **Druhá vetva, ktorá vracia `(Null, Null)`: sumu, ktorú doména
    /// neprečíta, neprekladáme vlastnou aritmetikou.** Voľba vstupu nie je
    /// domnienka — je zmeraná: `rate_from_text` odmietne `"abc"`,
    /// `"20,,00"`, `""` aj `"+20.00"` (`NotCanonical`/`Empty`), ale to
    /// všetko zamietne aj stráž tvaru sumy v logu (`is_canonical_decimal`
    /// pri `plan_create`), takže na živej ceste k tejto vetve vôbec
    /// nedôjdu. Dosiahnuteľná je inou cestou a tá je predmetom testu:
    /// `is_canonical_decimal` **nemá strop na dĺžku čísla**, doména áno —
    /// 36-miestna suma padne na `OutOfRange`. Presne taká suma môže ležať
    /// v logu, ktorý uzol raz prijal.
    #[test]
    fn row_s_sumou_mimo_rozsahu_domeny_nema_minor_klice_spolu() {
        let amount = "999999999999999999999999999999999999.00";
        // premise, nie predpoklad: doména sumu neprečíta A stráž logu ju
        // púšťa — teda je to dátový prípad živého čítacieho pohľadu
        assert!(
            finance_dom::rate_from_text(amount).is_err(),
            "premise: `rate_from_text` musí sumu odmietnuť, inak test nemeria túto vetvu"
        );
        assert!(
            super::super::is_canonical_decimal(amount),
            "premise: stráž `plan_create` sumu púšťa — preto je dosiahnuteľná v logu"
        );

        let row = entry_json(&entry(amount, "EUR"), Some(2));
        assert_eq!(
            row["amount"],
            json!(amount),
            "aditivita: `amount` ostáva nedotknutý, aj nepreložiteľný: {row}"
        );
        assert_eq!(
            row["amount_minor"],
            Value::Null,
            "doména neprečítala sumu → nič netvrdíme: {row}"
        );
        assert_eq!(
            row["currency_scale"],
            Value::Null,
            "mierka sa nedáva bez sumy — kľúče idú spolu: {row}"
        );
        let obj = row.as_object().expect("row je objekt");
        let klice = obj.keys().cloned().collect::<Vec<_>>();
        assert!(
            obj.contains_key("amount_minor") && obj.contains_key("currency_scale"),
            "kľúče sú prítomné, len bez hodnoty: {klice:?}"
        );
    }

    /// **Tretia vetva, ktorá vracia `(Null, Null)`: pretáčanie i64 minor
    /// units.** Hranica je zmeraná, nie odhadnutá: `92233720368547758.07`
    /// pri mierke 2 je presne `i64::MAX` minor units (9223372036854775807)
    /// a doména ju vráti; `…08` už je `FinanceError::Overflow`. Test pinuje
    /// **obe** strany, aby nemohol prejsť implementáciou, ktorá maže aj
    /// platné hodnoty — a aby premise testu bola skutočne vetva 3: obe
    /// sumy musia prejsť `rate_from_text` (inak by test meral vetvu 2).
    #[test]
    fn row_s_pretacenim_i64_nema_minor_klice_spolu() {
        let ok = "92233720368547758.07";
        let over = "92233720368547758.08";
        assert!(
            finance_dom::rate_from_text(ok).is_ok() && finance_dom::rate_from_text(over).is_ok(),
            "premise: obe sumy musia prejsť `rate_from_text`, inak test nemeria pretáčanie"
        );

        // spodná strana hranice: platná hodnota sa na drôt dostane celá
        let row = entry_json(&entry(ok, "EUR"), Some(2));
        assert_eq!(
            row["amount_minor"],
            json!("9223372036854775807"),
            "i64::MAX minor units je ešte platný preklad: {row}"
        );
        assert_eq!(row["currency_scale"], json!(2), "mierka účtu: {row}");

        // horná strana: i64 by pretiekol → žiadne tvrdenie, a to isté platí
        // o mierke — kľúče sa nedávajú polovične
        let row = entry_json(&entry(over, "EUR"), Some(2));
        assert_eq!(row["amount"], json!(over), "aditivita: `amount` ostáva: {row}");
        assert_eq!(
            row["amount_minor"],
            Value::Null,
            "pretáčanie i64 je chyba domény, nie dôvod hádať: {row}"
        );
        assert_eq!(
            row["currency_scale"],
            Value::Null,
            "bez sumy nedávame ani mierku — kľúče idú spolu: {row}"
        );
        let obj = row.as_object().expect("row je objekt");
        let klice = obj.keys().cloned().collect::<Vec<_>>();
        assert!(
            obj.contains_key("amount_minor") && obj.contains_key("currency_scale"),
            "kľúče sú prítomné, len bez hodnoty: {klice:?}"
        );
    }

    /// **Stráž WI 431 N2 (rez 3):** čítacia cesta plánu nesmie volať
    /// mierku per-položka. Karta 431 počítala defekt dvakrát — `list_stocks`
    /// (odstránený MR 130!259) a `list_plans` s `account_scale_opt` na
    /// položku; pri stropi 500 až 500 point-query dopytov na jednu
    /// odpoveď. Stráž číta zdroj modulu z disku (rovnaký vzor ako
    /// `straz_list_stocks_je_jeden_dopyt_a_nie_1_plus_n` v
    /// `rest_stocks.rs`): v tele list ruty nesmie byť volanie
    /// `account_scale_opt(` a dopyt na tabuľku účtov tam musí byť práve
    /// raz — jeden `SELECT` vráti všetky mierky naraz.
    #[test]
    fn straz_list_plans_nevola_mierku_per_polozka_a_ma_jeden_dopyt() {
        let zdroj = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/modules/finance/rest_plans.rs");
        let text = std::fs::read_to_string(&zdroj)
            .unwrap_or_else(|e| panic!("stráž nevie čítať {}: {e}", zdroj.display()));
        let at = text
            .find("pub async fn list_plans(")
            .expect("routa `list_plans` musí existovať");
        let rest = &text[at..];
        // telo končí prvým `}` na stĺpci 0 — vnútri handlera nič taký nie je
        let telo = &rest[..rest.find("\n}\n").expect("koniec funkcie `list_plans`)")];
        assert!(
            !telo.contains("account_scale_opt("),
            "`list_plans` nesmie volať mierku per-položku — 1 + N dopytov je \
             defekt WI 431 N2 (druhý výskyt); mierky nosí jeden dopyt pred slučkou"
        );
        assert_eq!(
            telo.matches("FROM fin_account").count(),
            1,
            "listová cesta plánu musí mať práve jeden dopyt na tabuľku účtov \
             (mapa mieriek), nie 1 + N (WI 431 N2)"
        );
    }
}
