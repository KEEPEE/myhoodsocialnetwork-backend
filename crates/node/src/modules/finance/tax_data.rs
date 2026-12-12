//! **WI 372 (časť a):** daňové údaje strán — IČO, DIČ, IČ DPH, IBAN.
//!
//! Karta ich chce na **troch** miestach a D-37 zakazuje, aby ich niekde
//! strážilo iné pravidlo:
//!
//! 1. **protistrana** (`fin_payee.ico|dic|ic_dph|iban`) — zapisuje
//!    `payee_create`/`payee_update` (`payees.rs`),
//! 2. **vlastné údaje knihy** (`fin_setting`, kľúče `book.*`) — zapisuje
//!    `book_setting_set` (`book_setting.rs`), bez migrácie,
//! 3. **snímka oboch strán na vystavenej faktúre** (`fin_invoice`,
//!    `invoices.rs::apply_create`) — hodnoty sa iba **kopírujú**, žiadna
//!    nová validácia tu nevzniká; zdroj už bol overený pri zápise.
//!
//! Pravidlo teda vlastní **tento** modul, lebo len on ho vie vysvetliť
//! (D-37: pravidlo patrí doméne, ktorá ho vysvetľuje — nie volajúcemu).
//! `payees`, `book_setting` aj `invoices` sem siahnu; nikde inde sa tvar
//! IČO/IBAN nerozhoduje.
//!
//! ## Tvary, ktoré sme merali, nevymysleli mlčky
//!
//! - **IČO:** presne 8 ASCII číslic — znenie rozhodnutia riaditeľa (#5771).
//!   Pravidlo „prvá číslica nesmie byť 0“ sme **nedávali**: rozhodnutie ho
//!   neobsahuje a zaviesť ho nad rámec karty by bola druhá pravda.
//! - **DIČ:** 8 až 10 alfanumerických ASCII znakov, bez medzier. **Tvar sme
//!   navrhli sami** — v kóde neexistoval žiadny precedens (na `cc66854` nie
//!   je jediná validácia DIČ) a karta ho nediktuje. Odôvodnenie: slovenské
//!   DIČ je 8 znakov (firemné 8 číslic, forma `1Z123456` pre SZČO), české
//!   8–10; rozsah teda pokrýva domáce aj susedné formáty bez online
//!   overovania, ktoré karta vylučuje.
//! - **IČ DPH:** `SK` + presne 10 číslic, iný EÚ tvar = dve veľké ASCII
//!   písmená + 2..12 alfanumerických znakov (celkom 4..14). Len tvar,
//!   **žiadne online overenie** (#5771).
//! - **IBAN:** štruktúra ISO 13616 (2 veľké písmená, 2 číslice kontroly,
//!   4..30 alfanumerických BBAN, dokopy 6..34, **bez medzier**) a
//!   **checksum mod 97 == 1**: štyri vedúce znaky sa presunú na koniec,
//!   každé písmeno sa rozloží na dve číslice (A=10 … Z=35) a sčítanie
//!   prebieha po desatinných čísliciach modulo 97.
//!
//! Veľké písmená a absencia medzier nie sú ozdobné: `ic_dph` a `iban` idú
//! na vystavený doklad ako **snímka** a doklad sa tlačí presne tak, ako bol
//! uložený. Normalizovať na drôte by znamenalo, že uložená hodnota nie je
//! tá, čo klient poslal (D-64). Kto pošle `sk43…` s malými písmenami alebo
//! IBAN s medzerami, dostane menovitý kód a môže si to opraviť v formáry.
//!
//! ## Kódy
//!
//! Kód menuje **pole**, nie prepravcu: tá istá neplatná hodnota je odmietnutá
//! rovnakým menom pri príjemcovi aj pri nastavení knihy, lebo ju posudzuje
//! tá istá funkcia. Hlavičky idú na koniec `REJECT_CODES`
//! (`rest_accounts.rs`, D-126) a doména je daňová, nie cudzia (D-127).

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

use super::{ModuleOpError, StoreError};

/// Pole, ktoré tento modul validuje. Poradie je pevne dané — používa sa aj
/// pri čítaní snímky, kde poradie stĺpcov nesmie raz odísť od poradia
/// kľúčov.
pub const TAX_FIELDS: [&str; 4] = ["ico", "dic", "ic_dph", "iban"];

/// Kľúče vlastných daňových údajov knihy v `fin_setting`. Predpona `book.`
/// je tá istá konvencia ako `expense_approval.*`, `reminder.*`, `backup.*`:
/// kľúč menuje doménu, ktorá ho číta.
pub const KEY_BOOK_ICO: &str = "book.ico";
pub const KEY_BOOK_DIC: &str = "book.dic";
pub const KEY_BOOK_IC_DPH: &str = "book.ic_dph";
pub const KEY_BOOK_IBAN: &str = "book.iban";

/// Uzávierka: kľúč `fin_setting` → pole tohto modulu. **Poradie musí sedieť
/// s `TAX_FIELDS`** — čítanie snímky vracia hodnoty v tomto poradí a
/// ukladá ich do stĺpcov `book_ico … book_iban` v tom istom poradí.
pub const BOOK_TAX_KEYS: [(&str, &str); 4] = [
    (KEY_BOOK_ICO, "ico"),
    (KEY_BOOK_DIC, "dic"),
    (KEY_BOOK_IC_DPH, "ic_dph"),
    (KEY_BOOK_IBAN, "iban"),
];

/// Návrat kľúča k poľu (a naopak) — jediný zdroj, žiadna `match` kópia.
pub fn tax_field_for_key(key: &str) -> Option<&'static str> {
    BOOK_TAX_KEYS.iter().find(|(k, _)| *k == key).map(|(_, f)| *f)
}

// --- menovité kódy --------------------------------------------------------

pub const CODE_TAX_ICO_INVALID: &str = "tax_ico_invalid";
pub const CODE_TAX_DIC_INVALID: &str = "tax_dic_invalid";
pub const CODE_TAX_IC_DPH_INVALID: &str = "tax_ic_dph_invalid";
pub const CODE_TAX_IBAN_INVALID: &str = "tax_iban_invalid";

/// Kód príslušný poľu. `REJECT_CODES` mapuje podľa **hlavičky správy**,
/// preto každá správa v tomto module začína týmto kódom a dvoje menovanie
/// (správa tu, kód inde) hrozí presne raz.
pub fn code_for_field(field: &str) -> Option<&'static str> {
    match field {
        "ico" => Some(CODE_TAX_ICO_INVALID),
        "dic" => Some(CODE_TAX_DIC_INVALID),
        "ic_dph" => Some(CODE_TAX_IC_DPH_INVALID),
        "iban" => Some(CODE_TAX_IBAN_INVALID),
        // Volajúci smie poslať len pole z `TAX_FIELDS`. `None` je hlasná
        // poistka, nie tichý default: `opt_tax_of` z neho postaví správu o
        // neznamom poli a `REJECT_CODES` mapuje na generické `rejected`.
        // (Panika by v ceste, ktorú spúšťa dopyt, bola horší trest než
        // 422 — preto sa vráti `None`, nie `panic!`.)
        _ => None,
    }
}

// --- migrácia V26 ---------------------------------------------------------

/// **Migrácia V26 (WI 372, časť a).** Slot 25 držal WI 351 a je v `main`
/// skôr; V26 sme pred registráciou overili na všetkých `refs/remotes/origin`
/// (`git grep -l MIGRATION_V26 <refs>` → 0 zásahov). D-62: číslo viaže
/// **poradie merge**, nie poradie karty.
///
/// Dve tabule, jedna migrácia — karta je jeden rez a rebrík musí zostať
/// súvislý `1..=FIN_SCHEMA_VERSION` (stráž
/// `d62_finance_ladder_matches_schema_version`):
///
/// 1. `fin_payee`: `ico`, `dic`, `ic_dph`, `iban` — **údaje protistrany**
///    (#5771: protistrana má stĺpce, vlastné údaje idú do `fin_setting`).
/// 2. `fin_invoice`: `delivery_date` + **snímka daňových údajov oboch strán
///    v čase vystavenia** (#5772 bod 1). Snímka je **osem typovaných
///    stĺpcov**, nie JSON blob: rozhodnutie hovorí „stĺpce“ a feed súčtu
///    číta stĺpce. Mená `book_*` (strana knihy) a `counterparty_*` (strana
///    protistrany) sú čitateľné bez komentára a `counterparty_` viaže na
///    existujúci stĺpec `counterparty_id` (V17) — tá istá abeceda, nie
///    druhé meno pre tú istú stranu.
///
/// **STRICT tabule:** `ADD COLUMN` s voliteľným `TEXT`, bez `DEFAULT` a bez
/// `REFERENCES`, STRICT neprekvapí — merané priamo na `sqlite3` predpisom
/// `CREATE TABLE t(a TEXT NOT NULL) STRICT; ALTER TABLE t ADD COLUMN ico TEXT`
/// (prešlo) a po registrácii to drží každá binárka, ktorá migráciu aplikuje
/// na čerstvej knihe. Existujúce riadky dostanú `NULL` — presne „prázdny
/// údaj sa netlačí“ (#5771).
///
/// **Aditívne:** existujúce stĺpce, putovanie dát ani publikovaný formát sa
/// nemenia. `fin_payee` aj `fin_invoice` sú vo feede súčtu, takže nové
/// stĺpce menia definíciu súčtu → bump `FIN_PROJECTION_VERSION` 18 → 19
/// (D-35/D-59; odôvodnenie pri konštante). **Prísna lane (migrácia): merge
/// až po OK druhého manažéra** (D-100 / D-120 / D-147).
pub const MIGRATION_V26: &str = "
ALTER TABLE fin_payee ADD COLUMN ico TEXT;
ALTER TABLE fin_payee ADD COLUMN dic TEXT;
ALTER TABLE fin_payee ADD COLUMN ic_dph TEXT;
ALTER TABLE fin_payee ADD COLUMN iban TEXT;
ALTER TABLE fin_invoice ADD COLUMN delivery_date TEXT;
ALTER TABLE fin_invoice ADD COLUMN book_ico TEXT;
ALTER TABLE fin_invoice ADD COLUMN book_dic TEXT;
ALTER TABLE fin_invoice ADD COLUMN book_ic_dph TEXT;
ALTER TABLE fin_invoice ADD COLUMN book_iban TEXT;
ALTER TABLE fin_invoice ADD COLUMN counterparty_ico TEXT;
ALTER TABLE fin_invoice ADD COLUMN counterparty_dic TEXT;
ALTER TABLE fin_invoice ADD COLUMN counterparty_ic_dph TEXT;
ALTER TABLE fin_invoice ADD COLUMN counterparty_iban TEXT;
";

// --- validátory tvaru -----------------------------------------------------

/// IČO: presne 8 ASCII číslic (#5771).
pub fn validate_ico(value: &str) -> Result<(), String> {
    if value.len() == 8 && value.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(());
    }
    Err(format!(
        "{CODE_TAX_ICO_INVALID}: ico musi mat prave 8 cislic (dostali sme '{value}')"
    ))
}

/// DIČ: 8..10 alfanumerických ASCII znakov. **Tvar navrhol tento modul**
/// (dôvod v hlavičke) — nie je to prevzaté pravidlo.
pub fn validate_dic(value: &str) -> Result<(), String> {
    let len = value.chars().count();
    if (8..=10).contains(&len) && value.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Ok(());
    }
    Err(format!(
        "{CODE_TAX_DIC_INVALID}: dic musi mat 8 az 10 alfanumerickych znakov bez medzier (dostali sme '{value}')"
    ))
}

/// IČ DPH: `SK` + 10 číslic, iný EÚ tvar dve veľké písmená + 2..12
/// alfanumerických. Len tvar — online overovanie VIES karta nechce.
pub fn validate_ic_dph(value: &str) -> Result<(), String> {
    let err = || {
        Err(format!(
            "{CODE_TAX_IC_DPH_INVALID}: ic_dph musi byt 'SK' a 10 cislic, alebo dve velke pismena a 2 az 12 alfanumerickych znakov (dostali sme '{value}')"
        ))
    };
    if value.is_empty() || !value.is_ascii() {
        return err();
    }
    let b = value.as_bytes();
    if !b[0].is_ascii_uppercase() || !b[1].is_ascii_uppercase() {
        return err();
    }
    let rest = &b[2..];
    if b[0] == b'S' && b[1] == b'K' {
        if rest.len() == 10 && rest.iter().all(|c| c.is_ascii_digit()) {
            return Ok(());
        }
        return err();
    }
    if (2..=12).contains(&rest.len()) && rest.iter().all(|c| c.is_ascii_alphanumeric()) {
        return Ok(());
    }
    err()
}

/// IBAN: štruktúra + checksum mod 97 (ISO 13616). Kontrolné číslice sa
/// **nepočítajú ako číslo** — reťazec sa prechádza po desatinných čísliciach
/// a sčítava modulo 97, inak by 34-znakový IBAN prerušul i64.
pub fn validate_iban(value: &str) -> Result<(), String> {
    let err = || {
        Err(format!(
            "{CODE_TAX_IBAN_INVALID}: iban musi mat tvar ISO 13616 (2 velke pismena, 2 cislice, 4 az 30 alfanumerickych znakov, bez medzier) a sediaci checksum mod 97 (dostali sme '{value}')"
        ))
    };
    let b = value.as_bytes();
    if b.len() < 6 || b.len() > 34 {
        return err();
    }
    if !b[0].is_ascii_uppercase() || !b[1].is_ascii_uppercase() {
        return err();
    }
    if !b[2].is_ascii_digit() || !b[3].is_ascii_digit() {
        return err();
    }
    if !b[4..].iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()) {
        return err();
    }
    // mod 97: presuň 4 vedúce znaky na koniec, A=10 … Z=35, po čísliciach.
    let mut rem: u32 = 0;
    let feed = |rem: &mut u32, digit: u32| *rem = (*rem * 10 + digit) % 97;
    for c in b[4..].iter().chain(b[..4].iter()) {
        if c.is_ascii_digit() {
            feed(&mut rem, u32::from(c - b'0'));
        } else {
            let pair = u32::from(*c - b'A') + 10;
            feed(&mut rem, pair / 10);
            feed(&mut rem, pair % 10);
        }
    }
    if rem == 1 {
        Ok(())
    } else {
        err()
    }
}

/// Jediné dispatchovacie miesto: pole → validátor. Volá to `payees`,
/// `book_setting` aj testy; nikde inde sa pole nerozlišuje.
pub fn validate_tax_field(field: &str, value: &str) -> Result<(), String> {
    match field {
        "ico" => validate_ico(value),
        "dic" => validate_dic(value),
        "ic_dph" => validate_ic_dph(value),
        "iban" => validate_iban(value),
        other => Err(format!(
            "fin.op: neznamy danyovy udaj '{other}' — platne su {}",
            TAX_FIELDS.join(", ")
        )),
    }
}

// --- tvar operácie --------------------------------------------------------

/// Voliteľný daňový údaj v `data` operácie. **Absencia** kľúča aj `null`
/// znamenajú „nemám / vymaž“ (stĺpce aj kľúče sú voliteľné — #5771:
/// „prázdny údaj sa netlačí“); retazec sa **oreže** a overí tým istým
/// validátorom ako čítanie. Prázdny retazec nie je žiadosť o vymazanie —
/// vymazanie je `null` (D-64: absencia nie je vymazanie a nefalšujeme
/// hodnotu, ktorú klient neposlal).
pub fn opt_tax_of(data: &Value, field: &str) -> Result<Option<String>, ModuleOpError> {
    match data.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            validate_tax_field(field, trimmed).map_err(ModuleOpError::new)?;
            Ok(Some(trimmed.to_string()))
        }
        Some(_) => Err(ModuleOpError::new(match code_for_field(field) {
            Some(code) => format!("{code}: {field} musi byt retazec alebo null"),
            None => format!("fin.op: neznamy danyovy udaj '{field}'"),
        })),
    }
}

/// Overenie bez vrátenia hodnoty — volá `gate`, ktoré **neverí**, že
/// `validate_shape` prebehlo (rovnaká doktrína ako `payees::gate`).
pub fn check_tax_fields(data: &Value) -> Result<(), ModuleOpError> {
    for field in TAX_FIELDS {
        opt_tax_of(data, field)?;
    }
    Ok(())
}

// --- čítanie pre snímku ---------------------------------------------------

/// Daňové údaje **knihy** z `fin_setting`, v poradí `BOOK_TAX_KEYS`.
/// `None` = kľúč nie je nastavený — prázdny údaj sa netlačí a nevymýšľa.
///
/// Číta surovú uloženú hodnotu: platnosť rozhodol **parser pri zápise**
/// (`book_setting::parse_text_value` → sem), čítanie ju mení. To je tá
/// istá doktrína ako `expenses::policy_raw` — jeden parser, nie druhý.
pub fn book_tax_snapshot(
    conn: &Connection,
    book_id: &str,
) -> Result<Vec<Option<String>>, StoreError> {
    let mut out = Vec::with_capacity(BOOK_TAX_KEYS.len());
    for (key, _field) in BOOK_TAX_KEYS {
        let v: Option<String> = conn
            .query_row(
                "SELECT value FROM fin_setting WHERE book_id = ?1 AND key = ?2",
                params![book_id, key],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(|e| super::sql_err(e.to_string()))?;
        out.push(v);
    }
    Ok(out)
}

/// Daňové údaje **protistrany** z `fin_payee`, v poradí `TAX_FIELDS`.
/// Riadok musí existovať — brána (`invoices::check_counterparty`) to istí
/// pred appendom; keby predsa chýbal, vrátime samé `None` a **nezlyháme**,
/// lebo snímka nesmie zničiť operáciu, ktorú brána už schválila.
pub fn counterparty_tax_snapshot(
    conn: &Connection,
    book_id: &str,
    payee_id: &str,
) -> Result<Vec<Option<String>>, StoreError> {
    let row = conn
        .query_row(
            "SELECT ico, dic, ic_dph, iban FROM fin_payee WHERE book_id = ?1 AND payee_id = ?2",
            params![book_id, payee_id],
            |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                ))
            },
        )
        .optional()
        .map_err(|e| super::sql_err(e.to_string()))?;
    Ok(match row {
        Some((ico, dic, ic_dph, iban)) => vec![ico, dic, ic_dph, iban],
        None => vec![None, None, None, None],
    })
}

// --- testy modulu ---------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ico_prave_8_cislic() {
        assert!(validate_ico("44047771").is_ok());
        assert!(validate_ico("4404777").is_err());
        assert!(validate_ico("440477711").is_err());
        assert!(validate_ico("4404777A").is_err());
        assert!(validate_ico("").is_err());
        let e = validate_ico("12").unwrap_err();
        assert!(e.starts_with(CODE_TAX_ICO_INVALID), "{e}");
    }

    #[test]
    fn dic_8_az_10_alfanum() {
        assert!(validate_dic("22205147").is_ok());
        assert!(validate_dic("1Z123456").is_ok());
        assert!(validate_dic("1234567890").is_ok());
        assert!(validate_dic("1234567").is_err());
        assert!(validate_dic("12345678901").is_err());
        assert!(validate_dic("1234 5678").is_err());
        let e = validate_dic("x").unwrap_err();
        assert!(e.starts_with(CODE_TAX_DIC_INVALID), "{e}");
    }

    #[test]
    fn ic_dph_sk_10_cislic_nebo_eu_tvar() {
        assert!(validate_ic_dph("SK2220514799").is_ok());
        assert!(validate_ic_dph("SK222051479").is_err());
        assert!(validate_ic_dph("sk2220514799").is_err());
        assert!(validate_ic_dph("DE136695976").is_ok());
        assert!(validate_ic_dph("CZ25123456").is_ok());
        assert!(validate_ic_dph("SK12345678901").is_err());
        assert!(validate_ic_dph("A12345").is_err());
        let e = validate_ic_dph("SK1").unwrap_err();
        assert!(e.starts_with(CODE_TAX_IC_DPH_INVALID), "{e}");
    }

    #[test]
    fn iban_mod97_a_struktura() {
        // platné (SK + CZ + GB)
        assert!(validate_iban("SK8411000000099700000006").is_ok());
        assert!(validate_iban("GB82WEST12345698765432").is_ok());
        // kontrolná číslica nesedí
        assert!(validate_iban("SK8511000000099700000006").is_err());
        // medzery, malé písmená, krátky
        assert!(validate_iban("SK43 1100 0000 0997 0000 0006").is_err());
        assert!(validate_iban("sk4311000000099700000006").is_err());
        assert!(validate_iban("SK4311").is_err());
        let e = validate_iban("SK0000000000000000000000").unwrap_err();
        assert!(e.starts_with(CODE_TAX_IBAN_INVALID), "{e}");
    }

    #[test]
    fn opt_tax_of_null_absencia_a_trim() {
        let d = json!({"iban": " SK8411000000099700000006 "});
        assert_eq!(
            opt_tax_of(&d, "iban").unwrap().as_deref(),
            Some("SK8411000000099700000006")
        );
        assert!(opt_tax_of(&json!({}), "iban").unwrap().is_none());
        assert!(opt_tax_of(&json!({"iban": null}), "iban").unwrap().is_none());
        let e = opt_tax_of(&json!({"iban": 5}), "iban").unwrap_err();
        assert!(e.reason.starts_with(CODE_TAX_IBAN_INVALID), "{}", e.reason);
        let e = opt_tax_of(&json!({"ico": ""}), "ico").unwrap_err();
        assert!(e.reason.starts_with(CODE_TAX_ICO_INVALID), "{}", e.reason);
    }

    #[test]
    fn dispatch_pole_kod_sedi_s_tax_fields() {
        for f in TAX_FIELDS {
            assert!(code_for_field(f).is_some(), "pole {f} nema kod");
            assert!(validate_tax_field(f, "").is_err());
        }
        assert!(code_for_field("nic").is_none());
        assert!(validate_tax_field("nic", "x").is_err());
    }
}
