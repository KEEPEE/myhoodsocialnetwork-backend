//! Šablóny kníh — **seed vyjadrený sledom existujúcich operácií** (F20-T,
//! **WI 277**; doc 1127 §6, riadok F20-T).
//!
//! Karta: kniha typu „Firma“ potrebuje rozumný začiatočný stav — strom
//! kategórií (koreň `Dohadné účty`, deti `DPH základne` a `DPH sadzby`) a
//! predvolený projekt `Firma` (`kind = 'project'`).
//!
//! # Prečo je tento modul čisté dáta a nie write-cesta
//!
//! Seed je **vyjadriteľný existujúcimi operáciami** — `category_create`
//! (WI 56) a `project_create` (WI 265). Práve preto tu nie je žiadna nová
//! operácia, žiadna migrácia, žiadny bump verzií a žiadny priamy `INSERT`:
//!
//! - nová `OP_TYPES` položka (napr. `book_seed`) by bola **druhá write-
//!   cesta k tým istým entitám**. Dva spôsoby zápisu tej istej entity sa raz
//!   rozídu — brána, matica rolí, `expected_version`, koš. Uzol už jeden
//!   taký pár mal (`gate_op` vs. REST, pozri komentár pri `gate_op`) a
//!   zjednotil ho do jedného rozcestníka. Pridať druhú dveru by bol návrat
//!   k tej istej chybe;
//! - priamy zápis do `fin_category` / `fin_project` by bol projekcia, ktorú
//!   **log nespôsoboval** — `rebuild_projection` (D-35) by ju po rebuilde
//!   stratil. Karta to výslovne zakazuje a tento modul to rešpektuje:
//!   **žiadna funkcia tu neotvára SQL spojenie**;
//! - seed ako sled operácií je hneď aj odpoveď pre FE a klienta: rovnaký
//!   zoznam sa replayuje tou istou write-cestou (`parse_op_in` → `gate_op`
//!   → `apply_op`), takže klient, FE aj uzol vidia jedno pravidlo (D-37).
//!
//! # Idempotencia: deterministické id, nikdy meno
//!
//! `fin_category` má `UNIQUE (book_id, category_id)` a `category_create`
//! duplicitné **meno** nikdy neodmietol — kategórie s rovnakým menom v knižnici
//! **sú** a sú legálne (rozhodnutie riaditeľa **#1788**, komentár v
//! `categories::gate` pri `category_update`). `fin_project` má naopak parciálny
//! unikátny index `(book_id, kind, lower(name)) WHERE trashed_on IS NULL`
//! (`projects::MIGRATION_V18`). Karta teda nemôže spoľahnúť idempotenciu na
//! mene — a nesmie to robiť ani pre kategórie, kde by to bolo spätne menivé
//! sprísnenie v zmysle #1788.
//!
//! Jediná korektná cesta je **deterministické id**: rovnaká kniha + rovnaká
//! šablóna = bajtovo identické UUID, a duplicitu zamietne primárny kľúč
//! (`category_exists` / `project_exists`) hlasne, nie tichým spojením mien.
//!
//! # Schéma derivácie id
//!
//! [`derived_id`] je presný precedent `payment_pairing::link_id` (WI 276) a
//! `transfer_link::link_id` (#3243): blake3 nad `\x1f`-spájanými poľami,
//! prvých 16 bajtov digestu, prepis niblov na UUIDv5 (version `5`, variant
//! `10xx`) a `format_uuid` otca. Rozdiel oproti `link_id` je jediný a
//! vysvetliteľný: `link_id` **zoradí** dvojicu `{invoice_id, tx_id}`, lebo
//! jej dve nohy prichádzajú v ľubovoľnom poradí a kanonika musí byť jedna.
//! Trojica `(book_id, template_key, slot)` usporiadaná je z konštrukcie —
//! zoradiť sa nedá nič, a keby sme zoradili, `book_id` by sa mohol dostať
//! na druhé miesto a derivácia by bola iná pre tú istú knihu.
//!
//! `slot` je **stabilné ascii identifikátor položky**, nie meno. Dôvod:
//! meno je display hodnota a raz môže byť lokalizovaná (pozri
//! `template_categories` s tromi jazykmi pri `book_create`); keby id plynulo
//! z mena, preklad by zmenil identity a seed by duplikoval. Slot je teda
//! nemenné meno položky šablóny a `template_key` je v digeste preto, aby
//! dve šablóny nikdy nedali to isté id v tej istej knihe.
//!
//! # Čo karta **tohto** rezu neobsahuje
//!
//! Riadok F20-T spomína aj schvaľovaciu politiku v `fin_setting`
//! (`expense_approval.*`). **Nie je súčasťou tohto rezu** a nie je to zabudnutie:
//! špecifikácia k tomu nedáva čísla. Východiskový počet schvaľovateľov je od
//! WI 402 (rozhodnutie #4775) **1** (`DEFAULT_REQUIRED_APPROVERS` v
//! `expenses.rs`), takže by šablóna zápisom `required_approvers = 2`
//! **zmenila** pravidlo knihy — nie napísala to, čo už platí; no-op voči
//! konštante by bol až zápis jednotky. A `required_over` nemá
//! dokumentovaný prah. Napísať číslo, ktoré nikto neurčil, by bola fabrikácia
//! (a `book_setting_set` z WI 278 ju dovoľuje, teda by prešla ticho). Na karte
//! je k tomu otázka s `default_if_no_answer`, ktorý hovorí to isté — ak
//! odpoveď nepríde, zostáva to takto. Politiku píše používateľ cez
//! `book_setting_set`, nie šablóna.
//!
//! Záväzky, ktoré tento modul stráže:
//! - **žiadna migrácia, žiadny bump:** `FIN_SCHEMA_VERSION`,
//!   `FIN_PROJECTION_VERSION` a dĺžka `OP_TYPES` musia ostať také, aké boli
//!   pred touto kartou (stráž `wi277_ziadna_nova_migracia_a_ziadny_bump` v
//!   `tests/finance_wi277_book_template.rs`);
//! - **aditivita:** `TEMPLATES` (`empty|family|business`) pri `book_create`
//!   sa **nemení** — „Firma“ nie je kľúč šablóny knihy, ale preddefinovaný
//!   sled operácií, ktorý replayuje klient/FE. Pridať štvrtý kľúč do
//!   `TEMPLATES` by zmenilo validáciu existujúcej operácie a seed by viedol
//!   dvoma cestami (implicitne z `book_create` aj explicitne zo sledu);
//! - **poradie:** rodič pred dieťaťom. `category_create` vyžaduje, aby
//!   rodičovská kategória **už existovala** (`category_not_found` inak), a
//!   `path` sa skladá z cesty rodiča (`categories::child_path`) — obrátené
//!   poradie by dalo odmietnutú operáciu, nie tichý omyl;
//! - **`kind` kategórie** je uzavretý výčet `income|expense`
//!   (`categories::kind_of`, hlasný `category_kind`). Neutrálna hodnota v
//!   ňom nie je a nevymyslíme ju tu — strom DPH ide pod `expense`, rovnako
//!   ako `Dane` v existujúcej šablóne `business`. Je to konštanta, nie
//!   roztrúsené slovo, aby sa dal zámer meniť na jednom mieste.

use serde_json::{json, Value};

/// Kľúč šablóny. Je **v digeste id**, preto dve šablóny nemôžu dať to isté
/// id v tej istej knihe. Nie je to kľúč `book_create.data.template` — ten
/// zostáva `empty|family|business` (aditivita, viď hlavička).
pub const TEMPLATE_FIRMA: &str = "firma";

// --- mená seedu (display hodnota; NIE zdroj identity) ---------------------

/// Koreň stromu.
pub const NAME_ROOT: &str = "Dohadné účty";
/// Dieťa koreňa — základne DPH.
pub const NAME_VAT_BASE: &str = "DPH základne";
/// Dieťa koreňa — sadzby DPH.
pub const NAME_VAT_RATES: &str = "DPH sadzby";
/// Predvolený projekt.
pub const NAME_PROJECT: &str = "Firma";

/// Druh kategórií seedu. Uzol pozná len `income|expense`
/// (`categories::kind_of`); neutrálny druh pre daňový strom neexistuje a
/// jeho vymyslenie by bol nový `OP_TYPE`-rozmerný výtvor. Voľba `expense`
/// zodpovedá položke `Dane` v existujúcej šablóne `business`.
pub const CATEGORY_KIND: &str = "expense";

/// Druh predvoleného projektu — `project`, nie `cost_center` (karta:
/// predvolený **projekt**; `projects::req_kind` by inú hodnotu odmietol
/// hlasným `project_kind`).
pub const PROJECT_KIND: &str = "project";

// --- sloty (stabilné ascii identity položiek šablóny) ---------------------

pub const SLOT_CATEGORY_ROOT: &str = "kategorie/dohadne-ucty";
pub const SLOT_CATEGORY_VAT_BASE: &str = "kategorie/dph-zakladne";
pub const SLOT_CATEGORY_VAT_RATES: &str = "kategorie/dph-sadzby";
pub const SLOT_PROJECT: &str = "projekt/firma";

/// Sloty v **poradí, v akom sa aplikujú** (rodič pred dieťaťom). Exponuje
/// ich pre testy a pre kohokoľvek, kto potrebuje id bez skladania operácií.
pub const SLOTS: [&str; 4] = [
    SLOT_CATEGORY_ROOT,
    SLOT_CATEGORY_VAT_BASE,
    SLOT_CATEGORY_VAT_RATES,
    SLOT_PROJECT,
];

/// Deterministické UUID položky šablóny.
///
/// `blake3("{book_id}\x1f{template_key}\x1f{slot}")` → prvých 16 bajtov →
/// nibly UUIDv5 → `format_uuid`. Presne konštrukcia `link_id`
/// (`payment_pairing.rs:342`, `transfer_link.rs:62`); líši sa len tým, že
/// sa tu nič nezoradňuje, lebo trojica má z konštrukcie pevné poradie
/// (dôvod v hlavičke modulu).
///
/// **Totálna funkcia:** žiadna validácia, žiadna chyba. `book_id` strážia
/// inde a na jednom mieste — `parse_op_in` vyžaduje UUID (`fin.op: book_id
/// musi byt UUID (lowercase)`) a brána knihu (`book_not_found`). Duplikovať
/// tu tú istú stráž by bolo druhé pravidlo o tej istej veci (D-37) a
/// vlastný error kód by bol druhá pravda (D-64).
pub fn derived_id(book_id: &str, template_key: &str, slot: &str) -> String {
    let digest = blake3::hash(format!("{book_id}\x1f{template_key}\x1f{slot}").as_bytes());
    let src = digest.as_bytes();
    let mut u = [0u8; 16];
    u.copy_from_slice(&src[..16]);
    u[6] = (u[6] & 0x0f) | 0x50; // version 5 — menovane derivované
    u[8] = (u[8] & 0x3f) | 0x80; // variant 10xx
    super::format_uuid(&u)
}

/// Jeden krok šablóny: meno existujúcej operácie a jej `data` objekt.
///
/// `data` je presne to, čo očakáva `validate_shape` domény — žiadne políčko
/// navyše, lebo `reject_unknown_keys` v `ParseMode::Live` cudzí kľúč odmietne
/// (`unknown_field`). Volajúci si z neho poskladá obálku (`op_id`, `ts`,
/// `by`) a pošle ju bežnou write-cestou; tento modul o obálke nerozhoduje,
/// lebo čas a autor sú **údaje operácie**, nie údaje šablóny (D-35).
#[derive(Clone, Debug)]
pub struct TemplateOp {
    /// Meno operácie — vždy položka skutočného poľa `OP_TYPES`.
    pub op_type: &'static str,
    /// `data` pre `validate_shape` / `gate` / `apply` danej domény.
    pub data: Value,
}

/// Usporiadaný seed šablóny „Firma“ pre knihu `book_id`.
///
/// Poradie je súčasťou kontraktu, nie náhoda zoradenia:
/// 1. koreň `Dohadné účty` (`parent_id: null` — explicitný zámer, nie
///    absencia; D-64 rozlišuje „koreň“ od „klient zabudol“),
/// 2. `DPH základne` pod koreňom,
/// 3. `DPH sadzby` pod koreňom,
/// 4. projekt `Firma`.
///
/// Deti musia ísť **až po** rodičovi: brána `category_create` hľadá
/// rodičovský riadok (`category_not_found`) a `apply` skladá `path` z cesty
/// rodiča. Projekt je nezávislý, ale ide až po strome, aby bol sled
/// „štruktúra, potom projekt“ čitateľný a stabilný aj pre diff.
///
/// Opakovanie tohto sledu nad tou istou knihou **neduplikuje**: id sú
/// deterministické, a druhý priechod odmietne brána menovito
/// (`category_exists`, `project_exists`) — nie tichým spojením podľa mena.
pub fn seed_ops(book_id: &str) -> Vec<TemplateOp> {
    let root_id = derived_id(book_id, TEMPLATE_FIRMA, SLOT_CATEGORY_ROOT);
    vec![
        TemplateOp {
            op_type: "category_create",
            data: json!({
                "category_id": root_id,
                "name": NAME_ROOT,
                "kind": CATEGORY_KIND,
                "parent_id": Value::Null,
            }),
        },
        TemplateOp {
            op_type: "category_create",
            data: json!({
                "category_id": derived_id(book_id, TEMPLATE_FIRMA, SLOT_CATEGORY_VAT_BASE),
                "name": NAME_VAT_BASE,
                "kind": CATEGORY_KIND,
                "parent_id": root_id,
            }),
        },
        TemplateOp {
            op_type: "category_create",
            data: json!({
                "category_id": derived_id(book_id, TEMPLATE_FIRMA, SLOT_CATEGORY_VAT_RATES),
                "name": NAME_VAT_RATES,
                "kind": CATEGORY_KIND,
                "parent_id": root_id,
            }),
        },
        TemplateOp {
            op_type: "project_create",
            data: json!({
                "project_id": derived_id(book_id, TEMPLATE_FIRMA, SLOT_PROJECT),
                "kind": PROJECT_KIND,
                "name": NAME_PROJECT,
                "note": "",
            }),
        },
    ]
}

/// Id kategórií seedu v poradí aplikovania (koreň, dieťa, dieťa).
pub fn category_ids(book_id: &str) -> [String; 3] {
    [
        derived_id(book_id, TEMPLATE_FIRMA, SLOT_CATEGORY_ROOT),
        derived_id(book_id, TEMPLATE_FIRMA, SLOT_CATEGORY_VAT_BASE),
        derived_id(book_id, TEMPLATE_FIRMA, SLOT_CATEGORY_VAT_RATES),
    ]
}

/// Id predvoleného projektu.
pub fn project_id(book_id: &str) -> String {
    derived_id(book_id, TEMPLATE_FIRMA, SLOT_PROJECT)
}

// --- unit tests (čisté funkcie, bez DB) -----------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// Determinizmus: dve volania nad tou istou knihou dajú tie isté id.
    #[test]
    fn derivacia_dava_rovnake_id() {
        let a = derived_id("11111111-2222-3333-4444-555555555555", TEMPLATE_FIRMA, SLOT_PROJECT);
        let b = derived_id("11111111-2222-3333-4444-555555555555", TEMPLATE_FIRMA, SLOT_PROJECT);
        assert_eq!(a, b);
    }

    /// Oddeľovač `\x1f` nie je náhodný: bez neho by `(book, "a", "bc")` a
    /// `(book, "ab", "c")` dali ten istý digest.
    #[test]
    fn slot_a_kluc_sa_nemzu_splynut() {
        let x = derived_id("b", "firma", "kategorie/x");
        let y = derived_id("b", "firma", "kategorie/y");
        assert_ne!(x, y);
        let z = derived_id("b", "firma-x", "kategorie/x");
        assert_ne!(x, z);
    }

    /// Tvar je UUIDv5: verzia 5, variant `10xx`, lowercase.
    #[test]
    fn id_sedi_tvare_uuidv5() {
        let id = derived_id("b", TEMPLATE_FIRMA, SLOT_CATEGORY_ROOT);
        assert_eq!(id.len(), 36, "UUID má 36 znakov: {id}");
        assert_eq!(&id[14..15], "5", "nibble verzie je 5: {id}");
        let variant = &id[19..20];
        assert!(
            matches!(variant, "8" | "9" | "a" | "b"),
            "nibble variantu je 10xx: {id}"
        );
        assert_eq!(id, id.to_lowercase(), "id je lowercase");
    }

    /// Rodič pred dieťaťom a dieťa ukazuje na id rodiča, nie na jeho meno.
    #[test]
    fn rodic_pred_dietaom() {
        let ops = seed_ops("11111111-2222-3333-4444-555555555555");
        assert_eq!(ops.len(), 4);
        let root = ops[0].data["category_id"].as_str().expect("id koreňa");
        for child in &ops[1..3] {
            assert_eq!(child.data["parent_id"].as_str(), Some(root));
        }
        assert!(ops[0].data["parent_id"].is_null());
    }
}
