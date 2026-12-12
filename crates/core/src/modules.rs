//! **F17a (MYHSN-71):** mechanizmus modulov uzla — sans-IO časť (rozhodnutia
//! **D-36**, **D-37**, **D-38**).
//!
//! Tri vety, ktoré držia celý návrh:
//!
//! 1. **Autorita je server, manifest je signál pre UI** (D-36). Uzol v
//!    `GET /node/info` zverejní `modules: [{id, version, api, state,
//!    min_client, name}]`, ale žiadne z toho nie je právo — právo vždy
//!    rozhoduje server pri dopyte. `NODE_CAPS` sa preto **nemění** a
//!    prístup k modulom sa **neprenáša** v `Hello.caps`.
//! 2. **Brána je pred poradím** (D-37). Odmietnutie záznamu modulu musí
//!    nastať pred `alloc_seq`, inak odmietnutie nechá dieru v `node_seq`
//!    kanála (a diera v poradí je lacný DOS: posielaj nepovolené záznamy).
//! 3. **Jadro sa nesmie prerábať** (D-38). `PRAGMA user_version` jadra
//!    (`store::SCHEMA_VERSION`) a guard `SchemaTooNew` ostávajú nedotknuté;
//!    modul má vlastné číslovanie v tabuľke `module_schema` a vlastné
//!    migrácie. Modul novší než binárka nikdy **nespadne** uzol — len
//!    `state = error` a modul je vypnutý.
//!
//! # Prečo je trait v jadre a `router()` nie
//!
//! Jadro je sans-IO (D-29), preto tu nie je `router()` — axum pozná len
//! wrapper v `crates/node/src/modules/`. To, čo je skutočne nezávislé od
//! I/O (identifikátory, zoznam WS druhov, validácia operácie, znenie
//! migrácií), tu je.

use crate::record::{Envelope, RecordKind};

/// Identifikátor modulu — stabilný, krátky, bez medzier (`"hello"`,
/// budúca `"finance"`). Je to kľúč konfigurácie, auditu aj cesty `/m/<id>/`.
pub type ModuleId = &'static str;

/// Stav modulu na uzle. Pozor: je to **per-uzol** stav, nie vlastnosť
/// modulu — rovnaká binárka môže mať `hello` zapnutý a iná vypnutý.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ModuleState {
    /// Modul je zapnutý: cesty pod `/m/<id>/` odpovedajú, WS druhy sa pripúšťajú.
    Enabled,
    /// Modul je vypnutý: REST → `404 {"error":"module_disabled"}`, WS →
    /// `Reject` pred `alloc_seq`. Dáta **ostávajú** (D-36: `disable` nemaže).
    Disabled,
    /// Prebieha migrácia schémy modulu (prechodový stav, pri štarte uzla).
    Migrating,
    /// Migrácia zlyhala, alebo je modul **novší než binárka** (D-38).
    /// Uzol beží ďalej, modul je nedostupný, dôvod je v logu a v `detail`.
    Error,
}

impl ModuleState {
    pub fn as_str(self) -> &'static str {
        match self {
            ModuleState::Enabled => "enabled",
            ModuleState::Disabled => "disabled",
            ModuleState::Migrating => "migrating",
            ModuleState::Error => "error",
        }
    }

    /// `true` len pre `Enabled` — jediná hodnota, ktorá otvára REST aj WS
    /// bránu. `Migrating` aj `Error` zamykajú (modul nemôže odpovedať).
    pub fn is_enabled(self) -> bool {
        matches!(self, ModuleState::Enabled)
    }

    pub fn from_str_opt(s: &str) -> Option<Self> {
        match s {
            "enabled" => Some(ModuleState::Enabled),
            "disabled" => Some(ModuleState::Disabled),
            "migrating" => Some(ModuleState::Migrating),
            "error" => Some(ModuleState::Error),
            _ => None,
        }
    }
}

impl std::fmt::Display for ModuleState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Názvy modulu pre UI (D-36: manifest je signál pre UI, preto viac jazykov
/// — UI vyberie podľa locale a žiadne preklady nie sú v kóde apky).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ModuleName {
    pub sk: &'static str,
    pub en: &'static str,
    pub de: &'static str,
}

/// Jedna migrácia schémy modulu. `version` je verzia, ktorá schéma **vznikne**
/// (modul potom hlási `version() >= version`). SQL beží v jednej transakcii
/// s ostatnými migráciami tohto modulu (D-38).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ModuleMigration {
    pub version: i64,
    pub sql: &'static str,
}

/// Zdravie modulu pre `GET /admin/modules`. `detail` je diagnostika pre
/// operátora (napr. dôvod chyby migrácie), nie dôvod prístupu.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ModuleHealth {
    pub ok: bool,
    pub detail: Option<String>,
}

impl ModuleHealth {
    pub fn ok() -> Self {
        Self { ok: true, detail: None }
    }
    pub fn bad(detail: impl Into<String>) -> Self {
        Self { ok: false, detail: Some(detail.into()) }
    }
}

/// Odmietnutie operácie modulom. Dôvod je text pre log aj pre `Reject`;
/// strojovo rozlíšiteľný kód nie je potrebný — klient, ktorý píše do
/// modulu, pozná jeho kontrakt z `api_version()`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ModuleOpError {
    pub reason: String,
}

impl ModuleOpError {
    pub fn new(reason: impl Into<String>) -> Self {
        Self { reason: reason.into() }
    }
}

// --- F17b (MYHSN-72): limity modulu ----------------------------------------
//
// Sekcia `[modules.<id>]` v `node.toml` nesmie byť len prepínač `enabled`.
// Pravidlo F17b: **modul sám deklaruje**, aké limity pripúšťa a aké majú
// výchozie hodnoty; uzol prečíta hodnoty z konfigurácie, **validuje** ich
// voči deklarácii a **vynúti** ich na REST aj WS.
//
// Prečo deklaruje modul a nie uzol: uzol nepozná doménu modulu (D-38,
// „jadro sa nesmie prerábať“). Financie (F18) si prinesú `max_books` a
// `attachment_max_bytes` a uzol sa pri tom **nebude meniť** — stačí, že
// modul pridá `LimitSpec`. Kľúče, ktoré modul nedeklaruje, sú chyba
// konfigurácie, nie voľný priestor: preklep v `node.toml` nesmie ticho
// pustiť uzol do východiskových hodnôt, ktoré operátor myslel prísnejšie.
//
// Core nepozná `toml` ani `serde_json` (D-29), preto uzol prevedie hodnoty
// zo svojho formátu na [`LimitValue`] a všetky pravidlá platia na jednom
// mieste — tu. Testy tohto modulu preto bežia v **oboch** zostavách.

/// Popis jedného limitu, ktorý modul pripúšťa v `[modules.<id>]`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LimitSpec {
    /// kľúč v konfigurácii (`max_items`)
    pub key: &'static str,
    /// hodnota, ak ju konfigurácia nešpecifikuje
    pub default: i64,
    /// platný rozsah hodnoty; mimo neho je konfigurácia neplatná
    pub min: i64,
    pub max: i64,
}

/// Hodnota limitu tak, ako ju uzol vidí v konfigurácii (TOML alebo `meta`).
/// Nefalšuje typ: `max_items = "5"` je iná chyba ako `max_itemz = 5`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum LimitValue {
    Integer(i64),
    /// hodnota, ktorá nie je celé číslo — držíme názov typu pre hlásenie
    NonInteger(&'static str),
}

/// Dôvod, prečo konfigurácia limitov modulu neplatí.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum LimitError {
    /// kľúč, ktorý modul nedeklaruje (preklep, alebo cudzia sekcia)
    UnknownKey {
        key: String,
        allowed: Vec<&'static str>,
    },
    /// kľúč sedí, ale hodnota nie je celé číslo
    NonInteger { key: String, got: &'static str },
    /// kľúč aj typ sedia, hodnota je mimo deklarovaného rozsahu
    OutOfRange {
        key: String,
        value: i64,
        min: i64,
        max: i64,
    },
}

impl LimitError {
    /// Text pre log, `state = error` a `GET /admin/modules`. Obsahuje kľúč
    /// aj povolené kľúče — operátor musí z hlášky vedieť, čo prepísať.
    pub fn message(&self) -> String {
        match self {
            LimitError::UnknownKey { key, allowed } => format!(
                "neznamy kľuc limitu \"{key}\"; modul pripusta len: {}",
                allowed.join(", ")
            ),
            LimitError::NonInteger { key, got } => {
                format!("limit \"{key}\" musi byt cele cislo, konfiguracia ma {got}")
            }
            LimitError::OutOfRange { key, value, min, max } => format!(
                "limit \"{key}\" = {value} je mimo povoleneho rozsahu {min}..={max}"
            ),
        }
    }
}

/// Platné limity modulu po vyriešení konfigurácie (default → TOML → override).
/// `BTreeMap` nie je náhoda: poradie kľúčov je deterministické, takže
/// hlásenia aj JSON odpovede sú porovnateľné.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct ModuleLimits {
    values: std::collections::BTreeMap<String, i64>,
}

impl ModuleLimits {
    pub fn new(values: std::collections::BTreeMap<String, i64>) -> Self {
        Self { values }
    }

    pub fn get(&self, key: &str) -> Option<i64> {
        self.values.get(key).copied()
    }

    pub fn map(&self) -> &std::collections::BTreeMap<String, i64> {
        &self.values
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// Kľúč-po-kľúči: hodnoty z `over` majú prednosť. Volá to uzol pri
    /// spájaní TOML a runtime override (meta), teda v poradí, ktoré určuje
    /// kritérium „override má prednosť pred TOML“.
    pub fn merged(&self, over: &ModuleLimits) -> ModuleLimits {
        let mut values = self.values.clone();
        for (k, v) in &over.values {
            values.insert(k.clone(), *v);
        }
        ModuleLimits { values }
    }
}

/// Overí hodnoty limitov voči deklarácii, ale **neplní defaulty** — vráti
/// len tie kľúče, ktoré konfigurácia skutočne obsahuje. Presne to potrebuje
/// runtime override: keby sa do neho premietli aj defaulty, override by
/// nevedome prekryl hodnotu z TOML, ktorú operátor nespomenul.
///
/// Pravidlá sú tie isté ako v [`resolve_limits`] (neznámy kľúč, zlý typ,
/// rozsah) — jedno miesto, jedna súprava chýb.
pub fn validate_limits(
    spec: &[LimitSpec],
    configured: &std::collections::BTreeMap<String, LimitValue>,
) -> Result<ModuleLimits, LimitError> {
    let mut values = std::collections::BTreeMap::new();
    for (key, value) in configured {
        let Some(s) = spec.iter().find(|s| s.key == key.as_str()) else {
            let mut allowed: Vec<&'static str> = spec.iter().map(|s| s.key).collect();
            allowed.sort_unstable();
            return Err(LimitError::UnknownKey {
                key: key.clone(),
                allowed,
            });
        };
        let v = match value {
            LimitValue::NonInteger(t) => {
                return Err(LimitError::NonInteger {
                    key: key.clone(),
                    got: t,
                })
            }
            LimitValue::Integer(v) => *v,
        };
        if v < s.min || v > s.max {
            return Err(LimitError::OutOfRange {
                key: key.clone(),
                value: v,
                min: s.min,
                max: s.max,
            });
        }
        values.insert(key.clone(), v);
    }
    Ok(ModuleLimits { values })
}

/// Vyrieši limity modulu: defaulty zo `spec`, prekryté hodnotami z
/// `configured`. Každý kľúč v `configured` MUSÍ byť v `spec` — inak
/// [`LimitError::UnknownKey`]; nečíselná hodnota je
/// [`LimitError::NonInteger`] a hodnota mimo rozsahu
/// [`LimitError::OutOfRange`]. Vráti **prvý** problém v abecednom poradí
/// kľúčov, aby bola chyba deterministická (testovateľná).
pub fn resolve_limits(
    spec: &[LimitSpec],
    configured: &std::collections::BTreeMap<String, LimitValue>,
) -> Result<ModuleLimits, LimitError> {
    let mut values = std::collections::BTreeMap::new();
    for s in spec {
        values.insert(s.key.to_string(), s.default);
    }
    let set = validate_limits(spec, configured)?;
    for (k, v) in &set.values {
        values.insert(k.clone(), *v);
    }
    Ok(ModuleLimits { values })
}

// --- MYHSN-131: práva REST routov modulu ----------------------------------
//
// F17a dala modulom bránu **stavu** (`module_gate`), ale nie bránu
// **identity**: routy pod `/m/<id>/` odpovedali hocikomu, kto ich navštívi.
// Replikované zranenie (MYHSN-131): `POST /m/hello/items` bez hlavičky
// `Authorization` vrátil `201` a záznam sa naozaj uložil.
//
// Pravidlo je to isté ako pri limitoch (F17b) a je priamym dôsledkom D-36
// („manifest nie je právo — právo vždy rozhoduje server pri dopyte“):
// **právo deklaruje modul, rozhoduje uzol.** Uzol nesmie poznať doménu
// modulu (D-38), preto pri novom module (Financie, F18) nepridáva žiadnu
// vetvu — stačí, že modul pridá `RestRightSpec`.
//
// Východzie pravidlo je **`Authenticated`**, nie „povoliť všetko“: routa,
// o ktorej modul nič nepísal, je chránená. Prázdna deklarácia teda neznamená
// „žiadne práva“, ale „všetky moje routy chcú prihlásený účet“ — presný
// opak toho, aby nová routa bola defaultne otvorená.
//
// Prečo je `method` `&'static str` a nie `axum::http::Method`: jadro je
// sans-IO (D-29) a nesmie závisieť od HTTP typov. Uzol porovná
// `req.method().as_str()` a do zoznamu rout píše ten istý reťazec.

/// Právo, ktoré uzol vyžaduje na REST ceste modulu pod `/m/<id>/`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RestRight {
    /// Routa je **verejná** — prihlásenie sa nevyžaduje. Len tam, kde routa
    /// nečíta ani nepíše žiadne dáta (health probe). Musí to byť explicitná
    /// deklarácia modulu: východzie je `Authenticated`, nikdy nie `Public`.
    Public,
    /// Routa vyžaduje **prihlásený účet**: platnú (neexpirovanú, nezrušenú)
    /// session reláciu. Chýbajúci, neplatný alebo zrušený token → `401` s
    /// kódom `auth_required`, teda tou istou odpoveďou ako zvyšok API.
    Authenticated,
    /// Routa vyžaduje prihlásený účet **s F14a bitom** `bit`. Rozhoduje
    /// rovnaké pravidlo ako `api::require_perm`: admin a moderator s
    /// nastaveným bitom prejdú, pending účet → `403 account_pending`,
    /// nedostatok bitu → `403 insufficient_perms`.
    Perm(u32),
}

/// Deklarácia práva pre **jednu** routu modulu: `(path, method) → právo`.
///
/// `path` je presná cesta routy (`/m/hello/items`) bez query reťazca,
/// `method` je názov metódy (`"GET"`, `"POST"`) — porovnáva sa bez ohľadu na
/// veľkosť. Kľúč je ten istý pár, z ktorého uzol stavia router, takže
/// deklarácia aj routa majú jeden zdroj pravdy a test ich dáva dokopy.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct RestRightSpec {
    pub path: &'static str,
    pub method: &'static str,
    pub right: RestRight,
}

/// Explicitná deklarácia práva pre `(path, method)`, alebo `None`, ak o nej
/// modul nič nepísal. `None` **nie je** „povoliť“ — volajúci musí dosadiť
/// východzie [`RestRight::Authenticated`].
pub fn declared_right(specs: &[RestRightSpec], path: &str, method: &str) -> Option<RestRight> {
    specs
        .iter()
        .find(|s| s.path == path && s.method.eq_ignore_ascii_case(method))
        .map(|s| s.right)
}

/// Kontrakt modulu uzla. **Sans-IO:** žiadne I/O, žiadny axum, žiadna
/// úložňa — tie sú vo wrapperi v `crates/node/src/modules/` (D-29, D-36).
///
/// Implementácia musí byť `Send + Sync`, lebo register zdieľajú všetky
/// úlohy uzla (REST aj WS).
pub trait Module: Send + Sync {
    /// Stabilné id (`"hello"`).
    fn id(&self) -> ModuleId;
    /// Verzia schémy, ktorú táto binárka očakáva (najvyššia aplikovaná).
    fn version(&self) -> i64;
    /// Verzia REST/WS rozhrania modulu — klient sa podľa nej rozhoduje,
    /// či ovláda jeho operácie.
    fn api_version(&self) -> &'static str;
    /// Najnižšia verzia klientskej apky, ktorá modul zvládne (D-36:
    /// `min_client` je signál pre UI, nie brána na serveri).
    fn min_client(&self) -> &'static str;
    /// Názvy pre UI.
    fn name_i18n(&self) -> ModuleName;
    /// Migrácie schémy modulu, zoradené vzostupne podľa `version`.
    fn migrations(&self) -> Vec<ModuleMigration>;
    /// Kódy [`RecordKind`], ktoré patria tomuto modulu. Uzol ich pripustí
    /// len keď je modul zapnutý (D-37).
    fn ws_kinds(&self) -> Vec<u8>;
    /// Limity, ktoré tento modul **pripúšťa** v `[modules.<id>]`, a ich
    /// výchozie (**F17b, MYHSN-72**). Prázdna deklarácia znamená, že modul
    /// nepripúšťa žiadny kľúč okrem `enabled` — čokoľvek navyše je
    /// neznámy kľúč a uzol to odmietne (pozri [`resolve_limits`]).
    ///
    /// Deklaruje ich modul, nie uzol: uzol nepozná doménu modulu a pri
    /// novom module (Financie: `max_books`, `attachment_max_bytes`) sa
    /// nesmie meniť (D-38).
    fn limits(&self) -> Vec<LimitSpec> {
        Vec::new()
    }
    /// Práva REST routov tohto modulu (**MYHSN-131**). Deklarácia je na
    /// rovnakom mieste a z rovnakého dôvodu ako [`Module::limits`]: uzol
    /// nepozná doménu modulu, takže pri novom module sa nesmie meniť (D-38).
    ///
    /// **Prázdna deklarácia nie je „žiadne práva“** — routa, ktorú modul
    /// nedeklaruje, dostáva východzie [`RestRight::Authenticated`]. Tak
    /// funguje fail-closed: kto zabudne, ten sprísnil, nie otvoril.
    ///
    /// Deklarácia je o **routách**, nie o handleroch: uzol ju páruje s
    /// `(path, method)`, z ktorej stavia router. Ak modul deklaruje právo na
    /// routu, ktorú router nemá (alebo naopak), test to nahlási — presne to
    /// je ochrana proti novej route bez auth.
    fn rest_rights(&self) -> Vec<RestRightSpec> {
        Vec::new()
    }
    /// Overenie operácie pred alokáciou poradia (D-37). Volá sa až po
    /// overení obálky a kanála — modul teda dostáva platnú obálku.
    ///
    /// `limits` sú **platné** limity tohto uzla (TOML prekrytý override z
    /// `meta`), ktoré uzol vyriešil už pri štarte. Signatúra ich nesmie
    /// vynechať: keby ich mal modul zisťovať sám, musel by poznať úložňu,
    /// a to je presne to, čo sans-IO jadro poznať nesmie (D-29).
    fn validate_op(&self, env: &Envelope, limits: &ModuleLimits) -> Result<(), ModuleOpError>;
    /// Volanie pri zapnutí modulu. Chyba = modul sa nezapne (state `error`).
    fn on_enable(&self) -> Result<(), ModuleOpError> {
        Ok(())
    }
    /// Volanie pri vypnutí modulu. **Nesmie mazať dáta** (D-36); mazanie je
    /// samostatná akcia `purge`.
    fn on_disable(&self) -> Result<(), ModuleOpError> {
        Ok(())
    }
    /// Zdravie pre admin API.
    fn health(&self) -> ModuleHealth {
        ModuleHealth::ok()
    }
}

/// Statická tabuľka **všetkých** druhov záznamov, ktoré patria nejakému
/// modulu: `(kód druhu, id modulu)`.
///
/// Je **nepodmienená** (nezávisí od cargo features) zámerne: aj light build
/// bez `module-hello` musí vedieť, že druh `14` patrí modulu `hello` — inak
/// by taký záznam považoval za bežný a prijal ho, hoci modul v binárke nie
/// je. Kód druhu je vlastnosť drôtu, nie vlastnosť zostavy.
pub const MODULE_KINDS: &[(u8, ModuleId)] = &[
    (RecordKind::HelloItem as u8, "hello"),
    // **F18a (MYHSN-76, D-35):** fin.op patrí modulu Financie — aj light
    // build bez neho musí vedieť, že druh 15 nie je jadrový (inak by ho
    // prijal, hoci modul v binárke nie je).
    (RecordKind::FinOp as u8, "finance"),
];

/// Id modulu, ktorému patrí druh záznamu, alebo `None` (druh patrí jadru).
pub fn module_id_for_kind(kind: u8) -> Option<ModuleId> {
    MODULE_KINDS
        .iter()
        .find(|(k, _)| *k == kind)
        .map(|(_, id)| *id)
}

/// `true` ak druh patrí modulu (brána sa naňho pýta stavu modulu).
pub fn is_module_kind(kind: u8) -> bool {
    module_id_for_kind(kind).is_some()
}

// --- M9: dáta modulu sa nezrkadlia ani nefederujú --------------------------
//
// **Úprimné o tom, čo tu je a čo nie je.** V tomto repi existuje z oblasti
// zrkadlenia **len predikát** [`crate::channel::ChannelKind::mirrorable`]
// (rozhodnutie **D-19**: zrkadlia sa len `wall` a `mixed`) a jeho test
// (`channel.rs:425-427`). Skutočná **preprava** zrkadlenia či federácie medzi
// uzlami v repi **nie je** — `grep -rn "mirror\|federation"` nenájde nič
// iné. Teda sa nedá otestovať end-to-end, že sa modulové dáta nepreniesli,
// lebo sa nič neprenáša.
//
// To, čo sa vynútiť **dá**, je hranica: žiadny budúci mirror-eligible výber
// nesmie nikdy zahŕňať druh, ktorý patrí modulu. Pravidlo (**M9**):
//
// > druh záznamu, ktorý patrí modulu, **nikdy** nepatrí do množiny druhov,
// > ktoré sa smú zrkadliť / replikovať na iný uzol — bez ohľadu na to, že
// > kanál, v ktorom leží, je mirrorable.
//
// Funkcie sú **nepodmienené** (nezávisia od cargo features) a odvodzujú sa z
// [`MODULE_KINDS`], takže nový modul (napr. `finance`) dedikuje svoju hranicu
// automaticky — stačí, že ho autor pridá do tabuľky druhov. Testy, ktoré to
// držia, sú `m9_module_kinds_are_never_mirror_eligible` (jadro) a
// `m9_no_registered_module_kind_is_mirror_eligible` (register binárky).
//
// Hranica sa **netýka** auditu [`RecordKind::ModuleChange`] (13): ten nepatrí
// modulu, ale jadru (píše ho uzol), a replikácia auditov je otázka D-19, nie
// M9. M9 chráni **dáta modulu**.

/// `true` ak druh záznamu **smie** byť súčasťou zrkadlenia/replikácie na iný
/// uzol. Pre druhy modulu je to vždy `false` (**M9**).
pub fn mirror_eligible_kind(kind: u8) -> bool {
    !is_module_kind(kind)
}

/// Úplná podmienka zrkadlenia jedného záznamu, ktorú musí dodržať akákoľvek
/// budúca preprava: kanál musí byť mirrorable (D-19) **a** druh nesmie patriť
/// modulu (M9). Práve táto konjunkcia je to, čo sa ľahko pokazí — kanál
/// `wall` je mirrorable, no záznam modulu v ňom zrkadlený byť nesmie.
pub fn mirror_eligible(channel: crate::channel::ChannelKind, kind: u8) -> bool {
    channel.mirrorable() && mirror_eligible_kind(kind)
}

// --- fiktívny modul `hello` (spike F17a) ----------------------------------
//
// Skutočný modul (Financie, F18) bude mať vlastný crate. `hello` existuje
// len preto, aby sa mechanizmus dal otestovať bez viazanosti na doménu.

#[cfg(feature = "module-hello")]
pub mod hello {
    use super::{
        Envelope, LimitSpec, Module, ModuleId, ModuleLimits, ModuleMigration, ModuleName,
        ModuleOpError, RestRight, RestRightSpec,
    };
    use crate::record::{Payload, RecordKind};

    /// Schéma modulu `hello` v tejto binárke.
    pub const HELLO_SCHEMA_VERSION: i64 = 1;

    // --- kľúče limitov (F17b, MYHSN-72) ---------------------------------
    //
    // Konštanty, nie reťazce na dvoch miestach: REST handler v `node` aj
    // `validate_op` čítajú ten istý kľúč, takže preklep v kľúči sa nedá
    // urobiť a test porovnáva deklaráciu s použitím.

    /// Maximálny počet položiek v kolekcii modulu (`hello_item`).
    pub const LIMIT_MAX_ITEMS: &str = "max_items";
    /// Maximálna dĺžka popisku v znakoch.
    pub const LIMIT_LABEL_MAX_CHARS: &str = "label_max_chars";
    /// Maximálna hodnota `qty` jednej položky.
    pub const LIMIT_QTY_MAX: &str = "qty_max";

    /// Výchozie hodnoty — jediné miesto, z ktorého idú do `LimitSpec` aj do
    /// poistky v `validate_op` (keby volák limity nevyriešil).
    pub const DEFAULT_MAX_ITEMS: i64 = 100;
    pub const DEFAULT_LABEL_MAX_CHARS: i64 = 64;
    pub const DEFAULT_QTY_MAX: i64 = 1_000_000;

    /// **MYHSN-131:** práva REST routov tohto modulu — jediný zdroj pravdy
    /// pre to, kto smie na ktorú cestu pod `/m/hello/`.
    ///
    /// `ping` je **explicitne** `Public`: je to health probe bez dát a klient
    /// (apka, diagnostika) potrebuje zistiť verziu API modulu pred prihlásením.
    /// Výsledok je rovnaký, aký by dal východzí `Authenticated` len o krok
    /// voľnejšie — preto je tu deklarácia, nie východzie: východzie nesmie
    /// nikdy znamenať „otvorené“.
    ///
    /// `items` čítajú aj píšu **dáta modulu**, takže `Authenticated`. F14a
    /// bit tu **nie je** zámerne: `hello` nemá kanál, takže nemá čo znamená
    /// „člen kanála“ ani „moderátor tohto modulu“. Financie (F18) budú
    /// potrebovať právo viazané na členstvo v kanáli (`ChannelMember`-typ) a
    /// to je úloha F18, nie MYHSN-131.
    pub const REST_RIGHTS: &[RestRightSpec] = &[
        RestRightSpec {
            path: "/m/hello/ping",
            method: "GET",
            right: RestRight::Public,
        },
        RestRightSpec {
            path: "/m/hello/items",
            method: "GET",
            right: RestRight::Authenticated,
        },
        RestRightSpec {
            path: "/m/hello/items",
            method: "POST",
            right: RestRight::Authenticated,
        },
    ];

    /// Fiktívny modul na overenie mechanizmu (F17a).
    #[derive(Default)]
    pub struct HelloModule;

    impl Module for HelloModule {
        fn id(&self) -> ModuleId {
            "hello"
        }
        fn version(&self) -> i64 {
            HELLO_SCHEMA_VERSION
        }
        fn api_version(&self) -> &'static str {
            "1"
        }
        fn min_client(&self) -> &'static str {
            // spike: apka modul ešte neovláda; hodnota je signál pre UI (D-36)
            "0.0.0"
        }
        fn name_i18n(&self) -> ModuleName {
            ModuleName {
                sk: "Ukážkový modul",
                en: "Hello module",
                de: "Hallo-Modul",
            }
        }
        fn migrations(&self) -> Vec<ModuleMigration> {
            vec![ModuleMigration {
                version: 1,
                // Tabuľka patrí modulu, žije v tej istej DB a mizne len
                // `purge`-om (D-36: `disable` nemaže).
                sql: "CREATE TABLE IF NOT EXISTS hello_item (
                        id      INTEGER PRIMARY KEY AUTOINCREMENT,
                        label   TEXT    NOT NULL,
                        qty     INTEGER NOT NULL DEFAULT 1,
                        created INTEGER NOT NULL
                      );",
            }]
        }
        fn ws_kinds(&self) -> Vec<u8> {
            vec![RecordKind::HelloItem.code()]
        }
        /// **MYHSN-131:** práva routov — pozri [`REST_RIGHTS`].
        fn rest_rights(&self) -> Vec<RestRightSpec> {
            REST_RIGHTS.to_vec()
        }
        /// **F17b:** modul deklaruje tri limity. `max_items` je limit na
        /// **kolekciu** (pozrie ho uzol, lebo počet riadkov pozná len on —
        /// sans-IO modul ho nemôže zistiť), `label_max_chars` a `qty_max`
        /// sú limity **jednej operácie** a tie strážime priamo tu, teda na
        /// WS aj na REST ceste.
        fn limits(&self) -> Vec<LimitSpec> {
            vec![
                LimitSpec {
                    key: LIMIT_MAX_ITEMS,
                    default: DEFAULT_MAX_ITEMS,
                    min: 0,
                    max: 100_000,
                },
                LimitSpec {
                    key: LIMIT_LABEL_MAX_CHARS,
                    default: DEFAULT_LABEL_MAX_CHARS,
                    min: 1,
                    max: 1024,
                },
                LimitSpec {
                    key: LIMIT_QTY_MAX,
                    default: DEFAULT_QTY_MAX,
                    min: 1,
                    max: 1_000_000_000,
                },
            ]
        }
        fn validate_op(&self, env: &Envelope, limits: &ModuleLimits) -> Result<(), ModuleOpError> {
            // modul platí len svoj druh — iný druh sem nepatrí (brána v
            // `ws.rs` volá tento overovač až po tom, čo zistila, že druh
            // patrí tomuto modulu)
            match env.payload().map_err(|e| ModuleOpError::new(format!("telo: {e:?}")))? {
                Payload::HelloItem { label, qty } => {
                    // `unwrap_or(default)` je poistka, nie cesta: uzol podáva
                    // vyriešené limity vždy. Bez nej by zabudnutý argument
                    // znamenal voľný limit — to by bolo fail-open.
                    let label_max = limits
                        .get(LIMIT_LABEL_MAX_CHARS)
                        .unwrap_or(DEFAULT_LABEL_MAX_CHARS);
                    let qty_max = limits.get(LIMIT_QTY_MAX).unwrap_or(DEFAULT_QTY_MAX);
                    if label.is_empty() || label.chars().count() > label_max as usize {
                        return Err(ModuleOpError::new(format!(
                            "label musi mat 1..={label_max} znakov"
                        )));
                    }
                    if qty > qty_max as u64 {
                        return Err(ModuleOpError::new(format!(
                            "qty je prilis velke (max {qty_max})"
                        )));
                    }
                    Ok(())
                }
                other => Err(ModuleOpError::new(format!(
                    "modul hello neprijima druh {:?}",
                    other.kind()
                ))),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::RecordKind;

    /// Druhy, ktoré patria modulu, sú v tabuľke; jadrovo (Post, audity 6..=11)
    /// v nej nie je — inak by brána modulu zamietla bežné záznamy.
    #[test]
    fn module_kind_table_maps_only_module_kinds() {
        assert_eq!(
            module_id_for_kind(RecordKind::HelloItem.code()),
            Some("hello")
        );
        assert_eq!(
            module_id_for_kind(RecordKind::FinOp.code()),
            Some("finance")
        );
        assert_eq!(module_id_for_kind(RecordKind::Post.code()), None);
        assert_eq!(module_id_for_kind(RecordKind::ModuleChange.code()), None);
        for code in 0..=11u8 {
            assert!(
                !is_module_kind(code),
                "jadrový druh {code} nesmie patrit modulu"
            );
        }
    }

    /// **M9 (MYHSN-72):** žiadny druh, ktorý patrí modulu, nesmie byť
    /// mirror-eligible — a to ani v kanáli, ktorý mirrorable **je**. Test je
    /// nepodmienený (beží aj v light builde), lebo hranica je vlastnosť
    /// drôtu, nie vlastnosť zostavy.
    ///
    /// Čo test **nedokazuje**: preprava zrkadlenia/federácie v repi nie je
    /// (pozri komentár pri [`mirror_eligible_kind`]), takže tento test drží
    /// **hranicu**, nie implementáciu prenosu.
    #[test]
    fn m9_module_kinds_are_never_mirror_eligible() {
        use crate::channel::ChannelKind;

        // (1) každý druh v tabuľke modulov je z množiny vylúčený, a to aj v
        //     mirrorable kanáli — práve tu sa to ľahko pokazí
        for (code, id) in MODULE_KINDS {
            assert!(is_module_kind(*code), "{id} musi byt modulovy druh");
            assert!(
                !mirror_eligible_kind(*code),
                "modulovy druh {code} ({id}) nesmie byt mirror-eligible (M9)"
            );
            for ch in [ChannelKind::Wall, ChannelKind::Mixed, ChannelKind::Chat] {
                assert!(
                    !mirror_eligible(ch, *code),
                    "druh {code} nesmie byt eligible ani v kanali {}",
                    ch.as_str()
                );
            }
        }

        // (2) jadrové druhy (Post, audity 6..=11) a audit stavu modulu (13)
        //     mirror-eligible SÚ — inak by M9 pokazil D-19. Audit 13 nepatrí
        //     modulu, ale jadru; M9 chráni dáta modulu, nie audity uzla.
        for code in 0..=11u8 {
            assert!(mirror_eligible_kind(code), "jadrovy druh {code} ma byt eligible");
        }
        assert!(mirror_eligible_kind(RecordKind::ModuleChange.code()));

        // (3) M9 nemení D-19: kanálové pravidlo platí ďalej
        assert!(mirror_eligible(ChannelKind::Wall, RecordKind::Post.code()));
        assert!(mirror_eligible(ChannelKind::Mixed, RecordKind::Post.code()));
        assert!(!mirror_eligible(ChannelKind::Chat, RecordKind::Post.code()));
    }

    /// Stav sa parsovať musí z reťazca perzistentného v `meta` — neznáma
    /// hodnota je `None` (volák sa rozhodne sám, nič sa nehádže).
    #[test]
    fn module_state_roundtrips_and_only_enabled_is_open() {
        for s in [
            ModuleState::Enabled,
            ModuleState::Disabled,
            ModuleState::Migrating,
            ModuleState::Error,
        ] {
            assert_eq!(ModuleState::from_str_opt(s.as_str()), Some(s));
            assert_eq!(s.is_enabled(), matches!(s, ModuleState::Enabled));
        }
        assert_eq!(ModuleState::from_str_opt("zapnute"), None);
        assert_eq!(ModuleState::Error.as_str(), "error");
    }

    /// Hello modul hlási presne to, čo od neho mechanizmus očakáva: id,
    /// verziu, jeden WS druh a migrácie zoradené vzostupne.
    #[cfg(feature = "module-hello")]
    #[test]
    fn hello_module_declares_its_contract() {
        let m = hello::HelloModule;
        assert_eq!(m.id(), "hello");
        assert_eq!(m.version(), hello::HELLO_SCHEMA_VERSION);
        assert_eq!(m.ws_kinds(), vec![RecordKind::HelloItem.code()]);
        assert_eq!(m.name_i18n().sk, "Ukážkový modul");
        let mut versions: Vec<i64> = m.migrations().iter().map(|mig| mig.version).collect();
        versions.sort_unstable();
        assert_eq!(versions, (1..=m.version()).collect::<Vec<_>>());
        assert!(m.health().ok);
    }

    // --- F17b (MYHSN-72): limity ----------------------------------------
    //
    // Testy nižšie **nie sú** viazané na feature `module-hello`: stroj na
    // limity (`LimitSpec`, `resolve_limits`, `ModuleLimits`) je mechanizmus,
    // nie modul, takže ho obsahuje aj light build a musí v ňom bežať.

    /// Ukážková deklarácia — dva limity s rôznym rozsahom.
    fn spec() -> Vec<LimitSpec> {
        vec![
            LimitSpec {
                key: "max_items",
                default: 5,
                min: 0,
                max: 100,
            },
            LimitSpec {
                key: "label_max_chars",
                default: 8,
                min: 1,
                max: 64,
            },
        ]
    }

    fn configured(pairs: &[(&str, LimitValue)]) -> std::collections::BTreeMap<String, LimitValue> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    }

    /// Defaulty dostane každý deklarovaný kľúč a konfigurácia prekryje len
    /// to, čo deklaruje — nič sa nestratí, nič sa nevymyslí.
    #[test]
    fn f17b_limits_apply_defaults_then_configured_values() {
        let empty = std::collections::BTreeMap::new();
        let d = resolve_limits(&spec(), &empty).expect("prazdna konfiguracia");
        assert_eq!(d.get("max_items"), Some(5));
        assert_eq!(d.get("label_max_chars"), Some(8));

        let got = resolve_limits(
            &spec(),
            &configured(&[("max_items", LimitValue::Integer(0))]),
        )
        .expect("max_items = 0 je v rozsahu (min = 0)");
        assert_eq!(got.get("max_items"), Some(0), "nula je platny limit");
        assert_eq!(got.get("label_max_chars"), Some(8), "druhy kľuc ostava default");
    }

    /// **Kľúč, ktorý modul nedeklaruje, nesmie prejsť ticho.** Hláška musí
    /// menovať zlý kľúč aj povolené kľúče — operátor bez toho nevie, čo
    /// prepísať, a preklep v `node.toml` by sa skrýval ako „limit nefunguje“.
    #[test]
    fn f17b_unknown_limit_key_is_rejected_with_allowed_keys() {
        let err = resolve_limits(&spec(), &configured(&[("max_itemz", LimitValue::Integer(3))]))
            .expect_err("preklep v kľúči musí padnúť");
        match &err {
            LimitError::UnknownKey { key, allowed } => {
                assert_eq!(key, "max_itemz");
                assert_eq!(allowed, &["label_max_chars", "max_items"]);
            }
            other => panic!("cakany UnknownKey, prislo {other:?}"),
        }
        let msg = err.message();
        assert!(msg.contains("max_itemz"), "hlaska menuje zlý kľúč: {msg}");
        assert!(msg.contains("max_items"), "hlaska menuje povolené: {msg}");
    }

    /// Modul bez limitov nepripúšťa žiadny kľúč — aj `max_items = 5` je
    /// potom neznámy kľúč. (Drží to budúce moduly, ktoré limity nemajú.)
    #[test]
    fn f17b_module_without_limits_rejects_every_key() {
        let err = resolve_limits(&[], &configured(&[("max_items", LimitValue::Integer(5))]))
            .expect_err("prazdna deklarakcia = ziadny kľúč");
        assert!(matches!(err, LimitError::UnknownKey { .. }));
        assert!(err.message().contains("modul pripusta len"));
    }

    /// Zlý typ a hodnota mimo rozsahu sú vlastné chyby — nie to isté ako
    /// neznámy kľúč, a obe padnú. `min`/`max` sú hranice **platnej
    /// konfigurácie**, nie výchozie hodnoty.
    #[test]
    fn f17b_wrong_type_and_out_of_range_are_rejected() {
        let e = resolve_limits(
            &spec(),
            &configured(&[("max_items", LimitValue::NonInteger("string"))]),
        )
        .expect_err("retazec nie je limit");
        assert!(matches!(e, LimitError::NonInteger { .. }));
        assert!(e.message().contains("cele cislo"));

        let e = resolve_limits(&spec(), &configured(&[("max_items", LimitValue::Integer(101))]))
            .expect_err("nad max");
        match &e {
            LimitError::OutOfRange { key, value, min, max } => {
                assert_eq!((key.as_str(), *value, *min, *max), ("max_items", 101, 0, 100));
            }
            other => panic!("cakany OutOfRange, prislo {other:?}"),
        }
        let e = resolve_limits(
            &spec(),
            &configured(&[("label_max_chars", LimitValue::Integer(0))]),
        )
        .expect_err("nula pod min");
        assert!(matches!(e, LimitError::OutOfRange { .. }));
    }

    /// Chyba je deterministická: pri viacerých zlých kľúčoch dostaneme
    /// vždy toho istého (prvý v abecednom poradí), nie podľa poradia v TOML.
    #[test]
    fn f17b_first_error_is_deterministic() {
        let err = resolve_limits(
            &spec(),
            &configured(&[
                ("zzz_bad", LimitValue::Integer(1)),
                ("aaa_bad", LimitValue::Integer(1)),
            ]),
        )
        .expect_err("oba kľúče sú neznáme");
        match err {
            LimitError::UnknownKey { key, .. } => assert_eq!(key, "aaa_bad"),
            other => panic!("cakany UnknownKey, prislo {other:?}"),
        }
    }

    /// Override má prednosť pred TOML **kľúč-po-kľúči**: prekryje jeden
    /// limit a druhý ponechá. Toto je poloha, ktorú využíva runtime override
    /// v `meta`.
    ///
    /// Zároveň dôvod, prečo existuje [`validate_limits`] bez defaultov:
    /// keby sme override riešili cez `resolve_limits`, dostali by sme v ňom
    /// aj defaulty a tie by **ticho prekryli** hodnotu z TOML, ktorú
    /// operátor v override nespomenul (`max_items = 50` by spadlo na 5).
    #[test]
    fn f17b_merge_prefers_override_per_key() {
        let base = resolve_limits(
            &spec(),
            &configured(&[("max_items", LimitValue::Integer(50))]),
        )
        .unwrap();
        // override: len to, čo v ňom naozaj je — bez defaultov
        let over = validate_limits(
            &spec(),
            &configured(&[("label_max_chars", LimitValue::Integer(3))]),
        )
        .unwrap();
        assert_eq!(over.map().len(), 1, "override nesmie niesť defaulty");
        let merged = base.merged(&over);
        assert_eq!(merged.get("max_items"), Some(50), "TOML hodnotu nic neprekryl");
        assert_eq!(merged.get("label_max_chars"), Some(3), "override ma prednost");
        // puvodny objekt sa nemeni — ModulesState sa zdiela s Arc
        assert_eq!(base.get("label_max_chars"), Some(8));
    }

    /// Hello modul deklaruje limity a `validate_op` ich **skutočne použije**:
    /// hranica platí, o znak dlhšie padne, a dôvod obsahuje platnú hranicu
    /// (nie pevných 64) — teda WS odpoveď operátorovi povie, čo je nastavené.
    #[cfg(feature = "module-hello")]
    #[test]
    fn f17b_hello_declares_limits_and_validate_op_enforces_them() {
        use crate::record::{NodeStamp, Payload};

        let m = hello::HelloModule;
        let keys: Vec<&str> = m.limits().iter().map(|s| s.key).collect();
        assert_eq!(
            keys,
            vec![
                hello::LIMIT_MAX_ITEMS,
                hello::LIMIT_LABEL_MAX_CHARS,
                hello::LIMIT_QTY_MAX
            ]
        );
        for s in m.limits() {
            assert!(s.min <= s.default && s.default <= s.max, "default mimo rozsahu: {s:?}");
        }

        let env = Envelope::build(
            &[7u8; 32],
            &Payload::HelloItem {
                label: "123456".to_string(),
                qty: 10,
            },
            NodeStamp::new([0u8; 32], 0, 0, [0u8; 32]),
            b"",
            None,
        );

        // limity z konfigurácie: label max 5 znakov, qty max 9
        let limits = resolve_limits(
            &m.limits(),
            &configured(&[
                (hello::LIMIT_LABEL_MAX_CHARS, LimitValue::Integer(5)),
                (hello::LIMIT_QTY_MAX, LimitValue::Integer(9)),
            ]),
        )
        .unwrap();
        let err = m
            .validate_op(&env, &limits)
            .expect_err("6 znakov je nad limit 5");
        assert!(
            err.reason.contains("1..=5"),
            "dovod musi citat platnu hranicu, nie pevnych 64: {}",
            err.reason
        );

        // qty nad limitom
        let env_qty = Envelope::build(
            &[7u8; 32],
            &Payload::HelloItem {
                label: "ok".to_string(),
                qty: 10,
            },
            NodeStamp::new([0u8; 32], 0, 0, [0u8; 32]),
            b"",
            None,
        );
        let err = m.validate_op(&env_qty, &limits).expect_err("qty 10 > 9");
        assert!(err.reason.contains("max 9"), "dovod cita limit qty: {}", err.reason);

        // presne na hranici prejde (a default 64 platí, keď konfigurácia nič
        // nenadiktuje)
        let defaults = resolve_limits(&m.limits(), &std::collections::BTreeMap::new()).unwrap();
        let env_ok = Envelope::build(
            &[7u8; 32],
            &Payload::HelloItem {
                label: "12345".to_string(),
                qty: 9,
            },
            NodeStamp::new([0u8; 32], 0, 0, [0u8; 32]),
            b"",
            None,
        );
        assert!(m.validate_op(&env_ok, &defaults).is_ok());
    }

    // --- MYHSN-131: práva REST routov ------------------------------------

    /// `(path, method)` je kľúč deklarácie: cesta sa porovnáva presne,
    /// metóda bez ohľadu na veľkosť písmen (HTTP metóda je case-sensitive
    /// na drôte, ale TOML/deklarácia môže písať `get`).
    #[test]
    fn m131_declared_right_matches_exact_path_and_case_insensitive_method() {
        let specs = [
            RestRightSpec {
                path: "/m/x/ping",
                method: "GET",
                right: RestRight::Public,
            },
            RestRightSpec {
                path: "/m/x/items",
                method: "POST",
                right: RestRight::Authenticated,
            },
            RestRightSpec {
                path: "/m/x/secret",
                method: "GET",
                right: RestRight::Perm(1 << 4),
            },
        ];
        assert_eq!(declared_right(&specs, "/m/x/ping", "GET"), Some(RestRight::Public));
        assert_eq!(declared_right(&specs, "/m/x/ping", "get"), Some(RestRight::Public));
        assert_eq!(declared_right(&specs, "/m/x/items", "post"), Some(RestRight::Authenticated));
        assert_eq!(
            declared_right(&specs, "/m/x/secret", "GET"),
            Some(RestRight::Perm(1 << 4))
        );
        // ina metóda na tej istej ceste = žiadna deklarácia (brána dosadí
        // východzie, nie náhodnú deklaráciu susednej metódy)
        assert_eq!(declared_right(&specs, "/m/x/items", "GET"), None);
        // predpona ceste nestačí — `/m/x/items/extra` nie je `/m/x/items`
        assert_eq!(declared_right(&specs, "/m/x/items/extra", "POST"), None);
        assert_eq!(declared_right(&[], "/m/x/ping", "GET"), None);
    }

    /// `hello` nesmie mať ani jednu routu bez práva a `Public` smie mať len
    /// `ping`. Práve táto dvojička drží, že `Public` nikdy nevznikne ako
    /// východzie alebo omylom pri novej route.
    #[cfg(feature = "module-hello")]
    #[test]
    fn m131_hello_declares_every_route_and_only_ping_is_public() {
        let specs = hello::REST_RIGHTS;
        assert_eq!(specs.len(), 3, "hello ma tri routy, teda tri deklarácie");
        assert_eq!(
            declared_right(specs, "/m/hello/ping", "GET"),
            Some(RestRight::Public),
            "ping je verejny len ako explicitna deklarácia"
        );
        for (path, method) in [("/m/hello/items", "GET"), ("/m/hello/items", "POST")] {
            assert_eq!(
                declared_right(specs, path, method),
                Some(RestRight::Authenticated),
                "{method} {path} musi byt Authenticated"
            );
        }
        // `Perm` tu nesmie byť: hello nemá kanál, takže F14a bit nedáva zmysel
        // (channel-membership právo je úloha F18)
        assert!(
            !specs.iter().any(|s| matches!(s.right, RestRight::Perm(_))),
            "hello nesmie deklarovat Perm — nema kanál"
        );
        // trait metóda musí vrátať tú istú deklaráciu (node ju číta z traitu)
        let m = hello::HelloModule;
        assert_eq!(m.rest_rights(), specs.to_vec());
    }

    /// Modul, ktorý **neprepíše** `rest_rights()`, dostáva prázdnu deklaráciu.
    /// To nie je „žiadne práva = voľno": uzol z prázdného výsledku robí
    /// `Authenticated` (fail-closed). Jadro tu drží len zmluvu — prázdne.
    #[test]
    fn m131_trait_default_rest_rights_is_empty_not_permissive() {
        struct Bare;
        impl Module for Bare {
            fn id(&self) -> ModuleId {
                "bare"
            }
            fn version(&self) -> i64 {
                1
            }
            fn api_version(&self) -> &'static str {
                "1"
            }
            fn min_client(&self) -> &'static str {
                "0.0.0"
            }
            fn name_i18n(&self) -> ModuleName {
                ModuleName {
                    sk: "Bez prava",
                    en: "No right",
                    de: "Ohne Recht",
                }
            }
            fn migrations(&self) -> Vec<ModuleMigration> {
                Vec::new()
            }
            fn ws_kinds(&self) -> Vec<u8> {
                Vec::new()
            }
            fn validate_op(
                &self,
                _env: &Envelope,
                _limits: &ModuleLimits,
            ) -> Result<(), ModuleOpError> {
                Ok(())
            }
        }
        assert!(
            Bare.rest_rights().is_empty(),
            "východzia deklarácia je prázdny vektor"
        );
        // prázdna deklarácia nesmie nikdy vrátiť `Public` — `declared_right`
        // vráti None a to je to, čo node prekladá na `Authenticated`
        assert_eq!(declared_right(&Bare.rest_rights(), "/m/bare/anything", "GET"), None);
    }
}
