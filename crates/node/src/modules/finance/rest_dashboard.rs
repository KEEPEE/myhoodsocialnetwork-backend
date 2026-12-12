//! REST čítacia cesta dashboardu (F18m **rez 1**, MYHSN-88 / WI 64).
//!
//! # Prečo len projekcie (karta to zakazuje inak)
//! Karta: *„dashboard číta iba projekciu a agregácie, žiadny dotaz na surový
//! log v žiadnej ceste, ktorá sa meria."* Tento súbor preto siaha **len** na
//! materializované projekcie `fin_transaction`, `fin_account`, `fin_category`.
//! Rozpočty (WI 61) sa zámerne **nematerializujú** — ich čítací pohľad je
//! sken logu (`rest_budgets`), a ten sem nepatrí: dashboard by si ním privolal
//! surový log do meranej cesty. Rozpočty na dashboarde sú vecou ďalšieho rezu
//! a materializácie, nie tunelovania do logu.
//!
//! # Predikáty: jedna semantika so zostatkom
//! Dashboard nesmie o mesiaci klamať oproti pohľadu na účet. Preto:
//! - trash von (`t.trashed_on IS NULL`) — dashboard nemá `include_trashed`,
//!   kôš sa na ňom nezobrazuje nikdy (D-09);
//! - void von (`t.status <> 'void'`) — **ten istý predikát** ako
//!   `Basis::All` v `accounts::balance_sql`, inak by súčet mesiaca
//!   obsahoval zrušené položky, ktoré zostatok účtu neobsahuje;
//! - zostatky účtov idú **priamo cez `balance_sql(Basis::All)`** viazané na
//!   `ALL_TIMES` — žiadna vlastná kópia SQL, predikát sa nedá rozísť.
//!
//! # Peniaze na drôt (D-35/D-68)
//! Všetky sumy sú i64 v najmenších jednotkách ako **reťazec**, mierka
//! `currency_scale` z účtu, nikdy tichá `2`, nikdy `f64`. Groupy agregácií
//! sú vždy `(rozmer, mena, scale)` — minor units rôznych mierok sa nesčítavajú.
//!
//! # Imanie k horizontu (WI 407, rozhodnutie riaditeľa **#4830**)
//! Dashboard ukazuje **imanie k dnešku** (D-46). Karta to píše ako
//! `closed_at IS NULL AND trashed_at IS NULL`, doména ale uzavretý majetok
//! vylučuje **hraničou** `as_of > closed_on` — rozdiel je len pri majetku
//! uzavretom v budúcnosti, a ten je správny: majetok, ktorý ešte len
//! uzavrieme, dnes vlastníme. Uzol preto **neprekladá** predikát do SQL
//! (D-37: jediný výpočet hodnoty majetku je `AssetBook::net_worth`); kôš,
//! ktorý doména nepozná, vyberá loader (`assets::asset_book`, #4581).
//! Inventúra so uzavretými majetkami ostáva v liste (`rest_assets`) — sú to
//! dve rôzne otázky, nie dve čísla tej istej hodnoty.
//!
//! Horizont je preto **parameter** (`as_of`), nie skrytá hodinka: uzol si
//! nepožičiava hodiny do výpočtu (D-35; predloha `reminder_log.rs:57` a
//! `rest_reminders.rs:117-137`) a klient musí v odpovedi vidieť, kedy imanie
//! počíta — `net_worth.as_of` je povinný.
//!
//! # Determinizmus a stropy
//! Každá zoznamová časť má úplne deterministické zoradenie a strop:
//! účty `STROP_UCTOV`, top kategórie `STROP_KATEGORII` (posledná tie-break
//! `category_id`), recent `STROP_RECENT`. Pri orezaní odpoved povie
//! `truncated: true` (WI 65: stránka bez stropu je nedokončená funkcia).
//!
//! # Parametre
//! `month` je **povinný** `YYYY-MM`: chýba ⇒ 400 `month_required`, tvar
//! mimo ⇒ 400 `month_bad` (D-64: uzol si nesmie ticho vybrať mesiac —
//! dashboard bez mesiaca neexistuje). Rozsah je polotvorený
//! `[YYYY-MM-01, ďalší mesiac-01)` — indexovateľný rozsah, nie `LIKE`.
//! `as_of` je **voliteľný** `YYYY-MM-DD` (horizont imania, WI 407): chýba ⇒
//! dnešok uzla, zlý tvar ⇒ 400 `dashboard_as_of_invalid`, budúcnosť ⇒ 400
//! `dashboard_as_of_future`. Kódové mená sú pre klienta, nie pre človeka
//! (D-127).

use super::accounts::Basis;
use super::{caller, db_err, lock, now_secs, store_err, ApiError, ModuleRouterState, ALL_TIMES};
use rusqlite::OptionalExtension;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

/// Stropy odpovede — dashboard je súhrn, nie výpis: kto chce zoznam,
/// použije zoznam (ten má vlastné stránkovanie).
const STROP_UCTOV: usize = 200;
const STROP_KATEGORII: usize = 5;
const STROP_RECENT: usize = 5;

#[derive(Debug, Default, Deserialize)]
pub struct DashboardQuery {
    /// `YYYY-MM` — povinný, viz modulový dokument.
    #[serde(default)]
    pub month: Option<String>,
    /// `YYYY-MM-DD` — **voliteľný** horizont imania (WI 407). Chýba ⇒ dnešok
    /// uzla; referenčný deň je parameter, nie hodinka vo vnútri (D-35).
    #[serde(default)]
    pub as_of: Option<String>,
}

/// Overí `YYYY-MM` a vráti polotvorený rozsah `[start, end)` mesiac.
/// Rok 0000 je platný tvar; December posúva rok. `None` = zlý tvar.
pub fn month_bounds(m: &str) -> Option<(String, String)> {
    if m.len() != 7 || m.as_bytes()[4] != b'-' {
        return None;
    }
    let (ys, ms) = m.split_at(4);
    let y: u32 = ys.parse().ok()?;
    let mo: u32 = ms[1..].parse().ok()?;
    if !(1..=12).contains(&mo) {
        return None;
    }
    let (ny, nm) = if mo == 12 { (y + 1, 1) } else { (y, mo + 1) };
    Some((
        format!("{y:04}-{mo:02}-01"),
        format!("{ny:04}-{nm:02}-01"),
    ))
}

/// **Veta príjmov/výdavkov mesiaca.** Vytažená z handlera a **verejná**
/// preto, lebo stráž plánu (`finance_wi469_plan_guards.rs`) viaže
/// `EXPLAIN QUERY PLAN` na tú istú vetu, ktorú púšťa handler — kópia
/// reťazca v teste by strážila niečo iné, než reálne beží (rovnaký dôvod,
/// prečo je `report_sql` v `rest_accounts.rs` verejné). Sémantika je
/// nezmenená: `WI 443 (časť B)` predikát `EXCLUDE_LIVE_TRANSFER_LEGS`
/// (D-37, jedna definícia) je súčasťou vety, `COUNT(*)` stojí v tom istom
/// dopyte ako `SUM()`.
pub fn dashboard_totals_sql() -> String {
    format!(
        "SELECT a.currency, a.currency_scale, \
                COALESCE(SUM(CASE WHEN t.amount > 0 THEN t.amount ELSE 0 END), 0), \
                COALESCE(SUM(CASE WHEN t.amount < 0 THEN t.amount ELSE 0 END), 0), \
                COUNT(*) \
         FROM fin_transaction t \
         JOIN fin_account a ON a.book_id = t.book_id AND a.account_id = t.account_id \
         WHERE t.book_id = ?1 AND t.date >= ?2 AND t.date < ?3 \
           AND t.trashed_on IS NULL AND t.status <> 'void' \
           {nohy} \
         GROUP BY a.currency, a.currency_scale \
         ORDER BY a.currency ASC",
        nohy = super::transfer_link::EXCLUDE_LIVE_TRANSFER_LEGS
    )
}

/// **Veta rebríčka kategórií.** Dôvod verejnosti je ten istý ako pri
/// [`dashboard_totals_sql`]: stráž plánu nesmie merať kópiu. **WI 448
/// (#5237):** rebríček vylučuje nohy s **živou** väzbou
/// `fin_transfer_link`; predikát má jedinú definíciu (D-37), alias `t` sedí
/// bez premenovania. `SUM` aj `COUNT(*)` stoja v tom istom dopyte.
pub fn dashboard_top_sql() -> String {
    format!(
        "SELECT t.category_id, c.name, a.currency, a.currency_scale, \
                          SUM(t.amount), COUNT(*) \
                   FROM fin_transaction t \
                   JOIN fin_account a ON a.book_id = t.book_id AND a.account_id = t.account_id \
                   LEFT JOIN fin_category c ON c.book_id = t.book_id AND c.category_id = t.category_id \
                        AND c.trashed_on IS NULL \
                   WHERE t.book_id = ?1 AND t.date >= ?2 AND t.date < ?3 \
                     AND t.trashed_on IS NULL AND t.status <> 'void' \
                     AND t.amount < 0 AND t.category_id IS NOT NULL \
                     {nohy} \
                   GROUP BY t.category_id, c.name, a.currency, a.currency_scale \
                   ORDER BY SUM(t.amount) ASC, a.currency ASC, t.category_id ASC \
                   LIMIT ?4",
        nohy = super::transfer_link::EXCLUDE_LIVE_TRANSFER_LEGS
    )
}

pub async fn dashboard(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Query(q): Query<DashboardQuery>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    super::require_member(&store, &book_id, &who.account)?;

    let raw_month = q.month.unwrap_or_default();
    if raw_month.is_empty() {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "`month` (YYYY-MM) je povinný — dashboard bez mesiaca neexistuje",
            "month_required",
        ));
    }
    let (start, end) = match month_bounds(raw_month.as_str()) {
        Some(p) => p,
        None => {
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                "`month` musí byť YYYY-MM (napr. 2026-11)",
                "month_bad",
            ))
        }
    };

    // --- horizont imania (WI 407, #4830) ------------------------------------
    // Predloha `rest_reminders.rs:117-137`: dnešok uzla je JEDINÉ miesto, kde
    // sa tu siaha po hodinách; tvar overí `finance_dom::Date` a budúcnosť
    // odmietame kódovanou chybou (D-127: kódové meno je pre klienta).
    // Obe reťazce sú prísne `YYYY-MM-DD` (`from_iso` je vyžaduje,
    // `iso_from_secs` ich produkuje), takže lexikografické porovnanie je
    // súčasne chronologické.
    let today = super::rest_accounts::iso_from_secs(now_secs() as i64);
    let raw_as_of = q.as_of.unwrap_or_else(|| today.clone());
    let horizon = match finance_dom::Date::from_iso(&raw_as_of) {
        Ok(dt) => dt,
        Err(_) => {
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                format!("`as_of` musí byť YYYY-MM-DD (napr. {today})"),
                "dashboard_as_of_invalid",
            ))
        }
    };
    if raw_as_of > today {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            format!(
                "`as_of` '{raw_as_of}' je v budúcnosti — uzol netvrdí imanie k dátumu, \
                 ktorý ešte nenastal"
            ),
            "dashboard_as_of_future",
        ));
    }

    // --- 1) účty + zostatky -------------------------------------------------
    // Zostatok cez TU ISTÚ funkciu ako pohľad na účet (žiadna kópia SQL).
    let balance_sql = super::accounts::balance_sql(Basis::All);
    let mut accounts: Vec<Value> = Vec::new();
    let mut accounts_truncated = false;
    {
        let sql = "SELECT account_id, name, currency, currency_scale, initial_balance \
                   FROM fin_account \
                   WHERE book_id = ?1 AND trashed_on IS NULL \
                   ORDER BY position ASC, account_id ASC \
                   LIMIT ?2";
        let mut stmt = store.read_conn().prepare(sql).map_err(db_err)?;
        let rows = stmt
            .query_map(rusqlite::params![&book_id, (STROP_UCTOV + 1) as i64], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            })
            .map_err(db_err)?;
        let mut bal_stmt = store.read_conn().prepare(&balance_sql).map_err(db_err)?;
        for row in rows {
            let (id, name, currency, scale, initial) = row.map_err(db_err)?;
            if accounts.len() == STROP_UCTOV {
                accounts_truncated = true;
                break;
            }
            // **Nález WI 443 (časť B) — fixácia reportovaná, nie potichu:**
            // živý účet bez živých pohybov (napr. noha prevodu v koši) dal
            // `SUM(amount) = NULL` a sekcia 1 padla na 500: čítanie tu
            // duplicovalo logiku `balance_total_on` a zabudlo `Option`.
            // `optional()` rieši „žiaden riadok“, nie NULL stĺpec —
            // `balance_total_on` (accounts.rs) číta `Option<i64>` správne.
            let sum: Option<i64> = bal_stmt
                .query_row(rusqlite::params![&book_id, &id, ALL_TIMES], |r| {
                    r.get::<_, Option<i64>>(0)
                })
                .optional()
                .map_err(db_err)?
                .flatten();
            let balance = initial + sum.unwrap_or(0);
            accounts.push(json!({
                "account_id": id,
                "name": name,
                "currency": currency,
                "currency_scale": scale,
                "balance_minor": balance.to_string(),
            }));
        }
    }

    // --- 2) príjmy/výdavky mesiaca po (mena, scale) -------------------------
    // **WI 443 (časť B):** noha prevodu s živou väzbou nie je príjem ani
    // výdavok — vylučuje sa predikátom `EXCLUDE_LIVE_TRANSFER_LEGS`
    // (transfer_link.rs, D-37: jedna definícia, dva usecase). `COUNT(*)`
    // stojí v TOM ISTOM dopyte ako `SUM()`, takže počet nemôže sedieť k
    // sume a nesedieť k zoznamu — vylúčené sú presne tie isté riadky.
    let totals_sql = dashboard_totals_sql();
    let mut totals: Vec<Value> = Vec::new();
    {
        let mut stmt = store.read_conn().prepare(&totals_sql).map_err(db_err)?;
        let rows = stmt
            .query_map(rusqlite::params![&book_id, &start, &end], |r| {
                Ok(json!({
                    "currency": r.get::<_, String>(0)?,
                    "currency_scale": r.get::<_, i64>(1)?,
                    "income_minor": r.get::<_, i64>(2)?.to_string(),
                    "expense_minor": r.get::<_, i64>(3)?.to_string(),
                    "tx_count": r.get::<_, i64>(4)?,
                }))
            })
            .map_err(db_err)?;
        for row in rows {
            totals.push(row.map_err(db_err)?);
        }
    }

    // --- 3) top kategórie výdavkov mesiaca ----------------------------------
    // Výlučne výdavky (amount < 0) a výlučne kategorizované: „bez kategórie"
    // nie je kategória — je to medzera, ktorú dashboard nesmie tváriť ako
    // skupinu. LEFT JOIN na fin_category vynechá aj kategóriu v koši
    // (name → null), riadok sa ale neztratí; poradie: sumu vzostupne
    // (najväčší výdavok prv), tie-break mena a category_id.
    //
    // **WI 448 (#5237):** rebríček vylučuje aj nohy s **živou** väzbou
    // `fin_transfer_link` — #5097: prevod nekazí rozpočty a súčet kategórie
    // je rozpočet, takže kategorizovaná noha z importu ani z WS nesmie
    // čerpať. Predikát má jedinú definíciu (D-37), alias `t` tu sedí bez
    // premenovania. `SUM` aj `COUNT(*)` stoja v TOM ISTOM dopyte — počet
    // nemôže sedieť k iným riadkom ako suma.
    let top_sql = dashboard_top_sql();
    let mut top_categories: Vec<Value> = Vec::new();
    let mut top_truncated = false;
    {
        let mut stmt = store.read_conn().prepare(&top_sql).map_err(db_err)?;
        let rows = stmt
            .query_map(
                rusqlite::params![&book_id, &start, &end, (STROP_KATEGORII + 1) as i64],
                |r| {
                    Ok(json!({
                        "category_id": r.get::<_, String>(0)?,
                        "name": r.get::<_, Option<String>>(1)?,
                        "currency": r.get::<_, String>(2)?,
                        "currency_scale": r.get::<_, i64>(3)?,
                        "sum_minor": r.get::<_, i64>(4)?.to_string(),
                        "tx_count": r.get::<_, i64>(5)?,
                    }))
                },
            )
            .map_err(db_err)?;
        for row in rows {
            if top_categories.len() == STROP_KATEGORII {
                top_truncated = true;
                break;
            }
            top_categories.push(row.map_err(db_err)?);
        }
    }

    // --- 4) posledných N transakcií -----------------------------------------
    let recent_sql = "SELECT t.tx_id, t.account_id, t.date, t.amount, t.note, t.category_id, \
                             a.currency, a.currency_scale \
                      FROM fin_transaction t \
                      JOIN fin_account a ON a.book_id = t.book_id AND a.account_id = t.account_id \
                      WHERE t.book_id = ?1 AND t.trashed_on IS NULL AND t.status <> 'void' \
                      ORDER BY t.date DESC, t.tx_id DESC LIMIT ?2";
    let mut recent: Vec<Value> = Vec::new();
    let mut recent_truncated = false;
    {
        let mut stmt = store.read_conn().prepare(recent_sql).map_err(db_err)?;
        let rows = stmt
            .query_map(rusqlite::params![&book_id, (STROP_RECENT + 1) as i64], |r| {
                Ok(json!({
                    "tx_id": r.get::<_, String>(0)?,
                    "account_id": r.get::<_, String>(1)?,
                    "date": r.get::<_, String>(2)?,
                    "amount_minor": r.get::<_, i64>(3)?.to_string(),
                    "note": r.get::<_, String>(4)?,
                    "category_id": r.get::<_, Option<String>>(5)?,
                    "currency": r.get::<_, String>(6)?,
                    "currency_scale": r.get::<_, i64>(7)?,
                }))
            })
            .map_err(db_err)?;
        for row in rows {
            if recent.len() == STROP_RECENT {
                recent_truncated = true;
                break;
            }
            recent.push(row.map_err(db_err)?);
        }
    }

    // --- 5) imanie k horizontu (WI 407, #4830) -------------------------------
    // JEDINÝ výpočet hodnoty majetku v repozitári je doménový
    // `AssetBook::net_worth` (D-37). Uzol sem nedáva `SUM(value_minor)` z
    // `fin_asset`: druhá kópia vzorca by raz ukázala iné číslo než inventúrny
    // zoznam, a to je presne tá choroba, ktorú D-37 zakazuje. Loader prináša
    // množinu živých riadkov (`LIVE_ASSET_WHERE`, #4581) — doména kôš nepozná.
    // Chyba loadera je interná chyba: `store_err` je tá istá trieda odpovede
    // ako `db_err` vyššie (500), len pre `StoreError` namiesto `rusqlite::Error`.
    let book = super::assets::asset_book(store.read_conn(), &book_id)
        .map_err(store_err)?;
    let nw = book.net_worth(horizon);
    let nw_totals: Vec<Value> = nw
        .totals_by_currency
        .iter()
        .map(|(c, m)| {
            json!({
                "currency": c.code,
                // Tá istá vec má v tejto odpovedi aj prislúchajúce meno:
                // `accounts[]`, `totals` aj `recent[]` píšu `currency_scale`.
                // Dva kľúče pre jednu mierku by FE bot (D-151) zdedil ako
                // dve rôzne veličiny.
                "currency_scale": c.scale,
                // D-35: minor units ako reťazec, nikdy JSON číslo.
                "total_minor": m.amount_minor.to_string(),
            })
        })
        .collect();
    let net_worth = json!({
        // Povinný: bez horizontu nevie klient, kedy imanie platí (D-46
        // hraničí dátumom, nie prítomnosťou stĺpca).
        "as_of": raw_as_of,
        // Doména sčítava po menách a radí podľa ISO kódu — nikdy naprieč
        // mierkami (D-35/D-68).
        "totals": nw_totals,
        // Doména týmto priznáva, že súčet nie je celý. Ticho ich zahodiť
        // je zakázané: klient musí vidieť, koľko majetkov neprešlo. Nie sú
        // to dve mená pre to isté — `floored` je majetok v súčte s nulou,
        // `overflowed` v súčte vôbec nie je. (Význam drží `NetWorth`.)
        "floored": nw.floored,
        "overflowed": nw.overflowed,
        // Veľkosť načítanej živej množiny, NIE počet majetkov, ktoré súčet
        // obsahoval — počet započítaných by druhý raz aplikoval D-46 v uzli.
        "assets_count": book.asset_count(),
    });

    Ok(Json(json!({
        "book_id": book_id,
        "month": raw_month,
        "range": { "from": start, "to_exclusive": end },
        "accounts": accounts,
        "accounts_truncated": accounts_truncated,
        "totals": totals,
        "top_categories": top_categories,
        "top_categories_truncated": top_truncated,
        "recent": recent,
        "recent_truncated": recent_truncated,
        // D-35: dashboard je agregácia nad projekciami; rozpočty sem patria
        // až po materializácii (sken logu je zakázaný v meranej ceste).
        "budgets": null,
        "budgets_note": "rozpočty nie sú súčasťou rezu 1 — čítací pohľad na \
                         ne je sken logu, ktorý karta v dashboard zakazuje",
        // WI 407 (#4830): aditívny kľúč — vyšších 12 sa tým nemení.
        "net_worth": net_worth,
    })))
}
