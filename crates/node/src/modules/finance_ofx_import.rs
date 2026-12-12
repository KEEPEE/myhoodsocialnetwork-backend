#![cfg(feature = "module-finance")]
//! **WI 346 rez 2 (F19e, G5d):** zápis OFX importu do knihy — `BANKMSGSRSV1`
//! transakcie s **FITID ako kľúčom duplicity**. Prvý rez tej istej karty
//! pridal QIF, CSV má zápis od WI 345; OFX mal doteraz len parser a náhľad
//! (WI 228).
//!
//! # Čo tento rez pridáva a čoho sa nedotýka
//!
//! `POST /m/finance/books/{b}/import/commit` prijala doteraz `.mmb` raw
//! bajtmi (WI 255), CSV (WI 345) a QIF (WI 346) JSON obálkou. Tento rez
//! rozširuje **tú istú routu** o OFX a **žiadnu novú routu nepridáva** —
//! `ROUTES`, `REST_RIGHTS` ani stráž
//! `m131_route_table_and_declared_rights_match_exactly` sa nemenia.
//!
//! Knižnica **nezapisuje sama**. Každá operácia ide cez
//! [`mmex_import::apply_plan`] — tou istou write-cestou ako `.mmb`, CSV aj
//! QIF: append do ledger kanála knihy → `parse_op` → `gate_op` → `apply_op`
//! v **jednej** SQLite transakcii, idempotencia cez deterministické `op_id`
//! + marker `fin_applied_op`, rollback pri akejkoľvek chybe, `batch_id` v
//! `data` každej operácie → `import/undo` (WI 300) funguje aj na OFX dávke.
//! Tento súbor neobsahuje ani jeden `INSERT` ani jedno `transactional`.
//!
//! # D-37: žiadny druhý parser, druhá suma, druhé pravidlo duplikátu
//!
//! OFX stroj je [`finance_ofx::preview_ofx`] a volá sa **priamo** — náhľad
//! aj zápis hovoria to isté o tom istom súbore (rovnaké rozhodnutie ako WI
//! 345 pre CSV a WI 346 rez 1 pre QIF). `parse_amount_i64` (i64 minor
//! units, nikdy `f64`) drží suma, `decimal_from_minor` drží kanonický text
//! s presne mierkou účtu, `mmex_import::derived_uuid_key` drží deriváciu
//! deterministického UUID a mapa chýb write-knižnice je
//! `finance_import_commit::import_error`. Obálku, jej kľúče a chybu
//! cieľového účtu preberáme z CSV rezu (`envelope_invalid`, `string_field`,
//! `one_char`, `account_not_found`, `ENVELOPE_FILE_KEY`).
//!
//! # FITID je kľúč duplicity — a prečo ho marker `fin_applied_op` nedrží
//!
//! Karta: „OFX: rovnaký FITID druhýkrát sa nezapíše.“ Existujúca idempotencia
//! to **nedokáže**: `op_id` sa derivuje z `(book_id, op_type, primárne id,
//! fingerprint obsahu zdroja)` (WI 254, `mmex_import.rs:460`), takže druhý
//! import **tej istej** kópie preskočí, ale druhý import **iného súboru**,
//! ktorý obsahuje ten istý FITID, dostane iný `op_id` a operáciu by sa
//! pokúsil aplikovať. `apply_txn_create` je plain `INSERT` a kľúč
//! `fin_transaction` je `(book_id, tx_id)` (`accounts.rs:93-107`), takže by
//! celá dávka padla na `UNIQUE constraint` →
//! `import_conflict_with_existing_data` (409) s rollbackom — hlasné, ale nie
//! to, čo karta žiada. Merané a doložené: `mmex_mapping.rs:6439` a
//! `finance_wi312_mmex_commit_error_envelope.rs:288` (cross-file `.mmb` so
//! rovnakými `TRANSID`) — aplikácia **neprepisuje a nebumpuje verziu**,
//! zlyhá na kľúči.
//!
//! Rozhodnutie **bez migrácie (D-100)**: `tx_id` je deterministické UUID z
//! `(book_id, "fin_ofx_tx", FITID)` tou istou deriváciou, akou derivuje id
//! `.mmb` aj CSV (WI 348 pridala reťazcovú variantu `derived_uuid_key`).
//! FITID je teda v knihe **recoverable z derivácie**, nie zo stĺpca —
//! žiadny nový stĺpec, žiadna tabuľka. Pred naplánovaním sa pozrieme, či
//! id v knihe už je, a záznam **preskočíme menovito** (`duplicate_fitid_skipped`
//! + záznam `(record_no, fitid, reason)`). Druhý súbor s tým istým FITID
//! preto napíše 0 nových riadkov a povie to menom.
//!
//! Dôsledok, ktorý treba vedieť: marker `fin_applied_op` ostáva pre OFX
//! **druhou** poistkou, nie prvou obranou — pred-check ho predbehne vždy,
//! keď záznam už v knihe je. `skipped_already_applied` preto v OFX odpovedi
//! býva 0 a duplicity počítava `duplicate_fitid_skipped`. Nie je to rozpor:
//! počty v odpovedi opisujú, ktoré pravidlo rozhodlo.
//!
//! # Dva zdroje duplicity, jedno meno
//!
//! * **v rámci súboru:** ten istý FITID dvakrát v jednom súbore. Náhľad (WI
//!   228) pred tým varuje (`ofx_duplicate_fitid`) a **oba záznamy ukáže** —
//!   náhľad nemá úložňu, o duplikáte rozhoduje človek. Zápis rozhoduje
//!   inak: prvý záznam sa plánuje, druhý preskočí (`reason: in_file`),
//!   lebo by v tej istej transakcii zrazil `(book_id, tx_id)`.
//! * **voči knihe:** FITID, ktorého derivované id už v knihe je — z akejkoľvek
//!   predchádzajúcej dávky, z akéhokoľvek súboru (`reason: already_in_book`).
//!   Riadok v koši sa počíta za existujúci: kľúč `(book_id, tx_id)` platí
//!   bez ohľadu na `trashed_on` a vložiť druhý raz ho nedokážeme.
//!
//! Zoznam duplicít v odpovedi je ostromený na [`DUPLICATE_REPORT_LIMIT`]
//! položiek; počítadlo `duplicate_fitid_skipped` je vždy presné.
//!
//! # Miera, sumy a `TRNTYPE` (D-35/D-75/D-135)
//!
//! Mierku diktuje **cieľový účet** (`currency_scale` je zakázaný kľúč
//! obálky); suma sa parsuje `parse_amount_i64` tou istou mierkou a na drôt
//! ide `decimal_from_minor` — presne toľko desatinných miest, koľko účet
//! má, nikdy natvrdo 2. `1500.00` na účte s mierou 0 nie je zaokrúhlenie,
//! to je `ofx_amount_precision` s číslom záznamu a nezapíše sa nič.
//!
//! `TRNTYPE` je v OFX **voľný údaj** — špecifikácia ho nedefinuje uzavreto
//! a banky píšu vlastné hodnoty (`CREDIT`, `DEBIT`, `OTHER`, `BANKFEE`, …).
//! Tento rez ho **nikdy nepoužíva ako filter**: žiadna suma sa nestratí
//! preto, že reťazec typu sme nepoznali. Zapíše sa a hlási sa v
//! `not_imported` (prítomný údaj, ktorý sa nikam neukladá — tá istá
//! doktrína ako `transaction_number` pri QIF). To isté platí pre `NAME`:
//! príjemcu import **nezakladá** a mapovať voľný obchodný popis na
//! existujúceho príjemcu by znamenalo, že ten istý súbor dá v rôznych
//! knihách rôzny výsledok. `NAME` sa preto nezapája do `payee_id` a hlási
//! sa v `not_imported`; `MEMO` ide do poznámky.
//!
//! # Atómovosť a D-127
//!
//! Ktorákoľvek chyba záznamu (zlý dátum, suma, chýbajúci FITID, poznámka
//! nad strop) ukončí commit **skôr, než sa otvorí transakcia** — zápis sa
//! nikdy nezačne, takže nie čo vracať. Interné dôvody (SQL,
//! `ModuleOpError.reason`) idú do `tracing::warn!`, klient dostane doménovú
//! vetu s číslom záznamu. Kód obálky je `import_ofx_record_invalid` —
//! OFX záznamy sú bloky `STMTTRN`, nie fyzické riadky, a číslo je **totožné
//! s číslom záznamu náhľadu** (rovnaké rozhodnutie ako `import_qif_record_invalid`).

use std::collections::HashSet;

use axum::http::StatusCode;
use myhsn_core::modules::ModuleLimits;
use myhsn_core::record::from_hex;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};

use crate::api::{ApiError, SharedStore};

use super::finance;
use super::finance::mmex_import::{self, OpSpec};
use super::finance_csv_import::{
    account_not_found, envelope_invalid, one_char, string_field, ENVELOPE_FILE_KEY,
};
use super::finance_import_commit::import_error;
use super::finance_import_preview::{clip, detect_format, ImportFormat, MAX_IMPORT_BYTES};
use super::finance_ofx::{preview_ofx, OfxPreview, OfxSettings};

/// Povolené kľúče OFX obálky. Neznámy kľúč je menovitá chyba, nie tiché
/// prehltnutie (rovnaká doktrína ako `reject_unknown_keys`, WI 162).
/// `date_format` tu **nie je** — dátum OFX má jeden tvar (`YYYYMMDD…`) a
/// parser ho nijak nenastavuje; poslať ho znamená splašiť klienta, nie
/// nastaviť parser.
const ENVELOPE_KEYS: [&str; 3] = [ENVELOPE_FILE_KEY, "account_id", "decimal_sep"];

/// Kľúče, ktoré klient **nesmie** poslať: mierku diktuje účet (D-75).
const FORBIDDEN_KEYS: [&str; 1] = ["currency_scale"];

/// Strop dĺžky poznámky — prevzatý od brány (`fin_transaction.note`);
/// kontroluje sa tu len preto, aby veta niesla číslo záznamu (vzor WI 346).
const NOTE_LIMIT: usize = 500;

/// Zoznam duplicít v odpovedi sa ostromí sem, aby odpoveď nemohla rásť s
/// veľkosťou súboru. Počítadlo `duplicate_fitid_skipped` ostromené nie je.
const DUPLICATE_REPORT_LIMIT: usize = 50;

/// Rozšírené telo `import/commit` pre OFX.
#[derive(Debug)]
pub struct OfxCommitRequest {
    /// Dekódované bajty OFX súboru — presne to, z čoho sa počíta
    /// `file_fingerprint` aj derivácia `tx_id`.
    pub file: Vec<u8>,
    /// Cieľový účet (UUID). OFX menuje bankový účet exportéra
    /// (`BANKACCTFROM`), nie účet v knihe; ten menuje obálka.
    pub account_id: String,
    /// Desatinný znak a strop záznamov. `currency_scale` sa prepíše mierkou
    /// účtu (D-75).
    pub settings: OfxSettings,
}

/// Rozpoznanie OFX obálky **z tela** `import/commit`.
///
/// `Ok(None)` je kľúčové pre spätnú kompatibilitu: telo, ktoré nie je JSON
/// objekt s hex kľúčom `file`, alebo ktorého dekódovaný súbor **nie je OFX**,
/// nie je naša vec — QIF a CSV vetva s ním naložia presne ako doteraz.
/// Rozhoduje **obsah** súboru tou istou detekciou ako náhľad
/// (`detect_format`). Vetva musí bežať **skôr** než CSV: CSV `parse_envelope`
/// berie ktorúkoľvek JSON obálku s kľúčom `file` a nepozrie do súboru,
/// preto všetky vetvy, ktoré rozhodujú podľa obsahu, predchádzajú CSV.
pub fn parse_envelope(body: &[u8]) -> Result<Option<OfxCommitRequest>, ApiError> {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return Ok(None);
    };
    let Some(object) = value.as_object() else {
        return Ok(None);
    };
    let Some(file_hex) = object.get(ENVELOPE_FILE_KEY).and_then(Value::as_str) else {
        return Ok(None);
    };
    // Neplatný hex obálku **neprevzímame**: CSV vetva ju odmietne menovito
    // (`import_commit_file_undecodable`) a dve abecedy pre tú istú chybu je
    // presne to, čomu D-37 bráni.
    let Some(file) = from_hex(file_hex.trim()) else {
        return Ok(None);
    };
    if detect_format(&file) != ImportFormat::Ofx {
        return Ok(None);
    }
    // Od tohto miesta je obálka naša: neznámy kľúč nesmie zmiznúť ticho.
    for key in object.keys() {
        if ENVELOPE_KEYS.contains(&key.as_str()) {
            continue;
        }
        if FORBIDDEN_KEYS.contains(&key.as_str()) {
            return Err(envelope_invalid(format!(
                "kľúč `{key}` obálka nepripúšťa — mierku meny diktuje cieľový účet, nie klient (D-75)"
            )));
        }
        return Err(envelope_invalid(format!(
            "neznámy kľúč obálky `{key}` (dovolené: {})",
            ENVELOPE_KEYS.join(", ")
        )));
    }

    let account_id = string_field(object, "account_id")?.to_string();
    let mut settings = OfxSettings::default();
    if let Some(d) = object.get("decimal_sep") {
        settings.decimal_sep = one_char(d, "decimal_sep")?;
    }
    Ok(Some(OfxCommitRequest {
        file,
        account_id,
        settings,
    }))
}

/// Menovitá veta o chybnom **zázname** s číslom záznamu (D-127). Kód je kód
/// zo stroja OFX (`ofx_bad_date`, `ofx_amount_precision`,
/// `ofx_missing_fitid`, …) alebo kód tohto rezu (`ofx_note_too_long`, …).
fn record_invalid(record_no: usize, code: &str, detail: &str) -> ApiError {
    ApiError::coded(
        StatusCode::BAD_REQUEST,
        format!("záznam {record_no}: {code}: {}", clip(detail, 300)),
        "import_ofx_record_invalid",
    )
}

/// Zlyhanie štruktúry OFX — **tá istá obálka ako náhľadová ruta**
/// (`import_parse_failed`, `ofx: <Display>`), aby náhľad a commit o tom
/// istom súbore nerozprávali dvoma slovníkmi.
fn parse_failed(detail: &str) -> ApiError {
    ApiError::coded(
        StatusCode::BAD_REQUEST,
        format!("ofx: {}", clip(detail, 300)),
        "import_parse_failed",
    )
}

/// `tx_id` z FITID: **jedno** pravidlo na jednom mieste (D-37) —
/// `derived_uuid_key` je tá istá derivácia, akou `.mmb` a CSV derivujú svoje
/// deterministické id. FITID je reťazec, preto reťazcová varianta, nie
/// strata presnosti cez medziprepočet na i64.
fn tx_id_of(book_id: &str, fitid: &str) -> String {
    mmex_import::derived_uuid_key(book_id, "fin_ofx_tx", fitid)
}

/// Existuje už v knihe transakcia s týmto id? **Bez filtra koša** — kľúč
/// `(book_id, tx_id)` platí aj pre odhlásený riadok a druhý vklad by padol
/// na `UNIQUE`; ticho ho obísť by znamenalo zapsať ten istý FITID dvakrát.
fn tx_exists(conn: &Connection, book_id: &str, tx_id: &str, record_no: usize) -> Result<bool, ApiError> {
    conn.prepare_cached("SELECT 1 FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2 LIMIT 1")
        .and_then(|mut s| {
            s.query_row(params![book_id, tx_id], |_| Ok(()))
                .optional()
        })
        .map(|row| row.is_some())
        .map_err(|e| {
            // **D-127:** SQL dôvod patrí do logu, klient doménovú vetu.
            tracing::warn!(reason = %e, "ofx import: hľadanie transakcie podľa FITID zlyhalo");
            record_invalid(
                record_no,
                "ofx_record_lookup_failed",
                "overenie, či záznam už v knihe je, zlyhalo",
            )
        })
}

/// Plán + počty. `ops` sú `txn_create`; duplicity majú dve príčiny, ktoré
/// odpoveď menuje, lebo klient potrebuje vedieť, **či** má súbor poslať
/// znova (iný súbor s tým istým FITID) alebo nie.
struct OfxPlan {
    ops: Vec<OpSpec>,
    /// Duplicity podľa príčiny — `(record_no, fitid, reason)`.
    duplicates: Vec<(usize, String, &'static str)>,
    /// `NAME` a `TRNTYPE` sú údaje súboru, ktoré sa nikam neukladajú;
    /// hlásia sa, aby ich prítomnosť nezmizla ticho (vzor WI 345/346).
    n_names: usize,
    n_trntypes: usize,
}

/// Náhľad → plán operácií + počty. **Všetko čítanie** prebieha v bloku,
/// ktorý drží zámok; write-cesta si vezme zámok až potom (inak deadlock —
/// rovnaké poradie ako `finance_csv_import::commit_csv` / `commit_qif`).
fn build_plan(
    conn: &Connection,
    book_id: &str,
    req: &OfxCommitRequest,
    preview: &OfxPreview,
    scale: u8,
) -> Result<OfxPlan, ApiError> {
    let mut plan = OfxPlan {
        ops: Vec::with_capacity(preview.records.len()),
        duplicates: Vec::new(),
        n_names: 0,
        n_trntypes: 0,
    };
    // FITID naplánovaný v TÉTO dávke — druhý výskyt v tom istom súbore by
    // zrazil `(book_id, tx_id)` v tej istej transakcii a zrolil celú dávku.
    let mut planned: HashSet<&str> = HashSet::new();

    for record in &preview.records {
        if !record.name.is_empty() {
            plan.n_names += 1;
        }
        if !record.trntype.is_empty() {
            plan.n_trntypes += 1;
        }
        // Strop poznámky stráže aj brána, ale tá nepozná číslo záznamu. Tu
        // je veta s číslom (D-127) a zápis sa vôbec nezačne.
        if record.memo.chars().count() > NOTE_LIMIT {
            return Err(record_invalid(
                record.record_no,
                "ofx_note_too_long",
                &format!("poznámka má viac ako {NOTE_LIMIT} znakov"),
            ));
        }

        // ---- FITID: kľúč duplicity (karta, G5d) --------------------------
        if !planned.insert(record.fitid.as_str()) {
            plan.duplicates
                .push((record.record_no, record.fitid.clone(), "in_file"));
            continue;
        }
        let tx_id = tx_id_of(book_id, &record.fitid);
        if tx_exists(conn, book_id, &tx_id, record.record_no)? {
            plan.duplicates
                .push((record.record_no, record.fitid.clone(), "already_in_book"));
            continue;
        }

        // ---- zápis -------------------------------------------------------
        // D-35/D-75: suma vznikla v `parse_amount_i64` ako i64 minor units a
        // na drôt ide kanonickým textom s presne mierkou účtu; uzlový
        // `amount_to_minor` z neho dostane tú istú i64 hodnotu.
        plan.ops.push(OpSpec {
            op_type: "txn_create",
            data: json!({
                "tx_id": tx_id,
                "account_id": req.account_id,
                "date": format!("{:04}-{:02}-{:02}", record.year, record.month, record.day),
                "amount": mmex_import::decimal_from_minor(record.amount_i64, u32::from(scale)),
                // OFX nemá kategóriu ani referenciu na príjemcu v knihe —
                // `NAME` je voľný popis, nie `payee_id` (hlavička modulu).
                "category_id": Value::Null,
                "payee_id": Value::Null,
                "note": record.memo,
            }),
        });
    }
    Ok(plan)
}

/// **ZÁPIS:** OFX → plán → [`mmex_import::apply_plan`] — tá istá atomická
/// write-cesta ako `.mmb`, CSV aj QIF, s `batch_id` pre `import/undo`
/// (WI 300).
pub fn commit_ofx(
    store: &SharedStore,
    limits: &ModuleLimits,
    author: &[u8; 32],
    book_id: &str,
    req: &OfxCommitRequest,
) -> Result<Value, ApiError> {
    // (1) Miera meny cieľového účtu — jediný zdroj mierky (D-75/D-135).
    // (2) `preview_ofx` — celý stroj náhľadu. Per-záznamové chyby sa
    //     zbierajú; ak je čo i len jedna, commit končí skôr, než sa otvorí
    //     transakcia.
    // (3) Plán + FITID dedup voči knihe.
    let (scale, preview, plan) = {
        let guard = crate::api::lock(store);
        let conn = guard.read_conn();
        let account = finance::accounts::account_row(conn, book_id, &req.account_id)
            .map_err(|e| {
                // **D-127:** `ModuleOpError.reason` vie niesť SQL úryvok —
                // ten patrí do logu, nie na drôt.
                tracing::warn!(reason = %e.reason, "ofx import: čítanie cieľového účtu zlyhalo");
                ApiError::coded(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "cieľový účet sa nepodarilo prečítať",
                    "import_account_unreadable",
                )
            })?
            .ok_or_else(|| account_not_found(&req.account_id))?;
        if account.3.is_some() {
            return Err(account_not_found(&req.account_id));
        }
        let scale = account.1;
        let mut settings = req.settings.clone();
        settings.currency_scale = scale as usize;
        let preview = preview_ofx(&req.file, &settings).map_err(|e| parse_failed(&e.to_string()))?;
        if let Some(first) = preview.errors.first() {
            let mut detail = format!(
                "záznam {}: {}: {}",
                first.record_no,
                first.code,
                clip(&first.detail, 300)
            );
            if preview.errors.len() > 1 {
                detail.push_str(&format!(
                    " (chybných záznamov je {} — nezapíše sa nič)",
                    preview.errors.len()
                ));
            }
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                detail,
                "import_ofx_record_invalid",
            ));
        }
        let plan = build_plan(conn, book_id, req, &preview, scale)?;
        (scale, preview, plan)
    };

    if plan.ops.is_empty() && preview.total_records == 0 {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "súbor neobsahuje ani jeden záznam `STMTTRN` — nie je čo zapisovať",
            "import_ofx_no_rows",
        ));
    }

    // (4) ZÁPIS — append → parse_op → gate_op → apply_op v jednej
    //     transakcii, idempotencia cez `fin_applied_op` (WI 250/345/346).
    //     Ak plán neobsahuje ani jednu operáciu, všetky záznamy boli
    //     FITID duplicity: nič sa nepamätá, nič sa nepíšu, odpoveď to povie
    //     menom (karta: „rovnaký FITID druhýkrát sa nezapíše“).
    let batch = finance::uuid_v4();
    let fingerprint = blake3::hash(&req.file).to_hex().to_string();
    let (applied, skipped) = if plan.ops.is_empty() {
        (0, 0)
    } else {
        mmex_import::apply_plan(store, limits, author, book_id, &batch, &plan.ops, &fingerprint, None, &[])
            .map_err(import_error)?
    };

    // (5) Odpoveď: tvar `.mmb`/CSV/QIF commitu (rovnaké kľúče, rovnaký
    //     význam) plus aditívne polia OFX.
    let mut per_table = Map::new();
    if !plan.ops.is_empty() {
        per_table.insert("fin_transaction".to_string(), json!(plan.ops.len()));
    }
    let mut not_imported = Map::new();
    if plan.n_names > 0 {
        not_imported.insert("payee_name".to_string(), json!(plan.n_names));
    }
    if plan.n_trntypes > 0 {
        not_imported.insert("transaction_type".to_string(), json!(plan.n_trntypes));
    }
    let duplicates: Vec<Value> = plan
        .duplicates
        .iter()
        .take(DUPLICATE_REPORT_LIMIT)
        .map(|(record_no, fitid, reason)| {
            json!({"record_no": record_no, "fitid": fitid, "reason": reason})
        })
        .collect();
    Ok(json!({
        "book_id": book_id,
        "batch": batch,
        "detected_format": "ofx",
        "ofx_format": preview.format.as_str(),
        "size_bytes": req.file.len(),
        "limit_bytes": MAX_IMPORT_BYTES,
        "file_fingerprint": fingerprint,
        "applied": applied,
        "skipped_already_applied": skipped,
        "ops_total": plan.ops.len(),
        "per_table": per_table,
        "not_imported": not_imported,
        "account_id": req.account_id,
        "currency_scale": scale,
        "records_total": preview.total_records,
        "duplicate_fitid_skipped": plan.duplicates.len(),
        "duplicate_fitids": duplicates,
    }))
}
