//! REST čítacia **aj zápisová** cesta rozpočtov (F18j **rez 3**, MYHSN-85 /
//! WI 61; zápis WI 336).
//!
//! # Prečo sken logu, nie SELECT z tabuľky
//! Rozpočet sa **nematerializuje** — rez 2 definoval `apply` ako no-op,
//! lebo materializácia by bola nová tabuľka, teda migrácia V15 (D-100).
//! Autoritou je ledger kanál `fin:<book_id>`; čítací pohľad skladá
//! [`super::budgets::current_budgets`] (precedent `plans::plan_from_data`,
//! WI 59). **Žiadna nová tabuľka, žiadna migrácia, žiadny nový op typ** —
//! táto vrstva len **číta** to, čo už zapisuje `submit_core`.
//!
//! # Peniaze na drôt (D-68/D-74/D-75)
//! Suma v logu je kanonický desatinný text; na drôt ide **i64 v najmenších
//! jednotkách ako reťazec** (`amount_minor`), mierka ide **z
//! `currency_scale` knihy** — nikdy z predpokladanej `2`, nikdy `f64`.
//! Ak by rozpočet v logu nesedel aktuálnej mene knihy (mena knihy sa dá
//! zmeniť nastaveniami **po** zápise), riadok sa z výpisu **vynechá** a
//! odpoveď ho **aditívne nahlási** v `skipped_currency_mismatch` so
//! statusom 200 — WI 420, rozhodnutie riaditeľa **#4894** (voľba B): jeden
//! zlý riadok nesmie používateľovi zobrať celý zoznam, keď nezhoda vznikla
//! povolenou operáciou. Pôvodné 400 s kódom `budget_currency` (rez 1) je z
//! tejto cesty preč. Škálová nezhoda (overflow sumy) ostáva hlasné 400
//! `currency_scale` — tam tichá cesta neexistuje.
//!
//! # Stránkovanie
//! Row-value keyset po quadrupli `(year, month, category_id, budget_id)`
//! — žiadne `OFFSET` (merané v spike F18.0: keyset 10,9 ms vs OFFSET
//! 40,4 ms). Cursor je **celá quadruplia alebo nič**: polovičný cursor by
//! bol nejednoznačný a hlási 400 `keyset_incomplete` (precedent
//! `rest_payees::search_payees`). Strop stránky je konštanta [`STROP`] a
//! odpoved ho hlási spolu s `has_more` (WI 65: stránka bez stropu je
//! nedokončená funkcia).
//!
//! # Rolová matica
//! Čítanie je knižný pohľad ako ostatné GET — **každá rola člena**
//! (owner/manager/accountant/member/reader) číta; neverejník nedostane ani
//! 403, ale 404 `book_not_found` (kniha pre neho neexistuje, D-36).
//! Zápisy ostávajú len Vlastník/Správca (rez 2, matica `role_allows`).
//!
//! # Zápisová cesta (WI 336) — prečo PUT na kolekcii, nie na `/{id}`
//! `budget_set` je **upsert kľúčovaný `budget_id`** a `budget_id` **nesie
//! operácia sama** (`budgets::validate_shape` → `req_uuid`): na WS ho volajúci
//! posiela v `data`. REST telo preto mapuje na payload opu **1:1** (D-37 —
//! druhá definícia tvaru na HTTP vrstve je zakázaná) a `budget_id` je pole
//! tela, nie cesta. Existujúci GET je navyše **len kolekciový** — item cesta
//! `GET …/budgets/{id}` neexistuje, takže `PUT …/budgets/{id}` by deklaroval
//! item zdroj, ktorý sa nedá prečítať. `DELETE …/budgets/{id}` naopak je:
//! payload `budget_delete` je práve `{budget_id}`, teda parameter cesty mapuje
//! 1:1 na celé `data` a telo DELETE nepotrebuje (rovnaký vzor ako
//! `DELETE …/payees/{p}`). Práva rozhodujú **tá istá matica** ako pri WS
//! bráne (`role_allows`, owner/manager) — handler predkontrolou
//! `require_manager` vráti neverejníkovi 404 `book_not_found` a členovi bez
//! práva 403 `not_manager`; `budgets::gate` v `submit_core` to istý pravidlo
//! znova v transakcii (D-37: REST ani WS sa nemôžu rozísť).

use super::accounts::amount_to_minor;
use super::budgets::{self, view_key, BudgetSpec};
use super::rest_accounts::{submit, CodedJson};
use super::{caller, db_err, lock, store_err, ApiError, ModuleRouterState};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use rusqlite::params;
use serde::Deserialize;
use serde_json::{json, Map, Value};

/// Tvrdý strop stránky — rovnaká hranica ako `/transactions` (WI 65).
/// Viac položiek odpoved nikdy neobsahuje; klient to vie z poľa `limit`.
const STROP: u32 = 500;

/// Default stránky (rovnaká hodnota ako pri transakciách — jeden zvyk pre
/// všetky výpisy, nie tri).
const DEFAULT_LIMIT: u32 = 100;

/// Kód vynechanej riadky v `skipped_currency_mismatch` (WI 420, #4894).
/// Klient rozlišuje podľa tohto **kódu** (D-127), nie podľa textu — text
/// vety sa môže prepísať, kód nie.
const SKIPPED_CURRENCY_CODE: &str = "budget_currency_mismatch";

/// Strop ukážky v `skipped_currency_mismatch.items` (WI 438). Kniha s
/// tisícom riadkov v zastaranej mene by inak odniesla tisíce objektov v
/// **každom** volaní. `count` sa stropom **nemení** — ten naďalej platí pre
/// celú kolekciu (D-37: FE si nesmie `count` odvodzovať z `items.length`).
/// Orezaná ukážka je prvých N v deterministickom poradí `view_key`
/// (zoradenie garantuje `budgets::fold_budget_ops`) a odpoveď to hlási
/// vždy-prítomným boolean poľom `items_truncated` (D-127: klient sa
/// rozhoduje podľa pola, nie podľa prítomnosti kľúča). Hodnotu pinoval
/// test, nie komentár — `wi438_nad_stropom_items_orezu_priznak_true`
/// (`crates/node/tests/finance_wi61_budgets_read.rs`).
const SKIPPED_ITEMS_STROP: usize = 20;

/// Dopyt na výpis. Všetky hodnoty sú `Option<String>`: typované polia by
/// axum pri smeti vrátil plain-text 400 **bez kódu** a klient by nevedel,
/// čo pokazil (D-64). Uzol parsuje sám a vracia kód.
#[derive(Deserialize)]
pub struct BudgetListQuery {
    /// Filter obdobia: rok. Prázdna hodnota = žiadny filter (aditívne
    /// správanie starších klientov).
    #[serde(default)]
    pub year: Option<String>,
    /// Filter obdobia: mesiac 1..=12.
    #[serde(default)]
    pub month: Option<String>,
    /// Filter kategórie — existencia sa overuje (tichá prázdna množina
    /// by klientovi tvrdila, že kategória existuje a je len prázdna;
    /// rovnaké rozhodnutie ako filter transakcií).
    #[serde(default)]
    pub category_id: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
    /// Keyset cursor: quadruplia `(year, month, category_id, budget_id)`
    /// posledného riadku predchádzajúcej stránky. Všetky štyri alebo žiadny.
    #[serde(default)]
    pub after_year: Option<String>,
    #[serde(default)]
    pub after_month: Option<String>,
    #[serde(default)]
    pub after_category_id: Option<String>,
    #[serde(default)]
    pub after_budget_id: Option<String>,
}

/// `Option<String>` → nepárlne `i64` v rozsahu; prázdna hodnota = `None`
/// (žiadny filter). Mimo rozsahu **konkrétny kód**, nie 422 fallback:
/// filter je chyba dopytu, nie stav knihy.
fn parse_bounded(
    name: &str,
    raw: &Option<String>,
    lo: i64,
    hi: i64,
    code: &'static str,
) -> Result<Option<i64>, ApiError> {
    let Some(value) = raw.as_deref().filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    value
        .parse::<i64>()
        .ok()
        .filter(|v| (lo..=hi).contains(v))
        .map(Some)
        .ok_or_else(|| {
            ApiError::coded(
                StatusCode::BAD_REQUEST,
                format!("parameter `{name}` musí byť celé číslo {lo}..={hi}"),
                code,
            )
        })
}

/// `GET /m/finance/books/{b}/budgets` — čítací pohľad na **aktuálne**
/// rozpočty knihy (posledný fakt na `budget_id`; história v logu zostáva,
/// pohľad ju neukazuje). Zoradenie `(year, month, category_id, budget_id)`
/// vzostupne, keyset cursor tou istou quadrupliou.
pub async fn list_budgets(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Query(q): Query<BudgetListQuery>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    // čítať smie každá rola člena; neverejník → 404 (kniha neexistuje)
    super::require_member(&store, &book_id, &who.account)?;

    // --- filtre: zlý filter má konkrétny kód, nie 422 `rejected` ---------
    let year = parse_bounded("year", &q.year, 1, 9999, "budget_period")?;
    let month = parse_bounded("month", &q.month, 1, 12, "budget_period")?;
    let category = q.category_id.as_deref().filter(|s| !s.is_empty());
    if let Some(cat) = category {
        let known: bool = store
            .read_conn()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM fin_category WHERE book_id = ?1 AND category_id = ?2)",
                params![&book_id, cat],
                |r| r.get(0),
            )
            .map_err(db_err)?;
        if !known {
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                "kategória filtra neexistuje",
                "category_not_found",
            ));
        }
    }

    // --- cursor: celá quadruplia alebo nič (D-64: nejednoznačnosť hlási) --
    let cursor_present = [
        &q.after_year,
        &q.after_month,
        &q.after_category_id,
        &q.after_budget_id,
    ]
    .iter()
    .filter(|p| p.as_ref().is_some_and(|s| !s.is_empty()))
    .count();
    let cursor = if cursor_present == 0 {
        None
    } else if cursor_present < 4 {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "keyset cursor je štvorica (after_year, after_month, after_category_id, \
             after_budget_id) — chýbajú zložky, polovičný cursor je nejednoznačný",
            "keyset_incomplete",
        ));
    } else {
        let y = parse_bounded("after_year", &q.after_year, 1, 9999, "keyset_incomplete")?
            .expect("prítomná hodnota už bola parsnutá");
        let m = parse_bounded("after_month", &q.after_month, 1, 12, "keyset_incomplete")?
            .expect("prítomná hodnota už bola parsnutá");
        Some((
            y as i32,
            m as u8,
            q.after_category_id.as_deref().unwrap_or_default(),
            q.after_budget_id.as_deref().unwrap_or_default(),
        ))
    };

    let limit = q.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, STROP);

    // Mena a mierka **knihy** (D-74/D-75): mierku neurčuje operácia ani
    // tichá `2` — na drôt ide toľko miest, koľko deklaruje `currency_scale`.
    let (book_cur, scale): (String, i64) = store
        .read_conn()
        .query_row(
            "SELECT currency, currency_scale FROM fin_book WHERE book_id = ?1",
            params![&book_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(db_err)?;

    let rows = budgets::current_budgets(&store, &book_id).map_err(store_err)?;

    // Filter + keyset + stránka — nad **zoradenou** množinou, porovnanie
    // je tou istou quadrupliou ako ORDER (jedno pravidlo, nemôže sa rozísť).
    let filtered: Vec<&BudgetSpec> = rows
        .iter()
        .filter(|s| {
            year.is_none_or(|y| s.year as i64 == y)
                && month.is_none_or(|m| s.month as i64 == m)
                && category.is_none_or(|c| s.category_id == c)
                && cursor.is_none_or(|c| view_key(s) > c)
        })
        .collect();
    // WI 420 (rozhodnutie riaditeľa #4894, voľba B): riadok v inej mene než
    // kniha sa z výpisu **vynechá** a odpoveď ho **aditívne nahlási** —
    // jeden zlý riadok nesmie zobrať celý zoznam, lebo nezhoda vznikla
    // povolenou operáciou (zmena meny knihy). Status ostáva 200; 400 s
    // kódom `budget_currency` nad celou kolekciou (rez 1) z tejto cesty
    // mizne. Klient rozlišuje podľa **kódu** `budget_currency_mismatch`
    // (D-127), nie podľa textu.
    //
    // Zoznam vynechaných platí pre **celú kolekciu** (filter + cursor),
    // nie pre stránku — preto sa triedenie robí PRED stránkovaním a
    // `has_more` sa počíta nad platnými riadkami (rozhodnutie #4894).
    let mut skipped: Vec<Value> = Vec::new();
    let mut valid: Vec<&BudgetSpec> = Vec::with_capacity(filtered.len());
    for s in filtered {
        if s.currency != book_cur {
            skipped.push(json!({
                "budget_id": s.budget_id,
                "code": SKIPPED_CURRENCY_CODE,
            }));
        } else {
            valid.push(s);
        }
    }
    let skipped_count = skipped.len();
    // WI 438: `items` je len **ukážka** vynechaných riadkov — orezaná na
    // prvých [`SKIPPED_ITEMS_STROP`] v deterministickom poradí `view_key`
    // (`fold_budget_ops` triedi pred stránkovaním, takže orezanie je pri
    // každom volaní rovnaké). `count` ostáva počet pre **celú kolekciu**
    // (#4894, D-37): nesmie sa stať dĺžkou orezaného zoznamu. Príznak
    // `items_truncated` je vždy-prítomné boolean pole (štýl `has_more`),
    // nie podmienený kľúč — D-127.
    let items_truncated = skipped_count > SKIPPED_ITEMS_STROP;
    if items_truncated {
        skipped.truncate(SKIPPED_ITEMS_STROP);
    }

    // `has_more` je presný (množinu máme celú v pamäti), nie horný odhad
    // ako pri SQL ceste — o to je odpoved úprimnejšia. Od WI 420 počita
    // nad **platnymi** riadkami: vynechane riadky nie su stranka.
    let has_more = valid.len() > limit as usize;
    valid.truncate(limit as usize);

    let mut items: Vec<Value> = Vec::with_capacity(valid.len());
    for s in valid {
        // WI 332: veta ide klientovi (400) — miena rozpočtu je tu v scope,
        // overflow veta ju ukáže (`... EUR`). Miena sa sem uz dostane len
        // zhodna s knihou (WI 420), takže 400 `currency_scale` je len
        // pre skalovy overflow, nie pre nezhodu meny.
        let minor = amount_to_minor(&s.amount, scale as u8, Some(&s.currency))
            .map_err(|e| ApiError::coded(StatusCode::BAD_REQUEST, e.reason, "currency_scale"))?;
        items.push(json!({
            "budget_id": s.budget_id,
            "category_id": s.category_id,
            "year": s.year,
            "month": s.month,
            // D-68: i64 minor units na drôt ako reťazec (JSON number by
            // pre i64 mimo f64 presnosť stratil); mierka ide s ňou
            "amount_minor": minor.to_string(),
            "currency": s.currency,
            "currency_scale": scale,
            "note": s.note,
        }));
    }

    Ok(Json(json!({
        "items": items,
        "count": items.len(),
        // WI 65: klient bez čítania dokumentácie vie strop aj to, či
        // nasleduje ďalšia stránka
        "limit": limit,
        "has_more": has_more,
        // WI 420 (#4894): aditívne pole — vynechané riadky v inej mene,
        // `count` aj `items` platia pre celú kolekciu (filter + cursor),
        // nie len pre stránku. FE pár (D-69) rieši M2.
        // WI 438: `items` je orezaná ukážka (strop `SKIPPED_ITEMS_STROP`),
        // `count` zostáva plný počet kolekcie; `items_truncated` povie
        // klientovi, či za ukážkou nasledujú ďalšie (vždy-prítomné pole).
        "skipped_currency_mismatch": {
            "count": skipped_count,
            "items": skipped,
            "items_truncated": items_truncated,
        },
    })))
}

// ============================================================================
// Zápisová cesta (WI 336) — tenká REST brána nad existujúcimi opmi
// `budget_set` / `budget_delete` (WI 61). Žiadny nový op, žiadna migrácia,
// žiadna perzistencia tu: každá mutácia ide cez `submit` = append + `parse_op`
// Live + `gate_op` + `apply_op` v jednej SQLite transakcii (D-35/D-37).
// ============================================================================

/// Telo `PUT /m/finance/books/{b}/budgets` — mapuje na `data` operácie
/// `budget_set` **1:1** (D-37: REST netvorí druhú definíciu tvaru; tvar
/// `budget_id`/`category_id` (UUID), rozsahy obdobia a kanonickú sumu strážia
/// `budgets::validate_shape` a `gate`, nie DTO).
///
/// `deny_unknown_fields` nie je dekorácia (WI 149, D-64): preklep v kľúči by
/// inak znamenal 200 a presvedčenie klienta, že rozpočet uložil — pritom sa
/// nestalo nič. `expected_version` tu **nie je**: rozpočet nemá materializovaný
/// riadok s verziou (`apply` je no-op, D-100), takže prijать kľúč, ktorý nik
/// neporovnáva, by tvrdil optimistickú kontrolu, ktorá neexistuje (rozhodnutie
/// #1730, precedent `category_rename`).
///
/// Peniaze: `amount` je **kanonický desatinný text** (tá istá definícia ako
/// `txn_create`, D-35 — nikdy JSON číslo / `f64`). Mierku neurčuje telo ani
/// tichá `2` — brána ju vynucuje voči `currency_scale` knihy (D-74/D-75) a
/// čítací pohľad ju posiela ako `amount_minor` reťazec i64 minor (D-68).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BudgetSetBody {
    /// UUID rozpočtu — **upsert kľúč**. Klient ho volí sám (rovnako ako na WS
    /// ceste, kde ho vyžaduje `validate_shape`); druhý `PUT` s tým istým
    /// `budget_id` prepíše plán, nezaloží druhý.
    pub budget_id: String,
    pub category_id: String,
    pub year: i64,
    pub month: i64,
    /// Suma hlavnej jednotky ako kanonický desatinný text (D-68: nikdy JSON
    /// číslo — `f64` by stratil presnosť a druhú definíciu peňazí, D-35).
    pub amount: String,
    /// Musí sa rovnať **mene knihy** — rez 1 uzavrel, že riadok v inej mene je
    /// chyba (`budget_currency` 400), nie tichá konverzia.
    pub currency: String,
    /// Voľná poznámka ≤ 500 znakov (stráž `validate_shape`). Pri PUT platí
    /// absencia = **bez poznámky** (celý plán sa nahrádza, nie patchuje).
    #[serde(default)]
    pub note: Option<String>,
}

/// `PUT /m/finance/books/{b}/budgets` — založí **alebo prepíše** rozpočet
/// (upsert kľúčovaný `budget_id`, ktorý nesie operácia).
///
/// Status je **200** aj pri prvom zápise: uzol nedokáže bez ďalšieho čítania
/// a bez súbežnej istoty rozlíšiť „zakladám“ od „prepíšem“ (log je append-only
/// a `budget_delete` medzi dvomi `budget_set` je legálna sekvencia) — 201 by
/// tvrdilo vec, ktorú uzol nepozná. Ack je `{op_id, seq, record_hash}` ako
/// pri ostatných zápisoch; aktuálny rozpočet si klient prečíta GET výpisom.
pub async fn put_budget(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    CodedJson(req): CodedJson<BudgetSetBody>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    // neverejník → 404 `book_not_found` (kniha pre neho neexistuje, D-36);
    // accountant/member/reader → 403 `not_manager` (matica `role_allows`,
    // ten istý kód ako WS brána `budgets::gate`, D-37)
    super::require_manager(&store, &book_id, &who.account, "budget_set")?;
    drop(store);
    let mut data = Map::new();
    data.insert("budget_id".into(), json!(req.budget_id));
    data.insert("category_id".into(), json!(req.category_id));
    data.insert("year".into(), json!(req.year));
    data.insert("month".into(), json!(req.month));
    data.insert("amount".into(), json!(req.amount));
    data.insert("currency".into(), json!(req.currency));
    if let Some(note) = req.note {
        data.insert("note".into(), json!(note));
    }
    // `expected_version` = `None`: operácia ho nad rozpočtom nikde nečíta
    // (D-74 — nečítaný parameter by tvrdil kontrolu, ktorá neexistuje).
    Ok(Json(submit(
        &st,
        &book_id,
        &who,
        "budget_set",
        Value::Object(data),
        None,
    )?))
}

/// `DELETE /m/finance/books/{b}/budgets/{id}` — odvolá rozpočet (operácia
/// `budget_delete`, `apply` no-op; čítací pohľad ho od tohto faktu už neukáže,
/// história zostáva v logu — D-35, nie fyzické zmazanie).
///
/// `budget_id` berieme z **cesty**: payload `budget_delete` je práve
/// `{budget_id}`, takže parameter mapuje 1:1 na celé `data` a dve pravdy o
/// tom, ktorý rozpočet sa maže, nevznikajú (rovnaký argument ako
/// `DELETE …/payees/{p}`). Opakovaný DELETE je idempotentný tombstone — druhý
/// `budget_delete` na ten istý `budget_id` je platná operácia a pohľad
/// ostáva prázdny (merané testom `wi336_delete_zmizuje_a_druhy_delete_drzi_idempotenciu`).
pub async fn delete_budget(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, budget_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    super::require_manager(&store, &book_id, &who.account, "budget_delete")?;
    drop(store);
    let mut data = Map::new();
    data.insert("budget_id".into(), json!(budget_id));
    Ok(Json(submit(
        &st,
        &book_id,
        &who,
        "budget_delete",
        Value::Object(data),
        None,
    )?))
}
