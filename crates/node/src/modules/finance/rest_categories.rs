//! REST vrstva vnorených kategórií (F18e rez 1, MYHSN-80 / WI 56).
//!
//! Žiadna perzistencia tu nie je — každá mutácia ide cez `submit`, teda
//! append + brána + aplikácia v **tej istej SQLite transakcii** (D-35).
//! Tvar aj stav strážia rovnaké funkcie ako WS cesta (`categories::
//! validate_shape` / `categories::gate`), D-37.
//!
//! Routy sú **aditívne**: žiadna existujúca cesta sa nemení. Kategórie
//! dosiaľ REST výpis nemali (vznikali implicitne z `book_create`) — tento
//! rez pridáva čítanie stromu, vytváranie a presun, nie prepis existujúceho správania.

use super::categories;
use super::rest_accounts::{iso_from_secs, require_action, submit, CodedJson, ListQuery};
use super::{caller, db_err, lock, now_secs, uuid_v4, ApiError, ModuleRouterState};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use axum::Json;
use rusqlite::params;
use serde::Deserialize;
use serde_json::{json, Map, Value};

/// `GET /m/finance/books/{b}/categories`
///
/// Radiť po `path` je **stromové poradie**: rodič tesne pred svojimi
/// potomkami, podstrom súvislý — presne to materializovaná cesta dáva
/// zadarmo. Stránkovanie je row-value keyset `(path, category_id) > (?, ?)`,
/// žiadny OFFSET (D-35: merané 10,9 ms vs 40,4 ms).
pub async fn list_categories(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    super::require_member(&store, &book_id, &who.account)?;
    let limit = q.limit.unwrap_or(500).clamp(1, 1000) as i64;
    let after_path = q.after_name.clone().unwrap_or_default();
    let after_id = q.after_id.clone().unwrap_or_default();
    // Cursor je dvojica: `after_name` tu nesie **cestu** a bez `after_id`
    // by bol neúplný — polovičný cursor by ticho vrátil prvú stranu
    // (presne tichá chyba, ktorú D-64 zakazuje). Hlásime 400 menom, na
    // oboch stranách dvojice.
    if !after_path.is_empty() && after_id.is_empty() {
        return Err(ApiError::coded(
            axum::http::StatusCode::BAD_REQUEST,
            "kľúč cursoru je dvojica (after_name, after_id) — chýba after_id",
            "keyset_incomplete",
        ));
    }
    if q.after_id.is_some() && q.after_name.is_none() {
        return Err(ApiError::coded(
            axum::http::StatusCode::BAD_REQUEST,
            "kľúč cursoru je dvojica (after_name, after_id) — chýba after_name (nesie cestu)",
            "keyset_incomplete",
        ));
    }
    let mut stmt = store
        .read_conn()
        .prepare(
            "SELECT category_id, name, kind, parent_id, path, depth, trashed_on \
             FROM fin_category \
             WHERE book_id = ?1 \
               AND (?2 = '' OR (path, category_id) > (?2, ?3)) \
             ORDER BY path, category_id LIMIT ?4",
        )
        .map_err(db_err)?;
    let rows = stmt
        .query_map(params![book_id, after_path, after_id, limit], |r| {
            Ok(json!({
                "category_id": r.get::<_, String>(0)?,
                "name": r.get::<_, String>(1)?,
                "kind": r.get::<_, String>(2)?,
                "parent_id": r.get::<_, Option<String>>(3)?,
                "path": r.get::<_, String>(4)?,
                "depth": r.get::<_, i64>(5)?,
                // **WI 189 (bug, D-125 bod 3):** aditívne `trashed_on` — stĺpec
                // existuje od migrácie V15 (WI 125), ale čítanie ho nevracalo,
                // takže klient nemohol cez API rozlíšiť „v koši“ od „nie je
                // v koši“. `null` = nie je v koši; dátum = deň koša (D-09:
                // riadok zostáva, pribudol len deň).
                "trashed_on": r.get::<_, Option<String>>(6)?,
            }))
        })
        .map_err(db_err)?;
    let items: Vec<Value> = rows.collect::<Result<_, _>>().map_err(db_err)?;
    Ok(Json(json!({"items": items, "count": items.len()})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewCategory {
    pub name: String,
    #[serde(default = "default_kind")]
    pub kind: String,
    #[serde(default)]
    pub parent_id: Option<String>,
}

fn default_kind() -> String {
    "expense".to_string()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CategoryMove {
    /// JSON `{"parent_id": null}` = presun na koren; UUID = presun pod
    /// rodica. Chybajuci klic je na tejto REST ceste to iste co `null`
    /// (handler doplni `parent_id: null` do operacie), ale **operacia sama**
    /// v logu vyzaduje pritomny klic — `validate_shape` ho ma povinny,
    /// aby replay nemohol byt nejednoznacny.
    pub parent_id: Option<String>,
}

/// **WI 168 (MYHSN-80):** telo `PUT /m/finance/books/{b}/categories/{c}` —
/// premenovanie kategórie.
///
/// `deny_unknown_fields` nie je dekorácia (WI 149, D-64): bez neho by
/// preklep v kľúči (`{"nmae": "Jedlo"}`) znamenal, že uzol odpovie 200 a
/// klient si odnesie presvedčenie, že meno sa zmenilo — pritom sa nestalo
/// nič. To je presne tá tichá odpoveď, ktorú WI 149 zakázala.
///
/// `name` je **povinný**, nie `Option`: PUT bez mena nie je „žiadna zmena“,
/// to je neúplný dopyt. Prázdny reťazec ani reťazec len z medzier neodmietame
/// tu, ale na `categories::valid_category_name` — tou istou vetvou ako pri
/// `category_create` (D-37: jedna validácia tvaru pre WS aj REST, druhá
/// kópia pravidla by sa rozšla).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenameCategory {
    pub name: String,
}

/// `POST /m/finance/books/{b}/categories`
pub async fn create_category(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Json(req): Json<NewCategory>,
) -> Result<impl IntoResponse, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "category_create")?;
    drop(store);
    // ID nesie operácia (D-35), nie až projekcia: replay dá ten istý strom.
    let id = uuid_v4();
    let mut data = Map::new();
    data.insert("category_id".into(), json!(id));
    data.insert("name".into(), json!(req.name));
    data.insert("kind".into(), json!(req.kind));
    if let Some(p) = req.parent_id {
        data.insert("parent_id".into(), json!(p));
    }
    let ack = submit(&st, &book_id, &who, "category_create", Value::Object(data), None)?;
    Ok((
        axum::http::StatusCode::CREATED,
        Json(json!({"category_id": id, "op_id": ack["op_id"]})),
    ))
}

/// `POST /m/finance/books/{b}/categories/{c}/move` — presun pod iného
/// rodiča (alebo na koreň). Brána odmietne cyklus kódom `category_cycle`.
pub async fn move_category(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, category_id)): Path<(String, String)>,
    Json(req): Json<CategoryMove>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "category_move")?;
    drop(store);
    let mut data = Map::new();
    data.insert("category_id".into(), json!(category_id));
    // `parent_id` je v operácii **vždy**: buď UUID, alebo explicitný null
    // (= na koreň). Absencia je v `validate_shape` chyba.
    data.insert(
        "parent_id".into(),
        req.parent_id.map_or(Value::Null, |v| json!(v)),
    );
    Ok(Json(submit(
        &st,
        &book_id,
        &who,
        "category_move",
        Value::Object(data),
        None,
    )?))
}

/// `PUT /m/finance/books/{b}/categories/{c}` — **WI 168 (MYHSN-80):**
/// premenovanie kategórie.
///
/// **Prečo táto karta vôbec existuje:** FE rez MYHSN-80 (WI 164, FE `!82`)
/// zistil, že uzol operáciu nepozná, a zachoval sa korektne — hlasne povedal
/// preloženú vetu a **neposlal nič**. Žiadny tichý fallback (create+mazanie)
/// sa nepoužil. Karta teda nie je o tom, že by FE niečo ticho pokazil, ale o
/// tom, že uzol nemal čo prijať.
///
/// Handler **neprepisuje** pravidlá: prenesie dva kľúče a zvyšok ide tou
/// istou cestou ako WS (D-37) — tvar stráž `categories::validate_shape`,
/// existenciu a rolu `categories::gate`, zápis `submit` (append + brána +
/// aplikácia v jednej SQLite transakcii, D-35).
///
/// `category_id` sa berie z **cesty**, nie z tela. Je to jediné miesto, kde
/// sa berie: keby ho pripúšťalo aj telo, existovali by dve pravdy o tom, ktorá
/// kategória sa menuje, a dopyt s `./{a}` v ceste a `{"category_id": b}` v tele
/// by bol nejednoznačný. `validate_shape` kľúč v operácii chce — preto ho
/// handler doplní, nie preto, že by ho pýtal od klienta.
///
/// `expected_version` sa posiela `None`: `fin_category` nemá stĺpec verzie.
/// Poslať hodnotu, ktorú nik neporovnáva, by klamalo kontrakt (D-74, precedent
/// `submit_transfer`). Optimistické zamykanie kategórií je samostatná karta.
pub async fn rename_category(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, category_id)): Path<(String, String)>,
    CodedJson(req): CodedJson<RenameCategory>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "category_update")?;
    drop(store);
    let mut data = Map::new();
    data.insert("category_id".into(), json!(category_id));
    data.insert("name".into(), json!(req.name));
    Ok(Json(submit(
        &st,
        &book_id,
        &who,
        "category_update",
        Value::Object(data),
        None,
    )?))
}

/// `GET /m/finance/books/{b}/categories/{c}/aggregate?from=&to=`
///
/// Mesačný report nad podstromom: **jeden indexovaný dotaz** po ceste,
/// nie rekurzívny CTE (karta: „aby agregácia nedala rekurzívny dotaz“).
/// `from`/`to` sú `YYYY-MM-DD` vrátane hraníc; prázdne = bez obmedzenia.
/// Bez `deny_unknown_fields` — rovnako ako `ListQuery`: neznámy parameter
/// query sa ignoruje (axum by inak vrátil plain-text 400 bez kódu).
#[derive(Deserialize)]
pub struct AggregateQuery {
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
}

pub async fn aggregate_category(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, category_id)): Path<(String, String)>,
    Query(q): Query<AggregateQuery>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    super::require_member(&store, &book_id, &who.account)?;
    let from = q.from.unwrap_or_default();
    let to = q.to.unwrap_or_default();
    for d in [&from, &to] {
        if !d.is_empty() && !is_iso_date(d) {
            return Err(ApiError::coded(
                axum::http::StatusCode::BAD_REQUEST,
                format!("parameter dátumu musí byť YYYY-MM-DD (dostali sme '{d}')"),
                "date_format",
            ));
        }
    }
    let row = store
        .read_conn()
        .query_row(
            // **WI 189:** aditívne `trashed_on` aj v detailu — rovnaké
            // tvrdenie ako pri výpise: stĺpec je od V15, čítanie ho dosiaľ
            // nevracalo. Agregácia sa tým **nemení** (WI 125: konvencia
            // koša v číslach je otvorená), pribudne len kľúč o stave uzla.
            "SELECT name, kind, path, depth, trashed_on FROM fin_category \
             WHERE book_id = ?1 AND category_id = ?2",
            params![book_id, category_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, Option<String>>(4)?,
                ))
            },
        )
        .ok()
        .ok_or_else(|| {
            ApiError::coded(
                axum::http::StatusCode::NOT_FOUND,
                "category_not_found: kategória neexistuje".to_string(),
                "category_not_found",
            )
        })?;
    let (tx_count, tx_total, split_count, split_total) =
        categories::subtree_aggregate(store.read_conn(), &book_id, &row.2, &from, &to)
            .map_err(super::store_err)?;
    Ok(Json(json!({
        "category_id": category_id,
        "name": row.0,
        "kind": row.1,
        "path": row.2,
        "depth": row.3,
        "trashed_on": row.4,
        "tx_count": tx_count,
        "tx_total": tx_total,
        "split_count": split_count,
        "split_total": split_total,
        "total": tx_total + split_total,
    })))
}

/// `YYYY-MM-DD` — tvar overíme, lebo porovnanie reťazcov s polovičným
/// dátumom (`2026-1`) by ticho vrátilo inú množinu než očakáva volajúci.
fn is_iso_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| if i == 4 || i == 7 { *c == b'-' } else { c.is_ascii_digit() })
}

/// `DELETE /m/finance/books/{b}/categories/{c}` — **koš, nie zmazanie**
/// (D-09, WI 125).
///
/// Dátum koša sa posiela **do operácie** (query `expected_on`, inak dnes v
/// UTC), rovnako ako pri `trash_account` (rest_accounts.rs:1370): kategória
/// nemá vlastný dátum, z ktorého by uzol deň odvodil, a keby ho uzol
/// doplnil zo systémového času, replay by „dorástol" — tá istá chyba,
/// ktorú F18 rieši deterministicky (D-35). `?expected_on=` teda nie je
/// ozdobný parameter: je to to, čo robí z operácie opakovateľný záznam.
///
/// Obnovenie = `category_trash` s `trashed_on: null` (D-09 invertibilita).
/// **WI 215:** REST túto invertovanú cestu ponúka vlastnou routou
/// `POST /m/finance/books/{b}/categories/{c}/restore` — pozri
/// `restore_category` nižšie. Rozhodnutie o agregácii koša (otvorená
/// konvencia z WI 125, dotaz #2041) táto routa **nepredjíma**: agregácia
/// sa pri obnove ani pri koši nemení, mení sa len viditeľný stav uzla.
pub async fn trash_category(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, category_id)): Path<(String, String)>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "category_trash")?;
    drop(store);
    let mut data = Map::new();
    data.insert("category_id".into(), json!(category_id));
    let on = q
        .expected_on()
        .unwrap_or_else(|| iso_from_secs(now_secs() as i64));
    data.insert("trashed_on".into(), json!(on));
    Ok(Json(submit(
        &st,
        &book_id,
        &who,
        "category_trash",
        Value::Object(data),
        None,
    )?))
}

/// `POST /m/finance/books/{b}/categories/{c}/restore` — **WI 215:** obnova
/// kategórie z koša.
///
/// # Prečo niet nového OP_TYPE
///
/// D-09 vyžaduje, aby koš bol invertovateľný, a táto invertibilita **už
/// existuje**: `category_trash` s `trashed_on: null` (dokumentované v
/// `contracts/finance/category_trash.json`, kľúč `pozor_kluc_poviny`, a v
/// `categories::apply_trash` — „`trashed_on = NULL` je obnovzenie“). Chýbala
/// len REST ruta, ktorou sa tá existujúca operácia dá poslať — presne to
/// pinuje test z WI 205 (FE riadok v koši nemal tlačidlo obnovy, lebo ruta
/// neexistovala). Pridať `category_restore` ako nový typ operácie by bola
/// druhá pravda o tom istom úmysle (D-64) a zbytočná zmena aritmetiky
/// `OP_TYPES`. Predcedent: `restore_txn` (rest_accounts.rs:2421) robí
/// totéž pre transakcie — `POST …/restore` posiela `txn_delete` s null.
///
/// # Právo
///
/// **Rovnaké ako pri koši:** `require_action(…, "category_trash")` —
/// Vlastník/Správca, ostatní 403 `not_manager`. Dáva to zmysel: obnoviť
/// smie len ten, kto smel zrušiť. Žiadne nové právo ani riadok matice rolí
/// preto nevzniká.
///
/// # Idempotencia
///
/// Druhý dopyt nad už obnovenou kategóriou je **hladká 200**: brána
/// (`categories::gate`) kontroluje existenciu a podstrom len pri dátume
/// (null = obnova, podstrom sa nestrážkuje), `apply_trash` nastaví
/// `trashed_on = NULL` znova — stav sa nemení. Necháme to tak zámerne:
/// hlasné „už to obnovene je“ by znamenalo, že uzol číta vlastný predchádzajúci
/// dopyt a rozhoduje podľa neho, čo nie je ani idempotencia, ani pravda o
/// operácii. Idempotencia je vo **stave**: dva dopyty = jeden výsledok.
/// (Opakované odoslanie toho istého `op_id` je navyše replay s jedným
/// efektom, D-35.)
///
/// # Validácie len na živej ceste (#1788)
///
/// Handler posiela `trashed_on: null` **vždy prítomný** — kľúč, ktorý
/// `validate_shape` v `ParseMode::Live` vyžaduje. Replay a rebuild historické
/// `category_trash` prijímajú bez zmien; táto routa do validácií nezasahuje.
pub async fn restore_category(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, category_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    // Rovnaká práva ako trash — obnovuje ten, kto smel zrušiť.
    require_action(&store, &book_id, &who, "category_trash")?;
    drop(store);
    let mut data = Map::new();
    data.insert("category_id".into(), json!(category_id));
    // explicitne `null`: `apply_trash` rozlišuje „hodnota = deň“ (kôš) od
    // „null“ (obnova). Bez tohto riadku by to bola dekorácia — komentár
    // bez hodnoty (rovnaký vzor ako `restore_txn`, rest_accounts.rs:2435).
    data.insert("trashed_on".into(), Value::Null);
    Ok(Json(submit(
        &st,
        &book_id,
        &who,
        "category_trash",
        Value::Object(data),
        None,
    )?))
}
