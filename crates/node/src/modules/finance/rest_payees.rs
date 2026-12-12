//! REST vrstva príjemcov (F18e rez 1, MYHSN-80 / WI 124).
//!
//! Žiadna perzistencia tu nie je — každá mutácia ide cez `submit`, teda
//! append + brána + aplikácia v **tej istej SQLite transakcii**. Kľúčové je,
//! že REST nepozná iné pravidlá ako WS: `payees::validate_shape` a
//! `payees::gate` sú tie isté funkcie, ktoré volá WS cesta (D-37). Dve sady
//! pravidiel by sa rozšli a test by to nemusel chytiť.

use super::payees;
use super::rest_accounts::{require_action, submit, truthy, ListQuery};
use super::{caller, db_err, lock, uuid_v4, ApiError, ModuleRouterState, Store};
use axum::extract::{Path, Query, RawQuery, State};
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use axum::Json;
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Map, Value};

/// **Trojstav kľúča na drôte (WI 372, D-64).** Derive nad
/// `Option<Option<String>>` by explicitný `null` stotožnil s absenciou:
/// serde privíta `null` na vonkajšom `Option` a dá `None` — teda presne to
/// isté, čo kľúč, ktorý v tele nie je. **Zmerané:** `PUT {"iban": null}`
/// bez tohto deserializéra nesiahol ani na `validate_shape` (data mala len
/// `payee_id`) a klient by nemohol daňový údaj vymazať — tichý no-op,
/// presne ten vzor, ktorý WI 149 zavrhol pri neznámom kľúči.
///
/// `default` zariadi, že **absencia** volať tento deserializér nenechá
/// (pole zostane `None`), a prítomný kľúč (aj `null`) privolá ten istý
/// deserializér → `Some(None)` pre `null`, `Some(Some(hodnota))` pre reťazec.
fn field_mozem_vymazat<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    <Option<String> as serde::Deserialize>::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewPayee {
    pub name: String,
    // **WI 372 (časť a):** daňové údaje protistrany (#5771). Voliteľné.
    // `deny_unknown_fields` zostáva — preklep v kľúči musí zostať chybný,
    // nie ticho prehliadnutý. Tvar tu **nestrážime**: validuje ho doména
    // (`tax_data`) tou istou cestou ako pri WS (D-37), DTO len prepravuje.
    #[serde(default)]
    pub ico: Option<String>,
    #[serde(default)]
    pub dic: Option<String>,
    #[serde(default)]
    pub ic_dph: Option<String>,
    #[serde(default)]
    pub iban: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PayeeUpdate {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub active: Option<bool>,
    // **WI 372:** `Option<Option<String>>` — rozdiel „kľúč prišiel“ /
    // „kľúč neprišiel“ je významový: absencia = no-op, explicitný `null` =
    // **vymaž** (stĺpce sú voliteľné). Ploché `Option<String>` by oba prípady
    // zlúčilo a klient by nedokázal daňový údaj vymazať (D-64: absencia nie
    // je vymazanie — a vymazanie musí byť vyslovené). Vona sa nezaobíde bez
    // vlastného deserializéra, ten je vyššie a zdôvodňuje prečo.
    #[serde(default, deserialize_with = "field_mozem_vymazat")]
    pub ico: Option<Option<String>>,
    #[serde(default, deserialize_with = "field_mozem_vymazat")]
    pub dic: Option<Option<String>>,
    #[serde(default, deserialize_with = "field_mozem_vymazat")]
    pub ic_dph: Option<Option<String>>,
    #[serde(default, deserialize_with = "field_mozem_vymazat")]
    pub iban: Option<Option<String>>,
    #[serde(default)]
    pub expected_version: Option<i64>,
}

/// `POST /m/finance/books/{b}/payees/{p}/merge` — `{p}` je zdroj, `into` je
/// cieľ. Meno sa nepoužíva (dve knihy môžu mať rovnaké meno), rovnako ako pri
/// `MergeTag`. `expected_version` je voliteľné: klient, ktorý drží verziu
/// zdrojového príjemcu, ju môže poslať a konkurenčný zásah dostane menovitú
/// 409 `expected_version` namiesto tichého prepísania.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MergePayee {
    pub into: String,
    #[serde(default)]
    pub expected_version: Option<i64>,
}

/// `GET /m/finance/books/{b}/payees`
///
/// Radiť po menách je jediné poradie, ktoré má pre človeka význam; stránkovanie
/// je keyset po `(name, payee_id)` — to isté péro ako pri transakciách a
/// štítkoch, žiadne OFFSET (merané v spike F18.0: keyset 10,9 ms vs OFFSET
/// 40,4 ms).
pub async fn list_payees(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Query(q): Query<ListQuery>,
    raw: RawQuery,
) -> Result<Json<Value>, ApiError> {
    // D-64: pomýlené mená parametrov sa tu nezavádzajú — `after_date` by
    // bol cursor podľa dátumu, ktorý pre slovník nedáva zmysel, a
    // `include_trashed` hovorí o koši, ktorý príjemca nemá (má `active`).
    super::reject_retired_params(
        raw.0.as_deref(),
        &[
            ("after_date", "after_name"),
            ("include_trashed", "include_inactive"),
        ],
    )?;
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    super::require_member(&store, &book_id, &who.account)?;
    let limit = q.limit.unwrap_or(200).clamp(1, 1000) as i64;
    let after_name = q.after_name.unwrap_or_default();
    let after_id = q.after_id.unwrap_or_default();
    let active_only = !truthy(&q.include_inactive);
    let mut stmt = store
        .read_conn()
        .prepare(
            "SELECT payee_id, name, active, created_at, version, \
                    ico, dic, ic_dph, iban \
             FROM fin_payee \
             WHERE book_id = ?1 \
               AND (?5 = 0 OR active = 1) \
               AND (?2 = '' OR (name, payee_id) > (?2, ?3)) \
             ORDER BY name, payee_id LIMIT ?4",
        )
        .map_err(db_err)?;
    let rows = stmt
        .query_map(
            params![book_id, after_name, after_id, limit, active_only as i64],
            |r| {
                Ok(json!({
                    "payee_id": r.get::<_, String>(0)?,
                    "name": r.get::<_, String>(1)?,
                    "active": r.get::<_, i64>(2)? != 0,
                    "created_at": r.get::<_, i64>(3)?,
                    "version": r.get::<_, i64>(4)?,
                    // **WI 372 (časť a):** daňové údaje protistrany. `null`
                    // = údaj nie je nastavený (prázdny sa netlačí, #5771).
                    "ico": r.get::<_, Option<String>>(5)?,
                    "dic": r.get::<_, Option<String>>(6)?,
                    "ic_dph": r.get::<_, Option<String>>(7)?,
                    "iban": r.get::<_, Option<String>>(8)?,
                }))
            },
        )
        .map_err(db_err)?;
    let mut items: Vec<Value> = rows.collect::<Result<_, _>>().map_err(db_err)?;
    // Počet použití patrí do výpisu: UI vďaka nemu povie „zrušiť“ (D-09) a
    // neponúkne nič, čo by viedlo k miznutiu menu v minulosti.
    for it in &mut items {
        let n = payees::uses(
            store.read_conn(),
            &book_id,
            it["payee_id"].as_str().unwrap_or_default(),
        )
        .map_err(db_err)?;
        if let Some(o) = it.as_object_mut() {
            o.insert("uses".into(), json!(n));
        }
    }
    Ok(Json(json!({"items": items, "count": items.len()})))
}

/// `GET /m/finance/books/{b}/payees/search`
///
/// **Vzory príjemcov (karta WI 56 / MYHSN-80): „vzory príjemcov sú hľadané
/// operácie, nie samostatná entita.“** Žiadna tabuľka vzorov neexistuje a
/// žiadna operácia vzor nepíše — „vzor“ je odvodený z ledgera: posledné
/// použitie príjemca (`MAX(date)` cez transakcie aj riadky splitov) a
/// počet použití. Práve preto, že je to výhradne čítanie projekcie, sa
/// vzor okamžite zmení, keď klient zapíše transakciu — a rebuild z logu
/// ho dá opäť bez akéhokoľvek ďalšieho stavu.
///
/// Poradie: najnovšie použitie prvé (`last_usage DESC`), pri rovnakom
/// dátume `payee_id DESC`. Stránkovanie je row-value keyset
/// `(last_usage, payee_id) < (?, ?)` — obe zložky klesajú, takže stačí
/// jedna row-value podmienka, žiadny OFFSET a žiadny naívny OR-form
/// (merané v spike F18.0: keyset 10,9 ms, OFFSET 40,4 ms, OR-form 78,7 ms).
/// Nepoužití príjemcovia majú `last_usage = ""`, teda končia na konci —
/// ponuka pri zápise chce skôr to, čo človek skutočne používa.
#[derive(Deserialize)]
pub struct PayeeSearchQuery {
    /// Čiastkový reťazec menu (bez ohľadu na veľkosť písmen). Absencia =
    /// všetky aktívne príjemcovia.
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
    /// Cursor: `(last_usage, payee_id)` posledného riadku predchádzajúcej
    /// strany. Dvojica — polovičný cursor je preklep, nie zámer (D-64).
    #[serde(default)]
    pub after_usage: Option<String>,
    #[serde(default)]
    pub after_payee_id: Option<String>,
}

pub async fn search_payees(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Query(q): Query<PayeeSearchQuery>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    super::require_member(&store, &book_id, &who.account)?;
    let limit = q.limit.unwrap_or(50).clamp(1, 500) as i64;
    let needle = q.q.unwrap_or_default();
    // Cursor je **dvojica**. Polovičný cursor je preklep, nie zámer — D-64:
    // hlasné 400 menom, nie tichá prvá strana. Obe zložky musia byť prítomné
    // naraz; `after_usage` pritom smie byť prázdny reťazec (nepoužitý
    // príjemca má `last_usage = ''`), preto sa prítomnosť nemeria z obsahu.
    let (after_usage, after_id, has_cursor) = match (&q.after_usage, &q.after_payee_id) {
        (None, None) => (String::new(), String::new(), false),
        (Some(_), None) => {
            return Err(ApiError::coded(
                axum::http::StatusCode::BAD_REQUEST,
                "kľúč cursoru je dvojica (after_usage, after_payee_id) — chýba after_payee_id",
                "keyset_incomplete",
            ));
        }
        (None, Some(_)) => {
            return Err(ApiError::coded(
                axum::http::StatusCode::BAD_REQUEST,
                "kľúč cursoru je dvojica (after_usage, after_payee_id) — chýba after_usage",
                "keyset_incomplete",
            ));
        }
        (Some(u), Some(i)) => (u.clone(), i.clone(), true),
    };
    // `trashed_on IS NULL`: zrušená transakcia nie je vzor — ponuka pri
    // zápise nesmie odporúčať niečo, čo autor sám vyhodil do koša.
    // `?5 = 0` je príznak „bez cursoru“: prázdny `after_usage` je INAK
    // platná hranica (nepoužití príjemcovia), nie sentinel — spoliehať sa
    // na `?3 = ''` by pri cursorze `('', id)` vrátil celú množinu odznova
    // (duplikát medzi stranami, presne to, čo keyset nesmie nikdy urobiť).
    let mut stmt = store
        .read_conn()
        .prepare(
            "SELECT payee_id, name, last_usage, uses FROM ( \
               SELECT p.payee_id AS payee_id, p.name AS name, \
                      IFNULL(MAX(u.d), '') AS last_usage, \
                      COUNT(u.d) AS uses \
               FROM fin_payee p \
               LEFT JOIN ( \
                 SELECT payee_id, date AS d FROM fin_transaction \
                  WHERE book_id = ?1 AND payee_id IS NOT NULL AND payee_id <> '' \
                    AND trashed_on IS NULL \
                 UNION ALL \
                 SELECT s.payee_id, t.date AS d FROM fin_tx_split s \
                   JOIN fin_transaction t ON t.book_id = s.book_id AND t.tx_id = s.tx_id \
                  WHERE s.book_id = ?1 AND s.payee_id IS NOT NULL AND s.payee_id <> '' \
                    AND t.trashed_on IS NULL \
               ) u ON u.payee_id = p.payee_id \
               WHERE p.book_id = ?1 AND p.active = 1 \
                 AND (?2 = '' OR instr(lower(p.name), lower(?2)) > 0) \
               GROUP BY p.payee_id, p.name \
             ) \
             WHERE (?5 = 0 OR (last_usage, payee_id) < (?3, ?4)) \
             ORDER BY last_usage DESC, payee_id DESC \
             LIMIT ?6",
        )
        .map_err(db_err)?;
    let rows = stmt
        .query_map(
            params![book_id, needle, after_usage, after_id, i64::from(has_cursor), limit],
            |r| {
                Ok(json!({
                    "payee_id": r.get::<_, String>(0)?,
                    "name": r.get::<_, String>(1)?,
                    "last_usage": r.get::<_, String>(2)?,
                    "uses": r.get::<_, i64>(3)?,
                }))
            },
        )
        .map_err(db_err)?;
    let items: Vec<Value> = rows.collect::<Result<_, _>>().map_err(db_err)?;
    Ok(Json(json!({"items": items, "count": items.len()})))
}

/// `POST /m/finance/books/{b}/payees`
pub async fn create_payee(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Json(req): Json<NewPayee>,
) -> Result<impl IntoResponse, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "payee_create")?;
    drop(store);
    // ID generuje uzol a dá ho do operácie, nie až do projekcie: D-35
    // vyžaduje, aby ID niesla operácia (inak replay vytvorí iné ID).
    let id = uuid_v4();
    let mut data = Map::new();
    data.insert("payee_id".into(), json!(id));
    data.insert("name".into(), json!(req.name));
    // **WI 372 (časť a):** daňové údaje idú do operácie len keď ich klient
    // poslal — `None` kľúč nevložíme, aby `validate_shape` (Live) nevidelo
    // kľúč s `null` tam, kde klient nič nechal nedotknuté. Tvar overí doména
    // (`tax_data`) v `validate_shape` aj `gate`, nie DTO (D-37).
    for (field, value) in [
        ("ico", req.ico),
        ("dic", req.dic),
        ("ic_dph", req.ic_dph),
        ("iban", req.iban),
    ] {
        if let Some(v) = value {
            data.insert(field.into(), json!(v));
        }
    }
    let ack = submit(
        &st,
        &book_id,
        &who,
        "payee_create",
        Value::Object(data),
        None,
    )?;
    Ok((
        axum::http::StatusCode::CREATED,
        Json(json!({"payee_id": id, "op_id": ack["op_id"]})),
    ))
}

/// `PUT /m/finance/books/{b}/payees/{p}` — premenovanie aj prepínanie aktívneho
pub async fn update_payee(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, payee_id)): Path<(String, String)>,
    Json(req): Json<PayeeUpdate>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "payee_update")?;
    drop(store);
    let mut data = Map::new();
    data.insert("payee_id".into(), json!(payee_id));
    if let Some(v) = req.name {
        data.insert("name".into(), json!(v));
    }
    if let Some(v) = req.active {
        data.insert("active".into(), json!(v));
    }
    // **WI 372 (časť a):** trojstav — kľúč **nevložíme** (absencia = no-op),
    // vložíme `Value::Null` (explicitné vymazanie), alebo vložíme hodnotu.
    // Prázdny reťazec tu nie je žiadosť o vymazanie: doména ho odmietne
    // menovitým kódom (`tax_*_invalid`), vymazanie je `null`.
    for (field, value) in [
        ("ico", req.ico),
        ("dic", req.dic),
        ("ic_dph", req.ic_dph),
        ("iban", req.iban),
    ] {
        if let Some(v) = value {
            data.insert(
                field.into(),
                match v {
                    Some(s) => json!(s),
                    None => Value::Null,
                },
            );
        }
    }
    Ok(Json(submit(
        &st,
        &book_id,
        &who,
        "payee_update",
        Value::Object(data),
        req.expected_version,
    )?))
}

/// `DELETE /m/finance/books/{b}/payees/{p}` — zruší (D-09: `active = 0`),
/// riadok ani transakcie nemazne
pub async fn trash_payee(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, payee_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "payee_trash")?;
    drop(store);
    let mut data = Map::new();
    data.insert("payee_id".into(), json!(payee_id));
    Ok(Json(submit(
        &st,
        &book_id,
        &who,
        "payee_trash",
        Value::Object(data),
        None,
    )?))
}

/// `POST /m/finance/books/{b}/payees/{p}/merge` — zlúči príjemca `{p}`
/// (zdroj) do príjemca `into` (cieľ). **WI 339 (F18e rez 4).**
///
/// REST tu nerobí nič, čo nerobí WS: žiadne predbežné čítanie, žiadna
/// vlastná kontrola. `submit` je jediná write-cesta (append → `parse_op` →
/// `gate_op` → `apply_op` v jednej SQLite transakcii), takže D-37 drží:
/// WS a REST sa líšia len v tom, kde vezmú `from_payee_id` (path vs. frame).
/// To je aj dôvod, prečo je `require_action` len **rolová** brána
/// (`not_manager`), nie kontrola existencie — tá patrí do `payees::gate`,
/// aby ju replay aj WS videli rovnako.
pub async fn merge_payee(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, payee_id)): Path<(String, String)>,
    Json(req): Json<MergePayee>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "payee_merge")?;
    drop(store);
    let mut data = Map::new();
    data.insert("from_payee_id".into(), json!(payee_id));
    data.insert("into_payee_id".into(), json!(req.into));
    Ok(Json(submit(
        &st,
        &book_id,
        &who,
        "payee_merge",
        Value::Object(data),
        req.expected_version,
    )?))
}

/// Meno príjemca pre detail/zoznam — UI potrebuje meno, nie len ID.
///
/// Absencia (NULL alebo neznáme ID) je `null`, nie prázdny retazec: FE by
/// nedokázal rozlíšiť „bez príjemcu“ od „prázdne meno“ (D-64: absencia nie je
/// vymazanie).
pub fn payee_name(
    store: &Store,
    book_id: &str,
    payee_id: &str,
) -> Result<Option<String>, ApiError> {
    if payee_id.is_empty() {
        return Ok(None);
    }
    let name = store
        .read_conn()
        .query_row(
            "SELECT name FROM fin_payee WHERE book_id = ?1 AND payee_id = ?2",
            params![book_id, payee_id],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(db_err)?;
    Ok(name)
}
