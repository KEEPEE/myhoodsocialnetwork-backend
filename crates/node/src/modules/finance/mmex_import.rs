#![cfg(feature = "module-finance")]
//! **WI 250 (F19d): import MMEX → knihy — dry-run, zápis v JEDNEJ SQLite
//! transakcii, idempotentný, s rollbackom.**
//!
//! Kontrakt karty (rez A–G):
//! - **(a) DRY-RUN** [`plan_import`]: vráti to isté čo `preview_mmb` (WI 223)
//!   PLUS plán zápisu (počty cieľových záznamov per cieľová tabuľka). Nič
//!   nezapisuje — nedotkne sa úložne ani zdrojovej `.mmb` (read-only,
//!   `open_mmb_readonly`).
//! - **(b) WRITE** [`import_mmb`]: účty, kategórie, príjemcovia a transakcie
//!   idú **výhradne** cez `fin.op` v ledger kanáli knihy + projekciu
//!   [`super::apply_op`] v **rovnakej** SQLite transakcii (D-35). Žiadny
//!   priamy `INSERT` obíjajúci projekciu.
//! - **(c) IDEMPOTENCIA:** každá operácia má **deterministické** `op_id`
//!   odvodené z `(book_id, druh operácie, cieľové id, fingerprint obsahu
//!   zdroja)` — druhý import tej istej fixtúry do tej istej knihy narazí na
//!   marker v `fin_applied_op` (existujúca idempotencia D-35) a operáciu
//!   **preskočí ešte pred appendom**, takže nevznikne ani duplikát v logu
//!   (`records`), ani v projekcii. Karta zakazuje vynachádzať si vlastné
//!   mapovacie úložisko — nepoužívame ho; jediná stopa je `fin_applied_op`,
//!   ktorá už v kóde je.
//! - **(c+) WI 254 (N1 z review M2 #3083):** `op_id` NESMIE byť odvodené
//!   len z `(book_id, druh, cieľové id)` — dva **rôzne** `.mmb` s rovnakým
//!   `TRANSID` by zdieľali `op_id` a druhý import by svoje transakcie
//!   **ticho preskočil** (`skipped_already_applied`), hoci ide o iný obsah:
//!   účty by pribudli, transakcie nie, a report by tvrdil, že boli. Preto
//!   [`source_fingerprint`] (blake3 z kanonickej serializácie riadkov
//!   tabuliek, ktoré import číta) vstupuje do priestoru, z ktorého sa
//!   `op_id` odvodzuje. Zmena obsahu zdroja = nový fingerprint = nové
//!   `op_id` → cross-file import sa **nesmie** tváriť idempotentným: buď
//!   zapíše, alebo narazí na UNIQUE v projekcii a padne **hlasno** s
//!   menovitým kódom (`import_conflict_with_existing_data`) s rollbackom.
//!   Žiadna nová tabuľka, žiadna migrácia (D-100): fingerprint sa nikde
//!   neukladá, je to len súčasť derivácie `op_id`.
//! - **(d) ROLLBACK:** všetky operácie bežia v jednej `store.transactional`;
//!   akákoľvek chyba (tvar, brána, aplikácia) zroluje celú transakciu —
//!   žiadne polozapísané dáta (D-37: odmietnutie nenechá dieru v logu).
//! - **(e) PENIAZE:** i64 minor units s mierkou **zdroja**
//!   (`CURRENCYFORMATS_V1.SCALE` → [`super::super::finance_mmex_map::
//!   decimals_from_scale`]), nikdy `f64`, nikdy tiché `2` (D-35, WI 222).
//!   Do `fin.op` ide kanonický desatinný text zostavený presne z minor
//!   units, aby uzlový `amount_to_minor` dal **tú istú** hodnotu.
//! - **(f) KÔŠ:** D-09 — žiadny hard delete. Riadky so `DELETEDTIME` sa
//!   naimportujú a následne odhodzujú cez `account_trash` / `txn_delete` /
//!   `category_trash` / `payee_trash` (`trashed_on`/`active=0` projekcia).
//! - **(g) ROLOVÁ MATICA:** zápis prechádza [`super::gate_op`] — tou istou
//!   maticou ako REST/WS (žiadna nová ruta, žiadna zmena `ROUTES`/
//!   `REST_RIGHTS`).
//!
//! **Migrácia NEPIDÁVA (D-100):** tento rez neobsahuje `CREATE TABLE`,
//! nezmenil `FIN_SCHEMA_VERSION`/`FIN_PROJECTION_VERSION` a nepridal
//! `MIGRATION_*`. Návrh migrácie `fin_import_map` je LEN v tele MR na
//! schválenie M2 (otázka na karte je `blocking`, deadline 2026-11-25).
//!
//! **Signová konvencia (dokumentované rozhodnutie, nie tichá domnienka):**
//! `fin_transaction.amount` je podpísaný prírastok zostatku účtu. MMEX
//! `Withdrawal` → `-TRANSAMOUNT`, `Deposit` → `+TRANSAMOUNT`, `Transfer` →
//! dva `txn_create` legy (zdroj `-TRANSAMOUNT` v mere zdrojového účta,
//! cieľ `+TOTRANSAMOUNT` v mere cieľového účta). `txn_transfer` tu nemôže
//! byť: uzol ju menovite odmieta pre rovnakú knihu
//! (`same_book: … prevod medzi účtami je iný rez`, `accounts.rs:1854`).
//!
//! **Rozsah tohto rezu (hlásené, nie tiché):** splits sa zapisujú ako
//! hlavička transakcie (peniaze zachované, detail splitu nie — `splits`
//! pole `txn_create` je otvorená položka MR), meny sa do `fin_currency`
//! neimportujú (účet nesie `currency` + `currency_scale` priamo).
//!
//! **WI 348 (G5b, rozpočtová polovica karty):** rozpočty sa zapisujú cez
//! existujúcu operáciu `budget_set` ([`super::budgets`], WI 61) — žiadny
//! priamy INSERT, log je autorita (D-35). Karta sa **vedome delí**:
//! plány (`BILLSDEPOSITS_V1` → `plan_create`) boli druhá polovica tej istej
//! karty a rozpočtové MR ich nedotýkalo — `BILLSDEPOSITS_V1` bolo hlásené
//! v `not_imported`.
//!
//! **WI 348 rez 2 (G5b, plánová polovica karty):** plány sa zapisujú cez
//! existujúcu operáciu `plan_create` ([`super::plans`], WI 59) — opäť
//! žiadny priamy INSERT, žiadna migrácia (plán nemá projekčnú tabuľku,
//! log je autorita, D-35). Rozsah je viazaný na kartu: mapujú sa LEN kódy
//! `REPEATS` overené na reálnej fixtúre (`VERIFIED_REPEATS`), všetko ostatné
//! je **menovité varovanie nesúce ID riadku a kód**, nie hádanie. Čo doména
//! plánu nevie vyjadriť (prevod, interval, relatívny posun, posledný
//! pracovný deň, strop termínov, kategória/príjemca na riadku plánu) sa
//! reportuje menovite — detail v [`ImportPlan::plan_report`].
//!
//! **WI 258 (F19e-2) — plán splitov/prevodov, SCHÉMA SA NETÝKÁ:**
//! [`plan_splits_transfers`] zostavuje zo štruktúrovaného obsahu WI 256
//! (`splits_preview` / `transfers_preview`) štruktúrovaný **plán** zápisu:
//! počty per cieľová entita, menovité ISO kódy mien a invariant
//! `SUM(split.amount) == header.amount` v i64 minor units. Porušenie
//! invariantu je HLASNÝ menovitý kód `import_split_sum_mismatch` — len
//! PREKLAD zlyhania existujúcej brány F18d `split_sum_mismatch`
//! (`finance/splits.rs:251`), jedna pravda jedno meno (D-64; rozhodnutie
//! M2 D-100, karta WI 258 komentár #3177).
//!
//! **Pravda o schéme podľa D-100 #3177 (záväzné; tento rez ju nedal):**
//! - `fin_tx_split` UŽ EXISTUJE (MIGRATION_V6, `finance/splits.rs:67`) —
//!   pre splity nie je potrebná žiadna migrácia; write-cesta je pole
//!   `data.splits` v `txn_create`/`txn_update` a súčet vs hlavičku stráži
//!   existujúca brána. Tento rez split detail STILL NEzapísa (WI 250:
//!   hlavička s celkovou sumou, detail HLÁSENÝ v `not_imported` —
//!   M2 #3083); plánuje ho, aby rez s write-cestou napísal presne to isté.
//! - VÄZBA nôh prevodu: D-100 #2 rozhodol pre samostatnú tabuľku
//!   `fin_transfer_link` (migrácia V16, kanonické `tx_id_a < tx_id_b`),
//!   NIE `linked_tx_id` na `fin_transaction`. V16 + `txn_link` (37→38)
//!   sú OK M2 v znení #3177, ale v `main` EŠTE NIE SU a tento rez ich
//!   nedal: žiadny `CREATE TABLE`, žiadny `ALTER TABLE`,
//!   `FIN_SCHEMA_VERSION` ostáva 15, `FIN_PROJECTION_VERSION` 12,
//!   `OP_TYPES` 37 (D-100). Plán preto HLASNE menuje `fin_transfer_link`
//!   ako `schema_migration_pending`.
//!
//! Suchý beh [`plan_import`] UKÁŽE počty splitov a nôh prevodu (počty
//! per tabuľka PRED a PO identické — dôkaz testom). Prevody plánujú dva
//! `txn_create` legy (±), lebo uzol `txn_transfer` odmieta pre rovnakú
//! knihu (`accounts.rs:1854`), a každý leg nesie mierku **svojho** účta
//! (WI 248, nikdy tiché `2`).

use myhsn_core::modules::{ModuleLimits, ModuleOpError};
use myhsn_core::record::{Envelope, RecordKind};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};

use crate::api::SharedStore;
use crate::modules::finance_mmex::MmbFile;
use crate::modules::finance_mmex_attachments::MmexAttachmentsZip;
use crate::modules::finance_mmex_map::{
    account_status_name, account_type_name, decimals_from_scale, preview_mmb, to_minor_units,
    mmex_id_column, row_id_of, txn_id_column, txn_id_of, MmbPreview, SourceCells,
    SplitPreview, TxnIdError,
};

use super::error_envelope;
use super::{
    apply_op, book_channel_id, format_uuid, gate_op, lock, now_secs, parse_op, parse_op_in,
    sql_err, FinOp, ParseMode, Payload, Store, StoreError, to_hex,
};

/// Menovitá chyba importu (D-64: kód je meno, nie číslo).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportError {
    pub code: &'static str,
    pub detail: String,
}

impl ImportError {
    fn new(code: &'static str, detail: impl Into<String>) -> Self {
        Self { code, detail: detail.into() }
    }
}

/// Jedna operácia plánu: typ + `data` (presne kľúče, ktoré pripúšťa
/// `validate_shape` — inak by `reject_unknown_keys` v `parse_op` zomrel).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpSpec {
    pub op_type: &'static str,
    pub data: Value,
}

/// Plán zápisu: poradie operácií + počty vytvorených riadkov per cieľová
/// tabuľka (karta a: „počty cieľových záznamov per cieľová tabuľka“).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportPlan {
    pub batch: String,
    pub ops: Vec<OpSpec>,
    /// `(cieľová tabuľka, počet riadkov, ktoré import vytvorí)`.
    pub per_table: Vec<(&'static str, usize)>,
    /// Veci, ktoré rez zámerne neimportuje, s POČTOM zdrojových riadkov —
    /// prítomnosť sa nesmie ticho prejsť (vzory WI 235/239).
    pub not_imported: Vec<(&'static str, usize)>,
    /// **WI 348 rez 2:** rozpis plánových riadkov zdroja — koľko sa
    /// naplánovalo, koľko sa NEzapísalo a prečo (menovito, s ID riadku a
    /// kódom). Prázdny report = zdroj nemal plánové riadky → REST odpoveď
    /// pole vôbec nevypustí (byte-pinned kontrakt WI 308 sa nemení).
    pub plan_report: PlanReport,
    /// **WI 258:** surová `TRANSAMOUNT` hlavičky v i64 minor units +
    /// `(ISO kód meny účtu, desatinné miesta)` per `TRANSID` — vstup
    /// invariantu `SUM(split.amount) == header.amount`.
    pub header_minor: std::collections::BTreeMap<i64, (i64, String, u32)>,
    /// **WI 258:** meny zdroja (`CURRENCYID` → ISO kód, desatinné miesta),
    /// menovito — nikdy tiché `2` (WI 222).
    pub currencies: std::collections::BTreeMap<i64, (String, u32)>,
    /// **WI 258:** štruktúrovaný plán splitov/prevodov. `build_plan` ho
    /// ponechá prázdny (nečíta náhľadový obsah); plní ho [`plan_import`]
    /// z `splits_preview`/`transfers_preview` WI 256.
    pub splits_transfers: SplitsTransfersPlan,
    /// **WI 369:** `true` = zdroj používa legacy model `SUBCATEGORY_V1`.
    /// `SUBCATEGID` (v transakciách aj v `SPLITTRANSACTIONS_V1`) ukazuje
    /// do **tohto** ID priestoru: v legacy modeli na riadok
    /// `SUBCATEGORY_V1` (derivácia `fin_category_sub`), v PARENTID modeli
    /// na riadok `CATEGORY_V1` (derivácia `fin_category`) — stĺpec
    /// `SUBCATEGID` pritom v schéme zostáva aj po 1.6.4 (WI 263
    /// scaffholding to mapuje). Rozhoduje model zdroja, nie prítomnosť
    /// stĺpca.
    pub legacy_sub_model: bool,
}

// ---------------------------------------------------------------------------
// **WI 348 rez 2 (F19a BE, G5b):** plánová polovina reportu + overená
// tabuľka `REPEATS`.
// ---------------------------------------------------------------------------

/// Rozpis plánovej polovice reportu (karta: „report počtov“ + rozpis per
/// kód). `warnings` sú `String`, nie počty v `not_imported`: akceptačné
/// kritérium karty (2) vyžaduje, aby varovanie o nezapísanom riadku nieslo
/// **ID zdrojového riadku a numerický kód**, a `not_imported` je
/// `&'static str` — nedokáže uniesť BDID. (Rez 1 má v `not_imported` len
/// súčty per dôvod; tu ich potrebujeme per riadok.)
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PlanReport {
    /// riadky zdroja, z ktorých vznikne operácia `plan_create`
    pub planned: usize,
    /// riadky, ktoré sa NEzapísali (súčet varovaní — nikdy ticho)
    pub not_written: usize,
    /// `REPEATS` kód → počet riadkov zdroja s týmto kódom (počet je nad
    /// VŠETKÝMI riadkami, teda aj nad nezapísanými — rozpis per kód)
    pub by_repeat_code: std::collections::BTreeMap<i64, usize>,
    /// menovité varovania; každé nesie ID zdrojového riadku a jeho kód
    pub warnings: Vec<String>,
}

impl PlanReport {
    /// `true` = zdroj nemal žiadne plánové riadky. REST vrstva podľa toho
    /// pole **nevypustí** — byte-pinned kontraktová fixtúra WI 308
    /// (`contracts/finance/mmex/import_commit.json`) sa pre zdroje bez
    /// plánov nemení (aditívne, D-69; rovnaké pravidlo ako nulové počty
    /// `fin_tag`/`budget_entry`).
    pub fn is_empty(&self) -> bool {
        self.planned == 0 && self.not_written == 0 && self.by_repeat_code.is_empty()
    }
}

/// **WI 354 (F19c BE):** report príloh ZIP — aditívna časť odpovede commitu
/// (pole `attachments` vzniká len keď import dostal ZIP). Varovania niesú
/// chyba: chýbajúci súbor, nepárovaná položka, reftype mimo transakcií ani
/// nadrozmerná príloha sa **nepreshiaňujú do rollbacku** — každé nesie
/// menovitý kód na začiatku vety (rovnaká konvencia ako `PlanReport::warnings`,
/// WI 348 rez 2) a zvyšok dávky sa napriek nim zapíše.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct AttachmentReport {
    /// súborových položiek v ZIP (adresárove položky sa nepočítajú)
    pub entries: usize,
    /// referencií v `ATTACHMENT_V1` zdroja
    pub referenced: usize,
    /// operácií `attachment_add`, ktoré plán zostavil
    pub imported: usize,
    /// menovité varovania; každé nesie kód, ID referencie a meno súboru
    pub warnings: Vec<String>,
}

/// Cieľ domény plánu pre **overený** kód `REPEATS`. Doménová abeceda je
/// uzatvorená (`plans::FREQUENCIES` = daily/weekly/monthly/yearly,
/// ukotvenie weekday | day_of_month | month+day_of_month) — import do nej
/// mapuje, nevynachádza si vlastnú.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RepeatTarget {
    /// `frequency: daily` — bez ukotvenia (doména neukotvuje deň)
    Daily,
    /// `frequency: weekly` + `weekday` odvodený z `NEXTOCCURRENCEDATE`
    Weekly,
    /// `frequency: monthly` + `day_of_month` z `NEXTOCCURRENCEDATE`
    Monthly,
    /// `frequency: yearly` + `month` a `day_of_month` z `NEXTOCCURRENCEDATE`
    Yearly,
    /// kód je overený (fixtúra ho nesie a jeho význam dokazuje `NOTES`
    /// riadku), ale doména plánu ho nevie vyjadriť → menovité varovanie,
    /// nič sa nezapíše. Retazec je veta pre report (D-127: bez interných
    /// mien schémy, bez hádania).
    Unrepresentable(&'static str),
}

/// **Overené kódy `REPEATS` — jediná mapa, ktorú import pripúšťa.**
///
/// Karta: „Kódy opakovania `REPEATS` sa mapujú len tie, ktoré sú **overené
/// na reálnej MMEX fixtúre** …; neoverené kódy = menovité varovanie v
/// reporte, nie hádanie.“ Overenie tu znamená: riadok skutočnej fixtúry
/// `tests/fixtures/mmex/full_v19.mmb` (`BILLSDEPOSITS_V1`, 17 riadkov),
/// ktorého `NOTES` udávajú význam a ktorého `NEXTOCCURRENCEDATE`
/// potvrdzuje ukotvenie. Test
/// `wi348_overena_tabulka_drzi_presnu_sad_kodov_fixtury` drží, že táto
/// tabuľka je **presne** množina kódov fixtúry — pribudne-li do fixtúry
/// kód, tabuľka nesmie ticho prepustiť, musí byť overená.
///
/// **Hľadáme presnú hodnotu, nie `REPEATS % 100.**` Nameraný rozpor
/// (hlásený na karte): doc 1019 §3.9 a náhľad WI 237 (`finance_mmex_map.rs:
/// schedule_repeat_name`) predpokladajú základnú abecedu `1=weekly,
/// 3=monthly, 10=daily, 15=monthly_last_day` a `+100/+200` ako režim
/// vykonávania, ale fixtúra tieto základné hodnoty **nenesie** — nesie
/// `110` („Plan Daily“), `201` („Plan Weekly“), `203` („Plan Monthly
/// splatka“), `115` („Plan Monthly last day“). Kód `1`, `3`, `10`, `15`
/// teda nie je overený na fixtúre a import ich **nemapuje** (menovité
/// varovanie). Zámerná dôslednosť na karte: význam `+100/+200` prípony nie
/// je overený nikde, preto z `110` neodvodzujeme, že `10` je to isté
/// opakovanie v inom režime. Režim vykonávania sám o sebe reportujeme
/// menovito (`BILLSDEPOSITS_V1_exec_mode_unverified`).
const VERIFIED_REPEATS: &[(i64, &str, RepeatTarget)] = &[
    (0, "Once", RepeatTarget::Unrepresentable(
        "razová udalosť — doména plánu nemá jednorazový plán (plán generuje termíny donekolieka)",
    )),
    (2, "Every 2 Weeks", RepeatTarget::Unrepresentable(
        "interval dvoch týždňov — doména pozná len týždenne",
    )),
    (4, "Every 2 Months", RepeatTarget::Unrepresentable(
        "interval dvoch mesiacov — doména pozná len mesačne",
    )),
    (5, "Quarterly", RepeatTarget::Unrepresentable(
        "štvrťročne — doména pozná len mesačne a ročne",
    )),
    (6, "Half-Yearly", RepeatTarget::Unrepresentable(
        "polročne — doména pozná len mesačne a ročne",
    )),
    (7, "Yearly", RepeatTarget::Yearly),
    (8, "Four Months", RepeatTarget::Unrepresentable(
        "interval štyroch mesiacov — doména pozná len mesačne",
    )),
    (9, "Four Weeks", RepeatTarget::Unrepresentable(
        "interval štyroch týždňov — doména pozná len týždenne",
    )),
    (11, "In n Days", RepeatTarget::Unrepresentable(
        "posun o n dní od dátumu — doména nemá relatívne ukotvenie, len deň v týždni/deň v mesiaci",
    )),
    (12, "In n Months", RepeatTarget::Unrepresentable(
        "posun o n mesiacov — doména nemá relatívne ukotvenie",
    )),
    (13, "Every n Days", RepeatTarget::Unrepresentable(
        "voľný interval v dňoch — doména má len každý deň",
    )),
    (14, "Every n Months", RepeatTarget::Unrepresentable(
        "voľný interval v mesiacoch — doména má len každý mesiac",
    )),
    (16, "Monthly last business day", RepeatTarget::Unrepresentable(
        "posledný PRACOVNÝ deň mesiaca — doména nepozná kalendár pracovných dní",
    )),
    (110, "Daily", RepeatTarget::Daily),
    // `Monthly { day_of_month: 31 }` JE v doméne „posledný deň mesiaca“:
    // kratšie mesiace sa clampujú na svoj posledný deň
    // (`schedule.rs::clamped_in_month`, dokumentované v hlavičke modulu a
    // testované `wi348_last_day_mesiaca_semyantika_clampu`). Fixtúra ukotvuje
    // tento kód na 31.1.2026, čo je posledný deň januára.
    (115, "Monthly last day", RepeatTarget::Monthly),
    (201, "Weekly", RepeatTarget::Weekly),
    (203, "Monthly", RepeatTarget::Monthly),
];

/// Nájdi overený kód. `None` = kód fixtúra nedokazuje → import ho nemapuje.
fn verified_repeat(code: i64) -> Option<( &'static str, RepeatTarget)> {
    VERIFIED_REPEATS
        .iter()
        .find(|(c, _, _)| *c == code)
        .map(|(_, name, target)| (*name, *target))
}

/// Menovité varovanie o nezapísanom plánovom riadku. Karta (akceptačné
/// kritérium 2): varovanie nesie **ID zdrojového riadku a numerický kód**.
/// `BILLSDEPOSITS_V1` je meno tabuľky ZDROJA (súbor používateľa), nie naša
/// schéma — rovnaké pravidlo D-127 ako pri `CURRENCYFORMATS_V1_do_fin_currency`
/// či `TAGLINK_V1_split_row`.
fn plan_warning(id: i64, repeats: i64, reason: &str) -> String {
    format!("BILLSDEPOSITS_V1 id={id} REPEATS={repeats}: {reason}")
}

/// Zapíšte varovanie a počítajho: riadok sa NEzapíše a report to vie.
/// Oddelené od `plan_warning` preto, aby každá vetva cyklu bola JEDEN
/// riadok — inak by sa dôvod a počet ľahko rozišli (D-37: jedno pravidlo,
/// jedno miesto).
fn plan_skip(report: &mut PlanReport, id: i64, repeats: i64, reason: &str) {
    report.warnings.push(plan_warning(id, repeats, reason));
    report.not_written += 1;
}

// ---------------------------------------------------------------------------
// **WI 258 (F19e-2):** štruktúrovaný plán splitov / prevodov.
// ---------------------------------------------------------------------------

/// Jedna plánovaná noha splitu: to, čo by write-cesta `data.splits` v
/// `txn_create` zapísala do `fin_tx_split` (tabuľka EXISTUJE, MIGRATION_V6
/// `finance/splits.rs:67` — D-100 #3177: pre splity nie je migrácia
/// potrebná). Tento rez ich zatiaľ **nikdy nezapíše** (WI 250: hlavička s
/// celkovou sumou, detail HLÁSENÝ v `not_imported` — M2 #3083).
/// Split riadok nemá vlastný kôš (D-100 #1: kôš je na transakcii,
/// nahradenie ide celým poľom `splits`) — preto tu nie je `trashed_on`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitPlanRow {
    /// `SPLITTRANSID` zdroja (ID stĺpec, WI 242).
    pub source_split_id: i64,
    /// `TRANSID` hlavičky v `CHECKINGACCOUNT_V1`.
    pub header_trans_id: i64,
    /// Deterministické UUID hlavičky (rovnaká derivácia ako `build_plan`)
    /// — `tx_id` split riadka v `fin_tx_split`.
    pub header_tx_uuid: String,
    /// Poradie v rozdelení → `seq` v `fin_tx_split` (D-100 #1: existuje
    /// `seq`, nepoužíva sa `position`). Deterministické: podľa
    /// `SPLITTRANSID`.
    pub seq: usize,
    /// Navrhované UUID kategórie (podradená má prednosť pred rodičovskou,
    /// rovnaké pravidlo ako hlavička); `None` = nevyplnené.
    pub category_uuid: Option<String>,
    /// Surové `CATEGID`/`CATEGORYID` zdrojového modelu (D-135: ID ostáva
    /// prítomné, nikdy tiché zahodenie).
    pub category_id: Option<i64>,
    /// Surové `SUBCATEGID` (starý model); `None` = stĺpec neexistuje.
    pub subcategory_id: Option<i64>,
    /// `SPLITTRANSAMOUNT` v i64 minor units meny **hlavičkového** účtu
    /// (D-35, nikdy `f64`, nikdy tiché `2` — WI 222). Split dedí mierku
    /// transakcie (D-100 #3).
    pub amount_minor: i64,
    /// Menovitý ISO kód meny hlavičkového účtu.
    pub currency_code: String,
    /// Desatinné miesta tejto meny zo zdroja.
    pub currency_decimals: u32,
}

/// HLASné porušenie invariantu `SUM(split.amount) == header.amount`
/// (minor units tej istej meny). Kód je MENOVITÝ `import_split_sum_mismatch`
/// (D-64) a je to LEN PREKLAD zlyhania existujúcej brány F18d
/// `split_sum_mismatch` (`finance/splits.rs:251`) pred zápisom — jedna
/// pravda, jedno meno (D-100 #1). Žiadna tichá korekcia, žiadne `unwrap`,
/// žiadny tichý skip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitSumMismatch {
    pub code: &'static str,
    pub header_trans_id: i64,
    /// Surová suma hlavičky v minor units; `None` = hlavička nie je
    /// plánu (menovitý dôvod v `unplannable_splits`).
    pub header_minor: Option<i64>,
    /// Súčet čitateľných split súm v minor units; `None` = časť splitov
    /// nemá čitateľnú mierku.
    pub split_sum_minor: Option<i64>,
    pub detail: String,
}

/// Jedna noha plánovaného páru prevodu: `txn_create` (±). Uzol odmieta
/// `txn_transfer` pre rovnakú knihu (`accounts.rs:1854`), preto pár
/// nikdy nie je jedna operácia `txn_transfer` — vždy dva legy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferPlanLeg {
    /// `TRANSID` nohy (jeden z koncev páru `TRANSLINK_V1`).
    pub trans_id: i64,
    /// Deterministické UUID nohy (derivácia `fin_tx`, rovnaká ako
    /// bežný riadok v `build_plan`).
    pub tx_uuid: String,
    /// Signed minor units: noha „z“ `-|minor|`, noha „do“ `+|minor|`.
    pub signed_minor: i64,
    /// Kanonický desatinný text pre `fin.op` — zostavený presne z minor
    /// units a mierky **tohto** legu (uzlový `amount_to_minor` dostane
    /// tú istú hodnotu).
    pub amount_text: String,
    /// Menovitý ISO kód meny účta tohto legu.
    pub currency_code: String,
    /// Desatinné miesta meny **svojho** účtu (WI 248: každý leg vo svojej
    /// mere, nikdy tiché `2` — WI 222).
    pub currency_decimals: u32,
}

/// Pár prevodu z `transfers_preview` (WI 256/246) ako plán dvoch legov.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferPlanPair {
    pub from_trans_id: i64,
    pub to_trans_id: i64,
    /// Presne dva legy (`txn_create` ±), nikdy `txn_transfer`.
    pub legs: Vec<TransferPlanLeg>,
}

/// Čo sa EŠTE NEDÁ zapísať — menovitý dôvod (požiadavka karty: návratový
/// typ s menovitým dôvodom, NIE `unwrap`/tichý skip).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockedWithoutSchema {
    /// Cieľová entita, ktorá v `main` neexistuje — dnes len
    /// `fin_transfer_link` (D-100 #2: viazacia tabuľa nôh prevodu,
    /// migrácia V16; NIE `linked_tx_id` na `fin_transaction`).
    pub target: &'static str,
    /// Menovitý dôvod: `schema_migration_pending` — V16 + `txn_link` sú
    /// OK M2 v znení #3177, ale v `main` ešte nie sú a tento rez schému
    /// nedal (D-100).
    pub reason: &'static str,
    pub detail: String,
    /// Počet riadkov/nohô, ktoré by sa písali, keby V16 existovala.
    pub count: usize,
}

/// Štruktúrovaný plán splitov / prevodov postavený z obsahu náhľadu
/// WI 256. Plán je DÁTA — žiadny zápis (write-cestu splitov a V16 tento
/// rez nedal, D-100 #3177).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SplitsTransfersPlan {
    /// Počty per cieľová entita, ktoré by write-cesta zapísala:
    /// `fin_tx_split` (riadky splitov) a `fin_transaction` (nohy
    /// prevodu, 2 na pár). Vždy prítomné položky, aj nulové — suchý
    /// beh musí UKÁZAť tvar, nie ticho.
    pub per_target: Vec<(&'static str, usize)>,
    /// Plánované split riadky (invariant sedí, suma čitateľná).
    pub split_rows: Vec<SplitPlanRow>,
    /// Plánované páry prevodu (dva `txn_create` legy).
    pub transfer_pairs: Vec<TransferPlanPair>,
    /// HLASné porušenia invariantu súčtu (kód `import_split_sum_mismatch`
    /// ako preklad brány `split_sum_mismatch`, splits.rs:251).
    pub sum_mismatches: Vec<SplitSumMismatch>,
    /// Čo bráni zápisu pre CHÝBAJÚCU schému — menovito (D-100 #2:
    /// `fin_transfer_link` V16 nie je v `main`; tento rez ju nedal).
    pub blocked_without_schema: Vec<BlockedWithoutSchema>,
    /// Čo schéma DOVOĽUJE, ale tento rez ešte NEzapísa — menovitý
    /// dôvod (`fin_tx_split`: write-cesta `data.splits` existuje,
    /// D-100 #1, ale WI 250 písal len hlavičky — M2 #3083).
    pub not_written_in_slice: Vec<BlockedWithoutSchema>,
    /// Split riadky, ktoré sa NEDOSTALI do plánu — menovitý dôvod +
    /// počet (nikdy tichý skip).
    pub unplannable_splits: Vec<(&'static str, usize)>,
}

/// Výsledok zápisu: koľko operácií sa aplikovalo a koľko sa preskočilo
/// ako už aplikované (idempotencia), plus plán pre kontrolu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportOutcome {
    pub applied: usize,
    pub skipped_already_applied: usize,
    pub plan: ImportPlan,
    /// **WI 399:** [`source_fingerprint`] zdroja — presne ten odtlačok, ktorý
    /// vstúpil do derivácie `op_id` (a teda rozhodol o markeri
    /// `fin_applied_op`). Commit odpoveď ho ukazuje ako `content_fingerprint`,
    /// aby klient nemusel hádať z `file_fingerprint` (bajty uploadu).
    pub content_fingerprint: String,
    /// **WI 354 (F19c):** report príloh — `Some` len keď import dostal ZIP
    /// priečinka príloh (cesta [`import_mmb_with_attachments`]). Raw `.mmb`
    /// bez ZIP ho má `None` a odpoveď commit pole `attachments` vôbec
    /// nevypíše (aditívne, D-69; byte-pinned kontrakt WI 308 sa nemení).
    pub attachments: Option<AttachmentReport>,
}

/// Deterministické UUID z `(book_id, druh, zdrojové id)` — blake3, žiadne
/// náhody (vzor `category_uuid` v otcovi: rebuild musí dostať tie isté id).
/// Verzia 5 / variant 10 ako `category_uuid`, aby prešiel `is_uuid`.
/// **WI 345:** `pub(crate)` — CSV write-cesta derivuje `tx_id` **tou istou**
/// deriváciou ako `.mmb` (D-37, jedno pravidlo na jednom mieste); nesmie si
/// vlastnú deriváciu postaviť vedľa seba, inak by dve cesty dostali rôzne
/// deterministické id pre tú istú položku.
pub(crate) fn derived_uuid(book_id: &str, kind: &str, source_id: i64) -> String {
    derived_uuid_key(book_id, kind, &source_id.to_string())
}

/// **WI 354:** deterministické UUID v tvare **verzie 4** — tá istá derivácia
/// ako [`derived_uuid`], len s pečiatkou verzného nibblu `4`. Dôvod: stráž
/// tvaru `attachment_add` (`attachments::validate_shape` → `is_uuid_v4`)
/// prijala iba v4, import ale potrebuje determinizmus (karta (c) —
/// idempotencia): náhodné v4 by pri každom importe generovalo novo `op_id`
/// a re-import rovnakého zdroja by ticho založil druhú prílohu. Verzný
/// nibbel deterministického id nič nesľubuje okrem tvaru — pečiatka verzie
/// 5 má presne ten istý precedent (`uuid_from_digest`, [`derived_uuid`]).
fn derived_uuid_v4(book_id: &str, kind: &str, source_id: i64) -> String {
    let digest = blake3::hash(format!("{book_id}\x1f{kind}\x1f{source_id}").as_bytes());
    let b = digest.as_bytes();
    let mut u = [0u8; 16];
    u.copy_from_slice(&b[..16]);
    u[6] = (u[6] & 0x0f) | 0x40; // verzia 4
    u[8] = (u[8] & 0x3f) | 0x80; // variant 10xx
    format_uuid(&u)
}

/// **WI 348:** derivácia pre zložené zdrojové kľúce — rozpočtová položka
/// MMEX (riadok `BUDGETTABLE_V1`) sa v MyHood rozkladá na N mesačných
/// riadkov (`budget_set` kľučuje kalendárny mesiac), takže ju nemožno
/// derivovať z jedného `source_id: i64`. Kľúč je reťazec spojený
/// separátorom `0x1f` (rovnaký separátor ako derivácia sama). Jedno
/// pravidlo na jednom mieste (D-37): `derived_uuid` volá túto funkciu.
/// **WI 346 rez 2:** `pub(crate)` — OFX commit derivuje `tx_id` priamo z
/// `FITID`, čo je reťazec nie i64. Medziprepočet cez blake3→i64 by z
/// kľúca zahodil presnosť a deriváciu by držali **dve** miesta; táto
/// funkcia je jediné pravidlo aj pre nich.
pub(crate) fn derived_uuid_key(book_id: &str, kind: &str, source_key: &str) -> String {
    let digest = blake3::hash(format!("{book_id}\x1f{kind}\x1f{source_key}").as_bytes());
    let b = digest.as_bytes();
    let mut u = [0u8; 16];
    u.copy_from_slice(&b[..16]);
    u[6] = (u[6] & 0x0f) | 0x50;
    u[8] = (u[8] & 0x3f) | 0x80;
    format_uuid(&u)
}

/// **WI 254 (N1 #3083):** fingerprint **obsahu** zdroja — blake3 z kanonickej
/// serializácie všetkých riadkov tabuliek, ktoré import číta
/// (`CURRENCYFORMATS_V1`, `CATEGORY_V1`, `SUBCATEGORY_V1`, `PAYEE_V1`,
/// `ACCOUNTLIST_V1`, `CHECKINGACCOUNT_V1`; od WI 347 aj `TAG_V1` a
/// `TAGLINK_V1` a od **WI 348** aj `BUDGETYEAR_V1` a `BUDGETTABLE_V1` a od
/// **WI 348 rez 2** aj `BILLSDEPOSITS_V1` —
/// štítkové aj rozpočtové operácie sú riadkové operácie plánu ako
/// ostatné a bez nich by dva `.mmb` s rovnakým TAGID ale rôznym TAGNAME
/// resp. s rovnakým `BUDGETENTRYID` ale rôznou `AMOUNT` zdieľali `op_id`
/// a druhý import by svoje štítky či rozpočty ticho preskočil,
/// presne defekt N1 len v inej tabuľke). Kanonická = stĺpce v poradí
/// schémy s typovo označenými hodnotami, riadky zotriedené podľa serializácie
/// (poradie vkladania nie je obsah). Vlastnosti, ktoré testy WI 254 merajú:
/// - rovnaký obsah → **tý istý** fingerprint → idempotencia D-35 žije ďalej
///   (druhý import tej istej fixtúry = 0 nových riadkov);
/// - zmena obsahu zdroja (sumy, názvy, poznámky, riadky) → **iný**
///   fingerprint → iné `op_id` → idempotencia nie je fiktívna;
/// - dva rôzne súbory s rovnakými ID → rôzne `op_id` → cross-file import
///   sa **nesmie** ticho preskočiť (padne hlasno na UNIQUE v projekcii).
///
/// Fingerprint sa nikde neukladá (D-100: žiadna tabuľka, žiadna migrácia) —
/// je to len vstup do derivácie `op_id`.
pub fn source_fingerprint(file: &MmbFile) -> Result<String, ImportError> {
    let conn = file.connection();
    let mut hasher = blake3::Hasher::new();
    for table in [
        "CURRENCYFORMATS_V1",
        "CATEGORY_V1",
        "SUBCATEGORY_V1",
        "PAYEE_V1",
        "ACCOUNTLIST_V1",
        "CHECKINGACCOUNT_V1",
        "TAG_V1",
        "TAGLINK_V1",
        "BUDGETYEAR_V1",
        "BUDGETTABLE_V1",
        // **WI 348 rez 2:** plány — bez nich by dva `.mmb` s rovnakým BDID
        // ale rôznou `TRANSAMOUNT`/`REPEATS` zdieľali `op_id` a druhý import
        // by svoje plány ticho preskočil (ten istý defekt N1 #3083, len iná
        // tabuľka).
        "BILLSDEPOSITS_V1",
        // **WI 389 MR1 (rozhodnutie director-a #6783):** per-knihové kurzy
        // — bez nich by dva `.mmb` s rovnakým obsahom všetkých vyšších
        // tabuliek, ale RÔZNÝMI kurzami zdieľali `op_id` a druhý import by
        // svoje kurzy ticho preskočil (presne ten istý defekt N1 #3083, o
        // ktorý sa stará tento zoznam). Import túto tabuľku číta → musí
        // byť vo fingerprinte.
        "CURRENCYHISTORY_V1",
    ] {
        hasher.update(table.as_bytes());
        hasher.update(&[0x1f]);
        if !table_exists(conn, table) {
            hasher.update(&[0x00]);
            continue;
        }
        hasher.update(&[0x01]);
        let sql = format!("SELECT * FROM {table}");
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| ImportError::new("mmex_unreadable", format!("{table}: {e}")))?;
        let cols: Vec<String> = stmt.column_names().map(str::to_string).collect();
        for c in &cols {
            hasher.update(c.as_bytes());
            hasher.update(&[0x1e]);
        }
        hasher.update(&[0x1f]);
        let mut rows: Vec<String> = Vec::new();
        {
            let mapped = stmt
                .query_map([], |row| {
                    (0..cols.len())
                        .map(|i| row.get::<_, rusqlite::types::Value>(i))
                        .collect::<Result<Vec<_>, rusqlite::Error>>()
                })
                .map_err(|e| ImportError::new("mmex_unreadable", format!("{table}: {e}")))?;
            for r in mapped {
                let vals = r
                    .map_err(|e| ImportError::new("mmex_unreadable", format!("{table}: {e}")))?;
                let mut s = String::new();
                for v in &vals {
                    s.push_str(&canonical_value(v));
                    s.push('\x1e');
                }
                rows.push(s);
            }
        }
        drop(stmt);
        rows.sort();
        for r in rows {
            hasher.update(r.as_bytes());
            hasher.update(&[0x1f]);
        }
    }
    // `to_hex()` v blake3 1.x vracia `ArrayString<64>`, nie `String`.
    Ok(hasher.finalize().to_hex().to_string())
}

/// Typovo označená kanonická hodnota stĺpca (rusqlite `Value`). Blob sa
/// hashuje, nikdy sa nedostane do výstupu. Žiadne tiché predvolené hodnoty:
/// každá varianta má svoj tag, `NULL` je `N`, nie prázdny reťazec.
fn canonical_value(v: &rusqlite::types::Value) -> String {
    match v {
        rusqlite::types::Value::Null => "N".to_string(),
        rusqlite::types::Value::Integer(i) => format!("I{i}"),
        rusqlite::types::Value::Real(f) => format!("R{f:?}"),
        rusqlite::types::Value::Text(s) => format!("T{s}"),
        rusqlite::types::Value::Blob(b) => format!("B{}", blake3::hash(b).to_hex()),
    }
}

/// `op_id` operácie importu: deterministické z `(book_id, op_type, primárne
/// cieľové id, fingerprint obsahu zdroja)` — **WI 254** pridáva fingerprint:
/// druhý import tej istej fixtúry dostane **totožné** `op_id` (tý istý
/// obsah → tý istý fingerprint) → marker v `fin_applied_op` → skip pred
/// appendom. Druhý import **iného** súboru s rovnakými cieľovými id dostane
/// **iné** `op_id` → operácia sa pokusí aplikovať a narazí hlasno (UNIQUE v
/// projekcii → `import_conflict_with_existing_data`), nikdy sa netvári ako
/// idempotentný skip cudzieho obsahu (N1 z review M2 #3083).
fn import_op_id(book_id: &str, op_type: &str, target_id: &str, fingerprint: &str) -> String {
    derived_uuid(
        book_id,
        &format!("wi250:{op_type}:{target_id}\x1f{fingerprint}"),
        0,
    )
}

/// Kanonický desatinný text z minor units + počtu miest. Presne toľko
/// miest, koľko diktuje mierka zdroja — uzlový `amount_to_minor` potom
/// dostane text, ktorý sa prevedie na **tú istú** i64 hodnotu (žiadne
/// zaokrúhlenie navyše).
pub(crate) fn decimal_from_minor(minor: i64, decimals: u32) -> String {
    if decimals == 0 {
        return minor.to_string();
    }
    let neg = minor < 0;
    let a = minor.unsigned_abs();
    let p = 10u64.pow(decimals);
    let int = a / p;
    let frac = a % p;
    let s = format!("{int}.{:0width$}", frac, width = decimals as usize);
    if neg {
        format!("-{s}")
    } else {
        s
    }
}

fn table_exists(conn: &rusqlite::Connection, table: &str) -> bool {
    conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
        params![table],
        |r| r.get::<_, i64>(0),
    )
    .unwrap_or(0)
        > 0
}

fn count_rows(conn: &rusqlite::Connection, table: &str) -> usize {
    if !table_exists(conn, table) {
        return 0;
    }
    conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get::<_, i64>(0))
        .unwrap_or(0) as usize
}

/// Názvy stĺpcov tabuľky v poradí schémy (prázdny = tabuľka neexistuje).
fn col_names(conn: &rusqlite::Connection, table: &str) -> Vec<String> {
    let mut stmt = match conn.prepare(&format!("PRAGMA table_info({table})")) {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    stmt.query_map([], |r| r.get::<_, String>(1))
        .map(|rows| rows.filter_map(Result::ok).collect())
        .unwrap_or_default()
}

/// Prvý stĺpec z kandidátov, ktorý v tabuľke JE (veľkosť písmen
/// tolerantne). Žiadna tichá domnienka: kandidáti sú menovité alternatívy
/// známych MMEX schém (doc 1019 §3), absencia = menovitá chyba volajúceho.
fn pick_col<'a>(cols: &'a [String], candidates: &[&str]) -> Option<&'a str> {
    candidates.iter().find_map(|c| {
        cols.iter()
            .find(|n| n.eq_ignore_ascii_case(c))
            .map(|n| n.as_str())
    })
}

/// Názvový stĺpec: prvý stĺpec schémy končiaci na `NAME`, ktorý nie je
/// online-banking pole (`CUSTONLINENAME` — WI 247 ho hlási ako
/// neimportovateľné). Poradie schémy rozhoduje, nie dĺžka — ACCOUNTNAME /
/// PAYEENAME / CATEGNAME sú v schéme skôr ako online polia.
fn name_col(cols: &[String]) -> Option<&str> {
    cols.iter()
        .find(|n| n.to_ascii_uppercase().ends_with("NAME") && !n.to_ascii_uppercase().contains("ONLINE"))
        .map(|n| n.as_str())
}

/// Čítač riadkov po NÁZVOCH stĺpcov (SELECT * + index podľa mena) —
/// schema-tolerantné, poradie stĺpcov sa nedomnieva.
struct RowReader {
    cols: Vec<String>,
}

impl RowReader {
    fn idx(&self, name: &str) -> Option<usize> {
        self.cols.iter().position(|c| c.eq_ignore_ascii_case(name))
    }
    fn text(&self, row: &rusqlite::Row<'_>, name: &str) -> Option<String> {
        let i = self.idx(name)?;
        // SQLite REAL/INTEGER v TEXT-čítači: rusqlite konvertuje; zlyhanie
        // konverzie = `None` a volajúci to nahlási menovitou chybou —
        // NIKDY to nie je tichý predvolený text.
        row.get::<_, Option<String>>(i).unwrap_or_default()
    }
    fn i64v(&self, row: &rusqlite::Row<'_>, name: &str) -> Option<i64> {
        let i = self.idx(name)?;
        row.get::<_, Option<i64>>(i).ok().flatten()
    }
    fn f64v(&self, row: &rusqlite::Row<'_>, name: &str) -> Option<f64> {
        let i = self.idx(name)?;
        row.get::<_, Option<f64>>(i).ok().flatten()
    }
}

/// **WI 516:** most medzi `rusqlite::Row` plánu a spoločným čítaním ID
/// transakcie (`finance_mmex_map::txn_id_of`). Plán si nedefinuje vlastné
/// pravidlo ani vlastnú koerciu — iba prispôsobí prepravcu riadka, aby
/// náhľad a plán volali tú istú funkciu (D-37).
struct PlanRow<'r, 'c> {
    rr: &'r RowReader,
    row: &'c rusqlite::Row<'c>,
}

impl SourceCells for PlanRow<'_, '_> {
    fn source_cols(&self) -> &[String] {
        &self.rr.cols
    }
    fn source_cell(&self, idx: usize) -> rusqlite::types::Value {
        self.row
            .get::<_, rusqlite::types::Value>(idx)
            .unwrap_or(rusqlite::types::Value::Null)
    }
}

/// WI 516: menovitá chyba chýbajúceho ID transakcie pre plán. Kód aj veta
/// prichádzajú zo spoločného miesta (`TxnIdError`), takže sa nemôžu
/// rozísť s tým, čo hlási náhľad.
fn plan_txn_id_error(e: TxnIdError) -> ImportError {
    ImportError::new(e.code(), format!("CHECKINGACCOUNT_V1: {}", e.reason()))
}

/// Otvorí `SELECT * FROM <table> ORDER BY <idcol>` a vráti stmt + čítač.
fn open_table<'c>(
    conn: &'c rusqlite::Connection,
    table: &str,
    idcol: &str,
) -> Result<(rusqlite::Statement<'c>, RowReader), ImportError> {
    let sql = format!("SELECT * FROM {table} ORDER BY \"{idcol}\"");
    let stmt = conn
        .prepare(&sql)
        .map_err(|e| ImportError::new("mmex_unreadable", format!("{table}: {e}")))?;
    let cols = stmt.column_names().map(|c| c.to_string()).collect();
    Ok((stmt, RowReader { cols }))
}

/// Most medzi slovníkom MMEX (doc 1019 §3.1, `account_type_name`) a
/// MyHood `ACCOUNT_TYPES` (`cash | checking | credit_card | loan |
/// term_deposit | investment | asset`, `accounts.rs:201`). MMEX `Term`
/// sa v MyHood menuje `term_deposit`; `shares` je v MyHood historický
/// typ a brána ho odmieta → menovitá chyba, nikdy tichá konverzia na
/// `investment` (WI 247: neznámy typ = hlasovať, neriešiť ticho).
fn myhood_account_type(canonical: &str) -> Result<&'static str, ImportError> {
    match canonical {
        "cash" => Ok("cash"),
        "checking" => Ok("checking"),
        "credit_card" => Ok("credit_card"),
        "loan" => Ok("loan"),
        "investment" => Ok("investment"),
        "asset" => Ok("asset"),
        "term" => Ok("term_deposit"),
        "shares" => Err(ImportError::new(
            "account_type_shares_unsupported",
            "MMEX `Shares` (historický akciový účet, doc 1019 §3.13) nie je MyHood typ účtu — import to mlčky nepremení na `investment`",
        )),
        other => Err(ImportError::new(
            "account_type_unknown",
            format!("typ {other:?} nie je v MyHood ACCOUNT_TYPES — tichý predvolený typ je zakázaný (WI 247)"),
        )),
    }
}

/// Miera zdroja pre `CURRENCYID`: `(ISO kód, desatinné miesta)`. Nezistená
/// mierka = menovitá chyba, nikdy tiché `2` (WI 222).
fn currency_of(
    currencies: &std::collections::BTreeMap<i64, (String, u32)>,
    cur_id: i64,
    what: &str,
) -> Result<(String, u32), ImportError> {
    currencies.get(&cur_id).cloned().ok_or_else(|| {
        ImportError::new(
            "mmex_currency_missing",
            format!("CURRENCYID={cur_id} nie je v CURRENCYFORMATS_V1 — mierku neviem určiť zo zdroja ({what}); tichá mierka 2 je zakázaná (WI 222)"),
        )
    })
}

fn read_currencies(
    conn: &rusqlite::Connection,
) -> Result<std::collections::BTreeMap<i64, (String, u32)>, ImportError> {
    let mut out = std::collections::BTreeMap::new();
    if !table_exists(conn, "CURRENCYFORMATS_V1") {
        return Ok(out);
    }
    let cols = col_names(conn, "CURRENCYFORMATS_V1");
    let idc = mmex_id_column(&cols, "CURRENCYFORMATS_V1").ok_or_else(|| {
        ImportError::new("mmex_unreadable", "CURRENCYFORMATS_V1 bez CURRENCYID")
    })?;
    let namec = pick_col(&cols, &["CURRENCYNAME"]).ok_or_else(|| {
        ImportError::new("mmex_unreadable", "CURRENCYFORMATS_V1 bez CURRENCYNAME")
    })?;
    let scalec = pick_col(&cols, &["SCALE"]).ok_or_else(|| {
        ImportError::new("mmex_unreadable", "CURRENCYFORMATS_V1 bez SCALE")
    })?;
    // **WI 369:** skutočné MMEX píše do `CURRENCYNAME` zobrazové meno
    // ("Euro", "US dollar") a ISO 4217 kód do `CURRENCY_SYMBOL`
    // (doc 1019 §3.7; exportová cesta ho tak číta a píše,
    // `finance_mmex_export.rs`). Importer doteraz vyžadoval ISO v
    // `CURRENCYNAME` — na MMEX-om vyrobených fixtúrach (WI 216) padal
    // menovito na každej mene (`mmex_currency_not_iso`), fungoval len na
    // scaffoldingoch s ISO v názve (poznamenané na karte WI 310).
    // Mierka aj naďalej len zo zdroja (WI 222), ISO hľadáme najprv v
    // symbolu, potom v názve (zpätne kompatibilné so scaffholdingmi);
    // ani jedno ISO = hlasná menovitá chyba, nikdy tichá domnienka.
    let symc = pick_col(&cols, &["CURRENCY_SYMBOL"]);
    let (mut stmt, rr) = open_table(conn, "CURRENCYFORMATS_V1", idc)?;
    let mut rows = stmt
        .query([])
        .map_err(|e| ImportError::new("mmex_unreadable", format!("CURRENCYFORMATS_V1: {e}")))?;
    while let Some(r) = rows
        .next()
        .map_err(|e| ImportError::new("mmex_unreadable", format!("CURRENCYFORMATS_V1: {e}")))?
    {
        let id = row_id_of(&PlanRow { rr: &rr, row: r }, "CURRENCYFORMATS_V1").unwrap_or(-1);
        let name = rr.text(r, namec).unwrap_or_default();
        let symbol = symc.and_then(|c| rr.text(r, c)).unwrap_or_default();
        let scale = rr.i64v(r, scalec).unwrap_or(0);
        let is_iso = |s: &str| s.len() == 3 && s.bytes().all(|c| c.is_ascii_uppercase());
        let sym = symbol.trim().to_uppercase();
        let code = if is_iso(&sym) {
            sym
        } else {
            name.trim().to_uppercase()
        };
        if !is_iso(&code) {
            return Err(ImportError::new(
                "mmex_currency_not_iso",
                format!(
                    "CURRENCYFORMATS_V1 id={id}: ani CURRENCY_SYMBOL {symbol:?}, ani CURRENCYNAME {name:?} nie je ISO 4217 kód — účet by nemal menovitú menu"
                ),
            ));
        }
        let decimals = decimals_from_scale(scale).ok_or_else(|| {
            ImportError::new(
                "mmex_scale_unreadable",
                format!("CURRENCYFORMATS_V1 id={id}: SCALE={scale} nie je čitateľná mierka (doc 1019 §3.7); tichá mierka 2 je zakázaná (WI 222)"),
            )
        })?;
        out.insert(id, (code, decimals));
    }
    Ok(out)
}

/// Dátum `YYYY-MM-DD` z MMEX dátumu (ISO alebo s časom) — beriem prvých 10
/// znakov, len ak sú dátum; inak menovitá chyba.
fn date10(raw: &str, what: &str) -> Result<String, ImportError> {
    let d: String = raw.chars().take(10).collect();
    let ok = d.len() == 10
        && d.as_bytes()[4] == b'-'
        && d.as_bytes()[7] == b'-'
        && d.bytes().enumerate().all(|(i, c)| match i {
            4 | 7 => c == b'-',
            _ => c.is_ascii_digit(),
        });
    if ok {
        Ok(d)
    } else {
        Err(ImportError::new(
            "mmex_date_unreadable",
            format!("{what}: dátum {raw:?} nie je YYYY-MM-DD"),
        ))
    }
}

/// **WI 389 MR1:** REAL (`CURRVALUE`) → **kanonický desatinný TEXT** kurzu.
/// **Bod 5 (#6783):** žiadne ďalšie zaokrúhlenie — kurz nie je suma,
/// nezaokrúhľuje sa na škálu meny (D-35: TEXT, nikdy REAL; round-trip
/// `rate_to_text`/`rate_from_text` je bez straty). Hodnota je to, čo zdroj
/// niesol: najkratšia round-trip reprezentácia f64 (Rust `{}` bez
/// exponentu), prenesená cez strict parser domény a von znova kanonická —
/// deformovaný payload tak padne hlasno, nie ticho. **Bod 4:**
/// nulový/záporný/non-finite kurz je menovitá chyba — tichá nula by v
/// reporte znamenala stratený prepočet.
fn rate_text_from_real(raw: f64, what: &str) -> Result<String, ImportError> {
    if !raw.is_finite() {
        return Err(ImportError::new(
            "mmex_rate_row_invalid",
            format!("{what}: CURRVALUE {raw} nie je konečné číslo"),
        ));
    }
    if raw <= 0.0 {
        return Err(ImportError::new(
            "mmex_rate_row_invalid",
            format!(
                "{what}: CURRVALUE {raw} — kurz musí byť kladný (nula/záporný kurz \
                 by v reporte znamenal tichú nulu; #6783 bod 4)"
            ),
        ));
    }
    let text = format!("{raw}");
    let parsed = finance_dom::rate_from_text(&text).map_err(|e| {
        ImportError::new(
            "mmex_rate_unparsable",
            format!("{what}: CURRVALUE {text:?} nie je kanonický desatinný text ({e})"),
        )
    })?;
    Ok(finance_dom::rate_to_text(parsed))
}

/// **WI 389 MR1:** delenie dvoch kanonických textov kurzov (prepočet cez
/// most, #6783 bod 6) — jediné zaokrúhlenie MR1 mimo prenosu: Decimálové
/// delenie domény (half-away-from-zero do 28 miest, D-35). Pretečenie je
/// menovitá chyba, nie Infinity/panic.
fn divide_rate_texts(num: &str, den: &str, what: &str) -> Result<String, ImportError> {
    let n = finance_dom::rate_from_text(num).map_err(|e| {
        ImportError::new(
            "mmex_rate_unparsable",
            format!("{what}: čitateľ {num:?} nie je kanonický text ({e})"),
        )
    })?;
    let d = finance_dom::rate_from_text(den).map_err(|e| {
        ImportError::new(
            "mmex_rate_unparsable",
            format!("{what}: menovateľ {den:?} nie je kanonický text ({e})"),
        )
    })?;
    match n.checked_div(d) {
        Some(r) => Ok(finance_dom::rate_to_text(r)),
        None => Err(ImportError::new(
            "book_rate_overflow",
            format!("{what}: prepočet cez mostný kurz pretiekol Decimal"),
        )),
    }
}

/// Postaví plán importu POUHÝM čítaním zdroja (read-only). Nepoužíva
/// úložňu — preto je to aj suchý chod náhľadu (karta a).
///
/// **WI 389 MR1:** `book_base` je base mena **knihy** (`fin_book.currency`,
/// kód z nastavení knihy) — per-knihové kurzy z `CURRENCYHISTORY_V1` sa
/// plannerujú v base mene knihy (#6783 bod 6): base súboru
/// (`INFOTABLE_V1.BASECURRENCYID`) sa porovná s `book_base`; rovnaký →
/// kurz ako ho MMEX niesol (`CURZIK/base`, #6783 bod 3), odlišný →
/// prepočet cez mostný kurz knihy z toho istého súboru a dátumu, chýbajúci
/// most = hlasná chyba (nikdy tichá 1.0, #6783 bod 4).
pub fn build_plan(
    file: &MmbFile,
    book_id: &str,
    batch: &str,
    book_base: &str,
) -> Result<ImportPlan, ImportError> {
    let conn = file.connection();

    // --- meny zdroja (mierka VŽDY zo zdroja, nikdy tiché 2) --------------
    let currencies = read_currencies(conn)?;

    // --- WI 389 MR1: per-knihové kurzy z CURRENCYHISTORY_V1 ----------------
    // **Rozhodnutie director-a #6783 (pevné body 1, 3, 4, 5, 6).** Kurzy sú
    // obsah knihy a píšu sa IBA operáciami `book_rate_upsert` (bod 1) —
    // žiadný priamy INSERT do `fin_book_rate_history`.
    //
    // **Smer páru + CURRUPDTYPE — overené black-box (bod 3, D-104):**
    // MMEX 1.9.4 fixtúra `full_v19.mmb` (BASECURRENCYID=2=EUR) nesie
    // `CURRVALUE` tak, že najnovšia hodnota sa rovná `BASECONVRATE`
    // meny (USD 0.85, CZK 0.041, BTC 80000) a manuál MMEX
    // (moneymanagerex.org/moneymanagerex/en_US) popisuje BASECONVRATE ako
    // „Conversion to Base Rate". Realitou 2025 sedí čítanie „1 jednotka
    // meny = CURRVALUE jednotiek base meny" (1 CZK ≈ 0.0397–0.041 EUR ⇒
    // EUR/CZK ≈ 24–25; 1 USD ≈ 0.85–0.96 EUR ⇒ EUR/USD ≈ 1.04–1.18;
    // 1 BTC ≈ 80 000–90 000 EUR). Opisný zámený smer (1 EUR = 0.041 CZK,
    // 1 EUR = 80 000 BTC) je absurdný — preto `pair = KURZ/base` a kurz je
    // počet jednotiek base na 1 jednotku kurzu (`CurrencyPair` from→to).
    // Zdroj MMEX čítaný nebol (D-104).
    //
    // `CURRUPDTYPE` (spôsob aktualizácie kurzu) oficiálne dokumenty MMEX
    // nepublikujú (doc 1019 §3.8 „⚠ overiť kódy"; fixtura má všade 2) a
    // schéma schválená directorom (#6783) stĺpec preň nemá — import preto
    // kód nefiltruje ani ho háda: hodnotu kurzu určuje `CURRVALUE` bez
    // ohľadu na kód aktualizácie (D-64: žiadna tichá domnienka).
    let mut rate_ops: Vec<OpSpec> = Vec::new();
    let mut rate_not_imported: Vec<(&'static str, usize)> = Vec::new();
    if count_rows(conn, "CURRENCYHISTORY_V1") > 0 {
        // Base súboru (INFOTABLE_V1 `BASECURRENCYID`, doc 1019 §3.7/§3.8) —
        // schema-agnostický čítač je ten istý ako náhľad (D-37).
        let info = crate::modules::finance_mmex_map::read_infotable(conn);
        let base_raw = info
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("BASECURRENCYID"))
            .map(|(_, v)| v.trim().to_string());
        let Some(base_raw) = base_raw else {
            return Err(ImportError::new(
                "mmex_base_currency_missing",
                "CURRENCYHISTORY_V1 obsahuje kurzy, ale INFOTABLE_V1 nemá \
                 BASECURRENCYID — base súboru nie je známy; tichý predpoklad \
                 base je zakázaný (#6783 body 3/6)",
            ));
        };
        let base_id: i64 = base_raw.parse().map_err(|_| ImportError::new(
            "mmex_base_currency_missing",
            format!(
                "INFOTABLE_V1.BASECURRENCYID {base_raw:?} nie je číslo — base \
                 súboru nie je známy (#6783 bod 6)"
            ),
        ))?;
        if base_id < 0 {
            return Err(ImportError::new(
                "mmex_base_currency_missing",
                format!(
                    "INFOTABLE_V1.BASECURRENCYID = {base_id} — nevyplnené (doc 1019 \
                     §3: -1 = nevyplnené), hoci súbor kurzy obsahuje (#6783 bod 6)"
                ),
            ));
        }
        let (file_base_code, _) =
            currency_of(&currencies, base_id, "base meny súboru (BASECURRENCYID)")?;

        // Riadky histórie — mená stĺpcov zo schémy (schema-tolerantné,
        // poradie sa nedomnieva); poradie deterministické (CURRHISTID).
        let cols = col_names(conn, "CURRENCYHISTORY_V1");
        let idc = pick_col(&cols, &["CURRHISTID"]).ok_or_else(|| {
            ImportError::new("mmex_unreadable", "CURRENCYHISTORY_V1 bez stĺpca CURRHISTID")
        })?;
        let curc = pick_col(&cols, &["CURRENCYID"]).ok_or_else(|| {
            ImportError::new("mmex_unreadable", "CURRENCYHISTORY_V1 bez stĺpca CURRENCYID")
        })?;
        let datec = pick_col(&cols, &["CURRDATE"]).ok_or_else(|| {
            ImportError::new("mmex_unreadable", "CURRENCYHISTORY_V1 bez stĺpca CURRDATE")
        })?;
        let valc = pick_col(&cols, &["CURRVALUE"]).ok_or_else(|| {
            ImportError::new("mmex_unreadable", "CURRENCYHISTORY_V1 bez stĺpca CURRVALUE")
        })?;
        struct RateRow {
            hist_id: i64,
            cur_id: i64,
            date: String,
            value: f64,
        }
        let mut rows: Vec<RateRow> = Vec::new();
        {
            let (mut stmt, rr) = open_table(conn, "CURRENCYHISTORY_V1", idc)?;
            let mut rrows = stmt
                .query([])
                .map_err(|_| ImportError::new("mmex_unreadable", "CURRENCYHISTORY_V1"))?;
            while let Some(r) = rrows
                .next()
                .map_err(|_| ImportError::new("mmex_unreadable", "CURRENCYHISTORY_V1"))?
            {
                let hist_id = rr.i64v(r, idc).unwrap_or(-1);
                let what = format!("CURRENCYHISTORY_V1 CURRHISTID={hist_id}");
                let cur_id = rr.i64v(r, curc).ok_or_else(|| {
                    ImportError::new(
                        "mmex_rate_row_invalid",
                        format!("{what}: chýba CURRENCYID — import to neticho preskočí"),
                    )
                })?;
                let date = date10(&rr.text(r, datec).unwrap_or_default(), &what)?;
                let value = rr.f64v(r, valc).ok_or_else(|| {
                    ImportError::new(
                        "mmex_rate_row_invalid",
                        format!("{what}: chýba CURRVALUE — import to neticho preskočí"),
                    )
                })?;
                rows.push(RateRow { hist_id, cur_id, date, value });
            }
        }

        // **Bod 6:** base súboru ≠ base knihy → prepočet cez mostný kurz z
        // importu (riadok base knihy v tom istom súbore, ten istý dátum),
        // inak hlasná chyba. Rovnaký base → kurz ako ho MMEX niesol.
        let direct = file_base_code.eq_ignore_ascii_case(book_base);
        let bridge_cur_id: Option<i64> = if direct {
            None
        } else {
            Some(
                currencies
                    .iter()
                    .find(|(_, (code, _))| code.eq_ignore_ascii_case(book_base))
                    .map(|(id, _)| *id)
                    .ok_or_else(|| {
                        ImportError::new(
                            "book_rate_base_mismatch",
                            format!(
                                "base súboru ({file_base_code}) ≠ base knihy ({book_base}) \
                                 a {book_base} nie je v CURRENCYFORMATS_V1 — prepočítať sa \
                                 niet čím; tichý kurz je zakázaný (#6783 bod 6)"
                            ),
                        )
                    })?,
            )
        };
        // Mostné hodnoty per dátum (len prepočítavaná cesta): base knihy
        // sama = „1 base knihy = X base súboru", kurz K→base knihy je
        // teda K→base_súboru ÷ X (Decimal delenie, jediné zaokrúhlenie —
        // bod 5).
        let mut bridge: Vec<(String, String)> = Vec::new();
        if let Some(bid) = bridge_cur_id {
            for row in rows.iter().filter(|r| r.cur_id == bid) {
                let what = format!("CURRENCYHISTORY_V1 CURRHISTID={}", row.hist_id);
                let value = rate_text_from_real(row.value, &what)?;
                bridge.push((row.date.clone(), value));
            }
        }
        let mut base_self_skipped = 0usize;
        for row in &rows {
            let what = format!("CURRENCYHISTORY_V1 CURRHISTID={}", row.hist_id);
            if row.cur_id == base_id {
                // Base→base riadok je modelová chyba (CurrencyPair odmieta
                // rovnakú menu; MMEX ho nevyrába). Ak sa objaví, súbor si
                // protirečí — hlasná chyba, nie tichý skip (#6783 bod 3).
                return Err(ImportError::new(
                    "mmex_rate_self_pair",
                    format!(
                        "{what}: CURRENCYID je base mena súboru — kurz base meny \
                         na seba je modelová chyba (#6783 bod 3)"
                    ),
                ));
            }
            let (cur_code, _) = currency_of(&currencies, row.cur_id, &format!("riadok kurzu {what}"))?;
            let value_text = rate_text_from_real(row.value, &what)?;
            let rate_text = if direct {
                value_text
            } else {
                if Some(row.cur_id) == bridge_cur_id {
                    // Mostný riadok (base knihy v súbore): jeho kurz voči
                    // base knihy je self-pair (1.0) — modelová chyba, do
                    // reportu ako neimportovaný počet (nie ticho).
                    base_self_skipped += 1;
                    continue;
                }
                let bridge_text = bridge
                    .iter()
                    .find(|(d, _)| *d == row.date)
                    .map(|(_, v)| v.clone())
                    .ok_or_else(|| {
                        ImportError::new(
                            "book_rate_bridge_missing",
                            format!(
                                "{what}: base súboru ({file_base_code}) ≠ base knihy \
                                 ({book_base}); dátum {} nemá v súbore mostný kurz pre \
                                 {book_base} — prepočet nie je možný, tichá 1.0 je \
                                 zakázaná (#6783 body 4/6)",
                                row.date
                            ),
                        )
                    })?;
                divide_rate_texts(&value_text, &bridge_text, &what)?
            };
            let pair = format!("{cur_code}/{book_base}");
            let rate_id = super::book_rates::rate_row_id(book_id, &pair, &row.date, "mmex");
            rate_ops.push(OpSpec {
                op_type: "book_rate_upsert",
                data: json!({
                    "rate_id": rate_id,
                    "pair": pair,
                    "date": row.date,
                    "rate": rate_text,
                    "source": "mmex",
                }),
            });
        }
        if base_self_skipped > 0 {
            rate_not_imported.push(("CURRENCYHISTORY_V1_base_self", base_self_skipped));
        }
    }

    // --- kategórie: legacy SUBCATEGORY_V1 alebo PARENTID (WI 241) --------
    let mut cat_ops: Vec<OpSpec> = Vec::new();
    let mut cat_trash: Vec<OpSpec> = Vec::new();
    let mut n_cats = 0usize;
    // **WI 348:** množiny importovaných kategóriových id per ID priestor —
    // rozpočtová položka musí referencovať kategóriu, ktorú import reálne
    // zapíše (inak menovité varovanie, nie visiaci op; D-37: ten istý
    // rozhodujúci model `has_legacy` ako transakcie)
    let mut cat_root_ids: std::collections::BTreeSet<i64> = std::collections::BTreeSet::new();
    let mut cat_sub_ids: std::collections::BTreeSet<i64> = std::collections::BTreeSet::new();
    let cat_cols = col_names(conn, "CATEGORY_V1");
    let has_parentid = cat_cols.iter().any(|c| c.eq_ignore_ascii_case("PARENTID"));
    let has_legacy = table_exists(conn, "SUBCATEGORY_V1");
    if has_parentid && has_legacy {
        return Err(ImportError::new(
            "category_model_ambiguous",
            "zdroj nesúčasne CATEGORY_V1.PARENTID aj SUBCATEGORY_V1 — model kategórií je nejednoznačný (WI 241), import to ticho nevyberie",
        ));
    }
    if table_exists(conn, "CATEGORY_V1") {
        let idc = mmex_id_column(&cat_cols, "CATEGORY_V1").ok_or_else(|| {
            ImportError::new("mmex_unreadable", "CATEGORY_V1 bez ID stĺpca (CATEGORYID/CATEGID)")
        })?;
        let namec = name_col(&cat_cols).ok_or_else(|| {
            ImportError::new("mmex_unreadable", "CATEGORY_V1 bez názvového stĺpca (*NAME)")
        })?;
        let (mut stmt, rr) = open_table(conn, "CATEGORY_V1", idc)?;
        let mut rows = stmt
            .query([])
            .map_err(|_| ImportError::new("mmex_unreadable", "CATEGORY_V1"))?;
        while let Some(r) = rows.next().map_err(|_| ImportError::new("mmex_unreadable", "CATEGORY_V1"))? {
            let id = row_id_of(&PlanRow { rr: &rr, row: r }, "CATEGORY_V1").unwrap_or(-1);
            let name = rr.text(r, namec).unwrap_or_default();
            let parent = rr.i64v(r, "PARENTID").filter(|p| *p > 0);
            let deleted = rr.text(r, "DELETEDTIME").filter(|d| !d.trim().is_empty());
            if id <= 0 || name.trim().is_empty() {
                return Err(ImportError::new(
                    "mmex_category_row_invalid",
                    format!("CATEGORY_V1 id={id}: prázdne meno/neplatné id — import to neticho nevynechá"),
                ));
            }
            let cid = derived_uuid(book_id, "fin_category", id);
            cat_root_ids.insert(id);
            let parent_json = match parent {
                Some(p) => json!(derived_uuid(book_id, "fin_category", p)),
                None => Value::Null,
            };
            cat_ops.push(OpSpec {
                op_type: "category_create",
                data: json!({
                    "category_id": cid,
                    "name": name,
                    // MMEX má JEDNOMODEROVÝ strom kategórií; MyHood vyžaduje
                    // `kind`. Rozhodnutie rezu: import mapuje strom ako
                    // `expense` (otvorená položka MR — income strom potrebuje
                    // rozhodnutie, nie tichú domnienku).
                    "kind": "expense",
                    "parent_id": parent_json,
                }),
            });
            n_cats += 1;
            if deleted.is_some() {
                cat_trash.push(OpSpec {
                    op_type: "category_trash",
                    data: json!({ "category_id": cid }),
                });
            }
        }
    }
    if has_legacy {
        // korene (CATEGORY_V1) už vyššie; podradené idú za nimi (rovnaký
        // otec existuje v rovnakej transakcii skôr, než brána hľadá rodiča)
        let sub_cols = col_names(conn, "SUBCATEGORY_V1");
        let idc = mmex_id_column(&sub_cols, "SUBCATEGORY_V1").ok_or_else(|| {
            ImportError::new("mmex_unreadable", "SUBCATEGORY_V1 bez ID stĺpca (SUBCATEGID/SUBCATID/SUBID)")
        })?;
        let namec = name_col(&sub_cols).ok_or_else(|| {
            ImportError::new("mmex_unreadable", "SUBCATEGORY_V1 bez názvového stĺpca (*NAME)")
        })?;
        let catc = pick_col(&sub_cols, &["CATID", "CATEGID"]).ok_or_else(|| {
            ImportError::new("mmex_unreadable", "SUBCATEGORY_V1 bez stĺpca rodiča (CATID/CATEGID)")
        })?;
        let (mut stmt, rr) = open_table(conn, "SUBCATEGORY_V1", idc)?;
        let mut rows = stmt
            .query([])
            .map_err(|_| ImportError::new("mmex_unreadable", "SUBCATEGORY_V1"))?;
        while let Some(r) = rows.next().map_err(|_| ImportError::new("mmex_unreadable", "SUBCATEGORY_V1"))? {
            let id = row_id_of(&PlanRow { rr: &rr, row: r }, "SUBCATEGORY_V1").unwrap_or(-1);
            let name = rr.text(r, namec).unwrap_or_default();
            let cat = rr.i64v(r, catc).unwrap_or(-1);
            let deleted = rr.text(r, "DELETEDTIME").filter(|d| !d.trim().is_empty());
            if id <= 0 || name.trim().is_empty() || cat <= 0 {
                return Err(ImportError::new(
                    "mmex_category_row_invalid",
                    format!("SUBCATEGORY_V1 id={id}: chýba meno/rodič — import to neticho nevynechá"),
                ));
            }
            // **WI 369:** legacy `SUBCATEGORY_V1` má **vlastné ID priestor** —
            // `SUBCATEGID` sa prekrýva s `CATEGID` koreňov (v `legacy_v1.5.mmb`
            // zrazili UUID koreňa 1..16 a podradené 1..16 → 16 operácií sa
            // idempotenčný marker javil ako „už aplikované“ a podkategórie
            // zmizli ticho). Druhý argument derivácie je preto odlišný od
            // koreňov; transakcie a splity derivujú tú istú cestu (nižšie).
            let cid = derived_uuid(book_id, "fin_category_sub", id);
            cat_sub_ids.insert(id);
            cat_ops.push(OpSpec {
                op_type: "category_create",
                data: json!({
                    "category_id": cid,
                    "name": name,
                    "kind": "expense",
                    "parent_id": derived_uuid(book_id, "fin_category", cat),
                }),
            });
            n_cats += 1;
            if deleted.is_some() {
                cat_trash.push(OpSpec {
                    op_type: "category_trash",
                    data: json!({ "category_id": cid }),
                });
            }
        }
    }

    // --- príjemcovia: strom sa sploští (payee_create nemá parent) --------
    let mut payee_ops: Vec<OpSpec> = Vec::new();
    let mut payee_trash: Vec<OpSpec> = Vec::new();
    let mut n_payees = 0usize;
    if table_exists(conn, "PAYEE_V1") {
        let pcols = col_names(conn, "PAYEE_V1");
        let idc = mmex_id_column(&pcols, "PAYEE_V1").ok_or_else(|| {
            ImportError::new("mmex_unreadable", "PAYEE_V1 bez PAYEEID")
        })?;
        let namec = name_col(&pcols).ok_or_else(|| {
            ImportError::new("mmex_unreadable", "PAYEE_V1 bez názvového stĺpca (*NAME)")
        })?;
        let (mut stmt, rr) = open_table(conn, "PAYEE_V1", idc)?;
        let mut rows = stmt
            .query([])
            .map_err(|_| ImportError::new("mmex_unreadable", "PAYEE_V1"))?;
        while let Some(r) = rows.next().map_err(|_| ImportError::new("mmex_unreadable", "PAYEE_V1"))? {
            let id = row_id_of(&PlanRow { rr: &rr, row: r }, "PAYEE_V1").unwrap_or(-1);
            let name = rr.text(r, namec).unwrap_or_default();
            let deleted = rr.text(r, "DELETEDTIME").filter(|d| !d.trim().is_empty());
            if id <= 0 || name.trim().is_empty() {
                return Err(ImportError::new(
                    "mmex_payee_row_invalid",
                    format!("PAYEE_V1 id={id}: prázdne meno/neplatné id — import to neticho nevynechá"),
                ));
            }
            let pid = derived_uuid(book_id, "fin_payee", id);
            payee_ops.push(OpSpec {
                op_type: "payee_create",
                data: json!({ "payee_id": pid, "name": name }),
            });
            n_payees += 1;
            if deleted.is_some() {
                payee_trash.push(OpSpec {
                    op_type: "payee_trash",
                    data: json!({ "payee_id": pid }),
                });
            }
        }
    }

    // --- účty -------------------------------------------------------------
    let mut acct_ops: Vec<OpSpec> = Vec::new();
    let mut acct_trash: Vec<OpSpec> = Vec::new();
    let mut n_accts = 0usize;
    // id zdroja → (uuid, desatinné miesta meny účtu, ISO kód meny) —
    // potrebujú transakcie a **WI 258** invariant splitov (menovitý kód)
    let mut acct_map: std::collections::BTreeMap<i64, (String, u32, String)> =
        std::collections::BTreeMap::new();
    if table_exists(conn, "ACCOUNTLIST_V1") {
        let acols = col_names(conn, "ACCOUNTLIST_V1");
        let idc = mmex_id_column(&acols, "ACCOUNTLIST_V1").ok_or_else(|| {
            ImportError::new("mmex_unreadable", "ACCOUNTLIST_V1 bez ACCOUNTID")
        })?;
        let namec = name_col(&acols).ok_or_else(|| {
            ImportError::new("mmex_unreadable", "ACCOUNTLIST_V1 bez názvového stĺpca (*NAME)")
        })?;
        let (mut stmt, rr) = open_table(conn, "ACCOUNTLIST_V1", idc)?;
        let mut rows = stmt
            .query([])
            .map_err(|_| ImportError::new("mmex_unreadable", "ACCOUNTLIST_V1"))?;
        while let Some(r) = rows.next().map_err(|_| ImportError::new("mmex_unreadable", "ACCOUNTLIST_V1"))? {
            let id = row_id_of(&PlanRow { rr: &rr, row: r }, "ACCOUNTLIST_V1").unwrap_or(-1);
            let name = rr.text(r, namec).unwrap_or_default();
            let atype = rr.text(r, "ACCOUNTTYPE").unwrap_or_default();
            let status = rr.text(r, "STATUS").unwrap_or_default();
            let initialbal = rr.f64v(r, "INITIALBAL");
            let cur_id = rr.i64v(r, "CURRENCYID").unwrap_or(-1);
            let deleted = rr.text(r, "DELETEDTIME").filter(|d| !d.trim().is_empty());
            if id <= 0 || name.trim().is_empty() {
                return Err(ImportError::new(
                    "mmex_account_row_invalid",
                    format!("ACCOUNTLIST_V1 id={id}: prázdne meno/neplatné id"),
                ));
            }
            let mmex_type = account_type_name(&atype).ok_or_else(|| {
                ImportError::new(
                    "account_type_unknown",
                    format!("ACCOUNTLIST_V1 id={id}: ACCOUNTTYPE {atype:?} nie je v slovníku (doc 1019 §3.1) — tichý predvolený typ je zakázaný (WI 247)"),
                )
            })?;
            let type_name = myhood_account_type(mmex_type).map_err(|e| {
                ImportError::new(e.code, format!("ACCOUNTLIST_V1 id={id}: {}", e.detail))
            })?;
            // Closed účet nemá v MyHood projekcii samostatný stav —
            // `trashed_on` je kôš (DELETEDTIME), nie stav. Uzol preto
            // STATUS len validuje (neznámy = menovitá chyba) a hodnotu
            // vedome nepoužíva; uzatvorenie účtu je otvorená položka MR.
            account_status_name(&status).ok_or_else(|| {
                ImportError::new(
                    "account_status_unknown",
                    format!("ACCOUNTLIST_V1 id={id}: STATUS {status:?} nie je Open/Closed — tichý predvolený stav je zakázaný (WI 247)"),
                )
            })?;
            let (code, decimals) = currency_of(&currencies, cur_id, "účet")?;
            let initial_minor = match initialbal {
                None => 0i64, // NULL = nevyplnené → 0 (nie prevod, nie domnienka)
                Some(raw) => {
                    let (minor, _delta) = to_minor_units(raw, decimals).ok_or_else(|| {
                        ImportError::new(
                            "mmex_amount_unreadable",
                            format!("ACCOUNTLIST_V1 id={id}: INITIALBAL {raw} sa nedá previesť na minor units (mierka {decimals} zo zdroja) — nikdy tiché 2 (WI 222)"),
                        )
                    })?;
                    minor
                }
            };
            let aid = derived_uuid(book_id, "fin_account", id);
            acct_map.insert(id, (aid.clone(), decimals, code.clone()));
            acct_ops.push(OpSpec {
                op_type: "account_create",
                data: json!({
                    "account_id": aid,
                    "name": name,
                    "type": type_name,
                    "currency": code,
                    "currency_scale": decimals,
                    "initial_balance": decimal_from_minor(initial_minor, decimals),
                }),
            });
            n_accts += 1;
            if let Some(d) = deleted {
                let trashed = date10(&d, "ACCOUNTLIST_V1 DELETEDTIME")?;
                acct_trash.push(OpSpec {
                    op_type: "account_trash",
                    data: json!({ "account_id": aid, "trashed_on": trashed }),
                });
            }
        }
    }

    // --- transakcie -------------------------------------------------------
    let mut txn_ops: Vec<OpSpec> = Vec::new();
    let mut txn_trash: Vec<OpSpec> = Vec::new();
    let mut n_txns = 0usize;
    // **WI 258:** surová `TRANSAMOUNT` (pred podpisom) v minor units +
    // mena účtu per `TRANSID` — vstup invariantu `SUM(split) == header`
    let mut header_minor: std::collections::BTreeMap<i64, (i64, String, u32)> =
        std::collections::BTreeMap::new();
    // **WI 263 (F19e-3):** znamienko hlavičky per TRANSID — split dedí
    // mierku **aj znamienko** transakcie (op `amount` = sign * raw_minor,
    // takže aj `SUM(splits) == amount` drží v znamienku)
    let mut sign_by_id: std::collections::BTreeMap<i64, i64> =
        std::collections::BTreeMap::new();
    let mut transfer_ids: std::collections::BTreeSet<i64> = std::collections::BTreeSet::new();
    if table_exists(conn, "CHECKINGACCOUNT_V1") {
        let tcols = col_names(conn, "CHECKINGACCOUNT_V1");
        // WI 516: názov stĺpca ID transakcie určuje tá istá definícia
        // pravidla ako v náhľade (D-37) — nie lokálna kópia `pick_col`.
        // Chýbajúci `TRANSID` je menovitá chyba, nie fallback na pozíciu.
        let idc = match txn_id_column(&tcols) {
            Some(c) => c,
            None => return Err(plan_txn_id_error(TxnIdError::ColumnMissing)),
        };
        let (mut stmt, rr) = open_table(conn, "CHECKINGACCOUNT_V1", idc)?;
        let mut rows = stmt
            .query([])
            .map_err(|_| ImportError::new("mmex_unreadable", "CHECKINGACCOUNT_V1"))?;
        while let Some(r) = rows.next().map_err(|_| ImportError::new("mmex_unreadable", "CHECKINGACCOUNT_V1"))? {
            // WI 516: ID transakcie číta SPOLOČNÁ funkcia (náhľad volá
            // tú istú), nie druhé čítanie tej istej hodnoty. Chýbajúce ID
            // je menovitá chyba, nie `-1` strčené do `mmex_txn_row_invalid`.
            let id = txn_id_of(&PlanRow { rr: &rr, row: r }).map_err(plan_txn_id_error)?;
            let account = rr.i64v(r, "ACCOUNTID").unwrap_or(-1);
            let payee = rr.i64v(r, "PAYEEID").unwrap_or(-1);
            let code = rr.text(r, "TRANSCODE").unwrap_or_default();
            let amount = rr.f64v(r, "TRANSAMOUNT");
            let categ = rr.i64v(r, "CATEGID").unwrap_or(-1);
            let tdate = rr.text(r, "TRANSDATE").unwrap_or_default();
            let to_account = rr.i64v(r, "TOACCOUNTID");
            let to_amount = rr.f64v(r, "TOTRANSAMOUNT");
            let subcateg = rr.i64v(r, "SUBCATEGID").unwrap_or(-1);
            let status = rr.text(r, "STATUS").unwrap_or_default();
            let note = rr.text(r, "NOTES");
            let deleted = rr.text(r, "DELETEDTIME").filter(|d| !d.trim().is_empty());

            if id <= 0 {
                return Err(ImportError::new(
                    "mmex_txn_row_invalid",
                    format!("CHECKINGACCOUNT_V1 id={id}: neplatné TRANSID"),
                ));
            }
            let date = date10(&tdate, &format!("CHECKINGACCOUNT_V1 id={id} TRANSDATE"))?;
            let status_name = match status.as_str() {
                "" => "unreconciled",
                "R" => "reconciled",
                "V" => "void",
                "F" => "followup",
                "D" => "duplicate",
                other => {
                    return Err(ImportError::new(
                        "mmex_status_unknown",
                        format!("CHECKINGACCOUNT_V1 id={id}: STATUS {other:?} nie je \"\"/R/V/F/D (doc 1019 §3.2) — tichý predvolený stav je zakázaný"),
                    ))
                }
            };
            let cat_id = if subcateg > 0 {
                if has_legacy {
                    // legacy model: `SUBCATEGID` žije v priestore
                    // `SUBCATEGORY_V1` (zhodné derivovanie s kategóriami
                    // vyššie, WI 369)
                    json!(derived_uuid(book_id, "fin_category_sub", subcateg))
                } else {
                    // PARENTID model: `SUBCATEGID` (ak stĺpec existuje)
                    // ukazuje na riadok `CATEGORY_V1` — ten istý priestor
                    // ako korene (WI 263 scaffholding)
                    json!(derived_uuid(book_id, "fin_category", subcateg))
                }
            } else if categ > 0 {
                json!(derived_uuid(book_id, "fin_category", categ))
            } else {
                Value::Null
            };
            let payee_id = if payee > 0 {
                json!(derived_uuid(book_id, "fin_payee", payee))
            } else {
                Value::Null // -1 nevyplnené; 0 = split-payee (detail splitu nie je v rozsahu)
            };
            let note_text: String = note.unwrap_or_default();
            let (from_uuid, from_dec, from_code) = acct_map.get(&account).cloned().ok_or_else(|| {
                ImportError::new(
                    "mmex_dangling_ref",
                    format!("CHECKINGACCOUNT_V1 id={id}: ACCOUNTID={account} nie je v ACCOUNTLIST_V1 — prasknutá referencia, import to neticho nevynechá"),
                )
            })?;
            let raw = amount.ok_or_else(|| {
                ImportError::new(
                    "mmex_amount_unreadable",
                    format!("CHECKINGACCOUNT_V1 id={id}: TRANSAMOUNT NULL — suma chýba"),
                )
            })?;
            // **WI 258:** surová suma hlavičky v minor units (pred
            // podpisom) + menovitá miera účtu — invariant splitov
            let (raw_minor, _) = to_minor_units(raw, from_dec).ok_or_else(|| {
                ImportError::new("mmex_amount_overflow", format!("CHECKINGACCOUNT_V1 id={id}: TRANSAMOUNT {raw} mimo rozsahu i64 (mierka {from_dec})"))
            })?;
            header_minor.insert(id, (raw_minor, from_code.clone(), from_dec));

            if code == "Transfer" {
                transfer_ids.insert(id);
                let to_acc = to_account.filter(|t| *t > 0).ok_or_else(|| {
                    ImportError::new(
                        "transfer_leg_incomplete",
                        format!("CHECKINGACCOUNT_V1 id={id}: Transfer bez TOACCOUNTID — druhá noha chýba (WI 248)"),
                    )
                })?;
                let (to_uuid, to_dec, _to_code) = acct_map.get(&to_acc).cloned().ok_or_else(|| {
                    ImportError::new(
                        "mmex_dangling_ref",
                        format!("CHECKINGACCOUNT_V1 id={id}: TOACCOUNTID={to_acc} nie je v ACCOUNTLIST_V1"),
                    )
                })?;
                let to_raw = to_amount.ok_or_else(|| {
                    ImportError::new(
                        "transfer_toamount_scale_missing",
                        format!("CHECKINGACCOUNT_V1 id={id}: TOTRANSAMOUNT NULL — cieľová noha bez sumy v svojej mere (WI 248 e); tichý prepis je zakázaný"),
                    )
                })?;
                let from_minor = raw_minor; // už prevedené vyššie (tá istá miera)
                let (to_minor, _) = to_minor_units(to_raw, to_dec).ok_or_else(|| {
                    ImportError::new("mmex_amount_overflow", format!("CHECKINGACCOUNT_V1 id={id}: TOTRANSAMOUNT {to_raw} mimo rozsahu i64 (mierka {to_dec})"))
                })?;
                let tx_from = derived_uuid(book_id, "fin_tx_from", id);
                let tx_to = derived_uuid(book_id, "fin_tx_to", id);
                // **WI 263 (F19e-3, M2 #3243):** väzba nôh — dva riadky
                // `fin_transfer_link` na pár. Väzbu nesie **druhý** leg
                // (`tx_to`), ktorý sa v pláne aplikuje až po prvom, takže
                // brána vidí existovať obe nohy. `link_id` = deterministické
                // UUIDv5 zo ZORADENÉHO páru {min,max} (idempencia). PK
                // `(book_id, tx_id)` zakazuje dvojité viazanie v oboch
                // slotoch; brána dáva hlasný menovitý kód pred ním.
                let link = super::transfer_link::link_id(book_id, &tx_from, &tx_to);
                txn_ops.push(OpSpec {
                    op_type: "txn_create",
                    data: json!({
                        "tx_id": tx_from.clone(),
                        "account_id": from_uuid,
                        "date": date.clone(),
                        "amount": decimal_from_minor(-from_minor, from_dec),
                        "category_id": cat_id,
                        "payee_id": payee_id,
                        "note": note_text.clone(),
                        "status": status_name,
                    }),
                });
                txn_ops.push(OpSpec {
                    op_type: "txn_create",
                    data: json!({
                        "tx_id": tx_to.clone(),
                        "account_id": to_uuid,
                        "date": date.clone(),
                        "amount": decimal_from_minor(to_minor, to_dec),
                        "category_id": Value::Null,
                        "payee_id": Value::Null,
                        "note": note_text.clone(),
                        "status": status_name,
                        "transfer_link": {
                            "link_id": link,
                            "other_tx_id": tx_from.clone(),
                        },
                    }),
                });
                n_txns += 2;
                if let Some(d) = deleted {
                    let trashed = date10(&d, "CHECKINGACCOUNT_V1 DELETEDTIME")?;
                    for t in [tx_from, tx_to] {
                        txn_trash.push(OpSpec {
                            op_type: "txn_delete",
                            data: json!({ "tx_id": t, "trashed_on": trashed.clone() }),
                        });
                    }
                }
            } else {
                let sign: i64 = match code.as_str() {
                    "Withdrawal" => -1,
                    "Deposit" => 1,
                    other => {
                        return Err(ImportError::new(
                            "mmex_transcode_unknown",
                            format!("CHECKINGACCOUNT_V1 id={id}: TRANSCODE {other:?} nie je Withdrawal/Deposit/Transfer — tichá domnienka o smere peňazí je zakázaná"),
                        ))
                    }
                };
                let minor = raw_minor; // už prevedené vyššie (tá istá miera)
                sign_by_id.insert(id, sign);
                let tx = derived_uuid(book_id, "fin_tx", id);
                txn_ops.push(OpSpec {
                    op_type: "txn_create",
                    data: json!({
                        "tx_id": tx.clone(),
                        "account_id": from_uuid,
                        "date": date,
                        "amount": decimal_from_minor(sign * minor, from_dec),
                        "category_id": cat_id,
                        "payee_id": payee_id,
                        "note": note_text,
                        "status": status_name,
                    }),
                });
                n_txns += 1;
                if let Some(d) = deleted {
                    let trashed = date10(&d, "CHECKINGACCOUNT_V1 DELETEDTIME")?;
                    txn_trash.push(OpSpec {
                        op_type: "txn_delete",
                        data: json!({ "tx_id": tx, "trashed_on": trashed }),
                    });
                }
            }
        }
    }

    // --- WI 263 (F19e-3): split rows → `data.splits` existujúcej ----------
    // `fin_tx_split` (MIGRATION_V6, `splits.rs`) — BEZ novej schémy (D-100
    // #1). Riadky čítame z náhľadu WI 256 (`splits_preview`, jediné
    // čítanie, D-135). Mierka splitu dedí mierku transakcie (hlavičky) a
    // znamienko tiež: `SUM(splits) == amount` drží v znamienku. Sčítanie
    // voči hlavičke NEPREPOČÍTAVAME dvakrát — rozhoduje brána F18d
    // `split_sum_mismatch` (`splits.rs`) a import ju len prekladá do
    // `import_split_sum_mismatch` (WI 258: jedna pravda, jedno meno).
    let mut attached_splits = 0usize;
    {
        let preview = preview_mmb(file, batch);
        let mut by_header: std::collections::BTreeMap<i64, Vec<&SplitPreview>> =
            std::collections::BTreeMap::new();
        for s in &preview.splits_preview {
            if s.in_trash {
                continue; // kôš splitu neplánujeme (D-100 #1) — náhľad hlási
            }
            by_header.entry(s.trans_id).or_default().push(s);
        }
        // index hlavičiek v pláne operácií (ne-transfer `txn_create`)
        let mut idx_by_tx: std::collections::BTreeMap<String, usize> =
            std::collections::BTreeMap::new();
        for (i, spec) in txn_ops.iter().enumerate() {
            if let Some(t) = spec.data.get("tx_id").and_then(Value::as_str) {
                idx_by_tx.insert(t.to_string(), i);
            }
        }
        for (trans_id, rows) in by_header {
            if transfer_ids.contains(&trans_id) {
                return Err(ImportError::new(
                    "import_split_on_transfer_unsupported",
                    format!("SPLITTRANSACTIONS_V1 TRANSID={trans_id}: split na prevode — nohy prevodu nie sú hlavička so splitmi; tiché zahodenie je zakázané"),
                ));
            }
            let Some(h) = header_minor.get(&trans_id) else {
                return Err(ImportError::new(
                    "import_split_header_missing",
                    format!("SPLITTRANSACTIONS_V1 TRANSID={trans_id}: hlavička nie je v pláne — import to neticho nevynechá"),
                ));
            };
            let dec = h.2;
            let sign = *sign_by_id.get(&trans_id).ok_or_else(|| {
                ImportError::new(
                    "import_split_header_missing",
                    format!("split TRANSID={trans_id}: hlavička bez znamienka (ne-transfer) — vnútorný rozpor plánu"),
                )
            })?;
            let tx = derived_uuid(book_id, "fin_tx", trans_id);
            let Some(idx) = idx_by_tx.get(tx.as_str()).copied() else {
                return Err(ImportError::new(
                    "import_split_header_missing",
                    format!("split TRANSID={trans_id}: hlavička {tx} nie je v pláne operácií"),
                ));
            };
            let mut json_rows: Vec<Value> = Vec::new();
            for s in rows {
                let Some(minor) = s.amount_minor else {
                    continue; // nečitateľná suma: náhľad WI 256 hlási menovito
                };
                let cat = if let Some(x) = s.subcategory_id.filter(|x| *x > 0) {
                    // model zdroja rozhoduje, do ktorého ID priestoru
                    // `SUBCATEGID` ukazuje (WI 369, viď `ImportPlan`)
                    if has_legacy {
                        json!(derived_uuid(book_id, "fin_category_sub", x))
                    } else {
                        json!(derived_uuid(book_id, "fin_category", x))
                    }
                } else if let Some(x) = s.category_id.filter(|x| *x > 0) {
                    json!(derived_uuid(book_id, "fin_category", x))
                } else {
                    Value::Null
                };
                let mut row = Map::new();
                row.insert("split_id".to_string(), json!(derived_uuid(book_id, "fin_tx_split", s.source_id)));
                // split dedí mierku aj znamienko hlavičky (súčet drží voči
                // `amount` operácie, nie voči surovej TRANSAMOUNT)
                row.insert("amount".to_string(), json!(decimal_from_minor(sign * minor, dec)));
                row.insert("category_id".to_string(), cat);
                if let Some(n) = &s.notes {
                    row.insert("note".to_string(), json!(n));
                }
                json_rows.push(Value::Object(row));
            }
            if json_rows.is_empty() {
                continue; // všetky sumy nečitateľné: náhľad hlási menovito
            }
            attached_splits += json_rows.len();
            txn_ops[idx].data["splits"] = Value::Array(json_rows);
        }
    }

    // --- WI 347 (G5b): štítky (TAG_V1 → fin_tag, TAGLINK_V1 → fin_tx_tag) --
    // Doménová pravida štítkov existujú a import do nich len mapuje zdroj —
    // nedruhá kópia pravidla (D-37):
    // * meno: `tags::name_allowed` (jediné pravidlo, tags.rs). Meno, ktoré
    //   pravidlo odmietne, by `validate_shape` na živej ceste zamietol a celá
    //   dávka sa zroluje — karta žiada menovité varovanie v reporte, nie
    //   paniku a nie tiché preskočenie.
    // * neaktívny štítok: `tag_update active:false` — doménové pravidlo
    //   vypnutia (druhý `tag_trash` v doméne nie je; D-37). Plánuje sa za
    //   väzbami: brána `tag_attach` odmieta neaktívny štítok, zatiaľ čo MMEX
    //   historické väzby na neaktívnych štítkoch zachováva.
    // * väzba: `tag_attach` — brána pýta živú transakciu, preto väzby idú pred
    //   operáciami koša (používateľ robí to isté: pripojí štítok a transakciu
    //   potom odhodí; riadok `fin_tx_tag` kôš neprepisuje).
    // Čo NEDOKÁŽEME vyjadriť, hlásime menovito v `not_imported` (vzor
    // M2 #3083 — hlásené, nie tiché):
    // * `REFTYPE='TransactionSplit'`: `fin_tx_tag` kľučuje (book_id, tx_id,
    //   tag_id) a riadok splitu vlastný `tx_id` nemá — `fin_tx_split`
    //   kľučuje (book_id, tx_id, split_id) (`splits.rs:77`), split je riadok,
    //   nie transakcia. Pripnúť tag riadka na hlavičku by ticho zmenil význam
    //   (tag by platil pre celú transakciu; vo fixtúre `full_v19.mmb` nesú
    //   dva riadky tej istej hlavičky dva RÔZNE tagy). Schému meniť nemožno
    //   (D-100) → menovité varovanie, nie polopravda.
    // * väzba na prevod: zdroj má jednu transakciu, náš model dve nohy
    //   (`fin_tx_from`/`fin_tx_to`) a zdroj nehovorí, ktorá noha niesla tag —
    //   tichý výber je zakázaný.
    let mut tag_ops: Vec<OpSpec> = Vec::new();
    let mut attach_ops: Vec<OpSpec> = Vec::new();
    let mut tag_deactivate_ops: Vec<OpSpec> = Vec::new();
    let mut n_tags = 0usize;
    let mut n_links = 0usize;
    let mut tag_warnings: std::collections::BTreeMap<&'static str, usize> =
        std::collections::BTreeMap::new();
    // TAGID → derivované uuid len pre štítky, ktoré SKUTOČNE vstúpili do
    // plánu; TAGID videne v zdroji (aj preskočený varovaním) vedľa neho,
    // aby väzba na preskočený štítok bola varovanie a väzba na neexistujúci
    // TAGID hlasný `mmex_dangling_ref` (rovnaká doktrína ako WI 233 náhľad).
    let mut tag_uuid_by_id: std::collections::BTreeMap<i64, String> =
        std::collections::BTreeMap::new();
    let mut seen_tag_ids: std::collections::BTreeSet<i64> = std::collections::BTreeSet::new();
    let mut planned_tag_names: std::collections::BTreeSet<String> =
        std::collections::BTreeSet::new();
    if table_exists(conn, "TAG_V1") {
        let tcols = col_names(conn, "TAG_V1");
        let tid_c = mmex_id_column(&tcols, "TAG_V1")
            .ok_or_else(|| ImportError::new("mmex_unreadable", "TAG_V1 nemá stĺpec TAGID"))?;
        let tname_c = pick_col(&tcols, &["TAGNAME"])
            .ok_or_else(|| ImportError::new("mmex_unreadable", "TAG_V1 nemá stĺpec TAGNAME"))?;
        // `ACTIVE` je nepovinný: zdroj bez stĺpca nemá pojem neaktívny štítok
        // — štítok plánujeme aktívny (doc 1019 §3.6).
        let tact_c = pick_col(&tcols, &["ACTIVE"]);
        let (mut stmt, rr) = open_table(conn, "TAG_V1", tid_c)?;
        let mut rows = stmt
            .query([])
            .map_err(|_| ImportError::new("mmex_unreadable", "TAG_V1"))?;
        while let Some(r) = rows
            .next()
            .map_err(|_| ImportError::new("mmex_unreadable", "TAG_V1"))?
        {
            let id = row_id_of(&PlanRow { rr: &rr, row: r }, "TAG_V1").unwrap_or(-1);
            let name = rr.text(r, tname_c).unwrap_or_default();
            if id <= 0 {
                return Err(ImportError::new(
                    "mmex_tag_row_invalid",
                    format!("TAG_V1 id={id}: TAGID nie je kladné číslo — import to neticho nevynechá"),
                ));
            }
            seen_tag_ids.insert(id);
            if !super::tags::name_allowed(&name) {
                *tag_warnings.entry("TAG_V1_name_rejected").or_insert(0) += 1;
                continue;
            }
            if !planned_tag_names.insert(name.to_lowercase()) {
                // UNIQUE index `fin_tag_name (book_id, lower(name))` by druhú
                // operáciu zamietol na bráne a zroloval dávku — hlásime menovite.
                *tag_warnings.entry("TAG_V1_duplicate_name").or_insert(0) += 1;
                continue;
            }
            let tag_id = derived_uuid(book_id, "tag", id);
            tag_ops.push(OpSpec {
                op_type: "tag_create",
                data: json!({ "tag_id": tag_id.clone(), "name": name }),
            });
            n_tags += 1;
            tag_uuid_by_id.insert(id, tag_id.clone());
            if tact_c.and_then(|c| rr.i64v(r, c)).unwrap_or(1) == 0 {
                tag_deactivate_ops.push(OpSpec {
                    op_type: "tag_update",
                    data: json!({ "tag_id": tag_id, "active": false }),
                });
            }
        }
        drop(rows);
    }
    if table_exists(conn, "TAGLINK_V1") {
        let lcols = col_names(conn, "TAGLINK_V1");
        let lid_c = mmex_id_column(&lcols, "TAGLINK_V1")
            .ok_or_else(|| ImportError::new("mmex_unreadable", "TAGLINK_V1 nemá stĺpec TAGLINKID"))?;
        let lref_c = pick_col(&lcols, &["REFTYPE"])
            .ok_or_else(|| ImportError::new("mmex_unreadable", "TAGLINK_V1 nemá stĺpec REFTYPE"))?;
        let lrefid_c = pick_col(&lcols, &["REFID"])
            .ok_or_else(|| ImportError::new("mmex_unreadable", "TAGLINK_V1 nemá stĺpec REFID"))?;
        let ltag_c = pick_col(&lcols, &["TAGID"])
            .ok_or_else(|| ImportError::new("mmex_unreadable", "TAGLINK_V1 nemá stĺpec TAGID"))?;
        let (mut stmt, rr) = open_table(conn, "TAGLINK_V1", lid_c)?;
        let mut rows = stmt
            .query([])
            .map_err(|_| ImportError::new("mmex_unreadable", "TAGLINK_V1"))?;
        while let Some(r) = rows
            .next()
            .map_err(|_| ImportError::new("mmex_unreadable", "TAGLINK_V1"))?
        {
            let link_id = row_id_of(&PlanRow { rr: &rr, row: r }, "TAGLINK_V1").unwrap_or(-1);
            let reftype = rr.text(r, lref_c).unwrap_or_default();
            let refid = rr.i64v(r, lrefid_c).unwrap_or(-1);
            let tagid = rr.i64v(r, ltag_c).unwrap_or(-1);
            if !seen_tag_ids.contains(&tagid) {
                return Err(ImportError::new(
                    "mmex_dangling_ref",
                    format!("TAGLINK_V1 id={link_id}: TAGID={tagid} nie je v TAG_V1 — prasknutá referencia, import to neticho nevynechá"),
                ));
            }
            let Some(tag_id) = tag_uuid_by_id.get(&tagid).cloned() else {
                // štítok bol preskočený menovitým varovaním (meno/duplikát) —
                // väzba na neho nemôže vzniknúť; hlásime menovite, nie ticho
                *tag_warnings.entry("TAGLINK_V1_skipped_tag").or_insert(0) += 1;
                continue;
            };
            if reftype.eq_ignore_ascii_case("TransactionSplit") {
                *tag_warnings.entry("TAGLINK_V1_split_row").or_insert(0) += 1;
                continue;
            }
            if !reftype.eq_ignore_ascii_case("Transaction") {
                // WI 233: kandidátske reťazce REFTYPE sú doc 1019 §3.6 ⚠;
                // fixtúra priniesla 'Transaction'/'TransactionSplit'. Iný
                // reťazec nema cieľ v našom modeli — menovité varovanie.
                *tag_warnings.entry("TAGLINK_V1_unknown_reftype").or_insert(0) += 1;
                continue;
            }
            if transfer_ids.contains(&refid) {
                *tag_warnings.entry("TAGLINK_V1_transfer_ref").or_insert(0) += 1;
                continue;
            }
            if !sign_by_id.contains_key(&refid) {
                return Err(ImportError::new(
                    "mmex_dangling_ref",
                    format!("TAGLINK_V1 id={link_id}: REFID={refid} nie je transakcia v CHECKINGACCOUNT_V1 — prasknutá referencia, import to neticho nevynechá"),
                ));
            }
            let tx = derived_uuid(book_id, "fin_tx", refid);
            attach_ops.push(OpSpec {
                op_type: "tag_attach",
                data: json!({ "tag_id": tag_id, "tx_id": tx }),
            });
            n_links += 1;
        }
        drop(rows);
    }

    // --- WI 348 (G5b, rozpočty): BUDGETYEAR_V1 + BUDGETTABLE_V1 → budget_set
    // Karta sa DELÍ (jej hranica „Môže sa rozdeliť na rozpočty a plány“):
    // tento rez zapisuje ROZPOČTY. Plány (`BILLSDEPOSITS_V1` → `plan_create`)
    // zostávajú mimo tohto MR — hlásia sa nižšie v `not_imported` bez zmeny.
    //
    // Doména (super::budgets, WI 61): rozpočtový riadok je operácia
    // `budget_set` kľúčovaná `budget_id`, obdobie je KALENDÁRNY MESIAC
    // (year + month 1..=12) — tá istá veta ako
    // `myhsn_finance::budget::BudgetPeriod` (rez 1). Rozpočtový „rok“ nie je
    // v MyHood samostatný riadok: je to okno, ktoré MMEX riadok nesie vo
    // svojom mene. Namerané na fixtúre (`full_v19.mmb`, user_version 21):
    // * `BUDGETYEARNAME`: „2025“ (12 mesiacov) a „2025-01“ (1 mesiac) —
    //   jediné dva overené tvary; iný tvar = menovité varovanie, rok sa
    //   nepoužije (polo-overený tvar menovitého tvaru z doc 1019 §3.10
    //   „⚠ overiť“; náhľad WI 233 hlási tú istú neistotu ako
    //   `budgetyear_name_unknown`);
    // * `PERIOD`: vo fixtúre sa vyskytujú LEN „Monthly“ a „Yearly“ (4/4
    //   riadkov) — JEDINE tieto dva kódy mapujeme (akceptačné kritérium
    //   karty: mapovať len kódy overené na reálnej fixtúre). Akýkoľvek
    //   iný kód (aj iný zápis, aj zvyšných 7 mien z doc 1019 §3.10) je
    //   menovité varovanie `BUDGETTABLE_V1_period_unverified`, nie hádanie;
    // * `AMOUNT` je v fixtúre INTEGER a záporný pre výdavkové kategórie
    //   (potraviny −50, elektrina −60, plyn −600) — znamienko preberáme
    //   BEZ zmeny: `fin_transaction.amount` je podpísaný prírastok zostatku
    //   (Withdrawal záporný, hlavička modulu) a report rezu 1 počíta
    //   `diff = actual − plan`, takže záporný plán výdavku je jediné
    //   znamienko, ktoré znamená to isté na oboch stranách. Exportová
    //   cesta (`finance_mmex_export.rs`, ⚠ FIXTÚRA) dokumentuje tú istú
    //   konvenciu (príjem kladný, výdavok záporný);
    // * mierka: `INFOTABLE_V1` kľúč `BASECURRENCYID` (namerané: INFONAME/
    //   INFOVALUE, hodnota 2 → `CURRENCYFORMATS_V1` EUR, SCALE 100 → 2
    //   miesta) — tá istá veta ako náhľad WI 233 (`budget_scale_missing`);
    //   tichá `2` je zakázaná (WI 222). Nameraná zhoda: fixtúra EUR/2,
    //   karta knihy EUR/2; kniha v inej mere = hlasné odmietnutie bránou
    //   `budget_currency`/`amount_format` (D-35: žiadna tichá konverzia).
    //
    // Množinová veta (MyHood obdobie = mesiac): MMEX `Monthly` riadok
    // dvanásťmesačného rozpočtového roka JE dvanásť mesačných limitov —
    // rozkladáme ho na 12 operácií `budget_set` (rovnaká suma každý
    // mesiac). `Yearly` je suma za celé okno: mapujeme ju na rovnaké
    // mesačné sumy LEN ak je delenie počtom mesiacov presné v minor
    // units (namerané: −600.00/12 = −50.00 presne); inak menovité
    // varovanie — zaokrúhľovať by znamenalo hádať.
    //
    // Idempotencia: každá vypustená operácia má vlastné `budget_id` =
    // derived_uuid_key(book, "budget_entry", entry_id ‖ year ‖ month) a
    // `budget_id` je primárny kľúč `op_id` (`op_primary_id`); bez neho
    // by rozhodoval `category_id` a dve položky tej istej kategórie by
    // zdieľali `op_id` — defekt, ktorý dokumentuje sesterská karta WI 347
    // (composite primary id).
    let mut budget_ops: Vec<OpSpec> = Vec::new();
    let mut n_budget_entries = 0usize;
    let mut budget_years_written: std::collections::BTreeSet<i64> =
        std::collections::BTreeSet::new();
    let mut budget_warnings: std::collections::BTreeMap<&'static str, usize> =
        std::collections::BTreeMap::new();
    {
        // základná mena zdroja (mierka rozpočtov; nikdy tiché 2 — WI 222)
        let base_currency: Option<(String, u32)> = {
            let mut base_id: Option<i64> = None;
            if table_exists(conn, "INFOTABLE_V1") {
                let icols = col_names(conn, "INFOTABLE_V1");
                let kc = pick_col(&icols, &["INFONAME", "key"]);
                let vc = pick_col(&icols, &["INFOVALUE", "value"]);
                if let (Some(kc), Some(vc)) = (kc, vc) {
                    if let Ok((mut stmt, rr)) = open_table(conn, "INFOTABLE_V1", kc) {
                        if let Ok(mut rows) = stmt.query([]) {
                        while let Ok(Some(r)) = rows.next() {
                            if rr.text(r, kc).is_some_and(|k| {
                                k.trim().eq_ignore_ascii_case("BASECURRENCYID")
                            }) {
                                // `INFOVALUE` je v MMEX TEXT stĺpec —
                                // rusqlite NEkonvertuje TEXT→i64 (typové
                                // zlyhanie, nie hodnota), preto text +
                                // parse. (Namerané na fixtúre: kľúč
                                // `BASECURRENCYID` hodnota „2“.)
                                base_id = rr
                                    .text(r, vc)
                                    .and_then(|v| v.trim().parse::<i64>().ok());
                            }
                        }
                        }
                    }
                }
            }
            base_id.and_then(|id| currencies.get(&id).cloned())
        };
        // rozpočtové roky: id → okno mesiacov; neznámy tvar menovito
        let mut year_ids: std::collections::BTreeSet<i64> = std::collections::BTreeSet::new();
        let mut year_windows: std::collections::BTreeMap<i64, (i32, u32, u32)> =
            std::collections::BTreeMap::new();
        if table_exists(conn, "BUDGETYEAR_V1") {
            let ycols = col_names(conn, "BUDGETYEAR_V1");
            let idc = mmex_id_column(&ycols, "BUDGETYEAR_V1").ok_or_else(|| {
                ImportError::new("mmex_unreadable", "BUDGETYEAR_V1 bez BUDGETYEARID")
            })?;
            let namec = name_col(&ycols).ok_or_else(|| {
                ImportError::new("mmex_unreadable", "BUDGETYEAR_V1 bez názvového stĺpca (*NAME)")
            })?;
            let (mut stmt, rr) = open_table(conn, "BUDGETYEAR_V1", idc)?;
            let mut rows = stmt
                .query([])
                .map_err(|_| ImportError::new("mmex_unreadable", "BUDGETYEAR_V1"))?;
            while let Some(r) = rows
                .next()
                .map_err(|_| ImportError::new("mmex_unreadable", "BUDGETYEAR_V1"))?
            {
                let id = row_id_of(&PlanRow { rr: &rr, row: r }, "BUDGETYEAR_V1").unwrap_or(-1);
                year_ids.insert(id);
                let name = rr.text(r, namec).unwrap_or_default();
                let b = name.as_bytes();
                let digits = |s: &[u8]| !s.is_empty() && s.iter().all(|c| c.is_ascii_digit());
                let window = if b.len() == 4 && digits(b) {
                    let y: i32 = name.parse().unwrap_or(0);
                    (1..=9999).contains(&y).then_some((y, 1u32, 12u32))
                } else if b.len() == 7 && b[4] == b'-' && digits(&b[..4]) && digits(&b[5..]) {
                    let y: i32 = name[..4].parse().unwrap_or(0);
                    let m: u32 = name[5..].parse().unwrap_or(0);
                    ((1..=9999).contains(&y) && (1..=12).contains(&m)).then_some((y, m, m))
                } else {
                    None
                };
                match window {
                    Some(w) => {
                        year_windows.insert(id, w);
                    }
                    None => {
                        *budget_warnings.entry("BUDGETYEAR_V1_name_unverified").or_insert(0) += 1;
                    }
                }
            }
        }
        // položky
        if table_exists(conn, "BUDGETTABLE_V1") {
            let bcols = col_names(conn, "BUDGETTABLE_V1");
            let idc = mmex_id_column(&bcols, "BUDGETTABLE_V1").ok_or_else(|| {
                ImportError::new("mmex_unreadable", "BUDGETTABLE_V1 bez BUDGETENTRYID")
            })?;
            let (mut stmt, rr) = open_table(conn, "BUDGETTABLE_V1", idc)?;
            let mut rows = stmt
                .query([])
                .map_err(|_| ImportError::new("mmex_unreadable", "BUDGETTABLE_V1"))?;
            while let Some(r) = rows
                .next()
                .map_err(|_| ImportError::new("mmex_unreadable", "BUDGETTABLE_V1"))?
            {
                let id = row_id_of(&PlanRow { rr: &rr, row: r }, "BUDGETTABLE_V1").unwrap_or(-1);
                // ACTIVE: namerané 1 pre všetky 4 riadky fixtúry. Explicitné
                // pravidlo: ACTIVE=0 = položka nie je súčasťou rozpočtu —
                // v MyHood neexistuje „neaktívny rozpočtový riadok“
                // (budget_delete je tombstone, nie vypnutie), preto sa
                // NEplánuje a HLÁSA menovito, nikdy ticho. NULL/stĺpec
                // neexistuje = aktívne (nemožno overiť inak; dokumentované).
                if rr.i64v(r, "ACTIVE").unwrap_or(1) == 0 {
                    *budget_warnings.entry("BUDGETTABLE_V1_inactive").or_insert(0) += 1;
                    continue;
                }
                // BUDGETYEARID prasknutý = hlasne (tá istá veta ako náhľad
                // WI 233 `mmex_dangling_ref`); rok s nepoznateľným menom =
                // menovité varovanie (jeho okno neexistuje)
                let year_id = rr.i64v(r, "BUDGETYEARID");
                let yid = match year_id {
                    Some(y) if year_ids.contains(&y) => y,
                    other => {
                        return Err(ImportError::new(
                            "mmex_dangling_ref",
                            format!(
                                "BUDGETTABLE_V1 id={id}: BUDGETYEARID={other:?} nie je v BUDGETYEAR_V1 — rozpočtová položka bez obdobia (náhľad WI 233 hlási tú istú prasknutú referenciu hlasno)"
                            ),
                        ));
                    }
                };
                let Some(&(year, m_from, m_to)) = year_windows.get(&yid) else {
                    *budget_warnings.entry("BUDGETTABLE_V1_year_unverified").or_insert(0) += 1;
                    continue;
                };
                // PERIOD: len kódy overené na fixtúre, doslovný zápis
                let period = rr.text(r, "PERIOD").unwrap_or_default();
                let yearly = match period.as_str() {
                    "Monthly" => false,
                    "Yearly" => true,
                    _ => {
                        *budget_warnings.entry("BUDGETTABLE_V1_period_unverified").or_insert(0) += 1;
                        continue;
                    }
                };
                // kategória: ten istý model ako transakcie (WI 369);
                // neimportovaná = menovité varovanie, NIE visiaci op
                let subcateg = rr.i64v(r, "SUBCATEGID").unwrap_or(-1);
                let categ = rr.i64v(r, "CATEGID").unwrap_or(-1);
                let cat_uuid: Option<String> = if subcateg > 0 {
                    if has_legacy {
                        cat_sub_ids.contains(&subcateg).then(|| derived_uuid(book_id, "fin_category_sub", subcateg))
                    } else {
                        cat_root_ids.contains(&subcateg).then(|| derived_uuid(book_id, "fin_category", subcateg))
                    }
                } else if categ > 0 {
                    cat_root_ids.contains(&categ).then(|| derived_uuid(book_id, "fin_category", categ))
                } else {
                    None
                };
                let Some(cat_uuid) = cat_uuid else {
                    *budget_warnings.entry("BUDGETTABLE_V1_category_missing").or_insert(0) += 1;
                    continue;
                };
                // peniaze: i64 minor units s mierkou základnej meny zdroja.
                // Namerané: AMOUNT INTEGER → presná i64 cesta (žiadne f64
                // medzivýpočty, D-35); REAL → existujúci helper
                // `to_minor_units` (tá istá cesta ako TRANSAMOUNT); inak
                // menovité varovanie.
                let Some((code, dec)) = base_currency.clone() else {
                    *budget_warnings.entry("BUDGETTABLE_V1_base_currency_missing").or_insert(0) += 1;
                    continue;
                };
                let minor: i64 = match (rr.i64v(r, "AMOUNT"), rr.f64v(r, "AMOUNT")) {
                    (Some(i), _) => {
                        // `checked_pow` spadne len pri mierke, ktorú i64
                        // neunesie. `unwrap_or(1)` by ticho prepísal mierku
                        // a zapísal inú sumu — to je presne ten tichý
                        // výklad, ktorý D-35/D-127 zakazujú, preto menovité
                        // varovanie a žiadny zápis.
                        let Some(pow) = 10i64.checked_pow(dec) else {
                            *budget_warnings.entry("BUDGETTABLE_V1_amount_overflow").or_insert(0) += 1;
                            continue;
                        };
                        match i.checked_mul(pow) {
                            Some(m) => m,
                            None => {
                                *budget_warnings.entry("BUDGETTABLE_V1_amount_overflow").or_insert(0) += 1;
                                continue;
                            }
                        }
                    }
                    (None, Some(f)) => match to_minor_units(f, dec) {
                        Some((m, _delta)) => m,
                        None => {
                            *budget_warnings.entry("BUDGETTABLE_V1_amount_overflow").or_insert(0) += 1;
                            continue;
                        }
                    },
                    _ => {
                        *budget_warnings.entry("BUDGETTABLE_V1_amount_unreadable").or_insert(0) += 1;
                        continue;
                    }
                };
                // Yearly = suma za celé okno; delenie LEN presne v minor
                // units (zaokrúhľovanie = hádanie, zakázané)
                let n_months = (m_to - m_from + 1) as i64;
                let per_month = if yearly {
                    if minor % n_months != 0 {
                        *budget_warnings.entry("BUDGETTABLE_V1_yearly_not_divisible").or_insert(0) += 1;
                        continue;
                    }
                    minor / n_months
                } else {
                    minor
                };
                // poznámka: doménové pravidlo ≤500 znakov (budgets.rs
                // `check_note`) — riadok kvôli nej zahodiť nedáva zmysel
                // (peniaze sú vec), prepísať ju ticho tiež nie: menovito
                let note = rr.text(r, "NOTES").filter(|n| !n.trim().is_empty());
                let note: Option<String> = match note {
                    Some(n) if n.chars().count() <= 500 => Some(n),
                    Some(_) => {
                        *budget_warnings.entry("BUDGETTABLE_V1_note_too_long").or_insert(0) += 1;
                        None
                    }
                    None => None,
                };
                for m in m_from..=m_to {
                    let bid = derived_uuid_key(
                        book_id,
                        "budget_entry",
                        &format!("{id}\u{1f}{year}\u{1f}{m:02}"),
                    );
                    let mut data = Map::new();
                    data.insert("budget_id".to_string(), json!(bid));
                    data.insert("category_id".to_string(), json!(cat_uuid));
                    data.insert("year".to_string(), json!(year));
                    data.insert("month".to_string(), json!(m));
                    data.insert("amount".to_string(), json!(decimal_from_minor(per_month, dec)));
                    data.insert("currency".to_string(), json!(code));
                    if let Some(n) = &note {
                        data.insert("note".to_string(), json!(n));
                    }
                    budget_ops.push(OpSpec {
                        op_type: "budget_set",
                        data: Value::Object(data),
                    });
                    n_budget_entries += 1;
                }
                budget_years_written.insert(yid);
            }
        }
    }

    // --- WI 348 rez 2 (G5b, plány): BILLSDEPOSITS_V1 → plan_create -------
    // Druhá polovica G5b. Plán sa zapisuje existujúcou operáciou
    // `plan_create` (super::plans, WI 59) — žiadny priamy INSERT, log je
    // autorita (D-35), plán nemá projekčnú tabuľku a preto ani migráciu
    // (D-100). `apply` je vedomé no-op; čítací pohľad je fold logu
    // (`plans::scan_active_plans`), rovnako ako pri rozpočtoch rez 1.
    //
    // Mena a mierka: `BILLSDEPOSITS_V1` NENESIE stĺpec meny. Mena plánu je
    // mena JEGO ÚČTU (`acct_map` ← `ACCOUNTLIST_V1.CURRENCYID` →
    // `CURRENCYFORMATS_V1.CURRENCY_SYMBOL`/`SCALE`) — tá istá veta ako pri
    // transakciách a zároveň dôvod, prečo brána `plan_currency`
    // (plans.rs) na importovanom pláne nikdy nepadne: import deklaruje
    // presne tú menu, ktorú má účet. Tichý prepis na základnú menu zdroja
    // by bol konverzia, ktorú nik nedeklaroval (D-75).
    //
    // Znamienko: termín plánu putuje do `txn_create` BEZ preškálovania
    // (`plans::occurrence_txn_data`), a `fin_transaction.amount` je
    // podpísaný prírastok zostatku. Plán preto nesie to isté znamienko ako
    // transakcia tej istej polohy: `Withdrawal` → `-TRANSAMOUNT`,
    // `Deposit` → `+TRANSAMOUNT` (signová konvencia hlavičky modulu).
    // Namerané na fixtúre: `TRANSAMOUNT` je kladné pre Withdrawal aj
    // Deposit, smer nesie výhradne `TRANSCODE`.
    //
    // Dátum (karta: „date honesty“): ukotvenie sa berie z
    // `NEXTOCCURRENCEDATE` (fixtúra: `YYYY-MM-DD`), NIKDY z `TRANSDATE`
    // (fixtúra: `YYYY-MM-DDT00:00:00`). `TRANSDATE` je dátum šablónovej
    // transakcie a doména plánu žiadny začiatočný dátum nepozná
    // (`PLAN_CREATE_KEYS` neobsahuje kľúč `date`) — termíny počíta
    // scheduler od referenčného dňa. Pinované testom
    // `wi348_commit_ukotvenie_planu_berie_z_nextoccurrencedate`.
    //
    // Strop termínov: `NUMOCCURRENCES` doména vyjadriť nevie — plán
    // generuje donekolieka (`MAX_OCCURRENCES` je strop JEDNÉHO behu
    // scheduleru, nie strop plánu). Riadok s KONEČNÝM počtom termínov sa
    // preto NEzapíše: neobmedzený plán by pridal termíny, ktoré zdroj
    // nesľúbil, a to sú peniaze navyše. Rozhodnutie je tá istá veta ako
    // rez 1 („Yearly suma, ktorú nemožno rozdeliť presne, sa nezapisuje —
    // zaokrúhľovať by znamenalo hádať“): presne, alebo vôbec.
    // `NUMOCCURRENCES = -1` (žiadny strop) je naopak presne to, čo doména
    // robí — karta ho mylne radí medzi nevyjadriteľné, hlásime to.
    let mut plan_ops: Vec<OpSpec> = Vec::new();
    let mut plan_report = PlanReport::default();
    // súčty per dôvod tam, kde dôvod NIE JE per-riadok (karta: hlásené,
    // nie tiché). Mená sú veci ZDROJA, nie našej schémy (D-127).
    let mut plan_note_too_long = 0usize;
    let mut plan_category_dropped = 0usize;
    let mut plan_payee_dropped = 0usize;
    let mut plan_exec_mode_dropped = 0usize;
    {
        if table_exists(conn, "BILLSDEPOSITS_V1") {
            let pcols = col_names(conn, "BILLSDEPOSITS_V1");
            let idc = mmex_id_column(&pcols, "BILLSDEPOSITS_V1")
                .ok_or_else(|| ImportError::new("mmex_unreadable", "BILLSDEPOSITS_V1 bez BDID"))?;
            let (mut stmt, rr) = open_table(conn, "BILLSDEPOSITS_V1", idc)?;
            let mut rows = stmt
                .query([])
                .map_err(|_| ImportError::new("mmex_unreadable", "BILLSDEPOSITS_V1"))?;
            while let Some(r) = rows
                .next()
                .map_err(|_| ImportError::new("mmex_unreadable", "BILLSDEPOSITS_V1"))?
            {
                let id = row_id_of(&PlanRow { rr: &rr, row: r }, "BILLSDEPOSITS_V1").unwrap_or(-1);
                let repeats = rr.i64v(r, "REPEATS").unwrap_or(-1);
                *plan_report.by_repeat_code.entry(repeats).or_insert(0) += 1;
                // riadok bez ID zdroja nemá kľúč identity (`derived_uuid` by z
                // -1 vyrobil jeden plán pre všetky takto poškodené riadky) —
                // tá istá veta ako pri účtoch, kategóriách a transakciách.
                if id <= 0 {
                    plan_skip(
                        &mut plan_report,
                        id,
                        repeats,
                        "riadok bez ID zdroja — plán by nemal kľúč identity",
                    );
                    continue;
                }
                // kôš zdroja (D-09): MMEX má na plánoch `DELETEDTIME` len v
                // novších schémach (fixtúra ho nemá). Plán v MyHood nemá kôš
                // — `plan_delete` je tombstone, nie vypnutie — preto sa
                // odhodený riadok NEplánuje a hlási menovite.
                if rr.text(r, "DELETEDTIME").is_some_and(|d| !d.trim().is_empty()) {
                    plan_skip(
                        &mut plan_report,
                        id,
                        repeats,
                        "riadok je v koši zdroja — plán v MyHood nemá kôš",
                    );
                    continue;
                }
                // (1) kód opakovania: len overené kódy fixtúry (karta)
                let (repeat_name, target) = match verified_repeat(repeats) {
                    Some(t) => t,
                    None => {
                        plan_skip(
                            &mut plan_report,
                            id,
                            repeats,
                            "kód opakovania nie je overený na reálnej fixtúre — mapovanie by bolo hádanie",
                        );
                        continue;
                    }
                };
                if let RepeatTarget::Unrepresentable(why) = target {
                    plan_skip(
                        &mut plan_report,
                        id,
                        repeats,
                        &format!("overený kód {repeat_name:?}: {why}"),
                    );
                    continue;
                }
                // (2) smer peňazí: `Transfer` doména plánu nevie (plán nemá
                // cieľový účet — `PLAN_CREATE_KEYS`), neznámy TRANSCODE
                // unknown by znamienko hádal. Oboje menovité varovanie.
                let code = rr.text(r, "TRANSCODE").unwrap_or_default();
                let sign: i64 = match code.as_str() {
                    "Withdrawal" => -1,
                    "Deposit" => 1,
                    "Transfer" => {
                        plan_skip(
                            &mut plan_report,
                            id,
                            repeats,
                            "prevod medzi účtami — doména plánu nevie cieľový účet, plán by presunul peniaze na jeden účet",
                        );
                        continue;
                    }
                    other => {
                        plan_skip(
                            &mut plan_report,
                            id,
                            repeats,
                            &format!("TRANSCODE {other:?} nie je Withdrawal/Deposit/Transfer — smer peňazí nevieme určiť"),
                        );
                        continue;
                    }
                };
                // (3) strop termínov (viac vyššie): len -1 je presný
                match rr.i64v(r, "NUMOCCURRENCES") {
                    Some(-1) => {}
                    Some(n) => {
                        plan_skip(
                            &mut plan_report,
                            id,
                            repeats,
                            &format!("strop {n} termínov — doména plánu nemá strop, neobmedzený plán by generoval viac termínov, ako zdroj povedal"),
                        );
                        continue;
                    }
                    None => {
                        plan_skip(
                            &mut plan_report,
                            id,
                            repeats,
                            "chýbajúci počet termínov (NULL) — nevieme, či ide o strop alebo neobmedzený plán",
                        );
                        continue;
                    }
                }
                // (4) účet: prasknutá referencia = hlasne (tá istá veta ako
                // transakcie WI 250 a rozpočty WI 348); účet je zároveň
                // zdroj meny a mierky (D-75, nikdy tiché 2)
                let account = rr.i64v(r, "ACCOUNTID").unwrap_or(-1);
                let Some((acc_uuid, dec, cur_code)) = acct_map.get(&account).cloned() else {
                    return Err(ImportError::new(
                        "mmex_dangling_ref",
                        format!(
                            "BILLSDEPOSITS_V1 id={id}: ACCOUNTID={account} nie je v ACCOUNTLIST_V1 — plán bez účtu (prasknutá referencia, import to neticho nevynechá)"
                        ),
                    ));
                };
                // (5) peniaze: i64 minor units s mierkou meny účtu (D-35,
                // nikdy `f64` vo výsledku). i64 stĺpec → presná cesta,
                // REAL → existujúci helper `to_minor_units`.
                let minor: i64 = match (rr.i64v(r, "TRANSAMOUNT"), rr.f64v(r, "TRANSAMOUNT")) {
                    (Some(i), _) => {
                        let Some(pow) = 10i64.checked_pow(dec) else {
                            plan_skip(
                                &mut plan_report,
                                id,
                                repeats,
                                &format!("mierka {dec} miest sa nezmestí do i64 — suma by sa prepísala"),
                            );
                            continue;
                        };
                        match i.checked_mul(pow) {
                            Some(m) => m,
                            None => {
                                plan_skip(
                                    &mut plan_report,
                                    id,
                                    repeats,
                                    &format!("TRANSAMOUNT {i} je mimo rozsahu i64 v miere {dec} miest"),
                                );
                                continue;
                            }
                        }
                    }
                    (_, Some(f)) => match to_minor_units(f, dec) {
                        Some((m, _)) => m,
                        None => {
                            plan_skip(
                                &mut plan_report,
                                id,
                                repeats,
                                &format!("TRANSAMOUNT {f} nie je čitateľná v miere {dec} miest"),
                            );
                            continue;
                        }
                    },
                    _ => {
                        plan_skip(
                            &mut plan_report,
                            id,
                            repeats,
                            "TRANSAMOUNT chýba alebo nie je číslo",
                        );
                        continue;
                    }
                };
                // (6) ukotvenie z `NEXTOCCURRENCEDATE` (nie z TRANSDATE).
                // `date10` je existujúci normalizátor (ak by zdroj mal
                // aj tu tvar `YYYY-MM-DDT…`), `Date::from_iso` je tá istá
                // doménová kalendárna funkcia, ktorú číta scheduler.
                let anchor: Option<finance_dom::Date> = rr
                    .text(r, "NEXTOCCURRENCEDATE")
                    .and_then(|raw| match date10(&raw, "BILLSDEPOSITS_V1 NEXTOCCURRENCEDATE") {
                        Ok(d) => finance_dom::Date::from_iso(&d).ok(),
                        Err(_) => None,
                    });
                let mut data = Map::new();
                match target {
                    RepeatTarget::Daily => {
                        data.insert("frequency".to_string(), json!("daily"));
                    }
                    RepeatTarget::Weekly => match anchor {
                        Some(d) => {
                            data.insert("frequency".to_string(), json!("weekly"));
                            data.insert(
                                "weekday".to_string(),
                                json!(super::plans::weekday_name(finance_dom::weekday_of(d))),
                            );
                        }
                        None => {
                            plan_skip(
                                &mut plan_report,
                                id,
                                repeats,
                                "týždenný plán bez čitateľného NEXTOCCURRENCEDATE — deň v týždni by sa dal len uhádnuť",
                            );
                            continue;
                        }
                    },
                    RepeatTarget::Monthly => match anchor {
                        Some(d) => {
                            data.insert("frequency".to_string(), json!("monthly"));
                            data.insert("day_of_month".to_string(), json!(i64::from(d.day)));
                        }
                        None => {
                            plan_skip(
                                &mut plan_report,
                                id,
                                repeats,
                                "mesačný plán bez čitateľného NEXTOCCURRENCEDATE — deň v mesiaci by sa dal len uhádnuť",
                            );
                            continue;
                        }
                    },
                    RepeatTarget::Yearly => match anchor {
                        Some(d) => {
                            data.insert("frequency".to_string(), json!("yearly"));
                            data.insert("month".to_string(), json!(i64::from(d.month)));
                            data.insert("day_of_month".to_string(), json!(i64::from(d.day)));
                        }
                        None => {
                            plan_skip(
                                &mut plan_report,
                                id,
                                repeats,
                                "ročný plán bez čitateľného NEXTOCCURRENCEDATE — mesiac a deň by sa dali len uhádnuť",
                            );
                            continue;
                        }
                    },
                    RepeatTarget::Unrepresentable(_) => unreachable!(
                        "nevyjadriteľný kód bol odmietnutý skôr, než sa plánoval"
                    ),
                }
                let plan_id = derived_uuid(book_id, "plan_entry", id);
                data.insert("plan_id".to_string(), json!(plan_id));
                data.insert("account_id".to_string(), json!(acc_uuid));
                data.insert(
                    "amount".to_string(),
                    json!(decimal_from_minor(sign * minor, dec)),
                );
                data.insert("currency".to_string(), json!(cur_code));
                // poznámka: doménové pravidlo ≤500 znakov (plans.rs
                // `validate_shape`) — riadok kvôli nej zahodiť nedáva zmysel
                // (rovnaké rozhodnutie ako rez 1), prepísať ticho tiež nie
                let note: Option<String> = match rr.text(r, "NOTES").filter(|n| !n.trim().is_empty())
                {
                    Some(n) if n.chars().count() <= 500 => Some(n),
                    Some(_) => {
                        plan_note_too_long += 1;
                        None
                    }
                    None => None,
                };
                if let Some(n) = &note {
                    data.insert("note".to_string(), json!(n));
                }
                data.insert("batch_id".to_string(), json!(batch));
                // (7) čo doména na riadku NEMÁ kam: kategória a príjemca
                // plánu neexistujú (plans.rs:104 — `PLAN_CREATE_KEYS` nesmie
                // niesť referenciu na kategóriu, stráž WI 197; príjemca
                // plán tiež nepozná). Informácia sa STRÁCA a karta zakazuje,
                // aby sa stratila ticho → súčet per dôvod v `not_imported`.
                if rr.i64v(r, "CATEGID").unwrap_or(-1) > 0 || rr.i64v(r, "SUBCATEGID").unwrap_or(-1) > 0
                {
                    plan_category_dropped += 1;
                }
                if rr.i64v(r, "PAYEEID").unwrap_or(-1) > 0 {
                    plan_payee_dropped += 1;
                }
                // prípona `+100/+200` je v MMEX režim vykonávania; ten nie je
                // overený nikde (náhľad WI 237 ho hlási ako
                // `schedule_exec_mode_unverified`) a doména plánu ho nemá —
                // pri zapisovanom pláne ho teda strácame menovito.
                if repeats >= 100 {
                    plan_exec_mode_dropped += 1;
                }
                plan_ops.push(OpSpec {
                    op_type: "plan_create",
                    data: Value::Object(data),
                });
                plan_report.planned += 1;
            }
            drop(rows);
        }
    }

    // **WI 389 MR1:** počet kurzov pred presunom do `ops` (per_table ho
    // potrebuje po chain-e, ktorý `rate_ops` spotrebuje).
    let n_rate_ops = rate_ops.len();
    let ops: Vec<OpSpec> = rate_ops
        .into_iter()
        // **WI 389 MR1:** kurzy ako prvé — referenčná dáta knihy vznikajú
        // skôr ako obsah, ktorý sa cez ne prepočítava; brána
        // `book_rate_upsert` nemá dependenta na inú operáciu dávky (rola +
        // existencia knihy + invarianta base), poradie teda neovplyvňuje
        // splniteľnosť, len determinizmus logu (undo kompenzuje obrátene).
        .chain(cat_ops)
        .chain(payee_ops)
        .chain(acct_ops)
        .chain(txn_ops)
        // **WI 347:** štítky po transakciách (brána `tag_attach` pýta živú
        // transakciu) a pred košom — MMEX zachováva väzby aj na zmazaných
        // transakciách a používateľ robí to isté: pripojí, potom odhodí.
        // Vypnutie neaktívnych je až za väzbami (brána nepripne neaktívny).
        .chain(tag_ops)
        .chain(attach_ops)
        .chain(tag_deactivate_ops)
        // **WI 348:** rozpočty za transakciami — brána `budget_set` pýta
        // existujúcu kategóriu (budgets.rs:198) a tá vznikla v tej istej
        // transakcii skôr; rozpočet nemá kôš ani dependentov, preto sa
        // neplaňuje medzi `*_trash` operáciami.
        .chain(budget_ops)
        // **WI 348 rez 2:** plány hneď za rozpočtami — brána `plan_create`
        // pýta existujúci ÚČET (plans.rs:291) a ten vznikol v tej istej
        // transakcii skôr (`acct_ops`); plán nemá kôš ani dependentov v
        // projekcii, preto sa neplaňuje medzi `*_trash` operáciami.
        .chain(plan_ops)
        // kôš až po vytvorení — brána by inak nepustila transakciu na účte
        // v koši a `*_trash` by nenašiel existujúci riadok (D-09: kôš, nie
        // hard delete)
        .chain(txn_trash)
        .chain(acct_trash)
        .chain(cat_trash)
        .chain(payee_trash)
        .collect();

    let mut not_imported: Vec<(&'static str, usize)> = Vec::new();
    // **WI 348:** menovité varovania rozpočtov (karta: neoverené kódy =
    // menovité varovanie v reporte, nie hádanie). Emitujú sa LEN nenulové,
    // aby byte-pinned kontrakt WI 308 (`contracts/finance/mmex/`) zostal
    // byte-identický pre zdroje bez rozpočtov.
    for (code, n) in budget_warnings {
        if n > 0 {
            not_imported.push((code, n));
        }
    }
    // **WI 263 (F19e-3):** split rows sa reálne zapisujú do `fin_tx_split`
    // (write-cesta `data.splits`). HLÁSENÝ zostáva len to, čo sa NEZAPÍSA:
    // nečitateľné sumy, kôš, split na prevode (M2 #3083: hlásené, nie tiché).
    let splits = count_rows(conn, "SPLITTRANSACTIONS_V1");
    if splits > attached_splits {
        not_imported.push(("SPLITTRANSACTIONS_V1_detail", splits - attached_splits));
    }
    // **WI 348 rez 2:** `BILLSDEPOSITS_V1` už NIE JE hlásené ako „neimportované“
    // — plány sa zapisujú (druhá polovica G5b). Hlásené zostáva len to, čo sa
    // z plánového riadku NEZAPÍSALO a nemá to tvar per-riadkového varovania:
    // súčty vecí, ktoré doména plánu nemá kam prijať. Detail per riadok
    // (BDID + kód + dôvod) je v `plan_report.warnings`, lebo `not_imported`
    // je `&'static str` a BDID neunesie. Len nenulové — kontrakt WI 308.
    if plan_note_too_long > 0 {
        not_imported.push(("BILLSDEPOSITS_V1_note_too_long", plan_note_too_long));
    }
    if plan_category_dropped > 0 {
        not_imported.push(("BILLSDEPOSITS_V1_category_unrepresented", plan_category_dropped));
    }
    if plan_payee_dropped > 0 {
        not_imported.push(("BILLSDEPOSITS_V1_payee_unrepresented", plan_payee_dropped));
    }
    if plan_exec_mode_dropped > 0 {
        not_imported.push(("BILLSDEPOSITS_V1_exec_mode_unverified", plan_exec_mode_dropped));
    }
    let cur_rows = count_rows(conn, "CURRENCYFORMATS_V1");
    if cur_rows > 0 {
        not_imported.push(("CURRENCYFORMATS_V1_do_fin_currency", cur_rows));
    }
    // **WI 347:** varovania štítkov (mená v slovníku vyššie) — len nenulové,
    // aby report nezahlujoval prázdne položy.
    for (k, n) in tag_warnings {
        if n > 0 {
            not_imported.push((k, n));
        }
    }
    // **WI 389 MR1:** kurzy, ktoré sa z CURRENCYHISTORY_V1 nezapísali
    // (base_self — riadok base meny súboru v prepočítavanej ceste). Len
    // nenulové — kontrakt WI 308 je byte-pinned a jeho syntetická `.mmb`
    // žiadne kurzy nemá.
    for (k, n) in rate_not_imported {
        if n > 0 {
            not_imported.push((k, n));
        }
    }

    let mut per_table = vec![
        ("fin_category", n_cats),
        ("fin_payee", n_payees),
        ("fin_account", n_accts),
        ("fin_transaction", n_txns),
    ];
    // **WI 347 (G5b):** počty zapísaných štítkov a väzieb patria do reportu
    // importu (karta). Pridávame ich LEN keď niečo zapisujeme: štyri
    // pôvodné počty sú podmienkou bez zmeny a nulové kľúče `fin_tag`/
    // `fin_tx_tag` by menili byte-for-byte publikovanú kontraktovú fixtúru
    // `contracts/finance/mmex/import_commit.json` (WI 308) — D-151 ju bez
    // FE bot-sync páru zakazuje. Knihy bez štítkov dostanú presne ten istý
    // report ako pred WI 347.
    if n_tags > 0 {
        per_table.push(("fin_tag", n_tags));
    }
    if n_links > 0 {
        per_table.push(("fin_tx_tag", n_links));
    }

    // **WI 348:** počty rozpočtov. Len nenulové — kontrakt WI 308
    // (`contracts/finance/mmex/import_commit.json`) je byte-pinned a jeho
    // syntetická `.mmb` rozpočty nemá; zdroj s rozpočtami dostane počty
    // nové (aditívne, D-69). `budget_year` počíta okná, z ktorých aspoň
    // jedna operácia vznikla (nielen riadok zdroja — počítame to, čo sme
    // NAPÍSALI); `budget_entry` je počet vypustených `budget_set` op.
    // D-127: kľúče nie sú mená schémy — rozpočet nemá tabuľku (WI 61).
    let n_budget_years = budget_years_written.len();
    if n_budget_years > 0 {
        per_table.push(("budget_year", n_budget_years));
    }
    if n_budget_entries > 0 {
        per_table.push(("budget_entry", n_budget_entries));
    }

    // **WI 348 rez 2:** koľko plánových operácií import NAPLÁNOVAL (nie
    // „koľko riadkov zdroj mal“ — to je súčet `by_repeat_code`). Len
    // nenulový: syntetická `.mmb` kontraktovej fixtúry WI 308 plány nemá a
    // jej report sa nesmie meniť byte-for-byte. D-127: kľúč `plan` nie je
    // meno našej schémy — plán žije v logu (WI 59), tabuľku nemá.
    if plan_report.planned > 0 {
        per_table.push(("plan", plan_report.planned));
    }

    // **WI 389 MR1:** počty per-knihových kurzov. Len nenulové — kontrakt
    // WI 308 (`contracts/finance/mmex/import_commit.json`) je byte-pinned a
    // jeho syntetická `.mmb` žiadne kurzy nemá; zdroj s kurzami dostane
    // počet nový (aditívne, D-69). Kľúč je meno schémy ako u
    // `fin_category`/`fin_tag` — tabuľka `fin_book_rate_history` existuje
    // (V30); D-127 sa týka entít bez tabuľky (`budget_year`, `plan`).
    if n_rate_ops > 0 {
        per_table.push(("fin_book_rate_history", n_rate_ops));
    }

    Ok(ImportPlan {
        batch: batch.to_string(),
        ops,
        per_table,
        not_imported,
        // **WI 348 rez 2:** rozpis plánovej polovice (počty + rozpis per kód
        // + menovité varovania per riadok).
        plan_report,
        header_minor,
        currencies,
        // **WI 369:** model zdroja už bol rozhodnutý vyššie (ambiguity =
        // menovitá chyba); plánu splitov hovorí, ktorý ID priestor
        // `SUBCATEGID` znamená
        legacy_sub_model: has_legacy,
        // **WI 258:** plní [`plan_import`] z náhľadového obsahu WI 256;
        // `build_plan` nečíta náhľad, preto tu ostáva prázdny.
        splits_transfers: SplitsTransfersPlan::default(),
    })
}

/// **(a) DRY-RUN:** to isté čo `preview_mmb` PLUS plán zápisu. Nič
/// nezapisuje — nedotkne sa úložne (volejúci k nej ani neposiela) a zdroj
/// je otvorený read-only (`open_mmb_readonly`).
///
/// **WI 258:** suchý beh navyše UKÁŽE počty splitov a nôh prevodu, ktoré
/// by write-cesta zapísala — [`plan_splits_transfers`] z
/// `splits_preview`/`transfers_preview` WI 256. Bez zápisu: write-cestu
/// splitov (`data.splits`) a väzbu `fin_transfer_link` (V16, D-100 #2)
/// tento rez nedal — schéma sa netýka (verzie 15/12, OP_TYPES 37).
pub fn plan_import(
    file: &MmbFile,
    book_id: &str,
    batch: &str,
    book_base: &str,
) -> Result<(MmbPreview, ImportPlan), ImportError> {
    let preview = preview_mmb(file, batch);
    let mut plan = build_plan(file, book_id, batch, book_base)?;
    plan.splits_transfers = plan_splits_transfers(&preview, &plan, book_id);
    Ok((preview, plan))
}

/// **WI 258 (F19e-2):** zostaví štruktúrovaný **plán** splitov / prevodov
/// zo štruktúrovaného obsahu náhľadu WI 256 (`splits_preview` /
/// `transfers_preview`). Plán je DÁTA — žiadny zápis.
///
/// Karta (2): počty per cieľová entita, menovité ISO kódy mien, invariant
/// `SUM(split.amount) == header.amount` v i64 minor units. Porušenie je
/// HLASný menovitý kód `import_split_sum_mismatch` — preklad zlyhania
/// existujúcej brány F18d `split_sum_mismatch` (`splits.rs:251`), jedna
/// pravda jedno meno (D-64, D-100 #1; žiadna tichá korekcia). Kôš split
/// riadka neplánujeme (D-100 #1: split nemá vlastný kôš, kôš je na
/// transakcii) — HLASNE v `unplannable_splits` ako
/// `split_row_in_trash_reported_only`. Čo bráni zápisu pre chýbajúcu
/// schému, vráti menovito v `blocked_without_schema` (NIE `unwrap`/tichý
/// skip): väzba nôh `fin_transfer_link` (D-100 #2, migrácia V16) nie je v
/// `main` a tento rez ju nedal. Čo schéma dovoľuje, ale tento rez ešte
/// nezapíše, menovito v `not_written_in_slice` (`fin_tx_split`,
/// write-cesta `data.splits` podľa D-100 #1; WI 250 písal len hlavičky —
/// M2 #3083). Prevody: dva `txn_create` legy (±), lebo uzol `txn_transfer`
/// odmieta rovnakú knihu (`accounts.rs:1854`); každý leg nesie mierku
/// **svojho** účta (WI 248, nikdy tiché `2` — WI 222).
pub fn plan_splits_transfers(
    preview: &MmbPreview,
    plan: &ImportPlan,
    book_id: &str,
) -> SplitsTransfersPlan {
    // split riadky zoskupené per hlavička (ploché, bez `WITH RECURSIVE`);
    // riadky v koši sa NEplánujú — split nemá vlastný kôš (D-100 #1),
    // HLASNE menovitý dôvod, nikdy tichý skip
    let mut by_header: std::collections::BTreeMap<i64, Vec<&SplitPreview>> =
        std::collections::BTreeMap::new();
    let mut unplannable: std::collections::BTreeMap<&'static str, usize> =
        std::collections::BTreeMap::new();
    for s in &preview.splits_preview {
        if s.in_trash {
            *unplannable.entry("split_row_in_trash_reported_only").or_insert(0) += 1;
            continue;
        }
        by_header.entry(s.trans_id).or_default().push(s);
    }

    let mut split_rows: Vec<SplitPlanRow> = Vec::new();
    let mut sum_mismatches: Vec<SplitSumMismatch> = Vec::new();

    for (trans_id, rows) in &by_header {
        // (i) všetky sumy čitateľné? Nečitateľná mierka = menovitý dôvod,
        //     NIKDY tichá korekcia ani `unwrap` (D-35, WI 222).
        let readable: Vec<(&SplitPreview, i64)> = rows
            .iter()
            .filter_map(|s| s.amount_minor.map(|m| (*s, m)))
            .collect();
        if readable.len() != rows.len() {
            *unplannable.entry("split_amount_unreadable").or_insert(0) += rows.len();
            continue;
        }
        // (ii) hlavička musí byť v pláne (jej suma v minor units + miera)
        let Some((h_minor, h_code, h_dec)) = plan.header_minor.get(trans_id).cloned() else {
            *unplannable.entry("import_split_header_missing").or_insert(0) += rows.len();
            continue;
        };
        // (iii) INVARIANT: SUM(split.amount) == header.amount (minor units
        //       tej istej meny). Porušenie = HLASný kód (preklad brány
        //       `split_sum_mismatch`, splits.rs:251), splits hlavičky sa
        //       NEplánujú (žiadna tichá korekcia — M2 #3083).
        let sum: i64 = readable.iter().map(|(_, m)| m).sum();
        if sum != h_minor {
            sum_mismatches.push(SplitSumMismatch {
                code: "import_split_sum_mismatch",
                header_trans_id: *trans_id,
                header_minor: Some(h_minor),
                split_sum_minor: Some(sum),
                detail: format!(
                    "CHECKINGACCOUNT_V1 id={trans_id}: súčet splitov {sum} != hlavička {h_minor} (minor units, miera {h_dec} meny {h_code}) — invariant SUM(split.amount)==header.amount porušený; preklad zlyhania brány F18d 'split_sum_mismatch' (splits.rs:251) pred zápisom, import to ticho nekoriguje (D-64, D-100 #1)"
                ),
            });
            *unplannable.entry("import_split_sum_mismatch").or_insert(0) += rows.len();
            continue;
        }
        // (iv) invariant sedí → plánuj riadky (stále LEN plán: write-cestu
        //      `data.splits` tento rez nedal, D-100 #1; poradie `seq`
        //      deterministicky podľa `SPLITTRANSID`)
        for (seq, (s, minor)) in readable.iter().enumerate() {
            let cat_uuid = match (
                s.subcategory_id.filter(|x| *x > 0),
                s.category_id.filter(|x| *x > 0),
            ) {
                // **WI 369:** model zdroja rozhoduje, do ktorého ID
                // priestoru `SUBCATEGID` ukazuje — legacy `SUBCATEGORY_V1`
                // má vlastný priestor (korene a podkategórie s rovnakým id
                // by inak zdieľali UUID), PARENTID model ukazuje na
                // `CATEGORY_V1` (scaffholding WI 258/263 to mapuje)
                (Some(sub), _) if plan.legacy_sub_model => {
                    Some(derived_uuid(book_id, "fin_category_sub", sub))
                }
                (Some(sub), _) => Some(derived_uuid(book_id, "fin_category", sub)),
                (None, Some(cat)) => Some(derived_uuid(book_id, "fin_category", cat)),
                (None, None) => None,
            };
            split_rows.push(SplitPlanRow {
                source_split_id: s.source_id,
                header_trans_id: *trans_id,
                header_tx_uuid: derived_uuid(book_id, "fin_tx", *trans_id),
                seq: seq + 1,
                category_uuid: cat_uuid,
                category_id: s.category_id,
                subcategory_id: s.subcategory_id,
                amount_minor: *minor,
                currency_code: h_code.clone(),
                currency_decimals: h_dec,
            });
        }
    }

    // prevody: pár → dva `txn_create` legy (±), mierka KAŽDÉHO legu z
    // jeho vlastného účta (WI 248); nečitateľná noha = menovitý dôvod
    let mut transfer_pairs: Vec<TransferPlanPair> = Vec::new();
    for t in &preview.transfers_preview {
        let (Some(fm), Some(tm)) = (t.from_amount_minor, t.to_amount_minor) else {
            *unplannable.entry("transfer_leg_amount_unreadable").or_insert(0) += 1;
            continue;
        };
        let from_cur = t.from_currency_id.and_then(|c| plan.currencies.get(&c).cloned());
        let to_cur = t.to_currency_id.and_then(|c| plan.currencies.get(&c).cloned());
        let (Some((fcode, fdec)), Some((tcode, tdec))) = (from_cur, to_cur) else {
            *unplannable.entry("transfer_leg_currency_unresolved").or_insert(0) += 1;
            continue;
        };
        let legs = vec![
            TransferPlanLeg {
                trans_id: t.trans_id,
                tx_uuid: derived_uuid(book_id, "fin_tx", t.trans_id),
                signed_minor: -fm.abs(),
                amount_text: decimal_from_minor(-fm.abs(), fdec),
                currency_code: fcode,
                currency_decimals: fdec,
            },
            TransferPlanLeg {
                trans_id: t.to_trans_id,
                tx_uuid: derived_uuid(book_id, "fin_tx", t.to_trans_id),
                signed_minor: tm.abs(),
                amount_text: decimal_from_minor(tm.abs(), tdec),
                currency_code: tcode,
                currency_decimals: tdec,
            },
        ];
        transfer_pairs.push(TransferPlanPair {
            from_trans_id: t.trans_id,
            to_trans_id: t.to_trans_id,
            legs,
        });
    }

    // HLASNE: čo bráni zápisu — menovité položky, nie tichý skip.
    // **WI 263 (F19e-3) obe prekážky odstránil:**
    // (a) SCHÉMA: `fin_transfer_link` je V16 v rebríčku (tabuľa NÔH podľa
    //     M2 #3243, FIN_SCHEMA_VERSION 16) — väzba nie je blokovaná;
    // (b) WRITE-CESTA: `build_plan` pripája `data.splits` (V6) a
    //     `transfer_link` na `txn_create` — split rows aj nohy páru sa
    //     reálne zapisujú. Suchý beh preto už nič neblokuje; oba zoznamy
    //    zostávajú v štruktúre (aditívne, WI 258) a sú prázdne.
    let blocked_without_schema: Vec<BlockedWithoutSchema> = Vec::new();
    let n_pairs = transfer_pairs.len();
    let not_written_in_slice: Vec<BlockedWithoutSchema> = Vec::new();
    let n_splits = split_rows.len();

    let mut unplannable_splits: Vec<(&'static str, usize)> =
        unplannable.into_iter().collect();
    unplannable_splits.sort_by_key(|(k, _)| *k);

    SplitsTransfersPlan {
        // počty per cieľová entita, ktoré by write-cesta zapísala —
        // vždy prítomné (aj nulové), aby suchý beh UKÁZAL tvar
        per_target: vec![("fin_tx_split", n_splits), ("fin_transaction", n_pairs * 2)],
        split_rows,
        transfer_pairs,
        sum_mismatches,
        blocked_without_schema,
        not_written_in_slice,
        unplannable_splits,
    }
}

/// Primárny cieľový id pre deriváciu `op_id` (WI 250 c). **WI 347:** kľúče
/// štítkových operácií musia byť v zozname — bez `tag_id` by sa `op_id`
/// odvodzovalo z prázdneho reťazca a idempotencia by sa ticho zrútila
/// (všetky štítkové operácie jednej dávky by zdieľali jeden marker; merané
/// na karte, nie čítané). `tag_attach` má dva id (tx_id + tag_id): samo o
/// sebe by sa zrazilo s ďalšou väzbou tej istej transakcie (resp. toho
/// istého štítku), preto je primár ich **zloženka** — `op_id` je potom
/// unikátny per väzba. **WI 348:** `budget_id` MUSÍ byť v zozname a MUSÍ
/// byť PRED `category_id` — `budget_set` nesie obe (kategóriu aj vlastný
/// kľúč). Bez neho by o primárnom id rozhodoval `category_id` a dve
/// rozpočtové položky tej istej kategórie by zdieľali `op_id` → druhá by
/// sa pri importe ticho preskočila (defekt, ktorý dokumentuje sesterská
/// karta WI 347).
fn op_primary_id(spec: &OpSpec) -> String {
    let Some(o) = spec.data.as_object() else {
        return String::new();
    };
    if spec.op_type == "tag_attach" {
        let tx = o.get("tx_id").and_then(Value::as_str).unwrap_or("");
        let tag = o.get("tag_id").and_then(Value::as_str).unwrap_or("");
        return format!("{tx}\u{1f}{tag}");
    }
    // **WI 348 rez 2:** `plan_id` je v zozname a je PRED `account_id` —
    // `plan_create` nesie obe. Bez neho by o primárnom id rozhodoval
    // `account_id` a všetky plány tého istého účtu by zdieľali jeden
    // `op_id` → druhý a ďalší plán tej istej dávky by sa pri importe ticho
    // preskočil (presne ten defekt, ktorý dokumentuje WI 347 pre
    // `budget_id`).
    // **WI 389 MR1:** `rate_id` je v zozname — `book_rate_upsert` nesie
    // iba jeho (plus pair/date/rate/source); bez neho by všetky kurzy
    // tej istej dávky mali jeden `op_id` a druhý by sa pri importe ticho
    // preskočil (ten istý defekt ako WI 347 pre `budget_id`).
    ["rate_id", "plan_id", "budget_id", "tx_id", "account_id", "category_id", "payee_id", "tag_id"]
        .iter()
        .find_map(|k| o.get(*k).and_then(Value::as_str))
        .unwrap_or("")
        .to_string()
}

// ============================================================================
// **WI 354 (F19c BE):** import MMEX `.mmb` + ZIP priečinka príloh.
//
// MMEX drží súbory príloh MIMO databázu (doc 1019 §3.16) — v `ATTACHMENT_V1`
// sú len referencie. Karta chce pri importe prijať aj ZIP priečinka,
// spárovať položky s referenciami a súbory uložiť **existujúcou** cestou
// príloh: operácia `attachment_add` (WI 58) + media vrstva (trieda 3 po
// povýšení, kvóta knihy bránou `attachments::gate`). Žiadna nová tabuľka,
// žiadna migrácia, žiadny nový op typ (D-100): `attachment_add` je v
// `OP_TYPES` už dnes a undo ho kompenzuje cez `import_undo` (WI 300) —
// bielej listine `UNDO_TARGET_TYPES` pribudol práve tento typ.
//
// Párovacie pravidlo (D-37 — jediné miesto v repozitári):
//  1. referencie len s `REFTYPE = 'Transaction'` — `fin_attachment` viaže
//     prílohu na transakciu; Stock/Asset/Payee/… cieľ nemajú → menovité
//     varovanie `attachment_reftype_unsupported`;
//  2. párovanie podľa **basename** ZIP položky == `ATTACHMENT_V1.FILENAME`
//     (MMEX ukladá v DB basename; priečinková štruktúra v ZIP je zbalenie
//     priečinka, nie informácia); 0 kandidátov = `attachment_file_missing`
//     (karta: varovanie, nie chyba — zvyšok dávky sa napíše), > 1 =
//     `attachment_ambiguous` (nehádame);
//  3. cieľová transakcia: `REFID` → `CHECKINGACCOUNT_V1`; chýba =
//     `attachment_tx_not_found`, v koši (`DELETEDTIME`) =
//     `attachment_tx_trashed` (brána `attachment_add` by aj tak odmietla —
//     varovanie ju len nepredbieha rollbackom), `Transfer` =
//     `attachment_transfer_unbound` (import rozdeľuje prevod na dve nohy
//     `fin_tx_from`/`fin_tx_to` a karta nedeklaruje, ktorá noha prílohu
//     nesie — hádať nebudeme);
//  4. veľkosti: prázdny súbor = `attachment_empty_file` (`attachment_add`
//     vyžaduje `size > 0`), nad limit `attachment_max_bytes` =
//     `attachment_too_large` — oboje varovanie, nie rollback (rovnaká
//     rodina stavov ako chýbajúci súbor).
//
// `op_id` operácií príloh derivuje `(book_id, "attachment_add",
// attachment_id, fingerprint zdroja + fingerprint ZIP-u)` — doktrína WI 254
// (N1): iný obsah príloh = iný `op_id`, import sa nesmie tváriť
// idempotentným, keď sa zmenil ZIP. Kolízia s existujúcou prílohou iného
// obsahu padá hlasno na UNIQUE (`import_conflict_with_existing_data`).
// ============================================================================

/// **WI 354:** podklad média pre jednu operáciu `attachment_add` — bajty,
/// ktoré write-cesta vloží do media vrstvy (trieda 0, autor operácie) SKÔR
/// než brána `attachment_add` operáciu pustí (brána očakáva presne ten
/// stav, aký by po upload-e cez `POST /media`-created riadok videla).
pub(crate) struct MediaPrep {
    pub attachment_id: String,
    pub media_id: String,
    pub bytes: Vec<u8>,
    pub mime: String,
}

/// **WI 354:** výsledok párovania ZIP s `ATTACHMENT_V1`.
pub(crate) struct AttachmentPlan {
    pub ops: Vec<OpSpec>,
    pub media: Vec<MediaPrep>,
    pub report: AttachmentReport,
}

/// Kontext médií pre [`apply_plan_with_media`] — zväzok parametrov, aby
/// signatúra write-cesty ostala krátka (zväzok parametrov; `#[allow]` na
/// `too_many_arguments` má v repozitári precedens vo testoch).
pub(crate) struct ImportMedia<'a> {
    /// Odtlačok obsahu ZIP — sú časť derivácie `op_id` operácií
    /// `attachment_add` (doktrína WI 254: zmena obsahu = nový `op_id`).
    pub zip_fingerprint: &'a str,
    /// podklady média per príloha (kľúč `attachment_id`)
    pub media: &'a [MediaPrep],
    /// media runtime: adresár blobov + TTL pominuteľného riadku
    pub rt: &'a crate::media::MediaRuntime,
}

/// **WI 354:** deterministický odtlačok obsahu ZIP — do derivácie `op_id`
/// operácií príloh. Kanonický = poradie položiek v ZIP + cesta + dĺžka +
/// BLAKE3 bajtov (poradie vkladania nie je obsah, ale poradie položiek v
/// ZIP je pevná časť identity archívu — ten istý súbor dáva ten istý
/// odtlačok). Doménový prefix ako pri `entries_checksum`
/// (`finance_att_backup`) — iný kontext nesmie zdielať priestor.
fn attachments_fingerprint(zip: &MmexAttachmentsZip) -> String {
    let mut h = blake3::Hasher::new();
    h.update(b"myhsn-wi354-mmex-attachments-zip-v1\n");
    for e in &zip.entries {
        h.update(e.path.as_bytes());
        h.update(&[0x1f]);
        h.update(&(e.bytes.len() as u64).to_le_bytes());
        h.update(blake3::hash(&e.bytes).as_bytes());
    }
    h.finalize().to_hex().to_string()
}

/// **WI 354:** spáruj `ATTACHMENT_V1` zdroja s položkami ZIP a zostav
/// operácie `attachment_add` + podklady média. Čistá funkcia nad čítaním
/// zdroja (READ_ONLY) — nič sa nezapisuje; zápis robí až
/// [`apply_plan_with_media`].
fn plan_attachment_ops(
    file: &MmbFile,
    book_id: &str,
    zip: &MmexAttachmentsZip,
    limits: &ModuleLimits,
) -> Result<AttachmentPlan, ImportError> {
    let conn = file.connection();
    let mut report = AttachmentReport {
        entries: zip.entries.len(),
        referenced: 0,
        imported: 0,
        warnings: Vec::new(),
    };
    let mut ops: Vec<OpSpec> = Vec::new();
    let mut media: Vec<MediaPrep> = Vec::new();

    if !table_exists(conn, "ATTACHMENT_V1") {
        // Zdroj nema tabuľku príloh — ZIP nemôže mať referencie; ich
        // nepárovanie sa hlási menovito (nikdy ticho).
        if !zip.entries.is_empty() {
            report.warnings.push(format!(
                "attachment_unpaired: {} ZIP položiek bez referencie v ATTACHMENT_V1 (zdroj nemá tabuľku príloh) — neimportujú sa",
                zip.entries.len()
            ));
        }
        return Ok(AttachmentPlan { ops, media, report });
    }

    // basename → indexy ZIP položiek (párovanie podľa mena súboru, D-37)
    let mut by_name: std::collections::BTreeMap<String, Vec<usize>> =
        std::collections::BTreeMap::new();
    for (i, e) in zip.entries.iter().enumerate() {
        by_name
            .entry(crate::modules::finance_mmex_attachments::entry_base_name(&e.path).to_string())
            .or_default()
            .push(i);
    }
    let mut used = vec![false; zip.entries.len()];

    let max_blob = limits
        .get(super::attachments::LIMIT_MAX_BYTES)
        .unwrap_or(super::attachments::DEFAULT_ATTACHMENT_MAX_BYTES);

    // **WI 521:** stĺpce sa čítajú z MENA (`open_table` + `RowReader`), nie
    // po pozícii — ID riadku `.mmb` sa nedomýšľa poradím schémy.
    let tcols = col_names(conn, "ATTACHMENT_V1");
    let att_idc = pick_col(&tcols, &["ATTACHMENTID"]).ok_or_else(|| {
        ImportError::new(
            "mmex_row_id_missing",
            "ATTACHMENT_V1 nemá stĺpec ATTACHMENTID — referencing príloh sa nedá čítať",
        )
    })?;
    let (mut att_stmt, att_rr) = open_table(conn, "ATTACHMENT_V1", att_idc)?;
    let att_rows = att_stmt
        .query_map([], |r| {
            Ok((
                att_rr.i64v(r, "ATTACHMENTID"),
                att_rr.text(r, "REFTYPE").unwrap_or_default(),
                att_rr.i64v(r, "REFID"),
                att_rr.text(r, "DESCRIPTION"),
                att_rr.text(r, "FILENAME"),
            ))
        })
        .map_err(|e| ImportError::new("mmex_unreadable", format!("ATTACHMENT_V1: {e}")))?;

    // **WI 521:** lookup transakcie REFID likewise named reads.
    let ccols = col_names(conn, "CHECKINGACCOUNT_V1");
    let txn_idc = txn_id_column(&ccols).ok_or_else(|| {
        ImportError::new(
            "mmex_txn_row_invalid",
            "CHECKINGACCOUNT_V1 nemá stĺpec TRANSID — referencie príloh sa nedajú overiť",
        )
    })?;
    let mut tx_stmt = conn
        .prepare(&format!(
            "SELECT * FROM CHECKINGACCOUNT_V1 WHERE \"{txn_idc}\" = ?1"
        ))
        .map_err(|e| ImportError::new("mmex_unreadable", format!("CHECKINGACCOUNT_V1: {e}")))?;
    let tx_cols: Vec<String> = tx_stmt
        .column_names()
        .map(|c| c.to_string())
        .collect();
    let tx_rr = RowReader { cols: tx_cols };

    for att_row in att_rows {
        let (att_id_v, ref_type, ref_id_v, description, file_name) = att_row
            .map_err(|e| ImportError::new("mmex_unreadable", format!("ATTACHMENT_V1: {e}")))?;
        let (att_id, ref_id) = match (att_id_v, ref_id_v) {
            (Some(a), Some(rf)) => (a, rf),
            _ => {
                return Err(ImportError::new(
                    "mmex_row_id_missing",
                    "ATTACHMENT_V1: riadok bez čitateľného ATTACHMENTID/REFID",
                ))
            }
        };
        let file_name = file_name.ok_or_else(|| {
            ImportError::new(
                "mmex_unreadable",
                format!("ATTACHMENT_V1 id={att_id}: chýba FILENAME (párovanie ho potrebuje)"),
            )
        })?;
        report.referenced += 1;

        // (1) reftype — `fin_attachment` viaže len transakcie
        if ref_type != "Transaction" {
            report.warnings.push(format!(
                "attachment_reftype_unsupported: ATTACHMENTID {att_id} REFTYPE {ref_type:?} — prílohy viažeme len na transakcie (Stock/Asset/Payee/… cieľ v MyHood nemajú); neimportuje sa"
            ));
            continue;
        }

        // (2) párovanie podľa basename == FILENAME
        let candidates: &[usize] = by_name.get(&file_name).map(Vec::as_slice).unwrap_or(&[]);
        match candidates.len() {
            0 => {
                report.warnings.push(format!(
                    "attachment_file_missing: ATTACHMENTID {att_id} '{file_name}' — ZIP priečinok príloh neobsahuje tento súbor; zvyšok dávky sa napíše (karta WI 354: varovanie, nie chyba)"
                ));
                continue;
            }
            1 => {}
            n => {
                report.warnings.push(format!(
                    "attachment_ambiguous: ATTACHMENTID {att_id} '{file_name}' — ZIP má {n} položiek s týmto menom; nerozhadzuje, ktorá je ktorá; neimportuje sa"
                ));
                continue;
            }
        }
        let idx = candidates[0];
        used[idx] = true;
        let entry = &zip.entries[idx];

        // (3) veľkosti — varovanie, nie rollback (rodina stavov karty)
        if entry.bytes.is_empty() {
            report.warnings.push(format!(
                "attachment_empty_file: ATTACHMENTID {att_id} '{file_name}' — prázdny súbor (príloha vyžaduje veľkosť > 0); neimportuje sa"
            ));
            continue;
        }
        if entry.bytes.len() as i64 > max_blob {
            report.warnings.push(format!(
                "attachment_too_large: ATTACHMENTID {att_id} '{file_name}' — {} B prekračuje limit prílohy {max_blob} B; neimportuje sa",
                entry.bytes.len()
            ));
            continue;
        }

        // (4) cieľová transakcia REFID (named reads — WI 521)
        let txn: Option<(Option<String>, Option<String>)> = tx_stmt
            .query_row(params![ref_id], |r| {
                Ok((tx_rr.text(r, "TRANSCODE"), tx_rr.text(r, "DELETEDTIME")))
            })
            .optional()
            .map_err(|e| {
                ImportError::new("mmex_unreadable", format!("CHECKINGACCOUNT_V1: {e}"))
            })?;
        let Some((transcode, deleted)) = txn else {
            report.warnings.push(format!(
                "attachment_tx_not_found: ATTACHMENTID {att_id} REFID {ref_id} — zdroj nemá takú transakciu (prasknutá referencia); neimportuje sa"
            ));
            continue;
        };
        if deleted.as_deref().is_some_and(|d| !d.trim().is_empty()) {
            report.warnings.push(format!(
                "attachment_tx_trashed: ATTACHMENTID {att_id} — transakcia {ref_id} je v koši zdroja (DELETEDTIME); prílohu na zamietnutú transakciu viazať nemôžeme (brána `tx_trashed`); neimportuje sa"
            ));
            continue;
        }
        if transcode.as_deref() == Some("Transfer") {
            report.warnings.push(format!(
                "attachment_transfer_unbound: ATTACHMENTID {att_id} — transakcia {ref_id} je prevod; import ho rozdelil na dve nohy (fin_tx_from/fin_tx_to) a karta nedeklaruje, ktorá noha prílohu má niesť; nehádame — neimportuje sa"
            ));
            continue;
        }
        let tx_id = derived_uuid(book_id, "fin_tx", ref_id);

        // (5) meno — DESCRIPTION, fallback FILENAME; obe strážil zdieľaný
        // validátor tvaru (jedno pravidlo mena, D-37)
        let name = match super::attachments::valid_attachment_name(
            &json!({ "name": description.as_deref().unwrap_or("") }),
            "name",
        ) {
            Ok(n) => n,
            Err(_) => match super::attachments::valid_attachment_name(
                &json!({ "name": file_name.as_str() }),
                "name",
            ) {
                Ok(n) => n,
                Err(e) => {
                    report.warnings.push(format!(
                        "attachment_name_invalid: ATTACHMENTID {att_id} — {}: neimportuje sa", e.reason
                    ));
                    continue;
                }
            },
        };

        // (6) operácia + podklad média
        // **WI 354:** v4 tvar kvôli strážam tvaru `attachment_add` (viď
        // [`derived_uuid_v4`]).
        let attachment_id = derived_uuid_v4(book_id, "fin_attachment", att_id);
        let media_id = to_hex(&crate::auth::random_32());
        let mime = "application/octet-stream".to_string();
        ops.push(OpSpec {
            op_type: "attachment_add",
            data: json!({
                "attachment_id": attachment_id,
                "tx_id": tx_id,
                "media_id": media_id,
                "name": name,
                "mime": mime,
                "size": entry.bytes.len() as i64,
            }),
        });
        media.push(MediaPrep {
            attachment_id,
            media_id,
            bytes: entry.bytes.clone(),
            mime,
        });
        report.imported += 1;
    }

    // položky ZIP, ktoré nemá kedy viaznuť — nikdy ticho
    let unpaired = used.iter().filter(|u| !**u).count();
    if unpaired > 0 {
        report.warnings.push(format!(
            "attachment_unpaired: {unpaired} ZIP položiek bez referencie v ATTACHMENT_V1 (readme súborov priečinka, cudzie súbory) — neimportujú sa"
        ));
    }
    Ok(AttachmentPlan { ops, media, report })
}

/// **WI 354:** vlož pominuteľný media riadok (trieda 0) pre prílohu importu
/// a zapíš jej blob — presne tak, ako by ho vložil upload cez `POST /media`, len vo
/// vnútri importnej transakcie. Brána `attachment_add` potom vidí riadok,
/// ktorý by videla pri živom uploadi (class 0, autor operácie, `size` sedí,
/// `expires_at` v budúcnosti) a povýší ho na triedu 3 svojou aplikáciou.
///
/// Blob píšeme ATOMICKY (tmp → fsync → rename — ten istý vzor ako
/// `finance_att_backup::store_att_blob`). Ak importná transakcia zroluje,
/// riadok v `media` zmizne s ňou a súbor na disku ostáva ako sirota —
/// startup sweep (`media::sweep_orphans`) maže `.bin` bez riadku v `media`
/// (D-33: pád medzi zápisom súboru a commitom je jeho existujúci model).
fn insert_media_for_import(
    tx: &rusqlite::Transaction,
    ctx: &ImportMedia<'_>,
    author: &[u8; 32],
    prep: &MediaPrep,
) -> Result<(), StoreError> {
    let hash = *blake3::hash(&prep.bytes).as_bytes();
    let size = prep.bytes.len() as i64;
    let existing: Option<(i64, Vec<u8>)> = tx
        .query_row(
            "SELECT size, hash FROM media WHERE id = ?1",
            params![prep.media_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((esize, ehash)) = existing {
        if esize == size && ehash == hash {
            // rovnaký obsah pod tým istým id — idempotentné (re-play)
            return Ok(());
        }
        return Err(sql_err(format!(
            "import_attachments_media_conflict: media {} už existuje s iným obsahom — prepísanie cudzieho blobu je zakázané",
            prep.media_id
        )));
    }
    super::super::finance_att_backup::store_att_blob(ctx.rt, &prep.media_id, &prep.bytes)
        .map_err(|e| {
            sql_err(format!(
                "import_attachments_blob_write_failed: zápis blobu {} zlyhal: {e}",
                prep.media_id
            ))
        })?;
    let now = now_secs() as i64;
    let expires_at = now.saturating_add(ctx.rt.ephemeral_ttl_secs as i64);
    tx.execute(
        "INSERT INTO media (id, account_id, size, hash, created_at, expires_at, class, mime) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7)",
        params![
            prep.media_id,
            author.as_slice(),
            size,
            hash.as_slice(),
            now,
            expires_at,
            prep.mime,
        ],
    )?;
    Ok(())
}

/// **(b) WRITE:** všetky operácie plánu idú cez append do ledger kanála +
/// `parse_op` + `gate_op` + `apply_op` v **jednej** SQLite transakcii
/// (vzor `rest_accounts::submit_core`). **(c)** deterministické `op_id` +
/// marker `fin_applied_op` → druhý import preskočí každú operáciu pred
/// appendom (0 nových riadkov v `records` aj v projekcii). **(d)** akákoľvek
/// chyba zroluje celú transakciu.
/// **WI 389 MR1 (rozhodnutie director-a #6783 bod 6):** base menu **knihy**
/// (`fin_book.currency`) pre `build_plan` — kurzy sa plannerujú v base mene
/// knihy, write-cesta si ho číta sama, lebo `build_plan` je read-only nad
/// súborom a úložniu nevidí. Jedno pravidlo pre obe write-cesty (`import_mmb`
/// aj `import_mmb_with_attachments`, D-37): ak kniha neexistuje (alebo sa
/// nedá prečítať), zlyhá sa **rovnakým menovitým kódom a vetou ako
/// `apply_plan`** — stráž `wi312_*` drží D-127 obálku: kód sa v detaili
/// neopakuje a rollbacková veta zostáva.
fn book_base_for_plan(store: &SharedStore, book_id: &str) -> Result<String, ImportError> {
    let guard = lock(store);
    let currency = super::book_row(guard.read_conn(), book_id)
        .ok()
        .flatten()
        .and_then(|book| book["currency"].as_str().map(str::to_string));
    currency.ok_or_else(|| {
        ImportError::new(
            "book_not_found",
            "kniha neexistuje — celá transakcia bola vrátená (žiadne polozapísané dáta)",
        )
    })
}

pub fn import_mmb(
    store: &SharedStore,
    limits: &ModuleLimits,
    author_account: &[u8; 32],
    book_id: &str,
    file: &MmbFile,
    batch: &str,
) -> Result<ImportOutcome, ImportError> {
    // **WI 564:** bez priebehu — tú istú write-cestu volá aj commit s
    // priebehom ([`import_mmb_with_progress`]); správanie sa nemení.
    import_mmb_with_progress(store, limits, author_account, book_id, file, batch, None)
}

/// **WI 564 (MYHSN-94 medzera):** import `.mmb` s priebehom v % —
/// zrkadlo [`import_mmb`] plus `progress` sink, ktorý dostáva
/// `(pct, processed, total)` po každom prekročení percentuálnej hranice
/// (monotónne, posledná udalosť úspechu = 100 %). Sink je v procese —
/// doručenie klientom rieši commit handler cez existujúci WS push
/// (`finance_import_progress`), nie táto knižnica: write-cesta ostáva
/// bez znalosti o transporte (D-37, jedna write-cesta pre všetky zdroje).
pub fn import_mmb_with_progress(
    store: &SharedStore,
    limits: &ModuleLimits,
    author_account: &[u8; 32],
    book_id: &str,
    file: &MmbFile,
    batch: &str,
    progress: Option<&mut dyn FnMut(u8, usize, usize)>,
) -> Result<ImportOutcome, ImportError> {
    // **WI 389 MR1:** kurzy sa ukladajú v base mene **knihy** — base súboru
    // sa v nej porovnáva a pri odlišnosti sa kurzy prepočítajú cez mostný
    // kurz z importu, inak import zlyhá hlasno (vid [`book_base_for_plan`]).
    let book_base = book_base_for_plan(store, book_id)?;
    let plan = build_plan(file, book_id, batch, &book_base)?;
    // **(c+) WI 254:** fingerprint obsahu zdroja vstupuje do derivácie
    // `op_id` — bez neho by cross-file import (iný `.mmb`, rovnaké ID)
    // ticho preskočil transakcie. Počíta sa PRED uzamknutím úložne.
    let fingerprint = source_fingerprint(file)?;
    let (applied, skipped) = apply_plan(
        store,
        limits,
        author_account,
        book_id,
        batch,
        &plan.ops,
        &fingerprint,
        progress,
        &[],
    )?;
    Ok(ImportOutcome {
        applied,
        skipped_already_applied: skipped,
        plan,
        content_fingerprint: fingerprint,
        // **WI 354:** raw `.mmb` cesta bez ZIP report príloh nemá — pole
        // `attachments` sa v odpovedi vôbec neobjaví (D-69, kontrakt WI 308).
        attachments: None,
    })
}

/// **WI 354 (F19c BE):** import `.mmb` + ZIP priečinka príloh — zrkadlo
/// [`import_mmb`] plus párovanie [`plan_attachment_ops`] a media podklady
/// pre operácie `attachment_add`. Zápis ostáva tá istá atomická write-cesta
/// ([`apply_plan_with_media`]): jedna SQLite transakcia, idempotencia cez
/// `op_id` + `fin_applied_op`, rollback pri akejkoľvek chybe.
///
/// Karta (acceptance criteria):
/// - chýbajúci súbor = **menovité varovanie** v reporte (`AttachmentReport::
///   warnings`), nie chyba — zvyšok dávky sa napíše;
/// - zip-slip a veľkosť ZIP stráži už [`super::finance_mmex_attachments::
///   parse_attachments_zip`] skôr, než sa sem dostane (hlasné kódy, D-64);
/// - `import/undo` odstraňuje aj importované prílohy — `attachment_add` je
///   v [`UNDO_TARGET_TYPES`] a kompenzácia maže riadok `fin_attachment` aj
///   media riadok (blob na disku uprace startup sweep, D-33).
#[allow(clippy::too_many_arguments)] // zrkadlo `import_mmb` + ZIP + media runtime
pub fn import_mmb_with_attachments(
    store: &SharedStore,
    limits: &ModuleLimits,
    author_account: &[u8; 32],
    book_id: &str,
    file: &MmbFile,
    batch: &str,
    zip: &MmexAttachmentsZip,
    media_rt: &crate::media::MediaRuntime,
) -> Result<ImportOutcome, ImportError> {
    // **WI 564:** bez priebehu — zrkadlo s priebehom je
    // [`import_mmb_with_attachments_progress`].
    import_mmb_with_attachments_progress(
        store,
        limits,
        author_account,
        book_id,
        file,
        batch,
        zip,
        media_rt,
        None,
    )
}

/// **WI 564 (MYHSN-94 medzera):** ZIP cesta importu `.mmb` s priebehom
/// v % — zrkadlo [`import_mmb_with_progress`] pre vetvu s prílohami;
/// write-cesta je tá istá ([`apply_plan_with_media`]), priebeh má tú istú
/// zmluvu (`(pct, processed, total)`, monotónne, 100 % len po úspechu).
#[allow(clippy::too_many_arguments)] // zrkadlo `import_mmb` + ZIP + media runtime + priebeh
pub fn import_mmb_with_attachments_progress(
    store: &SharedStore,
    limits: &ModuleLimits,
    author_account: &[u8; 32],
    book_id: &str,
    file: &MmbFile,
    batch: &str,
    zip: &MmexAttachmentsZip,
    media_rt: &crate::media::MediaRuntime,
    progress: Option<&mut dyn FnMut(u8, usize, usize)>,
) -> Result<ImportOutcome, ImportError> {
    // **WI 389 MR1:** tá istá write-cesta kurzy planneruje v base mene
    // knihy ako [`import_mmb`] (vid [`book_base_for_plan`]) — ZIP cesta sa
    // líši len prílohami, nie kontextom meny.
    let book_base = book_base_for_plan(store, book_id)?;
    let mut plan = build_plan(file, book_id, batch, &book_base)?;
    let fingerprint = source_fingerprint(file)?;
    let zip_fingerprint = attachments_fingerprint(zip);
    let AttachmentPlan {
        mut ops,
        media,
        report,
    } = plan_attachment_ops(file, book_id, zip, limits)?;
    // `fin_attachment` je cieľová tabuľka — počet do `per_table` (aditívne:
    // kľúč vzniká len na ZIP ceste, kontrakt raw `.mmb` sa nemení, D-69).
    plan.per_table.push(("fin_attachment", report.imported));
    plan.ops.append(&mut ops);
    let ctx = ImportMedia {
        zip_fingerprint: &zip_fingerprint,
        media: &media,
        rt: media_rt,
    };
    let (applied, skipped) = apply_plan_with_media(
        store,
        limits,
        author_account,
        book_id,
        batch,
        &plan.ops,
        &fingerprint,
        Some(&ctx),
        progress,
        &[],
    )?;
    Ok(ImportOutcome {
        applied,
        skipped_already_applied: skipped,
        plan,
        content_fingerprint: fingerprint,
        attachments: Some(report),
    })
}

/// **WI 345:** write-cesta plánu — **jediné** miesto pravidla „append →
/// `parse_op` → `gate_op` → `apply_op` v jednej SQLite transakcii,
/// idempotencia cez deterministické `op_id` + marker `fin_applied_op`“.
/// Dovtedy ho mal len `import_mmb`; CSV commit potrebuje zapisovať iný
/// zdroj tou istou cestou a opsť pravidla do druhého modulu by bola druhá
/// kópia (D-37). `import_mmb` preto volá túto funkciu — jeho správanie sa
/// nemení, stráže WI 250/255/300/347 merajú tú istú cestu.
///
/// `fingerprint` je kanonický odtlačok **zdroja** (obsah `.mmb`, alebo
/// bajty CSV súboru — WI 345): `(book_id, op_type, primárne cieľové id,
/// fingerprint)` derivuje `op_id`, takže druhý import toho istého zdroja
/// preskočí každú operáciu pred appendom (0 nových riadkov) a zdroj s iným
/// obsahom padne hlasne na UNIQUE v projekcii.
#[allow(clippy::too_many_arguments)] // zrkadlo write-cesty + priebeh (WI 564)
pub(crate) fn apply_plan(
    store: &SharedStore,
    limits: &ModuleLimits,
    author_account: &[u8; 32],
    book_id: &str,
    batch: &str,
    ops: &[OpSpec],
    fingerprint: &str,
    progress: Option<&mut dyn FnMut(u8, usize, usize)>,
    rule_uses: &[(usize, String)],
) -> Result<(usize, usize), ImportError> {
    // **WI 354:** raw cesta (`.mmb` bez ZIP, CSV, QIF, OFX) volá tú istú
    // write-cestu bez media kontextu — správanie sa nemení (stráže
    // WI 250/255/300/345/346 merajú tú istú vetvu).
    // **WI 564:** `progress` je `None` pre všetky volania mimo `.mmb`
    // commitu (CSV/QIF/OFX) — write-cesta je jedna (D-37), priebeh má
    // len vetva, ktorá ho aj reportuje.
    // **WI 569 rez 2:** `rule_uses` putuje len z CSV commitu; ostatné
    // formáty posielajú prázdne pole (no-op).
    apply_plan_with_media(
        store,
        limits,
        author_account,
        book_id,
        batch,
        ops,
        fingerprint,
        None,
        progress,
        rule_uses,
    )
}

/// **WI 354:** write-cesta plánu s media kontextom pre operácie
/// `attachment_add` — to isté pravidlo ako [`apply_plan`] (jedna SQLite
/// transakcia, idempotencia, rollback), plus dva kroky šité na prílohy:
///  1. `op_id` operácií `attachment_add` derivuje z fingerprintu zdroja
///     **a** fingerprintu ZIP (`ImportMedia::zip_fingerprint`) — doktrína
///     WI 254 (N1): zmena obsahu príloh nesmie vyzerať ako idempotentný
///     preskok;
///  2. pred appendom operácie `attachment_add` sa vloží pominuteľný media
///     riadok + blob (`insert_media_for_import`) — brána `attachment_add`
///     potom vidí presne ten stav, aký by videla po upload-e cez `POST /media`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_plan_with_media(
    store: &SharedStore,
    limits: &ModuleLimits,
    author_account: &[u8; 32],
    book_id: &str,
    batch: &str,
    ops: &[OpSpec],
    fingerprint: &str,
    import_media: Option<&ImportMedia<'_>>,
    mut progress: Option<&mut dyn FnMut(u8, usize, usize)>,
    rule_uses: &[(usize, String)],
) -> Result<(usize, usize), ImportError> {
    let author = to_hex(author_account);
    let mut store = lock(store);
    // **WI 564 (MYHSN-94 medzera):** priebeh importu v % — sink dostáva
    // `(pct, processed, total)` po každom prekročení percentuálnej
    // hranice (monotónne nerastúci priestup, posledná udalosť na úspech
    // je 100 %). `processed` počíta operácie dávky VRÁTANE idempotentne
    // preskočených — pre FE je to „spracovaných riadkov“, nie „nových“.
    // Percentá sa počítajú z CELKÉHO plánu, nie z transakcie: transakcia
    // je atomická (D-35), takže priebeh je informácia o práci, nie o
    // viditeľnom stave DB — pri zlyhaní sa nepošle finálne 100 % (celá
    // transakcia sa vrátila).
    let total = ops.len();
    let mut last_pct: u8 = 0;
    // **WI 569 rez 2 (MYHSN-102):** index `(op idx → rule_id)` pre
    // idempotentného `use_count`. Map sa strojí len keď plán vôbec
    // použil pravidlo (CSV build_plan); `.mmb`/QIF/OFX posielajú prázdne
    // pole a táto vetva je pre nich no-op.
    let rule_use_map: std::collections::HashMap<usize, &str> =
        rule_uses.iter().map(|(i, r)| (*i, r.as_str())).collect();
    let outcome = store
        .transactional(|tx| -> Result<(usize, usize), StoreError> {
            let ch = book_channel_id(tx, book_id)?
                .ok_or_else(|| sql_err("book_not_found: kniha neexistuje"))?;
            let mut applied = 0usize;
            let mut skipped = 0usize;
            for (idx, spec) in ops.iter().enumerate() {
                // **WI 564:** na začiatku iterácie `idx` reportuje priebeh
                // po `idx` hotových operáciách (pri `idx == 0` je to 0 % —
                // počiatočná udalosť priebehu). Hranice percent sa
                // posúvajú monotónne; opakovanie tej istej percentuálnej
                // hodnoty sa nemôže stať (pct je prísne nerastúce).
                if let Some(progress) = progress.as_mut() {
                    let pct = ((idx * 100) / total) as u8;
                    if pct > last_pct {
                        last_pct = pct;
                        progress(pct, idx, total);
                    } else if idx == 0 {
                        // prvá udalosť aj keď je pct 0 (total > 0)
                        progress(0, 0, total);
                    }
                }
                let primary = op_primary_id(spec);
                // **WI 354:** `op_id` operácií `attachment_add` derivuje z
                // fingerprintu zdroja A ODTLAČOK ZIP-U (doktrína WI 254 N1:
                // zmena obsahu príloh sa nesmie tváriť ako idempotentný
                // preskok — iný ZIP = iné `op_id` = nová operácia).
                let op_id = match (spec.op_type == "attachment_add", import_media) {
                    (true, Some(im)) => import_op_id(
                        book_id,
                        spec.op_type,
                        &primary,
                        &format!("{fingerprint}\x1f{}", im.zip_fingerprint),
                    ),
                    _ => import_op_id(book_id, spec.op_type, &primary, fingerprint),
                };
                // **(c) idempotencia cez existujúci mechanizmus D-35:**
                // marker v `fin_applied_op` = operácia je už aplikovaná.
                // Preskakujeme PRED appendom, aby druhý import nepridal ani
                // záznam do logu (hustota: 0 nových riadkov v KAŽDEJ
                // zapísanej tabuľke).
                let seen = tx
                    .query_row(
                        "SELECT 1 FROM fin_applied_op WHERE op_id = ?1",
                        params![op_id],
                        |r| r.get::<_, i64>(0),
                    )
                    .optional()?;
                if seen.is_some() {
                    skipped += 1;
                    continue;
                }
                // **WI 569 rez 2 (MYHSN-102):** idempotentný inkrement
                // `use_count` pravidla, ktoré plán pri tomto operátore
                // použil (dizajn doc #7135). Stojí AŽ ZA preskokom
                // `fin_applied_op`, takže replay tej istej dávky
                // nepriráta dvakrát (D-35). `version` sa nezvíša —
                // `use_count` je štatistický počítadlo, nie obsah, a
                // zvýšenie by robilo z concurrentnej editácie pravidla
                // fantómový konflikt verzie. Undo ho neodčítava
                // (D-09: história použitia ostáva). Ak pravidlo medzi
                // plánom a zápisom zmizlo, UPDATE nezasiahne
                // žiadny riadok — ticho, lebo ide o počítadlo, nie o
                // tvrdenie o stave knihy.
                if let Some(rule_id) = rule_use_map.get(&idx) {
                    tx.execute(
                        "UPDATE fin_rule SET use_count = use_count + 1 \
                         WHERE book_id = ?1 AND rule_id = ?2",
                        params![book_id, rule_id],
                    )?;
                }
                let mut data = Map::new();
                if let Value::Object(o) = &spec.data {
                    for (k, v) in o {
                        data.insert(k.clone(), v.clone());
                    }
                }
                // **WI 300 (G5e, #3809):** každá operácia dávky nesie vo
                // svojich `data` identitu dávky. Bez nej by log nevedel, čo
                // k dávke patrí — undo by hľadal v tabuľke (druhá kópia
                // pravdy, D-100) alebo v poradí (krehké). Kľúč je aditívny:
                // pripúšťa ho `validate_shape` týchto 8 typov na živej ceste
                // a v `ParseMode::Replay` sa neznáme kľúče ignorujú
                // (`reject_unknown_keys`, accounts.rs:603 — overené), takže
                // staré logy bez neho sa replaynú bez zmeny (podmienka 7).
                // **WI 347:** kľúč nesú aj štítkové operácie (`tag_create`,
                // `tag_update`, `tag_attach`) — `tags::validate_shape`
                // neznáme kľúče neodmieta vôbec (tags.rs:115 — zdokumentované),
                // takže aditívny kľúč prechádza živou cestou bez oslabenia
                // akýchkoľvek iných strážij.
                data.insert(BATCH_ID_KEY.to_string(), json!(batch));
                // **WI 354:** pred appendom `attachment_add` vlož pominuteľný
                // media riadok + blob (brána `attachment_add` očakáva stav ako
                // po upload-e cez `POST /media`: class 0, autor operácie,
                // `size` sedí, `expires_at` v budúcnosti). Preskočené operácie
                // (idempotencia vyššie) sa sem dostanú len prvý raz — second
                // commit ich marker preskočí skôr.
                if spec.op_type == "attachment_add" {
                    let Some(im) = import_media else {
                        return Err(sql_err(
                            "import_attachments_internal: operácia attachment_add bez media kontextu",
                        ));
                    };
                    let aid = data
                        .get("attachment_id")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let prep = im.media.iter().find(|p| p.attachment_id == aid).ok_or_else(|| {
                        sql_err(format!(
                            "import_attachments_internal: chýba media podklad pre prílohu {aid}"
                        ))
                    })?;
                    insert_media_for_import(tx, im, author_account, prep)?;
                }
                let op_json = json!({
                    "op_id": op_id,
                    "type": spec.op_type,
                    "book_id": book_id,
                    "ts": now_secs() as i64,
                    "by": author,
                    "data": Value::Object(data),
                })
                .to_string();
                let env =
                    Store::append_node_record_in(tx, &ch, &Payload::FinOp { op: op_json.clone() })?;
                let parsed =
                    parse_op(&op_json).map_err(|e| sql_err(format!("tvar: {}", e.reason)))?;
                gate_op(tx, &parsed, &author, true, limits)
                    .map_err(|e| sql_err(format!("brána: {}", e.reason)))?;
                apply_op(tx, &parsed, &env.hash())?;
                applied += 1;
            }
            Ok((applied, skipped))
        })
        .map_err(|e| {
            // **(d) rollback:** `transactional` zroluje pri akejkoľvek chybe;
            // tu len menovite hlásime, prečo import skončil (D-64).
            //
            // **WI 312 → WI 316 (D-127):** orezávanie interných prefixov je
            // JEDEN krok zdieľaného helpera [`error_envelope::client_detail`]
            // — nie vlastná kópia. Pred WI 316 tu stála PRVÁ zo troch kópií
            // tej istej doktríny: orezať `modul: `, detegovať kód reťazou
            // `if … else if`, orezať etapu podľa kódu, orezať
            // `book_not_found: `, orezať `SQLite: `. Druhá kópia bola vo
            // wrapperi undo, tretia v `rest_accounts::reject()` — a stráž
            // tej istej doktríny v dvoch testovacích súboroch, vždy len na
            // polovicu (N2 z verdiktu #3938).
            //
            // **N1 (verdikt #3938, potvrdené meraním):** helper strihá CELÚ
            // rodinu Display-prefixov `StoreError` (`store.rs:673-677`:
            // `SQLite: `, `I/O: `, `nie je platná obálka: `, `index nesedí s
            // obálkou: `) aj obe etapy, nie len `SQLite: ` ako pôvodná
            // kópia. Fallback `import_failed_rolled_back` má etapu prázdnu,
            // takže pred opravou vyšlo na klienta `I/O: No such file or
            // directory (os error 2) — celá transakcia bola vrátená …`.
            //
            // Detekcia kódu beží nad NEorezaným textom, pretože predpisy
            // `tvar:` / `brána:` sú ihla, ktorou sa kód vôbec zistí —
            // orezať ich pred detekciou by zhodilo mapovanie na fallback.
            // Orezáva až helper, potom a naraz.
            let raw = e.to_string();
            let code = if raw.contains("book_not_found") {
                "book_not_found"
            } else if raw.contains("tvar:") {
                "import_op_shape_rejected"
            } else if raw.contains("split_sum_mismatch") {
                // **WI 263 (F19e-3):** jedna pravda, jedno meno (WI 258) —
                // rozhoduje brána F18d `split_sum_mismatch` (`splits.rs`),
                // import ju len prekladá na menovitý kód importu.
                "import_split_sum_mismatch"
            } else if raw.contains("brána:") {
                "import_op_gate_rejected"
            } else if raw.contains("import_attachments_media_conflict") {
                // **WI 354:** pod tým istým media id už sedí iný obsah —
                // prepisovanie cudzieho blobu je zakázané (menovitý kód, D-64).
                "import_attachments_media_conflict"
            } else if raw.contains("import_attachments_blob_write_failed") {
                // **WI 354:** blob sa nepodarilo zapísať na disk (D-33 pár
                // zlyhal) — menovitý kód, nie fallback.
                "import_attachments_blob_write_failed"
            } else if raw.contains("UNIQUE constraint") {
                "import_conflict_with_existing_data"
            } else {
                "import_failed_rolled_back"
            };
            // Import kódy vedome NIE SU v `REJECT_CODES` (D-126 sa tu
            // nedotýka — WI 300), preto tu `{code}: ` head odoberáme: pole
            // `code` nesie kód strojovo a veta ho niesla druhýkrát. Na
            // ceste `reject()` je ten istý prefix mechanizmus a tam sa
            // neodoberá — pozri modul `error_envelope` (N5).
            //
            // **WI 326:** pri konflikte NIE JE raw text klientský detail.
            // `client_detail` z neho orezal len prefix `SQLite: `, telo nieslo
            // mená tabuľky a stĺpcov (`fin_transaction.book_id,
            // fin_transaction.tx_id`) — to je interná schéma v odpovedi API.
            // Kód `import_conflict_with_existing_data` už klientovi hovorí, čo
            // sa stalo; vetu píše toto miesto, ktoré pozná význam zlyhania, a
            // surowý text ide do logu, kde má patriť.
            let detail = if code == "import_conflict_with_existing_data" {
                tracing::warn!(
                    error = %raw,
                    "import: konflikt so zápisom — SQLite detail ide do logu, nie do obálky"
                );
                "záznam, ktorý importuješ, už v knihe existuje".to_string()
            } else {
                error_envelope::client_detail(code, &raw)
            };
            ImportError::new(
                code,
                format!("{detail} — celá transakcia bola vrátená (žiadne polozapísané dáta)"),
            )
        })?;
    // **WI 564:** finálna udalosť priebehu — 100 % sa pošle LEN po úspešnej
    // transakcii (pri zlyhaní sa vrátila celá a priebeh končí poslednou
    // reálnou hranicou; falošné 100 % by sľubovalo zápis, ktorý sa
    // nekonal). Prázdny plán (total == 0) v cykle žiadnu udalosť nemá,
    // preto sem patrí aj jeho jediná (100 %, 0/0).
    if let Some(progress) = progress.as_mut() {
        if last_pct < 100 {
            progress(100, total, total);
        }
    }
    Ok(outcome)
}

// ============================================================================
// **WI 300 (G5e, rozhodnutie riaditeľa #3809, varianta 4):** vrátiť import.
//
// Importová dávka je identifikovaná `batch_id`, ktoré import vtlačí do `data`
// každej ňou vytvorenej operácie (aditívny kľúč, žiadna migrácia, žiadna
// tabuľka — D-100). Undo číta **log knihy** (tá istá veta čo `channel_log` a
// `rebuild_projection`), vyberie operácie s `data.batch_id == batch` a pre
// každú z nich appenduje kompenzáciu `import_undo` v **obrátenom poradí
// aplikácie**. Kompenzácia:
//  - `op_id` = deterministické UUID z `(book_id, "import_undo", op_id pôvodnej
//    operácie)` — vzor WI 303 (`movement_op_id`, expenses.rs:1453). Druhý
//    pokus o undo derivuje TÍ ISTÉ id → marker `fin_applied_op` preskočí
//    PRED appendom (idempotencia T2, nulové zápisy).
//  - `data` = `{undo_of, target_type, target_id}` a **žiadny `batch_id`** —
//    druhý priechod nesmie kompenzovať kompenzácie (#3809).
//  - aplikácia maže tvrdo (DELETE) riadky, ktoré dávka vytvorila, a vracia
//    do živého stavu riadky, ktoré dávka dala do koša (inverzia trashu).
//    Dôvod tvrdom zmazaní (rozhodnutie #3809 nad meraním gate-2): kôš
//    (`LIVE_TX`, accounts.rs:299-303) vylučuje riadok z as-of pohľadov až
//    od dátumu koša — historické as-of pohľady pred týmto dňom by ho
//    počítali ďalej, teda import, ktorý používateľ označil za neexistujúci,
//    by v histórii zanechal peniaze. Tichá chyba v zmysle D-37.
//
// Tvrdá zmena je FK-bezpečná **bránou pred appendom** (podmienka 3/7 karty):
// ak na riadok dávky nadväzuje niečo, čo nevzniklo v tejto dávke (split,
// príloha, prepojenie WI 276, štítok, výdavok, vlastné pole, faktúra,
// transakcia na účte/kategórii/príjemcovi mimo dávky), undo odmietne hlasne
// menovitým kódom `import_undo_has_dependents` a **nemění nič** (celá
// transakcia rollovaná, D-64).
// ============================================================================

/// Typy, ktoré import produkuje (overené v tomto súbore: `txn_create`,
/// `txn_delete`, `category_create`, `category_trash`, `payee_create`,
/// `payee_trash`, `account_create`, `account_trash`; od WI 347 aj `tag_create`,
/// `tag_update`, `tag_attach`; od WI 348 aj `budget_set`; od WI 348 rez 2 aj
/// `plan_create`; od **WI 354** aj `attachment_add` (prílohy MMEX ZIP
/// importu). `import_undo`
/// kompenzuje práve tieto; iný typ s `batch_id` v logu je cudzí zásah a
/// kompenzovať ho by bolo klamstvo — hlásime `import_undo_unsupported_op`.
const UNDO_TARGET_TYPES: [&str; 17] = [
    "txn_create",
    "txn_delete",
    "category_create",
    "category_trash",
    "payee_create",
    "payee_trash",
    "account_create",
    "account_trash",
    "tag_create",
    "tag_update",
    "tag_attach",
    // **WI 348:** rozpočet je importovateľný typ plánu. Líši sa v tom, ČÍM
    // sa kompenzuje: rozpočet nemá projekčný riadok (žije v logu, WI 61),
    // preto jeho kompenzáciou nie je `import_undo` (ten mení projekciu), ale
    // doménová operácia `budget_delete`, ktorá ho odoberie z čítacieho
    // pohľadu. `validate_undo_shape`/`gate_undo`/`apply_undo` to držia
    // menovite — `import_undo` nesmie cieľovať `budget_set`.
    "budget_set",
    // **WI 348 rez 2:** plán je importovateľný typ plánu a kompenzuje sa
    // TEN ISTÝ vzor ako rozpočet — plán nemá projekčný riadok (WI 59:
    // `plans::apply` je vedomé no-op, čítací pohľad je fold logu), preto
    // ho nekompenzuje `import_undo` (ten mení projekciu) ale doménová
    // operácia `plan_delete` (tombstone vo fold-e).
    // `validate_undo_shape`/`gate_undo`/`apply_undo` to držia menovite.
    "plan_create",
    // **WI 354 (F19c):** príloha importovaná z ZIP priečinka. Kompenzuje sa
    // `import_undo` (má projekčný riadok `fin_attachment`): tvrdé zmazanie
    // riadku prílohy A media riadku, ktorý dávka vložila (blob na disku
    // uprace startup sweep `media::sweep_orphans` — D-33). Kompenzácia
    // musí niesť aj `media_id` — druhý kľúč, rovnaký dôvod ako `tx_id` pri
    // `tag_attach`: `apply_undo` je čistá funkcia operácie (D-35).
    "attachment_add",
    // **WI 389 MR1 (rozhodnutie director-a #6783 bod 1):** per-knihový kurz
    // z MMEX importu — má projekčný riadok (`fin_book_rate_history`, V30),
    // preto ho kompenzuje TEN ISTÝ `import_undo` ako ostatné projekčné typy
    // (tvrdé zmazanie riadku kľúčom PK `(book_id, pair, date, source)`;
    // kompenzácia nesie trojicu ako `tag_attach` nesie `tx_id`). Undo
    // importu bez tohto typu by zanechalo kurzy dávky — presne to, čomu
    // „vrátiť import" hovorí (#3809 podmienka 1).
    "book_rate_upsert",
    // **WI 569 rez 3 (MYHSN-102):** `learned` pravidlá importu — učenie z
    // opráv riadkov (AC #7135) posiela `rule_create` ( prípadne
    // `rule_delete` + `rule_create` pri náhrade cieľa) v importovom pláne,
    // `apply_plan` pečaťou `batch_id` každú operáciu → undo dávky musí
    // kompenzovať aj pravidlá, inak by undo zlyhalo na
    // `import_undo_unsupported_op` (a learning by bol nevratný popri
    // vrátení dávky). Inverzie: `rule_create` → tvrdé zmazanie riadku
    // (rovnaká doktrína ako `txn_create`/#3809 — kôš by zanechal as-of
    // stopy; rules nie sú as-of obsah, ale inverzia tvorby platí),
    // `rule_delete` → inverzia koša (`enabled = 1, version - 1`, rovnaký
    // vzor ako `payee_trash`).
    "rule_create",
    "rule_delete",
];

/// **WI 329 (D-37):** interná tabuľka → klientský názov, na jednom mieste.
///
/// Guard `import_undo_has_dependents` vypisuje do **publikovanej** vety zoznam
/// cudziach väzieb, ktoré má klient odstrániť. Pôvodne tam stálo meno tabuľky
/// (`fin_transaction <id>`), teda interná schéma na drôte — presne to, čomu
/// znel titul WI 326 („obálka importu nesmie niesť mená schémy").
///
/// Pravidlo `TABLE_QUALIFIER` v `error_envelope.rs` sa **nesmie** rozšíriť na
/// holé meno tabuľky: mieri na kvalifikované `fin_*.<stĺpec>` a po rozšírení
/// by začalo flakačne prepisovať klientské vety, ktoré tabuľku menia vedome.
/// Preto sa únik nenpraví predikátom, ale nepoužitím mena na prvom mieste —
/// tabuľka tu zostáva len ako **kľúč mapy**, neverejný reťazec.
///
/// Stráž `wi316_straz_emisia_obalky_nesmie_menovat_tabulku` číta tento súbor:
/// nesmie v ňom nájsť `format!("fin_` (meno tabuľky priamo v emitovanom
/// reťazci) a nesmie nájsť kľúč, ktorý nie je v tejto mape.
const KLIENTSKY_NAZOV: &[(&str, &str)] = &[
    ("fin_transaction", "transakcia"),
    ("fin_tx_split", "split"),
    ("fin_tx_tag", "štítok"),
    ("fin_attachment", "príloha"),
    ("fin_payment_link", "viazba platby"),
    ("fin_transfer_link", "viazba prevodu"),
    ("fin_invoice", "faktúra"),
    ("fin_invoice_item", "položka faktúry"),
    ("fin_expense", "výdavok"),
    ("fin_field_value", "vlastná hodnota"),
];

/// Hľadanie v [`KLIENTSKY_NAZOV`]. Fall-back `"záznam"` je poistka, nie
/// stratégia: stráž istí, že naň žiadne emisné miesto nesiahne, lebo každá
/// tabuľka použitá pri emisii musí mať v mape vlastný riadok.
fn klientsky_nazov(tabulka: &str) -> &'static str {
    KLIENTSKY_NAZOV
        .iter()
        .find(|(k, _)| *k == tabulka)
        .map(|(_, v)| *v)
        .unwrap_or("záznam")
}

/// Aditívny kľúč `data`, ktorým import nesie identitu dávky (WI 300).
/// Práve týchto 8 typov ho pripúšťa v `validate_shape` na ŽIVEJ ceste;
/// `import_undo` ho NESMIE niesť (kompenzácia nepatrí do žiadnej dávky).
pub const BATCH_ID_KEY: &str = "batch_id";

/// Tvar UUID z digestu (UUIDv5 layout, verzia 5 / variant 10, aby prešiel
/// `is_uuid`) — jeden formát na jednom mieste, lebo WI 396 pridáva **druhý**
/// digest tej istej rodiny a dva tvary pisané dvakrát by boli druhá pravda
/// o tej istej veci (D-37).
fn uuid_from_digest(b: &[u8; 32]) -> String {
    let mut u = [0u8; 16];
    u.copy_from_slice(&b[..16]);
    u[6] = (u[6] & 0x0f) | 0x50;
    u[8] = (u[8] & 0x3f) | 0x80;
    format_uuid(&u)
}

/// Deterministické `op_id` kompenzácie — vzor WI 303 (`movement_op_id`,
/// expenses.rs:1453): blake3 z `(book_id, "import_undo", batch,
/// original_op_id)`, prvých 16 bajtov, [`uuid_from_digest`]. Jedno id na
/// **dvojicu (dávka, operácia)**, nie na operáciu samostatne: dávka emituje
/// N kompenzácií (jednu per operácia) a `(import_undo, batch_id, batch_id)`
/// by ich zrazilo na jedno id (vedomé zústenie podmienky 2 karty,
/// rozhodnutie #3809).
///
/// # Prečo v digeste sedí `batch_id` až od WI 396 (rozhodnutie #4694, B)
///
/// Variant B pripúšťa, aby **ten istý `op_id` stál v logu dvakrát**:
/// `import_op_id` viazuje id na odtlačok zdroja (WI 254), takže import →
/// vrátenie (marker vrátenej operácie je zmazaný) → re-import toho istého
/// súboru derivuje TÍ ISTÝ `op_id`, len v novej dávke. Keby kompenzácia
/// kľúčovala len na `op_id`, undo druhej dávky by našlo marker kompenzácie
/// tej prvej a stalo by sa **tichým no-opom s peniazmi v knihe** — presne
/// tichá chyba, ktorú D-37 zakazuje. `(dávka, operácia)` je jediná identita,
/// ktorá rozlíši dve aplikácie tej istej operácie, a obe sú čitateľné z logu
/// (`data.batch_id` nosí každá operácia dávky), takže derivácia zostáva
/// deterministická a `rebuild_projection` ju zopakuje presne (D-35).
fn undo_op_id(book_id: &str, batch: &str, original_op_id: &str) -> String {
    let digest = blake3::hash(
        format!("{book_id}\x1fimport_undo\x1f{batch}\x1f{original_op_id}").as_bytes(),
    );
    uuid_from_digest(digest.as_bytes())
}

/// Digest kompenzácie **pred WI 396** — bez `batch_id`. Existujúce logy ho
/// majú v markeri `fin_applied_op`; druhý pokus na takej istej dávke musí
/// ostať no-op (T2), preto [`undo_already_applied`] hľadá obe tvary. Nové
/// kompenzácie tento digest nepíšu — je to čítací most cez hranu zmeny, nie
/// druhá pravidelná derivácia.
fn undo_op_id_pre_wi396(book_id: &str, original_op_id: &str) -> String {
    let digest =
        blake3::hash(format!("{book_id}\x1fimport_undo\x1f{original_op_id}").as_bytes());
    uuid_from_digest(digest.as_bytes())
}

/// Bola kompenzácia operácie `original_op_id` z dávky `batch` už aplikovaná?
/// (Idempotencia T2, marker PRED appendom.) Hľadá súčasný digest
/// `(dávka, operácia)` aj digest `(operácia)`-len z éry pred WI 396 — inak
/// by druhý pokus na dávke, ktorú uzol vrátil pred touto zmenou, appendol
/// kompenzáciu druhýkrát a padol na neexistujúcom cieľi.
fn undo_already_applied(
    tx: &rusqlite::Transaction,
    book_id: &str,
    batch: &str,
    original_op_id: &str,
) -> Result<bool, StoreError> {
    if applied_op_exists(tx, &undo_op_id(book_id, batch, original_op_id))? {
        return Ok(true);
    }
    applied_op_exists(tx, &undo_op_id_pre_wi396(book_id, original_op_id))
}

/// **WI 396 (rozhodnutie riaditeľa #4694, varianta B):** zmaz dedup marker
/// (`fin_applied_op`) operácie, ktorú táto kompenzácia vracia.
///
/// Kľúčom je `data.undo_of`, ktoré nesú všetky tri kompenzácie dávky:
/// `import_undo` (projekčné ciele) a WI 348 kompenzácie `budget_delete` /
/// `plan_delete` (identity žijúce vo fold-e logu). Doménové
/// `budget_delete`/`plan_delete` vytvorené používateľom cez REST `undo_of`
/// NENESIÚ — ich aplikácia marker ponecháva, lebo zmazať marker operácie,
/// ktorú nik nevrátil, by bolo klamanie idempotencie.
///
/// Volá to `apply_op` (`finance.rs`), nie `undo_import`: `apply_op` je
/// jediné miesto, ktoré pozná živý WS append, REST append **aj**
/// `rebuild_projection`. Marker sa musí správať identicky vo všetkých troch
/// (D-35); keby ho mazal len REST driver, rebuild by markery vrátil a živá
/// kniha by sa rozišla so svojím rebuildom — tichá chyba v zmysle D-37.
pub(super) fn clear_compensated_marker(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let Some(undo_of) = op.data.get("undo_of").and_then(Value::as_str) else {
        return Ok(());
    };
    conn.execute(
        "DELETE FROM fin_applied_op WHERE op_id = ?1",
        params![undo_of],
    )?;
    Ok(())
}

/// Tvar operácie `import_undo` — volá ho `parse_op_in` (WS aj REST, D-37).
/// `undo_of` = `op_id` kompenzovanej operácie; `target_type`/`target_id`
/// hovoria aplikácii, čo presne vrátiť, aby aplikácia bola čistá funkcia
/// operácie (D-35) a rebuild sa nemohol rozísť so živou cestou (T6).
pub fn validate_undo_shape(data: &Value, mode: ParseMode) -> Result<(), ModuleOpError> {
    super::accounts::req_uuid(data, "undo_of")?;
    let tt = data
        .get("target_type")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            ModuleOpError::new("import_undo: target_type je povinny retazec (typ importovej operacie)")
        })?;
    if !UNDO_TARGET_TYPES.contains(&tt) {
        return Err(ModuleOpError::new(format!(
            "import_undo: target_type '{tt}' nie je importovatelny typ (len {})",
            UNDO_TARGET_TYPES.join(", ")
        )));
    }
    // **WI 348:** `budget_set` je importovateľný typ, ale NIE cieľ
    // `import_undo` — rozpočet nemá projekčný riadok, kompenzuje ho
    // doménová operácia `budget_delete` (pozri [`undo_import`]). Nechat
    // `import_undo` cieľovať rozpočet by znamenalo operáciu, ktorú
    // `apply_undo` nedokáže aplikovať — rebuild by prasknul na tom, čo
    // živá cestaprepustila (T6).
    if tt == "budget_set" {
        return Err(ModuleOpError::new(
            "import_undo: target_type 'budget_set' nie je ciele import_undo — rozpočet kompenzuje operacia budget_delete (WI 348)",
        ));
    }
    // **WI 348 rez 2:** tá istá doktrína pre plán — `plan_create` je
    // importovateľný typ, ale NIE cieľ `import_undo`. Plán nemá projekčný
    // riadok (WI 59), kompenzuje ho doménová operácia `plan_delete`.
    if tt == "plan_create" {
        return Err(ModuleOpError::new(
            "import_undo: target_type 'plan_create' nie je ciele import_undo — plán kompenzuje operacia plan_delete (WI 348 rez 2)",
        ));
    }
    super::accounts::req_uuid(data, "target_id")?;
    // **WI 347:** kompenzácia väzby `tag_attach` nesie aj `tx_id`. Dôvod:
    // `fin_tx_tag` kľučuje (book_id, tx_id, tag_id) — jeden `target_id`
    // nestačí a `apply_undo` je čistá funkcia operácie (D-35), nesmie si
    // chodiť pre druhý id do logu. Kľúč pripúšťame LEN pre tento
    // `target_type`, ostatné tvary ostávajú zamknuté rovnako.
    let mut allowed: Vec<&str> = vec!["undo_of", "target_type", "target_id"];
    if tt == "tag_attach" {
        super::accounts::req_uuid(data, "tx_id")?;
        allowed.push("tx_id");
    }
    // **WI 354:** kompenzácia `attachment_add` nesie aj `media_id` — rovnaký
    // dôvod ako `tx_id` pri `tag_attach`: `apply_undo` maže aj media riadok
    // a je čistá funkcia operácie (D-35), nesmie si pre id chodiť do logu.
    // Kľúč pripúšťame LEN pre tento `target_type`, ostatné tvary ostávajú
    // zamknuté rovnako.
    if tt == "attachment_add" {
        let mid = data
            .get("media_id")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ModuleOpError::new(
                    "import_undo: kompenzacia attachment_add musi niest media_id",
                )
            })?;
        if mid.len() != 64 || !mid.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ModuleOpError::new(
                "import_undo: media_id musi byt hex 64 znakov (media.id)",
            ));
        }
        allowed.push("media_id");
    }
    // **WI 389 MR1:** kompenzácia kurzu `book_rate_upsert` nesie aj
    // trojicu `pair`/`date`/`source` — `fin_book_rate_history` kľučuje
    // (book_id, pair, date, source) a `target_id` (`rate_id`) je len
    // identita operácie, nie stĺpec, podľa ktorého by sa dala zmazať
    // konkrétna trojica. Rovnaký vzor ako `tag_attach` s `tx_id`: kľúče sa
    // pripúšťajú LEN pre tento `target_type`, ostatné tvary ostávajú
    // zamknuté; existenciu brána (`gate_undo`) aj zmazanie (`apply_undo`)
    // berú tú istú trojicu (D-37: jedno pravidlo — `book_rates::rate_key`).
    if tt == "book_rate_upsert" {
        for key in ["pair", "date", "source"] {
            let v = data
                .get(key)
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    ModuleOpError::new(format!(
                        "import_undo: kompenzacia book_rate_upsert musi niest {key} (retazec)"
                    ))
                })?;
            if v.is_empty() {
                return Err(ModuleOpError::new(format!(
                    "import_undo: kompenzacia book_rate_upsert nesie prazdne {key}"
                )));
            }
            allowed.push(key);
        }
    }
    // `batch_id` tu ZÁMERNE nie je: kompenzácia nesmie niesť dávku, inak by
    // druhý priechod undo kompenzoval sám seba (#3809).
    super::accounts::reject_unknown_keys(data, &allowed, mode)?;
    Ok(())
}

/// Idempotentný marker: je už kompenzácia aplikovaná? (T2 — druhý pokus je
/// no-op bez jediného nového riadka v ktorejkoľvek tabuľke.)
fn applied_op_exists(tx: &rusqlite::Transaction, op_id: &str) -> Result<bool, StoreError> {
    Ok(tx
        .query_row(
            "SELECT 1 FROM fin_applied_op WHERE op_id = ?1",
            params![op_id],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
        .is_some())
}

/// `target_id` kompenzovanej operácie podľa jej typu (kľúč, ktorý daný typ
/// vždy nesie — overené v `validate_shape` príslušnej rodiny).
fn batch_target_id(op: &FinOp) -> Result<String, StoreError> {
    let key = match op.op_type.as_str() {
        "txn_create" | "txn_delete" => "tx_id",
        "account_create" | "account_trash" => "account_id",
        "category_create" | "category_trash" => "category_id",
        "payee_create" | "payee_trash" => "payee_id",
        // **WI 569 rez 3:** pravidlá kľúčujú `rule_id` (PK `fin_rule`).
        "rule_create" | "rule_delete" => "rule_id",
        // **WI 347:** cielom kompenzácie je štítok (resp. jeho väzba);
        // druhý id väzby (`tx_id`) putuje v `data` kompenzácie samostatne —
        // viď `validate_undo_shape`.
        "tag_create" | "tag_update" | "tag_attach" => "tag_id",
        // **WI 348:** rozpočet kľučuje `budget_id` (budgets.rs
        // `BUDGET_SET_KEYS`) — ten istý kľúč, ktorý píše `budget_delete`
        // kompenzácia.
        "budget_set" => "budget_id",
        // **WI 348 rez 2:** plán kľučuje `plan_id` (plans.rs
        // `PLAN_CREATE_KEYS`) — ten istý kľúč, ktorý píše `plan_delete`
        // kompenzácia.
        "plan_create" => "plan_id",
        // **WI 354:** príloha importu kľučuje `attachment_id`
        // (attachments.rs `validate_shape`) — druhý kľúč (`media_id`) putuje
        // v `data` kompenzácie samostatne, viď `validate_undo_shape`.
        "attachment_add" => "attachment_id",
        // **WI 389 MR1:** kurz kľučuje `rate_id` (derivácia z PK trojice
        // `pair|date|source` — `book_rates::rate_row_id`); kompenzácia okrem
        // neho nesie aj trojicu (`pair`/`date`/`source`), ktorú existence
        // brána aj `apply_undo` skutočne používajú — viď `validate_undo_shape`.
        "book_rate_upsert" => "rate_id",
        other => {
            return Err(sql_err(format!(
                "import_undo_unsupported_op: typ '{other}' nema cielovy kľúč"
            )));
        }
    };
    op.data
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| sql_err(format!("import_undo: operacia {} nema kľúč {key}", op.op_id)))
}

/// Stavová brána `import_undo` (volá ju `gate_op`): rola + existencia cieľa.
/// Roľa je tá istá matica ako `import_commit` (Vlastník/Správca,
/// finance.rs ~2426). Existencia cieľa je D-37: tichý 0-row DELETE by bol
/// klamanie logu — neexistujúci cieľ je menovitý `*_not_found`.
pub(super) fn gate_undo(
    conn: &Connection,
    op: &FinOp,
    author_hex: &str,
    book_known: bool,
) -> Result<(), ModuleOpError> {
    if !book_known {
        return Err(ModuleOpError::new("book_not_found: kniha neexistuje"));
    }
    let role = super::member_role(conn, &op.book_id, author_hex)
        .map_err(|e| ModuleOpError::new(format!("import_undo: čítanie role zlyhalo: {e}")))?;
    match role.as_deref() {
        Some(r) if super::role_allows(r, "import_undo") => {}
        _ => {
            return Err(ModuleOpError::new(
                "not_manager: import_undo vyzaduje rolu Vlastnik/Spravca",
            ));
        }
    }
    let tt = op.data.get("target_type").and_then(Value::as_str).unwrap_or("");
    let tid = op.data.get("target_id").and_then(Value::as_str).unwrap_or("");
    // **WI 348:** existencia rozpočtu sa nestráždi SQL nad tabuľkou —
    // rozpočet žije v logu (WI 61) a kompenzuje ho `budget_delete`, nie
    // `import_undo`. Brána to drží menovite (obrana do hĺbky:
    // `validate_undo_shape` to odmieta už pri parse).
    if tt == "budget_set" {
        return Err(ModuleOpError::new(
            "import_undo: cielovy typ 'budget_set' nekompenzuje import_undo — rozpočet kompenzuje operacia budget_delete (WI 348)",
        ));
    }
    // **WI 348 rez 2:** existencia plánu sa nestráždi SQL — plán žije v logu
    // (WI 59) a kompenzuje ho `plan_delete`, nie `import_undo`. Brána to drží
    // menovite (obrana do hĺbky: `validate_undo_shape` to odmieta pri parse).
    if tt == "plan_create" {
        return Err(ModuleOpError::new(
            "import_undo: cielovy typ 'plan_create' nekompenzuje import_undo — plán kompenzuje operacia plan_delete (WI 348 rez 2)",
        ));
    }
    let (table, col, code) = match tt {
        "txn_create" | "txn_delete" => ("fin_transaction", "tx_id", "txn_not_found"),
        "account_create" | "account_trash" => ("fin_account", "account_id", "account_not_found"),
        "category_create" | "category_trash" => ("fin_category", "category_id", "category_not_found"),
        "payee_create" | "payee_trash" => ("fin_payee", "payee_id", "payee_not_found"),
        // **WI 569 rez 3:** cieľom kompenzácie learned pravidiel je
        // projekčný riadok `fin_rule` — existencia sa stráži pred appendom
        // (rovnaká doktrína ako ostatné typy; kód `rule_not_found` je z
        // WI 569 rez 1, REJECT_CODES).
        "rule_create" | "rule_delete" => ("fin_rule", "rule_id", "rule_not_found"),
        // **WI 347:** kompenzácia `tag_update` (dávka štítok len vypla)
        // kontroluje ten istý riadok ako `tag_create` — rad kompenzácií ide
        // obrátene, vypnutie sa vráti skôr, než `tag_create` riadok zmaže.
        "tag_create" | "tag_update" => ("fin_tag", "tag_id", "tag_not_found"),
        "tag_attach" => ("fin_tx_tag", "tag_id", "tag_not_attached"),
        // **WI 354:** cieľ kompenzácie prílohy je projekčný riadok
        // `fin_attachment` — existencia sa stráži pred appendom (D-37:
        // tichý 0-row DELETE by bol klamanie logu).
        "attachment_add" => ("fin_attachment", "attachment_id", "attachment_not_found"),
        // **WI 389 MR1:** kurz kľučuje PK trojicou `(pair, date, source)`
        // (nie jedným id) — existenciu stráži samostatná vetva nižšie,
        // rovnaký vzor ako `tag_attach` s druhým id. `col` tu zostáva
        // prázdne zámerne: vetva `else` nižšie ho u kurzov nepoužíva.
        "book_rate_upsert" => ("fin_book_rate_history", "", "book_rate_not_found"),
        other => {
            return Err(ModuleOpError::new(format!(
                "import_undo: cielovy typ '{other}' nie je importovatelny typ"
            )));
        }
    };
    // **WI 347:** väzba kľučuje dvoma id (book_id, tx_id, tag_id). Kontrola
    // len cez tag_id by prepustila undo väzby, ktorú medzitým odstránil
    // niekto iný, a 0-row DELETE by bol klamanie logu (D-37) — preto sa
    // overuje obojlive.
    let exists = if tt == "tag_attach" {
        let tx = op.data.get("tx_id").and_then(Value::as_str).unwrap_or("");
        conn.query_row(
            &format!("SELECT 1 FROM {table} WHERE book_id = ?1 AND tx_id = ?2 AND {col} = ?3"),
            params![op.book_id, tx, tid],
            |r| r.get::<_, i64>(0),
        )
        .optional()
        .map_err(|e| ModuleOpError::new(format!("import_undo: čítanie cieľa zlyhalo: {e}")))?
        .is_some()
    } else if tt == "book_rate_upsert" {
        // **WI 389 MR1:** kurz kľučuje štyrmi (book_id, pair, date, source)
        // — kontrola len cez `rate_id`/jeden stĺpec by prepustila undo
        // kurzu, ktorú medzitým niekto iný zmenil, a 0-row DELETE by bol
        // klamstvo (D-37). Trojica v kompenzácii je tá istá, ktorú napísal
        // `build_plan` (D-37: jedno pravidlo — `book_rates::rate_key`).
        let pair = op.data.get("pair").and_then(Value::as_str).unwrap_or("");
        let date = op.data.get("date").and_then(Value::as_str).unwrap_or("");
        let source = op.data.get("source").and_then(Value::as_str).unwrap_or("");
        // `r.get(0)` bez turbofishu — typ drží anotácia `Option<i64>`.
        // Stráž `wi521` flagguje každý `.get::<…>(<ciferník>)`, ale toto je
        // existence check nad **vlastnou** DB (`fin_book_rate_history`), nie
        // pozíčné čítanie ID riadku `.mmb` (D-37: jedno pravidlo — tu sa
        // nenačítava žiadne MMEX id). Ratchet baseline sa tým nerozšíri.
        let found: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM fin_book_rate_history \
                 WHERE book_id = ?1 AND pair = ?2 AND date = ?3 AND source = ?4",
                params![op.book_id, pair, date, source],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| ModuleOpError::new(format!("import_undo: čítanie cieľa zlyhalo: {e}")))?;
        found.is_some()
    } else {
        conn.query_row(
            &format!("SELECT 1 FROM {table} WHERE book_id = ?1 AND {col} = ?2"),
            params![op.book_id, tid],
            |r| r.get::<_, i64>(0),
        )
        .optional()
        .map_err(|e| ModuleOpError::new(format!("import_undo: čítanie cieľa zlyhalo: {e}")))?
        .is_some()
    };
    if !exists {
        return Err(ModuleOpError::new(format!(
            "{code}: {table} {tid} neexistuje — import_undo nekompenzuje riadok, ktorý nie je"
        )));
    }
    Ok(())
}

/// Aplikácia `import_undo` — čistá funkcia operácie (D-35), rovnaká v živo
/// aj v replay (T6). Inverzia po jednom importnom kroku:
///  - `*_create` → **tvrdé zmazanie** riadku (a satelitov, ktoré napísal
///    ten istý krok: splits, nohy prevodu). Dôvod rozhodnutie #3809.
///  - `*_trash`/`txn_delete` → **návrat do živého** (`trashed_on = NULL`,
///    `active = 1`) a vrátenie audit-`version` o 1 (presná inverzia
///    `version + 1`, ktoré trash urobil — accounts.rs:2322/2748,
///    payees.rs:459). `fin_category` verziu nemá (categories.rs:207).
pub(super) fn apply_undo(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let tt = op
        .data
        .get("target_type")
        .and_then(Value::as_str)
        .ok_or_else(|| sql_err("import_undo: data.target_type chýba"))?;
    let tid = op
        .data
        .get("target_id")
        .and_then(Value::as_str)
        .ok_or_else(|| sql_err("import_undo: data.target_id chýba"))?;
    let book = &op.book_id;
    match tt {
        // **WI 348:** rozpočet nie je cieľom `apply_undo` — nemá projekčný
        // riadok, z čítacieho pohľadu ho odoberá doménová operácia
        // `budget_delete` (budgets.rs), ktorú kompenzácia emituje. Táto
        // vetva je poistka: `validate_undo_shape` ani `gate_undo` sem
        // operáciu tohto tvaru nepustia.
        "budget_set" => {
            return Err(sql_err(
                "import_undo: cielovy typ 'budget_set' neaplikuje apply_undo — rozpočet kompenzuje operacia budget_delete (WI 348)",
            ));
        }
        // **WI 348 rez 2:** poistka pre plán — plánu nemá čo invertovať na
        // projekcii (WI 59), odoberá ho z čítacieho pohľadu doménová
        // operácia `plan_delete` (plans.rs), ktorú kompenzácia emituje.
        // `validate_undo_shape` ani `gate_undo` sem operáciu tohto tvaru
        // nepustia.
        "plan_create" => {
            return Err(sql_err(
                "import_undo: cielovy typ 'plan_create' neaplikuje apply_undo — plán kompenzuje operacia plan_delete (WI 348 rez 2)",
            ));
        }
        "txn_create" => {
            // satelity, ktoré napísal ten istý `txn_create` (splits.rs:316,
            // transfer_link.rs:221 — dva riadky páru), skôr než hlavičku.
            conn.execute(
                "DELETE FROM fin_tx_split WHERE book_id = ?1 AND tx_id = ?2",
                params![book, tid],
            )?;
            conn.execute(
                "DELETE FROM fin_transfer_link WHERE book_id = ?1 AND tx_id = ?2",
                params![book, tid],
            )?;
            conn.execute(
                "DELETE FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
                params![book, tid],
            )?;
        }
        "account_create" => {
            conn.execute(
                "DELETE FROM fin_account WHERE book_id = ?1 AND account_id = ?2",
                params![book, tid],
            )?;
        }
        "category_create" => {
            conn.execute(
                "DELETE FROM fin_category WHERE book_id = ?1 AND category_id = ?2",
                params![book, tid],
            )?;
        }
        "payee_create" => {
            conn.execute(
                "DELETE FROM fin_payee WHERE book_id = ?1 AND payee_id = ?2",
                params![book, tid],
            )?;
        }
        "txn_delete" => {
            conn.execute(
                "UPDATE fin_transaction SET trashed_on = NULL, version = version - 1 \
                 WHERE book_id = ?1 AND tx_id = ?2",
                params![book, tid],
            )?;
            // unlink páru (transfer_link.rs:trash_pair_for_tx) inverzne na
            // oboch nohách — D-09 priama cesta trashing páru mení naraz.
            conn.execute(
                "UPDATE fin_transfer_link SET trashed_on = NULL \
                 WHERE book_id = ?1 AND (tx_id = ?2 OR other_tx_id = ?2)",
                params![book, tid],
            )?;
        }
        "account_trash" => {
            conn.execute(
                "UPDATE fin_account SET trashed_on = NULL, version = version - 1 \
                 WHERE book_id = ?1 AND account_id = ?2",
                params![book, tid],
            )?;
        }
        "category_trash" => {
            conn.execute(
                "UPDATE fin_category SET trashed_on = NULL \
                 WHERE book_id = ?1 AND category_id = ?2",
                params![book, tid],
            )?;
        }
        "payee_trash" => {
            conn.execute(
                "UPDATE fin_payee SET active = 1, version = version - 1 \
                 WHERE book_id = ?1 AND payee_id = ?2",
                params![book, tid],
            )?;
        }
        // --- WI 569 rez 3: inverzia learned pravidiel dávky -------------
        // `rule_create` → tvrdé zmazanie riadku pravidla (dávka ho
        // vytvorila; kôš by zanechal as-of stopy — rovnaká doktrína ako
        // `txn_create`, rozhodnutie #3809). `rule_delete` → inverzia
        // koša: `enabled = 1, version = version - 1` (rovnaký vzor ako
        // `payee_trash` — verzia sa vracia pred kôš, aby rebuild a
        // replay nedostali fantómový rozdiel).
        "rule_create" => {
            conn.execute(
                "DELETE FROM fin_rule WHERE book_id = ?1 AND rule_id = ?2",
                params![book, tid],
            )?;
        }
        "rule_delete" => {
            conn.execute(
                "UPDATE fin_rule SET enabled = 1, version = version - 1 \
                 WHERE book_id = ?1 AND rule_id = ?2",
                params![book, tid],
            )?;
        }
        // --- WI 347 (G5b): inverzia štítkových krokov dávky ---------------
        "tag_create" => {
            // tvrdé zmazanie ako u ostatných `*_create` (#3809): riadok
            // vytvorila dávka. Väzby k nej mali vlastné kompenzácie
            // (`tag_attach`) a v obrátenom poradí aplikácie bežia SKÔR než
            // toto — tag tu nesmie ostať s visiacou väzbou.
            conn.execute(
                "DELETE FROM fin_tag WHERE book_id = ?1 AND tag_id = ?2",
                params![book, tid],
            )?;
        }
        "tag_update" => {
            // dávka štítok len vypnula (ACTIVE=0 zo zdroja) — presná
            // inverzia ako u `payee_trash`: návrat do živého a audit-
            // `version` o 1 späť (apply_update v tags.rs dvíha verziu).
            conn.execute(
                "UPDATE fin_tag SET active = 1, version = version - 1 \
                 WHERE book_id = ?1 AND tag_id = ?2",
                params![book, tid],
            )?;
        }
        "tag_attach" => {
            let tx = op
                .data
                .get("tx_id")
                .and_then(Value::as_str)
                .ok_or_else(|| sql_err("import_undo: kompenzacia tag_attach musi niest tx_id"))?;
            conn.execute(
                "DELETE FROM fin_tx_tag WHERE book_id = ?1 AND tx_id = ?2 AND tag_id = ?3",
                params![book, tx, tid],
            )?;
        }
        // **WI 354:** prílohu importu vracáme tvrdým zmazaním (rovnaká
        // doktrína ako ostatné `*_create`, rozhodnutie #3809): riadok
        // `fin_attachment` aj media riadok, ktorý dávka vložila. Blob na
        // disku nemazíme — `apply_undo` je čistá funkcia nad DB (D-35) a
        // súbor bez riadku v `media` uprace startup sweep
        // (`media::sweep_orphans`, D-33: pád medzi zápisom súboru a
        // commitom je jeho existujúci model).
        "attachment_add" => {
            let media_id = op
                .data
                .get("media_id")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    sql_err("import_undo: kompenzacia attachment_add musi niest media_id")
                })?;
            conn.execute(
                "DELETE FROM fin_attachment WHERE book_id = ?1 AND attachment_id = ?2",
                params![book, tid],
            )?;
            conn.execute("DELETE FROM media WHERE id = ?1", params![media_id])?;
        }
        // **WI 389 MR1:** kurz sa maže kľúčom PK `(book_id, pair, date,
        // source)` — trojica v kompenzácii je tá istá, ktorú napísal
        // `build_plan` a overila `gate_undo` (D-37: jedno pravidlo,
        // `book_rates::rate_key`). `rate_id` tu nie je DELETE kľúč — je to
        // identita operácie, nie stĺpec tabuľky.
        "book_rate_upsert" => {
            let pair = op
                .data
                .get("pair")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    sql_err("import_undo: kompenzacia book_rate_upsert musi niest pair")
                })?;
            let date = op
                .data
                .get("date")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    sql_err("import_undo: kompenzacia book_rate_upsert musi niest date")
                })?;
            let source = op
                .data
                .get("source")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    sql_err("import_undo: kompenzacia book_rate_upsert musi niest source")
                })?;
            conn.execute(
                "DELETE FROM fin_book_rate_history \
                 WHERE book_id = ?1 AND pair = ?2 AND date = ?3 AND source = ?4",
                params![book, pair, date, source],
            )?;
        }
        other => {
            return Err(sql_err(format!(
                "import_undo: cielovy typ '{other}' nie je importovatelny typ"
            )));
        }
    }
    Ok(())
}

/// Výsledok vrátenia dávky (WI 300).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoOutcome {
    pub compensated: usize,
    pub skipped_already_applied: usize,
    /// (target_type, target_id) v poradí, v akom kompenzácie aplikujeme.
    pub targets: Vec<(String, String)>,
}
/// Návratový typ transakčného tela `undo_import`:
/// `(počet kompenzácií, počet preskočených, ciele [(target_type, target_id)])`.
/// Meno namiesto inline tuplu — clippy `type_complexity` (WI 300).
type UndoTxOut = (usize, usize, Vec<(String, String)>);

/// **Vrátiť importnú dávku** (WI 300, #3809). Zrkadlí write-cestu
/// `import_mmb`: jedna SQLite transakcia, per-op kontrola `fin_applied_op`
/// PRED appendom (hustota: druhý pokus nezanechá ani riadok), append →
/// `parse_op` (Live) → `gate_op` → `apply_op`. Kde sa líši: číta log knihy
/// (Replay režim, #1788 — staré záznamy bez `batch_id` prejdú, podmienka 7),
/// brána dependencií (podmienka 3/7) rozhoduje **pred** prvým appendom, a
/// kompenzácie idú v **obrátenom poradí aplikácie**.
pub fn undo_import(
    store: &SharedStore,
    limits: &ModuleLimits,
    author_account: &[u8; 32],
    book_id: &str,
    batch: &str,
) -> Result<UndoOutcome, ImportError> {
    if !super::is_uuid(batch) {
        return Err(ImportError::new(
            "import_batch_invalid",
            format!("batch_id {batch:?} nie je UUID — dávku hľadáme presne, nie po časti"),
        ));
    }
    let author = to_hex(author_account);
    let mut store = lock(store);
    let (compensated, skipped, targets) = store
        .transactional(|tx| -> Result<UndoTxOut, StoreError> {
            let ch = book_channel_id(tx, book_id)?
                .ok_or_else(|| sql_err("book_not_found: kniha neexistuje"))?;

            // (1) Log knihy — tá istá veta a poradie ako `channel_log`
            // (store.rs:1203) a `rebuild_projection`; undo číta TO ISTÉ, čo
            // rebuild, preto sa nemôže rozísť s projekciou (T6).
            let mut stmt = tx.prepare(
                "SELECT node_epoch, node_seq, raw FROM records \
                 WHERE channel = ?1 ORDER BY node_epoch, node_seq",
            )?;
            let log = stmt
                .query_map(params![ch.as_slice()], |row| {
                    Ok((
                        row.get::<_, i64>(0)? as u64,
                        row.get::<_, i64>(1)? as u64,
                        row.get::<_, Vec<u8>>(2)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            drop(stmt);

            // (2) Vyber operácie dávky. **Replay režim** (rozhodnutie #1788):
            // log už bol raz prijatý — stráž neznámych kľúčov tu nesmie
            // rozhodovať o minulosti, preto záznamy bez `batch_id` (aj tie
            // z pred-WI-300 éry) prejdú tvarom (podmienka 7, test
            // `stary_log_bez_batch_id_replayne`).
            struct BatchOp {
                op_id: String,
                op_type: String,
                target_id: String,
                split_ids: Vec<String>,
                link_ids: Vec<String>,
                /// **WI 347:** druhý id väzby `tag_attach` (tx_id). Kompenzácia
                /// ho musí niesť, lebo `fin_tx_tag` kľučuje dvojicou a
                /// `apply_undo` je čistá funkcia operácie (D-35).
                attach_tx_id: Option<String>,
                /// **WI 354:** druhý kľúč kompenzácie `attachment_add`
                /// (media_id) — rovnaký dôvod ako `attach_tx_id`.
                attach_media_id: Option<String>,
                /// **WI 389 MR1:** trojica `(pair, date, source)` operácie
                /// `book_rate_upsert` — `fin_book_rate_history` kľučuje štyrmi
                /// (book_id + trojica) a kompenzácia ju musí niesť, lebo
                /// `apply_undo` je čistá funkcia operácie (D-35). Rovnaký
                /// vzor ako `attach_tx_id` pri `tag_attach`.
                rate_key: Option<(String, String, String)>,
            }
            let mut batch_ops: Vec<BatchOp> = Vec::new();
            // **WI 348:** rozpočtová identita sa sčítava cez CELÝ log, nie
            // len cez dávku: kompenzácia rozpočtu (`budget_delete`) odoberie
            // rozpočet z čítacieho pohľadu jako celku — ak o tom istom
            // `budget_id` existuje operácia AJ mimo dávky (ručný `budget_set`
            // cez REST, iná dávka), kompenzácia by zmazala aj cudzí zápis.
            // (total, in-batch) per `budget_id` → rozdiel = zrážka.
            //
            // **WI 396 (rozhodnutie #4694, B):** sčítava sa až PO slučke.
            // Rozhoduje `data.undo_of` — kľúč, ktorým kompenzácia hovorí,
            // ktorú operáciu vrátila. Vrátená operácia nie je živý cudzí
            // zápis a kompenzácia sama tiež nie. Bez tohto rozlíšenia by
            // re-import toho istého súboru po unde (B ho pripúšťa, lebo
            // marker vrátenej operácie je preč) nahlásil
            // `import_undo_budget_conflict` na dávke, ktorá má v logu len
            // vlastné zápisy — a to by bolo klamanie guardu, nie jeho práca.
            let mut budget_rows: Vec<(String, String, bool, bool)> = Vec::new();
            // **WI 348 rez 2:** tá istá veta pre plány — `plan_delete`
            // kompenzácia odoberie plán z čítacieho pohľadu jako celku,
            // preto sa identita `plan_id` sčítava cez CELÝ log (total vs.
            // in-batch). Rozdiel = zrážka s cudzím zápisom.
            let mut plan_rows: Vec<(String, String, bool, bool)> = Vec::new();
            // `op_id` operácií, ktoré už boli kompenzované — niekto ich vrátil.
            let mut compensated_ids: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            for (_, _, raw) in &log {
                let env = Envelope::decode(raw).map_err(StoreError::NotEnvelope)?;
                if env.kind != RecordKind::FinOp {
                    continue; // iné druhy do ledger kanála nepatria (rebuild)
                }
                let payload = env.payload().map_err(StoreError::NotEnvelope)?;
                let op = match payload {
                    Payload::FinOp { op } => op,
                    _ => continue,
                };
                let parsed = parse_op_in(&op, ParseMode::Replay)
                    .map_err(|e| sql_err(format!("tvar: {}", e.reason)))?;
                // **WI 396 (#4694 B):** kompenzácia nesie `undo_of` — a to
                // všetky tri rodiny: `import_undo`, `budget_delete`,
                // `plan_delete`.
                if let Some(undo_of) = parsed.data.get("undo_of").and_then(Value::as_str) {
                    compensated_ids.insert(undo_of.to_string());
                }
                if super::budgets::is_budget_op(&parsed.op_type) {
                    if let Some(bid) = parsed.data.get("budget_id").and_then(Value::as_str) {
                        budget_rows.push((
                            bid.to_string(),
                            parsed.op_id.clone(),
                            parsed.data.get(BATCH_ID_KEY).and_then(Value::as_str) == Some(batch),
                            parsed.data.get("undo_of").is_some(),
                        ));
                    }
                }
                // **WI 348 rez 2:** tá istá evidencia pre plány
                // (`plan_create`/`plan_delete` — obe mená identity `plan_id`).
                if super::plans::is_plan_op(&parsed.op_type) {
                    if let Some(pid) = parsed.data.get("plan_id").and_then(Value::as_str) {
                        plan_rows.push((
                            pid.to_string(),
                            parsed.op_id.clone(),
                            parsed.data.get(BATCH_ID_KEY).and_then(Value::as_str) == Some(batch),
                            parsed.data.get("undo_of").is_some(),
                        ));
                    }
                }
                if parsed.data.get(BATCH_ID_KEY).and_then(Value::as_str) != Some(batch) {
                    continue;
                }
                if !UNDO_TARGET_TYPES.contains(&parsed.op_type.as_str()) {
                    return Err(sql_err(format!(
                        "import_undo_unsupported_op: operacia {} (op_id {}) nesi batch_id, \
                         ale jej typ '{}' sa nedá kompenzovat",
                        parsed.op_type, parsed.op_id, parsed.op_type
                    )));
                }
                let target_id = batch_target_id(&parsed)?;
                let split_ids = parsed
                    .data
                    .get("splits")
                    .and_then(Value::as_array)
                    .map(|rows| {
                        rows.iter()
                            .filter_map(|r| {
                                r.get("split_id").and_then(Value::as_str).map(str::to_string)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let link_ids = parsed
                    .data
                    .get("transfer_link")
                    .and_then(|tl| tl.get("link_id").and_then(Value::as_str))
                    .map(str::to_string)
                    .into_iter()
                    .collect();
                let attach_tx_id = if parsed.op_type == "tag_attach" {
                    parsed.data.get("tx_id").and_then(Value::as_str).map(str::to_string)
                } else {
                    None
                };
                // **WI 354:** druhý kľúč kompenzácie prílohy (media_id).
                let attach_media_id = if parsed.op_type == "attachment_add" {
                    parsed.data.get("media_id").and_then(Value::as_str).map(str::to_string)
                } else {
                    None
                };
                // **WI 389 MR1:** trojica kurzu pre kompenzáciu — rovnaký
                // vzor ako `attach_tx_id` (D-35: apply_undo je čistá funkcia
                // operácie, nesie všetko, čo potrebuje).
                let rate_key = if parsed.op_type == "book_rate_upsert" {
                    let triple = ["pair", "date", "source"].map(|k| {
                        parsed
                            .data
                            .get(k)
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string()
                    });
                    Some((triple[0].clone(), triple[1].clone(), triple[2].clone()))
                } else {
                    None
                };
                batch_ops.push(BatchOp {
                    op_id: parsed.op_id.clone(),
                    op_type: parsed.op_type.clone(),
                    target_id,
                    split_ids,
                    link_ids,
                    attach_tx_id,
                    attach_media_id,
                    rate_key,
                });
            }
            if batch_ops.is_empty() {
                return Err(sql_err(format!(
                    "import_batch_not_found: dávka {batch} v knihe {book_id} neexistuje \
                     (žiadna operácia v logu ju nenašla)"
                )));
            }

            // **WI 396 (#4694 B):** zoznamy sa spočítajú až teraz, keď je
            // známa celá množina vrátených operácií. Do počtu vstupuje len
            // to, čo je v knihe živé: operáciu, ktorú niekto vrátil
            // (`undo_of` ju menuje), nepočítame — a kompenzácia sama nie je
            // cudzí zápis, to je tá istá veta, ktorú pred WI 396 riešilo
            // len idempotenciálne `continue` nižšie.
            let tally = |rows: &[(String, String, bool, bool)],
                             total: &mut std::collections::BTreeMap<String, usize>,
                             own: &mut std::collections::BTreeMap<String, usize>| {
                for (id, op_id, in_batch, is_compensation) in rows {
                    if *is_compensation || compensated_ids.contains(op_id.as_str()) {
                        continue;
                    }
                    *total.entry(id.clone()).or_insert(0) += 1;
                    if *in_batch {
                        *own.entry(id.clone()).or_insert(0) += 1;
                    }
                }
            };
            let mut budget_ops_total: std::collections::BTreeMap<String, usize> =
                std::collections::BTreeMap::new();
            let mut budget_ops_batch: std::collections::BTreeMap<String, usize> =
                std::collections::BTreeMap::new();
            let mut plan_ops_total: std::collections::BTreeMap<String, usize> =
                std::collections::BTreeMap::new();
            let mut plan_ops_batch: std::collections::BTreeMap<String, usize> =
                std::collections::BTreeMap::new();
            tally(&budget_rows, &mut budget_ops_total, &mut budget_ops_batch);
            tally(&plan_rows, &mut plan_ops_total, &mut plan_ops_batch);

            // (3b) **WI 348:** zrážka rozpočtovej identity (karta: „collision
            // with an outside budget row = named error“). `budget_delete`
            // kompenzácia odoberie rozpočet z pohľadu bez ohľadu na to, kto
            // ho napísal — ak má ten istý `budget_id` v logu operáciu aj
            // MIMO dávku, undo by zmazal aj cudzí zápis. Guard rozhoduje
            // PRED prvým appendom (rovnaká doktrína ako guard dependencií:
            // nikdy nie polovičná kompenzácia).
            for b in &batch_ops {
                if b.op_type == "budget_set" {
                    // **Idempotencia (T2) má prednosť pred zrážkou:** ak je
                    // kompenzácia tejto operácie už aplikovaná (marker
                    // `fin_applied_op`), druhý undo je no-op — a jeho
                    // vlastný `budget_delete` nesmie byť čítaný ako cudzia
                    // operácia, inak by sa undo obvinilo zo zrážky samo
                    // so sebou. **WI 396 (#4694 B):** od tohto MR je to
                    // istota navyše, lebo kompenzácie sa do počtu
                    // nezapočítavajú vôbec (`undo_of`).
                    if undo_already_applied(tx, book_id, batch, &b.op_id)? {
                        continue;
                    }
                    let total = budget_ops_total.get(&b.target_id).copied().unwrap_or(0);
                    let own = budget_ops_batch.get(&b.target_id).copied().unwrap_or(0);
                    if total > own {
                        return Err(sql_err(format!(
                            "import_undo_budget_conflict: rozpočet {} má rozpočtovú \
                             operáciu aj mimo dávky {batch} — kompenzácia by zmazala \
                             aj zápis, ktorý v tejto dávke nevznikol",
                            b.target_id
                        )));
                    }
                }
                // **WI 348 rez 2:** tá istá veta pre plánovú identitu.
                // `plan_delete` je tombstone vo fold-e čítacieho pohľadu
                // (plans.rs) — odoberie plán bez ohľadu na to, kto ho
                // napísal. Ak má ten istý `plan_id` v logu operáciu aj MIMO
                // dávku (ručný `plan_create`/`plan_delete` cez REST, iná
                // dávka), undo by zmazal aj cudzí plán. Guard rozhoduje PRED
                // prvým appendom; idempotencia (T2) má prednosť pred
                // zrážkou z rovnakého dôvodu ako pri rozpočte.
                if b.op_type == "plan_create" {
                    if undo_already_applied(tx, book_id, batch, &b.op_id)? {
                        continue;
                    }
                    let total = plan_ops_total.get(&b.target_id).copied().unwrap_or(0);
                    let own = plan_ops_batch.get(&b.target_id).copied().unwrap_or(0);
                    if total > own {
                        return Err(sql_err(format!(
                            "import_undo_plan_conflict: plán {} má plánovú \
                             operáciu aj mimo dávky {batch} — kompenzácia by zmazala \
                             aj zápis, ktorý v tejto dávke nevznikol",
                            b.target_id
                        )));
                    }
                }
            }

            // (3) Množiny identity dávky — čo SMO SME vytvorili, to nesmie
            // guard počítať ako cudziu závislosť.
            let batch_tx: std::collections::HashSet<String> = batch_ops
                .iter()
                .filter(|b| b.op_type == "txn_create")
                .map(|b| b.target_id.clone())
                .collect();
            let batch_splits: std::collections::HashSet<String> = batch_ops
                .iter()
                .flat_map(|b| b.split_ids.iter().cloned())
                .collect();
            let batch_links: std::collections::HashSet<String> = batch_ops
                .iter()
                .flat_map(|b| b.link_ids.iter().cloned())
                .collect();
            // **WI 347:** štítky a väzby, ktoré vytvorila tá istá dávka —
            // guard nesmie vlastnú prácu dávky počítať ako cudziu závislosť
            // (rovnaké pravidlo ako pre `batch_splits`/`batch_links`).
            let batch_tags: std::collections::HashSet<String> = batch_ops
                .iter()
                .filter(|b| {
                    matches!(b.op_type.as_str(), "tag_create" | "tag_update" | "tag_attach")
                })
                .map(|b| b.target_id.clone())
                .collect();
            let batch_tag_links: std::collections::HashSet<(String, String)> = batch_ops
                .iter()
                .filter(|b| b.op_type == "tag_attach")
                .filter_map(|b| {
                    b.attach_tx_id
                        .as_ref()
                        .map(|tx| (tx.clone(), b.target_id.clone()))
                })
                .collect();
            // **WI 354:** prílohy, ktoré vytvorila tá istá dávka — guard
            // nesmie vlastnú prácu dávky počítať ako cudziu závislosť
            // (rovnaké pravidlo ako `batch_tags`/`batch_tag_links`, WI 347).
            let batch_attachments: std::collections::HashSet<String> = batch_ops
                .iter()
                .filter(|b| b.op_type == "attachment_add")
                .map(|b| b.target_id.clone())
                .collect();

            // (4) Guard dependencií (podmienka 3/7): cudzie viazby VOLAJÚ
            // hlasné 409 pred prvým appendom — nikdy „odtrhnúť polovicu“.
            let ids_of = |sql: &str, target: &str| -> Result<Vec<String>, StoreError> {
                let mut s = tx.prepare(sql)?;
                let v = s
                    .query_map(params![book_id, target], |r| r.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(v)
            };
            let mut hits: Vec<String> = Vec::new();
            for b in &batch_ops {
                let t = b.target_id.as_str();
                match b.op_type.as_str() {
                    "txn_create" => {
                        for s in ids_of(
                            "SELECT split_id FROM fin_tx_split WHERE book_id = ?1 AND tx_id = ?2",
                            t,
                        )? {
                            if !batch_splits.contains(&s) {
                                hits.push(format!("{} {s}", klientsky_nazov("fin_tx_split")));
                            }
                        }
                        for l in ids_of(
                            "SELECT link_id FROM fin_transfer_link WHERE book_id = ?1 AND tx_id = ?2",
                            t,
                        )? {
                            if !batch_links.contains(&l) {
                                hits.push(format!("{} {l}", klientsky_nazov("fin_transfer_link")));
                            }
                        }
                        for x in ids_of(
                            "SELECT attachment_id FROM fin_attachment WHERE book_id = ?1 AND tx_id = ?2",
                            t,
                        )? {
                            // **WI 354:** prílohu, ktorú vytvorila tá istá
                            // dávka, kompenzuje jej vlastný `import_undo`
                            // (beží prv, lebo poradie je obrátené) — nie je
                            // to cudzia závislosť. Prílohu, ktorú niekto
                            // pripojil PO importe, guard počíta dalej.
                            if !batch_attachments.contains(&x) {
                                hits.push(format!("{} {x}", klientsky_nazov("fin_attachment")));
                            }
                        }
                        for x in ids_of(
                            "SELECT link_id FROM fin_payment_link WHERE book_id = ?1 AND tx_id = ?2",
                            t,
                        )? {
                            hits.push(format!("{} {x}", klientsky_nazov("fin_payment_link")));
                        }
                        for x in ids_of(
                            "SELECT tag_id FROM fin_tx_tag WHERE book_id = ?1 AND tx_id = ?2",
                            t,
                        )? {
                            // **WI 347:** väzba, ktorú vytvorila tá istá dávka
                            // (`tag_attach`), nie je cudzia závislosť — inak
                            // by si undo vlastné štítky blokovalo.
                            if !batch_tags.contains(&x) {
                                hits.push(format!("{} {x}", klientsky_nazov("fin_tx_tag")));
                            }
                        }
                        for x in ids_of(
                            "SELECT expense_id FROM fin_expense WHERE book_id = ?1 AND tx_id = ?2",
                            t,
                        )? {
                            hits.push(format!("{} {x}", klientsky_nazov("fin_expense")));
                        }
                        for x in ids_of(
                            "SELECT field_id FROM fin_field_value WHERE book_id = ?1 AND entity_id = ?2",
                            t,
                        )? {
                            hits.push(format!("{} {x}", klientsky_nazov("fin_field_value")));
                        }
                    }
                    "account_create" => {
                        for x in ids_of(
                            "SELECT tx_id FROM fin_transaction WHERE book_id = ?1 AND account_id = ?2",
                            t,
                        )? {
                            if !batch_tx.contains(&x) {
                                hits.push(format!("{} {x}", klientsky_nazov("fin_transaction")));
                            }
                        }
                        for x in ids_of(
                            "SELECT field_id FROM fin_field_value WHERE book_id = ?1 AND entity_id = ?2",
                            t,
                        )? {
                            hits.push(format!("{} {x}", klientsky_nazov("fin_field_value")));
                        }
                    }
                    "category_create" => {
                        for x in ids_of(
                            "SELECT tx_id FROM fin_transaction WHERE book_id = ?1 AND category_id = ?2",
                            t,
                        )? {
                            if !batch_tx.contains(&x) {
                                hits.push(format!("{} {x}", klientsky_nazov("fin_transaction")));
                            }
                        }
                        for x in ids_of(
                            "SELECT tx_id FROM fin_tx_split WHERE book_id = ?1 AND category_id = ?2",
                            t,
                        )? {
                            if !batch_tx.contains(&x) {
                                hits.push(format!("{} {x}", klientsky_nazov("fin_tx_split")));
                            }
                        }
                        for x in ids_of(
                            "SELECT invoice_id FROM fin_invoice_item WHERE book_id = ?1 AND category_id = ?2",
                            t,
                        )? {
                            hits.push(format!("{} {x}", klientsky_nazov("fin_invoice_item")));
                        }
                        for x in ids_of(
                            "SELECT expense_id FROM fin_expense WHERE book_id = ?1 AND category_id = ?2",
                            t,
                        )? {
                            hits.push(format!("{} {x}", klientsky_nazov("fin_expense")));
                        }
                        for x in ids_of(
                            "SELECT field_id FROM fin_field_value WHERE book_id = ?1 AND entity_id = ?2",
                            t,
                        )? {
                            hits.push(format!("{} {x}", klientsky_nazov("fin_field_value")));
                        }
                    }
                    "payee_create" => {
                        for x in ids_of(
                            "SELECT tx_id FROM fin_transaction WHERE book_id = ?1 AND payee_id = ?2",
                            t,
                        )? {
                            if !batch_tx.contains(&x) {
                                hits.push(format!("{} {x}", klientsky_nazov("fin_transaction")));
                            }
                        }
                        for x in ids_of(
                            "SELECT invoice_id FROM fin_invoice WHERE book_id = ?1 AND counterparty_id = ?2",
                            t,
                        )? {
                            hits.push(format!("{} {x}", klientsky_nazov("fin_invoice")));
                        }
                        for x in ids_of(
                            "SELECT expense_id FROM fin_expense WHERE book_id = ?1 AND payee_id = ?2",
                            t,
                        )? {
                            hits.push(format!("{} {x}", klientsky_nazov("fin_expense")));
                        }
                        for x in ids_of(
                            "SELECT field_id FROM fin_field_value WHERE book_id = ?1 AND entity_id = ?2",
                            t,
                        )? {
                            hits.push(format!("{} {x}", klientsky_nazov("fin_field_value")));
                        }
                    }
                    // **WI 347:** importovaný štítok, na ktorý NIEKTO INÝ
                    // pripojil väzbu po importe (transakcia mimo dávky) —
                    // zmazanie štítku by väzbu osirotelo. Väzby samotnej
                    // dávky (dvojica tx+tag v `batch_tag_links`) nie sú
                    // cudzia závislosť.
                    "tag_create" => {
                        for x in ids_of(
                            "SELECT tx_id FROM fin_tx_tag WHERE book_id = ?1 AND tag_id = ?2",
                            t,
                        )? {
                            if !batch_tag_links.contains(&(x.clone(), t.to_string())) {
                                hits.push(format!("{} {x}", klientsky_nazov("fin_transaction")));
                            }
                        }
                    }
                    // `tag_update` len prepína `active` a `tag_attach` maže
                    // väzbu, ktorú sama vytvorila — návrat nemôže osirotietenť.
                    "tag_update" | "tag_attach" => {}
                    // trash-operácie invertujú na živý stav — návrat
                    // nemôže osiroietenť (viazby na živý riadok sú v poriadku).
                    _ => {}
                }
            }
            if !hits.is_empty() {
                return Err(sql_err(format!(
                    "import_undo_has_dependents: dávka {batch} nadväzuje na {} cudziu(-ch) \
                     väzbu(-ieb) mimo dávky ({}), ktoré nevznikli v tejto dávke — undo by \
                     odtrhol polovicu; najprv odstráň tieto",
                    hits.len(),
                    hits.join(", ")
                )));
            }

            // (5) Kompenzácie v **obrátenom poradí aplikácie** (posledná
            // aplikovaná sa ruší prvá — trash pred create, nohy pred
            // hlavičkou). Idempotencia: marker PRED appendom (T2).
            let mut compensated = 0usize;
            let mut skipped = 0usize;
            let mut targets: Vec<(String, String)> = Vec::new();
            for b in batch_ops.iter().rev() {
                let undo_id = undo_op_id(book_id, batch, &b.op_id);
                if undo_already_applied(tx, book_id, batch, &b.op_id)? {
                    skipped += 1;
                    continue;
                }
                // **WI 348:** rozpočet nemá projekčný riadok (WI 61:
                // `budgets::apply` je vedomé no-op, čítací pohľad je fold
                // logu). `import_undo` je čistá funkcia nad PROJEKCIOU —
                // nad rozpočtom by nemal čo invertovať a rebuild by na
                // ňom praskol. Kompenzáciou je preto doménová operácia
                // `budget_delete` (tombstone vo fold-e, `budgets.rs:294`),
                // ktorá odoberie rozpočet z čítacieho pohľadu. Nenesie
                // `batch_id` — kompenzácia nepatrí do žiadnej dávky (#3809).
                //
                // **WI 396 (#4694 B):** nesie `undo_of` — id kompenzovanej
                // operácie. Aplikácia kompenzácie podľa neho zmaže dedup
                // marker (`fin_applied_op`), čiže re-import toho istého
                // súboru napíše rozpočet znova. Bez neho by rozpočet zostal
                // odomknutý len navonok a re-import by ho ticho preskočil.
                let (op_type, mut cdata) = if b.op_type == "budget_set" {
                    (
                        "budget_delete",
                        json!({ "budget_id": b.target_id, "undo_of": b.op_id }),
                    )
                // **WI 348 rez 2:** plán je na tom rovnako (WI 59:
                // `plans::apply` je vedomé no-op, plán žije v logu a číta sa
                // foldom). Kompenzáciou je doménová operácia `plan_delete`
                // (tombstone vo fold-e, `plans.rs`), nie `import_undo` —
                // nad plánom by `import_undo` nemal čo invertovať na
                // projekcii. Tiež BEZ `batch_id` (#3809).
                //
                // Čo undo **nerobí**: termíny, ktoré plán už stihol
                // vygenerovať, sú skutočné transakcie (`txn_create` s
                // referenciou na plán) a zostávajú — undo odoberá DEFINÍCIU
                // plánu, nie minulosť, ktorá z nej vzišla. Karta „undo
                // odstráni presne tie plány dávky“ hovorí pre plány, nie pre
                // ich potomkov; mazať generované transakcie by bolo
                // rozhodnutie o používateľových peniazoch, ktoré nik
                // nedeklaroval.
                //
                // **WI 396 (#4694 B):** `undo_of` platí aj pre plán —
                // rovnaké pravidlo, jeden mechanizmus (D-37).
                } else if b.op_type == "plan_create" {
                    (
                        "plan_delete",
                        json!({ "plan_id": b.target_id, "undo_of": b.op_id }),
                    )
                } else {
                    (
                        "import_undo",
                        json!({
                            "undo_of": b.op_id,
                            "target_type": b.op_type,
                            "target_id": b.target_id,
                        }),
                    )
                };
                // **WI 347:** kompenzácia väzby nesie aj druhý id (tx_id) —
                // `apply_undo` je čistá funkcia (D-35) a nesmie si pre neho
                // chodiť do logu. Ostatné kompenzácie ostávajú presne
                // trojkľúčové (#3809); rozpočtová kompenzácia (`budget_delete`)
                // `attach_tx_id` nikdy nesie (nie je to väzba).
                if let Some(tx_id) = &b.attach_tx_id {
                    cdata["tx_id"] = json!(tx_id);
                }
                // **WI 354:** kompenzácia prílohy nesie aj `media_id` —
                // `apply_undo` maže aj media riadok a je čistá funkcia
                // operácie (D-35), nesmie si pre id chodiť do logu.
                if let Some(media_id) = &b.attach_media_id {
                    cdata["media_id"] = json!(media_id);
                }
                // **WI 389 MR1:** kompenzácia kurzu nesie aj trojicu
                // `(pair, date, source)` — `fin_book_rate_history` kľučuje
                // štyrmi a `apply_undo` je čistá funkcia (D-35), nesmie si
                // pre trojicu chodiť do logu. Rovnaký vzor ako `tx_id` pri
                // `tag_attach`; ostatné kompenzácie trojicu nikdy niesú.
                if let Some((pair, date, source)) = &b.rate_key {
                    cdata["pair"] = json!(pair);
                    cdata["date"] = json!(date);
                    cdata["source"] = json!(source);
                }
                let op_json = json!({
                    "op_id": undo_id,
                    "type": op_type,
                    "book_id": book_id,
                    "ts": now_secs() as i64,
                    "by": author,
                    "data": cdata,
                })
                .to_string();
                let env = Store::append_node_record_in(tx, &ch, &Payload::FinOp { op: op_json.clone() })?;
                let parsed =
                    parse_op(&op_json).map_err(|e| sql_err(format!("tvar: {}", e.reason)))?;
                gate_op(tx, &parsed, &author, true, limits)
                    .map_err(|e| sql_err(format!("brána: {}", e.reason)))?;
                apply_op(tx, &parsed, &env.hash())?;
                targets.push((b.op_type.clone(), b.target_id.clone()));
                compensated += 1;
            }
            Ok((compensated, skipped, targets))
        })
        .map_err(|e| {
            // rollback zroluje celú transakciu (žiadne polozapísané dáta,
            // D-64); tu len menovite hlásime, prečo undo skončil.
            //
            // **WI 311 → WI 316 (D-127):** orezávanie interných prefixov je
            // ten istý zdieľaný krok ako pri commit ceste —
            // [`error_envelope::client_detail`]. Pred WI 316 tu bola DRUHÁ
            // kópia tej istej doktríny: orezať len `modul: `, detegovať kód
            // vlastnou reťazou `if … else if`, orezať `{code}: ` hlavičku.
            // Dve veci tá kópia NEROBILA a táto karta ich opravuje:
            //  * neorezávala etapy `tvar: ` / `brána: `, ktoré tieto
            //    `map_err` (:2223/:2225) pridávajú — undo brána pustila na
            //    klienta `brána: duplicate_name: …`;
            //  * neorezávala rodinu Display-prefixov `StoreError`
            //    (`store.rs:673-677`), takže fallback
            //    `import_failed_rolled_back` niesol `SQLite: ` / `I/O: `
            //    (N1 z verdiktu #3938).
            //
            // Detekcia beží nad NEorezaným textom — `tvar:` / `brána:` sú
            // ihla, ktorou sa kód vôbec zistí. Orezáva až helper, potom.
            let raw = e.to_string();
            let code = if raw.contains("book_not_found") {
                "book_not_found"
            } else if raw.contains("import_batch_not_found") {
                "import_batch_not_found"
            } else if raw.contains("import_undo_has_dependents") {
                "import_undo_has_dependents"
            } else if raw.contains("import_undo_budget_conflict") {
                // **WI 348:** zrážka rozpočtovej identity — menovitý kód,
                // nie zmes `import_op_gate_rejected` (brána tu nerozhodovala)
                "import_undo_budget_conflict"
            } else if raw.contains("import_undo_plan_conflict") {
                // **WI 348 rez 2:** zrážka plánovej identity — tá istá
                // doktrína: guard rozhodol PRED appendom, brána nerozhodovala
                "import_undo_plan_conflict"
            } else if raw.contains("import_undo_unsupported_op") {
                "import_undo_unsupported_op"
            } else if raw.contains("tvar:") {
                "import_op_shape_rejected"
            } else if raw.contains("brána:") {
                "import_op_gate_rejected"
            } else {
                "import_failed_rolled_back"
            };
            // **D-127 (WI 311):** vnútorná veta už nesie menovitý kód na
            // začiatku (`:1984`, `:2019`, `:2188`) — wrapper ho NESMIE
            // pridať druhýkrát. Pole `code` je strojové meno, `error` je
            // jedna veta pre človeka: bez kódu na začiatku, bez `modul: `.
            // Kód sa DETEGUJE `contains` (vnútorné reťazce ho majú), len sa
            // do správy neduplikuje. Import kódy vedome NIE SU v
            // `REJECT_CODES` (D-126 poradie sa tu nedotýka — WI 300),
            // preto `reject()` nepoužívame a head odoberáme tu.
            let detail = error_envelope::client_detail(code, &raw);
            ImportError::new(
                code,
                format!("{detail} — celá transakcia bola vrátená (žiadne polozapísané dáta)"),
            )
        })?;
    Ok(UndoOutcome {
        compensated,
        skipped_already_applied: skipped,
        targets,
    })
}

// =============================================================================
// WI 567 (MYHSN-101): report zhody per dávka — DERIVÁCIA z logu (D-100)
// =============================================================================
//
// Report nie je druhá kópia pravdy (D-100): je to čistá projekcia toho istého
// logu (`records` kanála knihy), ktorý čítajú `undo_import` aj
// `rebuild_projection` — tá istá veta, rovnaké poradie, ten istý filter
// `data.batch_id == batch` (`BATCH_ID_KEY`). Žiadna nová tabuľka, žiadna
// migrácia (rozhodnutie auditu #7126: batch-scoped dáta sú po zápise
// nemenné, derivácia ≡ snapshot pre ne).
//
// **Kompenzované operácie sa nepočítajú.** Undo je append-only: pôvodné
// operácie dávky v logu zostávajú, ich kompenzácia sa prejaví cez kľúč
// `undo_of` kompenzačných operácií (`import_undo`/`budget_delete`/`plan_delete`
// — tie samotné `batch_id` nenesú, viz `BATCH_ID_KEY`). Report preto zbiera
// `compensated_ids` z CELÉHO logu (rovnaká disciplína ako WI 396 v
// `undo_import`) a vyčleňuje ich. Dôsledok zdokumentovaný pre test: po
// `undo_import` celej dávky report vracia **nulové počty** (dávka v logu
// BOLA — 404 by klamala, že nikdy neexistovala); kým dávka v logu nie je
// vôbec → `import_batch_not_found` (404).
//
// **Štatistiky transakcií sú derivované z dát operácií** (design #7126),
// nie z živého pohľadu knihy: suma ide cez produkčný parser
// `accounts::amount_to_minor` (i64 minor units, nikdy f64 — D-35), mierka a
// miena sa dočítajú z `fin_account` (stav knihy — ten istý zdroj, z ktorého
// apply previedol sumu), fallback je `account_create` operácia samej dávky.
// Transakcie zmazané PRI IMPORTÉ (op `txn_delete` dávky = MMEX DELETEDTIME)
// sú v `counts` (operácia bola aplikovaná), ale nie v súčtoch — parita s
// LIVE pohľadom, aký viaže `expected.json` (D-37). Ručné zmazanie po importe
// (bez `batch_id`) report nemení — report je derivácia DÁVKY, nie živý stav.

/// Mapovacia tabuľka `op_type` → cieľová projekčná tabuľka pre `counts`
/// reportu. Pokrýva celú rodinu `UNDO_TARGET_TYPES` (15 typov — každý op,
/// ktorý môže niesť `batch_id`, lebo `validate_shape` pripúšťa ten kľúč
/// len pre write-knižnicu importu). `budget_set`/`plan_create` tu nie sú
/// zámerne: nemajú projekčný riadok (WI 59/61 — čítací pohľad je fold logu),
/// počíta sa v `REPORT_LOG_OPS`. Neznámy typ s `batch_id` = hlasná chyba
/// derivácie, nie tiché zahodzenie (D-64).
const REPORT_TABLE_OF: &[(&str, &str)] = &[
    ("txn_create", "fin_transaction"),
    ("txn_delete", "fin_transaction"),
    ("category_create", "fin_category"),
    ("category_trash", "fin_category"),
    ("payee_create", "fin_payee"),
    ("payee_trash", "fin_payee"),
    ("account_create", "fin_account"),
    ("account_trash", "fin_account"),
    ("tag_create", "fin_tag"),
    ("tag_update", "fin_tag"),
    ("tag_attach", "fin_tx_tag"),
    ("attachment_add", "fin_attachment"),
    ("book_rate_upsert", "fin_book_rate_history"),
];

/// Operácie bez projekčného riadku (log-only entity) — v `counts` nemajú
/// tabuľku, preto tvoria samostatnú aditívnu mapu `log_ops` reportu.
const REPORT_LOG_OPS: &[&str] = &["budget_set", "plan_create"];

/// Menovitá chyba derivácie reportu (D-127): vnútorná nekonzistentnosť logu
/// (typ s `batch_id` mimo tabuliek, operácia bez tvaru, účet bez miery) —
/// handler z nej urobí 500 — D-127: navonok ide len menovitý kód, interný
/// text knižnice na drôt nevystupuje.
pub const ERR_REPORT_DERIVE: &str = "import_report_derive_failed";

fn report_derive_err(detail: impl Into<String>) -> ImportError {
    ImportError::new(ERR_REPORT_DERIVE, detail.into())
}

/// Rok + miena + mierka → (počet, suma v minor units). Kľúč BTreeMap =
/// deterministický, zoradený výstup (D-09).
type TxYearAgg = std::collections::BTreeMap<(i64, String, u8), (i64, i64)>;

/// Riadok súčtu per (rok, miena) — `sum_amount_minor` je i64 minor units
/// (D-35), na drôt ide ako reťazec (D-68, vzor `report_transactions`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportTxYear {
    pub year: i64,
    pub currency: String,
    /// Mierka v **maticách** (rovnaká konvencia ako `fin_account.currency_scale`
    /// a odpoveď `report_transactions` — nie `10^scale`).
    pub currency_scale: u8,
    pub count: i64,
    pub sum_amount_minor: i64,
}

/// Účet, ktorý dávka vytvorila (`account_create` operácia).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportAccount {
    pub account_id: String,
    pub name: String,
    pub account_type: String,
    pub currency: String,
    pub currency_scale: u8,
}

/// Kategória, ktorú dávka vytvorila (`category_create` operácia).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportCategory {
    pub category_id: String,
    pub name: String,
    pub parent_id: Option<String>,
}

/// Príjemca, ktorý dávka vytvorila (`payee_create` operácia).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportPayee {
    pub payee_id: String,
    pub name: String,
}

/// Výsledok derivácie reportu zhody per dávka. Čisté dáta — pečiatka
/// `generated_at` je vec handlera (D-09: v generátore žiadny clock).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportReport {
    pub batch_id: String,
    pub book_id: String,
    /// `counts`: projekčná tabuľka → počet APLIKOVANÝCH operácií dávky
    /// (kompenzované vyčlenené; trash operácie sa počíta — boli aplikované).
    pub counts: std::collections::BTreeMap<String, i64>,
    /// `log_ops`: operácie bez projekčného riadku (`budget_set`, `plan_create`).
    pub log_ops: std::collections::BTreeMap<String, i64>,
    /// Počet živých transakcií dávky (txn_create bez batch txn_delete).
    pub tx_count: i64,
    /// Súčty per (rok, miena) — zoradené (BTreeMap → deterministicky).
    pub tx_by_year: Vec<ReportTxYear>,
    pub created_accounts: Vec<ReportAccount>,
    pub created_categories: Vec<ReportCategory>,
    pub created_payees: Vec<ReportPayee>,
}

/// **Report zhody importnej dávky** (WI 567, MYHSN-101; dizajn auditu
/// #7126): derivácia z operácií dávky v logu knihy + stav knihy. Read-only —
/// nedotuje do logu, nedotuje do projekcie, nic nezapisuje (D-09).
///
/// Kódy (rovnaká abeceda ako `undo_import`, D-127 — žiadny nový slovník):
/// `import_batch_invalid` (400, batch_id nie je UUID), `book_not_found`
/// (404, kniha neexistuje — rolovú bránu volá handler skôr),
/// `import_batch_not_found` (404, v logu knihy nie je ani jedna operácia
/// danej dávky), `import_report_derive_failed` (500, interná
/// nekonzistentnosť logu).
pub fn import_report(
    store: &SharedStore,
    book_id: &str,
    batch: &str,
) -> Result<ImportReport, ImportError> {
    if !super::is_uuid(batch) {
        return Err(ImportError::new(
            "import_batch_invalid",
            format!("batch_id {batch:?} nie je UUID — report hľadá dávku presne, nie po časti"),
        ));
    }
    let store = lock(store);
    let ch = {
        let conn = store.read_conn();
        book_channel_id(conn, book_id)
            .map_err(|e| report_derive_err(format!("kanál knihy {book_id}: {e}")))?
            .ok_or_else(|| {
                ImportError::new("book_not_found", format!("kniha {book_id} neexistuje"))
            })?
    };

    // (1) Log knihy — TÁ ISTÁ veta a poradie ako `undo_import` a
    //     `rebuild_projection` (D-100: report číta to isté, čo rebuild).
    let parsed_ops: Vec<FinOp> = {
        let conn = store.read_conn();
        let mut stmt = conn
            .prepare(
                "SELECT node_epoch, node_seq, raw FROM records \
                 WHERE channel = ?1 ORDER BY node_epoch, node_seq",
            )
            .map_err(|e| report_derive_err(format!("čítanie logu: {e}")))?;
        let raws: Vec<Vec<u8>> = stmt
            .query_map(params![ch.as_slice()], |row| row.get::<_, Vec<u8>>(2))
            .map_err(|e| report_derive_err(format!("čítanie logu: {e}")))?
            .collect::<Result<_, _>>()
            .map_err(|e| report_derive_err(format!("čítanie logu: {e}")))?;
        drop(stmt);
        let mut out = Vec::new();
        for raw in &raws {
            let env = Envelope::decode(raw)
                .map_err(|e| report_derive_err(format!("obálka z logu: {e:?}")))?;
            if env.kind != RecordKind::FinOp {
                continue;
            }
            let payload = env
                .payload()
                .map_err(|e| report_derive_err(format!("payload z logu: {e:?}")))?;
            let Payload::FinOp { op } = payload else {
                continue;
            };
            // Replay režim (rozhodnutie #1788 — rovnaký ako undo): stráž
            // tvaru nerozhoduje o minulosti; záznamy bez batch_id prejdú.
            let parsed =
                parse_op_in(&op, ParseMode::Replay)
                    .map_err(|e| {
                        report_derive_err(format!("tvar operácie v logu: {}", e.reason))
                    })?;
            out.push(parsed);
        }
        out
    };

    // (2) Kompenzované `op_id` z CELÉHO logu (rovnaká disciplína ako WI 396
    //     v `undo_import`: kompenzácia nesie `undo_of`, nie `batch_id`).
    let mut compensated_ids: std::collections::HashSet<String> =
        std::collections::HashSet::new();
    for op in &parsed_ops {
        if let Some(undo_of) = op.data.get("undo_of").and_then(Value::as_str) {
            compensated_ids.insert(undo_of.to_string());
        }
    }

    // (3) Výber dávky. `all_count` rozhoduje o 404 (dávka v logu BOLA);
    //     `live_batch` (kompenzované vyčlenené) je vstup všetkých čísel.
    let is_batch = |op: &FinOp| op.data.get(BATCH_ID_KEY).and_then(Value::as_str) == Some(batch);
    let all_count = parsed_ops.iter().filter(|op| is_batch(op)).count();
    if all_count == 0 {
        return Err(ImportError::new(
            "import_batch_not_found",
            format!(
                "dávka {batch} v knihe {book_id} neexistuje (žiadna operácia v logu ju nenašla)"
            ),
        ));
    }
    let live_batch: Vec<&FinOp> = parsed_ops
        .iter()
        .filter(|op| is_batch(op) && !compensated_ids.contains(&op.op_id))
        .collect();

    // (4) Počty per tabuľka + log-only entity.
    let mut counts: std::collections::BTreeMap<String, i64> = std::collections::BTreeMap::new();
    let mut log_ops: std::collections::BTreeMap<String, i64> = std::collections::BTreeMap::new();
    for op in &live_batch {
        if REPORT_LOG_OPS.contains(&op.op_type.as_str()) {
            *log_ops.entry(op.op_type.clone()).or_insert(0) += 1;
            continue;
        }
        let table = REPORT_TABLE_OF
            .iter()
            .find(|(t, _)| *t == op.op_type.as_str())
            .map(|(_, table)| *table)
            .ok_or_else(|| {
                report_derive_err(format!(
                    "operácia {} (op_id {}) nesie batch_id, ale jej typ nie je v mape \
                     reportu — log a report by sa rozišli",
                    op.op_type, op.op_id
                ))
            })?;
        *counts.entry(table.to_string()).or_insert(0) += 1;
    }

    // (5) Miera/mena účtov — stav knihy (`fin_account`, ten istý zdroj, z
    //     ktorého apply previedol sumu); fallback = account_create operácia
    //     dávky. Účet bez oboch = interná nekonzistentnosť (500).
    let mut acct_scale: std::collections::HashMap<String, (String, u8)> =
        std::collections::HashMap::new();
    {
        let conn = store.read_conn();
        let mut stmt = conn
            .prepare(
                "SELECT account_id, currency, currency_scale FROM fin_account WHERE book_id = ?1",
            )
            .map_err(|e| report_derive_err(format!("čítanie mapy účtov (book state): {e}")))?;
        let rows = stmt
            .query_map(params![book_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })
            .map_err(|e| report_derive_err(format!("čítanie mapy účtov (book state): {e}")))?;
        for r in rows {
            let (aid, ccy, scale) =
                r.map_err(|e| report_derive_err(format!("čítanie mapy účtov (book state): {e}")))?;
            let scale_u8 = u8::try_from(scale).map_err(|_| {
                report_derive_err(format!("mierka účtu {aid} {scale} mimo rozsah u8"))
            })?;
            acct_scale.insert(aid, (ccy, scale_u8));
        }
    }
    for op in &live_batch {
        if op.op_type != "account_create" {
            continue;
        }
        if let (Some(aid), Some(ccy), Some(scale)) = (
            op.data.get("account_id").and_then(Value::as_str),
            op.data.get("currency").and_then(Value::as_str),
            op.data.get("currency_scale").and_then(Value::as_u64),
        ) {
            if let Ok(scale_u8) = u8::try_from(scale) {
                acct_scale
                    .entry(aid.to_string())
                    .or_insert_with(|| (ccy.to_string(), scale_u8));
            }
        }
    }

    // (6) Štatistiky transakcií — derivované z dát operácií (design #7126).
    //     Batch `txn_delete` = transakcia zmazaná pri importe (MMEX
    //     DELETEDTIME): v `counts` áno (operácia aplikovaná), v súčtoch nie
    //     (LIVE parita s expected.json).
    let trashed_by_batch: std::collections::HashSet<String> = live_batch
        .iter()
        .filter(|op| op.op_type == "txn_delete")
        .filter_map(|op| op.data.get("tx_id").and_then(Value::as_str))
        .map(str::to_string)
        .collect();
    let mut agg: TxYearAgg = TxYearAgg::new();
    let mut tx_count: i64 = 0;
    for op in &live_batch {
        if op.op_type != "txn_create" {
            continue;
        }
        let tx_id = op.data.get("tx_id").and_then(Value::as_str).unwrap_or("");
        if trashed_by_batch.contains(tx_id) {
            continue;
        }
        let amount_text = op
            .data
            .get("amount")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                report_derive_err(format!("txn_create (op_id {}) neobsahuje amount", op.op_id))
            })?;
        let account_id = op
            .data
            .get("account_id")
            .and_then(Value::as_str)
            .unwrap_or("");
        let (currency, scale) = acct_scale.get(account_id).ok_or_else(|| {
            report_derive_err(format!(
                "transakcia {tx_id} ukazuje na účet {account_id}, ktorý nie je ani v fin_account \
                 ani v account_create dávky"
            ))
        })?;
        let date = op
            .data
            .get("date")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                report_derive_err(format!("txn_create (op_id {}) neobsahuje date", op.op_id))
            })?;
        let year: i64 = date
            .get(..4)
            .and_then(|y| y.parse().ok())
            .ok_or_else(|| {
                report_derive_err(format!("dátum {date:?} operácie {} nemá rok YYYY", op.op_id))
            })?;
        // Produkčný parser sumy (D-35: i64 minor units, nikdy f64, nikdy
        // zaokrúhľovanie — rovnaká funkcia, akou apply previedol sumu).
        let minor = super::accounts::amount_to_minor(amount_text, *scale, Some(currency))
            .map_err(|e| {
                report_derive_err(format!(
                    "suma {amount_text:?} operácie {} pri mierke {scale}: {}",
                    op.op_id, e.reason
                ))
            })?;
        let slot = agg.entry((year, currency.clone(), *scale)).or_insert((0, 0));
        slot.0 = slot
            .0
            .checked_add(1)
            .ok_or_else(|| report_derive_err("počet transakcií per rok/mena pretekol i64"))?;
        slot.1 = slot.1.checked_add(minor).ok_or_else(|| {
            report_derive_err(format!("suma per {year}/{currency} pretekla i64 minor units"))
        })?;
        tx_count = tx_count
            .checked_add(1)
            .ok_or_else(|| report_derive_err("počet transakcií pretekol i64"))?;
    }
    let tx_by_year: Vec<ReportTxYear> = agg
        .into_iter()
        .map(|((year, currency, scale), (count, sum_amount_minor))| ReportTxYear {
            year,
            currency,
            currency_scale: scale,
            count,
            sum_amount_minor,
        })
        .collect();

    // (7) Vytvorené entity — z operácií dávky; deterministické poradie
    //     (meno, id) kvôli opakovateľnému exportu (D-09).
    let mut created_accounts: Vec<ReportAccount> = Vec::new();
    let mut created_categories: Vec<ReportCategory> = Vec::new();
    let mut created_payees: Vec<ReportPayee> = Vec::new();
    for op in &live_batch {
        match op.op_type.as_str() {
            "account_create" => {
                let str_field = |k: &str| op.data.get(k).and_then(Value::as_str).unwrap_or("");
                let scale = op
                    .data
                    .get("currency_scale")
                    .and_then(Value::as_u64)
                    .and_then(|s| u8::try_from(s).ok())
                    .unwrap_or(0);
                created_accounts.push(ReportAccount {
                    account_id: str_field("account_id").to_string(),
                    name: str_field("name").to_string(),
                    account_type: str_field("type").to_string(),
                    currency: str_field("currency").to_string(),
                    currency_scale: scale,
                });
            }
            "category_create" => {
                let parent_id = op
                    .data
                    .get("parent_id")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                created_categories.push(ReportCategory {
                    category_id: op
                        .data
                        .get("category_id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    name: op.data.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
                    parent_id,
                });
            }
            "payee_create" => {
                created_payees.push(ReportPayee {
                    payee_id: op
                        .data
                        .get("payee_id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    name: op.data.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
                });
            }
            _ => {}
        }
    }
    // **Stabilné** razenie len podľa mena — `sort_by` je stabilné, takže
    // pri rovnakých menách zostáva zachované poradie z logu (importný
    // záber fixtúry). Keby sa razilo aj podľa derived UUID, tie sú viazané
    // na `book_id` a poradie entít s rovnakým menom by sa líšilo medzi
    // rôznymi knihami — export by nebol opakovateľný a kontraktová fixtúra
    // (D-69) by bola nestála.
    created_accounts.sort_by(|a, b| a.name.cmp(&b.name));
    created_categories.sort_by(|a, b| a.name.cmp(&b.name));
    created_payees.sort_by(|a, b| a.name.cmp(&b.name));

    Ok(ImportReport {
        batch_id: batch.to_string(),
        book_id: book_id.to_string(),
        counts,
        log_ops,
        tx_count,
        tx_by_year,
        created_accounts,
        created_categories,
        created_payees,
    })
}
