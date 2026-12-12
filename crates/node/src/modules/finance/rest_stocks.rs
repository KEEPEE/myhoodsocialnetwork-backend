//! REST dvere nad investičnými tabuľami — WI 350 (F18l) **MR b, čítanie aj
//! zápis**.
//!
//! Rez 1 priniesol tabule `fin_stock`/`fin_trade`/`fin_price` (migrácia
//! V23) a sedem opov, ktoré do nich píšu. Tento modul pridáva **dvere**
//! nad ne — štyri GET a päť POST. Žiadne pravidlá tu nevznikajú: tvar
//! rieši `parse_op` → `investments::validate_shape`, stav a rolu
//! `investments::gate`, a append + validáciu + bránu + aplikáciu v **tej
//! istej SQLite transakcii** nesie `rest_accounts::submit` (D-35/D-37) —
//! odmietnutie nezanechá dieru v logu. Šablónou je `rest_assets.rs`
//! (WI 349, tá istá rodina kariet), nie vlastný návrh:
//!
//! * čítanie = `super::require_member` → 404 `book_not_found` pre
//!   nečlena (existencia cudzej knihy sa netvrdí ani nepopiera);
//!   žiadna rola `not_manager` — tu sa len číta,
//! * **zápis = `rest_accounts::require_action`** s menom operácie, teda tá
//!   istá matica ako na WS (`role_allows`, `finance.rs:3046-3052`) a ten
//!   istý **kód**: všetkých sedem investičných write opov
//!   (`investments::INVESTMENT_OP_TYPES`) spravuje Vlastník/Správca a
//!   odmietnutie rolou nesie `not_manager` — **jeden riadok matice, jeden
//!   kód** (rozhodnutie riaditeľa pre WI 350, #5037; D-37, D-127). Kód
//!   vyberá [`is_investment_write_op`], nie predikát menujúci len `stock_*`.
//!   Do zlúčenia MR 130!250 (`role-allows-invest-manager`) na tejto báze
//!   `trade_*`/`price_set` Účtovníkovi aj Členovi **prechádzajú**: mení sa
//!   hladina matice, nie kód, ktorý REST pri odmietnutí vydá,
//! * akcia, ktorá v knihe nie je (neexistuje, **alebo patrí inej
//!   knihe**) → 404 `stock_not_found`, ten istý kód ako brána v
//!   `investments.rs` (`stock_not_found: akcia neexistuje`). Klient
//!   rozlišuje **kódom**, nie vetou (D-127).
//!
//! # Kódy brány na HTTP (D-127)
//! `submit` posunie odmietnutie na `rest_accounts::reject()`, ktorej tabuľka
//! `REJECT_CODES` neobsahuje **žiadnu** z investičnej abecedy. Počet jej
//! hlavičiek sa tu zámerne nečísluje: je to odvodená hodnota rastúceho zoznamu,
//! ktorú nik neudržiava, a prameňom je konštanta sama — rozhodnutie WI 444
//! (stráž `straz_komentar_ncisluje_reject_codes` v `rest_accounts.rs`). Tá
//! sice scanuje len `rest_accounts.rs` a `error_envelope.rs`, ale jej dôvod
//! platí aj pre tento súbor, preto tu číslo nie je ani „zmerane 158". Bez
//! mapovania by kolízia
//! `stock_exists`/`trade_exists`/`lot_exists`/`price_exists` aj chýbajúca
//! akcia dostali 422 `rejected` — strojovo nerozlíšiteľne (presne tá
//! medzira, ktorú WI 149/WI 162 popisujú na iných rodinách). Mapuje ich
//! [`map_gate_reject`]: v tomto module, nie v zdieľanej tabuľke, lebo
//! `REJECT_CODES` je jedno miesto pre celý modul a **poradie v ňom je
//! semantika** (D-126: nový head vložený do stredu môže ukradnúť
//! `contains` match inému kódu). `not_manager`/`not_member` (403) a
//! `expected_version` (409) v tabuľke **už sú** — mapovanie im nesmie
//! preskočiť, preto ich tu neopakujeme.
//!
//! # Peniaze a kusy na drôte (D-35/D-68)
//! `units`, `unit_price`, `price` sú v tabuli kanonický desatinný TEXT a
//! reťazec ostávajú; `gross_minor`, `commission_minor`, `amount_minor`
//! sú v tabuli INTEGER minor units a na drôte idú **reťazcom** — mená
//! stĺpcov s príponou `_minor` menujú mieru (D-68), presne ako
//! `value_minor` pri majetkoch. JSON číslo by ticho zmenilo skladovaný
//! typ. `currency_scale` nie je peniaze, to ostáva číslo.
//!
//! # Poloha: `units` áno, `cost_total` vynechaný (nie lenivosťou)
//! `units` = Σ kusy nákupov − Σ kusy predajov. Sčítava `rust_decimal`
//! doménovými funkciami (`rate_from_text`/`rate_to_text`), nikdy
//! `SUM(CAST(... AS REAL))` — REAL agregát by porušil D-35 presne tam,
//! kde sa chyba najťažšie hľadá. Transfer vetva DDL existuje, ale žiadny
//! op rezu 1 ju nezapíše (`MIGRATION_V23`), takže buy/sell sú pre celý
//! súčasný log úplné.
//! `cost_total` zvyšný základ nákladu **z LOTov spoľahlivo nesčítať**:
//! predaj ho odoberá FIFO vrstvami s vlastným zaokrúhlením
//! (`stock.rs::consume_fifo`, rozhodnutie #4840) a vymyslieť ho vzorcom
//! zo súčtov by bola druhá pravda o náklade (D-37). Kľúč preto v
//! odpovedi **nie je** — karta žiada nevymýšľať.
//!
//! # Uzavreté akcie: `version` ide na drôt, ale bez rady
//! `closed_at` na `fin_stock` nie je (#4840); jediná stopa uzavretia je
//! inkrementácia `version` pri `stock_close`/`stock_reopen`. **Z DDL sa
//! nedá istiť, že párna `version` znamená uzavretú**: DDL nemá `CHECK`
//! na párnosť a brána `stock_close` nekontroluje, či akcia už uzavretá
//! je — dvojité uzavretie by paritu otočila. Zoznam preto vracia všetky
//! akcie (uzavreté aj otvorené, karta to žiada) **bez rady a bez
//! filtra** a na drôt posiela surové `version`; derivovať z neho
//! `closed` príznak tu nikde netvrdím.
//!
//! # `close`/`reopen`: `expected_version` je na dverách **povinný**
//! Poznámka N3 z review 130!244. Brána kontroluje verziu len keď ju
//! operácia nesie (`accounts::ensure_version`, `accounts.rs:2259` — pri
//! absencii je no-op), takže bez požiadavky na dverách by dva concurrent
//! `close` otočili paritu dvakrát a nik by sa nedozvedel, ktorá verzia sa
//! menila. Na `trade_*` a `price_set` sa verzia **neposiela ani
//! nevyžaduje**: `fin_trade`/`fin_price` `version` nemajú (riadok je
//! nemenný, #4840) a prijать kľúč, ktorý nik neporovnáva, by tvrdil
//! optimistickú kontrolu, ktorá neexistuje (precedens `budget_set`,
//! #1730). Sémantiku dvojitého uzavretia rieši karta **428** a iný
//! manažér — tu len mapujeme to, čo brána vydáva dnes.
//!
//! # Id menuje uzol (nie klient)
//! `stock_id`, `trade_id` aj `lot_id` generuje uzol (`uuid_v4`) a vracia
//! ich v `ack` — rovnaký dôvod ako `create_asset`/`create_txn: dve cesty k
//! jednej knihe sa nesmú rozísť v tom, kto menuje id. Dôsledok, ktorý si
//! treba povedať: `stock_exists`, `trade_exists` a `lot_exists` sú cez
//! tieto dvere **nedosiahnuteľné** (klient id nedáva, uzol ho volí
//! náhodne), na WS ceste a pri rebuild indexu (`fin_trade_lot`) žijú
//! ďalej. Ich mapovanie preto pinujú unit testy priamo na
//! [`map_gate_reject`] (vzor `reject_mapuje_account_immutable_a_nie_rejected`,
//! `rest_accounts.rs:3110`), nie HTTP; cez HTTP pinujeme to, čo
//! dosiahnuteľné je: `price_exists` (kľúč je `(stock_id, date)`),
//! `stock_not_found`, `not_manager`, `not_member` a `expected_version`.

use super::rest_accounts::{require_action, submit, CodedJson};
use super::{caller, db_err, lock, uuid_v4, ApiError, ModuleRouterState};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use finance_dom::{rate_from_text, rate_to_text};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::Deserialize;
use serde_json::{json, Map, Value};

/// Kľúčové stránkovanie zoznamu akcií — kurzor po `(name, stock_id)`,
/// nikdy OFFSET (rovnaké péro ako majetky a účty, D-64).
#[derive(Debug, Deserialize)]
pub struct StockListQuery {
    #[serde(default)]
    pub after_name: Option<String>,
    #[serde(default)]
    pub after_id: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
}

/// Kľúčové stránkovanie cien a obchodov — kurzor po dátume
/// (a `trade_id` pri obchodoch, ktorý je pri rovnakom dátume jediné
/// deterministické continuation).
#[derive(Debug, Deserialize)]
pub struct StockItemsQuery {
    #[serde(default)]
    pub after_date: Option<String>,
    #[serde(default)]
    pub after_id: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
}

/// Riadok `fin_stock` na drôte — **jediné miesto**, kde sa akcia mapuje na
/// JSON (D-37): detailová cesta [`stock_json`] aj zoznam [`list_stocks`]
/// mapujú tým istým helperom, takže sa nemôžu rozísť v kľúčoch ani typoch.
/// `stock_id` je stĺpec ako ostatné — vyberajú ho obe cesty (vzor
/// `asset_json`, ktorý ho má v SELECT tiež).
fn stock_json_from_row(r: &Row<'_>) -> rusqlite::Result<Value> {
    Ok(json!({
        "stock_id": r.get::<_, String>(0)?,
        "name": r.get::<_, String>(1)?,
        "symbol": r.get::<_, Option<String>>(2)?,
        "account_id": r.get::<_, String>(3)?,
        "note": r.get::<_, String>(4)?,
        "opened_on": r.get::<_, String>(5)?,
        "created_at": r.get::<_, i64>(6)?,
        "created_by": r.get::<_, String>(7)?,
        // surová verzia, bez derivovaného `closed` — pozri modulový
        // komentár k uzatvoreniu (párnosť z DDL neistím)
        "version": r.get::<_, i64>(8)?,
    }))
}

/// Detail jedného riadka `fin_stock`. Neexistujúci riadok → `{"stock_id": …}`
/// (volajúci rozlíši podľa chýbajúceho mena — vzor `asset_json`).
///
/// **WI 431 N1:** chyba databázy **nie je** chýbajúci riadok. Pôvodné
/// `.ok().unwrap_or_else(…)` zhltilo akúkoľvek chybu `prepare`/`query` a
/// volajúci z nej vyvodil 404 `stock_not_found` — obrazovka „akcia
/// neexistuje“ (D-127) by tvrdila nepravdu pri výpadku databázy. Vzor je
/// `accounts::account_scale_opt` (`accounts.rs:2505`): `.optional()`
/// rozlíši `QueryEmpty` (riadok nie je → marker) od skutočnej chyby
/// (`map_err(db_err)` → 500).
fn stock_json(conn: &Connection, book_id: &str, stock_id: &str) -> Result<Value, ApiError> {
    let row = conn
        .query_row(
            "SELECT stock_id, name, symbol, account_id, note, opened_on, created_at, created_by, version \
             FROM fin_stock WHERE book_id = ?1 AND stock_id = ?2",
            params![book_id, stock_id],
            stock_json_from_row,
        )
        .optional()
        .map_err(db_err)?;
    Ok(row.unwrap_or_else(|| json!({"stock_id": stock_id})))
}

/// Akcia patrí do knihy → OK; inak 404 `stock_not_found`. Nový čítací
/// SELECT — `investments::stock_row` súkromný a vracia iné stĺpce,
/// prepisovať ho nedáva zmysel (D-37: neprepisujem, čítam).
///
/// **WI 431 N1:** `.unwrap_or(false)` menilo chybu databázy na „akcia nie
/// je“ a dvere s ňou vrátili 404 `stock_not_found`. `QueryEmpty` je
/// „riadok nie je“ (404), chyba dopytu je 500 (`db_err`) — tá istá
/// distinkcia ako `account_scale_opt`.
fn ensure_stock(conn: &Connection, book_id: &str, stock_id: &str) -> Result<(), ApiError> {
    let known = conn
        .query_row(
            "SELECT 1 FROM fin_stock WHERE book_id = ?1 AND stock_id = ?2",
            params![book_id, stock_id],
            |_| Ok(true),
        )
        .optional()
        .map_err(db_err)?;
    if known.unwrap_or(false) {
        Ok(())
    } else {
        Err(ApiError::coded(
            StatusCode::NOT_FOUND,
            "akcia neexistuje",
            "stock_not_found",
        ))
    }
}

/// Znamienko každého `trade_type` v **kusovej** polohe — jediné miesto,
/// ktoré rozhoduje, či obchod pričítava (`+1`) alebo odčítava (`-1`).
/// **WI 431 N4:** stráž [`straz_units_held_zohladnuje_abecedu_ddl`] pinuje,
/// že každá hodnota `CHECK (trade_type …)` z migračného DDL je buď tu, alebo
/// ju DDL sám vylučuje z kusov (`units IS NULL` vo vlastnej `CHECK` vetve),
/// alebo je deklarovaná medzera v strážovi. Nový člen abecedy bez
/// rozhodnutého znamienka stráž **zastaví** — znamienko sa tu nedá
/// ticho zamietnuť.
const UNITS_SIGN: &[(&str, i8)] = &[("buy", 1), ("sell", -1)];

/// Kusy polohy: Σ `buy.units` − Σ `sell.units`, sčítané `rust_decimal`
/// (doménový parser, D-37 — žiadne vlastné parsovanie). Texty v tabuli
/// píše len `apply` normalizované, takže parsovanie nemôže zlyhať;
/// zlyhanie by znamenalo poškodenú projekciu a ide do 500, nie do 0.
///
/// **WI 431 N4:** `IN` list dopytu a tabuľa znamienok [`UNITS_SIGN`] musia
/// sedieť spolu (stráž to meria na oboch zdrojoch). Typ, ktorý dopyt prepustí
/// ale znamienko preň nie je, je **500**, nie tiché odčítanie —
/// podhodnotená poloha je nepozorovateľná, a práve preto sa nesmie stať
/// fallbackom.
fn units_held(conn: &Connection, book_id: &str, stock_id: &str) -> Result<String, ApiError> {
    let corrupt = || {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "fin_trade.units nie je kanonicke desatinne cislo",
        )
    };
    let mut total = rate_from_text("0").map_err(|_| corrupt())?;
    let mut stmt = conn
        .prepare(
            "SELECT trade_type, units FROM fin_trade \
             WHERE book_id = ?1 AND stock_id = ?2 AND trade_type IN ('buy', 'sell')",
        )
        .map_err(db_err)?;
    let rows = stmt
        .query_map(params![book_id, stock_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .map_err(db_err)?;
    for row in rows {
        let (kind, text) = row.map_err(db_err)?;
        let units = rate_from_text(&text).map_err(|_| corrupt())?;
        // WI 431 N4: znamienko výslovne z `UNITS_SIGN`; neznámy typ, ktorý
        // by dopyt prepustil, padá na 500 — nikdy tiché `- units`.
        let sign = *UNITS_SIGN
            .iter()
            .find(|(k, _)| *k == kind)
            .map(|(_, s)| s)
            .ok_or_else(|| {
                ApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("units_held: trade_type {kind:?} nema znamienko v UNITS_SIGN (WI 431 N4)"),
                )
            })?;
        total = if sign > 0 { total + units } else { total - units };
    }
    Ok(rate_to_text(total))
}

/// `GET /m/finance/books/{b}/stocks` — zoznam akcií knihy **vrátane
/// uzavretých** (uzavretie mení len `version`, filter ani rada sa z
/// párnosti nedá istiť — pozri modulový komentár). Kľúčový kurzor po
/// `(name, stock_id)`.
pub async fn list_stocks(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Query(q): Query<StockListQuery>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    super::require_member(&store, &book_id, &who.account)?;
    let limit = q.limit.unwrap_or(100).clamp(1, 500) as i64;
    let after_name = q.after_name.unwrap_or_default();
    let after_id = q.after_id.unwrap_or_default();
    let conn = store.read_conn();
    // **WI 431 N2:** jeden dopyt namiesto 1 + N. Pôvodný text vybral len
    // `stock_id` a každý riadok sa čítal znova per-id volaním stock_json —
    // pri limite 500 až 501 dopytov. Keyset predikát `(name, stock_id)`,
    // `ORDER BY name, stock_id` ani limit sa nesmú zmeniť (D-64); riadok
    // na JSON mapuje ten istý helper ako detail (D-37).
    let mut stmt = conn
        .prepare(
            "SELECT stock_id, name, symbol, account_id, note, opened_on, created_at, created_by, version \
             FROM fin_stock \
             WHERE book_id = ?1 \
               AND (?2 = '' OR (name, stock_id) > (?2, ?3)) \
             ORDER BY name, stock_id LIMIT ?4",
        )
        .map_err(db_err)?;
    // WI 431 N1: chyba v čítaní riadku je 500, nie tichý marker bez mena
    let items: Vec<Value> = stmt
        .query_map(params![book_id, after_name, after_id, limit], stock_json_from_row)
        .map_err(db_err)?
        .collect::<Result<_, _>>()
        .map_err(db_err)?;
    Ok(Json(json!({"items": items, "count": items.len()})))
}

/// `GET /m/finance/books/{b}/stocks/{s}` — detail akcie + poloha
/// (`units`); `cost_total` z LOTov spoľahlivo nesčítať → kľúč nevydáme
/// (modulový komentár). Akcia z inej knihy je `stock_not_found`, nie 500.
pub async fn get_stock(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, stock_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    super::require_member(&store, &book_id, &who.account)?;
    let conn = store.read_conn();
    let mut v = stock_json(conn, &book_id, &stock_id)?;
    if v.get("name").is_none() {
        return Err(ApiError::coded(
            StatusCode::NOT_FOUND,
            "akcia neexistuje",
            "stock_not_found",
        ));
    }
    v["units"] = json!(units_held(conn, &book_id, &stock_id)?);
    Ok(Json(v))
}

/// `GET /m/finance/books/{b}/stocks/{s}/prices` — história cien po
/// dátumoch. Cudzía/neexistujúca akcia je 404, nie prázdny zoznam:
/// prázdny zoznam by ticho tvrdil „akcia existuje, len nemá ceny“.
pub async fn list_prices(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, stock_id)): Path<(String, String)>,
    Query(q): Query<StockItemsQuery>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    super::require_member(&store, &book_id, &who.account)?;
    let conn = store.read_conn();
    ensure_stock(conn, &book_id, &stock_id)?;
    let limit = q.limit.unwrap_or(100).clamp(1, 500) as i64;
    let after_date = q.after_date.unwrap_or_default();
    let mut stmt = conn
        .prepare(
            "SELECT date, price, source, provider, created_at, created_by FROM fin_price \
             WHERE book_id = ?1 AND stock_id = ?2 AND (?3 = '' OR date > ?3) \
             ORDER BY date LIMIT ?4",
        )
        .map_err(db_err)?;
    let items: Vec<Value> = stmt
        .query_map(params![book_id, stock_id, after_date, limit], |r| {
            Ok(json!({
                "date": r.get::<_, String>(0)?,
                // D-35: cena je v tabuli kanonický TEXT — reťazec ostáva
                "price": r.get::<_, String>(1)?,
                "source": r.get::<_, String>(2)?,
                "provider": r.get::<_, Option<String>>(3)?,
                "created_at": r.get::<_, i64>(4)?,
                "created_by": r.get::<_, String>(5)?,
            }))
        })
        .map_err(db_err)?
        .collect::<Result<_, _>>()
        .map_err(db_err)?;
    Ok(Json(json!({"items": items, "count": items.len()})))
}

/// `GET /m/finance/books/{b}/stocks/{s}/trades` — obchody akcie
/// (nákupy, predaje, peňažné pohyby) po `(date, trade_id)`. Peniaze
/// reťazcom (D-68: `*_minor` menujú mieru), kusy a ceny desatinný
/// reťazec (D-35); `NULL` stĺpce vety `CHECK` ostávajú `null`.
pub async fn list_trades(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, stock_id)): Path<(String, String)>,
    Query(q): Query<StockItemsQuery>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    super::require_member(&store, &book_id, &who.account)?;
    let conn = store.read_conn();
    ensure_stock(conn, &book_id, &stock_id)?;
    let limit = q.limit.unwrap_or(100).clamp(1, 500) as i64;
    let after_date = q.after_date.unwrap_or_default();
    let after_id = q.after_id.unwrap_or_default();
    let mut stmt = conn
        .prepare(
            "SELECT trade_id, lot_id, trade_type, to_stock_id, date, units, unit_price, \
                    gross_minor, commission_minor, amount_minor, created_at, created_by \
             FROM fin_trade \
             WHERE book_id = ?1 AND stock_id = ?2 \
               AND (?3 = '' OR (date, trade_id) > (?3, ?4)) \
             ORDER BY date, trade_id LIMIT ?5",
        )
        .map_err(db_err)?;
    let items: Vec<Value> = stmt
        .query_map(
            params![book_id, stock_id, after_date, after_id, limit],
            |r| {
                Ok(json!({
                    "trade_id": r.get::<_, String>(0)?,
                    "lot_id": r.get::<_, Option<String>>(1)?,
                    "trade_type": r.get::<_, String>(2)?,
                    "to_stock_id": r.get::<_, Option<String>>(3)?,
                    "date": r.get::<_, String>(4)?,
                    "units": r.get::<_, Option<String>>(5)?,
                    "unit_price": r.get::<_, Option<String>>(6)?,
                    // D-68: minor units na drôte reťazec, nikdy JSON číslo
                    "gross_minor": r.get::<_, Option<i64>>(7)?.map(|v| v.to_string()),
                    "commission_minor": r.get::<_, Option<i64>>(8)?.map(|v| v.to_string()),
                    "amount_minor": r.get::<_, Option<i64>>(9)?.map(|v| v.to_string()),
                    "created_at": r.get::<_, i64>(10)?,
                    "created_by": r.get::<_, String>(11)?,
                }))
            },
        )
        .map_err(db_err)?
        .collect::<Result<_, _>>()
        .map_err(db_err)?;
    Ok(Json(json!({"items": items, "count": items.len()})))
}

// --- write dvere (MR b, druhá polovica) ------------------------------------

/// Kódy, ktoré investičná brána menuje **hlavičkou** vety
/// (`investments::gate`: `stock_exists` :570, `stock_not_found` :577/589/
/// 619/633, `trade_exists` :593/626, `lot_exists` :598, `price_exists`
/// :639; od WI 491 aj `stock_closed` z `ensure_stock_open`,
/// `stock_account_not_found` / `stock_account_closed` / `stock_account_type`
/// z `check_stock_account`), a ich HTTP. Triedy D-126: 409 = kolízia s
/// **unikátnym kľúčom** tabule (`stock_id`, `trade_id`, `lot_id`,
/// `(stock_id, date)`) alebo zápis do **uzavretej** akcie / účtu, 404 =
/// existencia riadku, 400 = referencia na účet nesprávneho druhu. Menovité
/// kódy štvorice z WI 491 určuje rozhodnutie riaditeľa #5653 (D-127).
/// Vety nechávame **doslovné** od brány — klient sa rozhoduje podľa poľa
/// `code` (D-127), text je pomôcka.
///
/// **Prečo táto štvorica je tu a nie v `REJECT_CODES`:** `submit` posunie
/// odmietnutie najprv na `reject()` a handler až potom aplikuje
/// `map_gate_reject` — táto smčka beží **ako posledná** a prepíše kód aj
/// status podľa hlavičky vety. Preto `stock_account_not_found` dostane
/// svoj kód aj keď `reject()` najprv vyhodnotila `account_not_found` (veta
/// obsahuje toto meno ako podslovu). Merané: žiadna z deviatich hlavičiek
/// tejto tabuľky nie je podslovom inej, preto poradie v nej pre tieto
/// hlavičky nerozhoduje a nové položky idú na **koniec** (D-126).
const GATE_HTTP: &[(&str, (StatusCode, &str))] = &[
    ("stock_exists", (StatusCode::CONFLICT, "stock_exists")),
    ("trade_exists", (StatusCode::CONFLICT, "trade_exists")),
    ("lot_exists", (StatusCode::CONFLICT, "lot_exists")),
    ("price_exists", (StatusCode::CONFLICT, "price_exists")),
    ("stock_not_found", (StatusCode::NOT_FOUND, "stock_not_found")),
    // WI 491 (rozhodnutie riaditeľa #5653): uzavretá akcia aj uzavretý
    // investičný účet sú konflikt so **stavom** knihy → 409; účet zlého
    // druhu je chyba referencie v dopyte → 400; chýbajúci účet je
    // existencia riadku → 404.
    ("stock_closed", (StatusCode::CONFLICT, "stock_closed")),
    (
        "stock_account_closed",
        (StatusCode::CONFLICT, "stock_account_closed"),
    ),
    (
        "stock_account_type",
        (StatusCode::BAD_REQUEST, "stock_account_type"),
    ),
    (
        "stock_account_not_found",
        (StatusCode::NOT_FOUND, "stock_account_not_found"),
    ),
];

/// Prevod odmietnutia z brány na kód, podľa ktorého sa klient rozhoduje
/// (D-127). Prichádza už ako výsledok `rest_accounts::reject()`, teda s
/// orezanými internými prefixmi a **zachovanou hlavičkou** kódu (N5) — tu
/// len dvíham status a pomenúvam kód. Neshoda = pôvodná chyba, teda
/// `not_manager`/`not_member`/`expected_version`/tvarové 422 si nechávajú
/// to, čo im dal `reject()`.
fn map_gate_reject(e: ApiError) -> ApiError {
    let veta = e.message().to_string();
    for (head, (status, code)) in GATE_HTTP {
        if veta.contains(head) {
            return ApiError::coded(*status, veta, code);
        }
    }
    e
}

/// D-68 na **vstupe**: minor sumy prichádzajú reťazcom (`*_minor` menuje
/// mieru), dátá operácie ich ale majú ako i64 — `investments::minor_of`
/// číta `Value::as_i64` a iný typ odmietne. Platný reťazec preto prevádzame;
/// neplatný prepustíme do dát ako reťazec, aby ho odmietol **doménový**
/// validátor tou istou vetou ako na WS ceste. Vlastný druhý validátor
/// čísla tu nevzniká (D-37).
fn minor_value(text: &str) -> Value {
    match text.parse::<i64>() {
        Ok(v) => json!(v),
        Err(_) => json!(text),
    }
}

/// Investičný **write** op — všetkých sedem, ktoré menuje
/// `investments::INVESTMENT_OP_TYPES`. Predikát potrebuje
/// `rest_accounts::require_action`, aby na 403 hlásil ten istý **kód** ako
/// WS (`investments::gate:560-561`) — inak by REST na tej istej role hlásil
/// `not_member` a WS `not_manager`, čo je presne rozchádzka, ktorú D-37
/// zakazuje a ktorú klient číta z kódu, nie z vety (D-127).
///
/// **Prečo všetkých sedem, nie len `stock_*`:** rozhodnutie riaditeľa pre
/// WI 350 (WI 432, #5037) má pre investičné zápisy **jeden riadok matice**
/// a ten nesie kód `not_manager`. Pôvodný stav (len tri `stock_*` v tomto
/// predikáte, `trade_*`/`price_set` mimo neho → `not_member`) bol drift
/// voči WS, nie vlastnosť rezu. Meno `is_manage_stock_op` by po rozšírení
/// **klamalo** — menuje „stock" a pritom pokrýva obchody a ceny, preto
/// `is_investment_write_op`.
///
/// Rodiny ho zvyčajne dodávajú samy (`assets::is_manage_asset_op:103`),
/// ale `investments.rs` je pre tento rez uzamknutý (karta 428, iný
/// manažér) — preto je tu, vedľa dverí, ktoré ho používajú, a integrný
/// test `wi350w_parity_not_manager_vsetkych_sedem_opov_sa_rovná_ws` ho
/// pinuje na skutočné odmietnutie brány, nie na opis.
pub(super) fn is_investment_write_op(op: &str) -> bool {
    matches!(
        op,
        "stock_create"
            | "stock_close"
            | "stock_reopen"
            | "trade_buy"
            | "trade_sell"
            | "trade_cash"
            | "price_set"
    )
}

/// Telo `POST …/stocks` — mapuje 1:1 na dáta operácie `stock_create`
/// (`STOCK_CREATE_KEYS`), **okrem** `stock_id`: ten generuje uzol (vzor
/// `create_asset`) a vráti ho v `ack`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewStock {
    pub name: String,
    pub account_id: String,
    pub opened_on: String,
    #[serde(default)]
    pub symbol: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
}

/// Telo `POST …/stocks/{s}/close` a `POST …/stocks/{s}/reopen`. Dáta
/// operácie majú len `stock_id` (`STOCK_STATE_KEYS`) — ten berie uzol z
/// **cesty**, autoritu má cesta nie telo (vzor `update_asset`). Dátum sa
/// operácia v reze 1 nenosí: `closed_at` na `fin_stock` nie je (#4840).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StockStateChange {
    /// **Povinný** na dverách (N3 z review 130!244) — vid hlavička modulu.
    /// Brána ho porovnáva s `version` riadku (`ensure_version`); chýba →
    /// 400 `expected_version_required`, nie tichá absencia.
    #[serde(default)]
    pub expected_version: Option<i64>,
}

/// Telo `POST …/stocks/{s}/trades`. **Jeden DTO na tri tvary a REST
/// nerozhoduje, ktoré pole je povinné** — rozhoduje
/// `investments::validate_shape` (`BUY_KEYS`/`SELL_KEYS`/`CASH_KEYS` sú
/// zrkadlo trojvetvového `CHECK` v `fin_trade`), D-37: druhá definícia
/// tvaru tu nevzniká. Pole, ktoré k tvaru nepatrí, odmietne
/// `reject_unknown_keys` kódom `unknown_field`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewStockTrade {
    /// `buy` | `sell` | `dividend`. **Operácia `trade_dividend`
    /// neexistuje** — dividend je `trade_cash` s `effect` (abeceda
    /// `CashEffect::ALL`, #4840). Karta menuje `trade_dividend`, brána ho
    /// nevydáva a `investments.rs` meniť nesmiem, preto menuje `effect`
    /// uzol z `trade_type`.
    pub trade_type: String,
    pub date: String,
    #[serde(default)]
    pub units: Option<String>,
    #[serde(default)]
    pub unit_price: Option<String>,
    /// minor jednotky, na drôte reťazec — vid [`minor_value`]
    #[serde(default)]
    pub commission_minor: Option<String>,
    /// minor jednotky pre `dividend` (`amount_minor` je stĺpec peňažných
    /// vetiev, kusy pri nich byť nesmú)
    #[serde(default)]
    pub amount_minor: Option<String>,
}

/// Telo `POST …/stocks/{s}/prices` — dáta `price_set` (`PRICE_KEYS`).
/// `price` je kanonický desatinný reťazec (D-35), `source`/`provider`
/// páruje `CHECK ((source = 'provider') = (provider IS NOT NULL))` —
/// kombináciu strážou brána a DDL, nie DTO (D-37).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewStockPrice {
    pub date: String,
    pub price: String,
    pub source: String,
    #[serde(default)]
    pub provider: Option<String>,
}

/// `POST /m/finance/books/{b}/stocks` — založí akciu (201).
///
/// Rola: Vlastník/Správca (403 `not_manager`), nečlen 404
/// `book_not_found`. `stock_id` generuje uzol a vráti ho v `ack` —
/// inak by klient operáciu potvrdil a nevedel, čoho sa týka (rovnaký
/// dôvod ako `create_asset`/`create_txn`).
pub async fn create_stock(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    CodedJson(req): CodedJson<NewStock>,
) -> Result<impl IntoResponse, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "stock_create")?;
    drop(store);
    let stock_id = uuid_v4();
    let mut data = Map::new();
    data.insert("stock_id".into(), json!(stock_id));
    data.insert("name".into(), json!(req.name));
    data.insert("account_id".into(), json!(req.account_id));
    data.insert("opened_on".into(), json!(req.opened_on));
    if let Some(v) = req.symbol {
        data.insert("symbol".into(), json!(v));
    }
    if let Some(v) = req.note {
        data.insert("note".into(), json!(v));
    }
    let mut ack = submit(
        &st,
        &book_id,
        &who,
        "stock_create",
        Value::Object(data),
        None,
    )
    .map_err(map_gate_reject)?;
    ack["stock_id"] = json!(stock_id);
    Ok((StatusCode::CREATED, Json(ack)))
}

/// `stock_close` a `stock_reopen` sú **tá istá dvere** s iným `op_type`:
/// dáta majú len `stock_id`, verziu nesie **operácia** nie `data`
/// (`submit` ju vkladá do obálky — prvý rez REST mal verziu v `data`
/// a test to chytil).
async fn change_stock_state(
    st: &ModuleRouterState,
    headers: &HeaderMap,
    book_id: &str,
    stock_id: &str,
    op_type: &'static str,
    expected_version: Option<i64>,
) -> Result<Value, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, headers)?;
    require_action(&store, book_id, &who, op_type)?;
    drop(store);
    let version = expected_version.ok_or_else(|| {
        ApiError::coded(
            StatusCode::BAD_REQUEST,
            format!("`expected_version` je pri {op_type} povinny — uzol nevie, ktorú verziu akcie klient menil"),
            "expected_version_required",
        )
    })?;
    submit(
        st,
        book_id,
        &who,
        op_type,
        json!({"stock_id": stock_id}),
        Some(version),
    )
    .map_err(map_gate_reject)
}

/// `POST /m/finance/books/{b}/stocks/{s}/close` — uzavrie akciu
/// (`stock_close`, inkrementuje `version`). 200: POST tu **nezakladá**
/// žiadny záznam, mení existujúci — 201 by tvrdilo, že pribudol riadok.
pub async fn close_stock(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, stock_id)): Path<(String, String)>,
    CodedJson(req): CodedJson<StockStateChange>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(
        change_stock_state(&st, &headers, &book_id, &stock_id, "stock_close", req.expected_version)
            .await?,
    ))
}

/// `POST /m/finance/books/{b}/stocks/{s}/reopen` — otvorí akciu
/// (`stock_reopen`). Pozor: brána **nekontroluje**, či bola akcia vôbec
/// uzavretá (#4840) — reopen otvorenej akcie paritu otočí. Sémantiku
/// rieši karta 428, nie tieto dvere.
pub async fn reopen_stock(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, stock_id)): Path<(String, String)>,
    CodedJson(req): CodedJson<StockStateChange>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(
        change_stock_state(&st, &headers, &book_id, &stock_id, "stock_reopen", req.expected_version)
            .await?,
    ))
}

/// `POST /m/finance/books/{b}/stocks/{s}/trades` — nákup, predaj alebo
/// dividend (201). Typ menuje **operáciu**, preto sa `trade_type` číta
/// skôr než rola: matica má pre investície dva riadky a bez operácie
/// nevieme, ktorý platí. Je to jediná kontrola, ktorá rolu predbehne, a
/// predbehne ju preto, že ju potrebuje.
pub async fn create_trade(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, stock_id)): Path<(String, String)>,
    CodedJson(req): CodedJson<NewStockTrade>,
) -> Result<impl IntoResponse, ApiError> {
    let op_type = match req.trade_type.as_str() {
        "buy" => "trade_buy",
        "sell" => "trade_sell",
        "dividend" => "trade_cash",
        other => {
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                format!("trade_type: je len buy | sell | dividend (prišlo {other:?})"),
                "trade_type",
            ))
        }
    };
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, op_type)?;
    drop(store);
    let trade_id = uuid_v4();
    // LOT nesie len nákup: `BUY_KEYS` ho vyžadujú, `SELL_KEYS`/`CASH_KEYS`
    // zakazujú a parciálny unikátny index `fin_trade_lot` drží jeho
    // jedinečnosť.
    let lot_id = (op_type == "trade_buy").then(uuid_v4);
    let mut data = Map::new();
    data.insert("trade_id".into(), json!(trade_id));
    if let Some(l) = &lot_id {
        data.insert("lot_id".into(), json!(l));
    }
    data.insert("stock_id".into(), json!(stock_id));
    data.insert("date".into(), json!(req.date));
    if op_type == "trade_cash" {
        data.insert("effect".into(), json!("dividend"));
    }
    for (k, v) in [("units", req.units), ("unit_price", req.unit_price)] {
        if let Some(v) = v {
            data.insert(k.into(), json!(v));
        }
    }
    for (k, v) in [
        ("commission_minor", req.commission_minor),
        ("amount_minor", req.amount_minor),
    ] {
        if let Some(v) = v {
            data.insert(k.into(), minor_value(&v));
        }
    }
    let mut ack = submit(&st, &book_id, &who, op_type, Value::Object(data), None)
        .map_err(map_gate_reject)?;
    ack["trade_id"] = json!(trade_id);
    if let Some(l) = &lot_id {
        ack["lot_id"] = json!(l);
    }
    Ok((StatusCode::CREATED, Json(ack)))
}

/// `POST /m/finance/books/{b}/stocks/{s}/prices` — cenový bod (201).
/// Bod sa **neprepisuje**: kľúč je `(stock_id, date)` a druhý zápis na
/// ten istý dátum je 409 `price_exists` (brána :639).
pub async fn create_price(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, stock_id)): Path<(String, String)>,
    CodedJson(req): CodedJson<NewStockPrice>,
) -> Result<impl IntoResponse, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "price_set")?;
    drop(store);
    let mut data = Map::new();
    data.insert("stock_id".into(), json!(stock_id));
    data.insert("date".into(), json!(req.date));
    data.insert("price".into(), json!(req.price));
    data.insert("source".into(), json!(req.source));
    if let Some(p) = req.provider {
        data.insert("provider".into(), json!(p));
    }
    let ack = submit(&st, &book_id, &who, "price_set", Value::Object(data), None)
        .map_err(map_gate_reject)?;
    Ok((StatusCode::CREATED, Json(ack)))
}

#[cfg(test)]
mod tests {
    use super::super::rest_accounts::reject;
    use super::*;
    use crate::modules::finance::{investments, sql_err};

    /// Reťaz `gate_op` → `sql_err` → `reject()` → `map_gate_reject()` je
    /// **tá istá**, akou prechádza skutočné odmietnutie v `submit_core`
    /// (`rest_accounts.rs:1761`). Vety sú doslovné hlavičky brány.
    async fn odmietnutie_brany(veta: &str) -> (StatusCode, Value) {
        let resp = map_gate_reject(reject(&sql_err(veta))).into_response();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    /// **Prečo unit test a nie HTTP (D-74):** `stock_id`, `trade_id` aj
    /// `lot_id` generuje uzol, takže ich kolíziu klient cez tieto dvere
    /// nedokáže vyvolať — tvrdiť o mapovaní niečo bez merania by bolo
    /// klamanie, preto sa meria priamo na funkcii, ktorá to rozhoduje
    /// (vzor `reject_mapuje_account_immutable_a_nie_rejected`).
    ///
    /// Meria obe strany: investičná kolízia nesmie padnúť na 422
    /// `rejected` a kód sa nesmie v obálke opakovať (D-127).
    #[tokio::test]
    async fn mapuje_investicne_kolizie_na_409_a_nie_na_422() {
        for (veta, kod) in [
            ("stock_exists: stock_id sa uz pouziva", "stock_exists"),
            ("trade_exists: trade_id sa uz pouziva", "trade_exists"),
            ("lot_exists: lot_id sa uz pouziva", "lot_exists"),
            (
                "price_exists: cena k tomuto datumu uz existuje (bod sa neprepisuje)",
                "price_exists",
            ),
        ] {
            let (status, v) = odmietnutie_brany(veta).await;
            assert_eq!(status, StatusCode::CONFLICT, "{veta} → {v}");
            assert_eq!(v["code"].as_str(), Some(kod), "kód pre {veta}: {v}");
            assert_eq!(
                v["error"].as_str().unwrap().matches(kod).count(),
                1,
                "kód sa v obálke opakuje: {v}"
            );
        }
    }

    /// `stock_not_found` z brány je 404 **s kódom**, nie 422 — a je to
    /// ten istý kód, čo vydávajú čítacie dvere (`ensure_stock`), teda
    /// klient rozlišuje jeden nedostatok akcie jedným kódom (D-127).
    #[tokio::test]
    async fn mapuje_stock_not_found_na_404() {
        let (status, v) = odmietnutie_brany("stock_not_found: akcia neexistuje").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{v}");
        assert_eq!(v["code"].as_str(), Some("stock_not_found"), "{v}");
    }

    /// **Negatívna strana mapovania a zmena abecedy (WI 491).** Hlavička
    /// `stock_not_found` nesmie ukradnúť kód referencii na účet — od WI 491
    /// má táto referencia **vlastnú hlavičku** `stock_account_not_found` a
    /// klient ju číta v poli `code` (rozhodnutie riaditeľa #5653, D-127).
    /// Pred WI 491 padala tá istá veta na `account_not_found` z
    /// `REJECT_CODES` — ide o zmenu abecedy pre klienta, nie o opravu testu.
    /// `not_manager`/`expected_version` si nechávajú svoj kód z
    /// `REJECT_CODES` — mapovanie im nesiahne do cesty.
    #[tokio::test]
    async fn mapovanie_nesmie_preskocit_susedne_kody() {
        let (status, v) =
            odmietnutie_brany("stock_account_not_found: ucet X v knihe neexistuje").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{v}");
        assert_eq!(v["code"].as_str(), Some("stock_account_not_found"), "{v}");

        let (status, v) = odmietnutie_brany("not_manager: role member nesmie stock_create").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{v}");
        assert_eq!(v["code"].as_str(), Some("not_manager"), "{v}");

        let (status, v) =
            odmietnutie_brany("expected_version: riadok je na verzii 3, operacia cakala 1").await;
        assert_eq!(status, StatusCode::CONFLICT, "{v}");
        assert_eq!(v["code"].as_str(), Some("expected_version"), "{v}");
    }

    /// **WI 491 — otočenie stráže z MR 130!272.** Karta WI 428 zakazovala
    /// nové mapovanie a stráž zakazovala hlavičku `stock_closed` v
    /// `GATE_HTTP`. Rozhodnutie riaditeľa #5653 (D-127) ju v karte WI 491
    /// **rozhlo**: obe uzavreté vety majú vlastný menovitý kód a **409**.
    /// Stráž preto od WI 491 vyžaduje, aby `stock_closed` v mape **bol** —
    /// jej absencia by vrátila 422 `rejected`, teda opak toho, čo karta
    /// rozhodla. Menovité kódy štvorice pinuje aj integrné meranie na
    /// dverách (`wi491_fixtury_gate_kodov_d69`) a fixtúry kontraktu.
    #[tokio::test]
    async fn odmietnutie_stock_closed_a_stock_account_closed_su_409_s_vlastnym_kodom() {
        assert!(
            GATE_HTTP.iter().any(|(head, _)| *head == "stock_closed"),
            "WI 491 (rozhodnutie #5653) nariaďuje mapovanie — `stock_closed` MUSÍ byť v GATE_HTTP"
        );

        let (stav_ucet, v_ucet) =
            odmietnutie_brany("stock_account_closed: ucet 'Brokerka' je uzavrety").await;
        let (stav_akcia, v_akcia) =
            odmietnutie_brany("stock_closed: akcia 'ACME Industries' je uzavrety").await;

        assert_eq!(
            stav_ucet,
            StatusCode::CONFLICT,
            "uzavretý účet je konflikt so stavom knihy, nie 422 `rejected`: {v_ucet}"
        );
        assert_eq!(
            v_ucet["code"].as_str(),
            Some("stock_account_closed"),
            "kód uzavretého účtu (#5653): {v_ucet}"
        );
        assert_eq!(
            stav_akcia,
            StatusCode::CONFLICT,
            "uzavretá akcia je konflikt so stavom knihy, nie 422 `rejected`: {v_akcia}"
        );
        assert_eq!(
            v_akcia["code"].as_str(),
            Some("stock_closed"),
            "kód uzavretej akcie (#5653): {v_akcia}"
        );

        let veta = v_akcia["error"].as_str().unwrap();
        assert!(
            veta.starts_with("stock_closed: "),
            "strojové meno je hlavička vety (D-127): {v_akcia}"
        );
        assert_eq!(
            veta.matches("stock_closed").count(),
            1,
            "kód sa v obálke nesmie opakovať (D-127): {v_akcia}"
        );
    }

    /// Hlavičky mapovania musia sedieť na vety, ktoré brána **doslovne**
    /// vydáva — inak mapovanie ticho prestane platiť pri preklepe v
    /// doméne. Stráž číta zdroj domény, nie jej kópiu.
    #[test]
    fn straz_hlavicky_mapovania_sedia_na_vety_brany() {
        let zdroj = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/modules/finance/investments.rs");
        let text = std::fs::read_to_string(&zdroj)
            .unwrap_or_else(|e| panic!("stráž nevie čítať {}: {e}", zdroj.display()));
        for (head, _) in GATE_HTTP {
            let doslovne = format!("\"{head}: ");
            assert!(
                text.contains(&doslovne),
                "brána nevydáva hlavičku {doslovne:?} — mapovanie GATE_HTTP je fikcia"
            );
        }
    }

    /// D-68: reťazec minor jednotiek ide do dát operácie ako i64,
    /// neplatný reťazec ostáva reťazec a odmietne ho **doména** (D-37 —
    /// druhý validátor tu nevzniká).
    #[test]
    fn minor_value_prevadza_platny_retazec_a_nesmie_klamat_o_neplatnom() {
        assert_eq!(minor_value("150"), json!(150));
        assert_eq!(minor_value("0"), json!(0));
        assert_eq!(minor_value("-5"), json!(-5), "zápornosť odmietne doména");
        assert_eq!(minor_value("15.5"), json!("15.5"), "not integer → doména");
        assert_eq!(minor_value(""), json!(""), "prázdny → doména");
    }

    /// Obálka, ktorú klient **skutočne uvidí** — `ApiError` nemá prístupové
    /// metódy na `status`/`code`, rovnaká meraná cesta ako
    /// [`odmietnutie_brany`]. Necoded chyba (500 z `db_err`) má plain-text
    /// telo, preto fallback.
    async fn chybova_obalka(e: ApiError) -> (StatusCode, Value) {
        let resp = e.into_response();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        let v = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| json!({ "text": String::from_utf8_lossy(&bytes) }));
        (status, v)
    }

    /// **WI 431 N1:** chyba databázy a chýbajúci riadok sú dve rôzne
    /// tvrdenia. Pôvodné `.ok().unwrap_or_else(…)` / `.unwrap_or(false)`
    /// z nich robili jedno: výpadok databázy klient čítal ako „akcia
    /// neexistuje“ (404 `stock_not_found`) a D-127 to poslal do obrazovky,
    /// ktorá tvrdí niečo, čo nie je pravda. Test meria na skutočných
    /// spojeniach a skutočných dopytoch:
    /// (a) tabuľa existuje, riadok nie → 404 `stock_not_found` (pôvodné
    ///     správanie, pinované — integrný cieľ `finance_wi350_stocks_read`
    ///     ho meria cez HTTP),
    /// (b) tabuľa `fin_stock` nie je → rusqlite **reálne** vráti
    ///     `no such table` → 500, nikdy 404.
    /// Chyba DB sa tu nepredstiera: je to chyba, ktorú tá istá veta naozaj
    /// vráti, keď tabuľa nie je. (Vyvolať ju nad živou schémou bez zásahu
    /// do produkčného kódu nemožno — preto táto dva-stavy stráž, nie
    /// simulácia.)
    #[tokio::test]
    async fn stock_read_rozlisi_chybu_db_od_chybajuceho_riadku() {
        // (a) riadok nie je → 404 `stock_not_found` (správanie sa nezmenilo)
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(investments::MIGRATION_V23).unwrap();
        let (status, body) =
            chybova_obalka(ensure_stock(&conn, "book-1", "neexistuje").unwrap_err()).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "chýbajúci riadok: {body}");
        assert_eq!(body["code"], "stock_not_found", "chýbajúci riadok: {body}");
        // `stock_json` nad chýbajúcim riadkom vráti marker bez mena —
        // `get_stock` z neho vyvodí ten istý 404 (druhý odsek funkcie).
        let marker = stock_json(&conn, "book-1", "neexistuje").unwrap();
        assert!(
            marker.get("name").is_none(),
            "marker chýbajúceho riadku: {marker}"
        );

        // (b) chyba DB: tabuľa `fin_stock` neexistuje → `prepare`/`query`
        // zlyhá na `no such table` → 500, nikdy 404.
        //
        // **WI 431 rez 2 (C):** doteraz sa tu asertoval len status — telo
        // sa zahadzovalo (`let (status, _)`). 500 z `db_err` je **nekódovaná**
        // (konvencia repozitára: `db_err` → `ApiError::new` a `api.rs:365`
        // posiela nekódovanú chybu ako **plain-text**, nie JSON obálku;
        // D-127 stráž prechádza len kódované obálky, táto medzi ne nepatrí).
        // Pinujeme teda skutočný sľub: **žiadny kľúč `code`** — strojový kód
        // by tvrdil obálku, ktorú uzol neniesol — a **text chyby je neprázdny**
        // (plain-text telo obaluje fallback helpera `chybova_obalka` pod
        // kľúč `text`).
        let broken = Connection::open_in_memory().unwrap();
        let (status, body) =
            chybova_obalka(ensure_stock(&broken, "book-1", "x").unwrap_err()).await;
        assert_eq!(
            status,
            StatusCode::INTERNAL_SERVER_ERROR,
            "chyba DB nesmie byť 404 (ensure_stock)"
        );
        assert!(
            body.get("code").is_none(),
            "nekódovaná 500 nesmie niesť strojový kód (ensure_stock): {body}"
        );
        assert!(
            !body["text"].as_str().unwrap_or_default().is_empty(),
            "500 musí niesť text chyby (ensure_stock): {body}"
        );
        let (status, body) = chybova_obalka(stock_json(&broken, "book-1", "x").unwrap_err()).await;
        assert_eq!(
            status,
            StatusCode::INTERNAL_SERVER_ERROR,
            "chyba DB nesmie byť 404 (stock_json)"
        );
        assert!(
            body.get("code").is_none(),
            "nekódovaná 500 nesmie niesť strojový kód (stock_json): {body}"
        );
        assert!(
            !body["text"].as_str().unwrap_or_default().is_empty(),
            "500 musí niesť text chyby (stock_json): {body}"
        );
    }

    /// **WI 431 N4:** `units_held` nesmie ticho preskočiť `trade_type`,
    /// ktorý nesie kusy — podhodnotená poloha je nepozorovateľná. Stráž
    /// číta **oba skutočné zdroje**, nie hardcodovaný zoznam:
    /// 1. abecedu z `CHECK (trade_type IN (…))` reťazca `MIGRATION_V23`
    ///    (rovnaký zdroj ako `wi350_ddl_kody_sedia_s_doménou`),
    /// 2. `IN` list dopytu z doslovného textu tohto modulu,
    /// 3. neutralitu z DDL samého: vetva table-level `CHECK`, ktorá
    ///    nariaďuje `units IS NULL`, **nemôže** hýbať kusmi — dôkaz z
    ///    migrácie, nie výnimka v teste.
    ///
    /// Pribudne v `CHECK` hodnota, ktorá nie je v `UNITS_SIGN`, nie je
    /// kusovo neutrálna podľa DDL a nie je deklarovaná medzera → stráž
    /// **padne**. Znamienko novej hodnoty sa nedá zamietnuť: stráž ju
    /// nechá padnúť, kým niekto nerozhodne (karta 441: `transfer`).
    #[test]
    fn straz_units_held_zohladnuje_abecedu_ddl() {
        // Deklarované medzery: hodnoty, ktoré v DDL **nesú kusy**, ale
        // agregát ich zatiaľ nepočíta, a prečo. Každý riadok je otvorené
        // rozhodnutie, nie ospravedlnenie — stráž (7) pinuje, že riadok je
        // živý, a zmizne v deň, keď znamienko pribudne do `UNITS_SIGN`.
        const DEKLAROVANE_MEDZERY: &[(&str, &str)] = &[
            (
                "transfer",
                "DDL vetva nesie `units IS NOT NULL`, ale žiadny op rezu 1 ju nezapíše (#4840); \
                 karta 441 rozhodne znamienko a presunie ju do `UNITS_SIGN` + `IN` listu dopytu",
            ),
        ];

        fn codes_after(text: &str, needle: &str) -> Vec<String> {
            let at = text
                .find(needle)
                .unwrap_or_else(|| panic!("zdroj musí obsahovať `{needle}`"));
            let rest = &text[at + needle.len()..];
            let close = rest.find(')').expect("uzavretie zoznamu");
            rest[..close]
                .split(',')
                .map(|s| s.trim().trim_matches('\'').to_string())
                .collect()
        }
        fn sorted(mut v: Vec<String>) -> Vec<String> {
            v.sort();
            v
        }

        // (1) abeceda enumu: migračný DDL, nie kópia
        let ddl = investments::MIGRATION_V23;
        let allowed = codes_after(ddl, "CHECK (trade_type IN (");

        // (2) čo sčítava dopyt: doslovný text tohto modulu (vzor
        // `straz_hlavicky_mapovania_sedia_na_vety_brany` — stráž číta zdroj).
        let zdroj = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/modules/finance/rest_stocks.rs");
        let text = std::fs::read_to_string(&zdroj)
            .unwrap_or_else(|e| panic!("stráž nevie čítať {}: {e}", zdroj.display()));
        //
        // **WI 431 N4-3 (kotva):** stará kotva `AND trade_type IN (` sa v
        // súbore vyskytuje **dvakrát** — v dopyte aj v literáli tohto
        // strážcu — a `codes_after` berie prvý výskyt: že sedela na dopyt,
        // záviselo len od poradia v súbore. Nová kotva je unikátna pre
        // dopyt `units_held` a skladá sa z dvoch častí, aby jej **celý
        // literál** nevznikol ani v tomto strážovi. Poistka nižšie padá
        // hlasne, ak by niekto kotvu v súbore rozmnožil.
        let kotva = concat!("AND stock_id = ?2 AND trade_type ", "IN (");
        assert_eq!(
            text.matches(kotva).count(),
            1,
            "kotva `{kotva}` musí byť v súbore práve raz — inak `codes_after` \
             číta prvý z viacerých `IN` listov a stráž klame (WI 431 N4-3)"
        );
        let in_query = codes_after(&text, kotva);

        // (3) neutralita z DDL: table-level `CHECK` vetva s `units IS NULL`
        let pk_at = ddl
            .find("PRIMARY KEY (book_id, trade_id),")
            .expect("PK fin_trade");
        let strict_at = pk_at
            + ddl[pk_at..]
                .find(") STRICT")
                .expect("fin_trade STRICT");
        let table_check = &ddl[pk_at..strict_at];
        let mut neutral: Vec<String> = Vec::new();
        let mut parts: Vec<&str> = Vec::new();
        let mut rest = table_check;
        while let Some(p) = rest.find("OR (") {
            parts.push(&rest[..p]);
            rest = &rest[p + "OR (".len()..];
        }
        parts.push(rest);
        for part in parts {
            // `units IS NOT NULL` neobsahuje reťazec `units IS NULL` —
            // vetva, ktorá kusy vyžaduje, sa sem nedostane.
            if !part.contains("units IS NULL") {
                continue;
            }
            if part.contains("trade_type IN (") {
                neutral.extend(codes_after(part, "trade_type IN ("));
            } else if let Some(pos) = part.find("trade_type = '") {
                let v = &part[pos + "trade_type = '".len()..];
                let end = v.find('\'').expect("uzavretie uvodzovky");
                neutral.push(v[..end].to_string());
            }
        }

        // (4) dopyt a tabuľa znamienok spolu: agregát nesmie sčítavať typ
        // bez znamienka ani poznať znamienko pre typ, ktorý dopyt neprepustí.
        let signed: Vec<String> = UNITS_SIGN.iter().map(|(k, _)| k.to_string()).collect();
        assert_eq!(
            sorted(in_query.clone()),
            sorted(signed.clone()),
            "`IN` list dopytu v `units_held` a `UNITS_SIGN` sa rozšli — znamienko nie je \
             rozhodnuté pre každý sčítavaný typ (WI 431 N4)"
        );

        // (5) každá hodnota abecedy je pokrytá: znamienko | neutralita z DDL
        // | deklarovaná medzera. Nový člen bez rozhodnutia **padá**.
        let gaps: Vec<String> = DEKLAROVANE_MEDZERY.iter().map(|(k, _)| k.to_string()).collect();
        for value in &allowed {
            assert!(
                signed.contains(value) || neutral.contains(value) || gaps.contains(value),
                "trade_type {value:?} je v `CHECK` migrácie, ale `units_held` ho \
                 nezohľadňuje: pridaj ho do `UNITS_SIGN` so znamienkom, alebo do \
                 `DEKLAROVANE_MEDZERY` s dôvodom — tiché preskočenie podhodnotí \
                 polohu (WI 431 N4)"
            );
        }

        // (6) agregát nesčítava niečo, čo DDL zakazuje.
        for value in &in_query {
            assert!(
                allowed.contains(value),
                "dopyt sčítava trade_type {value:?}, ktorý nie je v `CHECK` migrácie"
            );
        }

        // (7) deklarovaná medzera je živá: inak je to mŕtvy riadok, ktorý
        // nič nekryje (a presne takýto riadok by stráž raz oklamal).
        for (gap, reason) in DEKLAROVANE_MEDZERY {
            assert!(
                allowed.iter().any(|v| v == gap),
                "deklarovaná medzera {gap:?} nie je v abecede migrácie — riadok odstráň"
            );
            assert!(
                !neutral.iter().any(|v| v == gap),
                "deklarovaná medzera {gap:?} je podľa DDL kusovo neutrálna ({reason}) — nepatrí sem"
            );
            assert!(
                !signed.iter().any(|v| v == gap),
                "deklarovaná medzera {gap:?} už má znamienko v `UNITS_SIGN` — riadok odstráň"
            );
        }
    }

    /// **WI 431 N2:** listová cesta je **jeden dopyt**. Pôvodný `list_stocks`
    /// vybral len `stock_id` a potom volal per-id detail — 1 + N dopytov
    /// (pri limite 500 až 501). Stráž číta zdroj tohto modulu z disku (vzor
    /// `straz_units_held_zohladnuje_abecedu_ddl`): v tele `list_stocks`
    /// nesmie byť per-id volanie detailu a `prepare` tam musí byť práve
    /// jeden. Helper `stock_json_from_row` sa nezamieňa — kotva končí `(`
    /// a helper má za `stock_json` podčiarknik, nie zátvorku.
    #[test]
    fn straz_list_stocks_je_jeden_dopyt_a_nie_1_plus_n() {
        let zdroj = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/modules/finance/rest_stocks.rs");
        let text = std::fs::read_to_string(&zdroj)
            .unwrap_or_else(|e| panic!("stráž nevie čítať {}: {e}", zdroj.display()));
        let at = text
            .find("pub async fn list_stocks(")
            .expect("routa `list_stocks` musí existovať");
        let rest = &text[at..];
        // telo končí prvým `}` na stĺpci 0 — vnútri handlera nič taký nie je
        let telo = &rest[..rest.find("\n}\n").expect("koniec funkcie `list_stocks`)")];
        assert!(
            !telo.contains("stock_json("),
            "`list_stocks` nesmie volať detail per-id — 1 + N dopytov je \
             defekt WI 431 N2; riadky mapuje priamo helper `stock_json_from_row`"
        );
        assert_eq!(
            telo.matches(".prepare(").count(),
            1,
            "listová cesta musí mať práve jeden `prepare` (jeden dopyt), \
             nie 1 + N (WI 431 N2)"
        );
    }
}
