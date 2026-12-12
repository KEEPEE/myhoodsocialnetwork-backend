//! F17b (MYHSN-72): **`config/node.toml` v repozitári musí platiť.**
//!
//! Test nie je okrasný: uzol pri neplatnom TOML **nespadne**, len modul zamkne
//! (`state = error`). Keby niekto premenoval kľúč limity v deklarácii modulu a
//! ponechal ho v `config/node.toml`, uzol by nabehol — a modul by zrazu
//! slúžil. Tento test takú divergciu chytí skôr, než sa pushne.
//!
//! Beží v **oboch** zostavách: light build neobsahuje modul `hello`, a preto
//! kontroluje len to, čo v skutočnosti obsahuje (parsovanie sekcie a to, že
//! mechanizmus nezlyhá).

use serde::Deserialize;

#[derive(Deserialize)]
struct ShippedConfig {
    modules: node::modules::ModulesConfig,
}

fn shipped() -> node::modules::ModulesConfig {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/node.toml");
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("cannot read {path}: {e}"));
    toml::from_str::<ShippedConfig>(&text)
        .unwrap_or_else(|e| panic!("config/node.toml neparsuje: {e}"))
        .modules
}

/// Každý kľúč v `[modules]` musí poznať binárka a každý limit musí poznať
/// príslušný modul.
#[test]
fn f17b_shipped_node_toml_matches_module_declarations() {
    let state = node::modules::ModulesState::builtin(shipped());

    // sekcia pre modul, ktorý v binárke nie je = preklep v názve. Oczakávaná
    // množina nie je hardcodovaná, ale odvodená od cargo features **tej**
    // zostavy: each `[modules.<id>]` kľúč buď pozná binárka, alebo je to
    // modul, ktorý táto zostava zámerne neobsahuje (light build bez
    // `module-hello` a od F18a/MYHSN-76 aj bez `module-finance`). Guard
    // tak chytí preklep (`financce`) v oboch zostavách.
    let mut expected: Vec<String> = Vec::new();
    #[cfg(not(feature = "module-hello"))]
    expected.push("hello".to_string());
    #[cfg(not(feature = "module-finance"))]
    expected.push("finance".to_string());
    expected.sort();
    assert_eq!(
        state.unknown_ids(),
        &expected,
        "config/node.toml obsahuje [modules.<id>] pre modul, ktorý nie je v binarke ani ho nevypína feature: {:?}",
        state.unknown_ids()
    );

    // žiadny limit nesmie byť neznámy, zlého typu ani mimo rozsahu
    for m in state.registry().all() {
        if let Some(err) = state.toml_limits_error(m.id()) {
            panic!(
                "config/node.toml má pre modul {} neplatny limit: {err}\n\
                 deklarovane kľúče: {:?}",
                m.id(),
                m.limits().iter().map(|s| s.key).collect::<Vec<_>>()
            );
        }
    }
}

/// Hodnoty v shipped konfigurácii sa **skutočne parsovali** — nie sú len
/// komentár vedľa. (Komentár sa k modulu nedostane, limit musí byť v dátach.)
#[cfg(feature = "module-hello")]
#[test]
fn f17b_shipped_limits_are_parsed_not_only_documented() {
    let cfg = shipped();
    let limits = cfg.configured_limits("hello");
    assert_eq!(
        limits.get("max_items").cloned(),
        Some(myhsn_core::modules::LimitValue::Integer(100)),
        "max_items musi byt v [modules.hello]"
    );
    assert_eq!(
        limits.get("label_max_chars").cloned(),
        Some(myhsn_core::modules::LimitValue::Integer(64))
    );
    assert_eq!(
        limits.get("qty_max").cloned(),
        Some(myhsn_core::modules::LimitValue::Integer(1_000_000))
    );
    // `enabled` nie je limit — keby flatten zlyhal, skončil by tu ako kľúč
    assert!(!limits.contains_key("enabled"));
}
