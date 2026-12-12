//! **F17a (MYHSN-71):** mechanizmus modulov uzla — serverová časť (rozhodnutia
//! **D-36**, **D-37**, **D-38**).
//!
//! Bez I/O časť (trait, stavy, tabuľka druhov) je v jadre
//! ([`myhsn_core::modules`]); tu je to, čo jadro poznať **nesmie** (D-29):
//! register modulov v binárke, čítanie stavu z úložne, axum routy pod
//! `/m/<id>/` a ich brána.
//!
//! Štyri brány, ktoré mechanizmus dáva dokopy:
//!
//! 1. **REST — stav** ([`module_gate`)] — middleware na routách, nie v handleri
//!    (D-37). Vypnutý modul → `404 {"error":"module_disabled"}`.
//! 2. **REST — identita a práva** ([`module_auth`], **MYHSN-131**)] — druhá
//!    vrstva za bránou stavu. Právo deklaruje modul
//!    ([`myhsn_core::modules::Module::rest_rights`]), východzie je
//!    `Authenticated`; 401/403 majú rovnaké kódy ako zvyšok API.
//! 3. **WS** ([`crate::ws`)] — brána pred `alloc_seq`, inak odmietnutie
//!    nechá dieru v poradí kanála.
//! 4. **Cargo feature** `module-hello` — light build routy **neobsahuje**,
//!    nie je len zakáže (pozri `crates/node/Cargo.toml`).

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{header, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Router;
use serde::Deserialize;
use serde_json::{json, Value};

use myhsn_core::modules::{
    declared_right, resolve_limits, validate_limits, LimitValue, Module, ModuleLimits, ModuleState,
    RestRight,
};

use crate::api::{self, lock, SharedStore};
use crate::store::Store;

/// **F18a (MYHSN-76, D-35):** modul Financie — knihy, nastavenia, členstvo.
/// Celá implementácia je v `node` (potrebuje JSON a SQL); jadro pozná len
/// druh `FinOp` v `MODULE_KINDS`. Light build bez feature ho neobsahuje:
/// routy `/m/finance/*` neexistujú a `fin.op` sa odmietne (D-36).
#[cfg(feature = "module-finance")]
pub mod finance;
/// **WI 101 (D-82, rez 1):** samostatný kanál zálohy a obnovy **príloh** —
/// bloby, na ktoré odkazuje projekcia `fin_attachment` (media vrstva, D-33).
/// Archív `finbak` (F18p) sa **nemení**: karta výslovne vylučuje, aby sa
/// prílohy stali jeho verziou 2. Routy pod `/m/finance/*` kryje brána
/// `module_gate` rovnako; tá istá cargo feature.
#[cfg(feature = "module-finance")]
pub mod finance_att_backup;
/// **F18p (MYHSN-91, D-35):** záloha a obnova knihy financií — archív
/// logu (`fin.op` záznamy) + metadá, voliteľné šifrovanie heslom
/// (argon2id + AES-256-GCM), obnova replayom do novej knihy. Routy patria
/// pod `/m/finance/*` a sú súčasťou routeru modulu `finance` (brána
/// `module_gate` ich kryje rovnako); rovnaká cargo feature.
#[cfg(feature = "module-finance")]
pub mod finance_backup;
/// **WI 222 (F19, D-134):** CSV import — parser + mapovanie stĺpcov +
/// náhľad (preview) **bez zápisu** (doc 1019 §6). Žiadna REST ruta, žiadny
/// ledger — importér príde až F19d. Tá istá cargo feature ako zvyšok
/// financií (D-36).
#[cfg(feature = "module-finance")]
pub mod finance_csv;
/// **WI 355 (F19i):** presety CSV importu pre slovenské banky — **dáta, nie
/// kód** (hotové mapovanie stĺpcov: kódovanie, oddeľovač, formát dátumu a
/// sumy + hlavičková signature na rozpoznanie banky). Preset len **preplní**
/// existujúce vstupy stroja `finance_csv` (`CsvSettings` + `ColumnMap`) —
/// žiadny druhý parser (D-37). Žiadna REST ruta, žiadna tabuľka, žiadna
/// migrácia. Tá istá cargo feature ako zvyšok financií (D-36).
#[cfg(feature = "module-finance")]
pub mod finance_csv_presets;
/// **MYHSN-102-dup / karta 570:** informačný report `period_overlap` CSV
/// importu — detekcia prekrývajúceho sa obdobia výpisu pri driftujúcom
/// texte (memo/príjemca). Jedno pravidlo pre náhľad aj commit (D-37),
/// informačné — hlasná 409 stráž identických riadkov ostáva beze zmeny.
/// Žiadna REST ruta, žiadna tabuľka, žiadna migrácia. Tá istá cargo feature
/// ako zvyšok financií (D-36).
#[cfg(feature = "module-finance")]
pub mod finance_csv_overlap;
/// **WI 217 (F19.1):** read-only čítačka `.mmb` (doc 1019 §1–§2) — otvára
/// MMEX súbor len na čítanie, `PRAGMA integrity_check`, mur verzie, limit
/// veľkosti z uzlovej konfigurácie, ID ako i64. Cesta obsahuje „mmex“ —
/// konvencia stráže `clean-room` (MMEX identifikátory len pod ňou). Tá istá
/// cargo feature ako zvyšok financií (D-36).
#[cfg(feature = "module-finance")]
pub mod finance_mmex;
/// **WI 224 (F19, D-136):** QIF import — parser + náhľad (preview) **bez
/// zápisu** (doc 1019 §6, clean-room: kód MMEX sa nečítal). Zdieľa parser
/// sumy a formát dátumu s CSV rezom (WI 222). Žiadna REST ruta, žiadny
/// ledger — importér príde až F19d. Tá istá cargo feature ako zvyšok
/// financií (D-36).
#[cfg(feature = "module-finance")]
pub mod finance_qif;
/// **WI 332 (D-37, D-35):** spoločný formatter sumy — `format_amount_i64`
/// (WI 225) presunutý z `finance_csv_export`, aby ho exporty **aj klientské
/// vety** volali z jedného miesta. Žiadna DB, žiadna ruta. Tá istá cargo
/// feature ako zvyšok financií (D-36).
#[cfg(feature = "module-finance")]
pub mod finance_amount;
/// **WI 225 (F19, D-136):** export knižných transakcií do **CSV textu**
/// (MMEX štýl, doc 1019 §6) — čisté funkcie bez DB, náhľad bez zápisu.
/// Zdieľa formát dátumu, mierku meny a parser sumy s CSV rezom (WI 222).
/// Žiadna REST ruta, žiadny ledger. Tá istá cargo feature ako zvyšok
/// financií (D-36).
#[cfg(feature = "module-finance")]
pub mod finance_csv_export;
/// **WI 223 (F19):** mapovanie `.mmb` → model kníh — **náhľad bez zápisu**
/// (dry-run report) nad čítačkou z WI 217: počty, mapovacie záznamy
/// (`fin_import_map`-tvar v pamäti), report zaokrúhlení (half away from
/// zero, mierka VŽDY zo zdroja — nikdy tiché `2`) a varovania. Žiadny
/// `Store`/`INSERT`/`fin.op`/projekcia/mutujúca ruta. Cesta obsahuje
/// „mmex“ — stráž `clean-room`. Tá istá cargo feature (D-36).
#[cfg(feature = "module-finance")]
pub mod finance_mmex_map;
/// **WI 228 (F19, D-138):** OFX import — parser + náhľad (preview) **bez
/// zápisu** (doc 1019 §6, clean-room D-104: OFX je verejná špecifikácia, kód
/// MMEX sa nečítal). Ručný tokenizátor SGML 1.x aj XML 2.x, žiadna XML
/// knižnica a žiadna nová závislosť; parser sumy a mierku meny zdieľa s CSV
/// rezom (WI 222). Žiadna REST ruta, žiadny ledger — dedup voči knihe príde
/// až F19d. Tá istá cargo feature ako zvyšok financií (D-36).
#[cfg(feature = "module-finance")]
pub mod finance_ofx;

/// **WI 226 (F19f SPIKE):** export do `.mmb` — generovanie schémy v19
/// (doc 1019 §3+§5), write-once (nikdy neprepíšeme existujúci súbor),
/// mierka z dát (nikdy tichá 2), koš cez `DELETEDTIME`. Spike: žiadna REST
/// route, žiadny produkčný zápis na disk uzla. Cesta obsahuje „mmex“ —
/// konvencia stráže `clean-room`. Tá istá cargo feature (D-36).
#[cfg(feature = "module-finance")]
pub mod finance_mmex_export;
/// **WI 354 (F19c BE):** MMEX prílohy v ZIP — čítačka/validátor ZIP
/// payloadu (veľkosť, zip-slip) + mmb obálka commit routy (`file` +
/// voliteľné `attachments_zip`). Párovanie referencií príloh so ZIP a
/// zápis cez existujúcu cestu príloh žijú v `finance::mmex_import` (D-37).
/// Cesta obsahuje „mmex“ — konvencia stráže `clean-room`. Tá istá cargo
/// feature (D-36).
#[cfg(feature = "module-finance")]
pub mod finance_mmex_attachments;
/// **WI 229 (F19, D-138):** export knižných transakcií do **QIF textu**
/// (doc 1019 §6, clean-room D-104: kód MMEX sa nečítal) — čisté funkcie bez
/// DB, **náhľad bez zápisu**, žiadna REST ruta. Reverzný pár k náhľadu QIF
/// (WI 224): dátum, sumy aj tvary `L`/`S` sa overujú spätne tým istým
/// parserom, preto je round-trip testovaný priamo v karte. Mierku meny,
/// formát dátumu a text sumy zdieľa s CSV rezom (WI 222/225). Tá istá
/// cargo feature ako zvyšok financií (D-36).
#[cfg(feature = "module-finance")]
pub mod finance_qif_export;
/// **WI 230 (F19, D-138):** import **XML Spreadsheet 2003** (Excel, doc 1019
/// §6) — parser + náhľad (preview) **bez zápisu** prvého hárku. Clean-room
/// D-104: formát je verejná Microsoft špecifikácia, kód MMEX sa nečítal;
/// parser je ručný tokenizátor (žiadna XML knižnica, žiadna nová závislosť).
/// Mapovanie stĺpcov, formát dátumu, parser sumy aj mierku meny zdieľa s CSV
/// rezom (WI 222). Žiadna REST ruta, žiadny ledger — importér príde až F19d.
/// Tá istá cargo feature ako zvyšok financií (D-36).
#[cfg(feature = "module-finance")]
pub mod finance_xml;
/// **WI 234 (F19, D-140):** export knižných transakcií do **XML Spreadsheet
/// 2003** (doc 1019 §6, clean-room D-104: verejná Microsoft špecifikácia, kód
/// MMEX sa nečítal) — čisté funkcie bez DB, **náhľad bez zápisu**, žiadna REST
/// ruta. Reverzný pár k náhľadu XML (WI 230): dátum, suma aj `ss:Name` sa
/// overujú spätne tým istým parserom, preto je round-trip testovaný priamo v
/// karte. Mierku meny, formát dátumu, text sumy a tokeny hlavičky zdieľa s CSV
/// rezom (WI 222/225). Tá istá cargo feature ako zvyšok financií (D-36).
#[cfg(feature = "module-finance")]
pub mod finance_xml_export;
/// **WI 236 (F19, D-140):** export knižných transakcií do **OFX** (SGML 1.x
/// aj XML 2.x, doc 1019 §6, clean-room D-104: OFX je verejná špecifikácia,
/// kód MMEX sa nečítal) — čisté funkcie bez DB, **náhľad bez zápisu**, žiadna
/// REST ruta. Reverzný pár k náhľadu OFX (WI 228): dátum, sumy, `FITID` aj
/// hodnoty sa overujú spätne tým istým parserom, preto je round-trip
/// testovaný priamo v karte. Mierku meny a text sumy zdieľa s CSV rezom
/// (WI 222/225). Tá istá cargo feature ako zvyšok financií (D-36).
#[cfg(feature = "module-finance")]
pub mod finance_ofx_export;
/// **WI 251 (F19, D-64):** REST `POST /m/finance/books/{b}/import/preview` —
/// upload súboru, **detekcia formátu z obsahu** a štruktúrovaný **náhľad bez
/// zápisu**. Napája hotové náhľadové funkcie (`.mmb` WI 223/235/237/239/241/
/// 243/247/248, CSV WI 222, QIF WI 224, OFX WI 228, XML WI 230) na jednu
/// routu; **nezapisuje** do úložne ani do knihy (žiadny `fin.op`, žiadny
/// INSERT). Vlastný strop tela (`MAX_IMPORT_BYTES`) — globálny
/// `GLOBAL_BODY_LIMIT_BYTES` sa nezvyšuje. Tá istá cargo feature (D-36).
#[cfg(feature = "module-finance")]
pub mod finance_import_preview;
/// **WI 255 (F19d, D-144):** REST `POST /m/finance/books/{b}/import/commit`
/// — zápis importu cez REST ako **tenká brána** nad existujúcou
/// write-knižnicou `finance::mmex_import::import_mmb` (WI 250): limit tela
/// → detekcia formátu → `require_manager` → `import_mmb` → počty. Žiadna
/// nová business logika, žiadna nová tabuľka (audit = `records`/`fin.op` +
/// `fin_applied_op`, D-35). Tá istá cargo feature (D-36).
#[cfg(feature = "module-finance")]
pub mod finance_import_commit;
/// **WI 564 (MYHSN-94 medzera):** priebeh importu `.mmb` v % — sink
/// write-knižnice, ktorý udalosti `(pct, processed, total)` pushuje
/// existujúcim WS mechanizmom (MsgType 12 `ImportProgress` za capom
/// `"import_progress"`). Hlavička modulu vysvetľuje, prečo commit REST
/// request-scoped a prečo nie ledger kanál knihy. Tá istá cargo feature
/// (D-36).
#[cfg(feature = "module-finance")]
pub mod finance_import_progress;
/// **WI 555 (F21-B, doc 1267 §6):** `POST /m/finance/books/{b}/import/convert`
/// — konverzia súboru cez **doplnok** (hostiteľ = uzlový modul
/// [`crate::plugins`]) a dočasný `converted_ref` (TTL 10 min, viazaný na
/// knihu a volajúceho). Aditívne rozšírenie importných obálok: `preview` aj
/// `commit` prijmú kľúč `converted_ref` namiesto `file` (jeden parser —
/// D-37). Výstup doplnku je nedôveryhodný: prechádza `detect_format` a pre
/// `mmb` `open_mmb_readonly` tou istou cestou ako upload (D-37). Tá istá
/// cargo feature ako zvyšok financií (D-36).
#[cfg(feature = "module-finance")]
pub mod finance_plugin_convert;
/// **WI 345 (F19d, G5d):** CSV vetva `POST /m/finance/books/{b}/import/commit`
/// — rozšírenie tela o JSON obálku (súbor base64 + mapovanie stĺpcov +
/// kódovanie + cieľový účet) a plán operácií. **Žiadna nová routa, žiadna
/// nová tabuľka, žiadny `INSERT`:** zápis ide cez
/// `finance::mmex_import::apply_plan`, teda tou istou atomickou write-
/// cestou ako `.mmb` (WI 250) — append → `parse_op` → `gate_op` → `apply_op`
/// v jednej transakcii, idempotencia cez `fin_applied_op`, `batch_id` pre
/// „vrátiť import“ (WI 300). Parser, mapovanie, sumu aj dátum dodáva
/// `finance_csv` (D-37). Tá istá cargo feature (D-36).
#[cfg(feature = "module-finance")]
pub mod finance_csv_import;
/// **WI 346 (F19e, G5d):** QIF vetva `POST /m/finance/books/{b}/import/commit`
/// — `!Type:Bank`/`Cash`/`CCard`, rozdelenia (`S`/`E`/`$`) a prevody
/// (`L[Názov]`). **Žiadna nová routa, žiadna nová tabuľka, žiadny `INSERT`:**
/// plán operácií ide cez `finance::mmex_import::apply_plan`, tou istou
/// atomickou write-cestou ako `.mmb` (WI 255) a CSV (WI 345). Parser, sumy v
/// i64 minor units, identitu záznamu aj väzbu nôh prevodu dodávajú
/// existujúce moduly (`finance_qif`, `finance_csv`, `finance::transfer_link`)
/// — D-37. OFX s FITID deduplikáciou je samostatné MR tej istej karty. Tá
/// istá cargo feature (D-36).
#[cfg(feature = "module-finance")]
pub mod finance_qif_import;
/// **WI 346 rez 2 (F19e, G5d):** OFX vetva `POST /m/finance/books/{b}/import/commit`
/// — `BANKMSGSRSV1` transakcie (SGML 1.x aj XML 2.x). **Žiadna nová routa,
/// žiadna nová tabuľka, žiadny `INSERT`:** plán operácií ide cez
/// `finance::mmex_import::apply_plan`, tou istou atomickou write-cestou ako
/// `.mmb` (WI 255), CSV (WI 345) a QIF (WI 346 rez 1). Karta menuje kľúč
/// duplicity **FITID**: `tx_id` sa derivuje z `(book_id, FITID)` tou istou
/// deriváciou ako iné importné id a záznam, ktorého id už v knihe je, sa
/// preskočí menovito — bez nového stĺpca a bez migrácie (D-100). Parser,
/// sumy v i64 minor units a deriváciu UUID dodávajú existujúce moduly
/// (`finance_ofx`, `finance_csv`, `finance::mmex_import`) — D-37. Tá istá
/// cargo feature (D-36).
#[cfg(feature = "module-finance")]
pub mod finance_ofx_import;
/// **WI 300 (G5e, rozhodnutie #3809):** REST
/// `POST /m/finance/books/{b}/import/undo` — vrátenie importnej dávky.
/// Tenká brána nad write-knižnicou `finance::mmex_import::undo_import`:
/// `require_manager` → telo `{batch_id}` → `undo_import` → počty. Žiadna
/// nová business logika, žiadna nová tabuľka (identita dávky je v `data`
/// operácií logu, D-100). Tá istá cargo feature (D-36).
#[cfg(feature = "module-finance")]
pub mod finance_import_undo;
/// **WI 567 (MYHSN-101, bod 1):** REST
/// `GET /m/finance/books/{b}/import/report/{batch_id}?format=json|csv|pdf`
/// — report zhody importnej dávky + export. Tenká brána nad knižnicou
/// `finance::mmex_import::import_report`: `require_manager` → derivácia →
/// formát. **Žiadna nová tabuľka, žiadna migrácia** — report je čistá
/// derivácia logu knihy (D-100, audit #7126); PDF tlačí tú istú mechaniku
/// strán čo faktúry (`finance_invoice_pdf::render_pdf_lines`). Tá istá
/// cargo feature (D-36).
#[cfg(feature = "module-finance")]
pub mod finance_import_report;
/// **WI 252 (F19, D-64):** REST `GET /m/finance/books/{b}/export?format=…`
/// — export knihy do CSV/QIF/OFX/XML/`.mmb` cez **existujúce exportéry**
/// (WI 225/229/236/234/226). Modul je jediná chýbajúca vrstva: číta
/// projekciu `fin_*` a prekladá ju na vstupné štruktúry exportérov.
/// **Čítacia cesta** — do úložne sa nezapisuje nič; `.mmb` sa píše do
/// dočasného súboru mimo úložne a `Drop` ho maže. Routa patrí do routeru
/// modulu `finance` (brána `module_gate`), tá istá cargo feature (D-36).
#[cfg(feature = "module-finance")]
pub mod finance_book_export;
/// **WI 534:** REST `GET /m/finance/books/{b}/export/accountant-package?month=YYYY-MM`
/// — mesačný balík pre účtovníka ako ZIP: `transactions.csv`,
/// `invoices.csv`, `invoices.xlsx` (všetko cez **existujúce** editory
/// `finance_book_export::render`, bajtovo identické s priamym exportom) a
/// `attachments/` — média triedy 3 viazané na živé doklady žiadaného
/// mesiaca (dátum dokladu, nie created_at prílohy; hlavička modulu
/// zdôvodňuje). Mesiac validuje hlasno (`export_month_invalid` pre zlý
/// formát aj budúcnosť). **Čítacia cesta** — žiadny `fin.op`, žiadna
/// migrácia, žiadny bump verzií. Tá istá cargo feature (D-36).
#[cfg(feature = "module-finance")]
pub mod finance_export_package;
/// **WI 271 (F20.4, D-36):** export **faktúr** do **CSV textu** — čisté
/// funkcie bez DB (vzor WI 225): vstupné štruktúry → CSV + počty a
/// varovania. Jeden riadok na **doklad** (hlavička, nie položky), `Druh`
/// strojovo `Issued`/`Received`, `Suma` hrubá suma vrátane dane a miera
/// meny **per riadok** z registra. Žiadna REST ruta, žiadny ledger, žiadna
/// migrácia — napojenie na projekciu je v `finance_book_export` (formát
/// `invoices`). Tá istá cargo feature ako zvyšok financií (D-36).
#[cfg(feature = "module-finance")]
pub mod finance_invoice_export;
/// **WI 340 (F20.6, D-179):** PDF faktúry — čistý generátor (D-09); routu
/// kreslí router modulu `finance`. Tá istá feature ako zvyšok financií.
#[cfg(feature = "module-finance")]
pub mod finance_invoice_pdf;
/// **WI 352 (F20.x, D-37):** export **transakcií a faktúr** do **XLSX** —
/// čistý generátor bez DB (vzor WI 225/271): tie isté pripravené listy
/// (`tx_sheet`, `invoice_sheet`) ako CSV, len vykreslené do typizovaných
/// buniek. Sumy hybridne: ≤ 15 platných cifier numerická bunka, > 15
/// textová (rozhodnutie #5748); dátumy sú sekvenčný deň s maskou
/// `yyyy-mm-dd`. **Bajty**, nie súbor na disku — čítacia cesta (WI 252).
/// Napojenie na projekciu je v `finance_book_export` (formát `xlsx`).
/// Tá istá cargo feature ako zvyšok financií (D-36).
#[cfg(feature = "module-finance")]
pub mod finance_xlsx_export;
#[cfg(feature = "module-hello")]
pub mod hello;

/// Konfigurácia jedného modulu z TOML sekcie `[modules.<id>]`.
///
/// **F17b (MYHSN-72):** sekcia nie je len prepínač. Kľúče okrem `enabled`
/// sú **limity** a zbierame je tu surové (`toml::Value`), lebo uzol musí
/// rozlíšiť tri rôzne chyby: neznámy kľúč, zlý typ a hodnotu mimo rozsahu.
/// Pravidlá aj výchozie pozná modul (`Module::limits()`), tu je len to, čo
/// napísal operátor.
#[derive(Clone, Debug, Deserialize)]
pub struct ModuleEntry {
    /// Serde default je **zapnuté** (D-36: modul, o ktorom konfigurácia nič
    /// nevie, tým nevypíname). Distribučná `config/node.toml` ale od
    /// rozhodnutia D-39 nesie `enabled = false`, lebo routy `/m/*` ešte nemajú
    /// autentizáciu (karta MYHSN-131). Vypnutie v TOML je trvalý default;
    /// runtime zmena cez admin API má prednosť a perzistuje sa v `meta`.
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Ďalšie kľúče sekcie = deklarované limity (`max_items = 50`, …).
    /// `flatten` je jediný spôsob, ako dostať „čokoľvek navyše“ bez toho,
    /// aby uzol poznal mená limitov jednotlivých modulov (D-38).
    #[serde(flatten, default)]
    pub limits: HashMap<String, toml::Value>,
}

fn default_enabled() -> bool {
    true
}

/// Sekcia `[modules]` v `config/node.toml`: mapa `id → entry`.
///
/// Neznámy **modul** má default **zapnutý** — kto modul v konfigurácii
/// nespomína, ten o ňom nič nevie a nemal by ho tým vypnúť. Neznámy
/// **kľúč limitu** naopak default nemá: padá (pozri [`resolve_limits`]).
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(transparent)]
pub struct ModulesConfig(pub HashMap<String, ModuleEntry>);

/// `toml::Value` → [`LimitValue`]: uzol nestráca informáciu o type, aby
/// hláška rozlíšila `max_items = "50"` od `max_itemz = 50`.
fn to_limit_value(v: &toml::Value) -> LimitValue {
    match v {
        toml::Value::Integer(i) => LimitValue::Integer(*i),
        toml::Value::String(_) => LimitValue::NonInteger("string"),
        toml::Value::Float(_) => LimitValue::NonInteger("real"),
        toml::Value::Boolean(_) => LimitValue::NonInteger("boolean"),
        toml::Value::Datetime(_) => LimitValue::NonInteger("datetime"),
        toml::Value::Array(_) => LimitValue::NonInteger("array"),
        toml::Value::Table(_) => LimitValue::NonInteger("table"),
    }
}

impl ModulesConfig {
    /// Default zo konfigurácie (bez ohľadu na runtime stav v `meta`).
    pub fn config_default(&self, id: &str) -> bool {
        self.0.get(id).map(|t| t.enabled).unwrap_or(true)
    }

    /// Surové kľúče limity, ktoré operátor napísal pre modul (bez `enabled`).
    /// Prázdne, ak sekcia `[modules.<id>]` v TOML nie je.
    pub fn configured_limits(&self, id: &str) -> BTreeMap<String, LimitValue> {
        let mut out = BTreeMap::new();
        if let Some(entry) = self.0.get(id) {
            for (k, v) in &entry.limits {
                out.insert(k.clone(), to_limit_value(v));
            }
        }
        out
    }

    /// Id v `[modules]`, ktoré **nie sú** v binárke. Uzol ich nepoužije, ale
    /// musí o nich vedieť: preklep v názve modulu (`[modules.helo]`) by
    /// inak znamenal „vypnul som modul“ a nič by nebolo vypnuté.
    pub fn unknown_ids(&self, known: &[&str]) -> Vec<String> {
        let mut out: Vec<String> = self
            .0
            .keys()
            .filter(|k| !known.iter().any(|i| i == &k.as_str()))
            .cloned()
            .collect();
        out.sort();
        out
    }
}

/// Registry modulov, ktoré sú **v tejto binárke**. Registrácia je statická
/// (žiadne dyn/`.so` — spike to nepotrebuje a statický register je
/// skúmateľný): light build sem `hello` nedostane.
#[derive(Clone, Default)]
pub struct ModuleRegistry {
    modules: Vec<&'static dyn Module>,
}

impl ModuleRegistry {
    /// Registry postavený z cargo features tejto zostavy.
    pub fn builtin() -> Self {
        // Lint `vec_init_then_push`: register sa stavia naraz, nie `Vec::new()`
        // a potom `push`. Rozdelené podľa feature, aby to platilo pre plnú
        // zostavu aj light build (`--no-default-features` bez `hello`/`finance`).
        #[cfg(all(feature = "module-hello", feature = "module-finance"))]
        let modules: Vec<&'static dyn Module> = vec![&hello::HELLO, &finance::FINANCE];
        #[cfg(all(feature = "module-hello", not(feature = "module-finance")))]
        let modules: Vec<&'static dyn Module> = vec![&hello::HELLO];
        #[cfg(all(not(feature = "module-hello"), feature = "module-finance"))]
        let modules: Vec<&'static dyn Module> = vec![&finance::FINANCE];
        #[cfg(not(any(feature = "module-hello", feature = "module-finance")))]
        let modules: Vec<&'static dyn Module> = Vec::new();
        Self { modules }
    }

    /// Registry z explicitného zoznamu. Verejné preto, lebo test mechanizmu
    /// (limity, brány) potrebuje modul, ktorý **nie je** viazaný na cargo
    /// feature — inak by sa testy limitov v light builde vôbec nespustili.
    pub fn with_modules(modules: Vec<&'static dyn Module>) -> Self {
        Self { modules }
    }

    pub fn all(&self) -> &[&'static dyn Module] {
        &self.modules
    }

    pub fn get(&self, id: &str) -> Option<&'static dyn Module> {
        self.modules.iter().copied().find(|m| m.id() == id)
    }

    /// Modul, ktorému patrí druh záznamu. Jadrovo (druhy 0..=11 a audit 13)
    /// `None` — tie nepatria žiadnemu modulu.
    ///
    /// Pozor: odpovedá len za moduly **v binárke**. Pre druh, ktorý patrí
    /// modulu mimo binárky, je pravdou `myhsn_core::modules::
    /// module_id_for_kind` — brána sa musí pýtať oboch (inak by light build
    /// prijal záznam modulu, ktorý neobsahuje).
    pub fn module_for_kind(&self, kind: u8) -> Option<&'static dyn Module> {
        let id = myhsn_core::modules::module_id_for_kind(kind)?;
        self.get(id)
    }
}

/// Zdieľaný stav mechanizmu modulov: čo je v binárke + čo hovorí konfigurácia.
/// `Clone` je lacný (Arc), zdieľa sa s REST aj WS.
///
/// `toml_limits` sú limity vyriešené **raz pri štarte** (žiadne I/O, len
/// TOML vs. deklarácia modulu). `Err(dôvod)` znamená, že operátor napísal
/// niečo, čo modul nepripúšťa — a to je trvalý stav uzla, nie chyba dopytu.
#[derive(Clone, Default)]
pub struct ModulesState {
    registry: Arc<ModuleRegistry>,
    config: Arc<ModulesConfig>,
    toml_limits: Arc<BTreeMap<String, Result<ModuleLimits, String>>>,
    unknown_ids: Arc<Vec<String>>,
}

impl ModulesState {
    pub fn builtin(config: ModulesConfig) -> Self {
        Self::new(ModuleRegistry::builtin(), config)
    }

    /// Postav stav a **hneď** vyrieš limity. Robí sa bez I/O, takže to
    /// prebehne aj v testoch aj pri štarte uzla rovnakou cestou; chybu
    /// nezahadzujeme — uložíme jej text a ukáže sa v logu, v `state = error`
    /// a v `GET /admin/modules` (D-38: uzol na tom nepadne).
    pub fn new(registry: ModuleRegistry, config: ModulesConfig) -> Self {
        let registry = Arc::new(registry);
        let known: Vec<&str> = registry.all().iter().map(|m| m.id()).collect();
        let unknown_ids = Arc::new(config.unknown_ids(&known));
        let mut toml_limits: BTreeMap<String, Result<ModuleLimits, String>> = BTreeMap::new();
        for m in registry.all() {
            let resolved = resolve_limits(&m.limits(), &config.configured_limits(m.id()))
                .map_err(|e| e.message());
            toml_limits.insert(m.id().to_string(), resolved);
        }
        Self {
            registry,
            config: Arc::new(config),
            toml_limits: Arc::new(toml_limits),
            unknown_ids,
        }
    }

    pub fn registry(&self) -> &ModuleRegistry {
        &self.registry
    }

    pub fn config(&self) -> &ModulesConfig {
        &self.config
    }

    /// Id z `[modules]`, ktoré táto binárka neobsahuje (len na logovanie).
    pub fn unknown_ids(&self) -> &[String] {
        &self.unknown_ids
    }

    /// Dôvod, prečo TOML limity tohto modulu neplatia (F17b). `None` =
    /// konfigurácia je v poriadku (alebo o module TOML nič nehovorí).
    pub fn toml_limits_error(&self, id: &str) -> Option<String> {
        self.toml_limits
            .get(id)
            .and_then(|r| r.as_ref().err().cloned())
    }

    /// Limity vyriešené **len z TOML a deklarácie** (bez runtime override),
    /// teda základ, nad ktorý sa kladie override z `meta`. `None` = modul
    /// nie je v binárke **alebo** je TOML neplatný — volajúci musí najprv
    /// ošetriť [`Self::toml_limits_error`]; vrátiť tu ticho defaulty by
    /// maskovalo chybu konfigurácie.
    ///
    /// Potrebuje to admin endpoint limitov (**MYHSN-72**): audit má ukázať
    /// `from`/`na` oproti **platným** hodnotám a reset sa vracia práve sem
    /// (TOML / deklarovaný default), nie k nule.
    pub fn toml_limits(&self, id: &str) -> Option<ModuleLimits> {
        self.toml_limits.get(id).and_then(|r| r.clone().ok())
    }

    /// **Platné** limity modulu: deklarovaný default → hodnota z TOML →
    /// runtime override z `meta` (F17b: override má prednosť, a používa
    /// **tú istú** per-uzol cestu ako stav modulu, teda prežíva reštart).
    ///
    /// `Err(dôvod)` = konfigurácia limitov je neplatná. Volajúci, ktorý
    /// chce odpovedať, musí modul zamknúť — preto je to `Result` a nie
    /// tichý default.
    pub fn effective_limits(&self, store: &Store, id: &str) -> Result<ModuleLimits, String> {
        let Some(m) = self.registry.get(id) else {
            return Err(format!("modul {id} nie je v tejto binarke"));
        };
        let spec = m.limits();
        let base = match self.toml_limits.get(id) {
            Some(Ok(l)) => l.clone(),
            Some(Err(msg)) => return Err(msg.clone()),
            // modul v binárke, TOML o ňom nič nepíše: čisté defaulty
            None => resolve_limits(&spec, &BTreeMap::new()).expect("defaulty modulu su platne"),
        };
        let raw = store
            .module_limits_override(id)
            .map_err(|e| format!("citanie override limitov: {e}"))?;
        let Some(text) = raw else {
            return Ok(base);
        };
        let map = parse_limits_json(&text)?;
        // override validujeme voči tej istej deklarácii; vráti LEN kľúče,
        // ktoré v override skutočne sú — inak by defaulty z deklarácie
        // prekryli hodnoty z TOML (chytá to test f17b_merge_prefers_override)
        let over = validate_limits(&spec, &map).map_err(|e| e.message())?;
        Ok(base.merged(&over))
    }

    /// Limity pre handler modulu. Pri neplatnej konfigurácii vráti
    /// deklarované defaulty, **nie** voľné limity: brána taký modul už
    /// zamkla (`effective_state` → `Error`), takže táto vetva je poistka
    /// proti fail-open, nie bežná cesta.
    pub fn limits(&self, store: &Store, id: &str) -> ModuleLimits {
        self.effective_limits(store, id).unwrap_or_else(|_| {
            self.registry
                .get(id)
                .and_then(|m| resolve_limits(&m.limits(), &BTreeMap::new()).ok())
                .unwrap_or_default()
        })
    }

    /// **Autoritatívny** stav modulu na tomto uzle (D-36):
    ///
    /// 1. modul nie je v binárke → `Disabled` (svet ho nemôže použiť),
    /// 2. **neplatné limity v konfigurácii → `Error`** (F17b),
    /// 3. runtime override v `meta` (admin API, prežíva reštart) → ten,
    /// 4. inak default z TOML `[modules.<id>] enabled`.
    ///
    /// Neznáma hodnota v `meta` je `Disabled` — pri stave úložne, ktorému
    /// nerozumieme, radšej zamkneme.
    ///
    /// Prečo pri neplatných limitoch `Error` a nie varovanie + default:
    /// limit je bezpečnostné opatrenie. Ticho prehladnúť `max_itemz = 5`
    /// znamená bežať s východzích 100, teda **práve to**, čo operátor chcel
    /// sprísniť. Zároveň uzol nesmie padnúť (D-38) — zostáva `Error`,
    /// brány sú zamknuté a dôvod je v logu aj v `GET /admin/modules`.
    pub fn effective_state(&self, store: &Store, id: &str) -> ModuleState {
        if self.registry.get(id).is_none() {
            return ModuleState::Disabled;
        }
        if self.toml_limits_error(id).is_some() || self.effective_limits(store, id).is_err() {
            return ModuleState::Error;
        }
        match store.module_state_override(id) {
            Ok(Some(s)) => ModuleState::from_str_opt(&s).unwrap_or(ModuleState::Disabled),
            Ok(None) => {
                if self.config.config_default(id) {
                    ModuleState::Enabled
                } else {
                    ModuleState::Disabled
                }
            }
            // chyba čítania = nevieme, a nevieme = zamknuté
            Err(_) => ModuleState::Disabled,
        }
    }

    /// `true` len ak je modul zapnutý — volá to REST brána aj WS brána.
    pub fn is_enabled(&self, store: &Store, id: &str) -> bool {
        self.effective_state(store, id).is_enabled()
    }

    /// Manifest pre `GET /node/info` (D-36): pole modulov s `id`, `version`,
    /// `api`, `state`, `min_client` a `name` v troch jazykoch. Je to
    /// **signál pre UI** — právo rozhoduje server pri dopyte.
    pub fn manifest(&self, store: &Store) -> Vec<Value> {
        self.registry
            .all()
            .iter()
            .map(|m| module_json(*m, self.effective_state(store, m.id())))
            .collect()
    }
}

/// Prevedie JSON override limitov (`{"max_items": 10}`) na surové hodnoty.
/// Chyba je text pre `state = error` — override píšeme do `meta` ako JSON,
/// lebo to je formát, ktorý už v `meta` máme (auditné a prepínacie kľúče).
///
/// `pub(crate)`: rovnakú konverziu potrebuje aj admin endpoint limitov
/// (**MYHSN-72**), aby sa telo requestu a hodnota uložená v `meta`
/// validovali **tou istou** cestou — inak by endpoint pripustil niečo, čo
/// by `effective_limits` neskôr zamklo.
pub(crate) fn parse_limits_json(text: &str) -> Result<BTreeMap<String, LimitValue>, String> {
    let value: Value =
        serde_json::from_str(text).map_err(|e| format!("override limitov nie je JSON: {e}"))?;
    let Some(obj) = value.as_object() else {
        return Err("override limitov musi byt objekt, nie pole alebo skala".to_string());
    };
    let mut out = BTreeMap::new();
    for (k, v) in obj {
        let lv = match v {
            Value::Number(n) => match n.as_i64() {
                Some(i) => LimitValue::Integer(i),
                None => LimitValue::NonInteger("number"),
            },
            Value::String(_) => LimitValue::NonInteger("string"),
            Value::Bool(_) => LimitValue::NonInteger("boolean"),
            Value::Null => LimitValue::NonInteger("null"),
            _ => LimitValue::NonInteger("array/objekt"),
        };
        out.insert(k.clone(), lv);
    }
    Ok(out)
}

/// **Štart modulov (D-38):** aplikuj migrácie všetkých modulov, ktoré sú v
/// tejto binárke. Kľúčné pravidlo: zlyhanie **nespadne uzol** — modul dostane
/// `state = error`, zostane vypnutý a uzol slúži ďalej (rovnako tak „modul je
/// novší než binárka“).
///
/// Volá to stavebník routeru ([`crate::build_router_with_modules`]), teda
/// rovnaké miesto, kadiaľ ide produkčný uzol aj integrné testy. Migrácie sú
/// idempotentné, takže opakovaný štart uzla je no-op.
///
/// **F17b (MYHSN-72):** pred migráciami sa overia **limity** z
/// `[modules.<id>]` voči deklarácii modulu. Je to jediné miesto, kde sa
/// chyba konfigurácie hlási operátorovi (log + `state = error` +
/// `GET /admin/modules`), a je to zámerne **pri štarte**, nie v handleri:
/// handler by chybu ukázal len tomu, kto práve pýta, a až po prvom dopyte.
pub fn start_modules(store: &SharedStore, modules: &ModulesState) {
    let registry = modules.registry();
    let mut s = store.lock().unwrap_or_else(|p| p.into_inner());

    // (1) sekcia `[modules.<id>]` pre modul, ktorý v binárke nie je:
    //     nepoužije sa, ale ticho to prehladnúť = nechat operátora veriť,
    //     že niečo nastavil. (Preklep v názve modulu je presne tento prípad.)
    for id in modules.unknown_ids() {
        tracing::warn!(
            module = %id,
            "modul: sekcia [modules.{id}] neexistuje v tejto binarke — konfiguracia sa nepoužije (F17b)"
        );
    }

    for m in registry.all() {
        // (2) limity: neplatná konfigurácia = modul do `error`, uzol beží ďalej
        if let Some(reason) = modules.toml_limits_error(m.id()) {
            let detail = format!("neplatna konfiguracia limitov: {reason}");
            if let Err(e) = s.set_module_error_detail(m.id(), Some(&detail)) {
                tracing::warn!(module = m.id(), error = %e, "modul: chybu limitov sa nepodarilo zaznamenat");
            }
            if let Err(e) = s.set_module_state_override(m.id(), Some("error")) {
                tracing::warn!(module = m.id(), error = %e, "modul: state=error sa nepodarilo zaznamenat");
            }
            tracing::warn!(
                module = m.id(),
                error = %reason,
                "modul: limity v [modules] su neplatne — state=error, uzol bezi dalej (D-38, F17b)"
            );
            continue;
        }

        // (3) konfigurácia je opäť platná: ak modul niesol `error` z
        //     predchádzajúceho štartu, musíme ho vymazať — inak by preklep
        //     v `node.toml` zablokoval modul navždy, aj po jeho oprave
        if s.module_state_override(m.id()).ok().flatten().as_deref() == Some("error") {
            let _ = s.set_module_error_detail(m.id(), None);
            let _ = s.set_module_state_override(m.id(), None);
            tracing::info!(
                module = m.id(),
                "modul: konfiguracia limitov je platna — povodny error stav zruseny (F17b)"
            );
        }

        match s.apply_module_migrations(m.id(), m.version(), &m.migrations()) {
            Ok(v) => tracing::info!(
                module = m.id(),
                schema = v,
                "modul: migrácie aplikované (F17a)"
            ),
            Err(e) => tracing::warn!(
                module = m.id(),
                error = %e,
                "modul: migrácie zlyhali — state=error, uzol beží ďalej (D-38)"
            ),
        }
    }
}

/// Jeden záznam manifestu. `state` je vždy aktuálny per-uzol stav, nie
/// deklarovaný stav modulu — inak by manifest klamal (D-36).
fn module_json(m: &dyn Module, state: ModuleState) -> Value {
    let name = m.name_i18n();
    json!({
        "id": m.id(),
        "version": m.version(),
        "api": m.api_version(),
        "state": state.as_str(),
        "min_client": m.min_client(),
        "name": { "sk": name.sk, "en": name.en, "de": name.de },
    })
}

/// Stav, ktorý modul má po admin akcii: `enable` → `Enabled`, `disable` →
/// `Disabled`, `purge` → stav sa **nemení** (`None`).
pub fn state_after_action(action: &str) -> Option<ModuleState> {
    match action {
        "enable" => Some(ModuleState::Enabled),
        "disable" => Some(ModuleState::Disabled),
        _ => None,
    }
}

/// Dáta, ktoré potrebuje routa modulu: úložňa (zámok) + stav mechanizmu.
/// **WI 101 (D-82, rez 1):** prídavné `media_rt` — kanál príloh potrebuje
/// adresár blobov (D-33), inak by si ho musel odvodzovať od cesty DB a
/// mýlil by sa pri prekrývajúcej konfigurácii. Aditívne pole: konštrukčné
/// miesta v rámci crateu sú aktualizované, žiadne verejné API sa neláme.
#[derive(Clone)]
pub struct ModuleRouterState {
    pub store: SharedStore,
    pub modules: ModulesState,
    pub media_rt: std::sync::Arc<crate::media::MediaRuntime>,
}

/// Vyber id modulu z cesty `/m/<id>/...`. `None` = cesta nepatrí modulu.
pub fn module_id_from_path(path: &str) -> Option<&str> {
    let rest = path.strip_prefix("/m/")?;
    let id = rest.split('/').next()?;
    if id.is_empty() {
        None
    } else {
        Some(id)
    }
}

/// **REST brána modulov (D-37):** middleware na routách pod `/m/`, nie
/// kontrola v handleri — handler na vypnutý modul sa vôbec nedostane, takže
/// nemôže zabudnúť overiť stav. Odpoveď je `404` s `{"error":
/// "module_disabled"}`: nie `444` (neexistuje v HTTP), nie `403` (to by
/// prezradilo existiu veci, ktorou smie hovoriť len zapnutý modul) a nie
/// `503` (to by tvrdilo, že uzol je dočasne nedostupný).
pub async fn module_gate(
    State(st): State<ModuleRouterState>,
    req: Request<Body>,
    next: Next,
) -> Response {
    let path = req.uri().path().to_string();
    let Some(id) = module_id_from_path(&path) else {
        // routa bez id modulu — brána nemá čo overiť (axum aj tak vráti 404)
        return next.run(req).await;
    };
    let state = {
        let store = lock(&st.store);
        st.modules.effective_state(&store, id)
    };
    if state.is_enabled() {
        return next.run(req).await;
    }
    module_disabled_response()
}

/// Odpoveď „modul tu nie je / nie je zapnutý“. Dva volajúci, **rovnaké
/// znenie**: [`module_gate`] (stav) a [`module_auth`] (modul mimo binárky,
/// kam sa normálne nedostaneme). Je to statické telo, nie `ApiError`, lebo
/// F17a to tak definuje a test `f17a_every_module_route_is_gated_when_disabled`
/// porovnáva presný reťazec.
fn module_disabled_response() -> Response {
    Response::builder()
        .status(StatusCode::NOT_FOUND)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"error":"module_disabled"}"#))
        .unwrap_or_else(|_| {
            Response::builder()
                .status(StatusCode::INTERNAL_SERVER_ERROR)
                .body(Body::empty())
                .expect("staticka odpoved")
        })
}

/// **MYHSN-131: brána identity a práv pre routy pod `/m/`.**
///
/// F17a kontrolovala len **stav** modulu; identitu nikto. Namerané zranenie:
/// `POST /m/hello/items` bez `Authorization` → `201` a záznam sa uložil.
///
/// Rozhodnutie (rovnaké logiky ako D-36/D-37):
///
/// * vrstva je **za** `module_gate` (vnútornejšia), takže vypnutý modul
///   odpovie `404` aj neprihlásenému — odpoveď neprezradí, že modul existuje;
/// * právo pre `(path, method)` berieme z deklarácie modulu
///   ([`Module::rest_rights`]); **východzie je `Authenticated`** — routa,
///   ktorú modul nedeklaroval, nie je otvorená, ale chránená (fail-closed);
/// * 401/403 majú **rovnaké strojové kódy ako zvyšok API** (`auth_required`,
///   `insufficient_perms`, `account_pending`), a to tak, že voláme tie isté
///   funkcie v `api.rs` — nie ich prepis. Kde sa líši text, líši sa len text.
///
/// Čo brána **nerobí**: nepreukazuje členstvo v kanáli. `hello` kanál nemá a
/// `ChannelMember`-typ práva je úloha F18 (Financie), nie tejto karty.
pub async fn module_auth(
    State(st): State<ModuleRouterState>,
    req: Request<Body>,
    next: Next,
) -> Response {
    let path = req.uri().path();
    let method = req.method().as_str();
    let Some(id) = module_id_from_path(path) else {
        // routa bez id modulu — brána nemá čo overiť (rovnako ako pri stave)
        return next.run(req).await;
    };
    let Some(m) = st.modules.registry().get(id) else {
        // modul nie je v binárke: router preňho neroutuje a `module_gate` ho
        // už zamkol. Aj tak odpovedáme 404, nie 401 — neexistujúci modul
        // nesmie tvrdiť, že potrebuje prihlásenie (D-36: 404 neprezradí existiu)
        return module_disabled_response();
    };
    let right = declared_right(&m.rest_rights(), path, method).unwrap_or(RestRight::Authenticated);
    if right == RestRight::Public {
        return next.run(req).await;
    }
    // Zámok držíme len počas rozhodovania — handler si ho vezme znova.
    // `actor_channel` je to isté, čo volajú F14c koncovky: 401 má kód
    // `auth_required` pre chýbajúci, neplatný aj zrušený token.
    let verdict = {
        let store = lock(&st.store);
        match api::actor_channel(&store, req.headers()) {
            Err(e) => Err(e),
            Ok(actor) => match right {
                // `require_perm` = tá istá vetva ako pre zvyšok API:
                // pending → 403 `account_pending`, bit chýba → 403
                // `insufficient_perms`, admin a moderator s bitom prejdú.
                RestRight::Perm(bit) => api::require_perm(&actor, bit, &perm_label(bit)),
                RestRight::Authenticated | RestRight::Public => Ok(()),
            },
        }
    };
    if let Err(e) = verdict {
        return e.into_response();
    }
    next.run(req).await
}

/// Ľudské meno F14a bitu pre text hlášky `insufficient_perms` — rovnaký
/// štýl ako `api.rs` (`"invite_users"`). Neznámy bit menujeme hex, aby
/// hláška nikdy netvrdila meno práva, ktoré v maske nie je.
fn perm_label(bit: u32) -> String {
    use myhsn_core::roles::{
        DELETE_POSTS, INVITE_USERS, MANAGE_CHANNELS, MODERATE_CHANNELS, MUTE_ACCOUNT,
    };
    match bit {
        MODERATE_CHANNELS => "moderate_channels".to_string(),
        DELETE_POSTS => "delete_posts".to_string(),
        INVITE_USERS => "invite_users".to_string(),
        MUTE_ACCOUNT => "mute_account".to_string(),
        MANAGE_CHANNELS => "manage_channels".to_string(),
        other => format!("bit {other:#x}"),
    }
}

/// SQL, ktorou sa modul exportuje a purge-uje. `purge` je samostatná akcia a
/// **musí** predchádzať export (D-36), preto uzol potrebuje vedieť, čo z
/// modulu exportovať — bez tohto adaptera by `purge` bol mazanie naslepo.
#[derive(Clone, Copy, Debug)]
pub struct ModuleSql {
    pub export: &'static str,
    pub purge: &'static str,
    pub count: &'static str,
}

/// Adapter `id → SQL`. Nový modul sem pridá jeden riadok; jadro (api.rs,
/// store.rs) sa pri tom **neprepisuje** (D-38). V light builde je prázdny,
/// takže export/purge neznamého modulu je 404 a nie mazanie naslepo.
pub fn module_sql(id: &str) -> Option<ModuleSql> {
    #[cfg(feature = "module-hello")]
    if id == hello::HELLO_ID {
        return Some(ModuleSql {
            export: hello::EXPORT_SQL,
            purge: hello::PURGE_SQL,
            count: hello::COUNT_SQL,
        });
    }
    #[cfg(feature = "module-finance")]
    if id == finance::FIN_ID {
        return Some(ModuleSql {
            export: finance::EXPORT_SQL,
            purge: finance::PURGE_SQL,
            count: finance::COUNT_SQL,
        });
    }
    let _ = id;
    None
}

// --- generické vykonanie SQL modulu -------------------------------------
//
// Jadro nepozná tabuľky modulov (D-38), preto export/purge/count idú cez
// všeobecné vykonanie SQL, ktorú dodá samotný modul.

/// Počet riadkov modulu (`count` SQL vráti jedno číslo).
pub fn module_count(store: &mut Store, sql: &str) -> Result<i64, crate::store::StoreError> {
    Ok(store
        .module_conn()
        .query_row(sql, [], |row| row.get::<_, i64>(0))?)
}

/// Export riadkov modulu ako JSON pole objektov (název stĺpca → hodnota).
pub fn module_rows_json(
    store: &mut Store,
    sql: &str,
) -> Result<Vec<Value>, crate::store::StoreError> {
    use rusqlite::types::ValueRef;
    let conn = store.module_conn();
    let mut stmt = conn.prepare(sql)?;
    let names: Vec<String> = stmt.column_names().map(|s| s.to_string()).collect();
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let mut obj = serde_json::Map::new();
        for (i, name) in names.iter().enumerate() {
            let v = match row.get_ref(i)? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(i) => json!(i),
                ValueRef::Real(f) => json!(f),
                ValueRef::Text(t) => Value::String(String::from_utf8_lossy(t).into_owned()),
                ValueRef::Blob(b) => json!({ "blob_len": b.len() }),
            };
            obj.insert(name.clone(), v);
        }
        out.push(Value::Object(obj));
    }
    Ok(out)
}

/// Vykonaj zápis modulu (`purge`). **F18a:** `purge` môže byť
/// viacstatementový (Financie mažú viac tabuliek naraz), preto
/// `execute_batch`; počet zmazaných riadkov volajúci počíta ako delta
/// `count` SQL (api.rs), nie z návratovej hodnoty.
pub fn module_exec(store: &mut Store, sql: &str) -> Result<(), crate::store::StoreError> {
    Ok(store.module_conn().execute_batch(sql)?)
}

/// Routy modulov. **Každá** routa pod `/m/` musí vzniknúť tu — vrstvy
/// [`module_gate`] a [`module_auth`] sa aplikujú na celý router, takže ju
/// nová routa nemôže obísť, a test
/// `f17a_every_module_route_is_gated_when_disabled` kontroluje, že zoznam
/// rout ([`hello::ROUTES`]) sedí s tým, čo router naozaj odpovedá.
///
/// **MYHSN-131:** nad bránou stavu je brána identity a práv. Poradie nie je
/// kozmetika: posledná `.layer()` je najvrchnejšia, takže `module_gate`
/// rozhoduje **pred** `module_auth` — vypnutý modul odpovie `404` aj
/// neprihlásenému, takže odpoveď neprezradí, že modul existuje (D-36).
pub fn modules_router(st: ModuleRouterState) -> Router {
    #[cfg_attr(
        not(any(feature = "module-hello", feature = "module-finance")),
        allow(unused_mut)
    )]
    let mut r: Router<ModuleRouterState> = Router::new();
    #[cfg(feature = "module-hello")]
    {
        r = r.merge(hello::router());
    }
    #[cfg(feature = "module-finance")]
    {
        r = r.merge(finance::router());
    }
    r.layer(axum::middleware::from_fn_with_state(
        st.clone(),
        module_auth,
    ))
    .layer(axum::middleware::from_fn_with_state(
        st.clone(),
        module_gate,
    ))
    .with_state(st)
}

/// Testovací modul pre **stroj limitov** (F17b / MYHSN-72).
///
/// Je na úrovni modulu (nie vnútri `mod tests`), lebo ho potrebujú aj
/// unit testy v `api.rs`: endpoint limitov je mechanizmus uzla, nie
/// súčasť modulu `hello`, takže musí byť testovateľný aj v **light
/// buildu** (`--no-default-features`), kde `hello` v binárke nie je.
/// Viazanie testov na register z cargo features by v light builde zrušilo
/// práve tú krytiny, ktorú F17b pridáva.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct LimitsTestModule;

#[cfg(test)]
pub(crate) static LIMITS_TEST: LimitsTestModule = LimitsTestModule;

#[cfg(test)]
impl myhsn_core::modules::Module for LimitsTestModule {
    fn id(&self) -> myhsn_core::modules::ModuleId {
        "limtest"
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
    fn name_i18n(&self) -> myhsn_core::modules::ModuleName {
        myhsn_core::modules::ModuleName {
            sk: "Test limitov",
            en: "Limits test",
            de: "Grenztest",
        }
    }
    fn migrations(&self) -> Vec<myhsn_core::modules::ModuleMigration> {
        Vec::new()
    }
    fn ws_kinds(&self) -> Vec<u8> {
        Vec::new()
    }
    /// Dva kľúče zámerne s **rôznymi rozsahmi** (0..=100 a 1..=64), aby
    /// chyba mimo rozsahu v odpovedi jednoznačne ukázala, ktorý limit
    /// klient porušil.
    fn limits(&self) -> Vec<myhsn_core::modules::LimitSpec> {
        vec![
            myhsn_core::modules::LimitSpec {
                key: "max_items",
                default: 5,
                min: 0,
                max: 100,
            },
            myhsn_core::modules::LimitSpec {
                key: "label_max_chars",
                default: 8,
                min: 1,
                max: 64,
            },
        ]
    }
    fn validate_op(
        &self,
        _env: &myhsn_core::record::Envelope,
        _limits: &myhsn_core::modules::ModuleLimits,
    ) -> Result<(), myhsn_core::modules::ModuleOpError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cesta → id modulu: brána sa nesmie nechať zmiasť ani chýbajúcou
    /// cestou, ani prázdny úsekom.
    #[test]
    fn f17a_module_id_from_path() {
        assert_eq!(module_id_from_path("/m/hello/ping"), Some("hello"));
        assert_eq!(module_id_from_path("/m/hello/items"), Some("hello"));
        assert_eq!(module_id_from_path("/m/finance/x"), Some("finance"));
        assert_eq!(module_id_from_path("/m/"), None);
        assert_eq!(module_id_from_path("/m"), None);
        assert_eq!(module_id_from_path("/node/info"), None);
    }

    /// Akcia `purge` **nesmie** meniť stav modulu (D-36: purge maže dáta,
    /// nie zapnutie/vypnutie); enable/disable áno.
    #[test]
    fn f17a_state_after_action() {
        assert_eq!(state_after_action("enable"), Some(ModuleState::Enabled));
        assert_eq!(state_after_action("disable"), Some(ModuleState::Disabled));
        assert_eq!(state_after_action("purge"), None);
    }

    /// Konfiguračný default: nezmienený modul je zapnutý (D-36),
    /// `[modules.hello] enabled = false` ho vypne.
    #[test]
    fn f17a_config_default_is_enabled_unless_toggled() {
        let empty = ModulesConfig::default();
        assert!(empty.config_default("hello"));
        let mut map = HashMap::new();
        map.insert(
            "hello".to_string(),
            ModuleEntry {
                enabled: false,
                limits: HashMap::new(),
            },
        );
        let cfg = ModulesConfig(map);
        assert!(!cfg.config_default("hello"));
        // iný modul sa netýka prepínača hello
        assert!(cfg.config_default("finance"));
    }

    /// TOML sekcia `[modules.hello] enabled = false` sa musí parsovať presne
    /// tak, ako ju píše `config/node.toml`.
    #[test]
    fn f17a_modules_config_parses_toml_section() {
        let toml = "\nhello = { enabled = false }\n";
        let cfg: ModulesConfig = toml::from_str(toml).expect("parse [modules]");
        assert!(!cfg.config_default("hello"));
        assert!(cfg.config_default("ine"));
    }

    /// Light build (`--no-default-features`) neobsahuje **žiadny** modul:
    /// register je prázdny, `module_sql` vráti `None` a router nemá routy.
    /// S plnou zostavou naopak `hello` je v registri.
    #[test]
    fn f17a_registry_follows_cargo_features() {
        let reg = ModuleRegistry::builtin();
        #[cfg(feature = "module-hello")]
        {
            assert!(reg.get("hello").is_some());
            assert!(module_sql("hello").is_some());
            assert_eq!(
                reg.module_for_kind(myhsn_core::record::RecordKind::HelloItem.code())
                    .map(|m| m.id()),
                Some("hello")
            );
        }
        #[cfg(not(feature = "module-hello"))]
        {
            assert!(reg.get("hello").is_none());
            assert!(module_sql("hello").is_none());
            // druh patrí modulu (vie to jadro), ale modul v binárke nie je
            assert!(myhsn_core::modules::module_id_for_kind(
                myhsn_core::record::RecordKind::HelloItem.code()
            )
            .is_some());
            assert!(reg
                .module_for_kind(myhsn_core::record::RecordKind::HelloItem.code())
                .is_none());
        }
        // **F18a:** rovnaká hra pre Financie — feature rozhoduje, či je v
        // binárke; jadro pozná druh 15 vždy.
        #[cfg(feature = "module-finance")]
        {
            assert!(reg.get("finance").is_some());
            assert!(module_sql("finance").is_some());
            assert_eq!(
                reg.module_for_kind(myhsn_core::record::RecordKind::FinOp.code())
                    .map(|m| m.id()),
                Some("finance")
            );
        }
        #[cfg(not(feature = "module-finance"))]
        {
            assert!(reg.get("finance").is_none());
            assert!(module_sql("finance").is_none());
            assert!(myhsn_core::modules::module_id_for_kind(
                myhsn_core::record::RecordKind::FinOp.code()
            )
            .is_some());
            assert!(reg
                .module_for_kind(myhsn_core::record::RecordKind::FinOp.code())
                .is_none());
        }
        // počet presne súhlasí s features (žiadny modul navyše, žiadny chýba)
        let expected = usize::from(cfg!(feature = "module-hello"))
            + usize::from(cfg!(feature = "module-finance"));
        assert_eq!(reg.all().len(), expected);
        // jadrovo nikdy nepatrí modulu
        assert!(reg
            .module_for_kind(myhsn_core::record::RecordKind::Post.code())
            .is_none());
    }

    /// **M9 (MYHSN-72):** žiadny WS druh **žiadneho** modulu, ktorý je v
    /// tejto binárke, nesmie patriť do množiny druhov, ktoré sa smú
    /// zrkadliť / replikovať na iný uzol. Test **iteruje register**, nie
    /// pevný zoznam — nový modul (Financie, F18) je ním pokrytý automaticky,
    /// stačí ho registrovať.
    ///
    /// V light builde je register prázdny, preto test aspoň overí tabuľku
    /// [`myhsn_core::modules::MODULE_KINDS`] — hranica je vlastnosť drôtu,
    /// nie zostavy. Opäť: preprava zrkadlenia v repi **nie je** (existuje len
    /// predikát `ChannelKind::mirrorable`, D-19), takže tento test drží
    /// hranicu, nie prenos.
    #[test]
    fn m9_no_registered_module_kind_is_mirror_eligible() {
        use myhsn_core::channel::ChannelKind;
        use myhsn_core::modules::{mirror_eligible, mirror_eligible_kind, MODULE_KINDS};

        let reg = ModuleRegistry::builtin();
        let mut checked = 0usize;
        for m in reg.all() {
            for kind in m.ws_kinds() {
                assert!(
                    !mirror_eligible_kind(kind),
                    "modul {} deklaruje WS druh {}, ktory je mirror-eligible (M9)",
                    m.id(),
                    kind
                );
                assert!(
                    !mirror_eligible(ChannelKind::Wall, kind),
                    "druh {} modulu {} sa nesmie zrkadlit ani v wall kanale",
                    kind,
                    m.id()
                );
                checked += 1;
            }
        }
        // druh mimo binárku je vylúčený tiež (jadro ho pozná z tabuľky)
        for (code, id) in MODULE_KINDS {
            assert!(
                !mirror_eligible_kind(*code),
                "druh {code} modulu {id} nesmie byt mirror-eligible (M9)"
            );
        }
        let _ = checked; // light build: register je prázdny, počet nie je čo overiť
                         // každý modul v binárke práve jeden WS druh (hello → 14, finance → 15)
        let expected = usize::from(cfg!(feature = "module-hello"))
            + usize::from(cfg!(feature = "module-finance"));
        assert_eq!(
            checked, expected,
            "každý modul binárky ma mat prave jeden WS druh"
        );
    }

    /// Modul mimo binárku je `Disabled` aj keby konfigurácia hovorila
    /// zapnuté — inak by light build ponúkal niečo, čo nevie obslúžiť.
    /// **F18a:** príklad modulu mimo binárky je `notes` (nikdy ho nevystavujeme);
    /// `finance` bol príklad pred F18a — dnes je v default zostave.
    #[test]
    fn f17a_module_absent_from_binary_is_disabled() {
        let store = Store::open_in_memory().unwrap();
        let st = ModulesState::builtin(ModulesConfig::default());
        assert_eq!(st.effective_state(&store, "notes"), ModuleState::Disabled);
        assert!(!st.is_enabled(&store, "notes"));
    }

    /// Per-uzol stav: runtime override (admin API) má prednosť pred TOML a
    /// zmaže sa iba explicitne — to je to, čo zaručuje, že vypnutie prežije
    /// reštart (kritérium DoD (a)).
    ///
    /// Test je viazaný na feature: `effective_state` má pre modul, ktorý v
    /// binárke nie je, vždy `Disabled` (pozri
    /// [`f17a_module_absent_from_binary_is_disabled`]), takže bez `hello` by
    /// nemal čo overiť. Light build tak nechytá falošný green.
    #[cfg(feature = "module-hello")]
    #[test]
    fn f17a_meta_override_beats_config_and_persists() {
        let mut store = Store::open_in_memory().unwrap();
        let mut map = HashMap::new();
        map.insert(
            "hello".to_string(),
            ModuleEntry {
                enabled: true,
                limits: HashMap::new(),
            },
        );
        let st = ModulesState::builtin(ModulesConfig(map));

        // bez override: platí TOML (zapnuté)
        assert_eq!(st.effective_state(&store, "hello"), ModuleState::Enabled);

        // admin vypne → override vyhrá nad TOML
        store
            .set_module_state_override("hello", Some("disabled"))
            .unwrap();
        assert_eq!(st.effective_state(&store, "hello"), ModuleState::Disabled);

        // reštart = nový Store z tej istej DB by dostal ten istý override;
        // tu to simulujeme novým Store s prepísaným kľúčom priamo v meta
        store
            .set_module_state_override("hello", Some("enabled"))
            .unwrap();
        assert_eq!(st.effective_state(&store, "hello"), ModuleState::Enabled);

        // neznáma hodnota = zamknuté (fail closed)
        store
            .set_module_state_override("hello", Some("zapnute"))
            .unwrap();
        assert_eq!(st.effective_state(&store, "hello"), ModuleState::Disabled);

        // zrušenie override vráti slovo konfigurácii
        store.set_module_state_override("hello", None).unwrap();
        assert_eq!(st.effective_state(&store, "hello"), ModuleState::Enabled);
    }

    /// Manifest nesmie obsahovať nič, čo nie je v binárke, a musí niesť
    /// aktuálny stav (kritérium DoD (c)).
    #[test]
    fn f17a_manifest_lists_only_binary_modules_with_live_state() {
        let mut store = Store::open_in_memory().unwrap();
        let st = ModulesState::builtin(ModulesConfig::default());
        let manifest = st.manifest(&store);
        let expected = usize::from(cfg!(feature = "module-hello"))
            + usize::from(cfg!(feature = "module-finance"));
        assert_eq!(manifest.len(), expected);
        let find = |id: &str| manifest.iter().find(|m| m["id"] == json!(id)).cloned();
        let _ = &find; // light build: žiadny modul v binárke, find sa nepoužije
        #[cfg(feature = "module-hello")]
        {
            let hello = find("hello").expect("hello v manifeste");
            assert_eq!(hello["state"], json!("enabled"));
            assert!(hello["min_client"].is_string());
            assert_eq!(hello["name"]["sk"], json!("Ukážkový modul"));
        }
        // **F18a:** Financie sú v manifeste default zostavy so slovenským
        // názvom a `min_client` (kritérium DoD (c) platí aj pre nový modul).
        #[cfg(feature = "module-finance")]
        {
            let fin = find("finance").expect("finance v manifeste");
            assert_eq!(fin["state"], json!("enabled"));
            assert!(fin["min_client"].is_string());
            assert_eq!(fin["name"]["sk"], json!("Financie"));
        }
        #[cfg(not(any(feature = "module-hello", feature = "module-finance")))]
        {
            assert!(manifest.is_empty());
        }
        // vypnutie sa premietne do manifestu okamžite
        store
            .set_module_state_override("hello", Some("disabled"))
            .unwrap();
        let after = st.manifest(&store);
        #[cfg(feature = "module-hello")]
        {
            let hello = after.iter().find(|m| m["id"] == json!("hello")).unwrap();
            assert_eq!(hello["state"], json!("disabled"));
        }
        #[cfg(not(any(feature = "module-hello", feature = "module-finance")))]
        assert!(after.is_empty());
    }

    // --- F17b (MYHSN-72): limity -----------------------------------------
    //
    // Testy nižšie **nesú** `cfg(feature = "module-hello")`. Stroju na limity
    // je mechanizmus, nie modul, takže je aj v light buildu — a keby sme ich
    // viazali na register z cargo features, v light builde by sa vôbec
    // nespustili (práve tá chyba, ktorú F17b rieši). Preto testovací modul
    // registrovaný explicitne.

    use std::sync::Mutex;

    /// Postav stav z **TOML textu** — teda tou istou cestou, akou sekciu
    /// `[modules]` číta `main.rs`. Test tak kryje aj serde, nie len stroj.
    fn limits_state(toml_section: &str) -> ModulesState {
        let cfg: ModulesConfig = toml::from_str(toml_section)
            .unwrap_or_else(|e| panic!("neplatny TOML: {e}\n---\n{toml_section}"));
        ModulesState::new(ModuleRegistry::with_modules(vec![&LIMITS_TEST]), cfg)
    }

    /// Limity sa **parsovali z TOML** a default doplní len to, čo operátor
    /// nenapísal.
    #[test]
    fn f17b_toml_limits_are_parsed_and_resolved() {
        let st = limits_state("\nlimtest = { enabled = true, max_items = 2 }\n");
        assert_eq!(st.toml_limits_error("limtest"), None);
        let store = Store::open_in_memory().unwrap();
        let l = st
            .effective_limits(&store, "limtest")
            .expect("platne limity");
        assert_eq!(l.get("max_items"), Some(2), "hodnota z TOML");
        assert_eq!(l.get("label_max_chars"), Some(8), "default druhy kľuc");
        // `enabled` NIE JE limit — nesmie sa objaviť medzi kľúčmi, inak by
        // ho validácia hlásila ako neznámy kľúč
        assert!(!l.map().contains_key("enabled"));
    }

    /// Modul bez sekcie v TOML beží na deklarovaných defaultoch.
    #[test]
    fn f17b_module_without_toml_entry_uses_declared_defaults() {
        let st = limits_state("");
        let store = Store::open_in_memory().unwrap();
        let l = st.effective_limits(&store, "limtest").expect("defaulty");
        assert_eq!(l.get("max_items"), Some(5));
        assert_eq!(st.effective_state(&store, "limtest"), ModuleState::Enabled);
    }

    /// **Neznámy kľúč limity:** uzol **neodmietne štart** a **nepoužije**
    /// východziu hodnotu potichu. Rozhodnutie (zdokumentované pri
    /// `effective_state`): modul ide do `state = error`, brány sú zamknuté,
    /// uzol slúži ďalej — a dôvod menuje zlý kľúč aj povolené kľúče.
    /// Dôvod: limit je bezpečnostné opatrenie, tichá východzía hodnota by
    /// bola presne to, čo operátor chcel sprísniť. Pád uzla by bol trest
    /// pre zvyšok siete (D-38).
    #[test]
    fn f17b_unknown_limit_key_locks_module_and_names_the_key() {
        let st = limits_state("\nlimtest = { enabled = true, max_itemz = 2 }\n");
        let reason = st.toml_limits_error("limtest").expect("chyba konfiguracie");
        assert!(reason.contains("max_itemz"), "hlaska menuje kľúč: {reason}");
        assert!(
            reason.contains("max_items"),
            "hlaska menuje povolené: {reason}"
        );

        let store = Store::open_in_memory().unwrap();
        assert_eq!(
            st.effective_state(&store, "limtest"),
            ModuleState::Error,
            "neplatny kľúč zamkne modul"
        );
        assert!(!st.is_enabled(&store, "limtest"));
    }

    /// Zlý typ a hodnota mimo rozsahu sú tiež chyba — nie tichá konverzia.
    #[test]
    fn f17b_wrong_type_and_out_of_range_lock_module() {
        let st = limits_state("\nlimtest = { enabled = true, max_items = 101 }\n");
        let reason = st.toml_limits_error("limtest").expect("mimo rozsahu");
        assert!(
            reason.contains("101") && reason.contains("0..=100"),
            "{reason}"
        );

        let st = limits_state("\nlimtest = { enabled = true, label_max_chars = \"vela\" }\n");
        let reason = st
            .toml_limits_error("limtest")
            .expect("retazec nie je cislo");
        assert!(reason.contains("cele cislo"), "{reason}");

        // desatinné číslo nie je celé číslo — TOML to rozlíši a uzol to má
        // oznámiť, nie orezať
        let st = limits_state("\nlimtest = { enabled = true, max_items = 2.5 }\n");
        assert!(st.toml_limits_error("limtest").is_some());
    }

    /// **Override má prednosť pred TOML** — a používa tú istú per-uzol
    /// cestu v `meta` ako stav modulu, teda prežíva reštart. Zároveň
    /// prekryje len kľúče, ktoré v override skutočne sú.
    #[test]
    fn f17b_meta_limits_override_beats_toml() {
        let st = limits_state("\nlimtest = { enabled = true, max_items = 50 }\n");
        let mut store = Store::open_in_memory().unwrap();
        assert_eq!(
            st.effective_limits(&store, "limtest")
                .unwrap()
                .get("max_items"),
            Some(50),
            "bez override platí TOML"
        );

        store
            .set_module_limits_override("limtest", Some(r#"{"max_items": 1}"#))
            .unwrap();
        let l = st.effective_limits(&store, "limtest").unwrap();
        assert_eq!(
            l.get("max_items"),
            Some(1),
            "override ma prednost pred TOML"
        );
        assert_eq!(
            l.get("label_max_chars"),
            Some(8),
            "kľúč, ktorý v override nie je, sa nesmie vrátiť z defaultu"
        );

        // zrušenie override sa vráti k TOML (rovnaká semantika ako pri stave)
        store.set_module_limits_override("limtest", None).unwrap();
        assert_eq!(
            st.effective_limits(&store, "limtest")
                .unwrap()
                .get("max_items"),
            Some(50)
        );
    }

    /// Override, ktorý modul nepripúšťa, je chyba ako každá iná: modul sa
    /// zamkne. Inak by priamočiara cesta `meta` umožnila obísť deklaráciu.
    #[test]
    fn f17b_invalid_override_locks_module() {
        let st = limits_state("\nlimtest = { enabled = true, max_items = 50 }\n");
        let mut store = Store::open_in_memory().unwrap();

        store
            .set_module_limits_override("limtest", Some(r#"{"max_itemz": 1}"#))
            .unwrap();
        assert_eq!(st.effective_state(&store, "limtest"), ModuleState::Error);
        assert!(st
            .effective_limits(&store, "limtest")
            .expect_err("neplatny override")
            .contains("max_itemz"));

        store
            .set_module_limits_override("limtest", Some("{ nie je json"))
            .unwrap();
        assert_eq!(st.effective_state(&store, "limtest"), ModuleState::Error);

        // mimo rozsahu
        store
            .set_module_limits_override("limtest", Some(r#"{"max_items": 999999}"#))
            .unwrap();
        assert_eq!(st.effective_state(&store, "limtest"), ModuleState::Error);
    }

    /// `[modules.helo]` je preklep v **názve** modulu: uzol ho nepoužije a
    /// musí o tom vedieť — inak by operátor veril, že modul vypnul.
    #[test]
    fn f17b_unknown_module_id_in_config_is_reported() {
        let st = limits_state("\nhelo = { enabled = false }\n");
        assert_eq!(st.unknown_ids(), &["helo".to_string()]);
        // a skutočne to neovplyvni existujúci modul
        let store = Store::open_in_memory().unwrap();
        assert_eq!(st.effective_state(&store, "limtest"), ModuleState::Enabled);
    }

    /// Štart uzla: neplatné limity → `state = error` + dôvod v `meta`
    /// (viditeľné v `GET /admin/modules`), **žiadny pád**. Po oprave
    /// konfigurácie ďalší štart chybu vymaže — bez toho by preklep
    /// zablokoval modul navždy.
    #[test]
    fn f17b_start_modules_marks_error_and_recovers_after_fix() {
        let shared: SharedStore = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));

        start_modules(&shared, &limits_state("\nlimtest = { max_itemz = 2 }\n"));
        {
            let s = shared.lock().unwrap_or_else(|p| p.into_inner());
            assert_eq!(
                s.module_state_override("limtest").unwrap().as_deref(),
                Some("error"),
                "modul je v chybe"
            );
            let detail = s.module_error_detail("limtest").unwrap().expect("dovod");
            assert!(detail.contains("max_itemz"), "dovod cita kľúč: {detail}");
        }

        start_modules(&shared, &limits_state("\nlimtest = { max_items = 2 }\n"));
        {
            let s = shared.lock().unwrap_or_else(|p| p.into_inner());
            assert_eq!(
                s.module_state_override("limtest").unwrap(),
                None,
                "po oprave konfiguracie je error preč"
            );
            assert!(s.module_error_detail("limtest").unwrap().is_none());
        }
        let st = limits_state("\nlimtest = { max_items = 2 }\n");
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        assert_eq!(st.effective_state(&s, "limtest"), ModuleState::Enabled);
    }

    /// Admin API odpoveď musí niesť platné limity aj dôvod chyby — inak sa
    /// `state = error` nedá diagnostikovať (operátor vidí len stav).
    #[test]
    fn f17b_effective_limits_are_readable_for_admin_output() {
        let st = limits_state("\nlimtest = { max_items = 7 }\n");
        let store = Store::open_in_memory().unwrap();
        let l = st.effective_limits(&store, "limtest").unwrap();
        let j = json!(l.map());
        assert_eq!(j, json!({"label_max_chars": 8, "max_items": 7}));
        // deterministické poradie kľúčov (BTreeMap) — JSON je porovnateľný
        assert_eq!(j.to_string(), r#"{"label_max_chars":8,"max_items":7}"#);
    }
}
