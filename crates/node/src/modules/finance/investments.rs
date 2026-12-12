//! **WI 350 (F18l rez 1):** investície — tabule `fin_stock`, `fin_trade`,
//! `fin_price` (migrácia **V23**) a sedem operácií, ktoré do nich píšu:
//! `stock_create`/`stock_close`/`stock_reopen`, `trade_buy`/`trade_sell`/
//! `trade_cash`, `price_set`. **Krok 2** karty: tvar validuje
//! [`validate_shape`], stav a rolu [`gate`], projekciu [`apply`] — všetky
//! dvere sú napojené na `gate_op`, `pre_append_check`, `parse_op_in` a
//! `apply_op`, teda na tie isté rozcestníky ako WS aj REST (D-37).
//! REST routy, kontraktné fixtúry a dashboard v tomto MR nie sú (MR b).
//!
//! Tvar schémy schválený **písomným OK riaditeľa #4840**, variant A: tri
//! tabule, **LOT ako stĺpec riadku nákupu** (`lot_id` + parciálny unikátny
//! index `WHERE lot_id IS NOT NULL`), žiadna tabuľa `fin_lot`. `closed_at`
//! na `fin_stock` **nie je** — doménový `CloseStock` (#172 v `stock.rs`)
//! dátum uzavretia nenesie, a stĺpec, ktorý doména nevie naplniť, by bol
//! druhá pravda o doméne (D-37).
//!
//! Abecedy `trade_type` a `source` diktuje **doména**, nie tento modul
//! (D-37): peňažné pohyby sú kódy `CashEffect::as_str()` / `CashEffect::ALL`
//! (`crates/finance/src/stock.rs`), zdroje cien kódy `PriceSource::as_str()`
//! / `PriceSource::ALL` (`crates/finance/src/price.rs`). Predloha je
//! `AssetType::ALL`/`as_str()` v `asset.rs`. DDL síce nesie literály (konštanta
//! nemôže formátovať reťazce), ale test `wi350_ddl_kody_sedia_s_doménou`
//! vyberá `CHECK`-zoznamy priamo z DDL a porovnáva ich s doménou — vlastný
//! zoznam tu teda nemôže vzniknúť, presne ako pri V22.
//!
//! Kľúčové zdôvodnenia tvaru (nie vlastné vety — odkazy na doménu):
//! - **kusy a ceny sú `TEXT`**, nikdy REAL: D-35 / doc 1018 §3.2
//!   (`price.rs:5-11` — kanonický round-trip `rate_to_text`/`rate_from_text`);
//!   predloha `rate TEXT` v `fin_rate_history` (`currencies.rs:94`).
//! - **peniaze sú i64 minor units** s príponou `_minor` (D-68) — prípona
//!   menuje mieru, aby sa minor nedal pomýliť s desatinným reťazcom.
//! - `fin_trade` **nemá `currency`**: mierku drží účet, pod ktorý akcia
//!   patrí (`accounts.rs` — účet nesie `currency` + `currency_scale`;
//!   doména miešanie mien odmieta `CurrencyMismatch`, nie prevod).
//! - **`net`, poloha a realized gain sa neukladajú**: sú to výpočty z logu,
//!   nie údaje (D-37; `valuation.rs:3-17` — hodnota sa počíta, prepísaný
//!   stĺpec by mal iba jednu hodnotu a minulé ocenenie by sa nedalo
//!   reprodukovať; rebuild by tvrdil niečo, čo nespočítal log).
//! - **`version` nie je na `fin_trade`/`fin_price`**: riadok je nemenný
//!   (LOT sa nemení, cenový bod je datumovaný záznam — `price.rs:75-77`),
//!   nemennému riadku verzia nedáva zmysel; `version` je len na `fin_stock`,
//!   ktorú `CloseStock`/`ReopenStock` menia.
//! - **`note` nie je na `fin_trade`**: doména (`Lot`/`CashEntry`/`Transfer`)
//!   pozná poznámku len pri akcii (`Stock::notes`), obchod ju nevie naplniť.
//!
//! Tabule sú dáta knihy → sú v `PURGE_SQL` aj `COUNT_SQL` (brána WI 295 je
//! schema-driven, bez nich zčervenie) a vo wipe-liste rebuildu. Do súčtu
//! pribúdajú tri feede → `FIN_PROJECTION_VERSION` 16 → 17 (D-35: rebuild =
//! recompute, nie prepis dát).

use super::fields::{name_of, req_str};
use super::accounts::{
    ensure_not_locked, ensure_version, reject_unknown_keys, req_date, req_uuid,
};
use super::{
    canonical_role, member_role, role_allows, sql_err, FinOp, ModuleOpError, ParseMode,
    StoreError,
};
use finance_dom::{
    check_units, money_from_units_price, price_from_text, rate_from_text, rate_to_text,
    CashEffect, Currency, PriceSource, MAX_SYMBOL_CHARS, MAX_STOCK_NAME_CHARS,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

/// Migrácia **V23** (OK riaditeľa #4840, variant A). Tri tabule; LOT je
/// stĺpec `lot_id` na riadku nákupu s parciálnym unikátnym indexom —
/// jedinečnosť LOTu drží index, prítomnosť LOTu pri nákupe rieši brána
/// druhého rezu (DDL to nedokáže rozlíšiť pre všetky tri vetvy `CHECK`).
/// `STRICT` je konvencia nových tabúl modulu.
pub const MIGRATION_V23: &str = "
CREATE TABLE fin_stock (
  book_id TEXT NOT NULL, stock_id TEXT NOT NULL, account_id TEXT NOT NULL,
  name TEXT NOT NULL, symbol TEXT, note TEXT NOT NULL DEFAULT '',
  opened_on TEXT NOT NULL, created_at INTEGER NOT NULL, created_by TEXT NOT NULL,
  version INTEGER NOT NULL DEFAULT 1, PRIMARY KEY (book_id, stock_id)
) STRICT;
CREATE INDEX fin_stock_book_account ON fin_stock (book_id, account_id);

CREATE TABLE fin_trade (
  book_id TEXT NOT NULL, trade_id TEXT NOT NULL, stock_id TEXT NOT NULL, lot_id TEXT,
  trade_type TEXT NOT NULL CHECK (trade_type IN ('buy','sell','transfer','deposit','withdrawal','dividend','fee')),
  to_stock_id TEXT, date TEXT NOT NULL, units TEXT, unit_price TEXT,
  gross_minor INTEGER, commission_minor INTEGER, amount_minor INTEGER,
  created_at INTEGER NOT NULL, created_by TEXT NOT NULL,
  PRIMARY KEY (book_id, trade_id),
  CHECK (
       (trade_type IN ('buy','sell') AND units IS NOT NULL AND unit_price IS NOT NULL
        AND gross_minor IS NOT NULL AND commission_minor IS NOT NULL
        AND amount_minor IS NULL AND to_stock_id IS NULL)
    OR (trade_type IN ('deposit','withdrawal','dividend','fee') AND amount_minor IS NOT NULL
        AND units IS NULL AND unit_price IS NULL AND gross_minor IS NULL
        AND commission_minor IS NULL AND lot_id IS NULL AND to_stock_id IS NULL)
    OR (trade_type = 'transfer' AND units IS NOT NULL AND to_stock_id IS NOT NULL
        AND unit_price IS NULL AND gross_minor IS NULL AND commission_minor IS NULL
        AND amount_minor IS NULL AND lot_id IS NULL)
  )
) STRICT;
CREATE UNIQUE INDEX fin_trade_lot ON fin_trade (book_id, lot_id) WHERE lot_id IS NOT NULL;
CREATE INDEX fin_trade_stock_date ON fin_trade (book_id, stock_id, date);
CREATE INDEX fin_trade_book_date  ON fin_trade (book_id, date DESC, trade_id DESC);

CREATE TABLE fin_price (
  book_id TEXT NOT NULL, stock_id TEXT NOT NULL, date TEXT NOT NULL, price TEXT NOT NULL,
  source TEXT NOT NULL DEFAULT 'manual' CHECK (source IN ('manual','provider')),
  provider TEXT, created_at INTEGER NOT NULL, created_by TEXT NOT NULL,
  PRIMARY KEY (book_id, stock_id, date),
  CHECK ((source = 'provider') = (provider IS NOT NULL))
) STRICT;
";

/// Feedy súčtu (D-35): tabule sú op-logom písaný obsah knihy (opy aplikuje
/// `apply_op` v druhom reze) — súčet, ktorý by o nich mlčal, by po rebuildu
/// tvrdil hodnotu, ktorú nik nevypočítal. Feed hashuje aj label prázdnej
/// tabuľky → bump `FIN_PROJECTION_VERSION` 16 → 17. Poradie feedov je
/// súčasťou definície súčtu, preto sú pevne dané tu (volané na konci
/// `compute_book_checksum`).
pub fn checksum_feed(
    feed: &mut dyn FnMut(&str, &str, usize) -> Result<(), StoreError>,
) -> Result<(), StoreError> {
    feed(
        "fin_stock",
        "SELECT stock_id, account_id, name, symbol, note, opened_on, \
                created_at, created_by, version \
         FROM fin_stock WHERE book_id = ?1 ORDER BY stock_id",
        9,
    )?;
    feed(
        "fin_trade",
        "SELECT trade_id, stock_id, lot_id, trade_type, to_stock_id, date, units, unit_price, \
                gross_minor, commission_minor, amount_minor, created_at, created_by \
         FROM fin_trade WHERE book_id = ?1 ORDER BY trade_id",
        13,
    )?;
    feed(
        "fin_price",
        "SELECT stock_id, date, price, source, provider, created_at, created_by \
         FROM fin_price WHERE book_id = ?1 ORDER BY stock_id, date",
        7,
    )
}

// --- operácie (WI 350, krok 2) ---------------------------------------------
//
// Sedem typov, abecedu diktuje doména: `effect` sú kódy
// `CashEffect::ALL`, `source` je `PriceSource::ALL`. Kusy a ceny putujú v
// payloadoch ako kanonický desatinný text a **ukladajú sa normalizované**
// (`rate_to_text`) — D-35 (TEXT, nikdy REAL; round-trip bez straty).
// Peniaze sú i64 minor units (D-68). `gross_minor` payload **nenesie**:
// počíta ho doména (`money_from_units_price`, jediné zaokrúhlenie) pri
// aplikácii, a brána to isté číslo vyžaduje vopred — payload by inak
// niesol druhú pravdu o súčine kusov a ceny (D-37).

pub const INVESTMENT_OP_TYPES: [&str; 7] = [
    "stock_create",
    "stock_close",
    "stock_reopen",
    "trade_buy",
    "trade_sell",
    "trade_cash",
    "price_set",
];

/// Rodina pre rozcestníky (`gate_op`, `pre_append_check`, `apply_op`).
/// Kto zabudne pridať rodinu do **oboch** rozcestníkov, dostane tichý
/// fallback v `gate_op` (bez role) alebo `neznamy typ` vo WS — oba
/// zlyhania meria test v `finance_wi350_investments_ops.rs`.
pub fn is_investment_op(op_type: &str) -> bool {
    INVESTMENT_OP_TYPES.contains(&op_type)
}

// --- tvary (bez prístupu k DB) ---------------------------------------------

fn code_of<'a>(data: &'a Value, key: &str, allowed: &[&'static str]) -> Result<&'a str, ModuleOpError> {
    let s = req_str(data, key)?;
    if !allowed.contains(&s) {
        return Err(ModuleOpError::new(format!(
            "fin.op: data.{key} je len {}",
            allowed.join(" | ")
        )));
    }
    Ok(s)
}

/// Abeceda peňažných pohylov **prepisuje doménu** (`as_str()`), nie tento
/// modul (D-37; predloha `type_codes()` v `assets.rs`).
fn effect_codes() -> Vec<&'static str> {
    CashEffect::ALL.iter().map(|e| e.as_str()).collect()
}

/// `symbol` zrkadlí doménu (`CreateStock` v `stock.rs`): prázdny po
/// orezaní znamená „nemám symbol“, nie „mám prázdny symbol“; strop a
/// riadiace znaky sú doménové (`MAX_SYMBOL_CHARS`).
fn symbol_of(data: &Value) -> Result<Option<String>, ModuleOpError> {
    match data.get("symbol") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() {
                return Ok(None);
            }
            if t.chars().count() > MAX_SYMBOL_CHARS {
                return Err(ModuleOpError::new(format!(
                    "symbol: symbol je dlhsie ako {MAX_SYMBOL_CHARS} znakov"
                )));
            }
            if t.chars().any(char::is_control) {
                return Err(ModuleOpError::new("symbol: symbol nesmie obsahovat riadiace znaky"));
            }
            Ok(Some(t.to_string()))
        }
        Some(_) => Err(ModuleOpError::new("fin.op: data.symbol musi byt retazec alebo null")),
    }
}

/// `note` len pre akciu (doména pozná poznámku len pri `Stock`); DDL má
/// `NOT NULL DEFAULT ''`, absencia je prázdny reťazec.
///
/// WI 445: kľúč je parameter (volá sa s `"note"`), aby volanie ukázalo, čo
/// číta; predtým `stock_note_text(data, "note")` čítala pevný kľúč neviditeľne.
fn stock_note_text(data: &Value, key: &str) -> Result<String, ModuleOpError> {
    match data.get(key) {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(s)) => Ok(s.clone()),
        Some(_) => Err(ModuleOpError::new(format!(
            "fin.op: data.{key} musi byt retazec alebo null"
        ))),
    }
}

/// `units`: kanonický desatinný text, **kladný**, najviac 8 desatinných
/// miest — pravidlo diktuje doména (`check_units`, D-37). Vracia
/// normalizovaný text, ktorý sa uloží (D-35 round-trip).
fn units_of(data: &Value, key: &str) -> Result<String, ModuleOpError> {
    let text = req_str(data, key)?;
    let parsed = rate_from_text(text).map_err(|_| {
        ModuleOpError::new(format!("fin.op: data.{key} musi byt kanonicke desatinne cislo"))
    })?;
    check_units(parsed)
        .map_err(|_| ModuleOpError::new(format!("fin.op: data.{key} musi byt kladne, max 8 desatinnych miest")))?;
    Ok(rate_to_text(parsed.normalize()))
}

/// `unit_price` / `price`: nezáporná cena, najviac 8 desatinných miest —
/// doménový parser `price_from_text` (normalizuje; D-37).
fn price_of(data: &Value, key: &str) -> Result<String, ModuleOpError> {
    let text = req_str(data, key)?;
    let parsed = price_from_text(text).map_err(|_| {
        ModuleOpError::new(format!("fin.op: data.{key} musi byt nezaporna cena, max 8 desatinnych miest"))
    })?;
    Ok(rate_to_text(parsed))
}

/// Suma v najmenších jednotkách (D-68): celé číslo, nikdy float; záporná
/// suma nie je obchod (doména: `NegativeCommission`, `Cash` so zápornou
/// sumou odmietnutá).
fn minor_of(data: &Value, key: &str) -> Result<i64, ModuleOpError> {
    let v = data
        .get(key)
        .and_then(Value::as_i64)
        .ok_or_else(|| ModuleOpError::new(format!("{key}: musi byt cele cislo (minor units)")))?;
    if v < 0 {
        return Err(ModuleOpError::new(format!(
            "{key}: suma v najmenších jednotkách nesmie byt zaporna"
        )));
    }
    Ok(v)
}

const STOCK_CREATE_KEYS: [&str; 6] =
    ["stock_id", "account_id", "name", "symbol", "note", "opened_on"];
const STOCK_STATE_KEYS: [&str; 1] = ["stock_id"];
const BUY_KEYS: [&str; 7] =
    ["trade_id", "lot_id", "stock_id", "date", "units", "unit_price", "commission_minor"];
const SELL_KEYS: [&str; 6] = ["trade_id", "stock_id", "date", "units", "unit_price", "commission_minor"];
const CASH_KEYS: [&str; 5] = ["trade_id", "stock_id", "effect", "date", "amount_minor"];
const PRICE_KEYS: [&str; 5] = ["stock_id", "date", "price", "source", "provider"];

/// Tvar `data` **bez stavu knihy** — volá `parse_op_in`, teda WS aj REST
/// tou istou funkciou (D-37). Stráž neznámych kľúčov beží len v `Live`
/// (#1788).
///
/// **Zrkadlo trojvetvového `CHECK` v `fin_trade` (karta WI 350):** každá
/// vetva DDL zakazuje stĺpce, ktoré jej nepatria, a vyžaduje tie svoje.
/// Aby deformovaný payload nespadol na SQL `CHECK` až pri zápise,
/// povolené kľúče **per operácia** presne kopírujú vetvy: `trade_buy`/
/// `trade_sell` nesmú niesť `amount_minor` ani `to_stock_id` (vetva
/// buy/sell ich zakazuje), `lot_id` je povinný len pri nákupe;
/// `trade_cash` nesmie niesť `units`/`unit_price`/`commission_minor`/
/// `lot_id`/`to_stock_id` (peňažná vetva ich zakazuje) a `amount_minor`
/// je povinný; `gross_minor` nenosí žiadny payload — počíta ho doména.
/// Transfer vetva DDL zostáva schéma-only (žiadny `trade_transfer` op
/// tento rez nepridáva — karta definuje sedem opov); jej zakázané
/// kombinácie meria test priamo na SQL.
pub fn validate_shape(op_type: &str, data: &Value, mode: ParseMode) -> Result<(), ModuleOpError> {
    match op_type {
        "stock_create" => {
            req_uuid(data, "stock_id")?;
            req_uuid(data, "account_id")?;
            name_of(data, "name", MAX_STOCK_NAME_CHARS)?;
            symbol_of(data)?;
            stock_note_text(data, "note")?;
            req_date(data, "opened_on")?;
            reject_unknown_keys(data, &STOCK_CREATE_KEYS, mode)?;
        }
        "stock_close" | "stock_reopen" => {
            // #4840: uzavretie/otvorenie je **bez dátumu** — `closed_at`
            // na `fin_stock` nie je. Akýkoľvek dátumový kľúč tu je
            // neznámy kľúč (`unknown_field`), nie tiché zahodenie.
            req_uuid(data, "stock_id")?;
            reject_unknown_keys(data, &STOCK_STATE_KEYS, mode)?;
        }
        "trade_buy" => {
            req_uuid(data, "trade_id")?;
            req_uuid(data, "lot_id")?;
            req_uuid(data, "stock_id")?;
            req_date(data, "date")?;
            units_of(data, "units")?;
            price_of(data, "unit_price")?;
            minor_of(data, "commission_minor")?;
            reject_unknown_keys(data, &BUY_KEYS, mode)?;
        }
        "trade_sell" => {
            req_uuid(data, "trade_id")?;
            req_uuid(data, "stock_id")?;
            req_date(data, "date")?;
            units_of(data, "units")?;
            price_of(data, "unit_price")?;
            minor_of(data, "commission_minor")?;
            reject_unknown_keys(data, &SELL_KEYS, mode)?;
        }
        "trade_cash" => {
            req_uuid(data, "trade_id")?;
            req_uuid(data, "stock_id")?;
            code_of(data, "effect", &effect_codes())?;
            req_date(data, "date")?;
            minor_of(data, "amount_minor")?;
            reject_unknown_keys(data, &CASH_KEYS, mode)?;
        }
        "price_set" => {
            req_uuid(data, "stock_id")?;
            req_date(data, "date")?;
            price_of(data, "price")?;
            let source = code_of(data, "source", &PriceSource::ALL)?;
            // CHECK `(source = 'provider') = (provider IS NOT NULL)` —
            // zrkadlo v tvare, nie prekvapenie pri zápise.
            let provider = match data.get("provider") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
                Some(Value::String(_)) => {
                    return Err(ModuleOpError::new(
                        "fin.op: data.provider nesmie byt prazdny (menuje zdroj)",
                    ));
                }
                Some(_) => {
                    return Err(ModuleOpError::new(
                        "fin.op: data.provider musi byt retazec alebo null",
                    ));
                }
            };
            if (source == PriceSource::Provider("").as_str()) != provider.is_some() {
                return Err(ModuleOpError::new(
                    "fin.op: data.provider patri len pri source 'provider' a vtedy je povinny",
                ));
            }
            if provider.is_some_and(|p| p.chars().any(char::is_control)) {
                return Err(ModuleOpError::new(
                    "fin.op: data.provider nesmie obsahovat riadiace znaky",
                ));
            }
            reject_unknown_keys(data, &PRICE_KEYS, mode)?;
        }
        other => return Err(ModuleOpError::new(format!("investicie: neznamy typ '{other}'"))),
    }
    Ok(())
}

// --- stavové brány ---------------------------------------------------------

struct StockRow {
    account_id: String,
    /// Názov pre čitateľnú vetu odmietnutia (D-127) — rovnako ako
    /// `check_stock_account` menuje účet; klient sa rozhoduje kódom, text
    /// je pomôcka.
    name: String,
    version: i64,
}

fn stock_row(conn: &Connection, book_id: &str, stock_id: &str) -> Result<Option<StockRow>, ModuleOpError> {
    let row = conn
        .query_row(
            "SELECT account_id, name, version FROM fin_stock WHERE book_id = ?1 AND stock_id = ?2",
            params![book_id, stock_id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)),
        )
        .optional()
        .map_err(|e| ModuleOpError::new(format!("investicie: {e}")))?;
    Ok(row.map(|(account_id, name, version)| StockRow { account_id, name, version }))
}

/// **WI 428: uzavretá akcia sa nedá obchodovať.** Brána to povie **pred**
/// appendom, nie až doména pri aplikácii. Dôvod nie je kozmetika: `fin_stock`
/// nemá stĺpec `closed` (#4840) a uzol dnes takej operácii dá ack — pri
/// replayi logu doménou (`Stock::open_stock_account` →
/// `InvestmentError::StockClosed`, `crates/finance/src/stock.rs:930`) by log
/// padol na operácii, ktorú uzol sám prijal. To, čo brána povolila, aplikácia
/// **musí** zvládnuť (D-37).
///
/// **Rozsah je presne množina, ktorú kontroluje doména — ani o operáciu viac.**
/// `open_stock_account` volá doména na troch miestach: `Buy` (`stock.rs:579`),
/// `Sell` (`:644`) a `Transfer` (`:707-708`). Uzol z tej trojice exposes len
/// `trade_buy` a `trade_sell` (`INVESTMENT_OP_TYPES` má 7 typov, `transfer`
/// v uzli nie je). Preto brána kontroluje **buy a sell**.
///
/// `trade_cash` a `price_set` **zámerné kontrolované nie sú** a nie je to
/// zabudnutie: doména pri peňažnom pohybe uzavretie **vedome nevyžaduje**
/// (`stock.rs:799-801`: „dividendu alebo vyrovnanie môže prísť aj po stiahnutí
/// emisie") a `SetPrice` uzavretie nerieši vôbec (len existenciu a kolíziu
/// dátumu). Pridať tam kontrolu by neopravovalo divergenciu uzol↔doména —
/// menilo by to produktové pravidlo, a to nie je rozhodnutie pre tento rez.
/// Karta 428 žiadala „`trade_*` a `price_set“; táto časť je uvoľnená a
/// hlásená directorovi, súčasné správanie (cash/cena po uzavretí prejdú)
/// pinujú testy, aby sa zmenilo vedome, nie ticho.
///
/// Rozhoduje **parita `version`** — pravidlo píše [`apply_stock_state`] a
/// pinuje ho test `wi350w_parity_version_pinuje_uzavretie_a_idempotenciu`.
/// Veta menuje akciu menom, vzor `stock_account_closed:` vyššie (D-127:
/// strojové meno, dvojbodka, čitateľná veta).
fn ensure_stock_open(row: &StockRow) -> Result<(), ModuleOpError> {
    if row.version % 2 == 0 {
        return Err(ModuleOpError::new(format!(
            "stock_closed: akcia '{}' je uzavrety",
            row.name
        )));
    }
    Ok(())
}

fn trade_row_free(conn: &Connection, book_id: &str, trade_id: &str) -> Result<bool, ModuleOpError> {
    let taken: bool = conn
        .query_row(
            "SELECT 1 FROM fin_trade WHERE book_id = ?1 AND trade_id = ?2",
            params![book_id, trade_id],
            |_| Ok(true),
        )
        .unwrap_or(false);
    Ok(!taken)
}

/// Voľnosť LOTu: parciálny unikátny index `fin_trade_lot` drží
/// jedinečnosť, ale SQL by kolíziu hlásil ako `UNIQUE constraint
/// failed` — strojovo nerozlíšiteľne. Brána povie kolíziu menom **pred**
/// zápisom (rovnaké pravidlo ako `asset_id_by_name` pri mene majetku).
fn lot_free(conn: &Connection, book_id: &str, lot_id: &str) -> Result<bool, ModuleOpError> {
    let taken: bool = conn
        .query_row(
            "SELECT 1 FROM fin_trade WHERE book_id = ?1 AND lot_id = ?2",
            params![book_id, lot_id],
            |_| Ok(true),
        )
        .unwrap_or(false);
    Ok(!taken)
}

fn price_free(conn: &Connection, book_id: &str, stock_id: &str, date: &str) -> Result<bool, ModuleOpError> {
    let taken: bool = conn
        .query_row(
            "SELECT 1 FROM fin_price WHERE book_id = ?1 AND stock_id = ?2 AND date = ?3",
            params![book_id, stock_id, date],
            |_| Ok(true),
        )
        .unwrap_or(false);
    Ok(!taken)
}

/// Stav účtu pod akciou: existencia, kôš, otvorenosť, typ `investment` a
/// D-43 zámok výpisu k dátumu obchodu. Zrkadlí doménu: `CreateStock`
/// vyžaduje investičný účet, `ensure_account_writable` otvorený účet bez
/// zámku pred dátumom. `on` je `None` len pri `stock_create` — ten ešte
/// žiadny obchod nedatuje.
fn check_stock_account(
    conn: &Connection,
    book_id: &str,
    account_id: &str,
    on: Option<&str>,
) -> Result<(), ModuleOpError> {
    let row = conn
        .query_row(
            "SELECT name, status, type, trashed_on, lock_from FROM fin_account \
             WHERE book_id = ?1 AND account_id = ?2",
            params![book_id, account_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                ))
            },
        )
        .optional()
        .map_err(|e| ModuleOpError::new(format!("investicie: {e}")))?;
    let Some((name, status, typ, trashed, lock_from)) = row else {
        return Err(ModuleOpError::new(format!(
            "stock_account_not_found: ucet {account_id} v knihe neexistuje"
        )));
    };
    if trashed.is_some() {
        return Err(ModuleOpError::new(format!(
            "stock_account_not_found: ucet '{name}' je v koši"
        )));
    }
    if status != "open" {
        return Err(ModuleOpError::new(format!(
            "stock_account_closed: ucet '{name}' je uzavrety"
        )));
    }
    if typ != "investment" {
        return Err(ModuleOpError::new(format!(
            "stock_account_type: ucet '{name}' nie je investicny ucet"
        )));
    }
    if let Some(date) = on {
        ensure_not_locked(lock_from.as_deref(), date, "zapis investicneho obchodu")?;
    }
    Ok(())
}

/// `gross_minor` = `kusy × cena`, zaokrúhlené **raz** — počítá to
/// **doména** (`money_from_units_price`), nie kópia vzorca tu (D-37).
/// Mierku drží účet akcie (`fin_account.currency` + `currency_scale`);
/// `fin_trade` sama menu nemá (#4840). Brána volá tú istú funkciu ako
/// aplikácia: to, čo brána povolila, aplikácia **musí** zvládnuť —
/// inak by append prešiel branou a padol pri zápise.
fn trade_gross(
    conn: &Connection,
    book_id: &str,
    stock_id: &str,
    units_text: &str,
    price_text: &str,
) -> Result<i64, String> {
    let (code, scale) = conn
        .query_row(
            "SELECT a.currency, a.currency_scale FROM fin_stock s \
             JOIN fin_account a ON a.book_id = s.book_id AND a.account_id = s.account_id \
             WHERE s.book_id = ?1 AND s.stock_id = ?2",
            params![book_id, stock_id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()
        .map_err(|e| format!("investicie: {e}"))?
        .ok_or_else(|| "stock_not_found: akcia neexistuje".to_string())?;
    let scale = u8::try_from(scale)
        .map_err(|_| "currency_scale: skala meny je mimo rozsahu 0..=8".to_string())?;
    let currency = Currency::iso(&code)
        .or_else(|| Currency::custom(&code, scale).ok())
        .ok_or_else(|| format!("currency_scale: miena {code} nie je pouzitelna"))?;
    let units = rate_from_text(units_text).map_err(|_| "units: neplatne cislo".to_string())?;
    let price = price_from_text(price_text).map_err(|_| "unit_price: neplatna cena".to_string())?;
    money_from_units_price(units, price, &currency)
        .map(|m| m.amount_minor)
        .map_err(|_| "trade_overflow: hruba suma obchodu je mimo rozsah".to_string())
}

/// Roľová matica (doc 1018 §4) má pre investície **jeden riadok** (WI 432,
/// rozhodnutie #5037): všetkých sedem opov zapisuje len Vlastník/Správca a
/// zlyhanie rolou nesie `not_manager` — tá istá hladina aj ten istý kód
/// ako `asset_*` (#4768). Dôvod: investície sú majetok knihy; `trade_*`
/// menia jeho objem a `price_set` menuje cenu, podľa ktorej vidia imanie
/// všetci čitatelia knihy. Pôvodný druhý riadok (obchody ako bežné
/// transakcie → aj Účtovník/Člen, `not_member`) #5037 zrušil; čítanie
/// ostáva členovi.
pub fn gate(conn: &Connection, op: &FinOp, author: &str, book_known: bool) -> Result<(), ModuleOpError> {
    if !is_investment_op(&op.op_type) {
        return Ok(());
    }
    if !book_known {
        return Err(ModuleOpError::new("book_not_found: kniha neexistuje"));
    }
    let role = member_role(conn, &op.book_id, author)
        .map_err(|e| ModuleOpError::new(e.to_string()))?
        .unwrap_or_default();
    let role = canonical_role(&role);
    let action = op.op_type.as_str();
    if !role_allows(role, action) {
        let reason = "not_manager";
        return Err(ModuleOpError::new(format!("{reason}: rola {role} nesmie {action}")));
    }

    match action {
        "stock_create" => {
            let id = req_uuid(&op.data, "stock_id")?;
            let account = req_uuid(&op.data, "account_id")?;
            if stock_row(conn, &op.book_id, &id)?.is_some() {
                return Err(ModuleOpError::new("stock_exists: stock_id sa uz pouziva"));
            }
            check_stock_account(conn, &op.book_id, &account, None)?;
        }
        "stock_close" | "stock_reopen" => {
            let id = req_uuid(&op.data, "stock_id")?;
            let Some(row) = stock_row(conn, &op.book_id, &id)? else {
                return Err(ModuleOpError::new("stock_not_found: akcia neexistuje"));
            };
            // Optimistický zámok: `version` je **jediná** stopa uzavretia
            // (#4840 — dátum na `fin_stock` nie je), konflikt má 409
            // sémantiku na úrovni operácie (`expected_version`).
            ensure_version(op, row.version)?;
        }
        "trade_buy" | "trade_sell" => {
            let trade = req_uuid(&op.data, "trade_id")?;
            let stock = req_uuid(&op.data, "stock_id")?;
            let date = req_date(&op.data, "date")?;
            let Some(row) = stock_row(conn, &op.book_id, &stock)? else {
                return Err(ModuleOpError::new("stock_not_found: akcia neexistuje"));
            };
            // **WI 428:** existencia riadku nestačila — brána kontrolovala
            // účet (`check_stock_account`), nikdy akciu. Doména uzavretú
            // akciu odmieta (`open_stock_account` → `StockClosed`), takže
            // obchod po uzavretí dostal ack a replay logu doménou by na ňom
            // padol. Kontrola sedí hneď za existenciou, pred referenciou na
            // účet (D-126: existencia → použiteľnosť predmetu → referencia).
            ensure_stock_open(&row)?;
            check_stock_account(conn, &op.book_id, &row.account_id, Some(&date))?;
            if !trade_row_free(conn, &op.book_id, &trade)? {
                return Err(ModuleOpError::new("trade_exists: trade_id sa uz pouziva"));
            }
            if action == "trade_buy" {
                let lot = req_uuid(&op.data, "lot_id")?;
                if !lot_free(conn, &op.book_id, &lot)? {
                    return Err(ModuleOpError::new("lot_exists: lot_id sa uz pouziva"));
                }
            }
            // Nákup **musí** niesť LOT (doména: `Buy` má `lot`; DDL to
            // nedokáže rozlíšiť per vetva, preto to stráži brána —
            // odkaz v MIGRATION_V23). Predaj LOT nenesie (SELL_KEYS ho
            // zakazujú).
            trade_gross(
                conn,
                &op.book_id,
                &stock,
                req_str(&op.data, "units")?,
                req_str(&op.data, "unit_price")?,
            )
            .map_err(ModuleOpError::new)?;
        }
        "trade_cash" => {
            let trade = req_uuid(&op.data, "trade_id")?;
            let stock = req_uuid(&op.data, "stock_id")?;
            let date = req_date(&op.data, "date")?;
            let Some(row) = stock_row(conn, &op.book_id, &stock)? else {
                return Err(ModuleOpError::new("stock_not_found: akcia neexistuje"));
            };
            // **WI 428:** brána odmieta peňažný pohyb na uzavretej akcii
            // tou istou vetvou ako obchod. **Nález, nie potichu:** doména
            // **WI 428, zámerne bez kontroly uzavretia.** Doména je tu
            // miernejšia — `Cash` vyžaduje existenciu akcie a zapisovateľný
            // účet, jej otvorenosť nie (`stock.rs:799-801`: dividendu
            // pripúšťa aj po stiahnutí emisie). Brána teda **nepredbieha**
            // doménu, lebo by nemala čo opraviť — divergencia uzol↔doména tu
            // nie je. Súčasné správanie pinuje
            // `wi350w_dividenda_po_uzavreti_prejde_ako_v_domene`.
            // Účet musí byť zapisovateľný (D-43).
            check_stock_account(conn, &op.book_id, &row.account_id, Some(&date))?;
            if !trade_row_free(conn, &op.book_id, &trade)? {
                return Err(ModuleOpError::new("trade_exists: trade_id sa uz pouziva"));
            }
        }
        "price_set" => {
            let stock = req_uuid(&op.data, "stock_id")?;
            let date = req_date(&op.data, "date")?;
            // existencia akcie: `price_set` z nej potrebuje len to, že akcia
            // je v knihe — uzavretie brána vedome neskúma (pozri nižšie)
            if stock_row(conn, &op.book_id, &stock)?.is_none() {
                return Err(ModuleOpError::new("stock_not_found: akcia neexistuje"));
            }
            // **WI 428, zámerne bez kontroly uzavretia.** Doména `SetPrice`
            // uzavretie nerieši (len existenciu a kolíziu dátumu,
            // `stock.rs:762-784`), takže uzol doméne neodporuje. Uzavretá
            // akcia sa teda cenou **dotvárať môže** — je to súčasť súčasného
            // kontraktu a pinuje to
            // `wi350w_price_set_po_uzavreti_prejde_ako_v_domene`.
            // PK `(book_id, stock_id, date)` + doménový
            // `DuplicatePriceDate`: cenový bod sa neprepisuje.
            if !price_free(conn, &op.book_id, &stock, &date)? {
                return Err(ModuleOpError::new(
                    "price_exists: cena k tomuto datumu uz existuje (bod sa neprepisuje)",
                ));
            }
        }
        other => return Err(ModuleOpError::new(format!("investicie: neznamy typ '{other}'"))),
    }
    Ok(())
}

// --- aplikácia (čistá funkcia `op`, D-35) ---------------------------------

/// Aplikácia je deterministická: `created_at`/`created_by` berie z
/// operácie, nikdy z hodín; `gross_minor` počíta doména z textov, ktoré
/// niesla operácia. Idempotenciu drží `fin_applied_op` nad týmto volaním.
pub fn apply(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    match op.op_type.as_str() {
        "stock_create" => apply_stock_create(conn, op)?,
        "stock_close" | "stock_reopen" => apply_stock_state(conn, op)?,
        "trade_buy" => apply_trade_buy_sell(conn, op, "buy")?,
        "trade_sell" => apply_trade_buy_sell(conn, op, "sell")?,
        "trade_cash" => apply_trade_cash(conn, op)?,
        "price_set" => apply_price_set(conn, op)?,
        other => return Err(sql_err(format!("investicie: neznamy typ '{other}'"))),
    }
    Ok(())
}

fn data_str(op: &FinOp, key: &str) -> Result<String, StoreError> {
    op.data
        .get(key)
        .and_then(Value::as_str)
        .map(|s| s.to_string())
        .ok_or_else(|| sql_err(format!("fin.op {}: data.{key} chyba", op.op_type)))
}

fn data_i64(op: &FinOp, key: &str) -> Result<i64, StoreError> {
    op.data
        .get(key)
        .and_then(Value::as_i64)
        .ok_or_else(|| sql_err(format!("fin.op {}: data.{key} chyba", op.op_type)))
}

/// Normalizácia textu pri zápise: brána aj aplikácia prejdú tou istou
/// doménovou normalizáciou, takže projekcia drží kanonický TEXT (D-35)
/// a feed súčtu nevidí rozdiel medzi `10.00` a `10`.
fn norm_units(op: &FinOp, key: &str) -> Result<String, StoreError> {
    units_of(&op.data, key).map_err(|e| sql_err(e.reason))
}

fn norm_price(op: &FinOp, key: &str) -> Result<String, StoreError> {
    price_of(&op.data, key).map_err(|e| sql_err(e.reason))
}

fn apply_stock_create(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let symbol = match op.data.get("symbol") {
        Some(Value::String(s)) => {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        }
        None | Some(Value::Null) => None,
        Some(_) => return Err(sql_err("fin.op stock_create: data.symbol musi byt retazec")),
    };
    let note = match op.data.get("note") {
        Some(Value::String(s)) => s.clone(),
        None | Some(Value::Null) => String::new(),
        Some(_) => return Err(sql_err("fin.op stock_create: data.note musi byt retazec")),
    };
    let name = name_of(&op.data, "name", MAX_STOCK_NAME_CHARS).map_err(|e| sql_err(e.reason))?;
    conn.execute(
        "INSERT INTO fin_stock \
         (book_id, stock_id, account_id, name, symbol, note, opened_on, created_at, created_by, version) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 1)",
        params![
            op.book_id,
            data_str(op, "stock_id")?,
            data_str(op, "account_id")?,
            name,
            symbol,
            note,
            data_str(op, "opened_on")?,
            op.ts,
            op.by,
        ],
    )?;
    Ok(())
}

fn apply_stock_state(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    // #4840: `closed_at` na `fin_stock` **nie je** — uzavretie a otvorenie
    // sú bez dátumu. Jediná zmena riadka je `version` (optimistický
    // zámok); ak by niekto chcel stopovať čas uzavretia, musí si vyžiadať
    // zmenu schémy, nie si vymyslieť stĺpec.
    //
    // **WI 428 — parita `version` je pravidlo, nie domnienka.** Práve lebo
    // `fin_stock` nemá príznak uzavretia, je parita verzie to jediné, čo
    // uzavretú akciu od otvorenej rozlíši. Dve skutočnosti, z ktorých
    // vyplýva:
    //  * `stock_create` vkladá `version = 1` (literal v `INSERT`
    //    v `apply_stock_create`) → **nepárna verzia = otvorená akcia**;
    //  * tento `UPDATE` je **jediný** writer na `fin_stock.version` v celom
    //    repozitári (zmerané: `UPDATE fin_stock` sa v `crates/` vyskytuje
    //    raz) a pridá presne 1, takže `stock_close` aj `stock_reopen`
    //    paritu otočia → **párna verzia = uzavretá akcia**.
    // Idempotencia paritu nenaruší: druhá aplikácia tej istej `op_id` je
    // no-op (`fin_applied_op.op_id` je PRIMARY KEY a `apply_op` vkladá
    // `INSERT OR IGNORE`) a `rebuild_projection` zmaže markery operácií
    // tohto logu a potom aplikuje každý op práve raz — verzia teda
    // nenarastie o dva. Pinuje to test
    // `wi350w_parity_version_pinuje_uzavretie_a_idempotenciu` (close ⇒
    // párna, reopen ⇒ nepárna, druhý apply tej istej operácie paritu
    // nezmení). Brána na paritu siahne v `ensure_stock_open`. REST ju na
    // drôte **netvrdí** — handler posiela surové `version` bez derivovaného
    // `closed` a túto neúčasť pinuje `wi350r_list_sedí_a_nederivuje_closed`;
    // pravidlo platí vnútri uzla, navonok ho stále netvrdíme.
    let zmenenych = conn.execute(
        "UPDATE fin_stock SET version = version + 1 WHERE book_id = ?1 AND stock_id = ?2",
        params![op.book_id, data_str(op, "stock_id")?],
    )?;
    if zmenenych == 0 {
        return Err(sql_err("fin.op stock_close/reopen: akcia neexistuje"));
    }
    Ok(())
}

fn apply_trade_buy_sell(conn: &Connection, op: &FinOp, kind: &str) -> Result<(), StoreError> {
    let stock = data_str(op, "stock_id")?;
    let units = norm_units(op, "units")?;
    let price = norm_price(op, "unit_price")?;
    let gross = trade_gross(conn, &op.book_id, &stock, &units, &price).map_err(sql_err)?;
    let lot = if kind == "buy" { Some(data_str(op, "lot_id")?) } else { None };
    conn.execute(
        "INSERT INTO fin_trade \
         (book_id, trade_id, stock_id, lot_id, trade_type, to_stock_id, date, units, unit_price, \
          gross_minor, commission_minor, amount_minor, created_at, created_by) \
         VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, ?7, ?8, ?9, ?10, NULL, ?11, ?12)",
        params![
            op.book_id,
            data_str(op, "trade_id")?,
            stock,
            lot,
            kind,
            data_str(op, "date")?,
            units,
            price,
            gross,
            data_i64(op, "commission_minor")?,
            op.ts,
            op.by,
        ],
    )?;
    Ok(())
}

fn apply_trade_cash(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    // Peňažná vetva `CHECK`: `amount_minor` NOT NULL, zvyšok NULL —
    // presne to zápis drží (brána cez `CASH_KEYS` nepustila nič iné).
    conn.execute(
        "INSERT INTO fin_trade \
         (book_id, trade_id, stock_id, lot_id, trade_type, to_stock_id, date, units, unit_price, \
          gross_minor, commission_minor, amount_minor, created_at, created_by) \
         VALUES (?1, ?2, ?3, NULL, ?4, NULL, ?5, NULL, NULL, NULL, NULL, ?6, ?7, ?8)",
        params![
            op.book_id,
            data_str(op, "trade_id")?,
            data_str(op, "stock_id")?,
            data_str(op, "effect")?,
            data_str(op, "date")?,
            data_i64(op, "amount_minor")?,
            op.ts,
            op.by,
        ],
    )?;
    Ok(())
}

fn apply_price_set(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let source = data_str(op, "source")?;
    let provider = match op.data.get("provider") {
        Some(Value::String(s)) => {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        }
        None | Some(Value::Null) => None,
        Some(_) => return Err(sql_err("fin.op price_set: data.provider musi byt retazec")),
    };
    conn.execute(
        "INSERT INTO fin_price \
         (book_id, stock_id, date, price, source, provider, created_at, created_by) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            op.book_id,
            data_str(op, "stock_id")?,
            data_str(op, "date")?,
            norm_price(op, "price")?,
            source,
            provider,
            op.ts,
            op.by,
        ],
    )?;
    Ok(())
}
