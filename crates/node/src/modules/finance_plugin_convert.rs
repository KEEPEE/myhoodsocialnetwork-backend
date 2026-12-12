#![cfg(feature = "module-finance")]
//! **WI 555 (F21-B, doc 1267 §6):** `POST /m/finance/books/{b}/import/convert`
//! — konverzia súboru cez **doplnok** a dočasný `converted_ref`, ktorý
//! `import/preview` aj `import/commit` potom spotrebujú **aditívnym**
//! kľúčom obálky (namiesto `file`; D-37/D-69 — jeden parser, nič sa
//! neláme).
//!
//! # Tok (doc 1267 §4–§6)
//!
//! 1. Práva: rola ako `import_preview` (Vlastník + Správca; matica
//!    `role_allows`, akcia `plugin_convert` — rovnaká hladina, vlastní
//!    meno pre hlasné 403).
//! 2. Obálka `{file: hex, plugin_id?, secrets?: {password}}` — vlastný
//!    transportný strop (`CONVERT_TRANSPORT_LIMIT_BYTES`: hex zdvojnásobí
//!    veľkosť súboru, rezerva ako pri importe).
//! 3. Výber doplnku: bez `plugin_id` — jediný **zapnutý** converter, ktorého
//!    `provides.from` sedí na `detect_format(file)`; viac zhôd →
//!    `plugin_ambiguous` + zoznam; žiadna → `plugin_not_found`. S
//!    `plugin_id` — priamy výber (`plugin_not_found` / `plugin_disabled` /
//!    `plugin_platform_unsupported`).
//! 4. Beh hostiteľa ([`crate::plugins::host`]) — semafor 2 behy, fronta
//!    `plugin_busy`, timeout `max_runtime_s`, maskovaný stderr.
//! 5. **Výstup je nedôveryhodný:** `detect_format` + pre `mmb`
//!    `open_mmb_readonly` tou istou cestou ako upload (D-37). V1 prijíma
//!    len výstup `mmb` (kontrakt odpovede `detected_format: "mmb"`);
//!    čokoľvek iné → `plugin_output_invalid`.
//! 6. Overený výstup → `converted_ref` (TTL 10 min, viazaný na knihu aj
//!    volajúceho; [`crate::plugins::PluginRuntime`]).
//!
//! # `.emb` bez doplnku vs. s doplnkom (doc 1267 §6)
//!
//! `emb_unsupported` ostáva pre prípad bez doplnku. Ak existuje **zapnutý**
//! converter `encrypted-mmex`, preview vráti `emb_plugin_available` s
//! `{plugin_id}` (`data` kľúč obálky — aditívne, D-69) a FE vypýta heslo a
//! zavolá `convert`.
//!
//! # Tajomstvá
//!
//! Heslo z `secrets.password` existuje v this processe len ako dočasná
//! kópia (`Vec<u8>`), ktorá sa po behu **prepíše nulami** (manuelný
//! overwrite — `zeroize` nie je priamou závislosťou workspace; zdokumentované
//! aj v [`crate::plugins::host`]). Heslo sa nikam neukladá (žiadne `fin.op`,
//! žiadny log) — konvert neprepisuje register ani knihu.

use axum::body::Bytes;
use axum::extract::{Extension, Path as AxPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use myhsn_core::record::from_hex;
use serde_json::{json, Value};

use crate::api::ApiError;
use crate::plugins::{self, host, package, registry, PluginRuntime};

use super::finance;
use super::finance_csv_import::envelope_invalid;
use super::finance_import_preview::{
    detect_format, ImportFormat, IMPORT_BODY_RESERVE_BYTES, MAX_IMPORT_BYTES,
};
use super::finance_mmex::open_mmb_readonly;
use super::ModuleRouterState;

/// Transportný strop tela convert routy: `file` cestuje ako hex (2× ),
/// preto `2 × MAX_IMPORT_BYTES + rezerva` — rovnaká doktrína ako
/// `IMPORT_TRANSPORT_LIMIT_BYTES` (vlastná stráž routy potom zodpovedá za
/// menovaný kód `import_file_too_large`).
pub const CONVERT_TRANSPORT_LIMIT_BYTES: usize =
    MAX_IMPORT_BYTES * 2 + IMPORT_BODY_RESERVE_BYTES;

/// Kľúče convert obálky (doc 1267 §6). Neznámy kľúč je menovitá chyba
/// (WI 162 — tichý zmiznutý kľúč je presne tá trieda defektov, ktorú WI 162
/// zabil).
const CONVERT_ENVELOPE_KEYS: [&str; 3] = ["file", "plugin_id", "secrets"];

/// Dekódovaná convert obálka.
struct ConvertRequest {
    file: Vec<u8>,
    plugin_id: Option<String>,
    /// Heslo — dočasná kópia; po behu sa prepíše nulami.
    password: Option<Vec<u8>>,
}

/// Parser convert obálky — **jediné** miesto, ktoré ju číta (D-37).
fn parse_convert_envelope(body: &[u8]) -> Result<ConvertRequest, ApiError> {
    let value: Value = serde_json::from_slice(body).map_err(|e| {
        envelope_invalid(format!(
            "telo `import/convert` je JSON obálka {{file, plugin_id?, secrets?}}: {}",
            plugins::clip(&e.to_string(), 200)
        ))
    })?;
    let object = value.as_object().ok_or_else(|| {
        envelope_invalid("obálka `import/convert` musí byť JSON objekt")
    })?;
    for key in object.keys() {
        if !CONVERT_ENVELOPE_KEYS.contains(&key.as_str()) {
            return Err(envelope_invalid(format!(
                "neznámy kľúč obálky `import/convert` `{key}` (dovolené: {})",
                CONVERT_ENVELOPE_KEYS.join(", ")
            )));
        }
    }
    let file_hex = object
        .get("file")
        .and_then(Value::as_str)
        .ok_or_else(|| envelope_invalid("obálka `import/convert` vyžaduje kľúč `file` (hex bajtov)"))?;
    let file = from_hex(file_hex.trim()).ok_or_else(|| {
        envelope_invalid("`file` nie je platný hex (očakáva sa hex-reťazec bajtov súboru)")
    })?;
    if file.is_empty() {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "súbor v obálke je prázdny",
            "import_empty_body",
        ));
    }
    let plugin_id = match object.get("plugin_id") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| {
                    envelope_invalid("`plugin_id` musí byť neprázdny reťazec")
                })?
                .to_string(),
        ),
    };
    let password = match object.get("secrets") {
        None | Some(Value::Null) => None,
        Some(secrets) => {
            let obj = secrets.as_object().ok_or_else(|| {
                envelope_invalid("`secrets` musí byť objekt {{\"password\": …}}")
            })?;
            for key in obj.keys() {
                if key != "password" {
                    return Err(envelope_invalid(format!(
                        "neznámy kľúč `secrets` `{key}` (v1 pozná len `password`)"
                    )));
                }
            }
            match obj.get("password") {
                None | Some(Value::Null) => None,
                Some(v) => Some(
                    v.as_str()
                        .ok_or_else(|| {
                            envelope_invalid("`secrets.password` musí byť reťazec")
                        })?
                        .as_bytes()
                        .to_vec(),
                ),
            }
        }
    };
    Ok(ConvertRequest {
        file,
        plugin_id,
        password,
    })
}

/// **Aditívny kľúč obálok `preview`/`commit`** (doc 1267 §6): JSON objekt
/// s kľúčom `converted_ref` (namiesto `file`). `Ok(None)` = telo túto
/// obálku nie je (raw bajty, `file` obálka…) — existujúce vetvy bežia
/// bajt od bajtu ako doteraz. Iné kľúče ako `converted_ref` sú menovitá
/// chyba (tá istá doktrína ako WI 162/WI 391).
pub(crate) fn parse_converted_ref_envelope(body: &[u8]) -> Result<Option<String>, ApiError> {
    let Ok(Value::Object(object)) = serde_json::from_slice::<Value>(body) else {
        return Ok(None);
    };
    let Some(value) = object.get("converted_ref") else {
        return Ok(None);
    };
    for key in object.keys() {
        if key != "converted_ref" {
            return Err(envelope_invalid(format!(
                "obálka s `converted_ref` nepripúšťa iné kľúče (dostali sme `{key}`) — `converted_ref` nahrádza `file`, nie dopĺňa ho"
            )));
        }
    }
    let id = value
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            envelope_invalid("`converted_ref` musí byť neprázdny reťazec")
        })?;
    Ok(Some(id.to_string()))
}

/// Menovitý kód D-64 pre zlý výstup doplnku (doc 1267 §5: „Zlý výstup =
/// `plugin_output_invalid`").
fn output_invalid(detail: impl Into<String>) -> ApiError {
    ApiError::coded(
        StatusCode::INTERNAL_SERVER_ERROR,
        plugins::clip(&detail.into(), 400),
        "plugin_output_invalid",
    )
}

/// **Overenie výstupu doplnku existujúcou importnou cestou** (D-37):
/// `detect_format` a pre `mmb` `open_mmb_readonly` (magic → READ_ONLY →
/// `PRAGMA integrity_check` → verijná stena). V1 prijíma len `mmb`
/// výstup — kontrakt odpovede `convert` hlási `detected_format: "mmb"` a
/// iné formáty by si vyžadovali spotrebu v `preview`/`commit`
/// s formátovo špecifickými obálkami (WI 557 referenčný CSV konvertor
/// rozšíri túto bránu, nie táto karta).
fn validate_plugin_output(bytes: &[u8]) -> Result<(), ApiError> {
    let format = detect_format(bytes);
    if format != ImportFormat::Mmb {
        return Err(output_invalid(format!(
            "výstup doplnku nie je platný .mmb (detekcia: `{}`)",
            format.label()
        )));
    }
    // `open_mmb_readonly` potrebuje súbor s príponou mimo `.emb` — dočasný
    // `.mmb` je rovnaký vzor ako pri upload ceste (WI 251/255).
    let tmp = std::env::temp_dir().join(format!(
        "myhsn-wi555-validate-{}-{}.mmb",
        std::process::id(),
        finance::uuid_v4()
    ));
    if let Err(e) = std::fs::write(&tmp, bytes) {
        return Err(output_invalid(format!(
            "výstupný súbor sa nedá dočasne zapísať: {}",
            plugins::clip(&e.to_string(), 200)
        )));
    }
    let opened = open_mmb_readonly(&tmp, MAX_IMPORT_BYTES as u64);
    let _ = std::fs::remove_file(&tmp);
    match opened {
        Ok(_) => Ok(()),
        Err(e) => Err(output_invalid(format!(
            "výstup doplnku neprešiel read-only kontrolou .mmb: {}",
            plugins::clip(&e.to_string(), 300)
        ))),
    }
}

/// Výber zapnutého doplnku pre `from` label (registry). Vracia riadky,
/// ktoré provides zhodu; volajúci rozhoduje 0/1/viac.
fn enabled_converters_for(store: &crate::api::SharedStore, from_label: &str) -> Vec<registry::PluginRow> {
    let mut s = crate::api::lock(store);
    let Ok(rows) = registry::list_plugins(s.module_conn()) else {
        return Vec::new();
    };
    rows.into_iter()
        .filter(|r| r.enabled)
        .filter(|r| provides_from_matches(&r.manifest, from_label))
        .collect()
}

/// Sedí niektorý `[[provides]]` záznam manifestu na `from_label`?
fn provides_from_matches(manifest: &Value, from_label: &str) -> bool {
    manifest
        .get("provides")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter().any(|p| {
                p.get("kind").and_then(Value::as_str) == Some("converter")
                    && p.get("from").and_then(Value::as_str) == Some(from_label)
            })
        })
        .unwrap_or(false)
}

/// **`emb_plugin_available`** (doc 1267 §6): existuje zapnutý converter
/// `encrypted-mmex`? FE potom vypýta heslo a zavolá `convert`; bez neho
/// ostáva `emb_unsupported`.
pub(crate) fn enabled_plugin_for_encrypted(store: &crate::api::SharedStore) -> Option<String> {
    let rows = enabled_converters_for(store, ImportFormat::EncryptedMmb.label());
    rows.first().map(|r| r.id.clone())
}

/// Obálka `emb_plugin_available` — 400 ako `emb_unsupported` (náhrada
/// mŕtvej vety ponukou), `{plugin_id}` v `data` kľúči (aditívne, D-69).
pub(crate) fn emb_plugin_available_error(plugin_id: &str) -> ApiError {
    ApiError::coded_with_data(
        StatusCode::BAD_REQUEST,
        format!(
            ".emb vie tento uzol previesť zapnutý doplnok `{plugin_id}` — zavolajte import/convert s heslom"
        ),
        "emb_plugin_available",
        json!({ "plugin_id": plugin_id }),
    )
}

/// Router convert routy — napája sa do `finance::router()` rovnakým vzorom
/// ako preview/commit (WI 251/255).
pub fn router() -> Router<ModuleRouterState> {
    Router::new().route(
        "/m/finance/books/{b}/import/convert",
        post(convert_import).layer(axum::middleware::from_fn_with_state(
            CONVERT_TRANSPORT_LIMIT_BYTES,
            crate::api::route_body_limit,
        )),
    )
}

/// Tenká HTTP brána nad [`convert_for_book`] (rovnaká doktrína ako
/// `finance_import_commit`: handler prekladá HTTP na knižnicu a späť).
async fn convert_import(
    State(st): State<ModuleRouterState>,
    Extension(rt): Extension<PluginRuntime>,
    headers: HeaderMap,
    AxPath(book_id): AxPath<String>,
    body: Bytes,
) -> Result<Response, ApiError> {
    // (1) Kniha + rola (fail-closed; práva skôr než práca s telom — vzor
    //     WI 251/255).
    let account = {
        let store = crate::api::lock(&st.store);
        let who = finance::caller(&store, &headers)?;
        finance::require_manager(&store, &book_id, &who.account, "plugin_convert")?;
        who.account
    };
    let outcome = convert_for_book(&st, &rt, &book_id, &account, &body).await?;
    Ok(Json(outcome).into_response())
}

/// Jadro convert routy — **pub** pre integrčné testy (volajú ho s vlastným
/// [`PluginRuntime`] — vlastný timeout fronty, vlastné úložisko; HTTP brána
/// [`convert_import`] je len tenký obal nad týmto).
pub async fn convert_for_book(
    st: &ModuleRouterState,
    rt: &PluginRuntime,
    book_id: &str,
    account: &[u8; 32],
    body: &[u8],
) -> Result<Value, ApiError> {
    // (2) Veľkosť + obálka.
    if body.is_empty() {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "telo `import/convert` je prázdne",
            "import_empty_body",
        ));
    }
    let mut req = parse_convert_envelope(body)?;
    if req.file.len() > MAX_IMPORT_BYTES {
        return Err(ApiError::too_large_with_code(
            format!(
                "súbor v obálke má {} B, limit je {MAX_IMPORT_BYTES} B",
                req.file.len()
            ),
            "import_file_too_large",
            MAX_IMPORT_BYTES as u64,
        ));
    }

    // (3) Detekcia vstupu + výber doplnku.
    let format = detect_format(&req.file);
    if format == ImportFormat::Unknown && req.plugin_id.is_none() {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "formát súboru sa nedá rozpoznať z obsahu (detected=unknown)",
            "import_format_unknown",
        ));
    }
    let (plugin_id, manifest) = select_plugin(st, rt, req.plugin_id.as_deref(), format.label())?;

    // (4) Beh doplnku — permit semaforu (2 súbežné behy; fronta →
    //     `plugin_busy`).
    let _permit = rt.acquire_permit().await?;
    let storage = rt.plugin_storage_dir(&plugin_id, &manifest.version);
    let binary = package::platform_binary_path(&storage, &manifest).ok_or_else(|| {
        ApiError::coded(
            StatusCode::CONFLICT,
            format!(
                "doplnok `{plugin_id}` nemá binárku pre túto platformu ({})",
                package::current_platform()
            ),
            "plugin_platform_unsupported",
        )
    })?;
    let input_ext = match format {
        ImportFormat::Mmb => "mmb",
        ImportFormat::EncryptedMmb => "emb",
        ImportFormat::Ofx => "ofx",
        ImportFormat::Qif => "qif",
        ImportFormat::Xml => "xml",
        ImportFormat::Csv => "csv",
        ImportFormat::Unknown => "bin",
    };
    let to_format = manifest
        .provides
        .iter()
        .find(|p| p.kind == "converter")
        .map(|p| p.to.clone())
        .unwrap_or_else(|| "mmb".to_string());
    let run = host::run_convert(&host::RunRequest {
        binary: &binary,
        manifest: &manifest,
        input: &req.file,
        input_ext,
        from: format.label(),
        to: &to_format,
        password: req.password.as_deref(),
        platform: package::current_platform(),
        locale: &std::env::var("LANG").unwrap_or_else(|_| "C".to_string()),
    })
    .await;

    // Heslo prepíšeme v pamäti v KAŽDEJ vetve (úspech aj chyba) —
    // manuálny overwrite (zeroize nie je priama závislosť; viď hlavička).
    // `run` už prebehol, takže požičiavanie do `RunRequest` skončilo.
    if let Some(pw) = req.password.as_mut() {
        for b in pw.iter_mut() {
            *b = 0;
        }
    }
    let outcome = run.map_err(|e| e.into_api())?;

    // (5) Výstup je nedôveryhodný — existujúca importná cesta (D-37).
    validate_plugin_output(&outcome.output)?;

    // (6) `converted_ref` — TTL 10 min, viazaný na knihu aj volajúceho.
    let converted_ref = rt.store_converted_ref(&outcome.output, book_id, account)?;
    Ok(json!({
        "converted_ref": converted_ref,
        "detected_format": ImportFormat::Mmb.label(),
        "plugin": { "id": plugin_id, "version": manifest.version },
        "warnings": outcome.warnings,
    }))
}

/// Výber doplnku (doc 1267 §6): priamy `plugin_id` alebo automaticky
/// jediný zapnutý converter pre rozpoznaný formát.
fn select_plugin(
    st: &ModuleRouterState,
    _rt: &PluginRuntime,
    plugin_id: Option<&str>,
    from_label: &str,
) -> Result<(String, package::PluginManifest), ApiError> {
    let rows = {
        let mut s = crate::api::lock(&st.store);
        registry::list_plugins(s.module_conn())
            .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    };
    let row = match plugin_id {
        Some(id) => {
            let row = rows
                .iter()
                .find(|r| r.id == id)
                .ok_or_else(|| {
                    ApiError::coded(
                        StatusCode::NOT_FOUND,
                        format!("doplnok `{id}` nie je nainštalovaný"),
                        "plugin_not_found",
                    )
                })?
                .clone();
            if !row.enabled {
                return Err(ApiError::coded(
                    StatusCode::FORBIDDEN,
                    format!("doplnok `{id}` je vypnutý — zapnite ho cez PATCH /plugins/{id}"),
                    "plugin_disabled",
                ));
            }
            row
        }
        None => {
            let matches: Vec<&registry::PluginRow> = rows
                .iter()
                .filter(|r| r.enabled && provides_from_matches(&r.manifest, from_label))
                .collect();
            match matches.len() {
                0 => {
                    return Err(ApiError::coded(
                        StatusCode::NOT_FOUND,
                        format!(
                            "nie je zapnutý žiadny converter pre formát `{from_label}` — nainštalujte a zapnite doplnok, alebo pošlite `plugin_id`"
                        ),
                        "plugin_not_found",
                    ))
                }
                1 => matches[0].clone(),
                _ => {
                    let ids: Vec<Value> = matches
                        .iter()
                        .map(|r| {
                            json!({
                                "id": r.id,
                                "version": r.manifest.get("version").and_then(Value::as_str).unwrap_or(""),
                            })
                        })
                        .collect();
                    return Err(ApiError::coded_with_data(
                        StatusCode::CONFLICT,
                        format!(
                            "pre formát `{from_label}` existuje {} zapnutých converterov — pošlite `plugin_id`",
                            matches.len()
                        ),
                        "plugin_ambiguous",
                        json!({ "matches": ids }),
                    ));
                }
            }
        }
    };
    let manifest: package::PluginManifest =
        serde_json::from_value(row.manifest.clone()).map_err(|e| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("manifest doplnku `{}` sa nedá prečítať: {e}", row.id),
            )
        })?;
    if !manifest.binaries.contains_key(package::current_platform()) {
        return Err(ApiError::coded(
            StatusCode::CONFLICT,
            format!(
                "doplnok `{}` nemá binárku pre túto platformu ({})",
                row.id,
                package::current_platform()
            ),
            "plugin_platform_unsupported",
        ));
    }
    Ok((row.id, manifest))
}