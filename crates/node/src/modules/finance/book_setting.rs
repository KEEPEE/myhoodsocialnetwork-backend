//! **WI 278 (F20.2/F20.6):** write-cesta nastavenia knihy do `fin_setting`.
//!
//! Tabuľku vytvorila migrácia V19 (slot 19, D-153) a až do tejto karty do nej
//! **nikto nepísal**: jediné produkčné vyjadrenie k nej bol `DELETE FROM
//! fin_setting` v `PURGE_SQL` a nést ju cez rebuild bez zápisu. Nástroje
//! (dashboard, FE nastavenia) si hodnoty museli posúvať v kóde — `expenses.rs`
//! a `finance.rs` si to samy odkladali („write-cesta nastavenia je samostatná
//! karta“). Táto karta ju otvára: operácia `book_setting_set` píše jeden kľúč
//! jednej knihy a **tá istá validácia** platí pre WS aj REST (D-37).
//!
//! ## Dve invarianty, ktoré karta nedovolí narušiť
//!
//! 1. **`fin_setting` nie je v feede súčtu** (`compute_book_checksum`):
//!    súčet knihy je definícia obsahu, nie konfigurácie. Zmena nastavenia
//!    preto **nesmie meniť súčet** — keby menila, každé prepnutie prahu by
//!    zneplatnilo cache všetkých súčtov a vyžadovalo bump
//!    `FIN_PROJECTION_VERSION`. Test
//!    `wi278_zmena_nastavenia_nemení_checksum_súčtu` to pinuje.
//! 2. **Rebuild `fin_setting` mažie a stavia ju z logu** (`rebuild_projection`,
//!    **WI 372 / rozhodnutie #5799**): nastavenie je konfigurácia, nie obsah,
//!    ale od tejto karty je každá jej produkčná hodnota výsledkom operácie
//!    `book_setting_set` — cenzus: jediný produkčný `INSERT INTO fin_setting`
//!    je `apply` tejto operácie, migrácia V19 tabuľku len vytvára a žiadny
//!    seed ani default sa do nej nepíše. Wipe ju preto vymaže per kniha a
//!    replay ju postaví znova v poradí logu; výsledok je ten istý, lebo
//!    `apply` je deterministický (žiadne `now()`, D-35) a `fin_applied_op`
//!    drží idempotenciu. Test `wi278_nastavenie_prezí_rebuild` meria, že
//!    hodnoty prežili. **Žiaduci dôsledok, ktorý tým padá do tvrdých dát:**
//!    replay hodnotí každú operáciu proti hodnote, ktorá platila **v jej
//!    čase**, nie proti konečnej — meria
//!    `wi372_snimka_bez_nastavenia_ostane_prazdna_po_rebuilde` (kľúč
//!    nenastavený v čase vystavenia faktúry sa do jej snímky po rebuilde
//!    nedoplní).
//!
//! ## Uzavretá slovná zásoba — nést ju dvakrát je zakázané
//!
//! Nastaviteľné kľúče sú **práve šesť**: štyri, ktoré už modul čítal
//! (`expense_approval.required_over`, `expense_approval.required_approvers`
//! ([`super::expenses`]) a `reminder.overdue_days`, `reminder.repeat_days`
//! ([`super::reminders`])) plus dva retenčné kľúče **WI 353**
//! (`backup.keep_daily`, `backup.keep_weekly`), ktoré číta modul
//! [`crate::modules::finance_backup`]). Validácia **neprepisuje ich rozsah** —
//! volá [`super::expenses::parse_policy_value`],
//! [`super::reminders::parse_days_value`] a
//! [`crate::modules::finance_backup::parse_retention_value`], teda tie isté
//! parsery, ktorými sa hodnoty čítajú. Druhý rozsah by bol druhá pravda:
//! zápis by prijal číslo, ktoré čítanie odmietne, a kniha by mala
//! nastavenie, ktoré sama nevie prečítať. Neznámy kľúč je hlasný
//! `setting_key_unknown` (nový kód, nikto ho nezamieňa s `unknown_field` —
//! ten rieši *pole* dopytu, tento *kľúč* nastavenia); neplatná hodnota dostane
//! kód, ktorý pre ten kľúč platí už dnes (`expense_policy_invalid`,
//! `reminder_days_invalid`, `backup_retention_invalid`).
//!
//! ## Právo: existujúce, nie druhé
//!
//! Brána pýta `settings_update` — ten istý riadok matice rolí, ktorý pýta
//! `book_settings_update` (Vlastník/Správca). Pridať druhý riadok pre
//! nastavenie v `fin_setting` by znamenalo dve pravdy o tom, kto smie písať
//! nastavenie knihy, a dve miesta, kde sa raz rozídu. Fail-closed pre
//! nečlena je 404 `book_not_found` pre čítanie aj zápis; 403 `not_manager`
//! patrí **členovi** bez manažérskej role (D-64: členstvo sa nikdy
//! neodmieta 422/≥400 tvarovou chybou).

use super::accounts::reject_unknown_keys;
use super::tax_data;
use super::{expenses, reminders, role_allows, sql_err, FinOp, ModuleOpError, ParseMode, StoreError};
use crate::modules::finance_backup;
use rusqlite::{params, Connection};
use serde_json::Value;

// --- typy operácií ---------------------------------------------------------

/// Operácie tohto rezu. **Aditívne** — existujúce typy sa nepremenovali.
///
/// Prečo len **jedna** operácia, nie `book_setting_set` + `book_setting_unset`
/// (karta pripúšťa obe): štyri kľúče majú documented default, a ten je
/// dosiahnuteľný **absenciou** riadka. `unset` by bol druhá cesta k tej istej
/// hodnote — a druhá cesta znamená druhý pár pravidiel (čo keď kľúč nie je
/// nastavený?, čo keď wipe riadok vymaže a replay ho nedostaví — WI 372
/// presne toto pripúšťa, lebo hodnotu vracia len operácia v logu?),
/// ktoré sa raz rozídu s tou
/// prvou. Kto chce default, napíše jeho hodnotu; kto chce absenciu, ten ju
/// nikdy nevytvoril, lebo ju log nevie vymazať bez porušenia D-09. Počet
/// `OP_TYPES` preto rastie o **jednu**: 46 → **47**.
pub const BOOK_SETTING_OP_TYPES: [&str; 1] = ["book_setting_set"];

/// True pre typ tohto rezu (dispatch v `parse_op_in` / `gate_op` / `apply_op`).
pub fn is_book_setting_op(op_type: &str) -> bool {
    BOOK_SETTING_OP_TYPES.contains(&op_type)
}

/// True pre typ, ktorý vyžaduje manažérske právo. REST brána (`require_action`)
/// a WS brána (`gate`) z neho čítajú **tú istú** odpoveď (D-37) — preto je
/// samostatné meno, nie kópia podmienky.
pub fn is_manage_book_setting_op(op_type: &str) -> bool {
    is_book_setting_op(op_type)
}

// --- uzavretá slovná zásoba ------------------------------------------------

/// Kľúč mimo tejto zásoby je odmietnutý menom. Zoznam nie je dekorácia:
/// `validate_shape` z neho skladá aj správu, ktorá klientovi povie, čo
/// existuje — tajiť zásobu by znamenalo hádanie na strane klienta.
/// **WI 353** pridáva dva retenčné kľúče; ich parser nevlastní tento modul,
/// ale modul, ktorý retenciu číta (`finance_backup::parse_retention_value`)
/// — D-37: jeden parser, nie kópia rozsahu.
///
/// **WI 372 (časť a):** štyri daňové kľúče knihy (`book.ico`, `book.dic`,
/// `book.ic_dph`, `book.iban`) — #5771: vlastné daňové údaje idú sem,
/// **bez migrácie** (`fin_setting` existuje od V19 a `value` je `TEXT`,
/// takže textová hodnota nepotrebuje schému). Zásoba rastie 6 → **10**.
/// Mená kľúčov držia predponu domény (`book.`) ako `expense_approval.*`,
/// `reminder.*`, `backup.*`. Parser ich nevlastní tento modul ani tu:
/// vlastní ho [`super::tax_data`] (D-37 — ten istý validátor platí pre
/// príjemcu aj pre knihu).
pub const SETTING_KEYS: [&str; 10] = [
    expenses::KEY_REQUIRED_OVER,
    expenses::KEY_REQUIRED_APPROVERS,
    reminders::KEY_REMINDER_OVERDUE_DAYS,
    reminders::KEY_REMINDER_REPEAT_DAYS,
    finance_backup::KEY_BACKUP_KEEP_DAILY,
    finance_backup::KEY_BACKUP_KEEP_WEEKLY,
    tax_data::KEY_BOOK_ICO,
    tax_data::KEY_BOOK_DIC,
    tax_data::KEY_BOOK_IC_DPH,
    tax_data::KEY_BOOK_IBAN,
];

/// Kľúč je v zásobe.
pub fn is_setting_key(key: &str) -> bool {
    SETTING_KEYS.contains(&key)
}

/// Nový kód karty. `pub` a menom, aby ho test aj REST mapa čítali ako
/// konštantu, nie ako reťazec na dvoch miestach.
pub const CODE_SETTING_KEY_UNKNOWN: &str = "setting_key_unknown";

/// Odmietne kľúč mimo zásoby — hlasne a s celou zásobou v správe.
fn check_key(key: &str) -> Result<(), ModuleOpError> {
    if is_setting_key(key) {
        return Ok(());
    }
    Err(ModuleOpError::new(format!(
        "{CODE_SETTING_KEY_UNKNOWN}: kľúč '{key}' nie je nastaviteľný — \
         slovná zásoba je uzavretá: {}",
        SETTING_KEYS.join(", ")
    )))
}

/// **Jediný parser hodnôt:** dispatchuje na parser toho ktorého kľúča a
/// vracia hodnotu, ktorú by rovnaký kľúč vrátil pri čítaní.
///
/// Volá [`super::expenses::parse_policy_value`] a
/// [`super::reminders::parse_days_value`] — nie ich prepis. Kód chyby je
/// kód, ktorý pre daný kľúč platí už dnes, takže tá istá hodnota je
/// odmietnutá rovnakým menom pri zápise aj pri čítaní (D-37).
pub fn parse_value(key: &str, value: &str) -> Result<i64, String> {
    if key == expenses::KEY_REQUIRED_OVER || key == expenses::KEY_REQUIRED_APPROVERS {
        return expenses::parse_policy_value(key, value);
    }
    if key == reminders::KEY_REMINDER_OVERDUE_DAYS || key == reminders::KEY_REMINDER_REPEAT_DAYS {
        return reminders::parse_days_value(key, value);
    }
    // **WI 353:** retencia záloh — dispatch na parser modulu, ktorý retenciu
    // číta (D-37), nie kópia rozsahu tu.
    if key == finance_backup::KEY_BACKUP_KEEP_DAILY || key == finance_backup::KEY_BACKUP_KEEP_WEEKLY
    {
        return finance_backup::parse_retention_value(key, value);
    }
    // **WI 372 (časť a):** daňové kľúče sú v zásobe, ale ich hodnota je
    // **text** — numerický parser k nim nesmie hovoriť „kľúč nie je
    // nastaviteľný“, to by bola druhá pravda. Na ne je
    // [`parse_text_value`]; volajúci, ktorého nezaujíma typ, volá
    // [`validate_value`].
    if tax_data::tax_field_for_key(key).is_some() {
        return Err(format!(
            "fin.op: kľúč '{key}' má textovú hodnotu — na ňu je parse_text_value, nie numerický parse_value"
        ));
    }
    // nedosiahnuteľné: `check_key` beží skôr; hlasné, nie tichý default
    Err(format!(
        "{CODE_SETTING_KEY_UNKNOWN}: kľúč '{key}' nie je nastaviteľný — slovná zásoba je \
         uzavretá: {}",
        SETTING_KEYS.join(", ")
    ))
}

/// **Parser textových hodnôt** (WI 372): kľúče `book.*` nesú daňové údaje,
/// nie číslo. Parser **nepreberáme** — voláme [`super::tax_data`], ten istý
/// validátor, ktorý platí pre daňové údaje príjemcu (D-37: jedno pravidlo,
/// jeden doménový modul; dvakrát by sa raz rozišiel rozsah).
///
/// Hodnota sa **neorezáva**: tá istá vlastnosť platí aj numerické kľúče
/// (`parse_policy_value` berie `value.parse()`), a `apply` ukladá presne
/// to, čo overil parser — orezať tu a neorať tam by bol druhý pár pravidiel.
pub fn parse_text_value(key: &str, value: &str) -> Result<String, String> {
    match tax_data::tax_field_for_key(key) {
        Some(field) => {
            tax_data::validate_tax_field(field, value)?;
            Ok(value.to_string())
        }
        None => Err(format!(
            "{CODE_SETTING_KEY_UNKNOWN}: kľúč '{key}' nie je textový daňový kľúč — \
             textové sú {}",
            tax_data::BOOK_TAX_KEYS
                .iter()
                .map(|(k, _)| *k)
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// **Jediné miesto, ktoré rozhoduje o platnosti hodnoty bez ohľadu na jej
/// typ.** Volá ho `validate_shape`, `gate` aj `apply` — aby sa jediné
/// pravidlo nedalo raz obísť tým, že niekto siahne po numerickom parseri.
/// Dispatchuje na parser toho ktorého kľúča: numerické idú do
/// [`parse_value`], textové do [`parse_text_value`].
pub fn validate_value(key: &str, value: &str) -> Result<(), String> {
    if tax_data::tax_field_for_key(key).is_some() {
        parse_text_value(key, value).map(|_| ())
    } else {
        parse_value(key, value).map(|_| ())
    }
}

// --- tvar operácie ---------------------------------------------------------

/// `key` a `value` sú povinné reťazce; iné pole v `data` nepatrí do
/// operácie (stráž rešpektuje `ParseMode`, rozhodnutie #1788).
fn req_text(data: &Value, field: &str) -> Result<String, ModuleOpError> {
    data.get(field)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| ModuleOpError::new(format!("fin.op: data.{field} musi byt retazec")))
}

/// Tvar a **slovná zásoba** operácie. Volá `parse_op_in` pre WS aj REST
/// (tá istá funkcia, D-37).
///
/// Režim: `reject_unknown_keys` v `ParseMode::Replay` nebeží (rozhodnutie
/// #1788 — replay nesmie odmietnuť historický záznam, ktorý uzol prijal).
/// Zásoba kľúčov a rozsah hodnoty platia v **oboch** režimoch: typ
/// `book_setting_set` je nový, žiadna historická operácia tohto typu
/// neexistuje, takže tu nie je čo zachraňovať — a replay, ktorý by prijal
/// kľúč mimo zásoby, by prijal niečo, čo sa nedá prečítať.
pub fn validate_shape(op_type: &str, data: &Value, mode: ParseMode) -> Result<(), ModuleOpError> {
    if !is_book_setting_op(op_type) {
        return Ok(());
    }
    reject_unknown_keys(data, &["key", "value"], mode)?;
    let key = req_text(data, "key")?;
    let value = req_text(data, "value")?;
    check_key(&key)?;
    validate_value(&key, &value).map_err(ModuleOpError::new)?;
    Ok(())
}

// --- brána (rovnaké dvere pre WS aj REST, D-37) ----------------------------

/// Stav a rola. Tvar už strážil `validate_shape`; brána v ňom **neverí**
/// (vzor `expenses::gate`) — volá ten istý parser znova, lebo jediné
/// pravidlo sa nesmie raz obísť poradím volaní.
pub fn gate(
    conn: &Connection,
    op: &FinOp,
    author: &str,
    book_known: bool,
) -> Result<(), ModuleOpError> {
    if !is_book_setting_op(&op.op_type) {
        return Ok(());
    }
    // Existencia knihy sa neprezrádza: nečlen dostane 404 `book_not_found`
    // na čítaní aj zápise (doktrína WI 262/267), nikdy 422 pre členstvo.
    if !book_known {
        return Err(ModuleOpError::new("book_not_found: kniha neexistuje"));
    }
    let role = super::member_role(conn, &op.book_id, author)
        .map_err(|e| ModuleOpError::new(e.to_string()))?
        .unwrap_or_default();
    let role = super::canonical_role(&role);
    // **Existujúce právo, nie druhé:** `settings_update` je riadok matice,
    // ktorý už spravuje `book_settings_update` (Vlastník/Správca). Nastavenie
    // v `fin_setting` je ten istý zásah do tej istej pravomoci.
    if !role_allows(role, "settings_update") {
        return Err(ModuleOpError::new(format!(
            "not_manager: rola {role} nesmie {} (nastavenie knihy spravuje len \
             Vlastnik/Spravca — právo settings_update)",
            op.op_type
        )));
    }
    let key = req_text(&op.data, "key")?;
    let value = req_text(&op.data, "value")?;
    check_key(&key)?;
    validate_value(&key, &value).map_err(ModuleOpError::new)?;
    Ok(())
}

// --- projekcia: čistá funkcia logu (D-35) ---------------------------------

/// Aplikuje nastavenie. **Deterministické:** hodnota prichádza z `op`,
/// žiadne `now()`. Idempotenciu drží `fin_applied_op` nad `apply_op`;
/// rebuild prehráva log znova a dostane tú istú hodnotu (upsert, nie insert —
/// druhá aplikácia tej istej operácie je no-op).
///
/// `fin_setting` je `(book_id, key)` PRIMARY KEY: jeden kľúč jednej knihy
/// má **jeden** riadok, preto je zápis upsert a nie append. History nie je
/// obsah tejto tabuľky — minulosť nastavenia drží log operácií, nie
/// projekcia.
///
/// ## WI 289: po zápise politiky výdavkov sa prepočíta cache `fin_expense.status`
///
/// Zmena `required_approvers`/`required_over` mení to, čo *má byť* statusom
/// každého výdavku knihy, ale stĺpec `status` je cache, ktorú **výpis** číta
/// priamo (`rest_expenses.rs`: `e.status = ?2`). Bez prepočtu by kniha hlásila
/// status, ktorý už nezodpovedá rozhodnutiam v `fin_expense_approval` — karta
/// WI 289. Prepočet volá [`expenses::recompute_status_cache`], teda **tú istú
/// deriváciu** ako write-cesta (D-64: jedna definícia); kľúče `reminder.*`
/// status výdavkov neovplyvňujú, preto pri nich prepočet **nie je**.
///
/// Determinizmus tým padá? Nie: prepočet je funkcia **logu a prežitej
/// konfigurácie** — číta rozhodnutia (append-only, v logu) a práve napísanú
/// hodnotu, bez `now()`. Pri rebuildu sa aplikuje na to, čo prežilo, a
/// dostane ten istý výsledok ako pri živom zápise (rozhodnutia aj politika
/// sú v tom istom poradí logu).
///
/// **Invariant 1 (súčet) sa tým neruší:** `fin_setting` stále **nie je v
/// feede** — definícia obsahu sa nemení. Ak sa súčet po zmene nastavenia
/// zmení, je to preto, že sa zmenil **obsah** (cache-stĺpec `status` je vo
/// feede od V19), nie preto, že by do neho vošla konfigurácia. Kniha bez
/// výdavkov má po zmene nastavenia súčet rovnaký — meria
/// `wi278_zmena_nastavenia_nemení_checksum_súčtu`, ktoré prepočet neporušuje.
///
/// **Transactionálne:** beží vnútri `apply_op`, ktoré REST `submit` aj WS
/// cesta držia v tej istej SQLite transakcii ako append + `gate_op` —
/// čitateľ nikdy nevidí novú politiku so starými statusmi (ani naopak).
pub fn apply(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let key = op
        .data
        .get("key")
        .and_then(Value::as_str)
        .ok_or_else(|| sql_err("fin.op book_setting_set: data.key musi byt retazec"))?
        .to_string();
    let value = op
        .data
        .get("value")
        .and_then(Value::as_str)
        .ok_or_else(|| sql_err("fin.op book_setting_set: data.value musi byt retazec"))?
        .to_string();
    check_key(&key).map_err(|e| sql_err(e.reason))?;
    // Aplikácia **neprepisuje** pravidlo: overí ho tým istým parserom.
    // Nedosiahnuteľné za bránou, hlasné keby niekto obišiel poradie.
    validate_value(&key, &value).map_err(sql_err)?;
    // **WI 504:** stráž `wi504_straz_produkcny_insert_do_fin_setting_prave_raz` drží, že
    // toto je jediný produkčný zápis do `fin_setting` — rebuild mažie a stavia z op-logu.
    conn.execute(
        "INSERT INTO fin_setting (book_id, key, value) VALUES (?1, ?2, ?3) \
         ON CONFLICT(book_id, key) DO UPDATE SET value = excluded.value",
        params![op.book_id, key, value],
    )?;
    // **WI 289:** politika výdavkov bola práve prepísaná — cache-stĺpec sa
    // prepočíta tou istou deriváciou, v tej istej transakcii. Prahové kľúče
    // sú práve dva; `reminder.*` do výdavkov nehovoria.
    if key == expenses::KEY_REQUIRED_OVER || key == expenses::KEY_REQUIRED_APPROVERS {
        expenses::recompute_status_cache(conn, &op.book_id)?;
    }
    Ok(())
}

// --- testy modulu ---------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn shape(data: Value) -> Result<(), ModuleOpError> {
        validate_shape("book_setting_set", &data, ParseMode::Live)
    }

    fn code(e: ModuleOpError) -> String {
        e.reason
    }

    #[test]
    fn tvar_povinne_kluc_a_hodnota() {
        let e = shape(json!({ "value": "3" })).unwrap_err();
        assert_eq!(code(e), "fin.op: data.key musi byt retazec");
        let e = shape(json!({ "key": reminders::KEY_REMINDER_OVERDUE_DAYS })).unwrap_err();
        assert_eq!(code(e), "fin.op: data.value musi byt retazec");
    }

    #[test]
    fn neznamy_kluc_hlasny_setting_key_unknown() {
        let e = shape(json!({ "key": "expense_approval.approvers", "value": "3" })).unwrap_err();
        let msg = code(e);
        assert!(msg.starts_with(CODE_SETTING_KEY_UNKNOWN), "hlasný kód: {msg}");
        // správa povie celú zásobu — klient si nemá čo domýšľať
        for k in SETTING_KEYS {
            assert!(msg.contains(k), "zásoba v správe chýba: {k}");
        }
    }

    #[test]
    fn neplatna_hodnota_dostane_kod_kluca_nie_novy_kod() {
        let e = shape(json!({ "key": expenses::KEY_REQUIRED_APPROVERS, "value": "0" })).unwrap_err();
        let msg = code(e);
        assert!(
            msg.starts_with("expense_policy_invalid"),
            "rovnaký kód ako čítanie: {msg}"
        );
        let e = shape(json!({ "key": reminders::KEY_REMINDER_OVERDUE_DAYS, "value": "0" })).unwrap_err();
        let msg = code(e);
        assert!(
            msg.starts_with(reminders::CODE_REMINDER_DAYS_INVALID),
            "rovnaký kód ako čítanie: {msg}"
        );
    }

    #[test]
    fn neznamy_kluc_v_replay_nieje_tichy() {
        // `reject_unknown_keys` v Replay mlčí (rozhodnutie #1788), zásoba
        // kľúčov nie — replay nesmie prijať niečo, čo sa nedá prečítať.
        let e = validate_shape(
            "book_setting_set",
            &json!({ "key": "nope", "value": "1", "extra": 1 }),
            ParseMode::Replay,
        )
        .unwrap_err();
        let msg = code(e);
        assert!(msg.starts_with(CODE_SETTING_KEY_UNKNOWN), "{msg}");
    }

    #[test]
    fn zasoba_obsahuje_presne_desat_citanych_klucov() {
        // **WI 353:** zásoba vyrástla zo štyroch na šesť (dva retenčné kľúče
        // záloh). **WI 372 (časť a):** na desať — štyri daňové kľúče knihy
        // (`book.*`, #5771). Pinuje počet, lebo GET vypíše celú zásobu a test
        // `wi278_clen_bez_role_403_not_manager` pinuje `count` na drôte.
        assert_eq!(SETTING_KEYS.len(), 10);
        assert!(is_setting_key(expenses::KEY_REQUIRED_OVER));
        assert!(is_setting_key(expenses::KEY_REQUIRED_APPROVERS));
        assert!(is_setting_key(reminders::KEY_REMINDER_OVERDUE_DAYS));
        assert!(is_setting_key(reminders::KEY_REMINDER_REPEAT_DAYS));
        assert!(is_setting_key(finance_backup::KEY_BACKUP_KEEP_DAILY));
        assert!(is_setting_key(finance_backup::KEY_BACKUP_KEEP_WEEKLY));
        assert!(is_setting_key(tax_data::KEY_BOOK_ICO));
        assert!(is_setting_key(tax_data::KEY_BOOK_DIC));
        assert!(is_setting_key(tax_data::KEY_BOOK_IC_DPH));
        assert!(is_setting_key(tax_data::KEY_BOOK_IBAN));
        assert!(!is_setting_key("book_currency"));
        assert!(!is_setting_key("book.ico_dane"));
    }

    #[test]
    fn textovy_parser_dane_kljuce_a_numericky_nie() {
        // dispatch: textový parser platí len pre daňové kľúče
        assert_eq!(
            parse_text_value(tax_data::KEY_BOOK_ICO, "44047771").unwrap(),
            "44047771"
        );
        let e = parse_text_value(tax_data::KEY_BOOK_ICO, "4404777").unwrap_err();
        assert!(e.starts_with(tax_data::CODE_TAX_ICO_INVALID), "{e}");
        let e = parse_text_value(expenses::KEY_REQUIRED_OVER, "44047771").unwrap_err();
        assert!(e.starts_with(CODE_SETTING_KEY_UNKNOWN), "{e}");
        // numerický parser o daňovom kľúči **neklame** — povie, že je textový
        let e = parse_value(tax_data::KEY_BOOK_ICO, "44047771").unwrap_err();
        assert!(e.contains("parse_text_value"), "{e}");
        assert!(!e.contains(CODE_SETTING_KEY_UNKNOWN), "{e}");
    }

    #[test]
    fn validate_value_druzi_obe_triedy_tou_istou_cestou() {
        // jediné miesto rozhodujúce o platnosti: numerické aj textové kľúče
        assert!(validate_value(reminders::KEY_REMINDER_OVERDUE_DAYS, "7").is_ok());
        assert!(validate_value(reminders::KEY_REMINDER_OVERDUE_DAYS, "0").is_err());
        assert!(validate_value(tax_data::KEY_BOOK_IBAN, "SK8411000000099700000006").is_ok());
        let e = validate_value(tax_data::KEY_BOOK_IBAN, "SK8511000000099700000006").unwrap_err();
        assert!(e.starts_with(tax_data::CODE_TAX_IBAN_INVALID), "{e}");
        // a cez `shape` (tvár operácie) dostane klient ten istý menovitý kód
        let e = shape(json!({"key": tax_data::KEY_BOOK_DIC, "value": "!"})).unwrap_err();
        let msg = code(e);
        assert!(
            msg.starts_with(tax_data::CODE_TAX_DIC_INVALID),
            "{msg}"
        );
    }

    #[test]
    fn parse_value_vracia_to_iste_co_ctenie() {
        // jediná pravda: zápis aj čítanie volajú ten istý parser
        assert_eq!(parse_value(expenses::KEY_REQUIRED_APPROVERS, "3").unwrap(), 3);
        assert_eq!(parse_value(reminders::KEY_REMINDER_REPEAT_DAYS, "0").unwrap(), 0);
        assert!(parse_value(reminders::KEY_REMINDER_OVERDUE_DAYS, "0").is_err());
        assert!(parse_value(expenses::KEY_REQUIRED_OVER, "-1").is_err());
        // **WI 353:** retencia — `0` je platná hodnota (= pravidlo vypnuté),
        // kód je `backup_retention_invalid`, ten istý pri zápise aj čítaní
        assert_eq!(parse_value(finance_backup::KEY_BACKUP_KEEP_DAILY, "0").unwrap(), 0);
        assert_eq!(parse_value(finance_backup::KEY_BACKUP_KEEP_WEEKLY, "8").unwrap(), 8);
        let e = parse_value(finance_backup::KEY_BACKUP_KEEP_DAILY, "-1").unwrap_err();
        assert!(
            e.starts_with(finance_backup::CODE_BACKUP_RETENTION_INVALID),
            "rovnaký kód ako čítanie: {e}"
        );
        assert!(parse_value(finance_backup::KEY_BACKUP_KEEP_WEEKLY, "1001").is_err());
    }
}
