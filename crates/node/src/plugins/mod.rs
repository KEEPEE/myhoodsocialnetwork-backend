//! **WI 555 (F21-B, doc 1267 §5–§6):** hostiteľ doplnkov v uzle —
//! registrácia, správa (admin routy), dočasné `converted_ref` súbory a
//! runtime (semafor súbežnosti + fronta).
//!
//! # Vrstvy tohto modulu
//!
//! - [`registry`] — tabuľka `plugins` (uzlový rebríček `module_id =
//!   "plugins"`, V1; nie je to obsah knihy — doc 1267 §6),
//! - [`package`] — balík `.myhp` a pravidlá inštalácie (doc 1267 §3),
//! - [`host`] — spawn behu, protokol, limity, timeout (doc 1267 §4–§5),
//! - tento modul — admin routy `/plugins` + [`PluginRuntime`] (semafor 2
//!   behy, fronta `plugin_busy`, dočasné `converted_ref` s TTL 10 min).
//!
//! # Správa doplnkov je admin-only (doc 1267 §6)
//!
//! Rovnaký vzor ako `/admin/*`: [`crate::api::require_admin`] (`role == 2`,
//! inak 403 `admin_required`). Použitie pri importe má rolu ako
//! `import_preview` — to stráži finance vrstva (`finance_plugin_convert`),
//! nie tento modul.
//!
//! # `converted_ref` (doc 1267 §6)
//!
//! „dočasný súbor na uzle s TTL 10 min, viazaný na knihu a volajúceho".
//! Subor leží v `data_dir/converted/`, záznam v pamäti ([`PluginRuntime`],
//! per router — testy si stavajú vlastný runtime, žiadne globály).
//! Expirácia je lenivá (pri každom prístupe sa prejdú vypršané záznamy).
//! Po uplení `converted_ref_expired` — **rovnaký kód** pre neznámy,
//! exirovaný aj cudzí (kniha/volajúci), aby odpoveď neprezrádzala, či ref
//! existoval inam.

pub mod host;
pub mod package;
pub mod registry;
/// **WI 561 (F21-B2):** tvrdší sandbox doplnkov — netns + Landlock +
/// Windows Job Object. Jedno miesto počíta stav izolácie (D-37): probe
/// flagy (`network_isolation` / `fs_isolation`), latch pri zlyhaní
/// vykonávania a verdict z `pre_exec` dieťaťa. Konzumujú ho [`host`]
/// (spawn) aj `GET /plugins` (aditívny kontrakt, D-69).
pub mod sandbox;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::extract::{Extension, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, patch};
use axum::{Json, Router};
use serde_json::{json, Value};
use tokio::sync::Semaphore;

use crate::api::{ApiError, SharedStore};

/// Strop tela `POST /plugins` — 64 MiB (doc 1267 §6: „vlastný body limit
/// 64 MiB"). Transportný strop routy má rezervu nad ním (rovnaký vzor ako
/// `finance_import_preview::IMPORT_BODY_RESERVE_BYTES`), aby telo väčšie
/// než 64 MiB odmietla až stráž routy menovitým kódom, nie vrstva skôr.
pub const PLUGIN_PACKAGE_LIMIT_BYTES: usize = 64 * 1024 * 1024;
pub const PLUGIN_PACKAGE_BODY_RESERVE_BYTES: usize = 1024 * 1024;
pub const PLUGIN_PACKAGE_TRANSPORT_LIMIT_BYTES: usize =
    PLUGIN_PACKAGE_LIMIT_BYTES + PLUGIN_PACKAGE_BODY_RESERVE_BYTES;

/// TTL `converted_ref` — 10 minút (doc 1267 §6).
pub const CONVERTED_REF_TTL_MS: u64 = 10 * 60 * 1000;

/// Maximálny počet súbežných behov doplnkov na uzle (doc 1267 §5).
pub const MAX_CONCURRENT_RUNS: usize = 2;

/// Predvolený timeout fronty, keď sú bežiace behy obsadené — tretí volajúč
/// čaká touto dobou a potom dostane `plugin_busy` (doc 1267 §5: „Ďalší
/// čaká s timeoutom fronty"; hodnota nie je v dokumente špecifikovaná —
/// konzervatívne 30 s).
pub const DEFAULT_QUEUE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Skrátenie cudzej správy na rozumnú dĺžku; strhnutie je povedané
/// (rovnaká doktrína ako `finance_import_preview::clip` — tá je `pub(crate)`
/// za finance feature; `plugins` je uzlový modul bez feature, preto si
/// drží svoju mini verziu. Je to číry textový helper, nie pravidlo domény,
/// teda žiadny širší D-37 rozpor).
pub(crate) fn clip(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}… (strhnuté)", &text[..end])
}

/// Epoch ms (rovnaký zdroj ako `finance::now_millis`).
pub fn now_millis() -> u64 {
    std::time::UNIX_EPOCH
        .elapsed()
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Runtime (per router; žiadne globály — testy bežia vedľa seba)
// ---------------------------------------------------------------------------

/// Záznam dočasného `converted_ref` v pamäti.
#[derive(Debug, Clone)]
pub struct ConvertedRefEntry {
    pub path: PathBuf,
    pub book_id: String,
    pub account_hex: String,
    pub expires_at_ms: u64,
}

/// Runtime hostiteľa: semafor súbežnosti + fronta + dočasné refy + koreň
/// úložiska. Vytvára sa v [`crate::build_router_with_modules_state`] a
/// pinuje sa routám ako `axum::Extension`.
#[derive(Clone)]
pub struct PluginRuntime {
    permits: Arc<Semaphore>,
    queue_timeout: std::time::Duration,
    refs: Arc<Mutex<HashMap<String, ConvertedRefEntry>>>,
    /// Override koreňa úložiska (testy); `None` = odvodzuj z DB cesty uzla.
    data_dir: Option<PathBuf>,
    /// TTL `converted_ref` v ms — default [`CONVERTED_REF_TTL_MS`] (10 min,
    /// doc 1267 §6); testy si ho skracajú, inak by TTL test trval 10 min.
    ttl_ms: u64,
    store: SharedStore,
}

impl PluginRuntime {
    /// Produkčný runtime — koreň úložiska sa odvodí z DB cesty (`data_dir`).
    pub fn auto(store: SharedStore) -> Self {
        Self {
            permits: Arc::new(Semaphore::new(MAX_CONCURRENT_RUNS)),
            queue_timeout: DEFAULT_QUEUE_TIMEOUT,
            refs: Arc::new(Mutex::new(HashMap::new())),
            data_dir: None,
            ttl_ms: CONVERTED_REF_TTL_MS,
            store,
        }
    }

    /// Runtime s explicitným koreňom úložiska (testy).
    pub fn with_dir(store: SharedStore, data_dir: PathBuf) -> Self {
        let mut rt = Self::auto(store);
        rt.data_dir = Some(data_dir);
        rt
    }

    /// Runtime s vlastným timeoutom fronty (testy súbežnosti).
    pub fn with_queue_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.queue_timeout = timeout;
        self
    }

    /// Runtime s vlastným TTL `converted_ref` (testy expirácie).
    pub fn with_ttl_ms(mut self, ttl_ms: u64) -> Self {
        self.ttl_ms = ttl_ms;
        self
    }

    /// Koreň úložiska uzla (`data_dir`): explicitný override, alebo
    /// nadradený adresár DB súboru; in-memory DB (testy) → temp fallback.
    pub fn data_root(&self) -> PathBuf {
        if let Some(d) = &self.data_dir {
            return d.clone();
        }
        let store = crate::api::lock(&self.store);
        if let Ok(Some(db)) = store.db_file_path() {
            if let Some(parent) = db.parent() {
                return parent.to_path_buf();
            }
        }
        std::env::temp_dir().join("myhsn-plugins-fallback")
    }

    /// Adresár inštalovaných doplnkov (`data_dir/plugins/`).
    pub fn plugins_dir(&self) -> PathBuf {
        self.data_root().join("plugins")
    }

    /// Uložisko jedného doplnku (`data_dir/plugins/<id>/<version>/`).
    pub fn plugin_storage_dir(&self, id: &str, version: &str) -> PathBuf {
        self.plugins_dir().join(id).join(version)
    }

    /// Adresár dočasných `converted_ref` súborov (`data_dir/converted/`).
    pub fn converted_dir(&self) -> PathBuf {
        self.data_root().join("converted")
    }

    /// Zdroj úložiska tohto runtime (pre finance vrstvu).
    pub fn store(&self) -> &SharedStore {
        &self.store
    }

    /// Uvoľní permit pre beh doplnkov; čaká najviac `queue_timeout`.
    /// `Err(plugin_busy)` = fronta vypršala (doc 1267 §5).
    pub async fn acquire_permit(&self) -> Result<tokio::sync::OwnedSemaphorePermit, ApiError> {
        match tokio::time::timeout(self.queue_timeout, self.permits.clone().acquire_owned()).await {
            Ok(Ok(permit)) => Ok(permit),
            Ok(Err(_)) => Err(ApiError::coded(
                StatusCode::INTERNAL_SERVER_ERROR,
                "semafor behov doplnkov je zavretý",
                "plugin_failed",
            )),
            Err(_) => Err(ApiError::coded_retry(
                StatusCode::TOO_MANY_REQUESTS,
                format!(
                    "všetky {MAX_CONCURRENT_RUNS} súbežné behy doplnkov obsadené a fronta vypršala ({} s)",
                    self.queue_timeout.as_secs()
                ),
                "plugin_busy",
                self.queue_timeout.as_secs(),
            )),
        }
    }

    /// Uloží úspešne overený výstup doplnku ako `converted_ref`. Vracia
    /// identifikátor refu.
    pub fn store_converted_ref(
        &self,
        bytes: &[u8],
        book_id: &str,
        account: &[u8; 32],
    ) -> Result<String, ApiError> {
        let dir = self.converted_dir();
        std::fs::create_dir_all(&dir).map_err(|e| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!(
                    "adresár converted sa nedá vytvoriť: {}",
                    clip(&e.to_string(), 200)
                ),
            )
        })?;
        let id = new_ref_id();
        let path = dir.join(format!("{id}.mmb"));
        std::fs::write(&path, bytes).map_err(|e| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!(
                    "converted súbor sa nedá uložiť: {}",
                    clip(&e.to_string(), 200)
                ),
            )
        })?;
        let mut refs = self.refs.lock().unwrap_or_else(|p| p.into_inner());
        self.sweep_expired_locked(&mut refs);
        refs.insert(
            id.clone(),
            ConvertedRefEntry {
                path,
                book_id: book_id.to_string(),
                account_hex: myhsn_core::record::to_hex(account),
                expires_at_ms: now_millis() + self.ttl_ms,
            },
        );
        Ok(id)
    }

    /// NAHLIADNUTIE refu (preview): rovnaké kontroly ako
    /// [`Self::consume_converted_ref`], ale záznam ani súbor nemažú — ref
    /// zostáva platný na ďalšie preview aj na commit. Odoberá ho až
    /// commit (jednorazovosť platí pre zápis, nie pre čítanie).
    pub fn peek_converted_ref(
        &self,
        ref_id: &str,
        book_id: &str,
        account: &[u8; 32],
    ) -> Result<Vec<u8>, ApiError> {
        let account_hex = myhsn_core::record::to_hex(account);
        let mut refs = self.refs.lock().unwrap_or_else(|p| p.into_inner());
        self.sweep_expired_locked(&mut refs);
        let entry = refs.get(ref_id).cloned();
        let Some(entry) = entry else {
            return Err(converted_ref_expired());
        };
        if entry.book_id != book_id || entry.account_hex != account_hex {
            return Err(converted_ref_expired());
        }
        drop(refs);
        std::fs::read(&entry.path).map_err(|_| converted_ref_expired())
    }

    /// SPOTREBOVANIE refu: existuje + nevypršal + viazaný na tú istú knihu
    /// aj volajúceho. Čokoľvek iné → `converted_ref_expired` (rovnaký kód
    /// pre všetky prípady — neprezrádzame, či ref cudzí existoval). Po
    /// spotrebovaní záznam aj súbor miznú (ref je jednorazový).
    pub fn consume_converted_ref(
        &self,
        ref_id: &str,
        book_id: &str,
        account: &[u8; 32],
    ) -> Result<Vec<u8>, ApiError> {
        let account_hex = myhsn_core::record::to_hex(account);
        let mut refs = self.refs.lock().unwrap_or_else(|p| p.into_inner());
        self.sweep_expired_locked(&mut refs);
        let entry = refs.get(ref_id).cloned();
        let Some(entry) = entry else {
            return Err(converted_ref_expired());
        };
        if entry.book_id != book_id || entry.account_hex != account_hex {
            // cudzia kniha / cudzí volajúci — taktiež „expired"
            // (neprezrádzame). Ne mažeme: neúspešný pokus nesmie zničiť
            // ref vlastníka (DoS vektor) — rovnaký kód, žiadny vedľajší
            // účinok.
            return Err(converted_ref_expired());
        }
        refs.remove(ref_id);
        drop(refs);
        let bytes = std::fs::read(&entry.path).map_err(|_| converted_ref_expired())?;
        let _ = std::fs::remove_file(&entry.path);
        Ok(bytes)
    }

    /// Lenivá expirácia: vypršané záznamy zmazaj (spolu so súbormi).
    fn sweep_expired_locked(&self, refs: &mut HashMap<String, ConvertedRefEntry>) {
        let now = now_millis();
        let expired: Vec<String> = refs
            .iter()
            .filter(|(_, e)| e.expires_at_ms <= now)
            .map(|(k, _)| k.clone())
            .collect();
        for id in expired {
            if let Some(e) = refs.remove(&id) {
                let _ = std::fs::remove_file(&e.path);
            }
        }
    }
}

fn converted_ref_expired() -> ApiError {
    ApiError::coded(
        StatusCode::GONE,
        "converted_ref neexistuje, vypršal (TTL 10 min) alebo patrí inej knihe/inej volajúcemu",
        "converted_ref_expired",
    )
}

/// Identifikátor refu — pid + nano čas + counter (nie je to UUID; je to
/// inner identifier dočasného refu, na drót cestuje len ako string).
fn new_ref_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!(
        "cref-{}-{}-{}",
        std::process::id(),
        nanos,
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

// ---------------------------------------------------------------------------
// Migrácie registra (volá build_router_with_modules_state)
// ---------------------------------------------------------------------------

/// Aplikuje rebríček registra doplnkov (`plugins` V1). Rovnaká doktrína ako
/// `modules::start_modules`: zlyhanie migrácie uzol **nezastaví** — log +
/// správa doplnkov vráti internú chybu, kým operátor nevyrieši.
pub fn apply_registry_migrations(store: &SharedStore) {
    let mut s = crate::api::lock(store);
    match s.apply_module_migrations(
        registry::PLUGIN_REGISTRY_MODULE_ID,
        registry::PLUGIN_REGISTRY_SCHEMA_VERSION,
        &registry::plugin_registry_migrations(),
    ) {
        Ok(v) => tracing::info!(
            module = registry::PLUGIN_REGISTRY_MODULE_ID,
            schema = v,
            "registr doplnkov: migrácie aplikované (WI 555)"
        ),
        Err(e) => tracing::warn!(
            error = %e,
            "registr doplnkov: migrácie zlyhali — správa doplnkov hlási chyby, uzol beží ďalej"
        ),
    }
}

// ---------------------------------------------------------------------------
// Admin routy /plugins (doc 1267 §6)
// ---------------------------------------------------------------------------

/// Router správy doplnkov — **iba admin** (`require_admin` v handleri,
/// rovnaký vzor ako `/admin/*`). Napája sa do uzlového routera v
/// [`crate::build_router_with_modules_state`]; transportný strop tela
/// `POST /plugins` má routa sama (`route_body_limit`).
pub fn admin_router(store: SharedStore) -> Router {
    Router::new()
        .route(
            "/plugins",
            get(list_plugins)
                .post(install_plugin)
                .layer(axum::middleware::from_fn_with_state(
                    PLUGIN_PACKAGE_TRANSPORT_LIMIT_BYTES,
                    crate::api::route_body_limit,
                )),
        )
        .route(
            "/plugins/{id}",
            patch(set_plugin_enabled).delete(uninstall_plugin),
        )
        .with_state(store)
}

/// JSON jedného doplnku pre `GET /plugins` (doc 1267 §6: id, meno, verzia,
/// autor, licencia, source_url, provides, permissions, enabled, platforma
/// OK/nie).
fn plugin_json(row: &registry::PluginRow, platform_ok: bool) -> Value {
    let m = &row.manifest;
    json!({
        "id": row.id,
        "name": m.get("name").and_then(Value::as_str).unwrap_or(""),
        "version": m.get("version").and_then(Value::as_str).unwrap_or(""),
        "author": m.get("author").and_then(Value::as_str).unwrap_or(""),
        "license": m.get("license").and_then(Value::as_str).unwrap_or(""),
        "source_url": m.get("source_url").and_then(Value::as_str),
        "provides": m.get("provides").cloned().unwrap_or_else(|| json!([])),
        "permissions": m.get("permissions").cloned().unwrap_or(json!({})),
        "enabled": row.enabled,
        "platform_ok": platform_ok,
    })
}

/// `GET /plugins` — zoznam nainštalovaných doplnkov (admin).
///
/// **WI 561 (F21-B2, D-69 aditívne):** odpoveď obsahuje aj node-level
/// flagy `network_isolation` / `fs_isolation` — výsledok probe stavu
/// [`sandbox`] tohto uzla (nie per-doplnok: izolácia je vlastnosť
/// prostredia, nie manifestu; per-node probe je jednoduchší a poctivejší).
/// FE z nich zobrazí vetu doc 1267 §7 pri vypnutej izolácii; staré kľúče
/// (`plugins`) sa nemenia.
async fn list_plugins(
    State(store): State<SharedStore>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let mut s = crate::api::lock(&store);
    let who = crate::api::actor(&s, &headers)?;
    crate::api::require_admin(&who)?;
    let rows = registry::list_plugins(s.module_conn())
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let platform = package::current_platform();
    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            // `platform_ok` = manifest má binárku pre aktuálnu platformu.
            let has_binary = r
                .manifest
                .get("binaries")
                .and_then(Value::as_object)
                .map(|b| b.contains_key(platform))
                .unwrap_or(false);
            plugin_json(r, has_binary)
        })
        .collect();
    Ok(Json(json!({
        "plugins": items,
        "network_isolation": sandbox::network_isolation(),
        "fs_isolation": sandbox::fs_isolation(),
    })))
}

/// Telo `PATCH /plugins/{id}` — `{enabled: bool}`.
#[derive(Debug, serde::Deserialize)]
struct EnabledBody {
    enabled: bool,
}

/// `POST /plugins` — inštalácia `.myhp` bajtov telom (admin). Inštalácia
/// dopadá ako `enabled = false` (doc 1267 §6).
async fn install_plugin(
    State(store): State<SharedStore>,
    Extension(rt): Extension<PluginRuntime>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<impl IntoResponse, ApiError> {
    {
        let s = crate::api::lock(&store);
        let who = crate::api::actor(&s, &headers)?;
        crate::api::require_admin(&who)?;
    }
    if body.is_empty() {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "telo inštalácie je prázdne",
            "plugin_manifest_invalid",
        ));
    }
    if body.len() > PLUGIN_PACKAGE_LIMIT_BYTES {
        return Err(ApiError::too_large_with_code(
            format!(
                "balík {} B prekračuje limit {PLUGIN_PACKAGE_LIMIT_BYTES} B",
                body.len()
            ),
            "payload_too_large",
            PLUGIN_PACKAGE_LIMIT_BYTES as u64,
        ));
    }

    // (1) Validácia balíka (bez rozbalenia) — zlyhanie nezanechá stopy.
    let manifest = package::parse_package(&body)?;
    let manifest_json = package::manifest_to_json(&manifest)?;

    // (2) Rozbalenie do `data_dir/plugins/<id>/<version>/`.
    let storage = rt.plugin_storage_dir(&manifest.id, &manifest.version);
    package::extract_binaries(&body, &manifest, &storage)?;

    // (3) Register — upsert; `enabled` ostáva, ako bol (re-inštalácia
    //     nedostáva práva automaticky; nový riadok padá ako disabled).
    {
        let mut s = crate::api::lock(&store);
        registry::upsert_plugin(s.module_conn(), &manifest.id, &manifest_json, now_millis())
            .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    }

    let row = registry::PluginRow {
        id: manifest.id.clone(),
        manifest: manifest_json,
        enabled: false,
        installed_at: now_millis(),
    };
    Ok((
        StatusCode::CREATED,
        Json(json!({ "plugin": plugin_json(&row, true) })),
    ))
}

/// `PATCH /plugins/{id}` — `{enabled: bool}` (admin).
async fn set_plugin_enabled(
    State(store): State<SharedStore>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
    body: axum::body::Bytes,
) -> Result<Json<Value>, ApiError> {
    let mut s = crate::api::lock(&store);
    let who = crate::api::actor(&s, &headers)?;
    crate::api::require_admin(&who)?;
    let parsed: EnabledBody = serde_json::from_slice(&body).map_err(|e| {
        // Chýbajúci/nesprávny kľúč `enabled` nie je chyba domény doplnkov
        // (žiadny z 16 kódov doc 1267 §6 ho nepokrýva) — plain-text 400,
        // rovnako ako staré chyby API.
        ApiError::bad_request(format!(
            "telo {{\"enabled\": bool}} sa nedá prečítať: {}",
            clip(&e.to_string(), 200)
        ))
    })?;
    let n = registry::set_plugin_enabled(s.module_conn(), &id, parsed.enabled)
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if n == 0 {
        return Err(ApiError::coded(
            StatusCode::NOT_FOUND,
            "doplnok nie je nainštalovaný",
            "plugin_not_found",
        ));
    }
    Ok(Json(json!({ "id": id, "enabled": parsed.enabled })))
}

/// `DELETE /plugins/{id}` — odinštalovanie (admin): register + súbory.
async fn uninstall_plugin(
    State(store): State<SharedStore>,
    Extension(rt): Extension<PluginRuntime>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<Json<Value>, ApiError> {
    let version = {
        let mut s = crate::api::lock(&store);
        let who = crate::api::actor(&s, &headers)?;
        crate::api::require_admin(&who)?;
        let row = registry::get_plugin(s.module_conn(), &id)
            .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let Some(row) = row else {
            return Err(ApiError::coded(
                StatusCode::NOT_FOUND,
                "doplnok nie je nainštalovaný",
                "plugin_not_found",
            ));
        };
        registry::delete_plugin(s.module_conn(), &id)
            .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        row.manifest
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    // Súbory zmazaj po registry (register je pravda; súbory upratané
    // zlyhaním mazania nie sú dôvod vracať adminovi chybu odinštalovania).
    let dir = rt.plugin_storage_dir(&id, &version);
    let _ = std::fs::remove_dir_all(dir);
    Ok(Json(json!({ "id": id, "removed": true })))
}