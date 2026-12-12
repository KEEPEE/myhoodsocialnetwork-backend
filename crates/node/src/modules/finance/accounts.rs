//! F18c — perzistencia **účtov a transakcií** (MYHSN-78), druhá vrstva modulu
//! `finance`. Prvá vrstva ([`super`](crate::modules::finance)) vlastní knihy,
//! nastavenia a členstvo; táto vlastňuje `fin_account` a `fin_transaction`.
//!
//! Prečo samostatný súbor: uzol má jediný zdroj pravdy pre `fin.op`
//! (`parse_op`, `pre_append_check`, `apply_op`, `book_checksum`) a ten zostáva
//! v otcovskom module. Tento súbor je jeho **dcéra**, preto priamo používa
//! `is_uuid`, `is_hex64`, `is_canonical_decimal`, `check_amount_scale`,
//! `member_role`, `sql_err` — žiadna validácia sa tu nekopíruje (D-37: jedno
//! miesto, jedna pravda).
//!
//! # D-35: projekcia je čistá funkcia logu
//! - `apply` číta **výhradne** z `op`. Čas nesie `op.ts`, nikdy `now()`.
//! - ID nesie operácia, uzol nič negeneruje.
//! - Idempotencia je v `apply_op` (otcovi) cez `fin_applied_op` — tu sa
//!   opakuje len aplikácia, nie kontrola.
//!
//! # D-43: zámok výpisu zamyká minulosť **vrátane dňa zámku**
//! Predikát je `date <= lock_date` (vrátane dňa zámku). Test `d43_zamok_zamyka_vratane_dna`
//! stráži presne hranicu: deň zámku = odmietnuté, deň po zámku = povolené.
//!
//! # D-56: hranica dátumu je **vrátane**
//! Zostatok k dátumu X zahŕňa transakcie so `date <= X`.
//!
//! # D-56 carve-out: `trashed_on` je **vylúčený** deň
//! Koš nie je effective-from marker, ale deň, od ktorého záznam neplatí.
//! Rada preto vylučujeme `date >= trashed_on` (nie `>`). Je to otvorená otázka
//! na WI 92 — ak riaditeľ rozhodne inak, mení sa jediná konštanta
//! [`TRASH_EXCLUSIVE`] a testy.
//!
//! # Clean-room
//! Kód Money Manager Ex sme nečítali (doc 1017 §5).

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

use myhsn_core::modules::ModuleOpError;

use crate::modules::finance_amount::format_amount_text;
use crate::store::StoreError;

use super::fields::req_str;
use super::{
    check_amount_canonical, check_amount_scale, is_canonical_decimal, is_currency, is_uuid,
    member_role, resolve_currency_scale, resolve_currency_scale_accepted, sql_err, FinOp,
    ParseMode,
};

// --- migrácia v3 ----------------------------------------------------------

/// **Migrácia v3 (MYHSN-78 / F18c):** účty a transakcie.
///
/// Prečo sú dátumové stĺpce `TEXT` a nie INTEGER: `lock_from`, `closed_on` aj
/// `trashed_on` sú **kalmárne dátumy knihy** (ISO `YYYY-MM-DD`), nie časové
/// pečiatky. Uchovávať ich ako epoch sekundy by zlomilo čitateľnosť logu späť
/// (D-35: stav musí byť interpretovateľný bez vedľajších tabuliek) a zmiešalo
/// by dva rôzne časové pojmy — čas operácie (unix sekundy, `created_at`) a
/// kalendárny deň, ku ktorému sa peniaze vzťahujú.
///
/// Prečo je `amount` `INTEGER`: sumy sú **i64 v najmenších jednotkách**
/// (D-35). `REAL` je zakázané — round-trip strata binárneho formátu je presne
/// tá chyba, ktorej sa vyhnúť. Desatinný text z drôtu sa prevádza presne,
/// bez zaokrúhľovania ([`amount_to_minor`]).
///
/// Prečo je index `fin_tx_cover` **covering**: zostatok počítava
/// `SELECT SUM(amount) … WHERE book_id, account_id, date <= ?`. Index
/// `(book_id, account_id, date, amount)` odpovie na dotaz bez prístupu do
/// tabuľky. Namerané: bez covering indexu spomalil zostatok z 9,5 ms na
/// 20,8 ms (spike F18.0). Test `v3_pouziva_covering_index` to stráži na
/// pláne, nie na tvrdení.
pub const MIGRATION_V3: &str = "
CREATE TABLE fin_account (
    book_id           TEXT    NOT NULL,
    account_id        TEXT    NOT NULL,
    name              TEXT    NOT NULL,
    type              TEXT    NOT NULL,
    status            TEXT    NOT NULL,
    currency          TEXT    NOT NULL,
    currency_scale    INTEGER NOT NULL,
    initial_balance   INTEGER NOT NULL DEFAULT 0,
    parent_id         TEXT,
    credit_limit      TEXT,
    lock_from         TEXT,
    closed_on         TEXT,
    trashed_on        TEXT,
    position          INTEGER NOT NULL DEFAULT 0,
    created_at        INTEGER NOT NULL,
    created_by        TEXT    NOT NULL,
    version           INTEGER NOT NULL,
    PRIMARY KEY (book_id, account_id)
) STRICT;
CREATE UNIQUE INDEX fin_account_name_live ON fin_account (book_id, name) WHERE trashed_on IS NULL;
CREATE INDEX fin_account_book ON fin_account (book_id);
CREATE TABLE fin_transaction (
    book_id     TEXT    NOT NULL,
    tx_id       TEXT    NOT NULL,
    account_id  TEXT    NOT NULL,
    date        TEXT    NOT NULL,
    amount      INTEGER NOT NULL,
    category_id TEXT,
    payee_id    TEXT,
    note        TEXT    NOT NULL DEFAULT '',
    status      TEXT    NOT NULL DEFAULT 'unreconciled',
    trashed_on  TEXT,
    created_at  INTEGER NOT NULL,
    created_by  TEXT    NOT NULL,
    version     INTEGER NOT NULL,
    PRIMARY KEY (book_id, tx_id)
) STRICT;
-- covering: KAŽDÝ stĺpec, ktorý dotaz na zostatok číta, je v indexe —
 -- vrátane `status`, lebo zrušené (void) položky do zostatku nepatria.
 -- vrátane `trashed_on`, lebo predikát koša je súčasťou každého zostatku.
 -- Bez neho by SQLite musel dopĺňať riadok z tabuľky a plán by už
 -- NEBOL covering, čo by bolo v rozpore s meraním zo spike F18.0.
 -- Karta MYHSN-78 žiada `(account_id, date)` — to je tu prefix.
 CREATE INDEX fin_tx_cover ON fin_transaction (book_id, account_id, date, amount, trashed_on, status);
CREATE INDEX fin_tx_account ON fin_transaction (book_id, account_id);
-- Zoznam transakci knihy (bez filtra uctu) sa bez tohto indexu **triedi**
-- do docasneho B-stroma. EXPLAIN QUERY PLAN ukazal
--   SEARCH fin_transaction USING INDEX fin_tx_account (book_id=?)
--   USE TEMP B-TREE FOR ORDER BY
-- a keyset stratil vyhodu, ktoru mu karta pripisuje. Tento index je presne
-- poradie dopytu (date DESC, tx_id DESC), takže stránkovanie ide po indexe.
CREATE INDEX fin_tx_list ON fin_transaction (book_id, date DESC, tx_id DESC);
";

/// **F18c (MYHSN-78): aditívne stĺpce účtu.** Karta menuje polia, ktoré uzol
/// nikdy neuchovával — číslo účtu, obľúbenosť, ikonu a dátum počiatočného
/// zostatku. FE ich potrebuje (navigátor „len obľúbené“, zoznam účtov), a
/// keby ich uložil len u seba, kniha by sa medzi uzlami **rozšla**: tieto
/// hodnoty sú súčasťou knihy, nie zobrazenia jedného zariadenia.
///
/// Prečo `favorite INTEGER NOT NULL DEFAULT 0`: SQLite pri `ADD COLUMN
/// NOT NULL` vyžaduje konštantný default; `0` je kanonická podoba „nie je
/// obľúbené“ a existujúce riadky sa neprepisujú. Textové polia sú
/// NULL-ovateľné — „bez ikony“ nie je prázdny reťazec, ale absencia hodnoty,
/// a to je aj to, čo FE dostane v JSON.
///
/// Meno `account_number` (nie `number`): SQLite `number` síce nie je kľúčové
/// slovo, ale je to názov typového kľúčového slova a stĺpec susedí s
/// `account_id` — dlhší názov je čitateľnejší než úspora troch znakov.
pub const MIGRATION_V8: &str = "
ALTER TABLE fin_account ADD COLUMN favorite       INTEGER NOT NULL DEFAULT 0;
ALTER TABLE fin_account ADD COLUMN icon           TEXT;
ALTER TABLE fin_account ADD COLUMN account_number TEXT;
ALTER TABLE fin_account ADD COLUMN initial_date   TEXT;
";

/// **F18i rez 1 (MYHSN-84 / WI 60): `followup` na transakcii.** Karta
/// preberá pole „followup id“ z MMEX (doc 1018 §2.4) — údaj, ktorý patrí
/// k položke a nie do poznámky: krátky text alebo dátum, kedy sa má položka
/// skontrolovať. FE ho potrebuje v zozname aj v detaile, a keby ho uchovával
/// len u seba, kniha by sa medzi uzlami rozšla (rovnaký dôvod ako pri
/// `icon`/`account_number` v V8).
///
/// **Aditívne, NULL-ovateľné, bez DEFAULTU:** „bez follow-up“ nie je prázdny
/// reťazec, ale absencia hodnoty — a SQLite pri `ADD COLUMN` bez defaultu
/// existujúce riadky vôbec neprepisuje. Žiadny publikovaný formát sa
/// nemení; mení sa **definícia súčtu** (feed `fin_transaction` pribudol
/// stĺpec), preto bump `FIN_PROJECTION_VERSION` 10 → 11 — stará cache
/// súčtov by tvrdila hodnotu, ktorú pod novou definíciou nik nevypočítal
/// (D-35: rebuild, nie migrácia).
///
/// **D-100: merge až po OK druhého manažéra.** Verzia **13** je rezervovaná
/// na WI 60 pred prvým commitom (D-62: poradie verzií = poradie merge);
/// V12 patrila F18g (WI 58, MR !79) a je už v `main`.
/// **WI 65 (MYHSN-89 F18n rez 3): covering index pre agregáciu podľa
/// kategórie.** Dôvod je nameraný, nie estetický: bez tohto indexu je plán
/// kategóriového reportu
///
/// ```text
/// SEARCH t USING INDEX fin_tx_list (book_id=?)
/// USE TEMP B-TREE FOR GROUP BY
/// ```
///
/// a `fin_tx_list` **neobsahuje `category_id`** — SQLite teda pre každých
/// 1 000 000 riadkov dopĺňa riadok z tabuľky. Merané (release, 1M riadkov):
/// **1,399 ms**, teda nad cieľom karty (< 1 s). Mesačný report pritom vyšiel
/// 588 ms, lebo ten *majú* covering index `fin_tx_cover`. Rozdiel nie je
/// agregácia, ale práve dopĺňanie riadkov — tá istá trieda chyby, akú karta
/// zakazuje pri `json_extract` (22,7x).
///
/// Index je **aditívny a nemění projekciu**: kontrolný súčet knihy sa počíta
/// z hodnôt stĺpcov, nie z indexov, preto `FIN_PROJECTION_VERSION` nerastie a
/// rebuild-test ostáva na tom istom súčte. Pridanie indexu je migrácia, nie
/// rebuild — D-35 hovorí o zmene *schémy projekcie*, nie o indexoch.
pub const MIGRATION_V14_TX_CAT_INDEX: &str = "
CREATE INDEX fin_tx_cat ON fin_transaction (book_id, category_id, trashed_on, account_id, amount);
";

// --- migracia V24 ---------------------------------------------------------

/// **Migrácia V24 (WI 469, písomné OK riaditeľa na migráciu):** kryce indexy
/// `fin_tx_cover` (V3) a `fin_tx_cat` (V14) dostavaju **`tx_id`**.
///
/// **Precio teraz:** od kariet 443/448 pocítajú agregáty príjmov/výdavkov s
/// predikátom `transfer_link::EXCLUDE_LIVE_TRANSFER_LEGS`, ktorý je
/// korelovaný na `(l.book_id, l.tx_id)`. Dopyt preto potrebuje **`t.tx_id`**
/// z `fin_transaction`. `tx_id` **nie je rowid** — je to TEXT stlpec, takže
/// index bez neho nedokáže odpovedat a SQLite spadne z
/// `USING COVERING INDEX` na `USING INDEX` + doplnovanie riadkov z tabule.
/// Presne tá trieda chyby, ktorú WI 65 rezu 3 / WI 184 merali na
/// `fin_tx_list`, sa vrátila predikátom, nie SQL. Namerané pred migráciou
/// (`EXPLAIN QUERY PLAN` nad produkcnými templátmi — stráž
/// `wi469_dashboard_a_projekty_plany_...` v `finance_wi469_plan_guards.rs`):
/// `totals_sql` aj `top_sql` išli `SEARCH t USING INDEX fin_tx_list` a
/// agregát projektov `SEARCH t USING INDEX fin_tx_cat` — **bez COVERING**.
///
/// **Co mení: len indexy.** `DROP INDEX` + `CREATE INDEX` s **rovnakým menom
/// a rovnakými stlpcami, `tx_id` navyše na konci**. Žiadna tabula, žiadny
/// stlpec, žiadne dáta, žiadna projekcia. Kontrolný súcet knihy sa počíta z
/// hodnôt stlpcov, nie z indexov, preto `FIN_PROJECTION_VERSION` **nerastie**
/// — tá istá veta, ktorou V14 odôvodnil, ze pridanie indexu je migrácia a nie
/// rebuild (D-35).
///
/// **Precio `tx_id` na konci:** poradie stlpcov rozhoduje o použitel'nosti
/// prefixu pre eq/range. `tx_id` sa nikde nefiltruje ako rozsah — je to len
/// krycie stlpec pre korelovaný subquery — preto patrí na koniec, aby prefix
/// `(book_id, …)` ostal nedotknutý a plány, ktoré už dnes green sú (zostatok
/// cez `fin_tx_cover`, reporty cez `fin_tx_cat`), sa nemenili.
///
/// **Down** je [`MIGRATION_V24_DOWN`]: recreate presne starých definícií.
/// Rebrík migrácií je dopredu (D-62), down sa **neregistruje** v
/// `migrations()` — je to operacný návrat a predmet stráže
/// `wi469_v24_down_migracia_vracia_presne_stare_indexy`, ktorá porovnáva DDL
/// z `sqlite_master`, nie tvrdenie.
pub const MIGRATION_V24: &str = "
DROP INDEX fin_tx_cover;
CREATE INDEX fin_tx_cover ON fin_transaction (book_id, account_id, date, amount, trashed_on, status, tx_id);
DROP INDEX fin_tx_cat;
CREATE INDEX fin_tx_cat ON fin_transaction (book_id, category_id, trashed_on, account_id, amount, tx_id);
";

/// **Down migrácia k V24** — recreate starých indexov **bez** `tx_id`,
/// DOSLOVNE definície z [`MIGRATION_V3`] (`fin_tx_cover`) a
/// [`MIGRATION_V14_TX_CAT_INDEX`] (`fin_tx_cat`). Rebrík je dopredu
/// (`apply_module_migrations` nepozná spätný chod), preto táto konštanta
/// **nie je** položkou `migrations()` — je to návrat pre operátora a predmet
/// stráže `wi469_v24_down_migracia_vracia_presne_stare_indexy`
/// (`finance_wi469_plan_guards.rs`).
pub const MIGRATION_V24_DOWN: &str = "
DROP INDEX fin_tx_cover;
CREATE INDEX fin_tx_cover ON fin_transaction (book_id, account_id, date, amount, trashed_on, status);
DROP INDEX fin_tx_cat;
CREATE INDEX fin_tx_cat ON fin_transaction (book_id, category_id, trashed_on, account_id, amount);
";

pub const MIGRATION_V13: &str = "
ALTER TABLE fin_transaction ADD COLUMN followup TEXT;
";

// --- slovnik typov --------------------------------------------------------

/// Sedem **bežných** vstavaných typov. Kľúče sú kanonické `AccountType::key()`
/// z domény (`crates/finance`) — uzol ich nepredefinováva.
///
/// Karta MYHSN-78 menuje šesť typov (bežný, sporiteľný, kreditná karta, úver,
/// investičný, obchodný); doména v `main` má sedem kľúčov a je zlúčená skôr,
/// preto je autoritou. Rozdiel v menovaní je nahlásený riaditeľovi, nie
/// zapracovaný ticho do uzla.
pub const ACCOUNT_TYPES: [&str; 7] = [
    "cash",
    "checking",
    "credit_card",
    "loan",
    "term_deposit",
    "investment",
    "asset",
];

/// Historický typ „Shares“ (doc 1018 §2.3). Bežný založenie ho odmieta;
/// patrí len importu, ktorý tento rez nedodáva.
///
/// `pub` (WI 181): kontraktový test `kontraktove_fixtures_d69_typy_uctov`
/// generuje fixtúru `account_types.json` priamo z týchto konštánt, takže
/// fixtúra nemôže byť kópiou, ktorá sa rozíde so zdrojom typov. Mení sa len
/// viditeľnosť pre test; správanie uzla (odmietnutie pri create) je bez zmeny.
pub const HISTORICAL_TYPES: [&str; 1] = ["shares"];

const ACCOUNT_STATUSES: [&str; 2] = ["open", "closed"];
/// Päť stavov transakcie (doc 1018 §2.4): Neodsúhlasená, Odsúhlasená,
/// Neplatná, **Na preverenie** a **Duplicitná**. Rozšírenie je **aditívne** —
/// tri existujúce kódy sa nepremenovali ani nepresunuli, takže log, ktorý
/// vznikol pred F18i, sa replayuje bez zmeny (pravidlo #1788: slovník sa
/// rozširuje, nikdy sa z neho neodoberá). `followup` a `duplicate` padnú
/// dnu predikátu `Basis::All` (vylučuje len `void`) a mimo `Basis::Reconciled`
/// (pripúšťa len `reconciled`) — semantiku zostatku to mení samo o sebe a
/// bez ďalšej kódocej zmeny.
const TXN_STATUSES: [&str; 5] = ["unreconciled", "reconciled", "void", "followup", "duplicate"];

/// Stavy, ktoré **hromadná operácia** `txn_reconcile` pripúšťa (doc 1018
/// §2.9 „Odsúhlasiť“ / „Odsúhlasiť neskôr“): odsúhlasiť, ododsúhlasiť a
/// označiť na preverenie. `void` tu **nie je** — zrušiť položku znamená
/// iný úmysel než vyrovnať výpis, a patrí jedine na cestu `txn_update`,
/// kde klient vidí, čo robí s jednotlivou položkou.
const RECONCILE_STATUSES: [&str; 3] = ["reconciled", "followup", "unreconciled"];

/// Tvrdý strop počtu transakcií v jednej hromadnej operácii. Dôvod nie je
/// komfort: `gate` overuje **každú** transakciu (existencia, kôš, zámok)
/// pred aplikáciou a `apply` ich aktualizuje jednu po druhej v tej istej
/// SQLite transakcii — bez stropu by jedna operácia zamkla log knihy na
/// ľubovoľne dlho a klient by nemal žiadny strop, podľa ktorého by si
/// výber rozdelil. 500 je rádovo viac, než koľko položiek sa zmestí na
/// obrazovku dialogu „Reconcile all“, a strop je **hlasný kód**, nie
/// tiché orezanie.
const RECONCILE_MAX_TX_IDS: usize = 500;

/// Šesť nových typov operácií tohto rezu.
/// Operácie, ktoré priniesol F18c — **účty aj transakcie**. Názov je
/// historický: volá sa na ne „account ops“, lebo vznikli okolo účtov, ale
/// zahŕňajú aj transakcie. Preto je vedľa [`MANAGE_OP_TYPES`] — to je
/// podmnožina, ktorú smie meniť len Vlastník a Správca.
pub const ACCOUNT_OP_TYPES: [&str; 8] = [
    "account_create",
    "account_update",
    "account_trash",
    "txn_create",
    "txn_update",
    "txn_delete",
    // WI 90 (F18 cross-book): prevod medzi knihami. Zdieľa tvarovú bránu,
    // maticu rolí aj aplikáciu tohto modulu; prichádza **len RESTom** —
    // WS ho odmieta kódom `transfer_ws_unsupported` (`pre_append_check`).
    "txn_transfer",
    // F18i rez 1 (MYHSN-84 / WI 60): **hromadné odsúhlasenie** výpisu
    // (doc 1018 §2.9). Zdieľa tvarovú bránu, maticu rolí aj aplikáciu
    // tohto modulu — nie je to spravovací zásah do účtu, ale transakčný
    // zápis, preto nie je v [`MANAGE_OP_TYPES`] a Čitateľ ho odmieta
    // kódom `not_member` (nie `not_manager`).
    "txn_reconcile",
];

pub fn is_account_op(op_type: &str) -> bool {
    ACCOUNT_OP_TYPES.contains(&op_type)
}

/// Spravovacie podmnožina (účty): rozhoduje len o **chybovom kóde**, lebo
/// matica rolí je v `role_allows`. Bez tohto rozlíšenia by transakcia
/// odmietnutá Čitateľom niesla `not_manager` a klient by nevedel, o čo išlo.
pub const MANAGE_OP_TYPES: [&str; 3] = ["account_create", "account_update", "account_trash"];

pub fn is_manage_op(op_type: &str) -> bool {
    MANAGE_OP_TYPES.contains(&op_type)
}

/// `trashed_on` je **vylúčený** deň (carve-out z D-56, otvorená otázka WI 92).
/// `false` by znamenalo výklad „vrátane“ — potom by sa zmenila len táto
/// konštanta a predikát v [`LIVE_TX`].
pub const TRASH_EXCLUSIVE: bool = true;

/// Jediné miesto, kde sa definuje „živá transakcia“. Je to **jediná** cesta,
/// ako k definícii pristupovať: dotaz na zostatok sa stavia okolo nej, teda
/// sa nemôže stať, že by kontrola zámku a dotaz na zostatok mali rôzne
/// vylúčenie koša (chyba, ktorú by neodhalil žiadny test).
// Rozhoduje **dátum pohľadu** (`?3`), nie dátum položky. Doména to má
// presne tak (`balance.rs::counts_in`: `as_of < trashed_on`), a keby uzol
// porovnával `date < trashed_on`, položka by zmizla z minulých pohľadov
// neskor, než má — tichá chyba, ktorú paritný test chytá.
pub const LIVE_TX: &str = if TRASH_EXCLUSIVE {
    "trashed_on IS NULL OR ?3 < trashed_on"
} else {
    "trashed_on IS NULL OR ?3 <= trashed_on"
};

/// Dva **čítacie základy** zostatku (MYHSN-78: «zostatok aktuálny, odsúhlasený,
/// k dátumu, s/bez budúcich»). Menovo zrkadlí `finance::BalanceBasis` z domény:
/// uzol aj doména musia počítať ten istý pohľad, inak vzniknú dve cesty, ktoré
/// sa navzájom nekryjú testom — presne proti tomu je stráž
/// `parita_uzol_vs_domena_*`.
///
/// `Reconciled` neznamená „bez zrušených": znamená „len odsúhlasené výpisom",
/// čiže `status = 'reconciled'`. `void` nevstúpi ani do `All`, ani sem —
/// to je iný rozmer, nie základ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Basis {
    All,
    Reconciled,
}

impl Basis {
    /// Povolené hodnoty parametra `basis`. Jeden zoznam pre všetky troje dverí
    /// (zoznam, účet, `/balance`) — tri dvere, jedna konštanta, ako pri
    /// [`super::ALL_TIMES`].
    pub const PARAM: &'static str = "basis";
    pub const VALUES: [&'static str; 2] = ["all", "reconciled"];

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "all" => Some(Basis::All),
            "reconciled" => Some(Basis::Reconciled),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Basis::All => "all",
            Basis::Reconciled => "reconciled",
        }
    }

    fn status_predicate(self) -> &'static str {
        match self {
            Basis::All => "status <> 'void'",
            Basis::Reconciled => "status = 'reconciled'",
        }
    }
}

/// Dotaz na zostatok podľa základu. **D-56: hranica vrátane** (`date <= ?3`).
/// Stavia sa okolo [`LIVE_TX`], preto sa definícia koša nedá rozísť. Parametrov
/// je vždy tri — aj `LIVE_TX` siahne na `?3`, takže sa nesmie meniť ani počet,
/// ani poradie (D-60 viaže plán na tú istú funkciu ako produkcia).
pub fn balance_sql(basis: Basis) -> String {
    format!(
        "SELECT SUM(amount) FROM fin_transaction \
         WHERE book_id = ?1 AND account_id = ?2 AND date <= ?3 \
           AND {} AND ({LIVE_TX})",
        basis.status_predicate()
    )
}

/// Dotaz na zostatok účtu k dátumu — základ `All`.
/// Test `v3_pouziva_covering_index` kontroluje plán tohto dotazu, nie kópiu.
pub fn balance_as_of_sql() -> String {
    balance_sql(Basis::All)
}

// --- validácia tvaru (parse_op, bez prístupu k DB) ------------------------

fn opt_str<'a>(data: &'a Value, key: &str) -> Result<Option<&'a str>, ModuleOpError> {
    match data.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(ModuleOpError::new(format!(
            "fin.op: data.{key} musi byt retazec alebo null"
        ))),
    }
}

pub(super) fn req_uuid(data: &Value, key: &str) -> Result<String, ModuleOpError> {
    let s = req_str(data, key)?;
    if !is_uuid(s) {
        return Err(ModuleOpError::new(format!(
            "fin.op: data.{key} musi byt UUID (lowercase)"
        )));
    }
    Ok(s.to_string())
}

// `pub(super)` (WI 349): dcérsky modul `assets` potrebuje tú istú kontrolu
// UUID; napísať ju druhý raz by bola druhá pravda (D-37).
pub(super) fn opt_uuid(data: &Value, key: &str) -> Result<Option<String>, ModuleOpError> {
    match opt_str(data, key)? {
        None => Ok(None),
        Some(s) => {
            if !is_uuid(s) {
                return Err(ModuleOpError::new(format!(
                    "fin.op: data.{key} musi byt UUID (lowercase)"
                )));
            }
            Ok(Some(s.to_string()))
        }
    }
}

/// Formátová kontrola ISO dátumu `YYYY-MM-DD`. Kalendárna správnosť (30. 2.)
/// sa tu zámernie nekontroluje: uzol uchováva deň tak, ako ho priniesla
/// operácia, a kalendár rieši doména pri zápise položiek (F18d).
pub fn is_iso_date(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    let digits = |r: std::ops::Range<usize>| b[r.clone()].iter().all(u8::is_ascii_digit);
    if !digits(0..4) || !digits(5..7) || !digits(8..10) {
        return false;
    }
    let year: i32 = s[0..4].parse().unwrap_or(0);
    let month: u32 = s[5..7].parse().unwrap_or(0);
    let day: u32 = s[8..10].parse().unwrap_or(0);
    (1000..=9999).contains(&year) && (1..=12).contains(&month) && (1..=31).contains(&day)
}

// `pub(super)` (WI 349): rovnaká kontrola ISO dňa pre modul `assets`
// (`opened_on`, `closed_at`, `trashed_at`) — jedna veta, jedno pravidlo.
pub(super) fn req_date(data: &Value, key: &str) -> Result<String, ModuleOpError> {
    let s = req_str(data, key)?;
    if !is_iso_date(s) {
        return Err(ModuleOpError::new(format!(
            "fin.op: data.{key} musi byt ISO datum YYYY-MM-DD"
        )));
    }
    Ok(s.to_string())
}

pub(super) fn opt_date(data: &Value, key: &str) -> Result<Option<String>, ModuleOpError> {
    match opt_str(data, key)? {
        None => Ok(None),
        Some(s) => {
            if !is_iso_date(s) {
                return Err(ModuleOpError::new(format!(
                    "fin.op: data.{key} musi byt ISO datum YYYY-MM-DD"
                )));
            }
            Ok(Some(s.to_string()))
        }
    }
}

/// `opt_date` s tou istou hláškou, ale **prázdny reťazec je platná
/// hodnota** = „vymaž“. Bez tohto by sa dátum dal len prepísať iným
/// dátumom, nie zmazať — a klient by posielal falošný dátum len preto,
/// aby niečo zmazal. To je presne ten druh nátlaku na klamstvo, ktorému
/// sa tu bránime.
fn opt_date_or_clear(data: &Value, key: &str) -> Result<(), ModuleOpError> {
    match opt_str(data, key)? {
        None | Some("") => Ok(()),
        Some(s) if is_iso_date(s) => Ok(()),
        Some(_) => Err(ModuleOpError::new(format!(
            "fin.op: data.{key} musi byt ISO datum YYYY-MM-DD"
        ))),
    }
}

fn check_name(name: &str) -> Result<(), ModuleOpError> {
    if name.trim().is_empty() {
        return Err(ModuleOpError::new("empty_name: nazov nesmie byt prazdny"));
    }
    if name.chars().count() > 200 {
        return Err(ModuleOpError::new("name_too_long: nazov ma max 200 znakov"));
    }
    if name.chars().any(|c| c.is_control()) {
        return Err(ModuleOpError::new("name_control_chars: nazov nesmie obsahovat riadiace znaky"));
    }
    Ok(())
}

/// Strop dĺžky krátkeho textového metadata (ikona, číslo účtu). Tieto
/// hodnoty putujú do logu, do súčtu knihy aj do každého ďalšieho
/// `account_update`, preto nemôžu byť ľubovoľne dlhé. 64 znakov je toľko,
/// koľko unesie riadok zoznamu na obrazovke telefónu — viac je údaj, ktorý
/// patrí do poznámky, a tá má vlastné pravidlá.
const META_TEXT_MAX: usize = 64;

/// Krátke textové metadata: riadiace znaky a dĺžka nad strop sa odmietajú.
/// Prázdny reťazec **nie je hodnota** — je to žiadosť o vymazanie, preto ho
/// tu neprepúšťame ako text; aplikácia pri ňom zapíše NULL.
fn check_meta_text(data: &Value, key: &str, max: usize) -> Result<(), ModuleOpError> {
    let Some(v) = opt_str(data, key)? else {
        return Ok(());
    };
    if v.chars().any(|c| c.is_control()) {
        return Err(ModuleOpError::new(format!(
            "{key}_control_chars: {key} nesmie obsahovat riadiace znaky"
        )));
    }
    if v.chars().count() > max {
        return Err(ModuleOpError::new(format!("{key}_too_long: {key} ma max {max} znakov")));
    }
    Ok(())
}

/// `favorite` je na drôte boolean. Tolerantne prijímame aj `0`/`1`, lebo
/// JSON bez typu a SQLite INTEGER sa bežne zamieňajú. **Iná** hodnota sa
/// odmieta: tichý preklad `2` na „pravda“ by do knihy zapísal výmysel a
/// nabudúce by sa odmietol, čo je presne ten druh rozdielu medzi uzlom a
/// FE, ktorý sa ťažko hľadá.
fn check_favorite(data: &Value) -> Result<(), ModuleOpError> {
    match data.get("favorite") {
        None | Some(Value::Null) | Some(Value::Bool(_)) => Ok(()),
        Some(Value::Number(n)) if matches!(n.as_i64(), Some(0) | Some(1)) => Ok(()),
        _ => Err(ModuleOpError::new(
            "invalid_favorite: favorite je true/false alebo 0/1",
        )),
    }
}

/// Kanonická podoba `favorite` pre SQLite (INTEGER 0/1). `None` znamená
/// „pole nie je významné“ — pri create dosadí default 0, pri update sa
/// stĺpec nemení.
fn favorite_of(data: &Value) -> Option<i64> {
    match data.get("favorite") {
        Some(Value::Bool(b)) => Some(*b as i64),
        Some(Value::Number(n)) => n.as_i64().filter(|v| *v == 0 || *v == 1),
        _ => None,
    }
}

/// Textové metadata pri **create**: chýbajúce pole aj prázdny reťazec sú
/// NULL. Prázdny reťazec je žiadosť o vymazanie — uložiť `""` by v JSON
/// znamenalo inú hodnotu než `null` a FE by z toho vykreslil ikonu bez
/// znaku alebo číslo bez čísla.
fn meta_text(op: &FinOp, key: &str) -> Option<String> {
    opt_text(op, key)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Deklarovaná škála meny z `data`. `None` = nedeclarovaná (doména dosadí ISO
/// škálu). Hodnota mimo `0..=8` sa tu zahodí; `validate_shape` ju odmietne
/// s hláškou skôr, než sa dostane do aplikácie.
fn declared_scale(data: &Value) -> Option<u8> {
    data.get("currency_scale")
        .and_then(Value::as_i64)
        .filter(|v| (0..=8).contains(v))
        .map(|v| v as u8)
}

fn check_amount_field(data: &Value, key: &str) -> Result<(), ModuleOpError> {    match data.get(key) {
        None | Some(Value::Null) => Ok(()),
        Some(Value::String(s)) => {
            if !is_canonical_decimal(s.as_str()) {
                return Err(ModuleOpError::new(format!(
                    "fin.op: data.{key} '{s}' nie je kanonicky desatiny text"
                )));
            }
            Ok(())
        }
        Some(_) => Err(ModuleOpError::new(format!(
            "fin.op: data.{key} musi byt retazec s desatinnou sumou"
        ))),
    }
}

fn check_int_field(data: &Value, key: &str) -> Result<Option<i64>, ModuleOpError> {
    match data.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_i64()
            .ok_or_else(|| ModuleOpError::new(format!("fin.op: data.{key} musi byt cele cislo")))
            .map(Some),
        Some(_) => Err(ModuleOpError::new(format!(
            "fin.op: data.{key} musi byt cele cislo"
        ))),
    }
}

/// **WI 90:** neznáme kľúče v `data` odmietame hlasným kódom, nie tichým
/// ignorovaním. Audit ukázal, že `txn_create` neznámy kľúč ticho prehliadne
/// (preklep v `category_id` = stratený úmysel klienta bez chyby). Nová
/// operácia tú chybu neopakuje: kľúč, ktorý tvar nepripúšťa, je chyba dopytu
/// a musí sa vrátiť späť klientovi, nie zmiznúť.
///
/// `pub(super)` preto, lebo pravidlo nepatrí len účtom: aj `payees` (WI 124)
/// ho potrebuje na tej istej ceste. Dve kópie tohto funkcie by sa časom
/// rozišli a neznámy kľúč by sa na jednej ceste ticho prehliadol.
///
/// **WI 170 (rozhodnutie riaditeľa #1788):** stráž platí len v
/// [`ParseMode::Live`]. Rozhoduje o tom, či *nový* dopyt prejde — nie o tom,
/// či prehráme záznam, ktorý už v logu alebo archíve je. WI 149 ju nasadilo
/// až po tom, čo uzol roky takýmito operáciami prešiel (vtedy zmerané:
/// `txn_create` s `amounte` vrátilo 201 a suma sa uložila bez chyby), takže
/// v logoch a archívoch uzlov, ktoré nevidíme, také operácie ležia. V
/// [`ParseMode::Replay`] sa neznámy kľúč ignoruje — presne správanie pred
/// !75. Rozhodnutie je **v tejto funkcii**, nie v desiatkach jej volaní:
/// kto zajtra pridá ďalší zoznam povolených kľúčov, nesmie pri tom zabudnúť
/// na replay a spätne sprísniť minulosť. Pravidlá **tvaru** okolo toho
/// (povinné polia, UUID, kanonická `amount`) v Replay režime platia ďalej —
/// replay nie je režim „všetko prejde“.
pub(super) fn reject_unknown_keys(
    data: &Value,
    allowed: &[&str],
    mode: ParseMode,
) -> Result<(), ModuleOpError> {
    if mode == ParseMode::Replay {
        return Ok(());
    }
    let Some(map) = data.as_object() else {
        return Ok(()); // `parse_op` overuje, že data je objekt — tu len istota
    };
    for key in map.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(ModuleOpError::new(unknown_field_veta(
                key.as_str(),
                allowed,
            )));
        }
    }
    Ok(())
}

/// **WI 330 (D-37):** jedna klientská veta pre dvoch producentov.
///
/// Neznámy kľúč odmietajú dve miesta a pred touto kartou sa líšili textom:
///
/// * táto validácia (modulová, WS aj REST cesty idúce cez `parse_op`) písala
///   slovenskú vetu menujúcu zlý kľúč aj povolené,
/// * REST extraktor `CodedJson` v `rest_accounts.rs` pustil do poľa `error`
///   **surovú anglickú serde správu** vrátane súradnice `at line 1 column 79`.
///
/// Klient sa teda dozvedel inú vec podľa toho, *kde* v stacku preklep padol —
/// a na troch zo štyroch rout na `CodedJson` to nebola ani fixtúra, len inline
/// assert. Znenie ponecháva slovenská cesta: pinuje ju fixtúra
/// `error_payment_link_unknown_field.json`, menuje kľúč aj povolené a
/// neprezrádza súradnicu klientského tela.
pub(super) fn unknown_field_veta(key: &str, allowed: &[&str]) -> String {
    format!(
        "unknown_field: kľúč „{key}“ v tejto operácii nepatrí (dovolené: {})",
        allowed.join(", ")
    )
}

/// **WI 330:** veta na prípad, keď serde text nedokážeme rozložiť (zmení ho
/// závislosť). Surovú vetu klient **nedostane** — karta to zakazuje — a o
/// niečo menej informácií je poctivejšie než cudzí jazyk so súradnicou.
/// Surový text patrí do logu, nie do odpovede.
pub(super) const UNKNOWN_FIELD_VETA_VSEOBECNA: &str =
    "unknown_field: telo dopytu obsahuje kľúč, ktorý v tejto operácii nepatrí";

/// **WI 149:** povolené kľúče `data` pre `txn_create` — tá istá množina, ktorú
/// deserializuje REST DTO `NewTxn` (D-37: jedna tvarová validácia pre WS aj
/// REST).
const TXN_CREATE_KEYS: &[&str] = &[
    "tx_id",
    "account_id",
    "date",
    "amount",
    "category_id",
    "payee_id",
    // **WI 265 (F20.3):** väzba na projekt / nákladové stredisko — aditívne
    // pole (žiadny nový OP_TYPE), tvarovo UUID alebo null, existenciu a kôš
    // stráži `projects::check_project_ref` v bráne (D-125 abeceda).
    "project_id",
    "note",
    "status",
    "splits",
    // WI 263 (F19e-3): väzba nôh prevodu ride na `txn_create` ako `splits`
    // (M2 #3243) — žiadny nový OP_TYPE (37), len aditívne pole.
    "transfer_link",
    // F18i rez 1 (WI 60): follow-up údaj položky (doc 1018 §2.4).
    "followup",
    // **WI 303 (D-174):** väzba na schválený výdavok — aditívne pole
    // (žiadny nový OP_TYPE), tvarovo UUID. Write-cesta ho píše do
    // `txn_create` appendovanej pri dovŕšení schválenia a `apply_txn_create`
    // ním píše cache-pointer `fin_expense.tx_id` (replay ho nastaví bez
    // čítania politiky — to je podstata opravy). REST DTO `NewTxn` ho **nepozná**
    // (telá ho odmietnu na DTO), WS klient áno — preto ho stráži brána
    // (`gate` arm `txn_create`: výdavok existuje, je `approved` a bez
    // pohybu), nikdy nie ticho.
    "expense_id",
    // **WI 300 (G5e, #3809):** identita importnej dávky — aditívne pole,
    // ktoré píše **len** write-knižnica `mmex_import::import_mmb` do `data`
    // každej operácie svojej dávky. REST DTO ho nepozná (telá ho odmietnu
    // na DTO), WS klient áno — a práve preto je tu: bez neho by
    // `reject_unknown_keys` (Live) odmietol operáciu, ktorú uzol sám
    // appendol pri commite (živo by to roztrhlo `import_commit`). V
    // `ParseMode::Replay` sa neznáme kľúče ignorujú (`reject_unknown_keys`,
    // accounts.rs ~603 — overené), takže staré logy bez neho sa replaynú
    // bez zmeny (podmienka 7 karty — test v `finance_wi300_import_undo`).
    "batch_id",
];

/// **WI 149:** povolené kľúče `data` pre `txn_update`. `expected_version` je
/// tu, lebo je to kľúč tejto operácie — REST ho číta z tela (`TxnUpdate`) a
/// posiela ho ako pole **obálky** `fin.op` (`parse_op`).
///
/// **WI 162 rez 2:** WS klient, čo ho dá do `data`, ho od tohto rezu
/// **dostane aplikovaný**. Pred ním bol kľúč povolený, ale nik ho nečítal:
/// klient si myslel, že má optimistic locking, a prepisoval bez kontroly
/// verzie — tichá lživosť, ktorú zakazuje D-64. `parse_op` dnes číta verziu
/// z obálky **aj** zo `data` a pri rôznych hodnotách odmietne operáciu
/// menovaným kódom `expected_version_conflict` (422, žiadna tichá
/// precedencia). Pôvodná veta tohto komentára tvrdila opak a po zmene by
/// klamala, preto je prepísaná.
const TXN_UPDATE_KEYS: &[&str] = &[
    "tx_id",
    "date",
    "amount",
    "category_id",
    "payee_id",
    // **WI 265 (F20.3):** aditívne pole — update vie nastaviť aj vymazať
    // (`null`), rovnako ako `category_id` (D-64: absencia nie je vymazanie).
    "project_id",
    "note",
    "status",
    // F18i rez 1 (WI 60): follow-up údaj (doc 1018 §2.4). Práve **tento**
    // zoznam rozhoduje, či klient dostane `unknown_field` alebo prepísanie:
    // WI 149 pridal `expected_version` a pri tom sa ukázalo, že zabudnutý
    // kľúč sa prejaví ako 422 na správnej operácii — teda ako chyba, ktorú
    // klient nemôže opraviť inak ako úpravou zoznamu v uzle.
    "followup",
    "splits",
    "expected_version",
];

/// **WI 162 vec 1:** povolené kľúče `data` pre `account_create`.
///
/// Množina nie je odvodená od toho, čo *kontroluje* `validate_shape`, ale od
/// toho, čo do `data` uzol **skutočne dostane**: REST handler skladá `data` z
/// DTO `NewAccount` (plus `account_id` z cesty) a WS klient posiela tú istú
/// štruktúru. Dôvod, prečo tu `parent_id` je: DTO ho má a handler ho vkladá,
/// ale tvarová brána ho sama nekontroluje — keby zoznam pochádzal z brány,
/// klient by dostal `unknown_field` na kľúči, ktorý mu REST sám dovolil
/// poslať.
///
/// **`expected_version` tu nie je, a vedome.** `account_create` nemá ktorú
/// verziu porovnávať — `ensure_version` sa pri nej nevolá. Nechať kľúč
/// povolený by znamenalo, že WS klient si myslel, že má optimistic locking, a
/// uzol by ho ticho ignoroval. To je presne tá tichá lživosť (D-64), ktorú
/// rozhodnutie #1730 opravilo pri `txn_update`; `TXN_CREATE_KEYS` je na tom
/// rovnako — ani tam kľúč nie je.
const ACCOUNT_CREATE_KEYS: &[&str] = &[
    "account_id",
    "name",
    "type",
    "currency",
    "currency_scale",
    "initial_balance",
    "parent_id",
    "credit_limit",
    "position",
    // MYHSN-78: aditívne metadata účtu
    "favorite",
    "icon",
    "account_number",
    "initial_date",
    // **WI 300 (G5e, #3809):** identita importnej dávky — aditívne pole len
    // pre write-knižnicu `mmex_import` (dôvod a Replay-poznámka pri
    // `TXN_CREATE_KEYS`).
    "batch_id",
];

/// **WI 162 vec 1:** povolené kľúče `data` pre `account_update`.
///
/// Zrkadlí DTO `AccountUpdate` **plus** kľúče, ktoré pripúšťa len WS cesta a
/// kontroluje ich tvarová brána: `status` a `type` (DTO ich nemá, brána áno).
/// D-37 chce jednu validáciu pre obe cesty, preto je množina **zjednotenie**,
/// nie prienik.
///
/// `expected_version` tu **je**, lebo ho brána naozaj vynucuje
/// (`ensure_version` v gate `account_update`) a od #1730 sa číta z obálky aj
/// zo `data`. Povoliť kľúč a nekontrolovať ho = klamstvo; kontrolovať ho a
/// nepovoliť = 422 na legálnom dopyte.
const ACCOUNT_UPDATE_KEYS: &[&str] = &[
    "account_id",
    "name",
    "status",
    "credit_limit",
    "lock_from",
    "closed_on",
    "parent_id",
    "position",
    "initial_date",
    "favorite",
    "icon",
    "account_number",
    // D-37: `type` je povolený len ako potvrdenie, zmenu odmietne `gate`
    "type",
    "expected_version",
];

/// **WI 162 vec 1:** povolené kľúče `data` pre `account_trash`.
///
/// `trashed_on` vkladá REST handler sám — účet nemá vlastný dátum, z ktorého
/// by uzol odvodil deň koša, na rozdiel od transakcie. `expected_version`
/// vynucuje gate (`ensure_version` v gate `account_trash`).
const ACCOUNT_TRASH_KEYS: &[&str] = &[
    "account_id",
    "trashed_on",
    "expected_version",
    // **WI 300 (G5e, #3809):** identita importnej dávky (dôvod pri
    // `TXN_CREATE_KEYS`).
    "batch_id",
];

/// **WI 162 vec 1:** povolené kľúče `data` pre `txn_delete`.
///
/// Ten istý tvar obsluhuje **kôš aj obnovu**: `trashed_on` chýba = kôš,
/// `trashed_on` je `null` = obnova (`apply_txn_delete` rozlišuje „pole chýba"
/// od „pole s null"). `expected_version` vynucuje gate (`ensure_version` v
/// gate `txn_update`/`txn_delete`).
const TXN_DELETE_KEYS: &[&str] = &[
    "tx_id",
    "trashed_on",
    "expected_version",
    // **WI 300 (G5e, #3809):** identita importnej dávky (dôvod pri
    // `TXN_CREATE_KEYS`).
    "batch_id",
];

/// Zoznam kľúčov pre [`reject_unknown_keys`] + referencie na prílohy.
///
/// **Prečo tu nie sú vypísané:** kľúče prichádzajú z
/// [`ATTACHMENT_REF_KEYS`](crate::modules::finance_backup::ATTACHMENT_REF_KEYS)
/// (D-82, inventár príloh archívu). Archív tieto kľúče pripúšťa v `data`
/// `fin.op` a obnova prehráva záznamy cez tú istú `validate_shape` — keby
/// tvarová brána niektorý z nich odmietla, uzol by odmietol obnoviť archív,
/// ktorý sám vytvoril (živo to ukázali testy `finance_backup_f18p`:
/// `invalid_archive: unknown_field: kľúč „attachment_ids“ …`). Dva zoznamy by
/// rozišli; drží to jeden zdroj a test
/// `tvar_txn_pripusta_kluce_priloh_z_archivu`.
///
/// **Odchylka od zoznamu v karte WI 149:** zadanie vymenovalo len peňažné
/// kľúče. Bez týchto troch bol gate prísnejší, než dovoľuje D-82, a tri
/// existujúce testy obnovy archívu zomreli. Nahlásené riaditeľovi.
fn txn_allowed(base: &[&'static str]) -> Vec<&'static str> {
    let mut keys = base.to_vec();
    keys.extend_from_slice(crate::modules::finance_backup::ATTACHMENT_REF_KEYS);
    keys
}

/// **F18i rez 1 (WI 60):** `tx_ids` hromadnej operácie — zoznam UUID.
///
/// Prázdny zoznam je chyba dopytu: operácia, ktorá tvrdí, že odsúhlasuje,
/// a nezmění nič, je klamanie v logu. Nad stropom [`RECONCILE_MAX_TX_IDS`]
/// je **hlasný kód** `too_many_tx_ids`, nie tiché orezanie — klient musí
/// vedieť, že si má výber rozdeliť. Duplicitné `tx_id` odmietame menovaným
/// kódom: bez toho by ten istý riadok dostal `version = version + 1`
/// **dvakrát** z jednej operácie a optimistická konkurencia by ukázala
/// verziu, ktorú log nedokáže vysvetliť (predchodca: `split_id_duplicate`).
///
/// Volá to `validate_shape` **aj** `gate` — nie duplikácia pravidla, ale
/// jedno miesto, kde sa zoznam číta; brána nesmie veriť, že validácia
/// prebehla (volá sa aj z ciest, kde neprebehla, rovnako ako pri `amount`).
fn reconcile_ids(data: &Value) -> Result<Vec<String>, ModuleOpError> {
    let Some(Value::Array(arr)) = data.get("tx_ids") else {
        return Err(ModuleOpError::new(
            "fin.op: data.tx_ids musi byt zoznam UUID retazcov",
        ));
    };
    if arr.is_empty() {
        return Err(ModuleOpError::new(
            "empty_tx_ids: zoznam transakcií je prázdny (operácia by neschválila nič)",
        ));
    }
    if arr.len() > RECONCILE_MAX_TX_IDS {
        return Err(ModuleOpError::new(format!(
            "too_many_tx_ids: zoznam má {} transakcií, tvrdý strop je {RECONCILE_MAX_TX_IDS}",
            arr.len()
        )));
    }
    let mut ids = Vec::with_capacity(arr.len());
    for v in arr {
        let Some(s) = v.as_str() else {
            return Err(ModuleOpError::new(
                "fin.op: data.tx_ids musi byt zoznam UUID retazcov",
            ));
        };
        if !is_uuid(s) {
            return Err(ModuleOpError::new(format!(
                "fin.op: data.tx_ids musi byt UUID (lowercase), nie '{s}'"
            )));
        }
        if ids.iter().any(|seen: &String| seen == s) {
            return Err(ModuleOpError::new(format!(
                "tx_id_duplicate: transakcia {s} je v zozname dvakrát"
            )));
        }
        ids.push(s.to_string());
    }
    Ok(ids)
}

/// Validácia **tvaru** novej operácie — volá `parse_op`, teda platí rovnako
/// pre WS aj REST (D-37). Pravidlá, ktoré potrebujú stav (existencia účtu,
/// zámok, rola), sú až v [`gate`].
///
/// `mode` (WI 170, rozhodnutie riaditeľa #1788) nesie rozdiel medzi živým
/// dopytom a záznamom, ktorý už je v logu či archíve. Mení sa **jediná**
/// vec: stráž neznámych kľúčov. Pravidlá tvaru — povinné polia, UUID, známy
/// typ, kanonická `amount` — platia v oboch režimoch rovnako, bez nich by
/// replay prijímal bajty, ktoré nikdy neboli operáciou.
pub fn validate_shape(op_type: &str, data: &Value, mode: ParseMode) -> Result<(), ModuleOpError> {
    match op_type {
        "account_create" => {
            req_uuid(data, "account_id")?;
            check_name(req_str(data, "name")?)?;
            let t = req_str(data, "type")?;
            if HISTORICAL_TYPES.contains(&t) {
                return Err(ModuleOpError::new(
                    "historical_type: typ shares patrí len importu (doc 1018 §2.3)",
                ));
            }
            if !ACCOUNT_TYPES.contains(&t) {
                return Err(ModuleOpError::new(format!(
                    "invalid_type: type je len {}",
                    ACCOUNT_TYPES.join(" | ")
                )));
            }
            let cur = req_str(data, "currency")?;
            if !is_currency(cur) {
                return Err(ModuleOpError::new(format!(
                    "invalid_currency: currency musi byt ISO 4217 kod, nie '{cur}'"
                )));
            }
            // `as u8` bez kontroly by ticho orezalo napr. 300 na 44 a
            // `resolve_currency_scale` by videl nesmysel. Kontrola predtým.
            let declared = match data.get("currency_scale").and_then(Value::as_i64) {
                Some(v) => {
                    if !(0..=8).contains(&v) {
                        return Err(ModuleOpError::new(
                            "currency_scale: deklarovana skala musi byt 0..=8",
                        ));
                    }
                    Some(v as u8)
                }
                None => None,
            };
            // **WI 275 (D-159, D-75):** tvarové pravidlo platí v oboch
            // režimoch (#1788), ale **prísnosť mierky** je živá záležitosť:
            // Live = nová operácia, neznáma mena bez `currency_scale`
            // padá na `currency_scale_unknown` (D-64), nie tichá 2.
            // Replay = záznam už ležiaci v logu — historická akceptácia,
            // inak by rebuild logov pred WI 275 spadol alebo zmenil
            // checksum (poučenie z WI 149).
            match mode {
                ParseMode::Live => resolve_currency_scale(cur, declared),
                ParseMode::Replay => resolve_currency_scale_accepted(cur, declared),
            }
            .map_err(ModuleOpError::new)?;
            check_amount_field(data, "initial_balance")?;
            opt_uuid(data, "parent_id")?;
            check_amount_field(data, "credit_limit")?;
            if let Some(p) = check_int_field(data, "position")? {
                if p < 0 {
                    return Err(ModuleOpError::new("position musi byt nezaporne cislo"));
                }
            }
            // MYHSN-78: aditívne metadata účtu. Dátum počiatočného zostatku
            // sa overuje tým istým kontrolórom ako `lock_from` — `initial_date`
            // sa raz dostane do porovnávania dátumov a krivý reťazec by sa
            // porovnával lexikograficky, ticho a bez chyby.
            opt_date_or_clear(data, "initial_date")?;
            check_favorite(data)?;
            check_meta_text(data, "icon", META_TEXT_MAX)?;
            check_meta_text(data, "account_number", META_TEXT_MAX)?;
            // **WI 162 vec 1:** pred týmto riadkom uzol neznámy kľúč v `data`
            // ticho prehliadol. Klientsky preklep (`currencyy`, `parenet_id`)
            // znamenal účet bez meny resp. bez otca — 201 OK a stratený úmysel.
            // Stráž beží len na živej ceste (`ParseMode::Live`), log a archív
            // sa hrajú po starom (rozhodnutie #1788).
            reject_unknown_keys(data, ACCOUNT_CREATE_KEYS, mode)?;
        }
        "account_update" => {
            req_uuid(data, "account_id")?;
            if let Some(n) = opt_str(data, "name")? {
                check_name(n)?;
            }
            if let Some(s) = opt_str(data, "status")? {
                if !ACCOUNT_STATUSES.contains(&s) {
                    return Err(ModuleOpError::new(format!(
                        "invalid_status: status je len {}",
                        ACCOUNT_STATUSES.join(" | ")
                    )));
                }
            }
            check_amount_field(data, "credit_limit")?;
            opt_date(data, "lock_from")?;
            opt_date(data, "closed_on")?;
            check_int_field(data, "position")?;
            // MYHSN-78: aditívne metadata. `initial_date` sa mení aj v
            // update — na rozdiel od `initial_balance` je to len údaj, suma
            // zostáva zakotvená pri vytvorení (meniť ju po zatvorení obdobia
            // by znamenalo prepočet minulosti, to uzol nedelá).
            opt_date_or_clear(data, "initial_date")?;
            check_favorite(data)?;
            check_meta_text(data, "icon", META_TEXT_MAX)?;
            check_meta_text(data, "account_number", META_TEXT_MAX)?;
            // `type` je povolený len ako **potvrdenie** — zmena sa odmietne v
            // `gate`, kde pozname uložený typ. Tu ho len parsovanie neprepúšťa.
            if let Some(t) = opt_str(data, "type")? {
                if !ACCOUNT_TYPES.contains(&t) && !HISTORICAL_TYPES.contains(&t) {
                    return Err(ModuleOpError::new(format!(
                        "invalid_type: type je len {}",
                        ACCOUNT_TYPES.join(" | ")
                    )));
                }
            }
            // **WI 162 vec 1:** `status` bol na WS ceste neznámy kľúč, ktorý
            // uzol ticho zahodil — klient, kto pomylil `status` s `closed_on`,
            // dostal 200 a účet zostal aktívny.
            reject_unknown_keys(data, ACCOUNT_UPDATE_KEYS, mode)?;
        }
        "account_trash" => {
            req_uuid(data, "account_id")?;
            opt_date(data, "trashed_on")?;
            // **WI 162 vec 1:** koš účtu bol najmenšia vetva a práve v nej
            // preklep v `account_id` (napr. `acct_id`) znamenal tichú
            // operáciu bez účtu — nie chybu, ktorú by klient opravil.
            reject_unknown_keys(data, ACCOUNT_TRASH_KEYS, mode)?;
        }
        "txn_create" => {
            req_uuid(data, "tx_id")?;
            req_uuid(data, "account_id")?;
            req_date(data, "date")?;
            check_amount_field(data, "amount")?;
            opt_uuid(data, "category_id")?;
            opt_uuid(data, "payee_id")?;
            // **WI 265 (F20.3):** väzba na projekt — tvarovo UUID/null
            // (aditívne pole); existenciu a kôš stráži brána.
            opt_uuid(data, "project_id")?;
            if let Some(n) = opt_str(data, "note")? {
                if n.chars().count() > 500 {
                    return Err(ModuleOpError::new("note_too_long: poznamka ma max 500 znakov"));
                }
                if n.chars().any(|c| c.is_control() && c != '\n') {
                    return Err(ModuleOpError::new(
                        "note_control_chars: poznamka nesmie obsahovat riadiace znaky okrem newline",
                    ));
                }
            }
            if let Some(s) = opt_str(data, "status")? {
                if !TXN_STATUSES.contains(&s) {
                    return Err(ModuleOpError::new(format!(
                        "invalid_status: status je len {}",
                        TXN_STATUSES.join(" | ")
                    )));
                }
            }
            // F18i rez 1 (WI 60): follow-up údaj (doc 1018 §2.4). Krátke
            // textové metadata — tá istá abeceda pravidiel ako pri `icon`:
            // riadiace znaky a dĺžka nad 64 znakov hlasne, prázdny reťazec
            // je žiadosť o vymazanie (aplikácia zapíše NULL).
            check_meta_text(data, "followup", META_TEXT_MAX)?;
            // F18d rez 1: tvar poľa splits (UUID riadkov, desatinný text
            // sumy, dĺžka poznámky) — pravidlá závislé od stavu (súčet,
            // existencia) až v `gate`.
            super::splits::validate_splits_shape(data)?;
            // WI 263 (F19e-3): tvar väzby nôh (UUID `link_id`/`other_tx_id`)
            // — existencia a viazanie až v bráne, tá istá abeceda ako splits.
            super::transfer_link::validate_shape(data)?;
            // **WI 149 (D-64: tiché prehltnutie je lživosť):** pred touto
            // strážou `txn_create` neznámy kľúč **ticho ignoroval**. Zmerané
            // pred zmenou: `POST …/transactions` s `{"amount":"10.00",
            // "amounte":"99.00"}` vrátil **201** a transakcia bola uložená
            // so sumou 10.00 — preklep v kľúči zmizol bez jedinej chyby.
            // D-37 žiada jednu tvarovú validáciu pre WS aj REST, preto je
            // tu a nie len v DTO (DTO kryje HTTP telo, táto brána kryje
            // `data` priamo a beží pred `alloc_seq`).
            //
            // **Zoznam je o tri kľúče širší než DTO `NewTxn`** — referencie
            // na prílohy (D-82, pozri [`txn_allowed`]). Zmerané: REST telo s
            // `attachment_ids` odmietne DTO (422 `unknown_field`), WS `data`
            // a replay archívu ich prepnú. Dnes ich z RESTu nepíše nik;
            // asymetria je daná tým, že archív a WS majú širší tvar než
            // HTTP DTO, a drží ju test `tvar_txn_pripusta_kluce_priloh_z_archivu`.
            reject_unknown_keys(data, &txn_allowed(TXN_CREATE_KEYS), mode)?;
        }
        "txn_update" => {
            req_uuid(data, "tx_id")?;
            if data.get("account_id").is_some() {
                return Err(ModuleOpError::new(
                    "account_immutable: transakcia sa neda presunut medzi uctami (iný rez)",
                ));
            }
            opt_date(data, "date")?;
            check_amount_field(data, "amount")?;
            opt_uuid(data, "category_id")?;
            opt_uuid(data, "payee_id")?;
            // **WI 265 (F20.3):** update vie nastaviť aj vymazať (`null`).
            opt_uuid(data, "project_id")?;
            if let Some(n) = opt_str(data, "note")? {
                if n.chars().count() > 500 {
                    return Err(ModuleOpError::new("note_too_long: poznamka ma max 500 znakov"));
                }
            }
            if let Some(s) = opt_str(data, "status")? {
                if !TXN_STATUSES.contains(&s) {
                    return Err(ModuleOpError::new(format!(
                        "invalid_status: status je len {}",
                        TXN_STATUSES.join(" | ")
                    )));
                }
            }
            // F18i rez 1 (WI 60): follow-up sa mení aj v zmene — rovnaké
            // pravidlá tvaru ako pri create (64 znakov, riadiace znaky
            // hlasne). **Absencia pole nie je vymazanie** (D-64): stĺpec sa
            // mení len keď pole prišlo; prázdny reťazec je výslovná
            // žiadosť o vymazanie a aplikácia pri ňom píše NULL.
            check_meta_text(data, "followup", META_TEXT_MAX)?;
            // F18d rez 1: aj pri zmene platí kontrola tvaru splitu.
            super::splits::validate_splits_shape(data)?;
            // **WI 149 (D-64):** platí to aj pre zmenu — preklep v kľúči
            // pri `txn_update` dnes znamená „pole sa netýka“ a klient si
            // odnesie 200 s presvedčením, že niečo zmenil.
            //
            // **Poradie nie je kozmetika:** táto stráž je **za** kontrolou
            // `account_id` vyššie, aby `account_id` v update stále dostal
            // `account_immutable` (menované odmietnutie hovorí presne to,
            // čo klient potrebuje vedieť: transakciu nemožno presunúť medzi
            // účtami) a nie všeobecné `unknown_field`. Drží to test
            // `wi149_txn_update_account_id_stale_account_immutable`.
            //
            // Zoznam kľúčov je [`TXN_UPDATE_KEYS`] (+ referencie na prílohy,
            // D-82 — dôvod v [`txn_allowed`]).
            reject_unknown_keys(data, &txn_allowed(TXN_UPDATE_KEYS), mode)?;
        }
        "txn_delete" => {
            req_uuid(data, "tx_id")?;
            opt_date(data, "trashed_on")?;
            // **WI 162 vec 1:** kôš aj obnova idú tou istou vetvou, a bez
            // stráže v nej neznámy kľúč znamenal to isté čo inde: 200 OK a
            // nič. Kľúč `trashed_on` s `null` je obnova — ten je povolený,
            // lebo ho vkladá REST handler `restore_txn`.
            reject_unknown_keys(data, TXN_DELETE_KEYS, mode)?;
        }
        // **WI 90 (cross-book prevod):** tvar zrkadlí `txn_create` (D-37:
        // jedna validácia pre WS aj REST). Dve nohy majú vlastné `tx_id` —
        // každá kniha si svoju nohu eviduje sama, kľúč `fin_transaction` je
        // `(book_id, tx_id)` a dve rôzne UUID sa pri rebuildoch nezrazia.
        // Top-level `book_id` operácie je **zdrojová** kniha, cieľová žije v
        // `data.to_book_id`.
        //
        // **Neznáme kľúče odmietame** (`reject_unknown_keys`): audit ukázal,
        // že `txn_create` neznámy kľúč ticho ignoruje (preklep v `category_id`
        // = ticho stratený úmysel klienta). Nová operácia tú chybu neopakuje.
        "txn_transfer" => {
            req_uuid(data, "tx_id_from")?;
            req_uuid(data, "tx_id_to")?;
            req_uuid(data, "account_id")?;
            req_uuid(data, "to_book_id")?;
            req_uuid(data, "to_account_id")?;
            req_date(data, "date")?;
            check_amount_field(data, "amount")?;
            if let Some(n) = opt_str(data, "note")? {
                if n.chars().count() > 500 {
                    return Err(ModuleOpError::new("note_too_long: poznamka ma max 500 znakov"));
                }
                if n.chars().any(|c| c.is_control() && c != '\n') {
                    return Err(ModuleOpError::new(
                        "note_control_chars: poznamka nesmie obsahovat riadiace znaky okrem newline",
                    ));
                }
            }
            if let Some(s) = opt_str(data, "status")? {
                if !TXN_STATUSES.contains(&s) {
                    return Err(ModuleOpError::new(format!(
                        "invalid_status: status je len {}",
                        TXN_STATUSES.join(" | ")
                    )));
                }
            }
            // **WI 90 F18 FX (rez 1):** kurz prevodu je **súčasť operácie**.
            // Tvar rozhoduje tu, teda rovnako pre WS aj REST (D-37); smer
            // páru a zhodu s menami účtov rozhoduje až `gate`, lebo potrebuje
            // stav knihy. `fx_pair` strážime na tvare len gramaticky
            // (`AAA/BBB`), lebo porovnanie s menami účtov je stavová vec.
            //
            // **Live vs Replay:** `validate_shape` beží aj pri replayi a
            // obnove, preto tu pridávame pravidlá LEN pre kľúče, ktoré
            // historické operácie nikdy nesmeli niesť (bez `fx_*` sa správa
            // všetko presne ako predtým).
            match data.get("fx_rate") {
                None | Some(Value::Null) => {}
                Some(Value::String(r)) => {
                    if !is_canonical_rate(r) {
                        return Err(ModuleOpError::new(format!(
                            "fx_rate_invalid: fx_rate '{r}' nie je desatiny text bez exponentu"
                        )));
                    }
                }
                Some(_) => {
                    return Err(ModuleOpError::new(
                        "fx_rate_invalid: fx_rate musi byt retazec s kurzom",
                    ))
                }
            }
            if let Some(p) = opt_str(data, "fx_pair")? {
                if !is_fx_pair(p) {
                    return Err(ModuleOpError::new(format!(
                        "fx_pair_mismatch: fx_pair musi mat tvar 'XXX/YYY' (3 velke pismena), nie {p:?}"
                    )));
                }
            }
            // **WI 175 (rozhodnutie 1966 na karte):** každá `txn_transfer`
            // ponesie mierky oboch nôh, aby bola operácia **samostatne
            // obnoviteľná** — zrkadlená noha v kanáli cieľovej knihy nemá v
            // danej databáze zdrojový účet, a bez mierky v operácii sa jej
            // suma nedá vypočítať (D-35: v apply sa knižnica nečíta).
            //
            // Kľúče sú **aditívne** (#1788): historické operácie ich nenesú a
            // `reject_unknown_keys` ich v Replay režime ignoruje, takže staré
            // logy sa správajú presne ako predtým. Toto pravidlo rozsahu
            // beží v oboch režimoch — rovnaké rozhodnutie ako pri `fx_rate`:
            // kľúč, ktorý historické operácie nikdy nesmeli niesť, sa v
            // skutočných logoch nevyskytuje, a rukou písaný archív s mierkou
            // mimo rozsahu je poškodený vstup, nie história.
            //
            // Rozsah `0..=8` je tá istá konvencia ako `currency_scale`
            // (účetová mierka): `as u8` bez kontroly by ticho orezalo 300 na
            // 44. Kľúče píše uzol z účtov, nie klient — živá brána sa
            // nesprísňuje, mení sa len to, čo operácia nesie.
            for key in ["scale_from", "scale_to"] {
                match data.get(key) {
                    None | Some(Value::Null) => {}
                    Some(v @ Value::Number(_)) => match v.as_i64() {
                        Some(n) if (0..=8).contains(&n) => {}
                        _ => {
                            return Err(ModuleOpError::new(format!(
                                "invalid_scale: {key} musi byt cele cislo 0..=8, nie {v}"
                            )))
                        }
                    },
                    Some(v) => {
                        return Err(ModuleOpError::new(format!(
                            "invalid_scale: {key} musi byt cele cislo 0..=8, nie {v}"
                        )))
                    }
                }
            }
            reject_unknown_keys(
                data,
                &[
                    "tx_id_from",
                    "tx_id_to",
                    "account_id",
                    "to_book_id",
                    "to_account_id",
                    "date",
                    "amount",
                    "note",
                    "status",
                    "fx_rate",
                    "fx_pair",
                    "scale_from",
                    "scale_to",
                ],
                mode,
            )?;
        }
        // **F18i rez 1 (WI 60): hromadné odsúhlasenie** (doc 1018 §2.9
        // „Odsúhlasiť“ / „Odsúhlasiť neskôr“). Tvar je **celý tu** —
        // `parse_op` ho volá pre WS aj REST (D-37):
        //  * `tx_ids` — neprázdny zoznam UUID s tvrdým stropom 500
        //    (`too_many_tx_ids`), duplicity menovaným kódom,
        //  * `status` — len tri stavy, ktoré odsúhlasenie pripúšťa;
        //    `void` tu **nie je** (zrušenie je iný úmysel, patrí na
        //    `txn_update`),
        //  * neznámy kľúč = `unknown_field` (WI 149: preklep sa nesmie
        //    ticho prehltnúť).
        // Existencia, kôš a **zámok D-43** až v `gate` — tam pozname knihu.
        // Strop je v tvare, nie len v bráne, a je to bezpečné: pravidlo
        // #1788 zakazuje **stavové** kontroly v `parse_op`, ale tento typ
        // operácie v historických logoch vôbec nie je (práve vzniká),
        // takže žiadna minulosť sa o strop nezakopne. Aditívnosť slovníka
        // overuje test `f18i_stary_log_bez_reconcile_sa_rebuilduje_1788`.
        "txn_reconcile" => {
            reconcile_ids(data)?;
            match opt_str(data, "status")? {
                None => {
                    return Err(ModuleOpError::new(
                        "fin.op: data.status musi byt retazec (odsuhlasenie bez stavu nema vyznam)",
                    ));
                }
                Some(s) if RECONCILE_STATUSES.contains(&s) => {}
                Some(s) => {
                    return Err(ModuleOpError::new(format!(
                        "invalid_status: txn_reconcile status je len {}, nie '{s}'",
                        RECONCILE_STATUSES.join(" | ")
                    )));
                }
            }
            // **WI 177:** `!80` (WI 60) pridala túto vetvu, `!81` (WI 170)
            // pridala bráne parameter `mode` — sčítanie oboch MR bolo
            // sémantickým konfliktom, ktorý trial merge nevidel. Režim sa
            // **dedí od volajúceho** (rozhodnutie riaditeľa #1788): živá
            // WS/REST cesta ⇒ `ParseMode::Live` (neznámy kľúč ⇒
            // `unknown_field`), replay logu aj obnova archívu ⇒
            // `ParseMode::Replay` (prijme to, čo v logu oprávnene je).
            reject_unknown_keys(data, &["tx_ids", "status"], mode)?;
        }
        _ => return Err(ModuleOpError::new(format!("ucety: neznamy typ '{op_type}'"))),
    }
    Ok(())
}

// --- prevod sumy na najmenšie jednotky (D-35, bez zaokrúhľovania) ---------

/// Presný prevod kanonického desatinného textu na **i64 najmenších jednotiek**.
///
/// **Nikdy nezaokrúhľuje:** ak má číslo viac desatinných miest, než je škála
/// meny, je to chyba vstupu (D-35: zaokrúhľovanie je jediná funkcia
/// `round_half_away_from_zero` v doméne a patrí do prepočtu meny, nie do
/// zápisu sumy v tej istej mene).
///
/// **WI 332:** `currency` slúži len na klientské znenie overflow vety —
/// suma, ktorá prerástla i64, sa klientovi ukáže čitateľne (desatinná
/// čiarka + miena). `None` znamená, že lokalita menu účet nedočitla
/// (apply = replay vesta, defenzívna veta): veta vtedy menu nevymýšľa.
pub fn amount_to_minor(
    text: &str,
    scale: u8,
    currency: Option<&str>,
) -> Result<i64, ModuleOpError> {
    let (neg, body) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    if body.is_empty() {
        return Err(ModuleOpError::new(format!(
            "fin.op: amount '{text}' je prazdne cislo"
        )));
    }
    let (int_part, frac_part) = match body.split_once('.') {
        Some((a, b)) => (a, b),
        None => (body, ""),
    };
    if int_part.is_empty() || !int_part.bytes().all(|c| c.is_ascii_digit()) {
        return Err(ModuleOpError::new(format!(
            "fin.op: amount '{text}' ma neplatnu celocast"
        )));
    }
    if !frac_part.bytes().all(|c| c.is_ascii_digit()) {
        return Err(ModuleOpError::new(format!(
            "fin.op: amount '{text}' ma neplatnu desatinnu cast"
        )));
    }
    if frac_part.len() > scale as usize {
        return Err(ModuleOpError::new(format!(
            "currency_scale: amount '{text}' ma {} desatinných miest, skala meny je {scale}",
            frac_part.len()
        )));
    }
    // Doplnenie núl patrí **napravo**, za desatinnú časť: `1.500` pri mierke
    // 5 je `150000`, nie `100500`. Pôvodný cyklus pridával nuly *pred*
    // desatinnú časť. Na živej ceste sa táto vetva s kratšou desatinnou
    // časťou nedostane — `check_amount_canonical` (D-75) vyžaduje od klienta
    // presne `scale` miest a kratšiu odmietne 400 `amount_format`. Dostane
    // sa k nej **aplikácia**: cieľová noha cross-book prevodu bez kurzu medzi
    // účtami s rôznymi mierkami tej istej meny (F18) má v `data` sumu v
    // mierke zdroja a prekladá ju na mierku cieľa. Brána pritom dopĺňa
    // správne (`check_amount_scale` používa `{:0<width$}`, teda napravo),
    // takže apply a brána sa líšili v **čísle** — priamočiaré porušenie D-35
    // (projekcia je presne aplikovaný log a aplikácia musí súhlasiť s tým,
    // čo brána povolila). Merá to
    // `wi175_obnova_cielovej_knihy_b_bez_kurzu_a_fantomova_noha` a unit test
    // `amount_to_minor_doplna_nuly_napravo`.
    let mut digits = int_part.to_string();
    digits.push_str(frac_part);
    for _ in frac_part.len()..scale as usize {
        digits.push('0');
    }
    let trimmed = digits.trim_start_matches('0');
    // **WI 433 — prečo sa `unwrap_or(0)` nesmie vrátiť späť.** Pôvodný
    // `unwrap_or(0i128)` mienil obsluhovať **jeden** prípad a omylom obslúžil
    // aj **opačný**:
    // (a) `trimmed` je prázdny reťazec — všetky cifry boli nuly (`"0.00"`,
    //     `"-0.00"`, `"0.00000000"`). To je **legitímna nula**: reťazec po
    //     orezaní núl je práve definícia nuly a fixtúry `valid[]` ju obsahujú.
    // (b) `parse::<i128>()` **zlyhá** na reťazci, ktorý do `i128` nevojde —
    //     `i128::MAX` má 39 cifer, takže 40+ ciferná suma sa neparsuje.
    //     `unwrap_or` na ňu siahol rovnako a vrátil `Ok(0)`: uzol uložil
    //     **nulu** tam, kam klient poslal 1e40.
    // Prázdny reťazec po orezaní núl je nula; **zlyhanie parsera nie**. (b) je
    // pretečenie rozsahu a musí byť oznámené **tou istou vetou** ako
    // `i64::try_from` vetva dole — obe hovoria tú istú vec: suma sa nezmestí
    // do rozsahu, ktorý uzol uloží.
    //
    // **Veta zámerne NIE JE označená menovitým kódom.** `REJECT_CODES`
    // položku pre pretečenie rozsahu **nemá** a karta WI 433 nesmie meniť
    // abecedu kódov: to, či sa pretečenie stane kódovanou 400, je **otvorená
    // otázka u riaditeľa** (OTÁZKA 716, odkazovaná v
    // `finance_f18d_rest.rs:778-789`). Pinované mapovanie je 400
    // `currency_scale` pre hlavnú sumu (brána `check_amount_scale` rozhoduje
    // skôr) a 422 `rejected` pre riadok splitu; fixtúra
    // `contracts/finance/error_rejected_split_overflow.json` je byte-exact
    // **bez hlavičky**. Akákoľvek hlavička tu preto zlomí oba kontrakty.
    let v: i128 = if trimmed.is_empty() {
        0i128
    } else {
        trimmed
            .parse()
            .map_err(|_| amount_range_error(text, currency))?
    };
    let v = if neg { -v } else { v };
    i64::try_from(v).map_err(|_| amount_range_error(text, currency))
}

/// **WI 433:** jediná veta pre **obe** pretečenie vetvy `amount_to_minor` —
/// reťazec sa nezmestí do `i128`, ani výsledok do `i64` minor units. Obe
/// vetvy hovoria tú istú vec, a preto hovoria **tým istým textom**; klient
/// rozlišuje kódem, nie vetou (D-127), a kód tu žiadny nie je — pozri
/// komentár pri volaní vyššie (OTÁZKA 716).
///
/// **WI 332:** miesto po odstránenom internom údaji `(minor units)` zaplnia
/// skutočná hodnota. Prerastená suma nie je i64, preto ju `format_amount_i64`
/// nevie zformátovať — renderujeme kanonický text vstupu (desatinná čiarka)
/// a menu účtu, ak ju volajúci pozná (`currency: None` = replay vesta v
/// apply, menu sa nedočítava; falošnú menu nevymýšľame). Znenie vety je
/// **zhodné so znením na maine**, WI 433 do neho nepridalo nič.
fn amount_range_error(text: &str, currency: Option<&str>) -> ModuleOpError {
    ModuleOpError::new(format!(
        "suma '{rendered}' je príliš veľká — presahuje rozsah, ktorý uzol zvládne uložiť",
        rendered = format_amount_text(text, currency)
    ))
}

/// `AAA/BBB` — pár, ktorý dáva kurzu **smer** (WI 90 F18 FX). Gramatika, nie
/// semantika: či pár sedí k menám oboch účtov, rozhoduje až `gate`.
fn is_fx_pair(s: &str) -> bool {
    s.split_once('/')
        .is_some_and(|(a, b)| is_currency(a) && is_currency(b))
}

/// Tvar **kurzu**: desatinný text, voliteľné znamienko, žiadny exponent,
/// žiadna medzera, aspoň jedna číslica.
///
/// Vedome to **nie je** `is_canonical_decimal` (D-74/D-75), ktoré platí pre
/// *sumy* a obmedzuje počet desatinných miest na mierku meny. Mierka patrí
/// menu, nie kurzu: kurz `0.000000025` je legitímny (JPY → mena s mierkou 8)
/// a suma `5` v JPY je legitímna — keby kurz dedil pravidlo sumy, prvý
/// korektný prevod by skončil 400. Prísnejšie pravidlá (rozsah, kladnosť,
/// jediné zaokrúhlenie) má doména `finance::rate_from_text` / `convert`.
fn is_canonical_rate(s: &str) -> bool {
    let t = s.strip_prefix('-').unwrap_or(s);
    let (int, frac) = match t.split_once('.') {
        Some((a, b)) => (a, b),
        None => (t, ""),
    };
    (!int.is_empty() || !frac.is_empty())
        && int.bytes().all(|b| b.is_ascii_digit())
        && frac.bytes().all(|b| b.is_ascii_digit())
}

/// `Currency` pre doménový prepočet. Mierku **nikdy** neurčuje táto funkcia:
/// berie `currency_scale` účtu (D-35). ISO kód s ISO škálou → ISO mena,
/// inak vlastná mena (škála max 8, D-35).
///
/// `pub(super)` (WI 407): loader `assets::asset_book` stavia tú istú menu
/// z riadku `fin_asset` — napísať pravidlo druhý raz by bola druhá pravda
/// (D-37).
///
/// **WI 408:** `pub(super)` — čítacia cesta plánov potrebuje tú istú dvojicu
/// `(kód, mierka účtu)`, aby suma prešla **tým istým** doménovým parserom
/// ako write-cesta (D-37: druhá definícia meny na HTTP vrstve je zakázaná).
pub(super) fn domain_currency(code: &str, scale: u8) -> Result<finance_dom::Currency, ModuleOpError> {
    if let Some(c) = finance_dom::Currency::iso(code) {
        if c.scale == scale {
            return Ok(c);
        }
    }
    finance_dom::Currency::custom(code, scale)
        .map_err(|e| ModuleOpError::new(format!("currency_scale: mena {code} so škálou {scale}: {e}")))
}

/// **WI 90 F18 FX (rez 1):** cieľová noha v najmenších jednotkách cieľovej
/// meny — prepočet **explicitným kurzom z operácie**.
///
/// Prečo to existuje ako jedna funkcia a prečo ju volá brána **aj** aplikácia:
/// brána a aplikácia sa nemôžu rozísť v tom, koľko sa naozaj zapíše (D-35).
/// Pravidlá D-35 tu drží doména, nie uzol:
/// - sčítanie/násobenie v `Decimal`, nikdy nie `f64`;
/// - **jediné** zaokrúhlenie je `round_half_away_from_zero` (poloha → od nuly),
///   volané doménou v `convert`; uzol tu nepridáva druhé;
/// - mierka oboch strán je `currency_scale` účtu, nikdy tichá predvoľba `2`;
/// - kurz nesmie byť nula ani záporný — to je chyba dopytu, nie výsledok;
/// - overflow i64 sa vracia ako chyba, nikdy nie tiché pretáčanie.
///
/// Vrátená hodnota sa v bráne len overí (rozsah), zapisuje až `apply`;
/// rovnaký výpočet na tom istom vstupe je dôvod, prečo rebuild aj obnova
/// dostanú tou istou operáciou tou istú nohu.
fn fx_minor_units(
    amount: &str,
    scale_from: u8,
    cur_from: &str,
    rate: &str,
    cur_to: &str,
    scale_to: u8,
) -> Result<i64, ModuleOpError> {
    // Prísny kanonický parser kurzu z domény: žiadny exponent, žiadna medzera,
    // žiadny `NaN`/`inf`. `is_canonical_decimal` (tvar sumy) by prepustil
    // napr. záporné znamienko — tu chceme vlastnú abecedu `fx_rate_invalid`.
    let rate = finance_dom::rate_from_text(rate)
        .map_err(|e| ModuleOpError::new(format!("fx_rate_invalid: kurz v operácii je zlý: {e}")))?;
    let from = domain_currency(cur_from, scale_from)?;
    let to = domain_currency(cur_to, scale_to)?;
    // **WI 332:** overflow veta z tohto volania cituje sumu s menou zdroja
    // (`cur_from`) — tu ju poznáme z operácie aj bez načítania účtu.
    let minor_from = amount_to_minor(amount, scale_from, Some(cur_from))?;
    match finance_dom::convert(&finance_dom::Money::new(minor_from, from), rate, &to) {
        Ok(dst) => Ok(dst.amount_minor),
        Err(finance_dom::FinanceError::NonPositiveRate(r)) => Err(ModuleOpError::new(format!(
            "fx_rate_invalid: kurz musi byt kladny, nie {r}"
        ))),
        Err(_) => Err(ModuleOpError::new(format!(
            // **WI 332:** suma čitateľne (desatinná čiarka + miena zdroja);
            // ide o text vstupu, nie i64 — `format_amount_text`, nikdy f64.
            "currency_scale: suma {rendered} po kurze {rate} ({cur_from} → {cur_to}) je mimo rozsah i64",
            rendered = format_amount_text(amount, Some(cur_from))
        ))),
    }
}

// --- stavová brána (pred alloc_seq) --------------------------------------

/// Účet tak, ako ho potrebuje brána: `(type, currency_scale, lock_from,
/// trashed_on)`. Meno je tu preto, lebo štvorica bez mena sa ľahko pomýli
/// (clippy má pravdu, že je to príliš zložitý typ).
pub(crate) type AccountRow = (String, u8, Option<String>, Option<String>);

/// Načítanie účtu: `(type, currency_scale, lock_from, trashed_on)`.
/// `pub(crate)` (WI 345): CSV commit potrebuje **mierku meny účtu** skôr,
/// než zostaví operácie — suma sa prevádza do i64 minor units v miere
/// účtu (D-75) a táto miera sa nesmie nikde druhýkrát čítať z inej
/// dotazovej vety. Pravidlo „aká mierka platí účtu“ tak ostáva na jednom
/// mieste (D-37); mení sa len viditeľnosť, nie správanie.
pub(crate) fn account_row(
    conn: &Connection,
    book_id: &str,
    account_id: &str,
) -> Result<Option<AccountRow>, ModuleOpError> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT type, currency_scale, lock_from, trashed_on FROM fin_account \
             WHERE book_id = ?1 AND account_id = ?2",
        )
        .map_err(|e| ModuleOpError::new(e.to_string()))?;
    let mut rows = stmt
        .query(params![book_id, account_id])
        .map_err(|e| ModuleOpError::new(e.to_string()))?;
    match rows.next().map_err(|e| ModuleOpError::new(e.to_string()))? {
        None => Ok(None),
        Some(r) => {
            let t: String = r.get(0).map_err(|e| ModuleOpError::new(e.to_string()))?;
            let s: i64 = r.get(1).map_err(|e| ModuleOpError::new(e.to_string()))?;
            let l: Option<String> = r.get(2).map_err(|e| ModuleOpError::new(e.to_string()))?;
            let tr: Option<String> = r.get(3).map_err(|e| ModuleOpError::new(e.to_string()))?;
            Ok(Some((t, s as u8, l, tr)))
        }
    }
}

/// **WI 90 (cross-book prevod):** mena účtu. `account_row` menu **nečíta** a
/// jeho volania sa nemenia — správanie existujúcich ciest (txn_create,
/// account_update, …) musí ostať identické. Prevod potrebuje porovnať menu
/// **oboch** účtov, preto samostatný čítač, nie rozšírenie štvorice.
fn account_currency(
    conn: &Connection,
    book_id: &str,
    account_id: &str,
) -> Result<Option<String>, ModuleOpError> {
    let currency: Option<String> = conn
        .query_row(
            "SELECT currency FROM fin_account WHERE book_id = ?1 AND account_id = ?2",
            params![book_id, account_id],
            |r| r.get::<_, String>(0),
        )
        .ok();
    Ok(currency)
}

/// Transakcia pre bránu: `(account_id, date, trashed_on, version)`.
/// **Nefiltruje kôš** — keby ho filtrovala, obnova by bola nemožná: brána
/// by videla „neexistuje“ práve pri operácii, ktorá má vec vrátiť späť.
/// (Presne túto chybu mal prvý rez.)
type TxRow = (String, String, Option<String>, i64);

fn tx_row(conn: &Connection, book_id: &str, tx_id: &str) -> Result<Option<TxRow>, ModuleOpError> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT account_id, date, trashed_on, version FROM fin_transaction \
             WHERE book_id = ?1 AND tx_id = ?2",
        )
        .map_err(|e| ModuleOpError::new(e.to_string()))?;
    let mut rows = stmt
        .query(params![book_id, tx_id])
        .map_err(|e| ModuleOpError::new(e.to_string()))?;
    match rows.next().map_err(|e| ModuleOpError::new(e.to_string()))? {
        None => Ok(None),
        Some(r) => Ok(Some((
            r.get::<_, String>(0).map_err(|e| ModuleOpError::new(e.to_string()))?,
            r.get::<_, String>(1).map_err(|e| ModuleOpError::new(e.to_string()))?,
            r.get::<_, Option<String>>(2).map_err(|e| ModuleOpError::new(e.to_string()))?,
            r.get::<_, i64>(3).map_err(|e| ModuleOpError::new(e.to_string()))?,
        ))),
    }
}

/// Kontrola **D-43**: transakcia nesmie siahať do zamknutej minulosti.
/// Zámok zamyká **vrátane dňa zámku**, preto `<=`.
///
/// `pub(super)` (WI 350): investičné obchody píšu do investičného účtu a
/// doména nad nimi volá `ensure_postings_writable` — uzol musí mať tú istú
/// vetvu, nie jej kópiu (D-37).
pub(super) fn ensure_not_locked(
    lock_date: Option<&str>,
    date: &str,
    what: &str,
) -> Result<(), ModuleOpError> {
    if let Some(ld) = lock_date {
        if date <= ld {
            return Err(ModuleOpError::new(format!(
                "statement_locked: {what} dňa {date} je v zamknutej minulosti (zámok od {ld} vrátane)"
            )));
        }
    }
    Ok(())
}

/// Stavová brána šiestich nových operácií: rola (doc 1018 §4), existencia,
/// nemennosť typu, unikatný názov a **D-43 zámok**.
///
/// `author_hex` je hex účet podpisovateľa, `book_exists` hovorí, či kniha
/// existuje (otcovská brána ju načítala).
pub fn gate(
    conn: &Connection,
    op: &FinOp,
    author_hex: &str,
    book_exists: bool,
) -> Result<(), ModuleOpError> {
    let role = member_role(conn, &op.book_id, author_hex)
        .map_err(|e| ModuleOpError::new(e.to_string()))?
        .unwrap_or_default();
    let role = super::canonical_role(&role);

    // Rozhoduje `role_allows` — tá istá matica ako pre REST. Ak by si toto
    // miesto vlastný zoznam rolí, WS a REST by sa rozšli a žiadny test by to
    // nemusel chytiť (každá cesta by mala svoj test, ktorý by sedel).
    let action = op.op_type.as_str();
    if !super::role_allows(role, action) {
        return Err(ModuleOpError::new(if is_manage_op(action) {
            "not_manager: ucty spravuje len Vlastnik a Spravca (doc 1018 §4)"
        } else {
            "not_member: transakcie zapisuje len Vlastnik/Spravca/Uctovnik/Clen (doc 1018 §4)"
        }));
    }
    if !is_account_op(action) {
        return Err(ModuleOpError::new(format!("ucety: neznamy typ '{action}'")));
    }

    if !book_exists {
        return Err(ModuleOpError::new("book_not_found: kniha neexistuje"));
    }

    match op.op_type.as_str() {
        "account_create" => {
            let id = req_uuid(&op.data, "account_id")?;
            if account_row(conn, &op.book_id, &id)?.is_some() {
                return Err(ModuleOpError::new("account_exists: účet už v knihe je"));
            }
            let name = req_str(&op.data, "name")?;
            let taken: bool = conn
                .query_row(
                    "SELECT 1 FROM fin_account WHERE book_id = ?1 AND name = ?2 AND trashed_on IS NULL",
                    params![op.book_id, name],
                    |_| Ok(true),
                )
                .unwrap_or(false);
            if taken {
                return Err(ModuleOpError::new(format!(
                    "duplicate_name: účet s názvom „{name}“ už v knihe existuje"
                )));
            }
            if let Some(p) = opt_uuid(&op.data, "parent_id")? {
                let Some((_, _, _, ptr)) = account_row(conn, &op.book_id, &p)? else {
                    return Err(ModuleOpError::new("account_not_found: rodič účtu neexistuje"));
                };
                if ptr.is_some() {
                    return Err(ModuleOpError::new(
                        "account_not_found: rodič účtu je v koši",
                    ));
                }
            }
            // **D-75:** peňažné vstupy nového účtu musia mať kanonický tvar
            // voči škále, ktorú účet deklaruje. Škálu nemôžeme čítať z DB —
            // účet ešte neexistuje; resolving je ten istý, aký robí
            // `validate_shape`, takže sa nemôže rozísť s uloženou hodnotou.
            let cur = req_str(&op.data, "currency")?;
            // Zrkadlí to isté, čo robí `validate_shape`: `as u8` bez kontroly
            // by ticho orezalo napr. 300 na 44. Brána nesmie veriť, že
            // validácia prebehla — volá sa aj z iných ciest.
            let declared = match op.data.get("currency_scale").and_then(Value::as_i64) {
                Some(v) => {
                    if !(0..=8).contains(&v) {
                        return Err(ModuleOpError::new(
                            "currency_scale: deklarovana skala musi byt 0..=8",
                        ));
                    }
                    Some(v as u8)
                }
                None => None,
            };
            // **WI 275 (D-75):** brána je **len živá** cesta (`gate_op` z
            // `pre_append_check` a REST submitu) — prísny resolver. Škála
            // tu nestrieľa len tvar: `check_amount_canonical` nad ňou
            // rozhoduje, v akom tvare smie používateľ zadať sumu. Tichá 2
            // by prijala sumu v tvare, ktorý nikto nevyslovil.
            let scale = resolve_currency_scale(cur, declared).map_err(ModuleOpError::new)?;
            if let Some(v) = op.data.get("initial_balance").and_then(Value::as_str) {
                check_amount_canonical(v, scale)?;
            }
            if let Some(v) = op.data.get("credit_limit").and_then(Value::as_str) {
                check_amount_canonical(v, scale)?;
            }
        }
        "account_update" => {
            let id = req_uuid(&op.data, "account_id")?;
            let Some((stored_type, scale, _, trashed)) = account_row(conn, &op.book_id, &id)? else {
                return Err(ModuleOpError::new("account_not_found: účet neexistuje"));
            };
            ensure_version(op, account_version(conn, &op.book_id, &id)?)?;
            if trashed.is_some() {
                return Err(ModuleOpError::new("account_not_found: účet je v koši"));
            }
            if let Some(t) = opt_str(&op.data, "type")? {
                if t != stored_type {
                    return Err(ModuleOpError::new(format!(
                        "type_immutable: typ účtu sa nemení (uložený {stored_type}, požadovaný {t})"
                    )));
                }
            }
            // **D-75:** `credit_limit` sa posiela v hlavnej jednotke a musí
            // sedieť ku škále **uloženej** meny. Menu ani typ účet nemení,
            // preto sa škála berie z DB, nie z payloadu.
            if let Some(v) = op.data.get("credit_limit").and_then(Value::as_str) {
                check_amount_canonical(v, scale)?;
            }
        }
        "account_trash" => {
            let id = req_uuid(&op.data, "account_id")?;
            if account_row(conn, &op.book_id, &id)?.is_none() {
                return Err(ModuleOpError::new("account_not_found: účet neexistuje"));
            }
            // Ucet (na rozdiel od transakcie) nema vlastny datum, podle
            // ktoreho by sa kos dal odvoden. Preto MUSI operacia nest
            // `trashed_on` explicitne (datum = do kosа, null = z kosа von).
            // Nechat to volitelne znamenalo, ze „zmaz“ bez datumu ticho
            // obnovi — to nie je past pre klientov, to je chyba dizajnu.
            if op.data.get("trashed_on").is_none() {
                return Err(ModuleOpError::new(
                    "trashed_on_required: account_trash musi nest trashed_on (datum alebo null)",
                ));
            }
            ensure_version(op, account_version(conn, &op.book_id, &id)?)?;
        }
        "txn_create" => {
            let acc = req_uuid(&op.data, "account_id")?;
            let Some((_, scale, lock_date, trashed)) = account_row(conn, &op.book_id, &acc)? else {
                return Err(ModuleOpError::new("account_not_found: účet neexistuje"));
            };
            if trashed.is_some() {
                return Err(ModuleOpError::new("account_not_found: účet je v koši"));
            }
            let date = req_date(&op.data, "date")?;
            ensure_not_locked(lock_date.as_deref(), &date, "zapis transakcie")?;
            if let Some(amount) = op.data.get("amount").and_then(Value::as_str) {
                // **D-75:** kanonický tvar (presne `scale` desatinných miest)
                // sa vyžaduje pri prijatí od klienta — tichá stonásobná chyba
                // je horšia ako hlasná 400. Rozsah i64 stále stráže
                // `check_amount_scale`, ten sa nesmie zamieňať: ten menej
                // desatinných miest **pripúšťa**, lebo ho potrebuje replay.
                check_amount_canonical(amount, scale)?;
                check_amount_scale(amount, scale)?;
            }
            // **WI 186:** XOR je **tvarové** pravidlo, nie referenčné.
            // Rozhoduje preto SKÔR, než sa začnú preverovať odkazy — inak
            // neznáma kategória zatají chybný tvar a klient dostane 404 na
            // request, ktorý by bol zamietnutý aj s existujúcou kategóriou.
            // Uzamknuté F18d: `finance_f18d_rest.rs:723` (REST) a
            // `finance_f18d_splits.rs:687` (WS).
            if matches!(op.data.get("splits"), Some(Value::Array(a)) if !a.is_empty())
                && matches!(op.data.get("category_id"), Some(v) if !v.is_null())
            {
                return Err(ModuleOpError::new(
                    "category_and_split: kategoria XOR split — nemoze byt oboje (doc 1018 §2.4)",
                ));
            }
            // F18e rez 1 (WI 124): `payee_id` bol doteraz len voľný TEXT —
            // transakcia mohla ukazovať na príjemcu, ktorého nik nevytvoril.
            // Prázdny/NULL je platný (transakcia bez príjemcu), neznámy alebo
            // zrušený hlasný kód.
            super::payees::check_payee_ref(conn, &op.book_id, op.data.get("payee_id"))?;
            // **D-125 (WI 125 follow-up):** nová transakcia sa nesmie pripnúť
            // k kategórii v koši. Brána je živá cesta — replay ide bez nej,
            // preto staré operácie v logu zostávajú platné (#1788).
            super::categories::check_category_ref(conn, &op.book_id, op.data.get("category_id"))?;
            // **WI 265 (F20.3):** väzba na projekt/nákladové stredisko —
            // tá istá abeceda ako kategória (D-125): nová referencia nesmie
            // viesť do nikam ani do koša. Karta F20.3 pozná pre obe chyby
            // jeden kód `project_not_found` (404, vzor
            // `counterparty_not_found` pri faktúrach). `kind` obmedzenie
            // nedáva — projekt aj nákladové stredisko sú platná väzba.
            super::projects::check_project_ref(conn, &op.book_id, op.data.get("project_id"))?;
            // **WI 303 (D-174):** väzba `expense_id` — pohyb schváleného
            // výdavku. Uzol si túto operáciu pri dovŕšení syntetizuje sám a
            // bránou ju nepúšťa (kontrakt schvaľovacieho endpointu sa nesmie
            // rozšíriť o nové odmietnutia, D-174); táto kontrola stráži
            // **klientské** `txn_create` z WS. Bez nej by správca pripnul
            // pohyb k `pending` výdavku a skutočné dovŕšenie by potom sonda
            // v `expenses::completing_movement_op` preskočila — peniaze by
            // sa v logu neobjavili. Pravidlo je presne „doklad schválený,
            // účetný pohyb chýba" (prípad WI 289 po znížení prahu):
            // výdavok existuje, jeho **derivovaný** stav je `approved`
            // (derivácia tou istou funkciou ako brána výdavkov, D-37 —
            // uložený status je cache) a pointer `tx_id` je prázdny.
            // Replay bránu nebehá — tá rozhoduje len o pripustení novej
            // operácie (#1788).
            if op.data.get("expense_id").is_some() {
                let expense_id = req_uuid(&op.data, "expense_id")?;
                let row = conn
                    .query_row(
                        "SELECT status, tx_id, amount_minor FROM fin_expense \
                         WHERE book_id = ?1 AND expense_id = ?2",
                        params![&op.book_id, &expense_id],
                        |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, Option<String>>(1)?,
                                r.get::<_, i64>(2)?,
                            ))
                        },
                    )
                    .optional()
                    .map_err(|e| ModuleOpError::new(format!("ucety: {e}")))?;
                let Some((stored_status, tx_ptr, amount_minor)) = row else {
                    return Err(ModuleOpError::new(format!(
                        "expense_not_found: výdavok {expense_id} v knihe neexistuje"
                    )));
                };
                if tx_ptr.is_some() {
                    return Err(ModuleOpError::new(
                        "expense_movement_exists: vydavok uz ma uctny pohyb — druhy nepatrí do logu",
                    ));
                }
                let (approved, rejected) =
                    super::expenses::decision_counts(conn, &op.book_id, &expense_id)
                        .map_err(|e| ModuleOpError::new(format!("ucety: {e}")))?;
                let policy = super::expenses::policy_raw(conn, &op.book_id)
                    .map_err(ModuleOpError::new)?;
                let required = super::expenses::required_approvers_for(amount_minor, policy);
                let derived = super::expenses::derive_status_from_counts(
                    &stored_status,
                    approved,
                    rejected,
                    required,
                );
                if derived != "approved" {
                    return Err(ModuleOpError::new(format!(
                        "expense_not_approved: vydavok {expense_id} nie je schvaleny (derivovany stav {derived})"
                    )));
                }
            }
            // **WI 263 (F19e-3, M2 #3243):** väzba nôh prevodu — brána overí
            // existenciu oboch `txn` nôh a že ani jedna nie je viazaná iným
            // párom (hlasný `transfer_leg_already_linked`, symetricky pre oba
            // sloty). PK `(book_id, tx_id)` drží oboje sloty aj pri vklade —
            // brána je hlas pred ním, nie náhrada zaň. Split dedí zámok aj
            // rolu — väzba tiež, vlastnú kontrolu mimo tohto miesta nemá.
            super::transfer_link::gate(conn, op)?;
            // F18d rez 1: split dedí zámok vyššie (rovnaký dátum transakcie)
            // aj rolu — vlastnú kontrolu nemá, aby nemiesto, kde sa rozhoduje.
            if super::splits::has_splits(&op.data) {
                // **WI 332:** miena účtu pre klientské znenie sumy v chybových
                // vetách splitu. `account_row` menu zámerné nečíta (WI 90),
                // tu ho doplníme samostatným čítačom — brána číta DB tak či tak.
                let currency = account_currency(conn, &op.book_id, &acc)?;
                let rows = super::splits::parse_rows(&op.data, scale, currency.as_deref())?;
                // F18e rez 1 (WI 124): riadok splitu nesie vlastný `payee_id`
                // (`splits.rs:74`) — platí preň to isté čo pre transakciu, a
                // pravidlo neopisujeme: voláme to isté `payees::check_payee_ids`.
                super::payees::check_payee_ids(
                    conn,
                    &op.book_id,
                    &rows.iter().map(|r| r.payee_id.clone()).collect::<Vec<_>>(),
                )?;
                // **D-125 blocker z review #2200:** riadok splitu má vlastné
                // `category_id` (`splits.rs:73`) — bez tohto sa transakcia
                // so splitom pripnutým na kategóriu v koši zapíše bez 422 a
                // D-125 je obídené. To isté pravidlo, to isté volanie.
                super::categories::check_category_ids(
                    conn,
                    &op.book_id,
                    &rows.iter().map(|r| r.category_id.clone()).collect::<Vec<_>>(),
                )?;
                if !rows.is_empty() {
                    // `splits: []` pri create = bez rozdelenia, bez povinností.
                    // XOR už rozhodol pred referenciami — pravidlo sa píše
                    // na **jednom** mieste, tu ostáva uzatvorenie sumy.
                    let amount = op
                        .data
                        .get("amount")
                        .and_then(Value::as_str)
                        .ok_or_else(|| {
                            ModuleOpError::new("txn_create vyzaduje amount pri splite")
                        })?;
                    let amount_minor = amount_to_minor(amount, scale, currency.as_deref())?;
                    super::splits::check_closure(
                        amount_minor,
                        &rows.iter().map(|r| r.amount_minor).collect::<Vec<_>>(),
                        scale as usize,
                        currency.as_deref(),
                    )?;
                }
            }
        }
        "txn_update" | "txn_delete" => {
            let tx = req_uuid(&op.data, "tx_id")?;
            let Some((acc, tx_date, trashed, version)) = tx_row(conn, &op.book_id, &tx)? else {
                return Err(ModuleOpError::new("txn_not_found: transakcia neexistuje"));
            };
            // `trashed_on: null` je obnova, chýbajúce pole je kôš. Bez
            // rozlíšenia by obnova znamenala ďalšie zmazanie.
            let restore = matches!(op.data.get("trashed_on"), Some(Value::Null));
            if restore {
                if trashed.is_none() {
                    return Err(ModuleOpError::new(
                        "not_trashed: obnova nedáva zmysel — transakcia nie je v koši",
                    ));
                }
            } else if trashed.is_some() {
                return Err(ModuleOpError::new(
                    "txn_not_found: transakcia je v koši — obnov ju a až potom men",
                ));
            }
            // **WI 541 (F20-G):** kôš (`txn_delete`, nie obnova) na transakcii
            // odvodenenej z výdavku je **zakázaný** — preplatenie schváleného
            // výdavku je pohyb, nie samostatná transakcia, a jej zmazanie by
            // nechalo `fin_expense.tx_id` pointer visieť a výdavok v stave
            // `approved` (nekonzistentný dvojzmysel). Zrušenie preplatenia
            // vedie cez `expense_update → status 'cancelled'` (terminálny stav,
            // `derive_status_from_counts` vracia `cancelled` pred počítaním
            // hlasov), nie cez zmazanie pohybu. Invariant „maximálne jeden
            // pohyb na výdavok, navždy" tak zostáva pravda bez predefinície
            // (sonda `tx_id.is_none()` v `completing_movement_op`). Obnova z
            // koša (`trashed_on: null`) je povolená — legacy transakcie v koši
            // zo starého správania; odblokovanie nekonzistenciu nevytvára,
            // rieši ju.
            if op.op_type == "txn_delete" && !restore {
                if let Some(expense_id) =
                    super::expenses::find_expense_by_tx_id(conn, &op.book_id, &tx)?
                {
                    return Err(ModuleOpError::new(format!(
                        "expense_txn_delete_guarded: transakcia {tx} je preplatenie výdavku \
                         {expense_id} — zrušenie preplatenia vedie cez expense_update \
                         (status 'cancelled'), nie cez zmazanie pohybu"
                    )));
                }
            }
            ensure_version(op, version)?;
            let Some((_, scale, lock_date, _)) = account_row(conn, &op.book_id, &acc)? else {
                return Err(ModuleOpError::new("account_not_found: účet transakcie neexistuje"));
            };
            // D-43: siaha operácia do zamknutej minulosti? Rozhoduje **dátum
            // transakcie**, nie dátum operácie — inak by sa dal zámok obísť
            // oneskoreným zápisom.
            ensure_not_locked(lock_date.as_deref(), &tx_date, "zmena transakcie")?;
            if let Some(amount) = op.data.get("amount").and_then(Value::as_str) {
                // **D-75:** kanonický tvar (presne `scale` desatinných miest)
                // sa vyžaduje pri prijatí od klienta — tichá stonásobná chyba
                // je horšia ako hlasná 400. Rozsah i64 stále stráže
                // `check_amount_scale`, ten sa nesmie zamieňať: ten menej
                // desatinných miest **pripúšťa**, lebo ho potrebuje replay.
                check_amount_canonical(amount, scale)?;
                check_amount_scale(amount, scale)?;
            }
            // **WI 186:** aj pri zmene rozhoduje tvar (XOR) skôr než
            // referencia. Riadky potrebujeme spočítať pred referenciami;
            // parsujeme ich **raz** a ďalej ich len používame.
            let new_splits = super::splits::has_splits(&op.data);
            // **WI 332:** miena účtu transakcie pre klientské znenie sumy
            // (to isté čítanie ako pri create — `account_row` menu nečíta).
            let currency = account_currency(conn, &op.book_id, &acc)?;
            let rows = if new_splits {
                super::splits::parse_rows(&op.data, scale, currency.as_deref())?
            } else {
                Vec::new()
            };
            if matches!(op.data.get("category_id"), Some(v) if !v.is_null()) {
                let splits_after = if new_splits {
                    !rows.is_empty()
                } else {
                    super::splits::stored_count(conn, &op.book_id, &tx)? > 0
                };
                if splits_after {
                    return Err(ModuleOpError::new(
                        "category_and_split: kategoria XOR split — nemoze byt oboje (doc 1018 §2.4)",
                    ));
                }
            }
            // F18e rez 1 (WI 124): pri `txn_update` sa odkaz kontroluje len
            // ak klient pole **poslal** — chýbajúce pole znamená „ nemením "
            // (D-64: absencia nie je vymazanie). `null` povolený je,
            // neznáme alebo zrušené ID hlasný kód.
            if op.data.get("payee_id").is_some() {
                super::payees::check_payee_ref(conn, &op.book_id, op.data.get("payee_id"))?;
            }
            // **D-125 (WI 125 follow-up):** rovnaké pravidlo ako pri create,
            // a rovnaká konvencia D-64: pole sa kontroluje len ak klient
            // **poslal** niečo nenulové. Chýbajúce pole = „ nemením ",
            // `null` = odopriatie kategórie — to koš nesmie brániť.
            if matches!(op.data.get("category_id"), Some(v) if !v.is_null()) {
                super::categories::check_category_ref(conn, &op.book_id, op.data.get("category_id"))?;
            }
            // **WI 265 (F20.3):** rovnaká konvencia D-64 ako kategória —
            // kontroluje sa len nenulová hodnota; `null` = odviazanie,
            // to ani kôš projektu nesmie brániť.
            if matches!(op.data.get("project_id"), Some(v) if !v.is_null()) {
                super::projects::check_project_ref(conn, &op.book_id, op.data.get("project_id"))?;
            }
            // F18d rez 1: split pri zmene. Rozlišujeme štyri stavy —
            // `splits` prítomný a nenulový (nahradenie + uzatvorenie),
            // `splits: []` (zrušenie rozdelenia), `splits` prítomný len
            // vedľa novej `amount` bez riadkov (uložené riadky musia
            // uzatvárať **novú** sumu) a žiadne splits (nerobíme nič).
            // Zámok aj `expected_version` už bežia vyššie — split je
            // súčasť transakcie, nie samostatný objekt s vlastnými strážami.
            if op.op_type == "txn_update" {
                // `new_splits` a `rows` už existujú vyššie (XOR ich potreboval
                // pred referenciami) — neparsujeme dvakrát.
                // F18e rez 1 (WI 124): aj riadok splitu pri zmene nesmie
                // ukazovať na neznámeho alebo zrušeného príjemcu — to isté
                // pravidlo, ten istý funkcia ako pri create.
                super::payees::check_payee_ids(
                    conn,
                    &op.book_id,
                    &rows.iter().map(|r| r.payee_id.clone()).collect::<Vec<_>>(),
                )?;
                // **D-125 blocker z review #2200:** aj pri zmene sa riadky
                // splitu kontrolujú; `splits` absentný => `rows` je prázdne,
                // takže sa nič nekontroluje a stará projekcia sa nemení
                // (D-64: co klient neposlal, to sa nemeň).
                super::categories::check_category_ids(
                    conn,
                    &op.book_id,
                    &rows.iter().map(|r| r.category_id.clone()).collect::<Vec<_>>(),
                )?;
                // XOR už rozhodol pred referenciami (WI 186).
                if new_splits && !rows.is_empty() {
                    // Efektívna suma: nová, ak operácia novú posiela; inak
                    // uložená. Uzavretie sa vzťahuje k tomu, čo vznikne.
                    let effective = match op.data.get("amount").and_then(Value::as_str) {
                        Some(a) => amount_to_minor(a, scale, currency.as_deref())?,
                        None => tx_amount(conn, &op.book_id, &tx)?,
                    };
                    super::splits::check_closure(
                        effective,
                        &rows.iter().map(|r| r.amount_minor).collect::<Vec<_>>(),
                        scale as usize,
                        currency.as_deref(),
                    )?;
                } else if !new_splits {
                    if let Some(a) = op.data.get("amount").and_then(Value::as_str) {
                        let stored = super::splits::stored_amounts(conn, &op.book_id, &tx)?;
                        if !stored.is_empty() {
                            super::splits::check_closure(
                                amount_to_minor(a, scale, currency.as_deref())?,
                                &stored,
                                scale as usize,
                                currency.as_deref(),
                            )?;
                        }
                    }
                }
            }
        }
        // **F18i rez 1 (WI 60): hromadné odsúhlasenie.** Brána overí
        // **každú** transakciu zoznamu **skôr**, než sa aplikuje čo i len
        // jedna: existencia, kôš a **D-43 zámok** (rozhoduje dátum
        // transakcie, nie dátum operácie — inak by sa zámok dal obísť
        // oneskoreným odsúhlasením). Ktorákoľvek kontrola zlyhá → celá
        // operácia zlyhá a projekcia sa nemení nikde (D-35: append aj
        // aplikácia sú jedna SQLite transakcia, ale brána beží pred appendom
        // — čiastočná aplikácia by bola viditeľná aj pri rebuildu).
        // Rola už strážila hlavička `gate` cez `role_allows` (Účtovník áno,
        // Čitateľ nie — doc 1018 §4), preto tu nie je druhá kópia matice.
        "txn_reconcile" => {
            for tx in reconcile_ids(&op.data)? {
                let Some((acc, tx_date, trashed, _)) = tx_row(conn, &op.book_id, &tx)? else {
                    // **`txn_not_found`, nie `tx_not_found`:** v `REJECT_CODES` sú
                    // oba (404), ale susedná vetva `txn_update` používa
                    // `txn_not_found` a dve chyby tej istej veci (položka
                    // neexistuje / je v koši) musia mať jeden kód — inak by
                    // FE rozlišoval dve tentáž isté situácie.
                    return Err(ModuleOpError::new("txn_not_found: transakcia neexistuje"));
                };
                if trashed.is_some() {
                    return Err(ModuleOpError::new(
                        "txn_not_found: transakcia je v koši — obnov ju a až potom odsuhlas",
                    ));
                }
                let Some((_, _, lock_date, _)) = account_row(conn, &op.book_id, &acc)? else {
                    return Err(ModuleOpError::new("account_not_found: účet transakcie neexistuje"));
                };
                ensure_not_locked(lock_date.as_deref(), &tx_date, "odsúhlasenie transakcie")?;
            }
        }
        // **WI 90 (cross-book prevod):** brána rozhoduje **obe** strany —
        // zdroj (účet, zámok, škála) aj cieľ (kniha, účet, zámok, mena, rola).
        // Ktorákoľvek kontrola zlyhá → celá operácia zlyhá v jednej
        // transakcii; žiadna čiastočná aplikácia (žiadna noha nikde).
        "txn_transfer" => {
            let acc_from = req_uuid(&op.data, "account_id")?;
            let to_book = req_uuid(&op.data, "to_book_id")?;
            let acc_to = req_uuid(&op.data, "to_account_id")?;
            let tx_from = req_uuid(&op.data, "tx_id_from")?;
            let tx_to = req_uuid(&op.data, "tx_id_to")?;
            let date = req_date(&op.data, "date")?;

            // Zdrojová kniha existuje (otcovská brána), zdrojový účet musí
            // existovať a nesmie byť v koši.
            let Some((_, scale_from, lock_from, trashed)) =
                account_row(conn, &op.book_id, &acc_from)?
            else {
                return Err(ModuleOpError::new("account_not_found: zdrojový účet neexistuje"));
            };
            if trashed.is_some() {
                return Err(ModuleOpError::new("account_not_found: zdrojový účet je v koši"));
            }

            // Cieľová kniha: existencia (404 `book_not_found`, nie 500).
            //
            // **WI 441 (rez 1):** stráž `same_book` bola zrušená **len pre
            // `txn_transfer`** — prevod medzi dvoma účtami tej istej knihy
            // je platná operácia: dve nohy s **rôznymi** `tx_id` pod tou
            // istou knihou, jedna logová operácia. Kľúč `fin_transaction`
            // je `(book_id, tx_id)` a dve rôzne UUID sa v ňom nezrazia.
            // Kód `same_book` **zostáva** v `REJECT_CODES` aj v tabuľke
            // REST kódov (D-126: abeceda a jej poradie sú semantika, iné
            // cesty ho môžu používať ďalej) — ruší sa len jeho produkcia
            // na tejto jedinej ceste. Existencia cieľovej knihy platí pre
            // tú istú knihu triviálne (zdrojovú overila otcovská brána),
            // dopyt nechávame bez výnimky, aby cesta mala jedno pravidlo.
            let target_exists: bool = conn
                .query_row(
                    "SELECT 1 FROM fin_book WHERE book_id = ?1",
                    params![to_book],
                    |_| Ok(true),
                )
                .unwrap_or(false);
            if !target_exists {
                return Err(ModuleOpError::new("book_not_found: cieľová kniha neexistuje"));
            }

            // Cieľový účet: existencia + kôš.
            let Some((_, scale_to, lock_to, trashed_to)) = account_row(conn, &to_book, &acc_to)?
            else {
                return Err(ModuleOpError::new("account_not_found: cieľový účet neexistuje"));
            };
            if trashed_to.is_some() {
                return Err(ModuleOpError::new("account_not_found: cieľový účet je v koši"));
            }

            // **Rola v cieľovej knihe** — druhá kontrola. REST volá
            // `require_action` dvakrát navonok, tu je tá istá matica vnútri
            // transakcie, aby invariant držel aj pri priamom volaní brány:
            // bez nej by prevod zapisoval do knihy, kde autor nemá právo —
            // to je nález, nie detail.
            let role_to = member_role(conn, &to_book, author_hex)
                .map_err(|e| ModuleOpError::new(e.to_string()))?
                .unwrap_or_default();
            let role_to = super::canonical_role(&role_to);
            if !super::role_allows(role_to, "txn_transfer") {
                return Err(ModuleOpError::new(
                    "not_member: v cieľovej knihe nemáš rolu, ktorá smie zapisovať transakcie",
                ));
            }

            // **Mena oboch strán na úrovni účtov** (rozhodnutie WI 90):
            // rozhoduje účet, nie kniha. Menu čítame `account_currency` —
            // `account_row` sa nemení, existujúce cesty sa správajú rovnako
            // ako predtým.
            let cur_from = account_currency(conn, &op.book_id, &acc_from)?
                .ok_or_else(|| ModuleOpError::new("account_not_found: zdrojový účet neexistuje"))?;
            let cur_to = account_currency(conn, &to_book, &acc_to)?
                .ok_or_else(|| ModuleOpError::new("account_not_found: cieľový účet neexistuje"))?;
            // **WI 90 F18 FX (rez 1):** rôzne meny sú platné LEN s kurzom,
            // ktorý **nesie operácia**. Uzol si kurz nikde nevypytuje
            // (`fin_rate_history` je referenčný register ECB, nie zdroj
            // rozhodovania) a neodvodzuje ho z predvolenia — tichý
            // predvolený kurz je pri peniazoch najdrahšia možná chyba
            // (D-35/D-64). Bez kurzu zostáva **existujúce** správanie:
            // 422 `rate_unavailable` (kód sa nemení, text len dopĺňa
            // východisko).
            let fx_rate = opt_str(&op.data, "fx_rate")?;
            let fx_pair = opt_str(&op.data, "fx_pair")?;
            if cur_from == cur_to {
                // Kurz pri tej istej mene nie je chybná suma, je to klamstvo
                // o operácii: tvrdí prepočet, ktorý nič nepremení. Hlasný
                // kód, nie tiché ignorovanie.
                if fx_rate.is_some() || fx_pair.is_some() {
                    return Err(ModuleOpError::new(
                        "fx_rate_unneeded: oba účty majú tú istú menu — fx_rate/fx_pair v operácii nie je na čo",
                    ));
                }
            } else {
                let Some(rate) = fx_rate else {
                    return Err(ModuleOpError::new(format!(
                        "rate_unavailable: prevod {cur_from} → {cur_to} vyžaduje kurz; ten musí niesť operácia (fx_rate + fx_pair), uzol ho neodvodzuje z predvolenia"
                    )));
                };
                // **Smer kurzu je súčasť operácie.** Samotné číslo
                // nezodpovedá na otázku „24,90 znamená EUR→CZK, alebo
                // CZK→EUR?“ — omyl smeru je tichá stonásobná chyba, preto
                // vyžadujeme pár a porovnávame ho s menami oboch účtov.
                let want = format!("{cur_from}/{cur_to}");
                match fx_pair {
                    None => {
                        return Err(ModuleOpError::new(format!(
                            "fx_pair_mismatch: prevod {cur_from} → {cur_to} vyžaduje aj fx_pair \"{want}\", aby kurz mal smer"
                        )))
                    }
                    Some(p) if p != want => {
                        return Err(ModuleOpError::new(format!(
                            "fx_pair_mismatch: fx_pair '{p}' nezodpovedá smeru prevodu {want}"
                        )))
                    }
                    Some(_) => {}
                }
                // Prepočet a rozsah: tá istá funkcia ako aplikácia, aby sa
                // brána a aplikácia nemohli rozísť (D-35: jediné zaokrúhlenie
                // `round_half_away_from_zero`, žiadna tichá mierka).
                if let Some(amount) = op.data.get("amount").and_then(Value::as_str) {
                    fx_minor_units(amount, scale_from, &cur_from, rate, &cur_to, scale_to)?;
                }
            }

            // **Zámok výpisu (D-43) pre oba účty** — ktorékoľvek zamknuté
            // dátumy znamenajú 409 a nič sa neaplikuje. Rozhoduje dátum
            // prevodu, nie dátum operácie (obísť oneskoreným zápisom).
            ensure_not_locked(lock_from.as_deref(), &date, "zdrojová noha prevodu")?;
            ensure_not_locked(lock_to.as_deref(), &date, "cieľová noha prevodu")?;

            // **Kolízia `tx_id`:** aplikácia používa `INSERT OR IGNORE`
            // (rebuild číta tú istú operáciu z dvoch kanálov — bez ignore by
            // rebuild druhej knihy narazil na už existujúcu nohu prvej).
            // Ignore bez tohto stráženia by bol tichá strata nohy, preto
            // kolíziu chytí brána hlasným `txn_exists`.
            if tx_row(conn, &op.book_id, &tx_from)?.is_some() {
                return Err(ModuleOpError::new(
                    "txn_exists: tx_id_from už v zdrojovej knihe existuje",
                ));
            }
            if tx_row(conn, &to_book, &tx_to)?.is_some() {
                return Err(ModuleOpError::new(
                    "txn_exists: tx_id_to už v cieľovej knihe existuje",
                ));
            }
            // **WI 441 (rez 1) — tretí degenerate prípad pri jednej knihe:**
            // obe kontroly vyššie majú zmysel aj pri tej istej knihe (meria
            // sa `tx_id_from` a `tx_id_to`, teda dve **rôzne** id v tom
            // istom rozsahu — nie je to duplicitná kontrola). Pribúda len
            // prípad, keď sa `tx_id_from == tx_id_to`: pod tou istou
            // knihou by druhý `INSERT OR IGNORE` ticho zahodil cieľovú nohu
            // — tichá strata peňazí, a preto to brána povie hlasne pod
            // **existujúcim** kódom `txn_exists` (žiadny nový kód, D-126:
            // nový kód rieši až ďalší rez). REST generuje dve rôzne UUID
            // (`create_transfer`), stráž bráni priame volanie brány a
            // rukou písaný archív.
            if to_book == op.book_id && tx_from == tx_to {
                return Err(ModuleOpError::new(
                    "txn_exists: tx_id_from a tx_id_to sa v tej istej knihe nemôžu rovnať (dve nohy potrebujú rôzne tx_id)",
                ));
            }

            // Suma: kanonický tvar voči škále zdroja (D-75, ako `txn_create`);
            // rozsah i64 voči **obom** škálam — obe nohy musia prežiť i64 aj
            // pri rozdielnych škálach tej istej meny (XAU 4 vs 2).
            //
            // **WI 90 F18 FX:** s kurzom sa do cieľa nezapisuje tá istá
            // desatinná hodnota, ale prepočet. Kontrola `check_amount_scale`
            // nad `amount` voči cieľovej škále by vtedy merala nesprávne
            // číslo (napr. „10.50“ proti škále 0); rozsah cieľovej nohy
            // meria `fx_minor_units` vyššie, a to priamo na i64.
            if let Some(amount) = op.data.get("amount").and_then(Value::as_str) {
                check_amount_canonical(amount, scale_from)?;
                check_amount_scale(amount, scale_from)?;
                if fx_rate.is_none() {
                    check_amount_scale(amount, scale_to)?;
                }
            }
        }
        other => return Err(ModuleOpError::new(format!("ucety: neznamy typ '{other}'"))),
    }
    Ok(())
}

/// Verzia účtu pre optimistickú konkurenciu.
fn account_version(conn: &Connection, book_id: &str, account_id: &str) -> Result<i64, ModuleOpError> {
    conn.query_row(
        "SELECT version FROM fin_account WHERE book_id = ?1 AND account_id = ?2",
        params![book_id, account_id],
        |r| r.get::<_, i64>(0),
    )
    .map_err(|e| ModuleOpError::new(e.to_string()))
}

/// Uložená suma transakcie (minor units) — pre uzatvorenie splitu, keď
/// operácia mení riadky ale **nie** sumu. Efektívna suma je tá, ktorá
/// vznikne, nie tá, ktorú klient videl predtým.
fn tx_amount(conn: &Connection, book_id: &str, tx_id: &str) -> Result<i64, ModuleOpError> {
    conn.query_row(
        "SELECT amount FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
        params![book_id, tx_id],
        |r| r.get::<_, i64>(0),
    )
    .map_err(|e| ModuleOpError::new(e.to_string()))
}

/// Optimistická konkurencia: ak operácia tvrdí, že mení verziu `v`, a
/// uložený riadok je inde, ide o zápas dvoch klientov. Bez tohto testu by
/// posledné zápis ticho prepísal predchádzajúce — pri peniazoch to nie je
/// estetika, to je strata dát. `expected_version` je voliteľné (starí
/// klienti ho neposielajú), ale ak ho klient pošle, musí sediet.
///
/// **WI 162 rez 2:** `op.expected_version` je tu **efektívna** verzia —
/// `parse_op` ju vyriešil z obálky `fin.op` aj z `data` a rozpor medzi nimi
/// už cestu sem nepustí (422 `expected_version_conflict`). Táto funkcia
/// preto porovnáva jednu hodnotu so stavom riadka; nevyberá stranu.
pub(super) fn ensure_version(op: &FinOp, stored: i64) -> Result<(), ModuleOpError> {
    if let Some(v) = op.expected_version {
        if v != stored {
            return Err(ModuleOpError::new(format!(
                "expected_version: riadok je na verzii {stored}, operacia cakala {v}"
            )));
        }
    }
    Ok(())
}

// --- aplikácia (čistá funkcia, D-35) -------------------------------------

/// Aplikuj operáciu účtu/transakcie na projekciu. Volá sa z tej istej
/// SQLite transakcie ako append logu — nikde inde.
pub fn apply(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    match op.op_type.as_str() {
        "account_create" => apply_account_create(conn, op),
        "account_update" => apply_account_update(conn, op),
        "account_trash" => apply_account_trash(conn, op),
        "txn_create" => apply_txn_create(conn, op),
        "txn_update" => apply_txn_update(conn, op),
        "txn_delete" => apply_txn_delete(conn, op),
        "txn_transfer" => apply_txn_transfer(conn, op),
        "txn_reconcile" => apply_txn_reconcile(conn, op),
        other => Err(sql_err(format!("ucety: neznamy typ '{other}'"))),
    }
}

pub(super) fn text_of(op: &FinOp, key: &str) -> Result<String, StoreError> {
    op.data
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| sql_err(format!("ucety: chýba {key}")))
}

fn opt_text(op: &FinOp, key: &str) -> Option<String> {
    op.data.get(key).and_then(Value::as_str).map(str::to_string)
}

fn minor_of(op: &FinOp, key: &str, scale: u8) -> Result<i64, StoreError> {
    match op.data.get(key) {
        None | Some(Value::Null) => Ok(0),
        // **WI 332:** apply = replay vesta; overflow veta je tu defenzívna
        // (brána odmietne skôr a veta s menou ukáže klientovi tam). Mena sa
        // tu nedočítava — falošnú nevymýšľame, `None`.
        Some(Value::String(s)) => {
            amount_to_minor(s.as_str(), scale, None).map_err(|e| sql_err(e.reason))
        }
        Some(_) => Err(sql_err(format!("ucety: {key} musi byt retazec"))),
    }
}

fn apply_account_create(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let currency = text_of(op, "currency")?;
    // **WI 275 (D-75):** apply je replay-vesta — historická akceptácia.
    // Operácie s neznámou menou bez deklarácie boli pred WI 275 prijaté a
    // aplikované so škálou 2; prísny apply by rebuild tychto logov rozbil
    // (pravidlo #1788, poučenie WI 149). Nová operácia sa sem bez
    // deklarácie nedostane — `validate_shape` Live aj `gate` ju odmietnu
    // s `currency_scale_unknown` pred appendom.
    let scale = resolve_currency_scale_accepted(&currency, declared_scale(&op.data))
        .map_err(sql_err)?;
    let initial = minor_of(op, "initial_balance", scale)?;
    let credit_limit = opt_text(op, "credit_limit");
    conn.execute(
        "INSERT INTO fin_account (book_id, account_id, name, type, status, currency, \
                currency_scale, initial_balance, parent_id, credit_limit, position, \
                created_at, created_by, version, favorite, icon, account_number, initial_date) \
         VALUES (?1,?2,?3,?4,'open',?5,?6,?7,?8,?9,?10,?11,?12,1,?13,?14,?15,?16)",
        params![
            op.book_id,
            text_of(op, "account_id")?,
            text_of(op, "name")?,
            text_of(op, "type")?,
            currency,
            scale as i64,
            initial,
            opt_text(op, "parent_id"),
            credit_limit,
            op.data.get("position").and_then(Value::as_i64).unwrap_or(0),
            op.ts,
            op.by,
            // MYHSN-78: aditívne metadata. Default 0 pre `favorite` držíme
            // tu aj napriek DEFAULT v schéme, lebo `params!` viazuje všetky
            // menované stĺpce a tichý default by zakryl odmietnuté `2`.
            favorite_of(&op.data).unwrap_or(0),
            meta_text(op, "icon"),
            meta_text(op, "account_number"),
            meta_text(op, "initial_date"),
        ],
    )?;
    Ok(())
}

/// Hodnota viazaná do dynamického SQL. Používame `rusqlite::types::Value`,
/// nie `String`, lebo tabuľky sú **`STRICT`** — SQLite odmietne uložiť TEXT
/// do `INTEGER` stĺpca. Keby sa viazali reťazce, `position` aj `amount`
/// by praskli až pri aplikácii operácie, nie pri analýze.
type Bind = rusqlite::types::Value;

fn bind_text(s: String) -> Bind {
    Bind::Text(s)
}

fn bind_int(v: i64) -> Bind {
    Bind::Integer(v)
}

fn bind_refs(vals: &[Bind]) -> Vec<&dyn rusqlite::ToSql> {
    vals.iter().map(|v| v as &dyn rusqlite::ToSql).collect()
}

/// `account_update`: menia sa **len prítomné** polia, `version` rastie.
/// Prázdna operácia (žiadne pole) je no-op, ale verziu nenavýši — inak by
/// replay alebo operácia bez zmeny menila kontrolný súčet.
fn apply_account_update(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let mut sets: Vec<String> = Vec::new();
    let mut vals: Vec<Bind> = Vec::new();
    let mut push = |col: &str, v: Option<String>| {
        if let Some(v) = v {
            sets.push(format!("{col} = ?"));
            vals.push(bind_text(v));
        }
    };
    push("name", opt_text(op, "name"));
    push("status", opt_text(op, "status"));
    push("credit_limit", opt_text(op, "credit_limit"));
    push("lock_from", opt_text(op, "lock_from"));
    push("closed_on", opt_text(op, "closed_on"));
    if let Some(p) = op.data.get("position").and_then(Value::as_i64) {
        sets.push("position = ?".to_string());
        vals.push(bind_int(p));
    }
    // MYHSN-78: aditívne metadata. `favorite` sa viaže ako INTEGER (tabuľka
    // je STRICT) a textové polia vedia byť **vymazané**: prázdny reťazec
    // znamená NULL, čo `push` s `Option<String>` nedokáže rozlíšiť od
    // „pole nebolo prítomné“ — preto sú tu samostatne a až po poslednom
    // `push`, ktorý drží `sets`/`vals` požičané.
    if let Some(f) = favorite_of(&op.data) {
        sets.push("favorite = ?".to_string());
        vals.push(bind_int(f));
    }
    for key in ["icon", "account_number", "initial_date"] {
        if let Some(raw) = op.data.get(key).and_then(Value::as_str) {
            sets.push(format!("{key} = ?"));
            let v = raw.trim();
            vals.push(if v.is_empty() { Bind::Null } else { bind_text(v.to_string()) });
        }
    }
    if sets.is_empty() {
        return Ok(());
    }
    let sql = format!(
        "UPDATE fin_account SET {}, version = version + 1 \
         WHERE book_id = ? AND account_id = ?",
        sets.join(", ")
    );
    vals.push(bind_text(op.book_id.clone()));
    vals.push(bind_text(text_of(op, "account_id")?));
    let mut stmt = conn.prepare_cached(&sql).map_err(|e| sql_err(e.to_string()))?;
    stmt.execute(bind_refs(&vals).as_slice())?;
    Ok(())
}

fn apply_account_trash(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    // `trashed_on` = datum kosа (do kosа), `null` = z kosа von. Brána
    // vyzaduje, aby pole bolo pritomne — chybajuce pole tu nechavame
    // ako obrannu obnovu, nie ako skratku: keby sa niekedy dostalo dnu,
    // vysledok je predvidatelny a nie „dnes“, ktory by pri replay driftoval.
    let trashed: Option<String> = match op.data.get("trashed_on") {
        Some(Value::String(s)) => Some(s.as_str().to_string()),
        Some(Value::Null) | None => None,
        Some(_) => return Err(sql_err("ucety: trashed_on musi byt datum alebo null")),
    };
    conn.execute(
        "UPDATE fin_account SET trashed_on = ?1, version = version + 1 \
         WHERE book_id = ?2 AND account_id = ?3",
        params![trashed, op.book_id, text_of(op, "account_id")?],
    )?;
    Ok(())
}

fn account_scale(conn: &Connection, book_id: &str, account_id: &str) -> Result<u8, StoreError> {
    conn.query_row(
        "SELECT currency_scale FROM fin_account WHERE book_id = ?1 AND account_id = ?2",
        params![book_id, account_id],
        |r| Ok(r.get::<_, i64>(0)? as u8),
    )
    .map_err(|e| sql_err(format!("ucety: skala účtu: {e}")))
}

/// Mierka cieľového účtu, **ak** existuje v tejto databáze.
///
/// Prečítanie mierky sa tu nelíši od `account_scale` v tom, *ako* číta —
/// líši sa v tom, čo robí, keď účet nie je tu. Rebuild aj obnova čítajú len
/// kanál jednej knihy: archív knihy A neobsahuje účet knihy B, a predsa
/// obsahuje prevod A → B. Vynútiť si tam mierku by znamenalo, že záloha
/// knihy, v ktorej raz prebehol cross-book prevod, sa nedá obnoviť (a
/// rebuild po zmazaní susednej knihy by zlyhal) — čo je dátová strata, nie
/// konzervatizmus. Noha B patrí do B a jej archív ju má tiež.
pub(super) fn account_scale_opt(
    conn: &Connection,
    book_id: &str,
    account_id: &str,
) -> Result<Option<u8>, StoreError> {
    conn.query_row(
        "SELECT currency_scale FROM fin_account WHERE book_id = ?1 AND account_id = ?2",
        params![book_id, account_id],
        |r| Ok(r.get::<_, i64>(0)? as u8),
    )
    .optional()
    .map_err(|e| sql_err(format!("ucety: skala účtu: {e}")))
}

/// **WI 267 (F20.2 rez 2):** `pub(super)` — schvalený výdaj vytvára pohyb
/// **tou istou write-cestou**, nie kópiou (D-37); volá ho `expenses::apply_approve`.
pub(super) fn apply_txn_create(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let account_id = text_of(op, "account_id")?;
    let scale = account_scale(conn, &op.book_id, &account_id)?;
    let amount = match op.data.get("amount").and_then(Value::as_str) {
        // WI 332: apply — defenzívna veta bez meny (brána ju ukáže s menou).
        Some(s) => amount_to_minor(s, scale, None).map_err(|e| sql_err(e.reason))?,
        None => return Err(sql_err("ucety: txn_create vyzaduje amount")),
    };
    conn.execute(
        "INSERT INTO fin_transaction (book_id, tx_id, account_id, date, amount, category_id, \
                payee_id, project_id, note, status, followup, created_at, created_by, version) \
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,1)",
        params![
            op.book_id,
            text_of(op, "tx_id")?,
            account_id,
            text_of(op, "date")?,
            amount,
            opt_text(op, "category_id"),
            opt_text(op, "payee_id"),
            // **WI 265 (F20.3):** väzba na projekt — NULL, ak klient pole
            // neposlal alebo poslal `null` (voliteľná, D-64).
            opt_text(op, "project_id"),
            opt_text(op, "note").unwrap_or_default(),
            opt_text(op, "status").unwrap_or_else(|| "unreconciled".to_string()),
            // F18i rez 1 (WI 60): follow-up údaj. `meta_text` — chýbajúce
            // pole aj prázdny reťazec sú NULL (žiadosť o vymazanie); uložiť
            // `""` by v JSON znamenalo inú hodnotu než `null`.
            meta_text(op, "followup"),
            op.ts,
            op.by,
        ],
    )?;
    // **WI 303 (D-174):** pohyb schváleného výdavku nesie v `data` väzbu
    // `expense_id` — cache-pointer `fin_expense.tx_id` píše **táto
    // aplikácia**, nie `apply_approve`. Dôvod je meraná chyba karty 303:
    // `apply_approve` sa pri replayi rozhodoval podľa politiky v
    // `fin_setting` — a vtedy ju wipe **nemazal**, takže replay čítal
    // konečnú hodnotu; pointer aj pohyb sa stratili. (Od WI 372,
    // rozhodnutie #5799, sa `fin_setting` mažie a rebuild ju stavia z
    // logu, teda aj politika sa replayuje v čase svojej platnosti.) Táto
    // aplikácia politiku nečíta — replay nastaví pointer vždy, keď je
    // pohyb v logu, a živá projekcia zhodne. `version` sa **nebumpuje**:
    // pointer je dôsledok pohybu, nie operácia nad výdavkom (tá už bump
    // má; bump navyše by klientovi ukázal verziu, ktorú log nedokáže
    // vysvetliť — vzor WI 289 `recompute_status_cache`). Klientské
    // `txn_create` s `expense_id` pripúšťa brána len pre `approved`
    // výdavok bez pohybu, preto log nesmie obsahovať dva pohyby na
    // ten istý výdavok.
    if let Some(expense_id) = opt_text(op, "expense_id") {
        // **WI 304 (marker `WI304-ROWCOUNT`):** rows-affected stráž. Dosiaľ
        // sa návratová hodnota `UPDATE`u zahadzovala — ak riadok výdavku v
        // projekcii neexistoval, UPDATE zasiahol 0 riadkov **ticho**: pohyb
        // `fin_transaction` existuje, väzba `fin_expense.tx_id` nie, nič
        // neselže. Kód je **tento istý** `expense_not_found` ako brána
        // (`gate` arm `txn_create`, vyššie) — FE/BE abeceda odmietnutí bola
        // uzavretá na karte 303 (M2) a nové kód by ju znovu otvoril.
        // Stráž platí na **oboch** cestách zámerne: `apply_txn_create` je
        // spoločná živému submitu aj replayu. Log s pohybom pre výdavok,
        // ktorý nikdy nevznikol, je korupcia a rebuild musí zlyhať hlasne
        // (D-37: nikdy ticho) — nie byť potichu uhladený. Kôš (T3) nie je
        // zmazanie: `trashed_on` riadok ponecháva, UPDATE zasiahne 1 riadok
        // a pointer sa nastaví aj pre výdavok v koši.
        let linked = conn.execute(
            "UPDATE fin_expense SET tx_id = ?1 WHERE book_id = ?2 AND expense_id = ?3",
            params![text_of(op, "tx_id")?, op.book_id, expense_id],
        )?;
        if linked == 0 {
            return Err(sql_err(format!(
                "expense_not_found: vydavok {expense_id} nie je v projekcii — pohyb by ostal bez pointeru"
            )));
        }
    }
    // F18d rez 1: riadky splitu patria do tej istej aplikácie ako transakcia
    // — jeden log, jedna projekcia (D-35). Poradie `seq` nesie operácia.
    if super::splits::has_splits(&op.data) {
        // WI 332: apply — defenzívna veta bez meny (brána ju ukáže s menou).
        let rows = super::splits::parse_rows(&op.data, scale, None)
            .map_err(|e| sql_err(e.reason))?;
        super::splits::apply_rows(conn, &op.book_id, &text_of(op, "tx_id")?, &rows)?;
    }
    // WI 263 (F19e-3, #3243): dva riadky `fin_transfer_link` naraz (A→B, B→A)
    // v tej istej aplikácii ako `txn_create` — párová invariant, jeden log,
    // jedna transakcia (D-35/D-37). Nikdy jedna noha bez druhej.
    super::transfer_link::apply_if_linked(conn, op)?;
    Ok(())
}

/// **WI 90 (cross-book prevod):** dve nohy, jedna operácia. Tá istá `fin.op`
/// je appendnutá do **oboch** ledger kanálov (`fin:<zdroj>`, `fin:<cieľ>`) a
/// `rebuild_projection` ju aplikuje z každého z nich — lebo rebuild knihy B
/// číta **len** kanál B a keby noha knihy B nebola v jej kanáli, rebuild by
/// ju stratil.
///
/// Preto `INSERT OR IGNORE` na **oboch** nohách: pri rebuilde knihy A je jej
/// noha zmazaná a vloží sa, noha knihy B už v tabuľke je a preskočí sa (a
/// naopak). Kľúč `fin_transaction` je `(book_id, tx_id)` — dve rôzne UUID sa
/// nezrazia. Tichý ignore by bez stráženia brány bol tichá strata nohy,
/// preto brána kontroluje kolízie vopred (`txn_exists`).
///
/// Znamienko: zdrojová noha je **mínus** (peniaze z účtu von), cieľová
/// **plus** (peniaze dnu). Suma sa prevádza po škále **vlastného** účtu
/// (D-35: i64 najmenšie jednotky, žiadne zaoblenie); bez kurzu je desatinná
/// hodnota invariant, škály sa líšiť môžu (rovnaká mena, deklarované škály
/// rôzne).
///
/// **WI 90 F18 FX (rez 1):** ak operácia nesie `fx_rate`, cieľová noha nie je
/// tá istá hodnota, ale prepočet **kurzom z operácie** — tou istou funkciou
/// `fx_minor_units`, ktorú použila brána. Aplikácia sa preto pri rebuilde ani
/// obnove nemôže rozísť s tým, čo brána povolila, a výsledok je deterministický
/// (kurz je v operácii, nie v tabuľke, ktorá sa môže zmeniť).
/// Mierka, ktorú nesie **operácia** (kľúče `scale_from`/`scale_to`, WI 175).
///
/// `None` znamená dve rôzne veci, ktoré aplikácia nesmie zamieňať: kľúč
/// chýba (historická operácia — padá na účetový lookup, teda na súčasné
/// správanie), alebo je mimo rozsah. Mimo rozsahu sa sem nedostane:
/// `validate_shape` takú operáciu odmietne v Live aj Replay režime, a
/// rukou písaný archív by zomrel na `invalid_archive` skôr, než by sa
/// dostal sem. Defenzívne tu nič nedosadzujeme — rozsah `0..=8` je tá istá
/// konvencia ako `currency_scale` a `as u8` bez kontroly by ticho orezal
/// 300 na 44.
fn op_scale(op: &FinOp, key: &str) -> Option<u8> {
    op.data
        .get(key)
        .and_then(Value::as_i64)
        .filter(|v| (0..=8).contains(v))
        .map(|v| v as u8)
}

/// Meny páru z operácie: `fx_pair` je `ZDROJ/CIEĽ`.
///
/// `validate_shape` strážil tvar `AAA/BBB` v Live **aj** Replay režime a
/// brána navyše overila, že pár je presne `{cur_from}/{cur_to}` oboch
/// účtov (inak 422 `fx_pair_mismatch`). Pár sa teda nemôže rozísť s
/// účtom — a pri obnove knihy, v ktorej zdrojový účet nie je, je jediný
/// zdroj menu, ktorý operácia má (WI 175).
fn fx_pair_currencies(op: &FinOp) -> Option<(&str, &str)> {
    op.data
        .get("fx_pair")
        .and_then(Value::as_str)
        .and_then(|p| p.split_once('/'))
}

fn apply_txn_transfer(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let acc_from = text_of(op, "account_id")?;
    let to_book = text_of(op, "to_book_id")?;
    let acc_to = text_of(op, "to_account_id")?;
    // **WI 175 (rozhodnutie 1966 na karte):** mierky oboch nôh uprednostňujeme
    // z operácie; historické operácie bez kľúčov padajú na účetový lookup,
    // teda presne na súčasné správanie. Mierka účtu je nemenná (D-35), takže
    // sa hodnoty nemôžu rozísť — preferencia hovorí, *odkiaľ* sa číta, nie
    // *čo* sa dosadí.
    let scale_from_op = op_scale(op, "scale_from");
    let scale_to_op = op_scale(op, "scale_to");
    // **Čo patrí do tejto databázy, rozhoduje účet, nie mierka:** rebuild aj
    // obnova čítajú kanál jednej knihy. Archív A neobsahuje účet B (a archív
    // B neobsahuje účet A — zrkadlená operácia má top-level `book_id`
    // zdrojovej knihy). Noha, ktorej účet tu nie je, sa sem nepíše: patrí do
    // druhej knihy a tá si ju rebuilduje sama. Bez tohto pravidla by obnova
    // knihy B niesla fantómovú zdrojovú nohu a jej kontrolný súčet by sa
    // nezhodoval s live. (Doteraz tu platila povinná mierka zdroja, čo bolo
    // v praxi tá istá skúška — účet bez mierky v tejto databáze nie je.)
    let acct_from = account_scale_opt(conn, &op.book_id, &acc_from)?;
    // **Cieľový účet tu nemusí byť:** rebuild a obnova čítajú kanál jednej
    // knihy, archív A neobsahuje účet B. Noha B sa sem nevynucuje — patrí
    // do B a B si ju rebuilduje zo svojho kanála. (Bez tohto by záloha
    // knihy s cross-book prevodom bola neobnoviteľná.)
    let acct_to = account_scale_opt(conn, &to_book, &acc_to)?;
    let amount = op
        .data
        .get("amount")
        .and_then(Value::as_str)
        .ok_or_else(|| sql_err("ucety: txn_transfer vyzaduje amount"))?;
    let note = opt_text(op, "note").unwrap_or_default();
    let status = opt_text(op, "status").unwrap_or_else(|| "unreconciled".to_string());
    let date = text_of(op, "date")?;

    // Zdrojová noha: z účtu von.
    if let Some(scale_from_acct) = acct_from {
        let scale_from = scale_from_op.unwrap_or(scale_from_acct);
        // WI 332: apply — defenzívna veta bez meny (brána ju ukáže s menou).
        let minor_from = amount_to_minor(amount, scale_from, None).map_err(|e| sql_err(e.reason))?;
        // Znamienko zdrojovej nohy cez `checked_neg`: brána pripúšťa minor len v
        // `[-i64::MAX, i64::MAX]` (`check_amount_scale`), ale aplikácia beží aj
        // pri rebuildoch bez brány — paniku v debug buildu nechceme, nech je
        // ktokoľvek pošle čo.
        let out_from = minor_from
            .checked_neg()
            .ok_or_else(|| sql_err("ucety: txn_transfer: suma je mimo rozsah i64"))?;
        conn.execute(
            "INSERT OR IGNORE INTO fin_transaction (book_id, tx_id, account_id, date, amount, \
                    category_id, payee_id, note, status, created_at, created_by, version) \
             VALUES (?1,?2,?3,?4,?5,NULL,NULL,?6,?7,?8,?9,1)",
            params![
                op.book_id,
                text_of(op, "tx_id_from")?,
                acc_from,
                date,
                out_from,
                note,
                status,
                op.ts,
                op.by,
            ],
        )?;
    }
    // **Cieľová noha: do účtu dnu.** Existuje len vtedy, keď cieľový účet
    // poznáme (vid `account_scale_opt`). Práve tu je rozdiel medzi
    // „operácia nie je v tejto knihe dokončená“ a „druhá noha patrí inde“:
    // v tejto knihe je noha A vždy zapísaná, B sa rebuilduje sama.
    let Some(scale_to_acct) = acct_to else {
        // **Cieľová noha tu nie je** (archív A neobsahuje účet B): nevynucuje
        // sa — patrí do B a B si ju rebuilduje zo svojho kanála. **WI 443:**
        // väzbový riadok cieľovej nohy sa nepíše tiež — väzbu píšeme len pre
        // nohu, ktorá v tejto DB skutočne stojí (inak fantómová väzba a
        // nezhodný súčet). Zdrojová noha aj jej väzbový riadok ostávajú.
        return apply_transfer_link(conn, op, acct_from.is_some(), false);
    };
    let scale_to = scale_to_op.unwrap_or(scale_to_acct);
    // **WI 90 F18 FX (rez 1):** s kurzom v operácii nie je cieľová noha tá
    // istá hodnota, ale prepočet tou istou funkciou ako v bráne.
    let minor_to = match op.data.get("fx_rate").and_then(Value::as_str) {
        // WI 332: apply bez kurza — defenzívna veta bez meny (s kurzom ide
        // cez `fx_minor_units`, ktoré menu zdroja pozná a veta ju ukazuje).
        None => amount_to_minor(amount, scale_to, None).map_err(|e| sql_err(e.reason))?,
        Some(rate) => {
            // **WI 175 — samostatne obnoviteľná noha:** pri obnove knihy B
            // zdrojový účet v tejto databáze nie je, ale operácia nesie
            // mierku zdroja aj pár mien. Bez kľúča `scale_from` sa suma
            // cieľa deterministicky vypočítať nedá (`fx_pair` nesie meny,
            // nie mierky) a D-35 zakazuje v apply čítať knižnú tabuľku
            // mien — preto hlasná chyba, nie tichá predvoľba.
            let scale_from = scale_from_op.or(acct_from).ok_or_else(|| {
                sql_err(
                    "ucety: txn_transfer: chýba zdrojová mierka — operácia nesie fx_rate, ale \
                     ani kľúč scale_from, ani zdrojový účet nie je v tejto databáze",
                )
            })?;
            let pair = fx_pair_currencies(op);
            // `account_currency` je bránový helper (`ModuleOpError`); aplikácia
            // vracia `StoreError`, preto sa chyba premenuje — nie `?` priamo.
            let cur_from = match account_currency(conn, &op.book_id, &acc_from)
                .map_err(|e| sql_err(e.reason))?
            {
                Some(c) => c,
                // Účet TU JE, len nemá menu: presne staršia chyba.
                None if acct_from.is_some() => {
                    return Err(sql_err("ucety: txn_transfer: zdrojový účet nemá menu"));
                }
                // Účet tu nie je (obnova druhej knihy): menu berieme z páru,
                // ktorý operácia nesie a brána overila.
                None => pair
                    .map(|(f, _t)| f.to_string())
                    .ok_or_else(|| sql_err("ucety: txn_transfer: zdrojový účet nemá menu"))?,
            };
            let cur_to = account_currency(conn, &to_book, &acc_to)
                .map_err(|e| sql_err(e.reason))?
                .ok_or_else(|| sql_err("ucety: txn_transfer: cieľový účet nemá menu"))?;
            fx_minor_units(amount, scale_from, &cur_from, rate, &cur_to, scale_to)
                .map_err(|e| sql_err(e.reason))?
        }
    };
    conn.execute(
        "INSERT OR IGNORE INTO fin_transaction (book_id, tx_id, account_id, date, amount, \
                category_id, payee_id, note, status, created_at, created_by, version) \
         VALUES (?1,?2,?3,?4,?5,NULL,NULL,?6,?7,?8,?9,1)",
        params![
            to_book,
            text_of(op, "tx_id_to")?,
            acc_to,
            date,
            minor_to,
            note,
            status,
            op.ts,
            op.by,
        ],
    )?;
    // **WI 443:** väzba oboch nôh — tou istou write-cestou ako
    // `txn_create` + `transfer_link` (jediný `INSERT` v
    // `transfer_link::apply_link_leg`, pozri `apply_transfer_link`).
    apply_transfer_link(conn, op, acct_from.is_some(), true)
}

/// **WI 443 (záväzné rozhodnutie riaditeľa na karte):** `txn_transfer`
/// píše väzbu oboch nôh do `fin_transfer_link` **tou istou write-cestou**
/// ako `txn_create` + `transfer_link` — jediný `INSERT` žije v
/// `transfer_link::apply_link_leg`; žiadna druhá implementácia invariantu.
///
/// **Pod akou knihou stojí riadok:** PK je `(book_id, tx_id)` a čítania
/// filtrujú `t.book_id = ?1`, takže riadok patrí pod knihu **svojej
/// nohy** — zdrojová noha pod `op.book_id`, cieľová pod `to_book_id`.
/// Cross-book prevod má nohy v dvoch knihách, preto pár leží v dvoch
/// knihách, nie v jednej.
///
/// **Z čoho sa derivuje `link_id`:** zo zdrojovej knihy `op.book_id`.
/// `submit_transfer` appenduje tú istú `fin.op` do oboch ledger kanálov a
/// top-level `book_id` je v **oboch** ZDROJOVÁ kniha
/// (`rest_accounts::submit_transfer`), preto rebuild A aj rebuild B
/// derivovali tú istú identitu — hoci každý kanál píše len riadok svojej
/// nohy. Derivácia z `to_book_id` by dala dvom knihám dva rôzne `link_id`
/// a pár by nikdy nevznikol. Meria test
/// `wi443_link_id_prevodu_sedi_v_oboch_knihach_rebuild_a_rebuild_b`.
///
/// **Fantómová väzba zakázaná:** riadok píšeme len pre nohu, ktorej účet
/// je v tejto databáze — tá istá skúška ako na nohách (`account_scale_opt`
/// → `None` → noha sa nepíše). Archív A neobsahuje účet B: keby obnovené
/// A napísalo riadok cieľovej nohy pod `to_book`, B by mal väzbu, ktorú
/// jeho rebuild nevyprodukoval, a kontrolný súčet by sedel len náhodou.
fn apply_transfer_link(
    conn: &Connection,
    op: &FinOp,
    leg_from_here: bool,
    leg_to_here: bool,
) -> Result<(), StoreError> {
    if !leg_from_here && !leg_to_here {
        return Ok(());
    }
    let tx_from = text_of(op, "tx_id_from")?;
    let tx_to = text_of(op, "tx_id_to")?;
    let link = super::transfer_link::link_id(&op.book_id, &tx_from, &tx_to);
    if leg_from_here {
        super::transfer_link::apply_link_leg(
            conn,
            &op.book_id,
            &tx_from,
            &link,
            &tx_to,
            op.ts,
            &op.by,
        )?;
    }
    if leg_to_here {
        let to_book = text_of(op, "to_book_id")?;
        super::transfer_link::apply_link_leg(
            conn,
            &to_book,
            &tx_to,
            &link,
            &tx_from,
            op.ts,
            &op.by,
        )?;
    }
    Ok(())
}

fn apply_txn_update(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let tx_id = text_of(op, "tx_id")?;
    let scale = conn
        .query_row(
            "SELECT a.currency_scale FROM fin_transaction t \
             JOIN fin_account a ON a.book_id = t.book_id AND a.account_id = t.account_id \
             WHERE t.book_id = ?1 AND t.tx_id = ?2",
            params![op.book_id, tx_id],
            |r| Ok(r.get::<_, i64>(0)? as u8),
        )
        .map_err(|e| sql_err(format!("ucety: skala účtu transakcie: {e}")))?;
    let mut sets: Vec<String> = Vec::new();
    let mut vals: Vec<Bind> = Vec::new();
    if let Some(d) = opt_text(op, "date") {
        sets.push("date = ?".into());
        vals.push(bind_text(d));
    }
    if let Some(s) = opt_text(op, "status") {
        sets.push("status = ?".into());
        vals.push(bind_text(s));
    }
    if op.data.get("category_id").is_some() {
        sets.push("category_id = ?".into());
        vals.push(match opt_text(op, "category_id") {
            Some(v) => bind_text(v),
            None => Bind::Null,
        });
    }
    if op.data.get("payee_id").is_some() {
        sets.push("payee_id = ?".into());
        vals.push(match opt_text(op, "payee_id") {
            Some(v) => bind_text(v),
            None => Bind::Null,
        });
    }
    // **WI 265 (F20.3):** väzba na projekt — nastaviť aj vymazať (`null`),
    // presne ako `category_id`/`payee_id` (D-64: absencia nie je vymazanie).
    if op.data.get("project_id").is_some() {
        sets.push("project_id = ?".into());
        vals.push(match opt_text(op, "project_id") {
            Some(v) => bind_text(v),
            None => Bind::Null,
        });
    }
    if op.data.get("note").is_some() {
        sets.push("note = ?".into());
        vals.push(bind_text(opt_text(op, "note").unwrap_or_default()));
    }
    // F18i rez 1 (WI 60): follow-up. Rozlišujeme tri stavy presne ako pri
    // `payee_id` (D-64: absencia nie je vymazanie) — pole **neprišlo** =
    // nemeníme, pole prišlo ako reťazec = prepíš, pole prišlo ako `null`
    // alebo ako prázdny reťazec (žiadosť o vymazanie, `meta_text`) = NULL.
    if op.data.get("followup").is_some() {
        sets.push("followup = ?".into());
        vals.push(match meta_text(op, "followup") {
            Some(v) => bind_text(v),
            None => Bind::Null,
        });
    }
    if let Some(a) = op.data.get("amount").and_then(Value::as_str) {
        sets.push("amount = ?".into());
        vals.push(bind_int(
            // WI 332: apply — defenzívna veta bez meny (brána ju ukáže s menou).
            amount_to_minor(a, scale, None).map_err(|e| sql_err(e.reason))?,
        ));
    }
    // F18d rez 1: `splits` je zmena ako každá iná — mení obsah transakcie,
    // takže aj bez iných položí **zvyšuje verziu** (optimistická konkurencia
    // musí vidieť nový stav). Prázdna operácia bez splitov ostáva no-op.
    let has_splits = super::splits::has_splits(&op.data);
    if sets.is_empty() && !has_splits {
        return Ok(());
    }
    if sets.is_empty() {
        conn.execute(
            "UPDATE fin_transaction SET version = version + 1 WHERE book_id = ?1 AND tx_id = ?2",
            params![op.book_id, tx_id],
        )?;
    } else {
        let sql = format!(
            "UPDATE fin_transaction SET {}, version = version + 1 WHERE book_id = ? AND tx_id = ?",
            sets.join(", ")
        );
        vals.push(bind_text(op.book_id.clone()));
        vals.push(bind_text(tx_id.clone()));
        let mut stmt = conn.prepare_cached(&sql).map_err(|e| sql_err(e.to_string()))?;
        stmt.execute(bind_refs(&vals).as_slice())?;
    }
    if has_splits {
        // WI 332: apply — defenzívna veta bez meny (brána ju ukáže s menou).
        let rows = super::splits::parse_rows(&op.data, scale, None)
            .map_err(|e| sql_err(e.reason))?;
        super::splits::apply_rows(conn, &op.book_id, &tx_id, &rows)?;
    }
    Ok(())
}

/// **F18i rez 1 (WI 60): hromadné odsúhlasenie** (doc 1018 §2.9). Nastaví
/// `status` na každej transakcii zoznamu a **každej zvýši verziu** —
/// optimistická konkurencia musí vidieť, že sa stav menil, inak by dva
/// pohľady na tú istú položku tvrdili tú istú verziu s rôznym obsahom.
///
/// Predikát `trashed_on IS NULL` **nie je obrana proti preteku** — ten už
/// zariadila brána (`txn_not_found` pre položku v koši). Je to obrana proti
/// druhej triede chyby: keby sa táto operácia raz dostala na cestu bez
/// brány (replay archívu, budúci hromadný REST rez), nesmie ticho prepísať
/// stav položky, ktorá je v koši. Koš je stav, nie filter na čítanie.
///
/// `followup` sa tu **nemení**: operácia odsúhlasuje, nedeklaruje follow-up
/// údaj. Absencia pole nie je vymazanie (D-64) — stĺpec prepisuje len
/// `txn_create`/`txn_update`, ktoré ho majú vo svojom zozname kľúčov.
fn apply_txn_reconcile(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let status = text_of(op, "status")?;
    let ids = reconcile_ids(&op.data).map_err(|e| sql_err(e.reason))?;
    for tx in &ids {
        conn.execute(
            "UPDATE fin_transaction SET status = ?1, version = version + 1 \
             WHERE book_id = ?2 AND tx_id = ?3 AND trashed_on IS NULL",
            params![status, op.book_id, tx],
        )?;
    }
    Ok(())
}

/// **Mäzké zmazanie:** transakcia ostáva v tabuľke a v logu, len dostane
/// `trashed_on`. Bez toho by rebuild z logu dal inú projekciu ako živý stav
/// po zmazaní (D-35) a kontrolný súčet by sa nezhodoval.
///
/// Tri stavy, žiadna `now()`:
/// - `trashed_on` = reťazec → koš od tohto dňa,
/// - `trashed_on` = `null` → z koša von,
/// - pole **chýba** → `trashed_on = date`, teda deň, ku ktorému sa položka
///   vzťahuje. Je to referencia na stĺpec, nie na čas operácie — preto je
///   replay identický a kontrolný súčet sa nerojídi.
fn apply_txn_delete(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let tx_id = text_of(op, "tx_id")?;
    match op.data.get("trashed_on") {
        Some(Value::String(s)) => {
            conn.execute(
                "UPDATE fin_transaction SET trashed_on = ?1, version = version + 1 \
                 WHERE book_id = ?2 AND tx_id = ?3",
                params![s.as_str(), op.book_id, tx_id],
            )?;
        }
        Some(Value::Null) => {
            conn.execute(
                "UPDATE fin_transaction SET trashed_on = NULL, version = version + 1 \
                 WHERE book_id = ?1 AND tx_id = ?2",
                params![op.book_id, tx_id],
            )?;
        }
        None => {
            conn.execute(
                "UPDATE fin_transaction SET trashed_on = date, version = version + 1 \
                 WHERE book_id = ?1 AND tx_id = ?2",
                params![op.book_id, tx_id],
            )?;
        }
        Some(_) => return Err(sql_err("ucety: trashed_on musi byt datum alebo null")),
    }
    // **WI 263 (F19e-3, M2 #3243):** unlink = unlink **páru**, nie nohy —
    // keď noha mieri do koša, oba riadky `fin_transfer_link` dostanú
    // `trashed_on` naraz (D-09, žiadny hard DELETE). **WI 443:** pár môže
    // stáť v dvoch knihách (cross-book `txn_transfer`) — `trash_pair_for_tx`
    // sadá `trashed_on` po oboch riadkoch bez filtra `book_id`. Návrat z
    // koša (`trashed_on: null`) obnovuje pár **inverzne** — oba riadky bez
    // `trashed_on` naraz, bez nového viazania (PK drží slot, `link_id` je
    // ten istý). Pôvodné #3243 („návrat väzbu neobnovuje“) karta WI 443
    // mení: kompenzácia importu (`mmex_import::apply_undo`, arm
    // `txn_delete`) pár obnovuje inverzne už od WI 263 a živá košová cesta
    // musela držať tú istú inverziu — inak by `txn_delete` + `restore`
    // zanechal väzbu v koši navždy bez operácie, ktorá by ju vedela
    // vrátiť. Test: `wi443_kos_a_obnova_prevodu_sadia_na_oboch_nohach`.
    match op.data.get("trashed_on") {
        Some(Value::String(s)) => {
            super::transfer_link::trash_pair_for_tx(conn, &op.book_id, &tx_id, s)?;
        }
        Some(Value::Null) => {
            super::transfer_link::untrash_pair_for_tx(conn, &op.book_id, &tx_id)?;
        }
        None => {
            let when: Option<String> = conn
                .query_row(
                    "SELECT date FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
                    params![op.book_id, tx_id],
                    |r| r.get::<_, String>(0),
                )
                .optional()?;
            if let Some(when) = when {
                super::transfer_link::trash_pair_for_tx(conn, &op.book_id, &tx_id, &when)?;
            }
        }
        // iný tvar už odmietol prvý `match` tejto funkcie (hlasná chyba)
        Some(_) => {}
    }
    Ok(())
}

/// **Jediná definícia zostatku** (D-35): počiatočný základ + pohyby k dátumu.
/// REST aj WS volajú túto funkciu; keby ju každá cesta počítala sama,
/// dostali by sme dve čísla pre ten istý účet a žiadny test by to nemusel
/// chytiť (presne túto chybu priniesol prvý rez REST).
///
/// Bez základu = [`Basis::All`]. Karta MYHSN-78 pridáva odsúhlasený zostatok,
/// preto je tu [`balance_total_on`]; staré volanie ostáva a správa sa presne
/// ako doteraz — aditívne, nie zmena.
pub fn balance_total(
    conn: &Connection,
    book_id: &str,
    account_id: &str,
    as_of: &str,
) -> Result<i64, StoreError> {
    balance_total_on(conn, book_id, account_id, as_of, Basis::All)
}

/// Rovnaká jediná definícia, len s čítacím základom. Počiatočný zostatok
/// sa **nepočíta znova** podľa základu: patrí k účtu, nie k transakciám,
/// a doména (`finance::balances`) ho tiež drží mimo pohľadu na pohyby.
pub fn balance_total_on(
    conn: &Connection,
    book_id: &str,
    account_id: &str,
    as_of: &str,
    basis: Basis,
) -> Result<i64, StoreError> {
    let initial: i64 = conn
        .query_row(
            "SELECT initial_balance FROM fin_account WHERE book_id = ?1 AND account_id = ?2",
            params![book_id, account_id],
            |r| r.get::<_, i64>(0),
        )
        .map_err(|e| sql_err(e.to_string()))?;
    let moved: Option<i64> = conn
        .query_row(
            &balance_sql(basis),
            params![book_id, account_id, as_of],
            |r| r.get::<_, Option<i64>>(0),
        )
        .map_err(|e| sql_err(e.to_string()))?;
    Ok(initial + moved.unwrap_or(0))
}

// --- kontrolný súčet ------------------------------------------------------

/// Príspevok nových tabuliek do `book_checksum`. Radenie je **definované tu**
/// a musí zostať stabilné: kontrolný súčet je porovnateľný medzi živou
/// projekciou a rebuildom len vtedy, ak je poradie riadkov deterministické.
/// `feed` je uzatvorené otcovi: on sám viaže `book_id` do `?1` a spracúva
/// NULL ako `~`. Preto tu `book_id` nie je parameter — keby bol, lákal by k
/// vlastnému dotazu a definícia súčtu by sa rozšla.
pub fn checksum_feed(
    feed: &mut dyn FnMut(&str, &str, usize) -> Result<(), StoreError>,
) -> Result<(), StoreError> {
    feed(
        "fin_account",
        "SELECT account_id, name, type, status, currency, currency_scale, initial_balance, \
                parent_id, credit_limit, lock_from, closed_on, trashed_on, position, \
                created_at, created_by, version, favorite, icon, account_number, initial_date \
         FROM fin_account WHERE book_id = ?1 ORDER BY account_id",
        20,
    )?;
    // F18i rez 1 (WI 60): `followup` je obsah položky — súčet, ktorý o ňom
    // nič netvrdí, by bol rovnaký pre knihu s follow-up aj bez neho a rebuild
    // by po rebuild-e tvrdil správnu hodnotu aj pre knihu s inými follow-up
    // údajmi. Stĺpec je na **konci** zoznamu (fyzické poradie po
    // `ADD COLUMN`), ale poradie feedu je definícia súčtu sama o sebe:
    // živá projekcia aj rebuild čítajú tento istý reťazec. Pribudnutie
    // stĺpca mení definíciu → bump `FIN_PROJECTION_VERSION` 10 → 11.
    feed(
        "fin_transaction",
        "SELECT tx_id, account_id, date, amount, category_id, payee_id, note, status, \
                trashed_on, created_at, created_by, version, followup \
         FROM fin_transaction WHERE book_id = ?1 ORDER BY tx_id",
        13,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Map};

    /// Minimálna platná `data` pre `txn_create` (update=false) / `txn_update`.
    fn txn_base(update: bool) -> Value {
        let mut m = Map::new();
        m.insert("tx_id".into(), json!("11111111-1111-4111-8111-111111111111"));
        if !update {
            m.insert(
                "account_id".into(),
                json!("22222222-2222-4222-8222-222222222222"),
            );
        }
        m.insert("date".into(), json!("2026-01-05"));
        m.insert("amount".into(), json!("10.00"));
        Value::Object(m)
    }

    /// **WI 149 × D-82:** tvarová brána nesmie odmietnuť kľúče, ktoré archív
    /// pripúšťa v `data` (`ATTACHMENT_REF_KEYS`). Kľúč, ktorý uzol sám do
    /// logu napíše a pri obnove prehrá, nesmie na `validate_shape` padnúť —
    /// inak uzol odmietne archív, ktorý vytvoril. `finance_backup_f18p` to
    /// chytá cez celý replay; tento test drží pravidlo priamo, aby drift
    /// dvoch zoznamov netajil až do obnovy.
    #[test]
    fn tvar_txn_pripusta_kluce_priloh_z_archivu() {
        let media = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let keys = crate::modules::finance_backup::ATTACHMENT_REF_KEYS;
        assert!(!keys.is_empty(), "inventár príloh je prázdny — test by nič neoveril");
        for op in ["txn_create", "txn_update"] {
            for key in keys {
                for hodnota in [json!(media), json!([media])] {
                    let mut data = txn_base(op == "txn_update");
                    data[key] = hodnota;
                    validate_shape(op, &data, ParseMode::Live).unwrap_or_else(|e| {
                        panic!("{op} musí pripustiť kľúč prílohy {key} (D-82): {}", e.reason)
                    });
                }
            }
        }
    }

    /// **WI 149:** na druhej strane preklep padne — kľúč, ktorý nie je v
    /// zozname ani v inventári, musí dostať `unknown_field`.
    ///
    /// `ParseMode::Live` nie je formálnosť: od WI 170 platí táto stráž len v
    /// živom režime. Test v Replay režime by nič neoveril (neznámy kľúč sa
    /// tam ignoruje zámerne — rozhodnutie riaditeľa #1788).
    #[test]
    fn tvar_txn_odmieta_preklep_v_kluci() {
        let mut data = txn_base(false);
        data["amounte"] = json!("99.00");
        let e = validate_shape("txn_create", &data, ParseMode::Live)
            .unwrap_err()
            .reason;
        assert!(e.starts_with("unknown_field: kľúč „amounte“"), "{e}");
    }

    /// **WI 175 (nález pri testovaní, D-35):** doplnenie desatinných miest
    /// patrí **napravo**. `1.500` pri mierke 5 je 150 000 najmenších
    /// jednotiek, nie 100 500 — presne tým sa aplikácia cieľovej nohy
    /// cross-book prevodu rozchádzala s bránou, ktorá dopĺňa
    /// `{:0<width$}` (teda správne). Živá cesta to neodhalí, lebo
    /// `check_amount_canonical` (D-75) nepustí sumu s kratšou desatinnou
    /// časťou; pustená je len v aplikácii, kde sa líšia mierky dvoch účtov
    /// tej istej meny.
    #[test]
    fn amount_to_minor_doplna_nuly_napravo() {
        let cases: [(&str, u8, i64); 7] = [
            ("1.500", 5, 150_000),
            ("1.5", 2, 150),
            ("0.5", 2, 50),
            ("10.05", 2, 1_005),
            ("100", 0, 100),
            ("-1.5", 3, -1_500),
            ("1000", 8, 100_000_000_000),
        ];
        for (text, scale, expected) in cases {
            let got = amount_to_minor(text, scale, None)
                .unwrap_or_else(|e| panic!("'{text}' @ {scale}: {}", e.reason));
            assert_eq!(got, expected, "'{text}' @ {scale}");
        }
        // viac desatinných miest než škála zostáva chyba — zaokrúhľovanie
        // sem nepatrí (D-35) a nijaká oprava doplnenia to nesmie povoliť.
        let e = amount_to_minor("1.55", 1, None).unwrap_err().reason;
        assert!(e.starts_with("currency_scale:"), "{e}");
    }

    /// **WI 433 — regres: tichá nula.** Vetva doplnenia cifier rozlišovala
    /// jeden prípad („prázdny reťazec po orezaní núl" → 0, čo je legitímne
    /// pre `"0.00"`), ale `unwrap_or(0i128)` zachytáva aj **druhý** prípad,
    /// ktorý je opačný: `parse::<i128>()` zlyhá na reťazci, ktorý do `i128`
    /// nevojde. `i128::MAX` má 39 cifer (`170141183460469231731687303715884105727`),
    /// takže 40-ciferná suma sa neparsuje → `v = 0` → `i64::try_from(0)`
    /// prejde → funkcia vráti **`Ok(0)`** a uzol uloží nulu tam, kam klient
    /// poslal 1e40.
    ///
    /// Test je napísaný **pred** opravou a na baze `77e35d7` zlyhá — to je
    /// jeho pointa. Na **texte** vety sa WI 433 ničom nezmienia: error musí
    /// zostať textovo totožný so znením na maine, lebo presne ten text pinuje
    /// mapovanie 422 `rejected` (riadok splitu) a fixtúra
    /// `contracts/finance/error_rejected_split_overflow.json` (byte-exact,
    /// bez hlavičky). Kód `amount_overflow` v `REJECT_CODES` **nie je** a
    /// karta ho nesmie pridať — OTÁZKA 716 je otvorená u riaditeľa.
    #[test]
    fn amount_to_minor_suma_s_40_ciframi_nevrati_tichu_nulu() {
        let amount = "1000000000000000000000000000000000000000.00";
        assert_eq!(
            amount.split_once('.').unwrap().0.len(),
            40,
            "premise: vstup musí mať 40 cifer pred bodkou, inak test nemeria pretečenie parsera"
        );
        match amount_to_minor(amount, 2, Some("EUR")) {
            Ok(v) => panic!(
                "suma s 40 ciframi vrátila Ok({v}) — tichá nula; očakávaný je error"
            ),
            Err(e) => assert_eq!(
                e.reason,
                overflow_veta("1000000000000000000000000000000000000000,00 EUR"),
                "text vety musí zostať zhodný s mainom (pinované mapovanie 422 `rejected`)"
            ),
        }
    }

    /// **WI 433 — hranica, nie odhad:** `i64::MAX` minor units je
    /// `9223372036854775807`, pri mierke 2 je to `92233720368547758.07`.
    /// Samotná hranica MUSÍ prejsť — inak by oprava zamietla sumu, ktorú
    /// doména zvláda (zmena kontraktného správania pre legítimnu sumu).
    #[test]
    fn amount_to_minor_hranica_i64_pri_mierke_2_prejde() {
        let got = amount_to_minor("92233720368547758.07", 2, Some("EUR"))
            .expect("i64::MAX minor units je ešte platná suma");
        assert_eq!(got, i64::MAX, "hranica pri mierke 2 je presne i64::MAX");
    }

    /// **WI 433 — tesne nad hranicou + textová identita oboch vetiev.**
    /// O cent vyššie je `i64::MAX + 1`. Obe pretečenie vetvy (zlyhanie
    /// `parse::<i128>` aj `i64::try_from`) musia hovoriť **tým istým textom**
    /// a ten musí byť **zhodný so znením na maine** — žiadna menovitá
    /// hlavička. Dôkaz nie je voľný: porovnáva sa priamo s vetou fixtúry
    /// `contracts/finance/error_rejected_split_overflow.json`, ktorú WI 316
    /// stráž drží byte-exact.
    #[test]
    fn amount_to_minor_cent_nad_hranicou_i64_ma_toy_isty_text_bez_hlavicky() {
        let e_i64 = amount_to_minor("92233720368547758.08", 2, Some("EUR"))
            .expect_err("i64::MAX + 1 nesmie prejsť")
            .reason;
        let e_parse = amount_to_minor("1000000000000000000000000000000000000000.08", 2, Some("EUR"))
            .expect_err("40 cifer sa nezmestí do `i128`")
            .reason;
        // (1) obe vetvy hovoria tou istou vetou — líšia sa len renderovanou sumou
        let tail_i64 = e_i64.rsplit_once('\'').map(|(_, tail)| tail);
        let tail_parse = e_parse.rsplit_once('\'').map(|(_, tail)| tail);
        assert_eq!(
            tail_i64,
            tail_parse,
            "zlyhanie parsera a pretáčanie i64 musia mať ten istý text vety"
        );
        // (2) text je presne znenie mainu / fixtúry — bez hlavičky kódu
        assert_eq!(
            e_i64,
            overflow_veta("92233720368547758,08 EUR"),
            "veta sa nesmie meniť o hlavičku kódu (pinované 422 `rejected` + byte-exact fixtúra)"
        );
        assert!(
            !e_i64.contains(": ") && !e_parse.contains(": "),
            "žiadna menovitá hlavička: {e_i64} / {e_parse}"
        );
    }

    /// **WI 433 — text vety je kontrakt, nie ozdoba.** Fixtúra
    /// `contracts/finance/error_rejected_split_overflow.json` je byte-exact
    /// kópiou obálky uzla (píše ju BE golden test, WI 316) a jej `error` je
    /// presne táto veta. Test viaže implementáciu na kontrakt, aby ju
    /// budúca karta nemohla „len doplniť o hlavičku".
    #[test]
    fn amount_to_minor_overflow_text_sedi_s_fixturovym_kontraktom() {
        let fixtúra = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../contracts/finance/error_rejected_split_overflow.json"
        ))
        .expect("fixtúra existuje (WI 316 ju číta)");
        let v: serde_json::Value = serde_json::from_str(&fixtúra).unwrap();
        assert_eq!(v["code"], "rejected", "kód fixtúry: {fixtúra}");
        let e = amount_to_minor("92233720368547758.08", 2, Some("EUR"))
            .expect_err("riadok splitu nad i64")
            .reason;
        assert_eq!(
            e,
            v["error"].as_str().expect("fixtúra nesie `error`"),
            "veta uzla musí byť zhodná s fixtúrou kontraktu"
        );
    }

    /// Pomocník testov WI 433: znenie vety **presne ako na maine** (WI 332),
    /// napísané tu literálne, aby zmena textu v kóde musela prejsť cez zmenu
    /// tohto literálu — teda cez vedomé rozhodnutie, nie mimochodom.
    fn overflow_veta(rendered: &str) -> String {
        format!("suma '{rendered}' je príliš veľká — presahuje rozsah, ktorý uzol zvládne uložiť")
    }

    /// **WI 433 — to, čo `unwrap_or` oprávnene robil, musí ostať:** nula
    /// po orezaní núl je legitímny výsledok, nie chyba. `"0.00"` a `"-0.00"`
    /// sú kanonické sumy (fixtúry `valid[]`) a obe musia vrátiť 0.
    #[test]
    fn amount_to_minor_nula_po_orezani_ostava_nulou() {
        for text in ["0.00", "-0.00", "0", "0.00000000"] {
            let scale = if text == "0.00000000" { 8 } else { 2 };
            let got = amount_to_minor(text, scale, Some("EUR"))
                .unwrap_or_else(|e| panic!("'{text}' @ {scale} je platná nula: {}", e.reason));
            assert_eq!(got, 0, "'{text}' @ {scale}");
        }
    }

    /// Minimálna platná `data` pre `txn_transfer` (WI 175).
    fn transfer_base() -> Value {
        let mut m = Map::new();
        m.insert(
            "tx_id_from".into(),
            json!("11111111-1111-4111-8111-111111111111"),
        );
        m.insert(
            "tx_id_to".into(),
            json!("22222222-2222-4222-8222-222222222222"),
        );
        m.insert(
            "account_id".into(),
            json!("33333333-3333-4333-8333-333333333333"),
        );
        m.insert(
            "to_book_id".into(),
            json!("44444444-4444-4444-8444-444444444444"),
        );
        m.insert(
            "to_account_id".into(),
            json!("55555555-5555-4555-8555-555555555555"),
        );
        m.insert("date".into(), json!("2026-01-05"));
        m.insert("amount".into(), json!("10.00"));
        Value::Object(m)
    }

    /// **WI 175 (rozhodnutie 1966 na karte):** kľúče `scale_from`/`scale_to`
    /// sú **aditívne** (#1788): v Live aj Replay režime pripustené v rozsahu
    /// `0..=8` (tá istá konvencia ako `currency_scale`), a minulé operácie
    /// bez nich prechádzajú presne ako predtým — v oboch režimoch.
    #[test]
    fn tvar_transfer_pripusta_mierky_v_rozsahu() {
        for mode in [ParseMode::Live, ParseMode::Replay] {
            for (from, to) in [(0, 8), (8, 0), (2, 2), (3, 5)] {
                let mut data = transfer_base();
                data["scale_from"] = json!(from);
                data["scale_to"] = json!(to);
                validate_shape("txn_transfer", &data, mode).unwrap_or_else(|e| {
                    panic!("mierky {from}/{to} musia prejsť ({mode:?}): {}", e.reason)
                });
            }
            // historická operácia bez kľúčov: žiadna zmena správania
            validate_shape("txn_transfer", &transfer_base(), mode)
                .unwrap_or_else(|e| panic!("bez mierok musí prejsť ({mode:?}): {}", e.reason));
            // explicitný `null` je totžné s „kľúč chýba“ (rovnako ako `fx_rate`)
            let mut data = transfer_base();
            data["scale_from"] = json!(null);
            validate_shape("txn_transfer", &data, mode)
                .unwrap_or_else(|e| panic!("scale_from: null musí prejsť: {}", e.reason));
        }
    }

    /// **WI 175:** mierka mimo rozsahu alebo iného typu je hlasná chyba, nie
    /// tiché orezanie (`as u8` by z 300 urobilo 44 a z `2.5` by sa stal
    /// tichý výpadok). Pravidlo beží v Live **aj** Replay — kľúč, ktorý
    /// historické operácie nikdy nesmeli niesť, sa v skutočných logoch
    /// nevyskytuje, a rukou písaný archív s mierkou 300 je poškodený vstup.
    #[test]
    fn tvar_transfer_odmieta_mierku_mimo_rozsahu() {
        for mode in [ParseMode::Live, ParseMode::Replay] {
            for hodnota in [json!(9), json!(-1), json!(300), json!("2"), json!(2.5), json!([2])] {
                for key in ["scale_from", "scale_to"] {
                    let mut data = transfer_base();
                    data[key] = hodnota.clone();
                    let e = validate_shape("txn_transfer", &data, mode)
                        .err()
                        .unwrap_or_else(|| {
                            panic!("{key}={hodnota} musí padnúť ({mode:?})")
                        })
                        .reason;
                    assert!(
                        e.starts_with(&format!("invalid_scale: {key}")),
                        "{key}={hodnota} ({mode:?}): {e}"
                    );
                }
            }
        }
    }

    // ---------------- WI 162 vec 1: stráž na zvyšných operáciách ----------------

    const WI162_ACC: &str = "33333333-3333-4333-8333-333333333333";
    const WI162_TX: &str = "44444444-4444-4444-8444-444444444444";

    /// Minimálna platná `data` pre operácie, ktoré dosiaľ stráž nemali.
    fn account_base(op: &str) -> Value {
        let mut m = Map::new();
        match op {
            "account_create" => {
                m.insert("account_id".into(), json!(WI162_ACC));
                m.insert("name".into(), json!("Beh"));
                m.insert("type".into(), json!("checking"));
                m.insert("currency".into(), json!("EUR"));
            }
            "account_update" | "account_trash" => {
                m.insert("account_id".into(), json!(WI162_ACC));
            }
            "txn_delete" => {
                m.insert("tx_id".into(), json!(WI162_TX));
            }
            other => panic!("neznáma operácia {other} — fixtura by nič neoverila"),
        }
        Value::Object(m)
    }

    /// **WI 162 vec 1:** preklep v kľúči musí padnúť aj na operáciách, ktoré
    /// dosiaľ neznámy kľúč ticho prehliadli.
    ///
    /// **Čo to bolo pred zmenou, nie je metafora:** `{"account_id": …,
    /// "currencyy": "EUR"}` vytvoril účet **bez meny** a odpovedal 201.
    /// `{"account_id": …, "statys": "closed"}` odpovedal 200 a účet zostal
    /// otvorený. Klient dostal potvrdenie o úmysle, ktorý sa nevykonal —
    /// presne tá tichá lživosť, ktorú zakazuje D-64.
    #[test]
    fn tvar_account_operacie_odmietaju_preklep_v_kluci() {
        for (op, key) in [
            ("account_create", "currencyy"),
            ("account_update", "statys"),
            ("account_trash", "acct_id"),
            ("txn_delete", "txidd"),
        ] {
            let mut data = account_base(op);
            data[key] = json!("99.00");
            let e = validate_shape(op, &data, ParseMode::Live)
                .unwrap_err()
                .reason;
            assert!(
                e.starts_with(&format!("unknown_field: kľúč „{key}“")),
                "{op} musí odmietnuť preklep v kľúči {key}, prišlo: {e}"
            );
        }
    }

    /// **WI 162 vec 1:** stráž nesmie odmietnuť nič, čo uzol sám posiela.
    ///
    /// Toto je **poistka proti príliš úzkemu zoznamu**, nie ozdobný test.
    /// Kľúče sú prevzaté z toho, čo REST handler reálne vloží do `data`
    /// (`update_account`, `trash_account`, `restore_txn`) plus to, čo pripúšťa
    /// WS cesta. Keby zoznam vznikol z toho, čo *kontroluje* `validate_shape`,
    /// `parent_id` v ňom nie je — a klient by dostal 422 na kľúči, ktorý mu
    /// REST sám dovolil poslať.
    #[test]
    fn tvar_account_operacie_pripusta_vsetky_kluce_co_cest_posiela() {
        let mut pripusy: Vec<(&str, Vec<(&str, Value)>)> = Vec::new();
        for &k in ACCOUNT_CREATE_KEYS {
            let v = match k {
                "account_id" => json!(WI162_ACC),
                "name" => json!("Beh"),
                "type" => json!("checking"),
                "currency" => json!("EUR"),
                "currency_scale" => json!(2),
                "initial_balance" => json!("10.00"),
                "parent_id" => json!(WI162_TX),
                "credit_limit" => json!("100.00"),
                "position" => json!(1),
                "favorite" => json!(true),
                "icon" => json!("house"),
                "account_number" => json!("SK12 3456"),
                "initial_date" => json!("2026-01-01"),
                // **WI 300 (G5e, #3809):** identita importnej dávky —
                // posiela ju write-knižnica `mmex_import::import_mmb`.
                "batch_id" => json!("0e6f1f2c-3a4b-4c5d-8e9f-0a1b2c3d4e5f"),
                other => panic!("v zozname ACCOUNT_CREATE_KEYS je kľúč {other} bez hodnoty"),
            };
            pripusy.push(("account_create", vec![(k, v)]));
        }
        for &k in ACCOUNT_UPDATE_KEYS {
            let v = match k {
                "account_id" => json!(WI162_ACC),
                "name" => json!("Beh"),
                "status" => json!("closed"),
                "credit_limit" => json!("100.00"),
                "lock_from" => json!("2026-01-01"),
                "closed_on" => json!("2026-02-01"),
                "parent_id" => json!(WI162_TX),
                "position" => json!(1),
                "initial_date" => json!("2026-01-01"),
                "favorite" => json!(true),
                "icon" => json!("house"),
                "account_number" => json!("SK12 3456"),
                "type" => json!("checking"),
                "expected_version" => json!(3),
                other => panic!("v zozname ACCOUNT_UPDATE_KEYS je kľúč {other} bez hodnoty"),
            };
            pripusy.push(("account_update", vec![(k, v)]));
        }
        for &k in ACCOUNT_TRASH_KEYS {
            let v = match k {
                "account_id" => json!(WI162_ACC),
                "trashed_on" => json!("2026-03-03"),
                "expected_version" => json!(3),
                // **WI 300 (G5e, #3809):** identita importnej dávky.
                "batch_id" => json!("0e6f1f2c-3a4b-4c5d-8e9f-0a1b2c3d4e5f"),
                other => panic!("v zozname ACCOUNT_TRASH_KEYS je kľúč {other} bez hodnoty"),
            };
            pripusy.push(("account_trash", vec![(k, v)]));
        }
        for &k in TXN_DELETE_KEYS {
            let v = match k {
                "tx_id" => json!(WI162_TX),
                // `null` je obnova, nie kôš — brána to musí pustiť
                "trashed_on" => Value::Null,
                "expected_version" => json!(3),
                // **WI 300 (G5e, #3809):** identita importnej dávky.
                "batch_id" => json!("0e6f1f2c-3a4b-4c5d-8e9f-0a1b2c3d4e5f"),
                other => panic!("v zozname TXN_DELETE_KEYS je kľúč {other} bez hodnoty"),
            };
            pripusy.push(("txn_delete", vec![(k, v)]));
        }

        for (op, pairs) in pripusy {
            let mut data = account_base(op);
            for (k, v) in pairs {
                data[k] = v;
            }
            validate_shape(op, &data, ParseMode::Live).unwrap_or_else(|e| {
                panic!("{op} musí pripustiť kľúč, ktorý posiela vlastná cesta: {}", e.reason)
            });
        }
    }

    /// **WI 162 vec 1 × rozhodnutie #1788:** stráž platí **len** na živej
    /// ceste. V `ParseMode::Replay` sa neznámy kľúč ignoruje — log aj archív
    /// musia prijať všetko, čo bolo kedykoľvek prijaté živou cestou.
    ///
    /// Test nie je redundancia s `reject_unknown_keys`: drží pravidlo na
    /// **každej** vetve, ktorú táto zmena sprísnila. Presne takto (len na
    /// `txn_update`) sa pri !78 zistilo, že sprísnenie bez tohto testu
    /// rozbitie archivov.
    #[test]
    fn tvar_account_straz_neplati_na_replay() {
        for op in [
            "account_create",
            "account_update",
            "account_trash",
            "txn_delete",
        ] {
            let mut data = account_base(op);
            data["kluč_z_rocne_2024"] = json!("historická hodnota");
            validate_shape(op, &data, ParseMode::Replay).unwrap_or_else(|e| {
                panic!(
                    "{op} MUSÍ v Replay prijať neznámy kľúč (#1788): {}",
                    e.reason
                )
            });
        }
    }

    /// **WI 162 vec 1:** `expected_version` je povolený len tam, kde ho brána
    /// naozaj vynucuje. `account_create` nemá ktorú verziu porovnávať
    /// (`ensure_version` sa pri nej nevolá) — povoliť kľúč a ignorovať ho by
    /// bola tá istá tichá lživosť, ktorú #1730 opravilo pri `txn_update`.
    #[test]
    fn tvar_expected_version_patri_len_operaciam_co_verziu_vynucuju() {
        let mut data = account_base("account_create");
        data["expected_version"] = json!(3);
        let e = validate_shape("account_create", &data, ParseMode::Live)
            .unwrap_err()
            .reason;
        assert!(
            e.starts_with("unknown_field: kľúč „expected_version“"),
            "create nemá čo verzovať, kľúč musí byť odmietnutý: {e}"
        );

        for op in ["account_update", "account_trash", "txn_delete"] {
            let mut data = account_base(op);
            data["expected_version"] = json!(3);
            validate_shape(op, &data, ParseMode::Live).unwrap_or_else(|e| {
                panic!("{op} vynucuje verziu (ensure_version v gate), kľúč musí byť povolený: {}", e.reason)
            });
        }
    }

    /// **WI 275 (D-159, D-75):** `account_create` s neznámou menou a bez
    /// deklarovanej mierky. Pravidlá tvaru platia v oboch režimoch
    /// (#1788) — režimná je len **prísnosť mierky**: Live = nová operácia,
    /// musí padnúť na menovaný kód (D-64); Replay = záznam z logu pred
    /// WI 275, musí byť akceptovaný historicky (poučenie z WI 149).
    /// Aserty meria obe strany, lebo obojsmerné ticho je defekt karty.
    #[test]
    fn tvar_mierka_neznamej_meny_zije_len_v_replay() {
        let mut data = account_base("account_create");
        data["currency"] = json!("XAU");
        // (1) Live: menovaný kód, nie vymyslené číslo
        let e = validate_shape("account_create", &data, ParseMode::Live)
            .unwrap_err()
            .reason;
        assert!(
            e.starts_with("currency_scale_unknown:"),
            "Live musí odmietnuť neznámu menu bez deklarovanej mierky: {e}"
        );
        // (2) Replay: historická op z loga pred WI 275 MUSÍ prejsť
        validate_shape("account_create", &data, ParseMode::Replay).unwrap_or_else(|e| {
            panic!(
                "Replay MUSÍ prijať historickú op bez deklarovanej mierky (#1788): {}",
                e.reason
            )
        });
        // (3) deklárovaná mierka prejde v oboch režimoch — registrované
        // správanie sa WI 275 nesmie zmeniť
        data["currency_scale"] = json!(4);
        validate_shape("account_create", &data, ParseMode::Live)
            .expect("XAU so škálou 4 je platná vlastná mena (Live)");
        validate_shape("account_create", &data, ParseMode::Replay)
            .expect("XAU so škálou 4 je platná vlastná mena (Replay)");
        // (4) registrované ISO so škálou 2 sa nesmie zmeniť
        let mut eur = account_base("account_create");
        eur["currency"] = json!("EUR");
        validate_shape("account_create", &eur, ParseMode::Live)
            .expect("EUR = fakt so škálou 2, Live musí prejsť");
    }
}
