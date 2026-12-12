//! Vnorené kategórie (F18e rez 1, MYHSN-80 / WI 56).
//!
//! Karta: „vnorené kategórie sa ukladajú ako strom v projekcii s
//! **materializovanou cestou**, aby agregácia nedala rekurzívny dotaz.“
//!
//! Prečo materializovaná cesta a nie adjacency + rekurzívny CTE:
//! - mesačný report nad podstromom má byť **jeden indexovaný dotaz**
//!   (prefixový range po ceste ide po indexe `(book_id, path)`), nie
//!   rekurzívny CTE, ktorý pri hĺbke stromu opakovane skúma celú tabuľku;
//! - presun podstromu je **jedna UPDATE** nad prefixom cesty, nie prechod
//!   celého stromu;
//! - agregácia je deterministická aj pri hĺbke 10 — test
//!   `agregacia_podstromu_plati_v_hlbke` meria súčet na každej úrovni.
//!
//! `path` je reťazec `/<category_id>/…/<category_id>/` od koreňa po uzol.
//! Predpona s koncovým `/'` robí prefixové porovnanie bezpečné: UUID sú
//! pevné dĺžky, `/` je oddeľovač, takže `'/a/%'` netrafí súrodenca
//! `'/a2/…'`. `depth` je len odvodená pomôcka (brána ju potrebuje na strop
//! hĺbky bez prechodu stromu); pravda je `path`.
//!
//! Záväzky, ktoré tento modul stráže:
//! - **D-35:** strom je projekcia — ID aj čas nesie operácia, `apply` je
//!   čistá deterministická funkcia, rebuild z logu dá ten istý strom;
//! - **aditivita:** existujúce kategórie (implicitné z `book_create`)
//!   dostanú v migrácii V11 cestu samého seba; priradenie kategórie
//!   existujúcej transakcii sa **nemění** — `fin_transaction.category_id`
//!   ani `fin_tx_split.category_id` tento rez nesahá;
//! - agregácia **nikdy** nepoužije `WITH RECURSIVE` (stráž v teste
//!   `agregacia_nepouziva_rekurzivny_dotaz`).

use super::accounts::{opt_date, reject_unknown_keys, req_uuid, text_of};
use super::error_envelope::NOVE_PRIRADENIE_ZAKAZANE;
use super::{role_allows, FinOp, ModuleOpError, ParseMode, StoreError};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

/// Migrácia **V11**. Aditívna: pridá stĺpce stromu do **existujúcej**
/// projekcie `fin_category` a index ciest. Žiadny publikovaný formát sa
/// nemení, žiadny existujúci stĺpec sa nepremenoval ani nemizne.
///
/// Číslo je **11** preto, lebo V10 patrila `payees` (WI 124, zlúčená skôr) —
/// poradie verzií sa musí rovnať poradiu merge (D-62): `apply_module_migrations`
/// aplikuje len `version > stored && version <= binary_version`, takže nižšia
/// alebo duplicitná verzia by sa ticho preskočila a stĺpce stromu by nikdy
/// nevznikli.
///
/// `ADD COLUMN … NOT NULL DEFAULT ''` je v SQLite lacna zmena (prepíše
/// schému, neprepisuje riadky). Backfill `UPDATE` dá existujúcim kategóriám
/// cestu samého seba — strom bez rodiča je koreň, teda presne to, čím
/// kategória bola pred týmto rezom. Nové knižnice dostanú tú istú hodnotu z
/// `apply_book_create` (rebuild musí dať tú istú projekciu ako migrácia,
/// inak by rebuild-test klamal).
pub const MIGRATION_V11: &str = "
ALTER TABLE fin_category ADD COLUMN parent_id TEXT;
ALTER TABLE fin_category ADD COLUMN path TEXT NOT NULL DEFAULT '';
ALTER TABLE fin_category ADD COLUMN depth INTEGER NOT NULL DEFAULT 1;
UPDATE fin_category SET path = '/' || category_id || '/', depth = 1 WHERE path = '';
CREATE INDEX fin_category_path ON fin_category (book_id, path);
";

/// **WI 125 (F18e rez 2):** koš kategórie (D-09 — disable nikdy nemaže).
///
/// Aditívne: `ADD COLUMN trashed_on TEXT` bez defaultu, existujúce riadky
/// sa **neprepisujú** (NULL = nie je v koši, presne ako `fin_account.trashed_on`).
/// Dôvod, prečo stĺpec a nie samostatná tabuľka: koš je stav entity, nie
/// vzťah; a kategorický index na `(book_id, path)` zostáva platný.
/// **Rebrík migrácií:** V14 (V13 patrila WI 60, D-62).
pub const MIGRATION_V15: &str = "
ALTER TABLE fin_category ADD COLUMN trashed_on TEXT;
";

/// **WI 168 (MYHSN-80):** `category_update` — premenovanie kategórie.
///
/// Meno operácie je `*_update`, nie `*_rename`, a nie je to len vkus:
/// `payee_update`, `tag_update`, `field_update`, `account_update` aj
/// `txn_update` sú v uzle jediné sloveso pre „zmeň atribúty entity“.
/// Druhé sloveso pre ten istý úmysel by znamenalo dve mená pre jednu
/// operáciu a dve miesta, kde sa hľadá, čo smie ktorá rola. To, že táto
/// operácia mení **len** `name`, nie je v mene ale v strážke povolených
/// kľúčov ([`validate_shape`]) — a strážka je to, čo odmietne `kind` aj
/// `parent_id` hlasne, nie tichým ignorovaním (D-64).
pub const CATEGORY_OP_TYPES: [&str; 4] =
    ["category_create", "category_move", "category_update", "category_trash"];

/// Operácie, ktoré menia samotnú entitu kategórie (nie jej použitie v
/// transakcii). Rozhodujú len o chybovom kóde (`not_manager`); matica rolí
/// je v `role_allows` — duplicovať ju tu by znamenalo dve pravdy o jednom
/// pravidle.
pub const MANAGE_CATEGORY_OPS: [&str; 4] =
    ["category_create", "category_move", "category_update", "category_trash"];

pub fn is_category_op(op_type: &str) -> bool {
    CATEGORY_OP_TYPES.contains(&op_type)
}

pub fn is_manage_category_op(op_type: &str) -> bool {
    MANAGE_CATEGORY_OPS.contains(&op_type)
}

/// Strop hĺbky stromu. Karta hĺbku nepíše, ale bez stropu by 10 000-úrovňový
/// reťazec znehodnotil index ciest aj dĺžku `path` (a strop je to, čo brána
/// overí **pred** appendom, nie až SQL). 10 úrovni zodpovedá bežnej
/// finančnej taxonómii (MMEX-style hniezdenie chodievalo 3 – 6).
const MAX_DEPTH: i64 = 10;

const MAX_NAME: usize = 200;

fn valid_category_name(data: &Value, key: &str) -> Result<String, ModuleOpError> {
    let Some(Value::String(s)) = data.get(key) else {
        return Err(ModuleOpError::new(format!(
            "category_name: {key} je povinný neprázdny retazec"
        )));
    };
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_NAME {
        return Err(ModuleOpError::new(format!(
            "category_name: {key} musi byt 1..{MAX_NAME} znakov (vratane medzier)"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(ModuleOpError::new(
            "category_name: nazov nesmie obsahovat riadiace znaky",
        ));
    }
    Ok(trimmed.to_string())
}

fn kind_of(data: &Value, key: &str) -> Result<String, ModuleOpError> {
    let Some(Value::String(s)) = data.get(key) else {
        return Err(ModuleOpError::new(format!(
            "category_kind: {key} je povinny retazec (expense|income)"
        )));
    };
    if s != "expense" && s != "income" {
        return Err(ModuleOpError::new(
            "category_kind: kind musi byt expense alebo income",
        ));
    }
    Ok(s.clone())
}

// --- tvar operácie (parse_op: WS aj REST tou istou funkciou, D-37) -------

/// `mode` (WI 170, rozhodnutie riaditeľa #1788): stráž neznámych kľúčov
/// platí len v [`ParseMode::Live`] — rozhoduje o novom dopyte, nie o
/// zázname, ktorý už je v logu či archíve. Dôvod v [`reject_unknown_keys`].
pub fn validate_shape(
    op_type: &str,
    data: &Value,
    mode: ParseMode,
) -> Result<(), ModuleOpError> {
    match op_type {
        "category_create" => {
            req_uuid(data, "category_id")?;
            valid_category_name(data, "name")?;
            kind_of(data, "kind")?;
            // `parent_id`: UUID, null alebo absencia (= koreň). Prázdny
            // reťazec nie je koreň — to je preklep a hlásime ho hlasne.
            match data.get("parent_id") {
                None | Some(Value::Null) => {}
                Some(Value::String(_)) => {
                    req_uuid(data, "parent_id")?;
                }
                Some(_) => {
                    return Err(ModuleOpError::new(
                        "category_create: parent_id musi byt UUID alebo null",
                    ))
                }
            }
            // **WI 300 (G5e, #3809):** `batch_id` — identita importnej
            // dávky, aditívny kľúč ktorý píše len write-knižnica
            // `mmex_import::import_mmb`. Bez neho v zozname by
            // `reject_unknown_keys` (Live) odmietol operáciu, ktorú uzol
            // sám appendol pri `import_commit`. V `ParseMode::Replay` sa
            // neznáme kľúče ignorujú, staré logy sa replaynú bez zmeny.
            reject_unknown_keys(
                data,
                &["category_id", "name", "kind", "parent_id", "batch_id"],
                mode,
            )?;
        }
        "category_move" => {
            req_uuid(data, "category_id")?;
            // Kľúč MUSÍ byť prítomný: absencia = klient zabudol, null =
            // explicitný zámer „presunúť na koreň“. Rozlíšiť ich je D-64
            // (absencia nie je vymazanie) a zároveň jediná cesta, ako
            // presun-na-koreň vôbec vyjadriť.
            match data.get("parent_id") {
                None => {
                    return Err(ModuleOpError::new(
                        "category_move: kľúč parent_id je povinny (UUID, alebo null pre koren)",
                    ));
                }
                Some(Value::Null) => {}
                Some(Value::String(_)) => {
                    req_uuid(data, "parent_id")?;
                }
                Some(_) => {
                    return Err(ModuleOpError::new(
                        "category_move: parent_id musi byt UUID alebo null",
                    ))
                }
            }
            reject_unknown_keys(data, &["category_id", "parent_id"], mode)?;
        }
        // **WI 168 (MYHSN-80):** premenovanie. Povolené sú práve dva kľúče.
        // Prečo nie `kind`: zmena druhu by spätne preklasifikovala už
        // zapísané transakcie (mesačný report by po premenovaní ukázal iné
        // čísla) — to je iný úmysel a potrebuje vlastnú kartu a vlastné
        // pravidlo, nie vedľajší efekt menu. Prečo nie `parent_id`: to je
        // `category_move`, ktoré má vlastnú stráž cyklu a hĺbky. Prečo nie
        // `expected_version`: `fin_category` nemá stĺpec verzie (na rozdiel
        // od účtov a transakcií), takže kľúč prijať a neporovnávať by bola
        // tá istá tichá lživosť, ktorú #1730 opravila pri `txn_update`.
        "category_update" => {
            req_uuid(data, "category_id")?;
            valid_category_name(data, "name")?;
            reject_unknown_keys(data, &["category_id", "name"], mode)?;
        }
        // **WI 125 (F18e rez 2):** koš. Dátum je **údaj operácie**, nie
        // systémový čas — rovnaká konvencia ako `account_trash`
        // (accounts.rs:901-907): bez neho by „zrušenie" znamenalo to, čo
        // saying si klient nevšimne. Prítomnosť kľúca (nie jeho hodnota)
        // strážia v [`gate`], formát tu. `null` = **z koša von**, lebo
        // D-09 zakazuje, aby zrušenie niečo zmazalo — musí ísť aj vrátiť.
        "category_trash" => {
            req_uuid(data, "category_id")?;
            // **D-64:** absencia kľúča nie je „dnes" — je to zabudnutie a
            // uzol ho nedoplní zo svojho času (replay by dorástol). Stráž
            // je na **živej** ceste: #1788 zakazuje, aby nová validácia
            // dopadla spätne na log alebo archív.
            if mode == ParseMode::Live && data.get("trashed_on").is_none() {
                return Err(ModuleOpError::new(
                    "trashed_on_required: category_trash musi nest trashed_on (datum alebo null)",
                ));
            }
            opt_date(data, "trashed_on")?;
            // **WI 300 (G5e, #3809):** `batch_id` — vid poznámka pri
            // `category_create`.
            reject_unknown_keys(data, &["category_id", "trashed_on", "batch_id"], mode)?;
        }
        _ => {}
    }
    Ok(())
}

// --- čítanie stromu -------------------------------------------------------

pub struct CategoryRow {
    pub category_id: String,
    pub name: String,
    pub kind: String,
    pub parent_id: Option<String>,
    pub path: String,
    pub depth: i64,
}

fn category_row(
    conn: &Connection,
    book_id: &str,
    category_id: &str,
) -> Result<Option<CategoryRow>, ModuleOpError> {
    conn.query_row(
        "SELECT category_id, name, kind, parent_id, path, depth \
         FROM fin_category WHERE book_id = ?1 AND category_id = ?2",
        params![book_id, category_id],
        |r| {
            Ok(CategoryRow {
                category_id: r.get(0)?,
                name: r.get(1)?,
                kind: r.get(2)?,
                parent_id: r.get(3)?,
                path: r.get(4)?,
                depth: r.get(5)?,
            })
        },
    )
    .optional()
    .map_err(|e| ModuleOpError::new(format!("kategorie: {e}")))
}

/// **WI 345 (F19d):** kategórie podľa **názvu v rámci rodiča**. CSV nesie
/// cestu názvov (`Jedlo:Domov`), nie ID — import preto potrebuje rezerváciu
/// názvu v tom istom strome, čo číta [`category_row`]. Kôš sa vylučuje
/// rovnakým predikátom ako D-125 (`trashed_on IS NULL`): nová transakcia
/// nesmie siahnuť po odhlásenej kategórii.
///
/// Vracia **vektor**, nie jednu id: na rozdiel od príjemcov (unikátny
/// index `fin_payee_name`, V10) nemôže strom kategórií rovnaké meno pod
/// rovnakým rodičom unikátne zakázať — a ticho vybrať prvú z nich by bola
/// tichá domnienka (D-64). Volajúci musí nejednoznačnosť oznámením vyriešiť.
pub fn category_ids_by_name(
    conn: &Connection,
    book_id: &str,
    name: &str,
    parent_id: Option<&str>,
) -> Result<Vec<String>, ModuleOpError> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT category_id FROM fin_category \
             WHERE book_id = ?1 AND lower(name) = lower(?2) AND trashed_on IS NULL \
               AND ((parent_id IS NULL AND ?3 IS NULL) OR parent_id = ?3) \
             ORDER BY category_id",
        )
        .map_err(|e| ModuleOpError::new(format!("kategorie: {e}")))?;
    let rows = stmt
        .query_map(params![book_id, name, parent_id], |r| r.get::<_, String>(0))
        .map_err(|e| ModuleOpError::new(format!("kategorie: {e}")))?;
    rows.collect::<rusqlite::Result<Vec<String>>>()
        .map_err(|e| ModuleOpError::new(format!("kategorie: {e}")))
}

/// **D-125 (follow-up WI 125, #2043):** nové priradenie transakcie k
/// kategórii v koši sa **odmieta**. `category_trash` je D-09 disable, nie
/// delete — riadok zostáva a staré transakcie naň stále ukazujú. Koš sa teda
/// musí prejaviť ako odmietnutie *nového* použitia, nie ako zmiznutie ani ako
/// tiché prepísanie minulosti.
///
/// Stráž je na **živej** ceste a nie je to formalita: [`super::gate_op`] volá
/// WS `pre_append_check` a REST `submit`, zatiaľ čo rebuild logu ide cez
/// `apply_op` **bez brány**. Práve preto replay starých operácií prijíma to,
/// čo v logu oprávnene je (#1788 — nová validácia nesmie dopadnúť spätne).
///
/// Existenciu tu **neveríme**: neznámu kategóriu dnes transakcia pripojí
/// ticho (`category_not_found` vzniká len v operáciách kategórií, nie pri
/// transakciách). Pridať tu kontrolu existencie by bola zmena správania mimo
/// D-125 — je to nález na vlastnú kartu, nie vedľajší efekt tohto MR.
/// **Split:** riadok `fin_tx_split` nesie **vlastné** `category_id`
/// (`splits.rs:73`). Riadky sa kontrolujú tým istým pravidlom, nie jeho
/// prepisom — rovnaká konvencia ako `payees::check_payee_ids` (WI 124).
/// `None` (alebo prázdne ID) je platný riadok bez kategórie.
pub fn check_category_ids(
    conn: &Connection,
    book_id: &str,
    rows: &[Option<String>],
) -> Result<(), ModuleOpError> {
    for id in rows.iter().flatten() {
        check_category_ref(conn, book_id, Some(&Value::String(id.clone())))?;
    }
    Ok(())
}

pub fn check_category_ref(
    conn: &Connection,
    book_id: &str,
    raw: Option<&Value>,
) -> Result<(), ModuleOpError> {
    let Some(v) = raw else { return Ok(()) };
    if v.is_null() {
        // `null` = transakcia bez kategórie, prípadne odopriatie. To je
        // povolené vždy — koš nesmie brániť tomu, aby sa transakcia koša
        // zbavila.
        return Ok(());
    }
    let Some(id) = v.as_str() else {
        // tvar už strážil `validate_shape` (`opt_uuid`); sem sa dostane len
        // niečo, čo nie je reťazec — to je tvarová chyba, hlásime hlasne.
        return Err(ModuleOpError::new("category_id musi byt UUID alebo null"));
    };
    if id.is_empty() {
        return Ok(());
    }
    let trashed: Option<Option<String>> = conn
        .query_row(
            "SELECT trashed_on FROM fin_category WHERE book_id = ?1 AND category_id = ?2",
            params![book_id, id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| ModuleOpError::new(format!("kategorie: {e}")))?;
    // **WI 186:** riadok chýba => referencia vedie do nikam. Vonkajší
    // `Option` je práve rozdiel medzi „riadok neexistuje“ (None) a
    // „existuje a nie je v koši“ (Some(None)); mýliť si ich znamená ticho
    // prijať transakciu na kategóriu, ktorá nik nevytvoril.
    let Some(trashed) = trashed else {
        return Err(ModuleOpError::new(format!(
            "category_not_found: kategória {id} v knihe neexistuje — {NOVE_PRIRADENIE_ZAKAZANE}"
        )));
    };
    if let Some(date) = trashed {
        return Err(ModuleOpError::new(format!(
            "category_trashed: kategória {id} je v koši (od {date}) — {NOVE_PRIRADENIE_ZAKAZANE}"
        )));
    }
    Ok(())
}

/// Najväčšia hĺbka v podstromu vrátane uzla samotného. Prefixový **range**
/// `path >= p AND path < p || char(127)` trafí uzol aj každého potomka —
/// cesty obsahujú len `[0-9a-f/-]`, teda bajty < 0x7f, a range je presne
/// množina s prefixom `p`. Jeden indexový dotaz po `(book_id, path)`,
/// žiadna rekurzia. (Range pred `LIKE`: SQLite optimalizuje `LIKE 'x%'`
/// na index len s `case_sensitive_like`; range je pravda, ktorú plánujeme
/// deterministicky — stráž `agregacia_nepouziva_rekurzivny_dotaz` to overí
/// na EXPLAIN QUERY PLAN.)
fn subtree_max_depth(
    conn: &Connection,
    book_id: &str,
    path_prefix: &str,
) -> Result<i64, ModuleOpError> {
    conn.query_row(
        "SELECT MAX(depth) FROM fin_category \
         WHERE book_id = ?1 AND path >= ?2 AND path < ?2 || char(127)",
        params![book_id, path_prefix],
        |r| r.get::<_, i64>(0),
    )
    .map_err(|e| ModuleOpError::new(format!("kategorie: {e}")))
}

// --- brána (stav + rola; tvar už sedel v validate_shape) ------------------

pub fn gate(
    conn: &Connection,
    op: &FinOp,
    author: &str,
    book_known: bool,
) -> Result<(), ModuleOpError> {
    if !is_category_op(&op.op_type) {
        return Ok(());
    }
    if !book_known {
        return Err(ModuleOpError::new("book_not_found: kniha neexistuje"));
    }
    let role = super::member_role(conn, &op.book_id, author)
        .map_err(|e| ModuleOpError::new(e.to_string()))?
        .unwrap_or_default();
    let role = super::canonical_role(&role);
    let action = op.op_type.as_str();
    if !role_allows(role, action) {
        return Err(ModuleOpError::new(format!(
            "not_manager: role {role} nesmie {action}"
        )));
    }

    match action {
        "category_create" => {
            let id = req_uuid(&op.data, "category_id")?;
            if category_row(conn, &op.book_id, &id)?.is_some() {
                return Err(ModuleOpError::new("category_exists: category_id sa uz pouziva"));
            }
            let parent = match op.data.get("parent_id").and_then(Value::as_str) {
                None | Some("") => None,
                Some(p) => Some(
                    category_row(conn, &op.book_id, p)?
                        .ok_or_else(|| ModuleOpError::new(
                            "category_not_found: rodičovská kategória neexistuje".to_string(),
                        ))?,
                ),
            };
            let new_depth = parent.as_ref().map_or(1, |p| p.depth + 1);
            if new_depth > MAX_DEPTH {
                return Err(ModuleOpError::new(format!(
                    "category_depth_exceeded: strom je max {MAX_DEPTH} úrovni"
                )));
            }
        }
        "category_move" => {
            let id = req_uuid(&op.data, "category_id")?;
            let node = category_row(conn, &op.book_id, &id)?
                .ok_or_else(|| ModuleOpError::new("category_not_found: kategória neexistuje"))?;
            let new_parent = match op.data.get("parent_id").and_then(Value::as_str) {
                None | Some("") => None,
                Some(p) => Some(
                    category_row(conn, &op.book_id, p)?
                        .ok_or_else(|| ModuleOpError::new(
                            "category_not_found: rodičovská kategória neexistuje".to_string(),
                        ))?,
                ),
            };
            // **Cyklus:** nesmieme pripojiť uzol pod seba alebo pod svojho
            // potomka. Potomok má prefix cesty uzla vo svojej ceste —
            // testovateľné jedným porovnaním prefixu, bez prechodu stromu.
            if let Some(np) = &new_parent {
                if np.path == node.path || np.path.starts_with(&node.path) {
                    return Err(ModuleOpError::new(
                        "category_cycle: kategoria nemoze byt pod sama sebou alebo pod svojim potomkom",
                    ));
                }
            }
            // Strop hĺbky platí aj pre presun: celá noc sa posúva o delta.
            let sub_max = subtree_max_depth(conn, &op.book_id, &node.path)?;
            let new_parent_depth = new_parent.as_ref().map_or(0, |p| p.depth);
            if new_parent_depth + 1 + (sub_max - node.depth) > MAX_DEPTH {
                return Err(ModuleOpError::new(format!(
                    "category_depth_exceeded: presun by prekrocil strop {MAX_DEPTH} úrovni"
                )));
            }
        }
        // **WI 168 (MYHSN-80):** premenovanie existujúcej kategórie.
        //
        // Brána kontroluje existenciu — nie duplicitu mena. **Zámerne:**
        // `fin_category` má `UNIQUE (book_id, category_id)` a `category_create`
        // duplicitné meno nikdy neodmietol, v knižnici teda dnes **sú**
        // kategórie s rovnakým menom (a sú legálne, líšia sa ID a cestou).
        // Pridať pravidlo „meno v rámci súrodencov musí byť unikátne“ až tu
        // by bola nová validácia aplikovaná spätne na tvar, ktorý bol vždy
        // prijímaný — presne to, čo rozhodnutie #1788 zakazuje. Ak to
        // niekto chce, je to samostatná karta s migráciou a pravidlom pre
        // existujúce stromy, nie vedľajší efekt menu.
        "category_update" => {
            let id = req_uuid(&op.data, "category_id")?;
            if category_row(conn, &op.book_id, &id)?.is_none() {
                return Err(ModuleOpError::new("category_not_found: kategória neexistuje"));
            }
        }
        // **WI 125 (F18e rez 2):** koš kategórie.
        //
        // 1. Kľúč `trashed_on` MUSÍ byť prítomný (hodnota smie byť null).
        //    Absencia nie je „dnes" — D-64: absencia je zabudnutie a
        //    ticho doplniť dátum by znamenalo, že operácia urobila niečo,
        //    čo klient nepovedal. (Účty majú tú istú stráž, accounts.rs:1557.)
        // 2. **Podstrom musí byť prázdny.** D-09 hovorí „disable nemaže";
        //    kaskádové zrušenie detí by bolo tichá zmena N entít jednou
        //    operáciou, ktorú si používateľ nevyžiadal. Preto hlasný kód
        //    s počtom, nie kaskáda. (Kaskáda má byť samostatná karta s
        //    vlastným povolením, nie vedľajší efekt koša.)
        // 3. **Transakcie tu NIE sú strážané** — zámerné a povedomé:
        //    koš zatiaľ nemení agregáciu (čaká sa na rozhodnutie k dotazu
        //    na karte WI 125), takže zrušenie kategórie s transakciami
        //    neprepíše žiadne minulé číslo. Akákoľvek agregácia na koši
        //    sa rieši až po rozhodnutí, inak by táto vetva sama bola
        //    spätne menivá validácia v zmysle #1788.
        "category_trash" => {
            let id = req_uuid(&op.data, "category_id")?;
            let node = category_row(conn, &op.book_id, &id)?
                .ok_or_else(|| ModuleOpError::new("category_not_found: kategória neexistuje"))?;
            if op.data.get("trashed_on").and_then(Value::as_str).is_some() {
                // zrušujeme (nie obnovujeme) -> podstrom musí byť prázdny
                let descendants = conn
                    .query_row(
                        "SELECT COUNT(*) FROM fin_category \
                         WHERE book_id = ?1 AND path >= ?2 AND path < ?2 || char(127) \
                           AND category_id <> ?3",
                        params![op.book_id, node.path, id],
                        |r| r.get::<_, i64>(0),
                    )
                    .map_err(|e| ModuleOpError::new(format!("kategorie: {e}")))?;
                if descendants > 0 {
                    return Err(ModuleOpError::new(format!(
                        "category_not_empty: kategoria ma {descendants} podkategórii — do koša smie len prazdy podstrom (D-36: kaskada nie je vedlajsi efekt)"
                    )));
                }
            }
        }
        _ => {}
    }
    Ok(())
}

// --- aplikácia (čistá deterministická funkcia, D-35) ---------------------

pub fn apply(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    match op.op_type.as_str() {
        "category_create" => apply_create(conn, op),
        "category_move" => apply_move(conn, op),
        "category_update" => apply_update(conn, op),
        "category_trash" => apply_trash(conn, op),
        _ => Ok(()),
    }
}

/// **WI 125:** koš je UPDATE stĺpca, nie DELETE. Riadok, `category_id`
/// aj `path` ostávajú — to je D-09 hmotne: referencia minulých transakcií
/// nesmie viesť do nikam a meno zrušenej kategórie nesmie byť navždy
/// spálené. `trashed_on = NULL` je obnovzenie (invertibilná operácia).
fn apply_trash(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let id = text_of(op, "category_id")?;
    let trashed_on = op.data.get("trashed_on").and_then(Value::as_str).map(str::to_string);
    let zmenenych = conn.execute(
        "UPDATE fin_category SET trashed_on = ?1 \
         WHERE book_id = ?2 AND category_id = ?3",
        params![trashed_on, op.book_id, id],
    )?;
    if zmenenych == 0 {
        return Err(super::sql_err("fin.op category_trash: kategória neexistuje"));
    }
    Ok(())
}

/// Cesta uzla z cesty rodiča — jediné miesto, ktoré ju skladá (brána aj
/// aplikácia ju musia vidieť rovnako; rozdiel by bol strom, ktorý rebuild
/// nedokáže zopakovať).
pub fn child_path(parent_path: Option<&str>, category_id: &str) -> String {
    // Koreň má CESTU `/<id>/` — presne takú, akú dáva backfill migrácie V11
    // (`'/'||category_id||'/'`) aj `apply_book_create`. Bez počiatočnej
    // lomítky by operáciou vytvorený uzol niesol INÝ formát cesty ako
    // migráciou ošetrený a rebuild by nedal tú istú projekciu (a zoradenie
    // po `path` by miešal dva tvary).
    match parent_path {
        None => format!("/{category_id}/"),
        Some(p) => format!("{p}{category_id}/"),
    }
}

/// Hĺbka uzla z jeho vlastnej cesty: `/<id>/…/<id>/` má **hĺbka + 1**
/// lomítok (koreň `/<id>/` = 2, vnuk `/<a>/<b>/<c>/` = 4), teda
/// hĺbka = `lomítky − 1`. Počítame z cesty, nie z odvodeného stĺpca —
/// pri rebuildu je cesta jediná pravda a hĺbka musí sedieť z nej.
/// (Predchádzajúci vzorec `(lomítkok + 1) / 2` sedel len pre hĺbky 1–2 a
/// pod stropom by dovol ľubovoľne hlboký strom — stráž to chytila na
/// jedenástej úrovni reťaze.)
fn depth_of_path(path: &str) -> i64 {
    path.matches('/').count() as i64 - 1
}

fn apply_create(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let id = text_of(op, "category_id")?;
    let name = op
        .data
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    let kind = op
        .data
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("expense")
        .to_string();
    let parent_id = op.data.get("parent_id").and_then(Value::as_str);
    let parent_path: Option<String> = match parent_id {
        None | Some("") => None,
        Some(p) => conn
            .query_row(
                "SELECT path FROM fin_category WHERE book_id = ?1 AND category_id = ?2",
                params![op.book_id, p],
                |r| r.get::<_, String>(0),
            )
            .optional()?,
    };
    // Brána existenciu rodiča overila pred appendom; tu je `None` len
    // pre koreň. Tichá konverzia neznámeho rodiča na koreň by bola
    // projekcia, ktorú log nespôsoboval — preto hlasný error.
    if parent_id.is_some() && parent_id != Some("") && parent_path.is_none() {
        return Err(super::sql_err(
            "fin.op category_create: rodicovsky strom nema cestu (poskodena projekcia)",
        ));
    }
    // `depth` počítame z cesty rodiča (hĺbka rodiča + 1) — pri rebuildu je
    // cesta jediná pravda a hĺbka musí sedieť z nej.
    let depth = parent_path.as_ref().map_or(1, |p| depth_of_path(p) + 1);
    let path = child_path(parent_path.as_deref(), &id);
    conn.execute(
        "INSERT INTO fin_category (book_id, category_id, name, kind, parent_id, path, depth) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![op.book_id, id, name, kind, parent_id.filter(|s| !s.is_empty()), path, depth],
    )?;
    Ok(())
}

fn apply_move(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let id = text_of(op, "category_id")?;
    let node = conn
        .query_row(
            "SELECT path, depth FROM fin_category WHERE book_id = ?1 AND category_id = ?2",
            params![op.book_id, id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()?
        .ok_or_else(|| super::sql_err("fin.op category_move: kategória neexistuje"))?;
    let new_parent_id = op.data.get("parent_id").and_then(Value::as_str);
    let new_parent_path: Option<String> = match new_parent_id {
        None | Some("") => None,
        Some(p) => conn
            .query_row(
                "SELECT path FROM fin_category WHERE book_id = ?1 AND category_id = ?2",
                params![op.book_id, p],
                |r| r.get::<_, String>(0),
            )
            .optional()?,
    };
    let new_self_path = child_path(new_parent_path.as_deref(), &id);
    let new_self_depth = new_parent_path.as_ref().map_or(1, |p| depth_of_path(p) + 1);
    let delta = new_self_depth - node.1;
    // **Celý podstrom v jednej UPDATE:** prefix cesty sa vymení, hĺbka sa
    // posunie o delta. To je celá pointa materializovanej cesty — agregácia
    // aj po presune číta ten istý index, žiadny rekurzívny prechod.
    // `substr(path, ?2)` so `?2 = dĺžka starej cesty + 1`: SQLite `substr`
    // je 1-indexovaný, teda začína presne za prefixom, ktorý vymieňame.
    conn.execute(
        "UPDATE fin_category \
         SET path = ?1 || substr(path, ?2), \
             depth = depth + ?3, \
             parent_id = CASE WHEN category_id = ?4 THEN ?5 ELSE parent_id END \
         WHERE book_id = ?6 AND path >= ?7 AND path < ?7 || char(127)",
        params![
            new_self_path,
            node.0.chars().count() as i64 + 1,
            delta,
            id,
            new_parent_id.filter(|s| !s.is_empty()),
            op.book_id,
            node.0,
        ],
    )?;
    Ok(())
}

/// **WI 168 (MYHSN-80):** premenovanie kategórie.
///
/// `name` je jediný stĺpec, ktorého sa táto operácia siaha. `path` ani
/// `depth` sa **nemenia** a nie je to náhoda: materializovaná cesta je
/// zostavená z **ID** kategórií ([`child_path`]), nie z ich mien — takže
/// premenovanie je v strome úplne neviditeľné, podstrom ostáva na tom
/// istom indexe a agregácia po premenovaní dá ten istý súčet. Presne
/// preto táto operácia nepotrebuje migráciu (stĺpec `name` je v tabuľke
/// od prvej verie), nepotrebuje bump `FIN_PROJECTION_VERSION` (žiadny
/// existujúci log neobsahuje `category_update`, takže rebuild akejkoľvek
/// existujúcej knižnice je **byte-identický** — bump by len zbytočne
/// zneplatnil cache checksumov) a nepotrebuje prepočet podstromu.
///
/// Nula zmenených riadkov nie je tichý úspech: brána existenciu overila
/// pred appendom, takže nula znamená poškodenú projekciu — hlásime ju
/// hlasne, rovnaký vzor ako `apply_move`.
fn apply_update(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let id = text_of(op, "category_id")?;
    let name = op
        .data
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    let zmenenych = conn.execute(
        "UPDATE fin_category SET name = ?1 WHERE book_id = ?2 AND category_id = ?3",
        params![name, op.book_id, id],
    )?;
    if zmenenych == 0 {
        return Err(super::sql_err("fin.op category_update: kategória neexistuje"));
    }
    Ok(())
}

// --- agregácia podstromu (bez rekurzie) ----------------------------------

/// Súčet peňazí a počty záznamov nad podstromom kategórie. Jeden dotaz:
/// prefixový range po ceste (`path >= p AND path < p || char(127)`) ide po
/// indexe `(book_id, path)` — **žiadne `WITH RECURSIVE`** (stráž:
/// `agregacia_nepouziva_rekurzivny_dotaz`).
///
/// Peniaze počítame z dvoch zdrojov, lebo split má kategóriu na **riadku**,
/// nie na transakcii (V6): priama transakcia s kategóriou v podstromu a
/// riadok splitu s kategóriou v podstromu. Sčítať len `fin_transaction`
/// by podhodnotilo knihu so splitmi — falošná istota, ktorú fixtúra
/// `agregacia_podstromu_plati_v_hlbke` stráža.
///
/// **WI 448 (#5237):** noha s **živou** väzbou `fin_transfer_link` nie je
/// príjem ani výdavok — #5097: prevod nekazí rozpočty, a súčet kategórie
/// je rozpočet, takže kategorizovaná noha z importu ani z WS nesmie do
/// agregátu vstúpiť. Predikát má jedinú definíciu
/// (`transfer_link::EXCLUDE_LIVE_TRANSFER_LEGS`, D-37); alias transakcie
/// je v oboch dopytoch `t`, preto sa **neprepisuje ani neduplikuje**. V
/// dopyte splitov je `t` **rodič** riadka — noha odchádza naraz so svojimi
/// riadkami (import split na nohe odmieta hlasne, WS ho teoreticky zapíše).
/// `COUNT` aj `SUM` stoja v tom istom dopyte — vylučujú tie isté riadky.
pub fn subtree_aggregate(
    conn: &Connection,
    book_id: &str,
    path_prefix: &str,
    from: &str,
    to: &str,
) -> Result<(i64, i64, i64, i64), StoreError> {
    let nohy = super::transfer_link::EXCLUDE_LIVE_TRANSFER_LEGS;
    let (tx_count, tx_total): (i64, i64) = conn
        .query_row(
            &format!(
                "SELECT COUNT(*), COALESCE(SUM(t.amount), 0) \
                 FROM fin_transaction t \
                 JOIN fin_category c ON c.book_id = t.book_id AND c.category_id = t.category_id \
                 WHERE t.book_id = ?1 AND c.path >= ?2 AND c.path < ?2 || char(127) AND t.trashed_on IS NULL \
                   AND (?3 = '' OR t.date >= ?3) AND (?4 = '' OR t.date <= ?4) \
                   {nohy}"
            ),
            params![book_id, path_prefix, from, to],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
    let (split_count, split_total): (i64, i64) = conn
        .query_row(
            &format!(
                "SELECT COUNT(*), COALESCE(SUM(s.amount), 0) \
                 FROM fin_tx_split s \
                 JOIN fin_category c ON c.book_id = s.book_id AND c.category_id = s.category_id \
                 JOIN fin_transaction t ON t.book_id = s.book_id AND t.tx_id = s.tx_id \
                 WHERE s.book_id = ?1 AND c.path >= ?2 AND c.path < ?2 || char(127) AND t.trashed_on IS NULL \
                   AND (?3 = '' OR t.date >= ?3) AND (?4 = '' OR t.date <= ?4) \
                   {nohy}"
            ),
            params![book_id, path_prefix, from, to],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
    Ok((tx_count, tx_total, split_count, split_total))
}
