//! **WI 555 (F21-B):** registrácia doplnkov — tabuľka uzla, nie obsah knihy.
//!
//! # Prečo vlastný rebríček a nie finance ladder
//!
//! Doc 1267 §6: „Register doplnkov je **tabuľka uzla**, nie obsah knihy.
//! Neide do checksumu knihy ani do zálohy knihy." Finance rebríček
//! (`FINANCE.migrations()`, `FIN_SCHEMA_VERSION`) má prísnu stráž
//!kontinuity `1..=FIN_SCHEMA_VERSION` (test `d62_finance_ladder_matches_schema_version`
//! aj runtime `ModuleMigrationError::Gap`) — migrácia V31 bez V30 by v ňom
//! zlyhala, a slot V30 patrí inej karte (D-62: poradie verzií = poradie
//! merge). Jadrová schéma je zmrazená na `SCHEMA_VERSION = 6` (D-38, stráž
//! `store.rs`). Preto registrácia dostáva **vlastný uzlový rebríček** cez
//! už existujúci generický mechanizmus `module_schema` /
//! `Store::apply_module_migrations` (F17a): `module_id = "plugins"`,
//! verzia **1**. `FIN_SCHEMA_VERSION` / `FIN_PROJECTION_VERSION` sa nemenia
//! (registrácia nie je schéma projekcie kníh) a tabuľka `plugins` nie je vo
//! feede súčtu ani v exporte zálohy knihy (záloha exportuje `fin.op` log a
//! `fin_*` tabuľky — pozri `finance_backup`).
//!
//! # Schéma
//!
//! Jeden riadok = jeden nainštalovaný doplnok. Manifest (`plugin.toml`) sa
//! ukladá **jedenkrát** ako JSON (`manifest`) a je jediným zdrojom pravdy
//! pre `provides` / `permissions` / `binaries` — žiadne denormalizované
//! stĺpce, ktoré by sa raz rozšli s manifestom (D-37). `enabled` je
//! samostatný stĺpec, lebo `PATCH /plugins/{id}` ho mení bez prepisu
//! manifestu a inštalácia dopadá ako `enabled = 0` (doc 1267 §6).

use rusqlite::{Connection, params};
use serde_json::Value;

/// Id „modulu" v tabuľke `module_schema` — kľúč tohto uzlového rebríčka.
/// Nie je to modul v zmysle `ModuleRegistry` (žiadne `/m/` routy, žiadne
/// op druh): je to len identifikátor schémy, rovnako ako v testoch
/// mechanizmu (`"f17a"`, `"d62gap"` … v `store.rs`).
pub const PLUGIN_REGISTRY_MODULE_ID: &str = "plugins";

/// Verzia binárky tohto rebríčka = najvyššie deklarované `version` v
/// [`PLUGIN_REGISTRY_MIGRATIONS`]. Rovnaká invarianta ako
/// `Module::version()` pre moduly: migrácia nad touto verziou by sa ticho
/// preskočila (D-62).
pub const PLUGIN_REGISTRY_SCHEMA_VERSION: i64 = 1;

/// **UP** migrácia V1 — tabuľka `plugins` (STRICT, rovnaký štýl ako
/// `fin_*`; `manifest` je JSON text.manifest).
///
/// `id` z manifestu je už sanizovaný pri inštalácii (`package.rs`:
/// `^[A-Za-z0-9._-]+$`), takže hodnota PRIMARY KEY je vždy bezpečná
/// cesta aj ako kľúč.
pub const PLUGIN_MIGRATION_V1: &str = "
CREATE TABLE plugins (
    id           TEXT    NOT NULL PRIMARY KEY,
    manifest     TEXT    NOT NULL,
    enabled      INTEGER NOT NULL DEFAULT 0,
    installed_at INTEGER NOT NULL
) STRICT;
";

/// **DOWN** migrácia V1 — zruší tabuľku celú (obsah registrácie je
/// zneplatnený; súbor `data_dir/plugins/**` maže operátor, nie SQL).
/// Rebríček je dopredu (D-62), preto DOWN nie je registrovaný v
/// [`PLUGIN_REGISTRY_MIGRATIONS`] — rovnaká konvencia ako
/// `accounts::MIGRATION_V24_DOWN` / `expense_attachments::MIGRATION_V27_DOWN`.
pub const PLUGIN_MIGRATION_V1_DOWN: &str = "
DROP TABLE plugins;
";

/// Deklarovaný rad tohto rebríčka — číta ho [`super::apply_registry_migrations`].
pub fn plugin_registry_migrations() -> Vec<myhsn_core::modules::ModuleMigration> {
    vec![myhsn_core::modules::ModuleMigration {
        version: 1,
        sql: PLUGIN_MIGRATION_V1,
    }]
}

/// Riadok registra — surový manifest + stav. `manifest` je ten istý JSON,
/// ktorý vznikol validáciou balíka v [`super::package`].
#[derive(Debug, Clone)]
pub struct PluginRow {
    pub id: String,
    /// JSON manifestu (`plugin.toml` preložený do JSON validáciou).
    pub manifest: Value,
    pub enabled: bool,
    pub installed_at: u64,
}

/// Všetky riadky registra, deterministicky podľa `id` (pre `GET /plugins`).
pub fn list_plugins(conn: &Connection) -> Result<Vec<PluginRow>, rusqlite::Error> {
    let mut stmt = conn.prepare("SELECT id, manifest, enabled, installed_at FROM plugins ORDER BY id")?;
    let rows = stmt.query_map([], |r| {
        Ok(PluginRow {
            id: r.get(0)?,
            manifest: serde_json::from_str::<Value>(&r.get::<_, String>(1)?).unwrap_or(Value::Null),
            enabled: r.get::<_, i64>(2)? != 0,
            installed_at: r.get::<_, i64>(3)? as u64,
        })
    })?;
    rows.collect()
}

/// Jeden riadok podľa `id` (`None` = doplnok nie je nainštalovaný).
pub fn get_plugin(conn: &Connection, id: &str) -> Result<Option<PluginRow>, rusqlite::Error> {
    let mut stmt =
        conn.prepare("SELECT id, manifest, enabled, installed_at FROM plugins WHERE id = ?1")?;
    let mut rows = stmt.query_map(params![id], |r| {
        Ok(PluginRow {
            id: r.get(0)?,
            manifest: serde_json::from_str::<Value>(&r.get::<_, String>(1)?).unwrap_or(Value::Null),
            enabled: r.get::<_, i64>(2)? != 0,
            installed_at: r.get::<_, i64>(3)? as u64,
        })
    })?;
    rows.next().transpose()
}

/// Upsert inštalácie: nový riadok alebo prepis manifestu existujúceho `id`.
/// **`enabled` sa pri prepise NEMENÍ** — re-inštalácia rovnakého `id`
/// nedostáva automaticky práva, ktoré mal starý riadok (konzervatívne;
/// admin zapne explicitne cez `PATCH`). Nový riadok vždy `enabled = 0`
/// (doc 1267 §6: „Inštalácia je `enabled=false`").
pub fn upsert_plugin(
    conn: &mut Connection,
    id: &str,
    manifest: &Value,
    installed_at: u64,
) -> Result<(), rusqlite::Error> {
    let manifest_text = serde_json::to_string(manifest)
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    conn.execute(
        "INSERT INTO plugins (id, manifest, enabled, installed_at) VALUES (?1, ?2, 0, ?3)
         ON CONFLICT(id) DO UPDATE SET manifest = excluded.manifest, installed_at = excluded.installed_at",
        params![id, manifest_text, installed_at as i64],
    )?;
    Ok(())
}

/// Zapnutie/vypnutie doplnku (`PATCH /plugins/{id}`). Vráti počet
/// zasiahnutých riadkov (0 = doplnok neexistuje → 404 volajúci).
pub fn set_plugin_enabled(conn: &mut Connection, id: &str, enabled: bool) -> Result<u64, rusqlite::Error> {
    let n = conn.execute(
        "UPDATE plugins SET enabled = ?2 WHERE id = ?1",
        params![id, i64::from(enabled)],
    )?;
    Ok(n as u64)
}

/// Odinštalovanie: zmazanie riadku registra. Súbory v
/// `data_dir/plugins/<id>` maže volajúci (`super::admin`), nie SQL.
pub fn delete_plugin(conn: &mut Connection, id: &str) -> Result<u64, rusqlite::Error> {
    let n = conn.execute("DELETE FROM plugins WHERE id = ?1", params![id])?;
    Ok(n as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    fn store() -> Store {
        let s = Store::open_in_memory().unwrap();
        let mut s = s;
        s.apply_module_migrations(
            PLUGIN_REGISTRY_MODULE_ID,
            PLUGIN_REGISTRY_SCHEMA_VERSION,
            &plugin_registry_migrations(),
        )
        .unwrap();
        s
    }

    #[test]
    fn wi555_migration_up_down_ladder() {
        let mut s = store();
        // UP: tabuľka existuje a je STRICT.
        let conn = s.module_conn();
        let strict: String = conn
            .query_row("SELECT sql FROM sqlite_master WHERE name = 'plugins'", [], |r| r.get(0))
            .unwrap();
        assert!(strict.contains("STRICT"), "tabuľka plugins musí byť STRICT");
        // rebríček je súvislý 1..=verzia binárky (D-62)
        let versions: Vec<i64> = plugin_registry_migrations().iter().map(|m| m.version).collect();
        assert_eq!(versions, (1..=PLUGIN_REGISTRY_SCHEMA_VERSION).collect::<Vec<_>>());
        // DOWN: DROP TABLE funguje (SQLite ≥ 3.35 — bundled rusqlite).
        conn.execute_batch(PLUGIN_MIGRATION_V1_DOWN).unwrap();
        assert!(conn
            .prepare("SELECT 1 FROM plugins")
            .is_err(), "po DOWN tabuľka plugins nesmie existovať");
    }

    #[test]
    fn wi555_registry_crud() {
        let mut s = store();
        let manifest = serde_json::json!({
            "id": "sk.myhood.test", "name": "Test", "version": "1.0.0",
            "author": "MyHood", "license": "MIT", "protocol": 1,
            "provides": [{"kind": "converter", "from": "csv", "to": "mmb"}],
            "permissions": {"network": false, "max_runtime_s": 120, "max_memory_mb": 512, "max_output_mb": 64},
            "binaries": {}
        });
        {
            let conn = s.module_conn();
            upsert_plugin(conn, "sk.myhood.test", &manifest, 1000).unwrap();
            // inštalácia padá ako disabled
            let row = get_plugin(conn, "sk.myhood.test").unwrap().unwrap();
            assert!(!row.enabled);
            // upsert rovnakého id prepíše manifest, ale NEMENÍ enabled
            set_plugin_enabled(conn, "sk.myhood.test", true).unwrap();
            let manifest2 = serde_json::json!({ "id": "sk.myhood.test", "version": "2.0.0" });
            upsert_plugin(conn, "sk.myhood.test", &manifest2, 2000).unwrap();
            let row = get_plugin(conn, "sk.myhood.test").unwrap().unwrap();
            assert!(row.enabled, "re-inštalácia nesmie automaticky vypnúť");
            assert_eq!(row.manifest["version"], "2.0.0");
            assert_eq!(delete_plugin(conn, "sk.myhood.test").unwrap(), 1);
            assert!(get_plugin(conn, "sk.myhood.test").unwrap().is_none());
        }
        let rows = {
            let conn = s.module_conn();
            list_plugins(conn).unwrap()
        };
        assert!(rows.is_empty());
    }
}