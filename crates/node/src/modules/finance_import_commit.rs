#![cfg(feature = "module-finance")]
//! **WI 255 (F19d, D-144):** REST `POST /m/finance/books/{b}/import/commit` —
//! zápis importu do kníh cez REST. Handler je **tenká brána** nad
//! existujúcou write-knižnicou [`super::finance::mmex_import::import_mmb`]
//! (WI 250): **žiadna nová business logika** — limit tela → detekcia
//! formátu → rola → `import_mmb` → štruktúrovaná odpoveď s počtami.
//!
//! # Prečo len napojenie
//!
//! Zápis už existuje ako knižnica a už spĺňa kontrakt karty WI 250:
//! všetky operácie idú cez `fin.op` do ledger kanála knihy + `parse_op` +
//! `gate_op` + `apply_op` v **jednej** SQLite transakcii
//! (`store.transactional`), neúspech zroluje celú transakciu (žiadne
//! polozapísané dáty) a idempotencia drží cez deterministické `op_id` +
//! marker `fin_applied_op` (D-35). Tento rez k tomu nepridáva ani jeden
//! `INSERT`; iba prekladá HTTP telo na argumenty knižnice a späť na JSON.
//!
//! # Limity (dve stráže, dva kódy — rovnako ako WI 251)
//!
//! Globálny `api::GLOBAL_BODY_LIMIT_BYTES` (2 MiB) sa **nezvyšuje**. Routa
//! dostáva transportný strop `IMPORT_TRANSPORT_LIMIT_BYTES` cez
//! `crate::api::route_body_limit` (NIE surové `DefaultBodyLimit::max`), a
//! v handleri stráži `MAX_IMPORT_BYTES` s menovitým kódom
//! `import_file_too_large`. **Rozhodnutie k N1 (viažuci limit pre commit):**
//! záväzný je **routový strop `MAX_IMPORT_BYTES` = 32 MiB**, nie TOML
//! `[mmex] max_file_bytes` (64 MiB, default z WI 217) — `.mmb` sa otvára
//! `open_mmb_readonly(&tmp, MAX_IMPORT_BYTES)`, teda prísnejší limit
//! vyhráva zámerné (rovnaké rozhodnutie ako na preview rute WI 251,
//! M1 N1/#3076). Konštanty **znovupoužívame z `finance_import_preview`**
//! (jeden zdroj pravdy; jeho súbor tento rez nemení).
//!
//! # Formát
//!
//! Commit zapisuje `.mmb` **raw bajtmi** (write-knižnica MMEX → knihy, WI
//! 255) a **csv / qif / ofx JSON obálkou** — WI 345, WI 346 rez 1 a WI 346
//! rez 2. Každá textová vetva je samostatný modul (`finance_csv_import`,
//! `finance_qif_import`, `finance_ofx_import`) a všetky tri končia v tej
//! istej write-knižnici. Detekciu znovupoužívame z WI 251 (`detect_format`).
//! Rozpoznaný ale nezapísateľný formát (`xml`) má menovitý kód
//! `import_format_unsupported` — nie `import_format_unknown`, lebo
//! formát POZNÁME, len ho táto ruta nezapisuje (abeceda `*_unsupported`
//! už v module je: `import_version_unsupported`, `archive_format_unsupported`).
//! Nerozpoznaný formát ostáva `import_format_unknown` (WI 251).
//!
//! # Rolová matica (fail-closed)
//!
//! `finance::require_manager(&store, &book_id, &who.account, "import_commit")`:
//! nečlen / neznáma kniha → 404 `book_not_found`, member/reader/accountant
//! → 403 `not_manager` (owner + Správca áno). **Rovnaká abeceda ako WI
//! 251/252, žiadny nový slovník pre práva.** Práva skôr než práca s telom
//! (vzor `media::upload_media`, WI 251).
//!
//! # Audit (prečo stačia existujúce mechanizmy, D-100)
//!
//! Každý **úspešný** commit zanechá stopu v tom istom úložni, v ktorom je
//! pravda o knihe: `records` (append `FinOp` do ledger kanála knihy —
//! kto=`by` hex účtu, kedy=`ts`, čo=`type`+`data`, `op_id`) a
//! `fin_applied_op` (idempotenčný marker per `op_id`). To je tá istá stopa
//! ako pri každom `fin.op` zápise (D-35) — nová tabuľka `fin_import_audit`
//! by bola druhá kópia pravdy a **migrácia bez OK M2 (D-100)**; preto
//! žiadna nová tabuľka. **Zlyhaný** commit nezanechá žiadny riadok — to je
//! vlastnosť rollbacku (karta (5)), výsledok nesie menovitý kód v odpovedi
//! a `file_fingerprint` (blake3 uploadu) v odpovedi identifikuje zdroj.
//! **WI 399:** o markeri `fin_applied_op` však nerozhodujú bajty, ale obsah
//! tabuliek — odpoveď preto nesie aj `content_fingerprint`
//! (`mmex_import::source_fingerprint`, vstup derivácie `op_id`).
//! Pozn.: WI 254 (MR 130!166) pridáva fingerprint zdroja do derivácie
//! `op_id` — ak je mimo main, kríženie je doložené na karte; tento rez
//! `mmex_import.rs` nemení.
//!
//! # Priebeh v % (WI 564, MYHSN-94 medzera — aditívne, D-69)
//!
//! Mmb cesty commitu (raw bajty, mmb obálka WI 354, `converted_ref`
//! WI 555) dostali priebeh: write-knižnica reportuje `(pct, processed,
//! total)` po každom prekročení percentuálnej hranice a handler to
//! pushuje **existujúcim** WS mechanizmom — MsgType 12 `ImportProgress`
//! za client capom `"import_progress"` (modul `finance_import_progress`,
//! vrstvy `WsBroadcaster`/`PushGate`). REST odpoveď sa nemení
//! (byte-pinned fixtúra WI 308 platí); csv/qif/ofx vetvy priebeh nemajú
//! — karta 564 siaha len na `.mmb`.

use std::path::PathBuf;

use axum::body::Bytes;
use axum::extract::{Extension, Path as AxPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use myhsn_core::modules::ModuleLimits;
use serde_json::{json, Value};

use crate::api::ApiError;

use super::finance;
use super::finance_import_preview::{
    detect_format, emb_unsupported, ImportFormat, IMPORT_TRANSPORT_LIMIT_BYTES,
    MAX_IMPORT_BYTES,
};
use super::finance_mmex::{open_mmb_readonly, MmbReaderError};
use super::finance_mmex_attachments::{parse_mmb_zip_envelope, zip_error, MmbZipEnvelope};
use super::ModuleRouterState;
use crate::plugins::PluginRuntime;

/// Routa modulu — napojená do `finance::router()` rovnakým vzorom ako
/// preview (WI 251) a export (WI 252). `route_body_limit` platí len pre
/// tento `MethodRouter`; zvyšok `/m/finance/*` ostáva na globálnom stope.
pub fn router() -> Router<ModuleRouterState> {
    Router::new()
        .route(
            "/m/finance/books/{b}/import/commit",
            post(commit_import).layer(axum::middleware::from_fn_with_state(
                IMPORT_TRANSPORT_LIMIT_BYTES,
                crate::api::route_body_limit,
            )),
        )
}

/// Skrátenie cudzej správy na rozumnú dĺžku; strhnutie je povedané.
fn clip(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}… (strhnuté)", &text[..end])
}

/// Dočasný súbor uploadu (rovnaký vzor ako WI 251; jeho `MmbTempFile` je
/// súkromný a jeho súbor tento rez nemení). Maže sa pri opustení handlerova
/// v každej vetve. Prípona `.mmb` je zámerná — `open_mmb_readonly` odmieta
/// `.emb` podľa prípony; o obsahu rozhoduje magic, nie prípona.
struct MmbTempFile {
    path: PathBuf,
}

impl MmbTempFile {
    fn new(name: &str, bytes: &[u8]) -> Result<Self, ApiError> {
        let path = std::env::temp_dir().join(format!("myhsn-wi255-{name}.mmb"));
        std::fs::write(&path, bytes).map_err(|e| {
            ApiError::coded(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("upload sa nepodarilo dočasne uložiť: {}", clip(&e.to_string(), 200)),
                "import_file_unreadable",
            )
        })?;
        Ok(Self { path })
    }
}

impl Drop for MmbTempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Menovité kódy chýb čítačky `.mmb` (D-64) — rovnaká abeceda ako WI 251.
fn mmb_error(e: MmbReaderError) -> ApiError {
    match e {
        MmbReaderError::FileTooLarge {
            size_bytes,
            limit_bytes,
            ..
        } => ApiError::too_large_with_code(
            format!("súbor {size_bytes} B prekráča limit {limit_bytes} B"),
            "import_file_too_large",
            limit_bytes,
        ),
        // **WI 547:** rovnaký menovaný kód ako obsahová detekcia
        // `EncryptedMmb` (jedna pravda, jeden názov pre FE).
        MmbReaderError::EncryptedNotSupported { .. } => emb_unsupported(),
        MmbReaderError::NotPlainSqlite { .. } => ApiError::coded(
            StatusCode::BAD_REQUEST,
            "súbor neobsahuje hlavičku plain SQLite 3 — nie je to .mmb",
            "import_file_unreadable",
        ),
        MmbReaderError::IntegrityCheckFailed { report, .. } => ApiError::coded(
            StatusCode::BAD_REQUEST,
            format!(
                "poškodená .mmb databáza (PRAGMA integrity_check): {}",
                clip(&report, 300)
            ),
            "import_file_unreadable",
        ),
        MmbReaderError::NewerVersionUnsupported {
            version,
            max_supported,
            ..
        } => ApiError::coded(
            StatusCode::BAD_REQUEST,
            format!("súbor je z novšieho MMEX: verzia DB {version} > podporovaná {max_supported}"),
            "import_version_unsupported",
        ),
        MmbReaderError::VersionUnknown { .. } => ApiError::coded(
            StatusCode::BAD_REQUEST,
            "verziu .mmb nie je zistiť (PRAGMA user_version ani údaj DATAVERSION v informačnej tabuľke)",
            "import_file_unreadable",
        ),
        MmbReaderError::Io { message, .. } | MmbReaderError::Sqlite { message, .. } => {
            ApiError::coded(
                StatusCode::BAD_REQUEST,
                format!("súbor sa nedá prečítať: {}", clip(&message, 300)),
                "import_file_unreadable",
            )
        }
    }
}

/// Menovité kódy write-knižnice (D-64): `import_op_shape_rejected`,
/// `import_op_gate_rejected`, `import_conflict_with_existing_data`,
/// `import_failed_rolled_back`, `book_not_found`, `mmex_*`. Status len
/// rozlišuje, čo klient môže opakovať; **kód nemeníme** — knižnica je
/// jediný zdroj pravdy. `pub(crate)` (WI 345): CSV commit volá tú istú
/// write-knižnicu a potrebuje tú istú mapu chýb — druhá mapa by bola
/// druhá pravda o tom istom zlyhaní (D-37).
pub(crate) fn import_error(e: finance::mmex_import::ImportError) -> ApiError {
    let status = match e.code {
        "book_not_found" => StatusCode::NOT_FOUND,
        // **WI 354:** `import_attachments_media_conflict` je konflikt so
        // stavom knihy (pod media id už sedí iný obsah), nie chyba dopytu —
        // rovnaká rodina ako `import_conflict_with_existing_data`.
        "import_conflict_with_existing_data" | "import_attachments_media_conflict" => {
            StatusCode::CONFLICT
        }
        _ => StatusCode::BAD_REQUEST,
    };
    ApiError::coded(status, clip(&e.detail, 500), e.code)
}

/// Limity modulu pre rozšírené telá (CSV WI 345, QIF WI 346) — tá istá
/// udalosť ako pri REST `submit`. Zámierne v samostatnom bloku: zámok
/// úložne sa uvoľní SKÔR, než si ho write-knižnica `apply_plan` vezme sama
/// (inak deadlock). Dve vetvy, jeden zdroj limitov (D-37).
fn module_limits(st: &ModuleRouterState) -> ModuleLimits {
    let store = crate::api::lock(&st.store);
    st.modules.limits(&store, finance::FIN_ID)
}

/// `POST /m/finance/books/{b}/import/commit` — raw bajty `.mmb` telom.
///
/// Poradie krokov nie je kozmetika: **práva skôr než práca s telom**
/// (vzor WI 251 / `media::upload_media`), aby neoprávnený volajúci
/// nespúšťal parsovanie cudzieho súboru ani zápis.
async fn commit_import(
    State(st): State<ModuleRouterState>,
    Extension(rt): Extension<PluginRuntime>,
    Extension(ws): Extension<Option<crate::ws::WsBroadcaster>>,
    headers: HeaderMap,
    AxPath(book_id): AxPath<String>,
    body: Bytes,
) -> Result<Response, ApiError> {
    // (1) Kniha + rola (fail-closed). Zámierne v samostatnom bloku:
    //     zámok úložne sa uvoľní SKÔR, než knižnica `import_mmb` zámok
    //     zoberie sama (inak deadlock).
    let author = {
        let store = crate::api::lock(&st.store);
        let who = finance::caller(&store, &headers)?;
        finance::require_manager(&store, &book_id, &who.account, "import_commit")?;
        who.account
    };

    // (2) Veľkosť: prázdne telo a strop routy s menom kódu a POČTOM BAJTOV.
    if body.is_empty() {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "telo uploadu je prázdne",
            "import_empty_body",
        ));
    }
    if body.len() > MAX_IMPORT_BYTES {
        return Err(ApiError::too_large_with_code(
            format!(
                "upload {} B prekráča limit routy {MAX_IMPORT_BYTES} B",
                body.len()
            ),
            "import_file_too_large",
            MAX_IMPORT_BYTES as u64,
        ));
    }

    // (3) Detekcia z obsahu (WI 251). Commit zapisuje `.mmb` **raw bajtmi**,
    //     **CSV JSON obálkou** (WI 345), **QIF JSON obálkou** (WI 346 rez 1)
    //     a **OFX JSON obálkou** (WI 346 rez 2).
    //     Poradie nie je kozmetika, to je spätná kompatibilita:
    //       a) `SQLite format 3\0` → existujúca vetva, bajt od bajtu bez
    //          zmeny (stráže WI 255/308 merajú tú istú cestu);
    //       b) JSON objekt s hex kľúčom `file` → vetva podľa **obsahu**
    //          dekódovaného súboru, tou istou `detect_format` ako náhľad:
    //          OFX, QIF (`!Type:`), potom CSV. OFX a QIF pred CSV je tá
    //          istá voľba ako v `detect_format` a stráž
    //          `wi251_detect_qif_pred_csv` ju nesmie stratiť; CSV vetva
    //          berie ktorúkoľvek JSON obálku s kľúčom `file` a do súboru
    //          nepozrie, preto všetky vetvy rozhodujúce podľa obsahu
    //          predchádzajú. Ktorá vetva súbor **nepozná**, vráti `Ok(None)`
    //          a pustí ho ďalej — žiadna si cudziu obálku nevezme
    //          (stráž `wi346_ofx_vetva_nezoberie_qif_anicsv_obalku`);
    //       c) inak tá istá menovitá chyba ako doteraz — stráž
    //          `wi255_commit_csv_hlasia_import_format_unsupported_a_db_sa_nezmeni`
    //          posielava hrubý CSV text, ktorý nie je JSON objekt, takže
    //          padá presne sem a správanie sa mu nemení. QIF ani OFX bez
    //          obálky padá sem tiež: súbory neobsahujú cieľový účet a bez
    //          neho nie je kam zapisovať (stráže `wi346_hruby_qif_text_…`,
    //          `wi346_hruby_ofx_text_…`).
    let format = detect_format(&body);
    // **WI 547:** šifrovaný `.emb` — menovitá chyba `emb_unsupported` pred
    // akýmkoľvek pokusom o zápis: nič sa nezapíše do DB, súbor sa neotvára
    // a heslo sa nikam nedostane. Rovnaký kód ako náhľad (jedna pravda).
    if format == ImportFormat::EncryptedMmb {
        return Err(emb_unsupported());
    }

    // **WI 555 (F21-B, aditívne — D-69):** obálka s `converted_ref`
    // (namiesto `file`) — súbor už prešiel doplnkom a overením
    // (`finance_plugin_convert::validate_plugin_output`); commit je nad
    // ref súborom **tou istou write-knižnicou** ako raw `.mmb` vetva
    // (`commit_mmb_bytes`, D-37). Ref je viazaný na knihu aj volajúceho
    // (cudzí/cudzia kniha → `converted_ref_expired`).
    if let Some(ref_id) =
        super::finance_plugin_convert::parse_converted_ref_envelope(&body)?
    {
        let bytes = rt.consume_converted_ref(&ref_id, &book_id, &author)?;
        return commit_mmb_bytes(&st, &author, &book_id, &bytes, &ws).await;
    }

    if format != ImportFormat::Mmb {
        // **WI 354 (F19c BE):** mmb obálka — `file` (hex `.mmb`) + voliteľné
        // `attachments_zip` (hex ZIP priečinka príloh). Parser rozozná LEN
        // obálky, ktorých `file` je plain SQLite; ostatné padajú späť za
        // existujúce vetvy (csv/qif/ofx obálky a raw bajty ostávajú bajt od
        // bajtu rovnaké — stráž `wi354_*`).
        if let Some(env) = parse_mmb_zip_envelope(&body)? {
            return commit_mmb_zip(&st, author, &book_id, env, &ws);
        }
        if let Some(request) = super::finance_ofx_import::parse_envelope(&body)? {
            let limits = module_limits(&st);
            let outcome =
                super::finance_ofx_import::commit_ofx(&st.store, &limits, &author, &book_id, &request)?;
            return Ok(Json(outcome).into_response());
        }
        if let Some(request) = super::finance_qif_import::parse_envelope(&body)? {
            let limits = module_limits(&st);
            let outcome =
                super::finance_qif_import::commit_qif(&st.store, &limits, &author, &book_id, &request)?;
            return Ok(Json(outcome).into_response());
        }
        if let Some(request) = super::finance_csv_import::parse_envelope(&body)? {
            let limits = module_limits(&st);
            let outcome =
                super::finance_csv_import::commit_csv(&st.store, &limits, &author, &book_id, &request)?;
            return Ok(Json(outcome).into_response());
        }
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            format!(
                "formát {} táto ruta nezapisuje (commit zapisuje mmb raw bajtmi a csv/qif/ofx JSON obálkou; náhľad ostatných má import/preview)",
                format.label()
            ),
            "import_format_unsupported",
        ));
    }

    // (4)–(7): write cesta je zdieľaná s WI 555 vetvou `converted_ref`
    // (`commit_mmb_bytes` nižšie — D-37, jeden write path, jeden tvar
    // odpovede).
    commit_mmb_bytes(&st, &author, &book_id, &body, &ws).await
}

/// Spoločný chvost commitu `.mmb`: dočasný súbor → `open_mmb_readonly` →
/// limity modulu + mierka knihy → `import_mmb` → štruktúrovaná odpoveď.
/// Volá ho raw bajtová vetva (WI 255) aj `converted_ref` vetva (WI 555).
///
/// **WI 564 (MYHSN-94 medzera):** `ws` je rukoväť existujúceho WS pushu —
/// sink priebehu (`finance_import_progress::ws_progress_sink`) z nej
/// dostáva MsgType 12 `ImportProgress` pre relácie s capom
/// `"import_progress"`. REST odpoveď sa nemení; priebeh je aditívny
/// (D-69), write-knižnica o transporte nevie (D-37).
async fn commit_mmb_bytes(
    st: &ModuleRouterState,
    author: &[u8; 32],
    book_id: &str,
    bytes: &[u8],
    ws: &Option<crate::ws::WsBroadcaster>,
) -> Result<Response, ApiError> {
    // (4) Dočasný súbor → read-only otvorenie (magic → READ_ONLY →
    //     integrity_check → verijná stena, doc 1019 §1–§2). Viažuci limit
    //     je strop routy, NIE TOML `[mmex] max_file_bytes` (rozhodnutie N1,
    //     hlavička modulu).
    let batch = finance::uuid_v4();
    let tmp = MmbTempFile::new(&batch, bytes)?;
    let file = open_mmb_readonly(&tmp.path, MAX_IMPORT_BYTES as u64).map_err(mmb_error)?;

    // (5) Limity modulu (rovnaký zdroj ako REST submit, rest_accounts).
    // **WI 390:** v tom istom bloku sa číta aj mierka meny knihy — `.mmb`
    // odpoveď dostáva aditívne pole `currency_scale` (aditívne, D-69: nič
    // sa nemaže ani nepremenováva). V CSV vetve diktuje mierku cieľový
    // účet; `.mmb` nemá jeden cieľový účet, takže diktuje kniha —
    // `fin_book.currency_scale`, ten istý stĺpec, z ktorého číta kontrolu
    // sumy brána `fin.op` (`book_currency_scale`).
    // **Pozor pre FE (M2 pozn. 1 k 130!234):** toto je mierka **knihy**, nie
    // účtu. V `.mmb` môžu účty niesť rôzne mierky, takže FE nesmie tento
    // kľúč použiť na formátovanie per-účtových sumát — na to má mierku účtu.
    let (limits, book_scale) = {
        let store = crate::api::lock(&st.store);
        let limits = st.modules.limits(&store, finance::FIN_ID);
        let scale = finance::book_row(store.read_conn(), book_id)?
            .and_then(|book| book["currency_scale"].as_i64())
            .ok_or_else(|| {
                // Defenzíva: existenciu knihy už overila `require_manager`
                // v kroku (1); táto veta je len keby sa medzičasom kniha
                // stratila. Doménová veta, interný názov schémy na drôt nejde.
                ApiError::coded(
                    StatusCode::NOT_FOUND,
                    "kniha sa nepodarilo prečítať",
                    "book_not_found",
                )
            })?;
        (limits, scale)
    };

    // (6) ZÁPIS — celá business logika je v knižnici WI 250: jedna
    //     transakcia, idempotencia cez `op_id` + `fin_applied_op`,
    //     rollback pri akejkoľvek chybe. **WI 564:** write-knižnica
    //     dostáva sink priebehu — po každom prekročení percentuálnej
    //     hranice pushne `ImportProgress` (MsgType 12) reláciám s capom
    //     `"import_progress"`; bez WS rukoväte je sink tichý.
    let mut sink = super::finance_import_progress::ws_progress_sink(book_id, ws);
    let outcome = finance::mmex_import::import_mmb_with_progress(
        &st.store,
        &limits,
        author,
        book_id,
        &file,
        &batch,
        Some(&mut sink),
    )
    .map_err(import_error)?;

    // (7) Štruktúrovaná odpoveď s počtami per cieľová tabuľka (karta:
    //     dôkaz idempotencie sa meria na POČTOCH riadkov). Tvar zdieľa
    //     helper `mmb_commit_response` s raw vetvou aj mmb obálkou WI 354
    //     (D-37 — jeden build pre všetky mmb cesty).
    let fingerprint = blake3::hash(bytes).to_hex().to_string();
    Ok(Json(mmb_commit_response(
        book_id,
        &batch,
        ImportFormat::Mmb.label(),
        bytes.len(),
        fingerprint,
        &outcome,
        book_scale,
    ))
    .into_response())
}

/// **WI 354 (F19c BE):** `POST /m/finance/books/{b}/import/commit` —
/// mmb obálka `{file: hex(.mmb), attachments_zip: hex(ZIP)}`. Tenká brána
/// nad [`finance::mmex_import::import_mmb_with_attachments`] (rovnaká
/// doktrína ako raw vetva WI 255: limit → práca → knižnica → počty).
///
/// Poradie krokov nie je kozmetika: **ZIP sa validuje skôr, než sa čokoľvek
/// otvorí/zapíše** (zip-slip a veľkosť sú hlasné kódy D-64 — pokus o útek
/// cesty nesmie nechať polovične pripravenú dávku).
fn commit_mmb_zip(
    st: &ModuleRouterState,
    author: [u8; 32],
    book_id: &str,
    env: MmbZipEnvelope,
    ws: &Option<crate::ws::WsBroadcaster>,
) -> Result<Response, ApiError> {
    // (a) ZIP payload: veľkosť + zip-slip + bomb guard (menovité kódy).
    let zip_parsed = match &env.zip {
        Some(zip_bytes) => Some(
            super::finance_mmex_attachments::parse_attachments_zip(zip_bytes)
                .map_err(zip_error)?,
        ),
        None => None,
    };

    // (b) Dočasný súbor → read-only otvorenie (rovnaká cesta ako raw vetva:
    //     magic → READ_ONLY → integrity_check → verijná stena).
    let batch = finance::uuid_v4();
    let tmp = MmbTempFile::new(&batch, &env.file)?;
    let file = open_mmb_readonly(&tmp.path, MAX_IMPORT_BYTES as u64).map_err(mmb_error)?;

    // (c) Limity modulu + mierka meny knihy (rovnaký blok ako raw vetva —
    //     jeden zdroj pravdy pre `currency_scale` odpovede, WI 390).
    let (limits, book_scale) = {
        let store = crate::api::lock(&st.store);
        let limits = st.modules.limits(&store, finance::FIN_ID);
        let scale = finance::book_row(store.read_conn(), book_id)?
            .and_then(|book| book["currency_scale"].as_i64())
            .ok_or_else(|| {
                ApiError::coded(
                    StatusCode::NOT_FOUND,
                    "kniha sa nepodarilo prečítať",
                    "book_not_found",
                )
            })?;
        (limits, scale)
    };

    // (d) ZÁPIS — celá business logika je v knižnici (jedna transakcia,
    //     idempotencia, rollback). **WI 564:** rovnaký sink priebehu ako
    //     v raw vetve — obe mmb ceste пишú tou istou write-cestou.
    let mut sink = super::finance_import_progress::ws_progress_sink(book_id, ws);
    let outcome = match &zip_parsed {
        Some(zip) => finance::mmex_import::import_mmb_with_attachments_progress(
            &st.store,
            &limits,
            &author,
            book_id,
            &file,
            &batch,
            zip,
            &st.media_rt,
            Some(&mut sink),
        )
        .map_err(import_error)?,
        // obálka bez ZIP = raw import `.mmb` (odpoveď bez `attachments`)
        None => {
            finance::mmex_import::import_mmb_with_progress(
                &st.store,
                &limits,
                &author,
                book_id,
                &file,
                &batch,
                Some(&mut sink),
            )
            .map_err(import_error)?
        }
    };

    // (e) Odpoveď — `file_fingerprint` je blake3 **dekódovaného `.mmb`**
    //     (konvencia WI 391/CSV: odtlačok súboru, nie obálky).
    let fingerprint = blake3::hash(&env.file).to_hex().to_string();
    Ok(Json(mmb_commit_response(
        book_id,
        &batch,
        "mmb",
        env.file.len(),
        fingerprint,
        &outcome,
        book_scale,
    ))
    .into_response())
}

/// **WI 354:** zloženie odpovede mmb commitu — JEDNO miesto pre raw bajtovú
/// vetvu (WI 255/390/399/348) aj pre mmb obálku s prílohami (D-37). Tvar
/// kľúčov sa nemení: byte-pinned kontraktová fixtúra WI 308
/// (`contracts/finance/mmex/import_commit.json`) stráž, že surová `.mmb`
/// cesta ostáva bajt od bajtu rovnaká. Pole `attachments` je aditívne
/// (D-69) a vzniká LEN keď import dostal ZIP (`outcome.attachments` =
/// `Some`) — raw vetva ho nemá a fixtúra sa nemení.
fn mmb_commit_response(
    book_id: &str,
    batch: &str,
    detected_format: &str,
    size_bytes: usize,
    file_fingerprint: String,
    outcome: &finance::mmex_import::ImportOutcome,
    book_scale: i64,
) -> Value {
    let per_table: serde_json::Map<String, Value> = outcome
        .plan
        .per_table
        .iter()
        .map(|(t, n)| ((*t).to_string(), json!(n)))
        .collect();
    let not_imported: serde_json::Map<String, Value> = outcome
        .plan
        .not_imported
        .iter()
        .map(|(t, n)| ((*t).to_string(), json!(n)))
        .collect();
    let mut resp = json!({
        "book_id": book_id,
        "batch": batch,
        "detected_format": detected_format,
        "size_bytes": size_bytes,
        "limit_bytes": MAX_IMPORT_BYTES,
        "file_fingerprint": file_fingerprint,
        // **WI 399 (rozhodnutie #4994, meno podľa #6350):** aditívne pole —
        // odtlačok **obsahu** zdroja, z ktorého sa derivuje `op_id`, teda
        // hodnota, ktorá naozaj rozhoduje o markeri `fin_applied_op`. Dva
        // `.mmb` s rovnakým obsahom a inými bajtmi majú rovnaký
        // `content_fingerprint` (druhý commit preskočí všetko), hoci
        // `file_fingerprint` sa líši. Nie `source_fingerprint`: to meno už
        // nesie `import/preview` s iným výpočtom (identita DB, doc 1019 §4).
        "content_fingerprint": outcome.content_fingerprint,
        "applied": outcome.applied,
        "skipped_already_applied": outcome.skipped_already_applied,
        "ops_total": outcome.plan.ops.len(),
        "per_table": per_table,
        "not_imported": not_imported,
        // **WI 390:** aditívne pole — rovnaké meno a význam ako v CSV vetve
        // (`currency_scale` cieľového účtu); `.mmb` nemá jeden cieľový účet,
        // preto hodnotou je mierka meny knihy.
        "currency_scale": book_scale,
    });
    // **WI 348 rez 2 (G5b):** rozpis plánovej polovice — karta žiada počty
    // a rozpis per kód opakovania, a varovanie o nezapísanom riadku musí
    // niesť ID riadku aj kód (preto pole `warnings`, nie súčet v
    // `not_imported`). Pole **nevypustíme**, ak zdroj nemal plánové riadky:
    // byte-pinned kontraktová fixtúra WI 308 sa pre zdroje bez plánov nesmie
    // meniť — aditívne, D-69, tá istá doktrína ako nulové počty v
    // `per_table` (WI 347/348).
    if !outcome.plan.plan_report.is_empty() {
        let by_code: serde_json::Map<String, Value> = outcome
            .plan
            .plan_report
            .by_repeat_code
            .iter()
            .map(|(c, n)| (c.to_string(), json!(n)))
            .collect();
        resp["plans"] = json!({
            "planned": outcome.plan.plan_report.planned,
            "not_written": outcome.plan.plan_report.not_written,
            "by_repeat_code": by_code,
            "warnings": outcome.plan.plan_report.warnings,
        });
    }
    // **WI 354 (aditívne, LEN ZIP cesta):** report príloh — položky ZIP,
    // reference v zdroji, importované operácie a menovité varovania
    // (chýbajúci súbor = varovanie, nie chyba). Raw `.mmb` bez ZIP pole
    // nemá (kontrakt WI 308 ostáva bajt od bajtu rovnaký).
    if let Some(att) = &outcome.attachments {
        resp["attachments"] = json!({
            "entries": att.entries,
            "referenced": att.referenced,
            "imported": att.imported,
            "warnings": att.warnings,
        });
    }
    resp
}
